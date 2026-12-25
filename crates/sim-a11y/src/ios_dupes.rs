//! Elements an iOS read lists twice (#4453): `native.duplicate_of` on the later copy.
//!
//! iOS reads the same element more than once where UIKit exposes it twice: with automation mode
//! off, iOS 27.2's Settings lists each row both in its list's scroll view and again in the list,
//! with the same role, label, identifier, traits and box, and a subtree that reads alike down to
//! its text (#3447); UIKit's own subviews (a text field's rounded-rectangle background, a pair of
//! identical image views) show up as unlabeled elements of the same type and box. AutoMobile's
//! iOS reader collapses the second kind (`ElementLocator+Deduplication.swift`:
//! `collapseSameTypeTextInputChildren`, `deduplicateSiblings`); simee keeps what the helper read
//! and says which element is the copy.
//!
//! Default, the owner may override (#4453): the frame **marks** the copy, it doesn't drop it. The copy keeps its place, key and subtree, so a caller that holds the older
//! frame, a diff and `act` on a copy's key still find it; `hit_test`, `a11y_element`
//! ([`crate::hit()`]) and a pixel's element pass it over, so they answer the original, the earlier
//! element in reading order, whose key is the mark's value. The selector resolver in `sim-core`
//! skips a copy and its subtree the same way, so `unique` resolves on a row listed twice (#4520).
//!
//! Three rules, applied in this order to a window's tree ([`apply`]):
//!
//! 1. A text field's same-type wrapper ([`collapse_text_inputs`]), AutoMobile's rule, is
//!    removed and its children hang under the field: a child of the same type with no label,
//!    value, identifier or placeholder and no state (focused, selected, checked, secure, clickable,
//!    scrollable). AutoMobile reads a text input as clickable whenever it is enabled, so in
//!    practice only a disabled wrapper goes.
//! 2. A labeled element with a box whose whole subtree reads like an earlier element's, element for
//!    element ([`mark_twins`]), is a copy of it; its descendants are copies with it. A copy that
//!    holds something the original doesn't, or stops above it, isn't one.
//! 3. A leaf sibling of the same element type (`XCUIElementType`) and box as an earlier sibling, with no label, value,
//!    identifier or placeholder and no state ([`mark_leaf_siblings`]), AutoMobile's
//!    `deduplicateSiblings`: the first is kept.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{A11yNode, Role};

/// The `native` field on a copy: the `native.key` of the element it repeats.
pub const DUPLICATE_OF: &str = "duplicate_of";

/// Whether `n` is marked as the copy of another element.
pub fn is_duplicate(n: &A11yNode) -> bool {
    n.native.contains_key(DUPLICATE_OF)
}

/// Collapses text-input wrappers, then marks the copies in `root`'s tree. Every node must have its
/// `native.key` ([`crate::ios_ax`] gives them).
pub fn apply(root: &mut A11yNode) {
    collapse_text_inputs(root);
    set(root, &mark_twins(root));
    set(root, &mark_leaf_siblings(root));
}

fn key(n: &A11yNode) -> Option<&str> {
    n.native.get("key").and_then(Value::as_str)
}

fn text(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.trim().is_empty())
}

/// What tells an element from UIKit's internal subviews: a label, value, identifier or placeholder
/// (AutoMobile's text, resource id, description and hint).
fn identifying(n: &A11yNode) -> bool {
    text(&n.label) || text(&n.value) || text(&n.identifier) || text(&n.hint)
}

/// State that makes an element distinct whatever it is called (AutoMobile's `hasStateFlags`).
fn has_state(n: &A11yNode) -> bool {
    let secure = n.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|f| f == "password"));
    n.focused == Some(true)
        || n.selected == Some(true)
        || n.checked.is_some()
        || secure
        || n.is_interactive()
        || matches!(n.role, Role::ScrollView | Role::List | Role::Web)
}

pub fn collapse_text_inputs(n: &mut A11yNode) {
    for c in &mut n.children {
        collapse_text_inputs(c);
    }
    if n.role != Role::TextField {
        return;
    }
    let kind = n.native.get("automation_type").cloned();
    let mut kept = Vec::with_capacity(n.children.len());
    for c in std::mem::take(&mut n.children) {
        let same_type = c.role == Role::TextField && c.native.get("automation_type") == kind.as_ref();
        // A text input is clickable when it is enabled, as AutoMobile reads it.
        let clickable = c.enabled != Some(false);
        let state =
            c.focused == Some(true) || c.selected == Some(true) || c.checked.is_some() || c.native.contains_key("flags") || clickable;
        if same_type && !identifying(&c) && !state {
            kept.extend(c.children);
        } else {
            kept.push(c);
        }
    }
    n.children = kept;
}

