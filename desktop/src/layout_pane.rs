//! The Layout pane's view model (#3342): the accessibility tree of the device's `observe`/`watch`
//! frames as rows to draw, with the state a person builds up while reading it. Pure: no Rune, no
//! device, no clock; the view that draws [`LayoutPane::rows`] and the overlay that draws
//! [`LayoutPane::highlight`] sit beside it.
//!
//! - **Keys** ([`stable_keys`]) name a node across frames: its identifier when that is unique in
//!   its window, else its path of (role, name, nth of that pair among its siblings) from the
//!   window. Collapse state and the selection are kept by key, so a frame where the node moved
//!   (a new box, a new position among its siblings) keeps both. The wire's own `key` is a runtime
//!   value and isn't used.
//! - **Search** matches text (label, value, the platform's `text`/`desc`), id (identifier,
//!   resource id, path id) and class (the platform's `class`, the role), case-insensitively. A
//!   query shows the matches and their ancestors, whatever the collapse state, and selects the
//!   first match when the selection isn't one.
//! - **Diff mode** compares the current frame with the one before it using
//!   `sim_core::diff::tree` and marks rows added, changed or moved; a removed node, which the
//!   current frame no longer has, is a row after its window's rows.

#![cfg_attr(not(test), allow(dead_code))]

use std::collections::{HashMap as StdHashMap, HashSet as StdHashSet};
use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use serde_json::Value;
use sim_core::a11y::wire::{Node, ObserveFrame, Window};
use sim_core::a11y::{Bounds, Role, act};
use sim_core::diff::tree::{self as tree_diff, TreeDiff};
use sim_core::selector;

/// A multiply-and-rotate hasher (the one rustc uses). Its inputs are strings the device's app
/// chose (identifiers, labels, roles), so a crafted app could force collisions; that costs only
/// slower lookups in this pane's own maps, which hold one frame's nodes, and nothing is shared
/// across processes or users. SipHash's protection isn't worth hashing every node's key and id
/// with it on each applied frame.
#[derive(Default)]
struct Fx(u64);

impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let (chunks, rest) = bytes.as_chunks::<8>();
        for c in chunks {
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(*c)).wrapping_mul(K);
        }
        for &b in rest {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
    }

    fn write_u8(&mut self, b: u8) {
        self.write(&[b]);
    }

    fn write_usize(&mut self, n: usize) {
        self.write(&n.to_le_bytes());
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type HashMap<K, V> = StdHashMap<K, V, BuildHasherDefault<Fx>>;
type HashSet<K> = StdHashSet<K, BuildHasherDefault<Fx>>;

/// A row's mark in diff mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    Added,
    Removed,
    Changed,
    Moved,
}

impl Mark {
    fn glyph(self) -> char {
        match self {
            Mark::None => ' ',
            Mark::Added => '+',
            Mark::Removed => '-',
            Mark::Changed => '~',
            Mark::Moved => '>',
        }
    }
}

/// One row of the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: String,
    pub depth: usize,
    /// What the row says: the role, then the name in quotes, then `#identifier`.
    pub title: String,
    pub has_children: bool,
    /// Whether the children are shown (always for a search's ancestors).
    pub expanded: bool,
    pub selected: bool,
    /// A search match (false when there is no query).
    pub matched: bool,
    pub mark: Mark,
}

/// One step of the breadcrumbs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crumb {
    pub key: String,
    pub text: String,
}

/// Where an item sits in a chain of bare wrappers: nodes that say nothing and hold one child.
struct Chain {
    /// The first of the chain, whose row stands for all of it (an item that is no chain's is its own).
    head: usize,
    /// How many wrappers the chain holds, counted on its head.
    len: usize,
    /// How many hidden wrappers sit above the item: the rows it moves up.
    shift: usize,
    wrapper: bool,
}

/// A group with no name, value, identifier or action and one child: it only nests (iOS lists
/// runs of them above the first element with a name).
fn is_wrapper(n: &Node) -> bool {
    let empty = |s: &Option<String>| s.as_deref().is_none_or(str::is_empty);
    n.role == Role::Group
        && n.children.len() == 1
        && empty(&n.label)
        && empty(&n.value)
        && empty(&n.identifier)
        && empty(&n.hint)
        && n.actions.is_empty()
}

/// A node placed in the flattened frame.
struct Item {
    key: Arc<str>,
    parent: Option<usize>,
    depth: usize,
    win: usize,
    /// Position among the parent's children.
    child: usize,
}

#[derive(Default)]
pub struct LayoutPane {
    frame: Option<ObserveFrame>,
    prev: Option<ObserveFrame>,
    items: Vec<Item>,
    by_key: HashMap<Arc<str>, usize>,
    collapsed: HashSet<String>,
    query: String,
    /// `query` lowercased, once, for `matches`.
    needle: String,
    selected: Option<String>,
    hover: Option<String>,
    diff_mode: bool,
    diff: Option<TreeDiff>,
    /// Per item, the lowercase text a search reads (`hay`) and the lowercase ids (`#` searches),
    /// built when a query is set and dropped with the index.
    hay: Vec<Hay>,
}

/// A node's lowercase search text, so a query doesn't lowercase every node again.
struct Hay {
    /// Identifier and resource id, then label, value, text, desc, id, class and role, each ended
    /// by a NUL so a query (which has none) can't match across two of them.
    all: String,
    /// Where the ids end in `all`: a `#` search reads only up to here.
    ids_end: usize,
}

impl LayoutPane {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take the next frame. The one before it is kept for diff mode.
    pub fn set_frame(&mut self, frame: ObserveFrame) {
        self.prev = self.frame.take();
        self.frame = Some(frame);
        self.index();
        self.hay.clear();
        self.diff = None;
        if self.diff_mode {
            self.compute_diff();
        }
        let gone = |k: &Option<String>, by_key: &HashMap<Arc<str>, usize>| k.as_ref().is_some_and(|k| !by_key.contains_key(k.as_str()));
        if gone(&self.selected, &self.by_key) {
            self.selected = None;
        }
        if gone(&self.hover, &self.by_key) {
            self.hover = None;
        }
        self.collapsed.retain(|k| self.by_key.contains_key(k.as_str()));
        if !self.query.is_empty() {
            self.select_first_match();
        }
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// The frame shown, if one came.
    pub fn frame(&self) -> Option<&ObserveFrame> {
        self.frame.as_ref()
    }

    /// Search the tree; an empty query clears the search and keeps the selection.
    pub fn set_query(&mut self, query: &str) {
        self.query = query.trim().to_string();
        self.needle = self.query.to_lowercase();
        if !self.query.is_empty() {
            self.select_first_match();
        }
    }

    pub fn diff_mode(&self) -> bool {
        self.diff_mode
    }

    pub fn set_diff_mode(&mut self, on: bool) {
        self.diff_mode = on;
        self.diff = None;
        if on {
            self.compute_diff();
        }
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Select a node by key; an unknown key clears the selection.
    pub fn select(&mut self, key: Option<&str>) {
        self.selected = key.filter(|k| self.by_key.contains_key(*k)).map(str::to_string);
    }

    pub fn hover(&mut self, key: Option<&str>) {
        self.hover = key.filter(|k| self.by_key.contains_key(*k)).map(str::to_string);
    }

    /// Collapse or expand a node's children. A search shows its matches regardless.
    pub fn toggle(&mut self, key: &str) {
        if !self.by_key.contains_key(key) {
            return;
        }
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.to_string());
        }
    }

