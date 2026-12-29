//! `ios_windows` over reads shaped as an iPad Air 11-inch (M4) on iOS 27.2 gave them (1640 x 2360,
//! two pixels a point): the app windows from (0, 0) at their own size, SpringBoard's switcher with a
//! card for each at its place on screen, and the menu bar naming the focused app.

use serde_json::{Value, json};

use super::super::ios_act::press_point;
use super::super::ios_ax::{AppOrder, Observation, Panel, ProcessError, Reply, Screen, WindowKind, parse};
use super::super::{A11yNode, Bounds, ios_wire};

const SCREEN: Screen = Screen { scale: 2.0, width_px: 1640, height_px: 2360 };
const SETTINGS: (i32, &str) = (10, "com.apple.Preferences");
const CLIP: (i32, &str) = (11, "dev.simee.clip");
const CALENDAR: (i32, &str) = (12, "com.apple.mobilecal");

fn el(class: &str, label: &str, frame: [f64; 4], children: Vec<Value>) -> Value {
    json!({"class": class, "type": if label.is_empty() { 3 } else { 9 }, "label": label, "frame": frame, "children": children})
}

/// An app of one window of `size` points, with `nodes` in it.
fn app((pid, bundle): (i32, &str), size: [f64; 2], nodes: Vec<Value>) -> Value {
    let window = |class: &str, nodes| json!({"class": class, "type": 2, "frame": [0, 0, size[0], size[1]], "children": nodes});
    json!({"pid": pid, "bundle": bundle, "role": "app", "tree": {"class": "App", "type": 1,
           "children": [window("UIWindow", nodes), window("UITextEffectsWindow", vec![])]}})
}

/// A window's card at `frame` points: `live` with its window controls, else a snapshot.
fn card(bundle: &str, label: &str, frame: [f64; 4], live: bool) -> Value {
    let [x, y, ..] = frame;
    let inside = || {
        let mut controls = el("WindowControlsView", "Window Controls", [x + 21.0, y + 21.0, 41.0, 22.0], vec![]);
        controls["identifier"] = json!(format!("window-controls:{bundle}"));
        let mut page = el("SBFluidSwitcherTouchPassThroughScrollView", "", [x, y - 243.0, frame[2], frame[3] * 1.5], vec![controls]);
        page["type"] = json!(46);
        el("_SBFActualClippingView", "", frame, vec![page])
    };
    let mut c = el("SBReusableSnapshotItemContainer", label, frame, if live { vec![inside()] } else { vec![] });
    c["identifier"] = json!(format!("card:{bundle}:sceneID:{bundle}-default"));
    c["type"] = json!(3);
    c
}

/// A read: SpringBoard's switcher with `cards` and a menu bar naming `menu`, then `apps`.
fn read(menu: &str, cards: Vec<Value>, apps: Vec<Value>) -> Observation {
    let window = |class: &str, kids| json!({"class": class, "type": 2, "frame": [0, 0, 820, 1180], "children": kids});
    let bar = el("SBMenuBarActivationView", "", [170.0, 0.0, 40.0, 32.0], vec![el("UILabel", menu, [170.0, 0.0, 27.0, 32.0], vec![])]);
    let sb = json!({"pid": 1, "bundle": "com.apple.springboard", "role": "springboard", "tree": {"class": "App", "type": 1,
        "children": [window("SBMainSwitcherWindow", cards), window("SBStatusBarWindow", if menu.is_empty() { vec![] } else { vec![bar] })]}});
    let mut processes = vec![sb];
    processes.extend(apps);
    let body = json!({"t": "observe", "v": 1, "ms": 1, "processes": processes}).to_string();
    match parse(body.as_bytes(), SCREEN).expect("read") {
        Reply::Observation(o) => o,
        other => panic!("{other:?}"),
    }
}

/// The floating windows of the recorded read: Settings behind (drawn 0.5% smaller), Clip in front.
fn settings() -> Value {
    let rows = vec![el("Row", "About", [16.0, 320.0, 354.0, 52.0], vec![]), el("Row", "Back", [10.0, 10.0, 44.0, 44.0], vec![])];
    app(SETTINGS, [386.0, 528.0], rows)
}

fn clip() -> Value {
    app(CLIP, [375.0, 486.0], vec![el("Button", "Plain", [0.0, 460.0, 375.0, 20.0], vec![])])
}

fn floating(menu: &str, front: (i32, &str)) -> Observation {
    let settings_front = front == SETTINGS;
    let s = if settings_front { [223.0, 261.0, 386.0, 528.0] } else { [224.5, 263.0, 383.0, 524.0] };
    let c = if settings_front { [389.5, 642.0, 372.0, 482.0] } else { [388.0, 640.0, 375.0, 486.0] };
    read(menu, vec![card(SETTINGS.1, "Settings", s, settings_front), card(CLIP.1, "Clip", c, !settings_front)], vec![settings(), clip()])
}

