//! Opens, boots and a pool's pass for the farm's last place (#5922), through the real `boot` and
//! `farm_status`: only the backends' boots are fakes.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::methods::tests::{android_session_at, fake_adb, fake_host};
use crate::methods::{FakeBoots, Session, TEST_ADMISSION_POLL};

const IMAGE: &str = "system-images;android-36;google_apis;arm64-v8a";
/// Longer than any step of a test takes.
const LONG: Duration = Duration::from_secs(30);

/// How a device's boot goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Goes {
    /// It runs at once.
    Up,
    /// It runs once the test lets it.
    Held,
    Fails,
}

#[derive(Default)]
struct Boots {
    /// How the boots of the devices named go; any other's is `rest`.
    of: BTreeMap<String, Goes>,
    rest: Option<Goes>,
    begun: Vec<String>,
    /// The devices a canceled boot shut down.
    stopped: Vec<String>,
    booting: usize,
    /// A shutdown waits until the test lets it go on.
    stops_held: bool,
    /// The most devices that ran or booted at once.
    most: usize,
}

/// One host: its AVDs, its state directory, the devices that run and the leases.
struct Host {
    state: sim_core::scratch::Scratch,
    root: sim_core::scratch::Scratch,
    boots: Arc<FakeBoots>,
    how: Arc<(Mutex<Boots>, Condvar)>,
    leases: Arc<Mutex<BTreeMap<String, String>>>,
}

fn phone(id: &str) -> Value {
    json!({"id": id, "name": id, "platform": "android", "form_factor": "phone"})
}

impl Host {
    /// `running` run and `off` are off, every one held by someone, under `limits`.
    fn new(tag: &str, running: &[&str], off: &[&str], limits: &Value) -> Host {
        let root = sim_core::scratch::Scratch::short(&format!("sim-api-places-{tag}"));
        fake_adb(&root);
        let state = state_dir(&format!("places-{tag}"));
        let table: &'static _ = Box::leak(Box::new(sim_core::device_lease_store::Store::new(state.join("leases"))));
        let how: Arc<(Mutex<Boots>, Condvar)> = Arc::default();
        let boots = Arc::new_cyclic(|this: &std::sync::Weak<FakeBoots>| {
            let (this, how) = (this.clone(), how.clone());
            let (stopped, ended) = (this.clone(), how.clone());
            FakeBoots {
                running: Mutex::new(running.iter().map(|id| phone(id)).collect()),
                boot: Box::new(move |id| {
                    let run = this.upgrade().expect("the host").running().len();
                    let mut b = how.0.lock().expect("boots");
                    b.begun.push(id.to_owned());
                    b.booting += 1;
                    b.most = b.most.max(run + b.booting);
                    how.1.notify_all();
                    let goes = |b: &Boots| b.of.get(id).copied().or(b.rest).unwrap_or(Goes::Up);
                    let (mut b, late) = how.1.wait_timeout_while(b, LONG, |b| goes(b) == Goes::Held).expect("boots");
                    b.booting -= 1;
                    assert!(!late.timed_out(), "{id} was never let go");
                    if goes(&b) == Goes::Fails { Err("the emulator exited".into()) } else { Ok(()) }
                }),
                stop: Box::new(move |id| {
                    let b = ended.0.lock().expect("boots");
                    let (b, late) = ended.1.wait_timeout_while(b, LONG, |b| b.stops_held).expect("boots");
                    assert!(!late.timed_out(), "{id} was never let go");
                    drop(b);
                    stopped.upgrade().expect("the host").running.lock().expect("running").retain(|r| r["id"] != id);
                    let mut b = ended.0.lock().expect("boots");
                    // One still booting ends.
                    if b.of.get(id).copied().or(b.rest) == Some(Goes::Held) {
                        b.of.insert(id.to_owned(), Goes::Fails);
                    }
                    b.stopped.push(id.to_owned());
                    ended.1.notify_all();
                    Ok(())
                }),
                leases: table,
            }
        });
        let leases = running.iter().chain(off).map(|id| ((*id).to_owned(), "someone".to_owned())).collect();
        let host = Host { state, root, boots, how, leases: Arc::new(Mutex::new(leases)) };
        let mut s = host.session();
        for id in off {
            crate::methods::call(&mut s, "create", &json!({"platform": "android", "name": id, "system_image": IMAGE, "cores": 4}))
                .expect("an AVD");
        }
        host.limit(limits);
        host
    }

    /// A caller of its own, as another process is, whose thread uses this host's lease table.
    fn session(&self) -> Session {
        crate::lease::use_table_in_test(Some(self.boots.leases));
        let mut s = android_session_at(&self.root);
        s.fake_host = Some(fake_host(512, None));
        s.fake_farm_dir = Some(self.state.join("farm"));
        s.fake_state_dir = Some(self.state.to_path_buf());
        s.fake_boots = Some(self.boots.clone());
        s
    }

