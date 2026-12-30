use super::*;

/// Give Authentik its key and start it.
pub fn authentik() -> Result<()> {
    let config = configuration()?;
    let authentik = &config["authentik"];
    install_vm_key("authentik", &role_file(&config, "authentik")?)?;
    let marker = text(&authentik["restore_approval_file"], "authentik.restore_approval_file")?;
    let health = format!(
        "curl -fsS -o /dev/null --max-time 10 http://{}:{}/-/health/ready/",
        text(&authentik["address"], "authentik.address")?.split('/').next().unwrap_or_default(),
        authentik["http_port"]
    );
    // The server migrates the database alone: a worker starting at the same time on an
    // empty database leaves a partial schema.
    root(
        "authentik",
        &format!("install -D -m 0600 /dev/null {marker} && systemctl reset-failed; systemctl restart --no-block podman-authentik-server"),
        "",
        SSH_TIMEOUT,
    )?;
    // The first start pulls the image and migrates the database: allow about 30 minutes.
    wait_up_to("authentik", "server ready", &health, 260)?;
    root("authentik", "systemctl restart podman-authentik-worker", "", SSH_TIMEOUT)?;
    wait_for("authentik", "worker active", "sleep 20; systemctl is-active --quiet podman-authentik-worker")
}

/// Give NetBird its key and start it.
pub fn netbird() -> Result<()> {
    let config = configuration()?;
    let netbird = &config["netbird"];
    install_vm_key("netbird", &role_file(&config, "netbird")?)?;
    let marker = text(&netbird["activation_file"], "netbird.activation_file")?;
    root(
        "netbird",
        &format!(
            "install -D -m 0600 /dev/null {marker} && systemctl reset-failed; \
             systemctl restart podman-netbird-server podman-netbird-dashboard"
        ),
        "",
        SSH_TIMEOUT,
    )?;
    wait_for("netbird", "management API answering", &format!("curl -fsS -o /dev/null --max-time 5 {}/api/instance", netbird_url(netbird)?))
}

pub(super) fn netbird_url(netbird: &Value) -> Result<String> {
    let address = text(&netbird["address"], "netbird.address")?.split('/').next().unwrap_or_default();
    Ok(format!("http://{address}:{}", netbird["http_port"]))
}

/// Call the NetBird API from the NetBird guest. The token and body go on stdin as curl
/// configuration, so they never appear in a process list.
pub(super) fn api(base: &str, method: &str, path: &str, token: Option<&str>, body: Option<&Value>) -> Result<(u16, Value)> {
    let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let mut input = format!("url = \"{base}{path}\"\nrequest = \"{method}\"\n");
    if let Some(token) = token {
        input.push_str(&format!("header = \"Authorization: Token {}\"\n", escape(token)));
    }
    if let Some(body) = body {
        input.push_str("header = \"Content-Type: application/json\"\n");
        input.push_str(&format!("data = \"{}\"\n", escape(&body.to_string())));
    }
    let mut command = ssh_command("netbird", SSH_TIMEOUT);
    command
        .arg(r"curl -sS --max-time 30 -w '\n%{http_code}' -K -")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = feed(command, input.as_bytes())?;
    if !output.status.success() {
        bail!("NetBird API {method} {path} did not answer ({})", output.status);
    }
    let reply = String::from_utf8_lossy(&output.stdout).into_owned();
    let (body, status) = reply.rsplit_once('\n').context("NetBird API returned no status")?;
    Ok((status.trim().parse()?, serde_json::from_str(body).unwrap_or(Value::String(body.into()))))
}

