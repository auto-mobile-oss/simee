//! Classifies recorded touches into gestures (#2521): `input_record_stop`'s pure half.
//!
//! The input is a stream of per-pointer samples with times in milliseconds (emu's input queue, or
//! `getevent -lt` parsed by the stock path). A touch session runs from the first pointer down to
//! the last pointer up, tracked by pointer id: a repeated down for a pointer already down is a
//! move, and an up for one that isn't down is dropped. Samples with a non-finite coordinate are
//! dropped. One pointer is a `tap`, `long_press`, `swipe` or `drag`; two at once are a `pinch`
//! (their distance changed), a `two_finger_tap` (neither moved), or a `two_finger_drag`; more than
//! two at once are a `multi_touch`.

pub use sim_core::gesture::Phase;

/// One recorded touch sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub t_ms: u64,
    pub pointer: u32,
    pub phase: Phase,
    pub x: f64,
    pub y: f64,
}

/// Thresholds, in device pixels and milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thresholds {
    /// A touch that stays within this distance of where it went down didn't move.
    pub slop_px: f64,
    /// A stationary touch held at least this long is a long press.
    pub long_press_ms: u64,
    /// A moving touch whose speed over the last `release_window_ms` before it lifts is at least
    /// this (px per second) is a swipe, else a drag.
    pub swipe_velocity_px_s: f64,
    /// The window before the first pointer's last sample that the release speed is measured over.
    pub release_window_ms: u64,
    /// Two pointers whose distance changed by more than this fraction pinch.
    pub pinch_ratio: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds { slop_px: 16.0, long_press_ms: 500, swipe_velocity_px_s: 600.0, release_window_ms: 80, pinch_ratio: 0.15 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tap,
    LongPress,
    Swipe,
    Drag,
    Pinch,
    TwoFingerTap,
    TwoFingerDrag,
    MultiTouch,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Tap => "tap",
            Kind::LongPress => "long_press",
            Kind::Swipe => "swipe",
            Kind::Drag => "drag",
            Kind::Pinch => "pinch",
            Kind::TwoFingerTap => "two_finger_tap",
            Kind::TwoFingerDrag => "two_finger_drag",
            Kind::MultiTouch => "multi_touch",
        }
    }
}

/// One classified gesture.
#[derive(Clone, Debug, PartialEq)]
pub struct Gesture {
    pub kind: Kind,
    pub start_ms: u64,
    pub end_ms: u64,
    /// The most pointers down at once.
    pub pointers: usize,
    /// Where the first pointer went down and came up.
    pub from: (f64, f64),
    pub to: (f64, f64),
    /// Straight-line distance of the first pointer's travel; for a pinch, the change in the
    /// distance between the two pointers (negative when they close).
    pub distance_px: f64,
}

