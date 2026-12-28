//! Production secrets: one SOPS file per VM, readable by your key and that VM's own key.
//!
//! What the restored data depends on is copied from the old server, credentials come from
//! prod.env, and everything else is generated once and then kept. Running it again changes
//! only what those inputs changed. Values never appear in output or in command arguments.
use crate::apps::{decrypt_with, encrypt_for, ensure_age_key, feed, public_key, random};
use crate::config::{evaluate, proxmox_dir};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// "database" comes first: other files repeat its passwords.
const ROLES: [&str; 12] = [
    "database", "authentik", "netbird", "caddy", "garage", "forgejo", "harbor", "router", "workstation", "runner", "nfs",
    "crowdsec",
];
const IDENTITY: &str = "secrets/identity.sops.yaml";

struct Store {
    admin_key: PathBuf,
    vm_keys: PathBuf,
}

impl Store {
    fn load(&self, file: &str) -> Result<Value> {
        let path = proxmox_dir().join(file);
        if path.is_file() { decrypt_with(&path, &self.admin_key) } else { Ok(json!({})) }
    }

    fn save(&self, file: &str, value: &Value, vm: Option<&str>) -> Result<()> {
        let mut recipients = vec![public_key(&self.admin_key)?];
        if let Some(role) = vm {
            let key = self.vm_keys.join(format!("{role}.txt"));
            ensure_age_key(&key)?;
            recipients.push(public_key(&key)?);
        }
        encrypt_for(&proxmox_dir().join(file), value, &recipients)
    }
}

/// One file's values: `set` replaces, `generate` and `later` only fill gaps.
struct Entry {
    value: Value,
    notes: Vec<String>,
}

impl Entry {
    fn set(&mut self, key: &str, value: String, source: &str) {
        self.value[key] = json!(value);
        self.notes.push(format!("{key} ({source})"));
    }

    fn generate(&mut self, key: &str, args: &[&str]) -> Result<()> {
        if self.value[key].as_str().is_some_and(|v| !v.is_empty()) {
            self.notes.push(format!("{key} (kept)"));
            return Ok(());
        }
        let value = random(args)?;
        self.set(key, value, "generated");
        Ok(())
    }

    /// Issued by a service during setup; empty until then.
    fn later(&mut self, key: &str) {
        if self.value[key].as_str().is_none() {
            self.value[key] = json!("");
        }
        let state = if self.value[key] == "" { "empty until setup" } else { "kept" };
        self.notes.push(format!("{key} ({state})"));
    }

    fn get(&self, key: &str) -> Result<String> {
        Ok(self.value[key].as_str().filter(|v| !v.is_empty()).with_context(|| format!("{key} is missing"))?.to_string())
    }
}

pub(crate) fn parse_env(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(|line| line.trim().trim_start_matches("export "))
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| {
            let value = value.trim();
            let quoted = ['"', '\''].iter().find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q));
            (key.trim().to_string(), quoted.unwrap_or(value).to_string())
        })
        .collect()
}

fn required<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Result<&'a str> {
    env.get(key).map(String::as_str).filter(|v| !v.is_empty()).with_context(|| format!("prod.env has no {key}"))
}

/// The password the cluster's own Secret already holds, so mail needs no change there.
fn mail_password(file: &Path) -> Result<String> {
    use serde::Deserialize;
    let text = fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    for document in serde_yaml::Deserializer::from_str(&text) {
        let document = Value::deserialize(document).context("mail secrets are not valid YAML")?;
        let single = [document.clone()];
        for item in document["items"].as_array().map_or(&single[..], |items| &items[..]) {
            if item["kind"] == "Secret" && item["metadata"]["name"] == "pgsql-mailu" {
                let encoded = item["data"]["password"].as_str().context("pgsql-mailu has no password")?;
                let mut decode = Command::new("base64");
                decode.arg("-d").stdout(Stdio::piped());
                let output = feed(decode, encoded.as_bytes())?;
                if !output.status.success() {
                    bail!("the mail password is not valid base64");
                }
                return String::from_utf8(output.stdout).context("the mail password is not text");
            }
        }
    }
    bail!("{} has no Secret named pgsql-mailu", file.display())
}

