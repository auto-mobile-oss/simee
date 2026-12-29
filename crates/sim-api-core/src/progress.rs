//! What a long call tells its caller while it runs, and how it hears that the caller gave up
//! (#297). A front end (the MCP server) puts [`CallHooks`] on the thread that makes a call; the
//! call reports its steps through them ([`call_step`]: devices booted of a `boot_many`, the phases
//! of an `install`) and its waits ([`call_progress`]), and asks [`call_canceled`] at its safe
//! points. [`interruptible_watching`] runs a backend call on a thread of its own, so a call that can't look
//! at the flag itself (a boot in flight) is let go of at once, and undoes what it finishes after.
//! The socket server puts hooks on its calls too, whose flag is its client gone (#6042). Without
//! hooks (the CLI's own calls) a call runs as it always has, until the process shuts down: then
//! [`call_canceled`] is true for every call. What a canceled call undoes runs in [`undoing`].

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use sim_core::boot_watch::Undo;

/// One thing a call says about how far it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    /// What it does now: `waiting` (for admission), `booting`, `booted`, `installing`, ...
    pub phase: String,
    /// Units done (devices of a `boot_many`, phases of an `install`) of `total`.
    pub done: u64,
    /// How many units the call counts; `None` for a note on what it waits on, which counts nothing.
    pub total: Option<u64>,
    pub message: String,
}

/// What the caller of a call on this thread hands it: a cancel flag the call polls at its safe
/// points, and where it says how far it is (MCP's progress and task status).
pub struct CallHooks {
    pub canceled: Box<dyn Fn() -> bool>,
    pub progress: Box<dyn Fn(&Progress)>,
}

thread_local! {
    static HOOKS: RefCell<Option<CallHooks>> = const { RefCell::new(None) };
}

/// Runs `f` (calls on this thread) with `hooks` in place; the previous ones come back after.
pub fn with_call_hooks<R>(hooks: CallHooks, f: impl FnOnce() -> R) -> R {
    with_client_hooks(hooks, || false, f)
}

/// [`with_call_hooks`] for a caller that may go: `gone` says that nobody will read the call's
/// result ([`client_gone`]), so a canceled call keeps nothing of what it had finished.
pub fn with_client_hooks<R>(hooks: CallHooks, gone: impl Fn() -> bool + 'static, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<CallHooks>, Option<Box<dyn Fn() -> bool>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            HOOKS.with(|h| *h.borrow_mut() = self.0.take());
            GONE.with(|g| *g.borrow_mut() = self.1.take());
        }
    }
    let _restore = Restore(HOOKS.with(|h| h.borrow_mut().replace(hooks)), GONE.with(|g| g.borrow_mut().replace(Box::new(gone))));
    f()
}

/// Whether the client of the call on this thread has gone, so nobody reads its result.
pub fn client_gone() -> bool {
    GONE.with(|g| g.borrow().as_ref().is_some_and(|gone| gone()))
}

/// Whether a caller watches the call on this thread (it can cancel it and hears its steps).
pub fn has_call_hooks() -> bool {
    HOOKS.with(|h| h.borrow().is_some())
}

thread_local! {
    static GONE: RefCell<Option<Box<dyn Fn() -> bool>>> = const { RefCell::new(None) };
    static LEFT: RefCell<Option<Box<dyn Fn() -> bool>>> = const { RefCell::new(None) };
    static UNDOING: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread runs a job ([`interruptible_watching`]) whose caller has let go of it: the
/// caller undoes what it knows of the job, and the job what it finishes after.
pub fn caller_left() -> bool {
    LEFT.with(|l| l.borrow().as_ref().is_some_and(|left| left()))
}

/// Runs `f`, a canceled call's undoing (the shutdown and delete of a device it made), with
/// [`call_canceled`] false on this thread: a step that stops when canceled would undo nothing.
pub fn undoing<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNDOING.with(|u| u.set(self.0));
        }
    }
    let _restore = Restore(UNDOING.with(|u| u.replace(true)));
    f()
}

