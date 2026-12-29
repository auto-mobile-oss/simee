//! The device's `launchctl`, through simee's in-device helper when it can answer (#2740).
//!
//! Each in-device `launchctl` is a spawn of about 200 ms (iOS 27.2), almost all of it starting a
//! program in the device; a profile's undo is 80 of them and its re-apply 163. The helper
//! (`sim_coresim::LaunchctlHelper`, built for the device's simulator SDK on first use and cached by
//! its source) is started once per device and kept for this process's life, and answers the
//! calls `sim_core::launchctl_helper::served` names in well under a millisecond each.
//!
//! Every failure falls back to spawning `launchctl` exactly as before: a helper that can't be
//! built or started (a runtime without the symbols is `Unavailable`), a call it leaves to
//! `launchctl`, and a call that fails on it (the helper is dropped and the next call starts a new
//! one; a helper found dead before a call, the device having rebooted, is restarted at once). A
//! start that failed, or a call that timed out (the device may be wedged), isn't tried again for
//! 30 s (`launchctl_slot::RETRY_AFTER`). A call that passes environment
//! variables is always a real `launchctl`: that is how a library's load is checked before it is
//! inserted (`launchd_env::insert`), and only a new process loads it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use sim_coresim::{Device, LaunchctlHelper};

use crate::launchctl_slot::{Ask, Failure, Slot, route, through};
use crate::params::err;

impl Ask for LaunchctlHelper {
    fn alive(&mut self) -> bool {
        LaunchctlHelper::alive(self)
    }

    fn ask(&mut self, args: &[String], within: Duration) -> Result<Option<(String, String)>, Failure> {
        self.run(args, within).map_err(|_| if self.timed_out() { Failure::Timeout } else { Failure::Exited })
    }
}

/// One device's shared slot.
type Shared = Arc<Mutex<Slot<LaunchctlHelper>>>;

/// `udid`'s slot: one per device this process ever asked.
fn slot(udid: &str) -> Shared {
    static SLOTS: OnceLock<Mutex<HashMap<String, Shared>>> = OnceLock::new();
    let mut slots = SLOTS.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner);
    slots.entry(udid.to_owned()).or_default().clone()
}

/// The helper built for `device`'s simulator SDK (cached by its source).
fn program(device: &Device) -> Result<PathBuf, String> {
    built(sim_netshape::Sdk::for_runtime(&device.info().runtime_id)?)
}

pub(crate) fn built(sdk: sim_netshape::Sdk) -> Result<PathBuf, String> {
    sim_netshape::c_tool(sdk, "launchctl-helper", sim_coresim::LAUNCHCTL_SOURCE, &[])
}

/// `args` on `device`'s helper, kept or started; `None` when the call is `launchctl`'s.
pub(crate) fn helped(device: &Device, args: &[String], within: Duration) -> Option<(String, String)> {
    if !sim_core::launchctl_helper::served(args) {
        return None;
    }
    let slot = slot(&device.info().udid);
    let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let start = || program(device).and_then(|p| LaunchctlHelper::start(device, &p).map_err(err));
    through(&mut slot, start, args, within, Instant::now())
}

/// The device's `launchctl` (the runtime's, see AGENTS.md) with `args` and `env` added, within
/// `within`: its stdout and stderr. Answered by the device's helper when it can, else spawned.
pub(crate) fn run(device: &Device, args: &[String], env: &[(String, String)], within: Duration) -> Result<(String, String), String> {
    route(
        args,
        env,
        |args| helped(device, args, within),
        || device.exec_within("launchctl", args, env, within).map(|o| (o.stdout, o.stderr)).map_err(err),
    )
}
