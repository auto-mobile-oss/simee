//! Shutdowns a front end asked for, shown before any scan says so (#1462).
//!
//! A shutdown takes a moment to land: the emulator or the simulator service tears the device down,
//! then the next scan (every 2 s in the desktop) sees it gone. A front end that waits for that scan
//! shows a running device for seconds after the click, and every view keyed on the device's state
//! (the list, the stage, split panes, pop-outs, linked devices) lags with it. [`Stopping`] lets it
//! change the state at the click instead: the device reads "Shutting Down" from that frame on,
//! "Shutdown" the moment the stop is done, and a scan taken before the stop landed (which still
//! says Booted) never puts it back. The scan is the truth again once it agrees, the user boots the
//! device, or the entry outlives its limit (a stop that never finished, a scan that never came).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::device::{DeviceInfo, DeviceState};

/// How long a stop under way is shown as stopping without a scan agreeing: past the slowest
/// shutdown path (an iOS device's CarPlay hook, up to ~30 s, then the service's own).
pub const STOPPING_LIMIT: Duration = Duration::from_secs(60);

/// How long a finished stop is shown as stopped while scans still say Booted: a scan already
/// running when the stop finished reports the device as it was.
pub const STOPPED_LIMIT: Duration = Duration::from_secs(10);

/// One device's stop: the state shown, since when, and the state it had before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    shown: DeviceState,
    since: Instant,
    was: DeviceState,
}

/// The devices whose stop a front end started, by UDID or AVD name.
#[derive(Clone, Debug, Default)]
pub struct Stopping {
    devices: BTreeMap<String, Entry>,
}

impl Stopping {
    /// A stop of `udid`, in state `was`, started at `now`: it shows as shutting down until
    /// [`Stopping::finished`].
    pub fn start(&mut self, udid: &str, was: DeviceState, now: Instant) {
        self.devices.insert(udid.to_owned(), Entry { shown: DeviceState::ShuttingDown, since: now, was });
    }

    /// `udid`'s stop ended at `now`: stopped when it worked. A failed one is forgotten and returns
    /// the state the device had when it started (it still runs: show that until the next scan).
    pub fn finished(&mut self, udid: &str, worked: bool, now: Instant) -> Option<DeviceState> {
        if worked {
            let was = self.devices.get(udid).map_or(DeviceState::Booted, |e| e.was);
            self.devices.insert(udid.to_owned(), Entry { shown: DeviceState::Shutdown, since: now, was });
            None
        } else {
            self.devices.remove(udid).map(|e| e.was)
        }
    }

    /// Forgets `udid` (it's being booted again): the scan's state is the one shown.
    pub fn forget(&mut self, udid: &str) {
        self.devices.remove(udid);
    }

    /// Whether `udid` has a stop shown.
    pub fn contains(&self, udid: &str) -> bool {
        self.devices.contains_key(udid)
    }

    /// The state shown for `udid` while its stop is, if any.
    pub fn shown(&self, udid: &str) -> Option<DeviceState> {
        self.devices.get(udid).map(|e| e.shown)
    }

