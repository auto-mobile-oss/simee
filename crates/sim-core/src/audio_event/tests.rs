use serde_json::json;

use super::*;

#[test]
fn every_kind_parses_by_its_name() {
    for kind in Kind::ALL {
        assert_eq!(Kind::parse(&json!({"kind": kind.name()})), Ok(kind));
    }
    let unknown = Kind::parse(&json!({"kind": "ring"})).expect_err("unknown");
    assert!(unknown.contains("unknown kind `ring`") && unknown.contains("focus_loss_transient"), "{unknown}");
    assert!(Kind::parse(&json!({})).expect_err("missing").contains("missing `kind`"));
    assert!(Kind::parse(&json!({"kind": 3})).expect_err("number").contains("is a string"));
}

#[test]
fn android_takes_focus_as_an_app_or_a_call_would() {
    assert_eq!(android(Kind::FocusLoss, Some(36)), Ok(Focus::Request { gain: GAIN, usage: USAGE_MEDIA }));
    assert_eq!(android(Kind::FocusLossTransient, Some(30)), Ok(Focus::Request { gain: GAIN_TRANSIENT, usage: USAGE_MEDIA }));
    assert_eq!(android(Kind::InterruptionBegin, None), Ok(Focus::Request { gain: GAIN_TRANSIENT, usage: USAGE_VOICE_COMMUNICATION }));
    assert_eq!(android(Kind::FocusGain, Some(34)), Ok(Focus::Abandon));
    assert_eq!(android(Kind::InterruptionEnd, Some(34)), Ok(Focus::Abandon));
}

#[test]
fn android_refuses_headsets_bluetooth_and_old_images_saying_why() {
    for kind in [Kind::HeadsetConnect, Kind::HeadsetDisconnect] {
        let why = android(kind, Some(36)).expect_err(kind.name());
        assert!(why.contains("no wired headset output") && why.contains("#2953"), "{why}");
    }
    for kind in [Kind::BluetoothConnect, Kind::BluetoothDisconnect] {
        let why = android(kind, Some(36)).expect_err(kind.name());
        assert!(why.contains("#2960"), "{why}");
    }
    let old = android(Kind::FocusLoss, Some(29)).expect_err("API 29");
    assert!(old.contains("API 30") && old.contains("API 29"), "{old}");
}

#[test]
fn ios_names_the_shim_it_waits_for() {
    assert!(IOS_UNSUPPORTED_WHY.contains("#2948") && IOS_UNSUPPORTED_WHY.contains("AVAudioSession"), "{IOS_UNSUPPORTED_WHY}");
}

#[test]
fn the_agent_request_names_the_gain_and_usage() {
    assert_eq!(
        Focus::Request { gain: GAIN_TRANSIENT, usage: USAGE_VOICE_COMMUNICATION }.agent_request(),
        json!({"op": "audio_focus", "action": "request", "gain": 2, "usage": 2})
    );
    assert_eq!(Focus::Abandon.agent_request(), json!({"op": "audio_focus", "action": "abandon"}));
}

#[test]
fn a_granted_request_says_what_the_app_was_sent() {
    let focus = android(Kind::InterruptionBegin, Some(36)).expect("focus");
    let out = outcome(Kind::InterruptionBegin, focus, &json!({"ok": true, "result": 1, "held": true, "was_held": false})).expect("granted");
    assert_eq!(out["sent"], "AUDIOFOCUS_LOSS_TRANSIENT to the app holding audio focus, if any (the agent can't tell whether one did)");
    assert_eq!(out["request"], json!({"action": "request", "gain": "AUDIOFOCUS_GAIN_TRANSIENT", "usage": "USAGE_VOICE_COMMUNICATION"}));
    assert_eq!(
        (out["kind"].as_str(), out["platform"].as_str(), out["held"].as_bool()),
        (Some("interruption_begin"), Some("android"), Some(true))
    );
    let lost =
        outcome(Kind::FocusLoss, android(Kind::FocusLoss, None).expect("focus"), &json!({"result": 1, "held": true})).expect("granted");
    assert_eq!(lost["sent"], "AUDIOFOCUS_LOSS to the app holding audio focus, if any (the agent can't tell whether one did)");
    let again =
        outcome(Kind::FocusLoss, android(Kind::FocusLoss, None).expect("focus"), &json!({"result": 1, "held": true, "was_held": true}))
            .expect("granted");
    assert!(again["sent"].as_str().is_some_and(|s| s.starts_with("nothing:") && s.contains("no app lost focus")), "{again}");
    assert!(lost["limits"].to_string().contains("a later focus_gain sends it nothing"), "{lost}");
}

#[test]
fn a_refused_request_is_an_error_and_an_abandon_says_whether_simee_held_focus() {
    let focus = android(Kind::FocusLossTransient, Some(36)).expect("focus");
    let refused = outcome(Kind::FocusLossTransient, focus, &json!({"result": 0, "held": false})).expect_err("refused");
    assert!(refused.contains("refused the focus request (result 0)"), "{refused}");
    let gave = outcome(Kind::FocusGain, Focus::Abandon, &json!({"result": 1, "held": false, "was_held": true})).expect("abandon");
    assert!(gave["sent"].as_str().is_some_and(|s| s.starts_with("AUDIOFOCUS_GAIN")), "{gave}");
    let none = outcome(Kind::InterruptionEnd, Focus::Abandon, &json!({"result": 1, "held": false, "was_held": false})).expect("abandon");
    assert_eq!(none["sent"], "nothing: simee held no audio focus");
    assert!(outcome(Kind::FocusGain, Focus::Abandon, &json!({"ok": true})).is_err(), "a reply with no result");
}
