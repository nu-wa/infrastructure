//! Production: prepare a freshly installed Proxmox VE host, and the images it gets.
//!
//! `setup` runs over plain SSH on the public address, right after the installation. It ends with
//! SSH moved to the configured port and the WireGuard tunnel up. `firewall` then runs over that
//! tunnel, so the rules that close the public address cannot lock anyone out unnoticed.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config::{atomic_json_write, export, proxmox_dir, repo_root};
use crate::password::shlex_quote;
use crate::site::site;

const REMOTE: &str = "/root/proxmox-host";
/// Which images and Talos nodes OpenTofu creates; `select` writes it.
pub const PROVISION: &str = "provisioning.tfvars.json";

fn cache() -> PathBuf {
    repo_root().join(".cache/prod")
}

/// The Proxmox host's own certificate authority, once `setup` has fetched it.
pub fn authority() -> PathBuf {
    cache().join("pve-root-ca.pem")
}

fn text<'a>(value: &'a Value, what: &str) -> Result<&'a str> {
    value.as_str().filter(|v| !v.is_empty()).with_context(|| format!("{what} is not set"))
}

/// Run a script on the host and return its output; its error output is shown as it comes.
fn on(mut ssh: Command, script: &str) -> Result<String> {
    let output = ssh.arg(script).stdin(Stdio::null()).stderr(Stdio::inherit()).output().context("run ssh")?;
    if !output.status.success() {
        bail!("the host refused a step ({}); see the lines above", output.status);
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn nix_build(attribute: &str, link: &Path) -> Result<()> {
    let snapshot = export(&site().tfvars, false)?;
    let status = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes", "build", "--no-update-lock-file"])
        .arg(format!("path:{}#{attribute}", snapshot.display()))
        .arg("--out-link")
        .arg(link)
        .status()
        .context("run nix build")?;
    if !status.success() {
        bail!("building {attribute} failed");
    }
    Ok(())
}

/// Send the rendered files, the package script and this program.
fn send_bundle(mut ssh: Command) -> Result<()> {
    let link = cache().join("proxmox-host");
    nix_build("proxmox-host", &link)?;
    let mut pack = Command::new("tar")
        .args(["-chf", "-", "--mode=u+w", "-C"])
        .arg(&link)
        .arg(".")
        .arg("-C")
        .arg(proxmox_dir().join("host"))
        .arg("install-packages.sh")
        .arg("-C")
        .arg(std::env::current_exe()?.parent().context("program folder")?)
        .arg("infra")
        .stdout(Stdio::piped())
        .spawn()
        .context("start tar")?;
    let sent = ssh
        .arg(format!("rm -rf {REMOTE} && mkdir -p {REMOTE} && tar -xf - -C {REMOTE} --no-same-owner"))
        .stdin(Stdio::from(pack.stdout.take().context("no tar output")?))
        .status()?;
    if !pack.wait()?.success() || !sent.success() {
        bail!("copying the files to the host failed");
    }
    Ok(())
}

/// The disks of the VM pool, from `proxmox/host/disks`.
fn pool_disks() -> Result<String> {
    let file = fs::read_to_string(proxmox_dir().join("host/disks"))?;
    let ids = file.lines().find_map(|line| line.strip_prefix("pool=")).context("no pool= in proxmox/host/disks")?;
    Ok(ids
        .trim_matches('"')
        .split_whitespace()
        .map(|id| format!("/dev/disk/by-id/{id}"))
        .collect::<Vec<_>>()
        .join(" "))
}

/// The first connection, before any alias works: root on the public address.
fn first_ssh(address: &str, port: u16, key: Option<&Path>) -> Command {
    let mut command = Command::new("ssh");
    command
        .args(["-F", "/dev/null", "-l", "root", "-p", &port.to_string(), "-o", "ConnectTimeout=15", "-o", "StrictHostKeyChecking=accept-new"])
        .args(["-o", &format!("UserKnownHostsFile={}", cache().join("known_hosts").display())])
        // One login (and one touch of a security key) for all the steps.
        .args(["-o", "ControlMaster=auto", "-o", "ControlPersist=15m", "-o", "ControlPath=~/.ssh/cm-%C"]);
    if let Some(key) = key {
        command.arg("-i").arg(key).args(["-o", "IdentitiesOnly=yes"]);
    }
    command.arg(address);
    command
}

/// Packages, storage, network, administrator keys, SSH port and the WireGuard tunnel.
pub fn setup(address: Option<String>, port: u16, key: Option<&Path>) -> Result<()> {
    fs::create_dir_all(cache())?;
    let config = site().configuration()?;
    let host = &config["host"];
    let public = text(&host["public_address"], "host.public_address")?.split('/').next().unwrap_or_default();
    let address = address.unwrap_or_else(|| public.to_string());
    let node = text(&config["proxmox"]["node_name"], "proxmox.node_name")?;
    let proxmox = crate::config::evaluate(&site().tfvars, "jsonencode(var.proxmox)", &[])?;
    let storage = text(&proxmox["disk_datastore_id"], "proxmox.disk_datastore_id")?;
    let endpoint = text(&proxmox["endpoint"], "proxmox.endpoint")?;
    let name = endpoint.trim_start_matches("https://").split([':', '/']).next().unwrap_or_default();
    let nic = text(&host["public_nic"], "host.public_nic")?;
    let dns: Vec<&str> = host["dns_resolvers"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let ssh = || first_ssh(&address, port, key);
    let disks = pool_disks()?;

    println!("host: checking the installation");
    // Everything that would otherwise fail halfway, or cut the network.
    on(ssh(), &format!(
        "set -e; fail() {{ echo \"$1\" >&2; exit 1; }}; \
         command -v pveversion >/dev/null || fail 'this is not a Proxmox VE host'; \
         [ \"$(hostname -s)\" = {node} ] || fail \"the node is called $(hostname -s), the configuration says {node}: reinstall with the host name {name}\"; \
         for i in $(seq 60); do pvesh get /version >/dev/null 2>&1 && break; sleep 2; done; \
         openssl x509 -in /etc/pve/local/pve-ssl.pem -noout -checkhost {name} | grep -q 'does match' || fail 'the certificate does not name {name}: reinstall with that host name'; \
         ip link show {nic} >/dev/null 2>&1 || fail \"there is no network card {nic}. Cards here: $(ls /sys/class/net | grep -vE '^(lo|vmbr|tap|bonding)' | tr '\\n' ' '). Set host.public_nic in the variables file\"; \
         ip route get 1.1.1.1 | grep -q 'src {public} ' || fail 'the host does not use the address {public}'; \
         zpool list {storage} >/dev/null 2>&1 || for d in {disks}; do \
           [ -b $d ] || fail \"disk $d was not found\"; \
           [ -z \"$(lsblk -nro FSTYPE,MOUNTPOINT $d | tr -d ' \\n')\" ] || fail \"disk $d is not empty\"; done"
    ))?;
    println!("host: copying the files");
    send_bundle(ssh())?;

    println!("host: package sources, packages and storage");
    on(ssh(), &format!(
        "set -e; export DEBIAN_FRONTEND=noninteractive; \
         for source in pve-enterprise.sources ceph.sources; do f=/etc/apt/sources.list.d/$source; if [ -f $f ]; then mv $f $f.disabled; fi; done; \
         printf '%s\\n' 'Types: deb' 'URIs: http://download.proxmox.com/debian/pve' 'Suites: trixie' 'Components: pve-no-subscription' \
           'Signed-By: /usr/share/keyrings/proxmox-archive-keyring.gpg' > /etc/apt/sources.list.d/proxmox.sources; \
         bash {REMOTE}/install-packages.sh > /root/install-packages.log 2>&1 || {{ tail -n 15 /root/install-packages.log >&2; exit 1; }}; \
         pvesm set local --content iso,vztmpl,backup,import; \
         arc=$(awk '/^MemTotal/ {{m=$2*1024/10; if (m > 8*2^30) m=8*2^30; printf \"%.0f\", m}}' /proc/meminfo); \
         echo \"options zfs zfs_arc_max=$arc\" > /etc/modprobe.d/zfs.conf; modprobe zfs; echo $arc > /sys/module/zfs/parameters/zfs_arc_max; update-initramfs -u >/dev/null 2>&1; \
         zpool list {storage} >/dev/null 2>&1 || zpool create -o ashift=12 -O compression=on -O atime=off {storage} {disks}; \
         pvesm status --storage {storage} >/dev/null 2>&1 || pvesm add zfspool {storage} --pool {storage} --content images,rootdir --sparse 1; \
         zpool list {storage}; \
         pvesm status --storage {storage}"
    ))?;

    println!("host: network, keys, SSH and WireGuard");
    let (dns1, dns2) = (dns.first().context("host.dns_resolvers is empty")?, dns.get(1).map(|d| format!("--dns2 {d}")).unwrap_or_default());
    let interface = text(&host["recovery_wireguard"]["interface"], "host.recovery_wireguard.interface")?;
    let private_key = text(&host["recovery_wireguard"]["private_key_file"], "host.recovery_wireguard.private_key_file")?;
    let server_key = on(ssh(), &format!(
        "set -e; cd {REMOTE}; [ -e /root/interfaces.installed ] || cp -a /etc/network/interfaces /root/interfaces.installed; \
         install -m 0644 etc/network/interfaces /etc/network/interfaces; ifreload -a >&2; \
         pvesh set /nodes/{node}/dns --dns1 {dns1} {dns2} --search {search} >&2; \
         install -D -m 0644 etc/sysctl.d/90-infrastructure.conf /etc/sysctl.d/90-infrastructure.conf; sysctl --system >/dev/null; \
         bash install-admin-ssh-keys.sh admin-authorized-keys >&2; \
         umask 077; install -d -m 0700 /etc/wireguard; [ -s {private_key} ] || wg genkey > {private_key}; \
         install -m 0600 etc/wireguard/{interface}.conf /etc/wireguard/{interface}.conf; \
         systemctl enable wg-quick@{interface} >/dev/null 2>&1; systemctl restart wg-quick@{interface}; \
         install -D -m 0644 etc/ssh/sshd_config.d/10-infrastructure.conf /etc/ssh/sshd_config.d/10-infrastructure.conf; \
         sshd -t; systemctl reload ssh; wg pubkey < {private_key}",
        search = name.split_once('.').map(|(_, d)| d).unwrap_or("localdomain"),
    ))?;
    fs::write(authority(), on(ssh(), "cat /etc/pve/pve-root-ca.pem")? + "\n")?;

    let wireguard = &host["recovery_wireguard"];
    let server = text(&wireguard["address"], "host.recovery_wireguard.address")?.split('/').next().unwrap_or_default();
    let client = text(&wireguard["peers"][0]["address"], "host.recovery_wireguard.peers")?;
    println!(
        "\nWireGuard on this PC: keep your PrivateKey, and use\n\
         \n[Interface]\nAddress = {client}/32\n\n[Peer]\nPublicKey = {server_key}\nEndpoint = {public}:{port}\nAllowedIPs = {server}/32\nPersistentKeepalive = 25\n\n\
         Start it, then send this PC's requests for {name} through it:\n  echo '{server} {name}' | sudo tee -a /etc/hosts\n\
         Then run: infra prod access, and infra prod host-firewall",
        port = wireguard["port"],
    );
    Ok(())
}

/// Close the public address and install the account that OpenTofu's access goes through.
pub fn firewall() -> Result<()> {
    let ssh = || site().ssh("pve-recovery", 600);
    on(ssh(), "true").context("no answer through the tunnel: is WireGuard up?")?;
    send_bundle(ssh())?;
    on(ssh(), &format!(
        "set -e; cd {REMOTE}; pvesh set /cluster/firewall/options --enable 0; \
         install -D -m 0644 etc/nftables.conf /etc/nftables.conf; \
         install -D -m 0644 etc/nftables.d/50-infrastructure.nft /etc/nftables.d/50-infrastructure.nft; \
         cp -r etc/systemd/system/. /etc/systemd/system/; \
         install -m 0644 etc/systemd/journal-upload.conf /etc/systemd/journal-upload.conf; \
         nft -c -f /etc/nftables.conf; systemctl daemon-reload; systemctl enable nftables 2>/dev/null; systemctl reload-or-restart nftables; \
         bash install-tofu-access.sh"
    ))?;
    // Metrics must not hold up the deployment: the log upload fails until the cluster runs.
    on(ssh(), "systemctl enable --now prometheus-node-exporter prometheus-node-exporter-nvme.timer prometheus-node-exporter-smartmon.timer; \
               systemctl enable --now --no-block systemd-journal-upload")?;
    on(site().ssh("pve-access", 60), "infra broker info").context("the access account does not answer")?;
    println!("host: firewall on; the access account answers through the tunnel");
    Ok(())
}

/// The host's side of the Authentik login on the Proxmox page: administrators manage everything,
/// tech can look. Root's own login stays. Safe to rerun.
pub fn login() -> Result<()> {
    let config = site().configuration()?;
    let hint = if site().admin { "no answer from the host: is NetBird connected?" } else { "no answer through the tunnel: is WireGuard up?" };
    on(site().ssh("pve-recovery", 60), "true").context(hint)?;
    println!("{}", on(site().ssh("pve-recovery", 300), &login_script(&config)?)?);
    Ok(())
}

fn login_script(config: &Value) -> Result<String> {
    let authentik = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let identity = &config["identity"];
    let page = text(&config["proxmox"]["gui_url"], "proxmox.gui_url")?.trim_end_matches('/');
    let issuer = format!("https://{authentik}/application/o/{}/", text(&identity["proxmox"]["slug"], "identity.proxmox.slug")?);
    let options = format!(
        "--issuer-url {} --client-id {} --scopes 'email profile groups' --groups-claim groups --groups-overwrite 1 --autocreate 1 --comment Authentik",
        shlex_quote(&issuer), shlex_quote(text(&identity["proxmox"]["client_id"], "identity.proxmox.client_id")?),
    );
    let mut script = format!(
        "set -e; fail() {{ echo \"$1\" >&2; exit 1; }}; \
         curl -fsS -m 15 -o /dev/null {issuer}.well-known/openid-configuration || fail 'the host does not reach Authentik: run host-firewall first'; \
         if pvesh get /access/domains/authentik >/dev/null 2>&1; then pveum realm modify authentik {options}; \
         else pveum realm add authentik --type openid --username-claim username {options}; fi; ",
        issuer = shlex_quote(&issuer),
    );
    // Proxmox adds "-<realm>" to the names it gets from Authentik, and ignores groups it does not have.
    for (key, role) in [("administrators", "Administrator"), ("technical", "PVEAuditor")] {
        let group = shlex_quote(&format!("{}-authentik", text(&identity["groups"][key], "identity.groups")?));
        script += &format!(
            "pvesh get /access/groups/{group} >/dev/null 2>&1 || pveum group add {group}; \
             pveum acl modify / --groups {group} --roles {role}; "
        );
    }
    // Proxmox now asks Authentik itself, as it will for a person.
    script += &format!(
        "pvesh create /access/openid/auth-url --realm authentik --redirect-url {} >/dev/null || fail 'Proxmox cannot use the Authentik login'; \
         echo {}",
        shlex_quote(page), shlex_quote(&format!("proxmox: sign in at {page} with the realm authentik")),
    );
    Ok(script)
}

fn provision() -> Result<Value> {
    let path = proxmox_dir().join(PROVISION);
    if !path.is_file() {
        return Ok(json!({"provision": {"nixos": {}, "talos": []}}));
    }
    Ok(serde_json::from_str(&fs::read_to_string(&path)?)?)
}

fn checksum(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hex::encode(hash.finalize()));
        }
        hash.update(&buffer[..read]);
    }
}

