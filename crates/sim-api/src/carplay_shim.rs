//! The CarPlayApp shim for iOS 27 runtimes (#831): a workaround for an Apple bug.
//!
//! iOS 27's CarPlayApp calls `-[CARSession appearancePreference]`, which the runtime's CarKit
//! lacks, and crashes on every connect, so the car display stays black. `native/carplay_shim.c`
//! adds the method (returning 0) where the class lacks it. `carplay on` builds it with the
//! simulator SDK (cached by source hash, as the network shaper is), copies it to a stable path in
//! the device's data directory, puts it in the device launchd's `DYLD_INSERT_LIBRARIES` (keeping any
//! other inserted library) before the car display attaches, so CarPlayApp starts with it; `carplay off` stops CarPlayApp and takes it out again. Every process
//! started while it is in launchd's environment loads it, and it returns at once outside CarPlayApp.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sim_core::carplay::{CARPLAY_APP_JOB, SHIM_NAME};

use crate::launchd_env::{Launchctl, Library};

/// The shim's C source, compiled on demand.
pub(crate) const SOURCE: &str = include_str!("../native/carplay_shim.c");
/// The cache name its builds get (`sim_netshape::c_dylib`).
pub(crate) const BUILD_NAME: &str = "carplay_shim";
/// What the build links: the Objective-C runtime only.
pub(crate) const BUILD_FLAGS: &[&str] = &["-lobjc"];

/// The shim in launchd's `DYLD_INSERT_LIBRARIES`: any staged build of it, by file name.
const LIBRARY: Library = Library { what: "the CarPlay shim", owned: sim_core::dyld::Owned::Name(SHIM_NAME) };

/// The prefix of a staged build's directory in `<data>/simee/`.
const STAGED_PREFIX: &str = "carplay-";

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
    let dir = data_dir.join("simee").join(format!("{STAGED_PREFIX}{:016x}", hasher.finish()));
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

/// Removes the staged builds of the shim other than `keep`'s and any the device's launchd still
/// inserts ([`crate::launchd_env::prune_staged`]). Call it holding the device's lock
/// ([`crate::launchd_env::hold`]), once `keep` is inserted.
pub(crate) fn prune(launchctl: &mut Launchctl<'_>, data_dir: &Path, keep: &Path) {
    crate::launchd_env::prune_staged(launchctl, data_dir, keep, STAGED_PREFIX);
}

/// Inserts `shim` into processes the device starts from now on (every other inserted library
/// stays: [`crate::launchd_env::insert`]). `carplay on` calls this before it attaches the car
/// display, so the CarPlayApp the attach launches loads the shim: attaching first let that launch
/// crash ("CarPlay quit unexpectedly") before the shim went in. A CarPlayApp already running
/// without the shim is stopped ([`stop_app`]) and the attach launches it again, with the shim (a
/// `kickstart` right after the kill blocked past launchctl's timeout); one not running is left
/// alone. The caller holds the device's [`crate::launchd_env::hold`].
pub(crate) fn inject(launchctl: &mut Launchctl<'_>, shim: &Path) -> Result<(), String> {
    let changed = crate::launchd_env::insert(launchctl, LIBRARY, &shim.display().to_string(), &[])?;
    if changed {
        stop_app(launchctl)?;
    }
    Ok(())
}

/// How long a SIGKILL gets to take effect before `launchctl kill` counts as refused.
const KILL_WAIT: Duration = Duration::from_secs(3);
/// How long CarPlayApp gets to be running again after a restart: launchd starts it itself while
/// CarPlay is enabled (seen within a second on iOS 27.2), and the attach's `enableCarPlay:` starts
/// it otherwise; past this `carplay on` starts it with `kickstart` and waits once more.
const RESTART_WAIT: Duration = Duration::from_secs(12);
const POLL: Duration = Duration::from_millis(200);

/// Stops a running CarPlayApp with SIGKILL; returns whether one was running. iOS 27.2's CarPlayApp
/// ignores SIGTERM (still running 30 s after one, its display detached and CarPlay disabled), so
/// launchd's own stop (`kickstart -k`, or the device shutting down) kills it after the job's 3 s
/// exit timeout and the host writes a CarPlay crash report (`XPC_EXIT_REASON_SIGTERM_TIMEOUT`,
/// #1084). A SIGKILL sent directly writes none. `launchctl` reports no exit status here, so a
/// refused kill (the job unknown, the signal not allowed) is found out from the job: the process
/// must be gone, or replaced by one launchd started (CarPlayApp is kept alive while CarPlay is
/// enabled), within [`KILL_WAIT`]; otherwise the error carries what `launchctl kill` said (#1180).
fn stop_app(launchctl: &mut Launchctl<'_>) -> Result<bool, String> {
    stop_app_within(launchctl, KILL_WAIT)
}

