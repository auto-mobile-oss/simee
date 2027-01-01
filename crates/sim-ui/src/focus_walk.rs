//! The focus walk (#2522): which key to press after each read so focus reaches a target on a
//! focus-driven screen (Android TV, Apple TV), as a state machine over [`ObserveFrame`]s.
//!
//! Ported from AutoMobile's `FocusNavigate.ts`, `FocusNavigateMatching.ts` and `FocusRowSearch.ts`.
//! [`Walk::read`] takes one read and says what comes next ([`Step`]): press a direction and read
//! again, read again without a press, leave a trap with Back or Tab, or stop with an [`Outcome`].
//! It never plans a whole path: a focus engine remembers the last item of each row and column and
//! scrolls content under focus, so where a press lands is only known from the next read
//! ([`crate::focus_nav`] plans over geometry, for a screen that doesn't do that).
//!
//! The rules, per read:
//! - The target is reached when the focused node matches, or holds a matching label that no control
//!   inside it owns. An exact label beats one that contains it.
//! - The direction is toward the match chosen on the last read while it is still there, else the
//!   nearest: rows first, then columns, never planning the reversal of the press that got here.
//! - A direction pressed from an element is not pressed from it again. When none toward the target
//!   is left, the sideways ones are, then one that kept moving focus without getting closer
//!   ([`STALL_PRESSES`]), then back.
//! - A target in no read yet is looked for in the row whose labels share all its words but the
//!   last, right then left; with no such row, down (or right, out of a Leanback header).
//! - A press that only changes the control's own value (a slider) moved nothing
//!   ([`crate::focus_identity`]).

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sim_a11y::wire::{Node, ObserveFrame};
use sim_a11y::{A11yNode, Bounds, Role};

use crate::focus_identity::{FocusIdentity, FocusScreen, focus_key};
use crate::focus_nav::{Direction, focused};

/// The presses a walk makes when the caller names no limit.
pub const DEFAULT_MAX_STEPS: u32 = 30;
/// The most a caller may ask for.
pub const MAX_STEPS_LIMIT: u32 = 100;
/// The wait between a press and the read after it.
pub const DEFAULT_SETTLE_MS: u64 = 200;
/// The longest a caller may ask for.
pub const MAX_SETTLE_MS: u64 = 5000;
/// Presses of a caller's `direction` in a row that leave focus where it is before the walk stops.
pub const STUCK_PRESSES: u32 = 2;
/// Presses one way in a row that move focus without getting closer before that way is tried last.
pub const STALL_PRESSES: u32 = 3;
/// Reads without a press while focus is on a container that holds the target, or nowhere.
const REREADS: u32 = 2;

const EVERY_WAY: &str = "every direction";

/// The element focus should land on: every field given must match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Until {
    /// In the text (Android) or label (Apple), ignoring case.
    pub text: Option<String>,
    /// In Android's content description, ignoring case.
    pub content_desc: Option<String>,
    /// The whole resource id or accessibility identifier, or Android's part after `:id/`.
    pub resource_id: Option<String>,
    /// In the text or the description: the whole of it before a part of it, the smallest box first.
    pub label: Option<String>,
    /// `resource_id`, or an observe frame's node key.
    pub element_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub until: Until,
    /// Press this every time instead of steering.
    pub direction: Option<Direction>,
    pub max_steps: u32,
    /// Whether the device has a Back and a Tab key to leave a keyboard or text field with (Android).
    pub escapes: bool,
}

/// A focused element as the walk reports it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_desc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    /// The label of a node inside it, when that is what names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub descendant_label: Option<String>,
    pub bounds: Bounds,
    /// The observe frame's window id and node key.
    pub window: i64,
    pub node: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Focused,
    MaxSteps,
    Stuck,
}

/// What holds focus when no press moves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocker {
    Ime,
    Editable,
}

/// A key that leaves a trap: each is pressed at most once per walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Escape {
    /// Hides the keyboard: only asked for after a read that shows one.
    Back,
    Tab,
}

impl Escape {
    fn as_str(self) -> &'static str {
        match self {
            Escape::Back => "back",
            Escape::Tab => "tab",
        }
    }
}

