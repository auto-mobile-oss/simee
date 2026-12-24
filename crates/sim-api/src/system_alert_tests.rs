use serde_json::{Value, json};
use sim_a11y::act::{Act, Acted};

use super::*;
use crate::observe::{Automation, Reader, Stream};

const ANDROID: &str = include_str!("../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");
const ANR_PENDING: &str = include_str!("../../sim-core/testdata/dumpsys-window-windows-anr-pending-api36.txt");
const ANR_FOCUSED: &str = include_str!("../../sim-core/testdata/dumpsys-window-windows-anr-focused-api36.txt");

/// The recorded frame of the location prompt (window 27), and one with no alert.
fn recorded(line: usize) -> Value {
    serde_json::from_str(ANDROID.lines().nth(line).expect("frame")).expect("json")
}

fn node(key: &str, role: &str, label: &str, id: &str) -> Value {
    json!({"key": key, "role": role, "label": label, "identifier": id, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10}, "children": []})
}

/// An ANR dialog of `process`, as the Android reader frames it.
fn anr_frame(process: &str) -> Value {
    let kids = vec![
        node("c", "button", "Close app", "android:id/aerr_close"),
        node("i", "button", "App info", "android:id/aerr_app_info"),
        node("w", "button", "Wait", "android:id/aerr_wait"),
    ];
    let root = json!({"key": "r", "role": "group", "label": null, "identifier": null, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10}, "children": kids});
    json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": 1, "device_uptime_ms": 1, "source": "uiautomation",
        "read_ms": 1, "displays": [], "windows": [{"id": 5, "kind": "alert", "app": "android", "title": format!("Application Not Responding: {process}"),
        "bounds": {"x": 0, "y": 0, "width": 720, "height": 1280}, "display": 0, "layer": 0, "active": true, "focused": true, "pip": false,
        "hash": "h", "root": root}]})
}

/// A reader whose native and stock reads are `frame` (or `stock` for the stock read when set),
/// recording what each path sent.
struct Fake {
    frame: Value,
    stock: Option<Value>,
    native_fails: bool,
    sent: Vec<String>,
}

impl Fake {
    fn new(frame: Value) -> Fake {
        Fake { frame, stock: None, native_fails: false, sent: Vec::new() }
    }
}

