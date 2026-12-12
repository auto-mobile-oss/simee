//! Focus identity (#3715): tell, across reads, whether a D-pad press moved focus, changed the
//! focused control's own value, or did nothing.
//!
//! Ported from AutoMobile's `FocusIdentity.ts` (commit `70ee1eb20e`, #17209, #17315, #17739,
//! #17773, #18255). [`focus_key`] keys the focused control by resource id, label, bounds and the
//! label of what it contains, so a recycler row that keeps its bounds while the list scrolls
//! under it reads as another control. [`FocusIdentity`] then applies the rule: a press that
//! changes only the control's own label (a slider going from 50% to 49%) while its id, class and
//! bounds and the screen around it stay put did not move focus, while a fixed-slot row whose
//! neighbors shift did. [`changed_own_range`] is the narrower check on a control's `range` alone,
//! tolerating the one- or two-pixel shift of a scroll-into-view settle.
//!
//! A read is a [`FocusScreen`]: the focused node and the flat list of nodes on screen. Nodes
//! carry their Android fields in `native`: `text`, `desc`, `class` and `range` (the
//! `range-info` of `AccessibilityNodeInfo`), with `identifier` as the resource id.
//! [`crate::focus_nav`]'s loop doesn't use this yet.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use sim_a11y::{A11yNode, Bounds};

use crate::focus_nav::Direction;

/// One read of the screen: the node holding focus and every node on screen (the focused one
/// included, as the platform lists it).
#[derive(Clone, Debug, Default)]
pub struct FocusScreen {
    pub focused: Option<A11yNode>,
    pub elements: Vec<A11yNode>,
}

/// What a press did, from two successive reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Another control holds focus (the first read counts: focus is now somewhere).
    Moved,
    /// The same control holds focus and its own value changed (a slider adjusting).
    AdjustedInPlace,
    /// The same control holds focus, unchanged.
    Unchanged,
}

/// One read's answer from [`FocusIdentity::observe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    /// The focus key: the control's label key, or `adjustable|<position>` once the control is
    /// known to change its label in place. Empty when nothing holds focus.
    pub key: String,
    /// The key the previous read used for the same control, when its label changed in place.
    pub replaces: Option<String>,
    pub change: Change,
}

/// The four edges of a node's box; a node with no box sits at the origin with no area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Edges {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Edges {
    fn of(node: &A11yNode) -> Self {
        let Bounds { x, y, width, height } = node.bounds.unwrap_or_default();
        Self { left: x, top: y, right: x + width, bottom: y + height }
    }

    /// Whether `inner` has area and lies within `self`.
    fn contains(self, inner: Edges) -> bool {
        inner.right > inner.left
            && inner.bottom > inner.top
            && self.left <= inner.left
            && self.top <= inner.top
            && self.right >= inner.right
            && self.bottom >= inner.bottom
    }

    /// Every edge differs by at most `epsilon` pixels.
    fn nearly_equal(self, other: Edges, epsilon: i32) -> bool {
        (self.left - other.left).abs() <= epsilon
            && (self.top - other.top).abs() <= epsilon
            && (self.right - other.right).abs() <= epsilon
            && (self.bottom - other.bottom).abs() <= epsilon
    }

    fn text(self) -> String {
        format!("{},{},{},{}", self.left, self.top, self.right, self.bottom)
    }
}

fn native_str<'a>(node: &'a A11yNode, key: &str) -> &'a str {
    node.native.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

fn resource_id(node: &A11yNode) -> &str {
    node.identifier.as_deref().unwrap_or("")
}

/// A node's text and description as one string; `|` alone when it has neither.
fn label_of(node: &A11yNode) -> String {
    format!("{}|{}", native_str(node, "text"), native_str(node, "desc"))
}

/// The first label found inside `node`, depth first; empty when nothing inside has one.
fn descendant_label(node: &A11yNode) -> String {
    for child in &node.children {
        let label = label_of(child);
        if label != "|" {
            return label;
        }
        let inner = descendant_label(child);
        if !inner.is_empty() {
            return inner;
        }
    }
    String::new()
}

