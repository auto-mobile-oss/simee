//! A cache on an S3-compatible store, `s3://bucket/prefix`: which names, endpoints and keys are
//! accepted, an object's address, and its signed download through [`Curl`].
//!
//! simee only reads such a cache. The endpoint of a store other than AWS is this host's setting
//! ([`ENDPOINT_ENV`]), never a call's. A redirect isn't followed, each try has its own signature,
//! a 400 or 403 has the
//! credentials asked for once more, and a store that ignores a range has the download start over once.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::SystemTime;

use sim_core::curl_retry;
use sim_core::dirs::address_shown;

use super::aws_credentials::{self, Source, Var};
use super::{Cache, Curl, Request, pause, read_bounded, sigv4, url_allowed};

/// Names the endpoint of an S3-compatible store (`https://store.example`); unset, it is AWS.
pub const ENDPOINT_ENV: &str = "SIMEE_RUNTIME_CACHE_ENDPOINT";

/// The most of an error's body that is read.
const MAX_REFUSAL_BYTES: u64 = 64 * 1024;

/// The longest key S3 has.
const MAX_KEY: usize = 1024;

/// `s3://bucket/prefix`, with the endpoint and the region the environment names.
pub(super) fn parse(text: &str, var: Var<'_>) -> Result<Cache, String> {
    let bad = |why: &str| Err(format!("'{}' isn't an S3 cache simee reads: {why}", address_shown(text)));
    let Some(rest) = text.strip_prefix("s3://") else { return bad("it doesn't start with s3://") };
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    if let Err(why) = bucket_ok(bucket) {
        return bad(why);
    }
    let prefix = prefix.trim_end_matches('/');
    if !prefix.is_empty()
        && let Err(why) = key_ok(prefix)
    {
        return bad(why);
    }
    let endpoint = match var(ENDPOINT_ENV).filter(|v| !v.is_empty()) {
        None => None,
        Some(v) => Some(endpoint(&v.into_string().map_err(|_| format!("{ENDPOINT_ENV} isn't text"))?)?),
    };
    Ok(Cache::S3 { bucket: bucket.to_owned(), prefix: prefix.to_owned(), endpoint, region: aws_credentials::env_region(var)? })
}

/// S3's rules for a bucket's name.
fn bucket_ok(name: &str) -> Result<(), &'static str> {
    let edge = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !(3..=63).contains(&name.len()) {
        return Err("a bucket's name has 3 to 63 characters");
    }
    if !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-')) {
        return Err("a bucket's name has only lower-case letters, digits, dots and hyphens");
    }
    if !edge(name.as_bytes().first()) || !edge(name.as_bytes().last()) || name.contains("..") {
        return Err("a bucket's name starts and ends with a letter or digit and has no two dots in a row");
    }
    if name.parse::<Ipv4Addr>().is_ok() {
        return Err("a bucket's name isn't an IP address");
    }
    if name.ends_with("--x-s3") {
        return Err("a directory bucket needs another kind of request");
    }
    Ok(())
}

/// Whether every part of `key` is a plain name.
fn key_ok(key: &str) -> Result<(), &'static str> {
    if key.len() > MAX_KEY {
        return Err("its key is too long");
    }
    for part in key.split('/') {
        if matches!(part, "" | "." | "..") {
            return Err("its key has an empty, . or .. part");
        }
        if !part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'=')) {
            return Err("its key has characters other than letters, digits and . _ - + =");
        }
    }
    Ok(())
}

/// An endpoint as `scheme://host[:port]`, lower case and without the scheme's own port, so the
/// host that is signed is the one curl sends.
fn endpoint(text: &str) -> Result<String, String> {
    let text = text.trim();
    let bad = |why: &str| Err(format!("{ENDPOINT_ENV} '{}' isn't an endpoint simee uses: {why}", address_shown(text)));
    url_allowed(text).map_err(|e| format!("{ENDPOINT_ENV}: {e}"))?;
    let Some((scheme, rest)) = text.split_once("://") else { return bad("it has no scheme") };
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.contains(['/', '?', '#']) {
        return bad("it is a host and a port only, without a path or query");
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.ends_with(']') => match p.parse::<u16>() {
            Ok(n) if n != 0 && p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(n)),
            _ => return bad("its port isn't a number from 1 to 65535"),
        },
        _ => (authority, None),
    };
    let host = match host_ok(&host.to_ascii_lowercase()) {
        Ok(h) => h,
        Err(why) => return bad(why),
    };
    let own = if scheme == "https" { 443 } else { 80 };
    Ok(match port.filter(|p| *p != own) {
        Some(p) => format!("{scheme}://{host}:{p}"),
        None => format!("{scheme}://{host}"),
    })
}

