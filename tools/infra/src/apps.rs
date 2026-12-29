//! Lab application setup over SSH: lab CA trust, Authentik, NetBird, and the Authentik
//! identity provider inside NetBird. Every step is safe to rerun.
//!
//! Secrets live in lab SOPS files, are decrypted in memory, and travel on stdin only.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::{export, proxmox_dir, repo_root};
use crate::site::site;

const SSH_TIMEOUT: u32 = 180;
const SWITCH_TIMEOUT: u32 = 900;
// The lab has its own key and its own generated secrets. It never reads anyone's real
// SOPS files, so everything under lab/secrets/ can be thrown away and recreated.
pub(crate) const LAB_AGE_KEY: &str = "lab-only-age-key.txt";
/// Guests with a SOPS file of their own (lab.yaml `secrets`), in deployment order.
const SECRET_ROLES: [&str; 9] = ["database", "router", "workstation", "caddy", "authentik", "netbird", "forgejo", "garage", "harbor"];

/// A file next to this deployment's age keys.
fn key_file(name: &str) -> Result<PathBuf> {
    Ok(site().keys.join(name))
}

fn admin_key() -> Result<PathBuf> {
    key_file(site().admin_key)
}

/// The guests' bootstrap sudo password.
fn sudo_password() -> Result<String> {
    site().sudo_password()
}

fn configuration() -> Result<Value> {
    site().configuration()
}

fn text<'a>(value: &'a Value, what: &str) -> Result<&'a str> {
    value.as_str().filter(|s| !s.is_empty()).with_context(|| format!("{what} is not set"))
}

fn quote(script: &str) -> String {
    format!("'{}'", script.replace('\'', r"'\''"))
}

fn ssh_command(role: &str, timeout: u32) -> Command {
    site().ssh(role, timeout)
}

pub(crate) fn feed(mut command: Command, input: &[u8]) -> Result<std::process::Output> {
    let mut child = command.stdin(Stdio::piped()).spawn().context("start command")?;
    child.stdin.take().context("no stdin")?.write_all(input)?;
    child.wait_with_output().context("wait for command")
}

