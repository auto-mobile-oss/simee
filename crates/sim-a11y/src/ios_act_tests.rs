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
fn a_click_and_a_press_held_go_to_the_control_unless_exact() {
    // #4452: the presses that a tap or a long press on a label would be.
    for action in ["click", "long_click", "press_and_hold"] {
        assert!(parse(action, Value::Null).expect(action).promotes(), "{action}");
        let exact = parse(action, json!({"exact": true})).expect(action);
        assert!(exact.exact && !exact.promotes(), "{action}");
        assert!(parse(action, json!({"exact": false})).expect(action).promotes(), "{action}");
        assert!(parse(action, json!({"exact": "yes"})).expect_err(action).contains("`args.exact` must be true or false"), "{action}");
    }
    // Neighboring behavior: every other action acts on the node it names, and takes no `exact`.
    for action in ["focus", "increment", "show_on_screen", "scroll_forward", "dismiss", "custom:Edit", "activate_link"] {
        assert!(!parse(action, Value::Null).expect(action).promotes(), "{action}");
    }
    for action in ["focus", "increment", "show_on_screen"] {
        assert!(parse(action, json!({"exact": true})).expect_err(action).contains("takes no argument `exact`"), "{action}");
    }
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

// ---- Where a press lands -------------------------------------------------------------------

use crate::ios_ax::{Observation, Reply, Screen, Window, WindowKind};

const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

/// The helper's captures: Settings searching with the keyboard up (iOS 27.2), Safari's share sheet
/// (iOS 27.2), Settings > Accessibility read with automation mode off (iOS 27.2 24B8117, iPhone
/// 17, 2026-12-12, #3447: the helper's raw `observe` answer, every row read twice), and Maps under
/// SpringBoard's location alert (iOS 26.5).
fn capture(name: &str) -> Observation {
    let text = match name {
        "accessibility" => include_str!("../testdata/a11y-axserver-accessibility-ios27.2.json"),
        "keyboard" => include_str!("../testdata/a11y-axserver-keyboard-ios27.2.json"),
        "share" => include_str!("../testdata/a11y-axserver-share-ios27.2.json"),
        _ => include_str!("../testdata/a11y-axserver-alert-ios26.5.json"),
    };
    let Reply::Observation(o) = crate::ios_ax::parse(text.as_bytes(), IPHONE_17).expect("parses") else { panic!("not an observation") };
    o
}

/// The window id and the first node of `bundle`'s `class` window that `pick` takes.
fn find<'a>(o: &'a Observation, class: &str, pick: &dyn Fn(&A11yNode) -> bool) -> (i64, &'a A11yNode) {
    fn walk<'a>(n: &'a A11yNode, pick: &dyn Fn(&A11yNode) -> bool) -> Option<&'a A11yNode> {
        if pick(n) {
            return Some(n);
        }
        n.children.iter().find_map(|c| walk(c, pick))
    }
    let (i, id) = crate::ios_wire::window_ids(o)
        .into_iter()
        .find(|&(i, _)| o.windows[i].kind == WindowKind::Application && o.windows[i].class.as_deref() == Some(class))
        .expect("the window");
    (id, walk(&o.windows[i].root, pick).expect("the node"))
}

fn labeled(role: Role, label: &str) -> impl Fn(&A11yNode) -> bool + '_ {
    move |n| n.role == role && n.label.as_deref() == Some(label)
}

fn boxed(role: Role, label: &str, key: &str, (x, y, width, height): (i32, i32, i32, i32), children: Vec<A11yNode>) -> A11yNode {
    let mut n = node(role, label, children);
    n.bounds = Some(Bounds { x, y, width, height });
    n.native.insert("key".into(), json!(key));
    n
}

/// An app's window (a list and, when `tabs`, a tab bar at the bottom) with `rows` in the list.
fn app(rows: Vec<A11yNode>, tabs: bool) -> Observation {
    let mut children = vec![boxed(Role::List, "", "app/UIWindow[0]/list[0]", (0, 0, 1206, 2622), rows)];
    if tabs {
        let bar = boxed(
            Role::Group,
            "Tab Bar",
            "app/UIWindow[0]/tabbar",
            (0, 2400, 1206, 222),
            vec![
                boxed(Role::Button, "Home", "app/UIWindow[0]/tabbar/button[0]", (0, 2400, 603, 222), vec![]),
                boxed(Role::Button, "Search", "app/UIWindow[0]/tabbar/button[1]", (603, 2400, 603, 222), vec![]),
            ],
        );
        children.push(bar);
    }
    let root = boxed(Role::Group, "", "app/UIWindow[0]", (0, 0, 1206, 2622), children);
    let window = Window {
        pid: 7,
        bundle_id: Some("app".into()),
        kind: WindowKind::Application,
        class: Some("UIWindow".into()),
        bounds: Some(Bounds { x: 0, y: 0, width: 1206, height: 2622 }),
        focused: true,
        root,
    };
    Observation {
        windows: vec![window],
        focus: None,
        errors: vec![],
        enabled_app_accessibility: false,
        automation: Some(true),
        voiceover: None,
        helper_ms: 1.0,
        turn: None,
        card_hits: vec![],
        scale: None,
    }
}

fn row(n: usize, y: i32, height: i32) -> A11yNode {
    boxed(Role::Button, &format!("Row {n}"), &format!("app/UIWindow[0]/list[0]/button[{n}]"), (0, y, 1206, height), vec![])
}

fn covered_by(r: Result<(i32, i32), Blocked>) -> Cover {
    match r {
        Err(Blocked::Covered(c)) => c,
        other => panic!("not covered: {other:?}"),
    }
}

#[test]
fn a_row_under_the_keyboard_is_not_pressed() {
    let o = capture("keyboard");
    // Settings' StandBy row (y 1885 to 2041) is behind the keyboard (from y 1638).
    let (id, standby) = find(&o, "UIWindow", &labeled(Role::Button, "StandBy"));
    let c = covered_by(press_point(&o, id, standby, IPHONE_17, 0));
    assert_eq!(c.kind, WindowKind::Keyboard, "{c:?}");
    let reason = Blocked::Covered(c).reason();
    assert!(reason.contains("keyboard window") && reason.contains("nothing was sent"), "{reason}");
}

#[test]
fn a_field_above_the_keyboard_is_pressed_at_its_center() {
    let o = capture("keyboard");
    let (id, field) = find(&o, "UIWindow", &|n| n.role == Role::TextField);
    let center = field.bounds.expect("box").center();
    assert_eq!(press_point(&o, id, field, IPHONE_17, 0), Ok(center));
}

#[test]
fn a_row_under_an_alert_is_not_pressed() {
    let o = capture("alert");
    // Maps' top bar, under SpringBoard's location prompt (an alert window spanning the screen).
    let (id, bar) = find(&o, "EventSourceWindow", &|n| n.bounds == Some(Bounds { x: 0, y: 0, width: 1206, height: 186 }));
    let c = covered_by(press_point(&o, id, bar, IPHONE_17, 0));
    assert_eq!(c.kind, WindowKind::Alert);
    assert_eq!(c.label.as_deref(), Some("Allow “Maps” to use your location?"), "named by its title");
}

#[test]
fn a_row_under_a_tab_bar_is_pressed_only_where_it_shows() {
    // Row 0 is clear; row 1 (y 2300 to 2500) shows above the tab bar (from y 2400); row 2 is under it.
    // Row 3 shows only 15 pixels above the bar: too little for a finger.
    let o = app(vec![row(0, 800, 200), row(1, 2300, 200), row(2, 2430, 150), row(3, 2385, 150)], true);
    let rows = &o.windows[0].root.children[0].children;
    let id = crate::ios_wire::window_ids(&o)[0].1;
    assert_eq!(press_point(&o, id, &rows[0], IPHONE_17, 0), Ok((603, 900)), "the center");
    let (x, y) = press_point(&o, id, &rows[1], IPHONE_17, 0).expect("a visible point");
    assert!((2300..2400).contains(&y) && (0..1206).contains(&x), "({x}, {y}) is in the row's part above the bar");
    let c = covered_by(press_point(&o, id, &rows[2], IPHONE_17, 0));
    assert_eq!(
        (c.kind, c.role, c.label.as_deref()),
        (WindowKind::Application, Role::Button, Some("Search")),
        "the center (603, 2505) is on Search"
    );
    assert!(Blocked::Covered(c).reason().contains("button `Search`"));
    assert!(matches!(press_point(&o, id, &rows[3], IPHONE_17, 0), Err(Blocked::Covered(_))));
}

#[test]
fn a_press_inside_the_node_lands_on_it_and_off_screen_is_refused() {
    // A label inside the row is the row's own: pressing there presses the row.
    let mut with_label = row(0, 800, 200);
    with_label.children = vec![boxed(Role::Text, "Row 0", "app/UIWindow[0]/list[0]/button[0]/text[0]", (40, 850, 400, 100), vec![])];
    let o = app(vec![with_label, row(1, 3000, 200)], false);
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let rows = &o.windows[0].root.children[0].children;
    assert_eq!(press_point(&o, id, &rows[0], IPHONE_17, 0), Ok((603, 900)));
    assert_eq!(press_point(&o, id, &rows[1], IPHONE_17, 0), Err(Blocked::OffScreen));
    assert!(Blocked::OffScreen.reason().contains("show_on_screen"));
}