    /// Whether no stop is shown.
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Puts the stops shown onto `devices` (a scan's list, or the list shown) at `now`, and drops
    /// the entries that are done: a device the list says is down or no longer lists, and an entry
    /// past its limit. Returns whether any device's state changed.
    pub fn overlay(&mut self, devices: &mut [DeviceInfo], now: Instant) -> bool {
        self.overlay_scan(devices, now, None)
    }

    /// [`Stopping::overlay`] for a scan that began at `began` (`None` for a list that isn't a
    /// scan). A finished stop's entry is dropped once a scan that began after the stop finished
    /// says the device is Booting or Booted: the device was booted elsewhere (the CLI, the farm,
    /// simctl) and the scan is the truth. A scan that began earlier is stale and never does.
    pub fn overlay_scan(&mut self, devices: &mut [DeviceInfo], now: Instant, began: Option<Instant>) -> bool {
        let mut changed = false;
        self.devices.retain(|udid, e| {
            let limit = if e.shown == DeviceState::Shutdown { STOPPED_LIMIT } else { STOPPING_LIMIT };
            if now.saturating_duration_since(e.since) > limit {
                return false;
            }
            let Some(d) = devices.iter_mut().find(|d| &d.udid == udid) else { return false };
            match d.state {
                // Down by the list's own account: nothing left to show.
                DeviceState::Shutdown | DeviceState::Creating | DeviceState::Unknown => false,
                // Booting or booted again after the stop finished, by a scan that began after it:
                // booted elsewhere, so the scan is the truth. A scan that began earlier is stale.
                DeviceState::Booted | DeviceState::Booting if e.shown == DeviceState::Shutdown && began.is_some_and(|b| b > e.since) => {
                    false
                }
                // The service's own "Shutting Down" while the stop runs: keep it until it's done.
                DeviceState::Booted | DeviceState::Booting | DeviceState::ShuttingDown => {
                    changed |= d.state != e.shown;
                    d.state = e.shown;
                    true
                }
            }
        });
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Platform;

    fn device(udid: &str, state: DeviceState) -> DeviceInfo {
        DeviceInfo {
            udid: udid.into(),
            name: udid.into(),
            state,
            runtime_id: String::new(),
            device_type_id: String::new(),
            available: true,
            platform: Platform::Android,
            form_factor: None,
            sub_platform: None,
            runner: None,
            physical: false,
        }
    }

    fn states(devices: &[DeviceInfo]) -> Vec<DeviceState> {
        devices.iter().map(|d| d.state).collect()
    }

    #[test]
    fn a_stop_shows_at_once_and_a_stale_scan_does_not_undo_it() {
        let t0 = Instant::now();
        let mut s = Stopping::default();
        let mut shown = vec![device("a", DeviceState::Booted), device("b", DeviceState::Booted)];
        s.start("a", DeviceState::Booted, t0);
        assert!(s.overlay(&mut shown, t0), "the click changes the row");
        assert_eq!(states(&shown), [DeviceState::ShuttingDown, DeviceState::Booted], "only the device stopped");
        // A scan from before the stop landed.
        let mut scan = vec![device("a", DeviceState::Booted), device("b", DeviceState::Booted)];
        s.overlay(&mut scan, t0 + Duration::from_secs(2));
        assert_eq!(scan[0].state, DeviceState::ShuttingDown);
        // The stop finished: stopped at once, and a scan still saying Booted keeps it so.
        s.finished("a", true, t0 + Duration::from_secs(3));
        assert!(s.overlay(&mut shown, t0 + Duration::from_secs(3)));
        assert_eq!(shown[0].state, DeviceState::Shutdown);
        let mut late = vec![device("a", DeviceState::Booted)];
        s.overlay(&mut late, t0 + Duration::from_secs(4));
        assert_eq!(late[0].state, DeviceState::Shutdown);
        assert!(s.contains("a"));
    }

    #[test]
    fn a_scan_that_agrees_ends_the_entry() {
        let t0 = Instant::now();
        let mut s = Stopping::default();
        s.start("a", DeviceState::Booted, t0);
        let mut scan = vec![device("a", DeviceState::Shutdown)];
        assert!(!s.overlay(&mut scan, t0), "already down: nothing to change");
        assert!(s.is_empty());
        // Gone from the list (deleted meanwhile) ends it too.
        s.start("a", DeviceState::Booted, t0);
        s.overlay(&mut [], t0);
        assert!(s.is_empty());
    }

    #[test]
    fn the_services_own_shutting_down_is_kept_until_down() {
        let t0 = Instant::now();
        let mut s = Stopping::default();
        s.start("a", DeviceState::Booted, t0);
        let mut scan = vec![device("a", DeviceState::ShuttingDown)];
        assert!(!s.overlay(&mut scan, t0));
        assert!(s.contains("a"));
    }

    #[test]
    fn a_failed_stop_hands_back_to_the_scan() {
        let t0 = Instant::now();
        let mut s = Stopping::default();
        s.start("a", DeviceState::Booted, t0);
        assert_eq!(s.finished("a", false, t0), Some(DeviceState::Booted), "what to show again");
        let mut scan = vec![device("a", DeviceState::Booted)];
        assert!(!s.overlay(&mut scan, t0));
        assert_eq!(scan[0].state, DeviceState::Booted, "still running: the list says so");
    }

    #[test]
    fn entries_expire() {
        let t0 = Instant::now();
        let mut s = Stopping::default();
        s.start("a", DeviceState::Booted, t0);
        let mut scan = vec![device("a", DeviceState::Booted)];
        s.overlay(&mut scan, t0 + STOPPING_LIMIT + Duration::from_secs(1));
        assert_eq!(scan[0].state, DeviceState::Booted, "a stop that never finished stops hiding the device");
        assert!(s.is_empty());
        assert_eq!(s.finished("a", true, t0), None);
        let mut scan = vec![device("a", DeviceState::Booted)];
        s.overlay(&mut scan, t0 + STOPPED_LIMIT + Duration::from_secs(1));
        assert_eq!(scan[0].state, DeviceState::Booted, "booted again elsewhere");
    }

    #[test]
    fn forget_shows_the_scan_again() {
        let t0 = Instant::now();
        let mut s = Stopping::default();
        s.finished("a", true, t0);
        assert_eq!(s.shown("a"), Some(DeviceState::Shutdown));
        s.forget("a");
        let mut scan = vec![device("a", DeviceState::Booting)];
        s.overlay(&mut scan, t0);
        assert_eq!(scan[0].state, DeviceState::Booting);
    }

    #[test]
    fn a_device_booted_elsewhere_after_the_stop_reads_as_it_is() {
        let t0 = Instant::now();
        let mut s = Stopping::default();
        s.finished("a", true, t0);
        // A scan that began before the stop finished still says Booted: it stays Shutdown.
        let mut stale = vec![device("a", DeviceState::Booted)];
        s.overlay_scan(&mut stale, t0 + Duration::from_secs(1), Some(t0 - Duration::from_secs(1)));
        assert_eq!(stale[0].state, DeviceState::Shutdown);
        // A stale scan that says Booting (stopped mid-boot) doesn't bring it back either.
        let mut stale_booting = vec![device("a", DeviceState::Booting)];
        s.overlay_scan(&mut stale_booting, t0 + Duration::from_secs(1), Some(t0 - Duration::from_secs(1)));
        assert_eq!(stale_booting[0].state, DeviceState::Shutdown);
        // One that began after says Booting: the entry goes at once.
        let mut booting = vec![device("a", DeviceState::Booting)];
        assert!(!s.overlay_scan(&mut booting, t0 + Duration::from_secs(2), Some(t0 + Duration::from_secs(1))));
        assert_eq!(booting[0].state, DeviceState::Booting);
        assert!(s.is_empty());
        // And Booted from a scan that began after the stop finished.
        s.finished("a", true, t0);
        let mut up = vec![device("a", DeviceState::Booted)];
        s.overlay_scan(&mut up, t0 + Duration::from_secs(3), Some(t0 + Duration::from_secs(2)));
        assert_eq!(up[0].state, DeviceState::Booted);
        assert!(s.is_empty());
        // A stop still under way is not a finished one: Booting keeps showing it.
        s.start("a", DeviceState::Booted, t0);
        let mut mid = vec![device("a", DeviceState::Booting)];
        s.overlay_scan(&mut mid, t0, Some(t0 + Duration::from_secs(1)));
        assert_eq!(mid[0].state, DeviceState::ShuttingDown);
    }
}
