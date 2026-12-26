//! Plan/apply with expiring PVE credentials, revoked on success or failure —
//! a port of `proxmox/provision.py`.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{evaluate, proxmox_dir, repo_root};
use crate::password;
use crate::plan;
use crate::pve::{Api, Pve, TlsPolicy};

// The host's forced-command shell (broker-shell.sh) accepts exactly `infra broker <action>`
// and runs the installed binary through sudo itself.
const REMOTE: &str = "infra";

/// Fingerprint of the provisioning inputs plus the tracked proxmox sources.
pub fn fingerprint(inputs: &[&Path]) -> Result<String> {
    let listing = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "-z", "proxmox"])
        .current_dir(repo_root())
        .output()?;
    let mut files: Vec<PathBuf> = String::from_utf8_lossy(&listing.stdout)
        .split('\0')
        .filter(|n| !n.is_empty())
        .map(|n| repo_root().join(n))
        .filter(|p| {
            p.is_file()
                && matches!(
                    p.extension().and_then(|e| e.to_str()),
                    Some("tf") | Some("hcl") | Some("py") | Some("json") | Some("sh")
                )
        })
        .collect();
    for input in inputs {
        files.push(input.to_path_buf());
    }
    files.push(repo_root().join("mise.toml"));
    let mut digest = Sha256::new();
    files.sort();
    for path in files {
        digest.update(path.to_string_lossy().as_bytes());
        digest.update(b"\0");
        digest.update(fs::read(&path)?);
    }
    Ok(hex::encode(digest.finalize()))
}

/// A temporary PVE API lease obtained through the restricted SSH broker account.
pub struct Lease {
    ssh: Vec<String>,
    id: String,
    token: Option<String>,
}

impl Lease {
    pub fn new(ssh: Vec<String>) -> Self {
        let id = {
            use std::time::{SystemTime, UNIX_EPOCH};
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            format!("{:016x}", (nanos as u64) ^ (std::process::id() as u64) << 32)
        };
        Lease { ssh, id, token: None }
    }

    fn call(&self, action: &str, payload: Option<&Value>, config_node: &str, contract: &str) -> Result<Value> {
        let mut command = Command::new("ssh");
        command.args(&self.ssh);
        command
            .arg(REMOTE)
            .arg("broker")
            .arg(action)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn()?;
        if let Some(payload) = payload {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(serde_json::to_string(payload)?.as_bytes())?;
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            // The remote script deliberately redacts secrets in its errors.
            bail!(
                "PVE access {action} failed: {}. Install the current host access bundle first.",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let _ = (config_node, contract);
        if stdout.trim().is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_str(&stdout)?)
        }
    }

    pub fn grant(
        &mut self,
        config: &Value,
        paths: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
        ttl: u64,
    ) -> Result<()> {
        let manifest = fs::read(proxmox_dir().join("host/permissions.json"))?;
        let contract = hex::encode(Sha256::digest(&manifest));
        let info = self.call("info", None, "", "")?;
        if info
            != json!({"node": config["proxmox"]["node_name"].as_str().unwrap(), "contract": contract})
        {
            bail!("PVE host access broker/contract does not match this checkout");
        }
        let payload = json!({
            "node": info["node"],
            "contract": contract,
            "lease": self.id,
            "ttl": ttl,
            "paths": paths.iter().map(|(p, s)| (p.clone(), json!(s.iter().cloned().collect::<Vec<_>>()))).collect::<serde_json::Map<String, Value>>(),
        });
        match self.call("grant", Some(&payload), "", "") {
            Ok(response) => {
                self.token = Some(response["token"].as_str().context("token in grant response")?.to_string());
                Ok(())
            }
            Err(e) => {
                let _ = self.call("revoke", Some(&json!({"lease": self.id})), "", "");
                Err(e)
            }
        }
    }

    pub fn revoke(&self) -> Result<()> {
        self.call("revoke", Some(&self.id_as_json()), "", "")?;
        println!("Removed temporary PVE API user, token, ACLs, and roles.");
        Ok(())
    }

    fn id_as_json(&self) -> Value {
        json!({"lease": self.id})
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }
}

pub struct ProvisionArgs {
    pub action: String,
    pub lab: bool,
    pub tfvars: String,
    pub provisioning_file: Option<String>,
    pub ssh_config: Option<String>,
    pub ssh_target: Option<String>,
    /// Your own key over NetBird instead of the recovery tunnel.
    pub admin: bool,
    pub ttl: u64,
}

