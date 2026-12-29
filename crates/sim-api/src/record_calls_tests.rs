#![allow(clippy::unwrap_used)]
use super::*;

/// Puts a recording under way on `device`, as `begin` does once it found the device.
fn begin(device: &str) {
    let live = Live {
        screens: None,
        recorder: Recorder::new(None, PlanPlatform::Android),
        follow: None,
        calling: 0,
        called: None,
        began: Instant::now(),
        started_ms: 7,
    };
    let mut t = table();
    t.insert(device.into(), live);
    LIVE.store(t.len(), Ordering::Release);
}

fn end(device: &str) -> Live {
    let mut t = table();
    let live = t.remove(device).unwrap();
    LIVE.store(t.len(), Ordering::Release);
    live
}

#[test]
fn an_action_is_named_and_a_name_goes_with_two_of_them() {
    assert_eq!(parse(&json!({"action": "begin", "name": " login "})), Ok(("begin", Some("login"), false)));
    assert_eq!(parse(&json!({"action": "end", "name": " "})), Ok(("end", None, false)));
    let dir = std::env::temp_dir(); // absolute on Windows too, which `/tmp` isn't
    for (p, why) in [
        (json!({}), "missing `action`"),
        (json!({"action": "stop"}), "not `stop`"),
        (json!({"action": "end", "touches": true}), "goes with `begin`"),
        (json!({"action": "status", "name": "a"}), "`begin` or `end`"),
        (json!({"action": "end", "screens": dir}), "`screens` goes with `begin`"),
        (json!({"action": "begin", "screens": "a"}), "absolute path"),
        (json!({"action": "begin", "screens": dir, "touches": true}), "leave out `touches`"),
    ] {
        assert!(parse(&p).unwrap_err().contains(why), "{p}");
    }
}

#[test]
fn only_calls_that_change_the_device_or_wait_on_it_are_kept() {
    for (method, p) in [
        ("tap", json!({"x": 1, "y": 1})),
        ("launch", json!({"bundle_id": "a"})),
        ("location", json!({"lat": 1.0, "lon": 1.0})),
        ("wait_for", json!({})),
        ("plan_run", json!({})),
        ("keyboard", json!({"hide": true})),
    ] {
        assert!(wanted(method, &p), "{method}");
    }
    for method in ["observe", "screenshot", "devices", "record_calls", "record_start", "logs", "keyboard", "perf_baseline"] {
        assert!(!wanted(method, &json!({})), "{method}");
    }
}

#[test]
fn a_call_that_failed_or_ran_inside_another_is_no_step() {
    let device = "record-calls-test";
    begin(device);
    let pending = || Some(Pending { device: device.into(), screen: Some((100, 200)) });
    let tap = json!({"device": device, "x": 50, "y": 50});
    after(&mut Session::default(), pending(), "tap", &tap, false);
    after(&mut Session::default(), None, "tap", &tap, true);
    after(&mut Session::default(), pending(), "tap", &tap, true);
    let live = end(device);
    assert_eq!((live.recorder.calls(), live.recorder.steps()), (1, 1));
    let out = state(device, &live);
    assert_eq!((&out["recording"], &out["started_ms"], &out["steps"]), (&json!(true), &json!(7), &json!(1)));

    // A nested call is not looked at, whatever is recorded.
    let _outer = enter();
    {
        let _inner = enter();
        assert_eq!(DEPTH.get(), 2);
        assert!(before(&mut Session::default(), "tap", &tap).is_none());
    }
    assert_eq!(DEPTH.get(), 1);
}

// A simulator is looked up first, which needs a Mac.
#[cfg(target_os = "macos")]
#[test]
fn a_process_that_ends_with_the_call_is_refused() {
    crate::pin_holds_on_thread(false);
    let e = outlives_the_call().unwrap_err();
    assert!(e.contains("simee serve"), "{e}");
}
