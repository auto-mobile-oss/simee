//! `simee-api-engine`'s `refuse_early::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::params::{
        button, crown_delta, display, need_bool, need_f64, need_str, opt_bool, opt_edge, opt_u64, pencil_request, pointer_request,
        remote_swipe_samples, scroll_params, str_param, swipe_samples, tap_samples, touch_sample,
    };
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::refuse_early::*;
    pub(super) use sim_core::duo::Display;
    pub(super) use sim_core::gesture::ScreenEdge;
    pub(super) use sim_core::ios_status_bar::StatusBar;
    pub(super) use sim_core::platform::Platform;
    pub(super) use std::time::Duration;
}
use of_source::*;

#[test]
fn a_status_bar_value_given_alone_is_applied_over_what_is_held() {
    let unset = StatusBar::default();
    let alone = |p: Value| status_bar_values(&p, &unset).expect("values");
    assert_eq!(alone(json!({"wifi_bars": 1})).wifi, Some((3, 1)));
    assert_eq!(alone(json!({"battery_level": 40})).battery, Some((0, 40)));
    let bars = alone(json!({"operator": "QA", "cellular_bars": 2}));
    assert_eq!((bars.cellular, bars.operator.as_deref(), bars.wifi), (Some((3, 2)), Some("QA"), None));
    assert_eq!(alone(json!({"operator": "QA"})).cellular, Some((3, 4)));
    // `simctl`'s own defaults: full bars, and "Carrier".
    let searching = alone(json!({"cellular_mode": "searching"}));
    assert_eq!((searching.cellular, searching.operator.as_deref()), (Some((1, 4)), Some("Carrier")));
    let failed = StatusBar { cellular: Some((2, 4)), operator: Some("No Service".into()), ..StatusBar::default() };
    let back = status_bar_values(&json!({"cellular_mode": "active"}), &failed).expect("values");
    assert_eq!((back.cellular, back.operator.as_deref()), (Some((3, 4)), Some("Carrier")));
    // The rest of the item stays as it was, the operator too.
    let held = StatusBar { cellular: Some((1, 4)), battery: Some((1, 55)), ..bars };
    let next = status_bar_values(&json!({"cellular_bars": 0, "battery_state": "charged"}), &held).expect("values");
    assert_eq!((next.cellular, next.operator.as_deref(), next.battery), (Some((1, 0)), Some("QA"), Some((2, 55))));
    assert_eq!((next.wifi, next.data_network), (None, None));
}

/// The numbers `simctl status_bar override` sets for each name (Xcode 27.2, #4850).
#[test]
fn status_bar_names_have_simctls_numbers() {
    use sim_core::debug::{BATTERY_STATES, DATA_NETWORKS, IOS_BATTERY_STATES, IOS_DATA_NETWORKS, IOS_RADIO_MODES, RADIO_MODES};
    let value = |p: Value| status_bar_values(&p, &StatusBar::default()).expect("values");
    assert_eq!(value(json!({"data_network": "5g"})).data_network, Some(11));
    assert_eq!(value(json!({"data_network": "3g"})).data_network, Some(6));
    assert_eq!(value(json!({"battery_state": "charging"})).battery, Some((1, 100)));
    assert_eq!(value(json!({"cellular_mode": "notSupported"})), value(json!({"cellular_mode": "not-supported"})), "simctl's spelling");
    for (names, table) in [(DATA_NETWORKS, IOS_DATA_NETWORKS), (RADIO_MODES, IOS_RADIO_MODES), (BATTERY_STATES, IOS_BATTERY_STATES)] {
        assert_eq!(names.len(), table.len());
        assert!(names.iter().all(|n| table.iter().any(|(t, _)| t == n)), "{names:?}");
    }
}