/// Build the images of these VMs and list them for OpenTofu. Talos nodes are listed by name.
/// A VM that is already listed keeps its boot image: changes reach it with `switch` or `update`.
pub fn select(names: &[String]) -> Result<()> {
    let config = site().configuration()?;
    let images = cache().join("images");
    fs::create_dir_all(&images)?;
    let mut selected = provision()?;
    // All at once first: Nix then works on several, and the loop below only picks up the results.
    let snapshot = export(&site().tfvars, false)?;
    let new: Vec<String> = names
        .iter()
        .filter(|name| config["vms"].get(name).is_some() && selected["provision"]["nixos"].get(name).is_none())
        .map(|name| format!("path:{}#{name}-image", snapshot.display()))
        .collect();
    if !new.is_empty() {
        let status = Command::new("nix")
            .args(["--extra-experimental-features", "nix-command flakes", "build", "--no-update-lock-file", "--no-link", "--max-jobs", "3", "--cores", "3"])
            .args(&new)
            .status()
            .context("run nix build")?;
        if !status.success() {
            bail!("building the images failed");
        }
    }
    for name in names {
        if config["talos"]["nodes"].get(name).is_some() {
            let nodes = selected["provision"]["talos"].as_array_mut().context("provision.talos")?;
            if !nodes.iter().any(|n| n == name) {
                nodes.push(json!(name));
            }
        } else if let Some(vm) = config["vms"].get(name) {
            if selected["provision"]["nixos"].get(name).is_some() {
                println!("{name}: already listed");
                continue;
            }
            let link = images.join(name);
            nix_build(&format!("{name}-image"), &link)?;
            let file = format!("nixos-{}.qcow2", text(&vm["name"], "vm name")?);
            selected["provision"]["nixos"][name] = json!({
                "image_path": format!("../.cache/prod/images/{name}/{file}"),
                "image_sha256": checksum(&link.join(&file))?,
                "configuration_path": format!("../.cache/prod/images/{name}/configuration.json"),
                "started": true,
            });
        } else {
            bail!("{name} is neither a VM nor a Talos node of the configuration");
        }
        atomic_json_write(&proxmox_dir().join(PROVISION), &selected, "")?;
        println!("{name}: listed in proxmox/{PROVISION}");
    }
    Ok(())
}

