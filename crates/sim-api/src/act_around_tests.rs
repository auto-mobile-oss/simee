//! `act_around`'s tests: a fake UI reader whose screen the test scripts, and a fake gesture that
//! says what it does to that screen. The wait, the retry and the alert policy run on real clocks
//! with short settings; the defaults' own cost is measured by `default_wait_cost`.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Value, json};
use sim_a11y::act::{Act, Acted};

use super::*;
use crate::observe::{Reader, Stream, code, coded};

const ANDROID: &str = include_str!("../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");

/// What the fake device shows and was asked, shared by its reader and the gesture.
#[derive(Default)]
pub(crate) struct State {
    pub log: Vec<String>,
    /// The location permission prompt is on top.
    pub alert_up: bool,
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
}

pub(crate) type Shared = Arc<Mutex<State>>;

pub(crate) struct FakeReader(pub Shared);

fn recorded(line: usize) -> Value {
    serde_json::from_str(ANDROID.lines().nth(line).expect("frame")).expect("json")
}

fn node(key: &str, label: &str, children: Vec<Value>) -> Value {
    json!({"key": key, "role": "text", "label": label, "identifier": null, "bounds": {"x": 0, "y": 0, "width": 10, "height": 10},
           "native": {}, "actions": [], "children": children})
}

fn frame_of(st: &State) -> Value {
    if st.alert_up {
        return recorded(1);
    }
    let mut kids: Vec<Value> = st.rows.iter().map(|r| node(r, r, vec![])).collect();
    if st.drift {
        kids.push(node(&format!("drift{}", st.reads), "x", vec![]));
    }
    json!({"wire": 1, "frame": "observe", "platform": "android", "epoch": "e", "seq": st.reads, "device_uptime_ms": 1, "source": "uiautomation",
           "read_ms": 1, "displays": [], "windows": [{"id": 1, "kind": "app", "app": "com.example", "title": null,
           "bounds": {"x": 0, "y": 0, "width": 720, "height": 1280}, "display": 0, "layer": 0, "active": true, "focused": true, "pip": false,
           "hash": "h", "root": node("root", "", kids)}]})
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
        st.reads += 1;
        Ok(frame_of(&st))
    }
    fn observe_stock(&mut self, _: &str) -> Result<Value, String> {
        let mut st = self.0.lock().expect("state");
        st.log.push("dump".into());
        st.reads += 1;
        Ok(frame_of(&st))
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
            return Ok(Acted { accepted: false, offered: Some(true) });
        }
        st.alert_up = false;
        Ok(Acted { accepted: true, offered: Some(true) })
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
    run(&mut s, "pixel", method, &p, &gesture(state, effect))
}

#[test]
fn a_call_that_asks_nothing_is_sent_as_it_is_with_no_read() {
    let st = state();
    let r = go("tap", json!({"x": 1, "y": 2}), &st, nothing).expect("tap");
    assert_eq!(r, json!({"backend_used": "native"}));
    assert_eq!(log(&st), ["send 1"], "no read before or after");
}

#[test]
fn the_parameters_are_taken_off_the_call_the_gesture_receives() {
    let st = state();
    let seen = Arc::new(Mutex::new(Value::Null));
    let seen2 = seen.clone();
    let mut s = session(&st);
    let send = move |_: &mut Session, p: &Value| {
        *seen2.lock().expect("seen") = p.clone();
        Ok(json!({}))
    };
    run(
        &mut s,
        "pixel",
        "tap",
        &json!({"x": 1, "y": 2, "wait_settled": fast(), "retry_if_no_change": false, "system_alerts": "off"}),
        &send,
    )
    .expect("tap");
    assert_eq!(*seen.lock().expect("seen"), json!({"x": 1, "y": 2}));
}

#[test]
fn wait_settled_reads_after_the_gesture_until_two_reads_agree() {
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
    let st = state();
    let r = go("act", json!({"wait_settled": false}), &st, nothing).expect("act");
    assert!(r.get("settle").is_none());
    assert_eq!(log(&st), ["send act"]);
}

