//! `touch_latency` (#2521): touch-to-pixel latency of one gesture, measured inside the serving
//! process. Android only for now: the pointer location overlay (`settings put system
//! pointer_location 1`) draws crosshairs through every touch at once, so the region around a
//! touch changes as soon as the guest draws it, and emu's display socket hands this process each
//! frame as a frame client sees it. The method turns the overlay on for the run and puts the
//! setting back afterwards, also when the run fails.
//!
//! Each sample is one input (a tap's touch down, or one move of a stepped swipe), timed from the
//! moment simee hands it to the display socket to the first frame whose region around the touch
//! differs from the region when the input was sent (`sim_core::touch_latency::ChangeWatch`), or
//! missed when none comes within the timeout. The loop is [`measure`] over a [`Rig`], tested with
//! a fake display; Android's rig is [`android`]'s. `crates/sim-api/examples/input_latency.rs` is
//! the same measurement from outside, over the socket API.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::gesture::Phase;
use sim_core::touch_latency::{self as tl, ChangeWatch, Gesture, Region, region_around};

use crate::params::{opt_u64, str_param};

/// Why iOS answers `unsupported` for now: what it would need is missing.
pub(crate) const IOS_UNSUPPORTED_WHY: &str = "iOS draws nothing into the device's framebuffer for every touch (Android's \
     pointer location overlay does), so a touch has no region it always changes to time; the input stamp and the frame \
     callback are there, the touch indicator is not";

/// The most samples one call takes.
pub(crate) const MAX_SAMPLES: u64 = 500;

/// One frame as the measurement sees it: when it arrived, and its RGBA pixels (`width` x `height`,
/// each `scale` device pixels).
pub(crate) struct Seen {
    pub at: Instant,
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub scale: u32,
}

impl Seen {
    /// The RGBA bytes of a region given in device pixels.
    fn crop(&self, r: Region) -> Vec<u8> {
        let s = self.scale.max(1);
        let (x0, y0) = ((r.x / s).min(self.width), (r.y / s).min(self.height));
        let (x1, y1) = (((r.x + r.w) / s).min(self.width), ((r.y + r.h) / s).min(self.height));
        let mut out = Vec::with_capacity(((x1 - x0) * (y1 - y0) * 4) as usize);
        for y in y0..y1 {
            let row = (y * self.width * 4) as usize;
            if let Some(px) = self.rgba.get(row + (x0 * 4) as usize..row + (x1 * 4) as usize) {
                out.extend_from_slice(px);
            }
        }
        out
    }

    /// The screen's size in device pixels.
    fn device_size(&self) -> (u32, u32) {
        (self.width * self.scale.max(1), self.height * self.scale.max(1))
    }
}

/// What the measurement drives: a device's frames as a frame client sees them, and its touch.
pub(crate) trait Rig {
    /// The next frame, waiting until `until`; `None` when none came by then.
    fn next_frame(&mut self, until: Instant) -> Result<Option<Seen>, String>;
    /// One touch at device pixels.
    fn touch(&mut self, x: u32, y: u32, phase: Phase) -> Result<(), String>;
}

/// A call's options.
#[derive(Clone, Debug)]
pub(crate) struct Options {
    pub gesture: Gesture,
    /// Timed inputs: taps, or swipe moves (a swipe makes up to `moves` of them).
    pub samples: usize,
    /// Where each gesture starts, in device pixels; `None` is the default spot for the screen.
    pub at: Option<(u32, u32)>,
    /// The side of the square around a touch whose change is timed.
    pub region: u32,
    /// How long the region must be still before a gesture starts.
    pub idle: Duration,
    /// How long the finger stays down after the last timed input.
    pub hold: Duration,
    /// How long an input waits for its changed frame before it counts as missed.
    pub timeout: Duration,
    /// How long the first frame of the display gets to arrive.
    pub first_frame: Duration,
    /// Moves per swipe, how far each goes right and down, and the gap after the last one's frame.
    pub moves: usize,
    pub step: u32,
    pub move_gap: Duration,
    /// Gestures before the timed ones, not counted (the overlay's first draw).
    pub warmup: usize,
}

