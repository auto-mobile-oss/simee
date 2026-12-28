use super::*;
use crate::a11y::Bounds;

fn row(app: &str, title: &str, text: &str, stacked: bool) -> TrayRow {
    let given = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    let bounds = Bounds { x: 0, y: 0, width: 10, height: 10 };
    TrayRow { window: 1, key: String::new(), bounds, app: given(app), title: given(title), text: given(text), time: None, stacked }
}

/// Of one app, `thread/text`.
fn list(items: &[&'static str]) -> Vec<Listed<'static>> {
    let one = |i: &&'static str| {
        let (thread, text) = i.split_once('/').expect("thread/text");
        Listed { bundle_id: "a.chat", thread, app: Some("Chat"), title: Some("Order"), text: Some(text) }
    };
    items.iter().map(one).collect()
}

fn placed(rows: &[(&str, bool)], items: &[&'static str]) -> Vec<Vec<usize>> {
    let rows: Vec<TrayRow> = rows.iter().map(|(text, stacked)| row("CHAT", "Order", text, *stacked)).collect();
    place(&rows, &list(items), false).into_iter().map(|can| can.into_iter().collect()).collect()
}

#[test]
fn a_recorded_store_reads_back() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/ios-notifications/data/Library/UserNotifications");
    let read = |name: &str| std::fs::read(format!("{folder}/{name}")).expect("recorded");
    let apps = apps(&read(INDEX)).expect("the index");
    let of = |app: &str| {
        let dir = &apps.iter().find(|(a, _)| a == app).expect("indexed").1;
        delivered(app, &read(&format!("{dir}/{DELIVERED}"))).expect("read")
    };
    let chat = of("com.apple.MobileSMS");
    let first = &chat[0];
    assert_eq!((first.title.as_deref(), first.text.as_deref(), first.thread.as_deref()), (Some("Order"), Some("Ready"), Some("kitchen")));
    assert_eq!(first.key(), format!("ios|com.apple.MobileSMS|{}", first.identifier));
    assert_eq!(crate::notification_feed::package_of(&first.key()), Some("com.apple.MobileSMS"));
    // Recorded on 2026-12-28.
    assert!((1_798_416_000_000..1_798_502_400_000).contains(&first.posted_ms), "{first:?}");
    assert!(chat.iter().any(|n| n.subtitle.as_deref() == Some("Table 4")));
    let keys: BTreeSet<String> = chat.iter().map(Delivered::key).collect();
    assert_eq!(keys.len(), chat.len(), "those that read the same have keys of their own");
    let plain = &of("com.apple.shortcuts")[0];
    assert_eq!((&plain.title, plain.text.as_deref(), &plain.thread), (&None, Some("Two\nlines, with a comma"), &None));
    assert_eq!(of("com.apple.Health"), [], "an app that has none");
    assert!(delivered("a", b"bplist00").is_err() && super::apps(b"bplist00").is_err());
}

#[test]
fn rows_that_read_the_same_are_told_apart_by_their_place() {
    // One stack, opened.
    assert_eq!(placed(&[("Same", false), ("Late", false), ("Same", false)], &["/Same", "/Late", "/Same"]), [[0], [1], [2]]);
    // Closed, a stack is all it holds; those after it keep their places.
    assert_eq!(placed(&[("Same", true), ("Same", false)], &["a/Same", "b/Same", "a/Late"]), [vec![0, 2], vec![1]]);
    // The second of a thread is drawn before the first of another that is newer.
    assert_eq!(placed(&[("Same", false), ("Same", false), ("Same", false)], &["a/Same", "b/Same", "a/Same"])[0], [0]);
}

#[test]
fn those_since_the_last_unlock_have_stacks_of_their_own() {
    // As iOS 27.2 drew it: the newest alone, then its thread's older stack.
    assert_eq!(placed(&[("Same", false), ("Same", true)], &["a/Same", "a/Same", "a/Same"]), [vec![0], vec![1, 2]]);
}

#[test]
fn the_room_for_a_header_tells_where_an_opened_stack_begins() {
    // As iOS 27.2 drew two opened stacks: the second one's name is above its first row.
    let at = |y: i32, text: &str| {
        let mut row = row("CHAT", "Order", text, false);
        row.bounds = Bounds { x: 42, y, width: 1122, height: 198 };
        row
    };
    let rows = [at(960, "Other"), at(1182, "Same"), at(1596, "Same"), at(1818, "Same"), at(2040, "Same")];
    let list = list(&["b/Other", "a/Same", "b/Same", "a/Same", "a/Same"]);
    let one = |i: usize| BTreeSet::from([i]);
    assert_eq!(place(&rows, &list, true), [one(0), one(2), one(1), one(3), one(4)]);
}

#[test]
fn a_run_of_rows_fits_anywhere_in_the_list() {
    assert_eq!(placed(&[("C", false), ("D", false)], &["/A", "/B", "/C", "/D", "/E"]), [[2], [3]]);
    // Nothing says which of the two it is.
    assert_eq!(placed(&[("Same", false)], &["/Same", "/Same"]), [[0, 1]]);
    // Unless it is the list's first row.
    assert_eq!(place(&[row("CHAT", "Order", "Same", false)], &list(&["/Same", "/Same"]), true), [BTreeSet::from([0])]);
}

#[test]
fn rows_drawn_another_way_go_by_what_they_read() {
    // Grouping off: the threads are mixed.
    assert_eq!(placed(&[("A", false), ("B", false), ("C", false)], &["a/A", "b/B", "a/C"]), [[0], [1], [2]]);
    assert_eq!(placed(&[("B", false), ("A", false), ("A", false)], &["a/A", "b/B", "a/A"]), [vec![1], vec![0, 2], vec![0, 2]]);
    assert_eq!(placed(&[("Gone", false), ("B", false)], &["a/A", "b/B"]), [vec![], vec![1]]);
    // Another listed app's row isn't this one's; a name in the device's language is no other app's.
    let mail = Listed { bundle_id: "a.mail", app: Some("Mail"), title: Some("Order"), text: Some("A"), ..Listed::default() };
    let both = [list(&["/A"])[0], mail];
    assert_eq!(
        place(&[row("MAIL", "Order", "A", false), row("CHAT", "Order", "A", false)], &both, false),
        [BTreeSet::from([1]), BTreeSet::from([0])]
    );
    assert_eq!(place(&[row("NACHRICHTEN", "Order", "A", false)], &list(&["/A"]), false)[0], BTreeSet::from([0]));
    // Mail's row isn't Chat's, though Chat has no row there.
    assert_eq!(place(&[row("MAIL", "Order", "A", false)], &both, false), [BTreeSet::from([1])]);
    // One with no title, whose row has the app's name there.
    let untitled = Listed { bundle_id: "a.chat", app: Some("Chat"), text: Some("A"), ..Listed::default() };
    assert_eq!(place(&[row("CHAT", "Chat", "A", false)], &[untitled], false)[0], BTreeSet::from([0]));
}

/// The format is private: one that differs is an error, not an empty or a partial list.
#[test]
fn another_format_is_refused_whole() {
    use crate::plist::archive::encode_bytes;
    let text = |s: &str| Obj::String(s.to_owned());
    let date = Obj::Object { class: "NSDate".to_owned(), fields: vec![("NS.time".to_owned(), Obj::Real(0.0))] };
    let parts = [("AppNotificationIdentifier", text("i")), ("AppNotificationMessage", text("Hi")), ("AppNotificationCreationDate", date)];
    let archive = |without: &str| {
        let kept = parts.iter().filter(|(k, _)| *k != without).map(|(k, v)| (text(k), v.clone())).collect();
        encode_bytes(&Obj::Array(vec![Obj::Dict(kept)])).expect("an archive")
    };
    assert_eq!(delivered("a.b", &archive("")).expect("whole")[0].posted_ms, 978_307_200_000);
    for (without, _) in &parts {
        assert!(delivered("a.b", &archive(without)).is_err(), "{without}");
    }
    assert!(delivered("a.b", &encode_bytes(&Obj::Dict(Vec::new())).expect("an archive")).is_err());
    assert!(super::apps(&encode_bytes(&Obj::Dict(vec![(text("a.b"), Obj::Int(1))])).expect("an archive")).is_err());
}
