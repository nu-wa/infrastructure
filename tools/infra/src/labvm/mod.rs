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


mod ingress;
mod install;
mod lifecycle;
mod qemu;
mod ssh;
mod host;

use ingress::*;
use qemu::*;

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
}
