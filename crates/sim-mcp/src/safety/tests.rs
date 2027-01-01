use serde_json::json;

use super::*;

#[test]
fn an_answer_is_yes_only_for_an_accepted_form_that_says_yes() {
    assert_eq!(Confirmation::read(&json!({"action": "accept", "content": {"confirm": true}})), Answer::Yes);
    for (answer, says) in [
        (json!({"action": "accept", "content": {"confirm": false}}), "without allowing"),
        (json!({"action": "accept", "content": {"confirm": "true"}}), "without allowing"),
        (json!({"action": "accept", "content": {"other": true}}), "without allowing"),
        (json!({"action": "accept"}), "without allowing"),
        (json!({"action": "decline"}), "declined"),
        (json!({"action": "cancel"}), "dismissed"),
        (json!({"action": "yes"}), "no usable answer"),
        (json!({}), "no usable answer"),
        (json!("accept"), "no usable answer"),
    ] {
        match Confirmation::read(&answer) {
            Answer::No(reason) => assert!(reason.contains(says), "{answer}: {reason}"),
            Answer::Yes => panic!("{answer} is not a yes"),
        }
    }
}

#[test]
fn the_state_of_a_question_is_for_one_client_one_tool_and_one_set_of_arguments() {
    let safety = Safety::default();
    let args = json!({"device": "a"});
    let state = safety.seal_state("agent", "erase", &args);
    assert_eq!(state, safety.seal_state("agent", "erase", &args), "the same call, the same state");
    assert_ne!(state, safety.seal_state("other", "erase", &args));
    assert_ne!(state, safety.seal_state("agent", "delete", &args));
    assert_ne!(state, safety.seal_state("agent", "erase", &json!({"device": "b"})));
    assert_ne!(state, Safety::default().seal_state("agent", "erase", &args), "and a key of this process's own");
}

#[test]
fn which_tools_name_which_devices() {
    // Required, optional and none; `create`'s `device` is a hardware profile.
    assert_eq!(device_param("tap"), Some(true));
    assert_eq!(device_param("streams"), Some(false));
    assert_eq!(device_param("camera_links"), Some(false));
    assert_eq!(device_param("create"), None);
    assert_eq!(device_param("devices"), None);
    assert_eq!(device_param("boot_many"), None, "it names `devices`");
    assert_eq!(device_param(VIEW_TOOL), Some(false));

    assert_eq!(device_queries("tap", &json!({"device": "a"})), ["a"]);
    // `host_app` reads the device it takes an app from, and no other.
    assert_eq!(device_queries("host_app", &json!({"from_device": "a"})), ["a"]);
    assert_eq!(device_queries("host_app", &json!({"apk": "/a.apk"})), Vec::<String>::new());
    assert_eq!(device_queries("tap", &json!({})), ["booted"], "the API's default");
    assert_eq!(device_queries("device_view", &json!({})), ["booted"]);
    assert_eq!(device_queries("streams", &json!({})), Vec::<String>::new(), "every device's");
    assert_eq!(device_queries("streams", &json!({"device": "a"})), ["a"]);
    assert_eq!(device_queries("boot_many", &json!({"devices": ["a", "b", 3]})), ["a", "b"]);
    // A link's members; one named by id says no device here (`linked_members` reads them).
    assert_eq!(device_param("link"), None, "it names `devices`");
    assert_eq!(device_queries("link", &json!({"devices": ["watch", "phone"]})), ["watch", "phone"]);
    assert_eq!(device_queries("link", &json!({"link": "ID"})), Vec::<String>::new());
    assert_eq!(device_queries("unlink", &json!({"device": "phone"})), ["phone"]);
    assert_eq!(device_queries("unlink", &json!({"link": "ID"})), Vec::<String>::new());
    assert_eq!(device_queries("links", &json!({})), Vec::<String>::new(), "every device's, filtered after");
    assert_eq!(device_queries("create", &json!({"device": "pixel_fold", "name": "n"})), Vec::<String>::new());
    assert_eq!(device_queries("tap", &json!({"device": 7})), Vec::<String>::new(), "the method's own error says so");
    // Every tool that confirms takes the device it confirms about, but `unlink`, which names its
    // links by id or by a device and whose members `linked_members` finds, the performance
    // store's and the tooling's, which are the host's and not a device's, and `recording_delete`,
    // which names a recording by its id (the guard reads the device from its manifest), and
    // `pool_drain` and `pool_delete`, which name a pool whose members are the runner's to shut down,
    // and `shutdown_all`, which is every device's.
    for tool in CONFIRM.iter().filter(|t| {
        **t != "unlink"
            && **t != "recording_delete"
            && **t != "shutdown_all"
            && !t.starts_with("pool_")
            && !t.starts_with("perf_")
            && !t.starts_with("mem_artifact")
            && !t.starts_with("tooling_")
            && **t != "host_app_setup"
    }) {
        assert_eq!(device_param(tool), Some(true), "{tool}");
    }
    assert_eq!(device_param("unlink"), Some(false));
}

/// Pairs as `links` returns them: one of `ci-1` and `ci-2`, one of `ci-2` and `prod-1`.
struct Linked;

impl Backend for Linked {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        let member = |udid: &str, name: &str| json!({"device": udid, "name": name, "running": true});
        match method {
            "links" => Ok(json!([
                {"id": "PAIR-A", "members": [member("U-CI-2", "ci-2"), member("U-CI-1", "ci-1")]},
                {"id": "PAIR-B", "members": [member("U-CI-2", "ci-2"), member("U-PROD", "prod-1")]},
            ])),
            "info" => {
                let q = params["device"].as_str().unwrap_or("");
                let udid = format!("U-{}", q.to_uppercase());
                Ok(json!({"device": {"udid": udid, "name": q, "state": "Booted"}}))
            }
            other => Err(format!("unexpected {other}")),
        }
    }
}

#[test]
fn a_link_by_id_or_by_device_names_every_member_of_the_links_it_touches() {
    let udids = |method: &str, params: Value| -> Result<Vec<String>, String> {
        linked_members(&Linked, method, &params).map(|m| m.into_iter().map(|d| d.0.udid).collect())
    };
    assert_eq!(udids("unlink", json!({"link": "pair-a"})), Ok(vec!["U-CI-2".to_owned(), "U-CI-1".to_owned()]), "ids in any case");
    assert_eq!(udids("link", json!({"link": "PAIR-B", "devices": ["ci-1"]})).expect("by id").len(), 2);
    assert_eq!(udids("link_status", json!({"device": "ci-1"})), Ok(vec!["U-CI-2".to_owned(), "U-CI-1".to_owned()]));
    assert_eq!(udids("unlink", json!({"device": "ci-2"})).expect("both pairs").len(), 4);
    assert!(udids("unlink", json!({"link": "PAIR-Z"})).expect_err("unknown id").contains("no link `PAIR-Z`"));
    // `link` by devices names them all itself; other methods have no links.
    assert_eq!(udids("link", json!({"devices": ["ci-1", "ci-2"], "device": "prod"})), Ok(Vec::new()));
    assert_eq!(udids("links", json!({"device": "ci-1"})), Ok(Vec::new()));
    assert_eq!(udids("tap", json!({"link": "PAIR-A"})), Ok(Vec::new()));
    // `boot {companions}` starts the devices linked to its device; without it only the device boots.
    assert_eq!(udids("boot", json!({"device": "ci-1", "companions": true})), Ok(vec!["U-CI-2".to_owned(), "U-CI-1".to_owned()]));
    assert_eq!(udids("boot", json!({"device": "ci-1"})), Ok(Vec::new()));
    assert_eq!(udids("boot", json!({"device": "ci-1", "companions": false})), Ok(Vec::new()));
}

