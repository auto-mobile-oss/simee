//! A recording as a Perfetto trace (`recording_export {format: "perfetto"}`, #1068, design:
//! docs/design/record-playback.md section 6): a hand-written `Trace { repeated TracePacket packet
//! = 1; }` that ui.perfetto.dev and `trace_processor` open, with no protobuf crate. Field numbers
//! are from Perfetto's `protos/perfetto/trace/*.proto` (Apache-2.0), the same ones
//! [`sim_core::perfetto`]'s reader walks.
//!
//! Pure: [`fn@write`] takes rows already read (and, unless the caller reveals them, redacted) and
//! returns the bytes.
//!
//! Layout. One process track named for the device, and under it one track per lane:
//!
//! - `input`, `device`, `app`, `marker`: an event with a span (`d`) is a slice, any other an
//!   instant; its arguments are debug annotations (nested objects flattened to `a.b`). A track's
//!   overlapping slices go to `<track> #2`, `#3`… lanes, because slices on one track must nest.
//! - `network`: one slice per flow, `METHOD url`, its status, byte counts and time to first byte
//!   as annotations.
//! - `logs <source>` is a counter of lines per second; `errors <source>` has an instant per `E`
//!   and `F` line.
//! - `perf <metric>`: a counter track per metric of the perf samples, its unit (from the metric's
//!   name) as the counter's `unit_name`.
//! - `signposts pid <n>`: the intervals and events of a signpost collection attached to the
//!   recording (#3305), read from its own trace by [`signposts`], one track per process.
//! - `client <name>` (and its label): a track the client added (#6296). A span or call is a slice from its
//!   start to its end, an open one joined to its `end` row, or to the recording's end when it has none
//!   (`open` in its annotations); any other row is an instant. A slice inside another nests in it, and
//!   one that overlaps another goes to a `#2`, `#3`… lane, up to 64 lanes; then it is an instant with its `end`.
//! - `attachments`: a slice per attached capture, `video`: a slice per sealed video segment with
//!   an instant for each of its IDRs, so a frame's place on the timeline is visible.
//!
//! Time. Every packet's timestamp is on a sequence clock (id 64) that counts nanoseconds from the
//! recording's origin, so a row's `t` is its timestamp. The first packet is a `ClockSnapshot` that
//! ties it to the builtin clocks: `BOOTTIME` and `MONOTONIC` at the origin's host monotonic reading
//! (what the recording clock's `CLOCK_UPTIME_RAW` and `CLOCK_MONOTONIC` are) and `REALTIME` at its
//! Unix time, one more snapshot per [`Clock::snapshots`] entry after the first. A viewer shows wall
//! time and lines the trace up with others from the same host.

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sim_core::perfetto::{Phase, Trace, TrackEvent};

use super::Clock;
use super::client::{ClientRow, Joined};
use super::events::{Event, Flow, LogLine, Sample};
use super::manifest::Attachment;

// TracePacket
const PACKET_CLOCK_SNAPSHOT: u32 = 6;
const PACKET_TIMESTAMP: u32 = 8;
const PACKET_SEQUENCE_ID: u32 = 10;
const PACKET_TRACK_EVENT: u32 = 11;
const PACKET_SEQUENCE_FLAGS: u32 = 13;
const PACKET_TIMESTAMP_CLOCK_ID: u32 = 58;
const PACKET_TRACK_DESCRIPTOR: u32 = 60;
const FLAG_STATE_CLEARED: u64 = 1;

// TrackDescriptor
const DESC_UUID: u32 = 1;
const DESC_NAME: u32 = 2;
const DESC_PROCESS: u32 = 3;
const DESC_PARENT: u32 = 5;
const DESC_COUNTER: u32 = 8;
// CounterDescriptor
const COUNTER_UNIT_NAME: u32 = 6;

// TrackEvent
const EVENT_DEBUG_ANNOTATION: u32 = 4;
const EVENT_TYPE: u32 = 9;
const EVENT_TRACK_UUID: u32 = 11;
const EVENT_CATEGORY: u32 = 22;
const EVENT_NAME: u32 = 23;
const EVENT_COUNTER_VALUE: u32 = 30;
const EVENT_DOUBLE_COUNTER_VALUE: u32 = 44;
const TYPE_BEGIN: u64 = 1;
const TYPE_END: u64 = 2;
const TYPE_INSTANT: u64 = 3;
const TYPE_COUNTER: u64 = 4;

