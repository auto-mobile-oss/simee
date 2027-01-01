//! Long jobs on a device (booting, shutting down, folding, CarPlay), kept per device (#558): each
//! device has at most one, keyed by its UDID or AVD name, runs on a thread of its own and reports
//! on its own. The stage and the toolbar's indicator show the selected device's job only, the
//! list row's mark shows each device's, and work for the whole window (a refresh) has its own
//! indicator in the sidebar. Two boots at once each finish, and fail, by themselves.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A job's work: what it returns is the device's status line when it fails.
pub type Work = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// Makes the work that boots a device, with the `lower_memory` to boot it with ([`crate::lower_memory`]): the live window's starts the simulator service or the
/// emulator; tests and headless scenes give their own.
pub type Booter = Arc<dyn Fn(&sim_core::device::DeviceInfo, &str) -> Option<Work> + Send + Sync>;

/// The label a boot runs under (and what the stage waits on).
pub const BOOTING: &str = "Booting…";

/// The label a shutdown runs under: its device shows as stopping meanwhile (#1462).
pub const SHUTTING_DOWN: &str = "Shutting down…";

/// The label a restart's shutdown runs under (its boot follows as [`BOOTING`]).
pub const RESTARTING: &str = "Restarting…";

/// The key of the jobs that are Host App's and no device's: getting its components and running an
/// app ([`crate::host_app`]). One at a time, as a device's are.
pub const HOST_APP: &str = "host-app";

/// Whether a job labeled `label` stops its device.
pub fn stops(label: &str) -> bool {
    label == SHUTTING_DOWN || label == RESTARTING
}

/// One device's job: what it is, and what its thread leaves when it's done.
struct Job {
    label: &'static str,
    started: Instant,
    done: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
}

/// A job that finished: the device, what it was, and how it went.
#[derive(Debug)]
pub struct Finished {
    pub udid: String,
    pub label: &'static str,
    /// How long it ran: the tray notifies for the long ones (`tray`).
    pub elapsed: Duration,
    pub result: Result<(), String>,
}

/// Every device's job in flight.
#[derive(Default)]
pub struct Jobs {
    running: BTreeMap<String, Job>,
}

impl Jobs {
    /// Runs `work` for `udid` on a thread, under `label` ("Booting…"); `waker` wakes the window
    /// when it's done. Refused (`Err` with the running job's label) while that device has a job:
    /// a second one would race the first.
    pub fn start(&mut self, udid: &str, label: &'static str, work: Work, waker: Option<rune::Waker>) -> Result<(), &'static str> {
        if let Some(job) = self.running.get(udid) {
            return Err(job.label);
        }
        let (done, error) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
        let (d, e) = (done.clone(), error.clone());
        let spawned = std::thread::Builder::new().name(format!("simee-job-{udid}")).spawn(move || {
            // A job that panics still finishes, as a failure: its device would otherwise keep the
            // job (and refuse every later one) until the window quits.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|panic| Err(panicked(&*panic)));
            if let Err(msg) = result
                && let Ok(mut slot) = e.lock()
            {
                *slot = Some(msg);
            }
            d.store(true, Ordering::Release);
            if let Some(w) = waker {
                w();
            }
        });
        if let Err(err) = spawned {
            // No thread: the job ends at once, saying why.
            if let Ok(mut slot) = error.lock() {
                *slot = Some(format!("no thread for {label}: {err}"));
            }
            done.store(true, Ordering::Release);
        }
        self.running.insert(udid.to_owned(), Job { label, started: Instant::now(), done, error });
        Ok(())
    }

    /// The job `udid` has running ("Booting…"), if any.
    pub fn label(&self, udid: &str) -> Option<&'static str> {
        self.running.get(udid).map(|j| j.label)
    }

    /// Whether `udid` is booting from here.
    pub fn booting(&self, udid: &str) -> bool {
        self.label(udid) == Some(BOOTING)
    }

    /// Whether any device has a job running.
    pub fn any(&self) -> bool {
        !self.running.is_empty()
    }

    /// The devices other than `except` with a job, and those jobs' labels, in UDID order.
    pub fn others<'a>(&'a self, except: Option<&'a str>) -> impl Iterator<Item = (&'a str, &'static str)> + 'a {
        self.running.iter().filter(move |(u, _)| Some(u.as_str()) != except).map(|(u, j)| (u.as_str(), j.label))
    }

