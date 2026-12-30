//! Scrolling until an element shows (#4461, #4456): AutoMobile's `ScrollSearchSession`, over a
//! [`Surface`] (a device's observe frames and its swipes) so a test drives it with a fake.
//!
//! The search follows AutoMobile's `lookFor` (`ScrollSearchSession.ts`, `lookForScroll.ts`,
//! `AutoTargetSelector.ts`):
//!
//! - **Already there.** The target is looked for first. A match whose center is inside the scroll
//!   container ends the search with no swipe; a match outside it (under a toolbar, behind a tab
//!   bar) doesn't count.
//! - **The container** is the one `container` selects, else the innermost scrollable that holds the
//!   screen's center and scrolls along `direction` (a full-screen one only when no other is), else
//!   the screen. It is chosen again on every settled frame; a frame without it keeps the last one.
//! - **A swipe** moves 75% of the container along `direction`, from its center, so a quarter of
//!   the last page is still in view. The search then waits for the frame to settle (two frames a
//!   pause apart that read alike, at most 1.5 s, never past the time left) and looks again.
//! - **End of list** is a swipe that moved nothing: the whole frame reads as it did, or the items
//!   inside the container sit where they sat (chrome outside it changing, a clock, doesn't count as
//!   movement). `maxUnchangedSwipes` of them in a row (2) end `direction`. A failed swipe, one
//!   tolerated, says nothing about the end.
//! - **The way back.** After the end the search sweeps the other way, half-container swipes
//!   (50%, AutoMobile's `computeHalfScreenReverseCoords`: from 25% to 75% of the container), at
//!   most twice the swipes that moved plus `maxUnchangedSwipes`, which returns past the start,
//!   and while the time left covers another one. Its end ends the search. A target
//!   scrolled past before the search began is found there.
//! - **Limits.** `maxSwipes` (no cap), `maxTime` (15 s) and the cancel flag are read before every
//!   swipe; a cancel leaves a [`Report`] with the swipes sent, since the screen has scrolled.
//!
//! Matching is [`resolve_all`]'s: AutoMobile's rules, `exact: true` for the old lookup.
//!
//! Pure over the [`Surface`]: no I/O, no clock of its own.

use std::hash::{Hash, Hasher};

use serde_json::{Value, json};
use sim_a11y::wire::{Node, ObserveFrame};
use sim_a11y::{Bounds, Role};

use super::{Error, Intent, Query, Strategy, description, flatten, native_str, non_empty, resolve, resolve_all, text};

/// What a swipe covers of the container going on: a quarter stays in view for the next look.
const FORWARD_TRAVEL: f64 = 0.75;
/// What a swipe of the way back covers: half of the container, from 25% to 75% of it.
const REVERSE_TRAVEL: f64 = 0.5;
/// The pause before the frame after a swipe is read: a read straight after can be the old frame.
const SETTLE_PAUSE_MS: u64 = 150;
/// The longest the settle check polls for a frame that reads like the one before.
const SETTLE_MAX_MS: u64 = 1500;
/// Time left for the search that settling leaves alone.
const SETTLE_RESERVE_MS: u64 = 300;
/// A settle check shorter than this isn't worth its reads.
const SETTLE_MIN_MS: u64 = 100;

/// The way a swipe goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    pub fn parse(s: &str) -> Option<Direction> {
        match s {
            "up" => Some(Direction::Up),
            "down" => Some(Direction::Down),
            "left" => Some(Direction::Left),
            "right" => Some(Direction::Right),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Up => "up",
            Direction::Down => "down",
            Direction::Left => "left",
            Direction::Right => "right",
        }
    }

    pub fn opposite(self) -> Direction {
        match self {
            Direction::Up => Direction::Down,
            Direction::Down => Direction::Up,
            Direction::Left => Direction::Right,
            Direction::Right => Direction::Left,
        }
    }

    fn vertical(self) -> bool {
        matches!(self, Direction::Up | Direction::Down)
    }

    /// One step along the direction in screen pixels (y grows downward).
    fn unit(self) -> (i64, i64) {
        match self {
            Direction::Up => (0, -1),
            Direction::Down => (0, 1),
            Direction::Left => (-1, 0),
            Direction::Right => (1, 0),
        }
    }
}

