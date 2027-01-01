//! Readings over AutoMobile's Wear OS 7 captures (`testdata/wear-tray/`, copied with their
//! provenance and license from AutoMobile at `70ee1eb20e`, `test/fixtures/wear/systemtray/`). The
//! cases follow its `systemTrayWatch*.test.ts`: the readings only, with no gestures or timers.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;

use serde_json::Value;

use super::*;
use sim_core::a11y::{finish, uiautomator};

const ALERT_FULL: &str = include_str!("../../testdata/wear-tray/ctrlproxy-alert-full.json");
const ALERT_SHY: &str = include_str!("../../testdata/wear-tray/ctrlproxy-alert-shy-over-launcher.json");
const EXPANDED: &str = include_str!("../../testdata/wear-tray/ctrlproxy-card-expanded.json");
const EXPANDED_HEADER_OFFSCREEN: &str = include_str!("../../testdata/wear-tray/ctrlproxy-card-expanded-header-offscreen.json");
const EXPANDED_OFFSCREEN: &str = include_str!("../../testdata/wear-tray/ctrlproxy-card-expanded-offscreen.json");
const REPLY_INPUT: &str = include_str!("../../testdata/wear-tray/ctrlproxy-card-expanded-reply-input.json");
const REPLY_KEYBOARD: &str = include_str!("../../testdata/wear-tray/ctrlproxy-reply-keyboard.json");
const REPLY_TYPED: &str = include_str!("../../testdata/wear-tray/ctrlproxy-reply-keyboard-typed.json");
const CLIPPED_A: &str = include_str!("../../testdata/wear-tray/ctrlproxy-round384-stream-clipped-a.json");
const END_B: &str = include_str!("../../testdata/wear-tray/ctrlproxy-round384-stream-end-b.json");
const REPLY_CARD: &str = include_str!("../../testdata/wear-tray/ctrlproxy-round384-stream-reply-card.json");
const WHOLE_A: &str = include_str!("../../testdata/wear-tray/ctrlproxy-round384-stream-whole-a.json");
const SCROLLED: &str = include_str!("../../testdata/wear-tray/ctrlproxy-stream-scrolled.json");
const TOP: &str = include_str!("../../testdata/wear-tray/ctrlproxy-stream-top.json");
const PAGE_1: &str = include_str!("../../testdata/wear-tray/ctrlproxy-stream-page-1.json");
const DISMISS_REVEALED: &str = include_str!("../../testdata/wear-tray/notification-stream-dismiss-revealed.xml");
const SINGLE_CARD: &str = include_str!("../../testdata/wear-tray/notification-stream-single-card.xml");
const THREE_TOP: &str = include_str!("../../testdata/wear-tray/notification-stream-three-cards-top.xml");
const STREAM: &str = include_str!("../../testdata/wear-tray/notification-stream.xml");

// --- the test-only reader of AutoMobile's CtrlProxy hierarchy JSON ---

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_str) == Some("true")
}

fn bounds(v: &Value) -> Option<Bounds> {
    match v.get("bounds")? {
        Value::Array(b) => {
            let n: Vec<i32> = b.iter().filter_map(|x| x.as_i64()).map(|x| x as i32).collect();
            (n.len() == 4).then(|| Bounds::from_corners(n[0], n[1], n[2], n[3]))
        }
        Value::Object(o) => {
            let g = |k: &str| o.get(k).and_then(Value::as_i64).map(|x| x as i32);
            Some(Bounds::from_corners(g("left")?, g("top")?, g("right")?, g("bottom")?))
        }
        _ => None,
    }
}

/// A node's children: CtrlProxy's `node` is one object or an array of them.
fn kids(v: &Value) -> Vec<&Value> {
    match v.get("node") {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(o @ Value::Object(_)) => vec![o],
        _ => Vec::new(),
    }
}

