//! App lifecycle on a running device, over adb: install, uninstall, launch, terminate, list and
//! open a URL. Any emulator that has an adb serial works (simee's `emu` and the stock one); adb
//! comes from the SDK's platform-tools or the PATH ([`Android::adb`]).
//!
//! `adb shell` hands its arguments to the guest's shell as one string, so every value that came
//! from a caller is either checked against what it must be (a package name) or quoted
//! ([`shell_quote`]).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::{Android, Device};
use sim_core::device::DeviceState;
use sim_guest::android_install::{Bundle, Options};

/// How long `launch` waits, by default, for the app's process to show up after `am start -W`
/// returned.
const PID_WAIT: Duration = Duration::from_secs(3);
const PID_POLL: Duration = Duration::from_millis(100);

/// The intent a launcher sends: what `launch` resolves and starts.
const LAUNCHER_INTENT: &str = "-a android.intent.action.MAIN -c android.intent.category.LAUNCHER";

/// The same for a TV app that declares no other launcher activity (#5131).
const LEANBACK_INTENT: &str = "-a android.intent.action.MAIN -c android.intent.category.LEANBACK_LAUNCHER";

/// An app's launcher activity: its component, and whether only Android TV's launcher lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherActivity {
    pub component: String,
    pub leanback: bool,
}

impl LauncherActivity {
    /// The intent that starts it, as `am` takes it (without the component).
    fn intent(&self) -> &'static str {
        if self.leanback { LEANBACK_INTENT } else { LAUNCHER_INTENT }
    }
}

/// adb bound to one running device.
#[derive(Clone, Debug)]
pub struct Adb {
    pub adb: PathBuf,
    pub serial: String,
    /// `bundletool`, when the host has one: what installs an `.aab` or `.apks`.
    pub bundletool: Option<PathBuf>,
    /// How long `launch` looks for the app's process.
    pub pid_wait: Duration,
    /// How long each kind of adb call may take before it is stopped and reported.
    pub deadlines: Deadlines,
    /// simee's own adb client for this device (`crate::adb`, `SIMEE_ADB`): `shell` (and so `exec`),
    /// `push`, `pull` and `install` go through it first; `None` runs everything through `adb`.
    pub native: Option<crate::adb::native::NativeAdb>,
}

/// How long each kind of adb (and bundletool) call may run. One that runs longer, as on a guest
/// whose adbd is wedged but still listed as a `device`, is killed and reported as timed out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadlines {
    /// `adb install`, bundletool and `pm uninstall`: copying and optimizing a large app.
    pub install: Duration,
    /// `am start`: with `-W` it waits for the activity's first frame.
    pub start: Duration,
    /// Everything else (`cmd package`, `pidof`, `pm list`, `am force-stop`): answers at once.
    pub query: Duration,
    /// How long `am dumpheap`'s file may sit unchanged before it counts as written (`mem`).
    pub dump_poll: Duration,
    /// How long each process gets to answer the Compose inspector's `start` or `stop`. The agent runs
    /// on the app's main thread, so a busy app answers late.
    pub answer: Duration,
    /// How long simee's UI server gets to serve after it is launched (a JVM start on the guest).
    /// A guest in software mode gets [`SOFTWARE_UI_START`] instead when that is longer (`Adb::ui_start_budget`).
    pub ui_start: Duration,
}

/// How long the UI server gets to start on a guest in software mode (an emulated CPU): a JVM start there runs
/// several times slower than with acceleration, so 20 s isn't enough while the guest is still
/// settling after `sys.boot_completed`.
pub const SOFTWARE_UI_START: Duration = Duration::from_secs(120);

impl Default for Deadlines {
    fn default() -> Self {
        Deadlines {
            install: Duration::from_secs(300),
            start: Duration::from_secs(30),
            query: Duration::from_secs(10),
            dump_poll: Duration::from_millis(500),
            answer: Duration::from_secs(5),
            ui_start: Duration::from_secs(20),
        }
    }
}

pub use sim_core::startup::Kind as StartKind;

/// What a call that needs the adb binary says when the host has none.
pub const NO_ADB: &str = "adb not found: install the SDK's platform-tools (`emu -provision-package platform-tools`) or put adb on the PATH";
use sim_core::startup::{AmStart, leaving, parse_am_start};

/// The keys that leave an app: Back finishes its activity, Home sends its task to the background.
const KEYCODE_HOME: u32 = 3;
const KEYCODE_BACK: u32 = 4;
/// How long the system gets to finish an activity or stop a window after a key, before the start
/// that is timed: a start in the middle of it measures the transition, not the app.
#[cfg(not(test))]
const KEY_SETTLE: Duration = Duration::from_millis(700);
/// The tests' adb is a script that settles at once.
#[cfg(test)]
const KEY_SETTLE: Duration = Duration::from_millis(20);
/// How long an app gets to stop after the key, on top of `KEY_SETTLE`; one that keeps an activity
/// paused behind another is started all the same, and `am`'s answer decides.
const STOP_LIMIT: Duration = Duration::from_secs(5);

/// The most text one `exec-out` read through simee's own client may answer (a screen's dump is well
/// under a megabyte).
const TEXT_CAP: usize = 32 << 20;

/// How `startup_time` starts an app, beyond which kind of start it times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StartupSetup<'a> {
    /// The activity to start (`.Main`, a class or `package/class`), instead of the launcher's.
    pub activity: Option<&'a str>,
    /// ART's compiler filter to compile the app with first.
    pub compilation: Option<&'a str>,
    /// Drop the page cache, as root, before each start (cold only).
    pub drop_caches: bool,
    /// How long after each start to wait for the app's `reportFullyDrawn()`.
    pub fully_drawn: Option<Duration>,
}

/// What `startup_time` measured.
#[derive(Clone, Debug, PartialEq)]
pub struct Startup {
    pub activity: String,
    /// The `TotalTime` of each start of the kind asked for, in ms, in order.
    pub runs: Vec<u64>,
    /// The `LaunchState` of each start that was another kind, or that `am` gave no time for.
    pub discarded: Vec<String>,
    /// The time to `reportFullyDrawn()` of each of `runs`, `None` where the app didn't call it in time.
    pub fully_drawn: Vec<Option<u64>>,
    /// The filter the app's code reads as compiled with after `compilation` was asked for: ART
    /// compiles a debuggable app no further than `verify`.
    pub compiled: Option<String>,
}

/// What `launch` started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launched {
    /// The app's process ([`Adb::wait_pid`]), `None` when none showed up.
    pub pid: Option<u32>,
    /// The launcher activity it started (`com.example.app/.MainActivity`).
    pub activity: String,
}

impl Device {
    /// adb for this device. Fails when it isn't running or the host has no adb.
    /// A device simee's emu runs is reached with simee's own adb client too (`SIMEE_ADB`,
    /// [`crate::adb`]); with that, a host with no adb binary still has `shell`, `push`, `pull` and
    /// `install`.
    /// A physical device (adb's own serial, #2116) is reached through the `adb` binary alone.
    pub fn adb(&self, android: &Android) -> Result<Adb, String> {
        if self.info.physical {
            return self.adb_physical(android);
        }
        let running = self.running()?;
        let serial = running.serial();
        let native = crate::adb::Mode::current().native(running.adb_port, &serial, running.simee);
        match (android.adb(), native) {
            (Some(adb), native) => Ok(Adb { native, deadlines: android.adb_deadlines, ..Adb::bound(adb, serial) }),
            // Nothing to fall back to: the native client's own error is the one to report. Calls
            // phase 1 doesn't move yet fail as `adb` not found.
            (None, Some(native)) => Ok(Adb {
                native: Some(crate::adb::native::NativeAdb { fallback: false, ..native }),
                deadlines: android.adb_deadlines,
                ..Adb::bound(PathBuf::new(), serial)
            }),
            (None, None) => Err(NO_ADB.into()),
        }
    }
}

impl Device {
    /// adb through simee's own client only, no `adb` binary and no adb server: what a method's
    /// native path (#2428) runs over. Fails on a device the stock emulator runs, whose adbd simee's
    /// client doesn't claim, so `backend: auto` falls back to [`Device::adb_stock`].
    pub fn adb_native(&self) -> Result<Adb, String> {
        let running = self.running()?;
        if !running.simee {
            return Err("simee's own adb client is for devices simee's emu runs; this one is the stock emulator's".into());
        }
        let serial = running.serial();
        let native =
            crate::adb::native::NativeAdb { fallback: false, ..crate::adb::native::NativeAdb::new(running.adb_port, &serial, false) };
        Ok(Adb { native: Some(native), ..Adb::bound(PathBuf::new(), serial) })
    }

    /// adb through the `adb` binary only: a method's stock path (#2428).
    pub fn adb_stock(&self, android: &Android) -> Result<Adb, String> {
        if self.info.physical {
            return self.adb_physical(android);
        }
        let serial = self.running()?.serial();
        Ok(Adb { deadlines: android.adb_deadlines, ..Adb::bound(android.adb().ok_or(NO_ADB)?, serial) })
    }

    /// adb for a physical device: the `adb` binary on its serial (simee's own client claims only
    /// emu's adbd). One adb lists but can't use (unauthorized, offline) says so before any call.
    fn adb_physical(&self, android: &Android) -> Result<Adb, String> {
        if self.info.state != DeviceState::Booted {
            return Err(format!(
                "{} isn't ready in adb (unauthorized, offline or no permissions): run `adb devices` and accept the debugging prompt on the device",
                self.info.udid
            ));
        }
        Ok(Adb { deadlines: android.adb_deadlines, ..Adb::bound(android.adb().ok_or(NO_ADB)?, self.info.udid.clone()) })
    }
}

impl Adb {
    /// The adb binary, or the "adb not found" error when this device has only simee's own client
    /// (`adb` is empty): what every call that still runs the binary starts with.
    pub fn binary(&self) -> Result<&Path, String> {
        if self.adb.as_os_str().is_empty() { Err(NO_ADB.into()) } else { Ok(&self.adb) }
    }

    /// adb at `adb` bound to the device `serial`, with the default waits and deadlines.
    pub(crate) fn bound(adb: PathBuf, serial: String) -> Adb {
        Adb { adb, serial, bundletool: on_path("bundletool"), pid_wait: PID_WAIT, deadlines: Deadlines::default(), native: None }
    }
}

impl Adb {
    /// Runs adb on the device with `args` after `-s <serial>`, for at most `limit`: its success
    /// and its stdout and stderr, in that order, as text.
    /// `shell <command>`, `push <local> <remote>`, `pull <remote> <local>` and `install -r <apk>`
    /// go through [`Adb::via`] (simee's own client first), and so does `exec-out <command>`, whose
    /// text is at most [`TEXT_CAP`] bytes there; everything else runs the binary.
    pub(crate) fn run(&self, args: &[&str], limit: Duration) -> Result<(bool, String), String> {
        if let (["exec-out", command], Some(native)) = (args, &self.native) {
            match native.exec_out(command, TEXT_CAP, limit) {
                Err(crate::adb::OpError::NotRun(_)) if native.fallback => {}
                // As the binary's: an `exec:` service has no exit status.
                ran => return ran.map(|out| (true, String::from_utf8_lossy(&out).into_owned())).map_err(crate::adb::OpError::message),
            }
        }
        let ran = match *args {
            ["shell", command] => Some(self.via(|t| t.shell(command, limit))),
            ["push", local, remote] => Some(self.via(|t| t.push(Path::new(local), remote, limit))),
            ["pull", remote, local] => Some(self.via(|t| t.pull(remote, Path::new(local), limit))),
            ["install", "-r", apk] => Some(self.via(|t| t.install(Path::new(apk), limit))),
            _ => None,
        };
        if let Some(ran) = ran {
            return ran.map(|r| (r.ok, r.text));
        }
        self.run_binary(args, limit)
    }

