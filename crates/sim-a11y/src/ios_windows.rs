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
//!   be told is left out, with an error saying so: its boxes would name the wrong pixels. Windows of
//!   one app with one size are told apart by what shows on their cards: the helper asks which window
//!   context is drawn at points of them (#4745);
//! - drops the app windows that aren't drawn, which an app with several still answers with;
//! - says which app is focused: the one the menu bar names, else the only one whose card has the
//!   window controls. The cards' own order says nothing (the helper gives them by position);
//! - drops what the focused window covers from the windows behind it, by the center of each
//!   node, so a press on a node the read gives never lands on the window over it. What one background
//!   window covers of another isn't known, and stays.
//!
//! SpringBoard gives its own windows in the portrait screen's space however the interface is turned
//! (checked on iPadOS 27.2 at each turn: the home screen, the Dock, the status bar, a permission prompt), while an app's
//! are in the turned interface's: [`upright`] turns SpringBoard's first, on every device.
//!
//! An app as large as the screen (every iPhone app) is already in screen space and stays as read. An
//! app Stage Manager keeps in its strip isn't running, so it has no window here; its card is a labeled
//! element of SpringBoard's window. Home parks the windows at the screen's edges, and their apps still
//! answer for some seconds: those windows, and why one couldn't be read, are dropped, so the home
//! screen is in front (#5929). Their cards too stay in SpringBoard's window.

use serde_json::{Value, json};

