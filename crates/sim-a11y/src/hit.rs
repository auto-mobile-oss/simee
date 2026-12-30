//! Which element holds a pixel (#671, #4749, #4852): the one walk behind `a11y_element` (over an
//! [`A11yNode`] tree) and `hit_test` (over the wire frame's [`Node`]s), so both answer the same
//! control.

use serde_json::Value;

use super::{A11yNode, Bounds, Role, ios_dupes, wire::Node};

/// An element of either tree, as the walk reads it.
pub(crate) trait Hit: Sized {
    fn role(&self) -> Role;
    fn bounds(&self) -> Option<Bounds>;
    fn children(&self) -> &[Self];
    /// It has neither a label nor a value.
    fn says_nothing(&self) -> bool;
    fn acts(&self) -> bool;
    fn native(&self, key: &str) -> Option<&Value>;
    /// Scrolled out of sight: it doesn't answer (what it holds may).
    fn out_of_sight(&self) -> bool {
        false
    }
}

fn empty(text: Option<&String>) -> bool {
    text.is_none_or(String::is_empty)
}

impl Hit for A11yNode {
    fn role(&self) -> Role {
        self.role
    }
    fn bounds(&self) -> Option<Bounds> {
        self.bounds
    }
    fn children(&self) -> &[Self] {
        &self.children
    }
    fn says_nothing(&self) -> bool {
        empty(self.label.as_ref()) && empty(self.value.as_ref())
    }
    fn acts(&self) -> bool {
        !self.actions.is_empty()
    }
    fn native(&self, key: &str) -> Option<&Value> {
        self.native.get(key)
    }
    fn out_of_sight(&self) -> bool {
        !self.visible
    }
}

impl Hit for Node {
    fn role(&self) -> Role {
        self.role
    }
    fn bounds(&self) -> Option<Bounds> {
        self.bounds
    }
    fn children(&self) -> &[Self] {
        &self.children
    }
    fn says_nothing(&self) -> bool {
        empty(self.label.as_ref()) && empty(self.value.as_ref())
    }
    fn acts(&self) -> bool {
        !self.actions.is_empty()
    }
    fn native(&self, key: &str) -> Option<&Value> {
        self.native.get(key)
    }
}

/// The classes UIKit lays over an iOS app's content that hand on every touch not on their
/// contents, or only mirror another view's drawing (a portal).
pub(crate) const PASS_THROUGH: [&str; 3] = ["_UITouchPassthroughView", "_UIFloatingBarContainerView", "_UIPortalView"];

/// UIKit's scroll bar: drawn only while its view scrolls, and a tap goes to what is under it.
pub(crate) const SCROLL_BAR: &str = "_UIScrollViewScrollIndicator";

/// A container that only lays out others: a group (or a view of no known kind) with no action
/// that says nothing (a developer's identifier alone doesn't count, Safari names its screen-sized
/// `CapsuleViewController`), is as large as the `window`, or is of a [`PASS_THROUGH`] class. iOS
/// 27.2 lays a floating bar's container, labeled "Toolbar", over a whole list, and a section's
/// background, thousands of pixels tall, over its heading.
fn lays_out<N: Hit>(node: &N, window: Option<Bounds>) -> bool {
    matches!(node.role(), Role::Group | Role::Other)
        && !node.acts()
        && (node.says_nothing()
            || node.bounds().is_some() && node.bounds() == window
            || node.native("class").and_then(Value::as_str).is_some_and(|c| PASS_THROUGH.contains(&c)))
}

fn scroll_bar<N: Hit>(node: &N) -> bool {
    node.native("class").and_then(Value::as_str) == Some(SCROLL_BAR)
}

