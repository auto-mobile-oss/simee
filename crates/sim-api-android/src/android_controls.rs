//! The emulator console's hardware controls as typed methods (#160), through
//! `sim_android::controls`: `battery` (`power`), `cellular` (`gsm signal|voice|data|status`),
//! `phone_call` (`gsm call|accept|busy|hold|cancel|list`), `sms` (`sms send`), `sensor`
//! (`sensor set|get|status`) and `shake` (the accelerometer swung and put back); and `memory`
//! (#776, emu's `memory`: host RSS, guest free memory, the balloon's size and target); and
//! `motion_trace` (#191: the motion sensors recorded over time, or a trace replayed through them and
//! the sensors put back, as a shake does). Each reads its
//! parameters before the console is used and answers with what the console reads back, so a
//! caller sees the state it left, not the one it asked for.
//!
//! `biometric` (the fingerprint sensor, `android_notify.rs`) and `network_shape` (the console's
//! `network speed|delay|loss`, airplane mode, `android_net.rs`) are the issue's other two.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::controls::{
    Battery, BatteryChange, BatteryHealth, BatteryStatus, Call, CallAction, Cellular, CellularChange, Registration, Shake, SmsSent,
};
use sim_android::{Android, Device};

use crate::params::{need_str, opt_bool, str_param};

/// The methods this module answers.
pub const METHODS: &[&str] = &["battery", "cellular", "phone_call", "sms", "sensor", "shake", "motion_trace", "memory"];

/// Answers one of [`METHODS`] for the device `d` (`android` is adb's, which `memory` may use to
/// load the balloon's driver).
pub fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "battery" => d.battery(&battery_change(p)?).map(|b| battery_json(&b)),
        "cellular" => {
            let change = cellular_change(p)?;
            d.cellular(&change).map(|c| cellular_json(&c, change.rssi))
        }
        "phone_call" => {
            let action = match str_param(p, "action").unwrap_or("list") {
                "list" if p.get("number").is_some_and(|n| !n.is_null()) => {
                    return Err("`phone_call` `list` takes no `number`".into());
                }
                "list" => None,
                a => Some((CallAction::parse(a)?, need_str(p, "number")?)),
            };
            d.phone_call(action).map(|calls| Value::Array(calls.iter().map(call_json).collect()))
        }
        "sms" => d.sms(android, need_str(p, "from")?, need_str(p, "text")?).map(|s| sms_json(&s)),
        "sensor" if opt_bool(p, "reset")? == Some(true) => {
            if values(p)?.is_some() {
                return Err("`sensor` takes `values` or `reset`, not both".into());
            }
            let name = str_param(p, "name").ok_or("give the `name` of the sensor to reset")?;
            // An unknown name has no value: `Device::sensor` refuses it with the names there are.
            d.sensor(name, sim_android::controls::sensor_default(name)).map(|values| json!({"name": name, "values": values}))
        }
        "sensor" => match (str_param(p, "name"), values(p)?) {
            (None, None) => d.sensors().map(|names| json!({"sensors": names})),
            (None, Some(_)) => Err("give the sensor's `name` to set its `values`".into()),
            (Some(name), v) => d.sensor(name, v.as_deref()).map(|values| json!({"name": name, "values": values})),
        },
        "memory" => d.memory(android, target_mib(p)?).map(|r| memory_json(&r)),
        "motion_trace" => motion_trace(d, p),
        _ => {
            // iOS's shake has two paths; Android's is the console's alone (#2486).
            crate::backend::refuse_on_bypass("shake", p, "on Android")?;
            // The same answer as iOS's: the console is Android's one path (#4207).
            d.shake(&shake_options(p)?, &crate::call_canceled).map(|()| json!({"backend_used": "native"}))
        }
    }
}

/// The sensors `motion_trace` records without `sensors`, as emu's and stock's consoles name them;
/// the ones the device lists are recorded.
const MOTION_SENSORS: &[&str] = &["acceleration", "gyroscope", "magnetic", "magnetic-field"];
/// The longest trace recorded or replayed, as a shake's.
const TRACE_MAX: Duration = Duration::from_secs(60);
/// `motion_trace record`'s duration and interval without them, and the interval's bounds.
const TRACE_DURATION: Duration = Duration::from_secs(5);
const TRACE_INTERVAL_MS: (u64, u64, u64) = (10, 20, 1000);
/// The most rows a trace may hold (60 s of three sensors changing every millisecond, and more).
const TRACE_ROWS: usize = 200_000;
/// A replay sleeps at most this long before asking whether it was canceled.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// One row of a motion trace: `sensor` reads `values` from `t_ms` on.
#[derive(Clone, Debug, PartialEq)]
pub struct TraceRow {
    pub t_ms: u64,
    pub sensor: String,
    pub values: Vec<f64>,
}

