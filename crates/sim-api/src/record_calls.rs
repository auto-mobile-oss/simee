//! `record_calls` (#4783): the calls this process runs on a device, kept from `begin` and answered at
//! `end` as a plan `plan_run` runs again (AutoMobile's `recordToolCalls`). `sim_plan::recorder` turns a
//! call into steps; here is which calls it is given, and the recordings under way, one per device.
//!
//! [`before`] and [`after`] stand around the dispatcher. With nothing recorded they cost an atomic load.
//! Only a caller's own call counts: what a method calls on the way is that method's work.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sim_core::a11y::wire::ObserveFrame;
use sim_core::platform::Platform;
use sim_plan::plan::PlanPlatform;
use sim_plan::recorder::Recorder;
use sim_plan::screens::Screens;
use sim_plan::touches::Done;

use crate::catalog::{Effect, Group};
use crate::methods::Session;
use crate::params::str_param;
use crate::plan_run::{screens, wall_ms};
use crate::record_touches::{Desk, Follow, Reads};

pub(crate) fn is_method(method: &str) -> bool {
    method == "record_calls"
}

struct Live {
    recorder: Recorder,
    /// The person's own touches, when `begin` asked for them (#2521).
    follow: Option<Follow>,
    /// The recorded calls under way, and when the last one ended: what the screen feels then is theirs.
    calling: usize,
    called: Option<Instant>,
    began: Instant,
    started_ms: u64,
    /// The folder the screen after each step goes to, and what it holds (#5476).
    screens: Option<(PathBuf, Screens)>,
}

static TABLE: Mutex<BTreeMap<String, Live>> = Mutex::new(BTreeMap::new());
/// How many recordings `TABLE` holds, read before every call.
static LIVE: AtomicUsize = AtomicUsize::new(0);

fn table() -> MutexGuard<'static, BTreeMap<String, Live>> {
    TABLE.lock().unwrap_or_else(PoisonError::into_inner)
}

thread_local! {
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Held while a call runs: a call made inside it is not the caller's.
pub(crate) struct Entered(());

impl Drop for Entered {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get().saturating_sub(1));
    }
}

pub(crate) fn enter() -> Entered {
    DEPTH.set(DEPTH.get() + 1);
    Entered(())
}

/// Whether a replay has to do what `method` did: it changed the device, or waited for something on it.
fn wanted(method: &str, p: &Value) -> bool {
    if matches!(method, "wait_for" | "plan_run" | "plan_suite") {
        return true;
    }
    let changes = crate::catalog::call_effect(method, p).is_some_and(|e: Effect| !e.read_only());
    let on_device = matches!(
        crate::catalog::group(method),
        Some(
            Group::Lifecycle
                | Group::Apps
                | Group::Input
                | Group::Settings
                | Group::Files
                | Group::Prefs
                | Group::Network
                | Group::Audio
                | Group::Camera
        )
    );
    changes && on_device
}

/// A call about to run on a recorded device, with the size of the screen its points are on: a tap can
/// turn the screen, so it is read first.
pub(crate) struct Pending {
    device: String,
    screen: Option<(u32, u32)>,
}

pub(crate) fn before(s: &mut Session, method: &str, p: &Value) -> Option<Pending> {
    if LIVE.load(Ordering::Acquire) == 0 || DEPTH.get() != 1 || !wanted(method, p) {
        return None;
    }
    let device = crate::stream::lookup(s, p, false).ok()?.udid;
    table().get_mut(&device)?.calling += 1;
    let points = matches!(method, "tap" | "swipe") && ["x", "x1"].iter().any(|k| p.get(k).is_some_and(|v| !v.is_null()));
    let screen = if points { crate::stream::lookup(s, p, true).ok().and_then(|t| t.screen) } else { None };
    Some(Pending { device, screen })
}