/// Run `script` as root on the guest. `input` is what the script reads on stdin.
fn root(role: &str, script: &str, input: &str, timeout: u32) -> Result<String> {
    if site().admin {
        return site().admin_root(role, script, input.len() as u64, &mut input.as_bytes(), timeout);
    }
    let mut command = ssh_command(role, timeout);
    // -k forces the password prompt, so the first input line is never mistaken for data.
    command
        .arg(format!("sudo -k -S -p '' bash -c {}", quote(script)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = feed(command, format!("{}\n{input}", sudo_password()?).as_bytes())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<_> = stderr.lines().rev().take(6).collect();
        bail!("{role}: {} ({})", tail.into_iter().rev().collect::<Vec<_>>().join(" | "), output.status);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Write a file on the guest atomically with the given mode and owner.
fn put(role: &str, path: &str, mode: &str, owner: &str, content: &str) -> Result<()> {
    let script = format!(
        "set -e; install -d -m 0750 $(dirname {path}) 2>/dev/null || true; umask 077; \
         cat > {path}.tmp; chmod {mode} {path}.tmp; chown {owner} {path}.tmp; mv {path}.tmp {path}"
    );
    root(role, &script, content, SSH_TIMEOUT).map(|_| ())
}

pub(crate) fn random(args: &[&str]) -> Result<String> {
    let output = Command::new("openssl").arg("rand").args(args).output().context("run openssl rand")?;
    if !output.status.success() {
        bail!("openssl rand failed");
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn decrypt(relative: &str) -> Result<Value> {
    decrypt_with(&proxmox_dir().join(relative), &admin_key()?)
}

pub(crate) fn decrypt_with(path: &Path, key: &Path) -> Result<Value> {
    let output = Command::new("sops")
        .env("SOPS_AGE_KEY_FILE", key)
        .args(["--decrypt", "--output-type", "json"])
        .arg(path)
        .output()
        .context("run sops --decrypt")?;
    if !output.status.success() {
        bail!("sops could not decrypt {}", path.display());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Encrypt `value` into a lab SOPS file; plaintext only ever passes through a pipe.
fn encrypt(relative: &str, value: &Value) -> Result<()> {
    encrypt_to(relative, value, &[])
}

/// Encrypt to the lab key and any extra recipients, ignoring the repository's .sops.yaml.
fn encrypt_to(relative: &str, value: &Value, extra: &[String]) -> Result<()> {
    let mut recipients = vec![age_recipient()?];
    recipients.extend_from_slice(extra);
    encrypt_for(&proxmox_dir().join(relative), value, &recipients)
}

pub(crate) fn encrypt_for(path: &Path, value: &Value, recipients: &[String]) -> Result<()> {
    fs::create_dir_all(path.parent().context("secrets directory")?)?;
    let mut command = Command::new("sops");
    command
        .args(["--config", "/dev/null", "--encrypt", "--input-type", "json", "--output-type", "yaml", "--age"])
        .arg(recipients.join(","))
        .arg("/dev/stdin")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let output = feed(command, serde_json::to_string(value)?.as_bytes())?;
    if !output.status.success() {
        bail!("sops could not encrypt {}", path.display());
    }
    fs::write(path, output.stdout).with_context(|| format!("write {}", path.display()))
}

/// NetBird's secrets, generating any that do not exist yet.
fn netbird_secrets() -> Result<Value> {
    let path = proxmox_dir().join(site().identity);
    let mut secrets = if path.is_file() { decrypt(site().identity)? } else { json!({}) };
    let mut changed = false;
    for (key, args) in [
        ("oidc_client_secret", ["-hex", "32"]),
        ("ksbh_client_secret", ["-hex", "32"]),
        ("grafana_client_secret", ["-hex", "32"]),
        ("forgejo_client_secret", ["-hex", "32"]),
        ("media_ldap_password", ["-hex", "32"]),
        ("relay_secret", ["-hex", "32"]),
        ("store_encryption_key", ["-base64", "32"]),
        ("owner_password", ["-hex", "24"]),
        ("authentik_admin_password", ["-hex", "24"]),
    ] {
        if secrets[key].as_str().is_none() {
            secrets[key] = json!(random(&args)?);
            changed = true;
        }
    }
    if changed {
        encrypt(site().identity, &secrets)?;
    }
    Ok(secrets)
}

/// Only the workstation evaluates and builds; other guests receive finished store paths.
const BUILD_HOST: &str = "workstation";

/// Run `script` as the recovery user and return its output. `input` goes to its stdin.
fn user(role: &str, script: &str, input: &str, timeout: u32) -> Result<String> {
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
fn copy_paths(target: &str, paths: &str) -> Result<()> {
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

/// Copy a store path closure to the guest, only what it does not have.
fn copy_closure_local(role: &str, system: &str) -> Result<()> {
    let closure = Command::new("nix-store").args(["-qR", system]).output().context("list the closure")?;
    let closure = String::from_utf8_lossy(&closure.stdout).into_owned();
    let missing = user(role, "xargs nix-store --check-validity --print-invalid", &closure, SSH_TIMEOUT)?;
    let missing: std::collections::HashSet<&str> = missing.lines().collect();
    let ordered: Vec<&str> = closure.lines().filter(|p| missing.contains(p)).collect();
    println!("{role}: copying {} new store paths", ordered.len());
    if ordered.is_empty() {
        return Ok(());
    }
    import_paths(role, &ordered)
}

/// Send these store paths from this PC into the guest's store.
fn import_paths(role: &str, paths: &[&str]) -> Result<()> {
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
fn switch_local(role: &str) -> Result<()> {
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

fn activate(role: &str, system: &str) -> Result<()> {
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

fn wait_for(role: &str, what: &str, probe: &str) -> Result<()> {
    wait_up_to(role, what, probe, 40)
}

/// Like `wait_for`, with a chosen number of tries (about 7 seconds each).
fn wait_up_to(role: &str, what: &str, probe: &str, tries: u32) -> Result<()> {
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

fn write_lab_ca() -> Result<()> {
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
fn role_file(config: &Value, role: &str) -> Result<String> {
    Ok(text(&config["secrets"][role]["encrypted_file"], &format!("secrets.{role}.encrypted_file"))?.to_string())
}

/// Update a guest's SOPS file, encrypted to the lab key and the guest's own key. `current`
/// values replace what is there; `initial` ones are only filled in when missing.
fn store_secrets(config: &Value, role: &str, current: &[(&str, String)], initial: &[(&str, String)]) -> Result<()> {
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

/// A bucket and a key of its own on Garage for the metrics backups. The key is made here, sent to
/// Garage on the input of a command and written encrypted; it is never printed.
pub fn metrics_backup_key() -> Result<()> {
    const FILE: &str = "vm-backup.yaml";
    if crate::secretfile::exists(FILE) {
        bail!("delete secrets/{FILE}, and the old key on Garage, first to make a new one");
    }
    let config = crate::config::evaluate(&site().tfvars, "jsonencode(local.configuration)", &[])?;
    let name = config["vms"]["garage"]["name"].as_str().context("vms.garage.name")?;
    // Through Caddy, the way the cluster reaches Garage: the router lets it nowhere near the VM's port.
    let domain = config["public_domain"].as_str().context("public_domain")?;
    let id = format!("GK{}", hex::encode(crate::secretfile::random(12)?));
    let secret = hex::encode(crate::secretfile::random(32)?);
    let script = format!(
        "set -e; read -r id; read -r key; g() {{ docker exec {name} /garage \"$@\" >/dev/null; }}; \
         g bucket info vm-backups 2>/dev/null || g bucket create vm-backups; \
         g key import --yes -n vm-backups \"$id\" \"$key\"; \
         g bucket allow --read --write --owner vm-backups --key \"$id\""
    );
    root("garage", &script, &format!("{id}\n{secret}\n"), SSH_TIMEOUT)?;
    let manifest = json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": {"name": "vm-backup", "namespace": "victoria-metrics"},
        "stringData": {"S3_ENDPOINT": format!("https://garage.s3.{domain}"), "AWS_ACCESS_KEY_ID": id, "AWS_SECRET_ACCESS_KEY": secret},
    });
    crate::secretfile::write(FILE, &serde_yaml::to_string(&manifest)?)
}

/// Mailarr's bucket on Garage, the bucket its nightly copy goes to, and a key for each. Mailarr's
/// own key cannot reach the copy, so nothing Mailarr does can remove it.
pub fn mailarr_storage_key() -> Result<()> {
    const FILE: &str = "mailarr-s3.yaml";
    if crate::secretfile::exists(FILE) {
        bail!("delete secrets/{FILE}, and the old keys on Garage, first to make new ones");
    }
    let config = crate::config::evaluate(&site().tfvars, "jsonencode(local.configuration)", &[])?;
    let name = config["vms"]["garage"]["name"].as_str().context("vms.garage.name")?;
    let key = || -> Result<(String, String)> {
        Ok((format!("GK{}", hex::encode(crate::secretfile::random(12)?)), hex::encode(crate::secretfile::random(32)?)))
    };
    let (id, secret) = key()?;
    let (backup_id, backup_secret) = key()?;
    let script = format!(
        "set -e; read -r id; read -r key; read -r bid; read -r bkey; g() {{ docker exec {name} /garage \"$@\" >/dev/null; }}; \
         for b in mailarr mailarr-backup; do g bucket info $b 2>/dev/null || g bucket create $b; done; \
         g key import --yes -n mailarr \"$id\" \"$key\"; \
         g key import --yes -n mailarr-backup \"$bid\" \"$bkey\"; \
         g bucket allow --read --write mailarr --key \"$id\"; \
         g bucket allow --read mailarr --key \"$bid\"; \
         g bucket allow --read --write mailarr-backup --key \"$bid\""
    );
    root("garage", &script, &format!("{id}\n{secret}\n{backup_id}\n{backup_secret}\n"), SSH_TIMEOUT)?;
    let manifest = json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": {"name": "mailarr-s3", "namespace": "mailarr"},
        "stringData": {"access_key": id, "secret_key": secret, "backup_access_key": backup_id, "backup_secret_key": backup_secret},
    });
    crate::secretfile::write(FILE, &serde_yaml::to_string(&manifest)?)
}

/// Garage keeps its two secrets inside its configuration file, so the whole file is one.
fn garage_toml() -> Result<String> {
    Ok(format!(
        r#"metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "[::]:3901"
rpc_secret = "{}"

[s3_api]
api_bind_addr = "[::]:3900"
s3_region = "garage"
root_domain = ".s3.garage.lab.test"

[s3_web]
bind_addr = "[::]:3902"
root_domain = ".web.garage.lab.test"

[admin]
api_bind_addr = "[::]:3903"
admin_token = "{}"
"#,
        random(&["-hex", "32"])?,
        random(&["-hex", "32"])?,
    ))
}

fn forgejo_env() -> Result<String> {
    Ok(format!(
        "FORGEJO__security__SECRET_KEY={}\n\
         FORGEJO__security__INTERNAL_TOKEN={}\nFORGEJO__oauth2__JWT_SECRET={}\n",
        random(&["-hex", "32"])?,
        random(&["-hex", "32"])?,
        random(&["-hex", "32"])?,
    ))
}

/// The password the database VM sets for an application. SECRET_ROLES lists "database" first,
/// so the file exists by the time an application asks.
fn database_password(config: &Value, owner: &str) -> Result<String> {
    let secrets = decrypt(&role_file(config, "database")?)?;
    let key = format!("{owner}_password");
    Ok(text(&secrets[key.as_str()], &key)?.to_string())
}

fn forgejo_env_with(env: &str, password: &str, login: &str) -> String {
    let mut lines: Vec<&str> = env
        .lines()
        .filter(|line| !line.starts_with("FORGEJO__database__PASSWD=") && !line.starts_with("POSTGRES_PASSWORD=") && !line.starts_with("AUTHENTIK_CLIENT_SECRET="))
        .collect();
    let line = format!("FORGEJO__database__PASSWD={password}");
    let login = format!("AUTHENTIK_CLIENT_SECRET={login}");
    lines.extend([line.as_str(), login.as_str()]);
    lines.join("\n") + "\n"
}

/// Generate whatever lab keys and secrets do not exist yet. Existing ones are kept, so a
/// running lab keeps matching its databases.
pub fn ensure_lab_secrets() -> Result<()> {
    ensure_age_key(&admin_key()?)?;
    let config = configuration()?;
    let netbird = netbird_secrets()?;
    let directory = directory_secrets()?;
    let sssd = format!("SSSD_LDAP_DEFAULT_AUTHTOK={}\n", text(&directory["ldap_bind_password"], "ldap_bind_password")?);
    for role in SECRET_ROLES {
        let mut current: Vec<(&str, String)> = Vec::new();
        let mut initial: Vec<(&str, String)> = Vec::new();
        if config["access"]["ldap"]["enabled_vms"].as_array().into_iter().flatten().any(|v| v == role) {
            current.push(("sssd_env", sssd.clone()));
        }
        // Empty until `enroll` asks NetBird for a key.
        if !matches!(role, "authentik" | "database" | "netbird") {
            initial.push(("netbird_setup_key", String::new()));
        }
        match role {
            "authentik" => {
                let oidc = text(&netbird["oidc_client_secret"], "oidc_client_secret")?;
                let ksbh = text(&netbird["ksbh_client_secret"], "ksbh_client_secret")?;
                let grafana = text(&netbird["grafana_client_secret"], "grafana_client_secret")?;
                let forgejo = text(&netbird["forgejo_client_secret"], "forgejo_client_secret")?;
                let media = text(&netbird["media_ldap_password"], "media_ldap_password")?;
                current.push((
                    "oidc_env",
                    format!(
                        "NETBIRD_OIDC_CLIENT_SECRET={oidc}\nKSBH_OIDC_CLIENT_SECRET={ksbh}\nGRAFANA_OIDC_CLIENT_SECRET={grafana}\nFORGEJO_OIDC_CLIENT_SECRET={forgejo}\nMEDIA_LDAP_PASSWORD={media}\n"
                    ),
                ));
                let admin = text(&netbird["authentik_admin_password"], "authentik_admin_password")?;
                current.push(("bootstrap_env", format!("AUTHENTIK_BOOTSTRAP_PASSWORD={admin}\n")));
                current.push(("postgresql_password", database_password(&config, "authentik")?));
                initial.push(("authentik_secret_key", random(&["-hex", "48"])?));
                initial.push(("step_ca_password", random(&["-hex", "32"])?));
                // Empty until `directory` asks Authentik for the outpost token.
                initial.push(("ldap_outpost_env", String::new()));
            }
            "netbird" => current.push((
                "netbird_env",
                format!(
                    "NB_SETUP_PAT_ENABLED=true\nNB_AUTH_SECRET={}\nNB_STORE_ENCRYPTION_KEY={}\n",
                    text(&netbird["relay_secret"], "relay_secret")?,
                    text(&netbird["store_encryption_key"], "store_encryption_key")?,
                ),
            )),
            "database" => {
                for key in ["authentik_password", "forgejo_password", "harbor_password", "mailu_password", "ksbh_password"] {
                    initial.push((key, random(&["-hex", "24"])?));
                }
            }
            "forgejo" => {
                let file = role_file(&config, role)?;
                let existing = if proxmox_dir().join(&file).is_file() { decrypt(&file)? } else { json!({}) };
                let env = match existing["forgejo_env"].as_str() {
                    Some(env) => env.to_string(),
                    None => forgejo_env()?,
                };
                let login = text(&netbird["forgejo_client_secret"], "forgejo_client_secret")?;
                current.push(("forgejo_env", forgejo_env_with(&env, &database_password(&config, "forgejo")?, login)));
            }
            "garage" => initial.push(("garage_toml", garage_toml()?)),
            "harbor" => {
                current.push(("postgresql_password", database_password(&config, "harbor")?));
                for key in ["redis_password", "admin_password"] {
                    initial.push((key, random(&["-hex", "16"])?));
                }
            }
            _ => {}
        }
        store_secrets(&config, role, &current, &initial)?;
    }
    Ok(())
}

/// Drop every guest's SOPS file and make new ones: for a lab rebuilt from an empty disk.
pub fn reset_lab_secrets() -> Result<()> {
    let config = configuration()?;
    for role in SECRET_ROLES {
        let path = proxmox_dir().join(role_file(&config, role)?);
        if path.is_file() {
            fs::remove_file(&path).with_context(|| format!("delete {}", path.display()))?;
        }
    }
    ensure_lab_secrets()
}

/// Give every guest its age key, once; later boots need nothing from this workstation.
pub fn secrets() -> Result<()> {
    give_secrets(&SECRET_ROLES)
}

/// The same for the named guests.
pub fn give_secrets(roles: &[&str]) -> Result<()> {
    let config = configuration()?;
    for role in roles.iter().copied() {
        install_vm_key(role, &role_file(&config, role)?)?;
        root(role, "if systemctl cat database-setup >/dev/null 2>&1; then systemctl restart database-setup; fi; if systemctl cat sssd >/dev/null 2>&1; then systemctl reset-failed sssd; systemctl restart sssd; fi; systemctl try-restart podman-authentik-worker 2>/dev/null || true", "", SSH_TIMEOUT)?;
        println!("{role}: decrypts its own secrets");
    }
    Ok(())
}

/// Store a value a service has just issued in the guest's SOPS file and deploy it.
fn deliver(config: &Value, role: &str, key: &str, value: String) -> Result<()> {
    store_secrets(config, role, &[(key, value)], &[])?;
    switch(role)?;
    root(role, "systemctl restart sops-install-secrets", "", SSH_TIMEOUT).map(|_| ())
}

/// Where this workstation keeps a VM's age key, so a rebuilt VM keeps the same recipient.
pub(crate) fn vm_key_file(role: &str) -> Result<PathBuf> {
    key_file(&format!("vm-keys/{role}.txt"))
}

/// Give a guest its own age key and let sops-nix decrypt with it. Run after the guest's
/// configuration is active; later boots need nothing from this workstation.
fn install_vm_key(role: &str, encrypted: &str) -> Result<()> {
    let file = vm_key_file(role)?;
    ensure_age_key(&file)?;
    let key = fs::read_to_string(&file)?;
    // Fail here, with the fix, rather than with a guest that cannot decrypt.
    let readable = Command::new("sops")
        .env("SOPS_AGE_KEY_FILE", &file)
        .args(["--decrypt"])
        .arg(proxmox_dir().join(encrypted))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("run sops --decrypt")?;
    if !readable.success() {
        let public = key.lines().find_map(|l| l.strip_prefix("# public key: ")).unwrap_or("?");
        bail!("proxmox/{encrypted} is not encrypted to {role}'s key. Add this recipient and run `sops updatekeys`:\n{public}");
    }
    put(role, "/var/lib/sops-nix/key.txt", "0400", "root:root", &key)?;
    // sops-nix links /run/secrets; a plain directory from before the move to it blocks that.
    root(
        role,
        "[ -L /run/secrets ] || rm -rf /run/secrets; systemctl restart sops-install-secrets && chmod 0700 /var/lib/private",
        "",
        SSH_TIMEOUT,
    )?;
    Ok(())
}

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

fn netbird_url(netbird: &Value) -> Result<String> {
    let address = text(&netbird["address"], "netbird.address")?.split('/').next().unwrap_or_default();
    Ok(format!("http://{address}:{}", netbird["http_port"]))
}

/// Call the NetBird API from the NetBird guest. The token and body go on stdin as curl
/// configuration, so they never appear in a process list.
fn api(base: &str, method: &str, path: &str, token: Option<&str>, body: Option<&Value>) -> Result<(u16, Value)> {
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
const LOGIN_SCRIPT: &str = r#"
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
fn approve(netbird: &Value, token: &str, id: &str) -> Result<()> {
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

const TEST_NAME: &str = "John Doe";

fn directory_secrets() -> Result<Value> {
    let path = proxmox_dir().join(site().directory);
    let mut secrets = if path.is_file() { decrypt(site().directory)? } else { json!({}) };
    let mut changed = false;
    let wanted: &[(&str, [&str; 2])] = if site().lab {
        &[("ldap_bind_password", ["-hex", "32"]), ("test_user_password", ["-hex", "16"]), ("test_user_totp_hex", ["-hex", "20"])]
    } else {
        &[("ldap_bind_password", ["-hex", "32"]), ("first_login_password", ["-hex", "16"])]
    };
    for (key, args) in wanted {
        if secrets[*key].as_str().is_none() {
            secrets[*key] = json!(random(args)?);
            changed = true;
        }
    }
    if changed {
        encrypt(site().directory, &secrets)?;
    }
    Ok(secrets)
}

/// Run Python in Authentik's shell; `input` lines are what it reads with `input()`.
fn authentik_shell(code: &str, input: &str) -> Result<String> {
    root(
        "authentik",
        &format!(
            "out=$(podman exec -i authentik-worker ak shell -c {} 2>&1) || \
             {{ echo \"$out\" | grep -v '^{{' | tail -n 3 >&2; exit 1; }}; echo \"$out\"",
            quote(code)
        ),
        input,
        SSH_TIMEOUT,
    )
}

/// LDAP outpost, the directory reader, an enrolled workstation and a John Doe test account.
pub fn directory() -> Result<()> {
    let config = configuration()?;
    let secrets = directory_secrets()?;
    let ldap = &config["access"]["ldap"];
    let username = text(&config["access"]["username"], "access.username")?;
    let bind_dn = text(&ldap["bind_dn"], "access.ldap.bind_dn")?;
    let reader = bind_dn.strip_prefix("cn=").and_then(|d| d.split(',').next()).context("bind_dn has no cn")?;
    let outpost = text(&ldap["outpost_name"], "access.ldap.outpost_name")?;
    let groups = [
        text(&ldap["login_group"], "access.ldap.login_group")?,
        text(&config["identity"]["groups"]["administrators"], "identity.groups.administrators")?,
    ];
    let domain = text(&config["netbird"]["hostname"], "netbird.hostname")?.split_once('.').map(|(_, d)| d).unwrap_or_default();
    let (name, email) = if site().lab {
        (TEST_NAME.to_string(), "john.doe@lab.test".to_string())
    } else {
        (username.to_string(), format!("{username}@{domain}"))
    };
    let (password, code_key) = if site().lab {
        (text(&secrets["test_user_password"], "test_user_password")?, text(&secrets["test_user_totp_hex"], "test_user_totp_hex")?)
    } else {
        // The person adds their own one-time code after the first login.
        (text(&secrets["first_login_password"], "first_login_password")?, "")
    };
    // The test account takes the one login name whose SSH key the VMs already trust.
    let code = format!(
        r#"
from authentik.core.models import User, Group
from authentik.outposts.models import Outpost
from authentik.stages.authenticator_totp.models import TOTPDevice
from authentik.stages.password import models as password_models
def set_password(user, value):
    # 2026.11 keeps passwords in a device of their own and refuses the old call.
    device = getattr(password_models, "PasswordDevice", None)
    device.set_password(user, value) if device else user.set_password(value)
    user.save()
r = User.objects.get(username={reader:?}); set_password(r, input())
u, _ = User.objects.get_or_create(username={username:?}, defaults={{"name": {name:?}, "email": {email:?}}})
password, key = input(), input()
if not (u.password and u.has_usable_password()): set_password(u, password)
for g in ({g0:?}, {g1:?}):
    Group.objects.get(name=g).users.add(u)

if key: TOTPDevice.objects.update_or_create(user=u, name="lab test", defaults={{"key": key, "confirmed": True}})
print("token=" + Outpost.objects.get(name={outpost:?}).token.key)
"#,
        g0 = groups[0],
        g1 = groups[1],
    );
    let input = format!(
        "{}\n{}\n{}\n",
        text(&secrets["ldap_bind_password"], "ldap_bind_password")?,
        password,
        code_key,
    );
    let output = authentik_shell(&code, &input)?;
    let token = output.lines().find_map(|l| l.strip_prefix("token=")).context("no outpost token")?;
    println!("authentik: directory reader and account '{username}' ({name}) ready");

    deliver(&config, "authentik", "ldap_outpost_env", format!("AUTHENTIK_TOKEN={token}\n"))?;
    root("authentik", "systemctl reset-failed; systemctl restart podman-authentik-ldap", "", SSH_TIMEOUT)?;
    wait_for("authentik", "LDAP outpost active", "sleep 10; systemctl is-active --quiet podman-authentik-ldap")?;

    enable_login("workstation")
}

/// Deploy a guest's configuration and wait until it
/// resolves the lab test user from Authentik.
fn enable_login(role: &str) -> Result<()> {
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
fn remove_default_policy(base: &str, token: &str) -> Result<()> {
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
fn enable_peer_ssh(base: &str, token: &str, name: &str) -> Result<()> {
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
fn device_script() -> Result<String> {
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

/// Let the test account's authenticator accept the next code: resets the replay guard, the
/// throttle and the stored clock drift (codes used late move the drift until the current one
/// is refused).
fn reset_totp(username: &str) -> Result<()> {
    let script = format!(
        r#"
from authentik.stages.authenticator_totp.models import TOTPDevice
d = TOTPDevice.objects.get(user__username={username:?}, name="lab test")
d.last_t = -1; d.drift = 0; d.throttling_failure_count = 0; d.throttling_failure_timestamp = None; d.save()
"#
    );
    authentik_shell(&script, "").map(|_| ())
}

/// The RFC 6238 code (SHA-1, 30 seconds, 6 digits) for a hex key at a Unix time.
fn totp(key_hex: &str, unix_time: u64) -> Result<String> {
    let mut command = Command::new("openssl");
    command
        .args(["dgst", "-sha1", "-mac", "HMAC", "-macopt"])
        .arg(format!("hexkey:{key_hex}"))
        .arg("-binary")
        .stdout(Stdio::piped());
    let mac = feed(command, &(unix_time / 30).to_be_bytes())?.stdout;
    if mac.len() != 20 {
        bail!("openssl did not return a SHA-1 MAC");
    }
    let offset = usize::from(mac[19] & 0x0f);
    let number = u32::from_be_bytes(mac[offset..offset + 4].try_into()?) & 0x7fff_ffff;
    Ok(format!("{:06}", number % 1_000_000))
}

/// The test accounts share one authenticator key. Computed here, at the moment of use:
/// fetched through Authentik's shell, a code could be over a minute old on a busy lab.
fn current_code() -> Result<String> {
    let secrets = directory_secrets()?;
    let key = text(&secrets["test_user_totp_hex"], "test_user_totp_hex")?;
    totp(key, SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn one_time_code(username: &str) -> Result<String> {
    reset_totp(username)?;
    current_code()
}

/// Run a login script on the NetBird guest as the given Authentik user.
fn browser(script: &str, args: &[&str], input: &str) -> Result<std::process::Output> {
    let mut command = ssh_command("netbird", SSH_TIMEOUT);
    let args: Vec<String> = args.iter().map(|a| quote(a)).collect();
    command
        .arg(format!("bash -c {} login {}", quote(script), args.join(" ")))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    feed(command, input.as_bytes())
}

fn group_id(base: &str, token: &str, name: &str) -> Result<String> {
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

/// Switch one account off in Authentik: it cannot sign in, its sessions and tokens are gone, and
/// the LDAP directory stops listing it, so the Linux account disappears too. Reversible.
fn authentik_account(username: &str, active: bool) -> Result<String> {
    let cleanup = if active {
        String::new()
    } else {
        "from authentik.core.models import AuthenticatedSession, Token; AuthenticatedSession.objects.filter(user=u).delete(); Token.objects.filter(user=u).delete(); ".to_string()
    };
    let code = format!(
        "from authentik.core.models import User; u = User.objects.get(username={username:?}); u.is_active = {}; u.save(); {cleanup}print('EMAIL=' + u.email + '|' + u.name)",
        if active { "True" } else { "False" }
    );
    let out = authentik_shell(&code, "")?;
    Ok(out.lines().rev().find_map(|l| l.strip_prefix("EMAIL=")).unwrap_or_default().to_string())
}

/// Block (or unblock) the NetBird user that matches an Authentik account, and on removal delete
/// the devices that user enrolled. Setup-key devices such as servers have no owner and stay.
fn netbird_account(identity: &str, blocked: bool) -> Result<()> {
    let config = configuration()?;
    let base = netbird_url(&config["netbird"])?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token")?;
    let (email, name) = identity.split_once('|').unwrap_or((identity, ""));
    let (status, users) = api(&base, "GET", "/api/users", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird users returned {status}: {users}");
    }
    let found = users.as_array().into_iter().flatten().find(|u| {
        (!email.is_empty() && u["email"].as_str().is_some_and(|e| e.eq_ignore_ascii_case(email)))
            || (!name.is_empty() && u["name"] == name)
    });
    let Some(user) = found else {
        println!("netbird: no user for {email}; they have not signed in there, nothing to change");
        return Ok(());
    };
    let id = user["id"].as_str().context("NetBird user without id")?;
    let body = json!({"role": user["role"], "auto_groups": user["auto_groups"], "is_blocked": blocked});
    let (status, reply) = api(&base, "PUT", &format!("/api/users/{id}"), Some(token), Some(&body))?;
    if status != 200 {
        bail!("{} NetBird user {id} returned {status}: {reply}", if blocked { "blocking" } else { "unblocking" });
    }
    println!("netbird: user {email} {}", if blocked { "blocked" } else { "unblocked" });
    if blocked {
        let (status, peers) = api(&base, "GET", "/api/peers", Some(token), None)?;
        if status != 200 {
            bail!("listing NetBird peers returned {status}: {peers}");
        }
        for peer in peers.as_array().into_iter().flatten().filter(|p| p["user_id"] == id) {
            let peer_id = peer["id"].as_str().context("peer without id")?;
            let (status, reply) = api(&base, "DELETE", &format!("/api/peers/{peer_id}"), Some(token), None)?;
            if status != 200 {
                bail!("deleting peer {peer_id} returned {status}: {reply}");
            }
            println!("netbird: removed device {}", peer["name"].as_str().unwrap_or(peer_id));
        }
    }
    Ok(())
}

/// Take a person off every system in one go, or put them back with `undo`.
pub fn offboard(username: &str, undo: bool) -> Result<()> {
    let identity = authentik_account(username, undo)?;
    println!("authentik: {username} {}", if undo { "active again" } else { "deactivated, sessions and tokens removed" });
    netbird_account(&identity, !undo)
}

/// A hand-made group would hide the Authentik group of the same name.
fn drop_manual_group(base: &str, token: &str, name: &str) -> Result<()> {
    let list = |path: &str| -> Result<Vec<Value>> {
        let (status, reply) = api(base, "GET", path, Some(token), None)?;
        match reply.as_array() {
            Some(items) if status == 200 => Ok(items.clone()),
            _ => bail!("GET {path} returned {status}: {reply}"),
        }
    };
    let expect = |method: &str, path: String, body: Option<Value>| -> Result<()> {
        let (status, reply) = api(base, method, &path, Some(token), body.as_ref())?;
        if status != 200 {
            bail!("{method} {path} returned {status}: {reply}");
        }
        Ok(())
    };
    let groups = list("/api/groups")?;
    let Some(id) = groups.iter().find(|g| g["name"] == name && g["issued"] != "jwt").and_then(|g| g["id"].as_str()) else {
        return Ok(());
    };
    for policy in list("/api/policies")?.iter().filter(|p| p["name"] == "ssh-workstation") {
        expect("DELETE", format!("/api/policies/{}", policy["id"].as_str().context("policy without id")?), None)?;
    }
    for user in list("/api/users")? {
        let held = user["auto_groups"].as_array().cloned().unwrap_or_default();
        if held.iter().any(|g| g == id) {
            let rest: Vec<&Value> = held.iter().filter(|g| *g != id).collect();
            let body = json!({"role": user["role"], "auto_groups": rest, "is_blocked": user["is_blocked"].as_bool().unwrap_or(false)});
            expect("PUT", format!("/api/users/{}", user["id"].as_str().context("user without id")?), Some(body))?;
        }
    }
    expect("DELETE", format!("/api/groups/{id}"), None)?;
    println!("netbird: removed the hand-made group {name}");
    Ok(())
}

const GUESTS: [&str; 5] = ["router", "workstation", "caddy", "authentik", "netbird"];

fn run(command: &mut Command, what: &str) -> Result<Vec<u8>> {
    let output = command.stderr(Stdio::inherit()).output().with_context(|| what.to_string())?;
    if !output.status.success() {
        bail!("{what} failed ({})", output.status);
    }
    Ok(output.stdout)
}

fn age_recipient() -> Result<String> {
    fs::read_to_string(admin_key()?)?
        .lines()
        .find_map(|l| l.strip_prefix("# public key: "))
        .map(str::to_string)
        .context("the lab age key names no public key")
}

/// Keep an encrypted copy of the OpenTofu state on the Proxmox host, so that the PC can
/// rebuild the workstation through the recovery tunnel.
pub fn backup_state() -> Result<()> {
    let copy = site().state_copy;
    let encrypted = run(
        Command::new("sops")
            .args(["--config", "/dev/null", "--encrypt", "--input-type", "binary", "--output-type", "binary", "--age"])
            .arg(age_recipient()?)
            .arg(repo_root().join(site().state)),
        "encrypting the state",
    )?;
    let mut command = ssh_command("pve-recovery", SSH_TIMEOUT);
    command
        .arg(format!("umask 077; mkdir -p $(dirname {copy}) && cat > {copy}.tmp && mv {copy}.tmp {copy}"))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if !feed(command, &encrypted)?.status.success() {
        bail!("copying the state to the Proxmox host failed");
    }
    println!("state: encrypted copy stored on the Proxmox host");
    Ok(())
}

/// Replace the local state with the copy on the Proxmox host, keeping the previous one.
pub fn fetch_state() -> Result<()> {
    let copy = site().state_copy;
    let encrypted = run(ssh_command("pve-recovery", SSH_TIMEOUT).arg(format!("cat {copy}")), "reading the state copy")?;
    let mut command = Command::new("sops");
    command
        .env("SOPS_AGE_KEY_FILE", admin_key()?)
        .args(["--config", "/dev/null", "--decrypt", "--input-type", "binary", "--output-type", "binary", "/dev/stdin"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let output = feed(command, &encrypted)?;
    if !output.status.success() {
        bail!("decrypting the state copy failed");
    }
    let target = repo_root().join(site().state);
    if target.is_file() {
        fs::copy(&target, target.with_extension("tfstate.previous"))?;
    }
    fs::write(&target, output.stdout)?;
    println!("state: fetched from the Proxmox host");
    Ok(())
}

/// One time, from the PC: give the workstation everything it needs to run deployments.
pub fn handoff() -> Result<()> {
    if crate::config::on_workstation() {
        bail!("handoff runs on the PC, not on the workstation");
    }
    // The workstation gets its own administrator key; the PC's key never leaves the PC.
    let public = user(
        "workstation",
        "umask 077; mkdir -p ~/.ssh; test -f ~/.ssh/proxmox-lab-workstation || ssh-keygen -q -t ed25519 -N '' -C infra-workstation -f ~/.ssh/proxmox-lab-workstation; cat ~/.ssh/proxmox-lab-workstation.pub",
        "",
        SSH_TIMEOUT,
    )?;
    let public = public.trim();
    let source = crate::labconfig::source_path();
    let yaml = fs::read_to_string(&source)?;
    if !yaml.contains(public) {
        let marker = "  admin_authorized_keys:\n";
        if !yaml.contains(marker) {
            bail!("lab.yaml has no access.admin_authorized_keys list");
        }
        fs::write(&source, yaml.replacen(marker, &format!("{marker}  - {public}\n"), 1))?;
        crate::labconfig::render_default()?;
        println!("lab.yaml: added the workstation's administrator key");
    }
    // Only guests that exist yet: the PC deploys router and workstation, the rest comes later.
    for role in GUESTS {
        let exists = ssh_command("pve-recovery", SSH_TIMEOUT)
            .arg(format!("qm list | awk 'NR>1 {{print $2}}' | grep -qx {role}"))
            .status()?
            .success();
        if exists {
            switch(role)?;
        } else {
            println!("{role}: no VM yet, left for the workstation");
        }
    }

    crate::lab::check()?;
    let bundle = repo_root().join(".cache/lab/host");
    run(
        Command::new("scp").args(["-q", "-r", "-F"]).arg(repo_root().join(".cache/lab/ssh_config"))
            .arg(bundle.join(".")).arg(repo_root().join("tools/infra/target/release/infra"))
            .arg("lab-pve-recovery:/root/proxmox-host-lab/"),
        "copying the host bundle",
    )?;
    run(
        ssh_command("pve-recovery", SSH_TIMEOUT)
            .arg("cd /root/proxmox-host-lab && bash install-admin-ssh-keys.sh admin-authorized-keys && bash install-tofu-access.sh"),
        "installing the keys on the Proxmox host",
    )?;

    let listing = run(
        Command::new("git").current_dir(repo_root()).args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"]),
        "listing the repository",
    )?;
    let mut files: Vec<u8> = Vec::new();
    for name in listing.split(|b| *b == 0).filter(|n| !n.is_empty() && !n.starts_with(b"proxmox-info/") && !n.starts_with(b"secrets/")) {
        if repo_root().join(String::from_utf8_lossy(name).as_ref()).is_file() {
            files.extend_from_slice(name);
            files.push(0);
        }
    }
    for name in [".git", "proxmox/terraform.tfstate.d"] {
        files.extend_from_slice(name.as_bytes());
        files.push(0);
    }
    let mut tar = Command::new("tar");
    tar.current_dir(repo_root()).args(["-czf", "-", "--null", "-T", "-"]).stdout(Stdio::piped());
    let archive = feed(tar, &files)?;
    if !archive.status.success() {
        bail!("packing the repository failed");
    }
    let mut unpack = ssh_command("workstation", SSH_TIMEOUT);
    unpack.arg("mkdir -p ~/dev/infrastructure ~/.config/proxmox-lab && tar -xzf - -C ~/dev/infrastructure");
    if !feed(unpack, &archive.stdout)?.status.success() {
        bail!("unpacking the repository on the workstation failed");
    }
    for name in [LAB_AGE_KEY, "recovery-password", "recovery-password.hash"] {
        let content = fs::read_to_string(key_file(name)?)?;
        user("workstation", &format!("umask 077; cat > ~/.config/proxmox-lab/{name}"), &content, SSH_TIMEOUT)?;
    }
    for role in SECRET_ROLES {
        let content = fs::read_to_string(vm_key_file(role)?)?;
        user("workstation", &format!("umask 077; mkdir -p ~/.config/proxmox-lab/vm-keys; cat > ~/.config/proxmox-lab/vm-keys/{role}.txt"), &content, SSH_TIMEOUT)?;
    }
    println!("workstation: repository, state and lab secrets copied");

    // Plain files, streamed: a Nix import would hold each multi-gigabyte image in memory.
    let mut images = Vec::new();
    for entry in fs::read_dir(repo_root().join(".cache/lab"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with("-image") && entry.path().is_dir() {
            images.push(format!(".cache/lab/{name}"));
        }
    }
    // Skip images the workstation already holds (same SHA-256 as the selected image), as they are
    // several gigabytes each. A file size is not enough: a rebuilt image often has the same size.
    let held = user(
        "workstation",
        "cd ~/dev/infrastructure/.cache/lab 2>/dev/null && for f in *-image/nixos-*.qcow2; do [ -f \"$f\" ] && echo \"${f%%/*} $(sha256sum \"$f\" | cut -d' ' -f1)\"; done; true",
        "",
        SWITCH_TIMEOUT,
    )
    .unwrap_or_default();
    images.retain(|image| {
        let name = image.rsplit('/').next().unwrap_or_default();
        let role = name.trim_end_matches("-image");
        let selected = crate::labconfig::read_provision().ok().and_then(|p| p["nixos"][role]["image_sha256"].as_str().map(str::to_string));
        let same = selected.is_some_and(|sha| held.lines().any(|l| l.trim() == format!("{name} {sha}")));
        if same {
            println!("workstation: {name} already there, skipped");
        }
        !same
    });
    println!("workstation: copying {} VM images", images.len());
    if !images.is_empty() {
        let mut pack = Command::new("tar")
            .current_dir(repo_root())
            .args(["--dereference", "--sparse", "--mode=u+w", "-cf", "-"])
            .args(&images)
            .stdout(Stdio::piped())
            .spawn()
            .context("start tar")?;
        // The link to the workstation runs at about 25 MB/s whatever the cipher; the images
        // shrink about 3.4 times with zstd, so compress on the PC and unpack on the workstation.
        let mut squeeze = Command::new("zstd")
            .args(["-T0", "-3", "-q"])
            .stdin(Stdio::from(pack.stdout.take().context("no stdout")?))
            .stdout(Stdio::piped())
            .spawn()
            .context("start zstd (install it on the PC)")?;
        let status = ssh_command("workstation", SWITCH_TIMEOUT)
            .arg("zstd -d -q | tar -xf - -C ~/dev/infrastructure")
            .stdin(Stdio::from(squeeze.stdout.take().context("no stdout")?))
            .status()?;
        let squeezed = squeeze.wait()?.success();
        if !pack.wait()?.success() || !squeezed || !status.success() {
            bail!("copying the images to the workstation failed");
        }
    }
    user(
        "workstation",
        "cd ~/dev/infrastructure && export MISE_YES=1 && mise trust -q && mise install opentofu sops rust jq >/dev/null && mise exec -- cargo build --release --manifest-path tools/infra/Cargo.toml 2>&1 | tail -n 3 && mise exec -- tofu -chdir=proxmox init -backend=false -lockfile=readonly -input=false 2>&1 | tail -n 3",
        "",
        SWITCH_TIMEOUT,
    )?;
    // The rendered configuration is git-ignored, so it is not in the copy: regenerate it from the
    // copied lab.yaml, or every deploy from the workstation keeps using the old values.
    user(
        "workstation",
        "cd ~/dev/infrastructure && export PATH=$HOME/.local/share/mise/shims:$PATH && tools/infra/target/release/infra config-render",
        "",
        SSH_TIMEOUT,
    )?;
    println!("workstation: tools installed, the infra CLI built and the configuration rendered");
    Ok(())
}

// ---- A real device outside the lab: the NetBird client on this PC (WSL) ----

const WSL_DIR: &str = "/var/lib/netbird-lab";
const WSL_SOCKET: &str = "/var/run/netbird-lab.sock";
const WSL_ADDRESS: &str = "127.0.0.3";

fn wsl_files() -> PathBuf {
    repo_root().join(".cache/lab/nb-wsl")
}

/// The same client version the lab VMs run, built by Nix from the repository's pinned nixpkgs.
fn wsl_client() -> Result<PathBuf> {
    let output = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes", "build", "path:proxmox#nixosConfigurations.workstation.pkgs.netbird", "--no-link", "--print-out-paths"])
        .current_dir(repo_root())
        .output()
        .context("running nix")?;
    if !output.status.success() {
        bail!("building the NetBird client failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let out = String::from_utf8_lossy(&output.stdout);
    let path = out.lines().next().context("nix printed no path")?;
    Ok(Path::new(path).join("bin/netbird"))
}

/// Write the two scripts that need root and print how to run them. The client daemon runs
/// as root (it creates a network device); everything else in the test runs as you.
pub fn wsl_setup() -> Result<()> {
    let (up, down) = write_wsl_scripts()?;
    println!("Written. In your own terminal run (adds a hosts line, starts the client daemon as root):");
    println!("  sudo bash {}", up.display());
    println!("Afterwards run `infra lab-apps wsl-test`. To undo everything:");
    println!("  sudo bash {}", down.display());
    Ok(())
}

fn write_wsl_scripts() -> Result<(PathBuf, PathBuf)> {
    let config = configuration()?;
    let authority = text(&config["lab"]["tls_ca_certificate"], "lab.tls_ca_certificate")?;
    let netbird = text(&config["netbird"]["hostname"], "netbird.hostname")?;
    let authentik = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let dir = wsl_files();
    fs::create_dir_all(&dir)?;
    let system = fs::read_to_string("/etc/ssl/certs/ca-certificates.crt").context("reading the system CA bundle")?;
    let bundle = dir.join("ca-bundle.pem");
    fs::write(&bundle, format!("{system}\n{authority}\n"))?;
    let client = wsl_client()?;
    let up = format!(
        "set -eu\n\
         grep -q '# lab-wsl-peer' /etc/hosts || echo '{WSL_ADDRESS} {netbird} {authentik} # lab-wsl-peer' >> /etc/hosts\n\
         mkdir -p {WSL_DIR}\n\
         if [ -s {WSL_DIR}/pid ] && kill -0 \"$(cat {WSL_DIR}/pid)\" 2>/dev/null; then echo 'already running'; else\n\
           NB_DISABLE_EBPF_WG_PROXY=true SSL_CERT_FILE={bundle} setsid nohup {client} service run --config {WSL_DIR}/config.json --log-file {WSL_DIR}/client.log --daemon-addr unix://{WSL_SOCKET} >/dev/null 2>&1 &\n\
           echo $! > {WSL_DIR}/pid\n\
         fi\n\
         for i in $(seq 20); do [ -S {WSL_SOCKET} ] && break; sleep 1; done\n\
         [ -S {WSL_SOCKET} ] || {{ echo 'the client daemon did not start; see {WSL_DIR}/client.log'; exit 1; }}\n\
         chmod 666 {WSL_SOCKET}\n\
         echo 'NetBird client daemon is running'\n",
        bundle = bundle.display(),
        client = client.display(),
    );
    let down = format!(
        "set -u\n\
         [ -s {WSL_DIR}/pid ] && kill \"$(cat {WSL_DIR}/pid)\" 2>/dev/null || true\n\
         sleep 1\n\
         sed -i '/# lab-wsl-peer/d' /etc/hosts\n\
         rm -rf {WSL_DIR} {WSL_SOCKET}\n\
         echo 'NetBird client daemon stopped and its files and hosts lines removed'\n"
    );
    fs::write(dir.join("up.sh"), up)?;
    fs::write(dir.join("down.sh"), down)?;
    Ok((dir.join("up.sh"), dir.join("down.sh")))
}

/// Run one of the root scripts with `sudo`, on the caller's terminal so the password prompt works.
fn sudo_script(script: &Path) -> Result<()> {
    let status = Command::new("sudo").arg("bash").arg(script).status().context("running sudo")?;
    if !status.success() {
        bail!("sudo bash {} failed ({status})", script.display());
    }
    Ok(())
}

fn first_login_url(log: &Path) -> Option<String> {
    let text = fs::read_to_string(log).ok()?;
    text.split_whitespace()
        .find(|word| word.starts_with("https://") && word.contains("user_code="))
        .map(|word| word.trim_end_matches(|c: char| !c.is_ascii_alphanumeric()).to_string())
}

/// Start a client command in the background, wait for its login link, complete the login as the
/// lab test user, and return what the command printed once it ends.
fn client_with_login(client: &Path, args: &[&str], name: &str, sign_in: &dyn Fn(&str) -> Result<()>, limit: u64) -> Result<String> {
    client_run(client, args, name, sign_in, limit, None)
}

/// Like `client_with_login`, but also sends a line to the command's standard input. The line is
/// made only after the sign-in has finished, so a one-time code in it is still fresh.
fn client_with_input(client: &Path, args: &[&str], name: &str, sign_in: &dyn Fn(&str) -> Result<()>, limit: u64, input: &dyn Fn() -> Result<String>) -> Result<String> {
    client_run(client, args, name, sign_in, limit, Some(input))
}

fn client_run(client: &Path, args: &[&str], name: &str, sign_in: &dyn Fn(&str) -> Result<()>, limit: u64, input: Option<&dyn Fn() -> Result<String>>) -> Result<String> {
    let log = wsl_files().join(format!("{name}.log"));
    let file = fs::File::create(&log)?;
    // `netbird ssh` parses its own flags and ignores --daemon-addr; the variable works for every command.
    let mut child = Command::new(client)
        .env("NB_DAEMON_ADDR", format!("unix://{WSL_SOCKET}"))
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(file.try_clone()?)
        .stderr(file)
        .spawn()
        .with_context(|| format!("starting {name}"))?;
    let started = std::time::Instant::now();
    let mut signed_in = false;
    let mut pending = child.stdin.take();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if !signed_in {
            if let Some(url) = first_login_url(&log) {
                signed_in = true;
                sign_in(&url)?;
            }
        }
        if signed_in && pending.is_some() && fs::read_to_string(&log).unwrap_or_default().contains("Authentication successful") {
            if let (Some(mut stdin), Some(make)) = (pending.take(), input) {
                std::io::Write::write_all(&mut stdin, make()?.as_bytes())?;
            }
        }
        if started.elapsed().as_secs() > limit {
            let _ = child.kill();
            bail!("{name} did not finish within {limit}s:\n{}", fs::read_to_string(&log).unwrap_or_default());
        }
        sleep(Duration::from_secs(1));
    };
    let text = fs::read_to_string(&log).unwrap_or_default();
    if !status.success() && !text.contains("uid=") {
        println!("  {name} ended with {status}");
    }
    Ok(text)
}

/// Join the lab's NetBird from this PC as the lab test user, through the lab's public
/// Caddy address, and open an SSH session to the workstation over the overlay.
pub fn wsl_test(keep: bool, target: &str) -> Result<()> {
    let (up, down) = write_wsl_scripts()?;
    let started_here = !Path::new(WSL_SOCKET).exists();
    if started_here {
        println!("starting the NetBird client daemon (asks for your sudo password once)");
        sudo_script(&up)?;
    }
    let result = wsl_run(target);
    if started_here && !keep {
        if let Err(error) = sudo_script(&down) {
            println!("cleanup failed: {error:#}");
        }
    }
    result
}

fn wsl_run(role: &str) -> Result<()> {
    let client = wsl_client()?;
    let config = configuration()?;
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token")?;
    let directory = directory_secrets()?;
    let username = text(&config["access"]["username"], "access.username")?;
    let password = text(&directory["test_user_password"], "test_user_password")?;
    let host = text(&netbird["hostname"], "netbird.hostname")?;
    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let script = device_script()?;
    // The client gives a sign-in about 30 seconds. Reading a code from Authentik takes a
    // good part of that, so it is fetched before the command that asks for the sign-in.
    let ready = std::cell::RefCell::new(None::<String>);
    let prefetch = || -> Result<()> {
        ready.replace(Some(one_time_code(username)?));
        Ok(())
    };
    let sign_in = |url: &str| -> Result<()> {
        let code = match ready.take() {
            Some(code) => code,
            None => one_time_code(username)?,
        };
        let credentials = format!("{password}\n{code}\n");
        let output = browser(&script, &[host, public, username, url], &credentials)?;
        println!("  login: {}", String::from_utf8_lossy(&output.stdout).trim());
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(())
    };

    let management = format!("https://{host}");
    prefetch()?;
    let up = client_with_login(&client, &["up", "--management-url", &management, "--no-browser", "--hostname", "wsl-pc"], "up", &sign_in, 150)?;
    println!("netbird up: {}", up.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default());
    let status = Command::new(&client).arg("--daemon-addr").arg(format!("unix://{WSL_SOCKET}")).args(["status", "-d"]).output()?;
    let status = String::from_utf8_lossy(&status.stdout).into_owned();
    for line in status.lines().filter(|l| ["Management:", "Signal:", "NetBird IP:", "Connection type:", "Peers count:", "workstation"].iter().any(|k| l.contains(k))) {
        println!("  {}", line.trim());
    }
    if !status.contains("Management: Connected") {
        bail!("the PC did not connect to NetBird:\n{status}");
    }

    let (code, peers) = api(&base, "GET", "/api/peers", Some(token), None)?;
    if code != 200 {
        bail!("listing NetBird peers returned {code}: {peers}");
    }
    let peers = peers.as_array().cloned().unwrap_or_default();
    let mine = peers.iter().find(|p| p["name"] == "wsl-pc").context("the PC is not a NetBird peer")?;
    let groups: Vec<&str> = mine["groups"].as_array().into_iter().flatten().filter_map(|g| g["name"].as_str()).collect();
    println!("netbird: this PC is peer wsl-pc, in groups {groups:?}");
    let target = peers.iter().find(|p| p["name"] == role).and_then(|p| p["ip"].as_str()).with_context(|| format!("{role} is not a NetBird peer"))?;
    ssh_policy(role)?;

    // A policy created a moment ago takes a little while to reach both ends and for the first
    // connection to come up, so a refusal to connect is retried.
    let mut ssh = String::new();
    for attempt in 1..=5 {
        prefetch()?;
        ssh = client_with_login(&client, &["ssh", "--no-browser", &format!("{username}@{target}"), "id"], "ssh", &sign_in, 150)?;
        if ssh.contains("uid=") || !(ssh.contains("no route to host") || ssh.contains("i/o timeout")) {
            break;
        }
        println!("  no connection to {role} yet (attempt {attempt} of 5); waiting");
        sleep(Duration::from_secs(20));
    }
    match ssh.lines().find(|l| l.contains("uid=")) {
        Some(line) => println!("netbird ssh from this PC to {role} as {username}: ok\n  {}", line.trim()),
        None => bail!("SSH from this PC did not work:\n{ssh}"),
    }

    // sudo inside the NetBird session: the Authentik password and a one-time code, wrong code first.
    let password = text(&directory_secrets()?["test_user_password"], "test_user_password")?.to_string();
    let target_login = format!("{username}@{target}");
    let sudo = |wrong: bool, name: &str| -> Result<String> {
        let line = || -> Result<String> {
            let code = if wrong { "000000".to_string() } else { one_time_code(username)? };
            Ok(format!("{password};{code}\n"))
        };
        prefetch()?;
        let out = client_with_input(&client, &["ssh", "--no-browser", "-t", &target_login, "sudo -k -S -p '' id -un"], name, &sign_in, 150, &line);
        // A terminal echoes what was typed, so the log would hold the password.
        let _ = fs::remove_file(wsl_files().join(format!("{name}.log")));
        out
    };
    let refused = sudo(true, "sudo-wrong")?;
    if refused.lines().any(|l| l.trim() == "root") {
        bail!("sudo accepted a wrong one-time code over NetBird SSH");
    }
    println!("netbird ssh to {role}: sudo with a wrong code refused");
    sleep(Duration::from_secs(5));
    let accepted = sudo(false, "sudo-right")?;
    if !accepted.lines().any(|l| l.trim() == "root") {
        bail!("sudo with the right code did not work over NetBird SSH:\n{accepted}");
    }
    println!("netbird ssh to {role}: sudo with password and code: ok, running as root");
    Ok(())
}

/// Lab: bring up the single Talos node. It has a static address, the router as DNS and the internal
/// domain from a Proxmox cloud-init drive (Talos nocloud platform); there is no DHCP anywhere.
/// Generate the machine config (VIP, Authentik OIDC for the API server), apply it, bootstrap, fetch
/// the admin kubeconfig and wait for the node to be Ready.
pub fn talos() -> Result<()> {
    let config = configuration()?;
    let talos = &config["talos"];
    let (_name, node) = talos["nodes"].as_object().and_then(|nodes| nodes.iter().find(|(_, n)| n["started"] == true)).context("no started Talos node in lab.yaml")?;
    let address = text(&node["address"], "talos node address")?.to_string();
    let vip = text(&talos["control_plane_vip"], "talos.control_plane_vip")?.to_string();
    let k8s = &config["networks"]["k8s"];
    let gateway = text(&k8s["address"], "networks.k8s.address")?.split('/').next().unwrap_or_default().to_string();
    let prefix = text(&k8s["cidr"], "networks.k8s.cidr")?.split('/').nth(1).unwrap_or("24").to_string();
    let dir = repo_root().join(".cache/lab/talos-cluster");
    fs::create_dir_all(&dir)?;

    // The PC reaches the node through the router: forward the Talos and Kubernetes APIs.
    let mut forward = Command::new("ssh")
        .args(["-F"])
        .arg(repo_root().join(".cache/lab/ssh_config"))
        .args(["-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-N"])
        .args(["-L", &format!("127.0.0.1:50000:{address}:50000"), "-L", &format!("127.0.0.1:6443:{vip}:6443")])
        .arg("lab-router")
        .stdin(Stdio::null())
        .spawn()
        .context("start the port forward")?;
    // The first request must not beat the forward, or a configured node looks unconfigured.
    sleep(Duration::from_secs(3));
    let result = talos_bootstrap(&config, &dir, &address, &vip, &gateway, &prefix);
    let _ = forward.kill();
    let _ = forward.wait();
    result
}

fn talosctl(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("talosctl")
        .args(["--talosconfig"])
        .arg(dir.join("talosconfig"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("run talosctl")?;
    if !output.status.success() {
        bail!("talosctl {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn talos_retry(what: &str, tries: u32, mut attempt: impl FnMut() -> Result<String>) -> Result<String> {
    let mut last = String::new();
    for _ in 0..tries {
        match attempt() {
            Ok(out) => return Ok(out),
            Err(error) => last = format!("{error:#}"),
        }
        sleep(Duration::from_secs(10));
    }
    bail!("timed out waiting for {what}: {last}")
}

fn talos_bootstrap(config: &Value, dir: &Path, address: &str, vip: &str, gateway: &str, prefix: &str) -> Result<()> {
    let talos = &config["talos"];
    let identity = &config["identity"]["kubernetes"];
    let issuer = format!(
        "https://{}/application/o/{}/",
        text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?,
        text(&identity["slug"], "identity.kubernetes.slug")?
    );
    let ca = text(&config["lab"]["tls_ca_certificate"], "lab.tls_ca_certificate")?;
    let installer = text(&talos["installer_image"], "talos.installer_image")?;
    let mac = text(&config["talos"]["nodes"].as_object().and_then(|n| n.values().find(|n| n["started"] == true)).map(|n| n["mac"].clone()).unwrap_or_default(), "talos node mac")?.to_string();
    let disk = text(&talos["install_disk"], "talos.install_disk")?;
    let version = text(&talos["version"], "talos.version")?;
    let cluster = text(&identity["cluster_name"], "identity.kubernetes.cluster_name")?;
    let (client_id, user_prefix, groups_prefix) = (
        text(&identity["client_id"], "identity.kubernetes.client_id")?,
        text(&identity["username_prefix"], "username_prefix")?,
        text(&identity["groups_prefix"], "groups_prefix")?,
    );

    // 1. Wait until the node answers in maintenance mode (booted from the ISO, leased its address).
    // A rerun finds the node already configured with our secrets: then the secure API answers.
    let secure = dir.join("talosconfig").exists() && talosctl(dir, &["-e", "127.0.0.1", "-n", address, "version"]).is_ok();
    println!("waiting for Talos {version} on {address} ({})", if secure { "already configured" } else { "maintenance mode" });
    if !secure {
        talos_retry("the Talos maintenance API", 60, || {
            let out = Command::new("talosctl").args(["-n", "127.0.0.1", "get", "disks", "--insecure"]).stdin(Stdio::null()).output()?;
            if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { bail!("{}", String::from_utf8_lossy(&out.stderr).trim()) }
        })?;
    }

    // 2. Machine config.
    if !dir.join("secrets.yaml").exists() {
        let status = Command::new("talosctl").args(["gen", "secrets", "-o"]).arg(dir.join("secrets.yaml")).status()?;
        if !status.success() {
            bail!("talosctl gen secrets failed");
        }
    }
    // Talos 1.14 splits the config into documents: the old v1alpha1 fields for install, hostname,
    // nameservers, cluster network and the API server conflict with them, so those use documents.
    let patch = format!(
        r#"machine:
  network:
    interfaces:
      - deviceSelector:
          hardwareAddr: "{mac}"
        addresses: ["{address}/{prefix}"]
        routes:
          - network: 0.0.0.0/0
            gateway: {gateway}
        vip:
          ip: {vip}
---
apiVersion: v1alpha1
kind: UnattendedInstallConfig
installer:
  image: {installer}
provisioning:
  diskSelector:
    match: disk.dev_path == "{disk}"
  wipe: false
---
apiVersion: v1alpha1
kind: HostnameConfig
auto: "off"
hostname: talos-01
---
apiVersion: v1alpha1
kind: ResolverConfig
nameservers:
  - address: {gateway}
---
apiVersion: v1alpha1
kind: TimeSyncConfig
ntp:
  servers:
    - pool.ntp.org
---
apiVersion: v1alpha1
kind: KubeNetworkConfig
podSubnets: ["{pods}"]
serviceSubnets: ["{services}"]
---
apiVersion: v1alpha1
kind: KubeAuthenticationConfig
configuration:
  anonymous:
    enabled: true
    conditions:
      - path: /livez
      - path: /readyz
      - path: /healthz
  jwt:
    - issuer:
        url: {issuer}
        audiences: ["{client_id}"]
        certificateAuthority: |
{ca_indented}
      claimMappings:
        username:
          claim: sub
          prefix: "{user_prefix}"
        groups:
          claim: groups
          prefix: "{groups_prefix}"
"#,
        ca_indented = ca.lines().map(|l| format!("          {l}")).collect::<Vec<_>>().join("\n"),
        pods = text(&talos["pod_cidr"], "talos.pod_cidr")?,
        services = text(&talos["service_cidr"], "talos.service_cidr")?,
    );
    fs::write(dir.join("patch.yaml"), patch)?;
    let status = Command::new("talosctl")
        .args(["gen", "config", cluster, &format!("https://{vip}:6443"), "--with-secrets"])
        .arg(dir.join("secrets.yaml"))
        .args(["--additional-sans", &format!("127.0.0.1,{address},{vip}"), "--config-patch"])
        .arg(format!("@{}", dir.join("patch.yaml").display()))
        .arg("--config-patch")
        .arg(format!("@{}", proxmox_dir().join("vms/talos/longhorn.yaml").display()))
        .arg("--config-patch")
        .arg(format!("@{}", proxmox_dir().join("vms/talos/control-plane-workloads.yaml").display()))
        .arg("--config-patch")
        .arg(format!("@{}", proxmox_dir().join("vms/talos/no-flannel.yaml").display()))
        .args(["--kubernetes-version", "1.36.8", "--output-dir"])
        .arg(dir)
        .arg("--force")
        .stderr(Stdio::inherit())
        .status()?;
    if !status.success() {
        bail!("talosctl gen config failed");
    }

    // 3. Apply (installs to disk and reboots), then bootstrap etcd and fetch the admin kubeconfig.
    println!("applying the machine config; the node installs Talos and reboots");
    let mut apply = Command::new("talosctl");
    if secure {
        apply.arg("--talosconfig").arg(dir.join("talosconfig")).args(["apply-config", "-e", "127.0.0.1", "-n", address, "-f"]);
    } else {
        apply.args(["apply-config", "--insecure", "-n", "127.0.0.1", "-f"]);
    }
    apply.arg(dir.join("controlplane.yaml")).stdin(Stdio::null());
    // The client certificate starts at the second it was made. If the node's clock is a moment behind,
    // Talos answers "expired certificate" (Go uses that alert for not-yet-valid too): wait and retry.
    let mut tries = 0;
    loop {
        let reply = apply.output()?;
        if reply.status.success() {
            break;
        }
        let why = String::from_utf8_lossy(&reply.stderr).trim().to_string();
        tries += 1;
        if tries >= 8 || !why.contains("expired certificate") {
            bail!("apply-config failed: {why}");
        }
        sleep(Duration::from_secs(10));
    }
    talos_retry("the installed Talos API", 90, || talosctl(dir, &["-e", "127.0.0.1", "-n", address, "version"]))?;
    // etcd is not ready for bootstrap right after the install reboot; retry until it accepts the
    // request. The old code ignored this error and waited 20 minutes for an API that never started.
    // A rerun finds etcd already bootstrapped, which is fine.
    talos_retry("etcd bootstrap", 30, || match talosctl(dir, &["-e", "127.0.0.1", "-n", address, "bootstrap"]) {
        Err(error) if format!("{error:#}").contains("AlreadyExists") => Ok(String::new()),
        other => other,
    })?;
    println!("bootstrapped; waiting for the Kubernetes API");
    talos_retry("the Kubernetes API", 90, || {
        talosctl(dir, &["-e", "127.0.0.1", "-n", address, "kubeconfig", "--force", &dir.join("kubeconfig").display().to_string()])?;
        let kube = fs::read_to_string(dir.join("kubeconfig"))?;
        fs::write(dir.join("kubeconfig"), kube.replace(&format!("https://{vip}:6443"), "https://127.0.0.1:6443"))?;
        let out = Command::new("kubectl").args(["--kubeconfig"]).arg(dir.join("kubeconfig")).args(["get", "nodes", "--no-headers"]).output()?;
        if out.status.success() && !out.stdout.is_empty() {
            Ok(String::new())
        } else {
            bail!("no node yet: {}", String::from_utf8_lossy(&out.stderr).trim())
        }
    })?;
    // There is no built-in pod network: the node stays NotReady until Cilium runs.
    crate::cilium::install(&dir.join("kubeconfig")).context("install Cilium")?;
    talos_retry("the node to be Ready", 60, || {
        let out = Command::new("kubectl").args(["--kubeconfig"]).arg(dir.join("kubeconfig")).args(["get", "nodes", "--no-headers"]).output()?;
        if out.status.success() && String::from_utf8_lossy(&out.stdout).contains(" Ready") {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            bail!("not ready: {}", String::from_utf8_lossy(&out.stderr).trim())
        }
    })
    .and_then(|nodes| {
        // Cluster-admin for the Authentik administrators group only (the same binding as vms/talos/access.nix).
        let binding = format!("apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRoleBinding\nmetadata:\n  name: authentik-administrators\nroleRef:\n  apiGroup: rbac.authorization.k8s.io\n  kind: ClusterRole\n  name: cluster-admin\nsubjects:\n  - apiGroup: rbac.authorization.k8s.io\n    kind: Group\n    name: {groups_prefix}{admins}\n", admins = text(&config["identity"]["groups"]["administrators"], "identity.groups.administrators")?);
        let mut apply = Command::new("kubectl").args(["--kubeconfig"]).arg(dir.join("kubeconfig")).args(["apply", "-f", "-"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
        apply.stdin.take().context("no stdin")?.write_all(binding.as_bytes())?;
        if !apply.wait()?.success() {
            bail!("could not create the administrators ClusterRoleBinding");
        }
        println!("kubernetes: {}", nodes.trim());
        Ok(())
    })
}

/// Authorization-code login against the Authentik application of a public OIDC client, driven the
/// way a browser would. Prints `id_token=...`; fails with Authentik's reason when it is refused.
const KUBE_LOGIN: &str = r#"
set -euo pipefail
ak=https://$1; user=$2; client=$3; redirect=$4
IFS= read -r password
IFS= read -r code || code=
export user
d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
req() { curl -sS --max-time 20 -c "$d/jar" -b "$d/jar" "$@"; }
hop() { req -o "$d/page" -w '%{redirect_url}' "$1"; }
fail() { echo "login failed: $1" >&2; exit 1; }
b64url() { base64 -w0 | tr '+/' '-_' | tr -d '='; }
verifier=$(head -c 32 /dev/urandom | b64url)
challenge=$(printf "$(printf %s "$verifier" | sha256sum | cut -c1-64 | sed 's/../\\x&/g')" | b64url)
enc=$(jq -rn --arg r "$redirect" '$r|@uri')
absolute() { [[ $1 == /* ]] && echo "$ak$1" || echo "$1"; }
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
  fail "Authentik flow $1 did not finish"
}
url=$(hop "$ak/application/o/authorize/?client_id=$client&redirect_uri=$enc&response_type=code&scope=openid+profile+email+groups&state=lab&code_challenge=$challenge&code_challenge_method=S256")
url=$(absolute "$url")
[[ $url == */if/flow/* ]] || fail "Authentik did not start a login flow: ${url:-nothing}"
for i in 1 2 3 4 5 6 7 8; do
  if [[ $url == */if/flow/* ]]; then url=$(absolute "$(run_flow "$url")"); continue; fi
  [[ $url == "$redirect"* ]] && break
  next=$(hop "$url")
  if [[ -z $next ]]; then
    msg=$(sed -e '/<style/,/<\/style>/d' -e 's/<[^>]*>/ /g' "$d/page" | tr -s ' \n' ' ' | head -c 160)
    fail "Authentik refused the application: ${msg:-no reason given}"
  fi
  url=$(absolute "$next")
done
[[ $url == "$redirect"* ]] || fail "stopped at ${url%%\?*}"
authcode=$(grep -oE '[?&]code=[^&]+' <<<"$url" | cut -d= -f2) || fail "no authorization code"
tokens=$(printf 'grant_type=authorization_code&client_id=%s&code=%s&redirect_uri=%s&code_verifier=%s' "$client" "$authcode" "$enc" "$verifier" | req --data-binary @- "$ak/application/o/token/")
id=$(jq -r '.id_token // empty' <<<"$tokens")
[[ -n $id ]] || fail "no token: $(jq -c . <<<"$tokens" | head -c 200)"
echo "id_token=$id"
"#;

struct Account {
    name: &'static str,
    /// Authentik groups by their key in `identity.groups` (plus the generic Linux login group).
    groups: &'static [&'static str],
}

const MATRIX_ACCOUNTS: [Account; 5] = [
    Account { name: "lab-admin", groups: &["administrators"] },
    Account { name: "lab-tech", groups: &["technical"] },
    Account { name: "lab-family", groups: &["family"] },
    Account { name: "lab-friend", groups: &["friends"] },
    Account { name: "lab-nobody", groups: &[] },
];

/// Accounts in each Authentik group, then check what each can and cannot reach: Linux login and sudo
/// on every guest with directory login, NetBird SSH, the Kubernetes API (network path, Authentik
/// token and RBAC). Every expectation is derived from lab.yaml; any mismatch fails the step.
pub fn access_matrix() -> Result<()> {
    let config = configuration()?;
    let secrets = directory_secrets()?;
    let password = text(&secrets["test_user_password"], "test_user_password")?;
    let key = text(&secrets["test_user_totp_hex"], "test_user_totp_hex")?;
    let groups = &config["identity"]["groups"];
    let group_name = |k: &str| -> Result<String> { Ok(text(&groups[k], &format!("identity.groups.{k}"))?.to_string()) };
    let generic = text(&config["access"]["ldap"]["login_group"], "access.ldap.login_group")?.to_string();

    // 1. Accounts. They share the lab password and authenticator key (lab data only).
    let mut wanted = Vec::new();
    for account in &MATRIX_ACCOUNTS {
        let mut names: Vec<String> = account.groups.iter().map(|k| group_name(k)).collect::<Result<_>>()?;
        if !names.is_empty() {
            names.push(generic.clone());
        }
        wanted.push(json!({"name": account.name, "groups": names}));
    }
    let code = r#"
import json
from authentik.core.models import User, Group
from authentik.stages.authenticator_totp.models import TOTPDevice
from authentik.stages.password import models as password_models
def set_password(user, value):
    # 2026.11 keeps passwords in a device of their own and refuses the old call.
    device = getattr(password_models, "PasswordDevice", None)
    device.set_password(user, value) if device else user.set_password(value)
    user.save()
password, key, spec = input(), input(), json.loads(input())
for item in spec:
    u, _ = User.objects.get_or_create(username=item["name"], defaults={"name": item["name"], "email": item["name"] + "@lab.test"})
    u.is_active = True
    set_password(u, password)
    u.save()
    gs = [Group.objects.get_or_create(name=g)[0] for g in item["groups"]]
    u.ak_groups.set(gs)
    TOTPDevice.objects.update_or_create(user=u, name="lab test", defaults={"key": key, "confirmed": True})
print("accounts ok")
"#;
    authentik_shell(code, &format!("{password}\n{key}\n{}\n", Value::Array(wanted)))?;
    println!("authentik: accounts ready: {}", MATRIX_ACCOUNTS.iter().map(|a| format!("{} [{}]", a.name, a.groups.join(","))).collect::<Vec<_>>().join(", "));

    let member = |account: &Account, wanted_groups: &Value| -> bool {
        let wanted: Vec<&str> = wanted_groups.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        account.groups.iter().any(|k| groups[k].as_str().is_some_and(|g| wanted.contains(&g)))
    };
    let mut rows: Vec<(String, bool, bool)> = Vec::new();
    let mut note = |what: String, expected: bool, actual: bool| {
        println!("  {} {what}: {} (expected {})", if expected == actual { "ok  " } else { "FAIL" }, if actual { "allowed" } else { "refused" }, if expected { "allowed" } else { "refused" });
        rows.push((what, expected, actual));
    };

    // 2. Linux identity and sudo on the guests with directory login.
    sleep(Duration::from_secs(20));
    println!("linux accounts and sudo (sssd/LDAP):");
    let ldap = &config["access"]["ldap"];
    for role in ldap["enabled_vms"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        for account in &MATRIX_ACCOUNTS {
            let login = member(account, &ldap["login_groups"][role]);
            let sudo = member(account, &ldap["sudo_groups"][role]);
            let out = root(role, &format!("getent passwd {0} >/dev/null && echo identity=yes || echo identity=no; sudo -l -U {0} 2>&1 | tail -n 2", account.name), "", SSH_TIMEOUT)?;
            note(format!("{role}: {} has a Linux account", account.name), login, out.contains("identity=yes"));
            note(format!("{role}: {} may use sudo", account.name), sudo, out.contains("may run"));
        }
    }

    // 3. Kubernetes: network path, then Authentik token, then RBAC.
    let vip = text(&config["talos"]["control_plane_vip"], "talos.control_plane_vip")?.to_string();
    println!("kubernetes API {vip}:6443 and Talos API 50000, by network path:");
    for (role, expected) in [("workstation", true), ("forgejo", false), ("garage", false), ("harbor", false)] {
        for port in [6443, 50000] {
            let out = root(role, &format!("timeout 6 bash -c 'exec 3<>/dev/tcp/{vip}/{port}' 2>/dev/null && echo open || echo closed"), "", SSH_TIMEOUT)?;
            note(format!("{role} -> {vip}:{port}"), expected, out.contains("open"));
        }
    }
    let netbird = &config["netbird"];
    let admin_name = group_name("administrators")?;
    for (name, resource) in netbird["resources"].as_object().into_iter().flatten() {
        let ports = resource["ports"].to_string();
        if ports.contains("6443") || ports.contains("50000") {
            let who: Vec<&str> = resource["groups"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            note(format!("NetBird resource {name} is limited to {admin_name}"), true, who == [admin_name.as_str()]);
        }
    }
    kubernetes_matrix(&config, password, &mut note, &member)?;

    // 4. NetBird SSH to the workstation as each non-admin.
    netbird_ssh_matrix(&config, password, &mut note)?;

    let failed: Vec<&(String, bool, bool)> = rows.iter().filter(|(_, e, a)| e != a).collect();
    println!("{} checks, {} unexpected", rows.len(), failed.len());
    if !failed.is_empty() {
        bail!("unexpected access: {}", failed.iter().map(|(w, _, _)| w.as_str()).collect::<Vec<_>>().join("; "));
    }
    Ok(())
}

fn kubernetes_matrix(config: &Value, password: &str, note: &mut dyn FnMut(String, bool, bool), member: &dyn Fn(&Account, &Value) -> bool) -> Result<()> {
    let dir = repo_root().join(".cache/lab/talos-cluster");
    let admin_kubeconfig = dir.join("kubeconfig");
    if !admin_kubeconfig.exists() {
        println!("kubernetes: no cluster yet (run lab-apps talos); skipping the token and RBAC checks");
        return Ok(());
    }
    let vip = text(&config["talos"]["control_plane_vip"], "talos.control_plane_vip")?;
    let k = &config["identity"]["kubernetes"];
    let client = text(&k["client_id"], "identity.kubernetes.client_id")?;
    let redirect = text(&k["redirect_uri"], "identity.kubernetes.redirect_uri")?;
    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    // The application is open to these groups; the cluster-admin binding to the administrators only.
    let app_groups = json!([config["identity"]["groups"]["administrators"], config["identity"]["groups"]["technical"]]);
    let admin_groups = json!([config["identity"]["groups"]["administrators"]]);
    let ca = Command::new("kubectl").args(["--kubeconfig"]).arg(&admin_kubeconfig)
        .args(["config", "view", "--raw", "--minify", "-o", "jsonpath={.clusters[0].cluster.certificate-authority-data}"]).output()?;
    let ca_file = dir.join("ca.pem");
    let decoded = Command::new("base64").arg("-d").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().and_then(|mut c| {
        c.stdin.take().unwrap().write_all(&ca.stdout)?;
        c.wait_with_output()
    })?;
    fs::write(&ca_file, decoded.stdout)?;
    let mut forward = Command::new("ssh")
        .args(["-F"]).arg(repo_root().join(".cache/lab/ssh_config"))
        .args(["-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-N", "-L", &format!("127.0.0.1:6443:{vip}:6443"), "lab-router"])
        .stdin(Stdio::null()).spawn().context("start the port forward")?;
    sleep(Duration::from_secs(3));
    println!("kubernetes login through Authentik, then RBAC:");
    let result = (|| -> Result<()> {
        for account in &MATRIX_ACCOUNTS {
            let reply = browser(KUBE_LOGIN, &[public, account.name, client, redirect], &format!("{password}\n{}\n", one_time_code(account.name)?))?;
            let stdout = String::from_utf8_lossy(&reply.stdout);
            let token = stdout.lines().find_map(|l| l.strip_prefix("id_token=")).map(str::to_string);
            let allowed_in = member(account, &app_groups);
            note(format!("kubernetes: {} gets a token from Authentik", account.name), allowed_in, token.is_some());
            if token.is_none() {
                println!("       reason: {}", String::from_utf8_lossy(&reply.stderr).trim());
            }
            let admin = member(account, &admin_groups);
            let nodes = match &token {
                Some(token) => Command::new("kubectl")
                    .args(["--server", "https://127.0.0.1:6443", "--certificate-authority"]).arg(&ca_file)
                    .args(["--token", token, "get", "nodes", "--no-headers"])
                    .stdin(Stdio::null()).output()?,
                None => continue,
            };
            note(format!("kubernetes: {} can list nodes (cluster-admin)", account.name), admin, nodes.status.success());
            if !nodes.status.success() {
                println!("       {}", String::from_utf8_lossy(&nodes.stderr).trim());
            }
        }
        Ok(())
    })();
    let _ = forward.kill();
    let _ = forward.wait();
    result
}

fn netbird_ssh_matrix(config: &Value, password: &str, note: &mut dyn FnMut(String, bool, bool)) -> Result<()> {
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token")?;
    let host = text(&netbird["hostname"], "netbird.hostname")?;
    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let admin_user = text(&config["access"]["username"], "access.username")?;
    let (status, peers) = api(&base, "GET", "/api/peers", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird peers returned {status}: {peers}");
    }
    let address = peers.as_array().into_iter().flatten().find(|p| p["name"] == "workstation")
        .and_then(|p| p["ip"].as_str()).context("workstation is not a NetBird peer")?.to_string();
    // The policy as written: only the administrators group, only the admin login name.
    let (_, policies) = api(&base, "GET", "/api/policies", Some(token), None)?;
    for policy in policies.as_array().into_iter().flatten().filter(|p| p["name"].as_str().is_some_and(|n| n.starts_with("ssh-"))) {
        let rule = &policy["rules"][0];
        let sources = rule["sources"].as_array().map_or(0, Vec::len);
        let authorized = rule["authorized_groups"].as_object().map_or(0, |m| m.len());
        note(format!("NetBird policy {} names exactly one source group and one authorized group", policy["name"].as_str().unwrap_or("?")), true, sources == 1 && authorized == 1);
    }
    println!("netbird ssh to the workstation ({address}), signed in through Authentik:");
    let script = device_script()?;
    let sign_in = |username: &str| -> Result<()> {
        let output = browser(LOGIN_SCRIPT, &[host, public, username], &format!("{password}\n{}\n", one_time_code(username)?))?;
        let reply = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        match reply.split("API refused user id ").nth(1).and_then(|t| t.split_whitespace().next()) {
            Some(id) => approve(netbird, token, id),
            None if output.status.success() => Ok(()),
            None => bail!("{username} could not sign in to NetBird: {}", reply.trim()),
        }
    };
    let attempt = |identity: &str, login_as: &str| -> Result<bool> {
        let start = format!(
            "rm -f /run/nb-ssh.log; nohup bash -c 's=$SECONDS; timeout 150 netbird-infrastructure ssh --no-browser {login_as}@{address} id </dev/null >/run/nb-ssh.log 2>&1; echo rc=$? after $((SECONDS-s))s >>/run/nb-ssh.log' >/dev/null 2>&1 &"
        );
        let credentials = format!("{password}\n{}\n", one_time_code(identity)?);
        root("caddy", &start, "", SSH_TIMEOUT)?;
        let url = root(
            "caddy",
            "for i in $(seq 60); do grep -m1 -oE 'https://[^ ]+user_code=[A-Z0-9-]+' /run/nb-ssh.log && exit 0; grep -q '^rc=' /run/nb-ssh.log && break; sleep 1; done; cat /run/nb-ssh.log >&2; exit 1",
            "",
            SSH_TIMEOUT,
        );
        let Ok(url) = url else { return Ok(false) };
        let output = browser(&script, &[host, public, identity, url.trim()], &credentials)?;
        if !output.status.success() {
            return Ok(false);
        }
        let log = root("caddy", "for i in $(seq 90); do grep -q '^rc=' /run/nb-ssh.log && break; sleep 1; done; cat /run/nb-ssh.log", "", SSH_TIMEOUT)?;
        Ok(log.contains("uid="))
    };
    for account in MATRIX_ACCOUNTS.iter().filter(|a| a.name != admin_user) {
        // An account with no groups is not allowed into NetBird, so its sign-in is expected to fail.
        // Accounts with groups must sign in; a failure there stops the run.
        match sign_in(account.name) {
            Ok(()) => {}
            Err(error) if account.groups.is_empty() => {
                println!("  {} cannot sign in to NetBird (expected: no groups): {error:#}", account.name);
            }
            Err(error) => return Err(error),
        }
        sleep(Duration::from_secs(5));
        note(format!("netbird ssh: {} logs in to the workstation as itself", account.name), false, attempt(account.name, account.name)?);
        if account.name == "lab-tech" {
            note(format!("netbird ssh: {} logs in to the workstation as {admin_user}", account.name), false, attempt(account.name, admin_user)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod totp_tests {
    #[test]
    fn matches_the_rfc_6238_vectors() {
        let key = "3132333435363738393031323334353637383930";
        assert_eq!(super::totp(key, 59).unwrap(), "287082");
        assert_eq!(super::totp(key, 1111111109).unwrap(), "081804");
    }
}
