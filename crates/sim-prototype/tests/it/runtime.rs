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

fn base(root: Value) -> Value {
    json!({ "id": "t", "window": { "placement": { "type": "fullscreen" } }, "state": { "n": 0 }, "root": root })
}

fn plus(id: &str) -> Value {
    json!({ "type": "button", "id": id, "label": id, "onTap": [{ "type": "increment", "key": "n" }] })
}

#[test]
fn nodes_in_child_and_list_header_slots_are_reachable() {
    let mut scroll =
        Runtime::show(base(json!({ "type": "scroll", "child": { "type": "column", "children": [plus("b")] } }))).expect("shows");
    scroll.tap("b").expect("tap in a scroll's child");
    assert_eq!(scroll.inspect().state["n"], json!(1));
    let mut spec = base(json!({
        "type": "list", "header": plus("head"), "footer": plus("foot"),
        "repeat": { "items": { "path": "/rows" }, "as": "row", "key": "id" },
        "children": [{ "type": "text", "text": "{row.id}" }]
    }));
    spec["data"] = json!({ "rows": [{ "id": "a" }] });
    let mut list = Runtime::show(spec).expect("shows");
    list.tap("head").expect("tap in a list header");
    list.tap("foot").expect("tap in a list footer");
    assert_eq!(list.inspect().state["n"], json!(2));
}

#[test]
fn a_node_under_an_unevaluated_condition_is_flagged_and_refused() {
    let mut hidden = plus("maybe");
    hidden["visibleWhen"] = json!({ "key": "n", "equals": 5 });
    let mut rt = Runtime::show(base(json!({ "type": "column", "children": [hidden, plus("sure")] }))).expect("shows");
    let flags: Vec<(Option<String>, bool)> = rt.inspect().nodes.into_iter().map(|n| (n.id, n.conditional)).collect();
    assert!(flags.contains(&(Some("maybe".into()), true)) && flags.contains(&(Some("sure".into()), false)), "{flags:?}");
    let error = rt.tap("maybe").expect_err("refused");
    assert!(matches!(&error, RunError::Refused { what, .. } if what.contains("maybe")), "{error}");
    rt.tap("sure").expect("an unconditional sibling still taps");
}

#[test]
fn a_failing_action_list_applies_nothing() {
    let mut rt = Runtime::show(base(plus("p"))).expect("shows");
    let before = rt.inspect();
    let list = [
        json!({ "type": "increment", "key": "n" }),
        json!({ "type": "removeData", "path": "/data/items/3" }),
        json!({ "type": "increment", "key": "n" }),
    ];
    assert!(rt.run(&list).is_err());
    assert_eq!(rt.inspect(), before);
}

#[test]
fn a_state_write_the_spec_rejects_is_rolled_back() {
    let root = json!({ "type": "slider", "id": "s", "stateKey": "n", "min": 0, "max": 10 });
    let mut rt = Runtime::show(base(root)).expect("shows");
    let error = rt.run(&[json!({ "type": "setState", "key": "n", "value": "text" })]);
    assert!(matches!(error, Err(RunError::Invalid(_))), "{error:?}");
    assert_eq!(rt.inspect().state["n"], json!(0));
}

#[test]
fn awaiting_events_the_host_never_produces_is_refused() {
    let mut rt = Runtime::show(base(plus("p"))).expect("shows");
    let filter = EventFilter { kind: Some("change".into()), ..Default::default() };
    assert!(matches!(rt.await_event(&filter, 100), Err(RunError::Refused { .. })));
    assert_eq!(rt.inspect().clock_ms, 0, "the clock didn't move");
}

#[test]
fn stack_events_name_the_stack_and_report_only_moves() {
    let spec = json!({
        "id": "t", "window": { "placement": { "type": "fullscreen" } },
        "root": { "type": "stack", "id": "nav", "start": "a", "screens": {
            "a": { "type": "text", "text": "A" }, "b": { "type": "text", "text": "B" } } }
    });
    let mut rt = Runtime::show(spec).expect("shows");
    rt.run(&[
        json!({ "type": "pop", "stack": "nav" }),
        json!({ "type": "push", "stack": "ghost", "screen": "b" }),
        json!({ "type": "push", "stack": "nav", "screen": "nowhere" }),
        json!({ "type": "push", "stack": "nav", "screen": "b" }),
    ])
    .expect("unknown names and a pop at the root change nothing");
    let any = EventFilter { kind: Some("screen_changed".into()), ..Default::default() };
    let event = rt.await_event(&any, 0).expect("await").expect("one move");
    assert_eq!((event.name.as_deref(), event.payload), (Some("nav"), json!({ "screen": "b", "depth": 2 })));
    assert_eq!(rt.await_event(&any, 0).expect("await"), None, "only the push moved");
}

#[test]
fn dismissed_says_why() {
    let mut rt = Runtime::show(base(plus("p"))).expect("shows");
    rt.run(&[json!({ "type": "dismiss" })]).expect("dismiss");
    let event = rt.await_event(&EventFilter { kind: Some("dismissed".into()), ..Default::default() }, 0).expect("await").expect("event");
    assert_eq!(event.payload, json!({ "reason": "user" }));
}

