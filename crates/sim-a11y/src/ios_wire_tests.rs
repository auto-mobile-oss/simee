use super::*;
use crate::ios_ax::{Reply, parse};
use crate::wire::{Frame, ObserveFrame};

// The helper's captures (`ios_ax_tests.rs`): Settings with the keyboard up (iOS 27.2) and Maps
// behind SpringBoard's location prompt (iOS 26.5).
const KEYBOARD: &str = include_str!("../testdata/a11y-axserver-keyboard-ios27.2.json");
const ALERT: &str = include_str!("../testdata/a11y-axserver-alert-ios26.5.json");

const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

fn observe(json: &str) -> Observation {
    match parse(json.as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => panic!("not an observation"),
    }
}

fn read(seq: u64) -> Read<'static> {
    Read {
        device: "UDID-1",
        epoch: "00000000000000aa",
        seq,
        captured_ns: 1000 * seq,
        device_uptime_ms: 10 * seq,
        rotation: 0,
        rotation_error: None,
        turning: false,
        safe_area: None,
    }
}

fn frame(o: &Observation, seq: u64) -> Value {
    observe_frame(o, IPHONE_17, &read(seq))
}

fn nodes(n: &Value) -> Vec<&Value> {
    let mut out = vec![n];
    for c in n["children"].as_array().into_iter().flatten() {
        out.extend(nodes(c));
    }
    out
}

#[test]
fn an_observation_is_a_v1_observe_frame_a_receiver_takes() {
    for capture in [KEYBOARD, ALERT] {
        let mut o = observe(capture);
        o.automation = Some(false);
        let v = frame(&o, 7);
        let typed = ObserveFrame::from_value(&v).expect("typed");
        assert_eq!((typed.wire, typed.frame.as_str(), typed.platform.as_str()), (1, "observe", "ios"));
        assert_eq!((typed.source.as_str(), typed.device.as_str(), typed.seq), ("axserver", "UDID-1", 7));
        assert_eq!(typed.automation, Some(false), "automation on every iOS frame");
        assert_eq!(typed.displays.len(), 1);
        assert_eq!((typed.displays[0].width, typed.displays[0].height, typed.displays[0].scale), (1206, 2622, 3.0));
        assert_eq!(typed.windows.len(), o.windows.len());
        // The receiver holds it: hashes recomputed from what it holds agree, keys are unique, the
        // focus names a window and a node it holds.
        let f = Frame::new(&v).expect("a receiver holds it");
        f.verify().expect("hashes and names agree");
        for w in v["windows"].as_array().expect("windows") {
            for n in nodes(&w["root"]) {
                let native = n["native"].as_object().expect("native");
                assert!(!native.contains_key("key") && !native.contains_key("ax_id"), "{native:?}");
            }
        }
        // Topmost first, layers falling.
        let layers: Vec<i64> = typed.windows.iter().map(|w| w.layer).collect();
        assert!(layers.windows(2).all(|p| p[0] > p[1]), "{layers:?}");
    }
}