fn metrics_token(garage: &str) -> Result<String> {
    garage
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "metrics_token")
        .map(|(_, value)| value.trim().trim_matches('"').to_string())
        .filter(|token| !token.is_empty())
        .context("the old garage.toml has no metrics_token")
}

/// A Kubernetes Secret for Flux, encrypted to the cluster's key by the repository's .sops.yaml.
/// Only the cluster can read it back, so an existing file is left alone: delete it to renew it.
fn cluster_secret(name: &str, namespace: &str, key: &str, value: &str) -> Result<()> {
    let file = format!("secrets/kubernetes/{name}.yaml");
    let path = proxmox_dir().join(&file);
    if path.is_file() {
        println!("{file}: kept");
        return Ok(());
    }
    let secret = json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": name, "namespace": namespace },
        "stringData": { key: value },
    });
    let mut command = Command::new("sops");
    command
        .current_dir(crate::config::repo_root())
        .args(["--encrypt", "--input-type", "json", "--output-type", "yaml", "--filename-override"])
        .arg(format!("secrets/{name}.yaml"))
        .arg("/dev/stdin")
        .stdout(Stdio::piped());
    let output = feed(command, secret.to_string().as_bytes())?;
    if !output.status.success() {
        bail!("sops could not encrypt {file}");
    }
    fs::create_dir_all(path.parent().context("directory")?)?;
    fs::write(&path, output.stdout)?;
    println!("{file}: {key}");
    Ok(())
}

