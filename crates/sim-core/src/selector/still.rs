//! Whether the screen moved between the reads of a wait, a ticking text aside (`wait_for`'s `quiet_ms`).
//!
//! A stopwatch or a typing indicator changes with nearly every read, so a screen with one never holds still.
//! AutoMobile's `observe {settled}` ignores such a text (`VolatileTextTracker`), and so does [`Still`], by the
//! rule `act_settle` has: a text that changed in two of the last three comparisons is ignored from its next
//! change on. Unlike there, the text's box may grow and shrink with it: a label is as wide as its text.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::Hasher;

use super::{Bounds, ObserveFrame, flatten, scroll_search::named};
use crate::act_settle::{Id, Tracker};

/// What a node on screen is compared by.
#[derive(Clone, Copy, PartialEq)]
struct Sig {
    role: &'static str,
    /// Its texts and id.
    says: u64,
    at: Option<Bounds>,
}

impl Sig {
    /// Whether `next` differs in no more than what it says and how wide that makes it.
    fn retold(&self, next: &Sig) -> bool {
        let line = |b: Option<Bounds>| b.map(|b| (b.y, b.height));
        self.says != next.says && self.role == next.role && line(self.at) == line(next.at)
    }
}

/// The reads of one wait.
#[derive(Default)]
pub struct Still {
    last: Option<BTreeMap<Id, Sig>>,
    ticks: Tracker,
}

impl Still {
    /// Whether anything on screen changed since the last read, a ticking text aside; true for the first read.
    pub fn moved(&mut self, frame: &ObserveFrame) -> bool {
        // `flatten` counts the windows with a tree.
        let ids: Vec<i64> = frame.windows.iter().filter(|w| w.root.is_some()).map(|w| w.id).collect();
        let now: BTreeMap<Id, Sig> = flatten(frame)
            .iter()
            .filter(|f| f.on_screen)
            .map(|f| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                named(f.node, &mut h);
                ((ids[f.window], f.node.key.clone()), Sig { role: f.node.role.as_str(), says: h.finish(), at: f.node.bounds })
            })
            .collect();
        let Some(last) = self.last.replace(now.clone()) else { return true };
        let windows = |nodes: &BTreeMap<Id, Sig>| nodes.keys().map(|(w, _)| *w).collect::<BTreeSet<_>>();
        if windows(&last) != windows(&now) {
            // Another screen: what ticked on the one before says nothing about it.
            self.ticks = Tracker::default();
            return true;
        }
        let changed: Vec<(&Id, bool)> = now
            .iter()
            .filter(|(id, sig)| last.get(*id) != Some(*sig))
            .map(|(id, sig)| (id, last.get(id).is_some_and(|old| old.retold(sig))))
            .collect();
        let retold: Vec<Id> = changed.iter().filter(|(_, retold)| *retold).map(|(id, _)| (*id).clone()).collect();
        let loud = !self.ticks.mask(&retold).is_empty();
        loud || retold.len() < changed.len() || last.keys().any(|id| !now.contains_key(id))
    }

    /// The texts ignored so far.
    pub fn ticking(&self) -> usize {
        self.ticks.volatile()
    }
}

#[cfg(test)]
#[path = "still_tests.rs"]
mod tests;