/// Create the NetBird owner if needed and register Authentik as its identity provider.
pub fn link() -> Result<()> {
    let config = configuration()?;
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let mut secrets = netbird_secrets()?;

    let (status, instance) = api(&base, "GET", "/api/instance", None, None)?;
    if status != 200 {
        bail!("NetBird /api/instance returned {status}: {instance}");
    }
    if instance["setup_required"] == json!(true) {
        let domain = text(&netbird["hostname"], "netbird.hostname")?.split_once('.').map(|(_, d)| d).unwrap_or("lab.test");
        let owner = json!({
            "email": format!("admin@{domain}"),
            "name": "Administrator",
            "password": text(&secrets["owner_password"], "owner_password")?,
            "create_pat": true,
            // The longest NetBird allows; the lab never lives that long.
            "pat_expire_in": if site().lab { 30 } else { 365 },
        });
        let (status, reply) = api(&base, "POST", "/api/setup", None, Some(&owner))?;
        let token = reply["personal_access_token"].as_str();
        let Some(token) = token.filter(|_| status == 200) else {
            bail!("NetBird setup returned {status} without a token");
        };
        secrets["api_token"] = json!(token);
        encrypt(site().identity, &secrets)?;
        println!("netbird: owner admin@{domain} created; API token stored encrypted");
    }
    let token = text(&secrets["api_token"], "api_token (setup ran without this tool; add a token to the SOPS file)")?.to_string();

    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let client = &config["netbird"];
    let slug = client["slug"].as_str().or(config["identity"]["netbird"]["slug"].as_str()).unwrap_or("netbird");
    let issuer = format!("https://{public}/application/o/{slug}/");
    let (status, providers) = api(&base, "GET", "/api/identity-providers", Some(&token), None)?;
    if status != 200 {
        bail!("listing identity providers returned {status}: {providers}");
    }
    let existing = providers.as_array().into_iter().flatten().find(|p| p["name"] == "Authentik");
    let wanted = json!({
        "type": "oidc",
        "name": "Authentik",
        "issuer": issuer,
        "client_id": text(&client["client_id"], "netbird.client_id")?,
        "client_secret": text(&secrets["oidc_client_secret"], "oidc_client_secret")?,
    });
    let (method, path) = match existing.and_then(|p| p["id"].as_str()) {
        Some(id) => ("PUT", format!("/api/identity-providers/{id}")),
        None => ("POST", "/api/identity-providers".to_string()),
    };
    let (status, reply) = api(&base, method, &path, Some(&token), Some(&wanted))?;
    if !(200..300).contains(&status) {
        bail!("{method} {path} returned {status}: {reply}");
    }
    println!("netbird: identity provider Authentik set to {issuer}");

    // Take group membership from the login token, so NetBird policies can use Authentik groups.
    let (status, accounts) = api(&base, "GET", "/api/accounts", Some(&token), None)?;
    let account = accounts.as_array().and_then(|a| a.first()).with_context(|| format!("no NetBird account (HTTP {status})"))?;
    let mut settings = account["settings"].clone();
    settings["jwt_groups_enabled"] = json!(true);
    settings["jwt_groups_claim_name"] = json!("groups");
    // The firewalls on the guests allow exactly this range, so the account must hand out addresses from it.
    let overlay = text(&configuration()?["netbird"]["overlay_cidr"], "netbird.overlay_cidr")?.to_string();
    settings["network_range"] = json!(overlay);
    if !site().lab {
        // Authentik's groups decide who gets in, so nobody has to be approved by hand.
        let groups: Vec<&Value> = config["identity"]["groups"].as_object().context("identity.groups")?.values().collect();
        settings["jwt_allow_groups"] = json!(groups);
        settings["groups_propagation_enabled"] = json!(true);
        settings["peer_login_expiration_enabled"] = json!(true);
        settings["peer_login_expiration"] = netbird["peer_login_expiration"].clone();
        settings["extra"]["user_approval_required"] = json!(false);
        settings["extra"]["peer_approval_enabled"] = json!(false);
    }
    let id = text(&account["id"], "account id")?;
    let (status, reply) = api(&base, "PUT", &format!("/api/accounts/{id}"), Some(&token), Some(&json!({"settings": settings})))?;
    if status != 200 {
        bail!("enabling group sync returned {status}: {reply}");
    }
    println!("netbird: group sync from the login token enabled; address range {overlay}");
    Ok(())
}

