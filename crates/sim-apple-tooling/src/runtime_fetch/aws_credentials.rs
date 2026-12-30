//! Where the credentials and the region of an S3 cache come from: the environment, else the AWS
//! CLI (version 2), asked under a time limit. With [`CREDENTIALS_ENV`]`=instance` on the host it is the
//! environment, else the role of the EC2 instance (`instance_role`). simee reads no AWS file, and without that
//! setting it calls no metadata endpoint itself.
//!
//! Errors name what is missing or how the CLI ended, never a value or what the CLI printed.

use std::ffi::OsString;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use super::instance_role::{self, InstanceRole, Temporary};

/// Where a bucket's credentials come from after the environment: `instance`, or unset for the AWS CLI. This host's setting,
/// never a call's: a caller can't make a server ask the metadata service.
pub const CREDENTIALS_ENV: &str = "SIMEE_RUNTIME_CACHE_CREDENTIALS";

/// [`CREDENTIALS_ENV`]'s value for the role of the EC2 instance.
pub(super) const INSTANCE: &str = "instance";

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
    pub(super) fn new(text: String) -> Secret {
        Secret(text)
    }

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

/// Why a command, the AWS CLI or curl, gave nothing.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NoAnswer {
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
    /// Asked only with [`CREDENTIALS_ENV`]. Private: outside this crate's tests it is always this host's.
    role: &'a InstanceRole,
}

/// This process's environment, as a [`Var`].
pub fn process_var(key: &str) -> Option<OsString> {
    std::env::var_os(key)
}

impl Source<'static> {
    /// This process's environment and the `aws` on its path.
    pub fn host() -> Source<'static> {
        Source::new(&process_var, "aws".into(), LIMIT)
    }
}

