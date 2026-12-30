//! One app's memory, over adb: `/proc/<pid>/smaps` (`mem_vmmap`), `dumpsys meminfo`
//! (`mem_meminfo`), its `--unreachable` scan (`mem_leaks`) and an `am dumpheap` hprof pulled to the
//! host (`mem_heap`, `heap_dump`). What each needs is in docs/research/android-memory-tools.md;
//! where the image or the app refuses, the error says which image or manifest flag would allow it.
//! The reports are parsed by `sim_trace::androidmem` and `sim_trace::hprof`.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::Duration;

use sim_trace::androidmem::smaps_access::{self, AfterRoot, Image, RunAsFailure};

use crate::apps::{Adb, failure};

/// The process a memory tool reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub pid: i32,
    /// The process name (`com.example.app`, `com.example.app:remote`).
    pub process: String,
    /// The installed package it belongs to, `None` for a native process.
    pub package: Option<String>,
}

/// An hprof that `am dumpheap` wrote and this pulled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dumped {
    pub bytes: u64,
    pub header: sim_trace::hprof::Header,
    /// What `am dumpheap` printed.
    pub said: String,
}

/// What `dumpsys meminfo --unreachable` gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scan {
    /// The report as printed (or a refusal `sim_trace::androidmem::unreachable::parse` explains).
    Report(String),
    /// The scan ran out of time: the activity manager's `Got IoException!` (`by_host: false`, `said`
    /// is the output) or simee's own deadline on the adb call (`by_host: true`, `said` is its error).
    TimedOut { said: String, by_host: bool },
}

/// Whether `error`, from an adb call, is its deadline running out (`apps::output_within` and the
/// native client both say `timed out after`).
pub fn timed_out(error: &str) -> bool {
    error.contains("timed out after")
}

/// The guest line behind [`Adb::stop_scan`]: `pkill` of the waiting `dumpsys`, then a `kill -9` as
/// root of each child of the app named as the app (libmemunreachable's forks).
fn stop_scan_command(t: &Target) -> String {
    let pid = t.pid;
    let name = crate::apps::shell_quote(&t.process);
    format!(
        "pkill -f 'meminfo --unreachable {pid}$'; for c in $(ps -A -o PID,PPID,NAME | while read p pp n; do \
         [ \"$pp\" = {pid} ] && [ \"$n\" = {name} ] && echo $p; done); do su 0 kill -9 $c; done; true"
    )
}

/// The longest wait for the `--unreachable` scan, in seconds: just over the 30 s the activity
/// manager gives the app (`ActivityManagerService.dumpApplicationMemoryUsage`), so its own
/// `Got IoException!` is what comes back, not a timeout of simee's.
const UNREACHABLE_WAIT_S: u64 = 40;

impl Adb {
    /// The process `bundle_id` (an app's main process) or `pid` names, which must be running.
    pub fn mem_target(&self, bundle_id: Option<&str>, pid: Option<i64>) -> Result<Target, String> {
        let rows = self.processes()?;
        let found = match (bundle_id, pid) {
            (Some(_), Some(_)) => return Err("give `bundle_id` or `pid`, not both".into()),
            (None, None) => return Err("give `bundle_id` or `pid`".into()),
            (None, Some(pid)) => {
                rows.into_iter().find(|p| i64::from(p.pid) == pid).ok_or_else(|| format!("pid {pid} is not a process of this device"))
            }
            (Some(package), None) => {
                crate::apps::package_name(package)?;
                let mut of_package: Vec<_> = rows.into_iter().filter(|p| p.package.as_deref() == Some(package)).collect();
                // The app's main process is the one named for the package.
                of_package.sort_by_key(|p| p.name != package);
                of_package.into_iter().next().ok_or_else(|| format!("`{package}` isn't running on this device; launch it first"))
            }
        }?;
        Ok(Target { pid: found.pid, process: found.name, package: found.package })
    }

