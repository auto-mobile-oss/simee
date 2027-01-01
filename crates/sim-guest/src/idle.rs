//! Waiting for a still screen (`wait_idle`, #114): returns once no frame has changed the picture
//! for a quiet period, or fails at a timeout.
//!
//! The frame clock is the surface's seed, read when the device presents a frame (the damage
//! callback) or on a short poll. On iOS 27.2 the seed moves only with a new picture (60-65 times a
//! second under a swipe, never on a still screen), so a still seed is a still screen and nothing
//! is read but the seed. On iOS 26.5 the seed and the callback tick 10 times a second whether or
//! not anything changed, so a moved seed alone proves nothing: the contents are hashed (at most
//! every [`HASH_EVERY`]) and only a new hash counts as a change, dated at the seed change before
//! it. A still screen there is still within one tick (100 ms) of going still.
//!
//! Android (#2448) has no frame callback to wake on: [`Counted`] reads a frame counter on a short
//! poll (emu's console `frames`, the count of frames the guest posted; or, on the stock path, the
//! foreground app's `Total frames rendered` from `dumpsys gfxinfo`). A counter moves only with a
//! new frame, as iOS 27.2's seed does, so nothing is hashed: [`COUNTED`] is the hash interval
//! that goes with it.
//!
//! An input simee sent just before the wait (#2738) is answered by the device late: on iOS a tap's
//! first frame comes 90-125 ms after it and Home's 235-350 ms, so a quiet window that starts at
//! once can end before the device has drawn anything, and the caller reads the old screen.
//! [`wait_idle_after`] takes the input's time and also requires a picture change after it, at
//! most [`FIRST_FRAME_CAP`] after the input ([`first_frame_deadline`]): an input that changes
//! nothing costs the rest of the cap, never more.

use std::time::{Duration, Instant};

/// The least time between two content hashes while the seed keeps moving: an animation on a
/// runtime with an honest seed costs a hash this often, not one a frame.
pub const HASH_EVERY: Duration = Duration::from_millis(50);

/// A display as the wait reads it.
pub trait Probe {
    /// The surface's seed now (cheap: no pixels).
    fn seed(&mut self) -> Result<u32, String>;
    /// The contents' hash and the seed they were read at (one lock).
    fn hash(&mut self) -> Result<(u32, u64), String>;
    /// Blocks until the device presents a frame or `at_most` passes.
    fn wait(&mut self, at_most: Duration);
    /// The time now.
    fn now(&self) -> Instant;
    /// Why the wait should end now, if it should: the call was canceled, or the device went
    /// away (its frozen surface would read as a still screen).
    fn stop(&mut self) -> Option<String>;
}

/// A wait that ended on a still screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Still {
    /// From the start of the wait until it saw the screen still for the quiet period.
    pub waited: Duration,
    /// Seed changes seen.
    pub frames: u64,
    /// Content hashes taken (the first is the baseline).
    pub hashes: u64,
    /// Whether the wait waited for an input's first frame, and when that frame came.
    pub first_frame: FirstFrame,
}

/// An input's first frame as [`wait_idle_after`] saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstFrame {
    /// No input recent enough to wait for (or the caller opted out).
    NotAwaited,
    /// The first picture change, this long after the input.
    After(Duration),
    /// No picture changed between the input and the cap (or the timeout): the input changed
    /// nothing on screen, or drew before the wait began.
    Missed,
}

/// The longest [`wait_idle_after`] waits, from the input, for the input's first frame: above the
/// slowest seen (Home on iOS 27.2, 235-350 ms; #2738).
pub const FIRST_FRAME_CAP: Duration = Duration::from_millis(500);

/// Until when a wait starting `now` must wait for the first frame of an input sent at `input`:
/// `None` when there was no input, or it is `cap` or more in the past.
pub fn first_frame_deadline(input: Option<Instant>, now: Instant, cap: Duration) -> Option<Instant> {
    input.map(|at| at + cap).filter(|deadline| *deadline > now)
}

/// Waits until the screen has been still for `quiet`, at most `timeout`; fails, saying so, when
/// it kept changing.
pub fn wait_idle(probe: &mut impl Probe, quiet: Duration, timeout: Duration, hash_every: Duration) -> Result<Still, String> {
    wait_idle_after(probe, quiet, timeout, hash_every, None)
}

