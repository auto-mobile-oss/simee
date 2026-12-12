//! The iPhone Duo's hinge angle, driven continuously (#887; docs/research/duo-continuous-hinge.md).
//!
//! The simulator's HID channel (Indigo) has no hinge event: the guest's `SimulatorHID` turns only
//! its own event kinds into `IOHIDEvent`s and drops a `kIOHIDEventTypeHingeAngle` (0x2c) message.
//! The Duo runtime's `locationd` instead runs a device-state relay, the one Xcode 27.2's hinge
//! slider feeds: it watches for vendor-defined HID events on usage page [`USAGE_PAGE`], usage
//! [`USAGE`], whose data is an `IOCFSerialize`d dictionary `{source: "hinge-slider-control", type:
//! "range", value: <degrees>}`, and moves its own virtual hinge to each value over
//! [`INTERPOLATION_SECONDS`], posting hinge-angle events every 10 ms. CoreMotion's angle manager
//! reads those, and SpringBoard's device pose (and its continuous fold) follows them.
//!
//! This module writes those payloads; an in-device program (`sim-coresim`'s `native/hingerelay.m`)
//! posts them from a virtual HID service, one per line of hex on its stdin ([`line()`]). The same
//! relay takes an orientation (`orientation-picker-control`, [`orientation_line`], #3055).

use crate::hid::Orientation;

/// The vendor-defined usage page and usage the relay listens on.
pub const USAGE_PAGE: u32 = 0xff61;
pub const USAGE: u32 = 0x5b;
/// The largest payload the relay reads ("Relay payload too large" above it).
pub const MAX_PAYLOAD: usize = 256;
/// The hinge's range on the iPhone Duo: closed to flat. The relay itself takes any integer and
/// interpolates past either end, so simee clamps.
pub const MIN_DEGREES: u32 = 0;
pub const MAX_DEGREES: u32 = 180;
/// How long the relay takes to move its hinge to each new value (iOS 27.2).
pub const INTERPOLATION_SECONDS: f64 = 0.3;
/// The least time between two values a caller should send while the hinge moves: well inside
/// [`INTERPOLATION_SECONDS`], so the relay's hinge never comes to rest mid-sweep (SpringBoard
/// cancels or completes a fold whose hinge stalls for about 0.2 to 0.6 s).
pub const SEND_EVERY: f64 = 1.0 / 30.0;

/// The runtimes the relay was checked on: the iPhone Duo's iOS 27.2 runtime
/// (`iOS-27-2-iPhone19-4`). Its message format is private, so others are refused.
pub const VERIFIED_RUNTIMES: &[(u32, u32)] = &[(27, 2)];

/// Why the continuous hinge isn't offered on a device of `runtime_id`
/// (`com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4`), or `None` when it is verified.
pub fn refusal(runtime_id: &str) -> Option<String> {
    let tail = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    let version = tail.strip_prefix("iOS-").and_then(crate::xctrace::runtime_version);
    if version.is_some_and(|v| VERIFIED_RUNTIMES.contains(&v)) {
        return None;
    }
    let verified: Vec<String> = VERIFIED_RUNTIMES.iter().map(|(a, b)| format!("iOS {a}.{b}")).collect();
    let runtime = match version {
        Some((a, b)) => format!("iOS {a}.{b}"),
        None if runtime_id.is_empty() => "unknown".to_string(),
        None => runtime_id.to_string(),
    };
    Some(format!("the continuous hinge is verified on {}; this device's runtime is {runtime}", verified.join(", ")))
}

/// The whole degrees the relay is sent for `angle`: rounded (it parses integers only, not
/// `<real>`) and clamped to [`MIN_DEGREES`]..=[`MAX_DEGREES`]. A non-finite angle is an error.
pub fn degrees(angle: f64) -> Result<u32, String> {
    if !angle.is_finite() {
        return Err(format!("hinge angle {angle} is not a number of degrees"));
    }
    Ok(angle.round().clamp(f64::from(MIN_DEGREES), f64::from(MAX_DEGREES)) as u32)
}

/// The relay's payload for `degrees`, byte for byte what `IOCFSerialize` writes for the
/// dictionary, its terminating NUL included (checked against the guest's own on iOS 27.2).
pub fn payload(degrees: u32) -> Vec<u8> {
    let mut bytes = format!(
        "<dict><key>type</key><string>range</string><key>value</key><integer size=\"64\">{degrees:#x}</integer>\
         <key>source</key><string>hinge-slider-control</string></dict>"
    )
    .into_bytes();
    bytes.push(0);
    bytes
}

/// One line for the in-device program's stdin: `angle`'s payload in lowercase hex and a newline.
pub fn line(angle: f64) -> Result<String, String> {
    Ok(hex_line(&payload(degrees(angle)?)))
}

/// The relay's name for an orientation (`orientation-picker-control`'s enum, as locationd's
/// `CMDeviceStateRelayManager` reads it on iOS 27.2: `portrait`, `landscape-left`,
/// `landscape-right`, `faceup`, `facedown`, `ambiguous`), named from the screen in use; it has
/// none for upside-down.
pub fn orientation_name(o: Orientation) -> Option<&'static str> {
    match o {
        Orientation::Portrait => Some("portrait"),
        Orientation::LandscapeLeft => Some("landscape-left"),
        Orientation::LandscapeRight => Some("landscape-right"),
        Orientation::PortraitUpsideDown => None,
    }
}

/// The relay's payload for an orientation named `name` ([`orientation_name`]), its NUL included.
pub fn orientation_payload(name: &str) -> Vec<u8> {
    let mut bytes = format!(
        "<dict><key>type</key><string>enum</string><key>value</key><string>{name}</string>\
         <key>source</key><string>orientation-picker-control</string></dict>"
    )
    .into_bytes();
    bytes.push(0);
    bytes
}

