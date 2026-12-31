#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use sim_core::perfetto::{self, Phase};

/// A trace decoded by field number: what a test needs to see of every packet.
#[derive(Debug, Default)]
struct Decoded {
    /// `(uuid, name, parent, unit_name)`.
    tracks: Vec<(u64, String, Option<u64>, Option<String>)>,
    /// `(ts, clock, type, track, name, counter, annotations)`, in file order.
    events: Vec<Ev2>,
    /// Each snapshot's `(clock id, timestamp)` pairs.
    snapshots: Vec<Vec<(u64, u64)>>,
}

#[derive(Debug)]
struct Ev2 {
    ts: u64,
    clock: u64,
    kind: u64,
    track: u64,
    name: String,
    counter: Option<f64>,
    args: BTreeMap<String, String>,
}

fn read_varint(buf: &[u8], at: &mut usize) -> u64 {
    let (mut v, mut shift) = (0u64, 0);
    loop {
        let b = buf[*at];
        *at += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return v;
        }
        shift += 7;
    }
}

enum Val<'a> {
    Int(u64),
    Fixed(u64),
    Bytes(&'a [u8]),
}

fn walk(buf: &[u8]) -> Vec<(u32, Val<'_>)> {
    let (mut at, mut out) = (0, Vec::new());
    while at < buf.len() {
        let key = read_varint(buf, &mut at);
        let field = u32::try_from(key >> 3).unwrap();
        out.push((
            field,
            match key & 7 {
                0 => Val::Int(read_varint(buf, &mut at)),
                1 => {
                    at += 8;
                    Val::Fixed(u64::from_le_bytes(buf[at - 8..at].try_into().unwrap()))
                }
                2 => {
                    let n = usize::try_from(read_varint(buf, &mut at)).unwrap();
                    at += n;
                    Val::Bytes(&buf[at - n..at])
                }
                other => panic!("wire type {other}"),
            },
        ));
    }
    assert_eq!(at, buf.len(), "a field overran its message");
    out
}

fn str_of(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}

fn decode(trace: &[u8]) -> Decoded {
    let mut d = Decoded::default();
    for (field, v) in walk(trace) {
        let (1, Val::Bytes(packet)) = (field, v) else { panic!("top level is repeated packet = 1") };
        let (mut ts, mut clock, mut sequence) = (0, 0, 0);
        let mut body = None;
        for (f, v) in walk(packet) {
            match (f, v) {
                (8, Val::Int(v)) => ts = v,
                (58, Val::Int(v)) => clock = v,
                (10, Val::Int(v)) => sequence = v,
                (13, Val::Int(_)) => {}
                (6 | 11 | 60, Val::Bytes(b)) => body = Some((f, b)),
                (f, _) => panic!("unexpected packet field {f}"),
            }
        }
        assert_eq!(sequence, 1, "every packet is on the one sequence");
        match body.expect("a packet with a payload") {
            (6, b) => {
                let mut pairs = Vec::new();
                for (f, v) in walk(b) {
                    if let (1, Val::Bytes(c)) = (f, v) {
                        let (mut id, mut t) = (0, 0);
                        for (f, v) in walk(c) {
                            match (f, v) {
                                (1, Val::Int(v)) => id = v,
                                (2, Val::Int(v)) => t = v,
                                _ => {}
                            }
                        }
                        pairs.push((id, t));
                    }
                }
                d.snapshots.push(pairs);
            }
            (60, b) => {
                let (mut uuid, mut name, mut parent, mut unit) = (0, String::new(), None, None);
                for (f, v) in walk(b) {
                    match (f, v) {
                        (1, Val::Int(v)) => uuid = v,
                        (2, Val::Bytes(s)) => name = str_of(s),
                        (5, Val::Int(v)) => parent = Some(v),
                        (8, Val::Bytes(c)) => {
                            unit =
                                walk(c).into_iter().find_map(|(f, v)| if let (6, Val::Bytes(s)) = (f, v) { Some(str_of(s)) } else { None })
                        }
                        _ => {}
                    }
                }
                d.tracks.push((uuid, name, parent, unit));
            }
            (11, b) => {
                let mut e = Ev2 { ts, clock, kind: 0, track: 0, name: String::new(), counter: None, args: BTreeMap::new() };
                for (f, v) in walk(b) {
                    match (f, v) {
                        (9, Val::Int(v)) => e.kind = v,
                        (11, Val::Int(v)) => e.track = v,
                        (23, Val::Bytes(s)) => e.name = str_of(s),
                        (30, Val::Int(v)) => e.counter = Some(v as i64 as f64),
                        (44, Val::Fixed(v)) => e.counter = Some(f64::from_bits(v)),
                        (4, Val::Bytes(a)) => {
                            let (mut key, mut val) = (String::new(), String::new());
                            for (f, v) in walk(a) {
                                match (f, v) {
                                    (10, Val::Bytes(s)) => key = str_of(s),
                                    (2 | 4, Val::Int(v)) => val = (v as i64).to_string(),
                                    (5, Val::Fixed(v)) => val = f64::from_bits(v).to_string(),
                                    (6, Val::Bytes(s)) => val = str_of(s),
                                    _ => {}
                                }
                            }
                            e.args.insert(key, val);
                        }
                        _ => {}
                    }
                }
                d.events.push(e);
            }
            _ => unreachable!(),
        }
    }
    d
}

