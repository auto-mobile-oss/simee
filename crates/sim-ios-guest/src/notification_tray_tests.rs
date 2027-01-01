use serde_json::{Value, json};

use super::*;
use sim_core::a11y::Bounds;

fn n(id: &str, label: &str, at: [i32; 4], actions: &[&str], children: Vec<Value>) -> Value {
    json!({"key": format!("{id}/{label}"), "role": "group", "label": label, "identifier": id, "actions": actions,
        "bounds": {"x": at[0], "y": at[1], "width": at[2], "height": at[3]}, "children": children})
}

fn frame(platform: &str, app: &str, focused: bool, children: Vec<Value>) -> ObserveFrame {
    ObserveFrame::from_value(&json!({
        "wire": 1, "frame": "observe", "platform": platform, "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "test", "read_ms": 1,
        "displays": [{"id": 0, "width": 400, "height": 800, "scale": 2.0, "rotation": 0}],
        "windows": [{"id": 3, "kind": "system", "app": app, "bounds": {"x": 0, "y": 0, "width": 400, "height": 800}, "display": 0, "layer": 1,
            "active": focused, "focused": focused, "pip": false, "hash": "", "root": n("", "", [0, 0, 400, 800], &[], children)}],
    }))
    .expect("frame")
}

/// A shade as Android 15 to 17 draw it: a lone row, and a closed group of two.
fn shade(focused: bool) -> ObserveFrame {
    let row = |label: &str, y, actions: &[&str], children| {
        n("com.android.systemui:id/expandableNotificationRow", label, [0, y, 400, 90], actions, children)
    };
    let text = |id: &str, t: &str| n(id, t, [10, 10, 100, 20], &[], vec![]);
    let child = |t: &str, b: &str| {
        let parts = vec![text("com.android.systemui:id/notification_title", t), text("com.android.systemui:id/notification_text", b)];
        row("", 320, &["click"], parts)
    };
    let lone = vec![
        text("android:id/title", "Build done"),
        text("android:id/big_text", "All 12 tests passed on the first try"),
        n("android:id/action0", "Open log", [10, 60, 80, 20], &["click"], vec![]),
    ];
    let children = n(
        "com.android.systemui:id/notification_children_container",
        "",
        [0, 310, 400, 90],
        &[],
        vec![child("Ada", "Lunch?"), child("Bob", "Lunch?")],
    );
    let group = vec![n("android:id/expand_button", "Expand", [360, 300, 40, 40], &["click"], vec![]), children];
    let rows = vec![row("", 100, &["click", "dismiss"], lone), row("", 300, &[], group)];
    frame("android", SYSTEM_UI, focused, vec![n("com.android.systemui:id/notification_stack_scroller", "", [0, 0, 400, 800], &[], rows)])
}

#[test]
fn a_banner_is_not_the_shade() {
    assert!(shade_open(&shade(true)));
    assert!(!shade_open(&shade(false)));
    assert!(!shade_open(&frame("android", "com.example.app", true, vec![])));
    assert_eq!(shade_parts(&shade(false)), shade_parts(&shade(true)));
    assert!(!shade_parts(&shade(false)).is_empty() && shade_parts(&frame("android", "com.example.app", true, vec![])).is_empty());
}

#[test]
fn a_listed_notification_finds_its_own_row() {
    let f = shade(true);
    let row = shade_row(&f, Some("Build done"), Some("All 12 tests passed"), false).expect("lone");
    assert!(row.group.is_none() && offers(row.node, "dismiss") && row.window == 3);
    assert!(shade_button(row.node, "open log").is_some() && shade_button(row.node, "Build done").is_none());
    let bob = shade_row(&f, Some("Bob"), Some("Lunch?"), false).expect("a child, not its group");
    assert!(reads(own(bob.node)[1], "Bob"));
    assert_eq!(closed_group(bob.group.expect("grouped")).map(|n| has_id(n, "expand_button")), Some(true));
    assert!(closed_group(row.node).is_none(), "no children");
    // A conversation shows other text than the one listed.
    assert!(shade_row(&f, Some("Ada"), Some("2 messages"), false).is_none());
    assert!(shade_row(&f, Some("Ada"), Some("2 messages"), true).is_some());
    assert!(shade_row(&f, None, None, true).is_none() && shade_row(&f, None, Some("lunch?"), false).is_some());
}

