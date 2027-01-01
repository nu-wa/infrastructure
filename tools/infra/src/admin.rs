//! Admin mode: the signed-in administrator's own account over NetBird, instead of the recovery
//! tunnel and account. `sudo` on a guest then asks Authentik, and a one-time code works only once,
//! so one root shell per guest serves the whole run.
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{LazyLock, Mutex};

const READY: &str = "INFRA-READY";
const END: &str = "INFRA-END ";

/// What `--admin` or `INFRA_ADMIN=1` asks for.
pub fn wanted(flag: bool) -> bool {
    flag || std::env::var("INFRA_ADMIN").is_ok_and(|v| v == "1")
}

static SHELLS: LazyLock<Mutex<HashMap<String, RootShell>>> = LazyLock::new(Mutex::default);

struct RootShell {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

/// Wrap a script in single quotes for a POSIX shell, escaping embedded quotes.
pub(crate) fn quote(script: &str) -> String {
    format!("'{}'", script.replace('\'', r"'\''"))
}

impl RootShell {
    /// `command` must run `sudo -S` around a shell that prints READY and then reads commands.
    fn start(mut command: Command, password: &str) -> Result<RootShell> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().context("start the root shell")?;
        let mut input = child.stdin.take().context("no stdin")?;
        let output = BufReader::new(child.stdout.take().context("no stdout")?);
        // The empty lines use up sudo's other tries, so a wrong password ends instead of waiting.
        // A shell that did start reads them as empty commands.
        input.write_all(format!("{password}\n\n\n\n").as_bytes())?;
        let mut shell = RootShell { child, input, output };
        if shell.line()?.as_deref() != Some(READY) {
            let status = shell.child.wait()?;
            bail!("sudo refused the password or one-time code ({status})");
        }
        Ok(shell)
    }

