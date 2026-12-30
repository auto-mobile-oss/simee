use std::collections::VecDeque;

use super::*;

/// A node of the fake screen: label, box, and what else the test needs.
pub(crate) fn node(id: &str, role: &str, label: &str, b: [i32; 4], extra: Value) -> Value {
    let mut n = json!({"key": id, "id": id, "role": role, "label": label, "enabled": true, "order": 0, "actions": ["click"],
        "bounds": {"x": b[0], "y": b[1], "width": b[2], "height": b[3]}, "native": {"flags": ["visible_to_user", "clickable"]}, "children": []});
    if let (Some(n), Value::Object(extra)) = (n.as_object_mut(), extra) {
        n.extend(extra);
    }
    n
}

pub(crate) fn screen(children: Vec<Value>) -> Value {
    let mut root = node("root", "group", "", [0, 0, 1000, 2000], json!({"actions": [], "native": {"flags": ["visible_to_user"]}}));
    root["children"] = json!(children);
    json!({"platform": "android", "source": "test", "seq": 1, "wire": 1, "frame": "full", "epoch": "e", "device_uptime_ms": 1, "read_ms": 1, "hash": "", "displays": [{"id": 0, "width": 1000, "height": 2000, "scale": 2.0, "rotation": 0}],
        "windows": [{"id": 7, "kind": "app", "app": "a.b", "display": 0, "layer": 1, "focused": true, "active": true, "pip": false, "hash": "",
            "bounds": {"x": 0, "y": 0, "width": 1000, "height": 2000}, "root": root}]})
}

pub(crate) fn button(label: &str, y: i32) -> Value {
    node(label, "button", label, [100, y, 200, 100], json!({}))
}

/// A device that shows its screens one read at a time (the last one stays), and keeps what it was sent.
#[derive(Default)]
pub(crate) struct Fake {
    pub(crate) screens: VecDeque<Value>,
    pub(crate) sent: Vec<(String, Value)>,
    pub(crate) now: u64,
    pub(crate) reads: u32,
    pub(crate) cancel_at: Option<u32>,
    /// Reads fail with this.
    pub(crate) fail: Option<String>,
    /// Only the first read fails with this.
    pub(crate) fail_first: Option<String>,
    /// How long the first read takes: a reader being started.
    pub(crate) first_read_ms: u64,
    /// How long the second does: a busy app.
    pub(crate) second_read_ms: u64,
    /// An app was just launched here.
    pub(crate) launched: bool,
    /// Whether the reads say a screen reader takes the touches, and whether each tap had an element for it.
    pub(crate) reader: bool,
    pub(crate) aimed: Vec<Option<Aim>>,
}

impl Fake {
    pub(crate) fn showing(screens: impl IntoIterator<Item = Value>) -> Fake {
        Fake { screens: screens.into_iter().collect(), ..Fake::default() }
    }

    fn call(&mut self, method: &str, p: Value) -> Result<Value, String> {
        assert!(wanted(method, &p), "{p}");
        run(self, Platform::Android, method, &p)
    }
}

impl Io for Fake {
    fn observe(&mut self) -> Result<Value, String> {
        self.reads += 1;
        if self.reader {
            reader_press::note(Takes::Yes);
        }
        if self.reads == 1 {
            self.now += self.first_read_ms;
        }
        if self.reads == 2 {
            self.now += self.second_read_ms;
        }
        if let Some(e) = self.fail_first.take() {
            return Err(e);
        }
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        if self.screens.len() > 1 { Ok(self.screens.pop_front().unwrap_or_default()) } else { Ok(self.screens[0].clone()) }
    }
    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        let mut answer = if method == "tap" { json!({"backend_used": "native"}) } else { Value::Null };
        if let Some(mode) = call.get("system_alerts") {
            answer["system_alerts"] = json!({"mode": mode});
        }
        if method == "tap" {
            self.aimed.push(reader_press::take_aim());
        }
        self.sent.push((method.to_owned(), call));
        Ok(answer)
    }
    fn now_ms(&mut self) -> u64 {
        self.now
    }
    fn sleep_ms(&mut self, ms: u64) {
        self.now += ms;
    }
    fn canceled(&mut self) -> bool {
        self.cancel_at.is_some_and(|n| self.reads >= n)
    }
    fn just_launched(&mut self) -> bool {
        std::mem::take(&mut self.launched)
    }
}

