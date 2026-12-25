//! AutoMobile's cases for `detectContentHiddenRegions` (`ViewHierarchyExtractorContentDetectionTest.kt`)
//! and its server's clip (`clipContentHiddenRegions.test.ts`), over simee's frames, then the frame,
//! its diffs, its views and its scope.

use super::*;
use crate::observe_view::{DisplaySel, ViewKey, automobile, on_display, view_frame, view_of};
use crate::wire::{Derived, Frame, ObserveFrame, derive_into, window_hash};

/// Corners: left, top, right, bottom, as AutoMobile's tests write them.
type Corners = (i32, i32, i32, i32);

const HOST: &str = "androidx.compose.ui.platform.ComposeView";
const VIEW: &str = "android.view.View";

fn rect(b: Corners) -> Bounds {
    Bounds::from_corners(b.0, b.1, b.2, b.3)
}

/// A node as the reader sends it, keyed by its class and box, with `native`'s members added.
fn node(class: &str, b: Corners, native: Value, children: Vec<Value>) -> Value {
    let mut fields = json!({"class": class, "flags": ["enabled", "visible_to_user"]});
    if let (Some(fields), Value::Object(more)) = (fields.as_object_mut(), native) {
        fields.extend(more);
    }
    json!({"key": format!("{class}{b:?}"), "role": "group", "label": null, "bounds": rect(b), "actions": ["accessibility_focus"],
           "native": fields, "children": children})
}

fn text(b: Corners, text: &str) -> Value {
    node(VIEW, b, json!({"text": text}), vec![])
}

fn window(id: i64, display: i64, b: Corners, root: Value) -> Value {
    let mut w = json!({"id": id, "kind": "app", "app": "com.example", "bounds": rect(b), "display": display, "layer": id,
                       "active": id == 1, "focused": id == 1, "pip": false, "root": root});
    w["hash"] = json!(window_hash(&w));
    w
}

fn frame(displays: &[(i64, i32, i32)], windows: Vec<Value>) -> Value {
    let displays: Vec<Value> = displays
        .iter()
        .map(|(id, width, height)| json!({"id": id, "width": width, "height": height, "scale": 1.0, "rotation": 0}))
        .collect();
    json!({"wire": 1, "frame": "observe", "platform": "android", "device": "d", "epoch": "e", "seq": 1, "captured_ns": 1,
           "device_uptime_ms": 1, "source": "uiautomation", "read_ms": 1, "displays": displays, "focus": null, "windows": windows})
}

/// The regions of one window as big as its display, as `(corners, percent)`.
fn regions(root: Value, width: i32, height: i32) -> Vec<(Bounds, i64)> {
    boxes(&of_frame(&frame(&[(0, width, height)], vec![window(1, 0, (0, 0, width, height), root)])))
}

fn boxes(regions: &[HiddenRegion]) -> Vec<(Bounds, i64)> {
    regions.iter().map(|r| (r.bounds, r.area_percent)).collect()
}

/// AutoMobile's page: a node of `native` and `children` over most of a 1440x3000 Compose screen.
fn page(native: Value, children: Vec<Value>) -> Value {
    node(HOST, (0, 0, 1440, 3000), json!({}), vec![node(VIEW, PAGE, native, children)])
}

const PAGE: Corners = (0, 368, 1440, 2752);

// ---- AutoMobile's cases -----------------------------------------------------------------------

#[test]
fn a_large_silent_node_of_a_compose_screen_with_little_under_it_is_a_region() {
    let toolbar = || node(VIEW, (0, 290, 1440, 458), json!({"resource-id": "com.slack:id/top_bar"}), vec![]);
    let found = of_frame(&frame(&[(0, 1440, 3000)], vec![window(1, 0, (0, 0, 1440, 3000), page(json!({}), vec![toolbar()]))]));
    let want = HiddenRegion { window: 1, bounds: rect(PAGE), reason: "compose-interop-no-hide-descendants".into(), area_percent: 79 };
    assert_eq!(found, [want]);
    let few = [text((32, 500, 400, 560), "general"), node(VIEW, (32, 500, 112, 580), json!({"desc": "Open navigation drawer"}), vec![])];
    for child in few {
        assert_eq!(regions(page(json!({}), vec![child.clone()]), 1440, 3000), [(rect(PAGE), 79)], "{child}");
    }
    assert_eq!(regions(page(json!({}), vec![]), 1440, 3000), [(rect(PAGE), 79)], "an empty leaf, which AutoMobile drops from API 30");
}

