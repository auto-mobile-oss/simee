//! `keyboard` and `ime_action` (#2436): the software keyboard's state, hiding it, and the focused
//! field's editor action (go, search, send, done, next), on both platforms. Two backends (#2428):
//!
//! - Native reads the device's observe frame (`keyboard` and `focus`, `sim_a11y::keyboard`)
//!   through the device's UI reader, as `observe` does. Android hides with the reader's global
//!   Back and performs the action with `act ime_enter` on the focused node (`ACTION_IME_ENTER`,
//!   API 30+); iOS presses keys through simee's HID path.
//! - Stock is Android's `adb shell dumpsys input_method` (`sim_core::soft_keyboard`) with `input
//!   keyevent` Back and Enter. iOS has none: `simctl` can neither read nor drive the keyboard, so
//!   `backend: stock` there is refused as `unsupported`.
//!
//! Each path looks first (one read) and refuses there, before anything is sent, so `auto` can
//! still run stock: an `ime_action` with no keyboard shown or whose return key is another action
//! (`sim_core::soft_keyboard::check`), and on Android's native path one whose keyboard doesn't
//! name its return key or whose frame has no focused node (stock's `imeOptions` still tell). A
//! hide waits up to [`HIDE_WITHIN`] for the keyboard to go, and fails saying so when it doesn't.

use std::time::Instant;

use serde_json::{Value, json};
use sim_a11y::act::{Act, Global};
use sim_a11y::keyboard::Keyboard;
use sim_core::platform::Platform;
use sim_core::soft_keyboard::{self as soft, Editor, HIDE_WITHIN, ImeAction, POLL};

#[cfg(test)]
thread_local! {
    /// A test's shorter [`HIDE_WITHIN`], so a keyboard that stays isn't waited out for 2 s.
    static TEST_HIDE_WITHIN: std::cell::Cell<Option<std::time::Duration>> = const { std::cell::Cell::new(None) };
}

/// [`HIDE_WITHIN`], or a test's shorter one.
fn hide_within() -> std::time::Duration {
    #[cfg(test)]
    if let Some(d) = TEST_HIDE_WITHIN.get() {
        return d;
    }
    HIDE_WITHIN
}

use crate::observe::{Automation, Reader};
use crate::params::{opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: &[&str] = &["keyboard", "ime_action"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// What one call asks for, read before either path runs so both refuse a bad request alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    /// `keyboard`, hiding it first when `hide` is true.
    State { hide: bool },
    /// `ime_action`.
    Action(ImeAction),
}

fn request(method: &str, p: &Value) -> Result<Request, String> {
    match method {
        "keyboard" => Ok(Request::State { hide: opt_bool(p, "hide")?.unwrap_or(false) }),
        "ime_action" => Ok(Request::Action(ImeAction::parse(str_param(p, "action"))?)),
        other => Err(format!("`{other}` isn't a keyboard method")),
    }
}

/// What the native path needs beyond the reader: iOS's key presses and taps, through the iOS
/// backend (simee's HID path).
pub(crate) trait Keys {
    /// Presses the key of HID `usage` (keyboard page) on the iOS device.
    fn press(&mut self, device: &str, usage: u16) -> Result<(), String>;
    /// Taps the screen pixel (`x`, `y`), as `tap` takes it.
    fn tap(&mut self, device: &str, x: f64, y: f64) -> Result<(), String>;
}

struct IosKeys<'a> {
    ios: &'a mut crate::ios::Session,
    set: Option<Value>,
}

impl Keys for IosKeys<'_> {
    fn press(&mut self, device: &str, usage: u16) -> Result<(), String> {
        let mut p = json!({"device": device, "usage": usage});
        if let Some(set) = &self.set {
            p["set"] = set.clone();
        }
        crate::ios::call(self.ios, "key", &p).map(drop)
    }

    fn tap(&mut self, device: &str, x: f64, y: f64) -> Result<(), String> {
        let mut p = json!({"device": device, "x": x, "y": y});
        if let Some(set) = &self.set {
            p["set"] = set.clone();
        }
        crate::ios::call(self.ios, "tap", &p).map(drop)
    }
}

