//! Apps that a killed simee left running (`prototype`'s on host ART, `host_app`'s for iOS). An app ends when its socket or its
//! launcher's parent does, but what an app is made of isn't trusted with that, and its folders stay. So each running app has a
//! record: its process and the simee it belongs to, both by PID and start time, and its folders. The next call of the same kind,
//! of any simee, ends those whose simee is gone.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sim_android::listing::Host;

/// A process, told from a later one with the same PID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Process {
    pid: u32,
    start: u64,
}

impl Process {
    fn now(host: &dyn Host, pid: u32) -> Option<Process> {
        Some(Process { pid, start: host.start(i32::try_from(pid).ok()?)? })
    }

    fn runs(self, host: &dyn Host) -> bool {
        Process::now(host, self.pid) == Some(self)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct App {
    app: Process,
    simee: Process,
    folders: Vec<PathBuf>,
}

/// The folder of the records of this kind; none where simee has no state directory, and then nothing is kept.
pub(crate) fn records(kind: &str) -> Option<PathBuf> {
    Some(crate::state_dir()?.join(kind).join("running"))
}

/// A running app's record, gone with this.
pub(crate) struct Record(PathBuf);

impl Drop for Record {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Records the app that runs as `pid` for this process.
pub(crate) fn record(records: &Path, host: &dyn Host, pid: u32, folders: &[&Path]) -> Option<Record> {
    let app = App {
        app: Process::now(host, pid)?,
        simee: Process::now(host, std::process::id())?,
        folders: folders.iter().map(|f| f.to_path_buf()).collect(),
    };
    std::fs::create_dir_all(records).ok()?;
    let path = records.join(format!("{pid}.json"));
    sim_core::perf::replace_file(&path, &serde_json::to_vec(&app).ok()?).ok()?;
    Some(Record(path))
}

/// Ends what is left of each simee that is gone, with `kill` for a process group, and forgets it.
pub(crate) fn end(records: &Path, host: &dyn Host, kill: &dyn Fn(u32)) {
    for entry in std::fs::read_dir(records).into_iter().flatten().flatten() {
        let Some(left) = std::fs::read(entry.path()).ok().and_then(|b| serde_json::from_slice::<App>(&b).ok()) else { continue };
        if left.simee.runs(host) {
            continue;
        }
        // Looked at just before: the PID may be another's by now, and then nothing is killed.
        if left.app.runs(host) {
            kill(left.app.pid);
        }
        for folder in left.folders.iter().filter(|f| crate::host_test::WorkDir::is_of(f, left.simee.pid)) {
            if let Err(e) = crate::work_dir::remove(folder) {
                eprintln!("simee: the folder of an earlier run is left behind: {}: {e}", folder.display());
            }
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

/// Ends the process group `pid` leads: an app is started as the head of its own.
pub(crate) fn kill_group(pid: u32) {
    if pid > 1 {
        crate::procgroup::kill_id(pid);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::cell::RefCell;
    use std::collections::HashMap;

    use sim_core::scratch::Scratch;

    use super::*;

    /// PIDs and when they started.
    struct Table(HashMap<i32, u64>);

    impl Host for Table {
        fn start(&self, pid: i32) -> Option<u64> {
            self.0.get(&pid).copied()
        }
        fn args(&self, _: i32) -> Option<String> {
            None
        }
        fn listening(&self, _: i32) -> Vec<u16> {
            Vec::new()
        }
        fn pids(&self) -> Vec<i32> {
            Vec::new()
        }
    }

    #[test]
    fn only_the_apps_of_a_simee_that_is_gone_are_ended_and_never_another_process() {
        let dir = Scratch::new("simee-left");
        let me = i32::try_from(std::process::id()).unwrap();
        let there = Table([(me, 10), (7001, 11), (7002, 12)].into());
        let folder = crate::host_test::WorkDir::new(&dir).unwrap();
        let other = dir.join("mine");
        std::fs::create_dir(&other).unwrap();
        let records = dir.join("records");
        let kept: Vec<_> = [7001, 7002].map(|pid| record(&records, &there, pid, &[&folder.0, &other]).unwrap()).into();
        let killed = RefCell::new(Vec::new());
        let kill = |pid| killed.borrow_mut().push(pid);
        end(&records, &there, &kill);
        assert!(killed.borrow().is_empty(), "their simee runs");
        // This PID is a later process's now, and so is one of the apps'.
        end(&records, &Table([(me, 99), (7001, 11), (7002, 98)].into()), &kill);
        assert_eq!(*killed.borrow(), [7001]);
        assert!(!folder.0.exists() && other.exists(), "of its folders only the ones simee makes are removed");
        assert_eq!(std::fs::read_dir(&records).unwrap().count(), 0);
        drop(kept);
        assert!(record(&records, &there, 7003, &[]).is_none(), "a process that has gone");
    }

    /// The host, on which this process is another than the one that recorded the app.
    #[cfg(unix)]
    struct Later;

    #[cfg(unix)]
    impl Host for Later {
        fn start(&self, pid: i32) -> Option<u64> {
            let at = sim_android::host::Native.start(pid)?;
            Some(if pid == i32::try_from(std::process::id()).unwrap() { at + 1 } else { at })
        }
        fn args(&self, _: i32) -> Option<String> {
            None
        }
        fn listening(&self, _: i32) -> Vec<u16> {
            Vec::new()
        }
        fn pids(&self) -> Vec<i32> {
            Vec::new()
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_does_not_end_by_itself_is_killed_with_its_group() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        let dir = Scratch::new("simee-left-real");
        let mut app = std::process::Command::new("sleep").arg("60").process_group(0).spawn().unwrap();
        let kept = record(&dir, &sim_android::host::Native, app.id(), &[]).unwrap();
        end(&dir, &sim_android::host::Native, &kill_group);
        assert!(app.try_wait().unwrap().is_none(), "its simee runs");
        end(&dir, &Later, &kill_group);
        assert_eq!(app.wait().unwrap().signal(), Some(9));
        drop(kept);
    }

    #[test]
    fn a_record_goes_with_its_app() {
        let dir = Scratch::new("simee-left-record");
        let there = Table([(i32::try_from(std::process::id()).unwrap(), 10), (7001, 11)].into());
        let one = record(&dir, &there, 7001, &[]).unwrap();
        assert!(dir.join("7001.json").is_file());
        drop(one);
        assert!(!dir.join("7001.json").exists());
    }
}
