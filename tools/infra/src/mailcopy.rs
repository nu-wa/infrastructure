//! `infra mail-copy`: copy the mail and filters of Mailu's accounts into the same accounts on
//! Stalwart, with Stalwart's Vandelay, as a Job next to Mailu. Safe to run again: mail that is
//! already there is not copied twice. The mail volume is saved to this machine first.
//!
//! Dovecot takes any password from the pod network, so no user's password is needed.
use crate::mailsetup::{output, read_accounts, secret};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const IMAGE: &str = "stalwartlabs/vandelay@sha256:a26fc1b1bfe83abac4f511c0e1081b141f911158155d68968535fc8e97a53b82";
const DOVECOT: &str = "mailu-mailu-dovecot";
const NAME: &str = "mail-copy";

fn kubectl(namespace: &str, args: &[&str]) -> Command {
    let mut command = Command::new("kubectl");
    command.args(["-n", namespace]).args(args);
    command
}

/// The steps, in order, each one run of Vandelay.
fn steps(url: &str) -> Vec<(&'static str, Vec<String>)> {
    let step = |name, args: &[&str]| (name, args.iter().map(|a| a.to_string()).collect());
    let imap = format!("imap://{DOVECOT}:143");
    let sieve = format!("sieve://{DOVECOT}:4190");
    vec![
        step("init", &["init", "--scope", "server"]),
        step("target", &["target", "--url", url, "--auth", "basic", "--user", "admin", "--password", "env:ADMIN"]),
        step("source", &["source", "--system", "imap", "--imap-url", &imap, "--sieve-url", &sieve,
                         "--cleartext", "allow", "--accounts", "/input/accounts.csv"]),
        step("options", &["options", "--passwords", "external", "--existing-accounts", "use"]),
        step("select", &["select", "--all"]),
        step("discover", &["discover"]),
        step("preflight", &["preflight"]),
        step("provision", &["provision", "--wait"]),
        step("copy", &["run", "--wait"]),
        step("verify", &["verify", "--wait"]),
    ]
}

fn manifest(url: &str, accounts: &[String], admin: &str, key: &str) -> Value {
    // Dovecot asks for a password and takes any: ANY stands for it.
    let csv: String = std::iter::once("address,password\n".to_string())
        .chain(accounts.iter().map(|a| format!("{a},env:ANY\n")))
        .collect();
    let mut containers: Vec<Value> = steps(url)
        .into_iter()
        .map(|(name, mut args)| {
            args.insert(0, "migrate".to_string());
            args.extend(["--project", "/project", "--key-file", "/input/key", "--color", "never"].map(String::from));
            json!({
                "name": name, "image": IMAGE, "args": args,
                "env": [{"name": "ANY", "value": "any"},
                        {"name": "ADMIN", "valueFrom": {"secretKeyRef": {"name": NAME, "key": "admin"}}}],
                "resources": {"requests": {"cpu": "50m", "memory": "128Mi"}, "limits": {"memory": "1Gi"}},
                "securityContext": {"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}},
                "volumeMounts": [{"name": "project", "mountPath": "/project"},
                                 {"name": "input", "mountPath": "/input", "readOnly": true}],
            })
        })
        .collect();
    let last = containers.pop();
    json!({"apiVersion": "v1", "kind": "List", "items": [
        {"apiVersion": "v1", "kind": "Secret", "metadata": {"name": NAME, "namespace": "mailu"},
         "stringData": {"admin": admin, "key": key, "accounts.csv": csv}},
        {"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": NAME, "namespace": "mailu"},
         "spec": {"backoffLimit": 0, "template": {
             // The label Mailu's network rule lets reach dovecot.
             "metadata": {"labels": {"app.kubernetes.io/instance": "mailu-mailu"}},
             "spec": {
                 "restartPolicy": "Never", "automountServiceAccountToken": false,
                 "securityContext": {"runAsNonRoot": true, "runAsUser": 65534, "runAsGroup": 65534,
                                     "fsGroup": 65534, "seccompProfile": {"type": "RuntimeDefault"}},
                 "initContainers": containers,
                 "containers": [last],
                 "volumes": [{"name": "project", "emptyDir": {}},
                             {"name": "input", "secret": {"secretName": NAME}}],
             }}}},
    ]})
}

fn apply(manifest: &Value, extra: &[&str]) -> Result<()> {
    let mut command = kubectl("mailu", &["apply", "-f", "-"]);
    let mut child = command.args(extra).stdin(Stdio::piped()).spawn().context("start kubectl")?;
    child.stdin.take().context("no stdin")?.write_all(manifest.to_string().as_bytes())?;
    if !child.wait()?.success() {
        bail!("kubectl apply failed");
    }
    Ok(())
}

