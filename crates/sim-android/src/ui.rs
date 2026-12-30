//! `observe` and `watch` (#2104): the whole accessibility hierarchy of a device, every window on
//! every display, from simee's own UiAutomation server (`native/SimeeUi.java`), with no APK
//! installed.
//!
//! The server is Java, and simee carries its dex: `native/SimeeUi.dex`, built by `native/build.sh`, so a
//! host needs no JDK and no SDK build-tools (#6012). [`dex`] writes it to the cache, named by the
//! hash of the source and that dex. Only a checkout whose source differs from the one the dex was built from builds it
//! on this host, with `javac` and the SDK's `d8`. It is pushed to `/data/local/tmp` and runs as the shell
//! user, detached with `setsid` (`CLASSPATH=<dex> app_process /system/bin SimeeUi <version>`), the
//! way scrcpy runs its server. It holds the device's one UiAutomation connection while it runs, so
//! `uiautomator dump`, instrumentation tests and AutoMobile's PointerInstrumentation can't connect
//! until [`Adb::ui_stop`] (or [`UiClient::release`]) lets it go; when another client holds it the
//! server can't start and [`Adb::ui_start`] says so.
//!
//! The host reaches it through simee's own adb client on a device simee's emu runs
//! ([`crate::adb::native::NativeAdb::tunnel`]), else through `adb forward tcp:0 localabstract:simee-ui`
//! ([`Adb::forward_abstract`]).
//! The server speaks the observe/watch wire format v1 (`docs/observe.md`) itself; this client
//! stamps the two envelope fields only the host knows, `device` (the serial) and `captured_ns`
//! (`sim_hostclock::mono_ns()` when the frame arrived), adds `keyboard`, the keyboard's state the
//! frame shows (`sim_a11y::keyboard`; on a diff when it changed), `primary_window`, `a11y_focus` and
//! `foreground_activity` (`wire::Frame::refresh_derived`, the same), and applies diffs with
//! `sim_a11y::wire::Frame`, which checks each window's hash.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sim_a11y::act::{self, Act, Acted, Global};
use sim_a11y::wire::{self, DiffFrame, Frame, FrameReader, Message, ObserveFrame, Request};
use sim_core::ui_events::{self, UiEvent};

use crate::adb::OpError;
use crate::apps::{Adb, failure};
use crate::jdk::{Jdk, Places};

/// The server's Java source.
pub const SOURCE: &str = include_str!("../native/SimeeUi.java");
/// The server's main class (the source has no package).
const CLASS: &str = "SimeeUi";
static EMBEDDED: Embedded = Embedded::new(include_bytes!("../native/SimeeUi.dex"), include_str!("../native/SimeeUi.sha256"));
const DEVICE_TMP: &str = "/data/local/tmp";
/// The running server's log: each start writes its own ([`start_log`]) and the one that serves
/// is moved here.
const LOG: &str = "/data/local/tmp/simee-ui.log";
/// One line per server that ended because system_server restarted (`framework <pid>`), the last
/// [`EXIT_KEEP`] kept: a watch asks about its own server's pid ([`Adb::ui_exited_with_framework`]),
/// so a server another client starts meanwhile doesn't take the answer away (#4524).
const EXIT_FILE: &str = "/data/local/tmp/simee-ui.exit";
/// How many exits [`EXIT_FILE`] keeps (`SimeeUi.EXIT_KEEP`).
const EXIT_KEEP: usize = 8;
/// Written by the server once it serves: `<pid> <version>`.
const PID_FILE: &str = "/data/local/tmp/simee-ui.pid";
/// What a start that never served says: its log's last lines (it holds the server's stdout and
/// stderr), whether the server process still runs, and what to do (`limit` is the budget it had;
/// `stop`: why the wait ended).
fn start_timeout(limit: Duration, log: &str, running: bool, stop: Stop) -> String {
    let tail: Vec<&str> = log.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect();
    let log = if tail.is_empty() { "(empty)".to_owned() } else { tail.join(" | ") };
    let state = if running { "its process was still starting" } else { "its process had exited" };
    let more = if limit >= crate::apps::SOFTWARE_UI_START {
        "the guest runs in software mode (no hardware acceleration), where a start can take minutes while it is busy: \
         run `settle` and observe again, or check the device's CPU with `top`"
    } else {
        "a guest still starting up is slow to run it: wait for `settle` and observe again; in software mode (no KVM) \
         allow two minutes or more after sys.boot_completed"
    };
    let head = match stop {
        Stop::Budget => format!("the UI server didn't start within {limit:?}"),
        Stop::Bound => "the UI server didn't start within the call's own timeout".to_owned(),
        Stop::Exited => "the UI server didn't start".to_owned(),
    };
    format!("{head} ({state}); its log: {log}. {more}")
}

/// Why a start's wait ended without a server.
#[derive(Clone, Copy)]
enum Stop {
    /// The start's own budget ran out.
    Budget,
    /// The caller's [`StartBound`] deadline came first.
    Bound,
    /// The server process exited (or its launches ran out).
    Exited,
}

/// What bounds a UI server start from outside: a caller's own deadline and cancel (`plan_run`'s
/// `waitFor` step, whose `timeout_ms` and cancel must hold while the server starts).
pub struct StartBound {
    /// The start gives up at this instant, whatever its own budget says.
    pub deadline: Instant,
    /// Polled while the start waits: true ends it.
    pub canceled: Box<dyn Fn() -> bool>,
}

