//! `simee-api-engine`'s `catalog::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::catalog::*;
}
use of_source::*;

use crate::METHODS;

/// The tooling policy and pins read with nothing to change and set otherwise (#863).
#[test]
fn tooling_policy_and_pin_read_until_they_set() {
    use serde_json::json;
    assert_eq!(call_effect("privacy", &json!({"action": "read", "bundle_id": "a.b"})), Some(Effect::Read));
    assert_eq!(call_effect("privacy", &json!({"action": "deny", "service": "camera"})), Some(Effect::Set));
    assert_eq!(call_effect("install", &json!({"path": "/a.apk", "allow_destructive_recovery": true})), Some(Effect::Destroy));
    assert_eq!(call_effect("install", &json!({"path": "/a.apk", "allow_destructive_recovery": false})), effect("install"));
    assert_eq!(call_effect("install", &json!({"existing": "com.a", "reset_data": true})), Some(Effect::Destroy));
    assert_eq!(call_effect("install", &json!({"existing": "com.a"})), effect("install"));
    assert_eq!(effect("recording_track_import"), Some(Effect::Destroy), "the hints are the worst it can do");
    assert_eq!(call_effect("recording_track_import", &json!({"id": "r", "replace": true})), Some(Effect::Destroy));
    for p in [json!({"id": "r"}), json!({"id": "r", "replace": false}), json!({"id": "r", "replace": null})] {
        assert_eq!(call_effect("recording_track_import", &p), Some(Effect::Set), "{p}");
    }
    assert_eq!(call_effect("prototype_export", &json!({"id": "home", "format": "web"})), Some(Effect::Read));
    assert_eq!(call_effect("prototype_export", &json!({"id": "home", "path": "/tmp/a"})), effect("prototype_export"));
    assert_eq!(call_effect("prototype_export", &json!({"spec": "/tmp/a"})), effect("prototype_export"));
    assert_eq!(call_effect("tooling_policy", &json!({})), Some(Effect::Read));
    assert_eq!(call_effect("tooling_policy", &json!({"download": null})), Some(Effect::Read));
    assert_eq!(call_effect("tooling_policy", &json!({"apply": "never"})), Some(Effect::Set));
    assert_eq!(call_effect("tooling_policy", &json!({"snapshot_lock": true})), Some(Effect::Set));
    assert_eq!(call_effect("tooling_pin", &json!({})), Some(Effect::Read));
    assert_eq!(call_effect("tooling_pin", &json!({"item": "platform-tools", "unpin": true})), Some(Effect::Set));
}

/// `logs` reads, until `stop_stream: true` stops the device's kept stream.
#[test]
fn logs_with_stop_stream_sets() {
    use serde_json::json;
    assert_eq!(call_effect("logs", &json!({"device": "d"})), Some(Effect::Read));
    assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": false})), Some(Effect::Read));
    assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": null})), Some(Effect::Read));
    assert_eq!(call_effect("logs", &json!({"device": "d", "stop_stream": true})), Some(Effect::Set));
    assert_eq!(call_effect("logs", &json!({"device": "d", "clear": false})), Some(Effect::Read));
    assert_eq!(call_effect("logs", &json!({"device": "d", "clear": true})), Some(Effect::Destroy));
}

/// `observe` and `watch` read, until `watch {stop: true}` ends the device's shared feed.
#[test]
fn watch_with_stop_sets() {
    use serde_json::json;
    assert_eq!(call_effect("observe", &json!({"device": "d"})), Some(Effect::Read));
    assert_eq!(call_effect("observe", &json!({"device": "d", "stop": true})), Some(Effect::Read));
    assert_eq!(call_effect("watch", &json!({"device": "d"})), Some(Effect::Read));
    assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": false})), Some(Effect::Read));
    assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": null})), Some(Effect::Read));
    assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "stop": true})), Some(Effect::Set));
    assert_eq!(call_effect("observe_stop", &json!({"device": "d"})), Some(Effect::Set));
    assert_eq!(call_effect("observe", &json!({"device": "d", "automation": "report"})), Some(Effect::Read));
    assert_eq!(call_effect("observe", &json!({"device": "d", "automation": "off"})), Some(Effect::Read));
    assert_eq!(call_effect("observe", &json!({"device": "d", "automation": "assert"})), Some(Effect::Set));
    assert_eq!(call_effect("watch", &json!({"device": "d", "cursor": "1:0", "automation": "assert"})), Some(Effect::Set));
}

