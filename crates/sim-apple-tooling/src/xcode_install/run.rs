//! The install itself: staging, the checks in order, expanding and the one rename (#3662).
//!
//! Staging is `<destination>/.simee-xcode-install-<uid>`, 0700, so it is on the destination's volume and
//! the last step is a rename. It holds `lock`, held for the whole install, and `work`, which is all an install
//! ever writes or deletes. It goes when the install ends, however it ends; after a crash or a kill the next
//! install into the same folder removes `work` once it has the lock. A `work` that can't be removed is set
//! aside as `stuck-<n>`, named in the answer and tried again by each later install, so it blocks none. The
//! probe for installed Xcodes looks at `Xcode*.app` only, so nothing in staging is ever taken for one.

use std::cell::Cell;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sim_core::backend::{Path as Via, Requested};
use sim_core::hostfs::Unlocking;
use sim_core::support::{Version, xcode_app, xcode_version};

use super::{Done, Fail, Host, Outcome, Remote, Request, Source, app_name, pick, signature};
use crate::runtime_fetch::{MAX_IMAGE_BYTES, hash_file_watched};
use emu_sparse::compress;

use crate::xcode_download::{FILE_BYTES, app_bytes};
use crate::xcode_releases::Release;
use crate::xcode_remove::Installed;
use crate::xip::{self, ExpandOptions, Watch, XipError};

/// What is left free beside the expanded app: rounding to blocks, and room for the host to go on.
const MARGIN: u64 = 1 << 30;

/// What an app is taken to need, in sizes of its `.xip`, where its files get compressed: how much smaller that
/// makes them is known only afterwards. Those of Xcode 27.2 take 1.9 times its `.xip`.
const APP_FACTOR: u64 = 3;

/// The same where they don't: those of Xcode 27.2 take 4.8 times its `.xip`.
const FULL_APP_FACTOR: u64 = 5;

/// What the `.xip` for `to` and the app in it are taken to need there before the download, by the size a list gave.
fn download_need(to: &Path, size: Option<u64>) -> u64 {
    let factor = if compress::volume_has(to) { APP_FACTOR } else { FULL_APP_FACTOR };
    size.map_or(FILE_BYTES + app_bytes(to), |bytes| bytes.saturating_mul(1 + factor))
}

/// How often a download whose size isn't known says how far it is.
const TELL_BYTES: u64 = 100_000_000;

/// Installs what `req` asks for. `installed` are the Xcodes this host has; `releases`, the published ones
/// as far as they are known without asking, tell a beta by its build.
pub fn install(host: &dyn Host, req: &Request, installed: &[Installed], releases: &[Release]) -> Result<Outcome, Fail> {
    if let Some(app) = present(req, installed)? {
        return Ok(Outcome::Already { app });
    }
    let target = req.dir.join(app_name(req.version));
    let made = make_dir(&req.dir)?;
    let out = Staging::open(&req.dir).map_err(Fail::from).and_then(|staging| {
        let done = staged(host, req, releases, &staging, &target);
        let left = staging.close();
        match (done, left) {
            (Ok(d), leftover) => Ok(Outcome::Installed(Box::new(Done { leftover, ..d }))),
            (Err(e), Some(left)) => Err(Fail::Leftover(Box::new(e), left)),
            (Err(e), None) => Err(e),
        }
    });
    if made && out.is_err() {
        // Only when it is empty.
        let _ = fs::remove_dir(&req.dir);
    }
    out
}

/// The app when the release is installed already; refused when something else is in its place. A caller that has to
/// fetch the `.xip` first asks this, and [`writable`], before it does.
pub fn present(req: &Request, installed: &[Installed]) -> Result<Option<PathBuf>, Fail> {
    let target = req.dir.join(app_name(req.version));
    let have = installed.iter().filter(|i| i.version == Some(req.version)).filter_map(|i| xcode_app(&i.dir));
    if let Some(app) = have.into_iter().find(|app| !is_beta(Path::new(app))) {
        return Ok(Some(app.into()));
    }
    if fs::symlink_metadata(&target).is_err() {
        return Ok(None);
    }
    match release(&target) {
        Ok((v, _)) if v == req.version => Ok(Some(target)),
        _ => Err(format!(
            "{} is there and isn't Xcode {}: simee replaces nothing, so move it or name another `dir`",
            target.display(),
            req.version
        )
        .into()),
    }
}

