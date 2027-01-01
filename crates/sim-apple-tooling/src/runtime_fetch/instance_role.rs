//! The credentials of the role an EC2 instance has, and its region, from the instance metadata service
//! (#6184): version 2 of it only (IMDSv2), and only on a host that asks for it with
//! [`CREDENTIALS_ENV`].
//!
//! - **The address** is [`ADDRESS`], a constant. No variable, setting or call changes it; only this crate's own
//!   tests can make an [`InstanceRole`] with another.
//! - **A request** is the system's `curl` without a `.curlrc` or a proxy. It follows no redirect, connects within a second
//!   and ends soon after, and its answer is bounded. The token goes to curl on its standard input, and the answer comes back on a
//!   pipe: nothing is in curl's arguments or in a file.
//! - **The credentials** are kept until shortly before they end, for every call of this process. Calls that need
//!   new ones at once wait for one of them to fetch them.
//!
//! Errors name the step that failed, never what the service said.

use std::borrow::Cow;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use super::aws_credentials::{CREDENTIALS_ENV, Credentials, INSTANCE, NoAnswer, Secret, region_ok, run};
use super::{keep_aws_variables_from, setting};

/// The instance metadata service. It is link-local: only the instance itself reaches it.
const ADDRESS: &str = "http://169.254.169.254";

const TOKEN: &str = "/latest/api/token";
const ROLE: &str = "/latest/meta-data/iam/security-credentials/";
const REGION: &str = "/latest/meta-data/placement/region";

/// How long a token is good for, in seconds: it is used at once and not kept.
const TOKEN_SECS: u32 = 60;

/// The most the service may answer; the credentials are about 1.5 KB.
const MAX_ANSWER: usize = 64 * 1024;

/// How long before their end credentials are replaced. The service has the next ones at least 5 minutes before it.
const MARGIN: Duration = Duration::from_secs(4 * 60);

/// Credentials that end.
#[derive(Clone, Debug)]
pub(super) struct Temporary {
    pub(super) credentials: Credentials,
    pub(super) expires: SystemTime,
}

/// Whether credentials that end at `expires` are to be replaced at `now`.
pub(super) fn ends_soon(expires: SystemTime, now: SystemTime) -> bool {
    now + MARGIN >= expires
}

/// What this process knows from the service.
struct Known {
    /// The last credentials, and when they came.
    kept: Option<(Instant, Temporary)>,
    /// Why the last request that failed did, and when.
    failed: Option<(Instant, String)>,
    region: Option<String>,
}

/// An instance metadata service.
pub(super) struct InstanceRole {
    address: Cow<'static, str>,
    /// The longest one request may take.
    request: Duration,
    /// The longest all requests for one thing may take.
    whole: Duration,
    known: Mutex<Known>,
}

/// This host's, shared by every call of the process.
pub(super) static HOST: InstanceRole = InstanceRole::new(Cow::Borrowed(ADDRESS), Duration::from_secs(2), Duration::from_secs(5));

/// The requests for one thing.
struct Asking<'a> {
    curl: &'a Path,
    until: Instant,
    canceled: &'a dyn Fn() -> bool,
}

/// The answer to a request for the role's credentials.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Answer {
    code: String,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    token: Option<String>,
    expiration: Option<String>,
}

/// A role's name by IAM's rules, which is also one part of an address.
fn role_ok(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'=' | b',' | b'.' | b'@' | b'-'))
        && !matches!(name, "." | "..")
}

/// Reads the answer that has the role's credentials.
fn read(body: &str) -> Result<Temporary, String> {
    let bad = || "the instance metadata service didn't answer with a role's credentials".to_owned();
    // serde_json's own message can quote the text.
    let a: Answer = serde_json::from_str(body).map_err(|_| bad())?;
    if a.code != "Success" {
        return Err("the instance's role was refused: check that the role exists and that its trust policy names ec2.amazonaws.com".into());
    }
    let (Some(id), Some(secret), Some(token), Some(expires)) = (a.access_key_id, a.secret_access_key, a.token, a.expiration) else {
        return Err(bad());
    };
    let expires = Some(expires)
        .filter(|e| e.ends_with('Z'))
        .and_then(|e| sim_guest::route::iso8601_s(&e))
        .and_then(|s| Duration::try_from_secs_f64(s).ok())
        .and_then(|s| UNIX_EPOCH.checked_add(s))
        .ok_or_else(bad)?;
    Ok(Temporary { credentials: Credentials::new(&id, &secret, Some(&token))?, expires })
}

