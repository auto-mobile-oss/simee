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
pub(crate) const METHODS: &[&str] = &["battery", "cellular", "phone_call", "sms", "sensor", "shake", "motion_trace", "memory"];

/// Answers one of [`METHODS`] for the device `d` (`android` is adb's, which `memory` may use to
/// load the balloon's driver).
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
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
pub(crate) struct TraceRow {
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
pub(crate) fn record_options(p: &Value) -> Result<(Option<Vec<String>>, Duration, Duration), String> {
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
pub(crate) fn replay_rows(p: &Value) -> Result<Vec<TraceRow>, String> {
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
                let text = crate::route::read_file(path, "trace")?;
                serde_json::from_str(&text).map_err(|e| format!("{path} isn't JSON: {e}"))?
            }
            v => v.clone(),
        })?,
        (false, true) => {
            let csv = p["csv"].as_str().ok_or("`csv` must be the rows' text or a path to them")?;
            let text = if csv.contains(['\n', ',']) { csv.to_owned() } else { crate::route::read_file(csv, "csv")? };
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
pub(crate) fn csv_rows(text: &str) -> Result<Vec<TraceRow>, String> {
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

pub(crate) fn memory_json(r: &emu_proto::memory::Report) -> Value {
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
pub(crate) fn shake_options(p: &Value) -> Result<Shake, String> {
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

/// Run against `sim_android::testing`'s fake emulator, which is unix only.
#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;
    use sim_android::Android;
    use sim_android::testing::{FakeEmulator, fake_emulator};

    use super::*;
    use crate::{Session, call_method as call};

    struct Fixture {
        s: Session,
        root: sim_core::scratch::Scratch,
        emulator: FakeEmulator,
    }

    /// A session over a running AVD `phone` whose emulator is the fake.
    fn fixture(tag: &str) -> Fixture {
        fixture_with(tag, fake_emulator)
    }

    /// [`fixture`] with the emulator `emulator` makes.
    fn fixture_with(tag: &str, emulator: fn(&Android, &str) -> FakeEmulator) -> Fixture {
        let dir = sim_core::scratch::Scratch::short(&format!("sa-acontrols-{tag}"));
        let image = dir.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
        android.running_dir = Some(dir.join("running"));
        android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let emulator = emulator(&android, "phone");
        Fixture { s: Session::with_android(android), root: dir, emulator }
    }

    fn run(f: &mut Fixture, method: &str, p: Value) -> Result<Value, String> {
        let mut p = p;
        p["device"] = json!("phone");
        p["platform"] = json!("android");
        call(&mut f.s, method, &p)
    }

    fn console(f: &Fixture) -> Vec<String> {
        std::mem::take(&mut *f.emulator.console.lock().expect("console"))
    }

    #[test]
    fn help_lists_the_controls_for_android_only() {
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        for method in METHODS {
            let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == *method)).expect(method);
            // iOS shakes too, through UIKit's notification (#2486).
            let platforms = if *method == "shake" { json!(["android", "ios"]) } else { json!(["android"]) };
            assert_eq!(row["platforms"], platforms, "{method}");
        }
    }

    #[test]
    fn battery_sets_level_and_charging_and_reads_it_back() {
        let mut f = fixture("battery");
        let read = run(&mut f, "battery", json!({})).expect("read");
        assert_eq!(read, json!({"level": 50, "ac": true, "status": "charging", "health": "good", "present": true}));
        assert_eq!(console(&f), ["power display"]);
        let out = run(&mut f, "battery", json!({"level": 15, "charging": false})).expect("set");
        assert_eq!(out, json!({"level": 15, "ac": false, "status": "discharging", "health": "good", "present": true}));
        assert_eq!(console(&f), ["power ac off", "power status discharging", "power capacity 15", "power display"]);
        let out = run(&mut f, "battery", json!({"status": "full", "health": "cold", "present": false})).expect("each");
        assert_eq!(out["status"], "full");
        assert_eq!(console(&f), ["power status full", "power health cold", "power present false", "power display"]);
    }

    #[test]
    fn battery_refuses_bad_parameters_before_the_console() {
        let mut f = fixture("batteryparams");
        for (p, says) in [
            (json!({"level": 101}), "level must be a whole percent, 0 to 100"),
            (json!({"level": -1}), "level must be a whole percent, 0 to 100"),
            (json!({"level": "50"}), "`level` must be a whole number"),
            (json!({"charging": true, "ac": false}), "give `charging` or `ac`, not both"),
            (json!({"charging": true, "status": "full"}), "give `charging` or `status`, not both"),
            (json!({"charging": "yes"}), "`charging` must be true or false"),
            (json!({"status": "empty"}), "unknown battery status `empty`"),
            (json!({"status": 3}), "`status` must be a string"),
            (json!({"health": "fine"}), "unknown battery health `fine`"),
        ] {
            let err = run(&mut f, "battery", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(console(&f).is_empty());
    }

    #[test]
    fn cellular_sets_signal_and_registration() {
        let mut f = fixture("cellular");
        assert_eq!(run(&mut f, "cellular", json!({})).expect("read"), json!({"voice": "home", "data": "home"}));
        let out = run(&mut f, "cellular", json!({"rssi": 4, "voice": "roaming", "data": "unregistered"})).expect("set");
        assert_eq!(out, json!({"voice": "roaming", "data": "unregistered", "rssi": 4}));
        assert_eq!(console(&f), ["gsm status", "gsm voice roaming", "gsm data unregistered", "gsm signal 4", "gsm status"]);
        for (p, says) in [
            (json!({"rssi": 32}), "rssi must be a whole number, 0 (no signal) to 31"),
            (json!({"rssi": 2.5}), "`rssi` must be a whole number"),
            (json!({"data": "gone"}), "unknown registration `gone`"),
            (json!({"voice": true}), "`voice` must be a string"),
        ] {
            let err = run(&mut f, "cellular", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(console(&f).is_empty());
    }

    #[test]
    fn memory_reads_the_host_and_guest_and_sizes_the_balloon() {
        use sim_android::testing::{FAKE_GUEST_TOTAL, FAKE_HOST_RSS};
        let mut f = fixture("memory");
        let read = run(&mut f, "memory", json!({})).expect("read");
        assert_eq!(read["host_rss_bytes"], json!(FAKE_HOST_RSS));
        assert_eq!(read["guest_ram_resident_bytes"], json!(sim_android::testing::FAKE_GUEST_RESIDENT));
        assert_eq!((read["balloon"].clone(), read["reporting"].clone()), (json!("active"), json!(true)));
        assert_eq!((read["balloon_bytes"].clone(), read["target_bytes"].clone()), (json!(0), json!(0)));
        assert_eq!(read["guest"]["total_bytes"], json!(FAKE_GUEST_TOTAL));
        assert_eq!(read["guest"]["free_bytes"], json!(1u64 << 30));
        let sized = run(&mut f, "memory", json!({"target_mib": 512})).expect("target");
        assert_eq!((sized["target_bytes"].clone(), sized["balloon_bytes"].clone()), (json!(512u64 << 20), json!(512u64 << 20)));
        assert_eq!(sized["guest"]["free_bytes"], json!(512u64 << 20), "what the balloon holds is no longer free");
        assert_eq!(sized["host_rss_bytes"], json!(FAKE_HOST_RSS - (512 << 20)));
        assert_eq!(run(&mut f, "memory", json!({"target_mib": 0})).expect("let go")["target_bytes"], json!(0));
        assert_eq!(console(&f), ["memory", "memory target 512", "memory target 0"]);
        let all = run(&mut f, "memory", json!({"target_mib": 2048})).expect_err("all of it");
        assert!(all.contains("give at most 1792 MiB"), "{all}");
        console(&f);
        for (p, says) in [
            (json!({"target_mib": -1}), "target_mib must be a whole number of MiB"),
            (json!({"target_mib": 1.5}), "`target_mib` must be a whole number"),
            (json!({"target_mib": "256"}), "`target_mib` must be a whole number"),
            (json!({"target_mib": 17_000_000}), "past the 16 TiB"),
        ] {
            let err = run(&mut f, "memory", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(console(&f).is_empty(), "refused before the console");
    }

    #[test]
    fn memory_needs_an_emu_that_reports_it() {
        let mut f = fixture_with("memoryold", sim_android::testing::fake_old_emulator);
        let err = run(&mut f, "memory", json!({})).expect_err("old emu");
        assert!(err.contains("predates the memory report"), "{err}");
    }

    #[test]
    fn phone_call_rings_answers_and_hangs_up() {
        let mut f = fixture("call");
        assert_eq!(run(&mut f, "phone_call", json!({})).expect("list"), json!([]));
        let ringing = run(&mut f, "phone_call", json!({"action": "incoming", "number": "+15551234567"})).expect("ring");
        assert_eq!(ringing, json!([{"direction": "inbound", "number": "+15551234567", "state": "incoming"}]));
        let held = run(&mut f, "phone_call", json!({"action": "hold", "number": "+15551234567"})).expect("hold");
        assert_eq!(held[0]["state"], "held");
        assert_eq!(run(&mut f, "phone_call", json!({"action": "cancel", "number": "+15551234567"})).expect("cancel"), json!([]));
        assert_eq!(
            console(&f),
            ["gsm list", "gsm call +15551234567", "gsm list", "gsm hold +15551234567", "gsm list", "gsm cancel +15551234567", "gsm list"]
        );
        let err = run(&mut f, "phone_call", json!({"action": "accept", "number": "123"})).expect_err("no call");
        assert!(err.contains("no current call to/from number '123'"), "{err}");
        console(&f);
        for (p, says) in [
            (json!({"action": "incoming"}), "missing string parameter `number`"),
            (json!({"action": "incoming", "number": "555-1234"}), "bad phone number `555-1234`"),
            (json!({"action": "dial", "number": "1"}), "unknown call action `dial`"),
            (json!({"action": "list", "number": "1"}), "`list` takes no `number`"),
        ] {
            let err = run(&mut f, "phone_call", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(console(&f).is_empty());
    }

    #[test]
    fn sms_delivers_one_line() {
        let mut f = fixture("sms");
        // No adb here: the SMS still goes, and the result says Messages' state wasn't read.
        let sent = run(&mut f, "sms", json!({"from": "+15551234567", "text": "Your code is 1234"})).expect("sent");
        assert_eq!(sent["messages_started"], json!(false));
        assert!(sent["messages_unchecked"].as_str().is_some_and(|w| w.contains("adb")), "{sent}");
        assert_eq!(console(&f), ["sms send +15551234567 Your code is 1234"]);
        for (p, says) in [
            (json!({"text": "hi"}), "missing string parameter `from`"),
            (json!({"from": "1"}), "missing string parameter `text`"),
            (json!({"from": "a b", "text": "hi"}), "bad SMS sender `a b`"),
            (json!({"from": "1", "text": "a\nb"}), "line break"),
        ] {
            let err = run(&mut f, "sms", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(console(&f).is_empty());
    }

    /// A fixture with a fake adb beside its emulator.
    fn sms_fixture(name: &str) -> (Fixture, sim_android::testing::FakeAdb) {
        let f = fixture(name);
        let adb = sim_android::testing::fake_adb(&Android::new(emu_avd::Env {
            sdk_root: Some(f.root.join("sdk")),
            avd_home: f.root.join("avd"),
        }));
        (f, adb)
    }

    fn sms_ok(f: &mut Fixture, text: &str) -> Value {
        run(f, "sms", json!({"from": "+15551234567", "text": text})).expect(text)
    }

    #[test]
    fn the_first_sms_to_a_golden_clone_turns_messages_back_on_once() {
        let (mut f, adb) = sms_fixture("smsgolden");
        adb.golden_messages_off();
        let first = sms_ok(&mut f, "Your code is 1234");
        assert_eq!(first, json!({"messages_started": true}));
        assert_eq!(console(&f), ["sms send +15551234567 Your code is 1234"]);
        // Messages is on, holds the SMS role nobody held, and the golden's marker is gone.
        assert_eq!(adb.read("disabled").as_deref(), Some(""));
        assert_eq!(adb.read("sms.role").as_deref().map(str::trim), Some(emu_avd::golden::MESSAGES));
        assert!(!adb.golden_marker());
        let calls = adb.calls();
        let on = calls.iter().position(|c| c.contains(emu_avd::golden::MESSAGES_OFF_MARKER)).expect("checked");
        let up = calls.iter().position(|c| c.contains("pidof com.google.android.apps.messaging")).expect("waited for it");
        assert!(on < up, "on before the SMS, the wait after: {calls:?}");
        // A second SMS finds no marker: it changes nothing and waits for nothing.
        let second = sms_ok(&mut f, "again");
        assert_eq!(second, json!({"messages_started": false}));
        assert_eq!(console(&f), ["sms send +15551234567 again"]);
        assert!(!adb.calls().iter().skip(calls.len()).any(|c| c.contains("pidof")), "no wait the second time");
    }

    #[test]
    fn sms_leaves_the_role_with_an_app_under_test_that_holds_it() {
        let (mut f, adb) = sms_fixture("smsheld");
        adb.golden_messages_off();
        // The developer made their app the SMS app before the first sms.
        adb.put("sms.role", b"com.example.sms\n");
        let sent = sms_ok(&mut f, "hi");
        assert_eq!(sent["messages_started"], json!(true), "{sent}");
        assert_eq!(adb.read("sms.role").as_deref(), Some("com.example.sms\n"), "the role stays");
        assert!(sent["messages_note"].as_str().is_some_and(|n| n.contains("com.example.sms")), "{sent}");
        assert!(!adb.golden_marker());
    }

    #[test]
    fn sms_leaves_a_device_without_the_golden_marker_untouched() {
        let (mut f, adb) = sms_fixture("smsnomarker");
        // Messages is off, but not by a golden: the user, a test or the app under test turned it off.
        let off = format!("package:{}\n", emu_avd::golden::MESSAGES);
        adb.put("disabled", off.as_bytes());
        adb.put("sms.role", b"com.example.sms\n");
        assert_eq!(sms_ok(&mut f, "hi"), json!({"messages_started": false}));
        assert_eq!(adb.read("disabled"), Some(off), "Messages stays off");
        assert_eq!(adb.read("sms.role").as_deref(), Some("com.example.sms\n"), "the role stays");
        assert_eq!(console(&f), ["sms send +15551234567 hi"]);
    }

    #[test]
    fn sms_on_api_28_has_no_role_to_give_and_says_so() {
        let (mut f, adb) = sms_fixture("sms28");
        adb.golden_messages_off();
        adb.put("sdk", b"28\n");
        let sent = sms_ok(&mut f, "hi");
        assert_eq!(sent["messages_started"], json!(true), "{sent}");
        assert!(sent["messages_note"].as_str().is_some_and(|n| n.contains("API 28")), "{sent}");
        assert!(sent.get("messages_unchecked").is_none(), "{sent}");
        assert_eq!(adb.read("disabled").as_deref(), Some(""), "Messages is on");
        assert_eq!(adb.read("sms.role"), None);
        assert!(!adb.golden_marker());
    }

    #[test]
    fn sensor_sets_reads_and_lists() {
        let mut f = fixture("sensor");
        assert_eq!(run(&mut f, "sensor", json!({})).expect("list"), json!({"sensors": ["acceleration", "light"]}));
        assert_eq!(run(&mut f, "sensor", json!({"name": "light"})).expect("get"), json!({"name": "light", "values": [400.0]}));
        let set = run(&mut f, "sensor", json!({"name": "acceleration", "values": [1, 2.5, 3]})).expect("set");
        assert_eq!(set, json!({"name": "acceleration", "values": [1.0, 2.5, 3.0]}));
        assert_eq!(console(&f), ["sensor status", "sensor get light", "sensor set acceleration 1:2.5:3", "sensor get acceleration"]);
        for (p, says) in [
            (json!({"values": [1]}), "give the sensor's `name`"),
            (json!({"reset": true}), "`name` of the sensor to reset"),
            (json!({"name": "smell", "reset": true}), "unknown sensor `smell`"),
            (json!({"name": "light", "values": [1], "reset": true}), "not both"),
            (json!({"name": "smell"}), "unknown sensor `smell`"),
            (json!({"name": "light", "values": [1, 2]}), "takes 1 value, not 2"),
            (json!({"name": "light", "values": ["a"]}), "`values` must be a list of numbers"),
            (json!({"name": "light", "values": "1"}), "`values` must be a list of numbers"),
        ] {
            let err = run(&mut f, "sensor", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(console(&f).is_empty());
        // #4750: back to what it read at boot, whatever it was set to.
        let reset = run(&mut f, "sensor", json!({"name": "acceleration", "reset": true})).expect("reset");
        assert_eq!(reset, json!({"name": "acceleration", "values": [0.0, 9.80665, 0.0]}));
        assert_eq!(console(&f), ["sensor set acceleration 0:9.80665:0", "sensor get acceleration"]);
    }

    #[test]
    fn shake_swings_the_accelerometer_and_puts_it_back() {
        let mut f = fixture("shake");
        run(&mut f, "sensor", json!({"name": "acceleration", "values": [0, 9.5, 1]})).expect("rest");
        console(&f);
        assert_eq!(run(&mut f, "shake", json!({"duration_ms": 200, "intensity": 20})), Ok(json!({"backend_used": "native"})));
        assert_eq!(
            console(&f),
            [
                "sensor get acceleration",
                "sensor set acceleration 20:9.5:1",
                "sensor set acceleration -20:9.5:1",
                "sensor set acceleration 20:9.5:1",
                "sensor set acceleration -20:9.5:1",
                "sensor set acceleration 0:9.5:1",
            ]
        );
        for (p, says) in [
            (json!({"intensity": 0}), "shake intensity 0 must be above 0"),
            (json!({"intensity": "hard"}), "`intensity` must be a number"),
            (json!({"duration_ms": 60001}), "at most 60 s"),
            (json!({"duration_ms": -1}), "duration_ms must be a whole number"),
            // `backend` is iOS's (#2486): Android's shake has one path.
            (json!({"backend": "native"}), "`shake` on Android has one path and takes no `backend`"),
        ] {
            let err = run(&mut f, "shake", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(console(&f).is_empty());
    }

    #[test]
    fn a_canceled_shake_puts_the_accelerometer_back_and_returns_promptly() {
        let mut f = fixture("shakecancel");
        run(&mut f, "sensor", json!({"name": "acceleration", "values": [0, 9.5, 1]})).expect("rest");
        console(&f);
        let asked = std::cell::Cell::new(0);
        let hooks = crate::CallHooks {
            canceled: Box::new(move || {
                asked.set(asked.get() + 1);
                asked.get() > 3
            }),
            progress: Box::new(|_| {}),
        };
        let started = std::time::Instant::now();
        let err =
            crate::with_call_hooks(hooks, || run(&mut f, "shake", json!({"duration_ms": 60000, "intensity": 20}))).expect_err("canceled");
        assert!(err.starts_with("canceled"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(
            console(&f),
            [
                "sensor get acceleration",
                "sensor set acceleration 20:9.5:1",
                "sensor set acceleration -20:9.5:1",
                "sensor set acceleration 20:9.5:1",
                "sensor set acceleration 0:9.5:1",
            ]
        );
    }

    #[test]
    fn motion_trace_records_the_motion_sensors_the_device_lists() {
        let mut f = fixture("tracerecord");
        let out = run(&mut f, "motion_trace", json!({"action": "record", "duration_ms": 100, "interval_ms": 20})).expect("record");
        assert_eq!(
            (out["sensors"].clone(), out["interval_ms"].clone(), out["duration_ms"].clone()),
            (json!(["acceleration"]), json!(20), json!(100))
        );
        // The accelerometer held still: one row, its first reading.
        let samples = out["samples"].as_array().expect("samples");
        assert_eq!(samples.len(), 1, "{samples:?}");
        assert_eq!((samples[0]["sensor"].clone(), samples[0]["values"].clone()), (json!("acceleration"), json!([0.0, 9.80665, 0.0])));
        let lines = console(&f);
        assert_eq!(lines[0], "sensor status");
        assert!(lines.len() >= 6 && lines[1..].iter().all(|l| l == "sensor get acceleration"), "{lines:?}");
        let named = run(&mut f, "motion_trace", json!({"action": "record", "sensors": ["light"], "duration_ms": 1})).expect("light");
        assert_eq!(named["samples"][0], json!({"t_ms": named["samples"][0]["t_ms"], "sensor": "light", "values": [400.0]}));
        assert!(!console(&f).contains(&"sensor status".to_owned()), "named sensors aren't listed first");
    }

    #[test]
    fn a_recorded_trace_replays_at_its_times_and_puts_the_sensors_back() {
        let mut f = fixture("tracereplay");
        let trace = json!({"samples": [
            {"t_ms": 60, "sensor": "acceleration", "values": [-20, 9.8, 0]},
            {"t_ms": 0, "sensor": "acceleration", "values": [20, 9.8, 0]},
            {"t_ms": 30, "sensor": "acceleration", "values": [0, 9.8, 5]},
        ]});
        let started = std::time::Instant::now();
        let out = run(&mut f, "motion_trace", json!({"action": "replay", "trace": trace})).expect("replay");
        assert!(started.elapsed() >= std::time::Duration::from_millis(60), "paced to the last sample");
        assert_eq!(out, json!({"samples": 3, "sensors": ["acceleration"], "duration_ms": 60, "restored": true}));
        assert_eq!(
            console(&f),
            [
                "sensor get acceleration",
                "sensor set acceleration 20:9.8:0",
                "sensor set acceleration 0:9.8:5",
                "sensor set acceleration -20:9.8:0",
                "sensor set acceleration 0:9.80665:0",
            ]
        );
        let csv = "t_ms,sensor,x,y,z\n# a tilt\n0, acceleration, 1, 2, 3\n10,acceleration,4,5,6\n";
        let out = run(&mut f, "motion_trace", json!({"action": "replay", "csv": csv, "hold_last": true})).expect("csv");
        assert_eq!(out["restored"], false);
        assert_eq!(console(&f), ["sensor get acceleration", "sensor set acceleration 1:2:3", "sensor set acceleration 4:5:6"]);
        // record's own samples, alone, replay too.
        let samples = json!([{"t_ms": 0, "sensor": "acceleration", "values": [0, 9.80665, 0]}]);
        assert_eq!(run(&mut f, "motion_trace", json!({"action": "replay", "trace": samples})).expect("samples")["samples"], 1);
    }

    #[test]
    fn motion_trace_refuses_bad_parameters_before_the_console() {
        let mut f = fixture("traceparams");
        let one = json!([{"t_ms": 0, "sensor": "acceleration", "values": [0, 0, 0]}]);
        for (p, says) in [
            (json!({}), "missing string parameter `action`"),
            (json!({"action": "play"}), "unknown motion_trace action `play`"),
            (json!({"action": "record", "duration_ms": 60001}), "at most 60 s"),
            (json!({"action": "record", "duration_ms": 0}), "above 0"),
            (json!({"action": "record", "interval_ms": 5}), "interval_ms must be a whole number from 10 to 1000"),
            (json!({"action": "record", "sensors": ["smell"]}), "unknown sensor `smell`"),
            (json!({"action": "record", "sensors": []}), "`sensors` is empty"),
            (json!({"action": "record", "sensors": "acceleration"}), "`sensors` must be a list"),
            (json!({"action": "record", "trace": one}), "`record` takes no `trace`"),
            (json!({"action": "replay"}), "needs a `trace`"),
            (json!({"action": "replay", "trace": one, "csv": "0,light,1"}), "not both"),
            (json!({"action": "replay", "trace": one, "duration_ms": 5}), "`replay` takes no `duration_ms`"),
            (json!({"action": "replay", "trace": []}), "no samples"),
            (json!({"action": "replay", "trace": {"rows": []}}), "has no `samples`"),
            (json!({"action": "replay", "trace": [{"t_ms": -1, "sensor": "light", "values": [1]}]}), "t_ms must be a whole number"),
            (json!({"action": "replay", "trace": [{"t_ms": 0, "sensor": "light", "values": [1, 2]}]}), "takes 1 value, not 2"),
            (json!({"action": "replay", "trace": [{"t_ms": 60001, "sensor": "light", "values": [1]}]}), "past the 60 s"),
            (json!({"action": "replay", "trace": "{nope"}), "`trace` isn't JSON"),
            (json!({"action": "replay", "trace": "/nonexistent/trace.json"}), "/nonexistent/trace.json"),
            (json!({"action": "replay", "csv": "0,light"}), "csv line 1 has no values"),
            (json!({"action": "replay", "csv": "soon,light,1\n"}), "t_ms `soon` isn't a whole number"),
            (json!({"action": "replay", "csv": "0,light,bright\n"}), "value `bright` isn't a number"),
            (json!({"action": "replay", "csv": "0,smell,1\n"}), "unknown sensor `smell`"),
        ] {
            let err = run(&mut f, "motion_trace", p.clone()).expect_err(&p.to_string());
            assert!(err.contains(says), "{p}: {err}");
        }
        assert!(console(&f).is_empty());
    }

    #[test]
    fn a_canceled_replay_puts_the_sensors_back() {
        let mut f = fixture("tracecancel");
        let trace = json!([{"t_ms": 0, "sensor": "acceleration", "values": [1, 2, 3]}, {"t_ms": 59000, "sensor": "acceleration", "values": [4, 5, 6]}]);
        let asked = std::cell::Cell::new(0);
        let hooks = crate::CallHooks {
            canceled: Box::new(move || {
                asked.set(asked.get() + 1);
                asked.get() > 2
            }),
            progress: Box::new(|_| {}),
        };
        let started = std::time::Instant::now();
        let err = crate::with_call_hooks(hooks, || run(&mut f, "motion_trace", json!({"action": "replay", "trace": trace})))
            .expect_err("canceled");
        assert!(err.starts_with("canceled"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(console(&f), ["sensor get acceleration", "sensor set acceleration 1:2:3", "sensor set acceleration 0:9.80665:0"]);
    }

    #[test]
    fn sms_refuses_a_text_that_would_cross_the_consoles_line() {
        let mut f = fixture("smscap");
        let text = format!("{}kill", "a".repeat(4084));
        let err = run(&mut f, "sms", json!({"from": "1", "text": text})).expect_err("long");
        assert!(err.contains("over the 1024"), "{err}");
        assert!(run(&mut f, "sms", json!({"from": "1", "text": "a\u{0}kill"})).is_err());
        assert!(console(&f).is_empty());
    }

    #[test]
    fn a_device_that_isnt_running_says_so() {
        let mut f = fixture("stopped");
        drop(std::fs::remove_dir_all(f.root.join("running")));
        for method in METHODS {
            let p = match *method {
                "sms" => json!({"from": "1", "text": "hi"}),
                "motion_trace" => json!({"action": "record"}),
                _ => json!({}),
            };
            let err = run(&mut f, method, p).expect_err(method);
            assert!(err.contains("isn't running") || err.contains("boot it first"), "{method}: {err}");
        }
    }
}
