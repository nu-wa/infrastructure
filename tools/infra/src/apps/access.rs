use super::*;

/// Deploy a guest's configuration and wait until it
/// resolves the lab test user from Authentik.
pub(super) fn enable_login(role: &str) -> Result<()> {
    let config = configuration()?;
    let username = text(&config["access"]["username"], "access.username")?;
    switch(role)?;
    root(role, "systemctl restart sssd", "", SSH_TIMEOUT)?;
    wait_for(role, &format!("sees {username} from Authentik"), &format!("id {username}"))
}

/// `lab-apps login <role>`: directory login (Authentik password and code) on a guest.
pub fn login(role: &str) -> Result<()> {
    enable_login(role)
}

/// `lab-apps ssh-policy <role>`: let the administrators group SSH to a NetBird-enrolled guest
/// as the lab test user. The group exists once that user has signed in to NetBird.
pub fn ssh_policy(role: &str) -> Result<()> {
    let config = configuration()?;
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token")?;
    let username = text(&config["access"]["username"], "access.username")?;
    let admins = text(&config["identity"]["groups"]["administrators"], "identity.groups.administrators")?;
    let (status, groups) = api(&base, "GET", "/api/groups", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird groups returned {status}: {groups}");
    }
    let admin_group = groups.as_array().into_iter().flatten().find(|g| g["name"] == admins && g["issued"] == "jwt")
        .and_then(|g| g["id"].as_str()).with_context(|| format!("NetBird has no synced group {admins} yet; sign the test user in to NetBird first"))?.to_string();
    let target = group_id(&base, token, role)?;
    let name = format!("ssh-{role}");
    let rule = json!({
        "name": name, "enabled": true, "action": "accept", "bidirectional": false,
        "protocol": "netbird-ssh", "ports": ["22"],
        "sources": [admin_group], "destinations": [target],
        "authorized_groups": { admin_group.as_str(): [username] },
    });
    let policy = json!({"name": name, "enabled": true, "rules": [rule]});
    let (status, policies) = api(&base, "GET", "/api/policies", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird policies returned {status}: {policies}");
    }
    let existing = policies.as_array().into_iter().flatten().find(|p| p["name"] == name.as_str()).and_then(|p| p["id"].as_str());
    let (method, path) = match existing {
        Some(id) => ("PUT", format!("/api/policies/{id}")),
        None => ("POST", "/api/policies".to_string()),
    };
    let (status, reply) = api(&base, method, &path, Some(token), Some(&policy))?;
    if status != 200 {
        bail!("saving policy {name} returned {status}: {reply}");
    }
    println!("netbird: policy {name} lets group {admins} log in to {role} as {username}");
    Ok(())
}

pub fn sudo_test(role: &str) -> Result<()> {
    let config = configuration()?;
    let secrets = directory_secrets()?;
    let username = text(&config["access"]["username"], "access.username")?;
    let password = text(&secrets["test_user_password"], "test_user_password")?;
    // The code is computed once the session is up, so connecting does not age it.
    let attempt = |code: &dyn Fn() -> Result<String>| -> Result<(std::process::Output, String)> {
        let mut command = ssh_command(role, SSH_TIMEOUT);
        // ssh options after the host are still options; -l only affects the workstation hop.
        let mut child = command
            .args(["-l", username])
            .arg("id; sudo -k -S -p '' id -un")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("start ssh")?;
        let mut stdout = BufReader::new(child.stdout.take().context("no stdout")?);
        let mut seen = String::new();
        stdout.read_line(&mut seen)?;
        if seen.contains("uid=") {
            writeln!(child.stdin.take().context("no stdin")?, "{password};{}", code()?)?;
        }
        stdout.read_to_string(&mut seen)?;
        Ok((child.wait_with_output().context("wait for ssh")?, seen))
    };
    reset_totp(username)?;
    let (refused, seen) = attempt(&|| Ok(if current_code()? == "000000" { "111111" } else { "000000" }.to_string()))?;
    if !seen.contains("uid=") {
        bail!("SSH as {username} failed: {}", String::from_utf8_lossy(&refused.stderr).trim());
    }
    println!("ssh as {username} with the admin key: ok\n  {}", seen.lines().next().unwrap_or_default());
    if refused.status.success() {
        bail!("sudo accepted a wrong one-time code");
    }
    println!("sudo with a wrong code: refused");
    sleep(Duration::from_secs(5));
    let (accepted, seen) = attempt(&current_code)?;
    if !accepted.status.success() {
        bail!("sudo with the right code failed: {}", String::from_utf8_lossy(&accepted.stderr).trim());
    }
    println!("sudo with password and code: ok, running as {}", seen.lines().last().unwrap_or_default());
    Ok(())
}

/// Join a guest to NetBird with its SSH server, using a single-use key created for it.
pub fn enroll(role: &str) -> Result<()> {
    let config = configuration()?;
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token (run lab-apps link first)")?;
    remove_default_policy(&base, token)?;
    let connected = "netbird-infrastructure status | grep -q 'Management: Connected'";
    let ssh_on = "netbird-infrastructure status | grep -q 'SSH Server: Enabled'";
    if root(role, connected, "", 40).is_ok() {
        println!("{role}: already connected to NetBird");
        enable_peer_ssh(&base, token, role)?;
        return wait_for(role, "NetBird SSH server enabled", ssh_on);
    }

    // One group per enrolled guest, so access rules can name it.
    let (status, groups) = api(&base, "GET", "/api/groups", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird groups returned {status}: {groups}");
    }
    let existing = groups.as_array().into_iter().flatten().find(|g| g["name"] == role).and_then(|g| g["id"].as_str().map(str::to_string));
    let group = match existing {
        Some(id) => id,
        None => {
            let (status, reply) = api(&base, "POST", "/api/groups", Some(token), Some(&json!({"name": role})))?;
            reply["id"].as_str().map(str::to_string).with_context(|| format!("creating group {role} returned {status}: {reply}"))?
        }
    };
    let request = json!({"name": role, "type": "one-off", "expires_in": 86400, "usage_limit": 1, "auto_groups": [group]});
    let (status, reply) = api(&base, "POST", "/api/setup-keys", Some(token), Some(&request))?;
    let key = reply["key"].as_str().with_context(|| format!("creating a setup key returned {status}"))?;

    deliver(&config, role, "netbird_setup_key", format!("{key}\n"))?;
    root(
        role,
        "systemctl reset-failed; systemctl restart netbird-infrastructure netbird-infrastructure-login",
        "",
        SSH_TIMEOUT,
    )?;
    wait_for(role, "connected to NetBird", connected)?;
    enable_peer_ssh(&base, token, role)?;
    wait_for(role, "NetBird SSH server enabled", ssh_on)
}

/// Start a Compose service, now that its data is in place.
pub fn start(role: &str) -> Result<()> {
    let marker = format!("/var/lib/infrastructure/{role}-start-approved");
    root(
        role,
        &format!("systemctl cat compose-{role} >/dev/null && install -D -m 0600 /dev/null {marker} && systemctl reset-failed && systemctl restart compose-{role}"),
        "",
        SWITCH_TIMEOUT,
    )?;
    println!("{role}: started, and starts at every boot");
    Ok(())
}
