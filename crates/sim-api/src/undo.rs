//! The undo of a canceled call (#6042): what shuts down, deletes and gives back the devices the call had
//! started.
//!
//! **The rule: from the cancel until its undo is over, a device has one owner, the undo.** Nobody else
//! boots, shuts down, deletes, leases, pools or opens a session on it, whoever holds its lease: the caller
//! whose call was canceled neither, so its retry is told to try again in a few seconds.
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
//!   that reach it another way (`boot_many`, companions, goldens, jobs).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use sim_core::platform::Platform;

use crate::lease;

/// How long a canceled call waits for what it undoes, then answers with what may be left: less than a
/// server that shuts down gives its calls ([`crate::DRAIN`]).
pub(crate) const LIMIT: Duration = Duration::from_secs(7);

/// A device this process undoes something on: the lease table's row goes with it.
struct Mark {
    /// The table ([`lease::table_id`]) and its key.
    at: (usize, String),
    id: u64,
    /// Held by the step under way.
    turn: Mutex<()>,
}

/// The [`Mark`]s of this process, by [`Mark::at`].
static MARKS: Mutex<BTreeMap<(usize, String), (u64, Weak<Mark>)>> = Mutex::new(BTreeMap::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Mark {
    fn drop(&mut self) {
        let mut marks = lock(&MARKS);
        // Unless it was taken again meanwhile.
        if marks.get(&self.at).is_some_and(|(id, _)| *id == self.id) {
            marks.remove(&self.at);
            lease::end_undo(&self.at.1);
        }
    }
}

/// A device held for an undo, until the last of these on it goes.
#[derive(Clone)]
pub(crate) struct Held(Arc<Mark>);

/// What the outermost call on a thread undoes.
#[derive(Default)]
struct Call {
    until: Option<Instant>,
    held: Vec<Held>,
}

thread_local! {
    static CALL: RefCell<Option<Call>> = const { RefCell::new(None) };
    /// The devices whose undo this thread is a step of.
    static STEPS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    /// Tests: this thread's [`LIMIT`].
    pub(crate) static TEST_LIMIT: Cell<Option<Duration>> = const { Cell::new(None) };
}

/// Marks the call on this thread while it lives: what its undo holds goes when the outermost ends.
pub(crate) struct InCall {
    outermost: bool,
    /// It stays on its thread.
    _here: std::marker::PhantomData<Cell<()>>,
}

pub(crate) fn in_call() -> InCall {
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
pub(crate) fn until() -> Instant {
    #[cfg(test)]
    let limit = TEST_LIMIT.get().unwrap_or(LIMIT);
    #[cfg(not(test))]
    let limit = LIMIT;
    let new = Instant::now() + limit;
    CALL.with(|c| c.borrow_mut().as_mut().map_or(new, |call| *call.until.get_or_insert(new)))
}

/// [`until`], if the call on this thread was canceled and has begun to undo something.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn deadline() -> Option<Instant> {
    CALL.with(|c| c.borrow().as_ref().and_then(|call| call.until))
}

/// Takes the device `id` of `platform` for the undo of the call on this thread. `Err` says who holds its
/// lease, not the call ([`lease::acting`]): the device is theirs.
pub(crate) fn hold(platform: Platform, id: &str) -> Result<Held, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let at = (lease::table_id(), lease::key(platform, id));
    let held = {
        let mut marks = lock(&MARKS);
        if let Some(mark) = marks.get(&at).and_then(|(_, m)| m.upgrade()) {
            Held(mark)
        } else {
            lease::begin_undo(&at.1)?;
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let mark = Arc::new(Mark { at: at.clone(), id, turn: Mutex::new(()) });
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
pub(crate) struct Step<T>(Receiver<T>);

impl<T> Step<T> {
    /// What it answered; `None` when it isn't done at `until`, and then it goes on without the caller.
    pub(crate) fn wait(self, until: Option<Instant>) -> Option<T> {
        match until {
            None => self.0.recv().ok(),
            Some(until) => self.0.recv_timeout(until.saturating_duration_since(Instant::now())).ok(),
        }
    }
}

/// Runs `step` on the device `id` of `platform`, held as by [`hold`], once the steps begun before it on
/// the device are over. The calls it makes on its thread are the undo's, and no cancel stops them.
pub(crate) fn start<T: Send + 'static>(platform: Platform, id: &str, step: impl FnOnce() -> T + Send + 'static) -> Result<Step<T>, String> {
    struct OnThisThread;
    impl Drop for OnThisThread {
        fn drop(&mut self) {
            STEPS.with(|s| s.borrow_mut().pop());
        }
    }
    let held = hold(platform, id)?;
    let (conn, owner) = lease::acting_now();
    let (tx, rx) = channel();
    #[cfg(test)]
    let table = lease::test_table();
    std::thread::spawn(move || {
        #[cfg(test)]
        lease::use_table_in_test(table);
        let _acting = lease::acting(conn, owner.as_deref());
        let done = {
            let _turn = lock(&held.0.turn);
            STEPS.with(|s| s.borrow_mut().push(held.0.at.1.clone()));
            let _here = OnThisThread;
            crate::progress::undoing(step)
        };
        // First: whoever hears that it is over may find the device free.
        drop(held);
        let _ = tx.send(done);
    });
    Ok(Step(rx))
}

/// Whether this thread is a step of the undo of the device `key` (the lease table's).
pub(crate) fn is_on_this_thread(key: &str) -> bool {
    STEPS.with(|s| s.borrow().iter().any(|k| k == key))
}

/// Why the device `id` of `platform` can't be booted now, whoever asks: an undo has it.
pub(crate) fn refuse(platform: Platform, id: &str) -> Result<(), String> {
    let key = lease::key(platform, id);
    if is_on_this_thread(&key) {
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
        assert_eq!(quick.wait(None), Some(Ok(())), "its own thread may");
        assert!(busy(), "the call may have more to undo");
        let first = log.clone();
        let slow = start(Android, "undo-steps", move || {
            begun.send(()).expect("the test listens");
            held.recv().expect("let go");
            lock(&first).push("first");
        });
        assert!(slow.map_err(drop).expect("its own").wait(Some(Instant::now() + Duration::from_millis(50))).is_none());
        begins.recv().expect("it runs");
        let second = log.clone();
        let last = start(Android, "undo-steps", move || lock(&second).push("second")).map_err(drop).expect("its own");
        drop(call);
        assert!(busy() && lock(&log).is_empty(), "the call has answered, and its undo goes on");
        go_on.send(()).expect("it waits");
        last.wait(None).expect("done");
        assert_eq!(*lock(&log), ["first", "second"]);
        assert!(!busy());
    }

    #[test]
    fn the_steps_of_a_call_share_its_time() {
        let _call = in_call();
        assert_eq!(deadline(), None);
        let first = until();
        std::thread::sleep(Duration::from_millis(5));
        let _nested = in_call();
        assert_eq!((until(), deadline()), (first, Some(first)));
        assert!(LIMIT + Duration::from_secs(2) <= crate::DRAIN, "a server that shuts down waits for it");
    }

    /// A retry of the canceled call by the owner of the lease (#6042): admitted by its lease alone, it would
    /// boot a device the undo then shuts down.
    #[test]
    fn a_retry_by_the_leases_holder_is_refused_until_the_undo_is_over() {
        use serde_json::json;
        act_in_test("acquire", "undo-retry", "me");
        let mut s = crate::methods::Session::default();
        let p = json!({"device": "undo-retry", "platform": "android", "owner": "me"});
        let call = |s: &mut crate::methods::Session, method: &str| {
            let _ = crate::methods::call(s, method, &p).map_err(|e| assert!(!e.contains("canceled call"), "{method}: {e}"));
        };
        let refused = |s: &mut crate::methods::Session, method: &str| {
            let e = crate::methods::call(s, method, &p).expect_err(method);
            assert!(e.starts_with("device_owned_by_other: undo-retry is being shut down after a canceled call"), "{method}: {e}");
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
