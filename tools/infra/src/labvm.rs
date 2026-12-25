//! Local Proxmox VE lab VM: create it unattended from the PVE ISO, then start,
//! stop, inspect and reset it. Replaces the manual install in proxmox/lab.md
//! section 1. Everything here runs against the lab VM only; it never contacts
//! the production host.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::repo_root;

/// Default host port forwarded to the lab guest SSH (override: PROXMOX_LAB_SSH_PORT).
const DEFAULT_SSH_PORT: u16 = 2222;
/// Default host port forwarded to the lab PVE API (override: PROXMOX_LAB_API_PORT).
const DEFAULT_API_PORT: u16 = 8006;
const WG_PORT: u16 = 51821;
const MAC: &str = "52:54:00:54:00:01";
const FQDN: &str = "pve-lab.lab.test";
const ADDRESS: &str = "10.0.2.15/24";
const GATEWAY: &str = "10.0.2.2";
const DNS: &str = "10.0.2.3";
const ISO_NAME: &str = "proxmox-ve_9.2-1.iso";
/// ISO prepared by `proxmox-auto-install-assistant prepare-iso --fetch-from partition`.
/// The stock ISO has no automated-install entry, so unattended install needs this one.
const PREPARED_ISO_NAME: &str = "proxmox-ve_9.2-1-auto-partition.iso";
const DISK_NAME: &str = "pve-lab.qcow2";
const DISK_GIB: u32 = 256;
const MEMORY: &str = "16G";
const CPUS: &str = "8";
/// Run `program` in its own systemd user scope. A process started from a terminal otherwise
/// shares that tab's cgroup, and an out-of-memory kill of the VM stops the whole tab with it.
fn own_scope(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new("systemd-run");
    command.args(["--user", "--scope", "--quiet", "--collect", "--"]).arg(program);
    command
}
/// Partition label the PVE automated installer searches for.
const ANSWER_LABEL: &[u8; 11] = b"PROXMOX-AIS";
/// Size of the answer partition in 512-byte sectors (64 MiB).
const ANSWER_SECTORS: u64 = 131_072;
/// First sector of the answer partition (1 MiB alignment).
const ANSWER_START: u64 = 2048;
const INSTALL_TIMEOUT: Duration = Duration::from_secs(45 * 60);
const BOOT_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Files and sockets the lab VM uses. Disk and ISO live in the lab directory
/// (default `~/.local/share/proxmox-lab`, override with `PROXMOX_LAB_DIR`);
/// runtime state lives in `.cache/lab`.
pub struct Lab {
    disk: PathBuf,
    iso: PathBuf,
    prepared_iso: PathBuf,
    state: PathBuf,
    pid_file: PathBuf,
    passt_socket: PathBuf,
    qmp: PathBuf,
    serial: PathBuf,
    answer_image: PathBuf,
    known_hosts: PathBuf,
    key: PathBuf,
    password: PathBuf,
    ssh_port: u16,
    api_port: u16,
}

fn port_from_env(name: &str, default: u16) -> Result<u16> {
    match std::env::var(name) {
        Ok(value) => value.parse().with_context(|| format!("{name} must be a port number")),
        Err(_) => Ok(default),
    }
}

/// Lab stand-ins for public addresses. passt can only deliver to one guest address, so each
/// public role gets its own loopback address on the PC and every forwarded port gets an
/// internal port (`LISTEN_OFFSET` + port) that a lab-only Proxmox rule sends on to the router's
/// ingress address. Windows, through mirrored WSL networking, reaches the same loopback addresses.
const LISTEN_OFFSET: u32 = 20000;

#[derive(Debug, PartialEq)]
struct Ingress {
    loopback: &'static str,
    protocol: String,
    port: u16,
    internal_port: u16,
    ingress_ip: String,
}

fn loopback_for(role: &str) -> Result<&'static str> {
    match role {
        "primary" => Ok("127.0.0.2"),
        "caddy" => Ok("127.0.0.3"),
        "kubernetes" => Ok("127.0.0.4"),
        other => bail!("no lab loopback address for the public role {other}; add one in labvm.rs"),
    }
}