thread_local! {
    static START_BOUND: std::cell::RefCell<Option<std::rc::Rc<StartBound>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` with `bound` on every UI server start this thread makes meanwhile.
pub fn with_start_bound<T>(bound: StartBound, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<std::rc::Rc<StartBound>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            START_BOUND.with(|b| *b.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(START_BOUND.with(|b| b.borrow_mut().replace(std::rc::Rc::new(bound))));
    f()
}

/// The bound [`with_start_bound`] set for this thread, if any.
pub fn start_bound() -> Option<std::rc::Rc<StartBound>> {
    START_BOUND.with(|b| b.borrow().clone())
}

thread_local! {
    static ANSWER_BOUND: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with every `observe` this thread makes waiting `limit` for its answer, not
/// [`ANSWER_LIMIT`]. A read that runs out fails like any failed read: the kept connection it ran on
/// is dropped by the caller (`Conns`), so a late answer is never taken for the next read's.
pub fn with_answer_limit<T>(limit: Duration, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ANSWER_BOUND.with(|b| b.set(self.0));
        }
    }
    let _restore = Restore(ANSWER_BOUND.with(|b| b.replace(Some(limit))));
    f()
}

/// How long an `observe` on this thread waits for its answer now: the limit of the enclosing
/// [`with_answer_limit`], else [`ANSWER_LIMIT`].
pub fn answer_limit() -> Duration {
    ANSWER_BOUND.with(std::cell::Cell::get).unwrap_or(ANSWER_LIMIT)
}

/// How long a stopped server gets to exit.
const STOP_LIMIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);
/// How long one `observe` may take, and the base frame of a `watch`.
pub const ANSWER_LIMIT: Duration = Duration::from_secs(15);
/// The lowest API the server runs on (`d8 --min-api`).
const MIN_API: u32 = 29;

/// The server's version: the hash of its source and of simee's own dex, in its dex's name and on its command line, so a device
/// never runs a stale build.
pub fn version() -> String {
    static VERSION: LazyLock<String> = LazyLock::new(|| program_version(SOURCE, &EMBEDDED));
    VERSION.clone()
}

/// The dex's file name, on the host and on the device.
pub fn dex_name() -> String {
    format!("simee-ui-{}.dex", version())
}

/// Where built servers are kept on the host.
pub fn cache_dir() -> PathBuf {
    sim_core::dirs::cache_subdir("ui-server")
}

// ---- Building ------------------------------------------------------------------------------

/// A program's checked-in dex, and the SHA-256 of the source it was built from.
pub(crate) struct Embedded {
    pub dex: &'static [u8],
    /// `native/build.sh`'s record, as `sha256sum` prints it: the source's line, then the dex's.
    pub sums: &'static str,
    current: OnceLock<bool>,
}

impl Embedded {
    pub(crate) const fn new(dex: &'static [u8], sums: &'static str) -> Embedded {
        Embedded { dex, sums, current: OnceLock::new() }
    }

    /// Whether the dex was built from `source` (always the same one for an `Embedded`: asked once).
    pub(crate) fn is_of(&self, source: &str) -> bool {
        *self.current.get_or_init(|| self.sums.split_whitespace().next() == Some(sha256(source.as_bytes()).as_str()))
    }
}

/// A program's version, 16 digits. The dex counts too: one rebuilt from the same source (another D8, other flags)
/// replaces the one a device has.
pub(crate) fn program_version(source: &str, embedded: &Embedded) -> String {
    sha256(&[source.as_bytes(), embedded.dex].concat())[..16].to_owned()
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether the server's checked-in dex is its source's, so this host builds nothing.
pub fn embedded() -> bool {
    EMBEDDED.is_of(SOURCE)
}

/// What a checkout whose source changed builds the server with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    pub jdk: Jdk,
    pub d8: PathBuf,
    /// A platform's `android.jar`, API 34 or later.
    pub android_jar: PathBuf,
}

/// The entries of `dir` ordered by the version in their names (`36.0.0`, `android-37.1`), newest last.
fn by_version(dir: &Path) -> Vec<PathBuf> {
    let key = |p: &PathBuf| -> Vec<u32> {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        name.trim_start_matches(|c: char| !c.is_ascii_digit()).split(['.', '-']).map(|s| s.parse().unwrap_or(0)).collect()
    };
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    entries.sort_by_key(key);
    entries
}

/// The platform API in a `platforms/` entry's name (`android-36`, `android-37.1`).
fn platform_api(dir: &Path) -> Option<u32> {
    dir.file_name()?.to_str()?.strip_prefix("android-")?.split('.').next()?.parse().ok()
}

/// The oldest platform whose `android.jar` has every API the sources name (`ACTION_SCROLL_IN_DIRECTION`).
const MIN_PLATFORM: u32 = 34;

impl Toolchain {
    /// The first JDK that works ([`crate::jdk`]); the newest build-tools' `d8`; the newest platform's `android.jar` from API 34 on. The error names what is missing.
    pub fn find(sdk_root: Option<&Path>) -> Result<Toolchain, String> {
        let jdk = Places::from_env().survey().jdk()?;
        let sdk =
            sdk_root.ok_or("the UI server is built with the Android SDK's d8 and android.jar, and no SDK was found: set ANDROID_HOME")?;
        let d8_name = if cfg!(windows) { "d8.bat" } else { "d8" };
        let d8 =
            by_version(&sdk.join("build-tools")).into_iter().rev().map(|d| d.join(d8_name)).find(|p| p.is_file()).ok_or_else(|| {
                format!(
                    "the UI server is dexed with d8 and {} has none: install them with `emu -provision-package build-tools;36.0.0`",
                    sdk.join("build-tools").display()
                )
            })?;
        let android_jar = by_version(&sdk.join("platforms"))
            .into_iter()
            .rev()
            .filter(|d| platform_api(d).is_some_and(|api| api >= MIN_PLATFORM))
            .map(|d| d.join("android.jar"))
            .find(|p| p.is_file())
            .ok_or_else(|| format!("the UI server compiles against a platform's android.jar (API {MIN_PLATFORM} or later) and {} has none: install one with `emu -provision-package platforms;android-36`", sdk.join("platforms").display()))?;
        Ok(Toolchain { jdk, d8, android_jar })
    }

    /// Compiles `source` (a `SimeeUi.java`) and dexes it into `out_dir/classes.dex`.
    fn build(&self, source: &Path, out_dir: &Path) -> Result<PathBuf, String> {
        let classes = out_dir.join("classes");
        std::fs::create_dir_all(&classes).map_err(|e| format!("{}: {e}", classes.display()))?;
        run(self
            .with_jdk(&self.jdk.javac)
            .args(["-nowarn", "-Xlint:-options", "--release", "8", "-encoding", "UTF-8", "-cp"])
            .arg(&self.android_jar)
            .arg("-d")
            .arg(&classes)
            .arg(source))?;
        let mut files: Vec<PathBuf> = std::fs::read_dir(&classes)
            .map_err(|e| format!("{}: {e}", classes.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "class"))
            .collect();
        files.sort();
        run(self
            .with_jdk(&self.d8)
            .args(["--min-api", &MIN_API.to_string(), "--lib"])
            .arg(&self.android_jar)
            .arg("--output")
            .arg(out_dir)
            .args(&files))?;
        // `d8` is a script around `java`: one that does nothing leaves no dex and exits 0 (#5575).
        let dex = out_dir.join("classes.dex");
        if std::fs::metadata(&dex).is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Ok(dex);
        }
        Err(format!(
            "d8 ({}) exited 0 but wrote no classes.dex; it ran {}: install a working JDK, {} or later, and set JAVA_HOME to it",
            self.d8.display(),
            self.jdk.describe(),
            crate::jdk::OLDEST
        ))
    }

    /// `program`, run with this toolchain's JDK.
    fn with_jdk(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        self.jdk.apply(&mut cmd);
        cmd
    }
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("{cmd:?}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        Err(format!("{cmd:?} failed: {}", text.trim()))
    }
}

/// Builds in this process so far: with the process id, what makes each build's directory unique.
static BUILDS: AtomicU64 = AtomicU64::new(0);

/// Writes the server's dex to the cache, or builds it when its source changed since simee's own was built, and returns its path on the host.
pub fn dex(sdk_root: Option<&Path>) -> Result<PathBuf, String> {
    dex_in(&cache_dir(), sdk_root)
}

fn dex_in(dir: &Path, sdk_root: Option<&Path>) -> Result<PathBuf, String> {
    dex_of(&program(), dir, sdk_root)
}

fn program() -> Program {
    Program { class: CLASS, source: SOURCE, dex: dex_name(), embedded: &EMBEDDED }
}

/// A one-file Java program simee runs on a device through `app_process`: this server, or the
/// settings agent (`crate::settings_agent`).
pub(crate) struct Program {
    /// Its main class (the source has no package).
    pub class: &'static str,
    pub source: &'static str,
    /// Its dex's file name, on the host and on the device.
    pub dex: String,
    pub embedded: &'static Embedded,
}

/// `program`'s dex in `dir`: the checked-in one, written there unless it is already, or, when the source is not the one
/// that was built from, this host's own build. Returns its path on the host.
pub(crate) fn dex_of(program: &Program, dir: &Path, sdk_root: Option<&Path>) -> Result<PathBuf, String> {
    let out = dir.join(&program.dex);
    if program.embedded.is_of(program.source) {
        return write_dex(program.embedded.dex, dir, out);
    }
    if out.is_file() {
        return Ok(out);
    }
    build_program(program, dir, &toolchain(program, sdk_root)?)
}

/// What builds `program` on this host, whose checked-in dex is another source's. The error says so.
pub(crate) fn toolchain(program: &Program, sdk_root: Option<&Path>) -> Result<Toolchain, String> {
    Toolchain::find(sdk_root).map_err(|e| {
        let class = program.class;
        format!("{e}. Or run crates/sim-android/native/build.sh: {class}.java changed since simee's own {class}.dex was built from it")
    })
}

/// Writes `bytes` to `out`, in `dir`, in one rename, so no reader sees a part of them. A file that already holds them is left alone.
fn write_dex(bytes: &[u8], dir: &Path, out: PathBuf) -> Result<PathBuf, String> {
    let there = || std::fs::read(&out).is_ok_and(|b| b == bytes);
    if there() {
        return Ok(out);
    }
    let part = dir.join(format!("dex.{}.{}", std::process::id(), BUILDS.fetch_add(1, Ordering::Relaxed)));
    let written = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&part, bytes)).and_then(|()| std::fs::rename(&part, &out));
    let _ = std::fs::remove_file(&part);
    match written {
        Err(e) if !there() => {
            Err(format!("couldn't write {}: {e}; {} names another cache directory", out.display(), sim_core::dirs::CACHE_ENV))
        }
        _ => Ok(out),
    }
}

/// The UI server's [`build_program`].
#[cfg(test)]
fn build_cached(dir: &Path, tools: &Toolchain) -> Result<PathBuf, String> {
    build_program(&program(), dir, tools)
}

/// Builds `program` into a directory of this build's own and renames the dex into place, so
/// concurrent builds never see each other's files; a build that fails while another put the dex in
/// place returns that one.
pub(crate) fn build_program(program: &Program, dir: &Path, tools: &Toolchain) -> Result<PathBuf, String> {
    let out = dir.join(&program.dex);
    let work = dir.join(format!("build.{}.{}", std::process::id(), BUILDS.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let source = work.join(format!("{}.java", program.class));
    let built = std::fs::write(&source, program.source)
        .map_err(|e| format!("{}: {e}", source.display()))
        .and_then(|()| tools.build(&source, &work))
        .and_then(|dex| std::fs::rename(&dex, &out).map_err(|e| format!("{}: {e}", out.display())));
    let _ = std::fs::remove_dir_all(&work);
    match built {
        Ok(()) => Ok(out),
        Err(_) if out.is_file() => Ok(out),
        Err(e) => Err(e),
    }
}

// ---- Running on the device -------------------------------------------------------------------

/// A server that serves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiServer {
    pub pid: u32,
    /// The guest's API level.
    pub api: u32,
    /// It was already running (this source version), not started now.
    pub reused: bool,
}

/// What one probe of the device said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Probe {
    api: u32,
    /// From the pid file: the pid, the version, and whether that process is a `SimeeUi` server.
    running: Option<(u32, String, bool)>,
    /// A server process runs, serving or still starting.
    starting: bool,
    pushed: bool,
}

/// The probe's shell line: every answer on a line of its own, keyed. `starting`: a server process
/// runs (serving or not yet), matched on its command line from the start, which no shell line
/// (this one included) begins with. A dex of 0 bytes, what a guest that stopped before it wrote the
/// file out has, is not `pushed`.
fn probe_script() -> String {
    format!(
        "echo api $(getprop ro.build.version.sdk); \
         if [ -f {PID_FILE} ]; then read p v < {PID_FILE}; echo pid $p $v; \
         if cat /proc/$p/cmdline 2>/dev/null | tr '\\0' ' ' | grep -q '^app_process[0-9]* /system/bin {CLASS} '; then echo alive; fi; fi; \
         ps -A -o ARGS 2>/dev/null | grep -q '^app_process[0-9]* /system/bin {CLASS} ' && echo starting; \
         [ -s {DEVICE_TMP}/{dex} ] && echo pushed; true",
        dex = dex_name()
    )
}

/// How many times [`stop_wait_script`] looks for the server before it gives up: [`STOP_LIMIT`].
const STOP_POLLS: u32 = (STOP_LIMIT.as_millis() / POLL.as_millis()) as u32;

/// The shell test that `pid`'s command line is the server's own (`app_process /system/bin SimeeUi`
/// from its start), anchored as [`probe_script`]'s `ps` match is: a shell whose command line only
/// mentions `SimeeUi` (a probe, the start line, `grep SimeeUi`) that reuses the pid doesn't match.
///
/// `cat` reads the file, never `tr`: the read of an exiting process's `cmdline` fails, and Android
/// 11's `tr` then spins for good, which held `observe_stop` for its whole limit (#4864).
fn is_server_cmdline(pid: u32) -> String {
    format!("cat /proc/{pid}/cmdline 2>/dev/null | tr '\\0' ' ' | grep -q '^app_process[0-9]* /system/bin {CLASS} '")
}

/// Whether the exit file `text` says the server `pid` left with the framework.
fn exit_names(text: &str, pid: u32) -> bool {
    text.lines().any(|l| l.trim().strip_prefix("framework ").is_some_and(|p| p.trim() == pid.to_string()))
}

/// The guest-side line in [`EXIT_FILE`] that says the server `pid` left with the framework, after
/// the last `EXIT_KEEP - 1` of the lines already there, in one rename, through a temp file of this
/// shell's own (`$$`, not the server's `<pid>`: the two writers never share one).
fn exit_mark_script(pid: u32) -> String {
    format!(
        "{{ tail -n {keep} {EXIT_FILE} 2>/dev/null; echo 'framework {pid}'; }} > {EXIT_FILE}.host$$.new && mv -f {EXIT_FILE}.host$$.new {EXIT_FILE}",
        keep = EXIT_KEEP - 1
    )
}

/// The guest-side kill of `pid`, only while it is the server.
fn kill_script(pid: u32) -> String {
    format!("{} && kill {pid}; true", is_server_cmdline(pid))
}

/// The guest-side wait for the server `pid` to exit: `gone` (and the pid file removed) once no
/// `SimeeUi` process has that pid (the pid file is removed only if it still names it, as another
/// caller's server may have written its own), `alive` after `polls` looks [`POLL`] apart that all found it.
fn stop_wait_script(pid: u32, polls: u32) -> String {
    format!(
        "i=0; while [ -d /proc/{pid} ] && {server}; do \
         i=$((i+1)); if [ $i -ge {polls} ]; then echo alive; exit 0; fi; sleep {poll}; done; \
         if read p v < {PID_FILE} && [ \"$p\" = {pid} ]; then rm -f {PID_FILE}; fi; echo gone",
        server = is_server_cmdline(pid),
        poll = POLL.as_secs_f32()
    )
}

fn parse_probe(out: &str) -> Probe {
    let mut probe = Probe::default();
    let mut pid = None;
    let mut alive = false;
    for line in out.lines() {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("api") => probe.api = words.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            Some("pid") => {
                if let (Some(p), Some(v)) = (words.next().and_then(|p| p.parse::<u32>().ok()), words.next()) {
                    pid = Some((p, v.to_owned()));
                }
            }
            Some("alive") => alive = true,
            Some("starting") => probe.starting = true,
            Some("pushed") => probe.pushed = true,
            _ => {}
        }
    }
    probe.running = pid.map(|(p, v)| (p, v, alive));
    probe
}

/// What the server's log says about its start: `None` while it says nothing yet.
fn parse_start(log: &str) -> Option<Result<(u32, u32), String>> {
    for line in log.lines() {
        if let Some(rest) = line.strip_prefix("simee-ui ready ") {
            let field = |name: &str| rest.split_whitespace().find_map(|w| w.strip_prefix(name)?.parse::<u32>().ok());
            return Some(match (field("pid="), field("api=")) {
                (Some(pid), Some(api)) => Ok((pid, api)),
                _ => Err(format!("the UI server's ready line is malformed: {line}")),
            });
        }
        if let Some(rest) = line.strip_prefix("simee-ui error ") {
            return Some(Err(rest.to_owned()));
        }
    }
    None
}

/// Starts in this process so far: with the process id and the time, what makes each start's log
/// and each push's temporary file its own.
static STARTS: AtomicU64 = AtomicU64::new(0);

/// A name no other start uses, this host's or another's: `<pid>-<n>-<ns>`.
fn unique() -> String {
    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    format!("{}-{}-{ns}", std::process::id(), STARTS.fetch_add(1, Ordering::Relaxed))
}

/// A log for one start: two callers starting at once never read (or remove) each other's.
fn start_log() -> String {
    format!("{DEVICE_TMP}/simee-ui-start-{}.log", unique())
}

/// Start logs and pushed dexes older than a minute: what a start whose host was killed left
/// behind (a start takes at most `Deadlines::ui_start`, a push seconds). Removed before each start.
///
/// Age is the change time (`-cmin`), not the modification time: `adb push` stamps the pushed file
/// with the host file's mtime, so another start's dex that just finished pushing would look stale.
fn cleanup_script() -> String {
    format!(
        "find {DEVICE_TMP} -maxdepth 1 \\( -name 'simee-ui-start-*.log' -o -name '.simee-ui-*.dex.*' \\) -cmin +1 -delete >/dev/null 2>&1; "
    )
}

/// How many times a start launches its server when each one loses the socket to a server that then
/// exits without serving.
const LAUNCHES: u32 = 3;

/// Whether a server's start error is UiAutomation's connect timing out (`connect: UiAutomation
/// didn't connect: TimeoutException`, #4538): system_server answered too slowly (a guest in
/// software mode just after its boot), which is a start still going on, unlike a refusal (`busy`,
/// a `RemoteException`, a `SecurityException`) that another attempt meets again at once.
fn is_connect_timeout(why: &str) -> bool {
    why.starts_with("connect") && why.contains("TimeoutException")
}

/// The shortest time a start with a connect that timed out is launched again in: a launch with
/// less left than this couldn't be told from one that never had a chance.
fn connect_retry_min(limit: Duration) -> Duration {
    (limit / 4).min(Duration::from_secs(10))
}

/// What the server answers a read with when system_server restarted under it (`SimeeUi.java`'s
/// `readError`): it exits right after, so the host starts a new one.
pub const RESTARTED: &str = "(restarted)";

/// Whether `e`, a read's failure, says the server went away under it: it found system_server
/// restarted ([`RESTARTED`]), or it exited (a connection that closed: it ended when the framework
/// restarted, or was stopped). A read changes nothing, so it may be asked again on a new server
/// ([`read_restarting`]); an action may not (`MAY_HAVE_RUN`).
pub fn server_gone(e: &str) -> bool {
    !e.contains(MAY_HAVE_RUN)
        && (e.contains(RESTARTED) || e.contains("closed the connection") || e.contains("couldn't reach the UI server"))
}

/// Whether `e`, a failed start, connect or first read, is what a framework that is still coming up
/// answers (#4524): the server's UiAutomation connect met a system_server that was dying or not
/// there yet (`DeadObjectException`, a connect that timed out), the server said it was told of a
/// restart, a read found no display, or the server went away under the ask ([`server_gone`]). Asked
/// again on a new server a moment later, such a failure passes; a `NullPointerException` counts only
/// at connect time (`registerUiTestAutomationService` finds no accessibility service while
/// system_server's services are absent), not from a read; any other (a busy connection, no
/// d8, a device that is gone) is the start's own and ends it.
pub fn framework_coming_up(e: &str) -> bool {
    !e.contains(MAY_HAVE_RUN)
        && (server_gone(e)
            || e.contains("DeadObjectException")
            || e.contains("DeadSystemException")
            || (e.contains("UiAutomation didn't connect") && e.contains("NullPointerException"))
            || e.contains("no display the windows are on")
            || e.contains("TimeoutException")
            || e.contains("system_server restarted"))
}

/// A read through `connect` (which starts the server when it isn't running), asked once more on a
/// new connection when the server went away under it ([`server_gone`]): a framework restart
/// (`locale`, an `am restart`) leaves the server it killed or retired between two reads, and the
/// second ask starts one on the new system_server (#4524). Any other failure is the read's own.
pub fn read_restarting<C, T>(
    mut connect: impl FnMut() -> Result<C, String>,
    mut read: impl FnMut(&mut C) -> Result<T, String>,
) -> Result<T, String> {
    match connect().and_then(|mut c| read(&mut c)) {
        Err(e) if server_gone(&e) => connect().and_then(|mut c| read(&mut c)),
        other => other,
    }
}

/// Moves a pushed dex into place in one rename, so a server loading it never sees a partial file,
/// then removes the dexes of other source versions (never this version's: another start may be
/// loading it).
fn install_dex_script(pushed: &str) -> String {
    let name = dex_name();
    format!(
        "fsync {pushed} 2>/dev/null; mv -f {pushed} {DEVICE_TMP}/{name} && {{ cd {DEVICE_TMP} && for f in simee-ui-*.dex; do [ \"$f\" = {name} ] || rm -f \"$f\"; done; true; }}"
    )
}

/// Processes in `ps -A -o PID,ARGS` that hold or want UiAutomation: `uiautomator` and instrumentation.
fn holders(ps: &str) -> Vec<String> {
    ps.lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| l.contains("uiautomator") || l.contains("am instrument") || l.contains("instrument "))
        .filter(|l| !l.contains("ps -A"))
        .map(str::to_owned)
        .collect()
}

