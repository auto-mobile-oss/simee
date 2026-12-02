//! Xcode 27's `dtuhidd` input switch (#1177): what it does to simee's input, how simee notices,
//! and how it is repaired. No I/O: `sim-api` reads the flag and runs the repair.
//!
//! From Xcode 27, CoreSimulator puts `dtuhidd` (a UniversalHID daemon) and its own `SimulatorHID`
//! into every runtime it boots. `SimulatorHID`, inside the device's `backboardd`, watches the
//! Darwin notification [`ACTIVE`]: when its state turns non-zero (Device Hub sets it) it
//! disconnects the legacy services the Indigo HID messages reach. Measured on iOS 27.2 (24B8117,
//! CoreSimulator 1174.21, 2026-12-01; docs/ios-versions.md "dtuhidd"): with the flag set right
//! after boot, the external keyboard and the main screen's touch service were disconnected, and
//! taps kept doing nothing (each tap logged "Connecting dtuhidd-suppressed service due to IndigoHID
//! event", but no touch arrived) while `tap` reported success; `home` kept working (the buttons
//! service isn't one of them). Clearing the flag alone didn't bring touches back; restarting
//! `backboardd` did. So simee reads the flag before input and refuses the input it drops
//! ([`affects`]) with an error that says what happened, or repairs first when the caller asks
//! ([`decide`]).

use std::time::{Duration, Instant};

use serde::Serialize;

/// The Darwin notification whose state says the device's input goes through `dtuhidd`.
pub const ACTIVE: &str = "com.apple.coredevice.dtuhidd.active";

/// How long a read of the flag is trusted: input calls come many per second, and the flag changes
/// when a person opens Device Hub.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// `backboardd`'s launchd service in the device, restarted by the repair: it owns `SimulatorHID`,
/// and a new one connects every legacy service again.
pub const BACKBOARDD: &str = "system/com.apple.backboardd";

/// Posted by SpringBoard when it has started. A `backboardd` restart restarts SpringBoard too, and
/// touches sent before this are lost (measured: a tap 6 s after the restart did nothing, one at
/// 9 s worked, and this was posted at 7 s).
pub const SPRINGBOARD_STARTED: &str = "com.apple.springboard.finishedstartup";

/// The longest the repair waits for SpringBoard to start again.
pub const REPAIR_TIMEOUT: Duration = Duration::from_secs(30);

/// The pause after SpringBoard says it has started, before input is sent: a tap 1 s after the
/// notification was still lost; one 3 s after it arrived.
pub const REPAIR_SETTLE: Duration = Duration::from_millis(3000);

/// Whether a notification state means `dtuhidd` is active.
pub fn is_active(state: u64) -> bool {
    state != 0
}

/// One device's last read of the flag, reused for [`CHECK_INTERVAL`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Probe {
    last: Option<(Instant, bool)>,
}

impl Probe {
    /// The flag as last read, while that read is still fresh at `now`.
    pub fn cached(&self, now: Instant) -> Option<bool> {
        self.last.filter(|(at, _)| now.saturating_duration_since(*at) < CHECK_INTERVAL).map(|(_, active)| active)
    }

    /// Remembers a read made at `now`.
    pub fn record(&mut self, now: Instant, active: bool) {
        self.last = Some((now, active));
    }

    /// Forgets the read (after a repair, or when the device changes), so the next input reads again.
    pub fn forget(&mut self) {
        self.last = None;
    }
}

/// What an input call does about the flag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The flag is clear (or couldn't be read: an older CoreSimulator has no such state): send.
    Send,
    /// The flag is set and the caller asked for `repair_input`: repair, then send.
    Repair,
    /// The flag is set: refuse, with the error to return.
    Refuse(String),
}

/// Whether the switch drops input method `method`'s HID messages. Buttons go through
/// `MainScreenButtonsService`, which the switch leaves connected (`home` worked with the flag set
/// on iOS 27.2); touches, keys and everything else are refused while it is set (touches and keys
/// measured dropped, the rest not measured and treated alike).
pub fn affects(method: &str) -> bool {
    method != "button"
}

/// What to do before sending input to device `udid`, given the flag (`None`: it couldn't be read),
/// whether the switch drops this input ([`affects`]) and whether the call asked to repair
/// (`repair: true`, honored for any input while the flag is set).
pub fn decide(udid: &str, active: Option<bool>, affected: bool, repair: bool) -> Decision {
    match (active, affected, repair) {
        (Some(true), _, true) => Decision::Repair,
        (Some(true), true, false) => Decision::Refuse(blocked(udid)),
        _ => Decision::Send,
    }
}

/// The error an input call returns while the flag is set.
pub fn blocked(udid: &str) -> String {
    format!(
        "input to {udid} would be dropped: its input switched to dtuhidd ({ACTIVE} is set, as Xcode 27's Device Hub does), \
         which disconnects the legacy HID services simee's touches and keys go through. Run `simee repair-input {udid}` \
         (API: repair_input; it restarts the device's backboardd and SpringBoard, about 10 s), or pass repair: true to \
         repair before this input"
    )
}

/// The device's input path, as `info` and `repair_input` report it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputStatus {
    /// Whether `dtuhidd` is active (`None`: the simulator service couldn't say).
    pub dtuhidd_active: Option<bool>,
    /// `legacy` (simee's input arrives), `dtuhidd` (it is dropped until repaired) or `unknown`.
    pub path: &'static str,
    /// What to do, when something needs doing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The status for a flag read as `active`.
