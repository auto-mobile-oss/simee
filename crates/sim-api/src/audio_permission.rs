//! The System Audio Recording permission in the audio methods' answers (#4103): what
//! `sim_audio::permission` infers, with the app that needs it named.

use serde_json::{Value, json};
use sim_audio::permission::{Evidence, NAME, State};

/// The app macOS holds responsible for this process, which is the one that needs the permission:
/// `Terminal (com.apple.Terminal)`. `None` when the host can't say.
pub(crate) fn app() -> Option<String> {
    sim_camera::tcc::responsible().map(|r| r.label())
}

/// Adds `permission: {name, state, note}` to a capture's answer, and `warning` when the permission is
/// probably missing.
// Only the iOS backend's captures have evidence; the report is tested everywhere.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn report(out: &mut Value, evidence: Evidence) {
    let state = evidence.state();
    let app = if state == State::Granted { None } else { app() };
    let note = evidence.message(app.as_deref());
    if state == State::LikelyMissing {
        out["warning"] = json!(note);
    }
    out["permission"] = json!({"name": NAME, "state": state, "note": note});
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_that_hears_nothing_from_a_playing_device_warns_and_names_the_permission() {
        let mut out = json!({"capture_id": "cap-1"});
        report(&mut out, Evidence { silent_while_playing_ms: 1050, ..Evidence::default() });
        assert_eq!(out["permission"]["name"], "System Audio Recording");
        assert_eq!(out["permission"]["state"], "likely_missing");
        let warning = out["warning"].as_str().expect("a warning");
        assert!(warning.contains("System Audio Recording") && warning.contains("System Settings"), "{warning}");

        let mut quiet = json!({});
        report(&mut quiet, Evidence::default());
        assert_eq!(quiet["permission"]["state"], "unknown");
        assert!(quiet["permission"]["note"].as_str().is_some_and(|n| n.contains("System Settings")), "{quiet}");
        assert_eq!(quiet.get("warning"), None, "a quiet device is no reason to warn");

        let mut heard = json!({});
        report(&mut heard, Evidence { heard: true, ..Evidence::default() });
        assert_eq!(heard, json!({"permission": {"name": "System Audio Recording", "state": "granted", "note": null}}));
    }
}
