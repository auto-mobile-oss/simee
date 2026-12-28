use serde_json::{Value, json};

use super::*;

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
    let open = n("swipe-action-button-identifier", "Open", [10, 300, 80, 70], &["click"], vec![]);
    let f = frame(
        "ios",
        "com.apple.springboard",
        true,
        vec![
            n("ListCell", "", [10, 0, 380, 200], &["click"], vec![]),
            cell(400, "MESSAGES, Grouped, 5m ago", "Ada", "Lunch, today?", vec![]),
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
