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

/// Status bar data network names in service order.
pub const DATA_NETWORKS: &[&str] = &["hide", "wifi", "3g", "4g", "lte", "lte-a", "lte+", "5g", "5g+", "5g-uwb", "5g-uc"];
/// Wi-Fi / cellular mode names in service order.
pub const RADIO_MODES: &[&str] = &["not-supported", "searching", "failed", "active"];
/// Battery state names in service order.
pub const BATTERY_STATES: &[&str] = &["charging", "charged", "discharging"];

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
/// assistantd has the request; `Off` when Siri is turned off on the device; `Unavailable` when the
/// runtime lacks the class or method the tool looks up. Each carries the tool's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiriReply {
    Sent,
    Off(String),
    Unavailable(String),
}

impl SiriReply {
    /// Reads the tool's stdout: its last non-empty line is `ok`, `off: <why>` or
    /// `unavailable: <why>`; anything else is an error naming what came back.
    pub fn parse(stdout: &str) -> Result<SiriReply, String> {
        let line = stdout.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("");
        if line == "ok" {
            Ok(SiriReply::Sent)
        } else if let Some(why) = line.strip_prefix("off: ") {
            Ok(SiriReply::Off(why.to_owned()))
        } else if let Some(why) = line.strip_prefix("unavailable: ") {
            Ok(SiriReply::Unavailable(why.to_owned()))
        } else if line.is_empty() {
            Err("the Siri tool exited without an answer".into())
        } else {
            Err(format!("the Siri tool answered `{line}`"))
        }
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!(SiriReply::parse("ok\n"), Ok(SiriReply::Sent));
        assert_eq!(SiriReply::parse("noise\nok\n\n"), Ok(SiriReply::Sent));
        assert_eq!(SiriReply::parse("off: Siri is turned off\n"), Ok(SiriReply::Off("Siri is turned off".into())));
        assert_eq!(SiriReply::parse("unavailable: no AFSettingsConnection"), Ok(SiriReply::Unavailable("no AFSettingsConnection".into())));
        assert!(SiriReply::parse("").expect_err("nothing").contains("without an answer"));
        assert!(SiriReply::parse("what").expect_err("other").contains("`what`"));
    }
}
