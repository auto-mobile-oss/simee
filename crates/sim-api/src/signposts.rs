//! `signposts` (#3305): an on/off collection of an iOS device's `os_signpost` intervals, the
//! app's and the system's. `start` opens one in-device `log stream --signpost` filtered by the
//! call's subsystem, category, name and process (the caller opens it: CoreSimulator's spawn or
//! `simctl spawn`); a pump pairs its lines ([`sim_core::signposts::Pairer`], bounded) and writes
//! each interval's duration to the perf store as it closes. `stop` ends the stream, keeps the
//! collection as a Perfetto trace record (attached to a live recording of the device) and answers
//! the intervals. `status` says what runs. Pure of the device: tests feed a reader.
//!
//! The stream is the session's own, not `frame_stats`' shared one (#2747): widening that one's
//! predicate waits on #2747's measurement.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::perf::record::{Manifest, Records};
use sim_core::perf::store::Store;
use sim_core::platform::Platform;
use sim_core::signpost::StreamClock;
use sim_core::signposts::{Collected, Filters, Pairer};

use crate::params::str_param;
use crate::ui_trace::LogStream;

/// What a session keeps of each list (intervals, events, unpaired ends, open begins); the rest
/// are counted in `dropped`. About 300 bytes an interval: a few MB at most per device.
pub const KEEP: usize = 20_000;
/// The longest line read whole; the rest of a longer one is skipped (and counted).
pub const MAX_LINE: usize = 64 << 10;
/// Intervals `stop` lists when `limit` isn't given.
pub const DEFAULT_LIMIT: usize = 50;
/// How long `stop` waits for the stream's output to end.
pub const DRAIN: Duration = Duration::from_secs(5);
/// The record's artifact.
pub const TRACE_FILE: &str = "signposts.perfetto-trace";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Status,
}

/// A call's parameters (the device and its process are the caller's).
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub action: Action,
    pub filters: Filters,
    pub limit: usize,
}

fn opt_string(p: &Value, key: &str) -> Result<Option<String>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Err(format!("`{key}` is empty: leave it out to keep every {key}")),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("`{key}` is a string")),
    }
}

/// `action` (`start`, `stop`, `status`), the filters (`subsystem`, `category`, `name`; `pid` is
/// the caller's, from `pid` or `bundle_id`) and `limit`. Filters and `limit` go with the action
/// that uses them: a filter on `stop` is refused, not ignored; `limit` is read by `stop` alone.
pub fn options(p: &Value) -> Result<Options, String> {
    let action = match str_param(p, "action") {
        Some("start") => Action::Start,
        Some("stop") => Action::Stop,
        Some("status") | None => Action::Status,
        Some(other) => return Err(format!("`action` is start, stop or status, not `{other}`")),
    };
    let filters =
        Filters { subsystem: opt_string(p, "subsystem")?, category: opt_string(p, "category")?, name: opt_string(p, "name")?, pid: None };
    if action != Action::Start {
        for key in ["subsystem", "category", "name", "pid", "bundle_id"] {
            if p.get(key).is_some_and(|v| !v.is_null()) {
                return Err(format!("`{key}` is a filter of `action: start`; the session keeps the ones it started with"));
            }
        }
    }
    let limit = match p.get("limit") {
        None | Some(Value::Null) => DEFAULT_LIMIT,
        Some(v) => v.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or("`limit` is a whole number of intervals")?,
    };
    Ok(Options { action, filters, limit })
}

/// Where a session writes each closed interval's duration: `(metric, Unix ms, ms)`; false when
/// the store refused it.
pub type RowSink = Box<dyn FnMut(&str, i64, f64) -> bool + Send>;

