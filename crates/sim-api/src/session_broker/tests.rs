use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use sim_core::platform::Platform as DevicePlatform;

use sim_core::broker::liveness::IDLE_MS;

use super::*;

mod alerts;
mod another;
#[cfg(unix)]
mod boots;
mod feed;
mod liveness;
mod profiles;
mod requests;

/// A table with a few devices, a farm, leases and a log of the calls it was made.
struct Fake {
    /// Device id to state, as `devices` lists them.
    devices: BTreeMap<String, &'static str>,
    /// Device id to the owner of its lease.
    leases: BTreeMap<String, String>,
    verdict: &'static str,
    reset_fails: BTreeSet<String>,
    reset_error: String,
    boot_fails: BTreeSet<String>,
    /// Device id to the third-party apps on it.
    apps: BTreeMap<String, Vec<String>>,
    /// What each `reset {apply}` answers.
    reset_answer: Value,
    /// Milliseconds since the epoch, moved by the calls that take time (`boot_ms`, `install_ms`).
    clock: Rc<Cell<u64>>,
    boot_ms: u64,
    install_ms: u64,
    /// What each `devices` call takes.
    look_ms: u64,
    /// The time from which nobody holds this device.
    free_at: Option<(u64, String)>,
    /// The farm's ceiling on devices running.
    ceiling: Option<u64>,
    /// `farm_status`'s `limits`.
    limits: Value,
    /// Why `create` fails.
    create_error: Option<String>,
    /// The time from which the host admits.
    admits_at: Option<u64>,
    /// Device id to its snapshots' names.
    snapshots: BTreeMap<String, Vec<String>>,
    /// What `device_snapshot {restore}` answers.
    restore_answer: Value,
    platform: &'static str,
    goldens: Value,
    /// The state directory `reset` keeps its records in; without one it has every device's.
    records: Option<PathBuf>,
    /// The device set's directory: a call that reads the simulators is refused without it, as #409 has it.
    set: Option<PathBuf>,
    /// The hardware each device that isn't a `pixel_8` was made as.
    hardware: BTreeMap<String, &'static str>,
    /// What `failures_watch` and `logs_watch` have after the open.
    failures: Value,
    log: Vec<&'static str>,
    /// What `profile` answers.
    profile_answer: Value,
    /// The profiles in each simulator's ledger, and whether a read says launchd holds them.
    ledger: BTreeMap<String, Vec<String>>,
    held_on: Value,
    /// Why the ledgers can't be read.
    ledger_error: Option<&'static str>,
    /// What `boot` answers under `profile`, instead of having applied the one it was given.
    boot_profile: Option<Value>,
    calls: Vec<(String, Value)>,
}