fn row_json(r: &TraceRow) -> Value {
    json!({"t_ms": r.t_ms, "sensor": r.sensor, "values": r.values})
}

/// `motion_trace`: `record` or `replay` (the parameters are read before the console is reached).
fn motion_trace(d: &Device, p: &Value) -> Result<Value, String> {
    let port = |d: &Device| -> Result<u16, String> {
        d.running.as_ref().map(|r| r.console_port).ok_or_else(|| format!("{} isn't running; boot it first", d.info.name))
    };
    match need_str(p, "action")? {
        "record" => {
            let (sensors, duration, interval) = record_options(p)?;
            let mut session = sim_android::console::Session::open(port(d)?)?;
            let sensors = match sensors {
                Some(s) => s,
                None => {
                    let listed = sim_android::controls::parse_sensor_status(&session.command("sensor status")?);
                    let motion: Vec<String> = listed.into_iter().filter(|s| MOTION_SENSORS.contains(&s.as_str())).collect();
                    if motion.is_empty() {
                        return Err("the device lists no motion sensors (acceleration, gyroscope, magnetic) to record".into());
                    }
                    motion
                }
            };
            let rows = record(&mut session, &sensors, duration, interval)?;
            Ok(json!({
                "sensors": sensors,
                "interval_ms": interval.as_millis() as u64,
                "duration_ms": duration.as_millis() as u64,
                "samples": rows.iter().map(row_json).collect::<Vec<_>>(),
            }))
        }
        "replay" => {
            let rows = replay_rows(p)?;
            let hold_last = opt_bool(p, "hold_last")?.unwrap_or(false);
            let session = sim_android::console::Session::open(port(d)?)?;
            replay(session, port(d)?, &rows, hold_last)
        }
        other => Err(format!("unknown motion_trace action `{other}` (record, replay)")),
    }
}

/// `record`'s sensors (`None`: the motion sensors the device lists), duration and interval.
pub fn record_options(p: &Value) -> Result<(Option<Vec<String>>, Duration, Duration), String> {
    for k in ["trace", "csv", "hold_last"] {
        if p.get(k).is_some_and(|v| !v.is_null()) {
            return Err(format!("`record` takes no `{k}`; it goes with `replay`"));
        }
    }
    let sensors = match p.get("sensors") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let list = v.as_array().ok_or("`sensors` must be an array of sensor names")?;
            let names = list
                .iter()
                .map(|s| {
                    let name = s.as_str().ok_or_else(|| format!("sensor name {s} isn't a string"))?;
                    sim_android::controls::sensor_values(name)
                        .map(|_| name.to_owned())
                        .ok_or_else(|| format!("unknown sensor `{name}` ({})", sim_core::goldfish::SENSORS.join(", ")))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if names.is_empty() {
                return Err("`sensors` is empty: name at least one, or leave it out for the motion sensors".into());
            }
            Some(names)
        }
    };
    let duration = match p.get("duration_ms") {
        None | Some(Value::Null) => TRACE_DURATION,
        Some(v) => Duration::from_millis(v.as_u64().filter(|ms| *ms > 0).ok_or("duration_ms must be a whole number above 0")?),
    };
    if duration > TRACE_MAX {
        return Err(format!("a motion trace lasts at most {} s ({} ms)", TRACE_MAX.as_secs(), TRACE_MAX.as_millis()));
    }
    let (lo, default, hi) = TRACE_INTERVAL_MS;
    let interval = match p.get("interval_ms") {
        None | Some(Value::Null) => default,
        Some(v) => {
            v.as_u64().filter(|ms| (lo..=hi).contains(ms)).ok_or_else(|| format!("interval_ms must be a whole number from {lo} to {hi}"))?
        }
    };
    Ok((sensors, duration, Duration::from_millis(interval)))
}

