//! `infra metrics-backup`: the hourly job next to VictoriaMetrics (flux/victoria-metrics/backup.yaml).
//!
//! Every night it brings `latest` in Garage up to date with vmbackup, which sends only what is new,
//! and on Sundays it keeps a dated copy. When the volume passes the size limit it takes one more
//! dated copy and then, only if that worked, deletes every metric to free the disk. Garage itself
//! removes dated copies after three months (a lifecycle rule this job sets).

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

/// Prefixes that expire. `latest` never does.
const EXPIRING: [&str; 2] = ["weekly/", "full/"];
const KEEP_DAYS: u32 = 92;

pub struct Settings {
    pub data: String,
    pub vm_url: String,
    pub vmbackup: String,
    pub bucket: String,
    pub endpoint: String,
    pub limit_percent: u64,
    pub nightly_hour: u64,
}

#[derive(Debug, PartialEq)]
pub enum Plan {
    Nothing,
    Nightly { weekly: bool },
    Full,
}

/// What this run has to do, from the time (seconds since 1970, UTC) and how full the volume is.
pub fn plan(now: u64, used_percent: u64, limit_percent: u64, nightly_hour: u64) -> Plan {
    if used_percent >= limit_percent {
        return Plan::Full;
    }
    if now / 3600 % 24 != nightly_hour {
        return Plan::Nothing;
    }
    // 1 January 1970 was a Thursday, so day 3 is the first Sunday.
    Plan::Nightly { weekly: (now / 86400) % 7 == 3 }
}

/// `2026-12-29T02` for a time, to name a dated copy (civil-from-days, Howard Hinnant).
pub fn stamp(now: u64) -> String {
    let z = (now / 86400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}", now / 3600 % 24)
}

fn lifecycle() -> String {
    let rules: String = EXPIRING
        .iter()
        .map(|prefix| {
            format!(
                "<Rule><ID>{}</ID><Status>Enabled</Status><Filter><Prefix>{prefix}</Prefix></Filter><Expiration><Days>{KEEP_DAYS}</Days></Expiration></Rule>",
                prefix.trim_end_matches('/')
            )
        })
        .collect();
    format!("<LifecycleConfiguration>{rules}</LifecycleConfiguration>")
}

fn run_ok(command: &mut Command, what: &str) -> Result<()> {
    if !command.status().with_context(|| format!("start {what}"))?.success() {
        bail!("{what} failed");
    }
    Ok(())
}

/// Tell Garage to delete old dated copies. The keys go to curl on its input, not its command line.
fn set_lifecycle(s: &Settings) -> Result<()> {
    let id = std::env::var("AWS_ACCESS_KEY_ID").context("AWS_ACCESS_KEY_ID")?;
    let key = std::env::var("AWS_SECRET_ACCESS_KEY").context("AWS_SECRET_ACCESS_KEY")?;
    let body = lifecycle();
    let digest = format!("x-amz-content-sha256: {}", hex::encode(Sha256::digest(body.as_bytes())));
    let mut curl = Command::new("curl")
        .args(["--silent", "--show-error", "--fail-with-body", "--max-time", "60", "--config", "-"])
        .args(["--aws-sigv4", "aws:amz:garage:s3", "--request", "PUT", "--header", "Content-Type: application/xml"])
        .args(["--header", &digest, "--data-binary", &body])
        .arg(format!("{}/{}?lifecycle=", s.endpoint, s.bucket))
        .stdin(Stdio::piped())
        .spawn()
        .context("start curl")?;
    curl.stdin.take().context("curl has no input")?.write_all(format!("user = \"{id}:{key}\"\n").as_bytes())?;
    if !curl.wait()?.success() {
        bail!("setting the expiry rule on {} failed", s.bucket);
    }
    Ok(())
}

