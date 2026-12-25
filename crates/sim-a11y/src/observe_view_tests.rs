use serde_json::{Value, json};

use super::*;
use crate::uiautomator_wire::{StockRead, observe_frame, split_read};
use crate::wire::{DiffFrame, Frame, Node, ObserveFrame, PrimaryWindow};

/// Four real API 36 frames of simee's reader: Chrome's page, a grant dialog, Chrome's address bar
/// with Gboard up, and Location settings.
const RECORDED: &str = include_str!("../testdata/a11y-observe-android-api36.jsonl");
const SETTINGS_READ: &str = include_str!("../testdata/a11y-uiautomator-read-api36-settings.txt");

/// AutoMobile's tree of display 0.
const TREE_OF_0: ViewKey = ViewKey { automobile: true, display: DisplaySel::Id(0) };

fn recorded() -> Vec<Value> {
    RECORDED.lines().map(|l| serde_json::from_str(l).expect("json")).collect()
}

fn typed(v: &Value) -> ObserveFrame {
    ObserveFrame::from_value(v).expect("a frame")
}

fn keys(w: &crate::wire::Window) -> Vec<String> {
    w.root.iter().flat_map(Node::walk).map(|n| n.key.clone()).collect()
}

// ---- Synthetic frames -------------------------------------------------------------------------

fn bounds(b: (i32, i32, i32, i32)) -> Value {
    json!({"x": b.0, "y": b.1, "width": b.2, "height": b.3})
}

/// A node as the reader sends it: a key, a box, its text and flags, and its children.
fn node(key: &str, text: Option<&str>, b: (i32, i32, i32, i32), flags: &[&str], children: Vec<Value>) -> Value {
    json!({
        "key": key, "role": "group", "label": text, "bounds": bounds(b), "enabled": true, "actions": [],
        "native": {"flags": flags, "text": text, "class": "android.widget.Button", "package": "com.example"},
        "children": children
    })
}

/// A window as the reader sends it; `(active, focused)`.
fn window(
    id: i64,
    kind: &str,
    app: &str,
    layer: i64,
    (active, focused): (bool, bool),
    b: (i32, i32, i32, i32),
    root: Option<Value>,
) -> Value {
    json!({
        "id": id, "kind": kind, "app": app, "bounds": bounds(b), "display": 0, "layer": layer, "active": active, "focused": focused,
        "pip": false, "hash": "", "root": root
    })
}