#[test]
fn a_node_that_shows_says_or_does_something_is_not_a_region() {
    let content = text((0, 368, 1440, 1200), "Visible conversation content");
    let quiet = [
        ("a third of it is under a text", page(json!({}), vec![content])),
        ("text", page(json!({"text": "Conversation list"}), vec![])),
        ("a description", page(json!({"desc": "Conversation list"}), vec![])),
        ("clickable", page(json!({"flags": ["clickable"]}), vec![])),
        ("scrollable", page(json!({"flags": ["scrollable"]}), vec![])),
        ("long-clickable", page(json!({"flags": ["long_clickable"]}), vec![])),
        ("not in Compose", node("android.widget.FrameLayout", (0, 0, 1440, 3000), json!({}), vec![node(VIEW, PAGE, json!({}), vec![])])),
    ];
    for (why, root) in quiet {
        assert_eq!(regions(root, 1440, 3000), [], "{why}");
    }
    for action in ["click", "long_click", "scroll_forward", "scroll_backward"] {
        let mut root = page(json!({}), vec![]);
        root["children"][0]["actions"] = json!([action]);
        assert_eq!(regions(root, 1440, 3000), [], "{action}");
    }
    assert_eq!(regions(page(json!({"text": "  "}), vec![]), 1440, 3000).len(), 1, "a blank text says nothing");
}

#[test]
fn one_box_in_two_windows_is_one_region() {
    let screen = |b: Corners| node(HOST, (0, 0, 1440, 3000), json!({}), vec![node(VIEW, b, json!({}), vec![])]);
    let (first, second) = ((0, 368, 1440, 1400), (0, 1500, 1440, 2752));
    let windows = [first, first, second].iter().zip(1..).map(|(b, id)| window(id, 0, (0, 0, 1440, 3000), screen(*b))).collect();
    let found = of_frame(&frame(&[(0, 1440, 3000)], windows));
    assert_eq!(found.iter().map(|r| (r.window, r.bounds)).collect::<Vec<_>>(), [(1, rect(first)), (3, rect(second))]);
}

/// The Contacts capture of AutoMobile's #3183 (a `ComposeView` in Views, 1080x2424): the Compose
/// child is larger than its host and runs over the navigation bar and off the screen.
fn contacts() -> Value {
    let flagged = node(VIEW, (0, 478, 1080, 2486), json!({}), vec![text((317, 1440, 763, 1524), "No contacts yet")]);
    let id = json!({"resource-id": "com.google.android.contacts:id/contact_list_compose_view"});
    let host = node(HOST, (0, 478, 1080, 2150), id, vec![flagged]);
    let bar = node("android.widget.FrameLayout", (0, 2150, 1080, 2424), json!({}), vec![text((235, 2182, 403, 2361), "Contacts")]);
    node("android.widget.FrameLayout", (0, 0, 1080, 2424), json!({}), vec![host, bar])
}

#[test]
fn a_region_is_clipped_to_its_compose_host_and_the_screen() {
    assert_eq!(regions(contacts(), 1080, 2424), [(rect((0, 478, 1080, 2150)), 68)]);
    // The host is the one the node is in, not a smaller one inside it at the same corner.
    let nested = node(HOST, (0, 0, 1000, 200), json!({}), vec![]);
    let outer = node(HOST, (0, 0, 1000, 2000), json!({}), vec![node(VIEW, (0, 0, 1000, 1600), json!({}), vec![nested])]);
    assert_eq!(regions(outer, 1000, 2000), [(rect((0, 0, 1000, 1600)), 80)]);
}

/// The Pointer Probe capture of #3183: an `AndroidView` whose view describes itself, under an empty log.
#[test]
fn an_android_view_that_describes_itself_is_not_a_region_and_an_empty_log_is() {
    let surface = node(VIEW, (42, 1899, 1038, 2319), json!({"desc": "Pointer probe surface"}), vec![]);
    let holder = node("androidx.compose.ui.viewinterop.ViewFactoryHolder", (42, 1899, 1038, 2319), json!({}), vec![surface]);
    let log = node(VIEW, (42, 732, 1038, 1867), json!({"resource-id": "pointer_probe_log"}), vec![]);
    let content = node(VIEW, (42, 352, 1038, 2319), json!({"resource-id": "pointer_probe_content"}), vec![log, holder]);
    let root = node(HOST, (0, 0, 1080, 2424), json!({}), vec![node(VIEW, (0, 0, 1080, 2424), json!({}), vec![content])]);
    assert_eq!(regions(root, 1080, 2424), [(rect((42, 732, 1038, 1867)), 43)]);
}

