//! `infra forgejo-upgrade`: Forgejo one release at a time, with a full backup on this machine
//! before each. A backup is the database and the whole data directory (repositories, attachments,
//! packages, app.ini), taken while Forgejo is stopped, so the two fit together. Forgejo migrates its
//! database when it starts, so going back means putting a backup back: `--rollback <version>`.
//!
//! The release that runs on the VM decides where to start, so running it again goes on where it
//! stopped.
use anyhow::{bail, Context, Result};
use regex::Regex;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const RELEASES: &str = "https://codeberg.org/api/v1/repos/forgejo/forgejo/releases";
const NOTES: &str = "https://codeberg.org/forgejo/forgejo/src/branch/forgejo/release-notes-published";
const IMAGE: &str = r"(codeberg\.org/forgejo/forgejo:)\d+\.\d+\.\d+(-rootless)";
const SHORT: u32 = 300;
/// Copying the data can take a while.
const LONG: u32 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// `15.0.2` or `v15.0.2`; release candidates and the like are not versions here.
    pub(crate) fn parse(text: &str) -> Option<Version> {
        let mut parts = text.strip_prefix('v').unwrap_or(text).split('.').map(|p| p.parse().ok());
        let version = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Every release after `running` up to `target`, oldest first. Without a target: the newest of the
/// running major version, so a new major is only taken when asked for.
fn steps(releases: &[Version], running: Version, target: Option<Version>) -> Result<Vec<Version>> {
    let target = match target {
        Some(target) if target < running => bail!("{target} is older than the running {running}: see --rollback"),
        Some(target) if target != running && !releases.contains(&target) => bail!("there is no Forgejo release {target}"),
        Some(target) => target,
        None => releases.iter().copied().filter(|v| v.0 == running.0).max().map_or(running, |v| v.max(running)),
    };
    let mut steps: Vec<_> = releases.iter().copied().filter(|v| *v > running && *v <= target).collect();
    steps.sort();
    steps.dedup();
    Ok(steps)
}

/// Only the newest release of each major version in `plan`, which is sorted. Forgejo migrates
/// across any number of releases, so this is enough to get there.
fn newest_of_each_major(mut plan: Vec<Version>) -> Vec<Version> {
    // `dedup_by` keeps the first of each run, so walk from the newest.
    plan.reverse();
    plan.dedup_by(|older, newer| older.0 == newer.0);
    plan.reverse();
    plan
}

fn releases() -> Result<Vec<Version>> {
    let mut versions = Vec::new();
    for page in 1..=20 {
        let list: serde_json::Value = ureq::get(&format!("{RELEASES}?limit=50&page={page}&draft=false&pre-release=false"))
            .timeout(Duration::from_secs(30))
            .call()
            .context("list Forgejo releases")?
            .into_json()?;
        let list = list.as_array().context("unexpected answer from Codeberg")?;
        if list.is_empty() {
            break;
        }
        versions.extend(list.iter().filter_map(|r| r["tag_name"].as_str().and_then(Version::parse)));
    }
    if versions.is_empty() {
        bail!("Codeberg lists no Forgejo releases");
    }
    Ok(versions)
}

/// The file's text with the Forgejo image at `version`.
fn retag(text: &str, version: Version) -> Result<String> {
    let image = Regex::new(IMAGE)?;
    if !image.is_match(text) {
        bail!("there is no codeberg.org/forgejo/forgejo:<version>-rootless image in it");
    }
    Ok(image.replace_all(text, format!("${{1}}{version}${{2}}")).into_owned())
}

fn set_image(file: &Path, version: Version) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    std::fs::write(file, retag(&text, version).with_context(|| file.display().to_string())?)?;
    Ok(())
}

fn quote(script: &str) -> String {
    format!("'{}'", script.replace('\'', r"'\''"))
}