fn clock() -> Clock {
    Clock::start("CLOCK_UPTIME_RAW", 5_000_000_000, 1_700_000_000_000_000_000)
}

fn event(t: i64, d: Option<i64>, track: &str, kind: &str, args: serde_json::Value) -> Event {
    Event { t, d_ns: d, track: track.into(), kind: kind.into(), src: "api".into(), args, ok: Some(true) }
}

fn log(t: i64, lvl: &str, tag: &str, msg: &str) -> LogLine {
    LogLine { t, src_t: None, lvl: lvl.into(), tag: tag.into(), pid: 42, msg: msg.into() }
}

fn flow(t: i64, end: i64, method: &str, url: &str) -> Flow {
    Flow {
        t,
        end,
        method: method.into(),
        url: url.into(),
        status: Some(200),
        bytes_in: 10,
        bytes_out: 5,
        ttfb_ms: Some(1.5),
        http_version: None,
        headers: BTreeMap::new(),
    }
}

fn input() -> Input {
    Input {
        device: "Pixel 9".into(),
        recording_id: "r1".into(),
        clock: Some(clock()),
        events: vec![
            event(1_000, None, "input", "tap", json!({"x": 10, "y": -20, "nested": {"a": true}})),
            event(2_000, Some(3_000), "input", "swipe", json!({"x": 1})),
            event(4_000, Some(3_000), "input", "swipe", json!({"x": 2})),
            event(9_000, None, "marker", "marker", json!({"label": "bug here"})),
        ],
        logs: vec![(
            "logcat".into(),
            vec![
                log(100, "I", "a", "one"),
                log(900_000_000, "I", "a", "two"),
                log(2_500_000_000, "E", "Crash", "boom"),
                log(2_600_000_000, "D", "a", "x"),
            ],
        )],
        flows: vec![flow(5_000, 9_000, "GET", "https://example.test/a"), flow(6_000, 7_000, "POST", "https://example.test/b")],
        samples: vec![
            Sample { t: 10, m: "cpu.pct".into(), v: 12.5 },
            Sample { t: 20, m: "cpu.pct".into(), v: 40.0 },
            Sample { t: 30, m: "mem.footprint_mb".into(), v: 256.0 },
        ],
        signposts: Vec::new(),
        client: Vec::new(),
        attachments: vec![Attachment {
            name: "trace.perfetto".into(),
            path: "attachments/trace.perfetto".into(),
            kind: "perfetto".into(),
            t0_ns: 100,
            t1_ns: 8_000,
            record_id: None,
            extra: Default::default(),
        }],
        segments: vec![Segment { t_ns: 0, end_ns: 2_000_000_000, bytes: 999, idr_t_ns: vec![0, 1_000_000_000] }],
    }
}

fn track_name(d: &Decoded, uuid: u64) -> &str {
    &d.tracks.iter().find(|t| t.0 == uuid).unwrap().1
}

