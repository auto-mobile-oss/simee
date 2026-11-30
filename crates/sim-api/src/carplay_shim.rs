//! The CarPlayApp shim for iOS 27 runtimes (#831): a workaround for an Apple bug.
//!
//! iOS 27's CarPlayApp calls `-[CARSession appearancePreference]`, which the runtime's CarKit
//! lacks, and crashes on every connect, so the car display stays black. `native/carplay_shim.c`
//! adds the method (returning 0) where the class lacks it. `carplay on` builds it with the
//! simulator SDK (cached by source hash, as the network shaper is), copies it to a stable path in
//! the device's data directory, puts it in the device launchd's `DYLD_INSERT_LIBRARIES` (keeping any
//! other inserted library) before the car display attaches, so CarPlayApp starts with it; `carplay off` takes it out again. Every process
//! started while it is in launchd's environment loads it, and it returns at once outside CarPlayApp.

use std::path::{Path, PathBuf};

use sim_core::carplay::{CARPLAY_APP_JOB, SHIM_NAME};

/// The shim's C source, compiled on demand.
pub(crate) const SOURCE: &str = include_str!("../native/carplay_shim.c");
/// The cache name its builds get (`sim_netshape::c_dylib`).
pub(crate) const BUILD_NAME: &str = "carplay_shim";
/// What the build links: the Objective-C runtime only.
pub(crate) const BUILD_FLAGS: &[&str] = &["-lobjc"];

const DYLD_INSERT: &str = "DYLD_INSERT_LIBRARIES";

/// Runs the device's own `launchctl` with `args` and `env` added: its stdout and stderr.
pub(crate) type Launchctl<'a> = dyn FnMut(&[String], &[(String, String)]) -> Result<(String, String), String> + 'a;

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