    /// `op` through simee's own adb client when this device has one, then through the binary when
    /// that client couldn't run it and may fall back.
    pub fn via(
        &self,
        op: impl Fn(&dyn crate::adb::AdbOps) -> Result<crate::adb::Ran, crate::adb::OpError>,
    ) -> Result<crate::adb::Ran, String> {
        if let Some(native) = &self.native {
            match op(native) {
                Err(crate::adb::OpError::NotRun(_)) if native.fallback => {}
                done => return done.map_err(crate::adb::OpError::message),
            }
        }
        op(&crate::adb::Binary { adb: self.binary()?, serial: &self.serial }).map_err(crate::adb::OpError::message)
    }

    /// `adb push`, for at most `limit`: an error says what failed.
    pub fn push_file(&self, local: &Path, remote: &str, limit: Duration) -> Result<(), String> {
        let what = format!("adb -s {} push {} {remote}", self.serial, local.display());
        let ran = self.via(|t| t.push(local, remote, limit))?;
        if ran.ok { Ok(()) } else { Err(format!("`{what}` failed: {}", ran.text.trim())) }
    }

    /// `adb pull`, for at most `limit`: an error says what failed.
    pub fn pull_file(&self, remote: &str, local: &Path, limit: Duration) -> Result<(), String> {
        let what = format!("adb -s {} pull {remote} {}", self.serial, local.display());
        let ran = self.via(|t| t.pull(remote, local, limit))?;
        if ran.ok { Ok(()) } else { Err(format!("`{what}` failed: {}", ran.text.trim())) }
    }

    /// Runs the adb binary on the device with `args` after `-s <serial>`, for at most `limit`.
    pub(crate) fn run_binary(&self, args: &[&str], limit: Duration) -> Result<(bool, String), String> {
        let what = format!("adb -s {} {}", self.serial, args.join(" "));
        let (ok, mut text, stderr) = output_within(Command::new(self.binary()?).args(["-s", &self.serial]).args(args), limit, &what)?;
        text.push_str(&stderr);
        Ok((ok, text))
    }

    /// `adb emu <command>`: one line for the emulator's console through the `adb` binary, as any stock
    /// tool sends it, for at most `limit`; the reply's lines without its `OK`. A `KO:` is an error.
    pub fn emu(&self, command: &str, limit: Duration) -> Result<Vec<String>, String> {
        let words: Vec<&str> = std::iter::once("emu").chain(command.split_whitespace()).collect();
        let (ok, text) = self.run_binary(&words, limit)?;
        let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        if let Some(why) = lines.clone().find_map(|l| l.strip_prefix("KO:")) {
            return Err(why.trim().to_owned());
        }
        if !ok {
            return Err(failure(command, &text));
        }
        Ok(lines.filter(|l| *l != "OK").map(str::to_owned).collect())
    }

    /// `adb shell <command>`, for at most `limit`: what it printed, or why it failed.
    pub(crate) fn shell(&self, command: &str, limit: Duration) -> Result<String, String> {
        match self.run(&["shell", command], limit)? {
            (true, text) => Ok(text),
            (false, text) => Err(failure(command, &text)),
        }
    }

    /// `adb shell <command>` with its output whether or not it succeeded, as the stock tool's
    /// commands (`am`, `pm`) report refusals in their text: `(ok, output)`. The call runs through
    /// simee's own adb client where the device has one.
    pub fn shell_output(&self, command: &str, limit: Duration) -> Result<(bool, String), String> {
        self.run(&["shell", command], limit)
    }

