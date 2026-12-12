//! The highlight shapes over a device's view, as data (#3494, #2525). The `highlight` method keeps
//! a device's shapes in the store ([`sim_core::highlight_store`]); [`Highlights`] reads them per
//! poll, drops the ones past their time and maps each shape's device-pixel box into the stage's
//! rectangle (scale, offset and the panel's rotation) as [`Op`]s the view draws, with the time the
//! view next has to look ([`Frame::next_wake_ms`]) so it redraws only when a shape appears or ends.

#![cfg_attr(not(test), allow(dead_code))] // the view draws the ops in a follow-up (#3494)

use sim_core::highlight::{Bounds, Shape};
use sim_core::highlight_store::{Store, Watcher};
use sim_core::rotation::Rotation;

/// A rectangle in the stage's points: left, top, width, height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Where the device's frame shows: the stage's rectangle, the panel's size in device pixels and
/// how far the stage turns it clockwise. The rectangle is the turned picture's (a landscape
/// stage for a portrait panel turned a quarter).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stage {
    pub rect: Rect,
    pub panel: (u32, u32),
    pub rotation: Rotation,
}

/// What an [`Op`] draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Rect,
    Circle,
    HandDrawnCircle,
    Label,
}

/// One thing to draw over the stage.
#[derive(Clone, Debug, PartialEq)]
pub struct Op {
    pub kind: Kind,
    pub rect: Rect,
    /// Red, green, blue, alpha.
    pub color: [u8; 4],
    /// In stage points; none for a label.
    pub stroke_width: Option<f32>,
    pub label: Option<String>,
}

/// What to draw at one time and when to look again.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub ops: Vec<Op>,
    /// The time (ms since the Unix epoch) the shapes end; none when nothing shows.
    pub next_wake_ms: Option<u64>,
}

/// A device's highlight shapes, read from its store.
pub struct Highlights {
    watcher: Watcher,
}

impl Highlights {
    pub fn new(store: Store, device: &str) -> Highlights {
        Highlights { watcher: Watcher::new(store, device) }
    }

    /// The device's shapes in simee's state directory; none when there is no such directory.
    pub fn for_device(device: &str) -> Option<Highlights> {
        crate::state_dir::get().map(|dir| Highlights::new(Store::at(dir.join("highlight")), device))
    }

    /// What shows over `stage` at `now_ms`. A missing or corrupt file shows nothing.
    pub fn frame(&mut self, now_ms: u64, stage: &Stage) -> Frame {
        let ops: Vec<Op> = self.watcher.shapes(now_ms).iter().map(|s| op(s, stage)).collect();
        let next_wake_ms = if ops.is_empty() { None } else { self.watcher.expires_in_ms(now_ms).map(|left| now_ms + left) };
        Frame { ops, next_wake_ms }
    }
}

fn op(shape: &Shape, stage: &Stage) -> Op {
    let scale = scale(stage);
    let (kind, label) = match shape {
        Shape::Rect { .. } => (Kind::Rect, None),
        Shape::Circle { .. } => (Kind::Circle, None),
        Shape::HandDrawnCircle { .. } => (Kind::HandDrawnCircle, None),
        Shape::Label { text, .. } => (Kind::Label, Some(text.clone())),
    };
    Op {
        kind,
        rect: map(shape.bounds(), stage),
        color: shape.color().0,
        stroke_width: shape.stroke_width().map(|w| w * scale),
        label,
    }
}

/// Stage points per device pixel.
fn scale(stage: &Stage) -> f32 {
    let (w, _) = stage.rotation.turned(stage.panel);
    stage.rect.w / w.max(1) as f32
}

/// The box in the stage: scaled to the panel's pixels (a box measured on another frame size
/// carries its own), turned with the panel, then placed.
fn map(bounds: &Bounds, stage: &Stage) -> Rect {
    let (pw, ph) = (stage.panel.0 as f32, stage.panel.1 as f32);
    let [x, y, w, h] = bounds.on_frame(stage.panel.0, stage.panel.1);
    // Opposite corners on the panel, turned clockwise as the picture is.
    let turn = |(x, y): (f32, f32)| match stage.rotation {
        Rotation::Deg0 => (x, y),
        Rotation::Deg90 => (ph - y, x),
        Rotation::Deg180 => (pw - x, ph - y),
        Rotation::Deg270 => (y, pw - x),
    };
    let (ax, ay) = turn((x, y));
    let (bx, by) = turn((x + w, y + h));
    let s = scale(stage);
    Rect { x: stage.rect.x + ax.min(bx) * s, y: stage.rect.y + ay.min(by) * s, w: (ax - bx).abs() * s, h: (ay - by).abs() * s }
}

#[cfg(test)]
mod tests;
