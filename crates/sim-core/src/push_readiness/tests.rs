use super::*;
use crate::notification_policy::Channel;

fn check<'a>(checks: &'a [Check], name: &str) -> &'a Check {
    checks.iter().find(|c| c.name == name).unwrap_or_else(|| panic!("{name}: {checks:?}"))
}

#[test]
fn an_unknown_check_is_never_ready() {
    let pass = || Check::pass("a", json!(1));
    assert_eq!(answer("ios", "x", &[pass()])["ready"], true);
    let v = answer("ios", "x", &[pass(), Check::unknown("b", "why"), Check::fail("c", json!(0), "do")]);
    assert_eq!((&v["ready"], &v["failing"], &v["unknown"]), (&json!(false), &json!(["c"]), &json!(["b"])));
    assert_eq!(v["checks"][1], json!({"name": "b", "ok": null, "value": null, "hint": "why"}));
    assert_eq!(answer("ios", "x", &[pass(), Check::unknown("b", "why")])["ready"], false);
    assert_eq!(answer("ios", "x", &[])["ready"], false);
}

const APP: &str = "com.example.app";

/// An app's `dumpsys package`, trimmed to what is read; `granted` is POST_NOTIFICATIONS' state.
fn app(receiver: bool, granted: Option<bool>) -> String {
    let mut s = String::from(
        "Activity Resolver Table:\n  Non-Data Actions:\n      android.intent.action.MAIN:\n        1a2b3c4 com.example.app/.Main filter 5d6e7f8\n          Action: \"android.intent.action.MAIN\"\n\n",
    );
    if receiver {
        s.push_str("Receiver Resolver Table:\n  Non-Data Actions:\n      com.google.android.c2dm.intent.RECEIVE:\n        9a8b7c6 com.example.app/com.google.firebase.iid.FirebaseInstanceIdReceiver filter 5d4e3f2\n          Action: \"com.google.android.c2dm.intent.RECEIVE\"\n\n");
    }
    s.push_str("Packages:\n  Package [com.example.app] (a1b2c3d):\n    versionCode=1 minSdk=24 targetSdk=36\n    requested permissions:\n      android.permission.POST_NOTIFICATIONS\n    User 0: ceDataInode=1 installed=true hidden=false stopped=false enabled=0 instant=false\n");
    if let Some(g) = granted {
        s.push_str(&format!(
            "      runtime permissions:\n        android.permission.POST_NOTIFICATIONS: granted={g}, flags=[ USER_SET ]\n"
        ));
    }
    s
}

fn no_package() -> Result<String, String> {
    // What API 36 and 37.0 print for a package that isn't there.
    Ok("Unable to find package: com.missing.app\n".to_owned())
}

fn channel(id: &str, importance: Option<i32>) -> Channel {
    Channel { id: id.into(), name: None, importance }
}

fn read<'a>() -> Android<'a> {
    Android {
        package: APP,
        api: Ok(36),
        play_services: no_package(),
        gcm: Ok(String::new()),
        tokens: Ok("tokens 1\n".to_owned()),
        app: Ok(app(true, Some(true))),
        posting: Ok(true),
        channels: Ok(vec![channel("alerts", Some(4))]),
    }
}

#[test]
fn an_image_without_play_services_fails_with_what_to_use() {
    let checks = android(&read());
    let play = check(&checks, "play_services");
    assert_eq!((play.ok, &play.value["installed"]), (Some(false), &json!(false)));
    assert!(play.hint.as_deref().is_some_and(|h| h.contains("google_apis_playstore")), "{play:?}");
    assert_eq!(check(&checks, "push_connection").ok, Some(false));
    assert_eq!(answer("android", APP, &checks)["ready"], false);
}