    /// `/proc/<pid>/smaps` and, where the kernel has it, `smaps_rollup`, read as root (an app's
    /// files are its own uid's, and the shell may not read them): directly when adbd is root, else
    /// through `su 0`. When that is refused and the process is `package`'s, it is read as the app's
    /// own uid through `run-as <package>`, which a user (google_apis_playstore) image allows for a
    /// debuggable app (#1815). The shell lines and the refusal are `sim_trace::androidmem::smaps_access`.
    pub fn smaps(&self, pid: i32, package: Option<&str>, limit: Duration) -> Result<(String, Option<String>), String> {
        let (ok, text) = self.run(&["shell", &smaps_access::root_command(pid)], limit)?;
        if ok {
            return Ok(smaps_access::split_rollup(&text));
        }
        let su_said = failure("su", &text);
        let su_said = su_said.trim_start_matches("su failed: ");
        let package = match smaps_access::after_root(&text, package) {
            AfterRoot::Gone => return Err(format!("pid {pid} is gone")),
            AfterRoot::Refuse => {
                let [debuggable, build_type] = self.image_props();
                return Err(smaps_access::refusal(pid, su_said, Image { debuggable: &debuggable, build_type: &build_type }, None));
            }
            AfterRoot::RunAs(package) => package,
        };
        crate::apps::package_name(package)?;
        let (ok, said) = self.run(&["shell", &smaps_access::run_as_command(package, pid)], limit)?;
        if ok {
            return Ok(smaps_access::split_rollup(&said));
        }
        if smaps_access::failed(&said) == smaps_access::Failed::Gone {
            return Err(format!("pid {pid} is gone"));
        }
        let last = failure("run-as", &said);
        let last = last.trim_start_matches("run-as failed: ");
        let [debuggable, build_type] = self.image_props();
        let image = Image { debuggable: &debuggable, build_type: &build_type };
        Err(smaps_access::refusal(pid, su_said, image, Some(RunAsFailure { package, said: last })))
    }

    /// What the image says about root, for a refusal: `ro.debuggable` and `ro.build.type`.
    fn image_props(&self) -> [String; 2] {
        ["ro.debuggable", "ro.build.type"]
            .map(|name| self.shell(&format!("getprop {name}"), self.deadlines.query).map(|v| v.trim().to_owned()).unwrap_or_default())
    }

    /// `dumpsys meminfo [-d] <pid>`: the report as printed, within `limit` (also dumpsys's own `-t`).
    pub fn meminfo(&self, pid: i32, details: bool, limit: Duration) -> Result<String, String> {
        let command = format!("dumpsys -t {} meminfo {}{pid}", limit.as_secs().max(1), if details { "-d " } else { "" });
        let (ok, text) = self.run(&["shell", &command], limit + Duration::from_secs(5))?;
        if !ok || !text.contains("MEMINFO in pid") {
            return Err(failure(&format!("dumpsys meminfo {pid}"), &text));
        }
        Ok(text)
    }

    /// `dumpsys -t 40 meminfo --unreachable <pid>`: libmemunreachable's scan of the app, as printed.
    /// The app is paused while its threads are stopped for it. A scan past the activity manager's
    /// 30 s (`Got IoException!`) or past simee's own wait is [`Scan::TimedOut`].
    pub fn unreachable(&self, pid: i32) -> Result<Scan, String> {
        let command = format!("dumpsys -t {UNREACHABLE_WAIT_S} meminfo --unreachable {pid}");
        let (ok, text) = match self.run(&["shell", &command], Duration::from_secs(UNREACHABLE_WAIT_S + 20)) {
            Err(e) if timed_out(&e) => return Ok(Scan::TimedOut { said: e, by_host: true }),
            ran => ran?,
        };
        if text.contains("Got IoException!") {
            return Ok(Scan::TimedOut { said: text, by_host: false });
        }
        if !ok && !text.contains("Unreachable memory") && !text.contains("Failed to get") && !text.contains("IoException") {
            return Err(failure(&format!("dumpsys meminfo --unreachable {pid}"), &text));
        }
        Ok(Scan::Report(text))
    }

    /// After a scan of `t` timed out: stops what it left running on the guest, best effort. The
    /// `dumpsys` that waits for it (the shell's own, when simee's deadline cut the adb call) and
    /// libmemunreachable's helpers, which the app forks under its own name to ptrace its threads
    /// (killed as root, `su 0`, since they run as the app's uid; a tracer's death lets its tracees
    /// run on). Answers the shell's output.
    pub fn stop_scan(&self, t: &Target) -> String {
        self.run(&["shell", &stop_scan_command(t)], self.deadlines.query).map_or_else(|e| e, |(_, said)| said)
    }

    /// `debuggerd -b <pid>` as root (adbd already root, else `su 0`): the native stack of every thread
    /// of the process, which `mem_wedge::deadlocked` reads after a timed-out scan. A deadlocked app
    /// answers too: `crash_dump` reads its threads with ptrace, the app runs no code for it.
    pub fn native_stacks(&self, pid: i32) -> Result<String, String> {
        let command = format!("if [ \"$(id -u)\" = 0 ]; then s=; else s='su 0'; fi; $s debuggerd -b {pid}");
        match self.run(&["shell", &command], self.deadlines.query)? {
            (true, text) if text.contains("sysTid=") => Ok(text),
            (_, text) => Err(failure(&format!("debuggerd -b {pid}"), &text)),
        }
    }

