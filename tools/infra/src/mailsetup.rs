//! `infra mail-setup`: the Stalwart server's domains, DKIM keys, settings and accounts. Safe to run
//! again. Stalwart is changed with its own `stalwart-cli`, run in a container, through a
//! port-forward. Needs kubectl signed in to the cluster, docker and openssl. `infra mail-dns` shows
//! the DNS records the domains need and how the published ones differ.
use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

const CLI: &str = "stalwartlabs/cli@sha256:93ff3e9728aceea26862931ff073457a2252594633ae7a57d5583baab20e2a98";
/// What the server calls itself.
const HOST: &str = "mail.yannis.codes";
/// The domains it takes mail for; the first is the default.
const DOMAINS: [&str; 4] = ["yannis.codes", "kys.dog", "ksbh.rs", "pitieunjob.fr"];
/// Where mail goes, and the address it goes out from. kys.dog names itself.
const MX: &str = "yannis.codes";
const SELECTOR: &str = "nether";
/// The one DMARC report address that exists.
const REPORTS: (&str, &str) = ("yannis.codes", "admin@yannis.codes");
const PORT: u16 = 18080;

fn kubectl(args: &[&str]) -> Command {
    let mut command = Command::new("kubectl");
    command.args(["-n", "mail"]).args(args);
    command
}

pub(crate) fn output(mut command: Command, what: &str) -> Result<String> {
    let output = command.stderr(Stdio::inherit()).output().with_context(|| what.to_string())?;
    if !output.status.success() {
        bail!("{what} failed ({})", output.status);
    }
    Ok(String::from_utf8(output.stdout)?)
}

pub(crate) fn secret(key: &str) -> Result<String> {
    let template = format!("go-template={{{{.data.{key} | base64decode}}}}");
    let value = output(kubectl(&["get", "secret", "stalwart", "-o", &template]), "reading the stalwart secret")?;
    if value.is_empty() {
        bail!("the stalwart secret has no {key}");
    }
    Ok(value)
}

/// A port-forward to Stalwart's management port, stopped when dropped.
struct Forward(Child);

impl Drop for Forward {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn connect() -> Result<Forward> {
    output(kubectl(&["rollout", "status", "deploy/stalwart", "--timeout=300s"]), "waiting for Stalwart")?;
    let child = kubectl(&["port-forward", "deploy/stalwart", &format!("{PORT}:8080")])
        .stdout(Stdio::null())
        .spawn()
        .context("start the port-forward")?;
    let forward = Forward(child);
    for _ in 0..30 {
        match ureq::get(&format!("http://127.0.0.1:{PORT}/")).timeout(Duration::from_secs(5)).call() {
            // Any answer, an error page included, means the server is there.
            Ok(_) | Err(ureq::Error::Status(..)) => return Ok(forward),
            Err(_) => sleep(Duration::from_secs(1)),
        }
    }
    bail!("no answer from Stalwart")
}

fn restart(forward: Forward) -> Result<Forward> {
    drop(forward);
    output(kubectl(&["rollout", "restart", "deploy/stalwart"]), "restarting Stalwart")?;
    sleep(Duration::from_secs(2));
    connect()
}

struct Stalwart {
    password: String,
}

impl Stalwart {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("docker");
        command
            .args(["run", "--rm", "-i", "--network", "host", "--memory", "200m"])
            .args(["-e", "STALWART_URL", "-e", "STALWART_USER", "-e", "STALWART_PASSWORD", CLI])
            .args(args)
            .env("STALWART_URL", format!("http://127.0.0.1:{PORT}"))
            .env("STALWART_USER", "admin")
            .env("STALWART_PASSWORD", &self.password);
        command
    }

    /// Run `stalwart-cli`, with `input` on its stdin.
    fn run(&self, args: &[&str], input: Option<&Value>) -> Result<String> {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start docker")?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        if let Some(input) = input {
            stdin.write_all(input.to_string().as_bytes())?;
        }
        drop(stdin);
        let output = child.wait_with_output()?;
        if !output.status.success() {
            bail!("stalwart-cli {} failed ({})", args.join(" "), output.status);
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The id of the object of this kind whose `field` is `value`, or of the first one.
    fn find(&self, object: &str, wanted: Option<(&str, &str)>) -> Result<Option<String>> {
        let fields = wanted.map_or("id".to_string(), |(field, _)| format!("id,{field}"));
        Ok(id_of(&self.run(&["query", object, "--json", "--fields", &fields], None)?, wanted))
    }

    fn set(&self, object: &str, id: &str, field: &str) -> Result<()> {
        self.run(&["update", object, id, "--field", field], None).map(drop)
    }
}

/// `stalwart-cli query --json` prints one object per line.
fn id_of(lines: &str, wanted: Option<(&str, &str)>) -> Option<String> {
    lines
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|object| wanted.is_none_or(|(field, value)| object[field] == value))
        .and_then(|object| object["id"].as_str().map(str::to_string))
}

