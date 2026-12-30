//! Fetching a simulator runtime without `xcodebuild` (#3663): where a download may come from
//! (`source`), the shared cache farm hosts read before they download, and the checks a disk image
//! passes before anything stages it.
//!
//! - **Sources**: `catalog` (Apple's public catalog, `runtime_catalog`), `cache` (a shared
//!   directory, a read-only HTTPS mirror or a bucket of an S3-compatible store), `xcodebuild` (the
//!   stock tool), `auto` (cache, then catalog, then `xcodebuild`).
//! - **The cache**: `<cache>/<os>-<build>/manifest.json` names the image beside it and its size
//!   and SHA-256; a directory is a path, a mirror is the same files over HTTP, and `s3` reads them
//!   from a bucket with signed requests (`sigv4`, `aws_credentials`, `instance_role`). A host verifies an
//!   entry as if it had downloaded it: the image must have the manifest's size and digest, or it
//!   is refused, so a cache that was edited or truncated never stages a bad image. A stage fills a
//!   directory ([`store`]) and, when asked to, a bucket (`s3::write`), and `installed` makes an entry of a runtime
//!   that is on this Mac (sim-api-tooling's `apple_installed.rs`).
//! - **Bounds**: every download has a size limit (the catalog's stated size, at most
//!   [`MAX_IMAGE_BYTES`]; a manifest or catalog has its own, smaller one) and stops past it.
//! - **Paths**: a name from a catalog URL or a manifest is one path component
//!   ([`safe_name`]); anything that could leave the destination is refused.
//!
//! Downloads run through `curl` (resumable, the system's TLS), as `emu-sdk`'s do, behind the
//! [`Fetch`] trait so tests give a fake or point `curl` at a local server. Addresses go to `curl`
//! on its standard input, and messages show them without the query. `xcode_install` gets an Xcode's
//! `.xip` from an address or a bucket through the same code and by the same rules (#3662).

pub mod aws_credentials;
mod instance_role;
pub mod s3;
mod sigv4;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sim_core::curl_retry;
use sim_core::dirs::address_shown;

use aws_credentials::Var;

/// Apple's public runtime catalog; answers without authentication.
pub const CATALOG_URL: &str = "https://devimages-cdn.apple.com/downloads/xcode/simulators/index2.dvtdownloadableindex";

/// The most a catalog may be (it is about 600 KB today).
pub const MAX_CATALOG_BYTES: u64 = 16 * 1024 * 1024;

/// The most a cache manifest may be.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// The most one disk image may be; the largest runtimes are about 11 GB.
pub const MAX_IMAGE_BYTES: u64 = 40 * 1024 * 1024 * 1024;

/// The file in a cache entry's directory that names its image.
pub const ENTRY_MANIFEST: &str = "manifest.json";

/// Where a runtime may come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The cache, then the catalog, then `xcodebuild`.
    Auto,
    Catalog,
    Xcodebuild,
    Cache,
    /// A runtime this Mac has installed, for the cache only: nothing is downloaded or staged (#6183).
    Installed,
}

