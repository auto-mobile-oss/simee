#![allow(clippy::unwrap_used)]

use std::path::Path;

use super::*;

/// A guest whose suite has a class that passes, one with a test that crashes and one with a test
/// that hangs. `gone` in its folder makes it a device that went away.
const ADB: &str = r##"#!/bin/sh
dir=$(dirname "$0")
[ ! -e "$dir/gone" ] || { echo "error: device not found" >&2; exit 1; }
shift 2
line=$2
echo "$line" >> "$dir/calls"
say() { printf 'INSTRUMENTATION_STATUS: class=%s\nINSTRUMENTATION_STATUS: test=%s\nINSTRUMENTATION_STATUS_CODE: %s\n' "$1" "$2" "$3"; }
run() {
  say "$1" "$2" 1
  case "$2" in
    crash) printf 'INSTRUMENTATION_RESULT: shortMsg=Process crashed.\nINSTRUMENTATION_CODE: 0\n'; exit 0 ;;
    hang) exec sleep 3 ;;
    leave) [ -e "$dir/stays" ] || { touch "$dir/gone"; exit 0; } ;;
  esac
  say "$1" "$2" 0
}
of() { case "$1" in p.A) echo "a1 crash a3" ;; p.B) echo "hang b2" ;; p.C) echo "c1 leave" ;; esac; }
case "$line" in
  "date +%s") echo 1000 ;;
  "echo up") echo up ;;
  "am force-stop"*) ;;
  "logcat -b crash"*) printf -- '--------- beginning of crash\nE/AndroidRuntime( 9): FATAL EXCEPTION: main\n' ;;
  *"-e log true"*)
    for c in p.A p.B p.C; do for t in $(of $c); do say $c $t 1; say $c $t 0; done; done
    echo "INSTRUMENTATION_CODE: -1" ;;
  *"-e class"*)
    what=$(echo "$line" | cut -d"'" -f2)
    case "$what" in
      *"#"*) for w in $(echo "$what" | tr ',' ' '); do run "${w%#*}" "${w#*#}"; done ;;
      *) for t in $(of "$what"); do run "$what" "$t"; done ;;
    esac
    echo "INSTRUMENTATION_CODE: -1" ;;
esac
"##;

fn guest(root: &Path, name: &str, stays: bool) -> Guest {
    use std::os::unix::fs::PermissionsExt;
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let adb = dir.join("adb");
    std::fs::write(&adb, ADB).unwrap();
    std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o755)).unwrap();
    if stays {
        std::fs::write(dir.join("stays"), "").unwrap();
    }
    Guest {
        id: name.into(),
        adb: Adb { adb, serial: name.into(), bundletool: None, pid_wait: Duration::ZERO, deadlines: Default::default(), native: None },
    }
}

fn request(filter: Option<&str>) -> Request {
    Request {
        devices: Vec::new(),
        app: PathBuf::new(),
        test: PathBuf::new(),
        filter: filter.map(str::to_owned),
        limit: Duration::from_millis(1200),
        declared: Declared { package: "p.test".into(), runner: "r.Runner".into(), target: "p".into() },
    }
}

fn go(guests: &[Guest], filter: Option<&str>) -> Value {
    let phones: Vec<&dyn Phone> = guests.iter().map(|g| g as &dyn Phone).collect();
    run(&phones, &request(filter)).unwrap()
}

fn results(v: &Value) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    v["results"].as_array().unwrap().iter().map(|r| (format!("{}#{}", text(&r["class"]), text(&r["test"])), text(&r["status"]))).collect()
}