/// [`wait_idle`] after an input sent at `input`: while the input is under [`FIRST_FRAME_CAP`] old,
/// a still screen counts only once the picture has changed since the wait began (the input's
/// first frame), or the cap (or the timeout) has passed. The quiet window runs meanwhile, so a
/// first frame that never comes costs the cap, not the cap and a window.
pub fn wait_idle_after(
    probe: &mut impl Probe,
    quiet: Duration,
    timeout: Duration,
    hash_every: Duration,
    input: Option<Instant>,
) -> Result<Still, String> {
    let start = probe.now();
    // Waiting for the input's first frame ends at the cap or the timeout, whichever is first.
    let deadline = first_frame_deadline(input, start, FIRST_FRAME_CAP).map(|d| d.min(start + timeout));
    let mut first_change: Option<Instant> = None;
    let (mut seed, mut hash) = probe.hash()?;
    // The picture is known from the first read, which may itself have taken a while: the quiet
    // window starts after it, and a later read always comes before the wait can end.
    let first = probe.now();
    let (mut frames, mut hashes) = (0u64, 1u64);
    // When the picture last changed (as far as is known), when the seed last moved, and whether it
    // moved since the last hash.
    let (mut still_since, mut moved_at, mut dirty, mut hashed_at) = (first, first, false, first);
    loop {
        let now = probe.now();
        if dirty && now.duration_since(hashed_at) >= hash_every {
            let (at, h) = probe.hash()?;
            (hashes, hashed_at, dirty) = (hashes + 1, now, false);
            if at != seed {
                // It moved again after the last read: the hashed picture is this late.
                (seed, moved_at, frames) = (at, now, frames + 1);
            }
            if h != hash {
                (hash, still_since) = (h, moved_at);
                first_change.get_or_insert(moved_at);
            }
        }
        // Still waiting for the input's first frame: no change yet and the deadline ahead.
        let awaiting = deadline.filter(|d| first_change.is_none() && now < *d);
        if !dirty && awaiting.is_none() && now.duration_since(still_since) >= quiet {
            let first_frame = match (input, deadline, first_change) {
                (Some(at), Some(_), Some(changed)) => FirstFrame::After(changed.saturating_duration_since(at)),
                (_, Some(_), None) => FirstFrame::Missed,
                _ => FirstFrame::NotAwaited,
            };
            return Ok(Still { waited: now.duration_since(start), frames, hashes, first_frame });
        }
        if now.duration_since(start) >= timeout {
            return Err(format!(
                "the screen kept changing: not still for {} ms within {} ms ({frames} frames, still for the last {} ms)",
                quiet.as_millis(),
                timeout.as_millis(),
                now.duration_since(still_since).as_millis()
            ));
        }
        // Look again when the next hash is due (the seed moved), else when the quiet period
        // would end, unless a frame comes first.
        let until = if dirty { hashed_at + hash_every } else { (still_since + quiet).max(awaiting.unwrap_or(start)) }.min(start + timeout);
        probe.wait(until.saturating_duration_since(now));
        if let Some(why) = probe.stop() {
            return Err(why);
        }
        let at = probe.seed()?;
        if at != seed {
            (seed, moved_at, dirty, frames) = (at, probe.now(), true, frames + 1);
        }
    }
}

/// The hash interval for a [`Counted`] probe: a counter is honest, so its "hash" is the count
/// itself and costs no read.
pub const COUNTED: Duration = Duration::ZERO;

/// Where a [`Counted`] probe gets the time and sleeps between reads: the host's clock, or a test's.
pub trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&mut self, d: Duration);
}

/// The host's monotonic clock and `thread::sleep`.
pub struct HostClock;

impl Clock for HostClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// A count as a [`Probe`] seed: mixed, so a change in any bit moves it (but for a 1 in 2^32
/// chance), and no two fields packed in a count cancel out.
fn fold(n: u64) -> u32 {
    (n.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as u32
}

/// The stock path's count (`dumpsys gfxinfo`, #2622) made honest about what a bare count can't
/// say: an app with no frame report (its process is gone, or it hasn't drawn yet, as right after
/// `launch`) and a different app coming to the front are both activity, not a still screen. Each
/// moves an epoch kept in the count's high half, so the wait sees a change and restarts its quiet
/// period; a report that never appears runs the wait to its timeout.
#[derive(Debug, Default)]
pub struct StockCount {
    epoch: u32,
    missing: bool,
}

impl StockCount {
    /// Another app is being counted now.
    pub fn switched(&mut self) {
        self.epoch += 1;
    }

    /// The count to hand [`Counted`] for one read: `frames` is the app's total, `None` with no
    /// report. A missing report moves it on every read; the report appearing moves it once.
    pub fn count(&mut self, frames: Option<u64>) -> u64 {
        match frames {
            None => {
                (self.epoch, self.missing) = (self.epoch + 1, true);
                u64::from(self.epoch) << 32
            }
            Some(n) => {
                if std::mem::take(&mut self.missing) {
                    self.epoch += 1;
                }
                u64::from(self.epoch) << 32 | (n & 0xFFFF_FFFF)
            }
        }
    }

    /// Whether the last read found no frame report.
    pub fn missing(&self) -> bool {
        self.missing
    }
}

/// A display read as a frame counter on a poll of `every` (Android, #2448): `read` gives the
/// count of frames presented so far, `stop` why the wait should end (canceled, device gone).
/// Pass [`COUNTED`] as [`wait_idle`]'s `hash_every`.
pub struct Counted<R, S, C> {
    read: R,
    stop: S,
    clock: C,
    every: Duration,
    last: Option<u64>,
    /// Counter reads made.
    pub reads: u64,
}

impl<R, S, C> Counted<R, S, C>
where
    R: FnMut() -> Result<u64, String>,
    S: FnMut() -> Option<String>,
    C: Clock,
{
    pub fn new(read: R, stop: S, clock: C, every: Duration) -> Self {
        Self { read, stop, clock, every, last: None, reads: 0 }
    }

    fn read(&mut self) -> Result<u64, String> {
        let n = (self.read)()?;
        (self.last, self.reads) = (Some(n), self.reads + 1);
        Ok(n)
    }
}

impl<R, S, C> Probe for Counted<R, S, C>
where
    R: FnMut() -> Result<u64, String>,
    S: FnMut() -> Option<String>,
    C: Clock,
{
    fn seed(&mut self) -> Result<u32, String> {
        // Compared only for equality: fold the high half in, where a [`StockCount`] keeps its epoch.
        self.read().map(fold)
    }
    fn hash(&mut self) -> Result<(u32, u64), String> {
        let n = match self.last {
            Some(n) => n,
            None => self.read()?,
        };
        Ok((fold(n), n))
    }
    fn wait(&mut self, at_most: Duration) {
        self.clock.sleep(at_most.min(self.every));
    }
    fn now(&self) -> Instant {
        self.clock.now()
    }
    fn stop(&mut self) -> Option<String> {
        (self.stop)()
    }
}

/// A wait that ended on a calm app ([`wait_calm`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Calm {
    /// From the start of the wait until the app had been calm for the hold.
    pub waited: Duration,
    /// Frame reports read.
    pub polls: u64,
}

