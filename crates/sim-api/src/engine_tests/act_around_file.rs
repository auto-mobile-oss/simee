//! `simee-api-engine`'s `act_around_tests.rs`: what calls through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::observe::{Automation, HELD, Reader, code, coded};
    pub(super) use crate::params::str_param;
    pub(super) use crate::session::Session;
    pub(super) use serde_json::{Map, Value, json};
    pub(super) use sim_api_engine::act_around::*;
    pub(super) use sim_core::act_retry::{self, Clock, TapIo};
    pub(super) use sim_core::act_settle::{self, Options};
    pub(super) use sim_core::alert_policy::{self, Mode, Phase, Policy};
    pub(super) use sim_core::backend::Requested;
    pub(super) use sim_core::frame_stamp::{Stamp, stale_message};
    pub(super) use sim_core::platform::Platform;
    pub(super) use std::time::{Duration, Instant};
}
use of_source::*;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::observe::{Reader, Stream, code, coded};
use serde_json::{Value, json};
use sim_a11y::act::{Act, Acted};
use sim_core::act_retry::Clock;
use sim_core::act_settle;

const PIXEL: Target = Target { platform: Platform::Android, udid: "pixel" };
const IPHONE: Target = Target { platform: Platform::Ios, udid: "00000000-0000-0000-0000-00000000000F" };

const ANDROID: &str = sim_api_engine::SOURCE_______SIM_A11Y_TESTDATA_A11Y_OBSERVE_ANDROID_API36_JSONL;

/// What the fake device shows and was asked, shared by its reader and the gesture.
#[derive(Default)]
pub(crate) struct State {
    pub log: Vec<String>,
    /// The location permission prompt is on top.
    pub alert_up: bool,
    /// The device is an iPhone: its frames say so and its alert is SpringBoard's.
    pub ios: bool,
    /// Rows of the app's list; a gesture that changes the screen adds one.
    pub rows: Vec<String>,
    /// The tree changes on every read (an animation that doesn't end).
    pub drift: bool,
    pub reads: usize,
    pub fail_reads: bool,
    /// The UI reader can't start here: `observe` answers `unsupported`.
    pub no_reader: bool,
    /// A press that the node doesn't accept.
    pub press_refused: bool,
    /// What the screen's content is now: a test changes it to make every frame read before stale.
    pub version: u64,
    /// The content a frame was read at, by its `seq`: what the reader and the stock path both judge it by.
    pub seen: std::collections::HashMap<u64, u64>,
    /// The fake clock, in ms ([`FakeClock`]): reads and sleeps move it, never the real time.
    pub now: u64,
    /// The screen's rows from this time on, instead of `rows` (a screen that changes later on its own).
    pub change: Option<(u64, Vec<String>)>,
    /// The next this many `observe`s cost 15 s (a slow server that then answers at once).
    pub slow_next: usize,
    /// What an `observe` costs, in ms; one that costs more than the answer limit in force fails after it.
    pub read_cost: u64,
    /// The answer limit each `observe` ran under, in ms.
    pub limits: Vec<u64>,
    /// The fake time of each gesture sent.
    pub sent_at: Vec<u64>,
}

/// The test's clock: the state's `now`, moved by sleeping.
pub(crate) struct FakeClock(pub Shared);

impl Clock for FakeClock {
    fn now_ms(&mut self) -> u64 {
        self.0.lock().expect("state").now
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.0.lock().expect("state").now += ms;
    }
}

/// The epoch of the fake's reader frames, and of its stock reads.
const READER: &str = "e";
const STOCK: &str = "stock";

pub(crate) type Shared = Arc<Mutex<State>>;

pub(crate) struct FakeReader(pub Shared);

fn recorded(line: usize) -> Value {
    serde_json::from_str(ANDROID.lines().nth(line).expect("frame")).expect("json")
}

fn node(key: &str, label: &str, children: Vec<Value>) -> Value {
    json!({"key": key, "role": "text", "label": label, "identifier": null, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10},
           "native": {}, "actions": [], "children": children})
}

fn frame_of(st: &State, epoch: &str) -> Value {
    if st.alert_up && !st.ios {
        return recorded(1);
    }
    let rows = match &st.change {
        Some((at, rows)) if st.now >= *at => rows,
        _ => &st.rows,
    };
    let mut kids: Vec<Value> = rows.iter().map(|r| node(r, r, vec![])).collect();
    if st.drift {
        kids.push(node(&format!("drift{}", st.reads), "x", vec![]));
    }
    let platform = if st.ios { "ios" } else { "android" };
    let source = if epoch == STOCK { "uiautomator" } else { "uiautomation" };
    let mut frame = json!({"wire": 1, "frame": "observe", "platform": platform, "epoch": epoch, "seq": st.reads, "device_uptime_ms": 1, "source": source,
           "read_ms": 1, "displays": [], "windows": [{"id": 1, "kind": "app", "app": "com.example", "title": null,
           "bounds": {"x": 0, "y": 0, "width": 720, "height": 1280}, "display": 0, "layer": 0, "active": true, "focused": true, "pip": false,
           "hash": "h", "root": node("root", "", kids)}]});
    if st.alert_up {
        let button = |label: &str| {
            let mut n = node(label, label, vec![]);
            n["role"] = json!("button");
            n
        };
        let prompt = vec![node("t", "Allow “Maps” to use your location?", vec![]), button("Allow While Using App"), button("Don’t Allow")];
        let mut window = frame["windows"][0].clone();
        window["id"] = json!(9);
        window["kind"] = json!("alert");
        window["app"] = json!("com.apple.springboard");
        window["root"] = node("alert", "", prompt);
        if let Some(windows) = frame["windows"].as_array_mut() {
            windows.insert(0, window);
        }
    }
    frame
}

