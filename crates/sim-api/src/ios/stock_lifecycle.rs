//! `shutdown`, `erase` and `delete` on iOS with two paths (#2451, #2428):
//!
//! - native: CoreSimulator in process.
//! - stock: `xcrun simctl shutdown`, `erase` and `delete`.
//!
//! What simee keeps for a device (its links, a hinge, camera feeds, launchd's leftovers) is kept or
//! cleaned up the same way on both. `shutdown {force}` is native only: simctl has no such thing.

use std::time::Duration;

use serde_json::Value;
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_coresim::{Device, SimCall};

use super::stock_settings::{native_check, simctl_within};
use super::{Session, simctl_found};
use crate::params::{err, opt_bool};

/// How long one `simctl` run may take: a shutdown waits for the device's processes to go.
const LIMIT: Duration = Duration::from_secs(120);

/// The device, once `simctl` is found. It may be in any state.
fn stock_check(s: &mut Session, p: &Value) -> Result<Device, String> {
    let d = s.device(p)?;
    simctl_found()?;
    Ok(d)
}

fn simctl(d: &Device, verb: &str) -> Result<(), String> {
    simctl_within(d, verb, &[Some(verb), None], LIMIT).map(drop)
}

/// `shutdown` on iOS by the path `backend` asks for.
pub(super) fn shutdown(s: &mut Session, p: &Value) -> Result<Value, String> {
    let force = opt_bool(p, "force")?.unwrap_or(false);
    crate::backend::run(
        "shutdown",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| native_check(s, p, SimCall::Shutdown),
            |_: &mut Session, d: Device| {
                super::stop(&d, |d| if force { super::force_shutdown(d) } else { plain(d, super::shutdown_device) })
            },
        ),
        (
            |s: &mut Session| {
                if force {
                    return Err("simctl has no forced shutdown: leave out `force`, or take the native path".into());
                }
                stock_check(s, p)
            },
            |_: &mut Session, d: Device| {
                super::stop(&d, |d| {
                    plain(d, |d| {
                        super::carplay_before_shutdown(d);
                        simctl(d, "shutdown")
                    })
                })
            },
        ),
    )
}

/// A shutdown that isn't forced: one the device has already done is done, and a stuck device's
/// error names the way out.
fn plain(d: &Device, down: impl FnOnce(&Device) -> Result<(), String>) -> Result<Value, String> {
    sim_core::already::settle(down(d).map(|()| Value::Null), sim_core::already::already_shut_down).map_err(|e| super::with_way_out(d, e))
}

/// `erase` on iOS by the path `backend` asks for.
pub(super) fn erase(s: &mut Session, p: &Value) -> Result<Value, String> {
    crate::backend::run(
        "erase",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| native_check(s, p, SimCall::Erase), |_: &mut Session, d: Device| super::erase(&d, |d| d.erase().map_err(err))),
        (|s: &mut Session| stock_check(s, p), |_: &mut Session, d: Device| super::erase(&d, |d| simctl(d, "erase"))),
    )
}

/// `delete` on iOS by the path `backend` asks for.
pub(super) fn delete(s: &mut Session, p: &Value) -> Result<Value, String> {
    // It must be shut down first, as Android's `delete` demands; a stuck state names a way out (#2381).
    let refusal = |d: &Device| sim_core::device_stuck::delete_refusal(&d.info().name, &super::device_arg(d), d.state()).map_or(Ok(()), Err);
    crate::backend::run(
        "delete",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| {
                let d = s.device(p)?;
                refusal(&d)?;
                s.ctx()?.can_delete().map_err(err)?;
                Ok(d)
            },
            |s: &mut Session, d: Device| {
                let ctx = s.ctx()?;
                super::delete(&d, |d| ctx.delete(d).map_err(err))
            },
        ),
        (
            |s: &mut Session| {
                let d = stock_check(s, p)?;
                refusal(&d)?;
                Ok(d)
            },
            |_: &mut Session, d: Device| super::delete(&d, |d| simctl(d, "delete")),
        ),
    )
}

/// Whether the device is off, which a `shutdown` finds already done.
pub(super) fn is_off(d: &Device) -> bool {
    d.state() == DeviceState::Shutdown
}