/// `ui_updates` reads, until `relaunch: true` lets it terminate and launch the app (#738): then
/// it is `launch`'s class, which a read-only client can't call.
#[test]
fn ui_updates_with_relaunch_is_in_launch_class() {
    use serde_json::json;
    assert_eq!(call_effect("ui_updates", &json!({"app": "a"})), Some(Effect::Read));
    assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": false})), Some(Effect::Read));
    assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": null})), Some(Effect::Read));
    assert_eq!(call_effect("ui_updates", &json!({"app": "a", "relaunch": true})), Some(Effect::Danger));
    assert_eq!(call_effect("ui_updates", &json!({"relaunch": true})), effect("launch"));
}

#[test]
fn tooling_xcode_reads_pins_and_destroys_by_call() {
    use serde_json::json;
    assert_eq!(effect("tooling_xcode"), Some(Effect::Destroy));
    let e = |p| call_effect("tooling_xcode", &p);
    assert_eq!(e(json!({})), Some(Effect::Read));
    assert_eq!(e(json!({"action": "list"})), Some(Effect::Read));
    assert_eq!(e(json!({"prepare": "plan", "select": true})), Some(Effect::Read));
    assert_eq!(e(json!({"action": "remove", "version": "16.2", "dry_run": true})), Some(Effect::Read));
    assert_eq!(e(json!({"developer_dir": "/x"})), Some(Effect::Set));
    assert_eq!(e(json!({"unpin": true})), Some(Effect::Set));
    assert_eq!(e(json!({"action": "install", "version": "26.4", "xip": "/x/Xcode_26.4.xip"})), Some(Effect::Act));
    assert_ne!(e(json!({"action": "remove", "version": "16.2"})), Some(Effect::Read));
    assert_ne!(e(json!({"action": "remove", "version": "16.2"})), Some(Effect::Set));
}

#[test]
fn every_method_has_an_effect_and_a_group() {
    let unclassified: Vec<&str> = METHODS.iter().map(|(m, ..)| *m).filter(|m| effect(m).is_none()).collect();
    assert!(unclassified.is_empty(), "classify these in `effect` in catalog.rs: {unclassified:?}");
    let unplaced: Vec<&str> = METHODS.iter().map(|(m, ..)| *m).filter(|m| group(m).is_none()).collect();
    assert!(unplaced.is_empty(), "place these in `group` in catalog.rs: {unplaced:?}");
    for m in CORE {
        assert!(METHODS.iter().any(|(name, ..)| name == m), "{m} is not a method");
    }
    for g in Group::ALL {
        assert_eq!(Group::from_name(g.name()), Some(g));
        assert!(METHODS.iter().any(|(m, ..)| group(m) == Some(g)), "{g:?} is empty");
    }
    // A rename changes state, as a clone does: never read-only, never in the core toolset.
    assert_eq!((effect("rename"), effect("clone")), (Some(Effect::Act), Some(Effect::Act)));
    assert!(group("rename") == Some(Group::Lifecycle) && !CORE.contains(&"rename"));
    // A farm's tools, kept out of `core`'s tools/list (#653).
    for m in ["park", "unpark"] {
        assert!(group(m) == Some(Group::Lifecycle) && !CORE.contains(&m) && effect(m) == Some(Effect::Set), "{m}");
    }
    assert_eq!(effect("a_new_method"), None);
}

#[test]
fn what_destroys_runs_code_or_overwrites_is_destructive() {
    for m in [
        "delete",
        "erase",
        "kill",
        "clear_container",
        "reset_keychain",
        "keychain_items",
        "keystore",
        "shutdown",
        "uninstall",
        "terminate",
        "rm",
        "write",
        "defaults_write",
        "prefs_write",
        "prefs_delete",
        "prefs_batch",
        "db_exec",
        "exec",
        "launch",
        "push",
        "network_shape",
        "network_inspect",
        "console",
        "audio_capture_start",
        "export",
        "stream_start",
        "stream_stop",
        "locale",
    ] {
        let e = effect(m).expect(m);
        assert!(e.destructive() && !e.read_only(), "{m}");
    }
    for m in ["devices", "screenshot", "logs", "processes", "prefs_read", "mem_leaks", "db_list", "db_tables", "db_query"] {
        assert!(effect(m).is_some_and(Effect::read_only), "{m}");
    }
    assert!(!effect("tap").expect("tap").idempotent() && effect("appearance").expect("appearance").idempotent());
    assert!(open_world("open_url") && open_world("stream_start") && !open_world("tap") && !open_world("stream_status"));
    assert!(open_world("tooling_setup_plan") && open_world("tooling_xcode"));
    assert!(open_world("tooling_check") && !open_world("tooling_inventory"));
    assert!(open_world("tooling_stage") && open_world("tooling_apply") && !open_world("tooling_rollback"));
}