pub fn status(udid: &str, active: Option<bool>) -> InputStatus {
    match active {
        Some(true) => InputStatus { dtuhidd_active: Some(true), path: "dtuhidd", note: Some(blocked(udid)) },
        Some(false) => InputStatus { dtuhidd_active: Some(false), path: "legacy", note: None },
        None => InputStatus { dtuhidd_active: None, path: "unknown", note: None },
    }
}

/// The steps of a repair, in order (serve-sim's `repair-input`, with a wait it doesn't have).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Set [`ACTIVE`]'s state to 0.
    Clear,
    /// Post [`ACTIVE`], so its watchers read the new state.
    Post,
    /// Start waiting for [`SPRINGBOARD_STARTED`] (before the restart, so the post isn't missed).
    Watch,
    /// `launchctl kickstart -k` [`BACKBOARDD`].
    Restart,
    /// Wait for [`SPRINGBOARD_STARTED`] (at most [`REPAIR_TIMEOUT`]), then [`REPAIR_SETTLE`].
    Settle,
}

/// The repair's steps.
pub const REPAIR: [Step; 5] = [Step::Clear, Step::Post, Step::Watch, Step::Restart, Step::Settle];

/// `launchctl kickstart -k` on `backboardd`: the arguments for the device's own `launchctl`.
pub fn restart_args() -> Vec<String> {
    ["kickstart", "-k", BACKBOARDD].map(str::to_owned).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "EEECE228-FC90-4A52-896B-94AEBAFE1314";

    #[test]
    fn any_non_zero_state_is_active() {
        assert!(!is_active(0));
        assert!(is_active(1));
        assert!(is_active(u64::MAX));
    }

    #[test]
    fn a_read_is_reused_for_the_interval_and_then_read_again() {
        let t0 = Instant::now();
        let mut probe = Probe::default();
        assert_eq!(probe.cached(t0), None);
        probe.record(t0, true);
        assert_eq!(probe.cached(t0), Some(true));
        assert_eq!(probe.cached(t0 + CHECK_INTERVAL - Duration::from_millis(1)), Some(true));
        assert_eq!(probe.cached(t0 + CHECK_INTERVAL), None);
        probe.record(t0, false);
        probe.forget();
        assert_eq!(probe.cached(t0), None);
    }

    #[test]
    fn a_clock_that_seems_to_go_back_still_reuses_the_read() {
        let t0 = Instant::now() + Duration::from_secs(5);
        let mut probe = Probe::default();
        probe.record(t0, false);
        assert_eq!(probe.cached(t0 - Duration::from_secs(1)), Some(false));
    }

    #[test]
    fn input_is_refused_while_active_unless_the_call_repairs() {
        for affected in [true, false] {
            assert_eq!(decide(UDID, Some(false), affected, false), Decision::Send);
            assert_eq!(decide(UDID, Some(false), affected, true), Decision::Send);
            assert_eq!(decide(UDID, None, affected, false), Decision::Send);
            assert_eq!(decide(UDID, None, affected, true), Decision::Send);
            assert_eq!(decide(UDID, Some(true), affected, true), Decision::Repair);
        }
        // A button still arrives with the flag set: it is sent, not refused.
        assert_eq!(decide(UDID, Some(true), false, false), Decision::Send);
        let Decision::Refuse(why) = decide(UDID, Some(true), true, false) else { panic!("refused") };
        assert!(why.contains("dtuhidd"), "{why}");
        assert!(why.contains(ACTIVE), "{why}");
        assert!(why.contains(&format!("simee repair-input {UDID}")), "{why}");
        assert!(why.contains("repair: true"), "{why}");
    }

    #[test]
    fn buttons_are_the_input_the_switch_leaves_alone() {
        assert!(!affects("button"));
        for method in ["tap", "swipe", "touch", "type", "key", "stylus", "pointer", "rotary", "remote_swipe", "watch_gesture", "vision"] {
            assert!(affects(method), "{method}");
        }
    }

    #[test]
    fn status_names_the_path_and_says_what_to_do() {
        let on = status(UDID, Some(true));
        assert_eq!((on.dtuhidd_active, on.path), (Some(true), "dtuhidd"));
        assert!(on.note.as_deref().is_some_and(|n| n.contains("repair-input")));
        assert_eq!(status(UDID, Some(false)), InputStatus { dtuhidd_active: Some(false), path: "legacy", note: None });
        assert_eq!(status(UDID, None), InputStatus { dtuhidd_active: None, path: "unknown", note: None });
        let json = serde_json::to_value(status(UDID, Some(false))).expect("json");
        assert_eq!(json, serde_json::json!({"dtuhidd_active": false, "path": "legacy"}));
    }

    #[test]
    fn the_repair_watches_for_springboard_before_restarting_backboardd() {
        let at = |s: Step| REPAIR.iter().position(|x| *x == s).expect("step");
        assert!(at(Step::Clear) < at(Step::Post));
        assert!(at(Step::Post) < at(Step::Restart));
        assert!(at(Step::Watch) < at(Step::Restart));
        assert!(at(Step::Restart) < at(Step::Settle));
        assert_eq!(restart_args(), ["kickstart", "-k", "system/com.apple.backboardd"]);
    }
}
