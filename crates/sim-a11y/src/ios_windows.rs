//! Where iPadOS app windows are on screen, and which app is in front (#4451).
//!
//! In Windowed Apps, Split View and Stage Manager an app's process gives its tree in its window's
//! own space, from (0, 0) at its own size, and iPadOS places that window elsewhere, drawn about
//! 0.5% smaller when it isn't focused. SpringBoard, read in the same answer, knows where: its
//! switcher holds a card per window, `card:<bundle>:sceneID:<scene>`, whose box is the window's on
//! screen, and its menu bar names the focused app. [`arrange`] reads both and
//!
//! - moves (and scales) each app window onto its card, as AutoMobile places a background window
//!   (`ElementLocator+VisibleWindows.swift`, `backgroundWindowPlacement`). A window whose card can't
//!   be told is left out, with an error saying so: its boxes would name the wrong pixels;
//! - says which app is focused: the one the menu bar names, else the only one whose card has the
//!   window controls. The cards' own order says nothing (the helper gives them by position);
//! - drops what the focused window covers from the windows of the other apps, by the center of each
//!   node, so a press on a node the read gives never lands on the window over it. What one background
//!   window covers of another isn't known, and stays.
//!
//! SpringBoard gives its own windows in the portrait screen's space however the interface is turned
//! (checked on iPadOS 27.2 at each turn: the home screen, the Dock, the status bar, a permission prompt), while an app's
//! are in the turned interface's: [`upright`] turns SpringBoard's first, on every device.
//!
//! An app as large as the screen (every iPhone app) is already in screen space and stays as read. An
//! app Stage Manager keeps in its strip isn't running, so it has no window here; its card is a labeled
//! element of SpringBoard's window.

use serde_json::{Value, json};

use super::ios_ax::{Observation, ProcessError, SPRINGBOARD, Window, WindowKind, each_node, turn_bounds};
use super::{A11yNode, Bounds, Role};

/// The smallest scale taken for a background window (AutoMobile's `minBackgroundWindowScale`).
const MIN_SCALE: f64 = 0.5;
/// How far a card may be from the scaled window, in pixels: a point, and the boxes' rounding.
const SLACK: f64 = 3.0;
/// The view holding the focused app's name in iPadOS's menu bar.
const MENU_BAR_CLASS: &str = "SBMenuBarActivationView";

/// One window in SpringBoard's switcher.
#[derive(Debug)]
struct Card {
    bundle: String,
    label: Option<String>,
    bounds: Bounds,
    /// It hosts the window's live content; a background window shows a snapshot.
    live: bool,
    controls: bool,
}

/// How an app's process ranks among the apps on screen, by what SpringBoard shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rank {
    Focused,
    /// Its window is live beside the focused one (the other half of a Split View).
    Live,
    Background,
}

/// The ranks of the apps on screen by pid, from [`arrange`]; empty where SpringBoard names no focused app.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Ranks(Vec<(i32, Rank)>);

impl Ranks {
    pub(crate) fn of(&self, pid: i32) -> Rank {
        self.0.iter().find(|r| r.0 == pid).map_or(Rank::Background, |r| r.1)
    }

    pub(crate) fn focused(&self) -> Option<i32> {
        self.0.iter().find(|r| r.1 == Rank::Focused).map(|r| r.0)
    }
}

/// Where a window's space is on screen: `origin + point * scale`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placement {
    origin: (f64, f64),
    scale: f64,
}

impl Placement {
    /// `window`, as its process gives it, onto `card`: only a uniformly scaled copy fits.
    fn onto(window: Bounds, card: Bounds) -> Option<Placement> {
        let (w, h) = (f64::from(window.width), f64::from(window.height));
        let (cw, ch) = (f64::from(card.width), f64::from(card.height));
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let same = (w - cw).abs() <= 1.0 && (h - ch).abs() <= 1.0;
        let scale = if same { 1.0 } else { ch / h };
        let fits = same || ((MIN_SCALE..1.0).contains(&scale) && (cw - w * scale).abs() <= SLACK);
        let origin = (f64::from(card.x) - f64::from(window.x) * scale, f64::from(card.y) - f64::from(window.y) * scale);
        fits.then_some(Placement { origin, scale })
    }

    fn place(self, b: Bounds) -> Bounds {
        let x = |v: i32| (self.origin.0 + f64::from(v) * self.scale).round() as i32;
        let y = |v: i32| (self.origin.1 + f64::from(v) * self.scale).round() as i32;
        Bounds::from_corners(x(b.x), y(b.y), x(b.x.saturating_add(b.width)), y(b.y.saturating_add(b.height)))
    }
}