fn all(n: &A11yNode) -> Vec<&A11yNode> {
    std::iter::once(n).chain(n.children.iter().flat_map(all)).collect()
}

fn find<'a>(o: &'a Observation, label: &str) -> Option<(usize, &'a A11yNode)> {
    o.windows.iter().enumerate().find_map(|(i, w)| all(&w.root).into_iter().find(|n| n.label.as_deref() == Some(label)).map(|n| (i, n)))
}

fn front(o: &Observation) -> i32 {
    let f = o.focus.as_ref().expect("focus");
    assert_eq!(o.windows.iter().filter(|w| w.focused).count(), 1);
    o.windows[f.window].pid
}

fn app_pids(o: &Observation) -> Vec<i32> {
    let mut pids: Vec<i32> = o.windows.iter().filter(|w| w.kind == WindowKind::Application).map(|w| w.pid).collect();
    pids.dedup();
    pids
}

#[test]
fn a_floating_window_is_where_its_card_is() {
    let mut o = floating("Clip", CLIP);
    AppOrder::default().apply(&mut o, 0);
    let (i, plain) = find(&o, "Plain").expect("the front window's button");
    assert_eq!(o.windows[i].bounds, Some(Bounds { x: 776, y: 1280, width: 750, height: 972 }));
    assert_eq!(plain.bounds, Some(Bounds { x: 776, y: 2200, width: 750, height: 40 }));
    let (i, back) = find(&o, "Back").expect("the window behind");
    assert_eq!(o.windows[i].bounds, Some(Bounds { x: 449, y: 526, width: 766, height: 1048 }), "drawn smaller behind");
    assert_eq!(back.bounds, Some(Bounds { x: 469, y: 546, width: 87, height: 87 }));
    assert!(o.errors.is_empty());
}

#[test]
fn the_app_the_menu_bar_names_is_in_front_whatever_came_last() {
    let mut order = AppOrder::default();
    let mut o = floating("Clip", CLIP);
    order.apply(&mut o, 0);
    assert_eq!((app_pids(&o), front(&o)), (vec![11, 10], 11));
    // A tap on the window behind brings it forward: no app came or went.
    let mut o = floating("Settings", SETTINGS);
    order.apply(&mut o, 0);
    assert_eq!((app_pids(&o), front(&o)), (vec![10, 11], 10));
    // Hidden, the menu bar names no one: the window controls do.
    let mut o = floating("", CLIP);
    order.apply(&mut o, 0);
    assert_eq!((app_pids(&o), front(&o)), (vec![11, 10], 11));
}

#[test]
fn split_view_keeps_the_live_half_before_a_window_behind() {
    let cards = vec![
        card(SETTINGS.1, "Settings", [0.0, 0.0, 405.0, 1180.0], true),
        card(CALENDAR.1, "Calendar", [415.0, 0.0, 405.0, 1180.0], true),
        card(CLIP.1, "Clip", [393.5, 642.0, 372.0, 482.0], false),
    ];
    let half = |who, label| app(who, [405.0, 1180.0], vec![el("Row", label, [16.0, 100.0, 300.0, 40.0], vec![])]);
    let mut o = read("Settings", cards, vec![clip(), half(CALENDAR, "Continue"), half(SETTINGS, "General")]);
    AppOrder::default().apply(&mut o, 0);
    assert_eq!((app_pids(&o), front(&o)), (vec![10, 12, 11], 10));
    assert_eq!(find(&o, "Continue").expect("right half").1.bounds.expect("bounds").x, 830 + 32);
    assert_eq!(find(&o, "General").expect("left half").1.bounds.expect("bounds").x, 32);
}

/// Split View's menu bar is in the left half's card, whichever half is focused.
#[test]
fn the_menu_bar_in_a_card_names_the_other_half() {
    let mut left = card(CLIP.1, "Clip", [0.0, 0.0, 405.0, 1180.0], true);
    let bar =
        el("SBMenuBarActivationView", "", [251.0, 0.0, 75.0, 32.0], vec![el("UILabel", "Calendar", [251.0, 0.0, 62.0, 32.0], vec![])]);
    left["children"][0]["children"].as_array_mut().expect("children").push(bar);
    let cards = vec![left, card(CALENDAR.1, "Calendar", [415.0, 0.0, 405.0, 1180.0], true)];
    let mut o = read("", cards, vec![app(CLIP, [405.0, 1180.0], vec![]), app(CALENDAR, [405.0, 1180.0], vec![])]);
    AppOrder::default().apply(&mut o, 0);
    assert_eq!((app_pids(&o), front(&o)), (vec![12, 11], 12));
}

