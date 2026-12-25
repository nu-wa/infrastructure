//! `infra rotate`: replace secrets from one file of NAME=value lines.
//!
//! Every encrypted file a value lives in is changed together, and nothing is written unless all of
//! them can be. Values are never printed or passed as command arguments.
use crate::apps::{feed, public_key, random};
use crate::config::repo_root;
use crate::prodsecrets::parse_env;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Copy, PartialEq)]
enum From {
    /// Any random value will do: the template says `generate`.
    Random,
    /// As `Random`, but changing it has a cost, so the template leaves it empty.
    Costly,
    /// Issued somewhere else; paste it.
    Outside,
}

/// Name, where it comes from, and what to know before changing it.
const ITEMS: &[(&str, From, &str)] = &[
    ("MAILU_DB_PASSWORD", From::Random, "Mail database. Mail is down until its pods have restarted."),
    ("KSBH_DB_PASSWORD", From::Random, "ksbh's database."),
    ("KSBH_OIDC_SECRET", From::Random, "ksbh's login with Authentik."),
    ("GRAFANA_OIDC_SECRET", From::Random, "Grafana's login with Authentik."),
    ("MEDIA_LDAP_PASSWORD", From::Random, "Jellyfin's account in Authentik."),
    ("POW_SECRET", From::Random, "ksbh's proof of work. Visitors solve it again."),
    ("GARAGE_METRICS_TOKEN", From::Random, "How Grafana's collector reads Garage."),
    ("MAILU_SECRET_KEY", From::Random, "Signs webmail sessions: everyone signs in again."),
    ("SONARR_API_KEY", From::Random, "Also update phone apps that use these six keys."),
    ("RADARR_API_KEY", From::Random, ""),
    ("PROWLARR_API_KEY", From::Random, ""),
    ("SABNZBD_API_KEY", From::Random, ""),
    ("BAZARR_API_KEY", From::Random, ""),
    ("SEERR_API_KEY", From::Random, ""),
    ("SEARXNG_SECRET", From::Random, "The job app's search engine."),
    ("MAILU_ADMIN_PASSWORD", From::Costly, "admin@ mailbox. Needs one more command, printed after."),
    ("GRAFANA_ADMIN_PASSWORD", From::Costly, "Grafana's local admin. Needs one more command, printed after."),
    ("JOB_KEY_ENCRYPTION_SECRET", From::Costly, "BREAKS: API keys users saved in the job app become unreadable,\nand its promo codes and device cookies stop working."),
    ("OVH_APPLICATION_KEY", From::Outside, "DNS certificates in the cluster. Set all three OVH values."),
    ("OVH_APPLICATION_SECRET", From::Outside, ""),
    ("OVH_CONSUMER_KEY", From::Outside, ""),
    ("GARAGE_BACKUP_KEY_ID", From::Outside, "Longhorn's key, made with `garage key create`. Set both."),
    ("GARAGE_BACKUP_SECRET_KEY", From::Outside, ""),
    ("REGISTRY_HOST", From::Outside, "Image pull login (Harbor robot account). Set all three."),
    ("REGISTRY_USER", From::Outside, ""),
    ("REGISTRY_PASSWORD", From::Outside, ""),
    ("PROTON_SABNZBD_CONF", From::Outside, "Path of a new WireGuard file downloaded from Proton."),
    ("PROTON_PROWLARR_CONF", From::Outside, "Path of a second one."),
    ("JOB_GOOGLE_GENERATIVE_AI_API_KEY", From::Outside, "The job app's keys, from each provider."),
    ("JOB_OPENROUTER_API_KEY", From::Outside, ""),
    ("JOB_ANTHROPIC_API_KEY", From::Outside, ""),
    ("JOB_BRAVE_SEARCH_API_KEY", From::Outside, ""),
    ("JOB_STRIPE_SECRET_KEY", From::Outside, ""),
    ("JOB_STRIPE_WEBHOOK_SECRET", From::Outside, ""),
    ("JOB_SMTP_PASS", From::Outside, "Change the mailbox password in Mailu first."),
];

fn item(name: &str) -> Option<(From, &'static str)> {
    ITEMS.iter().find(|i| i.0 == name).map(|i| (i.1, i.2))
}

pub fn default_file() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var("HOME").context("HOME is not set")?).join(".config/infrastructure/rotate.env"))
}