/// Which of the wanted accounts Mailu has.
fn on_mailu(export: &str, wanted: &[String]) -> Result<Vec<String>> {
    let export: Value = serde_json::from_str(&export[export.find('{').context("no list from Mailu")?..])?;
    let users = export["user"].as_array().context("no users in Mailu's list")?;
    Ok(wanted.iter().filter(|a| users.iter().any(|u| u["email"] == a.as_str())).cloned().collect())
}

/// The whole mail volume, as a file only its owner reads.
fn save_mail() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    let folder = PathBuf::from(home).join("backups/infrastructure");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
    let mut date = Command::new("date");
    date.arg("+%Y-%m-%d_%H%M%S");
    let file = folder.join(format!("mailu-mail-{}.tar", output(date, "date")?.trim()));
    let out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file)?;
    let deploy = format!("deploy/{DOVECOT}");
    let status = kubectl("mailu", &["exec", &deploy, "-c", "dovecot", "--", "tar", "-C", "/mail", "-cf", "-", "."])
        .stdout(out)
        .status()?;
    let listed = Command::new("tar").arg("-tf").arg(&file).stdout(Stdio::null()).status()?;
    if !status.success() || !listed.success() {
        bail!("saving the mail volume to {} failed", file.display());
    }
    Ok(file)
}

fn wait() -> Result<bool> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(3600) {
        let state = output(
            kubectl("mailu", &["get", "job", NAME, "-o", "jsonpath={.status.succeeded}/{.status.failed}"]),
            "reading the job",
        )?;
        match state.split_once('/') {
            Some(("1", _)) => return Ok(true),
            Some((_, "1")) => return Ok(false),
            _ => sleep(Duration::from_secs(5)),
        }
    }
    bail!("the copy is still running after an hour: see kubectl -n mailu logs job/{NAME} --all-containers")
}

pub fn run(accounts: &Path, dry_run: bool) -> Result<()> {
    let wanted = read_accounts(accounts)?.accounts;
    let export = output(
        kubectl("mailu", &["exec", "deploy/mailu-mailu-admin", "-c", "admin", "--", "flask", "mailu", "config-export",
                           "-j", "user.email"]),
        "listing Mailu's accounts",
    )?;
    let copy = on_mailu(&export, &wanted)?;
    for account in wanted.iter().filter(|a| !copy.contains(a)) {
        println!("{account}: not on Mailu, nothing to copy");
    }
    let url = output(
        kubectl("mail", &["get", "deploy", "stalwart", "-o",
                          "jsonpath={.spec.template.spec.containers[0].env[?(@.name=='STALWART_PUBLIC_URL')].value}"]),
        "reading Stalwart's address",
    )?;
    let mut openssl = Command::new("openssl");
    openssl.args(["rand", "-base64", "32"]);
    let manifest = manifest(url.trim(), &copy, &secret("recovery_password")?, &output(openssl, "openssl rand")?);
    if dry_run {
        return apply(&manifest, &["--dry-run=server"]);
    }

    println!("mail volume saved to {}", save_mail()?.display());
    let remove = || output(kubectl("mailu", &["delete", "job,secret", NAME, "--ignore-not-found"]), "removing the job");
    remove()?;
    apply(&manifest, &[])?;
    println!("copying {} accounts", copy.len());
    let done = wait();
    for (name, _) in steps("") {
        if matches!(name, "preflight" | "copy" | "verify") {
            println!("\n== {name}");
            let logs = kubectl("mailu", &["logs", &format!("job/{NAME}"), "-c", name, "--tail=25"]).status();
            if !logs.is_ok_and(|s| s.success()) {
                println!("(did not run)");
            }
        }
    }
    if !matches!(done, Ok(true)) {
        // Left in place to look at; the next run replaces it.
        done?;
        bail!("a step failed: kubectl -n mailu logs job/{NAME} --all-containers");
    }
    remove()?;
    println!("\ncopied");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accounts_mailu_has_are_copied() {
        let wanted = vec!["a@kys.dog".to_string(), "new@kys.dog".to_string()];
        let export = "log line\n{\"user\":[{\"email\":\"a@kys.dog\"},{\"email\":\"other@kys.dog\"}]}";
        assert_eq!(on_mailu(export, &wanted).unwrap(), ["a@kys.dog"]);
    }

    #[test]
    fn passwords_stay_in_the_secret() {
        let manifest = manifest("https://x", &["a@kys.dog".to_string()], "s3cret", "k3y");
        assert!(!manifest["items"][1].to_string().contains("s3cret"));
        let spec = &manifest["items"][1]["spec"]["template"]["spec"];
        assert_eq!(spec["initContainers"].as_array().unwrap().len(), 9);
        assert_eq!(spec["containers"][0]["name"], "verify");
    }
}