fn ingress_plan(rendered: &Value) -> Result<Vec<Ingress>> {
    let router = &rendered["router"];
    let mut plan = Vec::new();
    for forward in router["public_forwards"].as_array().into_iter().flatten() {
        let role = forward["public_ip"].as_str().context("public forward without public_ip")?;
        let port = forward["port"].as_u64().context("public forward without port")? as u32;
        if port + LISTEN_OFFSET > 65535 {
            bail!("public forward port {port} is too high for the lab's internal port range");
        }
        let ingress = router["public_ingress_addresses"][role]
            .as_str()
            .with_context(|| format!("no ingress address for the public role {role}"))?;
        plan.push(Ingress {
            loopback: loopback_for(role)?,
            protocol: forward["protocol"].as_str().context("public forward without protocol")?.to_string(),
            port: port as u16,
            internal_port: (port + LISTEN_OFFSET) as u16,
            ingress_ip: ingress.split('/').next().unwrap_or_default().to_string(),
        });
    }
    Ok(plan)
}

/// passt options for a plan. WSL's mirrored networking only exposes a port to Windows on any
/// 127.x address when the same port is also open on 127.0.0.1, so each port gets that listener too.
fn passt_forward_args(plan: &[Ingress]) -> Vec<String> {
    let mut args = Vec::new();
    let mut anchored = Vec::new();
    for rule in plan {
        let flag = if rule.protocol == "udp" { "-u" } else { "-t" };
        args.push(flag.to_string());
        args.push(format!("{}/{}:{}", rule.loopback, rule.port, rule.internal_port));
        if !anchored.contains(&(flag, rule.port)) {
            anchored.push((flag, rule.port));
            args.push(flag.to_string());
            args.push(format!("127.0.0.1/{}:{}", rule.port, rule.internal_port));
        }
    }
    args
}

/// nftables rules for the Proxmox host: the internal port on its public address goes to the
/// router's ingress address and original port, as the production rule for that role would.
fn ingress_rules(plan: &[Ingress], public_address: &str, bridge: &str) -> String {
    let mut text = String::from("table ip lab_ingress {\n  chain prerouting {\n    type nat hook prerouting priority dstnat - 10; policy accept;\n");
    for rule in plan {
        text.push_str(&format!(
            "    iifname \"{bridge}\" ip daddr {public_address} {} dport {} dnat to {}:{}\n",
            rule.protocol, rule.internal_port, rule.ingress_ip, rule.port
        ));
    }
    text.push_str("  }\n}\n");
    text
}

