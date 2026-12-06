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
    assert_eq!(parse_answer(body), Ok(Answer { prior: APP, now: ON }));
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
    // Whatever the helper saw while it ran (its own assert), the switches go back.
    assert_eq!(restore_target(Mode::Assert, OFF, Some(true)), OFF);
    assert_eq!(restore_target(Mode::Assert, APP, Some(true)), APP);
    assert_eq!(restore_target(Mode::Assert, ON, Some(false)), ON);
    // A prior that says automation on but app accessibility off can't be held: on implies on.
    let odd = Switches { automation: true, app_accessibility: false };
    assert_eq!(restore_target(Mode::Assert, odd, None), ON);
}

#[test]
fn reporting_undoes_only_the_exit_reset() {
    // A runner turned automation on while the helper watched: the observer's exit would leave it off.
    assert_eq!(restore_target(Mode::Report, OFF, Some(true)), ON);
    // A runner ended while the helper watched: off stays off, not the prior on.
    assert_eq!(restore_target(Mode::Report, ON, Some(false)), Switches { automation: false, app_accessibility: true });
    // The helper turned app accessibility on for its reads and off at exit: left off.
    assert_eq!(restore_target(Mode::Report, OFF, Some(false)), OFF);
    // Another client had app accessibility on: the exit reset turned it off; it comes back.
    assert_eq!(restore_target(Mode::Report, APP, Some(false)), APP);
    // No answer said: as before.
    assert_eq!(restore_target(Mode::Report, ON, None), ON);
}

#[test]
fn only_an_assert_or_an_observer_needs_the_setter() {
    assert!(!needs_restore(Mode::Report, false));
    assert!(needs_restore(Mode::Report, true));
    assert!(needs_restore(Mode::Assert, false));
}

#[test]
fn a_marker_round_trips() {
    let m = Marker { udid: "E1D7914D-7241-420C-AF35-EB2D2FE5BF77".into(), owner_pid: 42, prior: APP };
    assert_eq!(Marker::from_json(&m.to_json()), Ok(m));
}

#[test]
fn a_marker_is_named_for_its_udid_only() {
    assert_eq!(marker_name("e1d7914d-7241-420c-af35-eb2d2fe5bf77").as_deref(), Some("E1D7914D-7241-420C-AF35-EB2D2FE5BF77.json"));
    assert_eq!(marker_name("../etc/passwd"), None);
    assert_eq!(marker_name(""), None);
    assert_eq!(marker_name("booted"), None);
}

#[test]
fn a_dead_owners_marker_is_recovered_a_live_ones_is_held() {
    let m = Marker { udid: "AB".into(), owner_pid: 7, prior: APP }.to_json();
    assert_eq!(found(None, |_| true), Found::None);
    assert_eq!(found(Some(&m), |_| false), Found::Recover(APP));
    assert_eq!(found(Some(&m), |pid| pid == 7), Found::Held { owner_pid: 7 });
    assert!(matches!(found(Some("{"), |_| true), Found::Unreadable(_)));
    let odd = Marker { udid: "AB".into(), owner_pid: 7, prior: Switches { automation: true, app_accessibility: false } };
    assert_eq!(found(Some(&odd.to_json()), |_| false), Found::Recover(ON));
}

#[test]
fn the_refusal_starts_with_busy_and_names_the_owner() {
    let m = held_message("AB-CD", 4242);
    assert!(m.starts_with("busy: ") && m.contains("4242") && m.contains("AB-CD"), "{m}");
}
