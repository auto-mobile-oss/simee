//! Readings over AutoMobile's share sheet captures (`ondevice/test/fixtures/shareSheet/`, captured
//! on API 30, 34 and 37 emulators and iOS 26.5 and 27 simulators). The cases follow its
//! `ShareSheet.test.ts` and `ShareSheet.ios.test.ts`: the readings only, with no taps or swipes.
//!
//! A capture is an MCP answer, its `content[0].text` the JSON of `viewHierarchy` in AutoMobile's
//! own keys, which no simee reader takes. [`frame`] puts each field where simee's readers put it:
//! ids in `identifier`, `native.flags`, `native.collection_item`, `native.package` and the node's
//! `actions`, and one window per root with the package its `windowId` names.

#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;

fn capture(file: &str) -> Value {
    let path = format!("{}/../../ondevice/test/fixtures/shareSheet/{file}", env!("CARGO_MANIFEST_DIR"));
    let answer: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let text = answer["content"][0]["text"].as_str().unwrap();
    serde_json::from_str::<Value>(text).unwrap()["viewHierarchy"].clone()
}

/// A node's attributes: flat on Android, under `$` on iOS.
fn attrs(v: &Value) -> &Value {
    v.get("$").unwrap_or(v)
}

fn attrs_mut(v: &mut Value) -> &mut Value {
    if v.get("$").is_some() { &mut v["$"] } else { v }
}

fn kids(v: &Value) -> Vec<&Value> {
    match v.get("node") {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(o @ Value::Object(_)) => vec![o],
        _ => Vec::new(),
    }
}

fn truthy(v: &Value, key: &str) -> bool {
    matches!(attrs(v).get(key), Some(Value::Bool(true))) || attrs(v).get(key).and_then(Value::as_str) == Some("true")
}

fn node(v: &Value, path: &str, package: Option<&str>) -> Value {
    let a = attrs(v);
    let s = |k: &str| a.get(k).and_then(Value::as_str);
    let hidden = a.get("visible-to-user") == Some(&json!(false)) || a.get("visible-to-user") == Some(&json!("false"));
    let mut flags = Vec::new();
    for (key, flag) in [("clickable", "clickable"), ("long-clickable", "long_clickable")] {
        if truthy(v, key) {
            flags.push(flag);
        }
    }
    if !hidden {
        flags.push("visible_to_user");
    }
    let mut native = serde_json::Map::new();
    if a.get("visible-to-user").is_some() {
        native.insert("flags".into(), json!(flags));
    }
    for (from, to) in [("text", "text"), ("content-desc", "desc"), ("class", "class")] {
        if let Some(t) = s(from) {
            native.insert(to.into(), json!(t));
        }
    }
    if let Some(p) = package {
        native.insert("package".into(), json!(p));
    }
    if let Some(row) = a.get("collection-row-index").and_then(Value::as_u64) {
        let column = a.get("collection-column-index").and_then(Value::as_u64).unwrap_or(0);
        native.insert("collection_item".into(), json!({"row": row, "column": column}));
    }
    let mut actions: Vec<Value> = a.get("actions").and_then(Value::as_array).cloned().unwrap_or_default();
    if truthy(v, "clickable") && !actions.contains(&json!("click")) {
        actions.push(json!("click"));
    }
    let [l, t, r, b] = a["bounds"].as_array().map_or([0; 4], |b| [0, 1, 2, 3].map(|i| b[i].as_i64().unwrap()));
    let children: Vec<Value> = kids(v).iter().enumerate().map(|(i, k)| node(k, &format!("{path}.{i}"), package)).collect();
    json!({"key": path, "role": "group", "label": s("text").or(s("content-desc")), "identifier": s("resource-id"),
        "bounds": {"x": l, "y": t, "width": (r - l).max(0), "height": (b - t).max(0)}, "actions": actions, "native": native, "children": children})
}