#[test]
fn a_connected_device_with_a_registered_app_is_ready_until_play_services_goes_offline() {
    // The lines read of `dumpsys package com.google.android.gms` (25.26.35, API 36 google_apis, 2026-12-29).
    let play = |enabled: u8| {
        Ok(format!(
            "Packages:\n  Package [com.google.android.gms] (1c2d3e4):\n    versionName=25.26.35 (260400-783060121)\n    User 0: ceDataInode=133085 deDataInode=132010 installed=true hidden=false suspended=false enabled={enabled} instant=false\n"
        ))
    };
    let connected = || Android { play_services: play(0), gcm: Ok(include_str!("fixtures/gcm-connected.txt").to_owned()), ..read() };
    let checks = android(&connected());
    assert_eq!(answer("android", APP, &checks)["ready"], true, "{checks:?}");
    assert!(check(&checks, "play_services").value["version"].as_str().is_some_and(|v| v.starts_with("25.26.35")));

    let offline = android(&Android { gcm: Ok(include_str!("fixtures/gcm-offline.txt").to_owned()), ..connected() });
    assert_eq!(answer("android", APP, &offline)["failing"], json!(["push_connection"]));
    // `pm disable-user` stops the service too.
    let disabled =
        android(&Android { play_services: play(3), gcm: Ok(include_str!("fixtures/gcm-no-play-services.txt").to_owned()), ..connected() });
    assert_eq!(answer("android", APP, &disabled)["failing"], json!(["play_services", "push_connection"]));
    let release = android(&Android { tokens: Ok("run-as: package not debuggable: com.example.app\n".into()), ..connected() });
    let release = answer("android", APP, &release);
    assert_eq!((&release["ready"], &release["unknown"]), (&json!(false), &json!(["fcm_registration"])));
}

#[test]
fn the_apps_own_checks_say_what_is_in_the_way() {
    let checks = android(&read());
    let receiver = check(&checks, "fcm_receiver");
    assert_eq!(
        (receiver.ok, &receiver.value),
        (Some(true), &json!(["com.example.app/com.google.firebase.iid.FirebaseInstanceIdReceiver"]))
    );
    for name in ["app_installed", "notification_permission", "notifications_enabled", "notification_channels"] {
        assert_eq!(check(&checks, name).ok, Some(true), "{name}");
    }
    let bad = android(&Android {
        app: Ok(app(false, Some(false))),
        posting: Ok(false),
        channels: Ok(vec![channel("alerts", Some(0)), channel("misc", Some(2))]),
        ..read()
    });
    for name in ["fcm_receiver", "notification_permission", "notifications_enabled", "notification_channels"] {
        let c = check(&bad, name);
        assert!(c.ok == Some(false) && c.hint.is_some(), "{c:?}");
    }
    assert_eq!(check(&bad, "notification_channels").value["blocked"], json!(["alerts"]));
    // Before API 33 there is no permission to grant.
    let old = android(&Android { api: Ok(30), app: Ok(app(true, None)), ..read() });
    assert_eq!(check(&old, "notification_permission").value, "not_needed");
    // An app for API 36 that never asks can't show anything.
    let silent = app(true, None).replace("      android.permission.POST_NOTIFICATIONS\n", "");
    assert_eq!(check(&android(&Android { app: Ok(silent), ..read() }), "notification_permission").value, "not_requested");
}

#[test]
fn a_stopped_or_disabled_app_gets_no_push() {
    let with = |from: &str, to: &str| {
        let checks = android(&Android { app: Ok(app(true, Some(true)).replace(from, to)), ..read() });
        check(&checks, "app_can_receive").clone()
    };
    assert_eq!(with("", "").ok, Some(true));
    let stopped = with("stopped=false", "stopped=true");
    assert_eq!((stopped.ok, &stopped.value["stopped"]), (Some(false), &json!(true)));
    assert!(stopped.hint.is_some_and(|h| h.contains("launch it")));
    for disabled in ["enabled=2", "enabled=3", "enabled=4"] {
        let c = with("enabled=0", disabled);
        assert!(c.ok == Some(false) && c.hint.as_deref().is_some_and(|h| h.contains("pm enable")), "{c:?}");
    }
    assert_eq!((with("stopped=false ", "").ok, with("enabled=0 ", "").ok), (None, None));
}

