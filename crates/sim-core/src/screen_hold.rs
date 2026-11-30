//! A foldable's screens through a posture change (#896): both stay on, as on a physical device.
//!
//! While a device changes posture its displays may go black for a moment: an iPhone Duo blanks
//! both of its screens for about 1.5 s while its display tool sweeps the hinge and swaps screens.
//! A view that draws each display on its own face of a 3D body ([`crate::hinge`]) keeps each
//! display's last frame for its face. During a posture change ([`Hold::changing`], bounded by
//! [`HOLD_AFTER`]) a blank live frame ([`blank`]) doesn't replace that kept frame, and the live
//! face shows the kept one instead ([`Show::Kept`]) until the device sends a lit frame again.
//! Outside a posture change a dark screen (a dark wallpaper, the screen off) shows as it is.
//!
//! A kept frame is a two-step copy so that it never holds a frame read as the screen went black:
//! the view copies the live frame into a staging copy ([`Hold::staged`]) and keeps it
//! ([`Hold::kept`]) only after the live frame has been read the same way (lit, or blank outside a
//! change) for [`STEADY`]. The blank verdict comes from the device's frames a moment after the
//! view may have drawn them; a staging copy made in that moment is dropped when the verdict
//! turns, before it is kept. Pure logic: the desktop's compositor makes the copies the
//! generations ask for.

/// How long a posture change lasts after the last sign of it (a drawn sweep, a `fold` call out),
/// seconds: an iPhone Duo's swap of screens ends up to about 3 s after its sweep.
pub const HOLD_AFTER: f64 = 3.0;
/// How long a display must have been live before a frame of it is kept, seconds: a display shown
/// only for a moment (the capture's first look at a screen the device keeps black) leaves nothing.
pub const KEEP_AFTER: f64 = 0.5;
/// How long the verdict on a staged frame must hold before it is kept, seconds.
pub const STEADY: f64 = 0.2;
/// A frame whose brightest channel, on [`BLANK_STEP`]'s grid, is at most this is blank.
pub const BLANK_LEVEL: u8 = 8;
/// One pixel in this many, each way, is read: 1/256 of a screen, a few thousand reads.
pub const BLANK_STEP: usize = 16;

/// Whether a frame of 4-byte pixels (RGBA, BGRA or either without alpha) shows nothing: every
/// pixel on a `step`-pixel grid has all three colour channels at most [`BLANK_LEVEL`]. The
/// brightest channel bounds the luminance from above whatever the channel order, so a dark
/// wallpaper or a dark app (which still draws its status bar) is not blank. A frame too short for
/// its geometry reads the pixels it has; an empty one is blank.
pub fn blank(px: &[u8], width: usize, height: usize, stride: usize, step: usize) -> bool {
    let step = step.max(1);
    !(0..height).step_by(step).any(|y| {
        let row = px.get(y * stride..).unwrap_or_default();
        (0..width).step_by(step).any(|x| row.get(x * 4..x * 4 + 3).is_some_and(|c| c.iter().any(|&v| v > BLANK_LEVEL)))
    })
}

/// What the live display's face shows this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Show {
    /// The live frame.
    #[default]
    Live,
    /// The live display's kept frame: its live frame is blank during a posture change.
    Kept,
}

/// One display's copies: the staged frame (its generation, when it was staged and whether it was
/// blank) and the kept one (its generation).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Slot<K> {
    display: K,
    live_since: Option<f64>,
    staged: Option<(u64, f64, bool)>,
    kept: Option<u64>,
}

/// The posture change and each display's kept frame, for one device (see the module docs). `K`
/// names a display (`crate::body::Display`).
#[derive(Clone, Debug, PartialEq)]
pub struct Hold<K> {
    /// When the posture change ends, by the clock alone.
    until: Option<f64>,
    slots: Vec<Slot<K>>,
    next: u64,
    show: Show,
}

impl<K> Default for Hold<K> {
    fn default() -> Self {
        Hold { until: None, slots: Vec::new(), next: 1, show: Show::Live }
    }
}