/// Whether the caller of the call on this thread canceled it (or, on a job's thread, has let go
/// of the job), or the process is shutting down (a SIGINT or SIGTERM, [`crate::shutdown`]): every
/// call in flight stops at its next safe point.
pub fn call_canceled() -> bool {
    if UNDOING.with(Cell::get) {
        return false;
    }
    crate::shutdown::shutting_down() || caller_left() || HOOKS.with(|h| h.borrow().as_ref().is_some_and(|h| (h.canceled)()))
}

fn report(p: &Progress) {
    let heard = HOOKS.with(|h| {
        let hooks = h.borrow();
        if let Some(h) = hooks.as_ref() {
            (h.progress)(p);
        }
        hooks.is_some()
    });
    if !heard {
        RELAY.with(|r| {
            if let Some(tx) = r.borrow().as_ref() {
                let _ = tx.send(p.clone());
            }
        });
    }
}

thread_local! {
    static RELAY: RefCell<Option<Sender<Progress>>> = const { RefCell::new(None) };
}

/// Runs `f` (a watched call's work on a thread of its own, [`interruptible_watching`]) with every
/// step it reports sent to `tx`, for the watching thread to [`relay`] to its caller (#2380: a
/// watched `boot`'s stages). Unlike [`with_call_hooks`] it makes the thread no watched one: the
/// call runs as an unwatched call would; it hears of a cancel once its caller has let go of it
/// ([`caller_left`]).
pub fn with_relay<R>(tx: Sender<Progress>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Sender<Progress>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            RELAY.with(|r| *r.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(RELAY.with(|r| r.borrow_mut().replace(tx)));
    f()
}

/// Tells the caller of the call on this thread a step that the call's work reported on another
/// thread ([`with_relay`]).
pub fn relay(p: &Progress) {
    report(p);
}

/// Tells the caller of the call on this thread what it is waiting on (counting nothing).
pub fn call_progress(message: &str) {
    report(&Progress { phase: "waiting".into(), done: 0, total: None, message: message.to_owned() });
}

/// Tells the caller of the call on this thread that it is at `phase`, `done` of `total` units.
pub fn call_step(phase: &str, done: u64, total: u64, message: impl Into<String>) {
    report(&Progress { phase: phase.to_owned(), done, total: Some(total), message: message.into() });
}

/// What a backend's boot window (`boot_many`: at most `concurrency` devices booting at once, the
/// next started as soon as any finishes) tells and asks its caller about each device, from the
/// window's own threads (#297). `i` is the device's place in the call's `devices`.
pub trait BootHook: Sync {
    /// Asked before device `i` starts: `Err(why)` starts no more (each device not started gets
    /// `why` as its error).
    fn start(&self, i: usize) -> Result<(), String>;
    /// Asked just before the backend boots device `i`, which is off at that instant (iOS: shut
    /// down; Android: no emulator runs it): `Ok` and the call has started it, so it is the call's
    /// to shut down if canceled; `Err(why)` boots it not (`why` is its error). Never asked for a
    /// device that was booted or booting when its turn came: the call only waits on that one.
    fn launching(&self, i: usize) -> Result<(), String>;
    /// Asked while device `i` boots: once the call is canceled, and where the backend alone can stop what
    /// it launched, what becomes of it. The wait ends then.
    fn undo(&self, _i: usize) -> Option<Undo> {
        None
    }
    /// Device `i` finished, booted or not: its entry in `boot_many`'s `devices`.
    fn finished(&self, i: usize, device: &serde_json::Value);
    /// A step of the backend's work after its boot window (Android's settling and parking of
    /// spares), told to the caller as `phase` with `message`.
    fn step(&self, _phase: &str, _message: String) {}
    /// Whether the caller canceled: work after the boot window checks it before each step it
    /// would still take (a spare isn't parked for a call that was canceled).
    fn canceled(&self) -> bool {
        false
    }
}

/// The hook of a backend `boot_many` called directly: every device starts, nothing is told.
pub struct Unwatched;

impl BootHook for Unwatched {
    fn start(&self, _: usize) -> Result<(), String> {
        Ok(())
    }

    fn launching(&self, _: usize) -> Result<(), String> {
        Ok(())
    }

    fn finished(&self, _: usize, _: &serde_json::Value) {}
}

/// What a single `boot` asks before it launches its device ([`launching`]).
type LaunchHook = Box<dyn Fn() -> Result<(), String>>;

thread_local! {
    static LAUNCH: RefCell<Option<LaunchHook>> = const { RefCell::new(None) };
}

/// Runs `f` (a single `boot` on this thread) with `hook` as what [`launching`] asks; the previous
/// one comes back after.
pub fn with_launch_hook<R>(hook: impl Fn() -> Result<(), String> + 'static, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<LaunchHook>);
    impl Drop for Restore {
        fn drop(&mut self) {
            LAUNCH.with(|h| *h.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(LAUNCH.with(|h| h.borrow_mut().replace(Box::new(hook))));
    f()
}

/// What a single `boot` on this thread asks just before the backend boots its device, which is
/// off at that instant, as [`BootHook::launching`] does for a `boot_many`'s: `Err(why)` boots it
/// not. Without a hook (an unwatched boot) it boots.
pub fn launching() -> Result<(), String> {
    LAUNCH.with(|h| h.borrow().as_ref().map_or(Ok(()), |hook| hook()))
}

type UndoHook = Box<dyn Fn() -> Option<Undo>>;

thread_local! {
    static UNDO: RefCell<Option<UndoHook>> = const { RefCell::new(None) };
}

/// Runs `f` (a single `boot` on this thread) with `hook` as what [`undo_asked`] asks; the previous one
/// comes back after.
pub fn with_undo_hook<R>(hook: impl Fn() -> Option<Undo> + 'static, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<UndoHook>);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNDO.with(|h| *h.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(UNDO.with(|h| h.borrow_mut().replace(Box::new(hook))));
    f()
}

/// [`BootHook::undo`] for a single `boot` on this thread; `None` without a hook.
pub fn undo_asked() -> Option<Undo> {
    UNDO.with(|h| h.borrow().as_ref().and_then(|hook| hook()))
}

/// How often a call whose work runs on another thread looks at its caller's cancel flag.
const WATCH: Duration = Duration::from_millis(20);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How an [`interruptible_watching`] job hands its result back: to the caller, or, once the caller has let
/// go of it, back to the job, which undoes it.
pub struct Handoff<T> {
    gone: Mutex<bool>,
    tx: Sender<T>,
}

impl<T> Handoff<T> {
    fn new() -> (Handoff<T>, Receiver<T>) {
        let (tx, rx) = channel();
        (Handoff { gone: Mutex::new(false), tx }, rx)
    }

    /// Hands `result` to the caller; `Some(result)` back when the caller has gone (canceled), for
    /// the job to undo. Sent under the lock the caller takes to leave, so it is one or the other.
    pub fn give(&self, result: T) -> Option<T> {
        let gone = lock(&self.gone);
        if *gone {
            return Some(result);
        }
        let _ = self.tx.send(result);
        None
    }

    /// The caller leaves: a result already given is still taken, else the job keeps its own.
    fn leave(&self, rx: &Receiver<T>) -> Option<T> {
        *lock(&self.gone) = true;
        rx.try_recv().ok()
    }

    /// Whether the caller has left.
    fn left(&self) -> bool {
        *lock(&self.gone)
    }
}

/// [`interruptible_watching`] with nothing to report while it waits.
#[cfg(test)]
pub fn interruptible<T: Send + 'static>(name: &str, job: impl FnOnce(&Handoff<T>) + Send + 'static) -> Result<Option<T>, String> {
    interruptible_watching(name, job, || ()).map(Result::ok)
}

/// A job whose caller has let go of it ([`interruptible_watching`]).
pub struct Left(std::thread::JoinHandle<()>);

impl Left {
    /// Whether its thread has ended, so it does nothing more.
    pub fn ended(&self) -> bool {
        self.0.is_finished()
    }
}

/// Runs `job` on a thread of its own while this thread watches the caller's cancel flag: the result
/// the job gives, or `Err` with the job as soon as the caller cancels (checked every 20 ms). A job given back
/// its result by [`Handoff::give`] undoes it: its caller is gone. From then on [`call_canceled`] is
/// true on the job's thread, so its own waits end too. Without hooks on this thread
/// (nothing can cancel), runs `job` here. Calls `watch` on this thread each time it looks at the
/// cancel flag (every 20 ms while the job runs elsewhere), so the call can report what its job has
/// done so far: the progress hooks belong to this thread. Without hooks it is never called.
pub fn interruptible_watching<T: Send + 'static>(
    name: &str,
    job: impl FnOnce(&Handoff<T>) + Send + 'static,
    mut watch: impl FnMut(),
) -> Result<Result<T, Left>, String> {
    let (handoff, rx) = Handoff::new();
    if !has_call_hooks() {
        job(&handoff);
        return rx.try_recv().map(Ok).map_err(|_| format!("`{name}` gave no result"));
    }
    let handoff = std::sync::Arc::new(handoff);
    let theirs = handoff.clone();
    let thread = std::thread::Builder::new()
        .name(format!("simee-{name}"))
        .spawn(move || {
            let gone = theirs.clone();
            LEFT.with(|l| *l.borrow_mut() = Some(Box::new(move || gone.left())));
            job(&theirs);
        })
        .map_err(|e| format!("cannot start a thread for `{name}`: {e}"))?;
    let ended = || format!("`{name}` ended without a result (its thread panicked)");
    loop {
        let got = rx.recv_timeout(WATCH);
        if got.is_err() {
            watch();
        }
        match got {
            Ok(result) => return Ok(Ok(result)),
            // This thread's handoff holds a sender too, so the end is the thread's, not the channel's.
            Err(RecvTimeoutError::Timeout) if thread.is_finished() => return rx.try_recv().map(Ok).map_err(|_| ended()),
            Err(RecvTimeoutError::Timeout) if call_canceled() => return Ok(handoff.leave(&rx).ok_or(Left(thread))),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(ended()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use super::*;

    #[test]
    fn steps_on_a_relayed_thread_reach_the_watching_caller_and_the_thread_stays_unwatched() {
        let (flag, heard) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())));
        let (tx, rx) = channel();
        let unwatched = std::thread::spawn(move || {
            with_relay(tx, || {
                call_step("boot_requested", 2, 5, "boot requested");
                has_call_hooks()
            })
        })
        .join()
        .expect("thread");
        assert!(!unwatched, "a relayed thread is no watched one");
        with_call_hooks(hooks(&flag, &heard), || rx.try_iter().for_each(|p| relay(&p)));
        let heard = lock(&heard);
        assert_eq!(heard.len(), 1);
        assert_eq!((heard[0].phase.as_str(), heard[0].done, heard[0].total), ("boot_requested", 2, Some(5)));
    }

    /// Hooks whose cancel flag is `flag`, recording every step in `heard`.
    fn hooks(flag: &Arc<AtomicBool>, heard: &Arc<Mutex<Vec<Progress>>>) -> CallHooks {
        let (flag, heard) = (flag.clone(), heard.clone());
        CallHooks { canceled: Box::new(move || flag.load(Ordering::Relaxed)), progress: Box::new(move |p| lock(&heard).push(p.clone())) }
    }

    #[test]
    fn steps_and_notes_reach_the_hooks_of_their_thread_only() {
        let (flag, heard) = (Arc::new(AtomicBool::new(false)), Arc::default());
        call_step("booting", 0, 2, "not heard: no hooks");
        assert!(!has_call_hooks() && !call_canceled());
        with_call_hooks(hooks(&flag, &heard), || {
            assert!(has_call_hooks());
            call_step("booting", 1, 2, "a booted");
            call_progress("waiting at 5 s");
            std::thread::spawn(|| call_step("booting", 2, 2, "another thread's call")).join().expect("thread");
        });
        assert!(!has_call_hooks(), "the hooks are gone after the call");
        let heard = lock(&heard).clone();
        assert_eq!(
            heard,
            [
                Progress { phase: "booting".into(), done: 1, total: Some(2), message: "a booted".into() },
                Progress { phase: "waiting".into(), done: 0, total: None, message: "waiting at 5 s".into() },
            ]
        );
    }

    #[test]
    fn an_interruptible_job_returns_its_result_or_is_let_go_of_at_once_and_undoes_it() {
        // Without hooks it runs on this thread.
        let here = std::thread::current().id();
        let got = interruptible("t", move |h: &Handoff<_>| {
            h.give(std::thread::current().id() == here);
        });
        assert_eq!(got, Ok(Some(true)));
        let (flag, heard) = (Arc::new(AtomicBool::new(false)), Arc::default());
        // With hooks and no cancel: the job's result.
        let got = with_call_hooks(hooks(&flag, &heard), || {
            interruptible("t", |h: &Handoff<u32>| {
                h.give(7);
            })
        });
        assert_eq!(got, Ok(Some(7)));
        // Canceled while the job runs: let go of within the watch interval, and the job, finishing
        // later, gets its result back to undo.
        let (release, wait) = channel::<()>();
        let (undone_tx, undone) = channel::<u32>();
        let cancel = flag.clone();
        let t = Instant::now();
        let got = with_call_hooks(hooks(&flag, &heard), || {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                cancel.store(true, Ordering::Relaxed);
            });
            interruptible("t", move |h: &Handoff<u32>| {
                wait.recv().ok();
                if let Some(r) = h.give(9) {
                    undone_tx.send(r).ok();
                }
            })
        });
        assert_eq!(got, Ok(None));
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        release.send(()).expect("release");
        assert_eq!(undone.recv_timeout(Duration::from_secs(5)), Ok(9), "the job undoes what it finished after its caller left");
        // A job that panics is an error, not a hang.
        flag.store(false, Ordering::Relaxed);
        let got = with_call_hooks(hooks(&flag, &heard), || interruptible("t", |_: &Handoff<u32>| panic!("boom")));
        assert!(got.expect_err("panicked").contains("panicked"));
    }

    #[test]
    fn a_job_whose_caller_left_hears_the_cancel_and_undoing_ignores_it() {
        let (flag, heard) = (Arc::new(AtomicBool::new(false)), Arc::default());
        let (tx, rx) = channel();
        let cancel = flag.clone();
        let got = with_call_hooks(hooks(&flag, &heard), || {
            interruptible("t", move |_: &Handoff<u32>| {
                tx.send((call_canceled(), caller_left())).ok();
                cancel.store(true, Ordering::Relaxed);
                let end = Instant::now() + Duration::from_secs(10);
                while !call_canceled() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(1));
                }
                tx.send((call_canceled(), caller_left())).ok();
                tx.send((undoing(call_canceled), call_canceled())).ok();
            })
        });
        assert_eq!(got, Ok(None));
        let said = || rx.recv_timeout(Duration::from_secs(10)).expect("the job's word");
        assert_eq!(said(), (false, false), "while its caller waits");
        assert_eq!(said(), (true, true), "once its caller left");
        assert_eq!(said(), (false, true), "not while it undoes, and again after");
        with_call_hooks(hooks(&flag, &heard), || assert!(call_canceled() && !caller_left() && !undoing(call_canceled)));
        // A cancel whose client still reads the answer isn't a client that has gone.
        with_call_hooks(hooks(&flag, &heard), || assert!(call_canceled() && !client_gone()));
        with_client_hooks(hooks(&flag, &heard), || true, || assert!(client_gone()));
        assert!(!client_gone(), "and not after the call");
    }

    #[test]
    fn a_result_given_as_the_caller_leaves_is_one_or_the_other() {
        let (h, rx) = Handoff::<u32>::new();
        assert_eq!(h.give(1), None, "handed to the caller");
        assert_eq!(h.leave(&rx), Some(1), "taken on the way out");
        assert_eq!(h.give(2), Some(2), "after the caller left, back to the job");
    }
}