    /// [`Adb::shell_output`] with `script` on no host process's command line, for a line that
    /// holds a secret (a screen lock PIN): simee's own adb client sends it over its socket, and the
    /// `adb` binary gets it on its input (`adb shell -T`, whose guest shell reads it from there and
    /// exits with its status), so `ps` on the host never shows it. Errors never hold `script`.
    pub fn shell_unlisted(&self, script: &str, limit: Duration) -> Result<(bool, String), String> {
        use crate::adb::AdbOps;
        if let Some(native) = &self.native {
            match native.shell(script, limit) {
                Err(crate::adb::OpError::NotRun(_)) if native.fallback => {}
                Ok(r) => return Ok((r.ok, r.text)),
                Err(e) => return Err(e.message().replace(script, "***")),
            }
        }
        let what = format!("adb -s {} shell -T (a line on its input)", self.serial);
        let mut adb = Command::new(self.binary()?);
        adb.args(["-s", &self.serial, "shell", "-T"]);
        let ran = capture(&mut adb, Some(format!("{script}\n").into_bytes()), limit, [1 << 20; 2], &what)?;
        if ran.timed_out {
            return Err(format!("`{what}` timed out after {limit:?}; stopped it"));
        }
        let mut text = String::from_utf8_lossy(&ran.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&ran.stderr));
        Ok((ran.code == Some(0), text))
    }

    /// Installs an app over the one of the same name, if any: an `.apk` with `adb install -r`, an
    /// `.aab` or `.apks` through `bundletool` when the host has it.
    pub fn install(&self, path: &Path) -> Result<(), String> {
        if !path.is_file() {
            return Err(format!("{} isn't a file", path.display()));
        }
        match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("apk") => {
                let (ok, text) = self.run(&["install", "-r", &path.to_string_lossy()], self.deadlines.install)?;
                install_result(ok, &text)
            }
            Some("aab") => self.install_apks(&self.build_apks(path, &Bundle::default())?.apks, &[], &Options::default()),
            Some("apks") => self.install_apks(path, &[], &Options::default()),
            _ => Err(format!("{} isn't an .apk, .apks or .aab", path.display())),
        }
    }

    /// `pm uninstall`.
    pub fn uninstall(&self, package: &str) -> Result<(), String> {
        self.uninstall_for(package, None)
    }

    /// `pm uninstall [--user id]`: with a user, the app is removed for that user only. `pm` takes
    /// a user id there, so `current` and `all` are refused.
    pub fn uninstall_for(&self, package: &str, user: Option<&sim_guest::intent::User>) -> Result<(), String> {
        self.uninstall_with(package, user, false)
    }

    /// [`Adb::uninstall_for`]; `keep_data` leaves the app's data and cache (`pm uninstall -k`), which
    /// the next install of an app with its name and key finds.
    pub fn uninstall_with(&self, package: &str, user: Option<&sim_guest::intent::User>, keep_data: bool) -> Result<(), String> {
        let package = package_name(package)?;
        let keep = if keep_data { "-k " } else { "" };
        let flag = match user {
            None => keep.to_owned(),
            Some(sim_guest::intent::User::Id(id)) => format!("{keep}--user {id} "),
            Some(other) => return Err(format!("`user` for uninstall must be a user id, not `{}`", other.arg())),
        };
        install_result(true, &self.shell(&format!("pm uninstall {flag}{package}"), self.deadlines.install)?)
    }

    /// [`Adb::uninstall_for`], told apart from an uninstall of a package that isn't installed
    /// (#4205): `Ok(false)` when nothing was left to remove: with a user, `pm` said `not installed
    /// for <id>` (or failed with `DELETE_FAILED_INTERNAL_ERROR` and `pm path --user` finds nothing);
    /// without one, `pm` failed with `DELETE_FAILED_INTERNAL_ERROR` and no user has the package
    /// (`pm uninstall` removes it for all users, `pm path` alone asks about one). Any other failure
    /// stays an error.
    pub fn uninstall_if_installed(&self, package: &str, user: Option<&sim_guest::intent::User>, keep_data: bool) -> Result<bool, String> {
        match self.uninstall_with(package, user, keep_data) {
            Ok(()) => Ok(true),
            Err(e) if matches!(user, Some(sim_guest::intent::User::Id(id)) if sim_core::already::pm_uninstall_not_installed_for_user(&e, *id)) => {
                Ok(false)
            }
            Err(e) if sim_core::already::pm_uninstall_found_nothing(&e) && !self.is_installed_for(package, user)? => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// [`Adb::is_installed`] for `user`, or for any user on the device when there is none.
    pub fn is_installed_for(&self, package: &str, user: Option<&sim_guest::intent::User>) -> Result<bool, String> {
        if user.is_some() {
            return self.is_installed(package, user);
        }
        let (_, out) = self.shell_output("pm list users", self.deadlines.query)?;
        for u in sim_guest::android_users::parse_list_exact(&out)? {
            if self.is_installed(package, Some(&sim_guest::intent::User::Id(u.id)))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether `pm path` knows `package` for `user` (`pm path --user id`; without one, the user `pm`
    /// defaults to). It prints nothing, and exits 1, for one it doesn't.
    pub fn is_installed(&self, package: &str, user: Option<&sim_guest::intent::User>) -> Result<bool, String> {
        let flag = match user {
            Some(sim_guest::intent::User::Id(id)) => format!("--user {id} "),
            _ => String::new(),
        };
        let command = format!("pm path {flag}{}", package_name(package)?);
        match self.run(&["shell", &command], self.deadlines.query)? {
            (true, text) => Ok(!text.trim().is_empty()),
            (false, text) if text.trim().is_empty() => Ok(false),
            (false, text) => Err(failure(&command, &text)),
        }
    }

    /// Starts the app's own launcher activity, the first one its package lists (an app can have
    /// more than one, as a debug build with LeakCanary's "Leaks" alias does, where resolving one
    /// gives the system's chooser), and returns it with the app's process id ([`Adb::wait_pid`]). With
    /// `restart` a running instance is stopped first (`am start -S`); without, it is brought to
    /// the front.
    pub fn launch(&self, package: &str, restart: bool) -> Result<Launched, String> {
        let package = package_name(package)?;
        let launcher = self.launcher(package, None)?;
        let stop = if restart { " -S" } else { "" };
        let line = format!("am start -W{stop} {} -n {}", launcher.intent(), shell_quote(&launcher.component));
        let since = Instant::now();
        let started = self.shell(&line, self.deadlines.start)?;
        if let Some(error) = am_error(&started) {
            return Err(format!("launching {package}: {error}"));
        }
        Ok(Launched { pid: self.started_pid(&launcher.component, since)?, activity: launcher.component })
    }

    /// [`Adb::wait_pid`] for a start sent at `since`: an app with no process left that has crashed
    /// since then is an error with the crash (#5128). `None` is one that is gone with no crash logged.
    pub fn started_pid(&self, activity: &str, since: Instant) -> Result<Option<u32>, String> {
        if let Some(pid) = self.wait_pid(activity)? {
            return Ok(Some(pid));
        }
        let package = package_name(activity.split('/').next().unwrap_or(activity))?;
        // The device's clock names the start: the log is asked for what is younger than it.
        let line = format!("logcat -b crash -d -v raw -T \"$(($(date +%s) - {})).0\"", since.elapsed().as_secs() + 1);
        let log = self.shell(&line, self.deadlines.query).unwrap_or_default();
        match sim_guest::launch::crash_of(&log, package) {
            Some(crash) => Err(format!("{package} crashed as it started: {crash} (`crash_reports` has the stack)")),
            None => Ok(None),
        }
    }

    /// Waits up to `pid_wait` for the app of `activity` (`com.example.app/.MainActivity`), just started:
    /// the process named for its package, else the one the activity is declared in (#3935; the Google
    /// app's launcher activity runs in `…googlequicksearchbox:search`, and nothing is named for its
    /// package). The device is asked which one that is only when the first look finds no process.
    pub fn wait_pid(&self, activity: &str) -> Result<Option<u32>, String> {
        let package = package_name(activity.split('/').next().unwrap_or(activity))?;
        let deadline = Instant::now() + self.pid_wait;
        let mut own = None;
        loop {
            if let Some(pid) = self.pid(package)? {
                return Ok(Some(pid));
            }
            if let Some(process) = own.get_or_insert_with(|| self.activity_process(activity))
                && let Some(pid) = self.pid(process)?
            {
                return Ok(Some(pid));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            sleep(PID_POLL);
        }
    }

    /// The process `activity` is declared in, when that isn't the one named for its package.
    fn activity_process(&self, activity: &str) -> Option<String> {
        let found = self.shell(&format!("cmd package resolve-activity -n {}", shell_quote(activity)), self.deadlines.query).ok()?;
        own_process(&found).map(str::to_owned)
    }

    /// Waits up to `limit` until `package` is the app in front (`foreground`'s resumed activity),
    /// polling every `PID_POLL`; a failed read is retried until the deadline, and the error names
    /// who was in front last or the last read error.
    pub fn wait_foreground(&self, package: &str, limit: Duration) -> Result<(), String> {
        let package = package_name(package)?;
        let deadline = Instant::now() + limit;
        let mut why;
        loop {
            match self.foreground() {
                Ok(f) if f.bundle_id.as_deref() == Some(package) => return Ok(()),
                Ok(f) => why = format!("in front: {}", f.bundle_id.as_deref().unwrap_or("nothing")),
                Err(e) => why = format!("last read failed: {e}"),
            }
            if Instant::now() >= deadline {
                return Err(format!("{package} didn't come to the front within {} ms ({why})", limit.as_millis()));
            }
            sleep(PID_POLL);
        }
    }

    /// `package`'s launcher activity (a checked package name) for `user` (`None`: the current one),
    /// else the one only a TV's launcher lists.
    pub fn launcher(&self, package: &str, user: Option<&sim_guest::intent::User>) -> Result<LauncherActivity, String> {
        use sim_guest::intent::User;
        // An activity is looked up for one user: with `all`, the current one's.
        let one = user.filter(|u| **u != User::All);
        let user = one.map(|u| format!("--user {} ", u.arg())).unwrap_or_default();
        for (leanback, intent) in [(false, LAUNCHER_INTENT), (true, LEANBACK_INTENT)] {
            let line = format!("cmd package query-activities --brief --components {user}{intent} {package}");
            if let Some(component) = launcher_component(&self.shell(&line, self.deadlines.query)?, package) {
                return Ok(LauncherActivity { component, leanback });
            }
        }
        if let Ok(false) = self.is_installed_for(package, one) {
            return Err(format!("`{package}` isn't installed on this device: `apps` lists the packages that are"));
        }
        Err(format!("{package} has no launcher activity (is it installed? `apps` lists what is)"))
    }

    /// One `am start -W` of `activity`, parsed (`-S` stops a running instance first).
    fn start_w(&self, activity: &LauncherActivity, stop: bool) -> Result<AmStart, String> {
        let stop = if stop { " -S" } else { "" };
        let line = format!("am start -W{stop} {} -n {}", activity.intent(), shell_quote(&activity.component));
        let out = self.shell(&line, self.deadlines.start)?;
        parse_am_start(&out)
    }

    /// Times `runs` starts of the app of `kind` (#166) with `am start -W`, whose `TotalTime` is the
    /// logcat `Displayed` time. Cold stops the app first (`-S`). Warm and hot first start it, then
    /// before each timed start press Back (the activity finishes, the process lives) or Home (the
    /// task goes to the background), let the system settle for `KEY_SETTLE` and wait until the app
    /// has stopped. A start whose `LaunchState` isn't the kind asked for (a warm start that found no
    /// process) or that has no `TotalTime` is left out and named in `discarded`; the app is started again before the next one, and the call
    /// gives up after twice as many starts as `runs`.
    ///
    /// `setup` can compile the app first, start another activity, drop the page cache before each cold start and
    /// wait for each start's `Fully drawn` line.
    pub fn startup_time(&self, package: &str, kind: StartKind, runs: usize, setup: StartupSetup<'_>) -> Result<Startup, String> {
        let package = package_name(package)?;
        let root = if setup.drop_caches { Some(self.root_words()?) } else { None };
        let named = |component| LauncherActivity { component, leanback: false };
        let activity = match setup.activity {
            Some(a) if a.contains('/') => named(a.to_owned()),
            Some(a) => named(format!("{package}/{a}")),
            None => self.launcher(package, None)?,
        };
        let compiled = setup.compilation.map(|filter| self.compile(package, filter)).transpose()?;
        let key = match kind {
            StartKind::Cold => None,
            StartKind::Warm => Some(KEYCODE_BACK),
            StartKind::Hot => Some(KEYCODE_HOME),
        };
        let (mut timed, mut discarded, mut primed, mut fully_drawn) = (Vec::new(), Vec::new(), false, Vec::new());
        for _ in 0..runs * 2 {
            if timed.len() == runs {
                break;
            }
            if let Some(key) = key {
                if !primed {
                    self.start_w(&activity, true)?;
                    sleep(KEY_SETTLE);
                    primed = true;
                }
                self.shell(&format!("input keyevent {key}"), self.deadlines.query)?;
                sleep(KEY_SETTLE);
                self.await_stopped(package)?;
            }
            if let Some(root) = root {
                // Stopped first: the pages a running app maps stay in the cache.
                self.shell(&format!("am force-stop {package}"), self.deadlines.query)?;
                self.shell(&format!("{root}sh -c 'sync; echo 3 > /proc/sys/vm/drop_caches'"), self.deadlines.start)?;
            }
            let since = setup.fully_drawn.map(|_| self.epoch_ms()).transpose()?;
            let start = self.start_w(&activity, kind == StartKind::Cold)?;
            match (start.state.as_deref(), start.total_ms) {
                (Some(state), Some(_)) if !kind.matches(state) => {
                    discarded.push(state.to_owned());
                    primed = false;
                }
                (_, Some(ms)) => {
                    timed.push(ms);
                    if let (Some(wait), Some(since)) = (setup.fully_drawn, since) {
                        fully_drawn.push(self.await_fully_drawn(package, since, wait)?);
                    }
                }
                (state, None) => {
                    discarded.push(format!("{} with no TotalTime", state.unwrap_or("a start")));
                    primed = false;
                }
            }
        }
        if timed.is_empty() {
            return Err(format!("none of the starts of {package} was a {} start (`LaunchState`: {})", kind.name(), discarded.join(", ")));
        }
        Ok(Startup { activity: activity.component, runs: timed, discarded, fully_drawn, compiled })
    }

    /// What runs a command as root here: nothing when adbd is root, else `su 0`.
    fn root_words(&self) -> Result<&'static str, String> {
        for prefix in ["", "su 0 "] {
            let (ok, out) = self.run(&["shell", &format!("{prefix}id")], self.deadlines.query)?;
            if ok && out.contains("uid=0(") {
                return Ok(prefix);
            }
        }
        Err("`drop_caches` needs a root shell (`adb root`, or `su`), and this device gives neither: use an image without Google Play"
            .into())
    }

    /// Compiles `package` with `filter`, and the filter its code then reads as compiled with.
    fn compile(&self, package: &str, filter: &str) -> Result<String, String> {
        let out = self.shell(&format!("cmd package compile -m {filter} -f {package}"), self.deadlines.install)?;
        if !out.lines().any(|l| l.trim() == "Success") {
            return Err(format!("`cmd package compile -m {filter}` failed for {package}: {}", out.trim()));
        }
        let dump = self.shell(&format!("dumpsys package {package}"), self.deadlines.query)?;
        Ok(sim_core::startup::compiled(&dump, package).unwrap_or_else(|| "unknown".into()))
    }

    /// The device's clock, which its log is stamped with, in milliseconds.
    fn epoch_ms(&self) -> Result<u64, String> {
        let out = self.shell("date +%s.%N", self.deadlines.query)?;
        let seconds: f64 = out.trim().parse().map_err(|_| format!("`date +%s.%N` answered {:?}", out.trim()))?;
        Ok((seconds * 1000.0) as u64)
    }

    /// The first `Fully drawn` time `package` logged since `since_ms`, waited for up to `wait`.
    fn await_fully_drawn(&self, package: &str, since_ms: u64, wait: Duration) -> Result<Option<u64>, String> {
        let deadline = Instant::now() + wait;
        // From the start's time, not a count of lines: logcat counts before it filters, so an app
        // that logs a lot as it starts would push the line out.
        let read = format!("logcat -d -v epoch -T {}.{:03} -s ActivityTaskManager:I ActivityManager:I", since_ms / 1000, since_ms % 1000);
        loop {
            let log = self.shell(&read, self.deadlines.query)?;
            if let Some(report) = sim_core::fully_drawn::reports(&log, package, since_ms).first() {
                return Ok(Some(report.ms));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            sleep(PID_POLL);
        }
    }

    /// Waits until no activity of `package` is in front or on its way out, `STOP_LIMIT` at most.
    fn await_stopped(&self, package: &str) -> Result<(), String> {
        let deadline = Instant::now() + STOP_LIMIT;
        while leaving(&self.shell("dumpsys activity activities", self.deadlines.query)?, package) && Instant::now() < deadline {
            sleep(PID_POLL);
        }
        Ok(())
    }

    /// The process named `package` (a package, or a process of one; the caller checked the name), if
    /// one runs. toybox's `pidof` exits 1 when none does, and adb passes that on: a failure with no
    /// output is "no process (yet)", not an error.
    pub fn pid(&self, package: &str) -> Result<Option<u32>, String> {
        let command = format!("pidof -s {package}");
        match self.run(&["shell", &command], self.deadlines.query)? {
            (true, text) => Ok(parse_pid(&text)),
            (false, text) if text.trim().is_empty() => Ok(None),
            (false, text) => Err(failure(&command, &text)),
        }
    }

    /// `am force-stop`.
    pub fn terminate(&self, package: &str) -> Result<(), String> {
        self.terminate_for(package, None)
    }

    /// `am force-stop [--user id|current|all]`.
    pub fn terminate_for(&self, package: &str, user: Option<&sim_guest::intent::User>) -> Result<(), String> {
        let package = package_name(package)?;
        let flag = user.map(|u| format!("--user {} ", u.arg())).unwrap_or_default();
        self.shell(&format!("am force-stop {flag}{package}"), self.deadlines.query).map(|_| ())
    }

    /// [`Adb::terminate_for`], with whether the package had a process (`pidof`) when it ran
    /// (#4205): `false` means it wasn't running, which the caller answers as already stopped. The
    /// stop runs either way, so a process `pidof` doesn't match (a `:service` one) still goes.
    pub fn terminate_reporting(&self, package: &str, user: Option<&sim_guest::intent::User>) -> Result<bool, String> {
        let running = self.pid(package_name(package)?)?.is_some();
        self.terminate_for(package, user)?;
        Ok(running)
    }

    /// The installed packages, sorted: the third-party ones, or with `all` the system's too.
    pub fn apps(&self, all: bool) -> Result<Vec<String>, String> {
        Ok(parse_packages(&self.shell(if all { "pm list packages" } else { "pm list packages -3" }, self.deadlines.query)?))
    }

    /// What `app_info` reads of an installed app (#2443): `dumpsys package <package>`, and its base
    /// APK's signing block in three small `exec-out` reads (the end of central directory record,
    /// the block's footer, the block), never the whole APK; an APK with no block (signed with v1
    /// alone) is read for its signature files instead (the directory, each file's header and bytes). Not installed is an error; a signing
    /// block that can't be read is [`AppSources::signing_error`].
    pub fn app_sources(&self, package: &str) -> Result<AppSources, String> {
        let package = package_name(package)?;
        let dumpsys = self.shell(&format!("dumpsys package {package}"), self.deadlines.query)?;
        if !dumpsys.contains(&format!("Package [{package}]")) {
            return Err(format!("`{package}` isn't installed on {}", self.serial));
        }
        let base = self.apk_paths(package)?.into_iter().next();
        // Signing is extra: an unreadable or ZIP64 APK answers empty signing and says why.
        let (signing_block, v1_signatures, signing_error) = match &base {
            Some(apk) => match self.signing(apk) {
                Ok((block, v1)) => (block, v1, None),
                Err(e) => (None, Vec::new(), Some(e)),
            },
            None => (None, Vec::new(), None),
        };
        Ok(AppSources { dumpsys, base_apk: base, signing_block, v1_signatures, signing_error })
    }

    /// `times` as `dumpsys` prints them (`2026-12-02 11:30:00`, in the device's own zone) in Unix
    /// milliseconds, by the device's `date`, which knows the zone and its daylight saving. `None`
    /// for a text that is no such time, and for all of them where `date` takes no `-d`.
    pub fn local_times_ms(&self, times: &[&str]) -> Vec<Option<u64>> {
        let is_time = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'-' | b':' | b' '));
        let asked: Vec<&str> = times.iter().copied().filter(|t| is_time(t)).collect();
        if asked.is_empty() {
            return vec![None; times.len()];
        }
        let command = asked.iter().map(|t| format!("date -d '{t}' +%s 2>/dev/null || echo -")).collect::<Vec<_>>().join("; ");
        let out = self.shell(&command, self.deadlines.query).unwrap_or_default();
        let mut read = out.lines().map(|l| l.trim().parse::<u64>().ok().and_then(|s| s.checked_mul(1000)));
        times.iter().map(|t| if is_time(t) { read.next().flatten() } else { None }).collect()
    }

    /// The signing of the APK at `apk` on the device: its v2/v3 block, or with none (`None`) the
    /// v1 signature files of an APK signed with that alone (#2675).
    fn signing(&self, apk: &str) -> Result<ApkSigning, String> {
        use sim_apk::apk_sign::{TAIL_LEN, end_record};
        let q = shell_quote(apk);
        let tail = self.exec_out(&format!("tail -c {TAIL_LEN} {q}"), TAIL_LEN as usize + 1)?;
        let (cd, cd_size) = end_record(&tail).ok_or_else(|| format!("{apk} isn't a ZIP file this can read"))?;
        if let Some(block) = self.signing_block(&q, cd)? {
            return Ok((Some(block), Vec::new()));
        }
        Ok((None, self.v1_signatures(&q, cd, cd_size)?))
    }

    /// The `len` bytes at `start` of the file `q` (shell-quoted); `tail -c +N` counts from 1. Fewer
    /// are an error: `exec-out` exits 0 also when adb loses the device halfway (#5894).
    fn range(&self, q: &str, start: u64, len: u64) -> Result<Vec<u8>, String> {
        let read = self.exec_out(&format!("tail -c +{} {q} | head -c {len}", start + 1), len as usize + 1)?;
        if read.len() as u64 != len {
            return Err(format!(
                "reading {q} gave {} of {len} bytes: adb may have lost its connection to the device. Try again",
                read.len()
            ));
        }
        Ok(read)
    }

    /// The v2/v3 signing block just before the central directory at `cd`; `None` when it has none.
    fn signing_block(&self, q: &str, cd: u64) -> Result<Option<Vec<u8>>, String> {
        use sim_apk::apk_sign::{FOOTER_LEN, block_len};
        let Some(footer_at) = cd.checked_sub(FOOTER_LEN) else { return Ok(None) };
        let footer = self.range(q, footer_at, FOOTER_LEN)?;
        let Some(len) = block_len(&footer) else { return Ok(None) };
        let Some(start) = cd.checked_sub(len) else { return Ok(None) };
        self.range(q, start, len).map(Some)
    }

    /// The `META-INF/*.RSA|DSA|EC` files of the APK `q`, inflated: the central directory, then
    /// each file's local header and bytes, small ranges all (#2675).
    fn v1_signatures(&self, q: &str, cd: u64, cd_size: u64) -> Result<Vec<Vec<u8>>, String> {
        use sim_apk::apk_sign::{LOCAL_HEADER_LEN, MAX_DIRECTORY, data_offset, signature_entries, v1_signature};
        if cd_size > MAX_DIRECTORY {
            return Ok(Vec::new());
        }
        let directory = self.range(q, cd, cd_size)?;
        let mut files = Vec::new();
        for entry in signature_entries(&directory) {
            let local = self.range(q, entry.offset, LOCAL_HEADER_LEN)?;
            let Some(at) = data_offset(&entry, &local) else { continue };
            let data = self.range(q, at, entry.compressed)?;
            files.extend(v1_signature(&entry, &data));
        }
        Ok(files)
    }

    /// `dumpsys jobscheduler`, for `package`'s jobs when one is given (#2513): the whole dump of
    /// the service. A package that isn't installed prints nothing of its own.
    pub fn dump_jobs(&self, package: Option<&str>) -> Result<String, String> {
        let command = match package {
            Some(p) => format!("dumpsys jobscheduler {}", sim_guest::background_work::package_arg(p)?),
            None => "dumpsys jobscheduler".to_owned(),
        };
        self.shell(&command, self.deadlines.query)
    }

    /// `dumpsys alarm`, which has no package filter (#2513).
    pub fn dump_alarms(&self) -> Result<String, String> {
        self.shell("dumpsys alarm", self.deadlines.query)
    }

    /// `cmd jobscheduler run` for one of `package`'s jobs (#2513), its output whether or not it
    /// exited 0: it prints why a job didn't start and may exit 0 or not by release.
    pub fn run_job(&self, package: &str, job: &sim_guest::background_work::Target, force: bool) -> Result<String, String> {
        let command = sim_guest::background_work::run_command(sim_guest::background_work::package_arg(package)?, job, force)?;
        Ok(self.run(&["shell", &command], self.deadlines.query)?.1)
    }

    /// WorkManager's work as the log has it (#2513), from `since` on or all of it.
    pub fn logged_work(&self, since: Option<&str>) -> Result<Vec<sim_guest::background_work::Work>, String> {
        let log = self.shell(&sim_guest::background_work::diagnostics_command(since), self.deadlines.query)?;
        Ok(sim_guest::background_work::parse_work(&log))
    }

    /// Asks `package`'s WorkManager to log its work, and returns the device's time just before.
    pub fn ask_for_work(&self, package: &str) -> Result<String, String> {
        let since = sim_guest::background_work::parse_now(&self.shell("date +%s.%N", self.deadlines.query)?)?;
        let package = sim_guest::background_work::package_arg(package)?;
        let action = sim_guest::background_work::DIAGNOSTICS_ACTION;
        let out = self.shell(&format!("am broadcast -a {action} -p {package}"), self.deadlines.start)?;
        match am_error(&out) {
            Some(e) => Err(format!("asking {package} for its WorkManager work: {e}")),
            None => Ok(since),
        }
    }

    /// Presses Android keys with `adb shell input` (#2437): `command` is
    /// [`sim_core::keys::stock_command`]'s, holding the keys for up to `hold`. `input` prints an
    /// `Error:` line (and may still exit 0) for a key or option it doesn't take.
    pub fn input_keys(&self, command: &str, hold: Duration) -> Result<(), String> {
        let out = self.shell(command, self.deadlines.query + hold)?;
        match out.lines().find(|l| l.contains("Error") || l.contains("Exception")) {
            Some(line) => Err(format!("{command}: {}", line.trim())),
            None => Ok(()),
        }
    }

    /// Runs one `input` command of [`sim_core::input`] (#2452), allowing it `lasting` beyond the
    /// usual query deadline (a swipe blocks for its duration). `input` exits 0 on most failures,
    /// so its output is read for them.
    pub fn input(&self, command: &str, lasting: Duration) -> Result<(), String> {
        let out = self.shell(command, self.deadlines.query + lasting)?;
        sim_core::input::check_output(command, &out)
    }

    /// Opens `url` in `package`, or with whatever handles it (`am start -a android.intent.action.VIEW -d`).
    pub fn open_url(&self, url: &str, package: Option<&str>) -> Result<(), String> {
        let url = checked_url(url)?;
        let only = package.map(|p| format!(" -p {}", shell_quote(p))).unwrap_or_default();
        let started = self.shell(&format!("am start -a android.intent.action.VIEW -d {}{only}", shell_quote(url)), self.deadlines.start)?;
        match am_error(&started) {
            Some(error) => Err(format!("opening {url}: {error}")),
            None => Ok(()),
        }
    }
}

/// Runs `command` with its output captured, for at most `limit`: whether it succeeded, then its
/// stdout and stderr. Past `limit` it is killed through its own handle (so only that process,
/// never one reusing its PID) and the error names `what`. Output is read as it comes, so the
/// call returns once the command exits even when a process it started still holds its pipes.
pub(crate) fn output_within(command: &mut Command, limit: Duration, what: &str) -> Result<(bool, String, String), String> {
    let ran = capture(command, None, limit, [usize::MAX; 2], what)?;
    if ran.timed_out {
        return Err(format!("`{what}` timed out after {limit:?}; stopped it"));
    }
    let [stdout, stderr] = [ran.stdout, ran.stderr].map(|b| String::from_utf8_lossy(&b).into_owned());
    Ok((ran.code == Some(0), stdout, stderr))
}

/// How long [`capture`] waits, after the command has exited, for a process it left holding its pipes.
const PIPE_GRACE: Duration = Duration::from_secs(1);

#[cfg(test)]
thread_local! {
    /// Tests: how long [`capture`] waits on this thread for a process left holding its pipes, in
    /// place of [`PIPE_GRACE`].
    pub(crate) static TEST_PIPE_GRACE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// The most bytes `screencap -p` may print: a 4K RGBA screen's PNG is well under it.
const SCREENCAP_CAP: usize = 128 << 20;
/// How long one `screencap -p` may take on a loaded guest.
const SCREENCAP_LIMIT: Duration = Duration::from_secs(30);
/// What every PNG starts with.
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// The IEND chunk every complete PNG ends with: length 0, type, CRC.
const PNG_END: &[u8] = b"\0\0\0\0IEND\xae\x42\x60\x82";

impl Adb {
    /// The screen as `adb exec-out screencap -p` prints it (the stock path of `screenshot`,
    /// #2428): width, height and the PNG's bytes, through the `adb` binary only (never simee's own
    /// adb client: this is the stock tool's answer). `display` is screencap's `-d` display id.
    pub fn screencap_png(&self, display: Option<u64>) -> Result<(u32, u32, Vec<u8>), String> {
        let adb = self.binary()?;
        let mut args = vec!["-s".to_owned(), self.serial.clone(), "exec-out".into(), "screencap".into(), "-p".into()];
        if let Some(id) = display {
            args.extend(["-d".to_owned(), id.to_string()]);
        }
        let what = format!("adb {}", args.join(" "));
        let ran = capture(Command::new(adb).args(&args), None, SCREENCAP_LIMIT, [SCREENCAP_CAP, 1 << 16], &what)?;
        if ran.timed_out {
            return Err(format!("`{what}` timed out after {SCREENCAP_LIMIT:?}; stopped it"));
        }
        if ran.truncated {
            return Err(format!("`{what}` printed more than {SCREENCAP_CAP} bytes; stopped it"));
        }
        let said = |out: &[u8]| {
            let text = format!("{}{}", String::from_utf8_lossy(&ran.stderr), String::from_utf8_lossy(out));
            text.trim().lines().last().unwrap_or("no output").to_owned()
        };
        if ran.code != Some(0) {
            return Err(format!("`{what}` failed: {}", said(&ran.stdout)));
        }
        screencap_png_body(ran.stdout).map_err(|(why, out)| format!("`{what}` {why}: {}", said(&out)))
    }
}

/// What screencap printed when it held no whole PNG: why, and the text to quote.
type NoPng = (&'static str, Vec<u8>);

/// The PNG in what `exec-out screencap -p` printed: `exec-out` has no separate stderr, so a
/// warning screencap prints (`[Warning] Multiple displays were found...`) can come first, and is
/// cut off. No PNG signature, or a body without its IEND chunk (a cut-off transfer), is an error
/// with what was printed.
fn screencap_png_body(mut out: Vec<u8>) -> Result<(u32, u32, Vec<u8>), NoPng> {
    let Some(start) = out.windows(PNG_SIGNATURE.len()).position(|w| w == PNG_SIGNATURE) else {
        return Err(("printed no PNG", out));
    };
    out.drain(..start);
    if !out.ends_with(PNG_END) {
        out.clear();
        return Err(("printed a PNG cut short (no IEND chunk)", out));
    }
    match sim_core::frame::png_size(&out) {
        Some((w, h)) => Ok((w, h, out)),
        None => Err(("printed no PNG header", Vec::new())),
    }
}

/// What [`capture`] collected.
#[derive(Debug, Default)]
pub(crate) struct Captured {
    /// The exit status; `None` when it was stopped (past its time or its cap) or died of a signal.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// A stream reached its cap and was cut there.
    pub truncated: bool,
    /// It ran past its time.
    pub timed_out: bool,
    /// It was stopped, at a cap or past its time, while it still ran: it never exited by itself.
    pub stopped: bool,
}

/// [`output_within`]'s run, keeping at most `caps` bytes of stdout and of stderr: a stream that
/// reaches its cap while the command runs stops it (`truncated`, `stopped`), as running past `limit`
/// does (`timed_out`, `stopped`). One that reaches it in what is read after the command exited is
/// only cut (`truncated`), the command's status kept. `stdin`, when given, is written to the
/// command's input from a thread of its own (so a command that writes before it reads can't stall
/// it) and then closed; without it the input is null.
pub(crate) fn capture(
    command: &mut Command,
    stdin: Option<Vec<u8>>,
    limit: Duration,
    caps: [usize; 2],
    what: &str,
) -> Result<Captured, String> {
    /// How often a quiet command is checked for having exited.
    const TICK: Duration = Duration::from_millis(20);
    let deadline = crate::clock::now(crate::clock::Scope::Call)
        .checked_add(limit)
        .ok_or_else(|| format!("`{what}`: a time limit of {limit:?} is too long"))?;
    let mut child = command
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't run {}: {e}", Path::new(command.get_program()).display()))?;
    if let (Some(bytes), Some(mut input)) = (stdin, child.stdin.take()) {
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = input.write_all(&bytes);
        });
    }
    let (tx, rx) = mpsc::channel::<(usize, Option<Vec<u8>>)>();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
    ];
    let mut open = 0;
    for (i, pipe) in pipes.into_iter().enumerate() {
        let Some(mut pipe) = pipe else { continue };
        open += 1;
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) if tx.send((i, Some(buf[..n].to_vec()))).is_ok() => {}
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    _ => break,
                }
            }
            let _ = tx.send((i, None));
        });
    }
    drop(tx);
    let mut ran = Captured::default();
    let mut out = [Vec::new(), Vec::new()];
    // Keeps what fits of `bytes` under stream `i`'s cap; whether any didn't fit.
    let keep = |out: &mut [Vec<u8>; 2], i: usize, bytes: &[u8]| {
        let room = caps[i].saturating_sub(out[i].len());
        out[i].extend_from_slice(&bytes[..bytes.len().min(room)]);
        bytes.len() > room
    };
    let status = loop {
        let left = deadline.saturating_duration_since(crate::clock::now(crate::clock::Scope::Call));
        if open > 0 && !left.is_zero() {
            match rx.recv_timeout(left.min(TICK)) {
                Ok((i, Some(bytes))) => {
                    if keep(&mut out, i, &bytes) {
                        ran.truncated = true;
                        break None;
                    }
                    continue;
                }
                Ok((_, None)) => {
                    open -= 1;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => open = 0,
                Err(RecvTimeoutError::Timeout) => {}
            }
        } else if !left.is_zero() {
            // Both pipes closed: the command is exiting.
            sleep(left.min(Duration::from_millis(1)));
        }
        if let Some(status) = child.try_wait().map_err(|e| format!("`{what}`: {e}"))? {
            break Some(status);
        }
        if crate::clock::now(crate::clock::Scope::Call) >= deadline {
            crate::clock::expired();
            ran.timed_out = true;
            break None;
        }
    };
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        ran.stopped = true;
    }
    // What it wrote last, or before it was stopped, may still be on its way from the readers. A
    // process it left holding the pipes gets a moment, not the deadline. The moment is long enough
    // for readers a loaded host hasn't run yet to hand over what the pipes hold: a command whose
    // pipes all close is done at once, so only a process that keeps them pays it.
    #[cfg(test)]
    let pipe_grace = TEST_PIPE_GRACE.get().unwrap_or(PIPE_GRACE);
    #[cfg(not(test))]
    let pipe_grace = PIPE_GRACE;
    let grace = Instant::now() + pipe_grace;
    while open > 0 {
        match rx.recv_timeout(grace.saturating_duration_since(Instant::now())) {
            Ok((i, Some(bytes))) => ran.truncated |= keep(&mut out, i, &bytes),
            Ok((_, None)) => open -= 1,
            Err(_) => break,
        }
    }
    ran.code = status.and_then(|s| s.code());
    [ran.stdout, ran.stderr] = out;
    Ok(ran)
}