impl Reader for FakeReader {
    fn observe(&mut self, _: &str, _: Automation) -> Result<Value, String> {
        let mut st = self.0.lock().expect("state");
        if st.no_reader {
            return Err(coded(code::UNSUPPORTED, "no reader on this device"));
        }
        st.log.push("observe".into());
        if st.fail_reads {
            return Err(coded(code::NOT_BOOTED, "gone"));
        }
        let limit = sim_android::ui::answer_limit();
        st.limits.push(limit.as_millis() as u64);
        let cost = if st.slow_next > 0 {
            st.slow_next -= 1;
            15_000
        } else {
            st.read_cost
        };
        st.now += cost.min(limit.as_millis() as u64);
        if cost > limit.as_millis() as u64 {
            return Err(format!("the UI server didn't answer `observe` within {}ms", limit.as_millis()));
        }
        st.reads += 1;
        let (reads, version) = (st.reads as u64, st.version);
        st.seen.insert(reads, version);
        Ok(frame_of(&st, READER))
    }
    fn observe_stock(&mut self, _: &str) -> Result<Value, String> {
        let mut st = self.0.lock().expect("state");
        st.log.push("dump".into());
        st.reads += 1;
        let (reads, version) = (st.reads as u64, st.version);
        st.seen.insert(reads, version);
        Ok(frame_of(&st, STOCK))
    }
    fn frame_current(&mut self, _: &str, stamp: &Stamp) -> Result<bool, String> {
        let mut st = self.0.lock().expect("state");
        if st.no_reader {
            return Err(coded(code::UNSUPPORTED, "no reader on this device"));
        }
        st.log.push("frame".into());
        Ok(stamp.epoch == READER && st.seen.get(&stamp.seq) == Some(&st.version))
    }
    fn frame_current_stock(&mut self, _: &str, stamp: &Stamp) -> Result<bool, String> {
        let mut st = self.0.lock().expect("state");
        st.log.push("frame-stock".into());
        Ok(stamp.epoch == STOCK && st.seen.get(&stamp.seq) == Some(&st.version))
    }
    fn is_stock_frame(&self, stamp: &Stamp) -> bool {
        stamp.epoch == STOCK
    }
    fn watch(&mut self, _: &str, _: Automation) -> Result<Box<dyn Stream>, String> {
        Err("no watch".into())
    }
    fn stop(&mut self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn act(&mut self, _: &str, act: &Act) -> Result<Acted, String> {
        self.press("act", act)
    }
    fn act_stock(&mut self, _: &str, act: &Act) -> Result<Acted, String> {
        self.press("tap", act)
    }
}

impl FakeReader {
    fn press(&mut self, via: &str, act: &Act) -> Result<Acted, String> {
        let mut st = self.0.lock().expect("state");
        st.log.push(format!("{via} {} {} {}", act.window, act.key, act.action));
        if st.press_refused {
            return Ok(Acted { accepted: false, offered: Some(true), held: None });
        }
        st.alert_up = false;
        Ok(Acted { accepted: true, offered: Some(true), held: None })
    }
}

/// A session whose Android reader is a fake over `state`.
pub(crate) fn session(state: &Shared) -> Session {
    let mut s = Session::default();
    s.observe.android = Box::new(FakeReader(state.clone()));
    s
}

pub(crate) fn state() -> Shared {
    Arc::new(Mutex::new(State { rows: vec!["a".into()], ..State::default() }))
}

fn log(state: &Shared) -> Vec<String> {
    state.lock().expect("state").log.clone()
}

/// The gestures sent, in order, with the reads left out.
fn gestures(state: &Shared) -> Vec<String> {
    log(state).into_iter().filter(|l| l != "observe" && l != "dump").collect()
}

/// A gesture that changes nothing, or what `effect` does to the screen.
fn gesture(state: &Shared, effect: impl Fn(&mut State) + 'static) -> impl Fn(&mut Session, &Value) -> Result<Value, String> {
    let state = state.clone();
    move |_, p| {
        let mut st = state.lock().expect("state");
        st.log.push(format!("send {}", p.get("x").map_or_else(|| "act".to_owned(), |x| x.to_string())));
        let now = st.now;
        st.sent_at.push(now);
        effect(&mut st);
        Ok(json!({"backend_used": "native"}))
    }
}

fn nothing(_: &mut State) {}

const FAST: &str = r#"{"lead_ms": 0, "poll_ms": 5, "timeout_ms": 400}"#;

fn fast() -> Value {
    serde_json::from_str(FAST).expect("settings")
}

fn go(method: &str, p: Value, state: &Shared, effect: impl Fn(&mut State) + 'static) -> Result<Value, String> {
    let mut s = session(state);
    run(&mut s, PIXEL, method, &p, &gesture(state, effect))
}

#[test]
fn a_call_that_asks_nothing_is_sent_as_it_is_with_no_read() {
    crate::table::register_table();
    let st = state();
    let r = go("tap", json!({"x": 1, "y": 2}), &st, nothing).expect("tap");
    assert_eq!(r, json!({"backend_used": "native"}));
    assert_eq!(log(&st), ["send 1"], "no read before or after");
}

#[test]
fn the_parameters_are_taken_off_the_call_the_gesture_receives() {
    crate::table::register_table();
    let st = state();
    let seen = Arc::new(Mutex::new(Value::Null));
    let seen2 = seen.clone();
    let mut s = session(&st);
    let send = move |_: &mut Session, p: &Value| {
        *seen2.lock().expect("seen") = p.clone();
        Ok(json!({}))
    };
    run(&mut s, PIXEL, "tap", &json!({"x": 1, "y": 2, "wait_settled": fast(), "retry_if_no_change": false, "system_alerts": "off"}), &send)
        .expect("tap");
    assert_eq!(*seen.lock().expect("seen"), json!({"x": 1, "y": 2}));
}

#[test]
fn wait_settled_reads_after_the_gesture_until_two_reads_agree() {
    crate::table::register_table();
    let st = state();
    let r = go("tap", json!({"x": 1, "wait_settled": fast()}), &st, nothing).expect("tap");
    assert_eq!(log(&st), ["send 1", "observe", "observe"]);
    assert_eq!(r["backend_used"], "native");
    assert_eq!(r["settle"]["settled"], true);
    assert_eq!(r["settle"]["polls"], 2);
    assert_eq!(r["settle"]["via"], "reader");
    assert!(r["settle"]["waited_ms"].as_u64().is_some_and(|ms| ms >= 5), "{r}");
}

#[test]
fn wait_settled_true_uses_the_defaults_and_false_waits_for_nothing() {
    crate::table::register_table();
    let st = state();
    let r = go("act", json!({"wait_settled": false}), &st, nothing).expect("act");
    assert!(r.get("settle").is_none());
    assert_eq!(log(&st), ["send act"]);
}

#[test]
fn a_gesture_that_keeps_the_screen_moving_reports_unsettled_after_the_timeout() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").drift = true;
    let r = go("tap", json!({"x": 1, "wait_settled": {"lead_ms": 0, "poll_ms": 5, "timeout_ms": 60}}), &st, nothing)
        .expect("the gesture was sent");
    assert_eq!(r["settle"]["settled"], false);
    assert!(r["settle"]["unsettled_by"].as_array().is_some_and(|a| !a.is_empty()), "{r}");
    // It ends at its own 60 ms, not at a longer default. A loaded runner wakes 20 ms and more late (#4419), so
    // the bound only has to stay well under the shortest default.
    assert!(r["settle"]["waited_ms"].as_u64().is_some_and(|ms| ms < 500), "{r}");
}

#[test]
fn backend_stock_reads_through_uiautomator_and_auto_falls_back_to_it() {
    crate::table::register_table();
    let st = state();
    let r = go("act", json!({"wait_settled": fast(), "backend": "stock"}), &st, nothing).expect("stock");
    assert_eq!(r["settle"]["via"], "uiautomator");
    assert_eq!(log(&st), ["send act", "dump", "dump"]);

    let st = state();
    st.lock().expect("state").no_reader = true;
    let r = go("act", json!({"wait_settled": fast()}), &st, nothing).expect("auto");
    assert_eq!(r["settle"]["via"], "uiautomator", "the reader couldn't start: auto reads the dump");
    let r = go("act", json!({"wait_settled": fast(), "backend": "native"}), &st, nothing).expect("native");
    assert!(r["settle"]["error"].as_str().is_some_and(|e| e.starts_with("unsupported")), "native never falls back: {r}");
    assert_eq!(r["settle"]["settled"], false);
}

#[test]
fn a_read_that_fails_is_a_field_of_the_result_not_a_failure_of_the_gesture() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").fail_reads = true;
    let r = go("tap", json!({"x": 1, "wait_settled": fast()}), &st, nothing).expect("the gesture was sent");
    assert_eq!(r["settle"]["settled"], false);
    assert!(r["settle"]["error"].as_str().is_some_and(|e| e.contains("not_booted")), "{r}");
    assert_eq!(gestures(&st), ["send 1"]);
}

#[test]
fn a_gesture_that_fails_is_its_error_and_nothing_waits() {
    crate::table::register_table();
    let st = state();
    let mut s = session(&st);
    let send = |_: &mut Session, _: &Value| Err::<Value, String>("tap refused".into());
    let e = run(&mut s, PIXEL, "tap", &json!({"x": 1, "wait_settled": fast()}), &send).expect_err("refused");
    assert_eq!(e, "tap refused");
    assert!(log(&st).is_empty(), "no read after a gesture that wasn't sent");
}

#[test]
fn a_bad_setting_is_refused_before_anything_is_sent() {
    crate::table::register_table();
    for bad in [
        json!({"wait_settled": "yes"}),
        json!({"wait_settled": {"poll_ms": 0}}),
        json!({"retry_if_no_change": "sure"}),
        json!({"system_alerts": "always"}),
        json!({"system_alerts": 3}),
    ] {
        let st = state();
        let mut p = json!({"x": 1});
        p.as_object_mut().expect("object").extend(bad.as_object().expect("object").clone());
        assert!(go("tap", p, &st, nothing).is_err(), "{bad}");
        assert!(log(&st).is_empty(), "{bad}: {:?}", log(&st));
    }
}

#[test]
fn a_tap_that_changed_nothing_is_tapped_once_more() {
    crate::table::register_table();
    let st = state();
    let r = go("tap", json!({"x": 1, "retry_if_no_change": true}), &st, nothing).expect("tap");
    assert_eq!(gestures(&st), ["send 1", "send 1"]);
    assert_eq!(r["retry"], json!({"judged": "unchanged", "retried": true}));
}

