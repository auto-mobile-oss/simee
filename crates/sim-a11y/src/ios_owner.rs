//! Who a press on an iOS node goes to (#4452): the control that owns it, as AutoMobile's `tapOn`
//! and `longPress` reach one (`promoteClickableAncestor`, `ElementResolverNodes.ts`, and the
//! label rule in `SearchableNode.ts` with `SiblingToggleLabels.ts`).
//!
//! A node that does something when pressed is its own owner. Otherwise the owner is the nearest
//! ancestor that does, and failing that, the switch, checkbox, radio or slider a plain label
//! belongs to: AutoMobile gives an unlabeled toggle or slider the text drawn right before it
//! (`Row { Text("Wi-Fi"); Toggle() }`) and, from the other side, a press on that text reaches the
//! control. The rule, from `precedingSiblingLabelSources`:
//!
//! - Over the nodes with a box, in reading order, a text *precedes* a control when its subtree
//!   ends right before the control's starts, and the outermost such text is the one.
//! - A control that has a label of its own, or sits inside a labeled node, takes none.
//! - A control with no label and no preceding text is a label-after row (`Row { Switch(); Text }`):
//!   the text right after it, or inside the plain wrapper that is its next sibling, is its trailing
//!   label and never labels a later control.
//! - A label is a node with a label, a box and nothing to do (no action, no control role, not a
//!   toggle or slider), and not one inside a node that does something: that node owns it.
//!
//! The text fields of an iOS app have no such rule in AutoMobile's tap: a label inside a field
//! reaches the field as any label reaches the control around it, which the ancestor step covers
//! (iOS gives a field the `click` action). Pure, no I/O; it reads a tree through [`Elem`], so the
//! reader's [`A11yNode`] and the wire frame's [`Node`](super::wire::Node) share one
//! implementation. Nodes are numbered in pre-order from the root, the order of `walk`.
//!
//! Left out: AutoMobile compares the coordinate space of a text and a control (a window's against an
//! ornament's), which an iOS read does not have.

use super::{A11yNode, Bounds, Role};

/// What the press rule reads of a node.
pub trait Elem: Sized {
    fn role(&self) -> Role;
    fn label(&self) -> Option<&str>;
    fn actions(&self) -> &[String];
    fn checked(&self) -> Option<bool>;
    fn bounds(&self) -> Option<Bounds>;
    fn kids(&self) -> &[Self];
}

impl Elem for A11yNode {
    fn role(&self) -> Role {
        self.role
    }
    fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }
    fn actions(&self) -> &[String] {
        &self.actions
    }
    fn checked(&self) -> Option<bool> {
        self.checked
    }
    fn bounds(&self) -> Option<Bounds> {
        self.bounds
    }
    fn kids(&self) -> &[Self] {
        &self.children
    }
}

impl Elem for super::wire::Node {
    fn role(&self) -> Role {
        self.role
    }
    fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }
    fn actions(&self) -> &[String] {
        &self.actions
    }
    fn checked(&self) -> Option<bool> {
        self.checked
    }
    fn bounds(&self) -> Option<Bounds> {
        self.bounds
    }
    fn kids(&self) -> &[Self] {
        &self.children
    }
}

/// Whether a press on the node does something: it lists `click`, or it is a button, link, switch,
/// checkbox, radio or tab.
pub fn pressable<E: Elem>(node: &E) -> bool {
    node.actions().iter().any(|a| a == "click")
        || matches!(node.role(), Role::Button | Role::Link | Role::Switch | Role::Checkbox | Role::Radio | Role::Tab)
}

/// Whether `inner`, a node inside `outer`, is only the text of that switch, checkbox or radio: iOS 27.2
/// lists a Settings switch as the whole row with a button of the same label over its text, and a
/// press on that button changes nothing (#4855).
pub fn is_text_of_toggle<E: Elem>(outer: &E, inner: &E) -> bool {
    matches!(outer.role(), Role::Switch | Role::Checkbox | Role::Radio)
        && boxed(outer)
        && inner.role() == Role::Button
        && inner.label().is_some_and(|l| !l.trim().is_empty() && outer.label() == Some(l))
}

/// Why a press goes to a node other than the one named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The nearest ancestor that does something when pressed.
    Ancestor,
    /// A switch, checkbox, radio or slider the node labels.
    Label,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::Ancestor => "ancestor",
            Why::Label => "label",
        }
    }
}

/// A node of the tree with where it sits.
struct Item<'a, E> {
    node: &'a E,
    parent: Option<usize>,
    /// One past the last descendant.
    end: usize,
}

fn flatten<E: Elem>(root: &E) -> Vec<Item<'_, E>> {
    fn walk<'a, E: Elem>(node: &'a E, parent: Option<usize>, out: &mut Vec<Item<'a, E>>) {
        let at = out.len();
        out.push(Item { node, parent, end: at + 1 });
        for child in node.kids() {
            walk(child, Some(at), out);
        }
        out[at].end = out.len();
    }
    let mut out = Vec::new();
    walk(root, None, &mut out);
    out
}

fn boxed<E: Elem>(node: &E) -> bool {
    node.bounds().is_some_and(|b| b.width > 0 && b.height > 0)
}

fn named<E: Elem>(node: &E) -> bool {
    node.label().is_some_and(|l| !l.trim().is_empty())
}

