//! `logs` on Android: the guest's console and logcat, for any running device by name, in the shape
//! iOS's `logs` has (a list of lines).
//!
//! With `stream` the first call starts one `adb logcat` for the device in this (long-running)
//! process and later calls answer from what it has read, so a window that polls reads its own
//! device's log over its own connection, and two devices stream independently. A device's stream
//! lives in a ring of at most [`RING_BYTES`], and stops by itself once nobody has read it for
//! [`IDLE`], or by [`SILENT`] when it has printed nothing at all: a log nobody shows costs nothing.
//! Without `stream`, or when adb can't reach the
//! device (not running, no adb, a device it refuses), the answer is what emu wrote to the AVD's
//! state directory: the console's critical lines and the logcat file, the last boot's too.
//!
//! A running device whose emu writes no such file (one started by hand, or by another tool, without
//! `-logcat-output`; the stock emulator) is asked for its own log instead, as `backend` asks it
//! (#4754): what the file holds, if there is one, is another boot's.
//!
//! With a filter (`bundle_id`, `tag`, or a `min_level` other than info) a running device answers
//! from one `logcat -d` over adb, filtered in the guest: an app by its uid (`--uid`) from API 31,
//! on API 30 (whose logcat has no `--uid`) by the uid column of `-v uid` here, by its running
//! processes' pids before (an app with none is an error there), a tag and a level
//! as a logcat filter spec. A device that isn't running, or that has no adb to reach it, answers
//! from emu's logcat file, filtered here by tag and level. That file can't tell an app's lines
//! (its pids are another boot's) and holds info and up only ([`sim_android::LOGCAT_FILTER`]), so
//! an app or a `min_level` below info is an error there.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::Android;

use crate::params::{opt_bool, opt_u64, str_param};
use sim_core::log_query::{self, Buffer, LinePattern};
use sim_core::logcat::{Filter, parse_line};

/// The bytes of log lines one device's stream keeps; the oldest go first.
const RING_BYTES: usize = 4 << 20;

/// How long a stream nobody reads keeps running.
const IDLE: Duration = Duration::from_secs(30);

/// How long a stream whose output closed on its own soon after starting (adb can't read the
/// device) is left alone before the next call starts another.
const RETRY: Duration = Duration::from_secs(5);

/// How long a stream may print nothing before it is stopped (adb is waiting for a device it
/// doesn't know), and how long after that no new one is started.
const SILENT: Duration = Duration::from_secs(10);
const SILENT_RETRY: Duration = Duration::from_secs(30);

/// How long the first call waits for a new stream's first line before answering with none.
const FIRST_LINE: Duration = Duration::from_millis(1_500);

/// How many lines a regex read scans before the regex and `lines` cut them: all a window holds.
pub(crate) const SCAN_ALL: usize = 1 << 24;

/// Lines `logs` answers when `lines` isn't given.
const DEFAULT_LINES: u64 = 1_000;

/// What a `logs` call asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Options {
    /// The window (`last`, default `1m`).
    pub last: Duration,
    /// The most lines answered.
    pub lines: usize,
    /// Whether it answers from the device's stream.
    pub stream: bool,
    pub filters: Filters,
}

/// Which lines a `logs` call keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Filters {
    /// The app (package) whose lines are kept.
    pub app: Option<String>,
    /// The tags whose lines are kept; none keeps every tag's.
    pub tags: Vec<String>,
    /// The least priority kept: logcat's letter, `V D I W E F` (default `I`, what the unfiltered
    /// answer keeps).
    pub min_level: char,
}

impl Filters {
    /// Whether these keep less than the unfiltered answer does.
    pub fn any(&self) -> bool {
        self.app.is_some() || !self.tags.is_empty() || self.min_level != DEFAULT_LEVEL
    }

    /// The logcat filter spec: the tags at the level and nothing else, or every tag at the level.
    fn spec(&self) -> Vec<String> {
        if self.tags.is_empty() {
            return vec![format!("*:{}", self.min_level)];
        }
        self.tags.iter().map(|tag| format!("{tag}:{}", self.min_level)).chain(["*:S".to_owned()]).collect()
    }
}

/// The least priority the unfiltered answer keeps ([`sim_android::LOGCAT_FILTER`]'s).
const DEFAULT_LEVEL: char = 'I';

/// logcat's priority letters, least first.
const LEVELS: &str = "VDIWEF";

/// Whether priority `a` is below `b`.
fn below(a: char, b: char) -> bool {
    LEVELS.find(a) < LEVELS.find(b)
}

/// logcat's priority letter for a `min_level`: a letter or its name, either case.
fn level(name: &str) -> Option<char> {
    Some(match name.to_ascii_lowercase().as_str() {
        "v" | "verbose" => 'V',
        "d" | "debug" => 'D',
        "i" | "info" => 'I',
        "w" | "warn" | "warning" => 'W',
        "e" | "error" => 'E',
        "f" | "fatal" | "a" | "assert" => 'F',
        _ => return None,
    })
}

/// `logs`' options: the window (default `1m`), line cap, whether it answers from the device's
/// stream, and its filters.
pub(crate) fn options(p: &Value) -> Result<Options, String> {
    let last = str_param(p, "last").unwrap_or("1m");
    let window = sim_core::input_check::last_window(last)?;
    if p.get("predicate").is_some_and(|v| !v.is_null()) {
        return Err("`predicate` is an iOS log predicate; an Android device's log has no predicate to filter by".into());
    }
    if p.get("stop_stream").and_then(Value::as_bool) == Some(true) {
        return Err("`stop_stream` stops an iOS device's kept log stream; an Android device's log has no kept stream to stop".into());
    }
    let lines = match opt_u64(p, "lines") {
        Some(0) => return Err("lines must be at least 1".into()),
        n => n.unwrap_or(DEFAULT_LINES),
    };
    let lines = usize::try_from(lines).unwrap_or(usize::MAX);
    let app = str_param(p, "bundle_id").map(|a| sim_android::apps::package_name(a).map(str::to_owned)).transpose()?;
    let tags: Vec<String> = str_param(p, "tag").map_or_else(Vec::new, |t| t.split(',').map(|t| t.trim().to_owned()).collect());
    // logcat's filter spec splits rules at whitespace and a tag from its level at `:`.
    if let Some(t) = tags.iter().find(|t| t.is_empty() || t.contains(|c: char| c == ':' || c.is_whitespace()) || *t == "*") {
        return Err(format!("tag must be logcat tags, comma-separated, with no `:` or spaces in one (not `{t}`)"));
    }
    let min_level = match str_param(p, "min_level") {
        None => DEFAULT_LEVEL,
        Some(l) => level(l)
            .ok_or_else(|| format!("min_level must be verbose, debug, info, warn, error or fatal (or V, D, I, W, E, F; not `{l}`)"))?,
    };
    Ok(Options { last: window, lines, stream: opt_bool(p, "stream")?.unwrap_or(false), filters: Filters { app, tags, min_level } })
}