impl Source {
    pub fn parse(text: &str) -> Result<Source, String> {
        match text {
            "auto" => Ok(Source::Auto),
            "catalog" => Ok(Source::Catalog),
            "xcodebuild" => Ok(Source::Xcodebuild),
            "cache" => Ok(Source::Cache),
            "installed" => Ok(Source::Installed),
            other => Err(format!("`source` is auto, catalog, xcodebuild, cache or installed, not '{other}'")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Source::Auto => "auto",
            Source::Catalog => "catalog",
            Source::Xcodebuild => "xcodebuild",
            Source::Cache => "cache",
            Source::Installed => "installed",
        }
    }

    pub fn uses_cache(self) -> bool {
        matches!(self, Source::Auto | Source::Cache)
    }

    pub fn uses_catalog(self) -> bool {
        matches!(self, Source::Auto | Source::Catalog)
    }

    pub fn uses_xcodebuild(self) -> bool {
        matches!(self, Source::Auto | Source::Xcodebuild)
    }
}

/// A shared cache: a directory (read and written), a mirror's base URL (read only) or a bucket (read, and written
/// when a call asks for it).
#[derive(Clone, PartialEq, Eq)]
pub enum Cache {
    /// An absolute path: a relative one would mean the working directory of whichever process
    /// runs the call, and a server's isn't the caller's.
    Dir(PathBuf),
    /// `base` has no query or fragment; `query` (a token, say) is added to each request and never
    /// echoed.
    Url { base: String, query: Option<String> },
    /// `s3://bucket/prefix`, on AWS or on the store at `endpoint` (`https://host[:port]`). `prefix`
    /// has no slash at either end and may be empty. `region`: `None` asks the AWS CLI's configuration, then
    /// the instance on a host that is set to (`aws_credentials`).
    S3 { bucket: String, prefix: String, endpoint: Option<String>, region: Option<String> },
}

/// As [`Cache::describe`].
impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cache({})", self.describe())
    }
}

impl Cache {
    /// `--cache <dir|https URL|s3://bucket/prefix>`. A bucket's endpoint and region come from this
    /// process's environment.
    pub fn parse(text: &str) -> Result<Cache, String> {
        Cache::parse_with(text, &|key| std::env::var_os(key))
    }

    /// [`Cache::parse`] with the environment passed in.
    pub fn parse_with(text: &str, var: Var<'_>) -> Result<Cache, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("the cache is empty: name a directory, an https URL or s3://bucket/prefix".into());
        }
        if let Some(remote) = Cache::remote(text, var) {
            return remote;
        }
        let dir = PathBuf::from(text);
        if !dir.is_absolute() {
            return Err(format!(
                "the cache directory '{}' must be an absolute path: a relative one means the working directory of whichever process runs the call",
                address_shown(text)
            ));
        }
        Ok(Cache::Dir(dir))
    }

    /// `text` as an https address or a bucket, by the rules both have; `None` when it is neither. An
    /// Xcode's `.xip` is read from the same places (`xcode_install`).
    pub(crate) fn remote(text: &str, var: Var<'_>) -> Option<Result<Cache, String>> {
        if text.starts_with("s3://") {
            return Some(s3::parse(text, var));
        }
        (text.starts_with("http://") || text.starts_with("https://")).then(|| {
            url_allowed(text)?;
            if text.contains('#') {
                return Err(format!("'{}' has a fragment (`#`), which no server is sent: leave it out", address_shown(text)));
            }
            let (base, query) = match text.split_once('?') {
                Some((b, q)) => (b, (!q.is_empty()).then(|| q.to_owned())),
                None => (text, None),
            };
            Ok(Cache::Url { base: base.trim_end_matches('/').to_owned(), query })
        })
    }

    /// What results and logs say: the directory, the URL without its query, or the bucket and prefix.
    pub fn describe(&self) -> String {
        match self {
            Cache::Dir(p) => p.display().to_string(),
            Cache::Url { base, .. } => base.clone(),
            Cache::S3 { bucket, prefix, .. } if prefix.is_empty() => format!("s3://{bucket}"),
            Cache::S3 { bucket, prefix, .. } => format!("s3://{bucket}/{prefix}"),
        }
    }

    /// The URL of `rel` (`ios-22G86/manifest.json`) on a mirror, with the query. A bucket's objects
    /// have none anyone may just fetch: [`Fetch::get_from`] signs its requests.
    pub fn url_of(&self, rel: &str) -> Option<String> {
        match self {
            Cache::Dir(_) | Cache::S3 { .. } => None,
            Cache::Url { base, query } => Some(match query {
                Some(q) => format!("{base}/{rel}?{q}"),
                None => format!("{base}/{rel}"),
            }),
        }
    }
}