/// Whether an app can be put in `dir`, or in the folder `dir` would be made in.
pub fn writable(dir: &Path) -> Result<(), String> {
    let at = if dir.is_dir() { dir } else { dir.parent().unwrap_or(dir) };
    if !at.is_dir() {
        return Err(format!("{} doesn't exist, nor does the folder it would be in", dir.display()));
    }
    rustix::fs::access(at, rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK).map_err(|e| no_write(dir, &e.into()))
}

fn staged(host: &dyn Host, req: &Request, releases: &[Release], staging: &Staging, target: &Path) -> Result<Done, Fail> {
    let copy = staging.work.join("Xcode.xip");
    let (from, bytes) = bring(host, &req.source, req.version, &copy)?;

    let meter = Meter::new(host, "hashing", bytes, "hashing the .xip");
    let hashed = hash_file_watched(&copy, &|| host.canceled(), &|n| meter.tell(n));
    go_on(host)?;
    let (_, sha256) = hashed?;
    if let Some(want) = req.sha256.as_ref().filter(|want| **want != sha256) {
        return Err(format!("{from} has the SHA-256 {sha256}, not the {want} asked for: nothing was expanded").into());
    }

    host.step("checking", 0, bytes, "checking Apple's signature");
    let signature = signature(&host.check_signature(&copy)?)?;
    go_on(host)?;

    let into = staging.work.join("expanded");
    let (backend, fallback) = expand(host, req.backend, &copy, &into, bytes)?;
    go_on(host)?;
    let app = expanded_app(&into)?;
    let (version, build) = release(&app)?;
    if version != req.version {
        return Err(format!("{from} holds Xcode {version} ({build}), not {}", req.version).into());
    }
    let known: Vec<&Release> = releases.iter().filter(|r| r.version == version && r.build == build).collect();
    if let Some(pre) = known.first().filter(|_| !known.iter().any(|r| r.channel.is_final())) {
        return Err(format!("{from} holds Xcode {} ({build}): simee installs final releases only", pre.name()).into());
    }

    let listed = !known.is_empty();

    host.step("verifying", 0, 1, "checking the app's code signature");
    host.verify_app(&app)?;
    host.flush(&app)?;
    // The last point a cancel counts: past the rename the Xcode is installed.
    go_on(host)?;
    rename_new(&app, target).map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => format!("{} appeared meanwhile: simee replaces nothing", target.display()),
        _ => format!("moving the app to {}: {e}", target.display()),
    })?;
    host.step("verifying", 1, 1, "installed");
    Ok(Done { app: target.to_owned(), build, xip: from, xip_bytes: bytes, sha256, signature, listed, backend, fallback, leftover: None })
}

fn go_on(host: &dyn Host) -> Result<(), Fail> {
    if host.canceled() { Err(Fail::Canceled) } else { Ok(()) }
}

/// Tells the caller each percent of a phase once.
struct Meter<'a> {
    host: &'a dyn Host,
    phase: &'a str,
    total: u64,
    message: &'a str,
    told: Cell<u64>,
}