/// `logs` for the device `d`: the console's critical lines (at most a quarter of `lines`), then
/// the newest logcat lines of the window, `lines` in all, oldest first.
pub(crate) fn logs(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let re = log_query::parse_regex(p)?;
    if routed(p)? {
        return device_read(android, d, p, re.as_ref());
    }
    let asked = options(p)?;
    if !asked.stream && !asked.filters.any() && d.running.as_ref().is_some_and(|r| !writes_file(android, d, r)) {
        // The file has no window either: without `last`, the newest lines however old they are.
        let mut from = p.clone();
        if p.get("last").is_none_or(Value::is_null) {
            from["since"] = json!(1);
        }
        return device_read(android, d, &from, re.as_ref());
    }
    let (lines, backend) = unrouted(android, d, p, re.as_ref())?;
    Ok(unrouted_result(lines, backend))
}

/// Whether the emulator `r` that runs `d` writes the guest's logcat to the file `logs` reads: its
/// command line says so (`Device::boot` passes `-logcat-output`). An emu that advertises no command
/// line is taken at its file.
fn writes_file(android: &Android, d: &sim_android::Device, r: &emu_avd::Running) -> bool {
    let Some(file) = d.avd.as_ref().map(|a| emu_avd::state_dir(&a.dir).join(sim_android::LOGCAT_FILE)) else { return false };
    let named = |words: &[String]| {
        let given = words.iter().position(|w| w.trim_start_matches('-') == "logcat-output").and_then(|i| words.get(i + 1));
        given.is_some_and(|g| std::path::Path::new(g) == file)
    };
    match android.instance_command_line(r) {
        _ if !r.simee => false,
        Some((words, sim_core::relaunch::Source::Advertised)) => named(&words),
        _ => file.exists(),
    }
}

/// The routed read's shape for a call that named no backend: the lines, the default buffers it
/// reads, nothing cleared, and the path that answered (`stock` when adb's `logcat -d` filtered
/// them, else `native`: the console, the kept stream or emu's own file).
fn unrouted_result(lines: Vec<String>, backend: &str) -> Value {
    json!({"lines": lines, "buffers": log_query::names(&Buffer::DEFAULT), "cleared": false, "backend_used": backend})
}

fn unrouted(
    android: &Android,
    d: &sim_android::Device,
    p: &Value,
    re: Option<&LinePattern>,
) -> Result<(Vec<String>, &'static str), String> {
    let Options { last, lines, stream, filters } = options(p)?;
    if filters.any() {
        // The regex is part of the filter: the newest `lines` of the matches, not the matches among
        // the newest `lines`.
        return filtered(android, d, &filters, re, last, lines).map(|l| (l, "stock"));
    }
    let dir = d.avd.as_ref().map(|a| a.dir.clone());
    // With a regex the cap comes after it: read the whole window, keep the newest matches.
    let scan = if re.is_some() { SCAN_ALL } else { lines };
    let mut out = dir.as_ref().map_or_else(Vec::new, |dir| sim_android::console_log_tail(dir, scan / 4));
    let rest = scan - out.len();
    let live = match (stream, &d.running) {
        (true, Some(running)) => d.adb(android).ok().and_then(|adb| {
            let (serial, source) = (running.serial(), AdbSource(adb));
            let (tail, fresh, clock, first_line) = with_streams(|streams| {
                streams.acquire(&serial, running.pid, &source).map(|(t, f)| (t, f, streams.clock.clone(), streams.first_line()))
            })
            .ok()?;
            answer(&tail, fresh, first_line, &serial, last, rest, &clock).ok()
        }),
        _ => None,
    };
    match live {
        Some(live) => out.extend(live),
        None => out.extend(dir.map_or_else(Vec::new, |dir| sim_android::logcat_tail(&dir, rest))),
    }
    let matched = log_query::matching(out, re);
    Ok((matched[matched.len().saturating_sub(lines)..].to_vec(), "native"))
}

/// Whether a `logs` call reads the running device's log through one of its two paths (#2477):
/// it names `backend`, `buffer` or `since`, or asks to `clear`. Without them a call keeps its
/// earlier answer (a list of lines from the console, the stream or emu's file).
fn routed(p: &Value) -> Result<bool, String> {
    let given = |k: &str| p.get(k).is_some_and(|v| !v.is_null());
    Ok(given("backend") || given("buffer") || given("since") || opt_bool(p, "clear")?.unwrap_or(false))
}

/// What a routed read asks for: its buffers, where it starts, whether it clears instead, the
/// window, line cap and filters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Query {
    pub buffers: Vec<Buffer>,
    /// A Unix time in ms; `None` reads the window `last` back from the guest's own clock.
    pub since_ms: Option<i64>,
    pub clear: bool,
    pub last: Duration,
    pub lines: usize,
    pub filters: Filters,
}

/// A routed read's [`Query`]. `clear` empties whole buffers, so it takes no filter or start, and
/// `stream` reads the kept stream, which has no buffers or start.
pub(crate) fn query(p: &Value) -> Result<Query, String> {
    let Options { last, lines, stream, filters } = options(p)?;
    let buffers = log_query::parse_buffers(p)?.unwrap_or_else(|| Buffer::DEFAULT.to_vec());
    let since_ms = log_query::parse_since(p)?;
    let clear = opt_bool(p, "clear")?.unwrap_or(false);
    if stream {
        return Err("stream answers from the device's kept stream; backend, buffer, since and clear read the device's log once".into());
    }
    if clear && (filters.any() || since_ms.is_some() || p.get("regex").is_some_and(|v| !v.is_null())) {
        return Err("clear empties whole buffers: give it no bundle_id, tag, min_level, since or regex".into());
    }
    Ok(Query { buffers, since_ms, clear, last, lines, filters })
}

