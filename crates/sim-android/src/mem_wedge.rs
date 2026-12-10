//! The app processes whose leak scan timed out on API 34 and older (#2972). There a
//! `dumpsys meminfo --unreachable` that runs past the activity manager's 30 s leaves an app
//! launched with malloc_debug wedged: its next `am dumpheap -n` (`mem_alloc_sites`) hangs for
//! minutes and only a relaunch clears it. simee keeps one line per such process in the device's
//! state directory (`<avd>/simee/mem-wedged`), so a later call on that pid fails at once with the
//! fix instead of hanging, and forgets the line once the process runs under another pid.

use std::path::{Path, PathBuf};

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

/// How to get a fresh process of `t`: relaunch its app, or restart it when it is no app's.
fn relaunch(t: &Target) -> String {
    match &t.package {
        Some(package) => format!(
            "relaunch the app (`simee launch <device> {package} --malloc-stack-logging`, or force-stop and start it) and call again"
        ),
        None => "restart the process and call again".into(),
    }
}

/// `mem_leaks`' error when the scan of `t` timed out on an image that wedges (`said`: what timed
/// out, the activity manager's `Got IoException!` or simee's own deadline).
pub fn timed_out(t: &Target, said: &str) -> String {
    format!(
        "mem_leaks on pid {} ({}): the leak scan timed out ({}), and on API {LAST_WEDGING_API} a timed-out scan leaves the app \
         wedged: `mem_alloc_sites` and further scans of pid {} hang until it is restarted, so simee refuses them for this pid. \
         To scan again, {}; a smaller heap finishes within the activity manager's 30 s",
        t.pid,
        t.process,
        said.trim(),
        t.pid,
        relaunch(t)
    )
}

/// The error of `method` on `t`, which a timed-out scan left wedged.
pub fn refused(method: &str, t: &Target) -> String {
    format!(
        "{method} on pid {} ({}): an earlier leak scan (`mem_leaks`) of this pid timed out, which on API {LAST_WEDGING_API} leaves the \
         app wedged (an `am dumpheap -n` of it hangs for minutes); {}. simee forgets this once the app runs under a new pid",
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

    #[test]
    fn the_errors_name_the_wedge_and_the_relaunch() {
        let t = target(4321, "com.example.app");
        let e = timed_out(&t, "Got IoException!\n");
        assert!(e.starts_with("mem_leaks on pid 4321 (com.example.app): the leak scan timed out (Got IoException!)"), "{e}");
        assert!(e.contains("wedged") && e.contains("API 34") && e.contains("mem_alloc_sites"), "{e}");
        assert!(e.contains("relaunch the app (`simee launch <device> com.example.app --malloc-stack-logging`"), "{e}");
        let e = refused("mem_alloc_sites", &t);
        assert!(e.starts_with("mem_alloc_sites on pid 4321 (com.example.app): an earlier leak scan"), "{e}");
        assert!(e.contains("wedged") && e.contains("relaunch the app") && e.contains("new pid"), "{e}");
        let native = Target { pid: 612, process: "system_server".into(), package: None };
        assert!(refused("mem_leaks", &native).contains("restart the process"));
    }
}