#[test]
fn a_quarter_of_the_screen_or_less_is_no_region() {
    let host = |bottom: i32| node(HOST, (0, 0, 1000, bottom), json!({}), vec![node(VIEW, (0, 0, 1000, 1500), json!({}), vec![])]);
    assert_eq!(regions(host(500), 1000, 2000), [], "its host leaves it at the floor");
    assert_eq!(regions(host(501), 1000, 2000), [(rect((0, 0, 1000, 501)), 25)]);
}

#[test]
fn a_region_is_clipped_to_its_own_window() {
    let root = || node(HOST, (0, 0, 1000, 2000), json!({}), vec![node(VIEW, (-50, 0, 1100, 2400), json!({}), vec![])]);
    let at = |b: Corners| boxes(&of_frame(&frame(&[(0, 1000, 2000)], vec![window(1, 0, b, root())])));
    assert_eq!(at((0, 100, 1000, 1800)), [(rect((0, 100, 1000, 1800)), 85)]);
    assert_eq!(at((0, 0, 1000, 600)), [(rect((0, 0, 1000, 600)), 30)], "the upper half of a split screen");
    assert_eq!(at((0, 0, 1000, 400)), [], "too little of it is in the window");
    assert_eq!(at((0, 0, 0, 0)), [(rect((0, 0, 1000, 2000)), 100)], "a window with no box clips nothing");
}

// ---- What simee reads besides -----------------------------------------------------------------

#[test]
fn the_share_is_of_the_windows_own_display() {
    let app = |b: Corners| node(HOST, b, json!({}), vec![node(VIEW, b, json!({}), vec![])]);
    let (large, small) = ((0, 0, 1000, 2000), (0, 0, 400, 400));
    let f =
        |display| frame(&[(0, 1000, 2000), (2, 400, 400)], vec![window(1, 0, large, app(large)), window(5, display, small, app(small))]);
    let found: Vec<_> = of_frame(&f(2)).iter().map(|r| (r.window, r.area_percent)).collect();
    assert_eq!(found, [(1, 100), (5, 100)]);
    assert_eq!(of_frame(&f(0)).len(), 1, "on the large display it is 8%");
    assert_eq!(of_frame(&f(9)).len(), 1, "a display the frame doesn't size");
}

#[test]
fn children_that_say_nothing_cover_nothing() {
    let leaf = |native: Value| node(VIEW, (0, 400, 1440, 1100), native, vec![]);
    let wrapped = |native: Value| node(VIEW, (0, 400, 1440, 1100), json!({}), vec![leaf(native)]);
    let named = || json!({"resource-id": "list"});
    assert_eq!(regions(page(json!({}), vec![leaf(json!({}))]), 1440, 3000), [(rect(PAGE), 79)], "an empty leaf");
    assert_eq!(regions(page(json!({}), vec![wrapped(json!({}))]), 1440, 3000), [(rect(PAGE), 79)], "a wrapper of one");
    assert_eq!(regions(page(json!({}), vec![leaf(named())]), 1440, 3000), []);
    assert_eq!(regions(page(json!({}), vec![wrapped(named())]), 1440, 3000), [], "a wrapper of something named");
    let off = node(VIEW, (0, 3100, 1440, 4000), named(), vec![]);
    assert_eq!(regions(page(json!({}), vec![off]), 1440, 3000).len(), 1, "off the screen");
}

// ---- On the frame -----------------------------------------------------------------------------

fn contacts_frame(seq: u64) -> Value {
    let mut f = frame(&[(0, 1080, 2424)], vec![window(1, 0, (0, 0, 1080, 2424), contacts())]);
    f["seq"] = json!(seq);
    f
}

/// Contacts with its list read: a text over the whole host.
fn listed_frame(seq: u64) -> Value {
    let mut f = contacts_frame(seq);
    let w = &mut f["windows"][0];
    w["root"]["children"][0]["children"][0]["children"][0] = text((0, 478, 1080, 2150), "Ada");
    w["hash"] = json!(window_hash(w));
    f
}

const SAID: &str = r#"[{"window": 1, "bounds": {"x": 0, "y": 478, "width": 1080, "height": 1672},
    "reason": "compose-interop-no-hide-descendants", "area_percent": 68}]"#;

fn said() -> Value {
    serde_json::from_str(SAID).expect("json")
}

#[test]
fn the_frame_says_its_regions_and_leaves_the_member_out_when_there_is_none() {
    let mut f = contacts_frame(1);
    derive_into(&mut f).expect("derived");
    assert_eq!(f["hidden_regions"], said());
    assert_eq!(json!(ObserveFrame::from_value(&f).expect("typed").hidden_regions), said());
    let mut listed = listed_frame(1);
    derive_into(&mut listed).expect("derived");
    assert!(listed.get("hidden_regions").is_none(), "{listed}");
    for line in include_str!("../testdata/a11y-observe-android-api36.jsonl").lines() {
        let mut real: Value = serde_json::from_str(line).expect("json");
        derive_into(&mut real).expect("derived");
        assert!(real.get("hidden_regions").is_none(), "Chrome and Settings, which aren't Compose");
    }
    let mut ios = contacts_frame(1);
    ios["platform"] = json!("ios");
    derive_into(&mut ios).expect("derived");
    assert!(ios.get("hidden_regions").is_none());
}

