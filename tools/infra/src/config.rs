//! Provider-free tfvars evaluation via
//! `tofu console`, a guard against exporting secret-like values, and
//! content-addressed Nix input snapshots under `.cache/nix-inputs`.

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Directory containing `mise.toml`; the crate manifest is `tools/infra`, so
/// start from `CARGO_MANIFEST_DIR` and walk up until `mise.toml` exists.
/// `None` when the binary runs outside a checkout (for example the PVE host broker).
pub fn try_repo_root() -> Option<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .ancestors()
        .find(|dir| dir.join("mise.toml").is_file())
        .map(Path::to_path_buf)
}

pub fn repo_root() -> PathBuf {
    try_repo_root().expect("repo root with mise.toml not found above CARGO_MANIFEST_DIR")
}

/// Set by the workstation's NixOS configuration: connect directly instead of through the
/// recovery tunnel.
pub fn on_workstation() -> bool {
    Path::new("/etc/infra-workstation").is_file()
}

/// The `proxmox/` directory holding the OpenTofu configuration.
pub fn proxmox_dir() -> PathBuf {
    repo_root().join("proxmox")
}

/// Evaluate `expression` in a scratch copy of the proxmox config (symlinks for
/// everything except `.tf` files and Terraform bookkeeping, real copies of
/// `variables.tf`/`configuration.tf`), sending any console warnings and stderr
/// to `warn`.
pub fn evaluate_with_sink(
    tfvars: &Path,
    expression: &str,
    extra_vars: &[&Path],
    warn: &mut dyn FnMut(&str),
) -> Result<Value> {
    let root = proxmox_dir();
    let work = tempfile::Builder::new()
        .prefix("infra-eval-")
        .tempdir()?;
    // Preserve file("relative/path") in existing tfvars without copying secrets.
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        let suffix = path.extension().map(|s| s.to_string_lossy().into_owned());
        if suffix.as_deref() == Some("tf")
            || matches!(
                name.as_ref(),
                ".terraform" | ".terraform.lock.hcl" | "generated"
            )
            || name.starts_with("terraform.tfstate")
        {
            continue;
        }
        std::os::unix::fs::symlink(&path, work.path().join(name.as_ref()))?;
    }
    for name in ["variables.tf", "configuration.tf"] {
        fs::copy(root.join(name), work.path().join(name))?;
    }
    // tfvars paths are resolved against the caller's cwd, and the console runs with -chdir=<scratch>.
    let absolutize = |p: &Path| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(p)
        }
    };
    let tfvars = absolutize(tfvars);
    let mut command = Command::new("tofu");
    command
        .arg(format!("-chdir={}", work.path().display()))
        .arg("console")
        .arg("-no-color")
        .arg(format!("-var-file={}", tfvars.display()));
    for extra in extra_vars {
        command.arg(format!("-var-file={}", absolutize(extra).display()));
    }
    command
        .arg("-var=configuration_export_only=true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("TF_DATA_DIR")
        .env_remove("TF_WORKSPACE");
    let mut child = command.spawn().context("failed to spawn tofu console")?;
    child
        .stdin
        .as_mut()
        .expect("stdin was piped")
        .write_all((expression.to_string() + "\n").as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!(
            "{}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Console can emit successful-evaluation warnings on stdout, including
    // legacy undeclared tfvars. Its jsonencode result is one JSON string.
    let lines: Vec<&str> = stdout.lines().collect();
    for index in (0..lines.len()).rev() {
        let parsed: Value = match serde_json::from_str(lines[index]) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let value = match &parsed {
            Value::String(encoded) => match serde_json::from_str::<Value>(encoded) {
                Ok(inner) => inner,
                Err(_) => continue,
            },
            _ => continue,
        };
        if value.is_object() {
            let warnings = lines[..index]
                .iter()
                .chain(lines[index + 1..].iter())
                .copied()
                .collect::<Vec<_>>()
                .join("\n");
            let warnings = warnings.trim();
            if !warnings.is_empty() {
                warn(warnings);
            }
            let stderr = stderr.trim();
            if !stderr.is_empty() {
                warn(stderr);
            }
            return Ok(value);
        }
    }
    bail!(
        "OpenTofu console did not return a JSON object. {}",
        stderr.trim()
    );
}

/// Evaluate `expression`, printing console warnings to stderr.
pub fn evaluate(tfvars: &Path, expression: &str, extra_vars: &[&Path]) -> Result<Value> {
    evaluate_with_sink(tfvars, expression, extra_vars, &mut |message| {
        eprintln!("{message}");
    })
}

/// Keys that may legitimately appear in an exported configuration even though
/// they match the secret-like key pattern.
const SECRET_KEY_ALLOWLIST: &[&str] = &[
    "secrets",
    "encrypted_file",
    "bootstrap_password_hash_file",
    "bootstrap_password_hash_files",
    "ssh_ca_public_keys",
    "admin_authorized_keys",
    "recovery_authorized_keys",
];

/// Recursively reject secret-like object keys and known secret value formats.
pub fn assert_no_secrets(config: &Value) -> Result<()> {
    let key_pattern =
        Regex::new(r"(?i)(password|secret|token|passphrase|private_key)").expect("valid regex");
    fn walk(value: &Value, key_pattern: &Regex, path: &str) -> Result<()> {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    let here = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    if key_pattern.is_match(key)
                        && !key.ends_with("_file")
                        && !key.ends_with("_files")
                        && !SECRET_KEY_ALLOWLIST.contains(&key.as_str())
                    {
                        bail!("Refusing to export secret-like key: {here}");
                    }
                    walk(child, key_pattern, &here)?;
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    walk(item, key_pattern, &format!("{path}[{index}]"))?;
                }
            }
            Value::String(text)
                if (text.contains("AGE-SECRET-KEY-")
                    || text.starts_with("$6$")
                    || text.contains("PVEAPIToken"))
                => {
                    bail!("Refusing to export secret-like value at: {path}");
                }
            _ => {}
        }
        Ok(())
    }
    walk(config, &key_pattern, "")
}