#[test]
fn an_empty_or_cut_dump_proves_nothing() {
    for dump in ["", "Activity Resolver Table:\n  Non-Data Actions:\n", "Packages:\n"] {
        let checks = android(&Android { play_services: Ok(dump.into()), app: Ok(dump.into()), ..read() });
        assert_eq!((check(&checks, "play_services").ok, check(&checks, "app_installed").ok), (None, None), "{dump:?}");
    }
    let whole = app(true, Some(true));
    let cut = whole[..whole.find("User 0:").expect("there")].to_owned();
    let checks = android(&Android { app: Ok(cut), ..read() });
    assert_eq!((check(&checks, "app_installed").ok, check(&checks, "app_can_receive").ok), (None, None));
}

#[test]
fn a_read_that_fails_is_unknown_with_its_reason_and_costs_no_other_check() {
    let checks = android(&Android {
        api: Err("no answer".into()),
        play_services: Err("timed out".into()),
        gcm: Err("timed out".into()),
        tokens: Err("timed out".into()),
        posting: Err("no op".into()),
        channels: Err("no dump".into()),
        ..read()
    });
    for name in [
        "play_services",
        "push_connection",
        "fcm_registration",
        "notification_permission",
        "notifications_enabled",
        "notification_channels",
    ] {
        let c = check(&checks, name);
        assert!(c.ok.is_none() && c.hint.is_some(), "{c:?}");
    }
    assert_eq!(check(&checks, "fcm_receiver").ok, Some(true));
    let unread = android(&Android { channels: Ok(vec![channel("alerts", None)]), ..read() });
    assert_eq!(check(&unread, "notification_channels").ok, None);
    // A missing app is the one thing to fix; what it would answer is unknown.
    let gone = android(&Android { app: no_package(), ..read() });
    assert_eq!((check(&gone, "app_installed").ok, check(&gone, "fcm_receiver").ok), (Some(false), None));
    assert_eq!(gone.len(), checks.len(), "the same checks whatever was read");
    let kept_data = app(true, None).replace("installed=true", "installed=false");
    assert_eq!(check(&android(&Android { app: Ok(kept_data), ..read() }), "app_installed").ok, Some(false));
}

fn v(major: u32, minor: u32) -> Option<Version> {
    Some(Version { major, minor, patch: 0 })
}

const BANNERS: Settings = Settings {
    alert: Some(true),
    badge: Some(true),
    sound: Some(false),
    lock_screen: Some(true),
    notification_center: Some(true),
    style: AlertStyle::Banner,
};

fn simulator<'a>() -> Ios<'a> {
    Ios {
        bundle_id: APP,
        host: Host { apple_silicon: true, macos: v(27, 1), xcode: v(27, 2) },
        runtime: "com.apple.CoreSimulator.SimRuntime.iOS-27-2",
        installed: Ok(true),
        entitlements: Ok(json!({"aps-environment": "development"})),
        token_lines: Ok(vec!["a line".into()]),
        settings: Ok(Authorization { state: PrivacyState::Granted, settings: Some(BANNERS) }),
    }
}

#[test]
fn a_simulator_with_everything_is_ready() {
    let v = answer("ios", APP, &ios(&simulator()));
    assert_eq!(v["ready"], true, "{v}");
}

