//! `android-park`: `sim_api`'s Android park and unpark (`crates/sim-api/src/android_park.rs`)
//! against `sim_android::testing`'s fake emulator and fake adb, the way the module's own tests
//! build them. The seam is `sim_api`'s `tear` feature (`tear_seams`): the park functions at a
//! records directory of the model's own.
//!
//! Actions are what callers do: `Park` (with or without `balloon_mib`, with or without `force`),
//! `Unpark`, and `Auto` (a device method's unpark first, `ensure_unparked_in`). A round of two is
//! the point: two parks (the first's settle check is where the other lands, as another process's
//! park does, so the first loses the race under the lock), or an unpark and a park (on real
//! threads: the park starts the moment the unpark has dropped the record).
//!
//! The fake guest's wall clock is the model's to lag: an unpark of a frozen guest sets it 30 s
//! behind just before the resume, as a real guest that stood still for 30 s is, and the unpark's
//! step puts it right.
//!
//! Invariant `balloon-restored`: a device that isn't parked has the balloon target it had before
//! any park. Invariant `clock-restored`: nor is it more than 2 s from the host's clock, which it
//! was before any park.
//!
//! The first was found before the model landed (#3363): a park that lost the race under the lock
//! returned "already parked" with its own inflation still on the balloon (fixed with the
//! `a_park_that_loses_the_race_gives_the_balloon_back` test). `--plant-bug` (`lost-park-keeps-balloon`)
//! puts that back: after a park that answered "already parked" the model sets the inflation again.
//! The second is an open bug (#3685): an unpark followed at once by a park reads the guest's skew
//! before the unpark has stepped the clock, and the later unpark steps to the lagged time. Its
//! replay is a race of real threads, so a token reproduces it most of the time, not always.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator};
use sim_android::{Android, Device};
use sim_api::tear_seams::{self, Records};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "lost-park-keeps-balloon";
/// How far behind a guest is that stood still this long, in seconds.
const LAG_S: i64 = 30;
const MIB: [Option<u64>; 3] = [None, Some(512), Some(1024)];

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Act {
    Park { balloon: Option<u64>, force: bool },
    Unpark,
    Auto,
}

pub struct Phone {
    android: Android,
    avd: String,
    emu: FakeEmulator,
    adb: FakeAdb,
    records: Records,
    planted: bool,
    _root: PathBuf,
}

pub struct ParkHost;

fn settled(_: &Value) -> Result<Value, String> {
    Ok(json!({"settle_s": 0.1}))
}

impl Phone {
    fn device(&self) -> Device {
        self.android.device(&self.avd).expect("the fake emulator's device")
    }

    fn frozen(&self) -> bool {
        self.emu.clock.lock().unwrap_or_else(|e| e.into_inner()).0
    }

    /// The guest, as an unpark finds it after the freeze: its clock behind by what it stood still.
    fn lag_guest(&self) {
        self.emu.clock.lock().unwrap_or_else(|e| e.into_inner()).1 = -LAG_S * 1_000_000_000;
        self.adb.guest_clock_offset(-LAG_S);
    }

    /// A guest in step with the host: what a park finds before it freezes.
    fn sync_guest(&self) {
        self.emu.clock.lock().unwrap_or_else(|e| e.into_inner()).1 = 0;
        self.adb.guest_clock_offset(0);
    }

    fn park(&self, balloon: Option<u64>, force: bool, lost_race: bool, settle: impl FnOnce(&Value) -> Result<Value, String>) -> Value {
        let mut p = json!({"force": force});
        if let Some(b) = balloon {
            p["balloon_mib"] = json!(b);
        }
        let r = tear_seams::park_in(&self.records, &self.android, &self.device(), &p, settle);
        if self.planted
            && lost_race
            && let (Some(b), Ok(v)) = (balloon, &r)
            && v["note"] == json!("already parked")
        {
            // The park before #3685's fix: its inflation stayed on the balloon.
            let _ = self.device().memory(&self.android, Some(b));
        }
        reply(r)
    }

    fn unpark(&self) -> Value {
        if self.frozen() {
            self.lag_guest();
        }
        reply(tear_seams::unpark_device(&self.records, &self.android, &self.device(), true, Duration::from_secs(10)))
    }

    fn auto(&self) -> Value {
        if self.frozen() {
            self.lag_guest();
        }
        reply(tear_seams::ensure_unparked_in(&self.records, &self.android, &self.avd, "tap", false).map(|p| json!(p)))
    }

    fn do_act(&self, a: Act) -> Value {
        match a {
            Act::Park { balloon, force } => {
                if !self.frozen() {
                    self.sync_guest();
                }
                self.park(balloon, force, false, settled)
            }
            Act::Unpark => self.unpark(),
            Act::Auto => self.auto(),
        }
    }

    /// Two parks: the second runs to its end while the first settles, so the first finds the
    /// device parked under the lock.
    fn park_lost(&self, first: Act, second: Act) -> Vec<Value> {
        let (Act::Park { balloon: a, force: false }, Act::Park { balloon: b, force: bf }) = (first, second) else {
            return vec![self.do_act(first), self.do_act(second)];
        };
        self.sync_guest();
        let mut other = Value::Null;
        let mine = self.park(a, false, true, |_| {
            other = self.park(b, bf, false, settled);
            Ok(json!({"settle_s": 0.1}))
        });
        vec![mine, other]
    }

