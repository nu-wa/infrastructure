//! `infra cilium-install`: installs Cilium on a cluster that has no pod network yet, with the chart
//! version, repository and values that Flux uses (flux/cilium). Flux's own pods need a pod network,
//! so this runs once, before Flux is bootstrapped. On a cluster where Cilium already runs, Flux adopts
//! the release by name and upgrades it from then on.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::config::repo_root;

/// The CRDs that the BGP manifest needs. The chart installs them, and the operator makes them usable a
/// little later, so the install waits for each one before it returns.
const CRDS: [&str; 4] = ["ciliumloadbalancerippools", "ciliumbgpclusterconfigs", "ciliumbgppeerconfigs", "ciliumbgpadvertisements"];

/// Reads one string field from a single-document YAML file, such as `spec.chart.spec.version`.
fn field(path: &Path, keys: &[&str]) -> Result<String> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut value: serde_yaml::Value = serde_yaml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    for key in keys {
        value = value.get(*key).cloned().unwrap_or(serde_yaml::Value::Null);
    }
    value
        .as_str()
        .map(str::to_owned)
        .with_context(|| format!("{} has no {}", path.display(), keys.join(".")))
}

/// Installs or upgrades the `cilium` release in kube-system with the chart from flux/cilium, using
/// `kubeconfig`. The values file is the one Flux reads, so both always agree.
pub fn install(kubeconfig: &Path) -> Result<()> {
    let dir: PathBuf = repo_root().join("flux/cilium");
    let version = field(&dir.join("helm-release.yaml"), &["spec", "chart", "spec", "version"])?;
    let repo = field(&dir.join("helm-repo.yaml"), &["spec", "url"])?;
    let values = dir.join("values.yaml");

    // Check the API before Helm: a wrong server or a proxy in front of it gives Helm a confusing error.
    let server = Command::new("kubectl")
        .env("KUBECONFIG", kubeconfig)
        .args(["config", "view", "--minify", "-o", "jsonpath={.clusters[0].cluster.server}"])
        .output()
        .context("start kubectl")?;
    let server = String::from_utf8_lossy(&server.stdout).trim().to_owned();
    let ready = Command::new("kubectl")
        .env("KUBECONFIG", kubeconfig)
        .args(["get", "--raw", "/readyz"])
        .output()
        .context("start kubectl")?;
    if !ready.status.success() || String::from_utf8_lossy(&ready.stdout).trim() != "ok" {
        bail!(
            "the cluster at {server} does not answer /readyz: {}",
            String::from_utf8_lossy(&ready.stderr).trim()
        );
    }
    println!("cluster: {server}");

    println!("installing Cilium {version} from {repo}");
    let status = Command::new("helm")
        .env("KUBECONFIG", kubeconfig)
        .args(["upgrade", "--install", "cilium", "cilium", "--repo", &repo, "--version", &version])
        .args(["--namespace", "kube-system", "--wait", "--timeout", "10m", "--values"])
        .arg(&values)
        .status()
        .context("start helm")?;
    if !status.success() {
        bail!("helm upgrade --install cilium failed");
    }

    for crd in CRDS {
        let name = format!("crd/{crd}.cilium.io");
        let status = Command::new("kubectl")
            .env("KUBECONFIG", kubeconfig)
            .args(["wait", "--for=condition=Established", &name, "--timeout=120s"])
            .status()
            .context("start kubectl")?;
        if !status.success() {
            bail!("{name} did not become established");
        }
    }
    println!("Cilium {version} is installed; Flux applies flux/cilium from here on");
    Ok(())
}


/// Entry point of `infra cilium-install`. Uses `kubeconfig`, or else the KUBECONFIG environment variable.
pub fn run(kubeconfig: Option<&Path>) -> Result<()> {
    let kubeconfig = match kubeconfig {
        Some(path) => path.to_path_buf(),
        None => std::env::var_os("KUBECONFIG").map(PathBuf::from).context("pass --kubeconfig or set KUBECONFIG")?,
    };
    install(&kubeconfig)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_repository_come_from_flux() {
        let dir = repo_root().join("flux/cilium");
        assert_eq!(field(&dir.join("helm-release.yaml"), &["spec", "chart", "spec", "version"]).unwrap(), "1.20.6");
        assert_eq!(field(&dir.join("helm-repo.yaml"), &["spec", "url"]).unwrap(), "https://helm.cilium.io");
        assert!(field(&dir.join("helm-release.yaml"), &["spec", "missing"]).is_err());
    }
}
