//! AutoMobile's own expectations, ported from
//! `ondevice/android/control-proxy/src/test/kotlin/dev/jasonpearson/automobile/ctrlproxy/`
//! (`ViewHierarchyExtractor{BaselineWrapperPruning,WrapperPruningFixtures,Filtering,
//! OverlayOcclusion,SpatialOcclusion,PrimaryWindow}Test.kt`): the same input hierarchy keeps the
//! same nodes. AutoMobile's `UIElementInfo` fields are written as simee's reader sends them
//! (`native.text`, `native.desc`, `native.resource-id`, `native.flags`...).

use serde_json::{Value, json};

use super::*;
use crate::{A11yNode, Bounds, Role};

const ON: Rules = Rules { prune_wrappers: true };
const OFF: Rules = Rules { prune_wrappers: false };
const BASELINE: [&str; 4] = ["select", "clear_selection", "accessibility_focus", "clear_accessibility_focus"];

fn b(l: i32, t: i32, r: i32, bottom: i32) -> Option<Bounds> {
    Some(Bounds::from_corners(l, t, r, bottom))
}

/// A node with nothing of its own but `bounds`.
fn bare(bounds: Option<Bounds>, children: Vec<A11yNode>) -> A11yNode {
    let mut n = A11yNode::new(Role::Group);
    n.bounds = bounds;
    n.children = children;
    n
}

/// `UIElementInfo(actions = baseline, children = ...)`: a baseline wrapper.
fn baseline(children: Vec<A11yNode>) -> A11yNode {
    let mut n = bare(None, children);
    n.actions = BASELINE.iter().map(|a| (*a).to_owned()).collect();
    n
}

fn with(mut n: A11yNode, field: &str, value: Value) -> A11yNode {
    n.native.insert(field.to_owned(), value);
    n
}

fn text(t: &str) -> A11yNode {
    with(A11yNode::new(Role::Text), "text", json!(t))
}

fn id(rid: &str, bounds: Option<Bounds>, children: Vec<A11yNode>) -> A11yNode {
    let mut n = with(bare(bounds, children), "resource-id", json!(rid));
    n.identifier = Some(rid.to_owned());
    n
}

fn flagged(n: A11yNode, flags: &[&str]) -> A11yNode {
    with(n, "flags", json!(flags))
}

fn ids(n: &A11yNode) -> Vec<String> {
    n.identifier.iter().cloned().chain(n.children.iter().flat_map(ids)).collect()
}

fn walk_count(nodes: &[A11yNode]) -> usize {
    nodes.iter().map(A11yNode::count).sum()
}

// ---- ViewHierarchyExtractorBaselineWrapperPruningTest -----------------------------------------

#[test]
fn off_keeps_a_baseline_wrapper_and_an_empty_baseline_leaf() {
    let wrapper = baseline(vec![text("Label"), baseline(vec![])]);
    assert_eq!(optimize(wrapper.clone(), OFF), [wrapper]);
}

#[test]
fn on_promotes_the_text_child_and_drops_an_empty_baseline_leaf() {
    let wrapper = baseline(vec![text("Label"), baseline(vec![])]);
    assert_eq!(optimize(wrapper, ON), [text("Label")]);
    assert!(optimize(baseline(vec![]), ON).is_empty());
}

#[test]
fn on_ignores_each_baseline_action_alone_and_no_actions() {
    for action in BASELINE {
        let mut n = bare(None, vec![]);
        n.actions = vec![action.to_owned()];
        assert!(optimize(n, ON).is_empty(), "{action}");
    }
    assert!(optimize(bare(None, vec![]), ON).is_empty());
}

#[test]
fn on_keeps_an_accessibility_focused_baseline_leaf_and_its_parent() {
    let focused = flagged(baseline(vec![]), &["accessibility_focused"]);
    assert_eq!(optimize(focused.clone(), ON), std::slice::from_ref(&focused));
    let wrapper = id("wrapper", None, vec![focused]);
    let mut wrapper = wrapper;
    wrapper.actions = BASELINE.iter().map(|a| (*a).to_owned()).collect();
    assert_eq!(optimize(wrapper.clone(), ON), [wrapper]);
}