    fn line(&mut self) -> Result<Option<String>> {
        let mut bytes = Vec::new();
        if self.output.read_until(b'\n', &mut bytes)? == 0 {
            return Ok(None);
        }
        if bytes.ends_with(b"\n") {
            bytes.pop();
        }
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Run `script` with exactly `length` bytes of `data` on its stdin. The outer error means the
    /// shell is unusable, the inner one that the script failed.
    fn run(&mut self, script: &str, length: u64, data: &mut dyn Read, timeout: u32) -> Result<Result<String, String>> {
        let mut output = Vec::new();
        let status = self.run_into(script, length, data, timeout, &mut output)?;
        output.pop();
        Ok(status.map(|()| String::from_utf8_lossy(&output).into_owned()))
    }

    /// The same, writing the output to `out` line by line as it arrives, for output too big to
    /// hold. Text only, and it ends with one newline more than the script wrote.
    fn run_into(&mut self, script: &str, length: u64, data: &mut dyn Read, timeout: u32, out: &mut dyn Write) -> Result<Result<(), String>> {
        // `head` takes exactly the data, and what the script leaves unread is thrown away: none
        // of it may ever reach the shell as a command.
        let request = format!(
            "e=$(mktemp); head -c {length} | {{ timeout {timeout} bash -c {}; s=$?; cat >/dev/null; exit $s; }} 2>\"$e\"; \
             s=$?; printf '\\n{END}%d\\n' $s; tail -n 8 \"$e\" | tr '\\n' '|'; echo; rm -f \"$e\"\n",
            quote(script)
        );
        self.input.write_all(request.as_bytes())?;
        if std::io::copy(&mut data.take(length), &mut self.input)? != length {
            bail!("the data for the root shell ended early");
        }
        self.input.flush()?;
        loop {
            let line = self.line()?.context("the root shell closed")?;
            if let Some(status) = line.strip_prefix(END) {
                let errors = self.line()?.context("the root shell closed")?;
                return Ok(if status == "0" {
                    Ok(())
                } else {
                    Err(format!("{} (exit status {status})", errors.trim_end_matches('|').replace('|', " | ")))
                });
            }
            writeln!(out, "{line}")?;
        }
    }
}

/// Read a secret from the terminal without showing it.
pub fn ask(label: &str) -> Result<String> {
    let output = Command::new("bash")
        .args(["-c", "IFS= read -rsp \"$1\" p < /dev/tty 2> /dev/tty && echo > /dev/tty && printf '%s' \"$p\"", "ask"])
        .arg(label)
        .output()
        .context("ask for the password")?;
    if !output.status.success() {
        bail!("no terminal to ask for the password");
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// The most the two clocks may differ before a one-time code is refused.
const MAX_CLOCK_SKEW: i64 = 10;

/// Fail when this computer's clock differs from the guest's (`guest` is its `date +%s`).
fn check_clock(alias: &str, guest: &str) -> Result<()> {
    let guest: i64 = guest.trim().parse().with_context(|| format!("{alias}: the guest's clock is unreadable"))?;
    let here = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() as i64;
    let skew = here - guest;
    if skew.abs() > MAX_CLOCK_SKEW {
        bail!(
            "{alias}: this computer's clock is {} seconds {} the guest's, so the one-time code would be refused. \
             Correct the clock first (in WSL: sudo date -s \"@$(( $(date +%s) - ({skew}) ))\").",
            skew.abs(),
            if skew > 0 { "ahead of" } else { "behind" }
        );
    }
    Ok(())
}

/// Do something with the root shell behind the SSH alias, opening it on first use. `ssh` makes the
/// command up to and including the alias.
fn with_shell<T>(
    alias: &str,
    ssh: impl Fn() -> Command,
    job: impl FnOnce(&mut RootShell) -> Result<Result<T, String>>,
) -> Result<T> {
    let mut shells = SHELLS.lock().map_err(|_| anyhow::anyhow!("the root shells are unusable"))?;
    let mut shell = match shells.remove(alias) {
        Some(shell) => shell,
        None => {
            // Reach the guest first: a code typed for an unreachable one would be wasted.
            let reply = ssh().arg("date +%s").stdin(Stdio::null()).output()?;
            if !reply.status.success() {
                bail!("{alias}: no SSH connection: is NetBird connected and your key loaded?");
            }
            // A one-time code is made from the clock, so a clock that is off makes every code wrong.
            check_clock(alias, &String::from_utf8_lossy(&reply.stdout))?;
            let password = ask(&format!("{alias}: your Authentik password;one-time code (a new code each time): "))?;
            let mut command = ssh();
            command.arg(format!("sudo -k -S -p '' bash -c 'echo {READY}; exec bash -s'"));
            RootShell::start(command, &password).with_context(|| alias.to_string())?
        }
    };
    // A shell that broke is not kept: the next call opens a new one.
    let result = job(&mut shell).with_context(|| alias.to_string())?;
    shells.insert(alias.to_string(), shell);
    result.map_err(|error| anyhow::anyhow!("{alias}: {error}"))
}

/// Run `script` as root behind the SSH alias and return what it printed.
pub fn root(alias: &str, ssh: impl Fn() -> Command, script: &str, length: u64, data: &mut dyn Read, timeout: u32) -> Result<String> {
    with_shell(alias, ssh, |shell| shell.run(script, length, data, timeout))
}

/// `root`, with the output going to `out` as it arrives (see `RootShell::run_into`).
pub fn root_into(
    alias: &str,
    ssh: impl Fn() -> Command,
    script: &str,
    length: u64,
    data: &mut dyn Read,
    timeout: u32,
    out: &mut dyn Write,
) -> Result<()> {
    with_shell(alias, ssh, |shell| shell.run_into(script, length, data, timeout, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_skew_is_refused_before_a_code_is_asked_for() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(check_clock("guest", &format!("{now}\n")).is_ok());
        assert!(check_clock("guest", &format!("{}\n", now - 3)).is_ok());
        let ahead = check_clock("guest", &format!("{}\n", now - 38)).unwrap_err().to_string();
        assert!(ahead.contains("ahead of"), "{ahead}");
        assert!(check_clock("guest", &format!("{}\n", now + 38)).unwrap_err().to_string().contains("behind"));
        assert!(check_clock("guest", "not a number").is_err());
    }

    fn shell(password: &str) -> Result<RootShell> {
        let mut command = Command::new("bash");
        command.args(["-c", "IFS= read -r p; [ \"$p\" = right ] || exit 1; echo INFRA-READY; exec bash -s"]);
        RootShell::start(command, password)
    }

    fn run(shell: &mut RootShell, script: &str, data: &[u8]) -> Result<String, String> {
        shell.run(script, data.len() as u64, &mut &data[..], 30).unwrap()
    }

    #[test]
    fn one_shell_serves_many_scripts() {
        let mut shell = shell("right").unwrap();
        assert_eq!(run(&mut shell, "echo one; echo 'it''s two'", b""), Ok("one\nits two\n".into()));
        assert_eq!(run(&mut shell, "printf no-newline", b""), Ok("no-newline".into()));
        assert_eq!(run(&mut shell, "cat", b"data\nwithout end"), Ok("data\nwithout end".into()));
        assert_eq!(run(&mut shell, "wc -c", &[0u8; 100_000]), Ok("100000\n".into()));
        let failed = run(&mut shell, "echo bad >&2; exit 3", b"");
        assert_eq!(failed, Err("bad (exit status 3)".into()));
        assert_eq!(run(&mut shell, "echo still", b""), Ok("still\n".into()));
    }

    #[test]
    fn streams_large_output_through_base64() {
        let mut shell = shell("right").unwrap();
        let mut out = Vec::new();
        shell.run_into("head -c 3000000 /dev/zero | base64", 0, &mut std::io::empty(), 30, &mut out).unwrap().unwrap();
        let mut decode = Command::new("base64").arg("-d").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut input = decode.stdin.take().unwrap();
        let writer = std::thread::spawn(move || input.write_all(&out).unwrap());
        let decoded = decode.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(decoded.status.success());
        assert_eq!(decoded.stdout, vec![0u8; 3_000_000]);
        assert_eq!(run(&mut shell, "echo next", b""), Ok("next\n".into()));
    }

    #[test]
    fn unread_data_is_never_run_as_commands() {
        let mut shell = shell("right").unwrap();
        assert_eq!(run(&mut shell, "true", b"echo injected\nexit 0\n"), Ok(String::new()));
        assert_eq!(run(&mut shell, "exit 1", b"echo injected\n"), Err(" (exit status 1)".into()));
        assert_eq!(run(&mut shell, "echo after", b""), Ok("after\n".into()));
    }

    #[test]
    fn a_wrong_password_ends_the_attempt() {
        assert!(shell("wrong").is_err());
    }
}
