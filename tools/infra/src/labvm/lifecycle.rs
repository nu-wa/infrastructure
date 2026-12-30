use super::*;

impl Lab {
    /// Create the lab VM from the PVE ISO with an answer file, install it, then boot
    /// the installed disk and apply the guide's first-boot repository and storage setup.
    pub fn create(&self) -> Result<()> {
        self.check_prerequisites()?;
        if self.disk.exists() {
            bail!(
                "{} already exists; run `infra lab-vm reset --yes` first",
                self.disk.display()
            );
        }
        if !self.prepared_iso.exists() {
            bail!(
                "prepared installer ISO {} is missing. Build it from the PVE ISO {} with \
                 `proxmox-auto-install-assistant prepare-iso <iso> --fetch-from partition` \
                 (see `proxmox-auto-install-assistant prepare-iso --help`), then place it there.",
                self.prepared_iso.display(),
                self.iso.display()
            );
        }
        if self.running_pid().is_some() {
            bail!("the lab VM is already running; stop it first");
        }
        // A passt left by an earlier run would hold the forwarded ports and fail the check.
        self.stop_passt_process();
        Self::check_port_free(self.ssh_port)?;
        Self::check_port_free(self.api_port)?;

        // A new disk means a new host key; an entry from an earlier install would reject it.
        let _ = fs::remove_file(&self.known_hosts);
        println!("creating disk {}", self.disk.display());
        run(Command::new("qemu-img").args(["create", "-f", "qcow2", "-o", "preallocation=metadata,lazy_refcounts=on"]).arg(&self.disk).arg(format!("{DISK_GIB}G")))?;

        println!("writing answer file to {}", self.answer_image.display());
        self.build_answer_image()?;

        println!("installing Proxmox VE unattended (serial log: {})", self.serial.display());
        self.start_passt()?;
        let mut installer = own_scope("qemu-system-x86_64")
            .args(self.qemu_base_args())
            .arg("-cdrom")
            .arg(&self.prepared_iso)
            .args(["-boot", "order=c,once=d"])
            .args(["-drive", &format!("file={},format=raw,if=none,id=answer,readonly=on", self.answer_image.display())])
            .args(["-device", "qemu-xhci", "-device", "usb-storage,drive=answer"])
            .args(["-qmp", &format!("unix:{},server,nowait", self.qmp.display())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .context("starting the installer VM")?;
        let started = Instant::now();
        let mut shots = 0;
        loop {
            if let Some(status) = installer.try_wait()? {
                // The installer powers the guest off when it finishes (reboot-mode =
                // power-off). Any other exit means QEMU failed or the install did not complete.
                if !status.success() {
                    bail!("installer VM failed with {status}; see {}", self.serial.display());
                }
                println!("installer finished after {:?}", started.elapsed());
                break;
            }
            if started.elapsed() > INSTALL_TIMEOUT {
                let _ = installer.kill();
                bail!("installation did not finish within {INSTALL_TIMEOUT:?}");
            }
            // Keep a screenshot every few minutes so a stuck installer can be inspected.
            if started.elapsed() > Duration::from_secs(60 * (shots + 1)) {
                shots += 1;
                let shot = self.state.join(format!("installer-{shots}.png"));
                let _ = self.screendump(&shot);
                println!("screenshot: {}", shot.display());
            }
            sleep(Duration::from_secs(10));
        }
        let _ = fs::remove_file(&self.qmp);
        self.stop_passt_process();

        println!("starting the installed system");
        self.start_daemon()?;
        self.wait_for_ssh(BOOT_TIMEOUT)?;
        self.bootstrap()?;
        println!("lab VM is up; see `infra lab-vm status`");
        Ok(())
    }

    /// Guide section 1 first-boot setup: no-subscription repository, image uploads.
    pub(super) fn bootstrap(&self) -> Result<()> {
        println!("configuring the lab repositories and storage");
        self.ssh(concat!(
            "for i in $(seq 1 60); do pvesh get /version >/dev/null 2>&1 && break; sleep 5; done; ",
            "for source in pve-enterprise.sources ceph.sources; do ",
            "if [ -f /etc/apt/sources.list.d/$source ]; then ",
            "mv /etc/apt/sources.list.d/$source /etc/apt/sources.list.d/$source.disabled; fi; done; ",
            "cat > /etc/apt/sources.list.d/proxmox.sources <<'REPO'\n",
            "Types: deb\n",
            "URIs: http://download.proxmox.com/debian/pve\n",
            "Suites: trixie\n",
            "Components: pve-no-subscription\n",
            "Signed-By: /usr/share/keyrings/proxmox-archive-keyring.gpg\n",
            "REPO\n",
            "pvesm set local --content iso,vztmpl,backup,import"
        ))?;
        // Lab only (nested under WSL): when the outer host swaps a guest page, KVM injects an
        // "async page fault" that panics this kernel. Takes effect at the next boot.
        self.ssh(concat!(
            "printf '%s\\n' 'GRUB_CMDLINE_LINUX_DEFAULT=\"$GRUB_CMDLINE_LINUX_DEFAULT no-kvmapf\"' ",
            "> /etc/default/grub.d/lab-no-kvmapf.cfg && update-grub"
        ))?;
        // The kernel line is only read at boot, so restart once if it is not active yet.
        if self.ssh("grep -qw no-kvmapf /proc/cmdline && echo active").map(|out| !out.contains("active")).unwrap_or(true) {
            println!("restarting the lab VM so that the kernel option takes effect");
            self.stop()?;
            self.start()?;
        }
        Ok(())
    }

    /// Start the installed disk in the background and record its PID.
    pub fn start_daemon(&self) -> Result<()> {
        self.check_prerequisites()?;
        if !self.disk.exists() {
            bail!("no lab disk at {}; run `infra lab-vm create`", self.disk.display());
        }
        if let Some(pid) = self.running_pid() {
            println!("lab VM already running (pid {pid})");
            return Ok(());
        }
        self.stop_passt_process();
        Self::check_port_free(self.ssh_port)?;
        self.start_passt()?;
        run(own_scope("qemu-system-x86_64")
            .args(self.qemu_base_args())
            .args(["-daemonize", "-pidfile"])
            .arg(&self.pid_file)
            .args(["-qmp", &format!("unix:{},server,nowait", self.qmp.display())]))?;
        println!("lab VM started");
        Ok(())
    }

    pub fn start(&self) -> Result<()> {
        self.start_daemon()?;
        self.wait_for_ssh(BOOT_TIMEOUT)?;
        println!("SSH reachable on 127.0.0.1:{}", self.ssh_port);
        Ok(())
    }

    /// Ask PVE to power off through QMP, then kill the process if it hangs.
    pub fn stop(&self) -> Result<()> {
        let Some(pid) = self.running_pid() else {
            println!("lab VM is not running");
            return Ok(());
        };
        let _ = qmp(&self.qmp, "system_powerdown", json!({}));
        let deadline = Instant::now() + Duration::from_secs(120);
        while self.running_pid().is_some() && Instant::now() < deadline {
            sleep(Duration::from_secs(2));
        }
        if self.running_pid().is_some() {
            println!("power-off timed out; killing pid {pid}");
            run(Command::new("kill").arg(pid.to_string()))?;
        }
        let _ = fs::remove_file(&self.pid_file);
        let _ = fs::remove_file(&self.qmp);
        self.stop_passt_process();
        println!("lab VM stopped");
        Ok(())
    }

    pub fn status(&self) -> Result<()> {
        match self.running_pid() {
            Some(pid) => println!("qemu: running (pid {pid})"),
            None => println!("qemu: not running"),
        }
        println!("disk: {}", if self.disk.exists() { "present" } else { "absent" });
        if self.ssh_reachable() {
            let version = self.ssh("pveversion")?;
            let storage = self.ssh("pvesm status")?;
            println!("ssh: reachable\n{version}\n{storage}");
        } else {
            println!("ssh: not reachable");
        }
        Ok(())
    }

    /// Stop the VM and delete its disk. Refuses unless `yes` is set.
    pub fn reset(&self, yes: bool) -> Result<()> {
        if !yes {
            bail!("reset deletes {}; pass --yes to confirm", self.disk.display());
        }
        self.stop()?;
        if self.disk.exists() {
            fs::remove_file(&self.disk)
                .with_context(|| format!("deleting {}", self.disk.display()))?;
            println!("deleted {}", self.disk.display());
        }
        let _ = fs::remove_file(&self.answer_image);
        let _ = fs::remove_file(&self.known_hosts);
        Ok(())
    }

    /// Send key presses to the running VM through QMP. Each entry is a QEMU qcode
    /// (`down`, `ret`, `ctrl-x`, `spc`, `minus`, `a`, ...).
    pub fn send_keys(&self, keys: &[String]) -> Result<()> {
        for key in keys {
            // `ctrl-x` is a chord: QMP takes one key entry per key, pressed together.
            let entries: Vec<Value> = key
                .split('-')
                .map(|part| json!({"type": "qcode", "data": part}))
                .collect();
            qmp(&self.qmp, "send-key", json!({"keys": entries}))?;
            sleep(Duration::from_millis(150));
        }
        Ok(())
    }

    /// Save the current screen as PNG.
    pub fn screenshot(&self, file: &Path) -> Result<()> {
        self.screendump(file)
    }

    /// Save the installer screen through QMP, as PNG.
    pub(super) fn screendump(&self, file: &Path) -> Result<()> {
        qmp(
            &self.qmp,
            "screendump",
            json!({"filename": file.display().to_string(), "format": "png"}),
        )?;
        Ok(())
    }
}