/// AutoMobile's playground on API 35, its app window only: a video player (`PlayerView` in an
/// `AndroidView`) playing full screen, whose picture the tree lacks, then the "IC Trace" screen, whose
/// `AndroidView` is a small field that says its text.
#[test]
fn a_recorded_android_view_in_compose_is_a_region_when_the_tree_lacks_its_content() {
    let recorded = include_str!("../testdata/a11y-observe-android-api35-compose-interop.jsonl");
    let regions: Vec<Value> = recorded
        .lines()
        .map(|line| {
            let mut f: Value = serde_json::from_str(line).expect("json");
            assert!(line.contains("androidx.compose.ui.viewinterop"), "an AndroidView's holder");
            f.as_object_mut().expect("a frame").remove("hidden_regions");
            derive_into(&mut f).expect("derived");
            f["hidden_regions"].take()
        })
        .collect();
    let screen = json!({"x": 0, "y": 0, "width": 720, "height": 1280});
    assert_eq!(regions, [json!([{"window": 13, "bounds": screen, "reason": COMPOSE_INTEROP, "area_percent": 100}]), Value::Null]);
}

#[test]
fn a_watch_says_the_regions_when_they_change() {
    // The reader's diffs carry nodes only: the client works the regions out of what it holds.
    let mut held = Frame::new(&contacts_frame(1)).expect("frame");
    assert_eq!(json!(held.refresh_derived().hidden_regions), said());
    assert_eq!(held.to_value()["hidden_regions"], said());
    assert_eq!(held.refresh_derived(), Derived::default(), "nothing more changed");

    let mut caller = held.clone();
    let mut diff = Frame::new(&contacts_frame(1)).expect("frame").diff(&Frame::new(&listed_frame(2)).expect("frame"));
    assert_eq!(diff.hidden_regions, None);
    held.apply(&diff).expect("applies");
    held.refresh_derived().into_diff(&mut diff);
    assert_eq!(diff.hidden_regions, Some(vec![]), "none now");
    let sent = serde_json::from_value(serde_json::to_value(&diff).expect("json")).expect("a diff");
    caller.apply(&sent).expect("applies");
    assert_eq!(caller.to_value(), held.to_value());
    assert!(caller.to_value().get("hidden_regions").is_none());
}

#[test]
fn a_view_keeps_the_regions_of_the_windows_it_reads() {
    let mut raw = contacts_frame(1);
    let app = node(HOST, (0, 0, 400, 400), json!({}), vec![node(VIEW, (0, 0, 400, 400), json!({}), vec![])]);
    raw["displays"].as_array_mut().expect("displays").push(json!({"id": 2, "width": 400, "height": 400, "scale": 1.0, "rotation": 0}));
    raw["windows"].as_array_mut().expect("windows").push(window(5, 2, (0, 0, 400, 400), app));
    derive_into(&mut raw).expect("derived");
    assert_eq!(raw["hidden_regions"].as_array().map(Vec::len), Some(2));

    let view = automobile(&raw, 0, Some(36)).expect("a view");
    assert_eq!(view["hidden_regions"], said());
    let mut again = view.clone();
    derive_into(&mut again).expect("derived");
    assert_eq!(again["hidden_regions"], said(), "what is left of a pruned tree doesn't say");
    assert_eq!(on_display(&raw, 0).expect("a cut")["hidden_regions"], said());
    assert_eq!(on_display(&raw, 2).expect("a cut")["hidden_regions"][0]["window"], 5);
    let all = ViewKey { automobile: false, display: DisplaySel::All };
    assert_eq!(view_of(&raw, all, None).expect("the frame")["hidden_regions"], raw["hidden_regions"]);

    // A view's feed diffs the views.
    let key = ViewKey { automobile: true, display: DisplaySel::Id(0) };
    let of = |f: Value| view_frame(&Frame::new(&f).expect("frame"), key, Some(36)).expect("a view");
    let (mut from, to) = (of(contacts_frame(1)), of(listed_frame(2)));
    let diff = from.diff(&to);
    assert_eq!(diff.hidden_regions, Some(vec![]));
    from.apply(&diff).expect("applies");
    assert_eq!(from.to_value(), to.to_value());
}
