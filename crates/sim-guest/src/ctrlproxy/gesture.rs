//! Simee's gestures as CtrlProxy requests (#3486): the request that performs a tap, a swipe, a
//! two-finger swipe, a drag and drop, a pinch, or a drag path. A phone has no emu, so CtrlProxy is
//! its native input path. Every request goes through [`Request::new`], so `spec.rs` checks the
//! type and its required fields; the optional fields (`duration`, `holdTime`, `offset`, `doubleTap`,
//! `rotationDegrees`) follow the shapes in `testdata/ctrlproxy/payloads.json`.
//!
//! CtrlProxy has no request for three to five fingers ([`multi_touch_unavailable`]). The caller
//! supplies the gesture id of a drag path, so this module stays free of clocks and randomness.

use std::fmt;

use serde_json::json;

use super::{ProtocolError, Request};
use sim_core::geometry::Point;
use sim_core::multitouch::{DragAndDrop, DragAndDropRequest, Pinch};

/// A gesture CtrlProxy can't perform.
#[derive(Debug, PartialEq, Eq)]
pub enum GestureError {
    /// No CtrlProxy request does it; use the platform's other input path.
    NotAvailable(String),
    /// A drag path needs a start and an end.
    TooFewPoints(usize),
    Protocol(ProtocolError),
}

impl fmt::Display for GestureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GestureError::NotAvailable(what) => write!(f, "{what} is not available through CtrlProxy"),
            GestureError::TooFewPoints(n) => write!(f, "a drag path needs at least 2 points, got {n}"),
            GestureError::Protocol(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for GestureError {}

impl From<ProtocolError> for GestureError {
    fn from(e: ProtocolError) -> Self {
        GestureError::Protocol(e)
    }
}

/// `request_tap_coordinates`; a double tap sets `doubleTap`.
pub fn tap(at: Point, double: bool) -> Result<Request, GestureError> {
    let mut fields = json!({ "x": at.x, "y": at.y });
    if double {
        fields["doubleTap"] = json!(true);
    }
    Ok(Request::new("request_tap_coordinates", fields)?)
}

/// `request_swipe` from `from` to `to` in `duration_ms`.
pub fn swipe(from: Point, to: Point, duration_ms: u64) -> Result<Request, GestureError> {
    Ok(Request::new("request_swipe", json!({ "x1": from.x, "y1": from.y, "x2": to.x, "y2": to.y, "duration": duration_ms }))?)
}

/// `request_two_finger_swipe`: two fingers `offset` pixels apart travel from `from` to `to`.
pub fn two_finger_swipe(from: Point, to: Point, duration_ms: u64, offset: f64) -> Result<Request, GestureError> {
    let fields = json!({ "x1": from.x, "y1": from.y, "x2": to.x, "y2": to.y, "duration": duration_ms, "offset": offset });
    Ok(Request::new("request_two_finger_swipe", fields)?)
}

/// `request_drag`: a press of `hold_ms`, then a drag of `duration_ms`.
pub fn drag(from: Point, to: Point, hold_ms: u64, duration_ms: u64) -> Result<Request, GestureError> {
    let fields = json!({ "x1": from.x, "y1": from.y, "x2": to.x, "y2": to.y, "holdTime": hold_ms, "duration": duration_ms });
    Ok(Request::new("request_drag", fields)?)
}

/// A planned drag and drop (`plan`, from `req` through `plan_drag_and_drop`) as `request_drag`. The
/// pause on the target (`release_hold_ms`) has no field: CtrlProxy releases on arrival.
pub fn drag_and_drop(req: &DragAndDropRequest, plan: &DragAndDrop) -> Result<Request, GestureError> {
    drag(req.from, req.to, plan.hold_ms, plan.duration_ms)
}

/// `request_pinch` from the planned pinch's center, distances, turn and duration.
pub fn pinch(p: &Pinch) -> Result<Request, GestureError> {
    let fields = json!({
        "centerX": p.center.x,
        "centerY": p.center.y,
        "distanceStart": p.distance_start,
        "distanceEnd": p.distance_end,
        "rotationDegrees": p.rotation_degrees,
        "duration": p.duration.as_millis() as u64,
    });
    Ok(Request::new("request_pinch", fields)?)
}

/// A drag path as one `request_gesture_start` at the first point, a `request_gesture_move` at each
/// middle point and a `request_gesture_end` at the last, all with `gesture_id`: N points make
/// 1 start, N-2 moves and 1 end.
pub fn drag_path(gesture_id: &str, points: &[Point]) -> Result<Vec<Request>, GestureError> {
    let [first, middle @ .., last] = points else {
        return Err(GestureError::TooFewPoints(points.len()));
    };
    let at = |kind: &str, p: &Point| Request::new(kind, json!({ "gestureId": gesture_id, "x": p.x, "y": p.y }));
    let mut out = vec![at("request_gesture_start", first)?];
    for p in middle {
        out.push(at("request_gesture_move", p)?);
    }
    out.push(at("request_gesture_end", last)?);
    Ok(out)
}

/// The answer for a three- to five-finger `multi_touch`: CtrlProxy performs one finger, or the two of a
/// pinch and a two-finger swipe.
pub fn multi_touch_unavailable(fingers: u32) -> GestureError {
    GestureError::NotAvailable(format!("a {fingers}-finger multi_touch"))
}

#[cfg(test)]
mod tests;
