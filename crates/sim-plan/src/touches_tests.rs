#![allow(clippy::unwrap_used)]
use super::*;
use sim_core::input_nodes::{Axis, Kind as NodeKind};

fn node() -> InputNode {
    let axis = |max| Axis { min: 0, max, resolution: None };
    InputNode {
        path: "/dev/input/event0".into(),
        name: "touch".into(),
        kind: NodeKind::Touch,
        x: axis(399),
        y: axis(799),
        pressure: None,
        distance: None,
        tilt: None,
    }
}

fn b(x: i32, y: i32, w: i32, h: i32) -> Value {
    json!({"x": x, "y": y, "width": w, "height": h})
}

fn el(key: &str, role: &str, bounds: Value, more: Value) -> Value {
    let mut n = json!({"key": key, "id": key, "role": role, "bounds": bounds, "enabled": true, "actions": [], "order": 0,
        "native": {"class": "android.view.View", "flags": ["visible_to_user", "enabled"]}, "children": []});
    for (k, v) in object(more) {
        n[k] = v;
    }
    n
}

/// A 400x800 screen read at `uptime`: a Save button with an icon of no name, a drawing with neither, a name
/// field holding `name`, a password field and, with `keyboard`, a keyboard with a Done key.
fn screen_at(uptime: u64, name: &str, focus: &str, keyboard: bool) -> ObserveFrame {
    let field = |key: &str, y, value: &str, flag: &str| {
        el(
            key,
            "text_field",
            b(0, y, 400, 50),
            json!({"value": value, "identifier": format!("app:id/{key}"), "actions": ["click"], "focused": focus == key,
            "native": {"class": "android.widget.EditText", "flags": ["visible_to_user", "enabled", "editable", flag]}}),
        )
    };
    let app = el(
        "root",
        "group",
        b(0, 0, 400, 800),
        json!({"children": [
            el("save", "button", b(0, 0, 200, 50), json!({"actions": ["click"], "children": [
                el("t", "text", b(50, 0, 100, 50), json!({"label": "Save",
                    "native": {"class": "android.widget.TextView", "text": "Save", "flags": ["visible_to_user", "enabled"]}})),
            ]})),
            el("canvas", "group", b(200, 0, 200, 50), json!({"actions": ["click"]})),
            el("c2", "group", b(200, 60, 200, 30), json!({"actions": ["click"]})),
            field("name", 100, name, "x"),
            field("secret", 200, "••", "password"),
        ]}),
    );
    let window = |id: i64, kind: &str, layer: i64, bounds: Value, root: Value| {
        json!({"id": id, "kind": kind, "app": "app", "bounds": bounds, "display": 0, "layer": layer, "active": layer == 0,
            "focused": layer == 0, "pip": false, "hash": "0", "root": root})
    };
    let mut windows = vec![window(1, "app", 0, b(0, 0, 400, 800), app)];
    let bar = el(
        "bar",
        "group",
        b(0, 750, 400, 50),
        json!({"children": [
            el("b", "button", b(0, 750, 100, 50), json!({"identifier": "com.android.systemui:id/back", "label": "Back", "actions": ["click"]})),
        ]}),
    );
    windows.insert(0, window(2, "system", 2, b(0, 750, 400, 50), bar));
    if keyboard {
        let keys = el(
            "keys",
            "group",
            b(0, 500, 400, 250),
            json!({"children": [
                el("done", "button", b(300, 700, 100, 50), json!({"label": "Done", "actions": ["click"]})),
            ]}),
        );
        windows.insert(0, window(3, "keyboard", 3, b(0, 500, 400, 250), keys));
    }
    ObserveFrame::from_value(
        &json!({"wire": 1, "frame": "observe", "platform": "android", "device": "d", "epoch": "e", "seq": 1, "captured_ns": 0,
        "device_uptime_ms": uptime, "source": "uiautomation", "read_ms": 1,
        "displays": [{"id": 0, "width": 400, "height": 800, "scale": 1.0, "rotation": 0}], "windows": windows}),
    )
    .unwrap()
}

struct Person {
    t: Touches,
    ms: u64,
}

impl Person {
    fn new() -> Person {
        Person { t: Touches::new(node()), ms: 1000 }
    }

    fn event(&mut self, words: &str) -> Vec<Done> {
        self.t.line(&format!("[ {:.6}] /dev/input/event0: {words}", self.ms as f64 / 1000.0))
    }

