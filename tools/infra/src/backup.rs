//! `infra backup-pull`: a fresh dump of every database on the database VM, copied to this machine.
//! Over your own account (admin mode), so it asks for your password and a one-time code. The dumps
//! hold everything the applications know, password hashes included: they stay readable by you only.
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SCRIPT: &str = "set -euo pipefail; systemctl start database-dump.service; \
                      cd /var/backup/postgresql; tar -cf - -- *.dump | base64 -w0";

/// Write what `encoded` holds to a new file only its owner reads.
fn save(encoded: &str, path: &Path) -> Result<()> {
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    let mut child = Command::new("base64").arg("-d").stdin(Stdio::piped()).stdout(file).spawn()?;
    child.stdin.take().context("no stdin")?.write_all(encoded.as_bytes())?;
    if !child.wait()?.success() {
        bail!("what arrived is not a whole backup");
    }
    Ok(())
}

pub fn run(tfvars: &Path, into: Option<PathBuf>) -> Result<()> {
    let folder = match into {
        Some(folder) => folder,
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join("backups/infrastructure"),
    };
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
    let (config, prefix) = crate::site::admin_ssh(tfvars)?;
    let alias = format!("{prefix}database");
    let ssh = || {
        let mut command = Command::new("ssh");
        command.arg("-F").arg(&config).args(["-o", "ConnectTimeout=45"]).arg(&alias);
        command
    };
    let encoded = crate::admin::root(&alias, ssh, SCRIPT, 0, &mut std::io::empty(), 1800)?;

    let stamp = Command::new("date").arg("+%Y-%m-%d_%H%M%S").output()?;
    let file = folder.join(format!("databases-{}.tar", String::from_utf8(stamp.stdout)?.trim()));
    save(&encoded, &file)?;
    // Reading it back through shows it is complete.
    if !Command::new("tar").arg("-tvf").arg(&file).status()?.success() {
        bail!("{} is damaged", file.display());
    }
    println!("saved {}", file.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_decoded_and_private_and_never_overwrites() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a");
        save("aGVsbG8=\n", &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(save("aGVsbG8=", &path).is_err());
    }
}