/// What a reader says when another UiAutomation client holds the connection and the device
/// couldn't be asked which one.
pub const HELD: &str = "another UiAutomation client holds the device's accessibility connection: simee's UI server \
                        (`observe_stop` releases it), a uiautomator or an instrumentation test";

/// The marker between [`holder_script`]'s probe lines and its process table.
const PS_MARK: &str = "--ps--";

/// One shell line that asks who holds UiAutomation (#2114): [`probe_script`]'s answers (the UI
/// server's pid file, and whether that process is the server), then the process table.
fn holder_script() -> String {
    format!("{}; echo {PS_MARK}; ps -A -o PID,ARGS", probe_script())
}

/// Who holds the device's one UiAutomation connection, from [`holder_script`]'s output: simee's
/// UI server first (it holds the connection for as long as it runs), then the `uiautomator` and
/// instrumentation processes running now. `None` when neither is found. Every answer starts with
/// [`HELD`]'s first words, which `sim-api`'s `reader_error` codes `busy`.
pub(crate) fn holder(out: &str) -> Option<String> {
    let (probe, ps) = out.split_once(PS_MARK).unwrap_or((out, ""));
    if let Some((pid, _, true)) = parse_probe(probe).running {
        return Some(format!(
            "another UiAutomation client holds the device's accessibility connection: simee's UI server (pid {pid}, \
             started by `observe` or `watch`); `observe_stop` releases it"
        ));
    }
    let found = holders(ps.trim_start_matches('\n'));
    (!found.is_empty())
        .then(|| format!("another UiAutomation client holds the device's accessibility connection; running now: {}", found.join(", ")))
}

