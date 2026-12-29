//! A second open of a requirement whose devices are all held (#5918).

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::*;

/// The issue's case: one phone, held by session A.
#[test]
fn a_second_open_makes_a_device_when_the_only_match_is_held() {
    let dir = state_dir("another");
    let mut t = Fake::new(&[("a", "Booted")]);
    let first = t.open(&dir, &want()).expect("A");
    assert_eq!((&first["device"], &first["admission"]), (&json!("a"), &json!("reuse")));
    let foreseen = resolve(&mut t, &dir, want()["requirements"].clone());
    assert_eq!((&foreseen["create"]["form_factor"], foreseen.get("refusal"), foreseen.get("device")), (&json!("phone"), None, None));
    assert_eq!(foreseen["matches"][0]["held"], true);
    let second = t.open(&dir, &want()).expect("B");
    assert_eq!((&second["created"], &second["admission"]), (&json!(true), &json!("create")));
    assert_ne!(second["device"], first["device"]);
    assert_eq!((t.called("create").len(), t.called("boot").len()), (1, 1));
    assert_eq!(second["receipt"]["acquisition"]["reset_baseline"], json!({"kind": "created"}));
    // Both given back, two more opens need no third device.
    for s in [&first, &second] {
        close(&mut t, &dir, &json!({"session": s["session"]}), 2_000).expect("closes");
    }
    t.calls.clear();
    t.open(&dir, &want()).expect("one");
    t.open(&dir, &want()).expect("the other");
    assert!(t.called("create").is_empty());
}

/// What keeps the old answer: `device_cap`, retryable, and nothing made.
#[test]
fn a_held_match_is_waited_for_when_no_other_may_be_made() {
    let held = |name: &str| {
        let mut t = Fake::new(&[("a", "Booted")]);
        t.leases.insert("a".into(), "someone".into());
        (state_dir(name), t)
    };
    let refused = |t: &mut Fake, dir: &Path, p: &Value, why: &str| {
        let err = t.open(dir, p).expect_err("held");
        assert!(err.starts_with("device_cap: every matching device is held") && err.contains(why), "{err}");
        assert!(sim_core::error_detail::classify(&err).retryable && t.called("create").is_empty() && t.called("clone").is_empty(), "{err}");
        let foreseen = super::super::resolve::resolve(t, dir, p, false).expect("answers");
        assert_eq!((&foreseen["refusal"]["code"], foreseen.get("create")), (&json!("device_cap"), None), "{foreseen}");
        assert!(foreseen["refusal"]["message"].as_str().is_some_and(|m| m.contains(why)), "{foreseen}");
    };
    let (dir, mut t) = held("another-never");
    refused(&mut t, &dir, &create_never(want()), "`create` is never");
    for verdict in ["hold", "backoff"] {
        t.verdict = verdict;
        refused(&mut t, &dir, &want(), "no other is made: the host verdict is");
    }
    let (dir, mut t) = held("another-ceiling");
    t.ceiling = Some(1);
    refused(&mut t, &dir, &want(), "farm_ceiling: 1 devices run, the ceiling");
    let (dir, mut t) = held("another-within");
    let mut limited = want();
    limited[crate::WITHIN] = json!({"devices": ["a"], "create": false});
    refused(&mut t, &dir, &limited, "this client may not make one");
    // The held device may have the app; a new one wouldn't.
    let (dir, mut t) = held("another-app");
    let mut app = want();
    app["requirements"]["apps"] = json!(["com.example"]);
    refused(&mut t, &dir, &app, "a new device may not have com.example");
    let (dir, mut t) = held("another-snapshot");
    t.snapshots.insert("a".into(), vec!["logged-in".into()]);
    refused(&mut t, &dir, &at_state("logged-in"), "only a device that has the state will do");
}