#[test]
fn the_trace_decodes_and_every_row_keeps_its_time() {
    let d = decode(&write(&input(), Range::default()));
    let on = |track: &str| -> Vec<&Ev2> { d.events.iter().filter(|e| track_name(&d, e.track) == track).collect() };

    let tap = on("input").into_iter().find(|e| e.name == "tap").unwrap();
    assert_eq!((tap.ts, tap.clock, tap.kind), (1_000, 64, TYPE_INSTANT));
    assert_eq!(tap.args["x"], "10");
    assert_eq!(tap.args["y"], "-20");
    assert_eq!(tap.args["nested.a"], "1");
    assert_eq!(tap.args["src"], "api");

    // The marker is named by its label.
    let marker = &on("marker")[0];
    assert_eq!((marker.name.as_str(), marker.ts), ("bug here", 9_000));

    // A flow is a slice from its start to its end, named with the method and URL.
    let net = on("network");
    let begin = net.iter().find(|e| e.kind == TYPE_BEGIN && e.name == "GET https://example.test/a").unwrap();
    let end = net.iter().filter(|e| e.kind == TYPE_END).map(|e| e.ts).collect::<Vec<_>>();
    assert_eq!(begin.ts, 5_000);
    assert!(end.contains(&9_000));
    assert_eq!(begin.args["status"], "200");
    assert_eq!(begin.args["bytes_in"], "10");
    assert_eq!(begin.args["ttfb_ms"], "1.5");

    // Perf samples are counter values on a track per metric with a unit.
    let cpu: Vec<(u64, f64)> = on("perf cpu.pct").iter().map(|e| (e.ts, e.counter.unwrap())).collect();
    assert_eq!(cpu, [(10, 12.5), (20, 40.0)]);
    let unit = |name: &str| d.tracks.iter().find(|t| t.1 == name).unwrap().3.clone();
    assert_eq!(unit("perf cpu.pct").as_deref(), Some("%"));
    assert_eq!(unit("perf mem.footprint_mb").as_deref(), Some("MB"));
    assert_eq!(on("perf mem.footprint_mb")[0].counter, Some(256.0));

    // Log density per second (0 for a second with no line), and an instant for the error.
    let density: Vec<(u64, f64)> = on("logs logcat").iter().map(|e| (e.ts, e.counter.unwrap())).collect();
    assert_eq!(density, [(0, 2.0), (1_000_000_000, 0.0), (2_000_000_000, 2.0)]);
    let errors = on("errors logcat");
    assert_eq!((errors.len(), errors[0].ts, errors[0].name.as_str()), (1, 2_500_000_000, "Crash: boom"));
    assert_eq!(errors[0].args["pid"], "42");

    // An attachment is a slice over its range; the video has its segment and its IDRs.
    let att = on("attachments");
    assert_eq!((att[0].ts, att[0].name.as_str(), att[1].ts), (100, "trace.perfetto", 8_000));
    assert_eq!(att[0].args["kind"], "perfetto");
    assert_eq!(on("video")[0].args["bytes"], "999");
    assert_eq!(on("video keyframes").iter().map(|e| e.ts).collect::<Vec<_>>(), [0, 1_000_000_000]);

    // Every track hangs from the device's process track.
    let root = d.tracks.iter().find(|t| t.2.is_none()).unwrap();
    assert_eq!(root.1, "simee: Pixel 9");
    assert!(d.tracks.iter().filter(|t| t.2.is_some()).all(|t| t.2 == Some(root.0)));
}

#[test]
fn the_clock_snapshot_ties_the_recording_clock_to_the_host_clocks() {
    let d = decode(&write(&input(), Range::default()));
    assert_eq!(d.snapshots.len(), 1);
    let at = |id: u64| d.snapshots[0].iter().find(|c| c.0 == id).unwrap().1;
    assert_eq!((at(64), at(6), at(3), at(1)), (0, 5_000_000_000, 5_000_000_000, 1_700_000_000_000_000_000));
    // The snapshot comes before any event.
    assert!(d.events.iter().all(|e| e.clock == 64));

    // A later snapshot (a wall clock step) is another packet, with the recording-clock time of its instant.
    let mut i = input();
    let mut c = clock();
    c.snapshots.push(sim_core::clock::Snapshot { mono_ns: 5_000_000_100, unix_ns: 1_700_000_005_000_000_100 });
    i.clock = Some(c);
    let d = decode(&write(&i, Range::default()));
    assert_eq!(d.snapshots.len(), 2);
    assert_eq!(d.snapshots[1].iter().find(|c| c.0 == 64).unwrap().1, 100);
}