fn template_text() -> String {
    let mut text = String::from(
        "# Secrets to rotate. Empty: kept. `generate`: a new random value. Anything else is used as is.\n\
         # Then: infra rotate apply --dry-run, and infra rotate apply.\n\
         # This file holds secrets once filled: delete it afterwards.\n",
    );
    for (name, from, note) in ITEMS {
        if !note.is_empty() {
            text += "\n";
            for line in note.lines() {
                text += &format!("# {line}\n");
            }
        }
        text += &format!("{name}={}\n", if *from == From::Random { "generate" } else { "" });
    }
    text
}

pub fn template(file: &Path) -> Result<()> {
    fs::create_dir_all(file.parent().context("directory")?)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
        .with_context(|| format!("create {} (an existing file is never overwritten)", file.display()))?
        .write_all(template_text().as_bytes())?;
    println!("{}: written. Fill it in, then: infra rotate apply --dry-run", file.display());
    Ok(())
}

struct Ctx {
    root: PathBuf,
    /// Key for the repository's files; sops' own default when `None`.
    repo_key: Option<PathBuf>,
    /// Key and per-VM keys for `proxmox/secrets`.
    admin_key: PathBuf,
    vm_keys: PathBuf,
}

/// The encrypted files opened so far, decrypted, in memory only.
struct Files<'a> {
    ctx: &'a Ctx,
    /// Kubernetes manifests: one value per YAML document.
    manifests: BTreeMap<String, Vec<Value>>,
    /// Production VM and identity files, by role ("" is identity).
    vms: BTreeMap<String, Value>,
    job_env: Option<String>,
    /// Old and new form of each replaced value, never the value itself.
    shapes: BTreeSet<String>,
}

fn sops(ctx: &Ctx, key: Option<&Path>) -> Command {
    let mut command = Command::new("sops");
    command.current_dir(&ctx.root).stderr(Stdio::inherit());
    if let Some(key) = key {
        command.env("SOPS_AGE_KEY_FILE", key);
    }
    command
}

fn run(mut command: Command, input: Option<&[u8]>, what: &str) -> Result<Vec<u8>> {
    command.stdout(Stdio::piped());
    let output = match input {
        Some(input) => feed(command, input)?,
        None => command.output().context("run sops")?,
    };
    if !output.status.success() {
        bail!("{what} failed");
    }
    Ok(output.stdout)
}

fn vm_file(role: &str) -> String {
    if role.is_empty() {
        "proxmox/secrets/identity.sops.yaml".into()
    } else {
        format!("proxmox/secrets/vms/{role}.sops.yaml")
    }
}

