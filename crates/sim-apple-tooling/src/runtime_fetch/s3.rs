//! An S3-compatible store, `s3://bucket/prefix`, as a runtime cache or as where an Xcode's `.xip` is: which
//! names, endpoints and keys are accepted, an object's address, its signed download through [`Curl`],
//! and the list of what is under a prefix. `write` stores a runtime there.
//!
//! The endpoint of a store other than AWS is this host's setting
//! ([`ENDPOINT_ENV`]), never a call's. A redirect isn't followed, each try has its own signature,
//! a 400 or 403 has the credentials asked for once more, as they are before a try when they are about to end, and a store
//! that ignores a range has the download start over once.

mod write;

use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::{Duration, SystemTime};

use sim_core::curl_retry;
use sim_core::dirs::address_shown;

use super::aws_credentials::{self, Credentials, Source, Var};
use super::{Cache, Curl, Request, instance_role, pause, read_bounded, sigv4, url_allowed};

pub(super) use write::PART_BYTES;
pub use write::{Stored, UNDO_LIMIT};

/// Names the endpoint of an S3-compatible store (`https://store.example`); unset, it is AWS.
pub const ENDPOINT_ENV: &str = "SIMEE_RUNTIME_CACHE_ENDPOINT";

/// How many times more credentials that have ended are asked for again when that fails.
const RENEWALS: u32 = 2;

/// The most of an error's body that is read.
const MAX_REFUSAL_BYTES: u64 = 64 * 1024;

/// The longest key S3 has.
const MAX_KEY: usize = 1024;

/// `s3://bucket/prefix`, with the endpoint and the region the environment names.
pub(super) fn parse(text: &str, var: Var<'_>) -> Result<Cache, String> {
    let bad = |why: &str| Err(format!("'{}' isn't an S3 address simee reads: {why}", address_shown(text)));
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
    // A setting simee doesn't know is an error of the call, not a cache that is passed over.
    aws_credentials::from_instance(var)?;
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

/// The domain of AWS's own endpoints in `region`. AWS documents `amazonaws.com` for these areas (GovCloud's `us-gov-` too),
/// `amazonaws.com.cn` for China and `amazonaws.eu` for the European Sovereign Cloud. Its isolated regions (`us-iso-`, `eu-isoe-`)
/// have others, and a guess would send a signed request to a host that isn't theirs.
fn domain(region: &str) -> Result<&'static str, String> {
    let (area, rest) = region.split_once('-').unwrap_or((region, ""));
    match area {
        "cn" => Ok("amazonaws.com.cn"),
        "eusc" => Ok("amazonaws.eu"),
        "af" | "ap" | "ca" | "eu" | "il" | "me" | "mx" | "sa" | "us" if !rest.is_empty() && !rest.starts_with("iso") => Ok("amazonaws.com"),
        _ => Err(format!("simee doesn't know where S3 is in the region '{region}': set {ENDPOINT_ENV} on this host, or check AWS_REGION")),
    }
}

impl Object {
    /// Virtual-hosted on AWS; the bucket in the path for another store, and for a bucket with a
    /// dot, whose name AWS's certificate doesn't cover.
    fn new(bucket: &str, endpoint: Option<&str>, region: &str, key: &str) -> Result<Object, String> {
        let key = encoded(key);
        if let Some((scheme, host)) = endpoint.and_then(|e| e.split_once("://")) {
            return Ok(Object { scheme: scheme.into(), host: host.into(), path: format!("/{bucket}/{key}") });
        }
        let domain = domain(region)?;
        let (host, path) = if bucket.contains('.') {
            (format!("s3.{region}.{domain}"), format!("/{bucket}/{key}"))
        } else {
            (format!("{bucket}.s3.{region}.{domain}"), format!("/{key}"))
        };
        Ok(Object { scheme: "https".into(), host, path })
    }

    fn url(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host, self.path)
    }
}

