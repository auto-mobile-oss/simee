use super::*;

/// The iPhone runner's `.xctestrun` as `scripts/ondevice-build.sh ios:iphone` wrote it (Xcode 27.2).
fn fixture() -> String {
    std::fs::read_to_string(format!("{}/testdata/ctrlproxy/ios-runner.xctestrun", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

const UDID: &str = "4C6E4E0B-8F7B-4C59-9C2B-3A5E9A1F2D10";

#[test]
fn actions_parse_and_default_to_status() {
    assert_eq!(Action::parse(None), Ok(Action::Status));
    assert_eq!(Action::parse(Some("start")), Ok(Action::Start));
    assert_eq!(Action::parse(Some("install")), Ok(Action::Install));
    assert_eq!(Action::parse(Some("stop")), Ok(Action::Stop));
    let e = Action::parse(Some("restart")).expect_err("refused");
    assert!(e.contains("install|start|status|stop"), "{e}");
    assert!(Action::Start.needs_xctestrun() && Action::Install.needs_xctestrun());
    assert!(!Action::Status.needs_xctestrun() && !Action::Stop.needs_xctestrun());
}

#[test]
fn the_runner_target_is_read_from_a_built_xctestrun() {
    let dir = Path::new("/b/Products");
    let r = runner(&fixture(), dir).expect("runner");
    assert_eq!(r.runner_app, dir.join("Debug-iphonesimulator/CtrlProxyUITests-Runner.app"));
    assert_eq!(r.runner_bundle_id, "dev.jasonpearson.automobile.ctrlproxy.uitests.xctrunner");
    assert_eq!(r.host_app, Some(dir.join("Debug-iphonesimulator/AutoMobileTest.app")));
}

#[test]
fn a_format_2_xctestrun_names_its_targets_in_configurations() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
        <key>TestConfigurations</key><array><dict><key>TestTargets</key><array><dict>
        <key>BlueprintName</key><string>CtrlProxyUITests</string>
        <key>TestHostPath</key><string>__TESTROOT__/D/R.app</string>
        <key>TestHostBundleIdentifier</key><string>x.xctrunner</string>
        </dict></array></dict></array></dict></plist>"#;
    let r = runner(xml, Path::new("/t")).expect("runner");
    assert_eq!((r.runner_app, r.runner_bundle_id, r.host_app), (PathBuf::from("/t/D/R.app"), "x.xctrunner".to_owned(), None));
    let env = with_env(xml, &[(PORT_ENV, "9000".into())]).expect("env added");
    let v = sim_core::plist::xml_to_json(&env).expect("still a plist");
    let target = &v["TestConfigurations"][0]["TestTargets"][0];
    assert_eq!(target["EnvironmentVariables"][PORT_ENV], "9000");
    assert_eq!(target["TestHostPath"], "__TESTROOT__/D/R.app", "the rest is kept");
}

#[test]
fn an_xctestrun_without_the_runner_is_refused() {
    let other = fixture().replace("CtrlProxyUITests", "OtherTests");
    assert!(runner(&other, Path::new("/")).expect_err("no runner").contains("no `CtrlProxyUITests` test target"));
    assert!(runner("not xml", Path::new("/")).is_err());
    let outside = fixture().replace("__TESTROOT__/Debug-iphonesimulator/CtrlProxyUITests-Runner.app", "/elsewhere/R.app");
    assert!(runner(&outside, Path::new("/")).expect_err("outside").contains("__TESTROOT__"));
}

#[test]
fn the_runner_env_goes_into_the_targets_environment_variables_only() {
    let env = runner_env(8766, 600, UDID, Some("com.example.app"));
    let written = with_env(&fixture(), &env).expect("written");
    let v = sim_core::plist::xml_to_json(&written).expect("still a plist");
    let target = &v["CtrlProxyUITests"];
    let vars = &target["EnvironmentVariables"];
    assert_eq!(vars[PORT_ENV], "8766");
    assert_eq!(vars[TIMEOUT_ENV], "600");
    assert_eq!(vars[DEVICE_ENV], UDID);
    assert_eq!(vars[BUNDLE_ENV], "com.example.app");
    assert_eq!(vars["TERM"], "dumb", "the built entries stay");
    assert!(target["TestingEnvironmentVariables"].get(PORT_ENV).is_none(), "only the runner's own environment");
    assert!(target["UITargetAppEnvironmentVariables"].get(PORT_ENV).is_none());
    // Everything else is untouched.
    let before = sim_core::plist::xml_to_json(&fixture()).expect("plist");
    let mut after = v.clone();
    for k in [PORT_ENV, TIMEOUT_ENV, DEVICE_ENV, BUNDLE_ENV] {
        after["CtrlProxyUITests"]["EnvironmentVariables"].as_object_mut().expect("dict").remove(k);
    }
    assert_eq!(after, before);
    // Writing again over the copy is refused: the runner would read one of two values.
    let e = with_env(&written, &env).expect_err("already set");
    assert!(e.contains("already sets CTRL_PROXY_IOS_PORT"), "{e}");
}

#[test]
fn an_empty_or_missing_environment_dict_is_filled() {
    let target = |env: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CtrlProxyUITests</key><dict>
            <key>BlueprintName</key><string>CtrlProxyUITests</string>{env}
            <key>TestHostPath</key><string>__TESTROOT__/R.app</string></dict></dict></plist>"#
        )
    };
    for xml in [target("<key>EnvironmentVariables</key><dict/>"), target("<key>EnvironmentVariables</key><dict></dict>"), target("")] {
        let v = sim_core::plist::xml_to_json(&with_env(&xml, &[(PORT_ENV, "1".into())]).expect("filled")).expect("plist");
        assert_eq!(v["CtrlProxyUITests"]["EnvironmentVariables"], serde_json::json!({PORT_ENV: "1"}), "{xml}");
        assert_eq!(v["CtrlProxyUITests"]["TestHostPath"], "__TESTROOT__/R.app");
    }
    let odd = target("<key>EnvironmentVariables</key><string>x</string>");
    assert!(with_env(&odd, &[(PORT_ENV, "1".into())]).expect_err("not a dict").contains("isn't a dict"));
}

