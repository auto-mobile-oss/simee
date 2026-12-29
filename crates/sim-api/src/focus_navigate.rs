//! `focus_navigate` (#2522): moves D-pad focus to an element of a focus-driven screen, on Android
//! and Apple TV, as AutoMobile's `focusNavigate` does. The walk itself (which direction to press
//! after each read) is `sim_core::focus_walk`; this runs it on a device. Two backends (#2428):
//!
//! - Native reads the device's UI reader, as `observe` does, and presses with `button`'s native
//!   path: simee's own input on Android, the Siri Remote's arrows on Apple TV.
//! - Stock, Android's, reads `uiautomator dump` and presses `input keyevent`. Apple TV has none:
//!   `simctl` neither reads the screen nor sends input, so `backend: stock` is refused there.
//!
//! The first read is the path's check: when native can't read, `auto` runs stock, before anything
//! is pressed. Once a key was sent the walk stays on its path.

use std::time::Duration;

use serde_json::{Value, json};
use sim_a11y::wire::ObserveFrame;
use sim_core::focus_nav::Direction;
use sim_core::focus_walk::{
    DEFAULT_MAX_STEPS, DEFAULT_SETTLE_MS, Escape, MAX_SETTLE_MS, MAX_STEPS_LIMIT, Options, Status, Step, Until, Walk,
};
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;

use crate::observe::{Automation, Reader};
use crate::params::{opt_bool, opt_u64, str_param};

/// What one call asks for, read before either path runs so both refuse a bad request alike.
#[derive(Clone, Debug)]
struct Request {
    options: Options,
    settle: Duration,
    select: bool,
}

fn request(platform: Platform, p: &Value) -> Result<Request, String> {
    let given = |name: &str| -> Result<Option<String>, String> {
        match p.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
            Some(v) => Err(format!("`{name}` takes a non-empty string, not {v}")),
        }
    };
    let whole = |name: &str, default: u64, range: std::ops::RangeInclusive<u64>| -> Result<u64, String> {
        let value = match p.get(name) {
            None | Some(Value::Null) => default,
            Some(v) => opt_u64(p, name).ok_or_else(|| format!("`{name}` takes a whole number, not {v}"))?,
        };
        if range.contains(&value) { Ok(value) } else { Err(format!("`{name}` is from {} to {}, not {value}", range.start(), range.end())) }
    };
    let direction = match given("direction")?.as_deref() {
        None => None,
        Some("up") => Some(Direction::Up),
        Some("down") => Some(Direction::Down),
        Some("left") => Some(Direction::Left),
        Some("right") => Some(Direction::Right),
        Some(d) => return Err(format!("unknown direction `{d}` (up, down, left, right)")),
    };
    let until = Until {
        text: given("text")?,
        content_desc: given("content_desc")?,
        resource_id: given("resource_id")?,
        label: given("label")?,
        element_id: given("element_id")?,
    };
    let max_steps = whole("max_steps", DEFAULT_MAX_STEPS.into(), 1..=MAX_STEPS_LIMIT.into())?;
    let options = Options { until, direction, max_steps: max_steps as u32, escapes: platform == Platform::Android };
    Walk::new(options.clone())?;
    Ok(Request {
        options,
        settle: Duration::from_millis(whole("settle_ms", DEFAULT_SETTLE_MS, 0..=MAX_SETTLE_MS)?),
        select: opt_bool(p, "select")?.unwrap_or(false),
    })
}

/// What `focus_navigate` refuses for its parameters alone.
pub(crate) fn early(platform: Platform, p: &Value) -> Result<(), String> {
    request(platform, p).map(drop)
}

/// A key a walk sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Move(Direction),
    Select,
    Escape(Escape),
}

/// One path to a device: its reads and its keys.
trait Remote {
    fn read(&mut self) -> Result<ObserveFrame, String>;
    fn press(&mut self, key: Key) -> Result<(), String>;
}

/// The device behind both paths.
struct Device<'a> {
    platform: Platform,
    udid: &'a str,
    set: Option<Value>,
    reader: &'a mut dyn Reader,
    android: &'a mut crate::android::Session,
    ios: &'a mut crate::ios::Session,
    stock: bool,
}