/// Copy the listed images to the host, compressed. OpenTofu then uses those instead of
/// sending each one whole. Each is checked before it gets its final name.
pub fn upload() -> Result<()> {
    let mut selected = provision()?;
    let listed = selected["provision"]["nixos"].as_object().cloned().unwrap_or_default();
    for (role, entry) in &listed {
        // Marked at once, so a later failure keeps what is done. OpenTofu then uses the copy there.
        let mut mark = || {
            selected["provision"]["nixos"][role]["uploaded"] = json!(true);
            atomic_json_write(&proxmox_dir().join(PROVISION), &selected, "")
        };
        let sha = text(&entry["image_sha256"], "image_sha256")?;
        let path = proxmox_dir().join(text(&entry["image_path"], "image_path")?);
        let stem = path.file_stem().context("image name")?.to_string_lossy().into_owned();
        let target = format!("/var/lib/vz/import/{stem}-{sha}.qcow2");
        if on(site().ssh("pve-recovery", 60), &format!("test -s {target} && echo there || true"))? == "there" {
            mark()?;
            println!("{role}: already on the host");
            continue;
        }
        let started = std::time::Instant::now();
        let mut pack = Command::new("zstd").args(["-T0", "-9", "--long=27", "-q", "-c"]).arg(&path).stdout(Stdio::piped()).spawn().context("start zstd")?;
        let sent = site()
            .ssh("pve-recovery", 14400)
            .arg(format!(
                "set -e -o pipefail; mkdir -p /var/lib/vz/import; zstd -d -q --long=27 > {target}.part; echo '{sha}  {target}.part' | sha256sum -c --quiet; mv {target}.part {target}"
            ))
            .stdin(Stdio::from(pack.stdout.take().context("no output")?))
            .status()?;
        if !pack.wait()?.success() || !sent.success() {
            bail!("{role}: sending the image failed; run it again to continue with this one");
        }
        mark()?;
        println!("{role}: on the host ({} s)", started.elapsed().as_secs());
        std::io::stdout().flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_step_uses_the_configuration() {
        let config = json!({
            "authentik": {"public_hostname": "auth.example"},
            "proxmox": {"gui_url": "https://pve.example/"},
            "identity": {"proxmox": {"slug": "proxmox", "client_id": "proxmox"}, "groups": {"administrators": "admins", "technical": "tech"}},
        });
        let script = login_script(&config).unwrap();
        assert!(script.contains("--issuer-url https://auth.example/application/o/proxmox/ "));
        assert!(script.contains("--groups tech-authentik --roles PVEAuditor;"));
        // What the browser sends has no slash at the end.
        assert!(script.contains("--redirect-url https://pve.example >"));
        if let Ok(path) = std::env::var("LOGIN_SCRIPT_OUT") {
            fs::write(path, script).unwrap();
        }
    }
}
