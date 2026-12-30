use super::*;
use crate::by_selector::tests::{Fake, button, field, node, screen};

fn wait(f: &mut Fake, p: Value) -> Value {
    let req = Request::parse(&p).expect("parses");
    run(f, &req).expect("answers")
}

fn save() -> Value {
    json!({"text": "Save"})
}

#[test]
fn appear_answers_with_the_element_once_it_shows() {
    let loading = || screen(vec![button("Loading", 0)]);
    let mut f = Fake::showing([loading(), loading(), screen(vec![button("Save", 500)])]);
    let r = wait(&mut f, json!({"selector": save()}));
    assert_eq!((&r["matched"], &r["polls"], &r["waited_ms"]), (&json!(true), &json!(3), &json!(300)));
    assert_eq!((&r["target"]["x"], &r["target"]["y"]), (&json!(200), &json!(550)));
    assert!(f.sent.is_empty() && r.get("reason").is_none());
}

#[test]
fn a_wait_that_runs_out_says_what_was_there() {
    let mut f = Fake::showing([screen(vec![button("Loading", 0)])]);
    let r = wait(&mut f, json!({"selector": save(), "timeout_ms": 400}));
    assert_eq!((&r["matched"], &r["waited_ms"], &r["reason"]), (&json!(false), &json!(400), &json!("no element matches")));
    assert_eq!(r["on_screen"], json!(["Loading"]));
}

#[test]
fn disappear_needs_a_read_that_shows_a_screen_without_it() {
    let mut nothing = screen(vec![]);
    nothing["windows"][0]["root"] = Value::Null;
    let mut f = Fake::showing([screen(vec![button("Save", 0)]), nothing, json!({"broken": true}), screen(vec![button("Done", 0)])]);
    let r = wait(&mut f, json!({"for": "disappear", "selector": save()}));
    assert_eq!((&r["matched"], &r["polls"]), (&json!(true), &json!(4)), "an empty or failed read proves nothing: {r}");
    let mut f = Fake::showing([screen(vec![button("Save", 0)])]);
    let r = wait(&mut f, json!({"for": "disappear", "selector": save(), "timeout_ms": 200}));
    assert_eq!(r["reason"], "it is still there");
}

#[test]
fn clickable_waits_for_the_button_to_be_enabled() {
    let off = node("s", "button", "Save", [100, 500, 200, 100], json!({"enabled": false}));
    let mut f = Fake::showing([screen(vec![off.clone()]), screen(vec![button("Save", 500)])]);
    assert_eq!(wait(&mut f, json!({"for": "clickable", "selector": save()}))["polls"], 2);
    let mut f = Fake::showing([screen(vec![off])]);
    assert_eq!(wait(&mut f, json!({"for": "clickable", "selector": save(), "timeout_ms": 0}))["reason"], "it is disabled");
}

#[test]
fn focused_takes_an_element_or_any() {
    let mut f = Fake::showing([field(false), field(true)]);
    assert_eq!(wait(&mut f, json!({"for": "focused", "selector": {"text": "Name"}}))["polls"], 2);
    let mut f = Fake::showing([field(false), field(true)]);
    assert_eq!(wait(&mut f, json!({"for": "focused"}))["target"]["key"], "f");
}

#[test]
fn text_equals_is_the_whole_text_in_its_own_case() {
    let label = |t: &str| {
        let id = json!({"identifier": "a.b:id/total", "native": {"flags": ["visible_to_user"], "resource-id": "a.b:id/total"}});
        screen(vec![node("total", "text", t, [0, 0, 300, 50], id)])
    };
    let ask = json!({"for": "text_equals", "selector": {"elementId": "total"}, "text": "$12", "timeout_ms": 400});
    let mut f = Fake::showing([label("$1"), label("$12.50"), label("$12")]);
    assert_eq!(wait(&mut f, ask.clone())["polls"], 3);
    let mut f = Fake::showing([label("$120")]);
    assert_eq!(wait(&mut f, ask)["reason"], "it shows \"$120\", not \"$12\"");
    let mut f = Fake::showing([label("done"), label("Done")]);
    assert_eq!(wait(&mut f, json!({"for": "text_equals", "text": "Done"}))["polls"], 2, "any element, when none is named");
}

