//! Local lab artifact selection and access config — a port of `proxmox/lab.py`.
//! Never applies Terraform or changes a guest directly.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{atomic_json_write, evaluate, export, proxmox_dir, repo_root};

fn run(args: &[&str]) -> Result<()> {
    let status = Command::new(args[0])
        .args(&args[1..])
        .current_dir(repo_root())
        .status()?;
    if !status.success() {
        bail!("{} failed", args.join(" "));
    }
    Ok(())
}

/// Append (never replace) a selected artifact; preserve start flags of
/// existing selections. Mirrors lab.py select_artifact.
pub fn select_artifact(
    provision: &mut Value,
    role: &str,
    manifest: &Value,
    allow_unapplied: bool,
) -> Result<()> {
    let old = provision["nixos"].get(role).cloned();
    if let Some(old) = &old {
        if !allow_unapplied
            && (old["image_path"] != manifest["image_path"] || old["image_sha256"] != manifest["image_sha256"])
        {
            bail!("This role already has a different boot image. Use lab:update; protected disks are not replaced.");
        }
    }
    // The lab exists to run what it selects; an earlier choice is kept.
    let started = old
        .as_ref()
        .and_then(|o| o["started"].as_bool())
        .unwrap_or(true);
    let on_boot = old
        .as_ref()
        .and_then(|o| o["on_boot"].as_bool())
        // Guests must come back by themselves after the host reboots.
        .unwrap_or(true);
    provision["nixos"][role] = json!({
        "image_path": manifest["image_path"],
        "image_sha256": manifest["image_sha256"],
        "configuration_path": manifest.get("configuration_path").cloned().unwrap_or(Value::Null),
        "started": started,
        "on_boot": on_boot,
    });
    Ok(())
}

/// Content fingerprint of the Terraform sources plus lab inputs (lab.py plan_fingerprint).
pub fn plan_fingerprint() -> Result<String> {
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
                    Some("tf") | Some("hcl")
                )
        })
        .collect();
    files.push(crate::labconfig::rendered_path());
    let mut digest = Sha256::new();
    files.sort();
    for path in files {
        let rel = path.strip_prefix(repo_root()).unwrap_or(&path);
        digest.update(rel.to_string_lossy().as_bytes());
        digest.update(b"\0");
        digest.update(fs::read(&path)?);
    }
    Ok(hex::encode(digest.finalize()))
}

fn cache_dir() -> PathBuf {
    let dir = repo_root().join(".cache/lab");
    fs::create_dir_all(&dir).ok();
    dir
}