#[test]
fn what_the_focused_window_covers_is_left_out() {
    let mut o = floating("Clip", CLIP);
    AppOrder::default().apply(&mut o, 0);
    assert!(find(&o, "Back").is_some(), "the part that shows stays");
    assert!(find(&o, "About").is_some(), "its center is above Clip's window");
    // Clip over the whole of Settings: Settings has nothing on screen.
    let cards =
        vec![card(SETTINGS.1, "Settings", [224.5, 263.0, 383.0, 524.0], false), card(CLIP.1, "Clip", [200.0, 200.0, 500.0, 900.0], true)];
    let mut o = read("Clip", cards, vec![settings(), app(CLIP, [500.0, 900.0], vec![])]);
    AppOrder::default().apply(&mut o, 0);
    assert_eq!(app_pids(&o), [11]);
    // Settings' lower rows under Clip.
    let cards =
        vec![card(SETTINGS.1, "Settings", [224.5, 263.0, 383.0, 524.0], false), card(CLIP.1, "Clip", [223.0, 500.0, 375.0, 486.0], true)];
    let mut o = read("Clip", cards, vec![settings(), clip()]);
    AppOrder::default().apply(&mut o, 0);
    assert!(find(&o, "About").is_none() && find(&o, "Back").is_some());
}

#[test]
fn a_field_left_in_editing_behind_does_not_hold_the_focus() {
    let mut behind = settings();
    behind["tree"]["children"][0]["children"][1]["traits"] = json!(super::super::ios_ax::trait_bit::IS_EDITING);
    let cards =
        vec![card(SETTINGS.1, "Settings", [224.5, 263.0, 383.0, 524.0], false), card(CLIP.1, "Clip", [388.0, 640.0, 375.0, 486.0], true)];
    let mut o = read("Clip", cards, vec![behind, clip()]);
    AppOrder::default().apply(&mut o, 0);
    assert_eq!((front(&o), o.focus.expect("focus").key), (11, None));
}

#[test]
fn a_full_screen_app_and_an_apps_own_small_window_stay_as_read() {
    let cards = || vec![card(CLIP.1, "Clip", [0.0, 0.0, 820.0, 1180.0], true)];
    let mut full = app(CLIP, [820.0, 1180.0], vec![el("Button", "Plain", [0.0, 460.0, 375.0, 20.0], vec![])]);
    full["tree"]["children"][1]["frame"] = json!([700, 1000, 60, 60]);
    let mut o = read("Clip", cards(), vec![full]);
    let before: Vec<_> = o.windows.iter().map(|w| w.bounds).collect();
    AppOrder::default().apply(&mut o, 0);
    assert_eq!(o.windows.iter().map(|w| w.bounds).collect::<Vec<_>>(), before);
    // The same overlay in a floating app moves with the app's scene.
    let mut small = clip();
    small["tree"]["children"][1]["frame"] = json!([300, 400, 60, 60]);
    let mut o = read("Clip", vec![card(CLIP.1, "Clip", [388.0, 640.0, 375.0, 486.0], true)], vec![small]);
    AppOrder::default().apply(&mut o, 0);
    let boxes: Vec<_> = o.windows.iter().filter(|w| w.pid == 11).filter_map(|w| w.bounds).map(|b| (b.x, b.y)).collect();
    assert_eq!(boxes, [(776, 1280), (776 + 600, 1280 + 800)]);
}

#[test]
fn a_window_of_two_as_large_is_left_out_and_said() {
    let two = vec![card(CLIP.1, "Clip", [0.0, 0.0, 375.0, 486.0], false), card(CLIP.1, "Clip", [400.0, 0.0, 375.0, 486.0], true)];
    let mut o = read("Clip", two, vec![clip()]);
    AppOrder::default().apply(&mut o, 0);
    assert!(app_pids(&o).is_empty());
    assert_eq!(o.errors.iter().map(|e| (e.pid, e.error.contains("left out"))).collect::<Vec<_>>(), [(11, true)]);
}

/// Home with Settings floating, as an iPad Air 11-inch (M4) on iOS 27.2 gave it (#5929): the window parked
/// at the right edge as a smaller card of another shape, the app still answering, the menu bar naming it.
fn parked() -> Observation {
    read("Settings", vec![card(SETTINGS.1, "Settings", [778.0, 341.5, 279.0, 378.0], false)], vec![settings()])
}

#[test]
fn an_app_home_parked_at_the_edge_is_not_in_front() {
    let mut o = parked();
    AppOrder::default().apply(&mut o, 0);
    assert!(app_pids(&o).is_empty() && o.errors.is_empty(), "{:?}", o.errors);
    let front = o.focus.as_ref().map(|f| o.windows[f.window].bundle_id.as_deref());
    assert_eq!(front, Some(Some("com.apple.springboard")));
    assert!(find(&o, "Settings").is_some(), "its card is still there to tap");

    // Nor is one whose tree couldn't be read.
    let mut o = parked();
    o.windows.retain(|w| w.pid != SETTINGS.0);
    o.errors.push(ProcessError { pid: SETTINGS.0, bundle_id: Some(SETTINGS.1.into()), error: "AX 5".into() });
    AppOrder::default().apply(&mut o, 0);
    assert!(o.errors.is_empty());
}

