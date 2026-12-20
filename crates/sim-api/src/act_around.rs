//! What an Android `act`, `tap` or `swipe` does around the gesture (#4465, #4471), asked for by
//! three optional parameters and left out of the call when none is given:
//!
//! - `wait_settled` (#4465, `act` and `tap`; AutoMobile settles after taps, not swipes): after the
//!   gesture, read the device's UI reader (`observe`, or `uiautomator dump` where the reader can't
//!   run, or when `backend: stock`) until the tree holds still for two reads, 150 ms apart, up to
//!   2.5 s: `sim_core::act_settle::wait`, AutoMobile's `SettleObserve`. The result says
//!   `settle {settled, waited_ms, polls, via, ...}`. A direct call asks with `wait_settled: true` (or
//!   an object: `timeout_ms`, `poll_ms`, `stable_reads`, `lead_ms`, `tick_extension_ms`); `false` is
//!   no wait. `plan_run` and `plan_suite` ask it of their `tap` steps by default with AutoMobile's
//!   embedded gate instead (1 s, half a second more while only text ticks, at most 3 s raised;
//!   `plan_run.rs`).
//! - `retry_if_no_change` (#4465, `tap` only): read the tree before the tap, and 300 ms after it
//!   judge whether the screen changed; when it didn't, tap once more after 100 ms
//!   (`androidGhostTapRetry.ts`). The result says `retry {judged, retried}`. A node action is never
//!   sent twice (it may have run) and a swipe is not idempotent, so `act` and `swipe` refuse it.
//! - `system_alerts` (#4471): a mode (`off`, `report`, `allow`, `deny`, `allow_once`) for this call,
//!   over the device's `system_alert_policy`, which applies without the parameter. The policy
//!   answers an alert showing before the gesture (so it reaches the app) and one the gesture raised
//!   (after the wait), 3 at most each time, through `system_alert`'s own detection and press
//!   (`sim_core::alert_policy`). The result says `system_alerts {mode, before, after}`.
//!
//! Each reads and presses on the path the call's `backend` names, and the result says which. A
//! failed read is a field of the result, never a failure of a gesture that was sent. The pure
//! decisions are `sim_core`'s; this module sends the gesture and wires the reads to them.
//!
//! iOS: not yet (#4465). Its reader is the accessibility helper, which this host can't run to
//! check a wait against, its gestures go through `ios::act_node` and HID rather than one routed
//! call, and its own watch already settles on the app's run loop and animations
//! (`sim_a11y::watch::SETTLE_EVENTS`); a call that names a parameter there is refused.

use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sim_core::act_settle::{self, Judgment, Options, Snapshot};
use sim_core::alert_policy::{self, Mode, Phase, Policy};
use sim_core::backend::Requested;
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::observe::{Automation, Reader};
use crate::params::str_param;

/// The methods that take the parameters.
pub(crate) const METHODS: &[&str] = &["act", "tap", "swipe"];
/// The parameters.
pub(crate) const PARAMS: [&str; 3] = ["wait_settled", "retry_if_no_change", "system_alerts"];

fn named(p: &Value) -> bool {
    PARAMS.iter().any(|k| p.get(*k).is_some_and(|v| !v.is_null()))
}

/// Whether the call on an Android device needs this module's care: it names a parameter, or some
/// device has a policy (which the call's device may be).
pub(crate) fn wanted(method: &str, p: &Value) -> bool {
    METHODS.contains(&method) && (named(p) || crate::system_alert_policy::any_set()) && on_main_display(p)
}

/// A gesture on another display (`display: car`, the outer screen) leaves the main display's tree
/// as it was: nothing to wait for there, so the parameters (a plan adds them to every step) change
/// nothing.
fn on_main_display(p: &Value) -> bool {
    matches!(str_param(p, "display"), None | Some("main" | "active"))
}

/// The refusal for a device that isn't an Android one: iOS runs none of this yet.
pub(crate) fn refuse_off_android(p: &Value, platform: Platform) -> Result<(), String> {
    match PARAMS.iter().find(|k| p.get(**k).is_some_and(|v| !v.is_null())) {
        Some(k) => Err(format!(
            "`{k}` is Android's: on {} the call isn't followed by a settled-tree wait, a retry or an alert policy yet (#4465, #4471)",
            platform.label()
        )),
        None => Ok(()),
    }
}

/// What a call asked for.
struct Wants {
    settle: Option<Options>,
    retry: bool,
    alerts: Option<Policy>,
}