#[test]
fn a_tap_that_changed_the_screen_is_not_retried() {
    crate::table::register_table();
    let st = state();
    let r = go("tap", json!({"x": 1, "retry_if_no_change": true}), &st, |st| st.rows.push("next".into())).expect("tap");
    assert_eq!(gestures(&st), ["send 1"]);
    assert_eq!(r["retry"], json!({"judged": "changed", "retried": false}));
}

#[test]
fn a_retry_with_an_unreadable_tree_is_never_sent() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").fail_reads = true;
    let r = go("tap", json!({"x": 1, "retry_if_no_change": true}), &st, nothing).expect("tap");
    assert_eq!(gestures(&st), ["send 1"]);
    assert_eq!((&r["retry"]["judged"], &r["retry"]["retried"]), (&json!("unavailable"), &json!(false)));
    assert!(r["retry"]["error"].as_str().is_some_and(|e| e.contains("not_booted")), "{r}");
}

#[test]
fn a_retry_with_a_wait_settles_after_the_second_tap_too() {
    crate::table::register_table();
    let st = state();
    let r = go("tap", json!({"x": 1, "retry_if_no_change": true, "wait_settled": fast()}), &st, nothing).expect("tap");
    assert_eq!(r["retry"]["retried"], true);
    assert_eq!(r["settle"]["settled"], true);
    let l = log(&st);
    let second = l.iter().rposition(|x| x == "send 1").expect("second tap");
    assert!(l[second..].iter().filter(|x| *x == "observe").count() >= 2, "{l:?}");
    // The wait counts the 300 ms before the judgment and the 100 ms before the retry.
    assert!(r["settle"]["waited_ms"].as_u64().is_some_and(|ms| ms >= 400), "{r}");
}

#[test]
fn only_a_tap_is_retried() {
    for (method, why) in [("act", "never sent twice"), ("swipe", "swipe")] {
        let st = state();
        let e = go(method, json!({"retry_if_no_change": true}), &st, nothing).expect_err("refused");
        assert!(e.contains("retry_if_no_change") && e.contains(why), "{e}");
        assert!(log(&st).is_empty());
    }
}

// ---- The system alert policy -------------------------------------------------------------------

#[test]
fn an_alert_before_the_gesture_is_answered_so_the_gesture_reaches_the_app() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").alert_up = true;
    let r = go("tap", json!({"x": 1, "system_alerts": "allow"}), &st, nothing).expect("tap");
    let g = gestures(&st);
    assert_eq!(g, ["act 27 ffffffff00000017 click", "send 1"], "the press (While using the app) came first");
    assert_eq!(r["system_alerts"]["mode"], "allow");
    assert_eq!(r["system_alerts"]["before"]["answered"][0]["button"], "While using the app");
    assert_eq!(r["system_alerts"]["after"]["answered"], json!([]));
}

#[test]
fn an_alert_the_gesture_raised_is_answered_after_the_wait() {
    crate::table::register_table();
    let st = state();
    let r = go("tap", json!({"x": 1, "system_alerts": "deny", "wait_settled": fast()}), &st, |st| st.alert_up = true).expect("tap");
    assert_eq!(gestures(&st), ["send 1", "act 27 ffffffff0000001b click"], "Don't allow");
    assert_eq!(r["system_alerts"]["after"]["answered"][0]["button"], "Don’t allow");
    assert_eq!(r["settle"]["settled"], true, "the screen after the answer settled");
    // The wait settled on the screen after the press: the app, not the dialog.
    let reads_after_press = log(&st).iter().skip_while(|l| !l.starts_with("act ")).filter(|l| *l == "observe").count();
    assert!(reads_after_press >= 2, "{:?}", log(&st));
}

#[test]
fn report_mode_leaves_the_alert_and_says_so() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").alert_up = true;
    let r = go("act", json!({"system_alerts": "report"}), &st, nothing).expect("act");
    assert_eq!(gestures(&st), ["send act"]);
    let warning = r["system_alerts"]["before"]["warnings"][0].as_str().expect("warning");
    assert!(warning.contains("report policy left it for you to answer"), "{warning}");
}

#[test]
fn a_press_the_node_refuses_is_a_warning_and_the_gesture_still_runs() {
    crate::table::register_table();
    let st = state();
    {
        let mut s = st.lock().expect("state");
        s.alert_up = true;
        s.press_refused = true;
    }
    let r = go("tap", json!({"x": 1, "system_alerts": "allow"}), &st, nothing).expect("tap");
    assert!(gestures(&st).contains(&"send 1".to_owned()));
    let w = r["system_alerts"]["before"]["warnings"][0].as_str().expect("warning");
    assert!(w.contains("failed to answer") && w.contains("didn't accept"), "{w}");
}

#[test]
fn the_press_goes_by_the_path_that_read_the_alert() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").alert_up = true;
    go("tap", json!({"x": 1, "system_alerts": "allow", "backend": "stock"}), &st, nothing).expect("tap");
    assert_eq!(gestures(&st)[0], "tap 27 ffffffff00000017 click", "stock: input tap at the node");
    assert!(log(&st).iter().any(|l| l == "dump") && !log(&st).iter().any(|l| l == "observe"));
}

#[test]
fn no_alert_showing_is_a_quiet_report_with_one_read_each_side() {
    crate::table::register_table();
    let st = state();
    let r = go("swipe", json!({"x1": 1, "system_alerts": "allow"}), &st, nothing).expect("swipe");
    assert_eq!(r["system_alerts"]["before"], json!({"answered": [], "warnings": [], "reads": 1}));
    assert_eq!(r["system_alerts"]["after"], json!({"answered": [], "warnings": [], "reads": 1}));
}

#[test]
fn a_devices_policy_applies_without_the_parameter_and_a_call_overrides_it() {
    crate::table::register_table();
    let udid = "act-around-policy-device";
    crate::system_alert_policy::call(udid, &json!({"mode": "deny", "match": [{"text_contains": "location", "button": "Only this time"}]}))
        .expect("set");
    let st = state();
    st.lock().expect("state").alert_up = true;
    let mut s = session(&st);
    let r = run(&mut s, Target { platform: Platform::Android, udid }, "tap", &json!({"x": 1}), &gesture(&st, nothing)).expect("tap");
    assert_eq!(r["system_alerts"]["mode"], "deny");
    assert_eq!(gestures(&st)[0], "act 27 ffffffff00000018 click", "the match entry (Only this time) beats the deny mode");

    // `off` for one call: no read, no press.
    let st = state();
    st.lock().expect("state").alert_up = true;
    let mut s = session(&st);
    let r =
        run(&mut s, Target { platform: Platform::Android, udid }, "tap", &json!({"x": 1, "system_alerts": "off"}), &gesture(&st, nothing))
            .expect("tap");
    assert!(r.get("system_alerts").is_none());
    assert_eq!(log(&st), ["send 1"]);

    // A mode on the call keeps the device's match entries.
    let st = state();
    st.lock().expect("state").alert_up = true;
    let mut s = session(&st);
    run(&mut s, Target { platform: Platform::Android, udid }, "tap", &json!({"x": 1, "system_alerts": "allow"}), &gesture(&st, nothing))
        .expect("tap");
    assert_eq!(gestures(&st)[0], "act 27 ffffffff00000018 click");
    crate::system_alert_policy::call(udid, &json!({"mode": "off"})).expect("clear");
}

/// #5480: a `leave` entry is said in the result, and nothing is pressed.
#[test]
fn a_leave_entry_leaves_the_prompt_and_the_gesture_runs() {
    crate::table::register_table();
    let udid = "act-around-leave-device";
    crate::system_alert_policy::call(udid, &json!({"mode": "allow", "match": [{"text_contains": "location", "leave": true}]}))
        .expect("set");
    let st = state();
    st.lock().expect("state").alert_up = true;
    let mut s = session(&st);
    let r = run(&mut s, Target { platform: Platform::Android, udid }, "tap", &json!({"x": 1}), &gesture(&st, nothing)).expect("tap");
    assert_eq!(gestures(&st), ["send 1"], "no press");
    let before = &r["system_alerts"]["before"];
    assert_eq!(
        (&before["left"], &before["answered"], &before["warnings"], &before["reads"]),
        (&json!(true), &json!([]), &json!([]), &json!(1))
    );
    crate::system_alert_policy::call(udid, &json!({"mode": "off"})).expect("clear");
}