impl<K: Copy + PartialEq> Hold<K> {
    /// A posture change is under way at `now` (a sweep drawn, a `fold` sent or in flight, the
    /// device's own reported change): it lasts until [`HOLD_AFTER`] past the last call.
    pub fn changing(&mut self, now: f64) {
        let until = now + HOLD_AFTER;
        self.until = Some(self.until.map_or(until, |u| u.max(until)));
    }

    /// Whether a posture change is under way at `now`.
    pub fn active(&self, now: f64) -> bool {
        self.until.is_some_and(|u| now < u)
    }

    /// When the posture change ends, if one is under way at `now`.
    pub fn ends(&self, now: f64) -> Option<f64> {
        self.until.filter(|&u| now < u)
    }

    /// One drawn frame at `now`, with `live` the display shown and `blank` its frame's verdict:
    /// what its face shows. The staged and kept generations ([`Hold::staged`], [`Hold::kept`])
    /// move with it: a new staged generation asks for the live frame to be copied, a staged one
    /// becoming kept asks for that copy to be kept.
    pub fn frame(&mut self, live: K, blank: bool, now: f64) -> Show {
        let changing = self.active(now);
        // A display not shown is read no more: its staged copy goes, its kept one stays.
        for s in self.slots.iter_mut().filter(|s| s.display != live) {
            (s.live_since, s.staged) = (None, None);
        }
        if !self.slots.iter().any(|s| s.display == live) {
            self.slots.push(Slot { display: live, live_since: None, staged: None, kept: None });
        }
        let next = &mut self.next;
        let Some(slot) = self.slots.iter_mut().find(|s| s.display == live) else { return Show::Live };
        let since = *slot.live_since.get_or_insert(now);
        if changing && blank {
            // A blank frame mid-change is never staged, so never kept.
            slot.staged = None;
        } else {
            match slot.staged {
                // The verdict held long enough: the staged copy is kept (and the next frame stages anew).
                Some((generation, at, b)) if b == blank && now - at >= STEADY && now - since >= KEEP_AFTER => {
                    (slot.kept, slot.staged) = (Some(generation), None);
                }
                Some((_, _, b)) if b == blank => {}
                // Nothing staged, or the verdict turned: stage this frame.
                _ => {
                    slot.staged = Some((*next, now, blank));
                    *next += 1;
                }
            }
        }
        self.show = if changing && blank && slot.kept.is_some() { Show::Kept } else { Show::Live };
        self.show
    }

    /// What the live display's face showed at the last [`Hold::frame`].
    pub fn show(&self) -> Show {
        self.show
    }

    /// The generation of `display`'s staged copy: the live frame copied when it changes.
    pub fn staged(&self, display: K) -> Option<u64> {
        self.slot(display).and_then(|s| s.staged).map(|(generation, ..)| generation)
    }

    /// The generation of `display`'s kept frame: the staged copy of that generation, kept.
    pub fn kept(&self, display: K) -> Option<u64> {
        self.slot(display).and_then(|s| s.kept)
    }