#[test]
fn on_keeps_every_real_action_beside_the_baseline_ones() {
    for action in ["click", "scroll_forward", "set_text"] {
        let mut wrapper = baseline(vec![text("Action child")]);
        wrapper.actions.push(action.to_owned());
        assert_eq!(optimize(wrapper.clone(), ON), [wrapper], "{action}");
    }
    // An action AutoMobile doesn't name (simee's reader sends `custom:` and the newer ones) is
    // dropped there, so it keeps nothing.
    for action in ["custom:Archive", "show_on_screen", "scroll_down"] {
        let mut leaf = bare(None, vec![]);
        leaf.actions = vec![action.to_owned()];
        assert!(optimize(leaf, ON).is_empty(), "{action}");
    }
}

#[test]
fn on_keeps_a_node_with_counted_extras() {
    // The reader sets `extras` for the extras AutoMobile counts (not SPANS_, not a "0" bitmask).
    let wrapper = flagged(baseline(vec![text("Extra child")]), &["extras"]);
    assert_eq!(optimize(wrapper.clone(), ON), [wrapper]);
}

#[test]
fn on_never_drops_or_flattens_a_node_a_selector_can_name_or_a_tap_can_reach() {
    type Mark = Box<dyn Fn(A11yNode) -> A11yNode>;
    let marks: Vec<(&str, Mark)> = vec![
        ("resource-id", Box::new(|n| with(n, "resource-id", json!("app:id/row")))),
        ("text", Box::new(|n| with(n, "text", json!("Label")))),
        ("content-desc", Box::new(|n| with(n, "desc", json!("Close")))),
        ("unique-id", Box::new(|n| with(n, "unique_id", json!("u1")))),
        ("state-description", Box::new(|n| with(n, "state_description", json!("On")))),
        (
            "hint-text",
            Box::new(|mut n| {
                n.hint = Some("Search".into());
                n
            }),
        ),
        ("scrollable", Box::new(|n| flagged(n, &["scrollable"]))),
        ("focusable", Box::new(|n| flagged(n, &["focusable"]))),
        ("checkable", Box::new(|n| flagged(n, &["checkable"]))),
        ("clickable flag", Box::new(|n| flagged(n, &["clickable"]))),
        ("long-clickable flag", Box::new(|n| flagged(n, &["long_clickable"]))),
        (
            "click action",
            Box::new(|mut n| {
                n.actions.push("click".into());
                n
            }),
        ),
        (
            "long-click action",
            Box::new(|mut n| {
                n.actions.push("long_click".into());
                n
            }),
        ),
    ];
    for (name, mark) in marks {
        let leaf = mark(baseline(vec![]));
        assert_eq!(optimize(leaf.clone(), ON), [leaf], "{name} leaf");
        let parent = mark(baseline(vec![baseline(vec![]), text("x")]));
        let kept = optimize(parent.clone(), ON);
        assert_eq!(kept.len(), 1, "{name}");
        assert_eq!(kept[0].children, [text("x")], "{name} parent keeps the text child");
        assert_eq!(A11yNode { children: vec![], ..kept[0].clone() }, A11yNode { children: vec![], ..parent }, "{name}");
    }
}

#[test]
fn a_window_root_keeps_its_bounds_while_its_baseline_wrappers_are_pruned() {
    let mut root = baseline(vec![baseline(vec![text("Label")]), baseline(vec![])]);
    root.bounds = b(0, 0, 1080, 2400);
    let pruned = optimize_window_root(root.clone(), ON).expect("root");
    assert_eq!(pruned, A11yNode { children: vec![text("Label")], ..root.clone() });
    // Without pruning the window root is optimized like any node.
    assert_eq!(optimize_window_root(root.clone(), OFF).map(|r| vec![r]), Some(optimize(root, OFF)));
}