#[test]
fn create_never_makes_no_device_where_none_matches_and_another_word_is_refused() {
    let dir = state_dir("another-none");
    let mut t = Fake::new(&[]);
    let err = t.open(&dir, &create_never(want())).expect_err("none");
    assert!(err.starts_with("unsupported_hardware:") && err.contains("`create: never`"), "{err}");
    let mut p = want();
    p["create"] = json!("always");
    assert!(t.open(&dir, &p).expect_err("no such word").starts_with("invalid_requirement: create is auto or never"));
    assert!(t.called("create").is_empty());
    p["create"] = json!("auto");
    assert_eq!(t.open(&dir, &p).expect("makes one")["created"], true);
}

/// A golden's held clone: the next session gets a clone of its own.
#[test]
fn a_held_clone_of_a_golden_gets_a_sibling() {
    let dir = state_dir("another-golden");
    let mut t = Fake::new(&[("GOLD", "Shutdown")]);
    t.platform = "ios";
    t.goldens = json!([{"udid": "GOLD", "name": "golden-17", "valid": true}]);
    let p = json!({"requirements": {"platform": "ios", "state": "golden-17"}});
    let first = t.open(&dir, &p).expect("a clone");
    assert_eq!(super::super::resolve::resolve(&mut t, &dir, &p, false).expect("answers")["create"], json!({"clone_of": "GOLD"}));
    let second = t.open(&dir, &p).expect("another clone");
    assert_ne!(first["device"], second["device"]);
    assert_eq!(t.called("clone").len(), 2);
}

/// An open that waits makes a device as soon as the host has room, and doesn't wait for the holder.
#[test]
fn a_waiting_open_makes_a_device_once_the_host_admits() {
    let dir = state_dir("another-wait");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.leases.insert("a".into(), "someone".into());
    (t.look_ms, t.verdict, t.admits_at) = (1_000, "hold", Some(5_000));
    let out = t.open(&dir, &waiting(60)).expect("opens");
    assert_eq!(out["created"], true);
    assert!(out["receipt"]["acquisition"]["admission_wait_ms"].as_u64().is_some_and(|ms| ms >= 3_000), "{out}");
}

/// One that can't be made leaves the open where it was: waiting for the held one, and it isn't made twice.
#[test]
fn a_device_that_cannot_be_made_does_not_end_the_open() {
    let dir = state_dir("another-fails");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.leases.insert("a".into(), "someone".into());
    t.create_error = Some("the disk is full".into());
    let err = t.open(&dir, &want()).expect_err("held");
    assert!(err.starts_with("device_cap: every matching device is held") && err.contains("the disk is full"), "{err}");
    t.calls.clear();
    (t.look_ms, t.free_at) = (1_000, Some((5_000, "a".into())));
    let out = t.open(&dir, &waiting(60)).expect("the held one, freed");
    assert_eq!((&out["device"], t.called("create").len()), (&json!("a"), 1));
}

/// Of two opens that wait for one device, the first gets the one made.
#[test]
fn the_first_of_the_waiting_opens_gets_the_device_made() {
    let dir = state_dir("another-order");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.look_ms = 1_000;
    t.leases.insert("a".into(), "someone".into());
    let req = sim_core::broker::requirement::Requirement::new(DevicePlatform::Android);
    let mut first = super::super::queue::Turn::join(&dir, &waiting(60), &req).expect("joins");
    first.waiting(Code::DeviceCap, vec!["a".into()], true);
    let err = t.open(&dir, &waiting(5)).expect_err("the other is first");
    assert!(err.starts_with("device_cap:") && err.contains("a session ahead waits"), "{err}");
    assert!(t.called("create").is_empty());
    // It can't be made one: nothing to leave it.
    first.waiting(Code::DeviceCap, vec!["a".into()], false);
    assert_eq!(t.open(&dir, &waiting(5)).expect("makes one")["created"], true);
}

