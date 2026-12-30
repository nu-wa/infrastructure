//! `infra cluster-upgrade`: Talos one node at a time, then Longhorn and Kubernetes one minor version
//! at a time. Before each step
//! an etcd snapshot comes to this machine and every volume in use goes to Longhorn's backup store.
//! Longhorn cannot be downgraded, so those backups are the way back.
//!
//! What runs decides where to start, so running it again goes on where it stopped.
use crate::forgejo::{confirm, Version};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LONGHORN_CHARTS: &str = "https://charts.longhorn.io";
const NAMESPACE: &str = "longhorn-system";
/// The newest Kubernetes minor version the installed Cilium (1.20) is tested with. Raise it with
/// Cilium: https://docs.cilium.io/en/stable/network/kubernetes/compatibility/
const CILIUM_KUBERNETES_MINOR: u32 = 36;
const BACKUP_WAIT: Duration = Duration::from_secs(2 * 3600);
const SETTLE_WAIT: Duration = Duration::from_secs(3600);

/// The newest release of each minor version after `running`, up to `target`, oldest first. A newer
/// patch of the running minor is a step too.
fn steps(releases: &[Version], running: Version, target: Version) -> Result<Vec<Version>> {
    if target < running {
        bail!("{target} is older than the running {running}");
    }
    if target != running && !releases.contains(&target) {
        bail!("there is no release {target}");
    }
    let mut plan: Vec<Version> = releases.iter().copied().filter(|v| *v > running && *v <= target).collect();
    plan.sort();
    // Keep the last, newest, of each minor.
    plan.reverse();
    plan.dedup_by(|older, newer| (older.0, older.1) == (newer.0, newer.1));
    plan.reverse();
    let mut minor = running.1;
    for step in &plan {
        if step.0 != running.0 || step.1 > minor + 1 {
            bail!("no release leads from {}.{minor} to {step}: a minor version would be skipped", running.0);
        }
        minor = step.1;
    }
    Ok(plan)
}

fn longhorn_releases() -> Result<Vec<Version>> {
    let index = ureq::get(&format!("{LONGHORN_CHARTS}/index.yaml")).timeout(Duration::from_secs(60)).call()?.into_string()?;
    let index: serde_yaml::Value = serde_yaml::from_str(&index)?;
    let versions: Vec<Version> = index["entries"]["longhorn"]
        .as_sequence()
        .context("the Longhorn chart index has no longhorn chart")?
        .iter()
        .filter_map(|entry| entry["version"].as_str().and_then(Version::parse))
        .collect();
    Ok(versions)
}

/// The newest patch release of Kubernetes `major.minor`.
fn newest_patch(major: u32, minor: u32) -> Result<Version> {
    let text = ureq::get(&format!("https://dl.k8s.io/release/stable-{major}.{minor}.txt"))
        .timeout(Duration::from_secs(30))
        .call()
        .with_context(|| format!("ask for the newest Kubernetes {major}.{minor}"))?
        .into_string()?;
    Version::parse(text.trim()).with_context(|| format!("unexpected version {text}"))
}

/// Every release a Kubernetes upgrade goes through: the newest of each minor on the way.
fn kubernetes_releases(running: Version, target: Version) -> Result<Vec<Version>> {
    if target.0 != running.0 || target.1 > CILIUM_KUBERNETES_MINOR {
        bail!("Cilium is tested up to Kubernetes 1.{CILIUM_KUBERNETES_MINOR}: update Cilium before going to {target}");
    }
    let mut releases = (running.1..target.1).map(|minor| newest_patch(running.0, minor)).collect::<Result<Vec<_>>>()?;
    releases.push(target);
    Ok(releases)
}

/// Run a command and return what it printed.
fn output(program: &str, args: &[&str], input: Option<&str>) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        // kubectl may need you to sign in again: its login address must reach the terminal.
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("start {program}"))?;
    if let Some(input) = input {
        child.stdin.take().context("no stdin")?.write_all(input.as_bytes())?;
    }
    let done = child.wait_with_output()?;
    if !done.status.success() {
        bail!("{program} {} failed ({})", args.join(" "), done.status);
    }
    Ok(String::from_utf8(done.stdout)?)
}

