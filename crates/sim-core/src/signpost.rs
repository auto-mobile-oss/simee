//! An iOS app's frames from Core Animation's commit signposts (#676): `log stream --signpost
//! --style ndjson` read in the device, parsed here into commit intervals and hitches.
//!
//! Instruments' Animation Hitches doesn't run on a simulator (xctrace: `Hitches is not supported
//! on this platform`), and no hitch signposts exist. What the device's unified log does carry per
//! app is a `Commit` signpost (subsystem `com.apple.coreanimation`) for each Core Animation
//! transaction commit, and UIKit's `UpdateSequence` (begin and end). On a test app that stalled
//! its main thread 60 ms every 500 ms, commit gaps were 16.7 ms normally and 83 ms at each stall
//! (5 frames, 4 missed): the cadence is the ground truth (docs/research/ios-app-frames.md).
//!
//! A frame here is the interval between two consecutive commits. Commits happen only when
//! something changed, so an interval of [`IDLE_GAP_NS`] or more is an idle app, not a hitch: it is
//! counted in [`Hitches::idle_gaps`] and left out of the frames. The rules are AutoMobile's and
//! Android's `gfxinfo`'s: janky is an interval over 1.5 vsync periods, missed vsyncs are
//! `round(interval / period) - 1` of those, and the UI thread is slow when an `UpdateSequence`
//! lasts longer than one period. What the log can't say stays out of [`Hitches::stats`] and is
//! named in [`UNAVAILABLE`] with the reason.
//!
//! Pure: lines in, numbers out. The stream and its thread are `sim-api`'s `frames::ios_stats`.

use std::collections::{HashMap, VecDeque};

use serde_json::Value;

use crate::frames::{AppFrameStats, DEFAULT_VSYNC_HZ};
use crate::logline::parse_unified_wall;

/// The subsystem of the `Commit` signpost.
pub const COMMIT_SUBSYSTEM: &str = "com.apple.coreanimation";
/// UIKit's subsystem, which carries `UpdateSequence`.
pub const UIKIT_SUBSYSTEM: &str = "com.apple.UIKit";

/// The predicate the device's `log stream` is given, so the device filters.
pub const PREDICATE: &str = "subsystem == \"com.apple.coreanimation\" OR subsystem == \"com.apple.UIKit\"";

/// The arguments of the in-device `log` that streams the signposts.
pub const LOG_ARGS: &[&str] = &["stream", "--signpost", "--style", "ndjson", "--predicate", PREDICATE];

/// An interval at least this long is the app idling between commits, not a frame.
pub const IDLE_GAP_NS: u64 = 250_000_000;

/// A frame is janky when its interval exceeds this many vsync periods.
pub const JANK_FACTOR: f64 = 1.5;

/// Commits and sequences kept per process.
pub const KEEP: usize = 8192;

/// Processes kept (the least recently committing leaves first).
pub const MAX_PIDS: usize = 64;

/// What `frame_stats` can't give on iOS, with the reason, for the fields Android has.
pub const UNAVAILABLE: &[(&str, &str)] = &[
    ("high_input_latency", "the log has no input-to-frame timing"),
    ("slow_bitmap_uploads", "the log has no render-thread stage timing"),
    ("slow_draw_commands", "the log has no render-thread stage timing"),
    ("deadline_missed", "no frame timeline: iOS has no FrameTimeline equivalent outside Instruments, which has no hitches on a simulator"),
];

/// Which signpost a line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Core Animation's `Commit`.
    Commit,
    /// UIKit's `UpdateSequence`.
    UpdateSequence,
}

/// A signpost's place in an interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Begin,
    End,
    Event,
}

/// One signpost line that matters here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signpost {
    pub pid: u32,
    pub kind: Kind,
    pub phase: Phase,
    /// The signpost id, which pairs a begin with its end.
    pub id: u64,
    /// Wall time, Unix ns (the line's `timestamp`, microsecond resolution).
    pub t_ns: u64,
}

