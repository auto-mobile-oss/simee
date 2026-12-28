//! Provisions an Android SDK without Java, sdkmanager or avdmanager.
//!
//! Packages (platform-tools, system images) are resolved from Google's repository manifests,
//! downloaded with macOS's own `/usr/bin/curl` (resumable, into `<sdk>/.downloads`), checked
//! against the manifest's size and sha1, unpacked in-process (`archive`, the `zip` crate) into a
//! temporary directory under the SDK and renamed into the standard layout. Shelling out to the
//! system's curl keeps a TLS stack out of the binary; unpacking in-process works the same on every
//! host, Windows included, which ships curl but no `unzip` (#3671). The host renderer is unpacked
//! out of the `emulator` package the same way, into simee's own directory (see [`renderer`]).
//! Windows runs System32's `curl.exe` and other hosts (Linux, for preparing images and AVDs) the
//! `curl` on their `PATH`.

pub mod adb;
mod archive;
pub mod cache;
pub mod dhu;
pub mod fork;
pub mod hostart;
pub mod license;
pub mod local;
pub(crate) mod manifest;
mod pinned;
pub mod qemu;
pub mod renderer;
pub mod stage;
pub mod tracing;
pub mod update;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use sha1::Digest;
use sim_core::curl_retry;

pub use manifest::{
    Archive, CHANNELS, Download, Host, License, Manifest, RemotePackage, Revision, SysImagePath, channels_up_to, install_dir,
    parse_site_list, system_image_path,
};

/// Google's SDK repository.
pub const REPO_URL: &str = "https://dl.google.com/android/repository/";

/// The repository to provision from: `$SDK_TEST_BASE_URL` (the variable sdkmanager honors, for
/// mirrors and offline use; `file://` works), else [`REPO_URL`].
pub fn repository_base() -> String {
    match std::env::var("SDK_TEST_BASE_URL") {
        Ok(base) if !base.is_empty() => {
            if base.ends_with('/') {
                base
            } else {
                base + "/"
            }
        }
        _ => REPO_URL.to_owned(),
    }
}

/// The main manifest (platform-tools, platforms, build-tools, emulator...).
pub fn repository_url() -> String {
    format!("{}repository2-3.xml", repository_base())
}

/// The list of system-image manifests, one per tag family.
pub fn sites_url() -> String {
    format!("{}addons_list-5.xml", repository_base())
}

/// The system-image manifest that carries `tag`. `default` lives under `sys-img/android/`, 16 KB
/// page-size variants (`google_apis_ps16k`, `android-automotive-ps16k`) share their base tag's manifest, and every Android XR
/// image (`google-xr`, `android-xr-*`, `ai-glasses`, or the `android-xr` tag they carry) is
/// under `sys-img/google_xr/`.
pub fn sys_img_url(tag: &str) -> String {
    let dir = match tag {
        "default" => "android",
        t if sim_core::form_factor::is_xr_tag(t) => "google_xr",
        t => t.strip_suffix("_ps16k").or_else(|| t.strip_suffix("-ps16k")).unwrap_or(t),
    };
    format!("{}sys-img/{dir}/sys-img2-3.xml", repository_base())
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("bad manifest: {0}")]
    Manifest(String),
    /// A caller's argument that no manifest could satisfy (an unknown channel name).
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("no package '{0}' in {1}")]
    UnknownPackage(String, String),
    #[error("no stable archive of '{0}' for {1}")]
    NoArchive(String, String),
    #[error("{0}")]
    Command(String),
    #[error("{path}: {what} mismatch (expected {expected}, got {got})")]
    Verify { path: PathBuf, what: &'static str, expected: String, got: String },
    #[error("{0}: expected exactly one top-level directory in the archive, found {1} entries")]
    Layout(PathBuf, usize),
    #[error("package license '{0}' not accepted")]
    License(String),
    #[error(
        "downloading SDK packages needs your acceptance of the {terms}\n\
         next: accept it with {how} (or set {env}=1), or run in a terminal and answer the prompt",
        env = license::ENV
    )]
    LicenseRequired { terms: String, how: String },
    #[error("the license was not accepted: {0}\nnothing was downloaded")]
    LicenseDeclined(String),
    #[error("{0}: no emulator/lib64/{1} in the archive")]
    NoRenderer(PathBuf, &'static str),
    #[error("no rollback copy of '{0}' (one is kept for {days} days after an apply replaces it)", days = stage::RETENTION_DAYS)]
    NoPrevious(String),
    #[error("'{0}' is not a package name (expected segments of letters, digits, '.', '_' and '-' joined by ';')")]
    BadPackage(String),
    #[error("{0} is not staged (its directory is gone): stage it again")]
    NotStaged(PathBuf),
    #[error("canceled")]
    Canceled,
}

pub type Result<T> = std::result::Result<T, Error>;

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |e| Error::Io(path.to_path_buf(), e)
}

/// Lowercase hex sha1 of `data`.
pub fn sha1_hex(data: &[u8]) -> String {
    hex(&sha1::Sha1::digest(data))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase hex sha1 of a file, streamed.
pub fn sha1_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = sha1::Sha1::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(&h.finalize()));
        }
        h.update(&buf[..n]);
    }
}

/// Human-readable byte count (`16.6 MB`, `1.74 GB`).
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1e6;
    let b = bytes as f64;
    if b >= 1e9 { format!("{:.2} GB", b / 1e9) } else { format!("{:.1} MB", b / MB) }
}

