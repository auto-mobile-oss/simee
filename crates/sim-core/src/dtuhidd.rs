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
//! service isn't one of them) until a `dtuhidd` client connected: after simee's first touch
//! through `dtuhidd` in that boot, a legacy `home` did nothing either (iOS 27.2, 2026-12-09,
//! #2741). Clearing the flag alone didn't bring touches back; restarting `backboardd` did. So
//! simee reads the flag before input and, while it is set, sends what `dtuhidd` carries through
//! it and refuses the rest (#2741, [`Decision::Dtuhidd`], [`route`]), or repairs first when the
//! caller asks ([`decide`]).
//!
//! The `dtuhidd` transport: the daemon's digitizer service ([`DIGITIZER`]) takes plain XPC
//! dictionaries, an envelope ([`message`]) around one event: a touch ([`touch`]), a keyboard key
//! ([`key`]) or a hardware button ([`button`]). The format is published by idb (`FBSimulatorControl/HID`,
//! `DTUHIDModels.swift`, MIT); this module builds the dictionaries as [`Wire`] values and
//! `sim-coresim` turns them into XPC objects.

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::form_factor::FormFactor;
use crate::gesture::Phase;
use crate::hid::{Button, Direction};
use crate::reuse::BootKey;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The flag is clear (or couldn't be read: an older CoreSimulator has no such state): send the
    /// legacy way.
    Send,
    /// The flag is set and the caller asked for `repair_input`: repair, then send the legacy way.
    Repair,
    /// The flag is set: send through `dtuhidd` (refused with [`blocked`] when the daemon can't be
    /// reached).
    Dtuhidd,
}

/// What to do before sending input, given the flag (`None`: it couldn't be read) and whether the
/// call asked to repair (`repair: true`, honored for any input while the flag is set).
pub fn decide(active: Option<bool>, repair: bool) -> Decision {
    match (active, repair) {
        (Some(true), true) => Decision::Repair,
        (Some(true), false) => Decision::Dtuhidd,
        _ => Decision::Send,
    }
}

/// Why a `repair: true` call isn't allowed to repair first, or `None`: a repair restarts `backboardd`
/// and brings the legacy HID path back, and a button the legacy path refuses
/// ([`crate::hid::apple_legacy_refusal`], Siri on iPhone and iPad, #3130) would only be refused
/// after that restart. `button` is the call's button, `None` for any other input.
pub fn refuse_before_repair(
    decision: Decision,
    button: Option<Button>,
    form_factor: Option<FormFactor>,
    runtime_id: &str,
) -> Option<String> {
    if decision != Decision::Repair {
        return None;
    }
    crate::hid::apple_legacy_refusal(button?, form_factor, runtime_id)
}

/// Starts the `why` of a [`Route::Refuse`] for a button the device doesn't have (an Android or TV
/// remote button on a phone): [`blocked`] says so and doesn't suggest a repair.
const NO_SUCH_BUTTON: &str = "no such button: ";

/// The error an input call returns while the flag is set and `dtuhidd` couldn't take the input
/// (`why`: what went wrong reaching it, or that it has no message for the input, [`route`]).
pub fn blocked(udid: &str, why: &str) -> String {
    // A button the device doesn't have isn't something a repair brings back.
    if let Some(rest) = why.strip_prefix(NO_SUCH_BUTTON) {
        return format!("input to {udid} refused: {rest}");
    }
    format!(
        "input to {udid} would be dropped: its input switched to dtuhidd ({ACTIVE} is set, as Xcode 27's Device Hub does), \
         which disconnects the legacy HID services simee's touches and keys go through, and dtuhidd itself couldn't take \
         it ({why}). Run `simee repair-input {udid}` (API: repair_input; it restarts the device's backboardd and \
         SpringBoard, about 10 s), or pass repair: true to repair before this input"
    )
}

/// One input, as [`route`] sorts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// A touch with `fingers` contacts on the main screen, or on another one (`inner_screen`: an
    /// iPhone Duo's inner screen).
    Touch { fingers: usize, inner_screen: bool },
    /// A keyboard key.
    Key,
    /// A hardware button.
    Button(Button),
    /// Anything else, named for the refusal: the Apple Pencil, the pointer, the Digital Crown, a
    /// watch gesture, the Siri Remote's touch surface, the CarPlay screen, visionOS input.
    Other(&'static str),
}