#[test]
fn an_interactive_baseline_only_parent_keeps_its_text_child() {
    let wrapper = flagged(baseline(vec![text("Tab label")]), &["clickable"]);
    assert_eq!(optimize(wrapper.clone(), ON), [wrapper]);
}

#[test]
fn rules_follow_the_api_level() {
    assert_eq!(Rules::for_api(Some(29)), OFF);
    assert_eq!(Rules::for_api(Some(30)), ON);
    assert_eq!(Rules::for_api(Some(36)), ON);
    assert_eq!(Rules::for_api(None), ON, "unknown: the API 30+ rules");
}

// ---- ViewHierarchyExtractorWrapperPruningFixturesTest -----------------------------------------

/// An AutoMobile wire node as simee's reader would send it.
fn from_automobile(n: &Value) -> A11yNode {
    let o = n.as_object().expect("node");
    let mut node = A11yNode::new(Role::Group);
    if let Some(r) = o.get("bounds") {
        let c = |k: &str| r[k].as_i64().expect("bound") as i32;
        node.bounds = b(c("left"), c("top"), c("right"), c("bottom"));
    }
    let mut flags = Vec::new();
    for (wire, flag) in [
        ("clickable", "clickable"),
        ("focusable", "focusable"),
        ("scrollable", "scrollable"),
        ("long-clickable", "long_clickable"),
        ("checkable", "checkable"),
        ("checked", "checked"),
        ("selected", "selected"),
        ("focused", "focused"),
        ("accessibility-focused", "accessibility_focused"),
    ] {
        if o.get(wire).and_then(Value::as_str) == Some("true") {
            flags.push(flag);
        }
    }
    // The reader's `extras` flag, by the rule SimeeUi.countedExtras applies on the device.
    let counted = o.get("extras").and_then(Value::as_object).is_some_and(|e| {
        e.iter().any(|(k, v)| {
            !k.starts_with("androidx.view.accessibility.AccessibilityNodeInfoCompat.SPANS_")
                && !(k == "androidx.view.accessibility.AccessibilityNodeInfoCompat.BOOLEAN_PROPERTY_KEY" && v == "0")
        })
    });
    if counted {
        flags.push("extras");
    }
    node.native.insert("flags".into(), json!(flags));
    for (wire, native) in [("text", "text"), ("content-desc", "desc"), ("resource-id", "resource-id"), ("pane-title", "pane_title")] {
        if let Some(v) = o.get(wire) {
            node.native.insert(native.into(), v.clone());
        }
    }
    if o.contains_key("collection-info") {
        node.native.insert("collection".into(), json!({}));
    }
    node.identifier = o.get("resource-id").and_then(Value::as_str).map(str::to_owned);
    node.actions = o.get("actions").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    node.children = match o.get("node") {
        Some(Value::Array(a)) => a.iter().map(from_automobile).collect(),
        Some(c @ Value::Object(_)) => vec![from_automobile(c)],
        _ => vec![],
    };
    node
}

fn fixture(api: u32) -> Vec<A11yNode> {
    let text = match api {
        30 => include_str!("../testdata/automobile-wrapper-pruning/a30-off.json"),
        31 => include_str!("../testdata/automobile-wrapper-pruning/a31-off.json"),
        32 => include_str!("../testdata/automobile-wrapper-pruning/a32-off.json"),
        33 => include_str!("../testdata/automobile-wrapper-pruning/a33-off.json"),
        34 => include_str!("../testdata/automobile-wrapper-pruning/a34-off.json"),
        35 => include_str!("../testdata/automobile-wrapper-pruning/a35-off.json"),
        36 => include_str!("../testdata/automobile-wrapper-pruning/a36-off.json"),
        _ => unreachable!(),
    };
    let v: Value = serde_json::from_str(text).expect("json");
    match &v["hierarchy"]["node"] {
        Value::Array(a) => a.iter().map(from_automobile).collect(),
        one => vec![from_automobile(one)],
    }
}