fn stop_app_within(launchctl: &mut Launchctl<'_>, wait: Duration) -> Result<bool, String> {
    let before = carplay_app(launchctl)?;
    if !before.running {
        return Ok(false);
    }
    let (out, said) = launchctl(&strings(&["kill", "SIGKILL", &format!("system/{CARPLAY_APP_JOB}")]), &[])?;
    let started = Instant::now();
    loop {
        if carplay_app(launchctl)?.replaced(before.pid) {
            return Ok(true);
        }
        if started.elapsed() >= wait {
            let said = format!("{} {}", out.trim(), said.trim());
            let said = said.trim();
            return Err(format!(
                "launchctl kill didn't stop CarPlayApp (pid {}), which is still running{}",
                before.pid.map_or_else(|| "unknown".to_owned(), |p| p.to_string()),
                if said.is_empty() { String::new() } else { format!(": {said}") }
            ));
        }
        std::thread::sleep(POLL);
    }
}

/// The device's CarPlayApp job (`launchctl print`); a job launchd doesn't know isn't running.
fn carplay_app(launchctl: &mut Launchctl<'_>) -> Result<sim_core::carplay::AppJob, String> {
    let (out, _) = launchctl(&strings(&["print", &format!("system/{CARPLAY_APP_JOB}")]), &[])?;
    Ok(sim_core::carplay::app_job(&out))
}

/// Whether the device's CarPlayApp job has a running process.
pub(crate) fn app_running(launchctl: &mut Launchctl<'_>) -> Result<bool, String> {
    carplay_app(launchctl).map(|job| job.running)
}

/// `carplay on`'s last check on a runtime with the shim: CarPlayApp is running, so the display
/// that was just attached has an app drawing it. When CarPlay was already attached (or the shim
/// went in while CarPlayApp ran, and [`inject`] stopped it) nothing but launchd's keep-alive
/// brings the app back; this waits for it ([`RESTART_WAIT`]), starts it with `kickstart` if it
/// doesn't come, and says so if it still isn't running (#1180).
pub(crate) fn ensure_running(launchctl: &mut Launchctl<'_>) -> Result<(), String> {
    ensure_running_within(launchctl, RESTART_WAIT)
}

fn ensure_running_within(launchctl: &mut Launchctl<'_>, wait: Duration) -> Result<(), String> {
    let until_running = |launchctl: &mut Launchctl<'_>| -> Result<bool, String> {
        let started = Instant::now();
        loop {
            if carplay_app(launchctl)?.running {
                return Ok(true);
            }
            if started.elapsed() >= wait {
                return Ok(false);
            }
            std::thread::sleep(POLL);
        }
    };
    if until_running(launchctl)? {
        return Ok(());
    }
    // The lock is dropped between calls: a `carplay off` or a shutdown hook that finished during
    // the wait took the shim out, and a kickstart now would start CarPlayApp again under it.
    if !sim_core::dyld::holds(&crate::launchd_env::getenv(launchctl, sim_core::dyld::VAR)?, LIBRARY.owned) {
        return Err("CarPlay was turned off while it was starting, so CarPlayApp wasn't restarted".to_owned());
    }
    // A failed `kickstart` is no answer of its own: the job's state is.
    let _ = launchctl(&strings(&["kickstart", &format!("system/{CARPLAY_APP_JOB}")]), &[]);
    if until_running(launchctl)? {
        return Ok(());
    }
    Err(format!("CarPlayApp isn't running {}s after the display attached, nor after `launchctl kickstart`", wait.as_secs()))
}

/// Takes the shim out of the device launchd's environment (every other inserted library stays).
/// The caller holds the device's [`crate::launchd_env::hold`].
pub(crate) fn uninject(launchctl: &mut Launchctl<'_>) -> Result<(), String> {
    crate::launchd_env::remove(launchctl, LIBRARY, &[]).map(|_| ())
}

