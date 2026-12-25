//! Which vCPUs are in translated code, and how to wait until they aren't.
//!
//! Each vCPU has a number that only its own thread changes: odd while it is in translated code, one more
//! when it enters or leaves, two more at a poll. Who waits for a vCPU reads the number once, and if it is
//! odd, waits until it is another one. So a vCPU that is outside, because it is halted, on the bus or
//! waiting itself, is never waited for, and two that wait can't wait for each other.
//!
//! # A poll
//!
//! A vCPU looks at its request word right after [`Grace::enter`], and at every poll. The same each time:
//!
//! ```text
//! while request.load() != 0 {
//!     let bits = request.swap(0);
//!     // do what they ask
//!     if inside.point() == Polled::Leave { drop(inside); /* park, enter again */ }
//! }
//! ```
//!
//! - **Bits are taken only with a `point` after them.** Who waits pokes once, after it read the number. If the poke's
//!   bit is gone and the number stays, nobody asks again, and the wait never ends.
//! - **It leaves when it is told to.** A poll ends a [`Grace::wait`], but not a [`Grace::exclusive`], which
//!   doesn't poke again either.
//! - **It looks again after `point`,** until the word is 0. A request may come between the swap and `point`, from
//!   somebody whose wait that `point` ends: to forget the jump cache, say. The vCPU may not go on without having seen it.
//!
//! # Orderings
//!
//! Both sides store, then load what the other one stores ("store buffering", SDM 9.2.3.4), and one of them has to
//! see the other:
//!
//! - a vCPU stores its number in [`Grace::enter`] and [`Inside::point`], then loads `stop`, its request word, and in
//!   translated code its TLB's tags and its jump cache;
//! - who waits has stored `stop`, a request bit, or an empty tag, then loads the numbers.
//!
//! So there is a sequentially consistent fence between the store and the load on both sides. If the waiter's fence
//! comes first in their single order, the vCPU sees what was stored; if the vCPU's does, the waiter sees
//! an odd number, and waits.
//!
//! A number is stored with release and read with acquire: what the vCPU did before it left or polled, guest
//! stores included, is visible to who has waited for that.

use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, fence};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::{Timed, Wait};

/// How often a waiter looks before it sleeps: a running vCPU takes a poll within about 150 ns
/// (docs/research/x86-translator.md).
const SPINS: u32 = 100;
/// How long an exclusive step lets the vCPUs go first that the one before it kept out.
const TURN: Duration = Duration::from_millis(1);

/// Which vCPUs are in translated code.
#[derive(Debug)]
pub struct Grace {
    cpus: Box<[Cpu]>,
    /// An exclusive step waits or runs. Changed with `lock` held.
    stop: AtomicBool,
    /// How many threads sleep until some number changes.
    sleepers: AtomicUsize,
    lock: Mutex<()>,
    /// `stop` was cleared, or a number changed while there were sleepers.
    changed: Condvar,
}

/// A line of its own (two, as Intel's prefetcher fetches pairs): each is written all the time by one thread.
#[derive(Debug, Default)]
#[repr(align(128))]
struct Cpu {
    number: AtomicU64,
    /// An exclusive step kept it out, and it hasn't been inside since. Changed with `lock` held.
    owed: AtomicBool,
}

/// A vCPU in translated code, until it is dropped.
#[derive(Debug)]
pub struct Inside<'a> {
    grace: &'a Grace,
    cpu: usize,
}

/// What a vCPU does after [`Inside::point`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "an exclusive step waits for ever for a vCPU that doesn't leave"]
pub enum Polled {
    /// Look at the request word again, and go on once it is 0.
    GoOn,
    /// An exclusive step waits: drop the [`Inside`] now, then [`Grace::park`].
    Leave,
}

/// The vCPUs that were in translated code when it was made, and haven't polled or left since.
#[derive(Debug)]
#[must_use = "nothing has waited yet"]
pub struct Waiting<'a> {
    grace: &'a Grace,
    left: Since,
}

/// The same for who keeps it beside the [`Grace`] and asks now and then. Each vCPU with its number then.
#[derive(Clone, Debug, Default)]
pub(crate) struct Since(Vec<(usize, u64)>);

