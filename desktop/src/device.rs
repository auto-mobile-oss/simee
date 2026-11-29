//! The live device a window shows. iOS devices come from the simulator service, which exists only
//! on macOS; elsewhere the iOS side lists no devices and never connects, so the window, its
//! headless scenes and its tests still build and run.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use sim_core::gesture::ScreenEdge;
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

/// Shared between the UI and the capture thread.
#[derive(Default)]
pub struct Shared {
    pub stop: AtomicBool,
    /// Device framebuffer size in pixels, packed `w << 16 | h`; 0 until the first frame. The
    /// framebuffer is the panel's: it keeps its size as the device turns ([`Shared::turn`]).
    pub size: AtomicU32,
    /// How far the panel's picture turns clockwise to show upright, in quarter turns: the
    /// device's orientation, whoever set it (this window, the CLI, the API, MCP, Simulator.app),
    /// as the capture thread last read it (#800). 0 while CarPlay's display shows.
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
    /// The orientation this window just asked the device for, with when to stop waiting for the
    /// device to report it: reads that disagree until then are stale, not a turn back.
    pending: Mutex<Option<(Orientation, Instant)>>,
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

    /// Follows the device's orientation as the capture thread read it: `None` (unreadable, or the
    /// device lying face up or down) keeps the turn, and CarPlay's display, which never turns,
    /// shows upright. Whether the turn changed.
    pub fn follow(&self, orientation: Option<Orientation>, carplay: bool) -> bool {
        self.follow_at(orientation, carplay, Instant::now())
    }

    /// [`Shared::follow`] at `now`: while a Rotate of this window is pending, a read that
    /// disagrees with it is the device not having caught up yet, and is ignored until the device
    /// reports the target or [`TURN_SETTLE`] passes.
    pub fn follow_at(&self, orientation: Option<Orientation>, carplay: bool, now: Instant) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        match (carplay, orientation) {
            (true, _) => {
                *pending = None;
                self.set_rotation(Rotation::Deg0)
            }
            (false, Some(o)) => {
                if let Some((target, until)) = *pending {
                    if o != target && now < until {
                        return false;
                    }
                    *pending = None;
                }
                self.set_rotation(o.rotation())
            }
            (false, None) => false,
        }
    }

    /// The orientation a Rotate at `now` starts from: the one still pending from an earlier
    /// Rotate (the device may not report it yet), else the device's own (`read`), else the turn
    /// shown.
    pub fn rotate_from(&self, read: impl FnOnce() -> Option<Orientation>, now: Instant) -> Orientation {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner()).filter(|(_, until)| now < *until);
        pending
            .map(|(o, _)| o)
            .or_else(read)
            .unwrap_or_else(|| Orientation::ALL[self.rotation().quarters() as usize % Orientation::ALL.len()])
    }

    /// This window asked the device for `next`: turns the screen at once and holds the turn
    /// against stale reads until [`Shared::follow_at`] sees the device report it. Whether the
    /// turn changed.
    pub fn turned_to(&self, next: Orientation, carplay: bool, now: Instant) -> bool {
        if carplay {
            return self.follow_at(Some(next), true, now);
        }
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some((next, now + TURN_SETTLE));
        self.set_rotation(next.rotation())
    }

    /// A frame of the panel turned as the window shows it, for a saved screenshot (the
    /// framebuffer keeps the panel's orientation, so a landscape iPhone's frame is sideways).
    pub fn upright(&self, frame: sim_core::frame::Frame) -> sim_core::frame::Frame {
        let turn = self.rotation();
        if turn == Rotation::Deg0 {
            return frame;
        }
        let mut rgba = vec![0; frame.rgba.len()];
        let (width, height) = sim_core::rotation::rotate_rgba_into(&frame.rgba, frame.width, frame.height, turn, &mut rgba);
        sim_core::frame::Frame { width, height, rgba }
    }

    /// The panel's edge along the shown screen's `edge` (a drag in from the bezel).
    pub fn to_panel_edge(&self, edge: ScreenEdge) -> ScreenEdge {
        self.rotation().screen_edge_to_panel(edge)
    }

    /// A point in the shown screen's pixels as the panel pixel under it, where the digitizer
    /// (fixed to the panel) takes it.
    pub fn to_panel(&self, x: f32, y: f32) -> (f32, f32) {
        let turn = self.rotation();
        match self.panel_size() {
            Some(panel) if turn != Rotation::Deg0 => {
                let (px, py) = turn.screen_to_panel((f64::from(x), f64::from(y)), panel);
                // The pixel's centre: a drag keeps its sub-pixel steps to a pixel at most.
                (px as f32 + 0.5, py as f32 + 0.5)
            }
            _ => (x, y),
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
        assert!(!shared.follow(Some(Orientation::Portrait), false), "portrait is where it starts");
        assert_eq!((shared.size(), shared.to_panel(10.0, 20.0)), (Some((1206, 2622)), (10.0, 20.0)));
        assert!(shared.follow(Some(Orientation::LandscapeRight), false), "turned from outside the window");
        assert_eq!((shared.rotation(), shared.size(), shared.panel_size()), (Rotation::Deg90, Some((2622, 1206)), Some((1206, 2622))));
        // The top-left of the screen shown is the panel's bottom-left; the top edge its left.
        assert_eq!(shared.to_panel(0.0, 0.0), (0.5, 2621.5));
        assert_eq!(shared.to_panel_edge(ScreenEdge::Top), ScreenEdge::Left);
        assert!(!shared.follow(None, false), "face up keeps the turn");
        assert_eq!(shared.rotation(), Rotation::Deg90);
        assert!(shared.follow(Some(Orientation::LandscapeRight), true), "CarPlay's display shows upright");
        assert_eq!(shared.size(), Some((1206, 2622)));
        assert!(shared.follow(Some(Orientation::LandscapeLeft), false));
        assert_eq!((shared.size(), shared.to_panel(0.0, 0.0)), (Some((2622, 1206)), (1205.5, 0.5)));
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
        turns += u32::from(shared.turned_to(next, false, ms(0)));
        for i in 1..=6 {
            let read = dev.read();
            turns += u32::from(shared.follow_at(read, false, ms(i * 25)));
        }
        assert_eq!((turns, shared.rotation()), (1, Rotation::Deg90));
        // Two quick Rotates before the device reports the first: two turns.
        let mut dev = Fake { reported: Orientation::Portrait, target: Orientation::Portrait, left: 0, lag: 100 };
        let shared = Shared::default();
        let mut turns = 0;
        let a = shared.rotate_from(|| dev.read(), ms(0)).clockwise();
        dev.set(a);
        turns += u32::from(shared.turned_to(a, false, ms(0)));
        let b = shared.rotate_from(|| dev.read(), ms(10)).clockwise();
        dev.set(b);
        turns += u32::from(shared.turned_to(b, false, ms(10)));
        assert_eq!((turns, shared.rotation()), (2, Rotation::Deg180));
        // The device never reports it: the settle time ends, and its own state wins again.
        assert!(!shared.follow_at(Some(Orientation::Portrait), false, ms(100)), "still held");
        assert!(shared.follow_at(Some(Orientation::Portrait), false, ms(10) + super::TURN_SETTLE), "gave up");
        assert_eq!(shared.rotation(), Rotation::Deg0);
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
        let still = shared.upright(panel.clone());
        assert_eq!((still.width, still.height, still.rgba), (2, 3, panel.rgba.clone()));
        shared.follow(Some(Orientation::LandscapeRight), false);
        let shot = shared.upright(panel.clone());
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
