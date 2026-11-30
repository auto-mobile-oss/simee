//! The one way simee edits a simulator launchd's `DYLD_INSERT_LIBRARIES` (#1060).
//!
//! Three features insert a library into every process a booted device starts: the network shaper,
//! the camera shim and iOS 27's CarPlayApp shim. Each adds or removes its own entry
//! ([`sim_core::dyld`]) through [`insert`] and [`remove`], holding the device's [`lock`] across the
//! read, the write and the read-back, so one feature can't drop another's library: neither by
//! replacing the whole value nor by racing it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use sim_core::dyld::{self, Owned, VAR};

/// Runs the device's own `launchctl` with `args` and `env` added: its stdout and stderr.
pub(crate) type Launchctl<'a> = dyn FnMut(&[String], &[(String, String)]) -> Result<(String, String), String> + 'a;

/// How long one device `launchctl` may run. A wedged device's `launchctl` can hang, and the
/// device's [`lock`] is held across it: past this it is killed and the call is an error, so the
/// lock comes back and the camera, CarPlay and the shaper keep working on that device.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const TIMEOUT: Duration = Duration::from_secs(5);

/// One inserted library: what it is called in messages ("the CarPlay shim") and which entries
/// are its.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Library<'a> {
    pub what: &'a str,
    pub owned: Owned<'a>,
}

/// `udid`'s lock, one per device in this process: hold it across a whole edit of the device's
/// launchd environment (the camera holds it across a whole link).
pub(crate) fn lock(udid: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    locks.entry(udid.to_owned()).or_default().clone()
}

/// Runs `f` holding `udid`'s [`lock`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn locked<T>(udid: &str, f: impl FnOnce() -> T) -> T {
    let lock = lock(udid);
    let _held = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f()
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

/// The first line of `stderr` that says dyld couldn't load an inserted library.
pub(crate) fn dyld_failure(stderr: &str) -> Option<&str> {
    stderr.lines().find(|l| l.starts_with("dyld[") || l.contains("Library not loaded"))
}

/// The device launchd's `key`. A `launchctl` that prints anything on stderr didn't answer (when
/// dyld can't load an inserted library it kills every process the device starts, `launchctl`
/// too): an error, never "unset".
pub(crate) fn getenv(launchctl: &mut Launchctl<'_>, key: &str) -> Result<String, String> {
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
/// false when it already was so. The caller holds the device's [`lock`].
pub(crate) fn insert(launchctl: &mut Launchctl<'_>, lib: Library<'_>, path: &str, vars: &[(&str, &str)]) -> Result<bool, String> {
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
    if getenv(launchctl, VAR)? != want || !vars_are(launchctl, vars)? {
        return Err(format!("launchctl setenv in the device didn't take: {}", stderr.trim()));
    }
    Ok(true)
}

/// Takes `lib`'s libraries out (every other library stays) and unsets `vars`, then reads the
/// environment back: one that still holds them is an error. True when the environment changed.
/// The caller holds the device's [`lock`].
pub(crate) fn remove(launchctl: &mut Launchctl<'_>, lib: Library<'_>, vars: &[&str]) -> Result<bool, String> {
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

/// Whether each of `vars` has its value in the device's launchd.
fn vars_are(launchctl: &mut Launchctl<'_>, vars: &[(&str, &str)]) -> Result<bool, String> {
    for (k, v) in vars {
        if getenv(launchctl, k)? != *v {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A device launchd: its environment, each call, and the library dyld refuses (if any).
    #[derive(Default)]
    pub(crate) struct Launchd {
        pub env: HashMap<String, String>,
        pub calls: Vec<Vec<String>>,
        pub refuses: Option<&'static str>,
        /// Whether `launchctl print` shows CarPlayApp running.
        pub app_running: bool,
    }

    impl Launchd {
        pub(crate) fn with_dyld(dyld: &str) -> Launchd {
            let mut d = Launchd::default();
            d.env.insert(VAR.into(), dyld.into());
            d
        }

        pub(crate) fn dyld(&self) -> &str {
            self.env.get(VAR).map_or("", String::as_str)
        }

        pub(crate) fn run(&mut self, args: &[String], env: &[(String, String)]) -> Result<(String, String), String> {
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
                ["print", _] => Ok((format!("\tstate = {}\n", if self.app_running { "running" } else { "not running" }), String::new())),
                other => panic!("launchctl {other:?}"),
            }
        }

        /// The calls that changed the environment.
        pub(crate) fn writes(&self) -> Vec<String> {
            self.calls.iter().filter(|c| c[0] == "setenv" || c[0] == "unsetenv").map(|c| c.join(" ")).collect()
        }
    }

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
        assert!(insert(&mut launchctl, CAMERA, CAM, &[]).expect_err("ignored").contains("didn't take"));
        let e = remove(&mut launchctl, CARPLAY, &[]).expect_err("ignored");
        assert!(e.contains("the CarPlay shim is still"), "{e}");
    }

    #[test]
    fn a_launchctl_that_times_out_is_an_error_and_releases_the_lock() {
        // What `Device::exec_within` gives a launchctl that hung past TIMEOUT.
        let mut launchctl = |_: &[String], _: &[(String, String)]| Err("exec failed: launchctl didn't finish in 5s".to_owned());
        let e = locked("T", || insert(&mut launchctl, CAMERA, CAM, &[])).expect_err("timed out");
        assert!(e.contains("didn't finish"), "{e}");
        assert!(lock("T").try_lock().is_ok(), "the lock came back");
    }

    #[test]
    fn one_lock_per_device() {
        let a = lock("A");
        assert!(Arc::ptr_eq(&a, &lock("A")) && !Arc::ptr_eq(&a, &lock("B")));
        assert_eq!(locked("A", || 7), 7);
    }
}