impl Lab {
    pub fn new() -> Result<Self> {
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
        let lab_dir = std::env::var_os("PROXMOX_LAB_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share/proxmox-lab"));
        let state = repo_root().join(".cache/lab");
        fs::create_dir_all(&state)?;
        // Askpass helper for ssh password login: prints the root password from its file.
        let password = home.join(".config/proxmox-lab/root-password");
        let askpass = state.join("askpass");
        fs::write(
            &askpass,
            format!("#!/bin/sh\ntr -d '\\n' < '{}'\n", password.display()),
        )?;
        fs::set_permissions(&askpass, fs::Permissions::from_mode(0o700))?;
        Ok(Self {
            ssh_port: port_from_env("PROXMOX_LAB_SSH_PORT", DEFAULT_SSH_PORT)?,
            api_port: port_from_env("PROXMOX_LAB_API_PORT", DEFAULT_API_PORT)?,
            disk: lab_dir.join(DISK_NAME),
            iso: lab_dir.join(ISO_NAME),
            prepared_iso: lab_dir.join(PREPARED_ISO_NAME),
            pid_file: state.join("qemu.pid"),
            passt_socket: state.join("passt.sock"),
            qmp: state.join("qmp.sock"),
            serial: state.join("pve-serial.log"),
            answer_image: state.join("answer.img"),
            known_hosts: state.join("known_hosts"),
            key: home.join(".ssh/proxmox-lab-workstation"),
            password: home.join(".config/proxmox-lab/root-password"),
            state,
        })
    }

    /// PID of the lab QEMU process recorded by a daemonized start, if still alive.
    fn running_pid(&self) -> Option<u32> {
        let pid: u32 = fs::read_to_string(&self.pid_file).ok()?.trim().parse().ok()?;
        Path::new(&format!("/proc/{pid}")).exists().then_some(pid)
    }

    fn ssh_command(&self) -> Command {
        // Key login only. The root password is used once, by `authorize_key`, to install
        // the key on a fresh guest.
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-i",
            &self.key.display().to_string(),
            // Command-line options override ~/.ssh/config. Some workstation configs set
            // `PubkeyAuthentication no` globally, which silently stops the key from being
            // offered, so the lab's connections always enable it explicitly.
            "-o",
            "PubkeyAuthentication=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "NumberOfPasswordPrompts=1",
            "-o",
            "ConnectTimeout=10",
            "-o",
            &format!("UserKnownHostsFile={}", self.known_hosts.display()),
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-p",
            &self.ssh_port.to_string(),
            "root@127.0.0.1",
        ]);
        cmd.env("SSH_ASKPASS", self.askpass())
            .env("SSH_ASKPASS_REQUIRE", "force");
        cmd
    }

    /// Helper that prints the root password for ssh's askpass prompt.
    fn askpass(&self) -> PathBuf {
        self.state.join("askpass")
    }

    /// Run `script` on the lab VM over SSH and return its stdout.
    fn ssh(&self, script: &str) -> Result<String> {
        let output = self
            .ssh_command()
            .arg(script)
            .stdin(Stdio::null())
            .output()
            .context("failed to run ssh")?;
        if !output.status.success() {
            bail!(
                "ssh command failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn ssh_reachable(&self) -> bool {
        if self.ssh("true").is_ok() {
            return true;
        }
        // Once the host firewall is on, only the WireGuard recovery route answers.
        let config = repo_root().join(".cache/lab/ssh_config");
        config.is_file()
            && Command::new("ssh")
                .args(["-F", &config.display().to_string(), "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "lab-pve-recovery", "true"])
                .stdin(Stdio::null())
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false)
    }

    /// Wait until key-based SSH works. The installer's `root-ssh-keys` is not always
    /// applied, so each pass also tries to install the key using the root password.
    fn wait_for_ssh(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.ssh_reachable() {
                return Ok(());
            }
            let _ = self.authorize_key();
            sleep(Duration::from_secs(5));
        }
        bail!("SSH to the lab VM on 127.0.0.1:{} did not come up within {} s", self.ssh_port, timeout.as_secs())
    }

    /// Append the lab public key to root's authorized_keys, logging in with the root
    /// password. The password reaches ssh only through SSH_ASKPASS, which runs `cat`
    /// on the password file; it is never placed on a command line.
    fn authorize_key(&self) -> Result<()> {
        let pubkey = self.pubkey()?;
        let askpass = self.state.join("askpass");
        fs::write(
            &askpass,
            format!("#!/bin/sh\ntr -d '\\n' < '{}'\n", self.password.display()),
        )?;
        fs::set_permissions(&askpass, fs::Permissions::from_mode(0o700))?;
        let script = format!(
            "umask 077; mkdir -p /root/.ssh; touch /root/.ssh/authorized_keys; \
             grep -qxF '{pubkey}' /root/.ssh/authorized_keys || echo '{pubkey}' >> /root/.ssh/authorized_keys"
        );
        let status = Command::new("ssh")
            .args([
                "-o", "PreferredAuthentications=password",
                "-o", "PubkeyAuthentication=no",
                "-o", "NumberOfPasswordPrompts=1",
                "-o", "ConnectTimeout=8",
                "-o", "BatchMode=no",
                "-o", &format!("UserKnownHostsFile={}", self.known_hosts.display()),
                "-o", "StrictHostKeyChecking=accept-new",
                "-p", &self.ssh_port.to_string(),
                "root@127.0.0.1",
            ])
            .arg(&script)
            .env("SSH_ASKPASS", &askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("running ssh for password login")?;
        if !status.success() {
            bail!("password login to the lab VM failed (sshd may not be up yet)");
        }
        Ok(())
    }

    /// Re-run the post-install setup on an installed lab VM.
    pub fn bootstrap_existing(&self) -> Result<()> {
        self.wait_for_ssh(BOOT_TIMEOUT)?;
        self.bootstrap()
    }

    fn pubkey(&self) -> Result<String> {
        let path = PathBuf::from(format!("{}.pub", self.key.display()));
        let key = fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        Ok(key.trim().to_string())
    }

    /// Generate the root password once and keep it in a 0600 file.
    fn root_password(&self) -> Result<String> {
        if let Ok(existing) = fs::read_to_string(&self.password) {
            return Ok(existing.trim().to_string());
        }
        let mut bytes = [0u8; 48];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789";
        let password: String = bytes
            .iter()
            .take(24)
            .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
            .collect();
        fs::create_dir_all(self.password.parent().context("password path has no parent")?)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&self.password)?;
        writeln!(file, "{password}")?;
        Ok(password)
    }

    fn answer_toml(&self) -> Result<String> {
        let pubkey = self.pubkey()?;
        let password = self.root_password()?;
        let mac_name = MAC.replace(':', "");
        Ok(format!(
            "[global]\n\
             keyboard = \"en-us\"\n\
             country = \"fr\"\n\
             fqdn = \"{FQDN}\"\n\
             mailto = \"root@lab.test\"\n\
             timezone = \"Europe/Paris\"\n\
             root-password = \"{password}\"\n\
             root-ssh-keys = [\"{pubkey}\"]\n\
             reboot-mode = \"power-off\"\n\
             \n\
             [network]\n\
             source = \"from-answer\"\n\
             cidr = \"{ADDRESS}\"\n\
             dns = \"{DNS}\"\n\
             gateway = \"{GATEWAY}\"\n\
             filter.ID_NET_NAME_MAC = \"*{mac_name}\"\n\
             \n\
             [network.interface-name-pinning]\n\
             enabled = true\n\
             \n\
             [network.interface-name-pinning.mapping]\n\
             \"{MAC}\" = \"nic0\"\n\
             \n\
             [disk-setup]\n\
             filesystem = \"ext4\"\n\
             disk-list = [\"vda\"]\n\
             lvm.hdsize = {DISK_GIB}\n\
             lvm.swapsize = 4\n\
             lvm.maxroot = 64\n\
             lvm.minfree = 8\n"
        ))
    }

    /// Write `answer.toml` onto a small FAT partition labelled PROXMOX-AIS, wrapped
    /// in an MBR disk image that can be attached as a USB stick.
    fn build_answer_image(&self) -> Result<()> {
        let toml = self.answer_toml()?;
        let part_path = self.state.join("answer.part");
        {
            let mut part = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&part_path)?;
            part.set_len(ANSWER_SECTORS * 512)?;
            fatfs::format_volume(
                &mut part,
                fatfs::FormatVolumeOptions::new().volume_label(*ANSWER_LABEL),
            )
            .context("formatting answer partition")?;
            part.seek(SeekFrom::Start(0))?;
            let fs = fatfs::FileSystem::new(&mut part, fatfs::FsOptions::new())
                .context("opening answer partition")?;
            {
                let root = fs.root_dir();
                let mut file = root.create_file("answer.toml")?;
                file.truncate()?;
                file.write_all(toml.as_bytes())?;
            }
            fs.unmount()?;
        }

        // Protective MBR: one partition of type 0x0c starting at ANSWER_START.
        let mut mbr = [0u8; 512];
        let entry = &mut mbr[446..462];
        entry[4] = 0x0c;
        entry[8..12].copy_from_slice(&(ANSWER_START as u32).to_le_bytes());
        entry[12..16].copy_from_slice(&(ANSWER_SECTORS as u32).to_le_bytes());
        mbr[510] = 0x55;
        mbr[511] = 0xaa;

        let mut image = File::create(&self.answer_image)?;
        image.write_all(&mbr)?;
        image.set_len((ANSWER_START + ANSWER_SECTORS) * 512)?;
        image.seek(SeekFrom::Start(ANSWER_START * 512))?;
        std::io::copy(&mut File::open(&part_path)?, &mut image)?;
        fs::remove_file(part_path)?;
        Ok(())
    }

    /// passt drops its privileges before it opens listeners, so a file capability does not help.
    /// Ports below the system's unprivileged limit need that limit lowered instead.
    fn require_low_port_capability(&self, _bin: &Path) -> Result<()> {
        let lowest = self
            .ingress_forwards()?
            .iter()
            .filter_map(|arg| arg.split_once('/').and_then(|(_, rest)| rest.split(':').next()).and_then(|p| p.parse::<u16>().ok()))
            .min();
        let limit = fs::read_to_string("/proc/sys/net/ipv4/ip_unprivileged_port_start")
            .ok()
            .and_then(|text| text.trim().parse::<u16>().ok());
        match (lowest, limit) {
            (Some(port), Some(limit)) if port < limit => bail!(
                "the lab's stand-in public addresses listen on port {port}, but this system only lets normal programs use ports from {limit}. Run once, in your own terminal (it resets when WSL restarts):\n  sudo sysctl -w net.ipv4.ip_unprivileged_port_start={port}"
            ),
            _ => Ok(()),
        }
    }

    /// passt `-t`/`-u` options for the lab's stand-in public addresses.
    fn ingress_forwards(&self) -> Result<Vec<String>> {
        let Ok(text) = fs::read_to_string(crate::labconfig::rendered_path()) else {
            return Ok(Vec::new());
        };
        let rendered: Value = serde_json::from_str(&text)?;
        Ok(passt_forward_args(&ingress_plan(&rendered)?))
    }

    /// Start passt, the user-mode network stack QEMU connects to over a unix socket. It
    /// replaces QEMU's built-in slirp stack, which is single-threaded and capped throughput.
    /// The guest keeps the same addresses and forwards; passt daemonizes after creating the socket.
    fn start_passt(&self) -> Result<()> {
        let bin = std::env::var_os("PASST_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root().join(".cache/lab/bin/usr/bin/passt"));
        if !bin.is_file() {
            bail!("passt not found at {}; set PASST_BIN", bin.display());
        }
        self.require_low_port_capability(&bin)?;
        self.stop_passt_process();
        run(own_scope(&bin).args([
            "-s", &self.passt_socket.display().to_string(),
            "-a", "10.0.2.15", "-n", "24", "-g", GATEWAY, "--dns-forward", DNS,
            "-t", &format!("127.0.0.1/{}:22", self.ssh_port),
            "-t", &format!("127.0.0.1/{}:8006", self.api_port),
            "-u", &format!("127.0.0.1/{WG_PORT}:{WG_PORT}"),
        ]).args(self.ingress_forwards()?))?;
        for _ in 0..50 {
            if self.passt_socket.exists() {
                return Ok(());
            }
            sleep(Duration::from_millis(100));
        }
        bail!("passt did not create {}", self.passt_socket.display());
    }

    /// Stop a passt started for this VM. It holds the forwarded ports, so it must be gone
    /// before QEMU or the port check can use them.
    fn stop_passt_process(&self) {
        let _ = Command::new("pkill")
            .args(["-f", &format!("passt -s {}", self.passt_socket.display())])
            .status();
        let _ = fs::remove_file(&self.passt_socket);
        sleep(Duration::from_millis(500));
    }

    fn qemu_base_args(&self) -> Vec<String> {
        let netdev = format!(
            "stream,id=net0,server=off,addr.type=unix,addr.path={}",
            self.passt_socket.display()
        );
        [
            "-machine", "q35,accel=kvm",
            "-cpu", "host",
            "-smp", CPUS,
            "-m", MEMORY,
            // Lab only, the disk is disposable: cache=unsafe ignores the guests' flushes (nix builds, database
            // migrations and package installs sync a lot), a dedicated I/O thread and a bigger qcow2
            // L2 cache keep the 200 GB image from stalling the CPU threads.
            // discard=unmap lets the guest hand deleted blocks back, so the file shrinks with fstrim.
            "-object", "iothread,id=io0",
            "-drive", &format!("file={},if=none,id=d0,format=qcow2,cache=unsafe,aio=threads,l2-cache-size=33554432,discard=unmap,detect-zeroes=unmap", self.disk.display()),
            "-device", "virtio-blk-pci,drive=d0,iothread=io0,num-queues=4",
            "-device", &format!("virtio-net-pci,netdev=net0,mac={MAC}"),
            "-netdev", &netdev,
            "-display", "none",
            "-serial", &format!("file:{}", self.serial.display()),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    fn check_prerequisites(&self) -> Result<()> {
        if !Path::new("/dev/kvm").exists() {
            bail!("/dev/kvm is missing; enable virtualization for WSL2");
        }
        for tool in ["qemu-system-x86_64", "qemu-img", "ssh"] {
            which(tool)?;
        }
        if !self.key.exists() {
            bail!("lab SSH key {} is missing", self.key.display());
        }
        Ok(())
    }

    fn check_port_free(port: u16) -> Result<()> {
        // A bounded connect: a filtered loopback port must not hang the check.
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok() {
            bail!("port {port} is already in use; refusing to start the lab VM");
        }
        Ok(())
    }

    /// Create the lab VM from the PVE ISO with an answer file, install it, then boot
    /// the installed disk and apply the guide's first-boot repository and storage setup.
    pub fn create(&self) -> Result<()> {
        self.check_prerequisites()?;
        if self.disk.exists() {
            bail!(
                "{} already exists; run `infra lab-vm reset --yes` first",
                self.disk.display()
            );
        }
        if !self.prepared_iso.exists() {
            bail!(
                "prepared installer ISO {} is missing. Build it from the PVE ISO {} with \
                 `proxmox-auto-install-assistant prepare-iso <iso> --fetch-from partition` \
                 (see `proxmox-auto-install-assistant prepare-iso --help`), then place it there.",
                self.prepared_iso.display(),
                self.iso.display()
            );
        }
        if self.running_pid().is_some() {
            bail!("the lab VM is already running; stop it first");
        }
        // A passt left by an earlier run would hold the forwarded ports and fail the check.
        self.stop_passt_process();
        Self::check_port_free(self.ssh_port)?;
        Self::check_port_free(self.api_port)?;

        // A new disk means a new host key; an entry from an earlier install would reject it.
        let _ = fs::remove_file(&self.known_hosts);
        println!("creating disk {}", self.disk.display());
        run(Command::new("qemu-img").args(["create", "-f", "qcow2", "-o", "preallocation=metadata,lazy_refcounts=on"]).arg(&self.disk).arg(format!("{DISK_GIB}G")))?;

        println!("writing answer file to {}", self.answer_image.display());
        self.build_answer_image()?;

        println!("installing Proxmox VE unattended (serial log: {})", self.serial.display());
        self.start_passt()?;
        let mut installer = own_scope("qemu-system-x86_64")
            .args(self.qemu_base_args())
            .arg("-cdrom")
            .arg(&self.prepared_iso)
            .args(["-boot", "order=c,once=d"])
            .args(["-drive", &format!("file={},format=raw,if=none,id=answer,readonly=on", self.answer_image.display())])
            .args(["-device", "qemu-xhci", "-device", "usb-storage,drive=answer"])
            .args(["-qmp", &format!("unix:{},server,nowait", self.qmp.display())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .context("starting the installer VM")?;
        let started = Instant::now();
        let mut shots = 0;
        loop {
            if let Some(status) = installer.try_wait()? {
                // The installer powers the guest off when it finishes (reboot-mode =
                // power-off). Any other exit means QEMU failed or the install did not complete.
                if !status.success() {
                    bail!("installer VM failed with {status}; see {}", self.serial.display());
                }
                println!("installer finished after {:?}", started.elapsed());
                break;
            }
            if started.elapsed() > INSTALL_TIMEOUT {
                let _ = installer.kill();
                bail!("installation did not finish within {INSTALL_TIMEOUT:?}");
            }
            // Keep a screenshot every few minutes so a stuck installer can be inspected.
            if started.elapsed() > Duration::from_secs(60 * (shots + 1)) {
                shots += 1;
                let shot = self.state.join(format!("installer-{shots}.png"));
                let _ = self.screendump(&shot);
                println!("screenshot: {}", shot.display());
            }
            sleep(Duration::from_secs(10));
        }
        let _ = fs::remove_file(&self.qmp);
        self.stop_passt_process();

        println!("starting the installed system");
        self.start_daemon()?;
        self.wait_for_ssh(BOOT_TIMEOUT)?;
        self.bootstrap()?;
        println!("lab VM is up; see `infra lab-vm status`");
        Ok(())
    }

    /// Guide section 1 first-boot setup: no-subscription repository, image uploads.
    fn bootstrap(&self) -> Result<()> {
        println!("configuring the lab repositories and storage");
        self.ssh(concat!(
            "for i in $(seq 1 60); do pvesh get /version >/dev/null 2>&1 && break; sleep 5; done; ",
            "for source in pve-enterprise.sources ceph.sources; do ",
            "if [ -f /etc/apt/sources.list.d/$source ]; then ",
            "mv /etc/apt/sources.list.d/$source /etc/apt/sources.list.d/$source.disabled; fi; done; ",
            "cat > /etc/apt/sources.list.d/proxmox.sources <<'REPO'\n",
            "Types: deb\n",
            "URIs: http://download.proxmox.com/debian/pve\n",
            "Suites: trixie\n",
            "Components: pve-no-subscription\n",
            "Signed-By: /usr/share/keyrings/proxmox-archive-keyring.gpg\n",
            "REPO\n",
            "pvesm set local --content iso,vztmpl,backup,import"
        ))?;
        // Lab only (nested under WSL): when the outer host swaps a guest page, KVM injects an
        // "async page fault" that panics this kernel. Takes effect at the next boot.
        self.ssh(concat!(
            "printf '%s\\n' 'GRUB_CMDLINE_LINUX_DEFAULT=\"$GRUB_CMDLINE_LINUX_DEFAULT no-kvmapf\"' ",
            "> /etc/default/grub.d/lab-no-kvmapf.cfg && update-grub"
        ))?;
        // The kernel line is only read at boot, so restart once if it is not active yet.
        if self.ssh("grep -qw no-kvmapf /proc/cmdline && echo active").map(|out| !out.contains("active")).unwrap_or(true) {
            println!("restarting the lab VM so that the kernel option takes effect");
            self.stop()?;
            self.start()?;
        }
        Ok(())
    }

    /// Start the installed disk in the background and record its PID.
    pub fn start_daemon(&self) -> Result<()> {
        self.check_prerequisites()?;
        if !self.disk.exists() {
            bail!("no lab disk at {}; run `infra lab-vm create`", self.disk.display());
        }
        if let Some(pid) = self.running_pid() {
            println!("lab VM already running (pid {pid})");
            return Ok(());
        }
        self.stop_passt_process();
        Self::check_port_free(self.ssh_port)?;
        self.start_passt()?;
        run(own_scope("qemu-system-x86_64")
            .args(self.qemu_base_args())
            .args(["-daemonize", "-pidfile"])
            .arg(&self.pid_file)
            .args(["-qmp", &format!("unix:{},server,nowait", self.qmp.display())]))?;
        println!("lab VM started");
        Ok(())
    }

    pub fn start(&self) -> Result<()> {
        self.start_daemon()?;
        self.wait_for_ssh(BOOT_TIMEOUT)?;
        println!("SSH reachable on 127.0.0.1:{}", self.ssh_port);
        Ok(())
    }

    /// Ask PVE to power off through QMP, then kill the process if it hangs.
    pub fn stop(&self) -> Result<()> {
        let Some(pid) = self.running_pid() else {
            println!("lab VM is not running");
            return Ok(());
        };
        let _ = qmp(&self.qmp, "system_powerdown", json!({}));
        let deadline = Instant::now() + Duration::from_secs(120);
        while self.running_pid().is_some() && Instant::now() < deadline {
            sleep(Duration::from_secs(2));
        }
        if self.running_pid().is_some() {
            println!("power-off timed out; killing pid {pid}");
            run(Command::new("kill").arg(pid.to_string()))?;
        }
        let _ = fs::remove_file(&self.pid_file);
        let _ = fs::remove_file(&self.qmp);
        self.stop_passt_process();
        println!("lab VM stopped");
        Ok(())
    }

    pub fn status(&self) -> Result<()> {
        match self.running_pid() {
            Some(pid) => println!("qemu: running (pid {pid})"),
            None => println!("qemu: not running"),
        }
        println!("disk: {}", if self.disk.exists() { "present" } else { "absent" });
        if self.ssh_reachable() {
            let version = self.ssh("pveversion")?;
            let storage = self.ssh("pvesm status")?;
            println!("ssh: reachable\n{version}\n{storage}");
        } else {
            println!("ssh: not reachable");
        }
        Ok(())
    }

    /// Stop the VM and delete its disk. Refuses unless `yes` is set.
    pub fn reset(&self, yes: bool) -> Result<()> {
        if !yes {
            bail!("reset deletes {}; pass --yes to confirm", self.disk.display());
        }
        self.stop()?;
        if self.disk.exists() {
            fs::remove_file(&self.disk)
                .with_context(|| format!("deleting {}", self.disk.display()))?;
            println!("deleted {}", self.disk.display());
        }
        let _ = fs::remove_file(&self.answer_image);
        let _ = fs::remove_file(&self.known_hosts);
        Ok(())
    }

    /// Send key presses to the running VM through QMP. Each entry is a QEMU qcode
    /// (`down`, `ret`, `ctrl-x`, `spc`, `minus`, `a`, ...).
    pub fn send_keys(&self, keys: &[String]) -> Result<()> {
        for key in keys {
            // `ctrl-x` is a chord: QMP takes one key entry per key, pressed together.
            let entries: Vec<Value> = key
                .split('-')
                .map(|part| json!({"type": "qcode", "data": part}))
                .collect();
            qmp(&self.qmp, "send-key", json!({"keys": entries}))?;
            sleep(Duration::from_millis(150));
        }
        Ok(())
    }

    /// Save the current screen as PNG.
    pub fn screenshot(&self, file: &Path) -> Result<()> {
        self.screendump(file)
    }

    /// Save the installer screen through QMP, as PNG.
    fn screendump(&self, file: &Path) -> Result<()> {
        qmp(
            &self.qmp,
            "screendump",
            json!({"filename": file.display().to_string(), "format": "png"}),
        )?;
        Ok(())
    }
}

fn which(tool: &str) -> Result<()> {
    let found = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
        .unwrap_or(false);
    if !found {
        bail!("required tool `{tool}` is not on PATH");
    }
    Ok(())
}

fn run(command: &mut Command) -> Result<()> {
    let status = command.status().with_context(|| format!("running {command:?}"))?;
    if !status.success() {
        bail!("{command:?} failed with {status}");
    }
    Ok(())
}

/// Send one QMP command over a unix socket and return its `return` value.
fn qmp(socket: &Path, command: &str, arguments: Value) -> Result<Value> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("connecting to QMP socket {}", socket.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?; // greeting
    writeln!(stream, "{}", json!({"execute": "qmp_capabilities"}))?;
    read_reply(&mut reader)?;
    writeln!(stream, "{}", json!({"execute": command, "arguments": arguments}))?;
    read_reply(&mut reader)
}

/// Read QMP lines until a reply (`return` or `error`), skipping asynchronous events.
fn read_reply(reader: &mut BufReader<UnixStream>) -> Result<Value> {
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            bail!("QMP connection closed");
        }
        let value: Value = serde_json::from_str(&line).context("parsing QMP reply")?;
        if let Some(result) = value.get("return") {
            return Ok(result.clone());
        }
        if let Some(error) = value.get("error") {
            bail!("QMP error: {error}");
        }
    }
}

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

    fn wireguard_port(&self) -> u16 {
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
    fn install_ingress(&self, over_tunnel: &dyn Fn(&str) -> Result<String>) -> Result<()> {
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

#[cfg(test)]
mod ingress_tests {
    use super::*;

    fn rendered() -> Value {
        json!({"router": {
            "public_ingress_addresses": {"primary": "10.54.254.3/29", "caddy": "10.54.254.4/29"},
            "public_forwards": [
                {"public_ip": "caddy", "protocol": "tcp", "port": 443},
                {"public_ip": "caddy", "protocol": "udp", "port": 3478}
            ]}})
    }

    #[test]
    fn every_forward_gets_its_own_loopback_and_internal_port() {
        let plan = ingress_plan(&rendered()).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!((plan[0].loopback, plan[0].internal_port, plan[0].ingress_ip.as_str()), ("127.0.0.3", 20443, "10.54.254.4"));
        assert_eq!((plan[1].protocol.as_str(), plan[1].internal_port), ("udp", 23478));
    }

    #[test]
    fn every_port_is_also_opened_on_127_0_0_1_for_windows() {
        let args = passt_forward_args(&ingress_plan(&rendered()).unwrap());
        assert_eq!(args, ["-t", "127.0.0.3/443:20443", "-t", "127.0.0.1/443:20443", "-u", "127.0.0.3/3478:23478", "-u", "127.0.0.1/3478:23478"]);
    }

    #[test]
    fn a_role_without_an_ingress_address_is_an_error() {
        let mut value = rendered();
        value["router"]["public_forwards"] = json!([{"public_ip": "kubernetes", "protocol": "tcp", "port": 25}]);
        assert!(ingress_plan(&value).is_err());
    }

    #[test]
    fn rules_send_the_internal_port_to_the_ingress_address_and_original_port() {
        let text = ingress_rules(&ingress_plan(&rendered()).unwrap(), "10.0.2.15", "vmbr0");
        assert!(text.contains("iifname \"vmbr0\" ip daddr 10.0.2.15 tcp dport 20443 dnat to 10.54.254.4:443"));
        assert!(text.contains("udp dport 23478 dnat to 10.54.254.4:3478"));
    }
}