/// The perf store's sink for `device`: the process's installed series sink when one runs (the
/// sampler holds the device's writer), else a writer of the host's store. `Err` says why rows
/// can't be written; the collection goes on without them.
pub fn store_sink(device: &str) -> Result<RowSink, String> {
    if let Some(sink) = crate::frames::installed_sink() {
        let device = device.to_owned();
        return Ok(Box::new(move |metric, at, v| {
            sink.append_named(&device, u64::try_from(at).unwrap_or(0), &[(metric.to_owned(), v)]);
            true
        }));
    }
    let store = crate::perf::host_store()?;
    let mut w = store.writer(device).map_err(|e| format!("the performance store's writer for {device}: {e}"))?;
    Ok(Box::new(move |metric, at, v| w.push(metric, at, v).is_ok()))
}

/// What the pump and the calls share.
struct State {
    pairer: Pairer,
    lines: u64,
    long_lines: u64,
    rows_written: u64,
    rows_refused: u64,
    sink: Option<RowSink>,
    /// Why there is no sink.
    sink_error: Option<String>,
    /// The stream ended on its own (`log` exited, the device shut down).
    ended: bool,
}

struct Session {
    filters: Filters,
    via: String,
    started_ms: i64,
    started_s: f64,
    wall_minus_uptime_ms: f64,
    state: Arc<Mutex<State>>,
    stop: Option<Box<dyn FnOnce() + Send>>,
    done: mpsc::Receiver<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(Mutex::default)
}

/// Reads one line of at most [`MAX_LINE`] bytes into `buf` (the rest of a longer one is read and
/// skipped). `Ok(None)` at the end; `Ok(Some(true))` for a line that was cut.
fn read_line(r: &mut impl BufRead, buf: &mut Vec<u8>) -> std::io::Result<Option<bool>> {
    buf.clear();
    let mut cut = false;
    let mut any = false;
    loop {
        let chunk = r.fill_buf()?;
        if chunk.is_empty() {
            return Ok(any.then_some(cut));
        }
        any = true;
        let (take, newline) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        let room = MAX_LINE.saturating_sub(buf.len());
        if take > room {
            cut = true;
        }
        buf.extend_from_slice(&chunk[..take.min(room)]);
        r.consume(take);
        if newline {
            return Ok(Some(cut));
        }
    }
}

fn pump(reader: Box<dyn Read + Send>, filters: Filters, clock: StreamClock, wall_minus_uptime_ms: f64, state: Arc<Mutex<State>>) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    while let Ok(Some(cut)) = read_line(&mut reader, &mut buf) {
        let line = String::from_utf8_lossy(&buf);
        let mut st = lock(&state);
        st.lines += 1;
        if cut {
            st.long_lines += 1;
            continue;
        }
        // Only a signpost is worth parsing: `log`'s banner and anything else are passed over.
        if !line.contains("signpostType") {
            continue;
        }
        let Some(sp) = sim_core::signposts::parse_line(&line, clock).filter(|s| filters.matches(s)) else { continue };
        if let Some(point) = st.pairer.push(sp) {
            let at = (point.at_ms + wall_minus_uptime_ms).round() as i64;
            let ok = point.value_ms.is_finite()
                && point.value_ms >= 0.0
                && st.sink.as_mut().is_some_and(|s| s(&point.metric, at, point.value_ms));
            if ok {
                st.rows_written += 1;
            } else if st.sink.is_some() {
                st.rows_refused += 1;
            }
        }
    }
    lock(&state).ended = true;
}

/// The clocks a session needs: the stream's, and the wall clock less the uptime clock (ms).
#[derive(Clone, Copy, Debug)]
pub struct Clocks {
    pub stream: StreamClock,
    pub wall_minus_uptime_ms: f64,
    /// Now on the uptime clock, seconds.
    pub now_s: f64,
    /// Now on the wall clock, Unix ms.
    pub now_ms: i64,
}

impl Clocks {
    /// The host's clocks, read now.
    pub fn host() -> Clocks {
        let (numer, denom) = sim_hostclock::mach_timebase();
        let stream =
            StreamClock { timebase: sim_core::signpost::Timebase { numer, denom }, slept_ns: sim_hostclock::continuous_offset_ns() };
        let now_s = sim_hostclock::mono_ns() as f64 / 1e9;
        let now_ms = sim_core::perf::store::wall_ms();
        Clocks { stream, wall_minus_uptime_ms: now_ms as f64 - now_s * 1e3, now_s, now_ms }
    }
}

