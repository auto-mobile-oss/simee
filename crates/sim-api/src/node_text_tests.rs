use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::hid::{Direction, KeyEvent};

use super::{Editor, Request, edit, is_text_edit};

/// A text field on a fake device: what it holds, and how it answers taps and keys.
struct Fake {
    text: String,
    placeholder: Option<&'static str>,
    focused: bool,
    secure: bool,
    /// Cmd+A does nothing (a React Native wrapper).
    ignores_select_all: bool,
    /// The field's key once it has the focus (a search bar that becomes its controller's).
    focused_key: Option<&'static str>,
    /// Taps the field ignores before one focuses it.
    deaf_taps: u32,
    /// Typed text the app drops past this many characters.
    max_len: Option<usize>,
    /// The field leaves the screen once text is typed (a form that advances).
    gone_after_type: bool,
    /// Reads fail once keys are sent (`after_keys`) or text is typed (`after_type`).
    fail_reads_after_keys: bool,
    fail_reads_after_type: bool,
    /// What a failed read says.
    read_error: &'static str,
    /// Typing fails (a HID worker that died mid-text).
    type_fails: bool,
    typed: bool,
    keyed: bool,
    /// VoiceOver takes the taps: what `act click` answers.
    voiceover: Option<Value>,
    clock: Instant,
    log: Vec<String>,
    gui: bool,
}

impl Fake {
    fn new(text: &str) -> Fake {
        Fake {
            text: text.into(),
            placeholder: Some("Search"),
            focused: false,
            secure: false,
            ignores_select_all: false,
            focused_key: None,
            deaf_taps: 0,
            max_len: None,
            gone_after_type: false,
            fail_reads_after_keys: false,
            fail_reads_after_type: false,
            read_error: "stale: the reader's connection closed",
            type_fails: false,
            typed: false,
            keyed: false,
            voiceover: None,
            clock: Instant::now(),
            log: Vec::new(),
            gui: false,
        }
    }

    fn shown(&self) -> Value {
        if self.secure {
            return if self.text.is_empty() { Value::Null } else { json!("\u{2022}".repeat(self.text.chars().count())) };
        }
        if self.text.is_empty() { json!(self.placeholder) } else { json!(self.text) }
    }
}

impl Editor for Fake {
    fn observe(&mut self) -> Result<Value, String> {
        if (self.fail_reads_after_keys && self.keyed) || (self.fail_reads_after_type && self.typed) {
            return Err(self.read_error.into());
        }
        if self.gone_after_type && self.typed {
            return Ok(json!({"focus": null, "windows": [{"id": 5, "root": {"key": "w", "role": "group", "children": []}}]}));
        }
        let key = match self.focused_key {
            Some(k) if self.focused => k,
            _ => "field",
        };
        let field = json!({
            "key": key, "role": "text_field", "label": "Search", "value": self.shown(), "identifier": null,
            "focused": self.focused, "bounds": {"x": 10, "y": 20, "width": 100, "height": 40},
            "native": {"placeholder": self.placeholder, "automation_type": if self.secure { 50 } else { 49 }},
            "children": [],
        });
        let focus = if self.focused { json!({"window": 5, "node": key}) } else { Value::Null };
        Ok(json!({"focus": focus, "windows": [{"id": 5, "root": {"key": "w", "role": "group", "children": [field]}}]}))
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), String> {
        self.log.push(format!("tap {x},{y}"));
        if self.deaf_taps > 0 {
            self.deaf_taps -= 1;
        } else {
            self.focused = true;
        }
        Ok(())
    }

    fn reader_takes_taps(&mut self) -> Result<bool, String> {
        Ok(self.voiceover.is_some())
    }

    fn click(&mut self, window: i64, key: &str, expect: &Value) -> Result<Value, String> {
        assert_eq!(*expect, json!({"label": "Search", "identifier": null}), "what the read showed");
        self.log.push(format!("click {window}/{key}"));
        let answer = self.voiceover.clone().expect("a click only with VoiceOver on");
        self.focused = answer["accepted"] == json!(true) && self.deaf_taps == 0;
        Ok(answer)
    }

