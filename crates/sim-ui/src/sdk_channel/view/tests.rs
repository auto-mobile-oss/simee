#![allow(clippy::unwrap_used)]

use super::*;

/// The golden event lines of `testdata/sdk`, as `sdk_events` serves them: in this order, seqs 1 to 5.
pub(crate) const GOLDEN: [(&str, &str); 5] = [
    ("handled_exception", include_str!("../../../testdata/sdk/event-handled-exception.json")),
    ("notification_action", include_str!("../../../testdata/sdk/event-notification-action.json")),
    ("crash", include_str!("../../../testdata/sdk/event-crash.json")),
    ("anr", include_str!("../../../testdata/sdk/event-anr.json")),
    ("navigation", include_str!("../../../testdata/sdk/event-navigation.json")),
];

pub(crate) fn page(bundle: &str, from: u64, kinds: &[(&str, &str)], dropped: u64, connected: bool) -> Value {
    let events: Vec<Value> = kinds
        .iter()
        .zip(from..)
        .map(|((kind, line), seq)| json!({"bundle_id": bundle, "kind": kind, "seq": seq, "event": serde_json::from_str::<Value>(line).unwrap()}))
        .collect();
    json!({"events": events, "cursor": format!("c{}", from + kinds.len() as u64), "dropped": dropped, "connected": connected})
}

fn feed() -> Feed {
    let mut f = Feed::default();
    f.absorb(&page("com.example.app", 1, &GOLDEN[..3], 0, true)).unwrap();
    f.absorb(&page("com.example.app", 4, &GOLDEN[3..], 7, true)).unwrap();
    f
}

fn kinds(f: &Feed, filter: &Filter) -> Vec<String> {
    f.shown(filter)
        .into_iter()
        .map(|e| match e {
            Entry::Event(r) => r.kind.clone(),
            Entry::Gap(n) => format!("gap {n}"),
        })
        .collect()
}

#[test]
fn pages_append_in_cursor_order_with_a_gap_row_for_dropped() {
    let f = feed();
    assert_eq!(kinds(&f, &Filter::default()), ["handled_exception", "notification_action", "crash", "gap 7", "anr", "navigation"]);
    assert_eq!((f.cursor.as_deref(), f.connected, f.dropped()), (Some("c6"), Some(true), 7));
}

#[test]
fn the_kind_bundle_and_text_filters_narrow_the_events_and_keep_the_gap() {
    let f = feed();
    let mut filter = Filter::default();
    filter.toggle_kind("crash");
    filter.toggle_kind("anr");
    assert_eq!(kinds(&f, &filter), ["crash", "gap 7", "anr"]);
    filter.toggle_kind("crash");
    assert_eq!(kinds(&f, &filter), ["gap 7", "anr"]);
    let by_text = Filter { query: "  REPLY ".into(), ..Filter::default() };
    assert_eq!(kinds(&f, &by_text), ["notification_action", "gap 7"], "case-folded, over the summary and the JSON");
    let other = Filter { bundle: Some("com.other".into()), ..Filter::default() };
    assert_eq!(kinds(&f, &other), ["gap 7"]);
    assert!(Filter::default().is_empty() && !by_text.is_empty());
}

#[test]
fn each_kind_has_a_summary() {
    let f = feed();
    let sums: Vec<String> = f.entries.iter().filter_map(|e| if let Entry::Event(r) = e { Some(r.summary()) } else { None }).collect();
    assert_eq!(
        sums,
        ["java.lang.IllegalStateException: boom", "Reply on n1", "java.lang.NullPointerException", "input dispatching timed out", "home"]
    );
}

#[test]
fn a_disconnected_answer_is_kept_as_a_state_not_as_events() {
    let mut f = Feed::default();
    f.absorb(&json!({"events": [], "cursor": null, "dropped": 0, "connected": false})).unwrap();
    assert_eq!((f.connected, f.entries.len(), f.cursor), (Some(false), 0, None));
}

#[test]
fn export_lines_parse_back_to_the_same_events() {
    let f = feed();
    let mut filter = Filter::default();
    filter.toggle_kind("crash");
    filter.toggle_kind("navigation");
    let text = export(&f.shown(&filter));
    assert_eq!(text.lines().count(), 2, "the gap row isn't an event");
    let back = parse_export(&text).unwrap();
    let want: Vec<&Row> =
        f.entries.iter().filter_map(|e| if let Entry::Event(r) = e { Some(r) } else { None }).filter(|r| filter.matches(r)).collect();
    assert_eq!(back.iter().collect::<Vec<_>>(), want);
    assert!(parse_export("{\"kind\":1}").unwrap_err().starts_with("line 1"));
}

#[test]
fn a_malformed_answer_is_refused_whole() {
    let mut f = Feed::default();
    assert!(f.absorb(&json!({"cursor": "c"})).is_err());
    assert!(f.absorb(&json!({"events": [{"kind": "crash"}], "connected": true})).is_err());
    assert!(f.entries.is_empty() && f.connected.is_none());
}

#[test]
fn the_oldest_entries_go_past_the_most() {
    let mut f = Feed::with_cap(10);
    let one = [GOLDEN[4]];
    for i in 0..10 {
        f.absorb(&page("b", i, &one, 0, true)).unwrap();
    }
    assert_eq!(f.entries.len(), 10);
    assert!(!f.trimmed, "at the cap is not past it");
    for i in 10..13 {
        f.absorb(&page("b", i, &one, 0, true)).unwrap();
    }
    assert_eq!(f.entries.len(), 10);
    assert!(f.trimmed);
    // The first three absorbed went; the 4th is the oldest kept.
    assert_eq!(f.entries.first(), Some(&Entry::Event(Row::from_json(&page("b", 3, &one, 0, true)["events"][0]).unwrap())));
}

#[test]
fn a_default_feed_keeps_the_most() {
    assert_eq!(Feed::default(), Feed::with_cap(MAX_ENTRIES));
}