fn frame(hierarchy: &Value, platform: &str) -> ObserveFrame {
    let packages: std::collections::HashMap<i64, String> = hierarchy["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| Some((w["id"].as_i64()?, w["packageName"].as_str()?.to_owned())))
        .collect();
    let windows: Vec<Value> = kids(&hierarchy["hierarchy"])
        .into_iter()
        .enumerate()
        .map(|(i, root)| {
            let package = attrs(root).get("windowId").and_then(Value::as_i64).and_then(|id| packages.get(&id)).cloned();
            let app = package.clone().or_else(|| hierarchy["packageName"].as_str().map(str::to_owned));
            json!({"id": i, "kind": "app", "app": app, "bounds": {"x": 0, "y": 0, "width": 1080, "height": 2400}, "display": 0, "layer": 0,
                "active": true, "focused": true, "pip": false, "hash": "h", "root": node(root, &format!("{i}"), None)})
        })
        .collect();
    let v = json!({"wire": 1, "frame": "observe", "platform": platform, "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "test",
        "read_ms": 1, "displays": [], "windows": windows});
    ObserveFrame::from_value(&v).unwrap()
}

fn android(file: &str) -> ObserveFrame {
    frame(&capture(file), "android")
}

fn ios(file: &str) -> ObserveFrame {
    frame(&capture(file), "ios")
}

/// The first node of a capture that `pick` takes.
fn find<'a>(v: &'a mut Value, pick: &dyn Fn(&Value) -> bool) -> Option<&'a mut Value> {
    if pick(attrs(v)) {
        return Some(v);
    }
    match v.get_mut("node")? {
        Value::Array(a) => a.iter_mut().find_map(|k| find(k, pick)),
        o => find(o, pick),
    }
}

fn node_with_id<'a>(h: &'a mut Value, rid: &str) -> &'a mut Value {
    find(&mut h["hierarchy"], &|a| a["resource-id"] == rid).unwrap()
}

fn summary(sheet: &Sheet) -> Vec<(&str, TargetKind)> {
    sheet.targets.iter().map(|t| (t.label.as_str(), t.kind)).collect()
}

use TargetKind::{Action, App, Direct};

// --- ShareSheet.test.ts: "Android share sheet" ---

#[test]
fn api_30_lists_the_legacy_chooser_targets() {
    let sheet = detect_sheet(&android("android11-chooser-observe.json")).unwrap();
    assert_eq!(sheet.kind, SheetKind::AndroidLegacy);
    assert_eq!(summary(&sheet), [("Copy", Action), ("AutoMobile Share Sink", App), ("Bluetooth", App), ("Gmail", App), ("Messages", App)]);
    // A row's label is its second line; the title is the first.
    assert_eq!(sheet.targets[1].title, "AutoMobile Playground");
    // The legacy capture reports no collection indices.
    assert!(sheet.targets.iter().all(|t| t.position.is_none()));
    assert!(sheet.targets.iter().all(|t| t.bounds.width > 0 && t.bounds.height > 0));
}

#[test]
fn api_34_lists_the_intentresolver_targets_with_their_collection_rows() {
    let sheet = detect_sheet(&android("android14-intentresolver-observe.json")).unwrap();
    assert_eq!(sheet.kind, SheetKind::AndroidIntentresolver);
    assert_eq!(
        summary(&sheet),
        [
            ("Copy", Action),
            ("Nearby Share", App),
            ("AutoMobile Share Sink", App),
            ("Chrome", App),
            ("Copy to clipboard", App),
            ("Drive", App)
        ]
    );
    let positions: Vec<Option<(u32, u32)>> = sheet.targets.iter().take(3).map(|t| t.position.map(|p| (p.row, p.column))).collect();
    // API 34 indexes the whole grid line.
    assert_eq!(positions, [None, Some((2, 0)), Some((2, 0))]);
    assert!(sheet.collapsed);
}