#[test]
fn a_parked_app_leaves_the_one_that_floats_in_front() {
    let cards =
        vec![card(SETTINGS.1, "Settings", [778.0, 341.5, 279.0, 378.0], false), card(CLIP.1, "Clip", [388.0, 640.0, 375.0, 486.0], true)];
    let mut o = read("Clip", cards, vec![settings(), clip()]);
    AppOrder::default().apply(&mut o, 0);
    assert!(!app_pids(&o).contains(&SETTINGS.0) && app_pids(&o).contains(&CLIP.0));
    // Pushed mostly off the screen but live: it is still the one in front.
    let mut o = read("Clip", vec![card(CLIP.1, "Clip", [700.0, 640.0, 375.0, 486.0], true)], vec![clip()]);
    AppOrder::default().apply(&mut o, 0);
    assert!(app_pids(&o).contains(&CLIP.0));
    // One window parked, another of the app's on screen: the app stays.
    let two = vec![card(CLIP.1, "Clip", [778.0, 341.5, 279.0, 378.0], false), card(CLIP.1, "Clip", [388.0, 640.0, 375.0, 486.0], true)];
    let mut o = read("Clip", two, vec![clip()]);
    AppOrder::default().apply(&mut o, 0);
    assert!(app_pids(&o).contains(&CLIP.0));
}

/// Clip's two windows of one size, as Safari's came on an iPad Air 11-inch (M3), iOS 27.2: each with
/// its overlay window, and what the helper saw drawn on the cards at `front` and `back`.
fn twins(front: [f64; 4], back: [f64; 4], hits: Value) -> Observation {
    let cards = vec![named_card("back", back, false), named_card("front", front, true)];
    let window = |class: &str, context: u64, nodes: Vec<Value>| json!({"class": class, "type": 2, "window_context": context, "frame": [0, 0, 375, 486], "children": nodes});
    let button = |label: &str| vec![el("Button", label, [0.0, 460.0, 375.0, 20.0], vec![])];
    let windows = vec![
        window("UITextEffectsWindow", 71, vec![]),
        window("UIWindow", 22, button("Second")),
        window("UIWindow", 11, button("First")),
        window("UITextEffectsWindow", 72, vec![]),
    ];
    let clip = json!({"pid": CLIP.0, "bundle": CLIP.1, "role": "app", "tree": {"class": "App", "type": 1, "children": windows}});
    let mut o = read("Clip", cards, vec![clip]);
    o.card_hits = serde_json::from_value(hits).expect("hits");
    o
}

fn named_card(scene: &str, frame: [f64; 4], live: bool) -> Value {
    let mut c = card(CLIP.1, "Clip", frame, live);
    c["identifier"] = json!(card_id(scene));
    c
}

fn card_id(scene: &str) -> String {
    format!("card:{}:sceneID:{scene}", CLIP.1)
}

#[test]
fn two_windows_of_one_size_are_told_apart_by_what_shows_on_their_cards() {
    let (left, right) = ([20.0, 100.0, 372.0, 482.0], [410.0, 100.0, 375.0, 486.0]);
    let both = json!([{"cards": [card_id("back")], "context": 11}, {"cards": [card_id("front")], "context": 22}]);
    // One seen is enough: the other window has the card that is left.
    let one = json!([{"cards": [card_id("back")], "context": 11}, {"cards": [card_id("back")], "context": 990}]);
    for hits in [both, one] {
        let mut o = twins(right, left, hits);
        AppOrder::default().apply(&mut o, 0);
        let at = |o: &Observation, label: &str| find(o, label).and_then(|(_, n)| n.bounds).map(|b| (b.x, b.y));
        assert_eq!(at(&o, "Second"), Some((820, 1120)));
        assert_eq!(at(&o, "First"), Some((40, 1112)), "drawn smaller behind");
        assert!(o.errors.is_empty(), "the empty overlays have nothing to say: {:?}", o.errors);
        assert_eq!(o.focus.as_ref().map(|f| f.window), find(&o, "Second").map(|(i, _)| i), "the focused window is the front card's");
    }
}

#[test]
fn a_window_under_another_of_its_app_is_left_out() {
    // Behind and inside the front one, as a new window opens: no point is the back card's alone.
    let shared = json!([{"cards": [card_id("back"), card_id("front")], "context": 22}]);
    let mut o = twins([223.0, 290.0, 375.0, 486.0], [224.5, 292.0, 372.0, 482.0], shared);
    AppOrder::default().apply(&mut o, 0);
    assert_eq!(find(&o, "Second").and_then(|(_, n)| n.bounds).map(|b| (b.x, b.y)), Some((446, 1500)));
    assert!(find(&o, "First").is_none() && o.errors.is_empty(), "{:?}", o.errors);
}