/// Keeps every other vCPU out of translated code until it is dropped.
#[derive(Debug)]
pub struct Exclusive<'a> {
    claim: Claim<'a>,
}

/// An exclusive step on its way: [`Claim::take`], then [`Claim::done`], both until they are true. Gives up when dropped.
#[derive(Debug)]
pub struct Claim<'a> {
    grace: &'a Grace,
    cpu: Option<usize>,
    taken: bool,
    /// The vCPUs that were inside when it was taken.
    left: Vec<usize>,
}

/// After a sequentially consistent exchange. On x86-64 that is a locked instruction, which is a full fence
/// itself (SDM 9.2.3.9), and no compiler moves a load up across its acquire half.
fn fence_after_exchange() {
    #[cfg(not(target_arch = "x86_64"))]
    fence(SeqCst);
}

impl Grace {
    pub fn new(cpus: usize) -> Grace {
        Grace {
            cpus: (0..cpus).map(|_| Cpu::default()).collect(),
            stop: AtomicBool::new(false),
            sleepers: AtomicUsize::new(0),
            lock: Mutex::new(()),
            changed: Condvar::new(),
        }
    }

    /// `None` while an exclusive step waits or runs: [`Grace::park`], then try again.
    ///
    /// Once inside, the vCPU looks at its request word before it runs anything, as at a poll: whenever it has taken bits
    /// out of that word it says [`Inside::point`], or leaves.
    ///
    /// # Panics
    /// When `cpu` is inside already.
    pub fn enter(&self, cpu: usize) -> Option<Inside<'_>> {
        let inside = self.go_in(cpu);
        // Acquire, for what the step before it changed when it finds none now.
        if self.stop.load(Acquire) {
            return None;
        }
        if self.cpus[cpu].owed.load(Relaxed) {
            self.settle_debt(cpu);
        }
        Some(inside)
    }

    fn go_in(&self, cpu: usize) -> Inside<'_> {
        self.assert_outside(Some(cpu));
        let number = &self.cpus[cpu].number;
        number.swap(number.load(Relaxed) + 1, SeqCst);
        fence_after_exchange();
        Inside { grace: self, cpu }
    }

    #[cold]
    fn settle_debt(&self, cpu: usize) {
        let _lock = self.lock();
        self.cpus[cpu].owed.store(false, Relaxed);
        self.changed.notify_all();
    }

    /// Waits until the exclusive step is over.
    pub fn park(&self, cpu: usize) {
        self.assert_outside(Some(cpu));
        let mut waits = Timed::new(Wait::Parked);
        let mut lock = self.lock();
        while self.stop.load(Relaxed) {
            self.cpus[cpu].owed.store(true, Relaxed);
            waits.begin();
            lock = self.changed.wait(lock).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Notes who is in translated code now. `cpu` is the caller's, which is outside, or `None` on a thread that
    /// isn't a vCPU's.
    ///
    /// # Panics
    /// When `cpu` is inside: it would hold up whoever waits for it.
    pub fn start(&self, cpu: Option<usize>) -> Waiting<'_> {
        self.assert_outside(cpu);
        let mut left = self.now();
        // A thread can't be outside and in there.
        left.0.retain(|&(c, _)| Some(c) != cpu);
        Waiting { grace: self, left }
    }

    /// [`Grace::start`] for any thread, one whose vCPU is inside included: it doesn't wait.
    pub(crate) fn now(&self) -> Since {
        fence(SeqCst);
        let number = |c: usize| self.cpus[c].number.load(Acquire);
        Since((0..self.cpus.len()).map(|c| (c, number(c))).filter(|(_, n)| n % 2 == 1).collect())
    }

    /// Whether every one of them has polled or left. Doesn't wait.
    pub(crate) fn is_over(&self, since: &mut Since) -> bool {
        since.0.retain(|&(c, n)| self.cpus[c].number.load(Acquire) == n);
        since.0.is_empty()
    }

    /// Returns once it is. Somebody has poked each of them once.
    pub(crate) fn wait_since(&self, mut since: Since) {
        self.until(Timed::new(Wait::Grace), || self.is_over(&mut since));
    }

    /// Nothing to wait for.
    pub(crate) fn nobody(&self) -> Waiting<'_> {
        Waiting { grace: self, left: Since::default() }
    }

    /// Returns when every other vCPU has been outside, or polled, since the call. `poke` sets a vCPU's request word. It is
    /// called once for each vCPU that is waited for.
    pub fn wait(&self, cpu: Option<usize>, poke: &dyn Fn(usize)) {
        self.start(cpu).wait(poke);
    }

    /// Returns when every other vCPU is outside, and stays there. `cpu` as for [`Grace::start`]. `poke` is called once for
    /// each that is inside. Its next [`Inside::point`] tells it to leave.
    pub fn exclusive(&self, cpu: Option<usize>, poke: &dyn Fn(usize)) -> Exclusive<'_> {
        let mut claim = self.claim(cpu);
        let mut waits = Timed::new(Wait::Exclusive);
        let mut lock = self.lock();
        let mut turn_ends = None;
        loop {
            if self.stop.load(Relaxed) {
                turn_ends = None;
                waits.begin();
                lock = self.changed.wait(lock).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let now = Instant::now();
            let ends = *turn_ends.get_or_insert(now + TURN);
            if claim.take(&lock, now < ends) {
                break;
            }
            waits.begin();
            lock = self.changed.wait_timeout(lock, ends - now).unwrap_or_else(PoisonError::into_inner).0;
        }
        drop(lock);
        claim.look();
        claim.left.iter().for_each(|&c| poke(c));
        self.until(waits, || claim.done());
        Exclusive { claim }
    }

    fn claim(&self, cpu: Option<usize>) -> Claim<'_> {
        self.assert_outside(cpu);
        Claim { grace: self, cpu, taken: false, left: Vec::new() }
    }

    pub(crate) fn assert_outside(&self, cpu: Option<usize>) {
        if let Some(c) = cpu {
            assert!(self.cpus[c].number.load(Relaxed).is_multiple_of(2), "vCPU {c} is in translated code");
        }
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns once `done`, which a change of some vCPU's number makes true. `waits` begins when it isn't at once.
    fn until(&self, mut waits: Timed, mut done: impl FnMut() -> bool) {
        for _ in 0..SPINS {
            if done() {
                return;
            }
            waits.begin();
            std::hint::spin_loop();
        }
        let mut lock = self.lock();
        self.sleepers.fetch_add(1, Relaxed);
        // The numbers are loaded after this, and `moved` loads `sleepers` after it stored one: either it sees
        // the sleeper, and its notification waits for the lock, which `wait` gives up; or `done` sees the number.
        fence(SeqCst);
        while !done() {
            lock = self.changed.wait(lock).unwrap_or_else(PoisonError::into_inner);
        }
        self.sleepers.fetch_sub(1, Relaxed);
    }

    /// Adds `by` to the number of `cpu`, whose thread this is, and wakes who waits for that.
    fn moved(&self, cpu: usize, by: u64) {
        let number = &self.cpus[cpu].number;
        number.swap(number.load(Relaxed) + by, SeqCst);
        fence_after_exchange();
        if self.sleepers.load(Relaxed) != 0 {
            self.wake();
        }
    }

    #[cold]
    fn wake(&self) {
        drop(self.lock());
        self.changed.notify_all();
    }
}