/// One line for the in-device program's stdin that sets the device's orientation to `o`; an error
/// for one the relay has no name for.
pub fn orientation_line(o: Orientation) -> Result<String, String> {
    let name = orientation_name(o).ok_or_else(|| format!("the hinge relay has no {} orientation", o.as_str()))?;
    Ok(hex_line(&orientation_payload(name)))
}

/// A payload in lowercase hex and a newline.
fn hex_line(payload: &[u8]) -> String {
    debug_assert!(payload.len() <= MAX_PAYLOAD);
    let mut out = String::with_capacity(payload.len() * 2 + 1);
    for b in payload {
        out.push_str(&format!("{b:02x}"));
    }
    out.push('\n');
    out
}

/// What dropping a relay does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAction {
    /// The program ended on its own: nothing left.
    Done,
    /// Keep waiting for it to end.
    Wait,
    /// SIGKILL it.
    Kill,
}

/// What to do while dropping a relay whose stdin is closed. A program that read a line and never
/// answered is stuck (it keeps its virtual HID service and could dispatch a stale angle), so it
/// is killed at once. Otherwise it is done once its writer has ended and its output is closed (it
/// exited at EOF), and killed if that hasn't happened when the grace period is `waited`.
pub fn drop_action(unanswered: bool, writer_ended: bool, answers_closed: bool, waited: bool) -> DropAction {
    if unanswered {
        DropAction::Kill
    } else if writer_ended && answers_closed {
        DropAction::Done
    } else if waited {
        DropAction::Kill
    } else {
        DropAction::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_kills_a_stuck_program_and_spares_one_that_exits() {
        use DropAction::*;
        for (writer, closed, waited) in (0..8).map(|n| (n & 1 != 0, n & 2 != 0, n & 4 != 0)) {
            assert_eq!(drop_action(true, writer, closed, waited), Kill, "unanswered: at once");
        }
        assert_eq!(drop_action(false, true, true, false), Done);
        assert_eq!(drop_action(false, true, true, true), Done, "exited in time");
        assert_eq!(drop_action(false, false, false, false), Wait);
        assert_eq!(drop_action(false, true, false, false), Wait, "EOF sent, still running");
        assert_eq!(drop_action(false, true, false, true), Kill, "didn't exit at EOF");
        assert_eq!(drop_action(false, false, true, true), Kill, "writer blocked");
    }

    /// What `IOCFSerialize` wrote for 120° in the guest (iOS 27.2, d887's probe), with its NUL.
    const GUEST_120: &str = "<dict><key>type</key><string>range</string><key>value</key><integer size=\"64\">0x78</integer>\
                             <key>source</key><string>hinge-slider-control</string></dict>\0";

    #[test]
    fn the_payload_is_the_guests_own() {
        assert_eq!(payload(120), GUEST_120.as_bytes());
        assert_eq!(GUEST_120.len(), 154, "the length the probe dispatched");
        assert_eq!(payload(0).len(), 153, "and for 0°");
        assert!(String::from_utf8(payload(0)).expect("ASCII").contains(">0x0</integer>"));
    }

    #[test]
    fn an_orientation_is_the_pickers_enum() {
        let expected = b"<dict><key>type</key><string>enum</string><key>value</key><string>landscape-left</string>\
                         <key>source</key><string>orientation-picker-control</string></dict>\0";
        assert_eq!(orientation_payload("landscape-left"), expected.to_vec());
        assert_eq!(orientation_name(Orientation::LandscapeRight), Some("landscape-right"));
        assert!(orientation_line(Orientation::PortraitUpsideDown).is_err_and(|e| e.contains("portrait-upside-down")));
        let line = orientation_line(Orientation::Portrait);
        assert!(line.is_ok_and(|l| l.ends_with("00\n") && l.len() <= MAX_PAYLOAD * 2 + 1));
    }

    #[test]
    fn every_payload_fits_the_relay() {
        assert!((MIN_DEGREES..=MAX_DEGREES).all(|d| payload(d).len() <= MAX_PAYLOAD));
    }

    #[test]
    fn angles_round_and_clamp_to_the_hinge() {
        assert_eq!(degrees(47.4), Ok(47));
        assert_eq!(degrees(47.5), Ok(48));
        assert_eq!(degrees(-20.0), Ok(0), "the relay would take a negative angle");
        assert_eq!(degrees(500.0), Ok(180), "and one past flat");
        assert!(degrees(f64::NAN).is_err());
        assert!(degrees(f64::INFINITY).is_err());
    }

    #[test]
    fn a_line_is_hex_and_a_newline() {
        let l = line(120.0).expect("a line");
        assert!(l.ends_with('\n'));
        let hex = l.trim_end();
        assert_eq!(hex.len(), 2 * 154);
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(hex.starts_with("3c646963743e"), "<dict>");
        assert!(line(f64::NAN).is_err());
    }

    #[test]
    fn only_the_checked_runtime_is_offered() {
        assert_eq!(refusal("com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4"), None);
        assert_eq!(refusal("com.apple.CoreSimulator.SimRuntime.iOS-27-2"), None);
        let older = refusal("com.apple.CoreSimulator.SimRuntime.iOS-27-1").expect("refused");
        assert!(older.contains("verified on iOS 27.2") && older.ends_with("iOS 27.1"), "{older}");
        assert!(refusal("").expect("refused").ends_with("unknown"));
        assert!(refusal("com.apple.CoreSimulator.SimRuntime.xrOS-27-2").is_some());
    }

    const _: () = assert!(SEND_EVERY < INTERPOLATION_SECONDS, "sends stay inside the interpolation");
}
