//! The one way simee edits a simulator launchd's `DYLD_INSERT_LIBRARIES` (#1060).
//!
//! Three features insert a library into every process a booted device starts: the network shaper,
//! the camera shim and iOS 27's CarPlayApp shim. Each adds or removes its own entry
//! ([`sim_core::dyld`]) through [`insert`] and [`remove`], holding the device's lock ([`hold`]) across the
//! read, the write and the read-back, so one feature can't drop another's library: neither by
//! replacing the whole value nor by racing it.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use sim_core::dyld::{self, Owned, VAR};

/// Runs the device's own `launchctl` with `args` and `env` added: its stdout and stderr.
pub type Launchctl<'a> = dyn FnMut(&[String], &[(String, String)]) -> Result<(String, String), String> + 'a;

/// How long one device `launchctl` may run. A wedged device's `launchctl` can hang, and the
/// device's lock ([`hold`]) is held across it: past this it is killed and the call is an error, so the
/// lock comes back and the camera, CarPlay and the shaper keep working on that device.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// One inserted library: what it is called in messages ("the CarPlay shim") and which entries
/// are its.
#[derive(Clone, Copy, Debug)]
pub struct Library<'a> {
    pub what: &'a str,
    pub owned: Owned<'a>,
}

/// `udid`'s in-process lock, one per device: the half of [`hold`] that serializes threads.
fn lock(udid: &str) -> &'static Mutex<()> {
    static LOCKS: OnceLock<Mutex<HashMap<String, &'static Mutex<()>>>> = OnceLock::new();
    let mut locks = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // One small allocation per device this process ever edits.
    locks.entry(udid.to_owned()).or_insert_with(|| Box::leak(Box::default()))
}

/// The file whose `flock` serializes simee processes editing one device's launchd environment.
fn lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join("simee").join("launchd-env.lock")
}

/// The device's launchd environment lock: held across a whole edit (the camera holds it across a
/// whole link), it keeps one feature from dropping another's library by racing it. It is two
/// locks: a per-device mutex for this process's threads, and an `flock` on a file in the device's
/// data directory for other simee processes (another build of the shim, say, whose prune would
/// otherwise delete a library this process just inserted). Released on drop.
#[derive(Debug)]
pub struct Held {
    _file: File,
    _threads: MutexGuard<'static, ()>,
}