// ---- Which calls are wrapped ---------------------------------------------------------------------

#[test]
fn only_input_on_the_main_display_is_wrapped() {
    assert!(wanted("tap", &json!({"wait_settled": true})));
    assert!(wanted("act", &json!({"system_alerts": "allow"})));
    assert!(wanted("swipe", &json!({"system_alerts": "report"})));
    for method in ["type", "key", "button", "drag_and_drop", "drag_path", "pinch", "multi_touch"] {
        assert!(wanted(method, &json!({"system_alerts": "allow"})), "{method}");
        assert!(!wanted(method, &json!({"system_alerts": "allow", "display": "outer"})), "{method}");
    }
    assert!(!wanted("scroll", &json!({"system_alerts": "allow"})));
    assert!(!wanted("tap", &json!({"wait_settled": true, "display": "car"})), "another display's tree is not the one that moved");
    assert!(wanted("tap", &json!({"wait_settled": true, "display": "main"})));
}

/// The gate knows no method by name (#4785): a drag on Android, whose own answer is null, answers the
/// alert that is up before it, and a button on iOS reports it.
#[test]
fn a_drag_and_a_button_see_alerts_too() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").alert_up = true;
    let mut s = session(&st);
    let r = run(&mut s, PIXEL, "drag_path", &json!({"system_alerts": "allow"}), &|_, _| Ok(Value::Null)).expect("drag");
    assert_eq!(r["system_alerts"]["before"]["answered"][0]["button"], "While using the app", "{r}");
    let st = iphone();
    st.lock().expect("state").alert_up = true;
    let r = on_iphone("button", json!({"system_alerts": "report"}), &st, nothing).expect("button");
    let left = r["system_alerts"]["before"]["warnings"][0].as_str().expect("the alert is reported");
    assert!(left.contains("Allow While Using App"), "{left}");
}

// ---- iOS (#4560) ------------------------------------------------------------------------------------

fn iphone() -> Shared {
    Arc::new(Mutex::new(State { rows: vec!["a".into()], ios: true, ..State::default() }))
}

fn on_iphone(method: &str, p: Value, state: &Shared, effect: impl Fn(&mut State) + 'static) -> Result<Value, String> {
    let mut s = Session::default();
    s.observe.ios = Box::new(FakeReader(state.clone()));
    run(&mut s, IPHONE, method, &p, &gesture(state, effect))
}

#[test]
fn ios_waits_for_a_settled_tree_after_the_gesture() {
    crate::table::register_table();
    for method in ["tap", "act"] {
        let st = iphone();
        let r = on_iphone(method, json!({"wait_settled": fast()}), &st, |st| st.rows.push("b".into())).expect("sent");
        assert_eq!(log(&st), ["send act", "observe", "observe"], "{method}");
        assert_eq!((&r["settle"]["settled"], &r["settle"]["via"]), (&json!(true), &json!("reader")), "{r}");
    }
    let st = iphone();
    st.lock().expect("state").drift = true;
    let r = on_iphone("tap", json!({"wait_settled": fast()}), &st, nothing).expect("sent");
    assert_eq!(r["settle"]["settled"], false, "{r}");
    let st = iphone();
    st.lock().expect("state").fail_reads = true;
    let r = on_iphone("tap", json!({"wait_settled": fast()}), &st, nothing).expect("a gesture that was sent isn't failed by a read");
    assert!(r["settle"]["error"].is_string(), "{r}");
}

/// AutoMobile's `IosTapStrategy` never repeats a tap: the parameter is taken, nothing is read for it
/// and the result says so.
#[test]
fn ios_never_repeats_a_tap_and_says_so() {
    crate::table::register_table();
    let st = iphone();
    let r = on_iphone("tap", json!({"x": 1, "retry_if_no_change": true}), &st, nothing).expect("tap");
    assert_eq!(log(&st), ["send 1"]);
    assert_eq!((&r["retry"]["judged"], &r["retry"]["retried"]), (&json!("skipped"), &json!(false)), "{r}");
    let r = on_iphone("tap", json!({"x": 1, "retry_if_no_change": true, "wait_settled": fast()}), &st, nothing).expect("tap");
    assert!(r["retry"]["judged"] == "skipped" && r["settle"]["settled"] == true, "{r}");
    assert!(on_iphone("act", json!({"retry_if_no_change": true}), &st, nothing).is_err(), "still a tap's parameter");
}

#[test]
fn ios_reads_its_alerts_before_and_after_the_gesture() {
    crate::table::register_table();
    let st = iphone();
    let r = on_iphone("swipe", json!({"x": 1, "system_alerts": "report"}), &st, |st| st.alert_up = true).expect("swipe");
    assert_eq!(log(&st), ["observe", "send 1", "observe"]);
    assert_eq!(r["system_alerts"]["before"]["warnings"], json!([]));
    let left = r["system_alerts"]["after"]["warnings"][0].as_str().expect("the alert is reported");
    assert!(left.contains("location") && left.contains("Allow While Using App") && left.contains("report policy"), "{left}");
}

/// `simctl` reads no tree: the gesture refuses `stock` itself, and no alert is read or pressed first.
#[test]
fn ios_leaves_a_stock_call_to_the_gestures_own_refusal() {
    crate::table::register_table();
    let st = iphone();
    st.lock().expect("state").alert_up = true;
    on_iphone("act", json!({"backend": "stock", "wait_settled": true, "system_alerts": "allow"}), &st, nothing).expect("the fake takes it");
    assert_eq!(log(&st), ["send act"]);
}

// ---- The frame a gesture names (#4470) ----------------------------------------------------------------

/// The stamp of one read through `read`, as a call's `frame` names it.
fn stamped(st: &Shared, read: impl Fn(&mut Session) -> Result<Value, String>) -> Value {
    let frame = read(&mut session(st)).expect("a read");
    json!({"epoch": frame["epoch"], "seq": frame["seq"]})
}

fn by_reader(s: &mut Session) -> Result<Value, String> {
    s.observe.android.observe("pixel", Automation::Off)
}

fn by_stock(s: &mut Session) -> Result<Value, String> {
    s.observe.android.observe_stock("pixel")
}

const STALE: &str = "stale: Stale frame context for input/tap; observe a fresh frame before retrying";

#[test]
fn a_tap_that_names_the_frame_it_came_from_is_sent_while_the_screen_is_still_that_frame() {
    crate::table::register_table();
    let st = state();
    let frame = stamped(&st, by_reader);
    st.lock().expect("state").log.clear();
    let r = go("tap", json!({"x": 1, "y": 2, "frame": frame}), &st, nothing).expect("tap");
    assert_eq!(log(&st), ["frame", "send 1"], "asked once, right before the gesture");
    assert_eq!(r["frame"], json!({"epoch": "e", "seq": 1, "current": true, "via": "reader"}));
    assert_eq!(r["backend_used"], "native", "the gesture's own answer is kept");
}

#[test]
fn a_tap_whose_frame_is_stale_is_refused_with_autos_error_and_nothing_is_sent() {
    crate::table::register_table();
    let st = state();
    let frame = stamped(&st, by_reader);
    st.lock().expect("state").version += 1;
    st.lock().expect("state").log.clear();
    let e = go("tap", json!({"x": 1, "y": 2, "frame": frame}), &st, nothing).expect_err("stale");
    assert_eq!(e, STALE);
    assert_eq!(log(&st), ["frame"], "the gesture never went out");
    // Another reader instance is as stale as a changed screen.
    let e = go("tap", json!({"x": 1, "frame": {"epoch": "older", "seq": 1}}), &st, nothing).expect_err("another epoch");
    assert_eq!(e, STALE);
}