// DebugAnnotation
const ANNOTATION_BOOL: u32 = 2;
const ANNOTATION_INT: u32 = 4;
const ANNOTATION_DOUBLE: u32 = 5;
const ANNOTATION_STRING: u32 = 6;
const ANNOTATION_NAME: u32 = 10;

// Clocks
const CLOCK_REALTIME: u64 = 1;
const CLOCK_MONOTONIC: u64 = 3;
const CLOCK_BOOTTIME: u64 = 6;
/// The first id a trace may use for a clock of its own.
const RECORDING_CLOCK: u64 = 64;
const SEQUENCE: u64 = 1;

/// The longest slice or instant name kept: a log line is not a title.
const MAX_NAME: usize = 200;

/// The most bytes a row's annotations take: four times the row's own, in these bounds.
const MIN_ARGS: usize = 1 << 10;
const MAX_ARGS: usize = 64 << 10;
/// The longest flat key (`args.form.0.name`).
const MAX_KEY: usize = 256;
/// What an annotation takes besides its key and a string's text, at most.
const ANNOTATION: usize = 24;
/// The digits an array's index is counted as.
const DIGITS: usize = 6;
/// How many objects and arrays deep a value is flattened. Nothing a client sends is nested this deep on purpose.
const MAX_DEPTH: usize = 8;

/// The most lanes a client's track is drawn on.
const MAX_LANES: usize = 64;

/// A video segment's place on the timeline (a line of `video/index.jsonl`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub t_ns: u64,
    pub end_ns: u64,
    pub bytes: u64,
    /// Every IDR in the segment: where a frame can be shown without decoding from earlier.
    pub idr_t_ns: Vec<u64>,
}

/// An `os_signpost` interval, or an event (`end` is `None`), on the recording clock: a row of
/// `recording_events`' `signposts` track.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signpost {
    pub t: i64,
    pub end: Option<i64>,
    /// An interval that hadn't ended when the collection stopped (`end` is `None`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    pub pid: u32,
    pub name: String,
    /// `<subsystem>:<category>`.
    pub category: String,
}

/// The signposts in the trace a collection kept (`sim_core::signposts::export::perfetto`), moved
/// from the host's monotonic clock to the recording's.
pub fn signposts(trace: &Trace, origin_mono_ns: u64) -> Vec<Signpost> {
    signposts_of(&trace.track_events, origin_mono_ns)
}

/// [`signposts`] of a trace's track events, in time order.
pub fn signposts_of(events: &[TrackEvent], origin_mono_ns: u64) -> Vec<Signpost> {
    let at = |ts: u64| i64::try_from(i128::from(ts) - i128::from(origin_mono_ns)).unwrap_or(i64::MAX);
    let mut out: Vec<Signpost> = Vec::new();
    // Each track's begins with no end yet: indexes into `out`.
    let mut open: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    for e in events {
        if e.phase == Phase::End {
            if let Some(i) = open.get_mut(&e.track).and_then(Vec::pop) {
                out[i].end = Some(at(e.ts));
                out[i].open = false;
            }
            continue;
        }
        if e.phase == Phase::Begin {
            open.entry(e.track).or_default().push(out.len());
        }
        out.push(Signpost {
            t: at(e.ts),
            end: None,
            open: e.phase == Phase::Begin,
            pid: e.pid.unwrap_or(0),
            name: e.name.to_string(),
            category: e.categories.first().map(|c| c.to_string()).unwrap_or_default(),
        });
    }
    out
}

/// What [`fn@write`] puts in the trace. The rows are in whatever order they were read.
#[derive(Debug, Default)]
pub struct Input {
    /// The device's name, the root track's.
    pub device: String,
    pub recording_id: String,
    pub clock: Option<Clock>,
    pub events: Vec<Event>,
    /// Each log source's lines.
    pub logs: Vec<(String, Vec<LogLine>)>,
    pub flows: Vec<Flow>,
    pub samples: Vec<Sample>,
    pub signposts: Vec<Signpost>,
    /// Each client track's name, its label among it, and rows ([`super::client::join`]).
    pub client: Vec<(String, Vec<Joined>)>,
    pub attachments: Vec<Attachment>,
    pub segments: Vec<Segment>,
}