/// Reads `sensors` every `interval` for `duration` over `session`: a row for each sensor's first
/// reading and each change, stamped with when it was read.
fn record(
    session: &mut sim_android::console::Session,
    sensors: &[String],
    duration: Duration,
    interval: Duration,
) -> Result<Vec<TraceRow>, String> {
    let started = Instant::now();
    let mut last: Vec<Option<Vec<f64>>> = vec![None; sensors.len()];
    let mut rows = Vec::new();
    for tick in 0u32.. {
        let at = interval * tick;
        if at > duration {
            break;
        }
        while let Some(left) = at.checked_sub(started.elapsed()).filter(|l| !l.is_zero()) {
            if crate::call_canceled() {
                return Err("canceled: motion_trace was canceled".into());
            }
            std::thread::sleep(left.min(CANCEL_POLL));
        }
        if crate::call_canceled() {
            return Err("canceled: motion_trace was canceled".into());
        }
        for (i, name) in sensors.iter().enumerate() {
            let t_ms = started.elapsed().as_millis() as u64;
            let values = sim_android::controls::parse_sensor(name, &session.command(&format!("sensor get {name}"))?)?;
            if last[i].as_ref() != Some(&values) {
                rows.push(TraceRow { t_ms, sensor: name.clone(), values: values.clone() });
                last[i] = Some(values);
            }
        }
    }
    Ok(rows)
}

/// `replay`'s rows from `trace` or `csv`, each checked as the console would set it, in time order.
pub fn replay_rows(p: &Value) -> Result<Vec<TraceRow>, String> {
    for k in ["sensors", "duration_ms", "interval_ms"] {
        if p.get(k).is_some_and(|v| !v.is_null()) {
            return Err(format!("`replay` takes no `{k}`: the trace says which sensors and when"));
        }
    }
    let given = |k: &str| p.get(k).is_some_and(|v| !v.is_null());
    let mut rows = match (given("trace"), given("csv")) {
        (true, true) => return Err("give `trace` or `csv`, not both".into()),
        (false, false) => return Err("`replay` needs a `trace` (record's result) or a `csv`".into()),
        (true, false) => trace_json_rows(&match &p["trace"] {
            Value::String(s) if s.trim_start().starts_with(['{', '[']) => {
                serde_json::from_str(s).map_err(|e| format!("`trace` isn't JSON: {e}"))?
            }
            Value::String(path) => {
                let text = sim_api_base::text_file::read_file(path, "trace")?;
                serde_json::from_str(&text).map_err(|e| format!("{path} isn't JSON: {e}"))?
            }
            v => v.clone(),
        })?,
        (false, true) => {
            let csv = p["csv"].as_str().ok_or("`csv` must be the rows' text or a path to them")?;
            let text = if csv.contains(['\n', ',']) { csv.to_owned() } else { sim_api_base::text_file::read_file(csv, "csv")? };
            csv_rows(&text)?
        }
    };
    if rows.is_empty() {
        return Err("the trace has no samples".into());
    }
    if rows.len() > TRACE_ROWS {
        return Err(format!("the trace has {} samples, over the {TRACE_ROWS} a replay takes", rows.len()));
    }
    for r in &rows {
        sim_android::controls::sensor_set_command(&r.sensor, &r.values).map_err(|e| format!("the sample at {} ms: {e}", r.t_ms))?;
        if r.t_ms > TRACE_MAX.as_millis() as u64 {
            return Err(format!("a sample at {} ms is past the {} s a replay lasts at most", r.t_ms, TRACE_MAX.as_secs()));
        }
    }
    rows.sort_by_key(|r| r.t_ms);
    Ok(rows)
}

/// A trace as JSON: record's result (`{samples}`) or its samples alone.
fn trace_json_rows(v: &Value) -> Result<Vec<TraceRow>, String> {
    let samples = match v {
        Value::Object(o) => o.get("samples").ok_or("`trace` has no `samples`")?,
        other => other,
    };
    let list = samples.as_array().ok_or("a trace's `samples` must be an array of {t_ms, sensor, values}")?;
    list.iter()
        .enumerate()
        .map(|(i, s)| {
            let t_ms = s["t_ms"].as_u64().ok_or_else(|| format!("sample {i}'s t_ms must be a whole number of ms"))?;
            let sensor = s["sensor"].as_str().ok_or_else(|| format!("sample {i} has no `sensor` name"))?.to_owned();
            let values = s["values"]
                .as_array()
                .ok_or_else(|| format!("sample {i}'s `values` must be an array of numbers"))?
                .iter()
                .map(|v| v.as_f64().ok_or_else(|| format!("sample {i}'s value {v} isn't a number")))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(TraceRow { t_ms, sensor, values })
        })
        .collect()
}