#[test]
fn a_swipe_names_its_frame_too_and_says_swipe() {
    crate::table::register_table();
    let st = state();
    let frame = stamped(&st, by_reader);
    let swipe = |frame: &Value| json!({"x1": 1, "y1": 2, "x2": 3, "y2": 4, "frame": frame});
    assert_eq!(go("swipe", swipe(&frame), &st, nothing).expect("swipe")["frame"]["current"], true);
    st.lock().expect("state").version += 1;
    let e = go("swipe", swipe(&frame), &st, nothing).expect_err("stale");
    assert_eq!(e, "stale: Stale frame context for input/swipe; observe a fresh frame before retrying");
}

/// The method both ways: each path judges a frame of its own reads the same, and says which path it was.
#[test]
fn native_and_stock_agree_on_a_frame_still_current_and_on_one_that_is_not() {
    crate::table::register_table();
    for (backend, read, via, asked) in [
        ("native", by_reader as fn(&mut Session) -> Result<Value, String>, "reader", "frame"),
        ("stock", by_stock, "uiautomator", "frame-stock"),
        ("auto", by_reader, "reader", "frame"),
        ("auto", by_stock, "uiautomator", "frame-stock"),
    ] {
        let st = state();
        let frame = stamped(&st, read);
        st.lock().expect("state").log.clear();
        let r = go("tap", json!({"x": 1, "frame": frame, "backend": backend}), &st, nothing).expect("current");
        assert_eq!((r["frame"]["current"].clone(), r["frame"]["via"].clone()), (json!(true), json!(via)), "{backend} {via}");
        assert_eq!(log(&st), [asked, "send 1"], "{backend} {via}");
        // The screen changes: the same frame is stale to the same path, with the same refusal.
        st.lock().expect("state").version += 1;
        st.lock().expect("state").log.clear();
        let e = go("tap", json!({"x": 1, "frame": frame, "backend": backend}), &st, nothing).expect_err("stale");
        assert_eq!(e, STALE, "{backend} {via}");
        assert_eq!(log(&st), [asked], "{backend} {via}");
    }
}

#[test]
fn a_path_cannot_vouch_for_a_frame_the_other_read() {
    crate::table::register_table();
    let st = state();
    let reader_frame = stamped(&st, by_reader);
    let stock_frame = stamped(&st, by_stock);
    assert_eq!(go("tap", json!({"x": 1, "frame": reader_frame, "backend": "stock"}), &st, nothing), Err(STALE.into()));
    assert_eq!(go("tap", json!({"x": 1, "frame": stock_frame, "backend": "native"}), &st, nothing), Err(STALE.into()));
}

#[test]
fn a_reader_that_cannot_start_leaves_a_gesture_unvouched_for_and_unsent() {
    crate::table::register_table();
    let st = state();
    let frame = stamped(&st, by_reader);
    st.lock().expect("state").no_reader = true;
    let e = go("tap", json!({"x": 1, "frame": frame}), &st, nothing).expect_err("unvouched");
    assert!(e.starts_with("unsupported: "), "{e}");
    assert!(gestures(&st).is_empty(), "{:?}", log(&st));
}

#[test]
fn a_frame_is_checked_after_the_alert_policy_and_beside_the_wait() {
    crate::table::register_table();
    let st = state();
    let frame = stamped(&st, by_reader);
    st.lock().expect("state").log.clear();
    let r = go("tap", json!({"x": 1, "frame": frame, "wait_settled": fast()}), &st, nothing).expect("tap");
    let log = log(&st);
    assert_eq!(log[..2], ["frame", "send 1"], "{log:?}");
    assert!(log[2..].iter().all(|l| l == "observe"), "the wait reads after the gesture: {log:?}");
    assert_eq!((r["frame"]["current"].clone(), r["settle"]["settled"].clone()), (json!(true), json!(true)));
    // A stale frame stops the call before the wait has anything to wait for.
    st.lock().expect("state").version += 1;
    st.lock().expect("state").log.clear();
    assert_eq!(go("tap", json!({"x": 1, "frame": frame, "wait_settled": fast()}), &st, nothing), Err(STALE.into()));
    assert_eq!(gestures(&st), ["frame"].map(String::from));
}

#[test]
fn a_frame_names_a_tap_or_a_swipe_and_a_malformed_one_is_refused_before_anything_is_sent() {
    crate::table::register_table();
    let st = state();
    let e = go("act", json!({"frame": {"epoch": "e", "seq": 1}}), &st, nothing).expect_err("act");
    assert!(e.contains("`frame` is for `tap` and `swipe`"), "{e}");
    for bad in [json!({"epoch": "e"}), json!(3), json!("e"), json!({"epoch": "e", "seq": 1, "extra": 1})] {
        let e = go("tap", json!({"x": 1, "frame": bad}), &st, nothing).expect_err("malformed");
        assert!(e.starts_with("`frame` is {epoch, seq}"), "{bad}: {e}");
    }
    assert!(log(&st).is_empty(), "{:?}", log(&st));
    // AutoMobile's token shape is taken too.
    let frame = stamped(&st, by_reader);
    let token = format!("{}:{}", frame["epoch"].as_str().expect("epoch"), frame["seq"]);
    assert!(go("tap", json!({"x": 1, "frame": token}), &st, nothing).is_ok());
}

#[test]
fn a_frame_is_checked_on_any_display_and_never_on_ios() {
    crate::table::register_table();
    let st = state();
    let frame = stamped(&st, by_reader);
    assert!(wanted("tap", &json!({"x": 1, "frame": frame, "display": "car"})), "the reader's count is the device's");
    assert!(!wanted("tap", &json!({"x": 1, "display": "car"})));
    st.lock().expect("state").version += 1;
    st.lock().expect("state").log.clear();
    let e = go("tap", json!({"x": 1, "frame": frame, "display": "car", "wait_settled": true}), &st, nothing).expect_err("stale");
    assert_eq!(e, STALE);
    assert!(!log(&st).iter().any(|l| l == "observe"), "the main display's wait is left out: {:?}", log(&st));
    let ios = iphone();
    let e = on_iphone("tap", json!({"x": 1, "frame": frame}), &ios, nothing).expect_err("iOS");
    assert!(log(&ios).is_empty(), "nothing is sent");
    assert!(e.contains("`frame` is Android's") && e.contains("iOS"), "{e}");
}

// ---- What the wait costs ---------------------------------------------------------------------------

/// The default wait's cost on a screen that is already still, on the fake device: the lead pause,
/// one poll and the reads. Run with `--nocapture` for the numbers `docs/benchmarks.md` quotes.
#[test]
fn default_wait_cost() {
    crate::table::register_table();
    let mut costs = Vec::new();
    // What the same two sleeps (200 ms lead, 150 ms poll) take on this machine right now: a loaded runner
    // sleeps well past its time (#4592), so the bound follows it, and an extra poll still shows.
    let mut slept = std::time::Duration::ZERO;
    for _ in 0..5 {
        let started = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(200));
        std::thread::sleep(std::time::Duration::from_millis(150));
        slept = slept.max(started.elapsed());
        let st = state();
        let started = Instant::now();
        go("act", json!({}), &st, nothing).expect("act");
        let plain = started.elapsed();
        let st = state();
        let started = Instant::now();
        let r = go("act", json!({"wait_settled": true}), &st, nothing).expect("act");
        let waited = started.elapsed();
        assert_eq!(r["settle"]["settled"], true);
        costs.push((plain, waited));
    }
    // A runner that stalls the plain call makes it the longer one (#6031): that sample counts as no cost.
    costs.sort_by_key(|(plain, waited)| waited.saturating_sub(*plain));
    let (plain, waited) = costs[costs.len() / 2];
    let cost = waited.saturating_sub(plain);
    println!("act: {plain:?} without, {waited:?} with wait_settled (median of 5, fake reader)");
    // Lead 200 ms + one 150 ms poll; the fake's reads are instant.
    assert!(cost >= std::time::Duration::from_millis(340), "{plain:?} {waited:?}");
    assert!(
        cost < slept.max(std::time::Duration::from_millis(350)) + std::time::Duration::from_millis(100),
        "{plain:?} {waited:?} (the sleeps alone took {slept:?})"
    );
}