/// The error codes a message repeats; any other is left out.
const CODES: [&str; 28] = [
    "AccessDenied",
    "AccountProblem",
    "AllAccessDisabled",
    "AuthorizationHeaderMalformed",
    "BadDigest",
    "ConditionalRequestConflict",
    "EntityTooLarge",
    "ExpiredToken",
    "InternalError",
    "InvalidAccessKeyId",
    "InvalidBucketName",
    "InvalidObjectState",
    "InvalidPart",
    "InvalidRequest",
    "InvalidToken",
    "NoSuchBucket",
    "NoSuchKey",
    "NoSuchUpload",
    "NotImplemented",
    "PermanentRedirect",
    "PreconditionFailed",
    "RequestTimeTooSkewed",
    "ServiceUnavailable",
    "SignatureDoesNotMatch",
    "SlowDown",
    "TemporaryRedirect",
    "TokenRefreshRequired",
    "XAmzContentSHA256Mismatch",
];

/// The `<Code>` of an S3 error's body, when it is one of [`CODES`].
fn error_code(body: &str) -> Option<&'static str> {
    let code = body.split_once("<Code>")?.1.split_once("</Code>")?.0;
    CODES.into_iter().find(|c| *c == code)
}

/// What a refusal means whatever was asked for.
fn refused_for(status: u16, code: Option<&'static str>) -> Option<&'static str> {
    Some(match (status, code) {
        (_, Some("RequestTimeTooSkewed")) => "this host's clock is too far from the store's",
        (_, Some("NoSuchBucket")) => "there is no such bucket",
        (300..=399, _) => "the store sent a redirect, which simee doesn't follow: check the region (AWS_REGION) and the endpoint",
        (400, _) => "the store refused the request: check the region (AWS_REGION) and the credentials",
        _ => return None,
    })
}

/// What an answer other than 200 and 206 means.
fn refusal(shown: &str, status: u16, code: Option<&'static str>) -> String {
    let why = refused_for(status, code).unwrap_or(match (status, code) {
        (403, _) => "the object isn't there, or these credentials may not read it",
        (404, _) => "the object isn't there",
        (416, _) => "the object is shorter than the part already downloaded, which was removed",
        _ => "the store didn't send the object",
    });
    let code = code.map(|c| format!(", {c}")).unwrap_or_default();
    format!("fetching {shown}: {why} (HTTP {status}{code})")
}

/// `refusal`, with why the credentials weren't replaced.
fn with_reason(refusal: String, none_new: Option<String>) -> String {
    match none_new {
        Some(why) => format!("{refusal}; asking for new credentials failed: {why}"),
        None => refusal,
    }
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

/// An object a listing names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// Its key after the prefix that was listed: one name, no `/`.
    pub name: String,
    pub bytes: u64,
}

/// How many keys one page of a listing may have; S3 sends no more.
const PAGE_KEYS: usize = 1000;

/// The most pages of a listing that are read.
const MAX_PAGES: usize = 10;

/// The most one page may be: a thousand keys of [`MAX_KEY`] bytes, and what is said of each.
const MAX_PAGE_BYTES: u64 = 8 * 1024 * 1024;

/// The query of a listing's page (`ListObjectsV2`), its parameters in the order their signature has them.
fn list_query(under: &str, from: Option<&str>) -> String {
    let value = |text: &str| encoded(text).replace('/', "%2F");
    let from = from.map(|t| format!("continuation-token={}&", value(t))).unwrap_or_default();
    format!("{from}delimiter=%2F&list-type=2&max-keys={PAGE_KEYS}&prefix={}", value(under))
}

/// One page of a listing.
#[derive(Debug, PartialEq, Eq)]
struct Page {
    objects: Vec<Listed>,
    /// What asks for the page after it.
    next: Option<String>,
}

/// Reads the answer to [`list_query`]: the objects whose key is `under` and one more name.
fn page(xml: &str, under: &str) -> Result<Page, &'static str> {
    const BAD: &str = "the store's answer isn't a listing";
    // The parser's own message can quote the text.
    let doc = roxmltree::Document::parse(xml).map_err(|_| BAD)?;
    let root = doc.root_element();
    if root.tag_name().name() != "ListBucketResult" {
        return Err(BAD);
    }
    let text = |of: roxmltree::Node<'_, '_>, name: &str| {
        of.children().find(|n| n.tag_name().name() == name).and_then(|n| n.text()).map(|t| t.trim().to_owned())
    };
    let mut objects = Vec::new();
    for entry in root.children().filter(|n| n.tag_name().name() == "Contents") {
        let key = text(entry, "Key").ok_or(BAD)?;
        let Some(name) = key.strip_prefix(under).filter(|n| !n.is_empty() && !n.contains('/')) else { continue };
        let bytes = text(entry, "Size").and_then(|s| s.parse().ok()).ok_or(BAD)?;
        objects.push(Listed { name: name.to_owned(), bytes });
    }
    let next =
        if text(root, "IsTruncated").as_deref() == Some("true") { Some(text(root, "NextContinuationToken").ok_or(BAD)?) } else { None };
    Ok(Page { objects, next })
}