/// Starts `device`'s collection with `filters`: `open` starts the stream, `via` names the path
/// that did (`native`, `stock`), `sink` takes the rows (`Err`: why there are none). Refused while
/// one runs on the device.
pub fn start(
    device: &str,
    filters: Filters,
    via: &str,
    clocks: Clocks,
    sink: Result<RowSink, String>,
    open: impl FnOnce() -> Result<LogStream, String>,
) -> Result<Value, String> {
    let mut all = lock(sessions());
    if let Some(s) = all.get(device) {
        return Err(format!(
            "signposts are already on for {device} (since {} ms, {}): stop them first",
            s.started_ms,
            describe(&s.filters)
        ));
    }
    let stream = open()?;
    let (sink, sink_error) = match sink {
        Ok(s) => (Some(s), None),
        Err(e) => (None, Some(e)),
    };
    let state = Arc::new(Mutex::new(State {
        pairer: Pairer::bounded(KEEP),
        lines: 0,
        long_lines: 0,
        rows_written: 0,
        rows_refused: 0,
        sink,
        sink_error,
        ended: false,
    }));
    let (tx, done) = mpsc::channel();
    let (st, f, clock, offset) = (state.clone(), filters.clone(), clocks.stream, clocks.wall_minus_uptime_ms);
    let reader = stream.reader;
    let spawned = std::thread::Builder::new().name(format!("signposts-session-{device}")).spawn(move || {
        pump(reader, f, clock, offset, st);
        let _ = tx.send(());
    });
    if let Err(e) = spawned {
        (stream.stop)();
        return Err(format!("can't read the device's signposts: {e}"));
    }
    let session = Session {
        filters,
        via: via.to_owned(),
        started_ms: clocks.now_ms,
        started_s: clocks.now_s,
        wall_minus_uptime_ms: offset,
        state,
        stop: Some(stream.stop),
        done,
    };
    let v = status_json(device, Some(&session));
    all.insert(device.to_owned(), session);
    Ok(v)
}

fn describe(f: &Filters) -> String {
    let mut parts = Vec::new();
    if let Some(s) = &f.subsystem {
        parts.push(format!("subsystem {s}"));
    }
    if let Some(c) = &f.category {
        parts.push(format!("category {c}"));
    }
    if let Some(n) = &f.name {
        parts.push(format!("name {n}"));
    }
    if let Some(p) = f.pid {
        parts.push(format!("pid {p}"));
    }
    if parts.is_empty() { "every signpost".to_owned() } else { parts.join(", ") }
}

fn filters_json(f: &Filters) -> Value {
    json!({"subsystem": f.subsystem, "category": f.category, "name": f.name, "pid": f.pid})
}

fn status_json(device: &str, s: Option<&Session>) -> Value {
    let Some(s) = s else {
        return json!({"device": device, "platform": Platform::Ios, "on": false});
    };
    let st = lock(&s.state);
    json!({
        "device": device,
        "platform": Platform::Ios,
        "on": true,
        "via": s.via,
        "filters": filters_json(&s.filters),
        "predicate": s.filters.predicate(),
        "started_ms": s.started_ms,
        "lines": st.lines,
        "signposts": st.pairer.seen,
        "intervals": st.pairer.closed_n,
        "open": st.pairer.open_count(),
        "unpaired_ends": st.pairer.unpaired_count() as u64 + st.pairer.dropped.unpaired_ends,
        "events": st.pairer.event_count() as u64 + st.pairer.dropped.events,
        "dropped": st.pairer.dropped,
        "long_lines": st.long_lines,
        "series": series_json(&st),
        "stream_ended": st.ended,
    })
}

fn series_json(st: &State) -> Value {
    json!({"written": st.rows_written, "refused": st.rows_refused, "error": st.sink_error})
}

