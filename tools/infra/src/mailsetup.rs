//! `infra mail-setup`: the Stalwart mail test's settings, in place of its setup wizard. Safe to run
//! again. Stalwart is changed with its own `stalwart-cli`, run in a container, through a
//! port-forward. Needs kubectl signed in to the cluster, and docker. Passwords come from the
//! cluster's secret and reach the container through its environment and stdin only.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

const CLI: &str = "stalwartlabs/cli@sha256:93ff3e9728aceea26862931ff073457a2252594633ae7a57d5583baab20e2a98";
const HOST: &str = "mail-test.kys.dog";
const DOMAIN: &str = "yannis.codes";
const BASE_DN: &str = "dc=mail,dc=yannis,dc=codes";
const DIRECTORY: &str = "ldaps://authentik.yannis.codes:636";
const PORT: u16 = 18080;

fn kubectl(args: &[&str]) -> Command {
    let mut command = Command::new("kubectl");
    command.args(["-n", "mail-test"]).args(args);
    command
}

fn output(mut command: Command, what: &str) -> Result<String> {
    let output = command.stderr(Stdio::inherit()).output().with_context(|| what.to_string())?;
    if !output.status.success() {
        bail!("{what} failed ({})", output.status);
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn secret(key: &str) -> Result<String> {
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

/// Authentik's directory. Only active members of mail-users have mail, at the addresses in their
/// `mailbox` and `mailAlias` attributes. Not their Authentik email: that one stays where password
/// resets reach them, and they can change it themselves.
fn directory(password: &str) -> Value {
    let member = format!("(objectClass=user)(ak-active=TRUE)(memberOf=cn=mail-users,ou=groups,{BASE_DN})");
    json!({
        "@type": "Ldap", "description": "authentik",
        "url": DIRECTORY, "useTls": false, "baseDn": BASE_DN,
        "bindDn": format!("cn=mail-reader,ou=users,{BASE_DN}"),
        "bindSecret": {"@type": "Value", "secret": password},
        "bindAuthentication": true,
        "filterLogin": format!("(&{member}(mailbox=?))"),
        "filterRecipient": format!("(&{member}(|(mailbox=?)(mailAlias=?)))"),
        "attrEmail": {"mailbox": true}, "attrEmailAlias": {"mailAlias": true},
        "attrDescription": {"displayName": true},
        "attrMemberOf": {}, "attrSecretChanged": {}, "groupClass": "group",
    })
}

pub fn run() -> Result<()> {
    let stalwart = Stalwart { password: secret("recovery_password")? };
    let ldap_password = secret("ldap_password")?;
    let mut forward = connect()?;

    // There only until the first setup is done.
    let fresh = stalwart.command(&["get", "Bootstrap", "singleton"]).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    if fresh.success() {
        println!("first run: name and domain");
        // What it prints holds a generated administrator password that nothing needs.
        stalwart.run(
            &[
                "update", "Bootstrap", "singleton",
                "--field", &format!("defaultHostname={HOST}"),
                "--field", &format!("defaultDomain={DOMAIN}"),
                "--field", "requestTlsCertificate=false",
            ],
            None,
        )?;
        forward = restart(forward)?;
    }

    println!("directory");
    let mut settings = directory(&ldap_password);
    let authentik = Some(("description", "authentik"));
    match stalwart.find("Directory", authentik)? {
        Some(id) => {
            settings.as_object_mut().context("directory settings")?.remove("@type");
            stalwart.run(&["update", "Directory", &id, "--stdin"], Some(&settings))?;
        }
        None => {
            stalwart.run(&["create", "Directory", "--stdin"], Some(&settings))?;
        }
    }
    let id = stalwart.find("Directory", authentik)?.context("the directory was not created")?;
    stalwart.set("Authentication", "singleton", &format!("directoryId={id}"))?;

    println!("certificate");
    if stalwart.find("Certificate", None)?.is_none() {
        let files = json!({
            "certificate": {"@type": "File", "filePath": "/certificate/tls.crt"},
            "privateKey": {"@type": "File", "filePath": "/certificate/tls.key"},
        });
        stalwart.run(&["create", "Certificate", "--stdin"], Some(&files))?;
    }
    let certificate = stalwart.find("Certificate", None)?.context("the certificate was not added")?;
    stalwart.set("SystemSettings", "singleton", &format!("defaultCertificateId={certificate}"))?;

    println!("webmail, port 587, removal");
    // The webmail is on another name than the server.
    stalwart.set("Http", "singleton", "usePermissiveCors=true")?;
    if stalwart.find("NetworkListener", Some(("name", "submission")))?.is_none() {
        let listener = json!({"name": "submission", "protocol": "smtp", "bind": {"[::]:587": true}, "implicitTls": false});
        stalwart.run(&["create", "NetworkListener", "--stdin"], Some(&listener))?;
    }
    // Stalwart's own app passwords would keep working after someone leaves mail-users.
    let role = stalwart.find("Role", Some(("description", "User")))?.context("no User role")?;
    stalwart.set("Role", &role, r#"disabledPermissions={"sysAppPasswordCreate":true,"sysApiKeyCreate":true}"#)?;
    // Someone removed stops receiving within a minute, not ten.
    stalwart.set("Cache", "singleton", "directoryRecipientsTtl=60000")?;

    drop(restart(forward)?);
    println!("done: https://{HOST}");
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
    fn only_active_members_match() {
        let settings = directory("x");
        for filter in ["filterLogin", "filterRecipient"] {
            let filter = settings[filter].as_str().unwrap();
            assert!(filter.contains("(ak-active=TRUE)(memberOf=cn=mail-users,ou=groups,dc=mail,"));
            assert!(!filter.contains("(mail="), "the Authentik email is not a mail address");
        }
    }
}
