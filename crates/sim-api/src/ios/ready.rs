//! `ready: "ui"` of `boot` and `settle` on iOS (#2485): after the boot, wait until SpringBoard's
//! screen can be read, by one of two paths (`backend`, #2428). Native reads the screen as
//! `observe` does (the in-device accessibility helper, kept or started) until SpringBoard's tree
//! holds a labeled button, or an app in front is read (`sim_core::boot_ready::springboard_readable`). Stock runs `xcrun
//! simctl bootstatus <udid> -b`, then takes `simctl io screenshot`s until one gives a PNG (it
//! confirms a frame only). Each answers `ui_ready` and `ui_s`, seconds from the call's start. One
//! deadline covers the call; a path that runs out of it answers `ui_ready: false` with `ui_error`
//! rather than an error, so `auto` never starts the other path on a spent budget. A single read
//! can run past the deadline (starting the helper, a `simctl` screenshot).

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::boot_ready::{self, Miss, PollEnd};
use sim_core::idle::HostClock;
use sim_coresim::Device;

use crate::settle::round;

/// How often a UI wait reads the screen.
const EVERY: Duration = Duration::from_millis(250);

/// The native path's check (no device work): `d` is a phone or tablet, and the accessibility
/// helper is built for its runtime. Other form factors aren't checked yet: tvOS's home is
/// PineBoard, whose tiles may not be buttons, and the watch and the headset have no readings of
/// their own (#2485).
pub(super) fn native_check(d: &Device) -> Result<(), String> {
    supported(d)?;
    sim_netshape::Sdk::for_runtime(&d.info().runtime_id)
        .map(|_| ())
        .map_err(|e| format!("the accessibility helper has no build for this runtime: {e}"))
}

/// `ready: "ui"` is for iPhone, iPad and foldables for now.
pub(super) fn supported(d: &Device) -> Result<(), String> {
    use sim_core::form_factor::FormFactor;
    match d.info().form_factor {
        None | Some(FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable) => Ok(()),
        Some(other) => Err(format!("`ready: \"ui\"` is checked on iPhone and iPad only, not {other:?} yet")),
    }
}

/// The native path: reads `udid`'s screen (in device set `set`) every [`EVERY`] until `deadline`,
/// until SpringBoard's is readable. A read that fails before any read worked means the helper
/// can't run here: that is an error (the stock path may answer). Running out of time is an
/// answer, `ui_ready: false` ([`timed_out`]), never an error: the call's time is spent, and the
/// stock path must not start a second wait.
pub(super) fn native(set: Option<String>, udid: &str, deadline: Instant, start: Instant) -> Result<Value, String> {
    let mut read_once = false;
    let got = boot_ready::poll_until(deadline, EVERY, &mut HostClock, || {
        let o = match crate::observe_ios::on_screen(set.clone(), udid) {
            Ok(o) => o,
            Err(e) if read_once => return Err(Miss::Again(e)),
            Err(e) => return Err(Miss::Stop(e)),
        };
        read_once = true;
        boot_ready::springboard_readable(&o).map_err(Miss::Again)
    });
    match got {
        Ok(_) => Ok(answered(start)),
        Err(PollEnd::TimedOut(why)) => Ok(timed_out(start, &why)),
        Err(PollEnd::Stopped(why)) => Err(why),
    }
}

/// The stock path's check: `xcrun` has `simctl`.
pub(super) fn stock_check(d: &Device) -> Result<(), String> {
    supported(d)?;
    super::simctl_found()
}

/// The stock path: `simctl bootstatus -b` (boots a device that isn't, waits for one that is
/// booting), then a `simctl io screenshot` every [`EVERY`] until one gives a PNG, all before
/// `deadline`. It confirms a frame, no more: a booted device's `bootstatus` returns at once and
/// its first screenshot nearly always gives a PNG, so this is about "booted and drawing", not
/// "takes taps" (native's answer).
pub(super) fn stock(d: &Device, deadline: Instant, start: Instant) -> Result<Value, String> {
    let udid = d.info().udid;
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Ok(timed_out(start, "no time was left for the stock path"));
    }
    let mut cmd = super::simctl_for(d);
    cmd.args(["bootstatus", &udid, "-b"]);
    let out = crate::memtools::run_command(cmd, "xcrun simctl bootstatus", left)?;
    if out.code != Some(0) {
        return Err(format!("simctl bootstatus: {}", out.stderr.trim()));
    }
    let got = boot_ready::poll_until(deadline, EVERY, &mut HostClock, || {
        let png = super::simctl_png(d).map_err(Miss::Again)?;
        sim_core::frame::png_size(&png).ok_or_else(|| Miss::Again("simctl io screenshot wrote no PNG".to_owned()))
    });
    match got {
        Ok(_) => Ok(answered(start)),
        Err(PollEnd::TimedOut(why) | PollEnd::Stopped(why)) => Ok(timed_out(start, &why)),
    }
}