/// `device`'s collection now.
pub fn status(device: &str) -> Value {
    status_json(device, lock(sessions()).get(device))
}

/// Ends `device`'s collection: stops its stream, waits up to `drain` for the output to end, keeps
/// the collection in `store` as a Perfetto trace record and answers the intervals (the first
/// `limit` by end time) with a summary per kind. `now` gives the clocks at the stop.
pub fn stop(device: &str, limit: usize, drain: Duration, now: Clocks, store: Result<Store, String>) -> Result<Value, String> {
    let mut session = lock(sessions()).remove(device).ok_or_else(|| format!("signposts aren't on for {device}: start them first"))?;
    // A stream whose output already ended is not signaled: its pid may be another process's by
    // now (#139). Dropping its stop still reaps a stock child.
    if let Some(stop) = session.stop.take()
        && !lock(&session.state).ended
    {
        stop();
    }
    let drained = session.done.recv_timeout(drain).is_ok();
    let mut st = lock(&session.state);
    // The writer (when the session holds one) is released here, flushed.
    st.sink = None;
    let pairer = std::mem::take(&mut st.pairer);
    let (lines, long_lines, closed_n, dropped, ended) = (st.lines, st.long_lines, pairer.closed_n, pairer.dropped, st.ended);
    let series = series_json(&st);
    drop(st);
    let collected = pairer.finish();
    let mut limits: Vec<String> = Vec::new();
    if !drained {
        limits.push(format!(
            "the stream's output didn't end within {} s of the stop: lines still on their way are not counted",
            drain.as_secs()
        ));
    }
    if dropped.total() > 0 {
        limits.push(format!(
            "past {KEEP} of a kind, lines were counted and not kept (`dropped`): the series still has every closed interval's duration"
        ));
    }
    if long_lines > 0 {
        limits.push(format!("{long_lines} lines longer than {} KiB were skipped", MAX_LINE >> 10));
    }
    let shown: Vec<Value> = collected
        .intervals
        .iter()
        .take(limit)
        .map(|i| {
            json!({
                "subsystem": i.subsystem, "category": i.category, "name": i.name, "id": i.id, "pid": i.pid,
                "begin_ms": round3(i.begin_s * 1e3 + session.wall_minus_uptime_ms),
                "duration_ms": round3(i.duration_ms()),
                "message": i.message,
            })
        })
        .collect();
    let kinds = kinds_json(&collected);
    let t1 = now.now_ms.max(session.started_ms);
    let (record, trace_file) = keep(store, device, &session, &collected, now.now_s, t1, &kinds, &mut limits);
    let mut v = json!({
        "device": device,
        "platform": Platform::Ios,
        "on": false,
        "via": session.via,
        "filters": filters_json(&session.filters),
        "duration_ms": t1 - session.started_ms,
        "lines": lines,
        "intervals": closed_n,
        "listed": shown,
        "kinds": kinds,
        "open": collected.open.iter().map(|o| json!({"subsystem": o.subsystem, "category": o.category, "name": o.name, "id": o.id, "pid": o.pid})).collect::<Vec<_>>(),
        "unpaired_ends": collected.unpaired_ends.len() as u64 + dropped.unpaired_ends,
        "events": collected.events.len() as u64 + dropped.events,
        "dropped": dropped,
        "series": series,
        "stream_ended": ended,
        "record": record,
        "trace_file": trace_file,
    });
    if !limits.is_empty() {
        v["limits"] = json!(limits);
    }
    Ok(v)
}

fn round3(x: f64) -> f64 {
    (x * 1e3).round() / 1e3
}

