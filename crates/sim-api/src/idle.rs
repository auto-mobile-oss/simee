//! `wait_idle` (#114; Android #2448): the options both platforms read, and Android's two paths.
//! The quiet-window wait is `sim_core::idle::wait_idle` on both; only what it watches differs.
//!
//! Android has no frame callback to wake on, so each path reads a frame counter on a short poll
//! ([`sim_core::idle::Counted`]). **Native**: emu's count of the frames the guest posted (its
//! console's bare `frames`, over one console session held for the wait): every window on screen,
//! System UI's and the launcher's included, and nothing runs in the guest. **Stock**: the app's
//! own `Total frames rendered` from `dumpsys gfxinfo` (the foreground app, or `bundle_id`), cut
//! to that line on the guest: one adb shell a read, and only that app's frames count, so a
//! transition drawn by another process (the launcher's, System UI's) is not seen. An app with no
//! report yet (just launched, not drawn) is waited for, not a failure, and without a `bundle_id`
//! a different app coming to the front is activity: the wait follows it
//! ([`sim_core::idle::StockCount`], #2622).
//!
//! Frames only a system bar drew are not the screen changing (#3938): when a native wait hasn't
//! ended [`LOOK_AFTER`] in, a thread asks the guest every [`LOOK_EVERY`] which windows drew
//! ([`sim_core::idle_layers`]), and the wait ends once the bars alone did, naming them in
//! `ignored`. A wait that times out names what was drawing.
//!
//! `criterion: jank` (#4477) swaps what counts as still: not "no frames for `quiet_ms`" but
//! AutoMobile's reading of the app's `dumpsys gfxinfo` ([`sim_core::frames::JankCriterion`]) held
//! for `quiet_ms` (60 ms by default), after zeroing the app's stats. Android only. Both paths read
//! the same report ([`JankGuest`]): stock with an adb shell a read, native (#4556, from API 30)
//! through simee's guest agent (`sim_android::settings_agent`), which asks the `gfxinfo` and
//! activity services for their dumps itself, with no adb shell.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_core::idle::{COUNTED, Counted, FirstFrame, HostClock, Still, StockCount};
use sim_core::idle_layers::{self, Layers};

use crate::android_ime::DeviceAgent;
use crate::params::{opt_bool, opt_u64, str_param};

/// How often the native path reads emu's count: a console exchange costs well under a frame.
pub const NATIVE_POLL: Duration = Duration::from_millis(16);
/// The least time between two of the stock path's reads, each an adb shell running `dumpsys`
/// (tens of ms itself): a still screen costs a few reads, not one a frame.
pub const STOCK_POLL: Duration = Duration::from_millis(50);

/// How long no frame may come when `quiet_ms` isn't given: iOS, and Android's stock path, which
/// sees only one app's frames and answered steps early at 200 ms (#3938).
pub(crate) const QUIET: Duration = Duration::from_millis(300);
/// The same on Android's native path (#3938): on a guest with busy CPUs 200 ms answered no more
/// navigation steps early than 300 did, and 150 ms did (docs/benchmarks-pending.md).
pub(crate) const NATIVE_QUIET: Duration = Duration::from_millis(200);

/// Android's [`options`] before a path is picked: the native default unless the call names stock.
/// [`android_wait`] reads them again for the path that runs.
pub(crate) fn android_options(p: &Value) -> Result<(Duration, Duration, bool), String> {
    options(if str_param(p, "backend") == Some("stock") { QUIET } else { NATIVE_QUIET }, p)
}

/// `wait_idle`'s quiet period (`quiet_ms`, else `default_quiet`), its limit (`timeout_ms`,
/// default 10 s) and whether it answers with the still screen (`screenshot`, default false).
pub(crate) fn options(default_quiet: Duration, p: &Value) -> Result<(Duration, Duration, bool), String> {
    // `criterion: jank` holds for 60 ms unless told otherwise, not the frames default.
    let default_quiet = if Criterion::parse(p)? == Criterion::Jank { JANK_HOLD } else { default_quiet }.as_millis() as u64;
    let (quiet_ms, timeout_ms) = (opt_u64(p, "quiet_ms").unwrap_or(default_quiet), opt_u64(p, "timeout_ms").unwrap_or(10_000));
    if timeout_ms < quiet_ms {
        return Err(format!(
            "timeout_ms ({timeout_ms}) is shorter than quiet_ms ({quiet_ms}): the screen can't be still for the quiet period within it"
        ));
    }
    Ok((Duration::from_millis(quiet_ms), Duration::from_millis(timeout_ms), opt_bool(p, "screenshot")?.unwrap_or(false)))
}