/// `name` if it is a package name: dot-separated segments of letters, digits and underscores,
/// each starting with a letter, at least two (Android's rule), so it is safe in a shell line.
pub fn package_name(name: &str) -> Result<&str, String> {
    sim_guest::wear::package_name(name)
}

/// `url` if it starts with a scheme (`https:`, `myapp:`).
fn checked_url(url: &str) -> Result<&str, String> {
    let scheme_end = url.find(':').unwrap_or(0);
    let scheme = &url[..scheme_end];
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if valid { Ok(url) } else { Err(format!("`{url}` isn't a URL (it needs a scheme, like https://example.com)")) }
}

/// `s` as one word for the guest's shell.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The outcome of `pm uninstall` and `adb install`, which print `Success` or `Failure [REASON]`
/// and exit 0 or not depending on the adb version.
fn install_result(ok: bool, text: &str) -> Result<(), String> {
    let says_success = text.lines().any(|l| l.trim() == "Success");
    if says_success && !text.contains("Failure") {
        return Ok(());
    }
    let reason = text.lines().rev().find(|l| l.contains("Failure") || l.contains("Error")).unwrap_or("").trim();
    if reason.is_empty() && ok {
        return Err(format!("no `Success` in: {}", text.trim()));
    }
    Err(failure("adb", if reason.is_empty() { text } else { reason }))
}

