//! AutoMobile's view-hierarchy rules (#2114), applied to the trees simee's UI reader sends, so
//! `a11y_tree` read through the reader keeps the nodes AutoMobile's CtrlProxy keeps
//! (`docs/observe.md` "The tree read through the reader"). The source is
//! `ondevice/android/control-proxy/src/main/kotlin/dev/jasonpearson/automobile/ctrlproxy/`:
//! `ViewHierarchyExtractor.kt` (`extractFromAllWindows`, `extractNodeInfo`, `meetsFilterCriteria`,
//! `optimizeHierarchy`, `optimizeWindowRoot`, `pickPrimaryAppWindowId`, `windowsForDisplay`),
//! `OcclusionCalculator.kt` and `OcclusionGeometry.kt`, with `HierarchyController.kt`'s defaults:
//! no text filter, the display's real size as the screen, occlusion on, `disableAllFiltering`
//! off, and wrapper pruning (`BaselineWrapperPruning.kt`) on from API 30.
//!
//! In order, per window: [`extract`] (off-screen subtrees, empty zero-area nodes and leaves that
//! meet no criterion go), then [`optimize_window_root`] (bounds-only wrappers that can't be
//! operated give way to their children); across windows, [`occlude`] (a node 95% covered by later
//! windows' nodes goes, with its subtree). Nodes aren't dropped for `visible_to_user` or for not
//! being important for accessibility: AutoMobile reads with `flagIncludeNotImportantViews` and
//! never reads `isVisibleToUser` to filter. A read stops at [`MAX_DEPTH`] and [`MAX_NODES`]
//! (`HierarchySnapshotOptions`' defaults, [`Budget`]).

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use super::{A11yNode, Bounds};

/// `ViewHierarchyExtractor.MAX_CHILDREN`: children past it aren't read.
pub const MAX_CHILDREN: usize = 256;
/// `HierarchySnapshotOptions.maxDepth`: nodes deeper than this (a window root is depth 0) aren't read.
pub const MAX_DEPTH: usize = 100;
/// `HierarchySnapshotOptions.maxNodes`: one read visits at most this many nodes, across its windows.
pub const MAX_NODES: usize = 10_000;
/// `OcclusionCalculator.OCCLUSION_THRESHOLD`: covered this much, a node is hidden.
pub const OCCLUSION_THRESHOLD: f64 = 0.95;
/// `BASELINE_WRAPPER_PRUNING_MIN_SDK`: wrapper pruning is on from this API level.
pub const PRUNING_MIN_API: u32 = 30;

/// `NodeFieldNames.actions`: the actions AutoMobile names; any other (simee's `custom:` ones,
/// `show_on_screen`, `scroll_down`...) AutoMobile drops, so it keeps no node.
const NAMED_ACTIONS: [&str; 22] = [
    "accessibility_focus",
    "clear_accessibility_focus",
    "clear_focus",
    "clear_selection",
    "click",
    "collapse",
    "copy",
    "cut",
    "dismiss",
    "expand",
    "focus",
    "long_click",
    "next_at_movement_granularity",
    "next_html_element",
    "paste",
    "previous_at_movement_granularity",
    "previous_html_element",
    "scroll_backward",
    "scroll_forward",
    "select",
    "set_selection",
    "set_text",
];

/// `NodeFieldNames.baselineAccessibilityActions`: with pruning on, these alone keep no node.
const BASELINE_ACTIONS: [&str; 4] = ["select", "clear_selection", "accessibility_focus", "clear_accessibility_focus"];

/// `NodeFieldNames.inputTypes`' keys: an input type AutoMobile names (the whole value, class and
/// variation together); any other it leaves out, so it keeps no node.
const NAMED_INPUT_TYPES: [i64; 18] = [1, 2, 3, 4, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0];

/// The string fields `hasStringCriteria` reads, as simee's reader names them in `native`
/// (`test-tag` is Compose's `testTag` and `container-title` API 34's `containerTitle`). Its `role`
/// is never set at extraction.
const STRING_FIELDS: [&str; 10] =
    ["text", "desc", "resource-id", "test-tag", "unique_id", "container-title", "state_description", "error", "tooltip", "pane_title"];

/// How AutoMobile's rules are applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// `pruneBaselineWrappers`: on from API 30 (`BaselineWrapperPruning.kt`).
    pub prune_wrappers: bool,
}

