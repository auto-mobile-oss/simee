use std::collections::VecDeque;

use serde_json::json;

use super::*;
use sim_core::a11y::Bounds;

fn button(key: &str, label: &str, kind: ButtonKind, x: i32) -> Button {
    Button {
        window: 27,
        key: key.into(),
        label: Some(label.into()),
        kind,
        id: None,
        bounds: Some(Bounds { x, y: 0, width: 100, height: 40 }),
    }
}

fn permission(x: i32) -> Alert {
    Alert {
        kind: Kind::Location,
        title: Some("Allow Maps to access this device's location?".into()),
        message: None,
        buttons: vec![
            button("fg", "While using the app", ButtonKind::Allow, x),
            button("once", "Only this time", ButtonKind::AllowOnce, x),
            button("no", "Don't allow", ButtonKind::Deny, x),
        ],
        window: Some(27),
        process: None,
        system_process: false,
    }
}

fn anr(process_is_system: bool) -> Alert {
    Alert {
        kind: Kind::Anr,
        title: Some("Application Not Responding".into()),
        message: None,
        buttons: vec![button("c", "Close app", ButtonKind::Deny, 0), button("w", "Wait", ButtonKind::Allow, 100)],
        window: Some(5),
        process: Some("com.example".into()),
        system_process: process_is_system,
    }
}

fn policy(mode: Mode) -> Policy {
    Policy { mode, matches: Vec::new() }
}

fn pressed(d: &Decision) -> Option<&str> {
    match d {
        Decision::Press(b) => b.label.as_deref(),
        _ => None,
    }
}

#[test]
fn each_mode_picks_its_button_on_a_permission_prompt() {
    let a = permission(0);
    assert_eq!(pressed(&decide(&a, &policy(Mode::Allow))), Some("While using the app"));
    assert_eq!(pressed(&decide(&a, &policy(Mode::Deny))), Some("Don't allow"));
    assert_eq!(pressed(&decide(&a, &policy(Mode::AllowOnce))), Some("Only this time"));
    assert_eq!(decide(&a, &policy(Mode::Report)), Decision::Report);
}

#[test]
fn allow_once_falls_back_to_allow_where_there_is_no_one_time_button() {
    let mut a = permission(0);
    a.buttons.retain(|b| b.kind != ButtonKind::AllowOnce);
    assert_eq!(pressed(&decide(&a, &policy(Mode::AllowOnce))), Some("While using the app"));
}

#[test]
fn a_mode_never_answers_an_anr_or_a_crash_or_an_app_dialog() {
    for kind in [Kind::Anr, Kind::Crash, Kind::Other] {
        let mut a = anr(false);
        a.kind = kind;
        for mode in [Mode::Allow, Mode::Deny, Mode::AllowOnce] {
            assert_eq!(decide(&a, &policy(mode)), Decision::Unmatched, "{kind:?} {mode:?}");
        }
    }
}

#[test]
fn a_match_entry_answers_what_the_mode_wont_and_beats_the_mode() {
    let p =
        Policy { mode: Mode::Report, matches: vec![Match { text_contains: Some("NOT RESPONDING".into()), button: Some("wait".into()) }] };
    assert_eq!(pressed(&decide(&anr(false), &p)), Some("Wait"));
    let p = Policy { mode: Mode::Allow, matches: vec![Match { text_contains: None, button: Some("don't allow".into()) }] };
    assert_eq!(pressed(&decide(&permission(0), &p)), Some("Don't allow"), "a match with no text fits every alert");
    let p = Policy { mode: Mode::Allow, matches: vec![Match { text_contains: Some("camera".into()), button: Some("Don't allow".into()) }] };
    assert_eq!(pressed(&decide(&permission(0), &p)), Some("While using the app"), "its text isn't in this alert");
}

#[test]
fn a_match_entry_cant_close_a_system_process() {
    let p = Policy { mode: Mode::Report, matches: vec![Match { text_contains: None, button: Some("Close app".into()) }] };
    assert_eq!(decide(&anr(true), &p), Decision::Report);
    assert_eq!(pressed(&decide(&anr(false), &p)), Some("Close app"), "an app's own ANR may be closed by a named match");
}