/// Serialize `value` as pretty JSON with `prefix` in front, written atomically
/// (temp file in the same directory + rename).
pub fn atomic_json_write(path: &Path, value: &Value, prefix: &str) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("no parent directory for {}", path.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(prefix.as_bytes())?;
    temp.write_all(serde_json::to_string_pretty(value)?.as_bytes())?;
    temp.write_all(b"\n")?;
    temp.persist(path)
        .map_err(|error| anyhow::anyhow!(error))?;
    Ok(())
}

/// Evaluate the configuration, guard against secrets, and snapshot the proxmox
/// inputs plus `generated/configuration.json` into `.cache/nix-inputs/<sha256>`.
/// Returns the snapshot path.
pub fn export(tfvars: &Path, write_compatibility: bool) -> Result<PathBuf> {
    let root = repo_root();
    let proxmox = proxmox_dir();
    let configuration = evaluate(tfvars, "jsonencode(local.configuration)", &[])?;
    assert_no_secrets(&configuration)?;
    let content = serde_json::to_string_pretty(&configuration)? + "\n";

    let listing = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "-z", "proxmox"])
        .current_dir(&root)
        .output()
        .context("failed to run git ls-files")?;
    if !listing.status.success() {
        bail!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&listing.stderr).trim_end()
        );
    }
    let mut files: Vec<String> = String::from_utf8_lossy(&listing.stdout)
        .split('\0')
        .map(str::to_owned)
        .filter(|name| {
            !name.is_empty()
                && root.join(name).is_file()
                && (Path::new(name).extension().map(|s| s.to_string_lossy().into_owned())
                    .map(|suffix| !matches!(suffix.as_str(), "md" | "tf" | "py" | "hcl"))
                    .unwrap_or(true)
                    )
                && !name.ends_with(".tfvars.example")
        })
        .collect();
    files.sort();
    files.dedup();
    if let Some(secrets) = configuration.get("secrets").and_then(Value::as_object) {
        for secret in secrets.values() {
            if let Some(encrypted) = secret.get("encrypted_file").and_then(Value::as_str) {
                if !encrypted.is_empty() {
                    let name = format!("proxmox/{encrypted}");
                    if !root.join(&name).is_file() {
                        bail!("Missing encrypted configuration: {name}");
                    }
                    if !files.contains(&name) {
                        files.push(name);
                    }
                }
            }
        }
    }
    files.sort();

    let mut digest = Sha256::new();
    digest.update(content.as_bytes());
    for name in &files {
        digest.update(name.as_bytes());
        digest.update([0u8]);
        digest.update(fs::read(root.join(name))?);
    }
    let snapshots = root.join(".cache").join("nix-inputs");
    fs::create_dir_all(&snapshots)?;
    let target = snapshots.join(hex::encode(digest.finalize()));
    if !target.exists() {
        let staging = tempfile::tempdir_in(&snapshots)?;
        let stage = staging.path().join("source");
        fs::create_dir(&stage)?;
        for name in &files {
            let relative = Path::new(name)
                .strip_prefix("proxmox")
                .with_context(|| format!("{name} is not under proxmox/"))?;
            let destination = stage.join(relative);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(root.join(name), &destination)?;
        }
        let generated = stage.join("generated");
        fs::create_dir(&generated)?;
        fs::write(generated.join("configuration.json"), &content)?;
        // Another process may have published the same snapshot concurrently.
        if fs::rename(&stage, &target).is_err() && !target.exists() {
            bail!("failed to publish snapshot {}", target.display());
        }
    }
    // Compatibility export for tools that consume JSON; Nix builds use target.
    if write_compatibility {
        let generated = proxmox.join("generated");
        fs::create_dir_all(&generated)?;
        atomic_json_write(&generated.join("configuration.json"), &configuration, "")?;
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_warning_does_not_corrupt_json() {
        let temp = tempfile::tempdir().unwrap();
        let extra = temp.path().join("legacy.tfvars");
        fs::write(&extra, "crowdsec = { data_directory = \"/old\" }\n").unwrap();
        let mut warnings = String::new();
        let value = evaluate_with_sink(
            &proxmox_dir().join("lab.tfvars.example"),
            "jsonencode(local.configuration)",
            &[&extra],
            &mut |message| warnings.push_str(message),
        )
        .unwrap();
        assert_eq!(value["public_domain"], "lab.test");
        assert_eq!(value["internal_domain"], "vm.lab.test");
        assert!(value["proxmox"].get("endpoint").is_none());
        assert!(value.get("bootstrap_password_hash_file").is_none());
        assert!(warnings.contains("undeclared variable"));
    }

    #[test]
    fn machine_written_selection_roundtrips_as_hcl() {
        let provision = json!({
            "nixos": {
                "router": {
                    "image_path": "/router.qcow2",
                    "image_sha256": "a".repeat(64),
                    "configuration_path": "/configuration.json",
                    "started": false,
                    "on_boot": false,
                    "uploaded": true
                }
            },
            "talos": []
        });
        let temp = tempfile::tempdir().unwrap();
        let selection = temp.path().join("selection.tfvars");
        atomic_json_write(&selection, &provision, "provision = ").unwrap();
        let value = evaluate(
            &proxmox_dir().join("lab.tfvars.example"),
            "jsonencode(var.provision)",
            &[&selection],
        )
        .unwrap();
        assert_eq!(value, provision);
    }

    #[test]
    fn netbird_candidate_and_peer_forward_are_generated() {
        let value = evaluate(
            &proxmox_dir().join("infrastructure.tfvars.example"),
            "jsonencode(local.configuration)",
            &[],
        )
        .unwrap();
        assert_eq!(
            value["netbird"]["public_candidate_ip"].as_str(),
            Some("203.0.113.10")
        );
        let forwards = value["router"]["public_forwards"].as_array().unwrap();
        let peer: Vec<_> = forwards
            .iter()
            .filter(|forward| {
                forward["protocol"].as_str() == Some("udp")
                    && forward["port"].as_u64() == Some(51822)
            })
            .collect();
        assert_eq!(peer.len(), 1);
        assert_eq!(peer[0]["public_ip"].as_str(), Some("caddy"));
        assert_eq!(peer[0]["destination"].as_str(), Some("10.54.254.2"));
        assert_eq!(peer[0]["destination_port"].as_u64(), Some(51822));
    }

    #[test]
    fn netbird_conflicting_manual_peer_forward_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let extra = temp.path().join("conflict.tfvars");
        fs::write(&extra, r#"
router = {
  interface_order           = ["wan", "lan", "mgmt", "tech", "k8s", "services"]
  upstream_gateway          = "10.54.254.1"
  public_ingress_addresses  = { primary = "10.54.254.3/29", caddy = "10.54.254.4/29" }
  bootstrap_admin_addresses = ["10.54.2.1"]
  bgp_export_prefixes       = []
  public_forwards = [
    { public_ip = "caddy", protocol = "udp", port = 3478, destination = "10.54.10.17", destination_port = 3478 },
    { public_ip = "caddy", protocol = "udp", port = 51822, destination = "10.54.10.17", destination_port = 51822 },
  ]
}
"#).unwrap();
        let result = evaluate(
            &proxmox_dir().join("infrastructure.tfvars.example"),
            "jsonencode(local.configuration)",
            &[&extra],
        );
        assert!(result.is_err());
    }

    #[test]
    fn netbird_candidate_is_disabled_without_a_stun_forward() {
        let value = evaluate(
            &proxmox_dir().join("lab.tfvars.example"),
            "jsonencode(local.configuration)",
            &[],
        )
        .unwrap();
        assert!(value["netbird"]["public_candidate_ip"].is_null());
        assert!(value["router"]["public_forwards"]
            .as_array()
            .unwrap()
            .iter()
            .all(|forward| forward["port"].as_u64() != Some(51822)));
    }

    #[test]
    fn assert_no_secrets_rejects_secret_like_keys_and_values() {
        assert!(assert_no_secrets(&json!({"bootstrap_password": "x"})).is_err());
        assert!(assert_no_secrets(&json!({"api_token": "x"})).is_err());
        assert!(assert_no_secrets(&json!({"nested": {"private_key": "x"}})).is_err());
        assert!(assert_no_secrets(&json!({"value": "AGE-SECRET-KEY-1ABC"})).is_err());
        assert!(assert_no_secrets(&json!({"value": "$6$salt$hash"})).is_err());
        assert!(assert_no_secrets(&json!({"value": "PVEAPIToken=a=b"})).is_err());
    }

    #[test]
    fn assert_no_secrets_allows_public_and_file_keys() {
        let config = json!({
            "bootstrap_password_hash_file": "/var/lib/x",
            "vault": {
                "root": {"encrypted_file": "root.age", "ssh_ca_public_keys": ["ssh-ed25519 AAA"]}
            },
            "admin_authorized_keys": ["ssh-ed25519 BBB"],
            "recovery_authorized_keys": [],
            "public_domain": "lab.test"
        });
        assert_no_secrets(&config).unwrap();
    }
}
