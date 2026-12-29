//! Where simee's input may tap an Android node (#4460), as [`crate::ios_act::press_point`] does on
//! iOS: the part of the node that shows, off the software keyboard and off any window drawn over
//! its own, not the center of its full box.
//!
//! The visible part is the node's box cut to its display and its window. What is cut out of it
//! follows AutoMobile's rule: the keyboard's window, and the nodes of any app or dialog window
//! above the node's (a frame lists windows topmost first), so the empty part of a window lets a tap
//! through. The status bar, the navigation bars (the gesture bar lets taps through), other system
//! windows and `overlay` windows (the stock accessibility overlays) don't cover. The center of the visible part is the point when
//! nothing covers it, else the center of the largest piece left. A node with nothing left is
//! [`Blocked::Covered`], naming the window on top. Only windows cover: a view over another inside
//! one window isn't told apart (a dump has no draw order for siblings).
//!
//! A point in the band of a visible status bar or three-button navigation bar is judged as
//! AutoMobile judges an app control drawn under the bars ([`crate::android_bars`], #4464): moved
//! into the part of the node the bars leave, or [`Blocked::UnderBar`] when none is left. It applies
//! to the windows of an app (kind `app`, or an `alert` that isn't a `TYPE_SYSTEM` window: its
//! `origin` isn't `system`; never SystemUI's) on a display whose `insets` the reader gave: the native
//! reader's always on API 30+, the stock path's when its window manager dump came whole and matched
//! the frame (#4568, [`crate::window_insets`]), and a display without them judges nothing.

use crate::Bounds;
use crate::android_bars::{self, Bar, Decision};
use crate::ios_act::intersect;
use crate::wire::{Node, ObserveFrame, Window};

/// Why a node can't be tapped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// The window or node is not in the frame.
    Gone,
    /// No part of the node's box is on its display and in its window (or it has no box).
    OffScreen,
    /// Every part of it that is on the screen has a window over it.
    Covered(Cover),
    /// The point the tap would send is under a bar that takes the touch, and no part of the node
    /// is clear of the bars (#4464).
    UnderBar { bar: Bar, at: (i32, i32) },
}

/// The window drawn over a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cover {
    pub window: i64,
    /// The window's kind (`keyboard`, `alert`, `app`, `system`, `status_bar`).
    pub kind: String,
    pub app: Option<String>,
    pub title: Option<String>,
    pub bounds: Bounds,
}

impl Cover {
    /// The window as an error names it: `the alert window 11 `Title` (package), at (x, y) WxH`.
    pub fn describe(&self) -> String {
        let what = match (&self.title, &self.app) {
            (Some(t), Some(a)) => format!(" `{t}` ({a})"),
            (Some(t), None) => format!(" `{t}`"),
            (None, Some(a)) => format!(" ({a})"),
            (None, None) => String::new(),
        };
        format!(
            "the {} window {}{what}, at ({}, {}) {}x{}",
            self.kind, self.window, self.bounds.x, self.bounds.y, self.bounds.width, self.bounds.height
        )
    }
}

impl Blocked {
    /// Why, in a sentence that names what covers the node.
    pub fn reason(&self) -> String {
        match self {
            Blocked::Gone => "the node isn't in the frame any more: observe again".to_owned(),
            Blocked::OffScreen => "the node has no box on the screen to tap: show_on_screen or scroll to it, then observe again".to_owned(),
            Blocked::Covered(c) => {
                // What is left of the node is covered by this window; others (the keyboard) may cover
                // the rest, so it says what covers, not how much.
                format!(
                    "the node is covered by {}; no part of it is left to tap and nothing was sent (dismiss it, \
                     or scroll the node clear, then observe again)",
                    c.describe()
                )
            }
            Blocked::UnderBar { bar, at } => format!(
                "the node is under the {}, which takes a tap at ({}, {}): the app draws it under the system bars; nothing was sent (scroll it clear, \
                 or apply the system bar insets in the app, then observe again)",
                bar.as_str(),
                at.0,
                at.1
            ),
        }
    }
}

