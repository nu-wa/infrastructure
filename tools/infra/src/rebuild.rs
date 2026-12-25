//! `infra lab-rebuild`: the whole lab from an empty disk, one `STEP <name>` line per stage.
//!
//! The PC installs and bootstraps Proxmox and creates the router and workstation; the workstation
//! then creates and sets up everything else. Follow a run with `infra job wait <log>`: a failed
//! step prints `Error: ...` and `exit=1`, a finished run prints `exit=0`. A failed run continues
//! with `--from <step>`.
//!
//! Steps that need root on this PC (the WireGuard tunnel, the low-port setting, the NetBird client
//! of the real-device test) read the password from the environment variable `LAB_SUDO_PASSWORD`
//! for that one `sudo` call. Nothing is written to disk.

use crate::config::repo_root;
use crate::labconfig::{read_provision, write_provision};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const FIRST_ROLES: [&str; 2] = ["router", "workstation"];
const OTHER_ROLES: [&str; 7] = ["caddy", "database", "authentik", "netbird", "forgejo", "garage", "harbor"];
const SERVICE_ROLES: [&str; 7] = ["caddy", "database", "authentik", "netbird", "forgejo", "garage", "harbor"];
const NEW_ROLES: [&str; 3] = ["forgejo", "garage", "harbor"];
const WAIT_LIMIT: Duration = Duration::from_secs(8 * 60);
/// Concurrent image builds. Each build boots a small VM; three fit in the PC's memory.
const IMAGE_JOBS: usize = 3;

enum Run {
    /// This binary on the PC with these arguments.
    Pc(Vec<String>),
    /// This binary on the workstation with these arguments.
    Workstation(Vec<String>),
    Code(fn() -> Result<()>),
}

struct Step {
    name: String,
    run: Run,
    /// After a failure, reset guests that do not answer and try once more.
    retry: bool,
}

impl Step {
    fn retrying(mut self) -> Self {
        self.retry = true;
        self
    }
}

fn pc(name: &str, args: &str) -> Step {
    Step { name: name.to_string(), run: Run::Pc(args.split_whitespace().map(str::to_string).collect()), retry: false }
}

fn ws(name: &str, args: &str) -> Step {
    Step { name: name.to_string(), run: Run::Workstation(args.split_whitespace().map(str::to_string).collect()), retry: false }
}

fn code(name: &str, function: fn() -> Result<()>) -> Step {
    Step { name: name.to_string(), run: Run::Code(function), retry: false }
}

