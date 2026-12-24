//! The accessibility tree (#671): one node model for both platforms, and the logic around it.
//!
//! The readers differ: Android's are `uiautomator dump` (`uiautomator.rs`) and simee's own
//! UiAutomation server (`wire.rs`, #2104), iOS's is the
//! AccessibilityPlatformTranslation tree the simulator service answers (`ax.rs`). Each converts
//! into [`A11yNode`], so the API, the CLI and the inspector see one schema. A field a platform
//! can't fill is `None` (JSON null); `docs/api.md` "a11y_tree" says which.
//!
//! Everything here is pure: reading order and ids ([`finish`]), hit-testing ([`hit`]), trimming a
//! tree to a node budget deepest first ([`trim`]), the interactive-only filter and the flat form.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod act;
pub mod android_bars;
pub mod android_press;
pub mod audit;
pub mod audit_baseline;
pub mod automobile;
pub mod ax;
pub mod ios_act;
pub mod ios_automation;
pub mod ios_ax;
pub mod ios_dupes;
pub mod ios_identity;
pub mod ios_owner;
mod ios_windows;
pub mod ios_wire;
pub mod keyboard;
pub mod observe_view;
pub mod scope;
pub mod screen;
pub mod uiautomator;
pub mod uiautomator_wire;
pub mod watch;
pub mod window_insets;
pub mod wire;
pub mod xcui_debug;

/// A box in `screen` pixels, the space `tap` takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Bounds {
    /// The box between two corners (right and bottom exclusive).
    pub fn from_corners(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { x: left, y: top, width: right.saturating_sub(left).max(0), height: bottom.saturating_sub(top).max(0) }
    }

    /// The pixel `tap` hits to activate the element: the middle of the box.
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    /// Whether the pixel is inside (the right and bottom edges aren't).
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.width > 0 && self.height > 0 && x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    /// Whether the two boxes share any area (touching edges don't count).
    pub fn intersects(&self, other: &Bounds) -> bool {
        self.width > 0
            && self.height > 0
            && other.width > 0
            && other.height > 0
            && i64::from(self.x) < i64::from(other.x) + i64::from(other.width)
            && i64::from(other.x) < i64::from(self.x) + i64::from(self.width)
            && i64::from(self.y) < i64::from(other.y) + i64::from(other.height)
            && i64::from(other.y) < i64::from(self.y) + i64::from(self.height)
    }

    pub fn area(&self) -> i64 {
        i64::from(self.width) * i64::from(self.height)
    }

    /// The part of this box inside `other`: an empty box (no width or height) where they don't overlap.
    pub fn intersection(&self, other: &Bounds) -> Bounds {
        let right = |b: &Bounds| i64::from(b.x) + i64::from(b.width);
        let bottom = |b: &Bounds| i64::from(b.y) + i64::from(b.height);
        let (left, top) = (self.x.max(other.x), self.y.max(other.y));
        let clamp = |v: i64| i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX });
        Bounds::from_corners(left, top, clamp(right(self).min(right(other))), clamp(bottom(self).min(bottom(other))))
    }
}

/// What an element is, in terms both platforms share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Application,
    Group,
    Button,
    Text,
    Image,
    TextField,
    Switch,
    Checkbox,
    Radio,
    Slider,
    Heading,
    Link,
    List,
    ListItem,
    Tab,
    ScrollView,
    Web,
    Other,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Application => "application",
            Role::Group => "group",
            Role::Button => "button",
            Role::Text => "text",
            Role::Image => "image",
            Role::TextField => "text_field",
            Role::Switch => "switch",
            Role::Checkbox => "checkbox",
            Role::Radio => "radio",
            Role::Slider => "slider",
            Role::Heading => "heading",
            Role::Link => "link",
            Role::List => "list",
            Role::ListItem => "list_item",
            Role::Tab => "tab",
            Role::ScrollView => "scroll_view",
            Role::Web => "web",
            Role::Other => "other",
        }
    }

    /// Roles a person operates (a control), whatever its actions say.
    pub fn is_control(self) -> bool {
        matches!(self, Role::Button | Role::TextField | Role::Switch | Role::Checkbox | Role::Radio | Role::Slider | Role::Link | Role::Tab)
    }
}

