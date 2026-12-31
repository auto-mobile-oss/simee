//! The undo of a canceled call (#6042): what shuts down, deletes and gives back the devices the call had
//! started.
//!
//! **The rule: from the cancel until its undo is over, a device has one owner, the undo.** Nobody else
//! boots, shuts down, deletes, leases, pools or opens a session on it, whoever holds its lease: the caller
//! whose call was canceled neither, so its retry is told to try again in a few seconds (`device_undoing`).
//!
//! All of it is here and in the lease table:
//! - [`hold`] takes the device for the undo, in one step with the look at its lease. One that another owner
//!   has leased since is theirs, and is left as it is. What is held stays held until the last thread that
//!   undoes something on it is done **and** the canceled call has answered ([`in_call`]), so there is no
//!   gap between a boot that undoes itself and the session that then gives its lease and its pool's place back.
//! - [`start`] runs a step of the undo on a thread of its own, after the steps before it on that device. The
//!   call waits for it until [`until`], which all of its steps share, and says what may be left; the step
//!   goes on, holding the device, until it is done. So no step may be done by the call itself.
//! - The lease table refuses everyone else: `lease::admit` for a call that names the device, and [`refuse`],
//!   which the backends ask as a boot starts and again just before it launches the device, for the boots
//!   that reach it another way (`boot_many`, companions, goldens, jobs, the desktop). `shutdown_all` with
//!   `force` is let through: it only shuts the device down as well.
//!
//! An undo that hangs (a simulator service that never answers) doesn't keep the device for good: after
//! [`hold_limit`] the lease table lets others have it, and no later step of that undo touches it. Two limits
//! of that are accepted: a shutdown already hung in the simulator service can still land after it, and a
//! shutdown that fails and is tried again can pass it, which leaves the device behind.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use sim_core::platform::Platform;

use crate::lease;

/// How long a canceled call waits for what it undoes, then answers with what may be left: less than a
/// server that shuts down gives its calls ([`crate::DRAIN`]).
pub const LIMIT: Duration = Duration::from_secs(7);

/// How long an undo may have a device: a simulator's shutdown (120 s) and deletion, an emulator that writes
/// its disks out (600 s).
fn hold_limit(platform: Platform) -> Duration {
    #[cfg(any(test, feature = "testing"))]
    if let Some(limit) = TEST_HOLD.get() {
        return limit;
    }
    Duration::from_secs(if platform == Platform::Ios { 180 } else { 720 })
}

/// How often the end of an undo that the lease table didn't take is told it again.
const END_AGAIN: Duration = Duration::from_millis(500);

/// A device this process undoes something on: the lease table's row goes with it.
struct Mark {
    /// The table ([`lease::table_id`]) and its key.
    at: (usize, String),
    id: u64,
    /// When others may have it, whatever still runs ([`hold_limit`]).
    ends: Instant,
    /// Held by the step under way.
    turn: Arc<Mutex<()>>,
}

/// [`Mark`]s and their ids, by [`Mark::at`].
type Marks = BTreeMap<(usize, String), (u64, Weak<Mark>)>;

