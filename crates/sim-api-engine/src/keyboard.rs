//! `keyboard` and `ime_action` (#2436): the software keyboard's state, hiding it, and the focused
//! field's editor action (go, search, send, done, next), on both platforms. Two backends (#2428):
//!
//! - Native reads the device's observe frame (`keyboard` and `focus`, `sim_a11y::keyboard`)
//!   through the device's UI reader, as `observe` does. Android hides with the reader's global
//!   Back and performs the action by clicking the keyboard's own action key, which sends the app the
//!   field's action id (#4739); with no such key on screen (Gboard after a hardware key), with
//!   the emulator's Enter key; iOS presses keys through simee's HID path.
//! - Stock is Android's `adb shell dumpsys input_method` (`sim_core::soft_keyboard`) with `input
//!   keyevent` Back and Enter. iOS has none: `simctl` can neither read nor drive the keyboard, so
//!   `backend: stock` there is refused as `unsupported`.
//!
//! Android's frame gives the return key only as the IME labels it (in English, and when the IME
//! exposes its keys at all), so the native path takes it from the focused editor instead: simee's
//! guest agent reads the `EditorInfo` the input_method service holds ([`WithEditor`], #4260).
//!
//! Each path looks first (one read) and refuses there, before anything is sent, so `auto` can
//! still run stock: an `ime_action` with no keyboard shown or whose return key is another action
//! (`sim_core::soft_keyboard::check`), and on Android's native path one whose keyboard doesn't
//! name its return key or whose frame has no focused node (stock's `imeOptions` still tell). A
//! hide waits up to [`HIDE_WITHIN`] for the keyboard to go, and fails saying so when it doesn't.

use std::time::Instant;

use serde_json::{Value, json};
use sim_a11y::act::{Act, Acted, Global};
use sim_a11y::keyboard::Keyboard;
use sim_core::platform::Platform;
use sim_core::soft_keyboard::{self as soft, Editor, HIDE_WITHIN, ImeAction, POLL};

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// A test's shorter [`HIDE_WITHIN`], so a keyboard that stays isn't waited out for 2 s.
    static TEST_HIDE_WITHIN: std::cell::Cell<Option<std::time::Duration>> = const { std::cell::Cell::new(None) };
}

/// [`HIDE_WITHIN`], or a test's shorter one.
fn hide_within() -> std::time::Duration {
    #[cfg(any(test, feature = "testing"))]
    if let Some(d) = TEST_HIDE_WITHIN.get() {
        return d;
    }
    HIDE_WITHIN
}

use crate::android_ime::{Agent, DeviceAgent};
use crate::observe::{Automation, Reader, Stream};
use crate::params::{opt_bool, str_param};

/// The parameter the dispatcher sets on an iOS `scroll` to a shown software keyboard's top, in
/// screen pixels, from the device's running UI reader (`sim_a11y::keyboard::top`, #4198), for its
/// strokes to stay above. Not a caller's parameter: the dispatcher drops one a caller sends.
pub const KEYBOARD_TOP: &str = "_keyboard_top";

/// The methods this module serves.
pub const METHODS: &[&str] = &["keyboard", "ime_action"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// What one call asks for, read before either path runs so both refuse a bad request alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    /// `keyboard`, waiting up to `wait_ms` for one to come up first, and hiding it when `hide` is true.
    State { hide: bool, wait_ms: u64 },
    /// `ime_action`.
    Action(ImeAction),
}

fn request(method: &str, p: &Value) -> Result<Request, String> {
    match method {
        "keyboard" => Ok(Request::State { hide: opt_bool(p, "hide")?.unwrap_or(false), wait_ms: wait_ms(p)? }),
        "ime_action" => Ok(Request::Action(ImeAction::parse(str_param(p, "action"))?)),
        other => Err(format!("`{other}` isn't a keyboard method")),
    }
}

/// The longest `keyboard`'s `wait_ms` waits.
const MAX_WAIT_MS: u64 = 10_000;

