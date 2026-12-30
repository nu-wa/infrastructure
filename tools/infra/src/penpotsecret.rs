//! `infra penpot-secret`: the database password, session key and login secret of Penpot, as
//! encrypted files for the database VM, the Authentik VM and Flux. Nothing is decrypted.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::{
    apps::encrypt_for,
    config::{evaluate, proxmox_dir},
    nightshiftsecret::recipients_of,
    secretfile::{self, random},
};

const FILE: &str = "penpot.yaml";
const DATABASE: &str = "secrets/vms/database-penpot.sops.yaml";
const AUTHENTIK: &str = "secrets/vms/authentik-penpot.sops.yaml";

fn manifest(database_uri: &str, database_password: &str, secret_key: &str, client_secret: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": "penpot-secrets", "namespace": "penpot" },
        "stringData": {
            // Without the login: Penpot takes the user and password apart from the address.
            "database_uri": database_uri,
            "database_password": database_password,
            "secret_key": secret_key,
            "oidc_client_secret": client_secret,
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
    let host = config["vms"]["database"]["name"].as_str().context("the database VM has no name")?;
    let domain = config["internal_domain"].as_str().context("internal_domain is not set")?;
    let password = hex::encode(random(24)?);
    let secret_key = hex::encode(random(48)?);
    let client_secret = hex::encode(random(32)?);
    let uri = format!("postgresql://{host}.{domain}:5432/penpot");

    let plain = serde_yaml::to_string(&manifest(&uri, &password, &secret_key, &client_secret))?;
    encrypt_for(&vm_files[0], &json!({ "penpot_password": password }), &database_keys)?;
    let env = format!("PENPOT_OIDC_CLIENT_SECRET={client_secret}\n");
    encrypt_for(&vm_files[1], &json!({ "penpot_oidc_env": env }), &authentik_keys)?;
    secretfile::write(FILE, &plain)?;
    println!("Also commit proxmox/{DATABASE} and proxmox/{AUTHENTIK}.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cluster_secret_has_every_key_the_deployment_needs() {
        let secret = manifest("postgresql://db.example.com:5432/penpot", "pw", "key", "oidc");
        let data = &secret["stringData"];
        assert_eq!(data["database_uri"], "postgresql://db.example.com:5432/penpot");
        assert_eq!(data["database_password"], "pw");
        assert_eq!(data["secret_key"], "key");
        assert_eq!(data["oidc_client_secret"], "oidc");
    }

    #[test]
    fn the_address_carries_no_login() {
        let secret = manifest("postgresql://db.example.com:5432/penpot", "pw", "key", "oidc");
        assert!(!secret["stringData"]["database_uri"].as_str().unwrap_or_default().contains('@'));
    }
}