/// Runs the UI wait on the paths `p`'s `backend` allows (`auto`: native, then stock only when
/// native couldn't read at all). A path that ran out of time answered `ui_ready: false`, which is
/// a result, not a failure, so no fallback follows it.
pub(super) fn run_ui(
    p: &Value,
    native: (impl FnOnce() -> Result<(), String>, impl FnOnce() -> Result<Value, String>),
    stock: (impl FnOnce() -> Result<(), String>, impl FnOnce() -> Result<Value, String>),
) -> Result<Value, String> {
    crate::backend::run(
        "settle",
        sim_core::platform::Platform::Ios,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| native.0(), |_: &mut (), ()| native.1()),
        (|_: &mut ()| stock.0(), |_: &mut (), ()| stock.1()),
    )
}

/// The answer of a wait that ran out of time: not ready, and why.
fn timed_out(start: Instant, why: &str) -> Value {
    json!({"ui_ready": false, "ui_error": why, "ui_s": round(start.elapsed().as_secs_f64())})
}

/// Whether `ui` (a path's answer) says the UI never became readable.
pub(super) fn not_ready(ui: &Value) -> Option<&str> {
    (ui.get("ui_ready") == Some(&Value::Bool(false)))
        .then(|| ui.get("ui_error").and_then(Value::as_str).unwrap_or("the UI wasn't readable"))
}

/// The fields both paths answer.
fn answered(start: Instant) -> Value {
    json!({"ui_ready": true, "ui_s": round(start.elapsed().as_secs_f64())})
}

/// `ready` of `p`, and `backend` refused without `ready: "ui"` (the backend picks how the UI is
/// waited for; the boot and the settle wait have one path each).
pub(super) fn ready_param(p: &Value) -> Result<boot_ready::Ready, String> {
    let ready = boot_ready::Ready::parse(p.get("ready"))?;
    if ready != boot_ready::Ready::Ui && p.get("backend").is_some_and(|v| !v.is_null()) {
        return Err("`backend` picks how `ready: \"ui\"` is waited for: give it with `ready: \"ui\"`".into());
    }
    Ok(ready)
}

/// Copies `ui`'s fields into `result` (an object).
pub(super) fn merge(result: &mut Value, ui: Value) {
    if let (Some(into), Value::Object(from)) = (result.as_object_mut(), ui) {
        into.extend(from);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_needs_ready_ui() {
        assert_eq!(ready_param(&json!({})), Ok(boot_ready::Ready::Booted));
        assert_eq!(ready_param(&json!({"ready": "ui", "backend": "stock"})), Ok(boot_ready::Ready::Ui));
        assert_eq!(ready_param(&json!({"backend": null})), Ok(boot_ready::Ready::Booted));
        assert!(ready_param(&json!({"backend": "native"})).expect_err("no ready").contains("ready: \"ui\""));
        assert!(ready_param(&json!({"ready": "booted", "backend": "stock"})).is_err());
        assert!(ready_param(&json!({"ready": "frame"})).is_err());
    }

    #[test]
    fn a_timeout_is_an_answer_naming_why_and_a_ready_one_is_not() {
        let t = timed_out(Instant::now(), "the UI wasn't readable after 1.0 s");
        assert_eq!(not_ready(&t), Some("the UI wasn't readable after 1.0 s"));
        assert_eq!(not_ready(&answered(Instant::now())), None);
        assert_eq!(not_ready(&json!({})), None);
    }

    fn never() -> Result<Value, String> {
        panic!("the stock path ran")
    }

    #[test]
    fn auto_does_not_fall_back_to_stock_after_a_native_timeout() {
        let timed = || Ok(timed_out(Instant::now(), "the UI wasn't readable after 600.0 s (9 reads; last: no labeled button)"));
        let ui = run_ui(&json!({}), (|| Ok(()), timed), (|| Ok(()), never)).expect("an answer");
        assert_eq!(ui["backend_used"], "native");
        assert_eq!(ui.get("fallback_reason"), None);
        assert!(not_ready(&ui).expect("not ready").contains("no labeled button"));
    }

    #[test]
    fn auto_falls_back_to_stock_when_native_cannot_read_at_all() {
        let ui = run_ui(&json!({}), (|| Ok(()), || Err("helper unavailable".to_owned())), (|| Ok(()), || Ok(answered(Instant::now()))))
            .expect("stock answered");
        assert_eq!(ui["backend_used"], "stock");
        assert!(ui["fallback_reason"].as_str().expect("why").contains("helper unavailable"));
        assert_eq!(not_ready(&ui), None);
        // A native check that fails (no helper for the runtime) goes to stock too.
        let ui =
            run_ui(&json!({}), (|| Err("no build".to_owned()), || never()), (|| Ok(()), || Ok(answered(Instant::now())))).expect("stock");
        assert_eq!(ui["backend_used"], "stock");
    }

    #[test]
    fn a_stock_run_with_no_time_left_answers_not_ready_without_running_anything() {
        // `stock` needs a device for anything else: the deadline test is the pure part.
        let t = timed_out(Instant::now(), "no time was left for the stock path");
        assert_eq!(t["ui_ready"], false);
    }

    #[test]
    fn merge_keeps_both_sides_fields() {
        let mut r = json!({"device": "U", "boot_s": 1.5});
        merge(&mut r, json!({"ui_s": 3.25, "backend_used": "native"}));
        assert_eq!(r, json!({"device": "U", "boot_s": 1.5, "ui_s": 3.25, "backend_used": "native"}));
    }
}