#[test]
fn the_tap_after_a_refusal_needs_the_node_unchanged() {
    let before = app(vec![row(0, 800, 200)], false);
    let id = crate::ios_wire::window_ids(&before)[0].1;
    let key = "app/UIWindow[0]/list[0]/button[0]";
    assert_eq!(fallback_point(&before, &before.clone(), id, key, None, IPHONE_17, 0), Ok((603, 900)));
    // A switch that toggled though its activation answered a failure: no second toggle.
    let mut toggled = before.clone();
    toggled.windows[0].root.children[0].children[0].checked = Some(true);
    let e = fallback_point(&before, &toggled, id, key, None, IPHONE_17, 0).expect_err("changed");
    assert!(e.contains("may have run anyway") && e.contains("no tap"), "{e}");
    // A row that navigated away.
    let gone = app(vec![], false);
    assert!(fallback_point(&before, &gone, id, key, None, IPHONE_17, 0).is_err());
    // A screen that gained a sheet: the window changed.
    let mut sheet = before.clone();
    sheet.windows[0].root.children.push(boxed(Role::Group, "Sheet", "app/UIWindow[0]/sheet", (0, 1300, 1206, 1322), vec![]));
    assert!(fallback_point(&before, &sheet, id, key, None, IPHONE_17, 0).is_err());
}

#[test]
fn the_action_numbers_run_on_the_runtimes_they_were_checked_on() {
    for id in [
        "com.apple.CoreSimulator.SimRuntime.iOS-26-5",
        "com.apple.CoreSimulator.SimRuntime.iOS-27-1",
        "com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4",
    ] {
        assert_eq!(runtime_refusal(id), None, "{id}");
    }
    let e = runtime_refusal("com.apple.CoreSimulator.SimRuntime.iOS-18-6").expect("refused");
    assert!(e.contains("iOS 26.5 through 27.2") && e.contains("iOS 18.6"), "{e}");
    assert!(runtime_refusal("com.apple.CoreSimulator.SimRuntime.iOS-28-0").is_some());
    assert_eq!(runtime_refusal("com.apple.CoreSimulator.SimRuntime.watchOS-27-2"), None);
    let watch = runtime_refusal("com.apple.CoreSimulator.SimRuntime.watchOS-26-5").expect("not checked");
    assert!(watch.contains("watchOS 27.2 (") && watch.contains("runtime is watchOS 26.5"), "{watch}");
    assert!(runtime_refusal("com.apple.CoreSimulator.SimRuntime.tvOS-26-5").expect("tvOS").contains("tvOS 26.5"));
    assert!(platform_refusal("com.apple.CoreSimulator.SimRuntime.tvOS-26-5").expect("tvOS").contains("focus_navigate"));
    assert!(platform_refusal("com.apple.CoreSimulator.SimRuntime.xrOS-27-2").is_some());
    for id in ["iOS-27-2", "watchOS-27-2"] {
        assert_eq!(platform_refusal(&format!("com.apple.CoreSimulator.SimRuntime.{id}")), None);
    }
    assert!(runtime_refusal("").expect("unknown").contains("unknown"));
}

#[test]
fn a_floating_bars_host_view_covers_nothing_but_its_search_field_does() {
    // Settings on iOS 27.2: a floating bar's host views lie over the whole list below the
    // navigation bar (unlabeled groups from y 186), and the search capsule (y 2394 to 2538) sits
    // under a group of no size.
    let mut o = app(vec![row(0, 2233, 156), row(1, 2389, 156)], false);
    let field = boxed(Role::TextField, "Search", "app/UIWindow[0]/bar/host/none/capsule/text_field[0]", (84, 2424, 1038, 84), vec![]);
    let capsule = boxed(Role::Group, "", "app/UIWindow[0]/bar/host/none/capsule", (84, 2394, 1038, 144), vec![field]);
    let none = boxed(Role::Group, "", "app/UIWindow[0]/bar/host/none", (0, 186, 0, 0), vec![capsule]);
    let host = boxed(Role::Group, "", "app/UIWindow[0]/bar/host", (0, 186, 1206, 2436), vec![none]);
    let bar = boxed(Role::Group, "Toolbar", "app/UIWindow[0]/bar", (0, 0, 1206, 2622), vec![host]);
    o.windows[0].root.children.push(bar);
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let rows = &o.windows[0].root.children[0].children;
    assert_eq!(press_point(&o, id, &rows[0], IPHONE_17, 0), Ok((603, 2311)), "the row above the capsule");
    let c = covered_by(press_point(&o, id, &rows[1], IPHONE_17, 0));
    assert_eq!((c.role, c.label.as_deref(), c.at), (Role::TextField, Some("Search"), (603, 2467)), "named at the center");
}

#[test]
fn an_ipad_columns_floating_bar_covers_nothing_but_what_is_on_it() {
    // Contacts on an 11-inch iPad, iOS 27.2: the list's column (1180 of 2360 pixels) has a floating
    // bar's container of its own, as large as the column, labeled and after what it lies over.
    let screen = Screen { scale: 2.0, width_px: 1640, height_px: 2360 };
    let page = |class: &str, on_it: Vec<A11yNode>| {
        let mut o = landscape(vec![]);
        let w = &mut o.windows[0];
        w.bounds = Some(Bounds { x: 0, y: 0, width: 2360, height: 1640 });
        w.root.bounds = w.bounds;
        let add = boxed(Role::Button, "Add", "app/UIWindow[0]/column/button[1]", (1080, 72, 72, 72), vec![]);
        let host = boxed(Role::Group, "", "app/UIWindow[0]/column/bar/host", (0, 0, 1180, 1640), on_it);
        let mut bar = boxed(Role::Group, "Toolbar", "app/UIWindow[0]/column/bar", (0, 0, 1180, 1640), vec![host]);
        bar.native.insert("class".into(), class.into());
        w.root.children = vec![boxed(Role::Group, "", "app/UIWindow[0]/column", (0, 0, 1180, 1640), vec![add, bar])];
        o
    };
    let press =
        |o: &Observation| press_point(o, crate::ios_wire::window_ids(o)[0].1, &o.windows[0].root.children[0].children[0], screen, 1);
    assert_eq!(press(&page("_UIFloatingBarContainerView", vec![])), Ok((1116, 108)));
    let field = boxed(Role::TextField, "Search", "app/UIWindow[0]/column/bar/host/text_field[0]", (900, 40, 280, 120), vec![]);
    assert_eq!(
        covered_by(press(&page("_UIFloatingBarContainerView", vec![field]))).label.as_deref(),
        Some("Search"),
        "what is on the bar covers"
    );
    assert_eq!(covered_by(press(&page("UIView", vec![]))).label.as_deref(), Some("Toolbar"), "another labeled view does");
}

#[test]
fn an_ipad_columns_navigation_bar_is_above_its_page() {
    // Contacts on an 11-inch iPad, iOS 27.2: a column's navigation controller lists its bar before
    // its page, whose list runs under the bar, and neither is as large as the window.
    let screen = Screen { scale: 2.0, width_px: 1640, height_px: 2360 };
    let classed = |class: &str, mut n: A11yNode| {
        n.native.insert("base_class".into(), class.into());
        n
    };
    let mut o = landscape(vec![]);
    let w = &mut o.windows[0];
    w.bounds = Some(Bounds { x: 0, y: 0, width: 2360, height: 1640 });
    w.root.bounds = w.bounds;
    let add = boxed(Role::Button, "Add", "app/bar/button[0]", (1080, 72, 72, 72), vec![]);
    let bar = classed("UINavigationBar", boxed(Role::Group, "", "app/bar", (0, 64, 1180, 216), vec![add]));
    // One row is scrolled under the button, one under the bar beside it.
    let under = boxed(Role::ListItem, "under", "app/page/list/row[0]", (1084, 76, 64, 64), vec![]);
    let beside = boxed(Role::ListItem, "beside", "app/page/list/row[1]", (100, 60, 600, 96), vec![]);
    let list = boxed(Role::List, "", "app/page/list", (0, 0, 1180, 1640), vec![under, beside]);
    let page = classed("UINavigationTransitionView", boxed(Role::Group, "", "app/page", (0, 0, 1180, 1640), vec![list]));
    w.root.children = vec![boxed(Role::Group, "", "app/column", (0, 0, 1180, 1640), vec![bar, page])];
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let column = &o.windows[0].root.children[0];
    let press = |n: &A11yNode| press_point(&o, id, n, screen, 1);
    let rows = &column.children[1].children[0].children;
    assert_eq!(press(&column.children[0].children[0]), Ok((1116, 108)), "the bar's button");
    assert_eq!(covered_by(press(&rows[0])).label.as_deref(), Some("Add"), "a row under the button");
    assert_eq!(press(&rows[1]), Ok((400, 108)), "a row that shows through the bar's empty part");
}

/// An app's window turned to landscape on the 1206x2622 screen: 2622x1206, as the helper reads it
/// (#2822), with `rows` in its list.
fn landscape(rows: Vec<A11yNode>) -> Observation {
    let mut o = app(rows, false);
    let w = &mut o.windows[0];
    w.bounds = Some(Bounds { x: 0, y: 0, width: 2622, height: 1206 });
    w.root.bounds = w.bounds;
    w.root.children[0].bounds = w.bounds;
    o
}

#[test]
fn a_landscape_node_past_the_portrait_width_is_pressed_at_its_center() {
    // A button on the right of a landscape window (x 1800 to 2400): past the portrait screen's
    // 1206 pixels, inside the turned display's 2622.
    let button = boxed(Role::Button, "Done", "app/UIWindow[0]/list[0]/button[0]", (1800, 500, 600, 200), vec![]);
    let o = landscape(vec![button]);
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let done = &o.windows[0].root.children[0].children[0];
    assert_eq!(press_point(&o, id, done, IPHONE_17, 1), Ok((2100, 600)), "a quarter turn");
    assert_eq!(press_point(&o, id, done, IPHONE_17, 3), Ok((2100, 600)), "three quarter turns");
    // A wide row is pressed at its own center, not the center of its part left of x 1206.
    let wide = boxed(Role::Button, "Row", "app/UIWindow[0]/list[0]/button[0]", (0, 500, 2622, 200), vec![]);
    let o = landscape(vec![wide]);
    assert_eq!(press_point(&o, id, &o.windows[0].root.children[0].children[0], IPHONE_17, 1), Ok((1311, 600)));
}

