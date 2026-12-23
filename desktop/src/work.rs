//! Background work for the window, so `poll` never waits on a device, a socket or an encoder:
//! [`Worker`] runs jobs in order on a thread that owns what they need (an Android device's
//! console), and [`Outbox`] carries their status lines back to `poll`, waking the window.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// What a header control's background work came to (#4634): which control, for which device, and
/// whether it worked. The window settles it with [`crate::controls::Settled`].
pub struct Done {
    pub what: &'static str,
    pub device: String,
    /// When the control was asked for ([`next_seq`]): a later ask outranks an earlier one.
    pub seq: u64,
    pub result: Result<(), String>,
}

/// One thing background work leaves for `poll`.
pub enum Posted {
    /// A status line.
    Line(String),
    /// A control's outcome: its failure replaces the line, its success clears its own older one.
    Control(Done),
}

/// A number for the next control press, ahead of every earlier one (process-wide, so ordered
/// across devices and windows).
pub fn next_seq() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Status lines and control outcomes that finished background work leaves for `poll`, which shows
/// the newest.
#[derive(Clone, Default)]
pub struct Outbox {
    lines: Arc<Mutex<Vec<Posted>>>,
    waker: Option<rune::Waker>,
}

impl Outbox {
    pub fn new(waker: Option<rune::Waker>) -> Outbox {
        Outbox { lines: Arc::default(), waker }
    }

    /// Leaves a line and wakes the window.
    pub fn post(&self, line: String) {
        self.push(Posted::Line(line));
    }

    /// Leaves a control's outcome and wakes the window.
    pub fn post_control(&self, done: Done) {
        self.push(Posted::Control(done));
    }

    fn push(&self, posted: Posted) {
        if let Ok(mut lines) = self.lines.lock() {
            lines.push(posted);
        }
        if let Some(w) = &self.waker {
            w();
        }
    }

    /// Everything left, in the order it was posted.
    pub fn take_posted(&self) -> Vec<Posted> {
        self.lines.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default()
    }

    /// The status lines left: a control's failure as its line, a success as none.
    pub fn take(&self) -> Vec<String> {
        let line = |p| match p {
            Posted::Line(line) => Some(line),
            Posted::Control(Done { what, result: Err(e), .. }) => Some(crate::controls::failure(what, e)),
            Posted::Control(_) => None,
        };
        self.take_posted().into_iter().filter_map(line).collect()
    }
}

/// Shows what background work posted on a window's status line: a line as it is, a control's
/// outcome through `settled` ([`crate::controls::Settled`]) for the device `shown`. Whether the
/// line changed.
pub fn show(posted: Posted, status: &mut Option<String>, settled: &mut crate::controls::Settled, shown: Option<&str>) -> bool {
    match posted {
        Posted::Line(line) => {
            *status = Some(line);
            true
        }
        Posted::Control(done) => settled.apply(status, shown, done),
    }
}

/// What a job reports: a status line, nothing, or an error (also shown).
pub type Outcome = Result<Option<String>, String>;
type Job<T> = Box<dyn FnOnce(&T) -> Outcome + Send>;

/// The control a job is the work of: its outcome is posted as a [`Done`].
struct Control {
    what: &'static str,
    device: String,
    seq: u64,
}

/// Jobs queued or running at most: past this a stalled device (a console session can take
/// 12 s to fail) refuses more work rather than piling it up.
pub const QUEUE_LIMIT: usize = 32;

/// Jobs run one at a time, in the order they were queued, on a thread that owns a `T`. When the
/// worker drops (its screen is no longer shown), the jobs still queued are dropped unrun and the
/// one running finishes without posting: nothing reports on a device that isn't shown.
pub struct Worker<T> {
    jobs: Option<mpsc::Sender<(Option<Control>, Job<T>)>>,
    pending: Arc<AtomicUsize>,
    /// Of those, the read-only queries ([`Worker::query`]): what input needn't wait behind.
    queries: Arc<AtomicUsize>,
    canceled: Arc<AtomicBool>,
    outbox: Outbox,
}