fn base64(data: &[u8]) -> Result<String> {
    let mut command = Command::new("base64");
    command.arg("-w0").stdout(Stdio::piped());
    let output = feed(command, data)?;
    if !output.status.success() {
        bail!("base64 failed");
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn unbase64(data: &str) -> Result<String> {
    let mut command = Command::new("base64");
    command.arg("-d").stdout(Stdio::piped());
    let output = feed(command, data.as_bytes())?;
    if !output.status.success() {
        bail!("a value is not valid base64");
    }
    String::from_utf8(output.stdout).context("a value is not text")
}

impl Files<'_> {
    fn manifest(&mut self, path: &str) -> Result<&mut Vec<Value>> {
        if !self.manifests.contains_key(path) {
            let mut command = sops(self.ctx, self.ctx.repo_key.as_deref());
            command.args(["--decrypt", "--input-type", "yaml", "--output-type", "yaml", path]);
            let text = run(command, None, &format!("decrypting {path}"))?;
            let docs = serde_yaml::Deserializer::from_slice(&text)
                .map(|doc| Value::deserialize(doc).map_err(|_| anyhow::anyhow!("{path} is not the expected YAML")))
                .collect::<Result<Vec<_>>>()?;
            self.manifests.insert(path.to_string(), docs);
        }
        Ok(self.manifests.get_mut(path).expect("just inserted"))
    }

    /// The Secret holding `key`, and whether it is under `data` (base64) or `stringData`.
    fn field(&mut self, path: &str, secret: &str, key: &str) -> Result<(&mut Value, bool)> {
        for doc in self.manifest(path)? {
            if doc["metadata"]["name"] != secret {
                continue;
            }
            for (section, encoded) in [("stringData", false), ("data", true)] {
                if doc[section].get(key).is_some() {
                    return Ok((&mut doc[section][key], encoded));
                }
            }
        }
        bail!("{path}: no {key} in the Secret {secret}")
    }

    fn get(&mut self, path: &str, secret: &str, key: &str) -> Result<String> {
        let (value, encoded) = self.field(path, secret, key)?;
        let text = value.as_str().with_context(|| format!("{path}: {key} is not text"))?;
        if encoded { unbase64(text) } else { Ok(text.to_string()) }
    }

    fn compare(&mut self, place: String, old: &str, new: &str) {
        self.shapes.insert(format!("  {place}: was {}, becomes {}", shape(old), shape(new)));
    }

    fn set(&mut self, path: &str, secret: &str, key: &str, new: &str) -> Result<()> {
        // A database URL holds more than the password, and a login file is JSON.
        if key != "postgres-url" && key != ".dockerconfigjson" {
            let old = self.get(path, secret, key)?;
            self.compare(format!("{path} {key}"), &old, new);
        }
        let (value, encoded) = self.field(path, secret, key)?;
        *value = json!(if encoded { base64(new.as_bytes())? } else { new.to_string() });
        Ok(())
    }

    /// A Secret Flux applies, and the copy `prod-secrets` made of it, if there is one.
    fn cluster(&mut self, name: &str, key: &str, change: &dyn Fn(&str) -> Result<String>) -> Result<()> {
        for path in [format!("secrets/{name}.yaml"), format!("proxmox/secrets/kubernetes/{name}.yaml")] {
            if path.starts_with("proxmox") && !self.ctx.root.join(&path).is_file() {
                continue;
            }
            let new = change(&self.get(&path, name, key)?)?;
            self.set(&path, name, key, &new)?;
        }
        Ok(())
    }

    fn vm(&mut self, role: &str) -> Result<&mut Value> {
        if !self.vms.contains_key(role) {
            let file = vm_file(role);
            let mut command = sops(self.ctx, Some(&self.ctx.admin_key));
            command.args(["--decrypt", "--output-type", "json", &file]);
            let text = run(command, None, &format!("decrypting {file}"))?;
            let value = serde_json::from_slice(&text).map_err(|_| anyhow::anyhow!("{file} is not the expected data"))?;
            self.vms.insert(role.to_string(), value);
        }
        Ok(self.vms.get_mut(role).expect("just inserted"))
    }

    fn set_vm(&mut self, role: &str, key: &str, new: &str) -> Result<()> {
        let value = self.vm(role)?;
        let Some(old) = value[key].as_str().map(str::to_string) else {
            bail!("{}: no {key}", vm_file(role));
        };
        value[key] = json!(new);
        self.compare(format!("{} {key}", vm_file(role)), &old, new);
        Ok(())
    }

    /// Change one `NAME = value` line of a file held as a single value.
    fn set_vm_line(&mut self, role: &str, key: &str, name: &str, line: &str) -> Result<()> {
        let value = self.vm(role)?;
        let text = value[key].as_str().with_context(|| format!("{}: no {key}", vm_file(role)))?;
        let old = assigned(text, name).to_string();
        let new = replace_line(text, name, line).with_context(|| format!("{}: no {name} in {key}", vm_file(role)))?;
        value[key] = json!(new);
        self.compare(format!("{} {name}", vm_file(role)), &old, assigned(line, name));
        Ok(())
    }

    fn set_job(&mut self, key: &str, new: &str) -> Result<()> {
        if self.job_env.is_none() {
            let mut command = sops(self.ctx, self.ctx.repo_key.as_deref());
            command.args(["--decrypt", "--input-type", "dotenv", "--output-type", "dotenv", "flux/job/job.env"]);
            self.job_env = Some(String::from_utf8(run(command, None, "decrypting flux/job/job.env")?)?);
        }
        let text = self.job_env.as_deref().expect("just read");
        let old = assigned(text, key).to_string();
        let new_value = new;
        let new = replace_line(text, key, &format!("{key}={new}")).with_context(|| format!("flux/job/job.env has no {key}"))?;
        self.job_env = Some(new);
        self.compare(format!("flux/job/job.env {key}"), &old, new_value);
        Ok(())
    }

    /// Encrypt everything that was opened, then write it all.
    fn save(&self) -> Result<Vec<String>> {
        let mut out: Vec<(String, Vec<u8>)> = Vec::new();
        let encrypt_repo = |path: &str, kind: &str, plain: &[u8]| {
            let mut command = sops(self.ctx, self.ctx.repo_key.as_deref());
            command.args(["--encrypt", "--input-type", kind, "--output-type", kind, "--filename-override", path, "/dev/stdin"]);
            run(command, Some(plain), &format!("encrypting {path}"))
        };
        for (path, docs) in &self.manifests {
            let text = docs.iter().map(serde_yaml::to_string).collect::<Result<Vec<_>, _>>()?.join("---\n");
            out.push((path.clone(), encrypt_repo(path, "yaml", text.as_bytes())?));
        }
        if let Some(text) = &self.job_env {
            out.push(("flux/job/job.env".into(), encrypt_repo("flux/job/job.env", "dotenv", text.as_bytes())?));
        }
        for (role, value) in &self.vms {
            let file = vm_file(role);
            let mut recipients = vec![public_key(&self.ctx.admin_key)?];
            if !role.is_empty() {
                recipients.push(public_key(&self.ctx.vm_keys.join(format!("{role}.txt")))?);
            }
            let mut command = sops(self.ctx, None);
            command
                .args(["--config", "/dev/null", "--encrypt", "--input-type", "json", "--output-type", "yaml", "--age"])
                .arg(recipients.join(","))
                .arg("/dev/stdin");
            out.push((file.clone(), run(command, Some(value.to_string().as_bytes()), &format!("encrypting {file}"))?));
        }
        for (path, content) in &out {
            fs::write(self.ctx.root.join(path), content).with_context(|| format!("write {path}"))?;
        }
        Ok(out.into_iter().map(|(path, _)| path).collect())
    }
}

/// What a value looks like: its length and kind of characters.
fn shape(value: &str) -> String {
    let kind = if value.is_empty() {
        return "empty".into();
    } else if value.chars().all(|c| c.is_ascii_hexdigit()) {
        "hexadecimal"
    } else if value.chars().all(|c| c.is_ascii_alphanumeric()) {
        "letters and digits"
    } else {
        "with symbols"
    };
    format!("{} characters {kind}", value.chars().count())
}

/// The value the line assigning `name` gives it, without quotes.
fn assigned<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == name)
        .map_or("", |(_, value)| value.trim().trim_matches('"'))
}