impl Adb {
    /// Starts the UI server unless this version already runs: pushes its dex when needed,
    /// stops a server of another version, and waits for it to serve. When another UiAutomation
    /// client holds the connection the error says so and names the processes that look like one.
    pub fn ui_start(&self, sdk_root: Option<&Path>) -> Result<UiServer, String> {
        self.ui_start_with(&|| dex(sdk_root))
    }

    /// How long a start gets: `Deadlines::ui_start`, or `SOFTWARE_UI_START` when this device's
    /// guest runs without acceleration.
    pub fn ui_start_budget(&self) -> Duration {
        let base = self.deadlines.ui_start;
        if self.software_guest() { base.max(crate::apps::SOFTWARE_UI_START) } else { base }
    }

    /// [`Adb::ui_start`] with the host's dex from `local_dex`, called only when the device lacks it.
    fn ui_start_with(&self, local_dex: &dyn Fn() -> Result<PathBuf, String>) -> Result<UiServer, String> {
        let query = self.deadlines.query;
        let probe = parse_probe(&self.shell(&probe_script(), query)?);
        if probe.api != 0 && probe.api < MIN_API {
            return Err(format!("the UI server needs API {MIN_API} or later; this device is API {}", probe.api));
        }
        let version = version();
        if let Some((pid, running_version, true)) = &probe.running {
            if *running_version == version {
                return Ok(UiServer { pid: *pid, api: probe.api, reused: true });
            }
            self.ui_stop()?;
        }
        if !probe.pushed {
            let local = local_dex()?;
            let pushed = format!("{DEVICE_TMP}/.{}.{}", dex_name(), unique());
            let (ok, text) = self.run(&["push", &local.to_string_lossy(), &pushed], self.deadlines.start)?;
            if !ok {
                let _ = self.shell(&format!("rm -f {pushed}"), query);
                return Err(failure("adb push", &text));
            }
            self.shell(&install_dex_script(&pushed), query)?;
        }
        let limit = self.ui_start_budget();
        let bound = start_bound();
        let fresh = |limit: Duration| {
            let d = Instant::now() + limit;
            bound.as_ref().map_or(d, |b| d.min(b.deadline))
        };
        let mut deadline = fresh(limit);
        // What a start with a connect that timed out (#4538) is bounded by: the one budget, not a
        // fresh one per launch.
        let began = Instant::now();
        let start_deadline = deadline;
        let mut attempts = 0;
        // How often a start with no word yet is checked for a process still running: soon enough
        // that a server that died is noticed in seconds, not after the whole budget.
        let check_every = (limit / 4).min(Duration::from_secs(2));
        let mut launches = 0;
        let mut connect_retry = false;
        'launch: loop {
            // A launch after a connect that timed out doesn't count against `LAUNCHES`: it is
            // bounded by the budget instead.
            if !std::mem::take(&mut connect_retry) {
                launches += 1;
            }
            attempts += 1;
            // Detached: its own session, every stream to this start's log, so adb's shell returns
            // at once. What killed starts left behind goes first.
            let log = start_log();
            let start = format!(
                "{}CLASSPATH={DEVICE_TMP}/{dex} setsid app_process /system/bin {CLASS} {version} </dev/null >{log} 2>&1 &",
                cleanup_script(),
                dex = dex_name()
            );
            // `$!` is the launched process: the server's own, to tell it from any other that runs.
            let launched = self.shell(&format!("{start} echo $!"), query)?.trim().lines().last().and_then(|l| l.trim().parse::<u32>().ok());
            let mut next_check = Instant::now() + check_every;
            let mut gone_seen = false;
            loop {
                let text = match self.shell(&format!("cat {log} 2>/dev/null; true"), query) {
                    Ok(text) => text,
                    // One adb error doesn't end a start that would have succeeded: ask again until
                    // the deadline or a cancel, then say what adb said last.
                    Err(e) => {
                        if bound.as_ref().is_some_and(|b| (b.canceled)()) {
                            return Err(self.cancel_start(launched, &log, query));
                        }
                        if Instant::now() >= deadline {
                            let _ = self.shell(&format!("rm -f {log}"), query);
                            return Err(format!("the UI server couldn't start: reading its log failed until the deadline: {e}"));
                        }
                        std::thread::sleep(POLL);
                        continue;
                    }
                };
                let outcome = match parse_start(&text) {
                    Some(Ok((pid, api))) => {
                        let _ = self.shell(&format!("mv -f {log} {LOG}"), query);
                        return Ok(UiServer { pid, api, reused: false });
                    }
                    // Another start holds the socket: its server is the one to use, unless it
                    // exits without serving (another UiAutomation client, say): then start again,
                    // and this start's own server says why.
                    Some(Err(why)) if why.starts_with("socket") => {
                        let other = self.await_other_start(&version, deadline, &why);
                        let _ = self.shell(&format!("rm -f {log}"), query);
                        match other {
                            Ok(None) if launches < LAUNCHES => continue 'launch,
                            Ok(None) => Err(format!("the UI server couldn't start: {why}, and that server exited without serving")),
                            Ok(Some(server)) => Ok(server),
                            Err(e) => Err(e),
                        }
                    }
                    // UiAutomation didn't connect in time: system_server is busy (a first boot in
                    // software mode), not refusing. Launched again while the budget lasts, unless
                    // a holder of the connection is found: that is a conflict, and it says so now.
                    Some(Err(why)) if is_connect_timeout(&why) => {
                        let _ = self.shell(&format!("rm -f {log}"), query);
                        if let Some(holder) = self.uiautomation_holder() {
                            return Err(format!("the UI server couldn't start: {holder}"));
                        }
                        let now = Instant::now();
                        if bound.as_ref().is_some_and(|b| (b.canceled)()) {
                            return Err(self.cancel_start(launched, &log, query));
                        }
                        if now + connect_retry_min(limit) < start_deadline {
                            deadline = start_deadline;
                            connect_retry = true;
                            continue 'launch;
                        }
                        Err(format!(
                            "the UI server couldn't start: {why}; system_server was still busy: tried {attempts} time{} over {}s (a start has {limit:?}). {}",
                            if attempts == 1 { "" } else { "s" },
                            began.elapsed().as_secs(),
                            "run `settle`, or wait for the guest's CPU to quiet, and observe again"
                        ))
                    }
                    Some(Err(why)) => {
                        let _ = self.shell(&format!("rm -f {log}"), query);
                        Err(self.start_refusal(&why))
                    }
                    None => {
                        let now = Instant::now();
                        if bound.as_ref().is_some_and(|b| (b.canceled)()) {
                            return Err(self.cancel_start(launched, &log, query));
                        }
                        if now < next_check && now < deadline {
                            std::thread::sleep(POLL);
                            continue;
                        }
                        next_check = now + check_every;
                        // Whether the server this start launched runs: `None` when the device
                        // can't say right now (an adb error): not a death, ask again.
                        let alive = self.launched_alive(launched, query);
                        let out_of_time = now >= deadline;
                        if alive != Some(false) {
                            gone_seen = false;
                            if alive == Some(true) && !out_of_time {
                                // Slow, not dead: the budget is for this.
                                continue;
                            }
                            if alive.is_none() && !out_of_time {
                                continue;
                            }
                        } else if !gone_seen && !out_of_time {
                            // Confirmed by a second look: right after the launch the shell may not
                            // have become the server yet.
                            gone_seen = true;
                            next_check = now + Duration::from_millis(200).min(check_every);
                            continue;
                        }
                        let starting = alive != Some(false);
                        let _ = self.shell(&format!("rm -f {log}"), query);
                        let past_bound = bound.as_ref().is_some_and(|b| now >= b.deadline);
                        if !starting && text.trim().is_empty() && launches < LAUNCHES && !past_bound {
                            // Gone without a word (killed, or the guest restarted it away): it
                            // costs seconds to find out, so launch it again with a fresh budget,
                            // unless the caller's own time is up.
                            deadline = fresh(limit);
                            continue 'launch;
                        }
                        // Exited with its output (it says why), still starting at the limit, or
                        // out of launches.
                        let stop = match (starting, now >= deadline) {
                            (false, _) => Stop::Exited,
                            (true, _) if past_bound => Stop::Bound,
                            _ => Stop::Budget,
                        };
                        Err(start_timeout(limit, &text, starting, stop))
                    }
                };
                return outcome;
            }
        }
    }

    /// Ends a start that was canceled after it launched its server: stops that process by the pid
    /// its launch line printed (only if it is a `SimeeUi` server, never by name) and removes the
    /// log, so a canceled start leaves nothing that comes up later and holds UiAutomation.
    fn cancel_start(&self, launched: Option<u32>, log: &str, query: Duration) -> String {
        let kill = launched.map(kill_script).unwrap_or_default();
        let _ = self.shell(&format!("{kill}\nrm -f {log}"), query);
        "canceled while the UI server was starting".into()
    }

    /// Whether the server process this start launched (`pid`, from the start line's `$!`) runs:
    /// `None` when the device can't say now (an adb error, or no pid to ask about and a probe that
    /// fails). Without a pid, any server process counts.
    fn launched_alive(&self, pid: Option<u32>, query: Duration) -> Option<bool> {
        match pid {
            Some(pid) => {
                self.shell(&format!("{} && echo alive; true", is_server_cmdline(pid)), query).ok().map(|out| out.contains("alive"))
            }
            None => self.shell(&probe_script(), query).ok().map(|out| parse_probe(&out).starting),
        }
    }

    /// The server another caller started (it won the socket) once it serves: probed until its pid
    /// file names a live server of this version (`Some`), no server process runs any more (`None`:
    /// it exited without serving), or `deadline`. One adb error doesn't end the wait: the probe is
    /// asked again after a pause until the deadline or a cancel, and the last error is named.
    fn await_other_start(&self, version: &str, deadline: Instant, why: &str) -> Result<Option<UiServer>, String> {
        let bound = start_bound();
        loop {
            let canceled = || bound.as_ref().is_some_and(|b| (b.canceled)());
            let out = match self.shell(&probe_script(), self.deadlines.query) {
                Ok(out) => out,
                Err(e) => {
                    if canceled() {
                        return Err("canceled while the UI server was starting".into());
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "the UI server couldn't start: {why}; probing for the server that holds it failed until the deadline: {e}"
                        ));
                    }
                    std::thread::sleep(POLL);
                    continue;
                }
            };
            let probe = parse_probe(&out);
            match probe.running {
                Some((pid, v, true)) if v == version => return Ok(Some(UiServer { pid, api: probe.api, reused: true })),
                Some((pid, v, true)) => {
                    return Err(format!("the UI server couldn't start: a server of another version ({v}, pid {pid}) holds its socket"));
                }
                _ if !probe.starting => return Ok(None),
                _ if canceled() => return Err("canceled while the UI server was starting".into()),
                _ if Instant::now() >= deadline => return Err(format!("the UI server couldn't start: {why}")),
                _ => std::thread::sleep(POLL),
            }
        }
    }

    /// Why a start was refused. A refusal to connect UiAutomation asks the device who holds the
    /// connection (#2114): API 36's refusal is a bare `RemoteException` that the server can't tell
    /// from another failure, so a holder found here makes it `busy`, named.
    fn start_refusal(&self, why: &str) -> String {
        if !why.starts_with("busy") && !why.starts_with("connect") {
            return format!("the UI server couldn't start: {why}");
        }
        match self.uiautomation_holder() {
            Some(holder) => format!("the UI server couldn't start: {holder}"),
            None => format!("the UI server couldn't start: {}", why.trim_start_matches("busy: ")),
        }
    }

    /// Who holds the device's UiAutomation connection now (#2114), in one adb call: simee's UI
    /// server, or the `uiautomator` and instrumentation processes running. `None` when the device
    /// shows neither or couldn't be asked.
    pub fn uiautomation_holder(&self) -> Option<String> {
        holder(&self.shell(&holder_script(), self.deadlines.query).ok()?)
    }

    /// Whether the UI server `pid` ended because system_server restarted under it (#4524), or was
    /// stopped for a restart ([`Adb::ui_stop_for_restart`]): a watch on it whose connection closed
    /// then follows it to its replacement, where one that closed at another client's `observe_stop`
    /// ends. It names the server, so another server's start or exit doesn't change the answer.
    pub fn ui_exited_with_framework(&self, pid: u32) -> bool {
        self.shell(&format!("cat {EXIT_FILE} 2>/dev/null; true"), self.deadlines.query).is_ok_and(|out| exit_names(&out, pid))
    }

    /// [`Adb::ui_stop`] for a framework restart that was just issued: the server is marked as
    /// leaving with the framework first, which is what a watch on it follows to the server that
    /// replaces it, and a server that didn't notice the restart is gone before anything reads
    /// through it (#4524). `true` when one was running.
    pub fn ui_stop_for_restart(&self) -> Result<bool, String> {
        let query = self.deadlines.query;
        if let Some((pid, _, true)) = parse_probe(&self.shell(&probe_script(), query)?).running {
            // A mark that couldn't be written only costs a watch the way to follow the server to
            // its replacement: the stop goes ahead, as the framework restart is under way.
            let _ = self.shell(&exit_mark_script(pid), query);
        }
        self.ui_stop()
    }

    /// Whether a UI server serves now (`ui_stop` would stop one), without starting or touching it.
    pub fn ui_running(&self) -> Result<bool, String> {
        self.ui_running_api().map(|api| api.is_some())
    }

    /// [`Adb::ui_running`] with the device's API level: `Some(api)` when the server runs (`api` 0
    /// when the device didn't say), `None` when it doesn't.
    pub fn ui_running_api(&self) -> Result<Option<u32>, String> {
        Ok(self.ui_running_server()?.map(|(api, _)| api))
    }

    /// [`Adb::ui_running_api`] with the running server's source version ([`version`]), which differs
    /// from this build's when another simee started it.
    pub fn ui_running_server(&self) -> Result<Option<(u32, String)>, String> {
        let probe = parse_probe(&self.shell(&probe_script(), self.deadlines.query)?);
        Ok(match probe.running {
            Some((_, v, true)) => Some((probe.api, v)),
            _ => None,
        })
    }

    /// Stops the UI server if one runs: asks it to release UiAutomation and exit, and kills it when it
    /// doesn't answer (only the process the pid file names, and only if it is a `SimeeUi` server).
    /// `true` when one was running.
    pub fn ui_stop(&self) -> Result<bool, String> {
        let query = self.deadlines.query;
        let probe = parse_probe(&self.shell(&probe_script(), query)?);
        let Some((pid, _, true)) = probe.running else {
            let _ = self.shell(&format!("rm -f {PID_FILE}"), query);
            return Ok(false);
        };
        let released = self.ui_connect().and_then(|mut c| c.release()).is_ok();
        if !released {
            self.shell(&kill_script(pid), query)?;
        }
        // The guest waits for the exit, so a loaded host spawns one adb call, not one per poll; a
        // call the host was too loaded to finish is asked again until `deadline` (#2104).
        let script = stop_wait_script(pid, STOP_POLLS);
        let deadline = Instant::now() + STOP_LIMIT + query * 2;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.shell(&script, left.min(STOP_LIMIT + query)) {
                Ok(out) if out.contains("gone") => return Ok(true),
                Ok(_) => return Err(format!("the UI server (pid {pid}) didn't exit within {STOP_LIMIT:?}")),
                Err(e) if Instant::now() >= deadline => {
                    return Err(format!("couldn't tell whether the UI server (pid {pid}) exited: {e}"));
                }
                Err(_) => std::thread::sleep(POLL),
            }
        }
    }

    /// Connects to a running UI server: over simee's own adb client where the device has one, else
    /// through a fresh `adb forward`, removed when the client drops.
    pub fn ui_connect(&self) -> Result<UiClient, String> {
        if let Some(native) = &self.native {
            match native.tunnel(&format!("localabstract:{}", wire::SOCKET), self.deadlines.query) {
                Ok(Some(stream)) => {
                    let mut client = UiClient::new(stream)?;
                    client.device = self.serial.clone();
                    return Ok(client);
                }
                // What a forward answers for a socket nobody listens on: a connection that closes.
                Ok(None) => return Err(NOT_LISTENING.into()),
                Err(OpError::NotRun(_)) if native.fallback => {}
                Err(e) => return Err(e.message()),
            }
        }
        let port = self.forward_abstract(wire::SOCKET)?;
        match TcpStream::connect((Ipv4Addr::LOCALHOST, port)) {
            Ok(stream) => {
                let mut client = UiClient::new(stream)?;
                client.forward = Some((self.clone(), port));
                client.device = self.serial.clone();
                Ok(client)
            }
            Err(e) => {
                let _ = self.remove_forward(port);
                Err(format!("couldn't reach the UI server through adb's port {port}: {e}"))
            }
        }
    }

    /// One observe frame of every window, starting the server first when it isn't running, and
    /// again when it went away under the read ([`read_restarting`]).
    pub fn observe(&self, sdk_root: Option<&Path>) -> Result<ObserveFrame, String> {
        read_restarting(
            || {
                self.ui_start(sdk_root)?;
                self.ui_connect()
            },
            UiClient::observe,
        )
    }

    /// A watch on every window, starting the server first when it isn't running.
    pub fn watch(&self, sdk_root: Option<&Path>) -> Result<Watch, String> {
        self.ui_start(sdk_root)?;
        self.ui_connect()?.watch()
    }
}