/// How a walk ended.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Outcome {
    pub status: Status,
    /// Directions pressed.
    pub steps: u32,
    /// The elements that held focus, in order, a repeat once.
    pub path: Vec<Entry>,
    pub focused_element: Option<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<Blocker>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub escapes: Vec<Escape>,
}

/// What to do before the next read; the caller waits for the screen to settle after each.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Press(Direction),
    /// Focus is passing through a container that holds the target, or nothing has it.
    Reread,
    /// Leave a trap with these keys, in order.
    Escape(Vec<Escape>),
    Done(Box<Outcome>),
}

/// What the target is on one read.
enum Goal<'a> {
    Fields(&'a Until),
    /// The element at this box, or nothing on this screen.
    At(Option<Bounds>),
}

fn text_of(n: &A11yNode) -> &str {
    n.native.get("text").and_then(|v| v.as_str()).unwrap_or("")
}

fn desc_of(n: &A11yNode) -> &str {
    n.native.get("desc").and_then(|v| v.as_str()).unwrap_or("")
}

fn flag(n: &A11yNode, name: &str) -> bool {
    n.native.get("flags").and_then(|v| v.as_array()).is_some_and(|f| f.iter().any(|v| v == name))
}

fn resource_id(n: &A11yNode) -> &str {
    n.identifier.as_deref().unwrap_or("")
}

/// Curly quotes as straight ones.
fn straight(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' => '"',
            c => c,
        })
        .collect()
}

/// A label as it is compared: straight quotes, single spaces, lower case.
fn normalized(s: &str) -> String {
    straight(s).split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn has_text(field: &str, wanted: &str) -> bool {
    !field.is_empty() && straight(field).to_lowercase().contains(&straight(wanted).to_lowercase())
}

fn has_id(field: &str, wanted: &str) -> bool {
    field == wanted || field.strip_suffix(wanted).is_some_and(|head| head.ends_with(":id/"))
}

fn has_label(n: &A11yNode, wanted: &str, exact: bool) -> bool {
    let wanted = normalized(wanted);
    !wanted.is_empty()
        && [text_of(n), desc_of(n)].iter().any(|field| {
            let field = normalized(field);
            if exact { field == wanted } else { field.contains(&wanted) }
        })
}

fn given(field: Option<&String>) -> Option<&str> {
    field.map(String::as_str).filter(|v| !v.is_empty())
}

impl Until {
    /// The label it names, if it names one.
    fn label(&self) -> Option<&str> {
        given(self.label.as_ref()).or(given(self.text.as_ref())).or(given(self.content_desc.as_ref()))
    }

    fn matches(&self, n: &A11yNode, exact: bool) -> bool {
        given(self.text.as_ref()).is_none_or(|t| has_text(text_of(n), t))
            && given(self.content_desc.as_ref()).is_none_or(|t| has_text(desc_of(n), t))
            && given(self.label.as_ref()).is_none_or(|l| has_label(n, l, exact))
            && given(self.resource_id.as_ref()).is_none_or(|id| has_id(resource_id(n), id))
            && given(self.element_id.as_ref()).is_none_or(|id| has_id(resource_id(n), id) || n.id == id)
    }

    fn describe(&self) -> String {
        match (self.label(), given(self.element_id.as_ref()).or(given(self.resource_id.as_ref()))) {
            (Some(l), _) => format!("{l:?}"),
            (None, Some(id)) => format!("id={id}"),
            (None, None) => "the target".into(),
        }
    }
}

impl Goal<'_> {
    fn matches(&self, n: &A11yNode) -> bool {
        match self {
            Goal::Fields(until) => until.matches(n, false),
            Goal::At(at) => at.is_some() && n.bounds == *at,
        }
    }
}

/// What the walk reads from one frame.
struct Screen {
    screen: FocusScreen,
    /// The focused node's window; its key is the node's `id`.
    window: i64,
    ime: bool,
    /// The focused node is in a Compose view, whose text fields only Tab leaves.
    compose: bool,
}