/// The marks of this process.
static MARKS: Mutex<Marks> = Mutex::new(BTreeMap::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Mark {
    fn drop(&mut self) {
        let mut marks = lock(&MARKS);
        // Unless it was taken again meanwhile.
        if marks.get(&self.at).is_some_and(|(id, _)| *id == self.id) {
            marks.remove(&self.at);
            if !lease::end_undo(&self.at.1) {
                end_later(self.at.clone(), self.ends);
            }
        }
    }
}

/// Ends the undo of the device `at` once the lease table can be written, unless another has it by then or
/// its time is up.
fn end_later(at: (usize, String), ends: Instant) {
    #[cfg(any(test, feature = "testing"))]
    let table = lease::test_table();
    std::thread::spawn(move || {
        #[cfg(any(test, feature = "testing"))]
        lease::use_table_in_test(table);
        while Instant::now() < ends {
            std::thread::sleep(END_AGAIN);
            let marks = lock(&MARKS);
            if marks.contains_key(&at) || lease::end_undo(&at.1) {
                return;
            }
        }
        warn(&format!("simee: {}: the lease table couldn't be told that its undo is over", at.1));
    });
}

fn warn(message: &str) {
    sim_core::serve_log::warn("sim_api", message);
}

impl Held {
    /// Whether it is still the undo's to touch.
    fn ours(&self) -> Result<(), String> {
        if Instant::now() < self.0.ends {
            return Ok(());
        }
        Err(format!("{} took too long to undo and was given up: it may still be shutting down", self.0.at.1))
    }
}

/// A device held for an undo, until the last of these on it goes.
#[derive(Clone)]
pub struct Held(Arc<Mark>);

/// What the outermost call on a thread undoes.
#[derive(Default)]
struct Call {
    until: Option<Instant>,
    held: Vec<Held>,
}

thread_local! {
    static CALL: RefCell<Option<Call>> = const { RefCell::new(None) };
    /// The devices whose undo this thread is a step of.
    static STEPS: RefCell<Vec<Held>> = const { RefCell::new(Vec::new()) };
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// Tests: this thread's [`LIMIT`].
    pub static TEST_LIMIT: Cell<Option<Duration>> = const { Cell::new(None) };
    /// Tests: this thread's [`hold_limit`].
    pub static TEST_HOLD: Cell<Option<Duration>> = const { Cell::new(None) };
}

/// Marks the call on this thread while it lives: what its undo holds goes when the outermost ends.
pub struct InCall {
    outermost: bool,
    /// It stays on its thread.
    _here: std::marker::PhantomData<Cell<()>>,
}

pub fn in_call() -> InCall {
    let outermost = CALL.with(|c| {
        let mut call = c.borrow_mut();
        let outermost = call.is_none();
        call.get_or_insert_default();
        outermost
    });
    InCall { outermost, _here: std::marker::PhantomData }
}

impl Drop for InCall {
    fn drop(&mut self) {
        if self.outermost {
            // Out of the cell first: what it held writes the lease table.
            let call = CALL.with(|c| c.borrow_mut().take());
            drop(call);
        }
    }
}

/// When the canceled call on this thread answers, whatever is left to undo: [`LIMIT`] after this was first
/// asked, or a device held, in it.
pub fn until() -> Instant {
    #[cfg(any(test, feature = "testing"))]
    let limit = TEST_LIMIT.get().unwrap_or(LIMIT);
    #[cfg(not(any(test, feature = "testing")))]
    let limit = LIMIT;
    let new = Instant::now() + limit;
    CALL.with(|c| c.borrow_mut().as_mut().map_or(new, |call| *call.until.get_or_insert(new)))
}

/// When the call on this thread stops waiting for a step on a device of `platform`: at [`until`] if it is
/// canceled, else when the step is given up, unless a cancel comes first ([`Step::wait`]).
pub fn answer_by(platform: Platform) -> Instant {
    if crate::progress::call_canceled() { until() } else { Instant::now() + hold_limit(platform) }
}

/// Takes the device `id` of `platform` for the undo of the call on this thread. `Err` says who holds its
/// lease, not the call ([`lease::acting`]): the device is theirs.
pub fn hold(platform: Platform, id: &str) -> Result<Held, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let at = (lease::table_id(), lease::key(platform, id));
    // Outlives the lock: the last of a mark takes it as it goes.
    let marked;
    let held = {
        let mut marks = lock(&MARKS);
        marked = marks.get(&at).and_then(|(_, m)| m.upgrade());
        if let Some(mark) = marked.as_ref().filter(|m| Instant::now() < m.ends) {
            Held(mark.clone())
        } else {
            let limit = hold_limit(platform);
            lease::begin_undo(&at.1, limit)?;
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let mark = Arc::new(Mark { at: at.clone(), id, ends: Instant::now() + limit, turn: Arc::default() });
            marks.insert(at, (id, Arc::downgrade(&mark)));
            Held(mark)
        }
    };
    if crate::progress::call_canceled() {
        until();
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow_mut().as_mut()
            && !call.held.iter().any(|h| Arc::ptr_eq(&h.0, &held.0))
        {
            call.held.push(held.clone());
        }
    });
    Ok(held)
}

/// A step of an undo, on its own thread.
pub struct Step<T>(Receiver<T>);

/// How often a wait for a step looks whether the call was canceled.
const LOOK: Duration = Duration::from_millis(50);