fn after_launch(screens: Vec<Value>) -> Fake {
    Fake { launched: true, ..Fake::showing(screens) }
}

#[test]
fn the_first_tap_after_a_launch_waits_until_its_target_holds_still_and_later_ones_dont() {
    let at = |y| screen(vec![button("Save", y)]);
    let ask = || json!({"device": "d", "selector": {"text": "Save"}});
    // The app adds a row above it 200 ms after it can first be read.
    let mut f = after_launch(vec![at(500), at(500), at(500), at(624)]);
    let r = f.call("tap", ask()).expect("tap");
    assert_eq!((&f.sent[0].1["y"], &r["target"]["y"]), (&json!(674), &json!(674)), "where it came to rest");
    assert_eq!(r["after_launch"], json!({"held_still": true, "waited_ms": 800, "reads": 8}));
    let (reads, now) = (f.reads, f.now);
    let r = f.call("tap", ask()).expect("again");
    assert_eq!((f.reads - reads, f.now - now, r.get("after_launch")), (1, 0, None), "one look, no wait");
}

#[test]
fn a_read_an_app_was_too_busy_to_answer_is_no_proof_that_its_target_held_still() {
    let at = |y| screen(vec![button("Save", y)]);
    let mut f = Fake { second_read_ms: 900, ..after_launch(vec![at(500), at(500), at(624)]) };
    let r = f.call("tap", json!({"device": "d", "selector": {"text": "Save"}})).expect("tap");
    assert_eq!((&f.sent[0].1["y"], &r["after_launch"]["held_still"]), (&json!(674), &json!(true)));
}

#[test]
fn a_target_that_never_holds_still_is_tapped_at_the_limit_and_the_answer_says_so() {
    let mut f = after_launch((0..100).map(|i| screen(vec![button("Save", 100 + 10 * i)])).collect());
    let r = f.call("tap", json!({"device": "d", "selector": {"text": "Save"}})).expect("tap");
    assert_eq!(r["after_launch"], json!({"held_still": false, "waited_ms": 4000, "reads": 40}));
    assert_eq!(f.sent[0].1["y"], json!(100 + 400 + 50), "where it was last seen");
}

#[test]
fn a_held_tap_waits_for_a_target_that_is_away_a_moment_and_misses_one_that_is_gone() {
    let (there, away) = (screen(vec![button("Save", 500)]), screen(vec![button("Loading", 100)]));
    let ask = || json!({"device": "d", "selector": {"text": "Save"}});
    let mut f = after_launch(vec![there.clone(), away.clone(), there.clone()]);
    let r = f.call("tap", ask()).expect("back");
    assert_eq!((f.sent.len(), &r["after_launch"]["waited_ms"]), (1, &json!(700)));
    let mut f = after_launch(vec![there.clone(), away]);
    let e = f.call("tap", ask()).expect_err("gone");
    assert!(e.contains("no element matches") && e.contains("nothing was sent"), "{e}");
    let mut f = Fake { cancel_at: Some(3), ..after_launch(vec![there]) };
    let e = f.call("tap", ask()).expect_err("canceled");
    assert!(e.contains("canceled"), "{e}");
    assert!(f.sent.is_empty());
}

