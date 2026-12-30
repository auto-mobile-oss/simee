//! `sibling`: the element beside another, in the same row (#4456), as AutoMobile's
//! `ElementResolver.siblingNodes` finds it: the checkbox next to a label, the `Remove` button of the
//! row that says "Email".
//!
//! - **The anchor** is the node the sibling selector finds, looked up as a container is but ranked
//!   by its clickable owner when it is named by text. The innermost node that carries the text is the
//!   one the row is climbed from, so a clickable row that shares its label's text doesn't step outside
//!   itself. `textAny` tries its texts in order until one has something beside it.
//! - **The row** is the nearest ancestor of the anchor with a match in it that is neither the anchor
//!   nor inside it. The climb stops at a list, grid, pager or scroll view, which holds other rows, and
//!   nothing inside one nested in the row counts. It never leaves the `container`.
//! - **What matches** is the outer selector's own keys, or, when it has none, whatever is clickable. An
//!   input's hint is tried only when no row has a match, over the outermost row climbed to.
//! - **Which one**: reading order, not size, and `index` counts in it. A tap needs a clickable owner,
//!   except inside a `container`, where a node with none is tapped where it is.
//!
//! Pure, no I/O.

use std::collections::HashSet;

use serde_json::Value;
use sim_a11y::Role;
use sim_a11y::wire::Node;

use super::resolve::{Error, Hints, Hit, Intent, Mode, Query, clickable, clickable_owner, matched_in, pick, rank, scope_of, visible};
use super::{Flat, class};

/// The classes whose children are rows or pages of their own (`isCollectionElementProperties`).
const COLLECTIONS: &[&str] =
    &["RecyclerView", "ListView", "GridView", "ScrollView", "CollectionView", "TableView", "ViewPager", "ViewPager2"];

/// Whether a node holds rows: something scrollable, or a list, grid or pager by role or class.
fn collection(node: &Node) -> bool {
    let scrolls = node.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == "scrollable"));
    scrolls
        || matches!(node.role, Role::List | Role::ScrollView)
        || class(node).is_some_and(|c| {
            let simple = c.rsplit('.').next().unwrap_or(c);
            c == "XCUIElementTypeTable" || COLLECTIONS.iter().any(|n| c.ends_with(n) || simple.starts_with(n))
        })
}

