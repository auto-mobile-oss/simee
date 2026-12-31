//! A fake of the devices a golden is built on, for this module's tests and the table's.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Simulators by UDID, on or off, whose boots come up at once and settle or never do. The
/// settle wait is the real one, on [`never_quiet`](crate::settle::testing::never_quiet)'s tree.
#[derive(Clone, Default)]
pub struct Fake {
    pub on: Arc<Mutex<BTreeMap<String, bool>>>,
    pub log: Arc<Mutex<Vec<String>>>,
    pub settles: Arc<AtomicBool>,
    /// A shutdown takes until this ends, and `go_on` tells it.
    pub slow: Arc<Mutex<bool>>,
    pub go_on: Arc<std::sync::Condvar>,
    /// Another call boots the device just before this one would.
    pub taken: bool,
}

impl Fake {
    pub const EVERY: Duration = Duration::from_millis(400);

    pub fn did(&self, what: &str, udid: &str) {
        self.log.lock().expect("log").push(format!("{what} {udid}"));
    }

    pub fn log(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().expect("log"))
    }
}

impl Devices for Fake {
    fn create(&self, _: &str, _: &str, _: &str) -> Result<String, String> {
        let mut on = self.on.lock().expect("on");
        let udid = format!("U-{}", on.len() + 1);
        on.insert(udid.clone(), false);
        self.did("create", &udid);
        Ok(udid)
    }

    fn boot(&self, udid: &str, p: &Value, launched: &Cell<bool>) -> Result<Value, String> {
        if !self.taken {
            crate::progress::launching()?;
            launched.set(true);
        }
        self.on.lock().expect("on").insert(udid.to_owned(), true);
        self.did("boot", udid);
        if self.settles.load(Ordering::SeqCst) {
            return Ok(json!({"settled": true, "settle_s": 1.0}));
        }
        let timeout = Duration::from_millis(p["settle_timeout_ms"].as_u64().unwrap_or(600_000));
        let settled = crate::settle::testing::beside_busy(Self::EVERY, timeout).finish(&crate::progress::call_canceled)?;
        let rule = crate::settle::Rule::default();
        if settled.canceled {
            return Err(settled.canceled_after(rule, 1.0, 3.0));
        }
        let mut r = json!({});
        crate::settle::put_unsettled(&mut r, &settled.settler, rule, timeout);
        crate::settle::put_load(&mut r, &settled.settler);
        Ok(r)
    }

    fn is_off(&self, udid: &str) -> Option<bool> {
        self.on.lock().expect("on").get(udid).map(|on| !on)
    }

    fn shut_down(&self, udid: &str) -> Result<(), String> {
        assert!(!crate::progress::call_canceled(), "a canceled call's shutdown must run");
        let slow = self.slow.lock().expect("slow");
        if *slow {
            self.did("shutting down", udid);
            drop(self.go_on.wait_while(slow, |slow| *slow).expect("slow"));
        }
        self.on.lock().expect("on").insert(udid.to_owned(), false);
        self.did("shutdown", udid);
        Ok(())
    }

    fn delete(&self, udid: &str) -> Result<(), String> {
        self.on.lock().expect("on").remove(udid);
        self.did("delete", udid);
        Ok(())
    }

    fn stuck(&self, _: &str) -> Option<String> {
        None
    }

    fn apart(&self) -> Apart {
        let devices = self.clone();
        Box::new(move |f| {
            f(&devices);
            Ok(())
        })
    }
}

pub fn want(keep: bool) -> Want {
    Want {
        name: "golden".into(),
        device_type: "phone".into(),
        runtime: "ios".into(),
        runtime_build: "1".into(),
        set: None,
        profile: None,
        rebuild: false,
        keep,
    }
}

pub fn state_dir(tag: &str) -> sim_core::scratch::Scratch {
    let dir = sim_core::scratch::Scratch::new(&format!("simee-golden-{tag}"));
    // A lease table of its own too: other tests' devices have the same UDIDs.
    let table = sim_core::device_lease_store::Store::new(dir.join("leases"));
    crate::lease::use_table_in_test(Some(Box::leak(Box::new(table))));
    dir
}

/// Nobody holds the build lock in `state`.
pub fn assert_lock_free(state: &Path) {
    drop(reg::hold_build(state, Instant::now(), &|| false).expect("the build lock is free"));
}

/// Waits until `fake` has booted a device, and a little into its settle wait.
pub fn settling(fake: &Fake) {
    let end = Instant::now() + Duration::from_secs(10);
    while !fake.log.lock().expect("log").iter().any(|l| l.starts_with("boot")) {
        assert!(Instant::now() < end, "nothing booted");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(100));
}

/// One sample interval, and slack for a loaded host: nowhere near the wait's 600 s.
pub fn within_a_sample(canceled: Instant) {
    assert!(canceled.elapsed() < Fake::EVERY + Duration::from_secs(5), "{:?} after the cancel", canceled.elapsed());
}
