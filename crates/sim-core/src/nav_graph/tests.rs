#![allow(clippy::unwrap_used)]

use super::*;
use crate::sdk_channel::{Known, Message};

fn nav(ts: i64, dest: &str, metadata: Option<&[(&str, &str)]>) -> Typed {
    Typed::Navigation {
        timestamp: ts,
        application_id: Some("com.example.app".into()),
        destination: dest.into(),
        source: "COMPOSE_NAVIGATION".into(),
        arguments: None,
        metadata: metadata.map(|m| m.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()),
    }
}

fn edge<'a>(g: &'a Graph, from: &str, to: &str, kind: Kind) -> Option<&'a Edge> {
    g.edges.iter().find(|e| e.from == from && e.to == to && e.kind == kind)
}

#[test]
fn golden_lines_build_the_nodes_and_edges() {
    let batch = include_str!("../../testdata/sdk/msg-batch.jsonl");
    let Message::Known(Known::Batch { events, .. }) = Message::decode(batch.trim_end().as_bytes()).unwrap() else {
        panic!("a batch");
    };
    let single = Event::decode(include_str!("../../testdata/sdk/event-navigation.json")).unwrap();
    let mut g = Graph::default();
    for e in events.iter().chain([&single]) {
        g.apply_event(e);
    }
    // The crash and the unknown `hang` are ignored; `home` twice in a row is a reload.
    assert_eq!(g.app, "com.example.app");
    assert_eq!(g.nodes.keys().collect::<Vec<_>>(), ["home"]);
    assert_eq!(g.nodes["home"].args.iter().collect::<Vec<_>>(), ["id"]);
    assert_eq!(g.nodes["home"].visits, 1);
    assert!(g.edges.is_empty());
    assert_eq!(g.current.as_deref(), Some("home"));
    assert!(!g.apply_event(&events[1]));
}

#[test]
fn templates_numeric_and_uuid_segments() {
    assert_eq!(template("/item/42"), "/item/{id}");
    assert_eq!(template("item/43?ref=x#top"), "item/{id}");
    assert_eq!(template("user/123e4567-e89b-12d3-a456-426614174000/posts"), "user/{uuid}/posts");
    assert_eq!(template("Detail(id: 42)"), "Detail");
    assert_eq!(template("home"), "home");
    assert_eq!(template("v2/list"), "v2/list");
}

#[test]
fn items_share_a_node_and_count_edges() {
    let mut g = Graph::default();
    g.apply(&nav(1, "/list", None));
    g.apply(&nav(2, "/item/42", None));
    g.apply(&nav(3, "/list", Some(&[("action", "back")])));
    g.apply(&nav(4, "/item/43", None));
    assert_eq!(g.nodes.len(), 2);
    assert_eq!(g.nodes["/item/{id}"].visits, 2);
    let e = edge(&g, "/list", "/item/{id}", Kind::Forward).unwrap();
    assert_eq!((e.count, e.last_seen), (2, 4));
}

#[test]
fn back_is_explicit_or_the_screen_beneath() {
    let mut g = Graph::default();
    g.apply(&nav(1, "a", None));
    g.apply(&nav(2, "b", None));
    g.apply(&nav(3, "a", None));
    assert_eq!(edge(&g, "b", "a", Kind::Back).unwrap().count, 1);
    assert_eq!(edge(&g, "a", "b", Kind::Forward).unwrap().count, 1);
    assert_eq!(g.edges.len(), 2);
    g.apply(&nav(4, "c", Some(&[("direction", "Pop")])));
    assert!(edge(&g, "a", "c", Kind::Back).is_some());
    assert!(edge(&g, "a", "c", Kind::Forward).is_none());
}

#[test]
fn current_follows_the_last_event() {
    let mut g = Graph::default();
    assert_eq!(g.current, None);
    g.apply(&nav(1, "a", None));
    g.apply(&nav(2, "b", None));
    assert_eq!(g.current.as_deref(), Some("b"));
    g.apply(&nav(3, "a", None));
    assert_eq!(g.current.as_deref(), Some("a"));
}

