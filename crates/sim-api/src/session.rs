//! [`Session`]: what one caller of the method table keeps between its calls. Below the table
//! (`methods`), so the drivers name it without naming the table (#2633).

#[cfg(all(test, unix))]
use crate::methods::FakeBoots;
#[cfg(test)]
use serde_json::Value;

/// Per-connection state: each backend's service connection, created on first use.
#[cfg_attr(not(test), derive(Default))]
pub struct Session {
    /// This session's identity in the device lease table (`lease.rs`).
    pub(crate) lease: crate::lease::Conn,
    pub(crate) ios: crate::ios::Session,
    pub(crate) android: crate::android::Session,
    pub(crate) prefs: crate::prefs::Session,
    pub(crate) observe: crate::observe::Session,
    pub(crate) camera: crate::camera::Session,
    /// A host state admission judges by instead of this host's (and the seed costs).
    #[cfg(test)]
    pub(crate) fake_host: Option<sim_host::admission::HostState>,
    /// The iOS device set the environment names, instead of `SIMEE_IOS_DEVICE_SET`'s.
    #[cfg(test)]
    pub(crate) fake_env_set: Option<Option<String>>,
    /// The farm's directory (queue and ceiling); `None`: no farm, as with no state directory.
    #[cfg(test)]
    pub(crate) fake_farm_dir: Option<std::path::PathBuf>,
    /// The devices the farm counts as running, instead of the host's.
    #[cfg(test)]
    pub(crate) fake_running: Option<Vec<Value>>,
    /// Boots its devices instead of the backends, and says which run.
    #[cfg(all(test, unix))]
    pub(crate) fake_boots: Option<std::sync::Arc<FakeBoots>>,
    /// The state directory homes are recorded in. Under test the real one is never used, so a
    /// test that creates devices can't append its temp homes to the user's tooling registry
    /// (#951); `None` records nothing.
    #[cfg(test)]
    pub(crate) fake_state_dir: Option<std::path::PathBuf>,
    /// When each iOS device set was last offered to the registry, whether or not it was written,
    /// so a call on a custom set costs one lookup instead of a registry read (or a failing write).
    pub(crate) sets_noted: std::collections::HashMap<std::path::PathBuf, std::time::Instant>,
    /// The processes the tooling inventory (and `storage`, `reclaim`) lists instead of the host's
    /// `ps` (`tooling::host_processes`); `Some(None)`: they can't be listed.
    #[cfg(test)]
    pub(crate) fake_processes: Option<Option<Vec<(i32, String)>>>,
    /// Android devices (by UDID) to treat as physical: no backend lists one yet.
    #[cfg(test)]
    pub(crate) fake_physical: Vec<String>,
    /// iOS devices (by UDID or name) to treat as physical iPhones: no backend lists one yet (#3484).
    #[cfg(test)]
    pub(crate) fake_physical_ios: Vec<String>,
    /// Simulators `resolve` and `ios_device_exists` see instead of the host's (#2116, #4141). The
    /// no-AVD path of `resolve` never asks the host under test (`None` is no simulators there).
    #[cfg(test)]
    pub(crate) fake_simulators: Option<Vec<sim_core::device::DeviceInfo>>,
    /// The home directory the default device set is under (#4172); `None` reads `$HOME`.
    #[cfg(test)]
    pub(crate) fake_home: Option<std::path::PathBuf>,
}

/// Under test every session is private: the process's own state directory (park ledgers, farm,
/// finishes) and, lazily, an Android backend over a private AVD home and discovery directory
/// ([`crate::host_android`]), so no test reads or resumes the user's devices (#3112).
#[cfg(test)]
impl Default for Session {
    fn default() -> Session {
        crate::isolate_for_tests();
        Session {
            lease: Default::default(),
            ios: Default::default(),
            android: Default::default(),
            prefs: Default::default(),
            observe: Default::default(),
            camera: Default::default(),
            fake_host: None,
            fake_env_set: None,
            fake_farm_dir: None,
            fake_running: None,
            #[cfg(unix)]
            fake_boots: None,
            fake_state_dir: None,
            sets_noted: Default::default(),
            fake_processes: None,
            fake_physical: Vec::new(),
            fake_physical_ios: Vec::new(),
            fake_simulators: None,
            fake_home: None,
        }
    }
}

impl Session {
    /// A session whose Android backend uses this SDK and AVD home instead of the environment's.
    pub fn with_android(android: sim_android::Android) -> Session {
        Session {
            observe: crate::observe::Session::with_android(android.clone()),
            android: crate::android::Session::with(android),
            ..Session::default()
        }
    }

    /// This session with the host's cameras replaced by these, (id, name, virtual) each, and the
    /// camera permission authorized or denied: for front ends' tests of the camera methods.
    #[doc(hidden)]
    pub fn with_cameras(self, cameras: &[(&str, &str, bool)], authorized: bool) -> Session {
        Session { camera: crate::camera::Session::fixed(cameras, authorized), ..self }
    }
}