/// One `log stream --style ndjson` line as a [`Signpost`]; `None` for everything else (other
/// log lines, other signposts, lines with no timestamp or pid).
pub fn parse(line: &str) -> Option<Signpost> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let o = v.as_object()?;
    if o.get("eventType")?.as_str()? != "signpostEvent" {
        return None;
    }
    let text = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("");
    let kind = match (text("subsystem"), text("signpostName")) {
        (COMMIT_SUBSYSTEM, "Commit") => Kind::Commit,
        (UIKIT_SUBSYSTEM, "UpdateSequence") => Kind::UpdateSequence,
        _ => return None,
    };
    let phase = match text("signpostType") {
        "begin" => Phase::Begin,
        "end" => Phase::End,
        "event" => Phase::Event,
        _ => return None,
    };
    let pid = u32::try_from(o.get("processID")?.as_u64()?).ok()?;
    let id = o.get("signpostID").and_then(Value::as_u64).unwrap_or(0);
    Some(Signpost { pid, kind, phase, id, t_ns: parse_unified_wall(o.get("timestamp")?.as_str()?)? })
}

/// One process's signposts.
#[derive(Debug, Default)]
struct Proc {
    /// Commit times, ns, in arrival order.
    commits: VecDeque<u64>,
    /// `UpdateSequence`s: (begin, duration), ns.
    sequences: VecDeque<(u64, u64)>,
    /// `UpdateSequence` begins waiting for their end.
    open: HashMap<u64, u64>,
}

fn keep<T>(q: &mut VecDeque<T>, item: T) {
    if q.len() == KEEP {
        q.pop_front();
    }
    q.push_back(item);
}

/// Every process's recent commits and sequences: a bounded ring each.
#[derive(Debug, Default)]
pub struct Tap {
    procs: HashMap<u32, Proc>,
}

impl Tap {
    /// Takes one signpost in. A commit counts at its `begin` (or its `event`, where it has no
    /// interval); its `end` adds nothing.
    pub fn push(&mut self, s: Signpost) {
        if !self.procs.contains_key(&s.pid) && self.procs.len() == MAX_PIDS {
            let oldest = self.procs.iter().min_by_key(|(_, p)| p.commits.back().copied().unwrap_or(0)).map(|(&pid, _)| pid);
            if let Some(pid) = oldest {
                self.procs.remove(&pid);
            }
        }
        let p = self.procs.entry(s.pid).or_default();
        match (s.kind, s.phase) {
            (Kind::Commit, Phase::Begin | Phase::Event) => keep(&mut p.commits, s.t_ns),
            (Kind::Commit, Phase::End) => {}
            (Kind::UpdateSequence, Phase::Begin) => {
                if p.open.len() >= KEEP {
                    p.open.clear();
                }
                p.open.insert(s.id, s.t_ns);
            }
            (Kind::UpdateSequence, Phase::End) => {
                if let Some(begin) = p.open.remove(&s.id) {
                    keep(&mut p.sequences, (begin, s.t_ns.saturating_sub(begin)));
                }
            }
            (Kind::UpdateSequence, Phase::Event) => {}
        }
    }

    /// Parses `line` and takes it in; whether it was a signpost that counted.
    pub fn push_line(&mut self, line: &str) -> bool {
        parse(line).map(|s| self.push(s)).is_some()
    }

    /// The processes with commits, most recent first, with their last commit's time.
    pub fn pids(&self) -> Vec<(u32, u64)> {
        let mut v: Vec<(u32, u64)> = self.procs.iter().filter_map(|(&pid, p)| Some((pid, *p.commits.back()?))).collect();
        v.sort_by_key(|&(_, t)| std::cmp::Reverse(t));
        v
    }

    /// Process `pid`'s frames over the `window_s` seconds before `now_ns`, at `refresh_hz` (≤ 0:
    /// 60). `None` when it has no commit in the window.
    pub fn hitches(&self, pid: u32, package: &str, now_ns: u64, window_s: f64, refresh_hz: f64) -> Option<Hitches> {
        let p = self.procs.get(&pid)?;
        let from = now_ns.saturating_sub((window_s * 1e9) as u64);
        let commits: Vec<u64> = p.commits.iter().copied().filter(|&t| t >= from).collect();
        let seqs: Vec<u64> = p.sequences.iter().filter(|(t, _)| *t >= from).map(|&(_, d)| d).collect();
        hitches(package, &commits, &seqs, refresh_hz, window_s)
    }
}

/// An app's frames over a window.
#[derive(Clone, Debug, PartialEq)]
pub struct Hitches {
    /// The same fields as Android's `frame_stats`, less [`UNAVAILABLE`]'s.
    pub stats: AppFrameStats,
    /// The vsync period the rules used, ms.
    pub period_ms: f64,
    /// Time the commits cover, seconds (the first to the last).
    pub covered_s: f64,
    /// Total time frames ran over their period, ms: Instruments' hitch time.
    pub hitch_ms: f64,
    /// The longest frame interval, ms.
    pub worst_ms: f64,
    /// Gaps of [`IDLE_GAP_NS`] or more between commits: the app was idle, not hitching.
    pub idle_gaps: u64,
}