fn wants(method: &str, udid: &str, p: &Value) -> Result<Wants, String> {
    let settle = Options::parse(p.get("wait_settled"), false)?;
    let retry = match p.get("retry_if_no_change") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(other) => return Err(format!("`retry_if_no_change` is true or false, not {other}")),
    };
    if retry && method != "tap" {
        return Err(format!(
            "`retry_if_no_change` is for `tap`: {}",
            if method == "act" {
                "a node action is never sent twice (it may have run); observe, then act again"
            } else {
                "a swipe isn't safe to repeat"
            }
        ));
    }
    let device = crate::system_alert_policy::get(udid);
    let alerts = match p.get("system_alerts") {
        None | Some(Value::Null) => device,
        Some(Value::String(m)) => Mode::parse(m)?.map(|mode| Policy { mode, matches: device.map(|d| d.matches).unwrap_or_default() }),
        Some(other) => return Err(format!("`system_alerts` is one of {}, not {other}", Mode::CHOICES)),
    };
    Ok(Wants { settle, retry, alerts })
}

/// Which path reads the tree, and which it read by last.
struct Reads {
    requested: Requested,
    /// `auto` found the reader unable to start: every later read is stock's.
    stock: bool,
    via: &'static str,
}

impl Reads {
    fn new(backend: Option<&str>) -> Result<Reads, String> {
        Ok(Reads { requested: Requested::parse(backend)?, stock: false, via: "reader" })
    }

    fn read(&mut self, reader: &mut dyn Reader, udid: &str) -> Result<Value, String> {
        if self.requested == Requested::Stock || self.stock {
            self.via = "uiautomator";
            return reader.observe_stock(udid);
        }
        match reader.observe(udid, Automation::Off) {
            // A reader that couldn't start sent nothing: `auto` reads through `uiautomator`.
            Err(e) if self.requested == Requested::Auto && crate::observe::unstarted(&e) => {
                self.stock = true;
                self.via = "uiautomator";
                reader.observe_stock(udid)
            }
            other => {
                self.via = "reader";
                other
            }
        }
    }
}

fn settle_now(s: &mut Session, udid: &str, reads: &mut Reads, options: Options) -> act_settle::Outcome {
    let reader = s.observe.reader(Platform::Android);
    let started = Instant::now();
    act_settle::wait(
        options,
        || reads.read(&mut *reader, udid),
        || started.elapsed().as_millis() as u64,
        |ms| std::thread::sleep(Duration::from_millis(ms)),
    )
}

/// One read as a [`Snapshot`]'s fingerprint, `None` when it failed.
fn fingerprint(s: &mut Session, udid: &str, reads: &mut Reads) -> Option<u64> {
    let frame = reads.read(s.observe.reader(Platform::Android), udid).ok()?;
    sim_core::a11y::wire::ObserveFrame::from_value(&frame).ok().map(|f| Snapshot::of(&f).fingerprint())
}

/// The gate's reads and presses over the session's reader.
struct GateIo<'a> {
    reader: &'a mut dyn Reader,
    udid: &'a str,
    backend: Option<&'a str>,
    /// The path the last read went by: its keys are the ones a press must name.
    used: String,
}

