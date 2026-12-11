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
//! - A prior the device couldn't be asked for ([`Prior::Unobservable`]) can't be reverted. It is
//!   reported as `revert_failed`, with the reason.
//! - Priors can hold user data, so [`Entry::to_json`] redacts them unless asked to reveal.

use serde_json::{Value, json};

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
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Applied => "applied",
            State::Reverted => "reverted",
            State::Diverged => "diverged",
            State::RevertFailed => "revert_failed",
        }
    }

    /// Whether a revert still has this entry to do.
    pub fn open(self) -> bool {
        matches!(self, State::Applied | State::RevertFailed)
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
            "backend_used": self.backend_used, "state": self.state.name(),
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
            target: change.target,
        });
        seq
    }

    /// The entries on `device`, oldest first.
    pub fn entries(&self, device: &str) -> Vec<Entry> {
        self.entries.iter().filter(|e| e.device == device).cloned().collect()
    }

    /// What a revert on `device` has to do, newest first: the open entries after `after_seq`
    /// (`None`: all), of `owner` only when one is named.
    pub fn plan(&self, device: &str, owner: Option<&str>, after_seq: Option<u64>) -> Vec<Entry> {
        let mut out: Vec<Entry> = self
            .entries
            .iter()
            .filter(|e| e.device == device && e.state.open())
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
    }

    /// Forgets the entries of `owner` on `device` that are no longer open: a lease's end reports
    /// them once.
    pub fn forget_closed(&mut self, device: &str, owner: &str) {
        self.entries.retain(|e| e.state.open() || e.device != device || e.owner != owner);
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
        assert_eq!(keys(j.plan("d1", None, None)), ["c", "b", "a"]);
        assert_eq!(keys(j.plan("d1", None, Some(1))), ["c", "b"]);
        assert!(j.plan("d1", Some("bob"), None).is_empty());
        assert!(j.plan("d2", None, None).is_empty());
        j.mark(3, State::Reverted);
        assert_eq!(keys(j.plan("d1", None, None)), ["b", "a"], "a put-back entry is done");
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
        j.forget_closed("d1", "alice");
        assert_eq!(j.entries("d1").len(), 1);
    }
}