fn fixture() -> Graph {
    let mut g = Graph::default();
    g.apply(&nav(0, "root", None));
    for i in 0..19 {
        // A tree with a cross link and a loop, so rows hold several nodes.
        let parent = if i < 4 { "root".to_owned() } else { format!("n{}", (i - 4) / 2) };
        let mut at = 100 * i64::from(i);
        g.current = Some(parent);
        g.apply(&nav(at + 1, &format!("n{i}"), None));
        at += 2;
        g.apply(&nav(at, "n0", Some(&[("action", "back")])));
    }
    g
}

#[test]
fn layout_is_deterministic_without_overlap() {
    let g = fixture();
    assert_eq!(g.nodes.len(), 20);
    let a = g.layout();
    assert_eq!(a.len(), 20);
    assert_eq!(a, Graph::parse(&g.to_json()).unwrap().layout());
    for (i, p) in a.iter().enumerate() {
        for q in &a[i + 1..] {
            let apart = p.x + p.w <= q.x || q.x + q.w <= p.x || p.y + p.h <= q.y || q.y + q.h <= p.y;
            assert!(apart, "{} overlaps {}", p.id, q.id);
        }
    }
    let y = |id: &str| a.iter().find(|p| p.id == id).unwrap().y;
    assert_eq!(y("root"), 0);
    assert!(y("n0") > y("root") && y("n10") > y("n0"));
}

#[test]
fn layout_places_a_pure_cycle() {
    let mut g = Graph::default();
    g.apply(&nav(1, "a", None));
    g.apply(&nav(2, "b", None));
    g.edges.push(Edge { from: "b".into(), to: "a".into(), kind: Kind::Forward, count: 1, last_seen: 3 });
    assert_eq!(g.layout().len(), 2);
}

#[test]
fn json_round_trips_and_merge_adds_counts() {
    let mut a = Graph::default();
    a.apply(&nav(1, "a", None));
    a.apply(&nav(2, "b", None));
    assert_eq!(Graph::parse(&a.to_json()).unwrap(), Graph { current: None, stack: vec![], ..a.clone() });
    let mut b = Graph::default();
    b.apply(&nav(5, "a", None));
    b.apply(&nav(6, "b", None));
    b.apply(&nav(7, "c", None));
    let mut m = a.clone();
    m.merge(&b);
    assert_eq!(m.nodes["a"].visits, 2);
    assert_eq!((m.nodes["a"].first_seen, m.nodes["a"].last_seen), (1, 5));
    let e = edge(&m, "a", "b", Kind::Forward).unwrap();
    assert_eq!((e.count, e.last_seen), (2, 6));
    assert!(edge(&m, "b", "c", Kind::Forward).is_some());
    assert_eq!(m.current.as_deref(), Some("c"));
}

#[test]
fn parse_rejects_other_versions() {
    let g = Graph { version: 9, ..Graph::default() };
    assert!(matches!(Graph::parse(&g.to_json()), Err(ParseError::Version(9))));
    assert!(matches!(Graph::parse("{"), Err(ParseError::Json(_))));
}

#[test]
fn restart_keeps_counts_and_starts_the_path_afresh() {
    let mut g = Graph::default();
    for (t, d) in [(1, "a"), (2, "b"), (3, "a")] {
        g.apply(&nav(t, d, None));
    }
    let before = g.edges.clone();
    g.restart();
    assert_eq!(g.current, None);
    g.apply(&nav(100, "b", None));
    assert_eq!(g.edges, before);
    assert_eq!(g.nodes["b"].visits, 2);
    // A reload sees the same: the first event after it adds no edge.
    let mut h = Graph::parse(&g.to_json()).unwrap();
    h.apply(&nav(200, "a", None));
    assert_eq!(h.edges, before);
}
