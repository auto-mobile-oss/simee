use super::*;

fn t(method: &str, platform: &str, p: Value) -> Option<Value> {
    target(method, &p, &json!({"device": "d", "platform": platform}))
}

#[test]
fn only_a_call_that_changes_something_has_a_target() {
    for (method, p) in [
        ("locale", json!({"setting": "language"})),
        ("privacy", json!({"action": "read", "bundle_id": "com.a"})),
        ("system", json!({})),
        ("system", json!({"brightness": 3})),
        ("display_profile", json!({})),
        ("app_links", json!({"action": "get", "bundle_id": "com.a"})),
        ("location", json!({"latitude": 1, "longitude": 2})),
    ] {
        assert_eq!(t(method, "android", p.clone()), None, "{method} {p}");
    }
    let locale = t("locale", "android", json!({"setting": "locale", "value": "fr-FR"})).expect("set");
    assert_eq!((&locale["group"], &locale["setting"]), (&json!("locale"), &json!("language")), "Android has one list for both");
    assert_eq!(t("locale", "ios", json!({"setting": "locale", "reset": true})).expect("reset")["setting"], "locale");
    assert_eq!(t("status_bar", "ios", json!({"read": true})), None, "a read changes nothing");
    assert_eq!(t("status_bar", "ios", json!({"time": "9:41"})).expect("set")["group"], "status_bar");
    assert_eq!(t("clear_status_bar", "ios", json!({})).expect("clear")["group"], "status_bar");
    let links = |platform| t("app_links", platform, json!({"action": "reset", "bundle_id": "com.a"})).expect("reset")["user"].clone();
    assert_eq!((links("android"), links("ios")), (json!(0), Value::Null), "pm prints a selection only for a named user");
    let q = on(Some("stock"), &json!({"device": "d", "group": "privacy", "services": {}}), json!({"action": "read"}));
    assert_eq!(q, json!({"device": "d", "backend": "stock", "action": "read"}));
}

#[test]
fn a_status_bar_already_in_demo_mode_is_a_prior_nothing_can_put_back() {
    let on = |v: Option<&str>| lost(&facet("status_bar", DEMO, v.map(str::to_owned)));
    assert!(matches!(on(Some("on")), Some(Prior::Unobservable(_))));
    assert_eq!(on(None), None);
}

fn conditions(latency: u32, proxy: bool, injected: bool) -> Value {
    let profile = sim_netshape::Profile { latency_ms: latency, ..Default::default() };
    json!({"profile": profile, "proxy": proxy, "injected": injected})
}