/// `host` in its plain form: a DNS name or an IP address, not a link-local one.
fn host_ok(host: &str) -> Result<String, &'static str> {
    const LINK_LOCAL: &str = "a link-local host isn't a store";
    if let Some(inner) = host.strip_prefix('[') {
        let ip: Ipv6Addr = inner.strip_suffix(']').and_then(|i| i.parse().ok()).ok_or("its host isn't an IPv6 address")?;
        let v4 = ip.to_ipv4_mapped().or_else(|| ip.to_ipv4());
        // fd00:ec2::/32 is link-local in all but its prefix: only an EC2 machine's own services.
        let own = matches!(ip.segments(), [0xfd00, 0x0ec2, ..]);
        if ip.is_unicast_link_local() || own || v4.is_some_and(|v| v.is_link_local()) {
            return Err(LINK_LOCAL);
        }
        return Ok(format!("[{ip}]"));
    }
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    if host.len() > 253 || !host.split('.').all(label) {
        return Err("its host isn't a DNS name or an IP address");
    }
    // A last part that is a number makes the whole an IPv4 address, in forms not everything reads alike.
    let last = host.rsplit('.').next().unwrap_or_default();
    if last.starts_with("0x") || last.bytes().all(|b| b.is_ascii_digit()) {
        let ip: Ipv4Addr = host.parse().map_err(|_| "its host isn't an IPv4 address in the usual form")?;
        if ip.is_link_local() {
            return Err(LINK_LOCAL);
        }
    }
    Ok(host.to_owned())
}

/// `key` as a URL's path: what S3 signs, each part encoded once.
fn encoded(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for b in key.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Where an object is.
#[derive(Debug, PartialEq, Eq)]
struct Object {
    scheme: String,
    /// With its port, when it isn't the scheme's own.
    host: String,
    path: String,
}

impl Object {
    /// Virtual-hosted on AWS; the bucket in the path for another store, and for a bucket with a
    /// dot, whose name AWS's certificate doesn't cover.
    fn new(bucket: &str, endpoint: Option<&str>, region: &str, key: &str) -> Object {
        let key = encoded(key);
        if let Some((scheme, host)) = endpoint.and_then(|e| e.split_once("://")) {
            return Object { scheme: scheme.into(), host: host.into(), path: format!("/{bucket}/{key}") };
        }
        let domain = if region.starts_with("cn-") { "amazonaws.com.cn" } else { "amazonaws.com" };
        let (host, path) = if bucket.contains('.') {
            (format!("s3.{region}.{domain}"), format!("/{bucket}/{key}"))
        } else {
            (format!("{bucket}.s3.{region}.{domain}"), format!("/{key}"))
        };
        Object { scheme: "https".into(), host, path }
    }

    fn url(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host, self.path)
    }
}

/// The error codes a message repeats; any other is left out.
const CODES: [&str; 20] = [
    "AccessDenied",
    "AccountProblem",
    "AllAccessDisabled",
    "AuthorizationHeaderMalformed",
    "ExpiredToken",
    "InternalError",
    "InvalidAccessKeyId",
    "InvalidBucketName",
    "InvalidObjectState",
    "InvalidRequest",
    "InvalidToken",
    "NoSuchBucket",
    "NoSuchKey",
    "PermanentRedirect",
    "RequestTimeTooSkewed",
    "ServiceUnavailable",
    "SignatureDoesNotMatch",
    "SlowDown",
    "TemporaryRedirect",
    "TokenRefreshRequired",
];

/// The `<Code>` of an S3 error's body, when it is one of [`CODES`].
fn error_code(body: &str) -> Option<&'static str> {
    let code = body.split_once("<Code>")?.1.split_once("</Code>")?.0;
    CODES.into_iter().find(|c| *c == code)
}

/// What an answer other than 200 and 206 means.
fn refusal(shown: &str, status: u16, code: Option<&'static str>) -> String {
    let why = match (status, code) {
        (_, Some("RequestTimeTooSkewed")) => "this host's clock is too far from the store's",
        (_, Some("NoSuchBucket")) => "there is no such bucket",
        (300..=399, _) => "the store sent a redirect, which simee doesn't follow: check the region (AWS_REGION) and the endpoint",
        (400, _) => "the store refused the request: check the region (AWS_REGION) and the credentials",
        (403, _) => "the object isn't there, or these credentials may not read it",
        (404, _) => "the object isn't there",
        (416, _) => "the object is shorter than the part already downloaded, which was removed",
        _ => "the store didn't send the object",
    };
    let code = code.map(|c| format!(", {c}")).unwrap_or_default();
    format!("fetching {shown}: {why} (HTTP {status}{code})")
}

/// Why curl ended without an answer, from its exit code: its own text isn't repeated.
fn curl_failure(code: Option<i32>) -> String {
    let why = match code {
        Some(5) => "the proxy's name didn't resolve",
        Some(6) => "the store's name didn't resolve",
        Some(7) => "couldn't connect",
        Some(18) => "the transfer was cut short",
        Some(23) => "couldn't write the file",
        Some(28) => "the store didn't answer, or stopped sending",
        Some(33) => "the store can't resume a download",
        Some(35 | 60) => "the TLS connection failed",
        Some(52 | 56) => "the connection was dropped",
        Some(63) => "the object is larger than allowed",
        _ => "the download failed",
    };
    code.map_or_else(|| "curl was stopped".to_owned(), |c| format!("{why} (curl exit {c})"))
}