    fn keys(&mut self, keys: &[KeyEvent]) -> Result<(), String> {
        self.keyed = true;
        for k in keys {
            match (k.usage, k.direction) {
                (0xe3, d) => self.gui = d == Direction::Down,
                (0x2a, Direction::Down) => {
                    self.text.pop();
                }
                (0x51, Direction::Down) if self.gui => self.log.push("to end".into()),
                _ => {}
            }
        }
        Ok(())
    }

    fn clear(&mut self) -> Result<(), String> {
        self.keyed = true;
        self.log.push("select all".into());
        if !self.ignores_select_all {
            self.text.clear();
        }
        self.text.pop();
        Ok(())
    }

    fn type_text(&mut self, text: &str, secret: bool) -> Result<(), String> {
        self.typed = true;
        self.log.push(if secret { format!("type secret {text}") } else { format!("type {text}") });
        if self.type_fails {
            return Err("stale: the input worker's connection closed".into());
        }
        self.text.push_str(text);
        if let Some(max) = self.max_len {
            self.text = self.text.chars().take(max).collect();
        }
        Ok(())
    }

    fn pause(&mut self, d: Duration) {
        self.clock += d;
    }

    fn now(&self) -> Instant {
        self.clock
    }
}

fn req(action: &str, args: Value) -> Request {
    Request::parse(&json!({"window": 5, "key": "field", "action": action, "args": args})).expect("request")
}

#[test]
fn set_text_replaces_what_the_field_holds_and_reads_it_back() {
    let mut fake = Fake::new("old");
    let out = edit(&mut fake, &req("set_text", json!({"text": "wifi"}))).expect("set");
    assert_eq!(fake.log, ["tap 60,40", "select all", "type wifi"]);
    assert_eq!(out["value"], "wifi");
    assert_eq!(out["verified"], true);
    assert_eq!(out["action"], "set_text");
    assert_eq!((out["window"].as_i64(), out["key"].as_str()), (Some(5), Some("field")));
    assert!(out.get("warning").is_none());
}

#[test]
fn append_text_types_after_what_is_there() {
    let mut fake = Fake::new("wi");
    let out = edit(&mut fake, &req("append_text", json!({"text": "fi"}))).expect("append");
    assert_eq!(fake.log, ["tap 60,40", "to end", "type fi"]);
    assert_eq!((out["value"].as_str(), out["verified"].as_bool()), (Some("wifi"), Some(true)));
}

#[test]
fn clear_text_reads_the_placeholder_as_empty() {
    let mut fake = Fake::new("wifi");
    fake.focused = true;
    let out = edit(&mut fake, &req("clear_text", Value::Null)).expect("clear");
    assert_eq!(fake.log, ["select all"], "a focused field isn't tapped");
    assert_eq!((out["value"].as_str(), out["verified"].as_bool()), (Some(""), Some(true)));
}

#[test]
fn a_field_that_ignores_select_all_is_deleted_a_character_at_a_time() {
    let mut fake = Fake::new("abc");
    fake.ignores_select_all = true;
    let out = edit(&mut fake, &req("set_text", json!({"text": "x"}))).expect("set");
    assert_eq!(fake.log, ["tap 60,40", "select all", "to end", "type x"]);
    assert_eq!((out["value"].as_str(), out["verified"].as_bool()), (Some("x"), Some(true)));
}

#[test]
fn a_secure_field_is_verified_by_length_and_not_echoed() {
    let mut fake = Fake::new("");
    fake.secure = true;
    let out = edit(&mut fake, &req("set_text", json!({"text": "hunter2"}))).expect("set");
    assert_eq!(out["value"], Value::Null);
    assert_eq!((out["secure"].as_bool(), out["verified"].as_bool()), (Some(true), Some(true)));
    assert!(!out.to_string().contains("hunter2"));
    assert!(edit(&mut fake, &req("append_text", json!({"text": "x"}))).expect_err("refused").contains("secure"));
}

#[test]
fn a_field_that_moves_when_focused_is_found_again() {
    let mut fake = Fake::new("");
    fake.focused_key = Some("search[0]");
    let out = edit(&mut fake, &req("set_text", json!({"text": "bt"}))).expect("set");
    assert_eq!(out["key"], "search[0]");
    assert_eq!(out["verified"], true);
}