/// One entry per (subsystem, category, name) kept: count, total, mean and max in ms, and the
/// perf metric the durations are under; by total, most first.
fn kinds_json(c: &Collected) -> Vec<Value> {
    let mut by: BTreeMap<(&str, &str, &str), (u64, f64, f64)> = BTreeMap::new();
    for i in &c.intervals {
        let e = by.entry((&i.subsystem, &i.category, &i.name)).or_insert((0, 0.0, 0.0));
        let d = i.duration_ms();
        e.0 += 1;
        e.1 += d;
        e.2 = e.2.max(d);
    }
    let mut out: Vec<(f64, Value)> = by
        .into_iter()
        .map(|((s, c, n), (count, total, max))| {
            (
                total,
                json!({
                    "subsystem": s, "category": c, "name": n, "count": count,
                    "total_ms": round3(total), "mean_ms": round3(total / count as f64), "max_ms": round3(max),
                    "metric": sim_core::signposts::metric(s, c, n),
                }),
            )
        })
        .collect();
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().map(|(_, v)| v).collect()
}

/// Keeps the collection as a `trace` record (a Perfetto trace) and attaches it to a live
/// recording of the device: `(record id, trace path)`, nulls with a line of `limits` when it
/// wasn't kept.
#[allow(clippy::too_many_arguments)]
fn keep(
    store: Result<Store, String>,
    device: &str,
    s: &Session,
    c: &Collected,
    stop_s: f64,
    t1: i64,
    kinds: &[Value],
    limits: &mut Vec<String>,
) -> (Value, Value) {
    let trace = sim_core::signposts::export::perfetto(c, stop_s.max(s.started_s));
    if trace.is_empty() {
        return (Value::Null, Value::Null);
    }
    let kept = store.and_then(|store| {
        let id = Records::new_id("trace", s.started_ms);
        let manifest = Manifest {
            id,
            kind: "trace".into(),
            device: device.to_owned(),
            platform: Platform::Ios,
            app: None,
            t0: s.started_ms,
            t1,
            tool: "simee".into(),
            tool_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            format: "perfetto-trace".into(),
            bytes: 0,
            path: TRACE_FILE.into(),
            open_with: Some("perfetto".into()),
            summary: json!({
                "source": "signposts", "filters": filters_json(&s.filters), "intervals": c.intervals.len(),
                "open": c.open.len(), "unpaired_ends": c.unpaired_ends.len(), "events": c.events.len(),
                "top": kinds.iter().take(3).cloned().collect::<Vec<_>>(),
            }),
        };
        let m = store.commit_artifact(manifest, &trace).map_err(|e| e.to_string())?;
        crate::record::auto_attach(store.root(), &m);
        let path = store.records().dir(device, &m.id).map(|d| d.join(TRACE_FILE)).map_err(|e| e.to_string())?;
        Ok((m.id, path))
    });
    match kept {
        Ok((id, path)) => (json!(id), json!(path.to_string_lossy())),
        Err(why) => {
            limits.push(format!("record: the collection wasn't kept in the performance store: {why}"));
            (Value::Null, Value::Null)
        }
    }
}

