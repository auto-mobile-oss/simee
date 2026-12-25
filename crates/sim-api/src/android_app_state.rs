//! An app's lifecycle on Android (#2442), `crate::app_state`'s [`Lifecycle`] over adb. A read is
//! one `adb shell` (`sim_core::app_state::android_command`: `pidof`, the process's freezer state
//! and the resumed activity); Home is `input keyevent 3`; a kill of a backgrounded app `am kill`;
//! a crash a signal to the app's process, checked to be still the app's in the same shell (as
//! root where the shell user may not signal it),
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

    /// One guarded `adb shell` ([`app::android_signal_command`]): the pid is checked to be still
    /// the package's and signaled in the same shell, as the shell user, and again (check and
    /// signal) through `run-as`, then as root (`su 0`), only when the shell user may not signal it.
    fn signal(&mut self, pid: i32, signal: CrashSignal) -> Result<(), String> {
        let line = app::android_signal_command(self.package, pid, signal.linux());
        let what = format!("kill -{} {pid}", signal.name());
        let (ok, out) = self.adb.shell_output(&line, self.adb.deadlines.query)?;
        let shell = match app::android_signal_outcome(ok, &out) {
            app::Signaled::Sent => return Ok(()),
            app::Signaled::Reused => return Err(app::reused(self.package, pid)),
            app::Signaled::Failed(text) => return Err(format!("{what}: {text}")),
            app::Signaled::NotPermitted(text) => text,
        };
        // A debuggable app signals itself as its own user, also on an image with no root (#4868).
        let own = format!("run-as {} sh -c {}", self.package, sim_core::shell::quote(&line));
        let (ok, out) = self.adb.shell_output(&own, self.adb.deadlines.query)?;
        match app::android_signal_outcome(ok, &out) {
            app::Signaled::Sent => return Ok(()),
            // `Reused` too: `run-as` is user 0's app, which can't see a secondary user's process.
            app::Signaled::Reused | app::Signaled::NotPermitted(_) | app::Signaled::Failed(_) => {}
        }
        let root = sim_core::root_access::wrap(sim_core::root_access::Access::Su, &line);
        let (ok, out) = self.adb.shell_output(&root, self.adb.deadlines.query)?;
        match app::android_signal_outcome(ok, &out) {
            app::Signaled::Sent => Ok(()),
            app::Signaled::Reused => Err(app::reused(self.package, pid)),
            app::Signaled::NotPermitted(text) | app::Signaled::Failed(text) => {
                // With no `su`, nothing has looked at the pid since the first try: the app may have
                // exited by itself (#4973). The shell user still can't signal it, only look.
                // A look that fails says nothing: the first reason stands.
                let look = self.adb.shell_output(&line, self.adb.deadlines.query).ok();
                match look.map(|(ok, out)| app::android_signal_outcome(ok, &out)) {
                    Some(app::Signaled::Sent) => Ok(()),
                    Some(app::Signaled::Reused) => Err(app::reused(self.package, pid)),
                    Some(app::Signaled::NotPermitted(_) | app::Signaled::Failed(_)) | None => Err(format!(
                        "{what}: {shell}; as root (`su 0`): {}; an image without su (google_apis_playstore) can crash only a debuggable app",
                        if text.is_empty() { "no output" } else { &text }
                    )),
                }
            }
        }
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
        // The guest has no cgroup freezer. Its `sed` finds no cgroup line, rather than reading the
        // host's `/proc/<pid>/cgroup` when a host process happens to have the guest's pid.
        rig.guest_program("sed", "exit 1\n");
        rig
    }

    fn front(package: &str) -> String {
        format!("Display #0 (activities from top to bottom):\n  topResumedActivity=ActivityRecord{{a1b2 u0 {package}/.Main t12}}\n")
    }

    /// A child of this test that handles SIGABRT (exits 7), so a signal sent to it leaves no
    /// crash report on the host. Its stdin is held open by the returned handle, and it returns
    /// only once the trap is installed (the child says so), so no signal beats the trap.
    fn abrt_trapping_child() -> std::process::Child {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "trap 'exit 7' ABRT; echo ready; read _"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("sh");
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.as_mut().expect("stdout")), &mut line).expect("ready");
        assert_eq!(line, "ready\n");
        child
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
    fn a_host_process_with_the_guests_pid_is_not_read_as_its_freezer() {
        let rig = guest("host-pid");
        // This test's own pid is a live host process with a cgroup, as pid 4321 can be on a busy host.
        rig.guest_file("pid", &format!("{}\n", std::process::id()));
        let got = run(&rig, "app_state", json!({})).expect("state");
        assert_eq!(got["suspended"], json!(null), "{got}");
        assert_eq!(got["state"], json!("foreground"), "{got}");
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

    #[test]
    fn a_pid_reused_between_the_read_and_the_signal_is_not_signaled() {
        let rig = guest("reused");
        let mut g = Guest { adb: rig.adb("emulator-5554"), package: "com.example.app" };
        assert_eq!(g.read().expect("read").1, Some(4321));
        // The app exits and restarts as 5555; the pid we hold now belongs to another process. That
        // process is this test's own child, so a guard that regressed would signal only it (the
        // fake guest's `kill` is the host's), and the child would exit 7 instead of staying alive.
        let mut other = abrt_trapping_child();
        let stale = i32::try_from(other.id()).expect("pid");
        rig.guest_file("pid", "5555\n");
        let e = g.signal(stale, CrashSignal::Abrt).expect_err("reused");
        assert!(other.try_wait().expect("try_wait").is_none(), "the reused pid's process was signaled");
        other.kill().expect("kill");
        other.wait().expect("wait");
        assert!(e.contains(&format!("pid {stale}")) && e.contains("reused") && e.contains("nothing was signaled"), "{e}");
        let shells: Vec<String> = rig.adb_calls().into_iter().filter(|c| c.contains("kill")).collect();
        assert_eq!(shells.len(), 1, "one guarded shell, no root retry: {shells:?}");
        assert!(shells[0].contains("pidof com.example.app") && !shells[0].contains("su 0"), "{shells:?}");
    }

    /// On an image with no `su`, an app that exited by itself after the shell was refused is said
    /// to be gone; one still there gets the reason it can't be crashed (#4973).
    #[test]
    fn with_no_su_a_pid_that_is_gone_is_told_from_one_that_needs_root() {
        // Past any host's highest pid: the fake guest's `kill` is the host's.
        const PID: i32 = 999_999_999;
        let rig = guest("no-su");
        rig.guest_program("pidof", "cat \"$d/../pid\" 2>/dev/null && echo 'kill: Operation not permitted' >&2\n");
        rig.guest_program("run-as", "echo 'run-as: package not debuggable: com.example.app' >&2; exit 1\n");
        let mut g = Guest { adb: rig.adb("emulator-5554"), package: "com.example.app" };
        rig.guest_file("pid", &format!("{PID}\n"));
        rig.guest_program("su", "echo 'su: inaccessible or not found' >&2; exit 127\n");
        let e = g.signal(PID, CrashSignal::Abrt).expect_err("no root");
        assert!(e.contains("can crash only a debuggable app") && e.contains("su: inaccessible"), "{e}");
        rig.guest_program("su", "rm -f \"$d/../pid\"; echo 'su: inaccessible or not found' >&2; exit 127\n");
        let e = g.signal(PID, CrashSignal::Abrt).expect_err("gone");
        assert!(e.contains("no longer com.example.app's process") && !e.contains("debuggable"), "{e}");
    }

    #[test]
    fn a_pid_still_the_apps_is_signaled_in_the_same_shell() {
        let rig = guest("signaled");
        // A process of this test's own stands in for the app's, so the host's `kill` reaches only it.
        let mut child = abrt_trapping_child();
        let pid = i32::try_from(child.id()).expect("pid");
        rig.guest_file("pid", &format!("{pid}\n"));
        let mut g = Guest { adb: rig.adb("emulator-5554"), package: "com.example.app" };
        g.signal(pid, CrashSignal::Abrt).expect("signaled");
        let status = child.wait().expect("wait");
        assert_eq!(status.code(), Some(7), "{status:?}");
        assert_eq!(rig.adb_calls().len(), 1, "{:?}", rig.adb_calls());
    }
}
