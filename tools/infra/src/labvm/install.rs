use super::*;

impl Lab {
    pub(super) fn answer_toml(&self) -> Result<String> {
        let pubkey = self.pubkey()?;
        let password = self.root_password()?;
        let mac_name = MAC.replace(':', "");
        Ok(format!(
            "[global]\n\
             keyboard = \"en-us\"\n\
             country = \"fr\"\n\
             fqdn = \"{FQDN}\"\n\
             mailto = \"root@lab.test\"\n\
             timezone = \"Europe/Paris\"\n\
             root-password = \"{password}\"\n\
             root-ssh-keys = [\"{pubkey}\"]\n\
             reboot-mode = \"power-off\"\n\
             \n\
             [network]\n\
             source = \"from-answer\"\n\
             cidr = \"{ADDRESS}\"\n\
             dns = \"{DNS}\"\n\
             gateway = \"{GATEWAY}\"\n\
             filter.ID_NET_NAME_MAC = \"*{mac_name}\"\n\
             \n\
             [network.interface-name-pinning]\n\
             enabled = true\n\
             \n\
             [network.interface-name-pinning.mapping]\n\
             \"{MAC}\" = \"nic0\"\n\
             \n\
             [disk-setup]\n\
             filesystem = \"ext4\"\n\
             disk-list = [\"vda\"]\n\
             lvm.hdsize = {DISK_GIB}\n\
             lvm.swapsize = 4\n\
             lvm.maxroot = 64\n\
             lvm.minfree = 8\n"
        ))
    }

    /// Write `answer.toml` onto a small FAT partition labelled PROXMOX-AIS, wrapped
    /// in an MBR disk image that can be attached as a USB stick.
    pub(super) fn build_answer_image(&self) -> Result<()> {
        let toml = self.answer_toml()?;
        let part_path = self.state.join("answer.part");
        {
            let mut part = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&part_path)?;
            part.set_len(ANSWER_SECTORS * 512)?;
            fatfs::format_volume(
                &mut part,
                fatfs::FormatVolumeOptions::new().volume_label(*ANSWER_LABEL),
            )
            .context("formatting answer partition")?;
            part.seek(SeekFrom::Start(0))?;
            let fs = fatfs::FileSystem::new(&mut part, fatfs::FsOptions::new())
                .context("opening answer partition")?;
            {
                let root = fs.root_dir();
                let mut file = root.create_file("answer.toml")?;
                file.truncate()?;
                file.write_all(toml.as_bytes())?;
            }
            fs.unmount()?;
        }

        // Protective MBR: one partition of type 0x0c starting at ANSWER_START.
        let mut mbr = [0u8; 512];
        let entry = &mut mbr[446..462];
        entry[4] = 0x0c;
        entry[8..12].copy_from_slice(&(ANSWER_START as u32).to_le_bytes());
        entry[12..16].copy_from_slice(&(ANSWER_SECTORS as u32).to_le_bytes());
        mbr[510] = 0x55;
        mbr[511] = 0xaa;