#[test]
fn portrait_still_clips_to_the_portrait_screen() {
    // The same node in portrait is off the 1206 pixel wide screen.
    let button = boxed(Role::Button, "Done", "app/UIWindow[0]/list[0]/button[0]", (1800, 500, 600, 200), vec![]);
    let mut o = app(vec![button], false);
    // A window with no bounds falls back to the display's box; nor has its list one (a list's box
    // clips what it holds, #4190).
    o.windows[0].bounds = None;
    o.windows[0].root.children[0].bounds = None;
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let done = &o.windows[0].root.children[0].children[0];
    assert_eq!(press_point(&o, id, done, IPHONE_17, 0), Err(Blocked::OffScreen));
    assert_eq!(press_point(&o, id, done, IPHONE_17, 2), Err(Blocked::OffScreen), "upside down is portrait's size");
    // Turned, the windowless fallback is the landscape display: the button is on it.
    assert_eq!(press_point(&o, id, done, IPHONE_17, 1), Ok((2100, 600)));
}

/// SpringBoard's windows as iOS 27.2 reads them over an app: the status bar (in the switcher's
/// window, y 0 to 162) and the Dynamic Island (x 415, y 42, 376 by 110), each in a window spanning
/// the screen.
fn with_springboard(mut o: Observation) -> Observation {
    let sb = |class: &str, child: A11yNode| {
        let key = format!("com.apple.springboard/{class}[0]");
        let root = boxed(
            Role::Group,
            "",
            &key,
            (0, 0, 1206, 2622),
            vec![boxed(Role::Group, "", &format!("{key}/group[0]"), (0, 0, 1206, 2622), vec![child])],
        );
        Window {
            pid: 1,
            bundle_id: Some("com.apple.springboard".into()),
            kind: WindowKind::System,
            class: Some(class.into()),
            bounds: Some(Bounds { x: 0, y: 0, width: 1206, height: 2622 }),
            focused: false,
            root,
        }
    };
    let clock = boxed(Role::Text, "11:56", "sb/bar/time", (158, 67, 129, 61), vec![]);
    let bar = boxed(Role::Group, "", "sb/bar", (0, 0, 1206, 162), vec![clock]);
    o.windows.push(sb("SBMainSwitcherWindow", bar));
    o.windows.push(sb("SBSystemApertureWindow", boxed(Role::Group, "", "sb/island", (415, 42, 376, 110), vec![])));
    o
}

#[test]
fn springboards_status_bar_and_island_cover_an_apps_node() {
    // Row 0 is under the status bar; row 1 (y 100 to 400) shows below it; row 2 is clear.
    let o = with_springboard(app(vec![row(0, 0, 150), row(1, 100, 300), row(2, 800, 200)], false));
    let id = crate::ios_wire::window_ids(&o).into_iter().find(|&(i, _)| o.windows[i].kind == WindowKind::Application).expect("app").1;
    let rows = &o.windows[0].root.children[0].children;
    let c = covered_by(press_point(&o, id, &rows[0], IPHONE_17, 0));
    assert_eq!(c.kind, WindowKind::System, "{c:?}");
    assert!(Blocked::Covered(c).reason().contains("system window"));
    let (_, y) = press_point(&o, id, &rows[1], IPHONE_17, 0).expect("below the bar");
    assert!(y >= 162 + 48, "y {y} is a margin below the status bar");
    assert_eq!(press_point(&o, id, &rows[2], IPHONE_17, 0), Ok((603, 900)));
}

/// Under Display Zoom the screen recording indicator's full-screen view reads a pixel short (iOS
/// 27.2: 2621 of 2622). It covers nothing; a view that is really smaller still does.
#[test]
fn a_full_screen_view_rounded_a_pixel_short_covers_nothing() {
    for (height, covers) in [(2621, false), (2620, false), (2600, true)] {
        let mut o = with_springboard(app(vec![row(0, 800, 200)], false));
        let view = &mut o.windows.last_mut().expect("the aperture window").root.children[0];
        view.children.clear();
        view.bounds = Some(Bounds { x: 0, y: 0, width: 1206, height });
        let id = crate::ios_wire::window_ids(&o).into_iter().find(|&(i, _)| o.windows[i].kind == WindowKind::Application).expect("app").1;
        let pressed = press_point(&o, id, &o.windows[0].root.children[0].children[0], IPHONE_17, 0);
        assert_eq!(matches!(pressed, Err(Blocked::Covered(_))), covers, "{height}: {pressed:?}");
    }
}

/// Once a keyboard has been up, SpringBoard keeps the view it stood in at the bottom of the screen
/// (iOS 27.2: y 1638 to 2622, `inputView`), which draws nothing.
#[test]
fn the_place_a_keyboard_had_covers_nothing() {
    let mut o = with_springboard(app(vec![row(0, 2300, 200)], false));
    let place = &mut o.windows[2].root.children[0].children[0];
    place.bounds = Some(Bounds { x: 0, y: 1638, width: 1206, height: 984 });
    let id = crate::ios_wire::window_ids(&o).into_iter().find(|&(i, _)| o.windows[i].kind == WindowKind::Application).expect("app").1;
    let at = |o: &Observation| press_point(o, id, &o.windows[0].root.children[0].children[0], IPHONE_17, 0);
    assert_eq!(covered_by(at(&o)).kind, WindowKind::System, "any other view there does");
    o.windows[2].root.children[0].children[0].native.insert("class".into(), "_UIRemoteKeyboardPlaceholderView".into());
    assert_eq!(at(&o), Ok((603, 2400)));
}

/// A folded iPhone Duo's home screen window stays under the app in front with the shade behind its status
/// bar (iOS 27.2: 300 pixels across the screen), which draws nothing over the app (#4052).
#[test]
fn a_home_screens_status_bar_shade_covers_nothing() {
    let mut o = with_springboard(app(vec![row(0, 170, 120)], false));
    let mut home = o.windows[1].clone();
    home.class = Some("SBHomeScreenWindow".into());
    home.root = boxed(Role::Group, "", "home", (0, 0, 1206, 2622), vec![boxed(Role::Group, "", "shade", (0, 0, 1206, 300), vec![])]);
    o.windows.push(home);
    let id = crate::ios_wire::window_ids(&o).into_iter().find(|&(i, _)| o.windows[i].kind == WindowKind::Application).expect("app").1;
    let at = |o: &Observation| press_point(o, id, &o.windows[0].root.children[0].children[0], IPHONE_17, 0);
    assert_eq!(covered_by(at(&o)).key.as_deref(), Some("shade"), "any other view there does");
    o.windows.last_mut().expect("home").root.children[0].native.insert("class".into(), "SBStatusBarLegibilityGradientView".into());
    assert!(at(&o).is_ok(), "{:?}", at(&o));
}

/// An unfolded iPhone Duo's SpringBoard still lists the outer screen's home screen window, icons
/// and all, and that screen is dark (iOS 27.2: UIKit's display 1, the inner screen its display 3).
#[test]
fn a_duos_dark_home_screen_covers_nothing() {
    let inner = Screen { scale: 3.0, width_px: 2007, height_px: 2853 };
    let mut o = app(vec![row(0, 1151, 156)], false);
    let full = Some(Bounds { x: 0, y: 0, width: 2007, height: 2853 });
    (o.windows[0].bounds, o.windows[0].root.bounds) = (full, full);
    let icon = boxed(Role::Button, "Health", "sb/home/health", (0, 1000, 1206, 400), vec![]);
    o.windows.push(Window {
        pid: 1,
        bundle_id: Some("com.apple.springboard".into()),
        kind: WindowKind::System,
        class: Some("SBHomeScreenWindow".into()),
        bounds: Some(Bounds { x: 0, y: 0, width: 1398, height: 2034 }),
        focused: false,
        root: boxed(Role::Group, "", "com.apple.springboard/SBHomeScreenWindow[0]", (0, 0, 1398, 2034), vec![icon]),
    });
    let press = |o: &Observation| {
        let id = crate::ios_wire::window_ids(o).into_iter().find(|&(i, _)| o.windows[i].kind == WindowKind::Application).expect("app").1;
        press_point(o, id, &o.windows[0].root.children[0].children[0], inner, 0)
    };
    let on = |o: &mut Observation, app: i64, home: i64| {
        o.windows[0].root.native.insert("window_display".into(), json!(app));
        o.windows[1].root.native.insert("window_display".into(), json!(home));
    };
    assert_eq!(covered_by(press(&o)).label.as_deref(), Some("Health"), "a read that names no displays");
    on(&mut o, 3, 1);
    assert_eq!(press(&o), Ok((603, 1229)));
    on(&mut o, 3, 3);
    assert_eq!(covered_by(press(&o)).label.as_deref(), Some("Health"), "the same screen");
}

#[test]
fn springboards_own_nodes_are_not_covered_by_springboard() {
    // A SpringBoard node (the status bar's clock) counts only the windows above its own: the
    // windows below it in SpringBoard (the Dynamic Island's) don't cover it.
    let o = with_springboard(app(vec![], false));
    let (i, id) = crate::ios_wire::window_ids(&o)
        .into_iter()
        .find(|&(i, _)| o.windows[i].class.as_deref() == Some("SBMainSwitcherWindow"))
        .expect("sb");
    let clock = &o.windows[i].root.children[0].children[0].children[0];
    assert_eq!(press_point(&o, id, clock, IPHONE_17, 0), Ok((222, 97)));
}