impl<T> Step<T> {
    /// What it answered; `None` when it isn't done at `by`, and then it goes on without the caller. A cancel
    /// of the call, before the wait or during it, brings that forward to [`until`].
    pub fn wait(self, mut by: Instant) -> Option<T> {
        let mut canceled = false;
        loop {
            if !canceled && crate::progress::call_canceled() {
                canceled = true;
                by = by.min(until());
            }
            match self.0.recv_timeout(by.saturating_duration_since(Instant::now()).min(LOOK)) {
                Ok(done) => return Some(done),
                Err(RecvTimeoutError::Timeout) if Instant::now() < by => {}
                Err(_) => return None,
            }
        }
    }

    /// [`Step::wait`], but a cancel of the call ends it at once.
    #[cfg(target_os = "macos")]
    pub fn wait_unless_canceled(self, until: Instant) -> Option<T> {
        loop {
            match self.0.recv_timeout(until.saturating_duration_since(Instant::now()).min(LOOK)) {
                Ok(done) => return Some(done),
                Err(RecvTimeoutError::Timeout) if Instant::now() < until && !crate::progress::call_canceled() => {}
                Err(_) => return None,
            }
        }
    }
}

/// Runs `step` on the device `id` of `platform`, held as by [`hold`], once the steps begun before it on
/// the device are over. The calls it makes on its thread are the undo's, and no cancel stops them.
pub fn start<T: Send + 'static>(platform: Platform, id: &str, step: impl FnOnce() -> T + Send + 'static) -> Result<Step<T>, String> {
    struct OnThisThread;
    impl Drop for OnThisThread {
        fn drop(&mut self) {
            STEPS.with(|s| s.borrow_mut().pop());
        }
    }
    let held = hold(platform, id)?;
    let (conn, owner) = lease::acting_now();
    let (tx, rx) = channel();
    #[cfg(any(test, feature = "testing"))]
    let table = lease::test_table();
    std::thread::spawn(move || {
        #[cfg(any(test, feature = "testing"))]
        lease::use_table_in_test(table);
        let _acting = lease::acting(conn, owner.as_deref());
        let turn = held.0.turn.clone();
        let done = {
            let _turn = lock(&turn);
            // Goes before the turn does, however the step ends: a step after this one may be the call's last,
            // and whoever hears that it is over finds the device free.
            let held = held;
            if let Err(e) = held.ours() {
                // The step before it hung, and the device may be somebody else's by now.
                return warn(&format!("simee: {e}"));
            }
            STEPS.with(|s| s.borrow_mut().push(held.clone()));
            let _here = OnThisThread;
            crate::progress::undoing(step)
        };
        let _ = tx.send(done);
    });
    Ok(Step(rx))
}

/// Whether this thread is a step of the undo of the device `key` (the lease table's); `Err` when it was given up.
pub fn is_on_this_thread(key: &str) -> Result<bool, String> {
    STEPS.with(|s| s.borrow().iter().find(|h| h.0.at.1 == key).map_or(Ok(false), |h| h.ours().map(|()| true)))
}

/// Whether the step of an undo on this thread may still touch its device: asked between two things it does.
pub fn still_ours() -> Result<(), String> {
    STEPS.with(|s| s.borrow().last().map_or(Ok(()), Held::ours))
}

/// Why the device `id` of `platform` can't be booted now, whoever asks: an undo has it.
pub fn refuse(platform: Platform, id: &str) -> Result<(), String> {
    let key = lease::key(platform, id);
    if is_on_this_thread(&key)? {
        return Ok(());
    }
    lease::undoing(&key).map_or(Ok(()), Err)
}

#[cfg(all(test, unix))]
mod tests {
    use sim_core::platform::Platform::{Android, Ios};

    use super::*;
    use crate::lease::{act_in_test, acting, holder, table_test_acquire};

    // Ids of their own: the lease table is the process's.

    const LATE: fn() -> Instant = || Instant::now() + Duration::from_secs(30);

