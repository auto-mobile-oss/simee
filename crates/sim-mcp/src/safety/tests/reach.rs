//! What a client limited to some devices reaches, over a host with a device that is its own (`ci-1`)
//! and one that isn't (`desk`).

use super::super::reach::{Reach, reach};
use super::*;

const MINE: &str = "U-MINE";
const OTHER: &str = "U-OTHER";

/// A host with both devices and one of everything that belongs to a device, for each.
#[derive(Default)]
struct Host {
    calls: Mutex<Vec<(String, Value)>>,
    /// The pool `farm`, when a test sets one.
    pool: Mutex<Option<Value>>,
}

impl Host {
    fn ran(&self, method: &str) -> Option<Value> {
        self.calls.lock().expect("lock").iter().rev().find(|(m, _)| m == method).map(|(_, p)| p.clone())
    }
}

/// The device `mine` or `other` in an id says it is for.
fn device_of(id: &str) -> &'static str {
    if id.contains("mine") { MINE } else { OTHER }
}

impl Backend for Host {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        self.calls.lock().expect("lock").push((method.to_owned(), params.clone()));
        let id = |key: &str| params[key].as_str().unwrap_or("").to_owned();
        let known =
            |id: String| if id.contains("mine") || id.contains("other") { Ok(device_of(&id)) } else { Err(format!("no such `{id}`")) };
        let rows = |key: &str| json!([{key: MINE}, {key: OTHER}]);
        Ok(match method {
            "info" => {
                let q = id("device");
                let (udid, name) = match q.as_str() {
                    MINE | "ci-1" => (MINE, "ci-1"),
                    OTHER | "desk" | "booted" => (OTHER, "desk"),
                    "GOLD" => ("GOLD", "ci-gold"),
                    _ => return Err(format!("no device matches `{q}`")),
                };
                json!({"device": {"udid": udid, "name": name, "state": "Booted"}})
            }
            "devices" => json!([{"udid": MINE, "name": "ci-1", "state": "Booted"}, {"udid": OTHER, "name": "desk", "state": "Booted"}]),
            "devices_partial" => json!({"devices": [{"udid": MINE, "name": "ci-1"}, {"udid": OTHER, "name": "desk"}], "missing": []}),
            "devices_usage" => json!({"devices": [{"id": MINE, "name": "ci-1"}, {"id": OTHER, "name": "desk"}]}),
            "farm_status" => {
                json!({"devices": [{"id": MINE, "name": "ci-1"}, {"id": OTHER, "name": "desk"}], "queue": [{"devices": [OTHER]}], "within": params[sim_api::WITHIN]})
            }
            "memory_sample" => json!({"devices": [{"udid": MINE, "name": "ci-1"}, {"udid": OTHER, "name": "desk"}]}),
            "links" => json!([{"id": "L-other", "members": [{"device": OTHER, "name": "desk"}]}]),
            "recordings" => json!({"recordings": [{"device": OTHER}]}),
            "sessions" => json!({"sessions": [{"session": "ses_mine", "device": MINE}, {"session": "ses_other", "device": OTHER}]}),
            "session_watch" => json!({"cursor": "c9", "events": [
                {"event": "opened", "session": "ses_mine", "device": MINE}, {"event": "device_lost", "session": "ses_other", "device": OTHER},
                {"event": "device_lost", "session": "ses_gone", "device": "ci-gone"},
            ]}),
            "pools" => {
                let farm = self.pool.lock().expect("lock").clone();
                let all: Vec<Value> = [
                    json!({"name": "mine", "candidates": [MINE], "members": [{"id": MINE}], "requirements": null}),
                    json!({"name": "other", "candidates": [], "members": [{"id": OTHER}], "requirements": null}),
                    json!({"name": "mixed", "candidates": [MINE, OTHER], "members": [], "requirements": null}),
                    json!({"name": "broken", "error": "unreadable"}),
                ]
                .into_iter()
                .filter(|_| farm.is_none())
                .chain(farm.clone())
                .collect();
                match params["name"].as_str() {
                    None => json!({"pools": all}),
                    Some("half") => return Err("pool `half`: can't read its settings".into()),
                    Some(n) => return Err(format!("no pool `{n}` (doesn't exist)")),
                }
            }
            "golden_list" => json!([{"udid": MINE, "name": "ci-1"}, {"udid": OTHER, "name": "desk"}]),
            "device_incidents" => json!({"incidents": [{"device": OTHER}, {"device": MINE}, {"device": "ci-gone", "avd_name": "ci-gone"}]}),
            "inspect_ca" => json!({"devices": rows("device")}),
            "scene_get" => json!({
                "devices": {MINE: {}, OTHER: {}}, "positions": {OTHER: {}}, "members": [MINE, OTHER], "arranged": rows("device")
            }),
            "plan_runs" => json!({"runs": [], "within": params[sim_api::WITHIN]}),
            "prototype_export" => json!({"source": "S", "device": MINE, "revision": 1, "revisions": [1]}),
            "plan_status" => json!({"run": id("run"), "device": known(id("run"))?}),
            "perf_record" | "mem_artifact" => json!({"id": id("id"), "device": known(id("id"))?}),
            "recording" => json!({"device": {"id": device_of(&id("id"))}}),
            "streams" => json!([{"stream_id": "other", "device": OTHER}]),
            "traces" => json!({"traces": []}),
            // A session found by its request, which another client may have opened.
            "session_open" | "session_status" if !params["request_id"].is_null() => {
                let created = id("request_id").contains("made");
                json!({"session": "ses_found", "device": device_of(&id("request_id")), "created": created, "replayed": method == "session_open"})
            }
            "session_open" => json!({"session": "ses_new", "device": MINE, "owner": "session:ses_new"}),
            _ => json!({}),
        })
    }
}