/// Whether `url` may be fetched: `https`, or `http` to this host only (a test server); no
/// credentials and no characters a command line or header could misread.
pub fn url_allowed(url: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("'{}' isn't a URL simee fetches from: {why}", address_shown(url)));
    if url.bytes().any(|b| b.is_ascii_control() || b == b' ' || b == b'\\') {
        return bad("it has a space, control character or backslash");
    }
    let (secure, rest) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(r), _) => (true, r),
        (None, Some(r)) => (false, r),
        _ => return bad("it isn't http or https"),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return bad("it has no host, or names credentials");
    }
    let host = authority.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(authority, |(h, _)| h);
    if !secure && !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return bad("plain http is only for this host; use https");
    }
    Ok(())
}

/// A file name from outside (a URL's last segment, a manifest): one path component that can't
/// leave the directory it is joined to.
pub fn safe_name(name: &str) -> Result<&str, String> {
    let bad = |why: &str| Err(format!("'{name}' isn't a file name simee writes: {why}"));
    if name.is_empty() || name.len() > 200 {
        return bad("it is empty or too long");
    }
    if name == "." || name == ".." || name.starts_with('.') {
        return bad("it is a dot name");
    }
    if name.bytes().any(|b| b == b'/' || b == b'\\' || b == 0 || b.is_ascii_control()) {
        return bad("it has a separator or control character");
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+')) {
        return bad("it has characters other than letters, digits and . _ - +");
    }
    Ok(name)
}

/// The disk image's name in `url`: its last path segment, which must be a safe `.dmg` name.
pub fn image_name(url: &str) -> Result<String, String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or_default();
    let name = safe_name(last)?;
    if !name.to_ascii_lowercase().ends_with(".dmg") {
        return Err(format!("'{name}' isn't a disk image (.dmg): `simctl runtime add` takes one"));
    }
    Ok(name.to_owned())
}

/// What a cache says of one runtime's image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub bytes: u64,
    /// Lower-case hex SHA-256 of the image.
    pub sha256: String,
}

/// `<os>-<build>`: an entry's directory in a cache (the stage directory's name too).
pub fn entry_dir(os: &str, build: &str) -> String {
    format!("{os}-{build}")
}

/// An entry's manifest as written.
pub fn entry_manifest(os: &str, build: &str, e: &Entry) -> String {
    json!({"manifest_version": 1, "platform": os, "build": build, "name": e.name, "bytes": e.bytes, "sha256": e.sha256}).to_string()
}

pub(crate) fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Reads an entry's manifest for `os` and `build`: it must name that runtime, a safe image name,
/// a size within [`MAX_IMAGE_BYTES`] and a SHA-256.
pub fn parse_entry(text: &str, os: &str, build: &str) -> Result<Entry, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("the cache manifest isn't JSON: {e}"))?;
    if v["platform"].as_str() != Some(os) || !v["build"].as_str().is_some_and(|b| b.eq_ignore_ascii_case(build)) {
        return Err(format!("the cache manifest names {} {}, not {os} {build}", v["platform"], v["build"]));
    }
    let name = safe_name(v["name"].as_str().unwrap_or_default())?.to_owned();
    let bytes =
        v["bytes"].as_u64().filter(|b| (1..=MAX_IMAGE_BYTES).contains(b)).ok_or("the cache manifest's size is missing or out of range")?;
    let sha256 = v["sha256"].as_str().map(str::to_ascii_lowercase).filter(|s| is_sha256(s)).ok_or("the cache manifest has no SHA-256")?;
    Ok(Entry { name, bytes, sha256 })
}

/// The size and SHA-256 of `path`, read in blocks; `Err` when `canceled` says so.
pub fn hash_file(path: &Path, canceled: &dyn Fn() -> bool) -> Result<(u64, String), String> {
    hash_file_watched(path, canceled, &|_| {})
}