#[test]
fn the_existing_reader_resolves_slices_to_the_rows_times() {
    let bytes = write(&input(), Range::default());
    let trace = perfetto::read(&bytes).expect("trace");
    // Timestamps come out on the boot clock: the origin's reading plus `t`.
    let origin = 5_000_000_000;
    let begins: Vec<(u64, &str)> =
        trace.track_events.iter().filter(|e| e.phase == Phase::Begin).map(|e| (e.ts - origin, &*e.name)).collect();
    assert!(begins.contains(&(5_000, "GET https://example.test/a")));
    assert!(begins.contains(&(2_000, "swipe")));
    assert!(trace.track_events.iter().any(|e| e.phase == Phase::Instant && e.ts - origin == 1_000 && &*e.name == "tap"));
    assert!(!trace.lost && !trace.compressed);
    // Events are in time order, which is how a viewer needs them per track.
    assert!(trace.track_events.windows(2).all(|w| w[0].ts <= w[1].ts));
}

#[test]
fn overlapping_slices_get_their_own_lane_and_back_to_back_ones_share_one() {
    let mut i = Input { clock: Some(clock()), ..Input::default() };
    // 5..9 and 6..7 overlap (a second lane); 9..10 follows the first on its lane.
    i.flows = vec![flow(5, 9, "GET", "a"), flow(6, 7, "GET", "b"), flow(9, 10, "GET", "c")];
    let d = decode(&write(&i, Range::default()));
    let names: Vec<&str> = d.tracks.iter().filter(|t| t.2.is_some()).map(|t| t.1.as_str()).collect();
    assert_eq!(names, ["network", "network #2"]);
    // Replaying each track's begins and ends never ends a slice that isn't open.
    for track in d.tracks.iter().map(|t| t.0) {
        let mut open = 0i32;
        for e in d.events.iter().filter(|e| e.track == track) {
            open += match e.kind {
                TYPE_BEGIN => 1,
                TYPE_END => -1,
                _ => 0,
            };
            assert!((0..=1).contains(&open), "slices on one track must not nest here");
        }
    }
}

/// #3305: a collection's own trace, read back and placed on the recording clock.
#[test]
fn an_attached_signpost_collection_becomes_tracks_per_process() {
    use sim_core::signposts::{Collected, Interval, export};
    let interval = |pid, name: &str, begin_s, end_s| Interval {
        pid,
        subsystem: "com.acme".into(),
        category: "net".into(),
        name: name.into(),
        id: 1,
        begin_s,
        end_s,
        message: String::new(),
    };
    let collected = Collected {
        intervals: vec![interval(7, "fetch", 2.0, 3.0), interval(7, "parse", 2.5, 2.75), interval(8, "sync", 0.5, 1.5)],
        ..Collected::default()
    };
    let trace = perfetto::read(&export::perfetto(&collected, 4.0)).unwrap();
    // The recording began at one second on the host's clock.
    let mut rows = signposts(&trace, 1_000_000_000);
    rows.sort_by_key(|s| s.t);
    let got: Vec<(i64, Option<i64>, u32, &str, &str)> =
        rows.iter().map(|s| (s.t, s.end, s.pid, s.name.as_str(), s.category.as_str())).collect();
    assert_eq!(
        got,
        [
            (-500_000_000, Some(500_000_000), 8, "sync", "com.acme:net"),
            (1_000_000_000, Some(2_000_000_000), 7, "fetch", "com.acme:net"),
            (1_500_000_000, Some(1_750_000_000), 7, "parse", "com.acme:net"),
        ]
    );
    let i = Input { signposts: rows, ..Input::default() };
    let d = decode(&write(&i, Range::default()));
    let begin = |name: &str| d.events.iter().find(|e| e.name == name).unwrap();
    assert_eq!((begin("fetch").ts, track_name(&d, begin("fetch").track)), (1_000_000_000, "signposts pid 7"));
    assert_eq!(track_name(&d, begin("parse").track), "signposts pid 7 #2", "it overlaps `fetch`");
    // An interval that began before the recording starts with it.
    assert_eq!((begin("sync").ts, track_name(&d, begin("sync").track)), (0, "signposts pid 8"));
    assert_eq!(begin("sync").args["source"], "com.acme:net");
    let later = decode(&write(&i, Range { from_ns: 1_800_000_000, to_ns: i64::MAX }));
    assert_eq!(later.events.iter().filter(|e| !e.name.is_empty()).map(|e| e.name.as_str()).collect::<Vec<_>>(), ["fetch"]);
}