/// Where one input goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// The legacy HID services (the flag is clear, or the input is one the switch leaves alone).
    Legacy,
    /// `dtuhidd`'s digitizer service.
    Dtuhidd,
    /// Nowhere: the switch would drop it and `dtuhidd` has no message for it. Why, for [`blocked`].
    Refuse(String),
}

/// The form factors whose input goes through `dtuhidd` while the flag is set: the ones it was
/// measured on. iPhone, iPad and the iPhone Duo's main screen (iOS 27.2, #2741); Apple Watch
/// (watchOS 27.2: a tap, a swipe and the crown's press through the digitizer service) and Apple TV
/// (tvOS 27.0: the Siri Remote's arrows as keys). CarPlay and Vision keep
/// the legacy path, so their touches and keys are refused under the flag and only their buttons
/// are sent.
pub fn carries(form_factor: Option<FormFactor>) -> bool {
    matches!(form_factor, Some(FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable | FormFactor::Watch | FormFactor::Tv))
}

/// Where `input` goes on an Apple TV with the flag set. The Siri Remote's arrows are keyboard keys,
/// whose service the switch disconnects: they and other keys go through `dtuhidd`. Its other
/// buttons (select, menu, home, play/pause, volume, Siri) keep the remote's own service, which the
/// switch leaves connected even after a `dtuhidd` client has (tvOS 27.0, measured: select and menu
/// after `dtuhidd` arrows). The remote's touch surface has no `dtuhidd` message.
fn tv_route(input: Input) -> Route {
    match input {
        Input::Key => Route::Dtuhidd,
        Input::Button(b) if b.apple_remote_key().is_some() => Route::Dtuhidd,
        Input::Button(b) if b.apple_press(Some(FormFactor::Tv)).is_some() => Route::Legacy,
        Input::Button(b) => Route::Refuse(format!("{NO_SUCH_BUTTON}an Apple tv has no {} button", b.as_str())),
        Input::Touch { .. } => Route::Refuse("simee doesn't send an Apple tv's touches through dtuhidd".into()),
        Input::Other(what) => Route::Refuse(format!("dtuhidd carries no {what} input")),
    }
}

/// Where `input` goes on a device of `form_factor`, with the flag set (`active`) or not. With the
/// flag set the legacy services are disconnected, so nothing goes the legacy way but a button on a
/// device that never connects a `dtuhidd` client (the buttons service survives the switch until
/// one connects; measured on iOS 27.2, #2741): everything else goes through `dtuhidd` or is
/// refused, never sent into the path that drops it while reporting success.
pub fn route(active: bool, form_factor: Option<FormFactor>, input: Input) -> Route {
    if !active {
        return Route::Legacy;
    }
    if !carries(form_factor) {
        let device = form_factor.map_or("this device", FormFactor::as_str);
        return match input {
            Input::Button(_) => Route::Legacy,
            Input::Touch { .. } => Route::Refuse(format!("simee doesn't send an Apple {device}'s touches through dtuhidd")),
            Input::Key => Route::Refuse(format!("simee doesn't send an Apple {device}'s keys through dtuhidd")),
            Input::Other(what) => Route::Refuse(format!("dtuhidd carries no {what} input")),
        };
    }
    if form_factor == Some(FormFactor::Tv) {
        return tv_route(input);
    }
    match input {
        Input::Touch { inner_screen: true, .. } => Route::Refuse("dtuhidd carries touches on the main screen only".into()),
        Input::Touch { fingers: 1 | 2, .. } | Input::Key => Route::Dtuhidd,
        Input::Touch { fingers, .. } => Route::Refuse(format!("dtuhidd carries one or two fingers, not {fingers}")),
        Input::Button(b) => match button_usage(b) {
            Some(_) => Route::Dtuhidd,
            None if matches!(
                b,
                Button::Back
                    | Button::Recents
                    | Button::Menu
                    | Button::DpadUp
                    | Button::DpadDown
                    | Button::DpadLeft
                    | Button::DpadRight
                    | Button::DpadCenter
            ) =>
            {
                let device = form_factor.map_or("this device", FormFactor::as_str);
                Route::Refuse(format!("{NO_SUCH_BUTTON}an Apple {device} has no {} button", b.as_str()))
            }
            None => Route::Refuse(format!("dtuhidd carries no {} button", b.as_str())),
        },
        Input::Other(what) => Route::Refuse(format!("dtuhidd carries no {what} input")),
    }
}

