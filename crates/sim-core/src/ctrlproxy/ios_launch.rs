//! Telling a slow iOS CtrlProxy runner launch from a stuck or failed one (#3640), after AutoMobile's
//! `IosRunnerLaunchProgress`, `IosRunnerLaunchFailure` and `IosRunnerLaunchWindow` (commit `70ee1eb20e`).
//!
//! A runner that is still burning CPU is progressing, so its launch window may grow; one that can't
//! bind its port or that xcodebuild keeps restarting is failed however long it has been. Everything
//! here is pure: the caller runs `ps` and passes the output, and a [`Clock`] supplies the time.

use std::collections::{HashMap, HashSet};

/// New CPU, in ms, a runner tree must burn since the last sample for the window to grow.
pub const PROGRESS_THRESHOLD_MS: u64 = 100;
/// A launch is never extended past this long after it started.
pub const MAX_PROGRESS_LAUNCH_MS: u64 = 300_000;
/// The longest single extension.
pub const MAX_EXTENSION_MS: u64 = 60_000;

/// Largest value JavaScript's `Number.isSafeInteger` accepts, which AutoMobile's parser stops at.
const MAX_SAFE_MS: f64 = 9_007_199_254_740_991.0;

/// Parses macOS `ps` TIME (`[dd-]hh:mm:ss` or `mm:ss.ss`, minutes unbounded without an hours field) into
/// milliseconds. `None` for anything else: a field out of range (seconds, or minutes beside hours, at 60
/// or more), days without hours, or a total too large to count.
pub fn cpu_time_ms(value: &str) -> Option<u64> {
    let (days, rest) = match value.split_once('-') {
        Some((d, rest)) => (Some(digits(d)?), rest),
        None => (None, value),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [m, s] if days.is_none() => (None, digits(m)?, *s),
        [h, m, s] => (Some(digits(h)?), digits(m)?, *s),
        _ => return None,
    };
    let seconds = seconds_field(seconds)?;
    if seconds >= 60.0 || (hours.is_some() && minutes >= 60) {
        return None;
    }
    let total_s = (days.unwrap_or(0) as f64 * 24.0 + hours.unwrap_or(0) as f64) * 3600.0 + minutes as f64 * 60.0 + seconds;
    let ms = (total_s * 1000.0).round();
    (ms <= MAX_SAFE_MS).then_some(ms as u64)
}

fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `ss` or `ss.fraction`, both parts digits.
fn seconds_field(s: &str) -> Option<f64> {
    let (whole, fraction) = match s.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (s, None),
    };
    digits(whole)?;
    if let Some(f) = fraction {
        digits(f)?;
    }
    s.parse().ok()
}

/// Sums CPU over the runner tree from a `ps -axo pid=,ppid=,time=` table: the descendants of
/// `xcodebuild_pid` plus those of each of `device_roots`. Rows that aren't exactly pid, ppid and
/// TIME are skipped; a row whose TIME doesn't parse, or a table without `xcodebuild_pid`, gives `None`.
///
/// The device's `launchd_sim` is deliberately left out (see [`ctrlproxy_roots`]).
pub fn runner_tree_cpu_ms(table: &str, xcodebuild_pid: u32, device_roots: &[u32]) -> Option<u64> {
    let mut cpu: HashMap<u32, u64> = HashMap::new();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for line in table.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(ppid), Some(time), None) = (fields.next(), fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let (Some(pid), Some(ppid)) = (digits(pid).and_then(|p| u32::try_from(p).ok()), digits(ppid).and_then(|p| u32::try_from(p).ok()))
        else {
            continue;
        };
        cpu.insert(pid, cpu_time_ms(time)?);
        children.entry(ppid).or_default().push(pid);
    }
    if !cpu.contains_key(&xcodebuild_pid) {
        return None;
    }
    let mut included = HashSet::new();
    let mut queue = vec![xcodebuild_pid];
    queue.extend_from_slice(device_roots);
    let mut next = 0;
    while next < queue.len() {
        let pid = queue[next];
        next += 1;
        if included.insert(pid) {
            queue.extend(children.get(&pid).into_iter().flatten());
        }
    }
    Some(included.iter().map(|pid| cpu.get(pid).copied().unwrap_or(0)).fold(0, u64::saturating_add))
}

/// The pids of a device's CtrlProxy host processes, from `ps -o pid= -o args=` rows of the processes
/// whose command line already matched the device's udid. The runner app lives under the device's data
/// container, so its command line carries the udid and `CtrlProxy`. The device's `launchd_sim` (udid
/// only) is excluded: an idle booted simulator burns CPU all the time and would make a frozen runner
/// look like it is progressing.
pub fn ctrlproxy_roots(rows: &str) -> Vec<u32> {
    rows.lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let end = line.find(|c: char| !c.is_ascii_digit())?;
            let (pid, args) = line.split_at(end);
            let args = args.strip_prefix(char::is_whitespace)?;
            (!args.is_empty() && args.contains("CtrlProxy")).then(|| pid.parse().ok())?
        })
        .collect()
}