/// Runs on the NetBird guest: a browser's OIDC login through Authentik, done with curl.
/// Reads the Authentik password on stdin. Arguments: NetBird host, Authentik host, user.
pub(super) const LOGIN_SCRIPT: &str = r#"
set -euo pipefail
nb=https://$1; ak=https://$2; user=$3
IFS= read -r password
IFS= read -r code || code=
export user
d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
req() { curl -sS --max-time 20 -c "$d/jar" -b "$d/jar" "$@"; }
hop() { req -o /dev/null -w '%{redirect_url}' "$1"; }
fail() { echo "login failed: $1" >&2; exit 1; }
b64url() { base64 -w0 | tr '+/' '-_' | tr -d '='; }
verifier=$(head -c 32 /dev/urandom | b64url)
challenge=$(printf "$(printf %s "$verifier" | sha256sum | cut -c1-64 | sed 's/../\\x&/g')" | b64url)
redirect=$nb/nb-auth
link=$(req "$nb/oauth2/auth?client_id=netbird-dashboard&redirect_uri=$redirect&response_type=code&scope=openid+profile+email+groups&state=lab&code_challenge=$challenge&code_challenge_method=S256" \
  | grep -oE 'href="/oauth2/auth/[^"]+' | grep -v /local | head -1 | sed 's/^href="//; s/\&#43;/+/g; s/&amp;/\&/g') || fail "NetBird offers no external provider"
