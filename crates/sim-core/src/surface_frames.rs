//! A window drawing an Android emulator's frames as the IOSurfaces it shares (#1642): emu sends
//! each frame of a `-gpu metal` device as an IOSurface to a client that asked (`surfaces <name>`,
//! [`crate::stream`]), held for that client until it sends `release <seq>`. A window samples the
//! surface on the GPU at each draw, after the frame thread handed it over, so a surface can go
//! back only once no draw can still read it: [`SurfaceLeases`] keeps that account. The rest is
//! the choice between surfaces and pixels ([`surfaces_wanted`], [`fits`]) and the frame-interval
//! readout a measurement prints ([`Intervals`]). Pure logic; the desktop's `android.rs` drives it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Surfaces a window keeps after a newer frame replaced them, at most: the one before the shown
/// one, which a draw already submitted may still read. With the shown one that is two of emu's
/// pool of three per size, leaving one for emu to copy the next frame into.
pub const KEEP_RETIRED: usize = 1;

/// How long a replaced surface stays held at most when no draw has said it finished (a window
/// that stopped drawing): far longer than a draw takes.
pub const GRACE: Duration = Duration::from_millis(100);

/// The environment variable that turns surfaces off for a window (`0`): frames come as pixels.
pub const ENV: &str = "SIMEE_ANDROID_SURFACES";

/// Whether a window asks emu for surfaces, given [`ENV`]'s value: yes unless it says `0`, `off`
/// or `false`.
pub fn surfaces_wanted(env: Option<&str>) -> bool {
    !matches!(env.map(str::trim), Some("0" | "off" | "false"))
}

/// Whether a surface of `size` in `format` is the frame its record describes (`frame`, the
/// record's width and height): the same size, in BGRA (what a window wraps it as). Anything else
/// goes back, and the window takes pixels from then on.
pub fn fits(size: (u32, u32), format: [u8; 4], frame: (u32, u32)) -> bool {
    size == frame && format == *b"BGRA" && size.0 > 0 && size.1 > 0
}

struct Retired<T> {
    seq: u32,
    item: T,
    /// Draws submitted when it was replaced: once more than this many have completed, none
    /// reads it.
    mark: u64,
    at: Instant,
}

/// The surfaces a window holds, by emu's sequence number: the one it shows, and the ones newer
/// frames replaced that a draw may still be reading. Each call returns the surfaces that may go
/// back now; the caller sends `release <seq>` for each (dropping the item).
///
/// A draw counts as submitted when the window encodes it and completed when the GPU is done
/// (Rune's `NativeSurface::counts`). A surface replaced after `submitted` draws is read by none
/// of the draws after those, so it goes back once more than `submitted` draws have completed
/// (one more than strictly needed: a draw that took the old frame just before the push is
/// counted just after it). A window that stops drawing lets it go after [`GRACE`], and more
/// than [`KEEP_RETIRED`] replaced ones are let go oldest first, so emu always has a surface to
/// copy into.
pub struct SurfaceLeases<T> {
    shown: Option<(u32, T)>,
    retired: VecDeque<Retired<T>>,
}

impl<T> Default for SurfaceLeases<T> {
    fn default() -> Self {
        SurfaceLeases { shown: None, retired: VecDeque::new() }
    }
}

impl<T> SurfaceLeases<T> {
    /// Surface `seq` is shown now, replacing the frame before it; `counts` is the window's
    /// (submitted, completed) draws. Returns the surfaces to give back.
    pub fn show(&mut self, seq: u32, item: T, now: Instant, counts: (u64, u64)) -> Vec<(u32, T)> {
        self.retire(now, counts.0);
        self.shown = Some((seq, item));
        self.due(now, counts.1)
    }

    /// A frame that came as pixels is shown now: the surface shown before is replaced.
    pub fn show_pixels(&mut self, now: Instant, counts: (u64, u64)) -> Vec<(u32, T)> {
        self.retire(now, counts.0);
        self.due(now, counts.1)
    }

