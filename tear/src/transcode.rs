//! `transcode`: the recording transcode queue (`crates/sim-api-record/src/transcode.rs`): two processes'
//! workers (`Kicker`, `drain_jobs`, the host lock) over one `recordings/` directory, with the
//! encode replaced by a counting job (the seam is `sim_api`'s `tear` feature).
//!
//! Actions: `Finish` (a take ends and its process kicks a worker), `Own` and `Disown` (a take
//! still being written by a live process, its live lock held from its start, then ended: it kicks
//! a worker), `Stall` (the next job
//! of a process blocks, holding the host lock: a long encode), `Arm` (when process A's worker has
//! scanned the last time with the lock held, a take arrives and another process takes the lock
//! the instant A lets go: `settled`, then the retake), `Release` (stalls and the squatter let go;
//! the squatter's process scans), `Shutdown` (the stop flag, then the wait the server's shutdown
//! does, then both processes' startup scans) and `Settle` (everything let go, wait for both
//! workers).
//!
//! Invariants: `drained-once`: after `Settle`, every finished take no live process owns was
//! transcoded exactly once; `no-job-under-owner`: no job starts on a take a live process owns;
//! `shutdown-prompt`: process A's worker is idle within the shutdown's wait of the stop flag.
//!
//! `--plant-bug` (`drop-late-take`)
//! makes the job of a take that arrived at `settled` do nothing, so that take stays queued: it
//! fails `drained-once`.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_api::tear_transcode as tq;
use sim_core::platform::Platform;
use sim_recording::recording::queue::TranscodeLock;
use sim_recording::recording::{Clock, Device, Origin, OriginKind, RecordingStore, State, Transcode, Video, VideoState};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "drop-late-take";
const TAKES: u8 = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Finish { take: u8, proc: u8 },
    Own { take: u8 },
    Disown { take: u8 },
    Stall { proc: u8 },
    Arm,
    Release,
    Shutdown,
    Settle,
}

/// What the jobs of both processes share.
#[derive(Default)]
struct Shared {
    /// Jobs run, by take id.
    jobs: Mutex<BTreeMap<String, usize>>,
    /// Takes a job started on while a live process owned them.
    under_owner: Mutex<Vec<String>>,
    /// Which process's next job blocks, and whether it is blocked now.
    stall: Mutex<[bool; 2]>,
    blocked: Mutex<[bool; 2]>,
    gate: Condvar,
    /// Takes that arrived at `settled` (the planted bug leaves them).
    late: Mutex<Vec<String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Another process that took the host lock the instant A let go.
struct Squatter {
    cancel: Arc<AtomicBool>,
    held: Arc<Mutex<Option<TranscodeLock>>>,
    thread: std::thread::JoinHandle<()>,
}

pub struct Queues {
    root: PathBuf,
    store: RecordingStore,
    queue: [tq::Queue; 2],
    shared: Arc<Shared>,
    /// Take ids by number, and the ones a live process owns.
    takes: Vec<Option<(String, String)>>,
    owners: BTreeMap<u8, File>,
    armed: Arc<AtomicBool>,
    squatter: Arc<Mutex<Option<Squatter>>>,
    planted: bool,
}

impl Queues {
    fn make_take(store: &RecordingStore, n: usize) -> Result<(String, String), Failure> {
        Queues::make_take_held(store, n, None).map(|(take, _)| take)
    }

    /// A take, made pending (complete, with segments) last. With `root`, its live lock is taken
    /// before that, as a recorder holds it from the start: no scan ever sees it pending and unowned.
    fn make_take_held(
        store: &RecordingStore,
        n: usize,
        root: Option<&std::path::Path>,
    ) -> Result<((String, String), Option<File>), Failure> {
        let device = Device { id: format!("dev{n}"), name: format!("dev{n}"), platform: Some(Platform::Android), ..Device::default() };
        let rec = store
            .create(device, Origin { kind: OriginKind::Manual, reason: None, ..Default::default() }, Clock::start("CLOCK_MONOTONIC", 1, 1))
            .map_err(|e| Failure::assert("open", e.to_string()))?;
        let (device, id) = (rec.manifest.device.id.clone(), rec.manifest.id.clone());
        let held = match root {
            Some(root) => Some(tq::hold_live(root, &device, &id).map_err(|e| Failure::assert("open", e.to_string()))?),
            None => None,
        };
        store
            .update(&device, &id, |m| {
                m.state = State::Complete;
                m.video = Some(Video {
                    state: VideoState::Segments,
                    codec: "h264".into(),
                    transcode: Some(Transcode { preset: "size".into(), ..Transcode::default() }),
                    ..Video::default()
                });
            })
            .map_err(|e| Failure::assert("open", e.to_string()))?;
        Ok(((device, id), held))
    }

