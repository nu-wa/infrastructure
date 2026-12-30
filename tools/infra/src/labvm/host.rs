use super::*;

impl Lab {
    /// Copy the rendered host bundle to the lab host and set up networking, DNS, sysctl,
    /// administrator keys, sshd and the WireGuard recovery tunnel (lab.md sections 3 and 4).
    /// Stream the built images into Proxmox over the fast VM network path (before the firewall closes
    /// it), so `tofu apply` finds them already in the datastore instead of pushing 20 GB through WireGuard.
    pub fn preload_images(&self) -> Result<()> {
        let provision = crate::labconfig::read_provision()?;
        let nixos = provision["nixos"].as_object().context("no NixOS images selected; run `lab image` and `lab select` first")?;
        let base = repo_root().join("proxmox");
        for (role, entry) in nixos {
            let path = entry["image_path"].as_str().with_context(|| format!("{role}: no image_path"))?;
            let sha = entry["image_sha256"].as_str().with_context(|| format!("{role}: no image_sha256"))?;
            let target = format!("/var/lib/vz/import/nixos-{role}-{sha}.qcow2");
            if self.ssh(&format!("test -s {target}")).is_ok() {
                println!("{role}: image already on Proxmox");
                continue;
            }
            let started = std::time::Instant::now();
            let mut pack = Command::new("zstd")
                .args(["-T0", "-3", "-q", "-c"])
                .arg(base.join(path))
                .stdout(Stdio::piped())
                .spawn()
                .context("start zstd")?;
            let status = self
                .ssh_command()
                .arg(format!("mkdir -p /var/lib/vz/import && zstd -d -q > {target}.part && mv {target}.part {target}"))
                .stdin(Stdio::from(pack.stdout.take().context("no stdout")?))
                .status()
                .context("run ssh")?;
            if !pack.wait()?.success() || !status.success() {
                bail!("{role}: streaming the image to Proxmox failed");
            }
            println!("{role}: image on Proxmox ({} s)", started.elapsed().as_secs());
        }
        Ok(())
    }