/// One result for both paths: the lines (oldest first) and the buffers read, or the buffers
/// cleared.
pub(crate) fn result(q: &Query, lines: Vec<String>) -> Value {
    json!({"lines": lines, "buffers": log_query::names(&q.buffers), "cleared": q.clear})
}

/// The newest `q.lines` of `all` that the regex, tag and level keep (and, given `pids`, that one
/// of them logged), oldest first.
fn kept(all: &[String], q: &Query, re: Option<&LinePattern>, pids: Option<&[i32]>) -> Vec<String> {
    let matched = all.iter().map(String::as_str).filter(|l| re.is_none_or(|re| re.is_match(l)));
    keep(matched, &q.filters, pids, q.lines)
}

/// The first API level whose logd empties a buffer on `clear` whoever reads it.
const CLEARS_ALL_API: u32 = 31;

/// What a `clear` leaves on an `api` device. Before Android 12, logd keeps the 3 s before the oldest
/// reader's place, and the emulator's images always run one (`logcat -Q`): measured on API 30, every
/// clear left the last 3 s of lines, on both paths and as root.
fn clear_warning(q: &Query, api: u32) -> Option<String> {
    (q.clear && api < CLEARS_ALL_API).then(|| {
        format!(
            "Android before API {CLEARS_ALL_API} can keep the last 3 seconds of lines through a clear, while anything on the device reads its log: \
             give `since` the device's time at the clear to read only newer ones"
        )
    })
}

/// A routed read on `d`: native, simee's guest agent reading logd's sockets (API 30+, the agent's
/// floor), or stock, `adb logcat -d -b ..` (`-c` to clear). The result is [`result`]'s, with
/// `backend_used`.
fn device_read(android: &Android, d: &sim_android::Device, p: &Value, re: Option<&LinePattern>) -> Result<Value, String> {
    let q = query(p)?;
    if d.running.is_none() {
        return Err(format!("{} isn't running: backend, buffer, since and clear read the running device's log", d.info.name));
    }
    let mut out = crate::backend::run(
        "logs",
        sim_core::platform::Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (
            |_: &mut ()| {
                let adb = d.adb(android)?;
                sim_android::settings_agent::available(android)?;
                Ok(crate::android_ime::DeviceAgent { adb, android })
            },
            |_: &mut (), agent| run_native(&agent, &q, re),
        ),
        (
            |_: &mut ()| {
                let adb = d.adb(android)?;
                adb.binary()?;
                Ok(adb)
            },
            |_: &mut (), adb| run_stock(&adb, &q, re),
        ),
    )?;
    if q.clear
        && let Some(w) = d.api_level(android).and_then(|api| clear_warning(&q, api))
    {
        out["warning"] = json!(w);
    }
    Ok(out)
}

/// The native path: one `logs` request of the guest agent, its entries printed as logcat's
/// `threadtime` lines (`sim_core::log_query`) and kept as the stock path keeps them.
pub(crate) fn run_native(agent: &impl crate::android_ime::Agent, q: &Query, re: Option<&LinePattern>) -> Result<Value, String> {
    let last_ms = u64::try_from(q.last.as_millis()).unwrap_or(u64::MAX);
    let req = log_query::agent_request(&q.buffers, q.since_ms, last_ms, q.filters.app.as_deref(), q.clear);
    let reply = agent.request(&req).map_err(|e| format!("logs through the guest agent: {e}"))?;
    if q.clear {
        return Ok(result(q, Vec::new()));
    }
    Ok(result(q, kept(&log_query::agent_lines(&reply)?, q, re, None)))
}

/// What the stock path needs of a guest: a program's output, and an app's uid or pids.
pub(crate) trait Shell {
    /// Runs `program args`: its stdout, or why it failed (a nonzero exit, a cut output).
    fn run(&self, program: &str, args: &[String]) -> Result<String, String>;
    fn api_level(&self) -> Result<u32, String>;
    fn app_uid(&self, package: &str) -> Result<u32, String>;
    fn app_pids(&self, package: &str) -> Result<Vec<i32>, String>;
    /// The guest's name for `uid` (`id -un`), when it has one.
    fn uid_name(&self, uid: u32) -> Option<String>;
}

impl Shell for sim_android::apps::Adb {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        let ran = self.exec(program, args, &[], ONE_SHOT)?;
        // logcat prints oldest first: a cut dump lost the newest lines, the ones asked for.
        if ran.truncated {
            return Err(format!(
                "logcat printed more than {} MiB for this window, so its newest lines were cut: ask a shorter `last`, a later `since` or a narrower filter",
                ONE_SHOT.max_bytes >> 20
            ));
        }
        if ran.exit_code.is_some_and(|c| c != 0) {
            return Err(format!("logcat failed: {}", ran.stderr.trim()));
        }
        Ok(ran.stdout)
    }

    fn api_level(&self) -> Result<u32, String> {
        sim_android::apps::Adb::api_level(self)
    }

    fn app_uid(&self, package: &str) -> Result<u32, String> {
        uid(self, package)
    }

    fn app_pids(&self, package: &str) -> Result<Vec<i32>, String> {
        Ok(self.processes()?.into_iter().filter(|p| p.package.as_deref() == Some(package)).map(|p| p.pid).collect())
    }

    fn uid_name(&self, uid: u32) -> Option<String> {
        let args = ["-un".to_owned(), uid.to_string()];
        let ran = self.exec("id", &args, &[], sim_android::procs::ExecLimits::default()).ok()?;
        let name = ran.stdout.trim();
        (ran.exit_code.is_none_or(|c| c == 0) && !name.is_empty()).then(|| name.to_owned())
    }
}

/// The first API level whose logcat takes `--uid`; API 30's answers `Unknown option '--uid=..'`.
const LOGCAT_UID_API: u32 = 31;

/// The first API level whose app lines are told by uid rather than by the app's processes.
const UID_API: u32 = 30;

