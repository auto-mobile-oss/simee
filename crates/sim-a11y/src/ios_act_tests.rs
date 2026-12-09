use serde_json::json;

use super::*;

fn parse(action: &str, args: Value) -> Result<IosAct, String> {
    IosAct::parse(&json!({"window": 7, "key": "button#General", "action": action, "args": args}))
}

fn node(role: Role, label: &str, children: Vec<A11yNode>) -> A11yNode {
    let mut n = A11yNode::new(role);
    n.label = Some(label.to_owned());
    n.children = children;
    n
}

#[test]
fn each_action_name_maps_to_its_uikit_action() {
    for (name, number) in [
        ("click", 2010),
        ("increment", 2004),
        ("decrement", 2005),
        ("show_on_screen", 2003),
        ("scroll_forward", 2006),
        ("scroll_backward", 2007),
        ("scroll_down", 2006),
        ("scroll_up", 2007),
        ("scroll_right", 2008),
        ("scroll_left", 2009),
        ("page_down", 2006),
        ("dismiss", 2013),
        ("focus", 2044),
    ] {
        let act = parse(name, Value::Null).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(act.plan, Plan::Ax(number), "{name}");
        assert_eq!(
            request("{pid=1} {uid=[ID:9 hash:0x1]}", &act.plan).expect("request"),
            json!({"op": "act", "ax": "{pid=1} {uid=[ID:9 hash:0x1]}", "action": number})
        );
    }
}

#[test]
fn only_listed_numbers_reach_the_helper() {
    // 2014 (scroll to a point) aborts SpringBoard with the wrong value: no name sends it.
    let sent: Vec<i32> = ACTIONS.iter().filter_map(|(_, n)| *n).collect();
    assert!(sent.iter().all(|n| [2003, 2004, 2005, 2006, 2007, 2008, 2009, 2010, 2013, 2044].contains(n)), "{sent:?}");
}

#[test]
fn custom_actions_go_by_name() {
    let act = parse("custom:Edit mode", Value::Null).expect("custom");
    assert_eq!(act.plan, Plan::Custom("Edit mode".into()));
    assert_eq!(request("ax", &act.plan).expect("request"), json!({"op": "act", "ax": "ax", "custom": "Edit mode"}));
    assert!(parse("custom:", Value::Null).expect_err("refused").contains("needs the action's name"));
}

#[test]
fn a_long_press_is_held_input_not_a_helper_request() {
    assert_eq!(parse("long_click", Value::Null).expect("long").plan, Plan::Hold(HOLD_MS));
    assert_eq!(parse("press_and_hold", json!({"duration_ms": 2500})).expect("hold").plan, Plan::Hold(2500));
    assert!(parse("press_and_hold", json!({"duration_ms": 0})).is_err());
    assert!(parse("press_and_hold", json!({"duration_ms": MAX_HOLD_MS + 1})).is_err());
    assert!(request("ax", &Plan::Hold(1000)).is_err());
}

#[test]
fn arguments_and_names_are_checked_before_anything_is_sent() {
    let e = parse("click", json!({"text": "x"})).expect_err("refused");
    assert!(e.contains("takes no argument `text`"), "{e}");
    let e = parse("set_progress", Value::Null).expect_err("refused");
    assert!(e.contains("isn't an iOS node action") && e.contains("activate_link"), "{e}");
    let e = parse("activate_link", json!({"occurrence": 1})).expect_err("refused");
    assert!(e.contains("needs `args.text`"), "{e}");
    assert!(parse("activate_link", json!({"text": "  "})).is_err());
    let e = IosAct::parse(&json!({"window": 7, "key": "k", "action": "click", "expect": {"hint": "x"}})).expect_err("refused");
    assert!(e.contains("no field `hint`"), "{e}");
    assert_eq!(
        parse("activate_link", json!({"text": "Terms", "occurrence": 1})).expect("link").plan,
        Plan::Link { text: Some("Terms".into()), occurrence: 1 }
    );
}

