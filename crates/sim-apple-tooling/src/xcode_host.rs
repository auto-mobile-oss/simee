//! Probing this host for Xcodes and applying [`crate::xcode::choose`]: the thin filesystem side.
//! One resolution per process, shared by the service connection, `doctor`, and every child process
//! that needs the toolchain (`xcrun`, `simctl`, clang, swiftc).

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sim_core::support::{xcode_app, xcode_version};

use crate::project_xcode::{self, Wanted};
use crate::xcode::{ApiHost, Candidate, Choice, Source, bundle_version, choose, not_found, simulator_kit_paths};

/// Where `xcode-select -s` records the selected developer directory.
pub const XCODE_SELECT_LINK: &str = "/var/db/xcode_select_link";

/// The outcome of looking for an Xcode: the choice, or the message naming what was tried; and
/// everything that was found either way.
#[derive(Clone, Debug)]
pub struct Resolution {
    pub chosen: Result<Choice, String>,
    pub tried: Vec<Candidate>,
}

pub fn candidate(dir: &str, source: Source) -> Candidate {
    let dir = dir.trim_end_matches('/').to_owned();
    let exists = Path::new(&dir).is_dir();
    let simulator_kit = exists && simulator_kit_paths(&dir).iter().any(|p| Path::new(p).is_file());
    let version = xcode_app(&dir)
        .and_then(|app| std::fs::read_to_string(Path::new(app).join("Contents/version.plist")).ok())
        .and_then(|plist| xcode_version(&plist))
        .map(|v| v.0);
    Candidate { dir, source, exists, simulator_kit, version }
}

/// The Xcode apps [`installed_dirs`] finds, as candidates.
pub fn installed() -> Vec<Candidate> {
    installed_dirs().iter().map(|d| candidate(d, Source::Installed)).collect()
}

/// The developer directories of the Xcode apps (`Xcode*.app`) in `$SIMEE_XCODE_DIR`,
/// `/Applications` and `~/Applications`, sorted.
pub fn installed_dirs() -> Vec<String> {
    let mut roots = vec![Path::new("/Applications").to_path_buf()];
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(Path::new(&home).join("Applications"));
    }
    roots.extend(sim_core::dirs::xcode_dir().filter(|d| !roots.contains(d)));
    let mut apps: Vec<String> = roots
        .iter()
        .filter_map(|r| std::fs::read_dir(r).ok())
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("Xcode") && n.ends_with(".app")
        })
        .map(|e| format!("{}/Contents/Developer", e.path().display()))
        .collect();
    apps.sort();
    apps
}

/// The directory `/var/db/xcode_select_link` names.
fn link() -> Option<Candidate> {
    let target = std::fs::read_link(XCODE_SELECT_LINK).ok().filter(|t| t.is_absolute())?;
    Some(candidate(target.to_str()?, Source::Link))
}

fn probe() -> Resolution {
    let mut tried = Vec::new();
    if cfg!(target_os = "macos") {
        // Stage by stage, so a healthy selection costs no process spawn and no directory scan.
        tried.extend(link());
        if choose(&tried).is_none()
            && let Ok(out) = Command::new("/usr/bin/xcode-select").arg("-p").output()
        {
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if out.status.success() && !dir.is_empty() && !tried.iter().any(|c| c.dir == dir.trim_end_matches('/')) {
                tried.push(candidate(&dir, Source::XcodeSelect));
            }
        }
        if choose(&tried).is_none() {
            tried.extend(installed());
        }
    }
    let chosen = choose(&tried).ok_or_else(|| not_found(&tried));
    if let Ok(c) = &chosen
        && c.source == Source::Installed
    {
        sim_core::serve_log::info(
            "sim_apple_tooling",
            &format!("simee: using Xcode at {} ({}); `sudo xcode-select -s` would make it the system's", c.dir, c.reason),
        );
    }
    Resolution { chosen, tried }
}

/// The file under the state directory that holds simee's Xcode pin: one developer directory.
pub const PIN_FILE: &str = "xcode-pin";

/// The pin's file in `state_dir`.
pub fn pin_path(state_dir: &Path) -> std::path::PathBuf {
    state_dir.join(PIN_FILE)
}

