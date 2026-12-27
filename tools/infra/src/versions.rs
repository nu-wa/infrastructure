//! The app versions of the VMs. Renovate only sees the example variables file, so
//! `infra sync-versions` copies what it changed into the real one.
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::Path;

pub const EXAMPLE: &str = "proxmox/infrastructure.tfvars.example";
const REAL: &str = "proxmox/infrastructure.tfvars";

struct Entry {
    line: usize,
    value: String,
}

/// Every `version` and `*image` setting, by top-level block (the VM) and name. Blocks are found by
/// their unindented first and last lines, as `tofu fmt` leaves them.
fn entries(text: &str) -> BTreeMap<(String, String), Entry> {
    let mut block: Option<String> = None;
    let mut found = BTreeMap::new();
    for (line, content) in text.lines().enumerate() {
        if content.starts_with('}') {
            block = None;
        } else if !content.starts_with([' ', '\t']) && content.trim_end().ends_with('{') {
            let name = content.split('=').next().unwrap_or_default();
            block = Some(name.trim_matches(['{', ' ', '"']).to_string());
        } else if let (Some(block), Some((key, value))) = (&block, content.split_once('=')) {
            let key = key.trim().trim_matches('"');
            let value = value.trim().strip_prefix('"').and_then(|v| v.split_once('"'));
            if let Some((value, _)) = value.filter(|_| key == "version" || key.ends_with("image")) {
                found.insert((block.clone(), key.to_string()), Entry { line, value: value.to_string() });
            }
        }
    }
    found
}

/// The numbers of a version, or of an image's tag.
fn numbers(value: &str) -> Vec<u64> {
    let value = value.split('@').next().unwrap_or_default();
    let tag = value.rsplit(':').next().unwrap_or_default();
    tag.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

/// The VMs whose versions differ between two variables files.
pub fn changed_blocks(old: &str, new: &str) -> Vec<String> {
    let old = entries(old);
    let mut blocks: Vec<String> = entries(new)
        .into_iter()
        .filter(|(key, entry)| old.get(key).is_some_and(|before| before.value != entry.value))
        .map(|((block, _), _)| block)
        .collect();
    blocks.dedup();
    blocks
}

/// The real file with the example's versions for these VMs, never going back, and what changed.
fn apply(real: &str, example: &str, vms: &[String]) -> Result<(String, Vec<String>)> {
    let (ours, theirs) = (entries(real), entries(example));
    let mut lines: Vec<String> = real.split_inclusive('\n').map(str::to_string).collect();
    let mut said = Vec::new();
    for vm in vms {
        match vm.as_str() {
            "forgejo" => bail!("Forgejo goes release by release, with backups: use `infra forgejo-upgrade --admin`"),
            "talos" => bail!("Talos is upgraded on the running cluster, not from this file"),
            _ => {}
        }
        if !ours.keys().any(|(block, _)| block == vm) {
            bail!("{REAL} has no version for {vm}");
        }
        for (key @ (block, name), old) in ours.iter().filter(|((block, _), _)| block == vm) {
            let Some(new) = theirs.get(key).filter(|new| new.value != old.value) else { continue };
            if numbers(&new.value) < numbers(&old.value) {
                said.push(format!("{block}.{name}: keeping {}, the example has the older {}", old.value, new.value));
                continue;
            }
            lines[old.line] = lines[old.line].replacen(&format!("\"{}\"", old.value), &format!("\"{}\"", new.value), 1);
            said.push(format!("{block}.{name}: {} -> {}", old.value, new.value));
        }
    }
    Ok((lines.concat(), said))
}

pub fn run(vms: &[String]) -> Result<()> {
    let root = crate::config::repo_root();
    let read = |file: &str| std::fs::read_to_string(root.join(Path::new(file))).with_context(|| format!("read {file}"));
    let real = read(REAL)?;
    let (text, said) = apply(&real, &read(EXAMPLE)?, vms)?;
    if text != real {
        std::fs::write(root.join(REAL), text).with_context(|| format!("write {REAL}"))?;
    }
    if said.is_empty() {
        println!("{}: already the example's versions", vms.join(", "));
    }
    said.iter().for_each(|line| println!("{line}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL_FILE: &str = "caddy = {\n  version = \"2.11.7\" # keep\n  routes = {\n    a = { upstream = \"x\" }\n  }\n}\n\
                             \"netbird\" = {\n  \"server_image\" = \"docker.io/n/server:0.82.0\"\n  \"dashboard_image\" = \"docker.io/n/dash:v2.96.0\"\n}\n";

    #[test]
    fn copies_only_the_named_vm_and_never_goes_back() {
        let example = REAL_FILE.replace("2.11.7", "2.11.9").replace("0.82.0", "0.83.0").replace("v2.96.0", "v2.9.0");
        assert_eq!(changed_blocks(REAL_FILE, &example), ["caddy", "netbird"]);
        let (text, _) = apply(REAL_FILE, &example, &["caddy".into()]).unwrap();
        assert_eq!(text, REAL_FILE.replace("2.11.7", "2.11.9"));
        let (text, said) = apply(REAL_FILE, &example, &["netbird".into()]).unwrap();
        assert_eq!(text, REAL_FILE.replace("0.82.0", "0.83.0"));
        assert!(said.iter().any(|line| line.contains("keeping")));
        assert!(apply(REAL_FILE, &example, &["forgejo".into()]).is_err());
    }
}