#[test]
fn a_window_that_isnt_drawn_is_left_out_and_holds_no_focus() {
    let window = |context: Option<u64>, size: [f64; 2], label: &str| {
        let mut field = el("Field", label, [0.0, 40.0, 300.0, 40.0], vec![]);
        field["native_focus"] = json!(context.is_none());
        json!({"class": "UIWindow", "type": 2, "window_context": context, "frame": [0, 0, size[0], size[1]], "children": [field]})
    };
    let app = |windows: Vec<Value>| json!({"pid": CLIP.0, "bundle": CLIP.1, "role": "app", "tree": {"class": "App", "type": 1, "children": windows}});
    let windows = vec![window(None, [820.0, 1180.0], "Closed"), window(Some(22), [375.0, 486.0], "Shown")];
    let mut o = read("Clip", vec![card(CLIP.1, "Clip", [388.0, 640.0, 375.0, 486.0], true)], vec![app(windows.clone())]);
    AppOrder::default().apply(&mut o, 0);
    assert!(find(&o, "Closed").is_none());
    let (i, shown) = find(&o, "Shown").expect("the window on screen");
    assert_eq!((shown.bounds.map(|b| (b.x, b.y)), o.focus.as_ref().map(|f| f.window)), (Some((776, 1360)), Some(i)));
    // The same with no switcher in the read (an iPhone): the focus still names a window that is there.
    let mut o = read("", vec![], vec![app(windows)]);
    AppOrder::default().apply(&mut o, 0);
    let shown = find(&o, "Shown").map(|(i, _)| i);
    assert!(find(&o, "Closed").is_none() && shown.is_some() && o.focus.as_ref().map(|f| f.window) == shown);
    // A helper that names no context leaves every window.
    let mut o = read("", vec![], vec![app(vec![window(None, [820.0, 1180.0], "One"), window(None, [820.0, 1180.0], "Two")])]);
    AppOrder::default().apply(&mut o, 0);
    assert!(find(&o, "One").is_some() && find(&o, "Two").is_some());
}

#[test]
fn a_full_screen_window_and_a_floating_one_of_an_app_are_both_placed() {
    let cards = vec![named_card("full", [0.0, 0.0, 820.0, 1180.0], false), named_card("small", [388.0, 640.0, 375.0, 486.0], true)];
    let window = |context: u64, size: [f64; 2], label: &str| {
        json!({"class": "UIWindow", "type": 2, "window_context": context, "frame": [0, 0, size[0], size[1]],
               "children": [el("Button", label, [0.0, 40.0, 300.0, 40.0], vec![])]})
    };
    let windows = vec![window(1, [820.0, 1180.0], "Under"), window(2, [375.0, 486.0], "Over")];
    let clip = json!({"pid": CLIP.0, "bundle": CLIP.1, "role": "app", "tree": {"class": "App", "type": 1, "children": windows}});
    let mut o = read("Clip", cards, vec![clip]);
    AppOrder::default().apply(&mut o, 0);
    let at = |label: &str| find(&o, label).and_then(|(_, n)| n.bounds).map(|b| (b.x, b.y));
    assert_eq!((at("Under"), at("Over")), (Some((0, 80)), Some((776, 1360))));
    assert_eq!(o.focus.as_ref().map(|f| f.window), find(&o, "Over").map(|(i, _)| i));
}

/// SpringBoard's frame around the app's window isn't over the app; its window controls are, and so
/// is another app's window.
#[test]
fn a_press_in_a_floating_window_lands_in_it() {
    let mut o = floating("Clip", CLIP);
    AppOrder::default().apply(&mut o, 0);
    let id = |i: usize| ios_wire::window_ids(&o).into_iter().find(|w| w.0 == i).expect("id").1;
    let (i, plain) = find(&o, "Plain").expect("node");
    assert_eq!(press_point(&o, id(i), plain, SCREEN, 0).expect("a point"), (776 + 375, 2220));
    let (i, controls) = o
        .windows
        .iter()
        .enumerate()
        .find_map(|(i, w)| all(&w.root).into_iter().find(|n| n.label.as_deref() == Some("Window Controls")).map(|n| (i, n)))
        .expect("the window controls");
    assert!(press_point(&o, id(i), controls, SCREEN, 0).is_ok(), "the app's window is under its controls");
    // A live window behind (Split View's half) covers nothing of the window over it, nor do its controls.
    let cards =
        vec![card(CALENDAR.1, "Calendar", [380.0, 620.0, 405.0, 540.0], true), card(CLIP.1, "Clip", [388.0, 640.0, 375.0, 486.0], true)];
    let nodes = vec![el("Button", "Corner", [14.0, 2.0, 41.0, 22.0], vec![])];
    let mut o = read("Clip", cards, vec![app(CALENDAR, [405.0, 540.0], vec![]), app(CLIP, [375.0, 486.0], nodes)]);
    AppOrder::default().apply(&mut o, 0);
    let (i, corner) = find(&o, "Corner").expect("node");
    let window = ios_wire::window_ids(&o).into_iter().find(|w| w.0 == i).expect("id").1;
    assert_eq!(press_point(&o, window, corner, SCREEN, 0).map_err(|b| b.reason()), Ok((845, 1306)));
    // Under the controls, the app's own node takes no press.
    let covered = vec![el("Button", "Corner", [21.0, 21.0, 41.0, 22.0], vec![])];
    let cards = vec![card(CLIP.1, "Clip", [388.0, 640.0, 375.0, 486.0], true)];
    let mut o = read("Clip", cards, vec![app(CLIP, [375.0, 486.0], covered)]);
    AppOrder::default().apply(&mut o, 0);
    let (i, corner) = find(&o, "Corner").expect("node");
    let window = ios_wire::window_ids(&o).into_iter().find(|w| w.0 == i).expect("id").1;
    assert!(press_point(&o, window, corner, SCREEN, 0).expect_err("covered").reason().contains("Window Controls"));
}

