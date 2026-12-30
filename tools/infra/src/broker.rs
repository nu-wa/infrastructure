//! PVE-root broker for expiring, exact-path OpenTofu leases. Installed on the PVE host as
//! `/usr/local/libexec/infrastructure/infra broker <action>`; performs no VM
//! mutations and never prints token secrets.

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const COMMENT: &str = "Infrastructure temporary OpenTofu lease";

fn state_dir() -> PathBuf {
    std::env::var("INFRA_BROKER_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/var/lib/infrastructure/tofu-access"))
}

fn manifest_path() -> PathBuf {
    std::env::var("INFRA_BROKER_MANIFEST")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            Path::new("/usr/local/libexec/infrastructure/permissions.json").to_path_buf()
        })
}

fn pve(args: &[&str], result: bool) -> Result<Option<Value>> {
    let mut command = Command::new("pveum");
    command.args(args);
    if result {
        command.args(["--output-format", "json"]);
    }
    let output = command.output().context("failed to run pveum")?;
    if !output.status.success() {
        // Never forward output that could contain a generated token secret.
        bail!("PVE operation failed: {}", args.iter().take(4).cloned().collect::<Vec<_>>().join(" "));
    }
    if result {
        Ok(Some(
            serde_json::from_slice(&output.stdout).context("pveum returned invalid JSON")?,
        ))
    } else {
        Ok(None)
    }
}

fn write_receipt(path: &Path, value: &Value) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    use std::io::Write;
    f.write_all(serde_json::to_string(value)?.as_bytes())?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn cleanup(lease: &str) -> Result<()> {
    let lease_re = Regex::new(r"^[0-9a-f]{16}$").unwrap();
    if !lease_re.is_match(lease) {
        bail!("Invalid lease ID");
    }
    let path = state_dir().join(format!("{lease}.json"));
    if !path.exists() {
        return Ok(());
    }
    let receipt: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    let user = format!("tofu-{lease}@pve");
    let users = pve(&["user", "list"], true)?.unwrap_or(Value::Null);
    let present = users
        .as_array()
        .map(|rows| rows.iter().any(|r| r["userid"] == user))
        .unwrap_or(false);
    if present {
        pve(&["user", "modify", &user, "--enable", "0"], false)?;
    }
    let roles: Vec<String> = pve(&["role", "list"], true)?.unwrap_or(Value::Null)
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r["roleid"].as_str().map(str::to_string))
        .collect();
    if present {
        let tokens = pve(&["user", "token", "list", &user], true)?.unwrap_or(Value::Null);
        let token_present = tokens
            .as_array()
            .map(|t| t.iter().any(|t| t["tokenid"] == "run"))
            .unwrap_or(false);
        if let Some(grants) = receipt["grants"].as_array() {
            for grant in grants {
                let role = grant["role"].as_str().context("grant role")?;
                if !roles.contains(&role.to_string()) {
                    continue;
                }
                if token_present {
                    pve(
                        &["acl", "delete", grant["path"].as_str().unwrap(), "--tokens", &format!("{user}!run"), "--roles", role],
                        false,
                    )?;
                }
                pve(
                    &["acl", "delete", grant["path"].as_str().unwrap(), "--users", &user, "--roles", role],
                    false,
                )?;
            }
        }
        if token_present {
            pve(&["user", "token", "remove", &user, "run"], false)?;
        }
        pve(&["user", "delete", &user], false)?;
    }
    if let Some(grants) = receipt["grants"].as_array() {
        for grant in grants {
            let role = grant["role"].as_str().context("grant role")?;
            if roles.contains(&role.to_string()) {
                pve(&["role", "delete", role], false)?;
            }
        }
    }
    fs::remove_file(&path)?;
    Ok(())
}

