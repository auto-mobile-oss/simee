use serde_json::json;

use super::*;

fn node(key: &str, role: &str, label: &str, b: [i32; 4], children: Value) -> Value {
    json!({"key": key, "role": role, "label": label, "bounds": {"x": b[0], "y": b[1], "width": b[2], "height": b[3]},
        "native": {"flags": ["visible_to_user", "clickable"]}, "children": children})
}

/// A screen titled `title` with `rows` under it.
fn frame(title: &str, activity: &str, rows: &[&str]) -> ObserveFrame {
    let mut all = vec![node("h", "heading", title, [0, 0, 400, 80], json!([]))];
    all[0]["native"] = json!({"flags": ["visible_to_user"]});
    all.extend(rows.iter().zip(1..).map(|(r, i)| node(&format!("r{i}"), "button", r, [0, i * 100, 400, 90], json!([]))));
    let mut root = node("root", "group", "", [0, 0, 400, 1000], json!(all));
    root["native"] = json!({"flags": ["visible_to_user"]});
    ObserveFrame::from_value(&json!({"platform": "android", "source": "t", "seq": 1, "wire": 1, "frame": "full", "epoch": "e",
        "device_uptime_ms": 1, "read_ms": 1, "hash": "", "displays": [{"id": 0, "width": 400, "height": 1000, "scale": 2.0, "rotation": 0}],
        "foreground_activity": activity,
        "windows": [{"id": 7, "kind": "app", "app": "a.b", "display": 0, "layer": 1, "focused": true, "active": true, "pip": false,
            "hash": "", "bounds": {"x": 0, "y": 0, "width": 400, "height": 1000}, "root": root}]}))
    .expect("a frame")
}

fn seen(g: &mut Graph, title: &str, activity: &str, rows: &[&str]) -> String {
    let s = sight(&frame(title, activity, rows)).expect("a screen");
    assert_eq!(s.app, "a.b");
    g.see(&s, true, 5)
}

fn back() -> (String, Map<String, Value>) {
    ("button".into(), json!({"button": "back"}).as_object().cloned().expect("object"))
}