fn guarded(devices: &str) -> (Arc<Host>, Arc<Safety>, Arc<dyn Backend>) {
    let policy = Policy::parse(&format!(r#"{{"default": {{"devices": [{devices}]}}}}"#)).expect("policy");
    let (host, safety) = (Arc::new(Host::default()), Arc::new(Safety::new(policy, None)));
    let backend = safety.guard(host.clone(), "agent");
    (host, safety, backend)
}

/// A call to each method that names its devices through something else, for the device `whose`.
fn through(method: &str, whose: &str) -> Vec<Value> {
    let device = if whose == "mine" { MINE } else { OTHER };
    match method {
        "session_open" => vec![json!({"requirements": {}, "provider": whose})],
        "session_close" | "session_heartbeat" | "session_token" | "session_status" | "session_watch" => {
            vec![json!({"session": format!("ses_{whose}")})]
        }
        "pool_run" | "pool_drain" | "pool_delete" => vec![json!({"name": whose})],
        "pool_set" => vec![json!({"name": whose}), json!({"name": "new", "candidates": [device]})],
        "plan_status" | "plan_cancel" => vec![json!({"run": whose})],
        "perf_record_compare" => vec![json!({"id": "mine", "other": whose})],
        "recording_attach" => vec![json!({"id": whose}), json!({"id": "mine", "record_id": whose})],
        "recording_motion" => vec![json!({"before": whose, "after": "mine"}), json!({"before": "mine", "after": whose})],
        "trace_stop" => vec![json!({"trace_id": whose})],
        "stream_status" | "stream_stop" => vec![json!({"stream_id": whose})],
        "audio_capture_stop" => vec![json!({"capture_id": whose})],
        "link" | "unlink" | "link_status" => vec![json!({"link": format!("L-{whose}")})],
        "storage_mark" => vec![json!({"items": [MINE, device], "keep": true})],
        "golden_ensure" => vec![json!({"name": "ci-gold"})],
        _ => vec![json!({"id": whose})],
    }
}

/// Every method in the table is in one class, and each class holds: a method added without one, or
/// put in one it doesn't keep, fails here.
#[test]
fn every_method_keeps_a_limited_client_to_its_devices() {
    let unclassified: Vec<&str> = sim_api::METHODS.iter().map(|(m, ..)| *m).filter(|m| reach(m).is_none()).collect();
    assert!(unclassified.is_empty(), "say in safety/reach.rs which devices these reach: {unclassified:?}");
    for (method, ..) in sim_api::METHODS {
        let (host, _, client) = guarded(r#""ci-*""#);
        let refused = |args: Value| {
            let answer = client.call(method, &args);
            let device = |e: &String| e.starts_with(REFUSED) && !e.contains("takes no argument");
            assert!(answer.as_ref().is_err_and(device), "{method} {args}: {answer:?}");
        };
        match reach(method).expect("classified") {
            Reach::Named => {
                let args = match *method {
                    "boot_many" | "android_test" => json!({"devices": ["ci-1", "desk"]}),
                    "scene_set" | "scene_play" | "scene_record" => json!({"devices": ["ci-1", "desk"]}),
                    "screenshot_compare" | "screen_compare" => json!({"a": "device:desk", "b": "/tmp/b"}),
                    "host_app" => json!({"from_device": "desk"}),
                    _ => json!({"device": "desk"}),
                };
                refused(args);
            }
            Reach::MustName => {
                refused(json!({}));
                refused(json!({"device": "desk"}));
            }
            Reach::Resolved => {
                for args in through(method, "other") {
                    refused(args);
                    assert!(
                        matches!(*method, "plan_status" | "perf_record" | "mem_artifact" | "recording") || host.ran(method).is_none(),
                        "{method} ran"
                    );
                }
            }
            Reach::Filtered => {
                let shown = client.call(method, &json!({})).expect(method).to_string();
                assert!(!shown.contains(OTHER) && !shown.contains("desk"), "{method}: {shown}");
            }
            Reach::HostWide => refused(match *method {
                "farm_ceiling" => json!({"ceiling": 1}),
                "shutdown_all" => json!({}),
                _ => json!({"raw_h": 1}),
            }),
            Reach::Makes => refused(json!({"name": "desk-2"})),
            Reach::Inventory | Reach::Nothing => {}
        }
    }
    let (_, _, client) = guarded(r#""ci-*""#);
    assert!(client.call("brand_new", &json!({})).expect_err("unclassified").contains("nothing says which devices it reaches"));
}

#[test]
fn a_limited_client_uses_what_is_its_own() {
    for method in [
        "session_close",
        "session_heartbeat",
        "session_token",
        "session_status",
        "session_watch",
        "pool_run",
        "pool_set",
        "pool_drain",
        "pool_delete",
        "plan_status",
        "plan_cancel",
        "perf_record",
        "perf_record_open",
        "perf_record_delete",
        "perf_record_query",
        "perf_record_compare",
        "recording_attach",
        "mem_artifact",
        "mem_artifact_delete",
        "trace_stop",
        "storage_mark",
    ] {
        for args in through(method, "mine") {
            let (host, _, client) = guarded(r#""ci-*""#);
            client.call(method, &args).unwrap_or_else(|e| panic!("{method} {args}: {e}"));
            assert!(host.ran(method).is_some(), "{method}");
        }
    }
    let (_, _, client) = guarded(r#""ci-*""#);
    let rows = |method: &str, key: &str| client.call(method, &json!({})).expect(method)[key].as_array().map(Vec::len);
    assert_eq!((rows("sessions", "sessions"), rows("pools", "pools"), rows("inspect_ca", "devices")), (Some(1), Some(1), Some(1)));
    assert_eq!(rows("device_incidents", "incidents"), Some(2), "a device that is gone is judged by its own name");
    let newest = client.call("device_incidents", &json!({"limit": 1})).expect("incidents");
    assert_eq!(newest["incidents"], json!([{"device": MINE}]), "the limit counts its own");
    assert_eq!(client.call("plan_runs", &json!({})).expect("runs")["within"], json!({"devices": [MINE]}));
    assert_eq!(client.call("farm_status", &json!({})).expect("status")["within"], json!({"devices": [MINE]}));
    for args in [json!({"a": "/tmp/a", "b": "/tmp/b"}), json!({"a": "device", "b": "device:ci-1", "device": "ci-1"})] {
        client.call("screenshot_compare", &args).expect("files, or its own screen");
    }
    client.call("scene_describe", &json!({"body": "pixel_9"})).expect("a body, no device");
}

/// The method gets the client's devices, and answers for the others' prototypes as for one never shown (its own tests).
#[test]
fn a_shown_prototype_is_looked_for_on_the_clients_devices_only() {
    let all = crate::tools::Toolsets::all();
    let (host, _, client) = guarded(r#""ci-*""#);
    let within = |host: &Host| host.ran("prototype_export").expect("a call")[sim_api::WITHIN].clone();
    client.call("prototype_export", &json!({"id": "home", "format": "web"})).expect("by its id");
    assert_eq!(within(&host), json!({"devices": [MINE]}));
    for uri in ["simee://prototype/home/web", "automobile:prototype/home/embed", "simee://prototype/home/web?device=ci-1"] {
        host.calls.lock().expect("lock").clear();
        crate::resources::read(&*client, &all, uri).expect(uri);
        assert_eq!(within(&host), json!({"devices": [MINE]}), "{uri}");
    }
    host.calls.lock().expect("lock").clear();
    client.call("prototype_export", &json!({"id": "home", "format": "web", "device": "desk"})).expect_err("not its device");
    crate::resources::read(&*client, &all, "simee://prototype/home/web?device=desk").expect_err("not its device");
    assert!(crate::resources::fingerprint(&*client, "simee://prototype/home/web?device=desk").is_none());
    assert!(host.ran("prototype_export").is_none());
    client.call("prototype_export", &json!({"spec": "/tmp/a.json", "format": "web"})).expect("a spec of its own");
    assert!(within(&host).is_null());
}

#[test]
fn a_call_that_carries_another_sessions_owner_is_refused() {
    let (host, _, client) = guarded(r#""ci-*""#);
    for (method, args) in [
        ("tap", json!({"device": "ci-1", "x": 1, "y": 1, "owner": "session:ses_other"})),
        ("tap", json!({"device": "ci-1", "x": 1, "y": 1, "owner": "session:ses_gone"})),
        ("device_lease", json!({"device": "ci-1", "action": "status", "owner": "session:ses_other"})),
        ("devices", json!({"owner": "session:ses_other"})),
    ] {
        let refused = client.call(method, &args).expect_err("not its session");
        assert!(refused.starts_with(REFUSED) && refused.contains("session"), "{method} {args}: {refused}");
        assert!(host.ran(method).is_none(), "{method} ran");
    }
    let lookups = |host: &Host| host.calls.lock().expect("lock").iter().filter(|(m, _)| m == "sessions").count();
    let before = lookups(&host);
    for owner in ["session:ses_mine", "session:ses_mine", "me"] {
        client.call("tap", &json!({"device": "ci-1", "x": 1, "y": 1, "owner": owner})).expect(owner);
    }
    assert_eq!(lookups(&host), before + 1, "a session is looked up once");
}

/// A farm's client: name patterns, and what it made itself.
#[test]
fn a_farm_client_runs_drains_and_deletes_pools_of_its_own_devices() {
    let farm =
        |v: Value| Some(json!({"name": "farm", "candidates": v["candidates"], "members": v["members"], "requirements": v["requirements"]}));
    let makes = json!({"platform": "android"});
    for (devices, pool, ok) in [
        (r#""ci-*", "@created""#, json!({"candidates": [MINE], "members": [{"id": MINE}]}), true),
        // A member that is gone from the host is judged by its id.
        (r#""ci-*", "pool-farm-*""#, json!({"candidates": [], "members": [{"id": "pool-farm-1"}], "requirements": makes}), true),
        (r#""ci-*", "@created""#, json!({"candidates": [MINE], "members": [], "requirements": makes}), true),
        (r#""ci-*""#, json!({"candidates": [MINE], "members": [], "requirements": makes}), false),
        (r#""ci-*", "@created""#, json!({"candidates": [MINE], "members": [{"id": "gone"}]}), false),
        (r#""ci-*", "@created""#, json!({"candidates": [MINE, OTHER], "members": []}), false),
        (r#""*""#, json!({"candidates": [MINE, OTHER], "members": [{"id": "gone"}], "requirements": makes}), true),
    ] {
        for (method, args) in [
            ("pool_run", json!({})),
            ("pool_run", json!({"name": "farm"})),
            ("pool_set", json!({"name": "farm", "candidates": [MINE]})),
            ("pool_drain", json!({"name": "farm"})),
            ("pool_delete", json!({"name": "farm"})),
        ] {
            let (host, safety, client) = guarded(devices);
            *host.pool.lock().expect("lock") = farm(pool.clone());
            assert_eq!(client.call(method, &args).is_ok(), ok, "{devices} {method} {args} {pool}");
            // What will be refused isn't asked about first.
            let asked = matches!(safety.check(&*host, "agent", method, &args), Verdict::Confirm(..));
            assert_eq!(asked, ok && CONFIRM.contains(&method), "{devices} {method}");
        }
    }
    let (host, safety, client) = guarded(r#""ci-*", "@created""#);
    *host.pool.lock().expect("lock") = farm(json!({"candidates": [], "members": [{"id": "pool-farm-1"}], "requirements": makes}));
    client.call("pool_run", &json!({})).expect_err("a device it didn't make");
    safety.done("agent", "pool_run", &Prepared::default(), &json!({}), &json!({"passes": [{"pool": "farm", "created": ["pool-farm-1"]}]}));
    client.call("pool_run", &json!({})).expect("one its own run made");
}

#[test]
fn a_new_pool_takes_only_the_clients_devices() {
    let (host, _, client) = guarded(r#""ci-*""#);
    for args in [
        json!({"name": "new", "candidates": [MINE, OTHER]}),
        json!({"name": "new", "candidates": ["booted"]}),
        // A device's name isn't its id: the pool would hold whatever has the name when it boots.
        json!({"name": "new", "candidates": ["ci-1"]}),
        json!({"name": "new", "candidates": [], "requirements": {"platform": "ios"}}),
        json!({"name": "half", "candidates": [MINE]}),
    ] {
        assert!(client.call("pool_set", &args).is_err_and(|e| e.starts_with(REFUSED)), "{args}");
    }
    assert!(host.ran("pool_set").is_none());
}

#[test]
fn a_session_is_opened_on_the_clients_devices_only() {
    for (devices, within) in [
        (r#""ci-*""#, json!({"devices": [MINE], "create": false})),
        (r#""ci-*", "@created""#, json!({"devices": [MINE], "create": true})),
        (r#""none""#, json!({"devices": [], "create": false})),
        (r#""*""#, Value::Null),
    ] {
        let (host, _, client) = guarded(devices);
        for method in ["session_open", "requirement_resolve"] {
            client.call(method, &json!({"requirements": {"platform": "ios"}})).expect(devices);
            assert_eq!(host.ran(method).expect("ran")[sim_api::WITHIN], within, "{devices} {method}");
        }
        if !within.is_null() {
            let steered = json!({"requirements": {}, sim_api::WITHIN: {"devices": [OTHER]}});
            assert!(client.call("session_open", &steered).is_err_and(|e| e.starts_with(REFUSED)), "the server says it, not the client");
        }
    }
}

#[test]
fn a_session_found_by_its_request_is_shown_only_on_the_clients_devices() {
    for (devices, request, ok) in [
        (r#""ci-*""#, "mine", true),
        (r#""ci-*""#, "other", false),
        (r#""ci-*""#, "other-made", false),
        (r#""@created""#, "other-made", true),
        (r#""*""#, "other", true),
    ] {
        let (_, _, client) = guarded(devices);
        for (method, args) in [
            ("session_open", json!({"requirements": {"platform": "ios"}, "request_id": request})),
            ("session_status", json!({"request_id": request})),
        ] {
            let answer = client.call(method, &args);
            assert_eq!(answer.is_ok(), ok, "{devices} {method} {request}: {answer:?}");
            assert!(answer.err().is_none_or(|e| e.starts_with(REFUSED) && !e.contains(OTHER)), "it doesn't say whose");
        }
    }
}

#[test]
fn clones_and_goldens_are_judged_as_devices() {
    let (host, _, client) = guarded(r#""ci-*""#);
    client.call("boot_many", &json!({"clone_from": "GOLD", "count": 2})).expect("its golden, whose clones have its name");
    client.call("boot_many", &json!({"clone_from": "desk", "count": 2})).expect_err("another's");
    client.call("golden_ensure", &json!({"name": "desk"})).expect_err("a name it couldn't touch");
    assert!(host.ran("golden_ensure").is_none());
}

#[test]
fn a_scene_script_is_judged_by_every_device_in_it() {
    let (host, _, client) = guarded(r#""ci-*""#);
    let step = json!({"device": "ci-1", "steps": [{"spin": 1}, {"device": "desk", "hinge": 90}]});
    for args in [
        json!({"script": step}),
        json!({"script": step.to_string(), "device": "ci-1"}),
        json!({"demo": "row", "devices": ["ci-1", "desk"]}),
        json!({"demo": "phone_tour"}),
    ] {
        assert!(client.call("scene_play", &args).is_err_and(|e| e.starts_with(REFUSED)), "{args}");
    }
    assert!(host.ran("scene_play").is_none());
    client.call("scene_play", &json!({"demo": "phone_tour", "device": "ci-1"})).expect("its own");
    client.call("scene_play", &json!({"status": true})).expect("no device");
}

/// #5461: the feed of every session has only the client's, and one session's has to be the client's.
#[test]
fn a_session_watch_shows_and_follows_only_the_clients_sessions() {
    let (host, _, client) = guarded(r#""ci-*""#);
    let shown = client.call("session_watch", &json!({"cursor": "c1"})).expect("its own");
    let of: Vec<&Value> = shown["events"].as_array().expect("events").iter().map(|e| &e["session"]).collect();
    assert_eq!((of, &shown["cursor"]), (vec![&json!("ses_mine"), &json!("ses_gone")], &json!("c9")), "a lost device is judged by its id");
    let runs = || host.calls.lock().expect("lock").iter().filter(|(m, _)| m == "session_watch").count();
    let before = runs();
    let refused = client.call("session_watch", &json!({"session": "ses_other"})).expect_err("another's");
    assert!(refused.starts_with(REFUSED) && runs() == before, "{refused}");
}
