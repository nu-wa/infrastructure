//! Which deployment the setup steps in `apps` work on: the lab or production. The steps are the
//! same code for both; only the addresses, keys and files here differ.
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use crate::config::{evaluate, proxmox_dir, repo_root};

pub struct Site {
    pub lab: bool,
    /// Production as the signed-in administrator over NetBird, not through the recovery path.
    pub admin: bool,
    pub tfvars: PathBuf,
    pub ssh_config: PathBuf,
    /// Put before a role name to get its SSH alias.
    pub prefix: &'static str,
    /// Folder with the age keys, outside the repository.
    pub keys: PathBuf,
    pub admin_key: &'static str,
    /// SOPS files, relative to proxmox/, with what the setup steps themselves use.
    pub identity: &'static str,
    pub directory: &'static str,
    /// OpenTofu state, and its encrypted copy on the Proxmox host.
    pub state: &'static str,
    pub state_copy: &'static str,
    sudo_password_file: Option<PathBuf>,
    sudo_password: OnceLock<String>,
}

static SITE: OnceLock<Site> = OnceLock::new();

/// Where `infra prod access` writes the recovery path's aliases.
pub fn production_ssh_config() -> PathBuf {
    repo_root().join(".cache/prod/ssh_config")
}

/// Admin mode writes no SSH config of its own: it uses yours, where each VM's alias is
/// `access.ssh_prefix` followed by the role.
pub fn admin_ssh(tfvars: &Path) -> Result<(PathBuf, String)> {
    let prefix = evaluate(tfvars, "jsonencode({ssh_prefix = var.access.ssh_prefix})", &[])?["ssh_prefix"].clone();
    let prefix = prefix.as_str().context("--admin needs access.ssh_prefix: what your ~/.ssh/config puts before a VM's name")?;
    Ok((home().join(".ssh/config"), prefix.to_string()))
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

pub fn site() -> &'static Site {
    SITE.get_or_init(|| Site {
        lab: true,
        admin: false,
        tfvars: crate::labconfig::rendered_path(),
        ssh_config: repo_root().join(".cache/lab/ssh_config"),
        prefix: "lab-",
        keys: home().join(".config/proxmox-lab"),
        admin_key: crate::apps::LAB_AGE_KEY,
        identity: "lab/secrets/netbird.sops.yaml",
        directory: "lab/secrets/directory.sops.yaml",
        state: "proxmox/terraform.tfstate.d/lab/terraform.tfstate",
        state_copy: "/root/infrastructure-state/lab.tfstate.sops",
        sudo_password_file: Some(home().join(".config/proxmox-lab/recovery-password")),
        sudo_password: OnceLock::new(),
    })
}

/// Work on production from here on. Must come before any setup step.
pub fn use_production(tfvars: &Path, sudo_password_file: Option<PathBuf>, admin: bool) -> Result<()> {
    let tfvars = tfvars.canonicalize().with_context(|| format!("no variables file {}", tfvars.display()))?;
    let keys = home().join(".config/infrastructure");
    if !keys.join("age-key.txt").is_file() {
        bail!("{} is missing: it opens the production secrets", keys.join("age-key.txt").display());
    }
    let (ssh_config, prefix) = if admin {
        let (config, prefix) = admin_ssh(&tfvars)?;
        // Chosen once for the whole run.
        (config, &*prefix.leak())
    } else {
        (production_ssh_config(), "prod-")
    };
    let production = Site {
        lab: false,
        tfvars,
        admin,
        ssh_config,
        prefix,
        keys,
        admin_key: "age-key.txt",
        identity: "secrets/identity.sops.yaml",
        directory: "secrets/identity.sops.yaml",
        state: "proxmox/terraform.tfstate",
        state_copy: "/root/infrastructure-state/production.tfstate.sops",
        sudo_password_file,
        sudo_password: OnceLock::new(),
    };
    if SITE.set(production).is_err() {
        bail!("the deployment was already chosen");
    }
    Ok(())
}

impl Site {
    pub fn configuration(&self) -> Result<Value> {
        evaluate(&self.tfvars, "jsonencode(local.configuration)", &[])
    }

    /// The guests' recovery password: from its file, INFRA_SUDO_PASSWORD, or asked for once.
    pub fn sudo_password(&self) -> Result<String> {
        if let Some(known) = self.sudo_password.get() {
            return Ok(known.clone());
        }
        let text = if let Some(file) = &self.sudo_password_file {
            fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?
        } else if let Ok(value) = std::env::var("INFRA_SUDO_PASSWORD") {
            value
        } else {
            let output = Command::new("bash")
                .args(["-c", "IFS= read -rsp 'Recovery password of the VMs: ' p < /dev/tty 2> /dev/tty && echo > /dev/tty && printf '%s' \"$p\""])
                .output()
                .context("ask for the password")?;
            if !output.status.success() {
                bail!("no terminal to ask for the recovery password: pass --sudo-password-file or INFRA_SUDO_PASSWORD");
            }
            String::from_utf8(output.stdout)?
        };
        let password = text.trim_end_matches('\n').to_string();
        if password.is_empty() || password.contains('\n') {
            bail!("the recovery password must be one line");
        }
        Ok(self.sudo_password.get_or_init(|| password).clone())
    }

    pub fn ssh(&self, role: &str, timeout: u32) -> Command {
        let mut command = Command::new("timeout");
        if !self.lab {
            // Lets ssh ask for a security key's PIN on the terminal.
            command.arg("--foreground");
        }
        command.arg(timeout.to_string()).args(["ssh", "-F"]).arg(&self.ssh_config);
        if self.lab {
            command.args(["-o", "BatchMode=yes"]);
        }
        command.args(["-o", "ConnectTimeout=45"]).arg(format!("{}{role}", self.prefix));
        command
    }