#[test]
fn a_status_bar_read_names_each_override_as_it_is_set() {
    let unset = StatusBar::default();
    let set = json!({"data_network": "lte", "wifi_mode": "active", "wifi_bars": 2, "battery_state": "charged", "battery_level": 80});
    let mut set = set;
    set["time"] = json!("9:41");
    let answer = status_bar_answer(&status_bar_values(&set, &unset).expect("values"));
    assert_eq!(answer, json!({"overridden": true, "overrides": set}));
    let none = status_bar_answer(&status_bar_values(&json!({}), &unset).expect("none"));
    assert_eq!(none, json!({"overridden": false, "overrides": {}}));
    assert!(crate::outputs::conforms(&crate::output_schema("status_bar").expect("schema"), &answer), "{answer}");
    assert_eq!(status_bar_read(&json!({"read": true})), Ok(true));
    assert_eq!(status_bar_read(&json!({"read": false, "time": "9:41"})), Ok(false));
    assert!(status_bar_read(&json!({"read": true, "wifi_bars": 1})).expect_err("both").contains("`wifi_bars`"));
}

#[test]
fn key_takes_a_usage_in_sixteen_bits_or_a_key_name() {
    assert_eq!(key_usage(&json!({"usage": 40})), Ok(0x28));
    assert_eq!(key_usage(&json!({"android_keycode": "ENTER"})), Ok(0x28));
    assert_eq!(key_usage(&json!({"android_keycode": "KEYCODE_A"})), Ok(0x04));
    let e = key_usage(&json!({"usage": 99999})).expect_err("17 bits");
    assert!(e.contains("16 bits"), "{e}");
    for bad in [json!({"android_keycode": 66}), json!({"android_keycode": "CTRL+C"})] {
        assert!(key_usage(&bad).expect_err("android's").contains("`android_keycode` is Android only"), "{bad}");
    }
    assert!(key_usage(&json!({"android_keycode": "HOME"})).expect_err("a button").contains("no key on an iOS keyboard"));
    assert!(key_usage(&json!({"android_keycode": "ENTER", "usage": 40})).is_err());
    assert!(key_usage(&json!({"android_keycode": "ENTER", "long_press": true})).is_err());
    assert!(key_usage(&json!({})).is_err());
}

#[test]
fn key_refuses_the_android_only_parameters_on_ios() {
    for name in ["modifiers", "long_press", "hold_ms"] {
        let e = refuse_android_key_params(&json!({"usage": 4, name: 1})).expect_err(name);
        assert!(e.contains(name) && e.contains("Android only"), "{e}");
    }
    assert!(refuse_android_key_params(&json!({"usage": 4, "hold_ms": null})).is_ok());
}

#[test]
fn launch_restarts_unless_restart_is_false() {
    assert_eq!(launch_restart(&json!({"bundle_id": "com.example"})), Ok(true));
    assert_eq!(launch_restart(&json!({"restart": null})), Ok(true));
    assert_eq!(launch_restart(&json!({"restart": true})), Ok(true));
    assert_eq!(launch_restart(&json!({"restart": false})), Ok(false));
    assert_eq!(launch_restart(&json!({"restart": "no"})), Err("`restart` must be true or false, not \"no\"".to_owned()));
    assert!(launch_restart(&json!({"restart": 0})).is_err());
}

#[test]
fn the_reader_needs_a_restart() {
    assert!(refuse_nav_reader_without_restart(true, true).is_ok());
    assert!(refuse_nav_reader_without_restart(false, false).is_ok());
    let err = refuse_nav_reader_without_restart(true, false).expect_err("refused");
    assert!(err.contains("restart") && err.contains("no report"), "{err}");
}

