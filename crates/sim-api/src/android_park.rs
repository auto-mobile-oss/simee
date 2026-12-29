//! `park` and `unpark` on Android (#2717): a settled emu device's guest clock frozen with the
//! console's `clock freeze` (simee's extension; every vCPU held at the gate, so the guest runs
//! nothing) and let run again with `clock resume`, its wall clock then stepped forward by the time
//! it stood still. The record and its arithmetic are `sim_core::park_emu`'s; the records live in
//! `<simee state>/parked/android/<avd>.json` beside the iOS ledgers, written under the file's lock,
//! so any simee process can unpark what another parked, and `crate::park::any_parked` sees them.
//!
//! While frozen, adb stays connected but every shell hangs: a method that reaches the device
//! unparks it first ([`ensure_unparked`]), unless its parameters alone refuse the call
//! (`crate::refuse_early`, #4541), which leaves it parked; only host-side reads (`info`,
//! `thumbnail`) leave it parked otherwise. The stock emulator has no `clock` command, and only
//! Hypervisor.framework binds the clock (KVM's is unbound, #2571): either refuses with emu's own
//! reason.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::device_system::ClockRequest;
use sim_core::park_emu::{self, ANDROID_DIR, MIN_STEP_MS, Record};
use sim_core::platform::Platform;

use crate::params::opt_bool;
use crate::park::{BOARD, Flight, Prior, ms};

/// How long `park` waits for a device to settle before it refuses one that isn't (iOS's).
const SETTLE_CHECK_S: u64 = 30;
/// `unpark`'s `ready_timeout_s` default, and the readiness wait of a method that unparks first.
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `park` waits for the balloon to reach `balloon_mib` before it freezes the guest (a
/// GiB took about 15 s on an idle API 36 phone, #2719).
const INFLATE_WAIT: Duration = Duration::from_secs(30);
/// One readiness probe's own limit: a guest still frozen never answers, so a probe gives up and
/// the next one tries, until the readiness deadline.
const PROBE_LIMIT: Duration = Duration::from_secs(2);

/// The Android park records: one directory, `<simee state>/parked/android`.
#[derive(Clone, Debug)]
pub(crate) struct Records {
    dir: PathBuf,
}

impl Records {
    pub(crate) fn at(dir: impl Into<PathBuf>) -> Records {
        Records { dir: dir.into() }
    }

    /// The records under simee's state directory.
    pub(crate) fn default_records() -> Result<Records, String> {
        crate::park::default_dir().map(|d| Records::at(d.join(ANDROID_DIR)))
    }

    fn file(avd: &str) -> Result<String, String> {
        park_emu::record_file(avd).ok_or_else(|| format!("`{avd}` is not an AVD name"))
    }

    /// Holds `avd`'s record for this caller: a park and an unpark of one device never interleave.
    fn lock(&self, avd: &str) -> Result<sim_android::StateLock, String> {
        sim_android::StateLock::take(&self.dir, &Records::file(avd)?)
    }

    /// `avd`'s record, `None` when it isn't parked. One that can't be parsed is an error: its guest
    /// may be frozen, so it is never dropped silently.
    pub(crate) fn read(&self, avd: &str) -> Result<Option<Record>, String> {
        let path = self.dir.join(Records::file(avd)?);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn write(&self, record: &Record) -> Result<(), String> {
        let text = serde_json::to_string(record).map_err(|e| e.to_string())?;
        sim_android::write_state_file(&self.dir, &Records::file(&record.avd)?, Some(&text))
    }

    fn remove(&self, avd: &str) -> Result<(), String> {
        sim_android::write_state_file(&self.dir, &Records::file(avd)?, None)
    }

    /// Whether any Android device has a record: one directory read.
    pub(crate) fn any(&self) -> bool {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return false };
        entries
            .flatten()
            .any(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).is_some_and(|a| park_emu::record_file(a).is_some()))
    }
}

/// Records `avd` as parked by an emu that has gone, which any unpark clears.
#[cfg(all(test, unix))]
pub(crate) fn record_in_test(avd: &str) {
    let record =
        Record { avd: avd.into(), pid: i32::MAX, since_s: 1, lead_ns: 0, wall_skew_ms: None, wall_skew_s: None, balloon_before_mib: None };
    let records = Records::default_records().expect("records");
    std::fs::create_dir_all(&records.dir).expect("the folder that a park's lock makes");
    records.write(&record).expect("recorded");
}

/// Whether any Android device is parked, by its record.
pub(crate) fn any_parked() -> bool {
    Records::default_records().is_ok_and(|r| r.any())
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The running emu's PID, or why the device can't park: it isn't running, or the stock emulator
/// runs it (no `clock` command).
fn emu_pid(d: &Device) -> Result<i32, String> {
    let r = d.running.as_ref().ok_or_else(|| format!("{} isn't booted: only a booted, settled device parks", d.info.name))?;
    if !r.simee {
        return Err(format!(
            "{} is running under the stock emulator ({}, PID {}); parking freezes the guest's clock, which needs simee's emu. \
             Shut it down and boot it with `simee boot {}`",
            d.info.name,
            r.serial(),
            r.pid,
            d.info.udid
        ));
    }
    Ok(r.pid)
}

/// One `clock` console command and the status it answers with.
fn clock(d: &Device, op: &str) -> Result<emu_proto::guest_time::Status, String> {
    park_emu::status_of(&d.console(&[format!("clock {op}")])?).map_err(|e| format!("{}: emu's `clock {op}` failed: {e}", d.info.name))
}

/// `park`'s `force` (default false).
pub(crate) fn park_options(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "force")?.unwrap_or(false))
}