/// AutoMobile's captures on API 30-36 with pruning forced off, replayed with pruning: the window
/// roots' node counts AutoMobile pins (API 34-36: exactly what the device gave with pruning on).
#[test]
fn automobiles_api_30_to_36_captures_replay_to_its_pinned_counts() {
    for (api, before, replayed) in [(30, 66, 44), (31, 67, 46), (32, 45, 29), (33, 45, 30), (34, 48, 33), (35, 49, 34), (36, 49, 34)] {
        let roots = fixture(api);
        assert_eq!(walk_count(&roots), before, "API {api} as captured");
        let after: Vec<A11yNode> = roots.into_iter().filter_map(|r| optimize_window_root(r, ON)).collect();
        assert_eq!(walk_count(&after), replayed, "API {api} replayed");
    }
}

// ---- ViewHierarchyExtractorFilteringTest ------------------------------------------------------

#[test]
fn a_zero_area_parent_stays_for_a_child_with_area() {
    let child = with(bare(b(0, 100, 1080, 200), vec![]), "text", json!("Visible child"));
    let parent = bare(b(0, 0, 0, 0), vec![child.clone()]);
    assert_eq!(extract(&parent, None, ON).expect("kept").children, [child]);
}

#[test]
fn a_zero_area_subtree_without_a_child_with_area_goes() {
    let parent = bare(b(0, 0, 0, 0), vec![with(bare(b(0, 0, 0, 0), vec![]), "text", json!("x"))]);
    assert_eq!(extract(&parent, None, ON), None);
}

#[test]
fn offscreen_filtering_needs_a_screen_size_and_ignores_visible_to_user() {
    for screen in [Some((100, 200)), None, Some((0, 200))] {
        let offscreen = with(bare(b(10, 201, 40, 240), vec![]), "text", json!("Offscreen row"));
        let invisible = flagged(with(bare(b(10, 20, 40, 60), vec![]), "text", json!("Visible row")), &["enabled"]);
        let root = bare(b(0, 0, 100, 200), vec![offscreen, invisible]);
        let kept = extract(&root, screen, ON).expect("root");
        let texts: Vec<&str> = kept.children.iter().filter_map(|c| c.native["text"].as_str()).collect();
        assert!(texts.contains(&"Visible row"), "not visible_to_user, kept");
        let filtered = screen.is_some_and(|(w, h)| w > 0 && h > 0);
        assert_eq!(texts.contains(&"Offscreen row"), !filtered, "{screen:?}");
    }
}

#[test]
fn a_leaf_with_nothing_of_its_own_goes_at_extraction() {
    let root = bare(
        b(0, 0, 100, 100),
        vec![bare(b(0, 0, 10, 10), vec![]), flagged(bare(b(0, 10, 10, 20), vec![]), &["clickable"]), text("Some text")],
    );
    let mut root = root;
    root.children[2].bounds = b(0, 20, 10, 30);
    assert_eq!(extract(&root, None, ON).expect("root").children.len(), 2);
}

// ---- ViewHierarchyExtractorOverlayOcclusionTest / SpatialOcclusionTest ------------------------

fn window(id: i64, layer: i64, tree: A11yNode, bounds: Option<Bounds>) -> Captured {
    Captured { id, layer, keyboard: false, bounds, tree }
}

/// The clipboard overlay's root and labeled `clipboard_ui`.
fn clipboard_overlay() -> A11yNode {
    let ui = with(id("com.android.systemui:id/clipboard_ui", b(0, 136, 1080, 1517), vec![]), "desc", json!("Clipboard"));
    bare(b(0, 0, 1080, 2400), vec![ui])
}