fn frame_of(windows: Vec<Value>) -> Value {
    json!({
        "wire": 1, "frame": "observe", "platform": "android", "device": "emulator-5554", "epoch": "e", "seq": 1, "captured_ns": 5,
        "device_uptime_ms": 1, "source": "uiautomation", "read_ms": 1,
        "displays": [{"id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0}], "focus": null, "windows": windows
    })
}

const SCREEN: (i32, i32, i32, i32) = (0, 0, 1080, 2400);

/// An app window with a button, and a SystemUI window over its top half, with one node 50% over it.
fn covered() -> Value {
    let app = node("a", None, SCREEN, &[], vec![node("btn", Some("Pay"), (100, 1000, 200, 100), &["clickable"], vec![])]);
    let bar = node("s", None, (0, 1000, 50, 100), &[], vec![node("scrim", Some("Banner"), (0, 1000, 150, 100), &["clickable"], vec![])]);
    frame_of(vec![
        window(1, "app", "com.example", 0, (true, true), SCREEN, Some(app)),
        window(2, "system", "com.android.systemui", 1, (false, false), (0, 1000, 150, 100), Some(bar)),
    ])
}

fn rehash(v: &mut Value) {
    for w in v["windows"].as_array_mut().expect("windows") {
        let h = crate::wire::window_hash(w);
        w["hash"] = json!(h);
    }
}

// ---- The view ---------------------------------------------------------------------------------

#[test]
fn a_view_of_a_recorded_frame_is_a_frame_that_verifies_and_keeps_the_readers_keys() {
    for (i, raw) in recorded().iter().enumerate() {
        let view = automobile(raw, 0, Some(36)).expect("a view");
        let held = Frame::new(&view).expect("a frame");
        held.verify().unwrap_or_else(|e| panic!("frame {i}: {e}"));
        let (raw, v) = (typed(raw), typed(&view));
        assert_eq!(v.view, Some(crate::wire::ViewSpec { name: "automobile".into(), display: 0, api: Some(36) }));
        assert_eq!(
            (v.epoch.as_str(), v.seq, v.captured_ns, v.device.as_str()),
            (raw.epoch.as_str(), raw.seq, raw.captured_ns, raw.device.as_str())
        );
        for w in &v.windows {
            let was = raw.windows.iter().find(|r| r.id == w.id).expect("a window of the frame");
            let before = keys(was);
            assert!(keys(w).iter().all(|k| before.contains(k)), "frame {i}: a node the reader didn't send in window {}", w.id);
            assert!(keys(w).len() <= before.len());
        }
        // Bottom first: by layer, then id.
        assert!(v.windows.windows(2).all(|p| (p[0].layer, p[0].id) <= (p[1].layer, p[1].id)), "frame {i}");
    }
}

#[test]
fn chrome_with_gboard_up_is_chrome_then_the_keyboard_with_chrome_in_front() {
    let raw = recorded().swap_remove(2);
    assert_eq!(typed(&raw).windows.iter().map(|w| w.id).collect::<Vec<_>>(), [15, 22], "the reader: topmost first");
    let view = typed(&automobile(&raw, 0, Some(36)).expect("a view"));
    assert_eq!(view.windows.iter().map(|w| w.id).collect::<Vec<_>>(), [22, 15], "the view: bottom first");
    assert_eq!(view.primary_window, Some(PrimaryWindow { window: 22, app: Some("com.android.chrome".into()) }));
    assert_eq!(view.focus, typed(&raw).focus, "the node with input focus is still in the tree");
    assert_eq!(view.incomplete, None);
    assert!(view.keyboard.is_some_and(|k| k.shown), "the keyboard's state is of the view's windows");
    // The pruned windows' node counts: 196 as read, as many as `a11y_tree` keeps (it clips too).
    let counts: Vec<usize> = view.windows.iter().map(|w| keys(w).len()).collect();
    assert_eq!(counts.iter().sum::<usize>(), 156, "as many nodes as `a11y_tree` keeps (it clips too, and loses none here)");
}

#[test]
fn the_primary_window_is_still_named_when_its_own_tree_came_to_nothing() {
    // Focused, so AutoMobile's primary window, and nothing in it AutoMobile keeps: the view leaves it out.
    let blank = node("b", None, SCREEN, &[], vec![]);
    let busy = node("a", None, SCREEN, &[], vec![node("btn", Some("OK"), (0, 0, 100, 100), &["clickable"], vec![])]);
    let mut raw = frame_of(vec![
        window(2, "app", "com.blank", 1, (false, true), SCREEN, Some(blank)),
        window(1, "app", "com.busy", 0, (true, false), SCREEN, Some(busy)),
    ]);
    raw["window_state"] = json!({"package": "com.blank", "class": "com.blank.Main"});
    let view = typed(&automobile(&raw, 0, Some(36)).expect("a view"));
    assert_eq!(view.windows.iter().map(|w| w.id).collect::<Vec<_>>(), [1], "its root is the window's only node, and it keeps nothing");
    assert_eq!(view.primary_window, Some(PrimaryWindow { window: 2, app: Some("com.blank".into()) }));
    assert_eq!(view.foreground_activity.as_deref(), Some("com.blank/.Main"));
}

#[test]
fn a_node_a_window_over_it_covers_in_part_says_so_and_a_node_covered_by_95_percent_goes() {
    let view = typed(&automobile(&covered(), 0, Some(36)).expect("a view"));
    let app = view.windows.iter().find(|w| w.id == 1).expect("the app window");
    let btn = app.root.iter().flat_map(Node::walk).find(|n| n.key == "btn").expect("the button");
    let n = &btn.native;
    assert_eq!(n["occlusion_state"], "partial", "150 of its 200 pixels across are covered");
    assert_eq!(
        n["occluded_by"], "Banner",
        "no id or description: the text of the node that covers it most (the window's root, first, covers less)"
    );
    assert_eq!(n["occluded_by_key"], json!({"window": 2, "node": "scrim"}));
    // A node under the banner wholly goes.
    let mut raw = covered();
    raw["windows"][0]["root"]["children"][0]["bounds"] = bounds((0, 1000, 100, 100));
    let view = typed(&automobile(&raw, 0, Some(36)).expect("a view"));
    let app = view.windows.iter().find(|w| w.id == 1).expect("the app window");
    assert!(app.root.iter().flat_map(Node::walk).all(|n| n.key != "btn"), "covered by 100%: gone");
    assert!(app.root.iter().flat_map(Node::walk).all(|n| !n.native.contains_key("occlusion_state") || n.key == "a"));
}

#[test]
fn the_raw_frame_has_no_occlusion_marks_and_a_view_of_one_window_has_none() {
    let raw = covered();
    assert!(raw["windows"].as_array().expect("windows").iter().all(|w| !w.to_string().contains("occlusion_state")));
    let single = frame_of(vec![window(
        1,
        "app",
        "com.example",
        0,
        (true, true),
        SCREEN,
        Some(node("a", None, SCREEN, &[], vec![node("btn", Some("Pay"), (100, 1000, 200, 100), &["clickable"], vec![])])),
    )]);
    assert!(!automobile(&single, 0, Some(36)).expect("a view").to_string().contains("occlusion_state"));
}

#[test]
fn a_window_with_no_root_stays_and_says_why_and_the_frame_says_what_is_short() {
    let app = node("a", None, SCREEN, &[], vec![node("btn", Some("OK"), (0, 0, 100, 100), &["clickable"], vec![])]);
    let cases = [
        // (windows, what the frame says, the app window's own)
        (vec![window(1, "app", "com.example", 0, (true, true), SCREEN, None)], Some("active_window_null_root")),
        // The focused window is the primary one, and it isn't the active one.
        (
            vec![
                window(1, "app", "com.example", 0, (false, true), SCREEN, None),
                window(2, "app", "com.other", 1, (true, false), SCREEN, Some(app.clone())),
            ],
            Some("app_window_null_root"),
        ),
        // SystemUI is all there is, and it isn't in front of an app: no application window.
        (
            vec![
                window(2, "system", "com.android.systemui", 1, (false, false), SCREEN, Some(app.clone())),
                window(1, "app", "x", 0, (false, false), SCREEN, None),
            ],
            Some("no_app_window_root"),
        ),
        (vec![window(1, "app", "com.example", 0, (true, true), SCREEN, Some(app.clone()))], None),
    ];
    for (windows, expect) in cases {
        let had_root = windows.iter().filter(|w| w["root"].is_null()).count();
        let view = typed(&automobile(&frame_of(windows), 0, Some(36)).expect("a view"));
        assert_eq!(view.incomplete.as_deref(), expect);
        let unread: Vec<_> = view.windows.iter().filter(|w| w.root.is_none()).collect();
        assert_eq!(unread.len(), had_root, "a window without a root is kept");
        assert!(unread.iter().all(|w| w.incomplete.as_deref() == Some("null_root")), "the reader's word, or null_root");
        assert!(view.windows.iter().filter(|w| w.root.is_some()).all(|w| w.incomplete.is_none()));
    }
    // The reader's own reason is kept.
    let mut w = window(1, "app", "com.example", 0, (true, true), SCREEN, None);
    w["incomplete"] = json!("read_failed");
    let view = typed(&automobile(&frame_of(vec![w]), 0, Some(36)).expect("a view"));
    assert_eq!(view.windows[0].incomplete.as_deref(), Some("read_failed"));
}

#[test]
fn a_view_is_for_android_one_display_and_once() {
    let mut ios = covered();
    ios["platform"] = json!("ios");
    assert!(automobile(&ios, 0, None).expect_err("iOS").contains("Android's"));
    let err = automobile(&covered(), 3, None).expect_err("no display 3");
    assert!(err.contains("display 3") && err.contains('0'), "{err}");
    let again = automobile(&automobile(&covered(), 0, Some(36)).expect("a view"), 0, Some(36)).expect_err("twice");
    assert!(again.contains("already"), "{again}");
    assert!(automobile(&frame_of(vec![]), 0, None).is_ok(), "no windows: nothing to be wrong about");
}

#[test]
fn a_view_shows_the_displays_its_windows_are_on() {
    let mut raw = covered();
    raw["displays"] = json!([
        {"id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0},
        {"id": 5, "width": 800, "height": 600, "scale": 2.0, "rotation": 0}
    ]);
    let mut other = window(
        9,
        "app",
        "com.other",
        0,
        (false, false),
        (0, 0, 800, 600),
        Some(node("o", None, (0, 0, 800, 600), &[], vec![node("t", Some("Hi"), (0, 0, 100, 10), &[], vec![])])),
    );
    other["display"] = json!(5);
    raw["windows"].as_array_mut().expect("windows").push(other);
    let view = typed(&automobile(&raw, 0, Some(36)).expect("display 0"));
    assert_eq!(
        (view.displays.iter().map(|d| d.id).collect::<Vec<_>>(), view.windows.iter().map(|w| w.id).collect::<Vec<_>>()),
        (vec![0], vec![1, 2])
    );
    let second = typed(&automobile(&raw, 5, Some(36)).expect("display 5"));
    assert_eq!(
        (second.displays.iter().map(|d| d.id).collect::<Vec<_>>(), second.windows.iter().map(|w| w.id).collect::<Vec<_>>()),
        (vec![5], vec![9])
    );
    assert_eq!(second.view.map(|v| v.display), Some(5));
}

/// #4545: what the reader itself cut (a root that timed out) is in the view's `truncation` with
/// the view's own budget's reasons, as `a11y_tree`'s is.
#[test]
fn a_view_says_what_the_reader_cut_too() {
    let mut raw = covered();
    raw["windows"][0]["truncation"] = json!(["root_timeout"]);
    let view = automobile(&raw, 0, Some(36)).expect("a view");
    assert_eq!(view["truncation"], json!(["root_timeout"]));
    let kids: Vec<Value> = (0..300).map(|i| node(&format!("k{i}"), Some("x"), (0, i, 10, 1), &["clickable"], vec![])).collect();
    raw["windows"][0]["root"]["children"] = json!(kids);
    let view = automobile(&raw, 0, Some(36)).expect("a view");
    assert_eq!(view["truncation"], json!(["max_children", "root_timeout"]), "both, sorted");
}

#[test]
fn a_read_the_budget_stopped_says_so() {
    let mut raw = covered();
    // 300 children: past the 256 AutoMobile reads.
    let kids: Vec<Value> = (0..300).map(|i| node(&format!("k{i}"), Some("x"), (0, i, 10, 1), &["clickable"], vec![])).collect();
    raw["windows"][0]["root"]["children"] = json!(kids);
    let view = automobile(&raw, 0, Some(36)).expect("a view");
    assert_eq!(view["truncation"], json!(["max_children"]));
    assert!(automobile(&covered(), 0, Some(36)).expect("a view").get("truncation").is_none());
}

#[test]
fn a_frame_is_a_view_of_its_receivers_held_frame_too() {
    let raw = Frame::new(&recorded()[2]).expect("frame");
    let view = view_frame(&raw, TREE_OF_0, Some(36)).expect("a view");
    assert_eq!(view.seq(), raw.seq());
    view.verify().expect("verifies");
    assert_eq!(view.to_value(), Frame::new(&automobile(&raw.to_value(), 0, Some(36)).expect("view")).expect("frame").to_value());
}

// ---- Diffs of a view --------------------------------------------------------------------------

fn with_seq(mut v: Value, seq: u64) -> Value {
    v["seq"] = json!(seq);
    rehash(&mut v);
    v
}

/// The view of `raw` read as `seq`.
fn view_at(raw: &Value, seq: u64) -> Frame {
    view_frame(&Frame::new(&with_seq(raw.clone(), seq)).expect("frame"), TREE_OF_0, Some(36)).expect("a view")
}

/// A diff between views, applied to the view it leads from, gives the view it leads to: a watch's
/// diffs stay consistent from frame to frame, whatever the reader's diffs were.
fn consistent(from: &Frame, to: &Frame) -> DiffFrame {
    let d = from.diff(to);
    let mut held = from.clone();
    held.apply(&d).unwrap_or_else(|e| panic!("a view's diff doesn't apply to the view it leads from: {e}"));
    assert_eq!(held.to_value(), to.to_value());
    held.verify().expect("hashes");
    d
}

#[test]
fn a_views_diffs_apply_to_the_view_they_lead_from_and_skip_what_the_view_doesnt_show() {
    // A bounds-only wrapper over a button: the view shows the button only.
    let wrapper = |x: i32, label: &str| {
        node("w", None, (x, 0, 500, 500), &[], vec![node("btn", Some(label), (10, 10, 100, 100), &["clickable"], vec![])])
    };
    let app = |x, label: &str| node("a", None, SCREEN, &[], vec![wrapper(x, label)]);
    let screen = |root: Value, extra: Vec<Value>| {
        let mut windows = vec![window(1, "app", "com.example", 0, (true, true), SCREEN, Some(root))];
        windows.extend(extra);
        frame_of(windows)
    };
    let a = screen(app(0, "Pay"), vec![]);
    let (v0, v1) = (view_at(&a, 1), view_at(&screen(app(5, "Pay"), vec![]), 2));
    let moved_wrapper = consistent(&v0, &v1);
    assert!(moved_wrapper.is_empty(), "the wrapper the view prunes moved: the view shows no change");
    // A label change is a change.
    let v2 = view_at(&screen(app(5, "Pay now"), vec![]), 3);
    let relabelled = consistent(&v1, &v2);
    assert_eq!((relabelled.base_seq, relabelled.seq, relabelled.windows.changed.len()), (2, 3, 1));
    // A window arrives over the app, and covers its button in part: marks, an `order` and a new window.
    let overlay = window(
        2,
        "system",
        "com.android.systemui",
        1,
        (false, false),
        (0, 0, 60, 200),
        Some(node("s", None, (0, 0, 60, 200), &[], vec![node("n", Some("N"), (0, 0, 60, 200), &["clickable"], vec![])])),
    );
    let v3 = view_at(&screen(app(5, "Pay now"), vec![overlay]), 4);
    let arrived = consistent(&v2, &v3);
    assert_eq!(arrived.order, Some(vec![1, 2]), "bottom first");
    assert_eq!(arrived.windows.added.len(), 1);
    let held = v3.observe().expect("typed");
    let btn = held.windows[0].root.iter().flat_map(Node::walk).find(|n| n.key == "btn").expect("button");
    assert_eq!(btn.native["occlusion_state"], "partial");
    // ... and it goes again.
    let v4 = view_at(&screen(app(5, "Pay now"), vec![]), 5);
    let gone = consistent(&v3, &v4);
    assert_eq!(gone.windows.removed, vec![2]);
}

#[test]
fn a_views_incomplete_and_truncation_come_and_go_in_its_diffs() {
    let app = node("a", None, SCREEN, &[], vec![node("btn", Some("OK"), (0, 0, 100, 100), &["clickable"], vec![])]);
    let read = frame_of(vec![window(1, "app", "com.example", 0, (true, true), SCREEN, Some(app))]);
    let unread = frame_of(vec![window(1, "app", "com.example", 0, (true, true), SCREEN, None)]);
    let (v1, v2, v3) = (view_at(&read, 1), view_at(&unread, 2), view_at(&read, 3));
    let lost = consistent(&v1, &v2);
    assert_eq!(lost.incomplete, Some(Some("active_window_null_root".to_owned())));
    let back = consistent(&v2, &v3);
    assert_eq!(back.incomplete, Some(None), "null: nothing is short now");
    assert!(consistent(&v1, &v3).incomplete.is_none(), "it never changed between the two reads that read");
    // The budget stops a read short, and then doesn't.
    let many = |n: i32| {
        let kids: Vec<Value> = (0..n).map(|i| node(&format!("k{i}"), Some("x"), (0, i, 10, 1), &["clickable"], vec![])).collect();
        frame_of(vec![window(1, "app", "com.example", 0, (true, true), SCREEN, Some(node("a", None, SCREEN, &[], kids)))])
    };
    let (small, big, small_again) = (view_at(&many(3), 1), view_at(&many(300), 2), view_at(&many(3), 3));
    assert_eq!(consistent(&small, &big).truncation, Some(vec!["max_children".to_owned()]));
    assert_eq!(consistent(&big, &small_again).truncation, Some(vec![]), "empty: not stopped short now");
}

// ---- The derived fields -----------------------------------------------------------------------

#[test]
fn a_frame_names_its_primary_window_and_the_node_with_accessibility_focus() {
    let mut raw = covered();
    raw["windows"][0]["root"]["children"][0]["native"]["flags"] = json!(["clickable", "accessibility_focused"]);
    let mut stamped = raw.clone();
    crate::wire::derive_into(&mut stamped).expect("derived");
    assert_eq!(stamped["primary_window"], json!({"window": 1, "app": "com.example"}));
    assert_eq!(stamped["a11y_focus"], json!({"window": 1, "node": "btn"}), "the accessibility focus, not the input focus (`focus`)");
    assert_eq!(stamped["foreground_activity"], Value::Null, "no window-state event seen");
    let none = covered();
    let mut stamped = none.clone();
    crate::wire::derive_into(&mut stamped).expect("derived");
    assert_eq!(stamped["a11y_focus"], Value::Null);
    // The keyboard has focus: the primary window is the app under it, which no `focused` flag names.
    let mut ime = frame_of(vec![
        window(1, "app", "com.example", 0, (true, false), SCREEN, Some(node("a", Some("x"), SCREEN, &[], vec![]))),
        window(
            2,
            "keyboard",
            "com.ime",
            1,
            (false, true),
            (0, 1500, 1080, 900),
            Some(node("k", Some("q"), (0, 1500, 100, 100), &[], vec![])),
        ),
    ]);
    crate::wire::derive_into(&mut ime).expect("derived");
    assert_eq!(ime["primary_window"]["window"], 1);
    // iOS frames have none.
    let mut ios = covered();
    ios["platform"] = json!("ios");
    crate::wire::derive_into(&mut ios).expect("derived");
    assert!(ios.get("primary_window").is_none());
}

#[test]
fn the_foreground_activity_is_the_last_window_state_event_against_the_primary_window() {
    let mut raw = covered();
    raw["window_state"] = json!({"package": "com.example", "class": "com.example.MainActivity"});
    crate::wire::derive_into(&mut raw).expect("derived");
    assert_eq!(raw["foreground_activity"], "com.example/.MainActivity", "the class after the package");
    // The event came from another package (a dialog, an overlay): unknown.
    raw["window_state"] = json!({"package": "com.android.systemui", "class": "com.android.systemui.Dialog"});
    crate::wire::derive_into(&mut raw).expect("derived");
    assert_eq!(raw["foreground_activity"], Value::Null);
    raw["window_state"] = json!({"package": "com.example", "class": "android.widget.FrameLayout"});
    crate::wire::derive_into(&mut raw).expect("derived");
    assert_eq!(raw["foreground_activity"], Value::Null, "a framework view isn't the activity");
}

#[test]
fn a_diff_carries_the_derived_fields_that_changed_and_a_receiver_holds_them() {
    let mut a = covered();
    crate::wire::derive_into(&mut a).expect("derived");
    let mut held = Frame::new(&a).expect("frame");
    let mut b = with_seq(a.clone(), 2);
    b["windows"][0]["root"]["children"][0]["native"]["flags"] = json!(["clickable", "accessibility_focused"]);
    b["window_state"] = json!({"package": "com.example", "class": "com.example.MainActivity"});
    rehash(&mut b);
    let next = Frame::new(&b).expect("frame");
    let mut diff = held.diff(&next);
    // The reader says the window state; the host derives the rest from what is held.
    assert_eq!(
        diff.window_state,
        Some(Some(crate::wire::WindowState { package: Some("com.example".into()), class: Some("com.example.MainActivity".into()) }))
    );
    held.apply(&diff).expect("applies");
    let derived = held.refresh_derived();
    derived.into_diff(&mut diff);
    assert_eq!(diff.a11y_focus, Some(Some(crate::wire::Focus { window: 1, node: "btn".into() })));
    assert_eq!(diff.foreground_activity, Some(Some("com.example/.MainActivity".into())));
    assert_eq!(diff.primary_window, None, "the primary window didn't change");
    assert!(!diff.is_empty());
    assert_eq!(held.refresh_derived(), crate::wire::Derived::default(), "nothing more changed");
    // A diff that names a node the receiver doesn't hold is refused.
    let mut bad = diff.clone();
    bad.a11y_focus = Some(Some(crate::wire::Focus { window: 1, node: "nope".into() }));
    assert!(Frame::new(&a).expect("frame").apply(&bad).is_err());
}

// ---- The screen's identity (#4558) ------------------------------------------------------------

/// A saved Settings frame of API 36 (the reader's, which has no pane title in it).
const SETTINGS_API36: &str = include_str!("../../sim-core/testdata/observe/android-settings-api36.json");

fn settings() -> Value {
    serde_json::from_str(SETTINGS_API36).expect("json")
}

/// `frame`'s window `window` with `title` set as the pane title of the first node under its root
/// (what an app's `setAccessibilityPaneTitle` does), and the frame rehashed.
fn titled(mut frame: Value, window: usize, title: &str) -> Value {
    let root = &mut frame["windows"][window]["root"];
    let target = if root["children"].as_array().is_some_and(|c| !c.is_empty()) { &mut root["children"][0] } else { root };
    target["native"]["pane_title"] = json!(title);
    rehash(&mut frame);
    frame
}

fn identity_of(frame: &Value) -> Value {
    frame["screen_identity"].clone()
}

#[test]
fn a_settings_screen_with_a_pane_title_says_its_identity_in_the_automobile_shape() {
    let mut frame = titled(settings(), 0, "  Network & internet ");
    crate::wire::derive_into(&mut frame).expect("derived");
    let id = identity_of(&frame);
    assert_eq!(id["source"], "heuristic", "AutoMobile's source: read off the tree, not the SDK's route");
    assert_eq!(id["confidence"], "medium", "AutoMobile's word");
    assert_eq!(id["platform"], "android");
    assert!(id.get("tier").is_none(), "AutoMobile's identity has no tier");
    assert_eq!(id["key"], r#"[["package","com.android.settings"],["paneTitle","Network & internet"]]"#);
    assert_eq!(id["components"], json!({"bundle_id": "com.android.settings", "navigation_title": "Network & internet"}));
    // The typed frame reads it back.
    let typed = typed(&frame).screen_identity.expect("typed");
    assert_eq!(typed.platform, crate::screen::IdentityPlatform::Android);
    assert_eq!(typed.confidence, crate::screen::IdentityConfidence::Medium);
}

#[test]
fn an_app_with_no_pane_title_has_no_identity_not_a_fingerprint() {
    let mut settings = settings();
    crate::wire::derive_into(&mut settings).expect("derived");
    assert_eq!(identity_of(&settings), Value::Null, "AutoMobile returns none: the capture alone doesn't say which screen it is");
    for (i, mut raw) in recorded().into_iter().enumerate() {
        crate::wire::derive_into(&mut raw).expect("derived");
        assert_eq!(identity_of(&raw), Value::Null, "recorded frame {i}");
    }
    assert!(typed(&settings).screen_identity.is_none());
}

#[test]
fn only_the_foreground_app_windows_pane_title_counts() {
    // The status bar's pane title ("Status bar") is on every capture, and another app's isn't the one in front.
    let mut frame = settings();
    let mut bar = frame["windows"][0].clone();
    bar["id"] = json!(2);
    bar["kind"] = json!("status_bar");
    bar["app"] = json!("com.android.systemui");
    bar["focused"] = json!(false);
    bar["active"] = json!(false);
    bar["layer"] = json!(5);
    frame["windows"].as_array_mut().expect("windows").push(bar);
    let mut frame = titled(frame, 1, "Status bar");
    crate::wire::derive_into(&mut frame).expect("derived");
    assert_eq!(identity_of(&frame), Value::Null, "the app window sets none");
    let mut frame = titled(frame, 0, "Display");
    crate::wire::derive_into(&mut frame).expect("derived");
    assert_eq!(identity_of(&frame)["components"]["navigation_title"], "Display");
}

#[test]
fn the_automobile_view_carries_the_identity_of_the_window_it_names_primary() {
    let raw = titled(settings(), 0, "Network & internet");
    let view = automobile(&raw, 0, Some(36)).expect("a view");
    assert_eq!(identity_of(&view)["key"], r#"[["package","com.android.settings"],["paneTitle","Network & internet"]]"#);
    let view = view_of(&raw, ViewKey { automobile: false, display: DisplaySel::Id(0) }, None).expect("the raw view of a display");
    assert_eq!(identity_of(&view)["platform"], "android");
    let plain = automobile(&settings(), 0, Some(36)).expect("a view");
    assert_eq!(identity_of(&plain), Value::Null);
    assert!(plain.as_object().expect("object").contains_key("screen_identity"), "null, so a diff can say it is gone");
}

#[test]
fn a_diff_says_the_identity_when_the_pane_title_changes_and_a_receiver_holds_it() {
    let mut a = titled(settings(), 0, "Network & internet");
    crate::wire::derive_into(&mut a).expect("derived");
    let mut held = Frame::new(&a).expect("frame");
    assert_eq!(
        serde_json::to_value(held.screen_identity()).expect("json"),
        identity_of(&a),
        "what the held nodes say is what the frame says"
    );
    let mut sender = Frame::new(&a).expect("frame");

    let mut b = with_seq(titled(settings(), 0, "Display"), 2);
    crate::wire::derive_into(&mut b).expect("derived");
    let next = Frame::new(&b).expect("frame");
    let mut diff = sender.diff(&next);
    assert_eq!(
        diff.screen_identity.as_ref().and_then(|i| i.as_ref()).map(|i| i.components.navigation_title.clone()),
        Some(Some("Display".into()))
    );
    assert!(!diff.is_empty());
    // The receiver applies it: the head says the new identity.
    held.apply(&diff).expect("applies");
    assert_eq!(held.to_value()["screen_identity"]["components"]["navigation_title"], "Display");
    // The sender derives it as the reader's diffs leave it out.
    sender.apply(&diff).expect("applies");
    diff.screen_identity = None;
    let changed = sender.refresh_derived();
    assert_eq!(changed.screen_identity, None, "applying the diff already left it as derived");

    // The screen goes: a pane-title-less read says null, and then nothing changes.
    let mut gone = with_seq(settings(), 3);
    crate::wire::derive_into(&mut gone).expect("derived");
    let plain = Frame::new(&gone).expect("frame");
    let diff = sender.diff(&plain);
    assert_eq!(diff.screen_identity, Some(None));
    sender.apply(&diff).expect("applies");
    assert_eq!(sender.refresh_derived(), crate::wire::Derived::default());
    assert!(sender.diff(&plain).is_empty());
}

#[test]
fn a_held_frame_derives_the_identity_when_the_reader_sends_none() {
    // The reader's frames carry no derived fields: the client stamps them (`refresh_derived`).
    let raw = titled(settings(), 0, "Network & internet");
    let mut held = Frame::new(&raw).expect("frame");
    let changed = held.refresh_derived();
    assert_eq!(
        changed.screen_identity.as_ref().and_then(|i| i.as_ref()).map(|i| i.confidence),
        Some(crate::screen::IdentityConfidence::Medium)
    );
    assert_eq!(held.to_value()["screen_identity"]["platform"], "android");
    assert!(held.refresh_derived().screen_identity.is_none(), "nothing more changed");
}

// ---- Supplementing from uiautomator -----------------------------------------------------------

/// The app Settings' dump is of, as `dumpsys activity` says it is in front.
const SETTINGS_APP: Option<&str> = Some("com.android.settings");

fn stock() -> Value {
    let read = StockRead { device: "emulator-5554".into(), epoch: "stock-1".into(), seq: 1, captured_ns: 9, read_ms: 2000 };
    observe_frame(&split_read(SETTINGS_READ), &read).expect("a stock frame")
}

/// Settings' window the reader couldn't read, under a status bar it could.
fn unread() -> Value {
    let status = node("s", None, (0, 0, 1080, 100), &[], vec![node("clock", Some("12:00"), (0, 0, 200, 100), &[], vec![])]);
    let mut gone = window(1, "app", "", 0, (true, true), SCREEN, None);
    gone["incomplete"] = json!("null_root");
    frame_of(vec![gone, window(2, "system", "com.android.systemui", 1, (false, false), (0, 0, 1080, 100), Some(status))])
}

#[test]
fn a_dumps_nodes_fill_in_the_window_the_reader_could_not_read_and_are_coordinate_only() {
    let raw = unread();
    let merged = supplement(&raw, &stock(), SETTINGS_APP).expect("supplemented");
    assert_eq!(merged["supplement"]["merged"], true);
    assert_eq!(merged["supplement"]["reason"], "active_window_null_root");
    assert_eq!((merged["supplement"]["window"].clone(), merged["supplement"]["source"].clone()), (json!(1), json!("uiautomator")));
    assert_eq!(merged["sources"], json!(["uiautomation", "uiautomator"]));
    Frame::new(&merged).expect("frame").verify().expect("the windows hash as written");
    let v = typed(&merged);
    let settings = v.windows.iter().find(|w| w.id == 1).expect("the window");
    assert_eq!(settings.app.as_deref(), Some("com.android.settings"), "the dump says whose it is");
    assert_eq!(settings.incomplete.as_deref(), None, "it has a root now");
    let nodes: Vec<&Node> = settings.root.iter().flat_map(Node::walk).collect();
    let n = merged["supplement"]["nodes"].as_u64().expect("count") as usize;
    assert_eq!(nodes.len(), n + 1, "the holder and each merged node");
    assert!(n > 5, "Settings' list");
    for node in &nodes[1..] {
        assert!(node.key.starts_with("uia:"), "{}", node.key);
        assert!(node.actions.is_empty(), "nothing `act` could name");
        assert_eq!(node.native["source"], "uiautomator");
        assert_eq!(node.native["coordinate_only"], true);
        assert!(node.bounds.is_some_and(|b| b.width > 0 && b.height > 0));
    }
    assert_eq!(nodes[0].native["coordinate_only"], true);
    assert_eq!(
        v.primary_window,
        Some(PrimaryWindow { window: 1, app: Some("com.android.settings".into()) }),
        "the frame's own primary window has a package now"
    );
    // The other window is as the reader read it; the reason stays on the window's own record.
    assert_eq!(v.windows.iter().find(|w| w.id == 2).map(keys), typed(&raw).windows.iter().find(|w| w.id == 2).map(keys));
}

#[test]
fn a_dump_adds_only_what_the_reader_did_not_read() {
    // The reader read two of the dump's rows: the same package, class, id, text and box.
    let dump = stock();
    let dump_typed = typed(&dump);
    let rows: Vec<&Node> = dump_typed.windows[0]
        .root
        .iter()
        .flat_map(Node::walk)
        .filter(|n| n.native.contains_key("text") && n.bounds.is_some_and(|b| b.width > 0))
        .take(2)
        .collect();
    assert_eq!(rows.len(), 2);
    let read: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut n = serde_json::to_value(r).expect("node");
            n["key"] = json!(format!("native-{}", r.key));
            n["children"] = json!([]);
            n
        })
        .collect();
    let mut raw = unread();
    raw["windows"].as_array_mut().expect("windows").push(window(
        3,
        "app",
        "com.android.settings",
        0,
        (false, false),
        SCREEN,
        Some(json!({
            "key": "r", "role": "group", "bounds": bounds(SCREEN), "native": {"package": "com.android.settings"}, "children": read
        })),
    ));
    let all = supplement(&unread(), &dump, SETTINGS_APP).expect("supplemented")["supplement"]["nodes"].as_u64().expect("count");
    let rest = supplement(&raw, &dump, SETTINGS_APP).expect("supplemented");
    let kept = rest["supplement"]["nodes"].as_u64().expect("count");
    assert_eq!(kept, all - 2, "the two rows the reader read aren't merged again");
}

#[test]
fn a_complete_frame_and_a_frame_with_no_window_to_fill_take_nothing() {
    let complete = supplement(&covered(), &stock(), SETTINGS_APP).expect("supplemented");
    assert_eq!(complete["supplement"]["merged"], false);
    assert!(complete["supplement"]["why"].as_str().is_some_and(|w| w.contains("isn't short")));
    assert_eq!(complete["windows"], covered()["windows"], "the frame is as it was");
    assert!(complete.get("sources").is_none());
    // The app window isn't among the windows at all: AutoMobile's no_app_window_root.
    let gone = frame_of(vec![
        window(
            2,
            "system",
            "com.android.systemui",
            1,
            (false, false),
            (0, 0, 1080, 100),
            Some(node("s", Some("t"), (0, 0, 10, 10), &[], vec![])),
        ),
        window(3, "keyboard", "com.ime", 2, (false, true), (0, 1500, 1080, 900), None),
    ]);
    let answer = supplement(&gone, &stock(), SETTINGS_APP).expect("supplemented");
    assert_eq!(answer["supplement"]["merged"], false);
    assert!(answer["supplement"]["why"].as_str().is_some_and(|w| w.contains("no_app_window_root")), "{answer}");
}

/// `cargo test -p simee-a11y --release --lib -- --ignored --nocapture view_cost_bench`
#[test]
#[ignore = "a benchmark"]
fn view_cost_bench() {
    fn median(mut times: Vec<f64>) -> f64 {
        times.sort_by(f64::total_cmp);
        times[times.len() / 2]
    }
    fn timed(runs: usize, mut f: impl FnMut()) -> f64 {
        median(
            (0..runs)
                .map(|_| {
                    let at = std::time::Instant::now();
                    f();
                    at.elapsed().as_secs_f64() * 1000.0
                })
                .collect(),
        )
    }
    let big = {
        let rows: Vec<Value> = (0..1500)
            .map(|i| {
                let wrapper = node(&format!("w{i}"), None, (0, i * 2, 1080, 2), &[], vec![]);
                node(&format!("r{i}"), Some("row"), (0, i * 2, 1080, 2), &["clickable"], vec![wrapper])
            })
            .collect();
        frame_of(vec![window(1, "app", "com.example", 0, (true, true), SCREEN, Some(node("a", None, SCREEN, &[], rows)))])
    };
    for (name, raw) in [("Chrome with Gboard, 196 nodes", recorded().swap_remove(2)), ("a list of 3000 nodes", big)] {
        let held = Frame::new(&raw).expect("frame");
        let stamp = timed(50, || {
            let mut v = raw.clone();
            crate::wire::derive_into(&mut v).expect("derived");
        });
        let clone = timed(50, || drop(raw.clone()));
        let view = timed(50, || drop(automobile(&raw, 0, Some(36)).expect("a view")));
        let step = {
            let mut before = view_frame(&held, TREE_OF_0, Some(36)).expect("view");
            timed(50, || {
                let next = view_frame(&held, TREE_OF_0, Some(36)).expect("view");
                drop(before.diff(&next));
                before = next;
            })
        };
        println!(
            "{name}: derive_into {:.2} ms (of which cloning the frame {clone:.2}), view {view:.2} ms, a watch step {step:.2} ms",
            stamp
        );
    }
}

#[test]
fn a_dump_is_tied_to_the_app_in_front_not_to_its_own_active_window() {
    let raw = unread();
    for (foreground, says) in [
        (None, "couldn't be read"),
        (Some("com.example.other"), "has no window of com.example.other"),
        (Some("com.android.systemui"), "has no window of com.android.systemui"),
    ] {
        let a = supplement(&raw, &stock(), foreground).expect("answers");
        assert_eq!(a["supplement"]["merged"], false, "{foreground:?}");
        assert!(a["supplement"]["why"].as_str().is_some_and(|w| w.contains(says)), "{a}");
        assert_eq!(a["windows"], raw["windows"], "the frame is as it was");
    }
    // The frame's own primary window names another app than the one in front.
    let mut other = unread();
    other["windows"][0]["app"] = json!("com.example.other");
    other["windows"][0]["root"] = node("o", Some("x"), SCREEN, &[], vec![]);
    other["windows"][0]["incomplete"] = Value::Null;
    other["windows"][0]["active"] = json!(false);
    other["windows"][1]["root"] = Value::Null;
    other["windows"][1]["app"] = Value::Null;
    other["windows"][1]["active"] = json!(true);
    other["windows"][1]["focused"] = json!(true);
    other["primary_window"] = json!({"window": 1, "app": "com.example.other"});
    let a = supplement(&other, &stock(), SETTINGS_APP).expect("answers");
    assert_eq!(a["supplement"]["merged"], false, "{a}");
}

#[test]
fn the_window_that_took_the_nodes_has_no_incomplete_and_the_frame_names_the_package() {
    let merged = supplement(&unread(), &stock(), SETTINGS_APP).expect("supplemented");
    let v = typed(&merged);
    assert_eq!(v.windows.iter().find(|w| w.id == 1).and_then(|w| w.incomplete.clone()), None);
    assert_eq!(merged["supplement"]["package"], "com.android.settings");
}

#[test]
fn a_view_records_what_it_dropped_as_covered_and_says_which_rules_it_used() {
    let mut raw = covered();
    raw["windows"][0]["root"]["children"][0]["bounds"] = bounds((0, 1000, 100, 100));
    let view = automobile(&raw, 0, Some(31)).expect("a view");
    assert_eq!(view["view"], json!({"name": "automobile", "display": 0, "api": 31}));
    let records = &view["covered"];
    assert_eq!(records.as_array().map(Vec::len), Some(1), "{records}");
    let mut record = records[0].clone();
    // The dropped subtree's named nodes, as the frame writes nodes, are what a selector reads.
    let nodes = record.as_object_mut().and_then(|r| r.remove("nodes")).expect("nodes");
    assert_eq!(nodes.as_array().map(Vec::len), Some(1));
    assert_eq!((&nodes[0]["key"], &nodes[0]["native"]["text"]), (&json!("btn"), &json!("Pay")));
    assert_eq!(
        record,
        json!({"window": 1, "node": "btn", "label": "Pay", "bounds": {"x": 0, "y": 1000, "width": 100, "height": 100},
               "by": {"window": 2, "node": "scrim", "label": "Banner"}}),
        "the button, named by what covers it"
    );
    assert!(automobile(&raw, 0, None).expect("a view")["view"]["api"].is_null(), "an API level that wasn't read says so");
    assert!(automobile(&covered(), 0, None).expect("a view").get("covered").is_none(), "partly covered is marked, not dropped");
}

#[test]
fn a_views_covered_list_follows_in_its_diffs() {
    let mut hidden = covered();
    hidden["windows"][0]["root"]["children"][0]["bounds"] = bounds((0, 1000, 100, 100));
    let (shown, covering) = (view_at(&covered(), 1), view_at(&hidden, 2));
    assert_eq!(consistent(&shown, &covering).covered.map(|c| c.len()), Some(1));
    assert_eq!(consistent(&covering, &view_at(&covered(), 3)).covered, Some(vec![]));
}

#[test]
fn the_other_displays_overlays_come_after_the_displays_own_windows_by_display_id() {
    let mut raw = covered();
    raw["displays"] = json!([
        {"id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0},
        {"id": 3, "width": 800, "height": 600, "scale": 2.0, "rotation": 0},
        {"id": 5, "width": 800, "height": 600, "scale": 2.0, "rotation": 0}
    ]);
    let ime = |id: i64, display: i64| {
        let mut w = window(
            id,
            "keyboard",
            "com.ime",
            9,
            (false, false),
            (0, 0, 10, 10),
            Some(node(&format!("k{id}"), Some("q"), (0, 0, 10, 10), &[], vec![])),
        );
        w["display"] = json!(display);
        w
    };
    // The reader's frame lists display 5 before display 3: AutoMobile's overlays go by display id.
    let list = raw["windows"].as_array_mut().expect("windows");
    list.push(ime(8, 5));
    list.push(ime(7, 3));
    let view = typed(&automobile(&raw, 0, Some(36)).expect("a view"));
    let ids: Vec<i64> = view.windows.iter().map(|w| w.id).collect();
    // By layer: the app (0), SystemUI (1), then the two keyboards (9, by id).
    assert_eq!(ids, [1, 2, 7, 8]);
    let refs: Vec<_> = typed(&raw).windows.iter().map(|w| w.as_ref().id).collect();
    assert_eq!(refs, [1, 2, 8, 7]);
}

// ---- `display` (#4476) ------------------------------------------------------------------------

/// Display 0's app (focus per `focus_on`) and SystemUI bar, display 1's app, keyboard and status bar.
fn two_displays(focus_on: i64) -> Value {
    let mut raw = covered();
    raw["windows"][0]["focused"] = json!(focus_on == 0);
    raw["windows"][0]["active"] = json!(focus_on == 0);
    raw["displays"] = json!([
        {"id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0},
        {"id": 1, "width": 800, "height": 600, "scale": 2.0, "rotation": 0}
    ]);
    let other = |id: i64, kind: &str, app: &str, layer: i64| {
        let here = focus_on == 1 && kind == "app";
        let mut w = window(
            id,
            kind,
            app,
            layer,
            (here, here),
            (0, 0, 800, 600),
            Some(node(&format!("n{id}"), Some(app), (0, 0, 800, 600), &["clickable"], vec![])),
        );
        w["display"] = json!(1);
        w
    };
    let list = raw["windows"].as_array_mut().expect("windows");
    list.push(other(3, "app", "com.other", 0));
    list.push(other(4, "keyboard", "com.ime", 5));
    list.push(other(5, "status_bar", "com.android.systemui", 6));
    rehash(&mut raw);
    raw
}

fn ids_of(frame: &Value) -> Vec<i64> {
    typed(frame).windows.iter().map(|w| w.id).collect()
}

#[test]
fn a_display_selection_is_an_id_active_or_all() {
    assert_eq!(DisplaySel::parse(None), Ok(None));
    assert_eq!(DisplaySel::parse(Some(&Value::Null)), Ok(None));
    assert_eq!(DisplaySel::parse(Some(&json!(3))), Ok(Some(DisplaySel::Id(3))));
    assert_eq!(DisplaySel::parse(Some(&json!("active"))), Ok(Some(DisplaySel::Active)));
    assert_eq!(DisplaySel::parse(Some(&json!("all"))), Ok(Some(DisplaySel::All)));
    for bad in [json!("main"), json!(1.5), json!(true), json!([0])] {
        let e = DisplaySel::parse(Some(&bad)).expect_err("not a display");
        assert!(e.contains("`active` or `all`"), "{bad}: {e}");
    }
}

#[test]
fn the_active_display_is_zero_while_it_has_focus_else_the_first_with_focus_else_the_first_active() {
    // `targetDisplayId`.
    assert_eq!(target_display(&typed(&two_displays(0))), 0);
    assert_eq!(target_display(&typed(&two_displays(1))), 1);
    let mut active_only = two_displays(1);
    for w in active_only["windows"].as_array_mut().expect("windows") {
        w["focused"] = json!(false);
    }
    assert_eq!(target_display(&typed(&active_only)), 1, "no focused window: the first display with an active one");
    // A focused window on display 2 wins over an active one on display 1; display 0 with either wins over both.
    let mut mixed = two_displays(1);
    for w in mixed["windows"].as_array_mut().expect("windows") {
        w["focused"] = json!(false);
        w["active"] = json!(w["id"] == 3);
    }
    mixed["windows"][4]["display"] = json!(2);
    mixed["windows"][4]["focused"] = json!(true);
    assert_eq!(target_display(&typed(&mixed)), 2);
    let mut none = two_displays(0);
    for w in none["windows"].as_array_mut().expect("windows") {
        (w["focused"], w["active"]) = (json!(false), json!(false));
    }
    assert_eq!(target_display(&typed(&none)), 0, "nothing focused or active: display 0");
    assert_eq!(target_display(&typed(&frame_of(vec![]))), 0);
}

#[test]
fn a_display_cut_has_the_windows_the_display_reads_as_the_reader_read_them() {
    let raw = two_displays(0);
    // Display 0 is focused: its own windows and display 1's keyboard and SystemUI window, in the frame's order.
    let zero = on_display(&raw, 0).expect("display 0");
    assert_eq!(ids_of(&zero), [1, 2, 4, 5]);
    assert_eq!(zero["view"], json!({"name": "raw", "display": 0, "api": null}));
    let (whole, cut) = (typed(&raw), typed(&zero));
    assert_eq!(cut.windows[0], whole.windows[0], "a window is the reader's, nodes and all");
    assert_eq!(cut.displays.iter().map(|d| d.id).collect::<Vec<_>>(), [0, 1], "the displays the windows are on");
    assert_eq!(cut.primary_window, Some(PrimaryWindow { window: 1, app: Some("com.example".into()) }));
    Frame::new(&zero).expect("a frame").verify().expect("its windows hash as written");
    // Display 1 takes its own windows only, and names its own app.
    let one = on_display(&raw, 1).expect("display 1");
    assert_eq!(ids_of(&one), [3, 4, 5]);
    assert_eq!(typed(&one).primary_window, Some(PrimaryWindow { window: 3, app: Some("com.other".into()) }));
    // With nothing focused or active on display 0, the overlays aren't pulled in.
    let mut idle = two_displays(1);
    idle["windows"][0]["focused"] = json!(false);
    assert_eq!(ids_of(&on_display(&idle, 0).expect("display 0")), [1, 2]);
    // A mistyped display, a view that is a view already and iOS's frames are refused.
    assert!(on_display(&raw, 7).expect_err("no display 7").contains("display 7 isn't one the frame has windows on (0, 1)"));
    assert!(on_display(&zero, 0).expect_err("a cut frame").contains("already the raw view"));
    let mut ios = raw.clone();
    ios["platform"] = json!("ios");
    assert!(on_display(&ios, 0).is_err());
}

#[test]
fn a_view_of_a_display_selection_is_the_cut_the_tree_or_the_frame_as_it_is() {
    let raw = two_displays(1);
    let key = |automobile, display| ViewKey { automobile, display };
    assert_eq!(view_of(&raw, key(false, DisplaySel::All), None), Ok(raw.clone()), "every display, no tree: nothing to do");
    assert_eq!(ids_of(&view_of(&raw, key(false, DisplaySel::Active), None).expect("a cut")), [3, 4, 5], "display 1 has the focus");
    assert_eq!(
        ids_of(&view_of(&raw, key(false, DisplaySel::Id(0)), None).expect("a cut")),
        [1, 2],
        "display 0 has none to pull overlays in"
    );
    let tree = view_of(&raw, key(true, DisplaySel::Active), Some(36)).expect("a tree");
    assert_eq!(tree["view"], json!({"name": "automobile", "display": 1, "api": 36}));
    assert_eq!(tree["primary_window"]["window"], 3);
    // Every display (#4552): the active one's tree, and the others' beside it, each a frame.
    let mut all = view_of(&raw, key(true, DisplaySel::All), Some(36)).expect("trees");
    let others = all.as_object_mut().expect("a frame").remove(OTHER_DISPLAYS);
    assert_eq!(all, tree);
    assert_eq!(others, Some(json!([automobile(&raw, 0, Some(36)).expect("display 0's")])));
    // No window in use, and display 0 not described: the lowest that is, not an error about display 0.
    let mut odd = raw.clone();
    odd["displays"].as_array_mut().expect("displays").retain(|d| d["id"] != 0);
    let windows = odd["windows"].as_array_mut().expect("windows");
    windows.retain(|w| w["display"] != 0);
    windows.iter_mut().for_each(|w| (w["focused"], w["active"]) = (json!(false), json!(false)));
    let all = view_of(&odd, key(true, DisplaySel::All), Some(36)).expect("a tree");
    assert_eq!((&all["view"]["display"], &all[OTHER_DISPLAYS]), (&json!(1), &json!([])));
}

#[test]
fn a_cut_frame_diffs_as_a_frame_and_a_receiver_keeps_the_displays_derived_fields() {
    let (first, mut changed) = (two_displays(0), two_displays(0));
    changed["windows"][0]["root"]["children"][0]["label"] = json!("Pay now");
    rehash(&mut changed);
    let cut = |raw: &Value, seq: u64| Frame::new(&with_seq(on_display(raw, 1).expect("cut"), seq)).expect("frame");
    // Display 0's window changed: display 1's cut shows nothing new but the read's seq.
    assert!(cut(&first, 1).diff(&cut(&changed, 2)).is_empty());
    // A receiver holding the cut of display 1 derives its primary window from display 1, not 0.
    let held = cut(&first, 1);
    assert_eq!(held.view_display(), Some(1));
    assert_eq!(held.to_value()["primary_window"]["window"], 3);
}

#[test]
fn what_a_view_leaves_out_of_covered_past_its_cap_is_counted_and_follows_in_its_diffs() {
    // 70 buttons a SystemUI node covers whole.
    let buttons = (0..70).map(|i| node(&format!("b{i}"), Some("x"), (i * 10, 1000, 10, 10), &["clickable"], vec![])).collect();
    let app = node("a", None, SCREEN, &[], buttons);
    let scrim = node("scrim", Some("Banner"), (0, 1000, 700, 10), &["clickable"], vec![]);
    let raw = frame_of(vec![
        window(1, "app", "com.example", 0, (true, true), SCREEN, Some(app)),
        window(2, "system", "com.android.systemui", 1, (false, false), (0, 1000, 700, 10), Some(scrim)),
    ]);
    let view = automobile(&raw, 0, Some(36)).expect("a view");
    assert_eq!(view["covered"].as_array().map(Vec::len), Some(MAX_COVERED), "the list is capped");
    assert_eq!(view["covered_omitted"], 70 - MAX_COVERED, "and says what it leaves out");
    assert!(automobile(&covered(), 0, None).expect("a view").get("covered_omitted").is_none(), "absent when it holds them all");
    let (more, fewer) = (view_at(&raw, 1), view_at(&covered(), 2));
    assert_eq!(consistent(&more, &fewer).covered_omitted, Some(0), "it goes in the diff that clears it");
    assert_eq!(consistent(&fewer, &view_at(&raw, 3)).covered_omitted, Some(70 - MAX_COVERED));
}

#[test]
fn the_named_nodes_a_covered_record_leaves_out_past_its_cap_are_counted() {
    // A panel a SystemUI node covers whole, with 70 named buttons in it: 71 named nodes, 64 kept.
    let buttons = (0..70).map(|i| node(&format!("b{i}"), Some("x"), (i * 10, 1000, 10, 10), &["clickable"], vec![])).collect();
    let panel = node("panel", Some("Panel"), (0, 1000, 700, 10), &["clickable"], buttons);
    let app = node("a", None, SCREEN, &[], vec![panel]);
    let scrim = node("scrim", Some("Banner"), (0, 1000, 700, 10), &["clickable"], vec![]);
    let raw = frame_of(vec![
        window(1, "app", "com.example", 0, (true, true), SCREEN, Some(app)),
        window(2, "system", "com.android.systemui", 1, (false, false), (0, 1000, 700, 10), Some(scrim)),
    ]);
    let record = automobile(&raw, 0, Some(36)).expect("a view")["covered"][0].clone();
    assert_eq!(record["node"], "panel", "{record}");
    assert_eq!(record["nodes"].as_array().map(Vec::len), Some(MAX_COVERED_NODES));
    assert_eq!(record["nodes_omitted"], 71 - MAX_COVERED_NODES);
    // A record that holds all of its named nodes says nothing of the kind.
    let mut hidden = covered();
    hidden["windows"][0]["root"]["children"][0]["bounds"] = bounds((0, 1000, 100, 100));
    assert!(automobile(&hidden, 0, Some(36)).expect("a view")["covered"][0].get("nodes_omitted").is_none());
}
