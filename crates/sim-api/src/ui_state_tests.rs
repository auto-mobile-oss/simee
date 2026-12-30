use super::*;
use crate::by_selector::tests::{node, screen};

/// A form that answers what it is sent, as an app would.
struct Form {
    name: &'static str,
    /// What the app makes of text it is given.
    format: fn(&str) -> String,
    text: String,
    secret: String,
    news: bool,
    color: &'static str,
    /// The color menu is open.
    open: bool,
    /// The wheel's row.
    row: usize,
    /// How far the notes at the end are scrolled in.
    scrolled: bool,
    notes: String,
    /// The minutes: a checkable chip, and a text field in its place once tapped.
    minutes: String,
    typing: bool,
    deaf: bool,
    /// Typing brings up a keyboard over all below the name, and whether it goes when told to.
    keyboard: Option<bool>,
    keys: bool,
    sent: Vec<(String, Value)>,
    now: u64,
    /// The reads say that a screen reader takes the touches; the element each tap was for, and whether that press fails.
    reader: bool,
    aimed: Vec<Option<String>>,
    unpressed: bool,
    /// What a tap answers after it may have landed, and why a swipe isn't sent.
    unsure: bool,
    unchecked: bool,
}

const SIZES: [&str; 4] = ["S", "M", "L", "XL"];

impl Default for Form {
    fn default() -> Form {
        Form {
            name: "Name",
            format: str::to_owned,
            text: String::new(),
            secret: String::new(),
            news: false,
            color: "Red",
            open: false,
            row: 1,
            scrolled: false,
            notes: String::new(),
            minutes: "00".into(),
            typing: false,
            deaf: false,
            keyboard: None,
            keys: false,
            sent: Vec::new(),
            now: 0,
            reader: false,
            aimed: Vec::new(),
            unpressed: false,
            unsure: false,
            unchecked: false,
        }
    }
}

fn input(key: &str, y: i32, holds: &str, flags: &[&str]) -> Value {
    let mut all = vec!["visible_to_user", "clickable"];
    all.extend(flags);
    let shown = if holds.is_empty() { "Enter it" } else { holds };
    if holds.is_empty() {
        all.push("showing_hint");
    }
    node(key, "text_field", "", [0, y, 900, 90], json!({"label": null, "value": shown, "native": {"flags": all}}))
}

fn caption(text: &str, y: i32) -> Value {
    node(&format!("c-{text}"), "text", text, [0, y, 300, 50], json!({"actions": [], "native": {"flags": ["visible_to_user"]}}))
}

impl Form {
    fn draw(&self) -> Value {
        let wheel = json!({"label": null, "value": SIZES[self.row], "actions": ["increment", "decrement"],
            "native": {"flags": ["visible_to_user"], "automation_type": 39}});
        let mut spinner = node(
            "color",
            "group",
            "Color",
            [0, 700, 900, 100],
            json!({"native": {"class": "android.widget.Spinner", "flags": ["visible_to_user", "clickable"]}}),
        );
        spinner["children"] = json!([node(
            "shown",
            "text",
            self.color,
            [0, 700, 200, 100],
            json!({"actions": [], "native": {"flags": ["visible_to_user"]}})
        )]);
        let chip = json!({"checked": false, "native": {"flags": ["visible_to_user", "clickable", "focusable", "checkable"]}});
        let minutes = if self.typing {
            input("minutes", 1_105, &self.minutes, &["focused"])
        } else {
            node("chip", "button", "Minutes", [0, 1_105, 900, 90], chip)
        };
        let bullets = "\u{2022}".repeat(self.secret.len());
        let mut all = vec![
            caption(self.name, 0),
            input("name", 60, &self.text, &[]),
            caption("Password", 200),
            input("secret", 260, &bullets, &["password"]),
            node("news", "switch", "Newsletter", [0, 500, 900, 100], json!({"checked": self.news})),
            spinner,
            caption("Size", 850),
            node("size", "slider", "", [0, 900, 900, 200], wheel),
            minutes,
            caption("The end", 1_200),
        ];
        if self.scrolled {
            all.extend([caption("Notes", 1_500), input("notes", 1_560, &self.notes, &[])]);
        }
        let mut s = screen(all);
        if self.keys {
            let mut w = s["windows"][0].clone();
            (w["id"], w["layer"], w["kind"]) = (json!(9), json!(3), json!("keyboard"));
            w["bounds"] = json!({"x": 0, "y": 180, "width": 1_000, "height": 1_820});
            w["root"] = node("keys", "group", "", [0, 180, 1_000, 1_820], json!({"actions": [], "native": {"flags": ["visible_to_user"]}}));
            s["windows"].as_array_mut().expect("windows").insert(0, w);
        }
        if self.open {
            let choices = ["Red", "Green", "Blue"]
                .iter()
                .zip(0..)
                .map(|(c, i)| node(&format!("pick-{c}"), "text", c, [0, 700 + i * 100, 900, 100], json!({})));
            let mut root = node("menu", "group", "", [0, 700, 900, 300], json!({"actions": [], "native": {"flags": ["visible_to_user"]}}));
            root["children"] = choices.collect();
            let mut w = s["windows"][0].clone();
            (w["id"], w["layer"], w["root"]) = (json!(8), json!(2), root);
            w["bounds"] = json!({"x": 0, "y": 700, "width": 900, "height": 300});
            // The window in front comes first.
            s["windows"].as_array_mut().expect("windows").insert(0, w);
        }
        s
    }