#[test]
fn a_target_the_home_screen_still_covers_right_after_a_launch_is_waited_for() {
    let ios = |home: Vec<Value>| {
        let mut s = screen(vec![button("Save", 500)]);
        s["platform"] = json!("ios");
        let mut over = s["windows"][0].clone();
        (over["id"], over["kind"], over["app"], over["focused"]) =
            (json!(9), json!("system"), json!("com.apple.springboard"), json!(false));
        over["root"]["children"] = json!(home);
        s["windows"].as_array_mut().expect("windows").push(over);
        s
    };
    let opening = ios(vec![node("icons", "group", "Home screen icons", [50, 100, 900, 1800], json!({}))]);
    let ask = || json!({"device": "d", "selector": {"text": "Save"}});
    let mut f = after_launch(vec![opening.clone(), opening.clone(), ios(vec![])]);
    let r = f.call("tap", ask()).expect("tap");
    assert_eq!((&f.sent[0].1["y"], &r["after_launch"]["held_still"]), (&json!(550), &json!(true)));
    // With no launch, or when it stays covered, the answer names what is on top.
    let mut f = Fake::showing([opening.clone()]);
    let e = f.call("tap", ask()).expect_err("covered");
    assert!(e.contains("is covered") && f.reads == 1, "{e}");
    let mut f = after_launch(vec![opening]);
    let e = f.call("tap", ask()).expect_err("still covered");
    assert!(e.contains("Home screen icons") && f.sent.is_empty() && f.now >= HOLD_LIMIT_MS, "{e}");
}

#[test]
fn typing_into_a_field_right_after_a_launch_holds_its_tap_too() {
    let field = |y, focused: bool| screen(vec![node("f", "text_field", "Name", [100, y, 200, 100], json!({"focused": focused}))]);
    let mut screens = vec![field(300, false)];
    screens.extend(std::iter::repeat_n(field(424, false), 6));
    screens.push(field(424, true));
    let mut f = after_launch(screens);
    let r = f.call("type", json!({"device": "d", "selector": {"text": "Name"}, "text": "Ada"})).expect("type");
    assert_eq!((f.sent[0].0.as_str(), &f.sent[0].1["y"]), ("tap", &json!(474)));
    assert_eq!(r["after_launch"]["held_still"], json!(true));
}

#[test]
fn a_launch_holds_one_tap_and_not_long_after() {
    let udid = "a-launch-holds-one-tap";
    let now = Instant::now();
    assert!(!take_launch(udid, now), "nothing launched");
    launched("A-Launch-Holds-One-Tap");
    assert!(take_launch(udid, Instant::now()), "a UDID in either case");
    assert!(!take_launch(udid, Instant::now()), "once");
    launched(udid);
    assert!(!take_launch(udid, Instant::now() + LAUNCH_FRESH), "long up");
}

#[test]
fn a_tap_lands_on_the_element_and_keeps_the_rest_of_the_call() {
    let mut f = Fake::showing([screen(vec![button("Cancel", 100), button("Save", 500)])]);
    let r = f.call("tap", json!({"device": "d", "selector": {"text": "save"}, "hold_ms": 40, "wait_settled": true})).expect("tap");
    assert_eq!(f.sent, [("tap".to_owned(), json!({"device": "d", "x": 200, "y": 550, "hold_ms": 40, "wait_settled": true}))]);
    assert_eq!((&r["backend_used"], &r["target"]["label"], &r["target"]["window"]), (&json!("native"), &json!("Save"), &json!(7)));
}

#[test]
fn a_miss_sends_nothing_and_says_what_is_there() {
    let mut f = Fake::showing([screen(vec![button("Cancel", 100), button("Cancel all", 300)])]);
    let e = f.call("tap", json!({"device": "d", "selector": {"text": "Save"}})).expect_err("absent");
    assert!(e.contains("no element matches") && e.contains("nothing was sent") && e.contains("\"Cancel all\""), "{e}");
    let e = f.call("tap", json!({"device": "d", "selector": {"text": "Can", "selectionStrategy": "unique"}})).expect_err("two");
    assert!(e.contains("2 elements match"), "{e}");
    assert!(f.sent.is_empty());
}

