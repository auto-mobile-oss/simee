use super::*;

#[test]
fn ambient_keys_and_wakefulness() {
    assert_eq!(Ambient::parse("on"), Ok(Ambient::On));
    assert!(Ambient::parse("dim").is_err());
    assert_eq!(Ambient::On.command(), "input keyevent KEYCODE_SLEEP");
    assert_eq!(Ambient::Off.command(), "input keyevent KEYCODE_WAKEUP");
    let dump = "Power Manager State:\n  mWakefulness=Dozing\n  mWakefulnessChanging=false\n";
    assert_eq!(wakefulness(dump), Some("Dozing"));
    assert!(Ambient::On.reached(Some("Dozing")) && !Ambient::On.reached(Some("Awake")));
    assert!(Ambient::Off.reached(Some("Awake")) && !Ambient::Off.reached(None));
    assert_eq!(wakefulness("nothing"), None);
}

#[test]
fn components_are_checked_before_the_shell_sees_them() {
    assert!(component("com.example.wear/.TileService").is_ok());
    assert!(component("com.example.wear/com.example.wear.Tile$Inner").is_ok());
    for bad in ["com.example", "x/.A", "com.example/; reboot", "com.example/", "com.example/a b", "a.b/$x"] {
        assert!(component(bad).is_err(), "{bad}");
    }
}

#[test]
fn requests_become_broadcasts() {
    let r = Request::parse(&json!({"surface": "tile", "id": "com.example.wear/.T"})).expect("ok");
    assert_eq!(
        r.surface.expect("ok").command(),
        "am broadcast -a com.google.android.wearable.app.DEBUG_SURFACE --es operation add-tile --ecn component 'com.example.wear/.T'"
    );
    let r = Request::parse(&json!({"surface": "watch_face", "id": "com.example.face"})).expect("ok");
    assert!(r.surface.expect("ok").command().ends_with("--es operation set-watchface --es watchFaceId 'com.example.face'"));
    let r = Request::parse(&json!({"surface": "watch_face", "id": "com.example.face/.Service"})).expect("ok");
    assert!(r.surface.expect("ok").command().ends_with("set-watchface --ecn component 'com.example.face/.Service'"));
    let r =
        Request::parse(&json!({"surface": "complication", "id": "com.p/.C", "slot": 0, "type": "short_text", "watch_face": "com.f/.F"}))
            .expect("ok");
    assert!(r.surface.expect("ok").command().ends_with("--ecn component 'com.p/.C' --ecn watchface 'com.f/.F' --ei slot 0 --ei type 3"));
    let r = Request::parse(&json!({"surface": "complication", "id": "com.p/.C", "slot": 1, "type": 5, "watch_face": "com.f"})).expect("ok");
    assert!(r.surface.expect("ok").command().ends_with("--es watchFaceId 'com.f' --ei slot 1 --ei type 5"));
    // A nested class keeps its `$`: quoted, the guest's shell leaves it alone.
    let r = Request::parse(&json!({"surface": "tile", "id": "com.example.wear/com.example.wear.Tile$Inner"})).expect("ok");
    assert!(r.surface.expect("ok").command().ends_with("--ecn component 'com.example.wear/com.example.wear.Tile$Inner'"));
    assert!(show_tile_command(2).ends_with("--es operation show-tile --ei index 2"));
}

#[test]
fn bad_requests_are_refused() {
    for p in [
        json!({"ambient": "dim"}),
        json!({"id": "com.a/.B"}),
        json!({"surface": "tile"}),
        json!({"surface": "dial", "id": "com.a/.B"}),
        json!({"surface": "tile", "id": "com.a/.B; reboot"}),
        json!({"surface": "complication", "id": "com.a/.B", "type": "short_text"}),
        json!({"surface": "complication", "id": "com.a/.B", "slot": 0}),
        json!({"surface": "complication", "id": "com.a/.B", "slot": 0, "type": "gauge"}),
    ] {
        assert!(Request::parse(&p).is_err(), "{p}");
    }
    assert_eq!(Request::parse(&json!({})).expect("ok"), Request { ambient: None, surface: None });
    let both = Request::parse(&json!({"ambient": "on", "surface": "tile", "id": "com.a/.B"})).expect("ok");
    assert!(both.ambient.is_some() && both.surface.is_some());
}

#[test]
fn answers_are_read() {
    let a = Answer::check("Broadcast completed: result=1, data=\"Index=[3]\"\n", "add-tile").expect("ok");
    assert_eq!(a.index(), Some(3));
    assert!(Answer::check("Broadcast completed: result=0\n", "x").expect_err("err").contains("no receiver"));
    let e = Answer::check("Broadcast completed: result=3, data=\"A complication slot is required.\"", "x").expect_err("err");
    assert!(e.contains("result=3") && e.contains("slot is required"), "{e}");
    assert!(Answer::check("Error: nope", "x").is_err());
    assert_eq!(Answer::parse("result=1").expect("ok").index(), None);
}

