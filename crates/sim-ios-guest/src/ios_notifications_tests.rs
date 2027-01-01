use super::*;
use sim_core::a11y::Bounds;

fn row(app: &str, title: &str, text: &str, stacked: bool) -> TrayRow {
    let given = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    let bounds = Bounds { x: 0, y: 0, width: 10, height: 10 };
    TrayRow {
        window: 1,
        key: String::new(),
        label: String::new(),
        bounds,
        app: given(app),
        title: given(title),
        text: given(text),
        time: None,
        stacked,
    }
}

/// Of one app, `thread/text`.
fn list(items: &[&'static str]) -> Vec<Listed<'static>> {
    let one = |i: &&'static str| {
        let (thread, text) = i.split_once('/').expect("thread/text");
        Listed { bundle_id: "a.chat", thread, app: Some("Chat"), title: Some("Order"), text: Some(text), age: None }
    };
    items.iter().map(one).collect()
}

/// `section/stack: text`, a closed stack's text in brackets, keyed as iOS 27.2 keys them.
fn drawn(rows: &[&str]) -> Vec<TrayRow> {
    let one = |(i, given): (usize, &&str)| {
        let (at, text) = given.split_once(": ").expect("section/stack: text");
        let closed = text.strip_prefix('[').and_then(|t| t.strip_suffix(']'));
        let key = if closed.is_some() { format!("list/{at}") } else { format!("list/{at}/button[{i}]") };
        TrayRow { key, ..row("CHAT", "Order", closed.unwrap_or(text), closed.is_some()) }
    };
    rows.iter().enumerate().map(one).collect()
}

fn placed(rows: &[&str], items: &[&'static str], top: bool, fresh: usize) -> Vec<Vec<usize>> {
    place(&drawn(rows), &list(items), (top, false), fresh).into_iter().map(|can| can.into_iter().collect()).collect()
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
fn rows_that_read_the_same_are_told_apart_by_their_place_in_a_stack() {
    let one_stack = ["0/0: Same", "0/0: Late", "0/0: Same"];
    assert_eq!(placed(&one_stack, &["/Same", "/Late", "/Same"], true, 0), [[0], [1], [2]]);
    // Closed, a stack is all it holds.
    assert_eq!(placed(&["0/0: [Same]", "0/1: Same"], &["a/Same", "b/Same", "a/Late"], true, 0), [vec![0, 2], vec![1]]);
    // Two of one thread and one of another, as iOS 27.2 drew them, all evenly spaced.
    let rows = ["0/0: Same", "0/0: Same", "0/1: Same", "0/2: Other"];
    assert_eq!(placed(&rows, &["a/Same", "b/Same", "a/Same", "c/Other"], true, 0), [[0], [2], [1], [3]]);
}

#[test]
fn the_order_of_the_stacks_tells_nothing() {
    // `a` is first though `b` is newer: its newest was dismissed, and iOS left it where it was.
    let list = ["b/Late", "b/Same", "a/Same", "a/Same", "a/Same"];
    assert_eq!(placed(&["0/0: Same", "0/0: Same", "0/0: Same", "0/1: Late", "0/1: Same"], &list, true, 0), [[2], [3], [4], [0], [1]]);
    // So with one in each, neither is known.
    assert_eq!(placed(&["0/0: Same", "0/1: Same"], &["a/Same", "b/Same"], true, 0), [[0, 1], [0, 1]]);
}

#[test]
fn those_since_the_last_unlock_have_stacks_of_their_own() {
    // As iOS 27.2 drew it: the newest alone, then its thread's older stack.
    assert_eq!(placed(&["0/0: Same", "1/0: [Same]"], &["a/Same", "a/Same", "a/Same"], true, 0), [vec![0], vec![1, 2]]);
    // An older stack may be drawn above one that is newer.
    let list = ["a/Same", "c/Tap", "a/Same", "a/Same"];
    assert_eq!(placed(&["0/0: Same", "1/0: Same", "1/0: Same", "1/1: Tap"], &list, true, 0), [[0], [2], [3], [1]]);
}

#[test]
fn the_time_a_row_shows_tells_those_apart_that_came_at_other_times() {
    let mut list = list(&["a/Same", "b/Same"]);
    (list[0].age, list[1].age) = (Some(5 * 60 + 50), Some(48 * 60 + 3));
    let mut rows = drawn(&["0/0: Same", "0/1: Same"]);
    let mut place = |first: &str, second: &str, list: &[Listed<'_>]| {
        (rows[0].time, rows[1].time) = (Some(first.to_owned()), Some(second.to_owned()));
        place(&rows, list, (true, true), 0).into_iter().map(|can| can.into_iter().collect()).collect::<Vec<Vec<usize>>>()
    };
    assert_eq!(place("48分前", "5分前", &list), [[1], [0]]);
    // The screen may be a minute behind.
    assert_eq!(place("47 minutes ago", "4 minutes ago", &list), [[1], [0]]);
    // What is no count of minutes says nothing, nor does any on one of over an hour.
    assert_eq!(place("now", "3:22 PM", &list), [[0, 1], [0, 1]]);
    (list[0].age, list[1].age) = (Some(2 * 3600), Some(3 * 3600));
    assert_eq!(place("3 hours ago", "2 hours ago", &list), [[0, 1], [0, 1]]);
}

#[test]
fn one_listed_and_not_drawn_yet_leaves_the_others_their_places() {
    let rows = ["0/0: Same", "0/0: Same", "0/1: Same"];
    assert_eq!(placed(&rows, &["c/Tap", "a/Same", "b/Same", "a/Same"], true, 1), [[1], [3], [2]]);
    // One that reads the same may be the one drawn, or not.
    assert_eq!(placed(&["0/0: Same"], &["/Same", "/Same"], true, 1), [[0, 1]]);
    // Two rows, and nothing below them: one of the three isn't drawn, the newest.
    let (rows, list) = (drawn(&["0/0: Same", "0/1: Same"]), list(&["a/Same", "b/Same", "a/Same"]));
    let place = |fresh: usize| place(&rows, &list, (true, true), fresh);
    assert_eq!(place(1), [BTreeSet::from([1, 2]), BTreeSet::from([1, 2])]);
    // No newer one could be missing: the rows fit nothing, and go by what they read.
    assert_eq!(place(0), [BTreeSet::from([0, 1, 2]), BTreeSet::from([0, 1, 2])]);
}

#[test]
fn a_run_of_rows_fits_anywhere_in_the_list() {
    assert_eq!(placed(&["0/0: C", "0/0: D"], &["/A", "/B", "/C", "/D", "/E"], false, 0), [[2], [3]]);
    // Nothing says which of the two it is.
    assert_eq!(placed(&["0/0: Same"], &["/Same", "/Same"], false, 0), [[0, 1]]);
    // Unless it is the list's first row.
    assert_eq!(placed(&["0/0: Same"], &["/Same", "/Same"], true, 0), [[0]]);
}

#[test]
fn rows_drawn_another_way_go_by_what_they_read() {
    // Grouping off: the threads are mixed.
    let rows = ["0/0: B", "0/0: A", "0/0: A"];
    assert_eq!(placed(&rows, &["a/A", "b/B", "a/A"], true, 0), [vec![1], vec![0, 2], vec![0, 2]]);
    assert_eq!(placed(&["0/0: Gone", "0/0: B"], &["a/A", "b/B"], true, 0), [vec![], vec![1]]);
    // Keys that name no container.
    assert_eq!(place(&[row("CHAT", "Order", "A", false)], &list(&["a/A", "b/B", "a/A"]), (true, false), 0), [BTreeSet::from([0, 2])]);
    // Another listed app's row isn't this one's; a name in the device's language is no other app's.
    let mail = Listed { bundle_id: "a.mail", app: Some("Mail"), title: Some("Order"), text: Some("A"), ..Listed::default() };
    let both = [list(&["/A"])[0], mail];
    assert_eq!(
        place(&[row("MAIL", "Order", "A", false), row("CHAT", "Order", "A", false)], &both, (false, false), 0),
        [BTreeSet::from([1]), BTreeSet::from([0])]
    );
    assert_eq!(place(&[row("NACHRICHTEN", "Order", "A", false)], &list(&["/A"]), (false, false), 0)[0], BTreeSet::from([0]));
    // Mail's row isn't Chat's, though Chat has no row there.
    assert_eq!(place(&[row("MAIL", "Order", "A", false)], &both, (false, false), 0), [BTreeSet::from([1])]);
    // Nor is one of an app whose name isn't known, where Chat's own are drawn by its name.
    let unnamed = Listed { bundle_id: "a.phone", app: None, ..mail };
    let rows = [row("PHONE", "Order", "A", false), row("CHAT", "Order", "A", false)];
    assert_eq!(place(&rows, &[both[0], unnamed], (false, false), 0)[0], BTreeSet::from([1]));
    // One with no title, whose row has the app's name there.
    let untitled = Listed { bundle_id: "a.chat", app: Some("Chat"), text: Some("A"), ..Listed::default() };
    assert_eq!(place(&[row("CHAT", "Chat", "A", false)], &[untitled], (false, false), 0)[0], BTreeSet::from([0]));
}

/// The format is private: one that differs is an error, not an empty or a partial list.
#[test]
fn another_format_is_refused_whole() {
    use sim_core::plist::archive::encode_bytes;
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

#[test]
fn a_push_registration_has_its_token_or_waits_for_it() {
    let read = |bytes: &[u8]| registration(bytes).expect("a registration");
    assert_eq!(read(include_bytes!("../testdata/ios-push-registration/ios-26-5-token.plist")), PushRegistration::Token);
    assert_eq!(read(include_bytes!("../testdata/ios-push-registration/ios-27-2-token.plist")), PushRegistration::Token);
    assert_eq!(read(include_bytes!("../testdata/ios-push-registration/ios-27-2-asked.plist")), PushRegistration::Asked);
    assert!(registration(b"").is_err());
    let index = include_bytes!("../testdata/ios-notifications/data/Library/UserNotifications/Library.plist");
    assert!(registration(index).is_err(), "another file says neither");
}