    /// An unpark and a park of one device on two threads: the park starts as the unpark drops the
    /// record, as a client that parks again at once does.
    fn unpark_then_park(&self, first: Act, balloon: Option<u64>, force: bool) -> Vec<Value> {
        if !self.frozen() {
            return vec![self.do_act(first), self.do_act(Act::Park { balloon, force })];
        }
        self.lag_guest();
        let avd = self.avd.clone();
        std::thread::scope(|s| {
            let u = s.spawn(|| match first {
                Act::Auto => reply(tear_seams::ensure_unparked_in(&self.records, &self.android, &avd, "tap", false).map(|p| json!(p))),
                _ => reply(tear_seams::unpark_device(&self.records, &self.android, &self.device(), true, Duration::from_secs(10))),
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while self.records.parked(&avd).unwrap_or(false) && std::time::Instant::now() < deadline {
                std::hint::spin_loop();
            }
            let p = self.park(balloon, force, false, settled);
            vec![u.join().unwrap_or_else(|_| json!({"panicked": true})), p]
        })
    }

    /// The invariants, at a quiet point.
    fn breach(&self) -> Option<(&'static str, String, bool)> {
        let d = self.device();
        if self.frozen() || self.records.parked(&self.avd).unwrap_or(true) {
            return None;
        }
        let target = d.memory(&self.android, None).map(|r| r.target_bytes >> 20).unwrap_or(0);
        if target != 0 {
            return Some(("balloon-restored", format!("not parked, and the balloon target is {target} MiB, not the 0 it was"), false));
        }
        let skew = tear_seams::guest_skew_s(&self.android, &d).unwrap_or(0);
        if skew.abs() > 2 {
            return Some(("clock-restored", format!("not parked, and the guest's clock is {skew} s from the host's, not within 2"), true));
        }
        None
    }
}

fn reply(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => json!({"ok": v}),
        Err(e) => json!({"err": e}),
    }
}

impl Host for ParkHost {
    type App = Phone;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Phone, Failure> {
        static TRIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TRIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Short: the fake emulator's console and adb live under it, and sockets have a length limit.
        let root = std::env::temp_dir().join(format!("tp-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        let fail = |what: &str, e: String| Failure::assert("open", format!("{what}: {e}"));
        std::fs::create_dir_all(&image).map_err(|e| fail("image dir", e.to_string()))?;
        std::fs::write(image.join("system.img"), b"s").map_err(|e| fail("system.img", e.to_string()))?;
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n")
            .map_err(|e| fail("source.properties", e.to_string()))?;
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        let avd = format!("tp-{n}");
        android.create(&avd, "system-images;android-36;google_apis;arm64-v8a", None).map_err(|e| fail("create", e.to_string()))?;
        let adb = fake_adb(&android);
        let emu = fake_emulator(&android, &avd);
        let records = Records::at(root.join("parked/android"));
        Ok(Phone { android, avd, emu, adb, records, planted: ctx.bug.as_deref() == Some(BUG), _root: root })
    }

    fn act(&self, app: &mut Phone, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let mut r = app.do_act(action);
        attach(app, &mut r);
        Ok(r)
    }

    /// Two actions in one step: two parks, or an unpark and a park, as above.
    fn round(&self, app: &mut Phone, actions: Vec<Act>, ctx: &HostCtx) -> Result<Vec<Value>, Failure> {
        let mut out = match actions.as_slice() {
            [a @ Act::Park { .. }, b @ Act::Park { .. }] => app.park_lost(*a, *b),
            [a @ (Act::Unpark | Act::Auto), Act::Park { balloon, force }] => app.unpark_then_park(*a, *balloon, *force),
            _ => return actions.into_iter().map(|a| self.act(app, a, ctx)).collect(),
        };
        if let Some(last) = out.last_mut() {
            attach(app, last);
        }
        Ok(out)
    }

    fn observe(&self, app: &Phone, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({"frozen": app.frozen(), "recorded": app.records.parked(&app.avd).unwrap_or(false)}))
    }
}

/// The quiet point's check, carried in the reply for the test to name.
fn attach(app: &Phone, r: &mut Value) {
    if let Some((name, msg, known)) = app.breach() {
        r["breach"] = json!({"name": name, "msg": msg, "known": known});
    }
}

pub struct AndroidParkTest;

impl Test for AndroidParkTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "android-park".into(),
            description: Some("sim_api's Android park, unpark and automatic unpark: alone, two parks and an unpark racing a park".into()),
            max_steps: Some(8),
            bug: Some(BUG.into()),
            hosts: vec!["phone".into()],
            concurrency: Some(2),
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("phone", ParkHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Unpark).weight(2), Choice::exact(Act::Auto).weight(2)];
        for balloon in MIB {
            for force in [false, true] {
                c.push(Choice::exact(Act::Park { balloon, force }).weight(2));
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("phone", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        if reply["panicked"] == json!(true) {
            return Err(Failure::assert("no-panic", "a park or unpark panicked"));
        }
        let b = &reply["breach"];
        if let (Some(name), Some(msg)) = (b["name"].as_str(), b["msg"].as_str()) {
            if b["known"] == json!(true) {
                let mut f = Failure::known_bug("park-reads-skew-before-the-step").with_issue("#3685");
                f.message = msg.to_owned();
                return Err(f);
            }
            return Err(Failure::assert(name.to_owned(), msg));
        }
        Ok(())
    }
}