/// `commits` (ns, ascending) and the `UpdateSequence` durations (ns) of one app as [`Hitches`];
/// `None` with fewer than two commits.
pub fn hitches(package: &str, commits: &[u64], sequence_ns: &[u64], refresh_hz: f64, window_s: f64) -> Option<Hitches> {
    let hz = if refresh_hz > 0.0 { refresh_hz } else { DEFAULT_VSYNC_HZ };
    let period = 1e9 / hz;
    let mut frames: Vec<f64> = Vec::new();
    let mut idle_gaps = 0;
    for w in commits.windows(2) {
        let gap = w[1].saturating_sub(w[0]);
        if gap >= IDLE_GAP_NS {
            idle_gaps += 1;
        } else {
            frames.push(gap as f64);
        }
    }
    if commits.len() < 2 || (frames.is_empty() && idle_gaps == 0) {
        return None;
    }
    let janky: Vec<f64> = frames.iter().copied().filter(|&f| f > period * JANK_FACTOR).collect();
    let missed: u64 = janky.iter().map(|&f| ((f / period).round() as u64).saturating_sub(1)).sum();
    let hitch_ns: f64 = frames.iter().map(|&f| (f - period).max(0.0)).filter(|&o| o > period * (JANK_FACTOR - 1.0)).sum();
    let mut sorted = frames.clone();
    sorted.sort_by(f64::total_cmp);
    let pct = |q: f64| -> Option<f64> {
        let n = sorted.len();
        (n > 0).then(|| sorted[((q * n as f64).ceil() as usize).clamp(1, n) - 1] / 1e6)
    };
    let total = frames.len() as u64;
    let stats = AppFrameStats {
        package: package.to_owned(),
        total_frames: total,
        janky_frames: janky.len() as u64,
        janky_pct: if total == 0 { 0.0 } else { janky.len() as f64 * 100.0 / total as f64 },
        p50_ms: pct(0.50),
        p90_ms: pct(0.90),
        p95_ms: pct(0.95),
        p99_ms: pct(0.99),
        missed_vsync: missed,
        slow_ui_thread: sequence_ns.iter().filter(|&&d| d as f64 > period).count() as u64,
        ..AppFrameStats::default()
    };
    let span = commits.last()?.saturating_sub(commits[0]) as f64 / 1e9;
    Some(Hitches {
        stats,
        period_ms: period / 1e6,
        covered_s: span.min(window_s),
        hitch_ms: hitch_ns / 1e6,
        worst_ms: sorted.last().map_or(0.0, |w| w / 1e6),
        idle_gaps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    /// After the fixture (2026-12) and within 1e9 s of it.
    const NOW: u64 = 2_000_000_000 * 1_000_000_000;
    const FIXTURE: &str = include_str!("../testdata/signpost-commit-stall-synthetic.ndjson");

    fn tap_of(text: &str) -> Tap {
        let mut tap = Tap::default();
        text.lines().for_each(|l| {
            tap.push_line(l);
        });
        tap
    }

    #[test]
    fn a_commit_line_parses_and_other_lines_do_not() {
        let first = FIXTURE.lines().find(|l| parse(l).is_some()).expect("a commit");
        let s = parse(first).expect("signpost");
        assert_eq!((s.pid, s.kind, s.phase), (99, Kind::Commit, Phase::Begin), "SpringBoard commits first");
        for line in [
            "",
            "not json",
            r#"{"eventType":"logEvent","subsystem":"com.apple.coreanimation","signpostName":"Commit"}"#,
            r#"{"eventType":"signpostEvent","subsystem":"com.apple.coreanimation","signpostName":"Transaction","signpostType":"begin","processID":1,"timestamp":"2026-12-04 10:00:00.000000+0100"}"#,
            r#"{"eventType":"signpostEvent","subsystem":"com.apple.coreanimation","signpostName":"Commit","signpostType":"begin","processID":1}"#,
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
    }

    #[test]
    fn the_injected_stalls_show_as_commit_gaps() {
        let tap = tap_of(FIXTURE);
        assert_eq!(tap.pids().first().map(|p| p.0), Some(4242));
        let h = tap.hitches(4242, "dev.simee.stall", NOW, 1e9, 60.0).expect("frames");
        // Four stalls of 83 ms (5 frames, 4 missed) among 16.7 ms frames; one idle gap, 1.2 s.
        assert_eq!(h.stats.janky_frames, 4);
        assert_eq!(h.stats.missed_vsync, 16);
        assert_eq!(h.idle_gaps, 1);
        assert!((h.worst_ms - 83.3).abs() < 0.5, "{}", h.worst_ms);
        assert!((h.stats.p50_ms.expect("p50") - 16.7).abs() < 0.5);
        assert!(h.stats.p99_ms.expect("p99") > 80.0);
        assert!((h.hitch_ms - 4.0 * (83.3 - 16.7)).abs() < 2.0, "{}", h.hitch_ms);
        assert!(h.stats.janky_pct > 0.0 && h.stats.janky_pct < 100.0);
        // UpdateSequences pair by id: the two that ran past 16.7 ms.
        assert_eq!(h.stats.slow_ui_thread, 2);
        // Fields the log can't give stay zero, and UNAVAILABLE names them.
        assert_eq!((h.stats.deadline_missed, h.stats.high_input_latency), (0, 0));
        assert!(UNAVAILABLE.iter().any(|(f, _)| *f == "deadline_missed"));
        // Another process has no frames.
        assert_eq!(tap.hitches(1, "x", NOW, 1e9, 60.0), None);
    }

    #[test]
    fn a_steady_app_has_no_jank_and_a_120_hz_display_judges_tighter() {
        let steady: Vec<u64> = (0..100).map(|i| i * 16_667_000).collect();
        let h = hitches("a", &steady, &[], 60.0, 10.0).expect("frames");
        assert_eq!((h.stats.total_frames, h.stats.janky_frames, h.stats.missed_vsync), (99, 0, 0));
        assert_eq!(h.hitch_ms, 0.0);
        // The same cadence on a 120 Hz display is every frame one vsync late (1 missed each).
        let h = hitches("a", &steady, &[], 120.0, 10.0).expect("frames");
        assert_eq!((h.stats.janky_frames, h.stats.missed_vsync), (99, 99));
    }

    #[test]
    fn idle_gaps_are_not_frames_and_one_commit_is_nothing() {
        assert_eq!(hitches("a", &[5 * MS], &[], 60.0, 10.0), None);
        let h = hitches("a", &[0, 16 * MS, 2_000 * MS, 2_016 * MS], &[], 60.0, 10.0).expect("frames");
        assert_eq!((h.stats.total_frames, h.stats.janky_frames, h.idle_gaps), (2, 0, 1));
        // Only idle gaps: still a report (the app is there, it just isn't drawing).
        let h = hitches("a", &[0, 2_000 * MS], &[], 60.0, 10.0).expect("frames");
        assert_eq!((h.stats.total_frames, h.idle_gaps, h.stats.p50_ms), (0, 1, None));
    }

    #[test]
    fn the_window_cuts_old_commits_and_rings_are_bounded() {
        let tap = tap_of(FIXTURE);
        let all = tap.hitches(4242, "a", NOW, 1e9, 60.0).expect("all");
        // The commits end well before NOW: nothing is in a 1 s window.
        assert_eq!(tap.hitches(4242, "a", NOW, 1.0, 60.0), None);
        assert!(all.stats.total_frames > 40);
        let mut tap = Tap::default();
        for i in 0..(KEEP as u64 + 10) {
            tap.push(Signpost { pid: 7, kind: Kind::Commit, phase: Phase::Event, id: 0, t_ns: i * MS });
        }
        assert_eq!(tap.procs[&7].commits.len(), KEEP);
        for pid in 0..(MAX_PIDS as u32 + 5) {
            tap.push(Signpost { pid: 100 + pid, kind: Kind::Commit, phase: Phase::Event, id: 0, t_ns: 1_000_000 * MS + u64::from(pid) });
        }
        assert_eq!(tap.procs.len(), MAX_PIDS);
    }

    #[test]
    fn a_commit_with_an_end_counts_once() {
        let mut tap = Tap::default();
        for (phase, t) in [(Phase::Begin, 0), (Phase::End, 2 * MS), (Phase::Begin, 17 * MS), (Phase::End, 19 * MS)] {
            tap.push(Signpost { pid: 1, kind: Kind::Commit, phase, id: 1, t_ns: t });
        }
        assert_eq!(tap.hitches(1, "a", 20 * MS, 1.0, 60.0).expect("frames").stats.total_frames, 1);
    }
}
