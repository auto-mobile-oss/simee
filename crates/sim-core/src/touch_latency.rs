//! Touch-to-pixel latency per gesture (#2521): the region a touch should change, the points of a
//! stepped swipe, and the distribution of input-to-first-changed-frame times.
//!
//! A sample is one input (a tap's touch down, or one move of a swipe) and the time from sending it
//! to the first frame a frame client saw whose region differs from the baseline, or `None` when no
//! such frame came within the caller's timeout. `crates/sim-api/examples/input_latency.rs` drives
//! the device and times the frames; this module holds the arithmetic it reports.

/// What a sample's input was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// A touch down; its latency is down to the first changed frame.
    Tap,
    /// One move of a stepped swipe; its latency is that move to the first changed frame.
    Swipe,
}

impl Gesture {
    /// Parses `tap` or `swipe`.
    pub fn parse(s: &str) -> Result<Gesture, String> {
        match s {
            "tap" => Ok(Gesture::Tap),
            "swipe" => Ok(Gesture::Swipe),
            other => Err(format!("gesture is tap or swipe, not {other:?}")),
        }
    }

    /// The gesture's name, as `parse` takes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Gesture::Tap => "tap",
            Gesture::Swipe => "swipe",
        }
    }
}

/// A rectangle in device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The `size` x `size` square centered on (`x`, `y`), moved inside a `width` x `height` screen
/// (and cut to it when the screen is smaller than the square).
pub fn region_around(x: u32, y: u32, size: u32, width: u32, height: u32) -> Region {
    let (w, h) = (size.min(width), size.min(height));
    let left = x.saturating_sub(size / 2).min(width - w);
    let top = y.saturating_sub(size / 2).min(height - h);
    Region { x: left, y: top, w, h }
}

/// The points of a stepped swipe from (`x`, `y`): `moves` points, each `step` pixels right and down
/// of the one before (a diagonal, so the region around a new point holds none of the crosshair
/// lines the pointer location overlay drew through the old one), turning back left or up at the
/// screen's edges so every point stays `margin` pixels inside it.
pub fn swipe_points(x: u32, y: u32, step: u32, moves: usize, width: u32, height: u32, margin: u32) -> Vec<(u32, u32)> {
    let axis = |start: u32, len: u32| {
        let (lo, hi) = (margin.min(len / 2), len.saturating_sub(margin).max(len / 2));
        let (mut at, mut dir) = (i64::from(start.clamp(lo, hi)), 1i64);
        (0..moves)
            .map(|_| {
                let next = at + dir * i64::from(step);
                if next > i64::from(hi) || next < i64::from(lo) {
                    dir = -dir;
                }
                at = (at + dir * i64::from(step)).clamp(i64::from(lo), i64::from(hi));
                at as u32
            })
            .collect::<Vec<_>>()
    };
    axis(x, width).into_iter().zip(axis(y, height)).collect()
}

/// Finds the frame an input changed: the first frame stamped at or after the input was sent whose
/// region differs from the baseline. A frame stamped before the send (it arrived while the input
/// was going out, so the caller's drain missed it) cannot be the input's doing: it becomes the new
/// baseline instead, and is not counted as unchanged.
#[derive(Clone, Debug)]
pub struct ChangeWatch<P> {
    baseline: P,
    unchanged: u32,
}

impl<P: PartialEq> ChangeWatch<P> {
    /// Watches for a change from `baseline`, the region's pixels when the input was sent.
    pub fn new(baseline: P) -> Self {
        ChangeWatch { baseline, unchanged: 0 }
    }

    /// Takes one frame's region, and whether the frame was stamped before the input was sent;
    /// `true` when it is the change.
    pub fn frame(&mut self, region: P, before_send: bool) -> bool {
        if before_send {
            self.baseline = region;
            return false;
        }
        if region != self.baseline {
            return true;
        }
        self.unchanged += 1;
        false
    }

    /// Frames stamped after the send that left the region unchanged, so far.
    pub fn unchanged(&self) -> u32 {
        self.unchanged
    }
}

/// The distribution of one gesture's samples, in milliseconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Latency {
    /// Samples taken.
    pub n: usize,
    /// Samples with no changed frame within the timeout (left out of the quantiles).
    pub missed: usize,
    /// Rounded-index quantiles (see `quantile`) of the samples that saw a frame; `None` when none did.
    pub median_ms: Option<f64>,
    pub p90_ms: Option<f64>,
    pub p99_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

