//! `ready: "ui"` of `boot` and `settle` on iOS (#2485): after the boot, wait until SpringBoard's
//! screen can be read, by one of two paths (`backend`, #2428). Native reads the screen as
//! `observe` does (the in-device accessibility helper, kept or started) until SpringBoard's tree
//! holds a labeled button, or an app in front is read (`sim_core::boot_ready::springboard_readable`). Stock runs `xcrun
//! simctl bootstatus <udid> -b`, then takes `simctl io screenshot`s until one gives a PNG. Each
//! answers `ui_s`, seconds from the call's start.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::boot_ready;
use sim_core::idle::HostClock;
use sim_coresim::Device;

use crate::settle::round;

/// How often a UI wait reads the screen.
const EVERY: Duration = Duration::from_millis(250);

/// The native path's check (no device work): the accessibility helper is built for `d`'s runtime.
pub(super) fn native_check(d: &Device) -> Result<(), String> {
    sim_netshape::Sdk::for_runtime(&d.info().runtime_id)
        .map(|_| ())
        .map_err(|e| format!("the accessibility helper has no build for this runtime: {e}"))
}

/// The native path: reads `udid`'s screen (in device set `set`) every [`EVERY`] for at most
/// `timeout`, until SpringBoard's is readable.
pub(super) fn native(set: Option<String>, udid: &str, timeout: Duration, start: Instant) -> Result<Value, String> {
    boot_ready::poll(timeout, EVERY, &mut HostClock, || {
        let o = crate::observe_ios::on_screen(set.clone(), udid)?;
        boot_ready::springboard_readable(&o)
    })?;
    Ok(answered(start))
}

/// The stock path's check: `xcrun` has `simctl`.
pub(super) fn stock_check() -> Result<(), String> {
    super::simctl_found()
}

/// The stock path: `simctl bootstatus -b` (boots a device that isn't, waits for one that is
/// booting), then a `simctl io screenshot` every [`EVERY`] until one gives a PNG, all within
/// `timeout`.
pub(super) fn stock(d: &Device, timeout: Duration, start: Instant) -> Result<Value, String> {
    let called = Instant::now();
    let udid = d.info().udid;
    let mut cmd = super::simctl_for(d);
    cmd.args(["bootstatus", &udid, "-b"]);
    // At least a second, so a call with no time left still gets an answer from it.
    let out = crate::memtools::run_command(cmd, "xcrun simctl bootstatus", timeout.max(Duration::from_secs(1)))?;
    if out.code != Some(0) {
        return Err(format!("simctl bootstatus: {}", out.stderr.trim()));
    }
    let left = timeout.saturating_sub(called.elapsed());
    boot_ready::poll(left, EVERY, &mut HostClock, || {
        let png = super::simctl_png(d)?;
        sim_core::frame::png_size(&png).ok_or_else(|| "simctl io screenshot wrote no PNG".to_owned())
    })?;
    Ok(answered(start))
}

/// The fields both paths answer.
fn answered(start: Instant) -> Value {
    json!({"ui_s": round(start.elapsed().as_secs_f64())})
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
    fn merge_keeps_both_sides_fields() {
        let mut r = json!({"device": "U", "boot_s": 1.5});
        merge(&mut r, json!({"ui_s": 3.25, "backend_used": "native"}));
        assert_eq!(r, json!({"device": "U", "boot_s": 1.5, "ui_s": 3.25, "backend_used": "native"}));
    }
}