fn write_private(path: &Path, content: &[u8]) -> Result<()> {
    fs::create_dir_all(path.parent().context("directory")?)?;
    fs::write(path, content)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// Where an app in the cluster finds its database, named like its login. The password is hexadecimal, so it needs no escaping.
pub(crate) fn postgres_url(config: &Value, name: &str, password: &str) -> Result<String> {
    let host = config["vms"]["database"]["name"].as_str().context("the database VM has no name")?;
    let domain = config["internal_domain"].as_str().context("internal_domain is not set")?;
    Ok(format!("postgres://{name}:{password}@{host}.{domain}:5432/{name}"))
}

pub fn run(from: &Path) -> Result<()> {
    let settings = PathBuf::from(std::env::var("HOME").context("HOME is not set")?).join(".config/infrastructure");
    let store = Store { admin_key: settings.join("age-key.txt"), vm_keys: settings.join("vm-keys") };

    // Read every input first: a missing one must not leave half the files written.
    let env = parse_env(&fs::read_to_string(from.join("prod.env")).context("read prod.env")?);
    let mut ovh = String::new();
    for key in ["OVH_APPLICATION_KEY", "OVH_APPLICATION_SECRET", "OVH_CONSUMER_KEY"] {
        ovh += &format!("{key}={}\n", required(&env, key)?);
    }
    let recovery = required(&env, "RECOVERY_PASSWORD")?;
    let mail = mail_password(&from.join("db-dumps/mailu-secrets.yaml"))?;
    let garage = fs::read_to_string(from.join("restore/garage/garage/garage.toml")).context("read the old garage.toml")?;
    if !garage.contains("rpc_secret") {
        bail!("the old garage.toml has no rpc_secret");
    }

    let config = evaluate(&proxmox_dir().join("infrastructure.tfvars"), "jsonencode(local.configuration)", &[])?;

    ensure_age_key(&store.admin_key)?;

    let mut identity = Entry { value: store.load(IDENTITY)?, notes: Vec::new() };
    for (key, args) in [
        ("oidc_client_secret", ["-hex", "32"]),
        ("ksbh_client_secret", ["-hex", "32"]),
        ("grafana_client_secret", ["-hex", "32"]),
        ("forgejo_client_secret", ["-hex", "32"]),
        ("media_ldap_password", ["-hex", "32"]),
        ("proof_of_work_secret", ["-hex", "32"]),
        ("relay_secret", ["-hex", "32"]),
        ("store_encryption_key", ["-base64", "32"]),
        ("owner_password", ["-hex", "24"]),
        ("authentik_admin_password", ["-hex", "24"]),
        ("ldap_bind_password", ["-hex", "32"]),
    ] {
        identity.generate(key, &args)?;
    }
    store.save(IDENTITY, &identity.value, None)?;
    println!("{IDENTITY}: {}", identity.notes.join(", "));

    let mut database = BTreeMap::new();
    for role in ROLES {
        let file = format!("secrets/vms/{role}.sops.yaml");
        let mut entry = Entry { value: store.load(&file)?, notes: Vec::new() };
        entry.set("sssd_env", format!("SSSD_LDAP_DEFAULT_AUTHTOK={}\n", identity.get("ldap_bind_password")?), "generated");
        if !matches!(role, "authentik" | "database" | "netbird") {
            entry.later("netbird_setup_key");
        }
        match role {
            "database" => {
                for owner in ["authentik", "forgejo", "harbor", "ksbh"] {
                    let key = format!("{owner}_password");
                    entry.generate(&key, &["-hex", "24"])?;
                    database.insert(owner, entry.get(&key)?);
                }
                if entry.value["mailu_password"].as_str().is_none_or(str::is_empty) {
                    entry.set("mailu_password", mail.clone(), "copied from the cluster");
                }
            }
            "authentik" => {
                entry.set("postgresql_password", database["authentik"].clone(), "same as database");
                entry.generate("authentik_secret_key", &["-hex", "48"])?;
                entry.generate("step_ca_password", &["-hex", "32"])?;
                entry.set(
                    "oidc_env",
                    format!(
                        "NETBIRD_OIDC_CLIENT_SECRET={}\nKSBH_OIDC_CLIENT_SECRET={}\nGRAFANA_OIDC_CLIENT_SECRET={}\nFORGEJO_OIDC_CLIENT_SECRET={}\nMEDIA_LDAP_PASSWORD={}\n",
                        identity.get("oidc_client_secret")?,
                        identity.get("ksbh_client_secret")?,
                        identity.get("grafana_client_secret")?,
                        identity.get("forgejo_client_secret")?,
                        identity.get("media_ldap_password")?
                    ),
                    "generated",
                );
                let admin = identity.get("authentik_admin_password")?;
                entry.set("bootstrap_env", format!("AUTHENTIK_BOOTSTRAP_PASSWORD={admin}\n"), "generated");
                entry.later("ldap_outpost_env");
            }
            "netbird" => entry.set(
                "netbird_env",
                format!(
                    "NB_SETUP_PAT_ENABLED=true\nNB_AUTH_SECRET={}\nNB_STORE_ENCRYPTION_KEY={}\n",
                    identity.get("relay_secret")?,
                    identity.get("store_encryption_key")?
                ),
                "generated",
            ),
            "caddy" => entry.set("ovh_env", ovh.clone(), "from prod.env"),
            // The old file as it is: the data was written with its rpc_secret and lmdb setting.
            "garage" => {
                if entry.value["garage_toml"].as_str().is_none_or(str::is_empty) {
                    entry.set("garage_toml", garage.clone(), "copied from the old server");
                }
            }
            // Only the new database password. The other keys are in the app.ini that comes back with
            // the data; its SECRET_KEY is empty, and setting one would make stored secrets unreadable.
            "forgejo" => entry.set(
                "forgejo_env",
                format!(
                    "FORGEJO__database__PASSWD={}\nAUTHENTIK_CLIENT_SECRET={}\n",
                    database["forgejo"],
                    identity.get("forgejo_client_secret")?
                ),
                "same as database and identity",
            ),
            "harbor" => {
                entry.set("postgresql_password", database["harbor"].clone(), "same as database");
                entry.generate("redis_password", &["-hex", "16"])?;
                // Only used for an empty database; the restored one keeps its own admin password.
                entry.generate("admin_password", &["-hex", "16"])?;
            }
            // Its registration and registry login, copied from the old runner: the restored Forgejo
            // still knows it.
            "runner" => {
                entry.later("runner_env");
                for (key, name) in [("runner_file", ".runner"), ("docker_config", "config.json")] {
                    match fs::read_to_string(from.join("runner").join(name)) {
                        Ok(text) => {
                            serde_json::from_str::<Value>(&text).with_context(|| format!("runner/{name} is not valid JSON"))?;
                            entry.set(key, text, "copied from the old server");
                        }
                        Err(_) => entry.later(key),
                    }
                }
            }
            _ => {}
        }
        store.save(&file, &entry.value, Some(role))?;
        println!("{file}: {}", entry.notes.join(", "));
    }

    for (name, namespace, key, value) in [
        ("ksbh-oidc", "ksbh", "client_secret", identity.get("ksbh_client_secret")?),
        ("ksbh-pow", "ksbh", "secret", identity.get("proof_of_work_secret")?),
        ("ksbh-postgres", "ksbh", "postgres-url", postgres_url(&config, "ksbh", &database["ksbh"])?),
        ("grafana-oidc", "victoria-metrics", "client_secret", identity.get("grafana_client_secret")?),
        ("jellyfin-ldap", "media", "password", identity.get("media_ldap_password")?),
        ("garage-metrics", "victoria-metrics", "token", metrics_token(&garage)?),
    ] {
        cluster_secret(name, namespace, key, &value)?;
    }

    let mut passwd = Command::new("openssl");
    passwd.args(["passwd", "-6", "-stdin"]).stdout(Stdio::piped());
    let hash = feed(passwd, format!("{recovery}\n").as_bytes())?;
    if !hash.status.success() || !hash.stdout.starts_with(b"$6$") {
        bail!("openssl could not hash the recovery password");
    }
    write_private(&settings.join("recovery-password.hash"), &hash.stdout)?;
    println!("{}: recovery password hash", settings.join("recovery-password.hash").display());
    println!("Back up {} outside this PC: it opens every file above.", settings.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ksbh_reaches_its_database_by_name() {
        let config = json!({ "internal_domain": "vm.lab.test", "vms": { "database": { "name": "database" } } });
        assert_eq!(postgres_url(&config, "ksbh", "0a").unwrap(), "postgres://ksbh:0a@database.vm.lab.test:5432/ksbh");
        assert_eq!(postgres_url(&config, "nightshift", "0b").unwrap(), "postgres://nightshift:0b@database.vm.lab.test:5432/nightshift");
        assert!(postgres_url(&json!({}), "ksbh", "0a").is_err());
    }

    #[test]
    fn env_files_are_parsed() {
        let env = parse_env("# note\nA=1\nexport B=\"two words\"\nC='x=y'\nD=\nE=\"half\n");
        assert_eq!(env["A"], "1");
        assert_eq!(env["B"], "two words");
        assert_eq!(env["C"], "x=y");
        assert_eq!(env["E"], "\"half");
        assert!(required(&env, "D").is_err());
        assert!(required(&env, "missing").is_err());
    }

    #[test]
    fn mail_password_comes_from_the_right_secret() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(
            file.path(),
            "kind: List\nitems:\n- kind: Secret\n  metadata: {name: other}\n  data: {password: bm8=}\n---\nkind: List\nitems:\n- kind: Secret\n  metadata: {name: pgsql-mailu}\n  data: {password: eWVz}\n",
        )
        .unwrap();
        assert_eq!(mail_password(file.path()).unwrap(), "yes");
    }

    #[test]
    fn metrics_token_is_read_from_garage() {
        assert_eq!(metrics_token("admin_token = \"a\"\nmetrics_token = \"b=c\"\n").unwrap(), "b=c");
        assert!(metrics_token("rpc_secret = \"x\"\n").is_err());
    }

    #[test]
    fn generated_values_are_kept() {
        let mut entry = Entry { value: json!({"a": "old"}), notes: Vec::new() };
        entry.generate("a", &["-hex", "8"]).unwrap();
        entry.generate("b", &["-hex", "8"]).unwrap();
        entry.later("c");
        assert_eq!(entry.value["a"], "old");
        assert_eq!(entry.get("b").unwrap().len(), 16);
        assert_eq!(entry.value["c"], "");
    }
}