impl Rules {
    /// The rules for a device at `api`; an unknown level takes the API 30+ rules.
    pub fn for_api(api: Option<u32>) -> Rules {
        Rules { prune_wrappers: api.is_none_or(|a| a == 0 || a >= PRUNING_MIN_API) }
    }
}

fn flags(n: &A11yNode) -> impl Iterator<Item = &str> {
    n.native.get("flags").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

fn has_flag(n: &A11yNode, flag: &str) -> bool {
    flags(n).any(|f| f == flag)
}

fn non_blank(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
}

/// `meetsFilterCriteria` with no text filter: a string AutoMobile reads, an interaction flag, or
/// an accessibility feature.
pub fn meets_criteria(n: &A11yNode, rules: Rules) -> bool {
    let strings = STRING_FIELDS.iter().any(|f| non_blank(n.native.get(*f))) || n.hint.as_deref().is_some_and(|h| !h.trim().is_empty());
    let booleans = flags(n).any(|f| {
        matches!(f, "clickable" | "scrollable" | "focusable" | "focused" | "checkable" | "checked" | "selected" | "long_clickable")
    });
    strings || booleans || has_features(n, rules)
}

/// `hasAccessibilityFeatures`.
fn has_features(n: &A11yNode, rules: Rules) -> bool {
    let present = |k: &str| n.native.get(k).is_some_and(|v| !v.is_null());
    let live = n.native.get("live_region").and_then(Value::as_i64).is_some_and(|m| m != 0);
    let input = n.native.get("input_type").and_then(Value::as_i64).is_some_and(|t| NAMED_INPUT_TYPES.contains(&t));
    let named = n.actions.iter().filter(|a| NAMED_ACTIONS.contains(&a.as_str()));
    let actions = if rules.prune_wrappers { named.into_iter().any(|a| !BASELINE_ACTIONS.contains(&a.as_str())) } else { named.count() > 0 };
    // The reader's `extras` flag: extras that count with pruning on (none of androidx's SPANS_
    // keys, no all-false compat bitmask). Below API 30 those count too, which the flag can't say.
    (rules.prune_wrappers && has_flag(n, "accessibility_focused"))
        || has_flag(n, "heading")
        || live
        || present("collection")
        || present("collection_item")
        || present("range")
        || input
        || actions
        || has_flag(n, "extras")
}

/// `ElementBounds.hasZeroArea`.
fn zero_area(b: Option<Bounds>) -> bool {
    b.is_none_or(|b| b.width <= 0 || b.height <= 0)
}

/// `ElementBounds.isCompletelyOffscreen` against a screen `(width, height)`; no screen, or one
/// without a size, filters nothing.
fn offscreen(b: Option<Bounds>, screen: Option<(i32, i32)>) -> bool {
    let (Some(b), Some((w, h))) = (b, screen) else { return false };
    if w <= 0 || h <= 0 {
        return false;
    }
    // Wide, so a malformed box near `i32::MAX` can't overflow.
    let (x, y) = (i64::from(b.x), i64::from(b.y));
    x + i64::from(b.width) < 0 || x > i64::from(w) || y + i64::from(b.height) < 0 || y > i64::from(h)
}

/// `HierarchySnapshotBudget`: one read's node and depth limits, shared by its windows in turn
/// ([`Budget::open_scope`] per window). Each window not yet read keeps a reservation of
/// `max_nodes / (2 x slots)` nodes, so a large window early in the list can't starve the later ones.
#[derive(Clone, Debug)]
pub struct Budget {
    max_depth: usize,
    max_nodes: usize,
    reservation: usize,
    remaining_slots: usize,
    nodes: usize,
    /// The node count the open scope may reach.
    limit: usize,
    reasons: BTreeSet<&'static str>,
}

impl Budget {
    /// AutoMobile's defaults ([`MAX_DEPTH`], [`MAX_NODES`]) over `slots` windows.
    pub fn new(slots: usize) -> Budget {
        Budget::with_limits(MAX_DEPTH, MAX_NODES, slots)
    }

    pub fn with_limits(max_depth: usize, max_nodes: usize, slots: usize) -> Budget {
        let (max_nodes, slots) = (max_nodes.max(1), slots.max(1));
        Budget {
            max_depth,
            max_nodes,
            reservation: (max_nodes / (2 * slots)).max(1),
            remaining_slots: slots,
            nodes: 0,
            limit: max_nodes,
            reasons: BTreeSet::new(),
        }
    }

    /// `openScope`: the next window's share. `reserved`: it takes one of the slots.
    pub fn open_scope(&mut self, reserved: bool) {
        if reserved {
            self.remaining_slots = self.remaining_slots.saturating_sub(1);
        }
        let held = self.max_nodes.min(self.remaining_slots.saturating_mul(self.reservation));
        self.limit = self.max_nodes - held;
    }

    /// `enter`: whether a node at `depth` may be read (and counts it if so).
    fn enter(&mut self, depth: usize) -> bool {
        let reason = if depth > self.max_depth {
            "max_depth"
        } else if self.nodes >= self.limit {
            "max_nodes"
        } else {
            self.nodes += 1;
            return true;
        };
        self.reasons.insert(reason);
        false
    }

    /// Why the read stopped short (`max_children`, `max_depth`, `max_nodes`), empty when it didn't.
    pub fn reasons(&self) -> Vec<&'static str> {
        self.reasons.iter().copied().collect()
    }
}