/// The call [`before`] was asked about ended; one that failed is no step.
pub(crate) fn after(s: &mut Session, pending: Option<Pending>, method: &str, p: &Value, ok: bool) {
    let Some(pending) = pending else { return };
    let empty = Map::new();
    let mut kept = None;
    if let Some(live) = table().get_mut(&pending.device) {
        live.calling = live.calling.saturating_sub(1);
        live.called = Some(Instant::now());
        if ok {
            let had = live.recorder.steps();
            live.recorder.note(method, p.as_object().unwrap_or(&empty), pending.screen);
            // The screens leave the table for the reads, which take seconds.
            if live.recorder.steps() > had {
                kept = live.screens.take().zip(live.recorder.last_tool()).map(|(k, tool)| (k, live.recorder.steps(), tool));
            }
        }
    }
    let Some(((dir, mut screens), step, tool)) = kept else { return };
    let said = screens::keep_call(&dir, &mut screens, step, tool, |method, mut args| {
        for key in ["device", "platform", "set"] {
            if let Some(v) = p.get(key) {
                args[key] = v.clone();
            }
        }
        crate::methods::dispatch(s, method, &args)
    });
    if let Some(live) = table().get_mut(&pending.device) {
        live.screens = Some((dir, screens));
        match said {
            Ok(None) => {}
            Ok(Some(w)) => live.recorder.left_out(w),
            Err(e) => live.recorder.left_out(format!("the screen after step {step} was not kept: {e}")),
        }
    }
}

/// How long after a call its touches may still be read from the device.
const ECHO: Duration = Duration::from_millis(300);

/// The recording on a device, as the thread that follows its touches sees it.
struct Table(Reads);

impl Desk for Table {
    fn look(&mut self) -> Result<ObserveFrame, String> {
        self.0.look()
    }

    fn busy(&self) -> bool {
        table().get(&self.0.device).is_some_and(|l| l.calling > 0 || l.called.is_some_and(|t| t.elapsed() < ECHO))
    }

    fn keep(&self, done: Vec<Done>) {
        if done.is_empty() {
            return;
        }
        if let Some(live) = table().get_mut(&self.0.device) {
            for d in done {
                match d {
                    Done::Call { method, args, screen } => live.recorder.note(method, &args, screen),
                    Done::Left(what) => live.recorder.left_out(what),
                }
            }
        }
    }
}

/// What the call asks for, checked before anything is looked up.
pub(crate) fn parse(p: &Value) -> Result<(&str, Option<&str>, bool), String> {
    let asked = screens::dir_of(p)?;
    let action = str_param(p, "action").ok_or("missing `action`: begin, status or end")?;
    if !matches!(action, "begin" | "status" | "end") {
        return Err(format!("`action` is begin, status or end, not `{action}`"));
    }
    let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty());
    if action == "status" && name.is_some() {
        return Err("`name` goes with `begin` or `end`".into());
    }
    let touches = crate::params::opt_bool(p, "touches")?.unwrap_or(false);
    if touches && action != "begin" {
        return Err("`touches` goes with `begin`".into());
    }
    if asked.is_some() && action != "begin" {
        return Err("`screens` goes with `begin`".into());
    }
    if asked.is_some() && touches {
        return Err("`screens` keeps the screen after a call, not after a touch: leave out `touches`, or write the screens with `plan_run` afterwards".into());
    }
    Ok((action, name, touches))
}

fn plan_platform(s: &mut Session, p: &Value, platform: Platform) -> PlanPlatform {
    if platform == Platform::Android {
        return PlanPlatform::Android;
    }
    let mut ask = json!({"device": p["device"], "abis": false});
    for key in ["platform", "set"] {
        if let Some(v) = p.get(key) {
            ask[key] = v.clone();
        }
    }
    let info = crate::methods::dispatch(s, "info", &ask).unwrap_or(Value::Null);
    match info["device"]["form_factor"].as_str() {
        Some("tv") => PlanPlatform::Tvos,
        Some("watch") => PlanPlatform::Watchos,
        Some("vision") => PlanPlatform::Visionos,
        _ => PlanPlatform::Ios,
    }
}