pub(crate) fn confirm(question: &str) -> Result<bool> {
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Decode the base64 lines that `write` produces into a new file only its owner reads.
fn save(path: &Path, write: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<()> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    let mut child = Command::new("base64").arg("-d").stdin(Stdio::piped()).stdout(file).spawn()?;
    let mut input = BufWriter::new(child.stdin.take().context("no stdin")?);
    let written = write(&mut input).and_then(|()| Ok(input.flush()?));
    drop(input);
    let status = child.wait()?;
    written?;
    if !status.success() {
        bail!("{}: what arrived is not a whole file", path.display());
    }
    Ok(())
}

struct Upgrade {
    bind: String,
    port: u64,
    data: String,
    backups: PathBuf,
}

impl Upgrade {
    /// Run `script` as root on the guest, with `input` on its stdin and its output going to `out`.
    fn root(&self, role: &str, script: &str, input: Option<&Path>, out: &mut dyn Write, timeout: u32) -> Result<()> {
        let site = crate::site::site();
        let (mut data, length): (Box<dyn Read>, u64) = match input {
            Some(path) => {
                let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
                let length = file.metadata()?.len();
                (Box::new(file), length)
            }
            None => (Box::new(std::io::empty()), 0),
        };
        if site.admin {
            let alias = format!("{}{role}", site.prefix);
            let ssh = || {
                let mut command = Command::new("ssh");
                command.arg("-F").arg(&site.ssh_config).args(["-o", "ConnectTimeout=45"]).arg(&alias);
                command
            };
            return crate::admin::root_into(&alias, ssh, script, length, &mut data, timeout, out);
        }
        let password = site.sudo_password()?;
        let mut child = site
            .ssh(role, timeout)
            .arg(format!("sudo -k -S -p '' bash -c {}", quote(script)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("start ssh")?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        // Scripts given input print next to nothing, so writing it all before reading cannot stall.
        writeln!(stdin, "{password}")?;
        let sent = std::io::copy(&mut data, &mut stdin);
        drop(stdin);
        std::io::copy(&mut child.stdout.take().context("no stdout")?, out)?;
        let status = child.wait()?;
        if !status.success() {
            bail!("{role}: a command failed ({status})");
        }
        sent.with_context(|| format!("{role}: send the input"))?;
        Ok(())
    }

    fn text(&self, role: &str, script: &str) -> Result<String> {
        let mut out = Vec::new();
        self.root(role, script, None, &mut out, SHORT)?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    fn run(&self, role: &str, script: &str) -> Result<()> {
        self.text(role, script).map(drop)
    }

    fn running(&self) -> Result<Version> {
        let image = self.text("forgejo", "docker inspect forgejo --format '{{.Config.Image}}'")?;
        image
            .rsplit(':')
            .next()
            .and_then(|tag| Version::parse(tag.trim_end_matches("-rootless")))
            .with_context(|| format!("cannot tell the version of the running image {image}"))
    }

    /// Wait until the container runs `version` and answers: migrations happen before it does.
    fn wait_healthy(&self, version: Version) -> Result<()> {
        let script = format!(
            "docker inspect forgejo --format '{{{{.State.Status}}}} {{{{.Config.Image}}}}' && \
             curl -fsS -o /dev/null --max-time 10 http://{}:{}/api/healthz",
            self.bind, self.port
        );
        let started = Instant::now();
        loop {
            let problem = match self.text("forgejo", &script) {
                Ok(state) if state.starts_with("running ") && state.ends_with(&format!(":{version}-rootless")) => return Ok(()),
                Ok(state) => format!("the container is: {state}"),
                Err(error) => format!("{error:#}"),
            };
            if started.elapsed() > Duration::from_secs(600) {
                bail!("Forgejo {version} is not healthy after 10 minutes: {problem}");
            }
            sleep(Duration::from_secs(10));
        }
    }

    fn folder(&self, step: Version) -> PathBuf {
        self.backups.join(format!("before-{step}"))
    }

    /// The database and the data directory as they are now, before the step to `step`.
    fn backup(&self, step: Version, running: Version) -> Result<()> {
        let folder = self.folder(step);
        if folder.join("complete").is_file() {
            println!("keeping the backup in {}", folder.display());
            return Ok(());
        }
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
        println!("stopping Forgejo for the backup");
        self.run("forgejo", "systemctl stop compose-forgejo")?;
        let taken = self.take(&folder);
        // Whatever happened, Forgejo comes back.
        let started = self.run("forgejo", "systemctl start compose-forgejo");
        taken?;
        started?;
        std::fs::write(folder.join("version"), format!("{running}\n"))?;
        std::fs::write(folder.join("complete"), "")?;
        let size: u64 = ["database.dump", "data.tar.gz"].iter().map(|f| folder.join(f).metadata().map_or(0, |m| m.len())).sum();
        println!("backup: {} ({} MB)", folder.display(), size / 1_000_000);
        self.wait_healthy(running)
    }

    fn take(&self, folder: &Path) -> Result<()> {
        let dump = folder.join("database.dump");
        save(&dump, |out| {
            self.root("database", "set -o pipefail; runuser -u postgres -- pg_dump -Fc forgejo | base64", None, out, LONG)
        })?;
        self.root("database", "pg_restore --list >/dev/null", Some(&dump), &mut std::io::sink(), LONG)
            .context("the database dump cannot be read back")?;
        let archive = folder.join("data.tar.gz");
        let script = format!("set -o pipefail; tar --numeric-owner -C {} -czf - . | base64", quote(&self.data));
        save(&archive, |out| self.root("forgejo", &script, None, out, LONG))?;
        check_archive(&archive)
    }

    /// Put the database and data from `folder` back. Forgejo is left stopped.
    fn restore(&self, folder: &Path) -> Result<()> {
        self.run("forgejo", "systemctl stop compose-forgejo")?;
        println!("restoring the database");
        self.run("database", "runuser -u postgres -- dropdb --force --if-exists forgejo && systemctl restart database-setup")?;
        self.root(
            "database",
            "runuser -u postgres -- pg_restore -d forgejo --exit-on-error",
            Some(&folder.join("database.dump")),
            &mut std::io::sink(),
            LONG,
        )?;
        println!("restoring the data directory");
        let data = quote(&self.data);
        self.root(
            "forgejo",
            &format!("find {data} -mindepth 1 -delete && tar --numeric-owner -C {data} -xzpf -"),
            Some(&folder.join("data.tar.gz")),
            &mut std::io::sink(),
            LONG,
        )
    }
}

/// Fetch the image of `version` under the name the VM runs it by. Codeberg has lost the files of
/// some older releases; the Forgejo project's own registry has the same images.
fn pull(version: Version) -> String {
    let image = format!("codeberg.org/forgejo/forgejo:{version}-rootless");
    let other = format!("code.forgejo.org/forgejo/forgejo:{version}-rootless");
    format!("docker pull -q {image} || {{ docker pull -q {other} && docker tag {other} {image}; }}")
}

fn check_archive(archive: &Path) -> Result<()> {
    if !Command::new("tar").arg("-tzf").arg(archive).stdout(Stdio::null()).status()?.success() {
        bail!("{} is damaged", archive.display());
    }
    Ok(())
}

/// Switch the Forgejo VM to the image in the variables file, with `update`'s own safety net.
fn deploy() -> Result<()> {
    let site = crate::site::site();
    let options = crate::update::Options {
        tfvars: site.tfvars.clone(),
        ssh_config: Some(site.ssh_config.clone()),
        host_prefix: site.prefix.to_string(),
        admin: site.admin,
        sudo_password: if site.admin { String::new() } else { site.sudo_password()? },
        reboot: false,
        rollback_minutes: 15,
    };
    crate::update::run(&["forgejo".to_string()], &options)
}

/// Needs `site::use_production` first.
pub fn run(to: Option<&str>, rollback: Option<&str>, skip_patches: bool, into: Option<PathBuf>) -> Result<()> {
    let version = |text: &str| Version::parse(text).with_context(|| format!("{text} is not a version like 15.0.3"));
    let to = to.map(version).transpose()?;
    let rollback = rollback.map(version).transpose()?;

    let site = crate::site::site();
    let config = site.configuration()?;
    let forgejo = &config["forgejo"];
    let text = |key: &str| forgejo[key].as_str().map(str::to_string).with_context(|| format!("forgejo.{key} is not set"));
    let data = text("data_directory")?;
    // Restoring empties this folder.
    if !data.starts_with('/') || data.split('/').filter(|p| !p.is_empty()).count() < 3 || data.contains("..") {
        bail!("forgejo.data_directory {data} does not look like a data folder");
    }
    if site.admin {
        let enrolled = &config["access"]["ldap"]["enabled_vms"];
        for role in ["forgejo", "database"] {
            if !enrolled.as_array().is_some_and(|vms| vms.iter().any(|vm| vm == role)) {
                bail!("{role} has no directory login: run this without --admin");
            }
        }
    }
    let backups = match into {
        Some(folder) => folder,
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join("backups/infrastructure/forgejo"),
    };
    let upgrade = Upgrade {
        bind: text("bind_address")?,
        port: forgejo["http_port"].as_u64().context("forgejo.http_port is not set")?,
        data,
        backups,
    };
    let sops_note = "If you keep an encrypted copy of the variables file, encrypt it again.";

    if let Some(step) = rollback {
        let folder = upgrade.folder(step);
        if !folder.join("complete").is_file() {
            bail!("no complete backup in {}", folder.display());
        }
        let old = version(std::fs::read_to_string(folder.join("version"))?.trim())?;
        check_archive(&folder.join("data.tar.gz"))?;
        if !confirm(&format!("Back to {old}. Everything changed in Forgejo since the backup in {} is lost. Continue?", folder.display()))? {
            bail!("nothing changed");
        }
        upgrade.restore(&folder)?;
        set_image(&site.tfvars, old)?;
        deploy()?;
        upgrade.run("forgejo", "systemctl start compose-forgejo")?;
        upgrade.wait_healthy(old)?;
        // Later backups belong to what was just undone: keep them, but never restore them by name.
        for entry in std::fs::read_dir(&upgrade.backups)? {
            let entry = entry?;
            let later = entry.file_name().to_str().and_then(|n| n.strip_prefix("before-")).and_then(Version::parse);
            if later.is_some_and(|later| later > step) {
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
                std::fs::rename(entry.path(), entry.path().with_extension(format!("old-{stamp}")))
                    .with_context(|| format!("put {} aside", entry.path().display()))?;
            }
        }
        println!("back on {old}. {sops_note}");
        return Ok(());
    }

    let mut running = upgrade.running()?;
    let mut plan = steps(&releases()?, running, to)?;
    if skip_patches {
        plan = newest_of_each_major(plan);
    }
    let Some(&last) = plan.last() else {
        println!("Forgejo runs {running}: nothing to upgrade to");
        return Ok(());
    };
    println!("Forgejo runs {running}. {} steps, each after a full backup in {}:", plan.len(), upgrade.backups.display());
    for step in &plan {
        println!("  {step}  {NOTES}/{step}.md");
    }
    if !confirm("Start? Forgejo stops briefly for every backup and upgrade.")? {
        bail!("nothing changed");
    }
    for step in plan {
        println!("\n== {running} -> {step} ({NOTES}/{step}.md)");
        upgrade.backup(step, running)?;
        println!("fetching {step} while {running} still runs");
        upgrade.run("forgejo", &pull(step))?;
        set_image(&site.tfvars, step)?;
        let back = format!("To go back: the same command with --rollback {step}");
        if let Err(error) = deploy().and_then(|()| upgrade.wait_healthy(step)) {
            bail!("{error:#}\nLook at `docker logs forgejo` on the forgejo VM. {back}");
        }
        running = step;
        if step != last && !confirm(&format!("Forgejo {step} answers. Check it in the browser (sign in, open a repository). Continue?"))? {
            bail!("stopped at {step}; run it again to go on. {back}");
        }
    }

    for example in ["infrastructure.tfvars.example", "lab.tfvars.example", "lab.yaml.example", "lab.yaml"] {
        let file = site.file(example);
        if file.is_file() && Regex::new(IMAGE)?.is_match(&std::fs::read_to_string(&file)?) {
            set_image(&file, last)?;
        }
    }
    println!("\nForgejo runs {last}. Commit the example files if they changed. {sops_note}");
    println!("The backups hold everything in Forgejo; delete {} once you trust the upgrade.", upgrade.backups.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn every_release_up_to_the_newest_of_the_same_major() {
        let releases = [v("16.0.0"), v("15.0.10"), v("15.0.3"), v("v15.0.2"), v("15.0.4")];
        assert_eq!(steps(&releases, v("15.0.2"), None).unwrap(), [v("15.0.3"), v("15.0.4"), v("15.0.10")]);
        assert_eq!(steps(&releases, v("15.0.10"), None).unwrap(), []);
        assert_eq!(steps(&releases, v("15.0.4"), Some(v("16.0.0"))).unwrap(), [v("15.0.10"), v("16.0.0")]);
        assert_eq!(steps(&releases, v("15.0.4"), Some(v("15.0.4"))).unwrap(), []);
        assert!(steps(&releases, v("15.0.4"), Some(v("15.0.3"))).is_err());
        assert!(steps(&releases, v("15.0.4"), Some(v("15.0.9"))).is_err());
        assert!(Version::parse("v16.0.0-rc0").is_none());
    }

    #[test]
    fn skipping_patches_keeps_the_newest_of_each_major() {
        let plan = vec![v("15.0.15"), v("16.0.0"), v("16.0.7"), v("17.0.0"), v("17.0.5")];
        assert_eq!(newest_of_each_major(plan), [v("15.0.15"), v("16.0.7"), v("17.0.5")]);
        assert_eq!(newest_of_each_major(vec![]), []);
    }

    #[test]
    fn retags_only_the_forgejo_image() {
        let text = "image = \"codeberg.org/forgejo/forgejo:15.0.2-rootless\"\nrunner = \"code.forgejo.org/forgejo/runner:12.13.3\"\n";
        assert_eq!(retag(text, v("15.0.3")).unwrap(), text.replace("15.0.2", "15.0.3"));
        assert!(retag("image = \"other:1.0.0\"", v("15.0.3")).is_err());
    }

    #[test]
    fn saves_decoded_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a");
        save(&path, |out| Ok(out.write_all(b"aGVs\nbG8=\n")?)).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(save(&path, |_| bail!("the guest failed")).is_err());
    }

    #[test]
    #[ignore = "asks Codeberg"]
    fn lists_the_releases_from_codeberg() {
        let plan = steps(&releases().unwrap(), v("15.0.2"), None).unwrap();
        println!("{plan:?}");
        assert!(plan.contains(&v("15.0.15")));
    }
}