/// Why a runner launch is definitively lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    /// The runner's listener couldn't bind its port.
    ListenerBindFailed,
    /// xcodebuild restarted a run that never served (every captured occurrence ran 0 tests).
    RunnerLost,
}

impl FailureReason {
    /// The name AutoMobile and the API use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ListenerBindFailed => "listener-bind-failed",
            Self::RunnerLost => "runner-lost",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchFailure {
    pub reason: FailureReason,
    /// The output, whitespace collapsed to single spaces.
    pub detail: String,
}

/// Classifies runner output. Only definitive failures count: benign Network.framework diagnostics
/// (a failed `SO_NECP_LISTENUUID` setsockopt, say) classify as nothing, and `listener failed` needs
/// `Address already in use` beside it. A bind failure wins over a restart. Health is checked before
/// this, so a runner that answers wins over both.
pub fn classify_output(output: &str) -> Option<LaunchFailure> {
    let reason = if output.contains("listener failed") && output.contains("Address already in use") {
        FailureReason::ListenerBindFailed
    } else if output.contains("Restarting after unexpected exit, crash, or test timeout") {
        FailureReason::RunnerLost
    } else {
        return None;
    };
    Some(LaunchFailure { reason, detail: output.split_whitespace().collect::<Vec<_>>().join(" ") })
}

/// Failure evidence per tracked process generation: the first failure recorded for a pid wins until
/// it is cleared.
#[derive(Debug, Default)]
pub struct LaunchFailures(HashMap<u32, LaunchFailure>);

impl LaunchFailures {
    pub fn record(&mut self, pid: u32, failure: LaunchFailure) {
        self.0.entry(pid).or_insert(failure);
    }

    pub fn get(&self, pid: u32) -> Option<&LaunchFailure> {
        self.0.get(&pid)
    }

    pub fn clear(&mut self, pid: u32) {
        self.0.remove(&pid);
    }
}

/// A monotonic clock in milliseconds, injected so the window is testable.
pub trait Clock {
    fn now_ms(&self) -> u64;
}

/// One launch's progress accounting.
#[derive(Debug)]
pub struct LaunchWindow<C: Clock> {
    clock: C,
    started_at: u64,
    deadline_ms: u64,
    window_ms: u64,
    extensions: u32,
    previous_cpu_ms: Option<u64>,
}

impl<C: Clock> LaunchWindow<C> {
    /// A launch that starts now and is first due `window_ms` from now.
    pub fn new(clock: C, window_ms: u64) -> Self {
        let started_at = clock.now_ms();
        Self { clock, started_at, deadline_ms: started_at.saturating_add(window_ms), window_ms, extensions: 0, previous_cpu_ms: None }
    }

    /// When the launch is currently due, on the clock's timeline.
    pub fn deadline_ms(&self) -> u64 {
        self.deadline_ms
    }

    /// Whether the launch has run [`MAX_PROGRESS_LAUNCH_MS`], whatever its progress.
    pub fn ceiling_reached(&self) -> bool {
        self.clock.now_ms().saturating_sub(self.started_at) >= MAX_PROGRESS_LAUNCH_MS
    }

    /// Takes the baseline sample (`None` when unavailable).
    pub fn initialize(&mut self, sample: impl FnOnce() -> Option<u64>) {
        self.previous_cpu_ms = sample();
    }

    /// Extends the deadline if the runner tree burned at least [`PROGRESS_THRESHOLD_MS`] of new CPU
    /// since the last sample. The `n`th extension adds `window * 2^(n-1)`, at most [`MAX_EXTENSION_MS`];
    /// the deadline never passes the ceiling or `caller_deadline_ms`. Returns whether it moved.
    /// `sample` isn't called once the ceiling or the caller's deadline has passed; an unavailable
    /// sample, or no baseline, counts as no progress.
    pub fn extend(&mut self, caller_deadline_ms: u64, sample: impl FnOnce() -> Option<u64>) -> bool {
        if self.ceiling_reached() || self.clock.now_ms() >= caller_deadline_ms {
            return false;
        }
        let cpu = sample();
        let delta = match (cpu, self.previous_cpu_ms) {
            (Some(now), Some(before)) => now.saturating_sub(before),
            _ => 0,
        };
        self.previous_cpu_ms = cpu;
        if delta < PROGRESS_THRESHOLD_MS {
            return false;
        }
        self.extensions = self.extensions.saturating_add(1);
        let step = self.window_ms.saturating_mul(1u64.checked_shl(self.extensions - 1).unwrap_or(u64::MAX)).min(MAX_EXTENSION_MS);
        let next =
            self.deadline_ms.saturating_add(step).min(self.started_at.saturating_add(MAX_PROGRESS_LAUNCH_MS)).min(caller_deadline_ms);
        if next <= self.clock.now_ms() {
            return false;
        }
        self.deadline_ms = next;
        true
    }
}

#[cfg(test)]
mod tests;