/// Validate a requested ACL path; returns Ok(()) if audited.
fn validate_path(path: &str, privileges: &[String], node: &str) -> Result<()> {
    let manifest = fs::read(manifest_path())?;
    let groups: Value = serde_json::from_slice(&manifest)?;
    let allowed: Vec<String> = groups
        .as_object()
        .context("permissions.json is an object")?
        .values()
        .filter_map(|v| v.as_array().cloned())
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    validate_path_with(&allowed, path, privileges, node)
}

fn validate_path_with(allowed: &[String], path: &str, privileges: &[String], node: &str) -> Result<()> {
    if privileges.is_empty() || !privileges.iter().all(|p| allowed.contains(p)) {
        bail!("Unaudited privileges requested");
    }
    let node_re = Regex::new(&format!("^/nodes/{}$", regex::escape(node))).unwrap();
    let ok = path == "/"
        || node_re.is_match(path)
        || Regex::new(r"^/storage/[A-Za-z0-9_.-]+$").unwrap().is_match(path)
        || Regex::new(r"^/vms/[1-9][0-9]{2,8}$").unwrap().is_match(path)
        || Regex::new(r"^/sdn/zones/localnetwork/[A-Za-z0-9_.-]+(?:/[0-9]+)?$")
            .unwrap()
            .is_match(path);
    if !ok {
        bail!("Unaudited ACL path");
    }
    if (privileges.iter().any(|p| p == "Sys.Modify")) != (path == "/") {
        bail!("Only startup Sys.Modify may be granted at root, without propagation");
    }
    if path == "/" && privileges.iter().map(String::as_str).collect::<Vec<_>>() != ["Sys.Modify"] {
        bail!("Root grant is limited to Sys.Modify");
    }
    let category = if path.starts_with("/nodes/") {
        "Sys."
    } else if path.starts_with("/storage/") {
        "Datastore."
    } else if path.starts_with("/vms/") {
        "VM."
    } else {
        "SDN."
    };
    if path != "/" && privileges.iter().any(|p| !p.starts_with(category)) {
        bail!("Privilege category does not match the scoped ACL path");
    }
    Ok(())
}

fn grant(request: &Value, node: &str) -> Result<Value> {
    let manifest = fs::read(manifest_path())?;
    let contract = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(&manifest))
    };
    if request.get("contract").and_then(Value::as_str) != Some(contract.as_str())
        || request.get("node").and_then(Value::as_str) != Some(node)
    {
        bail!("Host node/permission contract differs; reinstall the reviewed host access bundle");
    }
    let lease = request.get("lease").and_then(Value::as_str).unwrap_or("");
    if !Regex::new(r"^[0-9a-f]{16}$").unwrap().is_match(lease) {
        bail!("Invalid lease ID");
    }
    let ttl = request.get("ttl").and_then(Value::as_i64).unwrap_or(3600);
    if !(300..=14400).contains(&ttl) {
        bail!("Lease TTL must be 300..14400 seconds");
    }
    let scopes = request
        .get("paths")
        .and_then(Value::as_object)
        .context("No permission scopes supplied")?;
    if scopes.is_empty() {
        bail!("No permission scopes supplied");
    }
    let mut grants = Vec::new();
    for (index, (path, privileges)) in scopes.iter().enumerate() {
        let privileges: Vec<String> = privileges
            .as_array()
            .context("privileges must be a list")?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        validate_path(path, &privileges, node)?;
        let mut sorted = privileges.clone();
        sorted.sort();
        sorted.dedup();
        grants.push(json!({"path": path, "role": format!("Infra_{lease}_{index}"), "privileges": sorted}));
    }
    let receipt_path = state_dir().join(format!("{lease}.json"));
    let user = format!("tofu-{lease}@pve");
    if receipt_path.exists() {
        bail!("Lease already exists");
    }
    let users = pve(&["user", "list"], true)?.context("user list")?;
    if users
        .as_array()
        .map(|rows| rows.iter().any(|r| r["userid"] == user))
        .unwrap_or(false)
    {
        bail!("Lease already exists");
    }
    let expiry = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64 + ttl;
    write_receipt(&receipt_path, &json!({"expire": expiry, "grants": grants}))?;
    let result = (|| -> Result<Value> {
        pve(
            &["user", "add", &user, "--comment", COMMENT, "--expire", &expiry.to_string()],
            false,
        )?;
        let token = pve(
            &["user", "token", "add", &user, "run", "--privsep", "1", "--expire", &expiry.to_string()],
            true,
        )?
        .unwrap_or(Value::Null);
        for entry in &grants {
            let role = entry["role"].as_str().unwrap();
            pve(&["role", "add", role, "--privs", &entry["privileges"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(" ")], false)?;
            for (option, principal) in [("--users", user.clone()), ("--tokens", format!("{user}!run"))] {
                pve(
                    &["acl", "modify", entry["path"].as_str().unwrap(), option, &principal, "--roles", role, "--propagate", "0"],
                    false,
                )?;
            }
        }
        Ok(json!({"token": format!("{user}!run={}", token["value"].as_str().context("token value")?), "expire": expiry}))
    })();
    if result.is_err() {
        let _ = cleanup(lease);
    }
    result
}