#[test]
fn ios_refuses_by_parameters_what_its_handlers_refuse() {
    let ios = |method: &str, p: Value| refuse(Platform::Ios, method, &p).expect_err(method);
    assert!(ios("tap", json!({"x": 1})).contains("`tap` needs `x`, `y` in pixels, or `selector`"));
    assert!(ios("tap", json!({"x": 1, "y": 2, "backend": "stock"})).contains("takes no `backend`"));
    assert!(ios("type", json!({"text": "a", "mode": "keys"})).contains("`mode` (other than auto) is Android's"));
    assert!(ios("type", json!({"text": "a", "backend": "stock"})).contains("no stock path on iOS"));
    assert!(ios("type", json!({})).contains("missing string parameter `text`"));
    assert!(ios("select", json!({"extent": "galaxy"})).contains("galaxy"));
    assert!(ios("key", json!({"usage": 4, "hold_ms": 5})).contains("Android only"));
    assert!(ios("uninstall", json!({})).contains("`bundle_id`"));
    assert!(ios("launch", json!({"bundle_id": "a", "activity": ".Main"})).contains("for Android devices only"));
    assert!(ios("launch", json!({"bundle_id": "a", "nav_reader": true, "restart": false})).contains("`nav_reader` needs `restart`"));
    assert!(ios("open_url", json!({"url": "https://x", "route": "app"})).contains("needs `bundle_id`"));
    assert!(ios("open_url", json!({"url": "https://x", "route": "moon"})).contains("unknown route"));
    assert!(ios("swipe", json!({"x1": 1, "y1": 1, "x2": 2, "y2": 2, "display": "carplay", "edge": "left"})).contains("not CarPlay's"));
    assert!(ios("pinch", json!({"display": "carplay"})).contains("not CarPlay's"));
    for (method, mut p) in [("tap", json!({"x": 1, "y": 1})), ("swipe", json!({"x1": 1, "y1": 1, "x2": 2, "y2": 2})), ("pinch", json!({}))]
    {
        p["display"] = json!("external");
        assert!(ios(method, p).contains("takes no touches"), "{method}");
    }
    // A good call is not refused, and a method nothing lists decides after the unpark.
    assert_eq!(refuse(Platform::Ios, "tap", &json!({"x": 1, "y": 2})), Ok(()));
    assert_eq!(refuse(Platform::Ios, "launch", &json!({"bundle_id": "a"})), Ok(()));
    assert_eq!(refuse(Platform::Ios, "launch", &json!({"bundle_id": "a", "backend": "stock"})), Ok(()));
    assert_eq!(refuse(Platform::Ios, "exec", &json!({"program": "/bin/ls"})), Ok(()));
    assert_eq!(refuse(Platform::Ios, "apps", &json!({"all": "yes"})), Ok(()));
}

/// What `method` is refused for before an unpark on an Android device.
fn android(method: &str, p: Value) -> Result<(), String> {
    refuse(Platform::Android, method, &p)
}