/// What a native path runs with: the device's UI reader and, on iOS, its keys.
struct Ctx<'a> {
    reader: &'a mut dyn Reader,
    keys: Option<&'a mut dyn Keys>,
}

impl Ctx<'_> {
    fn look(&mut self, platform: Platform, device: &str, req: Request) -> Result<Look, String> {
        native_look(&mut *self.reader, platform, device, req)
    }

    fn act(&mut self, platform: Platform, device: &str, req: Request, look: Look) -> Result<Value, String> {
        let keys: Option<&mut dyn Keys> = match &mut self.keys {
            Some(k) => Some(&mut **k),
            None => None,
        };
        native_act(&mut *self.reader, keys, platform, device, req, look)
    }
}

/// Runs `keyboard` or `ime_action` on the `platform` device `udid` (resolved by the dispatcher).
pub(crate) fn call(s: &mut crate::Session, platform: Platform, udid: &str, method: &str, p: &Value) -> Result<Value, String> {
    let req = request(method, p)?;
    match platform {
        Platform::Android => {
            let android = s.android.backend().clone();
            let d = android.device(udid)?;
            let reader = s.observe.reader(Platform::Android);
            let mut ctx = Ctx { reader, keys: None };
            crate::backend::run(
                method,
                Platform::Android,
                p,
                &mut ctx,
                |_| d.api_level(&android),
                (|c: &mut Ctx| c.look(Platform::Android, udid, req), |c: &mut Ctx, look| c.act(Platform::Android, udid, req, look)),
                (
                    |_| {
                        let adb = d.adb_stock(&android)?;
                        let before = stock_look(&adb, req)?;
                        Ok((adb, before))
                    },
                    |_, (adb, before)| stock_act(&adb, req, before),
                ),
            )
        }
        Platform::Ios => {
            if str_param(p, "backend") == Some("stock") {
                return Err(crate::observe::coded(
                    crate::observe::code::UNSUPPORTED,
                    format!(
                        "`{method}` has no stock path on iOS: simctl can neither read nor drive the software keyboard (use backend native or auto)"
                    ),
                ));
            }
            s.observe.ios.use_set(s.ios.set()?);
            let set = p.get("set").filter(|v| !v.is_null()).cloned();
            let mut keys = IosKeys { ios: &mut s.ios, set };
            let reader = s.observe.reader(Platform::Ios);
            let mut ctx = Ctx { reader, keys: Some(&mut keys) };
            crate::backend::run(
                method,
                Platform::Ios,
                p,
                &mut ctx,
                |_| None,
                (|c: &mut Ctx| c.look(Platform::Ios, udid, req), |c: &mut Ctx, look| c.act(Platform::Ios, udid, req, look)),
                (
                    |_| -> Result<(), String> { Err("simctl can't read or drive the software keyboard".into()) },
                    |_, ()| -> Result<Value, String> { Err("simctl can't read or drive the software keyboard".into()) },
                ),
            )
        }
    }
}

/// The keyboard of one observe read, and the read itself (for its `focus`).
fn read(reader: &mut dyn Reader, device: &str, platform: Platform) -> Result<(Keyboard, Value), String> {
    // iOS answers no windows without its automation mode: the default asserts it, as observe's does.
    let automation = if platform == Platform::Ios { Automation::Default } else { Automation::Off };
    let frame = reader.observe(device, automation)?;
    let keyboard = frame
        .get("keyboard")
        .and_then(|k| serde_json::from_value::<Keyboard>(k.clone()).ok())
        .unwrap_or_else(|| sim_a11y::keyboard::of_frame(&frame));
    Ok((keyboard, frame))
}

/// The frame's keyboard as `keyboard` answers it.
fn state_json(k: &Keyboard) -> Value {
    json!({"shown": k.shown, "type": k.layout, "return_key": k.return_key, "return_label": k.return_label, "window": k.window})
}

