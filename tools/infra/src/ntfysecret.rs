//! `infra ntfy-secret`: the logins of the ntfy server that carries the alerts, as an encrypted
//! file for Flux.

use anyhow::{bail, Result};

use crate::secretfile::{self, random};

const FILE: &str = "ntfy.yaml";

/// ntfy wants "tk_" and 29 lower-case letters or digits.
fn token(random: &[u8]) -> String {
    const SET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let body: String = random.iter().take(29).map(|byte| SET[*byte as usize % SET.len()] as char).collect();
    format!("tk_{body}")
}

/// `smspl`, you on the phone, reads the alerts, `alertmanager` may only post them, with its token.
fn manifest(phone_hash: &str, sender_hash: &str, token: &str) -> String {
    format!(
        r#"apiVersion: v1
kind: Secret
metadata:
  name: ntfy
  namespace: ntfy
stringData:
  NTFY_AUTH_USERS: '{phone}'
  NTFY_AUTH_TOKENS: 'alertmanager:{token}:alerts'
---
apiVersion: v1
kind: Secret
metadata:
  name: ntfy-alertmanager
  namespace: victoria-metrics
stringData:
  token: '{token}'
"#,
        phone = format!("smspl:{phone_hash}:user,alertmanager:{sender_hash}:user"),
    )
}

pub fn run() -> Result<()> {
    if secretfile::exists(FILE) {
        bail!("secrets/{FILE} exists: delete it first to make new logins");
    }
    let password = crate::admin::ask("New password for the ntfy app on your phone (user \"smspl\"): ")?;
    if password.len() < 12 {
        bail!("use at least 12 characters: the server is reachable from the internet");
    }
    if password != crate::admin::ask("The same again: ")? {
        bail!("the two passwords differ");
    }
    let sender = hex::encode(random(24)?);
    let plain = manifest(
        &bcrypt::hash(&password, 10)?,
        &bcrypt::hash(&sender, 10)?,
        &token(&random(29)?),
    );
    secretfile::write(FILE, &plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_has_the_shape_ntfy_accepts() {
        let token = token(&[0, 25, 26, 35, 36].repeat(6));
        assert_eq!(token.len(), 32);
        assert!(token.starts_with("tk_az09a"));
    }

    #[test]
    fn both_secrets_are_valid_yaml() {
        let text = manifest("$2b$10$a", "$2b$10$b", "tk_x");
        let documents: Vec<serde_yaml::Value> = text
            .split("\n---\n")
            .map(|part| serde_yaml::from_str(part).unwrap())
            .collect();
        assert_eq!(documents.len(), 2);
        assert_eq!(documents[0]["stringData"]["NTFY_AUTH_USERS"].as_str(), Some("smspl:$2b$10$a:user,alertmanager:$2b$10$b:user"));
        assert_eq!(documents[1]["stringData"]["token"].as_str(), Some("tk_x"));
    }
}