/// Where to tap the node `key` of window `window` in `frame`: the center of its visible part when
/// that is clear, else the center of the largest clear piece.
pub fn press_point(frame: &ObserveFrame, window: i64, key: &str) -> Result<(i32, i32), Blocked> {
    let place = frame.windows.iter().position(|w| w.id == window).ok_or(Blocked::Gone)?;
    let own = &frame.windows[place];
    let node = own.root.as_ref().and_then(|r| r.walk().into_iter().find(|n| n.key == key)).ok_or(Blocked::Gone)?;
    tap_point(frame, place, own, node)
}

/// [`press_point`] for a node already found in window `own` (the `place`th of `frame`).
pub fn tap_point(frame: &ObserveFrame, place: usize, own: &Window, node: &Node) -> Result<(i32, i32), Blocked> {
    tap_target(frame, place, own, node).map(|(point, _)| point)
}

/// [`tap_point`] with the clear box the point is in: the part of the node that shows (on its
/// display and window) and nothing covers, the piece of it holding the point. A scroll swipes
/// inside it (#4503), so it starts and ends where a finger reaches the node, not under a window
/// over it or outside the screen.
pub fn tap_target(frame: &ObserveFrame, place: usize, own: &Window, node: &Node) -> Result<((i32, i32), Bounds), Blocked> {
    let screen = frame.displays.iter().find(|d| d.id == own.display).map(|d| Bounds { x: 0, y: 0, width: d.width, height: d.height });
    let mut visible = node.bounds.and_then(|b| intersect(b, own.bounds)).ok_or(Blocked::OffScreen)?;
    if let Some(s) = screen {
        visible = intersect(visible, s).ok_or(Blocked::OffScreen)?;
    }
    // What can take the touch over the node, topmost first (a frame lists windows topmost first):
    // the keyboard's window, and the nodes of an app or dialog window, as AutoMobile counts them:
    // the empty part of a window lets the touch through, and so do the system bars (the gesture
    // navigation bar included), the status bar and the `overlay` windows.
    let mut covers: Vec<(&Window, Vec<Bounds>)> = Vec::new();
    for w in frame.windows[..place].iter().filter(|w| w.display == own.display) {
        let rects: Vec<Bounds> = match w.kind.as_str() {
            "keyboard" => vec![w.bounds],
            "app" | "alert" => w
                .root
                .iter()
                .flat_map(|r| r.walk())
                .filter_map(|n| n.bounds)
                .filter_map(|b| intersect(b, w.bounds))
                .filter(|b| intersect(*b, visible).is_some())
                .collect(),
            _ => continue,
        };
        if rects.iter().any(|b| b.width > 0 && b.height > 0) {
            covers.push((w, rects));
        }
    }
    let mut left = vec![visible];
    for (_, rects) in &covers {
        for cut in rects {
            left = left.into_iter().flat_map(|r| subtract(r, *cut)).collect();
        }
    }
    let center = visible.center();
    let clear = |pieces: &[Bounds], at: (i32, i32)| pieces.iter().any(|r| r.contains(at.0, at.1));
    // The first largest piece (pieces come top to bottom, so a tie takes the upper one).
    let largest = |pieces: &[Bounds]| {
        let mut best: Option<Bounds> = None;
        for r in pieces {
            if best.is_none_or(|b| i64::from(r.width) * i64::from(r.height) > i64::from(b.width) * i64::from(b.height)) {
                best = Some(*r);
            }
        }
        best.map(|r| r.center())
    };
    let point = if clear(&left, center) { Some(center) } else { largest(&left) };
    if let Some(point) = point {
        let point = bar_safe(frame, own, visible, point, &left).map_err(|(bar, at)| Blocked::UnderBar { bar, at })?;
        return Ok((point, left.iter().find(|r| r.contains(point.0, point.1)).copied().unwrap_or(visible)));
    }
    // Named for what holds the node's center: the topmost cover with a node there, else the one
    // that covers most of the node.
    let held = |rects: &[Bounds], p: (i32, i32)| rects.iter().any(|b| b.contains(p.0, p.1));
    let area = |rects: &[Bounds]| {
        rects.iter().filter_map(|b| intersect(*b, visible)).map(|b| i64::from(b.width) * i64::from(b.height)).sum::<i64>()
    };
    let (cover, _) = covers
        .iter()
        .find(|(_, rects)| held(rects, center))
        .or_else(|| covers.iter().max_by_key(|(_, rects)| area(rects)))
        .expect("what left nothing is covered by some window");
    Err(Blocked::Covered(Cover {
        window: cover.id,
        kind: cover.kind.clone(),
        app: cover.app.clone(),
        title: cover.title.clone(),
        bounds: cover.bounds,
    }))
}