/// Counts one query while it is queued or running: dropped when it ends, or unrun.
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl<T: Send + 'static> Worker<T> {
    pub fn start(name: &str, owned: T, outbox: Outbox) -> Worker<T> {
        let (tx, rx) = mpsc::channel::<(Option<Control>, Job<T>)>();
        let pending = Arc::new(AtomicUsize::new(0));
        let canceled = Arc::new(AtomicBool::new(false));
        let (left, stop, posts) = (pending.clone(), canceled.clone(), outbox.clone());
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
            for (control, job) in rx {
                let outcome = (!stop.load(Ordering::Acquire)).then(|| job(&owned));
                if let Some(outcome) = outcome.filter(|_| !stop.load(Ordering::Acquire)) {
                    match (control, outcome) {
                        (None, Ok(Some(line)) | Err(line)) => posts.post(line),
                        (None, Ok(None)) => {}
                        // The success first: a note it carries (the guest stayed upright) shows
                        // after it clears the control's older failure.
                        (Some(Control { what, device, seq }), outcome) => {
                            let (result, note) = match outcome {
                                Ok(note) => (Ok(()), note),
                                Err(e) => (Err(e), None),
                            };
                            posts.post_control(Done { what, device, seq, result });
                            note.into_iter().for_each(|line| posts.post(line));
                        }
                    }
                }
                // Idle only once the line is posted.
                left.fetch_sub(1, Ordering::AcqRel);
            }
        });
        Worker { jobs: spawned.is_ok().then_some(tx), pending, queries: Arc::default(), canceled, outbox }
    }

    /// Queues `job` behind the ones already queued; `false` (and the job dropped, which the
    /// status line says) when [`QUEUE_LIMIT`] jobs are already waiting or the thread is gone.
    pub fn run(&self, job: impl FnOnce(&T) -> Outcome + Send + 'static) -> bool {
        self.enqueue(None, Box::new(job))
    }

    /// [`Worker::run`] for the work of header control `what` on `device` (#4634): its outcome is
    /// posted as a [`Done`] under a number taken now, so the window can tell a late one from a
    /// newer one and a success clears the control's own older failure.
    pub fn run_control(&self, what: &'static str, device: &str, job: impl FnOnce(&T) -> Outcome + Send + 'static) -> bool {
        self.enqueue(Some(Control { what, device: device.to_owned(), seq: next_seq() }), Box::new(job))
    }

    fn enqueue(&self, control: Option<Control>, job: Job<T>) -> bool {
        let Some(jobs) = &self.jobs else { return false };
        if self.pending.fetch_add(1, Ordering::AcqRel) >= QUEUE_LIMIT {
            self.pending.fetch_sub(1, Ordering::AcqRel);
            self.outbox.post(format!("the device isn't answering: {QUEUE_LIMIT} actions are waiting, this one was dropped"));
            return false;
        }
        if jobs.send((control, job)).is_err() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        true
    }

    /// No job queued or running: whatever the jobs sent has been sent.
    pub fn idle(&self) -> bool {
        self.pending.load(Ordering::Acquire) == 0
    }

    /// [`Worker::run`] for a job that only reads (a poll of the device's state): it queues the
    /// same way, but [`Worker::only_queries`] doesn't count it, so input sent around the worker
    /// needn't wait behind it.
    pub fn query(&self, job: impl FnOnce(&T) -> Outcome + Send + 'static) -> bool {
        // Counted before `run` counts it pending, so a query never reads as other work.
        self.queries.fetch_add(1, Ordering::AcqRel);
        let counted = Counted(self.queries.clone());
        self.run(move |t| {
            let _counted = counted;
            job(t)
        })
    }

    /// Nothing but queries queued or running: input sent around the worker can't overtake work
    /// whose effect it must follow.
    pub fn only_queries(&self) -> bool {
        self.pending.load(Ordering::Acquire) <= self.queries.load(Ordering::Acquire)
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Release);
    }
}

/// Where a screenshot taken now is saved: in `folder` (the settings' screenshot folder) while it
/// is a directory, else the Desktop, or the temp dir without a home.
pub fn screenshot_path(folder: Option<&std::path::Path>) -> PathBuf {
    let desktop = || std::env::var("HOME").map(|h| PathBuf::from(h).join("Desktop")).unwrap_or_else(|_| std::env::temp_dir());
    let dir = folder.filter(|f| f.is_dir()).map_or_else(desktop, std::path::Path::to_path_buf);
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    unique_path(&dir, &format!("simee-{millis}"))
}