/// The `logcat` arguments that keep (or, on API 30, label) an app's lines on an `api` device,
/// given the app's `uid`: `--uid` from API 31, `-v uid` on API 30 (its uid column is filtered and
/// dropped here, [`uid_column_line`]), none before (its pids are filtered here).
pub(crate) fn app_logcat_args(api: u32, uid: u32) -> Vec<String> {
    if api >= LOGCAT_UID_API {
        vec![format!("--uid={uid}")]
    } else if api >= UID_API {
        vec!["-v".to_owned(), "uid".to_owned()]
    } else {
        Vec::new()
    }
}

/// What a stock read keeps of an app's lines here, after logcat printed them.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AppKeep {
    /// Logcat kept them (`--uid`).
    Guest,
    /// The lines one of these processes logged.
    Pids(Vec<i32>),
    /// The `-v uid` lines whose uid column is `uid`: its number, bionic's name for it
    /// ([`android_uid_name`]), or `name`, the guest's own (`id -un`), when it has one.
    UidColumn { uid: u32, name: Option<String> },
}

/// How the stock read on `sh` tells `app`'s lines: arguments for logcat pushed onto `args`, and
/// what is kept here. Before API 30 an app with no running process is an error.
fn app_filter(sh: &impl Shell, app: &str, args: &mut Vec<String>) -> Result<AppKeep, String> {
    let api = sh.api_level()?;
    if api < UID_API {
        let mine = sh.app_pids(app)?;
        // No process: nothing of the app's can be told apart (its earlier processes' pids may be
        // anyone's now). Said, not answered with no lines: this is when an app that just crashed
        // is asked about.
        if mine.is_empty() {
            return Err(format!(
                "{app} has no running process: before API 30 an app's lines are told by its processes' pids, so logs by app need it running there (API 30 and up read them by uid)"
            ));
        }
        return Ok(AppKeep::Pids(mine));
    }
    let uid = sh.app_uid(app)?;
    args.extend(app_logcat_args(api, uid));
    if api >= LOGCAT_UID_API {
        return Ok(AppKeep::Guest);
    }
    // An app's own uid (10000 and up) is named `u0_a..` by bionic, known here: the guest is asked
    // only for a system uid's name, which a vendor's passwd may give.
    let name = if uid < 10_000 { sh.uid_name(uid) } else { None };
    Ok(AppKeep::UidColumn { uid, name })
}

/// Android's per-user uid range (`AID_USER_OFFSET`).
const AID_USER_OFFSET: u32 = 100_000;

/// The first app id (`AID_APP_START`) and the first isolated one (`AID_ISOLATED_START`).
const AID_APP_START: u32 = 10_000;
const AID_ISOLATED_START: u32 = 99_000;

/// The system uids (AOSP 11's `android_filesystem_config.h`) whose names are short enough (five
/// characters) for logcat's uid column; a longer name (`system`) is printed as its number.
const SHORT_AIDS: &[(u32, &str)] = &[
    (0, "root"),
    (2, "bin"),
    (1001, "radio"),
    (1004, "input"),
    (1005, "audio"),
    (1007, "log"),
    (1009, "mount"),
    (1010, "wifi"),
    (1011, "adb"),
    (1013, "media"),
    (1014, "dhcp"),
    (1016, "vpn"),
    (1018, "usb"),
    (1019, "drm"),
    (1020, "mdnsr"),
    (1021, "gps"),
    (1024, "mtp"),
    (1027, "nfc"),
    (1029, "clat"),
    (1036, "logd"),
    (1038, "dbus"),
    (1050, "nvram"),
    (1051, "dns"),
    (1060, "ese"),
    (1064, "hsm"),
    (1069, "lmkd"),
    (1070, "llkd"),
    (1074, "gsid"),
    (2000, "shell"),
    (2001, "cache"),
    (2002, "diag"),
    (3003, "inet"),
    (3011, "uhid"),
    (9998, "misc"),
];

/// Bionic's `getpwuid` name for `uid` (`grp_pwd.cpp`): a system uid's own name in user 0
/// (`shell`), `u<user>_<name>` in another user, `u<user>_a<n>` for an app and `u<user>_i<n>` for
/// an isolated process; `None` for a system uid with no short name known here.
pub(crate) fn android_uid_name(uid: u32) -> Option<String> {
    let (user, app) = (uid / AID_USER_OFFSET, uid % AID_USER_OFFSET);
    if app >= AID_ISOLATED_START {
        return Some(format!("u{user}_i{}", app - AID_ISOLATED_START));
    }
    if app >= AID_APP_START {
        return Some(format!("u{user}_a{}", app - AID_APP_START));
    }
    let name = SHORT_AIDS.iter().find(|(id, _)| *id == app).map(|(_, n)| *n)?;
    Some(if user == 0 { name.to_owned() } else { format!("u{user}_{name}") })
}

/// One whitespace-delimited token of `s` and the rest after it, leading spaces skipped.
fn token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    (end > 0).then(|| (&s[..end], &s[end..]))
}

/// A `-v threadtime -v uid` line as the `threadtime` line it would have been, when its uid column
/// is `uid` (its number, [`android_uid_name`], or `name`); else `None`, as for logcat's
/// `--------- beginning of` banners and lines logged with no uid.
///
/// AOSP 11's `android_log_formatLogLine` prints the column right after the time as `%5s:` (a
/// name of at most five characters) or `%5d:`, and for threadtime turns its colon into a space:
/// `12-10 01:23:45.678 shell  4321  4321 W Tag: msg`, `.. 10050 12345 12345 W ..`. A colon kept
/// (`shell:12345`, the other formats' form) is read too.
pub(crate) fn uid_column_line(line: &str, uid: u32, name: Option<&str>) -> Option<String> {
    let date = line.find(' ')?;
    let start = date + 1 + line[date + 1..].find(' ')? + 1;
    let (time, rest) = (&line[..start], &line[start..]);
    let (first, after) = token(rest)?;
    let (who, rest) = match first.find(':') {
        Some(colon) => (&first[..colon], &rest[rest.find(':')? + 1..]),
        None => (first, after),
    };
    let (pid, after_pid) = token(rest)?;
    let (tid, after_tid) = token(after_pid)?;
    let (priority, _) = token(after_tid)?;
    let numbers = pid.parse::<i32>().is_ok() && tid.parse::<i32>().is_ok();
    if who.is_empty() || !numbers || priority.chars().count() != 1 {
        return None;
    }
    let ours = match who.parse::<u32>() {
        Ok(n) => n == uid,
        Err(_) => name == Some(who) || android_uid_name(uid).as_deref() == Some(who),
    };
    ours.then(|| format!("{time}{pid:>5}{after_pid}"))
}