    /// After `am dumpheap -n <pid>` ran past its deadline: stops the guest's `am` (`cmd activity
    /// dumpheap`) simee started, best effort, so no dump is left waiting on the app.
    pub fn stop_native_dump(&self, pid: i32) -> String {
        let command = format!("pkill -f 'dumpheap -n {pid} /data/local/tmp/simee-{pid}-'; true");
        self.run(&["shell", &command], self.deadlines.query).map_or_else(|e| e, |(_, said)| said)
    }

    /// `am dumpheap -n <pid> <file>`: malloc_debug's native heap dump (`backtrace`, so an app launched
    /// with `malloc_stack_logging`), read back as text and removed from the device. Older releases
    /// return before the dump is written, so the file is read until it ends with `END`, stops changing or `limit`
    /// runs out. The text is parsed by `sim_trace::androidmem::native_heap`; a process without
    /// malloc_debug leaves an empty file, which that parser explains.
    pub fn native_heap(&self, pid: i32, limit: Duration) -> Result<String, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let device = format!("/data/local/tmp/simee-{pid}-{}-{}.txt", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let read = self.native_heap_at(pid, &device, limit);
        let _ = self.run(&["shell", &format!("rm -f {device}")], self.deadlines.query);
        read
    }

    fn native_heap_at(&self, pid: i32, device: &str, limit: Duration) -> Result<String, String> {
        let (ok, said) = self.run(&["shell", &format!("am dumpheap -n {pid} {device}")], limit)?;
        dump_outcome(pid, ok, &said)?;
        let deadline = crate::clock::now(crate::clock::Scope::Wait) + limit;
        // How many reads in a row gave this text: a half-written dump keeps growing, a cut one stops.
        let (mut previous, mut same) = (None, 0u32);
        loop {
            let (ok, text) = self.run(&["shell", &format!("cat {device}")], limit)?;
            if ok && text.lines().rev().find(|l| !l.trim().is_empty()).is_some_and(|l| l.trim() == "END") {
                return Ok(text);
            }
            // Without its END the dump is cut or not written yet. Text that stopped changing for two reads
            // is all there will be; an empty file (a process without malloc_debug writes one) gets a few
            // more, since older releases return before ART has written anything. The parser says what it is.
            same = if previous.as_ref() == Some(&text) { same + 1 } else { 0 };
            if ok && same >= if text.trim().is_empty() { 4 } else { 2 } {
                return Ok(text);
            }
            previous = Some(text.clone());
            if crate::clock::now(crate::clock::Scope::Wait) >= deadline {
                crate::clock::expired();
                // What is there, so the parser says what it is (empty: malloc_debug isn't on; cut: truncated).
                return if ok { Ok(text) } else { Err(failure(&format!("am dumpheap -n {pid}"), &text)) };
            }
            sleep(self.deadlines.dump_poll);
        }
    }

    /// `am dumpheap [-g] <pid>` into the device's `/data/local/tmp`, waited for, pulled to `to` (written
    /// under a temporary name, checked, then renamed with owner-only permissions) and removed from
    /// the device. The app is frozen for as long as ART writes the dump (`hprof.cc` suspends all its
    /// threads), and the activity manager refuses an app that isn't debuggable on a user build.
    ///
    /// `am dumpheap` returns before ART has written the file on Android 9 and older (the shell
    /// command only waits from Android 10), so the file is polled until its size stops changing and
    /// it ends with the `HEAP DUMP END` record. Where the command waited, one read of a whole file is enough. `room` is asked, with the file's size, before it is
    /// pulled: it fails the dump when the host has no space for it.
    pub fn dump_heap(
        &self,
        pid: i32,
        gc: bool,
        to: &Path,
        limit: Duration,
        room: &dyn Fn(u64) -> Result<(), String>,
    ) -> Result<Dumped, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let device = format!("/data/local/tmp/simee-{pid}-{}-{}.hprof", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dumped = self.dump_and_pull(pid, gc, &device, to, limit, room);
        // The device copy goes whether or not the dump or the pull worked.
        let _ = self.run(&["shell", &format!("rm -f {device}")], self.deadlines.query);
        dumped
    }

