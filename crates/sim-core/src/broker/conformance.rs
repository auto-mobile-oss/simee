//! Conformance of `recovery::decide` to `docs/specs/BrokerLease.tla` (#2792). The spec's actions
//! (clients: lock, gate check plus journal intent, setter, record applied, acquire, force, crash;
//! expiry; the maintainer's claim, lock, revert, done and crash) are driven in random order against
//! a small model of one device, its lock and its journal. Every maintainer decision comes from
//! `recovery::decide`, so a change to it that breaks one of the spec's invariants fails here.
//! This ties the spec to the Rust without proving the code matches the model: the client side and
//! the store (what applies an `Action`) are the test's own transcription of the spec.

use super::recovery::{
    Action, DeviceRow, EntryState, IncidentKind, JournalEntry, LeaseRow, LeaseState, Liveness, MAX_RESUMES, ReleaseOutcome, ResumeOp,
    Snapshot, decide,
};
use proptest::prelude::*;

const CLIENTS: usize = 3;
/// Device-lock holders. `Some(Maint)` is the release's revert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lock {
    Free,
    Client(usize),
    Maint,
}

/// The spec's lease states for one device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum St {
    Free,
    Held,
    Lapsed,
    Releasing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pc {
    Idle,
    Locked,
    Checked,
    Written,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mpc {
    Idle,
    Claimed,
    Reverting,
}

#[derive(Clone, Debug)]
struct Entry {
    lid: u32,
    client: usize,
    n: u32,
    seq: u64,
    state: EntryState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Write {
    lid: u32,
    client: usize,
    n: u32,
    foreign: bool,
}

#[derive(Clone, Debug)]
struct World {
    st: St,
    owner: Option<usize>,
    lid: u32,
    resumes: u32,
    next_id: u32,
    lock: Lock,
    pc: [Pc; CLIENTS],
    adm: [u32; CLIENTS],
    calls: [u32; CLIENTS],
    dev: Vec<Write>,
    journal: Vec<Entry>,
    seq: u64,
    mpc: Mpc,
    released: Vec<u32>,
    /// Leases whose release hit the resume budget: the device is marked dirty, so their pending
    /// writes may stay (the design's "revert fails: device dirty" path).
    dirty: Vec<u32>,
    incidents: u32,
}

impl World {
    fn new() -> World {
        World {
            st: St::Free,
            owner: None,
            lid: 0,
            resumes: 0,
            next_id: 1,
            lock: Lock::Free,
            pc: [Pc::Idle; CLIENTS],
            adm: [0; CLIENTS],
            calls: [0; CLIENTS],
            dev: vec![],
            journal: vec![],
            seq: 0,
            mpc: Mpc::Idle,
            released: vec![],
            dirty: vec![],
            incidents: 0,
        }
    }

    fn pending(&self, lid: u32) -> impl Iterator<Item = &Entry> {
        self.journal.iter().filter(move |e| e.lid == lid && matches!(e.state, EntryState::Intent | EntryState::Applied))
    }

    fn snapshot(&self) -> Snapshot {
        let (state, liveness) = match self.st {
            St::Held => (LeaseState::Active, Liveness::Ttl { expires_at: u64::MAX }),
            St::Lapsed => (LeaseState::Active, Liveness::Ttl { expires_at: 0 }),
            St::Releasing => (LeaseState::Releasing, Liveness::Ttl { expires_at: 0 }),
            St::Free => unreachable!("no lease row"),
        };
        Snapshot {
            leases: vec![LeaseRow {
                id: format!("l{}", self.lid),
                device: "d".into(),
                state,
                liveness,
                op_holder_alive: false,
                resumes: self.resumes,
                outcome: ReleaseOutcome::OwnerLapsed,
                forced: false,
                rung: None,
                entries: self
                    .journal
                    .iter()
                    .filter(|e| e.lid == self.lid)
                    .map(|e| JournalEntry { seq: e.seq, state: e.state, persistent: true })
                    .collect(),
            }],
            devices: vec![DeviceRow {
                id: "d".into(),
                exists: true,
                booted: true,
                exited_unclean: false,
                broker_created: false,
                pool: None,
                session: None,
            }],
            runs: vec![],
        }
    }

    fn free(&mut self) {
        self.released.push(self.lid);
        self.st = St::Free;
        self.owner = None;
        self.lid = 0;
        self.resumes = 0;
        self.mpc = Mpc::Idle;
    }

    /// One spec action; a disabled action does nothing.
    fn step(&mut self, op: u8, c: usize) {
        let held_by = self.st == St::Held && self.owner == Some(c);
        match op {
            // Acquire: a plain acquire takes the device lock (finding 1), so it waits for in-flight calls.
            0 if self.pc[c] == Pc::Idle && self.st == St::Free && self.lock == Lock::Free => {
                self.start_lease(c);
            }
            // Force: under the device lock, revert the old holder's journal, then hand over.
            1 if self.pc[c] == Pc::Idle && self.st == St::Held && self.owner != Some(c) && self.lock == Lock::Free => {
                let old = self.lid;
                self.dev.retain(|w| w.lid != old);
                for e in self.journal.iter_mut().filter(|e| e.lid == old && matches!(e.state, EntryState::Intent | EntryState::Applied)) {
                    e.state = EntryState::Reverted;
                }
                self.released.push(old);
                self.start_lease(c);
            }
            2 if self.pc[c] == Pc::Idle && self.calls[c] < 4 && self.lock == Lock::Free => {
                self.lock = Lock::Client(c);
                self.pc[c] = Pc::Locked;
                self.calls[c] += 1;
            }
            // The gate: one transaction, the check and the journal intent.
            3 if self.pc[c] == Pc::Locked => {
                if held_by {
                    self.adm[c] = self.lid;
                    self.seq += 1;
                    self.journal.push(Entry { lid: self.lid, client: c, n: self.calls[c], seq: self.seq, state: EntryState::Intent });
                    self.pc[c] = Pc::Checked;
                } else if self.st == St::Free {
                    self.adm[c] = 0;
                    self.pc[c] = Pc::Checked;
                } else {
                    self.pc[c] = Pc::Idle;
                    self.lock = Lock::Free;
                }
            }
            // The setter, no transaction open.
            4 if self.pc[c] == Pc::Checked => {
                let foreign = self.adm[c] == 0 && self.st != St::Free;
                self.dev.push(Write { lid: self.adm[c], client: c, n: self.calls[c], foreign });
                self.pc[c] = Pc::Written;
            }
            5 if self.pc[c] == Pc::Written => {
                let (lid, n) = (self.adm[c], self.calls[c]);
                for e in self.journal.iter_mut().filter(|e| e.lid == lid && e.client == c && e.n == n && e.state == EntryState::Intent) {
                    e.state = EntryState::Applied;
                }
                self.pc[c] = Pc::Idle;
                self.lock = Lock::Free;
            }
            // The process dies anywhere: the kernel drops its lock; a connection lease's holder is gone.
            6 if self.pc[c] != Pc::Idle || held_by => {
                self.pc[c] = Pc::Idle;
                if self.lock == Lock::Client(c) {
                    self.lock = Lock::Free;
                }
                if held_by {
                    self.st = St::Lapsed;
                }
            }
            7 if self.st == St::Held => self.st = St::Lapsed,
            8 => self.maintainer_pass(),
            9 => self.maintainer_step(),
            10 if self.mpc != Mpc::Idle => {
                self.mpc = Mpc::Idle;
                if self.lock == Lock::Maint {
                    self.lock = Lock::Free;
                }
            }
            _ => {}
        }
    }

    fn start_lease(&mut self, c: usize) {
        self.lid = self.next_id;
        self.next_id += 1;
        self.owner = Some(c);
        self.st = St::Held;
        self.resumes = 0;
    }

    /// The maintainer's pass: what `decide` says about the lease row, applied as the store would.
    fn maintainer_pass(&mut self) {
        if self.mpc != Mpc::Idle || self.st == St::Free {
            return;
        }
        let acts = decide(&self.snapshot(), 1);
        let before = self.st;
        match (before, acts.as_slice()) {
            (St::Held, a) => assert!(a.is_empty(), "a live lease is left alone: {a:?}"),
            (St::Lapsed, [Action::BeginRelease { outcome: ReleaseOutcome::OwnerLapsed, .. }]) => {
                self.st = St::Releasing;
                self.resumes = 0;
                self.mpc = Mpc::Claimed;
            }
            (St::Releasing, [Action::Resume { op: ResumeOp::RevertFrom { seq }, .. }]) => {
                let newest = self.pending(self.lid).map(|e| e.seq).max();
                assert_eq!(Some(*seq), newest, "a resume continues from the newest pending entry");
                self.resumes += 1;
                self.mpc = Mpc::Claimed;
            }
            (St::Releasing, [Action::FinishRelease { .. }, Action::HealthCheck { .. }]) => {
                assert!(self.pending(self.lid).next().is_none(), "nothing pending when it finishes clean");
                self.free();
            }
            (St::Releasing, [Action::MarkDirty { .. }, Action::Incident { kind, .. }, Action::FinishRelease { .. }]) => {
                assert_eq!((*kind, self.resumes), (IncidentKind::ResumeBudget, MAX_RESUMES), "dirty only on an exhausted budget");
                self.dirty.push(self.lid);
                self.incidents += 1;
                self.free();
            }
            (s, a) => panic!("unexpected decision for {s:?}: {a:?}"),
        }
    }

    /// The claimant's next step: take the device lock, revert one entry, or finish.
    fn maintainer_step(&mut self) {
        match self.mpc {
            Mpc::Claimed if self.lock == Lock::Free => {
                self.lock = Lock::Maint;
                self.mpc = Mpc::Reverting;
            }
            Mpc::Reverting => {
                let lid = self.lid;
                let newest = self.pending(lid).max_by_key(|e| e.seq).map(|e| (e.seq, e.client, e.n));
                if let Some((seq, client, n)) = newest {
                    self.dev.retain(|w| !(w.lid == lid && w.client == client && w.n == n));
                    self.journal.iter_mut().find(|e| e.seq == seq).expect("entry").state = EntryState::Reverted;
                } else {
                    self.lock = Lock::Free;
                    self.free();
                }
            }
            _ => {}
        }
    }

    fn check(&self, prev: &World) {
        // RevertComplete: a released lease leaves none of its writes on the device (unless the
        // device was marked dirty by an exhausted resume budget).
        for w in &self.dev {
            assert!(!self.released.contains(&w.lid) || self.dirty.contains(&w.lid), "RevertComplete: {w:?} outlived its release");
            // NoForeignWrite: no unjournaled write lands on a device someone holds.
            assert!(!w.foreign, "NoForeignWrite: {w:?}");
        }
        // NoRevive: a lapsed lease is never revived.
        if matches!(prev.st, St::Lapsed | St::Releasing) && prev.lid == self.lid {
            assert!(matches!(self.st, St::Lapsed | St::Releasing | St::Free), "NoRevive: {:?} -> {:?}", prev.st, self.st);
        }
        assert!(self.resumes <= MAX_RESUMES, "the resume budget bounds the count");
        if self.lock == Lock::Maint {
            assert_eq!(self.st, St::Releasing, "only a claimed release holds the lock as the maintainer");
        }
        assert!(self.dev.iter().all(|w| w.lid == 0 || w.lid < self.next_id));
    }
}

proptest! {
    /// Random sequences of the spec's actions keep every invariant after each step.
    #[test]
    fn spec_invariants_hold_over_random_action_sequences(steps in prop::collection::vec((0u8..11, 0usize..CLIENTS), 0..300)) {
        let mut w = World::new();
        for (op, c) in steps {
            let prev = w.clone();
            w.step(op, c);
            w.check(&prev);
        }
    }

    /// The spec's finding 2: a revert that kills its process every time still ends. The claim,
    /// crash, claim loop stops at the budget, marks the device dirty and records one incident.
    #[test]
    fn a_release_that_keeps_dying_ends_at_the_resume_budget(calls in 1u32..6) {
        let mut w = World::new();
        w.step(0, 0);
        for _ in 0..calls {
            w.step(2, 0);
            w.step(3, 0);
            w.step(4, 0);
            w.step(5, 0);
        }
        w.step(7, 0);
        let mut passes = 0;
        while w.st != St::Free {
            let prev = w.clone();
            w.step(8, 0); // claim or resume
            w.check(&prev);
            w.step(10, 0); // the maintainer dies before reverting anything
            passes += 1;
            prop_assert!(passes <= MAX_RESUMES + 2, "still releasing after {passes} passes");
        }
        prop_assert_eq!(w.incidents, 1);
        prop_assert_eq!(w.dirty.len(), 1);
        prop_assert_eq!(w.lock, Lock::Free);
    }

    /// With a maintainer that only crashes finitely often, a lapsed lease is cleanly released
    /// and no write of it is left (`ReleasedIfMaintainerRecovers`).
    #[test]
    fn a_recovering_maintainer_releases_cleanly(calls in 0u32..4, crashes in 0u32..MAX_RESUMES) {
        let mut w = World::new();
        w.step(0, 1);
        for _ in 0..calls {
            w.step(2, 1);
            w.step(3, 1);
            w.step(4, 1);
            w.step(5, 1);
        }
        w.step(7, 0);
        w.step(8, 0);
        for _ in 0..crashes {
            w.step(9, 0);
            w.step(10, 0);
            w.step(8, 0);
        }
        let mut guard = 0;
        while w.st != St::Free {
            w.step(9, 0);
            guard += 1;
            prop_assert!(guard < 50);
        }
        prop_assert!(w.dev.is_empty() && w.dirty.is_empty() && w.incidents == 0);
        prop_assert_eq!(w.lock, Lock::Free);
    }
}

/// The seeded gap: without the device lock on acquire, the model's own `NoForeignWrite` fails, so
/// the harness can tell a violation from a pass (the spec's `BrokerLeaseAcquireNoLock.cfg`).
#[test]
fn an_acquire_that_skips_the_device_lock_lets_a_foreign_write_land() {
    let mut w = World::new();
    w.step(2, 0); // A locks
    w.step(3, 0); // A passes the gate on the unleased device
    w.start_lease(1); // B acquires without taking the lock
    w.step(4, 0); // A's setter lands
    assert!(w.dev.iter().any(|x| x.foreign));
}
