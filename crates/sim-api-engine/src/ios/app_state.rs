//! An app's lifecycle on iOS (#2442), `crate::app_state`'s [`Lifecycle`] on a simulator, whose
//! processes are the host's. Two paths (#2428):
//!
//! - native: the app's process found in the device's `launchd_sim` tree by its launchd label
//!   (libproc), suspended when it is stopped by a signal (`SSTOP`), in front by `foreground`'s
//!   native read; Home through the device's HID; signals with `kill(2)`, its label checked again
//!   right before so a reused pid is never signaled.
//! - stock: the app's job in `simctl spawn <udid> launchctl list`, suspended when the host's `ps -o
//!   stat=` says stopped (`T`), in front by `foreground`'s stock read; signals with `simctl spawn <udid> launchctl kill`.
//!   simctl has no Home, so `background_app` has no stock path.
//!
//! Neither can see RunningBoard's suspension of a background app (measured on iOS 27.2: its
//! threads read waiting or runnable, `ps` shows `S` or `R`, and `launchctl procinfo` prints
//! `stopped` for SpringBoard too), so an app RunningBoard suspended reads `background` with
//! `suspended: null`; only a process stopped by a signal (a parked device's) reads `suspended`.
//! Both find the crash report among the host's `.ips` files of the device by its bundle and pid.

use std::time::{Duration, Instant};

use serde_json::Value;
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_coresim::Device;
use sim_guest::app_state::{self as app, Clock, CrashSignal, State};

use super::{Session, device_tree, foreground, foreground_stock, foreground_stock_check, simctl_for, stock_read};
use crate::app_state::{Lifecycle, Read, Request};
use crate::params::need_str;

/// SIGKILL's number (on every platform).
const SIGKILL: i32 = 9;

/// Runs `method` on an iOS device by the path `backend` asks for.
pub(super) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let request = Request::parse(method, p)?;
    let bundle = need_str(p, "bundle_id")?.to_owned();
    crate::backend::run(
        method,
        Platform::Ios,
        p,
        s,
        |_| None,
        (
            |s: &mut Session| booted(s.device(p)?),
            |s: &mut Session, d: Device| request.run(&mut Native { s, d: &d, p, bundle: &bundle }, &bundle),
        ),
        (
            |s: &mut Session| foreground_stock_check(s, p),
            |_: &mut Session, d: Device| request.run(&mut Stock { d: &d, bundle: &bundle }, &bundle),
        ),
    )
}

fn booted(d: Device) -> Result<Device, String> {
    if d.state() != DeviceState::Booted {
        return Err(format!("{} isn't booted; boot it first", d.info().name));
    }
    Ok(d)
}

/// The front app of a `foreground` answer is `bundle`; a read that couldn't name one is an error,
/// not "behind".
fn in_front(answer: &Value, bundle: &str) -> Result<bool, String> {
    match answer["bundle_id"].as_str() {
        Some(front) => Ok(front == bundle),
        None => Err(format!("can't tell whether {bundle} is in front: the foreground read named no app")),
    }
}

/// The state of an app with process `pid` (`None`: none), `suspended` as read, asking `front`
/// only when that matters (a running app that isn't suspended).
fn state_of(pid: Option<i32>, suspended: Option<bool>, front: impl FnOnce() -> Result<bool, String>) -> Result<Read, String> {
    let Some(pid) = pid else { return Ok((State::Terminated, None, None)) };
    if suspended == Some(true) {
        return Ok((State::Suspended, Some(pid), Some(true)));
    }
    Ok((app::classify(Some(pid), front()?, suspended), Some(pid), suspended))
}

/// The host's `.ips` report of `bundle`'s process `pid` on device `udid`, newest first.
fn report(udid: &str, bundle: &str, pid: i32) -> Option<String> {
    sim_debug::storage::crash_reports(udid)
        .into_iter()
        .take(20)
        .find(|path| std::fs::read_to_string(path).is_ok_and(|text| app::ips_of(&text, bundle, pid)))
}

/// The native path.
struct Native<'a> {
    s: &'a mut Session,
    d: &'a Device,
    p: &'a Value,
    bundle: &'a str,
}