fn kubectl(args: &[&str]) -> Result<String> {
    output("kubectl", args, None)
}

/// The objects of one kind, in one namespace or (for nodes) none.
fn list(namespace: Option<&str>, kind: &str) -> Result<Vec<Value>> {
    let mut args = vec!["get", kind, "-o", "json"];
    if let Some(namespace) = namespace {
        args.extend(["-n", namespace]);
    }
    let value: Value = serde_json::from_str(&kubectl(&args)?)?;
    Ok(value["items"].as_array().cloned().unwrap_or_default())
}

fn create(object: &Value) -> Result<()> {
    output("kubectl", &["create", "-f", "-"], Some(&object.to_string())).map(drop)
}

fn text<'a>(value: &'a Value, path: &str) -> &'a str {
    value.pointer(path).and_then(Value::as_str).unwrap_or("")
}

fn setting(name: &str) -> Result<String> {
    Ok(kubectl(&["get", "settings.longhorn.io", name, "-n", NAMESPACE, "-o", "jsonpath={.value}"])?.trim().to_string())
}

fn kubernetes_running() -> Result<Version> {
    let version: Value = serde_json::from_str(&kubectl(&["version", "-o", "json"])?)?;
    let server = text(&version, "/serverVersion/gitVersion");
    Version::parse(server).with_context(|| format!("unexpected Kubernetes version {server}"))
}

fn longhorn_running() -> Result<Version> {
    let version = setting("current-longhorn-version")?;
    Version::parse(&version).with_context(|| format!("unexpected Longhorn version {version}"))
}

/// What keeps the cluster from being ready for a step, or for calling one done.
fn problems(nodes: &[Value], volumes: &[Value], kubernetes: Version) -> Vec<String> {
    let mut problems = Vec::new();
    for node in nodes {
        let name = text(node, "/metadata/name");
        let ready = node["status"]["conditions"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c["type"] == "Ready" && c["status"] == "True"));
        if !ready {
            problems.push(format!("node {name} is not ready"));
        }
        if Version::parse(text(node, "/status/nodeInfo/kubeletVersion")) != Some(kubernetes) {
            problems.push(format!("node {name} does not run {kubernetes}"));
        }
    }
    for volume in volumes {
        if text(volume, "/status/state") == "attached" && text(volume, "/status/robustness") != "healthy" {
            problems.push(format!("volume {} is {}", text(volume, "/metadata/name"), text(volume, "/status/robustness")));
        }
    }
    problems
}

/// Poll until `check` reports nothing, twice in a row.
fn wait(what: &str, timeout: Duration, mut check: impl FnMut() -> Result<Vec<String>>) -> Result<()> {
    let started = Instant::now();
    let mut good = 0;
    let mut said = Instant::now();
    loop {
        // The API goes away for a moment while the control plane restarts.
        let problems = check().unwrap_or_else(|error| vec![format!("{error:#}")]);
        good = if problems.is_empty() { good + 1 } else { 0 };
        if good >= 2 {
            return Ok(());
        }
        if started.elapsed() > timeout {
            bail!("{what}: still not there: {}", problems.join("; "));
        }
        if said.elapsed() > Duration::from_secs(60) {
            println!("waiting for {what}: {}", problems.iter().take(3).cloned().collect::<Vec<_>>().join("; "));
            said = Instant::now();
        }
        sleep(Duration::from_secs(10));
    }
}

fn healthy(kubernetes: Version) -> Result<Vec<String>> {
    Ok(problems(&list(None, "nodes")?, &list(Some(NAMESPACE), "volumes.longhorn.io")?, kubernetes))
}

struct Talos {
    config: PathBuf,
    node: String,
}

impl Talos {
    fn command(&self) -> Command {
        let mut command = Command::new("talosctl");
        command.arg("--talosconfig").arg(&self.config).args(["-e", &self.node, "-n", &self.node]);
        command
    }

    fn run(&self, args: &[&str]) -> Result<()> {
        if !self.command().args(args).status().context("start talosctl")?.success() {
            bail!("talosctl {} failed", args.join(" "));
        }
        Ok(())
    }