    fn dump_and_pull(
        &self,
        pid: i32,
        gc: bool,
        device: &str,
        to: &Path,
        limit: Duration,
        room: &dyn Fn(u64) -> Result<(), String>,
    ) -> Result<Dumped, String> {
        let command = format!("am dumpheap {}{pid} {device}", if gc { "-g " } else { "" });
        let (ok, said) = self.run(&["shell", &command], limit)?;
        dump_outcome(pid, ok, &said)?;
        let size = self.wait_for_dump(pid, device, waited(&said), limit)?;
        room(size)?;
        let partial = Partial(to.with_extension("hprof.partial"), false);
        let host = partial.0.to_str().ok_or("the dump's path isn't text")?;
        // Made owner-only before adb writes into it (the dump holds the app's memory); adb keeps the mode.
        sim_core::perf::private_file()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&partial.0)
            .map_err(|e| format!("{}: {e}", partial.0.display()))?;
        let (ok, pulled) = self.run(&["pull", device, host], limit)?;
        if !ok {
            return Err(format!(
                "am dumpheap wrote no file to pull ({})",
                failure("adb pull", &pulled).trim_start_matches("adb pull failed: ")
            ));
        }
        private(&partial.0).map_err(|e| format!("{}: {e}", partial.0.display()))?;
        let (header, bytes) = {
            let file = std::fs::File::open(&partial.0).map_err(|e| format!("{}: {e}", partial.0.display()))?;
            let bytes = file.metadata().map_err(|e| e.to_string())?.len();
            if bytes != size {
                return Err(format!("pulled {bytes} of the dump's {size} bytes"));
            }
            if !sim_trace::hprof::ends_complete(&file).map_err(|e| e.to_string())? {
                return Err(format!(
                    "the dump is truncated: its {bytes} bytes don't end with a HEAP DUMP END record (the app may have died while ART wrote it)"
                ));
            }
            let mut file = file;
            std::io::Seek::rewind(&mut file).map_err(|e| e.to_string())?;
            let header = sim_trace::hprof::header(std::io::BufReader::new(file)).map_err(|e| format!("am dumpheap wrote no hprof: {e}"))?;
            (header, bytes)
        };
        std::fs::rename(&partial.0, to).map_err(|e| format!("{}: {e}", to.display()))?;
        partial.keep();
        Ok(Dumped { bytes, header, said })
    }

    /// The size of the device's dump once ART has finished writing it: the same size on two reads
    /// `dump_poll` apart, ending with the HEAP DUMP END record (tag 0x2C, time 0, length 0); one such
    /// read when the command itself waited (`written`).
    fn wait_for_dump(&self, pid: i32, device: &str, written: bool, limit: Duration) -> Result<u64, String> {
        // The size, then the nine bytes ending at that size: the file only grows, so the bytes are the
        // END record only if the file ended there, whatever it does between the two reads.
        let probe = format!("s=$(stat -c %s {device}) && echo $s && tail -c +$((s>8?s-8:1)) {device} | head -c 9 | od -An -tx1");
        let deadline = crate::clock::now(crate::clock::Scope::Wait) + limit;
        let mut previous = None;
        loop {
            let (ok, text) = self.run(&["shell", &probe], self.deadlines.query)?;
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            let size = ok.then(|| lines.next()).flatten().and_then(|l| l.parse::<u64>().ok());
            let ended = lines.collect::<Vec<_>>().join("").replace(' ', "") == "2c0000000000000000";
            match size {
                Some(size) if ended && (written || previous == Some(size)) => return Ok(size),
                _ => previous = size,
            }
            if crate::clock::now(crate::clock::Scope::Wait) >= deadline {
                crate::clock::expired();
                return Err(match size {
                    None => format!("am dumpheap {pid} wrote no file: {}", failure("stat", &text).trim_start_matches("stat failed: ")),
                    Some(size) => format!(
                        "the dump of pid {pid} didn't finish within {limit:?}: the device file is {size} bytes and {} (`am dumpheap` returns before ART has written the dump on Android 9 and older); give a longer timeout_s",
                        if ended { "still changing" } else { "has no HEAP DUMP END record yet" }
                    ),
                });
            }
            sleep(self.deadlines.dump_poll);
        }
    }
}

/// A host file that is removed when this goes out of scope, unless it was moved into place.
struct Partial(std::path::PathBuf, bool);