/// Moves the unpacked directory `src` to `dest`, replacing whatever is there. The old directory
/// is set aside first and put back if the move fails, so `dest` is never left half-replaced.
fn replace_dir(src: &Path, dest: &Path, aside_dir: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(io(parent))?;
    }
    if dest.symlink_metadata().is_err() {
        return std::fs::rename(src, dest).map_err(io(dest));
    }
    // Under the downloads directory, not beside `dest`: a leftover must not look like a package.
    std::fs::create_dir_all(aside_dir).map_err(io(aside_dir))?;
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    let aside = aside_dir.join(format!("{name}.old-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::rename(dest, &aside).map_err(io(dest))?;
    if let Err(e) = std::fs::rename(src, dest) {
        let _ = std::fs::rename(&aside, dest);
        return Err(io(dest)(e));
    }
    if let Err(e) = std::fs::remove_dir_all(&aside) {
        sim_core::serve_log::warn(
            "emu_sdk",
            &format!("warning: could not remove the replaced {} ({e}); delete it by hand", aside.display()),
        );
    }
    Ok(())
}

/// Whether an archive member name is absolute or climbs out with `..`.
fn unsafe_member(name: &str) -> bool {
    let b = name.as_bytes();
    name.starts_with(['/', '\\']) || (b.len() >= 2 && b[1] == b':') || name.split(['/', '\\']).any(|c| c == "..")
}

/// Links the directory `target` (relative to `link`'s parent, or absolute) at `link`. On Windows
/// that is a directory symlink, which needs Developer Mode or an elevated process.
fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_dir(target, link);
}

/// A directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    /// Keeps the directory: it is no longer removed on drop.
    fn keep(self) -> PathBuf {
        let mut me = std::mem::ManuallyDrop::new(self);
        std::mem::take(&mut me.0)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A system tool: macOS's own copy in `/usr/bin` and Windows' in `%SystemRoot%\System32` (never a
/// `PATH` lookup there), else `name` as found on the `PATH`.
fn host_tool(name: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        Path::new("/usr/bin").join(name)
    } else if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        root.join("System32").join(format!("{name}.exe"))
    } else {
        PathBuf::from(name)
    }
}

/// What a caller that watches a long operation hands the [`Sdk`]: whether it gave up, polled while
/// a download or an unpack runs (the tool is killed and the call returns [`Error::Canceled`]; a
/// partial download stays to resume), and where each step's message goes, quiet or not.
#[derive(Clone, Default)]
pub struct Hooks {
    pub canceled: Option<CancelHook>,
    pub progress: Option<ProgressHook>,
}

/// Says whether the caller gave up.
pub type CancelHook = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;
/// Takes each step's message.
pub type ProgressHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks").field("canceled", &self.canceled.is_some()).field("progress", &self.progress.is_some()).finish()
    }
}

/// An SDK root being provisioned.
#[derive(Clone, Debug)]
pub struct Sdk {
    root: PathBuf,
    /// Cached manifests older than this are fetched again.
    pub manifest_max_age: Duration,
    /// Silence curl's progress meter and our own progress lines.
    pub quiet: bool,
    pub curl: PathBuf,
    /// Where applies and rollbacks are recorded, one JSON object per line
    /// ([`stage::HistoryEntry`]). `<sdk>/simee/tooling/history.jsonl` unless the caller (the API,
    /// with its own state directory) points it elsewhere.
    pub history: PathBuf,
    /// Never run curl: read manifests from the cache whatever their age, and fail for one that
    /// isn't cached.
    pub offline: bool,
    /// Fetch every manifest again, ignoring the cache's age (a failed fetch still falls back to it).
    pub refresh: bool,
    /// Cancellation and progress for the caller of a long operation ([`Sdk::stage`], [`Sdk::install`]).
    pub hooks: Hooks,
    /// A shared download cache ([`cache`]): archives keyed by sha1, looked at before a download
    /// and written after one. `SIMEE_SDK_CACHE` unless the caller points it elsewhere.
    pub cache: Option<PathBuf>,
}

