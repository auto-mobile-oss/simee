//! The app processes a leak scan left deadlocked on API 34 and older (#2972), and getting them
//! running again.
//!
//! The cause, read with `debuggerd -b` from an app whose scan timed out (API 34 `google_apis`, an
//! app launched with malloc_debug's `backtrace`): libmemunreachable's `GetUnreachableMemory` calls
//! `malloc_disable`, which malloc_debug's `debug_malloc_disable` answers by taking the allocator's
//! (scudo's) locks and then its own pointer table's lock (`PointerData::PrepareFork`). A thread
//! freeing memory at that moment holds the pointer table's lock (`PointerData::Remove`) and waits for
//! scudo's. Neither ever lets go: no thread is ptrace-stopped and no helper process is left, every
//! other thread blocks in its next `malloc` or `free`, and the app never runs again (`am dumpheap -n`
//! hangs on the same locks). It is a race, so most scans finish in about a second; API 35 showed
//! none. Nothing can resume such a process, so after a timed-out scan simee reads its stacks
//! ([`deadlocked`]) and, when they show the deadlock, relaunches the app with malloc_stack_logging
//! ([`Recovery`]). A scan that was only slow is left alone.
//!
//! When the stacks can't be read or the app can't be relaunched or stopped, simee keeps one line per
//! such process in the device's state directory (`<avd>/simee/mem-wedged`), so a later call on that
//! pid fails at once with the fix instead of hanging, and forgets the line once the process runs
//! under another pid.

use std::path::{Path, PathBuf};

use crate::apps::Adb;
use crate::mem::Target;

/// The file's name in the device's state directory.
const FILE: &str = "mem-wedged";

/// The newest API level whose leak scans can wedge the app (API 35 showed none).
pub const LAST_WEDGING_API: u32 = 34;

/// Whether a scan that timed out on an image of `api` leaves the app wedged; an unknown level is
/// treated as a newer one, so nothing changes there.
pub fn wedges(api: Option<u32>) -> bool {
    api.is_some_and(|api| api <= LAST_WEDGING_API)
}

/// One process whose scan timed out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wedge {
    pub pid: i32,
    /// Its process name then, so a pid the kernel gave to another process later isn't taken for it.
    pub process: String,
}

/// The wedged processes of one device, kept in its state directory.
#[derive(Clone, Debug)]
pub struct WedgeLog {
    path: PathBuf,
}

impl WedgeLog {
    /// The log in `state_dir` (`Device::state_dir`, `<avd>/simee/`).
    pub fn at(state_dir: &Path) -> WedgeLog {
        WedgeLog { path: state_dir.join(FILE) }
    }

    /// The processes it holds; none when there is no file or it can't be read.
    pub fn load(&self) -> Vec<Wedge> {
        std::fs::read_to_string(&self.path).map(|text| parse(&text)).unwrap_or_default()
    }

    /// Remembers that `t`'s scan timed out.
    pub fn record(&self, t: &Target) -> Result<(), String> {
        let mut all = self.load();
        let wedge = Wedge { pid: t.pid, process: t.process.clone() };
        if !all.contains(&wedge) {
            all.push(wedge);
        }
        self.save(&all)
    }

    /// The record for `t` when its process is the one remembered as wedged. Records `t` shows are
    /// stale go first: one of `t`'s process under another pid (the app was relaunched) and one of
    /// `t`'s pid under another name (the pid was reused).
    pub fn check(&self, t: &Target) -> Option<Wedge> {
        let all = self.load();
        let (kept, hit) = settle(&all, t);
        if kept.len() != all.len() {
            // Best effort: a log that can't be rewritten is read and settled again next time.
            let _ = self.save(&kept);
        }
        hit
    }

    fn save(&self, all: &[Wedge]) -> Result<(), String> {
        if all.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", self.path.display())),
                _ => Ok(()),
            };
        }
        let dir = self.path.parent().ok_or("the wedge log has no directory")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let temp = self.path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&temp, render(all)).map_err(|e| format!("{}: {e}", temp.display()))?;
        std::fs::rename(&temp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("{}: {e}", self.path.display())
        })
    }
}

/// The records still standing once `t` is known to run, and the one that is `t`'s.
pub fn settle(all: &[Wedge], t: &Target) -> (Vec<Wedge>, Option<Wedge>) {
    let kept: Vec<Wedge> = all.iter().filter(|w| (w.pid == t.pid) == (w.process == t.process)).cloned().collect();
    let hit = kept.iter().find(|w| w.pid == t.pid).cloned();
    (kept, hit)
}

/// `<pid>\t<process>` per line.
fn render(all: &[Wedge]) -> String {
    all.iter().map(|w| format!("{}\t{}\n", w.pid, w.process)).collect()
}