    pub fn is_collapsed(&self, key: &str) -> bool {
        self.collapsed.contains(key)
    }

    /// The rectangle the overlay draws over the device, in device pixels: the hovered node's box,
    /// else the selected node's. `None` when neither has one.
    pub fn highlight(&self) -> Option<Bounds> {
        self.hover.as_ref().or(self.selected.as_ref()).and_then(|k| self.node_of(k)).and_then(|n| n.bounds)
    }

    /// The selected node's properties, in reading order; a field the platform didn't fill is left out.
    pub fn properties(&self) -> Vec<(String, String)> {
        let Some(n) = self.selected.as_deref().and_then(|k| self.node_of(k)) else { return Vec::new() };
        let mut out = vec![("role".to_string(), role_name(n).to_string())];
        let mut put = |name: &str, v: Option<String>| {
            if let Some(v) = v {
                out.push((name.to_string(), v));
            }
        };
        put("label", n.label.clone());
        put("value", n.value.clone());
        put("hint", n.hint.clone());
        put("identifier", n.identifier.clone());
        put("bounds", n.bounds.map(|b| format!("{},{} {}x{}", b.x, b.y, b.width, b.height)));
        for (name, v) in [
            ("enabled", n.enabled),
            ("focusable", n.focusable),
            ("focused", n.focused),
            ("selected", n.selected),
            ("checked", n.checked),
            ("heading", n.heading),
        ] {
            put(name, v.map(|v| v.to_string()));
        }
        if !n.actions.is_empty() {
            put("actions", Some(n.actions.join(", ")));
        }
        put("id", Some(n.id.clone()).filter(|s| !s.is_empty()));
        for (k, v) in &n.native {
            put(k, Some(native_text(v)));
        }
        out
    }

    /// The path from the window's root to the selected node.
    pub fn breadcrumbs(&self) -> Vec<Crumb> {
        let mut out = Vec::new();
        let mut at = self.selected.as_ref().and_then(|k| self.by_key.get(k.as_str())).copied();
        while let Some(i) = at {
            let item = &self.items[i];
            if let Some(n) = self.node(item) {
                out.push(Crumb { key: item.key.to_string(), text: name_of(n) });
            }
            at = item.parent;
        }
        out.reverse();
        out
    }

    /// The text to copy for the selected node: `selector::for_node`'s selector as compact JSON.
    /// `None` without a selection, or when nothing about the node tells it apart on screen.
    pub fn copy_selector(&self) -> Option<String> {
        let frame = self.frame.as_ref()?;
        let node = self.selected.as_deref().and_then(|k| self.node_of(k))?;
        selector::for_node(frame, node).map(|s| s.to_json().to_string())
    }

    /// Select the deepest visible node at the device pixel (`x`, `y`); a point no window holds
    /// clears the selection. Returns the key selected.
    pub fn pick(&mut self, x: i32, y: i32) -> Option<String> {
        self.selected = self.key_at(x, y);
        self.selected.clone()
    }

    /// Hover the deepest visible node at the device pixel (`x`, `y`), leaving the selection; a
    /// point no window holds clears the hover. Returns the key hovered.
    pub fn hover_at(&mut self, x: i32, y: i32) -> Option<String> {
        self.hover = self.key_at(x, y);
        self.hover.clone()
    }

    /// Every visible node's key and box, in tree order, for the bounds-overlay mode. A node Android
    /// says isn't visible to the user is left out with its subtree, as in [`act::hit_test`].
    pub fn overlays(&self) -> Vec<(String, Bounds)> {
        let mut out = Vec::new();
        let mut hidden_below: Option<usize> = None;
        for item in &self.items {
            if hidden_below.is_some_and(|d| item.depth > d) {
                continue;
            }
            hidden_below = None;
            let Some(n) = self.node(item) else { continue };
            if !is_visible(n) {
                hidden_below = Some(item.depth);
                continue;
            }
            if let Some(b) = n.bounds {
                out.push((item.key.to_string(), b));
            }
        }
        out
    }

    /// The rows to draw, top to bottom.
    pub fn rows(&self) -> Vec<Row> {
        let Some(frame) = &self.frame else { return Vec::new() };
        let searching = !self.query.is_empty();
        let shown = searching.then(|| self.search_shown());
        let marks = self.marks();
        let mut out = Vec::new();
        let mut hidden_under: Vec<(usize, usize)> = Vec::new();
        let chains = self.chains();
        let selected_head = self.selected.as_deref().and_then(|k| self.by_key.get(k)).map(|&i| chains[i].head);
        for (i, item) in self.items.iter().enumerate() {
            while hidden_under.last().is_some_and(|&(_, depth)| item.depth <= depth) {
                hidden_under.pop();
            }
            if !hidden_under.is_empty() {
                continue;
            }
            // The rest of a chain is the head's row.
            if chains[i].head != i {
                continue;
            }
            let Some(n) = self.node(item) else { continue };
            let in_search = shown.as_ref().is_none_or(|s| s.contains(&i));
            let expanded = !n.children.is_empty() && (searching || !self.collapsed.contains(&*item.key));
            if !n.children.is_empty() && !expanded {
                hidden_under.push((i, item.depth));
            }
            if !in_search {
                continue;
            }
            let chain = &chains[i];
            out.push(Row {
                key: item.key.to_string(),
                depth: item.depth - chain.shift,
                title: if chain.len > 1 { format!("{} ×{}", role_name(n), chain.len) } else { title_of(n) },
                has_children: !n.children.is_empty(),
                expanded,
                selected: selected_head == Some(i),
                matched: searching && self.is_match(i),
                mark: marks.get(&i).copied().unwrap_or(Mark::None),
            });
        }
        if self.diff_mode {
            out.extend(self.removed_rows(frame));
        }
        out
    }

    /// The tree as text, one row a line: the selection (`>`), the diff mark, the indent, a
    /// disclosure (`v` open, `>` closed, `-` none) and the title.
    pub fn tree_text(&self) -> String {
        let mut out = String::new();
        for r in self.rows() {
            let disclosure = match (r.has_children, r.expanded) {
                (false, _) => '-',
                (true, true) => 'v',
                (true, false) => '>',
            };
            let _ = writeln!(
                out,
                "{}{} {}{} {}",
                if r.selected { '>' } else { ' ' },
                r.mark.glyph(),
                "  ".repeat(r.depth),
                disclosure,
                r.title
            );
        }
        out
    }

    // ---- internals --------------------------------------------------------------------------

