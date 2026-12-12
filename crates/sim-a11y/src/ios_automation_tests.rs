use super::*;

const OFF: Switches = Switches { automation: false, app_accessibility: false };
const APP: Switches = Switches { automation: false, app_accessibility: true };
const ON: Switches = Switches { automation: true, app_accessibility: true };

#[test]
fn the_request_says_whether_to_assert() {
    let v: Value = serde_json::from_slice(&request(Mode::Report)).expect("json");
    assert_eq!(v, serde_json::json!({"op": "automation", "assert": false}));
    let v: Value = serde_json::from_slice(&request(Mode::Assert)).expect("json");
    assert_eq!(v["assert"], true);
}

#[test]
fn the_answer_carries_the_prior_and_current_switches() {
    let body = br#"{"t":"automation","prior_automation":false,"prior_app_accessibility":true,"automation":true,"app_accessibility":true}"#;
    assert_eq!(parse_answer(body), Ok(Answer { prior: APP, now: ON, turned_off: false }));
}

#[test]
fn an_answer_missing_a_switch_or_an_error_is_refused() {
    assert!(parse_answer(br#"{"t":"automation","automation":true}"#).expect_err("refused").contains("prior_automation"));
    let e = parse_answer(br#"{"t":"error","code":"bad_request","message":"unknown op"}"#).expect_err("refused");
    assert!(e.contains("bad_request") && e.contains("unknown op"), "{e}");
    assert!(parse_answer(br#"{"t":"pong"}"#).expect_err("refused").contains("pong"));
}

#[test]
fn the_setter_takes_bits_and_prints_its_switches_last() {
    assert_eq!(set_args(APP), ["--switches", "0", "1"]);
    assert_eq!(set_args(ON), ["--switches", "1", "1"]);
    assert_eq!(read_args(), ["--switches"]);
    assert_eq!(parse_set("held 312 ms\n{\"automation\":true,\"app_accessibility\":true}\n\n"), Ok(ON));
    assert!(parse_set("").is_err());
    assert!(parse_set("unavailable: _AXSSetAutomationEnabled\n").is_err());
}

#[test]
fn asserting_restores_what_was_there_before() {
    assert_eq!(restore_target(OFF, false), OFF);
    assert_eq!(restore_target(APP, false), APP);
    assert_eq!(restore_target(ON, false), ON);
    // A prior that says automation on but app accessibility off can't be held: on implies on.
    let odd = Switches { automation: true, app_accessibility: false };
    assert_eq!(restore_target(odd, false), ON);
}

#[test]
fn an_assert_that_outlived_a_runners_session_leaves_both_off() {
    // A runner's session was on when the assert started (prior on) and ended during it: restoring
    // the prior would leave automation mode on with no runner. Its end left both off.
    assert_eq!(restore_target(ON, true), OFF);
    assert_eq!(restore_target(APP, true), OFF);
    assert_eq!(restore_target(OFF, true), OFF);
}

#[test]
fn the_assert_and_stop_requests_hand_the_helper_its_marker() {
    let v: Value = serde_json::from_slice(&assert_request("/s/A.json", "/s/A.lock", "t1")).expect("json");
    assert_eq!(v, serde_json::json!({"op": "automation", "assert": true, "marker": "/s/A.json", "lock": "/s/A.lock", "token": "t1"}));
    let v: Value = serde_json::from_slice(&stop_request()).expect("json");
    assert_eq!(v, serde_json::json!({"op": "automation", "stop": true}));
    let body = br#"{"t":"automation","prior_automation":true,"prior_app_accessibility":true,"automation":false,"app_accessibility":false,"turned_off":true}"#;
    assert_eq!(parse_answer(body), Ok(Answer { prior: ON, now: OFF, turned_off: true }));
}

#[test]
fn a_marker_round_trips() {
    let m = marker(42, 1_000, APP);
    assert_eq!(Marker::from_json(&m.to_json()), Ok(m.clone()));
    let r = m.released();
    assert_eq!((r.owner_pid, r.owner_start_ns, r.token, r.prior), (0, 0, m.token, APP));
}

#[test]
fn a_marker_is_named_for_its_udid_only() {
    assert_eq!(marker_name("e1d7914d-7241-420c-af35-eb2d2fe5bf77").as_deref(), Some("E1D7914D-7241-420C-AF35-EB2D2FE5BF77.json"));
    assert_eq!(marker_name("../etc/passwd"), None);
    assert_eq!(marker_name(""), None);
    assert_eq!(marker_name("booted"), None);
    assert_eq!(lock_name("AB-CD.json"), "AB-CD.lock");
}

#[test]
fn a_dead_owners_marker_is_recovered_a_live_ones_is_held() {
    let m = marker(7, 500, APP).to_json();
    assert_eq!(found(None, |_, _| true), Found::None);
    assert_eq!(found(Some(&m), |_, _| false), Found::Recover(APP));
    assert_eq!(found(Some(&m), |pid, start| (pid, start) == (7, 500)), Found::Held { owner_pid: 7 });
    assert!(matches!(found(Some("{"), |_, _| true), Found::Unreadable(_)));
    let odd = marker(7, 500, Switches { automation: true, app_accessibility: false });
    assert_eq!(found(Some(&odd.to_json()), |_, _| false), Found::Recover(ON));
}

#[test]
fn a_reused_pid_or_a_released_marker_holds_nothing() {
    // The owner's pid now names a process that started later: the owner is gone.
    let m = marker(7, 500, APP).to_json();
    let alive = |pid: u32, start: u64| pid == 7 && start == 900;
    assert_eq!(found(Some(&m), alive), Found::Recover(APP));
    // A marker its owner released (its restore failed) is undone by the next start, even in the
    // owner's own live process.
    let released = marker(7, 500, APP).released().to_json();
    assert_eq!(found(Some(&released), |_, _| true), Found::Recover(APP));
}

#[test]
fn a_recorded_turn_off_is_recovered_as_both_off() {
    let m = Marker { turned_off: true, ..marker(7, 500, ON) }.to_json();
    assert_eq!(found(Some(&m), |_, _| false), Found::Recover(OFF));
    // A marker from before the field reads as nothing turned off.
    let old = r#"{"udid":"AB","owner_pid":7,"owner_start_ns":500,"token":"7-500-1","prior":{"automation":true,"app_accessibility":true}}"#;
    assert_eq!(found(Some(old), |_, _| false), Found::Recover(ON));
}

#[test]
fn a_stop_without_the_helpers_answer_still_sees_a_runners_end() {
    let token = "7-500-1";
    let plain = marker(7, 500, ON).to_json();
    let recorded = Marker { turned_off: true, ..marker(7, 500, ON) }.to_json();
    let others = Marker { turned_off: true, token: "8-1-1".into(), ..marker(8, 1, ON) }.to_json();
    // The helper's answer decides when there is one; a recorded turn-off counts as well.
    assert!(turned_off_at_stop(Some(true), Some(&plain), token, Some(ON)));
    assert!(!turned_off_at_stop(Some(false), Some(&plain), token, Some(OFF)));
    assert!(turned_off_at_stop(Some(false), Some(&recorded), token, Some(ON)));
    // No answer (the connection broke): the marker's record, else automation mode off now.
    assert!(turned_off_at_stop(None, Some(&recorded), token, Some(ON)));
    assert!(turned_off_at_stop(None, Some(&plain), token, Some(OFF)));
    assert!(!turned_off_at_stop(None, Some(&plain), token, Some(ON)));
    // Another claim's record, an unreadable marker or an unread device say nothing.
    assert!(!turned_off_at_stop(None, Some(&others), token, Some(ON)));
    assert!(!turned_off_at_stop(None, Some("{"), token, None));
    assert!(!turned_off_at_stop(None, None, token, None));
}

#[test]
fn the_refusal_starts_with_busy_and_names_the_owner() {
    let m = held_message("AB-CD", 4242);
    assert!(m.starts_with("busy: ") && m.contains("4242") && m.contains("AB-CD"), "{m}");
}

fn marker(owner_pid: u32, owner_start_ns: u64, prior: Switches) -> Marker {
    Marker {
        udid: "E1D7914D-7241-420C-AF35-EB2D2FE5BF77".into(),
        owner_pid,
        owner_start_ns,
        token: "7-500-1".into(),
        prior,
        turned_off: false,
    }
}