/// The form factor comes from what is made, so its cap holds when the requirement names none.
#[test]
fn a_cap_on_the_picked_form_factor_holds() {
    let dir = state_dir("another-cap");
    let mut t = Fake::new(&[]);
    t.limits = json!([{"scope": "form_factor:tablet", "used": 1, "limit": 1, "remaining": 0}]);
    let p = json!({"requirements": {"platform": "android", "hardware": {"exact": "pixel_tablet"}}});
    let err = t.open(&dir, &p).expect_err("capped");
    assert!(err.starts_with("host_hold:") && err.contains("cap form_factor:tablet"), "{err}");
    assert_eq!(super::super::resolve::resolve(&mut t, &dir, &p, false).expect("answers")["refusal"]["code"], "host_hold");
    assert!(t.called("create").is_empty());
}

/// One host as several callers' threads see it.
struct World {
    /// Device id to whether it runs.
    devices: BTreeMap<String, bool>,
    leases: BTreeMap<String, String>,
    ceiling: Option<u64>,
    /// Opens that are over.
    over: usize,
}

/// `opens` callers at once; a boot goes on until another open is over, so that they overlap.
#[derive(Clone)]
struct Shared(Arc<(Mutex<World>, Condvar)>);

impl Shared {
    fn new(devices: &[(&str, bool)], held: &[&str], ceiling: Option<u64>) -> Shared {
        Shared(Arc::new((
            Mutex::new(World {
                devices: devices.iter().map(|(d, on)| ((*d).to_owned(), *on)).collect(),
                leases: held.iter().map(|d| ((*d).to_owned(), "someone".to_owned())).collect(),
                ceiling,
                over: 0,
            }),
            Condvar::new(),
        )))
    }

    /// The answers of two `session_open`s of one requirement at the same moment.
    fn two_opens(&self, dir: &Path) -> Vec<Result<Value, String>> {
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let callers: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        let mut t = self.clone();
                        start.wait();
                        let r = open_clocked(&mut t, dir, &mut FakeProviders(None), &want(), &|| 1_000);
                        t.0.0.lock().expect("world").over += 1;
                        t.0.1.notify_all();
                        r
                    })
                })
                .collect();
            callers.into_iter().map(|c| c.join().expect("no panic")).collect()
        })
    }

    fn running(&self) -> usize {
        self.0.0.lock().expect("world").devices.values().filter(|on| **on).count()
    }
}

impl Methods for Shared {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let mut w = self.0.0.lock().expect("world");
        let id = params["device"].as_str().unwrap_or_default().to_owned();
        let row = |id: &str, on: bool| {
            json!({"udid": id, "name": id, "state": if on { "Booted" } else { "Shutdown" }, "platform": "android",
            "form_factor": "phone", "sub_platform": "android", "device_type_id": "pixel_8", "available": true,
            "runtime_id": "system-images;android-35;google_apis;arm64-v8a"})
        };
        match method {
            "golden_list" | "apps" => Ok(json!([])),
            "devices" => Ok(w.devices.iter().map(|(id, on)| row(id, *on)).collect()),
            "farm_status" => {
                let on: Vec<Value> = w.devices.iter().filter(|(_, on)| **on).map(|(id, _)| json!({"id": id})).collect();
                let limits = w.ceiling.map(|c| json!({"scope": "host", "remaining": c.saturating_sub(on.len() as u64)}));
                Ok(json!({"ceiling": w.ceiling, "running": on.len(), "devices": on, "limits": limits.into_iter().collect::<Vec<_>>(),
                    "headroom": [{"platform": "android", "form_factor": "phone", "verdict": "admit", "admissible": 64}]}))
            }
            "runtimes" | "device_types" => {
                drop(w);
                Fake::new(&[]).call(method, params)
            }
            "create" => {
                let name = params["name"].as_str().expect("name").to_owned();
                w.devices.insert(name.clone(), false);
                Ok(row(&name, false))
            }
            "boot" => {
                // It runs only at the end: until then `farm_status` doesn't count it.
                let (mut w, _) = self.0.1.wait_timeout_while(w, Duration::from_secs(2), |w| w.over == 0).expect("world");
                w.devices.insert(id, true);
                Ok(json!({"boot_s": 1.0}))
            }
            "reset" => Ok(json!({"clean": true})),
            "device_lease" => {
                let owner = params["owner"].as_str().unwrap_or_default().to_owned();
                let holder = w.leases.get(&id).cloned();
                match params["action"].as_str() {
                    Some("status") => Ok(json!({"held": holder.is_some(), "holder": holder.map(|o| json!({"owner": o}))})),
                    Some("release") => Ok(json!({"released": w.leases.remove(&id).is_some()})),
                    _ if holder.is_some_and(|h| h != owner) => Err("device_owned_by_other".into()),
                    _ => {
                        w.leases.insert(id, owner);
                        Ok(json!({"held": true}))
                    }
                }
            }
            other => Err(format!("unexpected method {other}")),
        }
    }

    fn resolve(&mut self, p: &Value) -> Result<(DevicePlatform, String), String> {
        Ok((DevicePlatform::Android, p["device"].as_str().unwrap_or_default().to_owned()))
    }
}

