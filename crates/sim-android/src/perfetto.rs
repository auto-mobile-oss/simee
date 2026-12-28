//! On-demand system traces with the device's own `perfetto` (#668): a detached recorder with a text
//! config, ended by the pid it printed, and its file brought to the host. The config's
//! `duration_ms` ends the recorder whatever happens to the caller; `sim_trace::capture` writes it.
//!
//! Every kill first checks that the pid still runs with this trace's own file name on its command
//! line, so a pid the device reused is never signaled. A start whose answer was lost (a timeout, a
//! dropped connection) has no pid to end: [`Adb::perfetto_discard`] looks through the running
//! `perfetto`s for that file name instead.

use std::path::Path;
use std::time::Duration;

use crate::apps::{Adb, failure, shell_quote};

/// The one directory `perfetto` may write to on a `user` image (Android 12's SELinux policy).
const DIR: &str = "/data/misc/perfetto-traces";
/// How long a recorder may take to start, and to end and write its file (the scripts' own waits are
/// 10 s each).
const START: Duration = Duration::from_secs(15);
const END: Duration = Duration::from_secs(45);
/// A 256 MB trace over a slow adb.
const PULL: Duration = Duration::from_secs(120);

/// A recorder that was started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub pid: u32,
    /// `perfetto --version`'s first line.
    pub version: Option<String>,
}

fn file(id: &str) -> String {
    format!("{DIR}/simee-{id}.perfetto-trace")
}

/// Ends the recorders among `pids` (words of a shell line) that write `file`: SIGTERM, so
/// `perfetto` writes what it has, then SIGKILL after 10 s.
fn end_script(pids: &str, file: &str) -> String {
    format!(
        "f={}; mine() {{ {{ tr '\\0' ' ' < /proc/$1/cmdline; }} 2>/dev/null | grep -qF \"$f\"; }}; \
         for p in {pids}; do if mine $p; then kill -TERM $p; i=0; \
         while mine $p && [ $i -lt 40 ]; do sleep 0.25; i=$((i+1)); done; \
         if mine $p; then kill -KILL $p; fi; fi; done",
        shell_quote(file)
    )
}

/// The pid `perfetto --background` prints: the last line that is only a number.
fn background_pid(said: &str) -> Option<u32> {
    said.lines().rev().find_map(|l| l.trim().parse().ok()).filter(|pid| *pid > 1)
}

impl Adb {
    /// Starts a detached recorder with `config`; `id` (letters, digits and `-`) names its file. A
    /// failed start leaves nothing behind.
    pub fn perfetto_start(&self, id: &str, config: &str) -> Result<Recording, String> {
        let command =
            format!("perfetto --version; echo {} | perfetto --background --txt -c - -o {}", shell_quote(config), shell_quote(&file(id)));
        let started = self.shell_output(&command, START).and_then(|(ok, said)| {
            let version = said.lines().map(str::trim).find(|l| l.starts_with("Perfetto ")).map(str::to_owned);
            match background_pid(&said) {
                Some(pid) if ok => Ok(Recording { pid, version }),
                _ => Err(failure("perfetto --background", &said)),
            }
        });
        if started.is_err() {
            let _ = self.perfetto_discard(id, None);
        }
        started
    }

    /// Ends the recorder (or finds it ended at its own limit), waits for its file to be whole and
    /// moves it to `output`. The device's copy is removed whatever happens. The trace's bytes.
    pub fn perfetto_stop(&self, id: &str, recording: &Recording, output: &Path) -> Result<u64, String> {
        let remote = file(id);
        // The file can fill a second or two after the recorder exits (AutoMobile #14737): it is
        // whole when it has the same size twice.
        let script = format!(
            "{}; prev=; i=0; while [ $i -lt 40 ]; do n=$({{ wc -c < \"$f\"; }} 2>/dev/null); n=${{n:-0}}; \
             if [ $n -gt 0 ] && [ \"$n\" = \"$prev\" ]; then break; fi; prev=$n; sleep 0.25; i=$((i+1)); done; echo simee:size=$n",
            end_script(&recording.pid.to_string(), &remote)
        );
        let pulled = self.shell(&script, END).and_then(|said| {
            let size = said.lines().find_map(|l| l.trim().strip_prefix("simee:size=")).map_or("", str::trim);
            match size.parse::<u64>() {
                Ok(0) => Err("perfetto wrote no trace".to_owned()),
                Ok(_) => self.pull_file(&remote, output, PULL),
                Err(_) => Err(failure("ending perfetto", &said)),
            }
        });
        // Also ends a recorder the script above didn't get to, when adb failed under it.
        let removed = self.perfetto_discard(id, Some(recording.pid));
        pulled?;
        removed?;
        std::fs::metadata(output).map(|m| m.len()).map_err(|e| format!("{}: {e}", output.display()))
    }