/// Signals `pid` with `kill` only when `still_app` says, right before, that it is still
/// `bundle`'s process: a pid that exited and was reused since the read (by SpringBoard, a daemon
/// of the device) is never signaled.
fn guarded(
    pid: i32,
    bundle: &str,
    still_app: impl FnOnce() -> Result<bool, String>,
    kill: impl FnOnce(i32) -> Result<(), String>,
) -> Result<(), String> {
    if !still_app()? {
        return Err(app::reused(bundle, pid));
    }
    kill(pid)
}

impl Native<'_> {
    /// Whether `pid` is `bundle`'s app process: its launchd label (`XPC_SERVICE_NAME`).
    fn is_app(&self, pid: i32) -> bool {
        sim_coresim::procs::procargs(pid)
            .and_then(|buf| sim_debug::process::ProcArgs::parse(&buf))
            .is_some_and(|a| a.var("XPC_SERVICE_NAME").is_some_and(|l| crate::memtools::is_app_label(l, self.bundle)))
    }

    /// The app's pid among the device's processes, by its launchd label.
    fn pid(&self) -> Result<Option<i32>, String> {
        let tree = device_tree(&self.d.info().udid)?;
        Ok(tree.into_iter().find(|&pid| self.is_app(pid)))
    }

    /// `kill(2)` of `pid` once it is checked again, right before, to be a process of this device
    /// (in its `launchd_sim` tree) with the app's launchd label.
    fn send(&self, pid: i32, signal: i32) -> Result<(), String> {
        let still_app = || Ok(device_tree(&self.d.info().udid)?.contains(&pid) && self.is_app(pid));
        guarded(pid, self.bundle, still_app, |pid| {
            sim_coresim::procs::signal(pid, signal).map_err(|e| format!("kill -{signal} {pid}: {e}"))
        })
    }
}

impl Clock for Native<'_> {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

impl Lifecycle for Native<'_> {
    fn read(&mut self) -> Result<Read, String> {
        let pid = self.pid()?;
        // Stopped by a signal (a parked device): RunningBoard's own suspension isn't readable here.
        let suspended = pid.and_then(sim_coresim::procs::park_row).and_then(|r| r.stopped.then_some(true));
        let (s, d, bundle) = (&*self.s, self.d, self.bundle);
        state_of(pid, suspended, || in_front(&foreground(s, d)?, bundle))
    }

    fn running_pid(&mut self) -> Result<Option<i32>, String> {
        Native::pid(self)
    }

    fn home(&mut self) -> Result<(), String> {
        super::call(self.s, "button", &home_params(self.p)).map(|_| ())
    }

    fn kill_backgrounded(&mut self, pid: i32) -> Result<(), String> {
        self.send(pid, SIGKILL)
    }

    fn signal(&mut self, pid: i32, signal: CrashSignal) -> Result<(), String> {
        self.send(pid, signal.darwin())
    }

    fn report_of(&mut self, pid: i32) -> Result<Option<String>, String> {
        Ok(report(&self.d.info().udid, self.bundle, pid))
    }

    fn kill_name(&self) -> &'static str {
        "SIGKILL"
    }
}

/// The stock path: `simctl spawn` and the host's `ps`.
struct Stock<'a> {
    d: &'a Device,
    bundle: &'a str,
}

impl Stock<'_> {
    /// The app's launchd job: its label and pid (`None`: not running).
    fn job(&self) -> Result<Option<(String, Option<i32>)>, String> {
        let mut list = simctl_for(self.d);
        list.args(["spawn", &self.d.info().udid, "launchctl", "list"]);
        Ok(app::launchd_job(&stock_read(list, "simctl spawn launchctl list")?, self.bundle))
    }

    /// `launchctl kill <signal> <the app's service>` in the device.
    fn launchctl_kill(&self, signal: &str) -> Result<(), String> {
        let Some((label, Some(_))) = self.job()? else {
            return Err(format!("{} isn't running", self.bundle));
        };
        // A simulator's apps run in its launchd's user domain, the host user's uid.
        let target = format!("user/{}/{label}", rustix::process::getuid().as_raw());
        let mut kill = simctl_for(self.d);
        kill.args(["spawn", &self.d.info().udid, "launchctl", "kill", signal, &target]);
        stock_read(kill, "simctl spawn launchctl kill").map(|_| ())
    }
}

impl Clock for Stock<'_> {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