/// How long a `dtuhidd` that couldn't be reached is remembered: reaching it takes about 20 s
/// ([`LIVENESS_ATTEMPTS`] tries of [`LIVENESS_TIMEOUT`] with [`LIVENESS_BACKOFF`] between), too
/// long to repeat on every input call. A repair, or the device booting again, forgets it.
pub const OUTAGE_RETRY: Duration = Duration::from_secs(60);

/// One device's last failure to reach `dtuhidd`, reused for [`OUTAGE_RETRY`].
#[derive(Clone, Debug, Default)]
pub struct Outage {
    last: Option<(Instant, Option<BootKey>, String)>,
}

impl Outage {
    /// Why `dtuhidd` couldn't be reached, while that failure is still fresh at `now` and was
    /// recorded in the boot `boot` names (a reboot gets a new `dtuhidd`, so the failure is stale).
    pub fn cached(&self, now: Instant, boot: Option<BootKey>) -> Option<&str> {
        self.last
            .as_ref()
            .filter(|(at, was, _)| now.saturating_duration_since(*at) < OUTAGE_RETRY && *was == boot)
            .map(|(_, _, why)| why.as_str())
    }

    /// Remembers a failure at `now`, in the boot `boot` names.
    pub fn record(&mut self, now: Instant, boot: Option<BootKey>, why: String) {
        self.last = Some((now, boot, why));
    }

    /// Forgets the failure (after a repair, or when the device changes).
    pub fn forget(&mut self) {
        self.last = None;
    }
}

/// The reason [`blocked`] gives for a failure [`Outage::cached`] still holds.
pub fn outage_reason(why: &str) -> String {
    format!("{why}; not tried again for up to {} s, or until a repair or a reboot", OUTAGE_RETRY.as_secs())
}

/// The device's input path, as `info` and `repair_input` report it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InputStatus {
    /// Whether `dtuhidd` is active (`None`: the simulator service couldn't say).
    pub dtuhidd_active: Option<bool>,
    /// `legacy` (simee's touches and keys go through the legacy HID services), `dtuhidd` (they go
    /// through `dtuhidd`'s digitizer service, #2741) or `unknown`.
    pub path: &'static str,
}

/// The status for a flag read as `active`.
pub fn status(active: Option<bool>) -> InputStatus {
    match active {
        Some(true) => InputStatus { dtuhidd_active: Some(true), path: "dtuhidd" },
        Some(false) => InputStatus { dtuhidd_active: Some(false), path: "legacy" },
        None => InputStatus { dtuhidd_active: None, path: "unknown" },
    }
}

/// How long `info` waits for the flag's read ([`info_status`]): the service answers in about a
/// millisecond, but it asks the device's `notifyd`, and a stopped or wedged one never answers
/// (#4188). Past it the path is `unknown`.
pub const INFO_READ: Duration = Duration::from_secs(2);

