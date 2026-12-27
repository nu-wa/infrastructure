//! The logins the monitoring apps in the cluster use: each command makes the account where it
//! belongs and stores it encrypted for Flux. Running one again replaces the login.

use anyhow::{bail, Context, Result};
use serde_json::Value;

use crate::{secretfile, site::site};

const PVE_USER: &str = "grafana@pve";
const PVE_TOKEN: &str = "metrics";
const MACHINE: &str = "web-ui";

/// Read-only: the PVEAuditor role can look at everything and change nothing.
fn pve_script() -> String {
    format!(
        "set -euo pipefail; \
         pveum user list --output-format json | grep -q '\"{PVE_USER}\"' || pveum user add {PVE_USER} --comment 'Read-only, for metrics'; \
         pveum acl modify / --users {PVE_USER} --roles PVEAuditor; \
         pveum user token remove {PVE_USER} {PVE_TOKEN} >/dev/null 2>&1 || true; \
         pveum user token add {PVE_USER} {PVE_TOKEN} --privsep 0 --output-format json"
    )
}

/// The token's value goes into a quoted YAML string: accept only what needs no escaping.
fn pve_token(reply: &str) -> Result<String> {
    // The reply holds the token: no part of it may end up in an error message.
    let value: Value = serde_json::from_str(reply).ok().context("the host did not answer with a token")?;
    let token = value["value"].as_str().context("the host did not answer with a token")?;
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("the host answered with something that is not a token");
    }
    Ok(token.to_string())
}

fn pve_manifest(token: &str) -> String {
    format!(
        r#"apiVersion: v1
kind: Secret
metadata:
  name: pve-exporter
  namespace: victoria-metrics
stringData:
  PVE_USER: '{PVE_USER}'
  PVE_TOKEN_NAME: '{PVE_TOKEN}'
  PVE_TOKEN_VALUE: '{token}'
"#
    )
}

/// Root on the host: the recovery path, so WireGuard has to be up.
pub fn pve_metrics() -> Result<()> {
    let output = site()
        .ssh("pve-recovery", 120)
        .arg(pve_script())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output()
        .context("run ssh")?;
    if !output.status.success() {
        bail!("the host did not make the token: is WireGuard up? See the lines above");
    }
    let token = pve_token(&String::from_utf8(output.stdout)?)?;
    secretfile::write("pve-exporter.yaml", &pve_manifest(&token))
}

fn machine_manifest(password: &str) -> String {
    format!(
        r#"apiVersion: v1
kind: Namespace
metadata:
  name: crowdsec
---
apiVersion: v1
kind: Secret
metadata:
  name: crowdsec-web-ui
  namespace: crowdsec
stringData:
  CONFIG_INSTANCE_LAPI_AUTH_USERNAME: '{MACHINE}'
  CONFIG_INSTANCE_LAPI_AUTH_PASSWORD: '{password}'
"#
    )
}

/// Your own account on the CrowdSec VM. The password is made here and never shown.
pub fn crowdsec_web_ui() -> Result<()> {
    if !site().admin {
        bail!("run this with --admin");
    }
    let password = hex::encode(secretfile::random(32)?);
    let input = format!("{password}\n");
    site().admin_root(
        "crowdsec",
        &format!("set -e; IFS= read -r p; cscli machines add {MACHINE} --password \"$p\" --force -f /dev/null"),
        input.len() as u64,
        &mut input.as_bytes(),
        120,
    )?;
    secretfile::write("crowdsec-web-ui.yaml", &machine_manifest(&password))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_token_and_nothing_odd() {
        assert_eq!(pve_token(r#"{"full-tokenid":"grafana@pve!metrics","value":"ab-12"}"#).unwrap(), "ab-12");
        assert!(pve_token(r#"{"value":"a'\nb"}"#).is_err());
        assert!(pve_token("secret-looking text").unwrap_err().to_string().find("secret-looking").is_none());
    }

    #[test]
    fn manifests_are_valid_yaml() {
        for text in [pve_manifest("t"), machine_manifest("p")] {
            for part in text.split("\n---\n") {
                serde_yaml::from_str::<serde_yaml::Value>(part).unwrap();
            }
        }
    }
}