/// Downloads from one S3 cache.
pub struct S3Fetch<'a> {
    pub curl: &'a Curl,
    pub source: Source<'a>,
    pub now: &'a dyn Fn() -> SystemTime,
}

impl<'a> S3Fetch<'a> {
    /// With this host's credentials and clock.
    pub fn of_host(curl: &'a Curl) -> S3Fetch<'a> {
        S3Fetch { curl, source: Source::host(), now: &SystemTime::now }
    }

    /// Downloads `rel` of `cache` into `dest`, as [`super::Fetch::get`] does.
    pub fn get(
        &self,
        cache: &Cache,
        rel: &str,
        dest: &Path,
        max: u64,
        canceled: &dyn Fn() -> bool,
        progress: &dyn Fn(u64),
    ) -> Result<(), String> {
        let Cache::S3 { bucket, prefix, endpoint, region } = cache else {
            return Err(format!("{} isn't an S3 cache", cache.describe()));
        };
        let key = if prefix.is_empty() { rel.to_owned() } else { format!("{prefix}/{rel}") };
        let shown = format!("s3://{bucket}/{key}");
        key_ok(&key).map_err(|why| format!("'{shown}' isn't an object simee reads: {why}"))?;
        let length = || std::fs::metadata(dest).map_or(0, |m| m.len());
        // Complete already: a store refuses a range that starts at the end. The caller checks what is in it.
        if max > 0 && length() == max {
            progress(max);
            return Ok(());
        }
        let mut credentials = self.source.credentials(canceled)?;
        let region = match region {
            Some(r) => r.clone(),
            None => self.source.configured_region(canceled)?,
        };
        let object = Object::new(bucket, endpoint.as_deref(), &region, &key);
        let (mut retried, mut http1, mut refreshed, mut restarted) = (0, false, false, false);
        loop {
            let have = length();
            let request = Request {
                url: object.url(),
                shown: shown.clone(),
                headers: sigv4::s3_get(&credentials, &object.host, &object.path, &region, (self.now)()),
                direct: true,
            };
            // A refusal's body may be larger than the object; it is only written where there is no part to resume.
            let limit = if have == 0 { max.max(MAX_REFUSAL_BYTES) } else { max };
            let tried = self.curl.once(&request, dest, limit, http1, canceled, progress)?;
            let again = match tried.http {
                Some(status) if !matches!(status, 200 | 206) => {
                    let code = if have == 0 {
                        let body = read_bounded(dest, MAX_REFUSAL_BYTES).unwrap_or_default();
                        let _ = std::fs::remove_file(dest);
                        error_code(&body)
                    } else {
                        cut_back(dest, have)?;
                        None
                    };
                    if status == 416 {
                        let _ = std::fs::remove_file(dest);
                    }
                    if matches!(status, 400 | 403) && !refreshed {
                        refreshed = true;
                        // The same ones again would be refused again.
                        match self.source.credentials(canceled) {
                            Ok(fresh) if fresh != credentials => {
                                credentials = fresh;
                                continue;
                            }
                            _ if canceled() => return Err("canceled".into()),
                            _ => {}
                        }
                    }
                    curl_retry::retry(Some(22), Some(status), retried).ok_or_else(|| refusal(&shown, status, code))?
                }
                Some(_) if tried.exit.success() => {
                    if length() > max {
                        let _ = std::fs::remove_file(dest);
                        return Err(format!("{shown} sent more than the {max} bytes allowed"));
                    }
                    return if dest.is_file() { Ok(()) } else { Err(format!("fetching {shown}: curl saved nothing")) };
                }
                // The store answered a range with the whole object: curl's 33.
                Some(_) if tried.exit.code() == Some(33) && have > 0 && !restarted => {
                    restarted = true;
                    std::fs::remove_file(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
                    continue;
                }
                _ => {
                    retried = self.curl.counted(retried, have, length());
                    curl_retry::retry(tried.exit.code(), None, retried)
                        .ok_or_else(|| format!("fetching {shown}: {}", curl_failure(tried.exit.code())))?
                }
            };
            retried += 1;
            http1 |= again.http1;
            pause(again.delay.min(self.curl.longest_wait), canceled)?;
        }
    }
}

/// Drops what a refusal added to the `have` bytes downloaded before it.
fn cut_back(dest: &Path, have: u64) -> Result<(), String> {
    if std::fs::metadata(dest).map_or(0, |m| m.len()) <= have {
        return Ok(());
    }
    let cut = std::fs::OpenOptions::new().write(true).open(dest).and_then(|f| f.set_len(have));
    cut.map_err(|e| format!("{}: {e}", dest.display()))
}

#[cfg(test)]
#[path = "s3_tests.rs"]
mod tests;