/// Puts `o`'s app windows where SpringBoard shows them and answers how the apps rank (module doc).
/// `o` is as the helper gave it, not arranged before.
pub(crate) fn arrange(o: &mut Observation, rotation: u8) -> Ranks {
    for w in o.windows.iter_mut().filter(|w| w.bundle_id.as_deref() == Some(SPRINGBOARD)) {
        upright(w, rotation);
    }
    let mut cards = Vec::new();
    let mut menu = None;
    let mut screen = None;
    for w in o.windows.iter().filter(|w| w.bundle_id.as_deref() == Some(SPRINGBOARD)) {
        let known = cards.len();
        collect(&w.root, &mut cards, &mut menu);
        if cards.len() > known {
            screen = w.bounds;
        }
    }
    let Some(screen) = screen else { return Ranks::default() };
    place(o, &cards, screen);
    let Some(front) = focused(&cards, menu.as_deref()) else { return Ranks::default() };
    let mut ranks: Vec<(i32, Rank)> = Vec::new();
    for w in o.windows.iter().filter(|w| w.kind == WindowKind::Application) {
        if ranks.iter().any(|r| r.0 == w.pid) {
            continue;
        }
        let of_app = |c: &&Card| Some(c.bundle.as_str()) == w.bundle_id.as_deref();
        let rank = match cards.iter().filter(of_app).any(|c| c.live) {
            _ if w.bundle_id.as_deref() == Some(front.bundle.as_str()) => Rank::Focused,
            true => Rank::Live,
            false => Rank::Background,
        };
        ranks.push((w.pid, rank));
    }
    let ranks = Ranks(ranks);
    if let Some(pid) = ranks.focused() {
        cover(o, pid, front.bounds, &cards);
    }
    ranks
}

/// Turns a SpringBoard window from the portrait screen's space into the interface's, `rotation`
/// clockwise quarter turns from it. A window already as wide as a turned interface stays as read.
fn upright(w: &mut Window, rotation: u8) {
    let turned_already = |b: Bounds| rotation % 2 == 1 && b.width >= b.height;
    let Some(screen) = w.bounds.filter(|&b| !rotation.is_multiple_of(4) && !turned_already(b)) else { return };
    let size = (screen.width.unsigned_abs(), screen.height.unsigned_abs());
    let turn = |b: Bounds| turn_bounds(b, size, 4 - rotation % 4);
    w.bounds = Some(turn(screen));
    turn_node(&mut w.root, &turn);
}

/// Turns `n` and what is in it. What another process draws in it (a widget) is upright in its own
/// space: it moves with its host's corner (`native.remote_offset`).
fn turn_node(n: &mut A11yNode, turn: &dyn Fn(Bounds) -> Bounds) {
    let from = n.bounds;
    n.bounds = from.map(turn);
    let (Some(from), Some(to), Some(offset)) = (from, n.bounds, n.native.get("remote_offset").and_then(|o| o.as_array())) else {
        for c in &mut n.children {
            turn_node(c, turn);
        }
        return;
    };
    let by = (to.x - from.x, to.y - from.y);
    let moved = |v: &Value, by: i32| v.as_i64().map_or_else(|| v.clone(), |v| json!(v + i64::from(by)));
    if let [x, y] = offset.as_slice() {
        let offset = json!([moved(x, by.0), moved(y, by.1)]);
        n.native.insert("remote_offset".into(), offset);
    }
    for c in &mut n.children {
        each_node(c, &mut |n| n.bounds = n.bounds.map(|b| Bounds { x: b.x + by.0, y: b.y + by.1, ..b }));
    }
}

/// Whether `n`, an element of SpringBoard's switcher window, only frames an app window of `o` (its
/// card and the empty views in it), so what takes a touch there is that window. The window controls,
/// the resize grabber and a menu are not, nor is a card where no window is (the app switcher's).
pub(crate) fn frames(n: &A11yNode, o: &Observation) -> bool {
    if n.identifier.as_deref().is_some_and(|i| i.starts_with("card:")) {
        let near = |a: i32, b: i32| (a - b).abs() <= 2;
        let same = |a: Bounds, b: Bounds| near(a.x, b.x) && near(a.y, b.y) && near(a.width, b.width) && near(a.height, b.height);
        let shown = |b: Bounds| o.windows.iter().any(|w| w.kind == WindowKind::Application && w.bounds.is_some_and(|w| same(w, b)));
        return n.bounds.is_some_and(shown);
    }
    // The card's page view offers to scroll and is empty, so its actions don't count.
    n.label.is_none() && (n.role == Role::ScrollView || n.role == Role::Group && n.actions.is_empty())
}

/// SpringBoard's window of cards.
pub(crate) const SWITCHER_CLASS: &str = "SBMainSwitcherWindow";

fn collect(n: &A11yNode, cards: &mut Vec<Card>, menu: &mut Option<String>) {
    if n.native.get("class").and_then(|c| c.as_str()) == Some(MENU_BAR_CLASS) {
        *menu = menu.take().or_else(|| n.children.iter().find_map(|c| c.label.clone()));
    }
    if let Some((bundle, _)) = n.identifier.as_deref().and_then(|i| i.strip_prefix("card:")).and_then(|i| i.split_once(":sceneID:"))
        && let Some(bounds) = n.bounds
    {
        let (live, controls) = (!n.children.is_empty(), has_controls(n));
        cards.push(Card { bundle: bundle.to_owned(), label: n.label.clone(), bounds, live, controls });
    }
    // The menu bar is in the status bar, which a window at the top of the screen has in its card.
    for c in &n.children {
        collect(c, cards, menu);
    }
}