impl<'a> Meter<'a> {
    fn new(host: &'a dyn Host, phase: &'a str, total: u64, message: &'a str) -> Meter<'a> {
        host.step(phase, 0, total, message);
        Meter { host, phase, total, message, told: Cell::new(0) }
    }

    fn tell(&self, done: u64) {
        let step = (self.total / 100).max(1);
        if done >= self.told.get().saturating_add(step) || (done == self.total && done > self.told.get()) {
            self.told.set(done);
            self.host.step(self.phase, done, self.total, self.message);
        }
    }
}

/// Copies or downloads the source's `.xip` to `to`; what it is called and its size.
fn bring(host: &dyn Host, source: &Source, version: Version, to: &Path) -> Result<(String, u64), Fail> {
    match source {
        Source::Remote(remote) => download(host, remote, version, to),
        Source::Local(path) => {
            let meta = fs::metadata(path).map_err(|e| unreadable(path, &e))?;
            let file = if meta.is_dir() {
                let names = fs::read_dir(path).map_err(|e| unreadable(path, &e))?;
                let names: Vec<String> = names.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
                path.join(pick(&names, version, host.arm64()).map_err(|e| format!("{}: {e}", path.display()))?)
            } else {
                path.clone()
            };
            let bytes = copy(host, &file, to)?;
            Ok((file.display().to_string(), bytes))
        }
    }
}

/// Downloads the `.xip` of `remote` to the new file `to`, which nothing but staging holds: a download that ends
/// early goes with it.
fn download(host: &dyn Host, remote: &Remote, version: Version, to: &Path) -> Result<(String, u64), Fail> {
    const PHASE: &str = "downloading";
    let (fetch, canceled) = (host.fetch(), || host.canceled());
    // The name, the size where a list gave one, and whether the name is a guess.
    let (name, size, guessed) = match &remote.object {
        Some(name) => (name.clone(), None, false),
        None => {
            host.step(PHASE, 0, 0, &format!("looking for Xcode {version} in {}", remote.shown()));
            let listed = fetch.list(&remote.store, &to.with_file_name("listing"), &canceled);
            go_on(host)?;
            match listed? {
                Some(files) => {
                    let names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
                    let name = pick(&names, version, host.arm64()).map_err(|e| format!("{}: {e}", remote.shown()))?;
                    (name.to_owned(), files.iter().find(|f| f.name == name).map(|f| f.bytes), false)
                }
                None => (format!("Xcode_{version}.xip"), None, true),
            }
        }
    };
    let from = Remote { object: Some(name.clone()), ..remote.clone() }.shown();
    if let Some(bytes) = size.filter(|b| !(1..=MAX_IMAGE_BYTES).contains(b)) {
        return Err(format!("{from} is {bytes} bytes: that is no Xcode").into());
    }
    room(host, to, download_need(to, size), "the .xip and the app in it, as far as that is known before the download,")?;

    let message = format!("downloading {from}");
    let meter = size.map(|bytes| Meter::new(host, PHASE, bytes, &message));
    if meter.is_none() {
        host.step(PHASE, 0, 0, &message);
    }
    let (full, told) = (Cell::new(false), Cell::new(0u64));
    let progress = |done: u64| {
        if host.free(to).is_some_and(|free| free < MARGIN) {
            full.set(true);
        }
        match &meter {
            Some(m) => m.tell(done),
            // Without a size there is no share of it to tell.
            None if done >= told.get().saturating_add(TELL_BYTES) => {
                told.set(done);
                host.step(PHASE, 0, 0, &format!("{message}: {:.1} GB so far", done as f64 / 1e9));
            }
            None => {}
        }
    };
    let stop = || full.get() || host.canceled();
    let got = fetch.get_from(&remote.store, &name, to, size.unwrap_or(MAX_IMAGE_BYTES), &stop, &progress);
    if full.get() {
        return Err(
            format!("not enough space: the volume had less than {:.1} GB left while {from} was downloaded", MARGIN as f64 / 1e9).into()
        );
    }
    go_on(host)?;
    got.map_err(|e| {
        let hint = if guessed {
            format!(". These credentials may not list {}, so simee asked for the name Apple gives the release: name the .xip itself if it has another", remote.shown())
        } else {
            String::new()
        };
        format!("{e}{hint}")
    })?;
    let read = |e: io::Error| format!("{}: {e}", to.display());
    fs::set_permissions(to, fs::Permissions::from_mode(0o600)).map_err(read)?;
    let bytes = fs::metadata(to).map_err(read)?.len();
    let mut start = Vec::new();
    File::open(to).and_then(|f| f.take(4).read_to_end(&mut start)).map_err(read)?;
    if start != b"xar!" {
        // Nothing may take it for the start of the .xip.
        fs::remove_file(to).map_err(read)?;
        return Err(format!("what came from {from} isn't a .xip: a server may answer with a sign-in or an error page instead").into());
    }
    if let Some(want) = size.filter(|want| *want != bytes) {
        return Err(format!("{from} came as {bytes} bytes, not the {want} the bucket's list says").into());
    }
    Ok((from, bytes))
}

fn unreadable(path: &Path, e: &io::Error) -> String {
    let hint = if e.kind() == ErrorKind::PermissionDenied {
        " (macOS keeps Downloads, Documents and the Desktop from programs that weren't allowed there: move the .xip elsewhere, or run simee from an app that was)"
    } else {
        ""
    };
    format!("{}: {e}{hint}", path.display())
}

/// Copies the regular file `from` to the new file `to`: a clone on one APFS volume, else block by block.
fn copy(host: &dyn Host, from: &Path, to: &Path) -> Result<u64, Fail> {
    let not_a_file = || Fail::Refused(format!("{} isn't a file", from.display()));
    // Asked before opening: opening a pipe would wait for a writer.
    if !fs::metadata(from).map_err(|e| unreadable(from, &e))?.is_file() {
        return Err(not_a_file());
    }
    let mut source = File::open(from).map_err(|e| unreadable(from, &e))?;
    let meta = source.metadata().map_err(|e| unreadable(from, &e))?;
    if !meta.is_file() {
        return Err(not_a_file());
    }
    host.step("copying", 0, meta.len(), "copying the .xip");
    // A clone keeps the source's flags, and a locked copy couldn't be removed again.
    #[cfg(target_os = "macos")]
    if !locked(&meta) && rustix::fs::fclonefileat(&source, rustix::fs::CWD, to, rustix::fs::CloneFlags::NOOWNERCOPY).is_ok() {
        let written = |e: io::Error| format!("copying {} to {}: {e}", from.display(), to.display());
        fs::set_permissions(to, fs::Permissions::from_mode(0o600)).map_err(written)?;
        return Ok(fs::metadata(to).map_err(written)?.len());
    }
    copy_blocks(host, &mut source, meta.len(), from, to)
}

/// Copies `source`, the file `from` of `len` bytes, to the new file `to`; refused when it isn't `len` long after all.
fn copy_blocks(host: &dyn Host, source: &mut File, len: u64, from: &Path, to: &Path) -> Result<u64, Fail> {
    let written = |e: io::Error| format!("copying {} to {}: {e}", from.display(), to.display());
    room(host, to, len, "the copy of the .xip")?;
    let meter = Meter::new(host, "copying", len, "copying the .xip");
    let mut out = OpenOptions::new().write(true).create_new(true).mode(0o600).open(to).map_err(written)?;
    let (mut buf, mut done) = (vec![0u8; 4 << 20], 0u64);
    loop {
        go_on(host)?;
        let n = source.read(&mut buf).map_err(|e| unreadable(from, &e))?;
        if n == 0 && done == len {
            return Ok(done);
        }
        if n == 0 || done + n as u64 > len {
            return Err(format!("{} changed while it was copied: is it still being downloaded?", from.display()).into());
        }
        out.write_all(&buf[..n]).map_err(written)?;
        done += n as u64;
        meter.tell(done);
    }
}

/// Whether Finder's "Locked", or another flag that keeps a file from being changed or deleted, is set.
#[cfg(target_os = "macos")]
fn locked(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt as _;
    meta.st_flags() & (libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND) != 0
}

/// Refuses when the volume of `at` has less than `need` bytes and the margin free.
fn room(host: &dyn Host, at: &Path, need: u64, what: &str) -> Result<(), Fail> {
    let gb = |n: u64| n as f64 / 1e9;
    match host.free(at) {
        Some(free) if free < need.saturating_add(MARGIN) => Err(format!(
            "not enough space: {what} takes up to {:.1} GB and {:.1} GB stays free, but the volume has {:.1} GB",
            gb(need),
            gb(MARGIN),
            gb(free)
        )
        .into()),
        _ => Ok(()),
    }
}

/// Expands `xip` into the new folder `into` with the reader `backend` asks for. Which one did, and why `auto`
/// didn't stay with the native one.
fn expand(host: &dyn Host, backend: Requested, xip: &Path, into: &Path, bytes: u64) -> Result<(Via, Option<String>), Fail> {
    let make = || fs::create_dir(into).map_err(|e| format!("{}: {e}", into.display()));
    let stock = || {
        let work = host.stock_work();
        // It moves the app here at its end, from the volume it works on.
        for at in [Some(into), work.as_deref().and_then(there)].into_iter().flatten() {
            room(host, at, bytes.saturating_mul(APP_FACTOR), &format!("the expanded Xcode, by {APP_FACTOR} times its .xip,"))?;
        }
        host.step("expanding", 0, bytes, "expanding with xip");
        host.stock_expand(xip, into).map_err(|e| match work {
            Some(work) => Fail::ToolLeftover(Box::new(e), work),
            None => e,
        })
    };
    make()?;
    if backend == Requested::Stock {
        stock()?;
        return Ok((Via::Stock, None));
    }
    match native(host, xip, into) {
        Ok(()) => Ok((Via::Native, None)),
        Err(Native::Fail(f)) => Err(f),
        Err(Native::Format(why)) if backend == Requested::Auto => {
            go_on(host)?;
            remove_tree(into).map_err(|e| format!("{}: {e}", into.display()))?;
            make()?;
            stock()?;
            Ok((Via::Stock, Some(why)))
        }
        Err(Native::Format(why)) => Err(format!("simee's own reader doesn't read this .xip ({why}): try `backend: stock`").into()),
    }
}

/// `path`, or the closest folder above it that exists.
fn there(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.is_dir())
}

