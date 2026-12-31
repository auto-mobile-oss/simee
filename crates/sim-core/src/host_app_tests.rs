use super::*;

fn lines(l: &[&str]) -> Vec<String> {
    l.iter().map(|s| (*s).to_owned()).collect()
}

const STARTED: &str = r#"{"event":"started","package":"a.b","activity":"a.b.Main","ms":900,"stood_in":[]}"#;
const DONE: &str = r#"{"event":"done"}"#;

#[test]
fn steps_are_read_as_they_are_written() {
    let text = |s: &str| Target::Text(s.into());
    for (line, step) in [
        ("observe", Step::Observe),
        (" back ", Step::Back),
        ("screenshot", Step::Screenshot(None)),
        ("screenshot /tmp/a b.png", Step::Screenshot(Some("/tmp/a b.png".into()))),
        ("tap Continue as Guest", Step::Tap(text("Continue as Guest"))),
        ("tap 540,1200", Step::Tap(Target::Point(540.0, 1200.0))),
        ("tap 540", Step::Tap(text("540"))),
        ("tap text=1,2", Step::Tap(text("1,2"))),
        ("hold Long press, for options", Step::Hold(text("Long press, for options"))),
        ("swipe 540,1900 540,500", Step::Swipe { from: (540.0, 1900.0), to: (540.0, 500.0), ms: 300 }),
        ("swipe 540,1900,540,500,1500", Step::Swipe { from: (540.0, 1900.0), to: (540.0, 500.0), ms: 1500 }),
        ("text  two  spaces ", Step::Text(" two  spaces ".into())),
    ] {
        assert_eq!(Step::parse(line).as_ref(), Ok(&step), "{line}");
    }
}

#[test]
fn a_step_that_isnt_one_is_refused_with_the_list() {
    for line in [
        "",
        "tap",
        "tap text=",
        "hold ",
        "swipe 1,2",
        "swipe 1,2 3,4 0",
        "swipe 1,2 3,4 1.5",
        "swipe 1,2 3,4 60001",
        "swipe a,b c,d",
        "text",
        "back now",
        "scroll down",
    ] {
        let e = Step::parse(line).expect_err(line);
        assert!(e.contains("steps: observe, screenshot"), "{line}: {e}");
    }
    let many = vec!["back".to_owned(); MAX_STEPS + 1];
    assert!(parse_steps(&many).expect_err("too many").contains("501 steps"));
    assert_eq!(parse_steps(&many[1..]).map(|s| s.len()), Ok(MAX_STEPS));
}

#[test]
fn the_program_gets_each_step_with_what_it_takes() {
    let j = |l: &str| Step::parse(l).expect(l).to_json("/w/3.png");
    assert_eq!(j("tap OK"), json!({"do": "tap", "text": "OK"}));
    assert_eq!(j("hold 1,2"), json!({"do": "hold", "x": 1.0, "y": 2.0}));
    assert_eq!(j("swipe 1,2 3,4 5"), json!({"do": "swipe", "x": 1.0, "y": 2.0, "to_x": 3.0, "to_y": 4.0, "ms": 5}));
    assert_eq!(j("screenshot /elsewhere.png"), json!({"do": "screenshot", "path": "/w/3.png"}), "the caller copies it");
    assert_eq!(
        (j("observe"), j("back"), j("text hi")),
        (json!({"do": "observe"}), json!({"do": "back"}), json!({"do": "text", "text": "hi"}))
    );
}

#[test]
fn a_run_whose_steps_all_worked_is_done() {
    let r = parse(&format!(
        "{STARTED}\n{}\n{DONE}\n",
        r#"{"event":"step","ok":true,"ms":12,"x":5,"y":6,"activities":["a.b.Main","a.b.Next"],"home":false,"texts":["Hi"],"stood_in":[]}"#
    ));
    assert_eq!((r.status(&Ending::Completed, 1), r.error(&Ending::Completed, &lines(&["tap Hi"])), r.exact()), ("done", None, true));
    assert_eq!((r.steps[0].x, r.steps[0].activities.len(), r.steps[0].texts[0].as_str()), (Some(5), 2, "Hi"));
    assert_eq!(r.status(&Ending::Completed, 2), "exit", "a step with no record wasn't done");
}

