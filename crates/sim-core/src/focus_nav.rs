//! Focus navigation (#3351): plan the D-pad or remote presses that move focus to a target node.
//!
//! [`next`] is the geometric focus search of Android's `FocusFinder` (the beam rule) over the
//! focusable nodes of the focused window: a candidate lies in the pressed direction, and one whose
//! beam overlaps the source's beats one that doesn't, then the weighted distance (13 times the
//! major axis squared plus the minor axis squared) decides. Like `FocusFinder` it never wraps:
//! pressing right at the end of a row finds nothing, and the plan goes down and back instead.
//! [`plan`] is a breadth-first search over `next` edges, so the plan is the shortest press
//! sequence, capped at [`Options::max_presses`]; past the cap it answers
//! [`PlanError::Unreachable`] with the closest node it could reach. A one-dimensional list (a
//! watch's crown list) has only vertical edges, so its plans use only up and down. [`confirm`]
//! checks, on the frame after the presses, that the target holds focus.
//!
//! After each press the caller re-observes and re-plans if focus didn't land where `next`
//! predicted. The API's `focus_navigate` steers by [`crate::focus_walk`] instead: it presses, reads
//! and learns, for screens whose focus engine doesn't follow geometry. Pure logic over [`ObserveFrame`]; it needs no device.

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;

use sim_a11y::Bounds;
use sim_a11y::wire::{Node, ObserveFrame, Window};

/// The press cap when a caller names none.
pub const DEFAULT_MAX_PRESSES: usize = 40;

/// A D-pad or remote direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    pub const ALL: [Direction; 4] = [Direction::Up, Direction::Down, Direction::Left, Direction::Right];
}

/// A node of a frame: its window's id and its key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct NodeId {
    pub window: i64,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Options {
    /// The most presses a plan may hold.
    pub max_presses: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self { max_presses: DEFAULT_MAX_PRESSES }
    }
}