/// `node` as [`crate::focus_identity`] reads it, its key as the `id`: an Apple node's label is its
/// text, and a slider's value its range.
fn element(node: &Node, ios: bool, deep: bool) -> A11yNode {
    let mut n = A11yNode::new(node.role);
    n.id.clone_from(&node.key);
    n.label.clone_from(&node.label);
    n.identifier.clone_from(&node.identifier);
    n.bounds = node.bounds;
    n.focusable = node.focusable;
    n.actions.clone_from(&node.actions);
    n.native.clone_from(&node.native);
    if ios {
        n.native.insert("text".into(), node.label.clone().unwrap_or_default().into());
        if let (Role::Slider, Some(v)) = (node.role, &node.value) {
            n.native.insert("range".into(), v.clone().into());
        }
    } else if let Some(range) = n.native.get("range").filter(|r| r.is_object()).map(ToString::to_string) {
        // The reader's `{type, min, max, current}`, compared as one string.
        n.native.insert("range".into(), range.into());
    }
    if deep {
        n.children = node.children.iter().map(|c| element(c, ios, true)).collect();
    }
    n
}

fn has_area(n: &Node) -> bool {
    n.bounds.is_some_and(|b| b.width > 0 && b.height > 0)
}

impl Screen {
    fn of(frame: &ObserveFrame) -> Screen {
        let ios = frame.platform == "ios";
        let at = focused(frame);
        let display = at.as_ref().and_then(|f| frame.windows.iter().find(|w| w.id == f.window)).map(|w| w.display);
        let mut out = Screen {
            screen: FocusScreen::default(),
            window: at.as_ref().map_or(0, |f| f.window),
            ime: frame.windows.iter().any(|w| w.kind == "keyboard" && display.is_none_or(|d| d == w.display)),
            compose: false,
        };
        for w in frame.windows.iter().filter(|w| display.is_none_or(|d| d == w.display)) {
            let Some(root) = &w.root else { continue };
            let focus = at.as_ref().filter(|f| f.window == w.id).map(|f| f.key.as_str());
            out.add(root, ios, focus, false);
        }
        out
    }

    fn add(&mut self, node: &Node, ios: bool, focus: Option<&str>, compose: bool) {
        // An iOS read lists some rows twice (#4453): the copy is no other element.
        if ios && node.native.contains_key(sim_a11y::ios_dupes::DUPLICATE_OF) {
            return;
        }
        if focus == Some(node.key.as_str()) {
            self.screen.focused = Some(element(node, ios, true));
            self.compose = compose;
        }
        if has_area(node) {
            self.screen.elements.push(element(node, ios, false));
        }
        let compose = compose || node.native.get("class").and_then(|c| c.as_str()).is_some_and(|c| c.contains("ComposeView"));
        for child in &node.children {
            self.add(child, ios, focus, compose);
        }
    }

    /// The target on this read. A `label` or an `element_id` is one element, the one a tap would
    /// take: the exact labels before the ones that contain it, then the smallest box.
    fn goal<'a>(&self, until: &'a Until) -> Goal<'a> {
        if given(until.label.as_ref()).is_none() && given(until.element_id.as_ref()).is_none() {
            return Goal::Fields(until);
        }
        let first = |exact| {
            let matches = self.screen.elements.iter().filter(|n| until.matches(n, exact));
            matches.filter_map(|n| n.bounds).min_by_key(|b| i64::from(b.width) * i64::from(b.height))
        };
        Goal::At(first(true).or_else(|| first(false)))
    }
}

fn inside(outer: Bounds, inner: Bounds) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && i64::from(outer.x) + i64::from(outer.width) >= i64::from(inner.x) + i64::from(inner.width)
        && i64::from(outer.y) + i64::from(outer.height) >= i64::from(inner.y) + i64::from(inner.height)
}

fn actionable(n: &A11yNode) -> bool {
    flag(n, "clickable") || n.focusable == Some(true)
}

fn editable(n: &A11yNode) -> bool {
    n.role == Role::TextField || flag(n, "editable") || n.actions.iter().any(|a| a == "set_text")
}

/// One read's focus: how it is reported, whether it is the target, and whether it only holds it.
struct Focus {
    entry: Option<Entry>,
    reached: bool,
    holds: bool,
}