    /// Ends the recorder `pid`, or with `None` whichever `perfetto` writes this trace's file, and
    /// removes the file.
    pub fn perfetto_discard(&self, id: &str, pid: Option<u32>) -> Result<(), String> {
        let pids = pid.map_or_else(|| "$(pidof perfetto)".to_owned(), |pid| pid.to_string());
        self.shell(&format!("{}; rm -f \"$f\"", end_script(&pids, &file(id))), END).map(drop)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::PerfettoGuest;

    const CONFIG: &str = "buffers { size_kb: 1024 }\nduration_ms: 20000\n";

    fn guest(tag: &str) -> (PerfettoGuest, Adb, sim_core::scratch::Scratch) {
        let root = sim_core::scratch::Scratch::short(&format!("sa-pft-{tag}"));
        let guest = PerfettoGuest::new(root.join("tools"), b"TRACE");
        let adb = Adb::bound(guest.adb(), "emulator-5554".into());
        (guest, adb, root)
    }

    #[test]
    fn a_trace_is_started_ended_pulled_and_removed() {
        let (guest, adb, _root) = guest("ok");
        let r = adb.perfetto_start("t-1", CONFIG).expect("start");
        assert_eq!(guest.running(), [r.pid.to_string()]);
        assert_eq!(r.version.as_deref(), Some("Perfetto v49.0"));
        assert_eq!(guest.config().trim_end(), CONFIG.trim_end());
        let out = guest.dir().join("out.perfetto-trace");
        assert_eq!(adb.perfetto_stop("t-1", &r, &out), Ok(5));
        assert_eq!(std::fs::read(&out).expect("pulled"), b"TRACE");
        assert!(guest.running().is_empty() && guest.files().is_empty(), "{:?}", guest.files());
    }

    /// A pid that now belongs to something else is left alone.
    #[test]
    fn only_this_traces_own_recorder_is_ended() {
        let (guest, adb, _root) = guest("other");
        let ours = adb.perfetto_start("t-1", CONFIG).expect("start");
        let other = adb.perfetto_start("t-2", CONFIG).expect("start");
        adb.perfetto_discard("t-1", Some(other.pid)).expect("discard");
        assert_eq!(guest.running().len(), 2, "t-2's recorder isn't t-1's to end");
        // With no pid (its answer was lost), the file name finds it.
        adb.perfetto_discard("t-1", None).expect("discard");
        assert_eq!(guest.running(), [other.pid.to_string()]);
        assert_ne!(ours.pid, other.pid);
        adb.perfetto_discard("t-2", Some(other.pid)).expect("discard");
        assert!(guest.running().is_empty() && guest.files().is_empty());
    }

    #[test]
    fn a_refused_start_says_why_and_leaves_nothing() {
        let (guest, adb, _root) = guest("refused");
        guest.refuse("trace config is invalid");
        let e = adb.perfetto_start("t-1", CONFIG).expect_err("refused");
        assert!(e.contains("trace config is invalid"), "{e}");
        assert!(guest.running().is_empty() && guest.files().is_empty());
    }

    #[test]
    fn the_background_pid_is_the_last_bare_number() {
        assert_eq!(background_pid("Perfetto v49.0\n[123.456] tracing 12\n4321\n"), Some(4321));
        assert_eq!(background_pid("Perfetto v49.0\nsh: perfetto: not found\n"), None);
    }
}