/// Takes `udid`'s lock ([`Held`]), waiting for another thread or process that holds it. `data_dir`
/// is the device's data directory. Every holder is bounded by [`TIMEOUT`] per `launchctl` call.
pub fn hold(udid: &str, data_dir: &Path) -> Result<Held, String> {
    let threads = lock(udid).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = lock_path(data_dir);
    let fail = |e: std::io::Error| format!("locking the device's launchd environment ({}): {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(fail)?;
    file.lock().map_err(fail)?;
    Ok(Held { _file: file, _threads: threads })
}

/// Runs `f` holding `udid`'s lock ([`hold`]).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn locked<T>(udid: &str, data_dir: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _held = hold(udid, data_dir)?;
    f()
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

/// The first line of `stderr` that says dyld couldn't load an inserted library.
pub fn dyld_failure(stderr: &str) -> Option<&str> {
    stderr.lines().find(|l| l.starts_with("dyld[") || l.contains("Library not loaded"))
}

/// The device launchd's `key`. A `launchctl` that prints anything on stderr didn't answer (when
/// dyld can't load an inserted library it kills every process the device starts, `launchctl`
/// too): an error, never "unset".
pub fn getenv(launchctl: &mut Launchctl<'_>, key: &str) -> Result<String, String> {
    let (out, stderr) = launchctl(&strings(&["getenv", key]), &[])?;
    let stderr = stderr.trim();
    if stderr.is_empty() {
        return Ok(out.trim().to_owned());
    }
    Err(match dyld_failure(stderr) {
        Some(line) => format!(
            "the device's {VAR} holds a library dyld can't load ({line}), so none of its processes start: reboot it \
             (`simee shutdown`, then `simee boot`)"
        ),
        None => format!("launchctl getenv {key} in the device failed: {stderr}"),
    })
}

/// Puts `path` in for `lib` (another build of it is replaced in place, every other library stays)
/// and sets `vars` beside it, in one `setenv`. The library must load first: one dyld can't load
/// would stop every process the device starts, `launchctl` too. True when the environment changed;
/// false when it already was so. The caller holds the device's lock ([`hold`]).
pub fn insert(launchctl: &mut Launchctl<'_>, lib: Library<'_>, path: &str, vars: &[(&str, &str)]) -> Result<bool, String> {
    if path.contains([':', '\n', '\r', '\0']) {
        return Err(format!("{}'s path {path} has a character {VAR} can't hold", lib.what));
    }
    let current = getenv(launchctl, VAR)?;
    let want = dyld::with(&current, lib.owned, Some(path));
    if want == current && vars_are(launchctl, vars)? {
        return Ok(false);
    }
    let pairs: Vec<(String, String)> =
        std::iter::once((VAR, want.as_str())).chain(vars.iter().copied()).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    let (_, stderr) = launchctl(&strings(&["getenv", VAR]), &pairs)?;
    if let Some(line) = dyld_failure(&stderr) {
        return Err(format!("{} doesn't load on this device's runtime (nothing was injected): {}", lib.what, line.trim()));
    }
    let args: Vec<String> = std::iter::once("setenv".to_owned()).chain(pairs.into_iter().flat_map(|(k, v)| [k, v])).collect();
    let (_, stderr) = launchctl(&args, &[])?;
    // `exec` reports no exit status: read the environment back.
    let now = getenv(launchctl, VAR)?;
    if now != want && now == current && stderr.trim().is_empty() {
        // Seen on iOS 27.2 with a launchd that was started with the variable set (#5299).
        return Err(format!(
            "the device's launchd didn't take the change to {VAR}, as one booted by `network_shape {{inject: \"boot\"}}` doesn't, so \
             {} can't be inserted: reboot the device (`shutdown`, then `boot`) and try again",
            lib.what
        ));
    }
    if now != want || !vars_are(launchctl, vars)? {
        return Err(format!("launchctl setenv in the device didn't take: {}", stderr.trim()));
    }
    Ok(true)
}

/// Takes `lib`'s libraries out (every other library stays) and unsets `vars`, then reads the
/// environment back: one that still holds them is an error. True when the environment changed.
/// The caller holds the device's lock ([`hold`]).
pub fn remove(launchctl: &mut Launchctl<'_>, lib: Library<'_>, vars: &[&str]) -> Result<bool, String> {
    let current = getenv(launchctl, VAR)?;
    let rest = dyld::with(&current, lib.owned, None);
    let mut changed = false;
    if rest != current {
        let args = if rest.is_empty() { strings(&["unsetenv", VAR]) } else { strings(&["setenv", VAR, &rest]) };
        launchctl(&args, &[])?;
        changed = true;
    }
    for var in vars {
        if !getenv(launchctl, var)?.is_empty() {
            launchctl(&strings(&["unsetenv", var]), &[])?;
            changed = true;
        }
    }
    if changed {
        let mut left = dyld::holds(&getenv(launchctl, VAR)?, lib.owned);
        for var in vars {
            left |= !getenv(launchctl, var)?.is_empty();
        }
        if left {
            return Err(format!("{} is still in the device's launchd environment after launchctl removed it", lib.what));
        }
    }
    Ok(changed)
}

/// Copies the built library `built` to `<data_dir>/simee/<prefix><hash>/<name>`, the path the device
/// inserts: a rebuild or a cleared cache can't leave launchd inserting a library that is gone (dyld
/// would then stop every process the device starts). `what` names it in errors.
pub fn stage(data_dir: &Path, built: &Path, prefix: &str, name: &str, what: &str) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let bytes = std::fs::read(built).map_err(|e| format!("reading {}: {e}", built.display()))?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    let dir = data_dir.join("simee").join(format!("{prefix}{:016x}", hasher.finish()));
    let staged = dir.join(name);
    let text = staged.display().to_string();
    if text.contains([':', '\n', '\r', '\0']) {
        return Err(format!("{what}'s path {text} has a character {VAR} can't hold"));
    }
    if std::fs::read(&staged).is_ok_and(|b| b == bytes) {
        return Ok(staged);
    }
    let fail = |e: std::io::Error| format!("staging {what} in {}: {e}", dir.display());
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(fail)?;
    std::fs::rename(&tmp, &staged).map_err(fail)?;
    Ok(staged)
}

