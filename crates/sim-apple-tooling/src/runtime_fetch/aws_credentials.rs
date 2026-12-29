//! Where the credentials and the region of an S3 cache come from: the environment, else the AWS
//! CLI (version 2), asked under a time limit. simee reads no AWS file and calls no metadata
//! endpoint itself.
//!
//! Errors name what is missing or how the CLI ended, never a value or what the CLI printed.

use std::ffi::OsString;
use std::fmt;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The region when nothing names one.
const DEFAULT_REGION: &str = "us-east-1";

/// How long the AWS CLI may take to answer.
const LIMIT: Duration = Duration::from_secs(30);

/// The most the AWS CLI may answer.
const MAX_ANSWER: u64 = 64 * 1024;

/// A variable's value: the process environment, or a test's.
pub type Var<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// Text no `Debug` prints.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Secret(String);

impl Secret {
    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(hidden)")
    }
}

/// What signs a request.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub(super) access_key: String,
    pub(super) secret_key: Secret,
    pub(super) token: Option<Secret>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(hidden)")
    }
}

impl Credentials {
    /// `Err` when a part can't be a header's: empty, or with a space or control character.
    pub fn new(access_key: &str, secret_key: &str, token: Option<&str>) -> Result<Credentials, String> {
        let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic());
        if !plain(access_key) || access_key.contains(['/', ',']) || !plain(secret_key) || !token.is_none_or(plain) {
            return Err("the AWS credentials have an empty part or a character that can't be sent".into());
        }
        Ok(Credentials { access_key: access_key.into(), secret_key: Secret(secret_key.into()), token: token.map(|t| Secret(t.into())) })
    }
}

/// Why the AWS CLI gave nothing.
#[derive(Debug, PartialEq, Eq)]
enum NoAnswer {
    NotFound,
    NotRun(std::io::ErrorKind),
    Slow,
    Canceled,
    Ended(Option<i32>),
}

/// What is asked for credentials and the region.
pub struct Source<'a> {
    pub var: Var<'a>,
    /// The AWS CLI.
    pub program: PathBuf,
    pub limit: Duration,
}

/// This process's environment, as a [`Var`].
pub fn process_var(key: &str) -> Option<OsString> {
    std::env::var_os(key)
}

impl Source<'static> {
    /// This process's environment and the `aws` on its path.
    pub fn host() -> Source<'static> {
        Source { var: &process_var, program: "aws".into(), limit: LIMIT }
    }
}

/// `key`'s value; empty is unset.
fn set(var: Var<'_>, key: &str) -> Result<Option<String>, String> {
    match var(key).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(v) => v.into_string().map(Some).map_err(|_| format!("{key} isn't text")),
    }
}

/// A region as a host name's part.
fn region_ok(region: &str) -> bool {
    (1..=63).contains(&region.len())
        && region.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !region.starts_with('-')
        && !region.ends_with('-')
}

/// The region the environment names.
pub(super) fn env_region(var: Var<'_>) -> Result<Option<String>, String> {
    for key in ["AWS_REGION", "AWS_DEFAULT_REGION"] {
        if let Some(region) = set(var, key)? {
            return if region_ok(&region) { Ok(Some(region)) } else { Err(format!("{key} isn't a region's name")) };
        }
    }
    Ok(None)
}