/// Whether `package` is SystemUI's or one of its siblings (`com.android.systemui.accessibility.accessibilitymenu`,
/// `com.android.systemui.xr`...): AutoMobile's `isSystemUiPackage` is a prefix test (#4571), and the bars
/// sit above an app's windows, not these.
pub(crate) fn is_system_ui(package: &str) -> bool {
    package.starts_with("com.android.systemui")
}

/// `point` judged against the bars of `own`'s display ([`android_bars::resolve`]): the point itself
/// when no bar takes it, else one in the part of `visible` the bars leave, kept off what covers the
/// node (`left` is the clear pieces of `visible`); `Err` names the bar a node wholly under takes.
fn bar_safe(
    frame: &ObserveFrame,
    own: &Window,
    visible: Bounds,
    point: (i32, i32),
    left: &[Bounds],
) -> Result<(i32, i32), (Bar, (i32, i32))> {
    // An application window, a dialog of an app included; a `TYPE_SYSTEM` window (an `alert` whose
    // `origin` is `system`) isn't judged, as AutoMobile skips it.
    let app_window = match own.kind.as_str() {
        "app" => true,
        "alert" => own.origin.as_deref() != Some("system"),
        _ => false,
    } && !own.app.as_deref().is_some_and(is_system_ui);
    let Some(display) = frame.displays.iter().find(|d| d.id == own.display).filter(|_| app_window) else { return Ok(point) };
    let Some(insets) = &display.insets else { return Ok(point) };
    match android_bars::resolve(insets, display.height, visible, point) {
        Decision::Refuse(bar) => Err((bar, point)),
        Decision::Proceed(moved) if moved == point || left.iter().any(|r| r.contains(moved.0, moved.1)) => Ok(moved),
        // The middle of what the bars leave is under a window over the node: the largest clear
        // piece of the part the bars leave instead.
        Decision::Proceed(_) => {
            let bars = insets.system_bars.visible;
            let band = Bounds::from_corners(i32::MIN / 2, bars.top.max(0), i32::MAX / 2, display.height - bars.bottom.max(0));
            let pieces: Vec<Bounds> = left.iter().filter_map(|r| intersect(*r, band)).collect();
            let best = pieces.iter().max_by_key(|r| (i64::from(r.width) * i64::from(r.height), std::cmp::Reverse(r.y)));
            Ok(best.map_or(point, |r| r.center()))
        }
    }
}

/// `r` without `cut`: up to four boxes, top first, then bottom, left, right.
fn subtract(r: Bounds, cut: Bounds) -> Vec<Bounds> {
    let Some(i) = intersect(r, cut) else { return vec![r] };
    let (right, bottom) = (r.x + r.width, r.y + r.height);
    let (ir, ib) = (i.x + i.width, i.y + i.height);
    [
        Bounds::from_corners(r.x, r.y, right, i.y),
        Bounds::from_corners(r.x, ib, right, bottom),
        Bounds::from_corners(r.x, i.y, i.x, ib),
        Bounds::from_corners(ir, i.y, right, ib),
    ]
    .into_iter()
    .filter(|b| b.width > 0 && b.height > 0)
    .collect()
}

#[cfg(test)]
#[path = "android_press_tests.rs"]
mod tests;
