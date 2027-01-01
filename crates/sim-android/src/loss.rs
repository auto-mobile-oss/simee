//! An emulator simee booted that went away without simee stopping it (#2469): each such loss
//! becomes one incident in `<state dir>/incidents` ([`sim_core::broker::incident_store`]), with
//! how the emulator exited, the end of its log and the last frame kept of its screen.
//!
//! A boot that finished leaves `<avd>/simee/run.json` (the emulator's PID, the AVD and when it had
//! booted), and [`Device::shutdown`](crate::Device::shutdown) removes it before it asks the
//! emulator to quit. One found without its emulator is therefore a loss. The process that booted
//! the emulator waits for it and sees the exit status; when that process is gone (the CLI's is,
//! once the boot is done), the next listing, [`Android::sweep_lost`] or boot of the AVD finds the
//! file. Whoever removes the file reports the loss, so it is reported once. An emulator started by
//! hand or by another tool leaves no file and is not followed.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::broker::incident::{Detection, Open, ProcessExit, RecoveryPolicy};
use sim_core::broker::incident_store::{self, IncidentDir};
use sim_core::device_lease_store::now_ms;

use crate::{Android, Device};

const RUN: &str = "run.json";

/// How much of the emulator's log an incident keeps.
const TAIL_BYTES: u64 = 8 << 10;
const TAIL_LINES: usize = 64;

/// One booted run of an AVD's emulator, as its file says.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    pid: i32,
    booted_at_ms: u64,
}

/// Where the runs of one AVD are written and its losses are kept.
#[derive(Clone, Debug)]
pub(crate) struct Watch {
    avd: String,
    state_dir: PathBuf,
    /// `None` when the host has no state directory.
    incidents: Option<IncidentDir>,
}

impl Watch {
    /// Says the emulator with `pid` has booted.
    pub(crate) fn booted(&self, pid: u32) {
        let run = json!({"pid": pid, "avd": self.avd, "booted_at_ms": now_ms()});
        // Best effort: a run that can't be written is one whose loss isn't reported.
        let _ = emu_avd::private::private_file(&self.state_dir.join(RUN)).and_then(|mut f| f.write_all(run.to_string().as_bytes()));
    }

    /// The booted run. A file a cloned AVD brought along names another AVD and is no run of this one.
    fn run(&self) -> Option<Run> {
        let v: Value = serde_json::from_slice(&std::fs::read(self.state_dir.join(RUN)).ok()?).ok()?;
        (v["avd"] == self.avd.as_str()).then_some(())?;
        Some(Run { pid: v["pid"].as_i64()?.try_into().ok()?, booted_at_ms: v["booted_at_ms"].as_u64()? })
    }

    /// The emulator this process started and waited for has exited.
    pub(crate) fn exited(&self, pid: u32, status: Option<ExitStatus>) {
        if self.run().is_some_and(|r| u32::try_from(r.pid) == Ok(pid)) {
            self.report(Detection::WatchedProcessExit, status.map(process_exit));
        }
    }

    /// No emulator runs this AVD: a run whose process is gone too was lost.
    fn sweep(&self) {
        if self.run().is_some_and(|r| !emu_avd::pid_alive(r.pid)) {
            self.report(Detection::DiscoveryMiss, None);
        }
    }

    /// Reports the run an AVD about to boot still has, before its log is written over. Its PID may
    /// be another process's by now, so it isn't asked for.
    pub(crate) fn left_behind(&self) {
        if self.run().is_some() {
            self.report(Detection::DiscoveryMiss, None);
        }
    }

    fn report(&self, detection: Detection, process_exit: Option<ProcessExit>) {
        let (Some(incidents), Some(run)) = (&self.incidents, self.run()) else { return };
        // One remover succeeds, and reports.
        if std::fs::remove_file(self.state_dir.join(RUN)).is_err() {
            return;
        }
        let open = Open {
            device: self.avd.clone(),
            avd_name: Some(self.avd.clone()),
            detection,
            process_exit,
            output_tail: log_tail(&self.state_dir.join("emu.log")),
            output_unavailable: None,
            last_adb_state: None,
            last_frame: None,
            session: None,
            policy: RecoveryPolicy { on_loss: false, max_attempts: 0 },
            runtime: None,
        };
        let frame = sim_core::thumbnail::android_path(&self.state_dir);
        let frame = taken_since(&frame, run.booted_at_ms).then_some(frame);
        if let Err(e) = incidents.open(open, frame.as_deref(), now_ms()) {
            eprintln!("{} was lost, and its incident can't be written: {e}", self.avd);
        }
    }
}

/// An intentional stop: the run ends here, and its emulator's exit is no loss.
pub(crate) fn stopping(state_dir: &Path) {
    let _ = std::fs::remove_file(state_dir.join(RUN));
}

impl Android {
    /// Where the losses of `avd`, whose simee directory is `state_dir`, are kept.
    pub(crate) fn watch(&self, avd: &str, state_dir: PathBuf) -> Watch {
        Watch { avd: avd.to_owned(), state_dir, incidents: self.incidents() }
    }

    /// The incidents this host keeps: [`Android::incident_dir`], else the ones in simee's state
    /// directory.
    pub fn incidents(&self) -> Option<IncidentDir> {
        // This crate's own tests boot fakes, whose losses are not the user's.
        let default = || if cfg!(test) { None } else { sim_core::state_dir::state_dir() };
        self.incident_dir.clone().or_else(|| default().map(|d| d.join(incident_store::DIR))).map(IncidentDir::new)
    }

