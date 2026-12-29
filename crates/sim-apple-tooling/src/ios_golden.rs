//! iOS goldens (#1100): a simulator booted once until it settled, shut down, and never booted
//! again, kept so farm devices are clones of it (`boot_many {clone_from}`) and skip the first
//! boot's data migration and indexing (docs/farm.md "Clones: no first boot per device").
//!
//! The registry is `<state dir>/ios-goldens.json`: one record per golden (device type, runtime
//! identifier and build, the Xcode that built it, when, its UDID and device set). `golden_ensure`
//! returns the golden of a (set, device type, runtime) that is still valid or builds one; a
//! runtime whose build changed since makes the golden stale ([`validity`]), and it is rebuilt.
//! A golden is never booted by `boot_many` ([`refuse_goldens`]), never
//! offered by `tooling_cleanup`, and `devices` and `tooling_inventory` label it.
//!
//! The judging is pure; the file I/O at the end is the registry's own: every change is a
//! read-modify-write under `ios-goldens.lock` ([`update`]), written atomically, so two processes
//! never lose each other's records. A clone in flight holds its golden's lock in
//! `ios-goldens/<udid>.lock` shared ([`hold_for_clone`]), which the inventory reads as `in_use`
//! ([`cloning`]); a build holds `ios-goldens/build.lock` ([`hold_build`]).

#[cfg(not(target_family = "wasm"))]
use std::fs::File;
#[cfg(not(target_family = "wasm"))]
use std::io;
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[cfg(not(target_family = "wasm"))]
use sim_core::perf::{private_dir, private_file, replace_file};

/// The registry's file in the state directory.
pub const FILE: &str = "ios-goldens.json";
/// The lock every change to [`FILE`] is made under.
pub const LOCK: &str = "ios-goldens.lock";
/// The directory of the per-golden clone locks and the build lock.
pub const LOCKS_DIR: &str = "ios-goldens";
/// The registry's format version. A newer file is refused, never rewritten.
pub const SCHEMA_VERSION: u32 = 1;

/// Why a golden kept though its boot never settled (`on_unsettled: "keep"`, #6023) didn't: the
/// wait's last window, as the boot's result has it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Unsettled {
    pub settle_error: String,
    /// Percent of one core, all of it and its foreground part; `None` when it wasn't read.
    #[serde(default)]
    pub cpu_pct: Option<f64>,
    #[serde(default)]
    pub foreground_cpu_pct: Option<f64>,
    /// The busiest processes, busiest first.
    #[serde(default)]
    pub busiest: Vec<Busiest>,
}

/// A process of [`Unsettled::busiest`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Busiest {
    pub name: Option<String>,
    pub pid: i32,
    pub cpu_pct: f64,
}

/// One golden.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Golden {
    pub udid: String,
    pub name: String,
    /// The device type's identifier (`com.apple.CoreSimulator.SimDeviceType.iPhone-17`).
    pub device_type: String,
    /// The runtime's identifier (`com.apple.CoreSimulator.SimRuntime.iOS-27-2`).
    pub runtime: String,
    /// The runtime's build when the golden was made (`24B8117`): a different build installed
    /// under the same identifier makes the golden stale.
    pub runtime_build: String,
    /// The Xcode that made it (`27.2.0 (27B52)`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xcode: Option<String>,
    /// When it was recorded (after its settled boot and shutdown), Unix seconds.
    pub created_unix: u64,
    /// The device set it lives in; `None` for the default set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    /// The launchd profile its one boot ran with (`slim`; #2736), so its data is what that
    /// profile's first boot leaves; `None` for none. Clones don't inherit the profile's disables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// `false` for one kept though its boot didn't settle: its data may still be mid-migration.
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub settled: bool,
    /// The last load of one that didn't settle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsettled: Option<Unsettled>,
}

fn yes() -> bool {
    true
}