/// lab.py access: generate the lab SSH config(s).
pub fn access(workstation_mode: bool) -> Result<()> {
    let config = evaluate(&crate::labconfig::rendered_path(), "jsonencode(local.configuration)", &[])?;
    let via_workstation = workstation_mode;
    let key = std::env::var("LAB_SSH_KEY")
        .unwrap_or_else(|_| "~/.ssh/proxmox-lab-workstation".to_string());
    if !Path::new(&key.replace('~', &home())).is_file() {
        bail!("Missing SSH key {key}; set LAB_SSH_KEY to your lab key path");
    }
    let recovery = config["host"]["recovery_wireguard"]["address"]
        .as_str()
        .context("recovery address")?
        .split('/')
        .next()
        .unwrap()
        .to_string();
    let local = crate::config::on_workstation();
    let recovery = match config["proxmox"]["management_address"].as_str() {
        Some(address) if local => address.to_string(),
        _ => recovery,
    };
    let ssh_port = config["proxmox"]["ssh_port"].as_i64().context("ssh_port")?;
    let jump_user = config["proxmox"]["bootstrap_jump_user"].as_str().unwrap_or("infra-jump");
    let broker_user = config["proxmox"]["access_broker_user"].as_str().unwrap_or("infra-access");
    let bootstrap_user = config["access"]["bootstrap_username"].as_str().context("bootstrap_username")?;
    let internal_domain = config["internal_domain"].as_str().context("internal_domain")?;
    let mgmt_address = config["networks"]["mgmt"]["address"]
        .as_str()
        .unwrap()
        .split('/')
        .next()
        .unwrap()
        .to_string();
    // Lab host keys live in the lab's own known_hosts, so a stale entry for the same
    // address in the workstation's ~/.ssh/known_hosts cannot block lab connections.
    let known_hosts = cache_dir().join("known_hosts");
    let mut text = format!(
        "Host *\n  UserKnownHostsFile {}\n  StrictHostKeyChecking accept-new\n\
         Host lab-pve\n  HostName {recovery}\n  Port {ssh_port}\n  User {jump_user}\n\
         Host lab-pve-recovery\n  HostName {recovery}\n  Port {ssh_port}\n  User root\n\
         Host lab-pve-access\n  HostName {recovery}\n  Port {ssh_port}\n  User {broker_user}\n  ClearAllForwardings yes\n  RequestTTY no\n",
        known_hosts.display()
    );
    let vms = config["vms"].as_object().context("vms")?;
    for (name, vm) in vms {
        let (address, jump) = if name == "router" {
            (mgmt_address.clone(), "lab-pve".to_string())
        } else {
            (
                vm["address"].as_str().unwrap_or_default().split('/').next().unwrap_or_default().to_string(),
                if matches!(name.as_str(), "router" | "workstation") {
                    "lab-pve".to_string()
                } else {
                    "lab-workstation".to_string()
                },
            )
        };
        let (address, jump) = if via_workstation && name != "workstation" {
            (
                format!("{}.{internal_domain}", vm["name"].as_str().unwrap_or(name)),
                "lab-workstation".to_string(),
            )
        } else if via_workstation && std::env::var("LAB_WORKSTATION_HOST").is_ok() {
            let host = std::env::var("LAB_WORKSTATION_HOST").unwrap();
            if !host
                .chars()
                .all(|c| c.is_ascii() && (c.is_alphanumeric() || ".:-".contains(c)))
            {
                bail!("LAB_WORKSTATION_HOST must be an IP address or DNS hostname");
            }
            (host, String::new())
        } else if local {
            let address = if name == "workstation" { "127.0.0.1".to_string() } else { address };
            (address, String::new())
        } else {
            (address, jump)
        };
        text.push_str(&format!("Host lab-{name}\n  HostName {address}\n  User {bootstrap_user}\n"));
        if !jump.is_empty() {
            text.push_str(&format!("  ProxyJump {jump}\n"));
        }
    }
    text.push_str(&format!(
        "Host lab-router-recovery\n  HostName {mgmt_address}\n  User {bootstrap_user}\n{}",
        if local { "" } else { "  ProxyJump lab-pve\n" }
    ));
    text.push_str(&format!(
        "Host lab-*\n  IdentityFile \"{key}\"\n  IdentitiesOnly yes\n  PubkeyAuthentication yes\n  PreferredAuthentications publickey\n  CanonicalizeHostname no\n"
    ));
    let output = cache_dir().join(if via_workstation {
        "ssh_config-workstation"
    } else {
        "ssh_config"
    });
    fs::write(&output, text)?;
    println!(
        "Generated {}. Connect: ssh -F {} lab-workstation",
        output.display(),
        output.display()
    );
    Ok(())
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

/// lab.py check: evaluate the bootstrap NixOS systems and render the host bundle.
pub fn check() -> Result<()> {
    let snapshot = export(&crate::labconfig::rendered_path(), false)?;
    let nix = ["nix", "--extra-experimental-features", "nix-command flakes"];
    for name in ["router", "workstation", "caddy"] {
        let output = Command::new(nix[0])
            .args(&nix[1..])
            .args([
                "eval",
                "--no-update-lock-file",
                "--raw",
                &format!("path:{}#nixosConfigurations.{name}.config.system.build.toplevel.drvPath", snapshot.display()),
            ])
            .current_dir(repo_root())
            .output()?;
        if !output.status.success() {
            bail!("evaluating {name} failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        println!("Evaluated {name}: {}", String::from_utf8_lossy(&output.stdout).trim());
    }
    run(&[
        "nix",
        "--extra-experimental-features",
        "nix-command flakes",
        "build",
        "--no-update-lock-file",
        &format!("path:{}#proxmox-host", snapshot.display()),
        "--out-link",
        cache_dir().join("host").to_str().unwrap(),
    ])?;
    // The Nix bundle is read-only and does not contain the broker binary, which is built
    // by Cargo. Copy the bundle to a writable directory and add the binary there.
    let bundle = cache_dir().join("host-bundle");
    let _ = fs::remove_dir_all(&bundle);
    copy_tree(&cache_dir().join("host"), &bundle)?;
    let binary = repo_root().join("tools/infra/target/release/infra");
    fs::copy(&binary, bundle.join("infra"))
        .with_context(|| format!("copying {} into the host bundle", binary.display()))?;
    fs::set_permissions(bundle.join("infra"), Permissions::from_mode(0o755))?;
    run(&["bash", "-n", bundle.join("install-tofu-access.sh").to_str().unwrap()])?;
    println!("host bundle: {}", bundle.display());
    Ok(())
}

/// Recursively copy a directory tree, following symlinks and making files writable.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if fs::metadata(&source)?.is_dir() {
            copy_tree(&source, &target)?;
        } else {
            fs::copy(&source, &target)
                .with_context(|| format!("copying {}", source.display()))?;
            let mode = fs::metadata(&target)?.permissions().mode() | 0o600;
            fs::set_permissions(&target, Permissions::from_mode(mode))?;
        }
    }
    Ok(())
}