/// `park`'s `balloon_mib` (#2719): what the balloon holds while the device is parked, in MiB.
pub(crate) fn park_balloon(p: &Value) -> Result<Option<u64>, String> {
    match p.get("balloon_mib") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let mib = v.as_u64().ok_or("balloon_mib must be a whole number of MiB: what the balloon holds while parked")?;
            emu_proto::memory::target_pages(mib).map_err(|e| format!("balloon_mib: {e}"))?;
            Ok(Some(mib))
        }
    }
}

/// Sizes `d`'s balloon to `mib` and waits up to [`INFLATE_WAIT`] for the guest to fill it, so the
/// freeze holds that memory given back. Returns the target it had before, in MiB, and the report
/// after. A device booted without the balloon is refused: it has nothing to inflate.
fn inflate(android: &Android, d: &Device, mib: u64) -> Result<(u64, emu_proto::memory::Report), String> {
    use emu_proto::memory::Balloon;
    let before = d.memory(android, None)?;
    if before.balloon == Balloon::None {
        return Err("it was booted without the balloon (boot it with balloon: true)".into());
    }
    let mut r = d.memory(android, Some(mib))?;
    let deadline = Instant::now() + INFLATE_WAIT;
    while r.balloon == Balloon::Active && r.balloon_bytes < r.target_bytes && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        r = d.memory(android, None)?;
    }
    Ok((before.target_bytes >> 20, r))
}

/// `unpark`'s `ready` (default true) and `ready_timeout_s` (default 30).
pub(crate) fn unpark_options(p: &Value) -> Result<(bool, Duration), String> {
    let timeout = match p.get("ready_timeout_s") {
        None | Some(Value::Null) => READY_TIMEOUT,
        Some(v) => Duration::from_secs(v.as_u64().ok_or_else(|| format!("ready_timeout_s must be whole seconds, not {v}"))?),
    };
    Ok((opt_bool(p, "ready")?.unwrap_or(true), timeout))
}

/// Whether the call in flight `f` is on the AVD `avd` of `android`'s home: the device it found, else
/// the one it names by its name, display name or adb serial, or as `booted` while this is the one
/// running device. A query that doesn't resolve (an iOS device's) names nothing here, nor does a
/// call that looks its devices up in another AVD home.
fn names(android: &Android, f: &Flight, avd: &str) -> bool {
    f.avd_home == android.avd_home()
        && f.is_on(Platform::Android, avd, |f| f.query == avd || android.device(&f.query).is_ok_and(|d| d.info.udid == avd))
}

/// `park`: refuses a device that isn't booted under simee's emu, or (without `force`) one that
/// doesn't settle within 30 s (`settle`), or one a call in this process is using (busy); then
/// freezes its guest's clock and records it. A device parked already is left as it is.
pub(crate) fn park(
    android: &Android,
    d: &Device,
    p: &Value,
    settle: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    park_in(&Records::default_records()?, android, d, p, settle)
}

pub(crate) fn park_in(
    records: &Records,
    android: &Android,
    d: &Device,
    p: &Value,
    settle: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let force = park_options(p)?;
    let balloon_mib = park_balloon(p)?;
    let pid = emu_pid(d)?;
    let avd = d.info.udid.clone();
    if already_parked(records, d, &avd, pid)? {
        return Ok(already_parked_answer(&avd));
    }
    let mut checked = None;
    if !force {
        let settled = settle(&json!({"timeout_s": SETTLE_CHECK_S})).map_err(|e| {
            format!(
                "{} isn't settled, so parking it would freeze work it is doing: {e} (park a settled spare, or pass force: true)",
                d.info.name
            )
        })?;
        checked = settled.get("settle_s").cloned();
    }
    let _parking = BOARD.begin_park(|f| names(android, f, &avd)).map_err(|e| format!("{} is {e}", d.info.name))?;
    let lock = records.lock(&avd).map_err(|e| format!("{} wasn't parked: another park or unpark holds it: {e}", d.info.name))?;
    // Another process may have parked it while this one settled: checked again under the lock.
    if already_parked(records, d, &avd, pid)? {
        return Ok(already_parked_answer(&avd));
    }
    // Inflated while it still runs (frozen, the guest can't fill the balloon) and under the lock: an
    // unpark gives the balloon its prior target back while it holds the lock, so a park that read
    // the target before then would record the last park's inflation as the target to restore, and
    // undo its own inflation with the unpark's (Tear's android-park, #4295).
    let inflated = match balloon_mib {
        Some(mib) => {
            Some(inflate(android, d, mib).map_err(|e| format!("{} wasn't parked: its balloon couldn't be inflated: {e}", d.info.name))?)
        }
        None => None,
    };
    // A park that fails after inflating gives the prior target back, best effort.
    let deflate = |why: String| -> String {
        if let Some((before, _)) = &inflated {
            let _ = d.memory(android, Some(*before));
        }
        why
    };
    // Read under the lock: an unpark holds it until it has stepped the clock, so this never
    // records the lag of the freeze it is undoing (#3685).
    let wall_skew_ms = guest_skew_ms(android, d);
    let started = Instant::now();
    let status = clock(d, "freeze").map_err(deflate)?;
    let stop_ms = ms(started);
    let balloon_before_mib = inflated.as_ref().map(|(before, _)| *before);
    let record =
        Record { avd: avd.clone(), pid, since_s: now_s(), lead_ns: status.lead_ns, wall_skew_ms, wall_skew_s: None, balloon_before_mib };
    if let Err(e) = records.write(&record) {
        // Unrecorded, nothing would ever step its clock back: let it run again.
        let _ = clock(d, "resume");
        return Err(deflate(format!("{} wasn't parked: its record couldn't be written: {e}", d.info.name)));
    }
    drop(lock);
    let mut r = json!({"device": avd, "frozen": true, "stop_ms": stop_ms});
    if let Some(at) = checked {
        r["settle_check_s"] = at;
    }
    if let (Some(mib), Some((_, report))) = (balloon_mib, &inflated) {
        let mut b = crate::android_controls::memory_json(report);
        b["target_mib"] = json!(mib);
        r["balloon"] = b;
    }
    Ok(r)
}

