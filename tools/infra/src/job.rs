//! Follow a long-running job that writes `STEP name` lines and ends with `exit=N`.
//! `wait` returns an error for a failed step, a stall or a missing finish, so callers
//! cannot mistake silence for success.

use anyhow::{bail, Context, Result};
use std::fs;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, SystemTime};

#[derive(Debug, PartialEq)]
pub enum State {
    Running,
    Done,
    Failed(String),
}

pub struct Summary {
    pub state: State,
    pub steps: Vec<String>,
    pub errors: Vec<String>,
}

/// Lines that name a problem, ignoring the harmless image-builder read warnings.
fn is_error(line: &str) -> bool {
    let l = line.trim_start();
    (l.starts_with("Error") || l.contains("Error:") || l.starts_with("error:") || l.contains("STALLED-KILLED"))
        && !l.contains("error while reading directory")
}

pub fn summarize(text: &str) -> Summary {
    let mut steps = Vec::new();
    let mut errors = Vec::new();
    let mut state = State::Running;
    for line in text.lines() {
        let clean = strip_ansi(line);
        if let Some(step) = clean.strip_prefix("STEP ") {
            steps.push(step.trim().to_string());
        } else if let Some(code) = clean.trim().strip_prefix("exit=") {
            state = if code.trim() == "0" { State::Done } else { State::Failed(format!("exit={}", code.trim())) };
        } else if is_error(&clean) {
            errors.push(clean.trim().chars().take(300).collect());
        }
    }
    Summary { state, steps, errors }
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            while let Some(n) = chars.next() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn age(path: &Path) -> Result<Duration> {
    let modified = fs::metadata(path).with_context(|| format!("no log at {}", path.display()))?.modified()?;
    Ok(SystemTime::now().duration_since(modified).unwrap_or_default())
}

/// One line: where the job is.
pub fn status(log: &Path, stall: u64) -> Result<()> {
    let summary = summarize(&fs::read_to_string(log).with_context(|| format!("reading {}", log.display()))?);
    let quiet = age(log)?.as_secs();
    let current = summary.steps.last().map(String::as_str).unwrap_or("(no step yet)");
    let verdict = match &summary.state {
        State::Done => "DONE".to_string(),
        State::Failed(code) => format!("FAILED ({code})"),
        State::Running if quiet > stall => format!("STALLED (silent {quiet}s)"),
        State::Running => "RUNNING".to_string(),
    };
    println!("{verdict}: step {} of those seen: {current}; steps so far: {}; last output {quiet}s ago", summary.steps.len(), summary.steps.join(" > "));
    if let Some(error) = summary.errors.last() {
        println!("last error: {error}");
    }
    Ok(())
}

/// Print each new step as it starts. Ok only when the job ends with `exit=0`.
pub fn wait(log: &Path, stall: u64) -> Result<()> {
    let mut announced = 0;
    let mut reported = 0;
    loop {
        let text = fs::read_to_string(log).unwrap_or_default();
        let summary = summarize(&text);
        for step in summary.steps.iter().skip(announced) {
            println!("step: {step}");
        }
        announced = summary.steps.len();
        for error in summary.errors.iter().skip(reported) {
            println!("error line: {error}");
        }
        reported = summary.errors.len();
        match summary.state {
            State::Done => {
                println!("done: {} steps", summary.steps.len());
                return Ok(());
            }
            State::Failed(code) => {
                let step = summary.steps.last().cloned().unwrap_or_default();
                bail!("job failed in step '{step}' ({code}){}", summary.errors.last().map(|e| format!(": {e}")).unwrap_or_default());
            }
            State::Running => {}
        }
        if log.exists() && age(log)?.as_secs() > stall {
            bail!("job stalled in step '{}': no output for {stall}s", summary.steps.last().cloned().unwrap_or_default());
        }
        sleep(Duration::from_secs(3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_steps_and_success() {
        let s = summarize("STEP one\nnoise\nSTEP two\nexit=0\n");
        assert_eq!(s.steps, ["one", "two"]);
        assert_eq!(s.state, State::Done);
    }

    #[test]
    fn nonzero_exit_fails_and_errors_are_kept() {
        let s = summarize("STEP a\nError: boom\nexit=1\n");
        assert_eq!(s.state, State::Failed("exit=1".into()));
        assert_eq!(s.errors, ["Error: boom"]);
    }

    #[test]
    fn image_builder_read_warnings_are_not_errors() {
        let s = summarize("x> error while reading directory /build/y: Invalid argument\n");
        assert!(s.errors.is_empty());
    }

    #[test]
    fn colored_output_is_understood() {
        let s = summarize("\u{1b}[1mSTEP colored\u{1b}[0m\n");
        assert_eq!(s.steps, ["colored"]);
    }

    #[test]
    fn a_log_without_exit_is_still_running() {
        assert_eq!(summarize("STEP a\n").state, State::Running);
    }
}