    /// Per item, the chain of bare wrappers it belongs to ([`is_wrapper`]). Items are in pre-order,
    /// so a parent is placed before its child.
    fn chains(&self) -> Vec<Chain> {
        let mut out: Vec<Chain> = Vec::with_capacity(self.items.len());
        for (i, item) in self.items.iter().enumerate() {
            let wrapper = self.node(item).is_some_and(is_wrapper);
            let parent = item.parent.filter(|&p| wrapper && out[p].wrapper);
            let chain = match parent {
                Some(p) => {
                    let head = out[p].head;
                    out[head].len += 1;
                    Chain { head, len: 1, shift: out[p].shift + usize::from(p != head), wrapper }
                }
                None => Chain { head: i, len: 1, shift: item.parent.map_or(0, |p| out[p].shift + usize::from(out[p].head != p)), wrapper },
            };
            out.push(chain);
        }
        out
    }

    fn index(&mut self) {
        self.items.clear();
        self.by_key.clear();
        let Some(frame) = &self.frame else { return };
        for (win, (w, keys)) in frame.windows.iter().zip(keyed(frame)).enumerate() {
            let Some(root) = &w.root else { continue };
            flatten(root, win, None, 0, 0, &mut keys.into_iter(), &mut self.items);
        }
        for (i, item) in self.items.iter().enumerate() {
            self.by_key.insert(Arc::clone(&item.key), i);
        }
    }

    fn node(&self, item: &Item) -> Option<&Node> {
        match item.parent {
            None => self.frame.as_ref()?.windows.get(item.win)?.root.as_ref(),
            Some(p) => self.node(&self.items[p])?.children.get(item.child),
        }
    }

    /// The key of the node at the point, on the frame's first display: `hit_test`'s node, which
    /// keeps the drawing order (a tab bar's button over the row scrolled under it). Only when that
    /// node is an unnamed container (no label, value, identifier or action) does Pick take the
    /// smallest visible box holding the point in its window instead (the later one of equal
    /// size): iOS trees list full-size containers after the rows they hold (a scroll view's
    /// chrome), and the later-sibling-on-top rule alone would take the container (#671, seen in
    /// Settings on iOS 27.2).
    fn key_at(&self, x: i32, y: i32) -> Option<String> {
        let frame = self.frame.as_ref()?;
        let display = frame.displays.first().map_or(0, |d| d.id);
        let (window, hit) = act::hit_test(frame, display, x, y)?;
        let win = frame.windows.iter().position(|w| std::ptr::eq(w, window))?;
        let shown = self.overlays();
        let visible: HashSet<&str> = shown.iter().map(|(k, _)| k.as_str()).collect();
        let named = hit.label.is_some() || hit.value.is_some() || hit.identifier.is_some() || !hit.actions.is_empty();
        if named {
            let found = self.items.iter().find(|it| it.win == win && self.node(it).is_some_and(|n| std::ptr::eq(n, hit)));
            if let Some(item) = found.filter(|it| visible.contains(&*it.key)) {
                return Some(item.key.to_string());
            }
        }
        let mut best: Option<(i64, usize)> = None;
        for (i, item) in self.items.iter().enumerate().filter(|(_, it)| it.win == win) {
            let Some(b) = self.node(item).and_then(|n| n.bounds) else { continue };
            if !b.contains(x, y) || !visible.contains(&*item.key) {
                continue;
            }
            if best.is_none_or(|(area, _)| b.area() <= area) {
                best = Some((b.area(), i));
            }
        }
        best.map(|(_, i)| self.items[i].key.to_string())
    }

    fn node_of(&self, key: &str) -> Option<&Node> {
        self.by_key.get(key).and_then(|&i| self.node(&self.items[i]))
    }

    fn is_match(&self, i: usize) -> bool {
        self.hay.get(i).is_some_and(|h| matches(h, &self.needle))
    }

    fn ensure_hay(&mut self) {
        if self.hay.len() == self.items.len() {
            return;
        }
        let hay = self.items.iter().map(|it| self.node(it).map_or_else(|| Hay { all: String::new(), ids_end: 0 }, hay_of)).collect();
        self.hay = hay;
    }

    fn select_first_match(&mut self) {
        self.ensure_hay();
        let on_match = self.selected.as_ref().and_then(|k| self.by_key.get(k.as_str())).is_some_and(|&i| self.is_match(i));
        if !on_match {
            self.selected = (0..self.items.len()).find(|&i| self.is_match(i)).map(|i| self.items[i].key.to_string());
        }
    }

    /// The matches and every ancestor of one.
    fn search_shown(&self) -> HashSet<usize> {
        let mut shown = HashSet::default();
        for i in 0..self.items.len() {
            if self.is_match(i) {
                let mut at = Some(i);
                while let Some(j) = at {
                    if !shown.insert(j) {
                        break;
                    }
                    at = self.items[j].parent;
                }
            }
        }
        shown
    }

    fn compute_diff(&mut self) {
        if let (Some(before), Some(after)) = (&self.prev, &self.frame) {
            self.diff = Some(tree_diff::tree(before, after));
        }
    }

    /// Diff marks by item index. A window of the diff is the current frame's window of the same
    /// kind and app, in order.
    fn marks(&self) -> HashMap<usize, Mark> {
        let mut out = HashMap::default();
        let (Some(diff), Some(frame)) = (&self.diff, &self.frame) else { return out };
        let matched: Vec<usize> = self.window_diffs(frame, diff).iter().map(|(win, ..)| *win).collect();
        for (i, item) in self.items.iter().enumerate() {
            if !matched.contains(&item.win) {
                out.insert(i, Mark::Added);
            }
        }
        for (win, w, wd) in self.window_diffs(frame, diff) {
            let by_id: HashMap<&str, usize> = self
                .items
                .iter()
                .enumerate()
                .filter(|(_, it)| it.win == win)
                .filter_map(|(i, it)| self.node(it).map(|n| (n.id.as_str(), i)))
                .collect();
            let mark = |id: &str, m: Mark, out: &mut HashMap<usize, Mark>| {
                if let Some(&i) = by_id.get(id) {
                    out.insert(i, m);
                }
            };
            for m in &wd.moved {
                mark(&m.after.id, Mark::Moved, &mut out);
            }
            for c in &wd.changed {
                mark(&c.after.id, Mark::Changed, &mut out);
            }
            for a in &wd.added {
                let below = format!("{}.", a.node.id);
                for (id, &i) in &by_id {
                    if *id == a.node.id || id.starts_with(&below) {
                        out.insert(i, Mark::Added);
                    }
                }
            }
            let _ = w;
        }
        out
    }