#[test]
fn a_miss_names_the_parts_of_the_screen_the_tree_cant_see() {
    let mut s = screen(vec![button("Cancel", 100), button("Cancel all", 300)]);
    s["hidden_regions"] =
        json!([{"window": 7, "bounds": {"x": 0, "y": 400, "width": 1000, "height": 1500}, "reason": "r", "area_percent": 75}]);
    let mut f = Fake::showing([s]);
    let e = f.call("tap", json!({"device": "d", "selector": {"text": "Save"}})).expect_err("absent");
    assert!(e.contains("\"Cancel all\". It may be") && e.contains("1000x1500 at (0, 400) in window 7"), "{e}");
    let e = f.call("tap", json!({"device": "d", "selector": {"text": "Can", "selectionStrategy": "unique"}})).expect_err("two");
    assert!(!e.contains("hidden_regions"), "found, twice: {e}");
}

#[test]
fn search_ms_waits_for_the_element_and_gives_way_to_a_cancel() {
    let empty = || screen(vec![button("Loading", 100)]);
    let ask = json!({"device": "d", "selector": {"text": "Save"}, "search_ms": 1000});
    let mut f = Fake::showing([empty(), empty(), screen(vec![button("Save", 500)])]);
    f.call("tap", ask.clone()).expect("shows in the third read");
    assert_eq!((f.reads, f.sent.len()), (3, 1));
    let mut f = Fake::showing([empty()]);
    let e = f.call("tap", ask.clone()).expect_err("never");
    assert!(e.contains("within 1000 ms") && f.now == 1000 && f.sent.is_empty(), "{e}");
    let mut f = Fake { cancel_at: Some(2), ..Fake::showing([empty()]) };
    let e = f.call("tap", ask).expect_err("canceled");
    assert!(e.starts_with(sim_android::ui::NOT_SENT) && f.sent.is_empty(), "{e}");
}

/// A settings row: the row is clickable and named, the switch inside it is the toggle.
fn row(on: bool) -> Value {
    let mut row = node("row", "group", "Wi-Fi", [0, 400, 1000, 200], json!({}));
    let quiet = json!({"checked": on, "actions": [], "native": {"flags": ["visible_to_user"]}});
    row["children"] = json!([node("sw", "switch", "", [800, 450, 150, 100], quiet)]);
    screen(vec![row, button("Other", 900)])
}

#[test]
fn ensure_checked_taps_only_a_toggle_in_the_other_state() {
    let ask = |on: bool| json!({"device": "d", "selector": {"text": "Wi-Fi"}, "ensure_checked": on});
    let mut f = Fake::showing([row(true)]);
    let r = f.call("tap", ask(true)).expect("already on");
    assert_eq!((&r["skipped"], &r["checked"], f.sent.len()), (&json!("already-checked"), &json!(true), 0));

    let mut f = Fake::showing([row(true), row(true), row(false)]);
    let r = f.call("tap", ask(false)).expect("turned off");
    assert_eq!((&r["checked"], f.sent.len(), f.reads), (&json!(false), 1, 3));

    let mut f = Fake::showing([row(true)]);
    let e = f.call("tap", ask(false)).expect_err("it never flips");
    assert!(e.contains("was tapped, but it is checked: true"), "{e}");
    assert_eq!((f.sent.len(), f.now), (1, 750));

    let e = f.call("tap", json!({"device": "d", "selector": {"text": "Other"}, "ensure_checked": true})).expect_err("a button");
    assert!(e.contains("not a toggle") && f.sent.len() == 1, "{e}");
}

pub(crate) fn field(focused: bool) -> Value {
    screen(vec![node("f", "text_field", "Name", [100, 300, 800, 100], json!({"focused": focused, "focusable": true}))])
}

