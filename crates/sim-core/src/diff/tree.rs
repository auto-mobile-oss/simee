//! Match and diff two observe frames from different devices (#2585).
//!
//! Node `key`s are runtime values (Android's are not stable across devices or runs), so nodes are
//! matched by what a person sees: first by identifier or resource id, then by (role, label) pairs
//! that are unique, then by their parents and children. Wrapper nodes one OS adds and the other
//! doesn't therefore don't hide the nodes below them. `Frame::diff` stays the within-device diff.

use std::collections::HashMap;

use serde::Serialize;

use crate::a11y::wire::{Node, ObserveFrame, Window};

/// How far a matched node's box may move, as a fraction of its window, before it is `moved`.
pub const DEFAULT_MOVE_TOLERANCE: f64 = 0.02;

/// A node named for a report.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NodeRef {
    /// The node's path in its window (`Node::id`).
    pub id: String,
    pub role: String,
    pub label: Option<String>,
    pub identifier: Option<String>,
}

/// A topmost node present on one side only, with the unmatched nodes below it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Unmatched {
    pub node: NodeRef,
    pub descendants: usize,
}

/// One field that differs between two matched nodes.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldChange {
    pub field: &'static str,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Changed {
    pub before: NodeRef,
    pub after: NodeRef,
    pub fields: Vec<FieldChange>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Moved {
    pub before: NodeRef,
    pub after: NodeRef,
    /// Box centers' offset in window fractions (after minus before).
    pub dx: f64,
    pub dy: f64,
}

/// The differences inside one matched pair of windows.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct WindowDiff {
    pub kind: String,
    pub app: Option<String>,
    /// Matched nodes.
    pub matched: usize,
    pub added: Vec<Unmatched>,
    pub missing: Vec<Unmatched>,
    pub changed: Vec<Changed>,
    pub moved: Vec<Moved>,
}

impl WindowDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.missing.is_empty() && self.changed.is_empty() && self.moved.is_empty()
    }
}

/// A window present on one side only.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WindowRef {
    pub kind: String,
    pub app: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TreeDiff {
    pub windows_added: Vec<WindowRef>,
    pub windows_missing: Vec<WindowRef>,
    /// The focused window differs: (kind, app) on each side.
    pub focus: Option<(Option<WindowRef>, Option<WindowRef>)>,
    pub windows: Vec<WindowDiff>,
}

impl TreeDiff {
    pub fn is_empty(&self) -> bool {
        self.windows_added.is_empty()
            && self.windows_missing.is_empty()
            && self.focus.is_none()
            && self.windows.iter().all(WindowDiff::is_empty)
    }
}

/// Diff `before` against `after` with the default move tolerance.
pub fn tree(before: &ObserveFrame, after: &ObserveFrame) -> TreeDiff {
    tree_with(before, after, DEFAULT_MOVE_TOLERANCE)
}

pub fn tree_with(before: &ObserveFrame, after: &ObserveFrame, tolerance: f64) -> TreeDiff {
    let mut out = TreeDiff::default();
    let pairs = pair_windows(&before.windows, &after.windows);
    let mut used_b = vec![false; after.windows.len()];
    let mut used_a = vec![false; before.windows.len()];
    for &(i, j) in &pairs {
        used_a[i] = true;
        used_b[j] = true;
        out.windows.push(diff_window(&before.windows[i], &after.windows[j], tolerance));
    }
    for (i, w) in before.windows.iter().enumerate() {
        if !used_a[i] {
            out.windows_missing.push(window_ref(w));
        }
    }
    for (j, w) in after.windows.iter().enumerate() {
        if !used_b[j] {
            out.windows_added.push(window_ref(w));
        }
    }
    let fa = focused(before).map(window_ref);
    let fb = focused(after).map(window_ref);
    let same = match (&fa, &fb) {
        (Some(a), Some(b)) => a.kind == b.kind && a.app == b.app,
        (None, None) => true,
        _ => false,
    };
    if !same {
        out.focus = Some((fa, fb));
    }
    out
}

fn focused(f: &ObserveFrame) -> Option<&Window> {
    f.windows.iter().find(|w| w.focused)
}

fn window_ref(w: &Window) -> WindowRef {
    WindowRef { kind: w.kind.clone(), app: w.app.clone(), title: w.title.clone() }
}

