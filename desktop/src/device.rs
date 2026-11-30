//! The live device a window shows. iOS devices come from the simulator service, which exists only
//! on macOS; elsewhere the iOS side lists no devices and never connects, so the window, its
//! headless scenes and its tests still build and run.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use sim_core::form_factor::FormFactor;
use sim_core::hid::Orientation;
use sim_core::rotation::Rotation;

#[cfg(target_os = "macos")]
pub use crate::ios::{Context, Live, boot, list, open_context};
#[cfg(not(target_os = "macos"))]
pub use unavailable::{Context, Live, boot, list, open_context};

/// How long after a Rotate a read that disagrees with it is taken as stale. Measured on an iPhone
/// 17 Pro simulator (iOS 27.2, 12 turns polled every 2 ms): backboardd reports a new orientation
/// 3.8 to 7.6 ms after `set_orientation` (median 5.0 ms), so this is 60x the worst.
pub const TURN_SETTLE: Duration = Duration::from_millis(500);

/// How long a Rotate sent through the API (an iPhone Duo's, a display-tool sweep in the device)
/// holds the window's turn while the call runs; its answer shortens the hold to [`TURN_SETTLE`]
/// from then ([`Shared::settled`]), and a failure drops it ([`Shared::abandon_turn`]).
pub const SWEEP_HOLD: Duration = Duration::from_secs(10);

/// A Rotate of this window the device hasn't reported yet.
#[derive(Clone, Copy, Debug)]
struct Pending {
    target: Orientation,
    turn: Rotation,
    until: Instant,
}

/// The turn the screen shown takes once the device is at `next`, for a Rotate to show at once:
/// the API's rule ([`sim_core::rotation::ios_upright`] on its stored turn, as
/// `sim_api::upright_turn` falls back to), from a screen `raw` pixels as stored. An iPhone's
/// interface doesn't follow it upside down ([`sim_core::rotation::ios_interface`]), so there the
/// turn `shown` now stays.
pub fn turn_at(device_type_id: &str, form_factor: Option<FormFactor>, raw: (u32, u32), next: Orientation, shown: Rotation) -> Rotation {
    if sim_core::rotation::ios_interface(form_factor, next, None) != next {
        return shown;
    }
    sim_core::rotation::ios_upright(device_type_id, form_factor, raw, None, || next)
}

/// The interface orientation the turn `shown` of a screen `raw` pixels as stored stands for (the
/// stored turn undone): where an iPhone Duo's next Rotate turns on from, as its interface
/// follows the display tool's sweep (#880) while backboardd's orientation needn't.
pub fn interface_of(device_type_id: &str, raw: (u32, u32), shown: Rotation) -> Orientation {
    let interface = shown.then(sim_core::duo::stored_turn(device_type_id, raw).inverse());
    Orientation::ALL[interface.quarters() as usize % Orientation::ALL.len()]
}

/// Shared between the UI and the capture thread.
#[derive(Default)]
pub struct Shared {
    pub stop: AtomicBool,
    /// Device framebuffer size in pixels, packed `w << 16 | h`; 0 until the first frame. The
    /// framebuffer is the panel's: it keeps its size as the device turns ([`Shared::turn`]).
    pub size: AtomicU32,
    /// How far the picture of the screen shown turns clockwise to show upright, in quarter turns:
    /// the API's own turn for that screen (`sim_api::upright_turn`, #912), from its interface
    /// orientation whoever set it (this window, the CLI, the API, MCP, Simulator.app; #800), an
    /// iPhone Duo's inner screen's stored quarter included, as the capture thread last read it.
    /// 0 while CarPlay's display shows.
    pub turn: AtomicU32,
    pub frames: AtomicU32,
    /// When the capture thread saw each new frame (#665's iOS monitor, read by the framerate HUD,
    /// [`crate::hud`]): woken by the framebuffer's frame callback, it stamps the frames it shows.
    pub monitor: Mutex<sim_core::frames::FrameMonitor>,
    /// On a device with two built-in screens (the iPhone Duo), the screen ID of the one shown (the
    /// one in use), whose digitizer touches go to; 0 for the main digitizer.
    pub screen_id: AtomicU32,
    /// An iPhone's CarPlay display is attached and the view should show it (the window sets it
    /// once the API's `carplay` attached it, and clears it to show the iPhone again).
    pub carplay: AtomicBool,
    /// The capture thread presents the CarPlay display now (it follows [`Shared::carplay`] once
    /// that display has rendered): the size, touches and body are CarPlay's.
    pub showing_carplay: AtomicBool,
    /// The window wants each frame's blank verdict ([`Shared::blank`]): set while a foldable's
    /// posture change is under way in the 3D view (`sim_core::screen_hold`), so the capture
    /// thread reads the screen's pixels only then.
    pub watch_blank: AtomicBool,
    /// The frame presented last shows nothing (the screen shown reads black on a sparse grid),
    /// as read just before it was presented; false while [`Shared::watch_blank`] is clear.
    pub blank: AtomicBool,
    /// The orientation this window just asked the device for, the turn the screen shown takes
    /// there, and when to stop waiting for the device to report it: reads that disagree until
    /// then are stale, not a turn back.
    pending: Mutex<Option<Pending>>,
    /// Wakes the window the device is in, which changes as it pops out and back in.
    waker: Mutex<Option<rune::Waker>>,
}