#[test]
fn api_37_collapsed_has_the_suggested_strip_and_offers_to_expand() {
    let sheet = detect_sheet(&android("android37-intentresolver-collapsed-observe.json")).unwrap();
    assert_eq!(sheet.kind, SheetKind::AndroidIntentresolver);
    assert!(sheet.collapsed);
    let strip: Vec<&str> = sheet.targets.iter().filter(|t| t.suggested).map(|t| t.label.as_str()).collect();
    assert_eq!(strip, ["Quick Share", "AutoMobile Share Sink", "Chrome", "Gemini", "Copy to clipboard"]);
    assert_eq!(sheet.targets[0].label, "Copy text");
    assert_eq!(sheet.targets[0].kind, Action);
    assert!(!sheet.targets[0].suggested && sheet.targets[0].position.is_none());
}

#[test]
fn api_37_expanded_lists_the_full_list_with_each_cells_index() {
    let sheet = detect_sheet(&android("android37-intentresolver-expanded-observe.json")).unwrap();
    assert!(!sheet.collapsed);
    let messages = sheet.targets.iter().find(|t| t.label == "Messages").unwrap();
    assert_eq!(messages.position, Some(Position { row: 3, column: 2 }));
    assert_eq!(messages.kind, App);
    // The full list repeats the suggested apps, in cells of its own.
    let chrome: Vec<bool> = sheet.targets.iter().filter(|t| t.label == "Chrome").map(|t| t.suggested).collect();
    assert_eq!(chrome, [true, false]);
    assert!(sheet.targets.iter().filter(|t| !t.suggested && t.kind != Action).all(|t| t.position.is_some()));
}

#[test]
fn a_labeled_legacy_slot_with_no_menu_is_a_direct_share() {
    let mut h = capture("android11-chooser-observe.json");
    let mut contact = find(&mut h["hierarchy"], &|a| a["text"] == "Messages").unwrap().clone();
    contact["text"] = json!("Sample contact");
    find(&mut h["hierarchy"], &|a| a["view-id"] == "s2-0c82cec033a7cf13-1").unwrap()["node"] = json!([contact]);
    let sheet = detect_sheet(&frame(&h, "android")).unwrap();
    assert!(summary(&sheet).contains(&("Sample contact", Direct)));
}

#[test]
fn a_row_names_its_app_only_when_one_package_is_on_it() {
    let nearby = |h: &Value| detect(&frame(h, "android")).unwrap().into_iter().find(|t| t.label == "Nearby Share").unwrap();
    let mut h = capture("android14-intentresolver-observe.json");
    assert_eq!(nearby(&h).app_id, None);
    // Row 2's first item is Nearby Share; its icon is the first `android:id/icon` below it.
    let item = find(&mut h["hierarchy"], &|a| a["resource-id"] == "android:id/item").unwrap();
    attrs_mut(&mut item["node"][0])["resource-id"] = json!("com.example.nearby:id/icon");
    let one = nearby(&h);
    assert_eq!(one.app_id.as_deref(), Some("com.example.nearby"));
    let item = find(&mut h["hierarchy"], &|a| a["resource-id"] == "android:id/item").unwrap();
    attrs_mut(item)["resource-id"] = json!("com.example.other:id/item");
    assert_eq!(nearby(&h).app_id, None, "two packages name no app");
}

#[test]
fn a_view_resolver_that_only_looks_like_a_chooser_is_not_a_share_sheet() {
    let mut h = capture("android11-chooser-observe.json");
    assert!(detect(&frame(&h, "android")).is_some());
    // ACTION_VIEW's resolver has the list but a button bar where the chooser has its header.
    node_with_id(&mut h, "android:id/chooser_copy_button")["resource-id"] = json!("android:id/button_once");
    assert!(detect(&frame(&h, "android")).is_none());
    assert!(detect_sheet(&frame(&h, "android")).is_none());
}

#[test]
fn a_hidden_list_or_a_foreign_window_is_not_a_share_sheet() {
    let mut h = capture("android14-intentresolver-observe.json");
    node_with_id(&mut h, "android:id/resolver_list")["visible-to-user"] = json!(false);
    assert!(detect(&frame(&h, "android")).is_none());
    let mut h = capture("android14-intentresolver-observe.json");
    h["windows"] = json!([]);
    h["packageName"] = json!("com.example.app");
    assert!(detect(&frame(&h, "android")).is_none());
}