#[test]
fn android_refuses_the_calls_its_handlers_refuse_by_parameters_and_nothing_valid() {
    let refused = |method: &str, p: Value| android(method, p).expect_err(method);
    // `crash_reports`: the app's name and the wait.
    assert!(refused("crash_reports", json!({"bundle_id": "not a package"})).contains("package"));
    assert!(refused("crash_reports", json!({"wait_ms": -1})).contains("`wait_ms` must be a whole number"));
    assert_eq!(android("crash_reports", json!({"bundle_id": "com.example.app", "wait_ms": 500})), Ok(()));
    assert!(refused("crash_reports", json!({"details": 1})).contains("`details` must be true or false"));
    assert_eq!(android("crash_reports", json!({"details": true})), Ok(()));
    // `failures_watch`: the app's name, the cursor, the wait.
    assert!(refused("failures_watch", json!({"bundle_id": "not a package"})).contains("package"));
    assert!(refused("failures_watch", json!({"cursor": "nope"})).contains("`cursor`"));
    assert!(refused("failures_watch", json!({"wait_ms": "soon"})).contains("`wait_ms` must be a whole number"));
    for ok in [
        json!({}),
        json!({"bundle_id": "com.example.app"}),
        json!({"package": "com.example.app", "wait_ms": 500}),
        json!({"wait_ms": null}),
    ] {
        assert_eq!(android("failures_watch", ok.clone()), Ok(()), "{ok}");
    }
    // `logs_watch`: the same, and the filters of `logs`.
    assert!(refused("logs_watch", json!({"cursor": "nope"})).contains("`cursor`"));
    assert!(refused("logs_watch", json!({"wait_ms": -1})).contains("`wait_ms` must be a whole number"));
    assert!(refused("logs_watch", json!({"predicate": "x"})).contains("iOS log predicate"));
    for ok in [json!({}), json!({"wait_ms": 100}), json!({"bundle_id": "com.example.app", "tag": "T"})] {
        assert_eq!(android("logs_watch", ok.clone()), Ok(()), "{ok}");
    }
    // `port_reverse`: the action and its ports.
    assert!(refused("port_reverse", json!({"device_port": 0})).contains("TCP port from 1 to 65535"));
    assert!(refused("port_reverse", json!({"action": "list", "device_port": 80})).contains("list takes no ports"));
    assert!(refused("port_reverse", json!({"action": "add"})).contains("add needs `device_port`"));
    assert!(refused("port_reverse", json!({"action": "remove"})).contains("remove needs `device_port`"));
    assert!(
        refused("port_reverse", json!({"action": "remove", "device_port": 1, "host_port": 2})).contains("remove takes `device_port` only")
    );
    assert!(refused("port_reverse", json!({"action": "swap"})).contains("takes add, list or remove"));
    for ok in [
        json!({}),
        json!({"action": "list"}),
        json!({"action": "add", "device_port": 8080}),
        json!({"action": "add", "device_port": 8080, "host_port": 9090}),
        json!({"action": "remove", "device_port": 8080, "host_port": null}),
    ] {
        assert_eq!(android("port_reverse", ok.clone()), Ok(()), "{ok}");
    }
    // `vehicle`: the value; the area is read only off a head unit, so a bad one isn't refused here.
    assert!(refused("vehicle", json!({"property": "gear", "value": {"a": 1}})).contains("`value` must be"));
    for ok in [
        json!({}),
        json!({"property": "speed", "value": 12.5}),
        json!({"property": "gear", "value": "drive", "area_id": true}),
        json!({"property": "p", "value": [1, 2.5]}),
    ] {
        assert_eq!(android("vehicle", ok.clone()), Ok(()), "{ok}");
    }
    // `wear` and `window_mode` read their request in the stock path: `backend: native` never does.
    assert!(refused("wear", json!({"ambient": "dim"})).contains("`ambient` is `on` or `off`"));
    assert!(refused("wear", json!({"ambient": "dim", "backend": "stock"})).contains("`ambient`"));
    assert!(refused("window_mode", json!({"task": 1})).contains("missing string parameter `mode`"));
    assert!(refused("window_mode", json!({"task": 1, "mode": "tiled", "backend": "auto"})).contains("tiled"));
    for (method, bad) in [("wear", json!({"ambient": "dim"})), ("window_mode", json!({"mode": "tiled"}))] {
        let mut native = bad.clone();
        native["backend"] = json!("native");
        assert_eq!(android(method, native), Ok(()), "{method} native");
    }
    for ok in [json!({"ambient": "on"}), json!({"ambient": "off", "backend": "stock"}), json!({"surface": "tile", "id": "com.a/.T"})] {
        assert_eq!(android("wear", ok.clone()), Ok(()), "{ok}");
    }
    for ok in [json!({"task": 12, "mode": "fullscreen"}), json!({"bundle_id": "com.a", "mode": "pip", "backend": "stock"})] {
        assert_eq!(android("window_mode", ok.clone()), Ok(()), "{ok}");
    }
    // `button`: stock's command may refuse what native presses, so only `backend: stock` reads it.
    assert!(refused("button", json!({})).contains("`button`"));
    assert!(refused("button", json!({"button": "teleport"})).contains("unknown button"));
    assert!(refused("button", json!({"button": "teleport", "backend": "stock"})).contains("unknown button"));
    for backend in [json!(null), json!("auto"), json!("native"), json!("stock")] {
        for button in ["home", "back", "power"] {
            let ok = json!({"button": button, "hold_ms": 300, "backend": backend});
            assert_eq!(android("button", ok.clone()), Ok(()), "{ok}");
        }
    }
    // `fold`: a request with one of its three forms, its angle in the hinge's range.
    assert!(refused("fold", json!({})).contains("give `folded`"));
    assert!(refused("fold", json!({"angle": 400})).contains("outside 0-360"));
    assert!(refused("fold", json!({"posture": "sideways"})).contains("unknown posture `sideways`"));
    assert!(refused("fold", json!({"folded": "yes"})).contains("`folded`"));
    for ok in [
        json!({"folded": true}),
        json!({"folded": false, "angle": 999}),
        json!({"angle": 0}),
        json!({"angle": 360}),
        json!({"posture": "tent"}),
        json!({"angle": null, "posture": "closed"}),
    ] {
        assert_eq!(android("fold", ok.clone()), Ok(()), "{ok}");
    }
    // `clone`.
    assert!(refused("clone", json!({})).contains("missing string parameter `name`"));
    assert_eq!(android("clone", json!({"name": "copy"})), Ok(()));
}