/// One element of the screen's accessibility tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct A11yNode {
    /// The element's path in the tree as read: `0`, `0.2`, `0.2.1`. Stable for one tree, and
    /// kept when [`trim`] or a filter removes other nodes.
    pub id: String,
    pub role: Role,
    pub label: Option<String>,
    pub value: Option<String>,
    pub hint: Option<String>,
    /// The developer's identifier (Android's `resource-id`, iOS's `accessibilityIdentifier`).
    pub identifier: Option<String>,
    /// Null when the platform gave the element no box.
    pub bounds: Option<Bounds>,
    pub enabled: Option<bool>,
    pub focusable: Option<bool>,
    /// Input focus.
    pub focused: Option<bool>,
    pub selected: Option<bool>,
    /// A switch, checkbox or radio's state; null for an element that has none.
    pub checked: Option<bool>,
    /// Null where the platform doesn't say (uiautomator's dump has no heading flag).
    pub heading: Option<bool>,
    /// What the element does when asked: `click`, `long_click`, `scroll`, `press`, `increment`...
    pub actions: Vec<String>,
    /// Position in reading order, from 0 over the whole tree.
    pub order: u32,
    /// Whether any of the element's box shows: `false` (the only value sent) for an iOS element
    /// scrolled wholly out of a scroll view or list that holds it ([`mark_clipped`]). Android's
    /// readers give such a row an empty box instead.
    #[serde(default = "shown", skip_serializing_if = "is_shown")]
    pub visible: bool,
    /// The platform's own fields (class, resource-id, package, AX role and subrole...).
    #[serde(default)]
    pub native: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<A11yNode>,
}

impl A11yNode {
    /// A node with only a role; readers fill the rest.
    pub fn new(role: Role) -> Self {
        Self {
            id: String::new(),
            role,
            label: None,
            value: None,
            hint: None,
            identifier: None,
            bounds: None,
            enabled: None,
            focusable: None,
            focused: None,
            selected: None,
            checked: None,
            heading: None,
            actions: Vec::new(),
            order: 0,
            visible: true,
            native: BTreeMap::new(),
            children: Vec::new(),
        }
    }

    /// This node's own fields without its children: a clone that doesn't copy the subtree.
    pub fn without_children(&self) -> A11yNode {
        A11yNode {
            id: self.id.clone(),
            role: self.role,
            label: self.label.clone(),
            value: self.value.clone(),
            hint: self.hint.clone(),
            identifier: self.identifier.clone(),
            bounds: self.bounds,
            enabled: self.enabled,
            focusable: self.focusable,
            focused: self.focused,
            selected: self.selected,
            checked: self.checked,
            heading: self.heading,
            actions: self.actions.clone(),
            order: self.order,
            visible: self.visible,
            native: self.native.clone(),
            children: Vec::new(),
        }
    }

    /// Whether a person can operate the element: a control role, or an action it answers to.
    pub fn is_interactive(&self) -> bool {
        self.role.is_control() || !self.actions.is_empty()
    }

    /// Nodes in this subtree, itself included.
    pub fn count(&self) -> usize {
        1 + self.children.iter().map(A11yNode::count).sum::<usize>()
    }
}

fn shown() -> bool {
    true
}

fn is_shown(visible: &bool) -> bool {
    *visible
}

/// Whether a node clips what it holds to its box: a scroll view or a list (UIKit's tables and
/// collection views are scroll views) with a box that has an area.
pub fn clips(node: &A11yNode) -> bool {
    clips_box(node.role, node.bounds)
}

