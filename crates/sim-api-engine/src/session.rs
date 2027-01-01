//! [`Session`]: what one caller of the method table keeps between its calls. Below the table
//! (`methods`), so the drivers name it without naming the table (#2633).

#[cfg(all(any(test, feature = "testing"), unix))]
use crate::progress::BootHook;
#[cfg(any(test, feature = "testing"))]
use serde_json::Value;
#[cfg(all(any(test, feature = "testing"), unix))]
use serde_json::json;
#[cfg(all(any(test, feature = "testing"), unix))]
use sim_core::platform::Platform;

/// Per-connection state: each backend's service connection, created on first use.
#[cfg_attr(not(any(test, feature = "testing")), derive(Default))]
pub struct Session {
    /// This session's identity in the device lease table (`lease.rs`).
    pub lease: crate::lease::Conn,
    pub ios: crate::ios::Session,
    pub android: crate::android::Session,
    pub prefs: crate::prefs::Session,
    pub observe: crate::observe::Session,
    pub camera: crate::camera::Session,
    /// A host state admission judges by instead of this host's (and the seed costs).
    #[cfg(any(test, feature = "testing"))]
    pub fake_host: Option<sim_host::admission::HostState>,
    /// The iOS device set the environment names, instead of `SIMEE_IOS_DEVICE_SET`'s.
    #[cfg(any(test, feature = "testing"))]
    pub fake_env_set: Option<Option<String>>,
    /// The farm's directory (queue and ceiling); `None`: no farm, as with no state directory.
    #[cfg(any(test, feature = "testing"))]
    pub fake_farm_dir: Option<std::path::PathBuf>,
    /// The devices the farm counts as running, instead of the host's.
    #[cfg(any(test, feature = "testing"))]
    pub fake_running: Option<Vec<Value>>,
    /// Boots its devices instead of the backends, and says which run.
    #[cfg(all(any(test, feature = "testing"), unix))]
    pub fake_boots: Option<std::sync::Arc<FakeBoots>>,
    /// The state directory homes are recorded in. Under test the real one is never used, so a
    /// test that creates devices can't append its temp homes to the user's tooling registry
    /// (#951); `None` records nothing.
    #[cfg(any(test, feature = "testing"))]
    pub fake_state_dir: Option<std::path::PathBuf>,
    /// When each iOS device set was last offered to the registry, whether or not it was written,
    /// so a call on a custom set costs one lookup instead of a registry read (or a failing write).
    pub sets_noted: std::collections::HashMap<std::path::PathBuf, std::time::Instant>,
    /// The processes the tooling inventory (and `storage`, `reclaim`) lists instead of the host's
    /// `ps` (`tooling::host_processes`); `Some(None)`: they can't be listed.
    #[cfg(any(test, feature = "testing"))]
    pub fake_processes: Option<Option<Vec<(i32, String)>>>,
    /// Android devices (by UDID) to treat as physical: no backend lists one yet.
    #[cfg(any(test, feature = "testing"))]
    pub fake_physical: Vec<String>,
    /// iOS devices (by UDID or name) to treat as physical iPhones: no backend lists one yet (#3484).
    #[cfg(any(test, feature = "testing"))]
    pub fake_physical_ios: Vec<String>,
    /// Simulators `resolve` and `ios_device_exists` see instead of the host's (#2116, #4141). The
    /// no-AVD path of `resolve` never asks the host under test (`None` is no simulators there).
    #[cfg(any(test, feature = "testing"))]
    pub fake_simulators: Option<Vec<sim_core::device::DeviceInfo>>,
    /// The home directory the default device set is under (#4172); `None` reads `$HOME`.
    #[cfg(any(test, feature = "testing"))]
    pub fake_home: Option<std::path::PathBuf>,
}

