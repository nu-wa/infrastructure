//! Lab application setup over SSH: lab CA trust, Authentik, NetBird, and the Authentik
//! identity provider inside NetBird. Every step is safe to rerun.
//!
//! Secrets live in lab SOPS files, are decrypted in memory, and travel on stdin only.

use crate::admin::quote;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::{export, proxmox_dir, repo_root};
use crate::site::site;

const SSH_TIMEOUT: u32 = 180;
const SWITCH_TIMEOUT: u32 = 900;
// The lab has its own key and its own generated secrets. It never reads anyone's real
// SOPS files, so everything under lab/secrets/ can be thrown away and recreated.
pub(crate) const LAB_AGE_KEY: &str = "lab-only-age-key.txt";
/// Guests with a SOPS file of their own (lab.yaml `secrets`), in deployment order.
const SECRET_ROLES: [&str; 9] = ["database", "router", "workstation", "caddy", "authentik", "netbird", "forgejo", "garage", "harbor"];


mod access;
mod base;
mod deploy;
mod directory;
mod idp;
mod matrix;
mod network;
mod offboard;
mod secrets;
mod ssh_test;
mod state;
mod talos;
mod totp;
mod wsl;

pub use access::*;
pub(crate) use base::*;
pub use deploy::*;
pub use directory::*;
pub use idp::*;
pub use matrix::*;
pub use network::*;
pub use offboard::*;
pub use secrets::*;
pub use ssh_test::*;
pub use state::*;
pub use talos::*;
use totp::*;
pub use wsl::*;