/// `keyboard`'s `wait_ms` (#4198): how long to wait for a keyboard to come up (it animates in a few
/// hundred ms after a tap focuses a field); 0 when absent.
fn wait_ms(p: &Value) -> Result<u64, String> {
    match p.get("wait_ms") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v
            .as_u64()
            .filter(|ms| *ms <= MAX_WAIT_MS)
            .ok_or_else(|| format!("invalid `wait_ms`: {v}; it takes a whole number of milliseconds from 0 to {MAX_WAIT_MS}")),
    }
}

/// Reads `read` again, while `shown` says no keyboard, until one comes up or `wait_ms` passes: the
/// last state (`before` itself when it was shown or there is no wait).
fn wait_shown<K>(before: K, wait_ms: u64, mut read: impl FnMut() -> Result<K, String>, shown: impl Fn(&K) -> bool) -> Result<K, String> {
    if wait_ms == 0 || shown(&before) {
        return Ok(before);
    }
    Ok(wait_for(&mut read, &shown, std::time::Duration::from_millis(wait_ms))?.0)
}

/// What the native path needs beyond the reader: iOS's key presses and taps, through the iOS
/// backend (simee's HID path).
pub trait Keys {
    /// Presses the key of HID `usage` (keyboard page) on the iOS device.
    fn press(&mut self, device: &str, usage: u16) -> Result<(), String>;
    /// Taps the screen pixel (`x`, `y`), as `tap` takes it.
    fn tap(&mut self, device: &str, x: f64, y: f64) -> Result<(), String>;
    /// Connects (`on`) or disconnects the iOS device's hardware keyboard, as `hardware_keyboard` does.
    fn hardware_keyboard(&mut self, device: &str, on: bool) -> Result<(), String>;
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

    fn hardware_keyboard(&mut self, device: &str, on: bool) -> Result<(), String> {
        let mut p = json!({"device": device, "on": on});
        if let Some(set) = &self.set {
            p["set"] = set.clone();
        }
        crate::ios::call(self.ios, "hardware_keyboard", &p).map(drop)
    }
}

/// Android's Enter, through the emulator's console (adb's `input` under the stock emulator).
struct AndroidKeys<'a>(&'a sim_android::Android, &'a sim_android::Device);

impl Keys for AndroidKeys<'_> {
    fn press(&mut self, _: &str, usage: u16) -> Result<(), String> {
        self.1.press_key(self.0, u32::from(usage), sim_core::keys::PRESS_HOLD)
    }
    fn tap(&mut self, _: &str, _: f64, _: f64) -> Result<(), String> {
        Err("only iOS taps its keyboard's key".into())
    }
    fn hardware_keyboard(&mut self, _: &str, _: bool) -> Result<(), String> {
        Err("only iOS switches its hardware keyboard".into())
    }
}