/// The part of the recording to export, in nanoseconds on the recording clock: `from_ns` inclusive,
/// `to_ns` exclusive. A span (a flow, a slice) is in when it overlaps.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub from_ns: i64,
    pub to_ns: i64,
}

impl Default for Range {
    fn default() -> Self {
        Self { from_ns: 0, to_ns: i64::MAX }
    }
}

impl Range {
    fn has(&self, t: i64) -> bool {
        t >= self.from_ns && t < self.to_ns
    }

    pub fn overlaps(&self, start: i64, end: i64) -> bool {
        start < self.to_ns && end.max(start.saturating_add(1)) > self.from_ns
    }
}

// --- the protobuf wire format, write half ---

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

fn double(out: &mut Vec<u8>, field: u32, v: f64) {
    varint(out, u64::from(field) << 3 | 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn bytes(out: &mut Vec<u8>, field: u32, body: &[u8]) {
    varint(out, u64::from(field) << 3 | 2);
    varint(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn text(out: &mut Vec<u8>, field: u32, s: &str) {
    bytes(out, field, s.as_bytes());
}

fn ns(t: i64) -> u64 {
    u64::try_from(t).unwrap_or(0)
}

// --- packets ---

fn packet(timestamp: Option<u64>, body: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(ts) = timestamp {
        int(&mut out, PACKET_TIMESTAMP, ts);
        int(&mut out, PACKET_TIMESTAMP_CLOCK_ID, RECORDING_CLOCK);
    }
    int(&mut out, PACKET_SEQUENCE_ID, SEQUENCE);
    body(&mut out);
    out
}

/// `unit`: `Some` for a counter track (`""` when it has no unit), `None` for any other.
fn descriptor(uuid: u64, name: &str, parent: Option<u64>, unit: Option<&str>) -> Vec<u8> {
    packet(None, |out| {
        let mut d = Vec::new();
        int(&mut d, DESC_UUID, uuid);
        text(&mut d, DESC_NAME, name);
        if parent.is_none() {
            // A process track: the root the lanes hang from, named for the device.
            let mut p = Vec::new();
            int(&mut p, 1, 1);
            text(&mut p, 6, name);
            bytes(&mut d, DESC_PROCESS, &p);
        }
        if let Some(parent) = parent {
            int(&mut d, DESC_PARENT, parent);
        }
        // A counter track always has a CounterDescriptor (trace_processor rejects counter events
        // on a track without one); the unit is in it when there is one.
        if let Some(unit) = unit {
            let mut c = Vec::new();
            if !unit.is_empty() {
                text(&mut c, COUNTER_UNIT_NAME, unit);
            }
            bytes(&mut d, DESC_COUNTER, &c);
        }
        bytes(out, PACKET_TRACK_DESCRIPTOR, &d);
    })
}

fn clock_snapshot(clock_ids: &[(u64, u64)], first: bool) -> Vec<u8> {
    packet(None, |out| {
        if first {
            int(out, PACKET_SEQUENCE_FLAGS, FLAG_STATE_CLEARED);
        }
        let mut snapshot = Vec::new();
        for &(id, timestamp) in clock_ids {
            let mut c = Vec::new();
            int(&mut c, 1, id);
            int(&mut c, 2, timestamp);
            bytes(&mut snapshot, 1, &c);
        }
        // The builtin clock a viewer lays the trace out on.
        int(&mut snapshot, 2, CLOCK_BOOTTIME);
        bytes(out, PACKET_CLOCK_SNAPSHOT, &snapshot);
    })
}

/// `text` cut to `max` bytes, `…` after what is left.
fn cut(text: &str, max: usize) -> Cow<'_, str> {
    if text.len() <= max {
        return text.into();
    }
    format!("{}…", &text[..text.floor_char_boundary(max)]).into()
}

/// Whether `value` flattened under a key of `key` bytes fits in `left`, less what it takes.
fn fits_flat(value: &Value, key: usize, depth: usize, left: &mut usize) -> bool {
    let own = match value {
        Value::Null => return true,
        Value::Array(items) if depth < MAX_DEPTH => {
            return key <= MAX_KEY && items.iter().all(|v| fits_flat(v, key + 1 + DIGITS, depth + 1, left));
        }
        Value::Object(map) if depth < MAX_DEPTH => {
            return key <= MAX_KEY && map.iter().all(|(k, v)| fits_flat(v, key + 1 + k.len(), depth + 1, left));
        }
        Value::String(s) => s.len(),
        _ => 0,
    };
    let fits = key <= MAX_KEY && key + own + ANNOTATION <= *left;
    *left = left.saturating_sub(key + own + ANNOTATION);
    fits
}

/// `value`'s annotations in at most `room` bytes, less what they take. Flat keys repeat their whole path, so an
/// array that doesn't fit, or a key that would be too long, is one string of JSON; what still doesn't fit is cut, with `…`.
fn annotate(out: &mut Vec<u8>, key: &str, value: &Value, depth: usize, room: &mut usize) {
    if *room == 0 {
        return;
    }
    let mut left = *room;
    if fits_flat(value, key.len(), depth, &mut left) {
        *room = left;
        return flatten(out, key, value, depth);
    }
    if let Value::Object(map) = value
        && depth < MAX_DEPTH
        && map.keys().all(|k| key.len() + 1 + k.len() <= MAX_KEY)
    {
        return map.iter().for_each(|(k, v)| annotate(out, &format!("{key}.{k}"), v, depth + 1, room));
    }
    let key = cut(key, MAX_KEY);
    let text = value.as_str().map_or_else(|| value.to_string().into(), Cow::from);
    let space = room.saturating_sub(key.len() + ANNOTATION);
    if space < ANNOTATION {
        *room = 0;
        return flatten(out, "…", &"…".into(), depth);
    }
    *room = space.saturating_sub(text.len());
    flatten(out, &key, &cut(&text, space).into(), depth);
}

/// A debug annotation per scalar in `value`, nested objects and arrays flattened to `a.b`, `a.0`.
fn flatten(out: &mut Vec<u8>, key: &str, value: &Value, depth: usize) {
    let mut one = |fill: &dyn Fn(&mut Vec<u8>)| {
        let mut a = Vec::new();
        text(&mut a, ANNOTATION_NAME, key);
        fill(&mut a);
        bytes(out, EVENT_DEBUG_ANNOTATION, &a);
    };
    match value {
        Value::Null => {}
        Value::Bool(b) => one(&|a| int(a, ANNOTATION_BOOL, u64::from(*b))),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            // A negative int is its two's complement as a varint, as int64 fields are.
            (Some(i), _) => one(&|a| int(a, ANNOTATION_INT, i as u64)),
            (None, Some(f)) => one(&|a| double(a, ANNOTATION_DOUBLE, f)),
            (None, None) => {}
        },
        Value::String(s) => one(&|a| text(a, ANNOTATION_STRING, s)),
        Value::Array(_) | Value::Object(_) if depth >= MAX_DEPTH => one(&|a| text(a, ANNOTATION_STRING, "…")),
        Value::Array(items) => items.iter().enumerate().for_each(|(i, v)| flatten(out, &format!("{key}.{i}"), v, depth + 1)),
        Value::Object(map) => map.iter().for_each(|(k, v)| flatten(out, &format!("{key}.{k}"), v, depth + 1)),
    }
}

/// A track event's body: its type, track, optional name and category, annotations and counter value.
struct Ev<'a> {
    kind: u64,
    track: u64,
    name: Option<&'a str>,
    category: &'a str,
    args: Vec<(&'a str, Value)>,
    counter: Option<f64>,
}

fn track_event(ts: u64, ev: &Ev<'_>) -> Vec<u8> {
    packet(Some(ts), |out| {
        let mut e = Vec::new();
        int(&mut e, EVENT_TYPE, ev.kind);
        int(&mut e, EVENT_TRACK_UUID, ev.track);
        if !ev.category.is_empty() {
            text(&mut e, EVENT_CATEGORY, ev.category);
        }
        if let Some(name) = ev.name {
            text(&mut e, EVENT_NAME, name);
        }
        let size: usize = ev.args.iter().map(|(k, v)| k.len() + v.to_string().len()).sum();
        let mut room = size.saturating_mul(4).clamp(MIN_ARGS, MAX_ARGS);
        for (key, value) in &ev.args {
            annotate(&mut e, key, value, 0, &mut room);
        }
        if let Some(v) = ev.counter {
            if v.fract() == 0.0 && v.abs() < 9e15 {
                int(&mut e, EVENT_COUNTER_VALUE, v as i64 as u64);
            } else {
                double(&mut e, EVENT_DOUBLE_COUNTER_VALUE, v);
            }
        }
        bytes(out, PACKET_TRACK_EVENT, &e);
    })
}

// --- the trace ---

/// Packets in the order a trace holds them: descriptors and snapshots first, then events by time,
/// a slice's end before a begin at the same instant, so back-to-back slices don't nest.
#[derive(Default)]
struct Packets {
    head: Vec<Vec<u8>>,
    timed: Vec<(u64, u8, usize, Vec<u8>)>,
    uuid: u64,
}

impl Packets {
    fn track(&mut self, name: &str, parent: Option<u64>, unit: Option<&str>) -> u64 {
        self.uuid += 1;
        self.head.push(descriptor(self.uuid, name, parent, unit));
        self.uuid
    }

    fn push(&mut self, ts: u64, end: bool, ev: &Ev<'_>) {
        let n = self.timed.len();
        self.timed.push((ts, u8::from(!end), n, track_event(ts, ev)));
    }

    fn instant(&mut self, ts: u64, track: u64, category: &str, name: &str, args: Vec<(&str, Value)>) {
        self.push(ts, false, &Ev { kind: TYPE_INSTANT, track, name: Some(name), category, args, counter: None });
    }

    fn slice(&mut self, from: u64, to: u64, track: u64, category: &str, name: &str, args: Vec<(&str, Value)>) {
        // A zero-length slice would sort its end before its begin.
        let to = to.max(from.saturating_add(1));
        self.push(from, false, &Ev { kind: TYPE_BEGIN, track, name: Some(name), category, args, counter: None });
        self.push(to, true, &Ev { kind: TYPE_END, track, name: None, category: "", args: Vec::new(), counter: None });
    }

    fn counter(&mut self, ts: u64, track: u64, value: f64) {
        self.push(ts, false, &Ev { kind: TYPE_COUNTER, track, name: None, category: "", args: Vec::new(), counter: Some(value) });
    }
}

/// `name` cut to [`MAX_NAME`] characters.
fn short(name: &str) -> String {
    match name.char_indices().nth(MAX_NAME) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_owned(),
    }
}

/// Lanes for spans `(start, end)` that may overlap: the lane each goes to, the first whose last
/// span ended by its start. Slices on one track must nest, so overlapping ones need their own.
fn lanes(spans: &[(u64, u64)]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by_key(|&i| spans[i]);
    let mut ends: Vec<u64> = Vec::new();
    let mut lane_of = vec![0; spans.len()];
    for i in order {
        let (start, end) = spans[i];
        let lane = ends.iter().position(|&e| e <= start).unwrap_or_else(|| {
            ends.push(0);
            ends.len() - 1
        });
        ends[lane] = end.max(start.saturating_add(1));
        lane_of[i] = lane;
    }
    lane_of
}

fn lane_name(base: &str, lane: usize) -> String {
    if lane == 0 { base.to_owned() } else { format!("{base} #{}", lane + 1) }
}

/// The unit a perf metric's name ends in (`mem.footprint_mb`, `cpu.pct`), when it says one.
pub fn unit_of(metric: &str) -> Option<&'static str> {
    let tail = metric.rsplit(['.', '_']).next().unwrap_or(metric);
    Some(match tail.to_ascii_lowercase().as_str() {
        "pct" | "percent" => "%",
        "mb" => "MB",
        "kb" => "KB",
        "bytes" | "b" => "B",
        "ms" => "ms",
        "ns" => "ns",
        "us" => "µs",
        "s" | "sec" => "s",
        "fps" => "fps",
        "hz" => "Hz",
        "c" | "celsius" => "°C",
        _ => return None,
    })
}