/// #4746: iPadOS gives a touch within about 5 points of the front window to that window, so a small
/// node beside it is pressed on its far side, and one with no such side isn't pressed.
#[test]
fn a_press_beside_the_front_window_keeps_clear_of_its_edge() {
    // Clip's window starts at 388 points; Settings' space is drawn from 224.5 at 383/386.
    let beside = |width: f64| {
        let x = (388.0 - 224.5) * 386.0 / 383.0 - width;
        let behind = app(SETTINGS, [386.0, 528.0], vec![el("Button", "Info", [x, 450.0, width, 16.0], vec![])]);
        let cards = vec![
            card(SETTINGS.1, "Settings", [224.5, 263.0, 383.0, 524.0], false),
            card(CLIP.1, "Clip", [388.0, 640.0, 375.0, 486.0], true),
        ];
        let mut o = read("Clip", cards, vec![behind, clip()]);
        AppOrder::default().apply(&mut o, 0);
        let (i, info) = find(&o, "Info").expect("node");
        let id = ios_wire::window_ids(&o).into_iter().find(|w| w.0 == i).expect("id").1;
        press_point(&o, id, info, SCREEN, 0).map(|p| 776 - p.0).map_err(|b| b.reason())
    };
    let clear = beside(14.0).expect("its far side");
    assert!((17..28).contains(&clear), "{clear} px from the front window");
    let center = beside(60.0).expect("a wider one");
    assert!((58..=61).contains(&center), "its center, not {center} px from the front window");
    assert!(beside(7.0).expect_err("all of it is within the edge").contains("`Plain`"));
}

/// Turned to landscape (the interface `rotation` 1), the recorded read: SpringBoard's card for Clip
/// at (388, 768) 1092 x 826 of the portrait screen, Clip's own window 826 x 1092 the other way around.
#[test]
fn a_turned_ipads_cards_are_turned_with_it() {
    let clip = app(CLIP, [413.0, 546.0], vec![el("Button", "Plain", [0.0, 500.0, 413.0, 20.0], vec![])]);
    let clip = || clip.clone();
    let cards = |x, y| vec![card(CLIP.1, "Clip", [x, y, 546.0, 413.0], true)];
    let mut o = read("Clip", cards(194.0, 384.0), vec![clip()]);
    AppOrder::default().apply(&mut o, 1);
    let (i, plain) = find(&o, "Plain").expect("Clip's button");
    // The screenshot showed the window from (768, 160).
    assert_eq!(o.windows[i].bounds, Some(Bounds { x: 768, y: 160, width: 826, height: 1092 }));
    assert_eq!(plain.bounds, Some(Bounds { x: 768, y: 1160, width: 826, height: 40 }));
    let springboard = o.windows.iter().find(|w| w.pid == 1).and_then(|w| w.bounds);
    assert_eq!(springboard, Some(Bounds { x: 0, y: 0, width: 2360, height: 1640 }));
    let mut o = read("Clip", cards(80.0, 383.0), vec![clip()]);
    AppOrder::default().apply(&mut o, 3);
    assert_eq!(
        o.windows[find(&o, "Plain").expect("node").0].bounds,
        Some(Bounds { x: 2360 - 766 - 826, y: 160, width: 826, height: 1092 })
    );
    // A full-screen app in landscape is larger than SpringBoard's portrait windows one way only.
    let wide = app(CLIP, [1180.0, 820.0], vec![el("Button", "Plain", [0.0, 500.0, 413.0, 20.0], vec![])]);
    let mut o = read("Clip", vec![card(CLIP.1, "Clip", [0.0, 0.0, 820.0, 1180.0], true)], vec![wide]);
    AppOrder::default().apply(&mut o, 1);
    assert_eq!(find(&o, "Plain").expect("node").1.bounds, Some(Bounds { x: 0, y: 1000, width: 826, height: 40 }));
    assert!(o.errors.is_empty());
}

