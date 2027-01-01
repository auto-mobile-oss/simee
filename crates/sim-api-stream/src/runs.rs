//! The `host_app` runs of this process whose frames others can have (#6477): each is a device by the name it was given, for
//! the calls that record or stream a screen, as long as it runs.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_encode::run_frames::RunFrames;

use crate::{RUN_PREFIX, Target};

struct Run {
    target: Target,
    frames: Arc<RunFrames>,
}

static RUNS: LazyLock<Mutex<HashMap<String, Run>>> = LazyLock::new(Mutex::default);

fn runs() -> MutexGuard<'static, HashMap<String, Run>> {
    RUNS.lock().unwrap_or_else(|p| p.into_inner())
}

/// Others can have the run's frames until this is dropped.
#[derive(Debug)]
pub struct Shown(String);

impl Shown {
    /// The device id the run goes by.
    pub fn device(&self) -> &str {
        &self.0
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        runs().remove(&self.0);
    }
}

/// Shows the frames of a run as the device `host-app-<name>`.
pub fn show(platform: Platform, name: &str, screen: (u32, u32), frames: Arc<RunFrames>) -> Result<Shown, String> {
    let known = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if name.is_empty() || name.len() > 64 || !name.chars().all(known) {
        return Err(format!("a run's name has 1 to 64 letters, digits, dots, dashes and underscores, not `{name}`"));
    }
    let id = format!("{RUN_PREFIX}{name}");
    let mut runs = runs();
    if runs.contains_key(&id) {
        return Err(format!("a run named `{name}` is there already"));
    }
    let target =
        Target { platform, udid: id.clone(), name: id.clone(), state: DeviceState::Booted, avd_dir: None, screen: Some(screen), set: None };
    runs.insert(id.clone(), Run { target, frames });
    Ok(Shown(id))
}

/// The run that goes by `device`: `None` when that is no run's id, an error when the run isn't there (any more).
pub(crate) fn find(device: &str) -> Option<Result<Target, String>> {
    device.strip_prefix(RUN_PREFIX)?;
    Some(
        runs()
            .get(device)
            .map(|r| r.target.clone())
            .ok_or_else(|| format!("no `host_app` run named `{device}` in this simee: it has ended, or runs in another process")),
    )
}

/// The run's frames, for a source of the host's encoder: a Linux build without one has no use for them.
#[cfg_attr(not(any(target_os = "macos", all(target_os = "linux", feature = "openh264"))), allow(dead_code))]
pub(crate) fn frames(device: &str) -> Option<Arc<RunFrames>> {
    runs().get(device).map(|r| r.frames.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_a_device_while_it_is_shown() {
        let frames = || Arc::new(RunFrames::new(64, 64).expect("a ring").0);
        let shown = show(Platform::Ios, "one", (64, 64), frames()).expect("shown");
        assert_eq!(shown.device(), "host-app-one");
        let found = find("host-app-one").expect("a run's id").expect("there");
        assert_eq!((found.platform, found.state), (Platform::Ios, DeviceState::Booted));
        assert!(show(Platform::Android, "one", (64, 64), frames()).expect_err("taken").contains("already"));
        assert!(show(Platform::Android, "../one", (64, 64), frames()).is_err(), "it names a directory of recordings");
        assert!(super::frames("host-app-one").is_some());
        drop(shown);
        assert!(find("host-app-one").expect("a run's id").expect_err("gone").contains("ended"));
        assert!(find("emulator-5554").is_none());
    }
}
