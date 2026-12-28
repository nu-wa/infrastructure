//! `infra update-risk`: comment on every open update pull request with how risky it is and what
//! merging it does. The update workflow runs it after Renovate.
//!
//! Rules only: how big the version jump is, what the component holds up, and words in the release
//! notes. Renovate writes one `<!-- update ... -->` line per update into the description. A pull
//! request that moves the VMs' `flake.lock` carries no notes: its nixpkgs commits are read for
//! security fixes instead. Anything that fixes a security problem gets the `security` label.
use crate::versions;
use anyhow::{Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

const COMMENT: &str = "<!-- update-risk -->";
const SECURITY_COMMENT: &str = "<!-- update-security -->";
const LOCK: &str = "proxmox/flake.lock";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

static MARKER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"<!-- update name=(\S+) from=(\S*) to=(\S*) type=(\S*) file=(\S+) -->"));
static WORDS: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)breaking|migrat|manual (step|action|intervention)|action required|before upgrading|no longer|removed|deprecat|irreversible")
});
static SECURITY: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)CVE-\d{4}-\d+|GHSA(-[0-9a-z]{4}){3}|\bsecurity\b"));
static CVE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)CVE-\d{4}-\d+"));
/// nixpkgs names of what the VMs run and are exposed through.
static WATCHED: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"^(linux(_[0-9_]+)?|openssh|openssl|sudo|systemd|glibc|curl|sssd|nftables|unbound|dnsmasq|kea|wireguard-tools|netbird|podman|docker|nginx|caddy|postgresql(_\d+)?|nfs-utils|crowdsec|git|python3)$",
    )
});

/// What holds the most up: pattern in the name or file, points, why, what to do.
static COMPONENTS: LazyLock<Vec<(Regex, u32, &str, &str)>> = LazyLock::new(|| {
    [
        ("talos", 3, "the cluster's operating system", "Upgrade one node at a time with `talosctl upgrade`, and wait until etcd is healthy before the next."),
        ("kubernetes/kubernetes", 3, "the Kubernetes control plane", "One minor version at a time. Check first for removed APIs. Use `talosctl upgrade-k8s`."),
        ("cilium", 3, "all cluster networking and the service addresses", "Read Cilium's upgrade guide, then rerun `cilium/install.sh`."),
        ("longhorn", 3, "every volume in the cluster", "Back up volumes first. No downgrade is supported."),
        ("authentik", 3, "every login, including SSH and sudo", "Back up its database first, and go through major releases one by one. Keep the recovery path at hand."),
        ("netbird", 3, "the way into everything private", "Keep the recovery path at hand."),
        ("postgres|database", 3, "data", "Dump the databases first."),
        ("mailu|stalwart", 2, "mail", "Back up the mail volumes first."),
        ("ksbh|cert-manager", 2, "every website and certificate", "Check a site after it is applied."),
        ("fluxcd|flux-system|forgejo|harbor|garage", 2, "what deployments depend on", "Back up its data first."),
        ("caddy|valkey|redis", 1, "shared plumbing", ""),
    ]
    .into_iter()
    .map(|(pattern, points, why, what)| (regex(&format!("(?i){pattern}")), points, why, what))
    .collect()
});

/// Points and words for the size of the version change.
fn jump(old: &str, kind: &str) -> (u32, String) {
    let (points, words) = match kind {
        "digest" | "pin" | "pinDigest" => (0, "same version, new build"),
        "major" => (3, "major version"),
        "minor" if old.trim_start_matches('v').starts_with("0.") => (2, "minor version before 1.0, which may break things"),
        "minor" => (1, "minor version"),
        "patch" => (0, "patch version"),
        "" => (1, "unknown change"),
        other => return (1, format!("{other} change")),
    };
    (points, words.to_string())
}

/// Only the upstream notes: Renovate's own text says "rebase" and "merge", not what changed.
fn release_notes(body: &str) -> &str {
    let Some((_, notes)) = body.split_once("### Release Notes\n") else { return "" };
    notes.split("\n### Configuration").next().unwrap_or(notes)
}

