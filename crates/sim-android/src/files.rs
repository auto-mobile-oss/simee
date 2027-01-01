//! App files on a running device, over adb: an app's containers and `ls`, `read`, `write`, `rm`,
//! `du` and clearing inside them, with iOS's parameters and results (sim-api's
//! `android_files.rs` answers the methods).
//!
//! - **Paths** are relative to the device's `/`, as iOS's are to its data directory (a leading
//!   `/` is allowed), and each must be inside one app's container: its data dir
//!   (`data/data/<package>`, `data/user/<n>/<package>`), its external dir
//!   (`sdcard/Android/data/<package>`, `storage/emulated/<n>/Android/data/<package>`) or its APK's
//!   dir (`data/app/…/<package>-…`, read only). `..` and paths outside every container are
//!   refused before anything runs ([`locate`]); on the device every command first resolves the
//!   path's deepest existing ancestor with `realpath` and refuses one a symlink takes out of the
//!   container.
//! - **Access** ([`Adb::access`]): the app's own uid through `run-as <package>` when the app is
//!   debuggable; otherwise root: adbd already root, or `su 0` (userdebug and eng images; it
//!   leaves adbd, and the forwards through it, alone). `adb root` runs only with
//!   [`Allow::adb_root`] (the API's `root: true`), for reads and writes alike: it restarts adbd,
//!   which drops the device's adb forwards and open shells. None: an error naming why each failed
//!   and the opt-in. An APK's dir is read as the shell, which may read it.
//! - **Reads** come back through `adb exec-out` (no pty, so binary-safe), checked against the
//!   size read first (at most [`MAX_READ`]): exec-out keeps neither the exit status nor stderr
//!   apart.
//! - **Writes** make the parent dirs one at a time (as root, each new one gets the container's
//!   owner with `chown -h` and its context with `restorecon`), then go through `adb exec-in` into
//!   a temp file in a temp dir with a random name beside the target. The dir is made with mode
//!   0700, so as root nothing the app runs can change what is in it, and the file in it with
//!   `O_EXCL` (`set -C`) under the mode of the file the target is or points at (`umask`). adb
//!   carries back no exit status from `exec-in`, so the upload leaves a mark and its errors in
//!   the dir. Each step that enters the dir checks it is the one made there: at the same path and,
//!   as root, root's own with mode 0700, since the app may move root's dir aside and make one of
//!   its own under the same name. The finish step also checks that the upload finished, and that
//!   the temp file is the regular file it made and of the right size; as root, a data-dir file
//!   gets the owner the file had (or the container's, new) and its context, on the temp file,
//!   with the execute and special bits `chmod` sets. Then one rename within
//!   the target's dir puts it there: `mv -T` (rename(2), which replaces a symlink at the target
//!   rather than following it into a directory); API 29's toybox `mv` has no `-T`, so there a
//!   directory or a symlink to one at the target is refused just before the move, which narrows
//!   that window but can't close it. Any failure removes the temp dir and leaves the target as it
//!   was, except a temp dir the app moved aside, which can't be found. Through `run-as` the app's
//!   uid wrote it, so owner and context are the app's already, and on external storage they are
//!   its FUSE daemon's.
//! - Every command works from the dir it acts in, entered with `cd -P` after the guard and
//!   checked to be in the container, and names paths relative to it, so a parent swapped for a
//!   symlink after the guard can't move what it reads, lists, sizes or changes. The last name
//!   itself is looked up again when it is used: a read follows a symlink the app swaps in there
//!   after the guard (the bytes go only to the caller, and must match the size read first).
//! - **A data shell** ([`Adb::data_shell`]) is one `adb shell` that stays open in an app's data
//!   dir, with the same access and guard, for callers that ask many small questions of it in a
//!   row (a preferences feed polling checksums): each [`DataShell::run`] writes a script to its
//!   input and reads up to a marker no file's content can forge, so a poll costs a round trip
//!   to adbd, not a new adb process and `run-as`.
//! - **Clearing** a container empties it in place; `pm clear --user <n>` runs instead only with
//!   [`Allow::pm_clear`], as it also stops the app, wipes its external dir and resets its
//!   runtime permissions.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::apps::{Adb, Captured, capture, failure, package_name, shell_quote};

/// One app out of a device and into another (`app_export`, `app_import`).
pub mod app;

/// A fake device for tests (`/bin/sh` scripts): unix only.
#[cfg(all(unix, any(test, feature = "testing")))]
pub mod fake;

/// What a device-side guard prints (and exits with) when a path resolves outside its container.
const ESCAPE: &str = "simee: escapes the container";
const ESCAPE_EXIT: u8 = 3;
/// What it prints when the container itself isn't there.
const NO_CONTAINER: &str = "no such container";
/// The largest file `read` returns: the caller holds it, its base64 and its text at once.
pub const MAX_READ: usize = 128 << 20;
/// What is kept of a stream that only says what went wrong.
const ERR_CAP: usize = 64 << 10;
/// How old (minutes) another call's `.simee-write-*` dir must be before a write sweeps it away.
const STALE_MINUTES: u32 = 5;

/// What a file call may do beyond reaching the files. The default: nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Allow {
    /// Run `adb root` when the app isn't debuggable, adbd isn't root and `su 0` isn't there. It
    /// restarts adbd, which drops this device's adb forwards and open shells (the API's
    /// `root: true`).
    pub adb_root: bool,
    /// Clear an app's whole data dir with `pm clear --user <n>`, which also stops the app, wipes
    /// its external dir and resets its runtime permissions (the API's `pm_clear: true`).
    pub pm_clear: bool,
    /// The calling method takes `root: true`, so a refusal for want of root offers it. Off for
    /// callers that never run `adb root` (the preference methods): their refusal names only what
    /// works there, a debuggable build (`run-as`) or an image where adbd or `su 0` is root.
    pub offer_adb_root: bool,
}

/// Which of an app's containers a path is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Its data dir: `/data/user/<n>/<package>` (`/data/data/<package>` for user 0).
    Data,
    /// Its external dir: `/sdcard/Android/data/<package>`.
    External,
    /// Its APK's dir: `/data/app/…/<package>-…`. Read only.
    Bundle,
}

/// A path inside one app's container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub package: String,
    pub kind: Kind,
    /// The container, absolute (`/data/data/com.example.app`).
    pub root: String,
    /// The path, absolute, without `.`, empty components or a trailing `/`.
    pub path: String,
    /// The path as the caller gave it, for messages.
    pub given: String,
}

impl Location {
    /// Whether the path is the container itself.
    pub fn is_root(&self) -> bool {
        self.path == self.root
    }

    /// The path's parent directory.
    fn parent(&self) -> &str {
        self.path.rsplit_once('/').map_or("/", |(dir, _)| if dir.is_empty() { "/" } else { dir })
    }

    /// The path's last component.
    fn name(&self) -> &str {
        self.path.rsplit_once('/').map_or(&self.path, |(_, name)| name)
    }

    /// The dir a command on the path works from (quoted) and the path from it (quoted): the
    /// parent and `./<name>`, or the container and `.`.
    fn working_dir(&self) -> (String, String) {
        if self.is_root() {
            (shell_quote(&self.root), ".".to_owned())
        } else {
            (shell_quote(self.parent()), shell_quote(&format!("./{}", self.name())))
        }
    }

    /// The components between the container and the path's parent, outermost first.
    fn dirs(&self) -> Vec<&str> {
        let below = self.parent().strip_prefix(&self.root).unwrap_or("");
        below.split('/').filter(|d| !d.is_empty()).collect()
    }

    /// The user whose container it is (`data/data` is user 0's), as `pm --user` takes it.
    fn user(&self) -> &str {
        self.root.strip_prefix("/data/user/").and_then(|r| r.split('/').next()).unwrap_or("0")
    }

    /// Refuses a change to an APK's dir.
    fn writable(&self) -> Result<(), String> {
        match self.kind {
            Kind::Bundle => Err(format!("{} is in {}'s APK directory, which is read only", self.given, self.package)),
            Kind::Data | Kind::External => Ok(()),
        }
    }
}

/// The place `write` writes: in a container that can be written, and not the container itself.
/// Pure: nothing runs, so a caller can refuse a path before it reaches a device.
pub fn writable_file(path: &str) -> Result<Location, String> {
    let loc = locate(path)?;
    loc.writable()?;
    if loc.is_root() {
        return Err(format!("{} is the container itself, a directory", loc.given));
    }
    Ok(loc)
}

/// The place `rm` removes: in a container that can be written, and not the container itself.
pub fn removable(path: &str) -> Result<Location, String> {
    let loc = locate(path)?;
    loc.writable()?;
    if loc.is_root() {
        return Err(format!("refusing to remove the whole container: {} (clear_container empties it)", loc.given));
    }
    Ok(loc)
}

/// The place `clear_container` empties: in a container that can be written, and with `pm_clear`
/// an app's whole data dir.
pub fn clearable(path: &str, pm_clear: bool) -> Result<Location, String> {
    let loc = locate(path)?;
    loc.writable()?;
    if pm_clear && !(loc.kind == Kind::Data && loc.is_root()) {
        return Err(format!("{}: `pm_clear` clears an app's whole data dir; give the container (data/user/<n>/<package>)", loc.given));
    }
    Ok(loc)
}

/// `path` as a place in one app's container, or why it isn't one. Pure: nothing runs.
pub fn locate(path: &str) -> Result<Location, String> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("path escapes the container: {path}")),
            p => parts.push(p),
        }
    }
    let outside = || {
        format!(
            "path is outside every app container: {path} (data/data/<package>, data/user/<n>/<package>, \
             sdcard/Android/data/<package>, or the APK directory `containers` lists)"
        )
    };
    // A user id as Android writes it: `0`, `10`, never `010` (which `pm --user` would read as 10).
    let user = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    let (kind, len) = match parts.as_slice() {
        ["data", "data", _, ..] => (Kind::Data, 3),
        ["data", "user", n, _, ..] if user(n) => (Kind::Data, 4),
        ["sdcard", "Android", "data", _, ..] => (Kind::External, 4),
        ["storage", "emulated", n, "Android", "data", _, ..] if user(n) => (Kind::External, 6),
        // API 30+: /data/app/~~<random>/<package>-<random>; before: /data/app/<package>-<n>.
        ["data", "app", dir, _, ..] if dir.starts_with("~~") => (Kind::Bundle, 4),
        ["data", "app", _, ..] => (Kind::Bundle, 3),
        _ => return Err(outside()),
    };
    let dir = parts[len - 1];
    let package = if kind == Kind::Bundle { dir.rsplit_once('-').map_or(dir, |(p, _)| p) } else { dir };
    let package = package_name(package).map_err(|_| outside())?.to_owned();
    Ok(Location {
        package,
        kind,
        root: format!("/{}", parts[..len].join("/")),
        path: format!("/{}", parts.join("/")),
        given: path.to_owned(),
    })
}

/// How a container is reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    /// As the app's own uid: `run-as <package>` (a debuggable app).
    RunAs(String),
    /// adbd runs as root.
    Root,
    /// `su 0` (userdebug and eng images).
    Su,
    /// As the shell's own uid (an APK's dir).
    Shell,
}

impl Access {
    /// `script` as one command line for the guest's shell, run with this access.
    pub(crate) fn wrap(&self, script: &str) -> String {
        let script = shell_quote(script);
        match self {
            Access::RunAs(package) => format!("run-as {package} sh -c {script}"),
            Access::Su => format!("su 0 sh -c {script}"),
            Access::Root | Access::Shell => format!("sh -c {script}"),
        }
    }

    fn is_root(&self) -> bool {
        matches!(self, Access::Root | Access::Su)
    }
}

/// One directory entry, as iOS's `ls` has it (`bytes` 0 for a directory).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub bytes: u64,
}

/// An app's containers, as iOS's `containers` has them: paths relative to the device's `/`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppContainers {
    pub package: String,
    /// Its data dir for user 0.
    pub data: Option<String>,
    /// Its APK's dir.
    pub bundle: Option<String>,
    /// Bytes, when asked for (`sizes`) and reachable: `None` is unknown, not an empty dir.
    pub data_bytes: Option<u64>,
    pub bundle_bytes: Option<u64>,
}