/// What counts as a still screen (`criterion`): `frames` (the default) is no frame for `quiet_ms`;
/// `jank` (Android) is AutoMobile's thresholds on the app's `dumpsys gfxinfo` (#4477).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Criterion {
    Frames,
    Jank,
}

impl Criterion {
    pub(crate) fn parse(p: &Value) -> Result<Criterion, String> {
        match str_param(p, "criterion") {
            None | Some("frames") => Ok(Criterion::Frames),
            Some("jank") => Ok(Criterion::Jank),
            Some(other) => Err(format!("criterion is frames or jank, not `{other}`")),
        }
    }
}

/// `criterion: jank`'s poll interval, as AutoMobile's (`AwaitIdle.ts`).
pub const JANK_POLL: Duration = Duration::from_millis(17);
/// How long the app must stay calm under `criterion: jank` when `quiet_ms` isn't given.
pub const JANK_HOLD: Duration = Duration::from_millis(60);

/// A setup step's failure, as the wait running out when the step began with the budget nearly
/// spent or used all of it: a clear error, not adb's "timed out after 1ms".
fn setup_error(e: String, begun: Instant, timeout: Duration, step: &str) -> String {
    if timeout.saturating_sub(begun.elapsed()) < sim_core::idle::MIN_READ {
        format!("{step} used the whole timeout_ms ({} ms) before the wait began ({e})", timeout.as_millis())
    } else {
        e
    }
}

/// A frame report read's failure, told apart (#4653, #4679): an adb timeout (of the command, or of
/// adbd taking it, as on a guest busy starting an app) of a read given `left`,
/// which is all the wait had (under the adb query deadline), is a read cut short
/// ([`sim_core::idle::ReadError::CutShort`]; `wait_calm` says from the time it had whether it hung
/// or the wait ran out); anything else, a hang past the query deadline and a real adb failure
/// included, is reported as adb said it.
fn read_error(e: String, left: Duration, query: Duration) -> sim_core::idle::ReadError {
    let timed_out = sim_android::mem::timed_out(&e) || e.contains(sim_android::adb::native::OPEN_TIMED_OUT);
    if timed_out && left <= query { sim_core::idle::ReadError::CutShort } else { sim_core::idle::ReadError::Failed(e) }
}

/// What `criterion: jank` asks of a guest, each question given at most `limit` (and never more than
/// the device's query deadline).
trait JankGuest {
    /// The package of the app in front.
    fn front(&self, limit: Duration) -> Result<Option<String>, String>;
    /// Zeroes `package`'s frame stats.
    fn reset(&self, package: &str, limit: Duration) -> Result<(), String>;
    /// `package`'s frame report; `None` while it has none.
    fn stats(&self, package: &str, limit: Duration) -> Result<Option<sim_core::frames::AppFrameStats>, String>;
    /// The device's query deadline.
    fn query(&self) -> Duration;
}

/// Stock: an adb shell a question.
impl JankGuest for Adb {
    fn front(&self, limit: Duration) -> Result<Option<String>, String> {
        self.foreground_package_within(limit)
    }

    fn reset(&self, package: &str, limit: Duration) -> Result<(), String> {
        self.reset_frame_stats(package, limit)
    }

    fn stats(&self, package: &str, limit: Duration) -> Result<Option<sim_core::frames::AppFrameStats>, String> {
        self.frame_stats_if_any(package, limit)
    }

    fn query(&self) -> Duration {
        self.deadlines.query
    }
}

/// `dumpsys <service> <args>` through the guest agent. One that ran out of time says so as adb's
/// timeouts do, whichever way the agent is reached, so [`read_error`] reads both alike.
fn agent_dump(agent: &DeviceAgent<'_>, service: &str, args: &[&str], limit: Duration) -> Result<String, String> {
    let limit = limit.min(agent.adb.deadlines.query).max(Duration::from_millis(1));
    let request = json!({"op": "svc", "call": "dump", "service": service, "args": args});
    let begun = Instant::now();
    let dex = || sim_android::settings_agent::local_dex(agent.android);
    let reply = agent.adb.agent_request(&dex, &request, limit).map_err(|e| dump_error(e, begun.elapsed(), limit))?;
    let output = reply.get("output").and_then(Value::as_str);
    output.map(str::to_owned).ok_or_else(|| format!("the agent's reply to `dumpsys {service}` has no output: {reply}"))
}

/// An agent request's error, `took` into the `limit` it had: over it, a timeout, unless the agent
/// never ran the request.
fn dump_error(e: String, took: Duration, limit: Duration) -> String {
    if took < limit || sim_android::mem::timed_out(&e) || sim_android::settings_agent::nothing_ran(&e) {
        return e;
    }
    format!("the settings agent timed out after {}ms: {e}", limit.as_millis())
}

