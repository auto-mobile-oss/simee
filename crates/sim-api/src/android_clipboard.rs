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
pub(crate) const METHODS: [&str; 2] = ["clipboard_get", "clipboard_set"];

/// How long a set waits for the guest to take the text (`type`'s wait for a paste).
const WAIT: Duration = Duration::from_secs(2);

/// How often that wait asks emu.
const POLL: Duration = Duration::from_millis(20);

/// Dispatches [`METHODS`].
pub(crate) fn call(d: &Device, method: &str, p: &Value) -> Result<Value, String> {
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
fn get(d: &Device) -> Result<String, String> {
    if status(d)? == Delivery::NoGuest {
        return Err(clip::no_guest(&d.info.name));
    }
    clip::android_decode(&console(d, clip::ANDROID_GET)?)
}

/// Puts `text` on the guest clipboard and waits up to `wait` for the guest to take it. With no
/// clipboard agent connected (a booting device) it fails at once: nothing would take the text.
fn set(d: &Device, text: &str, wait: Duration) -> Result<(), String> {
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

#[cfg(all(test, unix))]
mod tests {
    use serde_json::{Value, json};
    use sim_android::testing::{FakeEmulator, fake_emulator, fake_old_emulator, fake_stock_emulator};

    use crate::methods::{Session, call};

    /// A fake emulator with the directory its AVD lives in, which goes when it does.
    struct Emulator(FakeEmulator, #[allow(dead_code)] sim_core::scratch::Scratch);

    impl std::ops::Deref for Emulator {
        type Target = FakeEmulator;
        fn deref(&self) -> &FakeEmulator {
            &self.0
        }
    }

    /// A running AVD `phone` under a fake emulator `start` makes. Keep the emulator: it answers
    /// the console for as long as it lives.
    fn session(tag: &str, start: fn(&sim_android::Android, &str) -> FakeEmulator) -> (Session, Emulator) {
        let (android, emulator) = avd(tag, start);
        (Session::with_android(android), emulator)
    }

    fn avd(tag: &str, start: fn(&sim_android::Android, &str) -> FakeEmulator) -> (sim_android::Android, Emulator) {
        let root = sim_core::scratch::Scratch::short(&format!("sa-clip-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
        let emulator = start(&android, "phone");
        (android, Emulator(emulator, root))
    }

    fn run(s: &mut Session, method: &str, p: Value) -> Result<Value, String> {
        let mut p = p;
        p["device"] = json!("phone");
        p["platform"] = json!("android");
        call(s, method, &p)
    }

    #[test]
    fn unicode_text_round_trips_exactly() {
        let (mut s, emulator) = session("round", fake_emulator);
        let text = "\u{e9}t\u{e9} \u{65e5}\u{672c}\u{8a9e} \u{1f44b}\u{1f3fd}\ntwo  spaces";
        assert_eq!(run(&mut s, "clipboard_set", json!({ "text": text })), Ok(Value::Null));
        assert_eq!(run(&mut s, "clipboard_get", json!({})), Ok(json!({ "text": text })));
        let log = emulator.console.lock().expect("log").clone();
        let set = format!("clipboard set-hex {}", sim_core::paste::hex_encode(text.as_bytes()));
        assert_eq!(log, [set.as_str(), "clipboard status", "clipboard status", "clipboard get-hex"]);
        assert_eq!(run(&mut s, "clipboard_set", json!({ "text": "" })), Ok(Value::Null), "empty text clears");
        assert_eq!(run(&mut s, "clipboard_get", json!({})), Ok(json!({ "text": "" })));
    }

    #[test]
    fn a_set_too_big_for_an_app_to_read_is_set_whole_with_a_warning() {
        let (mut s, _emulator) = session("big", fake_emulator);
        let at_cap = "a".repeat(sim_core::clipboard::ANDROID_APP_READ_MAX);
        assert_eq!(run(&mut s, "clipboard_set", json!({ "text": at_cap })), Ok(Value::Null));
        let big = "a".repeat(1 << 20);
        let answer = run(&mut s, "clipboard_set", json!({ "text": big })).expect("set");
        let warning = answer["warning"].as_str().expect("warning");
        assert!(warning.contains("1048576 bytes") && warning.contains("kills the app"), "{warning}");
        assert!(!warning.contains("aaaa"), "never the text");
        let got = run(&mut s, "clipboard_get", json!({})).expect("get");
        assert_eq!(got["text"].as_str().map(str::len), Some(1 << 20), "set whole, not truncated");
    }

    #[test]
    fn a_set_waits_for_the_guest_and_says_when_it_did_not_take_it() {
        let (android, emulator) = avd("pending", fake_emulator);
        *emulator.clipboard_status.lock().expect("status") = "pending".into();
        let d = android.device("phone").expect("device");
        let err = super::set(&d, "hi", std::time::Duration::from_millis(60)).expect_err("pending");
        assert!(err.contains("within 60 ms"), "{err}");
        *emulator.clipboard_status.lock().expect("status") = "no-guest".into();
        let err = super::set(&d, "hi", std::time::Duration::ZERO).expect_err("no guest");
        assert!(err.contains("isn't connected"), "{err}");
        let err = super::get(&d).expect_err("no guest");
        assert!(err.contains("isn't connected"), "{err}");
        assert_eq!(emulator.console.lock().expect("log").last().map(String::as_str), Some("clipboard status"), "nothing read");
    }

    #[test]
    fn a_set_with_no_agent_fails_after_one_status_without_waiting() {
        let (mut s, emulator) = session("noguest", fake_emulator);
        *emulator.clipboard_status.lock().expect("status") = "no-guest".into();
        // The full 2 s wait: the old poll asked for status about 100 times before failing.
        let err = run(&mut s, "clipboard_set", json!({ "text": "hi" })).expect_err("no guest");
        assert!(err.contains("isn't connected"), "{err}");
        let log = emulator.console.lock().expect("log").clone();
        assert_eq!(log, ["clipboard set-hex 6869", "clipboard status"], "one status, then the error");
    }

    #[test]
    fn the_stock_emulator_and_an_old_emu_are_refused_with_the_fix() {
        let (mut s, emulator) = session("stock", fake_stock_emulator);
        let err = run(&mut s, "clipboard_get", json!({})).expect_err("stock");
        assert!(err.contains("stock emulator") && err.contains("simee boot"), "{err}");
        assert!(emulator.console.lock().expect("log").is_empty(), "nothing sent to a stock console");
        drop((s, emulator));
        let (mut s, _emulator) = session("old", fake_old_emulator);
        // The fake's old emu still has `clipboard`; only parameters are checked before the console.
        assert!(run(&mut s, "clipboard_set", json!({})).expect_err("text").contains("text"));
    }

    #[test]
    fn help_lists_both_platforms() {
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        for method in super::METHODS {
            let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == method)).expect(method);
            assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
        }
    }
}