#[test]
fn the_clipboard_overlay_clips_every_occluder_to_its_window_and_keeps_visible_app_content() {
    let discover = with(bare(b(43, 314, 319, 398), vec![]), "text", json!("Discover"));
    let bottom = with(bare(b(58, 2253, 197, 2295), vec![]), "text", json!("Discover"));
    let app = bare(
        b(0, 0, 1080, 2400),
        vec![
            discover.clone(),
            bottom.clone(),
            id("covered", b(138, 1322, 264, 1448), vec![]),
            id("partial", b(0, 136, 1080, 1517), vec![]),
        ],
    );
    let mut windows = [window(420, 0, app, None), window(423, 3, clipboard_overlay(), b(0, 1291, 295, 1543))];
    occlude(&mut windows);
    let app = &windows[0].tree;
    assert_eq!(app.children[..2], [discover, bottom]);
    assert_eq!(ids(app), ["partial"], "covered goes, partial stays");
    assert_eq!(windows[1].tree, clipboard_overlay(), "the overlay keeps its own nodes");
}

#[test]
fn a_full_screen_overlay_hides_app_content() {
    let app = bare(b(0, 0, 1080, 2400), vec![with(bare(b(43, 314, 319, 398), vec![]), "text", json!("Discover"))]);
    for bounds in [b(0, 0, 1080, 2400), None, b(0, 0, 0, 0)] {
        let mut windows = [window(420, 0, app.clone(), None), window(423, 3, clipboard_overlay(), bounds)];
        occlude(&mut windows);
        assert!(windows[0].tree.children.is_empty(), "{bounds:?}: unavailable window bounds clip nothing");
    }
}

#[test]
fn an_occluder_wholly_outside_its_window_covers_nothing() {
    let target = with(bare(b(43, 314, 319, 398), vec![]), "text", json!("Discover"));
    let app = bare(b(0, 0, 1080, 2400), vec![target.clone()]);
    let mut windows = [window(420, 0, app, None), window(423, 3, target.clone(), b(0, 1291, 295, 1543))];
    occlude(&mut windows);
    assert_eq!(windows[0].tree.children, [target]);
}

#[test]
fn clipped_occlusion_keeps_the_95_percent_threshold() {
    let app = bare(
        b(0, 0, 1080, 2400),
        vec![id("95-percent", b(200, 1291, 300, 1543), vec![]), id("94-percent", b(201, 1291, 301, 1543), vec![])],
    );
    let mut windows = [window(420, 0, app, None), window(423, 3, clipboard_overlay(), b(0, 1291, 295, 1543))];
    occlude(&mut windows);
    assert_eq!(ids(&windows[0].tree), ["94-percent"]);
}

#[test]
fn a_hidden_window_root_keeps_its_children() {
    let root = id("root-window", b(0, 0, 100, 100), vec![id("root-child", b(98, 98, 100, 100), vec![])]);
    let mut windows = [window(1, 0, root, None), window(2, 1, id("occluding-root", b(0, 0, 98, 98), vec![]), None)];
    occlude(&mut windows);
    assert_eq!(ids(&windows[0].tree), ["root-window", "root-child"]);
}

#[test]
fn nodes_of_one_window_never_occlude_each_other() {
    let root = bare(
        None,
        vec![
            id("target-parent", None, vec![id("header-target", b(0, 0, 100, 100), vec![])]),
            id("occluder-parent", None, vec![id("content-node", b(0, 0, 100, 100), vec![])]),
        ],
    );
    let mut windows = [window(1, 0, root.clone(), None)];
    occlude(&mut windows);
    assert_eq!(windows[0].tree, root);
}

