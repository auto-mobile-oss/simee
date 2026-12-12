use std::collections::{BTreeMap, BTreeSet};

use sim_core::platform::Platform as DevicePlatform;

use super::*;

/// A table with a few devices, a farm, leases and a log of the calls it was made.
struct Fake {
    /// Device id to state, as `devices` lists them.
    devices: BTreeMap<String, &'static str>,
    /// Device id to the owner of its lease.
    leases: BTreeMap<String, String>,
    verdict: &'static str,
    reset_fails: BTreeSet<String>,
    calls: Vec<(String, Value)>,
}

impl Fake {
    fn new(devices: &[(&str, &'static str)]) -> Fake {
        Fake {
            devices: devices.iter().map(|(id, st)| ((*id).to_owned(), *st)).collect(),
            leases: BTreeMap::new(),
            verdict: "admit",
            reset_fails: BTreeSet::new(),
            calls: Vec::new(),
        }
    }

    fn called(&self, method: &str) -> Vec<&Value> {
        self.calls.iter().filter(|(m, _)| m == method).map(|(_, p)| p).collect()
    }
}

impl Methods for Fake {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), params.clone()));
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        match method {
            "devices" => Ok(Value::Array(
                self.devices
                    .iter()
                    .map(|(id, st)| {
                        json!({"udid": id, "name": id, "state": st, "platform": "android", "form_factor": "phone",
                        "sub_platform": "android", "device_type_id": "pixel_8", "available": true})
                    })
                    .collect(),
            )),
            "farm_status" => {
                Ok(json!({"headroom": [{"platform": "android", "verdict": self.verdict}, {"platform": "ios", "verdict": self.verdict}]}))
            }
            "boot" => {
                self.devices.insert(device, "Booted");
                Ok(json!({"boot_s": 1.0}))
            }
            "reset" if self.reset_fails.contains(&device) => Err("no baseline".into()),
            "reset" => Ok(json!({"reset": true})),
            "device_lease" => {
                let owner = params["owner"].as_str().unwrap_or_default();
                match params["action"].as_str() {
                    Some("status") => Ok(match self.leases.get(&device) {
                        Some(o) => json!({"held": true, "holder": {"owner": o}}),
                        None => json!({"held": false}),
                    }),
                    Some("acquire") => match self.leases.get(&device) {
                        Some(o) if o != owner => Err(format!("device_owned_by_other: {o}")),
                        _ => {
                            self.leases.insert(device, owner.to_owned());
                            Ok(json!({"held": true}))
                        }
                    },
                    Some("release") => Ok(json!({"released": self.leases.remove(&device).is_some()})),
                    other => Err(format!("unexpected action {other:?}")),
                }
            }
            other => Err(format!("unexpected method {other}")),
        }
    }

    fn resolve(&mut self, p: &Value) -> Result<(DevicePlatform, String), String> {
        Ok((DevicePlatform::Android, p["device"].as_str().unwrap_or_default().to_owned()))
    }
}

fn state_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("simee-sessions-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn want() -> Value {
    json!({"requirements": {"platform": "android", "form_factor": "phone"}})
}

#[test]
fn session_open_reuses_an_idle_booted_device_and_returns_a_receipt() {
    let dir = state_dir("reuse");
    let mut t = Fake::new(&[("emulator-5554", "Booted"), ("Pixel", "Shutdown")]);
    let out = open(&mut t, &dir, &want(), 1_000).expect("opens");
    assert_eq!(out["device"], "emulator-5554");
    assert_eq!(out["admission"], "reuse");
    assert_eq!(out["receipt"]["acquisition"]["outcome"], "ready");
    assert_eq!(out["receipt"]["session"], out["session"]);
    assert!(t.called("boot").is_empty());
    assert_eq!(t.leases["emulator-5554"], out["owner"].as_str().expect("owner"));
}