fn parse(text: &str) -> Vec<Wedge> {
    text.lines()
        .filter_map(|l| {
            let (pid, process) = l.split_once('\t')?;
            Some(Wedge { pid: pid.trim().parse().ok()?, process: process.trim().to_owned() })
        })
        .filter(|w| !w.process.is_empty())
        .collect()
}

/// The frame only a thread blocked in malloc_debug's `malloc_disable` shows: the function takes
/// two locks and returns, so a stack that holds it is waiting for one of them.
const DISABLE_FRAME: &str = "debug_malloc_disable";

/// Whether `debuggerd -b`'s stacks (`stacks`) show the deadlock a scan leaves: a thread blocked in
/// malloc_debug's `malloc_disable`. Answers the blocked thread's name.
pub fn deadlocked(stacks: &str) -> Option<String> {
    let mut thread = None;
    for line in stacks.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('"') {
            thread = rest.split_once('"').map(|(name, _)| name.to_owned());
        } else if line.starts_with('#') && line.contains(DISABLE_FRAME) {
            return Some(thread.unwrap_or_default());
        }
    }
    None
}

/// What simee did about a process whose scan or native dump timed out on an image that can deadlock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// Its stacks show no deadlock: the scan was slow, and the process runs on.
    Running,
    /// It was deadlocked (`thread` blocked in `malloc_disable`); the app was relaunched with
    /// malloc_stack_logging, under `pid` (`None` when no process showed up in time).
    /// `verified`: whether malloc_debug came up in the new process (`BacktraceLaunch::verified`).
    Relaunched { thread: String, pid: Option<u32>, verified: bool },
    /// It was deadlocked and relaunching failed (`why`); the app was force-stopped instead.
    Stopped { thread: String, why: String },
    /// Deadlocked and not cleared (`why`): its pid is recorded in the [`WedgeLog`].
    Wedged { why: String },
    /// Its threads couldn't be read (`why`), so whether it is deadlocked is unknown. A `mem_leaks`
    /// scan records its pid, as it did before (#2978); a `mem_alloc_sites` dump records nothing, so a
    /// retry with a larger `timeout_s` still runs.
    Unreadable { why: String },
}

impl Adb {
    /// After a scan or native dump of `t` timed out (and [`Adb::stop_scan`]): reads its stacks and,
    /// when they show the malloc_debug deadlock, relaunches its app with malloc_stack_logging (the
    /// deadlock needs malloc_debug, so the app had it), or force-stops the app when that fails.
    pub fn recover(&self, t: &Target) -> Recovery {
        let stacks = match self.native_stacks(t.pid) {
            Ok(stacks) => stacks,
            Err(e) => return Recovery::Unreadable { why: format!("its threads couldn't be read to tell ({e})") },
        };
        let Some(thread) = deadlocked(&stacks) else { return Recovery::Running };
        let Some(package) = &t.package else {
            return Recovery::Wedged { why: "it is deadlocked, and it is no app's process, so simee can't relaunch it".into() };
        };
        let why = match self.launch_with_backtraces(package) {
            Ok(l) => return Recovery::Relaunched { thread, pid: l.launched.pid, verified: l.verified },
            Err(e) => e,
        };
        match self.terminate(package) {
            Ok(()) => Recovery::Stopped { thread, why },
            Err(e) => {
                Recovery::Wedged { why: format!("it is deadlocked, relaunching it failed ({why}) and so did force-stopping it ({e})") }
            }
        }
    }
}

/// How to get a fresh process of `t`: relaunch its app, or restart it when it is no app's.
fn relaunch(t: &Target) -> String {
    match &t.package {
        Some(package) => format!(
            "relaunch the app (`simee launch <device> {package} --malloc-stack-logging`, or force-stop and start it) and call again"
        ),
        None => "restart the process and call again".into(),
    }
}

/// The deadlock, for an error.
fn cause(thread: &str) -> String {
    format!(
        "The app was deadlocked, not slow: its thread `{thread}` was blocked in malloc_debug's `malloc_disable`, which the scan \
         calls and which on API {LAST_WEDGING_API} takes the allocator's lock before malloc_debug's own while a thread freeing \
         memory holds malloc_debug's and waits for the allocator's, so it could never run again"
    )
}