#[test]
fn type_focuses_the_field_first_and_types_nothing_without_the_focus() {
    let ask = json!({"device": "d", "text": "hi", "selector": {"text": "Name"}, "mode": "keys"});
    let mut f = Fake::showing([field(false), field(false), field(true)]);
    f.call("type", ask.clone()).expect("typed");
    let typed = json!({"device": "d", "text": "hi", "mode": "keys"});
    assert_eq!(f.sent, [("tap".to_owned(), json!({"device": "d", "x": 500, "y": 350})), ("type".to_owned(), typed.clone())]);

    let mut f = Fake::showing([field(true)]);
    f.call("type", ask.clone()).expect("typed");
    assert_eq!(f.sent, [("type".to_owned(), typed)], "a field with the focus keeps its cursor");

    let mut f = Fake::showing([field(false)]);
    let e = f.call("type", ask).expect_err("no focus");
    assert!(e.contains("nothing was typed") && f.sent.len() == 1, "{e}");
}

#[test]
fn the_tap_that_focuses_a_field_answers_alerts_as_the_typing_does() {
    let mut f = Fake::showing([field(false), field(true)]);
    let r = f.call("type", json!({"device": "d", "text": "hi", "selector": {"text": "Name"}, "system_alerts": "deny"})).expect("typed");
    assert_eq!(
        f.sent.iter().map(|(m, p)| (m.as_str(), &p["system_alerts"])).collect::<Vec<_>>(),
        [("tap", &json!("deny")), ("type", &json!("deny"))]
    );
    assert_eq!((&r["system_alerts"], &r["focus_system_alerts"]), (&json!({"mode": "deny"}), &json!({"mode": "deny"})));
}

#[test]
fn a_drag_takes_elements_points_or_one_of_each() {
    let two = || screen(vec![button("A", 100), button("B", 900)]);
    let mut f = Fake::showing([two()]);
    f.call("drag_and_drop", json!({"device": "d", "from": {"text": "A"}, "to": {"text": "B"}, "hold_ms": 700})).expect("drag");
    f.call("drag_and_drop", json!({"device": "d", "from": {"text": "A"}, "to": {"x": 5, "y": 6}})).expect("drag");
    assert_eq!(f.sent[0].1, json!({"device": "d", "from": {"x": 200, "y": 150}, "to": {"x": 200, "y": 950}, "hold_ms": 700}));
    assert_eq!(f.sent[1].1["to"], json!({"x": 5, "y": 6}));
    let e = f.call("drag_and_drop", json!({"device": "d", "from": {"text": "A"}, "to": {"text": "C"}})).expect_err("no C");
    assert!(e.contains("nothing was sent") && f.sent.len() == 2, "{e}");
    // #5112: what is only on another display is said to be there.
    let mut far = two();
    let mut there = screen(vec![button("C", 100)])["windows"][0].clone();
    (there["id"], there["display"]) = (json!(20), json!(2));
    let mut display = far["displays"][0].clone();
    display["id"] = json!(2);
    far["displays"].as_array_mut().expect("displays").push(display);
    far["windows"].as_array_mut().expect("windows").push(there);
    let mut f = Fake::showing([far]);
    let e = f.call("drag_and_drop", json!({"device": "d", "from": {"text": "A"}, "to": {"text": "C"}})).expect_err("elsewhere");
    assert!(e.contains("display 2") && e.ends_with("On screen: \"A\", \"B\"") && f.sent.is_empty(), "{e}");
    let e = f.call("swipe", json!({"device": "d", "direction": "up", "container": {"text": "C"}})).expect_err("elsewhere");
    assert!(e.contains("display 2") && f.sent.is_empty(), "{e}");
    assert!(!wanted("drag_and_drop", &json!({"from": {"x": 1, "y": 2}, "to": {"x": 1}})), "points go straight through");
}

/// A list 1000 high at y 500, its rows from `first`.
fn list(first: i32) -> Value {
    let list_native = json!({"native": {"flags": ["visible_to_user", "scrollable"]}, "actions": ["scroll_forward"]});
    let mut list = node("list", "list", "", [0, 500, 1000, 1000], list_native);
    list["children"] = json!((0..5).map(|i| button(&format!("Row {}", first + i), 500 + i * 200)).collect::<Vec<_>>());
    screen(vec![button("Title", 0), list])
}