/// [`hash_file`], telling `progress` the bytes read so far.
pub fn hash_file_watched(path: &Path, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<(u64, String), String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut hasher, mut total, mut buf) = (Sha256::new(), 0u64, vec![0u8; 1 << 20]);
    loop {
        if canceled() {
            return Err("canceled".into());
        }
        let n = f.read(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
        progress(total);
    }
    Ok((total, hex(&hasher.finalize())))
}

/// A SHA-256 of bytes that come one block after the other.
#[derive(Default)]
pub struct Hash(Sha256);

impl Hash {
    pub fn add(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// Lower-case hex.
    pub fn hex(self) -> String {
        hex(&self.0.finalize())
    }
}

/// The SHA-256 of `bytes`, lower-case hex.
pub fn hash_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Why an image didn't pass its check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unverified {
    /// It has another size or SHA-256.
    Differs(String),
    /// It couldn't be read to its end, or the call was canceled: this says nothing about the image.
    Unread(String),
}

impl Unverified {
    pub fn reason(self) -> String {
        match self {
            Unverified::Differs(why) | Unverified::Unread(why) => why,
        }
    }
}

/// Checks the image at `path` has `size` bytes and, when known, SHA-256 `sha`. Returns the digest
/// it has. The size is checked first, so a wrong-sized file isn't hashed.
pub fn verify(path: &Path, size: u64, sha: Option<&str>, canceled: &dyn Fn() -> bool) -> Result<String, String> {
    check(path, size, sha, canceled).map_err(Unverified::reason)
}

/// [`verify`], telling an image that differs from one that wasn't read.
pub fn check(path: &Path, size: u64, sha: Option<&str>, canceled: &dyn Fn() -> bool) -> Result<String, Unverified> {
    let have = std::fs::metadata(path).map_err(|e| Unverified::Unread(format!("{}: {e}", path.display())))?.len();
    if have != size {
        return Err(Unverified::Differs(format!("the image is {have} bytes, not the {size} expected")));
    }
    let (_, digest) = hash_file(path, canceled).map_err(Unverified::Unread)?;
    match sha {
        Some(want) if !want.eq_ignore_ascii_case(&digest) => {
            Err(Unverified::Differs(format!("the image's SHA-256 is {digest}, not the {want} expected")))
        }
        _ => Ok(digest),
    }
}

/// Reads at most `max` bytes of a small file; `Err` when it is longer.
pub fn read_bounded(path: &Path, max: u64) -> Result<String, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut text = String::new();
    f.take(max + 1).read_to_string(&mut text).map_err(|e| format!("{}: {e}", path.display()))?;
    if text.len() as u64 > max {
        return Err(format!("{} is larger than {max} bytes", path.display()));
    }
    Ok(text)
}

/// One bounded download.
pub trait Fetch {
    /// Downloads `url` into `dest` (resuming a partial file there), refusing more than `max`
    /// bytes. `progress` is told the bytes so far; a true `canceled` stops it, keeping the file.
    fn get(&self, url: &str, dest: &Path, max: u64, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<(), String>;

    /// Downloads `rel` (`ios-22G86/manifest.json`) of the mirror or bucket `cache`, as [`Fetch::get`] does.
    fn get_from(
        &self,
        cache: &Cache,
        rel: &str,
        dest: &Path,
        max: u64,
        canceled: &dyn Fn() -> bool,
        progress: &dyn Fn(u64),
    ) -> Result<(), String> {
        match cache.url_of(rel) {
            Some(url) => self.get(&url, dest, max, canceled, progress),
            None => Err(format!("{} isn't read over https", cache.describe())),
        }
    }

    /// What is directly under the bucket's prefix `cache`: `None` when the credentials may not list it. Only a
    /// bucket has such a list. The answer goes through the file `scratch`, which is gone before and after.
    fn list(&self, cache: &Cache, _scratch: &Path, _canceled: &dyn Fn() -> bool) -> Result<Option<Vec<s3::Listed>>, String> {
        Err(format!("{} has no list of its files", cache.describe()))
    }

    /// Stores a runtime in the bucket `cache` (`s3::write`). `progress` is told the image's bytes stored so far.
    fn store(&self, cache: &Cache, _fill: &Fill<'_>, _canceled: &dyn Fn() -> bool, _progress: &dyn Fn(u64)) -> Result<s3::Stored, String> {
        Err(format!("simee doesn't write to {}", cache.describe()))
    }
}

/// A verified runtime image to store in a bucket.
pub struct Fill<'a> {
    pub os: &'a str,
    pub build: &'a str,
    pub image: &'a Path,
    pub entry: &'a Entry,
    /// A folder for one part of the image at a time and for the store's answers; none of them stays.
    pub scratch: &'a Path,
}

