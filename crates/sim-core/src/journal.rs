//! The mutation journal (#2462): what a setter on a leased device replaced, kept so the lease's
//! end (or `journal_revert`) can put it back. Pure state: `sim-api` reads each prior from the
//! device before a setter runs, records it here, and carries out the plan this module makes.
//!
//! - One entry per `(device, owner, kind, key)`: the first write wins the prior, so a second change
//!   to the same setting keeps what the device had before the first. Later writes only move
//!   `applied`, the value the device read back after the setter.
//! - Revert runs newest first, and compares before it writes ([`decide`]): a current value equal
//!   to `applied` is ours and gets the prior back; one equal to the prior is already back; anything
//!   else was changed by someone else since, so it is left alone and reported (`diverged`).
//! - An entry that settles while another owner's newer open entry covers the same setting isn't
//!   judged against the device ([`Journal::supersede`]): the newer entry inherits its prior, so the
//!   change is undone when the newer one is. That holds only when the newer prior is the older
//!   `applied` (nothing outside the journal wrote in between); otherwise the older is `diverged`.
//! - A prior the device couldn't be asked for ([`Prior::Unobservable`]) can't be reverted. It is
//!   `abandoned` at once, with the reason.
//! - A revert that fails is retried with a growing delay, [`MAX_ATTEMPTS`] times in all; then the
//!   entry is `abandoned` (terminal, reported by `journal`) and nothing retries it.
//! - Finished entries (reverted, diverged, abandoned) are pruned past [`MAX_FINISHED`], oldest
//!   first; an open entry is never dropped.
//! - Priors can hold user data, so [`Entry::to_json`] redacts them unless asked to reveal.

use serde_json::{Value, json};

/// How many times a failing revert is tried before the entry is abandoned.
pub const MAX_ATTEMPTS: u32 = 5;
/// The delay after a failed revert, doubled for each failure so far (milliseconds).
pub const BACKOFF_MS: u64 = 2_000;
/// How many finished entries the journal keeps.
pub const MAX_FINISHED: usize = 256;

/// What the device had before a setter: a value, nothing at all, or something that couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prior {
    Value(String),
    Absent,
    /// Why the device couldn't say.
    Unobservable(String),
}

impl Prior {
    /// The prior a reader's answer makes: `None` is a setting that isn't there.
    pub fn from_read(read: Option<String>) -> Prior {
        read.map_or(Prior::Absent, Prior::Value)
    }

    fn to_json(&self) -> Value {
        match self {
            Prior::Value(v) => json!({"value": v}),
            Prior::Absent => json!({"absent": true}),
            Prior::Unobservable(why) => json!({"unobservable": why}),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Changed, and not yet put back.
    Applied,
    Reverted,
    /// Someone else changed it since: left alone.
    Diverged,
    RevertFailed,
    /// Can't be put back (an unknown prior, or the retries ran out): left as it is.
    Abandoned,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Applied => "applied",
            State::Reverted => "reverted",
            State::Diverged => "diverged",
            State::RevertFailed => "revert_failed",
            State::Abandoned => "abandoned",
        }
    }

    /// Whether a revert still has this entry to do.
    pub fn open(self) -> bool {
        matches!(self, State::Applied | State::RevertFailed)
    }