impl Shared {
    /// The window [`Shared::wake`] wakes from now on: the one the device moved to (a pop-out,
    /// or the main window again).
    pub fn set_waker(&self, waker: rune::Waker) {
        // The replaced waker drops after the lock is let go.
        let old = self.waker.lock().map(|mut w| w.replace(waker));
        drop(old);
    }

    /// Wakes the window that shows the device (the screen changed size).
    pub fn wake(&self) {
        let waker = self.waker.lock().ok().and_then(|w| w.clone());
        if let Some(wake) = waker {
            wake();
        }
    }

    /// Stops asking for the CarPlay display: the capture thread shows the iPhone's screen again.
    /// Whether it was asked for.
    pub fn leave_carplay(&self) -> bool {
        self.carplay.swap(false, Ordering::Relaxed)
    }

    /// The screen's size as it's shown: the panel's, turned as the device is.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.panel_size().map(|size| self.rotation().turned(size))
    }

    /// The framebuffer's own size, which touches are normalized on.
    pub fn panel_size(&self) -> Option<(u32, u32)> {
        match self.size.load(Ordering::Relaxed) {
            0 => None,
            v => Some((v >> 16, v & 0xffff)),
        }
    }

    pub fn rotation(&self) -> Rotation {
        Rotation::from_quarters(self.turn.load(Ordering::Relaxed))
    }

    /// Records the device's turn; whether it changed (the window then redraws and refits).
    pub fn set_rotation(&self, turn: Rotation) -> bool {
        self.turn.swap(turn.quarters(), Ordering::Relaxed) != turn.quarters()
    }

    /// Follows the screen's turn as the capture thread read it (`sim_api::upright_turn`): `None`
    /// (no screen to read) keeps the turn, and CarPlay's display, which never turns, shows
    /// upright. Whether the turn changed.
    pub fn follow(&self, turn: Option<Rotation>, carplay: bool) -> bool {
        self.follow_at(turn, carplay, Instant::now())
    }

    /// [`Shared::follow`] at `now`: while a Rotate of this window is pending, a read that
    /// disagrees with the turn it expects is the device not having caught up yet, and is ignored
    /// until the device reports it or the hold passes.
    pub fn follow_at(&self, turn: Option<Rotation>, carplay: bool, now: Instant) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        match (carplay, turn) {
            (true, _) => {
                *pending = None;
                self.set_rotation(Rotation::Deg0)
            }
            (false, Some(t)) => {
                if let Some(p) = *pending {
                    if t != p.turn && now < p.until {
                        return false;
                    }
                    *pending = None;
                }
                self.set_rotation(t)
            }
            (false, None) => false,
        }
    }

    /// The orientation a Rotate at `now` starts from: the one still pending from an earlier
    /// Rotate (the device may not report it yet), else the device's own (`read`), else the turn
    /// shown.
    pub fn rotate_from(&self, read: impl FnOnce() -> Option<Orientation>, now: Instant) -> Orientation {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner()).filter(|p| now < p.until);
        pending
            .map(|p| p.target)
            .or_else(read)
            .unwrap_or_else(|| Orientation::ALL[self.rotation().quarters() as usize % Orientation::ALL.len()])
    }

    /// This window asked the device for `next`, where the screen shown turns `turn` ([`turn_at`]):
    /// turns the screen at once and holds the turn against stale reads until [`Shared::follow_at`]
    /// sees the device report it, or `hold` passes. Whether the turn changed.
    pub fn turned_to(&self, next: Orientation, turn: Rotation, carplay: bool, now: Instant, hold: Duration) -> bool {
        if carplay {
            return self.follow_at(Some(Rotation::Deg0), true, now);
        }
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pending { target: next, turn, until: now + hold });
        self.set_rotation(turn)
    }

    /// The device answered the Rotate to `target` at `now` (an API call that ran for a while): a
    /// read that still disagrees is stale only for [`TURN_SETTLE`] from now.
    pub fn settled(&self, target: Orientation, now: Instant) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pending.as_mut().filter(|p| p.target == target) {
            p.until = p.until.min(now + TURN_SETTLE);
        }
    }

    /// The Rotate to `target` failed: the next read is the truth again.
    pub fn abandon_turn(&self, target: Orientation) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_some_and(|p| p.target == target) {
            *pending = None;
        }
    }
}