/// `lines` with an app's uid column filtered and dropped ([`AppKeep::UidColumn`]), else as they
/// are, and the pids that keep them after.
fn app_lines<'a>(lines: impl Iterator<Item = &'a str>, keep: &AppKeep) -> (Vec<String>, Option<&[i32]>) {
    match keep {
        AppKeep::UidColumn { uid, name } => (lines.filter_map(|l| uid_column_line(l, *uid, name.as_deref())).collect(), None),
        AppKeep::Pids(pids) => (lines.map(str::to_owned).collect(), Some(pids.as_slice())),
        AppKeep::Guest => (lines.map(str::to_owned).collect(), None),
    }
}

/// The guest's `logcat -d` from the Unix time `$1` (`<s>.<ms>`) with the rest of the arguments.
const LOGCAT_FROM: &str = r#"t=$1; shift; exec logcat -d -v threadtime -t "$t" "$@""#;

/// The stock path: `logcat -c -b ..` to clear, else one `logcat -d -b ..` from `since` (or the
/// window back from the guest's clock), the app by uid (API 30+, [`app_filter`]) or by its processes.
pub(crate) fn run_stock(sh: &impl Shell, q: &Query, re: Option<&LinePattern>) -> Result<Value, String> {
    let buffers = log_query::logcat_buffer_args(&q.buffers);
    if q.clear {
        let mut args = vec!["-c".to_owned()];
        args.extend(buffers);
        sh.run("logcat", &args)?;
        return Ok(result(q, Vec::new()));
    }
    let mut args = match q.since_ms {
        Some(ms) => vec!["-c".to_owned(), LOGCAT_FROM.to_owned(), "sh".to_owned(), log_query::logcat_time(ms)],
        None => vec!["-c".to_owned(), LOGCAT_SINCE.to_owned(), "sh".to_owned(), q.last.as_secs().max(1).to_string()],
    };
    args.extend(buffers);
    let app = q.filters.app.as_deref().map(|app| app_filter(sh, app, &mut args)).transpose()?.unwrap_or(AppKeep::Guest);
    args.extend(q.filters.spec());
    let out = sh.run("sh", &args)?;
    let (all, pids) = app_lines(out.lines(), &app);
    Ok(result(q, kept(&all, q, re, pids)))
}

/// `logs` with filters: a running device's `logcat -d`, else (not running, or no adb to reach it,
/// as the unfiltered answer falls back) emu's logcat file filtered here.
fn filtered(
    android: &Android,
    d: &sim_android::Device,
    filters: &Filters,
    re: Option<&LinePattern>,
    last: Duration,
    lines: usize,
) -> Result<Vec<String>, String> {
    let why = match d.running.as_ref().map(|_| d.adb(android)) {
        // `logcat -d` runs the adb binary: a host with only simee's own client has none to ask.
        Some(Ok(adb)) => match adb.binary() {
            Ok(_) => return device_lines(&adb, filters, re, last, lines),
            Err(e) => format!("adb can't reach {} ({e})", d.info.name),
        },
        Some(Err(e)) => format!("adb can't reach {} ({e})", d.info.name),
        None => format!("{} isn't running", d.info.name),
    };
    file_lines(d.avd.as_ref().map(|a| a.dir.as_path()), filters, re, lines, &why)
}

/// The newest `lines` of emu's logcat file in the AVD directory `dir` that `filters` keep, read
/// because of `why` (the device can't be asked). An app, or a level below the file's own, is an
/// error that says so: the file can't answer it, and an empty list would say there were no lines.
fn file_lines(
    dir: Option<&std::path::Path>,
    filters: &Filters,
    re: Option<&LinePattern>,
    lines: usize,
    why: &str,
) -> Result<Vec<String>, String> {
    if let Some(app) = &filters.app {
        return Err(format!("{why}: an app's lines ({app}) are read from the running device over adb"));
    }
    if below(filters.min_level, DEFAULT_LEVEL) {
        return Err(format!(
            "{why}: emu's saved logcat holds info and up only (`{}`), so a min_level below info is read from the running device over adb",
            sim_android::LOGCAT_FILTER
        ));
    }
    let Some(dir) = dir else { return Ok(Vec::new()) };
    // The whole file (emu rolls it over at 4 MiB): what the filter keeps may be anywhere in it.
    let all = sim_android::logcat_tail(dir, usize::MAX);
    Ok(keep(all.iter().map(String::as_str).filter(|l| re.is_none_or(|re| re.is_match(l))), filters, None, lines))
}

/// The guest's `logcat -d` from `$1` seconds ago (by the guest's clock) with the rest of the
/// arguments, as `threadtime` lines.
const LOGCAT_SINCE: &str = r#"t=$(( $(date +%s) - $1 )); [ "$t" -gt 0 ] || t=0; shift; exec logcat -d -v threadtime -t "$t.000" "$@""#;

/// How long the one-shot `logcat -d` may run, and how much of it is read.
const ONE_SHOT: sim_android::procs::ExecLimits = sim_android::procs::ExecLimits { timeout: Duration::from_secs(30), max_bytes: 16 << 20 };

/// The device's log lines of the window `last` that `filters` keep, the newest `lines`, oldest
/// first: one `logcat -d` in the guest, the app found by uid (API 30+, [`app_filter`]) or by its processes.
fn device_lines(
    adb: &sim_android::apps::Adb,
    filters: &Filters,
    re: Option<&LinePattern>,
    last: Duration,
    lines: usize,
) -> Result<Vec<String>, String> {
    let mut args = vec!["-c".to_owned(), LOGCAT_SINCE.to_owned(), "sh".to_owned(), last.as_secs().to_string()];
    let app = filters.app.as_deref().map(|app| app_filter(adb, app, &mut args)).transpose()?.unwrap_or(AppKeep::Guest);
    args.extend(filters.spec());
    let ran = adb.exec("sh", &args, &[], ONE_SHOT)?;
    // logcat prints oldest first: a cut dump lost the newest lines, the ones asked for.
    if ran.truncated {
        return Err(format!(
            "logcat printed more than {} MiB for this window, so its newest lines were cut: ask a shorter `last` or a narrower filter",
            ONE_SHOT.max_bytes >> 20
        ));
    }
    if ran.exit_code.is_some_and(|c| c != 0) {
        return Err(format!("logcat -d failed: {}", ran.stderr.trim()));
    }
    let (all, pids) = app_lines(ran.stdout.lines(), &app);
    Ok(keep(all.iter().map(String::as_str).filter(|l| re.is_none_or(|re| re.is_match(l))), filters, pids, lines))
}