    #[test]
    fn an_undo_that_hangs_gives_the_device_up_and_touches_it_no_more() {
        TEST_HOLD.set(Some(Duration::from_millis(300)));
        let (go_on, held) = channel::<()>();
        let (begun, begins) = channel::<()>();
        let hung = start(Android, "undo-hung", move || {
            begun.send(()).expect("the test listens");
            held.recv().expect("let go");
            (still_ours(), refuse(Android, "undo-hung"))
        });
        begins.recv().expect("it runs");
        let ran = Arc::new(Mutex::new(false));
        let theirs = ran.clone();
        let next = start(Android, "undo-hung", move || *lock(&theirs) = true).map_err(drop).expect("its own");
        assert!(refuse(Android, "undo-hung").is_err());
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!((refuse(Android, "undo-hung"), table_test_acquire(Android, "undo-hung")), (Ok(()), Ok(())), "its time is up");
        // Another undo of it doesn't wait for the one that hangs, nor ends with it.
        TEST_HOLD.set(None);
        let again = hold(Android, "undo-hung").map_err(drop).expect("free");
        go_on.send(()).expect("it waits");
        let (ours, mine) = hung.map_err(drop).expect("free").wait(LATE()).expect("done");
        assert!(ours.is_err_and(|e| e.contains("may still be shutting down")) && mine.is_err());
        assert_eq!((next.wait(LATE()), *lock(&ran)), (None, false), "a step after it doesn't run");
        assert!(refuse(Android, "undo-hung").is_err());
        drop(again);
        assert_eq!(refuse(Android, "undo-hung"), Ok(()));
    }

    #[test]
    fn a_cancel_during_the_wait_for_a_step_shortens_it() {
        TEST_LIMIT.set(Some(Duration::from_millis(200)));
        let (go_on, held) = channel::<()>();
        let _call = in_call();
        let step = start(Ios, "undo-shortened", move || held.recv().is_ok()).map_err(drop).expect("free");
        // Asked first as the wait begins, when the call isn't canceled yet.
        let asked = Cell::new(0);
        let canceled = move || {
            asked.set(asked.get() + 1);
            asked.get() > 4
        };
        let since = Instant::now();
        crate::with_call_hooks(crate::CallHooks { canceled: Box::new(canceled), progress: Box::new(|_| {}) }, || {
            let by = answer_by(Ios);
            assert!(by > since + Duration::from_secs(60), "not canceled yet");
            assert_eq!(step.wait(by), None);
        });
        assert!(since.elapsed() < Duration::from_secs(30), "{:?}", since.elapsed());
        assert!(refuse(Ios, "undo-shortened").is_err(), "it goes on");
        go_on.send(()).expect("it waits");
    }