/// Rows of `t_ms,sensor,v1[,v2,...]`; blank lines, `#` comments and a `t_ms,...` header skipped.
pub fn csv_rows(text: &str) -> Result<Vec<TraceRow>, String> {
    text.lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim()))
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#') && !l.starts_with("t_ms"))
        .map(|(n, l)| {
            let fields: Vec<&str> = l.split(',').map(str::trim).collect();
            let [t, sensor, values @ ..] = fields.as_slice() else {
                return Err(format!("csv line {n} isn't t_ms,sensor,values: `{l}`"));
            };
            if values.is_empty() {
                return Err(format!("csv line {n} has no values: `{l}`"));
            }
            let t_ms = t.parse::<u64>().map_err(|_| format!("csv line {n}: t_ms `{t}` isn't a whole number of ms"))?;
            let values = values
                .iter()
                .map(|v| v.parse::<f64>().map_err(|_| format!("csv line {n}: value `{v}` isn't a number")))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(TraceRow { t_ms, sensor: (*sensor).to_owned(), values })
        })
        .collect()
}

/// Sets `rows` at their times over `session`, then puts every sensor they name back to what it
/// read first (unless `hold_last`), over a fresh connection to `port` when the session failed: as
/// a shake does, whatever happened.
fn replay(mut session: sim_android::console::Session, port: u16, rows: &[TraceRow], hold_last: bool) -> Result<Value, String> {
    use sim_android::controls::{parse_sensor, sensor_set_command};
    let mut sensors: Vec<String> = Vec::new();
    for r in rows {
        if !sensors.contains(&r.sensor) {
            sensors.push(r.sensor.clone());
        }
    }
    let mut restore = Vec::new();
    for name in &sensors {
        let before = parse_sensor(name, &session.command(&format!("sensor get {name}"))?)?;
        restore.push(sensor_set_command(name, &before)?);
    }
    let started = Instant::now();
    let mut result = Ok(());
    'rows: for r in rows {
        let at = Duration::from_millis(r.t_ms);
        loop {
            if crate::call_canceled() {
                result = Err("canceled: motion_trace was canceled".to_owned());
                break 'rows;
            }
            match at.checked_sub(started.elapsed()).filter(|l| !l.is_zero()) {
                Some(left) => std::thread::sleep(left.min(CANCEL_POLL)),
                None => break,
            }
        }
        if let Err(e) = sensor_set_command(&r.sensor, &r.values).and_then(|c| session.command(&c)) {
            result = Err(format!("setting {} at {} ms failed: {e}", r.sensor, r.t_ms));
            break;
        }
    }
    let restored = if hold_last {
        Ok(())
    } else {
        let mut back = restore.iter().try_for_each(|c| session.command(c).map(drop));
        if back.is_err() {
            drop(session);
            back = sim_android::console::send(port, &restore).map(drop);
        }
        back
    };
    match (result, restored) {
        (Ok(()), Ok(())) => Ok(json!({
            "samples": rows.len(),
            "sensors": sensors,
            "duration_ms": rows.last().map_or(0, |r| r.t_ms),
            "restored": !hold_last,
        })),
        (Ok(()), Err(e)) => Err(format!("the trace played, but putting the sensors back failed: {e}")),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(r)) => Err(format!("{e}; and putting the sensors back failed: {r}")),
    }
}

/// `memory`'s `target_mib`, checked before the console is reached.
fn target_mib(p: &Value) -> Result<Option<u64>, String> {
    match p.get("target_mib") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let mib = v.as_u64().ok_or("target_mib must be a whole number of MiB (0 lets the balloon go)")?;
            emu_proto::memory::target_pages(mib)?;
            Ok(Some(mib))
        }
    }
}

pub fn memory_json(r: &emu_proto::memory::Report) -> Value {
    json!({
        "host_rss_bytes": r.host_rss_bytes,
        "guest_ram_resident_bytes": r.guest_ram_resident_bytes,
        "balloon": r.balloon.name(),
        "reporting": r.reporting,
        "balloon_bytes": r.balloon_bytes,
        "target_bytes": r.target_bytes,
        "reported_bytes": r.reported_bytes,
        "released_bytes": r.released_bytes,
        "guest": {
            "total_bytes": r.guest_total_bytes,
            "free_bytes": r.guest_free_bytes,
            "available_bytes": r.guest_available_bytes,
            "caches_bytes": r.guest_caches_bytes,
        },
    })
}