fn describe(s: &Screen, goal: &Goal<'_>) -> Focus {
    let Some(f) = &s.screen.focused else { return Focus { entry: None, reached: false, holds: false } };
    let around = f.bounds.unwrap_or_default();
    let contained: Vec<(&A11yNode, Bounds)> = s
        .screen
        .elements
        .iter()
        .filter(|n| n.id != f.id)
        .filter_map(|n| Some((n, n.bounds?)))
        .filter(|(_, b)| inside(around, *b))
        .collect();
    let candidates: Vec<&(&A11yNode, Bounds)> = contained.iter().filter(|(n, _)| goal.matches(n)).collect();
    // A label inside the focused control names it, unless a control in between owns that label (a
    // Delete button in a focused row must have focus itself) or the focused node is a list.
    let own = candidates.iter().find(|(n, b)| {
        !(matches!(goal, Goal::At(_)) && actionable(n) && *b != around)
            && !flag(f, "scrollable")
            && !contained.iter().any(|(owner, o)| actionable(owner) && *o != around && inside(*o, *b))
    });
    let reached = goal.matches(f) || own.is_some();
    let holds = !reached && !candidates.is_empty();
    let some = |v: &str| (!v.is_empty()).then(|| v.to_owned());
    let name = |n: &A11yNode| some(text_of(n)).or_else(|| some(desc_of(n)));
    let descendant_label = if holds {
        None
    } else {
        own.and_then(|(n, _)| name(n).or_else(|| some(resource_id(n))))
            .or_else(|| contained.iter().find_map(|(n, _)| name(n)))
            .or_else(|| contained.iter().find_map(|(n, _)| some(resource_id(n))))
    };
    let entry = Entry {
        text: some(text_of(f)),
        content_desc: some(desc_of(f)),
        resource_id: some(resource_id(f)),
        descendant_label,
        bounds: around,
        window: s.window,
        node: f.id.clone(),
    };
    Focus { entry: Some(entry), reached, holds }
}

fn name_of(entry: Option<&Entry>) -> String {
    let Some(e) = entry else { return String::new() };
    match e.resource_id.as_ref().or(e.text.as_ref()).or(e.content_desc.as_ref()).or(e.descendant_label.as_ref()) {
        Some(name) => format!(" {name:?}"),
        None => format!(" at ({}, {}) {}x{}", e.bounds.x, e.bounds.y, e.bounds.width, e.bounds.height),
    }
}

fn center(b: Bounds) -> (f64, f64) {
    (f64::from(b.x) + f64::from(b.width) / 2.0, f64::from(b.y) + f64::from(b.height) / 2.0)
}

fn distance(a: Bounds, b: Bounds) -> f64 {
    let ((ax, ay), (bx, by)) = (center(a), center(b));
    (ax - bx).hypot(ay - by)
}

fn spans_overlap(a: i32, a_len: i32, b: i32, b_len: i32) -> bool {
    (i64::from(a) + i64::from(a_len)).min(i64::from(b) + i64::from(b_len)) > i64::from(a.max(b))
}

fn same_row(a: Bounds, b: Bounds) -> bool {
    spans_overlap(a.y, a.height, b.y, b.height)
}

fn same_column(a: Bounds, b: Bounds) -> bool {
    spans_overlap(a.x, a.width, b.x, b.width)
}

fn opposite(d: Direction) -> Direction {
    match d {
        Direction::Up => Direction::Down,
        Direction::Down => Direction::Up,
        Direction::Left => Direction::Right,
        Direction::Right => Direction::Left,
    }
}

fn sideways(d: Direction) -> [Direction; 2] {
    match d {
        Direction::Up | Direction::Down => [Direction::Left, Direction::Right],
        Direction::Left | Direction::Right => [Direction::Up, Direction::Down],
    }
}

fn word(d: Direction) -> &'static str {
    match d {
        Direction::Up => "up",
        Direction::Down => "down",
        Direction::Left => "left",
        Direction::Right => "right",
    }
}

/// The directions that close the distance from `from` to `target`, best first. A target on another
/// row is reached by changing rows first, so focus lands near its column; one in the same row by
/// moving along it. The press that undoes the one that got here is last.
fn toward(from: Bounds, target: Bounds, arrived_by: Option<Direction>) -> Vec<Direction> {
    let ((fx, fy), (tx, ty)) = (center(from), center(target));
    let (dx, dy) = (tx - fx, ty - fy);
    let horizontal = (dx != 0.0).then_some(if dx > 0.0 { Direction::Right } else { Direction::Left });
    let vertical = (dy != 0.0).then_some(if dy > 0.0 { Direction::Down } else { Direction::Up });
    let order = |vertical_first: bool| -> Vec<Direction> {
        let both = if vertical_first { [vertical, horizontal] } else { [horizontal, vertical] };
        both.into_iter().flatten().collect()
    };
    let mostly_vertical = dx.abs() <= dy.abs();
    let planned = order(!same_row(from, target) || (same_column(from, target) && mostly_vertical));
    let Some(back) = arrived_by.map(opposite) else { return planned };
    // Around a dead end the planned and the dominant way would trade places for ever.
    let mut ranked = if planned.first() == Some(&back) { order(mostly_vertical) } else { planned };
    ranked.sort_by_key(|d| *d == back);
    ranked
}