/// `extractNodeInfo`: `node` as AutoMobile reads it, `None` when it keeps nothing of it. A node
/// wholly off `screen` goes with its subtree; a zero-area one goes unless a child stays; a node
/// with no children (of the first [`MAX_CHILDREN`]) goes unless it meets the criteria. One window
/// read alone, within AutoMobile's default [`Budget`].
pub fn extract(node: &A11yNode, screen: Option<(i32, i32)>, rules: Rules) -> Option<A11yNode> {
    let mut budget = Budget::new(1);
    budget.open_scope(true);
    extract_within(node, screen, rules, &mut budget, 0)
}

/// [`extract`] of a node at `depth` within `budget`'s open scope: a node past the budget isn't
/// read, as if it weren't there.
pub fn extract_within(node: &A11yNode, screen: Option<(i32, i32)>, rules: Rules, budget: &mut Budget, depth: usize) -> Option<A11yNode> {
    if !budget.enter(depth) || offscreen(node.bounds, screen) {
        return None;
    }
    if node.children.len() > MAX_CHILDREN {
        budget.reasons.insert("max_children");
    }
    let read = &node.children[..node.children.len().min(MAX_CHILDREN)];
    let children: Vec<A11yNode> = read.iter().filter_map(|c| extract_within(c, screen, rules, budget, depth + 1)).collect();
    if zero_area(node.bounds) && children.is_empty() {
        return None;
    }
    if read.is_empty() && !meets_criteria(node, rules) {
        return None;
    }
    let mut kept = node.without_children();
    kept.children = children;
    Some(kept)
}

/// `tree` (a window root and its subtree) clipped to its window's `bounds`: each box becomes its
/// part inside the window, and a node with nothing inside and no child left goes. The root stays.
/// A window whose bounds are empty clips nothing. AutoMobile doesn't clip; simee does so a
/// window root that overstates its window (Gboard's spans the screen above the keyboard) can't
/// claim pixels of the windows below it (`hit`) or be audited where it isn't drawn.
pub fn clip_to_window(tree: &mut A11yNode, window: Bounds) {
    fn clip_node(node: &mut A11yNode, window: &Bounds) -> bool {
        node.children.retain_mut(|c| clip_node(c, window));
        let Some(b) = node.bounds else { return true };
        let inside = b.intersection(window);
        node.bounds = Some(inside);
        !zero_area(Some(inside)) || !node.children.is_empty() || zero_area(Some(b))
    }
    if zero_area(Some(window)) {
        return;
    }
    clip_node(tree, &window);
}

/// `optimizeHierarchy`: a node that meets no criterion and can't be operated (clicked, focused,
/// selected, long-clicked) gives way to its children, and goes when it has none.
pub fn optimize(node: A11yNode, rules: Rules) -> Vec<A11yNode> {
    let wrapper = !meets_criteria(&node, rules);
    let interactive = flags(&node).any(|f| matches!(f, "clickable" | "focusable" | "selected" | "long_clickable"));
    let mut node = node;
    let children: Vec<A11yNode> = std::mem::take(&mut node.children).into_iter().flat_map(|c| optimize(c, rules)).collect();
    if wrapper && !interactive {
        return children;
    }
    node.children = children;
    vec![node]
}