/// [`clips`] for a node's role and box, whatever type holds them.
pub fn clips_box(role: Role, bounds: Option<Bounds>) -> bool {
    matches!(role, Role::ScrollView | Role::List) && bounds.is_some_and(|b| b.width > 0 && b.height > 0)
}

/// Where a walk of an iOS tree stands in the clipping ancestors ([`clips`]) around the node it is
/// at, so a row scrolled out of its list (#4190) is found the same way by the reader's
/// [`mark_clipped`] and by whatever reads the wire frame, which carries no `visible`
/// (`sim_core::selector`'s `on_screen`, #4508). Start with `ClipScope::default()` at a window's
/// root and, at each node, [`enter`](ClipScope::enter) it, ask [`hides`](ClipScope::hides), and
/// give its children [`within`](ClipScope::within).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClipScope {
    clip: Option<Bounds>,
    context: Option<u64>,
    /// In a list item that is hidden: iOS gives what is in a row it hasn't laid out a box at the
    /// list's own corner, over the rows on the screen (#4190).
    in_hidden_item: bool,
}

impl ClipScope {
    /// The scope at a node whose `native` is given: another process's view hung in the tree (an
    /// iOS node whose `window_context` differs from its parent's: the share sheet) starts
    /// unclipped, as its boxes may be in its own space.
    pub fn enter(self, native: &BTreeMap<String, Value>) -> ClipScope {
        let own = native.get("window_context").and_then(Value::as_u64);
        let other = own.is_some() && self.context.is_some() && own != self.context;
        ClipScope { clip: self.clip.filter(|_| !other), context: own.or(self.context), in_hidden_item: self.in_hidden_item && !other }
    }

    /// Whether a node with this box lies wholly outside the clip, or is in a list item that does. A
    /// node with no box or an empty one is never hidden, and one partly inside stays shown.
    pub fn hides(self, bounds: Option<Bounds>) -> bool {
        if self.in_hidden_item {
            return bounds.is_some_and(|b| b.width > 0 && b.height > 0);
        }
        matches!((self.clip, bounds), (Some(c), Some(b)) if b.width > 0 && b.height > 0 && !c.intersects(&b))
    }

    /// The scope inside a node of this role and box: a clipping node narrows it to its box.
    pub fn within(self, role: Role, bounds: Option<Bounds>) -> ClipScope {
        let in_hidden_item = self.in_hidden_item || (role == Role::ListItem && self.hides(bounds));
        let clip = match bounds.filter(|_| clips_box(role, bounds)) {
            Some(b) => Some(self.clip.map_or(b, |c| c.intersection(&b))),
            None => self.clip,
        };
        ClipScope { clip, in_hidden_item, ..self }
    }
}

/// Marks `visible: false` each node whose box lies wholly outside a clipping ancestor's ([`clips`],
/// each clip within the one around it), such as a row scrolled out of its list (#4190): iOS reads
/// every row a list has loaded, at the place it would be drawn, so a row scrolled up past the list's
/// top sits over whatever is above the list. What is in a hidden list item is hidden with it,
/// wherever its box is. A node with no box or an empty one is left as it is,
/// and a node partly inside stays visible. Another process's view hung in the tree starts
/// unclipped ([`ClipScope::enter`]). Android's trees don't need it: their readers give such a row
/// an empty box.
pub fn mark_clipped(root: &mut A11yNode) {
    fn walk(node: &mut A11yNode, scope: ClipScope) {
        let scope = scope.enter(&node.native);
        if scope.hides(node.bounds) {
            node.visible = false;
        }
        let inner = scope.within(node.role, node.bounds);
        for child in &mut node.children {
            walk(child, inner);
        }
    }
    walk(root, ClipScope::default());
}

