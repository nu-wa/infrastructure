use super::*;

/// NetBird SSH from Caddy to the workstation, signed in through Authentik.
pub fn ssh_test() -> Result<()> {
    let config = configuration()?;
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token")?;
    let directory = directory_secrets()?;
    let username = text(&config["access"]["username"], "access.username")?;
    let password = text(&directory["test_user_password"], "test_user_password")?;
    let admins = text(&config["identity"]["groups"]["administrators"], "identity.groups.administrators")?;
    let host = text(&netbird["hostname"], "netbird.hostname")?;
    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let input = || -> Result<String> { Ok(format!("{password}\n{}\n", one_time_code(username)?)) };

    let sign_in = || -> Result<()> {
        let output = browser(LOGIN_SCRIPT, &[host, public, username], &input()?)?;
        let reply = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        match reply.split("API refused user id ").nth(1).and_then(|t| t.split_whitespace().next()) {
            Some(id) => approve(netbird, token, id),
            None if output.status.success() => Ok(()),
            None => bail!("{username} could not sign in to NetBird: {}", reply.trim()),
        }
    };
    // A demoted user keeps another role, so they can still sign in to NetBird.
    let technical = text(&config["identity"]["groups"]["technical"], "identity.groups.technical")?;
    let in_authentik = |member: bool| -> Result<()> {
        let (join, leave) = if member { (admins, technical) } else { (technical, admins) };
        let code = format!(
            "from authentik.core.models import User, Group; u = User.objects.get(username={username:?}); Group.objects.get(name={join:?}).users.add(u); Group.objects.get(name={leave:?}).users.remove(u)"
        );
        authentik_shell(&code, "").map(drop)
    };
    in_authentik(true)?;
    drop_manual_group(&base, token, admins)?;
    sign_in()?;
    let (status, groups) = api(&base, "GET", "/api/groups", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird groups returned {status}: {groups}");
    }
    let admin_group = groups.as_array().into_iter().flatten().find(|g| g["name"] == admins && g["issued"] == "jwt")
        .and_then(|g| g["id"].as_str()).with_context(|| format!("signing in did not sync the Authentik group {admins}"))?.to_string();
    println!("netbird: group {admins} synced from Authentik");
    let target = group_id(&base, token, "workstation")?;

    let rule = json!({
        "name": "ssh-workstation", "enabled": true, "action": "accept", "bidirectional": false,
        "protocol": "netbird-ssh", "ports": ["22"],
        "sources": [admin_group], "destinations": [target],
        "authorized_groups": { admin_group.as_str(): [username] },
    });
    let policy = json!({"name": "ssh-workstation", "enabled": true, "rules": [rule]});
    let (status, policies) = api(&base, "GET", "/api/policies", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird policies returned {status}: {policies}");
    }
    let existing = policies.as_array().into_iter().flatten().find(|p| p["name"] == "ssh-workstation").and_then(|p| p["id"].as_str());
    let (method, path) = match existing {
        Some(id) => ("PUT", format!("/api/policies/{id}")),
        None => ("POST", "/api/policies".to_string()),
    };
    let (status, reply) = api(&base, method, &path, Some(token), Some(&policy))?;
    if status != 200 {
        bail!("saving the SSH policy returned {status}: {reply}");
    }
    println!("netbird: policy ssh-workstation lets group {admins} log in as {username}");

    let (status, peers) = api(&base, "GET", "/api/peers", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird peers returned {status}: {peers}");
    }
    let address = peers.as_array().into_iter().flatten().find(|p| p["name"] == "workstation")
        .and_then(|p| p["ip"].as_str()).context("workstation is not a NetBird peer")?.to_string();

    // Caddy stands in for an administrator's own device, which would carry the user's groups.
    remove_default_policy(&base, token)?;
    let source = peers.as_array().into_iter().flatten().find(|p| p["name"] == "caddy")
        .and_then(|p| p["id"].as_str()).context("caddy is not a NetBird peer")?;
    let body = json!({"name": admins, "peers": [source]});
    let (status, reply) = api(&base, "PUT", &format!("/api/groups/{admin_group}"), Some(token), Some(&body))?;
    if status != 200 {
        bail!("adding caddy to {admins} returned {status}: {reply}");
    }

    let script = device_script()?;
    let attempt = || -> Result<String> {
        let start = format!(
            "rm -f /run/nb-ssh.log; nohup bash -c 's=$SECONDS; timeout 150 netbird-infrastructure ssh --no-browser {username}@{address} id </dev/null >/run/nb-ssh.log 2>&1; echo rc=$? after $((SECONDS-s))s >>/run/nb-ssh.log' >/dev/null 2>&1 &"
        );
        // Prepared first: the client only waits a short while for the browser.
        let credentials = input()?;
        let started = std::time::Instant::now();
        root("caddy", &start, "", SSH_TIMEOUT)?;
        let url = root(
            "caddy",
            "for i in $(seq 60); do grep -m1 -oE 'https://[^ ]+user_code=[A-Z0-9-]+' /run/nb-ssh.log && exit 0; grep -q '^rc=' /run/nb-ssh.log && break; sleep 1; done; cat /run/nb-ssh.log >&2; exit 1",
            "",
            SSH_TIMEOUT,
        )?;
        let output = browser(&script, &[host, public, username, url.trim()], &credentials)?;
        println!("  browser side finished after {}s: {}", started.elapsed().as_secs(), String::from_utf8_lossy(&output.stdout).trim());
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        root("caddy", "for i in $(seq 90); do grep -q '^rc=' /run/nb-ssh.log && break; sleep 1; done; cat /run/nb-ssh.log", "", SSH_TIMEOUT)
    };

    let succeeded = |log: &Result<String>| matches!(log, Ok(text) if text.contains("uid="));
    sleep(Duration::from_secs(10));
    let allowed = attempt()?;
    if !allowed.contains("uid=") {
        bail!("the allowed login failed:\n{allowed}");
    }
    println!("netbird ssh as {username}, signed in through Authentik: ok\n  {}", allowed.lines().find(|l| l.contains("uid=")).unwrap_or_default());

    let removal = (|| -> Result<()> {
        in_authentik(false)?;
        sleep(Duration::from_secs(10));
        let early = attempt();
        let reason = match &early {
            Ok(log) => log.lines().rev().find(|l| l.starts_with("Error")).unwrap_or_default().to_string(),
            Err(error) => error.to_string(),
        };
        println!(
            "removed from {admins} in Authentik, before signing in to NetBird again: SSH {}",
            if succeeded(&early) { "still ALLOWED".to_string() } else { format!("refused ({reason})") }
        );
        sign_in()?;
        sleep(Duration::from_secs(20));
        let late = attempt();
        if succeeded(&late) {
            bail!("login still worked after Authentik removal and a new NetBird sign-in");
        }
        println!("after signing in to NetBird again: SSH refused");
        Ok(())
    })();
    in_authentik(true)?;
    sign_in()?;
    removal?;

    // Offboarding must cut access at once, without waiting for another NetBird sign-in, and each
    // half must work on its own so that losing Authentik or NetBird does not leave a way in.
    let refused = |what: &str| -> Result<()> {
        sleep(Duration::from_secs(5));
        let log = attempt();
        if succeeded(&log) {
            bail!("SSH still worked after {what}");
        }
        println!("{what}: SSH refused");
        Ok(())
    };
    let identity = authentik_account(username, true)?;
    let phases = (|| -> Result<()> {
        netbird_account(&identity, true)?;
        refused("blocking the user in NetBird only")?;
        netbird_account(&identity, false)?;
        authentik_account(username, false)?;
        refused("deactivating the user in Authentik only")?;
        authentik_account(username, true)?;
        offboard(username, false)?;
        refused("offboarding (Authentik and NetBird)")?;
        offboard(username, true)?;
        sign_in()?;
        sleep(Duration::from_secs(10));
        let back = attempt()?;
        if !back.contains("uid=") {
            bail!("SSH did not come back after --undo:\n{back}");
        }
        println!("after --undo and a new sign-in: SSH allowed again");
        Ok(())
    })();
    // Whatever happened, leave the account usable.
    let _ = authentik_account(username, true).and_then(|identity| netbird_account(&identity, false));
    phases
}
