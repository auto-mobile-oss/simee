//! Where simee's input may tap an Android node (#4460), as [`crate::ios_act::press_point`] does on
//! iOS: the part of the node that shows, off the software keyboard and off any window drawn over
//! its own, not the center of its full box.
//!
//! The visible part is the node's box cut to its display and its window. Each window above the
//! node's (a frame lists windows topmost first) is cut out of it: the keyboard, a dialog, another
//! app's window, the status bar. An `overlay` window is skipped: the stock accessibility overlays
//! cover the screen without drawing on it. The center of the visible part is the point when
//! nothing covers it, else the center of the largest piece left. A node with nothing left is
//! [`Blocked::Covered`], naming the window on top. Only windows cover: a view over another inside
//! one window isn't told apart (a dump has no draw order for siblings).

use crate::Bounds;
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

impl Blocked {
    /// Why, in a sentence that names what covers the node.
    pub fn reason(&self) -> String {
        match self {
            Blocked::Gone => "the node isn't in the frame any more: observe again".to_owned(),
            Blocked::OffScreen => "the node has no box on the screen to tap: show_on_screen or scroll to it, then observe again".to_owned(),
            Blocked::Covered(c) => {
                let what = match (&c.title, &c.app) {
                    (Some(t), Some(a)) => format!(" `{t}` ({a})"),
                    (Some(t), None) => format!(" `{t}`"),
                    (None, Some(a)) => format!(" ({a})"),
                    (None, None) => String::new(),
                };
                format!(
                    "the node is covered: the {} window {}{what} is drawn over all of it, at ({}, {}) {}x{}; nothing was sent (dismiss it, \
                     or scroll the node clear, then observe again)",
                    c.kind, c.window, c.bounds.x, c.bounds.y, c.bounds.width, c.bounds.height
                )
            }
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
    let screen = frame.displays.iter().find(|d| d.id == own.display).map(|d| Bounds { x: 0, y: 0, width: d.width, height: d.height });
    let mut visible = node.bounds.and_then(|b| intersect(b, own.bounds)).ok_or(Blocked::OffScreen)?;
    if let Some(s) = screen {
        visible = intersect(visible, s).ok_or(Blocked::OffScreen)?;
    }
    let above: Vec<&Window> = frame.windows[..place]
        .iter()
        .filter(|w| w.display == own.display && w.kind != "overlay" && w.bounds.width > 0 && w.bounds.height > 0)
        .collect();
    let mut left = vec![visible];
    for w in &above {
        left = left.into_iter().flat_map(|r| subtract(r, w.bounds)).collect();
    }
    let center = visible.center();
    if left.iter().any(|r| r.contains(center.0, center.1)) {
        return Ok(center);
    }
    // The first largest piece (pieces come top to bottom, so a tie takes the upper one).
    let mut best: Option<Bounds> = None;
    for r in left {
        if best.is_none_or(|b| i64::from(r.width) * i64::from(r.height) > i64::from(b.width) * i64::from(b.height)) {
            best = Some(r);
        }
    }
    if let Some(r) = best {
        return Ok(r.center());
    }
    let cover = above.iter().find(|w| intersect(visible, w.bounds).is_some()).expect("what left nothing covers some of it");
    Err(Blocked::Covered(Cover {
        window: cover.id,
        kind: cover.kind.clone(),
        app: cover.app.clone(),
        title: cover.title.clone(),
        bounds: cover.bounds,
    }))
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
