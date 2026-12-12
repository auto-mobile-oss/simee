use std::cell::RefCell;

use serde_json::{Value, json};
use sim_a11y::act::{Act, Acted, Global};
use sim_core::platform::Platform;

use super::*;
use crate::observe::{Automation, Reader, Stream};

/// A frame with a keyboard window (shown or not) over an app whose node `f1` in window 0 has the
/// focus, as the Android reader gives it: `keyboard` already in the envelope.
fn frame(shown: bool, return_key: Option<&str>) -> Value {
    let keyboard = if shown {
        json!({"shown": true, "window": 1, "type": "text", "return_key": return_key, "return_label": return_key.map(|k| k.to_uppercase())})
    } else {
        json!({"shown": false, "window": null, "type": null, "return_key": null, "return_label": null})
    };
    json!({"platform": "android", "windows": [], "focus": {"window": 0, "node": "f1"}, "keyboard": keyboard})
}

/// A reader whose screen is `frames` in turn (the last repeats), recording what was sent.
struct FakeReader {
    frames: Vec<Value>,
    reads: usize,
    sent: Vec<String>,
    accept: bool,
    /// Frames read after a Back or ime_enter: the screen the action leaves.
    after: Option<Vec<Value>>,
}

impl FakeReader {
    fn new(frames: Vec<Value>) -> FakeReader {
        FakeReader { frames, reads: 0, sent: Vec::new(), accept: true, after: None }
    }
}