/// What a native path runs with: the device's UI reader and its keys (on Android, the emulator's Enter).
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
pub fn call(s: &mut crate::Session, platform: Platform, udid: &str, method: &str, p: &Value) -> Result<Value, String> {
    let req = request(method, p)?;
    match platform {
        Platform::Android => {
            let android = s.android.backend().clone();
            let d = android.device(udid)?;
            let mut reader = WithEditor {
                reader: s.observe.reader(Platform::Android),
                editor: Box::new(|| {
                    sim_android::settings_agent::available(&android)?;
                    let agent = DeviceAgent { adb: d.adb(&android)?, android: &android };
                    soft::agent_editor(&agent.request(&soft::agent_request())?)
                }),
                // A hide answers the state it leaves: no keyboard, so no return key to read.
                ask: !matches!(req, Request::State { hide: true, .. }),
            };
            let mut keys = AndroidKeys(&android, &d);
            let mut ctx = Ctx { reader: &mut reader, keys: Some(&mut keys) };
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

/// An Android reader whose frames' `keyboard.return_key` is the focused editor's action, as the
/// stock path reads it (#4260), while a keyboard is shown. The frame's own reading (the IME's key
/// label) stands when the editor can't be read or names no field.
struct WithEditor<'a> {
    reader: &'a mut dyn Reader,
    editor: Box<dyn FnMut() -> Result<Editor, String> + Send + 'a>,
    /// Cleared once the editor couldn't be read, so one call never waits on a failing agent twice.
    ask: bool,
}

impl Reader for WithEditor<'_> {
    fn observe(&mut self, device: &str, automation: Automation) -> Result<Value, String> {
        let mut frame = self.reader.observe(device, automation)?;
        let mut k = frame_keyboard(&frame);
        if self.ask && k.shown {
            match (self.editor)() {
                Ok(editor) => {
                    if let Some(key) = editor.return_key() {
                        k.return_key = Some(key.to_owned());
                        frame["keyboard"] = json!(k);
                    }
                }
                Err(_) => self.ask = false,
            }
        }
        Ok(frame)
    }
    fn watch(&mut self, device: &str, automation: Automation) -> Result<Box<dyn Stream>, String> {
        self.reader.watch(device, automation)
    }
    fn stop(&mut self, device: &str) -> Result<bool, String> {
        self.reader.stop(device)
    }
    fn act(&mut self, device: &str, act: &Act) -> Result<Acted, String> {
        self.reader.act(device, act)
    }
    fn global(&mut self, device: &str, global: &Global) -> Result<Acted, String> {
        self.reader.global(device, global)
    }
}

/// A frame's `keyboard`, read from its windows when the reader gave none.
fn frame_keyboard(frame: &Value) -> Keyboard {
    frame
        .get("keyboard")
        .and_then(|k| serde_json::from_value::<Keyboard>(k.clone()).ok())
        .unwrap_or_else(|| sim_a11y::keyboard::of_frame(frame))
}

/// The keyboard of one observe read, and the read itself (for its `focus`).
fn read(reader: &mut dyn Reader, device: &str, platform: Platform) -> Result<(Keyboard, Value), String> {
    // iOS answers no windows without its automation mode: the default asserts it, as observe's does.
    let automation = if platform == Platform::Ios { Automation::Default } else { Automation::Off };
    let frame = reader.observe(device, automation)?;
    Ok((frame_keyboard(&frame), frame))
}

/// The frame's keyboard as `keyboard` answers it.
fn state_json(k: &Keyboard) -> Value {
    json!({"shown": k.shown, "type": k.layout, "return_key": k.return_key, "return_label": k.return_label, "window": k.window})
}

/// Reads `read` again until it says the keyboard is gone or [`HIDE_WITHIN`] passes after `sent`
/// (named in the error): the last state.
fn wait_hidden<K>(read: impl FnMut() -> Result<K, String>, shown: impl Fn(&K) -> bool, sent: &str) -> Result<K, String> {
    let (now, gone) = wait_for(read, |k| !shown(k), hide_within())?;
    if gone { Ok(now) } else { Err(format!("the keyboard is still shown {} ms after {sent}", hide_within().as_millis())) }
}

/// Reads `read` again until `done` says so or `within` passes: the last read, and whether it was
/// done.
fn wait_for<K>(
    mut read: impl FnMut() -> Result<K, String>,
    done: impl Fn(&K) -> bool,
    within: std::time::Duration,
) -> Result<(K, bool), String> {
    let deadline = Instant::now() + within;
    loop {
        let now = read()?;
        if done(&now) {
            return Ok((now, true));
        }
        if Instant::now() >= deadline {
            return Ok((now, false));
        }
        std::thread::sleep(POLL);
    }
}

/// What the native path read before acting: the keyboard and, for an Android `ime_action`, the
/// focused node (window id and key).
#[derive(Debug)]
struct Look {
    before: Keyboard,
    /// Android: the keyboard's own action key (window id and key), when the IME shows its keys.
    action_key: Option<(i64, String)>,
    /// iOS: the center of the keyboard's return key, in screen pixels, when the frame shows it.
    return_key_at: Option<(f64, f64)>,
    /// A refusal from a read that worked (no keyboard, another return key, a disabled key): the
    /// act reports it as a failure, so `auto` doesn't hand the call to stock, which would only
    /// read the same screen. A look that can't read at all fails instead, and stock may run.
    refusal: Option<String>,
    /// iOS `ime_action` with the software keyboard down: the act disconnects the hardware keyboard
    /// to bring it up, looks again, acts, and connects it again (#4198). A hardware key (a hide, or
    /// `type`'s keys) leaves the simulator keeping the software keyboard down while the hardware
    /// keyboard is connected, and only the software keyboard's return key can be checked.
    bring_up: bool,
}

impl Look {
    fn of(before: Keyboard) -> Look {
        Look { before, action_key: None, return_key_at: None, refusal: None, bring_up: false }
    }

    fn refused(before: Keyboard, why: String) -> Look {
        Look { refusal: Some(why), ..Look::of(before) }
    }
}

/// The native path's look: one observe read, and every refusal, before anything is sent, so `auto`
/// may still run stock. An Android `ime_action` needs the focused node and a return key the
/// keyboard names (an IME that hides its keys, or a hardware keyboard in use, names none): stock's
/// `imeOptions` can still tell then. iOS has no other path, so a return key it can't tell is let
/// through and answered as null.
fn native_look(reader: &mut dyn Reader, platform: Platform, device: &str, req: Request) -> Result<Look, String> {
    let (before, frame) = read(reader, device, platform)?;
    let Request::Action(action) = req else { return Ok(Look::of(before)) };
    if platform == Platform::Ios {
        if !before.shown {
            return Ok(Look { bring_up: true, ..Look::of(before) });
        }
        return Ok(ios_look(before, &frame, action));
    }
    if let Err(why) = soft::check(action, before.shown, before.return_key.as_deref()) {
        return Ok(Look::refused(before, why));
    }
    if before.return_key.is_none() {
        return Err("the keyboard doesn't name its return key (an IME that doesn't expose its keys, or a hardware keyboard in use), so the field's action can't be checked".into());
    }
    if frame.get("focus").is_none_or(Value::is_null) {
        return Err("the keyboard is shown but no node has input focus".into());
    }
    Ok(Look { action_key: sim_a11y::keyboard::android_action_node(&frame), ..Look::of(before) })
}

/// iOS's look for an `ime_action` on a read whose keyboard is `before`: refused for another return
/// key or a disabled one, else where its return key is, when the frame shows it.
fn ios_look(before: Keyboard, frame: &Value, action: ImeAction) -> Look {
    if let Err(why) = soft::check(action, before.shown, before.return_key.as_deref()) {
        return Look::refused(before, why);
    }
    let return_key_at = match ios_return_key(frame, &before) {
        Some(key) if key.get("enabled").and_then(Value::as_bool) == Some(false) => {
            let why = format!(
                "the keyboard's {} key is disabled (iOS turns it off while the field is empty, for example)",
                before.return_key.as_deref().unwrap_or("return")
            );
            return Look::refused(before, why);
        }
        Some(key) => center(key.get("bounds")),
        None => None,
    };
    Look { return_key_at, ..Look::of(before) }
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
/// ime_enter` / iOS's Return. Every iOS answer carries `hardware_keyboard`: what the call left,
/// [`LEFT_AS_FOUND`] when it never touched the connection.
fn native_act(
    reader: &mut dyn Reader,
    keys: Option<&mut dyn Keys>,
    platform: Platform,
    device: &str,
    req: Request,
    look: Look,
) -> Result<Value, String> {
    let mut out = native_act_inner(reader, keys, platform, device, req, look)?;
    if platform == Platform::Ios && out.get("hardware_keyboard").is_none() {
        out["hardware_keyboard"] = json!(LEFT_AS_FOUND);
    }
    Ok(out)
}

fn native_act_inner(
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
        Request::State { hide, wait_ms } if !before.shown && wait_ms > 0 => {
            let up = wait_shown(before, wait_ms, || read(reader, device, platform).map(|(k, _)| k), |k| k.shown)?;
            native_act(reader, keys, platform, device, Request::State { hide, wait_ms: 0 }, Look::of(up))
        }
        Request::State { hide: false, .. } => Ok(state_json(&before)),
        Request::State { hide: true, .. } => {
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
                // A key puts the software keyboard down only while the hardware keyboard is
                // connected; connecting it puts the keyboard down where it was disconnected (#4198).
                (Platform::Ios, Some(keys)) => {
                    keys.hardware_keyboard(device, true)?;
                    keys.press(device, IOS_HIDE_USAGE)?;
                    "connecting the hardware keyboard and a key press (F13)"
                }
                (Platform::Ios, None) => return Err("no key path for iOS".into()),
            };
            let after = wait_hidden(|| read(reader, device, platform).map(|(k, _)| k), |k| k.shown, sent)?;
            let mut out = state_json(&after);
            out["hidden"] = json!(true);
            if platform == Platform::Ios {
                out["warning"] = json!(IOS_HARDWARE_WARNING);
                out["hardware_keyboard"] = json!("connected (a hide needs it; it was disconnected, since the software keyboard was up)");
            }
            Ok(out)
        }
        Request::Action(action) if look.bring_up => match keys {
            Some(keys) => ios_brought_up(reader, keys, device, action),
            None => Err("no key path for iOS".into()),
        },
        Request::Action(action) => {
            let via = match (platform, keys) {
                // The keyboard's key sends the field's own action id, as a person's press does. Gboard hides
                // its keys once a hardware key was typed: a person presses Enter then. Not ACTION_IME_ENTER:
                // a View's listener gets its custom label's id for it, 0 for every other field (#4739).
                (Platform::Android, Some(keys)) => {
                    if press_action_key(reader, device, look.action_key.as_ref())? {
                        "act return key"
                    } else {
                        keys.press(device, soft::HID_RETURN)?;
                        "key enter"
                    }
                }
                // Tapping the keyboard's own key leaves the software keyboard as it is; a HID Return
                // (a keyboard with no return key on screen) is a hardware key, after which the
                // simulator keeps the software keyboard down.
                (Platform::Ios, Some(keys)) => ios_return(keys, device, look.return_key_at)?,
                (_, None) => return Err("no key path for this device".into()),
            };
            Ok(action_json(action, &before, via))
        }
    }
}