/// Safari's share sheet on iOS 27.2 as the helper reads it: the page's Back button under the sheet,
/// the popover's dimming view ("dismiss popup") over the whole window, and the sheet's items, drawn
/// by the share sheet's process in its own window context, boxed in the sheet's own space (from the
/// window's top left, though the sheet shows at the bottom).
fn share_sheet() -> Observation {
    let context = |mut n: A11yNode, c: u64| {
        n.native.insert("window_context".into(), json!(c));
        n
    };
    let back = context(boxed(Role::Button, "Back", "app/UIWindow[0]/list[0]/button[0]", (102, 2376, 144, 144), vec![]), 7);
    let mut o = app(vec![back], false);
    let mut dim = boxed(Role::Group, "dismiss popup", "app/UIWindow[0]/sheet/dim", (0, 0, 1206, 2622), vec![]);
    dim.native.insert("class".into(), json!("_UIPopoverDimmingView"));
    dim.identifier = Some("PopoverDismissRegion".into());
    let copy = context(boxed(Role::ListItem, "Copy", "app/UIWindow[0]/sheet/remote/copy", (59, 751, 246, 403), vec![]), 9);
    let remote = context(boxed(Role::Group, "", "app/UIWindow[0]/sheet/remote", (0, 0, 1152, 1154), vec![copy]), 9);
    let sheet = boxed(Role::Group, "", "app/UIWindow[0]/sheet", (0, 0, 1206, 2622), vec![dim, remote]);
    o.windows[0].root.native.insert("window_context".into(), json!(7));
    o.windows[0].root.children.push(sheet);
    o
}

#[test]
fn a_node_under_a_sheets_dimming_view_is_not_pressed() {
    // On device the press went to the sheet (its Copy item) before dimming views covered.
    let o = share_sheet();
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let back = &o.windows[0].root.children[0].children[0];
    let c = covered_by(press_point(&o, id, back, IPHONE_17, 0));
    assert_eq!((c.label.as_deref(), c.at), (Some("dismiss popup"), (174, 2448)), "{c:?}");
}

#[test]
fn a_share_sheet_item_placed_in_the_windows_space_is_pressed_inside_its_box() {
    // #2838: observe moves the sheet's items to where the sheet shows (News at 86, 1828 pixels,
    // 246 x 361), so its box is the screen's and the press lands on it, not on the page behind.
    let o = capture("share");
    let (id, news) = find(&o, "MobileSafariWindow", &|n| n.role == Role::ListItem && n.label.as_deref() == Some("News"));
    assert_eq!(news.native.get("remote_view"), Some(&json!(true)));
    let b = news.bounds.expect("a box");
    let (x, y) = press_point(&o, id, news, IPHONE_17, 0).expect("pressed");
    assert!(x >= b.x && x < b.x + b.width && y >= b.y && y < b.y + b.height, "({x}, {y}) outside {b:?}");
    assert_eq!((x, y), (b.x + b.width / 2, b.y + b.height / 2));
    // The sheet's floating Toolbar spans the sheet and draws nothing there: Copy, past it in the
    // tree, is pressed on its own box too.
    let (_, copy) = find(&o, "MobileSafariWindow", &|n| n.role == Role::ListItem && n.label.as_deref() == Some("Copy"));
    let b = copy.bounds.expect("a box");
    let (x, y) = press_point(&o, id, copy, IPHONE_17, 0).expect("pressed");
    assert!(x >= b.x && x < b.x + b.width && y >= b.y && y < b.y + b.height, "({x}, {y}) outside {b:?}");
    // The page behind the sheet stays covered (by the sheet's dimming view).
    let (_, link) = find(&o, "MobileSafariWindow", &|n| n.label.as_deref() == Some("Learn more"));
    assert_eq!(covered_by(press_point(&o, id, link, IPHONE_17, 0)).label.as_deref(), Some("dismiss popup"));
}

#[test]
fn a_dimming_view_spanning_a_placed_remote_view_still_covers() {
    // The spanning exemption inside a placed remote view (#2838) leaves dimming views covering,
    // as `host` does for the app's own window.
    fn holds_news(n: &A11yNode) -> bool {
        (n.role == Role::ListItem && n.label.as_deref() == Some("News")) || n.children.iter().any(holds_news)
    }
    fn has_remote(n: &A11yNode) -> bool {
        n.native.contains_key("remote_offset") || n.children.iter().any(has_remote)
    }
    // The innermost placed remote view holding News.
    fn remote_host(n: &mut A11yNode) -> Option<&mut A11yNode> {
        if !holds_news(n) {
            return None;
        }
        if n.children.iter().any(|c| holds_news(c) && has_remote(c)) {
            return n.children.iter_mut().find_map(remote_host);
        }
        n.native.contains_key("remote_offset").then_some(n)
    }
    let mut o = capture("share");
    let host = o.windows.iter_mut().find_map(|w| remote_host(&mut w.root)).expect("a placed remote view");
    // Over the whole window, so it spans the remote view and every point of the item.
    let mut dim = boxed(Role::Group, "dim", "app/UIWindow[0]/remote/dim", (0, 0, 1206, 2622), vec![]);
    dim.native.insert("class".into(), json!("UIDimmingView"));
    dim.native.insert("remote_view".into(), json!(true));
    host.children.push(dim);
    let (id, news) = find(&o, "MobileSafariWindow", &|n| n.role == Role::ListItem && n.label.as_deref() == Some("News"));
    assert_eq!(covered_by(press_point(&o, id, news, IPHONE_17, 0)).label.as_deref(), Some("dim"));
}

#[test]
fn a_node_a_remote_view_draws_is_not_pressed() {
    // The sheet's Copy box is in the sheet's space (an answer observe couldn't place: no
    // `remote_view`): its center (182, 952) is the page behind.
    let o = share_sheet();
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let copy = &o.windows[0].root.children[1].children[1].children[0];
    assert_eq!(press_point(&o, id, copy, IPHONE_17, 0), Err(Blocked::Remote));
    assert!(Blocked::Remote.reason().contains("nothing was sent"));
    // A node with no context of its own (web content) is the window's.
    let mut web = app(vec![row(0, 800, 200)], false);
    web.windows[0].root.native.insert("window_context".into(), json!(7));
    let id = crate::ios_wire::window_ids(&web)[0].1;
    assert_eq!(press_point(&web, id, &web.windows[0].root.children[0].children[0], IPHONE_17, 0), Ok((603, 900)));
}

/// iOS 27.2's Settings > Accessibility (#3447): the row `Display & Text Size` read twice, as
/// `list[0]/scroll_view[0]/button#DISPLAY_AND_TEXT` and, later in the list, as
/// `list[0]/button#DISPLAY_AND_TEXT` (same label, identifier, traits and box), whose text is on
/// top. `over`, when given, is laid over the row after both.
fn twin_rows(over: Option<A11yNode>) -> Observation {
    let at = (48, 1553, 1110, 159);
    let copy = |key: &str| {
        let text = boxed(
            Role::Text,
            "Display & Text Size",
            &format!("{key}/group[0]/group[0]/button#DISPLAY_AND_TEXT/text[0]"),
            (234, 1595, 738, 75),
            vec![],
        );
        let inner = boxed(Role::Button, "Display & Text Size", &format!("{key}/group[0]/group[0]/button#DISPLAY_AND_TEXT"), at, vec![text]);
        let inner = boxed(Role::Group, "", &format!("{key}/group[0]/group[0]"), at, vec![inner]);
        let inner = boxed(Role::Group, "", &format!("{key}/group[0]"), at, vec![inner]);
        let mut b = boxed(Role::Button, "Display & Text Size", key, at, vec![inner]);
        b.identifier = Some("DISPLAY_AND_TEXT".into());
        b.native.insert("traits".into(), json!(1));
        b
    };
    let scroll = boxed(
        Role::ScrollView,
        "",
        "app/UIWindow[0]/list[0]/scroll_view[0]",
        (0, 0, 1206, 2622),
        vec![copy("app/UIWindow[0]/list[0]/scroll_view[0]/button#DISPLAY_AND_TEXT")],
    );
    let mut rows = vec![scroll, copy("app/UIWindow[0]/list[0]/button#DISPLAY_AND_TEXT")];
    rows.extend(over);
    app(rows, false)
}

#[test]
fn a_row_read_twice_is_not_covered_by_its_twin() {
    let o = twin_rows(None);
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let list = &o.windows[0].root.children[0];
    let first = &list.children[0].children[0];
    assert_eq!(press_point(&o, id, first, IPHONE_17, 0), Ok((603, 1632)), "the scroll view's copy");
    assert_eq!(press_point(&o, id, &list.children[1], IPHONE_17, 0), Ok((603, 1632)), "the list's copy");
}

#[test]
fn a_row_read_twice_is_still_covered_by_something_else() {
    let row_at = |label: &str, id: Option<&str>, b: (i32, i32, i32, i32), traits: u64| {
        let mut n = boxed(Role::Button, label, "app/UIWindow[0]/list[0]/button[9]", b, vec![]);
        n.identifier = id.map(str::to_owned);
        n.native.insert("traits".into(), json!(traits));
        n
    };
    let at = (48, 1553, 1110, 159);
    for (what, over) in [
        ("another identifier", row_at("Display & Text Size", Some("BANNER"), at, 1)),
        ("another box", row_at("Display & Text Size", Some("DISPLAY_AND_TEXT"), (0, 1500, 1206, 300), 1)),
        ("another label", row_at("Undo", Some("DISPLAY_AND_TEXT"), at, 1)),
        ("other traits", row_at("Display & Text Size", Some("DISPLAY_AND_TEXT"), at, 0)),
    ] {
        let o = twin_rows(Some(over));
        let id = crate::ios_wire::window_ids(&o)[0].1;
        let first = &o.windows[0].root.children[0].children[0].children[0];
        let c = covered_by(press_point(&o, id, first, IPHONE_17, 0));
        assert_eq!(c.key.as_deref(), Some("app/UIWindow[0]/list[0]/button[9]"), "{what}: {c:?}");
    }
}