#[test]
fn the_network_goes_back_without_ending_an_inspection() {
    let names = |calls: &[(&'static str, Value)]| calls.iter().map(|(m, _)| *m).collect::<Vec<_>>();
    let none = conditions(0, false, false);
    let calls = network_calls(&conditions(100, true, true), &none, false, true);
    assert_eq!(names(&calls), ["network_clear"]);
    // An earlier shaping goes back over the cleared one; its proxy was there already.
    let calls = network_calls(&conditions(100, true, true), &conditions(50, true, false), false, true);
    assert_eq!(names(&calls), ["network_clear", "network_shape"]);
    assert_eq!((&calls[1].1["latency_ms"], &calls[1].1["proxy"], &calls[1].1["inject"]), (&json!(50), &json!(true), &json!(false)));
    let calls = network_calls(&conditions(100, true, false), &none, true, true);
    assert_eq!(names(&calls), ["network_shape"], "network_clear would end the inspection");
    assert_eq!((&calls[0].1["latency_ms"], &calls[0].1["proxy"], &calls[0].1["rules"]), (&json!(0), &json!(true), &json!([])));
    // Android shapes in the emulator: none of iOS's parameters, which it refuses.
    let calls = network_calls(&conditions(100, false, false), &none, false, false);
    assert_eq!(calls, [("network_shape", json!({"offline": false, "latency_ms": 0, "down_kbps": 0, "up_kbps": 0, "loss_pct": 0}))]);
}

/// The same `fail` for another app, or from before a clear, is asked for again: `network_shape`
/// starts from an empty profile then (#4969).
#[test]
fn an_apps_failing_calls_go_back_to_that_app() {
    let failing = |app: Option<&str>, injected: bool| {
        let profile = sim_netshape::Profile { bundle_id: app.map(str::to_owned), ..Default::default() };
        json!({"profile": profile, "proxy": false, "injected": injected, "fail": {"kind": "dns"}})
    };
    // A proxy set since is cleared first, and the profile with it.
    let mut proxied = failing(None, true);
    proxied["proxy"] = json!(true);
    for (now, back) in [
        (failing(Some("com.b"), true), failing(Some("com.a"), true)),
        (failing(None, true), failing(Some("com.a"), true)),
        (failing(Some("com.b"), true), failing(None, true)),
        (proxied, failing(None, true)),
    ] {
        let calls = network_calls(&now, &back, false, true);
        let (method, shape) = calls.last().expect("a call");
        assert_eq!((*method, &shape["fail"]["kind"], &shape["bundle_id"]), ("network_shape", &json!("dns"), &back["profile"]["bundle_id"]));
    }
    let same = network_calls(&failing(Some("com.a"), true), &failing(Some("com.a"), true), false, true);
    assert_eq!(same[0].1.get("fail"), None, "still in force, with what it has counted");
}

/// A profile for an app that can't have it back still ends the one in force (#5013).
#[test]
fn a_network_that_cannot_go_back_to_an_app_is_left_unshaped() {
    let shape = || vec![("network_shape", json!({"bundle_id": "com.a", "offline": true}))];
    let run_for = |why: &str, app: Option<&str>, inspecting: bool, fails: &[usize]| {
        let mut made = Vec::new();
        let got = put_network(shape(), app, inspecting, |method, p| {
            made.push((method.to_owned(), p));
            if fails.contains(&made.len()) { Err(format!("refused {}: `com.a` {why}", made.len())) } else { Ok(()) }
        });
        (got, made)
    };
    let run = |app, inspecting, fails: &[usize]| run_for(NOT_INSTALLED, app, inspecting, fails);
    let (got, made) = run(Some("com.a"), false, &[]);
    assert_eq!((got, made.len()), (Ok(()), 1));
    let (got, made) = run(Some("com.a"), false, &[1]);
    assert_eq!(made[1], ("network_clear".into(), json!({})));
    let e = got.expect_err("refused");
    assert!(e.contains("no longer shaped") && e.contains("`com.a`") && e.contains("refused 1"), "{e}");
    // An inspection goes on: its proxy stays, with nothing shaped.
    let (_, made) = run(Some("com.a"), true, &[1]);
    assert_eq!((made[1].0.as_str(), &made[1].1["preset"], &made[1].1["proxy"]), ("network_shape", &json!("none"), &json!(true)));
    let e = run(Some("com.a"), false, &[1, 2]).0.expect_err("both refused");
    assert!(e.contains("refused 1") && e.contains("refused 2"), "{e}");
    // One that may work the next time is left for it.
    let (got, made) = run_for("timed out", Some("com.a"), false, &[1]);
    assert_eq!((got, made.len()), (Err("refused 1: `com.a` timed out".into()), 1));
    // The whole device's: as before.
    let (got, made) = run(None, false, &[1]);
    assert!(got.expect_err("refused").starts_with("refused 1") && made.len() == 1);
}

#[test]
fn privacy_states_become_facets_and_the_calls_that_put_them_back() {
    let read = json!({"states": {"camera": {"state": "denied"}, "photos": {"state": "granted", "via": "kTCCServiceAll"}}});
    let names: Vec<_> = privacy_facets(&read, "com.a").into_iter().map(|f| (f.kind, f.prior)).collect();
    let value = |v: &str| Prior::Value(v.into());
    assert_eq!(
        names,
        [("privacy:camera".into(), value("denied")), ("privacy:photos".into(), value("granted")), (ALL.into(), value("granted"))]
    );
    // An app below API 23 holds its permissions at install: its app-ops say what was changed.
    let legacy = json!({"target_sdk": 22, "permissions": {"android.permission.CAMERA": true}, "app_ops": {"CAMERA": "ignore"},
        "states": {"android.permission.CAMERA": {"state": "granted"}}});
    let facets = privacy_facets(&legacy, "com.a");
    assert_eq!((facets.len(), facets[0].kind.as_str(), &facets[0].prior), (1, "privacy:op:android.permission.CAMERA", &value("ignore")));
    assert_eq!(privacy_call("camera", Some("not_determined")), Some(("camera", "reset")));
    assert_eq!(privacy_call("camera", Some("ignore")), Some(("camera", "deny")));
    assert_eq!(privacy_call("location-always", Some("limited")), Some(("location", "grant")));
    assert_eq!((privacy_call("camera", None), privacy_call("kTCCServicePasteboard", Some("limited"))), (None, None));
}

#[test]
fn app_links_go_back_by_state_and_by_user_selection() {
    let links = |state: &str, enabled: Value, disabled: Value| {
        links_value(&json!({"domains": [{"domain": "a.test", "state": state}, {"domain": "b.test", "state": "none"}],
            "users": [{"user": 0, "enabled": enabled, "disabled": disabled}]}))
    };
    let back = links("verified", json!([]), json!(["a.test", "b.test"]));
    let now = links("denied", json!(["b.test"]), json!(["a.test"]));
    assert!(unsettable(&now, &back).is_empty());
    assert_eq!(
        links_calls(&now, &back, false),
        [
            json!({"action": "set", "domains": ["a.test"], "state": "verified"}),
            json!({"action": "set", "domains": ["b.test"], "state": "unselected", "user": 0}),
        ]
    );
    let code = links("1024", json!([]), json!([]));
    assert_eq!(unsettable(&now, &code), ["a.test"], "a verifier's own code can't be set");
    assert!(unsettable(&code, &code).is_empty());
    // iOS: only what simee overrode is set; swcd checks the rest again after the reset.
    let ios = |state: &str, over: bool| {
        links_value(&json!({"domains": [{"domain": "a.test", "state": state, "override": over},
            {"domain": "later.test", "state": "none", "registered": false}], "users": []}))
    };
    assert_eq!(links_calls(&ios("none", false), &ios("verified", false), true), Vec::<Value>::new());
    assert_eq!(
        links_calls(&ios("none", false), &ios("verified", true), true),
        [json!({"action": "set", "domains": ["a.test"], "state": "verified"})]
    );
    let built_in = |state: &str| {
        links_value(&json!({"domains": [{"domain": "a.test", "state": state, "override": false, "last_checked": null}], "users": []}))
    };
    assert_eq!(links_calls(&built_in("none"), &built_in("verified"), true).len(), 1, "a system app's state isn't swcd's to check again");
    assert!(ios("none", false)["domains"].get("later.test").is_none(), "not registered yet");
}