/// Replace the line that assigns `name`; `None` if there is none.
fn replace_line(text: &str, name: &str, line: &str) -> Option<String> {
    let mut found = false;
    let mut new = text
        .lines()
        .map(|old| {
            if old.split_once('=').is_some_and(|(key, _)| key.trim() == name) {
                found = true;
                line.to_string()
            } else {
                old.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.ends_with('\n') {
        new.push('\n');
    }
    found.then_some(new)
}

/// The values to change: `generate` resolved, mistakes refused before any file is opened.
fn values(input: &str) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (name, value) in parse_env(input) {
        let Some((from, _)) = item(&name) else { bail!("unknown name {name}") };
        if value.is_empty() {
            continue;
        }
        let value = if value == "generate" {
            if from == From::Outside {
                bail!("{name} is issued elsewhere and cannot be generated");
            }
            match name.as_str() {
                // Mailu wants 16 characters.
                "MAILU_SECRET_KEY" => random(&["-hex", "8"])?,
                n if n.ends_with("_API_KEY") => random(&["-hex", "16"])?,
                _ => random(&["-hex", "32"])?,
            }
        } else {
            value
        };
        // These end up inside URLs, configuration files and env lines.
        if from != From::Outside && !value.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c)) {
            bail!("{name}: use only letters, digits and - _ . +");
        }
        out.insert(name, value);
    }
    let groups: [&[&str]; 3] = [
        &["OVH_APPLICATION_KEY", "OVH_APPLICATION_SECRET", "OVH_CONSUMER_KEY"],
        &["REGISTRY_HOST", "REGISTRY_USER", "REGISTRY_PASSWORD"],
        &["GARAGE_BACKUP_KEY_ID", "GARAGE_BACKUP_SECRET_KEY"],
    ];
    for group in groups {
        let set = group.iter().filter(|n| out.contains_key(**n)).count();
        if set != 0 && set != group.len() {
            bail!("set all of {} together", group.join(", "));
        }
    }
    Ok(out)
}