#[test]
fn expect_guards_a_recycled_row() {
    let act =
        IosAct::parse(&json!({"window": 1, "key": "k", "action": "click", "expect": {"label": "General", "value": null}})).expect("act");
    let mut row = node(Role::Button, "General", vec![]);
    assert_eq!(act.mismatch(&row), None);
    row.label = Some("Privacy".into());
    assert_eq!(act.mismatch(&row), Some("label"));
    row.label = Some("General".into());
    row.value = Some("On".into());
    assert_eq!(act.mismatch(&row), Some("value"));
}

#[test]
fn a_link_is_picked_by_text_and_occurrence_under_its_owner() {
    let text = node(
        Role::Text,
        "Read the Terms and the terms again, or Privacy",
        vec![node(Role::Link, "Terms", vec![]), node(Role::Link, "terms", vec![]), node(Role::Link, "Privacy", vec![])],
    );
    assert_eq!(link_target(&text, Some("TERMS"), 1).map(|n| n.label.as_deref()), Some(Some("terms")));
    assert_eq!(link_target(&text, Some("privacy"), 0).map(|n| n.label.as_deref()), Some(Some("Privacy")));
    assert!(link_target(&text, Some("Terms"), 2).is_none());
    assert_eq!(link_target(&text, None, 0).map(|n| n.label.as_deref()), Some(Some("Terms")), "no text: the first link");
    let link = node(Role::Link, "Open", vec![]);
    assert_eq!(link_target(&link, None, 0).map(|n| n.label.as_deref()), Some(Some("Open")), "the node itself");
    assert!(link_target(&node(Role::Text, "plain", vec![]), None, 0).is_none());
    // WebKit's `<a>`: a link holding a link with its text, counted once.
    let web = node(
        Role::Web,
        "page",
        vec![
            node(Role::Link, "Terms", vec![node(Role::Link, "Terms", vec![])]),
            node(Role::Link, "terms", vec![node(Role::Link, "terms", vec![])]),
        ],
    );
    let second = link_target(&web, Some("terms"), 1).expect("the second link");
    assert!(std::ptr::eq(second, &web.children[1]), "the second <a>, not the first one's inner link");
}

#[test]
fn offered_follows_the_nodes_actions() {
    let mut button = node(Role::Button, "General", vec![]);
    button.actions = vec!["click".into()];
    assert!(parse("click", Value::Null).expect("click").offered(&button));
    assert!(!parse("increment", Value::Null).expect("inc").offered(&button));
    assert!(parse("long_click", Value::Null).expect("long").offered(&button));
    assert!(parse("show_on_screen", Value::Null).expect("show").offered(&button));
    let mut list = node(Role::ScrollView, "List", vec![]);
    list.actions = vec!["scroll".into()];
    assert!(parse("scroll_forward", Value::Null).expect("fwd").offered(&list));
    assert!(!parse("focus", Value::Null).expect("focus").offered(&list));
    assert!(parse("activate_link", Value::Null).expect("link").offered(&node(Role::Link, "x", vec![])));
}

#[test]
fn the_helpers_answer_is_read_with_its_codes() {
    assert_eq!(
        parse_acted(br#"{"t":"acted","accepted":true,"ax_error":0}"#).expect("acted"),
        Acted { accepted: true, ax_error: 0, offered: None, custom_actions: None }
    );
    assert_eq!(
        parse_acted(br#"{"t":"acted","accepted":false,"ax_error":0,"offered":false,"custom_actions":["Edit mode","Today"]}"#)
            .expect("custom"),
        Acted { accepted: false, ax_error: 0, offered: Some(false), custom_actions: Some(vec!["Edit mode".into(), "Today".into()]) }
    );
    assert!(parse_acted(br#"{"t":"acted","accepted":false,"ax_error":-25200}"#).is_ok_and(|a| !a.accepted && a.ax_error == -25200));
    assert!(parse_acted(br#"{"t":"error","code":"stale","message":"gone"}"#).expect_err("refused").starts_with("stale: "));
    assert!(parse_acted(br#"{"t":"error","code":"unavailable","message":"x"}"#).expect_err("refused").starts_with("unsupported: "));
    assert!(parse_acted(br#"{"t":"error","code":"bad_request","message":"x"}"#).expect_err("refused").starts_with("extract: "));
    assert!(parse_acted(b"nope").expect_err("refused").starts_with("extract: "));
}
