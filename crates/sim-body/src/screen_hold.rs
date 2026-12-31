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
//!
//! A recording has every frame at hand, so nothing is kept: [`Replay`] says which of its frames each
//! display's glass shows at a time, by the same rule (#6295).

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

/// How much earlier than a display's stretch its first frame may be, ns: a WebM's times are whole
/// milliseconds.
const ROUNDING_NS: u64 = 1_000_000;
/// The most frames [`Replay::frame`] looks back over: a few seconds of a posture change.
pub const MAX_LOOKS: usize = 120;

/// What one row of a device-state track says of the screens, from its time to the next row's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sign {
    /// Nanoseconds on the recording clock.
    pub t: u64,
    /// The hinge moves.
    pub moving: bool,
    /// The screen is on (locked is on, and so is a device that doesn't say).
    pub on: bool,
}

/// What a glass shows at a time ([`Replay::frame`]). Frames are named by their place in the times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// The frame to draw now; none is dark glass.
    pub frame: Option<usize>,
    /// The frame whose verdict would settle it, while it isn't known: decode its GOP, note each
    /// frame's verdict, and ask again. Note one for a wanted frame that can't be decoded too (blank,
    /// so the one before it is looked at), or it stays wanted. None once `frame` is final.
    pub wanted: Option<usize>,
}

/// Which frame of a recording each display of a two-screen device shows, at any time of it. The
/// recording has one video, which shows one display and then the other. `K` names a display.
///
/// Once settled the answer depends only on the time asked, so a seek shows what playing there does.
#[derive(Clone, Debug, PartialEq)]
pub struct Replay<K> {
    /// From when on the video shows which display, ascending.
    shown: Vec<(u64, K)>,
    /// The posture changes, `from..until`, ascending and apart.
    changes: Vec<(u64, u64)>,
    /// When the screen was off, the same.
    off: Vec<(u64, u64)>,
}

/// The last of `spans` that began at or before `t`.
fn last_span(spans: &[(u64, u64)], t: u64) -> Option<(u64, u64)> {
    spans.get(spans.partition_point(|(from, _)| *from <= t).checked_sub(1)?).copied()
}

impl<K: Copy + PartialEq> Replay<K> {
    /// `shown` is from when on the video shows which display (the manifest's `video.pictures`, or
    /// the device-state track's `display` where the video doesn't say), and `signs` are that
    /// track's rows. Both ascend.
    ///
    /// A posture change is on while the hinge moves and for [`HOLD_AFTER`] after, and for as long
    /// on both sides of a swap of displays. A row that never comes to rest counts for [`MAX_RUN`].
    pub fn new(shown: impl IntoIterator<Item = (u64, K)>, signs: impl IntoIterator<Item = Sign>) -> Replay<K> {
        let ns = |s: f64| (s * 1e9) as u64;
        let (after, run) = (ns(HOLD_AFTER), ns(MAX_RUN));
        let mut kept: Vec<(u64, K)> = Vec::new();
        for (t, display) in shown {
            if kept.last().is_none_or(|(_, d)| *d != display) {
                kept.push((t, display));
            }
        }
        let mut changes: Vec<(u64, u64)> = kept.iter().skip(1).map(|(t, _)| (t.saturating_sub(after), t.saturating_add(after))).collect();
        let mut off: Vec<(u64, u64)> = Vec::new();
        let signs: Vec<Sign> = signs.into_iter().collect();
        for (i, sign) in signs.iter().enumerate() {
            let next = signs.get(i + 1).map_or(u64::MAX, |n| n.t);
            if sign.moving {
                changes.push((sign.t, next.min(sign.t.saturating_add(run)).saturating_add(after)));
            }
            if !sign.on {
                match off.last_mut().filter(|(_, until)| *until == sign.t) {
                    Some((_, until)) => *until = next,
                    None => off.push((sign.t, next)),
                }
            }
        }
        changes.sort_unstable();
        changes.dedup_by(|next, last| {
            let joins = next.0 <= last.1;
            if joins {
                last.1 = last.1.max(next.1);
            }
            joins
        });
        for (t, _) in &mut kept {
            *t = t.saturating_sub(ROUNDING_NS);
        }
        Replay { shown: kept, changes, off }
    }