#[test]
fn matches_parse_and_refuse_what_isnt_one() {
    let ok =
        Policy::matches_from(Some(&json!([{"text_contains": "location", "button": "Don't allow"}, {"button": "OK"}]))).expect("matches");
    assert_eq!(ok.len(), 2);
    assert_eq!(ok[0].text_contains.as_deref(), Some("location"));
    assert_eq!(Policy::matches_from(None), Ok(Vec::new()));
    for bad in [
        json!({"button": "x"}),
        json!([1]),
        json!([{"text_contains": "x"}]),
        json!([{"button": ""}]),
        json!([{"button": "x", "extra": 1}]),
        json!([{"button": "x", "text_contains": 3}]),
        json!([{"button": "x", "leave": true}]),
        json!([{"button": null}]),
        json!([{"leave": false}]),
        json!([{"leave": "yes"}]),
    ] {
        assert!(Policy::matches_from(Some(&bad)).is_err(), "{bad}");
    }
    let many: Vec<_> = (0..=MAX_MATCHES).map(|_| json!({"button": "x"})).collect();
    assert!(Policy::matches_from(Some(&json!(many))).is_err());
}

/// #5480: `leave` on a location prompt while the mode allows the rest.
#[test]
fn a_leave_entry_keeps_its_alert_showing_and_the_mode_answers_the_others() {
    let p = Policy::parse(&json!({"mode": "allow", "match": [{"text_contains": "location", "leave": true}]})).expect("ok").expect("on");
    let mut camera = permission(0);
    camera.kind = Kind::Permission;
    camera.title = Some("Allow Maps to take pictures?".into());
    // The camera prompt is answered, then the location one is up: left at its first read, with no warning.
    let mut io = Script::new(vec![Ok(Some(camera.clone())), Ok(Some(camera)), Ok(Some(permission(0)))]);
    let r = run(Phase::After, &p, &mut io);
    assert_eq!(io.pressed.len(), 1);
    assert_eq!((r.answered.len(), r.reads), (1, 3));
    assert!(r.warnings.is_empty() && !r.is_quiet(), "{r:?}");
    let j = r.to_json();
    assert_eq!((&j["left"], &j["alert"]["kind"]), (&json!(true), &json!("location")));
    // Nothing left, nothing said.
    assert!(run(Phase::After, &p, &mut Script::new(Vec::new())).to_json().get("left").is_none());
}

#[test]
fn a_left_alert_is_not_over_the_answer_limit() {
    let p = Policy::parse(&json!({"mode": "allow", "match": [{"text_contains": "location", "leave": true}]})).expect("ok").expect("on");
    let mut reads = Vec::new();
    for i in 0..MAX_ANSWERS_PER_ACTION {
        let mut a = permission(0);
        a.title = Some(format!("Allow number {i}?"));
        reads.extend([Ok(Some(a.clone())), Ok(Some(a))]);
    }
    reads.push(Ok(Some(permission(0))));
    let r = run(Phase::Before, &p, &mut Script::new(reads));
    assert_eq!(r.answered.len(), MAX_ANSWERS_PER_ACTION as usize);
    assert!(r.left.is_some() && r.warnings.is_empty(), "{r:?}");
}

#[test]
fn a_policy_reads_back_what_it_writes() {
    let p = json!({"mode": "allow_once", "match": [{"text_contains": "location", "leave": true}, {"button": "OK"}]});
    let policy = Policy::parse(&p).expect("ok").expect("on");
    assert_eq!(Policy::to_json(Some(&policy)), p);
    assert_eq!(Policy::parse(&Policy::to_json(None)), Ok(None));
    assert!(Policy::parse(&json!({})).is_err());
}

#[test]
fn modes_parse_in_both_spellings_and_off_is_none() {
    assert_eq!(Mode::parse("allow_once"), Ok(Some(Mode::AllowOnce)));
    assert_eq!(Mode::parse("allowOnce"), Ok(Some(Mode::AllowOnce)));
    assert_eq!(Mode::parse("OFF"), Ok(None));
    assert!(Mode::parse("always").expect_err("an error").contains("off|report|allow|deny|allow_once"));
}

/// A screen of scripted reads: each `read` pops the next; `press` records and may fail.
struct Script {
    reads: VecDeque<Result<Option<Alert>, String>>,
    pressed: Vec<String>,
    press_fails: bool,
    slept: Vec<u64>,
}

impl Script {
    fn new(reads: Vec<Result<Option<Alert>, String>>) -> Script {
        Script { reads: reads.into(), pressed: Vec::new(), press_fails: false, slept: Vec::new() }
    }
}

