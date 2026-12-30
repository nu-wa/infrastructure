use super::*;

/// Lab: bring up the single Talos node. It has a static address, the router as DNS and the internal
/// domain from a Proxmox cloud-init drive (Talos nocloud platform); there is no DHCP anywhere.
/// Generate the machine config (VIP, Authentik OIDC for the API server), apply it, bootstrap, fetch
/// the admin kubeconfig and wait for the node to be Ready.
pub fn talos() -> Result<()> {
    let config = configuration()?;
    let talos = &config["talos"];
    let (_name, node) = talos["nodes"].as_object().and_then(|nodes| nodes.iter().find(|(_, n)| n["started"] == true)).context("no started Talos node in lab.yaml")?;
    let address = text(&node["address"], "talos node address")?.to_string();
    let vip = text(&talos["control_plane_vip"], "talos.control_plane_vip")?.to_string();
    let k8s = &config["networks"]["k8s"];
    let gateway = text(&k8s["address"], "networks.k8s.address")?.split('/').next().unwrap_or_default().to_string();
    let prefix = text(&k8s["cidr"], "networks.k8s.cidr")?.split('/').nth(1).unwrap_or("24").to_string();
    let dir = repo_root().join(".cache/lab/talos-cluster");
    fs::create_dir_all(&dir)?;

    // The PC reaches the node through the router: forward the Talos and Kubernetes APIs.
    let mut forward = Command::new("ssh")
        .args(["-F"])
        .arg(repo_root().join(".cache/lab/ssh_config"))
        .args(["-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-N"])
        .args(["-L", &format!("127.0.0.1:50000:{address}:50000"), "-L", &format!("127.0.0.1:6443:{vip}:6443")])
        .arg("lab-router")
        .stdin(Stdio::null())
        .spawn()
        .context("start the port forward")?;
    // The first request must not beat the forward, or a configured node looks unconfigured.
    sleep(Duration::from_secs(3));
    let result = talos_bootstrap(&config, &dir, &address, &vip, &gateway, &prefix);
    let _ = forward.kill();
    let _ = forward.wait();
    result
}

