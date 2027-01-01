use super::*;
use crate::by_selector::tests::{node, screen};

/// A chooser of `apps` (label, package), four rows to a page, that opens, scrolls and closes.
struct Chooser {
    apps: Vec<(&'static str, &'static str)>,
    collapsed: bool,
    top: usize,
    open: bool,
    /// Rows carry their list index (API 31 and newer).
    indexed: bool,
    stuck: bool,
    /// A target asks which of its activities to open; whether it asks now, and since when that shows.
    asks: bool,
    asking: bool,
    asks_at: u64,
    sent: Vec<(String, Value)>,
    now: u64,
    /// The reads say that TalkBack takes the touches; the element each tap was for.
    reader: bool,
    aimed: Vec<Option<String>>,
}

const PAGE: usize = 4;

impl Chooser {
    fn new(apps: &[(&'static str, &'static str)]) -> Chooser {
        Chooser {
            apps: apps.to_vec(),
            collapsed: false,
            top: 0,
            open: true,
            indexed: true,
            stuck: false,
            asks: false,
            asking: false,
            asks_at: 0,
            sent: Vec::new(),
            now: 0,
            reader: false,
            aimed: Vec::new(),
        }
    }

    fn sheet(&self) -> Value {
        let flags = |all: &[&str]| json!({"flags": all, "package": "com.android.intentresolver"});
        let plain = |key: &str, id: &str, bounds, more: Value| {
            let mut n = node(
                key,
                "group",
                "",
                bounds,
                json!({"label": null, "identifier": id, "actions": [], "native": flags(&["visible_to_user"])}),
            );
            n.as_object_mut().expect("node").extend(more.as_object().expect("object").clone());
            n
        };
        let shown = if self.collapsed { 1 } else { PAGE };
        let rows: Vec<Value> = self.apps.iter().enumerate().skip(self.top).take(shown).map(|(i, (label, package))| {
            let y = 1000 + 100 * i32::try_from(i - self.top).expect("small");
            let text = node(&format!("t{i}"), "text", label, [0, y, 900, 90],
                json!({"identifier": "android:id/text1", "actions": [], "native": {"flags": ["visible_to_user"], "text": label, "package": package}}));
            let mut native = flags(&["visible_to_user", "clickable"]);
            if self.indexed {
                native["collection_item"] = json!({"row": i, "column": 0});
            }
            node(&format!("r{i}"), "group", "", [0, y, 900, 90], json!({"label": null, "actions": ["click"], "native": native, "children": [text]}))
        }).collect();
        let header = plain("h", "android:id/chooser_header", [0, 900, 900, 90], json!({}));
        let mut turns = Vec::new();
        if !self.collapsed {
            turns.extend((self.top + PAGE < self.apps.len()).then_some("scroll_forward"));
            turns.extend((self.top > 0).then_some("scroll_backward"));
        }
        let list = plain("l", "android:id/resolver_list", [0, 1000, 900, 400], json!({"children": rows, "actions": turns}));
        let actions = if self.collapsed { json!(["expand"]) } else { json!([]) };
        plain("p", "android:id/contentPanel", [0, 900, 900, 500], json!({"actions": actions, "children": [header, list]}))
    }
}