impl Golden {
    /// Whether it is the golden of `device_type` on `runtime` in `set` (identifiers compared
    /// ignoring case, as CoreSimulator does).
    pub fn is_for(&self, set: Option<&str>, device_type: &str, runtime: &str) -> bool {
        self.set.as_deref() == set && self.device_type.eq_ignore_ascii_case(device_type) && self.runtime.eq_ignore_ascii_case(runtime)
    }
}

/// The registry file's contents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    pub schema_version: u32,
    #[serde(default)]
    pub goldens: Vec<Golden>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry { schema_version: SCHEMA_VERSION, goldens: Vec::new() }
    }
}

impl Registry {
    /// Parses a registry file; an empty file is an empty registry. A file from a newer simee is
    /// an error, so it is never rewritten in an older format.
    pub fn parse(bytes: &[u8]) -> Result<Registry, String> {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Registry::default());
        }
        let r: Registry = serde_json::from_slice(bytes).map_err(|e| format!("{FILE} doesn't parse: {e}"))?;
        if r.schema_version > SCHEMA_VERSION {
            return Err(format!(
                "{FILE} is schema version {}, newer than this simee's {SCHEMA_VERSION}: update simee to change it",
                r.schema_version
            ));
        }
        Ok(r)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = serde_json::to_vec_pretty(self).unwrap_or_default();
        out.push(b'\n');
        out
    }

    /// The golden of `device_type` on `runtime` in `set`.
    pub fn find(&self, set: Option<&str>, device_type: &str, runtime: &str) -> Option<&Golden> {
        self.goldens.iter().find(|g| g.is_for(set, device_type, runtime))
    }

    /// The golden whose device is `udid` (UDIDs are unique across sets).
    pub fn by_udid(&self, udid: &str) -> Option<&Golden> {
        self.goldens.iter().find(|g| g.udid.eq_ignore_ascii_case(udid))
    }

    pub fn is_golden(&self, udid: &str) -> bool {
        self.by_udid(udid).is_some()
    }

    /// Records `g`, replacing the golden of the same (set, device type, runtime) or the same
    /// UDID; returns the records it replaced.
    pub fn record(&mut self, g: Golden) -> Vec<Golden> {
        let (gone, kept): (Vec<Golden>, Vec<Golden>) = std::mem::take(&mut self.goldens)
            .into_iter()
            .partition(|o| o.is_for(g.set.as_deref(), &g.device_type, &g.runtime) || o.udid.eq_ignore_ascii_case(&g.udid));
        self.goldens = kept;
        self.goldens.push(g);
        self.goldens.sort_by(|a, b| (&a.set, &a.device_type, &a.runtime).cmp(&(&b.set, &b.device_type, &b.runtime)));
        gone
    }

    /// Forgets the golden whose device is `udid`.
    pub fn remove(&mut self, udid: &str) -> Option<Golden> {
        let i = self.goldens.iter().position(|g| g.udid.eq_ignore_ascii_case(udid))?;
        Some(self.goldens.remove(i))
    }
}

/// Whether a golden can still be cloned, judged against the host now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Validity {
    Valid,
    /// Its device is no longer in its set.
    DeviceGone,
    /// Its runtime isn't installed (or isn't usable) any more.
    RuntimeGone,
    /// The runtime installed under its identifier is another build: clones would run a runtime
    /// the golden's data wasn't migrated for.
    RuntimeChanged {
        recorded: String,
        installed: String,
    },
    /// `golden_ensure` asked for a golden built with another profile (#2736); only [`ensure`]
    /// judges this, so a listing never shows it.
    OtherProfile {
        recorded: Option<String>,
        asked: Option<String>,
    },
}

impl Validity {
    pub fn is_valid(&self) -> bool {
        *self == Validity::Valid
    }

