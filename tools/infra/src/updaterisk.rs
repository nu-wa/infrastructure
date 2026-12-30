//! `infra update-risk`: comment on every open update pull request with how risky it is and what
//! merging it does. The update workflow runs it after Renovate.
//!
//! Rules only: how big the version jump is, what the component holds up, whether it keeps state,
//! and words in the release notes (breaking changes, and hints at changed env vars, flags, ports,
//! volumes, users and migrations). Missing notes are never reported as "nothing found": the
//! comment says the update could not be analysed. It also lists the repository files that mention
//! the component and a checklist to run after merging. Renovate writes one `<!-- update ... -->`
//! line per update into the description. A pull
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

static MARKER: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"<!-- update name=(\S+) from=(\S*) to=(\S*) type=(\S*) file=(\S+)(?: url=(\S*))? -->")
});
/// Components that keep data: a bad update may migrate it one way only.
static STATEFUL: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)ntfy|postgres|cloudnative|mariadb|mysql|redis|valkey|forgejo|harbor|mailu|mailarr|stalwart|victoria|vmsingle|vmalert|grafana|loki|garage|longhorn|authentik|clickhouse")
});
/// Kinds of change that break a deployment without a major version: pattern, what it is.
static HINTS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (r"\b[A-Z][A-Z0-9]{2,}_[A-Z0-9_]{2,}\b", "environment variables"),
        (r"(?:^|[\s`(])--[a-z][a-z0-9-]+", "command line flags"),
        (r"(?i)\bports?\b|\blisten", "ports"),
        (r"(?i)volume|mount|data dir|/var/lib|\buid\b|\bgid\b|user id|permission|\broot\b", "volumes, paths, users"),
        (r"(?i)migrat|schema|downgrad|database", "data migrations"),
        (r"(?i)renamed|now required|is required|must now|now defaults?|default(s)? (has |have )?changed|changed default", "renamed or required settings, new defaults"),
        (r"(?i)health|probe|readiness|liveness", "health checks"),
    ]
    .into_iter()
    .map(|(pattern, what)| (regex(pattern), what))
    .collect()
});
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
        ("cilium", 3, "all cluster networking and the service addresses", "Read Cilium's upgrade guide first. Flux upgrades the release from flux/cilium once merged."),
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
            commands.push("cargo build --release --manifest-path tools/infra/Cargo.toml".into());
            commands.push(format!("{infra} sync-versions {}", rest.join(" ")));
            commands.push(format!("INFRA_ADMIN=1 {infra} update {} --tfvars proxmox/infrastructure.tfvars", rest.join(" ")));
        }
        if vms.iter().any(|vm| vm == "talos") {
            commands.push(format!("{infra} cluster-upgrade"));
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

/// One update line Renovate wrote into a pull request.
struct Update<'a> {
    name: &'a str,
    old: &'a str,
    new: &'a str,
    kind: &'a str,
    file: &'a str,
    url: &'a str,
}

/// What is looked up outside the pull request description.
#[derive(Default)]
struct Extra {
    /// Release notes fetched by us when Renovate found none.
    notes: String,
    /// Repository files that mention the component.
    used_in: Vec<String>,
}

/// The lines of the notes that hint at config-affecting changes, per kind of change.
fn hints(notes: &str) -> Vec<(&'static str, Vec<String>)> {
    let mut found = Vec::new();
    for (pattern, what) in HINTS.iter() {
        let lines: Vec<String> = notes
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && pattern.is_match(line))
            .take(3)
            .map(|line| format!("> {}", quiet(line, 240)))
            .collect();
        if !lines.is_empty() {
            found.push((*what, lines));
        }
    }
    found
}