#[test]
fn a_pager_follows_its_state_key() {
    let mut spec = base(json!({ "type": "pager", "id": "pg", "stateKey": "page", "children": [
        { "type": "text", "text": "One" }, { "type": "text", "text": "Two" }, { "type": "text", "text": "Three" }] }));
    spec["state"] = json!({ "page": 7 });
    let mut rt = Runtime::show(spec).expect("shows");
    let seen = rt.inspect();
    assert_eq!((seen.pages["pg"], seen.state["page"].clone()), (2, json!(2)), "the state key sets the page, clamped");
    rt.run(&[json!({ "type": "setPage", "pager": "pg", "page": 0 })]).expect("setPage");
    let seen = rt.inspect();
    assert_eq!((seen.pages["pg"], seen.state["page"].clone()), (0, json!(0)), "setPage writes the state key");
    let moved = rt.await_event(&EventFilter { kind: Some("page_changed".into()), ..Default::default() }, 0).expect("await").expect("event");
    assert_eq!((moved.name.as_deref(), moved.payload), (Some("pg"), json!(0)));
}

#[test]
fn awaiting_an_event_named_change_is_refused() {
    let mut rt = Runtime::show(base(plus("p"))).expect("shows");
    assert!(matches!(rt.await_event(&named("change"), 100), Err(RunError::Refused { .. })));
    assert_eq!(rt.inspect().clock_ms, 0);
}

#[test]
fn a_drawing_holds_the_live_values_and_leads_back_from_an_element_to_its_actions() {
    let mut rt = Runtime::show(json!({
        "id": "drawn",
        "window": { "placement": { "type": "fullscreen" } },
        "state": { "count": 0 },
        "root": { "type": "stack", "id": "nav", "start": "home", "screens": {
            "home": { "type": "column", "children": [
                { "type": "button", "label": "Plus", "testTag": "plus", "onTap": [{ "type": "increment", "key": "count" }] },
                { "type": "pager", "id": "p", "children": [{ "type": "text", "text": "one" }, { "type": "text", "text": "two" }] },
                { "type": "button", "label": "Go", "onTap": [
                    { "type": "setPage", "pager": "p", "page": "next" },
                    { "type": "push", "stack": "nav", "screen": "more" }
                ] }
            ] },
            "more": { "type": "text", "text": "More" }
        } }
    }))
    .expect("shows");
    let drawing = rt.drawing().expect("drawn");
    let home = &drawing.spec["root"]["screens"]["home"]["children"];
    assert_eq!(home[0]["testTag"], json!("simee-run-0"));
    assert_eq!(home[2]["testTag"], json!("simee-run-1"));
    assert_eq!(home[1]["stateKey"], json!("simee-run-page-0"));
    assert_eq!(drawing.spec["state"]["simee-run-page-0"], json!(0));

    let ids = |all: &[&str]| all.iter().map(ToString::to_string).collect::<Vec<_>>();
    rt.tap_drawn(&drawing, &ids(&["simee-run-0.label", "simee-run-0"])).expect("the button's");
    rt.tap_drawn(&drawing, &ids(&["simee-run-1"])).expect("the second button's");
    assert_eq!(rt.inspect().state["count"], json!(1));
    let after = rt.drawing().expect("drawn");
    assert_eq!(after.spec["root"]["start"], json!("more"), "the top screen is the one drawn first");
    assert_eq!(after.spec["root"]["screens"]["home"]["children"][1]["stateKey"], json!("simee-run-page-0"));
    assert_eq!(after.spec["state"]["simee-run-page-0"], json!(1));
    assert_eq!(after.spec["state"]["count"], json!(1));
    // The running spec keeps no mark.
    assert!(!rt.inspect().state.contains_key("simee-run-page-0"));

    for nothing in [ids(&[]), ids(&["plus"]), ids(&["simee-run-9"])] {
        let error = rt.tap_drawn(&after, &nothing).expect_err("nothing to run");
        assert!(error.to_string().contains("onTap"), "{error}");
    }
}

#[test]
fn a_tap_on_a_repeated_item_runs_only_actions_that_need_no_item() {
    let mut rt = Runtime::show(json!({
        "id": "rows",
        "window": { "placement": { "type": "fullscreen" } },
        "state": { "count": 0, "picked": "" },
        "root": { "type": "column", "repeat": { "items": [{ "name": "a" }, { "name": "b" }], "as": "row" }, "children": [
            { "type": "button", "label": "{row.name}", "onTap": [{ "type": "increment", "key": "count" }] },
            { "type": "button", "label": "Pick", "onTap": [{ "type": "setState", "key": "picked", "value": "{row.name}" }] }
        ] }
    }))
    .expect("shows");
    let drawing = rt.drawing().expect("drawn");
    rt.tap_drawn(&drawing, &["simee-run-0".into()]).expect("needs no item");
    let error = rt.tap_drawn(&drawing, &["simee-run-1".into()]).expect_err("needs the item");
    assert!(matches!(error, RunError::Refused { .. }), "{error}");
    assert_eq!(rt.inspect().state["picked"], json!(""));
}