fn change(files: &mut Files, name: &str, new: &str, all: &BTreeMap<String, String>) -> Result<()> {
    let keep = |_: &str| Ok(new.to_string());
    match name {
        "MAILU_DB_PASSWORD" => {
            for key in ["password", "roundcube-db-password"] {
                files.set("secrets/pgsql-auths.yaml", "pgsql-mailu", key, new)?;
            }
            files.set_vm("database", "mailu_password", new)?;
        }
        "KSBH_DB_PASSWORD" => {
            files.set_vm("database", "ksbh_password", new)?;
            files.cluster("ksbh-postgres", "postgres-url", &|url| {
                // postgres://ksbh:<password>@host:port/database
                let (start, rest) = url.split_once("://ksbh:").context("the ksbh database URL is not as expected")?;
                let (_, host) = rest.rsplit_once('@').context("the ksbh database URL is not as expected")?;
                Ok(format!("{start}://ksbh:{new}@{host}"))
            })?;
        }
        "KSBH_OIDC_SECRET" | "GRAFANA_OIDC_SECRET" | "MEDIA_LDAP_PASSWORD" => {
            let (identity, variable, secret, key) = match name {
                "KSBH_OIDC_SECRET" => ("ksbh_client_secret", "KSBH_OIDC_CLIENT_SECRET", "ksbh-oidc", "client_secret"),
                "GRAFANA_OIDC_SECRET" => ("grafana_client_secret", "GRAFANA_OIDC_CLIENT_SECRET", "grafana-oidc", "client_secret"),
                _ => ("media_ldap_password", "MEDIA_LDAP_PASSWORD", "jellyfin-ldap", "password"),
            };
            files.set_vm("", identity, new)?;
            files.set_vm_line("authentik", "oidc_env", variable, &format!("{variable}={new}"))?;
            files.cluster(secret, key, &keep)?;
        }
        "POW_SECRET" => {
            files.set_vm("", "proof_of_work_secret", new)?;
            files.cluster("ksbh-pow", "secret", &keep)?;
        }
        "GARAGE_METRICS_TOKEN" => {
            files.set_vm_line("garage", "garage_toml", "metrics_token", &format!("metrics_token = \"{new}\""))?;
            files.cluster("garage-metrics", "token", &keep)?;
        }
        "MAILU_SECRET_KEY" => files.set("secrets/mailu-secrets.yaml", "mailu-secrets", "secret-key", new)?,
        "MAILU_ADMIN_PASSWORD" => files.set("secrets/mailu-secrets.yaml", "mailu-secrets", "admin-account-password", new)?,
        "GRAFANA_ADMIN_PASSWORD" => files.set("secrets/grafana.yaml", "grafana", "admin-password", new)?,
        n if n.ends_with("_API_KEY") && !n.starts_with("JOB_") => files.set("secrets/media-keys.yaml", "media-keys", n, new)?,
        "SEARXNG_SECRET" => files.set("flux/job/keys.yaml", "job-keys", "SEARXNG_SECRET", new)?,
        "JOB_KEY_ENCRYPTION_SECRET" => files.set("flux/job/keys.yaml", "job-keys", "KEY_ENCRYPTION_SECRET", new)?,
        "OVH_APPLICATION_KEY" | "OVH_APPLICATION_SECRET" | "OVH_CONSUMER_KEY" => {
            files.set("secrets/ovh-credentials.yaml", "ovh-credentials", name, new)?
        }
        "GARAGE_BACKUP_KEY_ID" => files.set("secrets/garage-access.yaml", "s3-garage-access", "AWS_ACCESS_KEY_ID", new)?,
        "GARAGE_BACKUP_SECRET_KEY" => files.set("secrets/garage-access.yaml", "s3-garage-access", "AWS_SECRET_ACCESS_KEY", new)?,
        "REGISTRY_PASSWORD" => {
            let (path, secret, key) = ("secrets/flux-image-auth.yaml", "flux-image-update-registry-auth", ".dockerconfigjson");
            let mut config: Value = serde_json::from_str(&files.get(path, secret, key)?)
                .map_err(|_| anyhow::anyhow!("{path}: not a registry login file"))?;
            let (host, user) = (&all["REGISTRY_HOST"], &all["REGISTRY_USER"]);
            let auths = config["auths"].as_object_mut().with_context(|| format!("{path}: no auths"))?;
            if !auths.contains_key(host) {
                let known = auths.keys().cloned().collect::<Vec<_>>().join(", ");
                bail!("REGISTRY_HOST {host} is not in {path}, which has: {known}");
            }
            let auth = base64(format!("{user}:{new}").as_bytes())?;
            auths.insert(host.clone(), json!({"username": user, "password": new, "auth": auth}));
            files.set(path, secret, key, &config.to_string())?;
        }
        "REGISTRY_HOST" | "REGISTRY_USER" => {}
        "PROTON_SABNZBD_CONF" | "PROTON_PROWLARR_CONF" => {
            let conf = fs::read_to_string(new).with_context(|| format!("read the file named by {name}"))?;
            if !conf.contains("[Interface]") || !conf.contains("PrivateKey") {
                bail!("{name} is not a WireGuard configuration");
            }
            let secret = if name == "PROTON_SABNZBD_CONF" { "proton-sabn" } else { "proton-prowlarr" };
            files.set("secrets/proton.yaml", secret, "wg0.conf", &conf)?;
        }
        n => match n.strip_prefix("JOB_") {
            Some(key) => files.set_job(key, new)?,
            None => bail!("nothing knows how to change {n}"),
        },
    }
    Ok(())
}

