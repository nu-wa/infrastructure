use super::*;

/// Switch one account off in Authentik: it cannot sign in, its sessions and tokens are gone, and
/// the LDAP directory stops listing it, so the Linux account disappears too. Reversible.
pub(super) fn authentik_account(username: &str, active: bool) -> Result<String> {
    let cleanup = if active {
        String::new()
    } else {
        "from authentik.core.models import AuthenticatedSession, Token; AuthenticatedSession.objects.filter(user=u).delete(); Token.objects.filter(user=u).delete(); ".to_string()
    };
    let code = format!(
        "from authentik.core.models import User; u = User.objects.get(username={username:?}); u.is_active = {}; u.save(); {cleanup}print('EMAIL=' + u.email + '|' + u.name)",
        if active { "True" } else { "False" }
    );
    let out = authentik_shell(&code, "")?;
    Ok(out.lines().rev().find_map(|l| l.strip_prefix("EMAIL=")).unwrap_or_default().to_string())
}

/// Block (or unblock) the NetBird user that matches an Authentik account, and on removal delete
/// the devices that user enrolled. Setup-key devices such as servers have no owner and stay.
pub(super) fn netbird_account(identity: &str, blocked: bool) -> Result<()> {
    let config = configuration()?;
    let base = netbird_url(&config["netbird"])?;
    let secrets = netbird_secrets()?;
    let token = text(&secrets["api_token"], "api_token")?;
    let (email, name) = identity.split_once('|').unwrap_or((identity, ""));
    let (status, users) = api(&base, "GET", "/api/users", Some(token), None)?;
    if status != 200 {
        bail!("listing NetBird users returned {status}: {users}");
    }
    let found = users.as_array().into_iter().flatten().find(|u| {
        (!email.is_empty() && u["email"].as_str().is_some_and(|e| e.eq_ignore_ascii_case(email)))
            || (!name.is_empty() && u["name"] == name)
    });
    let Some(user) = found else {
        println!("netbird: no user for {email}; they have not signed in there, nothing to change");
        return Ok(());
    };
    let id = user["id"].as_str().context("NetBird user without id")?;
    let body = json!({"role": user["role"], "auto_groups": user["auto_groups"], "is_blocked": blocked});
    let (status, reply) = api(&base, "PUT", &format!("/api/users/{id}"), Some(token), Some(&body))?;
    if status != 200 {
        bail!("{} NetBird user {id} returned {status}: {reply}", if blocked { "blocking" } else { "unblocking" });
    }
    println!("netbird: user {email} {}", if blocked { "blocked" } else { "unblocked" });
    if blocked {
        let (status, peers) = api(&base, "GET", "/api/peers", Some(token), None)?;
        if status != 200 {
            bail!("listing NetBird peers returned {status}: {peers}");
        }
        for peer in peers.as_array().into_iter().flatten().filter(|p| p["user_id"] == id) {
            let peer_id = peer["id"].as_str().context("peer without id")?;
            let (status, reply) = api(&base, "DELETE", &format!("/api/peers/{peer_id}"), Some(token), None)?;
            if status != 200 {
                bail!("deleting peer {peer_id} returned {status}: {reply}");
            }
            println!("netbird: removed device {}", peer["name"].as_str().unwrap_or(peer_id));
        }
    }
    Ok(())
}

/// Take a person off every system in one go, or put them back with `undo`.
pub fn offboard(username: &str, undo: bool) -> Result<()> {
    let identity = authentik_account(username, undo)?;
    println!("authentik: {username} {}", if undo { "active again" } else { "deactivated, sessions and tokens removed" });
    netbird_account(&identity, !undo)
}

/// A hand-made group would hide the Authentik group of the same name.
pub(super) fn drop_manual_group(base: &str, token: &str, name: &str) -> Result<()> {
    let list = |path: &str| -> Result<Vec<Value>> {
        let (status, reply) = api(base, "GET", path, Some(token), None)?;
        match reply.as_array() {
            Some(items) if status == 200 => Ok(items.clone()),
            _ => bail!("GET {path} returned {status}: {reply}"),
        }
    };
    let expect = |method: &str, path: String, body: Option<Value>| -> Result<()> {
        let (status, reply) = api(base, method, &path, Some(token), body.as_ref())?;
        if status != 200 {
            bail!("{method} {path} returned {status}: {reply}");
        }
        Ok(())
    };
    let groups = list("/api/groups")?;
    let Some(id) = groups.iter().find(|g| g["name"] == name && g["issued"] != "jwt").and_then(|g| g["id"].as_str()) else {
        return Ok(());
    };
    for policy in list("/api/policies")?.iter().filter(|p| p["name"] == "ssh-workstation") {
        expect("DELETE", format!("/api/policies/{}", policy["id"].as_str().context("policy without id")?), None)?;
    }
    for user in list("/api/users")? {
        let held = user["auto_groups"].as_array().cloned().unwrap_or_default();
        if held.iter().any(|g| g == id) {
            let rest: Vec<&Value> = held.iter().filter(|g| *g != id).collect();
            let body = json!({"role": user["role"], "auto_groups": rest, "is_blocked": user["is_blocked"].as_bool().unwrap_or(false)});
            expect("PUT", format!("/api/users/{}", user["id"].as_str().context("user without id")?), Some(body))?;
        }
    }
    expect("DELETE", format!("/api/groups/{id}"), None)?;
    println!("netbird: removed the hand-made group {name}");
    Ok(())
}
