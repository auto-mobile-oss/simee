//! An app's lifecycle on Android (#2442), `crate::app_state`'s [`Lifecycle`] over adb. A read is
//! one `adb shell` (`sim_core::app_state::android_command`: `pidof`, the process's freezer state
//! and the resumed activity); Home is `input keyevent 3`; a kill of a backgrounded app `am kill`;
//! a crash a signal to the app's process (as root where the shell user may not signal it),
//! confirmed by the DropBox report that names its pid (`crash_reports`' parsing, over this path's
//! own transport).
//!
//! Two paths (#2428), the same commands over each: native is simee's own adb client (no `adb`
//! binary or server; devices simee's emu runs), stock the `adb` binary.

use std::time::{Duration, Instant};

use serde_json::Value;
use sim_android::Android;
use sim_android::apps::Adb;
use sim_core::app_state::{self as app, Clock, CrashSignal};
use sim_core::platform::Platform;

use crate::app_state::{Lifecycle, Read, Request};
use crate::params::need_str;

/// `input keyevent` HOME.
const HOME: &str = "input keyevent 3";

/// Runs `method` on the running device `d` by the path `backend` asks for.
pub(crate) fn call(android: &Android, d: &sim_android::Device, method: &str, p: &Value) -> Result<Value, String> {
    let request = Request::parse(method, p)?;
    let package = sim_android::apps::package_name(need_str(p, "bundle_id")?)?.to_owned();
    let run = |adb: Adb| request.run(&mut Guest { adb, package: &package }, &package);
    crate::backend::run(
        method,
        Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (|_: &mut ()| d.adb_native(), |_: &mut (), adb: Adb| run(adb)),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb: Adb| run(adb)),
    )
}

/// One app on one guest, over `adb`.
struct Guest<'a> {
    adb: Adb,
    package: &'a str,
}

impl Guest<'_> {
    /// `adb shell <command>` that must not print an error (`input` and `am` exit 0 on some).
    fn quiet(&self, command: &str) -> Result<(), String> {
        let (ok, out) = self.adb.shell_output(command, self.adb.deadlines.query)?;
        if !ok || out.contains("Error") || out.contains("Exception") {
            return Err(format!("{command}: {}", out.trim()));
        }
        Ok(())
    }
}

impl Clock for Guest<'_> {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

impl Lifecycle for Guest<'_> {
    fn read(&mut self) -> Result<Read, String> {
        let (_, out) = self.adb.shell_output(&app::android_command(self.package), self.adb.deadlines.query)?;
        app::android(&out, self.package)
    }

    fn home(&mut self) -> Result<(), String> {
        self.quiet(HOME)
    }

    fn kill_backgrounded(&mut self, _pid: i32) -> Result<(), String> {
        self.quiet(&format!("am kill {}", self.package))
    }

    fn signal(&mut self, pid: i32, signal: CrashSignal) -> Result<(), String> {
        self.adb.kill(i64::from(pid), i64::from(signal.linux()), false)
    }

    /// Each crash tag's DropBox dump (not the ANRs', whose stacks can be megabytes), one `adb
    /// shell` each over this path's transport, for the entry of `pid`.
    fn report_of(&mut self, pid: i32) -> Result<Option<String>, String> {
        for tag in sim_core::dropbox::TAGS.iter().filter(|t| !t.ends_with("_anr")) {
            let (_, out) = self.adb.shell_output(&format!("dumpsys dropbox --print {tag}"), self.adb.deadlines.query)?;
            let reports: Vec<String> =
                sim_core::dropbox::parse(&out).into_iter().filter(|e| e.is_of(self.package)).map(|e| e.report()).collect();
            if let Some(r) = app::android_report_of(&reports, pid) {
                return Ok(Some(r.clone()));
            }
        }
        Ok(None)
    }

    fn kill_name(&self) -> &'static str {
        "`am kill`, which stops only a process Android considers safe to"
    }
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::android_logs::tests::GuestRig;

    /// A fake guest running com.example.app as pid 4321 in front: `pidof` prints the `pid` file,
    /// `input keyevent 3` puts the launcher in front, `am kill` removes the pid. (`dumpsys -t 3
    /// activity activities` prints the rig's `dropbox.activity`.)
    fn guest(tag: &str) -> GuestRig {
        let rig = GuestRig::new(tag);
        rig.guest_file("pid", "4321\n");
        rig.guest_file("dropbox.activity", &front("com.example.app"));
        rig.guest_program("pidof", "cat \"$d/../pid\" 2>/dev/null\n");
        let launcher = front("com.google.android.apps.nexuslauncher").replace('\n', "\\n");
        rig.guest_program("input", &format!("printf '{launcher}' > \"$d/../dropbox.activity\"\n"));
        rig.guest_program("am", "rm -f \"$d/../pid\"\n");
        rig
    }

    fn front(package: &str) -> String {
        format!("Display #0 (activities from top to bottom):\n  topResumedActivity=ActivityRecord{{a1b2 u0 {package}/.Main t12}}\n")
    }

    fn run(rig: &GuestRig, method: &str, p: Value) -> Result<Value, String> {
        let mut p = p;
        p["bundle_id"] = json!("com.example.app");
        Request::parse(method, &p)?.run(&mut Guest { adb: rig.adb("emulator-5554"), package: "com.example.app" }, "com.example.app")
    }

    #[test]
    fn app_state_reads_the_pid_and_the_front_in_one_shell() {
        let rig = guest("app-state");
        let got = run(&rig, "app_state", json!({})).expect("state");
        assert_eq!(got, json!({"bundle_id": "com.example.app", "state": "foreground", "running": true, "pid": 4321, "suspended": null}));
        assert_eq!(rig.adb_calls().len(), 1, "{:?}", rig.adb_calls());
    }

    #[test]
    fn background_app_presses_home_then_kills_the_backgrounded_app() {
        let rig = guest("background");
        let got = run(&rig, "background_app", json!({"kill": true})).expect("background");
        assert_eq!(
            (&got["was"], &got["pressed_home"], &got["killed"], &got["state"]),
            (&json!("foreground"), &json!(true), &json!(true), &json!("terminated"))
        );
        let calls = rig.guest_calls();
        let acted: Vec<&String> = calls.iter().filter(|c| c.starts_with("input") || c.starts_with("am")).collect();
        assert_eq!(acted, ["input keyevent 3", "am kill com.example.app"], "{calls:?}");
        // Not running now: a second call is refused before any key.
        assert!(run(&rig, "background_app", json!({})).expect_err("gone").contains("isn't running"));
    }
}
