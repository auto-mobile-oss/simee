//! Classifies recorded touches into gestures (#2521): `input_record_stop`'s pure half.
//!
//! The input is a stream of per-pointer samples with times in milliseconds (emu's input queue, or
//! `getevent -lt` parsed by the stock path). A touch session runs from the first pointer down to
//! the last pointer up. One pointer is a `tap`, `long_press`, `swipe` or `drag`; two or more are a
//! `pinch` (the pointers' distance changed), a `two_finger_drag` (it didn't), or a `multi_touch`
//! when more than two were down.

/// Phase of one recorded sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Down,
    Move,
    Up,
}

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
    /// A moving touch faster than this (px per second) at its end is a swipe, else a drag.
    pub swipe_velocity_px_s: f64,
    /// Two pointers whose distance changed by more than this fraction pinch.
    pub pinch_ratio: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds { slop_px: 16.0, long_press_ms: 500, swipe_velocity_px_s: 600.0, pinch_ratio: 0.15 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tap,
    LongPress,
    Swipe,
    Drag,
    Pinch,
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
    let mut sorted: Vec<Sample> = samples.to_vec();
    sorted.sort_by_key(|s| s.t_ms);
    let mut out = Vec::new();
    let mut tracks: Vec<Track> = Vec::new();
    let mut down: usize = 0;
    let flush = |tracks: &mut Vec<Track>, out: &mut Vec<Gesture>| {
        if !tracks.is_empty() {
            out.push(classify_session(tracks, th));
            tracks.clear();
        }
    };
    for s in sorted {
        match s.phase {
            Phase::Down => {
                if tracks.iter().all(|t| t.pointer != s.pointer) {
                    tracks.push(Track { pointer: s.pointer, pts: Vec::new() });
                }
                down += 1;
                if let Some(t) = tracks.iter_mut().find(|t| t.pointer == s.pointer) {
                    t.pts.push((s.t_ms, s.x, s.y));
                }
            }
            Phase::Move | Phase::Up => {
                if let Some(t) = tracks.iter_mut().find(|t| t.pointer == s.pointer) {
                    t.pts.push((s.t_ms, s.x, s.y));
                }
                if s.phase == Phase::Up {
                    down = down.saturating_sub(1);
                    if down == 0 {
                        flush(&mut tracks, &mut out);
                    }
                }
            }
        }
    }
    flush(&mut tracks, &mut out);
    out
}

fn classify_session(tracks: &[Track], th: &Thresholds) -> Gesture {
    let first = &tracks[0];
    let start_ms = tracks.iter().filter_map(|t| t.pts.first()).map(|p| p.0).min().unwrap_or(0);
    let end_ms = tracks.iter().filter_map(|t| t.pts.last()).map(|p| p.0).max().unwrap_or(start_ms);
    let a = first.pts.first().map_or((0.0, 0.0), |p| (p.1, p.2));
    let b = first.pts.last().map_or(a, |p| (p.1, p.2));
    let travel = dist(a, b);
    // The farthest the first pointer got from its start also counts: a there-and-back is a drag.
    let reach = first.pts.iter().map(|p| dist(a, (p.1, p.2))).fold(0.0, f64::max);
    let dur = end_ms - start_ms;
    let mut g = Gesture { kind: Kind::Tap, start_ms, end_ms, pointers: tracks.len(), from: a, to: b, distance_px: travel };
    if tracks.len() > 2 {
        g.kind = Kind::MultiTouch;
    } else if tracks.len() == 2 {
        let p = &tracks[1];
        let (a2, b2) = (p.pts.first().map_or((0.0, 0.0), |q| (q.1, q.2)), p.pts.last().map_or((0.0, 0.0), |q| (q.1, q.2)));
        let (d0, d1) = (dist(a, a2), dist(b, b2));
        g.distance_px = d1 - d0;
        g.kind = if d0 > 0.0 && (d1 - d0).abs() / d0 > th.pinch_ratio { Kind::Pinch } else { Kind::TwoFingerDrag };
    } else if reach <= th.slop_px {
        g.kind = if dur >= th.long_press_ms { Kind::LongPress } else { Kind::Tap };
    } else {
        let v = if dur == 0 { f64::INFINITY } else { travel * 1000.0 / dur as f64 };
        g.kind = if v >= th.swipe_velocity_px_s { Kind::Swipe } else { Kind::Drag };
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