    fn table(&self) -> Table<'_> {
        Table { host: self, s: self.session(), booted: Vec::new(), undone: Vec::new() }
    }

    fn limit(&self, limits: &Value) {
        crate::methods::call(&mut self.session(), "farm_ceiling", limits).expect("limits");
    }

    fn call(&self, method: &str, p: Value) -> Result<Value, String> {
        crate::methods::call(&mut self.session(), method, &p)
    }

    /// `boot` of `id`, refused where it isn't admitted.
    fn boot(&self, id: &str) -> Result<Value, String> {
        self.call("boot", json!({"device": id, "admission": "refuse"}))
    }

    fn open(&self) -> Result<Value, String> {
        self.open_as(&want())
    }

    fn open_as(&self, p: &Value) -> Result<Value, String> {
        let start = Instant::now();
        let _call = crate::undo::in_call();
        open_clocked(&mut self.table(), &self.state, &mut FakeProviders(None), p, &|| 1_000 + start.elapsed().as_millis() as u64)
    }

    fn pass(&self) -> Value {
        crate::pool_runner::run(&mut self.table(), &self.state, Some("p"), 0).expect("a pass")["passes"][0].clone()
    }

    fn running(&self) -> usize {
        self.boots.running().len()
    }

    fn stop(&self, id: &str) {
        self.boots.running.lock().expect("running").retain(|r| r["id"] != id);
    }

    /// The boots of `id` (every one not named, when `None`) go like this from now on.
    fn set(&self, id: Option<&str>, goes: Goes) {
        let mut b = self.how.0.lock().expect("boots");
        if let Some(id) = id {
            b.of.insert(id.to_owned(), goes);
        } else {
            b.rest = Some(goes);
        }
        self.how.1.notify_all();
    }

    /// Waits until `n` boots have begun.
    fn begun(&self, n: usize) {
        let b = self.how.0.lock().expect("boots");
        let (b, late) = self.how.1.wait_timeout_while(b, LONG, |b| b.begun.len() < n).expect("boots");
        assert!(!late.timed_out(), "{:?} began", b.begun);
    }

    /// The devices of the places taken now, one list for each.
    fn places(&self) -> Vec<Vec<String>> {
        crate::places::book(&self.state).queue().expect("the book").into_iter().map(|q| q.devices).collect()
    }
}

/// The method table one caller sees: the real one, but for what needs a device.
struct Table<'a> {
    host: &'a Host,
    s: Session,
    /// What each `boot` answered.
    booted: Vec<Value>,
    /// The `shutdown`s and `delete`s that ran: a call canceled by then stops them, as the table does.
    undone: Vec<String>,
}

