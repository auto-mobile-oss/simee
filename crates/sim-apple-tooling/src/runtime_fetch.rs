//! Fetching a simulator runtime without `xcodebuild` (#3663): where a download may come from
//! (`source`), the shared cache farm hosts read before they download, and the checks a disk image
//! passes before anything stages it.
//!
//! - **Sources**: `catalog` (Apple's public catalog, `runtime_catalog`), `cache` (a shared
//!   directory or a read-only HTTPS mirror), `xcodebuild` (the stock tool), `auto` (cache, then
//!   catalog, then `xcodebuild`).
//! - **The cache**: `<cache>/<os>-<build>/manifest.json` names the image beside it and its size
//!   and SHA-256; a directory is a path, a mirror is the same files over HTTP. A host verifies an
//!   entry as if it had downloaded it: the image must have the manifest's size and digest, or it
//!   is refused, so a cache that was edited or truncated never stages a bad image.
//! - **Bounds**: every download has a size limit (the catalog's stated size, at most
//!   [`MAX_IMAGE_BYTES`]; a manifest or catalog has its own, smaller one) and stops past it.
//! - **Paths**: a name from a catalog URL or a manifest is one path component
//!   ([`safe_name`]); anything that could leave the destination is refused.
//!
//! Downloads run through `curl` (resumable, the system's TLS), as `emu-sdk`'s do, behind the
//! [`Fetch`] trait so tests give a fake or point `curl` at a local server.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sim_core::curl_retry;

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
}