impl Gesture {
    pub fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// Samples of one pointer in a session, in time order.
struct Track {
    pointer: u32,
    pts: Vec<(u64, f64, f64)>,
}

/// Classifies `samples` (any order; sorted by time here, stably). A session left open at the end
/// of the stream (no up) ends at its last sample.
pub fn classify(samples: &[Sample], th: &Thresholds) -> Vec<Gesture> {
    let mut sorted: Vec<Sample> = samples.iter().copied().filter(|s| s.x.is_finite() && s.y.is_finite()).collect();
    sorted.sort_by_key(|s| s.t_ms);
    let mut out = Vec::new();
    let mut tracks: Vec<Track> = Vec::new();
    let mut down: Vec<u32> = Vec::new();
    let mut peak = 0usize;
    for s in sorted {
        let is_down = down.contains(&s.pointer);
        match s.phase {
            Phase::Down | Phase::Move if !is_down && s.phase == Phase::Move => continue,
            Phase::Up if !is_down => continue,
            Phase::Down if !is_down => {
                down.push(s.pointer);
                peak = peak.max(down.len());
            }
            _ => {}
        }
        match tracks.iter_mut().find(|t| t.pointer == s.pointer) {
            Some(t) => t.pts.push((s.t_ms, s.x, s.y)),
            None => tracks.push(Track { pointer: s.pointer, pts: vec![(s.t_ms, s.x, s.y)] }),
        }
        if s.phase == Phase::Up {
            down.retain(|p| *p != s.pointer);
            if down.is_empty() {
                out.push(classify_session(&tracks, peak, th));
                tracks.clear();
                peak = 0;
            }
        }
    }
    if !tracks.is_empty() {
        out.push(classify_session(&tracks, peak, th));
    }
    out
}

/// The first pointer's speed (px per second) over the last `window_ms` of its track.
fn release_speed(pts: &[(u64, f64, f64)], window_ms: u64) -> f64 {
    let (Some(last), Some(first)) = (pts.last(), pts.first()) else { return 0.0 };
    let from = pts.iter().rev().find(|p| p.0 + window_ms <= last.0).unwrap_or(first);
    let travel = dist((from.1, from.2), (last.1, last.2));
    match last.0 - from.0 {
        0 if travel > 0.0 => f64::INFINITY,
        0 => 0.0,
        dt => travel * 1000.0 / dt as f64,
    }
}

fn classify_session(tracks: &[Track], peak: usize, th: &Thresholds) -> Gesture {
    let first = &tracks[0];
    let start_ms = tracks.iter().filter_map(|t| t.pts.first()).map(|p| p.0).min().unwrap_or(0);
    let end_ms = tracks.iter().filter_map(|t| t.pts.last()).map(|p| p.0).max().unwrap_or(start_ms);
    let a = first.pts.first().map_or((0.0, 0.0), |p| (p.1, p.2));
    let b = first.pts.last().map_or(a, |p| (p.1, p.2));
    let travel = dist(a, b);
    // The farthest the first pointer got from its start also counts: a there-and-back is a drag.
    let reach = |t: &Track| {
        let o = t.pts.first().map_or((0.0, 0.0), |p| (p.1, p.2));
        t.pts.iter().map(|p| dist(o, (p.1, p.2))).fold(0.0, f64::max)
    };
    let dur = end_ms - start_ms;
    let mut g = Gesture { kind: Kind::Tap, start_ms, end_ms, pointers: peak, from: a, to: b, distance_px: travel };
    if peak > 2 {
        g.kind = Kind::MultiTouch;
    } else if peak == 2 && tracks.len() >= 2 {
        let p = &tracks[1];
        let (a2, b2) = (p.pts.first().map_or((0.0, 0.0), |q| (q.1, q.2)), p.pts.last().map_or((0.0, 0.0), |q| (q.1, q.2)));
        let (d0, d1) = (dist(a, a2), dist(b, b2));
        g.distance_px = d1 - d0;
        g.kind = if d0 > 0.0 && (d1 - d0).abs() / d0 > th.pinch_ratio {
            Kind::Pinch
        } else if reach(first) <= th.slop_px && reach(p) <= th.slop_px {
            Kind::TwoFingerTap
        } else {
            Kind::TwoFingerDrag
        };
    } else if reach(first) <= th.slop_px {
        g.kind = if dur >= th.long_press_ms { Kind::LongPress } else { Kind::Tap };
    } else {
        g.kind = if release_speed(&first.pts, th.release_window_ms) >= th.swipe_velocity_px_s { Kind::Swipe } else { Kind::Drag };
    }
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t_ms: u64, pointer: u32, phase: Phase, x: f64, y: f64) -> Sample {
        Sample { t_ms, pointer, phase, x, y }
    }
    fn kinds(v: &[Sample]) -> Vec<&'static str> {
        classify(v, &Thresholds::default()).iter().map(|g| g.kind.as_str()).collect()
    }

    #[test]
    fn tap_and_long_press() {
        let tap = [s(0, 0, Phase::Down, 100.0, 100.0), s(80, 0, Phase::Up, 102.0, 101.0)];
        assert_eq!(kinds(&tap), ["tap"]);
        let hold = [s(0, 0, Phase::Down, 100.0, 100.0), s(700, 0, Phase::Up, 100.0, 100.0)];
        assert_eq!(kinds(&hold), ["long_press"]);
    }

    #[test]
    fn swipe_is_fast_and_drag_is_slow() {
        let swipe = [s(0, 0, Phase::Down, 500.0, 1500.0), s(60, 0, Phase::Move, 500.0, 1000.0), s(120, 0, Phase::Up, 500.0, 500.0)];
        assert_eq!(kinds(&swipe), ["swipe"]);
        let drag = [s(0, 0, Phase::Down, 100.0, 100.0), s(1500, 0, Phase::Up, 400.0, 100.0)];
        let g = &classify(&drag, &Thresholds::default())[0];
        assert_eq!((g.kind, g.duration_ms(), g.distance_px), (Kind::Drag, 1500, 300.0));
    }

    #[test]
    fn pinch_changes_distance_and_two_finger_drag_does_not() {
        let pinch = [
            s(0, 0, Phase::Down, 400.0, 800.0),
            s(0, 1, Phase::Down, 600.0, 800.0),
            s(200, 0, Phase::Move, 300.0, 800.0),
            s(200, 1, Phase::Move, 700.0, 800.0),
            s(300, 0, Phase::Up, 300.0, 800.0),
            s(300, 1, Phase::Up, 700.0, 800.0),
        ];
        let g = &classify(&pinch, &Thresholds::default())[0];
        assert_eq!((g.kind, g.pointers, g.distance_px), (Kind::Pinch, 2, 200.0));
        let pan = [
            s(0, 0, Phase::Down, 400.0, 800.0),
            s(0, 1, Phase::Down, 600.0, 800.0),
            s(300, 0, Phase::Up, 400.0, 400.0),
            s(300, 1, Phase::Up, 600.0, 400.0),
        ];
        assert_eq!(kinds(&pan), ["two_finger_drag"]);
    }

    #[test]
    fn a_resting_finger_that_flicks_is_a_swipe() {
        let v = [
            s(0, 0, Phase::Down, 100.0, 100.0),
            s(900, 0, Phase::Move, 100.0, 100.0),
            s(960, 0, Phase::Move, 100.0, 200.0),
            s(1000, 0, Phase::Up, 100.0, 300.0),
        ];
        assert_eq!(kinds(&v), ["swipe"]);
    }

    #[test]
    fn thresholds_are_inclusive_where_the_docs_say() {
        let th = Thresholds::default();
        let one = |dx: f64, ms: u64| [s(0, 0, Phase::Down, 0.0, 0.0), s(ms, 0, Phase::Up, dx, 0.0)];
        // slop: at the slop is still a tap, past it moves.
        assert_eq!(classify(&one(16.0, 100), &th)[0].kind, Kind::Tap);
        assert_ne!(classify(&one(16.5, 100), &th)[0].kind, Kind::Tap);
        // long press: 499 ms is a tap, 500 ms a long press.
        assert_eq!(classify(&one(0.0, 499), &th)[0].kind, Kind::Tap);
        assert_eq!(classify(&one(0.0, 500), &th)[0].kind, Kind::LongPress);
        // swipe velocity: 600 px/s is a swipe, 590 px/s a drag.
        assert_eq!(classify(&one(60.0, 100), &th)[0].kind, Kind::Swipe);
        assert_eq!(classify(&one(59.0, 100), &th)[0].kind, Kind::Drag);
        // pinch ratio: 15% change is a two-finger drag, more is a pinch.
        let two = |x1: f64| {
            [
                s(0, 0, Phase::Down, 0.0, 0.0),
                s(0, 1, Phase::Down, 100.0, 0.0),
                s(100, 0, Phase::Up, 0.0, 100.0),
                s(100, 1, Phase::Up, x1, 100.0),
            ]
        };
        assert_eq!(classify(&two(115.0), &th)[0].kind, Kind::TwoFingerDrag);
        assert_eq!(classify(&two(116.0), &th)[0].kind, Kind::Pinch);
    }

    #[test]
    fn zero_duration_single_down_and_unmatched_samples() {
        let th = Thresholds::default();
        let same_instant = [s(5, 0, Phase::Down, 0.0, 0.0), s(5, 0, Phase::Up, 0.0, 400.0)];
        let g = &classify(&same_instant, &th)[0];
        assert_eq!((g.kind, g.duration_ms()), (Kind::Swipe, 0));
        let still = [s(5, 0, Phase::Down, 0.0, 0.0), s(5, 0, Phase::Up, 0.0, 0.0)];
        assert_eq!(classify(&still, &th)[0].kind, Kind::Tap);
        let lone = classify(&[s(7, 0, Phase::Down, 1.0, 2.0)], &th);
        assert_eq!((lone.len(), lone[0].kind, lone[0].end_ms), (1, Kind::Tap, 7));
        // An up for a finger that never went down is dropped, even mid-session.
        let stray = [s(0, 0, Phase::Down, 1.0, 1.0), s(10, 3, Phase::Up, 9.0, 9.0), s(20, 0, Phase::Up, 1.0, 1.0)];
        let gs = classify(&stray, &th);
        assert_eq!((gs.len(), gs[0].end_ms), (1, 20));
    }

    #[test]
    fn a_repeated_down_does_not_swallow_later_touches() {
        let v = [
            s(0, 0, Phase::Down, 1.0, 1.0),
            s(5, 0, Phase::Down, 1.0, 1.0),
            s(50, 0, Phase::Up, 1.0, 1.0),
            s(300, 0, Phase::Down, 9.0, 9.0),
            s(350, 0, Phase::Up, 9.0, 9.0),
        ];
        assert_eq!(kinds(&v), ["tap", "tap"]);
    }

    #[test]
    fn fingers_lifting_at_different_times_stay_one_gesture() {
        let v = [
            s(0, 0, Phase::Down, 400.0, 800.0),
            s(0, 1, Phase::Down, 600.0, 800.0),
            s(100, 0, Phase::Up, 400.0, 800.0),
            s(300, 1, Phase::Up, 600.0, 800.0),
        ];
        let gs = classify(&v, &Thresholds::default());
        assert_eq!((gs.len(), gs[0].kind, gs[0].end_ms), (1, Kind::TwoFingerTap, 300));
    }

    #[test]
    fn multi_touch_counts_the_most_down_at_once() {
        // Three ids, never more than two down together.
        let v = [
            s(0, 0, Phase::Down, 0.0, 0.0),
            s(0, 1, Phase::Down, 100.0, 0.0),
            s(50, 0, Phase::Up, 0.0, 0.0),
            s(60, 2, Phase::Down, 0.0, 0.0),
            s(100, 1, Phase::Up, 100.0, 0.0),
            s(100, 2, Phase::Up, 0.0, 0.0),
        ];
        let g = &classify(&v, &Thresholds::default())[0];
        assert_eq!(g.pointers, 2);
        assert_ne!(g.kind, Kind::MultiTouch);
    }

    #[test]
    fn non_finite_coordinates_are_dropped() {
        let v = [
            s(0, 0, Phase::Down, 1.0, 1.0),
            s(10, 0, Phase::Move, f64::NAN, 5.0),
            s(20, 0, Phase::Move, 5.0, f64::INFINITY),
            s(30, 0, Phase::Up, 1.0, 1.0),
        ];
        let g = &classify(&v, &Thresholds::default())[0];
        assert_eq!((g.kind, g.to), (Kind::Tap, (1.0, 1.0)));
        assert!(classify(&[s(0, 0, Phase::Down, f64::NAN, 0.0)], &Thresholds::default()).is_empty());
    }

    #[test]
    fn sessions_split_at_the_last_up_and_input_order_is_free() {
        let v = [
            s(500, 0, Phase::Down, 5.0, 5.0),
            s(0, 0, Phase::Down, 1.0, 1.0),
            s(50, 0, Phase::Up, 1.0, 1.0),
            s(560, 0, Phase::Up, 5.0, 5.0),
        ];
        let gs = classify(&v, &Thresholds::default());
        assert_eq!(gs.iter().map(|g| (g.kind, g.start_ms)).collect::<Vec<_>>(), [(Kind::Tap, 0), (Kind::Tap, 500)]);
    }

    #[test]
    fn an_open_session_ends_at_its_last_sample_and_three_pointers_are_multi_touch() {
        let open = [s(0, 0, Phase::Down, 1.0, 1.0), s(40, 0, Phase::Move, 1.0, 1.0)];
        let g = &classify(&open, &Thresholds::default())[0];
        assert_eq!((g.kind, g.end_ms), (Kind::Tap, 40));
        let three: Vec<Sample> =
            (0..3).flat_map(|p| [s(0, p, Phase::Down, p as f64 * 100.0, 0.0), s(50, p, Phase::Up, p as f64 * 100.0, 0.0)]).collect();
        assert_eq!(kinds(&three), ["multi_touch"]);
        assert!(classify(&[], &Thresholds::default()).is_empty());
    }
}
