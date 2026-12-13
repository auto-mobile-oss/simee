//! The device-free runtime beyond the shared traces: show, patch, inspect, tap by node, type,
//! `await_event` and the refusals by name.

use serde_json::{Value, json};
use simee_prototype::events::EventFilter;
use simee_prototype::runtime::{RunError, Runtime};

fn spec() -> Value {
    json!({
        "id": "rt",
        "window": { "placement": { "type": "fullscreen" } },
        "state": { "count": 0, "name": "" },
        "data": { "items": [] },
        "root": {
            "type": "column",
            "children": [
                { "type": "text", "id": "label", "text": "Count {count}" },
                { "type": "button", "id": "plus", "label": "Plus", "onTap": [{ "type": "increment", "key": "count" }] },
                { "type": "button", "id": "ping", "label": "Ping", "onTap": [{ "type": "emit", "name": "pinged", "payload": { "n": 1 } }] },
                { "type": "button", "id": "later", "label": "Later", "onTap": [{
                    "type": "startTimer", "id": "t", "afterMs": 500,
                    "actions": [{ "type": "emit", "name": "late" }]
                }] },
                { "type": "textField", "id": "name", "stateKey": "name", "maxLength": 5 },
                { "type": "text", "id": "plain", "text": "No tap" }
            ]
        }
    })
}

fn named(name: &str) -> EventFilter {
    EventFilter { name: Some(name.into()), ..Default::default() }
}

#[test]
fn show_inspect_tap_and_type() {
    let mut rt = Runtime::show(spec()).expect("shows");
    let seen = rt.inspect();
    assert!(seen.shown);
    assert_eq!(seen.nodes.iter().find(|n| n.id.as_deref() == Some("label")).and_then(|n| n.text.clone()).as_deref(), Some("Count 0"));
    rt.tap("plus").expect("tap");
    rt.tap("plus").expect("tap");
    assert_eq!(rt.inspect().state["count"], json!(2));
    assert_eq!(
        rt.inspect().nodes.iter().find(|n| n.id.as_deref() == Some("label")).and_then(|n| n.text.clone()).as_deref(),
        Some("Count 2")
    );
    rt.type_text("name", "abcdefgh").expect("type");
    assert_eq!(rt.inspect().state["name"], json!("abcde"));
}

#[test]
fn tap_and_type_name_what_is_wrong() {
    let mut rt = Runtime::show(spec()).expect("shows");
    assert_eq!(rt.tap("ghost"), Err(RunError::NoNode("ghost".into())));
    assert!(matches!(rt.tap("plain"), Err(RunError::NoHandler { what: "onTap", .. })));
    assert!(matches!(rt.type_text("plus", "x"), Err(RunError::NoHandler { .. })));
}

#[test]
fn patch_changes_state_and_data_atomically() {
    let mut rt = Runtime::show(spec()).expect("shows");
    rt.tap("plus").expect("tap");
    rt.patch(&json!([{ "op": "replace", "path": "/state/name", "value": "Ann" }, { "op": "add", "path": "/data/items/-", "value": "a" }]))
        .expect("patch");
    let seen = rt.inspect();
    assert_eq!((seen.state["name"].clone(), seen.state["count"].clone()), (json!("Ann"), json!(1)));
    assert_eq!(seen.data, json!({ "items": ["a"] }));
    let before = rt.inspect();
    let error = rt.patch(&json!([{ "op": "replace", "path": "/state/name", "value": "Bo" }, { "op": "remove", "path": "/state/missing" }]));
    assert!(matches!(error, Err(RunError::Invalid(_))), "{error:?}");
    assert_eq!(rt.inspect(), before, "a failed patch changes nothing");
}

#[test]
fn await_event_takes_emits_and_runs_the_clock_for_timers() {
    let mut rt = Runtime::show(spec()).expect("shows");
    rt.tap("ping").expect("tap");
    let event = rt.await_event(&named("pinged"), 0).expect("await").expect("event");
    assert_eq!((event.kind.as_str(), event.payload), ("emit", json!({ "n": 1 })));
    assert_eq!(rt.await_event(&named("pinged"), 0).expect("await"), None, "delivered once");
    rt.tap("later").expect("tap");
    assert_eq!(rt.await_event(&named("late"), 100).expect("await"), None);
    assert_eq!(rt.inspect().clock_ms, 100);
    let late = rt.await_event(&named("late"), 1000).expect("await").expect("fires at 500");
    assert_eq!(late.name.as_deref(), Some("late"));
    assert_eq!(rt.inspect().clock_ms, 500, "the clock stops at the firing");
}

#[test]
fn navigation_shows_the_top_screen_and_reports_it() {
    let mut rt = Runtime::show(json!({
        "id": "nav",
        "window": { "placement": { "type": "fullscreen" } },
        "root": { "type": "stack", "id": "nav", "start": "home", "screens": {
            "home": { "type": "button", "id": "go", "label": "Go", "onTap": [{ "type": "push", "stack": "nav", "screen": "detail" }] },
            "detail": { "type": "text", "id": "title", "text": "Detail" }
        } }
    }))
    .expect("shows");
    assert!(rt.tap("title").is_err(), "the detail screen is not on screen yet");
    rt.tap("go").expect("tap");
    assert!(rt.tap("go").is_err(), "home is covered");
    assert_eq!(rt.inspect().nodes.last().and_then(|n| n.text.as_deref()), Some("Detail"));
    let event =
        rt.await_event(&EventFilter { kind: Some("screen_changed".into()), ..Default::default() }, 0).expect("await").expect("event");
    assert_eq!(event.payload, json!({ "screen": "detail", "depth": 2 }));
}

#[test]
fn what_the_host_cannot_run_is_refused_by_name() {
    for (action, named) in [
        (json!({ "type": "request", "method": "GET", "url": "https://example.com/a", "into": "/data/items" }), "`request`"),
        (json!({ "type": "platform", "call": "haptics.impact" }), "`platform`"),
        (json!({ "type": "scrollTo", "scroll": "s", "to": "end" }), "`scrollTo`"),
        (json!({ "type": "setState", "key": "name", "value": { "now": "iso" } }), "`now`"),
    ] {
        let mut rt = Runtime::show(spec()).expect("shows");
        let error = rt.run(&[action]).expect_err("refused");
        assert!(matches!(&error, RunError::Refused { what, .. } if what.contains(named)), "{error}");
    }
}

#[test]
fn an_invalid_spec_is_refused_with_its_path() {
    assert!(matches!(Runtime::show(json!({ "id": "x" })), Err(RunError::Invalid(_))));
}

#[test]
fn dismiss_ends_the_prototype() {
    let mut rt = Runtime::show(spec()).expect("shows");
    rt.run(&[json!({ "type": "dismiss" })]).expect("dismiss");
    assert_eq!(rt.tap("plus"), Err(RunError::Dismissed));
    assert!(!rt.inspect().shown);
}