#[test]
fn a_whole_title_wins_over_a_part() {
    let titles = ["Build done", "Build", "Sync"];
    fn view<'a>(t: &'a &'static str) -> Item<'a> {
        Item { key: Some("k"), app: Some("a.b"), title: Some(*t), text: Some("Twelve  tests"), drawn: vec!["Ada Lovelace"] }
    }
    let ask = |w: Wanted| w.pick(&titles, view).into_iter().copied().collect::<Vec<_>>();
    let some = |s: &str| Some(s.to_owned());
    assert_eq!(ask(Wanted { title: some("build"), ..Wanted::default() }), ["Build"]);
    assert_eq!(ask(Wanted { title: some("uild"), ..Wanted::default() }), ["Build done", "Build"]);
    assert_eq!(ask(Wanted { contains: some("twelve TESTS"), app: some("a.b"), ..Wanted::default() }).len(), 3);
    assert!(ask(Wanted { app: some("a"), ..Wanted::default() }).is_empty(), "an app is never matched in part");
    assert!(ask(Wanted { key: some("other"), ..Wanted::default() }).is_empty());
    assert_eq!(ask(Wanted::default()).len(), 3);
}

fn cell(y: i32, head: &str, title: &str, body: &str, extra: Vec<Value>) -> Value {
    let label = [head, title, body].join(", ");
    let mut parts = vec![
        n("NotificationTitle", title, [80, y, 100, 20], &[], vec![]),
        n("TextContent.Primary", body, [80, y + 20, 100, 20], &[], vec![]),
    ];
    parts.extend(extra);
    n("ListCell", &label, [10, y, 380, 70], &["click"], parts)
}

#[test]
fn notification_centers_cells_are_read_by_their_labels() {
    let button = |label: &str, at| n("swipe-action-button-identifier", label, at, &["click"], vec![]);
    let open = button("Open", [10, 300, 80, 70]);
    // iOS asks under a row whether its app may go on.
    let asked = vec![button("Keep…", [20, 440, 170, 25]), button("Turn Off…", [200, 440, 170, 25])];
    let f = frame(
        "ios",
        "com.apple.springboard",
        true,
        vec![
            n("ListCell", "", [10, 0, 380, 200], &["click"], vec![]),
            cell(400, "MESSAGES, Grouped, 5m ago", "Ada", "Lunch, today?", asked),
            cell(300, "MAPS, now", "Traffic", "Leave now", vec![open]),
            cell(500, "1 minute ago", "Lone", "banner", vec![]),
            cell(900, "MAPS, now", "Below", "the screen", vec![]),
        ],
    );
    let rows = tray_rows(&f);
    let read: Vec<_> = rows.iter().map(TrayRow::to_json).collect();
    assert_eq!(read[0], json!({"app": "MAPS", "title": "Traffic", "text": "Leave now", "time": "now", "stacked": false}));
    assert_eq!(read[1], json!({"app": "MESSAGES", "title": "Ada", "text": "Lunch, today?", "time": "5m ago", "stacked": true}));
    assert_eq!((rows.len(), &read[2]["app"], &read[2]["time"]), (3, &Value::Null, &json!("1 minute ago")));
    assert_eq!(drawn_out(&f, &rows[0]).len(), 1);
    assert!(drawn_out(&f, &rows[1]).is_empty());
    // A scroll left the last two on screen.
    let mut seen = rows[..2].to_vec();
    append_page(&mut seen, rows[1..].to_vec());
    assert_eq!(seen, rows);
    append_page(&mut seen, vec![]);
    assert_eq!(seen.len(), 3);
}

#[test]
fn the_clock_is_found_where_no_row_is_over_it() {
    let text = |label: &str, y: i32| {
        let mut t = n("", label, [100, y, 200, 40], &[], vec![]);
        t["role"] = json!("text");
        t
    };
    let shown = |clock_y: i32, row_y: i32| {
        let view = n("lockscreen-date-view", "", [0, 0, 400, 800], &[], vec![text("Mon Jan 5", clock_y - 50), text("9:41", clock_y)]);
        clock(&frame("ios", "com.apple.springboard", true, vec![view, cell(row_y, "MAPS, now", "Traffic", "Leave now", vec![])]))
            .map(|b| b.y)
    };
    assert_eq!(shown(100, 400), Some(100));
    assert_eq!((shown(100, 90), shown(20, 20)), (Some(50), None), "under a row, and off the screen");
    assert_eq!(clock(&frame("ios", "com.apple.springboard", true, vec![])), None);
}