fn within(flat: &[Flat<'_>], node: usize, ancestor: usize) -> bool {
    node > ancestor && node < flat[ancestor].end
}

/// Whether a list lies between `node` and the `row` above it.
fn in_nested_collection(flat: &[Flat<'_>], node: usize, row: usize) -> bool {
    std::iter::successors(flat[node].parent, |&i| flat[i].parent).take_while(|&i| i != row).any(|i| collection(flat[i].node))
}

/// The anchors `q` names under `scope`, best first: each the innermost node that carries the match.
/// The first is the one meant.
fn anchors(flat: &[Flat<'_>], q: &Query, ios: bool, scope: Option<usize>) -> Result<Vec<usize>, Error> {
    let scope = scope_of(flat, q, ios, scope, false)?;
    let mut all: Vec<Hit> = Vec::new();
    if let Some(inner) = &q.sibling {
        (all, _) = hits(flat, q, inner, ios, Intent::Inspect, scope)?;
    } else {
        let (found, _) = matched_in(flat, (visible(flat, scope), scope), q, ios, Hints::No)?;
        for source in found {
            let owner = q.text_clause().and_then(|_| clickable_owner(flat, source, ios, scope)).filter(|&o| Some(o) != scope);
            let target = owner.unwrap_or(source);
            match all.iter_mut().find(|h| h.target == target) {
                // In reading order, so a later source is either under the first or beside it.
                Some(h) if within(flat, source, h.source) => h.source = source,
                Some(_) => {}
                None => all.push(Hit { target, source }),
            }
        }
        let mut order: Vec<usize> = all.iter().map(|h| h.target).collect();
        rank(flat, &mut order, Intent::Inspect, ios);
        all.sort_by_key(|h| order.iter().position(|&t| t == h.target));
    }
    if all.is_empty() {
        return Err(Error::NotFound);
    }
    // `index` or a strategy says which anchor is meant; the others then don't count at all.
    let chosen = pick(flat, q, &all, ios)?.source;
    let rest = all.iter().map(|h| h.source).filter(|&s| s != chosen);
    Ok(if q.index.is_some() || q.sibling.is_some() { vec![chosen] } else { std::iter::once(chosen).chain(rest).collect() })
}

/// What a selector with nothing but `sibling` selects of `pool`: what is clickable.
fn matching(
    flat: &[Flat<'_>],
    (pool, scope): (Vec<usize>, Option<usize>),
    q: &Query,
    ios: bool,
    hints: Hints,
) -> Result<(Vec<usize>, Mode), Error> {
    if q.names_a_node() {
        return matched_in(flat, (pool, scope), q, ios, hints);
    }
    Ok((pool.into_iter().filter(|&i| clickable(flat[i].node, ios)).collect(), Mode::Exact))
}

/// The nodes of the anchor's row: the nearest one where `q` matches something, else the outermost
/// one climbed to (for the hint tier).
fn row_of(flat: &[Flat<'_>], q: &Query, ios: bool, anchor: usize, scope: Option<usize>) -> Result<Vec<usize>, Error> {
    let pool = visible(flat, scope);
    let mut last = Vec::new();
    let mut up = flat[anchor].parent;
    while let Some(row) = up {
        if collection(flat[row].node) {
            break;
        }
        last = pool
            .iter()
            .copied()
            .filter(|&i| within(flat, i, row) && i != anchor && !within(flat, i, anchor) && !in_nested_collection(flat, i, row))
            .collect();
        if !matching(flat, (last.clone(), scope), q, ios, Hints::No)?.0.is_empty() || Some(row) == scope {
            break;
        }
        up = flat[row].parent;
    }
    Ok(last)
}

/// The hits of `q` beside the node `anchor` names, in reading order.
pub(super) fn hits(
    flat: &[Flat<'_>],
    q: &Query,
    anchor: &Query,
    ios: bool,
    intent: Intent,
    scope: Option<usize>,
) -> Result<(Vec<Hit>, Mode), Error> {
    if anchor.text_any.len() < 2 {
        return beside(flat, q, anchor, ios, intent, scope);
    }
    let mut last = Err(Error::NotFound);
    for text in &anchor.text_any {
        last = beside(flat, q, &Query { text_any: vec![text.clone()], ..anchor.clone() }, ios, intent, scope);
        match &last {
            Ok((hits, _)) if hits.is_empty() => {}
            Err(Error::NotFound) => {}
            _ => return last,
        }
    }
    last
}

fn beside(
    flat: &[Flat<'_>],
    q: &Query,
    anchor: &Query,
    ios: bool,
    intent: Intent,
    scope: Option<usize>,
) -> Result<(Vec<Hit>, Mode), Error> {
    let anchors = match anchors(flat, anchor, ios, scope) {
        // Nothing to be beside of: no hit, as a selector that matches nothing.
        Err(Error::NotFound) => return Ok((Vec::new(), Mode::Exact)),
        other => other?,
    };
    let row = row_of(flat, q, ios, anchors[0], scope)?;
    // The hint tier is for a screen where no anchor's row has a match (AutoMobile shares one tier
    // between the anchors): a hint in this row doesn't stand in for the text in another's.
    let mut elsewhere = false;
    if q.index.is_none() {
        for &a in &anchors[1..] {
            elsewhere = elsewhere || !matching(flat, (row_of(flat, q, ios, a, scope)?, scope), q, ios, Hints::No)?.0.is_empty();
        }
    }
    let (found, mode) = matching(flat, (row, scope), q, ios, if elsewhere { Hints::No } else { Hints::Last })?;
    let mut seen = HashSet::new();
    let mut all: Vec<Hit> = Vec::new();
    for source in found {
        let target = match intent {
            Intent::Inspect => Some(source),
            Intent::Tap => clickable_owner(flat, source, ios, scope).or(scope.map(|_| source)),
        };
        if let Some(target) = target.filter(|&t| seen.insert(t)) {
            all.push(Hit { target, source });
        }
    }
    all.sort_by_key(|h| h.target);
    Ok((all, mode))
}