fn delete_legacy() -> Result<()> {
    let user = "tofu@pve";
    let users = pve(&["user", "list"], true)?.unwrap_or(Value::Null);
    let rows: Vec<&Value> = users
        .as_array()
        .map(|rows| rows.iter().filter(|r| r["userid"] == user).collect())
        .unwrap_or_default();
    if rows.is_empty() {
        return Ok(());
    }
    if rows[0].get("comment").and_then(Value::as_str) != Some("OpenTofu infrastructure automation") {
        bail!("Refusing to remove tofu@pve: it is not marked as the old repository automation user");
    }
    pve(&["user", "modify", user, "--enable", "0"], false)?;
    let tokens = pve(&["user", "token", "list", user], true)?.context("token list")?;
    for token in tokens.as_array().cloned().unwrap_or_default() {
        let tokenid = token["tokenid"].as_str().context("tokenid")?;
        let acls = pve(&["acl", "list"], true)?.unwrap_or(Value::Null);
        for acl in acls.as_array().cloned().unwrap_or_default() {
            if acl.get("type").and_then(Value::as_str) == Some("token")
                && acl.get("ugid").and_then(Value::as_str) == Some(format!("{user}!{tokenid}").as_str())
            {
                pve(
                    &["acl", "delete", acl["path"].as_str().unwrap(), "--tokens", &format!("{user}!{tokenid}"), "--roles", acl["roleid"].as_str().unwrap()],
                    false,
                )?;
            }
        }
        pve(&["user", "token", "remove", user, tokenid], false)?;
    }
    pve(&["user", "delete", user], false)?;
    let roles = pve(&["role", "list"], true)?.unwrap_or(Value::Null);
    let role_names: Vec<String> = roles
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|r| r["roleid"].as_str().map(str::to_string))
        .collect();
    let acls = pve(&["acl", "list"], true)?.unwrap_or(Value::Null);
    if role_names.iter().any(|r| r == "InfrastructureProvisioner")
        && !acls
            .as_array()
            .map(|a| a.iter().any(|a| a.get("roleid").and_then(Value::as_str) == Some("InfrastructureProvisioner")))
            .unwrap_or(false)
    {
        pve(&["role", "delete", "InfrastructureProvisioner"], false)?;
    }
    Ok(())
}

fn expire() -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    if let Ok(entries) = fs::read_dir(state_dir()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") {
                continue;
            }
            let content = fs::read_to_string(entry.path())?;
            if let Ok(receipt) = serde_json::from_str::<Value>(&content) {
                if receipt["expire"].as_i64().unwrap_or(i64::MAX) <= now {
                    let _ = cleanup(name.trim_end_matches(".json"));
                }
            }
        }
    }
    Ok(())
}