impl Exclusive<'_> {
    /// The vCPU whose step it is goes in, alone. `None` for a thread that isn't a vCPU's.
    pub fn enter(&mut self) -> Option<Inside<'_>> {
        self.claim.cpu.map(|cpu| self.claim.grace.go_in(cpu))
    }
}

impl Inside<'_> {
    pub fn cpu(&self) -> usize {
        self.cpu
    }

    pub(crate) fn grace(&self) -> &Grace {
        self.grace
    }

    /// A poll was taken, and what the request bits asked for is done. Blocks found before it may be gone. Afterwards the vCPU
    /// leaves, if it is told to, or looks at its request word again: see the module's "A poll".
    pub fn point(&self) -> Polled {
        self.grace.moved(self.cpu, 2);
        // After the fence. Whoever found this poke's bit gets the answer that goes with it: `stop` was stored before the poke.
        if self.grace.stop.load(Relaxed) { Polled::Leave } else { Polled::GoOn }
    }
}

impl Drop for Inside<'_> {
    fn drop(&mut self) {
        self.grace.moved(self.cpu, 1);
    }
}

impl Waiting<'_> {
    /// Whether every one of them has polled or left. Doesn't wait.
    pub fn done(&mut self) -> bool {
        self.grace.is_over(&mut self.left)
    }

    /// The vCPUs still waited for. Who calls [`Waiting::done`] instead of [`Waiting::wait`] pokes each of them, once.
    pub fn left(&self) -> impl Iterator<Item = usize> {
        self.left.cpus()
    }

    pub fn wait(mut self, poke: &dyn Fn(usize)) {
        self.left().for_each(poke);
        self.grace.until(Timed::new(Wait::Grace), || self.done());
    }
}