/// The iOS side on hosts without the simulator service: no devices, and no way to get one.
#[cfg(not(target_os = "macos"))]
mod unavailable {
    use std::convert::Infallible;
    use std::sync::Arc;

    use rune::NativeSurface;
    use sim_core::device::DeviceInfo;
    use sim_core::frame::Frame;
    use sim_core::gesture::Phase;
    use sim_core::hid::{Button, Direction, KeyStroke};

    use super::Shared;

    const REASON: &str = "iOS simulator devices need a macOS host with Xcode";

    /// Never constructed: there is no simulator service to connect to.
    pub struct Context(Infallible);

    impl Context {
        pub fn new() -> Result<Self, String> {
            Err(REASON.into())
        }
    }

    /// Never constructed; its methods exist so the window compiles unchanged.
    pub struct Live {
        pub udid: String,
        pub shared: Arc<Shared>,
        pub dark: bool,
        never: Infallible,
    }

    impl Live {
        pub fn connect(ctx: &Context, _: &str, _: NativeSurface, _: rune::Waker) -> Result<Self, String> {
            match ctx.0 {}
        }

        pub fn touch(&self, _: f32, _: f32, _: Phase) {
            match self.never {}
        }

        pub fn button(&self, _: Button, _: Direction) {
            match self.never {}
        }

        pub fn crown(&self, _: i32) {
            match self.never {}
        }

        pub fn rotate(&mut self) {
            match self.never {}
        }

        pub fn set_visible(&self, _: bool) {
            match self.never {}
        }

        pub fn data_path(&self) -> String {
            match self.never {}
        }

        pub fn capture(&self) -> Result<Frame, String> {
            match self.never {}
        }

        pub fn strokes(&self, _: &[KeyStroke]) {
            match self.never {}
        }

        pub fn toggle_appearance(&mut self) {
            match self.never {}
        }

        pub fn shutdown(&self) -> Result<(), String> {
            match self.never {}
        }
    }

    pub fn open_context() -> Result<Context, String> {
        Context::new()
    }

    pub fn list(ctx: &Context) -> Result<Vec<DeviceInfo>, String> {
        match ctx.0 {}
    }