#[test]
fn a_screen_keeps_its_id_when_its_bars_change_and_shares_no_id_with_another_activitys() {
    let mut g = Graph::new("a.b");
    assert_eq!(seen(&mut g, "Home", "a.b/.Main", &["Open"]), "Home");
    assert_eq!(seen(&mut g, "Home", "a.b/.Main", &["Open", "New"]), "Home", "another look of the same title");
    assert_eq!(seen(&mut g, "Home", "a.b/.Other", &["Open"]), "Home (2)");
    assert_eq!(seen(&mut g, "Home", "a.b/.Other", &["Open"]), "Home (2)");
    assert_eq!((g.screens["Home"].visits, g.screens["Home"].prints.len(), g.screens.len()), (2, 2, 2));
    let back = Graph::parse(&g.to_json()).expect("reads back");
    assert_eq!(back, g);
    assert!(Graph::parse(r#"{"version":9,"app":"a","screens":{},"transitions":[]}"#).expect_err("version").contains("version 9"));
}

#[test]
fn the_cheapest_path_goes_back_or_restarts_and_a_failed_way_is_tried_last() {
    let mut g = Graph::new("a.b");
    for t in ["Home", "List", "Item", "About"] {
        seen(&mut g, t, "a.b/.Main", &[]);
    }
    let tap = |t: &str| json!({"device": "d", "selector": {"text": t}, "frame": "x"});
    g.record("Launcher", "Home", "launch", &json!({"bundle_id": "a.b"}), 1);
    let list = g.record("Home", "List", "tap", &tap("List"), 1);
    assert_eq!(g.record("Home", "List", "tap", &tap("List"), 2), list, "counted, not added");
    g.record("List", "Item", "tap", &tap("One"), 1);
    g.record("Home", "About", "tap", &tap("About"), 1);
    let names = |p: Option<Vec<Step>>| p.map(|p| p.iter().map(|s| format!("{}:{}", s.method, s.to)).collect::<Vec<_>>());
    let none = BTreeSet::new();
    let b = back();
    let go = |g: &Graph, from: &str, to: &str, b: Option<&(String, Map<String, Value>)>, launch| names(g.path(from, to, &none, b, launch));
    assert_eq!(go(&g, "Home", "Item", None, false).expect("path"), ["tap:List", "tap:Item"]);
    assert_eq!(go(&g, "Item", "About", None, false), None);
    assert_eq!(go(&g, "Item", "About", Some(&b), false).expect("back twice"), ["button:List", "button:Home", "tap:About"]);
    assert_eq!(go(&g, "Item", "About", None, true).expect("restart"), ["launch:Home", "tap:About"]);
    assert_eq!(go(&g, "Home", "Home", None, false).expect("there"), Vec::<String>::new());
    assert_eq!(
        g.transition(list).map(|t| (t.count, t.params.clone())),
        Some((2, json!({"selector": {"text": "List"}}).as_object().cloned().expect("o")))
    );

    // Another way to the list wins once the first has failed, and one already tried isn't offered.
    let menu = g.record("Home", "List", "tap", &tap("Menu"), 1);
    g.failed(list);
    let step = g.path("Home", "List", &none, None, false).expect("path").remove(0);
    assert_eq!(step.id, Some(menu));
    let tried = BTreeSet::from([step.key()]);
    assert_eq!(g.path("Home", "List", &tried, None, false).expect("path")[0].id, Some(list));
}

/// #4553: one layout under two routes, and one route under two layouts.
#[test]
fn an_app_that_names_its_routes_has_a_screen_for_each() {
    let on = |route: &str, texts: &[&str]| {
        let mut f = frame("Shop", "a.b/.Main", texts);
        let route = screen::SdkRoute { destination: route.into(), ..Default::default() };
        f.screen_identity = screen::sdk_identity(screen::IdentityPlatform::Android, "a.b", &route);
        sight(&f).expect("a screen")
    };
    let mut g = Graph::new("a.b");
    let home = on("home", &["Open"]);
    assert_eq!((home.name.as_str(), home.source), ("home", NameSource::SdkRoute));
    assert_eq!(g.see(&home, true, 1), "home");
    assert_eq!(g.see(&on("cart", &["Open"]), true, 2), "cart");
    assert_eq!(g.see(&on("home", &["Open", "More", "Help"]), true, 3), "home");
    assert_eq!(g.screens.len(), 2);

    // Seen first without its route: the first route that looks so is its own, the next is another.
    let mut g = Graph::new("a.b");
    assert_eq!(seen(&mut g, "Shop", "a.b/.Main", &["Open"]), "Shop");
    assert_eq!(g.see(&home, true, 2), "Shop");
    assert_eq!((g.screens["Shop"].title.as_str(), g.screens["Shop"].source), ("home", NameSource::SdkRoute));
    assert_eq!(g.see(&on("cart", &["Open"]), true, 3), "cart");

    assert!(route_may_lag(&home, &on("home", &["Open", "More", "Help"])));
    assert!(!route_may_lag(&home, &home) && !route_may_lag(&home, &on("cart", &["Other", "More"])));
}

#[test]
fn typed_text_and_a_links_query_are_not_kept_and_the_way_is_not_replayed() {
    let mut g = Graph::new("a.b");
    let id = g.record("Login", "Home", "type", &json!({"device": "d", "text": "hunter2", "press_enter": true}), 1);
    let link = g.record("Home", "Offer", "open_url", &json!({"url": "app://offer?token=abc"}), 1);
    let plain = g.record("Home", "Help", "open_url", &json!({"url": "app://help"}), 1);
    let marked = super::kept("open_url", &json!({"url": "app://login/abc", "secret": true}));
    assert_eq!((marked.0["url"].as_str(), marked.1), (Some("app://login/[redacted]"), false));
    assert!(!g.to_json().contains("hunter2") && !g.to_json().contains("abc"));
    assert_eq!([id, link, plain].map(|i| g.transition(i).expect("kept").replayable), [false, false, true]);
    assert_eq!(g.path("Login", "Home", &BTreeSet::new(), None, false), None);
}

#[test]
fn a_point_becomes_the_element_there() {
    let f = frame("Home", "a.b/.Main", &["Open", "Open", "Help"]);
    assert_eq!(selector_at(&f, 20.0, 350.0), Some(json!({"text": "Help"})));
    assert_eq!(selector_at(&f, 20.0, 250.0), Some(json!({"text": "Open", "index": 1})));
    assert_eq!(selector_at(&f, 20.0, 900.0), None, "nothing there takes a tap");
}

#[test]
fn a_permission_prompt_over_an_ios_app_is_not_one_of_its_screens() {
    let text = |t: &str, class: &str| json!({"key": t, "role": if class == "UIView" { "heading" } else { "text" }, "label": t, "native": {"class": class}, "bounds": {"x": 0, "y": 0, "width": 9, "height": 9}, "children": []});
    let window = |id: i64, kind: &str, app: &str, says: &str| {
        json!({"id": id, "kind": kind, "app": app, "display": 0, "layer": id, "focused": kind == "app", "active": kind == "app", "pip": false,
            "hash": "", "bounds": {"x": 0, "y": 0, "width": 400, "height": 1000}, "root": text(says, if kind == "alert" { "UIAlertController" } else { "UIView" })})
    };
    let named = |alert_app: &str| {
        let mut f = frame("", "", &[]);
        f.platform = "ios".into();
        f.foreground_activity = None;
        f.windows = serde_json::from_value(json!([window(1, "app", "com.a", "General"), window(2, "alert", alert_app, "Allow Maps?")]))
            .expect("windows");
        let said = json!({"windows": serde_json::to_value(&f.windows).expect("json")});
        f.screen_identity = sim_a11y::ios_identity::identity(&said);
        let c = &f.screen_identity.as_ref().expect("an identity").components;
        assert_eq!(c.modal_title.as_deref(), Some("Allow Maps?"), "AutoMobile's identity names the prompt");
        sight(&f).expect("a screen").name
    };
    assert_eq!(named("com.apple.springboard"), "General");
    assert_eq!(named("com.a"), "Allow Maps?", "the app's own alert is a screen of it");
}

#[test]
fn an_android_screen_nothing_on_it_names_takes_its_windows_title_unless_that_is_the_apps_name() {
    let mut g = Graph::new("a.b");
    let mut under = |window: &str, activity: &str| {
        let mut f = frame("", activity, &["Row", "Other"]);
        f.windows[0].title = Some(window.to_owned());
        g.see(&sight(&f).expect("a screen"), true, 5)
    };
    // One activity, two screens that look alike.
    assert_eq!(under("Network", "a.b/.Sub"), "Network");
    assert_eq!(under("Display", "a.b/.Sub"), "Display");
    assert_eq!(under("Network", "a.b/.Sub"), "Network");
    // Every other window is called what the app is.
    assert_eq!(under("App", "a.b/.Main"), "App");
    assert_eq!(under("App", "a.b/.Edit"), "Edit");
    assert_eq!(under("App", "a.b/.Edit"), "Edit");
    assert_eq!(under("a.b/a.b.List", "a.b/.List"), "List", "a component is no title");
}