#[test]
fn android_certificates_db_and_files_are_refused_by_parameters_alone() {
    let refused = |method: &str, p: Value| android(method, p).expect_err(method);
    assert!(refused("cert_install", json!({})).contains("`pem`"));
    assert!(refused("cert_install", json!({"pem": "x"})).contains("not a certificate"));
    assert!(refused("cert_remove", json!({})).contains("`fingerprint`"));
    assert!(refused("cert_remove", json!({"fingerprint": "zz"})).contains("isn't a SHA-256 fingerprint"));
    assert_eq!(android("cert_remove", json!({"fingerprint": "ab:cd:ef:01:23:45:67:89"})), Ok(()));
    assert_eq!(android("cert_remove", json!({"fingerprint": "ABCDEF0123456789"})), Ok(()));

    let app = json!({"bundle_id": "com.example.app"});
    let with = |extra: Value| {
        let mut p = app.clone();
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        p
    };
    assert!(refused("db_list", json!({})).contains("`bundle_id`"));
    assert!(refused("db_tables", with(json!({}))).contains("`path`"));
    assert!(refused("db_tables", with(json!({"path": "a.db", "snapshot": "yes"}))).contains("`snapshot`"));
    assert!(refused("db_query", with(json!({"path": "a.db", "sql": ""}))).contains("`sql` is empty"));
    assert!(refused("db_query", with(json!({"path": "a.db", "sql": ".tables"}))).contains("dot-commands"));
    assert!(refused("db_query", with(json!({"path": "a.db", "sql": "select 1", "limit": 0}))).contains("`limit`"));
    assert!(refused("db_query", with(json!({"path": "a.db", "sql": "select 1", "params": [1]}))).contains("`params` must be an object"));
    assert!(refused("db_query", with(json!({"path": "a.db", "sql": "select 1", "if_changed": 3}))).contains("`if_changed`"));
    assert!(refused("db_query", with(json!({"sql": "select 1"}))).contains("`path`"));
    assert!(
        refused("db_exec", with(json!({"path": "a.db", "sql": "delete from t", "snapshot": true}))).contains("`snapshot` is for reads")
    );
    assert!(refused("db_exec", with(json!({"path": "a.db", "sql": "x", "root": true}))).contains("`root` reads a copy"));
    assert!(refused("db_query", json!({"package": "a.b", "bundle_id": "a.b", "path": "a.db", "sql": "x"})).contains("not both"));
    for ok in [
        ("db_list", with(json!({}))),
        ("db_list", json!({"package": "com.example.app"})),
        ("db_tables", with(json!({"path": "databases/a.db", "snapshot": true}))),
        (
            "db_query",
            with(json!({"path": "a.db", "sql": "select ?1", "params": {"1": 2}, "limit": 5, "if_changed": "tok", "snapshot": false})),
        ),
        // `root` makes the read a snapshot, whatever `snapshot` said.
        ("db_query", with(json!({"path": "a.db", "sql": "select 1", "root": true, "snapshot": "yes"}))),
        ("db_tables", with(json!({"path": "a.db", "root": true, "snapshot": "yes"}))),
        ("db_exec", with(json!({"path": "a.db", "sql": "delete from t", "stop_app": true, "root": false}))),
    ] {
        assert_eq!(android(ok.0, ok.1.clone()), Ok(()), "{} {}", ok.0, ok.1);
    }

    assert!(refused("ls", json!({"path": "etc"})).contains("outside every app container"));
    assert!(refused("ls", json!({"root": "yes"})).contains("`root`"));
    assert!(refused("read", json!({})).contains("`path`"));
    assert!(refused("read", json!({"path": "data/data/com.a.b/../x"})).contains("escapes the container"));
    assert!(refused("write", json!({"path": "data/data/com.a.b/f"})).contains("give `text` or `base64`"));
    assert!(refused("write", json!({"path": "data/data/com.a.b/f", "base64": "!!"})).contains("Invalid"));
    assert!(refused("write", json!({"path": "data/data/com.a.b", "text": "x"})).contains("is the container itself"));
    assert!(refused("write", json!({"path": "data/app/com.a.b-1/base.apk", "text": "x"})).contains("read only"));
    assert!(refused("rm", json!({"path": "data/data/com.a.b/"})).contains("refusing to remove the whole container"));
    assert!(refused("du", json!({"path": "sdcard"})).contains("outside every app container"));
    assert!(
        refused("clear_container", json!({"path": "data/data/com.a.b/cache", "pm_clear": true}))
            .contains("`pm_clear` clears an app's whole data dir")
    );
    assert!(refused("clear_container", json!({"path": "data/data/com.a.b", "pm_clear": "yes"})).contains("`pm_clear`"));
    for ok in [
        ("ls", json!({})),
        ("ls", json!({"path": ""})),
        ("ls", json!({"path": "data/data/com.a.b/files", "root": true})),
        ("du", json!({"path": "sdcard/Android/data/com.a.b"})),
        ("du", json!({})),
        ("read", json!({"path": "data/app/com.a.b-1/base.apk"})),
        ("write", json!({"path": "data/data/com.a.b/f", "text": "x"})),
        ("write", json!({"path": "data/data/com.a.b/f", "base64": "eA=="})),
        ("write", json!({"path": "data/user/10/com.a.b/f", "text": "", "base64": "!!"})),
        ("rm", json!({"path": "data/data/com.a.b/f"})),
        ("clear_container", json!({"path": "data/data/com.a.b/cache"})),
        ("clear_container", json!({"path": "data/user/0/com.a.b", "pm_clear": true})),
    ] {
        assert_eq!(android(ok.0, ok.1.clone()), Ok(()), "{} {}", ok.0, ok.1);
    }
}