/// `method`'s error when what it ran on `t` timed out (`said`: what timed out, the activity manager's
/// `Got IoException!` or simee's own deadline) on an image that can deadlock, and `r` is what simee
/// did about it.
pub fn timed_out(method: &str, t: &Target, said: &str, r: &Recovery) -> String {
    let head = format!("{method} on pid {} ({}): {}", t.pid, t.process, said.trim());
    let again = if method == "mem_leaks" { "; most scans finish in about a second" } else { "" };
    match r {
        Recovery::Running if method == "mem_alloc_sites" => {
            format!("{head}. Its threads show no deadlock, so the app runs on: call again with a larger `timeout_s`")
        }
        Recovery::Running => {
            format!("{head}. Its threads show no deadlock, so the app runs on: a smaller heap finishes within the activity manager's 30 s")
        }
        Recovery::Relaunched { thread, pid, verified } => format!(
            "{head}. {}; simee relaunched {} with malloc_stack_logging ({}){}: call again{again}",
            cause(thread),
            t.package.as_deref().unwrap_or(&t.process),
            pid.map_or_else(|| "its process didn't show up yet".to_owned(), |pid| format!("now pid {pid}")),
            if *verified { "" } else { ", but nothing confirmed malloc_debug came up in it, so its dump may have no stacks" }
        ),
        Recovery::Unreadable { why } if method == "mem_alloc_sites" => format!(
            "{head}. The dump timed out and the app's stacks were unreadable, so simee can't tell whether it is deadlocked: {why}. \
             Call again with a larger `timeout_s`"
        ),
        Recovery::Stopped { thread, why } => format!(
            "{head}. {}; relaunching it with malloc_stack_logging failed ({why}), so simee force-stopped it: launch it again and \
             call again",
            cause(thread)
        ),
        Recovery::Wedged { why } | Recovery::Unreadable { why } => format!(
            "{head}. On API {LAST_WEDGING_API} a timed-out scan can leave an app launched with malloc_debug deadlocked, and simee \
             couldn't clear it: {why}. `mem_alloc_sites` and further scans of pid {} would hang, so simee refuses them for this \
             pid. To scan again, {}",
            t.pid,
            relaunch(t)
        ),
    }
}

