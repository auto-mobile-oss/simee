//! HTTPS inspection (#182), the part both platforms share: the shaping proxies (one per device,
//! owned by this long-running process, which `network_shape` on iOS and `network_inspect` on both
//! platforms start), the host's simee CA, and `network_flows`' listing.
//!
//! Inspection is off by default and per device. Turning it on gives the device's proxy an
//! inspector and makes the device trust the CA (each platform's own way, in `ios.rs` and
//! `android_net.rs`); turning it off, or `network_clear`, takes both away. The CA lives in
//! simee's state directory (`inspect/`), its key readable only by its owner, and never leaves the
//! host: devices get only the certificate. Bodies stay in the proxy's memory, never on disk.
//!
//! Decrypting needs sim-netshape's `inspect` feature (this crate's `inspect`); a build without it
//! answers `network_inspect {on: true}` with [`unavailable`].

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};
use sim_netshape::proxy::Proxy;

/// Shaping proxies, one per device (an iOS UDID, or `android:<avd>`), owned by this process.
static PROXIES: Mutex<Option<HashMap<String, Proxy>>> = Mutex::new(None);

/// The proxies `network_inspect` started rather than `network_shape`: turning inspection off
/// stops them and points the device away.
static OWNED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub(crate) fn with_proxies<T>(f: impl FnOnce(&mut HashMap<String, Proxy>) -> T) -> T {
    let mut guard = PROXIES.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(Default::default))
}

/// Whether `network_inspect` started the proxy for `key`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn owned(key: &str) -> bool {
    OWNED.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|s| s.contains(key))
}

pub(crate) fn set_owned(key: &str, own: bool) {
    let mut guard = OWNED.lock().unwrap_or_else(PoisonError::into_inner);
    let set = guard.get_or_insert_with(Default::default);
    if own {
        set.insert(key.to_owned());
    } else {
        set.remove(key);
    }
}

/// Why a build without the feature can't inspect.
#[cfg_attr(feature = "inspect", allow(dead_code))]
pub(crate) fn unavailable() -> String {
    "this simee was built without HTTPS inspection: build it with `--features inspect` (the macOS desktop has it)".into()
}

/// The body bytes kept per body: `body_limit` (1 KiB to 16 MiB), else 1 MiB.
pub(crate) fn body_limit(p: &Value) -> Result<usize, String> {
    match p.get("body_limit") {
        None | Some(Value::Null) => Ok(sim_netshape::capture::DEFAULT_BODY_LIMIT),
        Some(v) => v
            .as_u64()
            .filter(|n| (1024..=16 << 20).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| "body_limit must be a whole number of bytes from 1024 to 16777216".into()),
    }
}

/// Whether the proxy for `key` is inspecting, and the hosts that refused simee's certificate.
pub(crate) fn state(key: &str) -> (bool, Vec<String>) {
    with_proxies(|m| m.get(key).map(|px| (px.inspecting(), px.pinned()))).unwrap_or_default()
}

/// `network_flows` for the proxy at `key`: every flow without bodies, or those after `since`,
/// or the one `seq` names with its bodies; `bodies: true` keeps them in a listing. `missing` is
/// the error when the device has no proxy.
pub(crate) fn flows(key: &str, p: &Value, missing: &str) -> Result<Value, String> {
    let since = crate::params::opt_u64(p, "since").unwrap_or(0);
    let bodies = crate::params::opt_bool(p, "bodies")?.unwrap_or(false);
    let seq = crate::params::opt_u64(p, "seq");
    with_proxies(|m| {
        let px = m.get(key).ok_or_else(|| missing.to_owned())?;
        let flows = match seq {
            Some(n) => px.flow(n).into_iter().collect(),
            None => px.flows_since(since, bodies),
        };
        serde_json::to_value(flows).map_err(|e| e.to_string())
    })
}

/// Stops inspecting on `key`'s proxy; whether it was.
pub(crate) fn stop(key: &str) -> bool {
    with_proxies(|m| {
        let Some(px) = m.get(key) else { return false };
        let was = px.inspecting();
        #[cfg(feature = "inspect")]
        px.set_inspector(None);
        was
    })
}

#[cfg(feature = "inspect")]
pub(crate) use on::{ca, ca_info, start};

#[cfg(feature = "inspect")]
mod on {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, PoisonError};

    use serde_json::{Value, json};
    use sim_netshape::inspect::{Ca, Inspector};

    /// The CA loaded, and the directory it came from.
    static CA: Mutex<Option<(PathBuf, Arc<Ca>)>> = Mutex::new(None);

    /// Where the CA lives: simee's state directory's `inspect/` (a test's own directory under
    /// test).
    fn dir() -> Result<PathBuf, String> {
        #[cfg(test)]
        if let Some(d) = super::tests::ca_dir() {
            return Ok(d);
        }
        sim_core::hostfs::state_dir()
            .map(|d| d.join("inspect"))
            .ok_or_else(|| "no state directory for the simee CA: set HOME or SIMEE_STATE_DIR".into())
    }

    /// The host's simee CA, made on first use.
    pub(crate) fn ca() -> Result<Arc<Ca>, String> {
        let dir = dir()?;
        let mut guard = CA.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((d, ca)) = guard.as_ref()
            && *d == dir
        {
            return Ok(ca.clone());
        }
        let ca = Arc::new(Ca::load_or_create(&dir)?);
        *guard = Some((dir, ca.clone()));
        Ok(ca)
    }

    /// What a result says of the CA: never its key.
    pub(crate) fn ca_info(ca: &Ca) -> Value {
        json!({"subject": ca.subject(), "sha256": ca.sha256(), "not_after": ca.not_after(), "certificate": ca.cert_path()})
    }

    /// Starts inspecting on `key`'s proxy (which must be running) with `ca`, keeping `limit`
    /// bytes of each body.
    pub(crate) fn start(key: &str, ca: Arc<Ca>, limit: usize) -> Result<(), String> {
        super::with_proxies(|m| {
            let px = m.get(key).ok_or("no shaping proxy for this device")?;
            px.set_inspector(Some(Arc::new(Inspector::new(ca, limit))));
            Ok(())
        })
    }
}

/// What a device's network state says of inspection.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn state_json(key: &str) -> Value {
    let (inspecting, pinned) = state(key);
    json!({"inspecting": inspecting, "pinned": pinned})
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

    /// The CA directory tests use: one per test process, under the system's temp directory.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub(crate) fn ca_dir() -> Option<PathBuf> {
        let mut d = DIR.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(d.get_or_insert_with(|| std::env::temp_dir().join(format!("sa-inspect-ca-{}", std::process::id()))).clone())
    }

    #[test]
    fn body_limits_and_listings() {
        use serde_json::json;
        assert_eq!(super::body_limit(&json!({})), Ok(1 << 20));
        assert_eq!(super::body_limit(&json!({"body_limit": 4096})), Ok(4096));
        assert!(super::body_limit(&json!({"body_limit": 10})).is_err());
        assert!(super::body_limit(&json!({"body_limit": "big"})).is_err());
        assert_eq!(super::flows("none-such", &json!({}), "no proxy"), Err("no proxy".into()));
        assert_eq!(super::state("none-such"), (false, Vec::new()));
        assert!(!super::stop("none-such"));
        super::set_owned("k", true);
        assert!(super::owned("k"));
        super::set_owned("k", false);
        assert!(!super::owned("k"));
    }
}
