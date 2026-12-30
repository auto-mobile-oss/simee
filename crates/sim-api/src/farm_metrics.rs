//! What `GET /metrics` says about the farm besides its calls (#4281). The gauges (devices, leases,
//! sessions, pools, the ceiling, the host) are read as a scrape comes: directory listings, simee's
//! state files, the process table and the host's counters. Nothing is spawned and no device, console
//! or simulator service is asked. Boot times are observed as boots end. What can't be read is left out.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use serde_json::Value;
use sim_android::Android;
use sim_core::device::{DeviceState, is_udid};
use sim_core::metrics::Registry;
use sim_core::park_emu::ANDROID_DIR;
use sim_core::platform::Platform;

use crate::progress::BootHook;

/// Where a scrape reads.
pub(crate) struct Sources {
    /// simee's state directory.
    pub state: Option<PathBuf>,
    /// The iOS device set (macOS).
    pub ios_set: Option<PathBuf>,
    pub android: Option<Android>,
}

impl Sources {
    /// This process's: the ones a call that names no device set uses.
    pub(crate) fn host() -> Sources {
        // A unit test never reads the user's devices or state.
        if cfg!(test) {
            return Sources { state: None, ios_set: None, android: None };
        }
        let ios_set = if cfg!(target_os = "macos") { crate::params::device_set(&Value::Null).ok().and_then(set_dir) } else { None };
        Sources { state: crate::state_dir(), ios_set, android: Some(Android::from_env()) }
    }
}

/// The directory of the device set `set` (`None`: the default one).
fn set_dir(set: Option<String>) -> Option<PathBuf> {
    match set {
        Some(set) => Some(set.into()),
        None => std::env::var_os("HOME").map(|h| Path::new(&h).join("Library/Developer/CoreSimulator/Devices")),
    }
}

/// Sets every gauge of the farm in `r`.
pub(crate) fn gauges(r: &mut Registry, from: &Sources) {
    let state = from.state.as_deref();
    if let Some(android) = &from.android {
        devices(r, "android", android_states(android, state));
    }
    if let Some(set) = &from.ios_set {
        let running = sim_host::global().usage_now().devices.into_iter().filter(|d| d.kind == Some(sim_host::usage::Kind::Simulator));
        devices(r, "ios", ios_states(set, state, &running.map(|d| d.id.to_uppercase()).collect()));
    }
    if let Ok(n) = crate::lease::active() {
        r.set("simee_leases_active", "Devices leased now.", &[], n as f64);
    }
    if let Some(state) = state {
        if let Ok(counts) = crate::session_broker::counts(state) {
            for (s, n) in counts {
                r.set("simee_sessions", "Broker sessions on record by state.", &[("state", s)], n as f64);
            }
        }
        for (pool, n) in crate::pool_runner::warm(state) {
            r.set("simee_pool_warm", "Pool members warm and unassigned.", &[("pool", pool.as_str())], n as f64);
        }
        ceiling(r, &sim_host::farm::Farm::at(state.join("farm")));
    }
    host(r);
}

const STATES: [&str; 3] = ["booted", "parked", "shutdown"];

fn devices(r: &mut Registry, platform: &str, states: impl IntoIterator<Item = &'static str>) {
    let mut counts = BTreeMap::from(STATES.map(|s| (s, 0u32)));
    for s in states {
        *counts.entry(s).or_default() += 1;
    }
    for (s, n) in counts {
        r.set("simee_devices", "Devices by platform and state.", &[("platform", platform), ("state", s)], f64::from(n));
    }
}

/// Each AVD's state, from its advertisement, its locks and its park record.
fn android_states(android: &Android, state: Option<&Path>) -> Vec<&'static str> {
    let list = android.listed_devices();
    let parked = state.map(|d| {
        crate::android_park::parked_states_in(
            &crate::android_park::Records::at(d.join(sim_core::park::PARKED_DIR).join(ANDROID_DIR)),
            &list,
        )
    });
    list.iter()
        .map(|d| match parked.as_ref().and_then(|p| p.get(&d.info.udid)) {
            Some((true, _)) => "parked",
            _ if d.info.state == DeviceState::Shutdown => "shutdown",
            _ => "booted",
        })
        .collect()
}