    /// The replaced surfaces that may go back by now (a window that drew since, or time).
    pub fn poll(&mut self, now: Instant, completed: u64) -> Vec<(u32, T)> {
        self.due(now, completed)
    }

    /// Every surface, shown or not, to give back: the window is closing or stops taking them.
    pub fn clear(&mut self) -> Vec<(u32, T)> {
        let mut out: Vec<(u32, T)> = self.retired.drain(..).map(|r| (r.seq, r.item)).collect();
        out.extend(self.shown.take());
        out
    }

    /// The surface shown, if the frame shown is one.
    pub fn shown(&self) -> Option<&T> {
        self.shown.as_ref().map(|(_, t)| t)
    }

    /// Surfaces held, shown and replaced.
    pub fn held(&self) -> usize {
        self.retired.len() + usize::from(self.shown.is_some())
    }

    fn retire(&mut self, now: Instant, submitted: u64) {
        if let Some((seq, item)) = self.shown.take() {
            self.retired.push_back(Retired { seq, item, mark: submitted, at: now });
        }
    }

    fn due(&mut self, now: Instant, completed: u64) -> Vec<(u32, T)> {
        let mut out = Vec::new();
        let mut keep = VecDeque::with_capacity(self.retired.len());
        for r in self.retired.drain(..) {
            if completed > r.mark || now.saturating_duration_since(r.at) >= GRACE {
                out.push((r.seq, r.item));
            } else {
                keep.push_back(r);
            }
        }
        while keep.len() > KEEP_RETIRED {
            let r = keep.pop_front().expect("more than one");
            out.push((r.seq, r.item));
        }
        self.retired = keep;
        out
    }
}

/// Frame arrival intervals, summarized every [`Intervals::EVERY`] frames (`SIMEE_VIEW_STATS=1`):
/// what a measurement of a window's frame pacing reads. A gap longer than [`Intervals::IDLE`] is
/// a screen that stood still, not a late frame, and isn't counted.
#[derive(Default)]
pub struct Intervals {
    last: Option<Instant>,
    gaps_ms: Vec<f64>,
    /// Time each frame took to hand over (read and replace, or receive and push), in ms.
    work_ms: Vec<f64>,
}

impl Intervals {
    pub const EVERY: usize = 300;
    pub const IDLE: Duration = Duration::from_millis(250);

    /// The gap since the frame before, if it counts (not after an idle spell).
    pub fn gap(&mut self, at: Instant) -> Option<Duration> {
        let last = self.last.replace(at)?;
        Some(at.saturating_duration_since(last)).filter(|g| *g < Self::IDLE)
    }

    /// Notes a frame that arrived at `at` and took `work` to hand over; every [`Self::EVERY`]
    /// frames, the summary line.
    pub fn add(&mut self, at: Instant, work: Duration, how: &str) -> Option<String> {
        if let Some(gap) = self.gap(at) {
            self.gaps_ms.push(gap.as_secs_f64() * 1000.0);
        }
        self.work_ms.push(work.as_secs_f64() * 1000.0);
        if self.gaps_ms.len() < Self::EVERY {
            return None;
        }
        let gaps = percentiles(&mut self.gaps_ms);
        let work = percentiles(&mut self.work_ms);
        self.gaps_ms.clear();
        self.work_ms.clear();
        Some(format!(
            "{} frames by {how}: interval p50 {:.1} ms, p90 {:.1} ms, p99 {:.1} ms; hand-over p50 {:.2} ms, p99 {:.2} ms",
            Self::EVERY,
            gaps[0],
            gaps[1],
            gaps[2],
            work[0],
            work[2]
        ))
    }
}

