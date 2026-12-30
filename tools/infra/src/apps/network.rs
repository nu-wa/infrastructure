use super::*;

/// Join the router to NetBird. It carries NetBird's traffic to the networks behind it.
pub fn enroll_router() -> Result<()> {
    let config = configuration()?;
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token (run link first)")?;
    remove_default_policy(&base, token)?;
    let connected = "netbird-infrastructure status | grep -q 'Management: Connected'";
    if root("router", connected, "", 40).is_ok() {
        println!("router: already connected to NetBird");
        return Ok(());
    }
    let request = json!({"name": "router", "type": "one-off", "expires_in": 86400, "usage_limit": 1, "auto_groups": []});
    let (status, reply) = api(&base, "POST", "/api/setup-keys", Some(token), Some(&request))?;
    let key = reply["key"].as_str().with_context(|| format!("creating a setup key returned {status}"))?;
    deliver(&config, "router", "netbird_setup_key", format!("{key}\n"))?;
    let marker = text(&netbird["router_activation_file"], "netbird.router_activation_file")?;
    root(
        "router",
        &format!("install -D -m 0600 /dev/null {marker}; systemctl reset-failed; systemctl restart netbird-infrastructure netbird-infrastructure-login"),
        "",
        SSH_TIMEOUT,
    )?;
    wait_for("router", "connected to NetBird", connected)
}

/// What NetBird users can reach: one routed network behind the router, one resource and one rule
/// per entry of `netbird.resources`, and the router as DNS server for the private names only.
/// Rerun it after changing the configuration; entries that are gone are removed.
pub fn network() -> Result<()> {
    let config = configuration()?;
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token (run link first)")?;
    let call = |method: &str, path: &str, body: Option<&Value>| -> Result<Value> {
        let (status, reply) = api(&base, method, path, Some(token), body)?;
        if !(200..300).contains(&status) {
            bail!("{method} {path} returned {status}: {reply}");
        }
        Ok(reply)
    };
    let id_of = |value: &Value| value["id"].as_str().map(str::to_string);
    // Update the entry of this name, or create it.
    let save = |path: &str, name: &str, body: &Value| -> Result<String> {
        let existing = call("GET", path, None)?.as_array().into_iter().flatten().find(|v| v["name"] == name).and_then(id_of);
        let reply = match &existing {
            Some(id) => call("PUT", &format!("{path}/{id}"), Some(body))?,
            None => call("POST", path, Some(body))?,
        };
        id_of(&reply).or(existing).with_context(|| format!("{path} {name}: no id"))
    };

    let peers = call("GET", "/api/peers", None)?;
    let router_name = text(&config["vms"]["router"]["name"], "vms.router.name")?;
    let router = peers.as_array().into_iter().flatten().find(|p| p["name"] == router_name).and_then(id_of).context("the router is not in NetBird yet: run enroll-router")?;
    let groups = call("GET", "/api/groups", None)?;
    let group = |name: &str| -> Result<String> {
        // Only groups that came from a login token: a hand-made one of the same name proves nothing.
        groups.as_array().into_iter().flatten().find(|g| g["name"] == name && g["issued"] == "jwt").and_then(id_of)
            .with_context(|| format!("NetBird has no group {name} from Authentik yet: run verify"))
    };

    let resources = netbird["resources"].as_object().context("netbird.resources")?;
    let mut members: Vec<(&String, &Value, Vec<String>)> = Vec::new();
    for (name, resource) in resources {
        let allowed = resource["groups"].as_array().into_iter().flatten().filter_map(Value::as_str).map(&group).collect::<Result<Vec<_>>>()?;
        if allowed.is_empty() {
            bail!("netbird.resources.{name} names no group");
        }
        members.push((name, resource, allowed));
    }
    let everyone: std::collections::BTreeSet<&String> = members.iter().flat_map(|(_, _, allowed)| allowed).collect();

    remove_default_policy(&base, token)?;
    let network = save("/api/networks", "Infrastructure", &json!({"name": "Infrastructure", "description": "Everything behind the router"}))?;
    let resources_path = format!("/api/networks/{network}/resources");
    let gateway = text(&config["networks"]["mgmt"]["address"], "networks.mgmt.address")?.split('/').next().unwrap_or_default();
    // Rules for a resource cover what passes through the router. Traffic to the router's own
    // address, which is DNS, is only let in by a rule that names the router as a peer.
    let router_group = save("/api/groups", "router-peer", &json!({"name": "router-peer", "peers": [router]}))?;
    for (name, resource, allowed) in &members {
        let target = save("/api/groups", &format!("resource-{name}"), &json!({"name": format!("resource-{name}")}))?;
        save(&resources_path, name, &json!({
            "name": name, "description": "", "address": resource["address"], "enabled": true, "groups": [target],
        }))?;
        let ports: Vec<String> = resource["ports"].as_array().into_iter().flatten().map(Value::to_string).collect();
        let on_router = resource["address"].as_str().and_then(|a| a.split('/').next()) == Some(gateway);
        let destinations = if on_router { vec![target, router_group.clone()] } else { vec![target] };
        save("/api/policies", &format!("access-{name}"), &json!({
            "name": format!("access-{name}"), "description": "", "enabled": true,
            "rules": [{
                "name": name, "enabled": true, "action": "accept", "bidirectional": false,
                "protocol": resource["protocol"], "ports": ports, "sources": allowed, "destinations": destinations,
            }],
        }))?;
    }
    // Entries that left the configuration: the rule goes first, so access ends at once.
    let gone = |name: &Value, prefix: &str| name.as_str().and_then(|n| n.strip_prefix(prefix)).is_some_and(|n| !resources.contains_key(n));
    for (path, prefix) in [("/api/policies", "access-"), (resources_path.as_str(), ""), ("/api/groups", "resource-")] {
        for old in call("GET", path, None)?.as_array().into_iter().flatten().filter(|v| gone(&v["name"], prefix)) {
            call("DELETE", &format!("{path}/{}", id_of(old).context("entry without id")?), None)?;
            println!("netbird: removed {}", old["name"].as_str().unwrap_or_default());
        }
    }

    let routers_path = format!("/api/networks/{network}/routers");
    let route = json!({"peer": router, "peer_groups": null, "metric": 100, "masquerade": true, "enabled": true});
    // One router only: an entry of an earlier router VM would swallow half the traffic.
    let mut kept = false;
    for old in call("GET", &routers_path, None)?.as_array().into_iter().flatten() {
        let path = format!("{routers_path}/{}", id_of(old).context("router without id")?);
        if old["peer"] == router.as_str() && !kept {
            call("PUT", &path, Some(&route))?;
            kept = true;
        } else {
            call("DELETE", &path, None)?;
        }
    }
    if !kept {
        call("POST", &routers_path, Some(&route))?;
    }

    let mut domains = vec![text(&config["public_domain"], "public_domain")?.to_string()];
    if let Some(domain) = config["apps"]["domain"].as_str() {
        domains.extend(config["apps"]["names"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|name| format!("{name}.{domain}")));
        domains.extend(config["apps"]["services"].as_object().into_iter().flatten().map(|(name, _)| format!("{name}.{domain}")));
    }
    domains.extend(config["apps"]["admin_hosts"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string));
    save("/api/dns/nameservers", "Private names", &json!({
        "name": "Private names", "description": "Private sites and VMs, answered by the router",
        "nameservers": [{"ip": gateway, "ns_type": "udp", "port": 53}],
        "domains": domains, "groups": everyone, "primary": false, "search_domains_enabled": false, "enabled": true,
    }))?;
    println!("netbird: {} resources behind {router_name}, {} private names", members.len(), domains.len());
    Ok(())
}