#[test]
fn a_step_that_fails_or_crashes_the_app_is_named() {
    let steps = lines(&["tap Hi", "tap Bye"]);
    let with = |step: &str| parse(&format!("{STARTED}\n{{\"event\":\"step\",\"ok\":true}}\n{step}\n{DONE}\n"));
    let r = with(r#"{"event":"step","ok":false,"error":"nothing on the screen says \"Bye\""}"#);
    assert_eq!(r.status(&Ending::Completed, 2), "step_failed");
    assert_eq!(r.error(&Ending::Completed, &steps).as_deref(), Some("step 2 (`tap Bye`): nothing on the screen says \"Bye\""));
    let r = with(
        r#"{"event":"step","ok":false,"crashed":true,"error":"the app crashed on main: java.lang.UnsatisfiedLinkError: x couldn't find \"libfoo.so\"\n\tat a.B.c"}"#,
    );
    let e = r.error(&Ending::Completed, &steps).expect("an error");
    assert_eq!(r.status(&Ending::Completed, 2), "crashed");
    assert!(e.starts_with("the app needs its own native library libfoo.so") && e.contains("step 2 (`tap Bye`)"), "{e}");
}

#[test]
fn a_library_is_named_as_in_the_apk_and_the_loader_says_why_it_ended_a_run() {
    let named = |file: &str| missing_library(&format!("DexPathList[...] couldn't find \"{file}\""));
    assert_eq!([named("libx.so"), named("libx.dylib")].map(Option::unwrap_or_default), ["libx.so"; 2]);
    assert_eq!(named("x.txt"), None);
    let output = "loader: /a/libx.so: loaded, JNI version 0x10006\nloader: libx.so called function y, which the host doesn't have\nbye\n";
    assert_eq!(loader_said(&Ending::Exited { code: 97 }, output), Some("libx.so called function y, which the host doesn't have"));
    assert_eq!(loader_said(&Ending::Exited { code: 1 }, output), None, "something else ended it");
    assert_eq!(loader_said(&Ending::Exited { code: 97 }, "bye"), None);
}

#[test]
fn a_process_that_ended_some_other_way_is_never_done() {
    let steps = lines(&["tap Hi"]);
    let at = |results: &str, ending: Ending| {
        let r = parse(results);
        (r.status(&ending, 1), r.error(&ending, &steps).expect("an error"))
    };
    let (status, e) = at(STARTED, Ending::TimedOut { secs: 5 });
    assert!(status == "timeout" && e.contains("in step 1 (`tap Hi`)"), "{e}");
    let (status, e) = at("", Ending::Crashed { signal: 11 });
    assert!(status == "crash" && e.contains("while the app started"), "{e}");
    assert_eq!(at(STARTED, Ending::Completed).0, "exit", "an exit 0 with no `done`");
    assert_eq!(at(&format!("{STARTED}\n{{\"event\":\"st"), Ending::Exited { code: 3 }).0, "exit", "a torn line is passed over");
}

#[test]
fn a_start_that_fails_says_why() {
    let r = parse(&format!(
        "{}\n{DONE}\n",
        r#"{"event":"failed","error":"java.lang.RuntimeException: Unable to create application","stack":"... couldn't find \"libbar.so\"","stood_in":[{"kind":"service","name":"S.a"}]}"#
    ));
    assert_eq!(r.status(&Ending::Completed, 0), "not_started");
    let e = r.error(&Ending::Completed, &[]).expect("an error");
    assert!(e.contains("libbar.so") && e.contains("Unable to create application"), "{e}");
    assert!(!r.exact() && r.stood_in().count() == 1);
    // The runner's own record of a framework that didn't load.
    let r = parse(&format!(
        "{}\n{DONE}\n",
        r#"{"event":"finished","class":"<framework>","test":"<setup>","status":"error","ms":0,"stack":"java.lang.Error: no\n\tat x"}"#
    ));
    assert!(r.error(&Ending::Completed, &[]).expect("an error").contains("the framework didn't load: java.lang.Error: no"));
}

#[test]
fn a_strict_run_names_the_stand_in_and_the_apps_line() {
    let r = parse(&format!(
        "{STARTED}\n{}\n{DONE}\n",
        r#"{"event":"refused","stood_in":{"kind":"service","name":"android.app.IFoo.bar","from":"a.b.Main.onClick(Main.kt:7)"}}"#
    ));
    assert_eq!(r.status(&Ending::Completed, 1), "refused");
    let e = r.error(&Ending::Completed, &lines(&["tap Hi"])).expect("an error");
    assert!(e.contains("step 1 (`tap Hi`)") && e.contains("android.app.IFoo.bar, asked by a.b.Main.onClick(Main.kt:7)"), "{e}");
}

#[test]
fn a_run_is_exact_only_while_every_stand_in_is_reviewed() {
    let known = REVIEWED.iter().map(|(kind, name, _)| StoodIn { kind: (*kind).into(), name: (*name).into(), from: None });
    let mut r = Report { started: Some(Started { stood_in: known.collect(), ..Started::default() }), ..Report::default() };
    assert!(r.exact());
    let outside = |name: &str| StoodIn { kind: "outside".into(), name: name.into(), from: None };
    assert!(outside("a broadcast nothing here receives: a.b.SYNC").harmless().is_some(), "whichever broadcast it is");
    assert!(outside("a broadcast nothing here answers: a.b.SYNC").harmless().is_none());
    r.steps.push(StepResult { stood_in: vec![StoodIn::library("libx.so")], ..StepResult::default() });
    assert!(!r.exact());
}

#[test]
fn the_reviewed_list_is_sorted_with_a_reason_for_each() {
    for (kind, name, why) in REVIEWED {
        assert!(matches!(*kind, "service" | "native" | "outside" | "library"), "{kind} {name}");
        assert!(why.len() > 20, "{name}: say what the framework does with the answer");
    }
    assert!(REVIEWED.windows(2).all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1)), "sorted by kind and name, each once");
    assert_eq!(reviewed().lines().count(), REVIEWED.len());
}