/// How long a search goes on: AutoMobile's `lookFor.maxSwipes`, `maxTime` and `maxUnchangedSwipes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Swipes at most, both ways together; `None` is no cap (the time still ends the search).
    pub max_swipes: Option<u32>,
    pub max_time_ms: u64,
    /// Swipes in a row that move nothing before a way is at its end.
    pub max_unchanged: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_swipes: None, max_time_ms: 15_000, max_unchanged: 2 }
    }
}

/// What to look for and where.
#[derive(Clone, Debug)]
pub struct Request {
    pub target: Query,
    /// The way the swipes go (`swipe`: the finger; `scroll`: the content; the [`Surface`] knows).
    pub direction: Direction,
    /// The scroll container; `None` picks one.
    pub container: Option<Query>,
    pub limits: Limits,
}

/// One swipe, as a stroke about `(x, y)`: the finger (or the content) moves `(dx, dy)` pixels in
/// all, `direction` being the way. The device's method turns it into its own arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub direction: Direction,
    pub x: i64,
    pub y: i64,
    pub dx: i64,
    pub dy: i64,
}

/// The device a search runs on.
pub trait Surface {
    /// The screen now.
    fn observe(&mut self) -> Result<ObserveFrame, String>;
    /// Sends one swipe. `Err` is a swipe the device refused.
    fn swipe(&mut self, mv: &Move) -> Result<(), String>;
    fn now_ms(&mut self) -> u64;
    fn sleep_ms(&mut self, ms: u64);
    /// True once the run was asked to stop.
    fn canceled(&mut self) -> bool;
}

/// The element a search found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub bounds: Bounds,
    pub text: Option<String>,
    pub id: Option<String>,
}

/// Why a search that didn't find the element stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// `direction` and the way back both moved nothing for `maxUnchangedSwipes` swipes.
    BothEnds,
    /// `direction` ended and the way back covered the range searched, to the start.
    Covered,
    /// `direction` ended and the time left couldn't cover another swipe back.
    ReverseTime,
    /// `maxTime` ran out before `direction` ended.
    Time,
    /// `maxSwipes` were sent before the search ended either way.
    Swipes,
}

/// How a search ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    Found(Hit),
    Missed(Miss),
    /// The run was canceled; the screen has scrolled as far as `swipes` says.
    Canceled,
}

/// What a search did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub ended: Ended,
    /// Swipes sent, both ways.
    pub swipes: u32,
    /// Swipes after which the settled screen differed.
    pub moved_swipes: u32,
    /// Of `swipes`, the ones that went back after `direction` ended.
    pub reverse_swipes: u32,
    pub elapsed_ms: u64,
}

/// A search the device ended: what failed, and how many swipes had gone out (the screen has
/// scrolled that far).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
    pub swipes: u32,
}

impl Report {
    /// `direction` was exhausted (`reachedEnd` in AutoMobile's answer): a miss that isn't the time
    /// or the swipe cap ending a search that was still moving.
    pub fn reached_end(&self) -> bool {
        matches!(self.ended, Ended::Missed(Miss::BothEnds | Miss::Covered | Miss::ReverseTime))
    }

    /// What a step answers: the found element and what it took, `found: false` and why otherwise.
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "found": matches!(self.ended, Ended::Found(_)),
            "swipes": self.swipes,
            "moved_swipes": self.moved_swipes,
            "reached_end": self.reached_end(),
            "elapsed_ms": self.elapsed_ms,
        });
        if let Ended::Found(hit) = &self.ended {
            let mut e = json!({"x": hit.bounds.x, "y": hit.bounds.y, "width": hit.bounds.width, "height": hit.bounds.height});
            if let Some(t) = &hit.text {
                e["text"] = json!(t);
            }
            if let Some(i) = &hit.id {
                e["id"] = json!(i);
            }
            v["element"] = e;
        }
        v
    }

    /// Why the element wasn't found, in AutoMobile's words. `what` names the target
    /// (`{"text":"Privacy"}`). `None` for a search that found it or was canceled.
    pub fn miss_message(&self, req: &Request, what: &str) -> Option<String> {
        let Ended::Missed(miss) = &self.ended else { return None };
        let (way, back) = (req.direction.as_str(), req.direction.opposite().as_str());
        let n = req.limits.max_unchanged;
        let ends = match miss {
            Miss::BothEnds => Some(format!(
                "Scroll reached end of container in both directions ({way} and {back}; no change after {n} consecutive swipes each way)"
            )),
            Miss::Covered => Some(format!(
                "Scroll reached end of container going {way} (no change after {n} consecutive swipes); the {back} sweep then covered the searched range back past the start ({} swipes)",
                self.reverse_swipes
            )),
            Miss::ReverseTime => Some(format!(
                "Scroll reached end of container going {way} (no change after {n} consecutive swipes); the {back} sweep stopped after {} swipes because the {}ms search time budget could not cover another swipe",
                self.reverse_swipes, req.limits.max_time_ms
            )),
            Miss::Time | Miss::Swipes => None,
        };
        Some(match ends {
            Some(ends) => format!(
                "{ends}. {what} not found. {} swipes moved the screen. The item may be absent from this container, or the swipe direction may be wrong.",
                self.moved_swipes
            ),
            None => {
                let cap = req.limits.max_swipes.map_or(String::new(), |c| format!(", maxSwipes={c}"));
                format!(
                    "{what} not found after scrolling for {}ms ({} swipes, maxTime={}ms{cap}). The search hit a limit before it reached the end of the list: raise maxTime or maxSwipes.",
                    self.elapsed_ms, self.swipes, req.limits.max_time_ms
                )
            }
        })
    }
}

