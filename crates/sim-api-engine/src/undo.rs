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
pub struct Mark {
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

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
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
pub struct Held(pub Arc<Mark>);

/// What the outermost call on a thread undoes.
#[derive(Default)]
struct Call {
    until: Option<Instant>,
    held: Vec<Held>,
}

thread_local! {
    static CALL: RefCell<Option<Call>> = const { RefCell::new(None) };
    /// The devices whose undo this thread is a step of.
    pub static STEPS: RefCell<Vec<Held>> = const { RefCell::new(Vec::new()) };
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