/// The start of every script: fails unless the container is there and `check`'s deepest existing
/// ancestor, symlinks resolved, is inside it (printing [`ESCAPE`] when it isn't).
fn guard(loc: &Location, check: &str) -> String {
    let (root, check) = (shell_quote(&loc.root), shell_quote(check));
    format!(
        "[ -d {root} ] || {{ echo '{NO_CONTAINER}' >&2; exit 1; }}; c=$(realpath {root}) || exit 1; p={check}; \
         while [ ! -e \"$p\" ] && [ ! -L \"$p\" ]; do p=\"${{p%/*}}\"; done; r=$(realpath \"$p\") || exit 1; \
         case \"$r/\" in \"$c\"/*) ;; *) echo '{ESCAPE}' >&2; exit {ESCAPE_EXIT};; esac"
    )
}

/// After [`guard`]: makes `dir` (quoted, or relative to where the script is) the script's
/// working directory, symlinks resolved, and fails unless it is in the container. What runs
/// after it names paths relative to it, so a parent swapped for a symlink later can't move them.
fn enter(dir: &str) -> String {
    format!("cd -P {dir} || exit 1; case \"$(pwd -P)/\" in \"$c\"/*) ;; *) echo '{ESCAPE}' >&2; exit {ESCAPE_EXIT};; esac")
}

/// 128 random bits as hex, for a temp name nothing on the device can guess.
fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_err() {
        use std::hash::{BuildHasher, Hasher};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        for half in bytes.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(nanos);
            h.write_u64(NEXT.fetch_add(1, Ordering::Relaxed));
            half.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Fails unless `path` (quoted) is there, with the error text iOS's has.
fn exists(path: &str) -> String {
    format!("{{ [ -e {path} ] || [ -L {path} ]; }} || {{ echo 'No such file or directory' >&2; exit 1; }}")
}

/// The last line a command printed.
fn last_line(text: &str) -> &str {
    text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output")
}

/// The sum of the numbers, one per line, `stat -c %s` printed.
fn sum_sizes(out: &str) -> u64 {
    out.lines().filter_map(|l| l.trim().parse::<u64>().ok()).sum()
}

/// `find … -exec stat -c '%F|%s|%n'`'s lines as entries, directories first, then by name.
fn parse_entries(out: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = out
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '|');
            let (kind, size, path) = (fields.next()?, fields.next()?.trim().parse::<u64>().ok()?, fields.next()?);
            let name = path.rsplit('/').next().filter(|n| !n.is_empty())?;
            let dir = kind == "directory";
            Some(Entry { name: name.to_owned(), dir, bytes: if dir { 0 } else { size } })
        })
        .collect();
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then(a.name.cmp(&b.name)));
    entries
}

/// A root probe's answer, kept for the rest of one call.
type RootProbe = Option<Result<Access, String>>;

impl Adb {
    /// How this device reaches `loc`'s container: see the module docs. Fails, naming why each
    /// way in failed (and what `allow` would add), when there is none.
    pub fn access(&self, loc: &Location, allow: Allow) -> Result<Access, String> {
        self.access_with(loc, &mut None, allow)
    }

    /// [`Adb::access`] with the root probe's answer kept in `root` for the next call.
    fn access_with(&self, loc: &Location, root: &mut RootProbe, allow: Allow) -> Result<Access, String> {
        if loc.kind == Kind::Bundle {
            return Ok(Access::Shell);
        }
        let package = &loc.package;
        let (ok, text) = self.run(&["shell", &format!("run-as {package} id -u")], self.deadlines.query)?;
        if ok && text.trim().parse::<u32>().is_ok() {
            return Ok(Access::RunAs(package.clone()));
        }
        let run_as = last_line(&text).to_owned();
        if run_as.contains("unknown package") {
            return Err(format!("{package} isn't installed (`apps` lists what is)"));
        }
        root.get_or_insert_with(|| self.root(allow)).clone().map_err(|no_root| {
            format!(
                "can't reach {package}'s files: it isn't debuggable ({run_as}) and {no_root}; install a debuggable \
                 build of the app (so `run-as` works), or use a userdebug or eng system image (google_apis, not \
                 google_apis_playstore), where adbd or `su 0` gives root"
            )
        })
    }

    /// The words that put a command in front of root's `exec`: none when adbd is root, `su 0`
    /// when that is there. No `adb root` is run (it restarts adbd); the error says why there is no
    /// root, as the end of a sentence.
    pub fn root_prefix(&self) -> Result<Vec<String>, String> {
        match self.root(Allow::default())? {
            Access::Su => Ok(vec!["su".to_owned(), "0".to_owned()]),
            _ => Ok(Vec::new()),
        }
    }

    /// Root on this device: adbd already root, then `su 0`, then (with [`Allow::adb_root`]) `adb
    /// root`. Err says why not, as the end of a sentence, offering `root: true` only to a caller
    /// that takes it ([`Allow::offer_adb_root`]).
    pub(crate) fn root(&self, allow: Allow) -> Result<Access, String> {
        self.probe_root(allow)?
    }

    /// [`Adb::root`] with the two kinds of failure apart: the outer `Err` is adb failing (a device
    /// that is offline, a timeout), the inner one a device that answered and has no root.
    pub(crate) fn probe_root(&self, allow: Allow) -> Result<Result<Access, String>, String> {
        let q = self.deadlines.query;
        // A nonzero exit is a device without `su` unless adb itself said it couldn't reach the device.
        let uid = |command: &str| {
            let (ok, text) = self.run(&["shell", command], q)?;
            if !ok && sim_guest::root_access::is_adb_failure(&text) {
                return Err(last_line(&text).to_owned());
            }
            Ok(ok && text.trim() == "0")
        };
        if uid("id -u")? {
            return Ok(Ok(Access::Root));
        }
        if uid("su 0 id -u")? {
            return Ok(Ok(Access::Su));
        }
        if !allow.adb_root {
            let mut why = String::from("adbd isn't root and `su 0` isn't there");
            if allow.offer_adb_root {
                why.push_str(
                    "; `root: true` lets simee run `adb root`, which restarts adbd (dropping this device's adb forwards \
                     and open shells) and works on userdebug and eng images only",
                );
            }
            return Ok(Err(why));
        }
        let (ok, text) = self.run(&["root"], q)?;
        if !ok || text.contains("cannot run as root") {
            return Ok(Err(format!("the device has no root (adb root: {})", last_line(&text))));
        }
        // adbd restarts: wait for it to come back as root.
        let deadline = Instant::now() + self.deadlines.start;
        loop {
            self.run(&["wait-for-device"], self.deadlines.start)?;
            if uid("id -u").unwrap_or(false) {
                return Ok(Ok(Access::Root));
            }
            if Instant::now() >= deadline {
                return Ok(Err(format!("adb root said `{}` but adbd isn't root", last_line(&text))));
            }
            sleep(Duration::from_millis(200));
        }
    }

    /// Runs `body` on the device with `access`: its output, or an error that names the path.
    fn script(&self, access: &Access, loc: &Location, body: &str) -> Result<String, String> {
        match self.run(&["shell", &access.wrap(body)], self.deadlines.install)? {
            (_, text) if text.contains(ESCAPE) => Err(format!("path escapes the container: {}", loc.given)),
            (true, text) => Ok(text),
            (false, text) => Err(format!("{}: {}", loc.given, last_line(&text))),
        }
    }

    /// `adb exec-out <command>`: its output, byte for byte, failing once it is more than `cap`
    /// bytes. Through simee's own adb client first when this device has one (as [`Adb::via`]
    /// does for `shell`), then the binary when that client couldn't run it and may fall back.
    pub(crate) fn exec_out(&self, command: &str, cap: usize) -> Result<Vec<u8>, String> {
        if let Some(native) = &self.native {
            match native.exec_out(command, cap, self.deadlines.install) {
                Err(crate::adb::OpError::NotRun(_)) if native.fallback => {}
                done => return done.map_err(crate::adb::OpError::message),
            }
        }
        let what = format!("adb -s {} exec-out", self.serial);
        let mut adb = Command::new(self.binary()?);
        adb.args(["-s", &self.serial, "exec-out", command]);
        let ran = self.io(&mut adb, None, [cap, ERR_CAP], &what)?;
        if ran.truncated {
            return Err(format!("`{what}` printed more than the {cap} bytes it was to read; stopped it"));
        }
        match ran.code {
            Some(0) => Ok(ran.stdout),
            _ => Err(failure("adb exec-out", &format!("{}{}", String::from_utf8_lossy(&ran.stderr), String::from_utf8_lossy(&ran.stdout)))),
        }
    }

    /// `adb exec-in <command>` with `bytes` as its input. adb doesn't carry the command's exit
    /// status, or its output, back: this fails only when adb itself does. Simee's own client goes
    /// first, as in [`Adb::exec_out`].
    fn exec_in(&self, command: &str, bytes: &[u8]) -> Result<(), String> {
        if let Some(native) = &self.native {
            match native.exec_in(command, bytes, self.deadlines.install) {
                Err(crate::adb::OpError::NotRun(_)) if native.fallback => {}
                done => return done.map_err(crate::adb::OpError::message),
            }
        }
        let what = format!("adb -s {} exec-in", self.serial);
        let mut adb = Command::new(self.binary()?);
        adb.args(["-s", &self.serial, "exec-in", command]);
        let ran = self.io(&mut adb, Some(bytes.to_vec()), [ERR_CAP; 2], &what)?;
        match ran.code {
            Some(0) => Ok(()),
            _ => Err(failure("adb exec-in", &format!("{}{}", String::from_utf8_lossy(&ran.stderr), String::from_utf8_lossy(&ran.stdout)))),
        }
    }

    /// [`capture`] within the install deadline, failing when it runs past it.
    fn io(&self, adb: &mut Command, stdin: Option<Vec<u8>>, caps: [usize; 2], what: &str) -> Result<Captured, String> {
        let limit = self.deadlines.install;
        let ran = capture(adb, stdin, limit, caps, what)?;
        if ran.timed_out {
            return Err(format!("`{what}` timed out after {limit:?}; stopped it"));
        }
        Ok(ran)
    }

    /// Every third-party app's data dir (user 0's) and APK dir, sorted by package; with `sizes`,
    /// each one's bytes where it can be reached (`None` where it can't: a release app without root).
    pub fn containers(&self, sizes: bool, allow: Allow) -> Result<Vec<AppContainers>, String> {
        let out = self.shell("pm list packages -3 -f", self.deadlines.query)?;
        let mut apps: Vec<AppContainers> = out
            .lines()
            .filter_map(|line| {
                // package:/data/app/~~Ab==/com.example.app-Cd==/base.apk=com.example.app (the
                // dirs' base64 can hold `=`; a package name can't).
                let (apk, package) = line.trim().strip_prefix("package:")?.rsplit_once('=')?;
                let package = package_name(package).ok()?.to_owned();
                let bundle = apk.rsplit_once('/').map(|(dir, _)| dir.trim_start_matches('/').to_owned()).filter(|d| !d.is_empty());
                Some(AppContainers { data: Some(format!("data/user/0/{package}")), package, bundle, ..AppContainers::default() })
            })
            .collect();
        apps.sort_by(|a, b| a.package.cmp(&b.package));
        apps.dedup_by(|a, b| a.package == b.package);
        if sizes {
            let mut root = None;
            let mut size = |path: &Option<String>| -> Option<u64> {
                let loc = locate(path.as_deref()?).ok()?;
                let access = self.access_with(&loc, &mut root, allow).ok()?;
                self.du_at(&access, &loc).ok()
            };
            for app in &mut apps {
                app.data_bytes = size(&app.data);
                app.bundle_bytes = size(&app.bundle);
            }
        }
        Ok(apps)
    }

    /// The data dirs this host can read now, `data/user/0/<package>` for each, as locations with
    /// the access that reaches them: what `ls` and `du` with no path work over (a release app
    /// without root is left out, as `containers` leaves its size unknown).
    fn reachable_data_dirs(&self, allow: Allow) -> Result<Vec<(Location, Access)>, String> {
        let mut root = None;
        let mut dirs = Vec::new();
        for app in self.containers(false, allow)? {
            let Some(loc) = app.data.as_deref().and_then(|d| locate(d).ok()) else { continue };
            if let Ok(access) = self.access_with(&loc, &mut root, allow) {
                dirs.push((loc, access));
            }
        }
        Ok(dirs)
    }