/// The error of `method` on `t`, which a timed-out scan left deadlocked and simee couldn't clear.
pub fn refused(method: &str, t: &Target) -> String {
    format!(
        "{method} on pid {} ({}): an earlier leak scan (`mem_leaks`) of this pid timed out and left the app deadlocked in \
         malloc_debug (API {LAST_WEDGING_API}), which simee couldn't clear (an `am dumpheap -n` of it hangs for minutes); {}. \
         simee forgets this once the app runs under a new pid",
        t.pid,
        t.process,
        relaunch(t)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(pid: i32, process: &str) -> Target {
        Target { pid, process: process.into(), package: Some("com.example.app".into()) }
    }

    fn dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-wedge-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn only_api_34_and_older_wedge() {
        assert!(wedges(Some(34)) && wedges(Some(30)));
        assert!(!wedges(Some(35)) && !wedges(Some(36)) && !wedges(None));
    }

    #[test]
    fn a_recorded_pid_is_found_and_forgotten_once_the_app_runs_under_another() {
        let dir = dir("log");
        let log = WedgeLog::at(&dir);
        let app = target(4321, "com.example.app");
        assert_eq!(log.check(&app), None, "nothing recorded");
        log.record(&app).expect("record");
        log.record(&app).expect("twice is once");
        log.record(&target(5000, "com.other")).expect("another");
        assert_eq!(log.load().len(), 2);
        assert_eq!(log.check(&app), Some(Wedge { pid: 4321, process: "com.example.app".into() }));
        // Relaunched: the same process under a new pid drops the record; the other app's stays.
        assert_eq!(log.check(&target(4400, "com.example.app")), None);
        assert_eq!(log.load(), vec![Wedge { pid: 5000, process: "com.other".into() }]);
        // A pid the kernel gave another process is not the wedged one.
        assert_eq!(log.check(&target(5000, "com.reused")), None);
        assert!(log.load().is_empty() && !dir.join(FILE).exists(), "the last record removes the file");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn settle_keeps_records_the_target_says_nothing_against() {
        let all = vec![
            Wedge { pid: 1, process: "a".into() },
            Wedge { pid: 2, process: "b".into() },
            Wedge { pid: 3, process: "a:remote".into() },
        ];
        let (kept, hit) = settle(&all, &target(2, "b"));
        assert_eq!((kept.len(), hit.map(|w| w.pid)), (3, Some(2)));
        let (kept, hit) = settle(&all, &target(9, "a"));
        assert_eq!((kept.iter().map(|w| w.pid).collect::<Vec<_>>(), hit), (vec![2, 3], None));
    }

    #[test]
    fn an_unreadable_line_is_skipped() {
        assert_eq!(parse("x\tcom.a\n7\t\n8\tcom.b\n9\n"), vec![Wedge { pid: 8, process: "com.b".into() }]);
    }

    /// `debuggerd -b` of an app a scan deadlocked on API 34 (trimmed: two of its 23 threads, frames cut).
    const DEADLOCKED: &str = r#"----- pid 7631 at 2026-12-10 19:57:01 -----
Cmd line: com.rl01.leak
ABI: 'arm64'

"ReferenceQueueD" sysTid=7640
    #01 pc 0000000000054e28  /apex/com.android.runtime/lib64/bionic/libc.so (scudo::HybridMutex::lockSlow()+72)
    #06 pc 0000000000026ac8  /apex/com.android.runtime/lib64/libc_malloc_debug.so (PointerData::Remove(void const*)+272)

"binder:7631_1" sysTid=7643
    #04 pc 0000000000027ff8  /apex/com.android.runtime/lib64/libc_malloc_debug.so (PointerData::PrepareFork()+28)
    #05 pc 0000000000025598  /apex/com.android.runtime/lib64/libc_malloc_debug.so (debug_malloc_disable+60)
    #06 pc 00000000000151bc  /system/lib64/libmemunreachable.so (android::GetUnreachableMemory(android::UnreachableMemoryInfo&, unsigned long)+324)

----- end 7631 -----
"#;

    #[test]
    fn a_thread_blocked_in_malloc_disable_is_the_deadlock() {
        assert_eq!(deadlocked(DEADLOCKED).as_deref(), Some("binder:7631_1"));
        // A slow scan: the binder thread waits for libmemunreachable's helper, malloc_disable has returned.
        let slow = DEADLOCKED.replace("(debug_malloc_disable+60)", "(waitpid+8)");
        assert_eq!(deadlocked(&slow), None);
        assert_eq!(deadlocked(""), None);
    }

    #[test]
    fn the_errors_say_what_simee_did() {
        let t = target(4321, "com.example.app");
        let said = "the leak scan timed out (Got IoException!)\n";
        let e = timed_out("mem_leaks", &t, said, &Recovery::Relaunched { thread: "binder:4321_1".into(), pid: Some(4400), verified: true });
        assert!(e.starts_with("mem_leaks on pid 4321 (com.example.app): the leak scan timed out (Got IoException!). "), "{e}");
        assert!(e.contains("deadlocked") && e.contains("`binder:4321_1`") && e.contains("API 34"), "{e}");
        assert!(e.contains("relaunched com.example.app with malloc_stack_logging (now pid 4400): call again"), "{e}");
        let e = timed_out("mem_alloc_sites", &t, "x", &Recovery::Relaunched { thread: "b".into(), pid: None, verified: false });
        assert!(e.contains("didn't show up yet") && !e.contains("about a second"), "{e}");
        assert!(e.contains("nothing confirmed malloc_debug came up"), "{e}");
        let e = timed_out("mem_alloc_sites", &t, "x", &Recovery::Running);
        assert!(e.contains("larger `timeout_s`") && !e.contains("30 s"), "{e}");
        let e = timed_out("mem_alloc_sites", &t, "x", &Recovery::Unreadable { why: "denied".into() });
        assert!(
            e.contains("stacks were unreadable") && e.contains("denied") && e.contains("larger `timeout_s`") && !e.contains("refuses"),
            "{e}"
        );
        let e = timed_out("mem_leaks", &t, "x", &Recovery::Unreadable { why: "denied".into() });
        assert!(e.contains("couldn't clear it: denied") && e.contains("refuses them"), "{e}");
        let e = timed_out("mem_leaks", &t, "x", &Recovery::Stopped { thread: "b".into(), why: "setprop failed".into() });
        assert!(e.contains("failed (setprop failed), so simee force-stopped it"), "{e}");
        let e = timed_out("mem_leaks", &t, "x", &Recovery::Running);
        assert!(e.contains("no deadlock") && e.contains("smaller heap") && !e.contains("relaunch"), "{e}");
        let e = timed_out("mem_leaks", &t, "x", &Recovery::Wedged { why: "debuggerd failed".into() });
        assert!(e.contains("couldn't clear it: debuggerd failed") && e.contains("refuses them"), "{e}");
        assert!(e.contains("relaunch the app (`simee launch <device> com.example.app --malloc-stack-logging`"), "{e}");
        let e = refused("mem_alloc_sites", &t);
        assert!(e.starts_with("mem_alloc_sites on pid 4321 (com.example.app): an earlier leak scan"), "{e}");
        assert!(e.contains("deadlocked") && e.contains("relaunch the app") && e.contains("new pid"), "{e}");
        let native = Target { pid: 612, process: "system_server".into(), package: None };
        assert!(refused("mem_leaks", &native).contains("restart the process"));
    }
}