#[test]
fn count_stable_and_stable_want_the_same_for_a_while() {
    let rows = |n: i32| screen((0..n).map(|i| button("Row", i * 200)).collect());
    let mut f = Fake::showing([rows(1), rows(3), rows(4), rows(4), rows(4)]);
    let r = wait(&mut f, json!({"for": "count_stable", "selector": {"text": "Row"}}));
    assert_eq!((&r["count"], &r["polls"], &r["waited_ms"]), (&json!(4), &json!(5), &json!(600)), "300 ms after the last change");
    let mut f = Fake::showing([rows(1), rows(2), rows(2), rows(2)]);
    assert_eq!(wait(&mut f, json!({"for": "stable"}))["polls"], 4);
    let flicker = (0..20).map(|i| rows(1 + i % 2));
    let r = wait(&mut Fake::showing(flicker), json!({"for": "stable", "timeout_ms": 600}));
    assert_eq!((&r["matched"], &r["reason"]), (&json!(false), &json!("it didn't stay the same for 300 ms")));
}

/// AutoMobile's `settled {quietPeriodMs}` after its `waitFor`.
#[test]
fn quiet_ms_asks_the_condition_to_hold_while_nothing_moves() {
    let at = |y: i32| screen(vec![button("Save", y)]);
    let mut f = Fake::showing([at(900), at(700), screen(vec![]), at(500), at(500), at(500)]);
    let r = wait(&mut f, json!({"selector": save(), "quiet_ms": 300}));
    assert_eq!((&r["matched"], &r["polls"], &r["target"]["y"]), (&json!(true), &json!(6), &json!(550)));
}

#[test]
fn a_cancel_ends_the_wait() {
    let mut f = Fake { cancel_at: Some(2), ..Fake::showing([screen(vec![])]) };
    assert_eq!(wait(&mut f, json!({"selector": save()}))["matched"], false);
    assert_eq!(f.reads, 2);
}

#[test]
fn a_call_that_names_no_condition_is_refused() {
    for (p, says) in [
        (json!({}), "needs `selector`"),
        (json!({"for": "gone"}), "is one of appear, disappear"),
        (json!({"for": "stable", "selector": {"text": "a"}}), "whole screen"),
        (json!({"for": "text_equals", "selector": {"text": "a"}}), "needs `text`"),
        (json!({"selector": {"text": "a"}, "text": "b"}), "text_equals"),
        (json!({"selector": {"txt": "a"}}), "not a selector key"),
        (json!({"for": "stable", "timeout_ms": 90_000}), "at most 60000"),
    ] {
        let e = Request::parse(&p).expect_err(says);
        assert!(e.contains(says), "{p}: {e}");
    }
}

/// A cold UI reader can take seconds to start (iOS's helper); that isn't time the screen was waited on.
#[test]
fn the_time_counts_from_the_end_of_the_first_read() {
    let mut f = Fake::showing([screen(vec![]), screen(vec![button("Save", 0)])]);
    f.first_read_ms = 9_000;
    let r = wait(&mut f, json!({"selector": save(), "timeout_ms": 200}));
    assert_eq!((&r["matched"], &r["waited_ms"]), (&json!(true), &json!(150)));
}

#[test]
fn a_first_read_that_fails_is_the_calls_error() {
    let mut f = Fake { fail: Some("no device".into()), ..Fake::showing([screen(vec![])]) };
    let req = Request::parse(&json!({"selector": save()})).expect("parses");
    assert_eq!(run(&mut f, &req), Err("no device".into()));
    assert_eq!(f.reads, 1);
}

