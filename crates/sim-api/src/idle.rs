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

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::idle::{COUNTED, Counted, HostClock, StockCount};

use crate::params::{opt_bool, opt_u64, str_param};

/// How often the native path reads emu's count: a console exchange costs well under a frame.
pub const NATIVE_POLL: Duration = Duration::from_millis(16);
/// The least time between two of the stock path's reads, each an adb shell running `dumpsys`
/// (tens of ms itself): a still screen costs a few reads, not one a frame.
pub const STOCK_POLL: Duration = Duration::from_millis(50);

/// `wait_idle`'s quiet period (`quiet_ms`, default 300), its limit (`timeout_ms`, default 10 s) and
/// whether it answers with the still screen (`screenshot`, default false). The same on both
/// platforms.
pub(crate) fn options(p: &Value) -> Result<(Duration, Duration, bool), String> {
    let (quiet_ms, timeout_ms) = (opt_u64(p, "quiet_ms").unwrap_or(300), opt_u64(p, "timeout_ms").unwrap_or(10_000));
    if timeout_ms < quiet_ms {
        return Err(format!(
            "timeout_ms ({timeout_ms}) is shorter than quiet_ms ({quiet_ms}): the screen can't be still for the quiet period within it"
        ));
    }
    Ok((Duration::from_millis(quiet_ms), Duration::from_millis(timeout_ms), opt_bool(p, "screenshot")?.unwrap_or(false)))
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
pub(crate) fn android_wait(picked: Picked<'_>, stamp: Value, p: &Value) -> Result<Value, String> {
    let (quiet, timeout, _) = options(p)?;
    let read = picked.read.ok_or("wait_idle: no path was picked")?;
    let mut probe = Counted::new(read, canceled, HostClock, picked.every);
    let still = sim_core::idle::wait_idle(&mut probe, quiet, timeout, COUNTED).map_err(|e| match (&picked.bundle_id, &picked.missing) {
        (Some(package), Some(missing)) if missing.get() && e.contains("kept changing") => {
            format!("{} has no frame report after {} ms: it isn't running or hasn't drawn yet", package.borrow(), timeout.as_millis())
        }
        _ => e,
    })?;
    let mut v = json!({"waited_ms": still.waited.as_millis() as u64, "frames": still.frames});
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

    #[test]
    fn a_timeout_under_its_quiet_period_is_refused_up_front() {
        let e = options(&json!({"quiet_ms": 300, "timeout_ms": 100})).expect_err("refused");
        assert!(e.contains("shorter than quiet_ms"), "{e}");
        assert!(options(&json!({"quiet_ms": 300, "timeout_ms": 300})).is_ok());
        assert_eq!(options(&json!({})), Ok((Duration::from_millis(300), Duration::from_secs(10), false)));
        assert!(options(&json!({"screenshot": "yes"})).is_err());
    }
}