/// The trace of `input` restricted to `range`.
pub fn write(input: &Input, range: Range) -> Vec<u8> {
    write_noting(input, range, &mut Vec::new())
}

/// [`fn@write`], with what couldn't be drawn as it is added to `warnings`.
pub fn write_noting(input: &Input, range: Range, warnings: &mut Vec<String>) -> Vec<u8> {
    let mut p = Packets::default();
    // The snapshot is the first packet, so every timestamp after it resolves. Without a clock the
    // recording clock is the boot clock from zero.
    let (mono, unix) = input.clock.as_ref().map_or((0, 0), |c| (c.origin_mono_ns, c.origin_unix_ns));
    let at_origin = [(RECORDING_CLOCK, 0), (CLOCK_BOOTTIME, mono), (CLOCK_MONOTONIC, mono), (CLOCK_REALTIME, unix)];
    let at_origin: &[(u64, u64)] = if input.clock.is_some() { &at_origin } else { &at_origin[..2] };
    p.head.push(clock_snapshot(at_origin, true));
    if let Some(clock) = &input.clock {
        // Later snapshots: the same instant on the host's clocks; where they moved against the
        // first, the wall clock stepped (the recording clock has its own mapping of that).
        for s in clock.snapshots.iter().skip(1) {
            let t = s.mono_ns.saturating_sub(clock.origin_mono_ns);
            let at = [(RECORDING_CLOCK, t), (CLOCK_BOOTTIME, s.mono_ns), (CLOCK_MONOTONIC, s.mono_ns), (CLOCK_REALTIME, s.unix_ns)];
            p.head.push(clock_snapshot(&at, false));
        }
    }
    let root_name = if input.device.is_empty() { "simee recording" } else { &input.device };
    let root = p.track(&format!("simee: {root_name}"), None, None);

    events(&mut p, root, &input.events, range);
    flows(&mut p, root, &input.flows, range);
    for (source, lines) in &input.logs {
        logs(&mut p, root, source, lines, range);
    }
    perf(&mut p, root, &input.samples, range);
    signpost_tracks(&mut p, root, &input.signposts, range);
    for (name, rows) in &input.client {
        let crowded = client(&mut p, root, name, rows, range);
        if crowded > 0 {
            warnings.push(format!(
                "crowded:client: {crowded} spans of `{name}` cross those on all {MAX_LANES} lanes and are instants, with their `end`"
            ));
        }
    }
    attachments(&mut p, root, &input.attachments, range);
    video(&mut p, root, &input.segments, range);

    let Packets { head, mut timed, .. } = p;
    timed.sort_by_key(|(ts, rank, n, _)| (*ts, *rank, *n));
    let mut out = Vec::new();
    for body in head.iter().chain(timed.iter().map(|(.., body)| body)) {
        bytes(&mut out, 1, body);
    }
    out
}