pub(super) fn talosctl(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("talosctl")
        .args(["--talosconfig"])
        .arg(dir.join("talosconfig"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("run talosctl")?;
    if !output.status.success() {
        bail!("talosctl {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) fn talos_retry(what: &str, tries: u32, mut attempt: impl FnMut() -> Result<String>) -> Result<String> {
    let mut last = String::new();
    for _ in 0..tries {
        match attempt() {
            Ok(out) => return Ok(out),
            Err(error) => last = format!("{error:#}"),
        }
        sleep(Duration::from_secs(10));
    }
    bail!("timed out waiting for {what}: {last}")
}

pub(super) fn talos_bootstrap(config: &Value, dir: &Path, address: &str, vip: &str, gateway: &str, prefix: &str) -> Result<()> {
    let talos = &config["talos"];
    let identity = &config["identity"]["kubernetes"];
    let issuer = format!(
        "https://{}/application/o/{}/",
        text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?,
        text(&identity["slug"], "identity.kubernetes.slug")?
    );
    let ca = text(&config["lab"]["tls_ca_certificate"], "lab.tls_ca_certificate")?;
    let installer = text(&talos["installer_image"], "talos.installer_image")?;
    let mac = text(&config["talos"]["nodes"].as_object().and_then(|n| n.values().find(|n| n["started"] == true)).map(|n| n["mac"].clone()).unwrap_or_default(), "talos node mac")?.to_string();
    let disk = text(&talos["install_disk"], "talos.install_disk")?;
    let version = text(&talos["version"], "talos.version")?;
    let cluster = text(&identity["cluster_name"], "identity.kubernetes.cluster_name")?;
    let (client_id, user_prefix, groups_prefix) = (
        text(&identity["client_id"], "identity.kubernetes.client_id")?,
        text(&identity["username_prefix"], "username_prefix")?,
        text(&identity["groups_prefix"], "groups_prefix")?,
    );

    // 1. Wait until the node answers in maintenance mode (booted from the ISO, leased its address).
    // A rerun finds the node already configured with our secrets: then the secure API answers.
    let secure = dir.join("talosconfig").exists() && talosctl(dir, &["-e", "127.0.0.1", "-n", address, "version"]).is_ok();
    println!("waiting for Talos {version} on {address} ({})", if secure { "already configured" } else { "maintenance mode" });
    if !secure {
        talos_retry("the Talos maintenance API", 60, || {
            let out = Command::new("talosctl").args(["-n", "127.0.0.1", "get", "disks", "--insecure"]).stdin(Stdio::null()).output()?;
            if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { bail!("{}", String::from_utf8_lossy(&out.stderr).trim()) }
        })?;
    }

    // 2. Machine config.
    if !dir.join("secrets.yaml").exists() {
        let status = Command::new("talosctl").args(["gen", "secrets", "-o"]).arg(dir.join("secrets.yaml")).status()?;
        if !status.success() {
            bail!("talosctl gen secrets failed");
        }
    }
    // Talos 1.14 splits the config into documents: the old v1alpha1 fields for install, hostname,
    // nameservers, cluster network and the API server conflict with them, so those use documents.
    let patch = format!(
        r#"machine:
  network:
    interfaces:
      - deviceSelector:
          hardwareAddr: "{mac}"
        addresses: ["{address}/{prefix}"]
        routes:
          - network: 0.0.0.0/0
            gateway: {gateway}
        vip:
          ip: {vip}
---
apiVersion: v1alpha1
kind: UnattendedInstallConfig
installer:
  image: {installer}
provisioning:
  diskSelector:
    match: disk.dev_path == "{disk}"
  wipe: false
---
apiVersion: v1alpha1
kind: HostnameConfig
auto: "off"
hostname: talos-01
---
apiVersion: v1alpha1
kind: ResolverConfig
nameservers:
  - address: {gateway}
---
apiVersion: v1alpha1
kind: TimeSyncConfig
ntp:
  servers:
    - pool.ntp.org
---
apiVersion: v1alpha1
kind: KubeNetworkConfig
podSubnets: ["{pods}"]
serviceSubnets: ["{services}"]
---
apiVersion: v1alpha1
kind: KubeAuthenticationConfig
configuration:
  anonymous:
    enabled: true
    conditions:
      - path: /livez
      - path: /readyz
      - path: /healthz
  jwt:
    - issuer:
        url: {issuer}
        audiences: ["{client_id}"]
        certificateAuthority: |
{ca_indented}
      claimMappings:
        username:
          claim: sub
          prefix: "{user_prefix}"
        groups:
          claim: groups
          prefix: "{groups_prefix}"
"#,
        ca_indented = ca.lines().map(|l| format!("          {l}")).collect::<Vec<_>>().join("\n"),
        pods = text(&talos["pod_cidr"], "talos.pod_cidr")?,
        services = text(&talos["service_cidr"], "talos.service_cidr")?,
    );
    fs::write(dir.join("patch.yaml"), patch)?;
    let status = Command::new("talosctl")
        .args(["gen", "config", cluster, &format!("https://{vip}:6443"), "--with-secrets"])
        .arg(dir.join("secrets.yaml"))
        .args(["--additional-sans", &format!("127.0.0.1,{address},{vip}"), "--config-patch"])
        .arg(format!("@{}", dir.join("patch.yaml").display()))
        .arg("--config-patch")
        .arg(format!("@{}", proxmox_dir().join("vms/talos/longhorn.yaml").display()))
        .arg("--config-patch")
        .arg(format!("@{}", proxmox_dir().join("vms/talos/control-plane-workloads.yaml").display()))
        .arg("--config-patch")
        .arg(format!("@{}", proxmox_dir().join("vms/talos/no-flannel.yaml").display()))
        .args(["--kubernetes-version", "1.36.8", "--output-dir"])
        .arg(dir)
        .arg("--force")
        .stderr(Stdio::inherit())
        .status()?;
    if !status.success() {
        bail!("talosctl gen config failed");
    }

    // 3. Apply (installs to disk and reboots), then bootstrap etcd and fetch the admin kubeconfig.
    println!("applying the machine config; the node installs Talos and reboots");
    let mut apply = Command::new("talosctl");
    if secure {
        apply.arg("--talosconfig").arg(dir.join("talosconfig")).args(["apply-config", "-e", "127.0.0.1", "-n", address, "-f"]);
    } else {
        apply.args(["apply-config", "--insecure", "-n", "127.0.0.1", "-f"]);
    }
    apply.arg(dir.join("controlplane.yaml")).stdin(Stdio::null());
    // The client certificate starts at the second it was made. If the node's clock is a moment behind,
    // Talos answers "expired certificate" (Go uses that alert for not-yet-valid too): wait and retry.
    let mut tries = 0;
    loop {
        let reply = apply.output()?;
        if reply.status.success() {
            break;
        }
        let why = String::from_utf8_lossy(&reply.stderr).trim().to_string();
        tries += 1;
        if tries >= 8 || !why.contains("expired certificate") {
            bail!("apply-config failed: {why}");
        }
        sleep(Duration::from_secs(10));
    }
    talos_retry("the installed Talos API", 90, || talosctl(dir, &["-e", "127.0.0.1", "-n", address, "version"]))?;
    // etcd is not ready for bootstrap right after the install reboot; retry until it accepts the
    // request. The old code ignored this error and waited 20 minutes for an API that never started.
    // A rerun finds etcd already bootstrapped, which is fine.
    talos_retry("etcd bootstrap", 30, || match talosctl(dir, &["-e", "127.0.0.1", "-n", address, "bootstrap"]) {
        Err(error) if format!("{error:#}").contains("AlreadyExists") => Ok(String::new()),
        other => other,
    })?;
    println!("bootstrapped; waiting for the Kubernetes API");
    talos_retry("the Kubernetes API", 90, || {
        talosctl(dir, &["-e", "127.0.0.1", "-n", address, "kubeconfig", "--force", &dir.join("kubeconfig").display().to_string()])?;
        let kube = fs::read_to_string(dir.join("kubeconfig"))?;
        fs::write(dir.join("kubeconfig"), kube.replace(&format!("https://{vip}:6443"), "https://127.0.0.1:6443"))?;
        let out = Command::new("kubectl").args(["--kubeconfig"]).arg(dir.join("kubeconfig")).args(["get", "nodes", "--no-headers"]).output()?;
        if out.status.success() && !out.stdout.is_empty() {
            Ok(String::new())
        } else {
            bail!("no node yet: {}", String::from_utf8_lossy(&out.stderr).trim())
        }
    })?;
    // There is no built-in pod network: the node stays NotReady until Cilium runs.
    crate::cilium::install(&dir.join("kubeconfig")).context("install Cilium")?;
    talos_retry("the node to be Ready", 60, || {
        let out = Command::new("kubectl").args(["--kubeconfig"]).arg(dir.join("kubeconfig")).args(["get", "nodes", "--no-headers"]).output()?;
        if out.status.success() && String::from_utf8_lossy(&out.stdout).contains(" Ready") {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            bail!("not ready: {}", String::from_utf8_lossy(&out.stderr).trim())
        }
    })
    .and_then(|nodes| {
        // Cluster-admin for the Authentik administrators group only (the same binding as vms/talos/access.nix).
        let binding = format!("apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRoleBinding\nmetadata:\n  name: authentik-administrators\nroleRef:\n  apiGroup: rbac.authorization.k8s.io\n  kind: ClusterRole\n  name: cluster-admin\nsubjects:\n  - apiGroup: rbac.authorization.k8s.io\n    kind: Group\n    name: {groups_prefix}{admins}\n", admins = text(&config["identity"]["groups"]["administrators"], "identity.groups.administrators")?);
        let mut apply = Command::new("kubectl").args(["--kubeconfig"]).arg(dir.join("kubeconfig")).args(["apply", "-f", "-"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
        apply.stdin.take().context("no stdin")?.write_all(binding.as_bytes())?;
        if !apply.wait()?.success() {
            bail!("could not create the administrators ClusterRoleBinding");
        }
        println!("kubernetes: {}", nodes.trim());
        Ok(())
    })
}
