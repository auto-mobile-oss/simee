//! What the Tear models in `tear/` that drive `sim-api`'s private code reach it by, behind the
//! `tear` feature (off by default, never built in a release): the Android park functions at a
//! records directory the model chooses, and the lease table's `device_lease` actions on a table the
//! model owns. Each function is the code's own, not a copy: a model that needed a wider seam than
//! these would say so, not shadow the logic.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use sim_android::{Android, Device};
use sim_core::device_lease::{ConnId, Leases};

/// The Android park records under a directory (`android_park::Records`).
#[derive(Clone, Debug)]
pub struct Records(crate::android_park::Records);

impl Records {
    pub fn at(dir: impl Into<PathBuf>) -> Records {
        Records(crate::android_park::Records::at(dir))
    }

    /// Whether `avd` has a record, as `park` and `unpark` would read it.
    pub fn parked(&self, avd: &str) -> Result<bool, String> {
        self.0.read(avd).map(|r| r.is_some())
    }
}

/// `park` on `d`, with `settle` standing for the settle check (called before the balloon is
/// inflated and the record locked, where another process's park can land).
pub fn park_in(
    records: &Records,
    android: &Android,
    d: &Device,
    p: &Value,
    settle: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    crate::android_park::park_in(&records.0, android, d, p, settle)
}

/// `unpark` on `d`.
pub fn unpark_device(records: &Records, android: &Android, d: &Device, wait: bool, timeout: Duration) -> Result<Value, String> {
    crate::android_park::unpark_device(&records.0, android, d, wait, timeout)
}

/// What a device method `method` does about `avd` being parked first, as text (`{:?}` of its
/// `Prior`).
pub fn ensure_unparked_in(records: &Records, android: &Android, avd: &str, method: &str, passive: bool) -> Result<String, String> {
    crate::android_park::ensure_unparked_in(&records.0, android, avd, method, passive, &|| Ok(())).map(|p| format!("{p:?}"))
}

/// The guest's wall clock minus the host's, in milliseconds, as `park` reads it before it freezes.
pub fn guest_skew_ms(android: &Android, d: &Device) -> Option<i64> {
    crate::android_park::guest_skew_ms(android, d)
}

/// One `device_lease` call on a table: `action` for `owner` on `device` at `now` (ms), as the
/// connection `conn` makes it (`persist` lets the lease outlive it).
#[allow(clippy::too_many_arguments)]
pub fn lease_action(
    table: &mut Leases,
    action: &str,
    device: &str,
    owner: Option<&str>,
    ttl_s: Option<f64>,
    now: u64,
    conn: Option<ConnId>,
    persist: bool,
) -> Result<Value, String> {
    let need_owner = || owner.ok_or_else(|| format!("device_lease {action} needs `owner`: the name that holds the lease"));
    let ttl = || sim_core::device_lease::ttl_ms(ttl_s);
    let bound = if persist { None } else { conn };
    crate::lease::table_action(table, action, device, now, conn, bound, need_owner, ttl)
}