/// What is left to do for these names, in order.
fn next_steps(changed: &BTreeSet<&str>) -> String {
    let any = |names: &[&str]| names.iter().any(|n| changed.contains(n));
    let media = changed.iter().any(|n| n.ends_with("_API_KEY") && !n.starts_with("JOB_"));
    let database = any(&["MAILU_DB_PASSWORD", "KSBH_DB_PASSWORD"]);
    let authentik = any(&["KSBH_OIDC_SECRET", "GRAFANA_OIDC_SECRET", "MEDIA_LDAP_PASSWORD"]);
    let garage = any(&["GARAGE_METRICS_TOKEN"]);
    let mut steps = vec!["# 1. VMs first (from the repository root)\nprod() { tools/infra/target/release/infra prod \"$@\"; }".to_string()];
    if database {
        steps.push("prod switch database && prod secrets database     # apps lose the database until step 3".into());
    }
    if authentik {
        steps.push("prod switch authentik && prod secrets authentik && prod authentik".into());
    }
    if garage {
        steps.push("prod switch garage && prod start garage".into());
    }
    steps.push("\n# 2. Then the cluster\ngit add secrets flux/job proxmox/secrets && git commit -m 'Rotate secrets' && git push\n\
                ask() { kubectl -n flux-system annotate --overwrite \"$1\" reconcile.fluxcd.io/requestedAt=\"$(date +%s)\"; }\n\
                ask gitrepository/flux-system && sleep 20 && ask kustomization/secrets && ask kustomization/job && sleep 20\n\
                kubectl -n flux-system get kustomization secrets job   # wait for your commit before going on\n\n# 3. Restart what reads them".into());
    if any(&["MAILU_DB_PASSWORD", "MAILU_SECRET_KEY"]) {
        // Some volumes attach to one node at a time: a rolling restart would wait forever.
        steps.push("kubectl -n mailu scale deploy --all --replicas=0 && sleep 40 && kubectl -n mailu scale deploy --all --replicas=1".into());
    }
    if any(&["KSBH_DB_PASSWORD", "KSBH_OIDC_SECRET", "POW_SECRET"]) {
        steps.push("kubectl -n ksbh rollout restart deploy".into());
    }
    if any(&["GRAFANA_OIDC_SECRET"]) {
        steps.push("g=victoria-metrics-k8s-stack-grafana; kubectl -n victoria-metrics scale deploy $g --replicas=0 && sleep 20 && kubectl -n victoria-metrics scale deploy $g --replicas=1".into());
    }
    if media || any(&["MEDIA_LDAP_PASSWORD", "PROTON_SABNZBD_CONF", "PROTON_PROWLARR_CONF"]) {
        steps.push("kubectl -n media rollout restart deploy,statefulset".into());
    }
    if media {
        steps.push("kubectl -n media create job --from=cronjob/media-setup after-rotate   # gives the apps each other's new keys".into());
    }
    if any(&["SEARXNG_SECRET", "JOB_KEY_ENCRYPTION_SECRET"]) {
        steps.push("kubectl -n job rollout restart deploy".into());
    }
    if any(&["GARAGE_BACKUP_KEY_ID"]) {
        steps.push("# Longhorn has its own copy of this key:\n\
                    kubectl -n flux-system get secret s3-garage-access -o json | jq -c '{data: {AWS_ACCESS_KEY_ID: .data.AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY: .data.AWS_SECRET_ACCESS_KEY}}' | kubectl -n longhorn-system patch secret s3-garage-access --patch-file /dev/stdin".into());
    }
    if any(&["MAILU_ADMIN_PASSWORD"]) {
        steps.push("# Mail keeps the old admin password: change it in the webmail to the value you set.".into());
    }
    if any(&["GRAFANA_ADMIN_PASSWORD"]) {
        steps.push("# Grafana keeps the old admin password until you run this (it asks on stdin):\n\
                    kubectl -n victoria-metrics exec -i deploy/victoria-metrics-k8s-stack-grafana -c grafana -- grafana cli admin reset-admin-password --password-from-stdin".into());
    }
    steps.join("\n")
}