impl Since {
    pub(crate) fn cpus(&self) -> impl Iterator<Item = usize> {
        self.0.iter().map(|&(c, _)| c)
    }
}

impl Claim<'_> {
    /// Keeps vCPUs from entering, unless another step does, or `patient` and one that was kept out by the last step
    /// hasn't been inside since: without that turn, vCPUs that take exclusive steps one after the other
    /// could keep a third out for ever.
    fn take(&mut self, _lock: &MutexGuard<'_, ()>, patient: bool) -> bool {
        let g = self.grace;
        let owed = |(c, cpu): (usize, &Cpu)| Some(c) != self.cpu && cpu.owed.load(Relaxed);
        if g.stop.load(Relaxed) || patient && g.cpus.iter().enumerate().any(owed) {
            return false;
        }
        g.cpus.iter().for_each(|c| c.owed.store(false, Relaxed));
        g.stop.store(true, Relaxed);
        self.taken = true;
        true
    }

    /// Notes who is inside. Whoever isn't sees `stop` when it enters.
    fn look(&mut self) {
        let Claim { grace, cpu, .. } = *self;
        fence(SeqCst);
        self.left = (0..grace.cpus.len()).filter(|&c| Some(c) != cpu).collect();
        self.done();
    }

    /// Whether every one of them has left. One that tries to enter counts as inside for a moment, and leaves.
    fn done(&mut self) -> bool {
        self.left.retain(|&c| self.grace.cpus[c].number.load(Acquire) % 2 == 1);
        self.left.is_empty()
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.taken {
            let _lock = self.grace.lock();
            self.grace.stop.store(false, Release);
            self.grace.changed.notify_all();
        }
    }
}

