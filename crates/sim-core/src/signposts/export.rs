//! A collection's intervals as perf-store rows and as a Perfetto trace (#3305): pure, no store and
//! no clock reads; `sim-api` supplies the clock offset and writes the results.
//!
//! The trace is a hand-written `Trace { repeated TracePacket packet = 1; }` (field numbers from
//! Perfetto's `protos/perfetto/trace/*.proto`, the ones [`crate::perfetto`]'s reader walks), on the
//! `CLOCK_BOOTTIME` in nanoseconds (the id sim-trace's reader and sim-recording's export use) holding the host uptime seconds the signpost times are on; a viewer shows them relative to the trace's start. One
//! process track per pid (`<pid>`), under it lanes `lane N`: slices on one track must nest, so an
//! interval goes to the first lane whose open slices contain it, or a new lane. An unpaired end is
//! an instant named `<name> (unpaired end)`; a begin still open at the stop is a slice ended at the
//! stop, named `<name> (open)`; an event is an instant.

use std::collections::BTreeMap;

use super::{Collected, Point};

/// Perf rows `(metric, wall ms, value)` in time order, for `Writer::push`: each point's uptime
/// stamp moved onto the wall clock by `wall_minus_uptime_ms`, rounded to a millisecond.
pub fn store_rows(points: &[Point], wall_minus_uptime_ms: f64) -> Vec<(String, i64, f64)> {
    let mut rows: Vec<(String, i64, f64)> = points
        .iter()
        .filter(|p| p.at_ms.is_finite() && p.value_ms.is_finite() && p.value_ms >= 0.0)
        .map(|p| (p.metric.clone(), (p.at_ms + wall_minus_uptime_ms).round() as i64, p.value_ms))
        .collect();
    rows.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

// TracePacket
const PACKET_TIMESTAMP: u32 = 8;
const PACKET_SEQUENCE_ID: u32 = 10;
const PACKET_TRACK_EVENT: u32 = 11;
const PACKET_TIMESTAMP_CLOCK_ID: u32 = 58;
const PACKET_TRACK_DESCRIPTOR: u32 = 60;
// TrackDescriptor
const DESC_UUID: u32 = 1;
const DESC_NAME: u32 = 2;
const DESC_PROCESS: u32 = 3;
const DESC_PARENT: u32 = 5;
// TrackEvent
const EVENT_TYPE: u32 = 9;
const EVENT_TRACK_UUID: u32 = 11;
const EVENT_CATEGORY: u32 = 22;
const EVENT_NAME: u32 = 23;
const TYPE_BEGIN: u64 = 1;
const TYPE_END: u64 = 2;
const TYPE_INSTANT: u64 = 3;
const CLOCK_BOOTTIME: u64 = 6;
const SEQUENCE: u64 = 1;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn int(out: &mut Vec<u8>, field: u32, v: u64) {
    varint(out, u64::from(field) << 3);
    varint(out, v);
}

fn bytes(out: &mut Vec<u8>, field: u32, body: &[u8]) {
    varint(out, u64::from(field) << 3 | 2);
    varint(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn packet(timestamp: Option<u64>, body: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(ts) = timestamp {
        int(&mut out, PACKET_TIMESTAMP, ts);
        int(&mut out, PACKET_TIMESTAMP_CLOCK_ID, CLOCK_BOOTTIME);
    }
    int(&mut out, PACKET_SEQUENCE_ID, SEQUENCE);
    body(&mut out);
    out
}

fn descriptor(uuid: u64, name: &str, parent: Option<u64>, pid: Option<u32>) -> Vec<u8> {
    packet(None, |out| {
        let mut d = Vec::new();
        int(&mut d, DESC_UUID, uuid);
        bytes(&mut d, DESC_NAME, name.as_bytes());
        if let Some(pid) = pid {
            let mut p = Vec::new();
            int(&mut p, 1, u64::from(pid));
            bytes(&mut d, DESC_PROCESS, &p);
        }
        if let Some(parent) = parent {
            int(&mut d, DESC_PARENT, parent);
        }
        bytes(out, PACKET_TRACK_DESCRIPTOR, &d);
    })
}

fn event(ns: u64, kind: u64, track: u64, name: Option<&str>, category: &str) -> Vec<u8> {
    packet(Some(ns), |out| {
        let mut e = Vec::new();
        int(&mut e, EVENT_TYPE, kind);
        int(&mut e, EVENT_TRACK_UUID, track);
        if let Some(name) = name {
            bytes(&mut e, EVENT_NAME, name.as_bytes());
        }
        if !category.is_empty() {
            bytes(&mut e, EVENT_CATEGORY, category.as_bytes());
        }
        bytes(out, PACKET_TRACK_EVENT, &e);
    })
}

fn ns(seconds: f64) -> u64 {
    if seconds.is_finite() && seconds > 0.0 { (seconds * 1e9).round() as u64 } else { 0 }
}

/// A slice to place: begin and end in nanoseconds.
struct Slice {
    pid: u32,
    begin: u64,
    end: u64,
    name: String,
    category: String,
}

/// `c` as a Perfetto trace. `stop_s` (uptime seconds) ends the begins still open.
pub fn perfetto(c: &Collected, stop_s: f64) -> Vec<u8> {
    let mut slices: Vec<Slice> = c
        .intervals
        .iter()
        .map(|i| Slice {
            pid: i.pid,
            begin: ns(i.begin_s),
            end: ns(i.end_s).max(ns(i.begin_s)),
            name: i.name.clone(),
            category: format!("{}:{}", i.subsystem, i.category),
        })
        .collect();
    slices.extend(c.open.iter().map(|o| Slice {
        pid: o.pid,
        begin: ns(o.at_s),
        end: ns(stop_s).max(ns(o.at_s)),
        name: format!("{} (open)", o.name),
        category: format!("{}:{}", o.subsystem, o.category),
    }));
    // Outer slices first, so an enclosing slice takes a lane before what it contains.
    slices.sort_by(|a, b| a.pid.cmp(&b.pid).then(a.begin.cmp(&b.begin)).then(b.end.cmp(&a.end)));

    // (pid -> lanes, each the stack of end times of its open slices)
    let mut lanes: BTreeMap<u32, Vec<Vec<u64>>> = BTreeMap::new();
    // (ts, group, seq, packet). At one instant: ends of slices that began earlier (group 0), then
    // begins and instants in outer-first order (1), then the ends of zero-length slices, innermost
    // first (2), so a slice's own end always follows its own begin.
    let mut timed: Vec<(u64, u8, usize, Vec<u8>)> = Vec::new();
    let uuid = |pid: u32, lane: usize| (lane as u64 + 1) << 32 | u64::from(pid);
    for (n, s) in slices.iter().enumerate() {
        let stacks = lanes.entry(s.pid).or_default();
        let lane = stacks
            .iter_mut()
            .position(|stack| {
                while stack.last().is_some_and(|&end| end <= s.begin) {
                    stack.pop();
                }
                stack.last().is_none_or(|&end| s.end <= end)
            })
            .unwrap_or_else(|| {
                stacks.push(Vec::new());
                stacks.len() - 1
            });
        stacks[lane].push(s.end);
        let track = uuid(s.pid, lane + 1);
        timed.push((s.begin, 1, n, event(s.begin, TYPE_BEGIN, track, Some(&s.name), &s.category)));
        let end = if s.end == s.begin { (2, usize::MAX - n) } else { (0, n) };
        timed.push((s.end, end.0, end.1, event(s.end, TYPE_END, track, None, "")));
    }
    let mut instants = Vec::new();
    for e in &c.events {
        instants.push((e.pid, ns(e.at_s), e.name.clone(), format!("{}:{}", e.subsystem, e.category)));
    }
    for e in &c.unpaired_ends {
        instants.push((e.pid, ns(e.at_s), format!("{} (unpaired end)", e.name), format!("{}:{}", e.subsystem, e.category)));
    }
    for (n, (pid, at, name, category)) in instants.into_iter().enumerate() {
        lanes.entry(pid).or_default();
        timed.push((at, 1, slices.len() + n, event(at, TYPE_INSTANT, uuid(pid, 0), Some(&name), &category)));
    }
    timed.sort_by_key(|(t, group, seq, _)| (*t, *group, *seq));

    let mut out = Vec::new();
    let mut add = |p: &[u8]| bytes(&mut out, 1, p);
    for (pid, stacks) in &lanes {
        add(&descriptor(uuid(*pid, 0), &format!("pid {pid}"), None, Some(*pid)));
        for lane in 0..stacks.len() {
            add(&descriptor(uuid(*pid, lane + 1), &format!("lane {}", lane + 1), Some(uuid(*pid, 0)), None));
        }
    }
    for (_, _, _, p) in &timed {
        add(p);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perfetto::{Phase, read};
    use crate::signpost::{StreamClock, Timebase};
    use crate::signposts::{Filters, collect, points};

    const CLOCK: StreamClock = StreamClock { timebase: Timebase { numer: 125, denom: 3 }, slept_ns: 0 };

    fn line(kind: &str, id: u64, name: &str, ms: u64, pid: u32) -> String {
        format!(
            r#"{{"subsystem":"app","category":"net","signpostName":"{name}","signpostType":"{kind}","signpostID":{id},"processID":{pid},"machTimestamp":{},"eventMessage":""}}"#,
            ms * 24_000
        )
    }

    fn collected(lines: &[String]) -> Collected {
        collect(&lines.join("\n"), &Filters::default(), CLOCK)
    }

    /// Per track: the nesting is balanced, ends match begins' names in a stack, and times don't go back.
    fn assert_nests(t: &crate::perfetto::Trace) {
        let mut stacks: BTreeMap<u64, Vec<(u64, String)>> = BTreeMap::new();
        for e in &t.track_events {
            let stack = stacks.entry(e.track).or_default();
            match e.phase {
                Phase::Begin => stack.push((e.ts, e.name.to_string())),
                Phase::End => {
                    let (begin, _) = stack.pop().expect("an end has its begin");
                    assert!(e.ts >= begin);
                }
                Phase::Instant => {}
            }
        }
        assert!(stacks.values().all(Vec::is_empty), "every begin is ended");
    }

    #[test]
    fn nested_and_interleaved_intervals_land_in_lanes_that_nest() {
        let c = collected(&[
            line("begin", 1, "outer", 0, 7),
            line("begin", 2, "inner", 10, 7),
            line("end", 2, "inner", 20, 7),
            line("begin", 3, "cross", 15, 7),
            line("end", 1, "outer", 40, 7),
            line("end", 3, "cross", 60, 7),
        ]);
        let t = read(&perfetto(&c, 1.0)).expect("trace");
        assert_eq!(t.track_events.len(), 6);
        assert_nests(&t);
        let track_of = |n: &str| t.track_events.iter().find(|e| &*e.name == n).map(|e| e.track);
        // `inner` sits inside `outer` on its lane; `cross` overlaps without nesting and gets another.
        assert_eq!(track_of("outer"), track_of("inner"));
        assert_ne!(track_of("outer"), track_of("cross"));
        assert_eq!(t.track_events[0].ts, 0);
        assert_eq!(t.track_events.last().map(|e| e.ts), Some(60_000_000));
        assert_eq!(&*t.track_events[0].categories[0], "app:net");
    }

    #[test]
    fn unpaired_ends_events_and_open_begins_are_marked() {
        let c = collected(&[
            line("end", 9, "ghost", 5, 7),
            line("begin", 2, "pending", 10, 7),
            line("event", 4, "tick", 12, 8),
            line("begin", 3, "done", 11, 7),
            line("end", 3, "done", 14, 7),
        ]);
        let t = read(&perfetto(&c, 0.1)).expect("trace");
        assert_nests(&t);
        let names: Vec<(&str, Phase)> = t.track_events.iter().map(|e| (&*e.name, e.phase)).collect();
        assert!(names.contains(&("ghost (unpaired end)", Phase::Instant)));
        assert!(names.contains(&("tick", Phase::Instant)));
        assert!(names.contains(&("pending (open)", Phase::Begin)));
        let end = t.track_events.iter().rev().find(|e| e.phase == Phase::End).expect("an end");
        assert_eq!(end.ts, 100_000_000, "the open slice ends at the stop");
        // Each pid has its own process track: 7 has the slices, 8 only the event.
        let pids: std::collections::BTreeSet<u64> = t.track_events.iter().map(|e| e.track & 0xffff_ffff).collect();
        assert_eq!(pids, [7, 8].into());
    }

    #[test]
    fn zero_length_slices_begin_before_they_end() {
        // Alone, and inside a parent that begins at the same instant; an open begin at a stop
        // that is not after it is zero-length too.
        let c = collected(&[
            line("begin", 1, "parent", 10, 7),
            line("begin", 2, "child", 10, 7),
            line("end", 2, "child", 10, 7),
            line("end", 1, "parent", 30, 7),
            line("begin", 3, "blip", 40, 7),
            line("end", 3, "blip", 40, 7),
            line("begin", 4, "stuck", 50, 7),
        ]);
        let t = read(&perfetto(&c, 0.05)).expect("trace");
        assert_eq!(t.track_events.len(), 8);
        assert_nests(&t);
        let seq: Vec<(&str, Phase)> = t.track_events.iter().map(|e| (&*e.name, e.phase)).collect();
        assert_eq!(&seq[..3], [("parent", Phase::Begin), ("child", Phase::Begin), ("", Phase::End)]);
        assert_eq!(&seq[4..6], [("blip", Phase::Begin), ("", Phase::End)]);
        assert_eq!(&seq[6..], [("stuck (open)", Phase::Begin), ("", Phase::End)]);
        // The zero-length parent with a zero-length child: innermost ends first.
        let c =
            collected(&[line("begin", 1, "p", 5, 7), line("begin", 2, "q", 5, 7), line("end", 2, "q", 5, 7), line("end", 1, "p", 5, 7)]);
        let t = read(&perfetto(&c, 1.0)).expect("trace");
        assert_nests(&t);
        assert_eq!(t.track_events.len(), 4);
    }

    /// An assertion a system process holds for the whole collection is no main thread's stall (#4858).
    #[test]
    fn a_long_interval_is_not_a_hang() {
        use sim_trace::query::{Profile, Window, hangs};
        let c = collected(&[line("begin", 1, "assertion", 0, 7), line("begin", 2, "load", 10, 8), line("end", 2, "load", 900, 8)]);
        let t = read(&perfetto(&c, 60.0)).expect("a trace");
        assert!(t.track_events.iter().all(|e| e.pid.is_some() && e.tid.is_none()), "{:?}", t.track_events);
        let found = hangs(&Profile::from_perfetto(&t, 100), Window::from_ms(None, None).expect("all of it"), 5);
        assert_eq!((found.hangs.len(), found.unavailable.is_some()), (0, true), "{found:?}");
    }

    #[test]
    fn an_empty_collection_is_not_a_trace() {
        assert!(read(&perfetto(&Collected::default(), 0.0)).is_err());
    }

    #[test]
    fn perf_rows_move_to_the_wall_clock_in_time_order() {
        let c =
            collected(&[line("begin", 1, "b", 0, 7), line("begin", 2, "a", 0, 7), line("end", 2, "a", 30, 7), line("end", 1, "b", 50, 7)]);
        let rows = store_rows(&points(&c.intervals), 1_000_000.0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], ("signpost.app.net.a.ms".to_owned(), 1_000_030, 30.0));
        assert_eq!(rows[1].1, 1_000_050);
        assert!(rows.iter().all(|r| crate::perf::valid_metric(&r.0)));
        let bad = [Point { metric: "x".into(), at_ms: f64::NAN, value_ms: 1.0 }, Point { metric: "x".into(), at_ms: 1.0, value_ms: -1.0 }];
        assert!(store_rows(&bad, 0.0).is_empty());
    }
}