impl Methods for Table<'_> {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let id = params["device"].as_str().unwrap_or_default().to_owned();
        let row = |id: &str, on: bool| {
            json!({"udid": id, "name": id, "state": if on { "Booted" } else { "Shutdown" }, "platform": "android",
            "form_factor": "phone", "sub_platform": "android", "device_type_id": "pixel_8", "available": true,
            "runtime_id": "system-images;android-35;google_apis;arm64-v8a"})
        };
        match method {
            "farm_status" | "boot_many" => {
                let mut p = params.clone();
                p.as_object_mut().expect("parameters").remove("owner");
                crate::methods::call(&mut self.s, method, &p)
            }
            "boot" => {
                let booted = crate::methods::call(&mut self.s, "boot", &json!({"device": id}))?;
                self.booted.push(booted.clone());
                Ok(booted)
            }
            "create" => {
                let name = params["name"].as_str().expect("name");
                crate::methods::call(&mut self.s, "create", &json!({"platform": "android", "name": name, "system_image": IMAGE}))?;
                self.host.leases.lock().expect("leases").entry(name.to_owned()).or_default().clear();
                Ok(row(name, false))
            }
            "devices" => {
                let on: Vec<String> = self.host.boots.running().iter().filter_map(|r| r["id"].as_str().map(str::to_owned)).collect();
                let leases = self.host.leases.lock().expect("leases");
                let ids: BTreeSet<&String> = on.iter().chain(leases.keys()).collect();
                Ok(ids.into_iter().map(|id| row(id, on.contains(id))).collect())
            }
            "runtimes" | "device_types" => Fake::new(&[]).call(method, params),
            "golden_list" | "apps" => Ok(json!([])),
            "reset" => Ok(json!({"clean": true})),
            "shutdown" | "delete" => {
                if crate::progress::call_canceled() {
                    return Err(format!("`{method}` was canceled; nothing was done"));
                }
                self.undone.push(method.to_owned());
                self.host.stop(&id);
                if method == "delete" {
                    self.host.leases.lock().expect("leases").remove(&id);
                }
                Ok(Value::Null)
            }
            "device_lease" => {
                let owner = params["owner"].as_str().unwrap_or_default().to_owned();
                let mut leases = self.host.leases.lock().expect("leases");
                // An empty owner: a device nobody holds.
                let holder = leases.get(&id).cloned().filter(|o| !o.is_empty());
                // The undos are in the real table, which refuses for them.
                let undoing = crate::lease::undoing(&id);
                match params["action"].as_str() {
                    Some("status") if undoing.is_some() => Ok(json!({"held": true, "holder": {"owner": "simee-undo-1"}})),
                    Some("status") => Ok(json!({"held": holder.is_some(), "holder": holder.map(|o| json!({"owner": o}))})),
                    Some("release") => {
                        // One that was deleted isn't listed again.
                        leases.entry(id).and_modify(String::clear);
                        Ok(json!({"released": true}))
                    }
                    _ if undoing.is_some() => Err(undoing.expect("just seen")),
                    _ if holder.is_some_and(|h| h != owner) => Err("device_owned_by_other".into()),
                    _ => {
                        leases.insert(id, owner);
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

/// Every limit that leaves room for one more device beside a running phone.
fn one_more() -> Vec<Value> {
    vec![
        json!({"ceiling": 2}),
        json!({"android": 2}),
        json!({"by_form_factor": {"phone": 2}}),
        json!({"android_vcpus": 8}),
        json!({"android_boots": 1}),
    ]
}

#[test]
fn an_open_is_held_while_a_boot_takes_the_last_place() {
    for (i, limits) in one_more().iter().enumerate() {
        let host = Host::new(&format!("boot-first-{i}"), &["a"], &["x"], limits);
        host.set(None, Goes::Held);
        std::thread::scope(|scope| {
            let boot = scope.spawn(|| host.boot("x"));
            host.begun(1);
            let refused = host.open().expect_err("no place");
            host.set(None, Goes::Up);
            assert!(refused.starts_with("device_cap: every matching device is held"), "{limits}: {refused}");
            assert!(refused.contains("no other is made: the host verdict is Hold"), "{limits}: {refused}");
            boot.join().expect("no panic").expect("boots");
        });
        assert_eq!((host.running(), host.places().len()), (2, 0), "{limits}");
    }
}

#[test]
fn a_boot_is_held_while_an_open_takes_the_last_place() {
    for (i, limits) in one_more().iter().enumerate() {
        let host = Host::new(&format!("open-first-{i}"), &["a"], &["x"], limits);
        host.set(None, Goes::Held);
        std::thread::scope(|scope| {
            let open = scope.spawn(|| host.open());
            host.begun(1);
            let answers = [
                host.boot("x"),
                host.call("boot_many", json!({"devices": ["x"], "admission": "refuse"})),
                host.call("boot", json!({"device": "x", "admission": "wait", "admission_timeout_s": 0})),
            ];
            let waited = host.call("boot_many", json!({"devices": ["x"], "admission": "wait", "admission_timeout_s": 0}));
            let check = host.call("admission_check", json!({"platform": "android", "count": 1})).expect("a verdict");
            host.set(None, Goes::Up);
            for answer in &answers {
                assert!(answer.as_ref().is_err_and(|e| e.contains("hold: c")), "{limits}: {answer:?}");
            }
            let waited = waited.expect("paced");
            assert!(waited["devices"][0]["error"].as_str().is_some_and(|e| e.starts_with("not started: ")), "{limits}: {waited}");
            assert_eq!(check["verdict"], "hold", "{limits}: {check}");
            assert_eq!(open.join().expect("no panic").expect("opens")["created"], true);
        });
        assert_eq!((host.running(), host.places().len()), (2, 0), "{limits}");
    }
}

/// `ignore` boots past the limit, and the callers after it see its device.
#[test]
fn a_boot_that_ignores_admission_boots_and_counts() {
    let host = Host::new("ignore", &["a"], &["x", "y"], &json!({"ceiling": 2}));
    host.set(None, Goes::Held);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| host.call("boot", json!({"device": "x"})));
        host.begun(1);
        let refused = host.open();
        let second = scope.spawn(|| host.call("boot_many", json!({"devices": ["y"]})));
        host.begun(2);
        host.set(None, Goes::Up);
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(first.join().expect("no panic").expect("boots")["admission"]["verdict"], "admit");
        let second = second.join().expect("no panic").expect("boots");
        assert_eq!((&second["admission"]["verdict"], &second["failed"]), (&json!("hold"), &json!(0)), "{second}");
        assert!(second["admission"]["reasons"][0].as_str().is_some_and(|r| r.contains("; 1 counted don't run yet")), "{second}");
    });
    assert_eq!(host.running(), 3);
}

/// Two callers at the same moment: whichever comes first, one device starts and the other caller is held.
#[test]
fn of_two_callers_at_once_one_gets_the_last_place() {
    type Caller = fn(&Host) -> Result<Value, String>;
    let open: Caller = |h| h.open();
    let x: Caller = |h| h.boot("x");
    let y: Caller = |h| h.call("boot_many", json!({"devices": ["y"], "admission": "refuse"}));
    for (tag, pair) in [("open-boot", [open, x]), ("open-many", [open, y]), ("boots", [x, y])] {
        for round in 0..3 {
            let host = Host::new(&format!("at-once-{tag}-{round}"), &["a"], &["x", "y"], &json!({"ceiling": 2}));
            let start = std::sync::Barrier::new(2);
            let answers: Vec<_> = std::thread::scope(|scope| {
                let (host, start) = (&host, &start);
                let callers = pair.map(|caller| {
                    scope.spawn(move || {
                        start.wait();
                        caller(host)
                    })
                });
                callers.into_iter().map(|c| c.join().expect("no panic")).collect()
            });
            let most = host.how.0.lock().expect("boots").most;
            assert_eq!((answers.iter().filter(|a| a.is_ok()).count(), host.running(), most), (1, 2, 2), "{tag}: {answers:?}");
        }
    }
}

#[test]
fn a_pools_pass_and_an_open_share_the_last_place() {
    let pool = |host: &Host| {
        host.leases.lock().expect("leases").insert("x".into(), "pool:p".into());
        crate::pool_runner::set(&host.state, "p", &json!({"platform": "android", "warm_min": 1, "max": 1, "candidates": ["x"]}))
            .expect("a pool");
    };
    // The open is first: the pass boots nothing, and does once the place is free.
    let host = Host::new("pool-second", &["a"], &["x"], &json!({"ceiling": 2}));
    pool(&host);
    host.set(None, Goes::Held);
    let opened = std::thread::scope(|scope| {
        let open = scope.spawn(|| host.open());
        host.begun(1);
        let pass = host.pass();
        host.set(None, Goes::Up);
        assert_eq!(pass["booted"], json!([]), "{pass}");
        assert!(pass["errors"].to_string().contains("boot_many: device_cap: admission hold: ceiling: "), "{pass}");
        open.join().expect("no panic").expect("opens")
    });
    assert_eq!(host.running(), 2);
    host.stop(opened["device"].as_str().expect("a device"));
    assert_eq!(host.pass()["booted"], json!(["x"]));
    // The pass is first.
    let host = Host::new("pool-first", &["a"], &["x"], &json!({"ceiling": 2}));
    pool(&host);
    host.set(None, Goes::Held);
    std::thread::scope(|scope| {
        let pass = scope.spawn(|| host.pass());
        host.begun(1);
        let refused = host.open();
        host.set(None, Goes::Up);
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(pass.join().expect("no panic")["booted"], json!(["x"]));
    });
    assert_eq!(host.running(), 2);
}

/// The session holds a place for the device it boots: neither it nor its boot is in the boot's way.
#[test]
fn a_session_boots_its_own_device_in_the_last_place() {
    for (tag, limits) in [("ceiling", json!({"ceiling": 1})), ("boots", json!({"android_boots": 1})), ("cap", json!({"android": 1}))] {
        // One that is off and free, then one it makes.
        for off in [&["x"][..], &[]] {
            let host = Host::new(&format!("own-{tag}-{}", off.len()), &[], off, &limits);
            host.leases.lock().expect("leases").values_mut().for_each(String::clear);
            let mut t = host.table();
            let out = open_clocked(&mut t, &host.state, &mut FakeProviders(None), &want(), &|| 1_000).expect("opens");
            assert_eq!(out["created"] == true, off.is_empty(), "{out}");
            assert_eq!((t.booted.len(), &t.booted[0]["admission"]["verdict"]), (1, &json!("admit")), "{tag}: {:?}", t.booted);
            assert_eq!((host.running(), host.places().len()), (1, 0));
        }
    }
}

/// An open canceled while the device it makes boots (#6042): the device, its lease and its places go.
#[test]
fn a_canceled_open_undoes_the_boot_it_waits_for() {
    // One it makes, then one that is off and free.
    for off in [&[][..], &["x"]] {
        let host = Host::new(&format!("canceled-{}", off.len()), &[], off, &json!({"ceiling": 1}));
        host.leases.lock().expect("leases").values_mut().for_each(String::clear);
        host.set(None, Goes::Held);
        let how = host.how.clone();
        let hooks =
            crate::CallHooks { canceled: Box::new(move || !how.0.lock().expect("boots").begun.is_empty()), progress: Box::new(|_| {}) };
        let mut t = host.table();
        let refused = crate::with_call_hooks(hooks, || open_clocked(&mut t, &host.state, &mut FakeProviders(None), &want(), &|| 1_000))
            .expect_err("canceled");
        assert!(refused.contains("canceled"), "{refused}");
        assert_eq!(t.undone, if off.is_empty() { vec!["shutdown", "delete"] } else { vec![] }, "{refused}");
        assert!(host.leases.lock().expect("leases").values().all(String::is_empty), "its lease went");
        assert_eq!((host.running(), host.places().len()), (0, 0), "and its places");
        assert_eq!(host.how.0.lock().expect("boots").booting, 0, "and its boot is over");
        let made = host.how.0.lock().expect("boots").begun.clone();
        for id in made {
            assert_eq!(crate::lease::table_test_acquire(DevicePlatform::Android, &id), Ok(()), "the undo's hold ended with it");
        }
    }
}

/// One canceled as its device has booted, before anyone knows of its session: nothing of it is left.
#[test]
fn an_open_canceled_after_its_boot_gives_the_device_back() {
    let host = Host::new("canceled-late", &[], &[], &json!({"ceiling": 1}));
    // From the moment it runs, and for good.
    let (boots, ran) = (host.boots.clone(), std::cell::Cell::new(false));
    let canceled = move || {
        ran.set(ran.get() || !boots.running().is_empty());
        ran.get()
    };
    let hooks = crate::CallHooks { canceled: Box::new(canceled), progress: Box::new(|_| {}) };
    let mut t = host.table();
    let refused = crate::with_call_hooks(hooks, || open_clocked(&mut t, &host.state, &mut FakeProviders(None), &want(), &|| 1_000))
        .expect_err("canceled");
    assert!(refused.contains("canceled"), "{refused}");
    assert_eq!(t.undone, ["shutdown", "delete"], "{refused}");
    assert_eq!((host.running(), host.places().len()), (0, 0), "{refused}");
    assert!(host.leases.lock().expect("leases").values().all(String::is_empty), "its lease went");
    // Nothing is there for the next one to take.
    assert_eq!(host.open().expect("opens")["created"], true);
}

/// A canceled open gives its device back after the boot has undone itself, without waiting past the call's
/// time, and nobody has the device in between: a pool never hears of a clean device that still goes down.
#[test]
fn a_canceled_open_gives_back_what_its_boot_still_undoes_once_that_is_over() {
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);
    impl Methods for Log {
        fn call(&mut self, method: &str, p: &Value) -> Result<Value, String> {
            assert_eq!(crate::undo::is_on_this_thread("give-slow"), Ok(true), "{method} is the undo's");
            assert_eq!(p["owner"], "session:1", "{method}");
            self.0.lock().expect("log").push(p["action"].as_str().unwrap_or(method).to_owned());
            Ok(Value::Null)
        }
        fn resolve(&mut self, _: &Value) -> Result<(DevicePlatform, String), String> {
            unreachable!("no name to look up")
        }
        fn apart(&mut self) -> Option<sim_api_core::Apart> {
            let log = self.clone();
            Some(Box::new(move || Box::new(log)))
        }
    }
    let android = DevicePlatform::Android;
    crate::undo::TEST_LIMIT.set(Some(Duration::from_millis(200)));
    let hooks = crate::CallHooks { canceled: Box::new(|| true), progress: Box::new(|_| {}) };
    let (go_on, held) = std::sync::mpsc::channel::<()>();
    let (begun, begins) = std::sync::mpsc::channel::<()>();
    let mut log = Log::default();
    let since = Instant::now();
    let left = crate::with_call_hooks(hooks, || {
        let _call = crate::undo::in_call();
        let boot = crate::undo::start(android, "give-slow", move || {
            begun.send(()).expect("the test listens");
            held.recv().expect("let go");
        });
        begins.recv().expect("it runs");
        assert!(boot.map_err(drop).expect("free").wait(crate::undo::until()).is_none());
        let target = Target {
            id: "give-slow",
            platform: android,
            form_factor: None,
            owner: "session:1",
            booted: false,
            created: true,
            ours: true,
            device_type: None,
            api_level: None,
            pools: None,
        };
        prepare::give_back(&mut log, &target, &[], true)
    });
    assert!(since.elapsed() < Duration::from_secs(6), "{:?}", since.elapsed());
    assert_eq!(left, ["give-slow is still being given back, so it may be left running"]);
    let done = || log.0.lock().expect("log").clone();
    assert!(done().is_empty() && crate::undo::refuse(android, "give-slow").is_err());
    go_on.send(()).expect("it waits");
    while crate::undo::refuse(android, "give-slow").is_err() {
        assert!(since.elapsed() < LONG, "never given up");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(done(), ["shutdown", "delete", "release"]);
}

/// A device being undone isn't booted by a `boot_many` or a `boot`, whoever asks.
#[test]
fn no_boot_starts_a_device_that_is_being_undone() {
    let host = Host::new("undone", &[], &["undone-x", "undone-y"], &json!({"ceiling": 3}));
    let undo = crate::undo::hold(DevicePlatform::Android, "undone-x").map_err(drop).expect("free");
    let many = host.call("boot_many", json!({"devices": ["undone-x", "undone-y"], "concurrency": 1})).expect("a partial result");
    let said = many["devices"][0]["error"].as_str().unwrap_or_default();
    assert!(
        said.contains("device_undoing: undone-x is being shut down after a canceled call") && said.ends_with("try again in a few seconds"),
        "{many}"
    );
    assert_eq!((&many["failed"], host.how.0.lock().expect("boots").begun.clone()), (&json!(1), vec!["undone-y".to_owned()]));
    assert!(host.boot("undone-x").is_err_and(|e| e.contains("being shut down after a canceled call")));
    drop(undo);
    host.boot("undone-x").expect("boots");
}

/// A canceled `session_open` asked again with its `request_id` while its undo still has the device (#6214)
/// hears that and when to ask again, not that somebody owns it; asked once the undo is over, it opens.
#[test]
fn a_replay_during_the_undo_is_told_to_come_back_and_then_opens() {
    use sim_core::error_detail::classify;
    const ID: &str = "undoing-x";
    let android = DevicePlatform::Android;
    let host = Host::new("undoing", &[], &[ID], &json!({"ceiling": 3}));
    host.leases.lock().expect("leases").values_mut().for_each(String::clear);
    host.set(None, Goes::Held);
    host.how.0.lock().expect("boots").stops_held = true;
    let mut p = want();
    p["request_id"] = json!("3f2b8c1e-7a4d-4e9b-9c61-5d0a8e7f2b35");
    p["create"] = json!("never");
    // It answers while the shutdown it began is held.
    crate::undo::TEST_LIMIT.set(Some(Duration::from_millis(50)));
    let how = host.how.clone();
    let hooks = crate::CallHooks { canceled: Box::new(move || !how.0.lock().expect("boots").begun.is_empty()), progress: Box::new(|_| {}) };
    let canceled = crate::with_call_hooks(hooks, || host.open_as(&p)).expect_err("canceled");
    assert!(canceled.contains("canceled"), "{canceled}");

    for _ in 0..2 {
        let refused = host.open_as(&p).expect_err("its undo has the device");
        let detail = json!({"code": "device_undoing", "class": "device", "retryable": true, "retry_after_ms": 2000, "same_device": true});
        assert_eq!(classify(&refused).to_json(None), detail, "{refused}");
        assert!(refused.contains("being shut down after a canceled call"), "{refused}");
        // By which the JUnit runners released before the code wait.
        assert!(refused.ends_with("; try again in a few seconds (retryable, retry_after_ms 2000)"), "{refused}");
    }
    let resolve = || super::super::resolve::resolve(&mut host.table(), &host.state, &p, false).expect("resolves");
    let said = resolve()["refusal"].clone();
    assert_eq!((&said["code"], &said["retry_after_ms"]), (&json!("device_undoing"), &json!(2000)), "{said}");

    host.how.0.lock().expect("boots").stops_held = false;
    host.how.1.notify_all();
    // A step after the undo's own: once it has run, the device is free.
    let after = crate::undo::start(android, ID, || ()).map_err(drop).expect("the undo's");
    assert_eq!(after.wait(Instant::now() + LONG), Some(()));
    assert_eq!(resolve()["device"], ID);
    host.set(Some(ID), Goes::Up);
    let opened = host.open_as(&p).expect("opens");
    assert_eq!((&opened["device"], opened.get("replayed")), (&json!(ID), None), "{opened}");
}

/// Sends `method` on a connection, hangs up once `when` returns, and returns what the call answered nobody.
fn hang_up(
    host: &Host,
    method: &str,
    p: &Value,
    when: impl FnOnce(),
    call: impl Fn(&Host, &str, &Value) -> Result<Value, String> + Sync,
) -> Result<Value, String> {
    use std::io::Write as _;
    let (mut client, server) = std::os::unix::net::UnixStream::pair().expect("a pair");
    let answer = Mutex::new(None);
    std::thread::scope(|scope| {
        let served = scope.spawn(|| {
            crate::serve_waiting(server, |method, p| {
                let r = call(host, method, p);
                *answer.lock().expect("answer") = Some(r.clone());
                r
            });
        });
        writeln!(client, "{}", json!({"id": 1, "method": method, "params": p})).expect("sends");
        when();
        assert!(answer.lock().expect("answer").is_none(), "it still runs");
        drop(client);
        served.join().expect("no panic");
    });
    answer.into_inner().expect("answer").expect("answered")
}

/// A client that hangs up on `boot`, `boot_many` or `session_open` leaves nothing of it on (#6042).
#[test]
fn a_client_that_hangs_up_on_a_boot_leaves_no_device_on() {
    let real = |host: &Host, method: &str, p: &Value| host.call(method, p.clone());
    let stopped = |host: &Host| host.how.0.lock().expect("boots").stopped.clone();
    let host = Host::new("hang-boot", &[], &["hang-x"], &json!({"ceiling": 3}));
    host.set(None, Goes::Held);
    let e = hang_up(&host, "boot", &json!({"device": "hang-x"}), || host.begun(1), real).expect_err("canceled");
    assert!(e.contains("canceled") && e.ends_with("this call had started it, so it was shut down"), "{e}");
    assert_eq!((host.running(), stopped(&host), host.places().len()), (0, vec!["hang-x".to_owned()], 0));

    // One parked by then is unparked first.
    let host = Host::new("hang-parked", &[], &["hang-w"], &json!({"ceiling": 3}));
    host.set(None, Goes::Held);
    let parked = || {
        host.begun(1);
        crate::android_park::record_in_test("hang-w");
    };
    hang_up(&host, "boot", &json!({"device": "hang-w"}), parked, real).expect_err("canceled");
    let left = crate::android_park::Records::default_records().expect("records").read("hang-w");
    assert_eq!((left.map(|r| r.is_some()), stopped(&host)), (Ok(false), vec!["hang-w".to_owned()]));

    // One is up by then, the other boots.
    let host = Host::new("hang-many", &[], &["hang-y", "hang-z"], &json!({"ceiling": 3}));
    host.set(Some("hang-z"), Goes::Held);
    let up = || {
        host.begun(2);
        let deadline = Instant::now() + LONG;
        while host.running() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let p = json!({"devices": ["hang-y", "hang-z"], "concurrency": 2});
    let r = hang_up(&host, "boot_many", &p, up, real).expect("a partial result");
    let mut off = stopped(&host);
    off.sort();
    assert_eq!((host.running(), off, host.places().len()), (0, vec!["hang-y".to_owned(), "hang-z".to_owned()], 0), "{r}");
    assert_eq!((&r["failed"], &r["canceled"]), (&json!(2), &json!(true)), "{r}");

    let host = Host::new("hang-open", &[], &[], &json!({"ceiling": 1}));
    host.set(None, Goes::Held);
    let e = hang_up(&host, "session_open", &want(), || host.begun(1), |host, _, p| host.open_as(p)).expect_err("canceled");
    assert!(e.contains("canceled"), "{e}");
    assert_eq!((host.running(), host.places().len()), (0, 0), "{e}");
    assert!(host.leases.lock().expect("leases").values().all(String::is_empty), "its lease went");
}

/// A cap on boots at once counts a boot once, though its place and its count both name it.
#[test]
fn a_boot_in_progress_takes_one_of_the_boots_at_once() {
    let host = Host::new("boots-room", &["a"], &["x", "y"], &json!({"android_boots": 2}));
    host.set(None, Goes::Held);
    std::thread::scope(|scope| {
        let boot = scope.spawn(|| host.boot("x"));
        host.begun(1);
        let open = scope.spawn(|| host.open());
        host.begun(2);
        let third = host.boot("y");
        host.set(None, Goes::Up);
        assert!(third.as_ref().is_err_and(|e| e.contains("cap android_boots: 2 Android boots are in progress")), "{third:?}");
        boot.join().expect("no panic").expect("boots");
        open.join().expect("no panic").expect("opens");
    });
    assert_eq!(host.running(), 3);
}

#[test]
fn a_failed_boot_gives_its_place_back() {
    let host = Host::new("fails", &["a"], &["x", "y"], &json!({"ceiling": 2}));
    host.set(Some("x"), Goes::Fails);
    assert!(host.boot("x").expect_err("fails").contains("the emulator exited"));
    assert_eq!(host.places(), Vec::<Vec<String>>::new());
    host.boot("y").expect("the place is free");
    // In a `boot_many`, as each device fails: the others still boot.
    let host = Host::new("fails-many", &["a"], &["x", "y", "z"], &json!({"ceiling": 3}));
    host.set(None, Goes::Held);
    std::thread::scope(|scope| {
        let many = scope.spawn(|| host.call("boot_many", json!({"devices": ["x", "y"], "concurrency": 2, "admission": "refuse"})));
        host.begun(2);
        let full = host.boot("z");
        host.set(Some("x"), Goes::Fails);
        host.set(Some("z"), Goes::Up);
        let deadline = Instant::now() + LONG;
        while host.places() != [["y"]] && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (places, freed) = (host.places(), host.boot("z"));
        host.set(None, Goes::Up);
        assert!(full.is_err(), "{full:?}");
        assert_eq!(places, [["y"]]);
        freed.expect("x's place");
        assert_eq!(many.join().expect("no panic").expect("answers")["failed"], 1);
    });
    assert_eq!(host.running(), 3);
}

#[test]
fn without_a_limit_or_a_writable_book_a_boot_goes_on_without_a_place() {
    let host = Host::new("no-limit", &["a"], &["x"], &json!({}));
    host.boot("x").expect("boots");
    assert!(!host.state.join("broker").exists(), "no limit, no place");
    // A file where the book's directory belongs.
    let host = Host::new("no-book", &["a"], &["x", "y"], &json!({"ceiling": 3}));
    std::fs::create_dir_all(host.state.join("broker")).expect("broker");
    std::fs::write(host.state.join("broker/places"), "").expect("a file");
    host.boot("x").expect("boots");
    let waited = host.call("boot", json!({"device": "y", "admission": "wait", "admission_timeout_s": 0}));
    waited.expect("boots");
}

/// A boot that only waits takes nobody's place, and boots when one is free.
#[test]
fn a_waiting_boot_holds_no_place() {
    let host = Host::new("waits", &["a", "b"], &["x", "y"], &json!({"ceiling": 2}));
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            TEST_ADMISSION_POLL.set(Some(Duration::from_millis(5)));
            host.call("boot", json!({"device": "x", "admission": "wait", "admission_timeout_s": 60}))
        });
        let farm = sim_host::farm::Farm::at(host.state.join("farm"));
        let deadline = Instant::now() + LONG;
        while farm.queue().expect("queue").is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let seen: Vec<_> = (0..10)
            .map(|_| {
                std::thread::sleep(Duration::from_millis(5));
                host.places()
            })
            .collect();
        host.stop("b");
        waiter.join().expect("no panic").expect("boots");
        assert!(seen.iter().all(Vec::is_empty), "{seen:?}");
    });
    assert_eq!(host.running(), 2);
}

