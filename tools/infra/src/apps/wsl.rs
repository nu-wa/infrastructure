use super::*;

pub(super) const WSL_DIR: &str = "/var/lib/netbird-lab";
pub(super) const WSL_SOCKET: &str = "/var/run/netbird-lab.sock";
pub(super) const WSL_ADDRESS: &str = "127.0.0.3";

pub(super) fn wsl_files() -> PathBuf {
    repo_root().join(".cache/lab/nb-wsl")
}

/// The same client version the lab VMs run, built by Nix from the repository's pinned nixpkgs.
pub(super) fn wsl_client() -> Result<PathBuf> {
    let output = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes", "build", "path:proxmox#nixosConfigurations.workstation.pkgs.netbird", "--no-link", "--print-out-paths"])
        .current_dir(repo_root())
        .output()
        .context("running nix")?;
    if !output.status.success() {
        bail!("building the NetBird client failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let out = String::from_utf8_lossy(&output.stdout);
    let path = out.lines().next().context("nix printed no path")?;
    Ok(Path::new(path).join("bin/netbird"))
}

/// Write the two scripts that need root and print how to run them. The client daemon runs
/// as root (it creates a network device); everything else in the test runs as you.
pub fn wsl_setup() -> Result<()> {
    let (up, down) = write_wsl_scripts()?;
    println!("Written. In your own terminal run (adds a hosts line, starts the client daemon as root):");
    println!("  sudo bash {}", up.display());
    println!("Afterwards run `infra lab-apps wsl-test`. To undo everything:");
    println!("  sudo bash {}", down.display());
    Ok(())
}

pub(super) fn write_wsl_scripts() -> Result<(PathBuf, PathBuf)> {
    let config = configuration()?;
    let authority = text(&config["lab"]["tls_ca_certificate"], "lab.tls_ca_certificate")?;
    let netbird = text(&config["netbird"]["hostname"], "netbird.hostname")?;
    let authentik = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let dir = wsl_files();
    fs::create_dir_all(&dir)?;
    let system = fs::read_to_string("/etc/ssl/certs/ca-certificates.crt").context("reading the system CA bundle")?;
    let bundle = dir.join("ca-bundle.pem");
    fs::write(&bundle, format!("{system}\n{authority}\n"))?;
    let client = wsl_client()?;
    let up = format!(
        "set -eu\n\
         grep -q '# lab-wsl-peer' /etc/hosts || echo '{WSL_ADDRESS} {netbird} {authentik} # lab-wsl-peer' >> /etc/hosts\n\
         mkdir -p {WSL_DIR}\n\
         if [ -s {WSL_DIR}/pid ] && kill -0 \"$(cat {WSL_DIR}/pid)\" 2>/dev/null; then echo 'already running'; else\n\
           NB_DISABLE_EBPF_WG_PROXY=true SSL_CERT_FILE={bundle} setsid nohup {client} service run --config {WSL_DIR}/config.json --log-file {WSL_DIR}/client.log --daemon-addr unix://{WSL_SOCKET} >/dev/null 2>&1 &\n\
           echo $! > {WSL_DIR}/pid\n\
         fi\n\
         for i in $(seq 20); do [ -S {WSL_SOCKET} ] && break; sleep 1; done\n\
         [ -S {WSL_SOCKET} ] || {{ echo 'the client daemon did not start; see {WSL_DIR}/client.log'; exit 1; }}\n\
         chmod 666 {WSL_SOCKET}\n\
         echo 'NetBird client daemon is running'\n",
        bundle = bundle.display(),
        client = client.display(),
    );
    let down = format!(
        "set -u\n\
         [ -s {WSL_DIR}/pid ] && kill \"$(cat {WSL_DIR}/pid)\" 2>/dev/null || true\n\
         sleep 1\n\
         sed -i '/# lab-wsl-peer/d' /etc/hosts\n\
         rm -rf {WSL_DIR} {WSL_SOCKET}\n\
         echo 'NetBird client daemon stopped and its files and hosts lines removed'\n"
    );
    fs::write(dir.join("up.sh"), up)?;
    fs::write(dir.join("down.sh"), down)?;
    Ok((dir.join("up.sh"), dir.join("down.sh")))
}

/// Run one of the root scripts with `sudo`, on the caller's terminal so the password prompt works.
pub(super) fn sudo_script(script: &Path) -> Result<()> {
    let status = Command::new("sudo").arg("bash").arg(script).status().context("running sudo")?;
    if !status.success() {
        bail!("sudo bash {} failed ({status})", script.display());
    }
    Ok(())
}

pub(super) fn first_login_url(log: &Path) -> Option<String> {
    let text = fs::read_to_string(log).ok()?;
    text.split_whitespace()
        .find(|word| word.starts_with("https://") && word.contains("user_code="))
        .map(|word| word.trim_end_matches(|c: char| !c.is_ascii_alphanumeric()).to_string())
}

/// Start a client command in the background, wait for its login link, complete the login as the
/// lab test user, and return what the command printed once it ends.
pub(super) fn client_with_login(client: &Path, args: &[&str], name: &str, sign_in: &dyn Fn(&str) -> Result<()>, limit: u64) -> Result<String> {
    client_run(client, args, name, sign_in, limit, None)
}

/// Like `client_with_login`, but also sends a line to the command's standard input. The line is
/// made only after the sign-in has finished, so a one-time code in it is still fresh.
pub(super) fn client_with_input(client: &Path, args: &[&str], name: &str, sign_in: &dyn Fn(&str) -> Result<()>, limit: u64, input: &dyn Fn() -> Result<String>) -> Result<String> {
    client_run(client, args, name, sign_in, limit, Some(input))
}

pub(super) fn client_run(client: &Path, args: &[&str], name: &str, sign_in: &dyn Fn(&str) -> Result<()>, limit: u64, input: Option<&dyn Fn() -> Result<String>>) -> Result<String> {
    let log = wsl_files().join(format!("{name}.log"));
    let file = fs::File::create(&log)?;
    // `netbird ssh` parses its own flags and ignores --daemon-addr; the variable works for every command.
    let mut child = Command::new(client)
        .env("NB_DAEMON_ADDR", format!("unix://{WSL_SOCKET}"))
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(file.try_clone()?)
        .stderr(file)
        .spawn()
        .with_context(|| format!("starting {name}"))?;
    let started = std::time::Instant::now();
    let mut signed_in = false;
    let mut pending = child.stdin.take();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if !signed_in {
            if let Some(url) = first_login_url(&log) {
                signed_in = true;
                sign_in(&url)?;
            }
        }
        if signed_in && pending.is_some() && fs::read_to_string(&log).unwrap_or_default().contains("Authentication successful") {
            if let (Some(mut stdin), Some(make)) = (pending.take(), input) {
                std::io::Write::write_all(&mut stdin, make()?.as_bytes())?;
            }
        }
        if started.elapsed().as_secs() > limit {
            let _ = child.kill();
            bail!("{name} did not finish within {limit}s:\n{}", fs::read_to_string(&log).unwrap_or_default());
        }
        sleep(Duration::from_secs(1));
    };
    let text = fs::read_to_string(&log).unwrap_or_default();
    if !status.success() && !text.contains("uid=") {
        println!("  {name} ended with {status}");
    }
    Ok(text)
}

/// Join the lab's NetBird from this PC as the lab test user, through the lab's public
/// Caddy address, and open an SSH session to the workstation over the overlay.
pub fn wsl_test(keep: bool, target: &str) -> Result<()> {
    let (up, down) = write_wsl_scripts()?;
    let started_here = !Path::new(WSL_SOCKET).exists();
    if started_here {
        println!("starting the NetBird client daemon (asks for your sudo password once)");
        sudo_script(&up)?;
    }
    let result = wsl_run(target);
    if started_here && !keep {
        if let Err(error) = sudo_script(&down) {
            println!("cleanup failed: {error:#}");
        }
    }
    result
}

pub(super) fn wsl_run(role: &str) -> Result<()> {
    let client = wsl_client()?;
    let config = configuration()?;
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token")?;
    let directory = directory_secrets()?;
    let username = text(&config["access"]["username"], "access.username")?;
    let password = text(&directory["test_user_password"], "test_user_password")?;
    let host = text(&netbird["hostname"], "netbird.hostname")?;
    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let script = device_script()?;
    // The client gives a sign-in about 30 seconds. Reading a code from Authentik takes a
    // good part of that, so it is fetched before the command that asks for the sign-in.
    let ready = std::cell::RefCell::new(None::<String>);
    let prefetch = || -> Result<()> {
        ready.replace(Some(one_time_code(username)?));
        Ok(())
    };
    let sign_in = |url: &str| -> Result<()> {
        let code = match ready.take() {
            Some(code) => code,
            None => one_time_code(username)?,
        };
        let credentials = format!("{password}\n{code}\n");
        let output = browser(&script, &[host, public, username, url], &credentials)?;
        println!("  login: {}", String::from_utf8_lossy(&output.stdout).trim());
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(())
    };

    let management = format!("https://{host}");
    prefetch()?;
    let up = client_with_login(&client, &["up", "--management-url", &management, "--no-browser", "--hostname", "wsl-pc"], "up", &sign_in, 150)?;
    println!("netbird up: {}", up.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default());
    let status = Command::new(&client).arg("--daemon-addr").arg(format!("unix://{WSL_SOCKET}")).args(["status", "-d"]).output()?;
    let status = String::from_utf8_lossy(&status.stdout).into_owned();
    for line in status.lines().filter(|l| ["Management:", "Signal:", "NetBird IP:", "Connection type:", "Peers count:", "workstation"].iter().any(|k| l.contains(k))) {
        println!("  {}", line.trim());
    }
    if !status.contains("Management: Connected") {
        bail!("the PC did not connect to NetBird:\n{status}");
    }

    let (code, peers) = api(&base, "GET", "/api/peers", Some(token), None)?;
    if code != 200 {
        bail!("listing NetBird peers returned {code}: {peers}");
    }
    let peers = peers.as_array().cloned().unwrap_or_default();
    let mine = peers.iter().find(|p| p["name"] == "wsl-pc").context("the PC is not a NetBird peer")?;
    let groups: Vec<&str> = mine["groups"].as_array().into_iter().flatten().filter_map(|g| g["name"].as_str()).collect();
    println!("netbird: this PC is peer wsl-pc, in groups {groups:?}");
    let target = peers.iter().find(|p| p["name"] == role).and_then(|p| p["ip"].as_str()).with_context(|| format!("{role} is not a NetBird peer"))?;
    ssh_policy(role)?;

    // A policy created a moment ago takes a little while to reach both ends and for the first
    // connection to come up, so a refusal to connect is retried.
    let mut ssh = String::new();
    for attempt in 1..=5 {
        prefetch()?;
        ssh = client_with_login(&client, &["ssh", "--no-browser", &format!("{username}@{target}"), "id"], "ssh", &sign_in, 150)?;
        if ssh.contains("uid=") || !(ssh.contains("no route to host") || ssh.contains("i/o timeout")) {
            break;
        }
        println!("  no connection to {role} yet (attempt {attempt} of 5); waiting");
        sleep(Duration::from_secs(20));
    }
    match ssh.lines().find(|l| l.contains("uid=")) {
        Some(line) => println!("netbird ssh from this PC to {role} as {username}: ok\n  {}", line.trim()),
        None => bail!("SSH from this PC did not work:\n{ssh}"),
    }

    // sudo inside the NetBird session: the Authentik password and a one-time code, wrong code first.
    let password = text(&directory_secrets()?["test_user_password"], "test_user_password")?.to_string();
    let target_login = format!("{username}@{target}");
    let sudo = |wrong: bool, name: &str| -> Result<String> {
        let line = || -> Result<String> {
            let code = if wrong { "000000".to_string() } else { one_time_code(username)? };
            Ok(format!("{password};{code}\n"))
        };
        prefetch()?;
        let out = client_with_input(&client, &["ssh", "--no-browser", "-t", &target_login, "sudo -k -S -p '' id -un"], name, &sign_in, 150, &line);
        // A terminal echoes what was typed, so the log would hold the password.
        let _ = fs::remove_file(wsl_files().join(format!("{name}.log")));
        out
    };
    let refused = sudo(true, "sudo-wrong")?;
    if refused.lines().any(|l| l.trim() == "root") {
        bail!("sudo accepted a wrong one-time code over NetBird SSH");
    }
    println!("netbird ssh to {role}: sudo with a wrong code refused");
    sleep(Duration::from_secs(5));
    let accepted = sudo(false, "sudo-right")?;
    if !accepted.lines().any(|l| l.trim() == "root") {
        bail!("sudo with the right code did not work over NetBird SSH:\n{accepted}");
    }
    println!("netbird ssh to {role}: sudo with password and code: ok, running as root");
    Ok(())
}