#[test]
fn a_tap_that_doesnt_focus_is_tried_once_more() {
    let mut fake = Fake::new("");
    fake.deaf_taps = 1;
    let out = edit(&mut fake, &req("set_text", json!({"text": "a"}))).expect("second tap");
    assert_eq!(fake.log, ["tap 60,40", "tap 60,40", "type a"]);
    assert_eq!(out["verified"], true);
    let mut fake = Fake::new("");
    fake.deaf_taps = 2;
    let e = edit(&mut fake, &req("set_text", json!({"text": "a"}))).expect_err("never focused");
    assert!(e.contains("didn't take the keyboard's focus"), "{e}");
    assert_eq!(fake.log, ["tap 60,40", "tap 60,40"], "nothing typed into an unfocused screen");
}

#[test]
fn a_value_the_app_changed_is_answered_unverified_with_a_warning() {
    let mut fake = Fake::new("");
    fake.max_len = Some(3);
    let out = edit(&mut fake, &req("set_text", json!({"text": "secret-ish"}))).expect("set");
    assert_eq!((out["value"].as_str(), out["verified"].as_bool()), (Some("sec"), Some(false)));
    let warning = out["warning"].as_str().expect("warning");
    assert!(warning.contains("3 characters") && !warning.contains("secret-ish"), "{warning}");
}

#[test]
fn a_gone_or_changed_node_is_stale_and_nothing_is_sent() {
    let mut fake = Fake::new("a");
    let gone = Request::parse(&json!({"window": 5, "key": "nope", "action": "clear_text"})).expect("request");
    assert!(edit(&mut fake, &gone).expect_err("stale").starts_with("stale"));
    let changed =
        Request::parse(&json!({"window": 5, "key": "field", "action": "clear_text", "expect": {"label": "Other"}})).expect("request");
    assert!(edit(&mut fake, &changed).expect_err("stale").starts_with("stale"));
    let same =
        Request::parse(&json!({"window": 5, "key": "field", "action": "clear_text", "expect": {"label": "Search"}})).expect("request");
    edit(&mut fake, &same).expect("expect matches");
    assert_eq!(fake.log, ["tap 60,40", "select all"], "only the matching request acted");
}

#[test]
fn the_parameters_are_checked_first() {
    assert!(is_text_edit(&json!({"action": "append_text"})));
    assert!(!is_text_edit(&json!({"action": "click"})));
    let bad = |p: Value| Request::parse(&p).expect_err("refused");
    assert!(bad(json!({"key": "k", "action": "set_text", "args": {"text": "a"}})).contains("window"));
    assert!(bad(json!({"window": 1, "key": "k", "action": "set_text"})).contains("args.text"));
    assert!(bad(json!({"window": 1, "key": "k", "action": "clear_text", "args": {"text": "a"}})).contains("no argument"));
    assert!(
        bad(json!({"window": 1, "key": "k", "action": "set_text", "args": {"text": "a"}, "expect": {"bounds": "x"}})).contains("expect")
    );
}

#[test]
fn a_field_gone_after_typing_answers_what_is_known_never_stale() {
    for (action, args) in [("set_text", json!({"text": "wifi"})), ("append_text", json!({"text": "fi"}))] {
        let mut fake = Fake::new("wi");
        fake.gone_after_type = true;
        let out = edit(&mut fake, &req(action, args)).expect("typed, so answered");
        assert_eq!(fake.log.iter().filter(|l| l.starts_with("type")).count(), 1, "typed once: {:?}", fake.log);
        assert_eq!((out["accepted"].as_bool(), out["verified"].as_bool()), (Some(true), Some(false)), "{out}");
        assert_eq!(out["value"], Value::Null);
        assert_eq!((out["window"].as_i64(), out["key"].as_str()), (Some(5), Some("field")));
        let warning = out["warning"].as_str().expect("warning");
        assert!(warning.contains("ran") && warning.contains("don't send it again"), "{warning}");
    }
}

#[test]
fn a_read_that_fails_after_typing_answers_unverified() {
    let mut fake = Fake::new("");
    fake.fail_reads_after_type = true;
    let out = edit(&mut fake, &req("set_text", json!({"text": "a"}))).expect("typed, so answered");
    assert_eq!((out["value"].clone(), out["verified"].as_bool()), (Value::Null, Some(false)));
    assert!(out["warning"].as_str().expect("warning").contains("connection closed"), "{out}");
}