#[test]
fn session_open_boots_a_device_when_none_is_running() {
    let dir = state_dir("boot");
    let mut t = Fake::new(&[("Pixel", "Shutdown")]);
    let out = open(&mut t, &dir, &want(), 1_000).expect("opens");
    assert_eq!(out["device"], "Pixel");
    assert_eq!(out["admission"], "create");
    assert_eq!(t.called("boot").len(), 1);
    assert!(out["receipt"]["acquisition"]["boot_ms"].is_u64());
}

#[test]
fn session_open_a_second_time_gets_the_next_device_or_the_verdict() {
    let dir = state_dir("second");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    let first = open(&mut t, &dir, &want(), 1_000).expect("first");
    let second = open(&mut t, &dir, &want(), 1_001).expect("second");
    assert_ne!(first["device"], second["device"]);
    // Every device is held: a retryable refusal naming the capacity.
    let err = open(&mut t, &dir, &want(), 1_002).expect_err("third");
    assert!(err.starts_with("device_cap:") && err.contains("retry_after_ms 5000"), "{err}");
    // A device held by someone else is skipped too.
    let dir = state_dir("second-other");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Shutdown")]);
    t.leases.insert("a".into(), "someone".into());
    t.verdict = "backoff";
    let err = open(&mut t, &dir, &want(), 1_000).expect_err("backoff");
    assert!(err.starts_with("host_backoff:"), "{err}");
    assert!(t.called("boot").is_empty());
}

#[test]
fn session_open_refuses_what_no_device_matches() {
    let dir = state_dir("nomatch");
    let mut t = Fake::new(&[("a", "Booted")]);
    let err = open(&mut t, &dir, &json!({"requirements": {"platform": "android", "form_factor": "tablet"}}), 1).expect_err("no tablet");
    assert!(err.starts_with("unsupported_hardware:"), "{err}");
    let err = open(&mut t, &dir, &json!({"requirements": {"platform": "android", "bogus": 1}}), 1).expect_err("bad requirement");
    assert!(err.starts_with("invalid_requirement:"), "{err}");
    for ttl in [json!(0), json!(7200), json!(1.5), json!("9")] {
        let err = open(&mut t, &dir, &json!({"requirements": {"platform": "android"}, "ttl_s": ttl}), 1).expect_err("bad ttl");
        assert!(err.starts_with("invalid_requirement:") && err.contains("ttl_s must be 1-3600"), "{ttl}: {err}");
    }
}

#[test]
fn session_close_resets_and_releases_the_lease() {
    let dir = state_dir("close");
    let mut t = Fake::new(&[("a", "Booted")]);
    let opened = open(&mut t, &dir, &want(), 1_000).expect("opens");
    let id = opened["session"].as_str().expect("session").to_owned();
    let out = close(&mut t, &dir, &json!({"session": id}), 2_000).expect("closes");
    assert_eq!(out["released"], true);
    assert_eq!(out["reset"], true);
    assert_eq!(out["receipt"]["release"]["outcome"], "clean");
    assert_eq!(t.called("reset").len(), 1);
    assert_eq!(t.called("reset")[0]["device"], "a");
    assert!(t.leases.is_empty());
    assert!(close(&mut t, &dir, &json!({"session": id}), 3_000).is_err(), "closing twice is an error");
    // The device is free for the next session.
    assert_eq!(open(&mut t, &dir, &want(), 4_000).expect("reopens")["device"], "a");
}

#[test]
fn session_close_a_failed_reset_still_releases_and_says_pending() {
    let dir = state_dir("reset-fails");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.reset_fails.insert("a".into());
    let id = open(&mut t, &dir, &want(), 1_000).expect("opens")["session"].as_str().expect("session").to_owned();
    let out = close(&mut t, &dir, &json!({"session": id}), 2_000).expect("closes");
    assert_eq!((&out["released"], &out["reset"]), (&json!(true), &json!(false)));
    assert_eq!(out["receipt"]["release"]["outcome"], "pending");
    assert!(out["reset_error"].as_str().expect("error").contains("no baseline"));
}