#[test]
fn ios_refuses_certificates_db_files_and_clone_by_parameters_alone() {
    let ios = |method: &str, p: Value| refuse(Platform::Ios, method, &p);
    let refused = |method: &str, p: Value| ios(method, p).expect_err(method);
    assert!(refused("clone", json!({})).contains("missing string parameter `name`"));
    assert!(refused("cert_install", json!({})).contains("`pem`"));
    assert!(refused("cert_remove", json!({})).contains("`fingerprint`"));
    assert!(refused("logs_watch", json!({"cursor": 3})).contains("cursor"));
    assert!(refused("crash_reports", json!({"wait_ms": "soon"})).contains("`wait_ms` must be a whole number"));
    assert!(refused("crash_reports", json!({"bundle_id": 3})).contains("`bundle_id` must be a string"));
    assert!(refused("crash_reports", json!({"details": "yes"})).contains("`details` must be true or false"));
    assert!(refused("failures_watch", json!({"cursor": "f2||"})).contains("iOS `failures_watch`"));
    assert!(refused("read", json!({})).contains("`path`"));
    assert!(refused("rm", json!({})).contains("`path`"));
    assert!(refused("clear_container", json!({})).contains("`path`"));
    assert!(refused("clear_container", json!({"path": "Containers/Data/x", "bundle_id": "a.b"})).contains("not both"));
    assert!(refused("write", json!({"path": "a"})).contains("give `text` or `base64`"));
    assert!(refused("db_list", json!({"bundle_id": "a.b", "root": true})).contains("`root` is Android's"));
    assert!(
        refused("db_exec", json!({"bundle_id": "a.b", "path": "a.db", "sql": "x", "stop_app": true})).contains("`stop_app` is Android's")
    );
    assert!(refused("db_query", json!({"bundle_id": "a.b", "path": "a.db", "sql": "x", "limit": 0})).contains("`limit`"));
    for ok in [
        ("clone", json!({"name": "copy"})),
        ("logs_watch", json!({})),
        ("logs_watch", json!({"wait_ms": 100})),
        ("read", json!({"path": "Documents/a"})),
        ("write", json!({"path": "Documents/a", "text": "x"})),
        ("write", json!({"path": "Documents/a", "base64": "eA=="})),
        ("rm", json!({"path": "Documents/a"})),
        ("clear_container", json!({"path": "Containers/Data/x"})),
        ("clear_container", json!({"bundle_id": "a.b"})),
        ("db_list", json!({"bundle_id": "a.b", "root": false})),
        ("db_tables", json!({"bundle_id": "a.b", "path": "a.db", "snapshot": true})),
        ("db_query", json!({"bundle_id": "a.b", "path": "a.db", "sql": "select 1", "params": {"x": 1}, "limit": 2})),
        ("db_exec", json!({"bundle_id": "a.b", "path": "a.db", "sql": "delete from t", "stop_app": false})),
    ] {
        assert_eq!(ios(ok.0, ok.1.clone()), Ok(()), "{} {}", ok.0, ok.1);
    }
}