use super::ios_ax::{CardHit, Observation, ProcessError, SPRINGBOARD, Window, WindowKind, each_node, turn_bounds};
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
    /// Its identifier, which names the app and the scene.
    id: String,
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
/// `o` is as the helper gave it, not arranged before. `shown` is the size of the screen in use where
/// the device has two (an iPhone Duo's inner one, #5917): the dark one's switcher doesn't count.
pub(crate) fn arrange(o: &mut Observation, rotation: u8, shown: Option<(i32, i32)>) -> Ranks {
    for w in o.windows.iter_mut().filter(|w| w.bundle_id.as_deref() == Some(SPRINGBOARD)) {
        upright(w, rotation);
    }
    drop_undrawn(o);
    let mut cards = Vec::new();
    let mut menu = None;
    let mut screen = None;
    let near = |a: i32, b: i32| (a - b).abs() <= 1;
    let in_use = |w: &&Window| shown.is_none_or(|(sw, sh)| w.bounds.is_some_and(|b| near(b.width, sw) && near(b.height, sh)));
    for w in o.windows.iter().filter(|w| w.bundle_id.as_deref() == Some(SPRINGBOARD)).filter(in_use) {
        let known = cards.len();
        collect(&w.root, &mut cards, &mut menu);
        if cards.len() > known {
            screen = w.bounds;
        }
    }
    let Some(screen) = screen else { return Ranks::default() };
    drop_parked(o, &cards, screen);
    let front = focused(&cards, menu.as_deref());
    let on = place(o, &cards, screen, front);
    let Some(front) = front else { return Ranks::default() };
    let mut ranks: Vec<(i32, Rank)> = Vec::new();
    for w in o.windows.iter().filter(|w| w.kind == WindowKind::Application) {
        if ranks.iter().any(|r| r.0 == w.pid) {
            continue;
        }
        let of_app = |c: &&Card| Some(c.bundle.as_str()) == w.bundle_id.as_deref();
        let rank = match cards.iter().filter(of_app).any(|c| c.live) {
            _ if w.bundle_id.as_deref() == Some(cards[front].bundle.as_str()) => Rank::Focused,
            true => Rank::Live,
            false => Rank::Background,
        };
        ranks.push((w.pid, rank));
    }
    let ranks = Ranks(ranks);
    if let Some(pid) = ranks.focused() {
        cover(o, pid, front, &cards, &on);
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
    if let Some(id) = n.identifier.as_deref()
        && let Some((bundle, _)) = id.strip_prefix("card:").and_then(|i| i.split_once(":sceneID:"))
        && let Some(bounds) = n.bounds
    {
        let (live, controls) = (!n.children.is_empty(), has_controls(n));
        cards.push(Card { id: id.to_owned(), bundle: bundle.to_owned(), label: n.label.clone(), bounds, live, controls });
    }
    // The menu bar is in the status bar, which a window at the top of the screen has in its card.
    for c in &n.children {
        collect(c, cards, menu);
    }
}

fn has_controls(n: &A11yNode) -> bool {
    n.identifier.as_deref().is_some_and(|i| i.starts_with("window-controls:")) || n.children.iter().any(has_controls)
}

/// The focused window's card, an index into `cards`: the live one of the app the menu bar names, else
/// the only one with the window controls (an app that hides the menu bar).
fn focused(cards: &[Card], menu: Option<&str>) -> Option<usize> {
    let all = || cards.iter().enumerate();
    let named = menu.and_then(|m| all().filter(|(_, c)| c.label.as_deref() == Some(m)).max_by_key(|(_, c)| (c.live, c.controls)));
    let found = named.or_else(|| {
        let mut with = all().filter(|(_, c)| c.controls);
        with.next().filter(|_| with.next().is_none())
    });
    found.map(|(i, _)| i)
}

/// Whether `w` is one of an app's own windows (not its keyboard, an alert or SpringBoard's).
fn of_app(w: &Window) -> bool {
    w.kind == WindowKind::Application
}

/// The context the render server draws `w` with; `None` when it isn't drawn (or the helper didn't say).
fn context(w: &Window) -> Option<u64> {
    w.root.native.get("window_context").and_then(Value::as_u64)
}

/// Drops the app windows that aren't drawn: an app with several windows still answers with those off
/// the screen (closed to the switcher, or behind a full screen one), which have no context while the
/// others do.
fn drop_undrawn(o: &mut Observation) {
    let drawn: Vec<i32> = o.windows.iter().filter(|w| of_app(w) && context(w).is_some()).map(|w| w.pid).collect();
    o.windows.retain(|w| !of_app(w) || context(w).is_some() || !drawn.contains(&w.pid));
}

/// Drops the windows of the apps whose every card is parked at an edge of `screen`: most of it is off
/// the screen and it hosts nothing live. It is drawn smaller than the window and not to its shape, so
/// nothing of the app could be placed; and an app that is parked isn't one whose failed read hides
/// what is in front.
fn drop_parked(o: &mut Observation, cards: &[Card], screen: Bounds) {
    let parked = |bundle: Option<&str>| {
        let off = |b: Bounds| {
            let (x, y) = b.center();
            !screen.contains(x, y)
        };
        let mut own = cards.iter().filter(|c| Some(c.bundle.as_str()) == bundle).peekable();
        own.peek().is_some() && own.all(|c| !c.live && !c.controls && off(c.bounds))
    };
    o.windows.retain(|w| !of_app(w) || !parked(w.bundle_id.as_deref()));
    o.errors.retain(|e| !parked(e.bundle_id.as_deref()));
}

/// The card each window context is drawn in, an index into `cards`, by what showed at points of them:
/// a point in one card is that one's, and one the focused window's card (`front`) shares is the focused
/// window's, which is over the others.
fn owners(hits: &[CardHit], cards: &[Card], front: Option<usize>) -> Vec<(u64, usize)> {
    let mut out: Vec<(u64, usize)> = Vec::new();
    for shared in [false, true] {
        for hit in hits.iter().filter(|h| (h.cards.len() > 1) == shared) {
            let named = |i: &usize| hit.cards.contains(&cards[*i].id);
            let card = if shared { front.filter(named) } else { (0..cards.len()).find(named) };
            if let Some(card) = card.filter(|_| out.iter().all(|o| o.0 != hit.context)) {
                out.push((hit.context, card));
            }
        }
    }
    out
}

/// Whether nothing in `n` says anything: an app's empty overlay.
fn silent(n: &A11yNode) -> bool {
    n.label.is_none() && n.value.is_none() && n.identifier.is_none() && n.children.iter().all(silent)
}

/// Moves each windowed app's windows onto its cards; `screen` is the switcher's own box, `front` the
/// focused window's card. Answers the card each of `o`'s windows is on, where one is known.
fn place(o: &mut Observation, cards: &[Card], screen: Bounds, front: Option<usize>) -> Vec<Option<usize>> {
    let fills = |b: Bounds| b.width >= screen.width - 1 && b.height >= screen.height - 1;
    let own =
        |w: &Window| -> Vec<usize> { (0..cards.len()).filter(|&i| Some(cards[i].bundle.as_str()) == w.bundle_id.as_deref()).collect() };
    let fitting = |own: &[usize], b: Bounds| -> Vec<usize> {
        own.iter().copied().filter(|&i| Placement::onto(b, cards[i].bounds).is_some()).collect()
    };
    let owners = owners(&o.card_hits, cards, front);
    // The windows as large as one of their app's cards, by class: that card's, the one their context
    // was seen in where several are as large.
    let mut on: Vec<Option<usize>> = Vec::new();
    let mut unsure: Vec<(usize, Vec<usize>)> = Vec::new();
    for (i, w) in o.windows.iter().enumerate() {
        let fit = w.bounds.filter(|_| of_app(w)).map(|b| fitting(&own(w), b)).unwrap_or_default();
        let seen = context(w).and_then(|c| owners.iter().find(|o| o.0 == c)).map(|o| o.1).filter(|c| fit.contains(c));
        on.push(seen.or_else(|| fit.first().copied().filter(|_| fit.len() == 1)));
        if on[i].is_none() && !fit.is_empty() {
            unsure.push((i, fit));
        }
    }
    // The last window of a class without a card has the last card none of that class is on.
    for (i, fit) in &unsure {
        let like = |j: usize| (o.windows[j].pid, &o.windows[j].class) == (o.windows[*i].pid, &o.windows[*i].class);
        let mut left = fit.iter().copied().filter(|&c| !(0..on.len()).any(|j| like(j) && on[j] == Some(c)));
        let card = left.next().filter(|_| left.next().is_none());
        if card.is_some() && unsure.iter().filter(|(j, _)| like(*j)).count() == 1 {
            on[*i] = card;
        }
    }
    // Each app's scene is its largest window: an overlay smaller than every card is in its space.
    let mut scenes: Vec<(i32, Bounds)> = Vec::new();
    for w in o.windows.iter().filter(|w| of_app(w)) {
        let Some(b) = w.bounds else { continue };
        match scenes.iter_mut().find(|s| s.0 == w.pid) {
            Some(s) if s.1.area() < b.area() => s.1 = b,
            Some(_) => {}
            None => scenes.push((w.pid, b)),
        }
    }
    let mut lost: Vec<(i32, Option<String>)> = Vec::new();
    let mut kept = Vec::new();
    let mut at = 0..on.len();
    o.windows.retain_mut(|w| {
        let card = at.next().and_then(|i| on[i]);
        let own = own(w);
        let placement = match (w.bounds, scenes.iter().find(|s| s.0 == w.pid)) {
            (Some(b), Some(&(_, scene))) if of_app(w) && !own.is_empty() && !fills(b) => match card {
                Some(card) => Placement::onto(b, cards[card].bounds).map(|p| (p, Some(card))),
                None if fitting(&own, b).is_empty() && fills(scene) => return keep(&mut kept, None),
                None => match fitting(&own, b).is_empty().then(|| fitting(&own, scene)).as_deref() {
                    Some(&[card]) => Placement::onto(scene, cards[card].bounds).map(|p| (p, Some(card))),
                    _ => None,
                },
            },
            _ => return keep(&mut kept, card),
        };
        let Some((placement, card)) = placement else {
            if !silent(&w.root) && lost.iter().all(|l| l.0 != w.pid) {
                lost.push((w.pid, w.bundle_id.clone()));
            }
            return false;
        };
        w.bounds = w.bounds.map(|b| placement.place(b));
        each_node(&mut w.root, &mut |n| n.bounds = n.bounds.map(|b| placement.place(b)));
        keep(&mut kept, card)
    });
    o.errors.extend(
        lost.into_iter().map(|(pid, bundle_id)| ProcessError {
            pid,
            bundle_id,
            error:
                "a window of the app was left out: which of its windows on screen it is can't be told by its size or by what shows there"
                    .into(),
        }),
    );
    kept
}

fn keep(kept: &mut Vec<Option<usize>>, card: Option<usize>) -> bool {
    kept.push(card);
    true
}

/// Drops from the windows behind the focused one, and from their cards (their window controls), what
/// it covers, and the input focus they keep behind it: the keyboard's keys go to the focused window.
/// `front` is its card and `pid` its app, whose other windows are behind it too; `on` is [`place`]'s
/// answer. The app's windows come out with the focused one's first.
fn cover(o: &mut Observation, pid: i32, front: usize, cards: &[Card], on: &[Option<usize>]) {
    let front = &cards[front];
    let carded = |w: &Window| cards.iter().any(|c| Some(c.bundle.as_str()) == w.bundle_id.as_deref());
    let elsewhere = |i: usize| on.get(i).copied().flatten().is_some_and(|c| cards[c].id != front.id);
    let mut behind: Vec<bool> = Vec::new();
    let mut at = 0..o.windows.len();
    o.windows.retain_mut(|w| {
        let other = at.next().is_some_and(elsewhere);
        if w.class.as_deref() == Some(SWITCHER_CLASS) {
            each_node(&mut w.root, &mut |n| {
                if n.identifier.as_deref().is_some_and(|i| i.starts_with("card:") && i != front.id) {
                    uncovered(n, front.bounds);
                }
            });
        }
        let back = if w.pid == pid { other } else { w.kind != WindowKind::System && carded(w) };
        if back {
            each_node(&mut w.root, &mut |n| n.focused = n.focused.map(|_| false));
            if w.kind != WindowKind::Keyboard {
                uncovered(&mut w.root, front.bounds);
                if w.bounds.is_some_and(|b| b.intersection(&front.bounds) == b) {
                    return false;
                }
            }
        }
        behind.push(back);
        true
    });
    let slots: Vec<usize> = (0..o.windows.len()).filter(|&i| o.windows[i].pid == pid).collect();
    let mut order = slots.clone();
    order.sort_by_key(|&i| behind[i]);
    let moved: Vec<Window> = order.iter().map(|&i| o.windows[i].clone()).collect();
    for (slot, w) in slots.into_iter().zip(moved) {
        o.windows[slot] = w;
    }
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