/// The 50th, 90th and 99th percentiles of `v` (nearest rank), sorting it.
pub fn percentiles(v: &mut [f64]) -> [f64; 3] {
    if v.is_empty() {
        return [0.0; 3];
    }
    v.sort_by(f64::total_cmp);
    let at = |q: f64| v[((q * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1];
    [at(0.5), at(0.9), at(0.99)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seqs(v: Vec<(u32, &str)>) -> Vec<u32> {
        v.into_iter().map(|(s, _)| s).collect()
    }

    #[test]
    fn a_replaced_surface_goes_back_once_a_later_draw_completed() {
        let t = Instant::now();
        let mut l = SurfaceLeases::default();
        assert!(l.show(1, "a", t, (0, 0)).is_empty());
        assert_eq!(l.shown(), Some(&"a"));
        // Frame 2 replaces 1 after 5 draws were submitted, 4 done: 1 stays held.
        assert!(l.show(2, "b", t, (5, 4)).is_empty());
        assert_eq!(l.held(), 2);
        // Five done is not enough: a draw that took frame 1 just before the push counts as the 6th.
        assert!(l.poll(t, 5).is_empty());
        assert_eq!(seqs(l.poll(t, 6)), [1]);
        assert_eq!((l.held(), l.shown()), (1, Some(&"b")));
    }

    #[test]
    fn a_window_that_stops_drawing_lets_go_after_the_grace_and_keeps_at_most_one_replaced() {
        let t = Instant::now();
        let mut l = SurfaceLeases::default();
        l.show(1, "a", t, (0, 0));
        l.show(2, "b", t, (0, 0));
        // No draw since: frame 1 is let go when a third comes, so emu has one to copy into.
        assert_eq!(seqs(l.show(3, "c", t, (0, 0))), [1]);
        assert_eq!(l.held(), 2);
        assert!(l.poll(t + GRACE / 2, 0).is_empty());
        assert_eq!(seqs(l.poll(t + GRACE, 0)), [2]);
    }

    #[test]
    fn pixels_replace_the_shown_surface_and_clear_gives_everything_back() {
        let t = Instant::now();
        let mut l = SurfaceLeases::default();
        l.show(7, "a", t, (1, 1));
        assert!(l.show_pixels(t, (2, 1)).is_empty());
        assert_eq!((l.shown(), l.held()), (None, 1));
        l.show(8, "b", t, (2, 1));
        let mut all = seqs(l.clear());
        all.sort_unstable();
        assert_eq!(all, [7, 8]);
        assert_eq!(l.held(), 0);
    }

    #[test]
    fn surfaces_are_wanted_unless_turned_off() {
        assert!(surfaces_wanted(None));
        assert!(surfaces_wanted(Some("1")));
        for off in ["0", "off", "false", " 0 "] {
            assert!(!surfaces_wanted(Some(off)), "{off}");
        }
    }

    #[test]
    fn a_surface_fits_only_its_records_size_in_bgra() {
        assert!(fits((1080, 2424), *b"BGRA", (1080, 2424)));
        assert!(!fits((1080, 2424), *b"RGBA", (1080, 2424)));
        assert!(!fits((540, 1212), *b"BGRA", (1080, 2424)));
        assert!(!fits((0, 0), *b"BGRA", (0, 0)));
    }

    #[test]
    fn intervals_summarize_every_batch_of_frames() {
        let t = Instant::now();
        let mut s = Intervals::default();
        let mut line = None;
        for i in 0..=Intervals::EVERY as u64 {
            line = s.add(t + Duration::from_millis(16 * i), Duration::from_micros(500), "surface").or(line);
        }
        let line = line.expect("a summary");
        assert!(line.contains("by surface") && line.contains("p50 16.0 ms") && line.contains("p99 16.0 ms"), "{line}");
        assert_eq!(percentiles(&mut [5.0, 1.0, 3.0, 2.0, 4.0]), [3.0, 5.0, 5.0]);
        // A still screen's pause isn't a gap.
        let mut s = Intervals::default();
        assert_eq!(s.gap(t), None);
        assert_eq!(s.gap(t + Duration::from_millis(17)), Some(Duration::from_millis(17)));
        assert_eq!(s.gap(t + Duration::from_secs(2)), None);
        assert_eq!(percentiles(&mut []), [0.0; 3]);
    }
}
