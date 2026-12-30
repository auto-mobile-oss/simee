//! `recording-ring`: `sim_recording::recording::ring::Ring`, the always-on ring of the last
//! `window` of video segments and track lines under a byte budget, driven through `Push`, `Append`,
//! `Advance`, `Resize` and `Snapshot` (`crates/sim-recording/src/recording/ring.rs`).
//!
//! A snapshot is a recording a user keeps, so the model checks what a saved file would hold. One
//! clock runs through the model: segments are contiguous (each starts where the last ended and
//! lasts up to `SEGMENT_NS`), track lines are appended at the clock, in order (the code allows a
//! flow written at its end to be out of order, `track.rs:22`, so the model doesn't write one).
//!
//! Invariants, after every action:
//! - `budget`: bytes held stay within the budget plus the newest segment and its init segment
//!   (`trim` never drops the newest one; tracks are capped at `budget / 8` each).
//! - `window`: with more than one segment held, the span is at most the window plus one segment;
//!   a snapshot starts at an IDR, its segments are contiguous, and a `Some(seconds)` snapshot
//!   reaches back at most `seconds` plus one segment. Track lines are never older than the window
//!   plus one segment before the track's newest time.
//! - `ordered`: segments and track lines in a snapshot are in time order; a segment that doesn't
//!   start at an IDR or starts before the newest is refused.
//! - `evicted-monotonic`: the evicted count only grows, and evicted plus held is what was pushed.
//!
//! `--plant-bug` skips the ring's `resize` (the tracks' and the video's new limits are never
//! applied), the shape of the bug the issue named: an eviction path that leaves a limit stale.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_recording::recording::SEGMENT_NS;
use sim_recording::recording::ring::{PushError, Ring, Segment, Track};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "resize-skipped";
const MS: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Kind {
    /// An IDR segment starting where the last ended.
    Key,
    /// A segment whose first sample isn't an IDR.
    Delta,
    /// A segment that starts before the newest one held.
    Stale,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Push { dur_ms: u16, size: u16, kind: Kind, reinit: bool },
    Append { track: u8, len: u8 },
    Advance { ms: u16 },
    Resize { seconds: u8, budget: u32 },
    Snapshot { seconds: Option<u8> },
}

pub struct Bench {
    ring: Ring,
    window_ns: u64,
    budget: u64,
    /// Where the next segment starts, and the ring's clock.
    next_ns: u64,
    now_ns: u64,
    init: Arc<[u8]>,
    pushed: u64,
    evicted: u64,
    /// Per track: its newest time (a line or an advance).
    newest: [Option<i64>; 4],
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

impl Bench {
    fn check(&mut self) -> Result<(), Failure> {
        let ring = &self.ring;
        if ring.evicted() < self.evicted {
            return Err(breach("evicted-monotonic", format!("evicted went from {} to {}", self.evicted, ring.evicted())));
        }
        self.evicted = ring.evicted();
        if self.evicted + ring.segments() as u64 != self.pushed {
            return Err(breach(
                "evicted-monotonic",
                format!("{} evicted + {} held != {} pushed", self.evicted, ring.segments(), self.pushed),
            ));
        }
        let Some(snap) = ring.snapshot(None) else { return Ok(()) };
        let newest = snap.segments.last().map_or(0, |s| s.media.len() as u64 + s.init.len() as u64);
        if ring.bytes() > self.budget + newest {
            return Err(breach(
                "budget",
                format!("{} bytes held over the budget {} plus the newest segment {newest}", ring.bytes(), self.budget),
            ));
        }
        let (t0, t1) = ring.span().ok_or_else(|| breach("window", "a snapshot but no span"))?;
        if ring.segments() > 1 && t1 - t0 > self.window_ns + SEGMENT_NS {
            return Err(breach(
                "window",
                format!("{} segments span {} ms, window {} ms", ring.segments(), (t1 - t0) / MS, self.window_ns / MS),
            ));
        }
        self.check_snapshot(None)?;
        Ok(())
    }