fn convert(v: &Value, windows: &HashMap<i64, String>) -> A11yNode {
    let children: Vec<A11yNode> = kids(v).into_iter().map(|k| convert(k, windows)).collect();
    let class = text(v, "className").or_else(|| text(v, "class")).unwrap_or_default();
    let clicks = flag(v, "clickable");
    let role = uiautomator::role_for_class(&class, clicks, !children.is_empty());
    let mut node = A11yNode::new(role);
    let (desc, shown) = (text(v, "content-desc"), text(v, "text"));
    // The same split the uiautomator reader makes, so both inputs read alike.
    if role == Role::TextField {
        node.label = desc;
        node.value = shown;
    } else {
        node.label = desc.or(shown);
    }
    node.identifier = text(v, "resource-id");
    node.bounds = bounds(v);
    if let Some(actions) = v.get("actions").and_then(Value::as_array) {
        node.actions = actions.iter().filter_map(|a| a.as_str().map(str::to_string)).collect();
    }
    for (on, action) in [(clicks, "click"), (flag(v, "scrollable"), "scroll")] {
        if on && !node.actions.iter().any(|a| a == action) {
            node.actions.push(action.into());
        }
    }
    // A CtrlProxy node carries no package: it belongs to its window's.
    if let Some(pkg) = v.get("windowId").and_then(Value::as_i64).and_then(|id| windows.get(&id)) {
        node.native.insert("package".into(), Value::String(pkg.clone()));
    }
    node.children = children;
    node
}