/// Copies the built shim to `<data>/simee/carplay-<hash>/libsimee-carplay.dylib`, the path the
/// device inserts: a rebuild or a cleared cache can't leave launchd inserting a library that is gone
/// (dyld would then stop every process the device starts).
pub(crate) fn stage(data_dir: &Path, built: &Path) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let bytes = std::fs::read(built).map_err(|e| format!("reading {}: {e}", built.display()))?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    let dir = data_dir.join("simee").join(format!("carplay-{:016x}", hasher.finish()));
    let staged = dir.join(SHIM_NAME);
    let text = staged.display().to_string();
    if text.contains([':', '\n', '\r', '\0']) {
        return Err(format!("the CarPlay shim's path {text} has a character DYLD_INSERT_LIBRARIES can't hold"));
    }
    if std::fs::read(&staged).is_ok_and(|b| b == bytes) {
        return Ok(staged);
    }
    let fail = |e: std::io::Error| format!("staging the CarPlay shim in {}: {e}", dir.display());
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let tmp = dir.join(format!(".{SHIM_NAME}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(fail)?;
    std::fs::rename(&tmp, &staged).map_err(fail)?;
    Ok(staged)
}

/// The device launchd's `DYLD_INSERT_LIBRARIES`. A `launchctl` that prints on stderr didn't answer
/// (dyld kills every process when an inserted library can't load): an error, never "unset".
fn inserted(launchctl: &mut Launchctl<'_>) -> Result<String, String> {
    let (out, stderr) = launchctl(&strings(&["getenv", DYLD_INSERT]), &[])?;
    match stderr.trim() {
        "" => Ok(out.trim().to_owned()),
        stderr => Err(format!("launchctl getenv {DYLD_INSERT} in the device failed: {stderr}")),
    }
}

/// Inserts `shim` into processes the device starts from now on. `carplay on` calls this before it
/// attaches the car display, so the CarPlayApp the attach launches loads the shim: attaching first
/// let that launch crash ("CarPlay quit unexpectedly") before the shim went in. A CarPlayApp already
/// running without the shim is restarted. The shim must load first: one dyld can't load would stop
/// every process the device starts.
pub(crate) fn inject(launchctl: &mut Launchctl<'_>, shim: &Path) -> Result<(), String> {
    let current = inserted(launchctl)?;
    let want = sim_core::carplay::dyld_insert_with(&current, SHIM_NAME, Some(&shim.display().to_string()));
    let changed = want != current;
    if changed {
        let (_, stderr) = launchctl(&strings(&["getenv", DYLD_INSERT]), &[(DYLD_INSERT.to_owned(), want.clone())])?;
        if let Some(line) = crate::camera::dyld_failure(&stderr) {
            return Err(format!("the CarPlay shim doesn't load on this device's runtime (nothing was injected): {}", line.trim()));
        }
        let (_, stderr) = launchctl(&strings(&["setenv", DYLD_INSERT, &want]), &[])?;
        if inserted(launchctl)? != want {
            return Err(format!("launchctl setenv in the device didn't take: {}", stderr.trim()));
        }
    }
    // A CarPlayApp started before the shim went in runs without it: `-k` restarts it. One not
    // running is left alone (the display's attach launches it, with the shim).
    if changed && carplay_app_running(launchctl)? {
        launchctl(&strings(&["kickstart", "-k", &format!("system/{CARPLAY_APP_JOB}")]), &[])?;
    }
    Ok(())
}

/// Whether the device's CarPlayApp job has a running process (`launchctl print` says
/// `state = running`); a job launchd doesn't know isn't running.
fn carplay_app_running(launchctl: &mut Launchctl<'_>) -> Result<bool, String> {
    let (out, _) = launchctl(&strings(&["print", &format!("system/{CARPLAY_APP_JOB}")]), &[])?;
    Ok(out.lines().any(|l| l.trim() == "state = running"))
}

/// Takes the shim out of the device launchd's environment (another inserted library stays).
pub(crate) fn uninject(launchctl: &mut Launchctl<'_>) -> Result<(), String> {
    let current = inserted(launchctl)?;
    let rest = sim_core::carplay::dyld_insert_with(&current, SHIM_NAME, None);
    if rest == current {
        return Ok(());
    }
    let args = if rest.is_empty() { strings(&["unsetenv", DYLD_INSERT]) } else { strings(&["setenv", DYLD_INSERT, &rest]) };
    launchctl(&args, &[])?;
    if inserted(launchctl)? != rest {
        return Err("the CarPlay shim is still in the device's launchd environment after launchctl removed it".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device launchd: its `DYLD_INSERT_LIBRARIES`, each call, and whether dyld refuses the shim.
    #[derive(Default)]
    struct Launchd {
        dyld: String,
        calls: Vec<Vec<String>>,
        shim_fails: bool,
        app_running: bool,
    }

    impl Launchd {
        fn run(&mut self, args: &[String], env: &[(String, String)]) -> Result<(String, String), String> {
            self.calls.push(args.to_vec());
            if !env.is_empty() {
                let refused = self.shim_fails && env.iter().any(|(_, v)| v.contains(SHIM_NAME));
                return Ok((String::new(), if refused { "dyld[42]: Library not loaded: shim\n".into() } else { String::new() }));
            }
            match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["getenv", _] => Ok((format!("{}\n", self.dyld), String::new())),
                ["setenv", _, v] => {
                    self.dyld = (*v).to_owned();
                    Ok(Default::default())
                }
                ["unsetenv", _] => {
                    self.dyld.clear();
                    Ok(Default::default())
                }
                ["kickstart", "-k", _] => Ok(Default::default()),
                ["print", _] => Ok((format!("\tstate = {}\n", if self.app_running { "running" } else { "not running" }), String::new())),
                other => panic!("launchctl {other:?}"),
            }
        }
    }

    const SHIM: &str = "/data/simee/carplay-1/libsimee-carplay.dylib";

    #[test]
    fn inject_keeps_other_libraries_and_restarts_only_a_running_carplayapp() {
        let kicked = |d: &Launchd| d.calls.iter().any(|c| c[0] == "kickstart");
        // Not running (the attach that follows launches it): set, no restart, so no crash.
        let mut d = Launchd { dyld: "/data/simee/camera-1/libsimee-camera.dylib".into(), ..Default::default() };
        inject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new(SHIM)).expect("inject");
        assert_eq!(d.dyld, format!("/data/simee/camera-1/libsimee-camera.dylib:{SHIM}"));
        assert!(!kicked(&d), "{:?}", d.calls);
        // Already in: nothing set, nothing restarted, even with CarPlayApp running (it has the shim).
        d.calls.clear();
        d.app_running = true;
        inject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new(SHIM)).expect("again");
        assert!(!d.calls.iter().any(|c| c[0] == "setenv") && !kicked(&d), "{:?}", d.calls);
        // A CarPlayApp running from before the shim went in is restarted with it.
        let mut d = Launchd { app_running: true, ..Default::default() };
        inject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new(SHIM)).expect("running");
        assert_eq!(d.calls.last().expect("kickstart"), &strings(&["kickstart", "-k", "system/com.apple.CarPlayApp"]));
        uninject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("uninject");
        assert_eq!(d.dyld, "");
    }

    #[test]
    fn uninject_unsets_an_environment_of_the_shim_alone_and_skips_one_without_it() {
        let mut d = Launchd { dyld: SHIM.into(), ..Default::default() };
        uninject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("uninject");
        assert_eq!(d.dyld, "");
        assert!(d.calls.iter().any(|c| c[0] == "unsetenv"));
        d.calls.clear();
        uninject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("nothing to do");
        assert_eq!(d.calls, vec![strings(&["getenv", DYLD_INSERT])]);
    }

    #[test]
    fn a_shim_dyld_refuses_is_never_injected() {
        let mut d = Launchd { shim_fails: true, ..Default::default() };
        let e = inject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new(SHIM)).expect_err("refused");
        assert!(e.contains("doesn't load") && e.contains("Library not loaded"), "{e}");
        assert_eq!(d.dyld, "");
        assert!(!d.calls.iter().any(|c| c[0] == "setenv" || c[0] == "kickstart"));
    }

    // The staged path is the device's (a unix path); a Windows temp dir's `C:` is refused by design.
    #[cfg(unix)]
    #[test]
    fn stage_copies_to_a_stable_path_once() {
        let dir = std::env::temp_dir().join(format!("simee-carplay-stage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let built = dir.join("carplay_shim-0123.dylib");
        std::fs::write(&built, b"shim").expect("write");
        let staged = stage(&dir, &built).expect("stage");
        assert_eq!(staged.file_name().and_then(|n| n.to_str()), Some(SHIM_NAME));
        assert!(staged.starts_with(dir.join("simee")));
        assert_eq!(std::fs::read(&staged).expect("read"), b"shim");
        assert_eq!(stage(&dir, &built).expect("again"), staged);
        std::fs::write(&built, b"shim 2").expect("rebuild");
        assert_ne!(stage(&dir, &built).expect("rebuilt"), staged);
        std::fs::remove_dir_all(&dir).ok();
    }
}