/// What merging does, then the commands to run. `vms` are those whose version it changes.
fn effect(file: &str, vms: &[String]) -> String {
    let infra = "tools/infra/target/release/infra";
    let block = |text: &str, commands: &[String]| format!("{text}\n\n  ```sh\n  {}\n  ```", commands.join("\n  "));
    let pull = "git pull --ff-only".to_string();
    if file.starts_with("flux/flux-system/") {
        block("Merging changes nothing running: Flux does not apply itself.", &[pull, "kubectl apply --server-side --force-conflicts -k flux/flux-system".into()])
    } else if file.starts_with("flux/") {
        let rollout = match file {
            "flux/media/jellyfin/helm-release.yaml" => Some(("media", "jellyfin", "media-jellyfin")),
            "flux/tools/valkey/helm-release.yaml" => Some(("tools", "valkey", "tools-valkey")),
            "flux/victoria-metrics/k8s-stack/helm-release.yaml" => {
                Some(("victoria-metrics", "victoria-metrics-k8s-stack", "victoria-metrics-k8s-stack-grafana"))
            }
            _ => None,
        };
        let mut commands = vec!["kubectl get kustomizations -n flux-system".into()];
        let mut message = "Merging **deploys it**. Confirm Flux applied the merge revision before checking the rollout.".to_string();
        if let Some((namespace, release, deployment)) = rollout {
            message.push_str(&format!(" `{deployment}` uses Recreate. Expect downtime if its pod changes."));
            commands.push(format!("kubectl get helmrelease -n {namespace} {release}"));
            commands.push(format!("kubectl rollout status -n {namespace} deployment/{deployment} --timeout=10m"));
        } else {
            commands.push("kubectl get helmreleases -A".into());
        }
        block(&message, &commands)
    } else if file == versions::EXAMPLE {
        let mut commands = vec![pull];
        let rest: Vec<&str> = vms.iter().map(String::as_str).filter(|vm| !["forgejo", "talos"].contains(vm)).collect();
        if vms.iter().any(|vm| vm == "forgejo") {
            commands.push(format!("{infra} forgejo-upgrade --admin"));
        }
        if !rest.is_empty() {
            commands.push(format!("cargo build --release --manifest-path tools/infra/Cargo.toml"));
            commands.push(format!("{infra} sync-versions {}", rest.join(" ")));
            commands.push(format!("INFRA_ADMIN=1 {infra} update {} --tfvars proxmox/infrastructure.tfvars", rest.join(" ")));
        }
        if commands.len() == 1 {
            return "Merging changes nothing running: it is applied to the cluster by hand.".into();
        }
        block("Merging changes nothing running. Afterwards, from the repository:", &commands)
    } else if file == "proxmox/vms/talos/access.nix" {
        block("Merging changes nothing running. Afterwards:", &[pull, format!("{infra} cluster-upgrade")])
    } else if file.starts_with("proxmox/vms/talos/") {
        "Merging changes nothing running: it is applied to the cluster by hand.".into()
    } else {
        "Merging changes nothing running: it takes effect at the next build.".into()
    }
}

/// A zero-width space keeps quoted @names from notifying anyone.
fn quiet(text: &str, length: usize) -> String {
    text.replace('@', "@\u{200b}").chars().take(length).collect()
}