#[test]
fn session_recovery_reattaches_a_live_device_and_releases_a_missing_one() {
    let dir = state_dir("recover");
    let mut t = Fake::new(&[("live", "Booted"), ("gone", "Booted")]);
    let live = open(&mut t, &dir, &want(), 1_000).expect("live")["session"].as_str().expect("s").to_owned();
    let gone = open(&mut t, &dir, &want(), 1_001).expect("gone");
    let (gone_id, gone_dev) = (gone["session"].as_str().expect("s").to_owned(), gone["device"].as_str().expect("d").to_owned());
    let live_dev = if gone_dev == "gone" { "live" } else { "gone" };

    // A restart: a new process has a new table (the leases are lost) and one device is gone.
    let mut after = Fake::new(&[(live_dev, "Booted")]);
    let out = list(&mut after, &dir, &json!({}), 5_000).expect("lists");
    let sessions = out["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "{out}");
    assert_eq!(sessions[0]["session"], live);
    assert_eq!(after.leases.get(live_dev).map(String::as_str), Some(owner_of(&live).as_str()), "reattached");

    let all = list(&mut after, &dir, &json!({"all": true}), 5_001).expect("lists all");
    let failed = all["sessions"].as_array().expect("sessions").iter().find(|s| s["session"] == gone_id.as_str()).expect("failed one");
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["receipt"]["release"]["outcome"], "destroyed");
    // The live one still closes.
    assert_eq!(close(&mut after, &dir, &json!({"session": live}), 6_000).expect("closes")["released"], true);
}

#[test]
fn session_recovery_closes_a_session_whose_lease_lapsed() {
    let dir = state_dir("lapsed");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = open(&mut t, &dir, &json!({"requirements": {"platform": "android"}, "ttl_s": 10}), 1_000).expect("opens")["session"]
        .as_str()
        .expect("s")
        .to_owned();
    let out = list(&mut t, &dir, &json!({}), 20_000).expect("lists");
    assert!(out["sessions"].as_array().expect("sessions").is_empty(), "{out}");
    let all = list(&mut t, &dir, &json!({"all": true}), 20_001).expect("all");
    assert_eq!(all["sessions"][0]["state"], "closed");
    assert_eq!(all["sessions"][0]["session"], id.as_str());
    assert_eq!(t.called("reset").len(), 1);
}

#[test]
fn session_recovery_fails_a_lapsed_session_whose_device_is_gone_without_a_reset() {
    let dir = state_dir("lapsed-gone");
    let mut t = Fake::new(&[("a", "Booted")]);
    open(&mut t, &dir, &json!({"requirements": {"platform": "android"}, "ttl_s": 10}), 1_000).expect("opens");
    let mut after = Fake::new(&[]);
    let all = list(&mut after, &dir, &json!({"all": true}), 20_000).expect("lists");
    assert_eq!(all["sessions"][0]["state"], "failed", "{all}");
    assert_eq!(all["sessions"][0]["receipt"]["release"]["outcome"], "destroyed");
    assert_eq!(all["sessions"][0]["receipt"]["release"]["fallback_reason"], "device_lost");
    assert!(after.called("reset").is_empty());
}

#[test]
fn session_sessions_lists_open_sessions_only_by_default() {
    let dir = state_dir("list");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    let one = open(&mut t, &dir, &want(), 1).expect("one")["session"].as_str().expect("s").to_owned();
    open(&mut t, &dir, &want(), 2).expect("two");
    close(&mut t, &dir, &json!({"session": one}), 3).expect("close one");
    assert_eq!(list(&mut t, &dir, &json!({}), 4).expect("open")["sessions"].as_array().expect("s").len(), 1);
    assert_eq!(list(&mut t, &dir, &json!({"all": true}), 4).expect("all")["sessions"].as_array().expect("s").len(), 2);
}