        let mut image = File::create(&self.answer_image)?;
        image.write_all(&mbr)?;
        image.set_len((ANSWER_START + ANSWER_SECTORS) * 512)?;
        image.seek(SeekFrom::Start(ANSWER_START * 512))?;
        std::io::copy(&mut File::open(&part_path)?, &mut image)?;
        fs::remove_file(part_path)?;
        Ok(())
    }

    /// passt drops its privileges before it opens listeners, so a file capability does not help.
    /// Ports below the system's unprivileged limit need that limit lowered instead.
    pub(super) fn require_low_port_capability(&self, _bin: &Path) -> Result<()> {
        let lowest = self
            .ingress_forwards()?
            .iter()
            .filter_map(|arg| arg.split_once('/').and_then(|(_, rest)| rest.split(':').next()).and_then(|p| p.parse::<u16>().ok()))
            .min();
        let limit = fs::read_to_string("/proc/sys/net/ipv4/ip_unprivileged_port_start")
            .ok()
            .and_then(|text| text.trim().parse::<u16>().ok());
        match (lowest, limit) {
            (Some(port), Some(limit)) if port < limit => bail!(
                "the lab's stand-in public addresses listen on port {port}, but this system only lets normal programs use ports from {limit}. Run once, in your own terminal (it resets when WSL restarts):\n  sudo sysctl -w net.ipv4.ip_unprivileged_port_start={port}"
            ),
            _ => Ok(()),
        }
    }

    /// passt `-t`/`-u` options for the lab's stand-in public addresses.
    pub(super) fn ingress_forwards(&self) -> Result<Vec<String>> {
        let Ok(text) = fs::read_to_string(crate::labconfig::rendered_path()) else {
            return Ok(Vec::new());
        };
        let rendered: Value = serde_json::from_str(&text)?;
        Ok(passt_forward_args(&ingress_plan(&rendered)?))
    }

    /// Start passt, the user-mode network stack QEMU connects to over a unix socket. It
    /// replaces QEMU's built-in slirp stack, which is single-threaded and capped throughput.
    /// The guest keeps the same addresses and forwards; passt daemonizes after creating the socket.
    pub(super) fn start_passt(&self) -> Result<()> {
        let bin = std::env::var_os("PASST_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo_root().join(".cache/lab/bin/usr/bin/passt"));
        if !bin.is_file() {
            bail!("passt not found at {}; set PASST_BIN", bin.display());
        }
        self.require_low_port_capability(&bin)?;
        self.stop_passt_process();
        run(own_scope(&bin).args([
            "-s", &self.passt_socket.display().to_string(),
            "-a", "10.0.2.15", "-n", "24", "-g", GATEWAY, "--dns-forward", DNS,
            "-t", &format!("127.0.0.1/{}:22", self.ssh_port),
            "-t", &format!("127.0.0.1/{}:8006", self.api_port),
            "-u", &format!("127.0.0.1/{WG_PORT}:{WG_PORT}"),
        ]).args(self.ingress_forwards()?))?;
        for _ in 0..50 {
            if self.passt_socket.exists() {
                return Ok(());
            }
            sleep(Duration::from_millis(100));
        }
        bail!("passt did not create {}", self.passt_socket.display());
    }

    /// Stop a passt started for this VM. It holds the forwarded ports, so it must be gone
    /// before QEMU or the port check can use them.
    pub(super) fn stop_passt_process(&self) {
        let _ = Command::new("pkill")
            .args(["-f", &format!("passt -s {}", self.passt_socket.display())])
            .status();
        let _ = fs::remove_file(&self.passt_socket);
        sleep(Duration::from_millis(500));
    }

    pub(super) fn qemu_base_args(&self) -> Vec<String> {
        let netdev = format!(
            "stream,id=net0,server=off,addr.type=unix,addr.path={}",
            self.passt_socket.display()
        );
        [
            "-machine", "q35,accel=kvm",
            "-cpu", "host",
            "-smp", CPUS,
            "-m", MEMORY,
            // Lab only, the disk is disposable: cache=unsafe ignores the guests' flushes (nix builds, database
            // migrations and package installs sync a lot), a dedicated I/O thread and a bigger qcow2
            // L2 cache keep the 200 GB image from stalling the CPU threads.
            // discard=unmap lets the guest hand deleted blocks back, so the file shrinks with fstrim.
            "-object", "iothread,id=io0",
            "-drive", &format!("file={},if=none,id=d0,format=qcow2,cache=unsafe,aio=threads,l2-cache-size=33554432,discard=unmap,detect-zeroes=unmap", self.disk.display()),
            "-device", "virtio-blk-pci,drive=d0,iothread=io0,num-queues=4",
            "-device", &format!("virtio-net-pci,netdev=net0,mac={MAC}"),
            "-netdev", &netdev,
            "-display", "none",
            "-serial", &format!("file:{}", self.serial.display()),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    pub(super) fn check_prerequisites(&self) -> Result<()> {
        if !Path::new("/dev/kvm").exists() {
            bail!("/dev/kvm is missing; enable virtualization for WSL2");
        }
        for tool in ["qemu-system-x86_64", "qemu-img", "ssh"] {
            which(tool)?;
        }
        if !self.key.exists() {
            bail!("lab SSH key {} is missing", self.key.display());
        }
        Ok(())
    }

    pub(super) fn check_port_free(port: u16) -> Result<()> {
        // A bounded connect: a filtered loopback port must not hang the check.
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok() {
            bail!("port {port} is already in use; refusing to start the lab VM");
        }
        Ok(())
    }
}