impl Io for Script {
    fn read(&mut self) -> Result<Option<Alert>, String> {
        self.reads.pop_front().unwrap_or(Ok(None))
    }
    fn press(&mut self, button: &Button) -> Result<(), String> {
        if self.press_fails {
            return Err("the button didn't accept the press".into());
        }
        self.pressed.push(label_of(button));
        Ok(())
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.slept.push(ms);
    }
}

#[test]
fn no_alert_is_a_quiet_report_after_one_read() {
    let mut io = Script::new(vec![Ok(None)]);
    let r = run(Phase::Before, &policy(Mode::Allow), &mut io);
    assert!(r.is_quiet());
    assert_eq!(r.reads, 1);
    assert!(io.slept.is_empty() && io.pressed.is_empty());
}

/// iOS's contacts prompt (#4854): "Continue" only opens a second page, which another process puts up
/// about a second later.
#[test]
fn a_prompt_with_a_second_page_is_answered_to_the_end() {
    let mut first = permission(0);
    first.title = Some("Allow “Ask” to access your contacts?".into());
    first.buttons = vec![button("no", "Don’t Allow", ButtonKind::Deny, 0), button("go", "Continue", ButtonKind::Allow, 0)];
    first.buttons[1].id = Some("kTCCServiceAddressBook-learn-more-button".into());
    let mut second = permission(0);
    second.title = Some("How do you want to share contacts?".into());
    second.buttons = vec![button("some", "Select Contacts", ButtonKind::Other, 0), button("all", "Share All", ButtonKind::Allow, 0)];
    let page = |a: &Alert| Ok(Some(a.clone()));
    // Two reads that agree; the page on its way out, then nothing for a while; the second page.
    let mut reads = vec![page(&first), page(&first), page(&first), Ok(None), Ok(None), Ok(None)];
    let gone = reads.clone();
    reads.extend([page(&second), page(&second), page(&second), Ok(None)]);
    let mut io = Script::new(reads);
    let r = run(Phase::After, &policy(Mode::Allow), &mut io);
    assert_eq!(io.pressed, ["Continue", "Share All"]);
    assert!(r.warnings.is_empty() && r.answered.len() == 2, "{:?}", r.warnings);

    let mut io = Script::new(gone);
    let r = run(Phase::After, &policy(Mode::Allow), &mut io);
    assert_eq!(io.pressed, ["Continue"]);
    assert!(r.warnings.len() == 1 && r.warnings[0].contains("second page"), "{:?}", r.warnings);
}

#[test]
fn an_alert_is_pressed_once_two_reads_agree_and_the_next_read_finds_none() {
    // First read: the dialog sliding in (x moves); the second and third agree; then it is gone.
    let mut io = Script::new(vec![Ok(Some(permission(0))), Ok(Some(permission(40))), Ok(Some(permission(40))), Ok(None)]);
    let r = run(Phase::After, &policy(Mode::Allow), &mut io);
    assert_eq!(io.pressed, ["While using the app"]);
    assert_eq!(io.slept, [250, 250, 250], "two settle reads 250 ms apart, then the wait after the press");
    assert_eq!(r.answered.len(), 1);
    assert_eq!(r.answered[0].button.as_deref(), Some("While using the app"));
    assert!(r.warnings.is_empty());
    assert_eq!(r.phase, "after");
    assert!(r.pressed());
}

#[test]
fn a_dialog_that_never_stops_moving_is_answered_after_eight_settle_reads() {
    let reads: Vec<_> = (0..20).map(|i| Ok(Some(permission(i * 10)))).collect();
    let mut io = Script::new(reads);
    let r = run(Phase::Before, &policy(Mode::Deny), &mut io);
    assert_eq!(io.slept.len(), SETTLE_MAX_READS as usize + 1, "eight settle reads, then the wait after the press");
    assert_eq!(io.pressed.first().map(String::as_str), Some("Don't allow"));
    assert!(r.pressed());
}

#[test]
fn a_dialog_that_goes_away_while_settling_is_not_pressed() {
    let mut io = Script::new(vec![Ok(Some(permission(0))), Ok(None)]);
    let r = run(Phase::Before, &policy(Mode::Allow), &mut io);
    assert!(io.pressed.is_empty());
    assert!(r.is_quiet());
}