/// Removes the staged builds under `<data_dir>/simee/` whose directory name starts with `prefix`,
/// other than `keep`'s directory and any the device's launchd still inserts a library from. The
/// caller holds the device's lock ([`hold`]), once `keep` is inserted. It reads
/// `DYLD_INSERT_LIBRARIES` right before it deletes, because another simee process (another build
/// of the shim) may have put its own build in since, and deleting a build launchd inserts stops
/// every process the device starts until a reboot. A launchd it can't read prunes nothing.
pub fn prune_staged(launchctl: &mut Launchctl<'_>, data_dir: &Path, keep: &Path, prefix: &str) {
    let Some(keep) = keep.parent().and_then(Path::file_name) else { return };
    let Ok(inserted) = getenv(launchctl, VAR) else { return };
    let Ok(entries) = std::fs::read_dir(data_dir.join("simee")) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let dir = entry.path();
        let in_use = inserted.split(':').any(|lib| Path::new(lib).starts_with(&dir));
        if name != keep && !in_use && name.to_string_lossy().starts_with(prefix) {
            std::fs::remove_dir_all(dir).ok();
        }
    }
}

/// Whether each of `vars` has its value in the device's launchd.
fn vars_are(launchctl: &mut Launchctl<'_>, vars: &[(&str, &str)]) -> Result<bool, String> {
    for (k, v) in vars {
        if getenv(launchctl, k)? != *v {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A fake device launchd, for `simee-api`'s tests of the shims that insert libraries.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    /// A device launchd: its environment, each call, and the library dyld refuses (if any).
    #[derive(Default)]
    pub struct Launchd {
        pub env: HashMap<String, String>,
        pub calls: Vec<Vec<String>>,
        pub refuses: Option<&'static str>,
        /// Whether `launchctl print` shows CarPlayApp running.
        pub app_running: bool,
        /// Whether `launchctl print` fails.
        pub fails_print: bool,
        /// The running process's pid.
        pub pid: u32,
        /// Whether `launchctl kill` is refused: it says so and kills nothing.
        pub refuses_kill: bool,
        /// Whether launchd starts CarPlayApp again after a kill (CarPlay is enabled: keep-alive).
        pub keep_alive: bool,
        /// Whether `launchctl kickstart` starts CarPlayApp.
        pub kickstarts: bool,
    }

    impl Launchd {
        pub fn with_dyld(dyld: &str) -> Launchd {
            let mut d = Launchd::default();
            d.env.insert(VAR.into(), dyld.into());
            d
        }

        pub fn dyld(&self) -> &str {
            self.env.get(VAR).map_or("", String::as_str)
        }

        pub fn run(&mut self, args: &[String], env: &[(String, String)]) -> Result<(String, String), String> {
            self.calls.push(args.to_vec());
            if !env.is_empty() {
                let refused = self.refuses.is_some_and(|r| env.iter().any(|(_, v)| v.contains(r)));
                return Ok((String::new(), if refused { "dyld[42]: Library not loaded: shim\n".into() } else { String::new() }));
            }
            match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["getenv", k] => Ok((format!("{}\n", self.env.get(*k).map_or("", String::as_str)), String::new())),
                ["setenv", pairs @ ..] => {
                    for kv in pairs.chunks(2) {
                        self.env.insert(kv[0].to_owned(), kv[1].to_owned());
                    }
                    Ok(Default::default())
                }
                ["unsetenv", k] => {
                    self.env.remove(*k);
                    Ok(Default::default())
                }
                ["kickstart", "-k", _] => Ok(Default::default()),
                ["kill", "SIGKILL", _] if self.refuses_kill => Ok((String::new(), "Operation not permitted while SIP is engaged\n".into())),
                ["kill", "SIGKILL", _] => {
                    self.app_running = self.keep_alive;
                    self.pid += 1;
                    Ok(Default::default())
                }
                ["kickstart", _] => {
                    self.app_running = self.kickstarts;
                    Ok(Default::default())
                }
                ["print", _] if self.fails_print => Err("launchctl print: no answer".into()),
                ["print", _] if self.app_running => {
                    Ok((format!("\tstate = running\n\tpid = {}\n\tjob state = running\n", self.pid), String::new()))
                }
                ["print", _] => Ok(("\tstate = not running\n\tjob state = exited\n".to_owned(), String::new())),
                other => panic!("launchctl {other:?}"),
            }
        }

        /// The calls that changed the environment.
        pub fn writes(&self) -> Vec<String> {
            self.calls.iter().filter(|c| c[0] == "setenv" || c[0] == "unsetenv").map(|c| c.join(" ")).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Launchd;
    use super::*;

    const CARPLAY: Library = Library { what: "the CarPlay shim", owned: Owned::Name("libsimee-carplay.dylib") };
    const CAMERA: Library = Library { what: "the iOS camera shim", owned: Owned::Name("libsimee-camera.dylib") };
    const SHAPER: Library = Library { what: "the network shaper", owned: Owned::Build { prefix: "netshape-", suffix: ".dylib" } };
    const CP: &str = "/d/simee/carplay-1/libsimee-carplay.dylib";
    const CAM: &str = "/d/simee/camera-1/libsimee-camera.dylib";
    const NET: &str = "/cache/netshape-00ff.dylib";

    fn ins(d: &mut Launchd, lib: Library<'_>, path: &str, vars: &[(&str, &str)]) -> Result<bool, String> {
        insert(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), lib, path, vars)
    }

    fn rm(d: &mut Launchd, lib: Library<'_>, vars: &[&str]) -> Result<bool, String> {
        remove(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), lib, vars)
    }

    #[test]
    fn three_features_share_the_variable_and_each_keeps_its_entry() {
        let mut d = Launchd::default();
        assert_eq!(ins(&mut d, CARPLAY, CP, &[]), Ok(true));
        assert_eq!(ins(&mut d, SHAPER, NET, &[("SIMEE_NETSHAPE", "/p.json")]), Ok(true));
        assert_eq!(ins(&mut d, CAMERA, CAM, &[("SIMEE_CAMERA_SOCKET", "/s.sock")]), Ok(true));
        assert_eq!(d.dyld(), format!("{CP}:{NET}:{CAM}"));
        // network_clear: the shims stay.
        assert_eq!(rm(&mut d, SHAPER, &["SIMEE_NETSHAPE"]), Ok(true));
        assert_eq!(d.dyld(), format!("{CP}:{CAM}"));
        assert!(!d.env.contains_key("SIMEE_NETSHAPE") && d.env.contains_key("SIMEE_CAMERA_SOCKET"));
        assert_eq!(rm(&mut d, CARPLAY, &[]), Ok(true));
        assert_eq!(rm(&mut d, CAMERA, &["SIMEE_CAMERA_SOCKET"]), Ok(true));
        assert!(d.env.is_empty(), "{:?}", d.env);
        assert!(d.writes().last().expect("a write").starts_with("unset"));
    }

    #[test]
    fn what_is_already_there_writes_nothing() {
        let mut d = Launchd::with_dyld(&format!("{CP}:{NET}"));
        d.env.insert("SIMEE_NETSHAPE".into(), "/p.json".into());
        assert_eq!(ins(&mut d, SHAPER, NET, &[("SIMEE_NETSHAPE", "/p.json")]), Ok(false));
        assert_eq!(ins(&mut d, CARPLAY, CP, &[]), Ok(false));
        assert_eq!(rm(&mut d, CAMERA, &["SIMEE_CAMERA_SOCKET"]), Ok(false));
        assert!(d.writes().is_empty(), "{:?}", d.writes());
        // A changed variable alone is written, beside the unchanged list, in one setenv.
        assert_eq!(ins(&mut d, SHAPER, NET, &[("SIMEE_NETSHAPE", "/q.json")]), Ok(true));
        assert_eq!(d.writes(), [format!("setenv {VAR} {CP}:{NET} SIMEE_NETSHAPE /q.json")]);
    }

    #[test]
    fn a_library_dyld_refuses_is_never_inserted() {
        let mut d = Launchd { refuses: Some("carplay"), ..Launchd::with_dyld(NET) };
        let e = ins(&mut d, CARPLAY, CP, &[]).expect_err("refused");
        assert!(e.starts_with("the CarPlay shim doesn't load") && e.contains("Library not loaded"), "{e}");
        assert_eq!(d.dyld(), NET);
        assert!(d.writes().is_empty());
        assert!(ins(&mut d, CARPLAY, "/a:b/libsimee-carplay.dylib", &[]).expect_err("colon").contains("can't hold"));
    }

    #[test]
    fn a_launchctl_that_does_not_answer_is_an_error_not_unset() {
        let mut launchctl =
            |_: &[String], _: &[(String, String)]| Ok((String::new(), "dyld[1]: Library not loaded: /gone.dylib".to_owned()));
        let e = remove(&mut launchctl, CAMERA, &[]).expect_err("no answer");
        assert!(e.contains("reboot it"), "{e}");
        let mut launchctl = |_: &[String], _: &[(String, String)]| Ok((String::new(), "boom".to_owned()));
        assert!(insert(&mut launchctl, CAMERA, CAM, &[]).expect_err("no answer").contains("failed: boom"));
    }

    #[test]
    fn a_write_that_does_not_take_is_an_error() {
        // A launchd that ignores setenv and unsetenv.
        let env = format!("{CP}\n");
        let mut launchctl =
            |a: &[String], _: &[(String, String)]| Ok((if a[0] == "getenv" { env.clone() } else { String::new() }, String::new()));
        let e = insert(&mut launchctl, CAMERA, CAM, &[]).expect_err("ignored");
        assert!(e.contains("didn't take") && e.contains("the iOS camera shim") && e.contains("reboot"), "{e}");
        let e = remove(&mut launchctl, CARPLAY, &[]).expect_err("ignored");
        assert!(e.contains("the CarPlay shim is still"), "{e}");
    }

    #[test]
    fn a_launchctl_that_times_out_is_an_error_and_releases_the_lock() {
        let dir = scratch("timeout");
        // What `Device::exec_within` gives a launchctl that hung past TIMEOUT.
        let mut launchctl = |_: &[String], _: &[(String, String)]| Err("exec failed: launchctl didn't finish in 5s".to_owned());
        let e = locked("T", &dir, || insert(&mut launchctl, CAMERA, CAM, &[])).expect_err("timed out");
        assert!(e.contains("didn't finish"), "{e}");
        assert!(lock("T").try_lock().is_ok(), "the thread lock came back");
        // Another test's child, forked in the moment the lock was held, keeps a copy of it until it
        // execs (#4716): wait for the lock, but not forever.
        let file = File::open(lock_path(&dir)).expect("lock file");
        let give_up = std::time::Instant::now() + Duration::from_secs(10);
        while file.try_lock().is_err() {
            assert!(std::time::Instant::now() < give_up, "the file lock came back");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    fn scratch(name: &str) -> sim_core::scratch::Scratch {
        let dir = sim_core::scratch::Scratch::new(&format!("simee-launchd-env-{name}"));
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn one_lock_per_device() {
        let (a, b) = (scratch("a"), scratch("b"));
        assert!(std::ptr::eq(lock("A"), lock("A")) && !std::ptr::eq(lock("A"), lock("B")));
        assert_eq!(locked("A", &a, || Ok(7)), Ok(7));
        // Another device's lock is free while this one is held.
        let held = hold("A", &a).expect("held");
        assert!(lock("A").try_lock().is_err());
        drop(hold("B", &b).expect("another device"));
        drop(held);
        assert!(lock("A").try_lock().is_ok());
        std::fs::remove_dir_all(&a).ok();
        std::fs::remove_dir_all(&b).ok();
    }

    /// Two simee processes share no mutex: the file lock alone must keep them apart. Two
    /// independent opens of the lock file stand in for them (flock belongs to the open file).
    #[test]
    fn a_second_process_waits_for_the_file_lock() {
        let dir = scratch("flock");
        let held = hold("F", &dir).expect("held");
        let other = File::options().write(true).open(lock_path(&dir)).expect("another process's open");
        assert!(matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)), "the file is locked while held");
        // A waiter in "another process" (a thread past the mutex it wouldn't share) gets in on release.
        let waiter = std::thread::spawn({
            let path = lock_path(&dir);
            move || {
                let f = File::options().write(true).open(path).expect("open");
                f.lock().expect("lock");
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiter.is_finished(), "still waiting");
        drop(held);
        waiter.join().expect("waiter");
        assert!(hold("F", &dir).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    // `DYLD_INSERT_LIBRARIES` is a `:`-separated list of unix paths: a drive letter would split.
    #[cfg(unix)]
    #[test]
    fn prune_keeps_what_launchd_inserts_and_prunes_nothing_when_it_cannot_read() {
        let dir = scratch("prune");
        let make = |n: &str| {
            let d = dir.join("simee").join(n);
            std::fs::create_dir_all(&d).expect("dir");
            d
        };
        let (ours, theirs, gone, other) = (make("camera-1"), make("camera-2"), make("camera-3"), make("carplay-1"));
        let mut d = Launchd::with_dyld(&format!("/c/netshape-00ff.dylib:{}", theirs.join("lib.dylib").display()));
        let mut run = |a: &[String], e: &[(String, String)]| d.run(a, e);
        prune_staged(&mut |a, e| run(a, e), &dir, &ours.join("lib.dylib"), "camera-");
        assert!(ours.is_dir() && theirs.is_dir() && other.is_dir() && !gone.exists());
        let gone = make("camera-3");
        prune_staged(&mut |_, _| Ok((String::new(), "boom".to_owned())), &dir, &ours.join("lib.dylib"), "camera-");
        assert!(gone.is_dir());
        std::fs::remove_dir_all(&dir).ok();
    }
}