    fn slot(&self, display: K) -> Option<&Slot<K>> {
        self.slots.iter().find(|s| s.display == display)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum D {
        Outer,
        Inner,
    }

    fn frame(w: usize, h: usize, px: [u8; 4]) -> Vec<u8> {
        px.repeat(w * h)
    }

    #[test]
    fn black_and_near_black_frames_are_blank_and_dark_ones_are_not() {
        assert!(blank(&frame(64, 64, [0, 0, 0, 255]), 64, 64, 256, BLANK_STEP), "black");
        assert!(blank(&frame(64, 64, [8, 6, 8, 255]), 64, 64, 256, BLANK_STEP), "the panel's own near-black");
        // A dark wallpaper is dark, not blank; alpha alone counts for nothing.
        assert!(!blank(&frame(64, 64, [20, 20, 28, 255]), 64, 64, 256, BLANK_STEP), "dark wallpaper");
        assert!(blank(&frame(64, 64, [0, 0, 0, 0xff]), 64, 64, 256, 1));
        // A status bar's few lit pixels on black: lit, wherever the grid meets them.
        let mut bar = frame(64, 64, [0, 0, 0, 255]);
        for x in 0..64 {
            bar[x * 4..x * 4 + 3].copy_from_slice(&[255, 255, 255]);
        }
        assert!(!blank(&bar, 64, 64, 256, BLANK_STEP), "a lit row");
        // Any channel order: a pure blue (BGRA's first byte, RGBA's third) is lit.
        assert!(!blank(&frame(8, 8, [200, 0, 0, 255]), 8, 8, 32, 1) && !blank(&frame(8, 8, [0, 0, 200, 255]), 8, 8, 32, 1));
    }

    #[test]
    fn blank_reads_rows_by_their_stride_and_survives_a_short_buffer() {
        // Two rows of 2 pixels with 4 bytes of padding each: the padding is never read.
        let mut px = vec![0u8; 2 * 12];
        px[8..12].copy_from_slice(&[255, 255, 255, 255]);
        assert!(blank(&px, 2, 2, 12, 1), "padding isn't a pixel");
        px[12..16].copy_from_slice(&[255, 0, 0, 255]);
        assert!(!blank(&px, 2, 2, 12, 1), "the second row's first pixel");
        assert!(blank(&[], 100, 100, 400, 16), "no pixels: nothing shows");
        assert!(blank(&px[..4], 2, 2, 12, 1), "a short buffer reads what it has");
    }

    /// Frames every 1/60 s from `from` to `to` (exclusive) with one verdict: the last show.
    fn run(h: &mut Hold<D>, live: D, blank: bool, from: f64, to: f64) -> Show {
        let mut t = from;
        let mut show = Show::Live;
        while t < to {
            show = h.frame(live, blank, t);
            t += 1.0 / 60.0;
        }
        show
    }

    #[test]
    fn a_lit_frame_is_kept_once_it_holds_steady() {
        let mut h = Hold::default();
        assert_eq!(h.frame(D::Outer, false, 0.0), Show::Live);
        let first = h.staged(D::Outer).expect("staged at once");
        assert_eq!(h.kept(D::Outer), None, "not before the display has been live a while");
        h.frame(D::Outer, false, KEEP_AFTER - 0.01);
        assert_eq!(h.kept(D::Outer), None, "steady, but the display is new");
        h.frame(D::Outer, false, KEEP_AFTER);
        assert_eq!(h.kept(D::Outer), Some(first), "the first staged copy, kept");
        assert_eq!(h.staged(D::Outer), None, "and the next frame stages anew");
        h.frame(D::Outer, false, KEEP_AFTER + 0.02);
        assert!(h.staged(D::Outer).is_some_and(|g| g > first));
    }

    /// The issue's sequence: a lit frame, black frames through a sweep (the kept frame shows, and
    /// stays the lit one), then a lit frame (shown live).
    #[test]
    fn black_frames_mid_change_show_the_last_lit_frame_until_a_lit_one_comes() {
        let mut h = Hold::default();
        run(&mut h, D::Outer, false, 0.0, 1.0);
        let lit = h.kept(D::Outer).expect("kept");
        h.changing(1.0);
        assert!(h.active(1.0) && h.ends(1.0) == Some(1.0 + HOLD_AFTER));
        assert_eq!(run(&mut h, D::Outer, true, 1.0, 2.5), Show::Kept, "held through the black");
        assert_eq!(h.kept(D::Outer), Some(lit), "the kept frame is the lit one");
        assert_eq!(h.staged(D::Outer), None, "nothing black is staged");
        assert_eq!(h.frame(D::Outer, false, 2.5), Show::Live, "the device lit again: live");
    }

    /// The Duo swaps screens mid-change: the cover's last lit frame stays kept for its face while
    /// the inner screen starts, black at first (shown kept where it has one) and then lit.
    #[test]
    fn the_screen_that_went_off_keeps_its_last_lit_frame_as_the_other_starts() {
        let mut h = Hold::default();
        run(&mut h, D::Inner, false, 0.0, 1.0);
        run(&mut h, D::Outer, false, 1.0, 2.0);
        let (outer, inner) = (h.kept(D::Outer).expect("cover kept"), h.kept(D::Inner).expect("inner kept"));
        h.changing(2.0);
        assert_eq!(run(&mut h, D::Outer, true, 2.0, 2.5), Show::Kept);
        // The swap: the inner screen is live now, black for a moment, then lit.
        assert_eq!(run(&mut h, D::Inner, true, 2.5, 3.0), Show::Kept, "the inner face's own last frame");
        assert_eq!(run(&mut h, D::Inner, false, 3.0, 3.1), Show::Live);
        assert_eq!(h.kept(D::Outer), Some(outer), "the cover keeps its last lit frame");
        assert_eq!(h.staged(D::Outer), None, "a display not shown stages nothing");
        assert_eq!(h.kept(D::Inner), Some(inner), "the inner screen's new frames aren't kept before they hold");
    }

    #[test]
    fn a_display_with_nothing_kept_shows_live_even_black() {
        let mut h = Hold::default();
        h.changing(0.0);
        assert_eq!(run(&mut h, D::Inner, true, 0.0, 1.0), Show::Live, "nothing to hold");
        assert_eq!(h.kept(D::Inner), None);
    }

    /// Outside a posture change a dark screen is dark: it shows live, and after it holds steady it
    /// is what the display keeps. The change's bound ends a hold that never saw a lit frame.
    #[test]
    fn a_dark_screen_outside_a_change_is_never_frozen() {
        let mut h = Hold::default();
        run(&mut h, D::Outer, false, 0.0, 1.0);
        let lit = h.kept(D::Outer).expect("kept");
        assert_eq!(run(&mut h, D::Outer, true, 1.0, 2.0), Show::Live, "the screen off: shown off");
        assert!(h.kept(D::Outer).is_some_and(|g| g != lit), "and kept so");
        // A change that never ends lit: held only until its bound.
        let mut h = Hold::default();
        run(&mut h, D::Outer, false, 0.0, 1.0);
        h.changing(1.0);
        assert_eq!(h.frame(D::Outer, true, 1.0 + HOLD_AFTER - 0.01), Show::Kept);
        assert_eq!(h.frame(D::Outer, true, 1.0 + HOLD_AFTER), Show::Live, "the bound");
        assert!(!h.active(1.0 + HOLD_AFTER) && h.ends(1.0 + HOLD_AFTER).is_none());
    }

    /// A frame staged as the screen went black (read lit a moment before the verdict turned) is
    /// dropped when the verdict turns, so the kept frame stays the lit one.
    #[test]
    fn a_frame_staged_as_the_screen_went_black_is_never_kept() {
        let mut h = Hold::default();
        run(&mut h, D::Outer, false, 0.0, 1.0);
        let lit = h.kept(D::Outer).expect("kept");
        h.changing(1.0);
        h.frame(D::Outer, false, 1.0);
        let suspect = h.staged(D::Outer).expect("staged");
        h.frame(D::Outer, true, 1.01);
        assert_eq!(h.staged(D::Outer), None, "dropped");
        assert_eq!(run(&mut h, D::Outer, true, 1.02, 2.0), Show::Kept);
        assert!(h.kept(D::Outer) == Some(lit) && h.kept(D::Outer) != Some(suspect));
        // Outside a change, a turned verdict restages rather than keeping the old one.
        let mut h = Hold::default();
        run(&mut h, D::Outer, false, 0.0, 0.6);
        h.frame(D::Outer, false, 0.6);
        let before = h.staged(D::Outer).expect("staged");
        h.frame(D::Outer, true, 0.65);
        assert!(h.staged(D::Outer).is_some_and(|g| g != before), "restaged with the new verdict");
    }

    #[test]
    fn calls_during_a_change_extend_it() {
        let mut h: Hold<D> = Hold::default();
        assert!(!h.active(0.0) && h.ends(0.0).is_none());
        h.changing(1.0);
        h.changing(2.0);
        h.changing(1.5);
        assert_eq!(h.ends(2.0), Some(2.0 + HOLD_AFTER), "the latest wins, never an earlier one");
    }
}
