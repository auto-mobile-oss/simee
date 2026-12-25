//! Named values for the debug surface: render-server overlays, Dynamic Type sizes, status bar
//! enums, biometric notifications, the shake notification and Siri's typed requests.

/// Core Animation render-server debug overlays: (id, key, label). Ids were mapped by toggling each
/// option on a running device and comparing frames.
pub const CA_OPTIONS: &[(u32, &str, &str)] = &[
    (0, "flash-updates", "Flash updated regions"),
    (1, "copied-images", "Color copied images"),
    (2, "blended-layers", "Color blended layers"),
    (17, "offscreen", "Color off-screen rendered"),
    (19, "cache-hits", "Color cache hits green"),
    (20, "misaligned", "Color misaligned images"),
];

/// Looks up an overlay by key or numeric id.
pub fn ca_option(name: &str) -> Option<u32> {
    CA_OPTIONS.iter().find(|(_, k, _)| *k == name).map(|(id, _, _)| *id).or_else(|| name.parse().ok())
}

/// Dynamic Type sizes in service order.
pub const CONTENT_SIZES: &[&str] = &[
    "extra-small",
    "small",
    "medium",
    "large",
    "extra-large",
    "extra-extra-large",
    "extra-extra-extra-large",
    "accessibility-medium",
    "accessibility-large",
    "accessibility-extra-large",
    "accessibility-extra-extra-large",
    "accessibility-extra-extra-extra-large",
];

/// Looks up a Dynamic Type size by name or index.
pub fn content_size(name: &str) -> Option<i64> {
    CONTENT_SIZES
        .iter()
        .position(|s| *s == name)
        .map(|i| i as i64)
        .or_else(|| name.parse().ok().filter(|&i: &i64| (0..CONTENT_SIZES.len() as i64).contains(&i)))
}

/// The refusal for a Dynamic Type size that isn't one: every name, and the indexes (#4208).
pub fn unknown_content_size(size: &str) -> String {
    format!("unknown size `{size}` ({}, or 0-{})", CONTENT_SIZES.join(", "), CONTENT_SIZES.len() - 1)
}

/// Status bar data network names; [`IOS_DATA_NETWORKS`] has the simulator service's numbers.
pub const DATA_NETWORKS: &[&str] = &["hide", "wifi", "3g", "4g", "lte", "lte-a", "lte+", "5g", "5g+", "5g-uwb", "5g-uc"];
/// Wi-Fi / cellular mode names in service order.
pub const RADIO_MODES: &[&str] = &["not-supported", "searching", "failed", "active"];
/// Battery state names; [`IOS_BATTERY_STATES`] has the simulator service's numbers.
pub const BATTERY_STATES: &[&str] = &["charging", "charged", "discharging"];

/// The number the simulator service takes for each of [`DATA_NETWORKS`], as `simctl status_bar
/// override` sets them and `list` reads them (Xcode 27.2, #4850).
pub const IOS_DATA_NETWORKS: &[(&str, u64)] = &[
    ("hide", 0),
    ("wifi", 1),
    ("3g", 6),
    ("4g", 7),
    ("lte", 8),
    ("lte-a", 9),
    ("lte+", 10),
    ("5g", 11),
    ("5g+", 12),
    ("5g-uwb", 13),
    ("5g-uc", 14),
];
/// The same for [`RADIO_MODES`].
pub const IOS_RADIO_MODES: &[(&str, u64)] = &[("not-supported", 0), ("searching", 1), ("failed", 2), ("active", 3)];
/// The same for [`BATTERY_STATES`].
pub const IOS_BATTERY_STATES: &[(&str, u64)] = &[("discharging", 0), ("charging", 1), ("charged", 2)];

/// A status bar value as the tables here spell it: `simctl` writes the first of [`RADIO_MODES`] `notSupported`.
pub fn status_bar_name(name: &str) -> &str {
    if name == "notSupported" { RADIO_MODES[0] } else { name }
}

/// Index of `name` in `table`.
pub fn index_of(table: &[&str], name: &str) -> Option<u64> {
    table.iter().position(|s| *s == name).map(|i| i as u64)
}

/// The Darwin notification that simulates a biometric attempt.
pub fn biometric_notification(face: bool, matched: bool) -> &'static str {
    match (face, matched) {
        (true, true) => "com.apple.BiometricKit_Sim.pearl.match",
        (true, false) => "com.apple.BiometricKit_Sim.pearl.nomatch",
        (false, true) => "com.apple.BiometricKit_Sim.fingerTouch.match",
        (false, false) => "com.apple.BiometricKit_Sim.fingerTouch.nomatch",
    }
}

/// The Darwin notification whose state is the biometric enrollment flag.
pub const BIOMETRIC_ENROLLMENT: &str = "com.apple.BiometricKit.enrollmentChanged";