/// Give the main account NetBird's admin role, once it has signed in there.
pub fn netbird_admin() -> Result<()> {
    let config = configuration()?;
    let base = netbird_url(&config["netbird"])?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token (run link first)")?;
    let username = text(&config["access"]["username"], "access.username")?;
    let identity = authentik_shell(
        &format!("from authentik.core.models import User; print('EMAIL=' + User.objects.get(username={username:?}).email)"),
        "",
    )?;
    let email = identity.lines().rev().find_map(|l| l.strip_prefix("EMAIL=")).filter(|e| !e.is_empty()).context("the account has no email address")?;
    let (status, users) = api(&base, "GET", "/api/users", Some(token), None)?;
    let user = users.as_array().into_iter().flatten().find(|u| u["email"].as_str().is_some_and(|e| e.eq_ignore_ascii_case(email)))
        .with_context(|| format!("{email} has not signed in to NetBird yet (HTTP {status})"))?;
    let id = user["id"].as_str().context("NetBird user without id")?;
    let body = json!({"role": "admin", "auto_groups": user["auto_groups"], "is_blocked": false});
    let (status, reply) = api(&base, "PUT", &format!("/api/users/{id}"), Some(token), Some(&body))?;
    if status != 200 {
        bail!("changing the role returned {status}: {reply}");
    }
    println!("netbird: {email} is an administrator");
    Ok(())
}