#[test]
fn a_gesture_that_keeps_the_screen_moving_reports_unsettled_after_the_timeout() {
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
    let st = state();
    st.lock().expect("state").fail_reads = true;
    let r = go("tap", json!({"x": 1, "wait_settled": fast()}), &st, nothing).expect("the gesture was sent");
    assert_eq!(r["settle"]["settled"], false);
    assert!(r["settle"]["error"].as_str().is_some_and(|e| e.contains("not_booted")), "{r}");
    assert_eq!(gestures(&st), ["send 1"]);
}

#[test]
fn a_gesture_that_fails_is_its_error_and_nothing_waits() {
    let st = state();
    let mut s = session(&st);
    let send = |_: &mut Session, _: &Value| Err::<Value, String>("tap refused".into());
    let e = run(&mut s, "pixel", "tap", &json!({"x": 1, "wait_settled": fast()}), &send).expect_err("refused");
    assert_eq!(e, "tap refused");
    assert!(log(&st).is_empty(), "no read after a gesture that wasn't sent");
}

#[test]
fn a_bad_setting_is_refused_before_anything_is_sent() {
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
    let st = state();
    let r = go("tap", json!({"x": 1, "retry_if_no_change": true}), &st, nothing).expect("tap");
    assert_eq!(gestures(&st), ["send 1", "send 1"]);
    assert_eq!(r["retry"], json!({"judged": "unchanged", "retried": true}));
}

#[test]
fn a_tap_that_changed_the_screen_is_not_retried() {
    let st = state();
    let r = go("tap", json!({"x": 1, "retry_if_no_change": true}), &st, |st| st.rows.push("next".into())).expect("tap");
    assert_eq!(gestures(&st), ["send 1"]);
    assert_eq!(r["retry"], json!({"judged": "changed", "retried": false}));
}

#[test]
fn a_retry_with_an_unreadable_tree_is_never_sent() {
    let st = state();
    st.lock().expect("state").fail_reads = true;
    let r = go("tap", json!({"x": 1, "retry_if_no_change": true}), &st, nothing).expect("tap");
    assert_eq!(gestures(&st), ["send 1"]);
    assert_eq!(r["retry"], json!({"judged": "unavailable", "retried": false}));
}

#[test]
fn a_retry_with_a_wait_settles_after_the_second_tap_too() {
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
    let st = state();
    st.lock().expect("state").alert_up = true;
    let r = go("act", json!({"system_alerts": "report"}), &st, nothing).expect("act");
    assert_eq!(gestures(&st), ["send act"]);
    let warning = r["system_alerts"]["before"]["warnings"][0].as_str().expect("warning");
    assert!(warning.contains("report policy left it for you to answer"), "{warning}");
}

#[test]
fn a_press_the_node_refuses_is_a_warning_and_the_gesture_still_runs() {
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
    let st = state();
    st.lock().expect("state").alert_up = true;
    go("tap", json!({"x": 1, "system_alerts": "allow", "backend": "stock"}), &st, nothing).expect("tap");
    assert_eq!(gestures(&st)[0], "tap 27 ffffffff00000017 click", "stock: input tap at the node");
    assert!(log(&st).iter().any(|l| l == "dump") && !log(&st).iter().any(|l| l == "observe"));
}

#[test]
fn no_alert_showing_is_a_quiet_report_with_one_read_each_side() {
    let st = state();
    let r = go("swipe", json!({"x1": 1, "system_alerts": "allow"}), &st, nothing).expect("swipe");
    assert_eq!(r["system_alerts"]["before"], json!({"answered": [], "warnings": [], "reads": 1}));
    assert_eq!(r["system_alerts"]["after"], json!({"answered": [], "warnings": [], "reads": 1}));
}