/// Run one provisioning action (plan/apply/check/delete-legacy/expire).
pub fn run(args: ProvisionArgs) -> Result<()> {
    if !(300..=14400).contains(&args.ttl) {
        bail!("Choose a lease TTL between 300 and 14400 seconds");
    }
    if args.admin && args.lab {
        bail!("--admin is for production only");
    }
    let production_ssh = crate::site::production_ssh_config();
    let (tfvars, provisioning_file, ssh_config, ssh_target) = if args.lab {
        crate::lab::access(false)?;
        (
            "lab.generated.tfvars.json".to_string(),
            None,
            Some(".cache/lab/ssh_config".to_string()),
            Some("lab-pve-access".to_string()),
        )
    } else {
        (
            args.tfvars.clone(),
            // What `infra prod` prepared, unless told otherwise.
            args.provisioning_file.clone().or_else(|| {
                proxmox_dir().join(crate::host::PROVISION).is_file().then(|| crate::host::PROVISION.to_string())
            }),
            args.ssh_config.clone().or_else(|| production_ssh.is_file().then(|| production_ssh.display().to_string())),
            args.ssh_target.clone().or_else(|| production_ssh.is_file().then(|| "prod-pve-access".to_string())),
        )
    };
    // Admin mode goes by your own ~/.ssh/config instead of the recovery aliases.
    let (ssh_config, ssh_target) = if args.admin {
        let (own, prefix) = crate::site::admin_ssh(&proxmox_dir().join(&tfvars))?;
        (
            Some(args.ssh_config.clone().unwrap_or_else(|| own.display().to_string())),
            Some(args.ssh_target.clone().unwrap_or_else(|| format!("{prefix}pve-access"))),
        )
    } else {
        (ssh_config, ssh_target)
    };
    let tfvars_path = proxmox_dir().join(&tfvars);
    let mut inputs: Vec<&Path> = vec![tfvars_path.as_path()];
    let prov_path;
    if let Some(p) = &provisioning_file {
        prov_path = proxmox_dir().join(p);
        inputs.push(prov_path.as_path());
    }
    let extra: Vec<&Path> = inputs[1..].to_vec();
    let config = evaluate(
        &tfvars_path,
        "jsonencode({proxmox=var.proxmox,provision=var.provision,vms=var.vms,networks=var.networks,router=var.router,talos=var.talos,host=var.host})",
        &extra,
    )?;
    // Talos nodes are allowed in the lab (one virtual node, no passed-through NVMe); the production
    // endpoint is still refused.
    let endpoint = config["proxmox"]["endpoint"].as_str().unwrap_or("");
    let production = proxmox_dir().join("infrastructure.tfvars");
    if args.lab
        && (endpoint.contains("pve-lab.invalid")
            || production.is_file() && evaluate(&production, "jsonencode(var.proxmox)", &[])?["endpoint"] == endpoint)
    {
        bail!("Lab requires its own endpoint, not the production one");
    }

    // Options and target only: `Lease::call` runs the `ssh` program with this vector.
    let mut ssh: Vec<String> = vec![
        "-o".into(),
        // A security key may need its PIN.
        if args.admin { "BatchMode=no" } else { "BatchMode=yes" }.into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
    ];
    let broker_user = config["proxmox"]["access_broker_user"].as_str().unwrap_or("infra-access");
    if let Some(target) = &ssh_target {
        if target.contains('@') && target.split('@').next() != Some(broker_user) {
            bail!("The access broker must use the configured non-root access_broker_user");
        }
    }
    if let Some(cfg) = &ssh_config {
        ssh.push("-F".into());
        ssh.push(cfg.clone());
    }
    ssh.push("-l".into());
    ssh.push(broker_user.into());
    ssh.push("-p".into());
    ssh.push(
        config["proxmox"]["ssh_port"]
            .as_i64()
            .context("ssh_port")?
            .to_string(),
    );
    ssh.push(
        ssh_target.unwrap_or_else(|| {
            config["host"]["recovery_wireguard"]["address"]
                .as_str()
                .unwrap_or_default()
                .split('/')
                .next()
                .unwrap_or_default()
                .to_string()
        }),
    );

    if matches!(args.action.as_str(), "delete-legacy" | "expire") {
        let lease = Lease::new(ssh);
        lease.call(&args.action, None, "", "")?;
        println!("PVE access cleanup completed.");
        return Ok(());
    }

    // Validate the local recovery password source before any lease.
    password::check_local(&tfvars, provisioning_file.as_deref())?;

    let workspace = if args.lab { "lab" } else { "default" };
    let mut env = std::env::vars().collect::<std::collections::HashMap<_, _>>();
    for key in [
        "PROXMOX_VE_API_TOKEN",
        "PROXMOX_VE_USERNAME",
        "PROXMOX_VE_PASSWORD",
        "PROXMOX_VE_AUTH_TICKET",
        "PROXMOX_VE_SSH_ROOT_TICKET",
    ] {
        env.remove(key);
    }
    let tofu = ["tofu", "-chdir=proxmox"];
    let mut ws_cmd = Command::new(tofu[0]);
    ws_cmd
        .args(&tofu[1..])
        .args(["workspace", "select", "-or-create", workspace])
        .current_dir(repo_root());
    for (k, v) in &env {
        if k != "TF_WORKSPACE" {
            ws_cmd.env(k, v);
        }
    }
    if !ws_cmd.status()?.success() {
        bail!("workspace select failed");
    }
    let plan_name = if args.lab { "lab.tfplan" } else { "deployment.tfplan" };
    let cache = repo_root().join(".cache").join(workspace);
    fs::create_dir_all(&cache)?;
    let stamp = cache.join("plan-inputs.sha256");
    let mut plan_value: Option<Value> = None;
    if args.action == "apply" {
        let current = fingerprint(&inputs)?;
        if !stamp.is_file() || fs::read_to_string(&stamp)?.trim() != current {
            bail!("Inputs or provisioning source changed. Run and review a new plan before applying.");
        }
        let output = Command::new(tofu[0])
            .args(&tofu[1..])
            .args(["show", "-json", plan_name])
            .current_dir(repo_root())
            .envs(&env)
            .output()?;
        if !output.status.success() {
            bail!("tofu show failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        plan_value = Some(serde_json::from_slice(&output.stdout)?);
    }
    let requirements = plan::requirements(&config, plan_value.as_ref())?;
    if args.action == "apply" && !requirements.destructive.is_empty() {
        confirm_destructive(&requirements.destructive)?;
    }
    let paths = &requirements.paths;
    let mut lease = Lease::new(ssh);
    lease.grant(&config, paths, args.ttl)?;
    let result = (|lease: &Lease| -> Result<()> {
        let token = lease.token().context("lease token")?;
        // The API's own name points into the recovery tunnel. Over NetBird it answers behind the
        // page's proxy, with a certificate the system already trusts.
        let endpoint = if args.admin {
            config["proxmox"]["gui_url"].as_str().context("proxmox.gui_url is needed for --admin")?
        } else {
            config["proxmox"]["endpoint"].as_str().context("endpoint")?
        };
        let policy = if args.lab {
            let host = endpoint
                .trim_start_matches("https://")
                .split(':')
                .next()
                .unwrap_or("")
                .to_string();
            TlsPolicy::lab(endpoint, &host)?
        } else if args.admin {
            TlsPolicy::Verify
        } else {
            TlsPolicy::production()
        };
        let api = Api::new(endpoint, token, policy)?;
        pve_check(&api, &config, plan_value.as_ref())?;
        println!("Verified temporary effective privileges on {} exact ACL paths.", paths.len());
        if args.action == "check" {
            return Ok(());
        }
        let mut cmd = Command::new(tofu[0]);
        cmd.args(&tofu[1..]).current_dir(repo_root()).envs(&env);
        cmd.env("PROXMOX_VE_API_TOKEN", token);
        let authority = crate::host::authority();
        if args.admin {
            cmd.env("TF_VAR_api_endpoint", endpoint);
        } else if !args.lab && authority.is_file() {
            // OpenTofu talks to nothing but the Proxmox host here.
            cmd.env("SSL_CERT_FILE", authority);
        }
        if args.action == "plan" {
            fs::write(&stamp, "")?;
            let before = fingerprint(&inputs)?;
            let mut plan_args: Vec<String> = vec!["plan".into()];
            plan_args.extend(inputs.iter().map(|p| format!("-var-file={}", p.display())));
            plan_args.push(format!("-out={plan_name}"));
            cmd.args(&plan_args);
            if !cmd.status()?.success() {
                bail!("tofu plan failed");
            }
            if fingerprint(&inputs)? != before {
                bail!("Inputs changed during planning; plan again");
            }
            let saved = Command::new(tofu[0])
                .args(&tofu[1..])
                .args(["show", "-json", plan_name])
                .current_dir(repo_root())
                .envs(&env)
                .env("PROXMOX_VE_API_TOKEN", token)
                .output()?;
            if !saved.status.success() {
                bail!("tofu show failed: {}", String::from_utf8_lossy(&saved.stderr));
            }
            plan::requirements(&config, Some(&serde_json::from_slice(&saved.stdout)?))?;
            fs::write(&stamp, format!("{before}\n"))?;
        } else {
            cmd.args(["apply", plan_name]);
            if !cmd.status()?.success() {
                bail!("tofu apply failed");
            }
        }
        Ok(())
    })(&lease);
    let revoke = lease.revoke();
    // Kept even after a failed apply: the state records whatever was already created.
    let copied = if args.lab && args.action == "apply" { crate::apps::backup_state() } else { Ok(()) };
    result.and(revoke).and(copied)
}

fn pve_check(api: &dyn Pve, config: &Value, plan: Option<&Value>) -> Result<()> {
    crate::pve::check(api, config, plan)?;
    Ok(())
}

/// Ask a person to confirm destroying or replacing resources. Refuses without a terminal,
/// so unattended runs cannot destroy anything.
fn confirm_destructive(resources: &[String]) -> Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    println!("This apply DESTROYS or REPLACES these resources (their disks are deleted):");
    for resource in resources {
        println!("  - {resource}");
    }
    if !std::io::stdin().is_terminal() {
        bail!("Destructive changes need an interactive terminal to confirm; nothing was applied");
    }
    print!("Type 'yes' to continue: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if answer.trim() != "yes" {
        bail!("Cancelled; nothing was applied");
    }
    Ok(())
}