type Box4 = (i32, i32, i32, i32);
type Signature = (&'static str, Option<String>, Option<String>, Box4, Option<u64>);

/// What two copies share before their subtrees are compared: role, label, identifier, box and
/// traits, for an element with a label and a box that has an area.
fn signature(n: &A11yNode) -> Option<Signature> {
    let b = n.bounds.filter(|b| b.width > 0 && b.height > 0)?;
    if !text(&n.label) {
        return None;
    }
    let traits = n.native.get("traits").and_then(Value::as_u64);
    Some((n.role.as_str(), n.label.clone(), n.identifier.clone(), (b.x, b.y, b.width, b.height), traits))
}

/// Whether `a` and `b` read alike down to the last child: the same signature, value, state and
/// children, each the same.
fn alike(a: &A11yNode, b: &A11yNode) -> bool {
    let same = |x: &A11yNode, y: &A11yNode| {
        x.role == y.role
            && x.label == y.label
            && x.identifier == y.identifier
            && x.bounds == y.bounds
            && x.native.get("traits") == y.native.get("traits")
            && x.value == y.value
            && x.enabled == y.enabled
            && x.selected == y.selected
            && x.checked == y.checked
            && x.focused == y.focused
    };
    same(a, b) && a.children.len() == b.children.len() && a.children.iter().zip(&b.children).all(|(x, y)| alike(x, y))
}

/// The elements that repeat an earlier one's whole subtree (rule 2): `(copy's key, original's key)`.
pub fn mark_twins(root: &A11yNode) -> Vec<(String, String)> {
    fn walk<'a>(n: &'a A11yNode, seen: &mut HashMap<Signature, Vec<&'a A11yNode>>, out: &mut Vec<(String, String)>) {
        if let Some(sig) = signature(n) {
            let earlier = seen.get(&sig).and_then(|v| v.iter().find(|o| alike(o, n)));
            if let (Some(original), Some(copy)) = (earlier.and_then(|o| key(o)), key(n)) {
                out.push((copy.to_string(), original.to_string()));
                return;
            }
            seen.entry(sig).or_default().push(n);
        }
        for c in &n.children {
            walk(c, seen, out);
        }
    }
    let mut out = Vec::new();
    walk(root, &mut HashMap::new(), &mut out);
    out
}

/// What AutoMobile calls an element's class: its `XCUIElementType` (`native.automation_type`), or
/// the role when the helper gave none.
fn element_type(n: &A11yNode) -> String {
    n.native.get("automation_type").and_then(Value::as_i64).map_or_else(|| n.role.as_str().to_owned(), |t| t.to_string())
}

/// The leaf siblings that repeat an earlier sibling's type and box (rule 3): `(copy's key,
/// original's key)`. Elements already marked, and what is under them, are passed over: a copy's
/// subtree is its original's.
pub fn mark_leaf_siblings(root: &A11yNode) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let mut seen: HashMap<(String, Option<Box4>), &str> = HashMap::new();
        for c in n.children.iter().filter(|c| !is_duplicate(c)) {
            stack.push(c);
            if !c.children.is_empty() || identifying(c) || has_state(c) {
                continue;
            }
            let Some(k) = key(c) else { continue };
            let at = c.bounds.map(|b| (b.x, b.y, b.width, b.height));
            match seen.get(&(element_type(c), at)) {
                Some(original) => out.push((k.to_string(), (*original).to_string())),
                None => {
                    seen.insert((element_type(c), at), k);
                }
            }
        }
    }
    out
}

fn set(n: &mut A11yNode, marks: &[(String, String)]) {
    let marked: HashMap<&str, &str> = marks.iter().map(|(c, o)| (c.as_str(), o.as_str())).collect();
    fn go(n: &mut A11yNode, marked: &HashMap<&str, &str>) {
        if let Some(original) = key(n).and_then(|k| marked.get(k)) {
            n.native.insert(DUPLICATE_OF.into(), json!(original));
        }
        for c in &mut n.children {
            go(c, marked);
        }
    }
    go(n, &marked);
}

#[cfg(test)]
#[path = "ios_dupes_tests.rs"]
mod tests;