/// `carplay off`'s last step, once the display is detached: stops the CarPlayApp that still runs
/// (disabling CarPlay doesn't end it), so neither the next `carplay on` nor the device's shutdown
/// stops it through launchd and leaves a crash report ([`stop_app`]), then takes the shim out
/// ([`uninject`]). Both run; the first error is returned. The caller holds the device's
/// [`crate::launchd_env::hold`].
pub(crate) fn detached(launchctl: &mut Launchctl<'_>) -> Result<(), String> {
    let stopped = stop_app(launchctl).map(|_| ());
    let removed = uninject(launchctl);
    stopped.and(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::launchd_env::tests::Launchd;

    const SHIM: &str = "/data/simee/carplay-1/libsimee-carplay.dylib";

    /// `shutdown --force`'s CarPlay check against a device whose `launchctl` never answers (a
    /// stopped `launchd_sim`, #2800): bounded the way `force_shutdown` bounds it, it is abandoned
    /// at the bound instead of holding the sweep forever.
    #[test]
    fn a_carplay_check_whose_launchctl_blocks_is_abandoned_before_the_sweep() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let started = std::time::Instant::now();
        let answer = sim_core::device_stuck::bounded(std::time::Duration::from_millis(300), move || {
            let mut launchctl = |_: &[String], _: &[(String, String)]| {
                let _ = blocked.recv();
                Err::<(String, String), String>("launchd_sim stopped".into())
            };
            app_running(&mut launchctl)
        });
        assert!(answer.is_none(), "{answer:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
        drop(release);
    }

    #[test]
    fn inject_keeps_other_libraries_and_stops_only_a_running_carplayapp() {
        let kicked = |d: &Launchd| d.calls.iter().any(|c| c[0] == "kickstart" || c[0] == "kill");
        // Not running (the attach that follows launches it): set, no restart, so no crash.
        let mut d = Launchd::with_dyld("/data/simee/camera-1/libsimee-camera.dylib");
        inject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new(SHIM)).expect("inject");
        assert_eq!(d.dyld(), format!("/data/simee/camera-1/libsimee-camera.dylib:{SHIM}"));
        assert!(!kicked(&d), "{:?}", d.calls);
        // Already in: nothing set, nothing restarted, even with CarPlayApp running (it has the shim).
        d.calls.clear();
        d.app_running = true;
        inject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new(SHIM)).expect("again");
        assert!(!d.calls.iter().any(|c| c[0] == "setenv") && !kicked(&d), "{:?}", d.calls);
        // Taking it out keeps the camera's library.
        uninject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("uninject");
        assert_eq!(d.dyld(), "/data/simee/camera-1/libsimee-camera.dylib");
        // A CarPlayApp running from before the shim went in is stopped, for the attach to launch
        // with it. SIGKILL: CarPlayApp ignores SIGTERM, and launchd's `kickstart -k` would kill it
        // on its exit timeout and leave a crash report (#1084).
        let mut d = Launchd { app_running: true, ..Default::default() };
        inject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new(SHIM)).expect("running");
        assert!(d.calls.contains(&strings(&["kill", "SIGKILL", "system/com.apple.CarPlayApp"])), "{:?}", d.calls);
        assert!(!d.app_running && !d.calls.iter().any(|c| c[0] == "kickstart"), "{:?}", d.calls);
        uninject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("uninject");
        assert_eq!(d.dyld(), "");
    }

    #[test]
    fn uninject_unsets_an_environment_of_the_shim_alone_and_skips_one_without_it() {
        let mut d = Launchd::with_dyld(SHIM);
        uninject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("uninject");
        assert_eq!(d.dyld(), "");
        assert!(d.calls.iter().any(|c| c[0] == "unsetenv"));
        d.calls.clear();
        uninject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("nothing to do");
        assert_eq!(d.calls, vec![strings(&["getenv", "DYLD_INSERT_LIBRARIES"])]);
    }

    #[test]
    fn detached_kills_a_running_carplayapp_and_takes_the_shim_out() {
        let killed = |d: &Launchd| d.calls.iter().filter(|c| c[0] == "kill").cloned().collect::<Vec<_>>();
        let mut d = Launchd { app_running: true, ..Launchd::with_dyld(&format!("/data/simee/camera-1/libsimee-camera.dylib:{SHIM}")) };
        detached(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("off");
        assert_eq!(killed(&d), [strings(&["kill", "SIGKILL", "system/com.apple.CarPlayApp"])]);
        assert!(!d.app_running);
        assert_eq!(d.dyld(), "/data/simee/camera-1/libsimee-camera.dylib");
        // Not running (already stopped, or never started): nothing to kill, the shim still comes out.
        let mut d = Launchd::with_dyld(SHIM);
        detached(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect("off");
        assert!(killed(&d).is_empty(), "{:?}", d.calls);
        assert_eq!(d.dyld(), "");
        // A launchd that can't say whether it runs still has the shim taken out, and the error is said.
        let mut d = Launchd { fails_print: true, ..Launchd::with_dyld(SHIM) };
        let e = detached(&mut |a: &[String], e: &[(String, String)]| d.run(a, e)).expect_err("print fails");
        assert!(e.contains("print"), "{e}");
        assert_eq!(d.dyld(), "");
    }

    type Reply = Result<(String, String), String>;

    fn run(d: &mut Launchd) -> impl FnMut(&[String], &[(String, String)]) -> Reply + '_ {
        |a: &[String], e: &[(String, String)]| d.run(a, e)
    }

    #[test]
    fn a_refused_kill_is_an_error_naming_what_launchctl_said() {
        // Nothing killed, nothing replaced: the job still runs the same process.
        let mut d = Launchd { app_running: true, pid: 7, refuses_kill: true, ..Default::default() };
        let e = stop_app_within(&mut run(&mut d), Duration::ZERO).expect_err("refused");
        assert!(e.contains("still running") && e.contains("pid 7") && e.contains("Operation not permitted"), "{e}");
        // `carplay off` still takes the shim out, and says the app is still running.
        let mut d = Launchd { app_running: true, refuses_kill: true, ..Launchd::with_dyld(SHIM) };
        let e = detached(&mut run(&mut d)).expect_err("refused");
        assert!(e.contains("still running"), "{e}");
        assert_eq!(d.dyld(), "");
        // A kill that works is Ok whether the job stays down or launchd's keep-alive starts a new process.
        for keep_alive in [false, true] {
            let mut d = Launchd { app_running: true, pid: 7, keep_alive, ..Default::default() };
            assert_eq!(stop_app_within(&mut run(&mut d), Duration::ZERO), Ok(true));
            assert_eq!(d.app_running, keep_alive);
        }
        let mut d = Launchd::default();
        assert_eq!(stop_app_within(&mut run(&mut d), Duration::ZERO), Ok(false));
    }

    #[test]
    fn on_waits_for_carplayapp_and_starts_it_when_it_doesnt_come() {
        let mut d = Launchd { app_running: true, ..Default::default() };
        assert_eq!(ensure_running_within(&mut run(&mut d), Duration::ZERO), Ok(()));
        assert!(!d.calls.iter().any(|c| c[0] == "kickstart"), "{:?}", d.calls);
        // Not running: kickstarted once, then running.
        let mut d = Launchd { kickstarts: true, ..Launchd::with_dyld(SHIM) };
        assert_eq!(ensure_running_within(&mut run(&mut d), Duration::ZERO), Ok(()));
        assert_eq!(d.calls.iter().filter(|c| c[0] == "kickstart").count(), 1);
        // Turned off meanwhile (the shim is gone): no kickstart.
        let mut d = Launchd { kickstarts: true, ..Default::default() };
        let e = ensure_running_within(&mut run(&mut d), Duration::ZERO).expect_err("off");
        assert!(e.contains("turned off"), "{e}");
        assert!(!d.calls.iter().any(|c| c[0] == "kickstart") && !d.app_running, "{:?}", d.calls);
        // Never running: an error, not a black display reported as attached.
        let mut d = Launchd::with_dyld(SHIM);
        let e = ensure_running_within(&mut run(&mut d), Duration::ZERO).expect_err("never");
        assert!(e.contains("CarPlayApp isn't running") && e.contains("kickstart"), "{e}");
    }

    #[test]
    fn a_shim_dyld_refuses_is_never_injected() {
        let mut d = Launchd { refuses: Some(SHIM_NAME), ..Default::default() };
        let e = inject(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new(SHIM)).expect_err("refused");
        assert!(e.contains("doesn't load") && e.contains("Library not loaded"), "{e}");
        assert_eq!(d.dyld(), "");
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
        let rebuilt = stage(&dir, &built).expect("rebuilt");
        assert_ne!(rebuilt, staged);
        // Pruning keeps the current build and what isn't the shim's (the camera's staged shim).
        std::fs::create_dir_all(dir.join("simee/camera-1")).expect("camera");
        let mut d = Launchd::with_dyld(&rebuilt.display().to_string());
        prune(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), &dir, &rebuilt);
        assert!(rebuilt.is_file() && !staged.exists() && dir.join("simee/camera-1").is_dir());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn prune_keeps_a_build_launchd_still_inserts() {
        let dir = std::env::temp_dir().join(format!("simee-carplay-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let built = dir.join("carplay_shim-0123.dylib");
        std::fs::write(&built, b"theirs").expect("write");
        let theirs = stage(&dir, &built).expect("theirs");
        std::fs::write(&built, b"ours").expect("rebuild");
        let ours = stage(&dir, &built).expect("ours");
        let gone = dir.join("simee/carplay-0000000000000000");
        std::fs::create_dir_all(&gone).expect("old build");
        // Another simee process inserted its build after this one's: launchd names `theirs`.
        let mut d = Launchd::with_dyld(&format!("/cache/netshape-00ff.dylib:{}", theirs.display()));
        prune(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), &dir, &ours);
        assert!(theirs.is_file(), "a build launchd inserts stays though it isn't this one");
        assert!(ours.is_file() && !gone.exists());
        // A launchd that doesn't answer prunes nothing.
        std::fs::create_dir_all(&gone).expect("old build");
        prune(&mut |_: &[String], _: &[(String, String)]| Ok((String::new(), "boom".to_owned())), &dir, &ours);
        assert!(gone.is_dir());
        std::fs::remove_dir_all(&dir).ok();
    }
}