/// AutoMobile's iOS 26 capture.
#[test]
fn a_captured_notification_center_reads() {
    let f = crate::ios_cover_sheet::tests::capture(include_str!(
        "../testdata/ios-cover-sheet/ios26-notification-center-notifications-hierarchy.json"
    ));
    let rows: Vec<_> = tray_rows(&f).iter().map(TrayRow::to_json).collect();
    assert_eq!(rows, [json!({"app": "MESSAGES", "title": "Lane 16148", "text": "Capture notification", "time": "now", "stacked": false})]);
}

#[test]
fn contains_takes_what_a_style_draws_and_title_and_text_do_not() {
    fn view<'a>(t: &'a (&'static str, &'static str)) -> Item<'a> {
        Item { title: Some("1 new update"), text: Some(t.0), drawn: vec![t.1], ..Item::default() }
    }
    let all = [("account", "Order 5518"), ("account", "Order 5519")];
    let pick = |w: Wanted| w.pick(&all, view).len();
    assert_eq!(pick(Wanted { contains: Some("order  5519".into()), ..Wanted::default() }), 1);
    assert_eq!(pick(Wanted { text: Some("5519".into()), ..Wanted::default() }), 0);
}

/// The shade of an API 30 emulator (#5745), cut to what its rows are told by: they have no id, and
/// neither has a section's header or the shelf below them.
fn shade_api_30() -> Vec<Value> {
    let ui = |id: &str, label: &str, at: [i32; 4], children: Vec<Value>| {
        let id = if id.is_empty() { String::new() } else { format!("com.android.systemui:id/{id}") };
        n(&id, label, at, &[], children)
    };
    let child = |y: i32, title: &str, text: &str| {
        let said =
            vec![ui("notification_title", title, [40, y, 176, 38], vec![]), ui("notification_text", text, [216, y, 472, 38], vec![])];
        let parts = vec![
            ui("fake_shadow", "", [8, y, 704, 298], vec![]),
            ui("expanded", "", [8, y, 704, 298], vec![ui("", "", [8, y, 704, 38], said)]),
        ];
        ui("", "", [8, y, 704, 38], parts)
    };
    let header = |y: i32, label: &str| {
        let text = ui("header_label", label, [16, y, 207, 96], vec![]);
        ui("", "", [8, y, 704, 96], vec![ui("content", "", [16, y, 688, 96], vec![text])])
    };
    let expand = n("android:id/expand_button", "Expand", [610, 450, 96, 96], &["click"], vec![]);
    let inside = vec![
        n("android:id/notification_header", "", [8, 444, 704, 108], &[], vec![expand]),
        child(536, "Deliveries: Bo", "Second"),
        child(628, "Orders", "2 new updates"),
    ];
    let group = ui("", "", [8, 444, 704, 308], vec![ui("notification_children_container", "", [8, 444, 704, 676], inside)]);
    let shelf = ui(
        "",
        "",
        [8, 1003, 704, 64],
        vec![ui("fake_shadow", "", [8, 1003, 704, 64], vec![]), ui("content", "", [8, 1003, 704, 64], vec![])],
    );
    let rows = vec![header(347, "Notifications"), group, header(761, "Silent"), shelf];
    vec![n("com.android.systemui:id/notification_stack_scroller", "", [0, 0, 720, 1120], &["scroll_forward"], rows)]
}

#[test]
fn rows_without_an_id_are_told_by_their_parts() {
    let f = frame("android", SYSTEM_UI, true, shade_api_30());
    assert_eq!(shade_rows(&f).iter().map(|r| r.node.bounds.map_or(0, |b| b.y)).collect::<Vec<_>>(), [444, 536, 628]);
    let row = shade_row(&f, Some("Orders"), Some("2 new updates"), false).expect("its own row");
    assert_eq!(row.node.bounds.map(|b| b.y), Some(628));
    assert!(closed_group(row.group.expect("grouped")).is_some_and(|b| has_id(b, "expand_button")));
}

#[test]
fn a_dump_with_the_shade_alone_is_the_open_shade() {
    let dumped = |windows: &[(&str, bool)]| {
        let mut f = frame("android", SYSTEM_UI, false, shade_api_30());
        f.source = "uiautomator".into();
        for (app, read) in windows {
            let mut w = frame("android", app, false, vec![]).windows.remove(0);
            w.root = w.root.filter(|_| *read);
            f.windows.push(w);
        }
        f
    };
    let shade = dumped(&[]);
    assert!(shade_open(&shade) && shade_scroller(&shade).is_some());
    assert!(shade_open(&dumped(&[("keyboard", false)])), "the keyboard's window has no nodes");
    assert!(!shade_open(&dumped(&[("com.example.app", true)])), "a banner over an app");
    let app = ObserveFrame { source: "uiautomator".into(), ..frame("android", "com.example.app", false, vec![]) };
    assert!(!shade_open(&app));
}