#[test]
fn a_frame_with_no_windows_has_no_sheet() {
    let mut f = android("android14-intentresolver-observe.json");
    f.windows.clear();
    assert_eq!(detect(&f), None);
}

// --- ShareSheet.ios.test.ts ---

#[test]
fn ios_26_lists_the_activity_view_controller_targets() {
    let sheet = detect_sheet(&ios("ios26-activityviewcontroller-observe.json")).unwrap();
    assert_eq!(sheet.kind, SheetKind::IosActivityViewController);
    assert_eq!(summary(&sheet), [("Reminders", App), ("Playground", App), ("More", Action), ("Copy", Action), ("Save to Files", Action)]);
    // The publisher line ("Apple Inc") is not a label.
    assert!(sheet.targets.iter().all(|t| t.label == t.title));
    assert_eq!(sheet.targets[1].bounds, Bounds::from_corners(115, 602, 197, 724));
}

#[test]
fn ios_27_lists_app_cells_whose_title_is_their_own_text() {
    let sheet = detect_sheet(&ios("ios27-activityviewcontroller-observe.json")).unwrap();
    assert_eq!(summary(&sheet), [("Reminders", App), ("Playground", App), ("More", Action), ("Copy", Action), ("Save to Files", Action)]);
}

/// iOS 27.2's cells are a collection's, and their titles sit a view deeper.
#[test]
fn ios_27_2_lists_a_collection_s_cells() {
    let frame: ObserveFrame = serde_json::from_str(include_str!("ios27.2-observe.json")).unwrap();
    let sheet = detect_sheet(&frame).unwrap();
    assert_eq!(
        summary(&sheet),
        [
            ("News", App),
            ("Reminders", App),
            ("Safari", App),
            ("More", Action),
            ("Copy", Action),
            ("Add to Bookmarks", Action),
            ("Add to Reading List", Action),
            ("View More", Action),
        ]
    );
    assert!(sheet.targets.iter().all(|t| !t.off_screen) && sheet.outside.is_some());
}

#[test]
fn the_shared_text_preview_is_not_a_target() {
    for file in ["ios26-activityviewcontroller-observe.json", "ios27-activityviewcontroller-observe.json"] {
        assert!(detect(&ios(file)).unwrap().iter().all(|t| t.label != "AutoMobile share sheet demo"));
    }
}

#[test]
fn ios_without_the_remote_container_has_no_sheet() {
    let mut h = capture("ios26-activityviewcontroller-observe.json");
    attrs_mut(find(&mut h["hierarchy"], &|a| a["resource-id"] == "ShareSheet.RemoteContainerView").unwrap())["resource-id"] =
        json!("Other");
    assert_eq!(detect(&frame(&h, "ios")), None);
    // An Android capture read as iOS has none either.
    assert_eq!(detect(&frame(&capture("android14-intentresolver-observe.json"), "ios")), None);
}

#[test]
fn ios_cells_that_are_not_clickable_or_have_no_box_are_left_out() {
    let mut h = capture("ios26-activityviewcontroller-observe.json");
    let reminders = attrs_mut(find(&mut h["hierarchy"], &|a| a["resource-id"] == "shareCell" && a["text"] == "Reminders").unwrap());
    reminders["clickable"] = json!("false");
    let playground = attrs_mut(find(&mut h["hierarchy"], &|a| a["resource-id"] == "shareCell" && a["text"] == "Playground").unwrap());
    playground["bounds"] = json!([115, 602, 115, 724]);
    let labels: Vec<String> = detect(&frame(&h, "ios")).unwrap().into_iter().map(|t| t.label).collect();
    assert_eq!(labels, ["More", "Copy", "Save to Files"]);
}

#[test]
fn a_sheet_serializes_with_snake_case_kinds() {
    let sheet = detect_sheet(&ios("ios26-activityviewcontroller-observe.json")).unwrap();
    let v = serde_json::to_value(&sheet).unwrap();
    assert_eq!(v["kind"], "ios_activity_view_controller");
    assert_eq!(v["targets"][2]["kind"], "action");
    assert!(v["targets"][0].get("position").is_none());
}