/// The home screen on the same iPad: an icon at each turn, and a widget, which its own process draws
/// upright (`remote_offset`) and which moves with the corner of the view that hosts it.
#[test]
fn springboards_elements_turn_and_a_widgets_content_moves() {
    let home = || {
        let mut host =
            el("AXRemoteElement", "", [424.0, 822.5, 300.0, 300.0], vec![el("Row", "Top Stories", [15.0, 0.0, 270.0, 30.0], vec![])]);
        host["remote"] = json!(true);
        host["remote_frame"] = json!([0, 0, 300, 300]);
        host["pid"] = json!(99);
        let icon = el("SBIconView", "Contacts", [650.5, 143.5, 95.5, 72.5], vec![]);
        read("", vec![icon, host], vec![])
    };
    let mut o = home();
    AppOrder::default().apply(&mut o, 1);
    assert_eq!(find(&o, "Contacts").expect("icon").1.bounds, Some(Bounds { x: 287, y: 148, width: 145, height: 191 }));
    let mut o = home();
    AppOrder::default().apply(&mut o, 2);
    assert_eq!(find(&o, "Contacts").expect("icon").1.bounds, Some(Bounds { x: 148, y: 1928, width: 191, height: 145 }));
    // The widget's first row stays its first: 30 pixels in from its corner, at (192, 115) now.
    assert_eq!(find(&o, "Top Stories").expect("row").1.bounds, Some(Bounds { x: 222, y: 115, width: 540, height: 60 }));
    let mut o = home();
    let before = find(&o, "Contacts").expect("icon").1.bounds;
    AppOrder::default().apply(&mut o, 0);
    assert_eq!(find(&o, "Contacts").expect("icon").1.bounds, before);
}

const INNER: [f64; 2] = [669.0, 951.0];
const OUTER: [f64; 2] = [466.0, 678.0];

/// An iPhone Duo in the sizes issue #5917 and the read of #2998 give, not a recorded read:
/// SpringBoard's switcher on each screen, in that screen's stored space, `last` the one it gives
/// last, both with the cards `cards` makes for its size; then an app of `windows`, each its class and
/// frame in points and a row labeled by its number.
fn duo(last: [f64; 2], cards: &dyn Fn([f64; 2]) -> Vec<Value>, windows: &[(&str, [f64; 4])]) -> Observation {
    let first = if last == INNER { OUTER } else { INNER };
    let switcher = |s: [f64; 2]| json!({"class": "SBMainSwitcherWindow", "type": 2, "frame": [0, 0, s[0], s[1]], "children": cards(s)});
    let sb = json!({"pid": 1, "bundle": "com.apple.springboard", "role": "springboard",
                    "tree": {"class": "App", "type": 1, "children": [switcher(first), switcher(last)]}});
    let own: Vec<Value> = windows
        .iter()
        .enumerate()
        .map(|(i, (class, f))| {
            let row = el("Row", &format!("row {i}"), [f[0] + 16.0, f[1] + 20.0, 200.0, 52.0], vec![]);
            json!({"class": class, "type": 2, "frame": f, "children": [row]})
        })
        .collect();
    let app = json!({"pid": SETTINGS.0, "bundle": SETTINGS.1, "role": "app", "tree": {"class": "App", "type": 1, "children": own}});
    let body = json!({"t": "observe", "v": 1, "ms": 1, "processes": [sb, app]}).to_string();
    match parse(body.as_bytes(), Screen { scale: 3.0, width_px: 1398, height_px: 2034 }).expect("read") {
        Reply::Observation(o) => o,
        other => panic!("{other:?}"),
    }
}

/// One card as large as its screen: an app that fills it.
fn full(s: [f64; 2]) -> Vec<Value> {
    vec![card(SETTINGS.1, "Settings", [0.0, 0.0, s[0], s[1]], false)]
}

/// Two windows of one app side by side on the upright inner screen, the left one `left` points wide:
/// their cards in the space of the panel as stored, a quarter turn from upright.
fn beside(left: f64) -> impl Fn([f64; 2]) -> Vec<Value> {
    move |s| {
        if s == OUTER {
            return Vec::new();
        }
        let mut cards = vec![
            card(SETTINGS.1, "Settings", [0.0, s[1] - left, s[0], left], false),
            card(SETTINGS.1, "Settings", [0.0, 0.0, s[0], s[1] - left], false),
        ];
        for (i, c) in cards.iter_mut().enumerate() {
            c["identifier"] = json!(format!("card:{}:sceneID:{i}", SETTINGS.1));
        }
        cards
    }
}

fn inner(turn: u8) -> Option<Panel> {
    Some(Panel { raw: (2007, 2853), scale: 3.0, turn })
}