#[test]
fn values_are_escaped() {
    let v = sim_core::plist::xml_to_json(&with_env(&fixture(), &[(BUNDLE_ENV, "a<&>b".into())]).expect("written")).expect("plist");
    assert_eq!(v["CtrlProxyUITests"]["EnvironmentVariables"][BUNDLE_ENV], "a<&>b");
}

#[test]
fn xcodebuild_runs_only_the_service_test_on_the_device() {
    let args = xcodebuild_args("/p/x.xctestrun", UDID);
    assert_eq!(
        args,
        [
            "test-without-building",
            "-xctestrun",
            "/p/x.xctestrun",
            "-destination",
            &format!("platform=iOS Simulator,id={UDID}"),
            "-only-testing:CtrlProxyUITests/CtrlProxyUITests/testRunService"
        ]
    );
    assert_eq!(env_copy_name(UDID), format!("simee-ctrlproxy-{UDID}.xctestrun"));
}

#[test]
fn health_reads_the_runners_answer() {
    let ok = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 70\r\n\r\n{{\"deviceId\":\"{UDID}\",\"port\":8766,\"status\":\"ok\"}}"
    );
    let h = health(&ok).expect("health");
    assert_eq!(h, Health { status: "ok".into(), port: Some(8766), device_id: Some(UDID.into()) });
    assert!(h.serves(UDID) && h.serves(&UDID.to_ascii_lowercase()));
    assert!(!h.serves("OTHER"), "another simulator's runner on this port");
    let bare = health("HTTP/1.1 200 OK\r\n\r\n{\"status\":\"ok\"}").expect("bare");
    assert!(!bare.serves(UDID), "a runner that names no device is no device's");
    assert!(health("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").expect_err("404").contains("404"));
    assert!(health("").is_err());
    assert!(health("HTTP/1.1 200 OK\r\n\r\nnot json").expect_err("body").contains("isn't JSON"));
    assert!(health("HTTP/1.1 200 OK\r\n\r\n{}").is_err());
}

#[test]
fn a_port_is_the_one_asked_for_or_the_first_free_one() {
    assert_eq!(pick_port(Some(9000), &[], |_| false), Ok(9000), "asked for: not probed");
    assert!(pick_port(Some(0), &[], |_| true).is_err());
    assert!(pick_port(Some(9000), &[9000], |_| true).expect_err("another device's").contains("another device"));
    assert_eq!(pick_port(None, &[], |_| true), Ok(FIRST_PORT));
    assert_eq!(pick_port(None, &[], |p| p >= FIRST_PORT + 2), Ok(FIRST_PORT + 2));
    // Another device's runner that doesn't listen yet still has its port.
    assert_eq!(pick_port(None, &[FIRST_PORT, FIRST_PORT + 1], |_| true), Ok(FIRST_PORT + 2));
    let e = pick_port(None, &[], |_| false).expect_err("all held");
    assert!(e.contains("name one with `port`"), "{e}");
}

#[test]
fn a_record_round_trips_and_a_damaged_one_is_no_runner() {
    let r = Record {
        pid: 4242,
        port: 8765,
        xctestrun: "/p/simee-ctrlproxy-x.xctestrun".into(),
        log: "/s/ctrlproxy/x.log".into(),
        runner_bundle_id: "a.xctrunner".into(),
        host_bundle_id: Some("a".into()),
        started_ms: 1,
        ready: true,
    };
    assert_eq!(Record::parse(&r.to_json()), Some(r.clone()));
    assert_eq!(Record::parse("{\"pid\": 1}"), None);
    // A record from before `ready` existed is a start that hasn't answered.
    let mut old: serde_json::Value = serde_json::from_str(&r.to_json()).expect("json");
    old.as_object_mut().expect("object").remove("ready");
    assert_eq!(Record::parse(&old.to_string()).map(|r| r.ready), Some(false));
    assert_eq!(Record::parse(""), None);
}

#[test]
fn a_log_tail_keeps_the_last_lines_with_text() {
    assert_eq!(log_tail("a\n\nb\nc\n\n", 2), "b\nc");
    assert_eq!(log_tail("a", 5), "a");
    assert_eq!(log_tail("", 5), "");
}

#[test]
fn etime_reads_every_form_ps_prints() {
    assert_eq!(etime_s("00:07"), Some(7));
    assert_eq!(etime_s(" 12:34 "), Some(754));
    assert_eq!(etime_s("01:00:00"), Some(3600));
    assert_eq!(etime_s("2-03:04:05"), Some(2 * 86400 + 3 * 3600 + 4 * 60 + 5));
    for bad in ["", "7", "1:2:3:4", "aa:bb", "00:60", "x-00:01"] {
        assert_eq!(etime_s(bad), None, "{bad}");
    }
}

#[test]
fn only_the_recorded_xcodebuild_is_the_records_process() {
    let rec = Record {
        pid: 4242,
        port: 8765,
        xctestrun: "/b/Products/simee-ctrlproxy-U.xctestrun".into(),
        log: "/s/U.log".into(),
        runner_bundle_id: "r".into(),
        host_bundle_id: None,
        started_ms: 1_000_000,
        ready: false,
    };
    let args = "/Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild test-without-building -xctestrun /b/Products/simee-ctrlproxy-U.xctestrun -destination x";
    // ps ran 65 s after the start: etime 01:05.
    let now = 1_000_000 + 65_000;
    assert!(is_recorded_process(&format!(" 4242 01:05 {args}"), &rec, now));
    assert!(is_recorded_process(&format!("4242   01:04   {args}"), &rec, now), "a second's rounding");
    // The pid reused by a later process: it began long after the record's start.
    assert!(!is_recorded_process(&format!("4242 00:03 {args}"), &rec, now), "started later");
    assert!(!is_recorded_process(&format!("4242 1-00:00:00 {args}"), &rec, now), "started earlier");
    // The user's own xcodebuild, or a member of another group.
    let own = "/usr/bin/xcodebuild -scheme App build";
    assert!(!is_recorded_process(&format!("4242 01:05 {own}"), &rec, now), "not this .xctestrun");
    assert!(!is_recorded_process(&format!("4000 01:05 {args}"), &rec, now), "not its group's leader");
    assert!(!is_recorded_process(&format!("4242 01:05 /bin/zsh {}", rec.xctestrun), &rec, now), "not xcodebuild");
    assert!(!is_recorded_process("", &rec, now));
    assert!(!is_recorded_process("4242 01:05", &rec, now));
}