/// The developer directory pinned in `state_dir`, when a pin is saved and says one.
pub fn read_pin(state_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(pin_path(state_dir)).ok()?;
    let dir = text.trim().trim_end_matches('/');
    (!dir.is_empty()).then(|| dir.to_owned())
}

/// Saves `developer_dir` as simee's pin. The caller has checked it (see [`pin_target`]).
pub fn write_pin(state_dir: &Path, developer_dir: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let path = pin_path(state_dir);
    let tmp = state_dir.join(format!(".{PIN_FILE}.{}", std::process::id()));
    std::fs::write(&tmp, format!("{developer_dir}\n"))?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Removes the pin; `Ok(false)` when there was none.
pub fn clear_pin(state_dir: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(pin_path(state_dir)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The developer directory a user's argument means: an Xcode app (`/Applications/Xcode.app`) or
/// its `Contents/Developer`, absolute, existing and with SimulatorKit. The error says which of
/// those it lacks.
pub fn pin_target(arg: &str) -> Result<Candidate, String> {
    let arg = arg.trim().trim_end_matches('/');
    if !arg.starts_with('/') {
        return Err(format!("'{arg}' isn't an absolute path; name an Xcode app or its Contents/Developer"));
    }
    let dir = if arg.ends_with(".app") { format!("{arg}/Contents/Developer") } else { arg.to_owned() };
    let c = candidate(&dir, Source::Pinned);
    if !c.exists {
        return Err(format!("{dir} doesn't exist"));
    }
    if !c.simulator_kit {
        return Err(format!("{dir} has no SimulatorKit, so simee couldn't use it (the Command Line Tools have none)"));
    }
    Ok(c)
}

/// How soon after a failed probe the next call may probe again: a caller that polls a host with
/// no Xcode costs one probe a second, not one per call.
const REPROBE_AFTER: Duration = Duration::from_secs(1);

/// The host probe's memo. A success is kept for the process; a failure is kept for
/// [`REPROBE_AFTER`], so an Xcode installed or selected after a failed lookup is found by a
/// long-lived `serve`, `mcp` or desktop without a restart.
struct ProbeCache {
    slot: Mutex<Option<(Resolution, Instant)>>,
}

impl ProbeCache {
    const fn new() -> Self {
        Self { slot: Mutex::new(None) }
    }

    fn get(&self, now: Instant, probe: impl FnOnce() -> Resolution) -> Resolution {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((r, at)) = slot.as_ref()
            && (r.chosen.is_ok() || now.saturating_duration_since(*at) < REPROBE_AFTER)
        {
            return r.clone();
        }
        let r = probe();
        *slot = Some((r.clone(), now));
        r
    }

    fn invalidate(&self) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

static PROBED: ProbeCache = ProbeCache::new();

/// Forgets the probed Xcode, so the next [`resolve`] looks at the host again. `tooling_setup` and
/// `tooling_xcode` call it: they change what the host has.
pub fn invalidate() {
    PROBED.invalidate();
}

/// The Xcode to use: `DEVELOPER_DIR`, else the one the working directory's project names
/// ([`crate::project_xcode`]), else simee's pin, else the first that works in the order of
/// [`crate::xcode`]. The environment, the project's file and the pin's file are read on every call (a pin set by
/// `tooling_xcode` applies to the next call of every process). The host probe is kept once it
/// finds an Xcode; a failed one is repeated at most once a second (every context, API connection,
/// capture and boot thread asks). A fallback to an installed Xcode is logged to stderr once per
/// probe.
///
/// The working directory is this process's: a call a server runs uses the server's.
pub fn resolve() -> Resolution {
    resolve_here(|| project_xcode::read_up(&std::env::current_dir().ok()?))
}

/// [`resolve`] for the project `dir` belongs to, for a call that names one.
pub fn resolve_in(dir: &Path) -> Resolution {
    resolve_here(|| project_xcode::read_up(&dir.canonicalize().ok()?))
}

/// [`resolve`] as if no project named an Xcode: what everything outside this project uses.
pub fn resolve_outside_projects() -> Resolution {
    resolve_here(|| None)
}

fn resolve_here(wanted: impl FnOnce() -> Option<Wanted>) -> Resolution {
    let pin = sim_core::state_dir::state_dir().and_then(|d| read_pin(&d));
    let wanted = || cfg!(target_os = "macos").then(wanted).flatten();
    let (r, warning) =
        resolve_project(std::env::var("DEVELOPER_DIR").ok(), wanted, pin, link, installed, || PROBED.get(Instant::now(), probe));
    if let Some(w) = warning {
        warn_once(&w);
    }
    r
}

/// Logs a project's warning the first time this process has it: `resolve` runs many times per call.
fn warn_once(warning: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.iter().any(|s| s == warning) {
            return;
        }
        // A server that builds many projects keeps the last few.
        if said.len() == 32 {
            said.remove(0);
        }
        said.push(warning.to_owned());
    }
    sim_core::serve_log::warn("sim_apple_tooling", &format!("simee: {warning}"));
}

/// [`resolve_with`] with the project's file between the environment and simee's pin, and the
/// warning to log. `link` and `installed` are asked only when a project names an Xcode; one that
/// can't be had is passed over, and the choice (or the error) says so.
fn resolve_project(
    env: Option<String>,
    wanted: impl FnOnce() -> Option<Wanted>,
    pin: Option<String>,
    link: impl FnOnce() -> Option<Candidate>,
    installed: impl FnOnce() -> Vec<Candidate>,
    probed: impl FnOnce() -> Resolution,
) -> (Resolution, Option<String>) {
    let env = env.filter(|d| !d.is_empty());
    let Some(wanted) = env.is_none().then(wanted).flatten() else { return (resolve_with(env, pin, probed), None) };
    let mut pool = Vec::new();
    if wanted.pin.is_ok() {
        pool.extend(pin.as_deref().map(|p| candidate(p, Source::Pinned)));
        pool.extend(link());
        pool.extend(installed());
    }
    let picked = project_xcode::pick(&wanted, &pool);
    if let Some(chosen) = picked.choice {
        let tried = pool.into_iter().find(|c| c.dir == chosen.dir).map(|c| Candidate { source: chosen.source, ..c });
        return (Resolution { chosen: Ok(chosen), tried: tried.into_iter().collect() }, picked.warning);
    }
    let mut r = resolve_with(None, pin, probed);
    if let Some(w) = &picked.warning {
        r.chosen = match r.chosen {
            Ok(c) => Ok(Choice { reason: format!("{}; {w}", c.reason), ..c }),
            Err(e) => Err(format!("{e}. {w}")),
        };
    }
    (r, picked.warning)
}

/// [`resolve`] over what it read: the environment's `DEVELOPER_DIR`, the saved pin and the
/// probe of the host (asked only when neither names a working Xcode).
fn resolve_with(env: Option<String>, pin: Option<String>, probed: impl FnOnce() -> Resolution) -> Resolution {
    if let Some(dir) = env.filter(|d| !d.is_empty()) {
        let c = candidate(&dir, Source::Env);
        return Resolution { chosen: choose(std::slice::from_ref(&c)).ok_or_else(String::new), tried: vec![c] };
    }
    let Some(pin) = pin else { return probed() };
    let c = candidate(&pin, Source::Pinned);
    if let Some(chosen) = choose(std::slice::from_ref(&c)) {
        return Resolution { chosen: Ok(chosen), tried: vec![c] };
    }
    // A pin whose Xcode was removed is passed over, and the choice says so.
    let mut tried = vec![c];
    tried.extend(probed().tried);
    let chosen = choose(&tried).ok_or_else(|| not_found(&tried));
    Resolution { chosen, tried }
}

/// The developer directory to use, or the message naming what was tried.
pub fn developer_dir() -> Result<String, String> {
    resolve().chosen.map(|c| c.dir)
}

/// The error for `dir`, chosen by [`resolve`], whose SimulatorKit didn't load from any of `tried`
/// ([`crate::xcode::no_simulator_kit`] with this host's environment and installed Xcodes).
pub fn no_simulator_kit(dir: &str, tried: &[String]) -> String {
    let env = std::env::var("DEVELOPER_DIR").ok().filter(|d| !d.is_empty());
    let source = if env.as_deref().map(|d| d.trim_end_matches('/')) == Some(dir.trim_end_matches('/')) {
        Source::Env
    } else {
        resolve().chosen.map_or(Source::Installed, |c| c.source)
    };
    crate::xcode::no_simulator_kit(dir, source, tried, &installed())
}

/// CoreSimulator's framework, which Xcode's first launch installs.
pub const CORE_SIMULATOR: &str = "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator";

/// What a missing-API message says about this host: the Xcode [`resolve`] chose, CoreSimulator's
/// version and the installed Xcodes.
pub fn api_host() -> ApiHost {
    let chosen = resolve().chosen.ok();
    let info = Path::new(CORE_SIMULATOR).with_file_name("Versions/A/Resources/Info.plist");
    ApiHost {
        developer_dir: chosen.as_ref().map(|c| c.dir.clone()),
        xcode: chosen.and_then(|c| c.version),
        core_simulator: std::fs::read_to_string(info).ok().and_then(|p| bundle_version(&p)),
        installed: installed(),
    }
}

/// Gives `cmd` the chosen `DEVELOPER_DIR`, when one was chosen: a child that runs `xcrun`,
/// `simctl` or a compiler then finds the same Xcode simee does, whatever `xcode-select` says.
pub fn apply(cmd: &mut Command) -> &mut Command {
    apply_dir(cmd, developer_dir().ok())
}

/// [`apply`] with the Xcode of the project `dir` belongs to ([`resolve_in`]).
pub fn apply_in<'a>(cmd: &'a mut Command, dir: &Path) -> &'a mut Command {
    apply_dir(cmd, resolve_in(dir).chosen.ok().map(|c| c.dir))
}

fn apply_dir(cmd: &mut Command, dir: Option<String>) -> &mut Command {
    match dir {
        Some(dir) => cmd.env("DEVELOPER_DIR", dir),
        None => cmd,
    }
}

/// The environment variable that names another `xcrun`: `scripts/automobile-gate.sh run --simee` puts
/// its shim there, so every `simctl`, `devicectl` and `xctrace` simee starts is recorded (#4749).
pub const XCRUN_VAR: &str = "SIMEE_XCRUN";

/// The `xcrun` simee runs: [`XCRUN_VAR`]'s, else `/usr/bin/xcrun`.
pub fn xcrun_program() -> std::ffi::OsString {
    program(std::env::var_os(XCRUN_VAR))
}

fn program(named: Option<std::ffi::OsString>) -> std::ffi::OsString {
    named.filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/bin/xcrun".into())
}

/// [`xcrun_program`] with [`apply`]'s environment.
pub fn xcrun() -> Command {
    let mut cmd = Command::new(xcrun_program());
    apply(&mut cmd);
    cmd
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    // Xcode's paths are Unix paths (`candidate` matches `.app/Contents/Developer` with `/`), so the fake
    // tree is built where `/` is the separator.
    #[cfg(unix)]
    #[test]
    fn candidate_reads_a_fake_xcode_tree() {
        let root = std::env::temp_dir().join(format!("simee-xcode-{}", std::process::id()));
        let app = root.join("Xcode-27.2.0.app");
        let dev = app.join("Contents/Developer");
        let kit = app.join("Contents/SharedFrameworks/SimulatorKit.framework");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::create_dir_all(&kit).unwrap();
        std::fs::write(kit.join("SimulatorKit"), b"").unwrap();
        std::fs::write(
            app.join("Contents/version.plist"),
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>27.2</string></dict></plist>",
        )
        .unwrap();
        let got = candidate(dev.to_str().unwrap(), Source::Installed);
        assert!(got.exists && got.simulator_kit, "{got:?}");
        assert_eq!(got.version, Some(sim_core::support::Version::new(27, 2, 0)));
        let missing = candidate(root.join("Xcode.app/Contents/Developer").to_str().unwrap(), Source::Link);
        assert!(!missing.exists && !missing.simulator_kit);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_chosen_developer_dir_is_applied_to_children_and_none_leaves_them_alone() {
        let mut cmd = Command::new("/usr/bin/true");
        apply_dir(&mut cmd, Some("/x/Xcode.app/Contents/Developer".to_owned()));
        assert!(cmd.get_envs().any(|(k, v)| k == "DEVELOPER_DIR" && v.is_some_and(|v| v == "/x/Xcode.app/Contents/Developer")));
        let mut bare = Command::new("/usr/bin/true");
        apply_dir(&mut bare, None);
        assert!(bare.get_envs().next().is_none());
    }

    #[test]
    fn a_named_xcrun_stands_in_and_an_empty_name_is_none() {
        assert_eq!(program(Some("/gate/xcrun".into())), "/gate/xcrun");
        for unset in [None, Some("".into())] {
            assert_eq!(program(unset), "/usr/bin/xcrun");
        }
    }

    #[cfg(unix)]
    fn fake_xcode(root: &Path, name: &str, kit: bool) -> String {
        let dev = root.join(name).join("Contents/Developer");
        std::fs::create_dir_all(&dev).unwrap();
        if kit {
            let k = root.join(name).join("Contents/SharedFrameworks/SimulatorKit.framework");
            std::fs::create_dir_all(&k).unwrap();
            std::fs::write(k.join("SimulatorKit"), b"").unwrap();
        }
        dev.to_str().unwrap().to_owned()
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("simee-xcode-pin-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn base() -> Resolution {
        let c = Candidate {
            dir: "/Applications/Xcode-27.2.0.app/Contents/Developer".into(),
            source: Source::Installed,
            exists: true,
            simulator_kit: true,
            version: None,
        };
        Resolution { chosen: choose(std::slice::from_ref(&c)).ok_or_else(String::new), tried: vec![c] }
    }

    #[test]
    fn the_pin_file_round_trips_and_clears() {
        let dir = scratch("file");
        assert_eq!(read_pin(&dir), None);
        write_pin(&dir, "/x/Xcode.app/Contents/Developer").unwrap();
        assert_eq!(read_pin(&dir).as_deref(), Some("/x/Xcode.app/Contents/Developer"));
        assert!(clear_pin(&dir).unwrap());
        assert!(!clear_pin(&dir).unwrap());
        assert_eq!(read_pin(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_pin_target_is_an_absolute_xcode_with_simulator_kit() {
        let root = scratch("target");
        let good = fake_xcode(&root, "Xcode-26.6.app", true);
        let bare = fake_xcode(&root, "Xcode-bare.app", false);
        let app = good.strip_suffix("/Contents/Developer").unwrap();
        assert_eq!(pin_target(app).unwrap().dir, good);
        assert_eq!(pin_target(&format!("{good}/")).unwrap().dir, good);
        assert!(pin_target("Xcode.app").unwrap_err().contains("absolute"));
        assert!(pin_target(&format!("{}/nope.app", root.display())).unwrap_err().contains("doesn't exist"));
        assert!(pin_target(&bare).unwrap_err().contains("no SimulatorKit"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_working_pin_is_chosen_without_probing_and_the_environment_still_wins() {
        let root = scratch("choose");
        let pinned = fake_xcode(&root, "Xcode-26.6.app", true);
        let other = fake_xcode(&root, "Xcode-27.2.0.app", true);
        let got = resolve_with(None, Some(pinned.clone()), || panic!("a working pin needs no probe"));
        let chosen = got.chosen.unwrap();
        assert_eq!((chosen.dir.as_str(), chosen.source), (pinned.as_str(), Source::Pinned));
        let got = resolve_with(Some(other.clone()), Some(pinned), || panic!("DEVELOPER_DIR needs no probe"));
        assert_eq!(got.chosen.unwrap().source, Source::Env);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_pin_that_is_gone_is_passed_over_and_says_so() {
        let got = resolve_with(None, Some("/nope/Xcode-26.6.app/Contents/Developer".into()), base);
        let chosen = got.chosen.unwrap();
        assert_eq!(chosen.source, Source::Installed);
        assert!(chosen.reason.contains("simee pin /nope/Xcode-26.6.app/Contents/Developer (missing)"), "{}", chosen.reason);
        // No pin: the probe alone.
        assert_eq!(resolve_with(None, None, base).tried.len(), 1);
    }

    #[cfg(unix)]
    fn asks(release: &str) -> Option<Wanted> {
        let pin = crate::xcode_version::parse(release).map_err(|e| e.to_string());
        Some(Wanted { file: "/p/.xcode-version".into(), pin, other: None, xip_sha256: Ok(None) })
    }

    #[cfg(unix)]
    #[test]
    fn a_projects_file_comes_after_the_environment_and_before_the_pin() {
        let root = scratch("project");
        let with_version = |name: &str, version: &str| {
            let dir = fake_xcode(&root, name, true);
            let plist = format!(
                "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
            );
            std::fs::write(root.join(name).join("Contents/version.plist"), plist).unwrap();
            dir
        };
        let (old, new) = (with_version("Xcode-26.6.app", "26.6"), with_version("Xcode-27.2.app", "27.2"));
        let all = || vec![candidate(&old, Source::Installed), candidate(&new, Source::Installed)];
        let resolve = |env: Option<&String>, release: &str, pin: Option<&String>| {
            resolve_project(env.cloned(), || asks(release), pin.cloned(), || None, all, base)
        };
        // The project's file beats simee's pin, and the answer names it.
        let (r, warning) = resolve(None, "26.6", Some(&new));
        let c = r.chosen.unwrap();
        assert_eq!((&c.dir, c.source, warning), (&old, Source::Project, None));
        assert!(c.reason.contains("/p/.xcode-version pins Xcode 26.6"), "{}", c.reason);
        assert_eq!((r.tried.len(), r.tried[0].source), (1, Source::Project));
        // DEVELOPER_DIR beats it, and the project isn't even looked for.
        let (r, _) = resolve_project(Some(new.clone()), || panic!("no lookup"), None, || None, || panic!("no scan"), base);
        assert_eq!(r.chosen.unwrap().source, Source::Env);
        // A newer minor stands in, with a warning in the reason and in the log.
        let (r, warning) = resolve(None, "26.5", None);
        let c = r.chosen.unwrap();
        assert!(c.dir == old && c.reason.contains("isn't installed") && warning.unwrap().contains("26.5"), "{}", c.reason);
        // Another major is passed over: the pin decides, and says why the file didn't.
        let (r, warning) = resolve(None, "15.4", Some(&new));
        let c = r.chosen.unwrap();
        assert_eq!((&c.dir, c.source), (&new, Source::Pinned));
        assert!(c.reason.contains("/p/.xcode-version pins Xcode 15.4") && warning.is_some(), "{}", c.reason);
        // So is a file that doesn't parse, without looking at the installed Xcodes.
        let (r, warning) = resolve_project(None, || asks("latest"), None, || panic!("no scan"), || panic!("no scan"), base);
        assert!(r.chosen.unwrap().reason.contains("not a version") && warning.is_some());
        // With no Xcode at all, the error names the file too.
        let (r, _) = resolve_project(None, || asks("26.6"), None, || None, Vec::new, none);
        let e = r.chosen.unwrap_err();
        assert!(e.contains("no Xcode") && e.contains("/p/.xcode-version"), "{e}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn without_a_project_file_nothing_is_scanned_and_the_choice_is_the_same() {
        let (r, warning) = resolve_project(None, || None, None, || panic!("no scan"), || panic!("no scan"), base);
        let was = resolve_with(None, None, base);
        assert_eq!((r.chosen, r.tried, warning), (was.chosen, was.tried, None));
    }

    fn none() -> Resolution {
        Resolution { chosen: Err("no Xcode".into()), tried: Vec::new() }
    }

    #[test]
    fn a_failed_probe_is_repeated_after_a_second_and_the_new_result_wins() {
        let cache = ProbeCache::new();
        let t0 = Instant::now();
        assert!(cache.get(t0, none).chosen.is_err());
        // Within the second the failure is answered from memory, without a probe.
        let again = cache.get(t0 + Duration::from_millis(500), || panic!("too soon to probe again"));
        assert!(again.chosen.is_err());
        // Later, an Xcode is there.
        assert!(cache.get(t0 + REPROBE_AFTER, base).chosen.is_ok());
    }

    #[test]
    fn invalidate_makes_the_next_call_probe_at_once() {
        let cache = ProbeCache::new();
        let t0 = Instant::now();
        assert!(cache.get(t0, none).chosen.is_err());
        cache.invalidate();
        assert!(cache.get(t0, base).chosen.is_ok());
    }

    #[test]
    fn a_found_xcode_stays_cached_and_is_not_probed_again() {
        let cache = ProbeCache::new();
        let t0 = Instant::now();
        assert!(cache.get(t0, base).chosen.is_ok());
        let later = t0 + Duration::from_secs(3600);
        assert!(cache.get(later, || panic!("a found Xcode needs no probe")).chosen.is_ok());
    }
}
