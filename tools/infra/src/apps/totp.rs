use super::*;

/// Let the test account's authenticator accept the next code: resets the replay guard, the
/// throttle and the stored clock drift (codes used late move the drift until the current one
/// is refused).
pub(super) fn reset_totp(username: &str) -> Result<()> {
    let script = format!(
        r#"
from authentik.stages.authenticator_totp.models import TOTPDevice
d = TOTPDevice.objects.get(user__username={username:?}, name="lab test")
d.last_t = -1; d.drift = 0; d.throttling_failure_count = 0; d.throttling_failure_timestamp = None; d.save()
"#
    );
    authentik_shell(&script, "").map(|_| ())
}

/// The RFC 6238 code (SHA-1, 30 seconds, 6 digits) for a hex key at a Unix time.
pub(super) fn totp(key_hex: &str, unix_time: u64) -> Result<String> {
    let mut command = Command::new("openssl");
    command
        .args(["dgst", "-sha1", "-mac", "HMAC", "-macopt"])
        .arg(format!("hexkey:{key_hex}"))
        .arg("-binary")
        .stdout(Stdio::piped());
    let mac = feed(command, &(unix_time / 30).to_be_bytes())?.stdout;
    if mac.len() != 20 {
        bail!("openssl did not return a SHA-1 MAC");
    }
    let offset = usize::from(mac[19] & 0x0f);
    let number = u32::from_be_bytes(mac[offset..offset + 4].try_into()?) & 0x7fff_ffff;
    Ok(format!("{:06}", number % 1_000_000))
}

/// The test accounts share one authenticator key. Computed here, at the moment of use:
/// fetched through Authentik's shell, a code could be over a minute old on a busy lab.
pub(super) fn current_code() -> Result<String> {
    let secrets = directory_secrets()?;
    let key = text(&secrets["test_user_totp_hex"], "test_user_totp_hex")?;
    totp(key, SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

pub(super) fn one_time_code(username: &str) -> Result<String> {
    reset_totp(username)?;
    current_code()
}

/// Run a login script on the NetBird guest as the given Authentik user.
pub(super) fn browser(script: &str, args: &[&str], input: &str) -> Result<std::process::Output> {
    let mut command = ssh_command("netbird", SSH_TIMEOUT);
    let args: Vec<String> = args.iter().map(|a| quote(a)).collect();
    command
        .arg(format!("bash -c {} login {}", quote(script), args.join(" ")))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    feed(command, input.as_bytes())
}

#[cfg(test)]
mod totp_tests {
    #[test]
    fn matches_the_rfc_6238_vectors() {
        let key = "3132333435363738393031323334353637383930";
        assert_eq!(super::totp(key, 59).unwrap(), "287082");
        assert_eq!(super::totp(key, 1111111109).unwrap(), "081804");
    }
}