    fn job(&self, proc: usize) -> tq::Job {
        let (shared, root, planted) = (self.shared.clone(), self.root.clone(), self.planted);
        Arc::new(move |device, id, _audio| {
            if tq::has_live_owner(&root, device, id) {
                lock(&shared.under_owner).push(id.to_owned());
            }
            {
                let mut stall = lock(&shared.stall);
                if std::mem::take(&mut stall[proc]) {
                    lock(&shared.blocked)[proc] = true;
                    // A long encode: holds the host lock until released.
                    let end = Instant::now() + Duration::from_secs(30);
                    while lock(&shared.blocked)[proc] && Instant::now() < end {
                        stall = shared.gate.wait_timeout(stall, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                }
            }
            if planted && lock(&shared.late).iter().any(|l| l == id) {
                return Ok(());
            }
            *lock(&shared.jobs).entry(id.to_owned()).or_default() += 1;
            let store = RecordingStore::new(root.clone());
            store
                .update(device, id, |m| {
                    if let Some(v) = m.video.as_mut() {
                        v.state = VideoState::Webm;
                    }
                })
                .map_err(|e| e.to_string())
        })
    }

    /// Process `proc`'s kick: its worker scans, as a take's end starts it.
    fn kick(&self, proc: usize) {
        let settled: Arc<dyn Fn() + Send + Sync> = if proc == 0 { self.settled() } else { Arc::new(|| {}) };
        self.queue[proc].kick(self.root.clone(), self.job(proc), settled);
    }

    /// A's `settled`: when armed, a take arrives (its process's worker finds the lock taken and
    /// goes away) and another process polls for the lock to take it the moment A lets go.
    fn settled(&self) -> Arc<dyn Fn() + Send + Sync> {
        let (armed, store, shared, root, squatter) =
            (self.armed.clone(), self.store.clone(), self.shared.clone(), self.root.clone(), self.squatter.clone());
        Arc::new(move || {
            if !armed.swap(false, Ordering::SeqCst) {
                return;
            }
            if let Ok((_, id)) = Queues::make_take(&store, 9) {
                lock(&shared.late).push(id);
            }
            let cancel = Arc::new(AtomicBool::new(false));
            let held = Arc::new(Mutex::new(None));
            let (c, h, r) = (cancel.clone(), held.clone(), root.clone());
            let thread = std::thread::spawn(move || {
                while !c.load(Ordering::SeqCst) {
                    if let Ok(Some(l)) = tq::host_lock(&r) {
                        *lock(&h) = Some(l);
                        return;
                    }
                    std::hint::spin_loop();
                }
            });
            *lock(&squatter) = Some(Squatter { cancel, held, thread });
        })
    }

    /// The squatter lets go and its process scans; the stalls end.
    fn release(&self) {
        *lock(&self.shared.blocked) = [false, false];
        *lock(&self.shared.stall) = [false, false];
        self.shared.gate.notify_all();
        if let Some(s) = lock(&self.squatter).take() {
            s.cancel.store(true, Ordering::SeqCst);
            let _ = s.thread.join();
            let had = lock(&s.held).take().is_some();
            if had {
                self.kick(1);
            }
        }
    }

    /// Lets go of everything, again and again (a worker's last scan may still make a squatter),
    /// until both workers are idle or `timeout` passes.
    fn settle(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            self.release();
            if self.queue.iter().all(|q| q.wait_idle(Duration::from_millis(50))) {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
        }
    }
}

pub struct QueueHost;

impl Host for QueueHost {
    type App = Queues;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Queues, Failure> {
        static TRIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TRIAL.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(&ctx.data_dir).join(format!("transcode-{}-{n}", std::process::id())).join("recordings");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).map_err(|e| Failure::assert("open", e.to_string()))?;
        tq::set_stop(false);
        Ok(Queues {
            store: RecordingStore::new(root.clone()),
            root,
            queue: [tq::Queue::default(), tq::Queue::default()],
            shared: Arc::default(),
            takes: vec![None; usize::from(TAKES)],
            owners: BTreeMap::new(),
            armed: Arc::default(),
            squatter: Arc::default(),
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, q: &mut Queues, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let mut reply = json!({});
        match action {
            Act::Finish { take, proc } => {
                let n = usize::from(take);
                if q.takes[n].is_none() {
                    q.takes[n] = Some(Queues::make_take(&q.store, n)?);
                }
                q.kick(usize::from(proc));
            }
            Act::Own { take } => {
                // A take a live process is still writing: it holds the take's live lock from its
                // start, before the take is pending (taking it on a finished take would race a
                // worker that already chose it, which no recorder does).
                let n = usize::from(take);
                if q.takes[n].is_none() {
                    let (made, file) = Queues::make_take_held(&q.store, n, Some(&q.root))?;
                    q.takes[n] = Some(made);
                    if let Some(file) = file {
                        q.owners.insert(take, file);
                    }
                }
            }
            Act::Disown { take } => {
                if let Some(file) = q.owners.remove(&take) {
                    let _ = file.unlock();
                    drop(file);
                    q.kick(0);
                }
            }
            Act::Stall { proc } => lock(&q.shared.stall)[usize::from(proc)] = true,
            Act::Arm => q.armed.store(true, Ordering::SeqCst),
            Act::Release => q.release(),
            Act::Shutdown => {
                // A worker mid-job ends with its job, not with the flag.
                let stalled = lock(&q.shared.blocked)[0];
                tq::set_stop(true);
                let start = Instant::now();
                // A's worker only: a job in the other process isn't the one being asked to stop.
                let idle = q.queue[0].wait_idle(tq::SHUTDOWN_WAIT) || stalled;
                reply = json!({ "idle": idle, "waited_ms": start.elapsed().as_millis() as u64 });
                tq::set_stop(false);
                // The next start's startup scan: a take whose kick the stop flag swallowed (its
                // worker hadn't scanned yet) is found then.
                q.kick(0);
                q.kick(1);
                q.settle(Duration::from_secs(20));
            }
            Act::Settle => {
                let idle = q.settle(Duration::from_secs(30));
                let jobs = lock(&q.shared.jobs).clone();
                let late = lock(&q.shared.late).clone();
                let mut missing = Vec::new();
                for (n, take) in q.takes.iter().enumerate() {
                    let Some((_, id)) = take else { continue };
                    if !q.owners.contains_key(&(n as u8)) && jobs.get(id).copied().unwrap_or(0) != 1 {
                        missing.push(format!("take {n}: {} job(s)", jobs.get(id).copied().unwrap_or(0)));
                    }
                }
                for id in &late {
                    if jobs.get(id).copied().unwrap_or(0) != 1 {
                        missing.push(format!("late take: {} job(s)", jobs.get(id).copied().unwrap_or(0)));
                    }
                }
                reply = json!({ "idle": idle, "missing": missing });
            }
        }
        reply["under_owner"] = json!(*lock(&q.shared.under_owner));
        Ok(reply)
    }
}

pub struct TranscodeTest;

impl Test for TranscodeTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "transcode".into(),
            description: Some("the recording transcode queue: two processes' workers, the host lock and a shutdown".into()),
            max_steps: Some(10),
            bug: Some(BUG.into()),
            hosts: vec!["queues".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("queues", QueueHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for take in 0..TAKES {
            for proc in 0..2 {
                c.push(Choice::exact(Act::Finish { take, proc }).weight(2));
            }
            c.push(Choice::exact(Act::Own { take }));
            c.push(Choice::exact(Act::Disown { take }));
        }
        for proc in 0..2 {
            c.push(Choice::exact(Act::Stall { proc }));
        }
        c.push(Choice::exact(Act::Arm).weight(2));
        c.push(Choice::exact(Act::Release));
        c.push(Choice::exact(Act::Shutdown));
        c.push(Choice::exact(Act::Settle).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("queues", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        if let Some(under) = reply["under_owner"].as_array().filter(|u| !u.is_empty()) {
            return Err(Failure::assert("no-job-under-owner", format!("a job started on {under:?} while a live process owned it")));
        }
        if let Some(missing) = reply["missing"].as_array().filter(|m| !m.is_empty()) {
            return Err(Failure::assert("drained-once", format!("after both workers were idle: {missing:?}")));
        }
        if reply["idle"] == json!(false) && matches!(sent.decode::<Act>(), Ok(Act::Settle)) {
            return Err(Failure::assert("drained-once", "a worker was still running 30 s after everything was let go"));
        }
        if reply["idle"] == json!(false) {
            let msg = format!("the worker still ran {} ms after the stop flag (the shutdown waits 5 s)", reply["waited_ms"]);
            return Err(Failure::assert("shutdown-prompt", msg));
        }
        Ok(())
    }
}
