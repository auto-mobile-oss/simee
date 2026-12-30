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

/// The undos: a call without a `name` only reads.
fn undone(t: &Fake) -> Vec<&Value> {
    t.called("profile").into_iter().filter(|p| !p["name"].is_null()).collect()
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
    assert_eq!((t.called("reset")[0]["action"].as_str(), undone(&t).len()), (Some("apply"), 0));
    assert_eq!(said(&second), &json!({"name": "slim", "from": "golden"}));
    close_and_stop(&mut t, &dir, &second);

    // A new process: only the state directory is left of the one before.
    let mut after = host(json!("slim"), &[&device]);
    after.ledger = t.ledger.clone();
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
        after.ledger = t.ledger.clone();
        let next = after.open(&dir, &on_golden(None)).expect("opens again");
        assert_boot(&after, &next, Some("slim"));
        let names: Vec<&Value> = undone(&after).iter().map(|p| &p["name"]).collect();
        assert_eq!(names, sent.map(|s| json!(s)).iter().collect::<Vec<_>>(), "what the session before turned off");
    }
}

#[test]
fn a_plain_boot_turns_the_jobs_of_the_session_before_on_first() {
    for (answer, error) in [
        (json!({"enabled": 60, "failed": [], "kept": []}), Value::Null),
        (json!({"failed": [], "kept": ["com.a"]}), json!("jobs of `slim`, from before, are still off: com.a")),
    ] {
        let dir = state_dir("profile-undo");
        let mut t = host(json!("slim"), &[]);
        t.profile_answer = answer;
        let first = t.open(&dir, &on_golden(None)).expect("opens");
        close_and_stop(&mut t, &dir, &first);
        let out = t.open(&dir, &on_golden(Some("none"))).expect("opens");
        let undo = json!({"device": out["device"], "name": "slim", "undo": true, "owner": out["lease"]["owner"]});
        assert_eq!(undone(&t), [&undo]);
        let at = |hit: fn(&str, &Value) -> bool| t.calls.iter().position(|(m, p)| hit(m, p));
        // Under the open's lease: no undo of a canceled call has the device by then, nor can take it.
        let leased = at(|m, p| m == "device_lease" && p["action"] == "acquire");
        assert!(leased.is_some() && leased < at(|m, p| m == "profile" && p["undo"] == true), "{:?}", t.methods());
        assert!(at(|m, p| m == "profile" && p["undo"] == true) < at(|m, _| m == "boot"), "{:?}", t.methods());
        assert_boot(&t, &out, None);
        assert_eq!((&said(&out)["name"], &said(&out)["error"]), (&json!("none"), &error));
    }
}

fn earlier(out: &Value) -> &Value {
    &out["receipt"]["acquisition"]["earlier_profiles"]
}

fn plain(profile: Option<&str>) -> Value {
    json!({"requirements": {"platform": "ios"}, "profile": profile})
}

#[test]
fn a_device_that_runs_is_left_as_it_is_and_its_profile_is_told_as_an_earlier_one() {
    let dir = state_dir("profile-booted");
    let mut t = host(json!("slim"), &[]);
    let first = t.open(&dir, &on_golden(None)).expect("opens");
    assert_eq!(earlier(&first), &Value::Null, "its own isn't an earlier one");
    let now = t.clock.get();
    close(&mut t, &dir, &json!({"session": first["session"]}), now).expect("closes");
    t.calls.clear();
    for p in [on_golden(None), on_golden(Some("automobile")), plain(None)] {
        let out = t.open(&dir, &p).expect("reuses it");
        assert_eq!((&out["device"], &out["admission"], said(&out)), (&first["device"], &json!("reuse"), &Value::Null));
        assert_eq!(earlier(&out), &json!({"names": ["slim"]}));
        close(&mut t, &dir, &json!({"session": out["session"]}), now).expect("closes");
    }
    assert!(t.called("boot").is_empty() && undone(&t).is_empty(), "{:?}", t.methods());
}

#[test]
fn a_plain_open_that_boots_a_sessions_clone_boots_it_plain() {
    let dir = state_dir("profile-plain-clone");
    let mut t = host(json!("slim"), &[]);
    let first = t.open(&dir, &on_golden(None)).expect("opens");
    let device = close_and_stop(&mut t, &dir, &first);
    let out = t.open(&dir, &plain(None)).expect("the clone");
    assert_eq!(out["device"], json!(device));
    assert_eq!(undone(&t)[0]["name"], "slim");
    assert_boot(&t, &out, None);
    assert_eq!((said(&out), earlier(&out)), (&Value::Null, &Value::Null));
    // One that can't be undone is told, though no profile was asked for.
    let device = close_and_stop(&mut t, &dir, &out);
    t.ledger.insert(device, vec!["slim".into()]);
    t.profile_answer = json!({"failed": ["com.a"]});
    let out = t.open(&dir, &plain(None)).expect("the clone");
    assert_eq!(earlier(&out), &json!({"names": [], "error": "jobs of `slim`, from before, are still off: com.a"}));
}

