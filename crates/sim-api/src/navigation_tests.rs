use sim_core::selector::{Intent, Query, resolve};

use super::*;
use crate::by_selector::tests::{button, node, screen};

/// An app of four screens: Home leads to List and About, a row of List to Item. It takes taps by
/// selector or pixels, Back, launches and swipes, as `routed_around` would.
struct App {
    /// The screens beneath, the one in front last; empty when another app is.
    stack: Vec<&'static str>,
    /// List's row is below the fold until it is scrolled to.
    scrolled: bool,
    /// "About" now opens Item instead.
    moved: bool,
    prompt: bool,
    /// A keyboard over all but the title and "List", and whether it goes when told to.
    keyboard: Option<bool>,
    /// The titles are gone, and a frame says its activity only when the window event was the app's.
    bare: bool,
    /// Until then the screen shows no app.
    blank_until: u64,
    /// The app says its routes, 600 ms after it draws a screen: until then the one it was on.
    route: Option<(&'static str, u64)>,
    sent: Vec<(String, Value)>,
    now: u64,
}

fn app(stack: &[&'static str]) -> App {
    App {
        stack: stack.to_vec(),
        scrolled: false,
        moved: false,
        prompt: false,
        keyboard: None,
        bare: false,
        blank_until: 0,
        route: None,
        sent: Vec::new(),
        now: 0,
    }
}

impl App {
    fn draw(&self) -> Value {
        let title =
            |t: &str| node("title", "heading", t, [0, 0, 1000, 90], json!({"actions": [], "native": {"flags": ["visible_to_user"]}}));
        if self.now < self.blank_until {
            let mut s = screen(vec![]);
            s["windows"] = json!([]);
            return s;
        }
        let Some(top) = self.stack.last() else {
            let mut s = screen(vec![title("Launcher")]);
            s["windows"][0]["app"] = json!("home.app");
            return s;
        };
        let mut all = vec![title(top)];
        match *top {
            "Home" => all.extend([
                button("List", 200),
                button("About", 400),
                node("off", "switch", "Wi-Fi", [0, 600, 900, 90], json!({"checked": true})),
            ]),
            "List" => {
                let mut list = node(
                    "rows",
                    "list",
                    "",
                    [0, 100, 1000, 1900],
                    json!({"actions": ["scroll_forward"], "native": {"flags": ["visible_to_user", "scrollable"]}}),
                );
                list["children"] = if self.scrolled { json!([button("Row 9", 300)]) } else { json!([button("Row 1", 300)]) };
                all.push(list);
            }
            "Item" => all.push(button("Buy", 300)),
            _ => {}
        }
        if *top == "Search" {
            let mut s = screen(all);
            s["windows"][0]["app"] = json!("search.app");
            return s;
        }
        if self.bare {
            all.remove(0);
        }
        let mut s = screen(all);
        if let Some((old, until)) = self.route {
            let route = sim_a11y::screen::SdkRoute { destination: if self.now < until { old } else { top }.into(), ..Default::default() };
            s["screen_identity"] = json!(sim_a11y::screen::sdk_identity(sim_a11y::screen::IdentityPlatform::Android, "a.b", &route));
        }
        if self.bare && self.now.is_multiple_of(40) {
            s["foreground_activity"] = json!("a.b/.Alias");
        }
        if self.keyboard.is_some() {
            let mut w = s["windows"][0].clone();
            (w["id"], w["layer"], w["kind"]) = (json!(8), json!(4), json!("keyboard"));
            w["bounds"] = json!({"x": 0, "y": 350, "width": 1_000, "height": 1_650});
            w["root"] = node("keys", "group", "", [0, 350, 1_000, 1_650], json!({"actions": [], "native": {"flags": ["visible_to_user"]}}));
            s["windows"].as_array_mut().expect("windows").insert(0, w);
        }
        if self.prompt {
            let mut w = screen(vec![button("Allow", 900)])["windows"][0].clone();
            (w["id"], w["layer"], w["app"], w["kind"]) = (json!(9), json!(5), json!("com.android.permissioncontroller"), json!("alert"));
            s["windows"].as_array_mut().expect("windows").insert(0, w);
        }
        s
    }

    fn press(&mut self, label: &str) {
        if self.route.is_some() {
            self.route = self.stack.last().map(|top| (*top, self.now + 600));
        }
        match (*self.stack.last().expect("in front"), label) {
            ("Home", "List") => self.stack.push("List"),
            ("Home", "About") => self.stack.push(if self.moved { "Item" } else { "About" }),
            ("List", "Row 1" | "Row 9") => self.stack.push("Item"),
            _ => {}
        }
        self.scrolled = false;
    }
}

impl Io for App {
    fn observe(&mut self) -> Result<Value, String> {
        self.now += 20;
        Ok(self.draw())
    }
    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        if method == "foreground" {
            let class = self.stack.last().map_or("home.app.Launcher".into(), |top| format!("a.b.{top}Activity"));
            return Ok(json!({"bundle_id": if self.stack.is_empty() { "home.app" } else { "a.b" }, "activity": class}));
        }
        self.sent.push((method.to_owned(), call.clone()));
        match method {
            // The task comes forward with another package's screen still on it.
            "launch" if self.stack.last() == Some(&"Search") => {}
            "launch" => (self.stack, self.scrolled) = (vec!["Home"], false),
            "button" => drop(self.stack.pop()),
            "swipe" => self.scrolled = !self.scrolled,
            "system_alert" => self.prompt = false,
            "keyboard" => {
                assert_eq!(call["hide"], true);
                self.keyboard = self.keyboard.filter(|goes| !goes);
            }
            "tap" => {
                assert!(
                    self.keyboard.is_none() || call["selector"]["text"] == "List" || call["selector"]["text"] == "Row 1",
                    "{call} is on the keyboard"
                );
                let frame = parsed(&self.draw())?;
                let label = match call["selector"].as_object() {
                    Some(s) => {
                        let q = Query::from_json(s)?;
                        let found = resolve(&frame, &q, Intent::Tap).map_err(|_| format!("no element matches {}", call["selector"]))?;
                        found.node.label.clone().unwrap_or_default()
                    }
                    None => {
                        let s = selector_at(&frame, call["x"].as_f64().expect("x"), call["y"].as_f64().expect("y"));
                        s.and_then(|s| s["text"].as_str().map(str::to_owned)).unwrap_or_default()
                    }
                };
                self.press(&label);
            }
            other => panic!("{other} isn't something the app takes"),
        }
        Ok(Value::Null)
    }
    fn now_ms(&mut self) -> u64 {
        self.now
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.now += ms;
    }
    fn canceled(&mut self) -> bool {
        false
    }
}

struct Rig {
    dir: sim_core::scratch::Scratch,
    app: App,
}

impl Rig {
    fn new(name: &str, stack: &[&'static str]) -> Rig {
        Rig { dir: sim_core::scratch::Scratch::new(name), app: app(stack) }
    }
    fn store(&self) -> Store {
        Store(self.dir.path().join("screens"))
    }
    fn call(&mut self, method: &str, mut p: Value) -> Result<Value, String> {
        p["device"] = json!("d");
        let req = Request::parse(method, &p)?;
        let store = self.store();
        run(&mut self.app, Platform::Android, store, "dev", &p, req)
    }
    fn sent(&mut self) -> Vec<String> {
        self.app.sent.drain(..).map(|(m, _)| m).collect()
    }
}

#[test]
fn a_run_finds_every_screen_and_the_ways_it_took_go_back_there() {
    let mut r = Rig::new("nav-explore", &["Home"]);
    let found = r.call("explore", json!({})).expect("explored");
    let mut screens: Vec<&str> = found["new_screens"].as_array().expect("screens").iter().filter_map(Value::as_str).collect();
    screens.sort_unstable();
    assert_eq!(screens, ["About", "Home", "Item", "List"], "{found}");
    assert_eq!(found["stopped"], "everything found was tried", "{found}");
    assert!(r.app.sent.iter().all(|(_, p)| p["selector"]["text"] != "Wi-Fi"), "a switch isn't pressed");
    r.app.sent.clear();

    // From another app: launched, then the recorded taps.
    r.app.stack.clear();
    let there = r.call("navigate_to", json!({"screen": "Item", "bundle_id": "a.b"})).expect("went");
    assert_eq!((&there["reached"], &there["current"]), (&json!(true), &json!("Item")), "{there}");
    assert_eq!(there["path"], json!(["Home", "List", "Item"]));
    assert_eq!(r.app.stack, ["Home", "List", "Item"]);
    assert_eq!(r.sent().first().map(String::as_str), Some("launch"));

    let g = r.call("nav_graph", json!({})).expect("graph");
    assert_eq!((&g["app"], &g["current"], &g["start"], &g["recording"]), (&json!("a.b"), &json!("Item"), &json!("Home"), &json!(false)));
    let e = r.call("navigate_to", json!({"screen": "Settings"})).expect_err("unknown");
    assert!(e.contains("Known: About, Home, Item, List"), "{e}");
}

#[test]
fn a_way_that_leads_elsewhere_now_is_reported_and_counted_against() {
    let mut r = Rig::new("nav-moved", &["Home"]);
    r.call("explore", json!({})).expect("explored");
    let g = r.call("nav_graph", json!({})).expect("graph");
    let about = g["transitions"].as_array().expect("t").iter().find(|t| t["to"] == "About").expect("a way to About")["id"].clone();
    r.app = app(&["Home"]);
    r.app.moved = true;
    let gone = r.call("navigate_to", json!({"via": about})).expect("answered");
    assert_eq!((&gone["reached"], &gone["current"]), (&json!(false), &json!("Item")), "{gone}");
    assert!(gone["error"].as_str().is_some_and(|e| e.contains("ended on `Item`, not on `About`")), "{gone}");
    let checked = r.call("explore", json!({"mode": "validate"})).expect("validated");
    let broken: Vec<&Value> = checked["transitions"].as_array().expect("t").iter().filter(|t| t["holds"] == json!(false)).collect();
    assert!(!broken.is_empty() && broken.iter().all(|t| t["to"] == "About" || t["from"] == "About"), "{checked}");
    let g = r.call("nav_graph", json!({})).expect("graph");
    let failures = g["transitions"].as_array().expect("t").iter().find(|t| t["id"] == about).map(|t| t["failures"].clone());
    assert_eq!(failures, Some(json!(3)), "asked for, checked, and on the way to check what leaves About");
}

#[test]
fn the_callers_own_calls_are_learned_by_the_element_they_hit() {
    let mut r = Rig::new("nav-record", &["Home"]);
    assert!(!r.store().any_recording());
    assert_eq!(r.call("nav_graph", json!({"action": "record"})).expect("on")["recording"], true);
    assert!(r.store().any_recording() && r.store().recording("dev") && !r.store().recording("other"));
    let store = r.store();
    // "List", by pixels.
    send_recorded(&mut r.app, Platform::Android, store.clone(), "tap", &json!({"device": "d", "x": 200, "y": 250})).expect("tapped");
    send_recorded(&mut r.app, Platform::Android, store, "button", &json!({"device": "d", "button": "back"})).expect("back");
    let g = r.call("nav_graph", json!({"action": "stop"})).expect("off");
    assert!(!r.store().any_recording());
    let ways: Vec<_> =
        g["transitions"].as_array().expect("t").iter().map(|t| (t["from"].clone(), t["to"].clone(), t["params"].clone())).collect();
    assert_eq!(
        ways,
        [(json!("Home"), json!("List"), json!({"selector": {"text": "List"}})), (json!("List"), json!("Home"), json!({"button": "back"}))]
    );
    assert_eq!(r.call("nav_graph", json!({"action": "clear"})).expect("cleared")["screens"], json!([]));
}

/// #4553
#[test]
fn a_call_leads_to_the_route_the_app_says_after_it_draws() {
    let mut r = Rig::new("nav-route", &["Home"]);
    r.app.route = Some(("Home", 0));
    r.call("nav_graph", json!({"action": "record"})).expect("on");
    let store = r.store();
    send_recorded(&mut r.app, Platform::Android, store, "tap", &json!({"device": "d", "x": 200, "y": 250})).expect("tapped");
    let g = r.call("nav_graph", json!({"action": "stop"})).expect("off");
    let ways: Vec<_> = g["transitions"].as_array().expect("t").iter().map(|t| (t["from"].clone(), t["to"].clone())).collect();
    assert_eq!(ways, [(json!("Home"), json!("List"))], "{g}");
}

#[test]
fn a_dry_run_sends_nothing_and_a_prompt_is_answered() {
    let mut r = Rig::new("nav-dry", &["Home"]);
    let plan = r.call("explore", json!({"dry_run": true})).expect("planned");
    assert_eq!((plan["plan"].as_array().map(Vec::len), r.app.sent.len()), (Some(2), 0), "{plan}");
    assert_eq!(plan["plan"][0]["params"], json!({"selector": {"text": "List"}}));
    r.app.prompt = true;
    r.call("explore", json!({"max_interactions": 1})).expect("explored");
    assert_eq!(r.app.sent[0], ("system_alert".to_owned(), json!({"device": "d", "press": "accept"})));
}

#[test]
fn a_keyboard_is_put_away_and_one_that_stays_is_never_pressed() {
    let mut r = Rig::new("nav-keyboard", &["Home"]);
    r.app.keyboard = Some(true);
    r.call("explore", json!({})).expect("explored");
    assert_eq!(r.app.sent[0], ("keyboard".to_owned(), json!({"device": "d", "hide": true})));
    assert!(r.app.sent.iter().any(|(_, p)| p["selector"]["text"] == "About"), "what was under it is pressed");

    let mut r = Rig::new("nav-keyboard-stays", &["Home"]);
    r.app.keyboard = Some(false);
    let found = r.call("explore", json!({"max_interactions": 6})).expect("explored");
    assert_eq!(r.sent().iter().filter(|m| *m == "keyboard").count(), 1, "told once: {found}");
    assert!(!found["stopped"].as_str().expect("why").contains("failed"), "{found}");
    // A list that reaches under it is swiped above it.
    r.app.stack = vec!["Home", "List"];
    let plan = r.call("explore", json!({"dry_run": true})).expect("planned");
    let swipe = plan["plan"].as_array().expect("plan").iter().find(|p| p["method"] == "swipe").expect("a list");
    assert!(swipe["params"]["y1"].as_i64().is_some_and(|y| y < 350), "{plan}");
}

#[test]
fn a_call_is_checked_before_the_device_is_read() {
    let bad = |method: &str, p: Value| Request::parse(method, &p).expect_err("refused");
    assert!(bad("nav_graph", json!({"action": "x"})).contains("read, record, stop or clear"));
    assert!(bad("nav_graph", json!({"action": "record", "bundle_id": "a"})).contains("leave out `bundle_id`"));
    assert!(bad("navigate_to", json!({})).starts_with("give `screen`"));
    assert!(bad("navigate_to", json!({"screen": "a", "via": 1})).contains("not both"));
    assert!(bad("explore", json!({"max_interactions": 0})).contains("1 to 1000"));
    assert!(bad("explore", json!({"strategy": "random"})).contains("breadth-first"));
    assert!(bad("explore", json!({"mode": "all"})).contains("validate"));
    assert!(bad("explore", json!({"reset_every": 3})).contains("`reset: true`"));
}

#[test]
fn a_screen_with_no_title_is_named_by_the_activity_in_front_whatever_the_window_event_said() {
    let mut r = Rig::new("nav-bare", &["Home"]);
    r.app.bare = true;
    let store = r.store();
    store.set_recording("dev", true).expect("on");
    send_recorded(&mut r.app, Platform::Android, store, "tap", &json!({"device": "d", "x": 200, "y": 250})).expect("tapped");
    let g = r.call("nav_graph", json!({"bundle_id": "a.b"})).expect("graph");
    let screens: Vec<_> = g["screens"].as_array().expect("screens").iter().map(|s| (&s["id"], &s["activity"])).collect();
    assert_eq!(
        screens,
        [(&json!("HomeActivity"), &json!("a.b/.HomeActivity")), (&json!("ListActivity"), &json!("a.b/.ListActivity"))],
        "{g}"
    );
    assert_eq!(g["current"], "ListActivity", "{g}");
}

#[test]
fn another_packages_screen_on_the_apps_task_is_closed_after_a_launch() {
    let mut r = Rig::new("nav-covered", &["Home", "Search"]);
    let found = r.call("explore", json!({"bundle_id": "a.b"})).expect("explored");
    assert_eq!(found["stopped"], "everything found was tried", "{found}");
    assert_eq!(found["new_screens"].as_array().map(Vec::len), Some(4), "{found}");
    assert_eq!(r.sent()[..2], ["launch", "button"]);
}

#[test]
fn an_app_slow_to_draw_is_launched_again_and_never_backed_out_of() {
    let mut r = Rig::new("nav-slow", &[]);
    r.app.blank_until = 9_000;
    r.call("explore", json!({"bundle_id": "a.b", "max_interactions": 1})).expect("explored");
    let sent = r.sent();
    assert!(sent.len() > 2 && sent[..sent.len() - 1].iter().all(|m| m == "launch"), "{sent:?}");
}