#[test]
fn a_range_keeps_the_rows_inside_and_the_spans_that_overlap_it() {
    let d = decode(&write(&input(), Range { from_ns: 5_500, to_ns: 7_500 }));
    let names: Vec<&str> = d.events.iter().filter(|e| e.kind == TYPE_BEGIN).map(|e| e.name.as_str()).collect();
    // Both flows overlap; the swipe 4000..7000 does too; the tap at 1000 and the marker at 9000 are out.
    assert!(names.contains(&"GET https://example.test/a") && names.contains(&"POST https://example.test/b") && names.contains(&"swipe"));
    assert!(!d.events.iter().any(|e| e.name == "tap" || e.name == "bug here"));
    assert!(d.events.iter().all(|e| e.counter.is_none()), "no sample or log second falls in the range");
    // Timestamps keep their place on the recording clock; a range doesn't shift them.
    assert!(d.events.iter().any(|e| e.ts == 6_000));
}

#[test]
fn no_rows_still_make_a_trace_a_viewer_opens() {
    let bytes = write(&Input::default(), Range::default());
    let d = decode(&bytes);
    assert_eq!((d.tracks.len(), d.events.len(), d.snapshots.len()), (1, 0, 1));
    assert_eq!(d.tracks[0].1, "simee: simee recording");
}

#[test]
fn units_come_from_the_metric_name() {
    assert_eq!(unit_of("cpu.pct"), Some("%"));
    assert_eq!(unit_of("mem.footprint_mb"), Some("MB"));
    assert_eq!(unit_of("frames.fps"), Some("fps"));
    assert_eq!(unit_of("frames.long_ms"), Some("ms"));
    assert_eq!(unit_of("frames.count"), None);
}

#[test]
fn long_names_are_cut() {
    let i = Input { logs: vec![("l".into(), vec![log(1, "E", "T", &"x".repeat(1000))])], ..Input::default() };
    let d = decode(&write(&i, Range::default()));
    let e = d.events.iter().find(|e| e.kind == TYPE_INSTANT).unwrap();
    assert_eq!(e.name.chars().count(), MAX_NAME + 1);
}

#[test]
fn the_golden_trace_is_byte_for_byte() {
    // Regenerate with `SIMEE_UPDATE_GOLDEN=1 cargo test -p sim-core golden`.
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/recording_perfetto.golden.pftrace");
    let bytes = write(&input(), Range::default());
    if std::env::var_os("SIMEE_UPDATE_GOLDEN").is_some() {
        std::fs::write(path, &bytes).unwrap();
    }
    assert_eq!(bytes, std::fs::read(path).expect("the golden file (SIMEE_UPDATE_GOLDEN=1 writes it)"));
}

/// Whether the track `name` has a `CounterDescriptor` (field 8 of its `TrackDescriptor`).
fn has_counter_descriptor(trace: &[u8], name: &str) -> bool {
    walk(trace).into_iter().any(|(_, v)| {
        let Val::Bytes(packet) = v else { return false };
        walk(packet).into_iter().any(|(f, v)| {
            let (60, Val::Bytes(desc)) = (f, v) else { return false };
            let fields = walk(desc);
            fields.iter().any(|(f, v)| matches!((f, v), (2, Val::Bytes(n)) if n == &name.as_bytes())) && fields.iter().any(|(f, _)| *f == 8)
        })
    })
}

#[test]
fn every_counter_track_has_a_counter_descriptor() {
    let i = Input {
        clock: Some(clock()),
        samples: vec![Sample { t: 1, m: "frames.count".into(), v: 3.0 }, Sample { t: 2, m: "cpu.pct".into(), v: 1.0 }],
        logs: vec![("logcat".into(), vec![log(1, "I", "a", "x")])],
        ..Input::default()
    };
    let bytes = write(&i, Range::default());
    // A metric with no recognized unit still gets one, with no unit name.
    for name in ["perf frames.count", "perf cpu.pct", "logs logcat"] {
        assert!(has_counter_descriptor(&bytes, name), "{name}");
    }
    let d = decode(&bytes);
    assert_eq!(d.tracks.iter().find(|t| t.1 == "perf frames.count").unwrap().3, None);
    assert!(!has_counter_descriptor(&bytes, "simee: simee recording"));
}