/// Android: clicks the keyboard's action key `at`, and whether it took the click. A key that is gone
/// (the keyboard redrew its keys since the look) or refuses did nothing, so the caller may act
/// another way; any other failure may have run and is the call's.
fn press_action_key(reader: &mut dyn Reader, device: &str, at: Option<&(i64, String)>) -> Result<bool, String> {
    let Some((window, key)) = at else { return Ok(false) };
    match reader.act(device, &Act::new(*window, key, "click", &Value::Null)?) {
        Ok(acted) => Ok(acted.accepted),
        Err(e) if e.contains("(stale)") || e.starts_with(crate::observe::code::STALE) => Ok(false),
        Err(e) => Err(e),
    }
}

/// iOS: taps the keyboard's return key at `at`, or presses HID Return when it shows none; how.
fn ios_return(keys: &mut dyn Keys, device: &str, at: Option<(f64, f64)>) -> Result<&'static str, String> {
    match at {
        Some((x, y)) => keys.tap(device, x, y).map(|()| "tap return key"),
        None => keys.press(device, soft::HID_RETURN).map(|()| "HID return key"),
    }
}

/// An `ime_action`'s answer.
fn action_json(action: ImeAction, before: &Keyboard, via: &str) -> Value {
    let mut out = json!({"action": action.as_str(), "return_key": before.return_key, "via": via});
    if via == "HID return key" {
        out["warning"] = json!(IOS_HARDWARE_WARNING);
    }
    out
}