/// Under test every session is private: the process's own state directory (park ledgers, farm,
/// finishes) and, lazily, an Android backend over a private AVD home and discovery directory
/// ([`crate::host_android`]), so no test reads or resumes the user's devices (#3112).
#[cfg(any(test, feature = "testing"))]
impl Default for Session {
    fn default() -> Session {
        if crate::under_test() {
            crate::isolate_for_tests();
        }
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

/// The boots of the sessions that share it, and the devices that run.
#[cfg(all(any(test, feature = "testing"), unix))]
pub struct FakeBoots {
    pub running: std::sync::Mutex<Vec<Value>>,
    /// What booting a device does, before it runs or fails to.
    pub boot: FakeBoot,
    /// Shuts a device down, or ends its boot.
    pub stop: FakeBoot,
    /// The host's lease table: other tests' devices have the same names.
    pub leases: &'static sim_core::device_lease_store::Store,
}

#[cfg(all(any(test, feature = "testing"), unix))]
pub type FakeBoot = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

#[cfg(all(any(test, feature = "testing"), unix))]
impl FakeBoots {
    pub fn running(&self) -> Vec<Value> {
        self.running.lock().expect("running").clone()
    }

    pub fn one(&self, id: &str) -> Result<(), String> {
        crate::lease::use_table_in_test(Some(self.leases));
        crate::undo::refuse(Platform::Android, id)?;
        crate::progress::launching()?;
        (self.boot)(id)?;
        self.running.lock().expect("running").push(json!({"id": id, "platform": "android", "form_factor": "phone"}));
        Ok(())
    }

    /// `boot_many` of `p`'s devices, `concurrency` at once.
    pub fn many(&self, p: &Value, hook: &dyn BootHook) -> Value {
        let ids = crate::params::strings(p, "devices");
        let next = std::sync::atomic::AtomicUsize::new(0);
        let entries = std::sync::Mutex::new(vec![Value::Null; ids.len()]);
        std::thread::scope(|scope| {
            for _ in 0..p["concurrency"].as_u64().unwrap_or(1) {
                scope.spawn(|| {
                    while let Some((i, id)) =
                        Some(next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)).and_then(|i| Some((i, ids.get(i)?)))
                    {
                        let booted = hook.start(i).and_then(|()| hook.launching(i)).and_then(|()| self.one(id));
                        let entry = booted.map_or_else(|e| json!({"device": id, "error": e}), |()| json!({"device": id, "boot_s": 1.0}));
                        hook.finished(i, &entry);
                        entries.lock().expect("entries")[i] = entry;
                    }
                });
            }
        });
        let devices = entries.into_inner().expect("entries");
        let failed = devices.iter().filter(|d| d.get("error").is_some()).count();
        json!({"devices": devices, "failed": failed, "unsettled": 0})
    }
}

/// A made-up under `/tmp`, for a fake emulator: its display socket's path must fit
/// a unix socket address (104 bytes on macOS).
#[cfg(any(test, feature = "testing"))]
pub fn short_android_session(tag: &str) -> (Session, sim_core::scratch::Scratch) {
    let root = sim_core::scratch::Scratch::short(&format!("sim-api-android-{tag}"));
    (android_session_at(&root), root)
}

/// A made-up's SDK and AVD home under `root`: sessions made over the same `root`
/// share its files.
#[cfg(any(test, feature = "testing"))]
pub fn android_session_at(root: &std::path::Path) -> Session {
    // `delete` and `erase` forget the device's saved state (reset baselines, finishes,
    // highlights): in this process's own state dir, never the user's (#3107).
    crate::isolate_for_tests();
    let sdk = root.join("sdk");
    for (dir, image_tag) in [
        ("android-36/google_apis/arm64-v8a", "google_apis"),
        ("android-34/android-wear/arm64-v8a", "android-wear"),
        ("android-34/google-xr/arm64-v8a", "android-xr"),
    ] {
        let d = sdk.join("system-images").join(dir);
        std::fs::create_dir_all(&d).expect("image dir");
        std::fs::write(d.join("system.img"), b"s").expect("system.img");
        std::fs::write(d.join("source.properties"), format!("AndroidVersion.ApiLevel=36\nSystemImage.TagId={image_tag}\n")).expect("props");
    }
    let env = emu_avd::Env { sdk_root: Some(sdk), avd_home: root.join("avd") };
    let mut android = sim_android::Android::new(env);
    android.running_dir = Some(root.join("running"));
    Session::with_android(android)
}
