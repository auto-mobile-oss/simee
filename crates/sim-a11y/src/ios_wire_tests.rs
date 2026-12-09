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
    Read { device: "UDID-1", epoch: "00000000000000aa", seq, captured_ns: 1000 * seq, device_uptime_ms: 10 * seq }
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