/// The level and the comment for a pull request description, or nothing without markers.
fn assess(body: &str, vms: &[String]) -> Option<(&'static str, String)> {
    let mut updates: Vec<[&str; 5]> = Vec::new();
    for found in MARKER.captures_iter(body) {
        let update = found.extract::<5>().1;
        if !updates.contains(&update) {
            updates.push(update);
        }
    }
    if updates.is_empty() {
        return None;
    }
    let notes = release_notes(body);
    let flagged: Vec<&str> = notes.lines().map(str::trim).filter(|line| WORDS.is_match(line)).collect();
    let (mut worst, mut rows, mut advice, mut effects) = (0, Vec::new(), Vec::new(), Vec::new());
    for [name, old, new, kind, file] in updates {
        let (mut points, size) = jump(old, kind);
        let mut reasons = vec![size];
        let subject = format!("{name} {}", file.strip_prefix("flux/").unwrap_or(file));
        if let Some((_, weight, why, what)) = COMPONENTS.iter().find(|(pattern, ..)| pattern.is_match(&subject)) {
            points += weight;
            reasons.push(why.to_string());
            let line = format!("- {what}");
            if !what.is_empty() && !advice.contains(&line) {
                advice.push(line);
            }
        }
        worst = worst.max(points);
        rows.push(format!("| `{name}` | `{old}` → `{new}` | {} |", reasons.join("; ")));
        let line = format!("- {}", effect(file, vms));
        if !effects.contains(&line) {
            effects.push(line);
        }
    }
    if !flagged.is_empty() {
        worst += 2;
    }
    let level = match worst {
        4.. => "HIGH",
        2.. => "MEDIUM",
        _ => "LOW",
    };

    let mut parts = vec![COMMENT.to_string(), format!("## Risk: {level}"), String::new(), "| Update | Version | Why |".into(), "|---|---|---|".into()];
    parts.extend(rows);
    parts.extend([String::new(), "### Merging".into()]);
    parts.extend(effects);
    parts.push(String::new());
    if !advice.is_empty() {
        parts.push("### Before and after".into());
        parts.extend(advice);
        parts.push(String::new());
    }
    if !flagged.is_empty() {
        let quoted: Vec<String> = flagged.iter().take(15).map(|line| format!("> {}", quiet(line, 300))).collect();
        parts.extend([format!("### Lines in the release notes to read ({})", flagged.len()), quoted.join("\n>\n"), String::new()]);
    } else if !notes.is_empty() {
        parts.extend(["The release notes below mention nothing about breaking changes or migrations.".into(), String::new()]);
    } else {
        parts.extend(["**No release notes were found.** Read them upstream before merging.".into(), String::new()]);
    }
    parts.push("Undo: revert the merge. This does not undo a database or storage migration.".into());
    Some((level, parts.join("\n")))
}

struct Fix {
    watched: bool,
    sha: String,
    text: String,
}

/// A nixpkgs commit as a security fix, if it is one. A new stable kernel counts even without a CVE
/// number: kernel fixes rarely name one.
fn fix(commit: &Value) -> Option<Fix> {
    if commit["parents"].as_array().is_some_and(|parents| parents.len() > 1) {
        return None;
    }
    let message = commit["commit"]["message"].as_str()?;
    let mut title = message.lines().next().unwrap_or_default();
    // "[Backport release-x] package: ..."
    if let Some((_, rest)) = title.strip_prefix('[').and_then(|t| t.split_once(']')) {
        title = rest.trim_start();
    }
    let package = title.split(':').next().unwrap_or_default().trim();
    let watched = WATCHED.is_match(package);
    let kernel = watched && package.starts_with("linux") && title.contains("->");
    if !kernel && !SECURITY.is_match(message) {
        return None;
    }
    let mut ids: Vec<String> = CVE.find_iter(message).map(|id| id.as_str().to_uppercase()).collect();
    ids.sort();
    ids.dedup();
    ids.truncate(5);
    let mut text = quiet(title, 200);
    if !ids.is_empty() {
        text += &format!(" ({})", ids.join(", "));
    }
    Some(Fix { watched, sha: commit["sha"].as_str()?.chars().take(12).collect(), text })
}