/// lab.py image ROLE: build one lab image and record its artifact metadata.
pub fn image(role: &str) -> Result<()> {
    let config = evaluate(&crate::labconfig::rendered_path(), "jsonencode(local.configuration)", &[])?;
    if !config["vms"].as_object().is_some_and(|v| v.contains_key(role)) {
        bail!("Choose a declared NixOS role, for example router or workstation");
    }
    let snapshot = export(&crate::labconfig::rendered_path(), false)?;
    let link = cache_dir().join(format!("{role}-image"));
    run(&[
        "nix",
        "--extra-experimental-features",
        "nix-command flakes",
        "build",
        "--print-build-logs",
        "--no-update-lock-file",
        &format!("path:{}#{role}-image", snapshot.display()),
        "--out-link",
        link.to_str().unwrap(),
    ])?;
    let vm_name = config["vms"][role]["name"].as_str().context("vm name")?;
    let image = link.join(format!("nixos-{vm_name}.qcow2"));
    let bytes = fs::read(&image)?;
    let checksum = hex::encode(Sha256::digest(&bytes));
    atomic_json_write(
        &cache_dir().join(format!("{role}.json")),
        &json!({
            // Relative to proxmox/, so the same entry works on the PC and on the workstation.
            "image_path": format!("../.cache/lab/{role}-image/nixos-{vm_name}.qcow2"),
            "image_sha256": checksum,
            "configuration_path": format!("../.cache/lab/{role}-image/configuration.json"),
        }),
        "",
    )?;
    println!("Built {role}; artifact recorded. Run: mise run lab:select {role}");
    Ok(())
}

/// lab.py select ROLE: verify the artifact checksum and append the selection.
pub fn select(role: &str) -> Result<()> {
    let config = evaluate(&crate::labconfig::rendered_path(), "jsonencode(local.configuration)", &[])?;
    if !config["vms"].as_object().is_some_and(|v| v.contains_key(role)) {
        bail!("Choose a declared NixOS role, for example router or workstation");
    }
    let artifact = cache_dir().join(format!("{role}.json"));
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(&artifact).with_context(|| format!("reading {}", artifact.display()))?)?;
    // Recorded relative to proxmox/, like the paths OpenTofu reads.
    let image = proxmox_dir().join(manifest["image_path"].as_str().context("image_path")?);
    let checksum = hex::encode(Sha256::digest(fs::read(&image).with_context(|| format!("reading {}", image.display()))?));
    if checksum != manifest["image_sha256"].as_str().unwrap_or("") {
        bail!("Artifact checksum changed; rebuild and inspect it");
    }
    let mut provision = crate::labconfig::read_provision()?;
    let old = provision["nixos"].get(role).cloned();
    let mut unapplied = false;
    if let Some(old) = &old {
        if old["image_path"] != manifest["image_path"] || old["image_sha256"] != manifest["image_sha256"] {
            let output = Command::new("tofu")
                .args(["-chdir=proxmox", "state", "list"])
                .current_dir(repo_root())
                .env("TF_WORKSPACE", "lab")
                .output()?;
            let prefix = format!("module.vms[{}]", serde_json::to_string(role)?);
            unapplied = output.status.success()
                && !String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|l| l.starts_with(&prefix));
        }
    }
    select_artifact(&mut provision, role, &manifest, unapplied)?;
    crate::labconfig::write_provision(&provision)?;
    let retained: Vec<&str> = provision["nixos"].as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
    println!("Selected {role}; retained: {}. Review mise run tofu:lab:plan next.", retained.join(", "));
    Ok(())
}

/// lab.py pin-images: pin metadata for existing selections without changing paths.
pub fn pin_images() -> Result<()> {
    let mut provision = crate::labconfig::read_provision()?;
    let entries: Vec<(String, Value)> = provision["nixos"]
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    for (name, entry) in entries {
        let image = PathBuf::from(entry["image_path"].as_str().context("image_path")?);
        let image = if image.is_absolute() {
            image
        } else {
            proxmox_dir().join(&image)
        };
        let metadata = image.parent().unwrap().join("configuration.json");
        serde_json::from_str::<Value>(&fs::read_to_string(&metadata)?)?;
        let checksum = hex::encode(Sha256::digest(fs::read(&image)?));
        if checksum != entry["image_sha256"].as_str().unwrap_or("") {
            bail!("Checksum mismatch for {name}; no selection changes saved");
        }
        let written = entry["image_path"].as_str().and_then(|p| p.rsplit_once('/')).map(|(dir, _)| format!("{dir}/configuration.json"));
        provision["nixos"][&name]["configuration_path"] = json!(written.context("image_path has no directory")?);
    }
    crate::labconfig::write_provision(&provision)?;
    println!("Pinned metadata for existing selected boot images; image paths, checksums and start flags were retained.");
    Ok(())
}