/// What was learned at one focused element.
#[derive(Clone, Default)]
struct Memory {
    /// Directions that did not move focus off it.
    blocked: BTreeSet<Direction>,
    /// Directions pressed from it.
    tried: BTreeSet<Direction>,
    /// Directions it took as a change of its own value.
    adjusted: BTreeSet<Direction>,
}

/// Whether presses move focus, and toward the target.
#[derive(Default)]
struct Progress {
    memory: BTreeMap<String, Memory>,
    key: Option<String>,
    unchanged: u32,
    last: Option<Direction>,
    arrived_by: Option<Direction>,
    stalled: BTreeSet<Direction>,
    /// Stalled directions pressed again because every other way failed: never held back again.
    resumed: BTreeSet<Direction>,
    distance: Option<f64>,
    run: Option<(Direction, u32)>,
}

impl Progress {
    fn here(&self) -> Memory {
        self.key.as_ref().and_then(|k| self.memory.get(k)).cloned().unwrap_or_default()
    }

    fn observe(&mut self, key: String, replaces: Option<&String>, distance: Option<f64>) {
        if let (Some(old), Some(previous)) = (replaces, &self.key)
            && old == previous
        {
            // The control changed its value: what was learned there goes on under its new key.
            let memory = self.here();
            self.memory.insert(key.clone(), memory);
            self.key = Some(key.clone());
        }
        let stayed = self.key.as_ref() == Some(&key);
        if stayed {
            self.unchanged += 1;
            if let Some(last) = self.last {
                let memory = self.memory.entry(key.clone()).or_default();
                memory.blocked.insert(last);
                if replaces.is_some() {
                    memory.adjusted.insert(last);
                }
            }
        } else {
            self.unchanged = 0;
            self.stall(distance);
            self.arrived_by = self.last;
        }
        self.key = Some(key);
        self.last = None;
    }

    fn stall(&mut self, distance: Option<f64>) {
        let before = std::mem::replace(&mut self.distance, distance);
        let (Some(moved), Some(now), Some(before)) = (self.last, distance, before) else {
            self.run = None;
            return;
        };
        let closer = now < before;
        if closer || !self.stalled.contains(&moved) {
            self.stalled.clear();
        }
        if closer {
            self.run = None;
            return;
        }
        let presses = self.run.filter(|(d, _)| *d == moved).map_or(1, |(_, n)| n + 1);
        self.run = Some((moved, presses));
        if presses >= STALL_PRESSES && !self.resumed.contains(&moved) {
            self.stalled.insert(moved);
        }
    }

    fn pressed(&mut self, d: Direction) {
        if let Some(key) = &self.key {
            self.memory.entry(key.clone()).or_default().tried.insert(d);
        }
        self.last = Some(d);
    }
}

/// The other cards of a target's row.
struct Row {
    cards: Vec<Bounds>,
    /// The words they share.
    name: String,
}

/// The on-screen labels with as many words as the target's that share all but the last, when they
/// sit side by side in one row: a lazily composed row holds only the cards on screen.
fn row_of(elements: &[A11yNode], until: &Until) -> Option<Row> {
    let wanted = normalized(until.label()?);
    let (prefix, _) = wanted.rsplit_once(' ')?;
    let label = |n: &A11yNode| if text_of(n).is_empty() { desc_of(n).to_owned() } else { text_of(n).to_owned() };
    let alike: Vec<(String, Bounds)> = elements
        .iter()
        .filter_map(|n| Some((label(n), n.bounds?)))
        .filter(|(l, _)| normalized(l).rsplit_once(' ').is_some_and(|(p, _)| p == prefix))
        .collect();
    let cards: Vec<Bounds> = alike.iter().map(|(_, b)| *b).collect();
    let pairs = || cards.iter().enumerate().flat_map(|(i, a)| cards[i + 1..].iter().map(move |b| (*a, *b)));
    if !pairs().all(|(a, b)| same_row(a, b)) || !pairs().any(|(a, b)| !same_column(a, b)) {
        return None;
    }
    let words = prefix.split(' ').count();
    let name = alike.first()?.0.split_whitespace().take(words).collect::<Vec<_>>().join(" ");
    Some(Row { cards, name })
}