/// Pair windows by (kind, app), the nth of a pair's kind with the nth, in layer order.
fn pair_windows(a: &[Window], b: &[Window]) -> Vec<(usize, usize)> {
    fn order(ws: &[Window]) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..ws.len()).collect();
        idx.sort_by_key(|&i| (std::cmp::Reverse(ws[i].layer), i));
        idx
    }
    let mut buckets: HashMap<(&str, Option<&str>), Vec<usize>> = HashMap::new();
    for j in order(b) {
        buckets.entry((b[j].kind.as_str(), b[j].app.as_deref())).or_default().push(j);
    }
    for v in buckets.values_mut() {
        v.reverse();
    }
    let mut out = Vec::new();
    for i in order(a) {
        if let Some(j) = buckets.get_mut(&(a[i].kind.as_str(), a[i].app.as_deref())).and_then(Vec::pop) {
            out.push((i, j));
        }
    }
    out
}

/// A flattened tree: nodes in pre-order with parent and children as indexes.
struct Flat<'a> {
    nodes: Vec<&'a Node>,
    parent: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
}

fn flatten(root: Option<&Node>) -> Flat<'_> {
    let mut f = Flat { nodes: vec![], parent: vec![], children: vec![] };
    fn go<'a>(f: &mut Flat<'a>, n: &'a Node, parent: Option<usize>) {
        let me = f.nodes.len();
        f.nodes.push(n);
        f.parent.push(parent);
        f.children.push(vec![]);
        if let Some(p) = parent {
            f.children[p].push(me);
        }
        for c in &n.children {
            go(f, c, Some(me));
        }
    }
    if let Some(r) = root {
        go(&mut f, r, None);
    }
    f
}