/// A control with a state to flip or a value to adjust: AutoMobile's `toggle` and `adjust`.
fn toggle<E: Elem>(node: &E) -> bool {
    node.checked().is_some()
        || matches!(node.role(), Role::Switch | Role::Checkbox | Role::Radio | Role::Slider)
        || node.actions().iter().any(|a| a == "increment" || a == "decrement")
}

/// AutoMobile's "affordance": the node offers something to do.
fn does_something<E: Elem>(node: &E) -> bool {
    !node.actions().is_empty() || node.role().is_control() || toggle(node)
}

/// The enter and exit numbers of the nodes with a box, in reading order: a node's exit is the last
/// number inside its subtree. `None` for a node with no box.
fn positions<E: Elem>(items: &[Item<'_, E>]) -> Vec<Option<(i64, i64)>> {
    // `before[i]`: how many nodes with a box come before item `i`.
    let mut before = Vec::with_capacity(items.len() + 1);
    let mut n = 0;
    for item in items {
        before.push(n);
        n += i64::from(boxed(item.node));
    }
    before.push(n);
    items.iter().enumerate().map(|(i, item)| boxed(item.node).then(|| (before[i], before[item.end] - 1))).collect()
}

/// The text of the nodes of `items` that labels each control, by the control's number: for a text,
/// the control it labels.
fn labels<E: Elem>(items: &[Item<'_, E>]) -> Vec<Option<usize>> {
    let place = positions(items);
    let ancestors = |mut at: usize| {
        std::iter::from_fn(move || {
            at = items[at].parent?;
            Some(at)
        })
    };
    let controls: Vec<usize> = (0..items.len()).filter(|&i| place[i].is_some() && toggle(items[i].node)).collect();
    let texts: Vec<usize> = (0..items.len())
        .filter(|&i| {
            place[i].is_some()
                && named(items[i].node)
                && !does_something(items[i].node)
                && !ancestors(i).any(|a| boxed(items[a].node) && pressable(items[a].node))
        })
        .collect();
    let mut out = vec![None; items.len()];
    let mut trailing: Vec<usize> = Vec::new();
    // Controls in reading order: each takes the text right before it, if it has no label.
    for &control in &controls {
        let Some((enter, exit)) = place[control] else { continue };
        let preceding = texts.iter().copied().find(|&t| !trailing.contains(&t) && place[t].is_some_and(|(_, texit)| texit == enter - 1));
        let labeled = named(items[control].node) || ancestors(control).any(|a| boxed(items[a].node) && named(items[a].node));
        if labeled {
            continue;
        }
        if let Some(text) = preceding {
            out[text] = Some(control);
            continue;
        }
        for &t in &texts {
            if place[t].is_some_and(|(tenter, _)| tenter == exit + 1) || follows_in_wrapper(items, control, t) {
                trailing.push(t);
            }
        }
    }
    out
}

/// Whether `text` sits inside the plain wrapper that is `control`'s next sibling
/// (`Switch, LinearLayout { Text }`): a wrapper that does nothing and holds no control.
fn follows_in_wrapper<E: Elem>(items: &[Item<'_, E>], control: usize, text: usize) -> bool {
    let wrapper = items[control].end;
    if wrapper >= items.len() || items[wrapper].parent != items[control].parent || wrapper == text {
        return false;
    }
    if does_something(items[wrapper].node) || (wrapper + 1..items[wrapper].end).any(|i| toggle(items[i].node)) {
        return false;
    }
    let mut at = text;
    while at > wrapper {
        let Some(parent) = items[at].parent else { return false };
        at = parent;
        if at != wrapper && does_something(items[at].node) {
            return false;
        }
    }
    at == wrapper
}

/// For each node of the tree at `root`, in pre-order, the switch, checkbox, radio or slider it
/// labels (its number), if it is a plain label of one.
pub fn labeled_controls<E: Elem>(root: &E) -> Vec<Option<usize>> {
    labels(&flatten(root))
}

/// The node a press on node `at` of the tree at `root` goes to instead, and why: `None` when the
/// node does something itself or nothing around it does. `at` and the answer are pre-order numbers.
/// An owner has a box, as the resolver's does (`sim_core::selector`): a press lands on a box, so
/// an ancestor without one is passed over and `act` and `tapOn` pick the same control.
pub fn press_owner<E: Elem>(root: &E, at: usize) -> Option<(usize, Why)> {
    owner_in(&flatten(root), at)
}

fn owner_in<E: Elem>(items: &[Item<'_, E>], at: usize) -> Option<(usize, Why)> {
    if at >= items.len() {
        return None;
    }
    let mut up = items[at].parent;
    if pressable(items[at].node) {
        while let Some(i) = up {
            if is_text_of_toggle(items[i].node, items[at].node) {
                return Some((i, Why::Ancestor));
            }
            up = items[i].parent;
        }
        return None;
    }
    while let Some(i) = up {
        if boxed(items[i].node) && pressable(items[i].node) {
            return Some((i, Why::Ancestor));
        }
        up = items[i].parent;
    }
    labels(items)[at].map(|control| (control, Why::Label))
}

/// The node a press on `node` (a node of the tree at `root`, found by identity) goes to instead,
/// and why; see [`press_owner`].
pub fn owner_of<'a>(root: &'a A11yNode, node: &A11yNode) -> Option<(&'a A11yNode, Why)> {
    let items = flatten(root);
    let at = items.iter().position(|i| std::ptr::eq(i.node, node))?;
    owner_in(&items, at).map(|(owner, why)| (items[owner].node, why))
}

#[cfg(test)]
#[path = "ios_owner_tests.rs"]
mod tests;