    /// Admin mode: run `script` as root on the guest, in the one root shell it has.
    pub fn admin_root(&self, role: &str, script: &str, length: u64, data: &mut dyn std::io::Read, timeout: u32) -> Result<String> {
        let enrolled = self.configuration()?["access"]["ldap"]["enabled_vms"].clone();
        if !enrolled.as_array().is_some_and(|vms| vms.iter().any(|vm| vm == role)) {
            bail!("{role} has no directory login, so your account cannot manage it: run this without --admin");
        }
        let ssh = || {
            let mut command = Command::new("ssh");
            command.arg("-F").arg(&self.ssh_config).args(["-o", "ConnectTimeout=45"]).arg(format!("{}{role}", self.prefix));
            command
        };
        crate::admin::root(&format!("{}{role}", self.prefix), ssh, script, length, data, timeout)
    }

    /// Production: write the recovery path's SSH aliases, which work before NetBird does.
    pub fn write_ssh_config(&self, key: Option<&Path>) -> Result<()> {
        if self.admin {
            bail!("admin mode uses your own ~/.ssh/config: there is nothing to write");
        }
        let folder = self.ssh_config.parent().context("cache directory")?;
        fs::create_dir_all(folder)?;
        fs::write(&self.ssh_config, ssh_config(&self.configuration()?, &folder.join("known_hosts"), key)?)?;
        let file = self.ssh_config.strip_prefix(repo_root()).unwrap_or(&self.ssh_config).display();
        println!("{file}: aliases prod-pve-recovery (root on the host), prod-<vm>. Try: ssh -F {file} prod-workstation");
        Ok(())
    }

    pub fn file(&self, relative: &str) -> PathBuf {
        proxmox_dir().join(relative)
    }
}

fn host(value: &Value, what: &str) -> Result<String> {
    Ok(value.as_str().and_then(|v| v.split('/').next()).filter(|v| !v.is_empty()).with_context(|| format!("{what} is not set"))?.to_string())
}

fn ssh_config(config: &Value, known_hosts: &Path, key: Option<&Path>) -> Result<String> {
    let proxmox = &config["proxmox"];
    let recovery = host(&config["host"]["recovery_wireguard"]["address"], "host.recovery_wireguard.address")?;
    let port = proxmox["ssh_port"].as_i64().context("proxmox.ssh_port")?;
    let jump = proxmox["bootstrap_jump_user"].as_str().unwrap_or("infra-jump");
    let broker = proxmox["access_broker_user"].as_str().unwrap_or("infra-access");
    let user = host(&config["access"]["bootstrap_username"], "access.bootstrap_username")?;
    let mut text = String::new();
    for (alias, login, extra) in
        [("pve", jump, ""), ("pve-recovery", "root", ""), ("pve-access", broker, "  ClearAllForwardings yes\n  RequestTTY no\n")]
    {
        text += &format!("Host prod-{alias}\n  HostName {recovery}\n  Port {port}\n  User {login}\n{extra}");
    }
    for (role, vm) in config["vms"].as_object().context("vms")? {
        // The host lets the jump account reach only these two; VMs accept SSH only from them.
        let (address, via) = match role.as_str() {
            "router" => (host(&config["networks"]["mgmt"]["address"], "networks.mgmt.address")?, "prod-pve"),
            "workstation" => (host(&vm["address"], "vms.workstation.address")?, "prod-pve"),
            _ => (host(&vm["address"], &format!("vms.{role}.address"))?, "prod-workstation"),
        };
        text += &format!("Host prod-{role}\n  HostName {address}\n  User {user}\n  ProxyJump {via}\n");
    }
    // One login per host, then shared: a security key wants a touch for each new connection.
    text += &format!(
        "Host prod-*\n  UserKnownHostsFile {}\n  StrictHostKeyChecking accept-new\n  PreferredAuthentications publickey\n  \
         ServerAliveInterval 15\n  ControlMaster auto\n  ControlPersist 4h\n  ControlPath ~/.ssh/cm-%C\n",
        known_hosts.display()
    );
    if let Some(key) = key {
        text += &format!("  IdentityFile \"{}\"\n  IdentitiesOnly yes\n", key.display());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn production_aliases_go_through_the_right_hosts() {
        let config = json!({
            "proxmox": {"ssh_port": 15231},
            "host": {"recovery_wireguard": {"address": "10.0.9.1/24"}},
            "access": {"bootstrap_username": "bootstrap"},
            "networks": {"mgmt": {"address": "10.0.2.254/24"}},
            "vms": {"router": {}, "workstation": {"address": "10.0.2.10/24"}, "garage": {"address": "10.0.10.15/24"}},
        });
        let text = ssh_config(&config, Path::new("/k"), None).unwrap();
        assert!(text.contains("Host prod-pve\n  HostName 10.0.9.1\n  Port 15231\n  User infra-jump\n"));
        assert!(text.contains("Host prod-router\n  HostName 10.0.2.254\n  User bootstrap\n  ProxyJump prod-pve\n"));
        assert!(text.contains("Host prod-workstation\n  HostName 10.0.2.10\n  User bootstrap\n  ProxyJump prod-pve\n"));
        assert!(text.contains("Host prod-garage\n  HostName 10.0.10.15\n  User bootstrap\n  ProxyJump prod-workstation\n"));
        assert!(!text.contains("IdentityFile"));
        assert!(ssh_config(&json!({"vms": {}}), Path::new("/k"), None).is_err());
    }
}