    /// Why it can't be cloned; `None` when it can.
    pub fn reason(&self) -> Option<String> {
        match self {
            Validity::Valid => None,
            Validity::DeviceGone => Some("its device is gone".into()),
            Validity::RuntimeGone => Some("its runtime isn't installed".into()),
            Validity::RuntimeChanged { recorded, installed } => {
                Some(format!("its runtime was build {recorded} and is now {installed}: rebuild it with `golden_ensure`"))
            }
            Validity::OtherProfile { recorded, asked } => {
                let name = |p: &Option<String>| p.as_deref().map_or_else(|| "no profile".to_owned(), |p| format!("profile {p}"));
                Some(format!("it was built with {} and {} was asked for", name(recorded), name(asked)))
            }
        }
    }
}

/// `g` judged by whether its device exists and the build installed under its runtime's
/// identifier (`None`: not installed).
pub fn validity(g: &Golden, device_exists: bool, installed_build: Option<&str>) -> Validity {
    if !device_exists {
        return Validity::DeviceGone;
    }
    match installed_build {
        None => Validity::RuntimeGone,
        Some(b) if b != g.runtime_build => Validity::RuntimeChanged { recorded: g.runtime_build.clone(), installed: b.to_owned() },
        Some(_) => Validity::Valid,
    }
}

/// What `golden_ensure` does for a (set, device type, runtime).
#[derive(Clone, Debug, PartialEq)]
pub enum Ensure {
    /// That golden is valid: return it.
    Use(Golden),
    /// That golden is valid but was kept unsettled: boot its device again until it settles, which
    /// costs no new device and no first boot (#6023).
    Settle(Golden),
    /// Build one; `stale` is the record it replaces and why (its device is deleted first when it
    /// still exists).
    Build { stale: Option<(Golden, Validity)> },
}

/// What `golden_ensure` does, `judge` saying how each recorded golden stands; `rebuild` builds
/// even when the golden is valid. A valid golden built with another `profile` than the one asked
/// for (`None`: none) is rebuilt with it (#2736): one golden per (set, device type, runtime).
pub fn ensure(
    reg: &Registry,
    set: Option<&str>,
    device_type: &str,
    runtime: &str,
    profile: Option<&str>,
    rebuild: bool,
    judge: impl Fn(&Golden) -> Validity,
) -> Ensure {
    match reg.find(set, device_type, runtime) {
        None => Ensure::Build { stale: None },
        Some(g) => match judge(g) {
            Validity::Valid if g.profile.as_deref() != profile => Ensure::Build {
                stale: Some((g.clone(), Validity::OtherProfile { recorded: g.profile.clone(), asked: profile.map(str::to_owned) })),
            },
            Validity::Valid if !rebuild && !g.settled => Ensure::Settle(g.clone()),
            Validity::Valid if !rebuild => Ensure::Use(g.clone()),
            v => Ensure::Build { stale: Some((g.clone(), v)) },
        },
    }
}

/// `boot_many`'s check of the devices it was given (exact UDIDs, with their names): a golden is
/// refused, since a boot would change the data every later clone starts from.
pub fn refuse_goldens<'a>(reg: &Registry, devices: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<(), String> {
    let named: Vec<String> =
        devices.into_iter().filter(|(udid, _)| reg.is_golden(udid)).map(|(udid, name)| format!("{name} ({udid})")).collect();
    if named.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} {} a golden: booting it would change what every clone starts from. Boot clones of it with `boot_many \
         {{clone_from, count}}`, or forget it first by deleting the device",
        named.join(", "),
        if named.len() == 1 { "is" } else { "are" }
    ))
}

/// The name a new golden gets: `simee golden <device type> <runtime>` from their display names.
pub fn default_name(device_type_name: &str, runtime_name: &str) -> String {
    format!("simee golden {device_type_name} {runtime_name}")
}

/// `count` names for clones of a golden named `base`: `<base> clone <n>` with the lowest `n`s
/// no device in `taken` has (compared ignoring case).
pub fn clone_names<'a>(base: &str, count: usize, taken: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let base = base.strip_prefix("simee golden ").unwrap_or(base);
    let taken: std::collections::HashSet<String> = taken.into_iter().map(str::to_lowercase).collect();
    (1..).map(|n| format!("{base} clone {n}")).filter(|name| !taken.contains(&name.to_lowercase())).take(count).collect()
}