/// Why there is no plan.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum PlanError {
    /// The frame has no focused window or no focused node to start from.
    NoFocus,
    /// The target isn't a node of the focused window.
    UnknownTarget { target: NodeId },
    /// The target can't take focus (not focusable, disabled or empty).
    NotFocusable { target: NodeId },
    /// No path within the cap: `closest` is the reachable node nearest the target, and
    /// `presses` get there.
    Unreachable { closest: NodeId, presses: Vec<Direction> },
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanError::NoFocus => f.write_str("no node holds focus, so there is nothing to press from"),
            PlanError::UnknownTarget { target } => write!(f, "node {} isn't in the focused window", target.key),
            PlanError::NotFocusable { target } => write!(f, "node {} can't take focus", target.key),
            PlanError::Unreachable { closest, presses } => {
                write!(f, "unreachable: the closest node is {} after {} presses", closest.key, presses.len())
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// The window focus is in: the focus's window, else the focused window.
fn focus_window(frame: &ObserveFrame) -> Option<&Window> {
    if let Some(f) = &frame.focus {
        return frame.windows.iter().find(|w| w.id == f.window);
    }
    frame.windows.iter().find(|w| w.focused)
}

/// The node holding focus: the frame's focus, else the first node marked focused.
pub fn focused(frame: &ObserveFrame) -> Option<NodeId> {
    let w = focus_window(frame)?;
    if let Some(f) = &frame.focus {
        return Some(NodeId { window: w.id, key: f.node.clone() });
    }
    let root = w.root.as_ref()?;
    root.walk().into_iter().find(|n| n.focused == Some(true)).map(|n| NodeId { window: w.id, key: n.key.clone() })
}

fn can_focus(n: &Node) -> bool {
    n.focusable == Some(true) && n.enabled != Some(false) && n.bounds.is_some_and(|b| b.width > 0 && b.height > 0)
}

/// A rectangle with its edges, in `i64` so no pixel arithmetic overflows.
#[derive(Clone, Copy)]
struct Rect {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl Rect {
    fn of(b: Bounds) -> Rect {
        Rect { left: b.x.into(), top: b.y.into(), right: i64::from(b.x) + i64::from(b.width), bottom: i64::from(b.y) + i64::from(b.height) }
    }
    fn cx(&self) -> i64 {
        self.left + (self.right - self.left) / 2
    }
    fn cy(&self) -> i64 {
        self.top + (self.bottom - self.top) / 2
    }
}

/// `FocusFinder.isCandidate`: `dest` lies at least partly beyond `src` in the direction.
fn is_candidate(src: Rect, dest: Rect, d: Direction) -> bool {
    match d {
        Direction::Left => (src.right > dest.right || src.left >= dest.right) && src.left > dest.left,
        Direction::Right => (src.left < dest.left || src.right <= dest.left) && src.right < dest.right,
        Direction::Up => (src.bottom > dest.bottom || src.top >= dest.bottom) && src.top > dest.top,
        Direction::Down => (src.top < dest.top || src.bottom <= dest.top) && src.bottom < dest.bottom,
    }
}

/// `FocusFinder.beamsOverlap`: the two rectangles overlap on the axis across the direction.
fn beams_overlap(src: Rect, dest: Rect, d: Direction) -> bool {
    match d {
        Direction::Left | Direction::Right => dest.bottom > src.top && dest.top < src.bottom,
        Direction::Up | Direction::Down => dest.right > src.left && dest.left < src.right,
    }
}

fn is_to_direction_of(src: Rect, dest: Rect, d: Direction) -> bool {
    match d {
        Direction::Left => src.left >= dest.right,
        Direction::Right => src.right <= dest.left,
        Direction::Up => src.top >= dest.bottom,
        Direction::Down => src.bottom <= dest.top,
    }
}

fn major_axis_distance(src: Rect, dest: Rect, d: Direction) -> i64 {
    let v = match d {
        Direction::Left => src.left - dest.right,
        Direction::Right => dest.left - src.right,
        Direction::Up => src.top - dest.bottom,
        Direction::Down => dest.top - src.bottom,
    };
    v.max(0)
}

fn major_axis_distance_to_far_edge(src: Rect, dest: Rect, d: Direction) -> i64 {
    let v = match d {
        Direction::Left => src.left - dest.left,
        Direction::Right => dest.right - src.right,
        Direction::Up => src.top - dest.top,
        Direction::Down => dest.bottom - src.bottom,
    };
    v.max(1)
}

fn minor_axis_distance(src: Rect, dest: Rect, d: Direction) -> i64 {
    match d {
        Direction::Left | Direction::Right => (src.cy() - dest.cy()).abs(),
        Direction::Up | Direction::Down => (src.cx() - dest.cx()).abs(),
    }
}

fn weighted_distance(major: i64, minor: i64) -> i64 {
    13 * major * major + minor * minor
}

/// `FocusFinder.beamBeats`: `a` beats `b` because its beam overlaps the source's and `b`'s doesn't
/// (or `b` is no closer in the direction).
fn beam_beats(src: Rect, a: Rect, b: Rect, d: Direction) -> bool {
    let a_in = beams_overlap(src, a, d);
    let b_in = beams_overlap(src, b, d);
    if b_in || !a_in {
        return false;
    }
    if !is_to_direction_of(src, b, d) {
        return true;
    }
    if matches!(d, Direction::Left | Direction::Right) {
        return true;
    }
    major_axis_distance(src, a, d) < major_axis_distance_to_far_edge(src, b, d)
}

/// `FocusFinder.isBetterCandidate`.
fn is_better(src: Rect, rect: Rect, best: Rect, d: Direction) -> bool {
    if !is_candidate(src, rect, d) {
        return false;
    }
    if !is_candidate(src, best, d) {
        return true;
    }
    if beam_beats(src, rect, best, d) {
        return true;
    }
    if beam_beats(src, best, rect, d) {
        return false;
    }
    weighted_distance(major_axis_distance(src, rect, d), minor_axis_distance(src, rect, d))
        < weighted_distance(major_axis_distance(src, best, d), minor_axis_distance(src, best, d))
}

/// The focusable nodes of a window, in tree order, with their rectangles.
fn focusables(w: &Window) -> Vec<(&Node, Rect)> {
    let Some(root) = &w.root else { return Vec::new() };
    root.walk().into_iter().filter(|n| can_focus(n)).filter_map(|n| Some((n, Rect::of(n.bounds?)))).collect()
}

fn best_from<'a>(src: Rect, nodes: &[(&'a Node, Rect)], skip: &str, d: Direction) -> Option<&'a Node> {
    let mut best: Option<(&Node, Rect)> = None;
    for &(n, r) in nodes {
        if n.key == skip {
            continue;
        }
        if best.is_none_or(|(_, b)| is_better(src, r, b, d)) && is_candidate(src, r, d) {
            best = Some((n, r));
        }
    }
    best.map(|(n, _)| n)
}