/// Reads `read` again until it says the keyboard is gone or [`HIDE_WITHIN`] passes after `sent`
/// (named in the error): the last state.
fn wait_hidden<K>(mut read: impl FnMut() -> Result<K, String>, shown: impl Fn(&K) -> bool, sent: &str) -> Result<K, String> {
    let within = hide_within();
    let deadline = Instant::now() + within;
    loop {
        let now = read()?;
        if !shown(&now) {
            return Ok(now);
        }
        if Instant::now() >= deadline {
            return Err(format!("the keyboard is still shown {} ms after {sent}", within.as_millis()));
        }
        std::thread::sleep(POLL);
    }
}

/// What the native path read before acting: the keyboard and, for an Android `ime_action`, the
/// focused node (window id and key).
#[derive(Debug)]
struct Look {
    before: Keyboard,
    focus: Option<(i64, String)>,
    /// iOS: the center of the keyboard's return key, in screen pixels, when the frame shows it.
    return_key_at: Option<(f64, f64)>,
    /// A refusal from a read that worked (no keyboard, another return key, a disabled key): the
    /// act reports it as a failure, so `auto` doesn't hand the call to stock, which would only
    /// read the same screen. A look that can't read at all fails instead, and stock may run.
    refusal: Option<String>,
}

/// The native path's look: one observe read, and every refusal, before anything is sent, so `auto`
/// may still run stock. An Android `ime_action` needs the focused node and a return key the
/// keyboard names (an IME that hides its keys, or a hardware keyboard in use, names none): stock's
/// `imeOptions` can still tell then. iOS has no other path, so a return key it can't tell is let
/// through and answered as null.
fn native_look(reader: &mut dyn Reader, platform: Platform, device: &str, req: Request) -> Result<Look, String> {
    let (before, frame) = read(reader, device, platform)?;
    let Request::Action(action) = req else { return Ok(Look { before, focus: None, return_key_at: None, refusal: None }) };
    if let Err(why) = soft::check(action, before.shown, before.return_key.as_deref()) {
        let why = if platform == Platform::Ios && !before.shown { format!("{why}{IOS_HARDWARE_HINT}") } else { why };
        return Ok(Look { before, focus: None, return_key_at: None, refusal: Some(why) });
    }
    if platform != Platform::Android {
        let return_key_at = match ios_return_key(&frame, &before) {
            Some(key) if key.get("enabled").and_then(Value::as_bool) == Some(false) => {
                let why = format!(
                    "the keyboard's {} key is disabled (iOS turns it off while the field is empty, for example)",
                    before.return_key.as_deref().unwrap_or("return")
                );
                return Ok(Look { before, focus: None, return_key_at: None, refusal: Some(why) });
            }
            Some(key) => center(key.get("bounds")),
            None => None,
        };
        return Ok(Look { before, focus: None, return_key_at, refusal: None });
    }
    if before.return_key.is_none() {
        return Err("the keyboard doesn't name its return key (an IME that doesn't expose its keys, or a hardware keyboard in use), so the field's action can't be checked".into());
    }
    let focus = frame.get("focus").filter(|f| !f.is_null()).ok_or("the keyboard is shown but no node has input focus")?;
    let window = focus.get("window").and_then(Value::as_i64).ok_or("the frame's focus names no window")?;
    let key = focus.get("node").and_then(Value::as_str).ok_or("the frame's focus names no node")?;
    Ok(Look { before, focus: Some((window, key.to_owned())), return_key_at: None, refusal: None })
}

/// iOS: the keyboard window's return key node: a key (`XCUIElementType` 20) labeled as the
/// keyboard's `return_label`.
fn ios_return_key<'a>(frame: &'a Value, k: &Keyboard) -> Option<&'a serde_json::Map<String, Value>> {
    let label = k.return_label.as_deref()?;
    let window = frame.get("windows")?.as_array()?.iter().find(|w| w.get("id").and_then(Value::as_i64) == k.window)?;
    fn find<'a>(n: &'a Value, label: &str) -> Option<&'a serde_json::Map<String, Value>> {
        let m = n.as_object()?;
        let key = m.get("native").and_then(|v| v.get("automation_type")).and_then(Value::as_i64) == Some(20);
        if key && m.get("label").and_then(Value::as_str) == Some(label) {
            return Some(m);
        }
        m.get("children")?.as_array()?.iter().find_map(|c| find(c, label))
    }
    find(window.get("root")?, label)
}