/// The registry file in `state`.
pub fn path(state: &Path) -> PathBuf {
    state.join(FILE)
}

#[cfg(not(target_family = "wasm"))]
/// Reads the registry; a missing file is an empty registry.
pub fn read(state: &Path) -> Result<Registry, String> {
    match std::fs::read(path(state)) {
        Ok(bytes) => Registry::parse(&bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Registry::default()),
        Err(e) => Err(format!("{}: {e}", path(state).display())),
    }
}

#[cfg(not(target_family = "wasm"))]
/// Changes the registry: holds [`LOCK`], reads the file as it is now, applies `change` and writes
/// it atomically (only when `change` changed it). A file that doesn't parse is left alone and is
/// the error.
pub fn update<R>(state: &Path, change: impl FnOnce(&mut Registry) -> R) -> Result<R, String> {
    let at = |e: io::Error| format!("{}: {e}", state.display());
    private_dir(state).map_err(at)?;
    let lock = private_file().read(true).write(true).create(true).truncate(false).open(state.join(LOCK)).map_err(at)?;
    lock.lock().map_err(at)?;
    let before = read(state)?;
    let mut reg = before.clone();
    let out = change(&mut reg);
    if reg != before {
        reg.schema_version = SCHEMA_VERSION;
        replace_file(&path(state), &reg.to_bytes()).map_err(at)?;
    }
    drop(lock);
    Ok(out)
}

#[cfg(not(target_family = "wasm"))]
/// Whether `udid` can name a lock file: a UDID's characters only.
fn lockable(udid: &str) -> Result<&str, String> {
    if !udid.is_empty() && udid.len() <= 64 && udid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        Ok(udid)
    } else {
        Err(format!("`{udid}` isn't a device UDID"))
    }
}

#[cfg(not(target_family = "wasm"))]
fn open_lock(state: &Path, name: &str) -> Result<File, String> {
    let dir = state.join(LOCKS_DIR);
    let at = |e: io::Error| format!("{}: {e}", dir.display());
    private_dir(&dir).map_err(at)?;
    private_file().read(true).write(true).create(true).truncate(false).open(dir.join(name)).map_err(at)
}

#[cfg(not(target_family = "wasm"))]
/// Holds the golden `udid` while it is cloned (shared, so clones of one golden in several
/// processes overlap); released when dropped.
pub fn hold_for_clone(state: &Path, udid: &str) -> Result<sim_core::hostfs::Unlocking, String> {
    let f = open_lock(state, &format!("{}.lock", lockable(udid)?))?;
    f.lock_shared().map_err(|e| format!("the clone lock of {udid}: {e}"))?;
    Ok(sim_core::hostfs::Unlocking(f))
}

#[cfg(not(target_family = "wasm"))]
/// Whether a clone of `udid` is in flight now (someone holds its clone lock).
pub fn cloning(state: &Path, udid: &str) -> bool {
    let Ok(udid) = lockable(udid) else { return false };
    let path = state.join(LOCKS_DIR).join(format!("{udid}.lock"));
    let Ok(f) = private_file().read(true).write(true).open(path) else { return false };
    match f.try_lock() {
        Ok(()) => false,
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(_)) => false,
    }
}

#[cfg(not(target_family = "wasm"))]
/// How often a lock wait looks again.
const LOCK_POLL: Duration = Duration::from_millis(100);