/// An open and a boot that both wait for one place each get it in turn, in any order.
#[test]
fn a_waiting_boot_and_a_waiting_open_both_get_their_turn() {
    for round in 0..3 {
        let host = Host::new(&format!("both-wait-{round}"), &["a"], &["x"], &json!({"ceiling": 1}));
        std::thread::scope(|scope| {
            let boot = scope.spawn(|| {
                TEST_ADMISSION_POLL.set(Some(Duration::from_millis(5)));
                host.call("boot", json!({"device": "x", "admission": "wait", "admission_timeout_s": 60})).map(|_| host.stop("x"))
            });
            let open = scope.spawn(|| host.open_as(&waiting(60)).map(|out| host.stop(out["device"].as_str().expect("a device"))));
            host.stop("a");
            boot.join().expect("no panic").expect("boots");
            open.join().expect("no panic").expect("opens");
        });
        let most = host.how.0.lock().expect("boots").most;
        assert_eq!((host.running(), host.places().len(), most), (0, 0, 1));
    }
}

/// Room that comes free goes to the session that waited first, and to the boot behind it only once the
/// session has looked and left it. A session that would have no other made holds back no boot.
#[test]
fn a_queued_boot_lets_the_waiting_session_ahead_look_first() {
    let req = sim_core::broker::requirement::Requirement::new(DevicePlatform::Android);
    for makes in [true, false] {
        let host = Host::new(&format!("looks-first-{makes}"), &["a", "b"], &["x"], &json!({"ceiling": 2}));
        let mut session = super::super::queue::Turn::join(&host.state, &waiting(60), &req).expect("joins");
        session.waiting(Code::DeviceCap, vec!["a".into()], makes.then_some(1));
        std::thread::scope(|scope| {
            let boot = scope.spawn(|| {
                TEST_ADMISSION_POLL.set(Some(Duration::from_millis(5)));
                host.call("boot", json!({"device": "x", "admission": "wait", "admission_timeout_s": 60}))
            });
            host.stop("b");
            if makes {
                std::thread::sleep(Duration::from_millis(200));
                let begun = host.how.0.lock().expect("boots").begun.clone();
                // It has looked, and doesn't take the room.
                session.waiting(Code::DeviceCap, vec!["a".into()], Some(sim_host::farm::now_ms()));
                assert_eq!(begun, Vec::<String>::new());
            }
            // Well before the boot would stop letting it look.
            let since = Instant::now();
            boot.join().expect("no panic").expect("boots");
            assert!(since.elapsed() < Duration::from_secs(8), "{:?}", since.elapsed());
        });
        assert_eq!(host.running(), 2);
    }
}