// ---- The search ------------------------------------------------------------------------------

/// Looks for `req.target`, swiping until it shows or the search can go no further.
pub fn search(surface: &mut dyn Surface, req: &Request) -> Result<Report, Failure> {
    Search { surface, req, swipes: 0 }.run()
}

struct Search<'a> {
    surface: &'a mut dyn Surface,
    req: &'a Request,
    swipes: u32,
}

impl Search<'_> {
    fn fail(&self, message: impl Into<String>) -> Failure {
        Failure { message: message.into(), swipes: self.swipes }
    }

    fn observe(&mut self) -> Result<ObserveFrame, Failure> {
        self.surface.observe().map_err(|e| self.fail(format!("observe: {e}")))
    }

    fn run(mut self) -> Result<Report, Failure> {
        let req = self.req;
        let limits = req.limits;
        let start = self.surface.now_ms();
        let elapsed = |s: &mut dyn Surface| s.now_ms().saturating_sub(start);

        let mut frame = self.observe()?;
        let mut container = pick_container(&frame, req.direction, req.container.as_ref(), None)
            .map_err(|e| self.fail(format!("the scroll container: {e}")))?;
        let mut moved = 0u32;
        let mut moved_forward = 0u32;
        let mut unchanged = 0u32;
        let mut failed_before = false;
        let mut reverse = false;
        let mut reverse_swipes = 0u32;
        let mut reverse_ms = 0u64;
        let mut last_swipe_ms = 0u64;
        let mut reverse_budget: Option<u32> = None;
        let mut print = fingerprint(&frame);

        macro_rules! report {
            ($ended:expr) => {
                Report { ended: $ended, swipes: self.swipes, moved_swipes: moved, reverse_swipes, elapsed_ms: elapsed(self.surface) }
            };
        }

        if let Some(hit) = find(&frame, &req.target, container).map_err(|e| self.fail(e.to_string()))? {
            return Ok(report!(Ended::Found(hit)));
        }
        loop {
            if self.surface.canceled() {
                return Ok(report!(Ended::Canceled));
            }
            let spent = elapsed(self.surface);
            if reverse {
                let per_swipe = if reverse_swipes > 0 { reverse_ms / u64::from(reverse_swipes) } else { last_swipe_ms };
                if reverse_budget.is_some_and(|b| reverse_swipes >= b) {
                    return Ok(report!(Ended::Missed(Miss::Covered)));
                }
                if limits.max_time_ms.saturating_sub(spent) < per_swipe || spent >= limits.max_time_ms {
                    return Ok(report!(Ended::Missed(Miss::ReverseTime)));
                }
            } else if spent >= limits.max_time_ms {
                return Ok(report!(Ended::Missed(Miss::Time)));
            }
            if limits.max_swipes.is_some_and(|cap| self.swipes >= cap) {
                return Ok(report!(Ended::Missed(Miss::Swipes)));
            }

            let began = self.surface.now_ms();
            let way = if reverse { req.direction.opposite() } else { req.direction };
            let mv = plan_move(container, way, if reverse { REVERSE_TRAVEL } else { FORWARD_TRAVEL });
            let before = signature(&frame, container);
            let mut failed = false;
            match self.surface.swipe(&mv) {
                Ok(()) => {
                    self.swipes += 1;
                    failed_before = false;
                }
                // One refused swipe is tolerated and says nothing about the end; two in a row end the search.
                Err(_) if !failed_before => {
                    failed = true;
                    failed_before = true;
                }
                Err(e) => return Err(self.fail(format!("swipe failed: {e}"))),
            }
            if reverse {
                reverse_swipes += 1;
            }

            frame = self.settle(start, limits.max_time_ms)?;
            let after = pick_container(&frame, req.direction, req.container.as_ref(), Some(container)).unwrap_or(container);
            let now_print = fingerprint(&frame);
            let did_move = !failed && now_print != print && !(before.is_some() && signature(&frame, container) == before);
            let found = find(&frame, &req.target, after).map_err(|e| self.fail(e.to_string()))?;
            container = after;
            print = now_print;
            let took = self.surface.now_ms().saturating_sub(began);
            last_swipe_ms = took;
            if reverse {
                reverse_ms += took;
            }
            // The swipe that brought the element in moved the screen as much as any other.
            if did_move {
                moved += 1;
                if !reverse {
                    moved_forward += 1;
                }
            }
            if let Some(hit) = found {
                return Ok(report!(Ended::Found(hit)));
            }

            // A swipe that moved the screen, or that the device refused, is no evidence of an end.
            if did_move || failed {
                unchanged = 0;
            } else {
                unchanged += 1;
                if unchanged >= limits.max_unchanged {
                    if reverse {
                        return Ok(report!(Ended::Missed(Miss::BothEnds)));
                    }
                    reverse = true;
                    unchanged = 0;
                    // Half-screen swipes back, twice the swipes that moved and the end check: past the start.
                    // A search that never moved has no range to bound.
                    reverse_budget = (moved_forward > 0).then(|| 2 * moved_forward + limits.max_unchanged);
                }
            }
        }
    }

    /// The frame after a swipe, once it has stopped moving: read after a pause, then again until
    /// two reads in a row agree or the settle time is spent.
    fn settle(&mut self, start: u64, max_time_ms: u64) -> Result<ObserveFrame, Failure> {
        self.surface.sleep_ms(SETTLE_PAUSE_MS);
        let mut frame = self.observe()?;
        let spent = self.surface.now_ms().saturating_sub(start);
        let budget = SETTLE_MAX_MS.min(max_time_ms.saturating_sub(spent).saturating_sub(SETTLE_RESERVE_MS));
        if budget <= SETTLE_MIN_MS {
            return Ok(frame);
        }
        let from = self.surface.now_ms();
        let mut last = fingerprint(&frame);
        while self.surface.now_ms().saturating_sub(from) < budget && !self.surface.canceled() {
            self.surface.sleep_ms(SETTLE_PAUSE_MS);
            let next = self.observe()?;
            let print = fingerprint(&next);
            frame = next;
            if print == last {
                break;
            }
            last = print;
        }
        Ok(frame)
    }
}