fn has_controls(n: &A11yNode) -> bool {
    n.identifier.as_deref().is_some_and(|i| i.starts_with("window-controls:")) || n.children.iter().any(has_controls)
}

/// The focused window's card: the live one of the app the menu bar names, else the only one with
/// the window controls (an app that hides the menu bar).
fn focused<'a>(cards: &'a [Card], menu: Option<&str>) -> Option<&'a Card> {
    let named = menu.and_then(|m| cards.iter().filter(|c| c.label.as_deref() == Some(m)).max_by_key(|c| c.live));
    named.or_else(|| {
        let mut with = cards.iter().filter(|c| c.controls);
        with.next().filter(|_| with.next().is_none())
    })
}

/// Moves each windowed app's windows onto its cards; `screen` is the switcher's own box.
fn place(o: &mut Observation, cards: &[Card], screen: Bounds) {
    let fills = |b: Bounds| b.width >= screen.width - 1 && b.height >= screen.height - 1;
    let mut lost: Vec<(i32, Option<String>)> = Vec::new();
    // Each app's scene is its largest window; a keyboard is the screen's already.
    let mut scenes: Vec<(i32, Bounds)> = Vec::new();
    for w in o.windows.iter().filter(|w| w.kind == WindowKind::Application) {
        let Some(b) = w.bounds else { continue };
        match scenes.iter_mut().find(|s| s.0 == w.pid) {
            Some(s) if s.1.area() < b.area() => s.1 = b,
            Some(_) => {}
            None => scenes.push((w.pid, b)),
        }
    }
    scenes.retain(|s| !fills(s.1));
    o.windows.retain_mut(|w| {
        let Some(scene) = scenes.iter().find(|s| s.0 == w.pid).map(|s| s.1) else { return true };
        let own: Vec<&Card> = cards.iter().filter(|c| Some(c.bundle.as_str()) == w.bundle_id.as_deref()).collect();
        if own.is_empty() || w.kind == WindowKind::Keyboard || w.bounds.is_none_or(fills) {
            return true;
        }
        let fitting = |b: Bounds| -> Vec<Placement> { own.iter().filter_map(|c| Placement::onto(b, c.bounds)).collect() };
        // A window as large as one of the app's cards is that one's; a smaller one (an app's own
        // overlay) is in the space of the app's only scene.
        let mut found = w.bounds.map(fitting).unwrap_or_default();
        if found.is_empty() {
            found = fitting(scene);
        }
        let &[placement] = found.as_slice() else {
            if lost.iter().all(|l| l.0 != w.pid) {
                lost.push((w.pid, w.bundle_id.clone()));
            }
            return false;
        };
        w.bounds = w.bounds.map(|b| placement.place(b));
        each_node(&mut w.root, &mut |n| n.bounds = n.bounds.map(|b| placement.place(b)));
        true
    });
    o.errors.extend(lost.into_iter().map(|(pid, bundle_id)| ProcessError {
        pid,
        bundle_id,
        error: "a window of the app was left out: which of its windows on screen it is can't be told by its size".into(),
    }));
}

/// Drops from the other apps' windows, and from their cards (their window controls), what `front`, the
/// box of the window of `pid`, covers, and the input focus they keep behind it: the keyboard's keys
/// go to the focused window.
fn cover(o: &mut Observation, pid: i32, front: Bounds, cards: &[Card]) {
    let carded = |w: &Window| cards.iter().any(|c| Some(c.bundle.as_str()) == w.bundle_id.as_deref());
    o.windows.retain_mut(|w| {
        if w.class.as_deref() == Some(SWITCHER_CLASS) {
            each_node(&mut w.root, &mut |n| {
                if n.identifier.as_deref().is_some_and(|i| i.starts_with("card:")) && n.bounds != Some(front) {
                    uncovered(n, front);
                }
            });
        }
        if w.pid == pid || w.kind == WindowKind::System || !carded(w) {
            return true;
        }
        each_node(&mut w.root, &mut |n| n.focused = n.focused.map(|_| false));
        if w.kind == WindowKind::Keyboard {
            return true;
        }
        uncovered(&mut w.root, front);
        w.bounds.is_none_or(|b| b.intersection(&front) != b)
    });
}

/// Keeps `n`'s children whose center is outside `front`, and those that hold one.
fn uncovered(n: &mut A11yNode, front: Bounds) {
    n.children.retain_mut(|c| {
        uncovered(c, front);
        let covered = c.bounds.is_some_and(|b| {
            let (x, y) = b.center();
            front.contains(x, y)
        });
        !covered || !c.children.is_empty()
    });
}

#[cfg(test)]
#[path = "ios_windows_tests.rs"]
mod tests;