/// Why a request had no answer.
fn failure(e: &NoAnswer) -> String {
    match e {
        NoAnswer::Canceled => "canceled".into(),
        NoAnswer::NotFound => "there is no `curl` command".into(),
        NoAnswer::NotRun(kind) => format!("curl didn't run ({kind})"),
        NoAnswer::Slow | NoAnswer::Ended(Some(28)) => "the instance metadata service didn't answer in time".into(),
        NoAnswer::Ended(Some(23 | 63)) => "the instance metadata service sent more than allowed".into(),
        NoAnswer::Ended(Some(code)) => format!("the instance metadata service didn't answer (curl exit {code})"),
        NoAnswer::Ended(None) => "curl was stopped".into(),
    }
}

impl InstanceRole {
    const fn new(address: Cow<'static, str>, request: Duration, whole: Duration) -> InstanceRole {
        InstanceRole { address, request, whole, known: Mutex::new(Known { kept: None, failed: None, region: None }) }
    }

    /// A stand-in's, for this crate's tests.
    #[cfg(test)]
    pub(super) fn at(address: &str, request: Duration) -> InstanceRole {
        InstanceRole::new(Cow::Owned(address.to_owned()), request, request * 3)
    }

    /// Waits for the call that asks the service now, unless `canceled` says so.
    fn known(&self, canceled: &dyn Fn() -> bool) -> Result<MutexGuard<'_, Known>, String> {
        loop {
            match self.known.try_lock() {
                Ok(known) => return Ok(known),
                Err(TryLockError::Poisoned(p)) => return Ok(p.into_inner()),
                Err(TryLockError::WouldBlock) if canceled() => return Err("canceled".into()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    /// The role's credentials: the ones kept, unless they end soon or are the ones a store `refused`.
    pub(super) fn credentials(
        &self,
        curl: &Path,
        now: SystemTime,
        refused: Option<&Credentials>,
        canceled: &dyn Fn() -> bool,
    ) -> Result<Temporary, String> {
        let came = Instant::now();
        let mut known = self.known(canceled)?;
        // Another call fetched them while this one waited.
        if let Some((at, t)) = &known.kept
            && *at >= came
        {
            return Ok(t.clone());
        }
        let good = known.kept.as_ref().map(|(_, t)| t).filter(|t| Some(&t.credentials) != refused && t.expires > now).cloned();
        if let Some(t) = good.as_ref().filter(|t| !ends_soon(t.expires, now)) {
            return Ok(t.clone());
        }
        // Another call failed while this one waited: that is this one's answer too.
        let why = match known.failed.as_ref().filter(|(at, _)| *at >= came) {
            Some((_, why)) => why.clone(),
            None => {
                let asking = Asking { curl, until: Instant::now() + self.whole, canceled };
                let why = match self.fetch(&asking) {
                    Ok(t) => {
                        known.kept = Some((Instant::now(), t.clone()));
                        return Ok(t);
                    }
                    Err(_) if canceled() => return Err("canceled".into()),
                    Err(why) => format!("no AWS credentials from this instance's role ({CREDENTIALS_ENV}={INSTANCE}): {why}"),
                };
                known.failed = Some((Instant::now(), why.clone()));
                why
            }
        };
        // The ones kept stay: one call's refusal can be about its object only, and near their end they are good for some minutes more.
        good.ok_or(why)
    }

    /// The region this instance is in.
    pub(super) fn region(&self, curl: &Path, canceled: &dyn Fn() -> bool) -> Result<String, String> {
        let mut known = self.known(canceled)?;
        if let Some(region) = &known.region {
            return Ok(region.clone());
        }
        let asking = Asking { curl, until: Instant::now() + self.whole, canceled };
        let got = self.token(&asking).and_then(|token| match self.get(REGION, &token, &asking)? {
            (200, region) if region_ok(&region) => Ok(region),
            (200, _) => Err("the instance metadata service answered something else than a region's name".into()),
            (status, _) => Err(format!("the instance metadata service didn't name the region (HTTP {status})")),
        });
        match got {
            Ok(region) => Ok(known.region.insert(region).clone()),
            Err(_) if canceled() => Err("canceled".into()),
            Err(why) => Err(format!("no region from this instance ({CREDENTIALS_ENV}={INSTANCE}): {why}; set AWS_REGION")),
        }
    }

    fn fetch(&self, asking: &Asking<'_>) -> Result<Temporary, String> {
        const NO_ROLE: &str = "no role is attached to this instance: give it an instance profile";
        let token = self.token(asking)?;
        let role = match self.get(ROLE, &token, asking)? {
            (200, name) => name,
            (404, _) => return Err(NO_ROLE.into()),
            (status, _) => return Err(format!("the instance metadata service didn't name the instance's role (HTTP {status})")),
        };
        if role.is_empty() {
            return Err(NO_ROLE.into());
        }
        if !role_ok(&role) {
            return Err("the instance metadata service answered something else than a role's name".into());
        }
        match self.get(&format!("{ROLE}{role}"), &token, asking)? {
            (200, body) => read(&body),
            (status, _) => Err(format!("the instance metadata service gave no credentials for the instance's role (HTTP {status})")),
        }
    }

    /// Asks for the token that each other request needs. Without one there is no request: version 1 of the service, which
    /// asks for none, isn't used.
    fn token(&self, asking: &Asking<'_>) -> Result<Secret, String> {
        let ttl = format!("X-aws-ec2-metadata-token-ttl-seconds: {TOKEN_SECS}");
        match self.ask(TOKEN, Some("PUT"), &ttl, asking) {
            Ok((200, token)) if (1..=1024).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic()) => Ok(Secret::new(token)),
            Ok((200, _)) => Err("the instance metadata service answered something else than a token".into()),
            Ok((status, _)) => Err(format!("the instance metadata service gave no token (HTTP {status}), and simee uses IMDSv2 only")),
            Err(NoAnswer::Slow | NoAnswer::Ended(Some(7 | 28))) => Err(
                "no instance metadata service answered at 169.254.169.254: this host isn't an EC2 instance, or the service is off or out of reach for it".into(),
            ),
            Err(e) => Err(failure(&e)),
        }
    }

    fn get(&self, path: &str, token: &Secret, asking: &Asking<'_>) -> Result<(u16, String), String> {
        self.ask(path, None, &format!("X-aws-ec2-metadata-token: {}", token.expose()), asking).map_err(|e| failure(&e))
    }

    /// One request, sent once: the answer's status and body.
    fn ask(&self, path: &str, method: Option<&str>, header: &str, asking: &Asking<'_>) -> Result<(u16, String), NoAnswer> {
        let invalid = |_| NoAnswer::NotRun(std::io::ErrorKind::InvalidInput);
        let config = setting("url", &format!("{}{path}", self.address)).map_err(invalid)? + &setting("header", header).map_err(invalid)?;
        let limit = self.request.min(asking.until.saturating_duration_since(Instant::now()));
        if limit.is_zero() {
            return Err(NoAnswer::Slow);
        }
        let mut curl = Command::new(asking.curl);
        // `-q`, no `.curlrc`, counts only as the first argument. A redirect isn't followed: that takes `--location`.
        curl.args(["-q", "--noproxy", "*", "--proto", "=http", "--path-as-is", "--globoff", "--silent"]);
        if let Some(method) = method {
            curl.args(["--request", method]);
        }
        curl.args(["--connect-timeout", "1", "--max-time", &format!("{:.3}", limit.as_secs_f64())]).args([
            "--max-filesize",
            &MAX_ANSWER.to_string(),
            "--write-out",
            "\\n%{http_code}",
            "--config",
            "-",
        ]);
        keep_aws_variables_from(&mut curl, std::env::vars_os().map(|(key, _)| key));
        // curl ends itself at `limit`; this is for one that doesn't.
        let answer = run(curl, Some(&config), limit + Duration::from_secs(1), MAX_ANSWER as u64 + 16, asking.canceled)?;
        let answer = String::from_utf8(answer).unwrap_or_default();
        let (body, status) = answer.rsplit_once('\n').unwrap_or_default();
        // What isn't text, or was cut at the bound, has no status.
        Ok((status.trim().parse().unwrap_or(0), body.trim().to_owned()))
    }
}

#[cfg(test)]
#[path = "instance_role_tests.rs"]
mod tests;