    pub fn host_network(&self) -> Result<()> {
        let bundle = self.state.join("host-bundle");
        if !bundle.join("install-tofu-access.sh").is_file() {
            bail!("no host bundle; run `infra lab check` first");
        }
        let rendered: Value = serde_json::from_str(&fs::read_to_string(crate::labconfig::rendered_path())?)?;
        let dns = rendered["host"]["dns_resolvers"][0].as_str().context("host.dns_resolvers is empty")?;
        let mut pack = Command::new("tar")
            .args(["-cf", "-", "-C"])
            .arg(&bundle)
            .arg(".")
            .arg("-C")
            .arg(repo_root().join("proxmox/host"))
            .arg("install-packages.sh")
            .stdout(Stdio::piped())
            .spawn()
            .context("start tar")?;
        let sent = self
            .ssh_command()
            .arg("rm -rf /root/proxmox-host-lab && mkdir -p /root/proxmox-host-lab && tar -xf - -C /root/proxmox-host-lab")
            .stdin(Stdio::from(pack.stdout.take().context("no tar output")?))
            .status()?;
        if !pack.wait()?.success() || !sent.success() {
            bail!("copying the host bundle failed");
        }
        println!("host: bundle copied; configuring packages, networking, keys and sshd");
        self.ssh(&format!(
            "set -e; export DEBIAN_FRONTEND=noninteractive; cd /root/proxmox-host-lab; bash install-packages.sh >/dev/null 2>&1; \
             [ -e /root/interfaces.before-lab ] || cp -a /etc/network/interfaces /root/interfaces.before-lab; \
             install -m 0644 etc/network/interfaces /etc/network/interfaces; ifreload -a; \
             pvesh set /nodes/$(hostname -s)/dns --dns1 {dns} --search \"$(sed -n 's/^search //p' /etc/resolv.conf | head -1 | cut -d' ' -f1 | grep . || echo localdomain)\"; \
             install -D -m 0644 etc/sysctl.d/90-infrastructure.conf /etc/sysctl.d/90-infrastructure.conf; sysctl --system >/dev/null; \
             bash install-admin-ssh-keys.sh admin-authorized-keys; \
             install -D -m 0644 etc/ssh/sshd_config.d/10-infrastructure.conf /etc/ssh/sshd_config.d/10-infrastructure.conf; \
             sshd -t; systemctl reload ssh"
        ))?;
        println!("host: configuring the WireGuard recovery tunnel");
        let public = self.ssh(
            "set -e; cd /root/proxmox-host-lab; umask 077; install -d -m 0700 /etc/wireguard; \
             [ -s /etc/wireguard/recovery.key ] || wg genkey > /etc/wireguard/recovery.key; \
             install -m 0600 etc/wireguard/wg-recovery.conf /etc/wireguard/wg-recovery.conf; \
             systemctl enable wg-quick@wg-recovery >/dev/null 2>&1; systemctl restart wg-quick@wg-recovery; \
             wg pubkey < /etc/wireguard/recovery.key",
        )?;
        let config_dir = PathBuf::from(std::env::var("HOME")?).join(".config/proxmox-lab");
        let client_key = fs::read_to_string(config_dir.join("recovery-client.key"))?.trim().to_string();
        let example = fs::read_to_string(bundle.join("recovery-client.conf.example"))?;
        let mut section = "";
        let mut lines = Vec::new();
        for line in example.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                section = if trimmed.eq_ignore_ascii_case("[Interface]") { "interface" } else { "peer" };
            }
            let key = trimmed.split('=').next().unwrap_or("").trim();
            lines.push(match (section, key) {
                ("interface", "PrivateKey") => format!("PrivateKey = {client_key}"),
                ("peer", "PublicKey") => format!("PublicKey = {}", public.trim()),
                ("peer", "Endpoint") => format!("Endpoint = 127.0.0.1:{}", self.wireguard_port()),
                _ => line.to_string(),
            });
        }
        let target = config_dir.join("recovery-client.conf");
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&target)?;
        writeln!(file, "{}", lines.join("\n"))?;
        println!("host: tunnel client config written to {}", target.display());
        println!("Now run, in your own terminal (needs sudo):");
        println!("  sudo wg-quick down {0} 2>/dev/null; sudo wg-quick up {0}", target.display());
        Ok(())
    }

    pub(super) fn wireguard_port(&self) -> u16 {
        std::env::var("PROXMOX_LAB_WG_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(51821)
    }

    /// Over the recovery tunnel: enable the host firewall and install the access broker
    /// (lab.md section 5), then check that the broker answers.
    pub fn host_firewall(&self) -> Result<()> {
        crate::lab::access(false)?;
        let config = repo_root().join(".cache/lab/ssh_config");
        let over_tunnel = |script: &str| -> Result<String> {
            let output = Command::new("ssh")
                .args(["-F", &config.display().to_string(), "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
                .args(["lab-pve-recovery", script])
                .stdin(Stdio::null())
                .output()?;
            if !output.status.success() {
                bail!("over the tunnel: {}", String::from_utf8_lossy(&output.stderr).trim());
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        };
        over_tunnel("true").context("the WireGuard tunnel is not up; run the sudo wg-quick command printed by host-network")?;
        // The bundle may have been re-rendered since host-network ran; send the current one and
        // apply its interfaces file (extra public addresses live there).
        let bundle = self.state.join("host-bundle");
        let mut pack = Command::new("tar")
            .args(["-cf", "-", "-C"])
            .arg(&bundle)
            .arg(".")
            .stdout(Stdio::piped())
            .spawn()
            .context("start tar")?;
        let sent = Command::new("ssh")
            .args(["-F", &config.display().to_string(), "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "lab-pve-recovery"])
            .arg("mkdir -p /root/proxmox-host-lab && tar -xf - -C /root/proxmox-host-lab")
            .stdin(Stdio::from(pack.stdout.take().context("no tar output")?))
            .status()?;
        if !pack.wait()?.success() || !sent.success() {
            bail!("copying the host bundle over the tunnel failed");
        }
        over_tunnel(
            "set -e; cd /root/proxmox-host-lab; install -m 0644 etc/network/interfaces /etc/network/interfaces; ifreload -a",
        )?;
        println!("host: enabling the firewall and installing the access broker");
        over_tunnel(
            "set -e; cd /root/proxmox-host-lab; pvesh set /cluster/firewall/options --enable 0; \
             install -D -m 0644 etc/nftables.conf /etc/nftables.conf; \
             install -D -m 0644 etc/nftables.d/50-infrastructure.nft /etc/nftables.d/50-infrastructure.nft; \
             cp -r etc/systemd/system/. /etc/systemd/system/; nft -c -f /etc/nftables.conf; \
             systemctl daemon-reload; systemctl enable --now nftables; bash install-tofu-access.sh",
        )?;
        self.install_ingress(&over_tunnel)?;
        let info = Command::new("ssh")
            .args(["-F", &config.display().to_string(), "-o", "BatchMode=yes", "lab-pve-access", "infra broker info"])
            .output()?;
        if !info.status.success() {
            bail!("the access broker does not answer: {}", String::from_utf8_lossy(&info.stderr).trim());
        }
        println!("host: access broker answers through the tunnel");
        Ok(())
    }

    /// Lab-only rules that deliver the stand-in public addresses to the router's ingress
    /// addresses. Written next to the production rules and included from the same nftables file.
    pub(super) fn install_ingress(&self, over_tunnel: &dyn Fn(&str) -> Result<String>) -> Result<()> {
        let rendered: Value = serde_json::from_str(&fs::read_to_string(crate::labconfig::rendered_path())?)?;
        let plan = ingress_plan(&rendered)?;
        let host = &rendered["host"];
        let public = host["public_address"].as_str().context("host.public_address missing")?.split('/').next().unwrap_or_default();
        let bridge = host["public_bridge"].as_str().context("host.public_bridge missing")?;
        let rules = ingress_rules(&plan, public, bridge);
        let include = "include \"/etc/nftables.d/60-lab-ingress.nft\"";
        over_tunnel(&format!(
            "set -e; printf '%s' '{rules}' > /etc/nftables.d/60-lab-ingress.nft; \
             grep -qF '{include}' /etc/nftables.conf || echo '{include}' >> /etc/nftables.conf; \
             nft -c -f /etc/nftables.conf; systemctl reload nftables 2>/dev/null || systemctl restart nftables"
        ))?;
        println!("host: {} lab ingress rules installed", plan.len());
        Ok(())
    }

    /// Health check for scheduled runs: the QEMU process must exist and the PVE host must
    /// answer over the WireGuard recovery route. On failure, save a console screenshot so a
    /// kernel panic can be seen, then fail.
    pub fn health(&self) -> Result<()> {
        if self.running_pid().is_none() {
            bail!("lab QEMU is not running");
        }
        let config = repo_root().join(".cache/lab/ssh_config");
        let known = self.state.join("known_hosts");
        let output = Command::new("ssh")
            .args(["-F", &config.display().to_string()])
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"])
            .args(["-o", &format!("UserKnownHostsFile={}", known.display())])
            .args(["lab-pve-recovery", "qm list"])
            .output()?;
        if !output.status.success() {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            let shot = self.state.join(format!("health-failure-{stamp}.png"));
            let _ = self.screendump(&shot);
            bail!("lab host does not answer over the recovery tunnel; screenshot: {}", shot.display());
        }
        let running = String::from_utf8_lossy(&output.stdout).lines().filter(|l| l.contains(" running ")).count();
        println!("ok: lab host answers; {running} VM(s) running");
        Ok(())
    }
}
