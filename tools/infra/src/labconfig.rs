//! Single source of lab variables: `proxmox/lab.yaml`.
//!
//! `render` reads the source with the `config` crate and writes the OpenTofu variable
//! file, so every lab command reads one generated copy and nothing is edited by hand.
//! A sops-encrypted source is decrypted in memory, so secret values can live in the
//! same file without being written to disk in plaintext.
//! `import` is the one-time migration from an existing HCL tfvars file: it reads each
//! declared variable through OpenTofu, so the values match exactly.

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{atomic_json_write, evaluate, proxmox_dir};

pub fn source_path() -> PathBuf {
    proxmox_dir().join("lab.yaml")
}

pub fn rendered_path() -> PathBuf {
    proxmox_dir().join("lab.generated.tfvars.json")
}

/// Variable names declared in variables.tf, in file order.
fn declared_variables() -> Result<Vec<String>> {
    let text = fs::read_to_string(proxmox_dir().join("variables.tf")).context("read variables.tf")?;
    let re = regex::Regex::new(r#"(?m)^variable "([a-z_0-9]+)""#)?;
    Ok(re.captures_iter(&text).map(|c| c[1].to_string()).collect())
}

/// YAML has null: drop null mappings and sequence items so optional variables stay unset.
fn strip_nulls(value: &Value) -> Option<Value> {
    match value {
        Value::Null => None,
        Value::Array(items) => Some(Value::Array(items.iter().filter_map(strip_nulls).collect())),
        Value::Object(map) => Some(Value::Object(
            map.iter()
                .filter_map(|(key, value)| strip_nulls(value).map(|value| (key.clone(), value)))
                .collect::<Map<String, Value>>(),
        )),
        other => Some(other.clone()),
    }
}

/// Read every declared variable from an existing tfvars file and write it as YAML.
pub fn import(tfvars: &Path, out: &Path) -> Result<()> {
    let mut table = Map::new();
    for name in declared_variables()? {
        // evaluate() needs an object result, so wrap the variable and unwrap it here.
        let wrapped = evaluate(tfvars, &format!("jsonencode({{ value = var.{name} }})"), &[])
            .with_context(|| format!("read variable {name}"))?;
        let value = wrapped.get("value").cloned().unwrap_or(Value::Null);
        if let Some(value) = strip_nulls(&value) {
            table.insert(name, value);
        }
    }
    let text = serde_yaml::to_string(&Value::Object(table)).context("encode lab.yaml")?;
    let header = "# Lab source of truth. Edit this file; `infra config-render` writes the OpenTofu variables.\n";
    fs::write(out, format!("{header}{text}")).with_context(|| format!("write {}", out.display()))?;
    Ok(())
}

/// A sops-encrypted YAML file has a top-level `sops:` metadata block.
fn is_sops_file(text: &str) -> bool {
    text.lines().any(|line| line.starts_with("sops:"))
}

/// Decrypt a sops file to memory with the sops binary; plaintext is never written to disk.
fn decrypt_in_memory(source: &Path) -> Result<String> {
    let mut command = Command::new("sops");
    command.arg("--decrypt").arg(source);
    if std::env::var_os("SOPS_AGE_KEY_FILE").is_none() {
        if let Some(home) = std::env::var_os("HOME") {
            let key = PathBuf::from(home).join(".config/proxmox-lab/lab-only-age-key.txt");
            command.env("SOPS_AGE_KEY_FILE", key);
        }
    }
    let output = command.output().context("run sops --decrypt")?;
    if !output.status.success() {
        bail!("sops could not decrypt {}", source.display());
    }
    String::from_utf8(output.stdout).context("decrypted lab.yaml is not UTF-8")
}

/// Read the YAML source with the `config` crate and check that every key is a declared variable.
pub fn load(source: &Path) -> Result<Value> {
    let text = fs::read_to_string(source).with_context(|| format!("read {}", source.display()))?;
    let text = if is_sops_file(&text) {
        decrypt_in_memory(source)?
    } else {
        text
    };
    let settings = config::Config::builder()
        .add_source(config::File::from_str(&text, config::FileFormat::Yaml))
        .build()
        .with_context(|| format!("read {}", source.display()))?;
    let value: Value = settings
        .try_deserialize()
        .with_context(|| format!("parse {}", source.display()))?;
    let Value::Object(map) = &value else {
        bail!("{} must be a mapping of variables", source.display());
    };
    let known = declared_variables()?;
    for key in map.keys() {
        if !known.contains(key) {
            bail!("{key} is not a variable declared in proxmox/variables.tf");
        }
    }
    Ok(value)
}

/// Convert the YAML source into the JSON variable file that OpenTofu reads.
pub fn render(source: &Path, out: &Path) -> Result<()> {
    let mut value = load(source)?;
    // The workstation sits on the management network; the tunnel address is for outsiders.
    if crate::config::on_workstation() {
        if let Some(address) = value["proxmox"]["management_address"].as_str() {
            value["proxmox"]["endpoint"] = format!("https://{address}:8006/").into();
        }
    }
    atomic_json_write(out, &value, "")?;
    Ok(())
}

/// Render the default source if it exists. Called before every lab command.
pub fn render_default() -> Result<()> {
    if crate::config::try_repo_root().is_none() {
        return Ok(());
    }
    let source = source_path();
    if source.is_file() {
        render(&source, &rendered_path())?;
    }
    Ok(())
}


/// Read the provisioning selection (`provision`) from the YAML source.
pub fn read_provision() -> Result<Value> {
    let value = load(&source_path())?;
    Ok(value.get("provision").cloned().unwrap_or_else(|| serde_json::json!({"nixos": {}, "talos": []})))
}

/// Replace the `provision` section of the YAML source. Only plaintext sources can be edited
/// this way; an encrypted source must be edited with sops.
pub fn write_provision(provision: &Value) -> Result<()> {
    let path = source_path();
    let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    if is_sops_file(&text) {
        bail!("proxmox/lab.yaml is sops-encrypted; provisioning changes need sops edit, not lab select");
    }
    let mut root: Value = serde_yaml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    let Value::Object(map) = &mut root else {
        bail!("{} must be a mapping", path.display());
    };
    map.insert("provision".to_string(), provision.clone());
    let body = serde_yaml::to_string(&root).context("encode lab.yaml")?;
    let header = "# Lab source of truth. Edit this file; `infra config-render` writes the OpenTofu variables.\n";
    fs::write(&path, format!("{header}{body}")).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

/// One-time migration of the provisioning overlay into the YAML source.
pub fn import_provision(overlay: &Path) -> Result<()> {
    let base = proxmox_dir().join("lab.tfvars");
    let wrapped = evaluate(&base, "jsonencode({ value = var.provision })", &[overlay])
        .context("read provision overlay")?;
    let value = wrapped.get("value").cloned().unwrap_or(Value::Null);
    write_provision(&value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nulls_are_dropped_recursively() {
        let value = json!({"a": null, "b": {"c": null, "d": 1}, "e": [null, 2]});
        assert_eq!(strip_nulls(&value).unwrap(), json!({"b": {"d": 1}, "e": [2]}));
    }

    #[test]
    fn sops_metadata_is_detected() {
        assert!(is_sops_file("public_domain: x\nsops:\n  version: 3.9\n"));
        assert!(!is_sops_file("public_domain: x\n"));
    }

    #[test]
    fn yaml_source_loads_through_config_crate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lab.yaml");
        fs::write(&path, "public_domain: lab.test\ndns:\n  metrics_port: 4000\n").unwrap();
        let settings = config::Config::builder()
            .add_source(config::File::from(path.as_path()).format(config::FileFormat::Yaml))
            .build()
            .unwrap();
        let value: Value = settings.try_deserialize().unwrap();
        assert_eq!(value["dns"]["metrics_port"], 4000);
        assert_eq!(value["public_domain"], "lab.test");
    }
}