fn non_empty(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// The identifier a person's tooling would use: iOS's `identifier`, else Android's `resource-id`.
pub(super) fn ident(n: &Node) -> Option<&str> {
    non_empty(&n.identifier).or_else(|| n.native.get("resource-id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
}

/// The visible text: a label, else a value.
fn text(n: &Node) -> Option<&str> {
    non_empty(&n.label).or_else(|| non_empty(&n.value))
}

type Matches = (Vec<Option<usize>>, Vec<Option<usize>>);

/// Match the unmatched members of `ca` and `cb` that share a key which is unique on both sides.
fn match_unique<K: std::hash::Hash + Eq>(
    ca: &[usize],
    cb: &[usize],
    key_a: impl Fn(usize) -> Option<K>,
    key_b: impl Fn(usize) -> Option<K>,
    m: &mut Matches,
) -> bool {
    let mut ka: HashMap<K, Vec<usize>> = HashMap::new();
    let mut kb: HashMap<K, Vec<usize>> = HashMap::new();
    for &i in ca.iter().filter(|&&i| m.0[i].is_none()) {
        if let Some(k) = key_a(i) {
            ka.entry(k).or_default().push(i);
        }
    }
    for &j in cb.iter().filter(|&&j| m.1[j].is_none()) {
        if let Some(k) = key_b(j) {
            kb.entry(k).or_default().push(j);
        }
    }
    let mut any = false;
    for (k, ia) in ka {
        if let (1, Some(&[j])) = (ia.len(), kb.get(&k).map(Vec::as_slice)) {
            m.0[ia[0]] = Some(j);
            m.1[j] = Some(ia[0]);
            any = true;
        }
    }
    any
}

fn match_nodes(a: &Flat, b: &Flat) -> Matches {
    let mut m: Matches = (vec![None; a.nodes.len()], vec![None; b.nodes.len()]);
    let all_a: Vec<usize> = (0..a.nodes.len()).collect();
    let all_b: Vec<usize> = (0..b.nodes.len()).collect();
    // The roots stand for their window: pair them whatever they say.
    if !a.nodes.is_empty() && !b.nodes.is_empty() {
        m.0[0] = Some(0);
        m.1[0] = Some(0);
    }
    match_unique(&all_a, &all_b, |i| ident(a.nodes[i]), |j| ident(b.nodes[j]), &mut m);
    let role_text = |f: &Flat, i: usize| text(f.nodes[i]).map(|t| (f.nodes[i].role.as_str(), t.to_owned()));
    match_unique(&all_a, &all_b, |i| role_text(a, i), |j| role_text(b, j), &mut m);
    // Propagate until nothing new matches.
    loop {
        let mut progress = false;
        for i in 0..a.nodes.len() {
            let Some(j) = m.0[i] else { continue };
            // Children: unique (role, text) among the unmatched, then the same role and identifier
            // at the same position when both sides have the same unmatched ones in the same order.
            progress |= match_unique(&a.children[i], &b.children[j], |x| role_text(a, x), |y| role_text(b, y), &mut m);
            let ua: Vec<usize> = a.children[i].iter().copied().filter(|&x| m.0[x].is_none()).collect();
            let ub: Vec<usize> = b.children[j].iter().copied().filter(|&y| m.1[y].is_none()).collect();
            if !ua.is_empty()
                && ua.len() == ub.len()
                && ua.iter().zip(&ub).all(|(&x, &y)| a.nodes[x].role == b.nodes[y].role && ident(a.nodes[x]) == ident(b.nodes[y]))
            {
                for (&x, &y) in ua.iter().zip(&ub) {
                    m.0[x] = Some(y);
                    m.1[y] = Some(x);
                }
                progress = true;
            }
            // Parents: an unmatched parent of a matched pair, when both have the same role.
            if let (Some(pa), Some(pb)) = (a.parent[i], b.parent[j])
                && m.0[pa].is_none()
                && m.1[pb].is_none()
                && a.nodes[pa].role == b.nodes[pb].role
            {
                m.0[pa] = Some(pb);
                m.1[pb] = Some(pa);
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    m
}

pub(super) fn node_ref(n: &Node) -> NodeRef {
    NodeRef {
        id: n.id.clone(),
        role: n.role.as_str().to_owned(),
        label: n.label.clone().or_else(|| n.value.clone()),
        identifier: ident(n).map(str::to_owned),
    }
}

/// The unmatched nodes below `i`, however deep (a matched node between them doesn't hide them).
fn unmatched_below(f: &Flat, matched: &[Option<usize>], i: usize) -> usize {
    f.children[i].iter().map(|&c| usize::from(matched[c].is_none()) + unmatched_below(f, matched, c)).sum()
}

fn unmatched(f: &Flat, matched: &[Option<usize>]) -> Vec<Unmatched> {
    let mut out = Vec::new();
    for i in 0..f.nodes.len() {
        if matched[i].is_some() {
            continue;
        }
        if f.parent[i].is_some_and(|p| matched[p].is_none()) {
            continue;
        }
        out.push(Unmatched { node: node_ref(f.nodes[i]), descendants: unmatched_below(f, matched, i) });
    }
    out
}

fn show<T: ToString>(v: Option<T>) -> Option<String> {
    v.map(|v| v.to_string())
}

fn field_changes(a: &Node, b: &Node) -> Vec<FieldChange> {
    let mut out = Vec::new();
    let mut push = |field: &'static str, before: Option<String>, after: Option<String>| {
        if before != after {
            out.push(FieldChange { field, before, after });
        }
    };
    push("role", Some(a.role.as_str().to_owned()), Some(b.role.as_str().to_owned()));
    push("label", a.label.clone(), b.label.clone());
    push("value", a.value.clone(), b.value.clone());
    push("enabled", show(a.enabled), show(b.enabled));
    push("checked", show(a.checked), show(b.checked));
    out
}

/// Box center as a fraction of its window.
fn center(n: &Node, w: &Window) -> Option<(f64, f64)> {
    let b = n.bounds?;
    if w.bounds.width <= 0 || w.bounds.height <= 0 {
        return None;
    }
    let x = f64::from(b.x) - f64::from(w.bounds.x) + f64::from(b.width) / 2.0;
    let y = f64::from(b.y) - f64::from(w.bounds.y) + f64::from(b.height) / 2.0;
    Some((x / f64::from(w.bounds.width), y / f64::from(w.bounds.height)))
}

fn diff_window(wa: &Window, wb: &Window, tolerance: f64) -> WindowDiff {
    let a = flatten(wa.root.as_ref());
    let b = flatten(wb.root.as_ref());
    let m = match_nodes(&a, &b);
    let mut d = WindowDiff { kind: wb.kind.clone(), app: wb.app.clone(), ..WindowDiff::default() };
    d.missing = unmatched(&a, &m.0);
    d.added = unmatched(&b, &m.1);
    for (i, j) in m.0.iter().enumerate().filter_map(|(i, j)| j.map(|j| (i, j))) {
        d.matched += 1;
        let (na, nb) = (a.nodes[i], b.nodes[j]);
        let fields = field_changes(na, nb);
        if !fields.is_empty() {
            d.changed.push(Changed { before: node_ref(na), after: node_ref(nb), fields });
        }
        if let (Some((x0, y0)), Some((x1, y1))) = (center(na, wa), center(nb, wb))
            && ((x1 - x0).abs() > tolerance || (y1 - y0).abs() > tolerance)
        {
            d.moved.push(Moved { before: node_ref(na), after: node_ref(nb), dx: x1 - x0, dy: y1 - y0 });
        }
    }
    d
}

#[cfg(test)]
mod tests;