/// Native (#4556): simee's guest agent.
impl JankGuest for DeviceAgent<'_> {
    fn front(&self, limit: Duration) -> Result<Option<String>, String> {
        agent_dump(self, "activity", &["activities"], limit).map(|out| sim_android::state::foreground_package(&out))
    }

    fn reset(&self, package: &str, limit: Duration) -> Result<(), String> {
        agent_dump(self, "gfxinfo", &[package, "reset"], limit).map(drop)
    }

    fn stats(&self, package: &str, limit: Duration) -> Result<Option<sim_core::frames::AppFrameStats>, String> {
        let out = agent_dump(self, "gfxinfo", &[package], limit)?;
        Ok(sim_core::frames::AppFrameStats::parse_gfxinfo(package, &out))
    }

    fn query(&self) -> Duration {
        self.adb.deadlines.query
    }
}

/// The path [`crate::backend::run`] picked for `criterion: jank`. As for `frames` ([`Picked`]),
/// picking ends once the app's stats are zeroed, so the wait's own end never falls back.
#[derive(Default)]
struct JankPicked {
    adb: Option<Adb>,
    native: bool,
    package: String,
    /// When `timeout_ms` began: a native path that failed has spent some of it.
    begun: Option<Instant>,
}

/// What a pick does on either path: names the app and zeroes its stats, within `timeout`.
fn jank_setup(picked: &mut JankPicked, guest: &impl JankGuest, p: &Value, timeout: Duration) -> Result<(), String> {
    let begun = *picked.begun.get_or_insert_with(Instant::now);
    let left = || timeout.saturating_sub(begun.elapsed()).max(Duration::from_millis(1));
    let package = match str_param(p, "bundle_id") {
        Some(b) => b.to_owned(),
        None => guest
            .front(left())
            .map_err(|e| setup_error(e, begun, timeout, "the foreground check"))?
            .ok_or("no app is in the foreground; give `bundle_id`")?,
    };
    // The agent has no shell to protect, but takes the same names stock does.
    let package = sim_android::apps::package_name(&package)?.to_owned();
    guest.reset(&package, left()).map_err(|e| setup_error(e, begun, timeout, "the frame stats reset"))?;
    picked.package = package;
    Ok(())
}

/// Reads `package`'s report every [`JANK_POLL`] until it has been calm for `hold`.
fn jank_poll(guest: &impl JankGuest, package: &str, hold: Duration, timeout: Duration) -> Result<sim_core::idle::Calm, String> {
    let mut criterion = sim_core::frames::JankCriterion::default();
    // Each read gets what is left of the wait, so a hung guest can't overrun `timeout_ms`.
    let read = |left: Duration| match guest.stats(package, left) {
        Ok(stats) => Ok(stats.map(|s| criterion.calm(&s))),
        Err(e) => Err(read_error(e, left, guest.query())),
    };
    sim_core::idle::wait_calm(read, canceled, &mut HostClock, JANK_POLL, hold, timeout)
}

/// Android's `wait_idle {criterion: jank}`: zeroes the app's gfxinfo stats, then reads them every
/// [`JANK_POLL`] until [`sim_core::frames::JankCriterion`] has called them calm for `quiet_ms`
/// (default [`JANK_HOLD`]); the stats are zeroed first, so an input sent before is counted and
/// `after_input` doesn't apply. The foreground check and the reset count against `timeout_ms`;
/// starting the native path's agent, once per device, does not.
pub(crate) fn jank_wait(android: &sim_android::Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let (hold, timeout, _) = android_options(p)?;
    let mut picked = JankPicked::default();
    let mut out = crate::backend::run(
        "wait_idle",
        sim_core::platform::Platform::Android,
        p,
        &mut picked,
        |_| None,
        (
            |_: &mut JankPicked| crate::tasks::native_agent(d, android).map(|a| a.adb),
            |picked: &mut JankPicked, adb: Adb| {
                // The clock runs from here, less the time the agent takes to start.
                let (now, mut starting) = (Instant::now(), Duration::ZERO);
                let dex = || sim_android::settings_agent::local_dex(android);
                let ready = adb.settings_agent_ready(&dex, timeout.min(adb.deadlines.query), &mut starting);
                picked.begun = Some(now + starting);
                ready?;
                let agent = DeviceAgent { adb, android };
                jank_setup(picked, &agent, p, timeout)?;
                (picked.adb, picked.native) = (Some(agent.adb), true);
                Ok(json!({}))
            },
        ),
        (
            |_: &mut JankPicked| d.adb(android),
            |picked: &mut JankPicked, adb: Adb| {
                jank_setup(picked, &adb, p, timeout)?;
                (picked.adb, picked.native) = (Some(adb), false);
                Ok(json!({}))
            },
        ),
    )?;
    let JankPicked { adb, native, package, begun } = picked;
    let adb = adb.ok_or("wait_idle: no path was picked")?;
    let left = timeout.saturating_sub(begun.map_or(Duration::ZERO, |b| b.elapsed()));
    let calm =
        if native { jank_poll(&DeviceAgent { adb, android }, &package, hold, left)? } else { jank_poll(&adb, &package, hold, left)? };
    out["waited_ms"] = json!(calm.waited.as_millis() as u64);
    out["polls"] = json!(calm.polls);
    out["criterion"] = json!("jank");
    out["bundle_id"] = json!(package);
    Ok(out)
}