/// `shake`'s duration and intensity (by default [`Shake::DEFAULT`]'s), checked before the console
/// is reached.
pub fn shake_options(p: &Value) -> Result<Shake, String> {
    let mut shake = Shake::DEFAULT;
    if let Some(ms) = p.get("duration_ms").filter(|v| !v.is_null()) {
        shake.duration = std::time::Duration::from_millis(ms.as_u64().ok_or("duration_ms must be a whole number")?);
    }
    if let Some(i) = p.get("intensity").filter(|v| !v.is_null()) {
        shake.intensity = i.as_f64().ok_or("intensity must be a number (m/s²)")?;
    }
    shake.plan([0.0; 3])?;
    Ok(shake)
}

/// `battery`'s parameters: `charging` is the cable (AC and status together); `ac` and `status`
/// set one each, so they don't go with it.
fn battery_change(p: &Value) -> Result<BatteryChange, String> {
    let mut change = match opt_bool(p, "charging")? {
        Some(on) => {
            if let Some(k) = ["ac", "status"].into_iter().find(|k| p.get(*k).is_some_and(|v| !v.is_null())) {
                return Err(format!("`charging` sets both AC and status; give `charging` or `{k}`, not both"));
            }
            BatteryChange::charging(on)
        }
        None => BatteryChange {
            ac: opt_bool(p, "ac")?,
            status: str_param(p, "status").map(BatteryStatus::parse).transpose()?,
            ..Default::default()
        },
    };
    change.health = str_param(p, "health").map(BatteryHealth::parse).transpose()?;
    change.present = opt_bool(p, "present")?;
    change.level = match p.get("level") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().filter(|n| *n <= 100).ok_or("level must be a whole percent, 0 to 100")? as u32),
    };
    for k in ["status", "health"] {
        if let Some(v) = p.get(k).filter(|v| !v.is_null() && !v.is_string()) {
            return Err(format!("`{k}` must be a string, not {v}"));
        }
    }
    Ok(change)
}

/// `sms`'s result: `messages_started`, `messages_note` only when Messages, turned back on, wasn't
/// made the SMS app, and `messages_unchecked` only when Messages' state couldn't be read.
fn sms_json(s: &SmsSent) -> Value {
    let mut v = json!({"messages_started": s.messages_started});
    if let Some(note) = &s.messages_note {
        v["messages_note"] = json!(note);
    }
    if let Some(why) = &s.messages_unchecked {
        v["messages_unchecked"] = json!(why);
    }
    v
}

fn battery_json(b: &Battery) -> Value {
    json!({"level": b.level, "ac": b.ac, "status": b.status.name(), "health": b.health.name(), "present": b.present})
}

fn cellular_change(p: &Value) -> Result<CellularChange, String> {
    let state = |k: &str| match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Registration::parse(s).map(Some),
        Some(other) => Err(format!("`{k}` must be a registration state (a string), not {other}")),
    };
    let rssi = match p.get("rssi") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().filter(|n| *n <= 31).ok_or("rssi must be a whole number, 0 (no signal) to 31 (full)")? as u8),
    };
    Ok(CellularChange { rssi, voice: state("voice")?, data: state("data")? })
}

/// `rssi`: the signal this call set. The console sets it and can't read it back.
fn cellular_json(c: &Cellular, rssi: Option<u8>) -> Value {
    let mut out = json!({"voice": c.voice.map(Registration::name), "data": c.data.map(Registration::name)});
    if let Some(rssi) = rssi {
        out["rssi"] = json!(rssi);
    }
    out
}

fn call_json(c: &Call) -> Value {
    json!({"direction": c.direction, "number": c.number, "state": c.state})
}

/// `sensor`'s `values`: an array of numbers, or `None` to only read.
fn values(p: &Value) -> Result<Option<Vec<f64>>, String> {
    match p.get("values") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => {
            a.iter().map(|v| v.as_f64().ok_or_else(|| format!("sensor value {v} isn't a number"))).collect::<Result<_, _>>().map(Some)
        }
        Some(Value::Number(n)) => Ok(n.as_f64().map(|v| vec![v])),
        Some(other) => Err(format!("`values` must be an array of numbers, not {other}")),
    }
}