/// The state of each simulator of `set`: `running` (upper-cased UDIDs whose `launchd_sim` runs, so
/// one still booting too), parked by its ledger, else shut down.
fn ios_states(set: &Path, state: Option<&Path>, running: &HashSet<String>) -> Vec<&'static str> {
    let parked: HashSet<String> = state
        .map(|d| crate::park::Store::at(d.join(sim_core::park::PARKED_DIR)).udids())
        .into_iter()
        .flatten()
        .map(|u| u.to_uppercase())
        .collect();
    let Ok(entries) = std::fs::read_dir(set) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.path().join("device.plist").is_file())
        .filter_map(|e| e.file_name().to_str().filter(|n| is_udid(n)).map(str::to_uppercase))
        .map(|udid| match running.contains(&udid) {
            true if parked.contains(&udid) => "parked",
            true => "booted",
            false => "shutdown",
        })
        .collect()
}

/// The host-wide ceiling (`all`) and the platform caps, those that are set.
fn ceiling(r: &mut Registry, farm: &sim_host::farm::Farm) {
    let caps = farm.caps().unwrap_or_default();
    for (platform, n) in [("all", farm.ceiling().ok().flatten()), ("android", caps.android), ("ios", caps.ios)] {
        if let Some(n) = n {
            r.set("simee_ceiling", "Most devices the farm runs at once, where one is set.", &[("platform", platform)], n as f64);
        }
    }
}

/// The host's CPU ticks at the last scrape (or [`start_cpu`]).
static TICKS: Mutex<Option<[u32; 4]>> = Mutex::new(None);

/// Starts the window the first scrape's `simee_host_cpu_busy` covers.
pub(crate) fn start_cpu() {
    *TICKS.lock().unwrap_or_else(|e| e.into_inner()) = sim_host::cpu_ticks();
}

fn host(r: &mut Registry) {
    if let Some(now) = sim_host::cpu_ticks() {
        let before = TICKS.lock().unwrap_or_else(|e| e.into_inner()).replace(now);
        if let Some(busy) = before.and_then(|b| sim_host::busy(b, now)) {
            r.set("simee_host_cpu_busy", "Share of the host's CPU time spent busy since the last scrape, 0 to 1.", &[], busy);
        }
    }
    if let Some(free) = sim_host::mem_free_bytes() {
        r.set("simee_host_mem_free_bytes", "Memory the host has free for new work.", &[], free as f64);
    }
}

/// How a boot counts in `simee_boot_seconds`: `clone` for a `boot_many {clone_from}`, `cold` for a
/// device's first boot (or one that wipes it), else `warm`.
fn kind(clone: bool, first: bool) -> &'static str {
    match (clone, first) {
        (true, _) => "clone",
        (_, true) => "cold",
        _ => "warm",
    }
}

/// Whether device `id` has never booted: an AVD with no simee userdata, a simulator whose data
/// has no `launchd_sim` bootstrap record.
fn first_boot(platform: Platform, id: &str, set: Option<&Path>, android: &Android) -> bool {
    match platform {
        Platform::Android => android.device(id).ok().and_then(|d| d.state_dir()).is_some_and(|d| !emu_avd::golden_clone::has_user_data(&d)),
        Platform::Ios => set.is_some_and(|set| !set.join(id).join("data/var/run/launchd_bootstrap.plist").exists()),
    }
}

fn observe(platform: Platform, kind: &str, seconds: f64) {
    crate::metrics::observe_boot(platform.as_str(), kind, seconds);
}