/// `{"accounts": ["a@example.com"], "aliases": {"b@example.com": "a@example.com"}}`
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Accounts {
    pub(crate) accounts: Vec<String>,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
}

fn split(address: &str) -> Result<(&str, &str)> {
    let (name, domain) = address.split_once('@').with_context(|| format!("{address} is not an address"))?;
    if name.is_empty() || !DOMAINS.contains(&domain) {
        bail!("{address} is not at one of {}", DOMAINS.join(", "));
    }
    Ok((name, domain))
}

pub(crate) fn read_accounts(path: &Path) -> Result<Accounts> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let wanted: Accounts = serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
    for account in &wanted.accounts {
        split(account)?;
    }
    for (alias, target) in &wanted.aliases {
        split(alias)?;
        if !wanted.accounts.contains(target) {
            bail!("alias {alias} points to {target}, which is not an account");
        }
    }
    Ok(wanted)
}

/// The aliases of one account, as Stalwart takes them.
fn aliases(wanted: &Accounts, account: &str, domains: &BTreeMap<&str, String>) -> Result<Value> {
    let mut list = Map::new();
    for (alias, target) in &wanted.aliases {
        if target == account {
            let (name, domain) = split(alias)?;
            list.insert(list.len().to_string(), json!({"name": name, "domainId": domains[domain]}));
        }
    }
    Ok(Value::Object(list))
}

fn password() -> Result<String> {
    // 64 characters, so every byte maps evenly.
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| LETTERS[usize::from(*byte) % LETTERS.len()] as char).collect())
}

fn passwords_file() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    let directory = Path::new(&home).join(".config/infrastructure");
    std::fs::create_dir_all(&directory)?;
    Ok(directory.join("mail-passwords.txt"))
}

/// The passwords file: an address and its password on each line. A password left out is made up.
fn read_passwords(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (address, password) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            (address.to_string(), password.trim().to_string())
        })
        .collect()
}

/// The account's password from the list, adding a made-up one if there is none.
fn password_for(list: &mut Vec<(String, String)>, account: &str) -> Result<String> {
    let index = match list.iter().position(|(address, _)| address == account) {
        Some(index) => index,
        None => {
            list.push((account.to_string(), String::new()));
            list.len() - 1
        }
    };
    if list[index].1.is_empty() {
        list[index].1 = password()?;
    }
    Ok(list[index].1.clone())
}

fn write_passwords(file: &Path, list: &[(String, String)]) -> Result<()> {
    let mut out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(file)?;
    for (address, password) in list {
        writeln!(out, "{address} {password}")?;
    }
    Ok(())
}

impl Stalwart {
    /// The objects of this kind, with these fields.
    fn list(&self, object: &str, fields: &str) -> Result<Vec<Value>> {
        let lines = self.run(&["query", object, "--json", "--fields", fields], None)?;
        Ok(lines.lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
    }

    fn create(&self, object: &str, value: &Value) -> Result<()> {
        self.run(&["create", object, "--stdin"], Some(value)).map(drop)
    }

    fn domains(&self) -> Result<BTreeMap<&'static str, String>> {
        let mut found = BTreeMap::new();
        for name in DOMAINS {
            if self.find("Domain", Some(("name", name)))?.is_none() {
                println!("domain {name}");
                // Manual keys: Stalwart would otherwise replace them every 90 days, and DNS here is
                // edited by hand.
                self.create(
                    "Domain",
                    &json!({"name": name, "certificateManagement": {"@type": "Manual"},
                            "dnsManagement": {"@type": "Manual"}, "dkimManagement": {"@type": "Manual"}}),
                )?;
            }
            let id = self.find("Domain", Some(("name", name)))?.with_context(|| format!("{name} was not created"))?;
            found.insert(name, id);
        }
        Ok(found)
    }