    fn output(&self, args: &[&str]) -> Result<String> {
        let output = self.command().args(args).output().context("start talosctl")?;
        if !output.status.success() {
            bail!("talosctl {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8(output.stdout)?)
    }

    fn at(&self, node: &str) -> Self {
        Self { config: self.config.clone(), node: node.to_string() }
    }
}

fn talos_version(output: &str) -> Option<Version> {
    output.lines().filter_map(|line| line.trim().strip_prefix("Tag:").and_then(|tag| Version::parse(tag.trim()))).next_back()
}

fn talos_running(talos: &Talos) -> Result<Version> {
    let output = talos.output(&["version", "--short"])?;
    talos_version(&output).with_context(|| format!("could not find the server Talos version in {output:?}"))
}

fn talos_target() -> Result<(Version, String)> {
    let file = crate::config::repo_root().join(crate::versions::EXAMPLE);
    let value = crate::config::evaluate(&file, "jsonencode(var.talos)", &[])?;
    let version = text(&value, "/version");
    let image = text(&value, "/installer_image");
    let version = Version::parse(version).with_context(|| format!("unexpected Talos version {version}"))?;
    if !image.ends_with(&format!(":v{version}")) {
        bail!("Talos installer {image} does not match v{version}");
    }
    Ok((version, image.to_string()))
}

fn snapshot_object(name: &str, volume: &str) -> Value {
    json!({"apiVersion": "longhorn.io/v1beta2", "kind": "Snapshot",
        "metadata": {"name": name, "namespace": NAMESPACE},
        "spec": {"volume": volume, "createSnapshot": true}})
}

fn backup_object(name: &str, volume: &str) -> Value {
    json!({"apiVersion": "longhorn.io/v1beta2", "kind": "Backup",
        "metadata": {"name": name, "namespace": NAMESPACE, "labels": {"backup-volume": volume}},
        "spec": {"snapshotName": name}})
}

/// Back up every volume in use, and wait until all of them are in the backup store.
fn back_up_volumes(stamp: u64) -> Result<()> {
    let mut wanted = Vec::new();
    let mut unused = Vec::new();
    for volume in list(Some(NAMESPACE), "volumes.longhorn.io")? {
        let name = text(&volume, "/metadata/name").to_string();
        if text(&volume, "/status/state") == "attached" {
            wanted.push(name);
        } else {
            let claim = &volume["status"]["kubernetesStatus"];
            unused.push(format!("{}/{}", text(claim, "/namespace"), text(claim, "/pvcName")));
        }
    }
    if !unused.is_empty() {
        println!("not in use, so not backed up: {}", unused.join(", "));
    }
    println!("backing up {} volumes", wanted.len());
    let mut names = Vec::new();
    for (number, volume) in wanted.iter().enumerate() {
        let name = format!("upgrade-{stamp}-{number}");
        create(&snapshot_object(&name, volume))?;
        names.push(name);
    }
    wait("the snapshots", SETTLE_WAIT, || {
        let snapshots = list(Some(NAMESPACE), "snapshots.longhorn.io")?;
        Ok(names
            .iter()
            .filter(|name| !snapshots.iter().any(|s| text(s, "/metadata/name") == *name && s["status"]["readyToUse"] == true))
            .cloned()
            .collect())
    })?;
    for (name, volume) in names.iter().zip(&wanted) {
        create(&backup_object(name, volume))?;
    }
    let started = Instant::now();
    loop {
        let backups = list(Some(NAMESPACE), "backups.longhorn.io")?;
        let mut left = 0;
        for name in &names {
            let backup = backups.iter().find(|b| text(b, "/metadata/name") == name);
            match backup.map(|b| text(b, "/status/state")) {
                Some("Completed") => {}
                Some("Error") => bail!("backup {name} failed: {}", text(backup.unwrap_or(&Value::Null), "/status/error")),
                _ => left += 1,
            }
        }
        if left == 0 {
            // The backups stand on their own; the snapshots would only take space on the volumes.
            let mut args = vec!["delete", "snapshots.longhorn.io", "-n", NAMESPACE, "--wait=false"];
            args.extend(names.iter().map(String::as_str));
            if !names.is_empty() {
                kubectl(&args)?;
            }
            println!("all volumes are backed up");
            return Ok(());
        }
        if started.elapsed() > BACKUP_WAIT {
            bail!("{left} backups are not finished after two hours");
        }
        sleep(Duration::from_secs(10));
    }
}

/// Longhorn's own objects (volumes, settings), so that a restore knows what there was.
fn back_up_longhorn(stamp: u64) -> Result<()> {
    let name = format!("upgrade-{stamp}");
    create(&json!({"apiVersion": "longhorn.io/v1beta2", "kind": "SystemBackup",
        "metadata": {"name": name, "namespace": NAMESPACE},
        "spec": {"volumeBackupPolicy": "disabled"}}))?;
    wait("the Longhorn system backup", SETTLE_WAIT, || {
        let state = kubectl(&["get", "systembackups.longhorn.io", &name, "-n", NAMESPACE, "-o", "jsonpath={.status.state}"])?;
        Ok(if state == "Ready" { vec![] } else { vec![format!("it is {state}")] })
    })
}

fn back_up(talos: &Talos, folder: &Path, step: &str) -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let etcd = folder.join(format!("etcd-{stamp}-before-{step}.db"));
    talos.run(&["etcd", "snapshot", etcd.to_str().context("the backup folder is not text")?])?;
    std::fs::set_permissions(&etcd, std::fs::Permissions::from_mode(0o600))?;
    back_up_volumes(stamp)?;
    back_up_longhorn(stamp)
}

/// The volumes whose engine is not the one this Longhorn ships.
fn old_engines(volumes: &[Value], engine: &str) -> Vec<String> {
    volumes
        .iter()
        .filter(|v| text(v, "/status/currentImage") != engine)
        .map(|v| text(v, "/metadata/name").to_string())
        .collect()
}

/// Bring every volume onto the running Longhorn's engine, which the next minor version requires,
/// and wait until all is healthy again.
fn settle_longhorn(version: Version, kubernetes: Version) -> Result<()> {
    wait("Longhorn's new version", SETTLE_WAIT, || {
        let engine = setting("default-engine-image")?;
        if longhorn_running()? != version || !engine.ends_with(&format!(":v{version}")) {
            return Ok(vec![format!("it reports {} with {engine}", longhorn_running()?)]);
        }
        let images = list(Some(NAMESPACE), "engineimages.longhorn.io")?;
        let deployed = images.iter().any(|i| text(i, "/spec/image") == engine && text(i, "/status/state") == "deployed");
        Ok(if deployed { vec![] } else { vec![format!("{engine} is not on every node yet")] })
    })?;
    let engine = setting("default-engine-image")?;
    let old = old_engines(&list(Some(NAMESPACE), "volumes.longhorn.io")?, &engine);
    if !old.is_empty() {
        println!("moving {} volumes to the new engine; they stay usable", old.len());
        let patch = json!({"spec": {"image": engine}}).to_string();
        for name in &old {
            kubectl(&["patch", "volumes.longhorn.io", name, "-n", NAMESPACE, "--type", "merge", "-p", &patch])?;
        }
    }
    wait("the volumes", SETTLE_WAIT, || {
        let mut left = old_engines(&list(Some(NAMESPACE), "volumes.longhorn.io")?, &engine);
        left.iter_mut().for_each(|name| name.push_str(" has the old engine"));
        left.extend(healthy(kubernetes)?);
        Ok(left)
    })
}

fn upgrade_longhorn(version: Version) -> Result<()> {
    let version = version.to_string();
    let args = [
        "upgrade", "longhorn", "longhorn", "--repo", LONGHORN_CHARTS, "--version", &version, "--namespace", NAMESPACE,
        "--reset-then-reuse-values", "--wait", "--timeout", "20m",
    ];
    if !Command::new("helm").args(args).status().context("start helm")?.success() {
        bail!("helm could not upgrade Longhorn to {version}");
    }
    Ok(())
}

pub fn run(
    plan_only: bool,
    longhorn: Option<&str>,
    kubernetes: Option<&str>,
    talosconfig: Option<PathBuf>,
    into: Option<PathBuf>,
) -> Result<()> {
    let version = |text: &str| Version::parse(text).with_context(|| format!("{text} is not a version like 1.36.8"));
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);