/// Refuses a biometric `match` or `nomatch` on an iOS device whose enrollment flag (the state of
/// [`BIOMETRIC_ENROLLMENT`], read as `enrolled`) is clear: the notification reaches nothing
/// (#4207). An unreadable flag (`None`) is let through.
pub fn biometric_match_check(enrolled: Option<u64>, face: bool) -> Result<(), String> {
    if enrolled == Some(0) {
        let kind = if face { "Face ID" } else { "Touch ID" };
        return Err(format!(
            "no {kind} is enrolled on this device, so a match or no-match has nothing to answer: run `biometric {{action: enroll}}` first"
        ));
    }
    Ok(())
}

/// The Darwin notification UIKit in a simulator turns into a shake motion event (`motionBegan`
/// and `motionEnded` with `.motionShake` on the first responder, so SwiftUI's shake handlers too),
/// the one Simulator.app's Device > Shake posted (#2486; measured on iOS 27.2).
pub const SHAKE: &str = "com.apple.UIKit.SimulatorShake";

/// `shake`'s parameters an iOS device can't honor, of those `given`: UIKit's shake is one motion
/// event with no length or strength, so Android's `duration_ms` and `intensity` (its accelerometer
/// swing) are refused rather than ignored. `None` when every one given applies.
pub fn ios_shake_refusal(given: &[&str]) -> Option<String> {
    let swing = given.iter().find(|name| matches!(**name, "duration_ms" | "intensity"))?;
    Some(format!(
        "`{swing}` is Android's (its accelerometer swing); an iOS shake is UIKit's one shake motion event, with no length or strength"
    ))
}

/// The longest Siri phrase `siri` sends, in bytes: a spoken request is a sentence, and the
/// phrase travels as one argument to simee's in-device tool.
pub const SIRI_PHRASE_MAX: usize = 1000;

/// `siri`'s `phrase`, checked before anything reaches the device: trimmed, not empty, no NUL
/// (it is a program argument) and at most [`SIRI_PHRASE_MAX`] bytes. Errors never quote it (a
/// phrase can be anything the caller typed).
pub fn siri_phrase(phrase: &str) -> Result<&str, String> {
    let phrase = phrase.trim();
    if phrase.is_empty() {
        return Err("`phrase` is empty: give the words to say to Siri".into());
    }
    if phrase.contains('\0') {
        return Err("`phrase` contains a NUL character".into());
    }
    if phrase.len() > SIRI_PHRASE_MAX {
        return Err(format!("`phrase` is {} bytes; Siri takes at most {SIRI_PHRASE_MAX}", phrase.len()));
    }
    Ok(phrase)
}

/// What simee's in-device Siri tool answered (`native/siritool.m`): [`SiriReply::Sent`] once
/// assistantd has the request and Siri can take it; `Off` when Siri is turned off on the device;
/// `Unavailable` when the runtime lacks the class or method the tool looks up; `Declined` when
/// SpringBoard dismisses the request at once (Siri flashes "Siri Not Available"). Each carries the
/// reason, ready to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiriReply {
    Sent,
    Off(String),
    Unavailable(String),
    Declined(String),
}

/// The most of the tool's stderr an error quotes, in bytes (its end, where a crash says why).
const SIRI_STDERR_TAIL: usize = 400;

impl SiriReply {
    /// Reads the tool's output: the last non-empty line of `stdout` is `ok`, `off: <why>`,
    /// `unavailable: <why>` or `declined: <code>`; anything else is an error naming what came back,
    /// and one with no answer at all quotes the end of `stderr`.
    pub fn parse(stdout: &str, stderr: &str) -> Result<SiriReply, String> {
        let line = stdout.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("");
        if line == "ok" {
            Ok(SiriReply::Sent)
        } else if let Some(why) = line.strip_prefix("off: ") {
            Ok(SiriReply::Off(why.to_owned()))
        } else if let Some(why) = line.strip_prefix("unavailable: ") {
            Ok(SiriReply::Unavailable(why.to_owned()))
        } else if let Some(code) = line.strip_prefix("declined: ") {
            Ok(SiriReply::Declined(siri_decline_reason(code.trim())))
        } else if line.is_empty() {
            let tail = stderr_tail(stderr);
            Err(if tail.is_empty() {
                "the Siri tool exited without an answer".into()
            } else {
                format!("the Siri tool exited without an answer; its stderr ends: {tail}")
            })
        } else {
            Err(format!("the Siri tool answered `{line}`"))
        }
    }
}

/// Why SpringBoard dismissed a Siri request, from the tool's `declined:` code (the branch of
/// `+[AFUISiriSession availabilityState]` that refused it).
pub fn siri_decline_reason(code: &str) -> String {
    match code {
        "no-network" => "Siri dismissed the request at once (\"Siri Not Available: Data for using Siri is downloading\"): \
             the device has no network path and this runtime has no on-device understanding for its language \
             (iOS 26.5's simulator lacks it); Siri answers on iOS 27.2"
            .into(),
        "locked" => "Siri dismissed the request at once: the device hasn't been unlocked since it booted".into(),
        other => format!("Siri dismissed the request at once (availability `{other}`)"),
    }
}