#[cfg(not(target_family = "wasm"))]
/// Takes `f` exclusively, trying until `deadline` (an `Instant`, not a count of tries) and
/// stopping early when `canceled` says so. `what` names the lock in the errors.
fn lock_until(f: &File, what: &str, deadline: Instant, canceled: &dyn Fn() -> bool) -> Result<(), String> {
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::Error(e)) => return Err(format!("{what}: {e}")),
            Err(std::fs::TryLockError::WouldBlock) => {}
        }
        if canceled() {
            return Err(format!("canceled while waiting for {what}"));
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}: another process holds it"));
        }
        std::thread::sleep(LOCK_POLL);
    }
}

#[cfg(not(target_family = "wasm"))]
/// Holds the build lock: one golden is built at a time on the host, so two `golden_ensure`s of
/// one key never build two. Waits until `deadline`; released when dropped.
pub fn hold_build(state: &Path, deadline: Instant, canceled: &dyn Fn() -> bool) -> Result<sim_core::hostfs::Unlocking, String> {
    let f = open_lock(state, "build.lock")?;
    lock_until(&f, "the golden build lock (another golden is being built)", deadline, canceled)?;
    Ok(sim_core::hostfs::Unlocking(f))
}

#[cfg(not(target_family = "wasm"))]
/// Holds the golden `udid` exclusively (no clone of it runs) while it is replaced or deleted.
/// Waits until `deadline`.
pub fn hold_exclusive(
    state: &Path,
    udid: &str,
    deadline: Instant,
    canceled: &dyn Fn() -> bool,
) -> Result<sim_core::hostfs::Unlocking, String> {
    let f = open_lock(state, &format!("{}.lock", lockable(udid)?))?;
    lock_until(&f, &format!("the clone lock of {udid} (a clone of it is running)"), deadline, canceled)?;
    Ok(sim_core::hostfs::Unlocking(f))
}