    /// The entries of a directory; with an empty `path`, the app data dirs that can be read
    /// (named as `containers` names them, each with its size).
    pub fn ls(&self, path: &str, allow: Allow) -> Result<Vec<Entry>, String> {
        if path.is_empty() {
            let dirs = self.reachable_data_dirs(allow)?;
            return Ok(dirs
                .iter()
                .map(|(loc, access)| Entry { name: loc.given.clone(), dir: true, bytes: self.du_at(access, loc).unwrap_or(0) })
                .collect());
        }
        let loc = locate(path)?;
        let access = self.access(&loc, allow)?;
        let p = shell_quote(&loc.path);
        let body = format!(
            "{}; {}; [ -d {p} ] || {{ echo 'Not a directory' >&2; exit 1; }}; {}; \
             find . -mindepth 1 -maxdepth 1 -exec stat -c '%F|%s|%n' {{}} +",
            guard(&loc, &loc.path),
            exists(&p),
            enter(&p)
        );
        Ok(parse_entries(&self.script(&access, &loc, &body)?))
    }

    /// A file's bytes, at most [`MAX_READ`] of them.
    pub fn read_file(&self, path: &str, allow: Allow) -> Result<Vec<u8>, String> {
        let loc = locate(path)?;
        let access = self.access(&loc, allow)?;
        let (dir, name) = loc.working_dir();
        // The guard, then the dir entered: what follows names the file from it.
        let at = format!("{}; {}; {}", guard(&loc, &loc.path), exists(&shell_quote(&loc.path)), enter(&dir));
        let body = format!(
            "{at}; [ -f {name} ] || {{ echo 'Not a file' >&2; exit 1; }}; [ -r {name} ] || {{ echo 'Permission denied' >&2; exit 1; }}; wc -c < {name}"
        );
        let size = self.script(&access, &loc, &body)?;
        let want: usize = last_line(&size).parse().map_err(|_| format!("{}: no size in `{}`", loc.given, size.trim()))?;
        if want > MAX_READ {
            return Err(format!("{}: {want} bytes, more than `read` returns ({} MiB)", loc.given, MAX_READ >> 20));
        }
        // The guard again, in the same script as the read: what was checked is what is read.
        let read = self.exec_out(&access.wrap(&format!("{at}; cat {name} 2>/dev/null")), want + ERR_CAP);
        let escaped = |text: &[u8]| String::from_utf8_lossy(text).contains(ESCAPE);
        match read {
            Err(e) if e.contains(ESCAPE) => Err(format!("path escapes the container: {}", loc.given)),
            Ok(bytes) if bytes.len() != want && escaped(&bytes) => Err(format!("path escapes the container: {}", loc.given)),
            Ok(bytes) if bytes.len() != want => {
                Err(format!("{}: read {} of its {want} bytes (did it change while it was read?)", loc.given, bytes.len()))
            }
            read => read,
        }
    }

    /// Writes a file, creating its parent directories, through a temp file beside it (see the
    /// module docs for its owner, mode and context, and why each step is safe as root in a
    /// directory the app owns).
    pub fn write_file(&self, path: &str, bytes: &[u8], allow: Allow) -> Result<(), String> {
        let loc = writable_file(path)?;
        let access = self.access(&loc, allow)?;
        let restore = access.is_root() && loc.kind == Kind::Data;
        let (p, root, name) = (shell_quote(&loc.path), shell_quote(&loc.root), shell_quote(&format!("./{}", loc.name())));
        // Checked; the parents made one at a time, each new one the container's owner's (as root);
        // then whose the file is (or, new, would be).
        let mut prepare = format!(
            "{}; [ -d {p} ] && {{ echo 'Is a directory' >&2; exit 1; }}; umask 077; {}; o=$(stat -c '%u:%g' .) || exit 1",
            guard(&loc, &loc.path),
            enter(&root)
        );
        for dir in loc.dirs() {
            let d = shell_quote(&format!("./{dir}"));
            let own =
                if restore { format!(" && chown -h \"$o\" {d} && restorecon \"$(pwd -P)\"/{}", shell_quote(dir)) } else { String::new() };
            prepare.push_str(&format!("; if [ ! -d {d} ]; then mkdir {d}{own} || exit 1; fi; {}", enter(&d)));
        }
        // The owner is the entry's own; the mode is what it points at, never a symlink's 777
        // (none for a dangling one).
        prepare.push_str(&format!(
            "; if [ -e {name} ] || [ -L {name} ]; then i=$(stat -c '%u:%g' {name}) || exit 1; \
             m=$(stat -L -c %a {name} 2>/dev/null); echo \"$i:$m\"; else echo \"$o:\"; fi"
        ));
        let owner = self.script(&access, &loc, &prepare)?;
        let (ids, mode) = owner_of(last_line(&owner));
        if restore && ids.is_none() {
            return Err(format!("{}: unexpected owner `{}`", loc.given, last_line(&owner)));
        }
        // The file's mode, from the moment it is made; a new file is the app's alone, as an
        // app's own files are.
        let mode = mode.as_deref().and_then(|m| u32::from_str_radix(m, 8).ok()).filter(|m| *m <= 0o7777).unwrap_or(0o600);
        let dir = shell_quote(loc.parent());
        let up = shell_quote(&format!("../{}", loc.name()));
        // Hex only, so it needs no quoting, even inside the trap's. The temp dir and the temp file
        // in it have the same name.
        let sub = format!(".simee-write-{}", random_hex());
        let tmp = format!("./{sub}");
        let here = format!("{}; {}; h=$(pwd -P)", guard(&loc, loc.parent()), enter(&dir));
        // As root, whether a dir is the one root made: root's own and 0700 (2700 in a setgid dir
        // such as `cache`). The app can move root's dir aside and make one of its own, 0700 too,
        // under the same name, so the path alone doesn't tell them apart. Through run-as the app's
        // own uid made it, and there is nothing to keep the app out of.
        let mine = |d: &str| {
            format!(
                "[ -d {d} ] && [ ! -L {d} ] && [ -O {d} ] && u=$(id -u) && \
                 case \"$(stat -c %u:%a {d})\" in \"$u:700\" | \"$u:2700\") ;; *) false ;; esac"
            )
        };
        let (owned, lost) = if access.is_root() {
            // A failure before the trap removes root's dir if it is still at its name (one the app
            // moved aside can't be found); the app can't remove it, nor read what is in it.
            (
                format!(" && {}", mine(".")),
                format!("cd -P \"$h\" 2>/dev/null && [ \"$(pwd -P)\" = \"$h\" ] && {} && rm -rf {tmp}; ", mine(&tmp)),
            )
        } else {
            // Through run-as the dir is the app's own: a failure before the trap removes it if it
            // is still at its name.
            (String::new(), format!("cd -P \"$h\" 2>/dev/null && [ \"$(pwd -P)\" = \"$h\" ] && rm -rf {tmp}; "))
        };
        // Into the temp dir, refusing one that isn't the dir made there (moved aside, a symlink or
        // another dir in its place, the app's own as root); from inside, `..` is the target's dir,
        // since a dir can't be moved to another parent by anyone who can't write to it.
        let inside = format!(
            "{{ cd -P {tmp} 2>/dev/null && [ \"$(pwd -P)\" = \"$h/{sub}\" ]{owned}; }} || \
             {{ {lost}echo 'the temp dir simee made is gone or was replaced (or the upload failed before it was made)' >&2; exit 1; }}"
        );
        let clean = format!("rm -f {tmp} ./.err ./.done ./.probe ./.probed; rmdir ../{sub}");
        // `exec-in` returns once adb has sent the bytes, not once the device's shell has run: the
        // upload's last step makes `.done`, and what follows it waits (10 s at most; `inside`
        // then says what is wrong) for the dir and that file, but not for a dir that is already
        // a link or isn't the caller's.
        let wait = format!(
            "i=0; while [ ! -e {tmp}/.done ] && [ $i -lt 100 ] && {{ [ ! -e {tmp} ] || {{ [ ! -L {tmp} ] && [ -O {tmp} ]; }}; }}; do sleep 0.1; i=$((i+1)); done"
        );
        // The dir 0700, the file in it made with O_EXCL (`set -C`); `.err` keeps what `cat` said,
        // since adb carries neither its status nor its output back. adbd (API 36) gives `exec-in`'s
        // command a pty: once the host closes it, the shell gets SIGHUP and `cat` reads EIO after
        // the last byte, so its status says nothing and the finish's byte count and digest are the check. HUP
        // is ignored so the shell lives to write `.err`, and `cat` (which inherits it) drains
        // what is buffered.
        // Temp dirs of earlier calls that were never removed (the shell was killed before its
        // trap ran, or the device went away), at least `STALE_MINUTES` old so a call still running
        // in this directory is left alone; as root only those root made, as for the current one.
        let sweep = {
            let stale = mine("\"$d\"");
            let check = if access.is_root() { format!(" && {stale}") } else { String::new() };
            format!(
                "for d in ./.simee-write-[0-9a-f]*; do case \"${{d#./.simee-write-}}\" in *[!0-9a-f]*) continue;; esac; [ \"$d\" != {tmp} ] && [ -d \"$d\" ] && [ ! -L \"$d\" ] \
                 && [ -n \"$(find \"$d\" -maxdepth 0 -mmin +{STALE_MINUTES} 2>/dev/null)\" ]{check} && rm -rf \"$d\"; done 2>/dev/null; :"
            )
        };
        // HUP is ignored from the first command: a pty the host closes right after the last byte
        // must not end the shell before it has made, filled and checked its temp dir.
        let upload = format!(
            "trap '' HUP; {here}; {sweep}; umask 077; mkdir {tmp} || exit 1; {inside}; set -C; {{ umask {:03o}; cat > {tmp}; }} 2> ./.err; : > ./.done",
            !mode & 0o777
        );
        // Whatever the upload or the finish says, the temp dir is removed before the call returns.
        let cleanup = |access: &Access, waits: bool| {
            let wait = if waits { wait.as_str() } else { ":" };
            let _ = self.script(access, &loc, &format!("{here}; {wait}; {inside}; {clean}"));
        };
        if let Err(e) = self.exec_in(&access.wrap(&upload), bytes) {
            cleanup(&access, true);
            return Err(e);
        }
        let len = bytes.len();
        // From here every failure removes the temp dir, and the target changes only by the last
        // step's rename.
        let mut finish = format!(
            "{here}; {wait}; {inside}; trap '{clean} 2>/dev/null' EXIT; \
             e=$(tr '\\n' ' ' < ./.err 2>/dev/null); \
             {{ [ -f {tmp} ] && [ ! -L {tmp} ] && [ -O {tmp} ]; }} || \
             {{ echo \"the temp file simee made is gone or was replaced${{e:+ (the upload said: $e)}}\" >&2; exit 1; }}; \
             n=$(wc -c < {tmp}) || exit 1; [ \"$n\" -eq {len} ] || \
             {{ echo \"the upload failed on the device: wrote $n of {len} bytes${{e:+: $e}}\" >&2; exit 1; }}; {}",
            verify_upload(&tmp, bytes)
        );
        // umask can't give the execute and special bits.
        if mode & !0o666 != 0 {
            finish.push_str(&format!("; chmod {mode:o} {tmp} || exit 1"));
        }
        if let (true, Some(ids)) = (restore, ids) {
            finish.push_str(&format!("; restorecon \"$(pwd -P)\"/{sub} && chown -h {ids} {tmp} || exit 1"));
        }
        // rename(2) through `mv -T` where toybox has it (API 30 on; the probe is in the temp dir,
        // where nothing else can touch it); without it, a directory at the target is refused here.
        finish.push_str(&format!(
            "; [ -d {up} ] && {{ echo 'Is a directory' >&2; exit 1; }}; : > ./.probe; \
             if mv -T ./.probe ./.probed 2>/dev/null; then mv -fT {tmp} {up}; else mv -f {tmp} {up}; fi || exit 1"
        ));
        let done = self.script(&access, &loc, &finish).map(|_| ());
        if done.is_err() {
            // The finish waited already, and removed the dir itself where it got that far.
            cleanup(&access, false);
        }
        done
    }

    /// Removes a file, a symlink (not what it points at) or a directory tree; never the
    /// container itself.
    pub fn remove(&self, path: &str, allow: Allow) -> Result<(), String> {
        let loc = removable(path)?;
        let access = self.access(&loc, allow)?;
        let (dir, name) = (shell_quote(loc.parent()), shell_quote(&format!("./{}", loc.name())));
        let body = format!("{}; {}; {}; rm -rf {name}", guard(&loc, loc.parent()), enter(&dir), exists(&name));
        self.script(&access, &loc, &body).map(|_| ())
    }