#[test]
fn a_row_partly_under_the_shelf_is_reached_above_it() {
    // An API 30 shade whose first conversation opened by itself: the third row's middle is the shelf's.
    let row = |y: i32, height: i32, title: &str| {
        let said = n("android:id/title", title, [40, y, 600, 38], &[], vec![]);
        n("", "", [8, y, 704, height], &[], vec![n("com.android.systemui:id/expanded", "", [8, y, 704, height], &[], vec![said])])
    };
    let part = |id: &str| n(id, "", [8, 1056, 704, 64], &[], vec![]);
    let shelf =
        n("", "", [8, 1056, 704, 64], &[], vec![part("com.android.systemui:id/fake_shadow"), part("com.android.systemui:id/content")]);
    let list = |last: Value| {
        let rows = vec![row(743, 209, "Line one"), last, shelf.clone(), n("", "", [0, 0, 0, 0], &[], vec![])];
        vec![n("com.android.systemui:id/notification_stack_scroller", "", [0, 0, 720, 1120], &["scroll_forward"], rows)]
    };
    let seen = |rows: Vec<Value>, title: &str| {
        let f = frame("android", SYSTEM_UI, true, rows);
        in_view(&f, shade_row(&f, Some(title), None, true).expect("shown").node).map(|b| (b.y, b.height))
    };
    assert_eq!(seen(list(row(953, 209, "Orders")), "Orders"), Some((953, 103)));
    assert_eq!(seen(list(row(953, 209, "Orders")), "Line one"), Some((743, 209)));
    assert_eq!(seen(list(row(1060, 60, "Orders")), "Orders"), None);
    assert_eq!(seen(vec![row(100, 80, "Orders")], "Orders"), Some((100, 80)), "no list, nothing over it");
}

#[test]
fn a_row_in_the_pile_at_the_bottom_or_under_the_status_bar_is_out_of_reach() {
    let row = |y: i32, height: i32| TrayRow {
        window: 1,
        key: String::new(),
        label: String::new(),
        bounds: Bounds { x: 42, y, width: 1122, height },
        app: None,
        title: Some("Order".into()),
        text: None,
        time: None,
        stacked: false,
    };
    // As iOS 27.2 drew them: a swipe at the last one's third cleared the one before it.
    let rows = [row(57, 198), row(1540, 198), row(1762, 198), row(1930, 196), row(2023, 185), row(2073, 162)];
    let reach: Vec<bool> = (0..rows.len()).map(|i| in_reach(&rows, i, 2622)).collect();
    assert_eq!(reach, [false, true, false, false, false, false]);
}

#[test]
fn the_buttons_of_the_lists_headers_are_no_notifications_own() {
    let button = |key: &str, id: &str, label: &str| json!({"key": key, "role": "button", "label": label, "identifier": id, "actions": ["click"], "bounds": {"x": 0, "y": 0, "width": 9, "height": 9}, "children": []});
    // iOS 27.2: over an opened stack, and over the older ones.
    let headers = vec![
        button("list/0/button[0]", "", "Confirm Show less"),
        button("list/0/button#clear-button", "clear-button", "Clear"),
        button("list/1/button#clear-button", "clear-button", "Clear"),
    ];
    assert!(own_buttons(&frame("ios", "com.apple.springboard", true, headers.clone())).is_empty());
    let all = [headers, vec![button("opened/button", "", "Reply")]].concat();
    let own: Vec<_> = own_buttons(&frame("ios", "com.apple.springboard", true, all)).iter().map(|(_, n)| n.label.clone()).collect();
    assert_eq!(own, [Some("Reply".to_owned())]);
    // An app under Notification Center has a Reply button, a field and a Send button too.
    let field = json!({"key": "field", "role": "text_field", "bounds": {"x": 0, "y": 0, "width": 9, "height": 9}, "actions": ["set_text"], "children": []});
    let answer = vec![field, button("app/reply", "", "Reply"), button("app/send", "", "Send")];
    for (app, theirs) in [("com.apple.springboard", true), ("a.chat", false)] {
        let f = frame("ios", app, true, answer.clone());
        assert_eq!((!own_buttons(&f).is_empty(), reply_field(&f).is_some()), (theirs, theirs), "{app}");
    }
}