/// When simee last finished sending input to each device (by UDID or AVD name), from any
/// connection (#2738): `wait_idle` waits for that input's first frame.
static LAST_INPUT: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

/// Whether `method` sends input a later `wait_idle` should wait to see drawn: every method in the
/// catalog's input group (`catalog::Group::Input`), on either platform, except `repair_input`,
/// which restarts the input service and draws nothing of the caller's.
pub(crate) fn sends_input(method: &str) -> bool {
    crate::catalog::group(method) == Some(crate::catalog::Group::Input) && method != "repair_input"
}

/// Notes that an input method just succeeded on `device` (#2738): `methods` calls it once, for
/// both platforms, after any method [`sends_input`] names.
pub(crate) fn note_input(device: &str) {
    let mut last = LAST_INPUT.lock().unwrap_or_else(PoisonError::into_inner);
    last.get_or_insert_with(HashMap::new).insert(device.to_owned(), Instant::now());
}

/// The input whose first frame `wait_idle` on `device` waits for: the last one simee sent it,
/// unless the call says `after_input: false`.
pub(crate) fn input_at(p: &Value, device: &str) -> Result<Option<Instant>, String> {
    if !opt_bool(p, "after_input")?.unwrap_or(true) {
        return Ok(None);
    }
    let last = LAST_INPUT.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(last.as_ref().and_then(|m| m.get(device).copied()))
}

/// `wait_idle`'s answer on both platforms: `waited_ms`, `frames` and, when it waited for an
/// input's first frame, `first_frame_ms` (from the input; null when none came within the cap).
pub(crate) fn answer(still: &Still) -> Value {
    let mut v = json!({"waited_ms": still.waited.as_millis() as u64, "frames": still.frames});
    match still.first_frame {
        FirstFrame::NotAwaited => {}
        FirstFrame::After(d) => v["first_frame_ms"] = json!(d.as_millis() as u64),
        FirstFrame::Missed => v["first_frame_ms"] = Value::Null,
    }
    v
}

/// How long a native wait goes on before it asks which windows draw: above an ordinary transition,
/// and [`sim_core::idle::FIRST_FRAME_CAP`], so an input's first frame is never taken for a bar's.
const LOOK_AFTER: Duration = Duration::from_millis(600);

/// How long between two looks (each runs about 100 ms of `dumpsys` in the guest).
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// The shortest time the bars alone must have drawn: a bar's icon draws a few times a second, so a
/// 200 ms window holds too few frames to tell it from a slow animation.
const BARS_ALONE: Duration = Duration::from_millis(500);

/// Reads which windows drew lately; `None` where the guest can't say. Shared with a thread the wait
/// doesn't join, so a look under way never holds up its end.
pub(crate) type Look = Arc<dyn Fn() -> Option<Layers> + Send + Sync>;

/// [`Look`] over simee's own adb client.
pub(crate) fn look(d: &sim_android::Device) -> Look {
    let d = d.clone();
    Arc::new(move || {
        let limits = sim_android::procs::ExecLimits { timeout: Duration::from_secs(5), max_bytes: 1 << 20 };
        let ran = d.adb_native().ok()?.exec("sh", &["-c".to_owned(), idle_layers::SCRIPT.to_owned()], &[], limits).ok()?;
        Layers::parse(&ran.stdout)
    })
}

/// The frames the guest had posted at each time the count moved.
#[derive(Default)]
struct Posted(Vec<(Instant, u64)>);

impl Posted {
    fn note(&mut self, at: Instant, count: u64) {
        if self.0.last().is_none_or(|(_, n)| *n != count) {
            self.0.push((at, count));
        }
    }