fn steps() -> Vec<Step> {
    let mut all = vec![
        code("wipe", wipe),
        code("low-ports", low_ports),
        pc("check", "lab check"),
    ];
    // Lab: the PC builds every image first, while nothing else is running, then starts everything.
    // Images build in parallel (IMAGE_JOBS at a time); each role is selected after all are built.
    all.push(code("images", build_images));
    for role in FIRST_ROLES.iter().chain(OTHER_ROLES.iter()) {
        all.push(pc(&format!("select-{role}"), &format!("lab select {role}")));
    }
    all.extend([
        pc("create-proxmox", "lab-vm create"),
        pc("bootstrap-proxmox", "lab-vm bootstrap"),
        code("copy-cli-to-host-bundle", copy_cli),
        pc("host-network", "lab-vm host-network"),
        code("recovery-tunnel", tunnel),
        pc("host-health", "lab-vm health"),
        pc("host-firewall", "lab-vm host-firewall"),
    ]);
    // The PC deploys all eight guests in one apply; the workstation only has to exist.
    all.push(pc("plan", "plan --lab"));
    all.push(pc("apply", "apply --lab").retrying());
    all.push(pc("access", "lab access"));
    all.push(code("wait-guests", wait_guests));
    all.push(code("recovery-test", recovery_test));
    all.push(pc("secrets", "lab-apps secrets"));
    all.push(code("app-services", app_services));
    for (name, args) in [
        ("authentik", "lab-apps authentik"),
        ("switch-caddy", "lab-apps switch caddy"),
        ("trust-ca", "lab-apps trust-ca"),
        ("netbird", "lab-apps netbird"),
        ("link", "lab-apps link"),
        ("verify", "lab-apps verify"),
        ("directory", "lab-apps directory"),
        ("talos", "lab-apps talos"),
        ("sudo-test-workstation", "lab-apps sudo-test workstation"),
    ] {
        all.push(pc(name, args));
    }
    for role in ["caddy", "workstation"].into_iter().chain(NEW_ROLES) {
        all.push(pc(&format!("enroll-{role}"), &format!("lab-apps enroll {role}")));
    }
    for role in NEW_ROLES {
        all.push(pc(&format!("login-{role}"), &format!("lab-apps login {role}")));
        all.push(pc(&format!("sudo-test-{role}"), &format!("lab-apps sudo-test {role}")));
    }
    all.push(pc("ssh-and-offboarding-test", "lab-apps ssh-test"));
    all.push(pc("access-matrix", "lab-apps access-matrix"));
    all.push(pc("wsl-setup", "lab-apps wsl-setup"));
    all.push(code("wsl-client-start", wsl_start));
    for role in ["workstation", "forgejo", "garage", "harbor"] {
        all.push(pc(&format!("wsl-test-{role}"), &format!("lab-apps wsl-test --keep --target {role}")));
    }
    all.push(code("wsl-client-stop", wsl_stop));
    all
}

pub fn run(from: Option<String>, list: bool) -> Result<()> {
    let all = steps();
    if list {
        for step in &all {
            println!("{}", step.name);
        }
        return Ok(());
    }
    let start = match &from {
        Some(name) => all.iter().position(|s| &s.name == name).with_context(|| format!("no step named {name}; `infra lab-rebuild --list` shows them"))?,
        None => 0,
    };
    crate::labconfig::render_default()?;
    crate::apps::ensure_lab_secrets()?;
    for step in &all[start..] {
        println!("STEP {}", step.name);
        std::io::stdout().flush().ok();
        let mut result = execute(step);
        if let (Err(first), true) = (&result, step.retry) {
            println!("step {} failed ({first:#}); resetting guests that do not answer, then trying once more", step.name);
            if let Err(error) = reset_silent_guests() {
                println!("could not reset guests: {error:#}");
            }
            // The saved plan no longer matches the state: plan again before applying.
            let replan = match &step.run {
                Run::Pc(_) => Some(Step { name: format!("{} (plan again)", step.name), run: Run::Pc(vec!["plan".into(), "--lab".into()]), retry: false }),
                Run::Workstation(_) => Some(Step { name: format!("{} (plan again)", step.name), run: Run::Workstation(vec!["plan".into(), "--lab".into()]), retry: false }),
                Run::Code(_) => None,
            };
            result = match replan {
                Some(plan) => execute(&plan).and_then(|_| execute(step)),
                None => execute(step),
            };
        }
        // host-network restarts sshd, which can reset the connection that is running it. The handoff installs tools on the workstation from the internet (mise, rustup, GitHub):
        // one dropped download fails it, and running it again is safe.
        if let (Err(first), true) = (&result, (step.name.starts_with("handoff") || step.name == "host-network")) {
            println!("step {} failed ({first:#}); waiting 30 s, then trying once more", step.name);
            std::thread::sleep(Duration::from_secs(30));
            result = execute(step);
        }
        if let Err(error) = result {
            println!("Error: step {} failed: {error:#}", step.name);
            println!("exit=1");
            bail!("step {} failed", step.name);
        }
    }
    println!("exit=0");
    Ok(())
}

fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var("HOME").context("HOME is not set")?))
}

