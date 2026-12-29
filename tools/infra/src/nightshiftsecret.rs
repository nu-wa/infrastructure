//! `infra nightshift-secret`: the database password and login secret of Nightshift, as
//! encrypted files for the database VM, the Authentik VM and Flux. Nothing is decrypted: the VM
//! files are encrypted to whoever can already read that VM's other secrets, which sops lists in
//! the clear.

use std::fs;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::{
    apps::encrypt_for,
    config::{evaluate, proxmox_dir},
    prodsecrets::postgres_url,
    secretfile::{self, random},
};

const FILE: &str = "nightshift.yaml";
const DATABASE: &str = "secrets/vms/database-nightshift.sops.yaml";
const AUTHENTIK: &str = "secrets/vms/authentik-nightshift.sops.yaml";

/// The public keys an encrypted file can be opened with.
fn recipients(encrypted: &str) -> Result<Vec<String>> {
    let file: serde_yaml::Value = serde_yaml::from_str(encrypted)?;
    let keys: Vec<String> = file["sops"]["age"]
        .as_sequence()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["recipient"].as_str().map(str::to_string))
        .collect();
    if keys.is_empty() {
        bail!("no age recipients listed");
    }
    Ok(keys)
}

pub(crate) fn recipients_of(role: &str) -> Result<Vec<String>> {
    let path = proxmox_dir().join(format!("secrets/vms/{role}.sops.yaml"));
    let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    recipients(&text).with_context(|| path.display().to_string())
}

fn manifest(database_url: &str, client_secret: &str, encryption_key: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": "nightshift-secrets", "namespace": "nightshift" },
        "stringData": {
            "database_url": database_url,
            "oidc_client_secret": client_secret,
            "encryption_key": encryption_key,
        },
    })
}

pub fn run() -> Result<()> {
    let vm_files = [DATABASE, AUTHENTIK].map(|file| proxmox_dir().join(file));
    if secretfile::exists(FILE) || vm_files.iter().any(|file| file.exists()) {
        bail!("delete secrets/{FILE}, proxmox/{DATABASE} and proxmox/{AUTHENTIK} first to make new secrets");
    }
    // Read every input first: a missing one must not leave half the files written.
    let config = evaluate(&proxmox_dir().join("infrastructure.tfvars"), "jsonencode(local.configuration)", &[])?;
    let (database_keys, authentik_keys) = (recipients_of("database")?, recipients_of("authentik")?);
    let password = hex::encode(random(24)?);
    let client_secret = hex::encode(random(32)?);
    let encryption_key = hex::encode(random(32)?);
    let url = postgres_url(&config, "nightshift", &password)?;

    let plain = serde_yaml::to_string(&manifest(&url, &client_secret, &encryption_key))?;
    encrypt_for(&vm_files[0], &json!({ "nightshift_password": password }), &database_keys)?;
    let env = format!("NIGHTSHIFT_OIDC_CLIENT_SECRET={client_secret}\n");
    encrypt_for(&vm_files[1], &json!({ "nightshift_oidc_env": env }), &authentik_keys)?;
    secretfile::write(FILE, &plain)?;
    println!("Also commit proxmox/{DATABASE} and proxmox/{AUTHENTIK}.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipients_are_read_without_decrypting() {
        let file = "a: ENC[x]\nsops:\n  age:\n    - recipient: age1one\n      enc: x\n    - recipient: age1two\n      enc: y\n";
        assert_eq!(recipients(file).unwrap(), ["age1one", "age1two"]);
        assert!(recipients("a: b\n").is_err());
    }

    #[test]
    fn cluster_secret_has_every_key_the_deployment_needs() {
        let secret = manifest("postgres://nightshift", "oidc", "encryption");
        assert_eq!(secret["stringData"]["database_url"], "postgres://nightshift");
        assert_eq!(secret["stringData"]["oidc_client_secret"], "oidc");
        assert_eq!(secret["stringData"]["encryption_key"], "encryption");
    }
}