/// Downloads a small text document (the catalog, a manifest) to `scratch` and reads it.
pub fn fetch_text(fetch: &dyn Fetch, url: &str, scratch: &Path, max: u64, canceled: &dyn Fn() -> bool) -> Result<String, String> {
    url_allowed(url)?;
    through(scratch, max, || fetch.get(url, scratch, max, canceled, &|_| {}))
}

/// [`fetch_text`] of `rel` in the mirror or bucket `cache`.
pub fn fetch_text_from(
    fetch: &dyn Fetch,
    cache: &Cache,
    rel: &str,
    scratch: &Path,
    max: u64,
    canceled: &dyn Fn() -> bool,
) -> Result<String, String> {
    through(scratch, max, || fetch.get_from(cache, rel, scratch, max, canceled, &|_| {}))
}

/// What `get` writes to `scratch`, which is gone before and after.
fn through(scratch: &Path, max: u64, get: impl FnOnce() -> Result<(), String>) -> Result<String, String> {
    let _ = std::fs::remove_file(scratch);
    let got = get().and_then(|()| read_bounded(scratch, max));
    let _ = std::fs::remove_file(scratch);
    got
}

/// One request curl makes.
struct Request {
    url: String,
    /// What messages call it.
    shown: String,
    /// `name: value`.
    headers: Vec<String>,
    /// The address itself answers: no redirect is followed, and the caller judges the status.
    direct: bool,
    /// Anything but a plain download; only for a direct one.
    send: Option<Sending>,
}

/// A request that isn't a plain `GET`: what it sends and where the answer's headers go. It isn't resumed.
struct Sending {
    method: &'static str,
    /// The file that is the body.
    body: Option<PathBuf>,
    headers_to: PathBuf,
    /// [`Curl::stall_secs`] for this one.
    stall_secs: u32,
    /// A Ctrl-C at a terminal doesn't reach its curl, only this process.
    own_group: bool,
}

impl Request {
    /// curl's configuration for it, which curl reads on its standard input.
    fn config(&self) -> Result<String, String> {
        let mut out = setting("url", &self.url)?;
        for h in &self.headers {
            out.push_str(&setting("header", h)?);
        }
        Ok(out)
    }
}