    /// Down at the first point, through the others 10 ms apart, up `hold` ms later.
    fn touch(&mut self, points: &[(u32, u32)], hold: u64) -> Vec<Done> {
        self.event("EV_ABS ABS_MT_TRACKING_ID 00000001");
        for (x, y) in points {
            self.event(&format!("EV_ABS ABS_MT_POSITION_X {x:08x}"));
            self.event(&format!("EV_ABS ABS_MT_POSITION_Y {y:08x}"));
            self.event("EV_SYN SYN_REPORT 00000000");
            self.ms += 10;
        }
        self.ms += hold;
        self.event("EV_ABS ABS_MT_TRACKING_ID ffffffff");
        self.event("EV_SYN SYN_REPORT 00000000")
    }

    fn look(&mut self, name: &str, focus: &str, keyboard: bool) {
        self.ms += 1000;
        self.t.frame(screen_at(self.ms, name, focus, keyboard));
        self.ms += 100;
    }
}

fn args(d: &Done) -> (&'static str, Value) {
    match d {
        Done::Call { method, args, .. } => (method, Value::Object(args.clone())),
        Done::Left(why) => ("left", json!(why)),
    }
}

#[test]
fn a_tap_is_on_the_element_it_landed_on_or_at_its_point() {
    let mut p = Person::new();
    p.look("", "", false);
    assert!(p.touch(&[(10, 10)], 20).is_empty(), "it may be the first of two");
    let done = p.t.idle(400);
    assert_eq!(args(&done[0]), ("tap", json!({"selector": {"text": "Save"}})));
    assert!(p.t.stale());
    p.ms += 1000;
    p.touch(&[(10, 10)], 20);
    assert_eq!(args(&p.t.idle(400)[0]).1, json!({"x": 10.0, "y": 10.0}), "no look since the last touch");
    p.look("", "", false);
    p.touch(&[(300, 20)], 20);
    assert_eq!(args(&p.t.idle(400)[0]).1, json!({"x": 300.0, "y": 20.0}), "nothing names it");
    p.look("", "", false);
    let held = p.touch(&[(10, 10)], 700);
    assert_eq!(args(&held[0]).1, json!({"selector": {"text": "Save"}, "hold_ms": 710}));
}

#[test]
fn two_quick_taps_are_one_double_tap_and_a_drag_a_swipe() {
    let mut p = Person::new();
    p.look("", "", false);
    p.touch(&[(10, 10)], 20);
    p.ms += 100;
    let done = p.touch(&[(12, 10)], 20);
    assert_eq!(args(&done[0]).1["double"], true);
    p.look("", "", false);
    let done = p.touch(&[(200, 600), (200, 400), (200, 200)], 0);
    let (method, a) = args(&done[0]);
    assert_eq!((method, &a["y1"], &a["y2"]), ("swipe", &json!(600.0), &json!(200.0)), "{a}");
    assert!(matches!(&done[0], Done::Call { screen: Some((400, 800)), .. }));
}

#[test]
fn text_typed_on_the_keyboard_is_one_step_before_its_action_key() {
    let mut p = Person::new();
    p.look("", "", false);
    p.touch(&[(10, 120)], 20);
    p.look("", "name", true);
    let first = p.touch(&[(50, 550)], 20);
    assert_eq!(args(&first[0]), ("tap", json!({"selector": {"elementId": "app:id/name"}})));
    p.look("h", "name", true);
    p.touch(&[(80, 550)], 20);
    p.look("hi", "name", true);
    let done = p.touch(&[(350, 720)], 20);
    assert_eq!(args(&done[0]), ("type", json!({"text": "hi", "clear": true, "selector": {"elementId": "app:id/name"}})));
    assert_eq!(args(&done[1]), ("ime_action", json!({"action": "done"})));
    p.look("hi", "secret", true);
    p.touch(&[(80, 550)], 20);
    let left = p.t.finish();
    assert!(args(&left[0]).1.as_str().unwrap().contains("password"), "{left:?}");
}

#[test]
fn bars_and_keys_are_buttons_and_a_call_s_own_touches_are_not_recorded() {
    let mut p = Person::new();
    p.look("", "", false);
    assert_eq!(args(&p.touch(&[(10, 760)], 20)[0]), ("button", json!({"button": "back"})));
    p.event("EV_KEY KEY_VOLUMEUP DOWN");
    p.ms += 600;
    assert_eq!(args(&p.event("EV_KEY KEY_VOLUMEUP UP")[0]), ("button", json!({"button": "volume-up", "hold_ms": 600})));
    p.look("", "", false);
    p.t.mute(true);
    p.touch(&[(10, 10)], 20);
    p.t.mute(false);
    assert!(p.t.finish().is_empty());
}