/// The rounded-index `q` quantile: the sorted finite values at index `round((n - 1) * q)` (not
/// textbook nearest-rank, `ceil(q * n)`: the median of an even count is the upper middle value).
pub fn quantile(values: &[f64], q: f64) -> Option<f64> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(v[((v.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize])
}

/// Summarizes samples: `None` is a sample whose input changed no frame within the timeout.
pub fn summarize(samples: &[Option<f64>]) -> Latency {
    let seen: Vec<f64> = samples.iter().flatten().copied().collect();
    Latency {
        n: samples.len(),
        missed: samples.len() - seen.len(),
        median_ms: quantile(&seen, 0.5),
        p90_ms: quantile(&seen, 0.9),
        p99_ms: quantile(&seen, 0.99),
        max_ms: quantile(&seen, 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gestures_parse_and_name_themselves() {
        assert_eq!(Gesture::parse("tap"), Ok(Gesture::Tap));
        assert_eq!(Gesture::parse("swipe"), Ok(Gesture::Swipe));
        assert_eq!(Gesture::Swipe.as_str(), "swipe");
        assert!(Gesture::parse("pinch").is_err());
    }

    #[test]
    fn the_region_is_centered_and_kept_on_screen() {
        assert_eq!(region_around(700, 1500, 64, 1080, 2400), Region { x: 668, y: 1468, w: 64, h: 64 });
        assert_eq!(region_around(5, 10, 64, 1080, 2400), Region { x: 0, y: 0, w: 64, h: 64 });
        assert_eq!(region_around(1079, 2399, 64, 1080, 2400), Region { x: 1016, y: 2336, w: 64, h: 64 });
        assert_eq!(region_around(10, 10, 64, 40, 30), Region { x: 0, y: 0, w: 40, h: 30 });
    }

    #[test]
    fn a_swipe_steps_diagonally_and_turns_at_the_edges() {
        assert_eq!(swipe_points(300, 1000, 60, 3, 1080, 2400, 100), vec![(360, 1060), (420, 1120), (480, 1180)]);
        // 900 + 60 passes 980 (1080 - 100): it turns back.
        assert_eq!(swipe_points(900, 1000, 60, 3, 1080, 2400, 100), vec![(960, 1060), (900, 1120), (840, 1180)]);
        // A start outside the margin is moved inside it first.
        assert_eq!(swipe_points(0, 0, 50, 2, 1080, 2400, 100), vec![(150, 150), (200, 200)]);
        for (x, y) in swipe_points(540, 1200, 97, 200, 1080, 2400, 100) {
            assert!((100..=980).contains(&x) && (100..=2300).contains(&y), "({x}, {y}) left the margin");
        }
        assert!(swipe_points(540, 1200, 60, 0, 1080, 2400, 100).is_empty());
    }

    #[test]
    fn a_frame_stamped_before_the_send_rebaselines_instead_of_counting() {
        let mut w = ChangeWatch::new(vec![0u8]);
        // The previous move's trail lands just before this move goes out: not this move's change.
        assert!(!w.frame(vec![1], true));
        assert_eq!(w.unchanged(), 0);
        // After the send, the trail's pixels are the baseline: no change yet.
        assert!(!w.frame(vec![1], false));
        assert_eq!(w.unchanged(), 1);
        // The move's own change.
        assert!(w.frame(vec![2], false));
    }

    #[test]
    fn a_frame_after_the_send_that_differs_is_the_change() {
        let mut w = ChangeWatch::new(vec![0u8]);
        assert!(!w.frame(vec![0], false));
        assert!(w.frame(vec![3], false));
        assert_eq!(w.unchanged(), 1);
    }

    #[test]
    fn the_summary_leaves_missed_samples_out_of_the_quantiles() {
        let samples: Vec<Option<f64>> = (1..=10).map(|v| Some(f64::from(v))).chain([None, None]).collect();
        let l = summarize(&samples);
        assert_eq!((l.n, l.missed), (12, 2));
        assert_eq!((l.median_ms, l.p90_ms, l.p99_ms, l.max_ms), (Some(6.0), Some(9.0), Some(10.0), Some(10.0)));
    }

    #[test]
    fn all_missed_gives_no_quantiles() {
        let l = summarize(&[None, None]);
        assert_eq!((l.n, l.missed, l.median_ms, l.max_ms), (2, 2, None, None));
        assert_eq!(summarize(&[]), Latency { n: 0, missed: 0, median_ms: None, p90_ms: None, p99_ms: None, max_ms: None });
    }

    #[test]
    fn the_quantile_is_rounded_index_and_ignores_non_finite_values() {
        assert_eq!(quantile(&[3.0, 1.0, 2.0], 0.5), Some(2.0));
        assert_eq!(quantile(&[1.0, f64::NAN, 4.0, f64::INFINITY], 0.99), Some(4.0));
        assert_eq!(quantile(&[f64::NAN], 0.5), None);
    }
}