impl Source<'_> {
    pub(super) fn credentials(&self, canceled: &dyn Fn() -> bool) -> Result<Credentials, String> {
        const ID: &str = "AWS_ACCESS_KEY_ID";
        const SECRET: &str = "AWS_SECRET_ACCESS_KEY";
        match (set(self.var, ID)?, set(self.var, SECRET)?) {
            (Some(id), Some(secret)) => return Credentials::new(&id, &secret, set(self.var, "AWS_SESSION_TOKEN")?.as_deref()),
            (Some(_), None) => return Err(format!("{ID} is set without {SECRET}")),
            (None, Some(_)) => return Err(format!("{SECRET} is set without {ID}")),
            (None, None) => {}
        }
        let answer = self.ask(&["configure", "export-credentials", "--format", "process"], canceled).map_err(|e| {
            let why = match e {
                NoAnswer::Canceled => return "canceled".to_owned(),
                NoAnswer::NotFound => "there is no `aws` command to ask".to_owned(),
                NoAnswer::NotRun(kind) => format!("the `aws` command didn't run ({kind})"),
                NoAnswer::Slow => format!("the `aws` command didn't answer in {} s", self.limit.as_secs()),
                NoAnswer::Ended(Some(code)) => {
                    format!("the `aws` command gave none (exit {code}): sign in with it, and check it is version 2")
                }
                NoAnswer::Ended(None) => "the `aws` command was stopped".to_owned(),
            };
            format!("no AWS credentials: {ID} and {SECRET} aren't set, and {why}")
        })?;
        from_process_format(&answer)
    }

    /// The region from the AWS CLI's configuration, else [`DEFAULT_REGION`]. [`env_region`] comes first.
    pub(super) fn configured_region(&self, canceled: &dyn Fn() -> bool) -> Result<String, String> {
        match self.ask(&["configure", "get", "region"], canceled) {
            Ok(answer) => {
                let region = String::from_utf8_lossy(&answer).trim().to_owned();
                match region.as_str() {
                    "" => Ok(DEFAULT_REGION.into()),
                    r if region_ok(r) => Ok(region),
                    _ => Err("`aws configure get region` didn't answer a region's name".into()),
                }
            }
            Err(NoAnswer::Canceled) => Err("canceled".into()),
            Err(NoAnswer::Slow) => Err(format!("no region: the `aws` command didn't answer in {} s; set AWS_REGION", self.limit.as_secs())),
            Err(_) => Ok(DEFAULT_REGION.into()),
        }
    }

    /// Runs the AWS CLI, in a process group of its own, and returns what it printed. Its stderr is dropped.
    fn ask(&self, args: &[&str], canceled: &dyn Fn() -> bool) -> Result<Vec<u8>, NoAnswer> {
        let mut command = Command::new(&self.program);
        command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command
            .spawn()
            .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { NoAnswer::NotFound } else { NoAnswer::NotRun(e.kind()) })?;
        // Read on a thread: a process the CLI started may keep the pipe open after both are done.
        let (tell, told) = mpsc::channel();
        if let Some(out) = child.stdout.take() {
            std::thread::spawn(move || {
                let mut answer = Vec::new();
                let _ = out.take(MAX_ANSWER).read_to_end(&mut answer);
                let _ = tell.send(answer);
            });
        }
        let end = Instant::now() + self.limit;
        let status = loop {
            let why = match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if canceled() => NoAnswer::Canceled,
                Ok(None) if Instant::now() >= end => NoAnswer::Slow,
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                Err(e) => NoAnswer::NotRun(e.kind()),
            };
            stop(&mut child);
            return Err(why);
        };
        if !status.success() {
            return Err(NoAnswer::Ended(status.code()));
        }
        told.recv_timeout(end.saturating_duration_since(Instant::now()).max(Duration::from_millis(100))).map_err(|_| NoAnswer::Slow)
    }
}