    /// Reports each of `devices` (as listed just now) whose emulator is gone although simee booted
    /// it and didn't stop it. One failed open for a device that isn't running.
    pub fn sweep_lost<'a>(&self, devices: impl IntoIterator<Item = &'a Device>) {
        for d in devices.into_iter().filter(|d| d.running.is_none()) {
            if let Some(dir) = d.state_dir() {
                self.watch(&d.info.udid, dir).sweep();
            }
        }
    }
}

fn process_exit(status: ExitStatus) -> ProcessExit {
    // `signal: 9 (SIGKILL)` on unix, `exit status: 1` where it wasn't signaled.
    let text = status.to_string();
    let signal = text.split(['(', ')']).find(|w| w.starts_with("SIG")).map(str::to_owned);
    ProcessExit { code: status.code(), signal }
}

/// The end of the emulator's log, with what looks like a secret masked.
fn log_tail(log: &Path) -> Option<String> {
    let mut f = std::fs::File::open(log).ok()?;
    let start = f.metadata().ok()?.len().saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    f.take(TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // A cut first line is dropped.
    let lines: Vec<&str> = text.lines().skip(usize::from(start > 0)).collect();
    Some(sim_core::redact::scrub_string(&lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")))
}

/// Whether the frame at `path` was kept during the run that booted at `booted_at_ms`; one from an
/// earlier run doesn't show this loss.
fn taken_since(path: &Path, booted_at_ms: u64) -> bool {
    let taken = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    taken.is_some_and(|t| t >= UNIX_EPOCH + Duration::from_millis(booted_at_ms))
}

#[cfg(test)]
mod tests {
    use sim_core::scratch::Scratch;

    use super::*;

    fn watch(root: &Scratch, avd: &str) -> Watch {
        let state_dir = root.join(format!("{avd}.avd/simee"));
        std::fs::create_dir_all(&state_dir).expect("state dir");
        Watch { avd: avd.into(), state_dir, incidents: Some(IncidentDir::new(root.join("incidents"))) }
    }

    fn incidents(w: &Watch) -> Vec<sim_core::broker::incident::DeviceIncident> {
        w.incidents.as_ref().expect("dir").list(None, None).expect("list")
    }

    #[test]
    fn a_run_whose_process_is_gone_is_reported_once_with_its_log_and_frame() {
        let root = Scratch::new("loss");
        let w = watch(&root, "phone");
        std::fs::write(w.state_dir.join("emu.log"), "emu: boot completed\ntoken=abc123\nemu: out of memory\n").expect("log");
        // No process has this PID: it is above every host's limit.
        w.booted(i32::MAX as u32);
        let frame = sim_core::thumbnail::android_path(&w.state_dir);
        std::fs::write(&frame, b"png").expect("frame");
        // Linux stamps files with a clock some milliseconds behind the one `booted` read.
        let later = std::time::SystemTime::now() + Duration::from_secs(1);
        std::fs::File::options().write(true).open(&frame).and_then(|f| f.set_modified(later)).expect("time");
        w.sweep();
        w.sweep();
        let all = incidents(&w);
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!((all[0].device.as_str(), all[0].detection), ("phone", Detection::DiscoveryMiss));
        let tail = all[0].output_tail.as_deref().expect("tail");
        assert!(tail.ends_with("emu: out of memory") && !tail.contains("abc123"), "{tail}");
        assert_eq!(std::fs::read(all[0].last_frame.as_deref().expect("frame")).expect("copy"), b"png");
    }

    #[test]
    fn a_stop_a_live_process_and_a_clones_file_are_no_loss() {
        let root = Scratch::new("loss");
        let w = watch(&root, "phone");
        w.booted(std::process::id());
        w.sweep();
        assert!(w.run().is_some(), "its process runs");
        let clone = watch(&root, "clone");
        std::fs::copy(w.state_dir.join(RUN), clone.state_dir.join(RUN)).expect("copy");
        clone.left_behind();
        stopping(&w.state_dir);
        w.exited(std::process::id(), None);
        w.left_behind();
        assert!(incidents(&w).is_empty());
    }

    #[test]
    fn a_frame_from_an_earlier_run_is_not_the_last_one() {
        let root = Scratch::new("loss");
        let frame = root.join("thumbnail.png");
        assert!(!taken_since(&frame, 0), "none kept");
        std::fs::write(&frame, b"png").expect("frame");
        assert!(taken_since(&frame, now_ms() - 60_000));
        assert!(!taken_since(&frame, now_ms() + 60_000));
    }

    #[test]
    fn a_long_log_keeps_its_last_whole_lines() {
        let root = Scratch::new("loss");
        let log = root.join("emu.log");
        let text: String = (0..5000).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&log, text).expect("log");
        let tail = log_tail(&log).expect("tail");
        assert_eq!((tail.lines().next(), tail.lines().last()), (Some("line 4936"), Some("line 4999")));
        assert_eq!(log_tail(&root.join("none")), None);
    }

    #[test]
    #[cfg(unix)]
    fn an_exit_says_its_code_or_its_signal() {
        use std::os::unix::process::ExitStatusExt as _;
        assert_eq!(process_exit(ExitStatus::from_raw(3 << 8)), ProcessExit { code: Some(3), signal: None });
        assert_eq!(process_exit(ExitStatus::from_raw(9)), ProcessExit { code: None, signal: Some("SIGKILL".into()) });
    }
}