#[cfg(not(target_family = "wasm"))]
/// Holds the right to pick clone names for the golden `udid` and make those clones: shared clone
/// locks overlap, so without this two calls would both pick `clone 1`. Waits until `deadline`.
pub fn hold_names(state: &Path, udid: &str, deadline: Instant, canceled: &dyn Fn() -> bool) -> Result<sim_core::hostfs::Unlocking, String> {
    let f = open_lock(state, &format!("{}.names.lock", lockable(udid)?))?;
    lock_until(&f, &format!("the clone naming lock of {udid} (another call is cloning it)"), deadline, canceled)?;
    Ok(sim_core::hostfs::Unlocking(f))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const PHONE: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
    const IOS: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";

    fn golden(udid: &str, build: &str) -> Golden {
        Golden {
            udid: udid.into(),
            name: "simee golden iPhone 17 iOS 27.2".into(),
            device_type: PHONE.into(),
            runtime: IOS.into(),
            runtime_build: build.into(),
            xcode: Some("27.2.0 (27B52)".into()),
            created_unix: 1_800_000_000,
            set: None,
            profile: None,
            settled: true,
            unsettled: None,
        }
    }

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(name: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir =
                std::env::temp_dir().join(format!("simee-golden-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let _ = std::fs::remove_dir_all(&dir);
            Tmp(dir)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_file_round_trips() {
        let tmp = Tmp::new("round");
        assert_eq!(read(&tmp.0).unwrap(), Registry::default(), "no file: no goldens");
        update(&tmp.0, |r| r.record(golden("U-1", "24B8117"))).unwrap();
        let mut other = golden("U-2", "22A100");
        other.set = Some("/sets/farm".into());
        other.xcode = None;
        update(&tmp.0, |r| r.record(other.clone())).unwrap();
        let back = read(&tmp.0).unwrap();
        assert_eq!(back.goldens.len(), 2);
        assert_eq!(back.find(None, PHONE, IOS), Some(&golden("U-1", "24B8117")));
        assert_eq!(back.find(Some("/sets/farm"), &PHONE.to_lowercase(), IOS), Some(&other), "identifiers ignore case");
        assert_eq!(Registry::parse(&back.to_bytes()).unwrap(), back);
        let text = std::fs::read_to_string(path(&tmp.0)).unwrap();
        assert!(text.contains("\"runtime_build\": \"24B8117\"") && text.contains("\"created_unix\""), "{text}");
    }

    #[test]
    fn a_change_rereads_the_file_under_the_lock() {
        let tmp = Tmp::new("rmw");
        update(&tmp.0, |r| r.record(golden("U-1", "1"))).unwrap();
        // Another process wrote a record since this one last read.
        let mut theirs = read(&tmp.0).unwrap();
        let mut ipad = golden("U-2", "1");
        ipad.device_type = "com.apple.CoreSimulator.SimDeviceType.iPad-Air".into();
        theirs.record(ipad);
        replace_file(&path(&tmp.0), &theirs.to_bytes()).unwrap();
        update(&tmp.0, |r| r.remove("U-1")).unwrap();
        let now = read(&tmp.0).unwrap();
        assert_eq!(now.goldens.iter().map(|g| g.udid.as_str()).collect::<Vec<_>>(), ["U-2"], "their record survives");
    }

    #[test]
    fn a_broken_or_newer_file_is_never_rewritten() {
        let tmp = Tmp::new("broken");
        std::fs::create_dir_all(&tmp.0).unwrap();
        std::fs::write(path(&tmp.0), b"{not json").unwrap();
        assert!(update(&tmp.0, |r| r.record(golden("U-1", "1"))).unwrap_err().contains("doesn't parse"));
        assert_eq!(std::fs::read(path(&tmp.0)).unwrap(), b"{not json");
        std::fs::write(path(&tmp.0), br#"{"schema_version": 9, "goldens": []}"#).unwrap();
        assert!(read(&tmp.0).unwrap_err().contains("newer"));
        assert_eq!(Registry::parse(b"  \n").unwrap(), Registry::default());
    }

    #[test]
    fn recording_replaces_the_same_key_or_udid() {
        let mut r = Registry::default();
        assert!(r.record(golden("U-1", "1")).is_empty());
        let gone = r.record(golden("U-9", "2"));
        assert_eq!(gone, vec![golden("U-1", "1")], "same device type, runtime and set");
        let mut tv = golden("U-9", "2");
        tv.device_type = "com.apple.CoreSimulator.SimDeviceType.Apple-TV-4K".into();
        assert_eq!(r.record(tv).len(), 1, "same UDID");
        assert_eq!(r.goldens.len(), 1);
        assert!(r.is_golden("u-9") && !r.is_golden("U-1"));
        assert!(r.remove("U-9").is_some() && r.goldens.is_empty());
    }

    #[test]
    fn a_runtime_build_change_invalidates_it() {
        let g = golden("U-1", "24B8117");
        assert_eq!(validity(&g, true, Some("24B8117")), Validity::Valid);
        let changed = validity(&g, true, Some("24B9000"));
        assert_eq!(changed, Validity::RuntimeChanged { recorded: "24B8117".into(), installed: "24B9000".into() });
        assert!(changed.reason().unwrap().contains("24B9000"));
        assert_eq!(validity(&g, true, None), Validity::RuntimeGone);
        assert_eq!(validity(&g, false, Some("24B8117")), Validity::DeviceGone);
    }

    #[test]
    fn ensure_uses_a_valid_golden_and_rebuilds_a_stale_one() {
        let mut r = Registry::default();
        assert_eq!(ensure(&r, None, PHONE, IOS, None, false, |_| Validity::Valid), Ensure::Build { stale: None });
        r.record(golden("U-1", "24B8117"));
        let installed = |build: &'static str| move |g: &Golden| validity(g, true, Some(build));
        assert_eq!(ensure(&r, None, PHONE, IOS, None, false, installed("24B8117")), Ensure::Use(golden("U-1", "24B8117")));
        assert_eq!(
            ensure(&r, None, PHONE, IOS, None, false, installed("24C1")),
            Ensure::Build {
                stale: Some((golden("U-1", "24B8117"), Validity::RuntimeChanged { recorded: "24B8117".into(), installed: "24C1".into() }))
            }
        );
        assert!(matches!(ensure(&r, None, PHONE, IOS, None, true, installed("24B8117")), Ensure::Build { stale: Some(_) }), "rebuild");
        assert_eq!(ensure(&r, Some("/other"), PHONE, IOS, None, false, installed("24B8117")), Ensure::Build { stale: None }, "per set");
    }

    #[test]
    fn a_golden_built_with_another_profile_is_rebuilt_with_the_one_asked_for() {
        let valid = |_: &Golden| Validity::Valid;
        let mut r = Registry::default();
        r.record(golden("U-1", "1"));
        let asked = ensure(&r, None, PHONE, IOS, Some("slim"), false, valid);
        let other = Validity::OtherProfile { recorded: None, asked: Some("slim".into()) };
        assert_eq!(asked, Ensure::Build { stale: Some((golden("U-1", "1"), other.clone())) });
        assert_eq!(other.reason().as_deref(), Some("it was built with no profile and profile slim was asked for"));
        let mut slim = golden("U-2", "1");
        slim.profile = Some("slim".into());
        r.record(slim.clone());
        assert_eq!(ensure(&r, None, PHONE, IOS, Some("slim"), false, valid), Ensure::Use(slim.clone()));
        assert!(matches!(
            ensure(&r, None, PHONE, IOS, None, false, valid),
            Ensure::Build { stale: Some((_, Validity::OtherProfile { .. })) }
        ));
        // A stale golden says why it is stale, not which profile it had.
        let gone = ensure(&r, None, PHONE, IOS, None, false, |_| Validity::DeviceGone);
        assert_eq!(gone, Ensure::Build { stale: Some((slim.clone(), Validity::DeviceGone)) });
        // The record round-trips the profile, and an older record without one reads as none.
        assert_eq!(Registry::parse(&r.to_bytes()).unwrap(), r);
        let old = br#"{"schema_version": 1, "goldens": [{"udid": "U-3", "name": "g", "device_type": "t", "runtime": "r",
            "runtime_build": "1", "created_unix": 1}]}"#;
        assert_eq!(Registry::parse(old).unwrap().goldens[0].profile, None);
    }

    #[test]
    fn a_golden_kept_unsettled_is_recorded_so_and_settled_again() {
        let tmp = Tmp::new("unsettled");
        let mut kept = golden("U-1", "1");
        kept.settled = false;
        kept.unsettled = Some(Unsettled {
            settle_error: "device did not settle within 60s".into(),
            cpu_pct: Some(62.0),
            foreground_cpu_pct: None,
            busiest: vec![Busiest { name: Some("diagnosticd".into()), pid: 120, cpu_pct: 41.0 }],
        });
        update(&tmp.0, |r| r.record(kept.clone())).unwrap();
        let text = std::fs::read_to_string(path(&tmp.0)).unwrap();
        assert!(text.contains("\"settled\": false") && text.contains("diagnosticd"), "{text}");
        let r = read(&tmp.0).unwrap();
        let what = |rebuild, profile| ensure(&r, None, PHONE, IOS, profile, rebuild, |_| Validity::Valid);
        assert_eq!(what(false, None), Ensure::Settle(kept.clone()));
        assert!(matches!(what(true, None), Ensure::Build { stale: Some(_) }), "`rebuild` starts afresh");
        assert!(matches!(what(false, Some("slim")), Ensure::Build { stale: Some(_) }), "so does another profile");
        let stale = ensure(&r, None, PHONE, IOS, None, false, |_| Validity::DeviceGone);
        assert!(matches!(stale, Ensure::Build { stale: Some(_) }), "and a stale one");
        // A settled one's record is what it always was, and an older record reads as settled.
        let mut r = Registry::default();
        r.record(golden("U-1", "1"));
        assert!(!String::from_utf8(r.to_bytes()).unwrap().contains("settled"));
        assert!(Registry::parse(&r.to_bytes()).unwrap().goldens[0].settled);
    }

    #[test]
    fn boot_many_refuses_a_golden() {
        let mut r = Registry::default();
        r.record(golden("G-1", "1"));
        assert!(refuse_goldens(&r, [("A-1", "farm 1"), ("A-2", "farm 2")]).is_ok());
        let e = refuse_goldens(&r, [("A-1", "farm 1"), ("G-1", "golden")]).unwrap_err();
        assert!(e.starts_with("golden (G-1) is a golden") && e.contains("clone_from"), "{e}");
    }

    #[test]
    fn clone_names_skip_taken_ones() {
        let base = default_name("iPhone 17", "iOS 27.2");
        assert_eq!(base, "simee golden iPhone 17 iOS 27.2");
        assert_eq!(
            clone_names(&base, 3, ["iPhone 17 iOS 27.2 clone 1", "IPHONE 17 IOS 27.2 CLONE 3"]),
            ["iPhone 17 iOS 27.2 clone 2", "iPhone 17 iOS 27.2 clone 4", "iPhone 17 iOS 27.2 clone 5"]
        );
        assert_eq!(clone_names("mine", 1, []), ["mine clone 1"]);
    }

    #[test]
    fn a_clone_in_flight_reads_as_cloning() {
        let tmp = Tmp::new("locks");
        assert!(!cloning(&tmp.0, "U-1"), "no lock file");
        let held = hold_for_clone(&tmp.0, "U-1").unwrap();
        let second = hold_for_clone(&tmp.0, "U-1").unwrap();
        assert!(cloning(&tmp.0, "U-1"));
        drop((held, second));
        assert!(!cloning(&tmp.0, "U-1"));
        assert!(hold_for_clone(&tmp.0, "../x").unwrap_err().contains("UDID"));
        let soon = || Instant::now() + Duration::from_secs(5);
        let _build = hold_build(&tmp.0, soon(), &|| false).unwrap();
        let _ex = hold_exclusive(&tmp.0, "U-1", soon(), &|| false).unwrap();
        assert!(cloning(&tmp.0, "U-1"), "an exclusive hold blocks too");
    }

    #[test]
    fn a_clone_lock_is_free_once_its_guard_drops_though_a_copy_stays_open() {
        let tmp = Tmp::new("locks-copy");
        let held = hold_for_clone(&tmp.0, "U-1").unwrap();
        let copy = held.try_clone().unwrap();
        drop(held);
        assert!(!cloning(&tmp.0, "U-1"), "a forked child's copy must not keep the clone lock");
        drop(copy);
    }

    #[test]
    fn the_build_lock_wait_has_a_deadline_and_honors_cancel() {
        let tmp = Tmp::new("deadline");
        let _build = hold_build(&tmp.0, Instant::now() + Duration::from_secs(5), &|| false).unwrap();
        let start = Instant::now();
        let e = hold_build(&tmp.0, Instant::now() + Duration::from_millis(250), &|| false).unwrap_err();
        assert!(e.contains("timed out") && e.contains("build lock"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(4), "it gave up at the deadline");
        let e = hold_build(&tmp.0, Instant::now() + Duration::from_secs(60), &|| true).unwrap_err();
        assert!(e.contains("canceled"), "{e}");
    }

    #[test]
    fn clone_naming_is_one_call_at_a_time_per_golden() {
        let tmp = Tmp::new("names");
        let soon = || Instant::now() + Duration::from_millis(250);
        let first = hold_names(&tmp.0, "U-1", soon(), &|| false).unwrap();
        assert!(hold_names(&tmp.0, "U-1", soon(), &|| false).unwrap_err().contains("timed out"));
        assert!(hold_names(&tmp.0, "U-2", soon(), &|| false).is_ok(), "another golden isn't held up");
        drop(first);
        assert!(hold_names(&tmp.0, "U-1", soon(), &|| false).is_ok());
    }
}