/// Stops every device's collection without keeping it (the shutdown of `simee serve` and `simee mcp`).
pub fn stop_all() {
    for (_, mut s) in lock(sessions()).drain() {
        if let Some(stop) = s.stop.take()
            && !lock(&s.state).ended
        {
            stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use sim_core::signpost::Timebase;

    /// Nanosecond ticks, a host that never slept.
    const CLOCK: StreamClock = StreamClock { timebase: Timebase { numer: 1, denom: 1 }, slept_ns: 0 };
    const WALL: i64 = 1_800_000_000_000;

    fn clocks(now_s: f64) -> Clocks {
        Clocks { stream: CLOCK, wall_minus_uptime_ms: WALL as f64, now_s, now_ms: WALL + (now_s * 1e3) as i64 }
    }

    fn sp(kind: &str, id: u64, sub: &str, name: &str, ms: u64) -> String {
        format!(
            r#"{{"subsystem":"{sub}","category":"c","signpostName":"{name}","signpostType":"{kind}","signpostID":{id},"processID":7,"machTimestamp":{},"eventMessage":"m"}}"#,
            ms * 1_000_000
        )
    }

    /// A stream of `text` that ends when stopped (or at once with `end`).
    fn stream(text: String, end: bool, stopped: Arc<AtomicBool>) -> impl FnOnce() -> Result<LogStream, String> {
        move || {
            struct R {
                data: std::io::Cursor<Vec<u8>>,
                end: bool,
                stopped: Arc<AtomicBool>,
            }
            impl Read for R {
                fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                    let n = self.data.read(buf)?;
                    if n > 0 || self.end {
                        return Ok(n);
                    }
                    while !self.stopped.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Ok(0)
                }
            }
            let s = stopped.clone();
            Ok(LogStream {
                reader: Box::new(R { data: std::io::Cursor::new(text.into_bytes()), end, stopped }),
                stop: Box::new(move || s.store(true, Ordering::SeqCst)),
            })
        }
    }

    type Rows = Arc<Mutex<Vec<(String, i64, f64)>>>;

    fn rows_sink() -> (Rows, RowSink) {
        let rows: Rows = Arc::default();
        let r = rows.clone();
        (
            rows,
            Box::new(move |m, at, v| {
                lock(&r).push((m.to_owned(), at, v));
                true
            }),
        )
    }

    fn wait_for(device: &str, intervals: u64) {
        for _ in 0..400 {
            if status(device)["intervals"].as_u64() >= Some(intervals) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{device}: {}", status(device));
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("simee-signposts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn options_take_an_action_its_filters_and_a_limit() {
        let o = options(&json!({"action": "start", "subsystem": "com.acme", "name": "load"})).expect("start");
        assert_eq!(o.action, Action::Start);
        assert_eq!(
            (o.filters.subsystem.as_deref(), o.filters.category.as_deref(), o.filters.name.as_deref()),
            (Some("com.acme"), None, Some("load"))
        );
        assert_eq!(options(&json!({})).expect("status").action, Action::Status);
        assert_eq!(options(&json!({"action": "stop", "limit": 3})).expect("stop").limit, 3);
        assert_eq!(options(&json!({"action": "stop"})).expect("stop").limit, DEFAULT_LIMIT);
        for bad in [
            json!({"action": "pause"}),
            json!({"action": "stop", "subsystem": "x"}),
            json!({"action": "status", "bundle_id": "x"}),
            json!({"action": "start", "subsystem": ""}),
            json!({"action": "start", "name": 3}),
            json!({"action": "stop", "limit": -1}),
        ] {
            assert!(options(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_session_pairs_filters_writes_rows_and_keeps_a_trace() {
        let device = "SIGNPOSTS-SESSION";
        let lines = [
            "Filtering the log data using \"subsystem == \\\"com.acme\\\"\"".to_owned(),
            sp("begin", 1, "com.acme", "load", 100),
            sp("begin", 2, "com.acme", "load", 110),
            sp("end", 1, "com.acme", "load", 500),
            // Another subsystem: the device's predicate would have kept it out; the filter does here.
            sp("begin", 3, "other", "x", 120),
            sp("end", 3, "other", "x", 130),
            sp("end", 9, "com.acme", "late", 600),
            sp("begin", 4, "com.acme", "stuck", 700),
        ];
        let stopped = Arc::new(AtomicBool::new(false));
        let (rows, sink) = rows_sink();
        let filters = Filters { subsystem: Some("com.acme".into()), ..Filters::default() };
        let v = start(device, filters.clone(), "native", clocks(0.0), Ok(sink), stream(lines.join("\n") + "\n", false, stopped.clone()))
            .expect("started");
        assert_eq!((v["on"].as_bool(), v["via"].as_str()), (Some(true), Some("native")));
        assert_eq!(v["predicate"], json!("subsystem == \"com.acme\""));
        // A second start is refused while one runs.
        let again = start(device, filters, "stock", clocks(0.0), Err("x".into()), || Err("not opened".into())).expect_err("refused");
        assert!(again.contains("already on"), "{again}");
        wait_for(device, 1);
        let s = status(device);
        assert_eq!((s["intervals"].as_u64(), s["open"].as_u64(), s["unpaired_ends"].as_u64()), (Some(1), Some(2), Some(1)));
        assert_eq!(s["series"]["written"], json!(1));
        // The row is the interval's duration at its end, on the wall clock.
        assert_eq!(*lock(&rows), [("signpost.com_acme.c.load.ms".to_owned(), WALL + 500, 400.0)]);

        let root = temp("session");
        let v = stop(device, 10, Duration::from_secs(5), clocks(1.0), Ok(Store::new(&root))).expect("stopped");
        assert!(stopped.load(Ordering::SeqCst), "the stream was stopped");
        assert_eq!(v["intervals"], json!(1));
        assert_eq!(v["listed"][0]["duration_ms"], json!(400.0));
        assert_eq!(v["listed"][0]["begin_ms"], json!((WALL + 100) as f64));
        assert_eq!(v["kinds"][0]["metric"], json!("signpost.com_acme.c.load.ms"));
        assert_eq!(v["open"].as_array().map(Vec::len), Some(2));
        assert_eq!(v["unpaired_ends"], json!(1));
        assert!(v.get("limits").is_none(), "{v}");
        let path = std::path::PathBuf::from(v["trace_file"].as_str().expect("trace_file"));
        let trace = sim_core::perfetto::read(&std::fs::read(&path).expect("trace")).expect("a trace");
        assert!(trace.track_events.iter().any(|e| &*e.name == "load"));
        let m = Store::new(&root).records().get(v["record"].as_str().expect("record")).expect("index").expect("listed");
        assert_eq!((m.kind.as_str(), m.format.as_str(), m.platform), ("trace", "perfetto-trace", Platform::Ios));
        assert_eq!(status(device)["on"], json!(false));
        assert!(stop(device, 10, Duration::ZERO, clocks(1.0), Ok(Store::new(&root))).expect_err("off").contains("aren't on"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_stream_that_ends_on_its_own_is_reported_and_a_store_refusal_is_a_limit() {
        let device = "SIGNPOSTS-ENDED";
        let lines = [sp("begin", 1, "s", "a", 0), sp("end", 1, "s", "a", 10)];
        let v = start(
            device,
            Filters::default(),
            "stock",
            clocks(0.0),
            Err("no store here".into()),
            stream(lines.join("\n"), true, Arc::default()),
        )
        .expect("started");
        assert_eq!(v["series"]["error"], json!("no store here"));
        wait_for(device, 1);
        for _ in 0..400 {
            if status(device)["stream_ended"] == json!(true) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(status(device)["stream_ended"], json!(true));
        let v = stop(device, 0, Duration::from_secs(5), clocks(1.0), Err("no performance store".into())).expect("stopped");
        assert_eq!((v["intervals"].as_u64(), v["listed"].as_array().map(Vec::len)), (Some(1), Some(0)));
        assert!(v["record"].is_null());
        let limits = v["limits"].to_string();
        assert!(limits.contains("no performance store"), "{limits}");
    }

    #[test]
    fn a_stream_that_cant_open_leaves_nothing_on() {
        let device = "SIGNPOSTS-REFUSED";
        let e = start(device, Filters::default(), "native", clocks(0.0), Err(String::new()), || Err("no log".into())).expect_err("refused");
        assert_eq!(e, "no log");
        assert_eq!(status(device)["on"], json!(false));
    }

    #[test]
    fn long_lines_are_cut_and_counted() {
        let long = format!("{}\nshort\nlast", "x".repeat(MAX_LINE + 10));
        let mut r = BufReader::with_capacity(1024, long.as_bytes());
        let mut buf = Vec::new();
        assert_eq!(read_line(&mut r, &mut buf).expect("read"), Some(true));
        assert_eq!(buf.len(), MAX_LINE);
        assert_eq!(read_line(&mut r, &mut buf).expect("read"), Some(false));
        assert_eq!(buf, b"short\n");
        assert_eq!(read_line(&mut r, &mut buf).expect("read"), Some(false));
        assert_eq!(buf, b"last");
        assert_eq!(read_line(&mut r, &mut buf).expect("read"), None);
    }
}
