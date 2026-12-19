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

fn state_dir(name: &str) -> sim_core::scratch::Scratch {
    sim_core::scratch::Scratch::new(&format!("simee-sessions-{name}"))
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
fn session_open_refuses_an_mcp_endpoint_the_front_cannot_serve_before_taking_a_device() {
    let dir = state_dir("mcp-refused");
    let mut t = Fake::new(&[("emulator-5554", "Booted")]);
    let mut params = want();
    params["mcp"] = json!({"toolsets": ["core"]});
    let err = open(&mut t, &dir, &params, 1_000).expect_err("refused");
    assert!(err.starts_with("invalid_requirement") && err.contains("simee mcp --http"), "{err}");
    assert!(t.leases.is_empty() && t.called("boot").is_empty(), "no device was taken");
    // A null `mcp` asks for nothing.
    params["mcp"] = Value::Null;
    assert!(open(&mut t, &dir, &params, 1_000).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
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
    assert!(
        err.contains("no Android tablet device matches") && err.contains("`create` makes one") && !err.contains("isn't done yet"),
        "{err}"
    );
    let err = open(&mut t, &dir, &json!({"requirements": {}}), 1).expect_err("no platform");
    assert!(err.starts_with("invalid_requirement: requirements needs a `platform`") && !err.contains("missing field"), "{err}");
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
fn session_artifacts_land_in_one_folder_and_close_writes_the_manifest() {
    let dir = state_dir("artifacts");
    let art = dir.join("out");
    let mut t = Fake::new(&[("a", "Booted")]);
    let mut params = want();
    params["artifacts"] = json!({"dir": art, "capture": ["crashes"]});
    let opened = open(&mut t, &dir, &params, 1_000).expect("opens");
    assert_eq!(opened["artifacts"]["capture"], json!(["crashes"]));
    assert!(art.is_dir(), "the folder exists from open");
    std::fs::write(art.join("shot.png"), b"abc").expect("writes");
    let id = opened["session"].as_str().expect("session").to_owned();
    let out = close(&mut t, &dir, &json!({"session": id}), 2_000).expect("closes");
    assert_eq!(out["artifacts"]["files"], 1);
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(art.join("manifest.json")).expect("manifest")).expect("json");
    assert_eq!(manifest["version"], 1);
    assert_eq!(manifest["session"], id);
    assert_eq!(manifest["device"], "a");
    assert_eq!(manifest["files"][0]["path"], "shot.png");
    assert_eq!(manifest["files"][0]["kind"], "screenshot");
}

#[test]
fn a_bad_artifact_directory_opens_nothing() {
    let dir = state_dir("artifacts-bad");
    let mut t = Fake::new(&[("a", "Booted")]);
    let mut params = want();
    params["artifacts"] = json!({"dir": "relative/dir"});
    assert!(open(&mut t, &dir, &params, 1_000).expect_err("refused").contains("absolute"));
    assert!(t.called("device_lease").is_empty());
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

// Device providers (#4122): a fake provider over a shared world, so a "restart" is a new set of
// providers and a new table over the same hosted devices.

use std::cell::RefCell;
use std::rc::Rc;

use sim_core::broker::provider::{Health, Provider, Providers, Reservation};

#[derive(Default)]
struct World {
    reserved: Vec<String>,
    connected: bool,
    up: bool,
    connect_fails: bool,
    released: Vec<String>,
    /// Every call, in order, to check the sequence.
    log: Vec<String>,
}

#[derive(Clone)]
struct FakeProvider(Rc<RefCell<World>>);

impl Provider for FakeProvider {
    fn reserve(&mut self, session: &str) -> Result<Reservation, String> {
        let mut w = self.0.borrow_mut();
        w.log.push("reserve".into());
        w.reserved.push(session.to_owned());
        w.up = true;
        Ok(Reservation { id: "vm-1".into(), address: "hosted.example:5555".into() })
    }
    fn connect(&mut self, _: &Reservation) -> Result<(), String> {
        let mut w = self.0.borrow_mut();
        w.log.push("connect".into());
        if w.connect_fails {
            return Err("refused".into());
        }
        w.connected = true;
        Ok(())
    }
    fn health(&mut self, _: &Reservation) -> Health {
        if self.0.borrow().up { Health::Up } else { Health::Lost("offline".into()) }
    }
    fn release(&mut self, r: &Reservation) -> Result<(), String> {
        let mut w = self.0.borrow_mut();
        w.log.push("release".into());
        w.released.push(r.id.clone());
        w.connected = false;
        w.up = false;
        Ok(())
    }
}

struct FakeProviders(Option<FakeProvider>);

impl Providers for FakeProviders {
    fn get(&mut self, name: &str) -> Option<&mut dyn Provider> {
        self.0.as_mut().filter(|_| name == "lab").map(|p| p as &mut dyn Provider)
    }
}

fn hosted() -> Value {
    json!({"requirements": {"platform": "android"}, "provider": "lab"})
}

fn world() -> (Rc<RefCell<World>>, FakeProviders) {
    let w = Rc::new(RefCell::new(World::default()));
    (w.clone(), FakeProviders(Some(FakeProvider(w))))
}

#[test]
fn a_provider_session_reserves_connects_leases_and_releases_at_close() {
    let dir = state_dir("remote-open");
    let (w, mut providers) = world();
    // The local table lists no device: the hosted one comes from the provider alone.
    let mut t = Fake::new(&[]);
    let out = open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect("opens");
    assert_eq!(out["device"], "hosted.example:5555");
    assert_eq!(out["remote"]["provider"], "lab");
    assert_eq!(out["remote"]["reservation"], "vm-1");
    assert_eq!(out["receipt"]["acquisition"]["outcome"], "ready");
    assert_eq!(w.borrow().log, ["reserve", "connect"]);
    assert_eq!(t.leases["hosted.example:5555"], out["owner"].as_str().expect("owner"));
    assert!(t.called("devices").is_empty() && t.called("boot").is_empty());
    let rows = remote_device_rows(&dir);
    assert_eq!((rows[0]["udid"].as_str(), rows[0]["remote"].as_bool()), (Some("hosted.example:5555"), Some(true)));

    let id = out["session"].as_str().expect("session");
    let closed = close_with(&mut t, &dir, &mut providers, &json!({"session": id}), 2_000).expect("closes");
    assert_eq!(closed["released"], true);
    assert_eq!(closed["receipt"]["release"]["outcome"], "clean");
    assert_eq!(closed["receipt"]["release"]["disposition"], "provider_release");
    assert!(t.called("reset").is_empty(), "a hosted device is released, not reset");
    assert!(t.leases.is_empty());
    assert_eq!(w.borrow().released, ["vm-1"]);
    assert!(remote_device_rows(&dir).is_empty());
}

#[test]
fn a_provider_that_cannot_connect_is_released_and_leaves_no_session() {
    let dir = state_dir("remote-connect");
    let (w, mut providers) = world();
    w.borrow_mut().connect_fails = true;
    let mut t = Fake::new(&[]);
    let err = open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect_err("refused");
    assert!(err.starts_with("missing_runtime:") && err.contains("refused"), "{err}");
    assert_eq!(w.borrow().released, ["vm-1"]);
    assert!(t.leases.is_empty());
    assert!(
        list_with(&mut t, &dir, &mut providers, &json!({"all": true}), 2_000).expect("lists")["sessions"].as_array().expect("s").is_empty()
    );
}

#[test]
fn a_provider_nobody_configured_or_the_wrong_platform_is_refused() {
    let dir = state_dir("remote-unconfigured");
    let mut t = Fake::new(&[]);
    let mut none = FakeProviders(None);
    let err = open_with(&mut t, &dir, &mut none, &hosted(), 1).expect_err("unconfigured");
    assert!(err.starts_with("invalid_requirement:") && err.contains("providers.json"), "{err}");
    let (_, mut providers) = world();
    let err =
        open_with(&mut t, &dir, &mut providers, &json!({"requirements": {"platform": "ios"}, "provider": "lab"}), 1).expect_err("ios");
    assert!(err.starts_with("invalid_requirement:"), "{err}");
    let err = open_with(&mut t, &dir, &mut providers, &json!({"requirements": {"platform": "android"}, "provider": "other"}), 1)
        .expect_err("name");
    assert!(err.starts_with("invalid_requirement:"), "{err}");
}

#[test]
fn a_second_session_on_one_hosted_address_is_refused_without_releasing_the_first() {
    let dir = state_dir("remote-dup");
    let (w, mut providers) = world();
    let mut t = Fake::new(&[]);
    open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect("first");
    let err = open_with(&mut t, &dir, &mut providers, &hosted(), 1_001).expect_err("second");
    assert!(err.starts_with("device_cap:") && err.contains("retry_after_ms"), "{err}");
    assert!(w.borrow().released.is_empty());
}

#[test]
fn losing_the_hosted_device_mid_session_fails_the_session_and_releases_it() {
    let dir = state_dir("remote-loss");
    let (w, mut providers) = world();
    let mut t = Fake::new(&[]);
    let id = open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect("opens")["session"].as_str().expect("s").to_owned();
    w.borrow_mut().up = false;
    let out = list_with(&mut t, &dir, &mut providers, &json!({}), 2_000).expect("lists");
    assert!(out["sessions"].as_array().expect("s").is_empty(), "{out}");
    let all = list_with(&mut t, &dir, &mut providers, &json!({"all": true}), 2_001).expect("all");
    assert_eq!(all["sessions"][0]["session"], id.as_str());
    assert_eq!(all["sessions"][0]["state"], "failed");
    assert_eq!(all["sessions"][0]["receipt"]["release"]["fallback_reason"], "device_lost");
    assert_eq!(w.borrow().released, ["vm-1"], "the reservation is given back");
    assert!(t.leases.is_empty());
    assert!(t.called("reset").is_empty());
}

#[test]
fn after_a_restart_a_hosted_session_is_reattached_and_still_released_at_close() {
    let dir = state_dir("remote-restart");
    let (w, mut providers) = world();
    let mut t = Fake::new(&[]);
    let id = open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect("opens")["session"].as_str().expect("s").to_owned();
    // A new process: new providers over the same hosted device, and a table that lost the leases.
    let mut providers = FakeProviders(Some(FakeProvider(w.clone())));
    let mut after = Fake::new(&[]);
    let out = list_with(&mut after, &dir, &mut providers, &json!({}), 5_000).expect("lists");
    assert_eq!(out["sessions"][0]["session"], id.as_str());
    assert_eq!(after.leases.get("hosted.example:5555").map(String::as_str), Some(owner_of(&id).as_str()), "reattached");
    close_with(&mut after, &dir, &mut providers, &json!({"session": id}), 6_000).expect("closes");
    assert_eq!(w.borrow().released, ["vm-1"]);
    // The device was lost while simee was down: the restart fails the session and releases it.
    let dir = state_dir("remote-restart-lost");
    let (w, mut providers) = world();
    let mut t = Fake::new(&[]);
    open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect("opens");
    w.borrow_mut().up = false;
    let mut providers = FakeProviders(Some(FakeProvider(w.clone())));
    let all = list_with(&mut Fake::new(&[]), &dir, &mut providers, &json!({"all": true}), 5_000).expect("lists");
    assert_eq!(all["sessions"][0]["state"], "failed");
    assert_eq!(w.borrow().released, ["vm-1"]);
}

#[test]
fn a_lapsed_hosted_session_is_released_to_its_provider() {
    let dir = state_dir("remote-lapsed");
    let (w, mut providers) = world();
    let mut t = Fake::new(&[]);
    let mut p = hosted();
    p["ttl_s"] = json!(10);
    open_with(&mut t, &dir, &mut providers, &p, 1_000).expect("opens");
    let all = list_with(&mut t, &dir, &mut providers, &json!({"all": true}), 20_000).expect("lists");
    assert_eq!(all["sessions"][0]["state"], "closed");
    assert_eq!(w.borrow().released, ["vm-1"]);
}

#[test]
fn without_a_provider_a_session_never_touches_one() {
    let dir = state_dir("remote-pin");
    let (w, mut providers) = world();
    let mut t = Fake::new(&[("a", "Booted")]);
    let out = open_with(&mut t, &dir, &mut providers, &want(), 1_000).expect("opens");
    assert_eq!((out["device"].as_str(), out.get("remote")), (Some("a"), None));
    close_with(&mut t, &dir, &mut providers, &json!({"session": out["session"]}), 2_000).expect("closes");
    assert!(w.borrow().log.is_empty());
    assert_eq!(t.called("reset").len(), 1);
    // A record written before providers existed has no `remote` and still reads.
    let old = r#"{"session":"s","owner":"o","device":"d","platform":"android","requirement":{"platform":"android"},"state":"open","expires_at_ms":1,"receipt":{"session":"s","profile":"p","acquisition":null,"release":null}}"#;
    assert!(serde_json::from_str::<Record>(old).expect("old record").remote.is_none());
}

#[test]
fn a_hosted_device_row_is_a_full_device_info_marked_remote() {
    let dir = state_dir("remote-row");
    let (_, mut providers) = world();
    let mut t = Fake::new(&[]);
    let mut p = hosted();
    p["requirements"]["form_factor"] = json!("tablet");
    open_with(&mut t, &dir, &mut providers, &p, 1_000).expect("opens");
    // What `simee list` does with the `devices` rows.
    let rows = remote_device_rows(&dir);
    let infos: Vec<DeviceInfo> = serde_json::from_value(Value::Array(rows.clone())).expect("a remote row deserializes as DeviceInfo");
    assert_eq!(infos.len(), 1);
    let d = &infos[0];
    assert_eq!((d.platform, d.available, d.state), (Platform::Android, true, DeviceState::Booted));
    assert_eq!(d.form_factor, Some(FormFactor::Tablet));
    assert!(d.sub_platform.is_some());
    assert_eq!((rows[0]["remote"].as_bool(), rows[0]["provider"].as_str()), (Some(true), Some("lab")));
    // Without a form factor: a phone. With the provider gone from the config: not available.
    let dir = state_dir("remote-row-phone");
    let (_, mut providers) = world();
    let mut t = Fake::new(&[]);
    open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect("opens");
    assert_eq!(remote_device_rows(&dir)[0]["form_factor"], "phone");
    list_with(&mut t, &dir, &mut FakeProviders(None), &json!({}), 2_000).expect("lists");
    assert_eq!(remote_device_rows(&dir)[0]["available"], false);
    list_with(&mut t, &dir, &mut providers, &json!({}), 3_000).expect("lists");
    assert_eq!(remote_device_rows(&dir)[0]["available"], true);
}
