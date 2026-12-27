//! Encrypted secret files for Flux. The values go to sops through a pipe, so nothing is printed or
//! written unencrypted, and encrypting needs only the public key in .sops.yaml.

use std::{fs, io::Read, io::Write, process::Command, process::Stdio};

use anyhow::{bail, Context, Result};

use crate::config::repo_root;

const FOLDER: &str = "secrets";

pub fn random(count: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; count];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub fn exists(name: &str) -> bool {
    repo_root().join(FOLDER).join(name).exists()
}

/// Encrypt `plain` into secrets/`name` and list it for Flux.
pub fn write(name: &str, plain: &str) -> Result<()> {
    let file = format!("{FOLDER}/{name}");
    let mut sops = Command::new("sops")
        .args(["--encrypt", "--input-type", "yaml", "--output-type", "yaml", "--filename-override", &file, "/dev/stdin"])
        .current_dir(repo_root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("run sops")?;
    sops.stdin.take().context("sops has no input")?.write_all(plain.as_bytes())?;
    let output = sops.wait_with_output()?;
    if !output.status.success() {
        bail!("sops could not encrypt the file");
    }
    fs::write(repo_root().join(&file), output.stdout)?;
    let list = repo_root().join(FOLDER).join("kustomization.yaml");
    let text = fs::read_to_string(&list)?;
    let updated = listed(&text, name);
    if updated != text {
        fs::write(&list, updated)?;
    }
    println!("Wrote {file} and listed it in {FOLDER}/kustomization.yaml. Commit both.");
    Ok(())
}

fn listed(list: &str, name: &str) -> String {
    let entry = format!("- {name}");
    if list.lines().any(|line| line.trim() == entry) {
        list.to_string()
    } else {
        format!("{}\n  {entry}\n", list.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_listed_once() {
        let once = listed("resources:\n  - a.yaml\n", "b.yaml");
        assert_eq!(once, "resources:\n  - a.yaml\n  - b.yaml\n");
        assert_eq!(listed(&once, "b.yaml"), once);
    }
}