    /// The bytes of a file, or of the files in a tree (symlinks not followed); 0 for nothing
    /// there, as iOS's. With an empty `path`, the sum over the app data dirs that can be read.
    pub fn du(&self, path: &str, allow: Allow) -> Result<u64, String> {
        if path.is_empty() {
            let dirs = self.reachable_data_dirs(allow)?;
            return Ok(dirs.iter().filter_map(|(loc, access)| self.du_at(access, loc).ok()).sum());
        }
        let loc = locate(path)?;
        let access = self.access(&loc, allow)?;
        self.du_at(&access, &loc)
    }

    fn du_at(&self, access: &Access, loc: &Location) -> Result<u64, String> {
        let (dir, name) = loc.working_dir();
        let body = format!(
            "{}; [ -e {} ] || exit 0; {}; find {name} -type f -exec stat -c %s {{}} +",
            guard(loc, &loc.path),
            shell_quote(&loc.path),
            enter(&dir)
        );
        self.script(access, loc, &body).map(|out| sum_sizes(&out))
    }

    /// Empties a directory in a container, keeping it (and, in a data dir itself, the system's
    /// `lib`). With [`Allow::pm_clear`], an app's whole data dir is cleared with
    /// `pm clear --user <n>` instead, which also stops the app, wipes its external dir and
    /// resets its runtime permissions; it reaches a release app with no root.
    pub fn clear_container(&self, path: &str, allow: Allow) -> Result<(), String> {
        let loc = clearable(path, allow.pm_clear)?;
        let whole = loc.kind == Kind::Data && loc.is_root();
        let pm_clear = format!("pm clear --user {} {}", loc.user(), loc.package);
        if allow.pm_clear {
            let out = self.shell(&pm_clear, self.deadlines.install)?;
            return if out.lines().any(|l| l.trim() == "Success") { Ok(()) } else { Err(format!("{pm_clear}: {}", last_line(&out))) };
        }
        let access = self.access(&loc, allow).map_err(|why| {
            if whole && why.starts_with("can't reach") {
                format!(
                    "{why}; or `pm_clear: true` clears it with `{pm_clear}`, which also stops the app, wipes its external \
                     dir and resets its runtime permissions"
                )
            } else {
                why
            }
        })?;
        let keep = if whole { "! -name lib " } else { "" };
        let body = format!(
            "{}; [ -d {p} ] || {{ echo 'Not a directory' >&2; exit 1; }}; {}; find . -mindepth 1 -maxdepth 1 {keep}-exec rm -rf {{}} +",
            guard(&loc, &loc.path),
            enter(&shell_quote(&loc.path)),
            p = shell_quote(&loc.path)
        );
        self.script(&access, &loc, &body).map(|_| ())
    }
}

/// The finish step's check that the temp file holds exactly `bytes`: a pty, or anything else
/// between adb and the file, could change bytes without changing their count (a cooked tty's
/// ICRNL turns `\r` into `\n`). The device's `sha256sum` against the host's digest, or, on a
/// toybox without it, POSIX `cksum` against [`posix_cksum`]; a mismatch names both.
fn verify_upload(tmp: &str, bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let sha: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    let crc = posix_cksum(bytes);
    format!(
        "if h=$(sha256sum < {tmp} 2>/dev/null); then h=${{h%% *}}; [ \"$h\" = {sha} ] || \
         {{ echo \"the upload arrived changed: its sha256 on the device is $h, not {sha} as sent\" >&2; exit 1; }}; \
         else c=$(cksum < {tmp}) || exit 1; c=${{c%% *}}; [ \"$c\" = {crc} ] || \
         {{ echo \"the upload arrived changed: its cksum on the device is $c, not {crc} as sent\" >&2; exit 1; }}; fi"
    )
}

/// POSIX `cksum`'s CRC of `bytes`: CRC-32 (polynomial 0x04C11DB7, not reflected) over the bytes
/// and then their length, least significant byte first, complemented.
pub(crate) fn posix_cksum(bytes: &[u8]) -> u32 {
    fn step(mut crc: u32, byte: u8) -> u32 {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
        crc
    }
    let mut crc = bytes.iter().fold(0, |c, b| step(c, *b));
    let mut len = bytes.len() as u64;
    while len != 0 {
        crc = step(crc, (len & 0xff) as u8);
        len >>= 8;
    }
    !crc
}

/// A file's CRC (POSIX `cksum`'s) and size: what changes when its bytes do, read without
/// reading the file back to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sum {
    pub crc: u32,
    pub bytes: u64,
}

/// One `adb shell` kept open in an app's data dir ([`Adb::data_shell`]). Dropping it stops adb,
/// which ends the shell on the device.
pub struct DataShell {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    /// Random, so no file's content (base64, a checksum line) can end a script's output early.
    token: String,
    n: u64,
    /// How long one script may take before the shell is stopped and the call fails.
    limit: Duration,
    /// What the shell printed before it ended, for the error that says so.
    last: String,
    dead: bool,
}

impl Adb {
    /// A shell in `package`'s data dir (user 0's) that stays open: the access [`Adb::access`]
    /// picks (`run-as` for a debuggable app), the container guarded as every call here is, and
    /// the shell's working directory the container, so scripts name paths relative to it.
    pub fn data_shell(&self, package: &str, allow: Allow) -> Result<DataShell, String> {
        let loc = locate(&format!("data/data/{}", package_name(package)?))?;
        let access = self.access(&loc, allow)?;
        // Everything to stdout, so a guard that refuses says why before the shell ends.
        let body = format!("exec 2>&1; {}; {}; exec sh", guard(&loc, &loc.path), enter(&shell_quote(&loc.root)));
        let what = format!("adb -s {} shell", self.serial);
        let mut child = Command::new(self.binary()?)
            .args(["-s", &self.serial, "shell", &access.wrap(&body)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{what}: {e}"))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{what}: no pipes"));
        };
        let (tx, lines) = std::sync::mpsc::channel();
        let reader = std::thread::Builder::new().name("simee-data-shell".into()).spawn(move || {
            let mut out = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match out.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(&line)).into_owned();
                        if tx.send(text).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        if let Err(e) = reader {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{what}: can't read it: {e}"));
        }
        let mut shell =
            DataShell { child, stdin, lines, token: random_hex(), n: 0, limit: self.deadlines.query, last: String::new(), dead: false };
        // The guard passed and the shell answers.
        shell.run("pwd -P").map_err(|e| {
            if e.contains(ESCAPE) { format!("path escapes the container: {}", loc.given) } else { format!("{package}'s data dir: {e}") }
        })?;
        Ok(shell)
    }

    /// Whether a process named `package` runs (`pidof`).
    pub fn app_running(&self, package: &str) -> Result<bool, String> {
        Ok(self.pid(package_name(package)?)?.is_some())
    }
}

impl DataShell {
    /// Runs `script` (one or more lines, which must not `exit`) in the shell, stderr with its
    /// stdout: what it printed, or why it failed (its last line, when it exits non-zero).
    pub fn run(&mut self, script: &str) -> Result<String, String> {
        let (status, out) = self.run_status(script)?;
        if status == 0 { Ok(out) } else { Err(last_line(&out).to_owned()) }
    }

    /// [`DataShell::run`]'s exit status and output, whatever the status.
    fn run_status(&mut self, script: &str) -> Result<(i32, String), String> {
        if self.dead {
            return Err(self.ended());
        }
        self.n += 1;
        let marker = format!("simee-done-{}-{}", self.token, self.n);
        // The empty echo ends output that has no newline of its own, so the marker is a line;
        // one newline is taken off again below.
        let sent = writeln!(self.stdin, "{{ {script}\n}} 2>&1; s=$?; echo; echo \"{marker} $s\"").and_then(|()| self.stdin.flush());
        if sent.is_err() {
            self.dead = true;
            return Err(self.ended());
        }
        let deadline = Instant::now() + self.limit;
        let mut out = String::new();
        loop {
            match self.lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => {
                    if let Some(status) = line.strip_prefix(&marker) {
                        out.pop();
                        return Ok((status.trim().parse().unwrap_or(-1), out));
                    }
                    if !line.trim().is_empty() {
                        self.last.clone_from(&line);
                    }
                    out.push_str(&line);
                    out.push('\n');
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.dead = true;
                    let _ = self.child.kill();
                    return Err(format!("the device's shell didn't answer within {:?}; stopped it", self.limit));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.dead = true;
                    return Err(self.ended());
                }
            }
        }
    }

    fn ended(&self) -> String {
        if self.last.is_empty() {
            "the device's shell ended (did the device stop?)".to_owned()
        } else {
            format!("the device's shell ended: {}", self.last)
        }
    }

    /// The `cksum` of every regular file directly in `dir` (relative to the data dir) whose name
    /// ends with `suffix`, by its path relative to the data dir (`shared_prefs/a.xml`). A dir
    /// that isn't there has none.
    pub fn sums(&mut self, dir: &str, suffix: &str) -> Result<BTreeMap<String, Sum>, String> {
        let script = format!(
            "for f in {}/*{}; do if [ -f \"$f\" ] && [ ! -L \"$f\" ]; then cksum \"$f\"; fi; done; true",
            shell_quote(dir),
            shell_quote(suffix)
        );
        let out = self.run(&script)?;
        Ok(out
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, ' ');
                let crc = fields.next()?.parse().ok()?;
                let bytes = fields.next()?.parse().ok()?;
                Some((fields.next()?.to_owned(), Sum { crc, bytes }))
            })
            .collect())
    }

    /// The bytes of `path` (relative to the data dir), or `None` when it isn't a regular file
    /// (gone, or never there). At most [`MAX_READ`].
    pub fn read(&mut self, path: &str) -> Result<Option<Vec<u8>>, String> {
        let p = shell_quote(path);
        let out = self
            .run(&format!("if [ -f {p} ] && [ ! -L {p} ]; then n=$(wc -c < {p}) || n=x; echo \"F $n\"; base64 < {p}; else echo N; fi"))?;
        let mut lines = out.lines();
        match lines.next().map(str::trim) {
            Some("N") => Ok(None),
            Some(head) if head.starts_with("F ") => {
                let want: usize = head[2..].trim().parse().map_err(|_| format!("{path}: no size in `{head}`"))?;
                if want > MAX_READ {
                    return Err(format!("{path}: {want} bytes, more than a read returns ({} MiB)", MAX_READ >> 20));
                }
                let text: String = lines.flat_map(|l| l.chars()).filter(|c| !c.is_ascii_whitespace()).collect();
                use base64::Engine as _;
                let bytes = base64::engine::general_purpose::STANDARD.decode(text.as_bytes()).map_err(|e| format!("{path}: {e}"))?;
                if bytes.len() == want {
                    Ok(Some(bytes))
                } else {
                    Err(format!("{path}: read {} of its {want} bytes (did it change while it was read?)", bytes.len()))
                }
            }
            _ => Err(format!("{path}: unexpected answer `{}`", last_line(&out))),
        }
    }
}