fn apply_in(ctx: &Ctx, input: &str, dry_run: bool) -> Result<BTreeSet<String>> {
    let values = values(input)?;
    if values.is_empty() {
        bail!("nothing to change: every value is empty");
    }
    let mut files = Files { ctx, manifests: BTreeMap::new(), vms: BTreeMap::new(), job_env: None, shapes: BTreeSet::new() };
    for (name, new) in &values {
        change(&mut files, name, new, &values).with_context(|| name.clone())?;
    }
    if !dry_run {
        for path in files.save()? {
            println!("written: {path}");
        }
    }
    for line in &files.shapes {
        println!("{line}");
    }
    Ok(values.into_keys().collect())
}

pub fn apply(file: &Path, dry_run: bool) -> Result<()> {
    let settings = PathBuf::from(std::env::var("HOME").context("HOME is not set")?).join(".config/infrastructure");
    let ctx = Ctx { root: repo_root(), repo_key: None, admin_key: settings.join("age-key.txt"), vm_keys: settings.join("vm-keys") };
    let input = fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    let changed = apply_in(&ctx, &input, dry_run)?;
    let names: BTreeSet<&str> = changed.iter().map(String::as_str).collect();
    println!("{}: {}", if dry_run { "would change" } else { "changed" }, changed.iter().cloned().collect::<Vec<_>>().join(", "));
    if !dry_run {
        println!("\n{}\n\n# 4. Delete the file with the new values\nshred -u {}", next_steps(&names), file.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same kind of key production uses, made the same way.
    fn key(path: &Path) -> String {
        crate::apps::ensure_age_key(path).unwrap();
        public_key(path).unwrap()
    }

    /// Encrypt a made-up file the way the repository holds it.
    fn put(ctx: &Ctx, path: &str, kind: &str, plain: &str, recipients: &[&str]) {
        fs::create_dir_all(ctx.root.join(path).parent().unwrap()).unwrap();
        let mut command = sops(ctx, None);
        if recipients.is_empty() {
            command.args(["--encrypt", "--input-type", kind, "--output-type", kind, "--filename-override", path, "/dev/stdin"]);
        } else {
            command.args(["--config", "/dev/null", "--encrypt", "--input-type", kind, "--output-type", "yaml", "--age"]);
            command.arg(recipients.join(",")).arg("/dev/stdin");
        }
        let out = run(command, Some(plain.as_bytes()), "encrypt").unwrap();
        fs::write(ctx.root.join(path), out).unwrap();
    }

    fn secret(name: &str, section: &str, body: &str) -> String {
        format!("apiVersion: v1\nkind: Secret\nmetadata:\n    name: {name}\n{section}:\n{body}")
    }

    #[test]
    fn a_rotation_changes_every_copy_and_nothing_else() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = Ctx {
            root: temp.path().to_path_buf(),
            repo_key: Some(temp.path().join("repo.txt")),
            admin_key: temp.path().join("admin.txt"),
            vm_keys: temp.path().join("vm-keys"),
        };
        fs::create_dir_all(&ctx.vm_keys).unwrap();
        let repo = key(ctx.repo_key.as_ref().unwrap());
        let admin = key(&ctx.admin_key);
        let vm = |role: &str| key(&ctx.vm_keys.join(format!("{role}.txt")));
        let (database, authentik) = (vm("database"), vm("authentik"));
        fs::write(temp.path().join(".sops.yaml"), format!("creation_rules:\n  - path_regex: job\\.env$\n    age: {repo}\n  - path_regex: .*\\.yaml$\n    encrypted_regex: ^(data|stringData)$\n    age: {repo}\n")).unwrap();

        put(&ctx, "secrets/pgsql-auths.yaml", "yaml", &format!("{}---\n{}", secret("pgsql-other", "stringData", "    password: untouched\n"), secret("pgsql-mailu", "stringData", "    password: old\n    roundcube-db-password: old\n")), &[]);
        put(&ctx, "secrets/jellyfin-ldap.yaml", "yaml", &secret("jellyfin-ldap", "stringData", "    password: old\n"), &[]);
        put(&ctx, "secrets/ksbh-postgres.yaml", "yaml", &secret("ksbh-postgres", "stringData", "    postgres-url: postgres://ksbh:old@db.test:5432/ksbh\n"), &[]);
        put(&ctx, "secrets/proton.yaml", "yaml", &secret("proton-sabn", "data", "    wg0.conf: b2xk\n"), &[]);
        put(&ctx, "flux/job/job.env", "dotenv", "SMTP_PASS=old\nOTHER=kept\n", &[]);
        put(&ctx, "proxmox/secrets/identity.sops.yaml", "json", r#"{"media_ldap_password":"old"}"#, &[&admin]);
        put(&ctx, "proxmox/secrets/vms/database.sops.yaml", "json", r#"{"mailu_password":"old","ksbh_password":"old"}"#, &[&admin, &database]);
        put(&ctx, "proxmox/secrets/vms/authentik.sops.yaml", "json", r#"{"oidc_env":"A=1\nMEDIA_LDAP_PASSWORD=old\n"}"#, &[&admin, &authentik]);
        let conf = temp.path().join("wg.conf");
        fs::write(&conf, "[Interface]\nPrivateKey = made-up\n").unwrap();

        let input = format!("MAILU_DB_PASSWORD=newmail\nKSBH_DB_PASSWORD=newksbh\nMEDIA_LDAP_PASSWORD=generate\nJOB_SMTP_PASS=p@ss word\nPROTON_SABNZBD_CONF={}\nSEERR_API_KEY=\n", conf.display());
        let before = fs::read(temp.path().join("secrets/pgsql-auths.yaml")).unwrap();
        apply_in(&ctx, &input, true).unwrap();
        assert_eq!(before, fs::read(temp.path().join("secrets/pgsql-auths.yaml")).unwrap(), "a dry run writes nothing");
        apply_in(&ctx, &input, false).unwrap();

        let mut files = Files { ctx: &ctx, manifests: BTreeMap::new(), vms: BTreeMap::new(), job_env: None, shapes: BTreeSet::new() };
        assert_eq!(files.get("secrets/pgsql-auths.yaml", "pgsql-mailu", "password").unwrap(), "newmail");
        assert_eq!(files.get("secrets/pgsql-auths.yaml", "pgsql-mailu", "roundcube-db-password").unwrap(), "newmail");
        assert_eq!(files.get("secrets/pgsql-auths.yaml", "pgsql-other", "password").unwrap(), "untouched");
        assert_eq!(files.get("secrets/ksbh-postgres.yaml", "ksbh-postgres", "postgres-url").unwrap(), "postgres://ksbh:newksbh@db.test:5432/ksbh");
        assert_eq!(files.get("secrets/proton.yaml", "proton-sabn", "wg0.conf").unwrap(), "[Interface]\nPrivateKey = made-up\n");
        let ldap = files.get("secrets/jellyfin-ldap.yaml", "jellyfin-ldap", "password").unwrap();
        assert_eq!(ldap.len(), 64);
        assert_eq!(files.vm("").unwrap()["media_ldap_password"], ldap.as_str());
        assert_eq!(files.vm("authentik").unwrap()["oidc_env"], format!("A=1\nMEDIA_LDAP_PASSWORD={ldap}\n").as_str());
        assert_eq!(files.vm("database").unwrap()["mailu_password"], "newmail");
        files.set_job("OTHER", "kept").unwrap();
        assert!(files.job_env.as_deref().unwrap().contains("SMTP_PASS=p@ss word\n"));
        assert_eq!(shape("0f9a"), "4 characters hexadecimal");
        assert_eq!(assigned("a = 1\nmetrics_token = \"ab\"\n", "metrics_token"), "ab");
    }

    #[test]
    fn mistakes_are_refused_before_anything_is_opened() {
        assert!(values("TYPO=1").is_err());
        assert!(values("OVH_CONSUMER_KEY=x").is_err());
        assert!(values("JOB_ANTHROPIC_API_KEY=generate").is_err());
        assert!(values("MAILU_DB_PASSWORD=a b").is_err());
        assert_eq!(values(&template_text()).unwrap().len(), ITEMS.iter().filter(|i| i.1 == From::Random).count());
    }
}