fn length(file: &Path) -> u64 {
    std::fs::metadata(file).map_or(0, |m| m.len())
}

/// What the requests of one call are signed with.
struct Signer {
    credentials: Credentials,
    /// When the credentials end, if that is known.
    expires: Option<SystemTime>,
    region: String,
    /// A store refused the first ones, and new ones were asked for; none of its answers has been good since.
    refreshed: bool,
    /// Why there were no new ones to ask with.
    none_new: Option<String>,
}

impl Signer {
    /// The store's refusal, with why the credentials it may be about weren't replaced.
    fn refused(&self, status: u16, code: Option<&'static str>) -> Refused {
        Refused::Status(status, code, self.none_new.clone().filter(|_| matches!(status, 400 | 403)))
    }

    /// The store took the credentials: a refusal after this is a new one.
    fn taken(&mut self) {
        (self.refreshed, self.none_new) = (false, None);
    }
}

/// Why there is no answer.
enum Refused {
    /// The store's own, the code it gave when it is one of [`CODES`], and why there were no new credentials to try with.
    Status(u16, Option<&'static str>, Option<String>),
    Other(String),
}

impl From<String> for Refused {
    fn from(why: String) -> Refused {
        Refused::Other(why)
    }
}

impl Refused {
    fn said(self, shown: &str) -> String {
        match self {
            Refused::Status(status, code, none_new) => with_reason(refusal(shown, status, code), none_new),
            Refused::Other(why) => why,
        }
    }
}

/// Downloads from one S3 store, and uploads to it.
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
            return Err(format!("{} isn't on an S3 store", cache.describe()));
        };
        let key = if prefix.is_empty() { rel.to_owned() } else { format!("{prefix}/{rel}") };
        let shown = format!("s3://{bucket}/{key}");
        key_ok(&key).map_err(|why| format!("'{shown}' isn't an object simee reads: {why}"))?;
        // Complete already: a store refuses a range that starts at the end. The caller checks what is in it.
        if max > 0 && length(dest) == max {
            progress(max);
            return Ok(());
        }
        let mut signer = self.signer(region.as_deref(), canceled)?;
        let object = Object::new(bucket, endpoint.as_deref(), &signer.region, &key)?;
        self.answer(&mut signer, &object, "", &shown, dest, max, canceled, progress).map_err(|e| e.said(&shown))
    }

    /// The objects directly under `cache`'s prefix; `None` when these credentials may not list them. A page of the
    /// answer goes to `scratch`, which is gone before and after.
    pub fn list(&self, cache: &Cache, scratch: &Path, canceled: &dyn Fn() -> bool) -> Result<Option<Vec<Listed>>, String> {
        let Cache::S3 { bucket, prefix, endpoint, region } = cache else {
            return Err(format!("{} isn't on an S3 store", cache.describe()));
        };
        let under = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };
        let shown = format!("s3://{bucket}/{under}");
        let mut signer = self.signer(region.as_deref(), canceled)?;
        let root = Object::new(bucket, endpoint.as_deref(), &signer.region, "")?;
        let (mut found, mut from) = (Vec::new(), None);
        for _ in 0..MAX_PAGES {
            let _ = std::fs::remove_file(scratch);
            let query = list_query(&under, from.as_deref());
            let got = self.answer(&mut signer, &root, &query, &shown, scratch, MAX_PAGE_BYTES, canceled, &|_| {});
            let text = match got {
                Ok(()) => read_bounded(scratch, MAX_PAGE_BYTES),
                Err(Refused::Status(403, None | Some("AccessDenied"), _)) => return Ok(None),
                Err(e) => return Err(e.said(&shown)),
            };
            let _ = std::fs::remove_file(scratch);
            let page = page(&text?, &under).map_err(|why| format!("listing {shown}: {why}"))?;
            found.extend(page.objects);
            match page.next {
                Some(next) => from = Some(next),
                None => return Ok(Some(found)),
            }
        }
        Err(format!("{shown} has more than {} objects, too many to look through: name the object itself", MAX_PAGES * PAGE_KEYS))
    }

    fn signer(&self, region: Option<&str>, canceled: &dyn Fn() -> bool) -> Result<Signer, String> {
        let (credentials, expires) = self.source.credentials(&self.curl.program, self.now, None, canceled)?;
        let region = match region {
            Some(r) => r.to_owned(),
            None => self.source.configured_region(&self.curl.program, canceled)?,
        };
        Ok(Signer { credentials, expires, region, refreshed: false, none_new: None })
    }

    /// Has `signer` get new credentials when its own end soon. Once they have ended, a service that doesn't answer is asked again
    /// twice: a long transfer shouldn't end with one lost answer.
    fn renew(&self, signer: &mut Signer, canceled: &dyn Fn() -> bool) -> Result<(), String> {
        let Some(expires) = signer.expires else { return Ok(()) };
        let now = (self.now)();
        if !instance_role::ends_soon(expires, now) {
            return Ok(());
        }
        let mut tries = 0;
        loop {
            match self.source.credentials(&self.curl.program, self.now, None, canceled) {
                Ok((credentials, expires)) => {
                    (signer.credentials, signer.expires) = (credentials, expires);
                    return Ok(());
                }
                Err(_) if canceled() => return Err("canceled".into()),
                // The ones it has are good for some minutes more.
                Err(_) if expires > now => return Ok(()),
                Err(why) if tries == RENEWALS => return Err(why),
                Err(_) => pause(Duration::from_secs(2).min(self.curl.longest_wait), canceled)?,
            }
            tries += 1;
        }
    }

    /// Whether a refusal with `status` is worth another try with new credentials, which `signer` then has.
    fn refreshed(&self, signer: &mut Signer, status: u16, canceled: &dyn Fn() -> bool) -> Result<bool, Refused> {
        if !matches!(status, 400 | 403) || signer.refreshed {
            return Ok(false);
        }
        signer.refreshed = true;
        match self.source.credentials(&self.curl.program, self.now, Some(&signer.credentials), canceled) {
            // The same ones again would be refused again.
            Ok((fresh, expires)) if fresh != signer.credentials => {
                (signer.credentials, signer.expires) = (fresh, expires);
                Ok(true)
            }
            _ if canceled() => Err("canceled".to_owned().into()),
            Err(why) => {
                signer.none_new = Some(why);
                Ok(false)
            }
            Ok(_) => Ok(false),
        }
    }

    /// Asks for `object` with `query` (encoded) until the whole answer is in `dest`, or no other try would help.
    #[allow(clippy::too_many_arguments)]
    fn answer(
        &self,
        signer: &mut Signer,
        object: &Object,
        query: &str,
        shown: &str,
        dest: &Path,
        max: u64,
        canceled: &dyn Fn() -> bool,
        progress: &dyn Fn(u64),
    ) -> Result<(), Refused> {
        let length = || length(dest);
        let url = if query.is_empty() { object.url() } else { format!("{}?{query}", object.url()) };
        let (mut retried, mut http1, mut restarted) = (0, false, false);
        loop {
            self.renew(signer, canceled)?;
            let have = length();
            let request = Request {
                url: url.clone(),
                shown: shown.to_owned(),
                headers: sigv4::s3_get(&signer.credentials, &object.host, &object.path, query, &signer.region, (self.now)()),
                direct: true,
                send: None,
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
                    if self.refreshed(signer, status, canceled)? {
                        continue;
                    }
                    curl_retry::retry(Some(22), Some(status), retried).ok_or_else(|| signer.refused(status, code))?
                }
                Some(_) if tried.exit.success() => {
                    if length() > max {
                        let _ = std::fs::remove_file(dest);
                        return Err(format!("{shown} sent more than the {max} bytes allowed").into());
                    }
                    signer.taken();
                    return if dest.is_file() { Ok(()) } else { Err(format!("fetching {shown}: curl saved nothing").into()) };
                }
                // The store answered a range with the whole object: curl's 33.
                Some(_) if tried.exit.code() == Some(33) && have > 0 && !restarted => {
                    restarted = true;
                    std::fs::remove_file(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
                    continue;
                }
                _ => {
                    if length() > have {
                        signer.taken();
                    }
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