impl Fake {
    fn new(devices: &[(&str, &'static str)]) -> Fake {
        Fake {
            devices: devices.iter().map(|(id, st)| ((*id).to_owned(), *st)).collect(),
            leases: BTreeMap::new(),
            verdict: "admit",
            reset_fails: BTreeSet::new(),
            reset_error: "no_baseline: a has no baseline".into(),
            boot_fails: BTreeSet::new(),
            apps: BTreeMap::new(),
            reset_answer: json!({"clean": true}),
            clock: Rc::new(Cell::new(1_000)),
            boot_ms: 0,
            install_ms: 0,
            look_ms: 0,
            free_at: None,
            ceiling: None,
            limits: json!([]),
            create_error: None,
            admits_at: None,
            snapshots: BTreeMap::new(),
            restore_answer: json!({"clean": true, "failed": []}),
            platform: "android",
            goldens: json!([]),
            records: None,
            set: None,
            hardware: BTreeMap::new(),
            failures: json!([]),
            log: Vec::new(),
            profile_answer: json!({"failed": [], "kept": []}),
            ledger: BTreeMap::new(),
            held_on: json!(true),
            ledger_error: None,
            boot_profile: None,
            calls: Vec::new(),
        }
    }

    /// `session_open` on this table's own clock.
    fn open(&mut self, dir: &Path, p: &Value) -> Result<Value, String> {
        let clock = self.clock.clone();
        open_clocked(self, dir, &mut FakeProviders(None), p, &|| clock.get())
    }

    fn apply_profile(&mut self, device: &str, p: &Value) {
        let on = self.ledger.entry(device.to_owned()).or_default();
        if let Some(name) = p["profile"].as_str().filter(|n| !on.iter().any(|o| o == n)) {
            on.push(name.to_owned());
        }
    }

    fn methods(&self) -> Vec<&str> {
        self.calls.iter().map(|(m, _)| m.as_str()).collect()
    }

    /// How many times `reset` was asked for `action`.
    fn resets(&self, action: &str) -> usize {
        self.called("reset").iter().filter(|p| p["action"] == action).count()
    }

    fn called(&self, method: &str) -> Vec<&Value> {
        self.calls.iter().filter(|(m, _)| m == method).map(|(_, p)| p).collect()
    }
}

/// `session_open` at `now_ms` on a clock that stands still: the real one's (what `super::open_with`
/// adds) would end a session's idle time late on a busy host, by the milliseconds the open took.
fn open_with(t: &mut dyn Methods, dir: &Path, providers: &mut dyn Providers, p: &Value, now_ms: u64) -> Result<Value, String> {
    open_clocked(t, dir, providers, p, &|| now_ms)
}

impl Methods for Fake {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.calls.push((method.to_owned(), params.clone()));
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        if method == "devices" {
            self.clock.set(self.clock.get() + self.look_ms);
        }
        if self.free_at.as_ref().is_some_and(|(at, _)| self.clock.get() >= *at)
            && let Some((_, id)) = self.free_at.take()
        {
            self.leases.remove(&id);
        }
        if self.admits_at.is_some_and(|at| self.clock.get() >= at) {
            self.verdict = "admit";
        }
        if matches!(method, "devices" | "runtimes" | "device_types")
            && let Some(set) = self.set.as_ref().filter(|s| !s.is_dir() && params["set"] != "")
        {
            return Err(format!("the device set {} doesn't exist: `create` a device in it to make it", set.display()));
        }
        match method {
            "failures_watch" if params["cursor"].is_null() => Ok(json!({"cursor": "f1", "failures": []})),
            "failures_watch" => Ok(json!({"cursor": "f2", "failures": self.failures})),
            "logs_watch" => {
                // A page of one line.
                let at = params["cursor"].as_str().map_or(0, |c| c.parse::<usize>().expect("cursor"));
                let line = self.log.get(at).filter(|_| !params["cursor"].is_null());
                let next = at + usize::from(line.is_some());
                Ok(json!({"cursor": next.to_string(), "lines": line.into_iter().collect::<Vec<_>>(), "more": next < self.log.len()}))
            }
            "logs" => Ok(json!({"lines": self.log, "backend_used": "native"})),
            "record_start" => Ok(json!({"id": "rec-1"})),
            "record_stop" => Ok(json!({"id": params["id"]})),
            "recording_export" => {
                std::fs::write(params["path"].as_str().expect("path"), b"mp4").expect("writes");
                Ok(json!({"path": params["path"]}))
            }
            "golden_list" => Ok(self.goldens.clone()),
            "clone" => {
                let name = params["name"].as_str().expect("name").to_owned();
                self.devices.insert(name.clone(), "Shutdown");
                Ok(
                    json!({"udid": name, "name": name, "state": "Shutdown", "platform": self.platform, "form_factor": "phone", "available": true}),
                )
            }
            "device_snapshot" if params["action"] == "restore" => Ok(self.restore_answer.clone()),
            "device_snapshot" => {
                let names = self.snapshots.get(&device).cloned().unwrap_or_default();
                Ok(json!({"snapshots": names.iter().map(|n| json!({"name": n})).collect::<Vec<_>>()}))
            }
            "erase" | "unpark" => Ok(Value::Null),
            "devices" => Ok(Value::Array(
                self.devices
                    .iter()
                    .map(|(id, st)| {
                        json!({"udid": id, "name": id, "state": st, "platform": self.platform, "form_factor": "phone",
                        "sub_platform": "android", "device_type_id": self.hardware.get(id).copied().unwrap_or("pixel_8"), "available": true,
                        "runtime_id": "system-images;android-35;google_apis;arm64-v8a"})
                    })
                    .collect(),
            )),
            "farm_status" => Ok(
                json!({"ceiling": self.ceiling, "limits": self.limits, "running": self.devices.values().filter(|s| **s == "Booted").count(), "headroom": [{"platform": "android", "verdict": self.verdict}, {"platform": "ios", "verdict": self.verdict}]}),
            ),
            "runtimes" if self.platform == "ios" => Ok(json!([{"identifier": "com.apple.CoreSimulator.SimRuntime.iOS-27-2",
                "name": "iOS 27.2", "version": "27.2", "build": "1", "available": true, "platform": "ios"}])),
            "device_types" if self.platform == "ios" => Ok(json!([{"identifier": IPHONE, "name": "iPhone 17", "model": "iPhone18,3",
                "product_family": "iPhone", "screen_width": 1.0, "screen_height": 1.0, "screen_scale": 3.0,
                "platform": "ios", "form_factor": "phone"}])),
            "runtimes" => Ok(json!([35, 36].map(|api| json!({
                "identifier": format!("system-images;android-{api};google_apis;arm64-v8a"), "name": format!("Android {api}"),
                "version": api.to_string(), "build": "1", "available": true, "platform": "android"})))),
            "device_types" => Ok(json!([{"identifier": "pixel_tablet", "name": "Pixel Tablet", "model": "pixel_tablet",
                "product_family": "Android", "screen_width": 1.0, "screen_height": 1.0, "screen_scale": 1.0,
                "platform": "android", "form_factor": "tablet"},
                {"identifier": "phone", "name": "Phone", "model": "", "product_family": "Android", "screen_width": 1.0,
                "screen_height": 1.0, "screen_scale": 1.0, "platform": "android", "form_factor": "phone"}])),
            "create" if self.create_error.is_some() => Err(self.create_error.clone().unwrap_or_default()),
            "create" => {
                let name = params["name"].as_str().expect("name").to_owned();
                self.devices.insert(name.clone(), "Shutdown");
                let made = |ios: &str, android: &str| params[if self.platform == "ios" { ios } else { android }].clone();
                let hardware = made("device_type", "device");
                Ok(json!({"udid": name, "name": name, "state": "Shutdown", "platform": self.platform, "form_factor": params["form_factor"],
                    "sub_platform": self.platform, "device_type_id": hardware.as_str().unwrap_or("custom"), "available": true,
                    "runtime_id": made("runtime", "system_image")}))
            }
            "apps" => Ok(json!(self.apps.get(&device).cloned().unwrap_or_default())),
            // The app a file holds is its name: `/tmp/x/com.example.apk` is `com.example`.
            "install" => {
                self.clock.set(self.clock.get() + self.install_ms);
                let path = Path::new(params["path"].as_str().expect("path"));
                let id = path.file_stem().and_then(|s| s.to_str()).expect("stem").to_owned();
                if id == "broken" {
                    return Err("INSTALL_PARSE_FAILED".into());
                }
                let apps = self.apps.entry(device).or_default();
                if !apps.contains(&id) {
                    apps.push(id);
                }
                Ok(Value::Null)
            }
            "uninstall" => {
                self.apps.entry(device).or_default().retain(|a| params["bundle_id"] != a.as_str());
                Ok(Value::Null)
            }
            "shutdown" => {
                self.devices.insert(device, "Shutdown");
                Ok(Value::Null)
            }
            "delete" => {
                self.devices.remove(&device);
                Ok(Value::Null)
            }
            // Before the boot, as the real one writes them.
            "boot" if self.boot_fails.contains(&device) && params["profile"].is_string() => {
                self.apply_profile(&device, params);
                Err("the simulator didn't come up".into())
            }
            "boot" if self.boot_fails.contains(&device) => Err("the emulator exited".into()),
            "boot_many" => {
                let ids: Vec<&str> = params["devices"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                for id in &ids {
                    self.devices.insert((*id).to_owned(), "Booted");
                }
                Ok(json!({"devices": ids.iter().map(|id| json!({"device": id, "ok": true})).collect::<Vec<_>>()}))
            }
            "boot" => {
                self.clock.set(self.clock.get() + self.boot_ms);
                self.apply_profile(&device, params);
                self.devices.insert(device, "Booted");
                let mut out = json!({"boot_s": 1.0, "was_booted": false});
                if let Some(name) = params["profile"].as_str() {
                    out["profile"] = self.boot_profile.clone().unwrap_or_else(|| json!({"name": name, "disabled": 60, "failed": []}));
                }
                Ok(out)
            }
            "profile" if params["name"].is_null() && self.ledger_error.is_some() => Err(self.ledger_error.unwrap_or_default().into()),
            "profile" if params["name"].is_null() => {
                let on = self.ledger.get(&device).into_iter().flatten();
                Ok(json!({"applied": on.map(|p| (p.clone(), self.held_on.clone())).collect::<serde_json::Map<_, _>>()}))
            }
            "profile" if self.devices.get(&device) != Some(&"Shutdown") => Err(format!("{device} isn't shut down")),
            "profile" => {
                self.ledger.entry(device).or_default().retain(|p| params["name"] != p.as_str());
                Ok(self.profile_answer.clone())
            }
            "reset" if self.reset_fails.contains(&device) => Err(self.reset_error.clone()),
            "reset" => {
                let record = self.records.as_ref().map(|d| d.join("baselines").join(self.platform).join(format!("{device}.json")));
                match record {
                    Some(path) if params["action"] == "capture" => {
                        std::fs::create_dir_all(path.parent().expect("dir")).expect("dir");
                        std::fs::write(path, "{}").expect("record");
                    }
                    Some(path) if !path.is_file() => return Err(format!("no_baseline: {device} has no baseline")),
                    _ => {}
                }
                Ok(self.reset_answer.clone())
            }
            "device_lease" => {
                let owner = params["owner"].as_str().unwrap_or_default();
                match params["action"].as_str() {
                    Some("status") => Ok(match self.leases.get(&device) {
                        Some(o) => json!({"held": true, "holder": {"owner": o}}),
                        None => json!({"held": false}),
                    }),
                    Some("renew") if self.leases.get(&device).map(String::as_str) != Some(owner) => Err("device_not_leased".into()),
                    Some("renew") => Ok(json!({"held": true})),
                    Some("acquire") if crate::lease::undoing(&device).is_some() => Err(crate::lease::undoing(&device).unwrap_or_default()),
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

const IPHONE: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";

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
    let err = open(&mut t, &dir, &create_never(want()), 1_002).expect_err("third");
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
fn the_reusable_count_is_how_many_opens_reuse_a_device() {
    let dir = state_dir("reusable");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted"), ("c", "Booted"), ("d", "Booted"), ("off", "Shutdown")]);
    t.leases.insert("b".into(), "someone".into());
    // `d` is quarantined by its pool: no session gets it.
    let mut book = sim_core::broker::pool_state::Book::default();
    book.add("d", PoolPlatform::Android);
    book.members[0].member.state = sim_core::broker::pool::MemberState::Quarantined;
    for (path, text) in [
        ("pools", json!({"platform": "android", "candidates": ["d"]}).to_string()),
        ("pool-members", serde_json::to_string(&book).expect("book")),
    ] {
        let at = dir.join("broker").join(path);
        std::fs::create_dir_all(&at).expect("dir");
        std::fs::write(at.join("p.json"), text).expect("write");
    }
    let count = |t: &mut Fake, f: FormFactor| {
        let rows = t.call("devices", &json!({})).expect("rows").as_array().cloned().expect("array");
        booted(Some(&dir), &rows, &[], (Platform::Android, f), |id| t.leases.contains_key(id))
    };
    assert_eq!(count(&mut t, FormFactor::Phone), Booted { booted: 4, held: 1, reusable: 2 });
    assert_eq!(count(&mut t, FormFactor::Watch), Booted::default());
    // The next two opens each reuse one, and the third boots.
    for left in [1, 0] {
        assert_eq!(open(&mut t, &dir, &want(), 1_000).expect("opens")["admission"], "reuse");
        assert_eq!(count(&mut t, FormFactor::Phone), Booted { booted: 4, held: 3 - left, reusable: left });
    }
    let out = open(&mut t, &dir, &want(), 1_000).expect("opens");
    assert_eq!((out["device"].as_str(), out["admission"].as_str()), (Some("off"), Some("create")));
    // A golden and a hosted device are no reuse either.
    let row = |id: &str| json!({"udid": id, "state": "Booted", "platform": "ios", "form_factor": "phone"});
    let mut hosted = row("H");
    hosted["remote"] = json!(true);
    let kind = (Platform::Ios, FormFactor::Phone);
    assert_eq!(booted(None, &[row("G"), hosted], &[json!({"udid": "G"})], kind, |_| false), Booted { booted: 1, held: 0, reusable: 0 });
}

#[test]
fn session_open_refuses_what_no_device_matches() {
    let dir = state_dir("nomatch");
    let mut t = Fake::new(&[("a", "Booted")]);
    let hardware = json!({"requirements": {"platform": "android", "hardware": {"exact": "no-such"}}});
    let err = open(&mut t, &dir, &hardware, 1).expect_err("no such hardware");
    assert!(err.starts_with("unsupported_hardware:") && err.contains("no-such"), "{err}");
    let watch = json!({"requirements": {"platform": "android", "form_factor": "watch"}});
    let err = open(&mut t, &dir, &watch, 1).expect_err("no watch image");
    assert!(err.starts_with("missing_runtime:") && err.contains("installed: Android 35, Android 36"), "{err}");
    let release = json!({"requirements": {"platform": "android", "os": {"major": 14}}});
    assert!(open(&mut t, &dir, &release, 1).expect_err("no Android 14").starts_with("missing_runtime:"));
    assert!(t.called("create").is_empty() && t.leases.is_empty());
    let err = open(&mut t, &dir, &json!({"requirements": {}}), 1).expect_err("no platform");
    assert!(err.starts_with("invalid_requirement: requirements needs a `platform`") && !err.contains("missing field"), "{err}");
    let err = open(&mut t, &dir, &json!({"requirements": {"platform": "android", "bogus": 1}}), 1).expect_err("bad requirement");
    assert!(err.starts_with("invalid_requirement:"), "{err}");
    for timeout in [json!(0), json!(3601), json!("9")] {
        let err = open(&mut t, &dir, &json!({"requirements": {"platform": "android"}, "timeout_s": timeout}), 1).expect_err("bad timeout");
        assert!(err.starts_with("invalid_requirement:") && err.contains("timeout_s must be 1-3600"), "{timeout}: {err}");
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
    assert_eq!((t.resets("apply"), &t.called("reset")[0]["device"]), (1, &json!("a")));
    assert!(t.leases.is_empty());
    assert!(out.get("reset_reason").is_none() && out.get("already_closed").is_none(), "{out}");
    // A second close is the first one's answer, and touches no device.
    let calls = t.calls.len();
    let mut again = close(&mut t, &dir, &json!({"session": id}), 3_000).expect("closes again");
    assert_eq!(again.as_object_mut().expect("object").remove("already_closed"), Some(json!(true)));
    assert_eq!((again, t.calls.len()), (out, calls));
    let err = close(&mut t, &dir, &json!({"session": "ses_nope"}), 3_000).expect_err("no such session");
    assert!(err.starts_with("session_not_found:"), "{err}");
    // The device is free for the next session.
    assert_eq!(open(&mut t, &dir, &want(), 4_000).expect("reopens")["device"], "a");
}

/// The close says what it took away (#5587), and says it again when it is asked again.
#[test]
fn session_close_lists_what_the_reset_removed() {
    let dir = state_dir("took");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = open(&mut t, &dir, &want(), 1_000).expect("opens")["session"].clone();
    t.reset_answer = json!({"clean": true, "uninstalled": ["com.mine"], "cleared": ["com.base"], "failed": [],
        "files_removed": ["/sdcard/DCIM/simee/a.jpg"]});
    let out = close(&mut t, &dir, &json!({"session": id}), 2_000).expect("closes");
    // Nothing compared is null, not an empty list.
    let next = open(&mut t, &dir, &want(), 2_500).expect("opens")["session"].clone();
    t.reset_answer["files_removed"] = Value::Null;
    let none = close(&mut t, &dir, &json!({"session": next}), 2_600).expect("closes");
    assert_eq!(none.get("files_removed"), Some(&Value::Null), "{none}");
    let lists = json!([out["uninstalled"], out["cleared"], out["failed"], out["files_removed"]]);
    assert_eq!(lists, json!([["com.mine"], ["com.base"], [], ["/sdcard/DCIM/simee/a.jpg"]]), "{out}");
    let again = close(&mut t, &dir, &json!({"session": id}), 3_000).expect("closes again");
    assert_eq!(again["uninstalled"], json!(["com.mine"]), "{again}");
}

/// `reset` answering `clean: false` is not a clean close: it says so, and what was left.
#[test]
fn session_close_says_the_device_is_not_clean_when_reset_did() {
    let dir = state_dir("unclean");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = open(&mut t, &dir, &want(), 1_000).expect("opens")["session"].clone();
    t.reset_answer = json!({"clean": false, "missing": ["com.gone"], "failed": []});
    let out = close(&mut t, &dir, &json!({"session": id}), 2_000).expect("closes");
    assert_eq!((&out["clean"], &out["reset"], &out["released"]), (&json!(false), &json!(true), &json!(true)));
    assert_eq!(out["reset_left"], json!({"missing": ["com.gone"], "failed": []}));
    let release = &out["receipt"]["release"];
    assert_eq!(release["outcome"], "pending");
    assert!(release["fallback_reason"].as_str().is_some_and(|w| w.contains("com.gone")), "{release}");
    t.reset_answer = json!({"clean": true});
    let id = open(&mut t, &dir, &want(), 3_000).expect("opens")["session"].clone();
    assert_eq!(close(&mut t, &dir, &json!({"session": id}), 4_000).expect("closes")["clean"], true);
}

#[test]
fn session_open_creates_a_device_when_none_matches_and_reuses_it_after() {
    let dir = state_dir("create");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.boot_ms = 5_000;
    let tablet = json!({"requirements": {"platform": "android", "form_factor": "tablet", "hardware": {"exact": "Pixel Tablet"}, "os": {"major": 16}}});
    let out = t.open(&dir, &tablet).expect("opens");
    let made = t.called("create")[0].clone();
    assert_eq!((&made["device"], &made["created_by"], &made["form_factor"]), (&json!("pixel_tablet"), &json!("broker"), &json!("tablet")));
    assert_eq!(made["system_image"], "system-images;android-36;google_apis;arm64-v8a");
    assert_eq!((&out["device"], &out["created"], &out["admission"]), (&made["name"], &json!(true), &json!("create")));
    assert_eq!(out["receipt"]["acquisition"]["boot_ms"], 5_000);
    assert!(out["receipt"]["acquisition"]["create_ms"].is_u64());
    // The new device's baseline is recorded, so its close has something to go back to.
    assert_eq!(t.called("reset")[0]["action"], "capture");
    let closed = close(&mut t, &dir, &json!({"session": out["session"]}), 10_000).expect("closes");
    assert_eq!(closed["clean"], true);
    assert!(t.called("delete").is_empty(), "it stays for the next session");

    // Android's plain `phone` leaves no name in the AVD it makes: the next open finds it anyway.
    let dir = state_dir("create-phone");
    let mut t = Fake::new(&[]);
    let phone = json!({"requirements": {"platform": "android", "hardware": {"exact": "phone"}}});
    let first = t.open(&dir, &phone).expect("opens");
    assert_eq!(t.called("create")[0]["form_factor"], "phone");
    close(&mut t, &dir, &json!({"session": first["session"]}), 10_000).expect("closes");
    assert_eq!(t.open(&dir, &phone).expect("opens")["device"], first["device"]);
    assert_eq!(t.called("create").len(), 1);

    // Under a host that isn't admitting boots, nothing is made.
    let dir = state_dir("create-hold");
    let mut t = Fake::new(&[]);
    t.verdict = "hold";
    assert!(t.open(&dir, &want()).expect_err("hold").starts_with("host_hold:"));
    assert!(t.called("create").is_empty());
}

/// Create, boot and installs share one deadline, and an open that passes it leaves nothing behind.
#[test]
fn session_open_has_one_deadline_and_gives_the_device_back_when_it_passes() {
    let dir = state_dir("deadline");
    let app = dir.join("com.example.apk");
    std::fs::write(&app, b"apk").expect("app");
    let mut p = want();
    p["requirements"]["apps"] = json!([app]);
    p["timeout_s"] = json!(30);
    // A boot that takes 25 s of 30 leaves 5 for an install that takes 10.
    let mut t = Fake::new(&[("Pixel", "Shutdown")]);
    (t.boot_ms, t.install_ms) = (25_000, 10_000);
    let err = t.open(&dir, &p).expect_err("late");
    assert!(err.starts_with("not_ready:") && err.contains("timeout_s 30") && err.contains("installing"), "{err}");
    assert_eq!(t.called("boot")[0]["timeout_s"], 30);
    assert_eq!((t.devices["Pixel"], t.apps["Pixel"].len(), t.leases.len()), ("Shutdown", 0, 0), "as it was");
    assert!(t.open(&dir, &json!({"requirements": {"platform": "android"}, "timeout_s": 60})).is_ok(), "free for the next open");

    // A device made for the open goes with it.
    let dir = state_dir("deadline-create");
    let mut t = Fake::new(&[]);
    t.boot_ms = 31_000;
    let err = t.open(&dir, &json!({"requirements": {"platform": "android"}, "timeout_s": 30})).expect_err("late");
    assert!(err.starts_with("not_ready:") && err.contains("(boot)"), "{err}");
    assert!(t.devices.is_empty() && t.leases.is_empty(), "{:?}", t.devices);
    assert!(list(&mut t, &dir, &json!({"all": true}), 40_000).expect("lists")["sessions"].as_array().expect("s").is_empty());
}

#[test]
fn session_open_installs_the_apps_and_close_removes_them() {
    let dir = state_dir("apps");
    let app = dir.join("com.example.apk");
    std::fs::write(&app, b"apk").expect("app");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    t.apps.insert("b".into(), vec!["com.there".into()]);
    // `b` is the one that has com.there.
    let p = json!({"requirements": {"platform": "android", "apps": ["com.there", app]}});
    let out = t.open(&dir, &p).expect("opens");
    assert_eq!((&out["device"], &out["installed"]), (&json!("b"), &json!(["com.example"])));
    assert!(out["receipt"]["acquisition"]["apps_ms"].is_u64());
    assert_eq!(t.called("install").len(), 1, "nothing was installed on `a`");
    assert!(!t.leases.contains_key("a"));
    // The fake's reset leaves the app, as one without a baseline does: the close removes it, and
    // only it.
    t.reset_fails.insert("b".into());
    close(&mut t, &dir, &json!({"session": out["session"]}), 2_000).expect("closes");
    assert_eq!(t.apps["b"], ["com.there"]);
}

/// #5513: `installed` is what an MCP client may clear unasked, so an app whose data came before the session isn't in it.
#[test]
fn an_app_installed_over_one_already_there_is_not_the_sessions() {
    let dir = state_dir("apps-over");
    let app = dir.join("com.example.apk");
    std::fs::write(&app, b"apk").expect("app");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.apps.insert("a".into(), vec!["com.example".into()]);
    let out = t.open(&dir, &json!({"requirements": {"platform": "android", "apps": [app]}})).expect("opens");
    assert_eq!(t.called("install").len(), 1, "installed over it");
    assert_eq!(out["installed"], Value::Null, "{out}");
    let listed = list(&mut t, &dir, &json!({}), 1_500).expect("lists");
    assert_eq!((listed["sessions"].as_array().map(Vec::len), &listed["sessions"][0]["installed"]), (Some(1), &Value::Null));
    close(&mut t, &dir, &json!({"session": out["session"]}), 2_000).expect("closes");
    assert_eq!(list(&mut t, &dir, &json!({}), 3_000).expect("lists")["sessions"], json!([]), "a closed session has no apps to clear");
    assert_eq!(t.apps["a"], ["com.example"]);
}

#[test]
fn session_open_refuses_apps_it_cannot_put_on_a_device() {
    let dir = state_dir("apps-bad");
    let mut t = Fake::new(&[("a", "Booted")]);
    let with = |apps: Value| json!({"requirements": {"platform": "android", "apps": apps}});
    for bad in [json!([""]), json!(["build/app.apk"]), json!([dir.join("not-there.apk")])] {
        let err = t.open(&dir, &with(bad.clone())).expect_err("refused");
        assert!(err.starts_with("invalid_requirement: apps:"), "{bad}: {err}");
    }
    assert!(!t.methods().contains(&"device_lease"), "refused before a device was taken");
    let err = t.open(&dir, &with(json!(["com.absent"]))).expect_err("absent");
    assert!(err.starts_with("app_unavailable: com.absent isn't installed") && !err.contains("retryable"), "{err}");
    let broken = dir.join("broken.apk");
    std::fs::write(&broken, b"x").expect("file");
    let err = t.open(&dir, &with(json!([broken]))).expect_err("broken");
    assert!(err.starts_with("app_unavailable: install") && err.contains("INSTALL_PARSE_FAILED"), "{err}");
    assert!(t.leases.is_empty());
    assert_eq!(t.devices["a"], "Booted", "a device that ran keeps running");
}

/// `hardware.exact` is the device type: a device somebody named or numbered like one isn't it (#5567).
#[test]
fn a_device_named_like_the_hardware_is_not_that_hardware() {
    let open_exact = |device: &str, hardware: Option<&'static str>, exact: &str| {
        let dir = state_dir("exact");
        let mut t = Fake::new(&[(device, "Booted")]);
        t.hardware.extend(hardware.map(|h| (device.to_owned(), h)));
        let out = t.open(&dir, &json!({"requirements": {"platform": "android", "hardware": {"exact": exact}}}));
        (out.map(|o| o["admission"].clone()), t.called("create").len())
    };
    // The fake's rows carry the id as both `udid` and `name`.
    for name in ["Pixel Tablet", "pixel_tablet"] {
        assert_eq!(open_exact(name, None, name), (Ok(json!("create")), 1), "{name} is a pixel_8");
    }
    let (refused, made) = open_exact("my phone", None, "my phone");
    assert!(refused.expect_err("no hardware is called that").starts_with("unsupported_hardware:") && made == 0);
    // The id, or the display name of its type, still finds the hardware, whatever the device is called.
    for exact in ["pixel_tablet", "PIXEL_TABLET", "Pixel Tablet"] {
        assert_eq!(open_exact("a", Some("pixel_tablet"), exact), (Ok(json!("reuse")), 0), "{exact}");
    }
    // A profile `device_types` doesn't list is the AVD's own `hw.device.name`.
    assert_eq!(open_exact("a", None, "pixel_8"), (Ok(json!("reuse")), 0));
}

/// A namespace's first iOS open makes the namespace's device set (#5505); a set somebody named and
/// mistyped is refused as every read of it is (#409).
#[cfg(unix)] // a device set is a `/`-rooted path (iOS simulators, macOS hosts); a Windows temp dir is not
#[test]
fn session_open_makes_only_the_namespaces_own_device_set() {
    let dir = state_dir("own-set");
    let resolved = |p: &Path| crate::params::device_set_with(&json!({"set": p.to_str()}), None).expect("a set").expect("named");
    let own = PathBuf::from(resolved(&dir.join("ios-set.noindex")));
    // What an older simee called it, for a server that has it in its environment.
    assert!(is_own_set(&dir, own.to_str().expect("utf-8")) && is_own_set(&dir, &resolved(&dir.join("ios-set"))));
    let p = json!({"requirements": {"platform": "ios", "hardware": {"exact": "iPhone18,3"}}});
    let ios = |set: &Path| {
        let mut t = Fake::new(&[]);
        (t.platform, t.set) = ("ios", Some(set.to_owned()));
        t
    };

    let android = json!({"requirements": {"platform": "android"}});
    make_own_set(&dir, own.to_str(), &android).expect("nothing to do");
    assert!(!own.exists(), "an Android open leaves it alone");
    make_own_set(&dir, own.to_str(), &p).expect("makes it");
    let mut t = ios(&own);
    let out = t.open(&dir, &p).expect("opens");
    assert_eq!((&out["created"], &out["admission"]), (&json!(true), &json!("create")));
    assert_eq!(t.called("create")[0]["device_type"], IPHONE);

    let typo = PathBuf::from(resolved(&dir.join("ios-sett")));
    make_own_set(&dir, typo.to_str(), &p).expect("not its business");
    assert!(!typo.exists());
    let err = ios(&typo).open(&dir, &p).expect_err("refused");
    assert!(err.contains("ios-sett doesn't exist") && err.contains("create"), "{err}");
}

#[test]
fn session_open_matches_the_release_of_the_devices_runtime() {
    let dir = state_dir("os");
    let mut t = Fake::new(&[("a", "Booted")]);
    let out = t.open(&dir, &json!({"requirements": {"platform": "android", "os": {"minimum": "15"}}})).expect("opens");
    assert_eq!((&out["device"], &out["admission"]), (&json!("a"), &json!("reuse")), "an API 35 device is Android 15");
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
    assert_eq!((&out["artifacts"]["files"], &out["artifacts"]["incidents"]), (&json!(1), &json!(0)));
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
    assert_eq!((&out["reset_reason"], &out["reset_error"]), (&json!("no_baseline"), &json!("no_baseline: a has no baseline")));
}

/// Each way a device can come back unclean has its own reason (#5517).
#[test]
fn session_close_says_why_the_device_is_not_clean() {
    let dir = state_dir("reasons");
    let mut t = Fake::new(&[("a", "Booted")]);
    let mut close_with = |answer: Result<Value, &str>| {
        t.reset_fails.clear();
        match answer {
            Ok(v) => t.reset_answer = v,
            Err(e) => {
                t.reset_fails.insert("a".into());
                t.reset_error = e.into();
            }
        }
        let id = open(&mut t, &dir, &want(), 1_000).expect("opens")["session"].clone();
        let out = close(&mut t, &dir, &json!({"session": id}), 2_000).expect("closes");
        (out["reset_reason"].clone(), out["clean"].clone(), out["reset"].clone())
    };
    let unclean = |why: &str, ran: bool| (json!(why), json!(false), json!(ran));
    assert_eq!(close_with(Err("no_baseline: a has no baseline")), unclean("no_baseline", false));
    assert_eq!(close_with(Err("adb: cmd settings: exit 1")), unclean("reset_failed", false));
    assert_eq!(close_with(Err("device_lost: a exited during reset")), unclean("device_gone", false));
    assert_eq!(close_with(Ok(json!({"clean": false, "missing": ["com.gone"], "failed": []}))), unclean("baseline_mismatch", true));
    let failed = json!({"clean": false, "missing": ["com.gone"], "failed": [{"step": "put"}]});
    assert_eq!(close_with(Ok(failed)), unclean("reset_incomplete", true));
    assert_eq!(close_with(Ok(json!({"clean": true}))), (Value::Null, json!(true), json!(true)));
}

/// A retried close can tell what ended the session (#5467), and `sessions` finds it by its id.
#[test]
fn a_session_that_ended_by_itself_answers_its_end_to_a_close_and_by_id() {
    let dir = state_dir("ended");
    let mut t = Fake::new(&[("a", "Booted")]);
    let id = t.open(&dir, &want()).expect("opens")["session"].clone();
    let by_id = |t: &mut Fake, now| list(t, &dir, &json!({"session": id}), now).expect("lists")["sessions"].clone();
    assert_eq!(by_id(&mut t, 2_000)[0]["state"], "open");
    let lapsed = by_id(&mut t, 1_000 + IDLE_MS);
    assert_eq!((&lapsed[0]["close_reason"], &lapsed[0]["clean"]), (&json!("idle_timeout"), &json!(true)));
    let out = close(&mut t, &dir, &json!({"session": id}), 2_000 + IDLE_MS).expect("closes");
    assert_eq!((&out["already_closed"], &out["close_reason"]), (&json!(true), &json!("idle_timeout")));
    assert_eq!((&out["receipt"], &out["released"]), (&lapsed[0]["receipt"], &json!(true)));

    let lost = t.open(&dir, &want()).expect("opens")["session"].clone();
    t.devices.clear();
    let out = close(&mut t, &dir, &json!({"session": lost}), 1_500).expect("closes");
    assert_eq!((&out["state"], &out["reset_reason"], &out["already_closed"]), (&json!("failed"), &json!("device_gone"), &json!(true)));

    // One from before ends were kept.
    Store::new(&dir).update(|rs| rs.iter_mut().for_each(|r| r.end = None)).expect("rewrites");
    let out = close(&mut t, &dir, &json!({"session": id}), 2_000 + IDLE_MS).expect("closes");
    assert_eq!((&out["reset"], &out["clean"], &out["released"]), (&json!(true), &json!(true), &json!(true)));
    let err = list(&mut t, &dir, &json!({"session": "ses_nope"}), 3_000).expect_err("no such session");
    assert!(err.starts_with("session_not_found:"), "{err}");
}

/// A client finds its sessions by the names it gave them (#5516); its device's lease stays the broker's.
#[test]
fn sessions_are_found_by_the_label_and_owner_their_client_gave() {
    let dir = state_dir("names");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted"), ("c", "Booted")]);
    let named = |label: Value, owner: Value| {
        let mut p = want();
        (p["label"], p["owner"]) = (label, owner);
        p
    };
    let one = open(&mut t, &dir, &named(json!("ci-1"), json!("runner")), 1).expect("one");
    let lease = json!(format!("session:{}", one["session"].as_str().expect("session")));
    assert_eq!((&one["label"], &one["owner"], &one["lease"]["owner"]), (&json!("ci-1"), &json!("runner"), &lease));
    assert_eq!((&one["receipt"]["label"], &one["receipt"]["owner"]), (&json!("ci-1"), &json!("runner")));
    assert_eq!(json!(t.leases[one["device"].as_str().expect("device")]), lease);
    let two = open(&mut t, &dir, &named(json!("ci-2"), Value::Null), 2).expect("two");
    // The CLI's `--owner session:<id>` says who calls, and names nothing.
    let three = open(&mut t, &dir, &named(Value::Null, json!("session:other")), 3).expect("three");
    assert_eq!(three["owner"], three["lease"]["owner"]);
    let mut find = |p: Value| -> Vec<Value> {
        let rows = list(&mut t, &dir, &p, 4).expect("lists")["sessions"].clone();
        rows.as_array().expect("rows").iter().map(|r| r["session"].clone()).collect()
    };
    let (one, two, three_id) = (one["session"].clone(), two["session"].clone(), three["session"].clone());
    assert_eq!(find(json!({"label": "ci-1"})), std::slice::from_ref(&one));
    assert_eq!(find(json!({"label": "ci-*"})), [one.clone(), two.clone()]);
    assert_eq!(find(json!({"label": "ci"})), [Value::Null; 0]);
    assert_eq!(find(json!({"owner": "runner"})), std::slice::from_ref(&one));
    assert_eq!(find(json!({"owner": lease})), std::slice::from_ref(&one));
    assert_eq!(find(json!({"device": three["device"], "state": "open"})), [three_id]);
    close(&mut t, &dir, &json!({"session": one}), 5).expect("closes");
    let mut find = |p: Value| list(&mut t, &dir, &p, 6).expect("lists")["sessions"].as_array().expect("rows").len();
    assert_eq!((find(json!({"label": "ci-1"})), find(json!({"label": "ci-1", "state": "closed"}))), (0, 1));
    assert_eq!((find(json!({"label": "ci-1", "all": true})), find(json!({"state": "failed"}))), (1, 0));

    let err = list(&mut t, &dir, &json!({"state": "over"}), 7).expect_err("no such state");
    assert!(err.contains("open, closed or failed"), "{err}");
    let taken = t.leases.len();
    for bad in [json!(""), json!("x".repeat(129)), json!(7)] {
        let err = open(&mut t, &dir, &named(bad.clone(), Value::Null), 8).expect_err("a bad label");
        assert!(err.starts_with("invalid_requirement:") && err.contains("`label` must be"), "{bad}: {err}");
    }
    assert_eq!(t.leases.len(), taken);
}

/// A device nobody recorded is recorded when a session gets it, once, before the session's apps (#5570).
#[test]
fn session_open_records_a_baseline_on_a_device_that_has_none() {
    for state in ["Booted", "Shutdown"] {
        let dir = state_dir("admission-baseline");
        let app = dir.join("com.example.apk");
        std::fs::write(&app, b"apk").expect("app");
        let mut t = Fake::new(&[("a", state)]);
        t.records = Some(dir.to_path_buf());
        let mut p = want();
        p["requirements"]["apps"] = json!([app]);
        let first = t.open(&dir, &p).expect("opens");
        assert_eq!(first["receipt"]["acquisition"]["reset_baseline"], json!({"kind": "admission", "unverified": true}));
        let at = |m: &str| t.methods().iter().position(|c| *c == m).expect("called");
        assert!(at("reset") < at("install"), "{:?}", t.methods());
        assert_eq!(t.called("reset")[0]["owner"], first["owner"]);
        let closed = close(&mut t, &dir, &json!({"session": first["session"]}), 2_000).expect("closes");
        assert_eq!((&closed["clean"], &closed["reset"]), (&json!(true), &json!(true)), "{closed}");
        let second = t.open(&dir, &p).expect("opens again");
        assert_eq!(second["receipt"]["acquisition"]["reset_baseline"], json!({"kind": "recorded"}));
        assert_eq!(t.resets("capture"), 1, "a device with a baseline keeps it");
        // One without the names of the files in shared storage says so.
        close(&mut t, &dir, &json!({"session": second["session"]}), 3_000).expect("closes");
        let old = sim_guest::device_baseline::Baseline { platform: "android".into(), device: "a".into(), ..Default::default() };
        std::fs::write(dir.join("baselines/android/a.json"), json!(old).to_string()).expect("record");
        let third = t.open(&dir, &p).expect("opens again");
        let baseline = &third["receipt"]["acquisition"]["reset_baseline"];
        assert!(
            baseline["kind"] == "recorded" && baseline["error"].as_str().is_some_and(|e| e.contains("no names of the files")),
            "{baseline}"
        );
        t.reset_answer = json!({"clean": true, "files_error": "no /sdcard"});
        std::fs::remove_file(dir.join("baselines/android/a.json")).expect("forget");
        close(&mut t, &dir, &json!({"session": third["session"]}), 4_000).expect("closes");
        let fourth = t.open(&dir, &p).expect("opens again");
        assert_eq!(fourth["receipt"]["acquisition"]["reset_baseline"]["error"], "no /sdcard", "{fourth}");
    }
}

#[test]
fn a_device_whose_baseline_cannot_be_taken_is_admitted_and_says_so() {
    let dir = state_dir("no-baseline");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.records = Some(dir.to_path_buf());
    t.reset_fails.insert("a".into());
    t.reset_error = "the read failed".into();
    let out = t.open(&dir, &want()).expect("opens");
    assert_eq!(out["receipt"]["acquisition"]["reset_baseline"], json!({"kind": "no_baseline", "error": "the read failed"}));
    // One the open puts at a state is known to be at it, and one just made is new.
    let dir = state_dir("known-baseline");
    let mut t = Fake::new(&[("b", "Booted")]);
    t.records = Some(dir.to_path_buf());
    t.snapshots.insert("b".into(), vec!["s".into()]);
    let out = t.open(&dir, &at_state("s")).expect("opens");
    assert_eq!(out["receipt"]["acquisition"]["reset_baseline"], json!({"kind": "admission"}));
    let tablet = json!({"requirements": {"platform": "android", "form_factor": "tablet"}});
    let out = t.open(&dir, &tablet).expect("creates");
    assert_eq!(out["receipt"]["acquisition"]["reset_baseline"], json!({"kind": "created"}));
}

fn resolve(t: &mut Fake, dir: &Path, requirements: Value) -> Value {
    super::resolve::resolve(t, dir, &json!({"requirements": requirements}), false).expect("answers")
}

#[test]
fn session_open_takes_a_family_and_an_api_level() {
    let dir = state_dir("family");
    let mut t = Fake::new(&[("nine", "Booted"), ("a", "Booted")]);
    t.hardware.insert("nine".into(), "pixel_9_pro");
    let pixel = json!({"requirements": {"platform": "android", "hardware": {"family": "Pixel"}, "os": {"api_level_min": 34}}});
    let out = t.open(&dir, &pixel).expect("opens");
    assert_eq!(out["device"], "a", "a pixel_8, not the pixel_9_pro");
    let acquisition = &out["receipt"]["acquisition"];
    assert_eq!((&acquisition["device_type"], &acquisition["api_level"]), (&json!("pixel_8"), &json!(35)));
    // Nothing here is a tablet: one is made on the lowest image, though a newer is installed.
    let tablet = json!({"requirements": {"platform": "android", "hardware": {"family": "pixel_tablet"}, "os": {"api_level_min": 34}}});
    let made = t.open(&dir, &tablet).expect("creates");
    assert_eq!(t.called("create")[0]["system_image"], "system-images;android-35;google_apis;arm64-v8a");
    assert_eq!(made["receipt"]["acquisition"]["device_type"], "pixel_tablet");
    let unknown = json!({"requirements": {"platform": "android", "hardware": {"family": "galaxy"}}});
    let err = t.open(&dir, &unknown).expect_err("no such family");
    assert!(err.starts_with("unsupported_hardware:") && err.contains("pixel_tablet"), "{err}");
}

#[test]
fn real_push_takes_a_device_with_play_services() {
    let dir = state_dir("real-push");
    let mut t = Fake::new(&[("a", "Booted")]);
    let asked = |platform: &str| json!({"platform": platform, "capabilities": ["real_push"]});
    assert_eq!(resolve(&mut t, &dir, asked("android"))["device"], "a", "a google_apis image");
    let capable = |runtime: &str| {
        let d = Listed::new(&json!({"udid": "a", "name": "a", "state": "Booted", "platform": "android", "runtime_id": runtime}))
            .expect("a row");
        satisfies(&requirement_of(&asked("android")).expect("reads"), &d, &[])
    };
    assert!(capable("system-images;android-36;google_apis_playstore;arm64-v8a"));
    assert!(!capable("system-images;android-36;default;arm64-v8a") && !capable("android-36"));
}

/// A client limited to some devices is told of its own only.
#[test]
fn requirement_resolve_keeps_to_the_devices_it_is_told() {
    let dir = state_dir("resolve-within");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Shutdown")]);
    let mut within = |devices: Value, create: bool| {
        let p = json!({"requirements": {"platform": "android"}, crate::WITHIN: {"devices": devices, "create": create}});
        super::resolve::resolve(&mut t, &dir, &p, false).expect("answers")
    };
    let own = within(json!(["b"]), false);
    assert_eq!((&own["device"], own["matches"].as_array().map(Vec::len)), (&json!("b"), Some(1)), "though `a` runs");
    let none = within(json!([]), false);
    assert_eq!((&none["refusal"]["code"], &none["matches"], &none["create"]), (&json!("unsupported_hardware"), &json!([]), &Value::Null));
    assert!(within(json!([]), true)["create"].is_object());
}

#[test]
fn requirement_resolve_says_what_an_open_does_and_does_nothing() {
    let dir = state_dir("resolve");
    let phone = json!({"platform": "android", "form_factor": "phone"});
    let mut t = Fake::new(&[("off", "Shutdown"), ("on", "Booted")]);
    let found = resolve(&mut t, &dir, phone.clone());
    // `methods`' tests, `misfit` among them, build on unix only.
    #[cfg(unix)]
    {
        let schema = crate::output_schema("requirement_resolve").expect("schema");
        assert_eq!(crate::methods::tests::misfit(&schema, &found, "requirement_resolve"), None);
    }
    assert_eq!(
        (&found["device"], &found["matches"][0]["device"], found["matches"].as_array().map(Vec::len)),
        (&json!("on"), &json!("on"), Some(2))
    );
    assert_eq!((&found["matches"][0]["api_level"], &found["matches"][0]["hardware"]), (&json!(35), &json!("pixel_8")));
    let opened = t.open(&dir, &json!({"requirements": phone})).expect("opens");
    assert_eq!(opened["device"], "on", "as it said");
    // The rest of the table needs a boot, which a held host refuses.
    t.verdict = "hold";
    let held = resolve(&mut t, &dir, phone.clone());
    assert_eq!((&held["matches"][0]["held"], &held["refusal"]["code"], &held["device"]), (&json!(true), &json!("host_hold"), &Value::Null));
    assert!(held["refusal"]["retryable"] == true && held["refusal"]["retry_after_ms"].is_u64(), "{held}");
    t.verdict = "admit";
    t.leases.insert("off".into(), "somebody".into());
    assert_eq!(resolve(&mut t, &dir, phone)["create"]["form_factor"], "phone", "every one is held, and the host admits another");
    let tablet = resolve(&mut t, &dir, json!({"platform": "android", "form_factor": "tablet", "os": {"api_level_min": 30}}));
    assert_eq!((&tablet["create"]["api_level"], &tablet["create"]["form_factor"]), (&json!(35), &json!("tablet")));
    for (bad, code) in [
        (json!({"platform": "android", "hardware": {"exact": "no-such-profile"}}), "unsupported_hardware"),
        (json!({"platform": "android", "form_factor": "tablet", "os": {"api_level": 21}}), "missing_runtime"),
        (json!({"platform": "ios", "os": {"api_level": 34}}), "invalid_requirement"),
        (json!({"platform": "android", "state": "nope"}), "state_unavailable"),
    ] {
        let refusal = resolve(&mut t, &dir, bad.clone())["refusal"].clone();
        let opened = t.open(&dir, &json!({"requirements": bad})).expect_err("refused");
        assert!(refusal["code"] == code && opened.starts_with(&format!("{code}:")), "{bad}: {refusal} {opened}");
    }
    let mut t = Fake::new(&[("off", "Shutdown")]);
    resolve(&mut t, &dir, json!({"platform": "android", "os": {"api_level": 36}}));
    resolve(&mut t, &dir, json!({"platform": "android"}));
    for (method, params) in &t.calls {
        let reads = matches!(method.as_str(), "devices" | "runtimes" | "device_types" | "farm_status") || params["action"] == "status";
        assert!(reads, "{method} {params}");
    }
}

/// The releases an `os` can name (#5919), whichever way the answer goes.
#[test]
fn requirement_resolve_lists_the_runtimes_its_hardware_runs_on() {
    let dir = state_dir("resolve-runtimes");
    let mut t = Fake::new(&[("on", "Booted")]);
    let image = |api: u64| format!("system-images;android-{api};google_apis;arm64-v8a");
    let listed =
        json!([{"runtime": image(36), "release": "16", "api_level": 36}, {"runtime": image(35), "release": "15", "api_level": 35}]);
    for (more, outcome) in [
        (json!({}), "device"),
        (json!({"form_factor": "tablet", "os": {"api_level": 35}}), "create"),
        (json!({"form_factor": "tablet", "os": {"api_level": 21}}), "refusal"),
    ] {
        let mut requirement = json!({"platform": "android"});
        requirement.as_object_mut().expect("object").extend(more.as_object().expect("object").clone());
        let found = resolve(&mut t, &dir, requirement);
        assert!(found["runtimes"] == listed && found.get(outcome).is_some(), "{found}");
    }
    let unknown = resolve(&mut t, &dir, json!({"platform": "android", "hardware": {"exact": "no-such-profile"}}));
    assert_eq!((&unknown["refusal"]["code"], &unknown["runtimes"]), (&json!("unsupported_hardware"), &json!([])));
    assert!(resolve(&mut t, &dir, json!({"platform": "android", "state": "nope"})).get("runtimes").is_none());
    let mut limited = json!({"requirements": {"platform": "android"}});
    limited[crate::WITHIN] = json!({"devices": ["on"], "create": false});
    let found = super::resolve::resolve(&mut t, &dir, &limited, false).expect("answers");
    assert_eq!((&found["device"], found.get("runtimes")), (&json!("on"), None));
}

/// A namespace's device set isn't made by asking (#5505). A set's path is a Mac's: Windows paths are refused.
#[cfg(unix)]
#[test]
fn requirement_resolve_answers_before_a_namespaces_set_is_made() {
    let dir = state_dir("resolve-set");
    let mut t = Fake::new(&[]);
    let set = sim_core::namespace::device_set(&dir).path;
    (t.platform, t.set) = ("ios", Some(set.clone()));
    let p = json!({"requirements": {"platform": "ios"}});
    std::fs::create_dir_all(&*dir).expect("state");
    let named = crate::params::device_set_with(&json!({"set": set}), None).expect("set").expect("a set");
    assert!(lacks_own_set(&dir, &named, &p));
    let found = super::resolve::resolve(&mut t, &dir, &p, true).expect("answers");
    assert_eq!((&found["create"]["hardware"], found["create"].get("api_level")), (&json!(IPHONE), None), "{found}");
    assert!(!set.exists());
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

/// #6026: an older simee's session is on a device in `ios-set`, while this one lists `ios-set.noindex`.
#[test]
fn a_session_on_a_device_in_the_namespaces_other_set_is_not_lost() {
    const OLD: &str = "409409A0-0000-4000-8000-000000000409";
    const NEW: &str = "409409A0-0000-4000-8000-000000000410";
    let dir = state_dir("both-sets");
    let plist = |set: &str, udid: &str| dir.join(set).join(udid).join("device.plist");
    for file in [plist("ios-set", OLD), plist("ios-set.noindex", NEW)] {
        std::fs::create_dir_all(file.parent().expect("a directory")).expect("device");
        std::fs::write(file, "").expect("plist");
    }
    let with = |udid: &str| {
        let mut t = Fake::new(&[(udid, "Booted")]);
        t.platform = "ios";
        t
    };
    let session = open(&mut with(OLD), &dir, &json!({"requirements": {"platform": "ios"}}), 1_000).expect("opens")["session"].clone();
    let state = |now: u64| {
        let all = list(&mut with(NEW), &dir, &json!({"all": true}), now).expect("lists");
        assert_eq!(all["sessions"][0]["session"], session, "{all}");
        all["sessions"][0]["state"].clone()
    };
    let store = Store::new(&dir);
    super::feed::look(&mut with(NEW), &store);
    assert_eq!(state(2_000), "open");
    std::fs::remove_file(plist("ios-set", OLD)).expect("deleted");
    assert_eq!(state(3_000), "failed", "in neither set");
}

/// A host whose device [`OTHER`] is in the device set `.1`: a call for it that names another set, or none, can't find it.
struct Elsewhere(Fake, String);

const OTHER: &str = "607060A0-0000-4000-8000-000000000002";

impl Methods for Elsewhere {
    fn call(&mut self, method: &str, p: &Value) -> Result<Value, String> {
        if p["device"] == OTHER && p["set"] != self.1.as_str() {
            return Err(format!("no device matches {OTHER}"));
        }
        self.0.call(method, p)
    }
    fn resolve(&mut self, p: &Value) -> Result<(DevicePlatform, String), String> {
        self.0.resolve(p)
    }
}

/// #6070: the reset at a timeout looked for the device in the set of the command that found the time was up.
#[test]
fn an_expired_session_is_reset_in_the_set_its_device_is_in() {
    // In a set of the namespace, or one a command named: the record says which.
    for (at, set) in ["ios-set", "elsewhere"].into_iter().enumerate() {
        let dir = state_dir(&format!("reset-in-{at}"));
        let set = dir.join(set);
        std::fs::create_dir_all(set.join(OTHER)).expect("device");
        std::fs::write(set.join(OTHER).join("device.plist"), "").expect("plist");
        let set = set.to_str().expect("utf-8").to_owned();
        let mut t = Fake::new(&[(OTHER, "Booted")]);
        t.platform = "ios";
        let id = t.open(&dir, &json!({"requirements": {"platform": "ios"}})).expect("opens")["session"].clone();
        let record = |set: Option<&str>| {
            let set = set.map(str::to_owned);
            Store::new(&dir).update(|rs| rs[0].device_set = set).expect("stored");
        };
        // The command that looks lists no device: its own set is empty.
        t.devices.clear();
        t.calls.clear();
        let mut t = Elsewhere(t, set.clone());
        record(Some(&set));
        assert_eq!(list(&mut t, &dir, &json!({"session": id}), 2_000).expect("lists")["sessions"][0]["state"], "open");
        let ended = list(&mut t, &dir, &json!({"session": id}), 1_000 + IDLE_MS).expect("lists")["sessions"][0].clone();
        assert_eq!((&ended["close_reason"], &ended["clean"]), (&json!("idle_timeout"), &json!(true)), "{ended}");
        assert_eq!(t.0.called("reset").len(), 1);
        assert!(t.0.leases.is_empty(), "{:?}", t.0.leases);
    }
}

/// While a canceled call is undone nobody may reset its device (#6042), so the session ends once that is over.
#[cfg(unix)]
#[test]
fn a_session_ends_only_once_the_undo_on_its_device_is_over() {
    const ID: &str = "session-undone";
    let dir = state_dir("undone");
    let mut t = Fake::new(&[(ID, "Booted")]);
    let id = t.open(&dir, &want()).expect("opens")["session"].clone();
    let state = |t: &mut Fake| list(t, &dir, &json!({"session": id}), 1_000 + IDLE_MS).expect("lists")["sessions"][0].clone();
    let undo = crate::undo::hold(Platform::Android, ID).map_err(drop).expect("free");
    let refused = close(&mut t, &dir, &json!({"session": id}), 2_000).expect_err("refused");
    assert!(refused.starts_with("device_undoing: ") && refused.contains("try again in a few seconds"), "{refused}");
    assert_eq!(state(&mut t)["state"], "open");
    assert!(t.resets("apply") == 0 && t.leases.contains_key(ID));
    drop(undo);
    let ended = state(&mut t);
    assert_eq!((&ended["close_reason"], &ended["clean"]), (&json!("idle_timeout"), &json!(true)), "{ended}");
}

/// One stored before sessions named their set ends as it did: closed, its reset failed.
#[test]
fn an_expired_session_without_a_set_still_closes() {
    let dir = state_dir("reset-no-set");
    let device = dir.join("ios-set").join(OTHER);
    std::fs::create_dir_all(&device).expect("device");
    std::fs::write(device.join("device.plist"), "").expect("plist");
    let mut t = Fake::new(&[(OTHER, "Booted")]);
    t.platform = "ios";
    t.open(&dir, &json!({"requirements": {"platform": "ios"}})).expect("opens");
    let stored = std::fs::read_dir(dir.join("broker")).expect("store").flatten().filter_map(|e| std::fs::read_to_string(e.path()).ok());
    assert!(stored.collect::<String>().find("device_set").is_none(), "the default set isn't written");
    let mut t = Elsewhere(t, "/a/set".into());
    let ended = list(&mut t, &dir, &json!({"all": true}), 1_000 + IDLE_MS).expect("lists")["sessions"][0].clone();
    assert_eq!((&ended["state"], &ended["clean"]), (&json!("closed"), &json!(false)), "{ended}");
}

#[test]
fn session_recovery_fails_a_lapsed_session_whose_device_is_gone_without_a_reset() {
    let dir = state_dir("lapsed-gone");
    let mut t = Fake::new(&[("a", "Booted")]);
    open(&mut t, &dir, &want(), 1_000).expect("opens");
    let mut after = Fake::new(&[]);
    let all = list(&mut after, &dir, &json!({"all": true}), 1_000 + IDLE_MS).expect("lists");
    assert_eq!(all["sessions"][0]["state"], "failed", "{all}");
    assert_eq!(all["sessions"][0]["receipt"]["release"]["outcome"], "destroyed");
    assert_eq!(all["sessions"][0]["receipt"]["release"]["fallback_reason"], "device_lost");
    assert!(after.called("reset").is_empty());
    let incidents = sim_core::broker::incident_store::IncidentDir::new(dir.join("incidents")).list(None, None).expect("incidents");
    let incidents = json!(incidents);
    assert_eq!((incidents.as_array().map(Vec::len), &incidents[0]["device"]), (Some(1), &json!("a")), "{incidents}");
    assert_eq!(incidents[0]["session"]["session"], all["sessions"][0]["session"]);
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

/// A provider's fixed device can be under a canceled call's undo, as a local one can (#6214).
#[cfg(unix)]
#[test]
fn a_provider_device_being_undone_says_so_and_opens_afterwards() {
    let dir = state_dir("remote-undone");
    let (w, mut providers) = world();
    let mut t = Fake::new(&[]);
    let undo = crate::undo::hold(Platform::Android, "hosted.example:5555").map_err(drop).expect("free");
    let err = open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect_err("refused");
    assert!(err.starts_with("device_undoing: hosted.example:5555 ") && err.ends_with("(retryable, retry_after_ms 2000)"), "{err}");
    assert_eq!(w.borrow().released, ["vm-1"]);
    drop(undo);
    open_with(&mut t, &dir, &mut providers, &hosted(), 2_000).expect("opens");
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
    open_with(&mut t, &dir, &mut providers, &hosted(), 1_000).expect("opens");
    let all = list_with(&mut t, &dir, &mut providers, &json!({"all": true}), 1_000 + IDLE_MS).expect("lists");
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
    assert_eq!(t.resets("apply"), 1);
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

/// Joins the farm's queue of the state directory as another process would.
fn queued_ahead(dir: &Path, method: &str) -> sim_host::farm::Ticket {
    let entry = sim_host::farm::Entry { pid: 4242, method: method.into(), subject: "a test".into(), devices: vec!["X".into()] };
    sim_host::farm::Farm::at(dir.join("farm")).join(entry).expect("joins")
}

/// An open that takes only a device that is there.
fn create_never(mut p: Value) -> Value {
    p["create"] = json!("never");
    p
}

fn waiting(timeout_s: u64) -> Value {
    json!({"requirements": {"platform": "android", "form_factor": "phone"}, "admission": "wait", "timeout_s": timeout_s, "one_shot": true})
}

#[test]
fn an_open_that_waits_gets_the_device_when_it_is_freed_and_says_how_long_it_waited() {
    let dir = state_dir("wait-freed");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.leases.insert("a".into(), "someone".into());
    // Each look takes a second; the holder lets go during the fourth.
    t.look_ms = 1_000;
    t.free_at = Some((5_000, "a".into()));
    let out = t.open(&dir, &create_never(waiting(60))).expect("opens");
    assert_eq!((&out["device"], &out["admission"]), (&json!("a"), &json!("reuse")));
    let waited = out["receipt"]["acquisition"]["admission_wait_ms"].as_u64().expect("measured");
    assert!((3_000..=5_000).contains(&waited), "{out}");
    let acquires = t.called("device_lease").iter().filter(|p| p["action"] == "acquire").count();
    assert_eq!(acquires, 1, "no lease is asked for while it waits");
    assert!(sim_host::farm::Farm::at(dir.join("farm")).queue().expect("queue").is_empty(), "it left the queue");
    // An open that doesn't ask to wait measures nothing.
    let plain = t.open(&state_dir("wait-plain"), &create_never(want()));
    assert!(plain.expect_err("held").starts_with("device_cap:"));
}

/// Its time can end while a canceled call's undo has the only match (#6214).
#[cfg(unix)]
#[test]
fn an_open_that_waited_for_an_undo_names_it() {
    const ID: &str = "wait-undone";
    let dir = state_dir("wait-undone");
    let mut t = Fake::new(&[(ID, "Booted")]);
    t.look_ms = 1_000;
    let _undo = crate::undo::hold(Platform::Android, ID).map_err(drop).expect("free");
    let err = t.open(&dir, &create_never(waiting(5))).expect_err("never free");
    assert!(err.starts_with("device_cap: no device was admitted within timeout_s 5"), "{err}");
    assert!(err.contains("device_undoing: wait-undone is being shut down after a canceled call"), "{err}");
    let detail = sim_core::error_detail::classify(&err);
    assert_eq!((detail.code, detail.retry_after_ms), ("device_cap", Some(5_000)));
}

#[test]
fn an_open_that_waits_on_the_host_boots_when_it_admits_or_times_out_retryable() {
    let dir = state_dir("wait-host");
    let mut t = Fake::new(&[("Pixel", "Shutdown")]);
    (t.look_ms, t.verdict, t.admits_at) = (1_000, "hold", Some(4_000));
    let out = t.open(&dir, &waiting(60)).expect("opens");
    assert_eq!((&out["admission"], t.called("boot").len()), (&json!("create"), 1));

    let dir = state_dir("wait-timeout");
    let mut t = Fake::new(&[("Pixel", "Shutdown")]);
    (t.look_ms, t.verdict) = (1_000, "backoff");
    let err = t.open(&dir, &waiting(5)).expect_err("never admitted");
    assert!(err.starts_with("host_backoff: no device was admitted within timeout_s 5") && err.contains("retry_after_ms 30000"), "{err}");
    let detail = sim_core::error_detail::classify(&err);
    assert_eq!((detail.retryable, detail.retry_after_ms), (true, Some(30_000)));
    assert!(t.leases.is_empty() && t.called("boot").is_empty());
    assert!(sim_host::farm::Farm::at(dir.join("farm")).queue().expect("queue").is_empty());

    let mut bad = want();
    bad["admission"] = json!("ignore");
    assert!(t.open(&dir, &bad).expect_err("no such mode").starts_with("invalid_requirement: admission is wait or refuse"));
}

/// Arrival order: a device an earlier open waits for is left to it, and a boot queued earlier goes first.
#[test]
fn an_open_that_waits_leaves_the_ones_ahead_their_turn() {
    let dir = state_dir("wait-order");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Booted")]);
    t.look_ms = 1_000;
    let mut first = queued_ahead(&dir, "session_open");
    first.wait_for_devices(vec!["a".into()]).expect("says so");
    let second = t.open(&dir, &waiting(5)).expect("the other device is free");
    assert_eq!(second["device"], "b");
    let err = t.open(&dir, &create_never(waiting(5))).expect_err("a is the first one's");
    assert!(err.starts_with("device_cap: no device was admitted within timeout_s 5"), "{err}");
    // One that hasn't said what it waits for may want any of them.
    first.wait_for_devices(Vec::new()).expect("says so");
    assert!(t.open(&dir, &waiting(5)).expect_err("choosing").contains("a session ahead is choosing its device"));
    drop(first);
    assert_eq!(t.open(&dir, &waiting(5)).expect("its turn")["device"], "a");

    // A boot ahead holds back an open that has to boot, not one that finds a device running.
    let dir = state_dir("wait-boots");
    let mut t = Fake::new(&[("on", "Booted"), ("off", "Shutdown")]);
    t.look_ms = 1_000;
    let boot = queued_ahead(&dir, "boot");
    assert_eq!(t.open(&dir, &waiting(5)).expect("reuses")["device"], "on");
    let err = t.open(&dir, &waiting(5)).expect_err("behind the boot");
    assert!(err.starts_with("host_hold:") && err.contains("queue: 1 ahead of this one (first: pid 4242's boot of X, waiting)"), "{err}");
    drop(boot);
    assert_eq!(t.open(&dir, &waiting(5)).expect("its turn")["device"], "off");
}

/// A device that can't be made ready isn't tried again and again while others are waited for.
#[test]
fn an_open_that_waits_tries_a_failing_device_once() {
    let dir = state_dir("wait-app");
    let mut t = Fake::new(&[("a", "Booted")]);
    t.look_ms = 1_000;
    let mut p = waiting(60);
    p["requirements"]["apps"] = json!(["com.gone"]);
    assert!(t.open(&dir, &p).expect_err("no app").starts_with("app_unavailable:"));
    t.devices.insert("b".into(), "Booted");
    t.apps.insert("b".into(), vec!["com.gone".into()]);
    t.leases.insert("b".into(), "someone".into());
    t.calls.clear();
    t.free_at = Some((t.clock.get() + 4_000, "b".into()));
    assert_eq!(t.open(&dir, &p).expect("the other has it")["device"], "b");
    let tries = t.called("device_lease").iter().filter(|p| p["action"] == "acquire" && p["device"] == "a").count();
    assert_eq!(tries, 1);
}

fn at_state(name: &str) -> Value {
    json!({"requirements": {"platform": "android", "state": name}})
}

#[test]
fn session_open_restores_the_snapshot_its_requirement_names() {
    let dir = state_dir("state-snapshot");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Shutdown")]);
    t.snapshots.insert("b".into(), vec!["signed-in".into()]);
    t.apps.insert("b".into(), vec!["com.example".into()]);
    let mut p = at_state("signed-in");
    p["requirements"]["apps"] = json!(["com.example"]);
    let out = t.open(&dir, &p).expect("opens");
    assert_eq!(out["device"], "b", "the booted one doesn't have it");
    assert_eq!(out["receipt"]["acquisition"]["baseline"], json!({"name": "signed-in", "kind": "snapshot"}));
    assert!(out["receipt"]["acquisition"]["restore_ms"].is_u64());
    let restore = t.called("device_snapshot").into_iter().find(|p| p["action"] == "restore").expect("restored");
    assert_eq!((&restore["device"], &restore["name"], &restore["owner"]), (&json!("b"), &json!("signed-in"), &out["owner"]));
    // Held, it is waited for or refused as any other device; a state nobody has never comes.
    assert!(t.open(&dir, &p).expect_err("held").starts_with("device_cap:"));
    let err = t.open(&dir, &at_state("nope")).expect_err("no such state");
    assert!(err.starts_with("state_unavailable: no matching device has a snapshot `nope`"), "{err}");
    assert!(!sim_core::error_detail::classify(&err).retryable);
    assert!(t.open(&dir, &at_state(" ")).expect_err("blank").starts_with("invalid_requirement:"));
}

#[test]
fn a_state_that_was_not_restored_fails_the_open_and_gives_the_device_back() {
    for answer in [json!({"clean": false, "failed": [{"step": "app"}]}), json!({"clean": true, "missing": ["com.gone"]}), Value::Null] {
        let dir = state_dir("state-unclean");
        let mut t = Fake::new(&[("a", "Shutdown")]);
        t.snapshots.insert("a".into(), vec!["s".into()]);
        t.restore_answer = answer.clone();
        let err = t.open(&dir, &at_state("s")).expect_err("not restored");
        assert!(err.starts_with("state_unavailable: a: device_snapshot couldn't put all of `s` back"), "{answer}: {err}");
        assert!(t.leases.is_empty() && t.devices["a"] == "Shutdown", "{answer}: off again, and free");
        assert!(Store::new(&dir).read().expect("store").is_empty());
    }
}

#[test]
fn a_session_held_to_some_devices_takes_or_makes_no_other() {
    let dir = state_dir("within");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Shutdown")]);
    let within = |devices: Value, create: bool| {
        let mut p = want();
        p[crate::WITHIN] = json!({"devices": devices, "create": create});
        p
    };
    let err = t.open(&dir, &within(json!([]), false)).expect_err("none is its own");
    assert!(err.starts_with("unsupported_hardware:") && err.contains("may not make one"), "{err}");
    assert!(t.leases.is_empty() && t.called("create").is_empty() && t.called("boot").is_empty());
    assert_eq!(t.open(&dir, &within(json!(["b"]), false)).expect("b")["device"], "b", "though `a` runs");
    let err = t.open(&dir, &within(json!(["b"]), false)).expect_err("held");
    assert!(err.starts_with("device_cap:"), "{err}");
    let made = t.open(&dir, &within(json!([]), true)).expect("a new one");
    assert_eq!((&made["created"], t.called("create").len()), (&json!(true), 1));
    assert!(!t.leases.contains_key("a"));
    // A golden that isn't in the list is none.
    let mut t = Fake::new(&[("GOLD", "Shutdown")]);
    t.platform = "ios";
    t.goldens = json!([{"udid": "GOLD", "name": "golden-17", "valid": true, "profile": null}]);
    let mut p = json!({"requirements": {"platform": "ios", "state": "golden-17"}});
    p[crate::WITHIN] = json!({"devices": [], "create": true});
    assert!(t.open(&state_dir("within-golden"), &p).expect_err("another's").starts_with("state_unavailable:"));
    assert!(t.called("clone").is_empty());
}

#[test]
fn a_golden_is_cloned_once_and_reset_after() {
    let dir = state_dir("state-golden");
    let mut t = Fake::new(&[("GOLD", "Shutdown"), ("other", "Booted")]);
    t.platform = "ios";
    t.goldens = json!([{"udid": "GOLD", "name": "golden-17", "valid": true, "profile": null}]);
    let p = json!({"requirements": {"platform": "ios", "state": "golden-17"}});
    let first = t.open(&dir, &p).expect("opens");
    assert_eq!((&t.called("clone")[0]["device"], &first["created"]), (&json!("GOLD"), &json!(true)));
    let baseline = json!({"name": "golden-17", "kind": "golden", "golden": "GOLD"});
    assert_eq!(first["receipt"]["acquisition"]["baseline"], baseline);
    assert_eq!(t.called("reset")[0]["action"], "capture", "the clone's own baseline is the golden's state");
    let now = t.clock.get();
    close(&mut t, &dir, &json!({"session": first["session"]}), now).expect("closes");
    t.calls.clear();
    let second = t.open(&dir, &p).expect("opens again");
    assert_eq!((&second["device"], &second["receipt"]["acquisition"]["baseline"]), (&first["device"], &baseline));
    assert_eq!((t.called("clone").len(), &t.called("reset")[0]["action"]), (0, &json!("apply")));
    // The golden itself is never handed out, whatever the requirement.
    let plain = json!({"requirements": {"platform": "ios"}});
    assert_eq!(t.open(&dir, &plain).expect("the other")["device"], "other");
    assert!(t.open(&dir, &create_never(plain)).expect_err("nothing left but the golden").starts_with("device_cap:"));
    t.goldens = json!([{"udid": "GOLD", "name": "golden-17", "valid": false, "stale_reason": "its runtime changed"}]);
    let err = t.open(&dir, &p).expect_err("stale");
    assert!(err.starts_with("state_unavailable: the golden `golden-17` is stale (its runtime changed)"), "{err}");
}

/// What a session's `manifest.json` says.
fn manifest_of(art: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(art.join("manifest.json")).expect("manifest")).expect("json")
}

#[test]
fn a_session_captures_crashes_logs_and_a_recording_from_open_to_close() {
    for platform in ["android", "ios"] {
        let dir = state_dir(&format!("capture-{platform}"));
        let art = dir.join("out");
        let mut t = Fake::new(&[("a", "Booted")]);
        t.platform = platform;
        let p = json!({"requirements": {"platform": platform}, "artifacts": {"dir": art, "capture": ["crashes", "logs", "recording"]}});
        let opened = t.open(&dir, &p).expect("opens");
        assert!(opened["artifacts"].get("warnings").is_none(), "{opened}");
        t.log = vec!["one", "two", "three"];
        t.failures = json!([{"at": "12-26 10:00:00", "kind": "crash", "tag": "data_app_crash", "process": "com.example", "pid": 7,
            "package": "com.example", "summary": "boom", "report": "boom\nat a.b"}]);
        t.calls.clear();
        let now = t.clock.get();
        let out = close(&mut t, &dir, &json!({"session": opened["session"]}), now).expect("closes");
        assert_eq!((&out["artifacts"]["files"], &out["artifacts"]["incidents"]), (&json!(3), &json!(1)), "{out}");
        let manifest = manifest_of(&art);
        assert_eq!(manifest["incidents"][0]["summary"], "boom");
        assert_eq!(manifest["incidents"][0]["file"], "crashes/001-crash-com.example.txt");
        assert!(manifest["incidents"][0].get("report").is_none(), "the text is in the file");
        assert_eq!(std::fs::read_to_string(art.join("crashes/001-crash-com.example.txt")).expect("report"), "boom\nat a.b");
        assert_eq!(std::fs::read_to_string(art.join("logs/device.log")).expect("log"), "one\ntwo\nthree\n");
        assert!(art.join("recordings/rec-1.mp4").is_file());
        let calls = t.methods();
        let at = |m: &str| calls.iter().position(|c| *c == m).expect(m);
        assert!(at("failures_watch") < at("reset") && at("record_stop") < at("reset"), "{calls:?}");
        let wait = &t.called("failures_watch")[0]["wait_ms"];
        assert_eq!(wait, if platform == "ios" { 25_000 } else { 0 });
    }
}

#[test]
fn a_session_whose_device_is_gone_leaves_a_manifest_that_says_so() {
    let dir = state_dir("capture-lost");
    let art = dir.join("out");
    let mut t = Fake::new(&[("a", "Booted")]);
    let p = json!({"requirements": {"platform": "android"}, "artifacts": {"dir": art, "capture": ["crashes"]}});
    t.open(&dir, &p).expect("opens");
    t.devices.clear();
    let now = t.clock.get();
    list(&mut t, &dir, &json!({}), now).expect("lists");
    let manifest = manifest_of(&art);
    assert_eq!(manifest["incidents"], json!([{"kind": "device_lost", "at_ms": now}]));
    assert!(manifest["warnings"][0].as_str().is_some_and(|w| w.contains("the device is gone")));
}

#[test]
fn a_sessions_calls_find_its_artifact_directory_while_it_is_open() {
    let dir = state_dir("artifact-dir");
    let art = dir.join("out");
    let mut t = Fake::new(&[("a", "Booted")]);
    let mut p = want();
    p["artifacts"] = json!({"dir": art});
    let opened = t.open(&dir, &p).expect("opens");
    let session = opened["session"].as_str().expect("session").to_owned();
    assert_eq!(saved::dir_in(&dir, &session), Some(art.to_path_buf()));
    assert_eq!(saved::dir_in(&dir, "other"), None);
    let now = t.clock.get();
    close(&mut t, &dir, &json!({"session": session}), now).expect("closes");
    assert_eq!(saved::dir_in(&dir, &session), None);
}

/// The pool `p` with the candidate `b`, up and idle.
fn pool_of_b(t: &mut Fake, dir: &Path) {
    crate::pool_runner::set(dir, "p", &json!({"platform": "android", "warm_min": 1, "candidates": ["b"], "quarantine_after": 1}))
        .expect("set");
    crate::pool_runner::run(t, dir, Some("p"), 0).expect("run");
}

fn member_b(t: &mut Fake, dir: &Path) -> Value {
    crate::pool_runner::pools(t, dir, Some("p"), 5).expect("pools")["pools"][0]["members"][0].clone()
}

#[test]
fn a_session_takes_a_pools_idle_device_first_and_gives_it_back() {
    let dir = state_dir("pooled");
    let mut t = Fake::new(&[("a", "Booted"), ("b", "Shutdown")]);
    pool_of_b(&mut t, &dir);
    assert_eq!(member_b(&mut t, &dir)["state"], "idle");
    let opened = open(&mut t, &dir, &want(), 1_000).expect("opens");
    assert_eq!(opened["device"], "b", "before `a`, which runs too");
    assert_eq!((&member_b(&mut t, &dir)["state"], &member_b(&mut t, &dir)["uses"]), (&json!("assigned"), &json!(1)));
    let out = close(&mut t, &dir, &json!({"session": opened["session"]}), 9_000).expect("closes");
    assert_eq!((&out["clean"], &out["released"], &out["pool_error"]), (&json!(true), &json!(true), &Value::Null));
    assert_eq!((&member_b(&mut t, &dir)["state"], &member_b(&mut t, &dir)["idle_since_s"]), (&json!("idle"), &json!(9)));
}

#[test]
fn a_pool_device_that_fails_an_open_is_quarantined_and_left_alone() {
    let dir = state_dir("pool-fault");
    let mut t = Fake::new(&[("b", "Shutdown")]);
    pool_of_b(&mut t, &dir);
    // It stopped since the last pass, and doesn't boot again.
    t.devices.insert("b".into(), "Shutdown");
    t.boot_fails.insert("b".into());
    open(&mut t, &dir, &want(), 1_000).expect_err("the only device fails");
    assert_eq!(member_b(&mut t, &dir)["state"], "quarantined");
    assert!(t.leases.is_empty());
    t.boot_fails.clear();
    let opened = open(&mut t, &dir, &want(), 2_000).expect("a new device");
    assert_ne!(opened["device"], "b", "a quarantined device serves no session");
}