/// The installed `package`'s uid, as `pm list packages -U` prints it (`package:<name> uid:<n>`).
fn uid(adb: &sim_android::apps::Adb, package: &str) -> Result<u32, String> {
    let args = ["list", "packages", "-U", package].map(str::to_owned);
    let ran = adb.exec("pm", &args, &[], sim_android::procs::ExecLimits::default())?;
    package_uid(&ran.stdout, package).ok_or_else(|| format!("{package} isn't installed on the device"))
}

/// `package`'s uid in `pm list packages -U`'s output, which lists every package whose name holds
/// the one asked for.
fn package_uid(out: &str, package: &str) -> Option<u32> {
    out.lines().find_map(|l| {
        let (name, rest) = l.trim().strip_prefix("package:")?.split_once(' ')?;
        let digits: String = rest.trim().strip_prefix("uid:")?.chars().take_while(char::is_ascii_digit).collect();
        (name == package).then(|| digits.parse().ok()).flatten()
    })
}

/// The newest `n` of `lines` that `filters`' tag and level keep (and, given `pids`, that one of
/// them logged), oldest first. Lines that aren't log lines (logcat's `--------- beginning of`
/// banners) are left out.
fn keep<'a>(lines: impl Iterator<Item = &'a str>, filters: &Filters, pids: Option<&[i32]>, n: usize) -> Vec<String> {
    let filter = Filter::parse(&filters.spec().join(" "));
    let kept: Vec<&str> = lines
        .filter(|l| parse_line(l).is_some_and(|(priority, tag, _)| filter.shows(tag, priority)))
        .filter(|l| pids.is_none_or(|pids| line_pid(l).is_some_and(|pid| pids.contains(&pid))))
        .collect();
    kept[kept.len().saturating_sub(n)..].iter().map(|l| (*l).to_owned()).collect()
}

/// A `threadtime` line's pid (its third word).
fn line_pid(line: &str) -> Option<i32> {
    line.split_whitespace().nth(2)?.parse().ok()
}

#[cfg(test)]
thread_local! {
    /// A test's shorter [`FIRST_LINE`] for the global registry, so a silent adb isn't waited out for 1.5 s.
    static TEST_FIRST_LINE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// Shortens [`FIRST_LINE`] for the calling test thread.
#[cfg(all(test, unix))]
pub(crate) fn first_line_for_test(d: Duration) {
    TEST_FIRST_LINE.set(Some(d));
}

/// Each running device's stream (by adb serial), owned by this process.
static STREAMS: Mutex<Option<Streams>> = Mutex::new(None);

fn with_streams<T>(f: impl FnOnce(&mut Streams) -> T) -> T {
    let mut guard = STREAMS.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(|| Streams::new(RING_BYTES, IDLE, Arc::new(Instant::now))))
}

/// Ends every stream of this process: its `adb logcat` killed and reaped. A front end calls it
/// as it quits (#2844), so no `adb logcat` outlives it; a test calls it to leave none behind.
pub fn end_all() {
    with_streams(|streams| streams.kept.values().for_each(|k| lock(&k.tail).end()));
}

/// Where a device's lines come from: a running `adb logcat`.
trait Source {
    fn open(&self) -> Result<Pipe, String>;
}

/// A running stream: its output, and how to stop it.
struct Pipe {
    reader: Box<dyn Read + Send>,
    stop: Box<dyn FnOnce() + Send>,
}

/// `adb logcat` on one device.
struct AdbSource(sim_android::apps::Adb);

impl Source for AdbSource {
    fn open(&self) -> Result<Pipe, String> {
        let stream = self.0.logcat_stream()?;
        let handle = stream.handle;
        Ok(Pipe { reader: Box::new(stream.reader), stop: Box::new(move || handle.stop()) })
    }
}

/// The lines a stream has read, each with when it arrived, up to a byte budget.
struct Ring {
    lines: VecDeque<(Instant, String)>,
    bytes: usize,
    capacity: usize,
}

impl Ring {
    fn new(capacity: usize) -> Ring {
        Ring { lines: VecDeque::new(), bytes: 0, capacity }
    }

    fn push(&mut self, now: Instant, line: String) {
        self.bytes += line.len() + 1;
        self.lines.push_back((now, line));
        while self.bytes > self.capacity
            && let Some((_, old)) = self.lines.pop_front()
        {
            self.bytes -= old.len() + 1;
        }
    }

    /// The newest `n` lines that arrived within `window` of `now`, oldest first.
    fn window(&self, now: Instant, window: Duration, n: usize) -> Vec<String> {
        let since = now.checked_sub(window);
        let mut out: Vec<String> =
            self.lines.iter().rev().take_while(|(at, _)| since.is_none_or(|s| *at >= s)).take(n).map(|(_, l)| l.clone()).collect();
        out.reverse();
        out
    }
}