    /// Whether the entry is done for good.
    pub fn finished(self) -> bool {
        matches!(self, State::Reverted | State::Diverged | State::Abandoned)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// The order the entries were first recorded in; revert goes from the highest down.
    pub seq: u64,
    pub device: String,
    /// The lease holder who made the change.
    pub owner: String,
    /// The setter's key space: `setting:<namespace>:<key>`.
    pub kind: String,
    pub key: String,
    pub method: String,
    /// The path the setter ran on (`native` or `stock`); a revert tries it first.
    pub backend_used: Option<String>,
    pub prior: Prior,
    /// The value the device read back after the last change (`None`: the setting was deleted).
    pub applied: Option<String>,
    pub state: State,
    /// How many reverts of this entry failed.
    pub attempts: u32,
    /// The earliest time (the caller's clock, milliseconds) the next retry may run.
    pub retry_at_ms: u64,
    /// What the revert needs to address the setting again (its method's own parameters).
    pub target: Value,
}

impl Entry {
    /// The entry as `journal` lists it. `prior` and `applied` carry user data and are redacted
    /// (`{redacted: true}`) unless `reveal`.
    pub fn to_json(&self, reveal: bool) -> Value {
        let hidden = || json!({"redacted": true});
        json!({
            "seq": self.seq, "owner": self.owner, "kind": self.kind, "key": self.key, "method": self.method,
            "backend_used": self.backend_used, "state": self.state.name(), "attempts": self.attempts,
            "prior": if reveal { self.prior.to_json() } else { hidden() },
            "applied": if reveal { Prior::from_read(self.applied.clone()).to_json() } else { hidden() },
        })
    }
}

/// What a revert does for one entry, given the value the device has now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Put this prior back (`None`: delete the setting).
    Write(Option<String>),
    /// Already as it was.
    AlreadyBack,
    /// Changed by someone else since.
    Diverged,
    /// The prior is unknown.
    Unrevertable(String),
}

/// Compares before it writes: see the module docs.
pub fn decide(entry: &Entry, current: Option<&str>) -> Decision {
    let prior = match &entry.prior {
        Prior::Value(v) => Some(v.as_str()),
        Prior::Absent => None,
        Prior::Unobservable(why) => return Decision::Unrevertable(why.clone()),
    };
    if current == prior {
        Decision::AlreadyBack
    } else if current == entry.applied.as_deref() {
        Decision::Write(prior.map(str::to_owned))
    } else {
        Decision::Diverged
    }
}

/// What [`Journal::supersede`] did; the seq is the newer entry's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Superseded {
    /// The newer entry took this one's prior; nothing was written.
    HandedDown(u64),
    /// Something outside the journal wrote in between: this entry is left alone.
    Diverged(u64),
}

/// Every device's entries.
#[derive(Default)]
pub struct Journal {
    next: u64,
    entries: Vec<Entry>,
}

/// A change to record: what the setter replaced and what the device read back.
pub struct Change<'a> {
    pub device: &'a str,
    pub owner: &'a str,
    pub kind: &'a str,
    pub key: &'a str,
    pub method: &'a str,
    pub backend_used: Option<&'a str>,
    pub prior: Prior,
    pub applied: Option<String>,
    pub target: Value,
}

impl Journal {
    pub const fn new() -> Journal {
        Journal { next: 1, entries: Vec::new() }
    }

    /// Records `change`. An open entry for the same setting keeps its prior (the first wins) and
    /// takes the new `applied`; otherwise a new entry starts, after any already put back.
    pub fn record(&mut self, change: Change<'_>) -> u64 {
        let same = |e: &&mut Entry| {
            e.state.open() && e.device == change.device && e.owner == change.owner && e.kind == change.kind && e.key == change.key
        };
        if let Some(e) = self.entries.iter_mut().find(same) {
            e.applied = change.applied;
            e.backend_used = change.backend_used.map(str::to_owned).or(e.backend_used.take());
            return e.seq;
        }
        let seq = self.next.max(1);
        self.next = seq + 1;
        self.entries.push(Entry {
            seq,
            device: change.device.to_owned(),
            owner: change.owner.to_owned(),
            kind: change.kind.to_owned(),
            key: change.key.to_owned(),
            method: change.method.to_owned(),
            backend_used: change.backend_used.map(str::to_owned),
            prior: change.prior,
            applied: change.applied,
            state: State::Applied,
            attempts: 0,
            retry_at_ms: 0,
            target: change.target,
        });
        self.prune(MAX_FINISHED);
        seq
    }

    /// The entries on `device`, oldest first.
    pub fn entries(&self, device: &str) -> Vec<Entry> {
        self.entries.iter().filter(|e| e.device == device).cloned().collect()
    }