/// The path from `root` to the deepest element holding the pixel, outermost first. Among siblings
/// that overlap the later is on top, as drawn, except that a container that only lays out others
/// lets the pixel through to what is below it ([`lays_out`]), as does a [`SCROLL_BAR`]. Where nothing but those holds the
/// pixel, the topmost deepest one answers. An element `shown` refuses is passed over with its
/// subtree, as is a copy of another (#4453).
pub(crate) fn path<'a, N: Hit>(root: &'a N, x: i32, y: i32, shown: &dyn Fn(&N) -> bool) -> Option<Vec<&'a N>> {
    let mut path = Vec::new();
    // Only the root itself: no element below it took the pixel, so the containers answer.
    if descend(root, x, y, shown, Some(root.bounds()), &mut path) && path.len() > 1 {
        // The picture a button draws is the button's (a tab's icon), as the system's hit test has it.
        if let [.., button, picture] = path[..]
            && button.role() == Role::Button
            && !picture.acts()
            && picture.native("class").is_some_and(|c| c == "UIImageView")
        {
            path.pop();
        }
        return Some(path);
    }
    top(root, x, y, shown)
}

/// A split view's column (a sidebar, the page beside it).
const SPLIT_COLUMN: &str = "_UISplitViewControllerAdaptiveColumnView";

/// The dialog a web page's `alert`, `confirm` or `prompt` shows in Safari, as large as the page. iOS
/// 27.2 lists it before the page it is drawn over.
const PAGE_DIALOG: &str = "SFDialogView";

/// `node`'s children, topmost first: the later over the earlier, but a page's dialog over the page
/// ([`PAGE_DIALOG`]), and a split view's narrower column over a wider one it lies on. iOS 27.2 lists Settings' page, as wide as the screen, after the
/// sidebar drawn over its left part (an unfolded iPhone Duo, #3055).
fn topmost_first<N: Hit>(node: &N) -> Vec<&N> {
    let mut children: Vec<&N> = node.children().iter().rev().collect();
    let column = |c: &N| c.native("class").and_then(Value::as_str) == Some(SPLIT_COLUMN);
    let slots: Vec<usize> = (0..children.len()).filter(|&i| column(children[i])).collect();
    let mut columns: Vec<&N> = slots.iter().map(|&i| children[i]).collect();
    // Stable: columns as wide as each other stay as listed.
    columns.sort_by_key(|c| c.bounds().map_or(i32::MAX, |b| b.width));
    for (slot, c) in slots.into_iter().zip(columns) {
        children[slot] = c;
    }
    // Stable: the rest stay as listed.
    children.sort_by_key(|c| c.native("class").and_then(Value::as_str) != Some(PAGE_DIALOG));
    children
}

/// [`path`] with no container passed over: strictly the topmost deepest element.
pub(crate) fn top<'a, N: Hit>(root: &'a N, x: i32, y: i32, shown: &dyn Fn(&N) -> bool) -> Option<Vec<&'a N>> {
    let mut path = Vec::new();
    descend(root, x, y, shown, None, &mut path).then_some(path)
}

/// `past` is the window's box when containers are passed over.
fn descend<'a, N: Hit>(
    node: &'a N,
    x: i32,
    y: i32,
    shown: &dyn Fn(&N) -> bool,
    past: Option<Option<Bounds>>,
    path: &mut Vec<&'a N>,
) -> bool {
    // An element without a box (a grouping container) neither claims the pixel nor hides its
    // children, nor does one of an empty box (iOS keeps the Home Screen's icons and Safari's toolbar
    // buttons under a view of no size, #5134) or one scrolled out of sight.
    let boxless = node.bounds().is_none_or(|b| b.width <= 0 || b.height <= 0);
    let inside = boxless || node.out_of_sight() || node.bounds().is_none_or(|b| b.contains(x, y));
    if !inside || !shown(node) || node.native(ios_dupes::DUPLICATE_OF).is_some() {
        return false;
    }
    path.push(node);
    if topmost_first(node).into_iter().any(|c| descend(c, x, y, shown, past, path)) {
        return true;
    }
    if boxless || node.out_of_sight() || past.is_some_and(|window| lays_out(node, window) || scroll_bar(node)) {
        path.pop();
        return false;
    }
    true
}

#[cfg(test)]
#[path = "hit_tests.rs"]
mod tests;