/// Whether `avd`'s record is the running emu's `pid` and its guest is frozen. An unparsable record
/// is an error, never taken for none.
fn already_parked(records: &Records, d: &Device, avd: &str, pid: i32) -> Result<bool, String> {
    match records.read(avd)? {
        Some(r) if r.is_of(pid) => Ok(park_emu::is_frozen(&clock(d, "status")?)),
        _ => Ok(false),
    }
}

fn already_parked_answer(avd: &str) -> Value {
    json!({"device": avd, "frozen": true, "stop_ms": 0.0, "note": "already parked"})
}

/// The guest's wall clock minus the host's, in milliseconds, as adb reads it; `None` when it
/// can't. Whole seconds lost up to a second at each park and unpark, and the guest drifted behind
/// cycle after cycle.
pub(crate) fn guest_skew_ms(android: &Android, d: &Device) -> Option<i64> {
    let adb = d.adb(android).ok()?;
    let [program, arg] = park_emu::SKEW_READ;
    let limits = sim_android::procs::ExecLimits { timeout: PROBE_LIMIT, max_bytes: 4096 };
    let before = host_epoch_ms();
    let ran = adb.exec(program, &[arg.to_owned()], &[], limits).ok()?;
    let after = host_epoch_ms();
    if ran.exit_code != Some(0) {
        return None;
    }
    park_emu::skew_ms(&ran.stdout, before, after)
}

/// The host's Unix time now, in milliseconds.
fn host_epoch_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// `unpark`: lets a frozen guest run again and drops its record; with `ready` (the default) waits
/// up to `ready_timeout_s` for adb's shell to answer, then steps the guest's wall clock forward by
/// the time it was frozen. A record of another emu (the device rebooted) is stale: dropped, and
/// nothing is stepped. A readiness wait that runs out is reported with the result.
pub(crate) fn unpark(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let (wait, timeout) = unpark_options(p)?;
    unpark_device(&Records::default_records()?, android, d, wait, timeout)
}

pub(crate) fn unpark_device(records: &Records, android: &Android, d: &Device, wait: bool, timeout: Duration) -> Result<Value, String> {
    let avd = d.info.udid.clone();
    // Held until the clock is stepped (dropped on return), not just while the record is read and
    // dropped: a park that read the guest's clock before then would record the freeze's lag as its
    // skew (#3685).
    let _lock = records.lock(&avd)?;
    // An unparsable record is reported and dropped (its guest is continued if frozen), not fatal.
    let (record, unreadable) = match records.read(&avd) {
        Ok(record) => (record, None),
        Err(e) => (None, Some(e)),
    };
    let pid = d.running.as_ref().filter(|r| r.simee).map(|r| r.pid);
    let trusted = record.as_ref().filter(|r| pid.is_some_and(|pid| r.is_of(pid)));
    let started = Instant::now();
    let mut resumed = None;
    if pid.is_some() {
        let status = clock(d, "status")?;
        if park_emu::is_frozen(&status) {
            resumed = Some(clock(d, "resume")?);
        }
    }
    let cont_ms = ms(started);
    if record.is_some() || unreadable.is_some() {
        records.remove(&avd)?;
    }
    let frozen_ms = trusted.zip(resumed).map(|(r, s)| r.frozen_ms(s.lead_ns));
    let mut r = json!({
        "device": avd,
        "parked": resumed.is_some(),
        "cont_ms": cont_ms,
        "parked_s": trusted.map(|r| now_s().saturating_sub(r.since_s)),
        "frozen_ms": frozen_ms,
        "ready_ms": Value::Null,
    });
    if record.is_some() && trusted.is_none() {
        r["stale_record"] = json!(true);
    }
    if let Some(e) = &unreadable {
        r["record_error"] = json!(format!("its park record couldn't be read and was dropped: {e}"));
    }
    if resumed.is_none() {
        return Ok(r);
    }
    // The park inflated the balloon: the device gets that memory back to work in (emu's console
    // sets the target; the running guest deflates).
    if let Some(before) = trusted.and_then(|r| r.balloon_before_mib) {
        match d.memory(android, Some(before)) {
            Ok(_) => r["balloon_target_mib"] = json!(before),
            Err(e) => r["balloon_error"] = json!(format!("the balloon still holds what the park gave it: {e}")),
        }
    }
    // The wall clock is set through adb's shell, so it waits for the device to answer anyway.
    let step = frozen_ms.filter(|&f| f >= MIN_STEP_MS);
    if !wait && step.is_none() {
        return Ok(r);
    }
    let adb = d.adb(android)?;
    match ready(&adb, timeout) {
        Ok(answer_ms) => {
            r["answer_ms"] = json!(answer_ms);
            if let Some(step) = step {
                // To host time plus the skew recorded at the park: a guest whose clock Android
                // corrected meanwhile isn't carried ahead. A record with no skew adds the freeze.
                let host_ms = host_epoch_ms();
                let target = trusted.and_then(|r| r.wall_target_ms(host_ms));
                let req = target.map_or(ClockRequest::Offset { ms: step as i64 }, |epoch_ms| ClockRequest::Set { epoch_ms });
                match crate::android_system::clock(&adb, req, host_ms.div_euclid(1000)) {
                    Ok(_) => {
                        r["clock_stepped_ms"] = json!(step);
                        // The target was computed before adb carried it to the guest: on a loaded
                        // host it lands late, and the next park would keep that lag as the skew
                        // to restore (#4307). Read where it landed and step again with the lag added.
                        let wanted = trusted.and_then(|r| r.skew_ms());
                        let landed = wanted.and_then(|w| guest_skew_ms(android, d).map(|m| (w, m)));
                        if let Some(extra) = landed.and_then(|(w, m)| park_emu::step_correction_ms(w, m)) {
                            let target = host_epoch_ms() + wanted.unwrap_or(0) + extra;
                            if crate::android_system::clock(&adb, ClockRequest::Set { epoch_ms: target }, target.div_euclid(1000)).is_ok() {
                                r["clock_corrected_ms"] = json!(extra);
                            }
                        }
                    }
                    Err(e) => r["clock_error"] = json!(format!("the guest's clock is {step} ms behind and couldn't be stepped: {e}")),
                }
            }
            if wait {
                r["ready"] = json!(true);
                r["ready_ms"] = json!(ms(started));
            }
        }
        Err(e) => {
            r["ready"] = json!(false);
            r["ready_error"] = json!(e);
            if let Some(step) = step {
                r["clock_error"] = json!(format!("the guest's clock is {step} ms behind: not stepped, as the device didn't answer"));
            }
        }
    }
    Ok(r)
}