/// NetBird ships an allow-all policy that also lets every user log in as any Linux account on
/// SSH-enabled peers. Access is deny-by-default here, so it has to go.
pub(super) fn remove_default_policy(base: &str, token: &str) -> Result<()> {
    let (status, policies) = api(base, "GET", "/api/policies", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird policies returned {status}: {policies}");
    }
    for id in policies.as_array().into_iter().flatten().filter(|p| p["name"] == "Default").filter_map(|p| p["id"].as_str()) {
        let (status, reply) = api(base, "DELETE", &format!("/api/policies/{id}"), Some(token), None)?;
        if status != 200 {
            bail!("removing NetBird's allow-all policy returned {status}: {reply}");
        }
        println!("netbird: removed the allow-all Default policy");
    }
    Ok(())
}

/// The server must also allow SSH per peer; the client setting alone leaves it off.
pub(super) fn enable_peer_ssh(base: &str, token: &str, name: &str) -> Result<()> {
    let (status, peers) = api(base, "GET", "/api/peers", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird peers returned {status}: {peers}");
    }
    let peer = peers.as_array().into_iter().flatten().find(|p| p["name"] == name).with_context(|| format!("NetBird has no peer named {name}"))?;
    let id = peer["id"].as_str().context("peer without id")?;
    let body = json!({
        "name": name,
        "ssh_enabled": true,
        "login_expiration_enabled": peer["login_expiration_enabled"].as_bool().unwrap_or(false),
        "inactivity_expiration_enabled": peer["inactivity_expiration_enabled"].as_bool().unwrap_or(false),
    });
    let (status, reply) = api(base, "PUT", &format!("/api/peers/{id}"), Some(token), Some(&body))?;
    if status != 200 {
        bail!("enabling SSH for {name} returned {status}: {reply}");
    }
    Ok(())
}

/// Finish `netbird ssh`'s device-code login the way a person's browser would.
/// Reuses the flow driver of LOGIN_SCRIPT, from its helpers up to the first request.
pub(super) fn device_script() -> Result<String> {
    let (start, rest) = LOGIN_SCRIPT.split_once("verifier=$(head").context("login script lost its start")?;
    let (_, flows) = rest.split_once("# Drive Authentik's flows").context("login script lost its flow driver")?;
    let (flows, _) = flows.split_once("url=$(absolute \"$(run_flow").context("login script lost its first call")?;
    Ok(format!(
        r#"{start}# Drive Authentik's flows{flows}
device=$4; usercode=${{device##*user_code=}}
url=$(req -o /dev/null -w '%{{redirect_url}}' --data-urlencode "user_code=$usercode" "$nb/oauth2/device/auth/verify_code")
[[ -n $url ]] || fail "NetBird refused the device code"
page=$(req "$url")
link=$(grep -oE 'href="/oauth2/auth/[^"]+' <<<"$page" | grep -v /local | head -1 | sed 's/^href="//; s/\&#43;/+/g; s/&amp;/\&/g')
if [[ -n $link ]]; then url=$(hop "$nb$link"); else url=$(hop "$url"); fi
[[ $url == */if/flow/* ]] || url=$(hop "$url")
[[ $url == */if/flow/* ]] || fail "Authentik did not start a login flow: $url"
url=$(absolute "$(run_flow "$url")")
[[ $url == $ak/application/o/authorize/* ]] || fail "unexpected step after login: $url"
url=$(hop "$url")
[[ $url == */if/flow/* ]] && url=$(absolute "$(run_flow "$url")")
last=
for i in 1 2 3 4 5 6; do
  [[ -n $url ]] || break
  last=$url; url=$(req -o "$d/page" -w '%{{redirect_url}}' "$url")
done
case $last in */device/callback*) echo "device login approved: $(sed -e "/<style/,/<\/style>/d" -e 's/<[^>]*>/ /g' "$d/page" | tr -s ' \n' ' ' | head -c 200)" ;; *) fail "login ended at ${{last%%\?*}}" ;; esac
"#
    ))
}

pub(super) fn group_id(base: &str, token: &str, name: &str) -> Result<String> {
    let (status, groups) = api(base, "GET", "/api/groups", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird groups returned {status}: {groups}");
    }
    if let Some(id) = groups.as_array().into_iter().flatten().find(|g| g["name"] == name).and_then(|g| g["id"].as_str()) {
        return Ok(id.to_string());
    }
    let (status, reply) = api(base, "POST", "/api/groups", Some(token), Some(&json!({"name": name})))?;
    reply["id"].as_str().map(str::to_string).with_context(|| format!("creating group {name} returned {status}: {reply}"))
}
