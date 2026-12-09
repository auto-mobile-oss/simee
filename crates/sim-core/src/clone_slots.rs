//! `boot_many {clone_from, count}`'s clones, made inside the boot slots (#2733): each boot worker
//! clones its device just before it boots it, so the first device boots after one clone, not
//! after all of them. The simulator service runs clones in parallel (four cost about 1.4x one),
//! so clones made side by side in the slots cost little more than one each.
//!
//! [`Slots`] is what the call knows of its planned clones: the names it reserved, and what became
//! of each (made, failed, never tried). The golden's naming and clone locks are kept until every
//! name has been tried ([`Slots::record`] says when), so a second call can't pick a name a clone
//! of this one is about to take, and the golden isn't rebuilt under a clone.

/// What became of one planned clone.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Cloned: the new device's UDID and how long the clone took.
    Made { udid: String, clone_s: f64 },
    /// The clone failed; why.
    Failed(String),
    /// Never tried: the call was canceled, or the host never admitted its boot.
    Skipped,
}

/// A call's planned clones by name, in the order it boots them.
#[derive(Clone, Debug, Default)]
pub struct Slots {
    names: Vec<String>,
    outcomes: Vec<Option<Outcome>>,
}

impl Slots {
    pub fn new(names: Vec<String>) -> Slots {
        let outcomes = vec![None; names.len()];
        Slots { names, outcomes }
    }

    /// The reserved names, in boot order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Whether `name` is one of this call's planned clones (exactly, as it was reserved).
    pub fn planned(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    /// Records what became of `name`'s clone; the first outcome for a name stands. True when this
    /// was the last name to be tried: the golden's locks can go now. An unknown name changes
    /// nothing.
    pub fn record(&mut self, name: &str, outcome: Outcome) -> bool {
        let Some(i) = self.names.iter().position(|n| n == name) else { return false };
        if self.outcomes[i].is_some() {
            return false;
        }
        self.outcomes[i] = Some(outcome);
        self.all_tried()
    }

    /// Whether every planned name has an outcome.
    pub fn all_tried(&self) -> bool {
        self.outcomes.iter().all(Option::is_some)
    }

    /// The clones made, in boot order: (name, UDID, clone seconds).
    pub fn made(&self) -> Vec<(&str, &str, f64)> {
        self.names
            .iter()
            .zip(&self.outcomes)
            .filter_map(|(name, o)| match o {
                Some(Outcome::Made { udid, clone_s }) => Some((name.as_str(), udid.as_str(), *clone_s)),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(n: usize) -> Slots {
        Slots::new((1..=n).map(|i| format!("G clone {i}")).collect())
    }

    fn made(udid: &str) -> Outcome {
        Outcome::Made { udid: udid.into(), clone_s: 4.0 }
    }

    #[test]
    fn the_locks_go_once_every_name_was_tried_whatever_became_of_it() {
        let mut s = slots(3);
        assert!(!s.record("G clone 2", made("U-2")), "two names untried");
        assert!(!s.record("G clone 1", Outcome::Failed("no space".into())), "one name untried");
        assert!(s.record("G clone 3", Outcome::Skipped), "the last name tried");
        assert!(s.all_tried());
    }

    #[test]
    fn a_name_is_recorded_once_and_an_unknown_name_changes_nothing() {
        let mut s = slots(1);
        assert!(!s.record("other", made("U-9")), "not this call's name");
        assert!(!s.all_tried());
        assert!(s.record("G clone 1", made("U-1")));
        assert!(!s.record("G clone 1", Outcome::Failed("late".into())), "already tried: no second release");
        assert_eq!(s.made(), vec![("G clone 1", "U-1", 4.0)], "the first outcome stands");
    }

    #[test]
    fn made_lists_only_clones_that_exist_in_boot_order() {
        let mut s = slots(4);
        s.record("G clone 3", made("U-3"));
        s.record("G clone 1", made("U-1"));
        s.record("G clone 2", Outcome::Failed("x".into()));
        assert_eq!(s.made(), vec![("G clone 1", "U-1", 4.0), ("G clone 3", "U-3", 4.0)]);
        assert!(s.planned("G clone 4") && !s.planned("g clone 4"), "exact names only");
    }

    #[test]
    fn no_planned_clones_are_all_tried() {
        assert!(Slots::new(Vec::new()).all_tried());
    }
}