#[test]
fn one_and_three_devices_give_the_same_results_with_a_crash_and_a_hang() {
    let root = sim_core::scratch::Scratch::new("simee-android-test-same");
    let one = go(&[guest(&root, "one", true)], None);
    let want = [
        ("p.A#a1", "ok"),
        ("p.A#a3", "ok"),
        ("p.A#crash", "error"),
        ("p.B#b2", "ok"),
        ("p.B#hang", "error"),
        ("p.C#c1", "ok"),
        ("p.C#leave", "ok"),
    ];
    assert_eq!(results(&one), want.map(|(n, s)| (n.to_owned(), s.to_owned())));
    assert_eq!((&one["status"], &one["passed"]), (&json!("failed"), &json!(false)));
    let crash = one["results"][2]["stack"].as_str().unwrap();
    assert!(crash.contains("Process crashed.") && crash.contains("FATAL EXCEPTION") && !crash.contains("beginning"), "{crash}");
    assert_eq!(one["devices"], json!([{"device": "one", "tests": 6, "runs": 5}]), "the hang's test isn't one it reported");
    let calls = std::fs::read_to_string(root.join("one/calls")).unwrap();
    assert!(calls.contains("-e class 'p.A#a3' 'p.test/r.Runner'") && calls.contains("am force-stop p\n"), "{calls}");

    let three = go(&["x", "y", "z"].map(|n| guest(&root, n, true)), None);
    assert_eq!(results(&three), results(&one));
    let runs: u64 = three["devices"].as_array().unwrap().iter().map(|d| d["runs"].as_u64().unwrap()).sum();
    assert_eq!(runs, 5);
}

#[test]
fn a_device_that_goes_away_gives_its_tests_back() {
    let root = sim_core::scratch::Scratch::new("simee-android-test-lost");
    let both = [guest(&root, "goes", false), guest(&root, "stays", true)];
    // Only the first can lose itself: the class goes to whichever is free, so it may never.
    let r = go(&both, Some("p.C"));
    assert_eq!(results(&r), [("p.C#c1".to_owned(), "ok".to_owned()), ("p.C#leave".to_owned(), "ok".to_owned())]);
    let alone = go(&[guest(&root, "alone", false)], Some("p.C"));
    assert_eq!(results(&alone)[1], ("p.C#leave".to_owned(), "error".to_owned()));
    assert!(alone["devices"][0]["lost"].is_string() && alone["notes"][0].as_str().unwrap().contains("left the run"), "{alone}");
    assert_eq!(alone["passed"], json!(false));
}

#[test]
fn a_filter_picks_a_test_and_a_suite_that_cant_be_listed_is_an_error() {
    let root = sim_core::scratch::Scratch::new("simee-android-test-filter");
    let r = go(&[guest(&root, "one", true)], Some("p.*#b2"));
    assert_eq!(results(&r), [("p.B#b2".to_owned(), "ok".to_owned())]);
    assert_eq!(r["passed"], json!(true));
    assert_eq!(go(&[guest(&root, "one", true)], Some("q.*"))["status"], json!("no_tests"));
    let gone = guest(&root, "gone", true);
    std::fs::write(root.join("gone/gone"), "").unwrap();
    let e = run(&[&gone as &dyn Phone], &request(None)).unwrap_err();
    assert!(e.contains("couldn't list the tests of p.test/r.Runner on gone"), "{e}");
}

#[test]
fn a_call_is_checked_before_any_device_is_looked_for() {
    let root = sim_core::scratch::Scratch::new("simee-android-test-ask");
    let apk = root.join("t.apk");
    std::fs::write(&apk, b"not a zip").unwrap();
    let bad = |p: Value| Request::parse(&p).unwrap_err();
    assert!(bad(json!({})).contains("missing `devices`"));
    assert!(bad(json!({"devices": ["a"]})).contains("missing `app_apk`"));
    assert!(bad(json!({"devices": ["a"], "app_apk": root.join("no.apk"), "test_apk": apk})).contains("isn't a file"));
    assert!(bad(json!({"devices": ["a"], "app_apk": apk, "test_apk": apk, "test_timeout_s": 0})).contains("whole seconds"));
    assert!(bad(json!({"devices": ["a"], "app_apk": apk, "test_apk": apk})).contains("t.apk"));
}