    /// Takes the jobs that are done, each with its own result.
    pub fn finished(&mut self) -> Vec<Finished> {
        let done: Vec<String> = self.running.iter().filter(|(_, j)| j.done.load(Ordering::Acquire)).map(|(u, _)| u.clone()).collect();
        done.into_iter()
            .filter_map(|udid| {
                let job = self.running.remove(&udid)?;
                let error = job.error.lock().ok().and_then(|mut e| e.take());
                Some(Finished { udid, label: job.label, elapsed: job.started.elapsed(), result: error.map_or(Ok(()), Err) })
            })
            .collect()
    }
}

/// A panicked job's failure, with the panic's message when it has one.
fn panicked(panic: &(dyn std::any::Any + Send)) -> String {
    let msg = panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    msg.map_or_else(|| "the job panicked".to_owned(), |m| format!("the job panicked: {m}"))
}

/// What the sidebar's window-wide indicator says about the devices other than the one shown:
/// "1 device booting", "2 devices busy"; `None` when no other device has a job. Host App's own
/// job has its own line ([`crate::host_app::strip`]).
pub fn others_summary(jobs: &Jobs, selected: Option<&str>) -> Option<String> {
    let labels: Vec<&str> = jobs.others(selected).filter(|(u, _)| *u != HOST_APP).map(|(_, l)| l).collect();
    let n = labels.len();
    let devices = if n == 1 { "device" } else { "devices" };
    match n {
        0 => None,
        _ if labels.iter().all(|l| *l == BOOTING) => Some(format!("{n} {devices} booting")),
        _ => Some(format!("{n} {devices} busy")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// Work that waits for `gate` and then returns `result`.
    fn gated(result: Result<(), String>) -> (mpsc::Sender<()>, Work) {
        let (tx, rx) = mpsc::channel::<()>();
        (
            tx,
            Box::new(move || {
                rx.recv().ok();
                result
            }),
        )
    }

    /// What a test compares of a finished job: its device, label and result.
    fn brief(done: Vec<Finished>) -> Vec<(String, &'static str, Result<(), String>)> {
        done.into_iter().map(|f| (f.udid, f.label, f.result)).collect()
    }

    fn wait_finished(jobs: &mut Jobs) -> Vec<Finished> {
        let start = Instant::now();
        loop {
            let f = jobs.finished();
            if !f.is_empty() {
                return f;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "a job finished");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Two boots at once: each finishes, and reports, on its own; the other keeps running.
    #[test]
    fn two_devices_boot_at_once_and_each_reports_on_its_own() {
        let mut jobs = Jobs::default();
        let (a, work_a) = gated(Err("A: no display".into()));
        let (b, work_b) = gated(Ok(()));
        jobs.start("A", BOOTING, work_a, None).expect("A starts");
        jobs.start("B", BOOTING, work_b, None).expect("B starts beside it");
        assert!(jobs.booting("A") && jobs.booting("B"));
        assert_eq!(others_summary(&jobs, Some("A")).as_deref(), Some("1 device booting"));
        assert_eq!(others_summary(&jobs, None).as_deref(), Some("2 devices booting"));
        a.send(()).expect("release A");
        assert_eq!(brief(wait_finished(&mut jobs)), [("A".into(), BOOTING, Err("A: no display".into()))]);
        assert!(!jobs.booting("A"), "A's job is gone");
        assert!(jobs.booting("B"), "B still boots");
        b.send(()).expect("release B");
        assert_eq!(brief(wait_finished(&mut jobs)), [("B".into(), BOOTING, Ok(()))]);
        assert!(!jobs.any());
    }

    /// A job that panics finishes as a failure and frees its device for the next.
    #[test]
    fn a_panicking_job_finishes_as_a_failure() {
        let mut jobs = Jobs::default();
        jobs.start("A", BOOTING, Box::new(|| panic!("no such runtime")), None).expect("starts");
        assert_eq!(brief(wait_finished(&mut jobs)), [("A".into(), BOOTING, Err("the job panicked: no such runtime".into()))]);
        assert!(!jobs.any());
        assert!(jobs.start("A", BOOTING, Box::new(|| Ok(())), None).is_ok(), "the device takes a job again");
    }

    /// One job per device: a second on the same device is refused while the first runs, and
    /// another device's isn't.
    #[test]
    fn a_device_runs_one_job_at_a_time() {
        let mut jobs = Jobs::default();
        let (gate, work) = gated(Ok(()));
        jobs.start("A", "Attaching CarPlay…", work, None).expect("starts");
        assert_eq!(jobs.start("A", "Folding…", Box::new(|| Ok(())), None), Err("Attaching CarPlay…"));
        assert!(jobs.start("B", "Folding…", Box::new(|| Ok(())), None).is_ok());
        assert_eq!(others_summary(&jobs, Some("B")).as_deref(), Some("1 device busy"));
        gate.send(()).expect("release");
        let start = Instant::now();
        while jobs.any() {
            jobs.finished();
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