url=$(hop "$nb$link"); url=$(hop "$url")
[[ $url == */if/flow/* ]] || fail "Authentik did not start a login flow: $url"

# Drive Authentik's flows until one sends the browser somewhere else.
run_flow() {
  local flow query api reply component i
  flow=${1#*/if/flow/}; flow=${flow%%/*}
  query=$(jq -rn --arg q "${1#*\?}" '$q|@uri')
  api="$ak/api/v3/flows/executor/$flow/?query=$query"
  reply=$(req -L "$api")
  for i in 1 2 3 4 5 6; do
    component=$(jq -r .component <<<"$reply")
    case $component in
      ak-stage-identification) body=$(jq -n '{component:"ak-stage-identification",uid_field:env.user}') ;;
      ak-stage-password) body=$(PW=$password jq -n '{component:"ak-stage-password",password:env.PW}') ;;
      ak-stage-authenticator-validate) body=$(CODE=$code jq -n '{component:"ak-stage-authenticator-validate",code:env.CODE}') ;;
      xak-flow-redirect) jq -r .to <<<"$reply"; return ;;
      *) fail "Authentik stopped at $component: $(jq -c '.response_errors // .error_message // empty' <<<"$reply")" ;;
    esac
    token=$(awk '$6=="authentik_csrf"{print $7}' "$d/jar")
    reply=$(req -L -H "Content-Type: application/json" -H "X-authentik-CSRF: $token" -H "Referer: $ak/" --data-binary @- "$api" <<<"$body")
  done
  fail "Authentik flow $flow did not finish"
}
absolute() { [[ $1 == /* ]] && echo "$ak$1" || echo "$1"; }
url=$(absolute "$(run_flow "$url")")
[[ $url == $ak/application/o/authorize/* ]] || fail "unexpected step after password: $url"
url=$(hop "$url")
[[ $url == */if/flow/* ]] && url=$(absolute "$(run_flow "$url")")
for i in 1 2 3 4 5; do
  [[ $url == "$redirect"?* ]] && break
  next=$(hop "$url"); [[ -n $next ]] || fail "NetBird stopped at ${url%%\?*}"
  url=$next
done
code=$(grep -oE '[?&]code=[^&]+' <<<"$url" | cut -d= -f2) || fail "no authorization code"
tokens=$(printf 'grant_type=authorization_code&client_id=netbird-dashboard&code=%s&redirect_uri=%s&code_verifier=%s' \
  "$code" "$redirect" "$verifier" | req --data-binary @- "$nb/oauth2/token")
access=$(jq -r '.id_token // empty' <<<"$tokens")
[[ -n $access ]] || fail "no access token: $(jq -c .error <<<"$tokens")"
printf 'header = "Authorization: Bearer %s"\n' "$access" | req -K - -w '\n%{http_code}' "$nb/api/users" > "$d/users"
claims=$(cut -d. -f2 <<<"$access" | tr '_-' '/+')
while (( ${#claims} % 4 )); do claims+="="; done
claims=$(base64 -d <<<"$claims")
[[ $(tail -n 1 "$d/users") == 200 ]] || fail "API refused user id $(jq -r .sub <<<"$claims") : $(head -c 200 "$d/users")"
head -n -1 "$d/users" | jq -r '.[] | select(.is_current) | "signed in to NetBird as \(.name) <\(.email)>, role \(.role), via \(.idp_id // "unknown provider")"'
jq -c "{token_claims: (. | del(.at_hash, .c_hash))}" <<<"$claims"
"#;

/// NetBird holds new external users until approved; approve exactly the one that just signed in.
pub(super) fn approve(netbird: &Value, token: &str, id: &str) -> Result<()> {
    let base = netbird_url(netbird)?;
    let (status, reply) = api(&base, "POST", &format!("/api/users/{id}/approve"), Some(token), None)?;
    if status != 200 {
        bail!("approving NetBird user {id} returned {status}: {reply}");
    }
    println!("netbird: approved the Authentik admin's user");
    Ok(())
}

/// Prove a real login: give Authentik's admin a lab password, then sign in to NetBird with it.
pub fn verify() -> Result<()> {
    let config = configuration()?;
    let secrets = netbird_secrets()?;
    let password = text(&secrets["authentik_admin_password"], "authentik_admin_password")?;
    let admins = text(&config["identity"]["groups"]["administrators"], "identity.groups.administrators")?;
    // NetBird learns a group when a member signs in. In production the network rules need all of
    // them before the first real person does.
    let groups: Vec<&str> = if site().lab {
        vec![admins]
    } else {
        config["identity"]["groups"].as_object().context("identity.groups")?.values().filter_map(Value::as_str).collect()
    };
    let group = groups.join(", ");
    let python = format!(
        "import sys; from authentik.core.models import User, Group; u = User.objects.get(username='akadmin'); \
         from authentik.stages.password import models as pm; d = getattr(pm, 'PasswordDevice', None); \
         p = sys.stdin.readline().strip(); (u.password and u.has_usable_password()) or (d.set_password(u, p) if d else u.set_password(p)); u.save(); \
         [g.users.add(u) for g in Group.objects.filter(name__in={groups:?})]"
    );
    root(
        "authentik",
        &format!("podman exec -i authentik-worker ak shell -c {} 2>/dev/null", quote(&python)),
        &format!("{password}\n"),
        SSH_TIMEOUT,
    )?;
    println!("authentik: akadmin has a password and is in {group}");

    let host = text(&config["netbird"]["hostname"], "netbird.hostname")?;
    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let login = || -> Result<std::process::Output> {
        let mut command = ssh_command("netbird", SSH_TIMEOUT);
        command
            .arg(format!("bash -c {} login {} {} akadmin", quote(LOGIN_SCRIPT), quote(host), quote(public)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        feed(command, format!("{password}\n").as_bytes())
    };
    let mut output = login()?;
    if String::from_utf8_lossy(&output.stderr).contains("pending approval") {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let id = stderr.split("API refused user id ").nth(1).and_then(|t| t.split_whitespace().next())
            .context("the refused token names no user")?;
        approve(&config["netbird"], text(&secrets["api_token"], "api_token")?, id)?;
        output = login()?;
    }
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    print!("{}", String::from_utf8_lossy(&output.stdout));
    Ok(())
}
