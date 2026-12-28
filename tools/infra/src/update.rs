//! `infra update`: update running NixOS guests one at a time, keeping the old system unless the new
//! one passes its health checks.
//!
//! The new system is first activated with `switch-to-configuration test`, which leaves the boot
//! default alone, while a timer on the guest puts the old system back. Only a guest that answers
//! over a new SSH connection with the same services, ports and containers gets the timer cancelled
//! and the new system made permanent. So a change that cuts SSH off undoes itself.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// Seconds for one ordinary command on a guest.
const SSH_TIMEOUT: u32 = 180;
/// Seconds for copying a closure or activating a system.
const SWITCH_TIMEOUT: u32 = 900;
/// How long the new system gets to look like the old one.
const HEALTH_WAIT: Duration = Duration::from_secs(300);

pub struct Options {
    pub tfvars: PathBuf,
    pub ssh_config: Option<PathBuf>,
    /// Put before a role name to get its SSH host alias (`lab-` in the lab).
    pub host_prefix: String,
    pub sudo_password: String,
    /// Your own account: no stored password, one root shell per guest.
    pub admin: bool,
    /// Reboot a guest whose kernel changed, and check it again.
    pub reboot: bool,
    /// Minutes before the guest returns to the old system by itself.
    pub rollback_minutes: u32,
}

/// What a guest is doing, as compared before and after an update.
#[derive(Debug, Default, PartialEq)]
pub struct Health {
    failed: BTreeSet<String>,
    running: BTreeSet<String>,
    /// Units the current system knows at all, so a renamed service is not reported as stopped.
    known: BTreeSet<String>,
    ports: BTreeSet<String>,
    containers: BTreeSet<String>,
}

const HEALTH_SCRIPT: &str = r#"
systemctl list-units --state=failed --plain --no-legend | awk '{print "failed "$1}'
# Only services something starts at boot: on-demand ones (nix-daemon) come and go by design.
systemctl list-units --type=service --state=running --plain --no-legend | awk '{print $1}' | while read -r unit; do
  [ -n "$(systemctl show --value -p WantedBy -p RequiredBy "$unit" | tr -d '\n')" ] && echo "running $unit"
done
systemctl list-units --type=service --all --plain --no-legend | awk '$2!="not-found"{print "known "$1}'
systemctl list-unit-files --type=service --no-legend | awk '{print "known "$1}'
ss -H -lntu | awk '{print "port "$1" "$5}'
if command -v docker >/dev/null; then docker ps --format 'container {{.Names}} {{.Status}}'; fi
"#;

impl Health {
    pub fn parse(text: &str) -> Health {
        let mut health = Health::default();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            match (words.next(), words.next()) {
                (Some("failed"), Some(unit)) => {
                    health.failed.insert(unit.to_string());
                }
                (Some("running"), Some(unit)) if !transient(unit) => {
                    health.running.insert(unit.to_string());
                }
                (Some("known"), Some(unit)) => {
                    health.known.insert(unit.to_string());
                }
                (Some("port"), Some(protocol)) => {
                    // Ports from 32768 up are picked at random and change on every start.
                    let address = words.next().and_then(|a| a.rsplit_once(':'));
                    let port = address.and_then(|(_, p)| p.parse::<u32>().ok());
                    // RPC helpers (rpc.statd on the NFS server) talk to themselves over a reserved
                    // port picked at every start.
                    let random_loopback = protocol == "udp"
                        && address.is_some_and(|(host, _)| host.starts_with("127."))
                        && port.is_some_and(|p| (512..1024).contains(&p));
                    if let Some(port) = port.filter(|p| *p < 32768 && !random_loopback) {
                        health.ports.insert(format!("{protocol}/{port}"));
                    }
                }
                // The runner's job containers come and go with their jobs.
                (Some("container"), Some(name)) if !name.starts_with("FORGEJO-ACTIONS-TASK-") => {
                    let status = words.collect::<Vec<_>>().join(" ");
                    let well = status.starts_with("Up") && !status.contains("unhealthy") && !status.contains("starting");
                    if well {
                        health.containers.insert(name.to_string());
                    }
                }
                _ => {}
            }
        }
        health
    }

    /// Everything that was fine `before` and is not now. Empty means healthy.
    pub fn problems(&self, before: &Health) -> Vec<String> {
        let mut problems = Vec::new();
        problems.extend(self.failed.difference(&before.failed).map(|u| format!("failed unit {u}")));
        problems.extend(
            before
                .running
                .difference(&self.running)
                .filter(|u| self.known.contains(*u))
                .map(|u| format!("service not running: {u}")),
        );
        problems.extend(before.ports.difference(&self.ports).map(|p| format!("no longer listening on {p}")));
        problems.extend(before.containers.difference(&self.containers).map(|c| format!("container not healthy: {c}")));
        problems
    }
}