/// How long an iOS `ime_action` that found the software keyboard down reads again before it
/// believes it: right after a tap the keyboard reads `shown: false` for up to ~0.4 s (#4198).
const COMING_UP_WITHIN: std::time::Duration = std::time::Duration::from_millis(600);

/// iOS `ime_action` with the software keyboard down ([`Look::bring_up`], #4198). simee can't read
/// whether the hardware keyboard is connected, so it reads again first (a keyboard just tapped up
/// is still coming), and toggles the hardware keyboard only on evidence it is connected: a text
/// field has focus but no software keyboard shows. Then it disconnects it, waits for the keyboard,
/// checks it as [`ios_look`] says, presses HID Return, and connects it again whatever happened,
/// which puts the software keyboard back down. With no focused field nothing is touched. The answer's
/// `hardware_keyboard` says what the call left.
fn ios_brought_up(reader: &mut dyn Reader, keys: &mut dyn Keys, device: &str, action: ImeAction) -> Result<Value, String> {
    let ((_, frame), shown) = wait_for(|| read(reader, device, Platform::Ios), |(k, _)| k.shown, COMING_UP_WITHIN.min(hide_within()))?;
    if shown {
        let look = ios_look(read(reader, device, Platform::Ios)?.0, &frame, action);
        if let Some(why) = look.refusal {
            return Err(why);
        }
        let via = ios_return(keys, device, look.return_key_at)?;
        let mut out = action_json(action, &look.before, via);
        out["hardware_keyboard"] = json!(LEFT_AS_FOUND);
        return Ok(out);
    }
    if frame.get("focus").is_none_or(Value::is_null) {
        return Err("no software keyboard is shown and no text field has focus, so nothing was sent and the hardware keyboard was left as found: focus a field (tap it) first".into());
    }
    keys.hardware_keyboard(device, false)?;
    let acted = (|| {
        let ((up, frame), shown) = wait_for(|| read(reader, device, Platform::Ios), |(k, _)| k.shown, hide_within())?;
        if !shown {
            return Err(format!(
                "no software keyboard came up within {} ms of disconnecting the hardware keyboard, so the field can't be acted on",
                hide_within().as_millis()
            ));
        }
        let look = ios_look(up, &frame, action);
        if let Some(why) = look.refusal {
            return Err(why);
        }
        // HID Return, not a tap on the return key: connecting the hardware keyboard takes the software
        // one away, and a tap sent just before was lost with it (every time on iOS 27.2), while the
        // call reported success (#4198).
        keys.press(device, soft::HID_RETURN)?;
        Ok(json!({"action": action.as_str(), "return_key": look.before.return_key, "via": "HID return key"}))
    })();
    let restored = keys.hardware_keyboard(device, true);
    let mut out = acted.map_err(|e| format!("{e} (the hardware keyboard was disconnected, then connected again)"))?;
    restored.map_err(|e| format!("the action ran, but connecting the hardware keyboard again failed: {e}"))?;
    out["software_keyboard"] = json!("brought up");
    out["hardware_keyboard"] =
        json!("connected again (a field had focus with no software keyboard, so it was taken to be connected before)");
    Ok(out)
}