/// What to check after the merge: the things that broke before (a NetworkPolicy or a probe that no
/// longer fits, a pod that does not start, a migration).
fn checklist(updates: &[Update], stateful: bool, flux: bool) -> Vec<String> {
    let mut items = Vec::new();
    if flux {
        let names: Vec<&str> = updates.iter().map(|u| u.name.rsplit('/').next().unwrap_or(u.name)).collect();
        items.push(format!("- [ ] Flux applied the merge revision: `kubectl get kustomizations,helmreleases -A` (look for `{}`)", names.join("`, `")));
        items.push(format!("- [ ] The pods are Ready and not restarting: `kubectl get pods -A | grep -E '{}'`", names.join("|")));
        items.push("- [ ] No startup errors about unknown or missing settings in the logs (`kubectl logs`).".into());
        items.push("- [ ] Callers still reach it: a CiliumNetworkPolicy or NetworkPolicy that allows its port, the Service, the probe path and the user and volume paths still match the new version (`infra update-check` ran on this pull request).".into());
        items.push("- [ ] Hubble shows no new drops for it: `hubble observe --verdict DROPPED --namespace <namespace>`.".into());
    } else {
        items.push("- [ ] The next build or the VM update applies cleanly (`infra update ...` as listed above).".into());
    }
    if stateful {
        items.push("- [ ] Back up its data before merging; a migration may not roll back with a revert.".into());
    }
    items
}

/// The level and the comment for a pull request description, or nothing without markers.
fn assess(body: &str, vms: &[String], lookup: &dyn Fn(&str, &str, &str) -> Extra) -> Option<(&'static str, String)> {
    let mut updates: Vec<Update> = Vec::new();
    for found in MARKER.captures_iter(body) {
        let at = |i: usize| found.get(i).map_or("", |m| m.as_str());
        let update = Update { name: at(1), old: at(2), new: at(3), kind: at(4), file: at(5), url: at(6) };
        if !updates.iter().any(|u| (u.name, u.old, u.new, u.file) == (update.name, update.old, update.new, update.file)) {
            updates.push(update);
        }
    }
    if updates.is_empty() {
        return None;
    }
    let renovate_notes = release_notes(body);
    let (mut worst, mut rows, mut advice, mut effects) = (0, Vec::new(), Vec::new(), Vec::new());
    let (mut notes, mut used, mut links) = (renovate_notes.to_string(), Vec::new(), Vec::new());
    let mut stateful = false;
    let mut flux = false;
    let mut all_builds = true;
    for u in &updates {
        let (mut points, size) = jump(u.old, u.kind);
        all_builds &= matches!(u.kind, "digest" | "pin" | "pinDigest");
        let mut reasons = vec![size];
        let subject = format!("{} {}", u.name, u.file.strip_prefix("flux/").unwrap_or(u.file));
        if let Some((_, weight, why, what)) = COMPONENTS.iter().find(|(pattern, ..)| pattern.is_match(&subject)) {
            points += weight;
            reasons.push(why.to_string());
            let line = format!("- {what}");
            if !what.is_empty() && !advice.contains(&line) {
                advice.push(line);
            }
        } else if STATEFUL.is_match(&subject) {
            points += 2;
            reasons.push("keeps data: a migration may not roll back".into());
        }
        stateful |= STATEFUL.is_match(&subject);
        flux |= u.file.starts_with("flux/");
        worst = worst.max(points);
        rows.push(format!("| `{}` | `{}` → `{}` | {} |", u.name, u.old, u.new, reasons.join("; ")));
        let line = format!("- {}", effect(u.file, vms));
        if !effects.contains(&line) {
            effects.push(line);
        }
        let extra = lookup(u.name, u.new, u.url);
        if renovate_notes.trim().is_empty() && !extra.notes.is_empty() {
            notes += &format!("\n{}", extra.notes);
        }
        for file in extra.used_in {
            if !used.contains(&file) {
                used.push(file);
            }
        }
        if let Some(link) = release_link(u) {
            if !links.contains(&link) {
                links.push(link);
            }
        }
    }
    let analysed = !notes.trim().is_empty();
    let flagged: Vec<&str> = notes.lines().map(str::trim).filter(|line| WORDS.is_match(line)).collect();
    let config_hints = hints(&notes);
    if !flagged.is_empty() {
        worst += 2;
    }
    if !config_hints.is_empty() {
        worst += 1;
    }
    // A version change nobody could read about is never LOW: it may be the one that breaks.
    if !analysed && !all_builds {
        worst = worst.max(2);
    }
    let level = match worst {
        4.. => "HIGH",
        2.. => "MEDIUM",
        _ => "LOW",
    };

    let mut head = format!("## Risk: {level}");
    if !analysed && !all_builds {
        head += " (not analysed: no release notes could be read)";
    }
    let mut parts = vec![COMMENT.to_string(), head, String::new(), "| Update | Version | Why |".into(), "|---|---|---|".into()];
    parts.extend(rows);
    parts.extend([String::new(), "### Merging".into()]);
    parts.extend(effects);
    parts.push(String::new());
    if !links.is_empty() {
        parts.push("### Read first".into());
        parts.extend(links);
        parts.push(String::new());
    }
    if !used.is_empty() {
        parts.push("### Used by".into());
        parts.extend(used.iter().take(12).map(|f| format!("- `{f}`")));
        if used.len() > 12 {
            parts.push(format!("- ... and {} more", used.len() - 12));
        }
        parts.push(String::new());
    } else if flux {
        parts.extend(["### Used by".into(), "- No other file in `flux/` or `proxmox/` mentions it by name.".into(), String::new()]);
    }
    if !advice.is_empty() {
        parts.push("### Before and after".into());
        parts.extend(advice);
        parts.push(String::new());
    }
    parts.push("### After merging".into());
    parts.extend(checklist(&updates, stateful, flux));
    parts.push(String::new());
    if !flagged.is_empty() {
        let quoted: Vec<String> = flagged.iter().take(15).map(|line| format!("> {}", quiet(line, 300))).collect();
        parts.extend([format!("### Lines in the release notes to read ({})", flagged.len()), quoted.join("\n>\n"), String::new()]);
    }
    if !config_hints.is_empty() {
        parts.push("### Notes that touch configuration (check against our manifests)".into());
        for (what, lines) in config_hints {
            parts.push(format!("**{what}**"));
            parts.extend(lines);
            parts.push(String::new());
        }
    }
    if !analysed {
        if all_builds {
            parts.extend(["Same version, new build: there are no release notes to read.".into(), String::new()]);
        } else {
            parts.extend(["**Could not analyse: no release notes were found or fetched.** This is not a clean result. Read the changes upstream before merging.".into(), String::new()]);
        }
    } else if flagged.is_empty() {
        parts.extend(["The release notes mention no breaking-change keywords. That is a keyword search, not proof.".into(), String::new()]);
    }
    parts.push("Undo: revert the merge. This does not undo a database or storage migration.".into());
    Some((level, parts.join("\n")))
}