/// Where focus goes when `direction` is pressed with `from` focused: `FocusFinder`'s choice among
/// the focusable nodes of `from`'s window, `None` at an edge (no wrap) or when `from` isn't a node
/// of the frame.
pub fn next(frame: &ObserveFrame, from: &NodeId, direction: Direction) -> Option<NodeId> {
    let w = frame.windows.iter().find(|w| w.id == from.window)?;
    let all = focusables(w);
    let src = match all.iter().find(|(n, _)| n.key == from.key) {
        Some((_, r)) => *r,
        None => Rect::of(w.root.as_ref()?.walk().into_iter().find(|n| n.key == from.key)?.bounds?),
    };
    best_from(src, &all, &from.key, direction).map(|n| NodeId { window: w.id, key: n.key.clone() })
}

/// The shortest presses from the focused node to `target`, at most [`DEFAULT_MAX_PRESSES`].
pub fn plan(frame: &ObserveFrame, target: &NodeId) -> Result<Vec<Direction>, PlanError> {
    plan_with(frame, target, &Options::default())
}

/// [`plan`] with a press cap. Ties between equally short plans go to the first in the order up,
/// down, left, right.
pub fn plan_with(frame: &ObserveFrame, target: &NodeId, opts: &Options) -> Result<Vec<Direction>, PlanError> {
    let start = focused(frame).ok_or(PlanError::NoFocus)?;
    let w = focus_window(frame).ok_or(PlanError::NoFocus)?;
    let root = w.root.as_ref().ok_or(PlanError::NoFocus)?;
    let Some(node) = (target.window == w.id).then(|| root.walk().into_iter().find(|n| n.key == target.key)).flatten() else {
        return Err(PlanError::UnknownTarget { target: target.clone() });
    };
    if !can_focus(node) {
        return Err(PlanError::NotFocusable { target: target.clone() });
    }
    // Every node's edges come from one set of rectangles, built once.
    let all = focusables(w);
    let rects: BTreeMap<&str, Rect> = all.iter().map(|(n, r)| (n.key.as_str(), *r)).collect();

    let mut paths: BTreeMap<String, Vec<Direction>> = BTreeMap::new();
    paths.insert(start.key.clone(), Vec::new());
    let mut queue = VecDeque::from([start.key.clone()]);
    while let Some(key) = queue.pop_front() {
        let path = paths[&key].clone();
        if key == target.key {
            return Ok(path);
        }
        if path.len() >= opts.max_presses {
            continue;
        }
        let Some(src) = rects
            .get(key.as_str())
            .copied()
            .or_else(|| root.walk().into_iter().find(|n| n.key == key).and_then(|n| n.bounds).map(Rect::of))
        else {
            continue;
        };
        for d in Direction::ALL {
            if let Some(n) = best_from(src, &all, &key, d)
                && !paths.contains_key(&n.key)
            {
                let mut p = path.clone();
                p.push(d);
                paths.insert(n.key.clone(), p);
                queue.push_back(n.key.clone());
            }
        }
    }
    let goal = rects[target.key.as_str()];
    let (cx, cy) = (goal.cx(), goal.cy());
    let dist = |k: &str| rects.get(k).map_or(i64::MAX, |r| (r.cx() - cx).pow(2) + (r.cy() - cy).pow(2));
    // Closest by center distance, then fewest presses, then key: deterministic.
    let (closest, presses) = paths
        .iter()
        .min_by(|(ak, ap), (bk, bp)| dist(ak).cmp(&dist(bk)).then(ap.len().cmp(&bp.len())).then(ak.cmp(bk)))
        .map(|(k, p)| (k.clone(), p.clone()))
        .unwrap_or((start.key.clone(), Vec::new()));
    Err(PlanError::Unreachable { closest: NodeId { window: w.id, key: closest }, presses })
}

/// Whether `target` holds focus in the frame after the presses.
pub fn confirm(frame_after: &ObserveFrame, target: &NodeId) -> bool {
    focused(frame_after).is_some_and(|f| &f == target)
}

#[cfg(test)]
mod tests;