    fn window_diffs<'a>(
        &self,
        frame: &'a ObserveFrame,
        diff: &'a TreeDiff,
    ) -> Vec<(usize, &'a Window, &'a sim_core::diff::tree::WindowDiff)> {
        let mut used = vec![false; diff.windows.len()];
        let mut out = Vec::new();
        for (win, w) in frame.windows.iter().enumerate() {
            let hit = diff.windows.iter().enumerate().find(|(j, d)| !used[*j] && d.kind == w.kind && d.app == w.app);
            if let Some((j, d)) = hit {
                used[j] = true;
                out.push((win, w, d));
            }
        }
        out
    }

    /// Rows for what the diff says is gone, drawn from the previous frame below the current rows:
    /// the topmost node of each removed subtree, and the root of a window that closed.
    fn removed_rows(&self, frame: &ObserveFrame) -> Vec<Row> {
        let (Some(diff), Some(prev)) = (&self.diff, &self.prev) else { return Vec::new() };
        let gone = |window: i64, node: &Node, title: String| Row {
            key: format!("removed:{window}:{}", node.id),
            depth: 0,
            title,
            has_children: false,
            expanded: false,
            selected: false,
            matched: false,
            mark: Mark::Removed,
        };
        let mut out = Vec::new();
        let mut used = vec![false; prev.windows.len()];
        for (_, w, wd) in self.window_diffs(frame, diff) {
            let hit = prev.windows.iter().enumerate().find(|(j, p)| !used[*j] && p.kind == w.kind && p.app == w.app);
            let Some((j, before)) = hit else { continue };
            used[j] = true;
            let Some(root) = &before.root else { continue };
            for m in &wd.missing {
                if let Some(n) = root.walk().into_iter().find(|n| n.id == m.node.id) {
                    out.push(gone(w.id, n, title_of(n)));
                }
            }
        }
        for (before, _) in prev.windows.iter().zip(&used).filter(|(_, used)| !**used) {
            if let Some(root) = &before.root {
                out.push(gone(before.id, root, format!("{} (window gone)", title_of(root))));
            }
        }
        out
    }
}

/// Every node's stable key, by window then pre-order position.
pub fn stable_keys(frame: &ObserveFrame) -> Vec<Vec<String>> {
    keyed(frame).into_iter().map(|w| w.into_iter().map(|k| k.to_string()).collect()).collect()
}

/// [`stable_keys`] as the shared strings the pane keeps.
fn keyed(frame: &ObserveFrame) -> Vec<Vec<Arc<str>>> {
    let mut seen: HashMap<String, usize> = HashMap::default();
    frame
        .windows
        .iter()
        .map(|w| {
            let base = format!("{}:{}", w.kind, w.app.as_deref().unwrap_or(""));
            let nth = seen.entry(base.clone()).or_insert(0);
            let prefix = if *nth == 0 { base } else { format!("{base}#{nth}") };
            *nth += 1;
            let mut out = Vec::new();
            if let Some(root) = &w.root {
                let mut counts: HashMap<&str, usize> = HashMap::default();
                for n in root.walk() {
                    if let Some(id) = n.identifier.as_deref().filter(|s| !s.is_empty()) {
                        *counts.entry(id).or_default() += 1;
                    }
                }
                key_nodes(root, &prefix, &mut Vec::new(), &counts, &mut String::new(), &mut out);
            }
            out
        })
        .collect()
}

/// One step of a node's path: its role, its name and its nth among the siblings of that pair.
type Seg<'a> = (&'static str, &'a str, usize);

/// Keys `n` and its subtree. The path string is built only for a node an identifier can't name
/// (most nodes of a big screen have none or share one), not for every node on the way down.
fn key_nodes<'a>(
    n: &'a Node,
    prefix: &str,
    segs: &mut Vec<Seg<'a>>,
    unique: &HashMap<&str, usize>,
    buf: &mut String,
    out: &mut Vec<Arc<str>>,
) {
    buf.clear();
    match n.identifier.as_deref().filter(|id| !id.is_empty() && unique.get(id) == Some(&1)) {
        Some(id) => {
            let _ = write!(buf, "{}/#{id}", prefix.split('/').next().unwrap_or(prefix));
        }
        None => {
            buf.push_str(prefix);
            for (role, name, k) in segs.iter() {
                let _ = write!(buf, "/{role}:{name}#{k}");
            }
        }
    }
    out.push(Arc::from(buf.as_str()));
    let mut nth: HashMap<(&'static str, &str), usize> = HashMap::default();
    for c in &n.children {
        let name = c.identifier.as_deref().or(c.label.as_deref()).unwrap_or_default();
        let role = role_name(c);
        let k = nth.entry((role, name)).or_default();
        segs.push((role, name, *k));
        *k += 1;
        key_nodes(c, prefix, segs, unique, buf, out);
        segs.pop();
    }
}

/// Places `n` and its subtree in `out`, taking each node's key from `keys` in pre-order.
fn flatten(
    n: &Node,
    win: usize,
    parent: Option<usize>,
    child: usize,
    depth: usize,
    keys: &mut impl Iterator<Item = Arc<str>>,
    out: &mut Vec<Item>,
) {
    let me = out.len();
    out.push(Item { key: keys.next().unwrap_or_else(|| Arc::from("")), parent, child, depth, win });
    for (i, c) in n.children.iter().enumerate() {
        flatten(c, win, Some(me), i, depth + 1, keys, out);
    }
}

/// The role as the wire spells it (`list_item`).
fn role_name(n: &Node) -> &'static str {
    n.role.as_str()
}

fn name_of(n: &Node) -> String {
    let mut out = String::with_capacity(32);
    write_name(&mut out, n);
    out
}

/// The role, then the label or value in quotes when there is one.
fn write_name(out: &mut String, n: &Node) {
    out.push_str(role_name(n));
    if let Some(t) = n.label.as_deref().or(n.value.as_deref()).filter(|s| !s.is_empty()) {
        out.push_str(" \"");
        out.push_str(t);
        out.push('"');
    }
}

fn title_of(n: &Node) -> String {
    let mut t = String::with_capacity(48);
    write_name(&mut t, n);
    if let Some(id) = n.identifier.as_deref().filter(|s| !s.is_empty()) {
        let _ = write!(t, " #{id}");
    }
    t
}

/// Whether Android says the node is visible to the user; a node without flags (iOS) is.
fn is_visible(n: &Node) -> bool {
    n.native.get("flags").and_then(Value::as_array).is_none_or(|f| f.iter().any(|f| f == "visible_to_user"))
}

fn native_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(native_text).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

/// The lowercase text a search reads from a node: text, id and class fields.
fn hay_of(n: &Node) -> Hay {
    let native = |k: &str| n.native.get(k).and_then(Value::as_str);
    let put = |all: &mut String, s: Option<&str>| {
        let s = s.unwrap_or_default();
        if s.is_ascii() {
            let start = all.len();
            all.push_str(s);
            all[start..].make_ascii_lowercase();
        } else {
            all.push_str(&s.to_lowercase());
        }
        all.push('\0');
    };
    let mut all = String::with_capacity(96);
    put(&mut all, n.identifier.as_deref());
    put(&mut all, native("resource_id"));
    let ids_end = all.len();
    for s in [n.label.as_deref(), n.value.as_deref(), native("text"), native("desc"), Some(&n.id), native("class"), Some(role_name(n))] {
        put(&mut all, s);
    }
    Hay { all, ids_end }
}

