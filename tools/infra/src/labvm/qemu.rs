use super::*;

pub(super) fn which(tool: &str) -> Result<()> {
    let found = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
        .unwrap_or(false);
    if !found {
        bail!("required tool `{tool}` is not on PATH");
    }
    Ok(())
}

pub(super) fn run(command: &mut Command) -> Result<()> {
    let status = command.status().with_context(|| format!("running {command:?}"))?;
    if !status.success() {
        bail!("{command:?} failed with {status}");
    }
    Ok(())
}

/// Send one QMP command over a unix socket and return its `return` value.
pub(super) fn qmp(socket: &Path, command: &str, arguments: Value) -> Result<Value> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("connecting to QMP socket {}", socket.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?; // greeting
    writeln!(stream, "{}", json!({"execute": "qmp_capabilities"}))?;
    read_reply(&mut reader)?;
    writeln!(stream, "{}", json!({"execute": command, "arguments": arguments}))?;
    read_reply(&mut reader)
}

/// Read QMP lines until a reply (`return` or `error`), skipping asynchronous events.
pub(super) fn read_reply(reader: &mut BufReader<UnixStream>) -> Result<Value> {
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            bail!("QMP connection closed");
        }
        let value: Value = serde_json::from_str(&line).context("parsing QMP reply")?;
        if let Some(result) = value.get("return") {
            return Ok(result.clone());
        }
        if let Some(error) = value.get("error") {
            bail!("QMP error: {error}");
        }
    }
}