impl Io for Chooser {
    fn observe(&mut self) -> Result<Value, String> {
        let mut frame = screen(if self.open { vec![self.sheet()] } else { vec![] });
        let asking = self.asking && self.now >= self.asks_at;
        if asking {
            let row = |key: &str, says: &str| node(key, "text", says, [0, 1000, 900, 90], json!({"identifier": "android:id/text"}));
            let id = json!({"identifier": "com.android.intentresolver:id/chooser_dialog_content", "children": [row("a", "Chat"), row("b", "Mail")]});
            frame = screen(vec![node("d", "group", "", [0, 900, 900, 300], id)]);
        }
        if self.open || asking {
            frame["windows"][0]["app"] = json!("com.android.intentresolver");
        }
        frame["backend_used"] = json!("native");
        if self.reader {
            reader_press::note(Takes::Yes);
        }
        Ok(frame)
    }
    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        let last = self.apps.len().saturating_sub(PAGE);
        let aim = reader_press::sent_for(Platform::Android, method)?;
        if method == "tap" {
            self.aimed.push(aim);
        }
        match method {
            "act" => match (call["key"].as_str(), call["action"].as_str()) {
                (Some("p"), Some("expand")) => self.collapsed = false,
                (Some("l"), Some("scroll_forward")) => self.top = (self.top + 3).min(last),
                (Some("l"), Some("scroll_backward")) => self.top = self.top.saturating_sub(3),
                other => return Err(format!("{other:?}")),
            },
            "swipe" if self.collapsed => self.collapsed = false,
            "swipe" if call["y1"].as_i64() > call["y2"].as_i64() => self.top = (self.top + 2).min(last),
            "swipe" => self.top = self.top.saturating_sub(2),
            "tap" if self.asks => (self.open, self.asking, self.asks_at) = (false, true, self.now + 400),
            "global_action" if self.asking => (self.open, self.asking) = (true, false),
            "tap" | "global_action" => self.open = self.stuck,
            "apps" if call["type"] == "all" => {
                let label = if call["search"] == "com.nameless" { Value::Null } else { json!("Playground") };
                return Ok(json!({"apps": [{"bundle_id": "dev.jasonpearson.playground.debug", "label": "Other"},
                    {"bundle_id": call["search"], "label": label}]}));
            }
            other => return Err(format!("{other} isn't a share sheet's")),
        }
        self.sent.push((method.into(), call));
        Ok(json!({}))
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

fn call(d: &mut Chooser, p: Value) -> Result<Value, String> {
    run(d, Platform::Android, &p, &Request::parse(&p)?)
}

const APPS: [(&str, &str); 7] = [
    ("Chrome", "com.android.chrome"),
    ("Drive", "com.google.drive"),
    ("Gmail", "com.google.gm"),
    ("Messages", "com.google.messages"),
    ("Photos", "com.google.photos"),
    ("Playground", "dev.jasonpearson.playground"),
    ("Print", "com.android.printspooler"),
];

#[test]
fn the_targets_are_listed_and_nothing_is_sent() {
    let mut d = Chooser::new(&APPS);
    let v = call(&mut d, json!({"device": "p", "action": "list"})).expect("lists");
    let labels: Vec<&str> = v["targets"].as_array().expect("targets").iter().filter_map(|t| t["label"].as_str()).collect();
    assert_eq!(labels, ["Chrome", "Drive", "Gmail", "Messages"], "{v}");
    assert_eq!(
        (v["kind"].as_str(), v["targets"][0]["app_id"].as_str(), v["backend_used"].as_str()),
        (Some("android_intentresolver"), Some("com.android.chrome"), Some("native")),
        "{v}"
    );
    assert!(d.sent.is_empty());
}

#[test]
fn a_target_down_the_list_of_a_collapsed_sheet_is_found_and_tapped_where_it_is() {
    for indexed in [true, false] {
        for p in [json!({"label": "Playground"}), json!({"bundle_id": "dev.jasonpearson.playground"}), json!({"label": "Chrome"})] {
            let mut d = Chooser { collapsed: true, indexed, ..Chooser::new(&APPS) };
            let mut p = p;
            p["device"] = json!("p");
            p["action"] = json!("select");
            let v = call(&mut d, p.clone()).unwrap_or_else(|e| panic!("{p}: {e}"));
            let wanted = if p["label"] == "Chrome" { 0 } else { 5 };
            assert_eq!((v["selected"]["label"].as_str(), v["closed"].as_bool()), (Some(APPS[wanted].0), Some(true)), "{v}");
            let (method, tap) = d.sent.last().expect("a tap");
            let y = 1000 + 100 * i64::try_from(wanted - d.top).expect("shown") + 45;
            assert_eq!(
                (method.as_str(), tap["x"].as_i64(), tap["y"].as_i64(), tap["device"].as_str()),
                ("tap", Some(450), Some(y), Some("p")),
                "{p}"
            );
            assert_eq!(d.sent.iter().filter(|(m, _)| m == "tap").count(), 1);
        }
    }
}

/// API 36's rows name no package: the app is found by the name it goes by.
#[test]
fn a_package_no_row_names_is_found_by_its_app_s_name() {
    let apps: Vec<_> = APPS.iter().map(|(label, _)| (*label, "")).collect();
    let mut d = Chooser { collapsed: true, ..Chooser::new(&apps) };
    let v = call(&mut d, json!({"device": "p", "action": "select", "bundle_id": "dev.jasonpearson.playground"})).expect("selects");
    assert_eq!(
        (v["selected"]["label"].as_str(), v["selected"]["app_id"].as_str()),
        (Some("Playground"), Some("dev.jasonpearson.playground"))
    );
    let e = call(&mut Chooser::new(&apps), json!({"device": "p", "action": "select", "bundle_id": "com.nameless"})).expect_err("no name");
    assert!(e.contains("give `label`"), "{e}");
}

#[test]
fn a_label_two_targets_have_is_refused_on_one_page_or_two() {
    for second in [2, 6] {
        let mut apps = APPS;
        apps[second] = ("Chrome", "org.other");
        let mut d = Chooser::new(&apps);
        let e = call(&mut d, json!({"device": "p", "action": "select", "label": "Chrome"})).expect_err("ambiguous");
        assert!(e.contains("names 2 targets") && e.contains("org.other"), "{e}");
        assert!(d.sent.iter().all(|(m, _)| m == "swipe"), "nothing is tapped");
        let v = call(&mut Chooser::new(&apps), json!({"device": "p", "action": "select", "bundle_id": "org.other"}))
            .expect("its package is its own");
        assert_eq!(v["selected"]["app_id"], "org.other");
    }
}

#[test]
fn no_target_and_no_sheet_say_so() {
    let e = call(&mut Chooser::new(&APPS), json!({"device": "p", "action": "select", "label": "Nope"})).expect_err("none");
    assert!(e.contains("label `Nope`") && e.contains("`Chrome`") && e.contains("`Print`"), "{e}");
    for p in [json!({"action": "list"}), json!({"action": "dismiss"}), json!({"action": "select", "label": "x"})] {
        let mut d = Chooser { open: false, ..Chooser::new(&APPS) };
        assert!(call(&mut d, p).expect_err("closed").contains("no share sheet is open"));
        assert!(d.sent.is_empty());
    }
}

#[test]
fn a_sheet_is_dismissed_and_seen_to_go() {
    let mut d = Chooser::new(&APPS);
    let v = call(&mut d, json!({"device": "p", "action": "dismiss"})).expect("closes");
    assert_eq!(v["closed"], true);
    assert_eq!((d.sent[0].0.as_str(), d.sent[0].1["action"].as_str()), ("global_action", Some("back")));
    let mut d = Chooser { stuck: true, ..Chooser::new(&APPS) };
    assert!(call(&mut d, json!({"device": "p", "action": "dismiss"})).expect_err("stuck").contains("still open"));
}

/// iOS's sheet: a cell on the screen and one its table has scrolled out.
struct Activity {
    shown: bool,
    open: bool,
    /// VoiceOver's press of a target does nothing.
    inert: bool,
    sent: Vec<(String, Value)>,
    reader: bool,
    now: u64,
    aimed: Vec<Option<String>>,
}

impl Io for Activity {
    fn observe(&mut self) -> Result<Value, String> {
        let cell = |key: &str, label: &str, y: i32| {
            node(
                key,
                "button",
                label,
                [0, y, 300, 50],
                json!({"identifier": "actionGroupCell", "actions": ["click"], "native": {"class": "UITableViewCell"}}),
            )
        };
        let last = if self.shown { 700 } else { 5000 };
        let sheet = node(
            "s",
            "group",
            "",
            [0, 400, 1080, 2000],
            json!({"identifier": "ShareSheet.RemoteContainerView", "actions": [], "children": [cell("a", "Copy", 500), cell("b", "Print", last)]}),
        );
        let region = node("d", "button", "dismiss popup", [0, 0, 1080, 2400], json!({"identifier": "PopoverDismissRegion"}));
        let mut frame = screen(if self.open { vec![region, sheet] } else { vec![] });
        frame["platform"] = json!("ios");
        if self.reader {
            reader_press::note(Takes::Yes);
        }
        Ok(frame)
    }
    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        let aim = reader_press::sent_for(Platform::Ios, method)?;
        if method == "tap" {
            self.aimed.push(aim);
        }
        if method == "act" && call["action"] == "show_on_screen" {
            self.shown = true
        } else if !(method == "act" && self.inert) {
            self.open = false
        }
        self.sent.push((method.into(), call));
        self.now += 100;
        Ok(json!({"accepted": true, "via": "hid", "gesture": "double_tap_hold"}))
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

#[test]
fn an_ios_target_out_of_sight_is_brought_onto_the_screen_first() {
    let ask = |p: Value| {
        let mut d = Activity { shown: false, open: true, inert: false, now: 0, sent: Vec::new(), reader: false, aimed: Vec::new() };
        let r = run(&mut d, Platform::Ios, &p, &Request::parse(&p).expect("a request"));
        (r, d.sent)
    };
    let (r, sent) = ask(json!({"device": "i", "action": "select", "label": "Print"}));
    assert_eq!(r.expect("selects")["selected"]["label"], "Print");
    assert_eq!((sent[0].0.as_str(), sent[0].1["action"].as_str(), sent[0].1["key"].as_str()), ("act", Some("show_on_screen"), Some("b")));
    assert_eq!((sent[1].0.as_str(), sent[1].1["y"].as_i64()), ("tap", Some(725)));
    let (r, sent) = ask(json!({"device": "i", "action": "select", "label": "Copy"}));
    assert!(r.is_ok() && sent.len() == 1, "one in sight is only tapped");
    let (r, sent) = ask(json!({"device": "i", "action": "dismiss"}));
    assert!(r.is_ok() && sent[0].1["y"].as_i64() < Some(400), "a tap above the sheet: {sent:?}");
    let (r, _) = ask(json!({"device": "i", "action": "select", "bundle_id": "com.x"}));
    assert!(r.expect_err("no packages").contains("give `label`"));
}

#[test]
fn a_call_that_asks_for_nothing_whole_is_refused() {
    for (p, says) in [
        (json!({}), "missing `action`"),
        (json!({"action": "open"}), "list, select or dismiss"),
        (json!({"action": "select"}), "missing `label`"),
        (json!({"action": "select", "label": "a", "bundle_id": "b"}), "not both"),
        (json!({"action": "list", "label": "a"}), "action select"),
        (json!({"action": "select", "label": " "}), "`label` is empty"),
    ] {
        let e = Request::parse(&p).expect_err(says);
        assert!(e.contains(says), "{p}: {e}");
    }
}

#[test]
fn a_target_that_asks_which_activity_has_not_closed_the_sheet() {
    let mut c = Chooser::new(&[("Mail", "com.mail")]);
    c.asks = true;
    let p = json!({"device": "d", "action": "select", "label": "Mail"});
    let out = run(&mut c, Platform::Android, &p, &Request::parse(&p).expect("a request")).expect("selected");
    assert_eq!((&out["closed"], &out["choices"]), (&json!(false), &json!(["Chat", "Mail"])), "{out}");
    let e = run(&mut c, Platform::Android, &p, &Request::List).expect_err("asks");
    assert!(e.contains("`Chat`, `Mail`"), "{e}");
    let out = run(&mut c, Platform::Android, &p, &Request::Dismiss).expect("dismissed");
    assert_eq!((&out["closed"], c.open, c.asking), (&json!(true), false, false), "{out}");
}

#[test]
fn with_talkback_on_the_sheet_is_worked_by_actions_and_the_target_pressed_once() {
    for (label, key) in [("Playground", "r5"), ("Chrome", "r0")] {
        let mut d = Chooser { collapsed: true, reader: true, ..Chooser::new(&APPS) };
        let v = call(&mut d, json!({"device": "p", "action": "select", "label": label})).expect("selects");
        assert_eq!((&v["selected"]["label"], &v["closed"]), (&json!(label), &json!(true)), "{v}");
        assert_eq!(d.aimed, [Some(key.to_owned())]);
        assert!(d.sent.iter().all(|(m, _)| m != "swipe"), "TalkBack takes a swipe: {:?}", d.sent);
    }
    let mut d = Chooser { collapsed: true, ..Chooser::new(&APPS) };
    call(&mut d, json!({"device": "p", "action": "select", "label": "Playground"})).expect("selects");
    assert_eq!(d.aimed, [None], "with it off, a tap");
    assert!(d.sent.iter().all(|(m, _)| m != "act"), "and drags: {:?}", d.sent);
}

#[test]
fn with_voiceover_on_a_cell_is_pressed_and_the_tap_beside_the_sheet_is_refused() {
    let ask = |inert: bool, p: Value| {
        let mut d = Activity { shown: false, open: true, inert, now: 0, sent: Vec::new(), reader: true, aimed: Vec::new() };
        (run(&mut d, Platform::Ios, &p, &Request::parse(&p).expect("a request")), d)
    };
    let print = || json!({"device": "i", "action": "select", "label": "Print"});
    let held = |d: &Activity| -> Vec<Value> {
        d.sent.iter().filter(|(_, c)| c["action"] == "press_and_hold").map(|(_, c)| c["key"].clone()).collect()
    };
    let (r, d) = ask(false, print());
    assert_eq!((r.expect("selects")["closed"].clone(), held(&d)), (json!(true), vec![json!("b")]));
    // A sheet left as it was says nothing of a press: no success, and no second one.
    let (r, d) = ask(true, print());
    let e = r.expect_err("nothing happened");
    assert!(e.starts_with("ambiguous: ") && e.contains("`Print`") && held(&d).len() == 1 && d.aimed.is_empty(), "{e}: {:?}", d.sent);
    let (r, d) = ask(false, json!({"device": "i", "action": "dismiss"}));
    let e = r.expect_err("it would only move the focus");
    assert!(e.starts_with("unsupported: VoiceOver is on") && d.open && d.sent.is_empty(), "{e}");
}