/// Puts a freshly read tree in reading order and numbers it.
///
/// `sort` orders siblings top to bottom then left to right, which is how Android's own traversal
/// orders a view group's children (uiautomator lists them in view order); iOS already answers in
/// its accessibility order, so its reader keeps it. Ids are paths, and `order` counts the pre-order
/// walk (a container before its children).
pub fn finish(root: &mut A11yNode, sort: bool) {
    if sort {
        sort_siblings(root);
    }
    let mut next = 0;
    number(root, "0".to_string(), &mut next);
}

/// [`finish`] for a root whose children are windows in stacking order (bottom first): each
/// window's tree is put in reading order, the windows keep theirs, so a later window stays on top.
pub fn finish_windows(root: &mut A11yNode) {
    for window in &mut root.children {
        sort_siblings(window);
    }
    let mut next = 0;
    number(root, "0".to_string(), &mut next);
}

fn sort_siblings(node: &mut A11yNode) {
    // A stable sort, so ties keep the order they were read in; a level with an element that has
    // no box stays as read, since there is nothing to place it by.
    if node.children.iter().all(|c| c.bounds.is_some()) {
        node.children.sort_by_key(|c| c.bounds.map_or((0, 0), |b| (b.y, b.x)));
    }
    for child in &mut node.children {
        sort_siblings(child);
    }
}

fn number(node: &mut A11yNode, id: String, next: &mut u32) {
    node.id = id;
    node.order = *next;
    *next += 1;
    for (i, child) in node.children.iter_mut().enumerate() {
        number(child, format!("{}.{i}", node.id), next);
    }
}

/// The deepest element holding the pixel and its ancestors, outermost first (the element is
/// last). Among siblings that overlap, the later one is on top, as drawn, except that a bare
/// container (a group or view of no known kind with no label, value or action; an identifier
/// alone doesn't count, Safari names its screen-sized `CapsuleViewController`) with
/// nothing under the pixel lets the pixel through to the siblings below it (#2746: iOS lays
/// screen-sized containers over the content). Where nothing but bare containers holds the pixel,
/// the topmost deepest one answers. A node scrolled out of sight (`visible: false`) never answers.
/// `None` when the pixel is outside the root.
pub fn hit(root: &A11yNode, x: i32, y: i32) -> Option<Vec<&A11yNode>> {
    let mut path = Vec::new();
    // Only the root itself: no element below it took the pixel, so the bare containers answer.
    if descend(root, x, y, &mut path, true) && path.len() > 1 {
        return Some(path);
    }
    path.clear();
    descend(root, x, y, &mut path, false).then_some(path)
}

/// A container that only lays out others: nothing a person reads or operates (a developer's
/// identifier alone doesn't make it either).
fn bare(node: &A11yNode) -> bool {
    matches!(node.role, Role::Group | Role::Other) && node.actions.is_empty() && node.label.is_none() && node.value.is_none()
}

fn descend<'a>(node: &'a A11yNode, x: i32, y: i32, path: &mut Vec<&'a A11yNode>, pass_bare: bool) -> bool {
    // A node without a box (a grouping container) neither claims the pixel nor hides its children,
    // nor does one scrolled out of sight ([`mark_clipped`]).
    let inside = !node.visible || node.bounds.is_none_or(|b| b.contains(x, y));
    // A copy of another element (iOS lists some twice, #4453) doesn't answer: the original does.
    if !inside || ios_dupes::is_duplicate(node) {
        return false;
    }
    path.push(node);
    for child in node.children.iter().rev() {
        if descend(child, x, y, path, pass_bare) {
            return true;
        }
    }
    // A box-less node with no hit below doesn't count as the answer, nor (when passing bare
    // containers through) a bare one.
    if node.bounds.is_none() || !node.visible || (pass_bare && bare(node)) {
        path.pop();
        return false;
    }
    true
}

