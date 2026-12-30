use super::*;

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

/// Penpot's bucket on Garage, for what it stores (pictures, fonts, exports), and a key of its own.
pub fn penpot_storage_key() -> Result<()> {
    const FILE: &str = "penpot-s3.yaml";
    if crate::secretfile::exists(FILE) {
        bail!("delete secrets/{FILE}, and the old key on Garage, first to make a new one");
    }
    let config = crate::config::evaluate(&site().tfvars, "jsonencode(local.configuration)", &[])?;
    let name = config["vms"]["garage"]["name"].as_str().context("vms.garage.name")?;
    let id = format!("GK{}", hex::encode(crate::secretfile::random(12)?));
    let secret = hex::encode(crate::secretfile::random(32)?);
    let script = format!(
        "set -e; read -r id; read -r key; g() {{ docker exec {name} /garage \"$@\" >/dev/null; }}; \
         g bucket info penpot 2>/dev/null || g bucket create penpot; \
         g key import --yes -n penpot \"$id\" \"$key\"; \
         g bucket allow --read --write penpot --key \"$id\""
    );
    root("garage", &script, &format!("{id}\n{secret}\n"), SSH_TIMEOUT)?;
    let manifest = json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": {"name": "penpot-s3", "namespace": "penpot"},
        "stringData": {"access_key": id, "secret_key": secret},
    });
    crate::secretfile::write(FILE, &serde_yaml::to_string(&manifest)?)
}

/// Garage keeps its two secrets inside its configuration file, so the whole file is one.
pub(super) fn garage_toml() -> Result<String> {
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

pub(super) fn forgejo_env() -> Result<String> {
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
pub(super) fn database_password(config: &Value, owner: &str) -> Result<String> {
    let secrets = decrypt(&role_file(config, "database")?)?;
    let key = format!("{owner}_password");
    Ok(text(&secrets[key.as_str()], &key)?.to_string())
}

pub(super) fn forgejo_env_with(env: &str, password: &str, login: &str) -> String {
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
pub(super) fn deliver(config: &Value, role: &str, key: &str, value: String) -> Result<()> {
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
pub(super) fn install_vm_key(role: &str, encrypted: &str) -> Result<()> {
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