/// iOS's `notification_post` is a push (#2471): the title and text as an alert, an app to send
/// it to, and none of what only Android's post has.
#[test]
fn an_ios_post_is_a_push_with_the_title_and_text() {
    let (payload, app) = (json!({"aps": {"alert": {"title": "T", "body": "hi"}}}), "com.example.app");
    assert_eq!(post_request(&json!({"text": "hi", "title": "T", "bundle_id": app, "tag": null})), Ok((payload, app)));
    let plain = post_request(&json!({"text": "hi", "bundle_id": app})).expect("no title").0;
    assert_eq!(plain, json!({"aps": {"alert": {"body": "hi"}}}));
    assert!(post_request(&json!({"text": "hi"})).expect_err("no app").contains("bundle_id"));
    assert!(post_request(&json!({"text": " ", "bundle_id": app})).expect_err("no text").contains("`text`"));
    for key in ["tag", "picture", "channel", "importance", "actions"] {
        let e = post_request(&json!({"text": "hi", "bundle_id": app, key: "x"})).expect_err(key);
        assert!(e.starts_with("unsupported: ") && e.contains(key), "{e}");
    }
}

/// The unparking methods that take parameters their handler may refuse, with the platforms they
/// are on: what the table test below sorts.
fn unparking_with_parameters() -> Vec<(&'static str, &'static [Platform])> {
    crate::METHODS
        .iter()
        .map(|(m, ..)| *m)
        .filter(|m| sim_core::park::before(m).reaches())
        .filter(|m| {
            let props =
                crate::schema::input_schema(m).and_then(|s| s["properties"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()));
            // `backend` is refused before the park decision (`call_untraced`), and `device`, `set`
            // and `platform` only name the device.
            props.unwrap_or_default().iter().any(|k| !matches!(k.as_str(), "device" | "set" | "platform" | "backend"))
        })
        .map(|m| (m, crate::platforms(m)))
        .collect()
}