    /// Nothing can boot here.
    pub fn boot(_: &str) -> Result<(), String> {
        Err(REASON.into())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::Shared;

    /// #800: the window follows the device's orientation, whoever turned it: the shown size
    /// turns, touches land on the panel pixel shown under them, and an unreadable read (or a
    /// device lying flat) keeps the turn. CarPlay's display shows upright.
    #[test]
    fn the_screen_follows_the_devices_orientation() {
        use sim_core::gesture::ScreenEdge;
        use sim_core::hid::Orientation;
        use sim_core::rotation::Rotation;

        let shared = Shared::default();
        assert_eq!(shared.size(), None);
        shared.size.store((1206 << 16) | 2622, Ordering::Relaxed);
        assert!(!shared.follow(Some(Orientation::Portrait.rotation()), false), "portrait is where it starts");
        // A touch lands where the window's whole turn puts it on the panel (`crate::live_point_of`).
        let at = |p| crate::live_point_of(shared.rotation(), shared.panel_size(), p, Some(ScreenEdge::Top));
        assert_eq!((shared.size(), at((10.0, 20.0))), (Some((1206, 2622)), ((10.0, 20.0), Some(ScreenEdge::Top))));
        assert!(shared.follow(Some(Orientation::LandscapeRight.rotation()), false), "turned from outside the window");
        assert_eq!((shared.rotation(), shared.size(), shared.panel_size()), (Rotation::Deg90, Some((2622, 1206)), Some((1206, 2622))));
        // The top-left of the screen shown is the panel's bottom-left; the top edge its left.
        assert_eq!(at((0.0, 0.0)), ((0.0, 2621.0), Some(ScreenEdge::Left)));
        assert!(!shared.follow(None, false), "no screen to read keeps the turn");
        assert_eq!(shared.rotation(), Rotation::Deg90);
        assert!(shared.follow(Some(Orientation::LandscapeRight.rotation()), true), "CarPlay's display shows upright");
        assert_eq!(shared.size(), Some((1206, 2622)));
        assert!(shared.follow(Some(Orientation::LandscapeLeft.rotation()), false));
        assert_eq!((shared.size(), at((0.0, 0.0)).0), (Some((2622, 1206)), (1205.0, 0.0)));
    }

    /// A Rotate turns the window at once and holds the turn against reads from before the device
    /// caught up (it lags the request by milliseconds), so a look in between neither turns it
    /// back and forward again nor loses a quick second Rotate. A read that never agrees gives up
    /// after the settle time.
    #[test]
    fn a_rotate_holds_against_stale_reads() {
        use sim_core::hid::Orientation;
        use sim_core::rotation::Rotation;
        use std::time::{Duration, Instant};

        /// A device whose orientation reads lag its last set by `lag` looks.
        struct Fake {
            reported: Orientation,
            target: Orientation,
            left: u32,
            lag: u32,
        }
        impl Fake {
            fn set(&mut self, o: Orientation) {
                (self.target, self.left) = (o, self.lag);
            }
            fn read(&mut self) -> Option<Orientation> {
                if self.left == 0 {
                    self.reported = self.target;
                } else {
                    self.left -= 1;
                }
                Some(self.reported)
            }
        }
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let shared = Shared::default();
        let mut dev = Fake { reported: Orientation::Portrait, target: Orientation::Portrait, left: 0, lag: 3 };
        let mut turns = 0;
        // One Rotate, the device three looks behind: the window turns once, never back.
        let next = shared.rotate_from(|| dev.read(), ms(0)).clockwise();
        dev.set(next);
        turns += u32::from(shared.turned_to(next, next.rotation(), false, ms(0), super::TURN_SETTLE));
        for i in 1..=6 {
            let read = dev.read();
            turns += u32::from(shared.follow_at(read.map(Orientation::rotation), false, ms(i * 25)));
        }
        assert_eq!((turns, shared.rotation()), (1, Rotation::Deg90));
        // Two quick Rotates before the device reports the first: two turns.
        let mut dev = Fake { reported: Orientation::Portrait, target: Orientation::Portrait, left: 0, lag: 100 };
        let shared = Shared::default();
        let mut turns = 0;
        let a = shared.rotate_from(|| dev.read(), ms(0)).clockwise();
        dev.set(a);
        turns += u32::from(shared.turned_to(a, a.rotation(), false, ms(0), super::TURN_SETTLE));
        let b = shared.rotate_from(|| dev.read(), ms(10)).clockwise();
        dev.set(b);
        turns += u32::from(shared.turned_to(b, b.rotation(), false, ms(10), super::TURN_SETTLE));
        assert_eq!((turns, shared.rotation()), (2, Rotation::Deg180));
        // The device never reports it: the settle time ends, and its own state wins again.
        assert!(!shared.follow_at(Some(Rotation::Deg0), false, ms(100)), "still held");
        assert!(shared.follow_at(Some(Rotation::Deg0), false, ms(10) + super::TURN_SETTLE), "gave up");
        assert_eq!(shared.rotation(), Rotation::Deg0);
    }

    /// An iPhone Duo's Rotate goes through the API's `rotate` (#880, #912), a display-tool sweep
    /// that runs for a while: the window shows the turn the API will read at once and holds it
    /// through the call, then for [`super::TURN_SETTLE`] after its answer; a quick second press
    /// turns on from the first. A failed call lets the device's own turn show again.
    #[test]
    fn a_duo_rotate_holds_its_turn_through_the_sweep() {
        use sim_core::form_factor::FormFactor;
        use sim_core::hid::Orientation;
        use sim_core::rotation::Rotation;
        use std::time::{Duration, Instant};

        let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
        let inner = sim_core::duo::INNER_PX;
        let ff = Some(FormFactor::Foldable);
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let shared = Shared::default();
        shared.size.store((inner.0 << 16) | inner.1, Ordering::Relaxed);
        // Portrait: the inner screen's stored quarter.
        shared.follow_at(Some(Rotation::Deg90), false, ms(0));
        let press = |at| {
            let read = || Some(super::interface_of(duo, inner, shared.rotation()));
            let next = shared.rotate_from(read, at).clockwise();
            let turn = super::turn_at(duo, ff, inner, next, shared.rotation());
            shared.turned_to(next, turn, false, at, super::SWEEP_HOLD);
            next
        };
        assert_eq!((press(ms(0)), shared.rotation()), (Orientation::LandscapeRight, Rotation::Deg180));
        // The sweep runs for two seconds; the screen still reads portrait meanwhile.
        assert!(!shared.follow_at(Some(Rotation::Deg90), false, ms(1500)), "held through the sweep");
        // A second press during it turns on from landscape-right.
        assert_eq!((press(ms(1600)), shared.rotation()), (Orientation::PortraitUpsideDown, Rotation::Deg270));
        shared.settled(Orientation::LandscapeRight, ms(2000));
        assert!(!shared.follow_at(Some(Rotation::Deg180), false, ms(2100)), "the first answer doesn't end the second's hold");
        shared.settled(Orientation::PortraitUpsideDown, ms(4000));
        assert!(!shared.follow_at(Some(Rotation::Deg180), false, ms(4100)), "stale for the settle time");
        assert!(shared.follow_at(Some(Rotation::Deg90), false, ms(4000) + super::TURN_SETTLE), "then the device's own");
        // The device reports the turn: the hold ends there.
        press(ms(5000));
        assert_eq!(shared.rotation(), Rotation::Deg180);
        assert!(!shared.follow_at(Some(Rotation::Deg180), false, ms(5100)));
        assert!(shared.follow_at(Some(Rotation::Deg90), false, ms(5200)), "reported, so a later read is a turn");
        // A failed sweep: the device's own turn shows at the next read.
        press(ms(6000));
        shared.abandon_turn(Orientation::LandscapeRight);
        assert!(shared.follow_at(Some(Rotation::Deg90), false, ms(6100)));
        assert_eq!(shared.rotation(), Rotation::Deg90);
    }

    /// A saved screenshot is turned as the window shows the device: a landscape panel frame
    /// (its top-left pixel red, the rest blue) comes out wide with the pixel where the screen's
    /// own top-left is.
    #[test]
    fn a_screenshot_is_saved_as_the_window_shows_it() {
        use sim_core::frame::Frame;
        use sim_core::hid::Orientation;

        let shared = Shared::default();
        // A 2x3 portrait panel; the red pixel is its top-left.
        let mut rgba = [0, 0, 255, 255].repeat(6);
        rgba[..4].copy_from_slice(&[255, 0, 0, 255]);
        let panel = Frame { width: 2, height: 3, rgba };
        let still = sim_core::overlay::upright(panel.clone(), shared.rotation());
        assert_eq!((still.width, still.height, still.rgba), (2, 3, panel.rgba.clone()));
        shared.follow(Some(Orientation::LandscapeRight.rotation()), false);
        let shot = sim_core::overlay::upright(panel.clone(), shared.rotation());
        assert_eq!((shot.width, shot.height), (3, 2), "wide, as the window shows it");
        // Turned a quarter clockwise, the panel's top-left is the shown screen's top-right.
        assert_eq!(&shot.rgba[2 * 4..3 * 4], &[255, 0, 0, 255]);
        assert_eq!(shot.rgba.chunks(4).filter(|p| *p == [255, 0, 0, 255]).count(), 1);
    }

    /// A pop-out has no CarPlay control, so the device leaves CarPlay as it moves out.
    #[test]
    fn leaving_carplay_clears_what_the_window_asked_for() {
        let shared = Shared::default();
        assert!(!shared.leave_carplay(), "nothing to leave");
        shared.carplay.store(true, Ordering::Relaxed);
        assert!(shared.leave_carplay());
        assert!(!shared.carplay.load(Ordering::Relaxed));
    }

    /// The capture thread wakes the window the device is in now: a pop-out once it's moved
    /// there, the main window again once it's back, never both.
    #[test]
    fn the_capture_thread_wakes_the_window_that_shows_the_device() {
        let shared = Shared::default();
        shared.wake();
        let (main, popout) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let waker = |n: &Arc<AtomicUsize>| -> rune::Waker {
            let n = n.clone();
            Arc::new(move || {
                n.fetch_add(1, Ordering::Relaxed);
            })
        };
        shared.set_waker(waker(&main));
        shared.wake();
        shared.set_waker(waker(&popout));
        shared.wake();
        shared.wake();
        assert_eq!((main.load(Ordering::Relaxed), popout.load(Ordering::Relaxed)), (1, 2));
    }
}
