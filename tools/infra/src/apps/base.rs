use super::*;

/// A file next to this deployment's age keys.
pub(super) fn key_file(name: &str) -> Result<PathBuf> {
    Ok(site().keys.join(name))
}

pub(super) fn admin_key() -> Result<PathBuf> {
    key_file(site().admin_key)
}

/// The guests' bootstrap sudo password.
pub(super) fn sudo_password() -> Result<String> {
    site().sudo_password()
}

pub(super) fn configuration() -> Result<Value> {
    site().configuration()
}

pub(super) fn text<'a>(value: &'a Value, what: &str) -> Result<&'a str> {
    value.as_str().filter(|s| !s.is_empty()).with_context(|| format!("{what} is not set"))
}

pub(super) fn ssh_command(role: &str, timeout: u32) -> Command {
    site().ssh(role, timeout)
}

pub(crate) fn feed(mut command: Command, input: &[u8]) -> Result<std::process::Output> {
    let mut child = command.stdin(Stdio::piped()).spawn().context("start command")?;
    child.stdin.take().context("no stdin")?.write_all(input)?;
    child.wait_with_output().context("wait for command")
}

/// Run `script` as root on the guest. `input` is what the script reads on stdin.
pub(super) fn root(role: &str, script: &str, input: &str, timeout: u32) -> Result<String> {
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
pub(super) fn put(role: &str, path: &str, mode: &str, owner: &str, content: &str) -> Result<()> {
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

pub(super) fn decrypt(relative: &str) -> Result<Value> {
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
pub(super) fn encrypt(relative: &str, value: &Value) -> Result<()> {
    encrypt_to(relative, value, &[])
}

/// Encrypt to the lab key and any extra recipients, ignoring the repository's .sops.yaml.
pub(super) fn encrypt_to(relative: &str, value: &Value, extra: &[String]) -> Result<()> {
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
pub(super) fn netbird_secrets() -> Result<Value> {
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