/// A link to the changelog, if the upstream is known.
fn release_link(u: &Update) -> Option<String> {
    if u.url.starts_with("https://github.com/") {
        return Some(format!("- `{}`: <{}/releases>", u.name, u.url.trim_end_matches('/')));
    }
    if u.url.starts_with("https://") {
        return Some(format!("- `{}`: <{}>", u.name, u.url));
    }
    None
}

/// Release notes from GitHub for a public upstream, when Renovate found none. Only the public
/// upstream's name and the version leave the machine.
fn fetch_notes(url: &str, version: &str) -> String {
    let Some(repo) = url.strip_prefix("https://github.com/") else { return String::new() };
    let repo = repo.trim_end_matches('/').trim_end_matches(".git");
    if repo.split('/').count() != 2 {
        return String::new();
    }
    let token = std::env::var("GH_TOKEN").unwrap_or_default();
    for tag in [format!("v{version}"), version.to_string()] {
        let mut request = ureq::get(&format!("https://api.github.com/repos/{repo}/releases/tags/{tag}"))
            .set("Accept", "application/vnd.github+json")
            .set("User-Agent", "update-risk")
            .timeout(std::time::Duration::from_secs(20));
        if !token.is_empty() {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let Ok(response) = request.call() else { continue };
        if let Some(text) = response.into_json::<Value>().ok().as_ref().and_then(|a| a["body"].as_str()) {
            return text.chars().take(20000).collect();
        }
    }
    String::new()
}

/// Files under flux/ and proxmox/ that mention the image or chart, found by its last two path
/// segments (`binwiederhier/ntfy`).
fn used_in(root: &std::path::Path, name: &str) -> Vec<String> {
    let segments: Vec<&str> = name.split('/').collect();
    let needle = segments[segments.len().saturating_sub(2)..].join("/");
    let mut found = Vec::new();
    let mut stack = vec![root.join("flux"), root.join("proxmox")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let skip = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.') || n == "target");
            if skip {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.metadata().is_ok_and(|m| m.len() < 1_000_000)
                && std::fs::read_to_string(&path).is_ok_and(|text| text.contains(&needle))
            {
                if let Ok(relative) = path.strip_prefix(root) {
                    found.push(relative.display().to_string());
                }
            }
        }
    }
    found.sort();
    found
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
    let head = if watched.is_empty() && !complete {
        "## Could not analyse every nixpkgs commit".to_string()
    } else if watched.is_empty() {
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

/// The comment when the nixpkgs comparison could not be read at all.
fn unknown_report(old: &str, new: &str, why: &str) -> String {
    let short = |rev: &str| rev.chars().take(12).collect::<String>();
    format!(
        "{SECURITY_COMMENT}\n## Security review: could not analyse\n\nnixpkgs `{}` → `{}`.\n\nThe comparison could not be read ({}). This is **not** a clean result: treat the lock update as unreviewed and read the nixpkgs changes by hand.",
        short(old),
        short(new),
        quiet(why, 200)
    )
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
        // Forgejo returns the entire comment thread from this endpoint.
        let result = self.get(&format!("/issues/{number}/comments"))?;
        let comments = result.as_array().context("no list of comments")?;
        Ok(comments.iter().filter_map(|c| Some((c["id"].as_u64()?, c["body"].as_str()?.to_string()))).collect())
    }

    fn label_security(&self, number: u64) -> Result<()> {
        self.add_label(number, "security", "#d73a4a")
    }

    fn add_label(&self, number: u64, name: &str, color: &str) -> Result<()> {
        let labels = self.get("/labels?limit=50")?;
        let known = labels.as_array().into_iter().flatten().find(|l| l["name"] == name).and_then(|l| l["id"].as_u64());
        let id = match known {
            Some(id) => id,
            None => self.send("POST", "/labels", &json!({"name": name, "color": color}))?["id"]
                .as_u64()
                .context("the new label has no id")?,
        };
        self.send("POST", &format!("/issues/{number}/labels"), &json!({"labels": [id]}))?;
        Ok(())
    }

    /// Exactly one `risk:*` label: the current level, the others removed.
    fn label_risk(&self, number: u64, level: &str) -> Result<()> {
        let want = format!("risk:{}", level.to_lowercase());
        let current = self.get(&format!("/issues/{number}/labels"))?;
        let names: Vec<(u64, String)> = current
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| Some((l["id"].as_u64()?, l["name"].as_str()?.to_string())))
            .collect();
        for (id, name) in &names {
            if name.starts_with("risk:") && *name != want {
                eprintln!("Forgejo DELETE label {name} on #{number}");
                self.request("DELETE", &format!("/issues/{number}/labels/{id}")).call().with_context(|| format!("remove {name}"))?;
            }
        }
        if names.iter().any(|(_, name)| *name == want) {
            return Ok(());
        }
        let color = match level {
            "HIGH" => "#d73a4a",
            "MEDIUM" => "#fbca04",
            _ => "#0e8a16",
        };
        self.add_label(number, &want, color)
    }

    /// Create the comment that starts with `marker`, or update it when the text changed.
    fn upsert(&self, number: u64, marker: &str, text: &str) -> Result<()> {
        match self.comments(number)?.into_iter().rev().find(|(_, body)| body.starts_with(marker)) {
            None => {
                self.send("POST", &format!("/issues/{number}/comments"), &json!({"body": text}))?;
            }
            Some((id, old)) if old != text => {
                self.send("PATCH", &format!("/issues/comments/{id}"), &json!({"body": text}))?;
            }
            Some(_) => {}
        }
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
    let (commits, complete) = match nixpkgs_commits(&old, &new) {
        Ok(found) => found,
        Err(error) => {
            // Never a clean-looking comment when nothing could be read.
            let report = unknown_report(&old, &new, &format!("{error:#}"));
            forge.label_security(number)?;
            forge.label_risk(number, "MEDIUM")?;
            forge.upsert(number, SECURITY_COMMENT, &report)?;
            println!("#{number}: could not analyse");
            return Ok(());
        }
    };
    let fixes: Vec<Fix> = commits.iter().filter_map(fix).collect();
    let urgent: Vec<&str> = fixes.iter().filter(|f| f.watched).map(|f| f.sha.as_str()).collect();
    let report = security_report(&fixes, &old, &new, complete);
    if !urgent.is_empty() || !complete {
        forge.label_security(number)?;
    }
    forge.label_risk(number, if urgent.is_empty() && complete { "LOW" } else { "HIGH" })?;
    forge.upsert(number, SECURITY_COMMENT, &report)?;
    println!("#{number}: {} watched security fixes", urgent.len());
    Ok(())
}

/// Needs SERVER_URL, REPOSITORY and TOKEN; GH_TOKEN raises GitHub's rate limit; REPO_DIR (default
/// `.`) is a checkout of the repository, which tells what uses each component. One failing pull
/// request does not stop the others: the run fails at the end.
pub fn run() -> Result<()> {
    let var = |name: &str| std::env::var(name).with_context(|| format!("{name} is not set"));
    let forge = Forge {
        base: format!("{}/api/v1/repos/{}", var("SERVER_URL")?, var("REPOSITORY")?),
        token: var("TOKEN")?,
    };
    let root = std::path::PathBuf::from(std::env::var("REPO_DIR").unwrap_or_else(|_| ".".into()));
    eprintln!("Checking open pull requests");
    let mut failures = Vec::new();
    let mut page_starts = std::collections::BTreeSet::new();
    for page in 1..=100 {
        let pulls = forge.get(&format!("/pulls?state=open&limit=50&page={page}"))?;
        let pulls = pulls.as_array().context("no list of pull requests")?;
        if pulls.is_empty() {
            eprintln!("Pull request review complete");
            anyhow::ensure!(failures.is_empty(), "could not review: {}", failures.join("; "));
            return Ok(());
        }
        let first = pulls[0]["number"].as_u64().context("pull request without number")?;
        anyhow::ensure!(page_starts.insert(first), "Forgejo repeated a pull request page");
        for pull in pulls {
            let number = pull["number"].as_u64().context("pull request without number")?;
            if let Err(error) = review(&forge, &root, pull, number) {
                eprintln!("#{number}: {error:#}");
                failures.push(format!("#{number}"));
            }
        }
    }
    anyhow::bail!("Exceeded 100 pull request pages")
}

fn review(forge: &Forge, root: &std::path::Path, pull: &Value, number: u64) -> Result<()> {
    let files = forge.get(&format!("/pulls/{number}/files"))?;
    if files.as_array().into_iter().flatten().any(|f| f["filename"] == LOCK) {
        return check_lock(forge, pull, number);
    }
    let body = pull["body"].as_str().unwrap_or_default();
    let example = files.as_array().into_iter().flatten().any(|f| f["filename"] == versions::EXAMPLE);
    let vms = if example { forge.changed_vms(pull)? } else { Vec::new() };
    let lookup = |name: &str, version: &str, url: &str| Extra { notes: fetch_notes(url, version), used_in: used_in(root, name) };
    let Some((level, text)) = assess(body, &vms, &lookup) else { return Ok(()) };
    if SECURITY.is_match(release_notes(body)) {
        forge.label_security(number)?;
    }
    forge.label_risk(number, level)?;
    forge.upsert(number, COMMENT, &text)?;
    println!("#{number}: {level}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str, _: &str, _: &str) -> Extra {
        Extra::default()
    }

    fn body(name: &str, old: &str, new: &str, kind: &str, file: &str, notes: &str) -> String {
        let section = if notes.is_empty() { String::new() } else { format!("### Release Notes\n{notes}\n") };
        format!("text\n<!-- update name={name} from={old} to={new} type={kind} file={file} -->\n{section}### Configuration\nbreaking\n")
    }

    #[test]
    fn a_patch_of_an_app_is_low() {
        let (level, text) = assess(&body("ghcr.io/hotio/bazarr", "1.6.3", "1.6.4", "patch", "flux/media/bazarr/deployment.yaml", "fixes"), &[], &none).unwrap();
        assert_eq!(level, "LOW");
        assert!(text.contains("deploys it"));
    }

    #[test]
    fn a_major_login_upgrade_is_high() {
        let (level, text) = assess(&body("ghcr.io/goauthentik/server", "2026.11.1", "2027.2.0", "major", "proxmox/infrastructure.tfvars.example", ""), &["authentik".to_string()], &none).unwrap();
        assert_eq!(level, "HIGH");
        assert!(text.contains("Could not analyse") && text.contains("infra sync-versions authentik"));
    }

    #[test]
    fn words_in_the_notes_raise_the_level_and_names_do_not_notify() {
        let (level, text) = assess(&body("recyclarr", "8.0.0", "8.0.1", "patch", "flux/media/setup/cron.yaml", "Breaking: thanks @someone"), &[], &none).unwrap();
        assert_eq!(level, "MEDIUM");
        assert!(!text.contains("@someone"));
        assert!(assess("a normal pull request", &[], &none).is_none());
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

    #[test]
    fn missing_notes_are_not_a_clean_result() {
        let (level, text) = assess(&body("binwiederhier/ntfy", "v2.39.0", "v2.40.0", "minor", "flux/ntfy/ntfy.yaml", ""), &[], &none).unwrap();
        assert_eq!(level, "MEDIUM");
        assert!(text.contains("not analysed") && text.contains("Could not analyse"));
        assert!(!text.contains("mention no breaking"));
        // A new digest of the same version has nothing to read.
        let (level, _) = assess(&body("alpine", "3.20", "3.20", "digest", "flux/x/y.yaml", ""), &[], &none).unwrap();
        assert_eq!(level, "LOW");
    }

    #[test]
    fn stateful_apps_and_config_hints_raise_the_level() {
        let notes = "- NTFY_AUTH_FILE was renamed to NTFY_AUTH_FILE_PATH\n- the server now listens on port 9090\n- runs as uid 1001";
        let (level, text) = assess(&body("binwiederhier/ntfy", "v2.39.0", "v2.40.0", "minor", "flux/ntfy/ntfy.yaml", notes), &[], &none).unwrap();
        assert_eq!(level, "HIGH");
        assert!(text.contains("environment variables") && text.contains("ports") && text.contains("volumes, paths, users"));
        assert!(text.contains("Back up its data"));
        assert!(!text.contains("Could not analyse"));
    }

    #[test]
    fn the_comment_lists_what_uses_the_component() {
        let lookup = |_: &str, _: &str, _: &str| Extra { notes: "fixes".into(), used_in: vec!["flux/ntfy/ntfy.yaml".into(), "flux/ntfy/network.yaml".into()] };
        let (_, text) = assess(&body("binwiederhier/ntfy", "v2.39.0", "v2.39.1", "patch", "flux/ntfy/ntfy.yaml", ""), &[], &lookup).unwrap();
        assert!(text.contains("### Used by") && text.contains("`flux/ntfy/network.yaml`"));
        assert!(text.contains("### After merging") && text.contains("- [ ]"));
    }

    #[test]
    fn the_marker_works_with_and_without_a_url() {
        let with = "<!-- update name=a/b from=1 to=2 type=minor file=flux/x.yaml url=https://github.com/a/b -->";
        let (_, text) = assess(with, &[], &none).unwrap();
        assert!(text.contains("<https://github.com/a/b/releases>"));
        assert!(assess("<!-- update name=a/b from=1 to=2 type=minor file=flux/x.yaml -->", &[], &none).is_some());
    }

    #[test]
    fn an_unreadable_lock_comparison_is_unknown_not_clean() {
        assert!(security_report(&[], "1", "2", false).contains("Could not analyse"));
        let report = unknown_report("1", "2", "rate limited @someone");
        assert!(report.contains("could not analyse") && !report.contains("No watched") && !report.contains("@someone"));
    }

    #[test]
    fn finding_users_of_a_component() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("flux/ntfy")).unwrap();
        std::fs::write(dir.path().join("flux/ntfy/ntfy.yaml"), "image: binwiederhier/ntfy:v1").unwrap();
        std::fs::write(dir.path().join("flux/ntfy/other.yaml"), "image: nothing").unwrap();
        assert_eq!(used_in(dir.path(), "docker.io/binwiederhier/ntfy"), vec!["flux/ntfy/ntfy.yaml".to_string()]);
    }
}