/// `optimizeWindowRoot` then `wrapOptimizedElements`: with pruning on, the window root stays and
/// only its descendants are optimized; without, the root is optimized too, and several nodes left
/// at the top go under one bare node. `None` when nothing is left.
pub fn optimize_window_root(root: A11yNode, rules: Rules) -> Option<A11yNode> {
    if rules.prune_wrappers {
        let mut root = root;
        root.children = std::mem::take(&mut root.children).into_iter().flat_map(|c| optimize(c, rules)).collect();
        return Some(root);
    }
    let mut top = optimize(root, rules);
    match top.len() {
        0 => None,
        1 => top.pop(),
        _ => {
            let mut bare = A11yNode::new(super::Role::Group);
            bare.children = top;
            Some(bare)
        }
    }
}

/// One window's processed tree, for [`occlude`].
#[derive(Clone, Debug)]
pub struct Captured {
    pub id: i64,
    pub layer: i64,
    /// An input method window: never an occluder of another window's nodes.
    pub keyboard: bool,
    /// The window's bounds; occluders are clipped to them unless they're missing or empty.
    pub bounds: Option<Bounds>,
    pub tree: A11yNode,
}

/// `[left, top, right, bottom)` of a box.
type Rect = (i32, i32, i32, i32);

fn rect(b: Bounds) -> Rect {
    // Saturating, so a malformed box near `i32::MAX` can't overflow.
    (b.x, b.y, b.x.saturating_add(b.width), b.y.saturating_add(b.height))
}

/// `OcclusionGeometry.intersectBounds`.
fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let r = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
    (r.0 < r.2 && r.1 < r.3).then_some(r)
}

/// `OcclusionGeometry.clipOccluderBounds`.
fn clip(b: Rect, window: Option<Bounds>) -> Option<Rect> {
    match window {
        Some(w) if !zero_area(Some(w)) => intersect(b, rect(w)),
        _ => Some(b),
    }
}

/// `OcclusionGeometry.calculateUnionArea`, the same sweep, stopping once the area reaches
/// `max_area` (so a result past it is only "at least").
pub fn union_area(rects: &[Rect], max_area: Option<i64>) -> i64 {
    let mut events: Vec<(i32, i32, i32, bool)> = rects.iter().flat_map(|r| [(r.0, r.1, r.3, true), (r.2, r.1, r.3, false)]).collect();
    events.sort_by_key(|e| e.0);
    let Some(first) = events.first() else { return 0 };
    let mut active: Vec<(i32, i32)> = Vec::new();
    let mut previous = first.0;
    let mut area = 0i64;
    for (x, y1, y2, open) in events {
        let dx = i64::from(x) - i64::from(previous);
        if dx > 0 && !active.is_empty() {
            let mut sorted = active.clone();
            sorted.sort_by_key(|i| i.0);
            let (mut length, mut start, mut end) = (0i64, sorted[0].0, sorted[0].1);
            for &(s, e) in &sorted[1..] {
                if s > end {
                    length += i64::from(end) - i64::from(start);
                    (start, end) = (s, e);
                } else {
                    end = end.max(e);
                }
            }
            length += i64::from(end) - i64::from(start);
            area += length * dx;
            if max_area.is_some_and(|m| area >= m) {
                return area;
            }
        }
        if open {
            active.push((y1, y2));
        } else if let Some(i) = active.iter().position(|&a| a == (y1, y2)) {
            active.remove(i);
        }
        previous = x;
    }
    area
}

/// A node's place for occlusion: its window (index into the entries), its pre-order index in that
/// window, its box.
struct Placed {
    window: usize,
    order: usize,
    bounds: Rect,
    layer: i64,
}

/// Collects `node`'s subtree post-order (as `collectOcclusionNodes` adds them), each with its
/// pre-order index; zero-area nodes take an index but no place.
fn collect(node: &A11yNode, window: usize, layer: i64, next: &mut usize, out: &mut Vec<Placed>) {
    let order = *next;
    *next += 1;
    for c in &node.children {
        collect(c, window, layer, next, out);
    }
    if let Some(b) = node.bounds.filter(|b| !zero_area(Some(*b))) {
        out.push(Placed { window, order, bounds: rect(b), layer });
    }
}