#[test]
fn a_device_gone_at_the_read_back_answers_the_device_error_never_success_or_stale() {
    let mut fake = Fake::new("");
    fake.fail_reads_after_type = true;
    fake.read_error = "not_booted: iPhone 17 isn't booted; boot it first";
    let e = edit(&mut fake, &req("set_text", json!({"text": "a"}))).expect_err("the device is gone");
    assert!(e.starts_with("not_booted: "), "{e}");
    assert!(e.contains("keys may have been sent") && e.contains("observe"), "{e}");
    assert!(!e.contains("stale"), "{e}");
    assert_eq!(fake.log.iter().filter(|l| l.starts_with("type")).count(), 1, "typed once: {:?}", fake.log);
}

#[test]
fn a_failure_after_keys_were_sent_is_ambiguous_not_stale() {
    let mut fake = Fake::new("abc");
    fake.fail_reads_after_keys = true;
    let e = edit(&mut fake, &req("set_text", json!({"text": "x"}))).expect_err("read failed mid-edit");
    assert!(e.starts_with("ambiguous: "), "{e}");
    assert!(!e.contains("stale"), "{e}");
    let mut fake = Fake::new("");
    fake.type_fails = true;
    let e = edit(&mut fake, &req("append_text", json!({"text": "x"}))).expect_err("typing failed");
    assert!(e.starts_with("ambiguous: ") && e.contains("observe"), "{e}");
}

#[test]
fn secure_text_is_typed_as_a_secret() {
    let mut fake = Fake::new("");
    fake.secure = true;
    edit(&mut fake, &req("set_text", json!({"text": "pw"}))).expect("set");
    assert_eq!(fake.log.last().map(String::as_str), Some("type secret pw"));
    let mut fake = Fake::new("");
    edit(&mut fake, &req("set_text", json!({"text": "pw"}))).expect("set");
    assert_eq!(fake.log.last().map(String::as_str), Some("type pw"));
}

#[test]
fn the_worst_case_waits_within_the_documented_bound() {
    let mut fake = Fake::new("abc");
    fake.deaf_taps = 1;
    fake.ignores_select_all = true;
    fake.max_len = Some(0);
    let start = fake.now();
    let out = edit(&mut fake, &req("set_text", json!({"text": "xyz"}))).expect("set");
    assert_eq!(out["verified"], false);
    let waited = fake.now() - start;
    assert!(waited <= super::MAX_WAIT, "{waited:?} > {:?}", super::MAX_WAIT);
    // `act`'s help states the bound to a tenth of a second, which is exact (10200 ms).
    let help = crate::methods::METHODS.iter().find(|m| m.0 == "act").expect("act").2;
    let ms = super::MAX_WAIT.as_millis();
    assert_eq!(ms % 100, 0, "the bound has to be a whole number of tenths");
    let said = format!("at most {}.{} s in all", ms / 1000, ms % 1000 / 100);
    assert!(help.contains(&said), "act's help should say `{said}`");
}

#[test]
fn with_voiceover_on_the_field_is_pressed_once_and_then_typed_into() {
    let set = || req("set_text", json!({"text": "wifi"}));
    let pressed = json!({"accepted": true, "via": "ax"});
    let mut fake = Fake { voiceover: Some(pressed.clone()), ..Fake::new("old") };
    let out = edit(&mut fake, &set()).expect("set");
    assert_eq!((fake.log.as_slice(), &out["value"]), (&["click 5/field", "select all", "type wifi"].map(String::from)[..], &json!("wifi")));
    // A press that did nothing isn't made again, and nothing is typed elsewhere.
    let mut fake = Fake { voiceover: Some(pressed), deaf_taps: 1, ..Fake::new("old") };
    let e = edit(&mut fake, &set()).expect_err("no focus");
    assert!(e.contains("nothing was typed") && fake.log == ["click 5/field"], "{e}: {:?}", fake.log);
    for (ran, says) in [(false, "not sent: "), (true, "ambiguous: ")] {
        let refused = json!({"accepted": false, "no_tap": "a banner is over it", "may_have_run": ran});
        let mut fake = Fake { voiceover: Some(refused), ..Fake::new("old") };
        let e = edit(&mut fake, &set()).expect_err("not pressed");
        assert!(e.starts_with(says) && e.contains("a banner is over it") && fake.log == ["click 5/field"], "{e}");
    }
}