/// Why the native reader stopped.
enum Native {
    /// A format it doesn't read: the one end after which another reader may be asked.
    Format(String),
    Fail(Fail),
}

impl From<XipError> for Native {
    fn from(e: XipError) -> Native {
        match e {
            XipError::Unsupported(why) => Native::Format(why),
            XipError::Canceled => Native::Fail(Fail::Canceled),
            e => Native::Fail(Fail::Refused(e.to_string())),
        }
    }
}

fn native(host: &dyn Host, xip: &Path, into: &Path) -> Result<(), Native> {
    let refused = |e: io::Error| Native::Fail(format!("{}: {e}", xip.display()).into());
    let file = File::open(xip).map_err(refused)?;
    let bytes = file.metadata().map_err(refused)?.len();
    let mut file = BufReader::new(file);
    let canceled = || host.canceled();
    let meter = Meter::new(host, "checking", bytes, "checking the archive's checksums");
    let checked = xip::check(&mut file, &Watch { canceled: &canceled, progress: &|n| meter.tell(n) })?;
    // Never more than its files' full size, which is what a volume without compression gets.
    let compressed = if compress::supported(into) { bytes.saturating_mul(APP_FACTOR) } else { u64::MAX };
    room(host, into, checked.expanded.min(compressed), "the expanded Xcode").map_err(Native::Fail)?;
    let meter = Meter::new(host, "expanding", checked.expanded, "expanding");
    xip::expand(&mut file, into, &ExpandOptions::default(), &Watch { canceled: &canceled, progress: &|n| meter.tell(n) })?;
    Ok(())
}