    /// The live display at `t`: the one the newest of the frames at `times` (ascending) shows, so
    /// it changes with its first frame and never before. Until the first frame it is that one's.
    /// None when nothing says which.
    pub fn live(&self, t: u64, times: &[u64]) -> Option<K> {
        let newest = times.partition_point(|f| *f <= t).saturating_sub(1);
        let at = times.get(newest).copied().unwrap_or(t);
        let next = self.shown.partition_point(|(from, _)| *from <= at);
        self.shown.get(next.saturating_sub(1)).map(|(_, d)| *d)
    }

    /// Whether a posture change is under way at `t`, with the screen on.
    pub fn changing(&self, t: u64) -> bool {
        self.on(t) && last_span(&self.changes, t).is_some_and(|(_, until)| t < until)
    }

    /// Whether the screen is on at `t`.
    pub fn on(&self, t: u64) -> bool {
        last_span(&self.off, t).is_none_or(|(_, until)| t >= until)
    }

    /// The frame `display`'s glass shows at `t`: its newest of the frames at `times` (ascending) at
    /// or before `t`, whether it is live or that is its last (before the first frame, the first).
    /// It is dark when it has shown nothing yet, while the screen is off, and, not live, when the
    /// screen has been off since its last frame.
    ///
    /// A blank frame of a posture change gives way to the one before it, as in a live view.
    /// `blank` looks up a frame's verdict (not [`sim_core::duo::lit`]) among those the caller has
    /// noted as it decoded, and never decodes: none is not known yet. [`Shown::wanted`] then says
    /// which frame to decode, and meanwhile the glass shows the newest frame of this stretch
    /// known to be lit, else its newest. With nothing but blank ones among [`MAX_LOOKS`] it is the
    /// newest.
    pub fn frame(&self, display: K, t: u64, times: &[u64], blank: impl Fn(usize) -> Option<bool>) -> Shown {
        let t = times.first().map_or(t, |first| t.max(*first));
        if !self.on(t) {
            return Shown::default();
        }
        // What is from before the screen last went off is no kept picture.
        let dark_from = last_span(&self.off, t).map_or(0, |(from, _)| from);
        let live = self.live(t, times) == Some(display);
        let (mut newest, mut wanted, mut looks) = (None, None, 0);
        for (i, (from, _)) in self.shown.iter().enumerate().rev().filter(|(_, (_, d))| *d == display) {
            let first = if i == 0 { 0 } else { times.partition_point(|f| f < from) };
            let until = self.shown.get(i + 1).map_or(times.len(), |(next, _)| times.partition_point(|f| f < next));
            let last = until.min(times.partition_point(|f| *f <= t));
            for (k, at) in times.iter().enumerate().take(last).skip(first).rev() {
                if *at < dark_from && !(live && newest.is_none()) {
                    return Shown { frame: newest, wanted };
                }
                newest = newest.or(Some(k));
                if looks == MAX_LOOKS {
                    return Shown { frame: newest, wanted };
                }
                looks += 1;
                let verdict = if self.changing(*at) { blank(k) } else { Some(false) };
                match verdict {
                    Some(true) => {}
                    Some(false) if wanted.is_none() => return Shown { frame: Some(k), wanted },
                    // Shown meanwhile, so one the caller has decoded.
                    Some(false) => return Shown { frame: blank(k).map(|_| k).or(newest), wanted },
                    None => wanted = wanted.or(Some(k)),
                }
            }
            // An earlier fold's picture is no stand-in while this one's isn't known.
            if wanted.is_some() {
                break;
            }
        }
        Shown { frame: newest, wanted }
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

    const MS: u64 = 1_000_000;

    fn sign(ms: u64, moving: bool, on: bool) -> Sign {
        Sign { t: ms * MS, moving, on }
    }

    /// A settled answer.
    fn is(frame: impl Into<Option<usize>>) -> Shown {
        Shown { frame: frame.into(), wanted: None }
    }

    /// A fold open and shut as `fold-duo`'s pictures and track have it, with a frame each 100 ms
    /// for 12 s.
    fn folded() -> (Replay<D>, Vec<u64>) {
        let shown = [(33_333_333, D::Outer), (4_966_666_666, D::Inner), (9_066_666_666, D::Outer)];
        let moving = [(0, false), (4_000, true), (4_947, true), (6_000, false), (8_000, true), (9_500, false)];
        (Replay::new(shown, moving.map(|(ms, m)| sign(ms, m, true))), (0..120).map(|i| 33_333_333 + i * 100 * MS).collect())
    }

    #[test]
    fn each_glass_shows_its_newest_frame_and_none_before_its_first() {
        let (r, times) = folded();
        let at = |d, ms: u64| r.frame(d, ms * MS, &times, |_| Some(false));
        assert_eq!((at(D::Outer, 2_000), at(D::Inner, 2_000)), (is(19), is(None)), "the inner screen has shown nothing");
        assert_eq!((at(D::Inner, 7_000), at(D::Outer, 7_000)), (is(69), is(49)), "the cover keeps its last");
        assert_eq!((at(D::Outer, 11_000), at(D::Inner, 11_000)), (is(109), is(90)));
        let live = [0, 2_000, 7_000, 11_000].map(|ms| r.live(ms * MS, &times));
        assert_eq!(live, [D::Outer, D::Outer, D::Inner, D::Outer].map(Some));
        assert_eq!((at(D::Outer, 10), at(D::Inner, 10)), (is(0), is(None)), "before the first frame, the first");
    }

    /// The live display always has the video's newest frame, whether the video says when the
    /// displays swap or the track does, some ms before the new one's first frame.
    #[test]
    fn the_live_display_changes_with_its_first_frame() {
        let times: Vec<u64> = (0..180).map(|i| 33_333_333 + i * 1_000 * MS / 30).collect();
        for swaps in [[1_966_666_666, 5_066_666_666], [1_947_777_777, 5_050_000_000]] {
            let r = Replay::new([(0, D::Outer), (swaps[0], D::Inner), (swaps[1], D::Outer)], []);
            for t in (0..6_000).map(|ms| ms * MS) {
                let newest = times.partition_point(|f| *f <= t).saturating_sub(1);
                let live = r.live(t, &times).expect("a display");
                assert_eq!(r.frame(live, t, &times, |_| Some(false)), is(newest), "{swaps:?} at {t}");
            }
            assert_eq!(r.live(1_950 * MS, &times), Some(D::Outer), "no inner frame yet");
        }
    }

    /// A WebM's frame time is up to a millisecond before the picture's own: it is still the new
    /// display's first frame, never the old one's last.
    #[test]
    fn a_frame_rounded_to_before_the_swap_is_the_new_displays() {
        let r = Replay::new([(0, D::Outer), (1_966_666_666, D::Inner)], []);
        let times = [1_933_000_000, 1_966_000_000, 2_000_000_000];
        let at = |d, t| r.frame(d, t, &times, |_| Some(false));
        assert_eq!((at(D::Inner, 1_966_700_000), at(D::Outer, 1_966_700_000)), (is(1), is(0)));
        assert_eq!((r.live(1_965_900_000, &times), r.live(1_966_000_000, &times)), (Some(D::Outer), Some(D::Inner)));
    }

    /// Both screens black through the swap: each glass keeps the frame from before it.
    #[test]
    fn a_blank_frame_of_a_change_gives_way_to_the_one_before() {
        let (r, times) = folded();
        // Black from 4.4 s to 5.6 s.
        let blank = |i: usize| Some((44..=55).contains(&i));
        let at = |d, ms: u64| r.frame(d, ms * MS, &times, blank);
        assert_eq!((at(D::Outer, 4_800), at(D::Outer, 7_000)), (is(43), is(43)), "the cover, live and then not");
        assert_eq!(at(D::Inner, 5_300), is(52), "the inner screen has only blank ones: the newest");
        assert_eq!(at(D::Inner, 5_700), is(56));
    }

    /// A decoder that answers later: each ask names one frame to decode, there is a picture
    /// meanwhile, and decoding GOPs (ten frames here) settles it in a few asks on what a caller
    /// with every verdict gets.
    #[test]
    fn verdicts_that_come_later_settle_on_the_same_frame() {
        let (r, times) = folded();
        let black = |i: usize| (44..=55).contains(&i);
        let known = std::cell::RefCell::new(std::collections::BTreeMap::new());
        let ask = || r.frame(D::Outer, 7_000 * MS, &times, |i| known.borrow().get(&i).copied());
        assert_eq!(ask(), Shown { frame: Some(49), wanted: Some(49) }, "nothing known: its newest");
        known.borrow_mut().extend((47..50).map(|i| (i, true)));
        known.borrow_mut().insert(42, false);
        assert_eq!(ask(), Shown { frame: Some(42), wanted: Some(46) }, "the newest known to be lit, meanwhile");
        known.borrow_mut().clear();
        let mut decodes = 0;
        while let Some(k) = ask().wanted {
            let gop = k / 10 * 10;
            known.borrow_mut().extend((gop..gop + 10).map(|i| (i, black(i))));
            decodes += 1;
        }
        assert_eq!((ask(), decodes), (is(43), 1));
        // The live glass, blank so far in this stretch: not an earlier fold's picture meanwhile.
        let early = r.frame(D::Outer, 9_300 * MS, &times, |i| if i == 92 { Some(true) } else { None });
        assert_eq!(early, Shown { frame: Some(92), wanted: Some(91) });
    }

    /// A screen that was dark long before the fold is dark: only a change's blank frames are
    /// skipped.
    #[test]
    fn a_screen_dark_before_the_change_stays_dark() {
        let (r, times) = folded();
        // The swap at 4.97 s reaches 3 s back, to frame 19 at 1.93 s.
        assert_eq!(r.frame(D::Outer, 7_000 * MS, &times, |_| Some(true)), is(19));
        let still = Replay::new([(0, D::Outer)], [sign(0, false, true)]);
        assert_eq!(still.frame(D::Outer, 7_000 * MS, &times, |_| panic!("no change, no verdict")), is(69));
    }

    /// Asleep right after a fold, both glasses are dark, and awake again only the live one is lit.
    #[test]
    fn a_screen_that_is_off_is_dark() {
        let times: Vec<u64> = (0..100).map(|i| i * 100 * MS).collect();
        let signs =
            [sign(0, false, true), sign(4_000, true, true), sign(6_000, false, false), sign(6_500, false, false), sign(8_000, false, true)];
        let r = Replay::new([(0, D::Outer), (5_000 * MS, D::Inner)], signs);
        // What the video has while the screen is off is black.
        let blank = |i: usize| Some((60..80).contains(&i));
        let both = |ms: u64| [D::Inner, D::Outer].map(|d| r.frame(d, ms * MS, &times, blank));
        assert_eq!(both(5_900), [is(59), is(49)]);
        assert_eq!((both(6_000), both(7_900)), ([is(None); 2], [is(None); 2]));
        assert_eq!(both(8_100), [is(81), is(None)], "the cover went dark with the device");
        // A video with no frame since: the live screen came back as it was.
        let sparse = &times[..60];
        assert_eq!([D::Inner, D::Outer].map(|d| r.frame(d, 8_100 * MS, sparse, blank)), [is(59), is(None)]);
        // Black as it wakes: it doesn't go back to before it slept.
        let slow = |i: usize| Some(i >= 60);
        assert_eq!(r.frame(D::Inner, 8_100 * MS, &times, slow).frame, Some(79));
    }

    #[test]
    fn a_change_that_never_ends_is_bounded_and_so_are_the_looks() {
        let r = Replay::new([(0, D::Outer)], [sign(0, true, true)]);
        assert!(r.changing(17_900 * MS) && !r.changing(18_100 * MS), "{MAX_RUN} s and {HOLD_AFTER} after");
        let times: Vec<u64> = (0..1000).map(|i| i * 8 * MS).collect();
        let asked = std::cell::Cell::new(0);
        let all_blank = |_| {
            asked.set(asked.get() + 1);
            Some(true)
        };
        assert_eq!((r.frame(D::Outer, 7_992 * MS, &times, all_blank), asked.get()), (is(999), MAX_LOOKS));
        let nothing = Replay::<D>::new([], []);
        assert_eq!((nothing.live(5, &times), nothing.frame(D::Outer, 5, &times, |_| None)), (None, is(None)));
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