    let running_kubernetes = kubernetes_running()?;
    let running_longhorn = longhorn_running()?;
    let (talos_target, talos_image) = talos_target()?;
    let releases = longhorn_releases()?;
    let longhorn_target = match longhorn {
        Some(text) => version(text)?,
        None => releases.iter().copied().max().context("no Longhorn release")?,
    };
    let kubernetes_target = match kubernetes {
        Some(text) => version(text)?,
        None => newest_patch(running_kubernetes.0, (running_kubernetes.1 + 1).min(CILIUM_KUBERNETES_MINOR))?,
    };
    let longhorn_plan = steps(&releases, running_longhorn, longhorn_target)?;
    let kubernetes_plan = steps(
        &kubernetes_releases(running_kubernetes, kubernetes_target)?,
        running_kubernetes,
        kubernetes_target,
    )?;

    let folder = into.unwrap_or_else(|| home.join("backups/infrastructure/cluster"));
    let nodes = list(None, "nodes")?;
    let addresses: Vec<String> = nodes
        .iter()
        .filter_map(|node| {
            node["status"]["addresses"]
                .as_array()?
                .iter()
                .find(|address| address["type"] == "InternalIP")?["address"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    let node = addresses.first().context("no node has an InternalIP address")?.clone();
    let talos = Talos { config: talosconfig.unwrap_or_else(|| home.join("talos-cluster/talosconfig")), node };
    let talos_versions = addresses
        .iter()
        .map(|address| Ok((address, talos_running(&talos.at(address))?)))
        .collect::<Result<Vec<_>>>()?;
    if let Some((address, version)) = talos_versions.iter().find(|(_, version)| *version > talos_target) {
        bail!("configured Talos {talos_target} is older than {version} on {address}");
    }
    let talos_needed = talos_versions.iter().any(|(_, version)| *version < talos_target);
    let running_talos = talos_versions.iter().map(|(_, version)| version.to_string()).collect::<Vec<_>>().join(", ");

    println!("Talos {running_talos}, Longhorn {running_longhorn}, Kubernetes {running_kubernetes}");
    if talos_needed {
        println!("  Talos      {talos_target}  one node at a time ({})", addresses.join(", "));
    }
    for step in &longhorn_plan {
        println!("  Longhorn   {step}  https://github.com/longhorn/longhorn/releases/tag/v{step}");
    }
    for step in &kubernetes_plan {
        println!("  Kubernetes {step}");
    }
    if !talos_needed && longhorn_plan.is_empty() && kubernetes_plan.is_empty() {
        println!("nothing to upgrade to");
    }
    if plan_only {
        return Ok(());
    }

    // Both are needed later: find out now.
    talos.run(&["version", "--short"])?;
    output("helm", &["status", "longhorn", "-n", NAMESPACE], None)?;
    let now = healthy(running_kubernetes)?;
    if !now.is_empty() {
        bail!("not starting, the cluster is not healthy: {}", now.join("; "));
    }
    // A step that was cut short leaves engines behind.
    let engine = setting("default-engine-image")?;
    if !old_engines(&list(Some(NAMESPACE), "volumes.longhorn.io")?, &engine).is_empty() {
        settle_longhorn(running_longhorn, running_kubernetes)?;
    }
    if !talos_needed && longhorn_plan.is_empty() && kubernetes_plan.is_empty() {
        return Ok(());
    }

    if talos_needed {
        if !confirm(&format!("Upgrade Talos nodes to {talos_target}, one at a time?"))? {
            bail!("stopped before Talos {talos_target}; run it again to go on");
        }
        back_up(&talos, &folder, &format!("talos-{talos_target}"))?;
        for address in &addresses {
            let node = talos.at(address);
            let running = talos_running(&node)?;
            if running == talos_target {
                println!("Talos node {address} already runs {talos_target}");
                continue;
            }
            if running > talos_target {
                bail!("Talos node {address} runs {running}, newer than configured {talos_target}");
            }
            println!("upgrading Talos node {address} to {talos_target}");
            node.run(&["upgrade", "--image", &talos_image])?;
            node.run(&["health", "--wait-timeout", "15m"])?;
            wait(&format!("Talos node {address}, etcd, nodes and volumes"), SETTLE_WAIT, || {
                let mut problems = healthy(running_kubernetes)?;
                match talos_running(&node) {
                    Ok(version) if version == talos_target => {}
                    Ok(version) => problems.push(format!("Talos node {address} runs {version}")),
                    Err(error) => problems.push(format!("Talos node {address}: {error:#}")),
                }
                Ok(problems)
            })?;
            println!("Talos node {address} is healthy on {talos_target}");
        }
    }

    for step in longhorn_plan {
        if !confirm(&format!("Upgrade Longhorn to {step}? It cannot be downgraded."))? {
            bail!("stopped before Longhorn {step}; run it again to go on");
        }
        back_up(&talos, &folder, &format!("longhorn-{step}"))?;
        upgrade_longhorn(step)?;
        settle_longhorn(step, running_kubernetes)?;
        println!("Longhorn {step} is healthy");
    }
    let mut running = running_kubernetes;
    for step in kubernetes_plan {
        if !confirm(&format!("Upgrade Kubernetes from {running} to {step}?"))? {
            bail!("stopped before Kubernetes {step}; run it again to go on");
        }
        back_up(&talos, &folder, &format!("kubernetes-{step}"))?;
        talos.run(&["upgrade-k8s", "--to", &step.to_string()])?;
        wait("the nodes and volumes", SETTLE_WAIT, || healthy(step))?;
        println!("Kubernetes {step} is healthy");
        running = step;
    }
    println!("\nDone. The etcd snapshots in {} hold every cluster secret: keep them private.", folder.display());
    println!("New clusters install the version written in tools/infra/src/apps.rs.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn one_minor_at_a_time_on_its_newest_patch() {
        let releases = [v("1.13.1"), v("1.10.1"), v("1.11.0"), v("1.11.3"), v("1.12.2"), v("1.13.0")];
        assert_eq!(steps(&releases, v("1.10.1"), v("1.13.1")).unwrap(), [v("1.11.3"), v("1.12.2"), v("1.13.1")]);
        assert_eq!(steps(&releases, v("1.12.2"), v("1.12.2")).unwrap(), []);
        assert_eq!(steps(&releases, v("1.11.0"), v("1.11.3")).unwrap(), [v("1.11.3")]);
        assert!(steps(&releases, v("1.11.3"), v("1.10.1")).is_err());
        assert!(steps(&[v("1.10.1"), v("1.12.2")], v("1.10.1"), v("1.12.2")).is_err());
    }

    #[test]
    fn reads_the_server_talos_version() {
        let output = "Client:\n\tTag: v1.15.0\nServer:\n\tNODE: 10.0.0.1\n\tTag: v1.14.2\n";
        assert_eq!(talos_version(output), Some(v("1.14.2")));
    }

    #[test]
    fn kubernetes_stays_within_what_cilium_is_tested_with() {
        assert!(kubernetes_releases(v("1.36.0"), v("1.37.0")).is_err());
    }

    #[test]
    fn reports_nodes_and_attached_volumes_that_are_not_well() {
        let node = json!({"metadata": {"name": "a"}, "status": {
            "conditions": [{"type": "Ready", "status": "True"}], "nodeInfo": {"kubeletVersion": "v1.35.0"}}});
        let volume = |state: &str, robustness: &str| {
            json!({"metadata": {"name": "v"}, "status": {"state": state, "robustness": robustness}})
        };
        let fine = [volume("attached", "healthy"), volume("detached", "unknown")];
        assert!(problems(std::slice::from_ref(&node), &fine, v("1.35.0")).is_empty());
        assert_eq!(
            problems(&[node], &[volume("attached", "degraded")], v("1.36.8")),
            ["node a does not run 1.36.8", "volume v is degraded"]
        );
    }
}
