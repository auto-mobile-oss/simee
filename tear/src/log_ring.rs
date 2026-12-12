//! `log-ring`: `sim_core::log_stream::Ring`, the byte-budgeted ring of an iOS device's kept
//! `log stream` lines and the windows (`last`) read from it.
//!
//! `Push` keeps a stamped line (a compact line's own timestamp, `advance` ms after the last one, and
//! arriving at that time, so the device's clock reads true), `Cont` a continuation line (no
//! stamp: it goes with the line before it, into a window and out of the ring), and `Window` reads
//! the lines of the `last` before now. The ring's capacity is a few lines', so pushes evict.
//!
//! The model keeps every line ever pushed. The ring holds a suffix of them (its `len`), so the lines
//! evicted are the prefix, and the answers are checked against that:
//! - `budget`: the bytes held are the kept lines' `entry_cost` and stay within the capacity.
//! - `no-gap-no-repeat`: a window that answers is exactly the kept lines stamped within `last`,
//!   in order, once each, after the preamble; none that was evicted is missing from it silently.
//! - `evicted-counted`: a window answers `None` exactly when it reaches back before the stream
//!   started or to a line the ring evicted (the newest stamp among those), and never otherwise.
//!
//! `--plant-bug` (`window-skips-oldest`) drops the oldest line of an answer once the ring has
//! evicted any: a window that skips a line without saying so. The real ring is not changed.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::log_stream::{Ring, entry_cost};
use std::time::Duration;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "window-skips-oldest";
const HEADER: &str = "Timestamp               Ty Process[PID:TID]";
/// 2026-11-26 21:35:04.000 as Unix milliseconds, the stream's start.
const T: i64 = 1_795_728_904_000;
const CAPACITY: usize = 1_500;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Push { len: usize, advance: i64 },
    Cont { len: usize },
    Window { secs: u64 },
}

pub struct Bench {
    ring: Ring,
    /// Every line pushed after the header: its stamp (as a time) and text.
    all: Vec<(i64, String)>,
    /// The time of the newest stamped line.
    now: i64,
    planted: bool,
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

/// A compact line logged at `ms` (on 2026-11-26, the evening: it stays within the day).
fn line(ms: i64, text: &str) -> String {
    let of_day = 77_704 + (ms - T) / 1_000;
    let milli = (ms - T).rem_euclid(1_000);
    format!("2026-11-26 {:02}:{:02}:{:02}.{milli:03} Df a[1:2] {text}", of_day / 3_600, of_day / 60 % 60, of_day % 60)
}

fn text(len: usize, tag: usize) -> String {
    let mut s = format!("#{tag} ");
    while s.len() < len {
        s.push('x');
    }
    s
}

impl Bench {
    fn check_budget(&self) -> Result<(), Failure> {
        let kept = self.all.len() - self.ring.len();
        let cost: usize = self.all[kept..].iter().map(|(_, l)| entry_cost(l)).sum();
        if self.ring.bytes() != cost || self.ring.bytes() > CAPACITY {
            return Err(breach(
                "budget",
                format!(
                    "the ring holds {} lines, {} bytes by its count; the kept lines cost {cost}, the capacity is {CAPACITY}",
                    self.ring.len(),
                    self.ring.bytes()
                ),
            ));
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
        let mut ring = Ring::new(CAPACITY, T);
        ring.push(T, HEADER);
        Ok(Bench { ring, all: Vec::new(), now: T, planted: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let n = b.all.len();
        // A continuation line has no stamp, so it needs a line to follow.
        let action = match action {
            Act::Cont { len } if b.all.is_empty() => Act::Push { len, advance: 1 },
            a => a,
        };
        match action {
            Act::Push { len, advance } => {
                b.now = (b.now + advance).min(T + 3_000_000);
                let l = line(b.now, &text(len, n));
                b.ring.push(b.now, &l);
                b.all.push((b.now, l));
            }
            Act::Cont { len } => {
                let l = format!("  continued {}", text(len, n));
                let at = b.all.last().map_or(T, |(t, _)| *t);
                b.ring.push(b.now, &l);
                b.all.push((at, l));
            }
            Act::Window { secs } => {
                let last = Duration::from_secs(secs);
                let got = b.ring.window(b.now, last);
                b.check_budget()?;
                let evicted = b.all.len() - b.ring.len();
                let since = b.now - i64::try_from(last.as_millis()).unwrap_or(i64::MAX);
                let before_start = since < T;
                let dropped = b.all[..evicted].iter().map(|(t, _)| *t).max();
                let must_refuse = before_start || b.ring.len() < b.all.len() && dropped.is_some_and(|d| d >= since);
                return match got {
                    None if !must_refuse => Err(breach(
                        "evicted-counted",
                        format!(
                            "a window of {secs} s answered None, but it reaches back to {since}, after what was evicted ({dropped:?}) and the start {T}"
                        ),
                    )),
                    Some(lines) if must_refuse => Err(breach(
                        "evicted-counted",
                        format!(
                            "a window of {secs} s answered {} lines, but it reaches a line the ring evicted ({dropped:?} >= {since}) or the start",
                            lines.len()
                        ),
                    )),
                    None => Ok(json!({ "window": null })),
                    Some(mut lines) => {
                        if b.planted && evicted > 0 && lines.len() > 1 {
                            lines.remove(1);
                        }
                        let want: Vec<&str> = b.all[evicted..].iter().filter(|(t, _)| *t >= since).map(|(_, l)| l.as_str()).collect();
                        let body: Vec<&str> = lines.iter().skip(1).map(String::as_str).collect();
                        if lines.first().map(String::as_str) != Some(HEADER) || body != want {
                            return Err(breach(
                                "no-gap-no-repeat",
                                format!(
                                    "a window of {secs} s has {} lines after the header; the kept lines within it are {} ({} evicted)",
                                    body.len(),
                                    want.len(),
                                    evicted
                                ),
                            ));
                        }
                        Ok(json!({ "window": lines.len() }))
                    }
                };
            }
        }
        b.check_budget()?;
        Ok(json!({ "kept": b.ring.len(), "bytes": b.ring.bytes() }))
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "pushed": b.all.len(), "kept": b.ring.len(), "bytes": b.ring.bytes() }))
    }
}

pub struct LogRingTest;

impl Test for LogRingTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "log-ring".into(),
            description: Some("the log stream's byte-budgeted ring and its windows".into()),
            max_steps: Some(14),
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
        for len in [20, 120, 400] {
            for advance in [1, 2_000] {
                c.push(Choice::exact(Act::Push { len, advance }));
            }
        }
        c.push(Choice::exact(Act::Cont { len: 60 }));
        for secs in [5, 60, 600] {
            c.push(Choice::exact(Act::Window { secs }));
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