/// Right, out of a focused Leanback header into its row, once the headers were scanned down.
fn leaves_header(focused: Option<&A11yNode>, elements: &[A11yNode], here: &Memory) -> bool {
    let Some(f) = focused.filter(|f| resource_id(f).ends_with(":id/row_header")) else { return false };
    let Some(at) = f.bounds else { return false };
    let pane = elements.iter().find(|n| resource_id(n).ends_with(":id/browse_headers") && n.bounds.is_some_and(|b| inside(b, at)));
    pane.is_some_and(|p| !here.tried.contains(&Direction::Right) && (!flag(p, "scrollable") || here.blocked.contains(&Direction::Down)))
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}es") }
}

fn joined<T>(items: impl IntoIterator<Item = T>, last: &str) -> String
where
    T: Into<String>,
{
    let mut items: Vec<String> = items.into_iter().map(Into::into).collect();
    let Some(end) = items.pop() else { return String::new() };
    if items.is_empty() { end } else { format!("{} {last} {end}", items.join(", ")) }
}

/// One navigation call.
pub struct Walk {
    options: Options,
    identity: FocusIdentity,
    progress: Progress,
    path: Vec<Entry>,
    path_key: String,
    steps: u32,
    rereads: u32,
    last: Option<Direction>,
    /// Whether any read held the target.
    seen: bool,
    /// The match steered to on the last read.
    chosen: Option<String>,
    /// How far the row search got: right, then left.
    sweep: usize,
    escapes: Vec<Escape>,
}

impl Walk {
    pub fn new(options: Options) -> Result<Walk, String> {
        let u = &options.until;
        if [&u.text, &u.content_desc, &u.resource_id, &u.label, &u.element_id].iter().all(|f| given(f.as_ref()).is_none()) {
            return Err("name the element to focus: `text`, `content_desc`, `resource_id`, `label` or `element_id`".into());
        }
        if !(1..=MAX_STEPS_LIMIT).contains(&options.max_steps) {
            return Err(format!("`max_steps` is from 1 to {MAX_STEPS_LIMIT}, not {}", options.max_steps));
        }
        Ok(Walk {
            options,
            identity: FocusIdentity::new(),
            progress: Progress::default(),
            path: Vec::new(),
            path_key: String::new(),
            steps: 0,
            rereads: 0,
            last: None,
            seen: false,
            chosen: None,
            sweep: 0,
            escapes: Vec::new(),
        })
    }

    /// Takes the read after the last step and says what to do next.
    pub fn read(&mut self, frame: &ObserveFrame) -> Step {
        let s = Screen::of(frame);
        let goal = s.goal(&self.options.until);
        let focus = describe(&s, &goal);
        if let Some(e) = &focus.entry {
            let key = s.screen.focused.as_ref().map(focus_key).unwrap_or_default();
            if self.path.is_empty() || key != self.path_key {
                self.path.push(e.clone());
                self.path_key = key;
            }
        }
        if focus.reached {
            return self.done(Status::Focused, focus.entry, None);
        }
        if (focus.holds || focus.entry.is_none()) && self.rereads < REREADS {
            self.rereads += 1;
            return Step::Reread;
        }
        self.rereads = 0;

        let on_screen: Vec<&A11yNode> = s.screen.elements.iter().filter(|n| goal.matches(n)).collect();
        self.seen |= focus.holds || !on_screen.is_empty();
        let from = s.screen.focused.as_ref().and_then(|f| f.bounds);
        // Focus on a container proves neither a refused press nor a move away from the target.
        if !focus.holds {
            let nearest = from.and_then(|f| on_screen.iter().filter_map(|n| n.bounds).map(|b| distance(f, b)).min_by(f64::total_cmp));
            let seen = self.identity.observe(&s.screen, self.last);
            self.progress.observe(seen.key, seen.replaces.as_ref(), nearest);
        }

        let row = if self.seen { None } else { row_of(&s.screen.elements, &self.options.until) };
        let in_row = row.as_ref().zip(from).is_some_and(|(r, f)| r.cards.iter().any(|c| same_row(*c, f)));
        let direction = if focus.holds && self.options.direction.is_none() && self.last.is_some() {
            self.last
        } else {
            self.direction(&s, &on_screen, row.as_ref(), in_row)
        };
        let out_of_ways = if self.options.direction.is_some() { self.progress.unchanged >= STUCK_PRESSES } else { direction.is_none() };
        if out_of_ways && !focus.holds {
            let why =
                if self.seen { self.unmoved(focus.entry.as_ref()) } else { self.not_on_screen(row.as_ref(), in_row, focus.entry.as_ref()) };
            return self.stuck(&s, focus.entry, why);
        }
        if self.steps >= self.options.max_steps {
            let unseen = if self.seen { "" } else { " and the target was not on screen in any read" };
            let why = format!("reached max_steps ({}){unseen}", self.options.max_steps);
            return self.done(Status::MaxSteps, focus.entry, Some(why));
        }
        let Some(direction) = direction else {
            // A container holds the target before anything was pressed: down goes into it.
            return self.press(Direction::Down, focus.holds);
        };
        self.press(direction, focus.holds)
    }