fn events(p: &mut Packets, root: u64, rows: &[Event], range: Range) {
    let mut by_track: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
    for e in rows.iter().filter(|e| range.overlaps(e.t, e.t.saturating_add(e.d_ns.unwrap_or(0)))) {
        by_track.entry(e.track.as_str()).or_default().push(e);
    }
    for (name, rows) in by_track {
        let spans: Vec<(u64, u64)> = rows.iter().map(|e| (ns(e.t), ns(e.t.saturating_add(e.d_ns.unwrap_or(0).max(0))))).collect();
        let lane_of = lanes(&spans);
        let mut tracks: Vec<u64> = Vec::new();
        for (e, lane) in rows.iter().zip(lane_of) {
            while tracks.len() <= lane {
                let label = lane_name(name, tracks.len());
                tracks.push(p.track(&label, Some(root), None));
            }
            let mut args = vec![("src", Value::from(e.src.as_str()))];
            if let Some(ok) = e.ok {
                args.push(("ok", Value::from(ok)));
            }
            if let Value::Object(map) = &e.args {
                args.extend(map.iter().map(|(k, v)| (k.as_str(), v.clone())));
            } else if !e.args.is_null() {
                args.push(("args", e.args.clone()));
            }
            // A marker is named by its label.
            let title = (e.kind == "marker").then(|| e.args.get("label").and_then(Value::as_str)).flatten().unwrap_or(&e.kind);
            let name = short(title);
            match e.d_ns {
                Some(d) if d > 0 => p.slice(ns(e.t), ns(e.t.saturating_add(d)), tracks[lane], category(&e.track), &name, args),
                _ => p.instant(ns(e.t), tracks[lane], category(&e.track), &name, args),
            }
        }
    }
}