impl Sdk {
    /// Opens (creating if needed) the SDK at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Result<Sdk> {
        let sdk = Sdk::at(root);
        std::fs::create_dir_all(&sdk.root).map_err(io(&sdk.root))?;
        Ok(sdk)
    }

    /// An SDK at `root` without creating the directory: for a caller that may only look (a dry
    /// run) and creates it when it first writes.
    pub fn at(root: impl Into<PathBuf>) -> Sdk {
        let root = root.into();
        let history = root.join("simee/tooling/history.jsonl");
        Sdk {
            root,
            manifest_max_age: Duration::from_secs(24 * 3600),
            quiet: false,
            curl: host_tool("curl"),
            history,
            offline: false,
            refresh: false,
            hooks: Hooks::default(),
            cache: cache::from_env(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Download cache: manifests and in-flight archives (`<file>.part`).
    pub fn downloads(&self) -> PathBuf {
        self.root.join(".downloads")
    }

    fn say(&self, msg: &str) {
        if let Some(progress) = &self.hooks.progress {
            progress(msg);
        }
        if !self.quiet {
            sim_core::serve_log::info("emu_sdk", msg);
        }
    }

    /// [`Error::Canceled`] once the caller's hook says so.
    pub(crate) fn check_canceled(&self) -> Result<()> {
        match &self.hooks.canceled {
            Some(canceled) if canceled() => Err(Error::Canceled),
            _ => Ok(()),
        }
    }

    /// Whether a package is installed at `dir` (relative to the SDK root), as the SDK tools see it.
    pub fn is_installed(&self, dir: &Path) -> bool {
        let d = self.root.join(dir);
        d.join("source.properties").is_file() || d.join("package.xml").is_file()
    }

    fn run(&self, cmd: &mut Command) -> Result<std::process::ExitStatus> {
        Ok(self.run_capture(cmd, Stderr::Inherit)?.0)
    }

    /// [`Sdk::run`] that can also return the last non-empty line of the child's stderr: a server's
    /// stderr goes nowhere, so the error carries it.
    fn run_capture(&self, cmd: &mut Command, stderr: Stderr) -> Result<(std::process::ExitStatus, String)> {
        let program = PathBuf::from(cmd.get_program());
        if self.hooks.canceled.is_none() && stderr == Stderr::Inherit {
            return cmd.status().map(|s| (s, String::new())).map_err(|e| self.tool_error(&program, e));
        }
        // A watched call polls the child so a cancel stops it.
        self.check_canceled()?;
        if stderr != Stderr::Inherit {
            cmd.stderr(std::process::Stdio::piped());
        }
        let mut child = cmd.spawn().map_err(|e| self.tool_error(&program, e))?;
        let reader = child.stderr.take().map(|err| {
            std::thread::spawn(move || match stderr {
                Stderr::Keep => tee_progress(err, &mut std::io::sink()),
                Stderr::Inherit | Stderr::Tee => tee_progress(err, &mut std::io::stderr()),
            })
        });
        let last = |reader: Option<std::thread::JoinHandle<String>>| reader.and_then(|r| r.join().ok()).unwrap_or_default();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok((status, last(reader))),
                Ok(None) if self.check_canceled().is_err() => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Canceled);
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Err(self.tool_error(&program, e)),
            }
        }
    }

    /// Why a host tool couldn't run; a missing one says what to install.
    fn tool_error(&self, program: &Path, e: std::io::Error) -> Error {
        if e.kind() == std::io::ErrorKind::NotFound {
            let name = program.file_name().unwrap_or(program.as_os_str()).to_string_lossy();
            Error::Command(format!("`{}` not found: install {name} (e.g. `apt install {name}`)", program.display()))
        } else {
            Error::Command(format!("{}: {e}", program.display()))
        }
    }

    /// Fetches (or reads from the daily cache) and parses a manifest.
    pub fn manifest(&self, url: &str) -> Result<Manifest> {
        let base = &url[..url.rfind('/').map_or(0, |i| i + 1)];
        Manifest::parse(&self.fetch_cached(url)?, base)
    }

    /// A manifest's text, refreshed when the cached copy is older than `manifest_max_age`. A
    /// failed refresh falls back to a stale cached copy.
    fn fetch_cached(&self, url: &str) -> Result<String> {
        self.fetch_cached_as(url, Stderr::Tee)
    }

    /// [`Sdk::fetch_cached`] for a URL that may well not exist: what curl says about it is only in the error.
    fn probe_cached(&self, url: &str) -> Result<String> {
        self.fetch_cached_as(url, Stderr::Keep)
    }

    /// Where the manifest at `url` is cached.
    pub fn cache_path(&self, url: &str) -> PathBuf {
        let name: String = url.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
        self.downloads().join(name)
    }

    /// How old the cached copy of the manifest at `url` is; `None` when there is none.
    pub fn cache_age(&self, url: &str) -> Option<Duration> {
        let modified = std::fs::metadata(self.cache_path(url)).and_then(|m| m.modified()).ok()?;
        Some(SystemTime::now().duration_since(modified).unwrap_or_default())
    }

    fn fetch_cached_as(&self, url: &str, stderr: Stderr) -> Result<String> {
        let dl = self.downloads();
        let cache = self.cache_path(url);
        if self.offline {
            return std::fs::read_to_string(&cache)
                .map_err(|_| Error::Command(format!("{url} isn't cached, and this is an offline check")));
        }
        // A copy that doesn't read is none: a curl that called a cut-short body a success left such files here (#5645).
        let cached = std::fs::read_to_string(&cache).ok().filter(|text| manifest::whole(text).is_ok());
        let fresh = !self.refresh && self.cache_age(url).is_some_and(|a| a <= self.manifest_max_age);
        if fresh && let Some(text) = cached {
            return Ok(text);
        }
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let part = cache.with_extension("part");
        let why = match self.fetch_whole(url, &part, stderr) {
            Ok(text) => {
                std::fs::rename(&part, &cache).map_err(io(&cache))?;
                return Ok(text);
            }
            Err(Error::Command(why)) => why,
            Err(e) => return Err(e),
        };
        let _ = std::fs::remove_file(&part);
        let Some(text) = cached else { return Err(Error::Command(why)) };
        self.say(&format!("warning: could not refresh {url} ({why}); using the cached copy"));
        Ok(text)
    }

    /// Downloads the manifest at `url` into `part` and returns its text once it is known to be all
    /// there: a manifest comes with no checksum, but one that was cut short doesn't parse.
    fn fetch_whole(&self, url: &str, part: &Path, stderr: Stderr) -> Result<String> {
        let (mut retried, mut http1) = (0, false);
        loop {
            // What an earlier run left is not this one's.
            let _ = std::fs::remove_file(part);
            let mut cmd = Command::new(&self.curl);
            cmd.arg("-sSfL");
            if http1 {
                cmd.arg("--http1.1");
            }
            let (status, said) = self.run_capture(cmd.arg("-o").arg(part).arg(url), stderr)?;
            if status.success() {
                let bad = |why: String| Error::Command(format!("fetching {url} failed: curl reported success, but {why}"));
                let text = std::fs::read_to_string(part).map_err(|e| bad(format!("what it saved can't be read ({e})")))?;
                manifest::whole(&text).map_err(|e| bad(format!("what it saved isn't a whole manifest ({e})")))?;
                return Ok(text);
            }
            let Some(again) = curl_retry::retry(status.code(), curl_retry::http_status(&said), retried) else {
                return Err(Error::Command(curl_failure("fetching", url, status.code(), &said, self.root(), None)));
            };
            retried += 1;
            http1 |= again.http1;
            self.pause(again.delay)?;
        }
    }

    /// Waits for `delay`, or until the caller cancels.
    fn pause(&self, delay: Duration) -> Result<()> {
        let end = std::time::Instant::now() + delay;
        loop {
            self.check_canceled()?;
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    /// A manifest at a URL that may not exist (a tag's guessed site).
    fn probe_manifest(&self, url: &str) -> Result<Manifest> {
        let base = &url[..url.rfind('/').map_or(0, |i| i + 1)];
        Manifest::parse(&self.probe_cached(url)?, base)
    }

    /// Every system-image manifest for `tag`, or for all tags (from `addons_list-5.xml`).
    pub fn system_image_manifests(&self, tag: Option<&str>) -> Result<Vec<Manifest>> {
        // A tag's own site when it has one; variants live on another tag's site
        // (`android-wear-signed` on `android-wear`'s), so then every site.
        if let Some(t) = tag
            && let Ok(m) = self.probe_manifest(&sys_img_url(t))
        {
            return Ok(vec![m]);
        }
        self.all_system_image_manifests()
    }

    /// Every system image site the repository's site list names.
    fn all_system_image_manifests(&self) -> Result<Vec<Manifest>> {
        let urls = parse_site_list(&self.fetch_cached(&sites_url())?, &repository_base())?;
        // A listed site that fails to load is skipped, not fatal: the others may have the image.
        Ok(urls.iter().filter_map(|u| self.manifest(u).ok()).collect())
    }

    /// The download for system image `api`/`tag`/`abi` (see
    /// [`Manifest::resolve_system_image`]), from the tag's own site, else from whichever site
    /// lists it.
    pub fn find_system_image(&self, api: &str, tag: &str, abi: &str, host: Host) -> Result<Download> {
        self.find_system_image_in(api, tag, abi, host, &["stable"])
    }

    /// [`Sdk::find_system_image`] over the channels in `channels`.
    pub fn find_system_image_in(&self, api: &str, tag: &str, abi: &str, host: Host, channels: &[&str]) -> Result<Download> {
        let first = match self.probe_manifest(&sys_img_url(tag)) {
            Ok(m) => match m.resolve_system_image_in(api, tag, abi, host, channels) {
                // A tag with images on its own site has none on another: what isn't there doesn't
                // exist, and reading every other site to say so takes seconds (#4335).
                Err(e) if !m.lists_tag(tag) => e,
                answer => return answer,
            },
            Err(e) => e,
        };
        let mut why = first;
        for m in self.all_system_image_manifests()? {
            match m.resolve_system_image_in(api, tag, abi, host, channels) {
                Err(Error::UnknownPackage(..)) => {}
                // The site that lists the image says why it can't be had, such as its channel; the guessed one was only a 404.
                Err(e) => why = e,
                found => return found,
            }
        }
        Err(why)
    }

    /// Downloads `d` (resuming a partial download), verifies its size and sha1, and unpacks it
    /// into `d.install_dir()`. Returns the installed directory. It is [`Sdk::stage`] then
    /// [`Sdk::apply`]: a complete install it replaces is kept as the package's rollback copy, an
    /// incomplete one is discarded. Callers skip installed packages with [`Sdk::is_installed`].
    pub fn install(&self, d: &Download) -> Result<PathBuf> {
        self.install_with(d, false, |_| Ok(()))
    }

    /// [`Sdk::install`] for a first install: with the package's lock held and the archive
    /// unpacked, it checks once more that the package is still absent and returns `None`, replacing
    /// nothing, when another run (or a download that took minutes) got there first.
    pub fn install_new(&self, d: &Download) -> Result<Option<PathBuf>> {
        let _lock = self.lock_package(&d.path)?;
        // Right after the lock: a run that waited for it must not download what the holder installed.
        if self.is_installed(&install_dir(&d.path)) {
            return Ok(None);
        }
        let staged = self.stage_locked(d, false, |_| Ok(()))?;
        if self.is_installed(&install_dir(&d.path)) {
            return Ok(None);
        }
        Ok(Some(self.apply_locked(&staged, "install")?.dest))
    }

    /// [`Sdk::install`], calling `prepare` on the unpacked package before it is staged (a failure
    /// there leaves the existing install alone). With `allow_flat`, an archive whose files sit at
    /// the top, not under one directory, is the package itself.
    pub(crate) fn install_with(&self, d: &Download, allow_flat: bool, prepare: impl FnOnce(&Path) -> Result<()>) -> Result<PathBuf> {
        // One lock across both steps: another install of the package can't remove or replace the
        // stage between them.
        let _lock = self.lock_package(&d.path)?;
        let staged = self.stage_locked(d, allow_flat, prepare)?;
        Ok(self.apply_locked(&staged, "install")?.dest)
    }

    /// Downloads and verifies `d`, then unpacks it into a temporary directory under the download
    /// cache and runs `prepare` on the package directory. Returns the temporary directory (removed
    /// on drop), the package directory inside it and the verified archive.
    fn unpack_package(
        &self,
        d: &Download,
        allow_flat: bool,
        prepare: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(TempDir, PathBuf, PathBuf)> {
        let part = self.fetch_verified(d)?;
        self.check_canceled()?;
        // Disk images stream out of the archive into sparse files: most of a system image is
        // zeros (8.1 of TV 34's 8.6 GB), which a plain unpack would write out in full. Everything
        // else unpacks as usual.
        let mut zip = archive::Archive::open(&part)?;
        let images: Vec<String> = zip.members()?.into_iter().filter(|m| m.ends_with(".img")).collect();
        let tmp = self.unpack(d, &mut zip, &|m| !images.iter().any(|i| i == m))?;
        for member in &images {
            self.check_canceled()?;
            let (len, data) = zip.extract_sparse(member, &tmp.0, &|| self.check_canceled())?;
            if len > data {
                self.say(&format!("{member}: {} written, {} of zeros left as holes", format_size(data), format_size(len - data)));
            }
        }
        let entries: Vec<PathBuf> = std::fs::read_dir(&tmp.0)
            .map_err(io(&tmp.0))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.file_name().is_some_and(|n| n != "__MACOSX"))
            .collect();
        let top = match entries.as_slice() {
            [one] if one.is_dir() => one.clone(),
            [_, ..] if allow_flat => tmp.0.clone(),
            _ => return Err(Error::Layout(part, entries.len())),
        };
        prepare(&top)?;
        if !top.join("source.properties").is_file() {
            self.say(&format!("warning: {} has no source.properties", d.file_name()));
        }
        Ok((tmp, top, part))
    }

    /// Downloads the `emulator` package `d` and unpacks only the renderer
    /// ([`renderer::INCLUDE`] minus [`renderer::EXCLUDE`]) into
    /// `<sdk>/simee/renderer/<revision>` with a [`renderer::MARKER`] and points
    /// [`renderer::CURRENT`] at it. The archive is deleted. Older revisions are kept: a running
    /// emu may still load libraries from the one it started with (an ICD, a `gles_*` backend),
    /// and the revision `current` named before is recorded as the rollback copy
    /// ([`renderer::PREVIOUS`]). [`Sdk::prune`] removes the rest once they are past retention.
    pub fn install_renderer(&self, d: &Download) -> Result<renderer::Installed> {
        let _lock = self.lock_package(renderer::HISTORY_PACKAGE)?;
        self.install_renderer_locked(d)
    }

    /// [`Sdk::install_renderer`] for a first install: with the renderer's lock held, `present`
    /// is asked once more before anything is downloaded, and `None` means another run installed it.
    pub fn install_renderer_new(&self, d: &Download, present: impl FnOnce() -> bool) -> Result<Option<renderer::Installed>> {
        let _lock = self.lock_package(renderer::HISTORY_PACKAGE)?;
        if present() {
            return Ok(None);
        }
        self.install_renderer_locked(d).map(Some)
    }

    fn install_renderer_locked(&self, d: &Download) -> Result<renderer::Installed> {
        let part = self.fetch_verified(d)?;
        // LICENSE or NOTICE.txt may be missing from some revision; the backend may not.
        let tmp = self.unpack(d, &mut archive::Archive::open(&part)?, &renderer::wanted)?;
        let top = tmp.0.join("emulator");
        if !top.join("lib64").join(renderer::BACKEND).is_file() {
            let _ = std::fs::remove_file(&part);
            return Err(Error::NoRenderer(part, renderer::BACKEND));
        }
        let marker = renderer::Marker { revision: d.revision, sha1: d.sha1.clone(), url: d.url.clone() };
        let m = top.join(renderer::MARKER);
        std::fs::write(&m, marker.to_string()).map_err(io(&m))?;

        let dest = renderer::dir(&self.root, d.revision);
        replace_dir(&top, &dest, &self.downloads())?;
        let _ = std::fs::remove_file(&part);

        // Repoint `current` atomically. Superseded revisions stay: a running emu may not have
        // opened every library it will load yet.
        let replaced = renderer::current_revision(&self.root).filter(|r| *r != d.revision);
        self.point_current(d.revision)?;
        let now = SystemTime::now();
        if let Some(old) = replaced {
            // The switch has happened: a missing record costs the rollback copy its retention
            // window (prune may take it early), not the install.
            let meta = renderer::PreviousMeta { revision: old.to_string(), replaced_at: stage::unix_secs(now) };
            if let Err(e) = renderer::write_previous(&self.root, &meta) {
                sim_core::serve_log::warn(
                    "emu_sdk",
                    &format!("warning: renderer r{} is installed, but r{old} was not recorded as its rollback copy ({e})", d.revision),
                );
            }
        }
        self.record(&stage::HistoryEntry {
            action: stage::Action::Apply,
            package: renderer::HISTORY_PACKAGE.to_owned(),
            from: replaced.map(|r| r.to_string()),
            to: Some(d.revision.to_string()),
            at: stage::unix_secs(now),
            who: "install".to_owned(),
        });
        Ok(renderer::Installed { dir: dest, marker })
    }

    /// Points the renderer's `current` link at `revision`, atomically.
    fn point_current(&self, revision: Revision) -> Result<()> {
        let root = renderer::root(&self.root);
        let current = root.join(renderer::CURRENT);
        let link = root.join(format!(".{}.tmp", renderer::CURRENT));
        let _ = std::fs::remove_file(&link);
        symlink_dir(Path::new(&revision.to_string()), &link).map_err(io(&link))?;
        // Windows won't rename a link over another, so there `current` is briefly absent.
        #[cfg(windows)]
        let _ = std::fs::remove_dir(&current);
        std::fs::rename(&link, &current).map_err(io(&current))
    }

    /// Points the renderer's `current` back at its rollback copy ([`renderer::PREVIOUS`]), which
    /// must still be installed; the revision it replaces becomes the rollback copy in turn, so a
    /// rollback can be undone. Recorded in [`Sdk::history`] with `who`. It doesn't check for
    /// running devices: callers decide when it is safe. Returns `(from, to)`.
    pub fn rollback_renderer(&self, who: &str) -> Result<(Option<Revision>, Revision)> {
        // The renderer's lock, so a rollback can't interleave with an install.
        let _lock = self.lock_package(renderer::HISTORY_PACKAGE)?;
        let none = || Error::NoPrevious(renderer::HISTORY_PACKAGE.to_owned());
        let prev = renderer::previous(&self.root).ok_or_else(none)?;
        let to: Revision = prev.revision.parse().map_err(|_| none())?;
        if !renderer::installed(&self.root).iter().any(|i| i.marker.revision == to) {
            return Err(none());
        }
        let from = renderer::current_revision(&self.root).filter(|r| *r != to);
        self.point_current(to)?;
        let now = SystemTime::now();
        if let Some(old) = from {
            let meta = renderer::PreviousMeta { revision: old.to_string(), replaced_at: stage::unix_secs(now) };
            if let Err(e) = renderer::write_previous(&self.root, &meta) {
                sim_core::serve_log::warn(
                    "emu_sdk",
                    &format!("warning: renderer r{to} is current, but r{old} was not recorded as its rollback copy ({e})"),
                );
            }
        }
        self.record(&stage::HistoryEntry {
            action: stage::Action::Rollback,
            package: renderer::HISTORY_PACKAGE.to_owned(),
            from: from.map(|r| r.to_string()),
            to: Some(to.to_string()),
            at: stage::unix_secs(now),
            who: who.to_owned(),
        });
        Ok((from, to))
    }

    /// Downloads `d` into the download cache (resuming a partial download) and verifies its size
    /// and sha1. Returns the archive's path; a bad archive is deleted.
    fn fetch_verified(&self, d: &Download) -> Result<PathBuf> {
        let dl = self.downloads();
        std::fs::create_dir_all(&dl).map_err(io(&dl))?;
        let part = dl.join(format!("{}.part", d.file_name()));
        if let Some(path) = self.cache_hit(d) {
            std::fs::copy(&path, &part).map_err(io(&part))?;
            return Ok(part);
        }
        let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0).min(d.size);
        check_free_space(free_bytes(&dl), d, have, self.root())?;
        self.fetch_archive(d, &part)?;

        let got = std::fs::metadata(&part).map_err(io(&part))?.len();
        if got != d.size {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Verify { path: part, what: "size", expected: d.size.to_string(), got: got.to_string() });
        }
        self.say(&format!("verifying {}", d.file_name()));
        let sha = sha1_file(&part).map_err(io(&part))?;
        if sha != d.sha1 {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Verify { path: part, what: "sha1", expected: d.sha1.clone(), got: sha });
        }
        if let Some(cache) = &self.cache {
            // A cache nobody can write (a read-only share) costs the next host a download, not this install.
            match cache::store(cache, &d.sha1, &part) {
                Ok(()) => self.say(&format!("cached {} in {}", d.file_name(), cache.display())),
                Err(e) => self.say(&format!("not cached: {e}")),
            }
        }
        Ok(part)
    }

    /// The verified archive for `d` in the shared cache, if there is one. A bad entry is evicted
    /// and reads as a miss; an unreadable cache is a miss too.
    fn cache_hit(&self, d: &Download) -> Option<PathBuf> {
        let cache = self.cache.as_deref()?;
        match cache::lookup(cache, &d.sha1, d.size) {
            Ok(cache::Lookup::Hit(path)) => {
                self.say(&format!("{} found in the cache; nothing to download", d.file_name()));
                Some(path)
            }
            Ok(cache::Lookup::Evicted) => {
                self.say(&format!("the cached {} failed its sha1 check and was removed", d.file_name()));
                None
            }
            Ok(cache::Lookup::Miss) => None,
            Err(e) => {
                self.say(&format!("the cache can't be read: {e}"));
                None
            }
        }
    }

    /// Unpacks the members of `zip` that `keep` accepts into a fresh temporary directory under the
    /// download cache, and returns that directory.
    fn unpack(&self, d: &Download, zip: &mut archive::Archive, keep: &dyn Fn(&str) -> bool) -> Result<TempDir> {
        self.say(&format!("unpacking {}", d.file_name()));
        let tmp = TempDir(self.downloads().join(format!("unpack-{}", stage::unique())));
        std::fs::create_dir_all(&tmp.0).map_err(io(&tmp.0))?;
        zip.extract(&tmp.0, keep, &|| self.check_canceled())?;
        Ok(tmp)
    }

    /// Downloads `d` into `part`, resuming what is there. The caller checks its size and digest:
    /// curl's word that it is done is no proof (#5645).
    fn fetch_archive(&self, d: &Download, part: &Path) -> Result<()> {
        let have = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        if have > d.size {
            std::fs::remove_file(part).map_err(io(part))?;
        } else if have == d.size {
            return Ok(()); // complete; verified by the caller
        }
        self.say(&format!("downloading {} ({})", d.url, format_size(d.size)));
        let mut restarted = false;
        let mut transient = 0;
        let mut http1 = false;
        loop {
            let mut cmd = Command::new(&self.curl);
            cmd.args(["-fL", "-C", "-", "-o"]).arg(part).arg(&d.url);
            if http1 {
                cmd.arg("--http1.1");
            }
            if self.quiet {
                cmd.arg("-sS");
            }
            let (status, stderr) = self.run_capture(&mut cmd, Stderr::Tee)?;
            if status.success() {
                return Ok(());
            }
            // 33: the server can't resume (no byte ranges); start over once.
            if !restarted && status.code() == Some(33) {
                restarted = true;
                let _ = std::fs::remove_file(part);
                continue;
            }
            if let Some(retry) = curl_retry::retry(status.code(), curl_retry::http_status(&stderr), transient) {
                transient += 1;
                http1 |= retry.http1;
                self.say(&format!(
                    "download interrupted ({}); retrying {transient}/{} in {}s, resuming the partial file",
                    status.code().map_or("signal".to_owned(), |c| format!("curl exit {c}")),
                    curl_retry::MAX_RETRIES,
                    retry.delay.as_secs()
                ));
                self.pause(retry.delay)?;
                continue;
            }
            return Err(Error::Command(curl_failure("downloading", &d.url, status.code(), &stderr, self.root(), Some(d.size))));
        }
    }
}

