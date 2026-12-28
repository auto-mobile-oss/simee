#![allow(clippy::unwrap_used)]
use super::*;
use crate::wire::ObserveFrame;

fn node(key: &str, y: i32, fields: Value, children: Value) -> Value {
    let mut n = json!({"key": key, "id": key, "role": "group", "bounds": {"x": 0, "y": y, "width": 100, "height": 40}, "native": {"class": "V"}, "children": children});
    n.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    n
}

fn window(id: i64, kind: &str, app: &str, display: i64, root: Value) -> Value {
    json!({"id": id, "kind": kind, "app": app, "display": display, "layer": id, "focused": kind == "app", "active": false, "pip": false, "hash": "",
        "bounds": {"x": 0, "y": 0, "width": 100, "height": 200}, "root": root})
}

/// A 100x200 screen: a status bar, an app with a title, a list of two rows and a button, and
/// another display's window.
fn frame() -> Value {
    let row = |key: &str, y: i32| {
        node(
            key,
            y,
            json!({"actions": ["tap"]}),
            json!([node(&format!("{key}t"), y, json!({"label": key}), json!([])), node(&format!("{key}d"), y, json!({}), json!([]))]),
        )
    };
    let list = node("list", 40, json!({"identifier": "list"}), json!([row("r1", 40), row("r2", 80)]));
    let app = node(
        "app",
        0,
        json!({}),
        json!([
            node("title", 20, json!({"label": "Mail"}), json!([])),
            list,
            node("send", 150, json!({"label": "Send", "actions": ["tap"]}), json!([]))
        ]),
    );
    json!({"wire": 1, "frame": "full", "platform": "android", "device": "d", "epoch": "e", "seq": 1, "captured_ns": 1, "device_uptime_ms": 1, "source": "t", "read_ms": 1,
        "displays": [{"id": 0, "width": 100, "height": 200, "scale": 1.0, "safe_area": {"source": "measured", "insets": {"top": 20, "bottom": 60, "left": 0, "right": 0}}}],
        "focus": null,
        "windows": [window(2, "status_bar", "ui", 0, node("bar", 0, json!({}), json!([]))), window(1, "app", "mail", 0, app), window(3, "app", "map", 7, node("far", 40, json!({}), json!([])))]})
}

fn scoped(s: Scope) -> Value {
    let mut f = frame();
    apply(&mut f, &s).unwrap();
    f
}

fn keys(frame: &Value) -> Vec<String> {
    fn walk(n: &Value, out: &mut Vec<String>) {
        out.extend(n["key"].as_str().map(str::to_owned));
        children(n).for_each(|c| walk(c, out));
    }
    let mut out = Vec::new();
    frame["windows"].as_array().unwrap().iter().for_each(|w| walk(&w["root"], &mut out));
    out
}

#[test]
fn focus_keeps_the_app_in_front_or_one_subtree() {
    let app = scoped(Scope { focus: Some(Focus::App), ..Scope::default() });
    assert_eq!((keys(&app).first().map(String::as_str), app["windows"].as_array().unwrap().len()), (Some("app"), 1));
    assert_eq!(app["scope"], json!({"applied": ["focus"], "app": "mail", "nodes_before": 12, "nodes_after": 10}));

    let row = scoped(Scope { focus: Some(Focus::Node { window: 1, key: "r2".into() }), ..Scope::default() });
    assert_eq!(keys(&row), ["r2", "r2t", "r2d"]);
    // What is kept is as it was read, and still a frame.
    assert_eq!(row["windows"][0]["root"]["native"]["class"], "V");
    assert!(ObserveFrame::from_value(&row).is_ok());

    let mut home = frame();
    home["windows"].as_array_mut().unwrap().truncate(1);
    assert!(apply(&mut home, &Scope { focus: Some(Focus::App), ..Scope::default() }).unwrap_err().contains("no app"));
}

#[test]
fn a_region_keeps_what_touches_it_and_what_holds_that() {
    let rect = |y: i32, height: i32| Region::Rect(Bounds { x: 0, y, width: 100, height });
    let second = scoped(Scope { region: Some(rect(85, 30)), ..Scope::default() });
    assert_eq!(keys(&second), ["app", "list", "r2", "r2t", "r2d"]);
    assert_eq!(second["scope"]["region"], json!({"x": 0, "y": 85, "width": 100, "height": 30}));
    // An edge that only meets it is outside.
    assert_eq!(keys(&scoped(Scope { region: Some(rect(120, 30)), ..Scope::default() })), Vec::<String>::new());

    let half = scoped(Scope { region: Some(Region::Share { x1: 0.0, y1: 0.7, x2: 1.0, y2: 1.0 }), ..Scope::default() });
    assert_eq!((keys(&half), &half["scope"]["region"]["y"]), (vec!["app".to_owned(), "send".to_owned()], &json!(140)));

    // The content: under the bar, above the home indicator, and off the other display.
    let content = scoped(Scope { region: Some(Region::Content), ..Scope::default() });
    assert_eq!(content["scope"]["region"], json!({"x": 0, "y": 20, "width": 100, "height": 120}));
    assert!(!keys(&content).iter().any(|k| k == "send" || k == "far"), "{content}");

    // Past the edge it is clipped; outside it is refused.
    assert_eq!(scoped(Scope { region: Some(rect(150, 500)), ..Scope::default() })["scope"]["region"]["height"], 50);
    assert!(apply(&mut frame(), &Scope { region: Some(rect(300, 10)), ..Scope::default() }).unwrap_err().contains("outside the 100x200"));
}

#[test]
fn an_overview_says_what_it_left_out() {
    let f = scoped(Scope { focus: Some(Focus::App), overview: true, ..Scope::default() });
    assert_eq!(keys(&f), ["app", "title", "list", "r1", "r1t", "r2", "r2t", "send"]);
    let root = &f["windows"][0]["root"];
    assert_eq!((&root["omitted_descendants"], root.get("native"), root.get("label")), (&json!(2), None, None), "{root}");
    assert_eq!((&f["scope"]["applied"], &f["scope"]["nodes_after"]), (&json!(["focus", "overview"]), &json!(8)));
    assert!(ObserveFrame::from_value(&f).is_ok());
}

#[test]
fn a_hidden_region_goes_with_its_window() {
    let region =
        |window: i64| json!({"window": window, "bounds": {"x": 0, "y": 0, "width": 100, "height": 90}, "reason": "r", "area_percent": 45});
    let mut f = frame();
    f["hidden_regions"] = json!([region(1), region(3)]);
    let mut far = f.clone();
    apply(&mut f, &Scope { focus: Some(Focus::App), ..Scope::default() }).unwrap();
    assert_eq!(f["hidden_regions"], json!([region(1)]));
    apply(&mut far, &Scope { focus: Some(Focus::Node { window: 2, key: "bar".into() }), ..Scope::default() }).unwrap();
    assert!(far.get("hidden_regions").is_none(), "neither window is left");
}