    fn fill(&mut self, fields: Value) -> Value {
        let p = json!({"device": "d", "backend": "native", "fields": fields});
        let req = Request::parse(&p).expect("parses");
        run(self, Platform::Android, &p, &req).expect("answers")
    }

    fn methods(&self) -> Vec<&str> {
        self.sent.iter().map(|(m, _)| m.as_str()).collect()
    }
}

impl Io for Form {
    fn observe(&mut self) -> Result<Value, String> {
        let mut s = self.draw();
        s["backend_used"] = json!("native");
        if self.reader {
            reader_press::note(reader_press::Takes::Yes);
        }
        Ok(s)
    }

    fn send(&mut self, method: &str, call: Value) -> Result<Value, String> {
        assert_eq!((&call["device"], &call["backend"]), (&json!("d"), &json!("native")), "every call names the device and the backend");
        let aim = reader_press::sent_for(Platform::Android, method)?;
        self.sent.push((method.to_owned(), call.clone()));
        if method == "tap" {
            self.aimed.push(aim);
            if self.unpressed {
                return Err("not sent: TalkBack is on, where one tap only selects: a banner is over it".into());
            }
            if self.unsure {
                return Err("ambiguous: TalkBack is on, and the element may or may not have been pressed: it changed".into());
            }
        }
        match method {
            "act" => {
                let text = call["args"]["text"].as_str().unwrap_or_default();
                self.keys = self.keyboard.is_some();
                match (call["key"].as_str().expect("key"), call["action"].as_str().expect("action")) {
                    ("name", "set_text" | "clear_text") if !self.deaf => self.text = (self.format)(text),
                    ("secret", "set_text") => self.secret = text.to_owned(),
                    ("notes", "set_text") => self.notes = text.to_owned(),
                    ("minutes", "set_text") => self.minutes = text.to_owned(),
                    ("size", "increment") => self.row = (self.row + 1).min(3),
                    ("size", "decrement") => self.row = self.row.saturating_sub(1),
                    ("name", _) => {}
                    other => panic!("{other:?}"),
                }
                Ok(json!({"accepted": true}))
            }
            "keyboard" => {
                assert_eq!(call["hide"], true);
                self.keys = self.keyboard == Some(false);
                Ok(Value::Null)
            }
            "tap" => {
                assert!(!self.keys, "a tap on the keyboard");
                match (call["y"].as_i64().expect("y"), self.open) {
                    (y, true) => {
                        self.open = false;
                        self.color = ["Red", "Green", "Blue"][usize::try_from((y - 700) / 100).expect("a row")];
                    }
                    (500..600, false) => self.news = !self.news,
                    (700..800, false) => self.open = true,
                    (1_105..1_195, false) => self.typing = !self.deaf,
                    other => panic!("a tap at {other:?}"),
                }
                Ok(Value::Null)
            }
            "swipe" if self.unchecked => Err("not sent: whether a screen reader runs couldn't be read: adb".into()),
            "swipe" => {
                self.scrolled = true;
                Ok(Value::Null)
            }
            other => panic!("{other}"),
        }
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

fn on(text: &str) -> Value {
    json!({"text": text})
}

#[test]
fn a_form_ends_as_asked_and_a_second_call_changes_nothing() {
    let ask = json!([
        {"selector": on("Newsletter"), "selected": true},
        {"selector": on("Name"), "value": "Ada"},
        {"selector": on("Color"), "value": "Blue"},
        {"selector": on("Size"), "value": "S"},
    ]);
    let mut f = Form::default();
    let r = f.fill(ask.clone());
    assert_eq!((&r["set"], &r["changed"], &r["backend_used"]), (&json!(true), &json!(4), &json!("native")), "{r}");
    assert_eq!((f.text.as_str(), f.news, f.color, SIZES[f.row]), ("Ada", true, "Blue", "S"));
    let kinds: Vec<&str> = r["fields"].as_array().expect("fields").iter().map(|f| f["kind"].as_str().expect("kind")).collect();
    assert_eq!(kinds, ["switch", "text", "menu", "wheel"], "in the order given");
    assert_eq!(f.sent[0].1["key"], json!("name"), "the one at the top goes first");

    f.sent.clear();
    let r = f.fill(ask);
    assert_eq!((&r["set"], &r["changed"], f.sent.len()), (&json!(true), &json!(0), 0), "{r}");
}

#[test]
fn a_secure_field_is_typed_each_time_and_says_it_cant_be_read() {
    let mut f = Form::default();
    for _ in 0..2 {
        let r = f.fill(json!([{"selector": on("Password"), "value": "hush"}]));
        assert_eq!((&r["set"], &r["changed"], &r["fields"][0]["verified"]), (&json!(true), &json!(1), &Value::Null));
        assert!(!r["fields"][0].to_string().contains("observed"), "{r}");
    }
    assert_eq!((f.secret.as_str(), f.sent.len()), ("hush", 2));
}

#[test]
fn a_chip_that_opens_a_text_field_is_typed_into() {
    let ask = json!([{"selector": on("Minutes"), "value": "30"}]);
    let mut f = Form::default();
    let r = f.fill(ask.clone());
    assert_eq!((&r["set"], &r["changed"], &r["fields"][0]["kind"]), (&json!(true), &json!(1), &json!("text")), "{r}");
    assert_eq!((f.minutes.as_str(), f.methods()), ("30", vec!["tap", "act"]));

    // A chip that only turns on and off.
    let mut f = Form { deaf: true, ..Form::default() };
    let r = f.fill(ask);
    let e = r["fields"][0]["error"].as_str().expect("an error");
    assert!(e.contains("no text field opened") && e.contains("give `selected`"), "{e}");
    assert_eq!(f.methods(), ["tap"], "nothing is typed");
}

#[test]
fn text_the_app_reformats_is_right_and_said() {
    let mut f = Form { format: |t| if t.is_empty() { String::new() } else { format!("({}) {}", &t[..3], &t[3..]) }, ..Form::default() };
    let r = f.fill(json!([{"selector": on("Name"), "value": "5551234"}]));
    let field = &r["fields"][0];
    assert_eq!((&field["ok"], &field["normalized"], &field["observed"]), (&json!(true), &json!(true), &json!("(555) 1234")));
    let again = f.fill(json!([{"selector": on("Name"), "value": "5551234"}]));
    assert_eq!((&again["set"], &again["changed"]), (&json!(true), &json!(1)), "formatted isn't equal, so it is typed again");
    assert_eq!(f.fill(json!([{"selector": on("Name"), "value": "(555) 1234"}]))["changed"], json!(0));
    let r = f.fill(json!([{"selector": on("Name"), "value": ""}]));
    assert_eq!(
        (&r["set"], &r["changed"], f.sent.last().expect("sent").1["action"].as_str()),
        (&json!(true), &json!(1), Some("clear_text"))
    );
    assert_eq!(f.fill(json!([{"selector": on("Name"), "value": ""}]))["changed"], json!(0), "a hint is not text");
}

/// #5108: a field that held `15` counted as already set to `1.5`.
#[test]
fn a_value_that_only_looks_alike_is_typed_and_never_passes_as_formatting() {
    let pairs =
        [("1.5", "15"), ("5", "-5"), ("johndoe@example.com", "john.doe@example.com"), ("password", "Password"), ("$5", "5"), ("1,5", "15")];
    for (want, held) in pairs {
        let mut f = Form::default();
        f.fill(json!([{"selector": on("Name"), "value": held}]));
        let r = f.fill(json!([{"selector": on("Name"), "value": want}]));
        assert_eq!((&r["set"], &r["changed"]), (&json!(true), &json!(1)), "{want} over {held}: {r}");
        assert!(r["fields"][0].get("normalized").is_none(), "{r}");
        assert_eq!((matches(want, held), matches(held, want)), (None, None), "{want} and {held}");
    }
    for (want, holds) in [
        ("5551234", "(555) 1234"),
        ("+15551234567", "+1 (555) 123\u{2013}4567"),
        ("4242424242424242", "4242 4242 4242 4242"),
        ("1000000", "1,000,000"),
        ("1000", "1\u{202f}000"),
        ("-1234567", "-1,234,567"),
    ] {
        assert_eq!(matches(want, holds), Some(true), "{want} shown as {holds}");
    }
    for (want, holds) in [("-1234567", "1234567"), ("123456", "123-456"), ("10000", "1,0000"), ("", " ")] {
        assert_eq!(matches(want, holds), None, "{want} shown as {holds}");
    }
}

#[test]
fn a_field_out_of_sight_is_scrolled_to_after_those_on_screen() {
    let mut f = Form::default();
    let r = f.fill(json!([{"selector": on("Notes"), "value": "Ring"}, {"selector": on("Name"), "value": "Ada"}]));
    assert_eq!((&r["set"], f.notes.as_str(), f.methods()), (&json!(true), "Ring", vec!["act", "swipe", "act"]), "{r}");
}

/// #5118: the keyboard the first field brought up covers the next, and the form can't scroll.
#[test]
fn a_field_behind_the_keyboard_is_set_once_the_keyboard_is_gone() {
    let fields = json!([{"selector": on("Name"), "value": "Ada"}, {"selector": on("Newsletter"), "selected": true}]);
    let mut f = Form { keyboard: Some(true), ..Form::default() };
    let r = f.fill(fields.clone());
    assert_eq!((&r["set"], f.news, f.methods()), (&json!(true), true, vec!["act", "keyboard", "tap"]), "{r}");
    // One that stays is told once.
    let mut f = Form { keyboard: Some(false), ..Form::default() };
    let r = f.fill(fields);
    assert_eq!((&r["set"], f.news), (&json!(false), false), "{r}");
    assert_eq!(f.methods().iter().filter(|m| **m == "keyboard").count(), 1);
    // A field further down is scrolled to first, as the keyboard isn't what hides it, and then it is.
    let mut f = Form { keyboard: Some(true), ..Form::default() };
    let r = f.fill(json!([{"selector": on("Name"), "value": "Ada"}, {"selector": on("Notes"), "value": "Ring"}]));
    assert_eq!((&r["set"], f.notes.as_str()), (&json!(true), "Ring"), "{r}");
    let first = |method: &str| f.methods().iter().position(|m| *m == method);
    assert!(first("swipe").is_some() && first("swipe") < first("keyboard"), "{:?}", f.methods());
}

#[test]
fn the_first_field_that_cant_be_set_ends_the_call() {
    let mut f = Form { deaf: true, ..Form::default() };
    let r = f.fill(json!([{"selector": on("Color"), "value": "Blue"}, {"selector": on("Name"), "value": "Ada"}]));
    let (color, name) = (&r["fields"][0], &r["fields"][1]);
    assert_eq!((&r["set"], &color["not_attempted"], &name["verified"]), (&json!(false), &json!(true), &json!(false)));
    assert!(name["error"].as_str().is_some_and(|e| e.contains("holds \"\"")), "{name}");
    assert!(f.methods() == ["act"] && !f.open, "nothing after it is touched");
}

#[test]
fn a_choice_a_picker_lacks_is_an_error_that_says_so() {
    let mut f = Form::default();
    let r = f.fill(json!([{"selector": on("Size"), "value": "XXL"}]));
    let e = r["fields"][0]["error"].as_str().expect("error");
    assert!(e.contains("no \"XXL\"") && e.contains("M, L, XL, S"), "{e}");
    let mut f = Form::default();
    let r = f.fill(json!([{"selector": on("Color"), "value": "Mauve"}]));
    let e = r["fields"][0]["error"].as_str().expect("error");
    assert!(e.contains("no choice is \"Mauve\""), "{e}");
}

#[test]
fn what_is_no_field_and_a_value_for_a_switch_are_refused_untouched() {
    let mut f = Form::default();
    for (ask, why) in [
        (json!({"selector": on("The end"), "value": "x"}), "stands before none"),
        (json!({"selector": on("Newsletter"), "value": "on"}), "give `selected`"),
        (json!({"selector": on("Minutes"), "value": "On"}), "give `selected`"),
        (json!({"selector": on("The end"), "selected": true}), "not a toggle"),
    ] {
        let r = f.fill(json!([ask]));
        assert!(r["fields"][0]["error"].as_str().is_some_and(|e| e.contains(why)), "{why}: {r}");
    }
    assert!(f.sent.is_empty());
}

#[test]
fn a_call_that_cant_be_read_is_refused_by_name() {
    for (p, why) in [
        (json!({}), "missing `fields`"),
        (json!({"fields": []}), "missing `fields`"),
        (json!({"fields": ["Name"]}), "`fields[0]`: it is an object"),
        (json!({"fields": [{"value": "x"}]}), "missing `selector`"),
        (json!({"fields": [{"selector": on("a"), "value": 3}]}), "`value` is text"),
        (json!({"fields": [{"selector": on("a")}]}), "give `value`"),
        (json!({"fields": [{"selector": on("a"), "value": "x", "selected": true}]}), "give `value`"),
        (json!({"fields": [{"selector": on("a"), "text": "x"}]}), "takes no `text`"),
        (json!({"fields": [{"selector": on("a"), "value": "x"}], "direction": "left"}), "up or down"),
        (json!({"fields": [{"selector": on("a"), "value": "x"}], "timeout_ms": 120_001}), "at most 120000"),
    ] {
        let e = Request::parse(&p).expect_err(why);
        assert!(e.contains(why), "{e}");
    }
}

#[test]
fn with_a_screen_reader_on_each_tap_is_for_its_element_and_made_once() {
    let fields = json!([{"selector": on("Newsletter"), "selected": true}, {"selector": on("Color"), "value": "Blue"},
        {"selector": on("Minutes"), "value": "30"}]);
    let run = |reader| {
        let mut f = Form { reader, ..Form::default() };
        let out = f.fill(fields.clone());
        assert_eq!((&out["set"], f.news, f.color, f.minutes.as_str()), (&json!(true), true, "Blue", "30"), "{out}");
        f
    };
    let (off, on) = (run(false), run(true));
    assert_eq!(off.aimed, [None, None, None, None]);
    let keys: Vec<&str> = on.aimed.iter().flatten().map(String::as_str).collect();
    assert_eq!(keys, ["news", "color", "pick-Blue", "chip"]);
    assert_eq!(off.sent, on.sent, "the same calls around it");
}

#[test]
fn a_press_the_reader_didnt_make_and_a_swipe_it_takes_are_the_fields_errors() {
    let mut f = Form { reader: true, unpressed: true, ..Form::default() };
    let out = f.fill(json!([{"selector": on("Color"), "value": "Blue"}]));
    let e = out["fields"][0]["error"].as_str().expect("an error");
    assert!(out["set"] == json!(false) && e.starts_with("not sent: ") && f.aimed.len() == 1, "{out}");
    let mut f = Form { reader: true, ..Form::default() };
    let out = f.fill(json!([{"selector": on("Notes"), "value": "hi"}]));
    let e = out["fields"][0]["error"].as_str().expect("an error");
    assert!(out["set"] == json!(false) && e.contains("TalkBack is on and takes a swipe") && e.contains("screen_reader_nav"), "{out}");
    assert!(f.sent.is_empty() && f.notes.is_empty(), "{:?}", f.sent);
}

#[test]
fn a_press_that_may_have_landed_may_have_changed_the_field() {
    for name in ["Color", "Minutes"] {
        for (unsure, starts) in [(true, "ambiguous: "), (false, "not sent: ")] {
            let mut f = Form { reader: true, unsure, unpressed: !unsure, ..Form::default() };
            let out = f.fill(json!([{"selector": on(name), "value": "30"}]));
            let field = &out["fields"][0];
            assert!(field["error"].as_str().is_some_and(|e| e.starts_with(starts)), "{out}");
            assert_eq!((&field["changed"], f.aimed.len()), (&json!(unsure), 1), "{out}");
        }
    }
}

#[test]
fn a_choice_that_couldnt_be_looked_for_isnt_said_to_be_missing() {
    let mut f = Form { unchecked: true, ..Form::default() };
    let out = f.fill(json!([{"selector": on("Color"), "value": "Mauve"}]));
    let e = out["fields"][0]["error"].as_str().expect("an error");
    assert!(e.contains("whether a screen reader runs couldn't be read") && !e.contains("no choice is"), "{e}");
}