impl Partial {
    fn keep(mut self) {
        self.1 = true;
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if !self.1 {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

/// Owner-only (0600) on a Unix host; Windows files are the user's by their folder's access list.
fn private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Whether `am dumpheap` returned only once ART had written the dump: from Android 10 it says that it waits.
fn waited(said: &str) -> bool {
    said.lines().any(|l| l.trim() == "Waiting for dump to finish...")
}

/// What `am dumpheap` printed, as AOSP prints it: from Android 10 a refusal is a blank line,
/// `Exception occurred while executing 'dumpheap':` and the exception (`BasicShellCommandHandler`),
/// ART's own failure is `HEAP DUMP FAILED on process <name>.` with exit status -1, and Android 9's
/// shell command printed `Error: …`. Anything that exited non-zero failed.
fn dump_outcome(pid: i32, ok: bool, said: &str) -> Result<(), String> {
    let lines: Vec<&str> = said.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if let Some(line) = lines.iter().find(|l| l.contains("not debuggable")) {
        return Err(format!(
            "pid {pid} can't be dumped: it isn't debuggable ({line}). On a user build only a debuggable app can be (a profileable one \
             can't); a google_apis (userdebug) image dumps any app"
        ));
    }
    if let Some(line) = lines.iter().find(|l| l.contains("HEAP DUMP FAILED")) {
        return Err(format!("ART failed to write the dump of pid {pid} ({line}): the app may have died, or can't write the file"));
    }
    let exception = lines
        .iter()
        .find(|l| l.starts_with("java.") || l.starts_with("android.") || l.contains("Exception:"))
        .or_else(|| lines.iter().find(|l| l.starts_with("Error")));
    match (ok, exception) {
        (_, Some(line)) => Err(format!("am dumpheap {pid} failed: {line}")),
        (false, None) => Err(failure(&format!("am dumpheap {pid}"), said)),
        (true, None) => Ok(()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::AdbRig;

    fn quick(rig: &AdbRig) -> Adb {
        rig.adb("emulator-5554")
    }

    #[test]
    fn a_target_is_a_running_process_by_package_or_pid() {
        let rig = AdbRig::new("memtarget");
        let adb = quick(&rig);
        let t = adb.mem_target(Some("com.example.app"), None).expect("by package");
        assert_eq!((t.pid, t.process.as_str(), t.package.as_deref()), (4321, "com.example.app", Some("com.example.app")));
        let remote = adb.mem_target(None, Some(4400)).expect("by pid");
        assert_eq!((remote.process.as_str(), remote.package.as_deref()), ("com.example.app:remote", Some("com.example.app")));
        assert_eq!(adb.mem_target(None, Some(612)).expect("native").package, None);
        assert!(adb.mem_target(Some("com.missing.app"), None).is_err_and(|e| e.contains("isn't running")));
        assert!(adb.mem_target(None, Some(1)).is_ok(), "init is a process");
        assert!(adb.mem_target(None, Some(31337)).is_err_and(|e| e.contains("not a process")));
        assert!(adb.mem_target(Some("com.example.app"), Some(1)).is_err());
        assert!(adb.mem_target(None, None).is_err());
        assert!(adb.mem_target(Some("com.example.app; reboot"), None).is_err(), "a package name is checked before it reaches a shell");
    }

    #[test]
    fn smaps_comes_with_the_rollup_and_is_read_as_root() {
        let rig = AdbRig::new("smaps");
        let (smaps, rollup) = quick(&rig).smaps(4321, Some("com.example.app"), Duration::from_secs(10)).expect("smaps");
        assert!(smaps.contains("[anon:dalvik-main space"), "{smaps}");
        assert!(!smaps.contains(smaps_access::ROLLUP_MARK));
        assert!(rollup.is_some_and(|r| r.contains("Pss_Anon")));
        let calls = rig.fake.calls();
        assert!(calls.iter().any(|c| c.starts_with("shell f=/proc/4321; if [ \"$(id -u)\" = 0 ]") && c.contains("su 0")), "{calls:?}");
    }

    #[test]
    fn a_missing_pid_and_a_missing_su_are_told_apart() {
        let rig = AdbRig::new("smaps-refused");
        let adb = quick(&rig);
        assert!(adb.smaps(999_999, Some("com.example.app"), Duration::from_secs(10)).is_err_and(|e| e == "pid 999999 is gone"));
        rig.fake.image("noroot");
        let e = adb.smaps(612, None, Duration::from_secs(10)).expect_err("no su, and a native process has no run-as");
        assert!(e.contains("needs root") && e.contains("ro.debuggable=0") && e.contains("google_apis"), "{e}");
        assert!(e.contains("isn't an app's process") && e.contains("mem_meminfo"), "{e}");
    }

    #[test]
    fn a_user_image_reads_a_debuggable_apps_smaps_through_run_as() {
        let rig = AdbRig::new("smaps-runas");
        rig.fake.image("noroot");
        let (smaps, rollup) = quick(&rig).smaps(4321, Some("com.example.app"), Duration::from_secs(10)).expect("run-as read");
        assert!(smaps.contains("[anon:dalvik-main space"), "{smaps}");
        assert!(!smaps.contains("@rollup"));
        assert!(rollup.is_some_and(|r| r.contains("Pss_Anon")));
        let calls = rig.fake.calls();
        let root = calls.iter().position(|c| c.starts_with("shell f=/proc/4321;")).expect("root tried first");
        let run_as = calls.iter().position(|c| c.starts_with("shell run-as com.example.app sh -c 'f=/proc/4321;")).expect("then run-as");
        assert!(root < run_as, "{calls:?}");
    }

    #[test]
    fn a_user_image_and_an_app_that_isnt_debuggable_say_why_both_ways_failed() {
        let rig = AdbRig::new("smaps-runas-refused");
        rig.fake.image("noroot");
        rig.fake.image("notdebuggable");
        let adb = quick(&rig);
        let e = adb.smaps(4321, Some("com.example.app"), Duration::from_secs(10)).expect_err("neither way");
        assert!(e.contains("needs root or a debuggable app") && e.contains("com.example.app isn't debuggable"), "{e}");
        assert!(e.contains("ro.debuggable=0 (ro.build.type user)") && e.contains("mem_meminfo"), "{e}");
        assert!(adb.smaps(4321, Some("com.example.app; reboot"), Duration::from_secs(10)).is_err());
        assert!(!rig.fake.calls().iter().any(|c| c.contains("reboot")), "a package name is checked before it reaches a shell");
    }

    #[test]
    fn meminfo_asks_dumpsys_with_its_own_timeout() {
        let rig = AdbRig::new("meminfo");
        let adb = quick(&rig);
        let text = adb.meminfo(4321, true, Duration::from_secs(20)).expect("meminfo");
        assert!(text.contains("** MEMINFO in pid 4321 [com.example.app] **") && text.contains("Dalvik Details"));
        assert!(adb.meminfo(4321, false, Duration::from_secs(20)).is_ok_and(|t| !t.contains("Dalvik Details")));
        assert!(rig.fake.calls().iter().any(|c| c == "shell dumpsys -t 20 meminfo -d 4321"), "{:?}", rig.fake.calls());
        let e = adb.meminfo(555, false, Duration::from_secs(20)).expect_err("gone");
        assert!(e.contains("No process found for: 555"), "{e}");
    }

    #[test]
    fn unreachable_returns_the_scan_or_its_refusal_as_printed() {
        let rig = AdbRig::new("unreachable");
        let adb = quick(&rig);
        let report = |s: Scan| match s {
            Scan::Report(text) => text,
            other => panic!("{other:?}"),
        };
        assert!(adb.unreachable(4321).map(report).is_ok_and(|t| t.contains("Unreachable memory") && t.contains("bytes unreachable at")));
        assert!(adb.unreachable(4400).map(report).is_ok_and(|t| t.contains("Failed to get unreachable memory")));
        assert!(rig.fake.calls().iter().any(|c| c == "shell dumpsys -t 40 meminfo --unreachable 4321"));
    }

    #[test]
    fn a_scan_past_the_activity_managers_30_s_is_a_timeout_and_what_it_left_is_stopped() {
        let rig = AdbRig::new("unreachable-timeout");
        let adb = quick(&rig);
        rig.fake.put("unreachable.timeout", b"");
        let scan = adb.unreachable(4321).expect("scan");
        assert!(matches!(&scan, Scan::TimedOut { said, by_host: false } if said.contains("Got IoException!")), "{scan:?}");
        let t = adb.mem_target(Some("com.example.app"), None).expect("target");
        adb.stop_scan(&t);
        let stop = rig.fake.calls().into_iter().find(|c| c.starts_with("shell pkill -f 'meminfo --unreachable 4321$'")).expect("stop");
        assert!(stop.contains("[ \"$pp\" = 4321 ] && [ \"$n\" = 'com.example.app' ]") && stop.contains("su 0 kill -9 $c"), "{stop}");
        adb.stop_native_dump(4321);
        assert!(rig.fake.calls().iter().any(|c| c == "shell pkill -f 'dumpheap -n 4321 /data/local/tmp/simee-4321-'; true"));
        assert!(timed_out("`adb -s x shell dumpsys` timed out after 60s; stopped it") && !timed_out("timed out waiting for adbd"));
    }

    /// The smallest whole dump: ART's header (ids of 4) and the HEAP DUMP END record.
    fn tiny() -> Vec<u8> {
        let mut d = b"JAVA PROFILE 1.0.3\0".to_vec();
        d.extend(4u32.to_be_bytes());
        d.extend(1_700_000_000_000u64.to_be_bytes());
        d.extend([0x2C, 0, 0, 0, 0, 0, 0, 0, 0]);
        d
    }

    fn fast(rig: &AdbRig) -> Adb {
        let mut adb = quick(rig);
        adb.deadlines.dump_poll = Duration::from_millis(20);
        std::fs::create_dir_all(&rig.root).expect("dir");
        adb
    }

    fn roomy(_: u64) -> Result<(), String> {
        Ok(())
    }

    #[test]
    fn a_heap_dump_is_waited_for_pulled_checked_and_removed_from_the_device() {
        let rig = AdbRig::new("dumpheap");
        let adb = fast(&rig);
        rig.fake.put("hprof.sample", &tiny());
        let to = rig.root.join("out.hprof");
        let asked = std::cell::Cell::new(0);
        let d = adb
            .dump_heap(4321, true, &to, Duration::from_secs(20), &|n| {
                asked.set(n);
                Ok(())
            })
            .expect("dump");
        assert_eq!((d.bytes, d.header.id_size, d.header.version.as_str()), (40, 4, "JAVA PROFILE 1.0.3"));
        assert!(d.said.contains("Waiting for dump to finish"), "{}", d.said);
        assert_eq!(asked.get(), 40, "room is asked with the device file's size");
        assert_eq!(std::fs::metadata(&to).expect("file").len(), 40);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&to).expect("file").permissions().mode() & 0o777, 0o600, "owner-only");
        }
        assert!(!to.with_extension("hprof.partial").exists());
        let calls = rig.fake.calls();
        let dump = calls.iter().find(|c| c.starts_with("shell am dumpheap -g 4321 /data/local/tmp/simee-4321-")).expect("dumpheap");
        let device = dump.rsplit(' ').next().expect("path");
        assert!(
            calls.iter().any(|c| c
                == &format!("shell s=$(stat -c %s {device}) && echo $s && tail -c +$((s>8?s-8:1)) {device} | head -c 9 | od -An -tx1")),
            "{calls:?}"
        );
        let probes = calls.iter().filter(|c| c.starts_with("shell s=$(stat -c %s")).count();
        assert_eq!(probes, 1, "the command waited for ART, so nothing is waited for again");
        assert!(calls.iter().any(|c| c == &format!("pull {device} {}", to.with_extension("hprof.partial").display())), "{calls:?}");
        assert!(calls.iter().any(|c| c == &format!("shell rm -f {device}")), "the device copy goes: {calls:?}");
        // Without -g when asked not to.
        adb.dump_heap(4321, false, &to, Duration::from_secs(20), &roomy).expect("dump");
        assert!(rig.fake.calls().iter().any(|c| c.starts_with("shell am dumpheap 4321 /data/local/tmp/")));
    }

    #[test]
    fn a_dump_still_being_written_is_waited_for() {
        // Android 9 and older: `am dumpheap` returns at once and the file grows afterwards.
        let rig = AdbRig::new("dumpheap-slow");
        let adb = fast(&rig);
        rig.fake.put("hprof.sample", &tiny());
        rig.fake.put("slowdump", b"");
        let to = rig.root.join("out.hprof");
        let d = adb.dump_heap(4321, true, &to, Duration::from_secs(20), &roomy).expect("dump");
        assert_eq!(d.bytes, 40, "the whole file, not the half it had when the command returned");
        assert_eq!(std::fs::metadata(&to).expect("file").len(), 40);
        let probes = rig.fake.calls().iter().filter(|c| c.starts_with("shell s=$(stat -c %s")).count();
        assert!(probes >= 3, "polled until it was whole and unchanged: {probes}");
    }

    #[test]
    fn a_dump_that_never_ends_is_refused() {
        let rig = AdbRig::new("dumpheap-never");
        let adb = fast(&rig);
        let mut half = tiny();
        half.truncate(31);
        rig.fake.put("hprof.sample", &half);
        let to = rig.root.join("out.hprof");
        let e = adb.dump_heap(4321, true, &to, Duration::from_millis(400), &roomy).expect_err("truncated");
        assert!(e.contains("didn't finish") && e.contains("no HEAP DUMP END record") && e.contains("Android 9"), "{e}");
        assert!(!to.exists() && !to.with_extension("hprof.partial").exists());
        assert!(!rig.fake.calls().iter().any(|c| c.starts_with("pull ")), "nothing was pulled");
        assert!(rig.fake.calls().iter().any(|c| c.starts_with("shell rm -f /data/local/tmp/simee-")));
    }

    #[test]
    fn refusals_say_what_aosp_says_and_what_to_do() {
        let rig = AdbRig::new("dumpheap-refused");
        let adb = fast(&rig);
        let to = rig.root.join("out.hprof");
        // Android 10 and later: a blank line, the header, then the exception, with a non-zero exit.
        let e = adb.dump_heap(4400, true, &to, Duration::from_secs(20), &roomy).expect_err("not debuggable");
        assert!(
            e.contains("isn't debuggable") && e.contains("Process not debuggable: com.example.app:remote") && e.contains("userdebug"),
            "{e}"
        );
        // ART's own failure.
        let e = adb.dump_heap(4500, true, &to, Duration::from_secs(20), &roomy).expect_err("failed");
        assert!(
            e.contains("ART failed to write the dump") && e.contains("HEAP DUMP FAILED on process com.google.android.gms.persistent"),
            "{e}"
        );
        assert!(!to.exists() && !to.with_extension("hprof.partial").exists());
        let calls = rig.fake.calls();
        assert_eq!(calls.iter().filter(|c| c.starts_with("shell rm -f /data/local/tmp/simee-")).count(), 2, "{calls:?}");
        assert!(!calls.iter().any(|c| c.starts_with("pull ")));
    }

    #[test]
    fn what_am_dumpheap_prints_is_read_line_by_line() {
        assert!(dump_outcome(1, true, "File: /x\nWaiting for dump to finish...\n").is_ok());
        let ten = "\nException occurred while executing 'dumpheap':\njava.lang.SecurityException: Process not debuggable: com.x\n\tat a.b(C.java:1)\n";
        assert!(dump_outcome(1, false, ten).is_err_and(|e| e.contains("Process not debuggable: com.x") && e.contains("userdebug")));
        // Android 9's shell printed `Error: …`.
        assert!(
            dump_outcome(1, true, "Error: java.lang.SecurityException: Process not debuggable: ProcessRecord{1 2:x/u0a1}\n")
                .is_err_and(|e| e.contains("isn't debuggable"))
        );
        // Some other exception, and a non-zero exit with no explanation.
        assert!(
            dump_outcome(
                7,
                false,
                "\nException occurred while executing 'dumpheap':\njava.lang.IllegalArgumentException: Unknown process: x\n"
            )
            .is_err_and(|e| e == "am dumpheap 7 failed: java.lang.IllegalArgumentException: Unknown process: x")
        );
        assert!(dump_outcome(7, false, "").is_err_and(|e| e.contains("am dumpheap 7 failed")));
        assert!(dump_outcome(1, true, "HEAP DUMP FAILED on process x.\n").is_err());
    }

    #[test]
    fn a_dump_that_isnt_an_hprof_or_has_no_room_leaves_nothing_behind() {
        let rig = AdbRig::new("dumpheap-bad");
        let adb = fast(&rig);
        let to = rig.root.join("out.hprof");
        // Ends as a dump does, but starts as nothing.
        let mut junk = vec![b'x'; 31];
        junk.extend([0x2C, 0, 0, 0, 0, 0, 0, 0, 0]);
        rig.fake.put("hprof.sample", &junk);
        let e = adb.dump_heap(4321, true, &to, Duration::from_secs(20), &roomy).expect_err("garbage");
        assert!(e.contains("wrote no hprof") && e.contains("not an hprof"), "{e}");
        assert!(!to.exists() && !to.with_extension("hprof.partial").exists());
        // No room on the host: refused before the pull.
        let pulls = || rig.fake.calls().iter().filter(|c| c.starts_with("pull ")).count();
        let before = pulls();
        rig.fake.put("hprof.sample", &tiny());
        let e = adb.dump_heap(4321, true, &to, Duration::from_secs(20), &|n| Err(format!("{n} bytes won't fit"))).expect_err("no room");
        assert_eq!(e, "40 bytes won't fit");
        assert_eq!(pulls(), before, "no pull");
        // Still removed from the device after both.
        let calls = rig.fake.calls();
        assert_eq!(calls.iter().filter(|c| c.starts_with("shell rm -f /data/local/tmp/simee-")).count(), 2, "{calls:?}");
        // Nothing to wait for.
        std::fs::remove_file(rig.root.join("sdk/platform-tools/hprof.sample")).expect("rm sample");
        // Its wait ends once the guest has been asked for the dump's size once and had none: the
        // clock jumps past the limit then, not after however long a loaded host takes to get there.
        let _jump = crate::clock::jump_when(crate::clock::Scope::Wait, rig.fake.has_call("shell s=$(stat", true));
        let e = adb.dump_heap(4321, true, &to, crate::clock::LIMIT, &roomy).expect_err("no file");
        assert!(e.contains("wrote no file"), "{e}");
    }

    #[test]
    fn a_pull_that_times_out_leaves_no_partial_file() {
        let rig = AdbRig::new("dumpheap-pull");
        let adb = fast(&rig);
        rig.fake.put("hprof.sample", &tiny());
        rig.fake.put("slowpull", b"");
        let to = rig.root.join("out.hprof");
        // The pull's limit passes once adb has been asked for it, and a process the pull left
        // holding its pipes is waited on only briefly.
        let _jump = crate::clock::jump_when(crate::clock::Scope::Call, rig.fake.has_call("pull ", true));
        crate::apps::TEST_PIPE_GRACE.set(Some(Duration::from_millis(100)));
        let e = adb.dump_heap(4321, true, &to, crate::clock::LIMIT, &roomy).expect_err("timeout");
        assert!(e.contains("timed out"), "{e}");
        assert!(!to.exists() && !to.with_extension("hprof.partial").exists(), "the half-pulled file is removed");
    }
}