impl alert_policy::Io for GateIo<'_> {
    fn read(&mut self) -> Result<Option<sim_core::system_alert::Alert>, String> {
        let (alert, used) = crate::system_alert::read_alert(self.reader, Platform::Android, self.udid, self.backend)?;
        self.used = used;
        Ok(alert)
    }

    fn press(&mut self, button: &sim_core::system_alert::Button) -> Result<(), String> {
        crate::system_alert::press_button(self.reader, Platform::Android, self.udid, &self.used, button)
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

fn gate(s: &mut Session, udid: &str, backend: Option<&str>, policy: &Policy, phase: Phase) -> alert_policy::Report {
    let mut io = GateIo { reader: s.observe.reader(Platform::Android), udid, backend, used: "native".into() };
    alert_policy::run(phase, policy, &mut io)
}

fn put(result: &mut Value, key: &str, value: Value) {
    if !result.is_object() {
        *result = json!({});
    }
    result[key] = value;
}

/// Whether the caller's cancel (`plan_run`'s, through the UI server start bound) has been asked for.
fn canceled() -> bool {
    sim_android::ui::start_bound().is_some_and(|b| (b.canceled)())
}

/// Runs `method` on the Android device `udid` with what `p` asks around it. `send` is the method's
/// own dispatch (`p` without these parameters).
pub(crate) fn run(
    s: &mut Session,
    udid: &str,
    method: &str,
    p: &Value,
    send: &dyn Fn(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    // Everything is checked before anything is sent.
    let want = wants(method, udid, p)?;
    let backend = str_param(p, "backend");
    let mut reads = Reads::new(backend)?;
    let mut inner = p.clone();
    if let Some(o) = inner.as_object_mut() {
        PARAMS.iter().for_each(|k| {
            o.remove(*k);
        });
    }
    if want.settle.is_none() && !want.retry && want.alerts.is_none() {
        return send(s, &inner);
    }

    let before = want.alerts.as_ref().map(|policy| gate(s, udid, backend, policy, Phase::Before));
    let before_fp = if want.retry { fingerprint(s, udid, &mut reads) } else { None };

    // A cancel that came during the reads before the gesture (they give way to it and go on) stops
    // the gesture: a run that was canceled doesn't tap.
    if canceled() {
        // The gesture is held back, but the alert check may already have answered an alert.
        let pressed =
            before.as_ref().map(|r| r.answered.iter().filter_map(|a| a.button.as_deref()).collect::<Vec<_>>()).unwrap_or_default();
        let also =
            if pressed.is_empty() { String::new() } else { format!(" (the alert check had already pressed {})", pressed.join(", ")) };
        return Err(format!("{}: canceled before the gesture{also}", sim_android::ui::NOT_SENT));
    }
    let mut result = send(s, &inner)?;

    // The time spent after the gesture, waiting: what the result reports.
    let mut waited = Duration::ZERO;
    let mut settled: Option<act_settle::Outcome> = None;
    let mut retry = None;
    if want.retry {
        let slept = Instant::now();
        std::thread::sleep(Duration::from_millis(act_settle::RETRY_AFTER_MS));
        let (after_fp, outcome) = match want.settle {
            Some(options) => {
                let o = settle_now(s, udid, &mut reads, Options { lead_ms: 0, ..options });
                (o.fingerprint, Some(o))
            }
            None => (fingerprint(s, udid, &mut reads), None),
        };
        let judged = act_settle::judge(before_fp, after_fp);
        let mut retried = false;
        let mut retry_error = None;
        settled = outcome;
        if judged == Judgment::Unchanged {
            std::thread::sleep(Duration::from_millis(act_settle::PRE_RETRY_DELAY_MS));
            retried = true;
            match if canceled() { Err("canceled before the second tap".to_owned()) } else { send(s, &inner) } {
                Ok(again) => {
                    result = again;
                    if let Some(options) = want.settle {
                        settled = Some(settle_now(s, udid, &mut reads, options));
                    }
                }
                // The first tap went through: say the second didn't, rather than fail the call.
                Err(e) => retry_error = Some(e),
            }
        }
        waited += slept.elapsed();
        let mut r = json!({
            "judged": match judged { Judgment::Changed => "changed", Judgment::Unchanged => "unchanged", Judgment::Unavailable => "unavailable" },
            "retried": retried,
        });
        if let Some(e) = retry_error {
            r["error"] = json!(e);
        }
        retry = Some(r);
    } else if let Some(options) = want.settle {
        let o = settle_now(s, udid, &mut reads, options);
        waited += Duration::from_millis(o.waited_ms);
        settled = Some(o);
    }

    let after = want.alerts.as_ref().map(|policy| gate(s, udid, backend, policy, Phase::After));
    // An answered alert changed the screen again: the settled frame is the one after it.
    if let (Some(options), true) = (want.settle, after.as_ref().is_some_and(alert_policy::Report::pressed)) {
        let o = settle_now(s, udid, &mut reads, options);
        waited += Duration::from_millis(o.waited_ms);
        settled = Some(o);
    }

    if let Some(o) = settled {
        let mut j = o.to_json(reads.via);
        // What the wait cost the caller, a retry's pauses included.
        if want.retry {
            j["waited_ms"] = json!(waited.as_millis() as u64);
        }
        put(&mut result, "settle", j);
    }
    if let Some(r) = retry {
        put(&mut result, "retry", r);
    }
    if let (Some(policy), Some(before), Some(after)) = (&want.alerts, before, after) {
        let mut o = Map::new();
        o.insert("mode".into(), json!(policy.mode.as_str()));
        o.insert("before".into(), before.to_json());
        o.insert("after".into(), after.to_json());
        put(&mut result, "system_alerts", Value::Object(o));
    }
    Ok(result)
}

#[cfg(test)]
#[path = "act_around_tests.rs"]
pub(crate) mod tests;