impl Reader for Fake {
    fn observe(&mut self, _: &str, _: Automation) -> Result<Value, String> {
        if self.native_fails {
            return Err(coded(code::UNSUPPORTED, "no reader on this device"));
        }
        self.sent.push("observe".into());
        Ok(self.frame.clone())
    }
    fn observe_stock(&mut self, _: &str) -> Result<Value, String> {
        self.sent.push("dump".into());
        Ok(self.stock.clone().unwrap_or_else(|| self.frame.clone()))
    }
    fn watch(&mut self, _: &str, _: Automation) -> Result<Box<dyn Stream>, String> {
        Err("no watch".into())
    }
    fn stop(&mut self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn act(&mut self, _: &str, act: &Act) -> Result<Acted, String> {
        self.sent.push(format!("act {} {} {}", act.window, act.key, act.action));
        Ok(Acted { accepted: true, offered: Some(true), held: None })
    }
    fn act_stock(&mut self, _: &str, act: &Act) -> Result<Acted, String> {
        self.sent.push(format!("tap {} {} {}", act.window, act.key, act.action));
        Ok(Acted { accepted: true, offered: Some(false), held: None })
    }
}

fn call(fake: &mut Fake, params: Value) -> Result<Value, String> {
    let press = press_arg(&params)?;
    run(fake, Platform::Android, "pixel", &params, press.as_ref())
}

/// What was sent to the device: everything but the reads.
fn sent(f: &Fake) -> Vec<&str> {
    f.sent.iter().map(String::as_str).filter(|s| *s != "observe" && *s != "dump").collect()
}

#[test]
fn a_read_reports_the_kind_title_and_buttons_on_both_paths() {
    for backend in ["native", "stock"] {
        let mut f = Fake::new(recorded(1));
        let r = call(&mut f, json!({"device": "pixel", "backend": backend})).expect("read");
        assert_eq!(r["backend_used"], backend);
        assert_eq!(r["alert"]["kind"], "location");
        assert_eq!(r["alert"]["title"], "Allow Camera to access this device’s location?");
        assert_eq!(r["alert"]["system_process"], false);
        let buttons: Vec<_> =
            r["alert"]["buttons"].as_array().expect("buttons").iter().map(|b| b["label"].as_str().expect("label")).collect();
        assert_eq!(buttons, ["While using the app", "Only this time", "Don’t allow"]);
        assert!(r.get("pressed").is_none());
        assert!(sent(&f).is_empty(), "{backend}: a read sends nothing: {:?}", f.sent);
    }
}

#[test]
fn accept_deny_and_a_label_press_the_expected_node_through_act_or_input_tap() {
    let cases = [
        (json!("accept"), "While using the app", "ffffffff00000017"),
        (json!("deny"), "Don’t allow", "ffffffff0000001b"),
        (json!("only this time"), "Only this time", "ffffffff00000018"),
    ];
    for (backend, verb) in [("native", "act"), ("stock", "tap")] {
        for (press, label, key) in &cases {
            let mut f = Fake::new(recorded(1));
            let r = call(&mut f, json!({"device": "pixel", "press": press, "backend": backend})).expect("press");
            assert_eq!(r["backend_used"], backend);
            assert_eq!(r["pressed"]["label"], *label, "{backend} {press}");
            assert_eq!(r["pressed"]["key"], *key);
            assert_eq!(r["via"], if backend == "native" { "act click" } else { "input tap" });
            assert_eq!(sent(&f), [format!("{verb} 27 {key} click")], "{backend} {press}");
        }
    }
}

#[test]
fn auto_prefers_native_and_runs_stock_when_the_reader_cant_start() {
    let mut f = Fake::new(recorded(1));
    let r = call(&mut f, json!({"device": "pixel", "press": "accept"})).expect("auto");
    assert_eq!(r["backend_used"], "native");
    let mut f = Fake::new(recorded(1));
    f.native_fails = true;
    let r = call(&mut f, json!({"device": "pixel", "press": "accept"})).expect("fallback");
    assert_eq!((r["backend_used"].as_str(), r["via"].as_str()), (Some("stock"), Some("input tap")));
    assert!(r["fallback_reason"].is_string());
}

#[test]
fn a_system_process_anr_is_only_ever_answered_with_wait() {
    for dump in [ANR_PENDING, ANR_FOCUSED] {
        let process = sim_core::window::anr_dialog(dump).expect("the recorded ANR");
        assert_eq!(process, "com.android.systemui");
        for backend in ["native", "stock"] {
            for press in ["accept", "deny", "wait", "Wait"] {
                let mut f = Fake::new(anr_frame(&process));
                let r = call(&mut f, json!({"device": "pixel", "press": press, "backend": backend})).expect("wait");
                assert_eq!(r["pressed"]["label"], "Wait", "{backend} {press}");
                assert_eq!(r["pressed"]["id"], "android:id/aerr_wait");
                assert_eq!(sent(&f), [format!("{} 5 w click", if backend == "native" { "act" } else { "tap" })]);
            }
            for press in ["Close app", "close app", "App info"] {
                let mut f = Fake::new(anr_frame(&process));
                let why = call(&mut f, json!({"device": "pixel", "press": press, "backend": backend})).expect_err("refused");
                assert!(why.contains("Wait only"), "{why}");
                assert!(sent(&f).is_empty(), "{backend} {press}: nothing was sent: {:?}", f.sent);
            }
        }
    }
}

#[test]
fn with_no_alert_it_answers_null_and_a_press_is_refused_before_anything_is_sent() {
    for backend in ["native", "stock"] {
        let mut f = Fake::new(recorded(0));
        let r = call(&mut f, json!({"device": "pixel", "backend": backend})).expect("read");
        assert_eq!((r["alert"].clone(), r["backend_used"].as_str()), (Value::Null, Some(backend)));
        let why = call(&mut f, json!({"device": "pixel", "press": "accept", "backend": backend})).expect_err("nothing to press");
        assert!(why.contains("no system alert"), "{why}");
        assert!(sent(&f).is_empty());
    }
}

#[test]
fn a_label_that_names_no_button_lists_the_ones_there_and_sends_nothing() {
    let mut f = Fake::new(recorded(1));
    let why = call(&mut f, json!({"device": "pixel", "press": "Maybe"})).expect_err("no such button");
    assert!(why.contains("Maybe") && why.contains("While using the app"), "{why}");
    assert!(sent(&f).is_empty());
    // A refusal from a screen that was read doesn't hand the call to the other path.
    assert_eq!(f.sent, ["observe"]);
}

#[test]
fn press_must_be_a_non_empty_string() {
    assert_eq!(press_arg(&json!({})), Ok(None));
    assert_eq!(press_arg(&json!({"press": "deny"})), Ok(Some(Press::Deny)));
    assert!(press_arg(&json!({"press": ""})).is_err());
    assert!(press_arg(&json!({"press": 3})).is_err());
}

#[test]
fn the_method_table_names_the_platforms_and_their_backends() {
    let row = crate::METHODS.iter().find(|(n, ..)| *n == "system_alert").expect("system_alert is a method");
    assert!(row.1.contains("press?"), "{}", row.1);
    assert_eq!(crate::platforms("system_alert"), [Platform::Android, Platform::Ios]);
    let d = crate::backend::declared("system_alert", Platform::Android).expect("declared");
    assert!(d.mutating, "a call with press changes the device");
}

/// Camera's location prompt on one API 36 emulator, read by simee's reader and by `uiautomator
/// dump` (#2431): the parity harness finds no difference once each path's own window ids and node
/// keys (`parity_ignored`) are left out, for a read and for each press.
#[test]
fn recorded_native_and_stock_reads_of_one_prompt_agree() {
    let native: Value =
        serde_json::from_str(include_str!("../../sim-a11y/testdata/a11y-observe-android-api36-permission.json")).expect("json");
    let printed =
        sim_a11y::uiautomator_wire::split_read(include_str!("../../sim-a11y/testdata/a11y-uiautomator-read-api36-permission.txt"));
    let stock = sim_a11y::uiautomator_wire::observe_frame(&printed, &sim_a11y::uiautomator_wire::StockRead::default()).expect("a frame");
    for press in [None, Some("accept"), Some("deny"), Some("Only this time")] {
        let mut answers = Vec::new();
        for backend in ["native", "stock"] {
            let mut f = Fake::new(native.clone());
            f.stock = Some(stock.clone());
            let mut p = json!({"device": "pixel", "backend": backend});
            if let Some(press) = press {
                p["press"] = json!(press);
            }
            answers.push(call(&mut f, p).expect("answered"));
        }
        assert_eq!(answers[0]["alert"]["kind"], "location", "{}", answers[0]);
        assert_ne!(answers[0]["alert"]["window"], answers[1]["alert"]["window"], "each path's own window id");
        let diffs = sim_core::backend::parity_diff(&answers[0], &answers[1], crate::backend::parity_ignored("system_alert"));
        assert!(diffs.is_empty(), "{press:?}: {diffs:?}\nnative {}\nstock {}", answers[0], answers[1]);
    }
}

#[test]
fn a_chooser_s_app_is_tapped_on_the_native_path_and_its_button_clicked() {
    let frame: Value = serde_json::from_str(include_str!("../../sim-core/testdata/observe-resolver-api36.json")).expect("json");
    let mut f = Fake::new(frame);
    let r = call(&mut f, json!({"device": "pixel", "press": "chrome", "backend": "native"})).expect("an app");
    assert_eq!(
        (r["alert"]["kind"].as_str(), r["via"].as_str(), r["pressed"]["label"].as_str()),
        (Some("chooser"), Some("tap"), Some("Chrome"))
    );
    assert!(sent(&f).is_empty(), "the caller taps it: {:?}", f.sent);
    let r = call(&mut f, json!({"device": "pixel", "press": "chrome", "backend": "stock"})).expect("stock");
    assert_eq!((r["via"].as_str(), sent(&f).len()), (Some("input tap"), 1), "{:?}", f.sent);
    let e = call(&mut f, json!({"device": "pixel", "press": "accept", "backend": "native"})).expect_err("no app chosen yet");
    assert!(e.contains("Chrome"), "{e}");
}