/// The focused control's identity across presses. A recycler row can keep fixed bounds while the
/// list scrolls under it, so the contained label is part of the key: otherwise every press on
/// such a list reads as "focus did not move" (#17315).
pub fn focus_key(node: &A11yNode) -> String {
    format!(
        "{}|{}|{}|{}|{}",
        resource_id(node),
        native_str(node, "text"),
        native_str(node, "desc"),
        Edges::of(node).text(),
        descendant_label(node),
    )
}

/// The focused control's place on screen, ignoring its label.
fn position_key(focused: &A11yNode) -> String {
    format!("{}|{}|{}", resource_id(focused), native_str(focused, "class"), Edges::of(focused).text())
}

/// Where a node outside focus sits for [`Surroundings::layout`]. A labelled node is as wide as its
/// label (a value readout, `Slider Value: 49%`, grows or shrinks a pixel with its digits), so only
/// its origin counts; an unlabelled node keeps its full bounds, so a scroll or resize still
/// changes the layout (#17209).
fn layout_bounds(node: &A11yNode) -> String {
    let edges = Edges::of(node);
    if label_of(node) == "|" { edges.text() } else { format!("{},{}", edges.left, edges.top) }
}

/// The screen around focus: where each node outside the focused element sits, and where each
/// label is shown, the focused element's own labels included.
#[derive(Clone, Debug)]
struct Surroundings {
    /// Each node's resource id and bounds outside the focused element, without labels.
    layout: String,
    /// The nodes outside the focused element, in `layout`'s order: resource id and label.
    outside: Vec<(String, String)>,
    /// Each non-empty label and the bounds it is shown at, on and outside the focused element. A
    /// two-slot list leaves one row outside focus; a scroll moves that row's label onto the
    /// focused row, so the focused labels must be compared too.
    labels: BTreeMap<String, BTreeSet<String>>,
}

fn read_surroundings(screen: &FocusScreen) -> Surroundings {
    let focused_edges = screen.focused.as_ref().map(Edges::of);
    let outside: Vec<&A11yNode> = screen.elements.iter().filter(|n| focused_edges.is_none_or(|f| !f.contains(Edges::of(n)))).collect();
    let mut labels: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for node in screen.focused.iter().chain(&screen.elements) {
        let label = label_of(node);
        if label != "|" {
            labels.entry(label).or_default().insert(Edges::of(node).text());
        }
    }
    Surroundings {
        layout: outside.iter().map(|n| format!("{}@{}", resource_id(n), layout_bounds(n))).collect::<Vec<_>>().join("\n"),
        outside: outside.iter().map(|n| (resource_id(n).to_string(), label_of(n))).collect(),
        labels,
    }
}

/// Whether the screen around focus stayed put. A scroll changes the layout, or shows a label that
/// was already on screen somewhere else (a fixed-slot list's rows shift by one slot). A value
/// readout beside a slider (`Slider Value: 51%`, a progress bar's description) keeps its node and
/// bounds and shows a value that was not on screen, so it does not count as the screen moving.
fn surroundings_stayed(before: &Surroundings, after: &Surroundings) -> bool {
    before.layout == after.layout
        && after.labels.iter().all(|(label, shown)| before.labels.get(label).is_none_or(|previously| shown.is_subset(previously)))
}

/// Whether the screen around focus shows the control changing a value, not a list paging under
/// it (#17773). Some node outside focus, other than a sibling sharing the control's resource id,
/// must show a new label at the same place (a value readout), and some other labelled node
/// outside focus must keep its label (the screen did not page). A one-slot recycler leaves
/// nothing outside focus, and a full repage changes every row, so neither gives that evidence and
/// both read as moving.
fn shows_value_change(before: &Surroundings, after: &Surroundings, control_id: &str) -> bool {
    let pairs: Vec<_> = after.outside.iter().zip(&before.outside).collect();
    let readout = pairs.iter().any(|((id, label), (_, was))| label != was && id != control_id);
    let anchor = pairs.iter().any(|((_, label), (_, was))| label != "|" && label == was);
    readout && anchor
}