/// The settings every lab command needs, and none of the secrets it must not pass on.
fn lab_env(command: &mut Command) -> Result<()> {
    command
        .current_dir(repo_root())
        .env("PROXMOX_LAB_SSH_PORT", "2223")
        .env("PROXMOX_LAB_API_PORT", "8007")
        .env("PROXMOX_VE_INSECURE", "true")
        .env("INFRA_BUILD_LOCAL", "1")
        .env("TF_CLI_ARGS_apply", "-parallelism=2")
        .env("SOPS_AGE_KEY_FILE", home()?.join(".config/proxmox-lab/lab-only-age-key.txt"))
        .env_remove("PROXMOX_VE_API_TOKEN")
        .env_remove("LAB_SUDO_PASSWORD");
    Ok(())
}

fn finish(status: std::process::ExitStatus, what: &str) -> Result<()> {
    if !status.success() {
        bail!("{what} ended with {status}");
    }
    Ok(())
}

fn execute(step: &Step) -> Result<()> {
    match &step.run {
        Run::Pc(args) => {
            let mut command = Command::new(std::env::current_exe()?);
            command.args(args);
            lab_env(&mut command)?;
            finish(command.status()?, &args.join(" "))
        }
        Run::Workstation(args) => {
            let remote = format!(
                "cd ~/dev/infrastructure && export PATH=$HOME/.local/share/mise/shims:$PATH SOPS_AGE_KEY_FILE=$HOME/.config/proxmox-lab/lab-only-age-key.txt PROXMOX_VE_INSECURE=true TF_CLI_ARGS_apply=-parallelism=4 MISE_QUIET=1 && unset PROXMOX_VE_API_TOKEN && tools/infra/target/release/infra {}",
                args.join(" ")
            );
            let mut command = ssh(&["-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=40"])?;
            command.arg("lab-workstation").arg(remote);
            finish(command.status()?, &format!("on the workstation: {}", args.join(" ")))
        }
        Run::Code(function) => function(),
    }
}

fn ssh(extra: &[&str]) -> Result<Command> {
    let mut command = Command::new("ssh");
    command.arg("-F").arg(repo_root().join(".cache/lab/ssh_config")).args(["-o", "BatchMode=yes"]).args(extra);
    lab_env(&mut command)?;
    Ok(command)
}

/// Run a script as root on this PC. The password comes from `LAB_SUDO_PASSWORD` (or the account has passwordless sudo).
fn sudo(script: &str) -> Result<()> {
    let password = std::env::var("LAB_SUDO_PASSWORD").ok();
    let mut command = Command::new("sudo");
    if password.is_some() {
        command.args(["-S", "-p", ""]);
    } else {
        command.arg("-n");
    }
    let mut child = command.args(["bash", "-c", script]).stdin(Stdio::piped()).spawn().context("starting sudo")?;
    if let (Some(mut stdin), Some(password)) = (child.stdin.take(), password) {
        writeln!(stdin, "{password}")?;
    }
    finish(child.wait()?, "sudo")
}

