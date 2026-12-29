//! Deciding when an iOS framebuffer has a new frame: the device's frame callback when it fires,
//! the surface seed when it doesn't. Pure over a [`Probe`], so it tests on every host with a fake
//! display; `IosSource` (macOS) supplies the real one.
//!
//! - Callbacks that fire come before the seed moves most of the time (measured on iOS 26.5 and
//!   27.2: 71 to 81% of them, up to 28 ms early). A callback whose seed hasn't moved is re-checked
//!   at [`RECHECK`] (1, 1, 2, 4, 8, 16 ms) so a late seed isn't a frame lost or an old one encoded.
//! - No callback registered, or callbacks that stop matching seed changes
//!   ([`Pacing::misses`] in a row), mean polling the seed at [`sim_core::pacing`]'s pace.
//! - `SIMEE_ENCODE_NO_CALLBACK=1` (a test switch, read once, when the first iOS capture source starts; see [`no_callback`]) makes
//!   `IosSource` register no frame callback at all, so a device whose runtime does fire them can
//!   run the polling path live. Unset, empty, `0`, `false`, `no` and `off` leave callbacks on.

use std::time::{Duration, Instant};

use sim_core::duo::{Screen, follow};
use sim_core::pacing::{Pacer, Pacing};

/// How long after a callback that saw no seed change to look again, in order (32 ms in all,
/// past the longest lag measured).
pub const RECHECK: [Duration; 6] = [
    Duration::from_millis(1),
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(4),
    Duration::from_millis(8),
    Duration::from_millis(16),
];

/// Whether a value of `SIMEE_ENCODE_NO_CALLBACK` turns frame callbacks off: anything set except
/// empty, `0`, `false`, `no` and `off` (case and surrounding blanks ignored).
pub fn parse_no_callback(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        !(v.is_empty() || ["0", "false", "no", "off"].iter().any(|f| v.eq_ignore_ascii_case(f)))
    })
}

/// Whether `SIMEE_ENCODE_NO_CALLBACK` asks the encoder to ignore frame callbacks. Read once, on
/// first use, so a stream's behavior can't change under it.
pub fn no_callback() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| parse_no_callback(std::env::var("SIMEE_ENCODE_NO_CALLBACK").ok().as_deref()))
}

/// What a [`SeedWatcher`] looks at.
pub trait Probe {
    /// The current time.
    fn now(&self) -> Instant;
    /// The surface's seed; `None` when the display has no surface.
    fn seed(&mut self) -> Option<u32>;
    /// Waits for a frame callback until `deadline`; its instant when one came.
    fn wait_signal(&mut self, deadline: Instant) -> Option<Instant>;
    /// Sleeps for `d`.
    fn pause(&mut self, d: Duration);
}

/// Which built-in screen of an iPhone Duo the pictures come from, and one seed over both: the lit
/// screen's ([`follow`]), through folds (#3055). The one not in use is black.
#[derive(Debug)]
pub struct LitSeed {
    shown: Screen,
    /// The outer and the inner surface's seed at the last look: which screen is lit is only worked
    /// out again when one of them moved (it reads pixels).
    seen: Option<(Option<u32>, Option<u32>)>,
    /// Moves with each new picture: the shown screen's seed, or a swap to the other.
    seed: u32,
}

impl Default for LitSeed {
    fn default() -> Self {
        LitSeed { shown: Screen::Outer, seen: None, seed: 0 }
    }
}

impl LitSeed {
    /// The screen shown at the last look.
    pub fn shown(&self) -> Screen {
        self.shown
    }

