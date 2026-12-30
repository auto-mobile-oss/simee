//! The launchd profile an open boots a simulator with (#6186): its golden's, or the one it names.

use super::*;

/// A host with the golden `golden-17`, whose record says `profile`, and the `clones` of it that are off.
fn host(profile: Value, clones: &[&str]) -> Fake {
    let mut t = Fake::new(&[("GOLD", "Shutdown")]);
    t.devices.extend(clones.iter().map(|id| ((*id).to_owned(), "Shutdown")));
    t.platform = "ios";
    t.goldens = json!([{"udid": "GOLD", "name": "golden-17", "valid": true, "profile": profile}]);
    t
}

fn on_golden(profile: Option<&str>) -> Value {
    json!({"requirements": {"platform": "ios", "state": "golden-17"}, "profile": profile})
}

/// The one `boot` since `calls` was cleared is exactly this.
fn assert_boot(t: &Fake, out: &Value, profile: Option<&str>) {
    let mut want = json!({"device": out["device"], "owner": out["lease"]["owner"], "timeout_s": 600, "ready": "ui"});
    if let Some(profile) = profile {
        want["profile"] = json!(profile);
    }
    assert_eq!(t.called("boot"), [&want]);
}

fn said(out: &Value) -> &Value {
    &out["receipt"]["acquisition"]["profile"]
}

/// Closes the session and leaves its device off, with the calls forgotten.
fn close_and_stop(t: &mut Fake, dir: &Path, out: &Value) -> String {
    let now = t.clock.get();
    close(t, dir, &json!({"session": out["session"]}), now).expect("closes");
    let device = out["device"].as_str().expect("device").to_owned();
    t.devices.insert(device.clone(), "Shutdown");
    t.calls.clear();
    device
}

#[test]
fn a_clone_boots_with_its_goldens_profile_again_after_a_reset_and_a_restart() {
    let dir = state_dir("profile-golden");
    let mut t = host(json!("slim"), &[]);
    let first = t.open(&dir, &on_golden(None)).expect("opens");
    assert_eq!(first["created"], true);
    assert_boot(&t, &first, Some("slim"));
    assert_eq!(said(&first), &json!({"name": "slim", "from": "golden"}));
    let device = close_and_stop(&mut t, &dir, &first);

    let second = t.open(&dir, &on_golden(None)).expect("the clone again");
    assert_eq!((&second["device"], second.get("created")), (&json!(device), None));
    assert_boot(&t, &second, Some("slim"));
    assert_eq!((t.called("reset")[0]["action"].as_str(), t.called("profile").len()), (Some("apply"), 0));
    assert_eq!(said(&second), &json!({"name": "slim", "from": "golden"}));
    close_and_stop(&mut t, &dir, &second);

    // A new process: only the state directory is left of the one before.
    let mut after = host(json!("slim"), &[&device]);
    let third = after.open(&dir, &on_golden(None)).expect("the clone again");
    assert_eq!(third["device"], json!(device));
    assert_boot(&after, &third, Some("slim"));
    assert_eq!(after.called("reset")[0]["action"], "apply");
    let listed = list(&mut after, &dir, &json!({}), 1_000).expect("lists");
    assert_eq!(said(&listed["sessions"][0]), &json!({"name": "slim", "from": "golden"}), "it is in the session's record");
}

#[test]
fn an_open_names_another_profile_or_none() {
    for (asked, sent) in [("automobile", Some("automobile")), ("none", None)] {
        let dir = state_dir(&format!("profile-{asked}"));
        let mut t = host(json!("slim"), &[]);
        let out = t.open(&dir, &on_golden(Some(asked))).expect("opens");
        assert_boot(&t, &out, sent);
        assert_eq!(said(&out), &json!({"name": asked, "from": "request"}));
        // The next one names nothing and gets the golden's, after a restart too.
        let device = close_and_stop(&mut t, &dir, &out);
        let mut after = host(json!("slim"), &[&device]);
        let next = after.open(&dir, &on_golden(None)).expect("opens again");
        assert_boot(&after, &next, Some("slim"));
        let undone: Vec<&Value> = after.called("profile").iter().map(|p| &p["name"]).collect();
        assert_eq!(undone, sent.map(|s| json!(s)).iter().collect::<Vec<_>>(), "what the session before turned off");
    }
}

#[test]
fn a_plain_boot_turns_the_jobs_of_the_session_before_on_first() {
    for (answer, error) in [
        (json!({"enabled": 60, "failed": [], "kept": []}), Value::Null),
        (json!({"failed": [], "kept": ["com.a"]}), json!("jobs of `slim`, from an earlier session, are still off: com.a")),
    ] {
        let dir = state_dir("profile-undo");
        let mut t = host(json!("slim"), &[]);
        t.profile_answer = answer;
        let first = t.open(&dir, &on_golden(None)).expect("opens");
        close_and_stop(&mut t, &dir, &first);
        let out = t.open(&dir, &on_golden(Some("none"))).expect("opens");
        let undo = json!({"device": out["device"], "name": "slim", "undo": true, "owner": out["lease"]["owner"]});
        assert_eq!(t.called("profile"), [&undo]);
        let at = |method| t.methods().iter().position(|m| *m == method);
        assert!(at("profile") < at("boot"), "{:?}", t.methods());
        assert_boot(&t, &out, None);
        assert_eq!((&said(&out)["name"], &said(&out)["error"]), (&json!("none"), &error));
    }
}

