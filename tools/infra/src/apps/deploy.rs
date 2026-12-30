use super::*;

/// Only the workstation evaluates and builds; other guests receive finished store paths.
pub(super) const BUILD_HOST: &str = "workstation";

/// Run `script` as the recovery user and return its output. `input` goes to its stdin.
pub(super) fn user(role: &str, script: &str, input: &str, timeout: u32) -> Result<String> {
    let mut command = ssh_command(role, timeout);
    command.arg(format!("bash -c {}", quote(script))).stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = feed(command, input.as_bytes())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<_> = stderr.lines().rev().take(8).collect();
        bail!("{role}: {} ({})", tail.into_iter().rev().collect::<Vec<_>>().join(" | "), output.status);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Stream the named store paths from the build host into the target's store. The CLI relays
/// them, so the build host needs no credentials for other guests.
pub(super) fn copy_paths(target: &str, paths: &str) -> Result<()> {
    let list = format!("/tmp/switch-{target}.paths");
    user(BUILD_HOST, &format!("cat > {list}"), paths, SSH_TIMEOUT)?;
    let mut export = ssh_command(BUILD_HOST, SWITCH_TIMEOUT)
        .arg(format!("bash -c {}", quote(&format!("nix-store --export $(cat {list})"))))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .context("start export")?;
    let mut import = ssh_command(target, SWITCH_TIMEOUT)
        .arg("sudo -k -S -p '' nix-store --import")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("start import")?;
    let mut sink = import.stdin.take().context("no stdin")?;
    writeln!(sink, "{}", sudo_password()?)?;
    std::io::copy(&mut export.stdout.take().context("no stdout")?, &mut sink).context("relay store paths")?;
    drop(sink);
    let (exported, imported) = (export.wait()?, import.wait()?);
    if !exported.success() || !imported.success() {
        bail!("copying store paths to {target} failed (export {exported}, import {imported})");
    }
    Ok(())
}

/// Send these store paths from this PC into the guest's store.
pub(super) fn import_paths(role: &str, paths: &[&str]) -> Result<()> {
    let mut export = Command::new("nix-store").arg("--export").args(paths).stdout(Stdio::piped()).spawn().context("start export")?;
    let mut stream = export.stdout.take().context("no stdout")?;
    if site().admin {
        // The root shell needs the size up front.
        let mut file = tempfile::tempfile().context("temporary file for the store paths")?;
        let length = std::io::copy(&mut stream, &mut file).context("export store paths")?;
        if !export.wait()?.success() {
            bail!("exporting the store paths for {role} failed");
        }
        std::io::Seek::rewind(&mut file)?;
        site().admin_root(role, "nix-store --import >/dev/null", length, &mut file, SWITCH_TIMEOUT)?;
        return Ok(());
    }
    let mut import = ssh_command(role, SWITCH_TIMEOUT).arg("sudo -k -S -p '' nix-store --import").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().context("start import")?;
    let mut sink = import.stdin.take().context("no stdin")?;
    writeln!(sink, "{}", sudo_password()?)?;
    std::io::copy(&mut stream, &mut sink).context("relay store paths")?;
    drop(sink);
    let (exported, imported) = (export.wait()?, import.wait()?);
    if !exported.success() || !imported.success() {
        bail!("copying store paths to {role} failed (export {exported}, import {imported})");
    }
    Ok(())
}

/// Lab: build on this PC (8 CPUs) instead of the 2 CPU workstation, then copy the closure to the guest.
pub(super) fn switch_local(role: &str) -> Result<()> {
    println!("{role}: building on this PC");
    let snapshot = export(&site().tfvars, false)?;
    let build = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes", "build", "--print-out-paths", "--no-link", "--no-write-lock-file"])
        .arg(format!("path:{}#nixosConfigurations.\"{role}\".config.system.build.toplevel", snapshot.display()))
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("start nix build")?;
    if !build.status.success() {
        bail!("the local build of {role} failed ({})", build.status);
    }
    let system = String::from_utf8_lossy(&build.stdout).trim().to_string();
    if !system.starts_with("/nix/store/") || system.contains(char::is_whitespace) {
        bail!("the build of {role} produced no store path: {system:?}");
    }
    let closure = Command::new("nix-store").args(["-qR", &system]).output().context("list the closure")?;
    let closure = String::from_utf8_lossy(&closure.stdout).into_owned();
    // Keeps the closure's dependency order, which the import relies on.
    let missing = user(role, "xargs nix-store --check-validity --print-invalid", &closure, SSH_TIMEOUT)?;
    let missing: std::collections::HashSet<&str> = missing.lines().collect();
    let ordered: Vec<&str> = closure.lines().filter(|p| missing.contains(p)).collect();
    println!("{role}: copying {} new store paths", ordered.len());
    if !ordered.is_empty() {
        import_paths(role, &ordered)?;
    }
    activate(role, &system)
}

pub(super) fn activate(role: &str, system: &str) -> Result<()> {
    let activate = format!(
        "nix-env -p /nix/var/nix/profiles/system --set {system} && \
         systemd-run --wait --collect --quiet --unit=lab-switch \
         --property=StandardOutput=truncate:/var/log/lab-switch.log --property=StandardError=append:/var/log/lab-switch.log \
         {system}/bin/switch-to-configuration switch || {{ tail -n 15 /var/log/lab-switch.log >&2; exit 1; }}"
    );
    println!("{role}: activating");
    root(role, &activate, "", SWITCH_TIMEOUT).map(|_| ())
}

/// Build the current configuration on the workstation and activate it on the guest.
pub fn switch(role: &str) -> Result<()> {
    if !site().lab || std::env::var_os("INFRA_BUILD_LOCAL").is_some() {
        return switch_local(role);
    }
    println!("{role}: building on {BUILD_HOST}");
    let snapshot = export(&site().tfvars, false)?;
    let name = snapshot.file_name().context("snapshot has no name")?.to_string_lossy().into_owned();
    let status = Command::new("timeout")
        .arg(SSH_TIMEOUT.to_string())
        .args(["scp", "-q", "-r", "-F"])
        .arg(repo_root().join(".cache/lab/ssh_config"))
        .args(["-o", "BatchMode=yes"])
        .arg(&snapshot)
        .arg(format!("lab-{BUILD_HOST}:/tmp/"))
        .status()?;
    if !status.success() {
        bail!("copying the configuration to lab-{BUILD_HOST} failed ({status})");
    }
    let build = format!(
        "nix --extra-experimental-features 'nix-command flakes' build --print-out-paths --no-link --no-write-lock-file \
         'path:/tmp/{name}#nixosConfigurations.\"{role}\".config.system.build.toplevel'"
    );
    let system = user(BUILD_HOST, &build, "", SWITCH_TIMEOUT)?.trim().to_string();
    if !system.starts_with("/nix/store/") || system.contains(char::is_whitespace) {
        bail!("the build of {role} produced no store path: {system:?}");
    }
    if role != BUILD_HOST {
        let closure = user(BUILD_HOST, &format!("nix-store -qR {system}"), "", SSH_TIMEOUT)?;
        // Keeps the closure's dependency order, which the import relies on.
        let missing = user(role, "xargs nix-store --check-validity --print-invalid", &closure, SSH_TIMEOUT)?;
        let missing: std::collections::HashSet<&str> = missing.lines().collect();
        let ordered: String = closure.lines().filter(|p| missing.contains(p)).map(|p| format!("{p}\n")).collect();
        println!("{role}: copying {} new store paths", ordered.lines().count());
        if !ordered.is_empty() {
            copy_paths(role, &ordered)?;
        }
    }
    let activate = format!(
        "nix-env -p /nix/var/nix/profiles/system --set {system} && \
         systemd-run --wait --collect --quiet --unit=lab-switch \
         --property=StandardOutput=truncate:/var/log/lab-switch.log --property=StandardError=append:/var/log/lab-switch.log \
         {system}/bin/switch-to-configuration switch || {{ tail -n 15 /var/log/lab-switch.log >&2; exit 1; }}"
    );
    println!("{role}: activating");
    root(role, &activate, "", SWITCH_TIMEOUT).map(|_| ())
}

pub(super) fn wait_for(role: &str, what: &str, probe: &str) -> Result<()> {
    wait_up_to(role, what, probe, 40)
}

/// Like `wait_for`, with a chosen number of tries (about 7 seconds each).
pub(super) fn wait_up_to(role: &str, what: &str, probe: &str, tries: u32) -> Result<()> {
    for _ in 0..tries {
        if root(role, probe, "", 40).is_ok() {
            println!("{role}: {what}");
            return Ok(());
        }
        sleep(Duration::from_secs(6));
    }
    bail!("{role}: timed out waiting for {what}")
}

/// Put Caddy's current root CA into lab.yaml and rebuild the roles that trust it.
pub fn trust_ca() -> Result<()> {
    write_lab_ca()?;
    let roles = configuration()?["lab"]["tls_ca_trusted_nixos_roles"].clone();
    for role in roles.as_array().into_iter().flatten().filter_map(Value::as_str) {
        switch(role)?;
    }
    Ok(())
}

/// Copy Caddy's current root CA into this machine's lab.yaml (and the rendered configuration).
/// `trust-ca` runs on the workstation, so the PC's copy, which builds the real-device test's
/// certificate bundle, needs this too.
pub fn pull_ca() -> Result<()> {
    write_lab_ca()
}

pub(super) fn write_lab_ca() -> Result<()> {
    let compose = "docker-compose -f /var/local/docker/caddy/docker-compose.yml exec -T caddy \
                   cat /data/caddy/pki/authorities/local/root.crt";
    let pem = root("caddy", compose, "", SSH_TIMEOUT)?.replace('\r', "");
    let start = pem.find("-----BEGIN CERTIFICATE-----").context("Caddy returned no certificate")?;
    let end = pem.find("-----END CERTIFICATE-----").context("Caddy returned a truncated certificate")?;
    let pem = &pem[start..end + "-----END CERTIFICATE-----".len()];

    let source = proxmox_dir().join("lab.yaml");
    let yaml = fs::read_to_string(&source)?;
    let key = "tls_ca_certificate: |";
    let from = yaml.find(key).context("lab.yaml has no lab.tls_ca_certificate block")?;
    let block = from + yaml[from..].find('\n').context("truncated lab.yaml")? + 1;
    let first = &yaml[block..];
    let indent = " ".repeat(first.len() - first.trim_start_matches(' ').len());
    let marker = "-----END CERTIFICATE-----";
    let to = block + yaml[block..].find(marker).context("lab.yaml certificate is truncated")? + marker.len();
    let wanted: Vec<_> = pem.lines().map(|line| format!("{indent}{line}")).collect();
    let updated = format!("{}{}{}", &yaml[..block], wanted.join("\n"), &yaml[to..]);
    if updated != yaml {
        fs::write(&source, updated)?;
        println!("lab.yaml: updated the lab CA certificate");
        crate::labconfig::render_default()?;
    }
    Ok(())
}

/// Create a post-quantum age key if there is none. All recipients of a file must be of
/// the same kind, so every lab key is one.
pub(crate) fn ensure_age_key(file: &Path) -> Result<()> {
    if file.is_file() {
        return Ok(());
    }
    fs::create_dir_all(file.parent().context("key directory")?)?;
    let output = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["shell", "nixpkgs#age", "-c", "age-keygen", "-pq", "-o"])
        .arg(file)
        .output()
        .context("run age-keygen")?;
    if !output.status.success() {
        bail!("age-keygen failed for {}: {}", file.display(), String::from_utf8_lossy(&output.stderr));
    }
    fs::set_permissions(file, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Where a guest's SOPS file is, relative to proxmox/.
pub(super) fn role_file(config: &Value, role: &str) -> Result<String> {
    Ok(text(&config["secrets"][role]["encrypted_file"], &format!("secrets.{role}.encrypted_file"))?.to_string())
}

/// Update a guest's SOPS file, encrypted to the lab key and the guest's own key. `current`
/// values replace what is there; `initial` ones are only filled in when missing.
pub(super) fn store_secrets(config: &Value, role: &str, current: &[(&str, String)], initial: &[(&str, String)]) -> Result<()> {
    let file = role_file(config, role)?;
    let exists = proxmox_dir().join(&file).is_file();
    let before = if exists { decrypt(&file)? } else { json!({}) };
    let mut after = before.clone();
    for (key, value) in initial {
        if after[*key].as_str().is_none() {
            after[*key] = json!(value);
        }
    }
    for (key, value) in current {
        after[*key] = json!(value);
    }
    if exists && after == before {
        return Ok(());
    }
    let key = vm_key_file(role)?;
    ensure_age_key(&key)?;
    encrypt_to(&file, &after, &[public_key(&key)?])
}

pub(crate) fn public_key(key: &Path) -> Result<String> {
    fs::read_to_string(key)?
        .lines()
        .find_map(|l| l.strip_prefix("# public key: ").map(str::to_string))
        .with_context(|| format!("{} names no public key", key.display()))
}

/// `systemctl restart`, then wait until every unit is up again.
pub fn restart(role: &str, units: &[String]) -> Result<()> {
    if let Some(unit) = units.iter().find(|u| u.is_empty() || !u.chars().all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))) {
        bail!("{unit} is not a unit name");
    }
    let units = units.join(" ");
    root(role, &format!("set -e; systemctl restart {units}; systemctl is-active {units}"), "", SWITCH_TIMEOUT)?;
    println!("{role}: restarted {units}");
    Ok(())
}
