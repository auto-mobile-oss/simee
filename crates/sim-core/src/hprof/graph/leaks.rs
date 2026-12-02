//! Which objects of a heap are leaks: the platform's rules for an object that should be gone (#700).
//!
//! The rules are LeakCanary's (Shark's `AndroidObjectInspectors`), the ones Android developers
//! already read leak traces by:
//!
//! - an `android.app.Activity` whose `mDestroyed` is true;
//! - a fragment (`androidx.fragment.app.Fragment`, `android.app.Fragment` or the support library's)
//!   whose `mFragmentManager` is null: it was removed;
//! - an `android.view.View` whose `mContext` unwraps (`ContextWrapper.mBase`, `DecorContext`'s
//!   window, `Window.mContext`) to a destroyed Activity;
//! - an `androidx.lifecycle.ViewModel` that was cleared: `mCleared` before lifecycle 2.9, its
//!   `ViewModelImpl`'s `isCleared` since.
//!
//! An object is only a leak when a GC root still reaches it through strong references; that is the
//! caller's half (the breadth-first search's parents). The fields are read in the references pass, a
//! few bytes per matching instance, so a heap of a million objects keeps only its Activities',
//! fragments', Views' and contexts' facts. An app shrunk by R8 keeps the framework's names, but its
//! own androidx classes may be renamed, and then those rules see nothing.

use std::collections::{HashMap, HashSet};

use super::Node;

/// One field a rule reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Probe {
    /// `Activity.mDestroyed`.
    Destroyed,
    /// A fragment's `mFragmentManager`.
    FragmentManager,
    /// `View.mContext`.
    ViewContext,
    /// A context's wrapped context, or the way to it.
    Unwrap,
    /// `ViewModel.mCleared` (lifecycle before 2.9).
    VmCleared,
    /// `ViewModel.impl` (lifecycle 2.9 on).
    VmImpl,
    /// `ViewModelImpl.isCleared`.
    ImplCleared,
}

/// (declaring class, field, value type, probe); type 2 is an object, 4 a boolean.
const PROBES: &[(&str, &str, u8, Probe)] = &[
    ("android.app.Activity", "mDestroyed", 4, Probe::Destroyed),
    ("androidx.fragment.app.Fragment", "mFragmentManager", 2, Probe::FragmentManager),
    ("android.app.Fragment", "mFragmentManager", 2, Probe::FragmentManager),
    ("android.support.v4.app.Fragment", "mFragmentManager", 2, Probe::FragmentManager),
    ("android.view.View", "mContext", 2, Probe::ViewContext),
    ("android.content.ContextWrapper", "mBase", 2, Probe::Unwrap),
    ("com.android.internal.policy.DecorContext", "mPhoneWindow", 2, Probe::Unwrap),
    ("android.view.Window", "mContext", 2, Probe::Unwrap),
    ("androidx.lifecycle.ViewModel", "mCleared", 4, Probe::VmCleared),
    ("androidx.lifecycle.ViewModel", "impl", 2, Probe::VmImpl),
    ("androidx.lifecycle.viewmodel.internal.ViewModelImpl", "isCleared", 4, Probe::ImplCleared),
];

/// The probe for field `field` of type `ty` declared by `class` (a pretty name), if a rule reads it.
pub(super) fn probe(class: &str, field: &str, ty: u8) -> Option<Probe> {
    PROBES.iter().find(|p| p.0 == class && p.1 == field && p.2 == ty).map(|p| p.3)
}

/// A field's value as a probe reads it.
#[derive(Clone, Copy, Debug)]
pub(super) enum Value {
    Bool(bool),
    /// An object id (0 is null) and its node when the dump has it.
    Ref(u64, Option<Node>),
}

/// The contexts that unwrap to an Activity are followed at most this far.
const UNWRAP_HOPS: usize = 16;