/// The center of a node's `bounds`, when it has an area.
fn center(bounds: Option<&Value>) -> Option<(f64, f64)> {
    let n = |name: &str| bounds.and_then(|b| b.get(name)).and_then(Value::as_f64);
    let (x, y, w, h) = (n("x")?, n("y")?, n("width")?, n("height")?);
    (w > 0.0 && h > 0.0).then(|| (x + w / 2.0, y + h / 2.0))
}

/// The native path's act on what [`native_look`] found: Back or iOS's key and the wait, or `act
/// ime_enter` / iOS's Return.
fn native_act(
    reader: &mut dyn Reader,
    keys: Option<&mut dyn Keys>,
    platform: Platform,
    device: &str,
    req: Request,
    look: Look,
) -> Result<Value, String> {
    if let Some(why) = look.refusal {
        return Err(why);
    }
    let before = look.before;
    match req {
        Request::State { hide: false } => Ok(state_json(&before)),
        Request::State { hide: true } => {
            if !before.shown {
                let mut out = state_json(&before);
                out["hidden"] = json!(false);
                return Ok(out);
            }
            let sent = match (platform, keys) {
                (Platform::Android, _) => {
                    let acted = reader.global(device, &Global::new("back")?)?;
                    if !acted.accepted {
                        return Err("the global Back action wasn't accepted, so the keyboard wasn't hidden".into());
                    }
                    "the global Back action"
                }
                (Platform::Ios, Some(keys)) => {
                    keys.press(device, IOS_HIDE_USAGE)?;
                    "a hardware key press (F13)"
                }
                (Platform::Ios, None) => return Err("no key path for iOS".into()),
            };
            let after = wait_hidden(|| read(reader, device, platform).map(|(k, _)| k), |k| k.shown, sent).map_err(|e| {
                if platform == Platform::Ios {
                    format!("{e}: a key puts the software keyboard down only while the hardware keyboard is connected (hardware_keyboard {{on: true}})")
                } else {
                    e
                }
            })?;
            let mut out = state_json(&after);
            out["hidden"] = json!(true);
            if platform == Platform::Ios {
                out["warning"] = json!(IOS_HARDWARE_WARNING);
            }
            Ok(out)
        }
        Request::Action(action) => {
            let via = match (platform, keys, look.focus) {
                (Platform::Android, _, Some((window, key))) => {
                    let acted = reader.act(device, &Act::new(window, &key, "ime_enter", &Value::Null)?)?;
                    if !acted.accepted {
                        return Err(format!(
                            "the focused field didn't accept ime_enter{}",
                            if acted.offered == Some(false) { " (it doesn't offer it)" } else { "" }
                        ));
                    }
                    "act ime_enter"
                }
                // Tapping the keyboard's own key leaves the software keyboard as it is; a HID Return
                // (a keyboard with no return key on screen) is a hardware key, after which the
                // simulator keeps the software keyboard down.
                (Platform::Ios, Some(keys), _) => match look.return_key_at {
                    Some((x, y)) => {
                        keys.tap(device, x, y)?;
                        "tap return key"
                    }
                    None => {
                        keys.press(device, soft::HID_RETURN)?;
                        "HID return key"
                    }
                },
                _ => return Err("nothing to act on: the look found no focused node or key path".into()),
            };
            let mut out = json!({"action": action.as_str(), "return_key": before.return_key, "via": via});
            if via == "HID return key" {
                out["warning"] = json!(IOS_HARDWARE_WARNING);
            }
            Ok(out)
        }
    }
}

/// The native path whole: [`native_look`], then [`native_act`].
#[cfg(test)]
fn native(reader: &mut dyn Reader, keys: Option<&mut dyn Keys>, platform: Platform, device: &str, req: Request) -> Result<Value, String> {
    let look = native_look(reader, platform, device, req)?;
    native_act(reader, keys, platform, device, req, look)
}

/// Added to an iOS `ime_action` refusal for a hidden keyboard: a hide (or a HID Return) leaves the
/// simulator in hardware-keyboard mode, which keeps the software keyboard down on every later field.
const IOS_HARDWARE_HINT: &str = " (if a hide or a HID Return ran earlier, the simulator is in hardware-keyboard mode and keeps the software keyboard down: `hardware_keyboard {on: false}` brings it back)";