/// The app's windows after the read is arranged, as (bounds, its row's bounds).
fn app_windows(o: &Observation) -> Vec<(Bounds, Bounds)> {
    let row = |w| all(w).into_iter().find(|n| n.label.is_some()).and_then(|n| n.bounds).expect("a row");
    o.windows.iter().filter(|w| w.pid == SETTINGS.0).map(|w| (w.bounds.expect("bounds"), row(&w.root))).collect()
}

fn px(x: i32, y: i32, width: i32, height: i32) -> Bounds {
    Bounds { x, y, width, height }
}

#[test]
fn the_front_app_of_a_duo_stays_where_it_is_in_each_posture_and_orientation() {
    // Unfolded, turned either way (the app upright, 951 x 669) or as the panel is stored.
    let unfolded = [(1, [951.0, 669.0]), (3, [951.0, 669.0]), (0, INNER), (2, INNER)].map(|(turn, s)| (turn, inner(turn), s));
    // Folded: portrait, and turned (its app upright, SpringBoard's windows not).
    let folded = [(0, None, OUTER), (1, None, [678.0, 466.0]), (3, None, [678.0, 466.0])];
    for (rotation, panel, [w, h]) in unfolded.into_iter().chain(folded) {
        for last in [INNER, OUTER] {
            let mut o = duo(last, &full, &[("UIWindow", [0.0, 0.0, w, h])]);
            AppOrder::default().apply_on(&mut o, rotation, panel);
            let at = format!("rotation {rotation}, {panel:?}, {last:?} last");
            assert!(o.errors.is_empty(), "{at}: {:?}", o.errors);
            let whole = px(0, 0, (w * 3.0) as i32, (h * 3.0) as i32);
            assert_eq!(app_windows(&o), [(whole, px(48, 60, 600, 156))], "{at}");
            assert!(o.focus.is_some(), "{at}: the app has the focus");
        }
    }
}

#[test]
fn a_sheet_over_the_front_app_of_an_unfolded_duo_stays_where_it_is() {
    let windows = [("UIWindow", [0.0, 0.0, 951.0, 669.0]), ("SheetWindow", [200.0, 100.0, 540.0, 500.0])];
    let mut o = duo(OUTER, &full, &windows);
    AppOrder::default().apply_on(&mut o, 1, inner(1));
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let expected = [(px(0, 0, 2853, 2007), px(48, 60, 600, 156)), (px(600, 300, 1620, 1500), px(648, 360, 600, 156))];
    assert_eq!(app_windows(&o), expected);
}

#[test]
fn two_windows_side_by_side_on_an_unfolded_duo_go_to_their_cards_or_are_left_out() {
    let windows = |left: f64| [("UIWindow", [0.0, 0.0, left, 669.0]), ("UIWindow", [0.0, 0.0, 951.0 - left, 669.0])];
    let mut o = duo(OUTER, &beside(300.0), &windows(300.0));
    AppOrder::default().apply_on(&mut o, 1, inner(1));
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let expected = [(px(0, 0, 900, 2007), px(48, 60, 600, 156)), (px(900, 0, 1953, 2007), px(948, 60, 600, 156))];
    assert_eq!(app_windows(&o), expected);

    // Of one size, with nothing else to tell them apart: neither is guessed.
    let mut o = duo(OUTER, &beside(475.5), &windows(475.5));
    AppOrder::default().apply_on(&mut o, 1, inner(1));
    assert_eq!(app_windows(&o), []);
    assert!(o.errors.iter().any(|e| e.pid == SETTINGS.0 && e.error.contains("left out")), "{:?}", o.errors);
}

/// Notification Center left open on the outer screen covered the app on the unfolded iPhone Duo's
/// inner one, and had the focus (iOS 27.2, #3055).
#[test]
fn a_cover_left_open_on_the_duos_dark_screen_does_not_cover_the_app() {
    let read = |size: (i32, i32)| {
        let mut o = duo(INNER, &full, &[("UIWindow", [0.0, 0.0, 951.0, 669.0])]);
        let springboard = |w: &&super::super::ios_ax::Window| w.kind == WindowKind::System;
        let mut center = o.windows.iter().find(springboard).expect("SpringBoard's").clone();
        center.class = Some("SBCoverSheetWindow".into());
        center.root.identifier = Some("combined-list-view".into());
        center.bounds = Some(px(0, 0, size.0, size.1));
        o.windows.insert(0, center);
        AppOrder::default().apply_on(&mut o, 1, inner(1));
        let covers = o.windows.iter().filter(|w| w.class.as_deref() == Some("SBCoverSheetWindow")).count();
        let focused = o.focus.as_ref().map(|f| o.windows[f.window].kind);
        (o.windows.len(), covers, focused)
    };
    assert_eq!(read((1398, 2034)), (3, 0, Some(WindowKind::Application)));
    let (windows, covers, _) = read((2853, 2007));
    assert_eq!((windows, covers), (4, 1), "one on the screen in use stays");
}