impl Source {
    pub fn parse(text: &str) -> Result<Source, String> {
        match text {
            "auto" => Ok(Source::Auto),
            "catalog" => Ok(Source::Catalog),
            "xcodebuild" => Ok(Source::Xcodebuild),
            "cache" => Ok(Source::Cache),
            other => Err(format!("`source` is auto, catalog, xcodebuild or cache, not '{other}'")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Source::Auto => "auto",
            Source::Catalog => "catalog",
            Source::Xcodebuild => "xcodebuild",
            Source::Cache => "cache",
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

/// A shared cache: a directory (read and written) or a mirror's base URL (read only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cache {
    /// An absolute path: a relative one would mean the working directory of whichever process
    /// runs the call, and a server's isn't the caller's.
    Dir(PathBuf),
    /// `base` has no query or fragment; `query` (a token, say) is added to each request and never
    /// echoed.
    Url { base: String, query: Option<String> },
}

impl Cache {
    /// `--cache <dir|https URL>`.
    pub fn parse(text: &str) -> Result<Cache, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("the cache is empty: name a directory or an https URL".into());
        }
        if text.starts_with("http://") || text.starts_with("https://") {
            url_allowed(text)?;
            if text.contains('#') {
                return Err("a cache URL has no fragment".into());
            }
            let (base, query) = match text.split_once('?') {
                Some((b, q)) => (b, (!q.is_empty()).then(|| q.to_owned())),
                None => (text, None),
            };
            return Ok(Cache::Url { base: base.trim_end_matches('/').to_owned(), query });
        }
        let dir = PathBuf::from(text);
        if !dir.is_absolute() {
            return Err(format!(
                "the cache directory '{text}' must be an absolute path: a relative one means the working directory of whichever process runs the call"
            ));
        }
        Ok(Cache::Dir(dir))
    }

    /// What results and logs say: the directory, or the URL without its query.
    pub fn describe(&self) -> String {
        match self {
            Cache::Dir(p) => p.display().to_string(),
            Cache::Url { base, .. } => base.clone(),
        }
    }

    /// The URL of `rel` (`ios-22G86/manifest.json`) on a mirror, with the query.
    pub fn url_of(&self, rel: &str) -> Option<String> {
        match self {
            Cache::Dir(_) => None,
            Cache::Url { base, query } => Some(match query {
                Some(q) => format!("{base}/{rel}?{q}"),
                None => format!("{base}/{rel}"),
            }),
        }
    }
}

/// `url` without its query and fragment: what an error or a result may say of it.
pub fn redact(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

/// Whether `url` may be fetched: `https`, or `http` to this host only (a test server); no
/// credentials and no characters a command line or header could misread.
pub fn url_allowed(url: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("'{url}' isn't a URL simee fetches from: {why}"));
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

fn is_sha256(s: &str) -> bool {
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
    }
    Ok((total, hex(&hasher.finalize())))
}

/// The SHA-256 of `bytes`, lower-case hex.
pub fn hash_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks the image at `path` has `size` bytes and, when known, SHA-256 `sha`. Returns the digest
/// it has. The size is checked first, so a wrong-sized file isn't hashed.
pub fn verify(path: &Path, size: u64, sha: Option<&str>, canceled: &dyn Fn() -> bool) -> Result<String, String> {
    let have = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
    if have != size {
        return Err(format!("the image is {have} bytes, not the {size} expected"));
    }
    let (_, digest) = hash_file(path, canceled)?;
    match sha {
        Some(want) if !want.eq_ignore_ascii_case(&digest) => Err(format!("the image's SHA-256 is {digest}, not the {want} expected")),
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
}

/// Downloads a small text document (the catalog, a manifest) to `scratch` and reads it.
pub fn fetch_text(fetch: &dyn Fetch, url: &str, scratch: &Path, max: u64, canceled: &dyn Fn() -> bool) -> Result<String, String> {
    url_allowed(url)?;
    let _ = std::fs::remove_file(scratch);
    let got = fetch.get(url, scratch, max, canceled, &|_| {}).and_then(|()| read_bounded(scratch, max));
    let _ = std::fs::remove_file(scratch);
    got
}

/// `curl`: the system's, as `emu-sdk` uses.
pub struct Curl {
    pub program: PathBuf,
}

impl Default for Curl {
    fn default() -> Curl {
        let system = Path::new("/usr/bin/curl");
        Curl { program: if system.exists() { system.to_owned() } else { PathBuf::from("curl") } }
    }
}

impl Curl {
    /// One try: how curl ended and what it said. `Err` is what no other try would change.
    fn once(
        &self,
        url: &str,
        dest: &Path,
        max: u64,
        http1: bool,
        canceled: &dyn Fn() -> bool,
        progress: &dyn Fn(u64),
    ) -> Result<(ExitStatus, String), String> {
        let mut child = Command::new(&self.program)
            // `--proto-redir`: a redirect may only go to https. `--max-filesize` stops a server
            // that announces too much; the watch below stops one that doesn't.
            .args(["--fail", "--silent", "--show-error", "--location", "--proto", "=http,https", "--proto-redir", "=https"])
            .args(http1.then_some("--http1.1"))
            .args(["--connect-timeout", "30", "--continue-at", "-", "--max-filesize", &max.to_string(), "--output"])
            .arg(dest)
            .arg("--")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("couldn't run {}: {e}", self.program.display()))?;
        let stop = |child: &mut std::process::Child| {
            let _ = child.kill();
            let _ = child.wait();
        };
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let mut err = String::new();
                    if let Some(mut e) = child.stderr.take() {
                        let _ = e.by_ref().take(4096).read_to_string(&mut err);
                    }
                    let size = std::fs::metadata(dest).map_or(0, |m| m.len());
                    if size > max {
                        let _ = std::fs::remove_file(dest);
                        return Err(format!("{} sent more than the {max} bytes allowed", redact(url)));
                    }
                    return Ok((status, err));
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
                return Err(format!("{} sent more than the {max} bytes allowed", redact(url)));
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
        let (mut retried, mut http1) = (0, false);
        loop {
            let (status, err) = self.once(url, dest, max, http1, canceled, progress)?;
            // The caller checks what is in the file: curl's exit code is no proof that it is whole (#5645).
            if status.success() {
                return if dest.is_file() { Ok(()) } else { Err(format!("fetching {}: curl saved nothing", redact(url))) };
            }
            let Some(again) = curl_retry::retry(status.code(), curl_retry::http_status(&err), retried) else {
                return Err(format!("fetching {}: {}: {}", redact(url), status, err.trim().replace(url, redact(url))));
            };
            retried += 1;
            http1 |= again.http1;
            let end = Instant::now() + again.delay;
            while Instant::now() < end {
                if canceled() {
                    return Err("canceled".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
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