/// The `warning` on an iOS result that left the simulator in hardware-keyboard mode.
const IOS_HARDWARE_WARNING: &str = "the simulator is now in hardware-keyboard mode: the software keyboard stays down on later fields until `hardware_keyboard {on: false}`";

/// The HID usage iOS's hide presses: F13, a key nothing types or binds. With the hardware keyboard
/// connected (`hardware_keyboard`, the simulator's default), a key from it puts the software
/// keyboard down, and it stays down while that keyboard is in use: `hardware_keyboard {on: false}`
/// brings it back. Disconnected, the key changes nothing and the hide's wait fails.
const IOS_HIDE_USAGE: u16 = 0x68;

/// What the stock path needs of a guest: one shell command's output.
pub(crate) trait Shell {
    fn sh(&self, command: &str) -> Result<String, String>;
}

impl Shell for sim_android::apps::Adb {
    fn sh(&self, command: &str) -> Result<String, String> {
        let (ok, out) = self.shell_output(command, self.deadlines.query)?;
        if !ok {
            return Err(format!("`{command}` failed: {}", out.trim()));
        }
        // `input` exits 0 on most failures and says so in its output.
        if command.starts_with("input ") {
            sim_core::input::check_output(command, &out)?;
        }
        Ok(out)
    }
}

fn dump(sh: &impl Shell) -> Result<Editor, String> {
    soft::parse_input_method(&sh.sh(soft::DUMP_COMMAND)?)
}

/// The stock state as an observe frame's `keyboard`: no window id or label (dumpsys has neither).
fn editor_json(e: &Editor) -> Value {
    let layout = e.shown_input_type().and_then(|t| {
        let mut native = serde_json::Map::new();
        native.insert("input_type".into(), json!(t));
        let mut focused = serde_json::Map::new();
        focused.insert("native".into(), Value::Object(native));
        sim_a11y::keyboard::android_layout(&focused)
    });
    json!({"shown": e.shown, "type": layout, "return_key": e.return_key(), "return_label": null, "window": null})
}

/// The stock path's look: one `dumpsys input_method`, and an `ime_action`'s refusals.
fn stock_look(sh: &impl Shell, req: Request) -> Result<Editor, String> {
    let before = dump(sh)?;
    if let Request::Action(action) = req {
        soft::check(action, before.shown, before.return_key())?;
        // Enter goes to whatever has focus: with no action named (a TYPE_NULL view, a WebView or
        // custom editor, no EditorInfo served) it isn't the field's action, so nothing is sent.
        if before.return_key().is_none() {
            return Err("the focused field names no editor action (its input type is none, or no EditorInfo is served), so Enter wouldn't be its action: nothing was sent".into());
        }
    }
    Ok(before)
}

/// The stock path's act: `input keyevent` Back (and the wait) or Enter.
fn stock_act(sh: &impl Shell, req: Request, before: Editor) -> Result<Value, String> {
    match req {
        Request::State { hide: false } => Ok(editor_json(&before)),
        Request::State { hide: true } => {
            if !before.shown {
                let mut out = editor_json(&before);
                out["hidden"] = json!(false);
                return Ok(out);
            }
            sh.sh(soft::HIDE_COMMAND)?;
            let after = wait_hidden(|| dump(sh), |e| e.shown, "KEYCODE_BACK")?;
            let mut out = editor_json(&after);
            out["hidden"] = json!(true);
            Ok(out)
        }
        Request::Action(action) => {
            sh.sh(soft::ENTER_COMMAND)?;
            Ok(json!({"action": action.as_str(), "return_key": before.return_key(), "via": "input keyevent KEYCODE_ENTER"}))
        }
    }
}

/// The stock path whole: [`stock_look`], then [`stock_act`].
#[cfg(test)]
fn stock(sh: &impl Shell, req: Request) -> Result<Value, String> {
    let before = stock_look(sh, req)?;
    stock_act(sh, req, before)
}

#[cfg(test)]
#[path = "keyboard_tests.rs"]
mod tests;