/// Build every role that is not selected yet, IMAGE_JOBS at a time. Output goes to
/// `.cache/lab/images/<role>.log`; a failed build is reported with the tail of that log.
fn build_images() -> Result<()> {
    let provision = read_provision()?;
    let selected: Vec<String> = provision["nixos"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    let roles: Vec<&str> = FIRST_ROLES
        .iter()
        .chain(OTHER_ROLES.iter())
        .copied()
        .filter(|role| !selected.iter().any(|s| s == role))
        .collect();
    let logs = repo_root().join(".cache/lab/images");
    std::fs::create_dir_all(&logs)?;
    let exe = std::env::current_exe()?;
    let started = Instant::now();
    let mut failed: Vec<String> = Vec::new();
    for batch in roles.chunks(IMAGE_JOBS) {
        let mut children = Vec::new();
        for role in batch {
            let log = std::fs::File::create(logs.join(format!("{role}.log")))?;
            let child = Command::new(&exe).args(["lab", "image", role]).stdout(log.try_clone()?).stderr(log).spawn()?;
            println!("image {role}: started");
            children.push((*role, child));
        }
        for (role, mut child) in children {
            let status = child.wait()?;
            let elapsed = started.elapsed().as_secs();
            if status.success() {
                println!("image {role}: built ({elapsed}s into the run)");
            } else {
                println!("image {role}: FAILED, see .cache/lab/images/{role}.log");
                failed.push(role.to_string());
            }
        }
    }
    if !failed.is_empty() {
        bail!("image builds failed: {}", failed.join(", "));
    }
    Ok(())
}

/// Start the Forgejo, Garage and Harbor applications (lab only; see proxmox/lab/apps/).
fn app_services() -> Result<()> {
    let status = Command::new("bash")
        .arg(repo_root().join("proxmox/lab/apps/setup.sh"))
        .current_dir(repo_root())
        .status()
        .context("starting proxmox/lab/apps/setup.sh")?;
    if !status.success() {
        bail!("app services failed; see the lines above for the guest and step");
    }
    Ok(())
}

fn wipe() -> Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["lab-vm", "reset", "--yes"]);
    lab_env(&mut command)?;
    finish(command.status()?, "lab-vm reset")?;
    // The old state describes guests that no longer exist; so do the image selections.
    let state = repo_root().join("proxmox/terraform.tfstate.d/lab");
    if state.exists() {
        std::fs::remove_dir_all(&state).with_context(|| format!("deleting {}", state.display()))?;
        println!("deleted {}", state.display());
    }
    let cluster = repo_root().join(".cache/lab/talos-cluster");
    if cluster.exists() {
        std::fs::remove_dir_all(&cluster).with_context(|| format!("deleting {}", cluster.display()))?;
    }
    let mut provision = read_provision()?;
    provision["nixos"] = json!({});
    write_provision(&provision)?;
    println!("cleared the image selections in lab.yaml");
    crate::apps::reset_lab_secrets()?;
    Ok(())
}

fn low_ports() -> Result<()> {
    let limit: u32 = std::fs::read_to_string("/proc/sys/net/ipv4/ip_unprivileged_port_start")?.trim().parse().unwrap_or(1024);
    if limit <= 80 {
        println!("ports from {limit} up are open to normal programs: ok");
        return Ok(());
    }
    sudo("sysctl -w net.ipv4.ip_unprivileged_port_start=80")
}

fn copy_cli() -> Result<()> {
    let target = repo_root().join(".cache/lab/host-bundle/infra");
    std::fs::copy(std::env::current_exe()?, &target).with_context(|| format!("copying the CLI to {}", target.display()))?;
    Ok(())
}

fn tunnel() -> Result<()> {
    let config = home()?.join(".config/proxmox-lab/recovery-client.conf");
    let config = config.display();
    sudo(&format!("wg-quick down {config} 2>/dev/null; wg-quick up {config}"))?;
    let limit = Instant::now();
    while limit.elapsed() < Duration::from_secs(120) {
        if ssh(&["-o", "ConnectTimeout=8"])?.args(["lab-pve-recovery", "true"]).stderr(Stdio::null()).status()?.success() {
            println!("the recovery tunnel carries SSH to the Proxmox host");
            return Ok(());
        }
        sleep(Duration::from_secs(5));
    }
    bail!("the recovery tunnel is up but the Proxmox host does not answer over it")
}

fn answers(alias: &str) -> bool {
    ssh(&["-o", "ConnectTimeout=8"]).and_then(|mut c| Ok(c.args([alias, "true"]).stdout(Stdio::null()).stderr(Stdio::null()).status()?.success())).unwrap_or(false)
}