/// What the references pass read for the rules.
#[derive(Default)]
pub(super) struct Facts {
    /// Every Activity and whether it is destroyed.
    activities: HashMap<Node, bool>,
    /// A context and the context it wraps.
    unwrap: HashMap<Node, Node>,
    removed_fragments: Vec<Node>,
    /// A View and its `mContext`.
    views: Vec<(Node, Node)>,
    cleared_view_models: Vec<Node>,
    /// A ViewModel and its `ViewModelImpl`.
    view_model_impls: Vec<(Node, Node)>,
    cleared_impls: HashSet<Node>,
}

/// One object a rule says should be gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Suspect {
    pub node: Node,
    pub kind: &'static str,
    pub reason: &'static str,
}

impl Facts {
    /// What `probe` read in object `node`.
    pub(super) fn record(&mut self, node: Node, probe: Probe, value: Value) {
        match (probe, value) {
            (Probe::Destroyed, Value::Bool(b)) => {
                self.activities.insert(node, b);
            }
            (Probe::FragmentManager, Value::Ref(0, _)) => self.removed_fragments.push(node),
            (Probe::ViewContext, Value::Ref(_, Some(ctx))) => self.views.push((node, ctx)),
            (Probe::Unwrap, Value::Ref(_, Some(to))) => {
                self.unwrap.insert(node, to);
            }
            (Probe::VmCleared, Value::Bool(true)) => self.cleared_view_models.push(node),
            (Probe::VmImpl, Value::Ref(_, Some(to))) => self.view_model_impls.push((node, to)),
            (Probe::ImplCleared, Value::Bool(true)) => {
                self.cleared_impls.insert(node);
            }
            _ => {}
        }
    }

    /// Whether context `ctx` is, or wraps, a destroyed Activity.
    fn destroyed_activity(&self, mut ctx: Node) -> bool {
        for _ in 0..UNWRAP_HOPS {
            if let Some(&destroyed) = self.activities.get(&ctx) {
                return destroyed;
            }
            match self.unwrap.get(&ctx) {
                Some(&next) if next != ctx => ctx = next,
                _ => return false,
            }
        }
        false
    }

    /// Every object a rule says should be gone, each once, by node.
    pub(super) fn suspects(&self) -> Vec<Suspect> {
        let mut out: Vec<Suspect> = Vec::new();
        out.extend(self.activities.iter().filter(|(_, d)| **d).map(|(&node, _)| Suspect {
            node,
            kind: "activity",
            reason: "Activity.mDestroyed is true",
        }));
        out.extend(self.removed_fragments.iter().map(|&node| Suspect {
            node,
            kind: "fragment",
            reason: "Fragment.mFragmentManager is null: the fragment was removed",
        }));
        out.extend(self.views.iter().filter(|(_, ctx)| self.destroyed_activity(*ctx)).map(|&(node, _)| Suspect {
            node,
            kind: "view",
            reason: "View.mContext is a destroyed Activity",
        }));
        out.extend(self.cleared_view_models.iter().map(|&node| Suspect { node, kind: "view_model", reason: "ViewModel.mCleared is true" }));
        out.extend(self.view_model_impls.iter().filter(|(_, i)| self.cleared_impls.contains(i)).map(|&(node, _)| Suspect {
            node,
            kind: "view_model",
            reason: "ViewModel.impl.isCleared is true",
        }));
        out.sort_by_key(|s| s.node);
        out.dedup_by_key(|s| s.node);
        out
    }
}