impl<'a> Source<'a> {
    pub fn new(var: Var<'a>, program: PathBuf, limit: Duration) -> Source<'a> {
        Source { var, program, limit, role: &instance_role::HOST }
    }

    /// With a stand-in for the instance metadata service.
    #[cfg(test)]
    pub(super) fn with_role(self, role: &'a InstanceRole) -> Source<'a> {
        Source { role, ..self }
    }
}

/// Whether this host has [`CREDENTIALS_ENV`] set to [`INSTANCE`]. The message doesn't repeat another value: it could be a key.
pub(super) fn from_instance(var: Var<'_>) -> Result<bool, String> {
    match set(var, CREDENTIALS_ENV)?.as_deref() {
        None => Ok(false),
        Some(INSTANCE) => Ok(true),
        Some(_) => Err(format!("{CREDENTIALS_ENV} has a value simee doesn't know: set it to `{INSTANCE}`, or leave it out")),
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
pub(super) fn region_ok(region: &str) -> bool {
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

const ID: &str = "AWS_ACCESS_KEY_ID";
const SECRET: &str = "AWS_SECRET_ACCESS_KEY";

impl Source<'_> {
    /// The credentials this host's setting says, and when they end if that is known. `curl` asks the metadata
    /// service; `refused` are the ones a store didn't take.
    pub(super) fn credentials(
        &self,
        curl: &Path,
        now: &dyn Fn() -> SystemTime,
        refused: Option<&Credentials>,
        canceled: &dyn Fn() -> bool,
    ) -> Result<(Credentials, Option<SystemTime>), String> {
        let instance = from_instance(self.var)?;
        if let Some(credentials) = self.environment_keys()? {
            return Ok((credentials, None));
        }
        if !instance {
            return Ok((self.cli_keys(canceled)?, None));
        }
        let Temporary { credentials, expires } = self.role.credentials(curl, now(), refused, canceled)?;
        Ok((credentials, Some(expires)))
    }

    fn environment_keys(&self) -> Result<Option<Credentials>, String> {
        match (set(self.var, ID)?, set(self.var, SECRET)?) {
            (Some(id), Some(secret)) => Credentials::new(&id, &secret, set(self.var, "AWS_SESSION_TOKEN")?.as_deref()).map(Some),
            (Some(_), None) => Err(format!("{ID} is set without {SECRET}")),
            (None, Some(_)) => Err(format!("{SECRET} is set without {ID}")),
            (None, None) => Ok(None),
        }
    }

    fn cli_keys(&self, canceled: &dyn Fn() -> bool) -> Result<Credentials, String> {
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

    /// The region from the AWS CLI's configuration, else the instance's with [`CREDENTIALS_ENV`]`=instance`, else
    /// [`DEFAULT_REGION`]. [`env_region`] comes first.
    pub(super) fn configured_region(&self, curl: &Path, canceled: &dyn Fn() -> bool) -> Result<String, String> {
        let instance = from_instance(self.var)?;
        match self.ask(&["configure", "get", "region"], canceled) {
            Ok(answer) => {
                let region = String::from_utf8_lossy(&answer).trim().to_owned();
                match region.as_str() {
                    "" => {}
                    r if region_ok(r) => return Ok(region),
                    _ => return Err("`aws configure get region` didn't answer a region's name".into()),
                }
            }
            Err(NoAnswer::Canceled) => return Err("canceled".into()),
            Err(NoAnswer::Slow) => {
                return Err(format!("no region: the `aws` command didn't answer in {} s; set AWS_REGION", self.limit.as_secs()));
            }
            Err(_) => {}
        }
        if instance { self.role.region(curl, canceled) } else { Ok(DEFAULT_REGION.into()) }
    }

    /// Runs the AWS CLI and returns what it printed.
    fn ask(&self, args: &[&str], canceled: &dyn Fn() -> bool) -> Result<Vec<u8>, NoAnswer> {
        let mut command = Command::new(&self.program);
        command.args(args);
        run(command, None, self.limit, MAX_ANSWER, canceled)
    }
}

/// Runs `command` with `input` (short) on its standard input, in a process group of its own, and returns the first `max`
/// bytes it printed. Its stderr is dropped.
pub(super) fn run(
    mut command: Command,
    input: Option<&str>,
    limit: Duration,
    max: u64,
    canceled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, NoAnswer> {
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .spawn()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { NoAnswer::NotFound } else { NoAnswer::NotRun(e.kind()) })?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // One that ended without reading it says why by its exit code.
        let _ = stdin.write_all(input.as_bytes());
    }
    // Read on a thread: a process the command started may keep the pipe open after both are done.
    let (tell, told) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut answer = Vec::new();
            let _ = out.take(max).read_to_end(&mut answer);
            let _ = tell.send(answer);
        });
    }
    let end = Instant::now() + limit;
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

    /// No test here lets it be asked for: `instance_role`'s have a stand-in.
    fn curl() -> &'static Path {
        Path::new("/simee-no-such-dir/curl")
    }