/// Readiness after a resume: adb's shell answers `echo ok`. Each try has its own limit, as a
/// guest still frozen holds a shell open; tries repeat until `timeout`. Returns the ms it took.
fn ready(adb: &sim_android::apps::Adb, timeout: Duration) -> Result<f64, String> {
    let start = Instant::now();
    let mut last = String::new();
    while start.elapsed() < timeout {
        let left = timeout.saturating_sub(start.elapsed()).min(PROBE_LIMIT);
        match adb.shell_output("echo ok", left) {
            Ok((true, out)) if out.trim() == "ok" => return Ok(ms(start)),
            Ok((_, out)) => last = out.trim().to_owned(),
            Err(e) => last = e,
        }
        std::thread::sleep(Duration::from_millis(50).min(timeout.saturating_sub(start.elapsed())));
    }
    Err(format!("adb's shell didn't answer within {} s: {last}", timeout.as_secs()))
}

/// Before a device method on the AVD `avd` (`sim_core::park::before`, narrowed for Android by
/// `sim_core::park_emu::answers_parked`): a parked device is left so for a host-side read, a
/// `passive` call that needs it is refused, and anything else unparks it first, waiting for adb
/// when the method needs the device running. A record of another emu is dropped.
pub(crate) fn ensure_unparked(
    s: &mut crate::android::Session,
    avd: &str,
    method: &str,
    passive: bool,
    refuse: &dyn Fn() -> Result<(), String>,
) -> Result<Prior, String> {
    let Ok(records) = Records::default_records() else { return Ok(Prior::Untouched) };
    let android = s.backend().clone();
    ensure_unparked_in(&records, &android, avd, method, passive, refuse)
}

pub(crate) fn ensure_unparked_in(
    records: &Records,
    android: &Android,
    avd: &str,
    method: &str,
    passive: bool,
    refuse: &dyn Fn() -> Result<(), String>,
) -> Result<Prior, String> {
    use sim_core::park::Before;
    let before = sim_core::park::before(method);
    if before == Before::Nothing {
        return Ok(Prior::Untouched);
    }
    let record = match records.read(avd) {
        Ok(Some(record)) => Some(record),
        Ok(None) => return Ok(Prior::Untouched),
        // Its guest may be frozen: a read that can't unpark says so; anything else unparks below,
        // which drops the record and reports it.
        Err(e) if passive || before == Before::Answer => {
            return Err(format!("{avd}'s park record is unusable, so `{method}` can't tell if it is parked: {e}"));
        }
        Err(_) => None,
    };
    let Ok(d) = android.device(avd) else { return Ok(Prior::Untouched) };
    let running = d.running.as_ref().filter(|r| r.simee).map(|r| r.pid);
    if let Some(record) = &record
        && !running.is_some_and(|pid| record.is_of(pid))
    {
        // The emu that froze it is gone: nothing is frozen. Dropped under its lock.
        if let Ok(_lock) = records.lock(avd)
            && records.read(avd).ok().flatten().is_some_and(|r| !running.is_some_and(|pid| r.is_of(pid)))
        {
            let _ = records.remove(avd);
        }
        return Ok(Prior::Untouched);
    }
    if record.is_some() && before == Before::Answer && park_emu::answers_parked(method) {
        return Ok(Prior::Parked);
    }
    if passive {
        return Err(format!(
            "{avd} is parked, and `{method}` needs it running: this read never unparks a device (an MCP resource or subscription \
             leaves it parked). Call the `{method}` tool, or `unpark` it first"
        ));
    }
    // A call its parameters refuse leaves the device parked, its record as it was (#4541).
    refuse()?;
    let wait = before != Before::Continue;
    let unparked = unpark_device(records, android, &d, wait, READY_TIMEOUT)
        .map_err(|e| format!("{avd} is parked and couldn't be unparked for `{method}`: {e}"))?;
    Ok(match unpark_warning(&unparked) {
        Some(warning) => Prior::UnparkedWith { wait, warning },
        None => Prior::Unparked { wait },
    })
}

/// What went wrong in an unpark that still resumed the guest: a readiness wait that ran out, a
/// clock that wasn't stepped, a record that couldn't be read. The record is gone by then, so
/// nothing else would say it.
fn unpark_warning(unparked: &Value) -> Option<String> {
    let said: Vec<&str> = ["ready_error", "clock_error", "record_error"].iter().filter_map(|k| unparked[k].as_str()).collect();
    (!said.is_empty()).then(|| format!("unparked, but {}", said.join("; ")))
}

/// Whether each of the running `devices` is parked, and since when: its record, trusted while the
/// emu that wrote it still runs it. Nothing asks the console: `devices` is polled.
pub(crate) fn parked_states(devices: &[Device]) -> std::collections::HashMap<String, (bool, Option<u64>)> {
    Records::default_records().map(|r| parked_states_in(&r, devices)).unwrap_or_default()
}

