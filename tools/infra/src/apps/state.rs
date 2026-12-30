use super::*;

pub(super) const GUESTS: [&str; 5] = ["router", "workstation", "caddy", "authentik", "netbird"];

pub(super) fn run(command: &mut Command, what: &str) -> Result<Vec<u8>> {
    let output = command.stderr(Stdio::inherit()).output().with_context(|| what.to_string())?;
    if !output.status.success() {
        bail!("{what} failed ({})", output.status);
    }
    Ok(output.stdout)
}

pub(super) fn age_recipient() -> Result<String> {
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