impl Drop for DataShell {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `stat -c '%u:%g:%a'`'s answer as `uid:gid` and the mode (none when it printed none).
fn owner_of(line: &str) -> (Option<String>, Option<String>) {
    let mut fields = line.split(':');
    let (uid, gid, mode) = (fields.next().unwrap_or(""), fields.next().unwrap_or(""), fields.next().unwrap_or(""));
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if fields.next().is_some() || !number(uid) || !number(gid) {
        return (None, None);
    }
    (Some(format!("{uid}:{gid}")), number(mode).then(|| mode.to_owned()))
}

/// Appended to an `exec-out` command whose output has no length known beforehand: `exec-out` ends
/// with exit code 0 also when adb loses the device halfway (#5894), so only this line, last in the
/// output, says that all of it came. [`whole_output`] checks and removes it.
pub(crate) const END_MARK: &str = "; echo; echo simee-end";

/// The output of a command that ended in [`END_MARK`], without the mark; an error when it is missing.
pub(crate) fn whole_output(mut stdout: Vec<u8>, what: &str) -> Result<Vec<u8>, String> {
    const PRINTED: &[u8] = b"\nsimee-end\n";
    if !stdout.ends_with(PRINTED) {
        return Err(format!("`{what}` ended early, after {} bytes: adb lost its connection to the device. Try again", stdout.len()));
    }
    stdout.truncate(stdout.len() - PRINTED.len());
    Ok(stdout)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::fake::{FakeFiles, Root, fake_files_adb};
    use super::*;
    use crate::Android;
    use crate::testing::{FakeEmulator, fake_emulator};

    #[test]
    fn paths_are_located_in_one_apps_container() {
        let at = |p: &str| locate(p).map(|l| (l.package, l.kind, l.root, l.path));
        let app = "com.example.app".to_owned();
        assert_eq!(
            at("data/data/com.example.app/files/./a.txt"),
            Ok((app.clone(), Kind::Data, "/data/data/com.example.app".into(), "/data/data/com.example.app/files/a.txt".into()))
        );
        assert_eq!(
            at("/data/user/10/com.example.app//files/"),
            Ok((app.clone(), Kind::Data, "/data/user/10/com.example.app".into(), "/data/user/10/com.example.app/files".into()))
        );
        assert_eq!(
            at("sdcard/Android/data/com.example.app/files/x"),
            Ok((
                app.clone(),
                Kind::External,
                "/sdcard/Android/data/com.example.app".into(),
                "/sdcard/Android/data/com.example.app/files/x".into()
            ))
        );
        assert_eq!(
            at("/storage/emulated/0/Android/data/com.example.app").map(|l| (l.1, l.2)),
            Ok((Kind::External, "/storage/emulated/0/Android/data/com.example.app".into()))
        );
        assert_eq!(
            at("data/app/~~Ab==/com.example.app-Cd==/base.apk"),
            Ok((
                app.clone(),
                Kind::Bundle,
                "/data/app/~~Ab==/com.example.app-Cd==".into(),
                "/data/app/~~Ab==/com.example.app-Cd==/base.apk".into()
            ))
        );
        assert_eq!(at("data/app/com.example.app-1/base.apk").map(|l| (l.0, l.2)), Ok((app, "/data/app/com.example.app-1".into())));
        assert!(locate("data/data/com.example.app").expect("root").is_root());
        assert!(!locate("data/data/com.example.app/files").expect("files").is_root());
    }

    #[test]
    fn paths_that_leave_a_container_are_refused_before_anything_runs() {
        for escape in ["data/data/com.example.app/../com.other.app/files", "data/data/com.example.app/files/../../../../etc", "../etc"] {
            assert_eq!(locate(escape), Err(format!("path escapes the container: {escape}")), "{escape}");
        }
        for outside in
            ["/etc/passwd", "data/local/tmp/x", "", "/", "data/data", "data/user/x/com.example.app", "data/app/~~Ab==", "sdcard/DCIM/a.jpg"]
        {
            let err = locate(outside).expect_err(outside);
            assert!(err.starts_with(&format!("path is outside every app container: {outside} ")), "{outside}: {err}");
        }
        // The package is checked, so it is safe in a run-as line.
        assert!(locate("data/data/com.x;reboot/files").is_err());
        assert!(locate("data/data/$(id)/files").is_err());
    }

    struct Fixture {
        root: PathBuf,
        adb: Adb,
        fake: FakeFiles,
        _emulator: FakeEmulator,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A running AVD whose adb is the files fake, with `root`.
    fn fixture(tag: &str, root: Root) -> Fixture {
        let dir = PathBuf::from("/tmp").join(format!("sa-files-{tag}-{}", std::process::id()));
        let image = dir.join("sdk/system-images/android-34/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
        android.running_dir = Some(dir.join("running"));
        android.create("phone", "system-images;android-34;google_apis;arm64-v8a", None).expect("create");
        let fake = fake_files_adb(&android, root);
        let _emulator = fake_emulator(&android, "phone");
        let adb = android.device("phone").expect("device").adb(&android).expect("adb");
        Fixture { root: dir, adb, fake, _emulator }
    }

    const NOTES: &str = "data/data/com.example.app/files/notes.txt";
    const RELEASE: &str = "data/data/com.example.release/files/r.txt";
    /// No opt-ins: what the API does unless a call asks for more.
    const NONE: Allow = Allow { adb_root: false, pm_clear: false, offer_adb_root: true };
    const ADB_ROOT: Allow = Allow { adb_root: true, pm_clear: false, offer_adb_root: true };
    const PM_CLEAR: Allow = Allow { adb_root: false, pm_clear: true, offer_adb_root: true };
    /// A caller with no `root` parameter (the preference methods).
    const NO_ROOT_PARAM: Allow = Allow { adb_root: false, pm_clear: false, offer_adb_root: false };

    #[test]
    fn a_data_shell_answers_many_scripts_over_one_adb_shell() {
        let f = fixture("datashell", Root::None);
        let mut shell = f.adb.data_shell("com.example.app", NONE).expect("shell");
        let sums = shell.sums("shared_prefs", ".xml").expect("sums");
        assert_eq!(sums.keys().collect::<Vec<_>>(), ["shared_prefs/a.xml"]);
        assert_eq!(sums["shared_prefs/a.xml"].bytes, 7);
        assert_eq!(shell.sums("files/datastore", ".preferences_pb").expect("no dir"), BTreeMap::new(), "a missing dir has none");
        assert_eq!(shell.read("shared_prefs/a.xml").expect("read"), Some(b"<map />".to_vec()));
        assert_eq!(shell.read("shared_prefs/gone.xml").expect("gone"), None);
        // Binary bytes, a line with no newline of its own, and a name with a space in it.
        let binary: Vec<u8> = (0..=255u8).chain(*b"no newline").collect();
        std::fs::write(f.fake.on_device("data/user/0/com.example.app/shared_prefs/b c.xml"), &binary).expect("seed");
        assert_eq!(shell.read("shared_prefs/b c.xml").expect("binary"), Some(binary.clone()));
        let after = shell.sums("shared_prefs", ".xml").expect("sums");
        assert_eq!(after["shared_prefs/b c.xml"].bytes, binary.len() as u64);
        assert_eq!(after["shared_prefs/a.xml"], sums["shared_prefs/a.xml"], "an unchanged file keeps its sum");
        std::fs::write(f.fake.on_device("data/user/0/com.example.app/shared_prefs/a.xml"), b"<map/>\n").expect("same size");
        assert_ne!(
            shell.sums("shared_prefs", ".xml").expect("sums")["shared_prefs/a.xml"],
            sums["shared_prefs/a.xml"],
            "new bytes, new sum"
        );
        assert_eq!(shell.run("printf 'x'"), Ok("x".into()));
        assert_eq!(shell.run("echo nope; false"), Err("nope".into()));
        assert_eq!(shell.run("echo still here"), Ok("still here\n".into()), "a failing script leaves the shell open");
        let opened = f.fake.calls().iter().filter(|c| c.starts_with("shell run-as com.example.app sh -c ")).count();
        assert_eq!(opened, 1, "one adb shell for every script: {:?}", f.fake.calls());
        drop(shell);
        assert!(f.adb.app_running("com.example.app").is_ok());
    }

    #[test]
    fn a_data_shell_needs_a_way_in() {
        let f = fixture("datashell-release", Root::None);
        let err = f.adb.data_shell("com.example.release", NONE).err().expect("no way in");
        assert!(err.contains("isn't debuggable"), "{err}");
        let err = f.adb.data_shell("com.example.missing", NONE).err().expect("not installed");
        assert!(err.contains("isn't installed"), "{err}");
        assert!(f.adb.data_shell("com.x;reboot", NONE).is_err(), "a package name is checked before anything runs");
        let rooted = fixture("datashell-su", Root::Su);
        let mut shell = rooted.adb.data_shell("com.example.release", NONE).expect("su");
        assert_eq!(shell.read("files/r.txt").expect("read"), Some(b"release".to_vec()));
    }

    #[test]
    fn a_debuggable_app_is_reached_through_run_as() {
        let f = fixture("runas", Root::None);
        assert_eq!(f.adb.access(&locate(NOTES).expect("loc"), NONE), Ok(Access::RunAs("com.example.app".into())));
        assert_eq!(f.adb.read_file(NOTES, NONE).as_deref(), Ok(&b"hello"[..]));
        let calls = f.fake.calls();
        assert!(calls.iter().all(|c| c != "root" && !c.contains("su 0")), "run-as needs no root: {calls:?}");
        let read = calls.iter().find(|c| c.starts_with("exec-out ")).expect("an exec-out read");
        assert!(read.starts_with("exec-out run-as com.example.app sh -c "), "{read}");
    }

    #[test]
    fn a_release_app_is_reached_as_root() {
        // adbd already root: the commands run as they are.
        let f = fixture("adbd", Root::Adbd);
        assert_eq!(f.adb.access(&locate(RELEASE).expect("loc"), NONE), Ok(Access::Root));
        assert_eq!(f.adb.read_file(RELEASE, NONE).as_deref(), Ok(&b"release"[..]));
        let calls = f.fake.calls();
        assert!(calls.iter().any(|c| c.starts_with("exec-out sh -c ")), "{calls:?}");
        assert!(!calls.contains(&"root".to_owned()), "adbd was root already: {calls:?}");

        // su 0, without restarting adbd.
        let f = fixture("su", Root::Su);
        assert_eq!(f.adb.access(&locate(RELEASE).expect("loc"), NONE), Ok(Access::Su));
        assert_eq!(f.adb.read_file(RELEASE, NONE).as_deref(), Ok(&b"release"[..]));
        assert!(f.fake.calls().iter().any(|c| c.starts_with("exec-out su 0 sh -c ")), "{:?}", f.fake.calls());
        assert!(!f.fake.rooted());

        // adb root, when neither is there yet and the call allows it.
        let f = fixture("adbroot", Root::AdbRoot);
        assert_eq!(f.adb.read_file(RELEASE, ADB_ROOT).as_deref(), Ok(&b"release"[..]));
        let calls = f.fake.calls();
        assert!(f.fake.rooted(), "adb root ran: {calls:?}");
        let root = calls.iter().position(|c| c == "root").expect("adb root");
        assert_eq!(calls[root + 1], "wait-for-device");
    }

    #[test]
    fn an_app_neither_debuggable_nor_rootable_says_why() {
        let f = fixture("neither", Root::None);
        let err = f.adb.read_file(RELEASE, ADB_ROOT).expect_err("no way in");
        assert!(err.starts_with("can't reach com.example.release's files: "), "{err}");
        assert!(err.contains("run-as: package not debuggable: com.example.release"), "{err}");
        assert!(err.contains("adbd cannot run as root in production builds"), "{err}");
        // Without the opt-in, adb root isn't tried, and the error names the opt-in.
        let err = f.adb.read_file(RELEASE, NONE).expect_err("no way in");
        assert!(err.contains("`su 0` isn't there; `root: true` lets simee run `adb root`"), "{err}");
        assert!(err.contains("debuggable build") && err.contains("userdebug"), "says what would work: {err}");
        assert!(f.fake.calls().iter().all(|c| !c.starts_with("exec-out")), "nothing was read: {:?}", f.fake.calls());
        // A caller with no `root` parameter isn't told to pass one: only what works for it.
        let err = f.adb.read_file(RELEASE, NO_ROOT_PARAM).expect_err("no way in");
        assert!(!err.contains("root: true") && !err.contains("adb root"), "{err}");
        assert!(err.contains("adbd isn't root and `su 0` isn't there"), "{err}");
        assert!(err.contains("`run-as`") && err.contains("google_apis,") && err.contains("adbd or `su 0` gives root"), "{err}");
        // An app that isn't installed is said to be so.
        let err = f.adb.ls("data/data/com.example.gone", NONE).expect_err("not installed");
        assert!(err.contains("com.example.gone isn't installed"), "{err}");
    }

    #[test]
    fn escapes_are_refused_lexically_and_through_symlinks() {
        let f = fixture("escape", Root::Adbd);
        for path in ["data/data/com.example.app/../com.example.release/files/r.txt", "/etc/hosts", "data/local/tmp/x"] {
            assert!(f.adb.read_file(path, NONE).is_err(), "{path}");
            assert!(f.adb.write_file(path, b"x", NONE).is_err(), "{path}");
            assert!(f.adb.remove(path, NONE).is_err(), "{path}");
        }
        assert!(f.fake.calls().is_empty(), "refused before adb: {:?}", f.fake.calls());
        // files/out links outside the container.
        let out = "data/data/com.example.app/files/out/secret.txt";
        assert_eq!(f.adb.read_file(out, NONE), Err(format!("path escapes the container: {out}")));
        assert_eq!(
            f.adb.ls("data/data/com.example.app/files/out", NONE),
            Err("path escapes the container: data/data/com.example.app/files/out".into())
        );
        let new = "data/data/com.example.app/files/out/new/planted.txt";
        assert_eq!(f.adb.write_file(new, b"x", NONE), Err(format!("path escapes the container: {new}")));
        assert!(!f.fake.outside.join("new").exists(), "nothing was made outside");
        assert_eq!(f.adb.remove(out, NONE), Err(format!("path escapes the container: {out}")));
        assert!(f.fake.outside.join("secret.txt").exists());
        assert_eq!(
            f.adb.du("data/data/com.example.app/files/out", NONE),
            Err("path escapes the container: data/data/com.example.app/files/out".into())
        );
        // Removing the link itself stays inside: it goes, what it points at stays.
        f.adb.remove("data/data/com.example.app/files/out", NONE).expect("remove the link");
        assert!(f.fake.outside.join("secret.txt").exists());
        // The whole container is never removed.
        assert!(f.adb.remove("data/data/com.example.app", NONE).expect_err("root").starts_with("refusing to remove the whole container"));
    }

    /// Every byte value, CR LF pairs and a NUL run: what a pty or a text read would mangle.
    fn binary() -> Vec<u8> {
        let mut bytes: Vec<u8> = (0..=255).collect();
        bytes.extend(b"\r\n\n\r\0\0\0\x1a\xff");
        bytes
    }

    #[test]
    fn binary_files_round_trip_through_run_as_and_root() {
        for (tag, root, path) in [
            ("binrunas", Root::None, "data/data/com.example.app/files/blob.bin"),
            ("binroot", Root::Adbd, "data/user/0/com.example.release/files/new/dir/blob.bin"),
            ("binext", Root::None, "sdcard/Android/data/com.example.app/files/blob.bin"),
        ] {
            let f = fixture(tag, root);
            f.adb.write_file(path, &binary(), NONE).expect(tag);
            assert_eq!(std::fs::read(f.fake.on_device(path)).expect("on device"), binary(), "{tag}");
            assert_eq!(f.adb.read_file(path, NONE), Ok(binary()), "{tag}");
            let calls = f.fake.calls();
            assert!(calls.iter().any(|c| c.starts_with("exec-in ")), "{tag}: written through exec-in: {calls:?}");
            let leftovers: Vec<_> = std::fs::read_dir(f.fake.on_device(path).parent().expect("dir"))
                .expect("dir")
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(".simee-"))
                .collect();
            assert!(leftovers.is_empty(), "{tag}: the temp file was moved: {leftovers:?}");
        }
    }

    #[test]
    fn a_root_write_keeps_the_files_owner_mode_and_context() {
        let f = fixture("owner", Root::Adbd);
        f.fake.set_owner("10123:10123:660");
        f.adb.write_file(RELEASE, b"changed", NONE).expect("write");
        assert_eq!(std::fs::read(f.fake.on_device(RELEASE)).expect("file"), b"changed");
        let calls = f.fake.calls();
        let made = calls.iter().find(|c| c.starts_with("exec-in ")).expect("exec-in");
        assert!(made.contains("{ umask 117; cat > ./.simee-write-"), "made with its mode, 660: {made}");
        assert!(made.contains("set -C; "), "made with O_EXCL: {made}");
        // The temp file gets its context and owner, never through a symlink, and only then
        // replaces the file, by one rename within its dir (the temp dir is in it).
        let last = calls.last().expect("calls");
        let tmp = last.split("mv -fT ").nth(1).and_then(|r| r.split(' ').next()).expect("mv's source");
        assert!(tmp.starts_with("./.simee-write-"), "{last}");
        let restorecon = last.find(&format!("restorecon \"$(pwd -P)\"/{}", &tmp[2..])).expect("restorecon the temp file");
        let chown = last.find(&format!("chown -h 10123:10123 {tmp}")).expect("chown the temp file to the file's owner");
        let mv = last.find(&format!("mv -fT {tmp} '\\''../r.txt'\\''")).expect("one rename within the dir");
        assert!(restorecon < chown && chown < mv && !last.contains("chmod"), "before the rename: {last}");
        assert_eq!(f.fake.chowns().last().map(|c| c.contains(".simee-write-")), Some(true), "{:?}", f.fake.chowns());

        // A new file gets the container's owner, and the mode an app's own files have.
        f.adb.write_file("data/data/com.example.release/files/fresh.txt", b"new", NONE).expect("new");
        let calls = f.fake.calls();
        assert!(calls.iter().rev().find(|c| c.starts_with("exec-in ")).expect("exec-in").contains("umask 177"), "0600");
        let last = calls.last().expect("calls");
        assert!(last.contains("chown -h 10123:10123 ") && last.contains("restorecon ") && !last.contains("chmod"), "{last}");
        // A mode umask can't give (execute bits) is set with chmod, on the temp file, while it
        // is still root's.
        f.fake.set_owner("10123:10123:770");
        f.adb.write_file(RELEASE, b"x", NONE).expect("770");
        let last = f.fake.calls().pop().expect("calls");
        let chmod = last.find("chmod 770 ./.simee-write-").expect("chmod");
        assert!(chmod < last.find("chown -h").expect("chown") && chmod < last.find("mv -f").expect("mv"), "{last}");

        // Through run-as the app's own uid writes it: owner and context are the app's already.
        let f = fixture("ownerrunas", Root::Adbd);
        f.adb.write_file(NOTES, b"mine", NONE).expect("run-as write");
        let last = f.fake.calls().pop().expect("calls");
        assert!(last.starts_with("shell run-as com.example.app ") && !last.contains("chown") && !last.contains("restorecon"), "{last}");

        // External storage's owner and context are its FUSE daemon's to say, even as root.
        let f = fixture("ownerext", Root::Adbd);
        f.adb.write_file("sdcard/Android/data/com.example.app/x.txt", b"x", NONE).expect("external write");
        let last = f.fake.calls().pop().expect("calls");
        assert!(last.contains("mv -f ") && !last.contains("chown") && !last.contains("restorecon"), "{last}");
        // A container that isn't there (the release app has no external dir) is said to be missing.
        let err = f.adb.write_file("sdcard/Android/data/com.example.release/x.txt", b"x", NONE).expect_err("no external dir");
        assert!(err.contains("no such container"), "{err}");
    }

    #[test]
    fn writes_refuse_directories_and_the_apk() {
        let f = fixture("wrefuse", Root::Adbd);
        let err = f.adb.write_file("data/data/com.example.app/files", b"x", NONE).expect_err("a directory");
        assert!(err.contains("Is a directory"), "{err}");
        let apk = "data/app/~~Ab==/com.example.app-Cd==/base.apk";
        for err in [
            f.adb.write_file(apk, b"x", NONE),
            f.adb.remove(apk, NONE),
            f.adb.clear_container("data/app/~~Ab==/com.example.app-Cd==", NONE),
        ] {
            assert!(err.expect_err("read only").contains("read only"));
        }
        // But it reads, as the shell.
        assert_eq!(f.adb.read_file(apk, NONE).as_deref(), Ok(&b"PK\x03\x04app"[..]));
        assert_eq!(f.adb.du(apk, NONE), Ok(7));
    }

    #[test]
    fn ls_lists_directories_first_with_sizes() {
        let f = fixture("ls", Root::None);
        assert_eq!(
            f.adb.ls("data/data/com.example.app", NONE),
            Ok(vec![
                Entry { name: "cache".into(), dir: true, bytes: 0 },
                Entry { name: "files".into(), dir: true, bytes: 0 },
                Entry { name: "lib".into(), dir: true, bytes: 0 },
                Entry { name: "shared_prefs".into(), dir: true, bytes: 0 },
            ])
        );
        let files = f.adb.ls("/data/user/0/com.example.app/files/", NONE).expect("files");
        assert_eq!(files.iter().map(|e| (e.name.as_str(), e.dir)).collect::<Vec<_>>(), [("notes.txt", false), ("out", false)]);
        assert_eq!(files[0].bytes, 5);
        assert!(f.adb.ls(NOTES, NONE).expect_err("a file").contains("Not a directory"));
        assert!(f.adb.ls("data/data/com.example.app/nope", NONE).expect_err("missing").contains("No such file or directory"));
    }

    #[test]
    fn rm_removes_a_file_or_a_tree() {
        let f = fixture("rm", Root::None);
        f.adb.remove(NOTES, NONE).expect("file");
        assert!(!f.fake.on_device(NOTES).exists());
        f.adb.remove("data/data/com.example.app/shared_prefs", NONE).expect("tree");
        assert!(!f.fake.on_device("data/data/com.example.app/shared_prefs").exists());
        assert!(f.adb.remove(NOTES, NONE).expect_err("gone").contains("No such file or directory"));
    }

    #[test]
    fn du_sums_the_files_in_a_tree() {
        let f = fixture("du", Root::None);
        // notes.txt (5), a.xml (7), c.bin (3), lib/.keep (0); files/out's target isn't counted.
        assert_eq!(f.adb.du("data/data/com.example.app", NONE), Ok(15));
        assert_eq!(f.adb.du(NOTES, NONE), Ok(5));
        assert_eq!(f.adb.du("data/data/com.example.app/missing", NONE), Ok(0), "as iOS's: nothing there is 0 bytes");
        let f = fixture("duroot", Root::Su);
        assert_eq!(f.adb.du("data/data/com.example.release", NONE), Ok(7));
    }

    #[test]
    fn clear_container_empties_it_and_keeps_it() {
        let f = fixture("clear", Root::None);
        f.adb.clear_container("data/data/com.example.app", NONE).expect("clear");
        let left: Vec<String> = std::fs::read_dir(f.fake.on_device("data/data/com.example.app"))
            .expect("still there")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["lib"], "the system's lib dir stays");
        assert!(f.fake.outside.join("secret.txt").exists(), "a symlink's target isn't followed");
        assert!(f.fake.calls().iter().all(|c| !c.contains("pm clear")), "{:?}", f.fake.calls());
        // A directory inside it.
        f.adb.write_file("sdcard/Android/data/com.example.app/files/more.txt", b"m", NONE).expect("write");
        f.adb.clear_container("sdcard/Android/data/com.example.app/files", NONE).expect("external");
        assert_eq!(std::fs::read_dir(f.fake.on_device("sdcard/Android/data/com.example.app/files")).expect("dir").count(), 0);

        // No run-as and no root: the data container is cleared by `pm clear`, when asked for.
        f.adb.clear_container("data/user/0/com.example.release", PM_CLEAR).expect("pm clear");
        assert!(f.fake.calls().contains(&"shell pm clear --user 0 com.example.release".to_owned()), "{:?}", f.fake.calls());
        assert_eq!(std::fs::read_dir(f.fake.on_device("data/user/0/com.example.release")).expect("dir").count(), 0);
        // But not a directory inside it: pm clears only the whole of it.
        let err = f.adb.clear_container("data/user/0/com.example.release/files", NONE).expect_err("no access");
        assert!(err.starts_with("can't reach com.example.release's files") && !err.contains("pm_clear"), "{err}");
        let err = f.adb.clear_container("data/user/0/com.example.release/files", PM_CLEAR).expect_err("not the whole");
        assert!(err.contains("`pm_clear` clears an app's whole data dir"), "{err}");
    }

    #[test]
    fn containers_lists_each_apps_data_and_apk_dirs() {
        let f = fixture("containers", Root::None);
        let app = AppContainers {
            package: "com.example.app".into(),
            data: Some("data/user/0/com.example.app".into()),
            bundle: Some("data/app/~~Ab==/com.example.app-Cd==".into()),
            ..AppContainers::default()
        };
        let release = AppContainers {
            package: "com.example.release".into(),
            data: Some("data/user/0/com.example.release".into()),
            bundle: Some("data/app/~~Ef==/com.example.release-Gh==".into()),
            ..AppContainers::default()
        };
        assert_eq!(f.adb.containers(false, NONE), Ok(vec![app.clone(), release.clone()]));
        assert_eq!(f.fake.calls(), ["shell pm list packages -3 -f"]);
        // Sizes: what each can be reached for (the release app's data can't be, here).
        let sized = f.adb.containers(true, ADB_ROOT).expect("sizes");
        assert_eq!((sized[0].data_bytes, sized[0].bundle_bytes), (Some(15), Some(7)));
        assert_eq!((sized[1].data_bytes, sized[1].bundle_bytes), (None, Some(11)), "unreachable is unknown, not 0 (#4202)");
        let roots = f.fake.calls().iter().filter(|c| *c == "root").count();
        assert_eq!(roots, 1, "root is asked for once per call, not once per app: {:?}", f.fake.calls());
    }

    // Review of #470, finding 1: `pm clear` clears the container's own user, never user 0's.
    #[test]
    fn pm_clear_clears_the_containers_own_user() {
        let f = fixture("pmuser10", Root::None);
        f.adb.clear_container("data/user/10/com.example.release", PM_CLEAR).expect("user 10");
        assert!(f.fake.calls().contains(&"shell pm clear --user 10 com.example.release".to_owned()), "{:?}", f.fake.calls());
        assert_eq!(std::fs::read_dir(f.fake.on_device("data/user/10/com.example.release")).expect("dir").count(), 0);
        assert!(f.fake.on_device(RELEASE).exists(), "user 0's data is untouched");

        let f = fixture("pmuser0", Root::None);
        f.adb.clear_container("data/data/com.example.release", PM_CLEAR).expect("user 0");
        assert!(f.fake.calls().contains(&"shell pm clear --user 0 com.example.release".to_owned()), "{:?}", f.fake.calls());
        assert!(!f.fake.on_device(RELEASE).exists());
        assert!(f.fake.on_device("data/user/10/com.example.release/files/r10.txt").exists(), "user 10's data is untouched");
    }

    // Finding 2: the directories a root write makes are the app's, with its context.
    #[test]
    fn a_root_write_makes_its_parent_dirs_the_apps() {
        let f = fixture("rootdirs", Root::Adbd);
        f.adb.write_file("data/user/0/com.example.release/files/new/dir/blob.bin", b"x", NONE).expect("write");
        let (chowns, labels) = (f.fake.chowns(), f.fake.restorecons());
        for dir in ["data/user/0/com.example.release/files/new", "data/user/0/com.example.release/files/new/dir"] {
            assert!(chowns.contains(&format!("10123:10123 {dir}")), "{dir} is the app's: {chowns:?}");
            assert!(labels.contains(&dir.to_owned()), "{dir} has the app's context: {labels:?}");
        }
        // The dir that was there already keeps its owner: only what the write made is changed.
        assert!(!chowns.iter().any(|c| c.ends_with("com.example.release/files")), "{chowns:?}");
    }

    // Finding 3: a temp file swapped for a symlink is refused, and nothing outside is changed.
    #[test]
    fn a_root_write_never_follows_a_swapped_temp_file() {
        let f = fixture("swap", Root::Adbd);
        let victim = f.fake.outside.join("victim");
        std::fs::write(&victim, b"victim!").expect("victim");
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).expect("mode");
        f.fake.swap_temp_files();
        let err = f.adb.write_file(RELEASE, b"hostile", NONE).expect_err("refused");
        assert!(err.contains("the temp dir simee made is gone or was replaced"), "{err}");
        assert_eq!(std::fs::read(f.fake.on_device(RELEASE)).expect("file"), b"release", "the file is as it was");
        assert_eq!(std::fs::read(&victim).expect("victim"), b"victim!");
        assert_eq!(std::fs::symlink_metadata(&victim).expect("victim").permissions().mode() & 0o777, 0o644, "not chmodded");
        assert!(f.fake.chowns().iter().all(|c| !c.contains("outside")), "nothing outside is chowned: {:?}", f.fake.chowns());
        // What is left is the app's doing: the temp dir it moved aside and the link it put in its
        // place. The temp file in that dir was never reached.
        let dir = f.fake.on_device("data/data/com.example.release/files");
        let left = names(&dir);
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(left[0].starts_with(".simee-write-") && left[1] == format!("{}.moved", left[0]) && left[2] == "r.txt", "{left:?}");
        assert!(std::fs::symlink_metadata(dir.join(&left[0])).expect("link").file_type().is_symlink());
    }