pub(crate) fn parked_states_in(records: &Records, devices: &[Device]) -> std::collections::HashMap<String, (bool, Option<u64>)> {
    let mut out = std::collections::HashMap::new();
    for d in devices {
        let Some(pid) = d.running.as_ref().filter(|r| r.simee).map(|r| r.pid) else { continue };
        let record = records.read(&d.info.udid).ok().flatten().filter(|r| r.is_of(pid));
        out.insert(d.info.udid.clone(), (record.is_some(), record.map(|r| r.since_s)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_are_one_json_file_per_avd_and_any_sees_only_them() {
        let root = sim_core::scratch::Scratch::short("sim-api-android-park-records");
        let records = Records::at(root.join("android"));
        assert!(!records.any(), "no directory yet");
        let r = Record {
            avd: "spare-1".into(),
            pid: 7,
            since_s: 1_795_000_000,
            lead_ns: -5,
            wall_skew_ms: None,
            wall_skew_s: None,
            balloon_before_mib: None,
        };
        let lock = records.lock("spare-1").expect("lock");
        records.write(&r).expect("write");
        drop(lock);
        assert_eq!(records.read("spare-1").expect("read"), Some(r));
        assert!(records.any());
        records.remove("spare-1").expect("remove");
        assert_eq!(records.read("spare-1").expect("read"), None);
        // A lock file, a stray and a name that isn't an AVD's aren't records.
        std::fs::write(root.join("android/spare-2.json.lock"), b"").expect("lock file");
        std::fs::write(root.join("android/.hidden.json"), b"{}").expect("stray");
        assert!(!records.any());
        assert!(records.read("../x").is_err());
        std::fs::write(root.join("android/bad.json"), b"not json").expect("bad");
        assert!(records.read("bad").expect_err("unparsable").contains("bad.json"));
    }

    // The fake emulator and adb are Unix-only (a console on TCP, adb as a shell script).
    #[cfg(unix)]
    use sim_android::testing::{FakeEmulator, fake_adb, fake_emulator, fake_stock_emulator};

    /// AVD `pk-<tag>` on an API 36 image, with the fake adb, and its park records under the scratch.
    /// Each test's AVD has its own name: the board of calls in flight is the process's, and other
    /// tests' calls name `phone`.
    #[cfg(unix)]
    fn rig(tag: &str) -> (Android, sim_core::scratch::Scratch, Records) {
        let root = sim_core::scratch::Scratch::short(&format!("sa-park-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create(&format!("pk-{tag}"), "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let _ = fake_adb(&android);
        let records = Records::at(root.join("parked/android"));
        (android, root, records)
    }

    #[cfg(unix)]
    fn clock_commands(emu: &FakeEmulator) -> Vec<String> {
        emu.console.lock().expect("console").iter().filter(|c| c.starts_with("clock")).cloned().collect()
    }

    #[cfg(unix)]
    fn unsettled(_: &Value) -> Result<Value, String> {
        Err("system_server used 40% of a core".into())
    }

    #[test]
    #[cfg(unix)]
    fn a_park_freezes_the_guest_clock_and_an_unpark_resumes_it() {
        let (android, _root, records) = rig("cycle");
        let n = "pk-cycle";
        let emu = fake_emulator(&android, n);
        emu.clock.lock().expect("clock").1 = -2_000_000_000;
        let d = android.device(n).expect(n);
        // Unsettled, it is refused and nothing is frozen; settled, the settle check is reported.
        let e = park_in(&records, &android, &d, &json!({}), unsettled).expect_err("unsettled");
        assert!(e.contains("isn't settled") && e.contains("40% of a core") && e.contains("force: true"), "{e}");
        assert!(clock_commands(&emu).is_empty());
        let r = park_in(&records, &android, &d, &json!({}), |p| {
            assert_eq!(p["timeout_s"], 30);
            Ok(json!({"settle_s": 1.5}))
        })
        .expect("park");
        assert_eq!((&r["device"], &r["frozen"], &r["settle_check_s"]), (&json!(n), &json!(true), &json!(1.5)), "{r}");
        assert_eq!(clock_commands(&emu), ["clock freeze"], "no record: nothing to ask first");
        let record = records.read(n).expect("read").expect("recorded");
        assert_eq!((record.pid, record.lead_ns), (std::process::id() as i32, -2_000_000_000));
        // Parked again: left as it is.
        let again = park_in(&records, &android, &d, &json!({}), unsettled).expect("again");
        assert_eq!(again["note"], "already parked");
        // 0.4 s frozen: below a wall clock step, so adb is asked only whether it answers.
        emu.clock.lock().expect("clock").1 = -2_400_000_000;
        let u = unpark_device(&records, &android, &d, true, Duration::from_secs(5)).expect("unpark");
        assert_eq!((&u["parked"], &u["frozen_ms"], &u["ready"]), (&json!(true), &json!(400), &json!(true)), "{u}");
        assert!(u["ready_ms"].is_number() && u.get("clock_stepped_ms").is_none() && u.get("stale_record").is_none(), "{u}");
        assert!(!emu.clock.lock().expect("clock").0, "running again");
        assert_eq!(records.read(n).expect("read"), None);
        // Not parked: nothing to resume.
        let u = unpark_device(&records, &android, &d, true, Duration::from_secs(5)).expect("unpark");
        assert_eq!((&u["parked"], &u["frozen_ms"], &u["ready_ms"]), (&json!(false), &Value::Null, &Value::Null), "{u}");
    }

    /// `balloon_mib` (#2719): the balloon is inflated before the freeze, so the parked guest holds
    /// that much less of the host, and the unpark gives the prior target back.
    #[test]
    #[cfg(unix)]
    fn a_park_with_balloon_mib_inflates_first_and_the_unpark_lets_it_go() {
        let (android, _root, records) = rig("balloon");
        let n = "pk-balloon";
        let emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        let memory = |emu: &FakeEmulator| -> Vec<String> {
            emu.console
                .lock()
                .expect("console")
                .iter()
                .filter(|c| c.starts_with("memory") || c.starts_with("clock freeze"))
                .cloned()
                .collect()
        };
        let r = park_in(&records, &android, &d, &json!({"force": true, "balloon_mib": 1024}), unsettled).expect("park");
        assert_eq!((&r["balloon"]["target_mib"], &r["balloon"]["balloon_bytes"]), (&json!(1024), &json!(1u64 << 30)), "{r}");
        let order = memory(&emu);
        let target = order.iter().position(|c| c == "memory target 1024").expect("target set");
        assert!(target < order.iter().position(|c| c == "clock freeze").expect("frozen"), "inflated before the freeze: {order:?}");
        assert_eq!(records.read(n).expect("read").expect("record").balloon_before_mib, Some(0));
        let u = unpark_device(&records, &android, &d, true, Duration::from_secs(5)).expect("unpark");
        assert_eq!(u["balloon_target_mib"], json!(0), "{u}");
        assert_eq!(memory(&emu).last().map(String::as_str), Some("memory target 0"));
        // Bad values are refused before anything is asked of the device.
        for bad in [json!("lots"), json!(-1)] {
            let e = park_in(&records, &android, &d, &json!({"force": true, "balloon_mib": bad}), unsettled).expect_err("bad");
            assert!(e.contains("balloon_mib"), "{e}");
        }
    }

    /// A park that loses the race (another process parked the device while this one settled)
    /// inflates nothing: it checks again under the lock before it touches the balloon.
    #[test]
    #[cfg(unix)]
    fn a_park_that_loses_the_race_inflates_nothing() {
        let (android, _root, records) = rig("lost");
        let n = "pk-lost";
        let emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        let pid = emu_pid(&d).expect("pid");
        let r = park_in(&records, &android, &d, &json!({"balloon_mib": 512}), |_| {
            // The other process: records the park and freezes the guest, before this one locks.
            let lock = records.lock(n).expect("lock");
            records
                .write(&Record {
                    avd: n.into(),
                    pid,
                    since_s: 1,
                    lead_ns: 0,
                    wall_skew_ms: None,
                    wall_skew_s: None,
                    balloon_before_mib: Some(0),
                })
                .expect("write");
            drop(lock);
            emu.clock.lock().expect("clock").0 = true;
            Ok(json!({"settle_s": 0.1}))
        })
        .expect("park");
        assert_eq!(r["note"], json!("already parked"), "{r}");
        let console = emu.console.lock().expect("console").clone();
        let targets: Vec<&str> = console.iter().filter(|c| c.starts_with("memory target")).map(String::as_str).collect();
        assert!(targets.is_empty(), "nothing inflated: {console:?}");
    }

    #[test]
    #[cfg(unix)]
    fn an_unpark_after_a_long_freeze_steps_the_wall_clock_or_says_why_not() {
        let (android, _root, records) = rig("step");
        let n = "pk-step";
        let emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("forced park skips the settle check");
        emu.clock.lock().expect("clock").1 = -123_100_000_000;
        // The fake guest's `cmd alarm set-time` moves its fake `date`, so the step is set to host time
        // plus the skew recorded at the park (0) and read back.
        let u = unpark_device(&records, &android, &d, false, Duration::from_secs(5)).expect("unpark");
        assert_eq!((&u["parked"], &u["frozen_ms"], &u["clock_stepped_ms"]), (&json!(true), &json!(123_100), &json!(123_100)), "{u}");
        assert!(u.get("clock_error").is_none() && u.get("ready").is_none() && u["answer_ms"].is_number(), "{u}");
    }

    /// #3685: a park that starts while an unpark is between dropping the record and stepping the
    /// guest's clock waits for the step, so it records the corrected skew, not the freeze's lag,
    /// and the next unpark leaves the guest's clock on the host's.
    #[test]
    #[cfg(unix)]
    fn a_park_right_after_an_unpark_records_the_stepped_clock() {
        let (android, _root, records) = rig("race");
        let n = "pk-race";
        let emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        let parked_at = crate::android_system::host_epoch_s();
        park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
        // Frozen 30 s: the guest's wall clock lags the host's by as much until the unpark steps it.
        emu.clock.lock().expect("clock").1 = -30_000_000_000;
        fake_adb(&android).guest_clock_offset(-30);
        let reparked = std::thread::scope(|s| {
            let park = s.spawn(|| {
                // Parks as soon as the unpark has dropped the record, before its readiness wait.
                let until = Instant::now() + Duration::from_secs(30);
                while records.read(n).expect("read").is_some() && Instant::now() < until {
                    std::thread::yield_now();
                }
                park_in(&records, &android, &d, &json!({"force": true}), unsettled)
            });
            let u = unpark_device(&records, &android, &d, true, Duration::from_secs(10)).expect("unpark");
            assert_eq!(u["clock_stepped_ms"], json!(30_000), "{u}");
            park.join().expect("park thread")
        });
        assert_eq!(reparked.expect("park")["frozen"], json!(true));
        // Within a loaded host's seconds of 0, as the auto-unpark test allows; never near -30 s.
        // The park runs while the unpark steps the clock, so a loaded Mac lags it by up to
        // 1.6 s (measured), which the millisecond skew shows: allow -5 s, here and after the next unpark.
        let slack = crate::android_system::host_epoch_s() - parked_at + 1;
        let record = records.read(n).expect("read").expect("parked again");
        assert!(record.wall_skew_ms.is_some_and(|s| (-5000..=slack * 1000).contains(&s)), "the lag was recorded: {record:?}");
        // Frozen another 30 s: the unpark sets host time plus that skew.
        emu.clock.lock().expect("clock").1 = -60_000_000_000;
        fake_adb(&android).guest_clock_offset(-30);
        let u = unpark_device(&records, &android, &d, true, Duration::from_secs(10)).expect("unpark");
        assert_eq!(u["clock_stepped_ms"], json!(30_000), "{u}");
        let skew = guest_skew_ms(&android, &d);
        assert!(skew.is_some_and(|s| (-5000..=(slack + 1) * 1000).contains(&s)), "the guest's clock was left behind: {skew:?}");
    }

    #[test]
    #[cfg(unix)]
    fn a_record_of_another_emu_is_stale_and_unparks_nothing() {
        let (android, _root, records) = rig("stale");
        let n = "pk-stale";
        let emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        let lock = records.lock(n).expect("lock");
        records
            .write(&Record {
                avd: n.into(),
                pid: 1,
                since_s: 1,
                lead_ns: 0,
                wall_skew_ms: None,
                wall_skew_s: None,
                balloon_before_mib: None,
            })
            .expect("write");
        drop(lock);
        // A method that needs the device finds the record stale and drops it.
        assert_eq!(ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())), Ok(Prior::Untouched));
        assert_eq!(records.read(n).expect("read"), None);
        let lock = records.lock(n).expect("lock");
        records
            .write(&Record {
                avd: n.into(),
                pid: 1,
                since_s: 1,
                lead_ns: 0,
                wall_skew_ms: None,
                wall_skew_s: None,
                balloon_before_mib: None,
            })
            .expect("write");
        drop(lock);
        let u = unpark_device(&records, &android, &d, true, Duration::from_secs(5)).expect("unpark");
        assert_eq!((&u["parked"], &u["stale_record"], &u["parked_s"]), (&json!(false), &json!(true), &Value::Null), "{u}");
        assert_eq!(clock_commands(&emu), ["clock status"]);
        assert_eq!(records.read(n).expect("read"), None);
    }

    #[test]
    #[cfg(unix)]
    fn a_call_on_a_parked_device_unparks_it_unless_the_host_answers() {
        let (android, _root, records) = rig("before");
        let n = "pk-before";
        let emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
        assert_eq!(ensure_unparked_in(&records, &android, n, "devices", false, &|| Ok(())), Ok(Prior::Untouched));
        assert_eq!(ensure_unparked_in(&records, &android, n, "info", true, &|| Ok(())), Ok(Prior::Parked));
        // A screenshot reads the host's frame on iOS; on Android it reaches adb or the guest.
        let e = ensure_unparked_in(&records, &android, n, "screenshot", true, &|| Ok(())).expect_err("passive");
        assert!(e.starts_with(&format!("{n} is parked, and `screenshot` needs it running")), "{e}");
        assert!(emu.clock.lock().expect("clock").0, "still frozen");
        assert_eq!(ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())), Ok(Prior::Unparked { wait: true }));
        assert!(!emu.clock.lock().expect("clock").0, "resumed");
        assert_eq!(records.read(n).expect("read"), None);
        assert_eq!(parked_states_in(&records, std::slice::from_ref(&d)).get(n), Some(&(false, None)));
        // A shutdown continues it without waiting; `devices` says it was parked, and since when.
        park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
        let since = records.read(n).expect("read").expect("record").since_s;
        assert_eq!(parked_states_in(&records, std::slice::from_ref(&d)).get(n), Some(&(true, Some(since))));
        assert_eq!(ensure_unparked_in(&records, &android, n, "shutdown", false, &|| Ok(())), Ok(Prior::Unparked { wait: false }));
    }

    #[test]
    #[cfg(unix)]
    fn a_call_naming_the_device_any_way_is_busy_not_just_by_its_avd_name() {
        let (android, _root, _records) = rig("names");
        let n = "pk-names";
        let _emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        android.rename_avd(&d, "Pretty Spare").expect("rename");
        let flight =
            |q: &str| Flight { method: "tap".into(), query: q.into(), avd_home: android.avd_home().to_owned(), ..Flight::default() };
        let serial = d.running.as_ref().expect("running").serial();
        for q in [n, "booted", "Pretty Spare", serial.as_str()] {
            assert!(names(&android, &flight(q), n), "{q}");
        }
        for q in ["other-avd", "emulator-1", "A1B2C3D4-0000-0000-0000-000000000000"] {
            assert!(!names(&android, &flight(q), n), "{q}");
        }
        // An iOS call, and one of another AVD home, are on no device of this one (#5719).
        assert!(!names(&android, &Flight { platform: Some(Platform::Ios), ..flight("booted") }, n));
        assert!(names(&android, &Flight { platform: Some(Platform::Android), ..flight("booted") }, n));
        for q in [n, "booted"] {
            assert!(!names(&android, &Flight { avd_home: "/another/avd".into(), ..flight(q) }, n), "{q}");
        }
    }

    /// `booted` is the device it was when the call looked it up, not what it names once a park asks
    /// (#5719): a second device boots while the call runs, and only its own one is busy.
    #[test]
    #[cfg(unix)]
    fn a_call_on_the_booted_device_stays_its_own_after_another_boots() {
        let (android, _root, records) = rig("first");
        let (first, second) = ("pk-first", "pk-second");
        android.create(second, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let _one = fake_emulator(&android, first);
        let mut s = crate::methods::Session::with_android(android.clone());
        let p = json!({"platform": "android"});
        let call = crate::park::board_call("logs", "booted", None, Some(Platform::Android), android.avd_home());
        assert_eq!(crate::methods::resolve(&mut s, &p), Ok((Platform::Android, first.to_owned())));
        // A second device the call looks up isn't the one it is on.
        assert_eq!(crate::methods::resolve(&mut s, &json!({"device": second})), Ok((Platform::Android, second.to_owned())));
        // Advertised under a process of its own: two fakes under this one's would share a file.
        let _two = sim_android::testing::fake_exiting_emulator(&android, second);
        assert!(android.device("booted").is_err(), "`booted` names neither now");
        let park = |avd: &str| park_in(&records, &android, &android.device(avd)?, &json!({"force": true}), unsettled);
        let busy = park(first).expect_err("its call would freeze");
        assert!(busy.contains("busy: `logs` running on it"), "{busy}");
        park(second).expect("no call is on it");
        drop(call);
        park(first).expect("the call is over");
    }

    #[test]
    #[cfg(unix)]
    fn an_auto_unpark_that_cant_step_the_clock_says_so_in_a_warning() {
        let (android, _root, records) = rig("warn");
        let n = "pk-warn";
        let emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        let parked_at = crate::android_system::host_epoch_s();
        park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
        let mut record = records.read(n).expect("read").expect("record");
        // The fake's `date` prints whole seconds against the host's milliseconds, so 0 s of real
        // skew reads from -1 s, and each second a loaded host takes between the two reads adds
        // one: up to the seconds the park took, plus 1.
        let slack = crate::android_system::host_epoch_s() - parked_at + 1;
        assert!(
            record.wall_skew_ms.is_some_and(|s| (-5000..=slack * 1000).contains(&s)),
            "the fake guest's `date` reads the host's time (within {slack} s): {record:?}"
        );
        // A guest that is really 100 s ahead is told apart from that.
        fake_adb(&android).guest_clock_offset(100);
        let read_at = crate::android_system::host_epoch_s();
        let skew = guest_skew_ms(&android, &d);
        let slack = crate::android_system::host_epoch_s() - read_at + 1;
        assert!(skew.is_some_and(|s| (99_000..=(100 + slack) * 1000).contains(&s)), "a drifted guest clock shows its skew: {skew:?}");
        fake_adb(&android).guest_clock_offset(0);
        // A skew that puts host time plus it before 1970 can't be set: the unpark says so.
        record.wall_skew_ms = Some(-3_000_000_000_000);
        let lock = records.lock(n).expect("lock");
        records.write(&record).expect("write");
        drop(lock);
        emu.clock.lock().expect("clock").1 = -7_000_000_000;
        let prior = ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())).expect("unparked");
        let Prior::UnparkedWith { wait: true, warning } = prior else { panic!("no warning: {prior:?}") };
        assert!(
            warning.starts_with("unparked, but ")
                && warning.contains("7000 ms behind and couldn't be stepped")
                && warning.contains("before 1970"),
            "{warning}"
        );
        assert_eq!(records.read(n).expect("read"), None);
        // A step that works has nothing to warn of.
        park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect("park");
        // (A loaded host can still time a readiness probe out, which isn't what this checks.)
        match ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())).expect("unparked") {
            Prior::Unparked { wait: true } => {}
            Prior::UnparkedWith { warning, .. } => assert!(!warning.contains("clock"), "{warning}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    #[cfg(unix)]
    fn an_unparsable_record_is_reported_never_ignored() {
        let (android, _root, records) = rig("bad");
        let n = "pk-bad";
        let emu = fake_emulator(&android, n);
        let d = android.device(n).expect(n);
        let bad = |records: &Records| {
            let lock = records.lock(n).expect("lock");
            std::fs::write(records.dir.join(format!("{n}.json")), b"not json").expect("bad");
            drop(lock);
        };
        bad(&records);
        let e = park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect_err("park");
        assert!(e.contains(&format!("{n}.json")), "{e}");
        assert!(clock_commands(&emu).is_empty(), "nothing frozen over a record it couldn't read");
        let e = ensure_unparked_in(&records, &android, n, "info", true, &|| Ok(())).expect_err("a read that can't unpark");
        assert!(e.contains("park record is unusable") && e.contains(&format!("{n}.json")), "{e}");
        // Anything that needs the device drops the record and says so.
        let prior = ensure_unparked_in(&records, &android, n, "tap", false, &|| Ok(())).expect("unparked");
        let Prior::UnparkedWith { warning, .. } = prior else { panic!("no warning: {prior:?}") };
        assert!(warning.contains("park record couldn't be read and was dropped"), "{warning}");
        assert_eq!(records.read(n).expect("read"), None);
        bad(&records);
        let u = unpark_device(&records, &android, &d, false, Duration::from_secs(5)).expect("unpark");
        assert!(u["record_error"].as_str().is_some_and(|e| e.contains("couldn't be read")), "{u}");
    }

    #[test]
    #[cfg(unix)]
    fn only_simee_emu_parks_a_booted_device() {
        let (android, _root, records) = rig("refuse");
        let n = "pk-refuse";
        let d = android.device(n).expect(n);
        let e = park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect_err("not booted");
        assert!(e.contains("isn't booted"), "{e}");
        let _stock = fake_stock_emulator(&android, n);
        let d = android.device(n).expect(n);
        let e = park_in(&records, &android, &d, &json!({"force": true}), unsettled).expect_err("stock");
        assert!(e.contains("running under the stock emulator") && e.contains("needs simee's emu"), "{e}");
    }

    #[test]
    fn options_default_to_a_checked_park_and_a_ready_unpark() {
        assert_eq!(park_options(&json!({})), Ok(false));
        assert_eq!(park_options(&json!({"force": true})), Ok(true));
        assert_eq!(unpark_options(&json!({})), Ok((true, READY_TIMEOUT)));
        assert_eq!(unpark_options(&json!({"ready": false, "ready_timeout_s": 5})), Ok((false, Duration::from_secs(5))));
        assert!(unpark_options(&json!({"ready_timeout_s": -1})).is_err());
    }
}