fn security_report(fixes: &[Fix], old: &str, new: &str, complete: bool) -> String {
    let lines = |watched| fixes.iter().filter(|f| f.watched == watched).map(|f| format!("- `{}` {}", f.sha, f.text)).collect::<Vec<_>>();
    let (watched, others) = (lines(true), lines(false));
    let head = if watched.is_empty() {
        "## No watched package changes flagged".to_string()
    } else {
        format!("## Security review: changes in watched packages ({})", watched.len())
    };
    let short = |rev: &str| rev.chars().take(12).collect::<String>();
    let mut parts = vec![SECURITY_COMMENT.to_string(), head, String::new(), format!("nixpkgs `{}` → `{}`.", short(old), short(new)), String::new()];
    if !watched.is_empty() {
        parts.extend(watched);
        parts.push(String::new());
    }
    if !others.is_empty() {
        parts.extend([format!("<details><summary>{} security fixes in other packages</summary>", others.len()), String::new()]);
        parts.extend(others.into_iter().take(100));
        parts.extend([String::new(), "</details>".into(), String::new()]);
    }
    if !complete {
        parts.extend(["**Too many commits to read them all**: treat this one as urgent.".into(), String::new()]);
    }
    parts.push(r#"Kernel version bumps are flagged for review. The comparison does not establish a CVE or which kernel a guest boots.

After merging, run from main during a maintenance window. These commands cover the production NixOS roles. Check that the recovery path works before restarting access services. Each update checks guests in order and stops on failure. `--reboot` activates changed kernels, initrds or kernel modules.

```sh
git pull --ff-only &&
cargo build --release --locked --manifest-path tools/infra/Cargo.toml &&
tools/infra/target/release/infra update --admin --reboot workstation crowdsec runner harbor forgejo garage nfs caddy authentik netbird router --tfvars proxmox/infrastructure.tfvars &&
env -u INFRA_ADMIN tools/infra/target/release/infra update --reboot database --tfvars proxmox/infrastructure.tfvars
```

The database uses the production recovery login. Talos supplies the Kubernetes nodes' kernels independently of nixpkgs. After the guest updates, check cluster access and reconciliation:

```sh
kubectl --context nether get nodes
kubectl --context nether get kustomizations,helmreleases -A
```"#.into());
    parts.join("\n")
}

struct Forge {
    base: String,
    token: String,
}

impl Forge {
    fn request(&self, method: &str, path: &str) -> ureq::Request {
        ureq::request(method, &format!("{}{path}", self.base))
            .set("Authorization", &format!("token {}", self.token))
            .timeout(std::time::Duration::from_secs(30))
    }

    fn get(&self, path: &str) -> Result<Value> {
        eprintln!("Forgejo GET {path}");
        Ok(self.request("GET", path).call().with_context(|| format!("GET {path}"))?.into_json()?)
    }

    fn send(&self, method: &str, path: &str, body: &Value) -> Result<Value> {
        eprintln!("Forgejo {method} {path}");
        Ok(self.request(method, path).send_json(body).with_context(|| format!("{method} {path}"))?.into_json()?)
    }

    fn comments(&self, number: u64) -> Result<Vec<(u64, String)>> {
        let mut comments = Vec::new();
        let mut page_starts = std::collections::BTreeSet::new();
        for page in 1..=100 {
            let result = self.get(&format!("/issues/{number}/comments?limit=50&page={page}"))?;
            let batch = result.as_array().context("no list of comments")?;
            if batch.is_empty() {
                return Ok(comments);
            }
            let first_id = batch[0]["id"].as_u64().context("comment missing id")?;
            anyhow::ensure!(page_starts.insert(first_id), "Forgejo repeated a comment page for PR #{number}");
            comments.extend(batch.iter().filter_map(|c| Some((c["id"].as_u64()?, c["body"].as_str()?.to_string()))));
        }
        anyhow::bail!("Exceeded 100 comment pages for PR #{number}")
    }

    fn label_security(&self, number: u64) -> Result<()> {
        let labels = self.get("/labels?limit=50")?;
        let known = labels.as_array().into_iter().flatten().find(|l| l["name"] == "security").and_then(|l| l["id"].as_u64());
        let id = match known {
            Some(id) => id,
            None => self.send("POST", "/labels", &json!({"name": "security", "color": "#d73a4a"}))?["id"]
                .as_u64()
                .context("the new label has no id")?,
        };
        self.send("POST", &format!("/issues/{number}/labels"), &json!({"labels": [id]}))?;
        Ok(())
    }

    fn raw(&self, path: &str, reference: &str) -> Result<String> {
        eprintln!("Forgejo GET {path} at {reference}");
        Ok(self.request("GET", &format!("/raw/{path}?ref={reference}")).call().with_context(|| format!("read {path}"))?.into_string()?)
    }

    /// The VMs whose version a pull request changes.
    fn changed_vms(&self, pull: &Value) -> Result<Vec<String>> {
        let base = pull["merge_base"].as_str().context("pull request without merge base")?;
        let head = pull["head"]["sha"].as_str().context("pull request without head")?;
        Ok(versions::changed_blocks(&self.raw(versions::EXAMPLE, base)?, &self.raw(versions::EXAMPLE, head)?))
    }

    fn revision(&self, reference: &str) -> Result<String> {
        let lock = self.get(&format!("/raw/{LOCK}?ref={reference}"))?;
        let node = lock["nodes"]["root"]["inputs"]["nixpkgs"].as_str().context("flake.lock has no nixpkgs input")?;
        Ok(lock["nodes"][node]["locked"]["rev"].as_str().context("nixpkgs is not locked")?.to_string())
    }
}

/// The commits between two nixpkgs revisions, and whether that is all of them.
fn nixpkgs_commits(old: &str, new: &str) -> Result<(Vec<Value>, bool)> {
    let token = std::env::var("GH_TOKEN").unwrap_or_default();
    let mut commits = Vec::new();
    for page in 1..=40 {
        eprintln!("GitHub nixpkgs comparison page {page}");
        let url = format!("https://api.github.com/repos/NixOS/nixpkgs/compare/{old}...{new}?per_page=100&page={page}");
        let mut request = ureq::get(&url)
            .set("Accept", "application/vnd.github+json")
            .set("User-Agent", "update-risk")
            .timeout(std::time::Duration::from_secs(60));
        if !token.is_empty() {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let answer: Value = request.call().context("compare nixpkgs revisions on GitHub")?.into_json()?;
        let found = answer["commits"].as_array().context("GitHub returned no commits")?;
        commits.extend(found.iter().cloned());
        if found.is_empty() || commits.len() as u64 >= answer["total_commits"].as_u64().unwrap_or(0) {
            return Ok((commits, true));
        }
    }
    Ok((commits, false))
}

/// Refresh the security report on the existing lock-file pull request.
fn check_lock(forge: &Forge, pull: &Value, number: u64) -> Result<()> {
    let base = pull["base"]["ref"].as_str().context("pull request without base")?;
    let head = pull["head"]["sha"].as_str().context("pull request without head")?;
    let (old, new) = (forge.revision(base)?, forge.revision(head)?);
    if old == new {
        return Ok(());
    }
    let (commits, complete) = nixpkgs_commits(&old, &new)?;
    let fixes: Vec<Fix> = commits.iter().filter_map(fix).collect();
    let urgent: Vec<&str> = fixes.iter().filter(|f| f.watched).map(|f| f.sha.as_str()).collect();
    let comments = forge.comments(number)?;
    let report = security_report(&fixes, &old, &new, complete);
    if !urgent.is_empty() || !complete {
        forge.label_security(number)?;
    }
    match comments.iter().rev().find(|(_, body)| body.starts_with(SECURITY_COMMENT)) {
        Some((id, previous)) if previous != &report => {
            forge.send("PATCH", &format!("/issues/comments/{id}"), &json!({"body": report}))?;
        }
        None => {
            forge.send("POST", &format!("/issues/{number}/comments"), &json!({"body": report}))?;
        }
        _ => {}
    }
    println!("#{number}: {} watched security fixes", urgent.len());
    Ok(())
}

/// Needs SERVER_URL, REPOSITORY and TOKEN; GH_TOKEN raises GitHub's rate limit.
pub fn run() -> Result<()> {
    let var = |name: &str| std::env::var(name).with_context(|| format!("{name} is not set"));
    let forge = Forge {
        base: format!("{}/api/v1/repos/{}", var("SERVER_URL")?, var("REPOSITORY")?),
        token: var("TOKEN")?,
    };
    eprintln!("Checking open pull requests");
    let mut page_starts = std::collections::BTreeSet::new();
    for page in 1..=100 {
        let pulls = forge.get(&format!("/pulls?state=open&limit=50&page={page}"))?;
        let pulls = pulls.as_array().context("no list of pull requests")?;
        if pulls.is_empty() {
            eprintln!("Pull request review complete");
            return Ok(());
        }
        let first = pulls[0]["number"].as_u64().context("pull request without number")?;
        anyhow::ensure!(page_starts.insert(first), "Forgejo repeated a pull request page");
        for pull in pulls {
            let number = pull["number"].as_u64().context("pull request without number")?;
            let files = forge.get(&format!("/pulls/{number}/files"))?;
            if files.as_array().into_iter().flatten().any(|f| f["filename"] == LOCK) {
                check_lock(&forge, pull, number)?;
                continue;
            }
            let body = pull["body"].as_str().unwrap_or_default();
            let example = files.as_array().into_iter().flatten().any(|f| f["filename"] == versions::EXAMPLE);
            let vms = if example { forge.changed_vms(pull)? } else { Vec::new() };
            let Some((level, text)) = assess(body, &vms) else { continue };
            if SECURITY.is_match(release_notes(body)) {
                forge.label_security(number)?;
            }
            match forge.comments(number)?.into_iter().find(|(_, body)| body.starts_with(COMMENT)) {
                None => {
                    forge.send("POST", &format!("/issues/{number}/comments"), &json!({"body": text}))?;
                }
                Some((id, old)) if old != text => {
                    forge.send("PATCH", &format!("/issues/comments/{id}"), &json!({"body": text}))?;
                }
                Some(_) => {}
            }
            println!("#{number}: {level}");
        }
    }
    anyhow::bail!("Exceeded 100 pull request pages")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(name: &str, old: &str, new: &str, kind: &str, file: &str, notes: &str) -> String {
        let section = if notes.is_empty() { String::new() } else { format!("### Release Notes\n{notes}\n") };
        format!("text\n<!-- update name={name} from={old} to={new} type={kind} file={file} -->\n{section}### Configuration\nbreaking\n")
    }

    #[test]
    fn a_patch_of_an_app_is_low() {
        let (level, text) = assess(&body("ghcr.io/hotio/bazarr", "1.6.3", "1.6.4", "patch", "flux/media/bazarr/deployment.yaml", "fixes"), &[]).unwrap();
        assert_eq!(level, "LOW");
        assert!(text.contains("deploys it"));
    }

    #[test]
    fn a_major_login_upgrade_is_high() {
        let (level, text) = assess(&body("ghcr.io/goauthentik/server", "2026.11.1", "2027.2.0", "major", "proxmox/infrastructure.tfvars.example", ""), &["authentik".to_string()]).unwrap();
        assert_eq!(level, "HIGH");
        assert!(text.contains("No release notes") && text.contains("infra sync-versions authentik"));
    }

    #[test]
    fn words_in_the_notes_raise_the_level_and_names_do_not_notify() {
        let (level, text) = assess(&body("recyclarr", "8.0.0", "8.0.1", "patch", "flux/media/setup/cron.yaml", "Breaking: thanks @someone"), &[]).unwrap();
        assert_eq!(level, "MEDIUM");
        assert!(!text.contains("@someone"));
        assert!(assess("a normal pull request", &[]).is_none());
    }

    fn commit(message: &str, parents: usize) -> Value {
        json!({"sha": "a".repeat(40), "commit": {"message": message}, "parents": vec![json!({}); parents]})
    }

    #[test]
    fn which_commits_are_security_fixes() {
        assert!(fix(&commit("[Backport release-26.11] openssl: 3.0.1 -> 3.0.2\n\nFixes CVE-2026-1234", 1)).unwrap().watched);
        assert!(fix(&commit("linux_6_18: 6.18.1 -> 6.18.2", 1)).unwrap().watched);
        assert!(!fix(&commit("gimp: fix CVE-2026-1111", 1)).unwrap().watched);
        assert!(fix(&commit("openssl: tidy up", 1)).is_none());
        assert!(fix(&commit("linux-firmware: 1 -> 2", 1)).is_none());
        assert!(fix(&commit("Merge: openssl security", 2)).is_none());
    }

    #[test]
    fn the_report_says_how_many_and_notifies_nobody_named() {
        let found = [fix(&commit("sudo: security fix by @someone", 1)).unwrap()];
        let report = security_report(&found, &"1".repeat(40), &"2".repeat(40), true);
        assert!(report.contains("watched packages (1)") && !report.contains("@someone"));
        assert!(security_report(&[], "1", "2", true).contains("No watched package changes flagged"));
    }
}