    /// What a revert on `device` has to do, newest first: the open entries after `after_seq`
    /// (`None`: all), of `owner` only when one is named. With `now_ms` (a lease's end, retrying) an
    /// entry still inside its backoff waits; with `None` (asked for) the backoff doesn't apply and
    /// an abandoned entry is tried once more.
    pub fn plan(&self, device: &str, owner: Option<&str>, after_seq: Option<u64>, now_ms: Option<u64>) -> Vec<Entry> {
        let due = |e: &Entry| match now_ms {
            Some(now) => e.state.open() && e.retry_at_ms <= now,
            None => e.state.open() || e.state == State::Abandoned,
        };
        let mut out: Vec<Entry> = self
            .entries
            .iter()
            .filter(|e| e.device == device && due(e))
            .filter(|e| owner.is_none_or(|o| e.owner == o) && after_seq.is_none_or(|s| e.seq > s))
            .cloned()
            .collect();
        out.reverse();
        out
    }

    /// The devices with an open entry of an owner other than `holder`: the changes of a lease that
    /// ended (`holder` is the device's current one, if any).
    pub fn lapsed(&self, holder: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for e in self.entries.iter().filter(|e| e.state.open()) {
            if holder(&e.device).as_deref() != Some(e.owner.as_str()) && !out.iter().any(|(d, o)| *d == e.device && *o == e.owner) {
                out.push((e.device.clone(), e.owner.clone()));
            }
        }
        out
    }