fn wait_for(aliases: &[String]) -> Result<()> {
    let start = Instant::now();
    loop {
        let missing: Vec<&String> = aliases.iter().filter(|a| !answers(a)).collect();
        if missing.is_empty() {
            println!("all answer over SSH: {}", aliases.join(", "));
            return Ok(());
        }
        if start.elapsed() > WAIT_LIMIT {
            bail!("no SSH answer within {} s from: {}", WAIT_LIMIT.as_secs(), missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "));
        }
        sleep(Duration::from_secs(10));
    }
}

fn wait_workstation() -> Result<()> {
    wait_for(&["lab-workstation".to_string()])
}

fn wait_guests() -> Result<()> {
    let aliases: Vec<String> = FIRST_ROLES.iter().chain(SERVICE_ROLES.iter()).map(|r| format!("lab-{r}")).collect();
    wait_for(&aliases)
}

/// Every guest must be reachable the way production recovery works: PC, WireGuard, Proxmox,
/// router, guest, with the recovery key and the local recovery password for sudo.
fn recovery_test() -> Result<()> {
    let password = std::fs::read_to_string(home()?.join(".config/proxmox-lab/recovery-password"))?;
    let mut failed = Vec::new();
    let all: Vec<&str> = std::iter::once("pve-recovery").chain(FIRST_ROLES).chain(SERVICE_ROLES).collect();
    for role in all {
        let alias = format!("lab-{role}");
        let mut command = ssh(&["-o", "ConnectTimeout=15"])?;
        if role != "pve-recovery" && role != "router" {
            command.args(["-o", "ProxyJump=lab-router"]);
        }
        let remote = if role == "pve-recovery" { "id -un" } else { "sudo -k -S -p '' id -un" };
        let mut child = command.args([&alias, remote]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        child.stdin.take().context("no stdin")?.write_all(password.as_bytes())?;
        let output = child.wait_with_output()?;
        let seen = String::from_utf8_lossy(&output.stdout);
        let ok = seen.lines().last().is_some_and(|l| l.trim() == "root");
        println!("recovery access to {role}: {}", if ok { "ok, root" } else { "FAILED" });
        if !ok {
            failed.push(role);
        }
    }
    if !failed.is_empty() {
        bail!("recovery access failed for: {}", failed.join(", "));
    }
    Ok(())
}

fn wsl_start() -> Result<()> {
    sudo(&format!("bash {}", repo_root().join(".cache/lab/nb-wsl/up.sh").display()))
}

fn wsl_stop() -> Result<()> {
    sudo(&format!("bash {}", repo_root().join(".cache/lab/nb-wsl/down.sh").display()))
}

/// A guest's very first boot in the nested lab sometimes hangs (seen: stuck in the firmware, or a
/// kernel fault while unpacking the initramfs). A reset fixes it, so find the running guests whose
/// agent does not answer and reset those.
fn reset_silent_guests() -> Result<()> {
    let script = "for v in $(qm list | awk 'NR>1 && $3==\"running\" {print $1}'); do qm agent $v ping >/dev/null 2>&1 || { echo \"resetting guest $v: its agent does not answer\"; qm reset $v; }; done; sleep 120";
    finish(ssh(&[])?.args(["lab-pve-recovery", script]).status()?, "resetting silent guests")
}

/// `link` and `enroll` ran on the workstation and stored a new NetBird API token there; the PC's
/// real-device test needs the same file. (Lab data, encrypted with the lab key.)
fn pull_netbird_secrets() -> Result<()> {
    let relative = "proxmox/lab/secrets/netbird.sops.yaml";
    let output = ssh(&[])?.args(["lab-workstation", &format!("cat ~/dev/infrastructure/{relative}")]).output()?;
    if !output.status.success() || output.stdout.is_empty() {
        bail!("could not read {relative} from the workstation");
    }
    let local = repo_root().join(relative);
    if std::fs::read(&local).ok().as_deref() != Some(output.stdout.as_slice()) {
        std::fs::write(&local, &output.stdout)?;
        println!("copied {relative} from the workstation");
    }
    Ok(())
}