/// Methods whose parameter-only refusals are still made after the unpark (a baseline that only
/// shrinks: `refuse_early_later.txt`).
fn later() -> Vec<&'static str> {
    sim_api_engine::SOURCE_REFUSE_EARLY_LATER_TXT
        .lines()
        .filter_map(|l| Some(l.split('#').next()?.trim()).filter(|n| !n.is_empty()))
        .collect()
}

#[test]
fn every_unparking_method_with_parameters_is_checked_early_or_listed_as_later() {
    let later = later();
    let unsorted: Vec<&str> = unparking_with_parameters()
        .into_iter()
        .filter(|(m, platforms)| !platforms.iter().all(|pl| covered(*pl, m)) && !later.contains(m))
        .map(|(m, _)| m)
        .collect();
    assert!(
        unsorted.is_empty(),
        "these methods wake a parked device and take parameters, but no table makes their parameter refusals before the unpark: \
         a call simee refuses for its parameters must leave a parked device parked (#4541). List each in `android::EARLY` / \
         `refuse_early::IOS` (with its handler reading the same function), or, if it needs the device to refuse anything, add it \
         to `refuse_early_later.txt` with the reason in your PR: {unsorted:?}"
    );
    // The list only shrinks: a method now covered, or no longer a method that wakes a device, goes.
    let known = unparking_with_parameters();
    let stale: Vec<&str> = later
        .iter()
        .copied()
        .filter(|m| known.iter().find(|(k, _)| k == m).is_none_or(|(k, platforms)| platforms.iter().all(|pl| covered(*pl, k))))
        .collect();
    assert!(stale.is_empty(), "delete these from `refuse_early_later.txt`: they are checked early now, or not a device method: {stale:?}");
    let mut sorted = later.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, later, "keep `refuse_early_later.txt` sorted");
}

#[test]
fn a_valid_call_of_a_method_no_table_lists_is_never_refused_early() {
    // `observe` takes `display: all`, `sdk_events` both names of the app; neither reaches
    // the Android header checks (`params::display`, `package_alias`).
    let odd = json!({"display": "all", "bundle_id": "a.b", "package": "c.d"});
    for (m, ..) in crate::METHODS {
        for platform in [Platform::Android, Platform::Ios] {
            if !covered(platform, m) {
                assert_eq!(refuse(platform, m, &odd), Ok(()), "{platform:?} {m}");
            }
        }
    }
    for m in ["observe", "watch"] {
        assert_eq!(refuse(Platform::Android, m, &json!({"display": "all"})), Ok(()), "{m}");
        assert_eq!(refuse(Platform::Android, m, &json!({"display": "outer"})), Ok(()), "{m}");
    }
    assert_eq!(refuse(Platform::Android, "sdk_events", &json!({"bundle_id": "a.b", "package": "c.d"})), Ok(()));
}

#[test]
fn what_the_tables_list_is_a_method_that_wakes_a_device() {
    for (platform, methods) in [
        (Platform::Android, crate::android::EARLY.iter().map(|(m, _)| *m).collect::<Vec<_>>()),
        (Platform::Ios, IOS.iter().map(|(m, _)| *m).collect::<Vec<_>>()),
    ] {
        for m in methods {
            assert!(sim_core::park::before(m).reaches(), "{platform:?} {m}: `refuse` runs only before an unpark");
            assert!(crate::platforms(m).contains(&platform), "{platform:?} {m}: not a method of this platform");
        }
    }
}