    /// How many were posted in the `window` before `at`; `None` when it began before the first read.
    fn within(&self, at: Instant, window: Duration) -> Option<u64> {
        let count = |t: Instant| self.0.iter().rev().find(|(then, _)| *then <= t).map(|(_, n)| *n);
        Some(count(at)?.saturating_sub(count(at.checked_sub(window)?)?))
    }
}

/// What a wait and the thread that looks for it share.
#[derive(Default)]
struct Shared {
    posted: Mutex<Posted>,
    /// The bars, once they alone draw.
    bars: Mutex<Option<Vec<String>>>,
}

impl Shared {
    fn posted(&self) -> std::sync::MutexGuard<'_, Posted> {
        self.posted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bars(&self) -> std::sync::MutexGuard<'_, Option<Vec<String>>> {
        self.bars.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Looks until the bars alone draw or the wait is over (`done` hangs up).
    fn watch(&self, look: &Look, window: Duration, done: &Receiver<()>) {
        let mut pause = LOOK_AFTER;
        while done.recv_timeout(pause) == Err(RecvTimeoutError::Timeout) {
            pause = LOOK_EVERY;
            let at = Instant::now();
            let Some(layers) = look() else { continue };
            // Counted up to when the look began: the guest's clock was read first.
            let Some(n) = self.posted().within(at, window) else { continue };
            if let Some(bars) = layers.only_bars(window, n) {
                *self.bars() = Some(bars);
                return;
            }
        }
    }
}

/// The native path's wait: `read` polled until still, or until only the system's bars draw.
/// Answers the bars it ignored (none when the screen was still).
fn wait_past_bars(
    mut read: Reader<'_>,
    look: &Look,
    (every, quiet, timeout): (Duration, Duration, Duration),
    input: Option<Instant>,
) -> Result<(Still, Vec<String>), String> {
    const BARS: &str = "only the system bars draw";
    let begun = Instant::now();
    let shared = Arc::new(Shared::default());
    let (over, done) = std::sync::mpsc::channel::<()>();
    let (looker, theirs) = (look.clone(), shared.clone());
    std::thread::spawn(move || theirs.watch(&looker, quiet.max(BARS_ALONE), &done));
    let counted = || {
        let n = read()?;
        shared.posted().note(Instant::now(), n);
        Ok(n)
    };
    let stop = || canceled().or_else(|| shared.bars().is_some().then(|| BARS.to_owned()));
    let ended = sim_core::idle::wait_idle_after(&mut Counted::new(counted, stop, HostClock, every), quiet, timeout, COUNTED, input);
    drop(over);
    match ended {
        Ok(still) => Ok((still, Vec::new())),
        Err(e) if e == BARS => {
            let frames = shared.posted().0.len().saturating_sub(1) as u64;
            let still = Still { waited: begun.elapsed(), frames, hashes: 0, first_frame: FirstFrame::NotAwaited };
            Ok((still, shared.bars().take().unwrap_or_default()))
        }
        Err(e) if e.contains("kept changing") => match look().map(|l| l.drawing(Duration::from_secs(1))) {
            Some(drew) if !drew.is_empty() => Err(format!("{e}; drawing in the last second: {}", drew.join(", "))),
            _ => Err(e),
        },
        Err(e) => Err(e),
    }
}

/// Why a wait should end early: the call was canceled.
fn canceled() -> Option<String> {
    crate::progress::call_canceled().then(|| "canceled: wait_idle was canceled".to_owned())
}

/// A frame counter read by one of Android's paths.
type Reader<'a> = Box<dyn FnMut() -> Result<u64, String> + 'a>;

/// The path [`crate::backend::run`] picked for Android's `wait_idle`: its counter, how often it is
/// read, and, on the stock path, whose frames it counts. Picking only proves the counter reads;
/// the wait runs after ([`android_wait`]), so its own end (the timeout, a cancel) never falls back
/// to the other path and waits all over again.
#[derive(Default)]
pub(crate) struct Picked<'a> {
    read: Option<Reader<'a>>,
    every: Duration,
    /// The stock path's app, as the wait ends: the one in front then, when it followed the front.
    bundle_id: Option<Rc<RefCell<String>>>,
    /// Whether the stock path's last read found no frame report.
    missing: Option<Rc<Cell<bool>>>,
}

/// The native path's check: emu's console, held open for the wait.
pub(crate) fn native_check(d: &sim_android::Device) -> Result<sim_android::FrameCounter, String> {
    d.frame_counter()
}

/// The native path: one read proves the console counts frames (an emu from before the counter, or
/// a console that refuses, falls back under `auto`).
pub(crate) fn native_pick<'a>(picked: &mut Picked<'a>, mut counter: sim_android::FrameCounter) -> Result<Value, String> {
    counter.read()?;
    *picked = Picked { read: Some(Box::new(move || counter.read())), every: NATIVE_POLL, bundle_id: None, missing: None };
    Ok(json!({}))
}

