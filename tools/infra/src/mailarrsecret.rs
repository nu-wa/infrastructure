//! `infra mailarr-secret`: the database password, login secret and session key of Mailarr, as
//! encrypted files for the database VM, the Authentik VM and Flux. Nothing is decrypted.

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::{
    apps::encrypt_for,
    config::{evaluate, proxmox_dir},
    nightshiftsecret::recipients_of,
    prodsecrets::postgres_url,
    secretfile::{self, random},
};

const FILE: &str = "mailarr.yaml";
const DATABASE: &str = "secrets/vms/database-mailarr.sops.yaml";
const AUTHENTIK: &str = "secrets/vms/authentik-mailarr.sops.yaml";

fn manifest(database_url: &str, client_secret: &str, session_secret: &str) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": { "name": "mailarr-secrets", "namespace": "mailarr" },
        "stringData": {
            "database_url": database_url,
            // The same login; `mailarr` is the database named like it.
            "jobs_database_url": format!("{database_url}_jobs"),
            "oidc_client_secret": client_secret,
            // Base64 is expected; hexadecimal is a subset of it, 48 bytes once decoded.
            "session_secret": session_secret,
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
    let session_secret = hex::encode(random(32)?);
    let url = postgres_url(&config, "mailarr", &password)?;

    let plain = serde_yaml::to_string(&manifest(&url, &client_secret, &session_secret))?;
    encrypt_for(&vm_files[0], &json!({ "mailarr_password": password }), &database_keys)?;
    let env = format!("MAILARR_OIDC_CLIENT_SECRET={client_secret}\n");
    encrypt_for(&vm_files[1], &json!({ "mailarr_oidc_env": env }), &authentik_keys)?;
    secretfile::write(FILE, &plain)?;
    println!("Also commit proxmox/{DATABASE} and proxmox/{AUTHENTIK}.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cluster_secret_has_every_key_the_deployment_needs() {
        let secret = manifest("postgres://mailarr:pw@db:5432/mailarr", "oidc", "session");
        assert_eq!(secret["stringData"]["jobs_database_url"], "postgres://mailarr:pw@db:5432/mailarr_jobs");
        assert_eq!(secret["stringData"]["oidc_client_secret"], "oidc");
        assert_eq!(secret["stringData"]["session_secret"], "session");
    }
}