/// The steps of [`Grace::exclusive`] one at a time, for the Tear models (`tear/src/x86cache.rs`).
#[cfg(feature = "tear")]
impl<'a> Grace {
    pub fn start_claim(&'a self, cpu: Option<usize>) -> Claim<'a> {
        self.claim(cpu)
    }

    /// The bug the `x86-grace` model plants: `enter` without a look at the exclusive step.
    pub fn enter_unasked(&'a self, cpu: usize) -> Inside<'a> {
        self.go_in(cpu)
    }
}

#[cfg(feature = "tear")]
impl<'a> Claim<'a> {
    /// The first step. True when vCPUs are kept out from now on.
    pub fn try_take(&mut self, patient: bool) -> bool {
        let lock = self.grace.lock();
        let taken = self.take(&lock, patient);
        drop(lock);
        if taken {
            self.look();
        }
        taken
    }

    /// The vCPUs it still waits for, to poke.
    pub fn left(&self) -> &[usize] {
        &self.left
    }

    pub fn try_finish(mut self) -> Result<Exclusive<'a>, Claim<'a>> {
        if self.taken && self.done() { Ok(Exclusive { claim: self }) } else { Err(self) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{ROUNDS, both_missed};
    use std::sync::atomic::AtomicU32;

    const NOBODY: &dyn Fn(usize) = &|c| panic!("vCPU {c} was poked");

    #[test]
    fn whose_step_it_is_goes_in_alone() {
        let g = Grace::new(2);
        let mut step = g.exclusive(Some(0), NOBODY);
        let inside = step.enter().expect("a vCPU's step");
        assert_eq!(inside.cpu(), 0);
        assert!(g.enter(1).is_none(), "the step isn't over");
        let mut w = g.start(Some(1));
        assert!(!w.done(), "it is inside as any other");
        drop(inside);
        assert!(w.done());
        drop(step);
        drop(g.enter(1).expect("it is over"));
        assert!(g.exclusive(None, NOBODY).enter().is_none());
    }

    #[test]
    fn only_a_vcpu_that_is_inside_is_waited_for() {
        let g = Grace::new(3);
        // Halted or never started: outside.
        g.wait(None, NOBODY);
        g.wait(Some(0), NOBODY);
        let one = g.enter(1).expect("no step");
        let mut w = g.start(Some(0));
        assert_eq!((w.done(), w.left().collect::<Vec<_>>()), (false, vec![1]));
        assert_eq!(one.point(), Polled::GoOn);
        assert!(w.done(), "it polled");
        let mut w = g.start(Some(0));
        drop(one);
        // Inside again: that is after the wait began.
        let _one = g.enter(1).expect("no step");
        assert!(w.done(), "it was outside meanwhile");
    }

    #[test]
    fn an_exclusive_step_keeps_everyone_out() {
        let g = Grace::new(2);
        let step = g.exclusive(Some(0), NOBODY);
        assert!(g.enter(0).is_none() && g.enter(1).is_none());
        g.wait(Some(1), NOBODY);
        drop(step);
        g.park(1);
        assert!(g.enter(1).is_some() && g.enter(0).is_some());
    }

    #[test]
    fn a_poll_tells_a_vcpu_to_leave_for_an_exclusive_step() {
        let g = Grace::new(2);
        let inside = g.enter(0).expect("no step");
        let mut c = g.claim(Some(1));
        assert!(c.take(&g.lock(), true));
        c.look();
        assert_eq!(c.left, [0]);
        assert_eq!(inside.point(), Polled::Leave);
        assert!(!c.done(), "it is still inside");
        drop(inside);
        assert!(c.done());
        drop(c);
        assert_eq!(g.enter(0).expect("the step is over").point(), Polled::GoOn);
    }

    #[test]
    #[should_panic(expected = "vCPU 1 is in translated code")]
    fn who_waits_is_outside() {
        let g = Grace::new(2);
        let _inside = g.enter(1);
        g.wait(Some(1), NOBODY);
    }

    /// The step that a vCPU was kept out by ends, and another wants to begin: the vCPU goes first, or loses its
    /// turn when it doesn't come.
    #[test]
    fn who_was_kept_out_goes_first_but_not_for_ever() {
        let g = Grace::new(3);
        g.cpus[2].owed.store(true, Relaxed);
        let mut c = g.claim(Some(0));
        assert!(!c.take(&g.lock(), true));
        drop(g.enter(2));
        assert!(c.take(&g.lock(), true));
        drop(c);
        g.cpus[2].owed.store(true, Relaxed);
        let started = Instant::now();
        drop(g.exclusive(Some(0), NOBODY));
        assert!(started.elapsed() >= TURN);
        assert!(!g.cpus[2].owed.load(Relaxed));
        // Its own debt holds nobody up.
        g.cpus[0].owed.store(true, Relaxed);
        assert!(g.claim(Some(0)).take(&g.lock(), true));
    }

    /// Somebody takes a thing away and waits for who may use it, while a vCPU enters and looks for the thing.
    #[test]
    fn who_is_not_waited_for_sees_what_came_before_the_wait() {
        let g = Grace::new(1);
        let gone: Vec<AtomicBool> = (0..ROUNDS).map(|_| AtomicBool::new(false)).collect();
        let vcpu = |i: usize| {
            let inside = g.enter(0).expect("no step");
            (gone[i].load(Relaxed), inside)
        };
        let waiter = |i: usize| {
            gone[i].store(true, Relaxed);
            (g.start(None).left().next().is_some(), ())
        };
        assert_eq!(both_missed(vcpu, waiter), 0, "vCPUs used it after the wait");
    }

    /// The same, with a vCPU that is inside all the time, and polls: its look at the request word comes after `point`.
    #[test]
    fn a_wait_that_a_poll_ends_asked_for_nothing_the_vcpu_misses() {
        let g = Grace::new(1);
        let asked: Vec<AtomicBool> = (0..ROUNDS).map(|_| AtomicBool::new(false)).collect();
        let inside = g.enter(0).expect("no step");
        let vcpu = |i: usize| {
            assert_eq!(inside.point(), Polled::GoOn);
            (asked[i].load(Relaxed), ())
        };
        // Its number says how many polls there were.
        let waiter = |i: usize| {
            asked[i].store(true, Relaxed);
            (g.start(None).left.0[0].1 > 2 * i as u64 + 1, ())
        };
        assert_eq!(both_missed(vcpu, waiter), 0, "a poll ended a wait, and the vCPU missed what it was for");
    }

    #[test]
    fn who_enters_during_an_exclusive_step_is_seen_or_kept_out() {
        let g = Grace::new(1);
        let vcpu = |_| {
            let inside = g.enter(0);
            (inside.is_none(), inside)
        };
        let alone = |_| {
            let mut c = g.claim(None);
            assert!(c.take(&g.lock(), false));
            c.look();
            (!c.left.is_empty(), c)
        };
        assert_eq!(both_missed(vcpu, alone), 0, "vCPUs were inside during an exclusive step");
    }

    /// vCPUs that wait for each other, take exclusive steps, and use a tag that others take away. A lost wake or a
    /// deadlock hangs it.
    #[test]
    fn many_waiters_at_once() {
        const CPUS: usize = 4;
        let g = Grace::new(CPUS);
        let turns = if cfg!(debug_assertions) { 40_000 } else { 400_000 };
        let requests: Vec<AtomicBool> = (0..CPUS).map(|_| AtomicBool::new(false)).collect();
        let (tag, value) = (AtomicBool::new(false), AtomicU64::new(0));
        let (inside, writers) = (AtomicU32::new(0), Mutex::new(()));
        let through = AtomicUsize::new(0);
        let poke = |c: usize| requests[c].store(true, Relaxed);
        std::thread::scope(|s| {
            for cpu in 0..CPUS {
                let (g, requests, tag, value, inside, writers, poke) = (&g, &requests, &tag, &value, &inside, &writers, &poke);
                let through = &through;
                s.spawn(move || {
                    for turn in 0..turns {
                        match (turn + cpu * 7) % 50 {
                            0 => {
                                let _step = g.exclusive(Some(cpu), poke);
                                assert_eq!(inside.load(SeqCst), 0, "somebody runs beside an exclusive step");
                            }
                            1 => {
                                // One tag, so one at a time takes it away.
                                let _one = writers.lock().unwrap_or_else(PoisonError::into_inner);
                                tag.store(false, Relaxed);
                                g.wait(Some(cpu), poke);
                                let then = value.load(Relaxed);
                                std::hint::spin_loop();
                                assert_eq!(value.load(Relaxed), then, "a store used the tag after the wait");
                                tag.store(true, Release);
                            }
                            _ => {
                                let Some(here) = g.enter(cpu) else {
                                    g.park(cpu);
                                    continue;
                                };
                                inside.fetch_add(1, SeqCst);
                                // The first vCPU sometimes stays until it is told to leave, however often it is poked.
                                let stays = cpu == 0 && turn % 50 == 25;
                                let mut n = 0;
                                while n < turn % 9 || stays && through.load(Relaxed) < CPUS - 1 {
                                    n += 1;
                                    if tag.load(Relaxed) {
                                        value.fetch_add(1, Relaxed);
                                    }
                                    if requests[cpu].swap(false, Relaxed) && here.point() == Polled::Leave {
                                        break;
                                    }
                                }
                                inside.fetch_sub(1, SeqCst);
                            }
                        }
                    }
                    through.fetch_add(1, Relaxed);
                });
            }
        });
    }
}