fn is_beta(app: &Path) -> bool {
    app.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("beta"))
}

/// The one app an archive expanded to.
fn expanded_app(dir: &Path) -> Result<PathBuf, String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let apps: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "app")).collect();
    match &apps[..] {
        [app] if is_beta(app) => Err("the .xip holds a beta of Xcode: simee installs final releases only".into()),
        // A link isn't followed: what is checked and moved is what was expanded.
        [app] if fs::symlink_metadata(app).is_ok_and(|m| m.is_dir()) => Ok(app.clone()),
        [_] => Err("the .xip's app isn't a folder".into()),
        [] => Err("the .xip holds no app".into()),
        many => Err(format!("the .xip holds {} apps, not one Xcode", many.len())),
    }
}

/// The version and build an app says it is.
fn release(app: &Path) -> Result<(Version, String), String> {
    let plist = app.join("Contents/version.plist");
    let text = fs::read_to_string(&plist).map_err(|e| format!("{}: {e}", plist.display()))?;
    match xcode_version(&text) {
        Some((version, Some(build))) => Ok((version, build)),
        _ => Err(format!("{} names no version and build", plist.display())),
    }
}

/// Makes the destination when only its last component is missing; whether it did.
fn make_dir(dir: &Path) -> Result<bool, String> {
    if dir.is_dir() {
        return Ok(false);
    }
    if !dir.parent().is_some_and(Path::is_dir) {
        return Err(format!("{} doesn't exist, nor does the folder it would be in", dir.display()));
    }
    fs::create_dir(dir).map(|()| true).map_err(|e| no_write(dir, &e))
}

fn no_write(dir: &Path, e: &io::Error) -> String {
    let hint = if e.kind() == ErrorKind::PermissionDenied {
        ": this user can't write there; an administrator installs it, or `dir` names a folder of your own such as ~/Applications"
    } else {
        ""
    };
    format!("{}: {e}{hint}", dir.display())
}

/// Renames `from` to `to` unless something is there: the kernel checks and renames in one step.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (from, to);
        Err(ErrorKind::Unsupported.into())
    }
}