/// The focused control's `range`, on the control or a node inside it (a Compose slider's
/// semantics can sit on a child), or empty when nothing there reports one.
fn range_of(screen: &FocusScreen) -> String {
    let Some(focused) = &screen.focused else { return String::new() };
    let edges = Edges::of(focused);
    std::iter::once(focused)
        .chain(screen.elements.iter().filter(|n| edges.contains(Edges::of(n))))
        .map(|n| native_str(n, "range"))
        .find(|r| !r.is_empty())
        .unwrap_or("")
        .to_string()
}

static SIGNED_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    // `\d` is Unicode's decimal digits, so a localized readout keeps its stem too (#18438).
    Regex::new(r"[-+\u{2212}]?\d+([.,\u{066B}\u{066C}]\d+)?").expect("a fixed pattern")
});

/// The control's label without its signed digits: a slider announcing its value (`Volume 49%`,
/// `Balance -1`) keeps its stem across a step, zero crossings included, while a recycled focus
/// slot that now shows another control (`Brightness`) does not (#18393).
fn label_stem(node: &A11yNode) -> String {
    SIGNED_NUMBER.replace_all(&label_of(node), "#").into_owned()
}

/// The focused control's own value before an arrow press (#17209): its `range`, or that of a
/// node inside it with the same bounds (a Compose slider's merged semantics). A container whose
/// smaller child reports a range has none of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusRangeRead {
    /// The focused node's resource id, class and label stem.
    node: String,
    bounds: Edges,
    range: String,
}

/// The focused control's own range, or `None` without a focused control or a value.
pub fn own_range_of(screen: &FocusScreen) -> Option<FocusRangeRead> {
    let focused = screen.focused.as_ref()?;
    let edges = Edges::of(focused);
    let ranged = std::iter::once(focused)
        .chain(screen.elements.iter().filter(|n| Edges::of(n) == edges))
        .find(|n| !native_str(n, "range").is_empty())?;
    Some(FocusRangeRead {
        node: format!("{}|{}|{}", resource_id(focused), native_str(focused, "class"), label_stem(focused)),
        bounds: edges,
        range: native_str(ranged, "range").to_string(),
    })
}

/// Whether the press between two reads changed the focused control's own value instead of moving
/// focus: the same node holds focus and its `range` differs. A recycled focus slot showing
/// another control keeps id, class and bounds but changes its label stem, so it reads as a move.
/// A scroll-into-view settle may shift the same-sized control by up to two pixels (#17209).
pub fn changed_own_range(before: &FocusRangeRead, screen: &FocusScreen) -> bool {
    own_range_of(screen).is_some_and(|after| {
        after.node == before.node
            && after.range != before.range
            && after.bounds.right - after.bounds.left == before.bounds.right - before.bounds.left
            && after.bounds.bottom - after.bounds.top == before.bounds.bottom - before.bounds.top
            && before.bounds.nearly_equal(after.bounds, 2)
    })
}

/// One read as [`FocusIdentity`] keeps it.
#[derive(Clone, Debug)]
struct ReadIdentity {
    position: String,
    /// The focused control's `range` (a slider's current value), when it reports one.
    range: String,
    surroundings: Surroundings,
    label: String,
    /// The press that last changed the focused label, carried across refused presses.
    changed_by: Option<Direction>,
    key: String,
}

fn opposite(direction: Direction) -> Direction {
    match direction {
        Direction::Up => Direction::Down,
        Direction::Down => Direction::Up,
        Direction::Left => Direction::Right,
        Direction::Right => Direction::Left,
    }
}

/// Whether the label changed while the control kept its place, the screen around it stayed put
/// and showed the new value.
fn changed_in_place(previous: Option<&ReadIdentity>, next: &ReadIdentity, control_id: &str) -> bool {
    !control_id.is_empty()
        && previous.is_some_and(|p| {
            p.position == next.position
                && surroundings_stayed(&p.surroundings, &next.surroundings)
                && p.label != next.label
                && shows_value_change(&p.surroundings, &next.surroundings, control_id)
        })
}

