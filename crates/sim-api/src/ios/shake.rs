//! `shake` on iOS (#2486): UIKit's shake motion event, which a simulator's UIKit makes from the
//! `com.apple.UIKit.SimulatorShake` Darwin notification ([`sim_core::debug::SHAKE`]). Two paths
//! (#2428), both measured on iOS 27.2 against a UIKit app's `motionEnded(.motionShake)`:
//!
//! - native: the notification posted through CoreSimulator (`notify`'s path).
//! - stock: `xcrun simctl spawn <udid> notifyutil -p com.apple.UIKit.SimulatorShake`.
//!
//! Android's `duration_ms` and `intensity` swing its accelerometer; an iOS shake is one event, so
//! they are refused here rather than ignored.

use serde_json::{Value, json};
use sim_core::debug;
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_coresim::Device;

use super::{Session, booted_with_simctl, simctl_for, stock_read};
use crate::params::err;

/// Runs `shake` on an iOS device by the path `backend` asks for; answers `{backend_used}`.
/// Each path's check finds the device first, then refuses Android's swing parameters, so nothing
/// reaches the device with them.
pub(super) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    crate::backend::run(
        "shake",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s.device(p)?, p),
            |_: &mut Session, d: Device| d.post_notification(debug::SHAKE).map(|()| json!({})).map_err(err),
        ),
        (
            |s: &mut Session| {
                let d = booted_with_simctl(s, p)?;
                refuse_android_params(p).map(|()| d)
            },
            |_: &mut Session, d: Device| stock(&d),
        ),
    )
}

/// The native path's check: no Android parameter, and the device booted (posting to one that
/// isn't reaches nothing).
fn native_check(d: Device, p: &Value) -> Result<Device, String> {
    refuse_android_params(p)?;
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", d.info().name));
    }
    Ok(d)
}

/// The stock path: `simctl spawn <udid> notifyutil -p` of the shake notification.
fn stock(d: &Device) -> Result<Value, String> {
    let udid = d.info().udid.clone();
    let mut post = simctl_for(d);
    post.args(["spawn", &udid, "notifyutil", "-p", debug::SHAKE]);
    stock_read(post, "simctl spawn notifyutil").map(|_| json!({}))
}

/// Refuses Android's swing parameters ([`debug::ios_shake_refusal`]) before anything runs.
fn refuse_android_params(p: &Value) -> Result<(), String> {
    let given: Vec<&str> =
        p.as_object().map(|o| o.iter().filter(|(_, v)| !v.is_null()).map(|(k, _)| k.as_str()).collect()).unwrap_or_default();
    debug::ios_shake_refusal(&given).map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn androids_swing_parameters_are_refused() {
        assert_eq!(refuse_android_params(&json!({"device": "x", "backend": "stock", "set": null})), Ok(()));
        // A null is a parameter left out.
        assert_eq!(refuse_android_params(&json!({"device": "x", "intensity": null})), Ok(()));
        let why = refuse_android_params(&json!({"device": "x", "duration_ms": 500})).expect_err("refused");
        assert!(why.contains("`duration_ms` is Android's"), "{why}");
    }

    #[test]
    fn shake_has_both_paths_on_ios_and_android_keeps_one() {
        assert_eq!(crate::methods::platforms("shake"), &Platform::ALL);
        assert_eq!(crate::backend::help("shake"), Some(json!({"ios": {"native": "all", "stock": "all"}})));
    }
}