/// An error from a command's output, its last line if it printed any. `device_lost` when it is adb
/// saying the device went away.
pub(crate) fn failure(what: &str, text: &str) -> String {
    let text = text.trim();
    let what = if adb_lost(text) { format!("device_lost: {what}") } else { what.to_owned() };
    if let Some(cause) = sim_core::shell_error::cause(text) {
        return format!("{what} failed: {cause}");
    }
    let line = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output");
    format!("{what} failed: {}", line.trim())
}

/// Whether adb's own error, not the command's output, says the device is gone.
fn adb_lost(text: &str) -> bool {
    text.lines()
        .map(|l| l.trim().trim_start_matches("adb: ").trim_start_matches("error: "))
        .any(|l| l == "device offline" || l == "no devices/emulators found" || (l.starts_with("device '") && l.ends_with("' not found")))
}

/// `package`'s first launcher component (`com.example.app/.MainActivity`) in `cmd package
/// query-activities --brief --components`'s output, which lists one per line in the launcher's
/// order (`query-receivers` prints receivers the same way). A component of another package (the
/// system's chooser) is never one.
pub(crate) fn launcher_component(out: &str, package: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| !l.contains(' ') && l.split_once('/').is_some_and(|(p, class)| p == package && !class.is_empty()))
        .map(str::to_owned)
}

/// What `am start` reports as an error (it exits 0 either way): the first `Error` line.
pub(crate) fn am_error(out: &str) -> Option<String> {
    out.lines().map(str::trim).find(|l| l.starts_with("Error") && !l.starts_with("Error type")).map(str::to_owned)
}

/// The activity's own `processName=` in `cmd package resolve-activity`'s output, which prints one only
/// when it isn't the package's name; the application's, printed after, is not it.
fn own_process(resolved: &str) -> Option<&str> {
    let activity = resolved.split("ApplicationInfo:").next()?;
    let name = activity.lines().find_map(|l| l.trim().strip_prefix("processName="))?;
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':'))).then_some(name)
}

/// The first process id `pidof` printed.
fn parse_pid(out: &str) -> Option<u32> {
    out.split_whitespace().next()?.parse().ok()
}

/// The names in `pm list packages`'s `package:<name>` lines, sorted.
pub(crate) fn parse_packages(out: &str) -> Vec<String> {
    let mut names: Vec<String> = out.lines().filter_map(|l| l.trim().strip_prefix("package:")).map(str::to_owned).collect();
    names.sort();
    names.dedup();
    names
}

/// `name` in the PATH's directories (`bundletool.bat` and the like on Windows).
fn on_path(name: &str) -> Option<PathBuf> {
    sim_core::exe::find(name)
}

/// Run against `testing`'s fake adb and emulator, which are unix only.
/// An APK's v2/v3 block, and with none its v1 signature files.
type ApkSigning = (Option<Vec<u8>>, Vec<Vec<u8>>);