// ---- The client ------------------------------------------------------------------------------

/// How an action's error starts when the action was never written: the `ping` that checks the
/// connection first failed (a kept connection whose server went away), so nothing was performed
/// and it may be sent again on a new connection. Every failure after the action is written is
/// ambiguous and starts with [`MAY_HAVE_RUN`] instead.
pub const NOT_SENT: &str = "not sent";

/// How an action's error starts when the connection failed after the action was written (a close,
/// a write or read error, no answer in time): the server may have performed it, so it is never
/// sent again; observe the screen before deciding to.
pub const MAY_HAVE_RUN: &str = "the action may or may not have run";

/// The UI server's socket has no listener, or the server closed the connection.
const NOT_LISTENING: &str = "the UI server closed the connection (is it running? `ui_start` starts it)";

/// One connection to the UI server. Use it either for `observe` calls or for one `watch`.
#[derive(Debug)]
pub struct UiClient {
    stream: TcpStream,
    reader: FrameReader,
    /// The forward this client goes through, removed on drop.
    forward: Option<(Adb, u16)>,
    /// The device as simee names it (its serial): each observe frame's `device`.
    pub device: String,
}

impl UiClient {
    /// A client on a stream that reaches the server (adb's forward, or a test's).
    pub fn new(stream: TcpStream) -> Result<UiClient, String> {
        let _ = stream.set_nodelay(true);
        Ok(UiClient { stream, reader: FrameReader::new(), forward: None, device: String::new() })
    }