    fn press(&mut self, d: Direction, holds: bool) -> Step {
        if !holds {
            self.progress.pressed(d);
        }
        self.last = Some(d);
        self.steps += 1;
        Step::Press(d)
    }

    /// The best direction not pressed from the focused element yet.
    fn direction(&mut self, s: &Screen, on_screen: &[&A11yNode], row: Option<&Row>, in_row: bool) -> Option<Direction> {
        if self.options.direction.is_some() {
            return self.options.direction;
        }
        let here = self.progress.here();
        if in_row {
            const WAYS: [Direction; 2] = [Direction::Right, Direction::Left];
            while WAYS.get(self.sweep).is_some_and(|d| here.blocked.contains(d)) {
                self.sweep += 1;
            }
            return WAYS.get(self.sweep).copied();
        }
        let from = s.screen.focused.as_ref().and_then(|f| f.bounds);
        let target = match row {
            Some(row) => from.and_then(|f| row.cards.iter().copied().min_by(|a, b| distance(f, *a).total_cmp(&distance(f, *b)))),
            None => self.choose(from, on_screen),
        };
        let (Some(from), Some(target)) = (from, target) else {
            if leaves_header(s.screen.focused.as_ref(), &s.screen.elements, &here) {
                return Some(Direction::Right);
            }
            return (!here.tried.contains(&Direction::Down)).then_some(Direction::Down);
        };
        let mut ways = toward(from, target, self.progress.arrived_by);
        let best = *ways.first().unwrap_or(&Direction::Down);
        let away = opposite(best);
        for d in [best].into_iter().chain(sideways(best)).chain([away]) {
            if !ways.contains(&d) {
                ways.push(d);
            }
        }
        ways.retain(|d| !here.tried.contains(d));
        if let Some(d) = ways.iter().find(|d| !self.progress.stalled.contains(d) && **d != away) {
            return Some(*d);
        }
        if let Some(d) = ways.iter().copied().find(|d| self.progress.stalled.contains(d)) {
            // No other way out: a long list with no side exit is walked to its end.
            self.progress.resumed.insert(d);
            self.progress.stalled.remove(&d);
            return Some(d);
        }
        ways.first().copied()
    }

    /// The match steered to: the last read's while it is still there, else the nearest, so a press
    /// that lands beside another match doesn't turn the walk around.
    fn choose(&mut self, from: Option<Bounds>, on_screen: &[&A11yNode]) -> Option<Bounds> {
        let key = |n: &A11yNode| focus_key(n);
        let kept = self.chosen.as_ref().and_then(|c| on_screen.iter().find(|n| key(n) == *c));
        let nearest = || {
            let from = from?;
            on_screen.iter().filter(|n| n.bounds.is_some()).min_by(|a, b| {
                let far = |n: &A11yNode| distance(from, n.bounds.unwrap_or_default());
                far(a).total_cmp(&far(b))
            })
        };
        let target = kept.or_else(nearest);
        self.chosen = target.map(|n| key(n));
        target.and_then(|n| n.bounds)
    }