    fn source<'a>(var: Var<'a>, program: PathBuf) -> Source<'a> {
        Source::new(var, program, Duration::from_secs(20))
    }

    fn given(source: &Source<'_>, canceled: &dyn Fn() -> bool) -> Result<Credentials, String> {
        source.credentials(curl(), &SystemTime::now, None, canceled).map(|(credentials, _)| credentials)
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
        let got = given(&source(&v, nowhere()), &never).expect("credentials");
        assert_eq!(got, Credentials::new("ID", "s3cret", Some("t0ken")).expect("credentials"));
        let v = vars(&[("AWS_ACCESS_KEY_ID", "ID"), ("AWS_SECRET_ACCESS_KEY", "s3cret"), ("AWS_SESSION_TOKEN", "")]);
        assert_eq!(given(&source(&v, nowhere()), &never).expect("credentials").token, None, "empty is unset");
    }

    #[test]
    fn what_is_missing_is_named() {
        let err = given(&source(&vars(&[]), nowhere()), &never).expect_err("none");
        for part in ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "no `aws` command"] {
            assert!(err.contains(part), "{err}");
        }
        let v = vars(&[("AWS_ACCESS_KEY_ID", "IDVALUE")]);
        let err = given(&source(&v, nowhere()), &never).expect_err("half");
        assert!(err.contains("without AWS_SECRET_ACCESS_KEY") && !err.contains("IDVALUE"), "{err}");
        let v = vars(&[("AWS_SECRET_ACCESS_KEY", "s3cret")]);
        let err = given(&source(&v, nowhere()), &never).expect_err("half");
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
        assert_eq!(source(&vars(&[]), nowhere()).configured_region(curl(), &never), Ok("us-east-1".into()));
    }

    #[test]
    fn an_unknown_setting_is_an_error_that_names_it_and_not_its_value() {
        assert_eq!(from_instance(&vars(&[])), Ok(false));
        assert_eq!(from_instance(&vars(&[(CREDENTIALS_ENV, "")])), Ok(false));
        assert_eq!(from_instance(&vars(&[(CREDENTIALS_ENV, "instance")])), Ok(true));
        for bad in ["Instance", "s3cret", " instance", "aws"] {
            let v = move |k: &str| match k {
                CREDENTIALS_ENV => Some(bad.into()),
                _ => Some(OsString::from("KEY")),
            };
            let asked = source(&v, nowhere());
            // Also with keys in the environment, and for the region.
            for err in [
                asked.credentials(curl(), &SystemTime::now, None, &never).expect_err("unknown"),
                asked.configured_region(curl(), &never).expect_err("unknown"),
            ] {
                assert!(
                    err.contains("SIMEE_RUNTIME_CACHE_CREDENTIALS") && !err.contains(&format!("{bad} ")) && !err.contains("s3cret"),
                    "{err}"
                );
            }
        }
    }

    #[cfg(unix)]
    mod with_a_fake_aws {
        use super::*;

        /// Asks a script in place of the AWS CLI.
        fn ask<T>(tag: &str, body: &str, limit: Duration, f: impl FnOnce(&Source<'_>) -> T) -> T {
            let dir = sim_core::scratch::Scratch::new(&format!("simee-aws-{tag}"));
            let program = dir.join("aws");
            sim_core::script::write_script(&program, body);
            f(&Source::new(&|_| None, program, limit))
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
                assert_eq!(given(s, &never), Credentials::new("ID", "s", None));
                assert_eq!(s.configured_region(curl(), &never), Ok("ap-south-1".into()));
            });
        }

        #[test]
        fn its_failure_says_the_exit_code_and_not_what_it_printed() {
            ask("fails", "echo s3cret; echo s3cret >&2; exit 253\n", LONG, |s| {
                let err = given(s, &never).expect_err("none");
                assert!(err.contains("exit 253") && err.contains("version 2") && !err.contains("s3cret"), "{err}");
                assert_eq!(s.configured_region(curl(), &never), Ok("us-east-1".into()));
            });
        }

        #[test]
        fn stopping_it_stops_what_it_started() {
            let dir = sim_core::scratch::Scratch::new("simee-aws-group");
            let pid = dir.join("pid");
            let body = format!("sleep 30 &\necho $! > '{0}.new'\nmv '{0}.new' '{0}'\nwait\n", pid.display());
            // Canceled once the process it starts is there.
            ask("group", &body, LONG, |s| assert_eq!(given(s, &|| pid.exists()), Err("canceled".into())));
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
                assert!(given(s, &never).expect_err("slow").contains("didn't answer"));
                let err = s.configured_region(curl(), &never).expect_err("no region is assumed");
                assert!(err.contains("AWS_REGION"), "{err}");
            });
            ask("cancel", "exec sleep 30\n", LONG, |s| {
                assert_eq!(given(s, &|| true), Err("canceled".into()));
            });
        }
    }
}