/// The stock path's check: adb, and the app whose frames count (`bundle_id`, else the one in front).
pub(crate) fn stock_check(
    android: &sim_android::Android,
    d: &sim_android::Device,
    p: &Value,
) -> Result<(sim_android::apps::Adb, String), String> {
    let adb = d.adb(android)?;
    let package = match str_param(p, "bundle_id") {
        Some(b) => b.to_owned(),
        None => adb.foreground_package()?,
    };
    Ok((adb, package))
}

/// The stock path: the app's `dumpsys gfxinfo` count (its first read is the wait's baseline). With
/// no `bundle_id` given it also reads which app is in front each time and follows a change.
pub(crate) fn stock_pick<'a>(
    picked: &mut Picked<'a>,
    p: &Value,
    (adb, package): (sim_android::apps::Adb, String),
) -> Result<Value, String> {
    let follow = str_param(p, "bundle_id").is_none();
    let (package, missing) = (Rc::new(RefCell::new(package)), Rc::new(Cell::new(false)));
    let (name, seen) = (package.clone(), missing.clone());
    let mut count = StockCount::default();
    let read = move || {
        if follow
            && let Some(front) = adb.foreground_package_if_any()?
            && *name.borrow() != front
        {
            *name.borrow_mut() = front;
            count.switched();
        }
        let frames = adb.frames_rendered(&name.borrow())?;
        let n = count.count(frames);
        seen.set(count.missing());
        Ok(n)
    };
    *picked = Picked { read: Some(Box::new(read)), every: STOCK_POLL, bundle_id: Some(package), missing: Some(missing) };
    Ok(json!({}))
}