#[test]
fn a_target_is_named_by_its_label_or_app_and_a_repeat_is_the_same_one() {
    let row = |label: &str, suggested, position: Option<(u32, u32)>| ShareTarget {
        label: label.into(),
        title: "App".into(),
        kind: TargetKind::App,
        app_id: Some("com.example.app".into()),
        position: position.map(|(row, column)| Position { row, column }),
        suggested,
        bounds: Bounds { x: 0, y: 0, width: 10, height: 10 },
        node: (1, "k".into()),
        off_screen: false,
    };
    let sheet = |targets| Sheet {
        kind: SheetKind::AndroidIntentresolver,
        targets,
        collapsed: false,
        handle: None,
        list: None,
        expander: None,
        forward: None,
        backward: None,
        outside: None,
    };
    let s = sheet(vec![row("Send", true, Some((0, 0))), row("Send", false, Some((4, 1))), row("Print", true, Some((0, 1)))]);
    assert_eq!(s.matching(&By::Label("Send".into())).len(), 1, "the strip repeats the list");
    assert_eq!(s.matching(&By::Label("App".into())).len(), 2, "the title names it too");
    assert_eq!(s.matching(&By::App("com.example.app".into())).len(), 2);
    assert!(s.matching(&By::Label("send".into())).is_empty(), "exactly");
    assert!(row("Send", false, Some((4, 1))).is(&row("Send", false, Some((4, 1)))));
    assert!(!row("Send", false, Some((4, 1))).is(&row("Send", false, Some((5, 1)))));
    assert!(row("Send", false, None).is(&row("Send", false, None)) && !row("Send", false, None).is(&row("Print", false, None)));
}

#[test]
fn an_ios_sheet_closes_by_a_tap_the_sheet_does_not_cover() {
    for file in ["ios26-activityviewcontroller-observe.json", "ios27-activityviewcontroller-observe.json"] {
        let f = ios(file);
        let s = detect_sheet(&f).unwrap();
        let (x, y) = s.outside.unwrap_or_else(|| panic!("{file}: no free part"));
        let covers = |id_: &str| {
            let n = f.windows.iter().filter_map(|w| w.root.as_ref()).flat_map(Node::walk).rfind(|n| id(n) == Some(id_)).unwrap();
            holds(n.bounds.unwrap(), (x, y))
        };
        assert!(covers("PopoverDismissRegion") && !covers("ShareSheet.RemoteContainerView"), "{file}: {x},{y}");
    }
    let b = |x, y, width, height| Bounds { x, y, width, height };
    assert_eq!(outside(b(0, 0, 100, 200), b(0, 80, 100, 120)), Some((50, 40)), "above the sheet");
    assert_eq!(outside(b(0, 0, 100, 200), b(0, 0, 100, 200)), None, "all of it covered");
}

#[test]
fn a_target_with_two_activities_asks_which() {
    let node = |key: &str, id: &str, label: Option<&str>, children: serde_json::Value| serde_json::json!({"key": key, "role": "group", "identifier": id, "label": label, "children": children});
    let row = |key: &str, says: &str| node(key, "android:id/text", Some(says), serde_json::json!([]));
    // API 36, Gmail chosen for a shared text.
    let list = node("list", "android:id/listContainer", None, serde_json::json!([row("a", "Chat"), row("b", "Gmail")]));
    let title = node("title", "android:id/title", Some("Gmail"), serde_json::json!([]));
    let mut f = ios("ios27-activityviewcontroller-observe.json");
    assert!(activity_choices(&f).is_empty());
    f.windows.truncate(1);
    f.windows[0].app = Some("com.android.intentresolver".into());
    f.windows[0].root = Some(
        serde_json::from_value(node("d", "com.android.intentresolver:id/chooser_dialog_content", None, serde_json::json!([title, list])))
            .unwrap(),
    );
    assert_eq!(activity_choices(&f), ["Chat", "Gmail"]);
}