/// Run one broker action. `node` is the rendered PVE node name (from
/// `PVE_NODE_NAME` at build time, else the live hostname).
pub fn run(action: &str, stdin_json: Option<Value>) -> Result<()> {
    let node = option_env!("PVE_NODE_NAME")
        .map(str::to_string)
        .or_else(|| {
            Command::new("hostname")
                .arg("-s")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        })
        .context("cannot determine PVE node name")?;
    if !Path::new("/etc/pve/user.cfg").is_file() {
        bail!("Run on the PVE host as root");
    }
    let actual = Command::new("hostname")
        .arg("-s")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())?;
    if actual != node {
        bail!("Rendered PVE node name does not match this host");
    }
    fs::create_dir_all(state_dir())?;
    // Cooperative lock via atomic create. The guard removes it on every exit path,
    // including early `?` returns; it is only created once this run owns the lock.
    let lock = state_dir().join("lock");
    OpenOptions::new().write(true).create_new(true).open(&lock).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow::anyhow!("another broker operation is running")
        } else {
            anyhow::Error::new(e)
        }
    })?;
    let _guard = LockGuard(lock.clone());
    let result = match action {
        "grant" => {
            let request = stdin_json.context("grant requires a JSON request on stdin")?;
            let response = grant(&request, &node)?;
            println!("{}", serde_json::to_string(&response)?);
            Ok(())
        }
        "revoke" => {
            let lease = stdin_json
                .context("revoke requires JSON")?["lease"]
                .as_str()
                .context("lease")?
                .to_string();
            cleanup(&lease)
        }
        "expire" => expire(),
        "delete-legacy" => delete_legacy(),
        "info" => {
            let manifest = fs::read(manifest_path())?;
            use sha2::{Digest, Sha256};
            println!(
                "{}",
                serde_json::to_string(&json!({"node": node, "contract": hex::encode(Sha256::digest(&manifest))}))?
            );
            Ok(())
        }
        other => bail!("Usage: infra broker grant|revoke|expire|delete-legacy|info (got {other})"),
    };
    result
}

/// Removes the broker lock file when dropped.
struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Whether `action` carries a JSON request on stdin. The others must not wait for stdin to
/// close: over SSH from a terminal it never does, and `info` would hang.
pub fn takes_stdin(action: &str) -> bool {
    matches!(action, "grant" | "revoke")
}

/// Read a JSON request from stdin (used by the CLI wrapper).
pub fn read_stdin_json() -> Result<Option<Value>> {
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf)?;
    if buf.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&buf)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_validation_accepts_exact_shapes() {
        let allowed: Vec<String> = ["Sys.Modify", "Sys.Audit", "VM.Audit", "VM.Allocate", "Datastore.Audit", "SDN.Use", "Permissions.Modify"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let privs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let check = |path: &str, p: &[String]| validate_path_with(&allowed, path, p, "pve-lab");
        assert!(check("/", &privs(&["Sys.Modify"])).is_ok());
        assert!(check("/nodes/pve-lab", &privs(&["Sys.Audit"])).is_ok());
        assert!(check("/vms/100", &privs(&["VM.Audit"])).is_ok());
        assert!(check("/storage/local-lvm", &privs(&["Datastore.Audit"])).is_ok());
        assert!(check("/sdn/zones/localnetwork/vmbr2/20", &privs(&["SDN.Use"])).is_ok());
        assert!(check("/", &privs(&["VM.Allocate"])).is_err());
        assert!(check("/vms", &privs(&["VM.Allocate"])).is_err());
        assert!(check("/access", &privs(&["Permissions.Modify"])).is_err());
        assert!(check("/vms/100", &privs(&["Sys.Audit"])).is_err());
        assert!(check("/nodes/other", &privs(&["Sys.Audit"])).is_err());
    }
}

#[cfg(test)]
mod stdin_tests {
    use super::takes_stdin;

    #[test]
    fn only_grant_and_revoke_read_stdin() {
        assert!(takes_stdin("grant"));
        assert!(takes_stdin("revoke"));
        for action in ["info", "expire", "delete-legacy", "other"] {
            assert!(!takes_stdin(action), "{action} must not wait for stdin");
        }
    }
}
