//! How long each thread has waited here, for who wants to know where a vCPU's time went ([`waited`]). The clock is read only for a wait that
//! isn't over at the first look.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// What a thread waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// [`Grace::wait`](crate::Grace::wait) and those like it: for vCPUs to poll or leave.
    Grace,
    /// [`Grace::exclusive`](crate::Grace::exclusive): for its turn, and for every vCPU to leave.
    Exclusive,
    /// [`Grace::park`](crate::Grace::park): for another's exclusive step to be over.
    Parked,
    /// The lock of the [`Cache`](crate::Cache).
    Lock,
    /// [`Host::serialize`](crate::Host::serialize): the host's to time, with [`Timed`].
    Serialize,
}

impl Wait {
    pub const ALL: [Wait; 5] = [Wait::Grace, Wait::Exclusive, Wait::Parked, Wait::Lock, Wait::Serialize];
}

/// Some time, in so many pieces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Took {
    pub ns: u64,
    pub times: u64,
}

impl Took {
    pub fn time(&self) -> Duration {
        Duration::from_nanos(self.ns)
    }
}

const NOTHING: Took = Took { ns: 0, times: 0 };

thread_local! {
    static WAITED: Cell<[Took; Wait::ALL.len()]> = const { Cell::new([NOTHING; Wait::ALL.len()]) };
}

/// What the calling thread has waited since it began, in the order of [`Wait::ALL`]. No two of them overlap. A wait that was over at once
/// isn't among them.
pub fn waited() -> [Took; Wait::ALL.len()] {
    WAITED.get()
}

/// Adds the time from its beginning until it is dropped to what the thread has [`waited`], if it did begin.
#[derive(Debug)]
pub struct Timed {
    what: Wait,
    since: Option<Instant>,
}

impl Timed {
    /// Begins now.
    #[must_use = "it ends when it is dropped"]
    pub fn begun(what: Wait) -> Timed {
        Timed { what, since: Some(Instant::now()) }
    }

    /// Begins with [`Timed::begin`], if ever.
    pub(crate) fn new(what: Wait) -> Timed {
        Timed { what, since: None }
    }

    /// Unless it has begun.
    pub(crate) fn begin(&mut self) {
        self.since.get_or_insert_with(Instant::now);
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        let Some(since) = self.since else { return };
        let mut all = WAITED.get();
        let took = &mut all[self.what as usize];
        took.ns += since.elapsed().as_nanos() as u64;
        took.times += 1;
        WAITED.set(all);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread::sleep;

    use emu_x86cpu::CodeMode;
    use emu_x86gen::Key;

    use super::*;
    use crate::{BlockId, Cache, Grace, Host, Patch, Polled};

    const HELD: Duration = Duration::from_millis(200);
    const NOBODY: &dyn Fn(usize) = &|c| panic!("vCPU {c} was poked");

    /// Runs `f`, which somebody holds up for [`HELD`] from just before it waits: that is one wait of kind `what`, and no other.
    fn held_up(what: Wait, f: impl FnOnce()) {
        let (before, begin) = (waited(), Instant::now());
        f();
        let took = begin.elapsed();
        for ((kind, before), now) in Wait::ALL.into_iter().zip(before).zip(waited()) {
            let one = Took { ns: now.ns - before.ns, times: now.times - before.times };
            if kind == what {
                assert!(one.times == 1 && one.time() > HELD / 2 && one.time() <= took, "{kind:?}: {one:?} of {took:?}");
            } else {
                assert_eq!(one, NOTHING, "{kind:?}");
            }
        }
    }

    struct Quick;

    impl Host for Quick {
        fn write(&self, _: u32, _: &[u8]) {}
        fn stored(&self, _: BlockId) {}
        fn close(&self, _: u32) {}
        fn patch(&self, _: Patch) {}
        fn serialize(&self) {}
        fn forget(&self, _: usize) {}
        fn clear_write_tags(&self, _: usize, _: u64) {}
        fn poke(&self, cpu: usize) {
            NOBODY(cpu);
        }
    }

    #[test]
    fn a_wait_that_is_over_at_once_is_none() {
        let (g, cache) = (Grace::new(2), Cache::new(1 << 20, 16, 2).expect("room"));
        let before = waited();
        g.wait(Some(0), NOBODY);
        drop(g.exclusive(Some(0), NOBODY));
        g.park(0);
        cache.evictions();
        assert!(cache.evict(&g, Some(0), cache.evictions(), &Quick).is_some());
        assert_eq!(waited(), before);
    }

    #[test]
    fn a_vcpu_that_stays_inside_holds_up_a_wait_and_an_exclusive_step() {
        let g = Grace::new(2);
        for what in [Wait::Grace, Wait::Exclusive] {
            let (poked, wait) = mpsc::channel();
            std::thread::scope(|s| {
                let inside = g.enter(1).expect("no step");
                s.spawn(move || {
                    wait.recv().expect("a poke");
                    sleep(HELD);
                    assert_eq!(inside.point() == Polled::Leave, what == Wait::Exclusive);
                });
                let poke = |_| poked.send(()).expect("it listens");
                held_up(what, || match what {
                    Wait::Grace => g.wait(Some(0), &poke),
                    _ => drop(g.exclusive(Some(0), &poke)),
                });
            });
        }
    }

    #[test]
    fn a_vcpu_that_is_kept_out_waits_for_the_step_to_end() {
        let g = Grace::new(2);
        let (kept, wait) = mpsc::channel();
        std::thread::scope(|s| {
            let step = g.exclusive(Some(0), NOBODY);
            s.spawn(move || {
                wait.recv().expect("somebody is kept out");
                sleep(HELD);
                drop(step);
            });
            assert!(g.enter(1).is_none());
            held_up(Wait::Parked, || {
                kept.send(()).expect("it listens");
                g.park(1);
            });
        });
    }

    /// Is asked with the cache's lock held, and takes its time.
    struct Slow(mpsc::Sender<()>);

    impl Host for Slow {
        fn write(&self, _: u32, _: &[u8]) {}
        fn stored(&self, _: BlockId) {}
        fn close(&self, _: u32) {}
        fn patch(&self, _: Patch) {}
        fn serialize(&self) {}
        fn forget(&self, cpu: usize) {
            if cpu != 0 {
                return;
            }
            self.0.send(()).expect("it listens");
            sleep(HELD);
        }
        fn clear_write_tags(&self, _: usize, _: u64) {}
        fn poke(&self, _: usize) {}
    }

    #[test]
    fn who_finds_the_lock_taken_waits_for_it() {
        let (g, cache) = (&Grace::new(2), &Cache::new(1 << 20, 16, 2).expect("room"));
        let key = Key { pc: 0x1000, frame: 0x1000, mode: CodeMode(0x4e) };
        std::thread::scope(|s| {
            let (has, wait) = mpsc::channel();
            s.spawn(move || cache.evict(g, None, cache.evictions(), &Slow(has)));
            wait.recv().expect("it has the lock");
            held_up(Wait::Lock, || assert!(cache.page(&key).is_some()));
        });
    }
}
