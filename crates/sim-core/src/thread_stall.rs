//! Android stalls shorter than the system's 5 s ANR (#184): what `hang_watch {threshold_ms}` reads
//! of an app's main thread and when that is a stall. Pure text in, values out.
//!
//! The watcher reads `/proc/<pid>/task/<pid>/stat`, `schedstat` and `wchan` of the main thread
//! (its tid is the pid) with one `sh` over adb, no root. A [`Detector`] compares each reading with
//! the one before. A main thread is stalled while it makes no progress, no run time and no new
//! timeslice, and is not just an idle looper (so it is runnable but never scheduled, in
//! uninterruptible sleep, or asleep somewhere other than `epoll`), or while it runs at 90% of a core
//! or more (with no frame check: a long animation on a pegged thread counts). It is a stall once that has held for `threshold_ms`. A thread asleep with no readable
//! wait channel (an app image that hides `wchan`) is taken as idle: such a stall waits for the
//! system's own ANR.

use std::time::Duration;

/// The system's ANR timeout for an input event, before the guest's own multiplier.
const SYSTEM_ANR_MS: u64 = 5000;

/// The system's ANR timeout for an input event on a guest whose `ro.hw_timeout_multiplier` is
/// `prop` (unset on most; emu sets it where the CPU is emulated): a stall at or past it is the
/// ANR's to report.
pub fn system_anr_ms(prop: &str) -> u64 {
    SYSTEM_ANR_MS * prop.trim().parse::<u32>().map_or(1, |n| u64::from(n.max(1)))
}
/// The least a threshold may be: it sets the poll rate (an adb round trip each), and below it a
/// normal frame's work would count.
pub const MIN_THRESHOLD_MS: u64 = 500;
/// The least and most the main thread's reading is spaced: at most four adb calls a second, at
/// least one.
const MIN_INTERVAL: Duration = Duration::from_millis(250);
const MAX_INTERVAL: Duration = Duration::from_millis(1000);
/// A run time step under this is no progress (a timer tick the scheduler accounted, not work).
const PROGRESS_NS: u64 = 1_000_000;
/// The share of a core, in thousandths, from which a running main thread counts as busy: 90%, as
/// the plan on #184 says. There is no frame check yet, so an animation that pegs the main thread
/// for the whole threshold reads as a stall.
const BUSY_PERMILLE: u64 = 900;

/// The stall threshold of an Android `hang_watch` call: `None` (no `threshold_ms`) watches the
/// system's ANR only; a value is at least [`MIN_THRESHOLD_MS`] and under `system_ms`, the guest's
/// [`system_anr_ms`].
pub fn threshold(given: Option<i64>, system_ms: u64) -> Result<Option<u64>, String> {
    let Some(ms) = given else { return Ok(None) };
    match u64::try_from(ms) {
        Ok(ms) if ms < MIN_THRESHOLD_MS => Err(format!("threshold_ms must be at least {MIN_THRESHOLD_MS} on Android, got {ms}")),
        Ok(ms) if ms >= system_ms => Err(format!(
            "threshold_ms {ms} isn't under the system's {} s ANR, which `hang_watch` reports without a threshold_ms",
            system_ms / 1000
        )),
        Ok(ms) => Ok(Some(ms)),
        Err(_) => Err(format!("threshold_ms must be at least {MIN_THRESHOLD_MS} on Android, got {ms}")),
    }
}

/// How often to read the main thread for `threshold_ms`: twice per threshold, from every 250 ms
/// to every second.
pub fn interval(threshold_ms: u64) -> Duration {
    Duration::from_millis(threshold_ms / 2).clamp(MIN_INTERVAL, MAX_INTERVAL)
}

/// The shell line that reads the main thread of pid `$1` under the proc directory `$2` and the
/// cgroup v2 root `$3`: four sections, each headed by its name. A missing file leaves its section
/// empty. `frozen` is the app's `cgroup.freeze` (the cached-app freezer): a kernel from 6.1 reports
/// a frozen task as `D`, which isn't a stall.
pub const POLL_SCRIPT: &str = "t=\"$2/$1/task/$1\"; echo ==stat; cat \"$t/stat\" 2>/dev/null; \
     echo ==schedstat; cat \"$t/schedstat\" 2>/dev/null; echo ==wchan; cat \"$t/wchan\" 2>/dev/null; \
     echo ==frozen; c=$(sed -n 's/^0:://p' \"$2/$1/cgroup\" 2>/dev/null); cat \"$3$c/cgroup.freeze\" 2>/dev/null; echo";

/// `/proc/<pid>/task/<tid>/stat`: the fields a stall needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub tid: u32,
    pub comm: String,
    /// `R` running or runnable, `S` asleep, `D` uninterruptible sleep, `T` stopped, `Z` zombie.
    pub state: char,
}

/// `<tid> (<comm>) <state> ...`. The name may hold spaces and parentheses, so it ends at the last `)`.
pub fn parse_stat(text: &str) -> Option<Stat> {
    let text = text.trim();
    let (head, rest) = text.rsplit_once(')')?;
    let (tid, comm) = head.split_once(" (")?;
    Some(Stat { tid: tid.trim().parse().ok()?, comm: comm.to_owned(), state: rest.trim_start().chars().next()? })
}