    fn done(&self, status: Status, focused_element: Option<Entry>, why: Option<String>) -> Step {
        let message = why.map(|w| format!("{w}; the target was not focused. Observe before retrying."));
        Step::Done(Box::new(Outcome {
            status,
            steps: self.steps,
            path: self.path.clone(),
            focused_element,
            message,
            blocked_by: None,
            escapes: self.escapes.clone(),
        }))
    }

    /// Leaves the keyboard, text field or slider that holds focus and starts over from it, or stops.
    fn stuck(&mut self, s: &Screen, entry: Option<Entry>, why: String) -> Step {
        let focused = s.screen.focused.as_ref();
        let field = focused.is_some_and(editable);
        let blocker = if s.ime {
            Some(Blocker::Ime)
        } else if field {
            Some(Blocker::Editable)
        } else {
            None
        };
        let adjusted = !self.progress.here().adjusted.is_empty();
        if self.options.escapes && focused.is_some() && (blocker.is_some() || adjusted) {
            let tabbed = self.escapes.contains(&Escape::Tab);
            let mut keys = Vec::new();
            if s.ime && !self.escapes.contains(&Escape::Back) {
                keys.push(Escape::Back);
            }
            // Tab would type into a View text field; a Compose one gets it once the directions
            // were tried again without the keyboard.
            let compose = s.compose && !focused.is_some_and(|f| resource_id(f).contains(":id/"));
            let tab = if field { compose && keys.is_empty() && !s.ime } else { true };
            if tab && !tabbed {
                keys.push(Escape::Tab);
            }
            if !keys.is_empty() {
                self.escapes.extend(&keys);
                self.progress = Progress::default();
                self.last = None;
                return Step::Escape(keys);
            }
        }
        let Some(blocker) = blocker else { return self.done(Status::Stuck, entry, Some(why)) };
        let holder = if field { "the text field" } else { "the focused element" };
        let trap = match blocker {
            Blocker::Ime => format!("focus is held by the on-screen keyboard over {holder}{}", name_of(entry.as_ref())),
            Blocker::Editable => format!("focus is held by {holder}{}", name_of(entry.as_ref())),
        };
        let blocked = self.progress.here().blocked;
        let refused =
            if blocked.len() == Direction::ALL.len() { EVERY_WAY.to_owned() } else { joined(blocked.into_iter().map(word), "and") };
        let tried = joined(self.escapes.iter().map(|e| e.as_str()), "then");
        let tried = if tried.is_empty() {
            format!("{refused} did not leave it")
        } else {
            format!("{tried}, then {refused} again, did not leave it")
        };
        let Step::Done(mut out) = self.done(Status::Stuck, entry, Some(format!("{trap}; {tried}"))) else { unreachable!("`done` stops") };
        out.blocked_by = Some(blocker);
        Step::Done(out)
    }

    fn unmoved(&self, entry: Option<&Entry>) -> String {
        let here = self.progress.here();
        let presses = plural((self.progress.unchanged as usize).max(here.blocked.len()).max(1), "press");
        let base = if here.blocked.len() < here.tried.len() {
            format!("{EVERY_WAY} from the focused element was tried; focus did not move after {presses}")
        } else {
            format!("focus did not move after {presses}")
        };
        if here.adjusted.is_empty() {
            return base;
        }
        let took = joined(here.adjusted.into_iter().map(word), "and");
        format!("{base}; the focused control{} took {took} as a change of its own value, so its value may have changed", name_of(entry))
    }

    fn not_on_screen(&self, row: Option<&Row>, in_row: bool, entry: Option<&Entry>) -> String {
        let subject = format!("{} was not on screen in any read", self.options.until.describe());
        let ended = if entry.is_some() { format!("focus ended on{}", name_of(entry)) } else { "nothing had focus".into() };
        match row {
            None => format!(
                "{subject} and no row on screen holds labels like it, so the walk went down until focus stopped; {ended}. \
                 If it sits further along a row, move focus into that row and press on with `direction: right`"
            ),
            Some(r) if in_row => {
                format!("{subject}: right and left reached both ends of the row of \"{} ...\" items without it; {ended}", r.name)
            }
            Some(r) => format!("{subject}, and focus could not reach the row of \"{} ...\" items, where it should be; {ended}", r.name),
        }
    }
}

#[cfg(test)]
mod tests;