    /// The fields only the host knows: when the frame arrived, and (on an observe frame) the device.
    fn stamp(&self, message: Message) -> Message {
        let now = sim_hostclock::mono_ns();
        match message {
            Message::Observe(mut v) => {
                let keyboard = json!(sim_a11y::keyboard::of_frame(&v));
                if let Some(o) = v.as_object_mut() {
                    o.insert("captured_ns".into(), json!(now));
                    o.insert("device".into(), json!(self.device));
                    o.insert("keyboard".into(), keyboard);
                }
                // The primary window, the accessibility focus and the foreground activity are the
                // host's too, from the windows and the reader's last window-state event. A frame
                // that doesn't build is left as it came: the receiver refuses it with a reason.
                let _ = wire::derive_into(&mut v);
                Message::Observe(v)
            }
            Message::Diff(mut d) => {
                d.captured_ns = now;
                Message::Diff(d)
            }
            other => other,
        }
    }

    fn send(&mut self, request: Request) -> Result<(), String> {
        self.stream.write_all(&request.frame()).map_err(|e| format!("couldn't send `{}` to the UI server: {e}", request.op()))
    }

    /// The next message, or `None` when `deadline` passes first.
    fn recv(&mut self, deadline: Instant) -> Result<Option<Message>, String> {
        let mut buf = [0u8; 64 * 1024];
        loop {
            if let Some(body) = self.reader.next_frame()? {
                return Message::parse(&body).map(|m| Some(self.stamp(m)));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.stream.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
            match self.stream.read(&mut buf) {
                Ok(0) => return Err(NOT_LISTENING.to_owned()),
                Ok(n) => self.reader.push(&buf[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("reading from the UI server: {e}")),
            }
        }
    }

    /// The next message by `deadline` (`limit` after the request went out), or why not.
    fn expect(&mut self, what: &str, deadline: Instant, limit: Duration) -> Result<Message, String> {
        match self.recv(deadline)? {
            Some(Message::Error { code, msg }) => Err(format!("the UI server refused `{what}` ({code}): {msg}")),
            Some(m) => Ok(m),
            None => Err(format!("the UI server didn't answer `{what}` within {limit:?}")),
        }
    }

    /// Every window with its node tree, now: the observe frame as it arrived (stamped), every
    /// field the server sent kept.
    pub fn observe_value(&mut self) -> Result<Value, String> {
        self.send(Request::Observe)?;
        // The limit in force is the thread's `with_answer_limit`, else `ANSWER_LIMIT`: the error names it.
        let limit = answer_limit();
        let deadline = Instant::now() + limit;
        loop {
            match self.expect("observe", deadline, limit)? {
                Message::Observe(v) => return Ok(v),
                // A diff or an event from an earlier watch on this connection: not the answer.
                Message::Diff(_) | Message::Event(_) | Message::Pong { .. } | Message::Unwatched => {}
                other => return Err(format!("the UI server answered `observe` with {other:?}")),
            }
        }
    }

    /// Every window with its node tree, now, as the typed observe frame.
    pub fn observe(&mut self) -> Result<ObserveFrame, String> {
        ObserveFrame::from_value(&self.observe_value()?)
    }

    /// The guest's uptime in ms, from a round trip.
    pub fn ping(&mut self) -> Result<u64, String> {
        self.send(Request::Ping)?;
        let deadline = Instant::now() + ANSWER_LIMIT;
        loop {
            if let Message::Pong { up } = self.expect("ping", deadline, ANSWER_LIMIT)? {
                return Ok(up);
            }
        }
    }

    /// Whether the frame `epoch`/`seq` is still the screen (#4470): the reader's own, and no content
    /// change seen since its read began. Nothing is performed on the device, so a connection that
    /// failed is the caller's to retry on a new one.
    pub fn frame_current(&mut self, epoch: &str, seq: u64) -> Result<wire::FrameAnswer, String> {
        let frame = wire::frame_request(epoch, seq)?;
        self.stream.write_all(&frame).map_err(|e| format!("couldn't send `frame` to the UI server: {e}"))?;
        let deadline = Instant::now() + ANSWER_LIMIT;
        loop {
            match self.expect("frame", deadline, ANSWER_LIMIT)? {
                Message::Frame(answer) => return Ok(answer),
                // A diff or an event from an earlier watch on this connection: not the answer.
                Message::Diff(_) | Message::Event(_) | Message::Pong { .. } | Message::Unwatched => {}
                other => return Err(format!("the UI server answered `frame` with {other:?}")),
            }
        }
    }

    /// Starts watching: the screen now, then [`Watch::next`] for each change. The first frame's
    /// hashes are checked: a server whose hashes this client can't reproduce can't be watched.
    pub fn watch(mut self) -> Result<Watch, String> {
        self.send(Request::Watch)?;
        let deadline = Instant::now() + ANSWER_LIMIT;
        loop {
            match self.expect("watch", deadline, ANSWER_LIMIT)? {
                Message::Observe(v) => {
                    let frame = whole(&v)?;
                    return Ok(Watch { frame, client: self, resyncing: false, after_resync: false });
                }
                Message::Diff(_) | Message::Event(_) | Message::Pong { .. } | Message::Unwatched => {}
                other => return Err(format!("the UI server answered `watch` with {other:?}")),
            }
        }
    }

    /// Runs an accessibility action on one node (#2115). A key the window no longer holds is the
    /// server's `stale` refusal (`... (stale): ...`), and nothing was performed.
    pub fn act(&mut self, act: &Act) -> Result<Acted, String> {
        self.request_action("act", &act.request())
    }

    /// Runs a global action (back, home, recents...) (#2115).
    pub fn global(&mut self, global: &Global) -> Result<Acted, String> {
        self.request_action("global", &global.request())
    }

    /// Sends an action request and waits for its `acted` answer. A `ping` goes first, so a
    /// connection whose server went away fails before the action is written ([`NOT_SENT`]: may be
    /// sent again on a new connection). Once the action is written, any failure, a close included,
    /// starts with [`MAY_HAVE_RUN`] and is never retried: the server can close after it has acted
    /// (another client's `observe_stop`, a restart, a crash before its answer).
    fn request_action(&mut self, what: &str, request: &Value) -> Result<Acted, String> {
        let body = request.to_string();
        if body.len() > act::MAX_REQUEST {
            return Err(format!("`{what}` is {} bytes; the UI server reads requests of at most {}", body.len(), act::MAX_REQUEST));
        }
        let frame = wire::encode_frame(body.as_bytes())?;
        self.ping().map_err(|e| format!("{NOT_SENT}: checking the connection before `{what}`: {e}"))?;
        let ambiguous =
            |e: String| format!("{MAY_HAVE_RUN}: the connection failed after `{what}` was sent ({e}); observe before sending it again");
        self.stream.write_all(&frame).map_err(|e| ambiguous(format!("couldn't finish sending it: {e}")))?;
        let deadline = Instant::now() + ANSWER_LIMIT;
        loop {
            match self.recv(deadline) {
                Ok(Some(Message::Acted(a))) => return Ok(a),
                Ok(Some(Message::Error { code, msg })) => return Err(format!("the UI server refused `{what}` ({code}): {msg}")),
                Ok(Some(_)) => {}
                Ok(None) => return Err(ambiguous(format!("no answer within {ANSWER_LIMIT:?}"))),
                Err(e) => return Err(ambiguous(e)),
            }
        }
    }

    /// Asks the server to release UiAutomation and exit.
    pub fn release(&mut self) -> Result<(), String> {
        self.send(Request::Release)?;
        let deadline = Instant::now() + ANSWER_LIMIT;
        loop {
            match self.recv(deadline) {
                Ok(Some(Message::Released)) => return Ok(()),
                // The server exits right after answering; a close that wins the race is the same answer.
                Err(e) if e.contains("closed the connection") => return Ok(()),
                Ok(Some(_)) => {}
                Ok(None) => return Err(format!("the UI server didn't answer `release` within {ANSWER_LIMIT:?}")),
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for UiClient {
    fn drop(&mut self) {
        if let Some((adb, port)) = self.forward.take() {
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
            let _ = adb.remove_forward(port);
        }
    }
}

/// An observe frame as a receiver's [`Frame`], its hashes checked.
fn whole(observe: &Value) -> Result<Frame, String> {
    let frame = Frame::new(observe)?;
    frame.verify().map_err(|e| format!("the UI server's observe frame doesn't hash as sent: {e}"))?;
    Ok(frame)
}

/// What [`Watch::next`] gives.
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    /// A diff frame, applied to [`Watch::frame`].
    Diff(Box<DiffFrame>),
    /// A whole frame that replaced what the watch held (a resync, or the server's own after this
    /// client fell behind): `watch`'s `reset: true`. It is another read than the one held; the
    /// read held, resent (a resync on an unchanged screen), isn't reported.
    Reset(Box<ObserveFrame>),
    /// A transient UI event (#3048): a toast, snackbar, live region, announcement or notification,
    /// stamped with when it arrived. It changes nothing in [`Watch::frame`].
    Event(Box<UiEvent>),
}

/// A running watch: the frame as of the last diff.
#[derive(Debug)]
pub struct Watch {
    client: UiClient,
    frame: Frame,
    /// `watch` was sent again after a diff didn't apply: diffs are skipped until its whole frame.
    resyncing: bool,
    /// No diff has applied since the last whole frame: one that doesn't apply now fails the watch.
    after_resync: bool,
}

impl Watch {
    /// The frame as of the last diff or reset.
    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    /// The next change within `timeout`, applied to [`Watch::frame`], or the next transient UI
    /// event (#3048); `None` when nothing changed. An event the server sent that isn't transient UI
    /// is skipped; the repeats of one appearance are the feed's to drop
    /// (`sim_core::ui_events::Dedupe`).
    ///
    /// A diff that doesn't apply (`docs/observe.md` "Applying a diff" refused it) resyncs: `watch`
    /// again, diffs skipped until the server's whole frame, which comes back as a reset. A whole
    /// frame the server sends on its own (this client fell behind and its queued diffs were
    /// dropped) is a reset too, unless it is the read already held: then nothing changed and the
    /// wait goes on. A diff that doesn't apply right after a whole frame fails the watch.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Update>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.client.recv(deadline)? {
                None => return Ok(None),
                Some(Message::Diff(_)) if self.resyncing => {}
                Some(Message::Diff(mut d)) => match self.frame.apply(&d) {
                    Ok(()) => {
                        self.after_resync = false;
                        // The server doesn't send the keyboard's state: it is the host's, from
                        // what the diff left (`sim_a11y::keyboard`), sent when it changed.
                        d.keyboard = self.frame.refresh_keyboard();
                        self.frame.refresh_derived().into_diff(&mut d);
                        return Ok(Some(Update::Diff(d)));
                    }
                    Err(e) if self.after_resync => return Err(format!("{e}, right after a resync")),
                    Err(_) => {
                        self.client.send(Request::Watch)?;
                        self.resyncing = true;
                    }
                },
                Some(Message::Observe(v)) => {
                    let frame = whole(&v)?;
                    // The read this watch holds, resent (a resync on an unchanged screen): nothing
                    // changed, so nothing to report; the frame takes its newer uptime.
                    let same = frame.epoch() == self.frame.epoch() && frame.seq() == self.frame.seq();
                    let typed = if same { None } else { Some(ObserveFrame::from_value(&v)?) };
                    self.frame = frame;
                    self.resyncing = false;
                    self.after_resync = true;
                    if let Some(typed) = typed {
                        return Ok(Some(Update::Reset(Box::new(typed))));
                    }
                }
                Some(Message::Event(raw)) => {
                    if let Some(event) = ui_events::from_android(&raw, sim_hostclock::mono_ns()) {
                        return Ok(Some(Update::Event(Box::new(event))));
                    }
                }
                Some(Message::Error { code, msg }) => return Err(format!("the UI server's watch failed ({code}): {msg}")),
                Some(_) => {}
            }
        }
    }

    /// Stops the diffs and gives the connection back.
    pub fn stop(mut self) -> Result<UiClient, String> {
        self.client.send(Request::Unwatch)?;
        let deadline = Instant::now() + ANSWER_LIMIT;
        loop {
            match self.client.recv(deadline)? {
                Some(Message::Unwatched) => return Ok(self.client),
                Some(_) => {}
                None => return Err(format!("the UI server didn't answer `unwatch` within {ANSWER_LIMIT:?}")),
            }
        }
    }
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