/// Units that come and go with logins and with this tool itself, and jobs that finish by design
/// (authentik-identity applies the sign-in settings and exits; a failure still shows as failed).
fn transient(unit: &str) -> bool {
    ["user@", "run-", "infra-", "session-", "getty@", "serial-getty@", "sshd@", "authentik-identity."]
        .iter()
        .any(|p| unit.starts_with(p))
}

fn quote(script: &str) -> String {
    format!("'{}'", script.replace('\'', r"'\''"))
}

struct Guest<'a> {
    role: &'a str,
    options: &'a Options,
}

impl Guest<'_> {
    fn ssh(&self, timeout: u32) -> Command {
        let mut command = Command::new("timeout");
        if self.options.admin {
            // Lets ssh ask for a security key's PIN on the terminal.
            command.arg("--foreground");
        }
        command.arg(timeout.to_string()).arg("ssh");
        if let Some(config) = &self.options.ssh_config {
            command.arg("-F").arg(config);
        }
        command
            .args(["-o", if self.options.admin { "BatchMode=no" } else { "BatchMode=yes" }, "-o", "ConnectTimeout=20"])
            .arg(format!("{}{}", self.options.host_prefix, self.role));
        command
    }

    fn output(&self, remote: &str, input: &str, timeout: u32) -> Result<String> {
        let mut child = self
            .ssh(timeout)
            .arg(remote)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("start ssh")?;
        // A command that fails at once may close the pipe first: its own error matters more.
        let _ = child.stdin.take().context("no stdin")?.write_all(input.as_bytes());
        let output = child.wait_with_output().context("wait for ssh")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: Vec<_> = stderr.lines().rev().take(12).collect();
            bail!("{}: {} ({})", self.role, tail.into_iter().rev().collect::<Vec<_>>().join(" | "), output.status);
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn user(&self, script: &str, input: &str) -> Result<String> {
        self.output(&format!("bash -c {}", quote(script)), input, SSH_TIMEOUT)
    }

    fn root(&self, script: &str, timeout: u32) -> Result<String> {
        if self.options.admin {
            let alias = format!("{}{}", self.options.host_prefix, self.role);
            return crate::admin::root(&alias, || self.ssh(SWITCH_TIMEOUT), script, 0, &mut std::io::empty(), timeout);
        }
        // -k forces the prompt, so the password line is always consumed by sudo.
        let remote = format!("sudo -k -S -p '' bash -c {}", quote(script));
        self.output(&remote, &format!("{}\n", self.options.sudo_password), timeout)
    }

    fn health(&self) -> Result<Health> {
        Ok(Health::parse(&self.root(HEALTH_SCRIPT, SSH_TIMEOUT)?))
    }

    /// Poll until the guest looks as it did `before`; the error lists what still differs.
    fn wait_healthy(&self, before: &Health) -> Result<()> {
        let started = Instant::now();
        let mut good = 0;
        let mut last_failure = None;
        loop {
            let problems = match self.health() {
                Ok(now) => now.problems(before),
                Err(error) => vec![format!("unreachable: {error:#}")],
            };
            // Two good readings in a row: a service that starts and then dies is not healthy.
            good = if problems.is_empty() { good + 1 } else { 0 };
            if good >= 2 {
                return Ok(());
            }
            if !problems.is_empty() {
                last_failure = Some(problems.join("; "));
            }
            if started.elapsed() > HEALTH_WAIT {
                if good == 1 {
                    bail!(
                        "only one consecutive healthy reading before the deadline; last failure: {}",
                        last_failure.as_deref().unwrap_or("none")
                    );
                }
                bail!("{}", last_failure.as_deref().unwrap_or("no healthy reading before the deadline"));
            }
            sleep(Duration::from_secs(15));
        }
    }

    /// Send the store paths the guest does not have yet.
    fn copy(&self, system: &str) -> Result<()> {
        let closure = Command::new("nix-store").args(["-qR", system]).output().context("list the closure")?;
        if !closure.status.success() {
            bail!("nix-store -qR {system} failed");
        }
        let closure = String::from_utf8_lossy(&closure.stdout).into_owned();
        let missing = self.user("xargs nix-store --check-validity --print-invalid", &closure)?;
        let missing: BTreeSet<&str> = missing.lines().collect();
        // Keeps the closure's dependency order, which the import relies on.
        let ordered: Vec<&str> = closure.lines().filter(|p| missing.contains(p)).collect();
        println!("{}: copying {} new store paths", self.role, ordered.len());
        if ordered.is_empty() {
            return Ok(());
        }
        let mut export = Command::new("nix-store").arg("--export").args(&ordered).stdout(Stdio::piped()).spawn().context("start export")?;
        if self.options.admin {
            // The root shell needs the size up front.
            let mut file = tempfile::tempfile().context("temporary file for the store paths")?;
            let length = std::io::copy(&mut export.stdout.take().context("no stdout")?, &mut file).context("export store paths")?;
            if !export.wait()?.success() {
                bail!("exporting the store paths for {} failed", self.role);
            }
            std::io::Seek::rewind(&mut file)?;
            let alias = format!("{}{}", self.options.host_prefix, self.role);
            crate::admin::root(&alias, || self.ssh(SWITCH_TIMEOUT), "nix-store --import >/dev/null", length, &mut file, SWITCH_TIMEOUT)?;
            return Ok(());
        }
        let mut import = self
            .ssh(SWITCH_TIMEOUT)
            .arg("sudo -k -S -p '' nix-store --import")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .context("start import")?;
        let mut sink = import.stdin.take().context("no stdin")?;
        writeln!(sink, "{}", self.options.sudo_password)?;
        std::io::copy(&mut export.stdout.take().context("no stdout")?, &mut sink).context("send store paths")?;
        drop(sink);
        let (exported, imported) = (export.wait()?, import.wait()?);
        if !exported.success() || !imported.success() {
            bail!("copying store paths to {} failed (export {exported}, import {imported})", self.role);
        }
        Ok(())
    }

    /// Run `system`'s switch-to-configuration in its own unit, so a dropped connection cannot stop it.
    fn activate(&self, system: &str, action: &str) -> Result<String> {
        let script = format!(
            "systemctl reset-failed infra-switch.service 2>/dev/null; \
             systemd-run --wait --collect --quiet --unit=infra-switch \
             --property=StandardOutput=truncate:/var/log/infra-switch.log --property=StandardError=append:/var/log/infra-switch.log \
             {system}/bin/switch-to-configuration {action}; status=$?; tail -n 25 /var/log/infra-switch.log; echo \"exit $status\""
        );
        self.root(&script, SWITCH_TIMEOUT)
    }

    /// Make `system` what the guest boots.
    fn keep(&self, system: &str) -> Result<()> {
        self.root(&format!("nix-env -p /nix/var/nix/profiles/system --set {system}"), SSH_TIMEOUT)?;
        let log = self.activate(system, "boot")?;
        if !log.trim_end().ends_with("exit 0") {
            bail!("{}: could not set the boot entry: {log}", self.role);
        }
        Ok(())
    }

    fn disarm(&self) -> Result<()> {
        self.root("systemctl stop infra-rollback.timer", SSH_TIMEOUT).map(|_| ())
    }

    fn kernel_changed(&self) -> Result<bool> {
        let out = self.user(
            "for f in kernel initrd kernel-modules; do [ \"$(readlink -f /run/booted-system/$f)\" = \"$(readlink -f /run/current-system/$f)\" ] || echo $f; done",
            "",
        )?;
        Ok(!out.trim().is_empty())
    }

    fn reboot(&self) -> Result<()> {
        let id = "cat /proc/sys/kernel/random/boot_id";
        let before = self.user(id, "")?;
        self.root("systemd-run --on-active=2 systemctl reboot", SSH_TIMEOUT)?;
        for _ in 0..60 {
            sleep(Duration::from_secs(10));
            if self.user(id, "").is_ok_and(|now| now != before) {
                return Ok(());
            }
        }
        bail!(
            "{} did not come back within 10 minutes of rebooting. Open its console in Proxmox and pick the previous generation in the boot menu",
            self.role
        )
    }

    fn update(&self, system: &str) -> Result<()> {
        let role = self.role;
        let old = self.user("readlink -f /run/current-system", "")?.trim().to_string();
        if !old.starts_with("/nix/store/") {
            bail!("{role}: cannot read the running system");
        }
        if old == system {
            println!("{role}: already up to date");
            return self.finish(&old);
        }
        let before = self.health()?;
        if !before.failed.is_empty() {
            println!("{role}: already failing before the update: {:?}", before.failed);
        }
        self.copy(system)?;

        let minutes = self.options.rollback_minutes;
        self.root(
            &format!(
                "systemctl stop infra-rollback.timer 2>/dev/null; systemctl reset-failed infra-rollback.service 2>/dev/null; \
                 systemd-run --quiet --unit=infra-rollback --on-active={minutes}min {old}/bin/switch-to-configuration test"
            ),
            SSH_TIMEOUT,
        )?;
        println!("{role}: activating (the guest restores itself in {minutes} minutes unless confirmed)");
        let log = self.activate(system, "test");
        let checked = self.wait_healthy(&before);
        // A refused switch changes nothing, so it would pass the health check: look at the result.
        let applied = self.user("readlink -f /run/current-system", "").is_ok_and(|now| now.trim() == system);
        if let Err(problem) = checked.and_then(|()| {
            if applied {
                Ok(())
            } else {
                Err(anyhow::anyhow!("the new system was not activated"))
            }
        }) {
            let log = log.unwrap_or_else(|e| format!("{e:#}"));
            println!("{role}: restoring the previous system");
            let restored = self.activate(&old, "test").and_then(|_| self.wait_healthy(&before));
            let _ = self.disarm();
            let outcome = match restored {
                Ok(()) => "the previous system is back and healthy".to_string(),
                Err(error) => format!("the previous system did not come back cleanly: {error:#}. Check it now"),
            };
            bail!("{role}: update rejected: {problem:#}. {outcome}.\nActivation log:\n{log}");
        }
        // The profile is set before the timer goes: if this fails, the timer still restores.
        self.keep(system)?;
        self.disarm()?;
        println!("{role}: updated");
        self.finish(&old)
    }

    /// Reboot when the running kernel is not the new one, going back if the reboot breaks something.
    fn finish(&self, old: &str) -> Result<()> {
        let role = self.role;
        if !self.kernel_changed()? {
            return Ok(());
        }
        if !self.options.reboot {
            println!("{role}: a new kernel is installed; reboot to use it (or run with --reboot)");
            return Ok(());
        }
        let before = self.health()?;
        println!("{role}: rebooting into the new kernel");
        self.reboot()?;
        if let Err(problem) = self.wait_healthy(&before) {
            let current = self.user("readlink -f /run/current-system", "")?;
            if current.trim() == old {
                bail!("{role}: unhealthy after reboot: {problem:#}");
            }
            eprintln!("{role}: unhealthy after reboot: {problem:#}");
            eprintln!("{role}: going back to the previous system");
            self.keep(old)?;
            self.reboot()?;
            bail!("{role}: update rejected after reboot: {problem:#}");
        }
        println!("{role}: healthy after reboot");
        Ok(())
    }
}