#[test]
fn a_policy_refuses_boot_companions_when_a_linked_device_is_not_listed() {
    // `ci-2` is linked to `ci-1` and to `prod-1`, which the policy doesn't list.
    let policy = Policy::parse(r#"{"default": {"devices": ["U-CI-1", "U-CI-2"]}}"#).expect("policy");
    let guarded = Arc::new(Safety::new(policy, None)).guard(Arc::new(Linked), "agent");
    let refused = guarded.call("boot", &json!({"device": "ci-2", "companions": true})).expect_err("prod-1 is unlisted");
    assert!(refused.starts_with(REFUSED) && refused.contains("U-PROD"), "{refused}");
    assert_eq!(
        guarded.call("boot", &json!({"device": "ci-2"})),
        Err("unexpected boot".into()),
        "past the policy; without companions only the device boots"
    );
    assert_eq!(
        guarded.call("boot", &json!({"device": "ci-1", "companions": true})),
        Err("unexpected boot".into()),
        "ci-1's link has only listed members"
    );
}

#[test]
fn boot_companions_come_from_the_device_whatever_link_says() {
    // `PAIR-A` (ci-1, ci-2) is allowed; ci-2's other link, PAIR-B, holds `prod-1`, which is not.
    let policy = Policy::parse(r#"{"default": {"devices": ["U-CI-1", "U-CI-2"]}}"#).expect("policy");
    let guarded = Arc::new(Safety::new(policy, None)).guard(Arc::new(Linked), "agent");
    let steered = json!({"device": "ci-2", "companions": true, "link": "PAIR-A"});
    // The members are the device's, as sim-api boots them: `link` doesn't pick PAIR-A.
    let members: Vec<String> = linked_members(&Linked, "boot", &steered).expect("members").into_iter().map(|m| m.0.udid).collect();
    assert_eq!(members.len(), 4, "both of ci-2's links: {members:?}");
    assert!(members.contains(&"U-PROD".to_owned()), "{members:?}");
    // And a client under a policy may not send a `link` to `boot` at all.
    let refused = guarded.call("boot", &steered).expect_err("refused");
    assert!(refused.starts_with(REFUSED) && refused.contains("no argument `link`"), "{refused}");
    // Without it, the unlisted companion refuses the call.
    let refused = guarded.call("boot", &json!({"device": "ci-2", "companions": true})).expect_err("prod-1 is unlisted");
    assert!(refused.contains("U-PROD"), "{refused}");
}

#[test]
fn a_guarded_client_may_send_only_the_arguments_a_tool_lists() {
    let policy = Policy::parse(r#"{"default": {"devices": ["U-CI-1"]}}"#).expect("policy");
    let guarded = Arc::new(Safety::new(policy, None)).guard(Arc::new(Linked), "agent");
    for (tool, args, extra) in
        [("boot", json!({"device": "ci-1", "bogus": 1}), "bogus"), ("shutdown", json!({"device": "ci-1", "link": "PAIR-A"}), "link")]
    {
        let refused = guarded.call(tool, &args).expect_err("refused");
        assert!(refused.starts_with(REFUSED) && refused.contains(&format!("no argument `{extra}`")), "{tool}: {refused}");
    }
    // The ones every call may carry and the tool's own pass on to the backend.
    assert_eq!(guarded.call("boot", &json!({"device": "ci-1", "set": "/s", "confirm": true})), Err("unexpected boot".into()));
    // A read-only client is held to the same.
    let read_only =
        Arc::new(Safety::new(Policy::parse(r#"{"default": {"read_only": true}}"#).expect("policy"), None)).guard(Arc::new(Linked), "agent");
    let refused = read_only.call("links", &json!({"bogus": 1})).expect_err("refused");
    assert!(refused.contains("no argument `bogus`"), "{refused}");
}

#[test]
fn every_confirming_tool_is_a_tool_that_changes_something() {
    for tool in CONFIRM {
        assert!(tools::exists(tool), "{tool}");
        assert!(!tools::read_only(tool), "{tool}");
        assert!(!confirm_sentence(tool).is_empty());
    }
    assert!(confirm_sentence("shutdown").contains("didn't boot") && confirm_sentence("erase").contains("every time"));
}

#[test]
fn a_call_is_filed_by_how_it_ended() {
    assert_eq!(outcome(&Ok(json!({"admission": {"verdict": "hold"}}))), (audit::status::OK, None, Some("hold".to_owned())));
    assert_eq!(outcome(&Ok(json!(null))), (audit::status::OK, None, None));
    assert_eq!(outcome(&Err(format!("{REFUSED}nope"))).0, audit::status::REFUSED);
    assert_eq!(outcome(&Err("host_backoff: admission backoff: memory".into())).0, audit::status::REFUSED);
    assert_eq!(outcome(&Err("device is gone".into())).0, audit::status::ERROR);
}

#[test]
fn unlinking_a_kept_link_says_nothing_is_erased() {
    let pair = [(Resolved { udid: "xr".into(), name: "xr".into(), running: true }, "headset".to_owned())];
    let kept = what_it_does("unlink", &json!({"link": "lnk-0123abcd"}), &[], None, &pair);
    assert_eq!(kept, "unlink `lnk-0123abcd` (headset `xr`): its forwards and each member's saved copy are removed");
    let watch = what_it_does("unlink", &json!({"link": "FA1A0000-0000-4000-8000-000000000001"}), &[], None, &[]);
    assert!(watch.ends_with("CoreSimulator may shut its watch down and erase it"), "{watch}");
}

#[test]
fn a_kill_confirmation_names_the_process_or_the_app() {
    let target = [("ci-2".to_owned(), Ok(Resolved { udid: "ci-2".into(), name: "ci-2".into(), running: true }))];
    let by_pid = what_it_does("kill", &json!({"device": "ci-2", "pid": 42, "signal": 9}), &target, None, &[]);
    assert_eq!(by_pid, "send signal 9 to process 42 on `ci-2`");
    let by_app = what_it_does("kill", &json!({"device": "ci-2", "bundle_id": "com.example"}), &target, None, &[]);
    assert_eq!(by_app, "stop or signal the app com.example on `ci-2`");
}

#[test]
fn a_confirmation_names_the_app_given_as_package() {
    // `package` is Android's alias for `bundle_id` (#802): the user approves the app by its name, never `?`.
    let target = [("ci-2".to_owned(), Ok(Resolved { udid: "ci-2".into(), name: "ci-2".into(), running: true }))];
    let uninstall = what_it_does("uninstall", &json!({"device": "ci-2", "package": "com.example"}), &target, None, &[]);
    assert_eq!(uninstall, "uninstall `com.example` from `ci-2`, with its data");
    let by_id = what_it_does("uninstall", &json!({"device": "ci-2", "bundle_id": "com.example"}), &target, None, &[]);
    assert_eq!(by_id, uninstall);
    let kept = what_it_does("uninstall", &json!({"device": "ci-2", "bundle_id": "com.example", "keep_data": true}), &target, None, &[]);
    assert_eq!(kept, "uninstall `com.example` from `ci-2`, keeping its data");
    let args = json!({"device": "ci-2", "path": "/a.apk", "allow_destructive_recovery": true});
    assert_eq!(destructive_args("install", &args), Some(Destructive::Replaces));
    assert_eq!(destructive_args("install", &json!({"device": "ci-2", "path": "/a.apk"})), None);
    assert!(what_it_does("install", &args, &target, None, &[]).contains("uninstall it first, with its data"));
    let clear = json!({"device": "ci-2", "existing": "com.example", "reset_data": true});
    assert_eq!(destructive_args("install", &clear), Some(Destructive::ClearsData));
    assert_eq!(destructive_args("install", &json!({"device": "ci-2", "existing": "com.example"})), None);
    let asked = what_it_does("install", &clear, &target, Some(Destructive::ClearsData), &[]);
    assert_eq!(asked, "clear the data of `com.example` on `ci-2`: the app stays, signed out and as first installed");
    let delete = what_it_does("prefs_delete", &json!({"package": "com.example", "store": "s", "key": "k"}), &target, None, &[]);
    assert_eq!(delete, "delete the preference `k` in `s` of `com.example` on `ci-2`");
    let batch = what_it_does("prefs_batch", &json!({"package": "com.example", "store": "s"}), &target, None, &[]);
    assert_eq!(batch, "delete preference keys of `com.example` in `s` on `ci-2`");
    let reset = json!({"device": "ci-2", "action": "reset", "package": "com.example", "alias": "session"});
    assert_eq!(destructive_args("keystore", &reset), Some(Destructive::Deletes));
    assert_eq!(destructive_args("keystore", &json!({"device": "ci-2", "action": "list", "bundle_id": "com.example"})), None);
    let one = what_it_does("keystore", &reset, &target, None, &[]);
    assert_eq!(one, "delete the key `session` in the keystore of `com.example` on `ci-2`: data encrypted with it can't be read again");
    let all = what_it_does("keystore", &json!({"action": "reset", "bundle_id": "com.example", "all": true}), &target, None, &[]);
    assert!(all.starts_with("delete every key in the keystore of `com.example`"), "{all}");
    let delete = json!({"action": "delete", "bundle_id": "com.example", "class": "generic_password", "account": "ana"});
    assert_eq!(destructive_args("keychain_items", &delete), Some(Destructive::Deletes));
    assert_eq!(destructive_args("keychain_items", &json!({"bundle_id": "com.example"})), None);
    let some = what_it_does("keychain_items", &delete, &target, None, &[]);
    assert_eq!(some, "delete the keychain items with class `generic_password`, account `ana` of `com.example` on `ci-2`");
    let all = what_it_does("keychain_items", &json!({"action": "delete", "bundle_id": "com.example", "all": true}), &target, None, &[]);
    assert_eq!(all, "delete every keychain item of `com.example` on `ci-2`");
    assert_eq!(what_it_does("uninstall", &json!({}), &target, None, &[]), "uninstall `?` from `ci-2`, with its data");
}

/// The device `phone` in two sets: `U-A-PHONE` in the default set, `U-B-PHONE` in set `B`.
struct TwoSets;

impl Backend for TwoSets {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        let set = params.get("set").and_then(Value::as_str).unwrap_or("A");
        match method {
            "info" => {
                let q = params["device"].as_str().unwrap_or("");
                let udid = format!("U-{set}-{}", q.to_uppercase());
                Ok(json!({"device": {"udid": udid, "name": q, "state": "Shutdown"}}))
            }
            "links" => Ok(json!([])),
            "memory_sample" => Ok(json!({"available": true, "host_bytes": 3, "note": "not running, or no such simulator: U-C-PHONE",
                "devices": [{"udid": "U-A-PHONE", "footprint_bytes": 1, "processes": 1}, {"udid": "U-B-PHONE", "footprint_bytes": 2, "processes": 1}]})),
            "farm_status" => {
                Ok(json!({"running": 2, "devices": [{"id": "U-A-PHONE", "name": "phone"}, {"id": "U-B-PHONE", "name": "phone"}],
                "queue": [{"position": 1, "devices": ["U-B-PHONE"]}, {"position": 2, "devices": ["U-A-PHONE"]}]}))
            }
            _ => Ok(json!({})),
        }
    }
}

#[test]
fn the_policy_judges_a_named_device_in_the_set_the_call_acts_in() {
    let policy = Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy");
    let safety = Arc::new(Safety::new(policy, None));
    // Confirmation's check: the default set's `phone` is allowed, set B's is not.
    assert!(matches!(safety.check(&TwoSets, "agent", "erase", &json!({"device": "phone"})), Verdict::Confirm(..)));
    for set in [json!(null), json!("A")] {
        assert!(matches!(safety.check(&TwoSets, "agent", "erase", &json!({"device": "phone", "set": set})), Verdict::Confirm(..)), "{set}");
    }
    match safety.check(&TwoSets, "agent", "erase", &json!({"device": "phone", "set": "B"})) {
        Verdict::Refuse(why) => assert!(why.starts_with(REFUSED), "{why}"),
        _ => panic!("set B's `phone` is not a device this client may touch"),
    }
    // The guarded backend, for every call: the same.
    let guarded = safety.guard(Arc::new(TwoSets), "agent");
    assert!(guarded.call("tap", &json!({"device": "phone", "x": 1, "y": 1})).is_ok());
    let refused = guarded.call("tap", &json!({"device": "phone", "set": "B", "x": 1, "y": 1})).expect_err("set B");
    assert!(refused.starts_with(REFUSED), "{refused}");
}

/// #1396: `scene_set` names a device by `device`, so a device-restricted client can't turn a forbidden one.
#[test]
fn a_restricted_client_cannot_turn_a_forbidden_device_in_the_scene() {
    let policy = Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy");
    let safety = Arc::new(Safety::new(policy, None));
    let guarded = safety.guard(Arc::new(TwoSets), "agent");
    assert!(guarded.call("scene_set", &json!({"device": "phone", "flip": true})).is_ok());
    let refused = guarded.call("scene_set", &json!({"device": "tablet", "flip": true})).expect_err("refused");
    assert!(refused.starts_with(REFUSED), "{refused}");
}

#[test]
fn a_restricted_client_cannot_list_a_forbidden_device_in_the_scene() {
    let policy = Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy");
    let guarded = Arc::new(Safety::new(policy, None)).guard(Arc::new(TwoSets), "agent");
    assert!(guarded.call("scene_set", &json!({"devices": ["phone"], "layout": "row"})).is_ok());
    for args in [json!({"devices": ["phone", "tablet"]}), json!({"devices": ["tablet"], "device": "phone", "x_mm": 1})] {
        let refused = guarded.call("scene_set", &args).expect_err("refused");
        assert!(refused.starts_with(REFUSED), "{args}: {refused}");
    }
}

/// `farm_status` under a policy (#207): the devices and queued boots a client may not touch are
/// left out; the running count, which the ceiling judges by, still counts them.
#[test]
fn the_farm_shows_a_restricted_client_only_its_devices() {
    let policy = Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy");
    let guarded = Arc::new(Safety::new(policy, None)).guard(Arc::new(TwoSets), "agent");
    let st = guarded.call("farm_status", &json!({})).expect("status");
    assert_eq!(st["devices"], json!([{"id": "U-A-PHONE", "name": "phone"}]));
    assert_eq!(st["queue"], json!([{"position": 2, "devices": ["U-A-PHONE"]}]));
    assert_eq!(st["running"], 2);
    assert!(tools::read_only("farm_status") && !tools::read_only("farm_ceiling"));
    assert!(tools::read_only_call("farm_ceiling", &json!({})) && !tools::read_only_call("farm_ceiling", &json!({"ceiling": 4})));
    assert!(!tools::read_only_call("farm_ceiling", &json!({"android_vcpus": 8})), "any limit is a write");
}

/// `reset` with no `action` and `appearance` with no value only read, so a read-only client may
/// call them; applying a reset or setting a mode it may not (#4207).
#[test]
fn a_read_only_client_may_read_reset_status_and_appearance() {
    for args in [json!({"device": "d"}), json!({"device": "d", "action": "status"})] {
        assert!(tools::read_only_call("reset", &args), "{args}");
    }
    assert!(!tools::read_only_call("reset", &json!({"device": "d", "action": "apply"})));
    assert!(tools::read_only_call("appearance", &json!({"device": "d"})));
    for args in [json!({"device": "d", "mode": "dark"}), json!({"device": "d", "follow_host": true})] {
        assert!(!tools::read_only_call("appearance", &args), "{args}");
    }
}

/// `memory_sample` under a policy (#3085): only the devices a client may touch are listed.
#[test]
fn memory_sample_shows_a_restricted_client_only_its_devices() {
    let policy = Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy");
    let guarded = Arc::new(Safety::new(policy, None)).guard(Arc::new(TwoSets), "agent");
    let m = guarded.call("memory_sample", &json!({})).expect("sample");
    assert_eq!(m["devices"], json!([{"udid": "U-A-PHONE", "footprint_bytes": 1, "processes": 1}]));
    assert!(tools::read_only("memory_sample"));
}

/// The host's `note` on `memory_sample` names the devices asked for that aren't running; a
/// restricted client never learns that of a device it may not touch.
#[test]
fn memory_sample_note_names_no_hidden_device() {
    let policy = Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy");
    let guarded = Arc::new(Safety::new(policy, None)).guard(Arc::new(TwoSets), "agent");
    let m = guarded.call("memory_sample", &json!({"devices": ["U-C-PHONE", "u-a-phone"]})).expect("sample");
    assert!(m.get("note").is_none(), "{m}");
    let m = guarded.call("memory_sample", &json!({"devices": ["U-A-GONE"]}));
    assert!(m.is_err() || m.expect("sample").get("note").is_none());
}

/// `logs` reads, but `stop_stream: true` stops the device's kept stream, so a read-only policy refuses it (#2150).
#[test]
fn logs_stop_stream_is_not_read_only() {
    assert!(tools::read_only_call("logs", &json!({"device": "d"})));
    assert!(tools::read_only_call("logs", &json!({"device": "d", "stop_stream": false})));
    assert!(!tools::read_only_call("logs", &json!({"device": "d", "stop_stream": true})));
}

/// The farm's ceiling (#207) holds every boot of this user's simee processes, so a client limited
/// to some devices that sets it is asked first; reading it isn't, and an unrestricted client isn't.
#[test]
fn a_device_limited_client_reads_the_farm_ceiling_and_never_sets_it() {
    let (_, backend, guarded) = limited(r#""phone""#);
    for (method, args) in
        [("farm_ceiling", json!({"ceiling": 1})), ("farm_ceiling", json!({"android": 0})), ("perf_retention", json!({"raw_h": 1}))]
    {
        let refused = guarded.call(method, &args).expect_err("host-wide");
        assert!(refused.starts_with(REFUSED) && refused.contains("every device on this host"), "{refused}");
    }
    assert_eq!(backend.total(), 0);
    for (method, args) in [("farm_ceiling", json!({})), ("farm_ceiling", json!({"ceiling": null})), ("perf_retention", json!({}))] {
        guarded.call(method, &args).expect("a read");
    }
    let (_, _, anyone) = limited(r#""phone", "*""#);
    anyone.call("farm_ceiling", &json!({"ceiling": 1})).expect("no limit: its own call");
    assert!(!may_confirm("farm_ceiling"));
}

/// The tooling approval policy (#863): anything that may loosen it asks (a class set to `auto` or
/// `ask`, a window, a lock file or a snapshot of one, an unpin); only what certainly tightens,
/// reading and pinning don't, and a read-only client sets none of them.
#[test]
fn loosening_the_tooling_policy_is_confirmed_and_tightening_is_not() {
    let open = Safety::default();
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "tooling_policy", &json!({"download": "auto", "delete": "never"})) else {
        panic!("setting a class to auto must be confirmed")
    };
    assert!(c.message.contains("download to `auto`") && c.message.contains("delete to `never`"), "{}", c.message);
    assert!(matches!(open.check(&TwoSets, "agent", "tooling_policy", &json!({"apply": "auto", "confirm": true})), Verdict::Confirm(..)));
    for args in [
        json!({"apply": "ask"}),
        json!({"window": "00:00-23:59"}),
        json!({"lock": "/farm.lock"}),
        json!({"snapshot_lock": true}),
        json!({"apply": "never", "window": "02:00-04:00"}),
    ] {
        assert!(matches!(open.check(&TwoSets, "agent", "tooling_policy", &args), Verdict::Confirm(..)), "{args} loosens");
    }
    for args in [json!({}), json!({"apply": "never", "download": "never"}), json!({"window": "none"}), json!({"snapshot_lock": false})] {
        assert!(matches!(open.check(&TwoSets, "agent", "tooling_policy", &args), Verdict::Go(..)), "{args}");
    }
    assert!(matches!(open.check(&TwoSets, "agent", "tooling_pin", &json!({"item": "platform-tools"})), Verdict::Go(..)), "a pin tightens");
    assert!(matches!(open.check(&TwoSets, "agent", "tooling_pin", &json!({})), Verdict::Go(..)), "a list reads");
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "tooling_pin", &json!({"item": "platform-tools", "unpin": true})) else {
        panic!("an unpin must be confirmed")
    };
    assert!(c.message.contains("platform-tools"), "{}", c.message);
    let read_only = Safety::new(Policy::parse(r#"{"default": {"read_only": true}}"#).expect("policy"), None);
    for (tool, args) in [("tooling_policy", json!({"download": "never"})), ("tooling_pin", json!({"item": "platform-tools"}))] {
        assert!(matches!(read_only.check(&TwoSets, "agent", tool, &args), Verdict::Refuse(_)), "{tool}");
    }
    for (tool, args) in [("tooling_policy", json!({})), ("tooling_pin", json!({}))] {
        assert!(matches!(read_only.check(&TwoSets, "agent", tool, &args), Verdict::Go(..)), "{tool} reads");
    }
    assert!(may_confirm("tooling_policy") && may_confirm("tooling_pin"));
}

/// Stage, apply and rollback (#862) change what is installed: each is confirmed every time, and the
/// call that runs after the user agreed carries `confirm: true` to the method, which asks for a
/// person's yes under the `ask` policy. A client's own `confirm` isn't what the method sees, and a
/// read-only client can't make them.
#[test]
fn tooling_updates_are_confirmed_and_run_with_the_confirmation_the_method_asks_for() {
    let open = Safety::default();
    for (tool, args) in [
        ("tooling_stage", json!({"items": ["platform-tools"]})),
        ("tooling_apply", json!({"when": "idle"})),
        ("tooling_rollback", json!({"item": "platform-tools"})),
    ] {
        let Verdict::Confirm(c, prepared) = open.check(&TwoSets, "agent", tool, &args) else { panic!("{tool} must be confirmed") };
        assert!(!c.message.is_empty(), "{tool}");
        assert_eq!(prepared.args(&args)["confirm"], json!(true), "{tool}: the method sees the person's yes");
        assert!(may_confirm(tool), "{tool}");
        // Whatever the client wrote is replaced, not trusted.
        let with = json!({"items": ["platform-tools"], "item": "platform-tools", "confirm": false});
        let Verdict::Confirm(_, prepared) = open.check(&TwoSets, "agent", tool, &with) else { panic!("{tool}") };
        assert_eq!(prepared.args(&with)["confirm"], json!(true));
    }
    let read_only = Safety::new(Policy::parse(r#"{"default": {"read_only": true}}"#).expect("policy"), None);
    for tool in ["tooling_stage", "tooling_apply", "tooling_rollback"] {
        assert!(matches!(read_only.check(&TwoSets, "agent", tool, &json!({"item": "platform-tools"})), Verdict::Refuse(_)), "{tool}");
    }
}

/// `cache_write` (#6104) sends what was fetched to a store other hosts read, so the question says so.
#[test]
fn a_stage_that_writes_to_a_shared_cache_says_so_when_it_asks() {
    let open = Safety::default();
    let asks = |args: Value| {
        let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "tooling_stage", &args) else { panic!("must be confirmed") };
        c.message
    };
    let named = asks(json!({"platform": "ios", "cache": "s3://farm/rt?x=s3cret", "cache_write": true}));
    assert!(named.contains("stored in the shared cache `s3://farm/rt`") && !named.contains("s3cret"), "{named}");
    assert!(asks(json!({"platform": "ios", "cache_write": true})).contains("this Mac's shared runtime cache"));
    assert!(!asks(json!({"platform": "ios", "cache": "s3://farm/rt"})).contains("stored"));
    let installed = asks(json!({"platform": "ios", "items": ["ios:23E244"], "source": "installed", "cache": "s3://farm/rt?x=s3cret"}));
    assert!(installed.contains("ios:23E244") && installed.contains("the shared cache `s3://farm/rt`"), "{installed}");
    assert!(installed.contains("nothing is downloaded") && !installed.contains("s3cret"), "{installed}");
}

/// `create {install: true}` (#2374) downloads a system image, so it is confirmed and runs with the
/// person's `confirm`, never the client's; a plain `create` is not asked about.
#[test]
fn create_with_install_is_confirmed_and_a_plain_create_is_not() {
    let open = Safety::default();
    let plain = json!({"name": "pixel", "platform": "android", "system_image": "36", "confirm": true});
    let Verdict::Go(prepared) = open.check(&TwoSets, "agent", "create", &plain) else { panic!("a plain create isn't asked about") };
    assert!(prepared.args(&plain).get("confirm").is_none(), "the client's own confirm never reaches the method");
    let args = json!({"name": "pixel", "platform": "android", "system_image": "36", "install": true, "confirm": false});
    let Verdict::Confirm(c, prepared) = open.check(&TwoSets, "agent", "create", &args) else { panic!("an install must be confirmed") };
    assert!(c.message.contains("system image `36`") && c.message.contains("`pixel`"), "{}", c.message);
    assert_eq!(prepared.args(&args)["confirm"], json!(true), "the method sees the person's yes, not the client's");
}

/// `tooling_cleanup` (#864) is two calls: the plan reads and is never asked about, and running it
/// (`dry_run: false`) is confirmed, with the devices it deletes named in what the user is asked,
/// and runs with the `confirm` the method wants. A read-only client may plan and can't run.
#[test]
fn a_cleanup_plan_reads_and_running_it_is_confirmed_naming_the_devices() {
    let open = Safety::default();
    for args in [json!({}), json!({"dry_run": true, "compact": true}), json!({"include_devices": true, "confirm": true})] {
        assert!(matches!(open.check(&TwoSets, "agent", "tooling_cleanup", &args), Verdict::Go(_)), "a plan isn't asked about: {args}");
    }
    let run = json!({"dry_run": false, "plan_token": "0123456789abcdef", "include_devices": true, "devices": ["tv"], "confirm": false});
    let Verdict::Confirm(c, prepared) = open.check(&TwoSets, "agent", "tooling_cleanup", &run) else { panic!("a run must be confirmed") };
    assert!(
        c.message.contains("0123456789abcdef") && c.message.contains("`tv`") && c.message.contains("with everything on them"),
        "{}",
        c.message
    );
    assert_eq!(prepared.args(&run)["confirm"], json!(true), "the method sees the person's yes, not the client's");
    let none = json!({"dry_run": false, "plan_token": "t"});
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "tooling_cleanup", &none) else { panic!("a run must be confirmed") };
    assert!(c.message.contains("no device is deleted"), "{}", c.message);
    let bulk = json!({"dry_run": false, "plan_token": "t", "include_devices": true, "all_devices": true, "confirm_all_devices": true});
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "tooling_cleanup", &bulk) else { panic!("a run must be confirmed") };
    assert!(c.message.contains("ALL the devices"), "{}", c.message);
    let read_only = Safety::new(Policy::parse(r#"{"default": {"read_only": true}}"#).expect("policy"), None);
    assert!(matches!(read_only.check(&TwoSets, "agent", "tooling_cleanup", &json!({})), Verdict::Go(_)), "a plan is a read");
    assert!(matches!(read_only.check(&TwoSets, "agent", "tooling_cleanup", &run), Verdict::Refuse(_)));
}

/// A client limited to some devices can delete only those through `tooling_cleanup`: each name in
/// `devices` is judged like any `device`, and `all_devices` (every AVD the plan lists) is refused.
#[test]
fn a_cleanup_run_respects_a_clients_device_limit() {
    let policy = Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy");
    let safety = Safety::new(policy, None);
    let run = |extra: Value| {
        let mut args = json!({"dry_run": false, "plan_token": "t", "include_devices": true});
        args.as_object_mut().expect("obj").extend(extra.as_object().expect("extra").clone());
        safety.check(&TwoSets, "agent", "tooling_cleanup", &args)
    };
    assert!(matches!(run(json!({"devices": ["phone"]})), Verdict::Confirm(..)), "its own device is asked about");
    assert!(matches!(run(json!({"devices": ["phone", "tablet"]})), Verdict::Refuse(_)), "one device it may not touch refuses the call");
    assert!(matches!(run(json!({"devices": ["phone"], "set": "B"})), Verdict::Refuse(_)), "a name in another set is another device");
    match run(json!({"all_devices": true, "confirm_all_devices": true})) {
        Verdict::Refuse(why) => assert!(why.contains("all_devices"), "{why}"),
        _ => panic!("all_devices must be refused for a limited client"),
    }
    assert!(matches!(run(json!({})), Verdict::Confirm(..)), "no device named: images only");
    let plan = json!({"include_devices": true});
    assert!(matches!(safety.check(&TwoSets, "agent", "tooling_cleanup", &plan), Verdict::Go(_)), "a plan only reads");
    // A client with no limit may delete them all (after the confirmation).
    let open = Safety::default();
    let bulk = json!({"dry_run": false, "plan_token": "t", "include_devices": true, "all_devices": true});
    assert!(matches!(open.check(&TwoSets, "agent", "tooling_cleanup", &bulk), Verdict::Confirm(..)));
}

/// `reclaim` (#1495): the plan reads, a run is confirmed with what its rule is and runs with the
/// person's yes; a client limited to some devices or read-only can't run one.
#[test]
fn a_reclaim_plan_reads_and_running_it_is_confirmed() {
    let open = Safety::default();
    for args in [json!({"unused_days": 14}), json!({"broken": true, "dry_run": true, "confirm": true})] {
        assert!(matches!(open.check(&TwoSets, "agent", "reclaim", &args), Verdict::Go(_)), "a plan isn't asked about: {args}");
    }
    let run = json!({"unused_days": 14, "kinds": ["device"], "dry_run": false, "plan_token": "0123456789abcdef", "confirm": false});
    let Verdict::Confirm(c, prepared) = open.check(&TwoSets, "agent", "reclaim", &run) else { panic!("a run must be confirmed") };
    assert!(
        c.message.contains("0123456789abcdef") && c.message.contains("unused_days: 14") && c.message.contains("devices"),
        "{}",
        c.message
    );
    assert_eq!(prepared.args(&run)["confirm"], json!(true), "the method sees the person's yes, not the client's");
    let limited = Safety::new(Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy"), None);
    match limited.check(&TwoSets, "agent", "reclaim", &run) {
        Verdict::Refuse(why) => assert!(why.contains("reclaim"), "{why}"),
        _ => panic!("a reclaim run must be refused for a limited client"),
    }
    assert!(matches!(limited.check(&TwoSets, "agent", "reclaim", &json!({"broken": true})), Verdict::Go(_)), "a plan only reads");
    let read_only = Safety::new(Policy::parse(r#"{"default": {"read_only": true}}"#).expect("policy"), None);
    assert!(matches!(read_only.check(&TwoSets, "agent", "reclaim", &json!({"orphaned": true})), Verdict::Go(_)));
    assert!(matches!(read_only.check(&TwoSets, "agent", "reclaim", &run), Verdict::Refuse(_)));
    assert!(matches!(read_only.check(&TwoSets, "agent", "storage", &json!({})), Verdict::Go(_)));
}

/// A backend whose reclaim plan selects seven items.
struct Plan7;

impl Backend for Plan7 {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        assert!(method != "reclaim" || params["dry_run"] == true, "a confirmation only reads the plan: {params}");
        assert!(params.get("confirm").is_none() && params.get("plan_token").is_none(), "{params}");
        let selected: Vec<Value> = (1..=7)
            .map(|n| json!({"id": format!("lane-{n}"), "name": format!("lane-{n}"), "kind": "device", "bytes": 1_000_000_000u64}))
            .collect();
        Ok(json!({"selected": selected, "count": 7, "reclaimable_bytes": 7_000_000_000u64, "plan_token": "0123456789abcdef"}))
    }
}

fn stale_token() -> Value {
    json!({"unused_days": 14, "dry_run": false, "plan_token": "ffffffffffffffff"})
}

#[test]
fn a_reclaim_confirmation_names_what_goes() {
    let open = Safety::default();
    let run = json!({"unused_days": 14, "dry_run": false, "plan_token": "0123456789abcdef"});
    let Verdict::Confirm(c, _) = open.check(&Plan7, "agent", "reclaim", &run) else { panic!("a run must be confirmed") };
    for part in ["delete 7 items (7.0 GB)", "`lane-1` (device, 1.0 GB)", "`lane-5`", "and 2 more", "token `0123456789abcdef`"] {
        assert!(c.message.contains(part), "{part}: {}", c.message);
    }
    assert!(!c.message.contains("lane-6"), "{}", c.message);
    // Named items run without a token: the sentence says so, never "token `?`".
    let named = json!({"items": ["lane-1"], "dry_run": false});
    let Verdict::Confirm(c, prepared) = open.check(&Plan7, "agent", "reclaim", &named) else { panic!("a run must be confirmed") };
    assert!(!c.message.contains('?') && c.message.contains("no reviewed plan token"), "{}", c.message);
    // It runs pinned to the plan the person was shown: a selection that changed since replans.
    assert_eq!(prepared.args(&named)["plan_token"], json!("0123456789abcdef"), "the run is pinned to the confirmed plan");
    let Verdict::Confirm(_, prepared) = open.check(&Plan7, "agent", "reclaim", &stale_token()) else { panic!("a run must be confirmed") };
    assert_eq!(prepared.args(&stale_token())["plan_token"], json!("ffffffffffffffff"), "a token the client sent is never replaced");
    // A token the selection no longer hashes to: the person is told the run deletes nothing.
    let stale = json!({"unused_days": 14, "dry_run": false, "plan_token": "ffffffffffffffff"});
    let Verdict::Confirm(c, _) = open.check(&Plan7, "agent", "reclaim", &stale) else { panic!("a run must be confirmed") };
    assert!(c.message.contains("has changed since that plan"), "{}", c.message);
    // A plan that can't be read is said so.
    assert!(reclaim_what(&run, Some(Err("no inventory".into()))).contains("couldn't be read now: no inventory"));
}

/// A trim's confirmation (#2751) says the devices stay, and sizes each by what the trim frees.
#[test]
fn a_trim_confirmation_says_the_devices_stay() {
    let run = json!({"trim": true, "dry_run": false, "plan_token": "0123456789abcdef"});
    let plan = json!({"plan_token": "0123456789abcdef", "reclaimable_bytes": 2_000_000_000u64, "selected": [
        {"id": "UDID-1", "name": "lane-1", "kind": "device", "bytes": 3_000_000_000u64, "trim": {"bytes": 2_000_000_000u64}}]});
    let m = reclaim_what(&run, Some(Ok(plan)));
    for part in ["trim 1 item (2.0 GB)", "`lane-1` (UDID-1) (device, 2.0 GB)", "trim: true", "Trimmed devices stay"] {
        assert!(m.contains(part), "{part}: {m}");
    }
    assert!(!m.contains("Devices go with everything") && !m.contains("3.0 GB"), "{m}");
}

/// A dedupe's confirmation (#2750) says the devices stay, and sizes each by the files it replaces.
#[test]
fn a_dedupe_confirmation_says_the_devices_stay() {
    let run = json!({"dedupe": true, "dry_run": false, "plan_token": "0123456789abcdef"});
    let plan = json!({"plan_token": "0123456789abcdef", "reclaimable_bytes": 500_000_000u64, "selected": [
        {"id": "UDID-1", "name": "lane-1", "kind": "device", "bytes": 3_000_000_000u64, "dedupe": {"bytes": 500_000_000u64}}]});
    let m = reclaim_what(&run, Some(Ok(plan)));
    for part in ["dedupe 1 item (500.0 MB)", "`lane-1` (UDID-1) (device, 500.0 MB)", "dedupe: true", "Deduped devices stay"] {
        assert!(m.contains(part), "{part}: {m}");
    }
    assert!(!m.contains("Devices go with everything") && !m.contains("3.0 GB"), "{m}");
}

/// An iOS cleanup names no device, so a client limited to some devices can't run one; an open
/// client is told what goes (runtimes and caches), not the SDK's text.
#[test]
fn an_ios_cleanup_run_is_refused_for_a_limited_client_and_described_for_others() {
    let limited = Safety::new(Policy::parse(r#"{"default": {"devices": ["U-A-PHONE"]}}"#).expect("policy"), None);
    let run = json!({"platform": "ios", "dry_run": false, "plan_token": "0123456789abcdef"});
    match limited.check(&TwoSets, "agent", "tooling_cleanup", &run) {
        Verdict::Refuse(why) => assert!(why.contains("platform: ios"), "{why}"),
        _ => panic!("an iOS cleanup run must be refused for a limited client"),
    }
    let plan = json!({"platform": "ios"});
    assert!(matches!(limited.check(&TwoSets, "agent", "tooling_cleanup", &plan), Verdict::Go(_)), "a plan only reads");
    let Verdict::Confirm(c, _) = Safety::default().check(&TwoSets, "agent", "tooling_cleanup", &run) else {
        panic!("a run must be confirmed")
    };
    assert!(c.message.contains("runtimes") && c.message.contains("caches") && !c.message.contains("from the SDK"), "{}", c.message);
}

/// The performance store's deletions (#727): a record and its artifact, and a retention that drops
/// history (`records_gb: 0` deletes every record) confirm for every client, with no device named.
#[test]
fn deleting_performance_history_is_confirmed() {
    let safety = Arc::new(Safety::default());
    let delete = safety.check(&TwoSets, "agent", "perf_record_delete", &json!({"id": "hprof-1-abc"}));
    let Verdict::Confirm(c, _) = delete else { panic!("perf_record_delete must be confirmed") };
    assert!(c.message.contains("`hprof-1-abc`") && c.message.contains("heap dump"), "{}", c.message);
    let retention = safety.check(&TwoSets, "agent", "perf_retention", &json!({"records_gb": 0}));
    let Verdict::Confirm(c, _) = retention else { panic!("perf_retention must be confirmed") };
    assert!(c.message.contains("records_gb: 0"), "{}", c.message);
    // An agent's own `confirm: true` doesn't skip the question.
    assert!(matches!(safety.check(&TwoSets, "agent", "perf_retention", &json!({"raw_h": 1, "confirm": true})), Verdict::Confirm(..)));
    // Reading the settings (no limit named) needs no confirmation.
    assert!(matches!(safety.check(&TwoSets, "agent", "perf_retention", &json!({})), Verdict::Go(_)));
    // A kept memory artifact (#686) is deleted the same way; listing and fetching them don't ask.
    let artifact = safety.check(&TwoSets, "agent", "mem_artifact_delete", &json!({"id": "hprof-1-abc"}));
    let Verdict::Confirm(c, _) = artifact else { panic!("mem_artifact_delete must be confirmed") };
    assert!(c.message.contains("`hprof-1-abc`") && c.message.contains("heap dump"), "{}", c.message);
    assert!(may_confirm("mem_artifact_delete") && !tools::read_only("mem_artifact_delete"));
    for m in ["mem_artifacts", "mem_artifact"] {
        assert!(matches!(safety.check(&TwoSets, "agent", m, &json!({"id": "hprof-1-abc"})), Verdict::Go(..)), "{m}");
    }
    // Reading the history doesn't ask.
    assert!(matches!(safety.check(&TwoSets, "agent", "perf_records", &json!({})), Verdict::Go(..)));
    assert!(may_confirm("perf_retention") && may_confirm("perf_record_delete") && !may_confirm("perf_record_open"));
    // Neither is a read, so a read-only client is refused both.
    assert!(!tools::read_only("perf_retention") && !tools::read_only("perf_record_delete"));
}

/// `recording_events` reads redacted rows like any read; `reveal: true` returns what was typed and
/// sent, so it confirms and a read-only client is refused it, as `network_flows {reveal}` is.
#[test]
fn revealing_a_recordings_rows_is_confirmed_and_not_a_read() {
    let id = "rec-20261130T121500-a3f9";
    let safety = Arc::new(Safety::default());
    let rows = json!({"id": id, "track": "events"});
    assert!(matches!(safety.check(&TwoSets, "agent", "recording_events", &rows), Verdict::Go(..)));
    let revealed = json!({"id": id, "track": "logs", "reveal": true});
    let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "recording_events", &revealed) else { panic!("reveal must be confirmed") };
    assert!(c.message.contains("unredacted") && c.message.contains("`logs`") && c.message.contains(id), "{}", c.message);
    assert!(may_confirm("recording_events") && confirm_sentence("recording_events").contains("reveal: true"));
    assert!(tools::read_only("recording_events") && !tools::read_only_call("recording_events", &revealed));
    assert!(tools::read_only_call("recording_frame", &json!({"id": id, "t_ns": 0})));
    let ro = Arc::new(Safety::new(Policy::default().with_default(|p| p.read_only = true), None));
    assert!(matches!(ro.check(&TwoSets, "bot", "recording_events", &rows), Verdict::Go(..)));
    let Verdict::Refuse(why) = ro.check(&TwoSets, "bot", "recording_events", &revealed) else { panic!("refused") };
    assert!(why.starts_with(REFUSED) && why.contains("read-only"), "{why}");
}

/// The answer's `url` opens a recording's rows and attachments with `reveal: true`, so it is asked for as
/// `recording_events`' is (#6293).
#[test]
fn a_url_that_reveals_a_recording_is_confirmed_and_not_a_read() {
    let revealed = json!({"id": "rec-20261130T121500-a3f9", "reveal": true});
    let safety = Arc::new(Safety::default());
    let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "recording_files", &revealed) else { panic!("reveal must be confirmed") };
    assert!(c.message.contains("unredacted") && c.message.contains("rec-20261130T121500-a3f9"), "{}", c.message);
    let ro = Arc::new(Safety::new(Policy::default().with_default(|p| p.read_only = true), None));
    let Verdict::Refuse(why) = ro.check(&TwoSets, "bot", "recording_files", &revealed) else { panic!("refused") };
    assert!(why.starts_with(REFUSED) && why.contains("read-only"), "{why}");
    let guard = ro.guard(Arc::new(TwoSets), "bot");
    assert!(guard.call("recording_files", &revealed).expect_err("guard").contains("read-only"));
    // Nor does a ticket made before the policy changed open them.
    let open = |reveal| guard.recording_file("rec-20261130T121500-a3f9", "manifest.json", reveal).err().expect("no recordings here");
    assert!(open(true).starts_with(REFUSED) && !open(false).starts_with(REFUSED));
}

/// `recording` is a read, and with `reveal` it is asked for as `recording_events`' is; what else the call does is said too.
#[test]
fn a_revealed_manifest_is_confirmed_and_not_a_read() {
    let id = "rec-20261130T121500-a3f9";
    let safety = Arc::new(Safety::default());
    let ro = Arc::new(Safety::new(Policy::default().with_default(|p| p.read_only = true), None));
    for (args, read) in [(json!({"id": id}), true), (json!({"id": id, "reveal": false}), true), (json!({"id": id, "keep": true}), false)] {
        assert!(matches!(safety.check(&TwoSets, "agent", "recording", &args), Verdict::Go(..)), "{args}");
        assert_eq!(matches!(ro.check(&TwoSets, "bot", "recording", &args), Verdict::Go(..)), read, "{args}");
    }
    let revealed = json!({"id": id, "reveal": true});
    let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "recording", &revealed) else { panic!("reveal must be confirmed") };
    assert!(c.message.contains("unredacted") && c.message.contains(id) && !c.message.contains("pruned"), "{}", c.message);
    let unpin = json!({"id": id, "reveal": true, "keep": false});
    let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "recording", &unpin) else { panic!("reveal must be confirmed") };
    assert!(c.message.contains("let it be pruned") && !c.message.contains("label to"), "{}", c.message);
    for (more, said) in [
        (json!({"keep": false, "label": "crash"}), &["let it be pruned", "set its label to \"crash\""][..]),
        (json!({"keep": true, "label": ""}), &["pin it against pruning", "clear its label"][..]),
        (json!({"label": "crash"}), &["set its label to \"crash\""][..]),
    ] {
        let mut args = revealed.clone();
        args.as_object_mut().expect("an object").extend(more.as_object().expect("an object").clone());
        let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "recording", &args) else { panic!("reveal must be confirmed") };
        assert!(said.iter().all(|s| c.message.contains(s)), "{more}: {}", c.message);
    }
    assert!(may_confirm("recording") && confirm_sentence("recording").contains("reveal: true"));
    assert!(tools::read_only("recording") && !tools::read_only_call("recording", &revealed));
    let Verdict::Refuse(why) = ro.check(&TwoSets, "bot", "recording", &revealed) else { panic!("refused") };
    assert!(why.starts_with(REFUSED) && why.contains("read-only"), "{why}");
    assert!(ro.guard(Arc::new(TwoSets), "bot").call("recording", &revealed).expect_err("guard").contains("read-only"));
}

/// An import only adds a track, or with `replace` deletes the one there: that is asked about, with
/// the track and the recording named (#6296).
#[test]
fn replacing_a_track_is_confirmed_and_adding_one_is_not() {
    let safety = Arc::new(Safety::default());
    let import = |more: Value| {
        let mut args =
            json!({"id": "rec-20261130T121500-a3f9", "track": "agent", "rows": [{"kind": "point", "title": "hunter2", "t_ns": 0}]});
        if let Some(replace) = more.get("replace") {
            args["replace"] = replace.clone();
        }
        safety.check(&TwoSets, "agent", "recording_track_import", &args)
    };
    assert!(matches!(import(json!({})), Verdict::Go(..)));
    assert!(matches!(import(json!({"replace": false})), Verdict::Go(..)));
    let Verdict::Confirm(c, _) = import(json!({"replace": true})) else { panic!("a replace must be confirmed") };
    assert!(c.message.contains("`agent`") && c.message.contains("rec-20261130T121500-a3f9"), "{}", c.message);
    assert!(c.message.contains("can't be brought back") && !c.message.contains("hunter2"), "{}", c.message);
    assert!(may_confirm("recording_track_import") && confirm_sentence("recording_track_import").contains("replace: true"));
}

/// `recording_export` writes a file, so a read-only client is refused it, and above all its
/// `reveal: true` (secrets as recorded, written out, a bundle's attachments too); any other client
/// confirms a reveal, and its guard refuses whatever reaches it (#1051).
#[test]
fn a_read_only_client_is_refused_a_revealing_export_and_others_confirm_it() {
    let id = "rec-20261130T121500-a3f9";
    let revealed = json!({"id": id, "format": "bundle", "path": "/tmp/r.tar", "reveal": true});
    let ro = Arc::new(Safety::new(Policy::default().with_default(|p| p.read_only = true), None));
    let Verdict::Refuse(why) = ro.check(&TwoSets, "bot", "recording_export", &revealed) else { panic!("refused") };
    assert!(why.starts_with(REFUSED) && why.contains("read-only"), "{why}");
    assert!(ro.guard(Arc::new(TwoSets), "bot").call("recording_export", &revealed).expect_err("guard").contains("read-only"));
    assert!(!tools::read_only_call("recording_export", &revealed));
    let safety = Arc::new(Safety::default());
    assert!(matches!(safety.check(&TwoSets, "agent", "recording_export", &revealed), Verdict::Confirm(..)), "reveal is confirmed");
    assert!(confirm_sentence("recording_export").contains("reveal: true"));
}

/// A program that copies a recording (#6298): a read-only client may list what there is and not hold it, and the
/// question about a forced delete says whose files go.
#[test]
fn copying_a_recording_is_a_read_and_a_forced_delete_says_that_it_may_be_held() {
    let id = "rec-20261130T121500-a3f9";
    let ro = Arc::new(Safety::new(Policy::default().with_default(|p| p.read_only = true), None));
    assert!(matches!(ro.check(&TwoSets, "bot", "recording_files", &json!({"id": id, "wait_ms": 5})), Verdict::Go(..)));
    let safety = Arc::new(Safety::default());
    for (tool, args) in [("recording_hold", json!({"id": id})), ("recording_release", json!({"id": id, "hold": "hold-1"}))] {
        assert!(matches!(ro.check(&TwoSets, "bot", tool, &args), Verdict::Refuse(..)), "{tool}");
        assert!(matches!(safety.check(&TwoSets, "agent", tool, &args), Verdict::Go(..)), "{tool}");
    }
    let asked = |args: Value| {
        let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "recording_delete", &args) else {
            panic!("a delete must be confirmed")
        };
        c.message
    };
    let (plain, forced) = (asked(json!({"id": id})), asked(json!({"id": id, "force": true})));
    assert!(plain.contains(id) && !plain.contains("holds it"), "{plain}");
    assert!(forced.contains(id) && forced.contains("even if a program holds it"), "{forced}");

    // Held now: the question says by whom, and until when.
    let holds = json!([{"label": "web player", "ttl_s": 60, "until_unix_ms": 1_700_000_000_000_u64}, {"label": null, "ttl_s": 90, "until_unix_ms": null}]);
    let asked = |answer: Result<Value, String>, args: Value| {
        let fake = crate::backend::fake::Fake::default();
        fake.answer("record_status", answer);
        let Verdict::Confirm(c, _) = safety.check(&fake, "agent", "recording_delete", &args) else { panic!("a delete must be confirmed") };
        assert_eq!(fake.called("record_status"), [json!({"id": id})]);
        c.message
    };
    let held = "it is held now by `web player` until 2023-11-14 22:13:20 UTC, a program that gave no label until 90 s after it ends";
    let plain = asked(Ok(json!({"holds": holds})), json!({"id": id}));
    assert!(plain.contains(&format!("{held}, so without `force` it is refused")), "{plain}");
    let forced = asked(Ok(json!({"holds": holds})), json!({"id": id, "force": true}));
    assert!(forced.contains(held) && !forced.contains("refused"), "{forced}");
    for unread in [Err("no".to_owned()), Ok(json!({"holds_error": "damaged"}))] {
        assert!(asked(unread, json!({"id": id})).contains("couldn't be read"));
    }
}

/// #6298: the question names who holds the recording, so a client limited to some devices isn't asked about one
/// of another device.
#[test]
fn a_limited_client_is_not_told_who_holds_another_devices_recording() {
    let policy = Policy::parse(r#"{"default": {"devices": ["phone"]}}"#).expect("policy");
    let safety = Arc::new(Safety::new(policy, None));
    let ask = |device: &str| {
        let fake = crate::backend::fake::Fake::default();
        fake.answer("recording", Ok(json!({"device": {"id": device}})));
        fake.answer("info", Ok(json!({"device": {"udid": device, "name": device, "state": "Booted"}})));
        fake.answer("record_status", Ok(json!({"holds": [{"label": "secret project", "ttl_s": 60, "until_unix_ms": null}]})));
        let verdict = safety.check(&fake, "bot", "recording_delete", &json!({"id": "rec-1"}));
        (verdict, fake.called("record_status").len())
    };
    let (Verdict::Refuse(why), 0) = ask("other") else { panic!("another device's recording isn't asked about, nor its holds read") };
    assert!(why.starts_with(REFUSED) && !why.contains("secret project"), "{why}");
    let (Verdict::Confirm(c, _), 1) = ask("phone") else { panic!("its own is") };
    assert!(c.message.contains("secret project"), "{}", c.message);
}

/// HTTPS inspection (#182): turning it on (or off) is confirmed for every client, a read-only
/// client may list flows but not ask for their secrets, and any other client confirms that.
#[test]
fn inspection_is_confirmed_and_revealing_secrets_is_not_a_read() {
    let safety = Arc::new(Safety::default());
    let on = safety.check(&TwoSets, "agent", "network_inspect", &json!({"device": "phone", "on": true}));
    let Verdict::Confirm(c, _) = on else { panic!("network_inspect must be confirmed") };
    assert!(c.message.contains("trust this host's simee root CA") && c.message.contains("`phone`"), "{}", c.message);
    let off = safety.check(&TwoSets, "agent", "network_inspect", &json!({"device": "phone", "on": false}));
    assert!(matches!(off, Verdict::Confirm(..)), "off changes the device's trust too");
    // An agent's own `confirm: true` doesn't skip the question.
    assert!(matches!(
        safety.check(&TwoSets, "agent", "network_inspect", &json!({"device": "phone", "on": true, "confirm": true})),
        Verdict::Confirm(..)
    ));
    // Listing is a read; revealing is not, and is confirmed.
    assert!(matches!(safety.check(&TwoSets, "agent", "network_flows", &json!({"device": "phone"})), Verdict::Go(..)));
    assert!(matches!(safety.check(&TwoSets, "agent", "network_flows", &json!({"device": "phone", "reveal": false})), Verdict::Go(..)));
    let reveal = safety.check(&TwoSets, "agent", "network_flows", &json!({"device": "phone", "reveal": true, "seq": 4}));
    let Verdict::Confirm(c, _) = reveal else { panic!("reveal must be confirmed") };
    assert!(c.message.contains("unredacted"), "{}", c.message);
    assert!(may_confirm("network_flows") && may_confirm("network_inspect"));
    assert!(tools::read_only("network_flows") && !tools::read_only_call("network_flows", &json!({"reveal": true})));
    // A read-only client: listing goes, revealing and turning inspection on are refused.
    let ro = Arc::new(Safety::new(Policy::default().with_default(|p| p.read_only = true), None));
    assert!(matches!(ro.check(&TwoSets, "bot", "network_flows", &json!({"device": "phone"})), Verdict::Go(..)));
    for (tool, args) in
        [("network_flows", json!({"device": "phone", "reveal": true})), ("network_inspect", json!({"device": "phone", "on": true}))]
    {
        let Verdict::Refuse(why) = ro.check(&TwoSets, "bot", tool, &args) else { panic!("{tool} must be refused") };
        assert!(why.starts_with(REFUSED) && why.contains("read-only"), "{why}");
    }
    // The guard under every call refuses it too, whatever reaches it.
    let guarded = ro.guard(Arc::new(TwoSets), "bot");
    assert!(guarded.call("network_flows", &json!({"device": "phone", "reveal": true})).expect_err("guard").contains("read-only"));
    assert!(guarded.call("network_flows", &json!({"device": "phone"})).is_ok());
    assert!(confirm_sentence("network_flows").contains("reveal: true"));
    // A HAR export writes a file: not a read, but asked about only when it writes secrets.
    let har = json!({"device": "phone", "path": "/tmp/x.har"});
    assert!(matches!(safety.check(&TwoSets, "agent", "network_har", &har), Verdict::Go(..)));
    // It replaces a host file whatever it holds, so the method is `Danger` (the tool says destructive).
    assert_eq!(sim_api::catalog::effect("network_har"), Some(sim_api::catalog::Effect::Danger));
    for (extra, says) in [("bodies", "bodies"), ("reveal", "bearer tokens")] {
        let mut args = har.clone();
        args[extra] = json!(true);
        let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "network_har", &args) else { panic!("{extra} must be confirmed") };
        assert!(c.message.contains("/tmp/x.har") && c.message.contains(says), "{}", c.message);
    }
    assert!(may_confirm("network_har") && confirm_sentence("network_har").contains("bodies: true"));
    let Verdict::Refuse(why) = ro.check(&TwoSets, "bot", "network_har", &har) else { panic!("a read-only client writes no file") };
    assert!(why.contains("read-only"), "{why}");
    // A replay sends a request again with the device's credentials: asked every time, never by a
    // read-only client.
    let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "network_replay", &json!({"device": "phone", "flow": 7})) else {
        panic!("a replay must be confirmed")
    };
    assert!(c.message.contains("request 7") && c.message.contains("twice") && !c.message.contains("unredacted"), "{}", c.message);
    let Verdict::Confirm(c, _) = safety.check(&TwoSets, "agent", "network_replay", &json!({"device": "phone", "flow": 7, "reveal": true}))
    else {
        panic!("a replay must be confirmed")
    };
    assert!(c.message.contains("unredacted"), "{}", c.message);
    let Verdict::Refuse(why) = ro.check(&TwoSets, "bot", "network_replay", &json!({"device": "phone", "flow": 7})) else {
        panic!("a read-only client can't replay")
    };
    assert!(why.contains("read-only"), "{why}");
}

/// `trust: "manual"` is for an image without root (the API refuses it elsewhere), so its confirmation
/// says the person installs the CA.
#[test]
fn inspection_on_the_manual_path_says_the_person_installs_the_ca() {
    let safety = Arc::new(Safety::default());
    let ask = |args: Value| match safety.check(&TwoSets, "agent", "network_inspect", &args) {
        Verdict::Confirm(c, _) => c.message,
        _ => panic!("network_inspect must be confirmed"),
    };
    let manual = ask(json!({"device": "phone", "on": true, "trust": "manual"}));
    assert!(manual.contains("for you to install") && manual.contains("stays trusted after inspection is turned off"), "{manual}");
    assert!(!manual.contains("make `phone` trust"), "simee makes nothing trusted on this path: {manual}");
    assert!(ask(json!({"device": "phone", "on": true})).contains("trust this host's simee root CA"));
}

/// A root CA's prompt names it (#885): the subject and SHA-256 parsed from the PEM, and the store.
#[test]
fn installing_a_ca_names_its_subject_and_fingerprint() {
    const PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";
    let safety = Arc::new(Safety::default());
    let ask = |args: Value| match safety.check(&TwoSets, "agent", "cert_install", &args) {
        Verdict::Confirm(c, _) => c.message,
        _ => panic!("cert_install must be confirmed"),
    };
    let m = ask(json!({"device": "phone", "pem": PEM, "scope": "user"}));
    let cert = sim_core::cert::Cert::parse(PEM.as_bytes()).expect("fixture parses");
    assert!(m.contains(&cert.subject) && m.contains(&cert.sha256) && m.contains("user CA store"), "{m}");
    assert!(m.contains("Example Root CA") && m.contains("f17c965e96132e569f8973da929c0c14380c63753a5c579dc1f9d0b03c614bf0"), "{m}");
    let junk = ask(json!({"device": "phone", "pem": "nope"}));
    assert!(junk.contains("can't read"), "{junk}");
}

/// A root CA changes what the device trusts as much as inspection does (#685): installing and
/// removing one are confirmed for every client, whatever its arguments say, and a read-only
/// client is refused both; listing is a read.
#[test]
fn installing_or_removing_a_ca_is_confirmed() {
    let safety = Arc::new(Safety::default());
    let install = safety.check(&TwoSets, "agent", "cert_install", &json!({"device": "phone", "pem": "-----BEGIN CERTIFICATE-----"}));
    let Verdict::Confirm(c, _) = install else { panic!("cert_install must be confirmed") };
    assert!(c.message.contains("add a root CA") && c.message.contains("system store") && c.message.contains("`phone`"), "{}", c.message);
    let user = safety.check(&TwoSets, "agent", "cert_install", &json!({"device": "phone", "pem": "x", "scope": "user", "confirm": true}));
    let Verdict::Confirm(c, _) = user else { panic!("an agent's own confirm: true doesn't skip the question") };
    assert!(c.message.contains("user CA store"), "{}", c.message);
    let remove = safety.check(&TwoSets, "agent", "cert_remove", &json!({"device": "phone", "fingerprint": "f17c965e96132e56"}));
    let Verdict::Confirm(c, _) = remove else { panic!("cert_remove must be confirmed") };
    assert!(c.message.contains("whose SHA-256 starts `f17c965e96132e56`"), "{}", c.message);
    let full = "f17c965e96132e569f8973da929c0c14380c63753a5c579dc1f9d0b03c614bf0";
    let remove = safety.check(&TwoSets, "agent", "cert_remove", &json!({"device": "phone", "fingerprint": full}));
    let Verdict::Confirm(c, _) = remove else { panic!("cert_remove must be confirmed") };
    assert!(c.message.contains(&format!("with SHA-256 `{full}`")) && !c.message.contains("starts"), "{}", c.message);
    assert!(matches!(safety.check(&TwoSets, "agent", "certs", &json!({"device": "phone"})), Verdict::Go(..)));
    assert!(may_confirm("cert_install") && may_confirm("cert_remove") && !may_confirm("certs"));
    let ro = Arc::new(Safety::new(Policy::default().with_default(|p| p.read_only = true), None));
    assert!(matches!(ro.check(&TwoSets, "bot", "certs", &json!({"device": "phone"})), Verdict::Go(..)));
    for tool in ["cert_install", "cert_remove"] {
        let Verdict::Refuse(why) = ro.check(&TwoSets, "bot", tool, &json!({"device": "phone"})) else { panic!("{tool} must be refused") };
        assert!(why.starts_with(REFUSED) && why.contains("read-only"), "{why}");
    }
}

/// An iOS device and an AVD both named `x`, as `info` answers by `platform`; the iOS device is
/// linked to a watch the AVD has no counterpart of.
struct SameName;

impl Backend for SameName {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "links" => Ok(json!([{"id": "PAIR", "members": [
                {"device": "IOS-X", "name": "x", "running": false},
                {"device": "IOS-WATCH", "name": "watch", "running": false},
            ]}])),
            "info" => {
                let udid = if params["platform"] == "ios" { "IOS-X" } else { "AVD-X" };
                Ok(json!({"device": {"udid": udid, "name": "x", "state": "Shutdown"}}))
            }
            other => Err(format!("unexpected {other}")),
        }
    }
}

#[test]
fn a_policy_judges_the_device_the_platform_picks_when_an_ios_device_and_an_avd_share_a_name() {
    let guard = |devices: &str| {
        let policy = Policy::parse(&format!(r#"{{"default": {{"devices": [{devices}]}}}}"#)).expect("policy");
        Arc::new(Safety::new(policy, None)).guard(Arc::new(SameName), "agent")
    };
    // `platform` reaches the check: the same `device` is IOS-X or AVD-X by it.
    let only_avd = guard(r#""AVD-X""#);
    let refused = only_avd.call("boot", &json!({"device": "x", "platform": "ios"})).expect_err("the iOS device isn't listed");
    assert!(refused.starts_with(REFUSED) && refused.contains("IOS-X"), "{refused}");
    assert_eq!(only_avd.call("boot", &json!({"device": "x", "platform": "android"})), Err("unexpected boot".into()), "the AVD is");
    // The companions are the picked device's links: the iOS device's watch is unlisted, the AVD has none.
    let both = guard(r#""AVD-X", "IOS-X""#);
    let refused = both.call("boot", &json!({"device": "x", "platform": "ios", "companions": true})).expect_err("the watch isn't listed");
    assert!(refused.starts_with(REFUSED) && refused.contains("IOS-WATCH"), "{refused}");
    assert_eq!(
        both.call("boot", &json!({"device": "x", "platform": "android", "companions": true})),
        Err("unexpected boot".into()),
        "the AVD's links are read, and it has none"
    );
    // A device tool's schema lists `platform`, so a guarded client may send it.
    assert_eq!(tools::unknown_arguments("boot", &json!({"device": "x", "platform": "ios"})), None);
    assert_eq!(tools::unknown_arguments("shutdown", &json!({"device": "x", "platform": "ios"})), None);
}

/// One AVD, id `pixel` (display name `Studio Phone`), running as `emulator-5554`. Asked for
/// `android`, `info` finds it by any case, by its serial and as `booted`, as the stock lookups do;
/// asked for `ios`, every name is a simulator with its own UDID, and a `set` is a different
/// device set whose simulators have other UDIDs; asked for no platform, `booted` is ambiguous
/// while the AVD runs. A simulator is also named `Studio Phone`, like the AVD's display name.
struct CameraSources;

impl Backend for CameraSources {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "info" => {
                let query = params["device"].as_str().unwrap_or("");
                let avd = ["pixel", "emulator-5554", "booted"].iter().any(|n| query.eq_ignore_ascii_case(n));
                let avd_row = json!({"udid": "pixel", "name": "Studio Phone", "state": "Booted"});
                let sim = || {
                    let custom = if params.get("set").is_some() { "CUSTOM-" } else { "" };
                    json!({"udid": format!("{custom}SIM-{}", query.to_uppercase()), "name": query, "state": "Booted"})
                };
                let device = match params["platform"].as_str() {
                    Some("android") if avd => avd_row,
                    // Android Studio's display name finds the AVD too, as `Android::device` does.
                    Some("android") if query == "Studio Phone" => avd_row,
                    Some("android") => return Err(format!("no AVD `{query}`")),
                    Some(_) => sim(),
                    None if query == "booted" => return Err("`booted` is ambiguous: an iOS simulator and an AVD run".into()),
                    None if avd => avd_row,
                    None => sim(),
                };
                Ok(json!({"device": device}))
            }
            other => Err(format!("unexpected {other}")),
        }
    }
}

#[test]
fn a_camera_source_is_an_avd_only_by_its_exact_id_as_sim_api_describes_it() {
    let policy = Policy::parse(r#"{"default": {"devices": ["pixel", "SIM-OWN"]}}"#).expect("policy");
    let guard = Arc::new(Safety::new(policy, None)).guard(Arc::new(CameraSources), "agent");
    for platform in [None, Some("android"), Some("ios")] {
        let own = if platform == Some("ios") { "own" } else { "pixel" };
        let call = |source: &str| {
            let mut args = json!({"device": own, "source": source});
            if let Some(platform) = platform {
                args["platform"] = json!(platform);
            }
            guard.call("camera_link", &args)
        };
        // Only the exact-case AVD id is the AVD, whatever its display name is.
        assert_eq!(call("device:pixel"), Err("unexpected camera_link".into()), "{platform:?}");
        // Another case and an adb serial are the simulators sim-api films, which aren't listed.
        for source in ["device:PIXEL", "device:emulator-5554"] {
            let refused = call(source).expect_err("an unlisted simulator");
            assert!(refused.starts_with(REFUSED) && refused.contains("SIM-"), "{platform:?} {source}: {refused}");
        }
        // `booted` is the simulator whatever the call's platform, and never refused as ambiguous.
        let refused = call("device:booted").expect_err("the booted simulator isn't listed");
        assert!(refused.starts_with(REFUSED) && refused.contains("SIM-BOOTED"), "{platform:?}: {refused}");
    }
}

/// A renamed AVD is still the AVD by its id, and its display name is the simulator sim-api films.
#[test]
fn a_camera_source_naming_a_renamed_avd_by_its_display_name_is_the_simulator() {
    let only_avd = Arc::new(Safety::new(Policy::parse(r#"{"default": {"devices": ["pixel", "own"]}}"#).expect("policy"), None))
        .guard(Arc::new(CameraSources), "agent");
    // The id is the AVD, though its display name differs: allowed.
    assert_eq!(only_avd.call("camera_link", &json!({"device": "own", "source": "device:pixel"})), Err("unexpected camera_link".into()));
    // The display name is a simulator's name to sim-api: refused, not passed as the allowed AVD.
    let refused = only_avd
        .call("camera_link", &json!({"device": "own", "source": "device:Studio Phone"}))
        .expect_err("the simulator named like the AVD isn't listed");
    assert!(refused.starts_with(REFUSED) && refused.contains("SIM-STUDIO PHONE"), "{refused}");
    // Allowing the simulator's UDID is what lets that source through.
    let sim = Arc::new(Safety::new(Policy::parse(r#"{"default": {"devices": ["own", "SIM-STUDIO PHONE"]}}"#).expect("policy"), None))
        .guard(Arc::new(CameraSources), "agent");
    assert_eq!(sim.call("camera_link", &json!({"device": "own", "source": "device:Studio Phone"})), Err("unexpected camera_link".into()));
}

/// sim-api looks a source simulator up in the default set whatever the call's `set` says, so a
/// same-named simulator in a custom set doesn't stand for it.
#[test]
fn a_camera_source_is_judged_in_the_default_device_set_not_the_calls() {
    let guard = Arc::new(Safety::new(Policy::parse(r#"{"default": {"devices": ["own", "CUSTOM-SIM-TWIN"]}}"#).expect("policy"), None))
        .guard(Arc::new(CameraSources), "agent");
    let refused = guard
        .call("camera_link", &json!({"device": "own", "source": "device:twin", "set": "/tmp/custom"}))
        .expect_err("the default set's simulator isn't listed");
    assert!(refused.starts_with(REFUSED) && refused.contains("(SIM-TWIN)"), "{refused}");
}

/// A saved kind decides the platform the policy judges, so an AVD named like an unlisted simulator
/// can't stand for it: `ios:` is the simulator whatever AVD answers, `android:` the AVD.
#[test]
fn a_camera_source_with_a_kind_is_judged_as_that_kind() {
    let guard = Arc::new(Safety::new(Policy::parse(r#"{"default": {"devices": ["pixel", "own"]}}"#).expect("policy"), None))
        .guard(Arc::new(CameraSources), "agent");
    // The AVD's id, written as an AVD: allowed.
    assert_eq!(
        guard.call("camera_link", &json!({"device": "own", "source": "device:android:pixel"})),
        Err("unexpected camera_link".into())
    );
    // Written as a simulator, it is judged as one (here an unlisted one), never as an AVD.
    let refused = guard.call("camera_link", &json!({"device": "own", "source": "device:ios:twin"})).expect_err("a simulator");
    assert!(refused.starts_with(REFUSED) && refused.contains("SIM-TWIN"), "{refused}");
    // Written as an AVD, a name the AVD side doesn't have isn't passed as a simulator.
    let refused = guard.call("camera_link", &json!({"device": "own", "source": "device:android:twin"})).expect_err("no AVD");
    assert!(refused.contains("twin"), "{refused}");
}

/// A link saved while #1268 was live is a bare UDID: it is a simulator, judged as one, even when an
/// AVD of that id exists (as the feed opens it).
#[test]
fn a_bare_udid_camera_source_is_judged_as_the_simulator_though_an_avd_has_the_id() {
    const UDID: &str = "0000AAAA-1111-4222-8333-444455556666";
    let guard = Arc::new(Safety::new(Policy::parse(r#"{"default": {"devices": ["pixel", "own"]}}"#).expect("policy"), None))
        .guard(Arc::new(CameraSources), "agent");
    let refused = guard.call("camera_link", &json!({"device": "own", "source": format!("device:{UDID}")})).expect_err("a simulator");
    assert!(refused.starts_with(REFUSED) && refused.contains(&format!("SIM-{UDID}")), "{refused}");
}

/// A name an AVD and a simulator both answer to, written with no kind, is judged as both: allowing
/// the AVD isn't allowing the simulator. An `android:` link is an exact AVD id or refused, so an AVD
/// made later under a serial or display name can't take it over.
#[test]
fn a_bare_camera_source_both_kinds_answer_to_is_judged_as_both_and_android_needs_an_exact_id() {
    struct Twin;
    impl Backend for Twin {
        fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
            let (query, platform) = (params["device"].as_str().unwrap_or(""), params["platform"].as_str());
            match (method, platform, query) {
                ("info", Some("android"), "twin") => Ok(json!({"device": {"udid": "twin", "name": "Twin", "state": "Booted"}})),
                // A serial is found by the console port's AVD, whose id differs.
                ("info", Some("android"), "emulator-5554") => Ok(json!({"device": {"udid": "pixel", "name": "Pixel", "state": "Booted"}})),
                ("info", Some("android"), q) => Err(format!("no AVD `{q}`")),
                ("info", _, "twin") => Ok(json!({"device": {"udid": "SIM-TWIN", "name": "Sim Twin", "state": "Booted"}})),
                ("info", _, q) => Ok(json!({"device": {"udid": q, "name": q, "state": "Booted"}})),
                (other, ..) => Err(format!("unexpected {other}")),
            }
        }
    }
    let guard = Arc::new(Safety::new(Policy::parse(r#"{"default": {"devices": ["own", "twin", "pixel"]}}"#).expect("policy"), None))
        .guard(Arc::new(Twin), "agent");
    let call = |source: &str| guard.call("camera_link", &json!({"device": "own", "source": source}));
    let refused = call("device:twin").expect_err("the simulator isn't listed");
    assert!(refused.starts_with(REFUSED) && refused.contains("SIM-TWIN"), "{refused}");
    assert_eq!(call("device:android:twin"), Err("unexpected camera_link".into()));
    // Resolved through the serial to another AVD, `android:emulator-5554` isn't an AVD's id.
    let refused = call("device:android:emulator-5554").expect_err("not an exact id");
    assert!(refused.starts_with(REFUSED) && refused.contains("emulator-5554"), "{refused}");
}

#[test]
fn a_setup_confirmation_names_the_request_and_the_license() {
    // A token no saved plan has: the request is still named, and the license the plan would accept.
    let args = json!({"xcode": "26.4", "runtimes": ["iOS", "watchOS"], "select": true, "plan_token": "fedcba9876543210"});
    let text = what_it_does("tooling_setup", &args, &[], None, &[]);
    for want in [
        "`fedcba9876543210`",
        "Xcode 26.4.0",
        "the iOS, watchOS runtimes",
        "xcode-select pointed at it",
        "YOU ACCEPT the Xcode and Apple SDKs Agreement",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
}

/// `fault` (#165) asks first when it kills an app (what `kill` asks about) or fills `/data`;
/// the other kinds, and a storage_fill that removes the fill, don't, and `confirm: true` from the
/// client never stands in for the person.
#[test]
fn a_fault_that_kills_or_fills_storage_is_confirmed() {
    let open = Safety::default();
    let kill = json!({"device": "phone", "kind": "kill", "bundle_id": "com.example.app"});
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "fault", &kill) else { panic!("fault kill must be confirmed") };
    assert!(c.message.contains("kill every process of `com.example.app`"), "{}", c.message);
    let fill = json!({"device": "phone", "kind": "storage_fill", "free_mib": 64});
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "fault", &fill) else { panic!("fault storage_fill must be confirmed") };
    assert!(c.message.contains("fill `/data`") && c.message.contains("64 MiB"), "{}", c.message);
    let ro = json!({"device": "phone", "kind": "readonly_data"});
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "fault", &ro) else { panic!("fault readonly_data must be confirmed") };
    assert!(c.message.contains("remount `/data` read-only"), "{}", c.message);
    let swipe = json!({"device": "phone", "kind": "kill_profile", "profile": "recents-swipe-kill", "bundle_id": "com.example.app"});
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "fault", &swipe) else { panic!("recents-swipe-kill must be confirmed") };
    assert!(c.message.contains("kill every process of `com.example.app`"), "{}", c.message);
    let hide = json!({"device": "phone", "kind": "package_hide", "bundle_id": "com.example.app"});
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "fault", &hide) else { panic!("package_hide must be confirmed") };
    assert!(c.message.contains("take `com.example.app` out of use"), "{}", c.message);
    for args in [kill, fill] {
        let mut with = args.clone();
        with["confirm"] = json!(true);
        assert!(matches!(open.check(&TwoSets, "agent", "fault", &with), Verdict::Confirm(..)), "{with}");
    }
    for args in [
        json!({"device": "phone", "kind": "storage_fill", "on": false}),
        json!({"device": "phone", "kind": "doze"}),
        json!({"device": "phone", "kind": "trim_memory", "pid": 7, "trim_level": "complete"}),
        json!({"device": "phone", "kind": "reset"}),
        json!({"device": "phone", "kind": "readonly_data", "on": false}),
        json!({"device": "phone", "kind": "package_disable", "bundle_id": "com.example.app", "on": false}),
        json!({"device": "phone", "kind": "kill_profile", "profile": "samsung-sleeping", "bundle_id": "com.example.app"}),
        json!({"device": "phone", "kind": "memory_pressure", "mb": 512}),
    ] {
        assert!(matches!(open.check(&TwoSets, "agent", "fault", &args), Verdict::Go(..)), "{args}");
    }
    assert!(may_confirm("fault") && !may_confirm("fault_state"));
    assert!(confirm_sentence("fault").contains("`kind: kill`"));
}

/// A device that doesn't exist is not asked about: the method says there is no such device.
#[test]
fn a_missing_device_is_not_confirmed() {
    struct Nothing;
    impl Backend for Nothing {
        fn call(&self, _: &str, params: &Value) -> Result<Value, String> {
            Err(format!("no device matches `{}`", params["device"].as_str().unwrap_or("")))
        }
    }
    let safety = Arc::new(Safety::default());
    for tool in ["shutdown", "delete", "erase"] {
        assert!(matches!(safety.check(&Nothing, "agent", tool, &json!({"device": "ghost"})), Verdict::Go(_)), "{tool}");
    }
}

/// `create {boot: true}` (#2374) started the device it made: a later `shutdown` of it by the same
/// client doesn't ask, as after a `boot`; a create that didn't boot leaves that question in place.
#[test]
fn a_device_a_create_booted_is_one_the_client_booted() {
    let safety = Safety::default();
    let shutdown = json!({"device": "phone"});
    assert!(matches!(safety.check(&TwoSets, "agent", "shutdown", &shutdown), Verdict::Confirm(..)), "not booted by this client");
    let args = json!({"name": "phone", "platform": "android", "system_image": "36"});
    safety.done("agent", "create", &Prepared::default(), &args, &json!({"udid": "U-A-PHONE"}));
    assert!(matches!(safety.check(&TwoSets, "agent", "shutdown", &shutdown), Verdict::Confirm(..)), "created, never booted");
    safety.done("agent", "create", &Prepared::default(), &args, &json!({"udid": "U-A-PHONE", "boot": {"state": "Booted"}}));
    assert!(matches!(safety.check(&TwoSets, "agent", "shutdown", &shutdown), Verdict::Go(..)), "booted by this client");
    assert!(matches!(safety.check(&TwoSets, "other", "shutdown", &shutdown), Verdict::Confirm(..)), "another client's device");
}

/// A backend that counts its calls and renames devices: `phone` is `U-1` until a `rename` makes it
/// `tablet`, and `delete` removes it.
struct Counting {
    calls: Mutex<Vec<String>>,
    names: Mutex<Vec<(String, String)>>,
}

impl Counting {
    fn new() -> Counting {
        Counting { calls: Mutex::default(), names: Mutex::new(vec![("U-1".into(), "phone".into())]) }
    }

    fn count(&self, method: &str) -> usize {
        self.calls.lock().expect("lock").iter().filter(|m| *m == method).count()
    }

    fn total(&self) -> usize {
        self.calls.lock().expect("lock").len()
    }
}

impl Backend for Counting {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        self.calls.lock().expect("lock").push(method.to_owned());
        let mut names = self.names.lock().expect("lock");
        match method {
            "info" => {
                let q = params["device"].as_str().unwrap_or("");
                let found = names.iter().find(|(u, n)| u == q || n == q || q == "booted").ok_or_else(|| format!("no device `{q}`"))?;
                Ok(json!({"device": {"udid": found.0, "name": found.1, "state": "Booted"}}))
            }
            "erase" => Err("erase failed".into()),
            "rename" => {
                names[0].1 = params["name"].as_str().unwrap_or("").to_owned();
                Ok(json!({}))
            }
            "delete" => {
                names.clear();
                Ok(json!({}))
            }
            _ => Ok(json!({})),
        }
    }
}

fn limited(devices: &str) -> (Arc<Safety>, Arc<Counting>, Arc<dyn Backend>) {
    let policy = Policy::parse(&format!(r#"{{"default": {{"devices": [{devices}]}}}}"#)).expect("policy");
    let safety = Arc::new(Safety::new(policy, None));
    let backend = Arc::new(Counting::new());
    let guarded = safety.guard(backend.clone(), "agent");
    (safety, backend, guarded)
}

/// Efficiency (#2730): a device-limited client's call cost a policy `info` and the call's own.
#[test]
fn a_limited_clients_repeated_calls_resolve_the_device_once() {
    let (_, backend, guarded) = limited(r#""phone""#);
    for method in ["tap", "screenshot", "observe", "tap", "tap"] {
        guarded.call(method, &json!({"device": "phone"})).expect(method);
    }
    assert_eq!(backend.count("info"), 1, "one resolution for five calls");
    assert_eq!(backend.total(), 6, "one `info`, then the five calls");
}

/// A device the client created, named by UDID, needs no `info` for the policy.
#[test]
fn a_created_udid_needs_no_info_for_the_policy() {
    let (safety, backend, guarded) = limited(r#""@created""#);
    let udid = "0123ABCD-0123-0123-0123-0123456789AB";
    safety.done("agent", "create", &Prepared::default(), &json!({}), &json!({"udid": udid}));
    guarded.call("tap", &json!({"device": udid})).expect("tap");
    assert_eq!(backend.count("info"), 0);
    // A name is not a UDID: it is resolved (and refused: not created by this client).
    assert!(guarded.call("tap", &json!({"device": "phone"})).is_err());
    assert_eq!(backend.count("info"), 1);
}

/// What the policy judged is never served after it changed: a lifecycle call through the server
/// forgets it, so a renamed device is judged by its new name and a deleted one is not found.
#[test]
fn a_renamed_or_deleted_device_is_never_served_from_the_cache() {
    let (safety, backend, guarded) = limited(r#""phone""#);
    guarded.call("tap", &json!({"device": "phone"})).expect("allowed by its name");
    // Another client's rename, which this server sees only as `done`.
    backend.names.lock().expect("lock")[0].1 = "tablet".into();
    safety.done("other", "rename", &Prepared::default(), &json!({}), &json!({}));
    let refused = guarded.call("tap", &json!({"device": "U-1"})).expect_err("`tablet` is not on the list");
    assert!(refused.starts_with(REFUSED), "{refused}");

    // The client's own rename, through its own guard, forgets before and after.
    let (_, backend, guarded) = limited(r#""phone", "tablet""#);
    guarded.call("tap", &json!({"device": "U-1"})).expect("phone");
    guarded.call("rename", &json!({"device": "U-1", "name": "tablet"})).expect("rename");
    guarded.call("tap", &json!({"device": "U-1"})).expect("tablet");
    assert_eq!(backend.count("info"), 2, "the rename is judged from the cache; the call after it resolves again");

    // A deletion: the next call is told the device is gone, not allowed from memory.
    guarded.call("delete", &json!({"device": "U-1"})).expect("delete");
    let gone = guarded.call("tap", &json!({"device": "U-1"})).expect_err("deleted");
    assert!(gone.contains("no device"), "{gone}");
}

/// Past its time to live an entry is looked up again, and `booted` (whichever device that is now) never is cached.
#[test]
fn a_resolution_expires_and_booted_is_never_cached() {
    let (safety, backend, guarded) = limited(r#""phone""#);
    guarded.call("tap", &json!({"device": "phone"})).expect("tap");
    safety.age_resolutions(RESOLUTION_TTL);
    guarded.call("tap", &json!({"device": "phone"})).expect("tap");
    assert_eq!(backend.count("info"), 2, "expired");
    let before = backend.count("info");
    for _ in 0..2 {
        guarded.call("tap", &json!({})).expect("booted");
    }
    assert_eq!(backend.count("info"), before + 2, "`booted` is resolved every time");
}

/// Every tool that changes what a device is forgets what the policy kept, before it runs.
#[test]
fn every_lifecycle_tool_forgets_the_kept_resolutions() {
    for tool in LIFECYCLE {
        let (safety, backend, guarded) = limited(r#""phone""#);
        guarded.call("tap", &json!({"device": "phone"})).expect("tap");
        guarded.call("tap", &json!({"device": "phone"})).expect("tap");
        assert_eq!(backend.count("info"), 1, "{tool}: kept");
        let _ = safety.check(&*backend, "other", tool, &json!({"device": "phone"}));
        safety.done("other", tool, &Prepared::default(), &json!({}), &json!({}));
        let before = backend.count("info");
        guarded.call("tap", &json!({"device": "phone"})).expect("tap");
        assert_eq!(backend.count("info"), before + 1, "{tool}: forgotten");
    }
    for tool in ["golden_ensure", "link", "unlink"] {
        assert!(LIFECYCLE.contains(&tool), "{tool}");
    }
}

/// A client with no policy that fails a lifecycle call may still have changed a device.
#[test]
fn an_unrestricted_clients_failed_lifecycle_call_forgets_too() {
    let policy = Policy::parse(r#"{"clients": {"agent": {"devices": ["phone"]}}}"#).expect("policy");
    let safety = Arc::new(Safety::new(policy, None));
    let backend = Arc::new(Counting::new());
    let guarded = safety.guard(backend.clone(), "agent");
    guarded.call("tap", &json!({"device": "phone"})).expect("tap");
    guarded.call("tap", &json!({"device": "phone"})).expect("tap");
    assert_eq!(backend.count("info"), 1);
    let free = safety.guard(backend.clone(), "free");
    assert!(free.call("erase", &json!({"device": "phone"})).is_err(), "the fake fails it");
    guarded.call("tap", &json!({"device": "phone"})).expect("tap");
    assert_eq!(backend.count("info"), 2, "looked up again after the failed erase");
}

/// `emulator-<port>` is whichever AVD runs on that port: looked up every time, like `booted`.
#[test]
fn an_emulator_serial_is_never_cached() {
    let (_, backend, guarded) = limited(r#""phone""#);
    let before = backend.count("info");
    for query in ["emulator-5554", "EMULATOR-5554"] {
        for _ in 0..2 {
            let _ = guarded.call("tap", &json!({"device": query}));
        }
    }
    assert_eq!(backend.count("info") - before, 4);
}

/// The cache never holds more than its cap.
#[test]
fn the_cache_has_a_cap() {
    let (safety, backend, _) = limited(r#""*""#);
    {
        let mut names = backend.names.lock().expect("lock");
        names.clear();
        names.extend((0..RESOLUTION_CAP + 10).map(|i| (format!("U-{i}"), format!("d{i}"))));
    }
    let guarded = safety.guard(backend.clone(), "agent");
    for i in 0..RESOLUTION_CAP + 10 {
        guarded.call("tap", &json!({"device": format!("d{i}")})).expect("tap");
    }
    assert!(safety.resolutions().entries.len() <= RESOLUTION_CAP);
}

/// #5506: a token reaches its session's device, so a client may only ask for one on a device it may touch.
#[test]
fn a_session_token_is_judged_by_its_sessions_device() {
    struct Sessions(std::sync::atomic::AtomicUsize);
    impl Backend for Sessions {
        fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
            match method {
                "sessions" => Ok(json!({"sessions": [{"session": "a", "device": "ci-1"}, {"session": "b", "device": "prod-1"}]})),
                "info" => Ok(json!({"device": {"udid": params["device"], "name": params["device"], "state": "Booted"}})),
                "session_token" => {
                    self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(json!({}))
                }
                other => Err(format!("unexpected {other}")),
            }
        }
    }
    let guarded = |policy: &str| {
        let backend = Arc::new(Sessions(Default::default()));
        (Arc::new(Safety::new(Policy::parse(policy).expect("policy"), None)).guard(backend.clone(), "agent"), backend)
    };
    let (limited, backend) = guarded(r#"{"default": {"devices": ["ci-*"]}}"#);
    for session in ["b", "gone", ""] {
        let refused = limited.call("session_token", &json!({"session": session})).expect_err(session);
        assert!(refused.starts_with(REFUSED), "{refused}");
    }
    assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(limited.call("session_token", &json!({"session": "a"})).is_ok());
    let (read_only, _) = guarded(r#"{"default": {"read_only": true}}"#);
    assert!(read_only.call("session_token", &json!({"session": "a"})).expect_err("a token acts").starts_with(REFUSED));
}

/// #5506: the grant is for the session's device as written and as resolved, and gives way to the server's policy.
#[test]
fn a_preauthorized_call_is_on_the_sessions_very_device() {
    /// `Pixel` is an AVD, and also the name of a simulator.
    struct Twins;
    impl Backend for Twins {
        fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
            let ios = params["platform"] == "ios";
            match (method, params["device"].as_str()) {
                ("info", Some("Pixel")) if ios => Ok(json!({"device": {"udid": "U-SIM", "name": "Pixel", "state": "Booted"}})),
                ("info", Some("Pixel" | "emulator-5554" | "booted")) => {
                    Ok(json!({"device": {"udid": "Pixel", "name": "Pixel", "state": "Booted"}}))
                }
                ("info", _) => Err("no device matches".into()),
                other => Err(format!("unexpected {other:?}")),
            }
        }
    }
    let with = |change: fn(&mut ClientPolicy)| {
        Safety::default().scoped(|p| {
            crate::scope::confine(p, "Pixel", "session:s-1");
            p.preauthorized = Some(crate::policy::Grant {
                session: "s-1".into(),
                tools: ["clear_container".to_owned(), "network_replay".to_owned()].into(),
            });
            change(p);
        })
    };
    let safety = with(|_| ());
    let check = |safety: &Safety, tool: &str, args: Value| safety.check(&Twins, "agent", tool, &args);
    match check(&safety, "clear_container", json!({"device": "Pixel", "bundle_id": "a", "confirm": true})) {
        Verdict::Go(prepared) => {
            assert_eq!(prepared.preauthorized.as_deref(), Some("s-1"));
            assert_eq!(prepared.args, Some(json!({"device": "Pixel", "bundle_id": "a"})), "the client's `confirm` never counts");
        }
        _ => panic!("preauthorized"),
    }
    for args in [
        json!({"device": "Pixel", "platform": "ios"}),
        json!({"device": "emulator-5554"}),
        json!({"device": "booted"}),
        json!({}),
        json!({"device": "Pixel", "set": "/other"}),
        json!({"device": ["Pixel"]}),
    ] {
        assert!(!matches!(check(&safety, "clear_container", args.clone()), Verdict::Go(_)), "{args}");
    }
    assert!(matches!(check(&safety, "uninstall", json!({"device": "Pixel"})), Verdict::Confirm(..)), "not named");
    // The server's own rules come first.
    let asks = with(|p| {
        let _ = p.confirm_also.insert("clear_container".into());
    });
    assert!(matches!(check(&asks, "clear_container", json!({"device": "Pixel"})), Verdict::Confirm(..)));
    let reads = with(|p| p.read_only = true);
    assert!(matches!(check(&reads, "clear_container", json!({"device": "Pixel"})), Verdict::Refuse(_)));
    // A grant with no session device behind it is none.
    let loose = with(|p| p.default_device = None);
    assert!(!matches!(check(&loose, "clear_container", json!({"device": "Pixel"})), Verdict::Go(_)));
}

/// `s1` on `U-A` (also named `phone`) and `s2` on `U-B`, each with an app it installed; the value is what
/// `sessions` answers, `null` for an error.
struct Farm(std::sync::Mutex<Value>);

impl Farm {
    fn new() -> Farm {
        Farm(std::sync::Mutex::new(json!([
            {"session": "s1", "owner": "ci", "lease": {"owner": "session:s1"}, "state": "open", "device": "U-A", "installed": ["com.mine"]},
            {"session": "s2", "owner": "ci", "lease": {"owner": "session:s2"}, "state": "open", "device": "U-B", "installed": ["com.theirs"]},
        ])))
    }
}

impl Backend for Farm {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        let sessions = self.0.lock().expect("sessions");
        match (method, params["device"].as_str().unwrap_or("booted")) {
            ("sessions", _) if sessions.is_null() => Err("the broker's state can't be read".into()),
            ("sessions", _) => Ok(json!({"sessions": *sessions})),
            ("info", q @ ("U-A" | "phone" | "booted")) => Ok(json!({"device": {"udid": "U-A", "name": q, "state": "Booted"}})),
            ("info", "U-B") => Ok(json!({"device": {"udid": "U-B", "name": "U-B", "state": "Booted"}})),
            (other, q) => Err(format!("unexpected {other} {q}")),
        }
    }
}

/// #5513: only an app the client's own session installed, on that session's device, is cleared unasked.
#[test]
fn a_session_clears_only_its_own_installed_app_without_a_confirmation() {
    let farm = Farm::new();
    let safety = Safety::default();
    let open = |safety: &Safety, client: &str, id: &str| {
        let opened = json!({"session": id, "owner": "ci", "lease": {"owner": format!("session:{id}")}});
        safety.done(client, "session_open", &Prepared::default(), &json!({}), &opened);
    };
    open(&safety, "agent", "s1");
    open(&safety, "other", "s2");
    let mine = json!({"device": "U-A", "existing": "com.mine", "reset_data": true, "owner": "session:s1"});
    let with = |extra: Value| {
        let mut args = mine.clone();
        for (k, v) in extra.as_object().expect("object") {
            args[k] = v.clone();
        }
        args
    };
    let asks = |safety: &Safety, client: &str, args: &Value| match safety.check(&farm, client, "install", args) {
        Verdict::Confirm(..) => true,
        Verdict::Go(_) => false,
        Verdict::Refuse(why) => panic!("{args}: {why}"),
    };
    assert!(!asks(&safety, "agent", &mine));
    // A name runs on the device it was judged as, whatever it names by then.
    let Verdict::Go(named) = safety.check(&farm, "agent", "install", &with(json!({"device": "phone"}))) else { panic!("its own app") };
    assert_eq!(named.args.expect("pinned")["device"], "U-A");

    for (client, extra, why) in [
        ("agent", json!({"owner": null}), "in no session"),
        ("agent", json!({"owner": "ci"}), "a name a client gave its session"),
        ("agent", json!({"owner": "session:s9"}), "a session that isn't there"),
        ("agent", json!({"owner": "session:s2", "device": "U-B", "existing": "com.theirs"}), "another client's session, by its owner"),
        ("other", json!({}), "this client's session, from another client"),
        ("agent", json!({"device": "U-B"}), "not the session's device"),
        ("agent", json!({"existing": "com.before"}), "on the device before the session, so not in its list"),
        ("agent", json!({"existing": "com.Mine"}), "another id"),
        ("agent", json!({"existing": ["com.mine"]}), "not an id"),
        ("agent", json!({"allow_destructive_recovery": true}), "an uninstall too"),
        ("agent", json!({"path": "/a.apk"}), "a build too"),
        ("agent", json!({"paths": ["/a.apk"]}), "builds too"),
        ("agent", json!({"user": 10}), "another user's data"),
        ("agent", json!({"set": "B"}), "another set's device"),
        ("agent", json!({"confirm": true, "owner": null}), "its own word for it"),
    ] {
        assert!(asks(&safety, client, &with(extra)), "{why}");
    }
    assert!(asks(&Safety::default(), "agent", &mine), "a restarted server doesn't know whose session it is");

    // What the broker says now is what counts.
    let live = farm.0.lock().expect("sessions").clone();
    for (field, value) in [("state", json!("closing")), ("device", json!("U-B")), ("installed", json!([])), ("installed", Value::Null)] {
        farm.0.lock().expect("sessions")[0][field] = value.clone();
        assert!(asks(&safety, "agent", &mine), "{field}: {value}");
        *farm.0.lock().expect("sessions") = live.clone();
    }
    *farm.0.lock().expect("sessions") = Value::Null;
    assert!(asks(&safety, "agent", &mine), "sessions can't be read");
    *farm.0.lock().expect("sessions") = live;
    assert!(!asks(&safety, "agent", &mine));

    // A snapshot may hold a person's app under the same id; a closed session holds nothing.
    safety.done("agent", "device_snapshot", &Prepared::default(), &json!({"action": "restore", "name": "n"}), &json!({}));
    assert!(asks(&safety, "agent", &mine), "after a restore");
    open(&safety, "agent", "s1");
    assert!(!asks(&safety, "agent", &mine));
    safety.done("agent", "session_close", &Prepared::default(), &json!({"session": "s1"}), &json!({}));
    assert!(asks(&safety, "agent", &mine), "closed");
}

/// #5513: a session-scoped token is one session's; a policy that asks for `install` always asks.
#[test]
fn a_scoped_token_clears_for_its_own_session_and_a_policy_can_ask_anyway() {
    let farm = Farm::new();
    let scoped = Safety::default().scoped(|p| p.owner = Some("session:s1".into()));
    let mine = json!({"device": "U-A", "existing": "com.mine", "reset_data": true, "owner": "session:s1"});
    let theirs = json!({"device": "U-B", "existing": "com.theirs", "reset_data": true, "owner": "session:s2"});
    assert!(matches!(scoped.check(&farm, "agent", "install", &mine), Verdict::Go(_)));
    assert!(matches!(scoped.check(&farm, "agent", "install", &theirs), Verdict::Refuse(_)), "another session's owner");
    let strict = Safety::default().scoped(|p| {
        p.owner = Some("session:s1".into());
        p.confirm_also.insert("install".into());
    });
    assert!(matches!(strict.check(&farm, "agent", "install", &mine), Verdict::Confirm(..)));
}

/// #5513: the devices a client is limited to come first, whatever its session installed.
#[test]
fn a_client_limited_to_some_devices_clears_only_there() {
    let farm = Farm::new();
    let mine = json!({"device": "U-A", "existing": "com.mine", "reset_data": true, "owner": "session:s1"});
    let limited = |only: &str| {
        let safety = Safety::default().scoped(|p| p.devices = Some(vec![only.into()]));
        safety.done(
            "agent",
            "session_open",
            &Prepared::default(),
            &json!({}),
            &json!({"session": "s1", "owner": "ci", "lease": {"owner": "session:s1"}}),
        );
        safety.check(&farm, "agent", "install", &mine)
    };
    assert!(matches!(limited("U-A"), Verdict::Go(_)));
    assert!(matches!(limited("U-B"), Verdict::Refuse(_)));
}

mod reach;

/// An install that would open the user's browser, or run their `xcodes` or `mas`, is asked about first (#3662).
#[test]
fn an_xcode_install_that_opens_the_browser_is_confirmed_with_its_address() {
    let open = Safety::default();
    for args in [json!({"action": "install", "version": "27.2"}), json!({"action": "install", "version": "27.2", "xip": null})] {
        let Verdict::Confirm(c, prepared) = open.check(&TwoSets, "agent", "tooling_xcode", &args) else { panic!("must be confirmed") };
        for want in ["https://developer.apple.com/services-account/download?path=", "in your browser", "Xcode 27.2"] {
            assert!(c.message.contains(want), "{want}: {}", c.message);
        }
        assert!(prepared.args(&args).get("confirm").is_none(), "the method takes no `confirm`");
    }
    let stock = json!({"action": "install", "version": "27.2", "backend": "stock"});
    let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "tooling_xcode", &stock) else { panic!("must be confirmed") };
    assert!(c.message.contains("`xcodes`") && c.message.contains("`mas`"), "{}", c.message);
    // One from an address: the question names it, without what a signed one has in its query.
    for (from, says) in [
        ("https://farm.example/x/Xcode_27.2.xip?X-Amz-Signature=s3cret", "https://farm.example/x/Xcode_27.2.xip"),
        ("s3://farm/xcode/", "this Mac's AWS credentials"),
    ] {
        let args = json!({"action": "install", "version": "27.2", "from": from});
        let Verdict::Confirm(c, _) = open.check(&TwoSets, "agent", "tooling_xcode", &args) else { panic!("must be confirmed") };
        assert!(c.message.contains(says) && c.message.contains("gigabytes") && !c.message.contains("s3cret"), "{}", c.message);
        assert!(!c.message.contains("browser"), "{}", c.message);
    }
    for args in [json!({}), json!({"action": "list"}), json!({"action": "install", "version": "27.2", "xip": "/x/Xcode_27.2.xip"})] {
        assert!(matches!(open.check(&TwoSets, "agent", "tooling_xcode", &args), Verdict::Go(_)), "{args}");
    }
    assert!(may_confirm("tooling_xcode"));
}