/// `/proc/<pid>/task/<tid>/schedstat`: `<run ns> <run queue wait ns> <timeslices>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sched {
    pub run_ns: u64,
    pub wait_ns: u64,
    pub slices: u64,
}

pub fn parse_schedstat(text: &str) -> Option<Sched> {
    let mut f = text.split_whitespace().map(str::parse::<u64>);
    Some(Sched { run_ns: f.next()?.ok()?, wait_ns: f.next()?.ok()?, slices: f.next()?.ok()? })
}

/// Whether a wait channel is an idle looper's (`epoll`); `None` when the kernel hides it (`0`, empty).
pub fn idle_wchan(text: &str) -> Option<bool> {
    let w = text.trim();
    if w.is_empty() || w == "0" || w == "-" {
        return None;
    }
    Some(w.contains("epoll") || w.contains("ep_poll"))
}

/// One read of the main thread, as [`POLL_SCRIPT`] prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Poll {
    pub stat: Stat,
    pub sched: Sched,
    /// See [`idle_wchan`].
    pub idle_wait: Option<bool>,
    /// The app's cgroup is frozen.
    pub frozen: bool,
}

/// What a [`POLL_SCRIPT`] run found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read {
    Thread(Poll),
    /// The thread's `stat` is empty: the app exited.
    Gone,
    /// Something is there but doesn't parse (a read of a file as it changes): skip it.
    Unreadable,
}

/// The reading in a [`POLL_SCRIPT`] output.
pub fn parse_poll(out: &str) -> Read {
    let (Some(stat), Some(sched)) = (section(out, "stat", Some("schedstat")), section(out, "schedstat", Some("wchan"))) else {
        return Read::Unreadable;
    };
    if stat.trim().is_empty() {
        return Read::Gone;
    }
    let (Some(stat), Some(sched)) = (parse_stat(stat), parse_schedstat(sched)) else { return Read::Unreadable };
    let idle_wait = idle_wchan(section(out, "wchan", Some("frozen")).unwrap_or(""));
    let frozen = section(out, "frozen", None).is_some_and(|f| f.trim() == "1");
    Read::Thread(Poll { stat, sched, idle_wait, frozen })
}

fn section<'a>(out: &'a str, name: &str, next: Option<&str>) -> Option<&'a str> {
    let start = out.find(&format!("=={name}\n"))? + name.len() + 3;
    let end = next.and_then(|n| out[start..].find(&format!("=={n}\n"))).map_or(out.len(), |i| start + i);
    Some(&out[start..end])
}

/// Why the main thread counts as stalled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Runnable and never scheduled.
    Starved,
    /// In uninterruptible sleep, or asleep outside the looper's `epoll` (a lock, a sleep, I/O).
    Blocked,
    /// Running at 90% of a core or more.
    Busy,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Starved => "starved",
            Kind::Blocked => "blocked",
            Kind::Busy => "busy",
        }
    }
}

/// A stall found: the main thread has been stalled since `since_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stall {
    pub since_ms: u64,
    pub stalled_ms: u64,
    pub kind: Kind,
}

/// Turns readings into at most one [`Stall`] per stall.
#[derive(Debug)]
pub struct Detector {
    threshold_ms: u64,
    prev: Option<(u64, Poll)>,
    stalled_since: Option<u64>,
    fired: bool,
}

impl Detector {
    pub fn new(threshold_ms: u64) -> Detector {
        Detector { threshold_ms, prev: None, stalled_since: None, fired: false }
    }

    /// The reading's verdict (`at_ms` is host monotonic milliseconds): `Some` the first time a
    /// stall reaches the threshold. A reading that isn't stalled ends the stall.
    pub fn observe(&mut self, at_ms: u64, poll: Poll) -> Option<Stall> {
        let prev = self.prev.replace((at_ms, poll.clone()));
        let (prev_at, prev) = prev?;
        let Some(kind) = classify(prev_at, &prev, at_ms, &poll) else {
            self.stalled_since = None;
            self.fired = false;
            return None;
        };
        let since_ms = *self.stalled_since.get_or_insert(prev_at);
        let stalled_ms = at_ms.saturating_sub(since_ms);
        if self.fired || stalled_ms < self.threshold_ms {
            return None;
        }
        self.fired = true;
        Some(Stall { since_ms, stalled_ms, kind })
    }
}

fn classify(prev_at: u64, prev: &Poll, at: u64, now: &Poll) -> Option<Kind> {
    if now.frozen || prev.frozen {
        return None;
    }
    let ran = now.sched.run_ns.saturating_sub(prev.sched.run_ns);
    let progressed = ran >= PROGRESS_NS || now.sched.slices != prev.sched.slices;
    match (now.stat.state, progressed) {
        ('R', false) => Some(Kind::Starved),
        ('D', false) => Some(Kind::Blocked),
        ('S', false) if now.idle_wait == Some(false) => Some(Kind::Blocked),
        ('R', true) => {
            let wall_ns = at.saturating_sub(prev_at).max(1) * 1_000_000;
            (ran.saturating_mul(1000) / wall_ns >= BUSY_PERMILLE).then_some(Kind::Busy)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
