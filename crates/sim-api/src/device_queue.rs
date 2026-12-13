//! The short input calls on one device run one at a time, in arrival order (#2461, `lease::ORDERED`). A call takes a
//! ticket for its device key and waits until every earlier ticket is gone; it holds the ticket
//! until its call ends. In-process only: the pointer mark's file lock (`pointer_mark.rs`) is what
//! keeps two simee processes apart.
//!
//! A call made while its own thread already holds the key's ticket (a method that calls another
//! through `methods::call`, `reclaim` deleting a device, say) passes through: waiting for itself
//! would hang forever. A wait is bounded ([`MAX_WAIT`]) so a stuck holder can't park every other
//! caller; the waiter gives its place up and refuses with `device_busy`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The longest a call waits for the calls ahead of it.
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(600);

thread_local! {
    /// The keys this thread holds a ticket for.
    static HELD: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

#[derive(Default)]
struct State {
    next: u64,
    /// Each key's tickets in arrival order: the front runs.
    queues: BTreeMap<String, VecDeque<u64>>,
}

/// Keyed tickets. One process-wide instance ([`QUEUE`]); tests make their own.
#[derive(Default)]
pub(crate) struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

pub(crate) static QUEUE: Queue = Queue { state: Mutex::new(State { next: 0, queues: BTreeMap::new() }), changed: Condvar::new() };

/// A place at the front of a key's queue, given up on drop.
pub(crate) struct Ticket<'q> {
    held: Option<(&'q Queue, String, u64)>,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for `key`'s turn, at most `max_wait`.
    pub(crate) fn enter(&self, key: &str, max_wait: Duration) -> Result<Ticket<'_>, String> {
        if HELD.with(|h| h.borrow().contains(key)) {
            return Ok(Ticket { held: None });
        }
        let deadline = Instant::now() + max_wait;
        let mut state = self.lock();
        let id = Self::take(&mut state, key);
        loop {
            if Self::ready(&state, key, id) {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                Self::remove(&mut state, key, id);
                drop(state);
                self.changed.notify_all();
                return Err(format!("device_busy: {key} still has an earlier call running after {} s; try again", max_wait.as_secs()));
            }
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        drop(state);
        HELD.with(|h| h.borrow_mut().insert(key.to_owned()));
        Ok(Ticket { held: Some((self, key.to_owned(), id)) })
    }

    /// Takes the next number at the back of `key`'s queue. [`enter`](Self::enter) and the Tear
    /// seam (`tear::Line`) both order callers through this, [`ready`](Self::ready) and `remove`.
    fn take(state: &mut State, key: &str) -> u64 {
        let id = state.next;
        state.next += 1;
        state.queues.entry(key.to_owned()).or_default().push_back(id);
        id
    }

    /// Whether `id` is at the front of `key`'s queue: its turn.
    fn ready(state: &State, key: &str, id: u64) -> bool {
        state.queues.get(key).and_then(VecDeque::front) == Some(&id)
    }

    fn remove(state: &mut State, key: &str, id: u64) {
        if let Some(q) = state.queues.get_mut(key) {
            q.retain(|t| *t != id);
            if q.is_empty() {
                state.queues.remove(key);
            }
        }
    }

    /// How many calls are queued or running on `key`.
    #[cfg(test)]
    fn len(&self, key: &str) -> usize {
        self.lock().queues.get(key).map_or(0, VecDeque::len)
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        let Some((queue, key, id)) = self.held.take() else { return };
        HELD.with(|h| h.borrow_mut().remove(&key));
        Queue::remove(&mut queue.lock(), &key, id);
        queue.changed.notify_all();
    }
}

/// What the Tear model (`tear/`) drives: the queue's steps without a thread to wait on. The
/// model takes a number, asks whether it is `ready`, and leaves, so it decides who runs and a
/// replay is exact. It bypasses `HELD` (one thread, many callers) and the `Condvar` wake-up.
#[cfg(feature = "tear")]
pub mod tear {
    use super::*;

    /// One queue, driven a step at a time.
    #[derive(Default)]
    pub struct Line(Queue);

    impl Line {
        /// A caller arrives on `key`: its number.
        pub fn take(&self, key: &str) -> u64 {
            Queue::take(&mut self.0.lock(), key)
        }

        /// Whether `number` is at the front of `key`.
        pub fn ready(&self, key: &str, number: u64) -> bool {
            Queue::ready(&self.0.lock(), key, number)
        }

        /// The planted bug: `ready` without the front check, true for any number still queued.
        pub fn ready_unchecked(&self, key: &str, number: u64) -> bool {
            self.0.lock().queues.get(key).is_some_and(|q| q.contains(&number))
        }

        /// `number` is done or gave up (a timeout): it leaves `key`'s queue.
        pub fn leave(&self, key: &str, number: u64) {
            Queue::remove(&mut self.0.lock(), key, number);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn calls_on_one_device_run_one_at_a_time_in_arrival_order() {
        let q = Arc::new(Queue::default());
        let order = Arc::new(Mutex::new(Vec::new()));
        let running = Arc::new(AtomicUsize::new(0));
        let first = q.enter("d", LONG).expect("first");
        let mut threads = Vec::new();
        for n in 0..6 {
            let (q2, order, running) = (q.clone(), order.clone(), running.clone());
            threads.push(std::thread::spawn(move || {
                let _t = q2.enter("d", LONG).expect("ticket");
                assert_eq!(running.fetch_add(1, Ordering::SeqCst), 0, "two calls ran at once");
                order.lock().expect("order").push(n);
                std::thread::sleep(Duration::from_millis(5));
                running.fetch_sub(1, Ordering::SeqCst);
            }));
            // Each is queued before the next arrives.
            while q.len("d") < n + 2 {
                std::thread::yield_now();
            }
        }
        drop(first);
        for t in threads {
            t.join().expect("thread");
        }
        assert_eq!(*order.lock().expect("order"), [0, 1, 2, 3, 4, 5]);
        assert_eq!(q.len("d"), 0);
    }

    #[test]
    fn numbers_are_ready_in_the_order_taken_and_a_leaver_is_skipped() {
        let q = Queue::default();
        let mut st = q.lock();
        let ids: Vec<u64> = (0..3).map(|_| Queue::take(&mut st, "d")).collect();
        assert_eq!([true, false, false], [0, 1, 2].map(|i| Queue::ready(&st, "d", ids[i])));
        Queue::remove(&mut st, "d", ids[1]);
        Queue::remove(&mut st, "d", ids[0]);
        assert!(Queue::ready(&st, "d", ids[2]));
    }

    #[test]
    fn different_devices_do_not_wait_for_each_other() {
        let q = Queue::default();
        let _a = q.enter("a", LONG).expect("a");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let _b = q.enter("b", LONG).expect("b");
                tx.send(()).expect("sent");
            });
            rx.recv_timeout(Duration::from_secs(10)).expect("b ran while a was held");
        });
    }

    #[test]
    fn a_call_inside_a_held_ticket_passes_through() {
        let q = Queue::default();
        let outer = q.enter("d", LONG).expect("outer");
        // The same thread asks again, as a method that calls another through `methods::call` does:
        // it must not wait for itself, even with no time to wait.
        let inner = q.enter("d", Duration::ZERO).expect("re-entrant call passes");
        assert_eq!(q.len("d"), 1, "the pass-through takes no place");
        drop(inner);
        // The inner ticket's end doesn't release the outer one.
        assert_eq!(q.len("d"), 1);
        std::thread::scope(|s| {
            let other = s.spawn(|| q.enter("d", Duration::from_millis(50)).map(drop));
            assert!(other.join().expect("thread").expect_err("still held").starts_with("device_busy"));
        });
        drop(outer);
        assert_eq!(q.len("d"), 0);
        q.enter("d", Duration::ZERO).expect("free again");
    }

    #[test]
    fn a_waiter_that_gives_up_leaves_the_others_their_turn() {
        // The scene needs `late` queued ahead of `patient` and still waiting when `patient` joins. A
        // loaded host may let `late`'s 30 ms run out before `patient` is queued: that run says
        // nothing, so it is run again rather than waited on forever.
        for _ in 0..100 {
            let q = Arc::new(Queue::default());
            let first = q.enter("d", LONG).expect("first");
            let late = {
                let q = q.clone();
                std::thread::spawn(move || q.enter("d", Duration::from_millis(30)).map(drop))
            };
            while q.len("d") < 2 && !late.is_finished() {
                std::thread::yield_now();
            }
            let patient = {
                let q = q.clone();
                std::thread::spawn(move || q.enter("d", LONG).map(drop))
            };
            while q.len("d") < 3 && !late.is_finished() {
                std::thread::yield_now();
            }
            let queued_together = !late.is_finished();
            assert!(late.join().expect("late").is_err());
            drop(first);
            patient.join().expect("patient").expect("got its turn");
            assert_eq!(q.len("d"), 0);
            if queued_together {
                return;
            }
        }
        panic!("`late` never waited alongside `patient`");
    }

    #[test]
    fn a_panicking_call_releases_its_ticket() {
        let q = Arc::new(Queue::default());
        let q2 = q.clone();
        let result = std::thread::spawn(move || {
            let _t = q2.enter("d", LONG).expect("ticket");
            panic!("call failed");
        })
        .join();
        assert!(result.is_err());
        q.enter("d", Duration::ZERO).expect("the key is free");
    }
}