impl Options {
    /// The call's parameters: `gesture` (tap or swipe, default tap), `samples` (1 to
    /// [`MAX_SAMPLES`], default 20), and `x` and `y` together, or neither.
    pub(crate) fn parse(p: &Value) -> Result<Options, String> {
        let gesture = Gesture::parse(str_param(p, "gesture").unwrap_or("tap"))?;
        let samples = match p.get("samples").filter(|v| !v.is_null()) {
            None => 20,
            Some(v) => match v.as_u64() {
                Some(n @ 1..=MAX_SAMPLES) => n as usize,
                _ => return Err(format!("samples is a whole number from 1 to {MAX_SAMPLES}, not {v}")),
            },
        };
        let coord = |k: &str| opt_u64(p, k).map(|v| u32::try_from(v).unwrap_or(u32::MAX));
        let at = match (coord("x"), coord("y")) {
            (Some(x), Some(y)) => Some((x, y)),
            (None, None) if p.get("x").is_none_or(Value::is_null) && p.get("y").is_none_or(Value::is_null) => None,
            _ => return Err("x and y are whole pixels, given together or not at all".into()),
        };
        Ok(Options {
            gesture,
            samples,
            at,
            region: 64,
            idle: Duration::from_millis(300),
            hold: Duration::from_millis(60),
            timeout: Duration::from_millis(3000),
            first_frame: Duration::from_secs(2),
            moves: 10,
            step: 60,
            move_gap: Duration::from_millis(50),
            warmup: 1,
        })
    }
}

/// The default spot on a `width` x `height` screen: (700, 1500) on a 1080x2400 phone, the probe's
/// spot on the launcher's empty workspace, scaled.
fn default_spot(width: u32, height: u32) -> (u32, u32) {
    ((u64::from(width) * 700 / 1080) as u32, (u64::from(height) * 1500 / 2400) as u32)
}