/// Ends `child`, which hasn't been waited for (so its id is still its own), and the processes it started.
/// On macOS one signal misses a process being forked at that moment, so the group is signaled until nobody
/// alive is in it, as `sim-api-core`'s `procgroup::kill_id` does (#5639): this crate is below that one.
fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(group) = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw) {
        let until = Instant::now() + Duration::from_secs(5);
        while rustix::process::kill_process_group(group, rustix::process::Signal::KILL).is_ok()
            && cfg!(target_os = "macos")
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Reads the CLI's `process` format.
fn from_process_format(answer: &[u8]) -> Result<Credentials, String> {
    let bad = || "the `aws` command didn't answer credentials in its `process` format".to_owned();
    // serde_json's own message can quote the text.
    let v: Value = serde_json::from_slice(answer).map_err(|_| bad())?;
    if v["Version"].as_u64() != Some(1) {
        return Err(bad());
    }
    let part = |key: &str| v[key].as_str().filter(|s| !s.is_empty());
    Credentials::new(part("AccessKeyId").ok_or_else(bad)?, part("SecretAccessKey").ok_or_else(bad)?, part("SessionToken"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> bool {
        false
    }

    fn source<'a>(var: Var<'a>, program: PathBuf) -> Source<'a> {
        Source { var, program, limit: Duration::from_secs(20) }
    }

    fn vars(set: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |k| set.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v))
    }

    fn nowhere() -> PathBuf {
        std::env::temp_dir().join("simee-no-such-dir/aws")
    }

    #[test]
    fn the_environment_comes_first() {
        let v = vars(&[("AWS_ACCESS_KEY_ID", "ID"), ("AWS_SECRET_ACCESS_KEY", "s3cret"), ("AWS_SESSION_TOKEN", "t0ken")]);
        let got = source(&v, nowhere()).credentials(&never).expect("credentials");
        assert_eq!(got, Credentials::new("ID", "s3cret", Some("t0ken")).expect("credentials"));
        let v = vars(&[("AWS_ACCESS_KEY_ID", "ID"), ("AWS_SECRET_ACCESS_KEY", "s3cret"), ("AWS_SESSION_TOKEN", "")]);
        assert_eq!(source(&v, nowhere()).credentials(&never).expect("credentials").token, None, "empty is unset");
    }

    #[test]
    fn what_is_missing_is_named() {
        let err = source(&vars(&[]), nowhere()).credentials(&never).expect_err("none");
        for part in ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "no `aws` command"] {
            assert!(err.contains(part), "{err}");
        }
        let v = vars(&[("AWS_ACCESS_KEY_ID", "IDVALUE")]);
        let err = source(&v, nowhere()).credentials(&never).expect_err("half");
        assert!(err.contains("without AWS_SECRET_ACCESS_KEY") && !err.contains("IDVALUE"), "{err}");
        let v = vars(&[("AWS_SECRET_ACCESS_KEY", "s3cret")]);
        let err = source(&v, nowhere()).credentials(&never).expect_err("half");
        assert!(err.contains("without AWS_ACCESS_KEY_ID") && !err.contains("s3cret"), "{err}");
    }

    #[test]
    fn debug_and_errors_hide_the_values() {
        let c = Credentials::new("IDVALUE", "s3cret", Some("t0ken")).expect("credentials");
        assert_eq!(format!("{c:?} {:?}", c.secret_key), "Credentials(hidden) (hidden)");
        for (id, secret, token) in
            [("ID\n", "s3cret", None), ("ID", "s3cret x", None), ("ID", "", None), ("ID", "s", Some("t0ken\r\nx: y"))]
        {
            let err = Credentials::new(id, secret, token).expect_err("refused");
            assert!(!err.contains("s3cret") && !err.contains("t0ken"), "{err}");
        }
    }

    #[test]
    fn the_process_format_is_read_and_never_quoted() {
        let ok = br#"{"Version":1,"AccessKeyId":"ID","SecretAccessKey":"s","SessionToken":"t","Expiration":"2026-01-01T00:00:00Z"}"#;
        assert_eq!(from_process_format(ok), Credentials::new("ID", "s", Some("t")));
        for bad in [
            "s3cret",
            r#"{"Version":2,"AccessKeyId":"ID","SecretAccessKey":"s3cret"}"#,
            r#"{"Version":1,"AccessKeyId":"ID"}"#,
            r#"{"Version":1,"SecretAccessKey":"s3cret"}"#,
        ] {
            let err = from_process_format(bad.as_bytes()).expect_err("refused");
            assert!(!err.contains("s3cret"), "{err}");
        }
    }

    #[test]
    fn the_region_comes_from_the_environment_or_a_default() {
        assert_eq!(env_region(&vars(&[("AWS_REGION", "eu-west-1"), ("AWS_DEFAULT_REGION", "us-west-2")])), Ok(Some("eu-west-1".into())));
        assert_eq!(env_region(&vars(&[("AWS_REGION", ""), ("AWS_DEFAULT_REGION", "us-west-2")])), Ok(Some("us-west-2".into())));
        assert_eq!(env_region(&vars(&[])), Ok(None));
        let err = env_region(&vars(&[("AWS_REGION", "evil.example/x")])).expect_err("not a region");
        assert!(err.contains("AWS_REGION") && !err.contains("evil"), "{err}");
        assert_eq!(source(&vars(&[]), nowhere()).configured_region(&never), Ok("us-east-1".into()));
    }

    #[cfg(unix)]
    mod with_a_fake_aws {
        use super::*;

        /// Asks a script in place of the AWS CLI.
        fn ask<T>(tag: &str, body: &str, limit: Duration, f: impl FnOnce(&Source<'_>) -> T) -> T {
            let dir = sim_core::scratch::Scratch::new(&format!("simee-aws-{tag}"));
            let program = dir.join("aws");
            sim_core::script::write_script(&program, body);
            f(&Source { var: &|_| None, program, limit })
        }

        const LONG: Duration = Duration::from_secs(20);

        #[test]
        fn it_is_asked_for_the_process_format_and_the_region() {
            let body = r#"case "$*" in
"configure export-credentials --format process") echo '{"Version":1,"AccessKeyId":"ID","SecretAccessKey":"s"}' ;;
"configure get region") echo ap-south-1 ;;
*) exit 9 ;;
esac
"#;
            ask("ok", body, LONG, |s| {
                assert_eq!(s.credentials(&never), Credentials::new("ID", "s", None));
                assert_eq!(s.configured_region(&never), Ok("ap-south-1".into()));
            });
        }

        #[test]
        fn its_failure_says_the_exit_code_and_not_what_it_printed() {
            ask("fails", "echo s3cret; echo s3cret >&2; exit 253\n", LONG, |s| {
                let err = s.credentials(&never).expect_err("none");
                assert!(err.contains("exit 253") && err.contains("version 2") && !err.contains("s3cret"), "{err}");
                assert_eq!(s.configured_region(&never), Ok("us-east-1".into()));
            });
        }

        #[test]
        fn stopping_it_stops_what_it_started() {
            let dir = sim_core::scratch::Scratch::new("simee-aws-group");
            let pid = dir.join("pid");
            let body = format!("sleep 30 &\necho $! > '{0}.new'\nmv '{0}.new' '{0}'\nwait\n", pid.display());
            // Canceled once the process it starts is there.
            ask("group", &body, LONG, |s| assert_eq!(s.credentials(&|| pid.exists()), Err("canceled".into())));
            let child = std::fs::read_to_string(&pid).expect("pid");
            // A zombie has ended: its new parent may never collect it.
            let runs = || {
                let out = Command::new("ps").args(["-o", "stat=", "-p", child.trim()]).output().expect("ps");
                let state = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                !state.is_empty() && !state.starts_with('Z')
            };
            let end = Instant::now() + Duration::from_secs(10);
            while runs() {
                assert!(Instant::now() < end, "it still runs");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        #[test]
        fn a_slow_one_is_stopped_and_so_is_a_canceled_one() {
            ask("slow", "exec sleep 30\n", Duration::from_millis(200), |s| {
                assert!(s.credentials(&never).expect_err("slow").contains("didn't answer"));
                let err = s.configured_region(&never).expect_err("no region is assumed");
                assert!(err.contains("AWS_REGION"), "{err}");
            });
            ask("cancel", "exec sleep 30\n", LONG, |s| {
                assert_eq!(s.credentials(&|| true), Err("canceled".into()));
            });
        }
    }
}
