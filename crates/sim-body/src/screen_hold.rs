//! A foldable's screens through a posture change (#896): both stay on, as on a physical device.
//!
//! While a device changes posture its displays may go black for a moment: an iPhone Duo blanks
//! both of its screens for about 1.5 s while its display tool sweeps the hinge and swaps screens.
//! A view that draws each display on its own face of a 3D body ([`crate::hinge`]) keeps each
//! display's last frame for its face. During a posture change ([`Hold::changing`], bounded by
//! [`HOLD_AFTER`]) a blank live frame ([`sim_core::duo::lit`] false) doesn't replace that kept frame, and the live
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
/// How long a posture change may be held by signs of it that don't stop (a `fold` call that
/// never returns), seconds, counted from the latest `fold` call: past it the change ends by the clock as
/// if the call had returned (#907). A `fold` takes seconds, and the display tool's own lock is 10 s.
pub const MAX_RUN: f64 = 15.0;
/// One pixel in this many, each way, is read for a frame's verdict ([`sim_core::duo::lit`]): 1/256 of
/// a screen, a few thousand reads.
pub const BLANK_STEP: usize = 16;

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
    /// When the signs of a change that haven't stopped began, and the call they were last
    /// restarted by ([`Hold::running`]).
    run_since: Option<f64>,
    run_call: Option<f64>,
    slots: Vec<Slot<K>>,
    next: u64,
    show: Show,
}

impl<K> Default for Hold<K> {
    fn default() -> Self {
        Hold { until: None, run_since: None, run_call: None, slots: Vec::new(), next: 1, show: Show::Live }
    }
}

impl<K: Copy + PartialEq> Hold<K> {
    /// A posture change is under way at `now` (a sweep drawn, a `fold` sent or in flight, the
    /// device's own reported change): it lasts until [`HOLD_AFTER`] past the last call.
    pub fn changing(&mut self, now: f64) {
        let until = now + HOLD_AFTER;
        self.until = Some(self.until.map_or(until, |u| u.max(until)));
    }

    /// One look at `now` at whether a sign of a change is up (`running`: a sweep drawn, a `fold`
    /// in flight), `call` being when the latest `fold` call went out: it holds the change like
    /// [`Hold::changing`], but for [`MAX_RUN`] from the latest call (or from when the sign came
    /// up), so a call that never returns doesn't hold a face's old frame for ever while a run of
    /// calls, each a new one, holds as long as it runs. The sign has to go down before a bound
    /// that ran out holds again.
    pub fn running(&mut self, now: f64, running: bool, call: Option<f64>) {
        if !running {
            (self.run_since, self.run_call) = (None, None);
            return;
        }
        if self.run_since.is_none() || self.run_call != call {
            (self.run_since, self.run_call) = (Some(now), call);
        }
        if self.run_since.is_some_and(|since| now - since < MAX_RUN) {
            self.changing(now);
        }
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

    /// #907: a sign of a change that never goes down holds for [`MAX_RUN`], and no longer.
    #[test]
    fn a_call_that_never_returns_holds_only_so_long() {
        let mut hold = Hold::<D>::default();
        let mut t = 0.0;
        while t < MAX_RUN + 1.0 {
            hold.running(t, true, Some(0.0));
            t += 1.0 / 60.0;
        }
        assert!(!hold.active(MAX_RUN + HOLD_AFTER + 0.1), "the hold ended by the clock");
        assert!(hold.active(MAX_RUN - 0.5), "held until the bound");
        // Still up: it doesn't hold again. Once it goes down and comes up, it does.
        hold.running(MAX_RUN + HOLD_AFTER + 1.0, true, Some(0.0));
        assert!(!hold.active(MAX_RUN + HOLD_AFTER + 1.0));
        hold.running(MAX_RUN + HOLD_AFTER + 2.0, false, Some(0.0));
        hold.running(MAX_RUN + HOLD_AFTER + 3.0, true, Some(0.0));
        assert!(hold.active(MAX_RUN + HOLD_AFTER + 3.0));
    }

    /// A run of folds, one after another with no gap between (stepping through postures), holds
    /// as long as it runs: each call restarts the bound, so the black swap of the last one stays
    /// held past [`MAX_RUN`] from the first.
    #[test]
    fn a_run_of_folds_longer_than_the_bound_keeps_its_hold() {
        let mut hold = Hold::<D>::default();
        let mut t = 0.0;
        while t < 3.0 * MAX_RUN {
            // A call every 4 s, each going out as the last one returns: always one in flight.
            let call = (t / 4.0).floor() * 4.0;
            hold.running(t, true, Some(call));
            assert!(hold.active(t + 0.01), "held at {t}");
            t += 1.0 / 60.0;
        }
        // The last call never returns: held for the bound from it, then not.
        let last = (t / 4.0).floor() * 4.0;
        while t < last + MAX_RUN + 2.0 {
            hold.running(t, true, Some(last));
            t += 1.0 / 60.0;
        }
        assert!(!hold.active(last + MAX_RUN + HOLD_AFTER + 0.1));
    }

    /// A sign that comes and goes holds as `changing` does.
    #[test]
    fn a_call_that_returns_holds_for_the_usual_time_after() {
        let mut hold = Hold::<D>::default();
        hold.running(0.0, true, Some(0.0));
        hold.running(1.0, true, Some(0.0));
        hold.running(1.5, false, Some(0.0));
        assert!(hold.active(1.0 + HOLD_AFTER - 0.1) && !hold.active(1.0 + HOLD_AFTER + 0.1));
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