#[test]
fn dns_is_names_and_servers_as_lines() {
    let lines = dns(
        &json!({"hosts": {"api.example.com": "127.0.0.1", "six.test.": "::1"}, "servers": ["192.0.2.1", "127.0.0.1:5353", "[::1]:54"]}),
    );
    assert_eq!(
        lines.as_ref().map(Option::as_deref),
        Ok(Some("host api.example.com 127.0.0.1\nhost six.test. ::1\nserver 192.0.2.1:53\nserver 127.0.0.1:5353\nserver [::1]:54\n"))
    );
    for none in [json!(null), json!({}), json!({"hosts": {}, "servers": []})] {
        assert_eq!(dns(&none), Ok(None), "{none}");
    }
    for bad in [
        json!("1.1.1.1"),
        json!({"host": {}}),
        json!({"hosts": ["a"]}),
        json!({"hosts": {"a b": "127.0.0.1"}}),
        json!({"hosts": {"a\nserver 1.1.1.1": "127.0.0.1"}}),
        json!({"hosts": {"a..b": "127.0.0.1"}}),
        json!({"hosts": {"a": "b.example"}}),
        json!({"servers": "1.1.1.1"}),
        json!({"servers": ["one.example"]}),
        json!({"servers": ["127.0.0.1:0"]}),
    ] {
        assert!(dns(&bad).is_err(), "{bad}");
    }
}

#[test]
fn a_network_step_says_what_network_shape_takes() {
    let asked = |l: &str| match Step::parse(l).expect(l) {
        Step::Network { asked, shape: None } => asked,
        other => panic!("{l}: {other:?}"),
    };
    assert_eq!(asked("network offline"), json!({"offline": true}));
    assert_eq!(asked("network online"), json!({"offline": false}));
    assert_eq!(asked("network none"), json!({"preset": "none"}));
    // A preset's name, a field's name and its value are `sim-api`'s to judge, with that method's checks.
    assert_eq!(asked("network 3g"), json!({"preset": "3g"}));
    assert_eq!(asked("network offline=true"), json!({"offline": true}));
    assert_eq!(asked("network preset=offline offline=false"), json!({"preset": "offline", "offline": false}));
    assert_eq!(asked("network latency_ms=800 loss_pct=5"), json!({"latency_ms": 800, "loss_pct": 5}));
    assert_eq!(asked("network speed=5"), json!({"speed": 5}));
    assert_eq!(
        asked(r#"network fail={"kind":"dns","host":"a.test","limit":2} rules=[{"pattern":"b.test","offline":false}]"#),
        json!({"fail": {"kind": "dns", "host": "a.test", "limit": 2}, "rules": [{"pattern": "b.test", "offline": false}]})
    );
    for (line, why) in [
        ("network", "says nothing"),
        ("network offline latency_ms=5", "isn't FIELD=VALUE"),
        ("network offline=true offline=false", "twice"),
    ] {
        let e = Step::parse(line).expect_err(line);
        assert!(e.contains(why) && e.contains(line), "{line}: {e}");
    }
    let shape = Shape { flight: true, conf: "offline=1\n".into(), fail: Some("dns * 2 0".into()), set_fail: true, error: None };
    assert_eq!(
        Step::Network { asked: Value::Null, shape: Some(shape) }.to_json("/w/1.png"),
        json!({"do": "network", "shape": {"flight": true, "conf": "offline=1\n", "fail": "dns * 2 0", "set_fail": true, "error": null}})
    );
}