#[test]
fn a_first_read_the_reader_could_not_do_is_waited_through() {
    let busy = "extract: the UI server refused `observe` (extract): IllegalStateException: the window list timed out and the active window \
                couldn't be read";
    let mut f = Fake { fail_first: Some(busy.into()), ..Fake::showing([screen(vec![button("Save", 0)])]) };
    let r = wait(&mut f, json!({"selector": save()}));
    assert_eq!((&r["matched"], &r["polls"]), (&json!(true), &json!(2)), "{r}");
    let mut f = Fake { fail: Some(busy.into()), ..Fake::showing([screen(vec![])]) };
    let r = wait(&mut f, json!({"selector": save(), "timeout_ms": 200}));
    assert_eq!(r["matched"], false);
    assert!(r["reason"].as_str().is_some_and(|why| why.contains("the window list timed out")), "{r}");
}

#[test]
fn a_read_without_the_apps_window_does_not_show_that_an_element_is_gone() {
    // The status bar was read and the app's window wasn't (#5111).
    let partial = || {
        let mut f = screen(vec![]);
        let mut bar = f["windows"][0].clone();
        bar["id"] = json!(8);
        bar["kind"] = json!("system");
        bar["active"] = json!(false);
        bar["focused"] = json!(false);
        f["windows"][0]["root"] = Value::Null;
        f["windows"].as_array_mut().expect("windows").push(bar);
        f
    };
    let mut f = Fake::showing([partial(), screen(vec![button("Done", 0)])]);
    let r = wait(&mut f, json!({"for": "disappear", "selector": save()}));
    assert_eq!((&r["matched"], &r["polls"]), (&json!(true), &json!(2)), "{r}");
    for ask in [json!({"for": "disappear", "selector": save(), "timeout_ms": 200}), json!({"for": "stable", "timeout_ms": 200})] {
        let mut f = Fake::showing([partial()]);
        let r = wait(&mut f, ask);
        assert_eq!(r["matched"], false, "{r}");
        assert!(r["reason"].as_str().is_some_and(|w| w.contains("without its elements")), "{r}");
    }
}

#[test]
fn with_no_selector_only_an_element_on_screen_counts() {
    // #5135: the screen is 2000 px high.
    let at = |y: i32| node("t", "text", "Done", [0, y, 300, 50], json!({"focused": true, "native": {"flags": ["visible_to_user"]}}));
    for ask in [json!({"for": "text_equals", "text": "Done", "timeout_ms": 0}), json!({"for": "focused", "timeout_ms": 0})] {
        let r = wait(&mut Fake::showing([screen(vec![at(5000)])]), ask.clone());
        assert_eq!(r["matched"], json!(false), "{r}");
        assert_eq!(wait(&mut Fake::showing([screen(vec![at(500)])]), ask)["matched"], json!(true));
    }
}

#[test]
fn a_stopwatch_does_not_hold_the_wait_up() {
    let at = |i: i32, save: i32| screen(vec![node("t", "text", &format!("0:0{i}"), [0, 0, 100 + i, 50], json!({})), button("Save", save)]);
    let ticks = |save: fn(i32) -> i32| Fake::showing((0..9).map(|i| at(i, save(i))));
    for ask in [json!({"for": "stable"}), json!({"selector": save(), "quiet_ms": 300})] {
        let r = wait(&mut ticks(|_| 500), ask.clone());
        assert_eq!((&r["matched"], &r["polls"], &r["volatile_nodes"]), (&json!(true), &json!(5), &json!(1)), "{r}");
        let r = wait(&mut ticks(|i| 500 + i), json!({"for": "stable", "timeout_ms": 1000}));
        assert_eq!((&r["matched"], &r["volatile_nodes"]), (&json!(false), &json!(1)), "the button moves: {r}");
    }
    assert!(wait(&mut Fake::showing([at(1, 500)]), json!({"for": "stable"})).get("volatile_nodes").is_none());
}