/// Trims the tree to at most `max` nodes, removing the deepest nodes first (later siblings before
/// earlier ones at one depth). Returns how many were removed.
pub fn trim(root: &mut A11yNode, max: usize) -> usize {
    let max = max.max(1);
    let total = root.count();
    let mut excess = total.saturating_sub(max);
    let removed = excess;
    while excess > 0 {
        let depth = max_depth(root);
        if depth == 0 {
            break;
        }
        let before = excess;
        prune_leaves(root, 0, depth, &mut excess);
        if excess == before {
            break;
        }
    }
    removed - excess
}

fn max_depth(node: &A11yNode) -> usize {
    node.children.iter().map(|c| 1 + max_depth(c)).max().unwrap_or(0)
}

/// Removes leaves at `target` depth, last first, while `budget` lasts.
fn prune_leaves(node: &mut A11yNode, depth: usize, target: usize, budget: &mut usize) {
    if depth + 1 == target {
        while *budget > 0 && node.children.last().is_some_and(|c| c.children.is_empty()) {
            node.children.pop();
            *budget -= 1;
        }
        return;
    }
    for child in node.children.iter_mut().rev() {
        if *budget == 0 {
            return;
        }
        prune_leaves(child, depth + 1, target, budget);
    }
}

/// Keeps the interactive elements and the ancestors that lead to them. `false` when nothing in
/// the subtree is interactive (the caller drops it).
pub fn retain_interactive(node: &mut A11yNode) -> bool {
    node.children.retain_mut(retain_interactive);
    node.is_interactive() || !node.children.is_empty()
}

/// An element as the flat form lists it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FlatNode {
    #[serde(flatten)]
    pub node: A11yNode,
    /// The enclosing element's id; null for the root.
    pub parent: Option<String>,
    pub depth: usize,
}

/// The tree as a list in reading order, each node without children.
pub fn flatten(root: &A11yNode) -> Vec<FlatNode> {
    fn walk(node: &A11yNode, parent: Option<&str>, depth: usize, out: &mut Vec<FlatNode>) {
        out.push(FlatNode { node: node.without_children(), parent: parent.map(str::to_string), depth });
        for child in &node.children {
            walk(child, Some(&node.id), depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(root, None, 0, &mut out);
    out
}

/// Keeps the windows of `package` (the dump's window roots carry `native.package`) and renumbers.
/// When none belongs to it, the packages that are on screen.
pub fn retain_package(root: &mut A11yNode, package: &str) -> Result<(), Vec<String>> {
    let package_of = |n: &A11yNode| n.native.get("package").and_then(Value::as_str).map(str::to_string);
    if !root.children.iter().any(|c| package_of(c).as_deref() == Some(package)) {
        let mut seen: Vec<String> = root.children.iter().filter_map(package_of).collect();
        seen.dedup();
        return Err(seen);
    }
    root.children.retain(|c| package_of(c).as_deref() == Some(package));
    finish(root, false);
    Ok(())
}

/// The `window_kind` of the software keyboard's window root in a tree read through simee's UI
/// reader (`ObserveFrame::a11y_tree`); a dump marks no window's kind.
pub const KEYBOARD_WINDOW: &str = "keyboard";

/// Whether `window` (a child of the root) is the software keyboard's.
pub fn is_keyboard_window(window: &A11yNode) -> bool {
    window.native.get("window_kind").and_then(Value::as_str) == Some(KEYBOARD_WINDOW)
}

/// Drops the software keyboard's windows ([`is_keyboard_window`]). The other windows keep their
/// ids (paths) and `order`, so a node's id still means what `a11y_tree`'s says; `order` has a gap.
/// How many went.
pub fn drop_keyboard_windows(root: &mut A11yNode) -> usize {
    let before = root.children.len();
    root.children.retain(|w| !is_keyboard_window(w));
    before - root.children.len()
}

/// The element with `id`, wherever it is.
pub fn find<'a>(root: &'a A11yNode, id: &str) -> Option<&'a A11yNode> {
    if root.id == id {
        return Some(root);
    }
    root.children.iter().find_map(|c| find(c, id))
}

#[cfg(test)]
mod tests;