/// One line of a curl configuration file: `name = "value"`, quoted by its rules.
fn setting(name: &str, value: &str) -> Result<String, String> {
    if value.chars().any(char::is_control) {
        return Err(format!("a {name} for curl has a control character"));
    }
    Ok(format!("{name} = \"{}\"\n", value.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// Leaves the `AWS_*` among `names`, the environment's variables, out of what `curl` gets.
fn keep_aws_variables_from(curl: &mut Command, names: impl IntoIterator<Item = std::ffi::OsString>) {
    for key in names {
        if key.to_string_lossy().starts_with("AWS_") {
            curl.env_remove(key);
        }
    }
}

/// How one try ended.
struct Tried {
    exit: ExitStatus,
    /// The answer's status; only for a [`Request::direct`] one, and `None` when there was no answer.
    http: Option<u16>,
    /// What curl said.
    said: String,
}

/// Waits `delay`; `Err` when `canceled` says so.
fn pause(delay: Duration, canceled: &dyn Fn() -> bool) -> Result<(), String> {
    let end = Instant::now() + delay;
    while Instant::now() < end {
        if canceled() {
            return Err("canceled".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Under this many bytes a second for [`STALL_SECS`] a transfer has stalled: curl ends it, and it is
/// tried again from where it stopped. This is to find a server that sends nothing, not a slow line: at
/// 1 KB/s a runtime of several GB would take months, and a full minute outlasts a busy server's pause.
const STALL_BYTES: u32 = 1000;

/// How long a transfer may stay under [`STALL_BYTES`] a second.
const STALL_SECS: u32 = 60;

/// A try that brought this much makes the count of retries start again: a runtime of several GB takes
/// hours on a slow line, and a few breaks in that time are no reason to drop what is there. It is far
/// more than a server that is failing sends, and every new count costs one, so a download still ends.
const PROGRESS_BYTES: u64 = 64 * 1024 * 1024;

/// `curl`: the system's, as `emu-sdk` uses.
pub struct Curl {
    pub program: PathBuf,
    /// After how many seconds of (almost) nothing a transfer has stalled: a minute, except in tests.
    pub stall_secs: u32,
    /// The longest wait between two tries: no limit, except in tests.
    pub longest_wait: Duration,
    /// How much a try must bring for the retries to be counted anew: 64 MB, except in tests.
    pub progress_bytes: u64,
    /// The most one request of an upload sends; a larger image goes in parts of this size: 64 MB, except in tests.
    pub part_bytes: u64,
}

impl Default for Curl {
    fn default() -> Curl {
        let system = Path::new("/usr/bin/curl");
        let program = if system.exists() { system.to_owned() } else { PathBuf::from("curl") };
        Curl { program, stall_secs: STALL_SECS, longest_wait: Duration::MAX, progress_bytes: PROGRESS_BYTES, part_bytes: s3::PART_BYTES }
    }
}

impl Curl {
    /// How many retries count, after `retried` of them and a try that took the file from `had` to `has` bytes.
    fn counted(&self, retried: u32, had: u64, has: u64) -> u32 {
        if has.saturating_sub(had) >= self.progress_bytes { 0 } else { retried }
    }

    /// The command for one try, without the address and the headers. `names` are the environment's
    /// variables, of which curl gets no `AWS_*`.
    fn command(
        &self,
        request: &Request,
        dest: &Path,
        max: u64,
        http1: bool,
        names: impl IntoIterator<Item = std::ffi::OsString>,
    ) -> Command {
        let mut curl = Command::new(&self.program);
        if request.direct {
            // A signed request is exactly what simee asks for: no `.curlrc`. `-q` counts only as the first argument.
            curl.arg("-q");
            let https = request.url.starts_with("https://");
            if !https {
                // A store on this host is reached directly.
                curl.args(["--noproxy", "*"]);
            }
            let proto = if https { "=https" } else { "=http" };
            curl.args(["--path-as-is", "--proto", proto, "--write-out", "%{http_code}"]);
        } else {
            // `--proto-redir`: a redirect may only go to https.
            curl.args(["--fail", "--location", "--proto", "=http,https", "--proto-redir", "=https"]);
        }
        // `--globoff`: an address is one address, whatever brackets and braces are in its query.
        curl.args(["--silent", "--show-error", "--globoff"]);
        let stall_secs = match &request.send {
            None => {
                curl.args(["--continue-at", "-"]);
                self.stall_secs
            }
            Some(s) => {
                match s.method {
                    "HEAD" => curl.arg("--head"),
                    method => curl.args(["--request", method]),
                };
                if let Some(body) = &s.body {
                    curl.arg("--upload-file").arg(body);
                }
                curl.arg("--dump-header").arg(&s.headers_to);
                if s.own_group {
                    #[cfg(unix)]
                    std::os::unix::process::CommandExt::process_group(&mut curl, 0);
                    // CREATE_NEW_PROCESS_GROUP.
                    #[cfg(windows)]
                    std::os::windows::process::CommandExt::creation_flags(&mut curl, 0x200);
                }
                s.stall_secs
            }
        };
        // `--max-filesize` stops a server that announces too much; the watch in `once` stops one that doesn't.
        curl.args(http1.then_some("--http1.1"))
            .args(["--speed-limit", &STALL_BYTES.to_string(), "--speed-time", &stall_secs.to_string()])
            .args(["--connect-timeout", "30", "--max-filesize", &max.to_string(), "--config", "-", "--output"])
            .arg(dest);
        keep_aws_variables_from(&mut curl, names);
        curl
    }

    /// One try. `Err` is what no other try would change.
    fn once(
        &self,
        request: &Request,
        dest: &Path,
        max: u64,
        http1: bool,
        canceled: &dyn Fn() -> bool,
        progress: &dyn Fn(u64),
    ) -> Result<Tried, String> {
        let config = request.config()?;
        let mut child = self
            .command(request, dest, max, http1, std::env::vars_os().map(|(key, _)| key))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("couldn't run {}: {e}", self.program.display()))?;
        if let Some(mut stdin) = child.stdin.take() {
            // A curl that ended without reading it says why by its exit code.
            let _ = stdin.write_all(config.as_bytes());
        }
        let too_much = || format!("{} sent more than the {max} bytes allowed", request.shown);
        let stop = |child: &mut std::process::Child| {
            let _ = child.kill();
            let _ = child.wait();
        };
        loop {
            match child.try_wait() {
                Ok(Some(exit)) => {
                    let (mut answered, mut said) = (String::new(), String::new());
                    if let Some(o) = child.stdout.take() {
                        let _ = o.take(64).read_to_string(&mut answered);
                    }
                    if let Some(e) = child.stderr.take() {
                        let _ = e.take(4096).read_to_string(&mut said);
                    }
                    let size = std::fs::metadata(dest).map_or(0, |m| m.len());
                    if size > max {
                        let _ = std::fs::remove_file(dest);
                        return Err(too_much());
                    }
                    // curl writes 000 when there was no answer.
                    let http = answered.trim().parse().ok().filter(|s| *s >= 100);
                    return Ok(Tried { exit, http, said });
                }
                Ok(None) => {}
                Err(e) => {
                    stop(&mut child);
                    return Err(format!("waiting for curl: {e}"));
                }
            }
            let size = std::fs::metadata(dest).map_or(0, |m| m.len());
            if size > max {
                stop(&mut child);
                let _ = std::fs::remove_file(dest);
                return Err(too_much());
            }
            if canceled() {
                stop(&mut child);
                return Err("canceled".into());
            }
            progress(size);
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Fetch for Curl {
    fn get(&self, url: &str, dest: &Path, max: u64, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<(), String> {
        url_allowed(url)?;
        let request = Request { url: url.to_owned(), shown: address_shown(url), headers: Vec::new(), direct: false, send: None };
        let (mut retried, mut http1, mut restarted) = (0, false, false);
        let length = || std::fs::metadata(dest).map_or(0, |m| m.len());
        loop {
            let had = length();
            let tried = self.once(&request, dest, max, http1, canceled, progress)?;
            // The caller checks what is in the file: curl's exit code is no proof that it is whole (#5645).
            if tried.exit.success() {
                return if dest.is_file() { Ok(()) } else { Err(format!("fetching {}: curl saved nothing", request.shown)) };
            }
            // The server answered a range with the whole file: curl's 33.
            if tried.exit.code() == Some(33) && had > 0 && !restarted {
                restarted = true;
                std::fs::remove_file(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
                continue;
            }
            retried = self.counted(retried, had, length());
            let Some(again) = curl_retry::retry(tried.exit.code(), curl_retry::http_status(&tried.said), retried) else {
                return Err(format!("fetching {}: {}: {}", request.shown, tried.exit, said_of(&tried.said, url)));
            };
            retried += 1;
            http1 |= again.http1;
            pause(again.delay.min(self.longest_wait), canceled)?;
        }
    }

    fn get_from(
        &self,
        cache: &Cache,
        rel: &str,
        dest: &Path,
        max: u64,
        canceled: &dyn Fn() -> bool,
        progress: &dyn Fn(u64),
    ) -> Result<(), String> {
        match cache.url_of(rel) {
            Some(url) => self.get(&url, dest, max, canceled, progress),
            None => s3::S3Fetch::of_host(self).get(cache, rel, dest, max, canceled, progress),
        }
    }

    fn list(&self, cache: &Cache, scratch: &Path, canceled: &dyn Fn() -> bool) -> Result<Option<Vec<s3::Listed>>, String> {
        s3::S3Fetch::of_host(self).list(cache, scratch, canceled)
    }

    fn store(&self, cache: &Cache, fill: &Fill<'_>, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<s3::Stored, String> {
        s3::S3Fetch::of_host(self).store(cache, fill, canceled, progress)
    }
}

/// What curl said about `url`, with the address shown without its query.
fn said_of(said: &str, url: &str) -> String {
    let said = said.trim().replace(url, &address_shown(url));
    match url.split_once('?') {
        Some((_, query)) if !query.is_empty() => said.replace(query, "..."),
        _ => said,
    }
}

/// A random number fixed for this process: two hosts writing one shared cache can have the same
/// pid, never the same nonce (a per-process `RandomState` key mixed with the clock).
fn process_nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    static NONCE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *NONCE.get_or_init(|| {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        h.finish()
    })
}

/// `<name>.<pid>-<nonce>-<n>.<ext>` beside `path`.
fn sibling_name(path: &Path, ext: &str, pid: u32, nonce: u64, n: u64) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!("{name}.{pid}-{nonce:016x}-{n}.{ext}"))
}

/// A temp name beside `path` no other writer (thread, process or host) uses.
pub fn unique_sibling(path: &Path, ext: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    sibling_name(path, ext, std::process::id(), process_nonce(), COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Copies `from` to `to` (`std::fs::copy`: a clone on APFS), writing through a `.part` file so a
/// reader never sees half an image.
pub fn copy_atomic(from: &Path, to: &Path) -> Result<(), String> {
    let part = unique_sibling(to, "part");
    std::fs::copy(from, &part).map_err(|e| format!("copying {} to {}: {e}", from.display(), part.display()))?;
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

/// Writes `entry` into the cache directory `cache`: the image first, the manifest last and
/// atomically, so a reader finding a manifest finds its image. An entry that is already there is
/// left alone.
pub fn store(cache: &Path, os: &str, build: &str, image: &Path, entry: &Entry) -> Result<(), String> {
    let dir = cache.join(entry_dir(os, build));
    // Present only when the manifest matches and the image has the digest: a same-size corrupt
    // image is rewritten.
    if read_bounded(&dir.join(ENTRY_MANIFEST), MAX_MANIFEST_BYTES).ok().and_then(|t| parse_entry(&t, os, build).ok()).as_ref()
        == Some(entry)
        && verify(&dir.join(safe_name(&entry.name)?), entry.bytes, Some(&entry.sha256), &|| false).is_ok()
    {
        return Ok(());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    copy_atomic(image, &dir.join(safe_name(&entry.name)?))?;
    let tmp = unique_sibling(&dir.join(ENTRY_MANIFEST), "tmp");
    let mut f = std::fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(entry_manifest(os, build, entry).as_bytes()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dir.join(ENTRY_MANIFEST)).map_err(|e| format!("{}: {e}", dir.display()))
}

#[cfg(test)]
#[path = "runtime_fetch_tests.rs"]
mod tests;
