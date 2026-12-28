//! `act`'s text edits on an iOS device (#2434): `crate::node_text`'s [`Editor`] over the device's
//! observe reader (the accessibility helper `observe` keeps) and its HID input: a `tap` at the
//! field's center, the key chords on the input worker, and the text entered as `type` enters it.
//! One path, simee's own: `simctl` has no way to focus or edit a node, so `backend: stock` answers
//! `unsupported`.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::hid::KeyEvent;
use sim_core::platform::Platform;

use super::{Session, input, press_keys};
use crate::node_text::{Editor, Request, edit};
use crate::observe::{Automation, Reader, code, coded};
use crate::params::str_param;

/// Why `backend: stock` can't edit a node.
const NO_STOCK: &str = "act's text edits have no stock path on iOS: simctl can't focus or edit a node (it has no accessibility \
                        actions); use backend native or auto";

struct Device<'a> {
    s: &'a mut Session,
    reader: &'a mut dyn Reader,
    udid: &'a str,
}

impl Editor for Device<'_> {
    fn observe(&mut self) -> Result<Value, String> {
        self.reader.observe(self.udid, Automation::Default)
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), String> {
        input(self.s, "tap", &json!({"device": self.udid, "x": x, "y": y})).map(drop)
    }

    fn keys(&mut self, keys: &[KeyEvent]) -> Result<(), String> {
        press_keys(self.s, self.udid, keys.to_vec())
    }

    fn clear(&mut self) -> Result<(), String> {
        input(self.s, "type", &json!({"device": self.udid, "text": "", "clear": true})).map(drop)
    }

    fn type_text(&mut self, text: &str, secret: bool) -> Result<(), String> {
        // A secure field's text with no US key is pasted: put the pasteboard back after, so the
        // password isn't left there (or in a host pasteboard synced with it).
        input(self.s, "type", &json!({"device": self.udid, "text": text, "restore_clipboard": secret})).map(drop)
    }

    fn pause(&mut self, d: Duration) {
        std::thread::sleep(d);
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// `act {action: set_text|append_text|clear_text}` on the iOS device `udid`, read through
/// `reader` (the session's iOS observe reader).
pub(crate) fn act_text(s: &mut Session, reader: &mut dyn Reader, udid: &str, p: &Value) -> Result<Value, String> {
    let req = Request::parse(p)?;
    if str_param(p, "backend") == Some("stock") {
        return Err(coded(code::UNSUPPORTED, NO_STOCK));
    }
    let mut device = Device { s, reader, udid };
    crate::backend::run(
        "act",
        Platform::Ios,
        p,
        &mut device,
        |_| None,
        (|_| Ok(()), |d, ()| edit(d, &req)),
        (|_| Err(coded(code::UNSUPPORTED, NO_STOCK)), |_, ()| Err(coded(code::UNSUPPORTED, NO_STOCK))),
    )
}