/// The swipe that goes `way` across `container` and covers `travel` of it.
pub fn plan_move(container: Bounds, way: Direction, travel: f64) -> Move {
    let (ux, uy) = way.unit();
    let extent = if way.vertical() { container.height } else { container.width };
    let distance = (f64::from(extent) * travel) as i64;
    let (cx, cy) = container.center();
    Move { direction: way, x: i64::from(cx), y: i64::from(cy), dx: ux * distance, dy: uy * distance }
}

// ---- Finding the element ---------------------------------------------------------------------

/// The best match whose center is inside `container` (a match under a toolbar or past the list's
/// edge isn't in reach yet), `None` when none is.
fn find(frame: &ObserveFrame, target: &Query, container: Bounds) -> Result<Option<Hit>, Error> {
    let inside = |b: Bounds| {
        let (x, y) = b.center();
        container.contains(x, y)
    };
    let hit = |node: &Node, b: Bounds| Hit {
        bounds: b,
        text: text(node, frame.platform == "ios").or(description(node)).map(str::to_owned),
        id: super::element_id(node).map(str::to_owned),
    };
    // `index` and `unique` ask the resolver to pick; everything else takes the first in reach.
    if target.index.is_some() || target.strategy == Strategy::Unique {
        return match resolve(frame, target, Intent::Inspect) {
            Ok(r) => Ok(inside(r.bounds).then(|| hit(r.matched, r.bounds))),
            Err(Error::NotFound) => Ok(None),
            Err(e) => Err(e),
        };
    }
    match resolve_all(frame, target, Intent::Inspect) {
        Ok(all) => Ok(all.into_iter().find(|r| inside(r.bounds)).map(|r| hit(r.matched, r.bounds))),
        Err(Error::NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

// ---- The container ---------------------------------------------------------------------------

/// The box a swipe goes across: the node `explicit` selects, else the scrollable
/// `auto_container` picks, else `fallback` (the last frame's), else the screen.
///
/// Only the part a finger can swipe: a list's box may reach past the screen (iOS gives a scroll
/// view's whole content) or under the status bar, where a swipe opens the notification shade.
pub fn pick_container(frame: &ObserveFrame, way: Direction, explicit: Option<&Query>, fallback: Option<Bounds>) -> Result<Bounds, Error> {
    container_box(frame, way, explicit, fallback).map(|b| swipeable(frame, b))
}

/// The part of the screen a finger can swipe, for a gesture across no container.
pub fn screen_area(frame: &ObserveFrame) -> Result<Bounds, Error> {
    screen_bounds(frame).map(|b| swipeable(frame, b)).ok_or_else(|| Error::Invalid("the observe frame has no display size".into()))
}

/// `b` inside the screen less its system insets (AutoMobile's `insetSwipeBounds`); inside the screen
/// when nothing of it is clear of them.
fn swipeable(frame: &ObserveFrame, b: Bounds) -> Bounds {
    let (Some(screen), Some(display)) = (screen_bounds(frame), frame.displays.first()) else { return b };
    let insets =
        display.insets.as_ref().map(|i| i.system_bars.visible).or(display.safe_area.as_ref().map(|s| s.insets)).unwrap_or_default();
    let clear = Bounds::from_corners(insets.left, insets.top, screen.width - insets.right, screen.height - insets.bottom);
    [clear, screen].iter().map(|area| b.intersection(area)).find(|part| part.width > 0 && part.height > 0).unwrap_or(b)
}

fn container_box(frame: &ObserveFrame, way: Direction, explicit: Option<&Query>, fallback: Option<Bounds>) -> Result<Bounds, Error> {
    if let Some(q) = explicit {
        return match resolve(frame, q, Intent::Inspect) {
            Ok(r) => Ok(r.bounds),
            Err(Error::NotFound) if fallback.is_some() => Ok(fallback.unwrap_or_default()),
            Err(e) => Err(e),
        };
    }
    let screen = screen_bounds(frame).ok_or_else(|| Error::Invalid("the observe frame has no display size".into()))?;
    Ok(auto_container(frame, way, screen).or(fallback).unwrap_or(screen))
}

/// Whether `node`'s box is the one a swipe `way` goes across when the call names no container.
pub(super) fn auto_picks(frame: &ObserveFrame, way: Direction, node: &Node) -> bool {
    screen_bounds(frame).and_then(|s| auto_container(frame, way, s)).is_some_and(|b| Some(b) == node.bounds)
}

fn screen_bounds(frame: &ObserveFrame) -> Option<Bounds> {
    let d = frame.displays.first()?;
    Some(Bounds { x: 0, y: 0, width: d.width, height: d.height })
}

/// A node a person can scroll: Android's `scrollable` flag or a `scroll` action, an iOS list or
/// scroll view.
pub(super) fn scrollable(node: &Node, ios: bool) -> bool {
    node.native.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|v| v == "scrollable"))
        || node.actions.iter().any(|a| a.starts_with("scroll"))
        || (ios && matches!(node.role, Role::List | Role::ScrollView))
}

/// The axis a node is known to scroll along, from its orientation or the class names that have one.
pub(super) fn known_axis(node: &Node) -> Option<bool> {
    if let Some(o) = native_str(node, "orientation") {
        match o.to_ascii_lowercase().as_str() {
            "vertical" => return Some(true),
            "horizontal" => return Some(false),
            _ => {}
        }
    }
    let class = non_empty(native_str(node, "class"))?;
    match class.rsplit('.').next().unwrap_or(class) {
        "HorizontalScrollView" | "ViewPager" | "ViewPager2" | "LazyRow" => Some(false),
        "ScrollView" | "NestedScrollView" | "ListView" | "ExpandableListView" | "LazyColumn" => Some(true),
        _ => None,
    }
}

/// `AutoTargetSelector.selectAutoTargetScrollable`: of the scrollables that scroll along `way`
/// (an unknown axis does), leave out the one the size of the screen when another exists; of those
/// holding the screen's center, the smallest (the innermost); else, preferring a shape that suits
/// the axis, the largest. The keyboard's window is looked in only when the app's has none.
fn auto_container(frame: &ObserveFrame, way: Direction, screen: Bounds) -> Option<Bounds> {
    let ios = frame.platform == "ios";
    let flat = flatten(frame);
    let windows: Vec<&sim_a11y::wire::Window> = frame.windows.iter().filter(|w| w.root.is_some()).collect();
    // The box of each candidate, and whether its class or orientation names the axis it scrolls on.
    let candidates = |keyboard: bool| -> Vec<(Bounds, bool)> {
        flat.iter()
            .filter(|f| f.on_screen && windows.get(f.window).is_some_and(|w| w.kind == "keyboard") == keyboard)
            .filter(|f| scrollable(f.node, ios) && known_axis(f.node).is_none_or(|vertical| vertical == way.vertical()))
            .filter_map(|f| f.node.bounds.map(|b| (b, known_axis(f.node).is_some())))
            .collect()
    };
    let mut pool = candidates(false);
    if pool.is_empty() {
        pool = candidates(true);
    }
    if pool.iter().any(|(b, _)| *b != screen) {
        pool.retain(|(b, _)| *b != screen);
    }
    let area = |b: &Bounds| i64::from(b.width) * i64::from(b.height);
    let (cx, cy) = screen.center();
    // `min_by_key` keeps the first of equal sizes: the outer of nested scrollables with one box.
    if let Some((b, _)) = pool.iter().filter(|(b, _)| b.contains(cx, cy)).min_by_key(|(b, _)| area(b)) {
        return Some(*b);
    }
    // Shape is a preference once the center can't decide: a known axis, or a box longer along it.
    let suits = |(b, known): &&(Bounds, bool)| *known || (if way.vertical() { b.height >= b.width } else { b.width >= b.height });
    let preferred: Vec<&(Bounds, bool)> = if pool.len() > 1 { pool.iter().filter(suits).collect() } else { Vec::new() };
    let from = if preferred.is_empty() { pool.iter().collect() } else { preferred };
    // The first of the largest: `max_by_key` keeps the last, so look from the end.
    from.into_iter().rev().max_by_key(|(b, _)| area(b)).map(|(b, _)| *b)
}

// ---- Did the screen move ---------------------------------------------------------------------

fn hash_bounds(h: &mut impl Hasher, b: Bounds) {
    (b.x, b.y, b.width, b.height).hash(h);
}

/// What names a node on screen: its label, value, text, description and id; `None` for one with none.
pub(super) fn named(node: &Node, h: &mut impl Hasher) -> bool {
    let parts = [node.label.as_deref(), node.value.as_deref(), native_str(node, "text"), native_str(node, "desc"), super::element_id(node)];
    parts.iter().for_each(|p| p.hash(h));
    parts.iter().any(Option::is_some)
}

/// A hash of everything on screen, windows and all: two reads of a stopped screen agree, a moving
/// one doesn't. The frame's own counters (`seq`, the time) are not in it.
pub fn fingerprint(frame: &ObserveFrame) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for f in flatten(frame).iter().filter(|f| f.on_screen) {
        f.window.hash(&mut h);
        f.node.role.as_str().hash(&mut h);
        named(f.node, &mut h);
        if let Some(b) = f.node.bounds {
            hash_bounds(&mut h, b);
        }
    }
    h.finish()
}

/// The named things inside `container` and where they are (`containerContentSignature`): equal
/// before and after a swipe means the list didn't move, whatever changed outside it. `None`: nothing
/// named is in it, which is no evidence.
fn signature(frame: &ObserveFrame, container: Bounds) -> Option<u64> {
    let ios = frame.platform == "ios";
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut items = 0usize;
    for f in flatten(frame).iter().filter(|f| f.on_screen && !scrollable(f.node, ios)) {
        let Some(b) = f.node.bounds else { continue };
        let (x, y) = b.center();
        if !container.contains(x, y) {
            continue;
        }
        if named(f.node, &mut h) {
            hash_bounds(&mut h, b);
            items += 1;
        }
    }
    (items > 0).then(|| h.finish())
}

#[cfg(test)]
#[path = "scroll_search_tests.rs"]
mod tests;