fn category(track: &str) -> &str {
    match track {
        "input" | "device" | "app" | "marker" => track,
        _ => "event",
    }
}

fn flows(p: &mut Packets, root: u64, rows: &[Flow], range: Range) {
    let rows: Vec<&Flow> = rows.iter().filter(|f| range.overlaps(f.t, f.end)).collect();
    let spans: Vec<(u64, u64)> = rows.iter().map(|f| (ns(f.t), ns(f.end.max(f.t)))).collect();
    let mut tracks: Vec<u64> = Vec::new();
    for (f, lane) in rows.iter().zip(lanes(&spans)) {
        while tracks.len() <= lane {
            let label = lane_name("network", tracks.len());
            tracks.push(p.track(&label, Some(root), None));
        }
        let mut args = vec![
            ("method", Value::from(f.method.as_str())),
            ("url", Value::from(f.url.as_str())),
            ("bytes_in", Value::from(f.bytes_in)),
            ("bytes_out", Value::from(f.bytes_out)),
        ];
        if let Some(status) = f.status {
            args.push(("status", Value::from(status)));
        }
        if let Some(ttfb) = f.ttfb_ms {
            args.push(("ttfb_ms", Value::from(ttfb)));
        }
        let name = short(&format!("{} {}", f.method, f.url));
        p.slice(ns(f.t), ns(f.end.max(f.t)), tracks[lane], "network", &name, args);
    }
}