#[test]
fn a_direction_swipes_across_the_list() {
    let mut f = Fake::showing([list(0)]);
    f.call("swipe", json!({"device": "d", "direction": "up", "duration_ms": 200})).expect("swipe");
    f.call("scroll", json!({"device": "d", "direction": "down"})).expect("scroll");
    f.call("swipe", json!({"device": "d", "direction": "left", "container": {"text": "Title"}})).expect("swipe");
    assert_eq!(f.sent[0].1, json!({"device": "d", "x1": 500, "y1": 1400, "x2": 500, "y2": 600, "duration_ms": 200}));
    assert_eq!(f.sent[1].1, json!({"device": "d", "x": 500, "y": 1000, "dx": 0, "dy": 800}));
    assert_eq!(f.sent[2].1, json!({"device": "d", "x1": 280, "y1": 50, "x2": 120, "y2": 50}));
}

#[test]
fn look_for_swipes_until_the_element_shows() {
    let mut f = Fake::showing([list(0), list(4), list(4), list(8)]);
    let r = f.call("swipe", json!({"device": "d", "direction": "up", "look_for": {"text": "Row 9", "match": "exact"}})).expect("found");
    assert_eq!((&r["found"], &r["swipes"], &r["element"]["y"]), (&json!(true), &json!(2), &json!(700)));
    assert!(f.sent.iter().all(|(m, c)| m == "swipe" && c["duration_ms"] == 600), "{:?}", f.sent);
    let mut f = Fake::showing([list(0)]);
    let e = f.call("scroll", json!({"device": "d", "direction": "down", "look_for": {"text": "Nope"}})).expect_err("absent");
    assert!(e.contains("both directions"), "{e}");
}

#[test]
fn a_call_that_mixes_or_misuses_the_parameters_is_refused_before_a_read() {
    let mut f = Fake::showing([screen(vec![button("Save", 500)])]);
    for (method, p, says) in [
        ("tap", json!({"selector": {"text": "Save"}, "x": 1}), "not both"),
        ("tap", json!({"selector": "Save"}), "an object"),
        ("tap", json!({"selector": {"txt": "Save"}}), "not a selector key"),
        ("tap", json!({"ensure_checked": true, "x": 1, "y": 2}), "go with `selector`"),
        ("tap", json!({"selector": {"text": "Save"}, "ensure_checked": true, "retry_if_no_change": true}), "flip it back"),
        ("tap", json!({"selector": {"text": "Save"}, "search_ms": 60_000}), "at most 12000"),
        ("tap", json!({"selector": {"text": "Save"}, "display": "car"}), "main display"),
        ("tap", json!({"selector": {"text": "Save"}, "direction": "up"}), "takes no `direction`"),
        ("type", json!({"selector": {"text": "Save"}, "text": "a", "mode": "nope"}), "keys, paste or auto"),
        ("swipe", json!({"direction": "north"}), "up, down, left or right"),
        ("swipe", json!({"look_for": {"text": "Save"}}), "give `direction`"),
        ("swipe", json!({"direction": "up", "x1": 4}), "not both"),
        ("swipe", json!({"direction": "up", "max_swipes": 3}), "limits a search"),
        ("swipe", json!({"direction": "up", "look_for": {"text": "a"}, "max_swipes": 0}), "count from 1"),
        ("drag_and_drop", json!({"from": {"x": 1, "y": 1}, "to": {"x": 2, "y": 2}, "search_ms": 5}), "goes with an element"),
    ] {
        let e = f.call(method, p.clone()).expect_err(says);
        assert!(e.contains(says), "{p}: {e}");
    }
    assert_eq!((f.reads, f.sent.len()), (0, 0));
}

#[test]
fn a_gesture_with_neither_pixels_nor_an_element_names_both() {
    let e = check_points("tap", &json!({"x": 1})).expect_err("no y");
    assert_eq!(e, "`tap` needs `x`, `y` in pixels, or `selector`, the element to tap");
    assert!(check_points("swipe", &json!({"x1": 1, "y1": 1, "x2": 1, "y2": 1})).is_ok() && check_points("type", &json!({})).is_ok());
}