    /// One look at the surfaces' seeds (`None`: that screen has no surface); `lit` says which of the
    /// outer and the inner screen show anything. `None` when neither screen has a surface.
    pub fn look(&mut self, outer: Option<u32>, inner: Option<u32>, lit: impl FnOnce() -> (bool, bool)) -> Option<u32> {
        if outer.is_none() && inner.is_none() {
            return None;
        }
        let of = |screen: Screen, (outer, inner): (Option<u32>, Option<u32>)| if screen == Screen::Inner { inner } else { outer };
        let now = (outer, inner);
        if self.seen != Some(now) {
            let (outer_lit, inner_lit) = lit();
            let shown = follow(self.shown, outer_lit, inner_lit);
            let before = self.seen.and_then(|seen| of(self.shown, seen));
            if shown != self.shown || of(shown, now).is_some_and(|s| before != Some(s)) {
                self.seed = self.seed.wrapping_add(1);
            }
            self.shown = shown;
            self.seen = Some(now);
        }
        Some(self.seed)
    }
}

/// The display had a surface and has none now: the device went away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

/// Follows one display's frames.
pub struct SeedWatcher<P> {
    probe: P,
    pacer: Pacer,
    /// The seed at the last frame reported; `None` before the first.
    last: Option<u32>,
    seen_surface: bool,
    /// How long the pacer asked to wait before the next look.
    wait: Duration,
}

impl<P: Probe> SeedWatcher<P> {
    /// Watches `probe`; `callbacks` says whether a frame callback is registered (trusted until
    /// it misses). The first look reports the surface already on screen as a frame.
    pub fn new(probe: P, callbacks: bool, seen_surface: bool) -> Self {
        let now = probe.now();
        let pacer = Pacer::new(Pacing::FRAMEBUFFER, now);
        let pacer = if callbacks { pacer.announcing() } else { pacer };
        SeedWatcher { probe, pacer, last: None, seen_surface, wait: Duration::ZERO }
    }

    /// The probe, for what the caller reads off it.
    pub fn probe(&self) -> &P {
        &self.probe
    }