fn logs(p: &mut Packets, root: u64, source: &str, rows: &[LogLine], range: Range) {
    let rows: Vec<&LogLine> = rows.iter().filter(|l| range.has(l.t)).collect();
    if rows.is_empty() {
        return;
    }
    // Lines per second, a point for every second between the first and last line.
    let mut per_second: BTreeMap<i64, u32> = BTreeMap::new();
    for l in &rows {
        *per_second.entry(l.t / 1_000_000_000).or_default() += 1;
    }
    let density = p.track(&format!("logs {source}"), Some(root), Some("lines/s"));
    let (first, last) = (per_second.keys().next().copied().unwrap_or(0), per_second.keys().last().copied().unwrap_or(0));
    for second in first..=last {
        p.counter(ns(second.saturating_mul(1_000_000_000)), density, f64::from(per_second.get(&second).copied().unwrap_or(0)));
    }
    let mut errors: Option<u64> = None;
    for l in rows.iter().filter(|l| matches!(l.lvl.as_str(), "E" | "F")) {
        let track = *errors.get_or_insert_with(|| p.track(&format!("errors {source}"), Some(root), None));
        let args = vec![("lvl", Value::from(l.lvl.as_str())), ("tag", Value::from(l.tag.as_str())), ("pid", Value::from(l.pid))];
        p.instant(ns(l.t), track, "log", &short(&format!("{}: {}", l.tag, l.msg)), args);
    }
}

fn perf(p: &mut Packets, root: u64, rows: &[Sample], range: Range) {
    let mut tracks: BTreeMap<&str, u64> = BTreeMap::new();
    for s in rows.iter().filter(|s| range.has(s.t) && s.v.is_finite()) {
        let track =
            *tracks.entry(s.m.as_str()).or_insert_with(|| p.track(&format!("perf {}", s.m), Some(root), Some(unit_of(&s.m).unwrap_or(""))));
        p.counter(ns(s.t), track, s.v);
    }
}

fn signpost_tracks(p: &mut Packets, root: u64, rows: &[Signpost], range: Range) {
    let mut by_pid: BTreeMap<u32, Vec<&Signpost>> = BTreeMap::new();
    for s in rows.iter().filter(|s| range.overlaps(s.t, s.end.unwrap_or(s.t))) {
        by_pid.entry(s.pid).or_default().push(s);
    }
    for (pid, rows) in by_pid {
        let spans: Vec<(u64, u64)> = rows.iter().map(|s| (ns(s.t), ns(s.end.unwrap_or(s.t)))).collect();
        let mut tracks: Vec<u64> = Vec::new();
        for (s, lane) in rows.iter().zip(lanes(&spans)) {
            while tracks.len() <= lane {
                let label = lane_name(&format!("signposts pid {pid}"), tracks.len());
                tracks.push(p.track(&label, Some(root), None));
            }
            let args = vec![("source", Value::from(s.category.as_str()))];
            match s.end {
                Some(end) => p.slice(ns(s.t), ns(end), tracks[lane], "signpost", &short(&s.name), args),
                None => p.instant(ns(s.t), tracks[lane], "signpost", &short(&s.name), args),
            }
        }
    }
}

/// What a client's row is called: its title, or what it says.
fn client_title(row: &ClientRow) -> String {
    let said = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let body = || match (&row.role, said(&row.body)) {
        (Some(role), Some(body)) => Some(format!("{role}: {body}")),
        (_, body) => body,
    };
    short(&said(&row.title).or_else(body).unwrap_or_else(|| row.kind.clone()))
}