/// What [`Adb::app_sources`] read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppSources {
    /// `dumpsys package <package>`'s whole output.
    pub dumpsys: String,
    /// The base APK's path on the device (`pm path`'s first).
    pub base_apk: Option<String>,
    /// The base APK's v2/v3 signing block, `None` for an APK signed with v1 alone.
    pub signing_block: Option<Vec<u8>>,
    /// With no block, the base APK's v1 (JAR) signature files, inflated (#2675).
    pub v1_signatures: Vec<Vec<u8>>,
    /// Why the signing block couldn't be read (an unreadable or ZIP64 APK); `None` when it was
    /// read or the APK has none.
    pub signing_error: Option<String>,
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::{fake_adb, fake_emulator};

    /// An adb that prints `out` for every call and records its arguments in `calls`.
    fn printing_adb(tag: &str, out: &[u8]) -> (PathBuf, Adb) {
        let dir = std::env::temp_dir().join(format!("sa-screencap-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("out"), out).expect("out");
        crate::testing::write_script(&dir.join("adb"), "d=\"$(dirname \"$0\")\"\necho \"$*\" >> \"$d/calls\"\ncat \"$d/out\"\n");
        let adb = Adb::bound(dir.join("adb"), "emulator-5554".into());
        (dir, adb)
    }

    #[test]
    fn screencap_reads_the_png_through_the_adb_binary() {
        let png = sim_core::frame::encode_rgba(2, 3, &[9; 24]).expect("png");
        let (dir, adb) = printing_adb("ok", &png);
        assert_eq!(adb.screencap_png(None), Ok((2, 3, png.clone())));
        assert_eq!(adb.screencap_png(Some(4619827259835644672)).map(|r| r.0), Ok(2));
        let calls = std::fs::read_to_string(dir.join("calls")).expect("calls");
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            ["-s emulator-5554 exec-out screencap -p", "-s emulator-5554 exec-out screencap -p -d 4619827259835644672"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unlisted_shell_line_goes_on_adbs_input_never_its_arguments() {
        let dir = std::env::temp_dir().join(format!("sa-unlisted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        // Records its arguments, then runs its input as the guest's shell would, exiting with its status.
        crate::testing::write_script(&dir.join("adb"), "d=\"$(dirname \"$0\")\"\necho \"$*\" >> \"$d/calls\"\nexec sh\n");
        let adb = Adb::bound(dir.join("adb"), "emulator-5554".into());
        assert_eq!(adb.shell_unlisted("echo 4821", Duration::from_secs(10)), Ok((true, "4821\n".into())));
        assert_eq!(adb.shell_unlisted("echo 4821 >&2; exit 3", Duration::from_secs(10)), Ok((false, "4821\n".into())));
        let calls = std::fs::read_to_string(dir.join("calls")).expect("calls");
        assert_eq!(calls.lines().collect::<Vec<_>>(), ["-s emulator-5554 shell -T"; 2]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn screencap_cuts_a_warning_before_the_png_and_refuses_a_cut_body() {
        let png = sim_core::frame::encode_rgba(2, 3, &[9; 24]).expect("png");
        let mut warned =
            b"[Warning] Multiple displays were found, but no display id was specified! Defaulting to the first display found.\n".to_vec();
        warned.extend_from_slice(&png);
        assert_eq!(screencap_png_body(warned), Ok((2, 3, png.clone())));
        let cut = png[..png.len() - 5].to_vec();
        assert_eq!(screencap_png_body(cut).map_err(|e| e.0), Err("printed a PNG cut short (no IEND chunk)"));
    }

    #[test]
    fn screencap_without_a_png_or_without_adb_says_why() {
        let (dir, adb) = printing_adb("bad", b"error: device offline\n");
        let e = adb.screencap_png(None).expect_err("no png");
        assert!(e.contains("printed no PNG") && e.contains("device offline"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
        let none = Adb::bound(PathBuf::new(), "emulator-5554".into());
        assert_eq!(none.screencap_png(None), Err(NO_ADB.into()));
    }

    #[test]
    fn package_names_are_checked_before_they_reach_a_shell() {
        assert_eq!(package_name("com.example.app"), Ok("com.example.app"));
        assert_eq!(package_name("com.example.app_2"), Ok("com.example.app_2"));
        for bad in ["a", "", "com.example;reboot", "com..app", "com.1app", "$(id).x", "com.example app", "-n.x"] {
            assert!(package_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn urls_need_a_scheme_and_are_quoted() {
        assert!(checked_url("https://example.com/a?b=1&c=2").is_ok());
        assert!(checked_url("myapp:open").is_ok());
        for bad in ["example.com", "a", "", "://x", "1http://x"] {
            assert!(checked_url(bad).is_err(), "{bad}");
        }
        assert_eq!(shell_quote("https://x/?a=1&b=it's"), r"'https://x/?a=1&b=it'\''s'");
    }

    #[test]
    fn install_and_uninstall_outcomes() {
        assert_eq!(install_result(true, "Performing Streamed Install\nSuccess\n"), Ok(()));
        assert_eq!(
            install_result(true, "Failure [DELETE_FAILED_INTERNAL_ERROR]\n"),
            Err("adb failed: Failure [DELETE_FAILED_INTERNAL_ERROR]".into())
        );
        assert_eq!(
            install_result(false, "Performing Streamed Install\nadb: failed to install a.apk: Failure [INSTALL_PARSE_FAILED_NOT_APK]\n"),
            Err("adb failed: adb: failed to install a.apk: Failure [INSTALL_PARSE_FAILED_NOT_APK]".into())
        );
        assert!(install_result(true, "").expect_err("silence isn't success").contains("no `Success`"));
        for gone in ["error: device offline", "adb: device 'emulator-5554' not found", "error: no devices/emulators found"] {
            let e = install_result(false, gone).expect_err("gone");
            assert_eq!(e, format!("device_lost: adb failed: {gone}"));
        }
        assert!(failure("app", "opened device 'x' not found\nodd").starts_with("app failed: "));
    }

    #[test]
    fn the_launcher_component_is_the_packages_first() {
        let app = "com.example.app";
        let leaky = "com.example.app/.MainActivity\ncom.example.app/leakcanary.internal.activity.LeakLauncherActivity\n";
        assert_eq!(launcher_component(leaky, app).as_deref(), Some("com.example.app/.MainActivity"));
        assert_eq!(launcher_component("com.example.app/.Main$Inner", app).as_deref(), Some("com.example.app/.Main$Inner"));
        // Without --components (an older guest) the component follows each match's details.
        let brief = "1 activities found:\n  Activity #0:\n    priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=false\n    com.example.app/.MainActivity\n";
        assert_eq!(launcher_component(brief, app).as_deref(), Some("com.example.app/.MainActivity"));
        assert_eq!(launcher_component("android/com.android.internal.app.ResolverActivity\n", app), None, "the chooser is never the app");
        assert_eq!(launcher_component("com.example.app2/.Main\n", app), None, "another package");
        assert_eq!(launcher_component("No activities found\n", app), None);
        assert_eq!(launcher_component("", app), None);
    }

    #[test]
    fn am_start_errors_are_found_in_its_output() {
        assert_eq!(am_error("Starting: Intent { }\nStatus: ok\nComplete\n"), None);
        assert_eq!(
            am_error("Starting: Intent { }\nError type 3\nError: Activity class {a/b} does not exist.\n").as_deref(),
            Some("Error: Activity class {a/b} does not exist.")
        );
        assert_eq!(am_error("Warning: Activity not started, its current task has been brought to the front\n"), None);
    }

    #[test]
    fn pids_and_package_lists_parse() {
        assert_eq!(parse_pid("4321\n"), Some(4321));
        assert_eq!(parse_pid("4321 4400\n"), Some(4321));
        assert_eq!(parse_pid(""), None);
        assert_eq!(parse_packages("package:b.x\r\npackage:a.x\n\nWarning: x\n"), ["a.x", "b.x"]);
    }

    struct Fixture {
        root: PathBuf,
        adb: Adb,
        calls: crate::testing::FakeAdb,
        _fake: crate::testing::FakeEmulator,
    }

    /// A running AVD whose adb is the fake.
    fn fixture(tag: &str) -> Fixture {
        let root = PathBuf::from("/tmp").join(format!("sa-apps-{tag}-{}", std::process::id()));
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let calls = fake_adb(&android);
        let _fake = fake_emulator(&android, "phone");
        let device = android.device("phone").expect("device");
        let adb = Adb { pid_wait: Duration::ZERO, ..device.adb(&android).expect("adb") };
        Fixture { root, adb, calls, _fake }
    }

    #[test]
    fn launch_resolves_the_activity_and_returns_the_pid() {
        let f = fixture("launch");
        assert_eq!(
            f.adb.launch("com.example.app", false),
            Ok(Launched { pid: Some(4321), activity: "com.example.app/.MainActivity".into() })
        );
        assert_eq!(
            f.calls.calls(),
            [
                "shell cmd package query-activities --brief --components -a android.intent.action.MAIN -c android.intent.category.LAUNCHER com.example.app",
                "shell am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -n 'com.example.app/.MainActivity'",
                "shell pidof -s com.example.app",
            ]
        );
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn launch_with_restart_stops_the_running_instance() {
        let f = fixture("restart");
        assert_eq!(f.adb.launch("com.example.app", true).map(|l| l.pid), Ok(Some(4321)));
        assert!(f.calls.calls()[1].starts_with("shell am start -W -S "), "{:?}", f.calls.calls());
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_cold_start_is_timed_with_a_stopping_am_start() {
        let f = fixture("cold");
        f.calls.put("start.times", b"500\n400\n450\n");
        let timed = f.adb.startup_time("com.example.app", StartKind::Cold, 3, StartupSetup::default()).expect("timed");
        assert_eq!(timed.runs, [500, 400, 450]);
        assert_eq!(timed.activity, "com.example.app/.MainActivity");
        assert!(timed.discarded.is_empty());
        let calls = f.calls.calls();
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert!(calls[1..].iter().all(|c| c.starts_with("shell am start -W -S ")), "{calls:?}");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_start_can_be_compiled_uncached_and_waited_for_until_it_is_fully_drawn() {
        let f = fixture("setup");
        f.calls.put("start.times", b"500\n400\n");
        f.calls.put("fully.drawn", b"  1798142251.100   568  588 I ActivityTaskManager: Fully drawn com.example.app/.Other: +1s234ms\n");
        let setup =
            StartupSetup { activity: Some(".Other"), compilation: Some("speed"), drop_caches: true, fully_drawn: Some(Duration::ZERO) };
        let timed = f.adb.startup_time("com.example.app", StartKind::Cold, 2, setup).expect("timed");
        assert_eq!((timed.activity.as_str(), timed.compiled.as_deref()), ("com.example.app/.Other", Some("verify")));
        assert_eq!((timed.runs, timed.fully_drawn), (vec![500, 400], vec![Some(1234), Some(1234)]));
        let calls = f.calls.calls();
        assert!(calls.contains(&"shell cmd package compile -m speed -f com.example.app".to_owned()), "{calls:?}");
        let at = |what: &str| calls.iter().position(|c| c.contains(what)).unwrap_or_else(|| panic!("no {what}: {calls:?}"));
        assert!(at("am force-stop") < at("su 0 sh -c") && at("su 0 sh -c") < at("am start"), "{calls:?}");
        // Never reported: the start still counts. A log from before the start is not its report.
        f.calls.put("fully.drawn", b"  1798142000.100   568  588 I ActivityTaskManager: Fully drawn com.example.app/.Other: +9ms\n");
        let setup = StartupSetup { fully_drawn: Some(Duration::ZERO), ..StartupSetup::default() };
        assert_eq!(f.adb.startup_time("com.example.app", StartKind::Cold, 1, setup).expect("timed").fully_drawn, [None]);
        f.calls.put("noroot", b"");
        let setup = StartupSetup { drop_caches: true, ..StartupSetup::default() };
        let e = f.adb.startup_time("com.example.app", StartKind::Cold, 1, setup).expect_err("no root");
        assert!(e.contains("needs a root shell"), "{e}");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn hot_and_warm_starts_leave_the_app_with_a_key_first() {
        for (kind, key, state) in [(StartKind::Hot, 3, "HOT"), (StartKind::Warm, 4, "WARM")] {
            let f = fixture(&format!("keys{key}"));
            f.calls.put("start.states", format!("COLD\n{state}\n{state}\n").as_bytes());
            f.calls.put("start.times", b"900\n12\n14\n");
            let timed = f.adb.startup_time("com.example.app", kind, 2, StartupSetup::default()).expect("timed");
            assert_eq!(timed.runs, [12, 14], "the priming start isn't timed");
            let calls = f.calls.calls();
            let kinds: Vec<&str> = calls[1..].iter().map(|c| c.split(' ').nth(1).unwrap_or("")).collect();
            assert_eq!(kinds, ["am", "input", "dumpsys", "am", "input", "dumpsys", "am"], "{calls:?}");
            assert_eq!(calls[2], format!("shell input keyevent {key}"));
            assert!(calls[1].starts_with("shell am start -W -S ") && !calls[4].contains(" -S ") && !calls[7].contains(" -S "), "{calls:?}");
            std::fs::remove_dir_all(&f.root).ok();
        }
    }

    #[test]
    fn a_start_of_another_kind_is_left_out_and_the_app_started_again() {
        let f = fixture("mismatch");
        // Prime, then a "warm" start that found no process (COLD), re-prime, then two warm starts.
        f.calls.put("start.states", b"COLD\nCOLD\nCOLD\nWARM\nWARM\n");
        f.calls.put("start.times", b"900\n700\n900\n40\n42\n");
        let timed = f.adb.startup_time("com.example.app", StartKind::Warm, 2, StartupSetup::default()).expect("timed");
        assert_eq!(timed.runs, [40, 42]);
        assert_eq!(timed.discarded, ["COLD"]);
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_start_am_gave_no_time_for_is_left_out_and_not_the_end_of_the_call() {
        let f = fixture("notime");
        // The untimed first start may have none either: some apps open on a second activity.
        f.calls.put("start.states", b"UNKNOWN (0)\nUNKNOWN (0)\nCOLD\nHOT\n");
        f.calls.put("start.times", b"none\nnone\n900\n31\n");
        let timed = f.adb.startup_time("com.example.app", StartKind::Hot, 1, StartupSetup::default()).expect("timed");
        assert_eq!((timed.runs, timed.discarded), (vec![31], vec!["UNKNOWN (0) with no TotalTime".to_owned()]));
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn no_start_of_the_kind_asked_for_is_an_error() {
        let f = fixture("nokind");
        let err = f.adb.startup_time("com.example.app", StartKind::Hot, 1, StartupSetup::default()).expect_err("always COLD");
        assert!(err.contains("was a hot start") && err.contains("COLD"), "{err}");
        let err = f.adb.startup_time("com.example.crash", StartKind::Cold, 1, StartupSetup::default()).expect_err("no activity");
        assert!(err.starts_with("Error: Activity class"), "{err}");
        assert!(f.adb.startup_time("com.example;reboot", StartKind::Cold, 1, StartupSetup::default()).is_err());
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn launch_failures_say_why() {
        let f = fixture("launchfail");
        let none = f.adb.launch("com.missing.app", true).expect_err("not installed");
        assert_eq!(none, "`com.missing.app` isn't installed on this device: `apps` lists the packages that are");
        let hidden = f.adb.launch("com.work.app", true).expect_err("installed, for one user, with no launcher activity");
        assert_eq!(hidden, "com.work.app has no launcher activity (is it installed? `apps` lists what is)");
        let gone = f.adb.launch("com.example.crash", true).expect_err("activity is gone");
        assert!(gone.starts_with("launching com.example.crash: Error: Activity class"), "{gone}");
        assert!(f.adb.launch("com.example;reboot", true).expect_err("not a package").contains("isn't a package name"));
        assert_eq!(f.calls.calls().len(), 12, "the bad name never reached adb: {:?}", f.calls.calls());
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn wait_foreground_returns_when_the_app_is_in_front_and_names_who_is_not() {
        let f = fixture("frontwait");
        // The fake guest keeps Settings in front.
        f.adb.wait_foreground("com.android.settings", Duration::from_millis(50)).expect("in front");
        let err = f.adb.wait_foreground("com.example.app", Duration::from_millis(250)).expect_err("behind");
        assert!(err.contains("com.example.app didn't come to the front") && err.contains("in front: com.android.settings"), "{err}");
        assert!(f.adb.wait_foreground("a b", Duration::ZERO).is_err(), "the package name is checked");
    }

    #[cfg(unix)]
    #[test]
    fn wait_foreground_retries_a_failed_read() {
        let f = fixture("frontretry");
        f.calls.put("foreground.fail", b"1");
        f.adb.wait_foreground("com.android.settings", Duration::from_secs(5)).expect("one failed read doesn't end the wait");
        f.calls.put("foreground.fail", b"1000");
        let err = f.adb.wait_foreground("com.android.settings", Duration::from_millis(250)).expect_err("never reads");
        assert!(err.contains("last read failed") && err.contains("closed"), "{err}");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_process_that_never_shows_up_is_no_pid() {
        // toybox `pidof` exits 1 when nothing matches: launch gives up at its deadline and says
        // null rather than failing. How many polls fit before the deadline depends on the host's
        // load, so only "at least one" is asserted; that it keeps polling is
        // `a_process_that_shows_up_late_is_found`'s job (its pid appears on the third probe).
        let mut f = fixture("nopid");
        f.adb.pid_wait = Duration::from_millis(250);
        assert_eq!(f.adb.launch("com.example.svc", false).map(|l| l.pid), Ok(None));
        let probes = f.calls.calls().iter().filter(|c| *c == "shell pidof -s com.example.svc").count();
        assert!(probes >= 1, "it looked for the process: {:?}", f.calls.calls());

        // With a crash of the app since the start, that is the answer (#5128); another app's isn't.
        f.calls.put("crash.log", b"FATAL EXCEPTION: main\nProcess: com.example.svc2, PID: 9\njava.lang.Error: not this\n");
        assert_eq!(f.adb.launch("com.example.svc", false).map(|l| l.pid), Ok(None));
        f.calls.put("crash.log", b"FATAL EXCEPTION: main\nProcess: com.example.svc, PID: 9\njava.lang.IllegalStateException: no key\n");
        let err = f.adb.launch("com.example.svc", false).expect_err("it crashed");
        assert!(err.starts_with("com.example.svc crashed as it started: java.lang.IllegalStateException: no key"), "{err}");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn an_activity_in_another_process_is_found_there_at_once() {
        // The Google app's launcher activity, as API 36 describes it: no process has the package's name.
        let resolved = include_str!("../testdata/resolve-activity-own-process-api36.txt");
        assert_eq!(own_process(resolved), Some("com.google.android.googlequicksearchbox:search"));
        let line = "  processName=com.google.android.googlequicksearchbox:search\n";
        assert_eq!(own_process(&resolved.replacen(line, "", 1)), None, "the application's isn't the activity's");
        assert_eq!(own_process(&resolved.replacen(":search", ":search; reboot", 1)), None);
        assert_eq!(own_process("No activity found\n"), None);

        let mut f = fixture("ownprocess");
        f.adb.pid_wait = Duration::from_secs(5);
        let launched = f.adb.launch("com.example.remote", false);
        assert_eq!(launched.map(|l| l.pid), Ok(Some(5151)), "{:?}", f.calls.calls());
        assert_eq!(
            f.calls.calls()[2..],
            [
                // One look each, so nothing was waited for.
                "shell pidof -s com.example.remote",
                "shell cmd package resolve-activity -n 'com.example.remote/.MainActivity'",
                "shell pidof -s com.example.remote:ui",
            ]
        );
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_process_that_shows_up_late_is_found() {
        let mut f = fixture("latepid");
        f.adb.pid_wait = Duration::from_secs(5);
        assert_eq!(f.adb.launch("com.example.late", false).map(|l| l.pid), Ok(Some(7777)));
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_tv_app_starts_by_its_leanback_launcher() {
        let mut f = fixture("leanback");
        f.adb.pid_wait = Duration::ZERO;
        assert_eq!(f.adb.launch("com.example.tv", false).map(|l| l.activity), Ok("com.example.tv/.TvActivity".into()));
        let calls = f.calls.calls();
        let start =
            "shell am start -W -a android.intent.action.MAIN -c android.intent.category.LEANBACK_LAUNCHER -n 'com.example.tv/.TvActivity'";
        assert!(calls.iter().any(|c| c == start), "{calls:?}");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_launcher_activity_is_looked_up_for_the_user_asked_for() {
        use sim_guest::intent::User;
        let f = fixture("launcheruser");
        assert!(f.adb.launcher("com.example.work", None).expect_err("not the current user's").contains("no launcher activity"));
        let found = f.adb.launcher("com.example.work", Some(&User::Id(10)));
        assert_eq!(found, Ok(LauncherActivity { component: "com.example.work/.MainActivity".into(), leanback: false }));
        assert_eq!(f.adb.launcher("com.example.app", Some(&User::All)).map(|l| l.component), Ok("com.example.app/.MainActivity".into()));
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn two_launcher_activities_start_the_apps_own_first_one() {
        // A debug build with LeakCanary has a second launcher (its "Leaks" alias): resolving one
        // gives the system's chooser, which launch must not start.
        let f = fixture("leaky");
        let launched = f.adb.launch("com.example.leaky", false).expect("launch");
        assert_eq!(launched.activity, "com.example.leaky/.MainActivity");
        let starts: Vec<String> = f.calls.calls().into_iter().filter(|c| c.starts_with("shell am start")).collect();
        assert_eq!(
            starts,
            ["shell am start -W -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -n 'com.example.leaky/.MainActivity'"]
        );
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn concurrent_aab_installs_on_one_device_keep_their_own_apks() {
        let mut f = fixture("aabs");
        let tool = f.root.join("bundletool");
        // build-apks writes the bundle's name into its output and lingers, so two calls overlap;
        // install-apks records what it was handed.
        crate::testing::write_script(
            &tool,
            &format!(
                "for a; do case $a in --bundle=*) b=${{a#--bundle=}};; --output=*) o=${{a#--output=}};; --apks=*) i=${{a#--apks=}};; esac; done\n\
                 case $1 in\n\
                 build-apks) echo \"$o\" >> {root}/outputs; echo \"$b\" > \"$o\"; sleep 0.3;;\n\
                 install-apks) cat \"$i\" >> {root}/installed || exit 1;;\n\
                 esac\n",
                root = f.root.display()
            ),
        );
        f.adb.bundletool = Some(tool);
        let bundles: Vec<PathBuf> = ["a.aab", "b.aab"].iter().map(|n| f.root.join(n)).collect();
        for b in &bundles {
            std::fs::write(b, b"PK").expect("aab");
        }
        let results: Vec<Result<(), String>> = std::thread::scope(|s| {
            let handles: Vec<_> = bundles.iter().map(|b| s.spawn(|| f.adb.install(b))).collect();
            handles.into_iter().map(|h| h.join().expect("install thread")).collect()
        });
        assert_eq!(results, [Ok(()), Ok(())]);
        let mut installed: Vec<String> =
            std::fs::read_to_string(f.root.join("installed")).expect("installed").lines().map(str::to_owned).collect();
        installed.sort();
        assert_eq!(installed, bundles.iter().map(|b| b.display().to_string()).collect::<Vec<_>>(), "each installed its own bundle");
        let outputs = std::fs::read_to_string(f.root.join("outputs")).expect("outputs");
        let outputs: Vec<&Path> = outputs.lines().map(Path::new).collect();
        assert_eq!(outputs.len(), 2);
        assert_ne!(outputs[0], outputs[1], "each call has its own scratch file");
        for o in outputs {
            assert!(!o.parent().expect("scratch dir").exists(), "{} was cleaned up", o.display());
        }
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn a_command_that_exits_returns_its_output_while_a_child_holds_the_pipes() {
        // As adb does when it starts its server: the server keeps the pipes, adb exits.
        let started = Instant::now();
        let out = output_within(Command::new("sh").args(["-c", "sleep 3 & echo out; echo err >&2; exit 3"]), Duration::from_secs(10), "sh");
        assert_eq!(out, Ok((false, "out\n".to_owned(), "err\n".to_owned())));
        assert!(started.elapsed() < Duration::from_secs(2), "it waited {:?}", started.elapsed());
    }

    #[test]
    fn an_adb_call_past_its_deadline_is_killed_and_named() {
        let mut f = fixture("hang");
        // The deadline passes once the fake adb has written its pid and hung: not before, however
        // long a loaded host takes to start it.
        let pid_file = f.root.join("sdk/platform-tools/hang.pid");
        f.adb.deadlines.query = crate::clock::LIMIT;
        let _jump = crate::clock::jump_when(crate::clock::Scope::Call, {
            let pid_file = pid_file.clone();
            move || pid_file.exists()
        });
        let err = f.adb.terminate("com.example.hang").expect_err("wedged");
        assert_eq!(
            err,
            format!("`adb -s {} shell am force-stop com.example.hang` timed out after {:?}; stopped it", f.adb.serial, crate::clock::LIMIT)
        );
        let pid = std::fs::read_to_string(&pid_file).expect("hang.pid");
        let alive = Command::new("kill").args(["-0", pid.trim()]).stderr(Stdio::null()).status().expect("kill -0");
        assert!(!alive.success(), "adb {} was killed", pid.trim());
        // The deadline is per call: the next one runs normally.
        assert_eq!(f.adb.terminate("com.example.app"), Ok(()));
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn install_runs_adb_install_r_and_reports_failures() {
        let f = fixture("install");
        let apk = f.root.join("app.apk");
        std::fs::write(&apk, b"PK").expect("apk");
        assert_eq!(f.adb.install(&apk), Ok(()));
        assert_eq!(f.calls.calls(), [format!("install -r {}", apk.display())]);
        let broken = f.root.join("broken.apk");
        std::fs::write(&broken, b"PK").expect("apk");
        let err = f.adb.install(&broken).expect_err("broken");
        assert!(err.contains("INSTALL_PARSE_FAILED_NOT_APK"), "{err}");
        assert!(f.adb.install(&f.root.join("absent.apk")).expect_err("absent").ends_with("isn't a file"));
        let txt = f.root.join("app.txt");
        std::fs::write(&txt, b"x").expect("txt");
        assert!(f.adb.install(&txt).expect_err("extension").ends_with("isn't an .apk, .apks or .aab"));
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn an_aab_needs_bundletool() {
        let mut f = fixture("aab");
        let aab = f.root.join("app.aab");
        std::fs::write(&aab, b"PK").expect("aab");
        f.adb.bundletool = None;
        let err = f.adb.install(&aab).expect_err("no bundletool");
        assert!(err.starts_with("installing an .aab or .apks needs `bundletool`"), "{err}");
        assert!(f.calls.calls().is_empty(), "nothing ran");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn an_aab_is_built_and_installed_by_bundletool() {
        let mut f = fixture("bundletool");
        let aab = f.root.join("app.aab");
        std::fs::write(&aab, b"PK").expect("aab");
        let tool = f.root.join("bundletool");
        let log = f.root.join("bundletool.log");
        crate::testing::write_script(
            &tool,
            &format!(
                "echo \"$@\" >> {}\nfor a in \"$@\"; do case \"$a\" in --output=*) : > \"${{a#--output=}}\";; esac; done\n",
                log.display()
            ),
        );
        f.adb.bundletool = Some(tool);
        assert_eq!(f.adb.install(&aab), Ok(()));
        let log = std::fs::read_to_string(&log).expect("log");
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(lines[0].starts_with(&format!("build-apks --bundle={} --output=", aab.display())), "{log}");
        assert!(lines[0].contains("--connected-device --overwrite") && lines[0].contains("--device-id=emulator-"), "{log}");
        assert!(lines[1].starts_with("install-apks --apks=") && lines[1].contains("--adb="), "{log}");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn uninstall_terminate_apps_and_open_url() {
        let f = fixture("rest");
        assert_eq!(f.adb.uninstall("com.example.app"), Ok(()));
        assert_eq!(f.adb.uninstall("com.missing.app"), Err("adb failed: Failure [DELETE_FAILED_INTERNAL_ERROR]".into()));
        assert_eq!(f.adb.terminate("com.example.app"), Ok(()));
        assert_eq!(f.adb.apps(false), Ok(vec!["com.example.app".to_owned(), "com.example.zeta".to_owned()]));
        assert_eq!(f.adb.apps(true).expect("all"), ["android", "com.android.settings", "com.example.app", "com.example.zeta"]);
        assert_eq!(f.adb.open_url("https://example.com/", None), Ok(()));
        assert!(
            f.adb.open_url("nowhere://x", None).expect_err("no handler").starts_with("opening nowhere://x: Error: Activity not started")
        );
        assert!(f.adb.open_url("example.com", None).expect_err("no scheme").contains("isn't a URL"));
        assert_eq!(
            f.calls.calls(),
            [
                "shell pm uninstall com.example.app",
                "shell pm uninstall com.missing.app",
                "shell am force-stop com.example.app",
                "shell pm list packages -3",
                "shell pm list packages",
                "shell am start -a android.intent.action.VIEW -d 'https://example.com/'",
                "shell am start -a android.intent.action.VIEW -d 'nowhere://x'",
            ]
        );
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn uninstall_and_terminate_say_when_there_was_nothing_to_do() {
        let f = fixture("already");
        assert_eq!(f.adb.uninstall_if_installed("com.example.app", None, false), Ok(true));
        assert_eq!(f.adb.uninstall_if_installed("com.missing.app", None, false), Ok(false), "pm path finds no such package");
        assert_eq!(f.adb.terminate_reporting("com.example.app", None), Ok(true));
        assert_eq!(f.adb.terminate_reporting("com.missing.app", None), Ok(false), "pidof finds no process");
        assert_eq!(
            f.calls.calls(),
            [
                "shell pm uninstall com.example.app",
                "shell pm uninstall com.missing.app",
                "shell pm list users",
                "shell pm path --user 0 com.missing.app",
                "shell pm path --user 10 com.missing.app",
                "shell pidof -s com.example.app",
                "shell am force-stop com.example.app",
                "shell pidof -s com.missing.app",
                "shell am force-stop com.missing.app",
            ],
            "the stop runs either way"
        );
        assert!(f.adb.terminate_reporting("bad name", None).is_err(), "a package name is checked first");
        std::fs::remove_dir_all(&f.root).ok();
    }

    /// An app that only the work profile has is not "already uninstalled" when `pm uninstall` fails
    /// without a user (#4446: `pm path` alone asks about user 0); `--user 10` of an app that user
    /// doesn't have is, by AOSP's `not installed for 10`.
    #[test]
    fn the_already_uninstalled_check_asks_about_the_users_it_was_given() {
        let f = fixture("already-user");
        let work = sim_guest::intent::User::Id(10);
        let err = f.adb.uninstall_if_installed("com.work.app", None, false).expect_err("installed for user 10: a real failure");
        assert!(err.contains("DELETE_FAILED_INTERNAL_ERROR"), "{err}");
        assert_eq!(f.adb.uninstall_if_installed("com.missing.app", Some(&work), false), Ok(false), "not installed for 10");
        assert_eq!(
            f.calls.calls(),
            [
                "shell pm uninstall com.work.app",
                "shell pm list users",
                "shell pm path --user 0 com.work.app",
                "shell pm path --user 10 com.work.app",
                "shell pm uninstall --user 10 com.missing.app",
            ]
        );
        std::fs::remove_dir_all(&f.root).ok();
    }

    /// `pm list users` prints `UserInfo{10:a}b:1030}`; the row isn't dropped, so the app that user
    /// still has keeps `uninstall` from answering `already`. A row that can't be read is an error.
    #[test]
    fn a_user_whose_name_has_a_brace_is_asked_about_and_an_unreadable_row_is_an_error() {
        let f = fixture("already-brace");
        std::fs::write(f.root.join("sdk/platform-tools/users.list"), "Users:\n\tUserInfo{0:Owner:c13} running\n\tUserInfo{10:a}b:1030}\n")
            .expect("users");
        let err = f.adb.uninstall_if_installed("com.brace.app", None, false).expect_err("installed for user 10: a real failure");
        assert!(err.contains("DELETE_FAILED_INTERNAL_ERROR"), "{err}");
        assert!(f.calls.calls().contains(&"shell pm path --user 10 com.brace.app".to_owned()), "{:?}", f.calls.calls());
        std::fs::write(
            f.root.join("sdk/platform-tools/users.list"),
            "Users:\n\tUserInfo{0:Owner:c13} running\n\tUserInfo{ten:Work:1030}\n",
        )
        .expect("users");
        let err = f.adb.uninstall_if_installed("com.missing.app", None, false).expect_err("a row simee can't read");
        assert!(err.contains("UserInfo{ten:Work:1030}"), "{err}");
        std::fs::remove_dir_all(&f.root).ok();
    }

    /// Another user's `not installed for 10` is not the answer for user 1.
    #[test]
    fn not_installed_for_another_user_is_not_already_uninstalled() {
        let f = fixture("already-other-user");
        let err =
            f.adb.uninstall_if_installed("com.missing.app", Some(&sim_guest::intent::User::Id(1)), false).expect_err("another user's text");
        assert!(err.contains("not installed for 10"), "{err}");
        std::fs::remove_dir_all(&f.root).ok();
    }

    #[test]
    fn an_adb_with_only_the_native_client_refuses_calls_that_need_the_binary() {
        let native = crate::adb::native::NativeAdb { fallback: false, ..crate::adb::native::NativeAdb::new(5555, "emulator-5554", false) };
        let adb = Adb { native: Some(native), ..Adb::bound(PathBuf::new(), "emulator-5554".into()) };
        assert_eq!(adb.binary(), Err(NO_ADB.to_string()));
        assert!(NO_ADB.starts_with("adb not found"));
        assert_eq!(adb.run(&["logcat", "-d"], Duration::from_secs(1)), Err(NO_ADB.to_string()));
    }

    #[test]
    fn a_device_that_isnt_running_or_a_host_without_adb_is_refused() {
        let f = fixture("refused");
        let mut bare = Android::new(emu_avd::Env { sdk_root: Some(f.root.join("empty-sdk")), avd_home: f.root.join("avd") });
        bare.running_dir = Some(f.root.join("running"));
        let d = bare.device("phone").expect("device");
        // With no adb in this SDK the PATH's is used. A host without one still reaches a device
        // simee runs through the native client, and calls that need the binary say adb is missing;
        // with the native client off, the device itself says so.
        if bare.adb().is_none() {
            match d.adb(&bare) {
                Ok(adb) => assert_eq!(adb.binary(), Err(NO_ADB.to_string())),
                Err(e) => assert!(e.starts_with("adb not found"), "{e}"),
            }
        }
        let idle = Android { running_dir: Some(f.root.join("nothing-running")), ..bare };
        assert_eq!(idle.device("phone").expect("device").adb(&idle).expect_err("not running"), "phone isn't running; boot it first");
        std::fs::remove_dir_all(&f.root).ok();
    }
}