#[test]
fn at_most_three_alerts_are_answered_per_phase() {
    // Four different alerts in a row (the title differs, so none is "still showing").
    let alerts: Vec<_> = (0..8)
        .flat_map(|i| {
            let mut a = permission(0);
            a.title = Some(format!("Allow permission {i}?"));
            [Ok(Some(a.clone())), Ok(Some(a))]
        })
        .collect();
    let mut io = Script::new(alerts);
    let r = run(Phase::Before, &policy(Mode::Allow), &mut io);
    assert_eq!(io.pressed.len(), 3);
    assert_eq!(r.answered.len(), 3);
    assert!(r.warnings.iter().any(|w| w.contains("after 3 alerts were answered before this action")), "{:?}", r.warnings);
}

#[test]
fn an_alert_that_stays_after_its_button_is_left_with_a_warning() {
    let mut io = Script::new(vec![Ok(Some(permission(0))), Ok(Some(permission(0))), Ok(Some(permission(0)))]);
    let r = run(Phase::After, &policy(Mode::Allow), &mut io);
    assert_eq!(io.pressed.len(), 1, "not pressed again");
    assert!(r.warnings.iter().any(|w| w.contains("still showing after pressing \"While using the app\"")), "{:?}", r.warnings);
}

#[test]
fn report_mode_presses_nothing_and_says_what_it_saw() {
    let mut io = Script::new(vec![Ok(Some(permission(0)))]);
    let r = run(Phase::Before, &policy(Mode::Report), &mut io);
    assert!(io.pressed.is_empty() && r.answered.is_empty());
    assert!(r.warnings[0].contains("report policy left it"), "{:?}", r.warnings);
    assert!(r.warnings[0].contains("\"Don't allow\""));
}

#[test]
fn an_alert_the_mode_doesnt_answer_is_unmatched_with_a_hint() {
    let mut io = Script::new(vec![Ok(Some(anr(false)))]);
    let r = run(Phase::After, &policy(Mode::Allow), &mut io);
    assert!(io.pressed.is_empty());
    assert!(r.warnings[0].contains("unmatched") && r.warnings[0].contains("match entry"), "{:?}", r.warnings);
}

#[test]
fn a_failed_read_or_press_is_a_warning_never_an_error() {
    let mut io = Script::new(vec![Err("busy: another client".into())]);
    let r = run(Phase::Before, &policy(Mode::Allow), &mut io);
    assert!(r.warnings[0].contains("could not check for a system alert before: busy"), "{:?}", r.warnings);

    let mut io = Script::new(vec![Ok(Some(permission(0))), Ok(Some(permission(0)))]);
    io.press_fails = true;
    let r = run(Phase::Before, &policy(Mode::Allow), &mut io);
    assert!(r.answered.is_empty());
    assert!(r.warnings[0].contains("failed to answer") && r.warnings[0].contains("didn't accept"), "{:?}", r.warnings);
}

#[test]
fn the_report_serializes_what_was_answered() {
    let mut io = Script::new(vec![Ok(Some(permission(0))), Ok(Some(permission(0))), Ok(None)]);
    let r = run(Phase::Before, &policy(Mode::AllowOnce), &mut io);
    let j = r.to_json();
    assert_eq!(j["answered"][0]["button"], "Only this time");
    assert_eq!(j["answered"][0]["kind"], "location");
    assert_eq!(j["answered"][0]["button_kind"], "allow_once");
    assert_eq!(j["reads"], 3);
}

#[test]
fn the_gate_waits_after_a_press_before_it_reads_again() {
    /// Records the order of reads, presses and pauses.
    struct Order(Vec<String>, VecDeque<Option<Alert>>);
    impl Io for Order {
        fn read(&mut self) -> Result<Option<Alert>, String> {
            self.0.push("read".into());
            Ok(self.1.pop_front().flatten())
        }
        fn press(&mut self, b: &Button) -> Result<(), String> {
            self.0.push(format!("press {}", label_of(b)));
            Ok(())
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.0.push(format!("sleep {ms}"));
        }
    }
    let mut io = Order(Vec::new(), vec![Some(permission(0)), Some(permission(0)), None].into());
    run(Phase::Before, &policy(Mode::Allow), &mut io);
    assert_eq!(io.0, ["read", "sleep 250", "read", "press While using the app", "sleep 250", "read"]);
}