#[test]
fn a_profile_on_somebodys_own_simulator_stays_and_is_told() {
    let dir = state_dir("profile-owner");
    let mut t = Fake::new(&[("a", "Shutdown")]);
    t.platform = "ios";
    let first = t.open(&dir, &plain(Some("slim"))).expect("opens");
    assert_eq!((said(&first), earlier(&first)), (&json!({"name": "slim", "from": "request"}), &Value::Null));
    for (asked, sent) in [(Some("none"), None), (Some("slim"), Some("slim")), (None, None)] {
        let last = list(&mut t, &dir, &json!({}), 1_000).expect("lists")["sessions"][0].clone();
        close_and_stop(&mut t, &dir, &last);
        let out = t.open(&dir, &plain(asked)).expect("opens");
        assert!(undone(&t).is_empty(), "it may be its owner's");
        assert_boot(&t, &out, sent);
        let error = "from before the open, still on: slim";
        let (want, before) = match asked {
            Some("none") => (json!({"name": "none", "from": "request", "error": error}), json!({"names": ["slim"]})),
            Some(name) => (json!({"name": name, "from": "request"}), Value::Null),
            None => (Value::Null, json!({"names": ["slim"]})),
        };
        assert_eq!((said(&out), earlier(&out)), (&want, &before));
    }
}

#[test]
fn a_boot_that_failed_is_remembered_by_the_device() {
    let dir = state_dir("profile-failed-boot");
    let mut t = host(json!("slim"), &[]);
    let first = t.open(&dir, &on_golden(None)).expect("opens");
    let device = close_and_stop(&mut t, &dir, &first);
    t.boot_fails.insert(device.clone());
    let mut p = on_golden(Some("automobile"));
    p["create"] = json!("never");
    t.open(&dir, &p).expect_err("it didn't boot");
    t.boot_fails.clear();
    t.calls.clear();
    let out = t.open(&dir, &on_golden(None)).expect("opens");
    assert_eq!(undone(&t).iter().map(|p| &p["name"]).collect::<Vec<_>>(), ["automobile"]);
    assert_boot(&t, &out, Some("slim"));
    assert_eq!((said(&out), earlier(&out)), (&json!({"name": "slim", "from": "golden"}), &Value::Null));
}

#[test]
fn only_what_is_in_force_is_told_and_what_is_not_known_is_said() {
    let open = |held: Value, error: Option<&'static str>| {
        let mut t = Fake::new(&[("a", "Booted")]);
        (t.platform, t.held_on, t.ledger_error) = ("ios", held, error);
        t.ledger.insert("a".into(), vec!["slim".into()]);
        t.open(&state_dir("profile-in-force"), &plain(None)).expect("opens")
    };
    // iOS 18.0 after a plain boot: in the ledger, and not in force.
    assert_eq!(earlier(&open(json!(false), None)), &Value::Null);
    let unknown = "`slim` was applied, and whether this runtime kept it isn't known";
    assert_eq!(earlier(&open(Value::Null, None)), &json!({"names": ["slim"], "error": unknown}));
    let unread = "which profiles are on it can't be read: no permission";
    assert_eq!(earlier(&open(json!(true), Some("no permission"))), &json!({"names": [], "error": unread}));
    // Off, a `none` isn't clean either.
    let mut t = Fake::new(&[("a", "Shutdown")]);
    (t.platform, t.ledger_error) = ("ios", Some("no permission"));
    let out = t.open(&state_dir("profile-unread"), &plain(Some("none"))).expect("opens");
    assert_eq!(said(&out)["error"], unread);
}

#[test]
fn jobs_another_profile_holds_are_not_told_as_left() {
    let dir = state_dir("profile-overlap");
    let mut t = host(json!("slim"), &[]);
    let first = t.open(&dir, &on_golden(Some("automobile"))).expect("opens");
    close_and_stop(&mut t, &dir, &first);
    // PosterBoard is `slim`'s too.
    t.profile_answer = json!({"failed": [], "kept": ["com.apple.PosterBoard"]});
    let out = t.open(&dir, &on_golden(None)).expect("opens");
    assert_eq!(said(&out), &json!({"name": "slim", "from": "golden"}));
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
fn a_golden_built_with_a_profile_this_simee_lacks_is_never_guessed() {
    {
        let (mut t, why) = (host(json!("lean"), &[]), "was built with the profile `lean`, which this simee doesn't have");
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