    /// Our DKIM public key of each domain that has one.
    fn keys(&self, domains: &BTreeMap<&'static str, String>) -> Result<BTreeMap<&'static str, String>> {
        let keys = self.list("DkimSignature", "id,domainId,selector,publicKey")?;
        Ok(domains
            .iter()
            .filter_map(|(name, id)| {
                let key = keys.iter().find(|key| key["domainId"] == id.as_str() && key["selector"] == SELECTOR)?;
                Some((*name, key["publicKey"].as_str()?.to_string()))
            })
            .collect())
    }
}

pub fn run(accounts: &Path) -> Result<()> {
    let wanted = read_accounts(accounts)?;
    let stalwart = Stalwart { password: secret("recovery_password")? };
    let forward = connect()?;

    let domains = stalwart.domains()?;
    let keys = stalwart.keys(&domains)?;
    for (name, id) in &domains {
        if !keys.contains_key(name) {
            println!("DKIM key for {name}");
            let mut openssl = Command::new("openssl");
            openssl.args(["genpkey", "-quiet", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"]);
            let key = output(openssl, "openssl genpkey")?;
            stalwart.create(
                "DkimSignature",
                &json!({"@type": "Dkim1RsaSha256", "domainId": id, "selector": SELECTOR,
                        "privateKey": {"@type": "Text", "secret": key}}),
            )?;
        }
    }

    println!("certificate, name, listeners");
    if stalwart.find("Certificate", None)?.is_none() {
        stalwart.create(
            "Certificate",
            &json!({"certificate": {"@type": "File", "filePath": "/certificate/tls.crt"},
                    "privateKey": {"@type": "File", "filePath": "/certificate/tls.key"}}),
        )?;
    }
    let certificate = stalwart.find("Certificate", None)?.context("the certificate was not added")?;
    stalwart.run(
        &[
            "update", "SystemSettings", "singleton",
            "--field", &format!("defaultHostname={HOST}"),
            "--field", &format!("defaultDomainId={}", domains[DOMAINS[0]]),
            "--field", &format!("defaultCertificateId={certificate}"),
        ],
        None,
    )?;
    // /metrics/prometheus for Grafana; it starts after a restart of the server. No password: the
    // public sites do not forward that path.
    stalwart.set("Metrics", "singleton", r#"prometheus={"@type":"Enabled"}"#)?;
    // The webmail is on another name than the server.
    stalwart.set("Http", "singleton", "usePermissiveCors=true")?;
    // The web requests come through ksbh: count and block the visitor, not the proxy.
    stalwart.set("Http", "singleton", "clientIpSource=xForwardedFor")?;
    if stalwart.find("NetworkListener", Some(("name", "submission")))?.is_none() {
        stalwart.create(
            "NetworkListener",
            &json!({"name": "submission", "protocol": "smtp", "bind": {"[::]:587": true}, "implicitTls": false}),
        )?;
    }

    if stalwart.find("MtaMilter", Some(("host", "clamav")))?.is_none() {
        println!("virus scanner");
        stalwart.create(
            "MtaMilter",
            &json!({"host": "clamav", "port": 7357, "stages": {"data": true}, "enable": {"else": "true"},
                    "tempFailOnError": true}),
        )?;
    }

    let existing = stalwart.list("Account", "id,emailAddress")?;
    let file = passwords_file()?;
    let mut passwords = match std::fs::read_to_string(&file) {
        Ok(text) => read_passwords(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", file.display())),
    };
    for account in &wanted.accounts {
        let (name, domain) = split(account)?;
        let list = aliases(&wanted, account, &domains)?;
        match existing.iter().find(|found| found["emailAddress"] == account.as_str()) {
            Some(found) => {
                let id = found["id"].as_str().context("an account without an id")?;
                stalwart.run(&["update", "Account", id, "--stdin"], Some(&json!({"aliases": list})))?;
            }
            None => {
                println!("account {account}");
                let password = password_for(&mut passwords, account)?;
                // Written first: a password that is set but nowhere to be read helps nobody.
                write_passwords(&file, &passwords)?;
                stalwart.create(
                    "Account",
                    &json!({"@type": "User", "name": name, "domainId": domains[domain],
                            "credentials": {"0": {"@type": "Password", "secret": password}},
                            "aliases": list}),
                )?;
            }
        }
    }

    drop(restart(forward)?);
    println!("done. Passwords of new accounts: {}", file.display());
    println!("next: infra mail-dns");
    Ok(())
}

struct Record {
    name: String,
    kind: &'static str,
    value: String,
    /// How to recognise a published record of the same purpose.
    prefix: &'static str,
}

fn records(domain: &str, key: &str) -> Vec<Record> {
    let reports = if domain == REPORTS.0 { format!("; rua=mailto:{}", REPORTS.1) } else { String::new() };
    let record = |name: String, kind, value: String, prefix| Record { name, kind, value, prefix };
    vec![
        record(domain.into(), "MX", format!("10 {}.", if domain == "kys.dog" { domain } else { MX }), ""),
        record(domain.into(), "TXT", "v=spf1 mx -all".into(), "v=spf1"),
        record(format!("{SELECTOR}._domainkey.{domain}"), "TXT", format!("v=DKIM1; k=rsa; p={key}"), "v=DKIM1"),
        record(format!("_dmarc.{domain}"), "TXT", format!("v=DMARC1; p=reject; adkim=s; aspf=s{reports}"), "v=DMARC1"),
    ]
}

/// `dig +short` output as values: a long TXT record comes as several quoted pieces.
fn published(lines: &str) -> Vec<String> {
    lines
        .lines()
        .map(|line| match line.strip_prefix('"') {
            Some(rest) => rest.trim_end_matches('"').replace("\" \"", "").replace("\\;", ";"),
            None => line.to_string(),
        })
        .collect()
}

fn verdict(record: &Record, found: &[String]) -> String {
    let same: Vec<&String> = found.iter().filter(|value| value.starts_with(record.prefix)).collect();
    match same.as_slice() {
        [] => "missing".into(),
        [one] if **one == record.value => "ok".into(),
        [one] => format!("differs, now: {one}"),
        many => format!("{} records, only this one may stay", many.len()),
    }
}

fn dig(kind: &str, name: &str) -> Result<Vec<String>> {
    // A public resolver: the network's own answers differently for some of these names.
    let mut command = Command::new("dig");
    command.args(["+short", "+time=5", "@1.1.1.1", kind, name]);
    Ok(published(&output(command, "dig")?))
}

pub fn dns() -> Result<()> {
    let stalwart = Stalwart { password: secret("recovery_password")? };
    let _forward = connect()?;
    let domains = stalwart.domains()?;
    let keys = stalwart.keys(&domains)?;
    for domain in DOMAINS {
        let key = keys.get(domain).with_context(|| format!("{domain} has no key yet: run infra mail-setup"))?;
        println!("\n== {domain}");
        for record in records(domain, key) {
            let verdict = verdict(&record, &dig(record.kind, &record.name)?);
            println!("{} {}  {}\n    {verdict}", record.kind, record.name, record.value);
        }
        let apex = dig("TXT", domain)?;
        if apex.iter().any(|value| value.starts_with("v=DMARC1")) {
            println!("remove the DMARC record on {domain} itself: it belongs on _dmarc.{domain} only");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_an_object_among_query_lines() {
        let lines = "{\"name\":\"http\",\"id\":\"a\"}\n{\"name\":\"submission\",\"id\":\"b\"}\n";
        assert_eq!(id_of(lines, Some(("name", "submission"))), Some("b".into()));
        assert_eq!(id_of(lines, Some(("name", "smtp"))), None);
        assert_eq!(id_of(lines, None), Some("a".into()));
        assert_eq!(id_of("", None), None);
    }

    #[test]
    fn aliases_must_point_to_an_account() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(file, r#"{{"accounts":["a@kys.dog"],"aliases":{{"b@kys.dog":"c@kys.dog"}}}}"#).unwrap();
        assert!(read_accounts(file.path()).is_err());
        assert!(split("a@example.com").is_err());
    }

    #[test]
    fn compares_published_records() {
        let records = records("kys.dog", "KEY");
        let dmarc = &records[3];
        assert_eq!(dmarc.name, "_dmarc.kys.dog");
        assert_eq!(verdict(dmarc, &[]), "missing");
        assert_eq!(verdict(dmarc, &published("\"v=DMARC1; p=reject; adkim=s; aspf=s\"\n")), "ok");
        assert!(verdict(dmarc, &published("\"v=DMARC1; p=none\"\n\"v=DMARC1; p=reject\"")).starts_with('2'));
        assert_eq!(published("\"v=DKIM1; p=AB\" \"CD\""), ["v=DKIM1; p=ABCD"]);
    }

    #[test]
    fn keeps_given_passwords_and_fills_the_rest() {
        let mut list = read_passwords("# mine\na@kys.dog  two words \nb@kys.dog\n");
        assert_eq!(password_for(&mut list, "a@kys.dog").unwrap(), "two words");
        assert_eq!(password_for(&mut list, "b@kys.dog").unwrap().len(), 24);
        assert_eq!(password_for(&mut list, "c@kys.dog").unwrap().len(), 24);
        assert_eq!(list.len(), 3);
    }
}