/// Where a child's stderr goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stderr {
    /// Ours.
    Inherit,
    /// Ours, line by line, and its last line to the caller.
    Tee,
    /// Its last line to the caller only.
    Keep,
}

/// Bytes available to a user on the volume holding `path`; `None` where that isn't known
/// (Windows, or a path with no existing ancestor).
fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        path.ancestors().find_map(|p| rustix::fs::statvfs(p).ok()).map(|s| s.f_bavail.saturating_mul(s.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Refuses an install before any download when `free` can't take the rest of the archive
/// (`d.size` less the `have` bytes already downloaded) and its unpacked copy. An unknown `free`
/// passes: the download fails by itself if the disk fills.
fn check_free_space(free: Option<u64>, d: &Download, have: u64, sdk: &Path) -> Result<()> {
    let need = sim_apple_tooling::tooling_apply::space_needed(d.size).saturating_sub(have);
    match free {
        Some(free) if free < need => Err(Error::Command(format!(
            "not enough disk space to install {}: it needs about {} free (the archive, the unpacked package and a margin) and {} is free, {} short; free that on the volume holding the SDK ({}) and rerun",
            d.path,
            format_size(need),
            format_size(free),
            format_size(need - free),
            sdk.display()
        ))),
        _ => Ok(()),
    }
}

/// What to try for a curl exit code, `None` for one with no better advice than the message.
pub fn curl_hint(code: i32) -> Option<&'static str> {
    Some(match code {
        5..=7 => "the host couldn't be resolved or reached: check the network, and set HTTPS_PROXY if this network needs a proxy",
        22 => {
            "the server answered with an HTTP error, such as a 404 from a manifest cached for 24 hours: rerun with `emu -provision … -refresh`, or check the SDK_TEST_BASE_URL mirror"
        }
        23 => "curl couldn't write the file: the disk is full, free space on the volume holding the SDK",
        28 => "the connection timed out: check the network, and set HTTPS_PROXY if this network needs a proxy; rerun to resume",
        33 => "the server can't resume the download: rerun to start it over",
        35 | 51 | 58 | 59 | 60 | 77 | 83 | 90 | 91 => {
            "TLS or certificate failure, often a network that intercepts TLS: set CURL_CA_BUNDLE to the CA bundle it signs with"
        }
        56 | 52 | 18 => "the connection dropped mid-transfer: rerun to resume",
        _ => return None,
    })
}

/// A failed curl as an error message: the verb, the URL, the exit status, curl's last stderr
/// line and the hint for the exit code. `archive` is the size of a resumable download.
fn curl_failure(verb: &str, url: &str, code: Option<i32>, stderr: &str, sdk: &Path, archive: Option<u64>) -> String {
    let mut msg = format!("{verb} {url} failed (curl exit {})", code.map_or("signal".to_owned(), |c| c.to_string()));
    if !stderr.is_empty() {
        msg.push_str(&format!(": {stderr}"));
    }
    match code.and_then(curl_hint) {
        Some(hint) => msg.push_str(&format!("; {hint}")),
        None if archive.is_some() => msg.push_str("; rerun to resume"),
        None => {}
    }
    if code == Some(23)
        && let Some(free) = free_bytes(sdk)
    {
        msg.push_str(&format!(" ({} free on {})", format_size(free), sdk.display()));
    }
    msg
}

#[cfg(any(test, feature = "testing"))]
pub mod testing;
#[cfg(test)]
mod tests;

/// Copies `input` to `out` as it arrives, each fragment with the separator it came with (curl's
/// progress meter redraws in place with `\r`; a `\n` would scroll it), flushing at each one, and
/// returns the last non-empty fragment, trimmed.
fn tee_progress(input: impl std::io::Read, out: &mut impl std::io::Write) -> String {
    use std::io::BufRead;
    let mut last = String::new();
    let mut input = std::io::BufReader::new(input);
    let mut frag = Vec::new();
    loop {
        let buf = match input.fill_buf() {
            Ok([]) | Err(_) => break,
            Ok(buf) => buf,
        };
        let (take, end) = match buf.iter().position(|&b| b == b'\r' || b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        frag.extend_from_slice(&buf[..take]);
        input.consume(take);
        if end {
            flush_fragment(&mut frag, out, &mut last);
        }
    }
    flush_fragment(&mut frag, out, &mut last);
    last
}

fn flush_fragment(frag: &mut Vec<u8>, out: &mut impl std::io::Write, last: &mut String) {
    if frag.is_empty() {
        return;
    }
    let _ = out.write_all(frag).and_then(|()| out.flush());
    let text = String::from_utf8_lossy(frag);
    if !text.trim().is_empty() {
        *last = text.trim().to_owned();
    }
    frag.clear();
}

/// The block [`write_sparse`] finds zeros in: APFS's and ext4's.
const BLOCK: usize = 4096;
/// The buffer [`write_sparse`] hands over at a time.
const CHUNK: usize = 1 << 20;
/// Buffers [`write_sparse`] reads ahead of the disk with: 4 MiB of memory in all.
const CHUNKS: usize = 4;

/// Copies `src` into the empty file `dst`, writing only blocks that aren't all zeros (4 KiB, the
/// APFS and ext4 block size), and deallocates the zero runs: they read back as zeros without
/// taking space. Returns the length and how many bytes were written.
///
/// `src` is read here and `dst` written on a second thread, so inflating a disk image and writing
/// it overlap. An error on either side ends both, and the one on `dst` is the one returned.
///
/// ext4 leaves skipped ranges as holes by itself; APFS allocates them (zero-filled) whether the
/// file grows by a write past its end or by truncating, so on macOS each zero run is punched out
/// explicitly, and NTFS keeps a file dense until it is marked sparse, which a punch does on
/// Windows. A filesystem without holes keeps the file dense.
pub fn write_sparse(mut src: impl std::io::Read, dst: &std::fs::File) -> std::io::Result<(u64, u64)> {
    use std::sync::mpsc::channel;
    std::thread::scope(|s| {
        let (full, filled) = channel::<(Vec<u8>, usize)>();
        let (empty, spare) = channel::<Vec<u8>>();
        for _ in 0..CHUNKS {
            let _ = empty.send(vec![0u8; CHUNK]);
        }
        let writer = s.spawn(move || {
            let mut out = SparseWriter { dst, offset: 0, written: 0, zeros: None };
            for (buf, n) in filled {
                out.write(&buf[..n])?;
                let _ = empty.send(buf);
            }
            out.finish()
        });
        let mut read = Ok(());
        // No spare buffer comes once the writer has failed.
        while let Ok(mut buf) = spare.recv() {
            match read_full(&mut src, &mut buf) {
                Ok(n) => {
                    if full.send((buf, n)).is_err() || n < CHUNK {
                        break;
                    }
                }
                Err(e) => {
                    read = Err(e);
                    break;
                }
            }
        }
        drop(full);
        let wrote = writer.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        read.map(|()| wrote)
    })
}

/// Fills `buf` from `src`; less than all of it only at the end.
fn read_full(src: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match src.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// The file side of [`write_sparse`].
struct SparseWriter<'a> {
    dst: &'a std::fs::File,
    offset: u64,
    written: u64,
    /// Where the current zero run started (file offset), across chunks.
    zeros: Option<u64>,
}

impl SparseWriter<'_> {
    /// Best effort: the range already reads as zeros either way. Linux filesystems leave skipped
    /// ranges as holes by themselves, and each punch is a journal transaction there, so only APFS
    /// and NTFS.
    fn punch(&self, start: u64, end: u64) {
        if cfg!(any(target_os = "macos", windows)) {
            let _ = emu_sparse::punch_hole(self.dst, start, end - start);
        }
    }

    /// Appends `buf`, a whole number of blocks unless it is the last.
    fn write(&mut self, buf: &[u8]) -> std::io::Result<()> {
        use sim_core::hostfs::FileExt;
        let (dst, offset) = (self.dst, self.offset);
        dst.set_len(offset + buf.len() as u64)?;
        // Each run of non-zero blocks goes out in one write.
        let mut run: Option<usize> = None;
        for (i, block) in buf.chunks(BLOCK).enumerate() {
            let at = offset + (i * BLOCK) as u64;
            // A short final block is written: holes cover whole blocks.
            let zero = block.len() == BLOCK && emu_sparse::is_zero(block);
            match (zero, run) {
                (false, None) => {
                    run = Some(i * BLOCK);
                    if let Some(z) = self.zeros.take() {
                        self.punch(z, at);
                    }
                }
                (true, Some(start)) => {
                    dst.write_all_at(&buf[start..i * BLOCK], offset + start as u64)?;
                    self.written += (i * BLOCK - start) as u64;
                    run = None;
                    self.zeros = Some(at);
                }
                (true, None) => {
                    self.zeros.get_or_insert(at);
                }
                (false, Some(_)) => {}
            }
        }
        if let Some(start) = run {
            dst.write_all_at(&buf[start..], offset + start as u64)?;
            self.written += (buf.len() - start) as u64;
        }
        self.offset += buf.len() as u64;
        Ok(())
    }

    fn finish(mut self) -> std::io::Result<(u64, u64)> {
        if let Some(z) = self.zeros.take() {
            self.punch(z, self.offset);
        }
        Ok((self.offset, self.written))
    }
}