    /// Waits until `deadline` for a frame: the instant it was announced or seen, or `None` when
    /// the deadline came first.
    pub fn wait(&mut self, deadline: Instant) -> Result<Option<Instant>, Gone> {
        loop {
            let now = self.probe.now();
            let wake = (now + self.wait).min(deadline);
            let announced = self.probe.wait_signal(wake);
            let Some(mut seed) = self.probe.seed() else {
                if self.seen_surface {
                    return Err(Gone);
                }
                if announced.is_none() && self.probe.now() >= deadline {
                    return Ok(None);
                }
                self.wait = Pacing::FRAMEBUFFER.fast;
                continue;
            };
            self.seen_surface = true;
            let mut moved = self.last != Some(seed);
            let trusted = self.pacer.trusts_announcements();
            if announced.is_some() && !moved && trusted {
                for d in RECHECK {
                    self.probe.pause(d);
                    let Some(s) = self.probe.seed() else { return Err(Gone) };
                    if s != seed {
                        seed = s;
                        moved = true;
                        break;
                    }
                }
            }
            let now = self.probe.now();
            self.wait = self.pacer.polled(moved, announced.is_some(), now);
            // Untrusted, a callback that saw no change isn't a frame: the seed's move is.
            if moved || (announced.is_some() && trusted) {
                self.last = Some(seed);
                return Ok(Some(announced.unwrap_or(now)));
            }
            if now >= deadline {
                return Ok(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A display on virtual time: seeds that move at set times, callbacks at set times.
    struct Fake {
        t0: Instant,
        now: Rc<RefCell<Duration>>,
        /// (time, seed from then on)
        seeds: Vec<(Duration, u32)>,
        callbacks: Vec<Duration>,
        gone_at: Option<Duration>,
        next_cb: usize,
    }

    impl Fake {
        fn new(seeds: &[(u64, u32)], callbacks: &[u64]) -> Fake {
            Fake {
                t0: Instant::now(),
                now: Rc::default(),
                seeds: seeds.iter().map(|&(t, s)| (Duration::from_millis(t), s)).collect(),
                callbacks: callbacks.iter().map(|&t| Duration::from_millis(t)).collect(),
                gone_at: None,
                next_cb: 0,
            }
        }
        fn at(&self) -> Duration {
            *self.now.borrow()
        }
    }

    impl Probe for Fake {
        fn now(&self) -> Instant {
            self.t0 + self.at()
        }
        fn seed(&mut self) -> Option<u32> {
            let t = self.at();
            if self.gone_at.is_some_and(|g| t >= g) {
                return None;
            }
            Some(self.seeds.iter().rev().find(|(at, _)| *at <= t).map_or(0, |&(_, s)| s))
        }
        fn wait_signal(&mut self, deadline: Instant) -> Option<Instant> {
            let end = deadline.saturating_duration_since(self.t0);
            if let Some(&cb) = self.callbacks.get(self.next_cb).filter(|&&cb| cb <= end) {
                self.next_cb += 1;
                let t = cb.max(self.at());
                *self.now.borrow_mut() = t;
                return Some(self.t0 + t);
            }
            let t = end.max(self.at());
            *self.now.borrow_mut() = t;
            None
        }
        fn pause(&mut self, d: Duration) {
            *self.now.borrow_mut() += d;
        }
    }

    fn ms(t: &Instant, base: &Instant) -> u64 {
        t.duration_since(*base).as_millis() as u64
    }

    /// Frames `w` reports before `until` ms, as (ms, seed seen).
    fn frames(w: &mut SeedWatcher<Fake>, until: u64) -> Vec<u64> {
        let base = w.probe().t0;
        let mut out = vec![];
        loop {
            let deadline = base + Duration::from_millis(until);
            match w.wait(deadline).expect("the fake display stays") {
                Some(t) => out.push(ms(&t, &base)),
                None => return out,
            }
        }
    }

    #[test]
    fn a_duo_folded_open_moves_to_the_inner_screen_and_back() {
        let mut lit = LitSeed::default();
        let first = lit.look(Some(5), Some(5), || (true, false)).expect("a surface");
        assert_eq!(lit.shown(), Screen::Outer);
        let frame = lit.look(Some(6), Some(5), || (true, false)).expect("a surface");
        assert_ne!(frame, first, "a frame on the screen shown");
        // Mid-swap both are black: the outer one's black frame is still a picture of it.
        lit.look(Some(7), Some(5), || (false, false));
        assert_eq!(lit.shown(), Screen::Outer);
        let before = lit.look(Some(7), Some(5), || unreachable!("nothing moved, so no pixels are read")).expect("a surface");
        // The inner screen lights with the seed the outer one has: still a new picture.
        let opened = lit.look(Some(7), Some(7), || (false, true)).expect("a surface");
        assert_ne!(opened, before);
        assert_eq!(lit.shown(), Screen::Inner);
        assert_eq!(lit.look(Some(8), Some(7), || (false, true)), Some(opened), "a move of the dark screen is no picture");
        assert_ne!(lit.look(Some(9), Some(7), || (true, false)), Some(opened));
        assert_eq!(lit.shown(), Screen::Outer);
    }

    #[test]
    fn a_duo_is_gone_only_when_both_screens_are() {
        let mut lit = LitSeed::default();
        let seed = lit.look(Some(1), None, || (true, false));
        assert!(seed.is_some());
        assert_eq!(lit.look(None, Some(3), || (false, false)), seed, "the screen shown lost its surface, the other has one");
        assert_eq!(lit.look(None, None, || unreachable!()), None);
    }

    #[test]
    fn a_source_that_starts_unfolded_shows_the_inner_screen() {
        let mut lit = LitSeed::default();
        lit.look(Some(1), Some(1), || (false, true));
        assert_eq!(lit.shown(), Screen::Inner);
    }

    #[test]
    fn the_no_callback_switch_parses_like_a_flag() {
        for on in ["1", "true", "yes", "on", " 1 ", "anything"] {
            assert!(parse_no_callback(Some(on)), "{on:?}");
        }
        for off in ["", "0", "false", "FALSE", "no", "off", " Off "] {
            assert!(!parse_no_callback(Some(off)), "{off:?}");
        }
        assert!(!parse_no_callback(None));
    }

    #[test]
    fn no_callbacks_follows_seed_changes() {
        let f = Fake::new(&[(0, 1), (50, 2), (200, 3)], &[]);
        let mut w = SeedWatcher::new(f, false, true);
        let got = frames(&mut w, 400);
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got[0] == 0 && (50..=58).contains(&got[1]) && (200..=232).contains(&got[2]), "{got:?}");
    }

    #[test]
    fn a_callback_before_its_seed_gives_one_frame_not_a_missed_or_a_second_one() {
        // The seed moves 3 ms after the callback.
        let f = Fake::new(&[(0, 1), (103, 2)], &[100]);
        let mut w = SeedWatcher::new(f, true, true);
        let got = frames(&mut w, 300);
        assert_eq!(got, vec![0, 100], "{got:?}");
    }

    #[test]
    fn callbacks_with_a_seed_that_moved_give_a_frame_each() {
        let f = Fake::new(&[(0, 1), (10, 2), (20, 3)], &[10, 20]);
        let mut w = SeedWatcher::new(f, true, true);
        assert_eq!(frames(&mut w, 60), vec![0, 10, 20]);
    }

    #[test]
    fn a_still_screen_wakes_only_at_the_safety_interval() {
        let f = Fake::new(&[(0, 1)], &[]);
        let mut w = SeedWatcher::new(f, true, true);
        assert_eq!(frames(&mut w, 1000), vec![0]);
        // One look at the first frame, then the 100 ms safety polls.
        assert!(w.probe().at() >= Duration::from_millis(1000));
    }

    #[test]
    fn a_callback_that_never_sees_its_seed_still_gives_a_frame_after_the_rechecks() {
        let f = Fake::new(&[(0, 1)], &[100]);
        let mut w = SeedWatcher::new(f, true, true);
        let got = frames(&mut w, 300);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[1], 100);
    }

    #[test]
    fn callbacks_that_stop_matching_make_it_poll() {
        // Seed changes at 100, 200, 300, 400 with no callback at all: after 3 misses polling.
        let f = Fake::new(&[(0, 1), (100, 2), (200, 3), (300, 4), (400, 5)], &[]);
        let mut w = SeedWatcher::new(f, true, true);
        let got = frames(&mut w, 600);
        assert!(!w.pacer.trusts_announcements());
        assert_eq!(got.len(), 5, "{got:?}");
        // The change at 400 is seen within the polling pace, not the 100 ms safety poll.
        assert!(got[4] <= 400 + 32, "{got:?}");
    }

    #[test]
    fn an_untrusted_callback_before_its_seed_gives_one_frame() {
        // Three unannounced changes end trust; then a callback comes 3 ms before its seed.
        let f = Fake::new(&[(0, 1), (100, 2), (200, 3), (300, 4), (503, 5)], &[500]);
        let mut w = SeedWatcher::new(f, true, true);
        let got = frames(&mut w, 700);
        assert_eq!(got.len(), 5, "{got:?}");
        assert!(got[4] >= 503, "{got:?}");
    }

    #[test]
    fn a_vanished_surface_errors() {
        let mut f = Fake::new(&[(0, 1)], &[]);
        f.gone_at = Some(Duration::from_millis(50));
        let mut w = SeedWatcher::new(f, false, true);
        let base = w.probe().t0;
        assert!(w.wait(base + Duration::from_millis(500)).expect("the surface is there").is_some());
        assert_eq!(w.wait(base + Duration::from_millis(500)), Err(Gone));
    }

    #[test]
    fn no_surface_yet_is_not_gone() {
        let mut f = Fake::new(&[(60, 1)], &[]);
        f.gone_at = Some(Duration::ZERO);
        let mut w = SeedWatcher::new(f, false, false);
        let base = w.probe().t0;
        assert_eq!(w.wait(base + Duration::from_millis(100)), Ok(None));
    }

    #[test]
    fn the_recheck_schedule_covers_the_longest_lag_measured() {
        assert!(RECHECK.iter().sum::<Duration>() >= Duration::from_millis(28));
    }
}