/// lab.py update ROLE: build the system closure and print guest update commands.
pub fn update(role: &str) -> Result<()> {
    let config = evaluate(&crate::labconfig::rendered_path(), "jsonencode(local.configuration)", &[])?;
    if !config["vms"].as_object().is_some_and(|v| v.contains_key(role)) {
        bail!("Choose a declared NixOS role, for example router or workstation");
    }
    let snapshot = export(&crate::labconfig::rendered_path(), false)?;
    let link = cache_dir().join(format!("{role}-system"));
    run(&[
        "nix",
        "--extra-experimental-features",
        "nix-command flakes",
        "build",
        "--print-build-logs",
        "--no-update-lock-file",
        &format!("path:{}#nixosConfigurations.{role}.config.system.build.toplevel", snapshot.display()),
        "--out-link",
        link.to_str().unwrap(),
    ])?;
    let destination = format!("lab-{role}");
    let remote_source = format!("/tmp/{}", snapshot.file_name().unwrap().to_string_lossy());
    let ssh_config = std::env::var("LAB_SSH_CONFIG").unwrap_or_else(|_| {
        let ws = cache_dir().join("ssh_config-workstation");
        if ws.is_file() {
            ".cache/lab/ssh_config-workstation".to_string()
        } else {
            ".cache/lab/ssh_config".to_string()
        }
    });
    println!("After lab:access and bootstrap password setup, run these commands from this checkout:");
    for command in secret_push_commands(role, &config, &ssh_config) {
        println!("{command}");
    }
    println!("scp -F {ssh_config} -r {} {destination}:/tmp/", snapshot.display());
    println!("ssh -t -F {ssh_config} {destination} sudo nixos-rebuild switch --flake path:{remote_source}#{role} --no-write-lock-file");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appending_keeps_earlier_start_flags_and_starts_the_new_role() {
        let mut provision = json!({"nixos": {"router": {"image_path": "/router.qcow2", "image_sha256": "a", "started": true, "on_boot": false}}, "talos": []});
        select_artifact(
            &mut provision,
            "workstation",
            &json!({"image_path": "/ws.qcow2", "image_sha256": "b"}),
            false,
        )
        .unwrap();
        assert_eq!(provision["nixos"]["router"]["started"], json!(true));
        assert_eq!(provision["nixos"]["workstation"]["started"], json!(true));
    }

    #[test]
    fn replacing_selected_boot_image_is_rejected() {
        let mut provision = json!({"nixos": {"router": {"image_path": "/old.qcow2", "image_sha256": "a"}}, "talos": []});
        let err = select_artifact(
            &mut provision,
            "router",
            &json!({"image_path": "/new.qcow2", "image_sha256": "b"}),
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("lab:update"), "{err}");
    }

    #[test]
    fn nixos_selection_keeps_the_talos_selection() {
        let mut provision = json!({"nixos": {}, "talos": ["talos-01"]});
        let manifest = json!({"image_path": "/r.qcow2", "image_sha256": "a"});
        select_artifact(&mut provision, "router", &manifest, false).unwrap();
        assert_eq!(provision["talos"], json!(["talos-01"]));
        assert!(provision["nixos"].get("router").is_some());
    }

    #[test]
    fn unapplied_selection_can_be_rebuilt() {
        let mut provision = json!({"nixos": {"router": {"image_path": "/old.qcow2", "image_sha256": "a", "started": false, "on_boot": false}}, "talos": []});
        select_artifact(
            &mut provision,
            "router",
            &json!({"image_path": "/new.qcow2", "image_sha256": "b"}),
            true,
        )
        .unwrap();
        assert_eq!(provision["nixos"]["router"]["image_path"], json!("/new.qcow2"));
    }
}

/// The one-time command that gives a guest its own age key; sops-nix decrypts with it on
/// every boot, so nothing has to be pushed again.
fn secret_push_commands(role: &str, config: &Value, ssh_config: &str) -> Vec<String> {
    if config["secrets"][role]["encrypted_file"].as_str().is_none() {
        return Vec::new();
    }
    let home = std::env::var("HOME").unwrap_or_default();
    vec![format!(
        "ssh -F {ssh_config} lab-{role} 'sudo install -D -m 0400 /dev/stdin /var/lib/sops-nix/key.txt' < {home}/.config/proxmox-lab/vm-keys/{role}.txt"
    )]
}