/// The time the streams' deadlines read; a test moves it, so a timing test asserts on order.
type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// One device's stream: its ring, and what stops it.
struct Tail {
    ring: Ring,
    ended: bool,
    /// No new stream is started before this, and why: its output closed soon after it started
    /// (adb gave up on the device), or it was stopped for printing nothing.
    refuse: Option<(Instant, &'static str)>,
    /// When a call last read it.
    used: Instant,
    started: Instant,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

impl Tail {
    fn end(&mut self) {
        self.ended = true;
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

type SharedTail = Arc<Mutex<Tail>>;

/// Starts a named thread running a job.
type Spawner<'a> = dyn Fn(&str, Box<dyn FnOnce() + Send>) -> std::io::Result<()> + 'a;

fn lock(tail: &SharedTail) -> MutexGuard<'_, Tail> {
    tail.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Kept {
    /// The emulator process the stream belongs to: a device that boots again is another stream.
    boot: i32,
    tail: SharedTail,
}

struct Streams {
    kept: HashMap<String, Kept>,
    capacity: usize,
    idle: Duration,
    silent: Duration,
    /// How long a new stream's first call waits for its first line.
    first_line: Duration,
    clock: Clock,
}

impl Streams {
    fn new(capacity: usize, idle: Duration, clock: Clock) -> Streams {
        Streams { kept: HashMap::new(), capacity, idle, silent: SILENT, first_line: FIRST_LINE, clock }
    }

    /// [`Streams::first_line`]'s wait, or the calling test thread's shorter one for the global registry.
    fn first_line(&self) -> Duration {
        #[cfg(test)]
        if let Some(d) = TEST_FIRST_LINE.get() {
            return d;
        }
        self.first_line
    }

    /// The newest `n` lines of the window `last` from `serial`'s stream, starting it (and ending one
    /// of an earlier boot) as needed. `Err`: the stream can't be had (it won't start, or it ended
    /// just after it did). [`logs`] takes the stream under the registry's lock ([`Streams::acquire`])
    /// and reads it after, so a new stream's wait for its first line doesn't hold up other devices.
    #[cfg(all(test, unix))]
    fn lines(&mut self, serial: &str, boot: i32, last: Duration, n: usize, source: &impl Source) -> Result<Vec<String>, String> {
        let (tail, fresh) = self.acquire(serial, boot, source)?;
        answer(&tail, fresh, self.first_line(), serial, last, n, &self.clock)
    }

    /// `serial`'s running stream for this boot, and whether it was started by this call.
    fn acquire(&mut self, serial: &str, boot: i32, source: &impl Source) -> Result<(SharedTail, bool), String> {
        if let Some(kept) = self.kept.get(serial) {
            let mut t = lock(&kept.tail);
            if kept.boot == boot {
                if !t.ended {
                    // Under the lock: the idle stop can't end it between this check and the read.
                    t.used = (self.clock)();
                    return Ok((kept.tail.clone(), false));
                }
                if let Some((until, why)) = t.refuse
                    && (self.clock)() < until
                {
                    return Err(format!("`adb logcat` on {serial} {why}"));
                }
            }
            t.end();
        }
        self.kept.remove(serial);
        let tail = self.start(source)?;
        self.kept.insert(serial.to_owned(), Kept { boot, tail: tail.clone() });
        Ok((tail, true))
    }

    fn start(&self, source: &impl Source) -> Result<SharedTail, String> {
        self.start_with(source, &|name, job| std::thread::Builder::new().name(name.into()).spawn(job).map(drop))
    }

    /// [`Streams::start`] with the threads started by `spawn`. When one can't start, the stream
    /// is ended (its `adb logcat` killed and reaped) before the error is returned.
    fn start_with(&self, source: &impl Source, spawn: &Spawner) -> Result<SharedTail, String> {
        let Pipe { reader, stop } = source.open()?;
        let now = (self.clock)();
        let tail = Arc::new(Mutex::new(Tail {
            ring: Ring::new(self.capacity),
            ended: false,
            refuse: None,
            used: now,
            started: now,
            stop: Some(stop),
        }));
        let (reading, clock) = (tail.clone(), self.clock.clone());
        let timed = clock.clone();
        let (watched, idle, silent) = (tail.clone(), self.idle, self.silent);
        let started = spawn("simee-logcat", Box::new(move || read_log(reader, &reading, &*clock))).and_then(|()| {
            spawn(
                "simee-logcat-idle",
                Box::new(move || {
                    let every = (idle.min(silent) / 4).min(Duration::from_secs(5));
                    loop {
                        sleep(every);
                        let mut t = lock(&watched);
                        if t.ended {
                            return;
                        }
                        if timed().saturating_duration_since(t.used) >= idle {
                            t.end();
                            return;
                        }
                        // Reading it doesn't keep a stream that has printed nothing: it is not
                        // showing anything, and a poll would keep it forever.
                        if t.ring.lines.is_empty() && timed().saturating_duration_since(t.started) >= silent {
                            t.refuse = Some((timed() + SILENT_RETRY, "printed nothing for a while"));
                            t.end();
                            return;
                        }
                    }
                }),
            )
        });
        if let Err(e) = started {
            lock(&tail).end();
            return Err(e.to_string());
        }
        Ok(tail)
    }
}

/// The newest `n` lines of the window `last` in `tail`. A new stream's first call waits for its
/// first line (adb answers within a moment). `Err`: it ended with nothing read, or hasn't printed
/// anything yet, on this call and on every later one until it does (or is stopped for it).
fn answer(
    tail: &SharedTail,
    fresh: bool,
    first_line: Duration,
    serial: &str,
    last: Duration,
    n: usize,
    clock: &Clock,
) -> Result<Vec<String>, String> {
    if fresh {
        let deadline = Instant::now() + first_line;
        loop {
            let t = lock(tail);
            if t.ended || !t.ring.lines.is_empty() || Instant::now() >= deadline {
                break;
            }
            drop(t);
            sleep(Duration::from_millis(10));
        }
    }
    let now = clock();
    let mut t = lock(tail);
    if t.ended && t.ring.lines.is_empty() {
        return Err(format!("`adb logcat` on {serial} ended"));
    }
    // Still running but silent (adb is starting its server, or waiting for the device): every
    // call is answered from the AVD's files, as a poll that got none would blank its view. The
    // stream stays for a while: adb may only be slow.
    if t.ring.lines.is_empty() {
        t.used = now;
        return Err(format!("`adb logcat` on {serial} has printed nothing yet"));
    }
    t.used = now;
    Ok(t.ring.window(now, last, n))
}

/// Reads a stream's lines into its ring until its output closes, then ends it (which stops and
/// reaps the process if it is still there).
fn read_log(reader: Box<dyn Read + Send>, tail: &SharedTail, clock: &(dyn Fn() -> Instant + Send + Sync)) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        // Bytes, not `lines()`: a guest's log may hold invalid UTF-8, which must not end it.
        if !reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
            break;
        }
        let line = String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']).to_owned();
        let mut t = lock(tail);
        if t.ended {
            return;
        }
        t.ring.push(clock(), line);
    }
    let mut t = lock(tail);
    if !t.ended {
        t.refuse = Some((t.started + RETRY, "ended just after it started"));
    }
    t.end();
}

/// The longest one `logs_watch` call waits.
const WATCH_MAX_WAIT: Duration = crate::ios_logs::WATCH_MAX_WAIT;

/// How often a waiting `logs_watch` reads logcat again.
const WATCH_POLL: Duration = Duration::from_millis(500);

/// The most lines one `logs_watch` answer holds; a full answer says `more`.
const WATCH_LINES: usize = crate::ios_logs::WATCH_LINES;

/// How many of the newest lines the first `logs_watch` call reads to find where the log stands.
const WATCH_START: usize = 200;

/// `logs_watch` for the running device `d` (#3574): the log lines after `cursor`, waiting up to
/// `wait_ms` for one. Stock path only: every poll is one `logcat -d -T` over adb, so it reads the
/// same log with or without a live `stream` and the cursor is the same for both.
pub(crate) fn logs_watch(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    if d.running.is_none() {
        return Err(format!("{} isn't running: logs_watch reads the running device's logcat", d.info.name));
    }
    let adb = d.adb(android)?;
    adb.binary()?;
    watch(&adb, p, WATCH_POLL)
}

/// What `logs_watch` reads from its parameters: where to start, how long to wait and the filters.
/// Read before the device's clock is, so a bad call is refused alike before and after an unpark
/// ([`crate::android::EARLY`]).
pub(crate) fn watch_request(p: &Value) -> Result<(Option<sim_core::log_feed::Cursor>, Duration, Filters), String> {
    let cursor = str_param(p, "cursor").map(sim_core::log_feed::Cursor::parse).transpose()?;
    let wait = match p.get("wait_ms") {
        None | Some(Value::Null) => Duration::ZERO,
        Some(v) => Duration::from_millis(v.as_u64().ok_or_else(|| format!("`wait_ms` must be a whole number of milliseconds, not {v}"))?),
    }
    .min(WATCH_MAX_WAIT);
    Ok((cursor, wait, options(p)?.filters))
}

fn watch(sh: &impl Shell, p: &Value, poll: Duration) -> Result<Value, String> {
    use sim_core::log_feed::{Cursor, Start, page};
    let (cursor, wait, filters) = watch_request(p)?;
    let began = Instant::now();
    let deadline = began + wait;
    let (year, now, boot) = guest_now(sh)?;
    let today = (year, month_day(&now).0, month_day(&now).1);
    let first = cursor.is_none();
    let known = cursor.as_ref().map(|c| c.boot.clone()).unwrap_or_default();
    let mut from = cursor.map_or(Start::Now, |c| c.start(&boot, &now));
    loop {
        let lines = watch_read(sh, &filters, &from, today)?;
        let got = page(&lines, &from, WATCH_LINES, (&now, began.elapsed()));
        // Without a cursor the first call only says where the log stands; a wait there would watch
        // for nothing. After a reboot or a clock set back, that is the news.
        let anew = !matches!(from, Start::After(_));
        let at = Instant::now();
        if anew || !got.lines.is_empty() || at >= deadline {
            // An empty log has no stamp to stand at: the guest's clock is where it stands.
            let mut cursor = got.cursor.unwrap_or(Cursor { time: now, seen: 0, boot: String::new() });
            cursor.boot = if boot.is_empty() { known } else { boot };
            let more = got.lines.len() == WATCH_LINES;
            let mut out = json!({"cursor": cursor.encode(), "lines": got.lines});
            if more {
                out["more"] = Value::Bool(true);
            }
            if anew && !first {
                out["missed"] = Value::Bool(true);
            }
            if matches!(from, Start::Oldest) {
                out["rebooted"] = Value::Bool(true);
            }
            return Ok(out);
        }
        from = got.cursor.map_or(from, Start::After);
        sleep(poll.min(deadline - at));
    }
}

/// The guest's year, its clock as a logcat stamp (`MM-DD HH:MM:SS.000`) and its boot id (empty when it
/// can't be read), in one command.
fn guest_now(sh: &impl Shell) -> Result<(u32, String, String), String> {
    let script = format!("date '+%Y %m-%d %H:%M:%S'; cat {} 2>/dev/null; :", sim_android::inspect::BOOT_ID);
    let out = sh.run("sh", &["-c".to_owned(), script])?;
    let (date, boot) = out.trim().split_once('\n').unwrap_or((out.trim(), ""));
    let bad = || format!("the guest's `date` printed {date:?}, not `<year> <MM-DD> <HH:MM:SS>`");
    let (year, rest) = date.trim().split_once(' ').ok_or_else(bad)?;
    Ok((year.parse().map_err(|_| bad())?, format!("{rest}.000"), sim_core::log_feed::boot_id(boot).to_owned()))
}

fn month_day(stamp: &str) -> (u32, u32) {
    let n = |r: std::ops::Range<usize>| stamp.get(r).and_then(|s| s.parse().ok()).unwrap_or(0);
    (n(0..2), n(3..5))
}

/// One `logcat -d` in the guest: from the cursor's time (`-T`, which repeats the lines at it), the
/// newest [`WATCH_START`] lines to see where the log stands, or all it holds after a reboot. Filtered as `logs` filters (an app by uid, or on
/// API 30 by the uid column).
fn watch_read(sh: &impl Shell, filters: &Filters, from: &sim_core::log_feed::Start, today: (u32, u32, u32)) -> Result<Vec<String>, String> {
    use sim_core::log_feed::Start;
    let mut args = match from {
        Start::After(c) => vec![
            "-c".to_owned(),
            r#"t=$1; shift; exec logcat -d -v threadtime -T "$t" "$@""#.to_owned(),
            "sh".to_owned(),
            c.since_arg(today),
        ],
        Start::Now => vec!["-c".to_owned(), r#"exec logcat -d -v threadtime -t "$@""#.to_owned(), "sh".to_owned(), WATCH_START.to_string()],
        Start::Oldest => vec!["-c".to_owned(), r#"exec logcat -d -v threadtime "$@""#.to_owned(), "sh".to_owned()],
    };
    let app = filters.app.as_deref().map(|app| app_filter(sh, app, &mut args)).transpose()?.unwrap_or(AppKeep::Guest);
    args.extend(filters.spec());
    let out = sh.run("sh", &args)?;
    let (all, pids) = app_lines(out.lines(), &app);
    Ok(keep(all.iter().map(String::as_str), filters, pids, usize::MAX))
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod watch_tests;
