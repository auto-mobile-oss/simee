//! `create`, `clone`, `boot`, `shutdown`, `erase` and `delete` on iOS with two paths (#2451, #2428):
//!
//! - native: CoreSimulator in process.
//! - stock: `xcrun simctl` with the same verbs.
//!
//! What simee keeps for a device (its links, a hinge, camera feeds, launchd's leftovers) is kept or
//! cleaned up the same way on both, and a copy is relocated the same way (`clone_isolation`). A boot differs only in who asks for it: `simctl boot` takes the environment
//! and the disabled launchd jobs too, and simee watches either boot the same way. `shutdown {force}` is native only: simctl has no such thing.

use std::time::{Duration, Instant};

use serde_json::Value;
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_coresim::{Device, SimCall};

use super::stock_settings::{native_check, simctl_within};
use super::{Session, clone_isolation, simctl_found};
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

/// How long CoreSimulator in this process may take to list a device `simctl` just made.
const LISTED_WITHIN: Duration = Duration::from_secs(10);

/// The simulator `create` is to make: the type's identifier (or name) and the runtime's identifier.
pub(super) struct New<'a> {
    pub name: &'a str,
    pub device_type: &'a str,
    pub runtime: &'a str,
}

/// The simulator whose UDID `simctl` printed as it made it.
fn made(s: &mut Session, printed: &str) -> Result<Device, String> {
    let udid = printed.lines().map(str::trim).rfind(|l| sim_core::device::is_udid(l));
    let udid = udid.ok_or_else(|| format!("simctl named no new device: {}", printed.trim()))?;
    let deadline = std::time::Instant::now() + LISTED_WITHIN;
    loop {
        match s.ctx()?.device(udid) {
            Ok(d) => return Ok(d),
            Err(e) if std::time::Instant::now() >= deadline => return Err(err(e)),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// `create`'s last step on iOS, by the path `backend` asks for: `refused` says more about the
/// service's refusal, and `answer` is the result for the new device.
pub(super) fn create(
    s: &mut Session,
    p: &Value,
    new: &New<'_>,
    refused: &dyn Fn(String) -> String,
    answer: &dyn Fn(&Device) -> Result<Value, String>,
) -> Result<Value, String> {
    crate::backend::run(
        "create",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| s.ctx()?.can_create().map_err(err),
            |s: &mut Session, ()| {
                let d = s.ctx()?.create(new.name, new.device_type, new.runtime).map_err(|e| match e {
                    e @ sim_coresim::Error::Service { .. } => refused(err(e)),
                    e => err(e),
                })?;
                answer(&d)
            },
        ),
        (
            |_: &mut Session| simctl_found(),
            |s: &mut Session, ()| {
                let mut cmd = sim_apple_tooling::xcode_host::xcrun();
                cmd.arg("simctl");
                if let Some(set) = s.set()? {
                    cmd.arg("--set").arg(set);
                }
                cmd.args(["create", new.name, new.device_type, new.runtime]);
                let out = crate::memtools::run_command(cmd, "simctl create", LIMIT)?;
                if out.code != Some(0) {
                    return Err(refused(format!("simctl create: {}", out.stderr.trim())));
                }
                answer(&made(s, &out.stdout)?)
            },
        ),
    )
}

/// `clone` of `template` (shut down) on iOS by the path `backend` asks for.
pub(super) fn clone(s: &mut Session, p: &Value, template: &Device, name: &str) -> Result<Value, String> {
    let answer = |(d, relocated): (Device, Value)| {
        let mut out = serde_json::to_value(d.info()).map_err(err)?;
        out["relocated"] = relocated;
        Ok(out)
    };
    crate::backend::run(
        "clone",
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| s.ctx()?.can_clone().map_err(err),
            |s: &mut Session, ()| answer(clone_isolation::clone(s.ctx()?, template, name)?),
        ),
        (
            |_: &mut Session| simctl_found(),
            |s: &mut Session, ()| {
                let printed = simctl_within(template, "clone", &[Some("clone"), None, Some(name)], LIMIT)?;
                let d = made(s, &printed)?;
                answer(clone_isolation::isolate(s.ctx()?, template, d, name)?)
            },
        ),
    )
}

/// `boot` on iOS by the path `backend` asks for.
pub(super) fn boot(s: &mut Session, p: &Value) -> Result<Value, String> {
    crate::android::reject_android_hw("boot", p)?;
    // One deadline for the connect, the boot call and the wait (#2380).
    let called = Instant::now();
    // `backend` is for the boot itself here, with or without `ready: "ui"`.
    let wait_for = sim_core::boot_ready::Ready::parse(p.get("ready"))?;
    super::boot_connect(&super::Budget::new(called, super::boot_timeout(p)))?;
    crate::backend::run(
        "boot",
        Platform::Ios,
        p,
        s,
        |_| None,
        (|s: &mut Session| native_check(s, p, SimCall::Boot), |s: &mut Session, d: Device| boot_by(s, p, &d, wait_for, called, false)),
        (|s: &mut Session| stock_check(s, p), |s: &mut Session, d: Device| boot_by(s, p, &d, wait_for, called, true)),
    )
}

/// Boots `d` as `p` asks, through `simctl` when `stock`.
fn boot_by(
    s: &mut Session,
    p: &Value,
    d: &Device,
    wait_for: sim_core::boot_ready::Ready,
    called: Instant,
    stock: bool,
) -> Result<Value, String> {
    use super::ready;
    let ui = wait_for == sim_core::boot_ready::Ready::Ui;
    if ui {
        ready::supported(d)?;
    }
    let mut plan = super::boot_plan(p, 1, false, || super::build_shapers(&[d.info().runtime_id]))?;
    plan.stock = stock;
    plan.charged = called.elapsed();
    // A boot canceled on its way: the device this call started is shut down, by whoever let go of
    // the call when it runs apart from its caller (`methods::boot_one`), else here. One another
    // caller booted is left as it was.
    let launched = std::cell::Cell::new(false);
    let launching = || crate::progress::launching().inspect(|()| launched.set(true));
    let undo = |e: String| {
        if !launched.get() || crate::progress::caller_left() || !e.starts_with(crate::settle::CANCELED) {
            return e;
        }
        let _held = match crate::lease::hold_for_undo(Platform::Ios, &d.info().udid) {
            Ok(held) => held,
            Err(theirs) => return format!("{e}; this call had started it, but {theirs}, so it was left running"),
        };
        match super::shutdown_device(d) {
            Ok(()) => format!("{e}; this call had started it, so it was shut down"),
            Err(why) => format!("{e}; this call had started it, and shutting it down failed ({why})"),
        }
    };
    let mut timed = super::boot_device(d, &plan, &launching, &crate::progress::call_canceled).map_err(undo)?;
    // The device's saved camera links (#323): its feed and the device-wide injection.
    crate::camera::ios_booted(&mut crate::camera_host::Backend(s), &crate::camera_host::PROCESS, &d.info().udid);
    // `ready: "ui"` (#2485): then SpringBoard's screen readable, before the boot's deadline
    // (after the settle wait, when there is one): `settle {ready: "ui"}`'s wait, by the same
    // `backend`. A UI that isn't readable in time leaves the boot's result and adds
    // `ui_ready: false`, `ui_error` (as `settle` answers `settled: false`).
    if ui {
        let deadline = called + super::boot_timeout(p);
        let (set, udid) = (s.set()?, d.info().udid);
        let ui = ready::run_ui(
            p,
            (|| ready::native_check(d), || ready::native(set, &udid, deadline, called)),
            (|| ready::stock_check(d), || ready::stock(d, deadline, called)),
        )
        .map_err(|e| format!("{} booted, but {e}", d.info().name))?;
        if ready::not_ready(&ui).is_some() && crate::progress::call_canceled() {
            return Err(undo(format!(
                "{} after {} s",
                crate::settle::CANCELED_READING,
                crate::settle::round(called.elapsed().as_secs_f64())
            )));
        }
        ready::merge(&mut timed, ui);
        return Ok(timed);
    }
    // Without settle or a profile, `boot` answers as it always has.
    Ok(if plan.settle.is_some() || plan.profile.is_some() { timed } else { Value::Null })
}

/// `simctl boot`'s arguments (after the device) for `opts`: the launchd jobs it turns off and on.
fn boot_jobs(opts: &sim_coresim::BootOptions<'_>) -> Vec<String> {
    opts.jobs.iter().map(|(label, off)| format!("--{}Job={label}", if *off { "disabled" } else { "enabled" })).collect()
}

/// The environment `simctl boot` hands the device's launchd: its own, prefixed.
fn boot_env(opts: &sim_coresim::BootOptions<'_>) -> Vec<(String, String)> {
    opts.env.iter().map(|(k, v)| (format!("SIMCTL_CHILD_{k}"), v.clone())).collect()
}

/// Asks `simctl` to boot `d`, which returns once the service has started it. A device another
/// caller booted meanwhile is booted all the same.
pub(super) fn request_boot(d: &Device, opts: &sim_coresim::BootOptions<'_>, within: Duration) -> Result<(), String> {
    let mut cmd = super::simctl_for(d);
    cmd.arg("boot").arg(d.udid()).args(boot_jobs(opts)).envs(boot_env(opts));
    let out = crate::memtools::run_command(cmd, "simctl boot", within)?;
    if out.code != Some(0) && !matches!(d.state(), DeviceState::Booted | DeviceState::Booting) {
        return Err(format!("simctl boot: {}", out.stderr.trim()));
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simctl_boots_with_the_same_options() {
        let env = [("DYLD_INSERT_LIBRARIES".to_owned(), "/a b.dylib".to_owned())];
        let jobs = [("com.apple.chronod".to_owned(), true), ("com.apple.kept".to_owned(), false)];
        let opts = sim_coresim::BootOptions { env: &env, jobs: &jobs };
        assert_eq!(boot_jobs(&opts), ["--disabledJob=com.apple.chronod", "--enabledJob=com.apple.kept"]);
        assert_eq!(boot_env(&opts), [("SIMCTL_CHILD_DYLD_INSERT_LIBRARIES".to_owned(), "/a b.dylib".to_owned())]);
        let none = sim_coresim::BootOptions::default();
        assert!(boot_jobs(&none).is_empty() && boot_env(&none).is_empty());
    }
}