/// The end of `stderr`, trimmed, at most [`SIRI_STDERR_TAIL`] bytes on a character boundary.
fn stderr_tail(stderr: &str) -> &str {
    let s = stderr.trim();
    let mut start = s.len().saturating_sub(SIRI_STDERR_TAIL);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unknown_content_size_lists_the_valid_ones() {
        let e = super::unknown_content_size("gigantic");
        assert!(e.contains("`gigantic`") && e.contains("accessibility-extra-extra-extra-large") && e.contains("0-11"), "{e}");
        assert_eq!(super::content_size("large").map(|i| super::CONTENT_SIZES[i as usize]), Some("large"));
    }

    #[test]
    fn a_biometric_match_needs_an_enrollment() {
        let e = super::biometric_match_check(Some(0), true).expect_err("nothing enrolled");
        assert!(e.contains("Face ID") && e.contains("enroll"), "{e}");
        assert!(super::biometric_match_check(Some(0), false).expect_err("touch").contains("Touch ID"));
        assert_eq!(super::biometric_match_check(Some(1), true), Ok(()));
        assert_eq!(super::biometric_match_check(None, true), Ok(()), "an unreadable flag doesn't block");
    }

    use super::*;

    #[test]
    fn lookups() {
        assert_eq!(ca_option("blended-layers"), Some(2));
        assert_eq!(ca_option("17"), Some(17));
        assert_eq!(ca_option("nope"), None);
        assert_eq!(content_size("large"), Some(3));
        assert_eq!(content_size("11"), Some(11));
        assert_eq!(content_size("12"), None);
        assert_eq!(index_of(DATA_NETWORKS, "lte"), Some(4));
        assert_eq!(biometric_notification(true, false), "com.apple.BiometricKit_Sim.pearl.nomatch");
    }

    #[test]
    fn an_ios_shake_is_uikits_notification_and_refuses_androids_swing() {
        assert_eq!(SHAKE, "com.apple.UIKit.SimulatorShake");
        assert_eq!(ios_shake_refusal(&["device", "backend", "set"]), None);
        // The first one given is named.
        for (given, named) in
            [(&["device", "duration_ms"][..], "duration_ms"), (&["intensity"], "intensity"), (&["intensity", "duration_ms"], "intensity")]
        {
            let why = ios_shake_refusal(given).unwrap_or_else(|| panic!("{given:?} refused"));
            assert!(why.starts_with(&format!("`{named}` is Android's")), "{why}");
        }
    }

    #[test]
    fn siri_phrases_are_trimmed_and_bounded() {
        assert_eq!(siri_phrase("  what time is it \n"), Ok("what time is it"));
        assert!(siri_phrase(" \t").expect_err("empty").contains("empty"));
        assert!(siri_phrase("a\0b").expect_err("nul").contains("NUL"));
        assert_eq!(siri_phrase(&"a".repeat(SIRI_PHRASE_MAX)).map(str::len), Ok(SIRI_PHRASE_MAX));
        let why = siri_phrase(&"secret ".repeat(200)).expect_err("too long");
        assert!(why.contains("at most 1000") && !why.contains("secret"), "{why}");
    }

    #[test]
    fn the_siri_tools_answers_are_read() {
        assert_eq!(SiriReply::parse("ok\n", ""), Ok(SiriReply::Sent));
        assert_eq!(SiriReply::parse("noise\nok\n\n", ""), Ok(SiriReply::Sent));
        assert_eq!(SiriReply::parse("off: Siri is turned off\n", ""), Ok(SiriReply::Off("Siri is turned off".into())));
        assert_eq!(
            SiriReply::parse("unavailable: no AFSettingsConnection", ""),
            Ok(SiriReply::Unavailable("no AFSettingsConnection".into()))
        );
        assert!(SiriReply::parse("", "").expect_err("nothing").ends_with("without an answer"));
        assert!(SiriReply::parse("what", "").expect_err("other").contains("`what`"));
    }

    #[test]
    fn a_declined_request_says_why_siri_dismissed_it() {
        let Ok(SiriReply::Declined(why)) = SiriReply::parse("declined: no-network\n", "") else { panic!("not declined") };
        assert!(why.contains("Siri Not Available") && why.contains("on-device understanding"), "{why}");
        let Ok(SiriReply::Declined(why)) = SiriReply::parse("declined: locked", "") else { panic!("not declined") };
        assert!(why.contains("unlocked since it booted"), "{why}");
        let Ok(SiriReply::Declined(why)) = SiriReply::parse("declined: 7", "") else { panic!("not declined") };
        assert!(why.contains("`7`"), "{why}");
    }

    #[test]
    fn no_answer_quotes_the_end_of_stderr() {
        let why = SiriReply::parse("\n", "dyld: loading\nAbort trap: 6\n").expect_err("no answer");
        assert!(why.ends_with("its stderr ends: dyld: loading\nAbort trap: 6"), "{why}");
        let long = format!("{}é{}", "x".repeat(10), "y".repeat(SIRI_STDERR_TAIL - 1));
        let why = SiriReply::parse("", &long).expect_err("no answer");
        let tail = why.rsplit("ends: ").next().unwrap_or("");
        assert!(tail.len() <= SIRI_STDERR_TAIL && tail.ends_with('y') && !tail.contains('x'), "{tail}");
    }
}