/// Waits until no frame changes `region` for `idle` (at most `max`), keeping `latest` the newest.
fn settle(rig: &mut impl Rig, latest: &mut Seen, region: Region, idle: Duration, max: Duration) -> Result<bool, String> {
    let deadline = Instant::now() + max;
    let mut quiet = Instant::now();
    let mut last = latest.crop(region);
    loop {
        let still_by = quiet + idle;
        if Instant::now() >= still_by {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        match rig.next_frame(still_by.min(deadline))? {
            Some(seen) => {
                let now = seen.crop(region);
                if now != last {
                    last = now;
                    quiet = Instant::now();
                }
                *latest = seen;
            }
            None => continue,
        }
    }
}

/// Takes every frame already arrived, keeping the newest.
fn drain(rig: &mut impl Rig, latest: &mut Seen) -> Result<(), String> {
    while let Some(seen) = rig.next_frame(Instant::now())? {
        *latest = seen;
    }
    Ok(())
}

/// Sends one input and times it: from just before it goes out to the first frame stamped at or after
/// that whose `region` differs from `baseline`, in ms; `None` when none came within `timeout`.
fn timed(
    rig: &mut impl Rig,
    latest: &mut Seen,
    region: Region,
    (x, y, phase): (u32, u32, Phase),
    timeout: Duration,
) -> Result<Option<f64>, String> {
    let mut watch = ChangeWatch::new(latest.crop(region));
    let t0 = Instant::now();
    rig.touch(x, y, phase)?;
    let deadline = t0 + timeout;
    while let Some(seen) = rig.next_frame(deadline)? {
        let changed = watch.frame(seen.crop(region), seen.at < t0);
        let at = seen.at;
        *latest = seen;
        if changed {
            return Ok(Some(at.saturating_duration_since(t0).as_secs_f64() * 1000.0));
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    Ok(None)
}

/// Runs the gestures on `rig` and answers with the distribution of their samples: `gesture`, `n`,
/// `missed`, `median_ms`, `p90_ms`, `p99_ms`, `max_ms` and where the gestures started (`x`, `y`).
/// A gesture's finger is always lifted, also when a timed input fails.
pub(crate) fn measure(rig: &mut impl Rig, o: &Options) -> Result<Value, String> {
    let deadline = Instant::now() + o.first_frame;
    let mut latest = loop {
        if let Some(seen) = rig.next_frame(deadline)? {
            break seen;
        }
        if Instant::now() >= deadline {
            return Err(format!("no frame came from the device's display within {} ms", o.first_frame.as_millis()));
        }
    };
    let (width, height) = latest.device_size();
    let (x, y) = o.at.unwrap_or_else(|| default_spot(width, height));
    if x >= width || y >= height {
        return Err(format!("({x}, {y}) is off the {width}x{height} screen"));
    }
    let around = |x: u32, y: u32| region_around(x, y, o.region, width.max(1), height.max(1));
    let per_gesture = match o.gesture {
        Gesture::Tap => 1,
        Gesture::Swipe => o.moves.max(1),
    };
    let mut samples: Vec<Option<f64>> = Vec::with_capacity(o.samples);
    let mut gesture = 0usize;
    while samples.len() < o.samples {
        if crate::progress::call_canceled() {
            return Err("canceled: touch_latency was canceled".into());
        }
        let counted = gesture >= o.warmup;
        gesture += 1;
        settle(rig, &mut latest, around(x, y), o.idle, Duration::from_secs(10))?;
        // A failed wait after the down was sent still lifts the finger, as the moves do.
        let down = match timed(rig, &mut latest, around(x, y), (x, y, Phase::Down), o.timeout) {
            Ok(d) => d,
            Err(e) => {
                let _ = rig.touch(x, y, Phase::Up);
                return Err(e);
            }
        };
        let mut taken = Vec::with_capacity(per_gesture);
        let mut lift = (x, y);
        let moved = match o.gesture {
            Gesture::Tap => {
                taken.push(down);
                Ok(())
            }
            Gesture::Swipe => (|| {
                for (mx, my) in tl::swipe_points(x, y, o.step, per_gesture, width.max(1), height.max(1), 100) {
                    std::thread::sleep(o.move_gap);
                    drain(rig, &mut latest)?;
                    taken.push(timed(rig, &mut latest, around(mx, my), (mx, my, Phase::Move), o.timeout)?);
                    lift = (mx, my);
                }
                Ok::<(), String>(())
            })(),
        };
        std::thread::sleep(o.hold);
        let up = rig.touch(lift.0, lift.1, Phase::Up);
        moved?;
        up?;
        if counted {
            samples.extend(taken.into_iter().take(o.samples - samples.len()));
        }
    }
    let l = tl::summarize(&samples);
    Ok(json!({
        "gesture": o.gesture.as_str(),
        "n": l.n,
        "missed": l.missed,
        "median_ms": l.median_ms,
        "p90_ms": l.p90_ms,
        "p99_ms": l.p99_ms,
        "max_ms": l.max_ms,
        "x": x,
        "y": y,
    }))
}

/// The setting the overlay reads, read and written by one of the settings provider's paths.
pub(crate) trait Overlay {
    /// `system/pointer_location`, `None` when unset.
    fn get(&self) -> Result<Option<String>, String>;
    /// Puts `Some(value)`, or deletes the key for `None`.
    fn put(&self, value: Option<&str>) -> Result<(), String>;
}

/// Runs `f` with the pointer location overlay on, then puts the setting back as it was (deleted
/// when it was unset), whether `f` passed or failed. Left alone when it was already on.
pub(crate) fn with_pointer_location<T>(o: &impl Overlay, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let before = o.get()?;
    if before.as_deref() == Some("1") {
        return f();
    }
    o.put(Some("1"))?;
    let result = f();
    let restored = o.put(before.as_deref());
    match (result, restored) {
        (Ok(v), Ok(())) => Ok(v),
        (Ok(_), Err(e)) => Err(format!("system/pointer_location couldn't be put back to {before:?}: {e}")),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(r)) => Err(format!("{e} (and system/pointer_location couldn't be put back to {before:?}: {r})")),
    }
}

/// Android's rig and overlay: emu's display socket through its shared ring, touch over the
/// device's kept display connection, and the setting over adb's `settings`.
pub(crate) mod android {
    use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
    use std::time::Instant;

    use emu_avd::display_link::{self, Stream};
    use sim_android::display::{Display, Frames};
    use sim_core::gesture::Phase;
    use sim_core::settings_provider::{Namespace, Request};
    use sim_core::stream::Input;

    use super::{Overlay, Seen};
    use crate::android_settings_provider::{Provider, Stock};

    /// Frames off a display connection of the call's own, read on a thread, and the device's touch.
    pub(crate) struct Rig<'a> {
        device: &'a sim_android::Device,
        frames: Receiver<Seen>,
        stream: Stream,
    }

    impl<'a> Rig<'a> {
        /// Connects to the device's display socket (simee's emu) and starts reading its frames.
        pub(crate) fn start(device: &'a sim_android::Device) -> Result<Rig<'a>, String> {
            device.check_display_input()?;
            let avd = device.avd.as_ref().ok_or_else(|| format!("{} has no AVD directory", device.info.name))?;
            let mut display = Display::connect(&avd.dir)?;
            display.request_shared()?;
            display.send(&Input::Hello { max_width: 8192 })?;
            let mut frames = Frames::new(display.try_clone()?).with_fallback(display.try_clone()?);
            let stream = display.try_clone()?;
            let (tx, rx) = channel();
            std::thread::Builder::new()
                .name("simee-touch-latency".into())
                .spawn(move || {
                    sim_android::display::prioritize_frame_thread();
                    while let Ok((header, rgba)) = frames.next_frame() {
                        let at = Instant::now();
                        let scale = header.device_width / header.width.max(1);
                        if tx.send(Seen { at, rgba, width: header.width, height: header.height, scale }).is_err() {
                            return;
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(Rig { device, frames: rx, stream })
        }
    }

    impl Drop for Rig<'_> {
        fn drop(&mut self) {
            // Ends the reader thread's read.
            let _ = display_link::shutdown(&self.stream);
        }
    }

    impl super::Rig for Rig<'_> {
        fn next_frame(&mut self, until: Instant) -> Result<Option<Seen>, String> {
            let left = until.saturating_duration_since(Instant::now());
            let ended = || format!("{}'s display connection ended", self.device.info.name);
            if left.is_zero() {
                return match self.frames.try_recv() {
                    Ok(seen) => Ok(Some(seen)),
                    Err(TryRecvError::Empty) => Ok(None),
                    Err(TryRecvError::Disconnected) => Err(ended()),
                };
            }
            match self.frames.recv_timeout(left) {
                Ok(seen) => Ok(Some(seen)),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(ended()),
            }
        }

        fn touch(&mut self, x: u32, y: u32, phase: Phase) -> Result<(), String> {
            self.device.touch(f64::from(x), f64::from(y), phase)?;
            crate::idle::note_input(&self.device.info.udid);
            Ok(())
        }
    }

    /// `system/pointer_location` over adb's `settings` command.
    pub(crate) struct Setting<'a>(pub &'a sim_android::apps::Adb);

    const KEY: &str = "pointer_location";

    fn system() -> Request {
        Request { namespace: Namespace::System, user: None, action: sim_core::settings_provider::Action::List }
    }

    impl Overlay for Setting<'_> {
        fn get(&self) -> Result<Option<String>, String> {
            Stock(self.0).get(&system(), KEY)
        }

        fn put(&self, value: Option<&str>) -> Result<(), String> {
            match value {
                Some(v) => Stock(self.0).put(&system(), KEY, v),
                None => Stock(self.0).delete(&system(), KEY).map(drop),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    const W: u32 = 400;
    const H: u32 = 800;

    /// A fake display: a still screen that, `delay` after each touch down or move, shows a frame
    /// whose pixels around that touch changed (when `draws`), and a frame every `tick` otherwise.
    struct FakeDisplay {
        screen: Vec<u8>,
        pending: VecDeque<(Instant, Option<(u32, u32)>)>,
        delay: Duration,
        draws: bool,
        touches: Vec<(u32, u32, Phase)>,
        fail_move: bool,
        mark: u8,
    }

    impl FakeDisplay {
        fn new(delay: Duration, draws: bool) -> FakeDisplay {
            let mut pending = VecDeque::new();
            pending.push_back((Instant::now(), None));
            FakeDisplay { screen: vec![0; (W * H * 4) as usize], pending, delay, draws, touches: Vec::new(), fail_move: false, mark: 0 }
        }

        fn frame(&self) -> Seen {
            Seen { at: Instant::now(), rgba: self.screen.clone(), width: W, height: H, scale: 1 }
        }
    }

    impl Rig for FakeDisplay {
        fn next_frame(&mut self, until: Instant) -> Result<Option<Seen>, String> {
            match self.pending.front().copied() {
                Some((due, what)) if due <= until => {
                    self.pending.pop_front();
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    if let Some((x, y)) = what {
                        self.mark = self.mark.wrapping_add(1).max(1);
                        let i = ((y * W + x) * 4) as usize;
                        self.screen[i] = self.mark;
                    }
                    Ok(Some(self.frame()))
                }
                _ => {
                    std::thread::sleep(until.saturating_duration_since(Instant::now()));
                    Ok(None)
                }
            }
        }

        fn touch(&mut self, x: u32, y: u32, phase: Phase) -> Result<(), String> {
            self.touches.push((x, y, phase));
            if self.fail_move && phase == Phase::Move {
                return Err("the move didn't go out".into());
            }
            if self.draws && phase != Phase::Up {
                self.pending.push_back((Instant::now() + self.delay, Some((x, y))));
            }
            Ok(())
        }
    }

    fn quick(gesture: &str, samples: u64) -> Options {
        let mut o = Options::parse(&json!({"gesture": gesture, "samples": samples, "x": 100, "y": 200})).expect("options");
        o.idle = Duration::from_millis(5);
        o.hold = Duration::from_millis(1);
        o.timeout = Duration::from_millis(60);
        o.move_gap = Duration::from_millis(1);
        o.moves = 3;
        o.step = 20;
        o
    }

    /// A run that expects no miss waits as long as a loaded runner needs: a frame that comes ends the
    /// wait, so a passing run costs nothing for it (#3235's macOS runner took 86 ms against 60).
    fn patient(mut o: Options) -> Options {
        o.timeout = Duration::from_secs(5);
        o
    }

    #[test]
    fn options_default_to_twenty_taps_and_check_their_bounds() {
        let o = Options::parse(&json!({})).expect("defaults");
        assert_eq!((o.gesture, o.samples, o.at), (Gesture::Tap, 20, None));
        assert_eq!(Options::parse(&json!({"gesture": "swipe", "samples": 7, "x": 3, "y": 4})).expect("swipe").at, Some((3, 4)));
        assert!(Options::parse(&json!({"gesture": "pinch"})).expect_err("gesture").contains("tap or swipe"));
        for bad in [json!(0), json!(MAX_SAMPLES + 1), json!(2.5), json!("ten")] {
            assert!(Options::parse(&json!({"samples": bad})).expect_err("samples").contains("1 to 500"), "{bad}");
        }
        assert!(Options::parse(&json!({"x": 5})).expect_err("x alone").contains("together"));
    }

    #[test]
    fn the_default_spot_is_the_probes_scaled_to_the_screen() {
        assert_eq!(default_spot(1080, 2400), (700, 1500));
        assert_eq!(default_spot(540, 1200), (350, 750));
    }

    #[test]
    fn each_tap_is_timed_to_the_frame_that_changed_its_region() {
        let mut rig = FakeDisplay::new(Duration::from_millis(12), true);
        let r = measure(&mut rig, &patient(quick("tap", 4))).expect("measured");
        assert_eq!((r["gesture"].as_str(), r["n"].as_u64(), r["missed"].as_u64()), (Some("tap"), Some(4), Some(0)), "{r}");
        let median = r["median_ms"].as_f64().expect("a median");
        // The fake answers 12 ms after a touch: that is the floor. The ceiling only catches a runaway; a
        // loaded CI runner (86 ms on a macOS runner, #3235) must not fail it.
        assert!((12.0..5_000.0).contains(&median), "{r}");
        assert!(r["max_ms"].as_f64() >= r["p90_ms"].as_f64() && r["p90_ms"].as_f64() >= r["median_ms"].as_f64(), "{r}");
        // One warm-up tap, then the four timed: each a down then an up at the spot.
        let downs = rig.touches.iter().filter(|t| t.2 == Phase::Down).count();
        let ups = rig.touches.iter().filter(|t| t.2 == Phase::Up).count();
        assert_eq!((downs, ups), (5, 5), "{:?}", rig.touches);
        assert!(rig.touches.iter().all(|&(x, y, _)| (x, y) == (100, 200)));
        assert_eq!((r["x"].as_u64(), r["y"].as_u64()), (Some(100), Some(200)));
    }

    #[test]
    fn an_input_that_changes_nothing_is_missed_and_left_out_of_the_quantiles() {
        let mut rig = FakeDisplay::new(Duration::ZERO, false);
        let r = measure(&mut rig, &quick("tap", 2)).expect("measured");
        assert_eq!((r["n"].as_u64(), r["missed"].as_u64()), (Some(2), Some(2)), "{r}");
        assert!(r["median_ms"].is_null() && r["max_ms"].is_null(), "{r}");
    }

    #[test]
    fn a_swipe_times_each_move_around_its_own_point_and_lifts_where_it_ended() {
        let mut rig = FakeDisplay::new(Duration::from_millis(5), true);
        // Five moves: two swipes of three after the warm-up one, the last cut to two.
        let r = measure(&mut rig, &patient(quick("swipe", 5))).expect("measured");
        assert_eq!((r["gesture"].as_str(), r["n"].as_u64(), r["missed"].as_u64()), (Some("swipe"), Some(5), Some(0)), "{r}");
        let phases: Vec<Phase> = rig.touches.iter().map(|t| t.2).collect();
        let one = [Phase::Down, Phase::Move, Phase::Move, Phase::Move, Phase::Up];
        assert_eq!(phases, [one, one, one].concat());
        assert_eq!(rig.touches[1..4].iter().map(|&(x, y, _)| (x, y)).collect::<Vec<_>>(), vec![(120, 220), (140, 240), (160, 260)]);
        assert_eq!(rig.touches[4], (160, 260, Phase::Up));
    }

    #[test]
    fn a_failed_move_still_lifts_the_finger() {
        let mut rig = FakeDisplay::new(Duration::from_millis(1), true);
        rig.fail_move = true;
        let e = measure(&mut rig, &quick("swipe", 3)).expect_err("the move failed");
        assert!(e.contains("didn't go out"), "{e}");
        assert_eq!(rig.touches.last().map(|t| t.2), Some(Phase::Up), "{:?}", rig.touches);
    }

    #[test]
    fn a_spot_off_the_screen_is_refused_before_any_touch() {
        let mut rig = FakeDisplay::new(Duration::ZERO, true);
        let mut o = quick("tap", 1);
        o.at = Some((W, 10));
        assert!(measure(&mut rig, &o).expect_err("off screen").contains("off the 400x800 screen"));
        assert!(rig.touches.is_empty());
    }

    #[test]
    fn no_frame_at_all_is_an_error() {
        let mut rig = FakeDisplay::new(Duration::ZERO, true);
        rig.pending.clear();
        let mut o = quick("tap", 1);
        o.timeout = Duration::from_millis(1);
        o.first_frame = Duration::from_millis(20);
        let started = Instant::now();
        assert!(measure(&mut rig, &o).expect_err("no frame").contains("no frame came"));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// A settings table holding `pointer_location`, recording each put.
    struct FakeSetting {
        value: RefCell<Option<String>>,
        puts: RefCell<Vec<Option<String>>>,
        fail_restore: Cell<bool>,
    }

    impl FakeSetting {
        fn new(value: Option<&str>) -> FakeSetting {
            FakeSetting { value: RefCell::new(value.map(str::to_owned)), puts: RefCell::default(), fail_restore: Cell::new(false) }
        }
    }

    impl Overlay for FakeSetting {
        fn get(&self) -> Result<Option<String>, String> {
            Ok(self.value.borrow().clone())
        }

        fn put(&self, value: Option<&str>) -> Result<(), String> {
            if self.fail_restore.get() && value != Some("1") {
                return Err("adb went away".into());
            }
            self.puts.borrow_mut().push(value.map(str::to_owned));
            *self.value.borrow_mut() = value.map(str::to_owned);
            Ok(())
        }
    }

    #[test]
    fn the_overlay_is_on_for_the_run_and_put_back_after_it_passes_or_fails() {
        for before in [None, Some("0")] {
            let s = FakeSetting::new(before);
            let on = with_pointer_location(&s, || s.get()).expect("ran");
            assert_eq!(on.as_deref(), Some("1"), "on during the run");
            assert_eq!(*s.value.borrow(), before.map(str::to_owned), "put back after a pass");

            let e = with_pointer_location(&s, || Err::<(), _>("the run failed".to_owned())).expect_err("failed");
            assert_eq!(e, "the run failed");
            assert_eq!(*s.value.borrow(), before.map(str::to_owned), "put back after a failure");
        }
    }

    #[test]
    fn an_overlay_already_on_is_left_alone_and_a_failed_restore_is_said() {
        let s = FakeSetting::new(Some("1"));
        with_pointer_location(&s, || Ok(())).expect("ran");
        assert!(s.puts.borrow().is_empty());

        let s = FakeSetting::new(Some("0"));
        s.fail_restore.set(true);
        let e = with_pointer_location(&s, || Ok(())).expect_err("restore failed");
        assert!(e.contains("couldn't be put back") && e.contains("adb went away"), "{e}");
        let s = FakeSetting::new(Some("0"));
        s.fail_restore.set(true);
        let e = with_pointer_location(&s, || Err::<(), _>("the run failed".to_owned())).expect_err("both failed");
        assert!(e.starts_with("the run failed") && e.contains("adb went away"), "{e}");
    }
}