/// One of two opens at once was refused, for the ceiling. Which code it got depends on when it looked:
/// `host_hold` while the other's device wasn't there yet, or was and had no lease yet; then `device_cap`,
/// since every match is held.
fn refused_for_the_ceiling(answers: &[Result<Value, String>]) {
    let refused = answers.iter().find_map(|a| a.as_ref().err()).expect("one is refused");
    let code = refused.starts_with("host_hold: ") || refused.starts_with("device_cap: every matching device is held");
    assert!(code && refused.contains("farm_ceiling"), "{refused}");
}

#[test]
fn two_opens_at_once_never_pass_the_ceiling() {
    // One phone runs and is held; the ceiling leaves one place.
    let host = Shared::new(&[("a", true)], &["a"], Some(2));
    let answers = host.two_opens(&state_dir("together-one-place"));
    let made: Vec<&Value> = answers.iter().filter_map(|a| a.as_ref().ok()).collect();
    assert_eq!((made.len(), host.running()), (1, 2), "{answers:?}");
    assert_eq!(made[0]["created"], true);
    refused_for_the_ceiling(&answers);
    // The same without any match, and for two devices that are off.
    let host = Shared::new(&[], &[], Some(1));
    let answers = host.two_opens(&state_dir("together-none"));
    assert_eq!((answers.iter().filter(|a| a.is_ok()).count(), host.running()), (1, 1), "{answers:?}");
    refused_for_the_ceiling(&answers);
    let host = Shared::new(&[("x", false), ("y", false)], &[], Some(1));
    let answers = host.two_opens(&state_dir("together-off"));
    assert_eq!((answers.iter().filter(|a| a.is_ok()).count(), host.running()), (1, 1), "{answers:?}");
    refused_for_the_ceiling(&answers);
}

#[test]
fn two_opens_at_once_each_get_a_device_when_there_is_room() {
    let devices = |answers: &[Result<Value, String>]| {
        let ids: BTreeSet<String> = answers.iter().map(|a| a.as_ref().expect("opens")["device"].as_str().expect("id").to_owned()).collect();
        assert_eq!(ids.len(), 2, "{answers:?}");
        ids
    };
    // One matching device, free: one caller reuses it, the other's is made.
    let host = Shared::new(&[("a", true)], &[], Some(2));
    let ids = devices(&host.two_opens(&state_dir("together-one-free")));
    assert!(ids.contains("a") && host.running() == 2);
    // One matching device, held: both are made.
    let host = Shared::new(&[("a", true)], &["a"], Some(3));
    let ids = devices(&host.two_opens(&state_dir("together-room")));
    assert!(!ids.contains("a") && host.running() == 3);
}
