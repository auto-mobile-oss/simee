//! What the server calls to do anything: [`Backend`], which is `sim-api`'s method table in
//! production and a fake in tests, and the worker threads that call it.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use sim_recording::recording::files::OpenedFile;

/// One API method call: the method's result, or its error text.
pub trait Backend: Send + Sync + 'static {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String>;

    /// `session_open` or `session_token` for `client`, whose rules bound the token they make
    /// ([`crate::scope`]). A backend that makes no token just calls it.
    fn call_for(&self, _client: &str, method: &str, params: &Value) -> Result<Value, String> {
        self.call(method, params)
    }

    /// Whether the call `method` with `params` would be allowed now, without making it: what a
    /// policy's backend asks again before it shows more of a result it already read (the next page
    /// of a list). Everything is, unless a policy says otherwise.
    fn permits(&self, _method: &str, _params: &Value) -> Result<(), String> {
        Ok(())
    }

    /// `device`'s live video, for the view's stream (`crate::viewer`). None by default: a backend
    /// with no encoder says why, and the view polls `screenshot` instead.
    fn video(&self, _device: &str) -> Result<Box<dyn Video>, String> {
        Err("this server has no live video".to_owned())
    }

    /// The file `path` of the recording `id`, for the recordings' route ([`crate::recording_files`]):
    /// `None` when there is no such recording, or its listing doesn't have that file now.
    fn recording_file(&self, _id: &str, _path: &str) -> Result<Option<OpenedFile>, String> {
        Err("this server has no recordings".to_owned())
    }
}

/// A device's live video: `sim_api::video::Feed`, or a fake in tests.
pub trait Video: Send {
    /// The next unit, waiting at most `wait`.
    fn next(&mut self, wait: std::time::Duration) -> sim_api::video::Next;
    /// Whether units were dropped for this viewer since the last time it was asked.
    fn lost(&mut self) -> bool;
    /// Asks the encoder for an IDR.
    fn request_keyframe(&self);
}

impl Video for sim_api::video::Feed {
    fn next(&mut self, wait: std::time::Duration) -> sim_api::video::Next {
        sim_api::video::Feed::next(self, wait)
    }

    fn lost(&mut self) -> bool {
        sim_api::video::Feed::lost(self)
    }

    fn request_keyframe(&self) {
        sim_api::video::Feed::request_keyframe(self);
    }
}

thread_local! {
    /// This thread's API session. A session is made on the thread that uses it (the iOS backend's
    /// service connection isn't `Send`), the way `sim-api`'s socket server makes one per connection.
    static SESSION: RefCell<Option<sim_api::Session>> = const { RefCell::new(None) };
}

/// `sim-api`'s methods, run in this process. Each thread that calls gets its own session, kept for
/// the thread's life, so a worker's service connection and per-device input connections stay warm
/// across calls.
pub struct ApiBackend {
    make: Box<dyn Fn() -> sim_api::Session + Send + Sync>,
}

impl ApiBackend {
    /// Sessions that read the SDK, AVD home and simulator service from the environment.
    pub fn new() -> ApiBackend {
        ApiBackend::with_sessions(sim_api::Session::default)
    }

    /// Sessions made by `make` (a test's own SDK and AVD home, say). The process outlives each
    /// call, so a pinch or pointer button one call holds can wait for the next, as on a server.
    pub fn with_sessions(make: impl Fn() -> sim_api::Session + Send + Sync + 'static) -> ApiBackend {
        sim_api::set_long_lived();
        ApiBackend { make: Box::new(make) }
    }
}

impl Default for ApiBackend {
    fn default() -> ApiBackend {
        ApiBackend::new()
    }
}

