//! `clipboard_get` and `clipboard_set` on Android (#162): the guest clipboard through emu's
//! clipboard pipe on its console, the path `type` pastes through (`sim_android`'s
//! `type_text_within`). No adb, so any API level whose guest runs the clipboard agent; the stock
//! emulator's console has no clipboard, so a device it runs is refused with the fix. The commands
//! and the reading of their replies are `sim_core::clipboard`'s.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::Device;
use sim_core::clipboard::{self as clip, Delivery};

use crate::params::need_str;

/// The methods this module serves.
pub const METHODS: [&str; 2] = ["clipboard_get", "clipboard_set"];

/// How long a set waits for the guest to take the text (`type`'s wait for a paste).
const WAIT: Duration = Duration::from_secs(2);

/// How often that wait asks emu.
const POLL: Duration = Duration::from_millis(20);

/// Dispatches [`METHODS`].
pub fn call(d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    crate::backend::refuse_on_bypass(method, p, "on Android")?;
    match method {
        "clipboard_get" => get(d).map(|text| json!({ "text": text })),
        "clipboard_set" => {
            let text = need_str(p, "text")?;
            clip::check_text(text)?;
            set(d, text, WAIT)?;
            // Set whole, but an app can't read that much back (#1420): say so rather than let a
            // paste kill the app.
            Ok(clip::android_size_warning(text.len()).map_or(Value::Null, |w| json!({ "warning": w })))
        }
        other => Err(format!("`{other}` isn't a clipboard method")),
    }
}

/// One console command, its error read as [`clip::android_console_error`] says.
fn console(d: &Device, command: &str) -> Result<Vec<String>, String> {
    if d.running.as_ref().is_some_and(|r| !r.simee) {
        return Err(clip::stock_refusal(&d.info.name, &d.info.udid));
    }
    d.console(&[command.to_owned()]).map_err(|e| clip::android_console_error(&e, &d.info.name))
}

fn status(d: &Device) -> Result<Delivery, String> {
    Delivery::parse(&console(d, clip::ANDROID_STATUS)?)
}

/// The guest clipboard's text. Refused while no agent is connected: emu's copy may then not be
/// what the device holds.
pub fn get(d: &Device) -> Result<String, String> {
    if status(d)? == Delivery::NoGuest {
        return Err(clip::no_guest(&d.info.name));
    }
    clip::android_decode(&console(d, clip::ANDROID_GET)?)
}

/// Puts `text` on the guest clipboard and waits up to `wait` for the guest to take it. With no
/// clipboard agent connected (a booting device) it fails at once: nothing would take the text.
pub fn set(d: &Device, text: &str, wait: Duration) -> Result<(), String> {
    console(d, &clip::android_set(text))?;
    let deadline = Instant::now() + wait;
    loop {
        let now = status(d)?;
        if now == Delivery::Delivered {
            return Ok(());
        }
        if now == Delivery::NoGuest || Instant::now() >= deadline {
            return Err(clip::not_delivered(&d.info.name, wait.as_millis(), now));
        }
        std::thread::sleep(POLL);
    }
}
