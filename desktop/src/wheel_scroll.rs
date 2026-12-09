//! The wheel and the trackpad over a phone's or a tablet's screen scroll what is under the
//! pointer (#1243), through the API's `scroll`: an iPad scrolls as a trackpad does, an iPhone and
//! an Android device with drags that rest before they lift. A gesture's deltas add up while it
//! runs and go out as one `scroll` when it ends (a trackpad's lift, or a mouse wheel resting
//! [`IDLE`]); the coasting after a trackpad's lift is left out, so the content stops where the
//! fingers did. A gesture that ends while the last one still plays waits behind it, on the
//! bezel's line ([`crate::bezel::Bezel::send_call`]), which reports a failure on the status line.

use std::time::{Duration, Instant};

use rune::{GesturePhase, WheelEvent};
use serde_json::json;
use sim_core::gesture::Phase;
use sim_core::pointing::takes_two_fingers;

use crate::State;

/// How long a wheel rests before its scroll goes out (serve-sim releases after 100 ms).
pub const IDLE: Duration = Duration::from_millis(120);

/// A scroll being added up: where it started and by how much, in device pixels (dy > 0 scrolls
/// down, as the API takes it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pending {
    pub at: (f32, f32),
    pub dx: f32,
    pub dy: f32,
    last: Instant,
    ended: bool,
}

/// The window's scroll in progress.
#[derive(Debug, Default)]
pub struct Wheel {
    pending: Option<Pending>,
}

impl Wheel {
    /// Adds a delta of `(dx, dy)` device pixels made at `at`; `ended` when the gesture lifted.
    pub fn add(&mut self, at: (f32, f32), dx: f32, dy: f32, ended: bool, now: Instant) {
        let p = self.pending.get_or_insert(Pending { at, dx: 0.0, dy: 0.0, last: now, ended: false });
        p.dx += dx;
        p.dy += dy;
        p.last = now;
        p.ended |= ended;
    }

    /// The scroll to send now: one whose gesture ended or rested [`IDLE`], once nothing is in
    /// flight (`busy`). A scroll that adds up to under a pixel is dropped.
    pub fn take(&mut self, now: Instant, busy: bool) -> Option<Pending> {
        let p = self.pending?;
        if busy || !(p.ended || now.saturating_duration_since(p.last) >= IDLE) {
            return None;
        }
        self.pending = None;
        (p.dx.abs() >= 1.0 || p.dy.abs() >= 1.0).then_some(p)
    }

    /// Whether a scroll waits.
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    pub fn pending(&self) -> Option<Pending> {
        self.pending
    }
}

/// Whether the wheel scrolls the selected device's screen now: a phone or a tablet showing its
/// own screen, flat, with no stylus, ruler or magnifier taking the pointer.
fn applies(s: &State) -> bool {
    takes_two_fingers(s.selected_info().and_then(sim_core::device::DeviceInfo::kind))
        && s.car_view().is_none()
        && crate::scene::active(s).is_none()
        && !s.stylus.on
        && !crate::overlays::takes_pointer(s)
}

/// A wheel event over the screen (`e.x`, `e.y` in the screen element's points): true when the
/// device takes it. Rune's deltas move content with the fingers, so content dragged up
/// (`e.dy < 0`) scrolls down.
pub fn on_wheel(s: &mut State, e: &WheelEvent, now: Instant) -> bool {
    if !applies(s) {
        return false;
    }
    if e.momentum {
        // Coasting after the lift: taken, so nothing else scrolls, and dropped (no fling).
        return true;
    }
    let (w, h) = s.screen_size();
    let (pw, ph) = (s.screen_points.0.max(1.0), s.screen_points.1.max(1.0));
    let (sx, sy) = (w as f32 / pw, h as f32 / ph);
    let at = ((e.x * sx).clamp(0.0, w.saturating_sub(1) as f32), (e.y * sy).clamp(0.0, h.saturating_sub(1) as f32));
    let ended = e.phase == GesturePhase::Ended;
    s.wheel.add(at, -e.dx * sx, -e.dy * sy, ended, now);
    true
}

/// Sends the scroll that is due ([`Wheel::take`]) to the device on the stage. True while one
/// still waits, so the caller polls again.
pub fn flush(s: &mut State, now: Instant) -> bool {
    if let Some(p) = s.wheel.take(now, s.bezel.busy())
        && let Some((udid, _)) = s.debug_target()
    {
        let params = json!({"device": udid, "x": p.at.0.round(), "y": p.at.1.round(), "dx": p.dx.round(), "dy": p.dy.round()});
        s.bezel.send_call("scroll", params, Phase::Down);
    }
    s.wheel.waiting()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_trackpad_gesture_goes_out_once_when_it_lifts() {
        let (mut w, t) = (Wheel::default(), Instant::now());
        w.add((100.0, 200.0), 0.0, 30.0, false, t);
        w.add((140.0, 260.0), 0.0, 50.0, false, t + ms(16));
        assert_eq!(w.take(t + ms(20), false), None, "still moving");
        w.add((150.0, 270.0), 0.0, 0.0, true, t + ms(32));
        let p = w.take(t + ms(33), false).expect("lifted");
        assert_eq!((p.at, p.dx, p.dy), ((100.0, 200.0), 0.0, 80.0), "from where it started, the whole delta");
        assert!(!w.waiting());
    }

    #[test]
    fn a_mouse_wheel_goes_out_after_it_rests() {
        let (mut w, t) = (Wheel::default(), Instant::now());
        w.add((10.0, 10.0), 0.0, -40.0, false, t);
        assert_eq!(w.take(t + IDLE - ms(1), false), None);
        assert_eq!(w.take(t + IDLE, false).map(|p| p.dy), Some(-40.0));
    }

    #[test]
    fn a_scroll_waits_behind_the_one_playing_and_a_nothing_is_dropped() {
        let (mut w, t) = (Wheel::default(), Instant::now());
        w.add((10.0, 10.0), 0.0, 40.0, true, t);
        assert_eq!(w.take(t, true), None, "the line is busy");
        assert!(w.waiting());
        assert!(w.take(t, false).is_some());
        w.add((10.0, 10.0), 0.3, -0.4, true, t);
        assert_eq!(w.take(t, false), None, "under a pixel");
        assert!(!w.waiting(), "and gone");
    }

    /// The window's own wheel over an Android phone's screen adds up a scroll at the point under
    /// it, in device pixels, scrolling down for content dragged up.
    #[test]
    fn the_wheel_over_a_phone_screen_becomes_its_scroll() {
        let mut s = crate::init();
        crate::bodies::android_scene(&mut s);
        let mut rt = rune::Runtime::new(s, crate::view::view, (1340.0, 900.0), rune::Env::new(true, 2.0));
        rt.frame(0.0);
        let (x, y) = rt.find("device-screen").expect("the screen is drawn");
        rt.wheel_xy(x, y, 0.0, -60.0);
        rt.frame(1.0 / 60.0);
        let p = rt.state.wheel.pending().expect("the screen took the wheel");
        let (w, h) = rt.state.screen_size();
        let per_point = h as f32 / rt.state.screen_points.1;
        assert!((p.at.0 - w as f32 / 2.0).abs() < 2.0 && (p.at.1 - h as f32 / 2.0).abs() < 2.0, "{p:?}");
        assert!((p.dy - 60.0 * per_point).abs() < 0.01 && p.dx == 0.0, "{p:?}");
    }
}