impl Backend for ApiBackend {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        SESSION.with(|slot| {
            let mut slot = slot.borrow_mut();
            let session = slot.get_or_insert_with(|| (self.make)());
            sim_api::as_source("mcp", || sim_api::call_method(session, method, params))
        })
    }

    fn video(&self, device: &str) -> Result<Box<dyn Video>, String> {
        SESSION.with(|slot| {
            let mut slot = slot.borrow_mut();
            let session = slot.get_or_insert_with(|| (self.make)());
            sim_api::video::subscribe(session, device).map(|feed| Box::new(feed) as Box<dyn Video>)
        })
    }

    fn recording_file(&self, id: &str, path: &str) -> Result<Option<OpenedFile>, String> {
        sim_api::open_recording_file(id, path)
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// A fixed set of threads that run requests, so a `boot` that takes a minute doesn't hold up the
/// `screenshot` after it, and each thread's session persists.
pub struct Executor {
    jobs: Sender<Job>,
}

impl Executor {
    /// How many requests can run at once.
    pub const WORKERS: usize = 8;

    pub fn new() -> Executor {
        let (jobs, queue) = channel::<Job>();
        let queue: Arc<Mutex<Receiver<Job>>> = Arc::new(Mutex::new(queue));
        for n in 0..Self::WORKERS {
            let queue = queue.clone();
            let spawned = std::thread::Builder::new().name(format!("simee-mcp-{n}")).spawn(move || {
                loop {
                    // The lock is held only while waiting for a job, not while running it.
                    let job = match queue.lock() {
                        Ok(queue) => queue.recv(),
                        Err(_) => return,
                    };
                    match job {
                        Ok(job) => {
                            // A panicking method fails its request, not the worker.
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                        }
                        Err(_) => return,
                    }
                }
            });
            if let Err(e) = spawned {
                sim_core::serve_log::warn("sim_mcp", &format!("simee mcp: cannot start a worker thread: {e}"));
            }
        }
        Executor { jobs }
    }

    pub fn submit(&self, job: impl FnOnce() + Send + 'static) {
        // Workers only stop when the executor is dropped, so a send can't fail while it lives.
        let _ = self.jobs.send(Box::new(job));
    }
}

/// The calls that wait for a recording's files (`recording_files {wait_ms}`), so that they don't take every
/// worker for up to 30 s each: beyond [`Waits::LONG`] at once a call waits only [`Waits::SHORT_MS`]. The
/// client calls again anyway when an answer has nothing new.
#[derive(Clone, Default)]
pub struct Waits(Arc<AtomicUsize>);

/// One of the long waits, until it is dropped.
pub struct Waiting(Arc<AtomicUsize>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Waits {
    /// How many may wait long at once: half of the workers.
    pub const LONG: usize = Executor::WORKERS / 2;
    /// How long the others wait. Not 0, or a client that loops would never pause.
    pub const SHORT_MS: u64 = 500;

    /// For a call that is about to run: its place among the long waits, to be kept while it runs, or the
    /// arguments to run it with when there is none left.
    pub fn enter(&self, method: &str, args: &Value) -> (Option<Waiting>, Option<Value>) {
        if method != "recording_files" || args["wait_ms"].as_u64().is_none_or(|ms| ms <= Self::SHORT_MS) {
            return (None, None);
        }
        let free = |n: usize| (n < Self::LONG).then_some(n + 1);
        if self.0.try_update(Ordering::AcqRel, Ordering::Acquire, free).is_ok() {
            return (Some(Waiting(Arc::clone(&self.0))), None);
        }
        let mut shorter = args.clone();
        shorter["wait_ms"] = Self::SHORT_MS.into();
        (None, Some(shorter))
    }
}

impl Default for Executor {
    fn default() -> Executor {
        Executor::new()
    }
}

#[cfg(test)]
pub mod fake {
    //! A scripted backend for the server's tests.

    use std::collections::HashMap;
    use std::sync::{Condvar, Mutex};

    use serde_json::{Value, json};

    use super::Backend;

    /// A scratch directory of its own, removed on drop.
    pub struct Scratch(pub std::path::PathBuf);

    impl Scratch {
        pub fn new(tag: &str) -> Scratch {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("simee-mcp-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch");
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A latch: calls to a method named in `block` wait until it is released.
    #[derive(Default)]
    pub struct Gate {
        open: Mutex<bool>,
        cv: Condvar,
    }

    impl Gate {
        pub fn release(&self) {
            *self.open.lock().expect("gate") = true;
            self.cv.notify_all();
        }

        fn wait(&self) {
            let mut open = self.open.lock().expect("gate");
            while !*open {
                open = self.cv.wait(open).expect("gate");
            }
        }
    }

    /// Answers methods from a table, records every call, and can hold a method until its gate opens.
    #[derive(Default)]
    pub struct Fake {
        pub answers: Mutex<HashMap<String, Result<Value, String>>>,
        pub calls: Mutex<Vec<(String, Value)>>,
        pub gates: Mutex<HashMap<String, std::sync::Arc<Gate>>>,
        /// What a method tells its caller it waits on (as admission does), before its gate.
        pub says: Mutex<HashMap<String, String>>,
        /// Whether the caller had canceled each call once its gate opened: (method, canceled).
        pub saw_cancel: Mutex<Vec<(String, bool)>>,
        /// Each call's method once it took its answer, under the answers' lock, so no later
        /// [`Fake::answer`] can be what that call returned.
        pub answered: Mutex<Vec<String>>,
        /// What [`Backend::video`] opens; none: the default refusal.
        #[allow(clippy::type_complexity)]
        pub video: Mutex<Option<Box<dyn Fn(&str) -> Result<Box<dyn super::Video>, String> + Send>>>,
        /// Whose files [`Backend::recording_file`] opens; none: the default refusal.
        pub recordings: Mutex<Option<sim_recording::recording::RecordingStore>>,
    }

    impl Fake {
        pub fn answer(&self, method: &str, result: Result<Value, String>) {
            self.answers.lock().expect("answers").insert(method.to_owned(), result);
        }

        /// The answer to `method` when its params name `param`, ahead of [`Fake::answer`]'s.
        pub fn answer_with_param(&self, method: &str, param: &str, result: Result<Value, String>) {
            self.answer(&format!("{method}#{param}"), result);
        }

        pub fn gate(&self, method: &str) -> std::sync::Arc<Gate> {
            let gate = std::sync::Arc::new(Gate::default());
            self.gates.lock().expect("gates").insert(method.to_owned(), gate.clone());
            gate
        }

        /// How many calls of `method` have taken their answer. [`Fake::called`] counts a call once
        /// it starts, before a gate and its hooks: a test that changes the answer next must wait on
        /// this instead, or the call it waited for may return the new answer.
        pub fn answered(&self, method: &str) -> usize {
            self.answered.lock().expect("answered").iter().filter(|m| *m == method).count()
        }

        pub fn called(&self, method: &str) -> Vec<Value> {
            self.calls.lock().expect("calls").iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect()
        }

        /// A fake with the listings every test reads: two devices, one booted.
        pub fn with_devices() -> Fake {
            let fake = Fake::default();
            fake.answer(
                "devices",
                Ok(json!([
                    {"udid": "phone", "name": "phone", "state": "Booted", "platform": "android", "form_factor": "phone"},
                    {"udid": "0000AAAA-BBBB-CCCC-DDDD-EEEEFFFF0000", "name": "iPhone 17", "state": "Shutdown", "platform": "ios",
                     "form_factor": "phone"},
                ])),
            );
            fake
        }
    }

    impl Backend for Fake {
        fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
            self.calls.lock().expect("calls").push((method.to_owned(), params.clone()));
            let says = self.says.lock().expect("says").get(method).cloned();
            if let Some(says) = says {
                sim_api::call_progress(&says);
            }
            let gate = self.gates.lock().expect("gates").get(method).cloned();
            if let Some(gate) = gate {
                gate.wait();
            }
            self.saw_cancel.lock().expect("saw_cancel").push((method.to_owned(), sim_api::call_canceled()));
            let answers = self.answers.lock().expect("answers");
            self.answered.lock().expect("answered").push(method.to_owned());
            let by_param = params.as_object().and_then(|o| o.keys().find_map(|k| answers.get(&format!("{method}#{k}"))));
            by_param.or_else(|| answers.get(method)).cloned().unwrap_or(Ok(Value::Null))
        }

        fn video(&self, device: &str) -> Result<Box<dyn super::Video>, String> {
            match self.video.lock().expect("video").as_ref() {
                Some(open) => open(device),
                None => Err("this server has no live video".to_owned()),
            }
        }

        fn recording_file(&self, id: &str, path: &str) -> Result<Option<super::OpenedFile>, String> {
            let store = self.recordings.lock().expect("recordings").clone().ok_or("this server has no recordings")?;
            let Some(device) = store.locate(id).map_err(|e| e.to_string())? else { return Ok(None) };
            store.open_listed(&device, id, path).map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_fake_counts_a_call_answered_only_once_it_took_its_answer() {
        let fake = Arc::new(fake::Fake::default());
        fake.answer("info", Ok(json!("before")));
        let gate = fake.gate("info");
        let caller = fake.clone();
        let call = std::thread::spawn(move || caller.call("info", &json!({})));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while fake.called("info").is_empty() {
            assert!(std::time::Instant::now() < deadline, "the call never started");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // Started but not answered: an answer set now is the one it returns.
        assert_eq!(fake.answered("info"), 0);
        fake.answer("info", Ok(json!("after")));
        gate.release();
        assert_eq!(call.join().expect("call"), Ok(json!("after")));
        assert_eq!(fake.answered("info"), 1);
    }

    #[test]
    fn the_api_backend_keeps_a_session_per_thread_and_runs_methods() {
        let made = Arc::new(Mutex::new(0));
        let counter = made.clone();
        let backend = Arc::new(ApiBackend::with_sessions(move || {
            *counter.lock().expect("count") += 1;
            sim_api::Session::default()
        }));
        for _ in 0..3 {
            let help = backend.call("help", &Value::Null).expect("help");
            assert!(help.as_array().is_some_and(|m| m.iter().any(|x| x["method"] == "tap")));
        }
        assert_eq!(*made.lock().expect("count"), 1, "one session for this thread");
        let other = backend.clone();
        std::thread::spawn(move || other.call("help", &json!({})).expect("help")).join().expect("thread");
        assert_eq!(*made.lock().expect("count"), 2, "another thread, another session");
        assert!(backend.call("nope", &Value::Null).expect_err("unknown").contains("unknown method"));
    }

    #[test]
    fn the_executor_runs_jobs_in_parallel_and_survives_a_panic() {
        let executor = Executor::new();
        let (tx, rx) = channel();
        executor.submit(|| panic!("a method panicked"));
        // More jobs than workers still finish, and two of them wait for each other: they run at once.
        // Each signals that it is running and waits, bounded, for the other's signal (a bare
        // `Barrier` would hang forever if they ever ran one after the other).
        let ((a_tx, a_rx), (b_tx, b_rx)) = (channel::<()>(), channel::<()>());
        for (mine, theirs) in [(a_tx, b_rx), (b_tx, a_rx)] {
            let tx = tx.clone();
            executor.submit(move || {
                mine.send(()).ok();
                let met = theirs.recv_timeout(std::time::Duration::from_secs(10)).is_ok();
                tx.send(usize::from(met)).ok();
            });
        }
        for n in 0..Executor::WORKERS + 2 {
            let tx = tx.clone();
            executor.submit(move || {
                tx.send(10 + n).ok();
            });
        }
        let done: Vec<usize> =
            (0..Executor::WORKERS + 4).map(|_| rx.recv_timeout(std::time::Duration::from_secs(10)).expect("job")).collect();
        assert_eq!(done.len(), Executor::WORKERS + 4);
        assert!(!done.contains(&0), "the two waiting jobs did not run at once: {done:?}");
    }
}