#[test]
fn the_clock_snapshot_is_the_first_packet_even_without_a_clock() {
    for clock in [Some(clock()), None] {
        let bytes = write(&Input { clock, events: vec![event(5, None, "input", "tap", json!({}))], ..Input::default() }, Range::default());
        let first = walk(&bytes).into_iter().next().map(|(_, v)| v);
        let Some(Val::Bytes(packet)) = first else { panic!("a packet") };
        let fields: Vec<u32> = walk(packet).iter().map(|(f, _)| *f).collect();
        assert!(fields.contains(&6) && fields.contains(&13), "snapshot with state cleared first: {fields:?}");
        // The reader resolves the events against it.
        let trace = perfetto::read(&bytes).unwrap();
        assert_eq!(trace.track_events.len(), 1);
    }
}

#[test]
fn a_span_that_would_overflow_is_clamped_not_a_panic() {
    let i = Input {
        events: vec![event(i64::MAX - 1, Some(i64::MAX), "input", "swipe", json!({}))],
        flows: vec![flow(i64::MAX - 1, i64::MAX, "GET", "u")],
        ..Input::default()
    };
    assert!(!write(&i, Range::default()).is_empty());
    assert!(!write(&i, Range { from_ns: 5, to_ns: i64::MAX }).is_empty());
}

/// A client's track (#6296): open rows joined to their ends, slices nested in the one around them, and a
/// lane of its own for one that only overlaps.
#[test]
fn a_clients_rows_are_slices_that_nest_and_instants() {
    let rows = [
        json!({"t": 10, "kind": "span", "id": "run", "title": "run", "open": true}),
        json!({"t": 10, "kind": "call", "id": "c1", "parent": "run", "title": "tap", "open": true, "args": {"x": 5}}),
        json!({"t": 20, "kind": "text", "role": "assistant", "body": "Saving."}),
        json!({"t": 30, "kind": "end", "id": "c1", "ok": false, "error": "no such button"}),
        json!({"t": 30, "kind": "call", "title": "next", "d": 10}),
        json!({"t": 35, "kind": "span", "title": "crosses", "d": 500}),
        json!({"t": 90, "kind": "end", "id": "run", "ok": true}),
        json!({"t": 95, "kind": "hologram", "depth": 3}),
        json!({"t": 96, "kind": "span", "id": "w", "title": "never closed", "open": true}),
    ];
    let rows = super::super::client::join(rows.into_iter().map(|v| serde_json::from_value(v).unwrap()), 1_000);
    let i = Input { client: vec![("agent: The agent".into(), rows)], ..Input::default() };
    let d = decode(&write(&i, Range::default()));
    let names: Vec<_> = d.tracks.iter().skip(1).map(|t| t.1.as_str()).collect();
    assert_eq!(names, ["client agent: The agent", "client agent: The agent #2"]);
    // Read back as a viewer does: an end closes the innermost slice of its track.
    let mut open: BTreeMap<u64, Vec<(&str, u64)>> = BTreeMap::new();
    let (mut slices, mut instants) = (Vec::new(), Vec::new());
    for e in &d.events {
        let stack = open.entry(e.track).or_default();
        match e.kind {
            TYPE_BEGIN => stack.push((&e.name, e.ts)),
            TYPE_END => {
                let (name, from) = stack.pop().unwrap();
                slices.push((name, from, e.ts, stack.len(), e.track == d.tracks[1].0));
            }
            _ => instants.push((e.name.as_str(), e.ts)),
        }
    }
    slices.sort_by_key(|s| (s.1, s.3));
    assert_eq!(
        slices,
        [
            ("run", 10, 90, 0, true),
            ("tap", 10, 30, 1, true),
            ("next", 30, 40, 1, true),
            ("crosses", 35, 535, 0, false),
            ("never closed", 96, 1_000, 0, true),
        ]
    );
    assert_eq!(instants, [("assistant: Saving.", 20), ("hologram", 95)]);
    let args = |name: &str| &d.events.iter().find(|e| e.name == name).unwrap().args;
    let tap = args("tap");
    assert_eq!([&tap["args.x"], &tap["parent"], &tap["ok"], &tap["error"]], ["5", "run", "0", "no such button"]);
    assert_eq!((args("never closed")["open"].as_str(), args("run").contains_key("open")), ("1", false));

    // A range keeps what overlaps it, and draws no track that has nothing in it.
    let cut = decode(&write(&i, Range { from_ns: 40, to_ns: 50 }));
    let mut names: Vec<_> = cut.events.iter().filter(|e| e.kind != TYPE_END).map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["crosses", "run"]);
    assert_eq!(decode(&write(&i, Range { from_ns: 0, to_ns: 5 })).tracks.len(), 1);
}