/// A cancel that arrives while the frame check reads the device (it is the last read before the
/// gesture) still stops the tap: the cancel check comes after it.
#[test]
fn a_cancel_during_the_frame_check_sends_no_tap() {
    crate::table::register_table();
    let st = state();
    let frame = stamped(&st, by_reader);
    st.lock().expect("state").log.clear();
    let seen = st.clone();
    // Canceled from the moment the frame check has asked the device.
    let bound = sim_android::ui::StartBound {
        deadline: Instant::now() + std::time::Duration::from_secs(600),
        canceled: Box::new(move || seen.lock().expect("state").log.iter().any(|l| l == "frame")),
    };
    let e = sim_android::ui::with_start_bound(bound, || go("tap", json!({"x": 1, "frame": frame, "system_alerts": "allow"}), &st, nothing))
        .expect_err("canceled");
    assert!(e.starts_with(sim_android::ui::NOT_SENT), "{e}");
    assert!(gestures(&st).iter().all(|g| !g.starts_with("send")), "no tap went out: {:?}", log(&st));
}

/// A cancel that comes while the alert check before a tap reads (that read gives way and goes on)
/// stops the tap: nothing is sent, and the error says so for a caller to read (`NOT_SENT`).
#[test]
fn a_cancel_during_the_reads_before_a_tap_sends_no_tap() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").alert_up = true;
    let bound = sim_android::ui::StartBound { deadline: Instant::now() + std::time::Duration::from_secs(600), canceled: Box::new(|| true) };
    let e = sim_android::ui::with_start_bound(bound, || go("tap", json!({"x": 1, "system_alerts": "allow"}), &st, nothing))
        .expect_err("canceled");
    assert!(e.starts_with(sim_android::ui::NOT_SENT), "{e}");
    // The alert check answered the prompt before the cancel was seen: the error says the screen changed.
    assert!(e.contains("the alert check had already pressed"), "{e}");
    assert!(gestures(&st).iter().all(|g| !g.starts_with("send")), "no tap went out: {:?}", log(&st));
    // The same call with no bound taps.
    go("tap", json!({"x": 1, "system_alerts": "allow"}), &st, nothing).expect("tap");
    assert!(gestures(&st).iter().any(|g| g == "send 1"));
}

/// The retry tap isn't sent after a cancel either; the first tap's answer stands.
#[test]
fn a_cancel_after_the_first_tap_skips_the_retry() {
    crate::table::register_table();
    let st = state();
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = flag.clone();
    let bound = sim_android::ui::StartBound {
        deadline: Instant::now() + std::time::Duration::from_secs(600),
        canceled: Box::new(move || seen.load(std::sync::atomic::Ordering::SeqCst)),
    };
    let r = sim_android::ui::with_start_bound(bound, || {
        let mut s = session(&st);
        let state = st.clone();
        let tap = move |_: &mut Session, p: &Value| -> Result<Value, String> {
            state.lock().expect("state").log.push(format!("send {}", p["x"]));
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(json!({"backend_used": "native"}))
        };
        run(&mut s, PIXEL, "tap", &json!({"x": 1, "retry_if_no_change": true}), &tap)
    })
    .expect("the first tap's answer");
    assert_eq!(gestures(&st), ["send 1"], "no second tap");
    assert_eq!(r["retry"]["retried"], false, "nothing was sent again");
    assert!(r["retry"]["error"].as_str().is_some_and(|e| e.contains("canceled") && e.contains("the tap was sent")), "{r}");
}

// ---- retry_if_no_change as AutoMobile's retryIfNoChange (#4639), on a clock the test moves ---------------

/// A tap with the retry, with and without `wait_settled` (the embedded gate, as `plan_run` asks it),
/// on a fake device whose screen `effect` changes by the time it says.
fn tapped(wait: bool, state: &Shared, effect: impl Fn(&mut State) + 'static) -> Result<Value, String> {
    let mut p = json!({"x": 1, "retry_if_no_change": true});
    if wait {
        p["wait_settled"] = act_settle::Options::embedded_settings(None).expect("settings").expect("on");
    }
    let mut s = session(state);
    run_on(&mut FakeClock(state.clone()), &mut s, PIXEL, "tap", &p, &gesture(state, effect))
}

/// The row "next" shows `ms` after the gesture (once: a second gesture doesn't move it).
fn changes_after(ms: u64) -> impl Fn(&mut State) + 'static {
    move |st| {
        if st.change.is_none() {
            st.change = Some((st.now + ms, vec!["a".into(), "next".into()]));
        }
    }
}

fn clock_now(state: &Shared) -> u64 {
    state.lock().expect("state").now
}

fn sent_at(state: &Shared) -> Vec<u64> {
    state.lock().expect("state").sent_at.clone()
}

#[test]
fn a_screen_that_changes_at_200_ms_is_not_retried_and_the_wait_adds_one_poll() {
    crate::table::register_table();
    for (wait, added) in [(false, 300), (true, 450)] {
        let st = state();
        let r = tapped(wait, &st, changes_after(200)).expect("tap");
        assert_eq!(r["retry"], json!({"judged": "changed", "retried": false}), "wait {wait}");
        assert_eq!(sent_at(&st), [0]);
        assert_eq!(clock_now(&st), added, "wait {wait}");
        // The tree is read before the tap, as a plain tap's retry always did.
        assert_eq!(&log(&st)[..2], ["observe", "send 1"]);
        assert_eq!(r.get("settle").is_some(), wait);
    }
}

/// AutoMobile judges one read 300 ms after the tap: a screen that changes at 400 ms is "unchanged"
/// there, with `wait_settled` too (simee used to judge the tree the wait ended on).
#[test]
fn a_screen_that_changes_at_400_ms_is_tapped_again_100_ms_after_the_read_at_300() {
    crate::table::register_table();
    for (wait, added) in [(false, 400), (true, 400 + 200 + 150)] {
        let st = state();
        let r = tapped(wait, &st, changes_after(400)).expect("tap");
        assert_eq!(r["retry"], json!({"judged": "unchanged", "retried": true}), "wait {wait}");
        assert_eq!(sent_at(&st), [0, 400], "wait {wait}");
        assert_eq!(clock_now(&st), added, "wait {wait}");
        if wait {
            // The wait ran after the second tap, on the screen that changed meanwhile.
            assert_eq!(r["settle"]["settled"], true, "{r}");
        }
    }
}

#[test]
fn a_screen_that_never_changes_is_tapped_once_more_and_no_more() {
    crate::table::register_table();
    for wait in [false, true] {
        let st = state();
        let r = tapped(wait, &st, nothing).expect("tap");
        assert_eq!(r["retry"], json!({"judged": "unchanged", "retried": true}));
        assert_eq!(sent_at(&st), [0, 400]);
    }
}

/// The judging read gets AutoMobile's 1500 ms; the wait's reads and the pre-tap read get the reader's own.
#[test]
fn a_judging_read_that_runs_out_is_no_retry_never_a_failed_tap() {
    crate::table::register_table();
    for wait in [false, true] {
        let st = state();
        let r = tapped(wait, &st, |st| st.read_cost = 15_000).expect("the tap was sent: the call doesn't fail");
        assert_eq!((&r["retry"]["judged"], &r["retry"]["retried"]), (&json!("unavailable"), &json!(false)), "wait {wait}");
        // The cut read stays in the answer, whether or not a wait was asked for.
        assert!(r["retry"]["error"].as_str().is_some_and(|e| e.contains("wasn't judged")), "{r}");
        assert_eq!(sent_at(&st), [0], "not tapped again: it is unclear whether the screen changed");
        assert_eq!(clock_now(&st), 300 + 1500, "the read costs its limit, not the 15 s");
        let limits = st.lock().expect("state").limits.clone();
        assert_eq!(limits, [15_000, 1500], "the read before the tap and the judging read, and no read after it");
        assert_eq!(r.get("settle").is_some(), wait);
        if wait {
            assert!(r["settle"]["error"].as_str().is_some_and(|e| e.contains("within 1500ms")), "{r}");
        }
    }
}