/// Removes `dir` and what it holds, folders an archive made read-only included. Links are removed, not followed.
fn remove_tree(dir: &Path) -> io::Result<()> {
    fn unseal(dir: &Path) {
        let Ok(m) = fs::symlink_metadata(dir) else { return };
        if !m.is_dir() {
            return;
        }
        if m.mode() & 0o700 != 0o700 {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        fs::read_dir(dir).into_iter().flatten().flatten().for_each(|e| unseal(&e.path()));
    }
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(m) if !m.is_dir() => return fs::remove_file(dir),
        Ok(_) => {}
    }
    fs::remove_dir_all(dir).or_else(|_| {
        unseal(dir);
        fs::remove_dir_all(dir)
    })
}

/// What a leftover that can't be removed is named, before its number.
const STUCK: &str = "stuck-";

/// The private folder an install works in, held by a lock.
struct Staging {
    root: PathBuf,
    work: PathBuf,
    lock: Option<Unlocking>,
}

impl Staging {
    /// Takes the staging folder of this user in `dir` and empties what a run that was killed left in it.
    fn open(dir: &Path) -> Result<Staging, String> {
        let uid = rustix::process::geteuid().as_raw();
        let root = dir.join(format!(".simee-xcode-install-{uid}"));
        let failed = |e: io::Error| format!("{}: {e}", root.display());
        // An install that ends removes the folder and its lock, maybe between two steps here: then again.
        for _ in 0..100 {
            match DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(no_write(dir, &e)),
            }
            let meta = match fs::symlink_metadata(&root) {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(failed(e)),
            };
            if !meta.is_dir() || meta.uid() != uid {
                return Err(format!("{} isn't a folder simee made for this user: move it away", root.display()));
            }
            if meta.mode() & 0o777 != 0o700 {
                fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).map_err(failed)?;
            }
            let path = root.join("lock");
            let mut open = OpenOptions::new();
            open.write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW);
            let file = match open.open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(failed(e)),
            };
            take(&file, &root)?;
            let lock = Unlocking(file);
            // The lock counts only while it is the one the next install would open.
            let same =
                lock.metadata().ok().zip(fs::symlink_metadata(&path).ok()).is_some_and(|(a, b)| (a.dev(), a.ino()) == (b.dev(), b.ino()));
            if !same {
                continue;
            }
            let work = root.join("work");
            let _ = clear(&root);
            if fs::symlink_metadata(&work).is_ok() {
                set_aside(&root, &work).map_err(failed)?;
            }
            DirBuilder::new().mode(0o700).create(&work).map_err(failed)?;
            return Ok(Staging { root, work, lock: Some(lock) });
        }
        Err(format!("{}: other installs keep taking it", root.display()))
    }

    /// Removes the folder; its path when that didn't work.
    fn close(mut self) -> Option<PathBuf> {
        self.remove().err().map(|_| self.root.clone())
    }

    /// Everything in it goes while the lock is held, the lock itself last.
    fn remove(&mut self) -> io::Result<()> {
        let Some(lock) = self.lock.take() else { return Ok(()) };
        let gone = clear(&self.root);
        if gone.is_ok() {
            let _ = fs::remove_file(self.root.join("lock"));
            // Fails, rightly, when something else is in it or another install just began.
            let _ = fs::remove_dir(&self.root);
        }
        drop(lock);
        gone
    }
}

/// Removes what installs wrote in the staging folder `root`, as far as it can be; the last error.
fn clear(root: &Path) -> io::Result<()> {
    let mut out = Ok(());
    for e in fs::read_dir(root)?.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if (name == "work" || name.starts_with(STUCK))
            && let Err(e) = remove_tree(&e.path())
        {
            out = Err(e);
        }
    }
    out
}

/// Moves a `work` that can't be removed out of the way: what keeps a file in it from being deleted doesn't keep
/// the folder from being renamed.
fn set_aside(root: &Path, work: &Path) -> io::Result<()> {
    for n in 0..1000 {
        match rename_new(work, &root.join(format!("{STUCK}{n}"))) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            done => return done,
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

/// Takes the lock on `file`, waiting out only a moment: a child just forked elsewhere in this process holds a
/// copy of a descriptor until it execs.
fn take(file: &File, root: &Path) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(fs::TryLockError::WouldBlock) => {
                return Err(format!("another Xcode install into this folder is running (it holds {}): nothing was done", root.display()));
            }
            Err(fs::TryLockError::Error(e)) => return Err(format!("{}: {e}", root.display())),
        }
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