impl Remote for Device<'_> {
    fn read(&mut self) -> Result<ObserveFrame, String> {
        // iOS answers no windows without its automation mode: the default asserts it, as observe's does.
        let automation = if self.platform == Platform::Ios { Automation::Default } else { Automation::Off };
        let frame = if self.stock { self.reader.observe_stock(self.udid)? } else { self.reader.observe(self.udid, automation)? };
        ObserveFrame::from_value(&frame).map_err(|e| format!("the reader's frame can't be used: {e}"))
    }

    fn press(&mut self, key: Key) -> Result<(), String> {
        let mut p = json!({"device": self.udid});
        let method = match key {
            Key::Escape(Escape::Tab) => {
                p["key"] = json!("TAB");
                "key"
            }
            Key::Move(d) => {
                p["button"] = json!(match d {
                    Direction::Up => "dpad-up",
                    Direction::Down => "dpad-down",
                    Direction::Left => "dpad-left",
                    Direction::Right => "dpad-right",
                });
                "button"
            }
            Key::Select => {
                p["button"] = json!("dpad-center");
                "button"
            }
            Key::Escape(Escape::Back) => {
                p["button"] = json!("back");
                "button"
            }
        };
        match self.platform {
            Platform::Android => {
                p["backend"] = json!(if self.stock { "stock" } else { "auto" });
                crate::android::call(self.android, method, &p, self.udid).map(drop)
            }
            Platform::Ios => {
                if let Some(set) = &self.set {
                    p["set"] = set.clone();
                }
                crate::ios::call(self.ios, method, &p).map(drop)
            }
        }
    }
}

/// Runs the walk from `first`, waiting `req.settle` after every step.
fn run(remote: &mut dyn Remote, req: &Request, first: ObserveFrame) -> Result<Value, String> {
    let mut walk = Walk::new(req.options.clone())?;
    let mut frame = first;
    let mut sent = 0u32;
    let outcome = loop {
        let keys = match walk.read(&frame) {
            Step::Done(outcome) => break outcome,
            Step::Reread => Vec::new(),
            Step::Press(d) => vec![Key::Move(d)],
            Step::Escape(keys) => keys.into_iter().map(Key::Escape).collect(),
        };
        for key in keys {
            remote.press(key).map_err(|e| after(sent, &e))?;
            sent += 1;
        }
        std::thread::sleep(req.settle);
        frame = remote.read().map_err(|e| after(sent, &e))?;
    };
    let reached = outcome.status == Status::Focused;
    if reached && req.select {
        remote.press(Key::Select).map_err(|e| format!("the target has focus, but select couldn't be pressed: {e}"))?;
    }
    let mut out = serde_json::to_value(&*outcome).map_err(|e| e.to_string())?;
    out["success"] = json!(reached);
    out["selected"] = json!(reached && req.select);
    Ok(out)
}

/// An error once keys were sent, which says so: focus may have moved.
fn after(sent: u32, e: &str) -> String {
    if sent == 0 { e.to_owned() } else { format!("{e} (after {sent} key presses: focus may have moved)") }
}

/// Runs `focus_navigate` on the `platform` device `udid` (resolved by the dispatcher).
pub(crate) fn call(s: &mut crate::Session, platform: Platform, udid: &str, p: &Value) -> Result<Value, String> {
    let req = request(platform, p)?;
    if platform == Platform::Ios {
        if str_param(p, "backend") == Some("stock") {
            return Err(crate::observe::coded(crate::observe::code::UNSUPPORTED, NO_STOCK));
        }
        if crate::ios::form_factor(&mut s.ios, p)? != Some(FormFactor::Tv) {
            return Err(crate::observe::coded(
                crate::observe::code::UNSUPPORTED,
                "`focus_navigate` runs on Android and Apple TV: this device has no remote that moves focus",
            ));
        }
        s.observe.ios.use_set(s.ios.set()?);
    }
    let mut device = Device {
        platform,
        udid,
        set: p.get("set").filter(|v| !v.is_null()).cloned(),
        reader: s.observe.reader(platform),
        android: &mut s.android,
        ios: &mut s.ios,
        stock: false,
    };
    crate::backend::run(
        "focus_navigate",
        platform,
        p,
        &mut device,
        |_| None,
        (|d: &mut Device| d.read(), |d: &mut Device, first| run(d, &req, first)),
        (
            |d: &mut Device| {
                if d.platform == Platform::Ios {
                    return Err(NO_STOCK.to_owned());
                }
                d.stock = true;
                d.read()
            },
            |d: &mut Device, first| run(d, &req, first),
        ),
    )
}

const NO_STOCK: &str =
    "`focus_navigate` has no stock path on Apple TV: simctl neither reads the screen nor presses the remote (use backend native or auto)";

#[cfg(test)]
#[path = "focus_navigate_tests.rs"]
mod tests;
