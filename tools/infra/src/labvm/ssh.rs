use super::*;

impl Lab {
    /// PID of the lab QEMU process recorded by a daemonized start, if still alive.
    pub(super) fn running_pid(&self) -> Option<u32> {
        let pid: u32 = fs::read_to_string(&self.pid_file).ok()?.trim().parse().ok()?;
        Path::new(&format!("/proc/{pid}")).exists().then_some(pid)
    }

    pub(super) fn ssh_command(&self) -> Command {
        // Key login only. The root password is used once, by `authorize_key`, to install
        // the key on a fresh guest.
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-i",
            &self.key.display().to_string(),
            // Command-line options override ~/.ssh/config. Some workstation configs set
            // `PubkeyAuthentication no` globally, which silently stops the key from being
            // offered, so the lab's connections always enable it explicitly.
            "-o",
            "PubkeyAuthentication=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "NumberOfPasswordPrompts=1",
            "-o",
            "ConnectTimeout=10",
            "-o",
            &format!("UserKnownHostsFile={}", self.known_hosts.display()),
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-p",
            &self.ssh_port.to_string(),
            "root@127.0.0.1",
        ]);
        cmd.env("SSH_ASKPASS", self.askpass())
            .env("SSH_ASKPASS_REQUIRE", "force");
        cmd
    }

    /// Helper that prints the root password for ssh's askpass prompt.
    pub(super) fn askpass(&self) -> PathBuf {
        self.state.join("askpass")
    }

    /// Run `script` on the lab VM over SSH and return its stdout.
    pub(super) fn ssh(&self, script: &str) -> Result<String> {
        let output = self
            .ssh_command()
            .arg(script)
            .stdin(Stdio::null())
            .output()
            .context("failed to run ssh")?;
        if !output.status.success() {
            bail!(
                "ssh command failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub(super) fn ssh_reachable(&self) -> bool {
        if self.ssh("true").is_ok() {
            return true;
        }
        // Once the host firewall is on, only the WireGuard recovery route answers.
        let config = repo_root().join(".cache/lab/ssh_config");
        config.is_file()
            && Command::new("ssh")
                .args(["-F", &config.display().to_string(), "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "lab-pve-recovery", "true"])
                .stdin(Stdio::null())
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false)
    }

    /// Wait until key-based SSH works. The installer's `root-ssh-keys` is not always
    /// applied, so each pass also tries to install the key using the root password.
    pub(super) fn wait_for_ssh(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.ssh_reachable() {
                return Ok(());
            }
            let _ = self.authorize_key();
            sleep(Duration::from_secs(5));
        }
        bail!("SSH to the lab VM on 127.0.0.1:{} did not come up within {} s", self.ssh_port, timeout.as_secs())
    }

    /// Append the lab public key to root's authorized_keys, logging in with the root
    /// password. The password reaches ssh only through SSH_ASKPASS, which runs `cat`
    /// on the password file; it is never placed on a command line.
    pub(super) fn authorize_key(&self) -> Result<()> {
        let pubkey = self.pubkey()?;
        let askpass = self.state.join("askpass");
        fs::write(
            &askpass,
            format!("#!/bin/sh\ntr -d '\\n' < '{}'\n", self.password.display()),
        )?;
        fs::set_permissions(&askpass, fs::Permissions::from_mode(0o700))?;
        let script = format!(
            "umask 077; mkdir -p /root/.ssh; touch /root/.ssh/authorized_keys; \
             grep -qxF '{pubkey}' /root/.ssh/authorized_keys || echo '{pubkey}' >> /root/.ssh/authorized_keys"
        );
        let status = Command::new("ssh")
            .args([
                "-o", "PreferredAuthentications=password",
                "-o", "PubkeyAuthentication=no",
                "-o", "NumberOfPasswordPrompts=1",
                "-o", "ConnectTimeout=8",
                "-o", "BatchMode=no",
                "-o", &format!("UserKnownHostsFile={}", self.known_hosts.display()),
                "-o", "StrictHostKeyChecking=accept-new",
                "-p", &self.ssh_port.to_string(),
                "root@127.0.0.1",
            ])
            .arg(&script)
            .env("SSH_ASKPASS", &askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("running ssh for password login")?;
        if !status.success() {
            bail!("password login to the lab VM failed (sshd may not be up yet)");
        }
        Ok(())
    }

    /// Re-run the post-install setup on an installed lab VM.
    pub fn bootstrap_existing(&self) -> Result<()> {
        self.wait_for_ssh(BOOT_TIMEOUT)?;
        self.bootstrap()
    }

    pub(super) fn pubkey(&self) -> Result<String> {
        let path = PathBuf::from(format!("{}.pub", self.key.display()));
        let key = fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        Ok(key.trim().to_string())
    }

    /// Generate the root password once and keep it in a 0600 file.
    pub(super) fn root_password(&self) -> Result<String> {
        if let Ok(existing) = fs::read_to_string(&self.password) {
            return Ok(existing.trim().to_string());
        }
        let mut bytes = [0u8; 48];
        File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789";
        let password: String = bytes
            .iter()
            .take(24)
            .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
            .collect();
        fs::create_dir_all(self.password.parent().context("password path has no parent")?)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&self.password)?;
        writeln!(file, "{password}")?;
        Ok(password)
    }
}