    #[test]
    fn an_undos_end_that_cannot_be_written_is_written_later() {
        let dir = sim_core::scratch::Scratch::new("simee-undo-end");
        lease::use_table_in_test(Some(Box::leak(Box::new(sim_core::device_lease_store::Store::new(dir.to_path_buf())))));
        let undo = hold(Android, "undo-end").map_err(drop).expect("free");
        let (table, aside) = (dir.join("leases.json"), dir.join("aside"));
        // Nothing can read or write the table for a moment.
        std::fs::rename(&table, &aside).expect("aside");
        std::fs::create_dir(&table).expect("in its place");
        drop(undo);
        std::fs::remove_dir(&table).expect("gone");
        std::fs::rename(&aside, &table).expect("back");
        assert!(refuse(Android, "undo-end").is_err(), "it still says so");
        let late = LATE();
        while refuse(Android, "undo-end").is_err() {
            assert!(Instant::now() < late, "never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_device_being_undone_is_the_undos_alone() {
        let free = |id: &str| table_test_acquire(Android, id).is_ok() && refuse(Android, id).is_ok();
        let undo = hold(Android, "undo-free").map_err(drop).expect("free");
        assert!(!free("undo-free"));
        drop(undo);
        assert!(free("undo-free"));
        // Another owner's: left to it, whatever case an iOS UDID is written in.
        act_in_test("acquire", "undo-ios", "b");
        assert_eq!(hold(Ios, "UNDO-IOS").map(drop), Err("`b` holds its lease".to_owned()));
        // The caller's own, named on the call or on the one it is inside of: its lease stays, and gives it nothing.
        let _outer = acting(None, Some("b"));
        let _inner = acting(None, None);
        let undo = hold(Ios, "undo-ios").map_err(drop).expect("its own");
        assert_eq!(holder("undo-ios").as_deref(), Some("b"));
        assert!(refuse(Ios, "undo-IOS").is_err_and(|e| e.ends_with("try again in a few seconds")));
        // Given up meanwhile, the device is still the undo's.
        act_in_test("release", "undo-ios", "b");
        assert!(table_test_acquire(Ios, "undo-ios").is_err());
        drop(undo);
        assert!(table_test_acquire(Ios, "undo-ios").is_ok());
    }

    #[test]
    fn a_device_stays_held_between_the_steps_of_a_call_and_until_the_last_is_over() {
        let (go_on, held) = channel::<()>();
        let (begun, begins) = channel::<()>();
        let log = Arc::new(Mutex::new(Vec::new()));
        let busy = || refuse(Android, "undo-steps").is_err();
        let call = in_call();
        let quick = start(Android, "undo-steps", || refuse(Android, "undo-steps")).map_err(drop).expect("free");
        assert_eq!(quick.wait(LATE()), Some(Ok(())), "its own thread may");
        assert!(busy(), "the call may have more to undo");
        let first = log.clone();
        let slow = start(Android, "undo-steps", move || {
            begun.send(()).expect("the test listens");
            held.recv().expect("let go");
            lock(&first).push("first");
        });
        assert!(slow.map_err(drop).expect("its own").wait(Instant::now() + Duration::from_millis(50)).is_none());
        begins.recv().expect("it runs");
        let second = log.clone();
        let last = start(Android, "undo-steps", move || {
            lock(&second).push("second");
            STEPS.with(|s| s.borrow().last().map(|h| Arc::strong_count(&h.0)))
        });
        let last = last.map_err(drop).expect("its own");
        drop(call);
        assert!(busy() && lock(&log).is_empty(), "the call has answered, and its undo goes on");
        go_on.send(()).expect("it waits");
        // Its own and its thread's: the step before it had let go of the device before this one began.
        assert_eq!(last.wait(LATE()), Some(Some(2)));
        assert_eq!(*lock(&log), ["first", "second"]);
        assert!(!busy());
    }

    #[test]
    fn the_steps_of_a_call_share_its_time() {
        let _call = in_call();
        let first = until();
        std::thread::sleep(Duration::from_millis(5));
        let _nested = in_call();
        assert_eq!(until(), first);
        assert!(LIMIT + Duration::from_secs(2) <= crate::DRAIN, "a server that shuts down waits for it");
    }

    /// A retry of the canceled call by the owner of the lease (#6042): admitted by its lease alone, it would
    /// boot a device the undo then shuts down.
    #[test]
    fn a_retry_by_the_leases_holder_is_refused_until_the_undo_is_over() {
        use serde_json::json;
        act_in_test("acquire", "undo-retry", "me");
        let mut s = crate::session::Session::default();
        let p = json!({"device": "undo-retry", "platform": "android", "owner": "me"});
        let call = |s: &mut crate::session::Session, method: &str| {
            let _ = crate::table::call(s, method, &p).map_err(|e| assert!(!e.contains("canceled call"), "{method}: {e}"));
        };
        let refused = |s: &mut crate::session::Session, method: &str| {
            let e = crate::table::call(s, method, &p).expect_err(method);
            assert!(e.starts_with("device_undoing: undo-retry is being shut down after a canceled call"), "{method}: {e}");
            let mut line = Vec::new();
            crate::respond_warning(&json!(1), &Err(e), None, None, Some("undo-retry"), &mut line);
            let response: serde_json::Value = serde_json::from_slice(&line).expect("a response line");
            let detail = json!({"code": "device_undoing", "class": "device", "retryable": true, "retry_after_ms": 2000,
                "same_device": true, "device": "undo-retry"});
            assert_eq!(response["error_detail"], detail, "{method}");
        };
        let undo = {
            let _me = acting(None, Some("me"));
            hold(Android, "undo-retry").map_err(drop).expect("its own")
        };
        for method in ["boot", "shutdown", "delete"] {
            refused(&mut s, method);
        }
        drop(undo);
        call(&mut s, "boot");
        act_in_test("release", "undo-retry", "me");
    }
}