/// A target that is gone has changed the tree: the retry is for an unchanged tree only, so nothing is
/// sent to the place it was.
#[test]
fn a_target_that_is_gone_is_not_tapped_again() {
    crate::table::register_table();
    for wait in [false, true] {
        let st = state();
        let r = tapped(wait, &st, |st| st.change = Some((st.now + 100, vec![]))).expect("tap");
        assert_eq!(r["retry"], json!({"judged": "changed", "retried": false}), "wait {wait}");
        assert_eq!(gestures(&st), ["send 1"]);
    }
}

#[test]
fn a_cancel_before_the_retry_sends_nothing_more_and_says_a_tap_was_sent() {
    crate::table::register_table();
    for wait in [false, true] {
        let st = state();
        let seen = st.clone();
        let bound = sim_android::ui::StartBound {
            deadline: Instant::now() + std::time::Duration::from_secs(600),
            canceled: Box::new(move || seen.lock().expect("state").now >= 350),
        };
        let r = sim_android::ui::with_start_bound(bound, || tapped(wait, &st, nothing)).expect("the first tap's answer");
        assert_eq!(gestures(&st), ["send 1"], "wait {wait}");
        assert_eq!(r["retry"]["judged"], "unchanged");
        assert_eq!(r["retry"]["retried"], false);
        assert!(r["retry"]["error"].as_str().is_some_and(|e| e.contains("canceled") && e.contains("the tap was sent")), "{r}");
        assert!(r.get("settle").is_none(), "a canceled call reads no more");
    }
}

/// Without the parameter, nothing about a tap changed: no read, no wait, the call as it came.
#[test]
fn a_tap_without_the_parameter_sends_and_reads_exactly_what_it_did() {
    crate::table::register_table();
    let st = state();
    let mut s = session(&st);
    let r = run_on(&mut FakeClock(st.clone()), &mut s, PIXEL, "tap", &json!({"x": 1, "y": 2}), &gesture(&st, nothing)).expect("tap");
    assert_eq!(r, json!({"backend_used": "native"}));
    assert_eq!(log(&st), ["send 1"]);
    assert_eq!(clock_now(&st), 0, "no time added");
    // With `wait_settled` alone: the wait's own lead, one poll and its reads, and no retry field.
    let st = state();
    let mut s = session(&st);
    let p = json!({"x": 1, "wait_settled": act_settle::Options::embedded_settings(None).expect("settings").expect("on")});
    let r = run_on(&mut FakeClock(st.clone()), &mut s, PIXEL, "tap", &p, &gesture(&st, nothing)).expect("tap");
    assert!(r.get("retry").is_none());
    assert_eq!((log(&st), clock_now(&st)), (vec!["send 1".to_owned(), "observe".into(), "observe".into()], 350));
}

/// #4559: an `act` whose reader held the answer is followed by reads at once, with what is left of
/// the time; the hold is part of `waited_ms` and said in `settle.reader`. One the reader didn't hold
/// (`uiautomator`, an action not accepted) still pauses for the lead.
#[test]
fn a_held_act_needs_no_lead_of_its_own() {
    crate::table::register_table();
    for (held, first_read, waited) in [(Some(80), 0, 80 + 150), (None, 200, 200 + 150)] {
        let st = state();
        let (state2, asked) = (st.clone(), Arc::new(Mutex::new(Value::Null)));
        let asked2 = asked.clone();
        let send = move |_: &mut Session, p: &Value| {
            *asked2.lock().expect("asked") = p.clone();
            state2.lock().expect("state").log.push("send".into());
            Ok(match held {
                Some(ms) => json!({"accepted": true, HELD: {"ms": ms, "changed": true, "quiet": true}}),
                None => json!({"accepted": true}),
            })
        };
        let mut s = session(&st);
        let p = json!({"window": 1, "key": "a", "action": "click", "wait_settled": true});
        let r = run_on(&mut FakeClock(st.clone()), &mut s, PIXEL, "act", &p, &send).expect("act");
        assert_eq!(asked.lock().expect("asked")["wait_settled"], true, "the reader is asked to hold");
        assert!(r.get(HELD).is_none(), "{r}");
        assert_eq!((&r["settle"]["settled"], &r["settle"]["waited_ms"]), (&json!(true), &json!(waited)), "{r}");
        assert_eq!(r["settle"].get("reader").is_some(), held.is_some(), "{r}");
        assert_eq!(st.lock().expect("state").now, first_read + 150, "the pauses this side");
    }
}

// ---- the wait after a cut judging read (#4657) ----------------------------------------------------------

/// A tap with the retry and a wait of `timeout_ms` (a caller's, or `plan_run`'s up to 3 s).
fn tapped_for(timeout_ms: u64, state: &Shared, effect: impl Fn(&mut State) + 'static) -> Result<Value, String> {
    let p = json!({"x": 1, "retry_if_no_change": true, "wait_settled": {"timeout_ms": timeout_ms}});
    let mut s = session(state);
    run_on(&mut FakeClock(state.clone()), &mut s, PIXEL, "tap", &p, &gesture(state, effect))
}

/// The judging read is slow (cut at 1.5 s), the server then answers at once on a screen that holds still.
#[test]
fn a_slow_judging_read_then_a_settled_screen_lets_the_wait_settle() {
    crate::table::register_table();
    let st = state();
    let r = tapped_for(3000, &st, |st| st.slow_next = 1).expect("the tap was sent");
    assert_eq!((&r["retry"]["judged"], &r["retry"]["retried"]), (&json!("unavailable"), &json!(false)));
    // The cut read stays in the answer, though the wait went on.
    assert!(r["retry"]["error"].as_str().is_some_and(|e| e.contains("wasn't judged")), "{r}");
    assert_eq!(sent_at(&st), [0], "a cut read is not tapped again");
    assert_eq!((r["settle"]["settled"].clone(), r["settle"].get("error").cloned()), (json!(true), None), "{r}");
    assert!(clock_now(&st) <= 300 + 3000, "{}", clock_now(&st));
    // The read before, the cut judging read, and the wait's two reads at what was left of 3 s.
    let limits = st.lock().expect("state").limits.clone();
    assert_eq!(limits, [15_000, 1500, 1500, 1350]);
}

#[test]
fn a_hung_server_costs_a_wait_no_more_than_its_timeout() {
    crate::table::register_table();
    let st = state();
    let r = tapped_for(2000, &st, |st| st.read_cost = 15_000).expect("tap");
    assert!(clock_now(&st) <= 300 + 2000, "{}", clock_now(&st));
    assert_eq!(r["retry"]["retried"], false);
    assert!(r["settle"]["error"].as_str().is_some_and(|e| e.contains("didn't answer")), "{r}");
}

#[test]
fn no_wait_asked_for_a_cut_read_ends_the_call_at_1_5_s() {
    crate::table::register_table();
    let st = state();
    let p = json!({"x": 1, "retry_if_no_change": true});
    let mut s = session(&st);
    let r = run_on(&mut FakeClock(st.clone()), &mut s, PIXEL, "tap", &p, &gesture(&st, |st| st.read_cost = 15_000)).expect("tap");
    assert_eq!(clock_now(&st), 300 + 1500);
    assert!(r.get("settle").is_none());
    assert!(r["retry"]["error"].as_str().is_some_and(|e| e.contains("wasn't judged")), "{r}");
}

// ---- judged against the frame the target was found in (#4649) ------------------------------------------

use sim_api_engine::act_around::Found;

/// A case: its name, the call's `backend`, how the frame was found, and whether the reader can start.
type Case = (&'static str, Option<&'static str>, fn(&Shared) -> Found, bool);

/// The frame the screen shows now on `epoch`'s path, as `plan_run`'s lookup holds it.
fn found_on(state: &Shared, epoch: &str) -> Found {
    Found::of(&frame_of(&state.lock().expect("state"), epoch)).expect("comparable")
}

fn found_by_stock(state: &Shared) -> Found {
    found_on(state, STOCK)
}