/// `applyOcclusion`: with more than one window, a node (other than a window root) that later
/// windows' nodes cover by [`OCCLUSION_THRESHOLD`] or more goes, with its subtree. Nodes are
/// ordered by window layer, then pre-order index (windows in the order given break ties); a
/// node's occluders are the nodes after it in another window that isn't a keyboard, each clipped
/// to its window's bounds. Nodes of one window never occlude each other.
pub fn occlude(windows: &mut [Captured]) {
    if windows.len() < 2 {
        return;
    }
    let mut placed = Vec::new();
    for (i, w) in windows.iter().enumerate() {
        collect(&w.tree, i, w.layer, &mut 0, &mut placed);
    }
    // A stable sort, as Kotlin's `sortedWith`.
    placed.sort_by_key(|p| (p.layer, p.order));
    let clipped: Vec<Option<Rect>> = placed.iter().map(|p| clip(p.bounds, windows[p.window].bounds)).collect();
    let mut hidden: HashSet<(usize, usize)> = HashSet::new();
    for (i, node) in placed.iter().enumerate() {
        let (l, t, r, b) = node.bounds;
        let total = (i64::from(r) - i64::from(l)) * (i64::from(b) - i64::from(t));
        if total <= 0 {
            continue;
        }
        let covering: Vec<Rect> = placed
            .iter()
            .zip(&clipped)
            .skip(i + 1)
            .filter(|(o, _)| o.window != node.window && !windows[o.window].keyboard)
            .filter_map(|(_, c)| intersect(node.bounds, (*c)?))
            .collect();
        if covering.is_empty() {
            continue;
        }
        let max_area = (total as f64 * OCCLUSION_THRESHOLD) as i64;
        let covered = union_area(&covering, Some(max_area));
        if covered as f64 / total as f64 >= OCCLUSION_THRESHOLD {
            hidden.insert((node.window, node.order));
        }
    }
    for (i, w) in windows.iter_mut().enumerate() {
        let mut next = 1;
        let children = std::mem::take(&mut w.tree.children);
        w.tree.children = children.into_iter().filter_map(|c| unhide(c, i, &hidden, &mut next)).collect();
    }
}

/// `filterOccludedHierarchy` below a window root: `node` without its hidden subtrees.
fn unhide(node: A11yNode, window: usize, hidden: &HashSet<(usize, usize)>, next: &mut usize) -> Option<A11yNode> {
    let order = *next;
    *next += 1;
    let mut node = node;
    let children = std::mem::take(&mut node.children);
    node.children = children.into_iter().filter_map(|c| unhide(c, window, hidden, next)).collect();
    (!hidden.contains(&(window, order))).then_some(node)
}

/// A window as `pickPrimaryAppWindowId` sees it.
#[derive(Clone, Copy, Debug)]
pub struct WindowMeta {
    pub id: i64,
    /// `TYPE_APPLICATION`.
    pub app: bool,
    /// `TYPE_INPUT_METHOD`.
    pub keyboard: bool,
    pub layer: i64,
    pub has_root: bool,
    pub focused: bool,
    pub active: bool,
}

/// `pickPrimaryAppWindowId`: the focused application window (the topmost when several); with the
/// keyboard up or no window focused, the active application window with a root, else the topmost
/// one with a root; `None` when another kind of window has focus (the caller then takes the active
/// window).
pub fn primary_window(windows: &[WindowMeta]) -> Option<i64> {
    let (mut ime, mut any_focused) = (false, false);
    let (mut focused, mut focused_layer) = (None, i64::MIN);
    let (mut active, mut top, mut top_layer) = (None, None, i64::MIN);
    for w in windows {
        any_focused |= w.focused;
        if w.keyboard && w.has_root {
            ime = true;
        }
        if w.app {
            if w.has_root && w.active {
                active = Some(w.id);
            }
            if w.has_root && w.layer > top_layer {
                (top, top_layer) = (Some(w.id), w.layer);
            }
            if w.focused && w.layer > focused_layer {
                (focused, focused_layer) = (Some(w.id), w.layer);
            }
        }
    }
    if focused.is_some() {
        return focused;
    }
    if ime || !any_focused { active.or(top) } else { None }
}

#[cfg(test)]
#[path = "automobile_tests.rs"]
mod tests;