/// Whether the control's label went back to what it read two presses ago while it kept its place
/// and the screen around it stayed put both times (#17209): a press and its opposite toggled a
/// value (a slider with no readout on screen, so [`shows_value_change`] has no evidence). A
/// multi-slot list stepped down and back up shifts its rows on each press, so it fails
/// [`surroundings_stayed`] and still reads as moving. A one-slot list leaves nothing outside
/// focus, and its items can repeat a label (A, B, A) while the same press keeps advancing, so the
/// label must come back on the press opposite to the one that changed it. A one-slot recycler
/// scrolled to another item and back on opposite presses reads the same way (#18255), so the
/// label round trip is not enough: the control's own `range` must have changed with the label and
/// come back with it, which a slider reports and a list row does not.
fn toggled_in_place(older: Option<&ReadIdentity>, previous: Option<&ReadIdentity>, next: &ReadIdentity, control_id: &str) -> bool {
    let (Some(older), Some(previous)) = (older, previous) else { return false };
    !control_id.is_empty()
        && older.position == next.position
        && previous.position == next.position
        && older.label == next.label
        && previous.label != next.label
        && !next.range.is_empty()
        && older.range == next.range
        && previous.range != next.range
        && previous.changed_by.is_some_and(|by| next.changed_by == Some(opposite(by)))
        && surroundings_stayed(&older.surroundings, &previous.surroundings)
        && surroundings_stayed(&previous.surroundings, &next.surroundings)
}

/// Keys focus across reads. A press that changes the focused control's own label (a slider
/// announcing its new value) while it keeps its resource id, class and bounds and the screen
/// around it stays put and shows the new value did not move focus (#17739, #17773): from then on
/// the control is keyed without its label. A fixed-slot recycler row keeps its bounds too, but
/// the rows around it shift (#17315), so it still reads as moving.
#[derive(Clone, Debug, Default)]
pub struct FocusIdentity {
    adjustable: BTreeSet<String>,
    older: Option<ReadIdentity>,
    previous: Option<ReadIdentity>,
}

impl FocusIdentity {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads one screen after `pressed` (none for the first read) and says what the press did.
    pub fn observe(&mut self, screen: &FocusScreen, pressed: Option<Direction>) -> Observation {
        let Some(focused) = &screen.focused else {
            self.older = None;
            self.previous = None;
            return Observation { key: String::new(), replaces: None, change: Change::Unchanged };
        };
        let before = self.previous.take();
        let label = focus_key(focused);
        let changed_by = match &before {
            Some(b) if b.label == label => b.changed_by,
            _ => pressed,
        };
        let mut read = ReadIdentity {
            position: position_key(focused),
            range: range_of(screen),
            surroundings: read_surroundings(screen),
            label,
            changed_by,
            key: String::new(),
        };
        let control_id = resource_id(focused);
        let in_place = changed_in_place(before.as_ref(), &read, control_id)
            || toggled_in_place(self.older.as_ref(), before.as_ref(), &read, control_id);
        if in_place {
            self.adjustable.insert(read.position.clone());
        }
        read.key = if self.adjustable.contains(&read.position) { format!("adjustable|{}", read.position) } else { read.label.clone() };
        let observation = Observation {
            key: read.key.clone(),
            replaces: before.as_ref().filter(|_| in_place).map(|b| b.key.clone()),
            change: match &before {
                _ if in_place => Change::AdjustedInPlace,
                Some(b) if b.key == read.key => Change::Unchanged,
                _ => Change::Moved,
            },
        };
        // A refused press re-reads the same label; the toggle compares against the label before it.
        if before.as_ref().is_none_or(|b| b.label != read.label) {
            self.older = before;
        }
        self.previous = Some(read);
        observation
    }
}

#[cfg(test)]
mod tests;