impl Reader for FakeReader {
    fn observe(&mut self, _: &str, _: Automation) -> Result<Value, String> {
        let i = self.reads.min(self.frames.len() - 1);
        self.reads += 1;
        Ok(self.frames[i].clone())
    }
    fn watch(&mut self, _: &str, _: Automation) -> Result<Box<dyn Stream>, String> {
        Err("no watch".into())
    }
    fn stop(&mut self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn act(&mut self, _: &str, act: &Act) -> Result<Acted, String> {
        self.sent.push(format!("act {} {} {}", act.window, act.key, act.action));
        Ok(Acted { accepted: self.accept, offered: Some(true) })
    }
    fn global(&mut self, _: &str, global: &Global) -> Result<Acted, String> {
        self.sent.push(format!("global {}", global.action));
        if let Some(after) = self.after.take() {
            self.frames = after;
            self.reads = 0;
        }
        Ok(Acted { accepted: self.accept, offered: None })
    }
}

/// iOS's key presses and taps, recorded.
#[derive(Default)]
struct FakeKeys(Vec<u16>, Vec<(f64, f64)>);

impl Keys for FakeKeys {
    fn press(&mut self, _: &str, usage: u16) -> Result<(), String> {
        self.0.push(usage);
        Ok(())
    }
    fn tap(&mut self, _: &str, x: f64, y: f64) -> Result<(), String> {
        self.1.push((x, y));
        Ok(())
    }
}

/// An iOS frame whose keyboard window (id 9) holds its return key, labeled `label`, at
/// (900, 2280) 300x160, `enabled` or not.
fn ios_frame(label: &str, enabled: bool) -> Value {
    let key = json!({"key": "k", "label": label, "identifier": "Search", "enabled": enabled,
        "bounds": {"x": 900, "y": 2280, "width": 300, "height": 160}, "native": {"automation_type": 20}});
    json!({"platform": "ios", "focus": null,
        "windows": [{"id": 9, "kind": "keyboard", "root": {"key": "r", "children": [key]}}],
        "keyboard": {"shown": true, "window": 9, "type": "text", "return_key": "search", "return_label": label}})
}

/// A guest whose `dumpsys input_method` answers `dumps` in turn (the last repeats), recording the
/// commands it ran; Back switches it to `after_back`.
struct FakeGuest {
    dumps: RefCell<Vec<String>>,
    after_back: Option<Vec<String>>,
    ran: RefCell<Vec<String>>,
}

impl FakeGuest {
    fn new(dumps: &[&str]) -> FakeGuest {
        FakeGuest { dumps: RefCell::new(dumps.iter().map(|d| (*d).to_owned()).collect()), after_back: None, ran: RefCell::new(Vec::new()) }
    }
}

impl Shell for FakeGuest {
    fn sh(&self, command: &str) -> Result<String, String> {
        self.ran.borrow_mut().push(command.to_owned());
        if command == soft::DUMP_COMMAND {
            let mut dumps = self.dumps.borrow_mut();
            return Ok(if dumps.len() > 1 { dumps.remove(0) } else { dumps[0].clone() });
        }
        if command == soft::HIDE_COMMAND
            && let Some(after) = &self.after_back
        {
            *self.dumps.borrow_mut() = after.clone();
        }
        Ok(String::new())
    }
}

/// `dumpsys input_method` filtered as [`soft::DUMP_COMMAND`] filters it on API 36.
fn dump(shown: bool, input_type: u32, ime_options: u32) -> String {
    format!(
        "      curEditorInfo:\n        inputType={input_type:#x} imeOptions={ime_options:#x} privateImeOptions=null\n--\n      mInputShown={shown}\n      mLastImeTargetWindow=x\n"
    )
}

#[test]
fn requests_are_read_before_either_path_runs() {
    assert_eq!(request("keyboard", &json!({})), Ok(Request::State { hide: false }));
    assert_eq!(request("keyboard", &json!({"hide": true})), Ok(Request::State { hide: true }));
    assert!(request("keyboard", &json!({"hide": "yes"})).is_err());
    assert_eq!(request("ime_action", &json!({"action": "search"})), Ok(Request::Action(ImeAction::Search)));
    assert!(request("ime_action", &json!({"action": "jump"})).expect_err("bad").contains("go|search|send|done|next"));
    assert!(request("ime_action", &json!({})).expect_err("missing").contains("required"));
}

#[test]
fn native_reads_the_frames_keyboard() {
    let mut r = FakeReader::new(vec![frame(true, Some("search"))]);
    let out = native(&mut r, None, Platform::Android, "phone", Request::State { hide: false }).expect("read");
    assert_eq!(out, json!({"shown": true, "type": "text", "return_key": "search", "return_label": "SEARCH", "window": 1}));
    assert!(r.sent.is_empty(), "a read sends nothing");
    // A frame without the envelope's keyboard (an older reader) is read from its windows.
    let mut bare = FakeReader::new(vec![json!({"platform": "android", "windows": [], "focus": null})]);
    let out = native(&mut bare, None, Platform::Android, "phone", Request::State { hide: false }).expect("read");
    assert_eq!(out["shown"], false, "{out}");
}

#[test]
fn native_hide_sends_back_and_waits_for_the_keyboard_to_go() {
    let mut r = FakeReader::new(vec![frame(true, Some("done"))]);
    r.after = Some(vec![frame(true, Some("done")), frame(false, None)]);
    let out = native(&mut r, None, Platform::Android, "phone", Request::State { hide: true }).expect("hidden");
    assert_eq!((&out["shown"], &out["hidden"], &out["return_key"]), (&json!(false), &json!(true), &Value::Null), "{out}");
    assert_eq!(r.sent, ["global back"]);
    // Nothing shown: nothing sent.
    let mut idle = FakeReader::new(vec![frame(false, None)]);
    let out = native(&mut idle, None, Platform::Android, "phone", Request::State { hide: true }).expect("nothing to hide");
    assert_eq!((&out["shown"], &out["hidden"]), (&json!(false), &json!(false)));
    assert!(idle.sent.is_empty());
}

#[test]
fn a_keyboard_that_stays_is_an_error_after_the_wait() {
    let within = std::time::Duration::from_millis(150);
    TEST_HIDE_WITHIN.set(Some(within));
    let mut r = FakeReader::new(vec![frame(true, Some("done"))]);
    let started = std::time::Instant::now();
    let e = native(&mut r, None, Platform::Android, "phone", Request::State { hide: true }).expect_err("stays");
    assert!(e.contains("still shown") && e.contains("global Back"), "{e}");
    assert!(e.contains("150 ms"), "{e}");
    assert!(started.elapsed() >= within, "waited out the hide");
}

#[test]
fn native_ime_action_acts_on_the_focused_node_when_the_return_key_matches() {
    let mut r = FakeReader::new(vec![frame(true, Some("search"))]);
    let out = native(&mut r, None, Platform::Android, "phone", Request::Action(ImeAction::Search)).expect("acted");
    assert_eq!(out, json!({"action": "search", "return_key": "search", "via": "act ime_enter"}));
    assert_eq!(r.sent, ["act 0 f1 ime_enter"]);
    // Another action than the field's is refused before anything is sent.
    let mut r = FakeReader::new(vec![frame(true, Some("search"))]);
    let e = native(&mut r, None, Platform::Android, "phone", Request::Action(ImeAction::Done)).expect_err("mismatch");
    assert!(e.contains("`search`, not `done`"), "{e}");
    assert!(r.sent.is_empty());
    // No keyboard: refused.
    let mut r = FakeReader::new(vec![frame(false, None)]);
    assert!(native(&mut r, None, Platform::Android, "phone", Request::Action(ImeAction::Go)).is_err());
    assert!(r.sent.is_empty());
    // A keyboard that doesn't name its return key (Gboard with a hardware keyboard in use) is
    // refused by the look, so auto runs stock, whose imeOptions tell.
    let mut r = FakeReader::new(vec![frame(true, None)]);
    let e = native_look(&mut r, Platform::Android, "phone", Request::Action(ImeAction::Go)).expect_err("unknown key");
    assert!(e.contains("doesn't name its return key"), "{e}");
    // A focused node missing is refused by the look too.
    let mut no_focus = frame(true, Some("go"));
    no_focus["focus"] = Value::Null;
    let mut r = FakeReader::new(vec![no_focus]);
    assert!(native_look(&mut r, Platform::Android, "phone", Request::Action(ImeAction::Go)).expect_err("no focus").contains("input focus"));
    // A field that doesn't take the action says so.
    let mut r = FakeReader::new(vec![frame(true, Some("go"))]);
    r.accept = false;
    let e = native(&mut r, None, Platform::Android, "phone", Request::Action(ImeAction::Go)).expect_err("refused");
    assert!(e.contains("didn't accept ime_enter"), "{e}");
}

#[test]
fn ios_presses_return_for_the_action_and_a_key_to_hide() {
    let mut ios_frame = frame(true, Some("go"));
    ios_frame["platform"] = json!("ios");
    let mut r = FakeReader::new(vec![ios_frame.clone()]);
    let mut keys = FakeKeys::default();
    let out = native(&mut r, Some(&mut keys), Platform::Ios, "udid", Request::Action(ImeAction::Go)).expect("pressed");
    assert_eq!(out["via"], "HID return key");
    assert_eq!(keys.0, [soft::HID_RETURN]);
    assert!(out["warning"].as_str().is_some_and(|w| w.contains("hardware_keyboard {on: false}")), "{out}");
    // iOS has no other path: a return key it can't tell is let through, and answered as null.
    let mut unknown = frame(true, None);
    unknown["platform"] = json!("ios");
    unknown["focus"] = Value::Null;
    let mut r = FakeReader::new(vec![unknown]);
    let out = native(&mut r, Some(&mut keys), Platform::Ios, "udid", Request::Action(ImeAction::Send)).expect("let through");
    assert_eq!(out["return_key"], Value::Null);
    let mut hidden = frame(false, None);
    hidden["platform"] = json!("ios");
    let mut r = FakeReader::new(vec![ios_frame, hidden]);
    let mut keys = FakeKeys::default();
    let out = native(&mut r, Some(&mut keys), Platform::Ios, "udid", Request::State { hide: true }).expect("hidden");
    assert_eq!((&out["hidden"], keys.0.as_slice()), (&json!(true), [IOS_HIDE_USAGE].as_slice()), "{out}");
    assert!(r.sent.is_empty(), "iOS sends no reader actions");
    assert!(out["warning"].as_str().is_some_and(|w| w.contains("hardware-keyboard mode")), "{out}");
    let mut down = frame(false, None);
    down["platform"] = json!("ios");
    let e = native(&mut FakeReader::new(vec![down]), Some(&mut keys), Platform::Ios, "udid", Request::Action(ImeAction::Done))
        .expect_err("no keyboard");
    assert!(e.contains("no software keyboard") && e.contains("hardware_keyboard {on: false}"), "{e}");
}

#[test]
fn ios_taps_the_keyboards_return_key_and_refuses_a_disabled_one() {
    let mut r = FakeReader::new(vec![ios_frame("search", true)]);
    let mut keys = FakeKeys::default();
    let out = native(&mut r, Some(&mut keys), Platform::Ios, "udid", Request::Action(ImeAction::Search)).expect("tapped");
    assert_eq!(out, json!({"action": "search", "return_key": "search", "via": "tap return key"}));
    assert_eq!((keys.0.as_slice(), keys.1.as_slice()), ([].as_slice(), [(1050.0, 2360.0)].as_slice()), "its center, no HID key");
    let mut r = FakeReader::new(vec![ios_frame("search", false)]);
    let e = native(&mut r, Some(&mut keys), Platform::Ios, "udid", Request::Action(ImeAction::Search)).expect_err("disabled");
    assert!(e.contains("search key is disabled"), "{e}");
    assert_eq!(keys.1.len(), 1, "nothing more sent");
}

#[test]
fn stock_reads_dumpsys_and_presses_back_and_enter() {
    let g = FakeGuest::new(&[&dump(true, 0x1, 0x0200_0003)]);
    let out = stock(&g, Request::State { hide: false }).expect("read");
    assert_eq!(out, json!({"shown": true, "type": "text", "return_key": "search", "return_label": null, "window": null}));
    let out = stock(&g, Request::Action(ImeAction::Search)).expect("enter");
    assert_eq!(out, json!({"action": "search", "return_key": "search", "via": "input keyevent KEYCODE_ENTER"}));
    assert_eq!(g.ran.borrow().last().map(String::as_str), Some(soft::ENTER_COMMAND));
    let enters = |g: &FakeGuest| g.ran.borrow().iter().filter(|c| *c == soft::ENTER_COMMAND).count();
    let e = stock(&g, Request::Action(ImeAction::Send)).expect_err("mismatch");
    assert!(e.contains("`search`, not `send`"), "{e}");
    assert_eq!(enters(&g), 1, "refused before Enter");

    let mut g = FakeGuest::new(&[&dump(true, 0x21, 0x6)]);
    g.after_back = Some(vec![dump(true, 0x21, 0x6), dump(false, 0x21, 0x6)]);
    let out = stock(&g, Request::State { hide: true }).expect("hidden");
    assert_eq!((&out["shown"], &out["hidden"], &out["type"]), (&json!(false), &json!(true), &Value::Null), "{out}");
    assert!(g.ran.borrow().contains(&soft::HIDE_COMMAND.to_owned()));
}

#[test]
fn stock_refuses_an_action_with_no_keyboard_before_enter() {
    let g = FakeGuest::new(&[&dump(false, 0, 0)]);
    assert!(stock(&g, Request::Action(ImeAction::Done)).expect_err("hidden").contains("no software keyboard"));
    assert_eq!(*g.ran.borrow(), [soft::DUMP_COMMAND], "only the read ran");
    let out = stock(&g, Request::State { hide: true }).expect("nothing to hide");
    assert_eq!(out["hidden"], false);
    assert!(!g.ran.borrow().contains(&soft::HIDE_COMMAND.to_owned()));
}

/// The two paths on the same screen agree once the fields only one path has are left out: the
/// parity the device harness checks (`apps/simee/tests/parity_backend.rs`).
#[test]
fn native_and_stock_agree_on_one_screen() {
    // An email field whose action is next, keyboard up: the frame as the reader reads it.
    let mut f = frame(true, Some("next"));
    f["keyboard"]["type"] = json!("email");
    let mut r = FakeReader::new(vec![f]);
    let g = FakeGuest::new(&[&dump(true, 0x21, 0x5)]);
    let ignore = crate::backend::parity_ignored("keyboard");
    let (n, s) = (native(&mut r, None, Platform::Android, "p", Request::State { hide: false }), stock(&g, Request::State { hide: false }));
    let diffs = sim_core::backend::parity_diff(&n.expect("native"), &s.expect("stock"), ignore);
    assert!(diffs.is_empty(), "{diffs:?}");
    let ignore = crate::backend::parity_ignored("ime_action");
    let n = native(&mut r, None, Platform::Android, "p", Request::Action(ImeAction::Next)).expect("native");
    let s = stock(&g, Request::Action(ImeAction::Next)).expect("stock");
    assert!(sim_core::backend::parity_diff(&n, &s, ignore).is_empty(), "{n} {s}");
}

/// The keyboard is up but the served field has no input type: Enter wouldn't be its action.
#[test]
fn stock_refuses_an_action_when_the_field_names_none() {
    let g = FakeGuest::new(&[&dump(true, 0, 0)]);
    let e = stock(&g, Request::Action(ImeAction::Done)).expect_err("no action");
    assert!(e.contains("names no editor action") && e.contains("nothing was sent"), "{e}");
    assert!(!g.ran.borrow().contains(&soft::ENTER_COMMAND.to_owned()), "no Enter sent");
    assert!(stock(&g, Request::State { hide: false }).is_ok(), "a plain read still answers");
}

/// A refusal from a read that worked is an act failure (no fallback for a mutating method); a
/// keyboard that names no return key is a look failure (stock may read it).
#[test]
fn a_native_refusal_of_a_read_screen_is_not_a_look_failure() {
    let mut r = FakeReader::new(vec![frame(true, Some("search"))]);
    let look = native_look(&mut r, Platform::Android, "p", Request::Action(ImeAction::Send)).expect("looked");
    assert!(look.refusal.as_deref().is_some_and(|m| m.contains("`search`, not `send`")), "{look:?}");
    let look = native_look(&mut FakeReader::new(vec![frame(false, None)]), Platform::Android, "p", Request::Action(ImeAction::Done))
        .expect("looked");
    assert!(look.refusal.is_some());
    let e = native_look(&mut FakeReader::new(vec![frame(true, None)]), Platform::Android, "p", Request::Action(ImeAction::Done))
        .expect_err("can't read");
    assert!(e.contains("doesn't name its return key"), "{e}");
    let e = native(&mut FakeReader::new(vec![frame(true, Some("search"))]), None, Platform::Android, "p", Request::Action(ImeAction::Send))
        .expect_err("refused");
    assert!(e.contains("`search`, not `send`"), "{e}");
}