/// Draws a client's track, and says how many of its spans had no lane left.
fn client(p: &mut Packets, root: u64, name: &str, rows: &[Joined], range: Range) -> usize {
    let rows: Vec<&Joined> = rows.iter().filter(|j| range.overlaps(j.t, j.end.unwrap_or(j.t))).collect();
    if rows.is_empty() {
        return 0;
    }
    let mut crowded = 0;
    let base = format!("client {name}");
    let mut tracks = vec![p.track(&base, Some(root), None)];
    // The ends of the slices open on each lane at the time reached, the innermost last.
    let mut lanes: Vec<Vec<u64>> = vec![Vec::new()];
    // By start, and of two that start together the longer first: it is the outer one.
    let mut order: Vec<(u64, u64, &Joined)> = rows
        .iter()
        .map(|j| {
            let from = ns(j.t);
            (from, j.end.map_or(from, |end| ns(end).max(from.saturating_add(1))), *j)
        })
        .collect();
    order.sort_by_key(|(from, to, _)| (*from, std::cmp::Reverse(*to)));
    for (from, to, j) in order {
        let Ok(Value::Object(mut fields)) = serde_json::to_value(&j.row) else { continue };
        for place in ["t", "at", "d"] {
            fields.remove(place);
        }
        if let Some(data) = &j.end_data {
            fields.insert("end.data".into(), data.clone());
        }
        let mut args: Vec<_> = fields.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let title = client_title(&j.row);
        if j.end.is_none() {
            p.instant(from, tracks[0], "client", &title, args);
            continue;
        }
        let fits = |open: &mut Vec<u64>| {
            while open.last().is_some_and(|&end| end <= from) {
                open.pop();
            }
            open.last().is_none_or(|&end| to <= end)
        };
        let lane = lanes.iter_mut().position(fits).unwrap_or(lanes.len());
        if lane == MAX_LANES {
            crowded += 1;
            args.push(("end", to.into()));
            p.instant(from, tracks[0], "client", &title, args);
            continue;
        }
        if lane == lanes.len() {
            lanes.push(Vec::new());
            tracks.push(p.track(&lane_name(&base, lane), Some(root), None));
        }
        lanes[lane].push(to);
        p.slice(from, to, tracks[lane], "client", &title, args);
    }
    crowded
}

fn attachments(p: &mut Packets, root: u64, rows: &[Attachment], range: Range) {
    let rows: Vec<&Attachment> = rows
        .iter()
        .filter(|a| range.overlaps(i64::try_from(a.t0_ns).unwrap_or(i64::MAX), i64::try_from(a.t1_ns).unwrap_or(i64::MAX)))
        .collect();
    let spans: Vec<(u64, u64)> = rows.iter().map(|a| (a.t0_ns, a.t1_ns.max(a.t0_ns))).collect();
    let mut tracks: Vec<u64> = Vec::new();
    for (a, lane) in rows.iter().zip(lanes(&spans)) {
        while tracks.len() <= lane {
            let label = lane_name("attachments", tracks.len());
            tracks.push(p.track(&label, Some(root), None));
        }
        let args = vec![("kind", Value::from(a.kind.as_str())), ("path", Value::from(a.path.as_str()))];
        p.slice(a.t0_ns, a.t1_ns.max(a.t0_ns), tracks[lane], "attachment", &short(&a.name), args);
    }
}

fn video(p: &mut Packets, root: u64, rows: &[Segment], range: Range) {
    let clamp = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    let rows: Vec<&Segment> = rows.iter().filter(|s| range.overlaps(clamp(s.t_ns), clamp(s.end_ns))).collect();
    if rows.is_empty() {
        return;
    }
    let segments = p.track("video", Some(root), None);
    let idrs = p.track("video keyframes", Some(root), None);
    for s in rows {
        p.slice(s.t_ns, s.end_ns.max(s.t_ns), segments, "video", "segment", vec![("bytes", Value::from(s.bytes))]);
        for &t in s.idr_t_ns.iter().filter(|&&t| range.has(clamp(t))) {
            p.instant(t, idrs, "video", "IDR", Vec::new());
        }
    }
}

#[cfg(test)]
mod tests;