/// Settings > Accessibility as captured (#3447): the row `Display & Text Size` read under the
/// list's scroll view and again later in the list, with the same label, identifier, traits and
/// box. `over`, when given, makes one more copy of the row from it, laid over both. The window and
/// the scroll view's copy (its path from the window's root, as child indices) come back too.
fn accessibility(over: Option<fn(&mut A11yNode)>) -> (Observation, i64, Vec<usize>) {
    fn path_to(n: &A11yNode, pick: &dyn Fn(&A11yNode) -> bool, path: &mut Vec<usize>) -> bool {
        if pick(n) {
            return true;
        }
        for (i, c) in n.children.iter().enumerate() {
            path.push(i);
            if path_to(c, pick, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    let key = |n: &A11yNode, end: &str| n.native.get("key").and_then(Value::as_str).is_some_and(|k| k.ends_with(end));
    let mut o = capture("accessibility");
    let (i, id) = crate::ios_wire::window_ids(&o)
        .into_iter()
        .find(|&(i, _)| o.windows[i].bundle_id.as_deref() == Some("com.apple.Preferences"))
        .expect("Settings' window");
    let mut path = Vec::new();
    assert!(path_to(&o.windows[i].root, &|n| key(n, "/list[0]/scroll_view[0]/button#DISPLAY_AND_TEXT"), &mut path), "the row");
    let mut twin = Vec::new();
    assert!(path_to(&o.windows[i].root, &|n| key(n, "/list[0]/button#DISPLAY_AND_TEXT"), &mut twin), "its twin");
    if let Some(change) = over {
        let (last, list) = twin.split_last().expect("under the list");
        let mut parent = &mut o.windows[i].root;
        for &k in list {
            parent = &mut parent.children[k];
        }
        let mut copy = parent.children[*last].clone();
        change(&mut copy);
        fn rekey(n: &mut A11yNode) {
            let key = n.native.get("key").and_then(Value::as_str).unwrap_or_default().to_owned();
            n.native.insert("key".into(), json!(format!("over/{key}")));
            n.children.iter_mut().for_each(rekey);
        }
        rekey(&mut copy);
        parent.children.push(copy);
    }
    (o, id, path)
}

fn at<'a>(o: &'a Observation, id: i64, path: &[usize]) -> &'a A11yNode {
    let (i, _) = crate::ios_wire::window_ids(o).into_iter().find(|&(_, w)| w == id).expect("the window");
    path.iter().fold(&o.windows[i].root, |n, &k| &n.children[k])
}

#[test]
fn a_captured_row_read_twice_is_pressed_through_its_twin() {
    let (o, id, path) = accessibility(None);
    let row = at(&o, id, &path);
    let b = row.bounds.expect("a box");
    assert_eq!((b.x, b.y, b.width, b.height), (48, 1553, 1110, 159), "the box #3447 reports");
    assert_eq!(press_point(&o, id, row, IPHONE_17, 0), Ok((603, 1632)), "the point #3447's other copy was pressed at");
    // The row's text, inside it, is under the twin's text: the same element read twice too.
    fn text(n: &A11yNode) -> Option<&A11yNode> {
        if n.role == Role::Text && n.label.as_deref() == Some("Display & Text Size") {
            return Some(n);
        }
        n.children.iter().find_map(text)
    }
    let label = text(row).expect("the row's text");
    let (x, y) = press_point(&o, id, label, IPHONE_17, 0).expect("pressed");
    let b = label.bounds.expect("a box");
    assert!(b.contains(x, y), "({x}, {y}) outside {b:?}");
}

#[test]
fn a_captured_row_under_another_row_in_its_box_is_still_covered() {
    type Change = fn(&mut A11yNode);
    let changes: [(&str, Change); 3] = [
        ("another identifier", |n| n.identifier = Some("BANNER".into())),
        ("another label", |n| n.label = Some("Undo".into())),
        ("other traits", |n| {
            n.native.insert("traits".into(), json!(0));
        }),
    ];
    for (what, change) in changes {
        let (o, id, path) = accessibility(Some(change));
        let c = covered_by(press_point(&o, id, at(&o, id, &path), IPHONE_17, 0));
        assert!(c.key.as_deref().is_some_and(|k| k.starts_with("over")), "{what}: {c:?}");
    }
}

/// A row `Row` (identifier `ROW`, traits 1) at `b` holding `children`, keyed `key`.
fn look_alike(key: &str, b: (i32, i32, i32, i32), children: Vec<A11yNode>) -> A11yNode {
    let mut n = boxed(Role::Button, "Row", key, b, children);
    n.identifier = Some("ROW".into());
    n.native.insert("traits".into(), json!(1));
    n
}

#[test]
fn a_row_inside_its_look_alike_is_covered_by_a_sibling_drawn_over_it() {
    // The row's parent reads exactly like the row; a `Delete` button beside the row, in the same
    // box, is drawn over it. Being inside a look-alike excuses nothing.
    let at = (48, 1553, 1110, 159);
    let delete = boxed(Role::Button, "Delete", "app/UIWindow[0]/list[0]/button#ROW/button[1]", at, vec![]);
    let outer = look_alike(
        "app/UIWindow[0]/list[0]/button#ROW",
        at,
        vec![look_alike("app/UIWindow[0]/list[0]/button#ROW/button#ROW", at, vec![]), delete],
    );
    let o = app(vec![outer], false);
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let target = &o.windows[0].root.children[0].children[0].children[0];
    let c = covered_by(press_point(&o, id, target, IPHONE_17, 0));
    assert_eq!(c.label.as_deref(), Some("Delete"), "{c:?}");
}

#[test]
fn a_row_under_its_twin_holding_more_is_covered_by_what_the_twin_adds() {
    // A later copy of the row, alike to the row itself, holds a `Delete` button the row doesn't.
    let at = (48, 1553, 1110, 159);
    let delete = boxed(Role::Button, "Delete", "app/UIWindow[0]/list[0]/button[1]/button[0]", at, vec![]);
    let o = app(
        vec![
            look_alike("app/UIWindow[0]/list[0]/button[0]", at, vec![]),
            look_alike("app/UIWindow[0]/list[0]/button[1]", at, vec![delete]),
        ],
        false,
    );
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let target = &o.windows[0].root.children[0].children[0];
    let c = covered_by(press_point(&o, id, target, IPHONE_17, 0));
    assert_eq!(c.label.as_deref(), Some("Delete"), "{c:?}");
}

#[test]
fn a_switch_under_an_empty_copy_of_its_cell_is_covered() {
    // A later copy of the switch's cell, with nothing inside, is drawn over the switch: the copy
    // doesn't hold the switch, so it covers it.
    let cell = (48, 1553, 1110, 159);
    let switch = boxed(Role::Switch, "Wi-Fi", "app/UIWindow[0]/list[0]/button[0]/switch[0]", (900, 1580, 200, 100), vec![]);
    let o = app(
        vec![
            look_alike("app/UIWindow[0]/list[0]/button[0]", cell, vec![switch]),
            look_alike("app/UIWindow[0]/list[0]/button[1]", cell, vec![]),
        ],
        false,
    );
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let target = &o.windows[0].root.children[0].children[0].children[0];
    let c = covered_by(press_point(&o, id, target, IPHONE_17, 0));
    assert_eq!(c.key.as_deref(), Some("app/UIWindow[0]/list[0]/button[1]"), "{c:?}");
}

/// The smoke pass's SmokeAI screen as the helper answers it (#4190, iPhone 17, iOS 27.2, points): a
/// field and a Press button above a scroll view (y 280 to 780 points) dragged up 400 points, so
/// rows 12 and 13 sit over the field and the button while the list clips them away, row 15
/// straddles the list's top and row 16 is inside.
fn smoke_list() -> Observation {
    let el = |kind: i64, traits: u64, label: &str, frame: [f64; 4], children: Vec<Value>| json!({"type": kind, "traits": traits, "label": label, "frame": frame, "class": "UIView", "children": children});
    let text = |label: &str, y: f64| el(48, 64, label, [20.0, y, 300.0, 36.0], vec![]);
    let rows = vec![text("row 12", 163.67), text("row 13", 203.67), text("row 15", 263.67), text("row 16", 323.67)];
    let content = vec![
        el(49, 0, "", [20.0, 160.0, 350.0, 44.0], vec![]),
        el(9, 1, "Press", [20.0, 220.0, 120.0, 44.0], vec![]),
        el(46, 0, "", [0.0, 280.0, 400.0, 500.0], rows),
    ];
    let window = json!({"type": 2, "class": "UIWindow", "frame": [0.0, 0.0, 402.0, 874.0], "children": [el(0, 0, "", [0.0, 0.0, 402.0, 874.0], content)]});
    let answer = json!({"t": "observe", "v": 1, "processes": [{"pid": 7, "bundle": "dev.simee.smoke.ai", "role": "app", "tree": {"type": 1, "frame": [0.0, 0.0, 402.0, 874.0], "children": [window]}}]});
    let Reply::Observation(o) = crate::ios_ax::parse(answer.to_string().as_bytes(), IPHONE_17).expect("parses") else {
        panic!("not an observation")
    };
    o
}

#[test]
fn a_row_scrolled_out_of_its_list_neither_covers_nor_is_pressed() {
    let o = smoke_list();
    let (id, press) = find(&o, "UIWindow", &labeled(Role::Button, "Press"));
    // Row 13 (y 611 to 719) is read over the button (y 660 to 792), but the list (from y 840) clips it.
    let (x, y) = press_point(&o, id, press, IPHONE_17, 0).expect("the button shows");
    assert!(press.bounds.expect("box").contains(x, y), "({x}, {y})");
    let (_, row13) = find(&o, "UIWindow", &labeled(Role::Text, "row 13"));
    assert!(!row13.visible);
    assert_eq!(press_point(&o, id, row13, IPHONE_17, 0), Err(Blocked::OffScreen), "a hidden row isn't pressed");
    // Row 15 (y 791 to 899) shows only below the list's top (840): pressed there.
    let (_, row15) = find(&o, "UIWindow", &labeled(Role::Text, "row 15"));
    assert!(row15.visible);
    let (_, y) = press_point(&o, id, row15, IPHONE_17, 0).expect("its visible part");
    assert!((840..899).contains(&y), "y {y} is below the list's top");
    let (_, row16) = find(&o, "UIWindow", &labeled(Role::Text, "row 16"));
    assert_eq!(press_point(&o, id, row16, IPHONE_17, 0), Ok(row16.bounds.expect("box").center()));
}

/// A row of a list: a label with no action, then a switch with no label of its own, as SwiftUI's
/// `Toggle` reads, so the label is the switch's (#4452).
fn switch_row() -> Observation {
    let mut switch = boxed(Role::Switch, "", "app/UIWindow[0]/list[0]/switch[0]", (900, 800, 200, 120), vec![]);
    switch.checked = Some(false);
    let label = boxed(Role::Text, "Airplane Mode", "app/UIWindow[0]/list[0]/text[0]", (60, 800, 700, 120), vec![]);
    app(vec![label, switch], false)
}

fn click(key: &str, args: Value) -> IosAct {
    IosAct::parse(&json!({"window": 1, "key": key, "action": "click", "args": args})).expect("click")
}

#[test]
fn a_click_on_a_label_is_performed_on_the_switch_it_labels_and_the_tap_after_a_refusal_is_keyed_to_it() {
    let o = switch_row();
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let named = "app/UIWindow[0]/list[0]/text[0]";
    let switch_key = "app/UIWindow[0]/list[0]/switch[0]";
    let act = click(named, Value::Null);
    let (w, label) = crate::ios_wire::locate(&o, id, named).expect("the label");
    let (target, promoted) = act.target(&w.root, label);
    assert_eq!(target.role, Role::Switch, "the switch is what the action is performed on");
    let promoted = promoted.expect("promoted");
    assert_eq!((promoted.key.as_str(), promoted.role, promoted.why), (switch_key, "switch", "label"));
    // The key the fallback tap looks the node up by is the switch's, and the point is the switch's.
    assert_eq!(act.press_key(Some(&promoted)), switch_key);
    let (found_window, found) = crate::ios_wire::locate(&o, id, act.press_key(Some(&promoted))).expect("the switch");
    assert!(std::ptr::eq(found, target) && std::ptr::eq(found_window, w));
    assert_eq!(fallback_point(&o, &o.clone(), id, act.press_key(Some(&promoted)), None, IPHONE_17, 0), Ok((1000, 860)));
    assert_eq!(
        fallback_point(&o, &o.clone(), id, act.press_key(None), None, IPHONE_17, 0),
        Ok((410, 860)),
        "the label's own point is another"
    );
    // A press held goes there too, and says the same.
    let hold = IosAct::parse(&json!({"window": 1, "key": named, "action": "long_click"})).expect("long");
    assert_eq!(hold.target(&w.root, label).1.map(|p| p.key), Some(switch_key.to_owned()));
}

#[test]
fn exact_and_the_other_actions_stay_on_the_node_named() {
    let o = switch_row();
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let named = "app/UIWindow[0]/list[0]/text[0]";
    let (w, label) = crate::ios_wire::locate(&o, id, named).expect("the label");
    let exact = click(named, json!({"exact": true}));
    let (target, promoted) = exact.target(&w.root, label);
    assert!(std::ptr::eq(target, label) && promoted.is_none());
    assert_eq!(exact.press_key(promoted.as_ref()), named);
    for action in ["focus", "increment", "show_on_screen"] {
        let act = IosAct::parse(&json!({"window": 1, "key": named, "action": action})).expect(action);
        let (target, promoted) = act.target(&w.root, label);
        assert!(std::ptr::eq(target, label) && promoted.is_none(), "{action}");
    }
    // A node that does something is pressed as it is.
    let (_, switch) = crate::ios_wire::locate(&o, id, "app/UIWindow[0]/list[0]/switch[0]").expect("the switch");
    let (target, promoted) = click("app/UIWindow[0]/list[0]/switch[0]", Value::Null).target(&w.root, switch);
    assert!(std::ptr::eq(target, switch) && promoted.is_none());
}

#[test]
fn a_click_on_a_label_in_a_recorded_settings_row_goes_to_the_row_button_by_its_frame_key() {
    let o = capture("accessibility");
    let (i, id) = crate::ios_wire::window_ids(&o)
        .into_iter()
        .find(|&(i, _)| o.windows[i].bundle_id.as_deref() == Some("com.apple.Preferences"))
        .expect("Settings' window");
    let root = &o.windows[i].root;
    // A label in a row: the first labeled text with a control above it that has a box.
    let mut checked = 0;
    for text in all(root).into_iter().filter(|n| n.role == Role::Text && n.label.is_some() && n.bounds.is_some()) {
        let Some(key) = crate::ios_wire::key_of(root, text) else { continue };
        let act = click(&key, Value::Null);
        let (target, promoted) = act.target(root, text);
        let Some(promoted) = promoted else { continue };
        assert_eq!(promoted.why, "ancestor", "{key}");
        assert_eq!(promoted.role, target.role.as_str());
        assert!(target.bounds.is_some_and(|b| b.width > 0 && b.height > 0), "the owner has a box: {key}");
        assert!(crate::ios_owner::pressable(target), "{key}");
        let (_, found) = crate::ios_wire::locate(&o, id, act.press_key(Some(&promoted))).expect("the owner by its key");
        assert!(std::ptr::eq(found, target), "{key}");
        checked += 1;
    }
    assert!(checked > 3, "{checked} rows");
}

fn all(n: &A11yNode) -> Vec<&A11yNode> {
    std::iter::once(n).chain(n.children.iter().flat_map(all)).collect()
}

#[test]
fn control_center_comes_from_the_bottom_only_on_a_home_button_iphone() {
    let edge = |home| match global("quick_settings", home) {
        Some(Global::Swipe { edge, from, to }) => (edge, from.1 < to.1),
        other => panic!("{other:?}"),
    };
    assert_eq!((edge(false), edge(true)), (("top", true), ("bottom", false)));
    assert_eq!(global("recents", true), Some(Global::HomeTwice));
    assert_eq!(global("back", false), None);
    for name in GLOBALS {
        assert!(global(name, false).is_some(), "{name}");
    }
}

#[test]
fn a_custom_action_listed_by_its_description_is_found_by_its_name() {
    let raw = "Name:Edit mode\nTarget:0x0\nSelector:(null)";
    assert_eq!((custom_name(raw), custom_name("Edit mode"), custom_name("Name:")), ("Edit mode", "Edit mode", ""));
    let answer = json!({"t": "acted", "accepted": false, "ax_error": 0, "offered": false, "custom_actions": ["Today", raw]});
    let missed = parse_acted(answer.to_string().as_bytes()).expect("acted");
    assert_eq!(listed_as("Edit mode", &missed), Some(raw));
    assert_eq!((listed_as("Edit", &missed), listed_as("Today", &missed)), (None, None));
    // An action that ran is never sent again.
    assert_eq!(listed_as("Edit mode", &Acted { offered: Some(true), ..missed }), None);
}

#[test]
fn a_press_goes_to_the_apps_activation_point_unless_something_covers_it() {
    let point = |v: Value| parse_point(v.to_string().as_bytes());
    assert_eq!(point(json!({"t": "point", "at": [0.2, 0.8]})), Some((0.2, 0.8)));
    assert_eq!((point(json!({"t": "point", "at": null})), point(json!({"t": "point", "at": [0.2, 1.5]}))), (None, None));

    // Row 1 shows above the tab bar (from y 2400) only.
    let o = app(vec![row(0, 800, 200), row(1, 2300, 200)], true);
    let rows = &o.windows[0].root.children[0].children;
    let id = crate::ios_wire::window_ids(&o)[0].1;
    let at = |row: usize, p| press_point_at(&o, id, &rows[row], p, IPHONE_17, 0);
    let b = rows[0].bounds.expect("box");
    assert_eq!(at(0, Some((0.0, 0.0))), Ok((b.x, b.y)));
    assert_eq!(at(0, Some((0.5, 0.5))), at(0, None), "the center is the ordinary press");
    // Its point is under the bar, so the press goes where the row shows, as without one.
    assert_eq!(at(1, Some((0.5, 1.0))), at(1, None));
}

/// Control Center open over an app (#4856): its window is above the app's, has the focus, and
/// takes every touch, also where it draws nothing the reader lists.
#[test]
fn control_center_is_above_the_app_and_covers_it() {
    let mut o = with_springboard(app(vec![row(0, 800, 200)], false));
    let cc = o.windows.last().expect("a window").clone();
    let power = boxed(Role::Button, "Power", "cc/power", (1005, 69, 87, 87), vec![]);
    let root = boxed(Role::Group, "", "com.apple.springboard/SBControlCenterWindow[0]", (0, 0, 1206, 2622), vec![power]);
    o.windows.push(Window { class: Some("SBControlCenterWindow".into()), root, ..cc });
    let open = o.windows.len() - 1;
    let order = crate::ios_wire::window_ids(&o);
    assert_eq!(order[0].0, open, "topmost");
    let id = order.iter().find(|&&(i, _)| o.windows[i].kind == WindowKind::Application).expect("app").1;
    let c = covered_by(press_point(&o, id, &o.windows[0].root.children[0].children[0], IPHONE_17, 0));
    assert_eq!(c.label.as_deref(), Some("Power"), "{c:?}");
    assert_eq!(crate::ios_ax::focus(&mut o.windows).map(|f| f.window), Some(open));
    assert!(crate::ios_ax::control_center_open(&o) && !crate::ios_ax::notification_center_open(&o));
    o.windows.pop();
    assert!(!crate::ios_ax::control_center_open(&o), "closed");
}

/// An open cover sheet over an app iOS 26.5 still lists (#5850): above the app, under the keyboard a
/// reply is typed on. One that shows nothing of its own is closed, and changes nothing.
#[test]
fn an_open_cover_sheet_is_between_the_app_and_the_keyboard() {
    let with_sheet = |marker: &str, editing: bool| {
        let mut o = with_springboard(app(vec![row(0, 800, 200)], true));
        let mut cell = boxed(Role::Button, "Order, Ready", "sheet/cell", (24, 900, 1158, 220), vec![]);
        cell.identifier = Some(marker.into());
        cell.focused = Some(editing);
        let root = boxed(Role::Group, "", "com.apple.springboard/SBCoverSheetWindow[0]", (0, 0, 1206, 2622), vec![cell]);
        let sheet = o.windows.last().expect("a window").clone();
        o.windows.push(Window { class: Some("SBCoverSheetWindow".into()), root, ..sheet });
        o
    };
    let id = |o: &Observation, i: usize| crate::ios_wire::window_ids(o).into_iter().find(|w| w.0 == i).expect("listed").1;
    let press = |o: &Observation, i: usize, n: &A11yNode| press_point(o, id(o, i), n, IPHONE_17, 0);

    let mut o = with_sheet("ListCell", false);
    let sheet = o.windows.len() - 1;
    let place = |o: &Observation, i: usize| crate::ios_wire::window_ids(o).iter().position(|w| w.0 == i).expect("listed");
    assert!(place(&o, sheet) < place(&o, 0), "above the app");
    assert_eq!(press(&o, sheet, &o.windows[sheet].root.children[0]), Ok((603, 1010)));
    let c = covered_by(press(&o, 0, &o.windows[0].root.children[0].children[0]));
    assert_eq!(c.label.as_deref(), Some("Order, Ready"), "{c:?}");
    assert_eq!(crate::ios_ax::focus(&mut o.windows).map(|f| f.window), Some(sheet));
    assert!(crate::ios_ax::notification_center_open(&o) && !crate::ios_ax::control_center_open(&o));
    let mut locked = o.clone();
    let indicator = locked.windows[0].root.children[0].identifier.insert("proud-lock".into()).clone();
    assert!(!crate::ios_ax::notification_center_open(&locked), "the lock screen, with {indicator}");

    let keyboard = Window { kind: WindowKind::Keyboard, ..o.windows[0].clone() };
    o.windows.push(keyboard);
    assert!(place(&o, sheet + 1) < place(&o, sheet), "under the keyboard");

    let mut o = with_sheet("ListCell", true);
    assert!(crate::ios_ax::focus(&mut o.windows).is_some_and(|f| f.window == sheet && f.key.is_some()), "the reply's field");

    let mut o = with_sheet("", false);
    assert!(!crate::ios_ax::notification_center_open(&o), "closed");
    assert!(place(&o, 0) < place(&o, sheet), "a closed one is under the app");
    assert!(press(&o, 0, &o.windows[0].root.children[0].children[0]).is_ok());
    assert_eq!(crate::ios_ax::focus(&mut o.windows).map(|f| f.window), Some(0));
}

/// A notification banner over the home screen (#5989), whose window SpringBoard lists after the home screen's: it
/// is above it, and takes the press. The window without a banner covers nothing.
#[test]
fn a_notification_banner_is_above_the_home_screen() {
    let home = |banner: &str| {
        let mut o = with_springboard(app(vec![], false));
        o.windows.retain(|w| w.kind != WindowKind::Application);
        let any = o.windows.last().expect("a window").clone();
        let window = |class: &str, children| Window {
            class: Some(class.into()),
            root: boxed(Role::Group, "", &format!("com.apple.springboard/{class}[0]"), (0, 0, 1206, 2622), children),
            ..any.clone()
        };
        let icons = boxed(Role::Group, "", "home/icons", (60, 200, 1086, 1900), vec![]);
        let fitness = boxed(Role::Button, "Fitness", "home/fitness", (90, 270, 190, 190), vec![]);
        let short_look = boxed(Role::Button, banner, "banner/look", (24, 176, 1158, 198), vec![]);
        let shown = if banner.is_empty() { vec![] } else { vec![short_look] };
        o.windows = vec![window("SBHomeScreenWindow", vec![icons, fitness]), window("SBBannerWindow", shown)];
        o
    };
    let ids = crate::ios_wire::window_ids;
    let press =
        |o: &Observation, i: usize, n: &A11yNode| press_point(o, ids(o).into_iter().find(|w| w.0 == i).expect("listed").1, n, IPHONE_17, 0);
    let mut o = home("now, Later title");
    assert_eq!(ids(&o)[0].0, 1, "topmost");
    assert_eq!(press(&o, 1, &o.windows[1].root.children[0]), Ok((603, 275)));
    assert_eq!(crate::ios_ax::focus(&mut o.windows).map(|f| f.window), Some(0), "the home screen keeps the focus");

    let o = home("");
    assert_eq!(ids(&o)[0].0, 0);
    assert_eq!(press(&o, 0, &o.windows[0].root.children[1]), Ok((185, 365)));
}

/// An iPad's context menu as iOS 27.2 draws it (#5498): its glass comes after its list, and takes no touches.
#[test]
fn a_menus_glass_covers_none_of_its_entries() {
    let menu = |interactive: bool| {
        let shine = boxed(Role::Group, "", "shine", (40, 391, 448, 88), Vec::new());
        let mut glass = boxed(Role::Group, "", "glass", (40, 391, 448, 250), vec![shine]);
        glass.native.insert("user_interaction_enabled".into(), json!(interactive));
        let mut icon = boxed(Role::Image, "Share", "icon", (89, 437, 34, 42), Vec::new());
        icon.native.insert("user_interaction_enabled".into(), json!(false));
        let entry = boxed(Role::Button, "Share, Send", "entry", (40, 407, 448, 108), vec![icon]);
        let list = boxed(Role::List, "", "list", (40, 391, 448, 250), vec![entry]);
        app(vec![boxed(Role::Group, "", "menu", (40, 391, 448, 250), vec![list, glass])], false)
    };
    let press = |o: &Observation, role: Role| {
        let (id, n) = find(o, "UIWindow", &|n| n.role == role);
        press_point(o, id, n, IPHONE_17, 0)
    };
    let o = menu(false);
    assert_eq!(press(&o, Role::Button), Ok((264, 461)), "at its center");
    assert_eq!(press(&o, Role::Image), Ok((106, 458)), "its icon takes no touches either, but is what was asked for");
    let o = menu(true);
    assert_eq!(covered_by(press(&o, Role::Button)).key.as_deref(), Some("shine"), "a view that takes touches still covers");
}

/// A prototype's tappable row on iOS 27.2 (#5847): SwiftUI lists the row's title three times inside the
/// row's button, in one box, and only the middle one has its text. `change` alters the last of them.
#[test]
fn a_text_in_a_tappable_row_is_not_covered_by_its_nameless_echo() {
    type Change = fn(&mut A11yNode);
    let tapped = |holder: Role, change: Change| {
        let part = |label: &str, key: &str| {
            let mut n = boxed(Role::Button, label, key, (208, 2150, 719, 51), vec![]);
            n.native.insert("class".into(), json!("SwiftUI.AccessibilityNode"));
            n
        };
        let mut last = part("", "button[10]");
        change(&mut last);
        let parts = vec![part("", "button[8]"), part("Song 0", "button[9]"), last];
        let o = app(vec![boxed(holder, "", "player", (63, 2103, 1080, 144), parts)], false);
        let (id, n) = find(&o, "UIWindow", &|n| n.label.as_deref() == Some("Song 0"));
        press_point(&o, id, n, IPHONE_17, 0)
    };
    assert_eq!(tapped(Role::Button, |_| {}), Ok((567, 2175)), "the title's own center");
    let covers: [(&str, Change); 6] = [
        ("a name", |n| n.label = Some("Delete".into())),
        ("a value", |n| n.value = Some("on".into())),
        ("an identifier", |n| n.identifier = Some("delete".into())),
        ("a box of its own", |n| n.bounds = Some(Bounds { x: 200, y: 2140, width: 740, height: 70 })),
        ("another role", |n| n.role = Role::Image),
        ("a UIKit class", |n| drop(n.native.insert("class".into(), json!("UIButton")))),
    ];
    for (what, change) in covers {
        assert_eq!(covered_by(tapped(Role::Button, change)).key.as_deref(), Some("button[10]"), "{what}");
    }
    assert_eq!(covered_by(tapped(Role::Group, |_| {})).key.as_deref(), Some("button[10]"), "beside each other in no button");
}

/// An icon button of a prototype on iOS 27.2: SwiftUI lists the view around it before and after it, as
/// groups with the button's label and identifier. `change` alters the last of the three.
#[test]
fn a_swiftui_button_is_not_covered_by_its_own_container() {
    type Change = fn(&mut A11yNode);
    let tapped = |change: Change| {
        let part = |role: Role, key: &str| {
            let mut n = boxed(role, "Add", key, (180, 1377, 132, 132), vec![]);
            n.identifier = Some("add".into());
            n.native.insert("class".into(), json!("SwiftUI.AccessibilityNode"));
            n
        };
        let mut last = part(Role::Group, "group[34]");
        change(&mut last);
        let parts = vec![part(Role::Group, "group[33]"), part(Role::Button, "button#add"), last];
        let o = app(vec![boxed(Role::Group, "", "content", (0, 0, 1206, 2622), parts)], false);
        let (id, n) = find(&o, "UIWindow", &|n| n.role == Role::Button);
        press_point(&o, id, n, IPHONE_17, 0)
    };
    assert_eq!(tapped(|_| {}), Ok((246, 1443)), "the button's own center");
    let covers: [(&str, Change); 6] = [
        ("another name", |n| n.label = Some("Busy".into())),
        ("another identifier", |n| n.identifier = Some("busy".into())),
        ("a value", |n| n.value = Some("on".into())),
        ("a box of its own", |n| n.bounds = Some(Bounds { x: 170, y: 1370, width: 150, height: 150 })),
        ("something to press", |n| n.actions = vec!["click".into()]),
        ("a UIKit class", |n| drop(n.native.insert("class".into(), json!("UIView")))),
    ];
    for (what, change) in covers {
        assert_eq!(covered_by(tapped(change)).key.as_deref(), Some("group[34]"), "{what}");
    }
}

/// A prototype's text field on an iPad, iOS 27.2 (#4052): SwiftUI lists the box around its text and its
/// line after it, as nameless groups with its identifier. `change` alters the first of them.
#[test]
fn a_swiftui_text_field_is_not_covered_by_its_own_parts() {
    type Change = fn(&mut A11yNode);
    let tapped = |class: &str, change: Change| {
        let part = |role: Role, label: &str, key: &str, class: &str, frame| {
            let mut n = boxed(role, label, key, frame, vec![]);
            n.identifier = Some("draft".into());
            n.native.insert("class".into(), json!(class));
            n
        };
        let node = "SwiftUI.AccessibilityNode";
        let mut text = part(Role::Group, "", "group[12]", node, (0, 345, 1206, 92));
        change(&mut text);
        let field = part(Role::TextField, "Draft", "field", class, (0, 305, 1206, 132));
        let parts = vec![field, text, part(Role::Group, "", "group[13]", node, (0, 435, 1206, 2))];
        let o = app(vec![boxed(Role::Group, "", "content", (0, 0, 1206, 2622), parts)], false);
        let (id, n) = find(&o, "UIWindow", &|n| n.role == Role::TextField);
        press_point(&o, id, n, IPHONE_17, 0)
    };
    assert_eq!(tapped("SwiftUI.UIKitTextField", |_| {}), Ok((603, 371)), "the field's own center");
    let covers: [(&str, Change); 6] = [
        ("a name", |n| n.label = Some("Clear".into())),
        ("a value", |n| n.value = Some("on".into())),
        ("another identifier", |n| n.identifier = Some("clear".into())),
        ("a box past the field's", |n| n.bounds = Some(Bounds { x: 0, y: 340, width: 1206, height: 140 })),
        ("something to press", |n| n.actions = vec!["click".into()]),
        ("a UIKit class", |n| drop(n.native.insert("class".into(), json!("UIView")))),
    ];
    for (what, change) in covers {
        assert_eq!(covered_by(tapped("SwiftUI.UIKitTextField", change)).key.as_deref(), Some("group[12]"), "{what}");
    }
    assert!(tapped("WKWebView", |_| {}).is_err(), "neither SwiftUI's nor a text field");
}

/// A button after a spacer in a prototype's row (iOS 27.2, #4052): SwiftUI gives the button the row's box and
/// lists its own beside it. The press goes into the button, not the row's middle.
#[test]
fn a_button_with_its_rows_box_is_pressed_in_its_own() {
    let part = |role: Role, id: &str, key: &str, frame| {
        let mut n = boxed(role, "", key, frame, vec![]);
        n.identifier = (!id.is_empty()).then(|| id.into());
        n.native.insert("class".into(), json!("SwiftUI.AccessibilityNode"));
        n
    };
    let mut button = part(Role::Button, "open", "button#open", (0, 98, 631, 69));
    button.label = Some("Open".into());
    let parts = vec![button, part(Role::Group, "", "spacer", (0, 119, 500, 28)), part(Role::Group, "open", "own", (500, 98, 131, 69))];
    let o = app(vec![boxed(Role::Group, "", "content", (0, 0, 1206, 2622), parts)], false);
    let (id, n) = find(&o, "UIWindow", &|n| n.role == Role::Button);
    let (x, y) = press_point(&o, id, n, IPHONE_17, 0).expect("the button's own part shows");
    assert!((500..631).contains(&x) && (98..167).contains(&y), "({x}, {y})");
}

/// The keyboard's window on iOS 27.2 with a view behind its predictions that starts 1800 pixels above
/// the keyboard: it covers only where the keyboard is, and nothing once that slid off the screen.
#[test]
fn a_keyboard_covers_nothing_outside_its_box() {
    let at = |top: i32, button: i32| {
        let mut o = app(vec![boxed(Role::Button, "Clear", "clear", (1014, button, 144, 144), vec![])], false);
        let class = |mut n: A11yNode, class: &str| {
            n.native.insert("class".into(), json!(class));
            n
        };
        let behind = boxed(Role::Group, "", "behind", (0, top - 1800, 1206, 3630), vec![]);
        let host = class(boxed(Role::Group, "", "host", (0, top, 1206, 810), vec![behind]), "UIInputSetHostView");
        let mut keyboard = o.windows[0].clone();
        keyboard.kind = WindowKind::Keyboard;
        keyboard.class = Some("UIRemoteKeyboardWindow".into());
        keyboard.root = class(boxed(Role::Group, "", "keyboard", (0, 0, 1206, 2622), vec![host]), "UIRemoteKeyboardWindow");
        o.windows.insert(0, keyboard);
        let (id, n) = find(&o, "UIWindow", &|n| n.role == Role::Button);
        press_point(&o, id, n, IPHONE_17, 0)
    };
    assert_eq!(at(2622, 1191), Ok((1086, 1263)), "slid off the screen");
    assert_eq!(at(1812, 1191), Ok((1086, 1263)), "above a keyboard that shows");
    assert_eq!(covered_by(at(1812, 1900)).key.as_deref(), Some("behind"), "under a keyboard that shows");
}

/// An app's alert with a text field and the keyboard it types on (iOS 27.2): the alert's window, dimming view and all,
/// was listed over the keys, so each read as covered.
#[test]
fn an_apps_keyboard_is_over_its_own_alert_and_under_another_process_s() {
    let mut o = app(vec![], false);
    let key = boxed(Role::Button, "g", "app/UIRemoteKeyboardWindow[0]/button[0]", (550, 1970, 110, 130), vec![]);
    let keys = boxed(Role::Group, "", "app/UIRemoteKeyboardWindow[0]", (0, 1640, 1206, 982), vec![key]);
    let keyboard = Window { kind: WindowKind::Keyboard, root: keys, ..o.windows[0].clone() };
    let ok = boxed(Role::Button, "OK", "app/UIWindow[0]/button[0]", (171, 1005, 864, 144), vec![]);
    let dimming = boxed(Role::Group, "", "app/UIWindow[0]/group[1]", (0, 0, 1206, 2622), vec![ok]);
    o.windows[0].kind = WindowKind::Alert;
    o.windows[0].root.children = vec![dimming];
    o.windows.push(keyboard);
    let order = |o: &Observation| crate::ios_wire::window_ids(o).into_iter().map(|(i, _)| i).collect::<Vec<_>>();
    assert_eq!(order(&o), [1, 0], "its own alert's");
    let ids = crate::ios_wire::window_ids(&o);
    assert_eq!(press_point(&o, ids[0].1, &o.windows[1].root.children[0], IPHONE_17, 0), Ok((605, 2035)));
    let ok = &o.windows[0].root.children[0].children[0];
    assert_eq!(press_point(&o, ids[1].1, ok, IPHONE_17, 0), Ok((603, 1077)));
    // A system alert over an app that types.
    o.windows[0].pid += 1;
    assert_eq!(order(&o), [0, 1], "another process's");
}

/// An alert's text field (iOS 27.2) lies under the scroll bars of the views it is in, listed after it.
#[test]
fn a_scroll_bar_covers_nothing_and_can_be_pressed_itself() {
    let bar = |class: &str| {
        let mut bar =
            boxed(Role::Slider, "Horizontal scroll bar, 1 page", "app/UIWindow[0]/list[0]/slider[0]", (123, 858, 960, 90), vec![]);
        bar.native.insert("class".into(), json!(class));
        bar
    };
    let field = || boxed(Role::TextField, "", "app/UIWindow[0]/list[0]/text_field[0]", (213, 822, 780, 105), vec![]);
    let pressed = |class: &str, at: usize| {
        let o = app(vec![field(), bar(class)], false);
        let id = crate::ios_wire::window_ids(&o)[0].1;
        press_point(&o, id, &o.windows[0].root.children[0].children[at], IPHONE_17, 0)
    };
    assert_eq!(pressed("_UIScrollViewScrollIndicator", 0), Ok((603, 874)));
    assert!(pressed("_UIScrollViewScrollIndicator", 1).is_ok());
    assert_ne!(pressed("UISlider", 0), Ok((603, 874)), "an app's own slider is over it");
    let root = app(vec![field(), bar("_UIScrollViewScrollIndicator")], false).windows[0].root.clone();
    assert_eq!(crate::hit(&root, 603, 874).expect("a path").last().expect("a node").role, Role::TextField);
}