/// SwiftUI's switch as iOS lists it: the switch holds its label, a button, and the knob's own switch.
#[test]
fn an_ios_switch_is_flipped_at_its_knob() {
    let ios = |on: bool| {
        let still = json!({"checked": on, "actions": []});
        let mut outer = node("outer", "switch", "Dark Appearance", [100, 550, 800, 80], still.clone());
        let label = node("label", "button", "Dark Appearance", [100, 560, 400, 60], json!({}));
        outer["children"] = json!([label, node("knob", "switch", "", [700, 550, 200, 80], still)]);
        let mut frame = screen(vec![outer]);
        frame["platform"] = json!("ios");
        frame
    };
    let mut f = Fake::showing([ios(false), ios(true)]);
    let ask = json!({"device": "d", "selector": {"text": "Dark Appearance"}, "ensure_checked": true});
    let r = run(&mut f, Platform::Ios, "tap", &ask).expect("flipped");
    assert_eq!((&r["checked"], &f.sent[0].1), (&json!(true), &json!({"device": "d", "x": 800, "y": 590, "hold_ms": 80})));
}

/// iOS's Settings lists a row as a cell and a button inside it: the tap says it took the two as one (#4580).
#[test]
fn a_unique_tap_on_an_ios_row_listed_twice_names_the_other_match() {
    let id = json!({"identifier": "MOTION"});
    let mut cell = node("cell", "button", "Motion", [0, 300, 1000, 100], id.clone());
    cell["children"] = json!([node("content", "button", "Motion", [20, 310, 900, 80], id)]);
    let mut frame = screen(vec![cell]);
    frame["platform"] = json!("ios");
    let tap = |selector: Value| {
        let mut f = Fake::showing([frame.clone()]);
        run(&mut f, Platform::Ios, "tap", &json!({"device": "d", "selector": selector})).expect("tapped")["target"].clone()
    };
    let unique = tap(json!({"text": "Motion", "selectionStrategy": "unique"}));
    assert_eq!((&unique["key"], &unique["merged"]), (&json!("cell"), &json!(["content"])), "{unique}");
    assert!(tap(json!({"text": "Motion"})).get("merged").is_none(), "only `unique` counts");
}

/// iOS's Settings: a row and the search field are both `Search`, and the field moves up with the keyboard.
#[test]
fn type_prefers_the_field_and_follows_it() {
    let at = |y: i32, focused: bool| {
        let field = node("field", "text_field", "Name", [0, y, 900, 80], json!({"focused": focused, "focusable": true}));
        screen(vec![button("Name", 300), field])
    };
    let mut f = Fake::showing([at(1800, false), at(1100, true)]);
    f.call("type", json!({"device": "d", "text": "hi", "selector": {"text": "Name"}})).expect("typed");
    assert_eq!((&f.sent[0].1["y"], f.sent[1].0.as_str()), (&json!(1840), "type"));
}

/// The knob is under the keyboard: a tap at its middle would press a key (#5107).
#[test]
fn an_ios_switch_under_the_keyboard_is_not_tapped() {
    let mut switch = node("knob", "switch", "Dark Appearance", [100, 1500, 800, 80], json!({"checked": false}));
    switch["actions"] = json!([]);
    let mut frame = screen(vec![switch]);
    frame["platform"] = json!("ios");
    let mut keys = frame["windows"][0].clone();
    keys["id"] = json!(9);
    keys["kind"] = json!("keyboard");
    keys["bounds"] = json!({"x": 0, "y": 1400, "width": 1000, "height": 600});
    keys["root"] = node("keys", "group", "", [0, 1400, 1000, 600], json!({"actions": []}));
    keys["root"]["children"] = json!([node("q", "key", "q", [0, 1400, 1000, 600], json!({}))]);
    frame["windows"].as_array_mut().expect("windows").insert(0, keys);
    let mut f = Fake::showing([frame]);
    let ask = json!({"device": "d", "selector": {"text": "Dark Appearance"}, "ensure_checked": true});
    let e = run(&mut f, Platform::Ios, "tap", &ask).expect_err("covered");
    assert!(f.sent.is_empty(), "{e}");
}

