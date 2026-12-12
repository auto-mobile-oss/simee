#![allow(clippy::unwrap_used)]

use super::*;
use crate::sdk_channel::ring::Ring;

fn event(kind: &str, n: usize) -> Event {
    Event::decode(&format!(r#"{{"type":"{kind}","n":{n}}}"#)).unwrap()
}

fn ring(batches: &[(u64, &[&str])]) -> Ring {
    let mut ring = Ring::default();
    for (stamp, kinds) in batches {
        ring.push_batch_at(kinds.iter().enumerate().map(|(i, k)| event(k, i)).collect(), *stamp).unwrap();
    }
    ring
}

fn read(bundle: &str, ring: &Ring, from: &Cursor) -> (String, Read) {
    (bundle.to_owned(), ring.read(from.position(bundle), 10_000))
}

fn kinds(page: &Page) -> Vec<(&str, &str)> {
    page.events.iter().map(|i| (i.bundle_id.as_str(), i.kind)).collect()
}

#[test]
fn a_cursor_round_trips_and_refuses_another_generation() {
    let mut c = Cursor::start("g1");
    c.set("com.a", 3);
    c.set("odd~id=%", 7);
    let text = c.encode();
    assert_eq!(Cursor::decode(&text, "g1"), Ok(c));
    let stale = Cursor::decode(&text, "g2").unwrap_err();
    assert!(matches!(stale, Refused::Stale { .. }));
    assert!(stale.to_string().contains("without `cursor`"));
    for bad in ["", "g1~x", "g1~a=b", "~a=1"] {
        assert!(matches!(Cursor::decode(bad, "g1"), Err(Refused::Malformed(_))), "{bad}");
    }
}

#[test]
fn kinds_are_checked_and_events_classified() {
    assert_eq!(parse_kinds(&["interaction", "custom"]), Ok(vec!["interaction", "custom"]));
    assert_eq!(parse_kinds(&["network"]), Err(Refused::Kind("network".into())));
    assert_eq!(kind_of(&event("hang", 0)), Some("hang"));
    assert_eq!(kind_of(&event("interaction", 0)), Some("interaction"));
    assert_eq!(kind_of(&event("my_thing", 0)), Some("custom"));
    assert_eq!(kind_of(&event("frame_metrics", 0)), None);
}

#[test]
fn bundles_merge_in_arrival_order_and_dropped_kinds_never_appear() {
    let a = ring(&[(1, &["hang", "log"]), (4, &["interaction"])]);
    let b = ring(&[(2, &["custom_one"]), (3, &["frame_metrics"])]);
    let from = Cursor::start("g");
    let page = page(&from, vec![read("a", &a, &from), read("b", &b, &from)], &[], 100);
    assert_eq!(kinds(&page), [("a", "hang"), ("b", "custom"), ("a", "interaction")]);
    assert_eq!(page.cursor.position("a"), 3);
    assert_eq!(page.cursor.position("b"), 2);
    assert_eq!(page.dropped, 0);
}

#[test]
fn a_filter_keeps_only_its_kinds_and_the_cursor_moves_past_the_rest() {
    let a = ring(&[(1, &["hang", "interaction", "hang"])]);
    let from = Cursor::start("g");
    let page = page(&from, vec![read("a", &a, &from)], &["interaction"], 100);
    assert_eq!(kinds(&page), [("a", "interaction")]);
    assert_eq!(page.cursor.position("a"), 3);
}

#[test]
fn a_cut_page_continues_where_it_stopped_without_skipping_a_bundle() {
    let a = ring(&[(1, &["hang"]), (3, &["hang"])]);
    let b = ring(&[(2, &["interaction"]), (4, &["interaction"])]);
    let mut at = Cursor::start("g");
    let mut seen: Vec<(String, &str)> = Vec::new();
    for _ in 0..4 {
        let p = page(&at, vec![read("a", &a, &at), read("b", &b, &at)], &[], 1);
        seen.extend(p.events.iter().map(|i| (i.bundle_id.clone(), i.kind)));
        at = p.cursor;
    }
    assert_eq!(seen, [("a".into(), "hang"), ("b".into(), "interaction"), ("a".into(), "hang"), ("b".into(), "interaction")]);
    assert!(page(&at, vec![read("a", &a, &at), read("b", &b, &at)], &[], 1).events.is_empty());
}

#[test]
fn an_overflowed_ring_reports_what_the_reader_missed() {
    let mut a = Ring::new(2, crate::sdk_channel::ring::MAX_BYTES);
    a.push_batch_at(vec![event("hang", 0), event("hang", 1)], 1).unwrap();
    a.push_batch_at(vec![event("interaction", 2)], 2).unwrap();
    let from = Cursor::start("g");
    let first = page(&from, vec![read("a", &a, &from)], &[], 100);
    assert_eq!(first.dropped, 1);
    let again = page(&first.cursor, vec![read("a", &a, &first.cursor)], &[], 100);
    assert_eq!((again.dropped, again.events.len()), (0, 0));
}