#[test]
fn a_device_that_runs_is_left_as_it_is_and_no_profile_is_claimed() {
    let dir = state_dir("profile-booted");
    let mut t = host(json!("slim"), &[]);
    let first = t.open(&dir, &on_golden(None)).expect("opens");
    let now = t.clock.get();
    close(&mut t, &dir, &json!({"session": first["session"]}), now).expect("closes");
    t.calls.clear();
    for asked in [None, Some("automobile")] {
        let out = t.open(&dir, &on_golden(asked)).expect("reuses it");
        assert_eq!((&out["device"], &out["admission"], said(&out)), (&first["device"], &json!("reuse"), &Value::Null));
        close(&mut t, &dir, &json!({"session": out["session"]}), now).expect("closes");
    }
    assert!(t.called("boot").is_empty() && t.called("profile").is_empty(), "{:?}", t.methods());
}

#[test]
fn without_a_golden_only_a_named_profile_is_used() {
    let ios = |profile: Value| json!({"requirements": {"platform": "ios"}, "profile": profile});
    for (devices, asked) in [(vec![("a", "Shutdown")], Value::Null), (vec![], Value::Null), (vec![("a", "Shutdown")], json!("slim"))] {
        let mut t = Fake::new(&devices);
        t.platform = "ios";
        let out = t.open(&state_dir("profile-plain"), &ios(asked.clone())).expect("opens");
        assert_boot(&t, &out, asked.as_str());
        let want = asked.as_str().map_or(Value::Null, |name| json!({"name": name, "from": "request"}));
        assert_eq!(said(&out), &want);
    }
    // A golden built without one has its clones boot with none, and says so.
    let mut t = host(Value::Null, &[]);
    let out = t.open(&state_dir("profile-null"), &on_golden(None)).expect("opens");
    assert_boot(&t, &out, None);
    assert_eq!(said(&out), &json!({"name": "none", "from": "golden"}));
}

#[test]
fn a_golden_whose_profile_is_not_known_is_never_guessed() {
    let mut no_record = host(Value::Null, &[]);
    no_record.goldens[0].as_object_mut().expect("a golden").remove("profile");
    for (mut t, why) in [
        (host(json!("lean"), &[]), "was built with the profile \"lean\", which this simee doesn't have"),
        (host(json!(3), &[]), "was built with the profile 3"),
        (no_record, "has no record of the profile it was built with"),
    ] {
        let dir = state_dir("profile-unknown");
        let err = t.open(&dir, &on_golden(None)).expect_err("refused");
        assert!(err.starts_with("state_unavailable: the golden `golden-17` ") && err.contains(why), "{err}");
        assert!(t.called("clone").is_empty() && t.called("boot").is_empty() && t.leases.is_empty(), "{:?}", t.methods());
        let resolved = super::super::resolve::resolve(&mut t, &dir, &json!({"requirements": on_golden(None)["requirements"]}), false);
        assert_eq!(resolved.expect("answers")["refusal"]["code"], "state_unavailable");
        // Named, it needs no record.
        let out = t.open(&dir, &on_golden(Some("slim"))).expect("opens");
        assert_boot(&t, &out, Some("slim"));
    }
}

#[test]
fn a_profile_that_was_not_applied_is_not_claimed_as_if_it_was() {
    for (answer, error) in [
        (json!({"name": "slim", "error": "no launchctl"}), "no launchctl"),
        (json!({"name": "slim", "failed": ["com.a", "com.b"]}), "jobs of it are still on: com.a, com.b"),
        (Value::Null, "`boot` didn't say that it applied it"),
    ] {
        let mut t = host(json!("slim"), &[]);
        t.boot_profile = Some(answer);
        let out = t.open(&state_dir("profile-failed"), &on_golden(None)).expect("the device is up all the same");
        assert_eq!(said(&out), &json!({"name": "slim", "from": "golden", "error": error}));
    }
}

#[test]
fn a_profile_android_has_not_or_nobody_has_is_refused_before_a_device_is_taken() {
    for (platform, asked, why) in [
        ("android", json!("slim"), "`profile` names launchd jobs an iOS simulator boots without"),
        ("android", json!("none"), "Android has none"),
        ("ios", json!("lean"), "unknown profile `lean` (slim, slim-wallpaper, automobile, none)"),
        ("ios", json!(3), "`profile` must be a string"),
    ] {
        let mut t = Fake::new(&[("a", "Booted")]);
        t.platform = platform;
        let p = json!({"requirements": {"platform": platform}, "profile": asked});
        let err = t.open(&state_dir("profile-refused"), &p).expect_err("refused");
        assert!(err.starts_with("invalid_requirement: ") && err.contains(why), "{err}");
        assert!(t.calls.is_empty(), "{:?}", t.methods());
    }
}
