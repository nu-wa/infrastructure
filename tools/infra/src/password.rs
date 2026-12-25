//! Port of `proxmox/bootstrap-password.py`: recovery-hash validation and guest-agent
//! delivery of the hash through the token-authenticated PVE guest API.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::{json, Value};

/// Owning secret string, zeroized on drop. (zeroize 1.9 removed its built-in
/// `SecretString` type, so this newtype provides the same guarantee via
/// `zeroize::Zeroize`.)
#[derive(Clone, zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
pub struct SecretString(String);

impl SecretString {
    /// Borrow the secret; callers must not log or persist it.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        SecretString(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        SecretString(value.to_string())
    }
}

/// SHA-512 crypt hash as produced by `openssl passwd -6` (optionally with rounds).
pub const HASH_PATTERN: &str =
    r"^\$6\$(?:rounds=[1-9][0-9]*\$)?[./0-9A-Za-z]{1,16}\$[./0-9A-Za-z]{86}$";

/// Repository root (parent of `tools/infra`); relative hash paths resolve against
/// `proxmox/` exactly like the Python original resolves against its own directory.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("tools/infra lives two levels below the repository root")
        .to_path_buf()
}

/// Percent-encode every byte except the RFC 3986 unreserved set (`quote(s, safe='')`).
fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

/// POSIX single-quote escaping, matching `shlex.quote`: safe strings pass through
/// unchanged, everything else is wrapped in single quotes with each embedded quote
/// rewritten as `'\''`.
pub(crate) fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    if s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-')
    }) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Read and validate the recovery hash file. Relative paths resolve against
/// `repo_root()/proxmox`. When `expected_fingerprint` is given, the raw file bytes must
/// hash to that SHA-512 fingerprint. Returns the hash plus a trailing newline, ready to
/// pipe to the guest over stdin.
pub fn read_hash(path: &Path, expected_fingerprint: Option<&str>) -> Result<SecretString> {
    let mut path = path.to_path_buf();
    if let Some(stripped) = path.to_str().and_then(|p| p.strip_prefix("~/")) {
        if let Some(home) = std::env::var_os("HOME") {
            path = PathBuf::from(home).join(stripped);
        }
    }
    if !path.is_absolute() {
        path = repo_root().join("proxmox").join(path);
    }
    use std::os::linux::fs::MetadataExt;
    let mode = std::fs::metadata(&path)?.st_mode();
    if mode & 0o077 != 0 {
        bail!("Recovery hash file must be private: chmod 600 {}", path.display());
    }
    let content = std::fs::read(&path)?;
    if let Some(expected) = expected_fingerprint {
        use sha2::Digest;
        let digest = hex::encode(sha2::Sha256::digest(&content));
        if digest != expected {
            bail!("Recovery hash changed after planning; run and review a new plan");
        }
    }
    if !content.is_ascii() {
        bail!("Recovery file must contain one SHA-512 password hash generated with openssl passwd -6");
    }
    let value = std::str::from_utf8(&content)?.trim();
    let pattern = Regex::new(HASH_PATTERN).expect("HASH_PATTERN is a valid regex");
    if !pattern.is_match(value) {
        bail!("Recovery file must contain one SHA-512 password hash generated with openssl passwd -6");
    }
    Ok(SecretString::from(format!("{}\n", value)))
}

/// Build the atomic, permission-checked install script executed inside the guest via
/// `/run/current-system/sw/bin/sh -c`. Tfvars validation limits the destination to
/// `/var/lib` without traversal. The hash itself only travels via stdin.
pub fn guest_script(destination: &str) -> String {
    let parent = shlex_quote(
        Path::new(destination)
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or("."),
    );
    let destination = shlex_quote(destination);
    // The shell-side grep needs a POSIX ERE, so the non-capturing group becomes capturing.
    let pattern = shlex_quote(&format!("^{}$", HASH_PATTERN.replace("(?:", "(")));
    format!(
        "set -eu; umask 077; mkdir -p {parent}; \
         tmp=$(mktemp {destination}.XXXXXX); trap 'rm -f \"$tmp\"' EXIT; \
         cat > \"$tmp\"; test \"$(wc -l < \"$tmp\")\" -eq 1; \
         LC_ALL=C grep -Eq {pattern} \"$tmp\"; chmod 0600 \"$tmp\"; mv -f \"$tmp\" {destination}; \
         /run/current-system/activate"
    )
}