const COMPLICATION_REPLIES: &str = include_str!("../../testdata/wear-surface/complication-replies.txt");
const ROUNDTRIP: &str = include_str!("../../testdata/wear-surface/watchface-roundtrip.txt");
const FAILURES: &str = include_str!("../../testdata/wear-surface/watchface-failures.txt");

/// The reply of the `command -> reply` line in `complication-replies.txt` for `command`.
fn arrow(command: &str) -> &'static str {
    COMPLICATION_REPLIES
        .lines()
        .find_map(|l| l.split_once(" -> ").filter(|(c, _)| c.trim() == command).map(|(_, r)| r))
        .unwrap_or_else(|| panic!("no capture for {command}"))
}

/// The first reply line under a `== label` heading.
fn section<'a>(file: &'a str, label: &str) -> &'a str {
    let heading = format!("== {label}");
    let mut lines = file.lines().skip_while(|l| *l != heading);
    lines.nth(1).unwrap_or_else(|| panic!("no section {label}"))
}

#[test]
fn captured_replies_read_as_automobile_reads_them() {
    for (command, result, data) in [
        ("set-complication", 3, "A complication provider component name is required."),
        ("set-complication ... --ei slot 0", 3, "A complication type is required."),
        ("unset-complication --ecn component <provider>", 1, "Favorite Id=[1]"),
        ("unset-watchface", 1, "Favorite Id=[1] Runtime=[2]"),
    ] {
        let a = Answer::parse(arrow(command)).expect("parsed");
        assert_eq!((a.result, a.data.as_deref()), (result, Some(data)), "{command}");
    }
    let fallback = Answer::parse(arrow("set-complication ... --ei slot 0 --ei type 3 (fallback face)")).expect("parsed");
    assert_eq!(fallback.result, 2);
    assert!(fallback.data.expect("data").contains("Fallback watch face does not support complications"));
    let second = Answer::check(arrow("unset-watchface (second call)"), "unset").expect_err("refused");
    assert!(second.contains("result=2") && second.contains("Switched watch face is not set"), "{second}");
    let missing = Answer::check(arrow("set-complication"), "set").expect_err("refused");
    assert!(missing.contains("result=3") && missing.contains("provider component name is required"), "{missing}");
}

#[test]
fn captured_watchface_successes_name_their_favorite() {
    let a = Answer::check(section(ROUNDTRIP, "com.google.wear.superficial"), "set").expect("accepted");
    assert_eq!((a.result, a.data.as_deref()), (1, Some("Favorite Id=[2] Runtime=[2]")));
    let a = Answer::check(section(ROUNDTRIP, "set offhand"), "set").expect("accepted");
    assert_eq!(a.data.as_deref(), Some("Favorite Id=[1] Runtime=[2]"));
    let a = Answer::check(section(ROUNDTRIP, "set-complication slot 11 battery type 5 on offhand"), "set").expect("accepted");
    assert_eq!(a.data.as_deref(), Some("Favorite Id=[1]"));
    // The probe that is no surface operation still answers result=1, with the version as data.
    assert_eq!(Answer::parse(section(FAILURES, "version")).expect("parsed").data.as_deref(), Some("4"));
}

#[test]
fn captured_watchface_failures_are_refused_with_the_watch_s_reason() {
    for (label, result, reason) in [
        ("uninstalled package", 2, "Watch face package is not installed"),
        ("no key", 3, "Either component name or watchface id are required"),
        ("both component and id", 3, "Both component name and watchface id are specified"),
        ("slot 99", 2, "Complication slot is out of range"),
        ("set on non-active face (superficial has no slots)", 2, "Complication slot is out of range"),
    ] {
        let e = Answer::check(section(FAILURES, label), "x").expect_err(label);
        assert!(e.contains(&format!("result={result}")) && e.contains(reason), "{label}: {e}");
    }
    for (label, reason) in [
        ("com.google.wear.superficial/_placeholder_", "Class name cannot be a placeholder"),
        ("com.google.wear.superficial,null", "Watch face package is not installed"),
        ("WatchFaceId[com.google.wear.superficial,null]", "Watch face package is not installed"),
        ("com.google.wear.superficial:2", "Watch face package is not installed"),
    ] {
        let e = Answer::check(section(ROUNDTRIP, label), "x").expect_err(label);
        assert!(e.contains("the watch refused it") && e.contains(reason), "{label}: {e}");
    }
}