    pub fn mark(&mut self, seq: u64, state: State) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.seq == seq) {
            e.state = state;
        }
        self.prune(MAX_FINISHED);
    }

    /// A revert of `seq` failed at `now_ms`: the entry waits `BACKOFF_MS` doubled per failure,
    /// and is abandoned after [`MAX_ATTEMPTS`]. Answers the state it is in now.
    pub fn failed(&mut self, seq: u64, now_ms: u64) -> State {
        let Some(e) = self.entries.iter_mut().find(|e| e.seq == seq) else { return State::Abandoned };
        e.attempts += 1;
        if e.attempts >= MAX_ATTEMPTS {
            e.state = State::Abandoned;
        } else {
            e.state = State::RevertFailed;
            e.retry_at_ms = now_ms.saturating_add(BACKOFF_MS << (e.attempts - 1));
        }
        let state = e.state;
        self.prune(MAX_FINISHED);
        state
    }

    /// Settles entry `seq` against a newer open entry of another owner on the same setting, if one
    /// exists (`None`: none does, so judge the entry against the device with [`decide`]). When the
    /// newer entry's prior is this entry's `applied`, it takes this entry's prior and this entry is
    /// `reverted`; otherwise something else wrote in between (or a prior is unknown) and this entry
    /// is `diverged`, the newer keeping its own prior. An entry with an unobservable prior is left
    /// to `decide`, which abandons it.
    pub fn supersede(&mut self, seq: u64) -> Option<Superseded> {
        let old = self.entries.iter().find(|e| e.seq == seq)?.clone();
        if !old.state.open() || matches!(old.prior, Prior::Unobservable(_)) {
            return None;
        }
        let newer = self
            .entries
            .iter_mut()
            .filter(|e| {
                e.state.open() && e.seq > seq && e.device == old.device && e.kind == old.kind && e.key == old.key && e.owner != old.owner
            })
            .min_by_key(|e| e.seq)?;
        let outcome = if newer.prior == Prior::from_read(old.applied.clone()) {
            newer.prior = old.prior;
            Superseded::HandedDown(newer.seq)
        } else {
            Superseded::Diverged(newer.seq)
        };
        self.mark(seq, if matches!(outcome, Superseded::HandedDown(_)) { State::Reverted } else { State::Diverged });
        Some(outcome)
    }

    /// Keeps at most `cap` finished entries, dropping the oldest; open entries stay.
    pub fn prune(&mut self, cap: usize) {
        let over = self.entries.iter().filter(|e| e.state.finished()).count().saturating_sub(cap);
        let mut drop = over;
        self.entries.retain(|e| {
            let gone = drop > 0 && e.state.finished();
            if gone {
                drop -= 1;
            }
            !gone
        });
    }

    /// Drops every entry of `owner` on `device`, open or not: the device is gone, and there is
    /// nothing to put back. Answers how many.
    pub fn forget_device(&mut self, device: &str, owner: &str) -> usize {
        let before = self.entries.len();
        self.entries.retain(|e| e.device != device || e.owner != owner);
        before - self.entries.len()
    }

    /// Forgets the entries of `owner` on `device` that were put back or left alone: a lease's end
    /// reports them once. An abandoned one stays, for `journal` to show.
    pub fn forget_closed(&mut self, device: &str, owner: &str) {
        self.entries.retain(|e| e.state.open() || e.state == State::Abandoned || e.device != device || e.owner != owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change<'a>(key: &'a str, prior: Prior, applied: Option<&str>) -> Change<'a> {
        Change {
            device: "d1",
            owner: "alice",
            kind: "setting:global:k",
            key,
            method: "settings",
            backend_used: Some("native"),
            prior,
            applied: applied.map(str::to_owned),
            target: json!({}),
        }
    }

    #[test]
    fn the_first_prior_wins_and_applied_follows_the_last_change() {
        let mut j = Journal::new();
        let a = j.record(change("k", Prior::Value("1".into()), Some("2")));
        let b = j.record(change("k", Prior::Value("2".into()), Some("3")));
        assert_eq!(a, b, "one entry per setting");
        let e = &j.entries("d1")[0];
        assert_eq!((&e.prior, e.applied.as_deref()), (&Prior::Value("1".into()), Some("3")));
    }

    #[test]
    fn a_plan_runs_newest_first_after_a_point_and_for_one_owner() {
        let mut j = Journal::new();
        for k in ["a", "b", "c"] {
            j.record(change(k, Prior::Absent, Some("x")));
        }
        let keys = |p: Vec<Entry>| p.into_iter().map(|e| e.key).collect::<Vec<_>>();
        assert_eq!(keys(j.plan("d1", None, None, None)), ["c", "b", "a"]);
        assert_eq!(keys(j.plan("d1", None, Some(1), None)), ["c", "b"]);
        assert!(j.plan("d1", Some("bob"), None, None).is_empty());
        assert!(j.plan("d2", None, None, None).is_empty());
        j.mark(3, State::Reverted);
        assert_eq!(keys(j.plan("d1", None, None, None)), ["b", "a"], "a put-back entry is done");
    }

    #[test]
    fn a_reverted_setting_starts_a_new_entry_on_its_next_change() {
        let mut j = Journal::new();
        let first = j.record(change("k", Prior::Value("1".into()), Some("2")));
        j.mark(first, State::Reverted);
        let second = j.record(change("k", Prior::Value("1".into()), Some("5")));
        assert_ne!(first, second);
    }

    #[test]
    fn revert_compares_before_it_writes() {
        let mut j = Journal::new();
        j.record(change("k", Prior::Value("1".into()), Some("2")));
        let e = j.entries("d1").remove(0);
        assert_eq!(decide(&e, Some("2")), Decision::Write(Some("1".into())));
        assert_eq!(decide(&e, Some("1")), Decision::AlreadyBack);
        assert_eq!(decide(&e, Some("9")), Decision::Diverged, "someone else's change stays");
        assert_eq!(decide(&e, None), Decision::Diverged);
        j.record(change("n", Prior::Absent, Some("v")));
        let n = j.entries("d1").remove(1);
        assert_eq!(decide(&n, Some("v")), Decision::Write(None), "an absent prior deletes");
        assert_eq!(decide(&n, None), Decision::AlreadyBack);
        j.record(change("u", Prior::Unobservable("no reader".into()), Some("v")));
        let u = j.entries("d1").remove(2);
        assert_eq!(decide(&u, Some("v")), Decision::Unrevertable("no reader".into()));
    }

    fn by(owner: &'static str, prior: Prior, applied: Option<&str>) -> Change<'static> {
        Change { owner, ..change("k", prior, applied) }
    }

    fn prior_of(j: &Journal, seq: u64) -> Prior {
        j.entries("d1").into_iter().find(|e| e.seq == seq).expect("entry").prior
    }

    #[test]
    fn a_deleted_setting_the_next_holder_set_back_is_handed_down() {
        let mut j = Journal::new();
        let a = j.record(by("alice", Prior::Value("0".into()), None));
        let b = j.record(by("bob", Prior::Absent, Some("0")));
        assert_eq!(j.supersede(a), Some(Superseded::HandedDown(b)));
        assert_eq!(prior_of(&j, b), Prior::Value("0".into()), "bob's revert puts alice's value back");
        assert_eq!(j.entries("d1")[0].state, State::Reverted);
    }

    #[test]
    fn a_changed_setting_the_next_holder_changed_again_is_handed_down() {
        let mut j = Journal::new();
        let a = j.record(by("alice", Prior::Value("1".into()), Some("2")));
        let b = j.record(by("bob", Prior::Value("2".into()), Some("3")));
        assert_eq!(j.supersede(a), Some(Superseded::HandedDown(b)));
        assert_eq!(prior_of(&j, b), Prior::Value("1".into()));
    }

    #[test]
    fn an_older_entry_with_no_newer_one_is_judged_on_the_device() {
        let mut j = Journal::new();
        let a = j.record(by("alice", Prior::Value("1".into()), Some("2")));
        j.record(Change { key: "other", ..by("bob", Prior::Value("2".into()), Some("3")) });
        assert_eq!(j.supersede(a), None, "another setting");
        let c = j.record(by("bob", Prior::Value("2".into()), Some("3")));
        j.mark(c, State::Reverted);
        assert_eq!(j.supersede(a), None, "the newer one is already put back");
        assert_eq!(j.supersede(99), None);
    }

    #[test]
    fn an_outside_write_in_between_leaves_the_older_entry_diverged() {
        let mut j = Journal::new();
        let a = j.record(by("alice", Prior::Value("1".into()), Some("2")));
        let b = j.record(by("bob", Prior::Value("5".into()), Some("3")));
        assert_eq!(j.supersede(a), Some(Superseded::Diverged(b)));
        assert_eq!(prior_of(&j, b), Prior::Value("5".into()), "bob keeps his own prior");
        assert_eq!(j.entries("d1")[0].state, State::Diverged);
    }

    #[test]
    fn three_stacked_owners_hand_down_in_either_order() {
        for oldest_first in [true, false] {
            let mut j = Journal::new();
            let a = j.record(by("alice", Prior::Value("1".into()), Some("2")));
            let b = j.record(by("bob", Prior::Value("2".into()), Some("3")));
            let c = j.record(by("carol", Prior::Value("3".into()), Some("4")));
            if oldest_first {
                assert_eq!(j.supersede(a), Some(Superseded::HandedDown(b)));
                assert_eq!(j.supersede(b), Some(Superseded::HandedDown(c)));
            } else {
                assert_eq!(j.supersede(b), Some(Superseded::HandedDown(c)));
                assert_eq!(j.supersede(a), Some(Superseded::HandedDown(c)));
            }
            assert_eq!(prior_of(&j, c), Prior::Value("1".into()), "carol's revert restores alice's prior");
        }
    }

    #[test]
    fn an_unobservable_prior_is_not_handed_down() {
        let mut j = Journal::new();
        let a = j.record(by("alice", Prior::Unobservable("blind".into()), Some("2")));
        j.record(by("bob", Prior::Value("2".into()), Some("3")));
        assert_eq!(j.supersede(a), None, "decide abandons it");
        let mut j = Journal::new();
        let a = j.record(by("alice", Prior::Value("1".into()), Some("2")));
        let b = j.record(by("bob", Prior::Unobservable("blind".into()), Some("3")));
        assert_eq!(j.supersede(a), Some(Superseded::Diverged(b)));
        assert!(matches!(prior_of(&j, b), Prior::Unobservable(_)));
    }

    #[test]
    fn values_are_redacted_unless_revealed() {
        let mut j = Journal::new();
        j.record(change("k", Prior::Value("secret".into()), Some("other")));
        let e = j.entries("d1").remove(0);
        assert!(!e.to_json(false).to_string().contains("secret"));
        assert_eq!(e.to_json(true)["prior"], json!({"value": "secret"}));
        assert_eq!(e.to_json(false)["state"], "applied");
    }

    #[test]
    fn lapsed_owners_are_those_that_no_longer_hold_the_device() {
        let mut j = Journal::new();
        j.record(change("k", Prior::Absent, Some("x")));
        assert!(j.lapsed(|_| Some("alice".into())).is_empty());
        assert_eq!(j.lapsed(|_| Some("bob".into())), [("d1".to_owned(), "alice".to_owned())]);
        assert_eq!(j.lapsed(|_| None).len(), 1);
    }

    #[test]
    fn forgetting_keeps_open_entries() {
        let mut j = Journal::new();
        let a = j.record(change("a", Prior::Absent, Some("x")));
        j.record(change("b", Prior::Absent, Some("x")));
        j.mark(a, State::Reverted);
        let c = j.record(change("c", Prior::Absent, Some("x")));
        j.mark(c, State::Abandoned);
        j.forget_closed("d1", "alice");
        assert_eq!(j.entries("d1").len(), 2, "the open one and the abandoned one");
    }

    #[test]
    fn a_failing_revert_backs_off_then_is_abandoned_and_stops_being_planned() {
        let mut j = Journal::new();
        let seq = j.record(change("k", Prior::Value("1".into()), Some("2")));
        assert_eq!(j.failed(seq, 1_000), State::RevertFailed);
        assert!(j.plan("d1", None, None, Some(1_000)).is_empty(), "inside its backoff");
        assert_eq!(j.plan("d1", None, None, Some(1_000 + BACKOFF_MS)).len(), 1, "due after it");
        let mut now = 1_000;
        for _ in 1..MAX_ATTEMPTS - 1 {
            now += 1_000_000;
            assert_eq!(j.failed(seq, now), State::RevertFailed);
        }
        assert_eq!(j.failed(seq, now), State::Abandoned, "the last attempt ends it");
        assert!(j.plan("d1", None, None, Some(u64::MAX)).is_empty(), "no retry once abandoned");
        assert!(j.lapsed(|_| None).is_empty(), "nothing waits on it any more");
        assert_eq!(j.plan("d1", None, None, None).len(), 1, "asking for a revert tries it once more");
        assert_eq!(j.entries("d1")[0].to_json(false)["state"], "abandoned");
    }

    #[test]
    fn the_backoff_doubles() {
        let mut j = Journal::new();
        let seq = j.record(change("k", Prior::Absent, Some("2")));
        j.failed(seq, 0);
        assert_eq!(j.entries("d1")[0].retry_at_ms, BACKOFF_MS);
        j.failed(seq, 0);
        assert_eq!(j.entries("d1")[0].retry_at_ms, 2 * BACKOFF_MS);
    }

    #[test]
    fn finished_entries_are_pruned_oldest_first_and_open_ones_stay() {
        let mut j = Journal::new();
        let open = j.record(change("open", Prior::Absent, Some("x")));
        for n in 0..6 {
            let s = j.record(change(&format!("k{n}"), Prior::Absent, Some("x")));
            j.mark(s, if n % 2 == 0 { State::Reverted } else { State::Diverged });
        }
        j.prune(2);
        let keys: Vec<String> = j.entries("d1").into_iter().map(|e| e.key).collect();
        assert_eq!(keys, ["open", "k4", "k5"], "the two newest finished, and the open one");
        assert_eq!(j.entries("d1")[0].seq, open);
        let abandoned = j.record(change("gone", Prior::Absent, Some("x")));
        j.mark(abandoned, State::Abandoned);
        j.prune(0);
        assert_eq!(j.entries("d1").len(), 1, "abandoned entries are finished too");
    }

    #[test]
    fn the_cap_holds_while_recording() {
        let mut j = Journal::new();
        for n in 0..MAX_FINISHED + 20 {
            let s = j.record(change(&format!("k{n}"), Prior::Absent, Some("x")));
            j.mark(s, State::Reverted);
        }
        assert_eq!(j.entries("d1").len(), MAX_FINISHED);
    }

    #[test]
    fn a_gone_device_drops_its_owners_entries() {
        let mut j = Journal::new();
        j.record(change("a", Prior::Absent, Some("x")));
        assert_eq!(j.forget_device("d1", "bob"), 0);
        assert_eq!(j.forget_device("d1", "alice"), 1);
        assert!(j.entries("d1").is_empty());
    }
}
