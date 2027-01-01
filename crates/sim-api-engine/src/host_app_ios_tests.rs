use sim_core::host_app_ios::{End, Report};
use sim_core::host_test::Ending;
use sim_core::scratch::Scratch;

use super::*;

fn runtimes() -> sim_hostapp::Result<Vec<Runtime>> {
    let of = |version: &str, build: &str| json!({"identifier": build, "runtimeIdentifier": "x", "platformIdentifier": "com.apple.platform.iphonesimulator", "version": version, "build": build, "state": "Ready"});
    let all = json!({"a": of("27.2", "24B8117"), "b": of("26.5", "23F77"), "c": of("18.0", "22A1")});
    Ok(sim_core::apple_runtime::parse_runtimes(&all.to_string()).expect("a list"))
}

/// What a call answers on a Mac with three runtimes, before an app is started.
fn refused(p: &Value) -> String {
    run_with(&Host { support: &|| Ok(()), runtimes: &runtimes }, p).expect_err("refused")
}

#[test]
fn what_an_ios_app_has_not_got_is_refused_by_name() {
    for (p, wants) in [
        (json!({"app": "/x.app", "apk": "/x.apk"}), "give one of them"),
        (json!({"app": "/x.app", "strict": true}), "`strict` is for Android"),
        (json!({"app": "/x.app", "activity": "a.B"}), "`activity` is for Android"),
        (json!({"app": "/x.app", "grant": ["android.permission.CAMERA"]}), "`grant` is for Android"),
        (json!({"app": "/x.app", "install": true}), "`install` is for Android"),
        (json!({"app": "/x.app", "system_image": "/s"}), "`system_image` is for Android"),
        (json!({"app": "/x.app", "steps": ["back"]}), "back"),
        (json!({"app": "/x.app", "steps": ["network offline"]}), "`network` is for an Android app"),
        (json!({"app": "/x.app", "network_shape": {"preset": "offline"}}), "`network_shape` is for Android"),
        (json!({"app": "/x.app", "timeout_s": 0}), "`timeout_s` is whole seconds"),
        (json!({"app": "/x.app", "backend": "stock"}), "no stock path"),
    ] {
        let e = refused(&p);
        assert!(e.contains(wants), "{p}: {e}");
    }
}

#[test]
fn an_ios_version_nobody_walked_needs_force_and_then_the_app_is_still_checked() {
    let e = refused(&json!({"app": "/none.app", "runtime": "18.0"}));
    assert!(e.contains("18.0") && e.contains("force"), "{e}");
    let e = refused(&json!({"app": "/none.app", "runtime": "18.0", "force": true}));
    assert!(e.contains("/none.app: isn't there"), "{e}");
}

#[test]
fn another_host_is_told_what_it_lacks() {
    let no = || Err(sim_hostapp::Error::Unavailable("Apple silicon Macs only".into()));
    let e = run_with(&Host { support: &no, runtimes: &|| panic!("asked for runtimes") }, &json!({"app": "/x.app"})).expect_err("refused");
    assert!(e.contains("not available: Apple silicon Macs only"), "{e}");
}

fn found() -> Found {
    let info = json!({"CFBundleIdentifier": "a.b", "CFBundleExecutable": "X"});
    Found {
        runtime: runtimes().expect("a list").remove(0),
        app: App { dir: "/x.app".into(), program: "/x.app/X".into(), bundle: pure::bundle(&info, "27.2").expect("a bundle") },
    }
}

fn outcome(results: &str, end: Option<End>) -> Outcome {
    let report: Report = pure::parse(results);
    Outcome {
        report,
        ending: Ending::Completed,
        end,
        output: b"said".to_vec(),
        truncated: false,
        pid: 5,
        elapsed: Duration::from_secs(1),
        canceled: false,
    }
}

#[test]
fn the_answer_has_androids_shape_and_says_the_app_was_confined() {
    let dir = Scratch::new("host-app-ios");
    let shot = dir.join("a.png");
    let p = json!({"app": "/x.app", "steps": [format!("screenshot {}", shot.display()), "tap Nope"], "network": true});
    let req = Request::parse(&p).expect("parses");
    let results = r#"{"event":"started","pid":9,"bundle_id":"a.b","ms":700,"settled":true,"stood_in":[]}
{"event":"step","ok":true,"ms":30,"settled":true,"texts":["Hi"],"stood_in":[]}
{"event":"step","ok":false,"ms":1,"error":"nothing on the screen says \"Nope\"","settled":true,"texts":["Hi"],"stood_in":[]}
{"event":"done"}"#;
    let v = answer(&req, &found(), &outcome(results, Some(End::Exit(0))), &|_| Ok(b"\x89PNG".to_vec())).expect("an answer");
    assert_eq!((v["status"].as_str(), v["ok"].as_bool(), v["platform"].as_str()), (Some("step_failed"), Some(false), Some("ios")));
    assert_eq!((v["pid"].as_u64(), v["start_ms"].as_u64(), v["bundle_id"].as_str()), (Some(9), Some(700), Some("a.b")));
    assert_eq!((v["sandboxed"].as_bool(), v["exact"].as_bool(), v["network"].as_bool()), (Some(true), Some(false), Some(true)));
    assert_eq!(v["steps"][0]["screenshot"]["path"], json!(shot));
    assert!(shot.is_file());
    assert!(v["error"].as_str().is_some_and(|e| e.contains("Nope")), "{v}");
}

#[test]
fn an_app_that_crashes_before_its_first_screen_didnt_start() {
    let req = Request::parse(&json!({"app": "/x.app"})).expect("parses");
    let v = answer(&req, &found(), &outcome("", Some(End::Signal(6))), &|_| Err("none".into())).expect("an answer");
    assert_eq!(v["ok"], json!(false));
    assert!(v.get("start_ms").is_none() && v["error"].is_string(), "{v}");
}

#[test]
fn an_apps_own_names_need_a_network() {
    let dns = json!({"hosts": {"api.example.com": "127.0.0.1"}});
    assert!(Request::parse(&json!({"app": "/x.app", "network": true, "dns": dns})).is_ok());
    assert!(Request::parse(&json!({"app": "/x.app", "sandbox": false, "dns": dns})).is_ok());
    for p in [json!({"app": "/x.app", "dns": dns}), json!({"app": "/x.app", "sandbox": false, "network": false, "dns": dns})] {
        let refused = Request::parse(&p).err().unwrap_or_default();
        assert!(refused.contains("needs a network"), "{p}: {refused}");
    }
}

#[test]
fn an_app_without_its_sandbox_has_the_network_unless_told_not_to() {
    for (p, sandbox, network) in [
        (json!({"app": "/x.app"}), true, false),
        (json!({"app": "/x.app", "network": true}), true, true),
        (json!({"app": "/x.app", "sandbox": false}), false, true),
        (json!({"app": "/x.app", "sandbox": false, "network": false}), false, false),
    ] {
        let req = Request::parse(&p).expect("parses");
        let v = answer(&req, &found(), &outcome("", Some(End::Exit(0))), &|_| Ok(vec![])).expect("an answer");
        assert_eq!((v["sandboxed"].as_bool(), v["network"].as_bool()), (Some(sandbox), Some(network)), "{p}");
    }
}