fn state(device: &str, live: &Live) -> Value {
    json!({"device": device, "recording": true, "name": live.recorder.name(), "started_ms": live.started_ms,
        "duration_ms": live.began.elapsed().as_millis() as u64, "calls": live.recorder.calls(), "steps": live.recorder.steps(),
        "warnings": live.recorder.warnings(), "touches": live.follow.is_some(),
        "screens": live.screens.as_ref().map(|(dir, s)| json!({"dir": dir, "written": s.steps.len()}))})
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    // First, as every method with a device: the macOS tests check which device set it connects on.
    let target = crate::stream::lookup(s, p, false)?;
    let (action, name, touches) = parse(p)?;
    outlives_the_call()?;
    let device = target.udid;
    match action {
        "begin" => {
            let platform = plan_platform(s, p, target.platform);
            if touches && target.platform != Platform::Android {
                return Err("`touches` is Android only: a simulator's touches come from the host, and calls are recorded without it".into());
            }
            let mut table = table();
            // A second `begin` leaves the recording as it is and says so, as AutoMobile's does.
            if let Some(live) = table.get(&device) {
                let mut out = state(&device, live);
                out["already_active"] = json!(true);
                return Ok(out);
            }
            let screens = match screens::dir_of(p)? {
                Some(dir) => Some((dir.clone(), screens::begin(&dir, platform.as_str())?)),
                None => None,
            };
            let live = Live {
                screens,
                recorder: Recorder::new(name.map(str::to_owned), platform),
                follow: None,
                calling: 0,
                called: None,
                began: Instant::now(),
                started_ms: wall_ms(),
            };
            table.insert(device.clone(), live);
            LIVE.store(table.len(), Ordering::Release);
            drop(table);
            if touches {
                let reads = device.clone();
                let desk = move || Table(Reads { session: Session::default(), device: reads });
                let follow = Follow::start(s.android.backend(), &device, desk);
                let mut table = self::table();
                match follow {
                    Ok(f) => {
                        if let Some(live) = table.get_mut(&device) {
                            live.follow = Some(f);
                        }
                    }
                    Err(e) => {
                        table.remove(&device);
                        LIVE.store(table.len(), Ordering::Release);
                        return Err(format!("the touches made on {device} can't be read: {e}"));
                    }
                }
            }
            self::table().get(&device).map(|live| state(&device, live)).ok_or_else(|| format!("the recording on {device} was ended"))
        }
        "status" => Ok(table().get(&device).map_or_else(|| json!({"device": device, "recording": false}), |live| state(&device, live))),
        _ => {
            // Its last touches go in before the recording leaves the table.
            let follow = table().get_mut(&device).and_then(|l| l.follow.take());
            let ended_early = follow.as_ref().is_some_and(Follow::ended);
            if let Some(f) = follow {
                f.stop();
            }
            let live = {
                let mut table = table();
                let live = table.remove(&device);
                LIVE.store(table.len(), Ordering::Release);
                live
            };
            let mut live =
                live.ok_or_else(|| format!("no calls are being recorded on {device}: `record_calls` with `action: begin` starts it"))?;
            if ended_early {
                live.recorder.left_out("the device stopped sending its touches before the end".into());
            }
            let mut out = state(&device, &live);
            let (name, plan) = live
                .recorder
                .plan(name, &format!("recorded-{}", live.started_ms))
                .map_err(|e| format!("the recording ended with no plan: {e}"))?;
            out["recording"] = json!(false);
            out["name"] = json!(name);
            out["plan"] = json!(plan);
            Ok(out)
        }
    }
}

/// A recording is kept in this process: one that ends with the call would lose it.
fn outlives_the_call() -> Result<(), String> {
    if crate::holds_across_calls() {
        return Ok(());
    }
    Err("`record_calls` needs a process that outlives the call: run `simee serve`, and make the calls through it".into())
}

#[cfg(test)]
#[path = "record_calls_tests.rs"]
mod tests;
