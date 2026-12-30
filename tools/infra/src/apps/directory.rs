use super::*;

pub(super) const TEST_NAME: &str = "John Doe";

pub(super) fn directory_secrets() -> Result<Value> {
    let path = proxmox_dir().join(site().directory);
    let mut secrets = if path.is_file() { decrypt(site().directory)? } else { json!({}) };
    let mut changed = false;
    let wanted: &[(&str, [&str; 2])] = if site().lab {
        &[("ldap_bind_password", ["-hex", "32"]), ("test_user_password", ["-hex", "16"]), ("test_user_totp_hex", ["-hex", "20"])]
    } else {
        &[("ldap_bind_password", ["-hex", "32"]), ("first_login_password", ["-hex", "16"])]
    };
    for (key, args) in wanted {
        if secrets[*key].as_str().is_none() {
            secrets[*key] = json!(random(args)?);
            changed = true;
        }
    }
    if changed {
        encrypt(site().directory, &secrets)?;
    }
    Ok(secrets)
}

/// Run Python in Authentik's shell; `input` lines are what it reads with `input()`.
pub(super) fn authentik_shell(code: &str, input: &str) -> Result<String> {
    root(
        "authentik",
        &format!(
            "out=$(podman exec -i authentik-worker ak shell -c {} 2>&1) || \
             {{ echo \"$out\" | grep -v '^{{' | tail -n 3 >&2; exit 1; }}; echo \"$out\"",
            quote(code)
        ),
        input,
        SSH_TIMEOUT,
    )
}

/// LDAP outpost, the directory reader, an enrolled workstation and a John Doe test account.
pub fn directory() -> Result<()> {
    let config = configuration()?;
    let secrets = directory_secrets()?;
    let ldap = &config["access"]["ldap"];
    let username = text(&config["access"]["username"], "access.username")?;
    let bind_dn = text(&ldap["bind_dn"], "access.ldap.bind_dn")?;
    let reader = bind_dn.strip_prefix("cn=").and_then(|d| d.split(',').next()).context("bind_dn has no cn")?;
    let outpost = text(&ldap["outpost_name"], "access.ldap.outpost_name")?;
    let groups = [
        text(&ldap["login_group"], "access.ldap.login_group")?,
        text(&config["identity"]["groups"]["administrators"], "identity.groups.administrators")?,
    ];
    let domain = text(&config["netbird"]["hostname"], "netbird.hostname")?.split_once('.').map(|(_, d)| d).unwrap_or_default();
    let (name, email) = if site().lab {
        (TEST_NAME.to_string(), "john.doe@lab.test".to_string())
    } else {
        (username.to_string(), format!("{username}@{domain}"))
    };
    let (password, code_key) = if site().lab {
        (text(&secrets["test_user_password"], "test_user_password")?, text(&secrets["test_user_totp_hex"], "test_user_totp_hex")?)
    } else {
        // The person adds their own one-time code after the first login.
        (text(&secrets["first_login_password"], "first_login_password")?, "")
    };
    // The test account takes the one login name whose SSH key the VMs already trust.
    let code = format!(
        r#"
from authentik.core.models import User, Group
from authentik.outposts.models import Outpost
from authentik.stages.authenticator_totp.models import TOTPDevice
from authentik.stages.password import models as password_models
def set_password(user, value):
    # 2026.11 keeps passwords in a device of their own and refuses the old call.
    device = getattr(password_models, "PasswordDevice", None)
    device.set_password(user, value) if device else user.set_password(value)
    user.save()
r = User.objects.get(username={reader:?}); set_password(r, input())
u, _ = User.objects.get_or_create(username={username:?}, defaults={{"name": {name:?}, "email": {email:?}}})
password, key = input(), input()
if not (u.password and u.has_usable_password()): set_password(u, password)
for g in ({g0:?}, {g1:?}):
    Group.objects.get(name=g).users.add(u)

if key: TOTPDevice.objects.update_or_create(user=u, name="lab test", defaults={{"key": key, "confirmed": True}})
print("token=" + Outpost.objects.get(name={outpost:?}).token.key)
"#,
        g0 = groups[0],
        g1 = groups[1],
    );
    let input = format!(
        "{}\n{}\n{}\n",
        text(&secrets["ldap_bind_password"], "ldap_bind_password")?,
        password,
        code_key,
    );
    let output = authentik_shell(&code, &input)?;
    let token = output.lines().find_map(|l| l.strip_prefix("token=")).context("no outpost token")?;
    println!("authentik: directory reader and account '{username}' ({name}) ready");

    deliver(&config, "authentik", "ldap_outpost_env", format!("AUTHENTIK_TOKEN={token}\n"))?;
    root("authentik", "systemctl reset-failed; systemctl restart podman-authentik-ldap", "", SSH_TIMEOUT)?;
    wait_for("authentik", "LDAP outpost active", "sleep 10; systemctl is-active --quiet podman-authentik-ldap")?;

    enable_login("workstation")
}