#[test]
fn a_simulators_checks_fail_or_are_unknown_one_by_one() {
    let one = |r: Ios, name: &str| check(&ios(&r), name).clone();
    for (env, ok) in [(json!({}), Some(false)), (json!({"aps-environment": "production"}), Some(false))] {
        assert_eq!(one(Ios { entitlements: Ok(env.clone()), ..simulator() }, "aps_environment").ok, ok, "{env}");
    }
    let none_yet = one(Ios { token_lines: Ok(Vec::new()), ..simulator() }, "apns_registration");
    assert!(none_yet.ok.is_none() && none_yet.hint.is_some(), "a log without it proves nothing: {none_yet:?}");
    let host = |apple_silicon, macos, xcode| one(Ios { host: Host { apple_silicon, macos, xcode }, ..simulator() }, "host").ok;
    assert_eq!(host(true, v(12, 6), v(14, 0)), Some(false));
    assert_eq!(host(true, v(13, 0), v(13, 4)), Some(false));
    assert_eq!(host(true, v(13, 0), v(14, 0)), Some(true));
    assert_eq!(host(false, v(13, 0), v(14, 0)), None, "a T2 chip would do");
    assert_eq!(host(true, None, v(14, 0)), None);
    let runtime = |os: &str| one(Ios { runtime: &format!("com.apple.CoreSimulator.SimRuntime.{os}"), ..simulator() }, "runtime").ok;
    assert_eq!((runtime("iOS-15-5"), runtime("iOS-16-0"), runtime("tvOS-26-5")), (Some(false), Some(true), None));
    let gone = ios(&Ios { installed: Ok(false), ..simulator() });
    assert_eq!(
        (check(&gone, "app_installed").ok, check(&gone, "aps_environment").ok, gone.len()),
        (Some(false), None, ios(&simulator()).len())
    );
}

#[test]
fn each_notification_authorization_says_whether_a_push_shows() {
    let of = |state, settings| ios(&Ios { settings: Ok(Authorization { state, settings }), ..simulator() });
    for (state, value) in
        [(PrivacyState::Granted, "granted"), (PrivacyState::Provisional, "provisional"), (PrivacyState::Ephemeral, "ephemeral")]
    {
        let checks = of(state, Some(BANNERS));
        let c = check(&checks, "notification_authorization");
        assert_eq!((c.ok, &c.value), (Some(true), &json!(value)));
        assert_eq!(answer("ios", APP, &checks)["ready"], true, "{value}");
    }
    let denied = of(PrivacyState::Denied, Some(BANNERS));
    let never = ios(&Ios { settings: Ok(Authorization::NEVER_ASKED), ..simulator() });
    for (checks, value) in [(&denied, "denied"), (&never, "not_determined")] {
        let c = check(checks, "notification_authorization");
        assert_eq!((c.ok, &c.value), (Some(false), &json!(value)));
        assert!(c.hint.as_deref().is_some_and(|h| h.contains("`privacy grant notifications`")), "{c:?}");
    }
    assert_eq!(check(&never, "notification_settings").ok, Some(false));
    let unread = ios(&Ios { settings: Err("the store: not a property list".into()), ..simulator() });
    for name in ["notification_authorization", "notification_settings"] {
        let c = check(&unread, name);
        assert!(c.ok.is_none() && c.hint.as_deref().is_some_and(|h| h.contains("not a property list")), "{c:?}");
    }
}

#[test]
fn a_push_shows_only_with_alerts_on_somewhere() {
    let ok = |settings: Settings| {
        let checks = ios(&Ios { settings: Ok(Authorization { state: PrivacyState::Granted, settings: Some(settings) }), ..simulator() });
        check(&checks, "notification_settings").ok
    };
    assert_eq!(ok(Settings { badge: None, sound: None, ..BANNERS }), Some(true));
    assert_eq!((ok(Settings { alert: Some(false), ..BANNERS }), ok(Settings { alert: None, ..BANNERS })), (Some(false), Some(false)));
    let list_only = Settings { style: AlertStyle::None, lock_screen: Some(false), ..BANNERS };
    assert_eq!((ok(list_only), ok(Settings { notification_center: Some(false), ..list_only })), (Some(true), Some(false)));
}

#[test]
fn the_logs_filter_line_is_not_a_token() {
    let predicate = token_predicate(APP);
    let line = "2026-12-29 09:00:00.000 Df usernotificationsd[812:1f3] [com.apple.usernotificationsserver:Remote] [com.example.app] Sending received device token to 1 connections";
    let lines =
        vec![format!("Filtering the log data using \"{predicate}\""), "Timestamp               Ty Process[PID:TID]".into(), line.into()];
    assert_eq!(token_lines(lines, APP), [line]);
    assert!(token_lines(vec![line.into()], "com.example").is_empty());
}