/// The suspects a root reaches, without those whose shortest path runs through another reachable
/// suspect: that one's path explains both (Shark deduplicates leak traces the same way). Each kept
/// suspect comes with how many it explains. Every node on the paths is looked at once, however many
/// suspects share a long path: each remembers the suspect nearest the root at or above it.
pub(super) fn leaks(suspects: Vec<Suspect>, parent: &[Node]) -> Vec<(Suspect, u64)> {
    let reachable: Vec<Suspect> = suspects.into_iter().filter(|s| parent[s.node as usize] != super::NONE).collect();
    let index: HashMap<Node, usize> = reachable.iter().enumerate().map(|(i, s)| (s.node, i)).collect();
    // Node → the suspect nearest the root on its path, itself included.
    let mut top: HashMap<Node, Option<usize>> = HashMap::new();
    let mut climb: Vec<Node> = Vec::new();
    let mut covered_by: Vec<Option<usize>> = vec![None; reachable.len()];
    for (i, s) in reachable.iter().enumerate() {
        let mut v = parent[s.node as usize];
        let mut above = None;
        while v != 0 && v != super::NONE {
            if let Some(&known) = top.get(&v) {
                above = known;
                break;
            }
            climb.push(v);
            v = parent[v as usize];
        }
        while let Some(v) = climb.pop() {
            above = above.or_else(|| index.get(&v).copied());
            top.insert(v, above);
        }
        covered_by[i] = above;
    }
    let mut also = vec![0u64; reachable.len()];
    for j in covered_by.iter().flatten() {
        also[*j] += 1;
    }
    reachable.into_iter().zip(also).zip(covered_by).filter(|(_, c)| c.is_none()).map(|(kept, _)| kept).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_match_the_declaring_class_field_and_type() {
        assert_eq!(probe("android.app.Activity", "mDestroyed", 4), Some(Probe::Destroyed));
        assert_eq!(probe("android.app.Activity", "mDestroyed", 2), None, "a boolean, not an object");
        assert_eq!(probe("com.example.MainActivity", "mDestroyed", 4), None, "only where Activity declares it");
        assert_eq!(probe("android.view.Window", "mContext", 2), Some(Probe::Unwrap));
    }

    #[test]
    fn a_view_leaks_when_its_context_unwraps_to_a_destroyed_activity() {
        let mut f = Facts::default();
        f.record(1, Probe::Destroyed, Value::Bool(true));
        f.record(2, Probe::Destroyed, Value::Bool(false));
        f.record(3, Probe::Unwrap, Value::Ref(0x10, Some(1)));
        f.record(4, Probe::Unwrap, Value::Ref(0x20, Some(4)));
        f.record(10, Probe::ViewContext, Value::Ref(0x30, Some(3)));
        f.record(11, Probe::ViewContext, Value::Ref(0x40, Some(2)));
        f.record(12, Probe::ViewContext, Value::Ref(0x50, Some(4)));
        let kinds: Vec<(Node, &str)> = f.suspects().iter().map(|s| (s.node, s.kind)).collect();
        assert_eq!(kinds, [(1, "activity"), (10, "view")], "a live Activity and a context wrapping itself are not");
    }

    #[test]
    fn a_suspect_on_another_ones_path_is_counted_under_it() {
        // 0 → 1 → 2 → 3 and 0 → 4; 1, 3 and 4 are suspects, 5 is unreachable.
        let parent = [0, 0, 1, 2, 0, super::super::NONE];
        let s = |node| Suspect { node, kind: "activity", reason: "" };
        let kept: Vec<(Node, u64)> = leaks(vec![s(1), s(3), s(4), s(5)], &parent).iter().map(|(s, n)| (s.node, *n)).collect();
        assert_eq!(kept, [(1, 1), (4, 0)]);
    }

    #[test]
    fn a_long_chain_of_suspects_is_one_leak_explaining_the_rest() {
        // 0 → 1 → 2 → … → n-1, every node a suspect: quadratic if each climbed to the root.
        let n = 20_000u32;
        let parent: Vec<Node> = (0..n).map(|v| v.saturating_sub(1)).collect();
        let suspects = (1..n).map(|node| Suspect { node, kind: "view", reason: "" }).collect();
        let kept: Vec<(Node, u64)> = leaks(suspects, &parent).iter().map(|(s, also)| (s.node, *also)).collect();
        assert_eq!(kept, [(1, u64::from(n) - 2)]);
    }
}