/// An iOS answer's `hardware_keyboard` when the call never changed the connection.
const LEFT_AS_FOUND: &str = "left as found";

/// The native path whole: [`native_look`], then [`native_act`].
#[cfg(any(test, feature = "testing"))]
fn native(reader: &mut dyn Reader, keys: Option<&mut dyn Keys>, platform: Platform, device: &str, req: Request) -> Result<Value, String> {
    let look = native_look(reader, platform, device, req)?;
    native_act(reader, keys, platform, device, req, look)
}

/// The `warning` on an iOS result that left the simulator in hardware-keyboard mode.
const IOS_HARDWARE_WARNING: &str = "the simulator is now in hardware-keyboard mode: the software keyboard stays down on later fields until `hardware_keyboard {on: false}`";

/// The HID usage iOS's hide presses: F13, a key nothing types or binds. With the hardware keyboard
/// connected (`hardware_keyboard`, the simulator's default), a key from it puts the software
/// keyboard down, and it stays down while that keyboard is in use: `hardware_keyboard {on: false}`
/// brings it back. Disconnected, the key changes nothing, so the hide connects it first.
const IOS_HIDE_USAGE: u16 = 0x68;

/// What the stock path needs of a guest: one shell command's output.
pub trait Shell {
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
        Request::State { hide, wait_ms } if !before.shown && wait_ms > 0 => {
            let up = wait_shown(before, wait_ms, || dump(sh), |e| e.shown)?;
            stock_act(sh, Request::State { hide, wait_ms: 0 }, up)
        }
        Request::State { hide: false, .. } => Ok(editor_json(&before)),
        Request::State { hide: true, .. } => {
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
#[cfg(any(test, feature = "testing"))]
fn stock(sh: &impl Shell, req: Request) -> Result<Value, String> {
    let before = stock_look(sh, req)?;
    stock_act(sh, req, before)
}

#[cfg(test)]
#[path = "keyboard_tests.rs"]
mod tests;