/// `info`'s input status: `None` for a device that isn't `booted`; `unknown` without calling
/// `read` for a `parked` one, whose `notifyd` is stopped so the read would never return (#4188);
/// else the flag `read` returns (`None`: it couldn't say, or ran past [`INFO_READ`]).
pub fn info_status(booted: bool, parked: bool, read: impl FnOnce() -> Option<bool>) -> Option<InputStatus> {
    booted.then(|| status(if parked { None } else { read() }))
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

/// `dtuhidd`'s digitizer service: touches, keyboard keys and hardware buttons (idb's
/// `SimulatorDigitizerHIDTransport`).
pub const DIGITIZER: &str = "com.apple.coredevice.feature.remote.hid.digitizer";

/// How long the first round trip to `dtuhidd` may take: it launches the daemon on demand.
pub const LIVENESS_TIMEOUT: Duration = Duration::from_secs(4);

/// The pause between liveness attempts: launchd throttles respawning a daemon that exited early
/// in boot (it declares a 10 s minimum runtime), so retrying sooner reads the same throttled job.
pub const LIVENESS_BACKOFF: Duration = Duration::from_secs(4);

/// Liveness attempts before `dtuhidd` counts as unreachable.
pub const LIVENESS_ATTEMPTS: u32 = 3;

/// The pause after the first reply, while the daemon opens its devices: input sent before it
/// can be lost (idb's `replyTail`).
pub const ACTIVATION_TAIL: Duration = Duration::from_millis(200);

/// How long a connection that sent input waits before it is torn down, so the daemon reads what
/// is still queued (idb's `drain`).
pub const DRAIN: Duration = Duration::from_millis(80);

/// One value of a `dtuhidd` message, as XPC carries it. The daemon decodes integers as XPC
/// `uint64`s and refuses them as strings or signed integers.
#[derive(Clone, Debug, PartialEq)]
pub enum Wire {
    U64(u64),
    F64(f64),
    Bool(bool),
    Str(String),
    /// A dictionary, its keys in the order written.
    Dict(Vec<(&'static str, Wire)>),
}

impl Wire {
    /// The value at `key` of a dictionary.
    pub fn get(&self, key: &str) -> Option<&Wire> {
        match self {
            Wire::Dict(entries) => entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// The envelope every message to [`DIGITIZER`] has: the event's type, whether it is a barrier (a
/// barrier is answered once the daemon has handled everything before it), the service it was
/// sent to and the event.
pub fn message(message_type: &str, barrier: bool, payload: Wire) -> Wire {
    Wire::Dict(vec![
        ("messageType", Wire::Str(message_type.to_owned())),
        ("isBarrier", Wire::Bool(barrier)),
        ("featureIdentifier", Wire::Str(DIGITIZER.to_owned())),
        ("payload", payload),
    ])
}

/// The contact's phase as `IndigoDigitizerEvent` has it: start, position, end.
fn contact_phase(phase: Phase) -> u64 {
    match phase {
        Phase::Down => 0,
        Phase::Move => 1,
        Phase::Up => 2,
    }
}

/// A pressed or released key or button as `HIDButtonState` has it (1-based: 0 is refused).
fn button_state(direction: Direction) -> u64 {
    match direction {
        Direction::Down => 1,
        Direction::Up => 2,
    }
}

fn point(x: f64, y: f64) -> Wire {
    Wire::Dict(vec![("x", Wire::F64(x.clamp(0.0, 1.0))), ("y", Wire::F64(y.clamp(0.0, 1.0)))])
}

/// One sample of a one- or two-finger touch on the main screen: `points` normalized to `0..=1`,
/// origin top-left (as `Hid::touch` takes them), and the edge it comes in from
/// ([`crate::gesture::ScreenEdge::apple_edge`], 0 for none). `None` for anything but one or two
/// points: `IndigoDigitizerEvent` has two contacts.
pub fn touch(points: &[(f64, f64)], phase: Phase, edge: u32) -> Option<Wire> {
    let (first, second) = match points {
        [a] => (*a, None),
        [a, b] => (*a, Some(*b)),
        _ => return None,
    };
    let mut payload = vec![("pointOne", point(first.0, first.1))];
    if let Some((x, y)) = second {
        payload.push(("pointTwo", point(x, y)));
    }
    payload.extend([
        ("eventType", Wire::U64(contact_phase(phase))),
        ("edge", Wire::U64(u64::from(edge))),
        // The main screen's digitizer.
        ("target", Wire::U64(0)),
    ]);
    Some(message("IndigoDigitizerEvent", false, Wire::Dict(payload)))
}

/// A keyboard key by HID usage (page 7).
pub fn key(usage: u32, direction: Direction) -> Wire {
    let payload = Wire::Dict(vec![("usageCode", Wire::U64(u64::from(usage))), ("state", Wire::U64(button_state(direction)))]);
    message("IndigoKeyboardButtonEvent", false, payload)
}

/// The HID Consumer-page usage (page, usage) of an iPhone's or iPad's hardware button, as
/// `IndigoButtonEvent` takes it (idb's `SimulatorHIDButtonIdentity`): `None` for one with no
/// usage (Apple Pay, the Action button, a TV remote's).
pub fn button_usage(button: Button) -> Option<(u16, u16)> {
    let usage = match button {
        Button::Home => 0x40,
        Button::Lock | Button::Side => 0x30,
        Button::Siri => 0xcf,
        Button::PlayPause => 0xcd,
        Button::VolumeUp => 0xe9,
        Button::VolumeDown => 0xea,
        _ => return None,
    };
    Some((0x0c, usage))
}

/// A hardware button by HID usage page and usage ([`button_usage`]).
pub fn button((page, usage): (u16, u16), direction: Direction) -> Wire {
    let payload = Wire::Dict(vec![
        ("usagePage", Wire::U64(u64::from(page))),
        ("usageCode", Wire::U64(u64::from(usage))),
        ("state", Wire::U64(button_state(direction))),
    ]);
    message("IndigoButtonEvent", false, payload)
}

/// The barrier that proves a daemon answers: a key with usage 0 ("no event indicated"), so the
/// guest sees no key press.
pub fn barrier() -> Wire {
    let payload = Wire::Dict(vec![("usageCode", Wire::U64(0)), ("state", Wire::U64(button_state(Direction::Up)))]);
    message("IndigoKeyboardButtonEvent", true, payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "EEECE228-FC90-4A52-896B-94AEBAFE1314";

    #[test]
    fn info_reads_the_flag_only_on_a_booted_device_that_isnt_parked() {
        let never = || -> Option<bool> { panic!("read the flag of a device it mustn't reach") };
        assert_eq!(info_status(false, false, never), None, "shut down");
        assert_eq!(info_status(false, true, never), None);
        assert_eq!(info_status(true, true, never), Some(status(None)), "parked: unknown, unread");
        // Unparked: as before #4188.
        assert_eq!(info_status(true, false, || Some(false)), Some(InputStatus { dtuhidd_active: Some(false), path: "legacy" }));
        assert_eq!(info_status(true, false, || Some(true)), Some(InputStatus { dtuhidd_active: Some(true), path: "dtuhidd" }));
        assert_eq!(info_status(true, false, || None), Some(InputStatus { dtuhidd_active: None, path: "unknown" }), "no answer in time");
    }

    #[test]
    fn a_repair_is_refused_before_a_button_the_legacy_path_refuses() {
        let ios = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
        let phone = Some(FormFactor::Phone);
        let why = refuse_before_repair(Decision::Repair, Some(Button::Siri), phone, ios).expect("refused");
        assert!(why.contains("backboardd"), "{why}");
        // Without a repair the press goes through dtuhidd or the legacy path as before.
        assert_eq!(refuse_before_repair(Decision::Dtuhidd, Some(Button::Siri), phone, ios), None);
        assert_eq!(refuse_before_repair(Decision::Send, Some(Button::Siri), phone, ios), None);
        // Other buttons and other inputs still repair.
        assert_eq!(refuse_before_repair(Decision::Repair, Some(Button::Home), phone, ios), None);
        assert_eq!(refuse_before_repair(Decision::Repair, None, phone, ios), None);
    }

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
    fn input_goes_through_dtuhidd_while_the_flag_is_set_unless_the_call_repairs() {
        for repair in [true, false] {
            assert_eq!(decide(Some(false), repair), Decision::Send);
            assert_eq!(decide(None, repair), Decision::Send);
        }
        assert_eq!(decide(Some(true), true), Decision::Repair);
        assert_eq!(decide(Some(true), false), Decision::Dtuhidd);
    }

    #[test]
    fn the_refusal_says_why_dtuhidd_failed_and_how_to_repair() {
        let why = blocked(UDID, "no reply within 4s");
        assert!(why.contains("dtuhidd"), "{why}");
        assert!(why.contains(ACTIVE), "{why}");
        assert!(why.contains("no reply within 4s"), "{why}");
        assert!(why.contains(&format!("simee repair-input {UDID}")), "{why}");
        assert!(why.contains("repair: true"), "{why}");
    }

    #[test]
    fn with_the_flag_clear_every_input_goes_the_legacy_way() {
        let inputs = [
            Input::Touch { fingers: 1, inner_screen: false },
            Input::Touch { fingers: 5, inner_screen: true },
            Input::Key,
            Input::Button(Button::Home),
            Input::Button(Button::ApplePay),
            Input::Other("Apple Pencil"),
        ];
        for ff in FormFactor::ALL.map(Some).into_iter().chain([None]) {
            for input in inputs {
                assert_eq!(route(false, ff, input), Route::Legacy, "{ff:?} {input:?}");
            }
        }
    }

    fn refused(r: Route) -> String {
        match r {
            Route::Refuse(why) => why,
            other => panic!("refused, not {other:?}"),
        }
    }

    #[test]
    fn with_the_flag_set_a_phone_sends_what_dtuhidd_carries_and_refuses_the_rest() {
        for ff in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Foldable].map(Some) {
            assert!(carries(ff));
            let r = |i| route(true, ff, i);
            assert_eq!(r(Input::Touch { fingers: 1, inner_screen: false }), Route::Dtuhidd);
            assert_eq!(r(Input::Touch { fingers: 2, inner_screen: false }), Route::Dtuhidd);
            assert_eq!(r(Input::Key), Route::Dtuhidd);
            for b in [Button::Home, Button::Lock, Button::Side, Button::Siri, Button::VolumeUp, Button::VolumeDown, Button::PlayPause] {
                assert_eq!(r(Input::Button(b)), Route::Dtuhidd, "{b:?}");
            }
            // Never the legacy way: the switch drops it there while the call reports success.
            assert!(refused(r(Input::Touch { fingers: 3, inner_screen: false })).contains("not 3"));
            assert!(refused(r(Input::Touch { fingers: 1, inner_screen: true })).contains("main screen"));
            for b in [Button::ApplePay, Button::Action] {
                assert!(refused(r(Input::Button(b))).contains(b.as_str()), "{b:?}");
            }
            for what in ["Apple Pencil", "pointer", "Digital Crown", "watch gesture", "Siri Remote touch surface", "CarPlay", "visionOS"] {
                assert!(refused(r(Input::Other(what))).contains(what), "{what}");
            }
        }
    }

    #[test]
    fn with_the_flag_set_a_watch_sends_touches_keys_and_buttons_through_dtuhidd() {
        let r = |i| route(true, Some(FormFactor::Watch), i);
        assert!(carries(Some(FormFactor::Watch)));
        assert_eq!(r(Input::Touch { fingers: 1, inner_screen: false }), Route::Dtuhidd);
        assert_eq!(r(Input::Key), Route::Dtuhidd);
        // The crown's press is home (measured on watchOS 27.2: it opened the app grid).
        assert_eq!(r(Input::Button(Button::Home)), Route::Dtuhidd);
        // The crown's turn and the watch gestures have no dtuhidd message.
        for what in ["Digital Crown", "watch gesture"] {
            assert!(refused(r(Input::Other(what))).contains(what), "{what}");
        }
        assert!(refused(r(Input::Button(Button::DpadUp))).contains("an Apple watch has no up button"));
    }

    #[test]
    fn with_the_flag_set_a_tv_sends_its_arrows_through_dtuhidd_and_keeps_its_remote_buttons() {
        let tv = Some(FormFactor::Tv);
        let r = |i| route(true, tv, i);
        assert!(carries(tv));
        assert_eq!(r(Input::Key), Route::Dtuhidd);
        for b in [Button::DpadUp, Button::DpadDown, Button::DpadLeft, Button::DpadRight] {
            assert_eq!(r(Input::Button(b)), Route::Dtuhidd, "{b:?}: the remote's arrows are keys");
        }
        // The remote's service survives the switch, also after a dtuhidd client connected (tvOS 27.0).
        for b in [Button::DpadCenter, Button::Menu, Button::Back, Button::Home, Button::PlayPause, Button::VolumeUp] {
            assert_eq!(r(Input::Button(b)), Route::Legacy, "{b:?}");
        }
        let Route::Refuse(why) = r(Input::Button(Button::Lock)) else { panic!("lock") };
        assert!(blocked(UDID, &why).contains("an Apple tv has no lock button") && !why.contains("repair"), "{why}");
        assert!(matches!(r(Input::Touch { fingers: 1, inner_screen: false }), Route::Refuse(_)));
        assert!(refused(r(Input::Other("Siri Remote touch surface"))).contains("touch surface"));
    }

    #[test]
    fn with_the_flag_set_carplay_and_vision_keep_only_their_buttons_on_the_legacy_path() {
        for ff in [FormFactor::Auto, FormFactor::Vision].map(Some).into_iter().chain([None]) {
            assert!(!carries(ff));
            let r = |i| route(true, ff, i);
            assert_eq!(r(Input::Button(Button::Home)), Route::Legacy, "{ff:?}");
            assert_eq!(r(Input::Button(Button::DpadUp)), Route::Legacy, "{ff:?}: refused later as a button the device lacks");
            for input in [Input::Touch { fingers: 1, inner_screen: false }, Input::Key, Input::Other("Digital Crown")] {
                assert!(matches!(r(input), Route::Refuse(_)), "{ff:?} {input:?}");
            }
        }
    }

    #[test]
    fn a_button_the_device_doesnt_have_says_so_and_suggests_no_repair() {
        for b in [Button::Back, Button::Recents, Button::Menu, Button::DpadUp, Button::DpadCenter] {
            let Route::Refuse(why) = route(true, Some(FormFactor::Phone), Input::Button(b)) else { panic!("{b:?}") };
            let message = blocked(UDID, &why);
            assert!(message.contains(&format!("an Apple phone has no {} button", b.as_str())), "{message}");
            assert!(!message.contains("repair") && !message.contains("dtuhidd"), "{message}");
        }
        // A button the phone has but dtuhidd can't carry keeps the repair advice.
        let Route::Refuse(why) = route(true, Some(FormFactor::Phone), Input::Button(Button::Action)) else { panic!("action") };
        assert!(blocked(UDID, &why).contains("repair-input"), "{why}");
    }

    #[test]
    fn a_refusal_names_the_repair() {
        let why = refused(route(true, Some(FormFactor::Phone), Input::Touch { fingers: 3, inner_screen: false }));
        let message = blocked(UDID, &why);
        assert!(message.contains(&format!("simee repair-input {UDID}")), "{message}");
        assert!(message.contains("repair: true"), "{message}");
    }

    #[test]
    fn an_unreachable_daemon_is_remembered_until_the_retry_or_a_repair() {
        let t0 = Instant::now();
        let mut outage = Outage::default();
        assert_eq!(outage.cached(t0, None), None);
        outage.record(t0, None, "no reply within 4s".into());
        assert_eq!(outage.cached(t0 + OUTAGE_RETRY - Duration::from_millis(1), None), Some("no reply within 4s"));
        assert_eq!(outage.cached(t0 + OUTAGE_RETRY, None), None);
        outage.forget();
        assert_eq!(outage.cached(t0, None), None);
        let reason = outage_reason("no reply within 4s");
        assert!(reason.starts_with("no reply within 4s") && reason.contains("60 s"), "{reason}");
    }

    #[test]
    fn an_unreachable_daemon_is_forgotten_when_the_device_boots_again() {
        let t0 = Instant::now();
        let first = BootKey::of(true, Some(1), Some(10.0));
        let second = BootKey::of(true, Some(3), Some(20.0));
        assert_ne!(first, second);
        let mut outage = Outage::default();
        outage.record(t0, first, "no reply within 4s".into());
        assert_eq!(outage.cached(t0, first), Some("no reply within 4s"));
        assert_eq!(outage.cached(t0 + Duration::from_secs(1), second), None, "a reboot within the retry window");
    }

    #[test]
    fn buttons_carry_their_consumer_usage_and_state() {
        assert_eq!(button_usage(Button::Home), Some((0x0c, 0x40)));
        assert_eq!(button_usage(Button::Lock), button_usage(Button::Side), "one physical button");
        assert_eq!(button_usage(Button::ApplePay), None);
        assert_eq!(button_usage(Button::Action), None);
        let home = button((0x0c, 0x40), Direction::Down);
        assert_eq!(home.get("messageType"), Some(&Wire::Str("IndigoButtonEvent".into())));
        assert_eq!(u64_at(&home, &["payload", "usagePage"]), Some(0x0c));
        assert_eq!(u64_at(&home, &["payload", "usageCode"]), Some(0x40));
        assert_eq!(u64_at(&home, &["payload", "state"]), Some(1));
        assert_eq!(u64_at(&button((0x0c, 0x40), Direction::Up), &["payload", "state"]), Some(2));
    }

    #[test]
    fn status_names_the_path() {
        assert_eq!(status(Some(true)), InputStatus { dtuhidd_active: Some(true), path: "dtuhidd" });
        assert_eq!(status(Some(false)), InputStatus { dtuhidd_active: Some(false), path: "legacy" });
        assert_eq!(status(None), InputStatus { dtuhidd_active: None, path: "unknown" });
        let json = serde_json::to_value(status(Some(false))).expect("json");
        assert_eq!(json, serde_json::json!({"dtuhidd_active": false, "path": "legacy"}));
        let json = serde_json::to_value(status(Some(true))).expect("json");
        assert_eq!(json, serde_json::json!({"dtuhidd_active": true, "path": "dtuhidd"}));
    }

    fn u64_at(w: &Wire, path: &[&str]) -> Option<u64> {
        match path.iter().try_fold(w, |w, k| w.get(k))? {
            Wire::U64(v) => Some(*v),
            _ => None,
        }
    }

    fn f64_at(w: &Wire, path: &[&str]) -> Option<f64> {
        match path.iter().try_fold(w, |w, k| w.get(k))? {
            Wire::F64(v) => Some(*v),
            _ => None,
        }
    }

    #[test]
    fn every_message_carries_the_envelope_dtuhidd_decodes() {
        for m in [touch(&[(0.5, 0.5)], Phase::Down, 0).expect("touch"), key(4, Direction::Down), barrier()] {
            let Wire::Dict(entries) = &m else { panic!("a dictionary") };
            let keys: Vec<_> = entries.iter().map(|(k, _)| *k).collect();
            assert_eq!(keys, ["messageType", "isBarrier", "featureIdentifier", "payload"]);
            assert_eq!(m.get("featureIdentifier"), Some(&Wire::Str(DIGITIZER.into())));
        }
        assert_eq!(barrier().get("isBarrier"), Some(&Wire::Bool(true)));
        assert_eq!(key(4, Direction::Down).get("isBarrier"), Some(&Wire::Bool(false)));
    }

    #[test]
    fn a_touch_is_an_indigo_digitizer_event_with_its_phase_and_edge() {
        let down = touch(&[(0.25, 0.75)], Phase::Down, 3).expect("touch");
        assert_eq!(down.get("messageType"), Some(&Wire::Str("IndigoDigitizerEvent".into())));
        assert_eq!(f64_at(&down, &["payload", "pointOne", "x"]), Some(0.25));
        assert_eq!(f64_at(&down, &["payload", "pointOne", "y"]), Some(0.75));
        assert_eq!(down.get("payload").and_then(|p| p.get("pointTwo")), None, "one finger has no second point");
        assert_eq!(u64_at(&down, &["payload", "edge"]), Some(3));
        assert_eq!(u64_at(&down, &["payload", "target"]), Some(0));
        let phases =
            [Phase::Down, Phase::Move, Phase::Up].map(|p| u64_at(&touch(&[(0.0, 0.0)], p, 0).expect("touch"), &["payload", "eventType"]));
        assert_eq!(phases, [Some(0), Some(1), Some(2)]);
    }

    #[test]
    fn two_fingers_fill_both_points_and_more_are_refused() {
        let pair = touch(&[(0.1, 0.2), (0.9, 1.5)], Phase::Move, 0).expect("two fingers");
        assert_eq!(f64_at(&pair, &["payload", "pointTwo", "x"]), Some(0.9));
        assert_eq!(f64_at(&pair, &["payload", "pointTwo", "y"]), Some(1.0), "clamped to the screen");
        assert_eq!(touch(&[], Phase::Down, 0), None);
        assert_eq!(touch(&[(0.0, 0.0); 3], Phase::Down, 0), None);
    }

    #[test]
    fn keys_carry_the_usage_and_a_one_based_state() {
        let down = key(0x28, Direction::Down);
        assert_eq!(down.get("messageType"), Some(&Wire::Str("IndigoKeyboardButtonEvent".into())));
        assert_eq!(u64_at(&down, &["payload", "usageCode"]), Some(0x28));
        assert_eq!(u64_at(&down, &["payload", "state"]), Some(1));
        assert_eq!(u64_at(&key(0x28, Direction::Up), &["payload", "state"]), Some(2));
        // The barrier presses nothing: usage 0, released.
        assert_eq!(u64_at(&barrier(), &["payload", "usageCode"]), Some(0));
        assert_eq!(u64_at(&barrier(), &["payload", "state"]), Some(2));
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