/// Whether a node's haystack matches the lowercase query by text, id or class.
fn matches(h: &Hay, q: &str) -> bool {
    // `#name` is an id search: the identifier and the platform's resource id only.
    if let Some(id) = q.strip_prefix('#') {
        return !id.is_empty() && h.all[..h.ids_end].contains(id);
    }
    h.all.contains(q)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(key: &str, id: &str, role: &str, label: Option<&str>, ident: Option<&str>, bounds: [i32; 4], kids: Vec<Value>) -> Value {
        json!({"key": key, "id": id, "role": role, "label": label, "identifier": ident,
            "bounds": {"x": bounds[0], "y": bounds[1], "width": bounds[2], "height": bounds[3]},
            "enabled": true, "native": {"class": format!("android.widget.{role}")}, "children": kids})
    }

    fn frame(seq: u64, root: Value) -> ObserveFrame {
        ObserveFrame::from_value(&json!({
            "wire": 1, "frame": "observe", "platform": "android", "device": "d", "epoch": "e", "seq": seq,
            "captured_ns": 0, "device_uptime_ms": 0, "source": "uiautomation", "read_ms": 1,
            "displays": [], "focus": null,
            "windows": [{"id": 1, "kind": "app", "app": "com.example", "bounds": {"x": 0, "y": 0, "width": 100, "height": 200},
                "display": 0, "layer": 0, "active": true, "focused": true, "pip": false, "hash": "h", "root": root}]
        }))
        .unwrap()
    }

    /// root > [header > [title "Settings"], list > [item "Wi-Fi" #wifi, item "Bluetooth" #bt]]
    fn base(order_swapped: bool, wifi_y: i32) -> ObserveFrame {
        let title = node("k3", "0.0.0", "text", Some("Settings"), None, [0, 0, 100, 20], vec![]);
        let wifi = node("k5", "0.1.0", "list_item", Some("Wi-Fi"), Some("wifi"), [0, wifi_y, 100, 40], vec![]);
        let bt = node("k6", "0.1.1", "list_item", Some("Bluetooth"), Some("bt"), [0, 100, 100, 40], vec![]);
        let items = if order_swapped { vec![bt, wifi] } else { vec![wifi, bt] };
        let header = node("k2", "0.0", "group", None, None, [0, 0, 100, 20], vec![title]);
        let list = node("k4", "0.1", "list", None, Some("list"), [0, 60, 100, 140], items);
        frame(1, node("k1", "0", "application", None, None, [0, 0, 100, 200], vec![header, list]))
    }

    fn real(i: usize) -> ObserveFrame {
        let text = include_str!("../../crates/sim-a11y/testdata/a11y-observe-android-api36.jsonl");
        ObserveFrame::from_value(&serde_json::from_str(text.lines().nth(i).unwrap()).unwrap()).unwrap()
    }

    #[test]
    fn render_matches_the_expected_tree_text() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        assert_eq!(
            p.tree_text(),
            "   v application\n     v group\n       - text \"Settings\"\n     v list #list\n       - list_item \"Wi-Fi\" #wifi\n       - list_item \"Bluetooth\" #bt\n"
        );
    }

    /// iOS lists runs of unnamed single-child groups above the first named element (#4019): a run
    /// is one row, which opens onto what the run holds.
    #[test]
    fn a_chain_of_bare_groups_is_one_row_that_opens() {
        let group = |key: &str, children: Value| serde_json::json!({"key": key, "id": key, "role": "group", "children": children});
        let leaf = serde_json::json!({"key": "deep", "id": "deep", "role": "button", "label": "Apple Account", "children": []});
        let mut v = serde_json::to_value(crate::a11y_pane::demo_frame(false, "A", 100, 200)).unwrap();
        v["windows"][0]["root"]["children"] =
            serde_json::json!([group("g1", serde_json::json!([group("g2", serde_json::json!([group("g3", serde_json::json!([leaf]))]))]))]);
        let mut p = LayoutPane::new();
        p.set_frame(ObserveFrame::from_value(&v).unwrap());
        let rows = p.rows();
        let shown: Vec<_> = rows.iter().map(|r| (r.depth, r.title.as_str())).collect();
        assert_eq!(shown, [(0, "application \"Settings\""), (1, "group ×3"), (2, "button \"Apple Account\"")]);
        assert!(rows[1].has_children && rows[1].expanded);
        // A wrapper inside the run selects the run's row.
        let inner = p.items[2].key.to_string();
        p.select(Some(&inner));
        assert!(p.rows()[1].selected);
        // The run folds and opens as one row.
        let head = rows[1].key.clone();
        p.toggle(&head);
        let folded = p.rows();
        assert_eq!(folded.len(), 2);
        assert!(!folded[1].expanded);
        p.toggle(&head);
        assert_eq!(p.rows().len(), 3);
        // One bare group alone is left as it is.
        v["windows"][0]["root"]["children"] = serde_json::json!([group("g1", serde_json::json!([leaf]))]);
        p.set_frame(ObserveFrame::from_value(&v).unwrap());
        assert_eq!(p.rows()[1].title, "group");
    }

    #[test]
    fn collapse_is_kept_by_key_across_frames() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        let list = p.rows().iter().find(|r| r.title.ends_with("#list")).unwrap().key.clone();
        p.toggle(&list);
        assert_eq!(p.rows().len(), 4);
        p.set_frame(base(true, 80));
        assert!(p.is_collapsed(&list));
        assert_eq!(p.rows().len(), 4);
        p.toggle(&list);
        assert_eq!(p.rows().len(), 6);
    }

    #[test]
    fn search_expands_to_matches_and_selects_the_first() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        let list = p.rows().iter().find(|r| r.title.ends_with("#list")).unwrap().key.clone();
        p.toggle(&list);
        p.set_query(" bluetooth ");
        assert_eq!(p.query(), "bluetooth");
        let rows = p.rows();
        let titles: Vec<_> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["application", "list #list", "list_item \"Bluetooth\" #bt"]);
        assert!(rows[2].matched && rows[2].selected && !rows[0].matched);
        assert_eq!(p.selected(), Some(rows[2].key.as_str()));
        // By id and by class.
        p.set_query("#wifi");
        assert_eq!(p.rows().last().unwrap().title, "list_item \"Wi-Fi\" #wifi");
        p.set_query("android.widget.text");
        assert_eq!(p.rows().last().unwrap().title, "text \"Settings\"");
        p.set_query("");
        assert_eq!(p.rows().len(), 4, "clearing the search brings the collapse back");
    }

    #[test]
    fn search_reads_lowercase_text_kept_per_frame() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        // A `#` search reads ids only: "wi-fi" is a label, not an id.
        p.set_query("#wi-fi");
        assert!(p.rows().iter().all(|r| !r.matched));
        // Text search is case-insensitive both ways, and never matches across two fields.
        p.set_query("WI-FI");
        assert_eq!(p.rows().last().unwrap().title, "list_item \"Wi-Fi\" #wifi");
        p.set_query("wi-fiwifi");
        assert!(p.rows().iter().all(|r| !r.matched));
        // A new frame searches its own text, not the last frame's.
        p.set_query("bluetooth");
        let mut next = base(false, 60);
        next.windows[0].root.as_mut().unwrap().children[1].children[1].label = Some("Hotspot".into());
        p.set_frame(next);
        assert!(p.rows().iter().all(|r| !r.matched), "the renamed node no longer matches");
        p.set_query("hotspot");
        assert_eq!(p.rows().last().unwrap().title, "list_item \"Hotspot\" #bt");
    }

    #[test]
    fn non_ascii_text_matches_its_own_query() {
        // Word-final sigma lowercases differently per char than per string; both sides must agree.
        let mut p = LayoutPane::new();
        let mut f = base(false, 60);
        f.windows[0].root.as_mut().unwrap().children[0].children[0].label = Some("ΟΔΟΣ Straße".into());
        p.set_frame(f);
        for q in ["ΟΔΟΣ", "οδος", "Straße"] {
            p.set_query(q);
            assert!(p.rows().iter().any(|r| r.matched && r.title.contains("ΟΔΟΣ")), "{q}");
        }
        p.set_query("strasse");
        assert!(p.rows().iter().all(|r| !r.matched));
    }

    #[test]
    fn selection_survives_a_frame_where_the_node_moved() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        let key = p.rows().iter().find(|r| r.title.contains("Wi-Fi")).unwrap().key.clone();
        p.select(Some(&key));
        assert_eq!(p.highlight(), Some(Bounds { x: 0, y: 60, width: 100, height: 40 }));
        // It moved: second among its siblings, a new box, a new path id.
        p.set_frame(base(true, 120));
        assert_eq!(p.selected(), Some(key.as_str()));
        assert_eq!(p.highlight(), Some(Bounds { x: 0, y: 120, width: 100, height: 40 }));
        // A frame without it drops the selection.
        p.set_frame(frame(3, node("k1", "0", "application", None, None, [0, 0, 100, 200], vec![])));
        assert_eq!(p.selected(), None);
        assert_eq!(p.highlight(), None);
    }

    #[test]
    fn nodes_without_identifiers_keep_their_keys_by_path() {
        let a = stable_keys(&base(false, 60));
        let b = stable_keys(&base(false, 90));
        assert_eq!(a, b);
        let mut all: Vec<_> = a[0].iter().collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), a[0].len(), "keys are unique");
    }

    #[test]
    fn breadcrumbs_run_from_the_root() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        assert!(p.breadcrumbs().is_empty());
        let key = p.rows().iter().find(|r| r.title.contains("Settings")).unwrap().key.clone();
        p.select(Some(&key));
        let texts: Vec<_> = p.breadcrumbs().into_iter().map(|c| c.text).collect();
        assert_eq!(texts, ["application", "group", "text \"Settings\""]);
        let crumbs = p.breadcrumbs();
        assert_eq!(crumbs.last().unwrap().key, key);
        // A crumb's key selects its node.
        p.select(Some(&crumbs[1].key));
        assert_eq!(p.breadcrumbs().len(), 2);
    }

    #[test]
    fn properties_list_the_selected_node() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        assert!(p.properties().is_empty());
        let key = p.rows().iter().find(|r| r.title.contains("Wi-Fi")).unwrap().key.clone();
        p.select(Some(&key));
        let props: HashMap<_, _> = p.properties().into_iter().collect();
        assert_eq!(props["role"], "list_item");
        assert_eq!(props["label"], "Wi-Fi");
        assert_eq!(props["identifier"], "wifi");
        assert_eq!(props["bounds"], "0,60 100x40");
        assert_eq!(props["enabled"], "true");
        assert_eq!(props["class"], "android.widget.list_item");
        assert!(!props.contains_key("hint"));
    }

    fn fixture(name: &str) -> ObserveFrame {
        let path = format!("{}/../crates/sim-core/testdata/observe/{name}", env!("CARGO_MANIFEST_DIR"));
        ObserveFrame::from_value(&serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()).unwrap()
    }

    #[test]
    fn copy_selector_is_the_compact_json_of_for_node() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        assert_eq!(p.copy_selector(), None, "nothing selected");
        let key = p.rows().iter().find(|r| r.title.contains("Wi-Fi")).unwrap().key.clone();
        p.select(Some(&key));
        assert_eq!(p.copy_selector().as_deref(), Some(r#"{"elementId":"wifi"}"#));
    }

    #[test]
    fn copied_selector_finds_exactly_the_selected_android_node() {
        let frame = fixture("android-settings-api36.json");
        let mut p = LayoutPane::new();
        p.set_frame(frame.clone());
        let mut copied = 0;
        for row in p.rows() {
            p.select(Some(&row.key));
            let node = p.node_of(&row.key).unwrap();
            let Some(text) = p.copy_selector() else { continue };
            copied += 1;
            let frame = p.frame.as_ref().unwrap();
            let sel = selector::for_node(frame, node).unwrap();
            assert_eq!(text, sel.to_json().to_string());
            assert!(!text.contains('\n') && !text.contains(": "), "compact: {text}");
            let found = sel.matches(frame);
            assert!(found.len() == 1 && found[0].id == node.id, "{text} selects {} nodes", found.len());
        }
        assert!(copied > 5, "{copied}");
    }

    /// Strip the platform class from the first node with no id, label or value, and say its id.
    fn strip_bare(n: &mut Node) -> Option<String> {
        let blank = |s: &Option<String>| s.as_deref().is_none_or(str::is_empty);
        if blank(&n.identifier) && blank(&n.label) && blank(&n.value) && n.bounds.is_some() {
            n.native.remove("class");
            return Some(n.id.clone());
        }
        n.children.iter_mut().find_map(strip_bare)
    }

    #[test]
    fn an_ios_node_with_nothing_to_tell_it_apart_copies_none() {
        let mut frame = fixture("ios-settings-26.5.json");
        let mut p = LayoutPane::new();
        p.set_frame(frame.clone());
        // With its class it is still selectable (by class and index).
        let bare =
            p.rows().into_iter().find(|r| p.node_of(&r.key).unwrap().identifier.is_none() && p.node_of(&r.key).unwrap().label.is_none());
        p.select(Some(&bare.unwrap().key));
        assert!(p.copy_selector().is_some_and(|s| s.contains("className")));
        // Without it nothing is left to say.
        let id = frame.windows.iter_mut().find_map(|w| w.root.as_mut().and_then(strip_bare)).unwrap();
        p.set_frame(frame);
        let key = p.rows().into_iter().map(|r| r.key).find(|k| p.node_of(k).unwrap().id == id).unwrap();
        p.select(Some(&key));
        assert_eq!(p.copy_selector(), None);
    }

    #[test]
    fn pick_selects_the_deepest_node_at_a_point() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        let wifi = p.rows().iter().find(|r| r.title.contains("Wi-Fi")).unwrap().key.clone();
        assert_eq!(p.pick(50, 80), Some(wifi.clone()), "center of the Wi-Fi row");
        assert_eq!(p.selected(), Some(wifi.as_str()));
        // Outside the window: nothing, and the selection clears.
        assert_eq!(p.pick(500, 500), None);
        assert_eq!(p.selected(), None);
        // Inside the window but off the header and the list: the application node.
        let app = p.rows()[0].key.clone();
        assert_eq!(p.pick(50, 40), Some(app));
    }

    /// iOS lists a full-size container after the rows it covers (Settings on iOS 27.2): Pick takes
    /// the row under the point, not the later container.
    #[test]
    fn pick_takes_the_smallest_box_not_a_later_full_size_sibling() {
        let row = node("k3", "0.0.0", "button", Some("Camera"), Some("camera"), [0, 100, 100, 40], vec![]);
        let list = node("k2", "0.0", "list", None, None, [0, 0, 100, 200], vec![row]);
        let chrome = node("k4", "0.1", "group", None, None, [0, 10, 100, 190], vec![]);
        let mut p = LayoutPane::new();
        p.set_frame(frame(1, node("k1", "0", "application", None, None, [0, 0, 100, 200], vec![list, chrome])));
        let key = p.pick(50, 120).expect("a node");
        assert_eq!(p.breadcrumbs().last().map(|c| c.text.as_str()), Some("button \"Camera\""), "{key}");
    }

    /// A bar drawn over a scrolled list (a tab bar over table cells, an Android bottom bar over
    /// edge-to-edge content): Pick takes the bar's button, not the smaller label under it.
    #[test]
    fn pick_takes_a_tab_bar_button_over_a_label_under_it() {
        let label = node("k3", "0.0.0", "text", Some("Row under the bar"), None, [0, 160, 60, 20], vec![]);
        let list = node("k2", "0.0", "list", None, None, [0, 0, 100, 200], vec![label]);
        let home = node("k5", "0.1.0", "button", Some("Home"), None, [0, 150, 50, 50], vec![]);
        let bar = node("k4", "0.1", "group", None, None, [0, 150, 100, 50], vec![home]);
        let mut p = LayoutPane::new();
        p.set_frame(frame(1, node("k1", "0", "application", None, None, [0, 0, 100, 200], vec![list, bar])));
        let key = p.pick(20, 170).expect("a node");
        assert_eq!(p.breadcrumbs().last().map(|c| c.text.as_str()), Some("button \"Home\""), "{key}");
    }

    /// An iOS full-size unnamed container listed after the rows still yields the row, with the
    /// list and the container both larger than it and the container last (the #671 case).
    #[test]
    fn pick_takes_the_row_under_a_later_unnamed_full_size_container() {
        let general = node("k3", "0.0.0", "button", Some("General"), None, [0, 60, 100, 40], vec![]);
        let camera = node("k4", "0.0.1", "button", Some("Camera"), Some("camera"), [0, 100, 100, 40], vec![]);
        let list = node("k2", "0.0", "list", None, None, [0, 0, 100, 200], vec![general, camera]);
        let chrome = node("k5", "0.1", "group", None, None, [0, 0, 100, 200], vec![]);
        let mut p = LayoutPane::new();
        p.set_frame(frame(1, node("k1", "0", "application", None, None, [0, 0, 100, 200], vec![list, chrome])));
        let key = p.pick(50, 70).expect("a node");
        assert_eq!(p.breadcrumbs().last().map(|c| c.text.as_str()), Some("button \"General\""), "{key}");
    }

    #[test]
    fn pick_skips_nodes_android_says_are_not_visible() {
        let mut hidden = base(false, 60);
        let wifi = hidden.windows[0].root.as_mut().unwrap().children[1].children.remove(0);
        let mut wifi = wifi;
        wifi.native.insert("flags".into(), json!(["enabled"]));
        hidden.windows[0].root.as_mut().unwrap().children[1].children.insert(0, wifi);
        let mut p = LayoutPane::new();
        p.set_frame(hidden);
        let list = p.rows().iter().find(|r| r.title.ends_with("#list")).unwrap().key.clone();
        assert_eq!(p.pick(50, 80), Some(list), "falls through to the list");
        assert!(p.overlays().iter().all(|(k, _)| !k.contains("wifi")));
    }

    #[test]
    fn hover_at_moves_the_highlight_not_the_selection() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        let app = p.rows()[0].key.clone();
        p.select(Some(&app));
        assert_eq!(p.highlight(), Some(Bounds { x: 0, y: 0, width: 100, height: 200 }));
        let bt = p.hover_at(50, 120).unwrap();
        assert!(bt.contains("bt"));
        assert_eq!(p.highlight(), Some(Bounds { x: 0, y: 100, width: 100, height: 40 }));
        assert_eq!(p.selected(), Some(app.as_str()));
        assert_eq!(p.hover_at(500, 500), None);
        assert_eq!(p.highlight(), Some(Bounds { x: 0, y: 0, width: 100, height: 200 }), "back to the selection");
    }

    #[test]
    fn overlays_list_every_visible_node_once() {
        let mut p = LayoutPane::new();
        assert!(p.overlays().is_empty());
        p.set_frame(base(false, 60));
        let o = p.overlays();
        assert_eq!(o.len(), 6);
        let keys: Vec<_> = p.rows().into_iter().map(|r| r.key).collect();
        assert_eq!(o.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(), keys);
        assert_eq!(o[0].1, Bounds { x: 0, y: 0, width: 100, height: 200 });
    }

    #[test]
    fn real_android_pick_at_a_rows_center_selects_that_row() {
        let frame = fixture("android-settings-api36.json");
        let mut p = LayoutPane::new();
        p.set_frame(frame);
        let (key, b) =
            p.overlays().into_iter().find(|(k, _)| p.node_of(k).is_some_and(|n| n.label.as_deref() == Some("Network & internet"))).unwrap();
        assert_eq!(p.pick(b.x + b.width / 2, b.y + b.height / 2).as_deref(), Some(key.as_str()));
        assert_eq!(p.pick(-5, -5), None);
    }

    #[test]
    fn hover_wins_over_selection_for_the_overlay() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        let rows = p.rows();
        p.select(Some(&rows[0].key));
        p.hover(Some(&rows[2].key));
        assert_eq!(p.highlight(), Some(Bounds { x: 0, y: 0, width: 100, height: 20 }));
        p.hover(None);
        assert_eq!(p.highlight(), Some(Bounds { x: 0, y: 0, width: 100, height: 200 }));
    }

    #[test]
    fn diff_mode_marks_added_removed_and_changed_rows() {
        let before = base(false, 60);
        // Wi-Fi's label changes, Bluetooth goes, Hotspot is new.
        let title = node("k3", "0.0.0", "text", Some("Settings"), None, [0, 0, 100, 20], vec![]);
        let wifi = node("k5", "0.1.0", "list_item", Some("Wi-Fi on"), Some("wifi"), [0, 60, 100, 40], vec![]);
        let hot = node("k7", "0.1.1", "list_item", Some("Hotspot"), Some("hot"), [0, 100, 100, 40], vec![]);
        let header = node("k2", "0.0", "group", None, None, [0, 0, 100, 20], vec![title]);
        let list = node("k4", "0.1", "list", None, Some("list"), [0, 60, 100, 140], vec![wifi, hot]);
        let after = frame(2, node("k1", "0", "application", None, None, [0, 0, 100, 200], vec![header, list]));

        let mut p = LayoutPane::new();
        p.set_frame(before);
        p.set_diff_mode(true);
        assert!(p.diff_mode());
        p.set_frame(after);
        let marks: Vec<_> = p.rows().into_iter().map(|r| (r.title, r.mark)).collect();
        let mark = |t: &str| marks.iter().find(|(title, _)| title.contains(t)).map(|(_, m)| *m).unwrap();
        assert_eq!(mark("Wi-Fi on"), Mark::Changed);
        assert_eq!(mark("Hotspot"), Mark::Added);
        assert_eq!(mark("Bluetooth"), Mark::Removed);
        assert_eq!(mark("Settings"), Mark::None);
        assert!(p.tree_text().contains("+ "), "{}", p.tree_text());
        // Off: no marks, no removed rows.
        p.set_diff_mode(false);
        assert!(p.rows().iter().all(|r| r.mark == Mark::None));
        assert_eq!(p.rows().len(), 6);
    }

    #[test]
    fn diff_mode_marks_a_moved_node() {
        let mut p = LayoutPane::new();
        p.set_frame(base(false, 60));
        p.set_diff_mode(true);
        p.set_frame(base(false, 130));
        let moved = p.rows().into_iter().find(|r| r.title.contains("Wi-Fi")).unwrap();
        assert_eq!(moved.mark, Mark::Moved);
    }

    #[test]
    fn real_frames_search_and_diff() {
        let mut p = LayoutPane::new();
        p.set_frame(real(0));
        let all = p.rows().len();
        assert!(all > 20);
        p.set_query("example domain");
        let rows = p.rows();
        assert!(rows.len() < all && rows.iter().any(|r| r.matched));
        assert!(p.selected().is_some());
        assert!(p.breadcrumbs().len() > 1);
        p.set_query("");
        p.set_diff_mode(true);
        p.set_frame(real(3));
        let diff = tree_diff::tree(&real(0), &real(3));
        assert!(!diff.is_empty());
        let rows = p.rows();
        assert!(rows.iter().any(|r| r.mark == Mark::Added), "the new window's rows are added");
        assert!(rows.iter().any(|r| r.mark == Mark::Removed && r.title.ends_with("(window gone)")));
    }
    /// A tree of about `n` nodes: a root over groups of 99 leaves. `shift` moves every 7th leaf and
    /// relabels every 11th, so a diff against the unshifted tree has changed rows.
    fn synthetic(n: usize, seq: u64, shift: i32) -> ObserveFrame {
        let mut groups = Vec::new();
        let mut count = 1;
        let mut g = 0;
        while count < n {
            let mut leaves = Vec::new();
            for l in 0..99.min(n - count) {
                let i = g * 99 + l;
                let label = if shift != 0 && i % 11 == 0 { format!("changed {i}") } else { format!("item {i}") };
                let y = if shift != 0 && i % 7 == 0 { i as i32 + shift } else { i as i32 };
                leaves.push(node(
                    &format!("k{i}"),
                    &format!("0.{g}.{l}"),
                    "list_item",
                    Some(&label),
                    Some(&format!("id{i}")),
                    [0, y, 100, 20],
                    vec![],
                ));
            }
            count += leaves.len() + 1;
            groups.push(node(&format!("g{g}"), &format!("0.{g}"), "group", None, None, [0, 0, 100, 200], leaves));
            g += 1;
        }
        frame(seq, node("root", "0", "application", None, None, [0, 0, 100, 200], groups))
    }

    fn node_count(f: &ObserveFrame) -> usize {
        f.windows.iter().filter_map(|w| w.root.as_ref()).map(|r| r.walk().len()).sum()
    }

    /// The frame of the Android observe fixture with the most nodes, and the one before it.
    fn largest_real() -> (ObserveFrame, ObserveFrame) {
        let text = include_str!("../../crates/sim-a11y/testdata/a11y-observe-android-api36.jsonl");
        let big = (0..text.lines().count()).max_by_key(|&i| node_count(&real(i))).unwrap();
        let other = if big == 0 { 1 } else { big - 1 };
        (real(other), real(big))
    }

    /// Node counts of every recorded frame in the Android observe fixture, largest last.
    fn fixture_node_counts() -> Vec<usize> {
        let text = include_str!("../../crates/sim-a11y/testdata/a11y-observe-android-api36.jsonl");
        let mut counts: Vec<usize> = (0..text.lines().count()).map(|i| node_count(&real(i))).collect();
        counts.sort_unstable();
        counts
    }

    #[test]
    fn fixture_frames_are_small() {
        // The recorded frames bound what a real screen costs here: if a larger fixture lands, the
        // budget test below should run on it too.
        let counts = fixture_node_counts();
        assert!(!counts.is_empty() && *counts.last().unwrap() < 5000, "{counts:?}");
    }

    fn median(mut v: Vec<f64>) -> f64 {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[v.len() / 2]
    }

    /// Times one step `runs` times and returns the median in milliseconds.
    fn time_ms(runs: usize, mut step: impl FnMut()) -> f64 {
        median(
            (0..runs)
                .map(|_| {
                    let t = std::time::Instant::now();
                    step();
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .collect(),
        )
    }

    /// Measurement for #3342: apply-frame, search, diff and row building against the 2 ms budget
    /// for a watch stream that applies a frame on every change. Not an assert, so a loaded runner
    /// doesn't flake; run `cargo test -p simee-desktop layout_pane_budget --release -- --ignored
    /// --nocapture` and read the lines it prints.
    #[test]
    #[ignore = "measurement: prints timings against the 2 ms budget"]
    fn layout_pane_budget() {
        const BUDGET_MS: f64 = 2.0;
        const RUNS: usize = 21;
        let (real_a, real_b) = largest_real();
        let cases = [
            ("fixture largest frame", real_a, real_b, "settings"),
            ("synthetic 5000 nodes", synthetic(5000, 1, 0), synthetic(5000, 2, 3), "item 4990"),
        ];
        for (name, a, b, query) in cases {
            let nodes = node_count(&b);

            // set_frame takes the frame by value, so the clone is timed apart and taken off.
            let cloning = time_ms(RUNS, || {
                std::hint::black_box(b.clone());
            });

            // A watch stream's step: a pane that holds frames takes the next one, dropping the oldest.
            let mut live = LayoutPane::new();
            live.set_frame(a.clone());
            live.set_frame(b.clone());
            let one = (time_ms(RUNS, || live.set_frame(b.clone())) - cloning).max(0.0);
            let mut p = LayoutPane::new();
            p.set_frame(b.clone());
            // Cold: the lowercase text is built again, as for the first query on a new frame.
            let search = time_ms(RUNS, || {
                p.set_query("");
                p.hay.clear();
                p.set_query(query);
            });
            // Every row: the search above leaves only its matches and their ancestors.
            let mut full = LayoutPane::new();
            full.set_frame(b.clone());
            let rows = time_ms(RUNS, || {
                std::hint::black_box(full.rows());
            });
            let mut d = LayoutPane::new();
            d.set_frame(a.clone());
            d.set_frame(b.clone());
            let diff = time_ms(RUNS, || {
                d.set_diff_mode(false);
                d.set_diff_mode(true);
            });
            let diff_rows = time_ms(RUNS, || {
                std::hint::black_box(d.rows());
            });
            for (step, ms) in [
                ("apply-frame (clone excluded)", one),
                ("search", search),
                ("rows", rows),
                ("diff", diff),
                ("rows in diff mode", diff_rows),
            ] {
                let verdict = if ms <= BUDGET_MS { "within" } else { "OVER" };
                println!("layout_pane {name} ({nodes} nodes) {step}: {ms:.3} ms, {verdict} the {BUDGET_MS} ms budget");
            }
        }
    }
}