#[test]
fn a_devices_policy_applies_without_the_parameter_and_a_call_overrides_it() {
    let udid = "act-around-policy-device";
    crate::system_alert_policy::call(udid, &json!({"mode": "deny", "match": [{"text_contains": "location", "button": "Only this time"}]}))
        .expect("set");
    let st = state();
    st.lock().expect("state").alert_up = true;
    let mut s = session(&st);
    let r = run(&mut s, udid, "tap", &json!({"x": 1}), &gesture(&st, nothing)).expect("tap");
    assert_eq!(r["system_alerts"]["mode"], "deny");
    assert_eq!(gestures(&st)[0], "act 27 ffffffff00000018 click", "the match entry (Only this time) beats the deny mode");

    // `off` for one call: no read, no press.
    let st = state();
    st.lock().expect("state").alert_up = true;
    let mut s = session(&st);
    let r = run(&mut s, udid, "tap", &json!({"x": 1, "system_alerts": "off"}), &gesture(&st, nothing)).expect("tap");
    assert!(r.get("system_alerts").is_none());
    assert_eq!(log(&st), ["send 1"]);

    // A mode on the call keeps the device's match entries.
    let st = state();
    st.lock().expect("state").alert_up = true;
    let mut s = session(&st);
    run(&mut s, udid, "tap", &json!({"x": 1, "system_alerts": "allow"}), &gesture(&st, nothing)).expect("tap");
    assert_eq!(gestures(&st)[0], "act 27 ffffffff00000018 click");
    crate::system_alert_policy::call(udid, &json!({"mode": "off"})).expect("clear");
}

// ---- Which calls are wrapped ---------------------------------------------------------------------

#[test]
fn only_act_tap_and_swipe_on_the_main_display_are_wrapped() {
    assert!(wanted("tap", &json!({"wait_settled": true})));
    assert!(wanted("act", &json!({"system_alerts": "allow"})));
    assert!(wanted("swipe", &json!({"system_alerts": "report"})));
    assert!(!wanted("button", &json!({"wait_settled": true})));
    assert!(!wanted("tap", &json!({"wait_settled": true, "display": "car"})), "another display's tree is not the one that moved");
    assert!(wanted("tap", &json!({"wait_settled": true, "display": "main"})));
}

#[test]
fn ios_is_refused_with_the_parameter_named() {
    let e = refuse_off_android(&json!({"wait_settled": true}), Platform::Ios).expect_err("iOS");
    assert!(e.contains("`wait_settled` is Android's") && e.contains("iOS"), "{e}");
    assert!(refuse_off_android(&json!({"x": 1}), Platform::Ios).is_ok());
}

// ---- What the wait costs ---------------------------------------------------------------------------

/// The default wait's cost on a screen that is already still, on the fake device: the lead pause,
/// one poll and the reads. Run with `--nocapture` for the numbers `docs/benchmarks.md` quotes.
#[test]
fn default_wait_cost() {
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
    costs.sort_by_key(|(plain, waited)| *waited - *plain);
    let (plain, waited) = costs[costs.len() / 2];
    println!("act: {plain:?} without, {waited:?} with wait_settled (median of 5, fake reader)");
    // Lead 200 ms + one 150 ms poll; the fake's reads are instant.
    assert!(waited - plain >= std::time::Duration::from_millis(340), "{plain:?} {waited:?}");
    assert!(
        waited - plain < slept.max(std::time::Duration::from_millis(350)) + std::time::Duration::from_millis(100),
        "{plain:?} {waited:?} (the sleeps alone took {slept:?})"
    );
}

/// A cancel that comes while the alert check before a tap reads (that read gives way and goes on)
/// stops the tap: nothing is sent, and the error says so for a caller to read (`NOT_SENT`).
#[test]
fn a_cancel_during_the_reads_before_a_tap_sends_no_tap() {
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
        run(&mut s, "pixel", "tap", &json!({"x": 1, "retry_if_no_change": true}), &tap)
    })
    .expect("the first tap's answer");
    assert_eq!(gestures(&st), ["send 1"], "no second tap");
    assert_eq!(r["retry"]["retried"], true);
    assert!(r["retry"]["error"].as_str().is_some_and(|e| e.contains("canceled")), "{r}");
}