fn joined(rows: impl IntoIterator<Item = Value>) -> Input {
    let rows = super::super::client::join(rows.into_iter().map(|v| serde_json::from_value(v).unwrap()), i64::MAX);
    Input { client: vec![("a".into(), rows)], ..Input::default() }
}

/// Flat keys repeat their path, so a small row could fill a trace: what doesn't fit is one string.
#[test]
fn a_rows_annotations_stay_in_proportion_to_it() {
    let key = "k".repeat(3_000);
    let row = |data: Value| json!({"t": 1, "kind": "point", "title": "p", "body": "said", "data": data});
    let ones = vec![1; 6_000];
    let many: serde_json::Map<String, Value> = (0..2_000).map(|n| (format!("{n}"), json!(n))).collect();
    let cases = [
        json!({key.clone(): ones}),
        json!({"list": ones, "n": 7}),
        json!({key.clone(): {key.clone(): [[1, 2], [3]]}}),
        json!({"k".repeat(200): many}),
        json!("é".repeat(100_000)),
    ];
    for data in cases {
        let size = data.to_string().len();
        let trace = write(&joined([row(data)]), Range::default());
        assert!(trace.len() <= (4 * size).min(MAX_ARGS) + 1_000, "{size} bytes became {}", trace.len());
        let d = decode(&trace);
        assert_eq!(d.events[0].args["body"], "said", "the rest of the row stays");
    }
    let d = decode(&write(&joined([row(json!({"list": ones, "n": 7}))]), Range::default()));
    let args = &d.events[0].args;
    assert_eq!((args["data.list"].as_str(), args["data.n"].as_str()), (json!(ones).to_string().as_str(), "7"));
    // A row that fits is as flat as before.
    let d = decode(&write(&joined([row(json!({"list": [1, {"x": true}]}))]), Range::default()));
    assert_eq!((d.events[0].args["data.list.0"].as_str(), d.events[0].args["data.list.1.x"].as_str()), ("1", "1"));
}

#[test]
fn spans_that_all_cross_share_a_bounded_number_of_lanes() {
    let count = 20_000;
    let spans = (0..count).map(|n| json!({"t": n, "kind": "span", "title": "s", "d": count}));
    let mut warnings = Vec::new();
    let d = decode(&write_noting(&joined(spans), Range::default(), &mut warnings));
    assert_eq!(d.tracks.len(), 1 + MAX_LANES);
    let instants: Vec<_> = d.events.iter().filter(|e| e.kind == TYPE_INSTANT).collect();
    let begins = d.events.iter().filter(|e| e.kind == TYPE_BEGIN).count();
    assert_eq!((begins, instants.len()), (MAX_LANES, count as usize - MAX_LANES), "every span is drawn");
    assert_eq!(instants[0].args["end"], (MAX_LANES as i64 + count).to_string());
    assert!(warnings.len() == 1 && warnings[0].starts_with("crowded:client: 19936 spans of `a`"), "{warnings:?}");
}

#[test]
fn a_joined_span_shows_the_data_of_both_its_rows() {
    let rows = [
        json!({"t": 1, "kind": "call", "id": "c", "title": "x", "open": true, "data": {"n": 1}}),
        json!({"t": 5, "kind": "end", "id": "c", "data": {"n": 2}}),
    ];
    let d = decode(&write(&joined(rows), Range::default()));
    assert_eq!((d.events[0].args["data.n"].as_str(), d.events[0].args["end.data.n"].as_str()), ("1", "2"));
}
