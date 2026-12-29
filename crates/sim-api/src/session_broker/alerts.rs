//! A session's `system_alert_policy` (#5512): given at `session_open`, or set by a call on its device
//! while it is open, and kept in its record. So it holds in every process, outlives a restart, and
//! ends with the session however that ends. While a device has an open session, only that session's
//! policy applies to it. The policy itself is `crate::system_alert_policy`'s to read.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use serde_json::Value;

use super::{State, Store};

/// What the store at a path held at a date and size: each open session's device and its policy.
struct Known {
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
    devices: BTreeMap<String, Option<Value>>,
}

/// Read again only when the store changed: every input call asks.
static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

fn look<T>(store: &Store, f: impl FnOnce(&BTreeMap<String, Option<Value>>) -> T) -> T {
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let stamp = store.stamp();
    let same = known.as_ref().is_some_and(|k| k.stamp == stamp && k.path == store.path);
    // A store that can't be read says so to the session's own calls.
    if !same && let Ok(records) = store.read() {
        let open = records.into_iter().filter(|r| r.state == State::Open);
        let devices = open.map(|r| (r.device.to_ascii_lowercase(), r.system_alert_policy)).collect();
        *known = Some(Known { path: store.path.clone(), stamp, devices });
    }
    f(known.as_ref().map_or(&BTreeMap::new(), |k| &k.devices))
}

fn store() -> Option<Store> {
    crate::state_dir().map(|dir| Store::new(&dir))
}

/// The policy of the open session on `device`: none without a session, `Some(None)` for one without
/// a policy.
pub(crate) fn of(device: &str) -> Option<Option<Value>> {
    of_in(&store()?, device)
}

pub(super) fn of_in(store: &Store, device: &str) -> Option<Option<Value>> {
    look(store, |devices| devices.get(&device.to_ascii_lowercase()).cloned())
}

/// Whether any open session has a policy.
pub(crate) fn any() -> bool {
    store().is_some_and(|store| look(&store, |devices| devices.values().any(Option::is_some)))
}

/// Gives the open session on `device` this policy; false when the device has none.
pub(crate) fn set(device: &str, policy: Option<Value>) -> Result<bool, String> {
    match store() {
        Some(store) if of_in(&store, device).is_some() => set_in(&store, device, policy),
        _ => Ok(false),
    }
}

pub(super) fn set_in(store: &Store, device: &str, policy: Option<Value>) -> Result<bool, String> {
    store.update(|rs| {
        let open = rs.iter_mut().find(|r| r.state == State::Open && r.device.eq_ignore_ascii_case(device));
        open.map(|r| r.system_alert_policy = policy).is_some()
    })
}