/// Android's `wait_idle` on the path picked: `stamp` is what [`crate::backend::run`] answered
/// (`backend_used`, `fallback_reason`), carried into the result.
pub(crate) fn android_wait(picked: Picked<'_>, look: &Look, stamp: Value, p: &Value, input: Option<Instant>) -> Result<Value, String> {
    // Only the stock path names an app whose frames it counts.
    let (quiet, timeout, _) = options(if picked.bundle_id.is_some() { QUIET } else { NATIVE_QUIET }, p)?;
    let read = picked.read.ok_or("wait_idle: no path was picked")?;
    if picked.bundle_id.is_none() {
        let (still, ignored) = wait_past_bars(read, look, (picked.every, quiet, timeout), input)?;
        let mut v = answer(&still);
        if !ignored.is_empty() {
            v["ignored"] = json!(ignored);
        }
        if let (Value::Object(o), Value::Object(stamp)) = (&mut v, stamp) {
            o.extend(stamp);
        }
        return Ok(v);
    }
    let mut probe = Counted::new(read, canceled, HostClock, picked.every);
    let still = sim_core::idle::wait_idle_after(&mut probe, quiet, timeout, COUNTED, input).map_err(|e| {
        match (&picked.bundle_id, &picked.missing) {
            (Some(package), Some(missing)) if missing.get() && e.contains("kept changing") => {
                format!("{} has no frame report after {} ms: it isn't running or hasn't drawn yet", package.borrow(), timeout.as_millis())
            }
            _ => e,
        }
    })?;
    let mut v = answer(&still);
    if let Some(b) = picked.bundle_id {
        v["bundle_id"] = json!(*b.borrow());
    }
    if let (Value::Object(o), Value::Object(stamp)) = (&mut v, stamp) {
        o.extend(stamp);
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #4556: a socket's own words for a timeout differ by how the agent is reached.
    #[test]
    fn an_agent_read_cut_short_reads_as_a_timeout_and_a_failure_as_itself() {
        let ms = Duration::from_millis;
        let slow = "the guest socket @simee-settings through adb's port 5: Resource temporarily unavailable (os error 35)";
        let cut = dump_error(slow.into(), ms(92), ms(92));
        assert_eq!(read_error(cut, ms(92), ms(10_000)), sim_core::idle::ReadError::CutShort);
        assert_eq!(dump_error("dumpsys gfxinfo: x".into(), ms(5), ms(92)), "dumpsys gfxinfo: x");
        let never = format!("{}no d8", sim_android::settings_agent::START_FAILED);
        assert_eq!(dump_error(never.clone(), ms(900), ms(92)), never, "it never ran");
    }

    #[test]
    fn a_read_that_ran_out_of_the_waits_time_is_told_from_an_adb_failure() {
        use sim_core::idle::ReadError::{CutShort, Failed};
        let ms = Duration::from_millis;
        let timeout = |t: &str| format!("`adb -s emulator-5590 shell dumpsys gfxinfo com.x` timed out after {t}ms; stopped it");
        for left in [1, 59, 92, 120, 139, 3000] {
            assert_eq!(read_error(timeout("92.49"), ms(left), ms(10_000)), CutShort, "left {left}");
        }
        // adbd hadn't taken the command yet.
        let opening = "`adb -s emulator-5554 shell dumpsys gfxinfo com.x` timed out waiting for adbd; stopped it";
        assert_eq!(read_error(opening.into(), ms(92), ms(10_000)), CutShort);
        assert_eq!(read_error(opening.into(), ms(30_000), ms(10_000)), Failed(opening.into()));
        // The adb query deadline ended it, not the wait: a hung adb.
        assert_eq!(read_error(timeout("10000"), ms(30_000), ms(10_000)), Failed(timeout("10000")));
        // Not a timeout.
        for left in [1, 92, 3000] {
            assert_eq!(read_error("adb: device offline".into(), ms(left), ms(10_000)), Failed("adb: device offline".into()));
        }
    }

    /// A counter that moves every `step`, from now.
    fn ticking<'a>(step: Duration) -> Reader<'a> {
        let begun = Instant::now();
        Box::new(move || Ok(begun.elapsed().as_millis() as u64 / step.as_millis() as u64))
    }

    /// What a look sees when `name` shows a frame every 200 ms.
    fn drawn_by(name: &str) -> Look {
        let out = format!("10.00 5.00\nL {name}\n{}", [9_500, 9_700, 9_900].map(|t| format!("1 {t}000000 1\n")).concat());
        Arc::new(move || Layers::parse(&out))
    }

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn a_wait_ends_when_only_the_status_bar_draws() {
        let (still, ignored) =
            wait_past_bars(ticking(MS(150)), &drawn_by("StatusBar#7"), (MS(5), MS(200), MS(5_000)), None).expect("still");
        assert_eq!(ignored, ["StatusBar"]);
        assert!(still.waited >= LOOK_AFTER && still.waited < MS(4_000), "{still:?}");
        assert!(still.frames > 0, "{still:?}");
    }

    #[test]
    fn an_app_that_keeps_drawing_times_out_and_is_named() {
        let e =
            wait_past_bars(ticking(MS(150)), &drawn_by("com.example.app/.Main#7"), (MS(5), MS(200), MS(1_200)), None).expect_err("moving");
        assert!(e.contains("kept changing") && e.contains("com.example.app/.Main (3 frames)"), "{e}");
        // The bar's frames don't explain a count that moves every 10 ms.
        let e = wait_past_bars(ticking(MS(10)), &drawn_by("StatusBar#7"), (MS(5), MS(200), MS(1_200)), None).expect_err("moving");
        assert!(e.contains("StatusBar (3 frames)"), "{e}");
    }

    #[test]
    fn a_still_screen_never_asks_the_guest_and_a_guest_that_cannot_say_changes_nothing() {
        let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = asked.clone();
        let look: Look = Arc::new(move || {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            None
        });
        let (still, ignored) = wait_past_bars(Box::new(|| Ok(7)), &look, (MS(5), MS(50), MS(1_000)), None).expect("still");
        assert!(ignored.is_empty() && still.waited < LOOK_AFTER, "{still:?}");
        assert!(!asked.load(std::sync::atomic::Ordering::SeqCst));
        let e = wait_past_bars(ticking(MS(20)), &(Arc::new(|| None) as Look), (MS(5), MS(100), MS(900)), None).expect_err("moving");
        assert!(e.contains("kept changing") && !e.contains("drawing"), "{e}");
    }

    #[test]
    fn posted_frames_are_counted_back_from_a_time_the_reads_cover() {
        let t = Instant::now();
        let mut p = Posted::default();
        for (ms, n) in [(0, 5), (100, 5), (300, 6), (600, 8)] {
            p.note(t + MS(ms), n);
        }
        assert_eq!(p.within(t + MS(700), MS(500)), Some(3));
        assert_eq!(p.within(t + MS(550), MS(200)), Some(0));
        assert_eq!(p.within(t + MS(300), MS(500)), None, "it began before the first read");
    }

    #[test]
    fn the_criterion_is_frames_unless_jank_is_asked_for() {
        assert_eq!(Criterion::parse(&json!({})), Ok(Criterion::Frames));
        assert_eq!(Criterion::parse(&json!({"criterion": "frames"})), Ok(Criterion::Frames));
        assert_eq!(Criterion::parse(&json!({"criterion": "jank"})), Ok(Criterion::Jank));
        assert!(Criterion::parse(&json!({"criterion": "calm"})).expect_err("refused").contains("frames or jank"));
    }

    #[test]
    fn jank_holds_60_ms_by_default_so_a_short_timeout_is_not_refused() {
        let jank = |v: Value| android_options(&v);
        assert!(android_options(&json!({"timeout_ms": 100})).is_err(), "frames: 100 < 200");
        let (hold, timeout, _) = jank(json!({"criterion": "jank", "timeout_ms": 100})).expect("100 >= 60");
        assert_eq!((hold, timeout), (JANK_HOLD, Duration::from_millis(100)));
        assert!(jank(json!({"criterion": "jank", "timeout_ms": 59})).expect_err("under the hold").contains("shorter than quiet_ms (60)"));
        assert!(jank(json!({"criterion": "jank", "quiet_ms": 200, "timeout_ms": 100})).is_err());
    }

    #[test]
    fn a_timeout_under_its_quiet_period_is_refused_up_front() {
        let e = android_options(&json!({"quiet_ms": 300, "timeout_ms": 100})).expect_err("refused");
        assert!(e.contains("shorter than quiet_ms"), "{e}");
        assert!(android_options(&json!({"quiet_ms": 300, "timeout_ms": 300})).is_ok());
        let quiet = |p: Value| android_options(&p).map(|(quiet, ..)| quiet);
        assert_eq!(options(QUIET, &json!({})), Ok((Duration::from_millis(300), Duration::from_secs(10), false)));
        assert_eq!(quiet(json!({})), Ok(Duration::from_millis(200)));
        assert_eq!(quiet(json!({"backend": "stock"})), Ok(Duration::from_millis(300)));
        assert_eq!(quiet(json!({"backend": "stock", "quiet_ms": 50})), Ok(Duration::from_millis(50)));
        assert!(android_options(&json!({"screenshot": "yes"})).is_err());
    }

    #[test]
    fn the_wait_uses_its_own_paths_default_quiet() {
        let waited = |stock: bool| {
            let bundle_id = stock.then(|| Rc::new(RefCell::new("com.x".to_owned())));
            let picked = Picked { read: Some(Box::new(|| Ok(1))), every: Duration::from_millis(5), bundle_id, missing: None };
            android_wait(picked, &(Arc::new(|| None) as Look), json!({}), &json!({}), None).expect("still")["waited_ms"]
                .as_u64()
                .expect("ms")
        };
        assert!((200..300).contains(&waited(false)), "native");
        assert!(waited(true) >= 300, "stock");
    }

    #[test]
    fn an_input_is_noted_per_device_and_after_input_false_ignores_it() {
        let dev = "idle-test-input-noted";
        assert_eq!(input_at(&json!({}), dev), Ok(None));
        let before = Instant::now();
        note_input(dev);
        let at = input_at(&json!({}), dev).expect("reads").expect("noted");
        assert!(at >= before);
        assert_eq!(input_at(&json!({"after_input": false}), dev), Ok(None));
        assert_eq!(input_at(&json!({}), "idle-test-another-device"), Ok(None));
        assert!(input_at(&json!({"after_input": "no"}), dev).is_err());
    }

    #[test]
    fn the_catalogs_input_group_sends_input_and_reads_do_not() {
        // The review of #3063: `act`, `global_action`, `rotate` and the rest of the input group
        // were missed by a hand-kept list.
        for m in [
            "tap",
            "swipe",
            "key",
            "type",
            "act",
            "global_action",
            "ime_action",
            "system_alert",
            "rotate",
            "fold",
            "wake_and_unlock",
            "touchpad",
            "xr",
            "keyboard",
            "multi_touch",
        ] {
            assert!(sends_input(m), "{m}");
        }
        for m in ["wait_idle", "screenshot", "launch", "repair_input", "a11y_tree", "help"] {
            assert!(!sends_input(m), "{m}");
        }
    }

    #[test]
    fn the_answer_names_the_first_frame_only_when_it_was_awaited() {
        let still = |first_frame| Still { waited: Duration::from_millis(650), frames: 3, hashes: 2, first_frame };
        assert_eq!(answer(&still(FirstFrame::NotAwaited)), json!({"waited_ms": 650, "frames": 3}));
        assert_eq!(
            answer(&still(FirstFrame::After(Duration::from_millis(340)))),
            json!({"waited_ms": 650, "frames": 3, "first_frame_ms": 340})
        );
        assert_eq!(answer(&still(FirstFrame::Missed)), json!({"waited_ms": 650, "frames": 3, "first_frame_ms": null}));
    }
}