    // Finding 3: the temp file is made with O_EXCL (`set -C`) under a name nobody can guess.
    #[test]
    fn a_write_makes_its_temp_file_exclusively_under_a_random_name() {
        let f = fixture("tmpname", Root::Adbd);
        f.adb.write_file(RELEASE, b"one", NONE).expect("one");
        f.adb.write_file(RELEASE, b"two", NONE).expect("two");
        let names: Vec<String> = f
            .fake
            .calls()
            .iter()
            .filter(|c| c.starts_with("exec-in "))
            .map(|c| {
                assert!(c.contains("set -C"), "made with O_EXCL: {c}");
                let name = c.split("mkdir ./.simee-write-").nth(1).expect("temp name");
                name.chars().take_while(char::is_ascii_hexdigit).collect()
            })
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names.iter().all(|n| n.len() == 32), "128 random bits: {names:?}");
        assert_ne!(names[0], names[1]);
    }

    // Finding 5: a write whose finish fails leaves the file as it was and no temp file.
    #[test]
    fn a_failed_write_leaves_the_file_and_no_temp_file() {
        let f = fixture("chownfails", Root::Adbd);
        f.fake.fail_chown();
        assert!(f.adb.write_file(RELEASE, b"changed", NONE).is_err());
        assert_eq!(std::fs::read(f.fake.on_device(RELEASE)).expect("file"), b"release", "not replaced");
        let left = std::fs::read_dir(f.fake.on_device("data/data/com.example.release/files")).expect("dir").flatten();
        let left: Vec<_> = left.map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["r.txt"], "the temp file is removed");
    }

    // Finding 4: no read restarts adbd unless asked to.
    #[test]
    fn reads_never_restart_adbd_without_consent() {
        let f = fixture("noconsent", Root::AdbRoot);
        let errs = [
            f.adb.read_file(RELEASE, NONE).map(|_| ()),
            f.adb.ls("data/data/com.example.release", NONE).map(|_| ()),
            f.adb.du("data/data/com.example.release", NONE).map(|_| ()),
            f.adb.write_file(RELEASE, b"x", NONE),
            f.adb.remove(RELEASE, NONE),
        ];
        for err in errs {
            let err = err.expect_err("needs consent");
            assert!(err.contains("`root: true`") && err.contains("restarts adbd"), "{err}");
        }
        let sized = f.adb.containers(true, NONE).expect("containers");
        assert_eq!(sized[1].data_bytes, None, "the release app's data can't be sized without consent");
        assert!(!f.fake.rooted() && !f.fake.calls().contains(&"root".to_owned()), "{:?}", f.fake.calls());
    }

    // Finding 6: `pm clear` (it kills the app, resets its permissions and wipes its external dir)
    // runs only when asked for.
    #[test]
    fn clear_container_never_falls_back_to_pm_clear() {
        let f = fixture("nopmclear", Root::None);
        let err = f.adb.clear_container("data/user/0/com.example.release", NONE).expect_err("no way in");
        assert!(err.contains("`pm_clear: true`"), "names the opt-in: {err}");
        assert!(f.fake.calls().iter().all(|c| !c.contains("pm clear")), "{:?}", f.fake.calls());
        assert!(f.fake.on_device(RELEASE).exists());
    }

    // Finding 7: a read is bounded.
    #[test]
    fn a_read_larger_than_the_bound_is_refused_before_it_is_read() {
        let f = fixture("bigread", Root::None);
        let big = "data/data/com.example.app/files/big.bin";
        std::fs::File::create(f.fake.on_device(big)).and_then(|file| file.set_len(129 << 20)).expect("sparse file");
        let err = f.adb.read_file(big, NONE).expect_err("too big");
        assert!(err.contains("128 MiB"), "{err}");
        assert!(f.fake.calls().iter().all(|c| !c.starts_with("exec-out")), "nothing was read: {:?}", f.fake.calls());
    }

    // A pin: quotes, `$()` and newlines in a file name stay literal through both quoting layers.
    #[test]
    fn shell_metacharacters_in_a_file_name_stay_literal() {
        for (tag, root) in [("metarunas", Root::None), ("metaroot", Root::Adbd)] {
            let f = fixture(tag, root);
            let dir = if root == Root::None { "com.example.app" } else { "com.example.release" };
            let path = format!("data/data/{dir}/files/it's $(touch pwned) `touch pwned2`\nx.txt");
            f.adb.write_file(&path, b"odd", NONE).expect(tag);
            assert_eq!(f.adb.read_file(&path, NONE).as_deref(), Ok(&b"odd"[..]), "{tag}");
            f.adb.remove(&path, NONE).expect(tag);
            assert!(!f.fake.on_device(&path).exists(), "{tag}");
            // The fake's shell runs in the test's own directory.
            let cwd = std::env::current_dir().expect("cwd");
            let pwned = std::fs::read_dir(cwd).expect("cwd").flatten().any(|e| e.file_name().to_string_lossy().starts_with("pwned"));
            assert!(!pwned, "{tag}: nothing ran");
        }
    }

    /// The names in a host dir, sorted.
    fn names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    // Review of #470 (second pass), finding 1: a root write's `chmod` never follows a temp file
    // the app swaps after the checks: the temp file is in a dir of root's own, mode 0700.
    #[test]
    fn a_root_write_never_follows_a_temp_file_swapped_after_its_checks() {
        let f = fixture("lateswap", Root::Adbd);
        let victim = f.fake.outside.join("victim");
        std::fs::write(&victim, b"victim!").expect("victim");
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).expect("mode");
        // A mode umask can't give, so chmod runs.
        f.fake.set_owner("10123:10123:770");
        f.fake.late_swap_temp_files();
        let wrote = f.adb.write_file(RELEASE, b"hostile", NONE);
        assert_eq!(std::fs::symlink_metadata(&victim).expect("victim").permissions().mode() & 0o7777, 0o644, "not chmodded");
        assert_eq!(std::fs::read(&victim).expect("victim"), b"victim!");
        assert!(f.fake.chowns().iter().all(|c| !c.contains("outside")), "nothing outside is chowned: {:?}", f.fake.chowns());
        assert_eq!(wrote, Ok(()));
        let target = f.fake.on_device(RELEASE);
        assert!(std::fs::symlink_metadata(&target).expect("file").file_type().is_file());
        assert_eq!(std::fs::read(&target).expect("file"), b"hostile");
        let calls = f.fake.calls();
        let made = calls.iter().find(|c| c.starts_with("exec-in ")).expect("exec-in");
        assert!(made.contains("umask 077; mkdir ./.simee-write-"), "a temp dir of root's own: {made}");
        assert_eq!(names(target.parent().expect("dir")), ["r.txt"], "the temp dir is gone");
    }

    // Review of #470 (third pass), finding 1: the app moves root's temp dir aside and makes a
    // real dir of its own under the same name, so every path check passes. A root write refuses
    // it (not root's, or not 0700), so the app never gets to swap the temp file before `chmod`.
    #[test]
    fn a_root_write_refuses_a_temp_dir_the_app_swapped_for_its_own() {
        let f = fixture("owndir", Root::Adbd);
        let victim = f.fake.outside.join("victim");
        std::fs::write(&victim, b"victim!").expect("victim");
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).expect("mode");
        // A mode umask can't give, so chmod runs.
        f.fake.set_owner("10123:10123:770");
        f.fake.swap_in_own_temp_dir();
        f.fake.late_swap_temp_files();
        let err = f.adb.write_file(RELEASE, b"hostile", NONE).expect_err("refused");
        assert!(err.contains("the temp dir simee made is gone or was replaced"), "{err}");
        assert_eq!(std::fs::symlink_metadata(&victim).expect("victim").permissions().mode() & 0o7777, 0o644, "not chmodded");
        assert_eq!(std::fs::read(&victim).expect("victim"), b"victim!");
        assert_eq!(std::fs::read(f.fake.on_device(RELEASE)).expect("file"), b"release", "the file is as it was");
        // The caller's bytes never went into the app's dir.
        let dir = f.fake.on_device("data/data/com.example.release/files");
        let left = names(&dir);
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(left[0].starts_with(".simee-write-") && left[1] == format!("{}.moved", left[0]), "{left:?}");
        assert_eq!(names(&dir.join(&left[0])), Vec::<String>::new(), "nothing was written into the app's dir");
        // A pin: through run-as the app's own uid made the dir, and the write goes through.
        let f = fixture("owndirrunas", Root::None);
        f.adb.write_file(NOTES, b"mine", NONE).expect("write");
        assert_eq!(std::fs::read(f.fake.on_device(NOTES)).expect("file"), b"mine");
    }

    // Finding 1: a write to a symlink takes the mode of what it points at, never the link's 777.
    #[test]
    fn a_write_through_a_symlink_takes_the_mode_of_what_it_points_at() {
        let f = fixture("linkmode", Root::Adbd);
        let target = f.fake.on_device(RELEASE);
        let other = target.with_file_name("other.txt");
        std::fs::write(&other, b"other").expect("other");
        std::fs::remove_file(&target).expect("rm");
        std::os::unix::fs::symlink("other.txt", &target).expect("link");
        f.adb.write_file(RELEASE, b"x", NONE).expect("write");
        let calls = f.fake.calls();
        let made = calls.iter().find(|c| c.starts_with("exec-in ")).expect("exec-in");
        assert!(made.contains("umask 117"), "660, not the link's 777: {made}");
        assert!(calls.iter().all(|c| !c.contains("chmod 777")), "{calls:?}");
        // The link is replaced; what it pointed at stays as it was.
        assert!(std::fs::symlink_metadata(&target).expect("file").file_type().is_file());
        assert_eq!(std::fs::read(&target).expect("file"), b"x");
        assert_eq!(std::fs::read(&other).expect("other"), b"other");
    }

    // Finding 2: a symlink to a directory swapped in at the target is replaced (`mv -T`), never
    // moved into.
    #[test]
    fn a_write_replaces_a_symlink_swapped_in_at_its_target() {
        let f = fixture("mvswap", Root::Adbd);
        f.fake.swap_target_in_mv();
        f.adb.write_file(RELEASE, b"mine", NONE).expect("write");
        let target = f.fake.on_device(RELEASE);
        assert!(std::fs::symlink_metadata(&target).expect("file").file_type().is_file(), "the link was replaced");
        assert_eq!(std::fs::read(&target).expect("file"), b"mine");
        assert_eq!(names(&f.fake.outside), ["secret.txt"], "nothing was moved outside");
        assert!(f.fake.calls().last().expect("calls").contains("mv -fT "), "{:?}", f.fake.calls());
    }

    // Finding 2: API 29's toybox has no `mv -T`: there a directory (or a symlink to one) at the
    // target is refused just before the move.
    #[test]
    fn without_mv_t_a_write_refuses_a_directory_at_its_target() {
        let f = fixture("mvold", Root::Adbd);
        f.fake.old_toybox();
        f.fake.swap_for_outside_link_after_upload(RELEASE);
        let err = f.adb.write_file(RELEASE, b"mine", NONE).expect_err("refused");
        assert!(err.contains("Is a directory"), "{err}");
        assert_eq!(names(&f.fake.outside), ["secret.txt"], "nothing was moved outside");
        assert_eq!(names(f.fake.on_device(RELEASE).parent().expect("dir")), ["r.txt"], "no temp dir is left");
        // With nothing swapped in it writes, through `mv` without `-T`.
        let f = fixture("mvold2", Root::Adbd);
        f.fake.old_toybox();
        f.adb.write_file(RELEASE, b"mine", NONE).expect("write");
        assert_eq!(std::fs::read(f.fake.on_device(RELEASE)).expect("file"), b"mine");
    }

    // On API 36 `exec-in`'s stdin is a pty: `cat` ends with EIO after the last byte and the shell
    // gets SIGHUP. Every byte landed, so the write goes through, as root and through run-as; a
    // short upload on such a device still fails, with what `cat` said.
    #[test]
    fn writes_through_an_exec_in_whose_stdin_is_a_pty() {
        for (tag, root, path) in [("ptyroot", Root::Adbd, RELEASE), ("ptyrunas", Root::None, NOTES)] {
            let f = fixture(tag, root);
            f.fake.pty_stdin();
            f.adb.write_file(path, b"changed", NONE).unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert_eq!(std::fs::read(f.fake.on_device(path)).expect("file"), b"changed", "{tag}");
            let left = names(f.fake.on_device(path).parent().expect("dir"));
            assert!(left.iter().all(|n| !n.starts_with(".simee-")), "{tag}: no temp dir is left: {left:?}");
        }
        let f = fixture("ptyshort", Root::None);
        f.fake.pty_stdin();
        f.fake.fail_upload();
        let err = f.adb.write_file(NOTES, b"changed", NONE).expect_err("no space");
        // The count as `wc -c` prints it: toybox's bare, the BSD host's padded.
        let count = err.split("wrote ").nth(1).and_then(|r| r.split(" of").next()).map(str::trim);
        assert_eq!(count, Some("0"), "{err}");
        assert!(
            err.starts_with(&format!("{NOTES}: the upload failed on the device: wrote "))
                && err.ends_with(" of 7 bytes: cat: xwrite: No space left on device"),
            "{err}"
        );
        assert_eq!(std::fs::read(f.fake.on_device(NOTES)).expect("file"), b"hello");
    }

    // A transport that changes bytes but not their count (a cooked tty's ICRNL: `\r` to `\n`) is
    // caught by the digest before the rename, through `sha256sum` or, on a toybox without it,
    // `cksum`; the file is left as it was and the error names both digests.
    #[test]
    fn an_upload_changed_on_the_way_is_refused_by_its_digest() {
        let data = b"a\r\nb\r\n";
        for (tag, root, path, old) in
            [("corruptroot", Root::Adbd, RELEASE, &b"release"[..]), ("corruptrunas", Root::None, NOTES, &b"hello"[..])]
        {
            let f = fixture(tag, root);
            f.fake.pty_stdin();
            f.fake.corrupt_upload();
            let err = f.adb.write_file(path, data, NONE).expect_err("changed");
            let (sent, got) = (sha256_hex(data), sha256_hex(b"a\n\nb\n\n"));
            assert_eq!(err, format!("{path}: the upload arrived changed: its sha256 on the device is {got}, not {sent} as sent"), "{tag}");
            assert_eq!(std::fs::read(f.fake.on_device(path)).expect("file"), old, "{tag}: not replaced");
            let left = names(f.fake.on_device(path).parent().expect("dir"));
            assert!(left.iter().all(|n| !n.starts_with(".simee-")), "{tag}: no temp dir is left: {left:?}");
        }
        let f = fixture("corruptcrc", Root::None);
        f.fake.no_sha256sum();
        f.fake.corrupt_upload();
        let err = f.adb.write_file(NOTES, data, NONE).expect_err("changed");
        let (sent, got) = (posix_cksum(data), posix_cksum(b"a\n\nb\n\n"));
        assert_eq!(err, format!("{NOTES}: the upload arrived changed: its cksum on the device is {got}, not {sent} as sent"));
        // Without `sha256sum` an intact upload still goes through, on `cksum`.
        let f = fixture("crcok", Root::None);
        f.fake.no_sha256sum();
        f.adb.write_file(NOTES, data, NONE).expect("write");
        assert_eq!(std::fs::read(f.fake.on_device(NOTES)).expect("file"), data);
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn posix_cksum_matches_cksum() {
        // `printf '' | cksum` and `printf 123456789 | cksum`.
        assert_eq!(posix_cksum(b""), 4_294_967_295);
        assert_eq!(posix_cksum(b"123456789"), 930_766_865);
    }

    // A temp dir an earlier call never removed (its shell was killed) is swept by the next write
    // in that directory once it is old; a fresh one, which may be a call still running, stays, and
    // so does a name that isn't simee's (`.simee-write-` and hex).
    #[test]
    fn a_write_sweeps_stale_temp_dirs_but_not_fresh_ones() {
        let f = fixture("sweep", Root::None);
        let dir = f.fake.on_device(NOTES).parent().expect("dir").to_path_buf();
        for name in [".simee-write-0a1d", ".simee-write-f2e5", ".simee-write-other"] {
            std::fs::create_dir(dir.join(name)).expect("dir");
            std::fs::write(dir.join(name).join("payload"), b"left").expect("payload");
        }
        for name in [".simee-write-0a1d", ".simee-write-other"] {
            let old = std::process::Command::new("touch").args(["-t", "200001010000"]).arg(dir.join(name)).status().expect("touch");
            assert!(old.success());
        }
        f.adb.write_file(NOTES, b"changed", NONE).expect("write");
        assert_eq!(std::fs::read(f.fake.on_device(NOTES)).expect("file"), b"changed");
        let left: Vec<String> = names(&dir).into_iter().filter(|n| n.starts_with(".simee-")).collect();
        assert_eq!(left, [".simee-write-f2e5", ".simee-write-other"], "{left:?}");
    }

    // `adb exec-in` returns once adb has sent the bytes; a slow device shell (run-as with the app
    // running) makes the temp dir after that. The finish waits for the upload instead of finding
    // the dir "gone".
    #[test]
    fn a_write_waits_for_an_upload_that_lands_after_exec_in_returns() {
        for (tag, root, path) in [("lateroot", Root::Adbd, RELEASE), ("laterunas", Root::None, NOTES)] {
            let f = fixture(tag, root);
            f.fake.late_exec_in();
            f.fake.pty_stdin();
            f.adb.write_file(path, b"changed", NONE).unwrap_or_else(|e| panic!("{tag}: {e}"));
            assert_eq!(std::fs::read(f.fake.on_device(path)).expect("file"), b"changed", "{tag}");
            let left = names(f.fake.on_device(path).parent().expect("dir"));
            assert!(left.iter().all(|n| !n.starts_with(".simee-")), "{tag}: no temp dir is left: {left:?}");
        }
    }

    // Finding 5: `adb exec-in` carries no exit status back, so an upload that fails on the
    // device says why from the finish step, not as a short or missing temp file.
    #[test]
    fn a_write_whose_upload_fails_says_why() {
        for (tag, root, path) in [("upfailroot", Root::Adbd, RELEASE), ("upfailrunas", Root::None, NOTES)] {
            let f = fixture(tag, root);
            let before = std::fs::read(f.fake.on_device(path)).expect("file");
            f.fake.fail_upload();
            let err = f.adb.write_file(path, b"changed", NONE).expect_err("no space");
            assert!(err.contains("No space left on device"), "{tag}: {err}");
            assert_eq!(std::fs::read(f.fake.on_device(path)).expect("file"), before, "{tag}: not replaced");
            let left = names(f.fake.on_device(path).parent().expect("dir"));
            assert!(left.iter().all(|n| !n.starts_with(".simee-")), "{tag}: no temp dir is left: {left:?}");
        }
    }

    // Finding 4: what runs after the guard names paths from a dir it entered and checked, so a
    // parent swapped for a symlink after the guard is refused, not followed out of the container.
    #[test]
    fn reads_never_follow_a_dir_swapped_after_the_guard() {
        let files = "data/data/com.example.app/files";
        let escape = |p: &str| format!("path escapes the container: {p}");
        let f = fixture("guardread", Root::None);
        std::fs::write(f.fake.outside.join("notes.txt"), b"stole").expect("same size as notes.txt");
        f.fake.swap_after_guard("exec-out", NOTES, files);
        assert_eq!(f.adb.read_file(NOTES, NONE), Err(escape(NOTES)));
        let f = fixture("guardls", Root::None);
        f.fake.swap_after_guard("shell", files, files);
        assert_eq!(f.adb.ls(files, NONE), Err(escape(files)));
        let f = fixture("guarddu", Root::None);
        std::fs::write(f.fake.outside.join("notes.txt"), b"stole").expect("outside");
        f.fake.swap_after_guard("shell", NOTES, files);
        assert_eq!(f.adb.du(NOTES, NONE), Err(escape(NOTES)));
        // A pin: with nothing swapped, each still answers, the container itself included.
        let f = fixture("guardpin", Root::None);
        assert_eq!(f.adb.read_file(NOTES, NONE).as_deref(), Ok(&b"hello"[..]));
        assert_eq!(f.adb.ls(files, NONE).map(|e| e.len()), Ok(2));
        assert_eq!(f.adb.du(files, NONE), Ok(5));
        assert_eq!(f.adb.du("data/data/com.example.app", NONE), Ok(15));
        assert!(f.adb.read_file("data/data/com.example.app", NONE).expect_err("a dir").contains("Not a file"));
    }

    // Finding 6: a user is a number as Android writes it, so `pm clear --user` gets no `010`.
    #[test]
    fn a_user_with_a_leading_zero_is_refused() {
        for path in ["data/user/010/com.example.release", "storage/emulated/00/Android/data/com.example.app"] {
            assert!(locate(path).expect_err(path).starts_with("path is outside every app container"), "{path}");
        }
        assert!(locate("data/user/0/com.example.app").is_ok() && locate("data/user/10/com.example.app").is_ok());
        let f = fixture("pmuser010", Root::None);
        assert!(f.adb.clear_container("data/user/010/com.example.release", PM_CLEAR).is_err());
        assert!(f.fake.calls().iter().all(|c| !c.contains("pm clear")), "{:?}", f.fake.calls());
    }
}