/// The boot's own time where its result has one (iOS leaves the settle wait out), else `since`.
fn seconds(result: &Value, since: Instant) -> f64 {
    result["boot_s"].as_f64().unwrap_or_else(|| since.elapsed().as_secs_f64())
}

/// One `boot` being timed.
pub(crate) struct Boot {
    platform: Platform,
    kind: &'static str,
    since: Instant,
}

impl Boot {
    /// `None` while the endpoint is off.
    pub(crate) fn begin(platform: Platform, id: &str, p: &Value, set: Option<String>, android: &Android) -> Option<Boot> {
        if !crate::metrics::enabled() {
            return None;
        }
        let wiped = p["wipe_data"].as_bool().unwrap_or(false);
        let kind = kind(false, wiped || first_boot(platform, id, set_dir(set).as_deref(), android));
        Some(Boot { platform, kind, since: Instant::now() })
    }

    /// The boot succeeded with `result`.
    pub(crate) fn done(self, result: &Value) {
        observe(self.platform, self.kind, seconds(result, self.since));
    }
}

/// A `boot_many`'s hook that times each device it launches, passing everything on to `inner`.
pub(crate) struct Timed<'a> {
    inner: &'a dyn BootHook,
    platform: Platform,
    ids: Vec<String>,
    clone: bool,
    set: Option<PathBuf>,
    android: &'a Android,
    launched: Mutex<BTreeMap<usize, (&'static str, Instant)>>,
}

impl<'a> Timed<'a> {
    pub(crate) fn new(inner: &'a dyn BootHook, p: &Value, clone: bool, set: Option<String>, android: &'a Android) -> Timed<'a> {
        let platform = p["platform"].as_str().and_then(Platform::parse).unwrap_or(Platform::Ios);
        let ids = crate::params::strings(p, "devices");
        Timed { inner, platform, ids, clone, set: set_dir(set), android, launched: Mutex::default() }
    }

    fn launched(&self) -> std::sync::MutexGuard<'_, BTreeMap<usize, (&'static str, Instant)>> {
        self.launched.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl BootHook for Timed<'_> {
    fn start(&self, i: usize) -> Result<(), String> {
        self.inner.start(i)
    }

    fn launching(&self, i: usize) -> Result<(), String> {
        self.inner.launching(i)?;
        if !crate::metrics::enabled() {
            return Ok(());
        }
        let first = !self.clone && self.ids.get(i).is_some_and(|id| first_boot(self.platform, id, self.set.as_deref(), self.android));
        self.launched().insert(i, (kind(self.clone, first), Instant::now()));
        Ok(())
    }

    fn undo(&self, i: usize) -> Option<sim_core::boot_watch::Undo> {
        self.inner.undo(i)
    }

    fn finished(&self, i: usize, device: &Value) {
        let launched = self.launched().remove(&i);
        if let Some((kind, since)) = launched
            && device.get("error").is_none()
        {
            observe(self.platform, kind, seconds(device, since));
        }
        self.inner.finished(i, device);
    }

    fn step(&self, phase: &str, message: String) {
        self.inner.step(phase, message);
    }

    fn canceled(&self) -> bool {
        self.inner.canceled()
    }
}

/// A parked device that a call resumed in `took` (an `unpark`, or any call that needed it).
pub(crate) fn unparked(platform: Platform, took: std::time::Duration) {
    observe(platform, "unpark", took.as_secs_f64());
}

/// What `unpark` answered: counted when it resumed the device and nothing it waited for failed.
pub(crate) fn unpark_done(result: &Value, took: std::time::Duration) {
    let failed = ["ready_error", "clock_error", "errors"].iter().any(|k| result.get(k).is_some_and(|v| !v.is_null()));
    if result["parked"] == true
        && !failed
        && let Some(id) = result["device"].as_str()
    {
        unparked(if is_udid(id) { Platform::Ios } else { Platform::Android }, took);
    }
}

#[cfg(test)]
#[path = "farm_metrics_tests.rs"]
mod tests;