/// The time under which a setup step that fails is blamed on the wait having run out, not on adb:
/// an adb `dumpsys` takes tens of ms, so a step given less fails as a timeout.
pub const MIN_READ: Duration = Duration::from_millis(50);

/// The least allowance a read that never answered must have been given to be called hung, when no
/// read has finished yet: a `dumpsys gfxinfo` takes 50 to 180 ms (measured on the stock emulator in
/// #4653), so a read given a second or more and still not done is stuck, not slow. Below it the
/// read can't be told from the wait running out.
pub const HUNG_FLOOR: Duration = Duration::from_secs(1);
/// With reads finished, a read not done after more than this many times the longest of them
/// (and over [`HUNG_FLOOR`]) hung: reads vary by a few times, not by a factor of this size.
pub const HUNG_FACTOR: u32 = 4;

/// Why a [`wait_calm`] read failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The read didn't finish within the allowance [`wait_calm`] gave it (what was left of the
    /// wait). [`wait_calm`] tells a hang from the wait running out by how much time the read had
    /// ([`HUNG_FLOOR`], [`HUNG_FACTOR`]).
    CutShort,
    /// The read failed on its own (adb gone, a refused shell): reported as it is.
    Failed(String),
}

/// `wait_idle`'s jank criterion (#4477): polls `read` every `every` and returns once it has said
/// calm for `hold` running, or fails at `timeout`. `read` is told how much of the wait is left, and answers whether the app's frame report
/// is calm (a failure that is only its allowance running out is [`ReadError::CutShort`]) ([`sim_core::frames::JankCriterion`]); `None` is no report yet (not drawn), which is not
/// calm. `stop` says why to end early (canceled). The poll interval is a floor: each read is an
/// adb shell and takes as long as it takes.
pub fn wait_calm<R, S>(
    mut read: R,
    mut stop: S,
    clock: &mut impl Clock,
    every: Duration,
    hold: Duration,
    timeout: Duration,
) -> Result<Calm, String>
where
    R: FnMut(Duration) -> Result<Option<bool>, ReadError>,
    S: FnMut() -> Option<String>,
{
    let start = clock.now();
    // As AutoMobile: the hold counts from the start of the wait or the last poll that wasn't calm.
    let (mut calm_since, mut polls, mut reported) = (start, 0u64, false);
    let ran_out = |reported: bool| {
        if reported {
            format!("the app kept janking: its frame report was never calm for {} ms within {} ms", hold.as_millis(), timeout.as_millis())
        } else {
            format!("the app has no frame report after {} ms: it isn't running or hasn't drawn yet", timeout.as_millis())
        }
    };
    // The longest read that finished: reads run back to back and each gets what is left of the
    // wait, so on a janking app the last one is normally cut by the wait's end, and that is the
    // ordinary end (#4653). A read cut short that had far more time than any read needs hung
    // (#4679): given over `HUNG_FACTOR` times the longest finished read, and over `HUNG_FLOOR`
    // (which also covers a first read, with none finished). Nothing between can be told apart.
    let mut longest = Duration::ZERO;
    let cut_short = |polls: u64, left: Duration| {
        let before = if polls == 0 { "no read had finished before it".to_owned() } else { format!("{polls} reads had finished before it") };
        format!(
            "the read of the app's frame report didn't finish within {} ms ({before}; the wait is {} ms)",
            left.as_millis(),
            timeout.as_millis()
        )
    };
    loop {
        if let Some(why) = stop() {
            return Err(why);
        }
        // What is left of the wait: the most one read may take (a read at the deadline gets 1 ms).
        let left = timeout.saturating_sub(clock.now().saturating_duration_since(start)).max(Duration::from_millis(1));
        let began = clock.now();
        let seen = match read(left) {
            Ok(seen) => {
                longest = longest.max(clock.now().saturating_duration_since(began));
                seen
            }
            // A read that ran into the wait's end is the wait running out, not adb's "timed out
            // after 92ms"; one that had far more time than reads need didn't finish.
            Err(ReadError::CutShort) if left > HUNG_FLOOR.max(longest * HUNG_FACTOR) => return Err(cut_short(polls, left)),
            Err(ReadError::CutShort) => return Err(ran_out(reported)),
            Err(ReadError::Failed(e)) => return Err(e),
        };
        polls += 1;
        let now = clock.now();
        reported |= seen.is_some();
        match seen {
            Some(true) => {
                if now.saturating_duration_since(calm_since) >= hold {
                    return Ok(Calm { waited: now.saturating_duration_since(start), polls });
                }
            }
            _ => calm_since = now,
        }
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= timeout {
            return Err(ran_out(reported));
        }
        clock.sleep(every.min(timeout - elapsed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUIET: Duration = Duration::from_millis(300);
    const TIMEOUT: Duration = Duration::from_secs(2);
    const FRAME: Duration = Duration::from_micros(16_667);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A device on a fake clock: each event moves the seed at its time, and changes the picture
    /// when its flag is set.
    struct Fake {
        start: Instant,
        at: Duration,
        events: Vec<(Duration, bool)>,
        seed_reads: u64,
        /// The time (from the start) from which `stop` says why.
        stop_at: Option<Duration>,
    }

    impl Fake {
        fn new(events: Vec<(Duration, bool)>) -> Self {
            Self { start: Instant::now(), at: Duration::ZERO, events, seed_reads: 0, stop_at: None }
        }

        /// Frames every `every` from `from` until `until`, changing the picture or not.
        fn frames(from: Duration, until: Duration, every: Duration, changes: bool) -> Vec<(Duration, bool)> {
            std::iter::successors(Some(from), |t| Some(*t + every)).take_while(|t| *t < until).map(|t| (t, changes)).collect()
        }

        fn past(&self) -> impl Iterator<Item = &(Duration, bool)> {
            self.events.iter().filter(|(t, _)| *t <= self.at)
        }
    }

    impl Probe for Fake {
        fn seed(&mut self) -> Result<u32, String> {
            self.seed_reads += 1;
            Ok(self.past().count() as u32)
        }
        fn hash(&mut self) -> Result<(u32, u64), String> {
            Ok((self.past().count() as u32, self.past().filter(|(_, c)| *c).count() as u64))
        }
        fn wait(&mut self, at_most: Duration) {
            let next = self.events.iter().map(|(t, _)| *t).filter(|t| *t > self.at).min();
            self.at = next.filter(|t| *t <= self.at + at_most).unwrap_or(self.at + at_most);
        }
        fn now(&self) -> Instant {
            self.start + self.at
        }
        fn stop(&mut self) -> Option<String> {
            self.stop_at.filter(|t| self.at >= *t).map(|_| "canceled".to_owned())
        }
    }

    fn wait(fake: &mut Fake) -> Result<Still, String> {
        wait_idle(fake, QUIET, TIMEOUT, HASH_EVERY)
    }

    #[test]
    fn a_still_screen_is_idle_after_the_quiet_period_reading_only_the_seed() {
        let mut fake = Fake::new(Vec::new());
        let still = wait(&mut fake).expect("idle");
        assert_eq!(still, Still { waited: QUIET, frames: 0, hashes: 1, first_frame: FirstFrame::NotAwaited });
        assert!(fake.seed_reads <= 2, "no polling while nothing is presented: {}", fake.seed_reads);
    }

    #[test]
    fn an_animation_is_idle_within_a_frame_of_its_last_frame_plus_quiet() {
        let mut fake = Fake::new(Fake::frames(ms(0), ms(500), FRAME, true));
        let last = fake.events.last().expect("frames").0;
        let still = wait(&mut fake).expect("idle");
        assert!(still.waited >= last + QUIET && still.waited <= last + QUIET + FRAME, "{still:?} after a last frame at {last:?}");
        assert!(still.hashes <= 1 + 500 / 50 + 1, "hashed at most every 50 ms, not every frame: {}", still.hashes);
    }

    #[test]
    fn a_screen_that_keeps_changing_times_out() {
        let mut fake = Fake::new(Fake::frames(ms(0), ms(10_000), FRAME, true));
        let e = wait(&mut fake).expect_err("busy");
        assert!(e.contains("kept changing"), "{e}");
        assert_eq!(fake.now() - fake.start, TIMEOUT, "gives up at the timeout, not before or long after");
    }

    #[test]
    fn a_seed_ticking_on_a_still_screen_is_idle_by_its_hash() {
        // iOS 26.5: the seed and the callback tick 10 times a second, moving or not.
        let mut fake = Fake::new(Fake::frames(ms(100), ms(10_000), ms(100), false));
        let still = wait(&mut fake).expect("idle");
        assert!(still.waited >= QUIET && still.waited <= QUIET + ms(100), "{still:?}");
    }

    #[test]
    fn a_ticking_seed_is_idle_within_a_tick_of_the_picture_going_still() {
        let mut events = Fake::frames(ms(100), ms(10_000), ms(100), false);
        events.iter_mut().filter(|(t, _)| *t <= ms(400)).for_each(|(_, c)| *c = true);
        let mut fake = Fake::new(events);
        let still = wait(&mut fake).expect("idle");
        assert!(still.waited >= ms(400) + QUIET && still.waited <= ms(400) + QUIET + ms(100), "{still:?}");
    }

    #[test]
    fn a_frame_with_no_change_after_a_change_does_not_hide_it() {
        // A change at 250 ms, then seed-only ticks: still since 250 ms, not since the last tick.
        let mut fake = Fake::new(vec![(ms(250), true), (ms(260), false), (ms(270), false)]);
        let still = wait(&mut fake).expect("idle");
        assert_eq!(still.waited, ms(250) + QUIET, "still since the change at 250 ms, not the last tick at 270 ms: {still:?}");
    }

    #[test]
    fn a_canceled_or_stopped_wait_ends_with_why_not_at_the_timeout() {
        let mut fake = Fake::new(Fake::frames(ms(0), ms(10_000), FRAME, true));
        fake.stop_at = Some(ms(100));
        let e = wait(&mut fake).expect_err("stopped");
        assert_eq!(e, "canceled");
        assert!(fake.now() - fake.start < ms(200), "stops at the first look after the signal, not at the timeout");
    }

    /// Waits on `fake` after an input sent `before` the wait began.
    fn after_input(fake: &mut Fake, quiet: Duration, timeout: Duration, before: Duration) -> Result<Still, String> {
        let input = fake.start.checked_sub(before).expect("an instant before the start");
        wait_idle_after(fake, quiet, timeout, HASH_EVERY, Some(input))
    }

    #[test]
    fn an_input_whose_first_frame_comes_after_the_quiet_period_is_waited_for() {
        // Home on iOS 27.2 (#2738): its first frame 350 ms after the press, after a 300 ms window.
        let mut fake = Fake::new(vec![(ms(350), true)]);
        let still = after_input(&mut fake, QUIET, TIMEOUT, Duration::ZERO).expect("idle");
        assert_eq!(still.waited, ms(350) + QUIET, "{still:?}");
        assert_eq!(still.first_frame, FirstFrame::After(ms(350)));
        assert_eq!(still.frames, 1);
    }

    #[test]
    fn the_first_frame_is_timed_from_the_input_not_the_wait() {
        let mut fake = Fake::new(vec![(ms(200), true), (ms(220), true)]);
        let still = after_input(&mut fake, QUIET, TIMEOUT, ms(40)).expect("idle");
        assert_eq!(still.first_frame, FirstFrame::After(ms(240)), "{still:?}");
        assert_eq!(still.waited, ms(220) + QUIET);
    }

    #[test]
    fn an_input_that_never_draws_costs_the_cap_not_the_cap_and_a_window() {
        let mut fake = Fake::new(Vec::new());
        let still = after_input(&mut fake, QUIET, TIMEOUT, Duration::ZERO).expect("idle");
        assert_eq!(still, Still { waited: FIRST_FRAME_CAP, frames: 0, hashes: 1, first_frame: FirstFrame::Missed });
        // An input already 400 ms old leaves 100 ms of the cap: the window is the longer.
        let mut fake = Fake::new(Vec::new());
        let still = after_input(&mut fake, QUIET, TIMEOUT, ms(400)).expect("idle");
        assert_eq!((still.waited, still.first_frame), (QUIET, FirstFrame::Missed));
    }

    #[test]
    fn an_input_older_than_the_cap_or_none_waits_the_window_alone() {
        for before in [FIRST_FRAME_CAP, ms(2000)] {
            let mut fake = Fake::new(Vec::new());
            let still = after_input(&mut fake, QUIET, TIMEOUT, before).expect("idle");
            assert_eq!((still.waited, still.first_frame), (QUIET, FirstFrame::NotAwaited), "input {before:?} before");
        }
        let now = Instant::now();
        assert_eq!(first_frame_deadline(None, now, FIRST_FRAME_CAP), None);
        assert_eq!(first_frame_deadline(Some(now), now, FIRST_FRAME_CAP), Some(now + FIRST_FRAME_CAP));
        assert_eq!(first_frame_deadline(now.checked_sub(FIRST_FRAME_CAP), now, FIRST_FRAME_CAP), None);
    }

    #[test]
    fn a_timeout_shorter_than_the_cap_ends_the_first_frame_wait_on_a_still_screen() {
        let mut fake = Fake::new(Vec::new());
        let still = after_input(&mut fake, ms(40), ms(100), Duration::ZERO).expect("still, not 'kept changing'");
        assert_eq!((still.waited, still.first_frame), (ms(100), FirstFrame::Missed));
    }

    #[test]
    fn a_seed_tick_with_no_change_is_not_the_input_s_first_frame() {
        // iOS 26.5: the seed ticks every 100 ms on a still screen; the input's picture lands at 420 ms.
        let mut events = Fake::frames(ms(100), ms(10_000), ms(100), false);
        events.push((ms(420), true));
        events.sort_by_key(|e| e.0);
        let mut fake = Fake::new(events);
        let still = after_input(&mut fake, QUIET, TIMEOUT, Duration::ZERO).expect("idle");
        assert!(matches!(still.first_frame, FirstFrame::After(t) if t >= ms(420) && t <= ms(420) + HASH_EVERY), "{still:?}");
        assert!(still.waited >= ms(420) + QUIET, "{still:?}");
    }

    #[test]
    fn a_first_frame_already_on_screen_with_more_coming_waits_as_before() {
        // An animation running when the wait starts: its frames are the change; the window follows
        // its last frame exactly as without an input.
        let events = Fake::frames(ms(0), ms(500), FRAME, true);
        let (mut a, mut b) = (Fake::new(events.clone()), Fake::new(events));
        let with = after_input(&mut a, QUIET, TIMEOUT, ms(50)).expect("idle");
        let without = wait(&mut b).expect("idle");
        assert_eq!(with.waited, without.waited);
        assert!(matches!(with.first_frame, FirstFrame::After(_)));
    }

    /// A counter's timeline recorded off a device: `<ms since the first read> <count>` per line,
    /// `#` comments.
    fn timeline(text: &str) -> Vec<(Duration, u64)> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| {
                let (t, n) = l.split_once(' ').expect("two fields");
                (Duration::from_secs_f64(t.parse::<f64>().expect("ms") / 1000.0), n.trim().parse().expect("count"))
            })
            .collect()
    }

    /// A clock that moves only when slept on.
    struct Virtual(std::rc::Rc<std::cell::Cell<Duration>>, Instant);

    impl Clock for Virtual {
        fn now(&self) -> Instant {
            self.1 + self.0.get()
        }
        fn sleep(&mut self, d: Duration) {
            self.0.set(self.0.get() + d);
        }
    }

    /// Waits on a recorded timeline, polled every `every` (a read sees the last sample at or
    /// before it; the poll's own cost is left out): the result and the reads made.
    fn replay(samples: &[(Duration, u64)], quiet: Duration, every: Duration) -> (Result<Still, String>, u64) {
        let at = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let clock = Virtual(at.clone(), Instant::now());
        let read = || Ok(samples.iter().take_while(|(t, _)| *t <= at.get()).last().map_or(samples[0].1, |s| s.1));
        let mut probe = Counted::new(read, || None, clock, every);
        let r = wait_idle(&mut probe, quiet, Duration::from_secs(10), COUNTED);
        (r, probe.reads)
    }

    /// The last time the count changed in `samples`.
    fn last_change(samples: &[(Duration, u64)]) -> Duration {
        samples.windows(2).rev().find(|w| w[0].1 != w[1].1).map(|w| w[1].0).unwrap_or_default()
    }

    const POLL: Duration = Duration::from_millis(16);

    #[test]
    fn a_recorded_still_android_screen_is_idle_after_the_quiet_period() {
        let still = timeline(include_str!("../testdata/idle-emu-frames-still-api36.txt"));
        let (r, reads) = replay(&still, QUIET, POLL);
        let r = r.expect("idle");
        assert_eq!(r.frames, 0, "{r:?}");
        assert!(r.waited >= QUIET && r.waited < QUIET + POLL, "{r:?}");
        assert!(reads <= 2 + QUIET.as_millis() as u64 / 16, "one read a poll: {reads}");
    }

    #[test]
    fn a_recorded_android_fling_is_idle_a_quiet_period_after_its_last_frame() {
        for (name, text, every) in [
            ("emu frames", include_str!("../testdata/idle-emu-frames-fling-api36.txt"), POLL),
            ("gfxinfo", include_str!("../testdata/idle-gfxinfo-fling-api36.txt"), Duration::from_millis(60)),
        ] {
            let samples = timeline(text);
            let last = last_change(&samples);
            assert!(last > Duration::from_millis(300), "{name}: the recording animates for a while");
            let (r, _) = replay(&samples, QUIET, every);
            let r = r.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(r.frames > 5, "{name}: saw the fling: {r:?}");
            // The change is seen at the first read after it: within a poll (plus the sample gap).
            let gap = samples.windows(2).map(|w| w[1].0 - w[0].0).max().unwrap_or_default();
            assert!(r.waited >= last + QUIET && r.waited <= last + QUIET + every + gap, "{name}: {r:?} after a last frame at {last:?}");
        }
    }

    #[test]
    fn a_recorded_fling_with_a_quiet_period_longer_than_it_still_waits_it_out() {
        let samples = timeline(include_str!("../testdata/idle-emu-frames-fling-api36.txt"));
        let quiet = Duration::from_millis(1000);
        let (r, _) = replay(&samples, quiet, POLL);
        assert!(r.expect("idle").waited >= last_change(&samples) + quiet);
    }

    #[test]
    fn a_missing_report_or_a_switched_app_is_activity_not_stillness() {
        let at = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let clock = Virtual(at.clone(), Instant::now());
        let mut stock = StockCount::default();
        // No report for the first 500 ms, then a still app at 7 frames.
        let read = || Ok(stock.count((at.get() >= ms(500)).then_some(7)));
        let mut probe = Counted::new(read, || None, clock, POLL);
        let still = wait_idle(&mut probe, QUIET, Duration::from_secs(5), COUNTED).expect("idle once it has drawn");
        assert!(still.waited >= ms(500) + QUIET && still.waited < ms(500) + QUIET + ms(50), "{still:?}");

        // Never drawn: the wait runs to its timeout and the count says why.
        let at = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let mut stock = StockCount::default();
        let mut probe = Counted::new(|| Ok(stock.count(None)), || None, Virtual(at, Instant::now()), POLL);
        assert!(wait_idle(&mut probe, QUIET, TIMEOUT, COUNTED).expect_err("never drawn").contains("kept changing"));
        drop(probe);
        assert!(stock.missing());

        // A different app in front restarts the quiet period even at an equal count.
        let at = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let mut stock = StockCount::default();
        let switch = ms(200);
        let read = || {
            if at.get() == switch {
                stock.switched();
            }
            Ok(stock.count(Some(7)))
        };
        let mut probe = Counted::new(read, || None, Virtual(at.clone(), Instant::now()), ms(200));
        let still = wait_idle(&mut probe, QUIET, TIMEOUT, COUNTED).expect("idle");
        assert!(still.waited >= switch + QUIET, "{still:?}");
    }

    #[test]
    fn a_first_read_as_slow_as_the_quiet_period_does_not_end_the_wait_alone() {
        let at = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let mut stock = StockCount::default();
        // Each read costs a whole quiet period; no report until the third, then it stays at 3.
        let mut reads = 0;
        let read = || {
            at.set(at.get() + QUIET);
            reads += 1;
            Ok(stock.count((reads >= 3).then_some(3)))
        };
        let mut probe = Counted::new(read, || None, Virtual(at.clone(), Instant::now()), POLL);
        let still = wait_idle(&mut probe, QUIET, Duration::from_secs(10), COUNTED).expect("idle");
        let reads = probe.reads;
        assert!(reads >= 4, "two reads with a report before it is still: {reads} reads, {still:?}");
        assert!(still.frames >= 1, "the report appearing was seen: {still:?}");

        // A report that was there at once is read twice too, not once.
        let at = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let read = || {
            at.set(at.get() + QUIET);
            Ok(7)
        };
        let mut probe = Counted::new(read, || None, Virtual(at.clone(), Instant::now()), POLL);
        wait_idle(&mut probe, QUIET, Duration::from_secs(10), COUNTED).expect("idle");
        assert!(probe.reads >= 2, "{}", probe.reads);
    }

    #[test]
    fn a_missed_read_then_a_first_report_never_reads_as_the_count_before() {
        // Whatever the counts, each step to a new generation gives a new value and a new seed.
        let mut stock = StockCount::default();
        let before = stock.count(Some(3));
        let missed = stock.count(None);
        let after = stock.count(Some(3));
        assert!(before != missed && missed != after && before != after, "{before} {missed} {after}");
        assert!(fold(before) != fold(after));
        stock.switched();
        assert_ne!(stock.count(Some(3)), after);
    }

    #[test]
    fn a_counted_probe_reads_no_more_than_once_a_poll_and_stops_when_told() {
        let at = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let clock = Virtual(at.clone(), Instant::now());
        // Always moving: only `stop` (or the timeout) ends it.
        let mut n = 0;
        let read = || {
            n += 1;
            Ok(n)
        };
        let stop = || (at.get() >= ms(200)).then(|| "device went away".to_owned());
        let mut probe = Counted::new(read, stop, clock, POLL);
        assert_eq!(wait_idle(&mut probe, QUIET, TIMEOUT, COUNTED), Err("device went away".to_owned()));
        assert!(probe.reads <= 2 + 200 / 16, "{}", probe.reads);
    }

    /// A clock that only moves when slept on.
    struct Ticking {
        now: Instant,
    }

    impl Clock for Ticking {
        fn now(&self) -> Instant {
            self.now
        }
        fn sleep(&mut self, d: Duration) {
            self.now += d;
        }
    }

    fn calm_after(script: &[Option<bool>], hold: u64, timeout: u64) -> Result<Calm, String> {
        let mut clock = Ticking { now: Instant::now() };
        let mut reads = script.iter().copied().chain(std::iter::repeat(script[script.len() - 1]));
        wait_calm(|_| Ok(reads.next().expect("endless")), || None, &mut clock, ms(17), ms(hold), ms(timeout))
    }

    #[test]
    fn a_calm_app_is_idle_once_calm_for_the_hold() {
        // Reads at 0, 17, 34, 51, 68 ms: the hold counts from the start, 60 ms passed at the fifth.
        let c = calm_after(&[Some(true)], 60, 1000).expect("calm");
        assert_eq!((c.waited, c.polls), (ms(68), 5));
    }

    #[test]
    fn a_janky_read_restarts_the_hold() {
        let c = calm_after(&[Some(true), Some(true), Some(false), Some(true)], 60, 1000).expect("calm");
        // The janky read at 34 ms restarts the hold; held at the read 68 ms later, 102 ms.
        assert_eq!((c.waited, c.polls), (ms(102), 7));
    }

    #[test]
    fn a_wait_that_never_calms_fails_and_says_why() {
        let e = calm_after(&[Some(false)], 60, 200).expect_err("janks");
        assert!(e.contains("kept janking") && e.contains("200 ms"), "{e}");
        let e = calm_after(&[None], 60, 200).expect_err("no report");
        assert!(e.contains("no frame report"), "{e}");
    }

    #[test]
    fn each_read_is_given_only_what_is_left_of_the_wait() {
        let mut clock = Ticking { now: Instant::now() };
        let mut lefts = Vec::new();
        let _ = wait_calm(
            |left| {
                lefts.push(left);
                Ok(Some(false))
            },
            || None,
            &mut clock,
            ms(17),
            ms(60),
            ms(40),
        );
        // Polls to the deadline; the last read, at it, gets the 1 ms floor.
        assert_eq!(lefts, [ms(40), ms(23), ms(6), ms(1)]);
    }

    #[test]
    fn an_app_that_completes_its_hold_late_in_the_wait_is_idle() {
        // Always calm, with a wait barely longer than the hold.
        let mut clock = Ticking { now: Instant::now() };
        let c = wait_calm(|_| Ok(Some(true)), || None, &mut clock, ms(17), ms(60), ms(100)).expect("calm");
        assert_eq!(c.waited, ms(68));
        // Calm from 120 ms (reads at 17 ms steps): the hold completes at 187 of 200 ms, on a read given 13 ms.
        let mut clock = Ticking { now: Instant::now() };
        let mut n = 0;
        let late = |_: Duration| {
            n += 1;
            Ok(Some(n > 8))
        };
        let c = wait_calm(late, || None, &mut clock, ms(17), ms(60), ms(200));
        assert_eq!(c.map(|c| c.waited), Ok(ms(187)));
    }

    #[test]
    fn a_read_cut_short_by_the_wait_answers_from_its_reads_whatever_was_left() {
        // A dump that needs `dump` ms fails when given less; the wait's own time ran out (#4653).
        for dump in [2, 30, 50, 60, 92, 120, 140, 180] {
            let cut = |left: Duration, seen: Option<bool>| if left < ms(dump) { Err(ReadError::CutShort) } else { Ok(seen) };
            let mut clock = Ticking { now: Instant::now() };
            let e = wait_calm(|left| cut(left, Some(false)), || None, &mut clock, ms(17), ms(60), ms(200)).expect_err("janks");
            assert!(e.contains("kept janking") && e.contains("200 ms"), "dump {dump}: {e}");
            // No report ever.
            let mut clock = Ticking { now: Instant::now() };
            let e = wait_calm(|left| cut(left, None), || None, &mut clock, ms(17), ms(60), ms(200)).expect_err("no report");
            assert!(e.contains("no frame report"), "dump {dump}: {e}");
        }
    }

    #[test]
    fn a_hang_on_the_first_read_and_on_a_later_one_are_told_apart_from_the_wait_ending() {
        // The default timeout_ms of 10 s: the first read never finishes.
        let mut clock = Ticking { now: Instant::now() };
        let e = wait_calm(|_| Err(ReadError::CutShort), || None, &mut clock, ms(17), ms(60), ms(10_000)).expect_err("hang");
        assert!(e.contains("didn't finish within 10000 ms") && e.contains("no read had finished"), "{e}");
        assert!(!e.contains("janking") && !e.contains("hasn't drawn"), "{e}");
        // A calm app whose third read hangs.
        let mut clock = Ticking { now: Instant::now() };
        let mut n = 0;
        let later = |_: Duration| {
            n += 1;
            if n < 3 { Ok(Some(true)) } else { Err(ReadError::CutShort) }
        };
        let e = wait_calm(later, || None, &mut clock, ms(17), ms(60), ms(10_000)).expect_err("hang");
        assert!(e.contains("didn't finish") && e.contains("2 reads had finished") && !e.contains("janking"), "{e}");
    }

    #[test]
    fn an_app_that_janks_to_the_end_of_a_long_wait_is_still_janking_whatever_the_last_read_needed() {
        // The same cut reads as the 200 ms test, at the default 10 s wait: the cut one is the last.
        for dump in [2, 30, 50, 60, 92, 120, 140, 180] {
            let cut = |left: Duration, seen: Option<bool>| if left < ms(dump) { Err(ReadError::CutShort) } else { Ok(seen) };
            let mut clock = Ticking { now: Instant::now() };
            let e = wait_calm(|left| cut(left, Some(false)), || None, &mut clock, ms(17), ms(60), ms(10_000)).expect_err("janks");
            assert!(e.contains("kept janking") && e.contains("10000 ms"), "dump {dump}: {e}");
            let mut clock = Ticking { now: Instant::now() };
            let e = wait_calm(|left| cut(left, None), || None, &mut clock, ms(17), ms(60), ms(10_000)).expect_err("no report");
            assert!(e.contains("no frame report"), "dump {dump}: {e}");
        }
    }

    /// A clock the reads and the sleeps both move.
    struct Shared(std::rc::Rc<std::cell::Cell<Duration>>, Instant);

    impl Clock for Shared {
        fn now(&self) -> Instant {
            self.1 + self.0.get()
        }
        fn sleep(&mut self, d: Duration) {
            self.0.set(self.0.get() + d);
        }
    }

    #[test]
    fn a_cut_read_is_a_hang_only_with_far_more_time_than_reads_need() {
        let hung = |e: &str| e.contains("didn't finish");
        // No read finished: the floor. Given exactly it, the wait ran out; over it, a hang.
        for (timeout, hang) in [(HUNG_FLOOR, false), (HUNG_FLOOR + ms(1), true)] {
            let mut clock = Ticking { now: Instant::now() };
            let e = wait_calm(|_| Err(ReadError::CutShort), || None, &mut clock, ms(17), ms(60), timeout).expect_err("cut");
            assert_eq!(hung(&e), hang, "{timeout:?}: {e}");
        }
        // Reads finished: the longest took 400 ms, so the limit is 4 x 400 = 1600 ms (over the floor).
        for (extra, hang) in [(0, false), (1, true)] {
            let spent = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
            let mut clock = Shared(spent.clone(), Instant::now());
            let mut n = 0;
            // The first read takes 400 ms and sees jank; the second is cut, given the time left:
            // (timeout - 400 ms - the 17 ms poll) = 1600 + extra.
            let read = |_: Duration| {
                n += 1;
                if n == 1 {
                    spent.set(spent.get() + ms(400));
                    Ok(Some(false))
                } else {
                    Err(ReadError::CutShort)
                }
            };
            let timeout = ms(400 + 17 + 1600 + extra);
            let e = wait_calm(read, || None, &mut clock, ms(17), ms(60), timeout).expect_err("cut");
            assert_eq!(hung(&e), hang, "extra {extra}: {e}");
            assert!(hang || e.contains("kept janking"), "{e}");
        }
    }

    #[test]
    fn the_ordinary_end_of_the_wait_still_says_what_the_reads_saw() {
        let mut clock = Ticking { now: Instant::now() };
        let e = wait_calm(|_| Ok(Some(false)), || None, &mut clock, ms(17), ms(60), ms(200)).expect_err("janks");
        assert!(e.contains("kept janking") && e.contains("200 ms"), "{e}");
        let mut clock = Ticking { now: Instant::now() };
        let e = wait_calm(|_| Ok(None), || None, &mut clock, ms(17), ms(60), ms(200)).expect_err("none");
        assert!(e.contains("no frame report"), "{e}");
    }

    #[test]
    fn a_real_read_failure_is_reported_as_one_at_any_time_left() {
        let adb = || "adb -s emulator-5554 shell dumpsys gfxinfo x failed".to_owned();
        for dump in [2, 30, 50, 60, 92, 120, 140, 180] {
            let fails = |left: Duration| if left < ms(dump) { Err(ReadError::Failed(adb())) } else { Ok(Some(false)) };
            let mut clock = Ticking { now: Instant::now() };
            assert_eq!(wait_calm(fails, || None, &mut clock, ms(17), ms(60), ms(200)), Err(adb()), "dump {dump}");
        }
        let mut clock = Ticking { now: Instant::now() };
        let e = wait_calm(|_| Err(ReadError::Failed(adb())), || None, &mut clock, ms(17), ms(60), ms(1000));
        assert_eq!(e, Err(adb()));
    }

    #[test]
    fn a_calm_wait_stops_when_told_and_reports_read_errors() {
        let mut clock = Ticking { now: Instant::now() };
        let e = wait_calm(|_| Ok(Some(false)), || Some("canceled".to_owned()), &mut clock, ms(17), ms(60), ms(1000));
        assert_eq!(e, Err("canceled".to_owned()));
        let e = wait_calm(|_| Err(ReadError::Failed("adb gone".to_owned())), || None, &mut clock, ms(17), ms(60), ms(1000));
        assert_eq!(e, Err("adb gone".to_owned()));
    }
}