impl Lifecycle for Stock<'_> {
    fn read(&mut self) -> Result<Read, String> {
        let pid = self.job()?.and_then(|(_, pid)| pid);
        let suspended = match pid {
            Some(pid) => {
                let mut ps = std::process::Command::new("/bin/ps");
                ps.args(["-o", "stat=", "-p", &pid.to_string()]);
                // ps exits 1 when the pid has exited since: nothing printed, read as unknown.
                crate::memtools::run_command(ps, "ps", Duration::from_secs(10)).ok().and_then(|out| app::ps_stopped(&out.stdout))
            }
            None => None,
        };
        let (d, bundle) = (self.d, self.bundle);
        state_of(pid, suspended, || in_front(&foreground_stock(d)?, bundle))
    }

    /// The job's pid alone: no `ps`, no front read (#3188).
    fn running_pid(&mut self) -> Result<Option<i32>, String> {
        Ok(self.job()?.and_then(|(_, pid)| pid))
    }

    fn home(&mut self) -> Result<(), String> {
        Err("simctl has no Home button: background_app has no stock path on iOS".into())
    }

    fn kill_backgrounded(&mut self, _pid: i32) -> Result<(), String> {
        self.launchctl_kill("SIGKILL")
    }

    fn signal(&mut self, _pid: i32, signal: CrashSignal) -> Result<(), String> {
        self.launchctl_kill(signal.name())
    }

    fn report_of(&mut self, pid: i32) -> Result<Option<String>, String> {
        Ok(report(&self.d.info().udid, self.bundle, pid))
    }

    fn kill_name(&self) -> &'static str {
        "`launchctl kill SIGKILL`"
    }
}

/// `button`'s parameters for the Home press `background_app` makes: the caller's device and set,
/// without the `backend` that picked this path (`button` on iOS has one path and refuses it).
fn home_params(p: &Value) -> Value {
    let mut sub = p.clone();
    if let Some(o) = sub.as_object_mut() {
        o.remove("backend");
    }
    sub["button"] = Value::from("home");
    sub
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_suspended_app_is_never_asked_whether_it_is_in_front() {
        let asked = |_: ()| -> Result<bool, String> { panic!("front read") };
        assert_eq!(state_of(Some(7), Some(true), || asked(())), Ok((State::Suspended, Some(7), Some(true))));
        assert_eq!(state_of(None, None, || asked(())), Ok((State::Terminated, None, None)));
        assert_eq!(state_of(Some(7), Some(false), || Ok(true)), Ok((State::Foreground, Some(7), Some(false))));
        assert_eq!(state_of(Some(7), None, || Ok(false)), Ok((State::Background, Some(7), None)));
        assert!(state_of(Some(7), None, || Err("helper".into())).is_err());
    }

    #[test]
    fn a_pid_that_is_no_longer_the_apps_is_not_signaled() {
        let mut sent = Vec::new();
        // Reused between the read and the signal: another process of the device (SpringBoard) has it.
        let e = guarded(
            4321,
            "dev.simee.tiny",
            || Ok(false),
            |pid| {
                sent.push(pid);
                Ok(())
            },
        )
        .expect_err("reused");
        assert!(e.contains("pid 4321") && e.contains("reused") && e.contains("nothing was signaled"), "{e}");
        assert!(sent.is_empty());
        // A check that can't be made signals nothing either.
        assert!(
            guarded(
                4321,
                "dev.simee.tiny",
                || Err("libproc".into()),
                |pid| {
                    sent.push(pid);
                    Ok(())
                }
            )
            .is_err()
        );
        assert!(sent.is_empty());
        assert_eq!(
            guarded(
                4321,
                "dev.simee.tiny",
                || Ok(true),
                |pid| {
                    sent.push(pid);
                    Ok(())
                }
            ),
            Ok(())
        );
        assert_eq!(sent, [4321]);
    }

    #[test]
    fn the_home_press_drops_the_backend_that_picked_this_path() {
        let sub = home_params(&json!({"device": "booted", "bundle_id": "dev.simee.tiny", "backend": "native"}));
        assert_eq!(sub, json!({"device": "booted", "bundle_id": "dev.simee.tiny", "button": "home"}));
    }

    #[test]
    fn a_foreground_read_that_names_no_app_is_an_error() {
        assert_eq!(in_front(&json!({"bundle_id": "com.apple.springboard"}), "dev.simee.tiny"), Ok(false));
        assert_eq!(in_front(&json!({"bundle_id": "dev.simee.tiny"}), "dev.simee.tiny"), Ok(true));
        assert!(in_front(&json!({"bundle_id": null}), "dev.simee.tiny").is_err());
    }
}