fn build(snapshot: &Path, role: &str) -> Result<String> {
    println!("{role}: building");
    let output = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes", "build", "--print-out-paths", "--no-link", "--no-write-lock-file"])
        .arg(format!("path:{}#nixosConfigurations.\"{role}\".config.system.build.toplevel", snapshot.display()))
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("start nix build")?;
    let system = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || !system.starts_with("/nix/store/") || system.contains(char::is_whitespace) {
        bail!("the build of {role} failed");
    }
    Ok(system)
}

/// Update `roles` in the order given, stopping at the first one that does not come out healthy.
pub fn run(roles: &[String], options: &Options) -> Result<()> {
    let snapshot = crate::config::export(&options.tfvars, false)?;
    // Everything is built before anything is touched.
    let systems = roles.iter().map(|role| build(&snapshot, role)).collect::<Result<Vec<_>>>()?;
    for (role, system) in roles.iter().zip(&systems) {
        Guest { role, options }.update(system)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "running sshd.service\nrunning dbus.service\nrunning run-r1.service\nknown sshd.service\nknown dbus.service\n\
        port tcp 0.0.0.0:22\nport udp [::]:41234\ncontainer web Up 3 hours (healthy)\n";

    #[test]
    fn same_state_is_healthy() {
        let before = Health::parse(BEFORE);
        assert!(Health::parse(BEFORE).problems(&before).is_empty());
    }

    #[test]
    fn a_reserved_loopback_udp_port_may_move() {
        let before = Health::parse("port udp 127.0.0.1:895\nport udp 0.0.0.0:111\n");
        assert_eq!(Health::parse("port udp 127.0.0.1:899\n").problems(&before), vec!["no longer listening on udp/111"]);
    }

    #[test]
    fn a_finished_job_is_not_a_stopped_service() {
        let before = Health::parse("running authentik-identity.service\nknown authentik-identity.service\n");
        assert!(Health::parse("known authentik-identity.service\n").problems(&before).is_empty());
        let failed = Health::parse("failed authentik-identity.service\n");
        assert_eq!(failed.problems(&before), vec!["failed unit authentik-identity.service"]);
    }

    #[test]
    fn reports_what_stopped() {
        let before = Health::parse(BEFORE);
        let after = Health::parse(
            "failed web.service\nrunning dbus.service\nknown sshd.service\nknown dbus.service\ncontainer web Up 2 seconds (health: starting)\n",
        );
        assert_eq!(
            after.problems(&before),
            vec![
                "failed unit web.service",
                "service not running: sshd.service",
                "no longer listening on tcp/22",
                "container not healthy: web",
            ]
        );
    }

    #[test]
    fn a_renamed_service_and_a_random_port_are_not_problems() {
        let before = Health::parse(BEFORE);
        let after = Health::parse(
            "running sshd.service\nrunning dbus-broker.service\nknown sshd.service\nport tcp *:22\ncontainer web Up 1 minute\n",
        );
        assert!(after.problems(&before).is_empty());
    }

    #[test]
    fn a_job_that_ended_is_not_a_problem() {
        let before = Health::parse("container FORGEJO-ACTIONS-TASK-1_WORKFLOW-a_JOB-renovate Up 1 minute\n");
        assert!(Health::parse("").problems(&before).is_empty());
    }

    #[test]
    fn a_failure_from_before_is_not_blamed_on_the_update() {
        let before = Health::parse("failed old.service\n");
        assert!(Health::parse("failed old.service\n").problems(&before).is_empty());
    }
}