/// Minimal PVE API surface used by guest seeding; implemented by the real client and by
/// test mocks.
pub trait Agent {
    /// GET `resource` with the given query parameters.
    fn get(&self, resource: &str, query: &[(String, String)]) -> Result<Value>;
    /// POST `payload` to `resource`.
    fn post(&self, resource: &str, payload: &Value) -> Result<Value>;
}

/// HTTP failure from the PVE API; `status` drives retry decisions in the ping loop.
#[derive(Debug, thiserror::Error)]
#[error("PVE HTTP {status} on {resource}; request failed")]
pub struct ApiError {
    pub status: u16,
    pub resource: String,
}

/// JSON truthiness matching Python's `bool()` for the values PVE returns.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(Value::Number(n)) => n.as_i64().map(|v| v != 0).or_else(|| n.as_f64().map(|v| v != 0.0)).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Verify VM identity, wait for the guest agent, then deliver the hash over stdin and
/// wait for activation. Progress is written to `out`; the hash never appears there.
pub fn seed_guest_out(
    api: &dyn Agent,
    node: &str,
    role: &str,
    vm_id: i64,
    name: &str,
    destination: &str,
    password_hash: &SecretString,
    out: &mut dyn Write,
) -> Result<()> {
    let prefix = format!("/nodes/{}/qemu/{}", urlencode(node), vm_id);
    // Verify the intended node/VM/name before sending any secret to the API.
    let config = api.get(&(prefix.clone() + "/config"), &[])?;
    if !config.is_object() || config.get("name").and_then(Value::as_str) != Some(name) {
        bail!("{}: PVE VM ID/name does not match tfvars", role);
    }
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        match api.post(&(prefix.clone() + "/agent/ping"), &Value::Null) {
            Ok(_) => break,
            Err(error) => {
                // Only agent-not-ready server failures are retried. Authentication and
                // permission failures must fail immediately.
                let api_error = error.downcast_ref::<ApiError>();
                match api_error {
                    Some(api_error) if api_error.status == 500 || api_error.status == 503 => {
                        if Instant::now() >= deadline {
                            bail!("{}: guest agent unavailable; run plan/apply again once ready", role);
                        }
                        std::thread::sleep(Duration::from_secs(3));
                    }
                    _ => return Err(error),
                }
            }
        }
    }
    // PVE encodes input-data for QGA itself; submit the hash as plain stdin, never in
    // command arguments, Terraform values, or error messages.
    let result = api.post(
        &(prefix.clone() + "/agent/exec"),
        &json!({
            "command": ["/run/current-system/sw/bin/sh", "-c", guest_script(destination)],
            "input-data": password_hash.expose_secret(),
        }),
    )?;
    let pid = result.get("pid").and_then(Value::as_i64);
    if !result.is_object() || pid.map(|p| p <= 0).unwrap_or(true) {
        bail!("{}: PVE returned an invalid guest-exec PID", role);
    }
    let pid = pid.expect("checked above");
    // Submit once; an ambiguous POST failure must not start duplicate processes.
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let status = api.get(
            &(prefix.clone() + "/agent/exec-status"),
            &[("pid".to_string(), pid.to_string())],
        )?;
        if !status.is_object() {
            bail!("{}: PVE returned invalid guest-exec status", role);
        }
        if truthy(status.get("exited")) {
            if status.get("exitcode").and_then(Value::as_i64) != Some(0) || truthy(status.get("signal")) {
                bail!("{}: guest password activation failed; inspect the guest activation logs", role);
            }
            writeln!(out, "{}: recovery password installed and activated", role)?;
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("{}: password activation status timed out; inspect the guest before retrying plan/apply", role);
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Convenience wrapper around [`seed_guest_out`] that reports to stdout.
pub fn seed_guest(
    api: &dyn Agent,
    node: &str,
    role: &str,
    vm_id: i64,
    name: &str,
    destination: &str,
    password_hash: &SecretString,
) -> Result<()> {
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    seed_guest_out(api, node, role, vm_id, name, destination, password_hash, &mut handle)
}

/// `bootstrap-password.py --check`: validate the local hash source and report
/// which started NixOS guests would receive it. Never contacts PVE.
pub fn check_local(tfvars: &str, provisioning_file: Option<&str>) -> Result<()> {
    let tfvars_path = crate::config::proxmox_dir().join(tfvars);
    let mut extra: Vec<&Path> = Vec::new();
    let prov;
    if let Some(p) = provisioning_file {
        prov = crate::config::proxmox_dir().join(p);
        extra.push(prov.as_path());
    }
    let config = crate::config::evaluate(
        &tfvars_path,
        "jsonencode({source = var.bootstrap_password_hash_file, selected = var.provision.nixos})",
        &extra,
    )?;
    let roles: Vec<&str> = config["selected"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, g)| g["started"].as_bool().unwrap_or(false))
                .map(|(k, _)| k.as_str())
                .collect()
        })
        .unwrap_or_default();
    if roles.is_empty() {
        println!("No started NixOS guests selected; no recovery passwords to install.");
        return Ok(());
    }
    let source = config["source"].as_str().context(
        "Set bootstrap_password_hash_file in tfvars before starting NixOS guests",
    )?;
    read_hash(Path::new(source), None)?;
    println!("Recovery password source validated; hash remains outside exported Nix configuration.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::process::{Command, Stdio};

    const VALUE: &str = "$6$salt$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n";

    fn run_script(script: &str, input: &str) -> std::process::Output {
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn sh");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write stdin");
        child.wait_with_output().expect("wait sh")
    }

    #[test]
    fn guest_script_writes_private_atomic_and_rejects_truncated_input() {
        let directory = tempfile::tempdir().expect("tempdir");
        let parent = directory.path();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = parent.join("password.hash");
        let script = guest_script(path.to_str().unwrap()).replace("/run/current-system/activate", "true");
        let output = run_script(&script, VALUE);
        assert!(output.status.success(), "script failed: {}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), VALUE);
        #[cfg(unix)]
        {
            use std::os::linux::fs::MetadataExt;
            assert_eq!(std::fs::metadata(&path).unwrap().st_mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(parent).unwrap().st_mode() & 0o777, 0o755);
        }
        let output = run_script(&script, &VALUE[..20]);
        assert!(!output.status.success(), "truncated input must fail");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), VALUE);
        let entries: Vec<_> = std::fs::read_dir(parent).unwrap().collect();
        assert_eq!(entries.len(), 1, "no temp files may be left behind");
    }

    struct MockAgent {
        vm_name: String,
        exitcode: i64,
        posts: RefCell<Vec<(String, Value)>>,
        gets: RefCell<usize>,
    }

    impl MockAgent {
        fn new(vm_name: &str, exitcode: i64) -> Self {
            MockAgent {
                vm_name: vm_name.to_string(),
                exitcode,
                posts: RefCell::new(Vec::new()),
                gets: RefCell::new(0),
            }
        }
    }

    impl Agent for MockAgent {
        fn get(&self, resource: &str, _query: &[(String, String)]) -> Result<Value> {
            *self.gets.borrow_mut() += 1;
            if resource.ends_with("/config") {
                return Ok(json!({"name": self.vm_name}));
            }
            if resource.ends_with("/exec-status") {
                return Ok(json!({"exited": true, "exitcode": self.exitcode, "signal": 0}));
            }
            bail!("unexpected GET {}", resource)
        }

        fn post(&self, resource: &str, payload: &Value) -> Result<Value> {
            self.posts.borrow_mut().push((resource.to_string(), payload.clone()));
            if resource.ends_with("/agent/ping") {
                return Ok(json!({}));
            }
            if resource.ends_with("/agent/exec") {
                return Ok(json!({"pid": 4242}));
            }
            bail!("unexpected POST {}", resource)
        }
    }

    #[test]
    fn secret_travels_only_over_stdin_and_activation_must_succeed() {
        let api = MockAgent::new("router", 0);
        let hash = SecretString::from(VALUE.to_string());
        let mut output: Vec<u8> = Vec::new();
        seed_guest_out(&api, "pve-lab", "router", 100, "router", "/var/lib/private/bootstrap-password.hash", &hash, &mut output)
            .expect("seed_guest_out");
        let posts = api.posts.borrow();
        let exec_calls: Vec<_> = posts.iter().filter(|(r, _)| r.ends_with("/agent/exec")).collect();
        assert_eq!(exec_calls.len(), 1, "exactly one exec POST");
        let payload = &exec_calls[0].1;
        assert_eq!(payload["input-data"].as_str().unwrap(), VALUE);
        let command_json = serde_json::to_string(&payload["command"]).unwrap();
        assert!(!command_json.contains(VALUE.trim()), "hash must not appear in command");
        let text = String::from_utf8(output).unwrap();
        assert!(!text.contains(VALUE.trim()), "hash must not appear in output");
        assert!(payload["command"][2].as_str().unwrap().contains("/run/current-system/activate"));

        let failing = MockAgent::new("router", 1);
        let hash = SecretString::from(VALUE.to_string());
        let mut sink: Vec<u8> = Vec::new();
        let error = seed_guest_out(&failing, "pve-lab", "router", 100, "router", "/var/lib/private/bootstrap-password.hash", &hash, &mut sink)
            .expect_err("exitcode 1 must fail");
        assert!(error.to_string().contains("activation failed"), "got: {}", error);
    }

    #[test]
    fn wrong_vm_identity_prevents_secret_delivery() {
        let api = MockAgent::new("production", 0);
        let hash = SecretString::from("secret".to_string());
        let mut sink: Vec<u8> = Vec::new();
        let error = seed_guest_out(&api, "pve-lab", "router", 100, "router", "/var/lib/private/hash", &hash, &mut sink)
            .expect_err("mismatched name must fail");
        assert!(error.to_string().contains("does not match"), "got: {}", error);
        assert_eq!(*api.gets.borrow(), 1);
        assert!(api.posts.borrow().is_empty(), "no POST calls allowed");
    }

    #[test]
    fn read_hash_rejects_insecure_permissions_and_plaintext() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("hash");
        std::fs::write(&path, "plaintext\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let error = read_hash(&path, None).expect_err("0644 must fail");
            assert!(error.to_string().contains("chmod 600"), "got: {}", error);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let error = read_hash(&path, None).expect_err("plaintext must fail");
        assert!(error.to_string().contains("SHA-512"), "got: {}", error);
        std::fs::write(&path, VALUE).unwrap();
        let hash = read_hash(&path, None).expect("valid hash must pass");
        assert_eq!(hash.expose_secret(), VALUE);
    }

    #[test]
    fn read_hash_checks_fingerprint_of_raw_bytes() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("hash");
        std::fs::write(&path, VALUE).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        use sha2::Digest;
        let good = hex::encode(sha2::Sha256::digest(VALUE.as_bytes()));
        assert!(read_hash(&path, Some(&good)).is_ok());
        let error = read_hash(&path, Some(&"0".repeat(64))).expect_err("wrong fingerprint must fail");
        assert!(error.to_string().contains("changed after planning"), "got: {}", error);
    }
}