fn vmbackup(s: &Settings, destination: &str, origin: Option<&str>) -> Result<()> {
    let mut command = Command::new(&s.vmbackup);
    command
        // Garage signs for its own region name, not Amazon's default.
        .env("AWS_REGION", "garage")
        .arg(format!("-customS3Endpoint={}", s.endpoint))
        .arg("-s3ForcePathStyle=true")
        .arg(format!("-dst=s3://{}/{destination}", s.bucket));
    match origin {
        // A copy of what is already in Garage, made there.
        Some(origin) => command.arg(format!("-origin=s3://{}/{origin}", s.bucket)),
        None => command
            .arg(format!("-storageDataPath={}", s.data))
            .arg(format!("-snapshot.createURL={}/snapshot/create", s.vm_url)),
    };
    run_ok(&mut command, "vmbackup")
}

fn post(url: &str, form: &[&str]) -> Result<()> {
    let mut command = Command::new("curl");
    command.args(["--silent", "--show-error", "--fail-with-body", "--max-time", "600", "--request", "POST"]);
    for field in form {
        command.args(["--data-urlencode", field]);
    }
    run_ok(command.arg(url), url)
}

/// How full the volume is, as `df` sees it.
fn used_percent(path: &str) -> Result<u64> {
    let output = Command::new("df").args(["-P", path]).output().context("start df")?;
    percent(&String::from_utf8_lossy(&output.stdout)).with_context(|| format!("df says nothing about {path}"))
}

fn percent(df: &str) -> Option<u64> {
    df.lines().nth(1)?.split_whitespace().nth(4)?.strip_suffix('%')?.parse().ok()
}

pub fn run(s: &Settings) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let used = used_percent(&s.data)?;
    let plan = plan(now, used, s.limit_percent, s.nightly_hour);
    println!("volume {used}% full, limit {}%: {plan:?}", s.limit_percent);
    // Every run, so that a wrong key or address shows up within the hour, not at night.
    set_lifecycle(s)?;
    if plan == Plan::Nothing {
        return Ok(());
    }
    vmbackup(s, "latest", None)?;
    match plan {
        Plan::Nightly { weekly: true } => vmbackup(s, &format!("weekly/{}", stamp(now)), Some("latest"))?,
        Plan::Full => {
            let copy = format!("full/{}", stamp(now));
            // Every step must work before anything is deleted: `?` leaves the metrics in place.
            vmbackup(s, &copy, Some("latest"))?;
            println!("saved as {copy}; deleting every metric");
            post(&format!("{}/api/v1/admin/tsdb/delete_series", s.vm_url), &["match[]={__name__!=\"\"}"])?;
            post(&format!("{}/internal/force_merge", s.vm_url), &[])?;
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sunday 3 January 2027, 02:00 UTC.
    const SUNDAY: u64 = 1_798_941_600;

    #[test]
    fn nightly_weekly_and_full() {
        assert_eq!(plan(SUNDAY, 10, 70, 2), Plan::Nightly { weekly: true });
        assert_eq!(plan(SUNDAY + 86400, 10, 70, 2), Plan::Nightly { weekly: false });
        assert_eq!(plan(SUNDAY + 3600, 69, 70, 2), Plan::Nothing);
        assert_eq!(plan(SUNDAY + 3600, 70, 70, 2), Plan::Full);
    }

    #[test]
    fn copies_are_named_by_utc_date_and_hour() {
        assert_eq!(stamp(SUNDAY), "2027-01-03T02");
        assert_eq!(stamp(0), "1970-01-01T00");
    }

    #[test]
    fn only_dated_copies_expire() {
        let rules = lifecycle();
        assert!(rules.contains("<Prefix>weekly/</Prefix>") && rules.contains("<Prefix>full/</Prefix>"));
        assert!(!rules.contains("latest"));
    }

    #[test]
    fn usage_is_read_from_df() {
        assert_eq!(percent("Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/x 100 71 29 71% /data\n"), Some(71));
        assert_eq!(percent(""), None);
    }
}