#[test]
fn keys_are_the_structural_keys_and_traits_ride_in_native() {
    let o = observe(KEYBOARD);
    let v = frame(&o, 1);
    let settings = v["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|w| w["app"] == "com.apple.Preferences" && w["kind"] == "app")
        .expect("Settings' window");
    let root_key = settings["root"]["key"].as_str().expect("key");
    assert!(root_key.starts_with("com.apple.Preferences/"), "{root_key}");
    let all = nodes(&settings["root"]);
    assert!(all.iter().all(|n| n["key"].as_str().is_some_and(|k| k.starts_with(root_key))), "keys are paths from the window");
    assert!(all.iter().any(|n| n["native"]["traits"].is_u64()), "native.traits");
    // The same read twice is the same frame but for the read's own fields: ids and keys are stable.
    let again = frame(&o, 2);
    let ids = |v: &Value| v["windows"].as_array().expect("windows").iter().map(|w| w["id"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&v), ids(&again));
    assert_eq!(settings["id"], json!(window_id(root_key)));
}

#[test]
fn the_focus_is_the_edited_field_and_the_alert_is_on_top() {
    let o = observe(KEYBOARD);
    let v = frame(&o, 1);
    let focus = &v["focus"];
    let window = v["windows"].as_array().expect("windows").iter().find(|w| w["id"] == focus["window"]).expect("the focus's window");
    let node = nodes(&window["root"]).into_iter().find(|n| n["key"] == focus["node"]).expect("the focus's node");
    assert_eq!(node["role"], "text_field");
    assert_eq!(node["focused"], true);
    assert_eq!(window["focused"], true);
    let kinds: Vec<&str> = v["windows"].as_array().expect("windows").iter().map(|w| w["kind"].as_str().expect("kind")).collect();
    assert_eq!(kinds.first(), Some(&"keyboard"), "{kinds:?}");

    let v = frame(&observe(ALERT), 1);
    let kinds: Vec<&str> = v["windows"].as_array().expect("windows").iter().map(|w| w["kind"].as_str().expect("kind")).collect();
    assert_eq!(kinds.first(), Some(&"alert"), "{kinds:?}");
    assert_eq!(v["focus"], Value::Null, "an alert takes the touches, but no node has input focus");
}

#[test]
fn a_change_is_a_diff_that_applies_and_automation_rides_on_it() {
    let before = observe(KEYBOARD);
    let mut after = before.clone();
    let w = after.windows.iter_mut().find(|w| w.bundle_id.as_deref() == Some("com.apple.Preferences")).expect("Settings");
    w.root.children[0].label = Some("Changed".into());
    after.automation = Some(true);
    let (a, b) = (Frame::new(&frame(&before, 1)).expect("a"), Frame::new(&frame(&after, 2)).expect("b"));
    let d = a.diff(&b);
    assert!(!d.is_empty());
    assert_eq!(d.windows.changed.len(), 1, "one window changed");
    assert_eq!((d.base_seq, d.seq, d.automation), (1, 2, Some(true)));
    let mut held = a.clone();
    held.apply(&d).expect("applies");
    assert_eq!(held.to_value(), b.to_value());
}

#[test]
fn clashing_window_ids_and_keys_are_made_unique() {
    let mut o = observe(KEYBOARD);
    // Two windows with one key (and so one id), and a node whose key its sibling has.
    let mut twin = o.windows[0].clone();
    twin.focused = false;
    o.windows.push(twin);
    if let Some(first) = o.windows[0].root.children.first().cloned() {
        o.windows[0].root.children.push(first);
    }
    o.focus = None;
    let v = frame(&o, 1);
    let f = Frame::new(&v).expect("ids and keys are unique");
    f.verify().expect("verifies");
    let ids: HashSet<i64> = v["windows"].as_array().expect("windows").iter().map(|w| w["id"].as_i64().expect("id")).collect();
    assert_eq!(ids.len(), o.windows.len());
    assert!(ids.iter().all(|&id| (0..=0x7fff_ffff).contains(&id)));
}

#[test]
fn every_key_a_frame_sends_locates_its_node_with_its_ax_identity() {
    // `act` (#2429) finds the node a frame's (window, key) names, suffixed keys included, and acts
    // on that node's AX identity.
    for capture in [KEYBOARD, ALERT] {
        let o = observe(capture);
        let v = frame(&o, 1);
        let mut checked = 0;
        for w in v["windows"].as_array().expect("windows") {
            let id = w["id"].as_i64().expect("id");
            for n in nodes(&w["root"]) {
                let key = n["key"].as_str().expect("key");
                let (window, found) = locate(&o, id, key).unwrap_or_else(|| panic!("{key} in {id}"));
                assert_eq!(window.pid, w["pid"].as_i64().and_then(|p| i32::try_from(p).ok()).expect("pid"));
                assert_eq!((found.label.as_deref(), found.id.as_str()), (n["label"].as_str(), n["id"].as_str().expect("id")), "{key}");
                checked += 1;
            }
        }
        assert!(checked > 20, "{checked}");
        assert!(locate(&o, 1, "nothing").is_none(), "an unknown window");
        let first = v["windows"][0]["id"].as_i64().expect("id");
        assert!(locate(&o, first, "no/such/key").is_none(), "an unknown key");
    }
}

#[test]
fn key_of_gives_the_key_a_frame_sends_for_each_node_and_locate_finds_it_again() {
    // #4452: `act` names the control a press went to by the key a frame sends for it.
    for capture in [KEYBOARD, ALERT] {
        let o = observe(capture);
        let v = frame(&o, 1);
        let mut checked = 0;
        for w in v["windows"].as_array().expect("windows") {
            let id = w["id"].as_i64().expect("id");
            for n in nodes(&w["root"]) {
                let key = n["key"].as_str().expect("key");
                let (window, found) = locate(&o, id, key).expect("located");
                assert_eq!(key_of(&window.root, found).as_deref(), Some(key), "{key} in {id}");
                checked += 1;
            }
        }
        assert!(checked > 20, "{checked}");
        let stranger = A11yNode::new(crate::Role::Group);
        assert_eq!(key_of(&o.windows[0].root, &stranger), None, "a node of no tree has no key");
    }
}

/// An observation as the helper answered it with one process failing (`ios_ax_tests.rs`'s capture
/// shape): an app whose accessibility server isn't loaded, beside SpringBoard.
fn with_failed_app() -> Observation {
    let json = json!({"t": "observe", "v": 1, "ms": 12.5, "processes": [
        {"pid": 7, "bundle": "a.b", "role": "app", "error": "com.apple.dt.xctest.automation-support.error 5 (AX -25215)"},
        {"pid": 9, "role": "app"},
        {"pid": 8, "role": "springboard", "tree": {"class": "SpringBoard", "type": 1, "children": [{"class": "SBWindow", "type": 2}]}},
    ]});
    match parse(json.to_string().as_bytes(), IPHONE_17).expect("parses") {
        Reply::Observation(o) => o,
        Reply::Pong => panic!("not an observation"),
    }
}

#[test]
fn a_landscape_interface_turns_the_display_and_says_how_far() {
    let o = observe(KEYBOARD);
    // The display is the portrait screen's pixels turned with the interface; upside down is the
    // portrait size again. The frame says the quarter turns.
    for (rotation, size) in [(0, (1206, 2622)), (1, (2622, 1206)), (2, (1206, 2622)), (3, (2622, 1206))] {
        let v = observe_frame(&o, IPHONE_17, &Read { rotation, ..read(1) });
        let typed = ObserveFrame::from_value(&v).expect("typed");
        let d = &typed.displays[0];
        assert_eq!(
            ((d.width, d.height, d.rotation), display_size(IPHONE_17, rotation)),
            ((size.0 as i32, size.1 as i32, Some(rotation)), size)
        );
        Frame::new(&v).expect("a receiver holds it").verify().expect("verifies");
    }
    // A turn past 3 is the same turn.
    let v = observe_frame(&o, IPHONE_17, &Read { rotation: 5, ..read(1) });
    assert_eq!(v["displays"][0]["rotation"], 1);
}

#[test]
fn a_window_with_no_frame_fills_the_display_as_it_is_turned() {
    let mut o = observe(KEYBOARD);
    o.windows[0].bounds = None;
    let v = observe_frame(&o, IPHONE_17, &Read { rotation: 3, ..read(1) });
    let first = v["windows"].as_array().expect("windows").iter().find(|w| w["pid"] == json!(o.windows[0].pid)).expect("window");
    assert_eq!(first["bounds"], json!({"x": 0, "y": 0, "width": 2622, "height": 1206}));
    // The helper's own bounds are in the interface's space already: sent as read.
    let kept = observe_frame(&observe(KEYBOARD), IPHONE_17, &Read { rotation: 3, ..read(1) });
    let plain = frame(&observe(KEYBOARD), 1);
    let boxes = |v: &Value| v["windows"].as_array().expect("windows").iter().map(|w| w["bounds"].clone()).collect::<Vec<_>>();
    assert_eq!(boxes(&kept), boxes(&plain));
}

#[test]
fn a_failed_process_is_in_the_frames_errors_and_a_clean_read_has_none() {
    let o = with_failed_app();
    let v = frame(&o, 1);
    assert_eq!(
        v["errors"],
        json!([
            {"pid": 7, "app": "a.b", "error": "com.apple.dt.xctest.automation-support.error 5 (AX -25215)"},
            {"pid": 9, "app": null, "error": "no tree"}
        ])
    );
    let typed = ObserveFrame::from_value(&v).expect("typed");
    assert_eq!(typed.errors.len(), 2);
    assert_eq!((typed.errors[1].app.as_deref(), typed.errors[1].pid), (None, Some(9)));
    Frame::new(&v).expect("a receiver holds it").verify().expect("verifies");
    // The other processes' windows are still there.
    assert_eq!(v["windows"].as_array().expect("windows").len(), 1);

    assert_eq!(frame(&observe(KEYBOARD), 1)["errors"], json!([]), "a clean read says so");
}

#[test]
fn a_failed_orientation_read_keeps_the_last_rotation_and_says_why() {
    // A read that worked is sent as read; one that failed keeps the last known turn (#2824).
    assert_eq!(kept_rotation(Ok(1), Some(3)), (1, None));
    assert_eq!(kept_rotation(Ok(5), None), (1, None), "quarter turns wrap");
    assert_eq!(kept_rotation(Err("no service".into()), Some(3)), (3, Some("no service".into())), "not portrait");
    assert_eq!(kept_rotation(Err("no service".into()), None), (0, Some("no service".into())), "portrait before any read");

    let v = observe_frame(&observe(KEYBOARD), IPHONE_17, &Read { rotation: 1, rotation_error: Some("no service"), ..read(1) });
    assert_eq!(v["displays"][0]["rotation"], 1);
    assert_eq!((v["displays"][0]["width"].clone(), v["displays"][0]["height"].clone()), (json!(2622), json!(1206)));
    assert_eq!(v["errors"], json!([{"pid": null, "app": null, "error": "the interface orientation couldn't be read: no service"}]));
    let typed = ObserveFrame::from_value(&v).expect("typed");
    assert_eq!((typed.errors[0].pid, typed.errors[0].app.as_deref()), (None, None));
    Frame::new(&v).expect("a receiver holds it").verify().expect("verifies");

    // After the process errors, which keep their place.
    let both = observe_frame(&with_failed_app(), IPHONE_17, &Read { rotation_error: Some("no service"), ..read(1) });
    let pids: Vec<Value> = both["errors"].as_array().expect("errors").iter().map(|e| e["pid"].clone()).collect();
    assert_eq!(pids, [json!(7), json!(9), Value::Null]);
}

#[test]
fn errors_and_a_turn_ride_on_a_diff_that_applies() {
    let clean = {
        let mut o = with_failed_app();
        o.errors.clear();
        o
    };
    let failed = with_failed_app();
    let turned = |o: &Observation, rotation, seq| Frame::new(&observe_frame(o, IPHONE_17, &Read { rotation, ..read(seq) })).expect("frame");
    let (a, b, c) = (turned(&clean, 0, 1), turned(&failed, 0, 2), turned(&failed, 1, 3));

    let d = a.diff(&b);
    assert!(!d.is_empty(), "a process failing is a change");
    assert_eq!(d.errors.as_ref().map(Vec::len), Some(2));
    assert!(d.displays.is_none());
    let mut held = a.clone();
    held.apply(&d).expect("applies");
    assert_eq!(held.to_value(), b.to_value());
    assert!(b.diff(&b).is_empty());
    assert!(b.diff(&b).errors.is_none(), "the same failures are not sent again");

    let d = b.diff(&c);
    assert!(d.errors.is_none());
    assert_eq!(d.displays.as_ref().map(|v| (v[0].width, v[0].height, v[0].rotation)), Some((2622, 1206, Some(1))));
    let mut held = b.clone();
    held.apply(&d).expect("applies");
    assert_eq!(held.to_value(), c.to_value());

    // Recovering sends the empty list.
    let d = c.diff(&turned(&clean, 1, 4));
    assert_eq!(d.errors, Some(vec![]));
}

#[test]
fn a_windows_truncation_reasons_are_on_its_roots_native() {
    let json = serde_json::json!({"t": "observe", "v": 1, "processes": [{
        "pid": 7, "bundle": "a.b", "role": "app", "truncated": ["max_nodes"],
        "tree": {"class": "App", "type": 1, "children": [{"class": "UIWindow", "type": 2, "frame": [0, 0, 402, 874]}]}}]});
    let o = observe(&json.to_string());
    let v = frame(&o, 1);
    assert_eq!(v["windows"][0]["root"]["native"]["truncation"], serde_json::json!(["max_nodes"]));
    assert_eq!(v["errors"], serde_json::json!([]));
}

/// A frame whose boxes were read while the interface turned gives no rotation and says why (#4455).
#[test]
fn a_read_the_interface_turned_under_gives_no_rotation() {
    let v = observe_frame(&observe(KEYBOARD), IPHONE_17, &Read { rotation: 1, turning: true, ..read(1) });
    assert_eq!(v["displays"][0]["rotation"], Value::Null);
    let errors = v["errors"].as_array().expect("errors");
    assert!(errors.iter().any(|e| e["pid"].is_null() && e["error"].as_str().is_some_and(|e| e.contains("turned while it was read"))));
    let typed = wire::Frame::new(&v).and_then(|f| f.observe()).expect("a frame");
    assert_eq!(typed.displays[0].rotation, None);
}

#[test]
fn a_measured_safe_area_is_the_displays() {
    let insets = wire::EdgeInsets { top: 186, bottom: 102, left: 0, right: 0 };
    let area =
        wire::DisplaySafeArea { source: "measured".into(), insets, cutout: Some(crate::Bounds { x: 415, y: 42, width: 375, height: 110 }) };
    let v = observe_frame(&observe(KEYBOARD), IPHONE_17, &Read { safe_area: Some(area.clone()), ..read(1) });
    assert_eq!(v["displays"][0]["safe_area"]["insets"], json!({"top": 186, "bottom": 102, "left": 0, "right": 0}));
    let typed = wire::Frame::new(&v).and_then(|f| f.observe()).expect("a frame");
    assert_eq!(typed.displays[0].safe_area, Some(area));
}

/// #4264: a row scrolled out of its list says `visible: false`, in a frame and in a diff; the hash
/// doesn't cover it, so a receiver that doesn't know the field still agrees.
#[test]
fn a_row_scrolled_out_of_its_list_is_not_visible() {
    let shown = observe(KEYBOARD);
    let mut hidden = observe(KEYBOARD);
    let row = {
        let mut n = &mut hidden.windows[0].root;
        while !n.children.is_empty() {
            n = &mut n.children[0];
        }
        n.visible = false;
        n.id.clone()
    };
    let (before, after) = (frame(&shown, 1), frame(&hidden, 2));
    let not_visible = |v: &Value| -> Vec<String> {
        let windows = v["windows"].as_array().expect("windows");
        let all = windows.iter().flat_map(|w| nodes(&w["root"]));
        all.filter(|n| n.get("visible").is_some()).map(|n| format!("{}={}", n["id"].as_str().expect("id"), n["visible"])).collect()
    };
    assert!(not_visible(&before).iter().all(|n| n.ends_with("=false")), "only `false` is sent: {:?}", not_visible(&before));
    assert!(not_visible(&after).contains(&format!("{row}=false")), "{:?}", not_visible(&after));
    let hashes = |v: &Value| v["windows"].as_array().expect("windows").iter().map(|w| w["hash"].clone()).collect::<Vec<_>>();
    assert_eq!(hashes(&before), hashes(&after));
    let typed = ObserveFrame::from_value(&after).expect("typed");
    let find = |root: &crate::wire::Node| root.walk().into_iter().find(|n| n.id == row).map(|n| (n.visible, n.to_a11y().visible));
    assert!(typed.windows.iter().filter_map(|w| w.root.as_ref()).any(|root| find(root) == Some((false, false))));

    let (from, to) = (Frame::new(&before).expect("frame"), Frame::new(&after).expect("frame"));
    for (a, b) in [(&from, &to), (&to, &from)] {
        let mut held = a.clone();
        held.apply(&a.diff(b)).expect("applies");
        held.verify().expect("hashes agree");
        assert_eq!(held.diff(b).windows, crate::wire::WindowChanges::default(), "the receiver holds the row as it is now");
    }
}