/// `<dir>/<stem>.png`, or `<stem>-2.png`, `-3`… when that name is taken: quick shots stack in the
/// preview, so two in the same moment must not overwrite one file.
fn unique_path(dir: &std::path::Path, stem: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.png"));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| dir.join(format!("{stem}-{n}.png"))).find(|p| !p.exists()).expect("a free name")
}

#[cfg(test)]
mod screenshot_name_tests {
    #[test]
    fn a_taken_name_gets_a_suffix_instead_of_being_overwritten() {
        let dir = std::env::temp_dir().join(format!("simee-shot-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let a = super::unique_path(&dir, "simee-1");
        std::fs::write(&a, b"x").expect("write");
        let b = super::unique_path(&dir, "simee-1");
        assert_ne!(a, b);
        assert!(b.ends_with("simee-1-2.png"), "{}", b.display());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Encodes a frame as PNG and writes it to `path` on its own thread; the result goes to `outbox`,
/// and the saved PNG to `saved` (for the screenshot preview).
pub fn save_png(frame: sim_core::frame::Frame, path: PathBuf, outbox: Outbox, saved: impl FnOnce(PathBuf, Vec<u8>) + Send + 'static) {
    let spawned = std::thread::Builder::new().name("simee-screenshot".into()).spawn({
        let outbox = outbox.clone();
        move || match write_png(&frame, &path) {
            Ok(png) => {
                outbox.post(format!("saved {}", path.display()));
                saved(path, png);
            }
            Err(e) => outbox.post(format!("screenshot failed: {e}")),
        }
    });
    if let Err(e) = spawned {
        outbox.post(format!("screenshot failed: {e}"));
    }
}

fn write_png(frame: &sim_core::frame::Frame, path: &std::path::Path) -> Result<Vec<u8>, String> {
    let png = sim_core::frame::encode_png(frame)?;
    std::fs::write(path, &png).map_err(|e| e.to_string())?;
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn jobs_run_in_order_off_the_calling_thread_and_report_through_the_outbox() {
        let woken = Arc::new(AtomicUsize::new(0));
        let w = woken.clone();
        let outbox = Outbox::new(Some(Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        })));
        let caller = std::thread::current().id();
        let worker = Worker::start("test-worker", Mutex::new(Vec::new()), outbox.clone());
        let (release, gate) = mpsc::channel::<()>();
        // A slow job holds the queue; the ones behind it wait their turn.
        worker.run(move |log: &Mutex<Vec<u32>>| {
            gate.recv().ok();
            log.lock().map_err(|e| e.to_string())?.push(1);
            Ok(None)
        });
        worker.run(move |log| {
            assert_ne!(std::thread::current().id(), caller, "jobs run on the worker's thread");
            log.lock().map_err(|e| e.to_string())?.push(2);
            Err("console: no reply".into())
        });
        worker.run(|log| Ok(Some(format!("done {:?}", log.lock().map_err(|e| e.to_string())?))));
        assert!(!worker.idle(), "three jobs pending");
        release.send(()).expect("release");
        let start = std::time::Instant::now();
        while !worker.idle() || woken.load(Ordering::Relaxed) < 2 {
            assert!(start.elapsed() < Duration::from_secs(5), "jobs finished");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(outbox.take(), ["console: no reply", "done [1, 2]"]);
        assert!(outbox.take().is_empty());
    }

    /// A stalled device holds the queue: past [`QUEUE_LIMIT`] jobs are refused (and the status
    /// line says so); once the worker drops (its screen is gone), the jobs still queued never run
    /// and the one running posts nothing.
    #[test]
    fn a_full_queue_refuses_work_and_a_dropped_worker_stays_quiet() {
        let outbox = Outbox::default();
        let worker = Worker::start("test-bound", (), outbox.clone());
        let (release, gate) = mpsc::channel::<()>();
        let (started, running) = mpsc::channel::<()>();
        assert!(worker.run(move |()| {
            started.send(()).ok();
            gate.recv().ok();
            Ok(Some("rotated the old device".into()))
        }));
        running.recv().expect("first job running");
        let ran = Arc::new(AtomicUsize::new(0));
        for _ in 1..QUEUE_LIMIT {
            let r = ran.clone();
            assert!(worker.run(move |()| {
                r.fetch_add(1, Ordering::Relaxed);
                Ok(Some("queued".into()))
            }));
        }
        assert!(!worker.run(|()| Ok(None)), "the queue is full");
        assert_eq!(outbox.take().len(), 1, "one line says an action was dropped");
        let pending = worker.pending.clone();
        drop(worker);
        release.send(()).expect("release");
        let start = std::time::Instant::now();
        while pending.load(Ordering::Acquire) > 0 {
            assert!(start.elapsed() < Duration::from_secs(5), "drained");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(ran.load(Ordering::Relaxed), 0, "queued jobs for a gone screen don't run");
        assert!(outbox.take().is_empty(), "nothing posted for a gone screen");
    }

    /// #4634: a control's job posts its outcome under its name, device and an ask number that
    /// grows with each ask; a success keeps the note it carries, after the clear; a worker that
    /// dropped posts nothing.
    #[test]
    fn a_control_job_posts_its_outcome_with_the_controls_name_and_ask() {
        let outbox = Outbox::default();
        let worker = Worker::start("test-control", (), outbox.clone());
        assert!(worker.run_control("rotate", "pixel", |()| Err("no reply".into())));
        assert!(worker.run_control("rotate", "pixel", |()| Ok(Some("stayed upright".into()))));
        assert!(worker.run_control("fold", "pixel", |()| Ok(None)));
        assert!(worker.run(|()| Ok(Some("plain".into()))));
        let start = std::time::Instant::now();
        while !worker.idle() {
            assert!(start.elapsed() < Duration::from_secs(5), "jobs finished");
            std::thread::sleep(Duration::from_millis(2));
        }
        let posted = outbox.take_posted();
        let [Posted::Control(a), Posted::Control(b), Posted::Line(note), Posted::Control(c), Posted::Line(plain)] = &posted[..] else {
            panic!("unexpected posts: {}", posted.len())
        };
        assert_eq!((a.what, a.device.as_str(), a.result.as_ref().err().map(String::as_str)), ("rotate", "pixel", Some("no reply")));
        assert!(b.result.is_ok() && c.result.is_ok());
        assert_eq!((note.as_str(), plain.as_str()), ("stayed upright", "plain"));
        assert!(a.seq < b.seq && b.seq < c.seq, "each ask is numbered after the one before");
        assert_eq!(c.what, "fold");
        let gone = Worker::start("test-control-gone", (), outbox.clone());
        let (release, gate) = mpsc::channel::<()>();
        let (running, started) = mpsc::channel::<()>();
        assert!(gone.run_control("rotate", "pixel", move |()| {
            running.send(()).ok();
            gate.recv().ok();
            Err("late".into())
        }));
        // Dropped before the thread takes the job, the worker drops it unrun and `release` has no receiver.
        started.recv_timeout(Duration::from_secs(5)).expect("the job runs");
        let pending = gone.pending.clone();
        drop(gone);
        release.send(()).expect("release");
        let start = std::time::Instant::now();
        while pending.load(Ordering::Acquire) > 0 {
            assert!(start.elapsed() < Duration::from_secs(5), "finished");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(outbox.take_posted().is_empty(), "a dropped worker's control posts nothing");
    }

    #[test]
    fn screenshots_are_written_off_the_ui_thread() {
        let path = std::env::temp_dir().join(format!("rs-shot-{}.png", std::process::id()));
        let outbox = Outbox::default();
        save_png(sim_core::frame::Frame { width: 2, height: 1, rgba: vec![255; 8] }, path.clone(), outbox.clone(), |_, _| {});
        let start = std::time::Instant::now();
        let line = loop {
            if let Some(l) = outbox.take().pop() {
                break l;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "saved");
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(line, format!("saved {}", path.display()));
        assert_eq!(std::fs::read(&path).map(|b| b[..8].to_vec()).ok(), Some(b"\x89PNG\r\n\x1a\n".to_vec()));
        let _ = std::fs::remove_file(path);
    }
}