fn tree(json: &str) -> A11yNode {
    let capture: Value = serde_json::from_str(json).unwrap();
    let view = &capture["viewHierarchy"];
    let windows: HashMap<i64, String> = view["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| Some((w["id"].as_i64()?, w["packageName"].as_str()?.to_string())))
        .collect();
    let mut root = A11yNode::new(Role::Application);
    root.native.insert("package".into(), view["packageName"].clone());
    root.children = kids(&view["hierarchy"]).into_iter().map(|k| convert(k, &windows)).collect();
    finish(&mut root, false);
    root
}

fn dump(xml: &str) -> A11yNode {
    uiautomator::parse(xml).unwrap()
}

fn b(l: i32, t: i32, r: i32, bt: i32) -> Bounds {
    Bounds::from_corners(l, t, r, bt)
}

fn summary(root: &A11yNode) -> Vec<(String, Option<String>, Option<String>)> {
    notifications(root).into_iter().map(|c| (c.app_label, c.title, c.body)).collect()
}

fn row(app: &str, title: &str, body: &str) -> (String, Option<String>, Option<String>) {
    (app.into(), Some(title.into()), Some(body.into()))
}

// --- systemTrayWatch.test.ts: "Wear notification stream capture" ---

#[test]
fn a_dump_of_the_stream_is_wear_systemui_with_no_shade_hint() {
    let stream = dump(STREAM);
    assert!(is_wear_hierarchy(&stream));
    assert!(stream_root(&stream).is_some());
}

#[test]
fn a_card_lists_its_app_title_body_and_bounds() {
    let stream = dump(STREAM);
    let cards = notifications(&stream);
    let card = &cards[0];
    assert_eq!((card.app_label.as_str(), card.title.as_deref(), card.body.as_deref()), ("Shell", Some("Wear"), Some("-i")));
    assert_eq!(card.bounds, b(19, 92, 365, 260));
    assert_eq!(cards.len(), 1);
}

#[test]
fn a_card_is_found_by_title_and_body_or_by_app() {
    let stream = dump(STREAM);
    let cards = notifications(&stream);
    assert!(card_matches(&cards[0], None, Some("wear"), Some("-i")));
    assert!(card_matches(&cards[0], Some("Shell"), None, None));
    assert!(!card_matches(&cards[0], None, Some("missing"), None));
    assert!(!card_matches(&cards[0], Some("Phone"), None, None));
}

#[test]
fn a_tree_that_is_not_the_stream_has_no_cards() {
    for json in [ALERT_FULL, ALERT_SHY, REPLY_KEYBOARD] {
        let root = tree(json);
        assert!(stream_root(&root).is_none());
        assert!(notifications(&root).is_empty());
        assert_eq!(stream_scroll(&root), Scroll::Unknown);
        assert_eq!(clear_all(&root), None);
    }
}

#[test]
fn clear_all_is_the_streams_footer() {
    let stream = dump(STREAM);
    let target = clear_all(&stream).unwrap();
    assert!(target.height > 0 && target.y > 260, "{target:?}");
    assert!(clear_all(&dump(SINGLE_CARD)).is_some());
}

// --- systemTrayWatchCtrlProxy.test.ts: "Wear OS 7 CtrlProxy card capture" ---

#[test]
fn title_and_body_come_from_the_cards_text_lines() {
    assert_eq!(
        summary(&tree(TOP)),
        [row("Shell", "Bravo", "bravo"), row("Android System", "Connect to open Wi\u{2011}Fi network", "AndroidWifi")]
    );
}

#[test]
fn each_card_is_listed_once_with_its_own_bounds() {
    let scrolled = tree(SCROLLED);
    let cards = notifications(&scrolled);
    assert_eq!(cards.iter().map(|c| c.bounds.y).collect::<Vec<_>>(), [0, 107, 291]);
}

#[test]
fn an_expanded_cards_action_rows_stay_out_of_its_body() {
    let expanded = tree(EXPANDED);
    let cards = notifications(&expanded);
    assert_eq!(cards.len(), 1);
    assert_eq!((cards[0].title.as_deref(), cards[0].body.as_deref()), (Some("Fixture alert"), Some("Two actions follow")));
}

#[test]
fn the_stream_is_at_its_top_only_while_it_cannot_scroll_back() {
    assert_eq!(stream_scroll(&tree(TOP)), Scroll::Top);
    assert_eq!(stream_scroll(&tree(SCROLLED)), Scroll::Scrolled);
    assert_eq!(stream_scroll(&tree(ALERT_FULL)), Scroll::Unknown);
    // A dump lists no accessibility actions, so it can't say.
    assert_eq!(stream_scroll(&dump(THREE_TOP)), Scroll::Unknown);
}

#[test]
fn an_action_is_found_inside_the_expanded_card_while_the_stream_root_stays() {
    let expanded = tree(EXPANDED);
    assert!(has_expanded_card(&expanded));
    assert!(!has_expanded_card(&tree(TOP)));
    assert_eq!(expanded_target(&expanded, "Archive"), Some(b(43, 407, 411, 454)));
    assert_eq!(expanded_target(&expanded, "Nope"), None);
    // The card's header scrolled out of the capture; its actions are still found.
    let offscreen = tree(EXPANDED_HEADER_OFFSCREEN);
    assert_eq!(notifications(&offscreen).iter().map(|c| c.app_label.as_str()).collect::<Vec<_>>(), ["Shell"]);
    assert!(expanded_target(&offscreen, "Archive").is_some());
    let offscreen = tree(EXPANDED_OFFSCREEN);
    assert!(expanded_target(&offscreen, "Reply").is_some());
    assert_eq!(expanded_target(&offscreen, "Archive"), None);
    // A collapsed stream has no expanded card to search.
    assert_eq!(expanded_target(&tree(TOP), "Bravo"), None);
}

#[test]
fn a_cut_off_card_names_the_edge_that_cuts_it() {
    let page = tree(PAGE_1);
    let cards = notifications(&page);
    let edges: Vec<_> = cards.iter().map(|c| card_clip_edges(&page, c)).collect();
    assert!(edges.iter().any(|e| e.bottom), "{edges:?}");
    assert!(cards.iter().zip(&edges).all(|(c, e)| card_clipped(&page, c) == (e.top || e.bottom)));
    let whole = tree(WHOLE_A);
    assert!(notifications(&whole).iter().any(|c| !card_clipped(&whole, c)));
    let clipped = tree(CLIPPED_A);
    assert!(notifications(&clipped).iter().any(|c| card_clipped(&clipped, c)));
}

#[test]
fn a_reply_card_and_its_input() {
    let card = tree(REPLY_CARD);
    assert!(!notifications(&card).is_empty());
    assert!(!reply_input(&card));
    // The card's keyboard, voice and emoji choices come before any input field.
    assert!(!reply_input(&tree(REPLY_INPUT)));
    assert!(reply_input(&tree(REPLY_KEYBOARD)));
}

#[test]
fn committed_reply_text_keeps_its_whitespace_and_rejects_conflicting_copies() {
    assert_eq!(reply_text(&tree(REPLY_KEYBOARD)).as_deref(), Some(""));
    assert_eq!(reply_text(&tree(REPLY_TYPED)).as_deref(), Some("hi "));
    assert_eq!(reply_text(&tree(REPLY_CARD)), None);
    let mut conflicting = tree(REPLY_TYPED);
    set_reply_text(&mut conflicting, "  ", 0);
    assert_eq!(reply_text(&conflicting).as_deref(), Some("  "));
    let mut two = tree(REPLY_TYPED);
    let copy = {
        let mut field = fields(&two)[0].clone();
        field.value = Some("wrong ".into());
        field
    };
    two.children[0].children.push(copy);
    assert_eq!(reply_text(&two), None);
}

fn fields(root: &A11yNode) -> Vec<&A11yNode> {
    all_nodes(root).into_iter().filter(|n| id_is(n, "extract_edit_text")).collect()
}

fn set_reply_text(node: &mut A11yNode, to: &str, _depth: usize) {
    if id_is(node, "extract_edit_text") {
        node.value = Some(to.into());
    }
    for child in &mut node.children {
        set_reply_text(child, to, 0);
    }
}

// --- alerts ---

#[test]
fn a_full_alert_covers_the_watch_and_a_strip_is_shy() {
    let full = alert(&tree(ALERT_FULL)).unwrap();
    assert_eq!(full.kind, AlertKind::Full);
    assert!(full.app_label.is_some() && !full.texts.is_empty(), "{full:?}");
    assert!(!full.texts.iter().any(|t| t == "Now"));
    let shy = alert(&tree(ALERT_SHY)).unwrap();
    assert_eq!(shy, Alert { kind: AlertKind::Shy, app_label: None, texts: Vec::new() });
    assert_eq!(alert(&tree(TOP)), None);
    assert!(is_wear_hierarchy(&tree(ALERT_SHY)));
    assert!(!is_wear_hierarchy(&tree(REPLY_KEYBOARD)));
}

#[test]
fn the_stream_is_not_the_app_list() {
    assert!(!is_app_list(&tree(TOP)));
}

// --- systemTrayWatchDismiss.test.ts ---

#[test]
fn the_revealed_x_is_the_one_on_the_swiped_cards_row() {
    let revealed = dump(DISMISS_REVEALED);
    let card = &notifications(&revealed)[0];
    let x = revealed_dismiss(&revealed, card).unwrap();
    assert!(x.y < card.bounds.y + card.bounds.height && x.y + x.height > card.bounds.y);
    // Before the swipe there is no X.
    let single = dump(SINGLE_CARD);
    assert_eq!(revealed_dismiss(&single, &notifications(&single)[0]), None);
}

#[test]
fn another_cards_revealed_x_is_never_returned() {
    let revealed = dump(DISMISS_REVEALED);
    let mut elsewhere = notifications(&revealed)[0].clone();
    elsewhere.bounds = b(19, 330, 365, 380);
    assert_eq!(revealed_dismiss(&revealed, &elsewhere), None);
}

#[test]
fn a_card_cut_off_at_the_edge_is_told_from_one_in_full_view() {
    let stack = dump(THREE_TOP);
    let cards = notifications(&stack);
    let card = |title: &str| cards.iter().find(|c| c.title.as_deref() == Some(title)).unwrap_or_else(|| panic!("{title}"));
    // The top card is whole; the one under it runs past the screen's bottom edge.
    assert!(!card_clipped(&stack, card("Card Charlie")));
    let bravo = card("Card Bravo");
    assert!(card_clipped(&stack, bravo));
    assert_eq!(card_clip_edges(&stack, bravo), ClipEdges { top: false, bottom: true });
    let end = tree(END_B);
    assert!(!notifications(&end).is_empty());
}