#[test]
fn type_finds_a_field_by_its_hint_beside_a_caption_of_the_same_text() {
    // #5113: the caption's text matches first, and typing needs the field.
    let caption = || node("c", "text", "Phone", [0, 100, 90, 50], json!({"actions": [], "native": {"flags": ["visible_to_user"]}}));
    let field = |value: &Value, focused: bool| {
        let native = json!({"flags": ["visible_to_user", "clickable"], "hint": "Phone"});
        let extra = json!({"label": null, "value": value, "hint": "Phone", "focused": focused, "focusable": true, "native": native});
        node("f", "text_field", "", [100, 300, 800, 100], extra)
    };
    for value in [Value::Null, json!("123")] {
        let mut f = Fake::showing([screen(vec![caption(), field(&value, false)]), screen(vec![caption(), field(&value, true)])]);
        f.call("type", json!({"device": "d", "text": "555", "selector": {"text": "Phone"}, "mode": "keys"})).expect("typed");
        assert_eq!((&f.sent[0].1["y"], f.sent[1].0.as_str()), (&json!(350), "type"), "{value}: {:?}", f.sent);
        // One field has the hint, so it is unique and the first.
        for certain in [json!({"text": "Phone", "selectionStrategy": "unique"}), json!({"text": "Phone", "index": 0})] {
            let mut f = Fake::showing([screen(vec![caption(), field(&value, false)]), screen(vec![caption(), field(&value, true)])]);
            f.call("type", json!({"device": "d", "text": "555", "selector": certain, "mode": "keys"})).expect("typed");
            assert_eq!(f.sent[0].1["y"], json!(350), "{certain}");
        }
    }
    // A tap by the same text is still the caption's.
    let mut f = Fake::showing([screen(vec![caption(), field(&Value::Null, false)])]);
    f.call("tap", json!({"device": "d", "selector": {"text": "Phone"}})).expect("tapped");
    assert_eq!(f.sent[0].1["y"], json!(125));
}

#[test]
fn every_tap_by_selector_hands_its_element_to_a_screen_readers_press_and_costs_nothing_without_one() {
    let wifi = |on: bool| screen(vec![node("wifi", "switch", "Wi-Fi", [100, 500, 200, 100], json!({"checked": on}))]);
    let field = |focused: bool| screen(vec![node("name", "text_field", "Name", [100, 500, 200, 100], json!({"focused": focused}))]);
    let cases = [
        ("tap", json!({"device": "d", "selector": {"text": "Wi-Fi"}}), vec![wifi(false)], "wifi"),
        ("tap", json!({"device": "d", "selector": {"text": "Wi-Fi"}, "ensure_checked": true}), vec![wifi(false), wifi(true)], "wifi"),
        ("type", json!({"device": "d", "selector": {"text": "Name"}, "text": "Ada"}), vec![field(false), field(true)], "name"),
    ];
    for (method, p, screens, key) in cases {
        let run = |reader| {
            let mut f = Fake { reader, ..Fake::showing(screens.clone()) };
            f.call(method, p.clone()).expect(method);
            f
        };
        let (off, on) = (run(false), run(true));
        assert_eq!(off.aimed, [None], "{p}");
        reader_press::note(Takes::Yes);
        let aim = Aim::of(&parsed(&screens[0]).expect("frame"), 7, key);
        assert!(aim.is_some() && on.aimed == [aim], "{p}: {:?}", on.aimed);
        assert_eq!((off.sent, off.reads, off.now), (on.sent, on.reads, on.now), "{p}: the same calls and reads around it");
    }
}
