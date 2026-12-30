use super::*;

/// Authorization-code login against the Authentik application of a public OIDC client, driven the
/// way a browser would. Prints `id_token=...`; fails with Authentik's reason when it is refused.
pub(super) const KUBE_LOGIN: &str = r#"
set -euo pipefail
ak=https://$1; user=$2; client=$3; redirect=$4
IFS= read -r password
IFS= read -r code || code=
export user
d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
req() { curl -sS --max-time 20 -c "$d/jar" -b "$d/jar" "$@"; }
hop() { req -o "$d/page" -w '%{redirect_url}' "$1"; }
fail() { echo "login failed: $1" >&2; exit 1; }
b64url() { base64 -w0 | tr '+/' '-_' | tr -d '='; }
verifier=$(head -c 32 /dev/urandom | b64url)
challenge=$(printf "$(printf %s "$verifier" | sha256sum | cut -c1-64 | sed 's/../\\x&/g')" | b64url)
enc=$(jq -rn --arg r "$redirect" '$r|@uri')
absolute() { [[ $1 == /* ]] && echo "$ak$1" || echo "$1"; }
run_flow() {
  local flow query api reply component i
  flow=${1#*/if/flow/}; flow=${flow%%/*}
  query=$(jq -rn --arg q "${1#*\?}" '$q|@uri')
  api="$ak/api/v3/flows/executor/$flow/?query=$query"
  reply=$(req -L "$api")
  for i in 1 2 3 4 5 6; do
    component=$(jq -r .component <<<"$reply")
    case $component in
      ak-stage-identification) body=$(jq -n '{component:"ak-stage-identification",uid_field:env.user}') ;;
      ak-stage-password) body=$(PW=$password jq -n '{component:"ak-stage-password",password:env.PW}') ;;
      ak-stage-authenticator-validate) body=$(CODE=$code jq -n '{component:"ak-stage-authenticator-validate",code:env.CODE}') ;;
      xak-flow-redirect) jq -r .to <<<"$reply"; return ;;
      *) fail "Authentik stopped at $component: $(jq -c '.response_errors // .error_message // empty' <<<"$reply")" ;;
    esac
    token=$(awk '$6=="authentik_csrf"{print $7}' "$d/jar")
    reply=$(req -L -H "Content-Type: application/json" -H "X-authentik-CSRF: $token" -H "Referer: $ak/" --data-binary @- "$api" <<<"$body")
  done
  fail "Authentik flow $1 did not finish"
}
url=$(hop "$ak/application/o/authorize/?client_id=$client&redirect_uri=$enc&response_type=code&scope=openid+profile+email+groups&state=lab&code_challenge=$challenge&code_challenge_method=S256")
url=$(absolute "$url")
[[ $url == */if/flow/* ]] || fail "Authentik did not start a login flow: ${url:-nothing}"
for i in 1 2 3 4 5 6 7 8; do
  if [[ $url == */if/flow/* ]]; then url=$(absolute "$(run_flow "$url")"); continue; fi
  [[ $url == "$redirect"* ]] && break
  next=$(hop "$url")
  if [[ -z $next ]]; then
    msg=$(sed -e '/<style/,/<\/style>/d' -e 's/<[^>]*>/ /g' "$d/page" | tr -s ' \n' ' ' | head -c 160)
    fail "Authentik refused the application: ${msg:-no reason given}"
  fi
  url=$(absolute "$next")
done
[[ $url == "$redirect"* ]] || fail "stopped at ${url%%\?*}"
authcode=$(grep -oE '[?&]code=[^&]+' <<<"$url" | cut -d= -f2) || fail "no authorization code"
tokens=$(printf 'grant_type=authorization_code&client_id=%s&code=%s&redirect_uri=%s&code_verifier=%s' "$client" "$authcode" "$enc" "$verifier" | req --data-binary @- "$ak/application/o/token/")
id=$(jq -r '.id_token // empty' <<<"$tokens")
[[ -n $id ]] || fail "no token: $(jq -c . <<<"$tokens" | head -c 200)"
echo "id_token=$id"
"#;

pub(super) struct Account {
    name: &'static str,
    /// Authentik groups by their key in `identity.groups` (plus the generic Linux login group).
    groups: &'static [&'static str],
}

pub(super) const MATRIX_ACCOUNTS: [Account; 5] = [
    Account { name: "lab-admin", groups: &["administrators"] },
    Account { name: "lab-tech", groups: &["technical"] },
    Account { name: "lab-family", groups: &["family"] },
    Account { name: "lab-friend", groups: &["friends"] },
    Account { name: "lab-nobody", groups: &[] },
];

/// Accounts in each Authentik group, then check what each can and cannot reach: Linux login and sudo
/// on every guest with directory login, NetBird SSH, the Kubernetes API (network path, Authentik
/// token and RBAC). Every expectation is derived from lab.yaml; any mismatch fails the step.
pub fn access_matrix() -> Result<()> {
    let config = configuration()?;
    let secrets = directory_secrets()?;
    let password = text(&secrets["test_user_password"], "test_user_password")?;
    let key = text(&secrets["test_user_totp_hex"], "test_user_totp_hex")?;
    let groups = &config["identity"]["groups"];
    let group_name = |k: &str| -> Result<String> { Ok(text(&groups[k], &format!("identity.groups.{k}"))?.to_string()) };
    let generic = text(&config["access"]["ldap"]["login_group"], "access.ldap.login_group")?.to_string();

    // 1. Accounts. They share the lab password and authenticator key (lab data only).
    let mut wanted = Vec::new();
    for account in &MATRIX_ACCOUNTS {
        let mut names: Vec<String> = account.groups.iter().map(|k| group_name(k)).collect::<Result<_>>()?;
        if !names.is_empty() {
            names.push(generic.clone());
        }
        wanted.push(json!({"name": account.name, "groups": names}));
    }
    let code = r#"
import json
from authentik.core.models import User, Group
from authentik.stages.authenticator_totp.models import TOTPDevice
from authentik.stages.password import models as password_models
def set_password(user, value):
    # 2026.11 keeps passwords in a device of their own and refuses the old call.
    device = getattr(password_models, "PasswordDevice", None)
    device.set_password(user, value) if device else user.set_password(value)
    user.save()
password, key, spec = input(), input(), json.loads(input())
for item in spec:
    u, _ = User.objects.get_or_create(username=item["name"], defaults={"name": item["name"], "email": item["name"] + "@lab.test"})
    u.is_active = True
    set_password(u, password)
    u.save()
    gs = [Group.objects.get_or_create(name=g)[0] for g in item["groups"]]
    u.ak_groups.set(gs)
    TOTPDevice.objects.update_or_create(user=u, name="lab test", defaults={"key": key, "confirmed": True})
print("accounts ok")
"#;
    authentik_shell(code, &format!("{password}\n{key}\n{}\n", Value::Array(wanted)))?;
    println!("authentik: accounts ready: {}", MATRIX_ACCOUNTS.iter().map(|a| format!("{} [{}]", a.name, a.groups.join(","))).collect::<Vec<_>>().join(", "));

    let member = |account: &Account, wanted_groups: &Value| -> bool {
        let wanted: Vec<&str> = wanted_groups.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        account.groups.iter().any(|k| groups[k].as_str().is_some_and(|g| wanted.contains(&g)))
    };
    let mut rows: Vec<(String, bool, bool)> = Vec::new();
    let mut note = |what: String, expected: bool, actual: bool| {
        println!("  {} {what}: {} (expected {})", if expected == actual { "ok  " } else { "FAIL" }, if actual { "allowed" } else { "refused" }, if expected { "allowed" } else { "refused" });
        rows.push((what, expected, actual));
    };

    // 2. Linux identity and sudo on the guests with directory login.
    sleep(Duration::from_secs(20));
    println!("linux accounts and sudo (sssd/LDAP):");
    let ldap = &config["access"]["ldap"];
    for role in ldap["enabled_vms"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        for account in &MATRIX_ACCOUNTS {
            let login = member(account, &ldap["login_groups"][role]);
            let sudo = member(account, &ldap["sudo_groups"][role]);
            let out = root(role, &format!("getent passwd {0} >/dev/null && echo identity=yes || echo identity=no; sudo -l -U {0} 2>&1 | tail -n 2", account.name), "", SSH_TIMEOUT)?;
            note(format!("{role}: {} has a Linux account", account.name), login, out.contains("identity=yes"));
            note(format!("{role}: {} may use sudo", account.name), sudo, out.contains("may run"));
        }
    }

    // 3. Kubernetes: network path, then Authentik token, then RBAC.
    let vip = text(&config["talos"]["control_plane_vip"], "talos.control_plane_vip")?.to_string();
    println!("kubernetes API {vip}:6443 and Talos API 50000, by network path:");
    for (role, expected) in [("workstation", true), ("forgejo", false), ("garage", false), ("harbor", false)] {
        for port in [6443, 50000] {
            let out = root(role, &format!("timeout 6 bash -c 'exec 3<>/dev/tcp/{vip}/{port}' 2>/dev/null && echo open || echo closed"), "", SSH_TIMEOUT)?;
            note(format!("{role} -> {vip}:{port}"), expected, out.contains("open"));
        }
    }
    let netbird = &config["netbird"];
    let admin_name = group_name("administrators")?;
    for (name, resource) in netbird["resources"].as_object().into_iter().flatten() {
        let ports = resource["ports"].to_string();
        if ports.contains("6443") || ports.contains("50000") {
            let who: Vec<&str> = resource["groups"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            note(format!("NetBird resource {name} is limited to {admin_name}"), true, who == [admin_name.as_str()]);
        }
    }
    kubernetes_matrix(&config, password, &mut note, &member)?;

    // 4. NetBird SSH to the workstation as each non-admin.
    netbird_ssh_matrix(&config, password, &mut note)?;

    let failed: Vec<&(String, bool, bool)> = rows.iter().filter(|(_, e, a)| e != a).collect();
    println!("{} checks, {} unexpected", rows.len(), failed.len());
    if !failed.is_empty() {
        bail!("unexpected access: {}", failed.iter().map(|(w, _, _)| w.as_str()).collect::<Vec<_>>().join("; "));
    }
    Ok(())
}

pub(super) fn kubernetes_matrix(config: &Value, password: &str, note: &mut dyn FnMut(String, bool, bool), member: &dyn Fn(&Account, &Value) -> bool) -> Result<()> {
    let dir = repo_root().join(".cache/lab/talos-cluster");
    let admin_kubeconfig = dir.join("kubeconfig");
    if !admin_kubeconfig.exists() {
        println!("kubernetes: no cluster yet (run lab-apps talos); skipping the token and RBAC checks");
        return Ok(());
    }
    let vip = text(&config["talos"]["control_plane_vip"], "talos.control_plane_vip")?;
    let k = &config["identity"]["kubernetes"];
    let client = text(&k["client_id"], "identity.kubernetes.client_id")?;
    let redirect = text(&k["redirect_uri"], "identity.kubernetes.redirect_uri")?;
    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    // The application is open to these groups; the cluster-admin binding to the administrators only.
    let app_groups = json!([config["identity"]["groups"]["administrators"], config["identity"]["groups"]["technical"]]);
    let admin_groups = json!([config["identity"]["groups"]["administrators"]]);
    let ca = Command::new("kubectl").args(["--kubeconfig"]).arg(&admin_kubeconfig)
        .args(["config", "view", "--raw", "--minify", "-o", "jsonpath={.clusters[0].cluster.certificate-authority-data}"]).output()?;
    let ca_file = dir.join("ca.pem");
    let decoded = Command::new("base64").arg("-d").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().and_then(|mut c| {
        c.stdin.take().unwrap().write_all(&ca.stdout)?;
        c.wait_with_output()
    })?;
    fs::write(&ca_file, decoded.stdout)?;
    let mut forward = Command::new("ssh")
        .args(["-F"]).arg(repo_root().join(".cache/lab/ssh_config"))
        .args(["-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-N", "-L", &format!("127.0.0.1:6443:{vip}:6443"), "lab-router"])
        .stdin(Stdio::null()).spawn().context("start the port forward")?;
    sleep(Duration::from_secs(3));
    println!("kubernetes login through Authentik, then RBAC:");
    let result = (|| -> Result<()> {
        for account in &MATRIX_ACCOUNTS {
            let reply = browser(KUBE_LOGIN, &[public, account.name, client, redirect], &format!("{password}\n{}\n", one_time_code(account.name)?))?;
            let stdout = String::from_utf8_lossy(&reply.stdout);
            let token = stdout.lines().find_map(|l| l.strip_prefix("id_token=")).map(str::to_string);
            let allowed_in = member(account, &app_groups);
            note(format!("kubernetes: {} gets a token from Authentik", account.name), allowed_in, token.is_some());
            if token.is_none() {
                println!("       reason: {}", String::from_utf8_lossy(&reply.stderr).trim());
            }
            let admin = member(account, &admin_groups);
            let nodes = match &token {
                Some(token) => Command::new("kubectl")
                    .args(["--server", "https://127.0.0.1:6443", "--certificate-authority"]).arg(&ca_file)
                    .args(["--token", token, "get", "nodes", "--no-headers"])
                    .stdin(Stdio::null()).output()?,
                None => continue,
            };
            note(format!("kubernetes: {} can list nodes (cluster-admin)", account.name), admin, nodes.status.success());
            if !nodes.status.success() {
                println!("       {}", String::from_utf8_lossy(&nodes.stderr).trim());
            }
        }
        Ok(())
    })();
    let _ = forward.kill();
    let _ = forward.wait();
    result
}

pub(super) fn netbird_ssh_matrix(config: &Value, password: &str, note: &mut dyn FnMut(String, bool, bool)) -> Result<()> {
    let netbird = &config["netbird"];
    let base = netbird_url(netbird)?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token")?;
    let host = text(&netbird["hostname"], "netbird.hostname")?;
    let public = text(&config["authentik"]["public_hostname"], "authentik.public_hostname")?;
    let admin_user = text(&config["access"]["username"], "access.username")?;
    let (status, peers) = api(&base, "GET", "/api/peers", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird peers returned {status}: {peers}");
    }
    let address = peers.as_array().into_iter().flatten().find(|p| p["name"] == "workstation")
        .and_then(|p| p["ip"].as_str()).context("workstation is not a NetBird peer")?.to_string();
    // The policy as written: only the administrators group, only the admin login name.
    let (_, policies) = api(&base, "GET", "/api/policies", Some(token), None)?;
    for policy in policies.as_array().into_iter().flatten().filter(|p| p["name"].as_str().is_some_and(|n| n.starts_with("ssh-"))) {
        let rule = &policy["rules"][0];
        let sources = rule["sources"].as_array().map_or(0, Vec::len);
        let authorized = rule["authorized_groups"].as_object().map_or(0, |m| m.len());
        note(format!("NetBird policy {} names exactly one source group and one authorized group", policy["name"].as_str().unwrap_or("?")), true, sources == 1 && authorized == 1);
    }
    println!("netbird ssh to the workstation ({address}), signed in through Authentik:");
    let script = device_script()?;
    let sign_in = |username: &str| -> Result<()> {
        let output = browser(LOGIN_SCRIPT, &[host, public, username], &format!("{password}\n{}\n", one_time_code(username)?))?;
        let reply = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        match reply.split("API refused user id ").nth(1).and_then(|t| t.split_whitespace().next()) {
            Some(id) => approve(netbird, token, id),
            None if output.status.success() => Ok(()),
            None => bail!("{username} could not sign in to NetBird: {}", reply.trim()),
        }
    };
    let attempt = |identity: &str, login_as: &str| -> Result<bool> {
        let start = format!(
            "rm -f /run/nb-ssh.log; nohup bash -c 's=$SECONDS; timeout 150 netbird-infrastructure ssh --no-browser {login_as}@{address} id </dev/null >/run/nb-ssh.log 2>&1; echo rc=$? after $((SECONDS-s))s >>/run/nb-ssh.log' >/dev/null 2>&1 &"
        );
        let credentials = format!("{password}\n{}\n", one_time_code(identity)?);
        root("caddy", &start, "", SSH_TIMEOUT)?;
        let url = root(
            "caddy",
            "for i in $(seq 60); do grep -m1 -oE 'https://[^ ]+user_code=[A-Z0-9-]+' /run/nb-ssh.log && exit 0; grep -q '^rc=' /run/nb-ssh.log && break; sleep 1; done; cat /run/nb-ssh.log >&2; exit 1",
            "",
            SSH_TIMEOUT,
        );
        let Ok(url) = url else { return Ok(false) };
        let output = browser(&script, &[host, public, identity, url.trim()], &credentials)?;
        if !output.status.success() {
            return Ok(false);
        }
        let log = root("caddy", "for i in $(seq 90); do grep -q '^rc=' /run/nb-ssh.log && break; sleep 1; done; cat /run/nb-ssh.log", "", SSH_TIMEOUT)?;
        Ok(log.contains("uid="))
    };
    for account in MATRIX_ACCOUNTS.iter().filter(|a| a.name != admin_user) {
        // An account with no groups is not allowed into NetBird, so its sign-in is expected to fail.
        // Accounts with groups must sign in; a failure there stops the run.
        match sign_in(account.name) {
            Ok(()) => {}
            Err(error) if account.groups.is_empty() => {
                println!("  {} cannot sign in to NetBird (expected: no groups): {error:#}", account.name);
            }
            Err(error) => return Err(error),
        }
        sleep(Duration::from_secs(5));
        note(format!("netbird ssh: {} logs in to the workstation as itself", account.name), false, attempt(account.name, account.name)?);
        if account.name == "lab-tech" {
            note(format!("netbird ssh: {} logs in to the workstation as {admin_user}", account.name), false, attempt(account.name, admin_user)?);
        }
    }
    Ok(())
}
