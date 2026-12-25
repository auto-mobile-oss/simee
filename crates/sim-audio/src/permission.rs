//! The System Audio Recording permission (#4103), as far as it can be told without asking for it.
//!
//! macOS has no public call that reads it. A process tap without it starts, returns no error and
//! hands over zeros, so silence is the only sign, and an app that plays digital silence gives the
//! same one, as does a device at volume 0 under an unmuted tap. What is known for sure:
//! - A sample other than zero proves it.
//! - The Screen & System Audio Recording permission covers taps too, and
//!   `CGPreflightScreenCaptureAccess` reads that one without a prompt.
//!
//! Otherwise [`Evidence::state`] infers: a device that played for [`SUSPECT_MS`] into a tap that
//! heard only zeros probably lacks it. The private `TCCAccessPreflight("kTCCServiceAudioCapture")`
//! isn't used: it answers "not asked" on a Mac whose taps work through the other permission.

use serde::Serialize;
use serde_json::Value;

/// What System Settings calls it.
pub const NAME: &str = "System Audio Recording";
/// Where it is granted.
pub const SETTINGS: &str = "System Settings > Privacy & Security > Screen & System Audio Recording";
/// Playing this long with only zeros is suspect (`SilenceWatch.suspect` in `policy.swift`).
pub const SUSPECT_MS: u64 = 1000;

/// What a capture tells about the permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Granted,
    /// Inferred: the device played and the tap heard only zeros.
    LikelyMissing,
    /// Nothing has played yet, so nothing is known.
    Unknown,
}

/// What the helper saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    /// The app holds Screen & System Audio Recording.
    pub screen_access: bool,
    /// A sample other than zero came.
    pub heard: bool,
    /// How long a client of the device was playing before that.
    pub silent_while_playing_ms: u64,
}

impl Evidence {
    /// Takes the helper's `evidence` out of a line of its.
    pub fn take(line: &mut Value) -> Evidence {
        let e = line.as_object_mut().and_then(|m| m.remove("evidence")).unwrap_or_default();
        Evidence {
            screen_access: e["screen_access"] == true,
            heard: e["heard"] == true,
            silent_while_playing_ms: e["silent_while_playing_ms"].as_u64().unwrap_or(0),
        }
    }

    pub fn state(self) -> State {
        if self.heard || self.screen_access {
            State::Granted
        } else if self.silent_while_playing_ms >= SUSPECT_MS {
            State::LikelyMissing
        } else {
            State::Unknown
        }
    }

    /// What to tell the caller; `None` when the permission is there.
    pub fn message(self, app: Option<&str>) -> Option<String> {
        match self.state() {
            State::Granted => None,
            State::LikelyMissing => Some(likely_missing(self.silent_while_playing_ms, app)),
            State::Unknown => Some(format!(
                "the {NAME} permission can't be confirmed until the device plays something: macOS has no public way to read it. \
                 If the capture is silent, {}",
                grant(app)
            )),
        }
    }
}

/// How to allow it.
pub fn grant(app: Option<&str>) -> String {
    let app = app.unwrap_or("the app that started simee (the terminal, IDE or launchd job)");
    format!("turn {app} on in {SETTINGS} (System Audio Recording Only is enough), then restart it and the simee server")
}

/// The inference, worded as one.
pub fn likely_missing(ms: u64, app: Option<&str>) -> String {
    format!(
        "the device played for {ms} ms and the capture heard only digital silence. The {NAME} permission is probably missing \
         (inferred: macOS has no public way to read it, and an app that plays silence or a device at volume 0 sounds the same). \
         To allow it, {}",
        grant(app)
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_silent_tap_of_a_playing_device_names_the_permission_as_an_inference() {
        let mut line = json!({"frames": 1, "evidence": {"screen_access": false, "heard": false, "silent_while_playing_ms": 1200}});
        let e = Evidence::take(&mut line);
        assert_eq!(line, json!({"frames": 1}), "taken out");
        assert_eq!(e.state(), State::LikelyMissing);
        let m = e.message(Some("Terminal (com.apple.Terminal)")).expect("message");
        for want in ["1200 ms", NAME, "probably", "inferred", "Terminal (com.apple.Terminal)", SETTINGS, "restart"] {
            assert!(m.contains(want), "{want}: {m}");
        }
    }

    #[test]
    fn nothing_is_claimed_before_the_device_plays_and_a_sound_or_the_screen_grant_settles_it() {
        let quiet = Evidence { silent_while_playing_ms: SUSPECT_MS - 1, ..Evidence::default() };
        assert_eq!(quiet.state(), State::Unknown);
        let m = quiet.message(None).expect("message");
        assert!(m.contains(NAME) && m.contains("can't be confirmed") && m.contains(SETTINGS) && !m.contains("probably"), "{m}");
        for held in [Evidence { heard: true, ..quiet }, Evidence { screen_access: true, silent_while_playing_ms: 60_000, heard: false }] {
            assert_eq!((held.state(), held.message(None)), (State::Granted, None));
        }
        assert_eq!(Evidence::take(&mut json!({})), Evidence::default(), "a line without evidence claims nothing");
    }

    #[test]
    fn the_helper_and_this_module_agree_on_what_is_suspect() {
        assert!(crate::HELPER_SOURCE.contains("static let suspect: UInt64 = 1_000_000_000"));
        assert_eq!(SUSPECT_MS, 1000);
    }
}