    fn check_snapshot(&self, seconds: Option<u8>) -> Result<(), Failure> {
        let snap = self.ring.snapshot(seconds.map(|s| Duration::from_secs(u64::from(s))));
        let Some(snap) = snap else {
            // No segment held yet: nothing to save.
            return if self.ring.segments() == 0 { Ok(()) } else { Err(breach("window", "no snapshot of a ring with segments")) };
        };
        let first = snap.segments.first().ok_or_else(|| breach("window", "a snapshot with no segment"))?;
        if first.idr_t_ns.first() != Some(&first.t_ns) {
            return Err(breach("window", format!("a snapshot starts at {} ns, not at an IDR", first.t_ns)));
        }
        for pair in snap.segments.windows(2) {
            if pair[1].t_ns < pair[0].t_ns || pair[1].t_ns != pair[0].end_ns {
                return Err(breach("ordered", format!("segments at {} and {} ns aren't contiguous", pair[0].t_ns, pair[1].t_ns)));
            }
        }
        let span = snap.t1_ns() - snap.t0_ns();
        let reach = seconds.map_or(self.window_ns, |s| (u64::from(s) * 1_000 * MS).min(self.window_ns));
        if span > reach + SEGMENT_NS {
            return Err(breach("window", format!("a snapshot of {} ms for {} ms asked", span / MS, reach / MS)));
        }
        for (track, lines) in &snap.tracks {
            let mut last = i64::MIN;
            for (t, _) in lines {
                if *t < last {
                    return Err(breach("ordered", format!("{} lines out of order: {t} after {last}", track.name())));
                }
                last = *t;
            }
            if let (Some(&(oldest, _)), Some(newest)) = (lines.first(), self.newest[*track as usize]) {
                let age = u64::try_from(newest - oldest).unwrap_or(0);
                if age > self.window_ns + SEGMENT_NS {
                    return Err(breach(
                        "window",
                        format!("a {} line {} ms older than the track's newest, window {} ms", track.name(), age / MS, self.window_ns / MS),
                    ));
                }
            }
        }
        Ok(())
    }
}

pub struct RingHost;

impl Host for RingHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        let (window_ns, budget) = (30 * 1_000 * MS, 64 << 10);
        Ok(Bench {
            ring: Ring::new(Duration::from_nanos(window_ns), budget),
            window_ns,
            budget,
            next_ns: 0,
            now_ns: 0,
            init: Arc::from(vec![0u8; 40]),
            pushed: 0,
            evicted: 0,
            newest: [None; 4],
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let out = match action {
            Act::Push { dur_ms, size, kind, reinit } => {
                if reinit {
                    b.init = Arc::from(vec![1u8; 24 + usize::from(size % 32)]);
                }
                if matches!(kind, Kind::Stale) && b.next_ns <= SEGMENT_NS {
                    // Not yet before the newest segment; nothing to refuse.
                    return Ok(json!({ "skip": true }));
                }
                let dur = (u64::from(dur_ms).clamp(1, 2_000)) * MS;
                let (t_ns, idr) = match kind {
                    Kind::Key => (b.next_ns, vec![b.next_ns]),
                    Kind::Delta => (b.next_ns, vec![]),
                    Kind::Stale => (b.next_ns.saturating_sub(SEGMENT_NS + 1), vec![b.next_ns.saturating_sub(SEGMENT_NS + 1)]),
                };
                let segment = Segment {
                    t_ns,
                    end_ns: t_ns + dur,
                    idr_t_ns: idr,
                    samples: 1,
                    media: Arc::from(vec![7u8; usize::from(size) + 1]),
                    init: b.init.clone(),
                };
                let got = b.ring.push(segment);
                match (kind, got) {
                    (Kind::Key, Ok(())) => {
                        b.pushed += 1;
                        b.next_ns += dur;
                        b.now_ns = b.now_ns.max(b.next_ns);
                    }
                    (Kind::Delta, Err(PushError::NotAtIdr { .. })) => {}
                    (Kind::Stale, Err(PushError::OutOfOrder { .. })) => {}
                    (kind, got) => return Err(breach("ordered", format!("a {kind:?} segment got {got:?}"))),
                }
                json!({ "push": format!("{kind:?}"), "held": b.ring.segments() })
            }
            Act::Append { track, len } => {
                let track = Track::ALL[usize::from(track) % 4];
                let t = i64::try_from(b.now_ns).unwrap_or(i64::MAX);
                let mut line = format!("{{\"t\":{t}}}").into_bytes();
                line.resize(line.len() + usize::from(len), b'x');
                b.ring.append(track, t, &line);
                let slot = &mut b.newest[track as usize];
                *slot = Some(slot.map_or(t, |n| n.max(t)));
                json!({ "append": track.name(), "lines": b.ring.lines(track) })
            }
            Act::Advance { ms } => {
                b.now_ns += u64::from(ms) * 10 * MS;
                let now = i64::try_from(b.now_ns).unwrap_or(i64::MAX);
                b.ring.advance(now);
                for n in &mut b.newest {
                    *n = Some(n.map_or(now, |n| n.max(now)));
                }
                json!({ "now_ms": b.now_ns / MS })
            }
            Act::Resize { seconds, budget } => {
                b.window_ns = u64::from(seconds % 60 + 5) * 1_000 * MS;
                b.budget = u64::from(budget % (96 << 10)) + 1_024;
                if !b.planted {
                    b.ring.resize(Duration::from_nanos(b.window_ns), b.budget);
                }
                json!({ "window_ms": b.window_ns / MS, "budget": b.budget })
            }
            Act::Snapshot { seconds } => {
                b.check_snapshot(seconds)?;
                json!({ "snapshot": seconds })
            }
        };
        b.check()?;
        Ok(out)
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "segments": b.ring.segments(), "bytes": b.ring.bytes(), "evicted": b.ring.evicted(), "now_ms": b.now_ns / MS }))
    }
}

pub struct RecordingRingTest;

impl Test for RecordingRingTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "recording-ring".into(),
            description: Some("the recording ring's window, byte budget and track order across pushes, resizes and snapshots".into()),
            max_steps: Some(40),
            bug: Some(BUG.into()),
            hosts: vec!["ring".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ring", RingHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for (dur_ms, size) in [(2_000, 40), (1_500, 2_000), (900, 9_000), (2_000, 30_000)] {
            c.push(Choice::exact(Act::Push { dur_ms, size, kind: Kind::Key, reinit: false }).weight(4));
        }
        c.push(Choice::exact(Act::Push { dur_ms: 2_000, size: 500, kind: Kind::Key, reinit: true }));
        c.push(Choice::exact(Act::Push { dur_ms: 1_000, size: 100, kind: Kind::Delta, reinit: false }));
        c.push(Choice::exact(Act::Push { dur_ms: 1_000, size: 100, kind: Kind::Stale, reinit: false }));
        for track in 0..4 {
            for len in [0, 60, 200] {
                c.push(Choice::exact(Act::Append { track, len }).weight(2));
            }
        }
        for ms in [10, 100, 400, 2_000] {
            c.push(Choice::exact(Act::Advance { ms }).weight(2));
        }
        for (seconds, budget) in [(0, 60_000), (5, 8_000), (25, 3_000), (55, 90_000), (10, 1_024)] {
            c.push(Choice::exact(Act::Resize { seconds, budget }));
        }
        for seconds in [None, Some(0), Some(7), Some(60)] {
            c.push(Choice::exact(Act::Snapshot { seconds }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("ring", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