#[test]
fn equal_layer_windows_occlude_by_order() {
    let app = id("app-root", b(0, 0, 100, 100), vec![id("app-child", b(0, 0, 100, 100), vec![])]);
    let overlay = id("overlay-root", b(0, 0, 100, 100), vec![id("overlay-child", b(0, 0, 100, 100), vec![])]);
    let mut windows = [window(1, 0, app, None), window(2, 0, overlay, None)];
    occlude(&mut windows);
    // Ordered app-root, overlay-root, app-child, overlay-child: app-child is covered by
    // overlay-child after it; overlay-child has nothing after it.
    assert_eq!(ids(&windows[0].tree), ["app-root"]);
    assert_eq!(ids(&windows[1].tree), ["overlay-root", "overlay-child"]);
}

#[test]
fn a_keyboard_window_never_occludes_the_app() {
    let app = id(
        "app-root",
        b(0, 0, 1080, 2410),
        vec![id("toolbar", b(0, 172, 1080, 400), vec![]), id("composer", b(0, 1200, 1080, 1340), vec![])],
    );
    let mut ime = window(108, 5, id("ime-wrapper", b(0, 172, 1080, 2410), vec![]), None);
    ime.keyboard = true;
    let mut windows = [window(116, 0, app.clone(), None), ime];
    occlude(&mut windows);
    assert_eq!(windows[0].tree, app);
    // Typed as an application window, the same rectangle hides what is behind it.
    let app = id("app-root", b(0, 0, 1280, 2856), vec![id("bottom-item", b(0, 1400, 1280, 2800), vec![])]);
    let mut windows = [window(46, 0, app, None), window(31, 1, id("keyboard", b(0, 1395, 1280, 2856), vec![]), None)];
    occlude(&mut windows);
    assert_eq!(ids(&windows[0].tree), ["app-root"]);
}

#[test]
fn the_union_area_is_the_sweep_automobile_runs() {
    let rects = [(0, 0, 10, 10), (5, 5, 15, 15), (20, 0, 30, 5), (0, 0, 10, 10)];
    assert_eq!(union_area(&rects, None), 100 + 100 - 25 + 50);
    assert_eq!(union_area(&[], None), 0);
    // It stops at the first column step that reaches the cap.
    assert_eq!(union_area(&[(0, 0, 10, 10)], Some(50)), 100);
    assert_eq!(union_area(&[(0, 0, 5, 10), (5, 0, 10, 10)], Some(50)), 50);
}

// ---- ViewHierarchyExtractorPrimaryWindowTest --------------------------------------------------

fn meta(id: i64, kind: &str, layer: i64, has_root: bool, focused: bool, active: bool) -> WindowMeta {
    WindowMeta { id, app: kind == "app", keyboard: kind == "ime", layer, has_root, focused, active }
}

#[test]
fn the_primary_window_is_automobiles() {
    // A focused application window over a higher system window, with or without its root.
    assert_eq!(primary_window(&[meta(10, "app", 1, true, true, true), meta(20, "system", 5, true, false, false)]), Some(10));
    assert_eq!(primary_window(&[meta(10, "app", 1, false, true, true), meta(20, "system", 5, true, false, false)]), Some(10));
    // A system window with focus: the caller's active-window fallback.
    assert_eq!(primary_window(&[meta(10, "app", 1, true, false, false), meta(20, "system", 5, true, true, true)]), None);
    // No focus anywhere: the active app, else the topmost app with content.
    assert_eq!(primary_window(&[meta(10, "app", 1, true, false, true), meta(11, "app", 2, true, false, false)]), Some(10));
    assert_eq!(primary_window(&[meta(10, "app", 1, true, false, false), meta(11, "app", 2, false, false, false)]), Some(10));
    // The keyboard owns focus: the app under it.
    assert_eq!(primary_window(&[meta(42, "app", 1, true, false, true), meta(7, "ime", 3, true, true, false)]), Some(42));
    // A keyboard without a root doesn't count.
    assert_eq!(primary_window(&[meta(42, "app", 1, true, false, false), meta(7, "ime", 3, false, true, false)]), None);
    // A status bar alone.
    assert_eq!(primary_window(&[meta(5, "system", 9, true, true, true)]), None);
}