/// A tap with the retry and `found`, `backend` as given.
fn tapped_against(found: Option<Found>, backend: Option<&str>, state: &Shared, effect: impl Fn(&mut State) + 'static) -> Value {
    let mut p = json!({"x": 1, "retry_if_no_change": true});
    if let Some(b) = backend {
        p["backend"] = json!(b);
    }
    let mut s = session(state);
    sim_api_engine::act_around::with_found(found, || {
        run_on(&mut FakeClock(state.clone()), &mut s, PIXEL, "tap", &p, &gesture(state, effect))
    })
    .expect("tap")
}

/// For each path a target can be found by, an unchanged screen is `unchanged` and tapped once more, with no
/// read before the tap: the frame found stands for it.
#[test]
fn an_unchanged_screen_is_unchanged_against_the_frame_found_by_each_path() {
    crate::table::register_table();
    let cases: [Case; 4] = [
        ("native, auto", None, |st| found_on(st, READER), false),
        ("native, backend native", Some("native"), |st| found_on(st, READER), false),
        ("stock, backend stock", Some("stock"), |st| found_by_stock(st), false),
        // `auto` on a device whose reader can't start: the lookup went by stock, so does the judging read.
        ("stock, auto, no reader", None, |st| found_by_stock(st), true),
    ];
    for (name, backend, found, no_reader) in cases {
        let st = state();
        st.lock().expect("state").no_reader = no_reader;
        let r = tapped_against(Some(found(&st)), backend, &st, nothing);
        assert_eq!(r["retry"], json!({"judged": "unchanged", "retried": true}), "{name}");
        assert_eq!(sent_at(&st), [0, 400], "{name}");
        let first = log(&st).into_iter().next();
        assert_eq!(first.as_deref(), Some("send 1"), "{name}: nothing is read before the tap");
    }
}

/// A list that repopulates between the lookup and the tap: the frame found is not the screen the tap landed
/// on, so it is `changed` and not tapped again (the read before the tap would have held the new rows).
#[test]
fn a_list_that_repopulates_between_lookup_and_tap_is_not_retried_for_each_path() {
    crate::table::register_table();
    let cases: [Case; 3] = [
        ("native", None, |st| found_on(st, READER), false),
        ("stock", Some("stock"), |st| found_by_stock(st), false),
        ("stock via auto", None, |st| found_by_stock(st), true),
    ];
    for (name, backend, found, no_reader) in cases {
        let st = state();
        st.lock().expect("state").no_reader = no_reader;
        let found = found(&st);
        // The rows came in after the lookup, before the tap.
        st.lock().expect("state").rows.push("more".into());
        let r = tapped_against(Some(found), backend, &st, nothing);
        assert_eq!(r["retry"], json!({"judged": "changed", "retried": false}), "{name}");
        assert_eq!(gestures(&st), ["send 1"], "{name}");
    }
    // Without a frame found (a tap at a point), the read before the tap holds the new rows: the old answer.
    let st = state();
    st.lock().expect("state").rows.push("more".into());
    let r = tapped_against(None, None, &st, nothing);
    assert_eq!(r["retry"], json!({"judged": "unchanged", "retried": true}));
    assert_eq!(&log(&st)[..2], ["observe", "send 1"]);
}

/// A frame the judging read can't be compared with is not used: today's read before the tap stays.
#[test]
fn a_frame_found_by_the_other_path_is_not_used_and_the_read_before_the_tap_stays() {
    crate::table::register_table();
    for (name, found, backend) in [
        ("stock found, native asked", found_by_stock as fn(&Shared) -> Found, "native"),
        ("reader found, stock asked", |st| found_on(st, READER), "stock"),
    ] {
        let st = state();
        let found = found(&st);
        let r = tapped_against(Some(found), Some(backend), &st, nothing);
        assert_eq!(r["retry"], json!({"judged": "unchanged", "retried": true}), "{name}");
        assert!(matches!(log(&st).first().map(String::as_str), Some("observe" | "dump")), "{name}: {:?}", log(&st));
    }
}

/// `auto` found by stock (the reader couldn't start) but the reader answers at the judging read: the paths
/// differ, and the answer says so (`unavailable`) rather than reading as a change that turns the retry off.
#[test]
fn a_judging_read_by_another_path_than_the_frame_is_unavailable_not_a_silent_change() {
    crate::table::register_table();
    let st = state();
    let found = found_by_stock(&st);
    let r = tapped_against(Some(found), None, &st, nothing);
    assert_eq!((&r["retry"]["judged"], &r["retry"]["retried"]), (&json!("unavailable"), &json!(false)));
    assert!(r["retry"]["error"].as_str().is_some_and(|e| e.contains("another path")), "{r}");
    // Only the judgment needs the same path: a wait asked for reads on by the reader and settles.
    let st = state();
    let found = found_by_stock(&st);
    let p = json!({"x": 1, "retry_if_no_change": true, "wait_settled": true});
    let mut s = session(&st);
    let r = sim_api_engine::act_around::with_found(Some(found), || {
        run_on(&mut FakeClock(st.clone()), &mut s, PIXEL, "tap", &p, &gesture(&st, nothing))
    });
    assert_eq!(r.expect("tap")["settle"]["settled"], true);
}

/// An alert the policy answered before the tap changed the screen, not the tap: the screen is read
/// again, so a tap that then did nothing is still tapped once more.
#[test]
fn an_alert_answered_before_the_tap_is_not_the_taps_change() {
    crate::table::register_table();
    let st = state();
    st.lock().expect("state").alert_up = true;
    let found = found_on(&st, READER);
    let p = json!({"x": 1, "retry_if_no_change": true, "system_alerts": "allow"});
    let mut s = session(&st);
    let r = sim_api_engine::act_around::with_found(Some(found), || {
        run_on(&mut FakeClock(st.clone()), &mut s, PIXEL, "tap", &p, &gesture(&st, nothing))
    });
    assert_eq!(r.expect("tap")["retry"], json!({"judged": "unchanged", "retried": true}), "{:?}", log(&st));
}

/// A viewed or supplemented frame is another tree than the reader's: no target, the read before stays.
#[test]
fn a_viewed_or_supplemented_frame_is_no_target() {
    let st = state();
    let frame = frame_of(&st.lock().expect("state"), READER);
    assert!(Found::of(&frame).is_some());
    for key in ["view", "supplement"] {
        let mut marked = frame.clone();
        marked[key] = json!({"name": "automobile"});
        assert_eq!(Found::of(&marked), None, "{key}");
    }
}

/// The handed frame is for one tap: the next call reads before the tap again.
#[test]
fn a_frame_found_is_used_by_the_tap_it_was_given_to_and_no_other() {
    crate::table::register_table();
    let st = state();
    let found = found_on(&st, READER);
    tapped_against(Some(found), None, &st, nothing);
    let st = state();
    let mut s = session(&st);
    let p = json!({"x": 1, "retry_if_no_change": true});
    run_on(&mut FakeClock(st.clone()), &mut s, PIXEL, "tap", &p, &gesture(&st, nothing)).expect("tap");
    assert_eq!(&log(&st)[..2], ["observe", "send 1"]);
}

#[test]
fn a_screen_readers_press_is_never_sent_again_by_the_retry() {
    crate::table::register_table();
    let st = state();
    let sent = std::cell::Cell::new(0);
    let send = |_: &mut Session, _: &Value| {
        sent.set(sent.get() + 1);
        Ok(json!({"screen_reader": {"reader": "talkback", "via": "action"}}))
    };
    let mut s = session(&st);
    let p = json!({"x": 1, "retry_if_no_change": true, "wait_settled": true});
    let r = run_on(&mut FakeClock(st.clone()), &mut s, PIXEL, "tap", &p, &send).expect("tap");
    assert_eq!(sent.get(), 1, "the screen didn't change, and the press isn't repeated");
    assert_eq!((&r["retry"]["judged"], &r["retry"]["retried"]), (&json!("skipped"), &json!(false)), "{r}");
    assert!(r["settle"].is_object(), "the wait still runs: {r}");
}
