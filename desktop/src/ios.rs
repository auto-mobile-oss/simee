//! A live iOS device: a capture thread that presents its framebuffer (an iPhone's CarPlay display
//! in its place while that shows), and the HID session input goes to. Everything except the
//! capture thread lives on the UI thread. macOS only.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use std::time::Instant;

use crate::scan::{ScanCause, ScanError};
use rune::NativeSurface;
use rune::native_surface::macos::PixelBuffer;
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::duo::{Look, Screen, Step};
use sim_core::geometry::{Point, Size};
use sim_core::gesture::Phase;
use sim_core::hid::{Button, CROWN_UNITS_PER_TICK, KEY_LEFT_SHIFT, KeyStroke};
use sim_core::hid::{Direction, Orientation};
use sim_core::pacing::{Pacer, Pacing};
pub use sim_coresim::Context;
use sim_coresim::{Appearance, Device, Display, Frame, FrameWatch, Hid, Surface};

use crate::device::Shared;

/// A connected, booted device.
pub struct Live {
    pub udid: String,
    device: Device,
    hid: Option<Hid>,
    pub shared: Arc<Shared>,
    capture: Option<JoinHandle<()>>,
    /// Set when input goes out, so the capture thread looks for its response at once.
    kicked: Arc<AtomicBool>,
    /// Set while the window is hidden: the capture thread drops its frame watch and parks.
    hidden: Arc<AtomicBool>,
    pub dark: bool,
    /// Where the touch in progress goes, so a switch of screen mid-drag lifts the old one.
    route: std::sync::Mutex<TouchRoute>,
    /// Where the two-finger gesture in progress goes (#1176), the same way.
    pair_route: std::sync::Mutex<TouchRoute<[Point; 2]>>,
    /// An iPhone Duo's rotate thread ([`crate::device::spawn_rotator`]), started at its first
    /// Rotate; dropped (its queue closed, never waited for) with this connection.
    rotator: Option<crate::device::Rotator>,
    /// This window driving the device: its keys type the host's layout until this, the last field,
    /// drops after the capture thread stopped and puts the device's own back (#1244).
    _keyboard: crate::keyboard_follow::Hold,
}

impl Live {
    /// Connects to a booted device and starts presenting its screen in `native`.
    pub fn connect(ctx: &Context, udid: &str, native: NativeSurface, waker: rune::Waker) -> Result<Self, String> {
        let device = ctx.device(udid).map_err(|e| e.to_string())?;
        let hid = device.hid().map_err(|e| e.to_string())?;
        let shared = Arc::new(Shared::default());
        shared.set_waker(waker);
        let kicked = Arc::new(AtomicBool::new(false));
        let hidden = Arc::new(AtomicBool::new(false));
        let capture = spawn_capture(udid.to_owned(), native, shared.clone(), kicked.clone(), hidden.clone())?;
        // Its keys type the host's layout while a window drives it (#1244); the drop restores it.
        let keyboard = crate::keyboard_follow::Hold::new(udid);
        Ok(Self {
            udid: udid.to_owned(),
            device,
            hid: Some(hid),
            shared,
            capture: Some(capture),
            kicked,
            hidden,
            dark: false,
            route: std::sync::Mutex::default(),
            pair_route: std::sync::Mutex::default(),
            rotator: None,
            _keyboard: keyboard,
        })
    }

    fn screen(&self) -> Option<Size> {
        self.shared.panel_size().map(|(w, h)| Size::new(f64::from(w), f64::from(h)))
    }

    /// The window went off screen or came back (#205). Hidden, the capture thread drops its frame
    /// watch and parks: no safety poll, no surface lookup, no present. Shown again, it looks at the
    /// surface at once and presents the frame there now.
    pub fn set_visible(&self, visible: bool) {
        show(&self.hidden, self.capture.as_ref().map(JoinHandle::thread), visible);
    }

    /// Input went out: wake the capture thread to look for the response.
    fn kick(&self) {
        self.kicked.store(true, Ordering::Relaxed);
        if let Some(t) = &self.capture {
            t.thread().unpark();
        }
    }

    /// Sends a touch at a point given in the panel's pixels (as stored: the window undoes the turn
    /// it shows, `crate::live_point_of`), on the screen shown (an iPhone Duo's inner screen while
    /// it is unfolded, the CarPlay display while it shows, through its HID service).
    pub fn touch(&self, x: f32, y: f32, phase: Phase) {
        let (Some(hid), Some(screen)) = (&self.hid, self.screen()) else { return };
        // A recording's video and the API's taps are upright, so this is too. Recordings from before #6297 have the
        // panel's point here, and nothing in them tells the two apart: a click of theirs on a turned screen (an iPhone
        // Duo's inner one always is) reads as an upright point and is drawn in the wrong place. Clicks on an unturned
        // screen and everything the API sent read right.
        let (turn, raw) = self.shared.view();
        let (up_x, up_y) = crate::upright_point_of(turn, raw, (x, y));
        crate::record::note_touch(&self.udid, up_x, up_y, phase);
        let at = screen.normalize(Point::new(f64::from(x), f64::from(y)));
        let carplay = self.shared.showing_carplay.load(Ordering::Relaxed);
        let target = Target::of(carplay, self.shared.screen_id.load(Ordering::Relaxed));
        let routed = self.route.lock().map(|mut r| r.route(target, at, phase)).unwrap_or_default();
        self.send_touches(hid, routed);
    }

    /// Sends a touch at a point given in the CarPlay display's own pixels, whichever screen the
    /// window shows: a head unit drawn beside the iPhone in the 3D view (#506, #1220) is that
    /// display, and a tap on it is a touch on it.
    pub fn carplay_touch(&self, x: f32, y: f32, phase: Phase) {
        let Some(hid) = &self.hid else { return };
        crate::record::note_carplay_touch(&self.udid, x, y, phase);
        let size = Size::new(f64::from(sim_core::carplay::WIDTH), f64::from(sim_core::carplay::HEIGHT));
        let at = size.normalize(Point::new(f64::from(x), f64::from(y)));
        let routed = self.route.lock().map(|mut r| r.route(Target::CarPlay, at, phase)).unwrap_or_default();
        self.send_touches(hid, routed);
    }

    /// Sends two fingers at once at points given in the panel's pixels, as [`Live::touch`] takes
    /// one (#1176): the HID builder's second point ([`Hid::touch_pair`]) on the screen shown,
    /// routed as a single touch is ([`TouchRoute`]): the digitizer that took the press gets the
    /// moves and the release, and a switch of screen mid-gesture (CarPlay coming up, an iPhone
    /// Duo's fold) lifts both fingers there. The CarPlay display takes one finger, so a pair
    /// goes nowhere while it shows.
    pub fn touch_pair(&self, a: (f32, f32), b: (f32, f32), phase: Phase) {
        let (Some(hid), Some(screen)) = (&self.hid, self.screen()) else { return };
        let at = |(x, y): (f32, f32)| screen.normalize(Point::new(f64::from(x), f64::from(y)));
        let target = Target::of(self.shared.showing_carplay.load(Ordering::Relaxed), self.shared.screen_id.load(Ordering::Relaxed));
        let routed = self.pair_route.lock().map(|mut r| r.route(target, [at(a), at(b)], phase)).unwrap_or_default();
        for (target, [a, b], phase) in routed {
            let Some(screen_id) = pair_digitizer(target) else { continue };
            if let Err(e) = hid.touch_pair(screen_id, a, b, phase) {
                dlog!("touch pair: {e}");
            }
        }
        self.kick();
    }

    fn send_touches(&self, hid: &Hid, routed: Vec<(Target, Point, Phase)>) {
        for (target, at, phase) in routed {
            let sent = match target {
                Target::CarPlay => hid.carplay_touch(at, phase),
                Target::Main => hid.touch(at, phase),
                Target::Screen(id) => hid.screen_touch(id, at, phase, None),
            };
            if let Err(e) = sent {
                dlog!("touch: {e}");
            }
        }
        self.kick();
    }

    /// Presses or releases a hardware button. Callers schedule the release so the UI never sleeps.
    pub fn button(&self, button: Button, direction: Direction) -> Result<(), String> {
        let Some(hid) = &self.hid else { return Ok(()) };
        crate::record::note_button(&self.udid, &format!("{button:?}").to_lowercase(), direction);
        let sent = hid.button(button, direction).map_err(|e| e.to_string());
        self.kick();
        sent
    }

    /// Turns an Apple Watch's Digital Crown by rotary ticks (negative turns back).
    pub fn crown(&self, ticks: i32) -> Result<(), String> {
        let Some(hid) = &self.hid else { return Ok(()) };
        crate::record::note_rotary(&self.udid, ticks);
        let sent = hid.crown(f64::from(ticks) * CROWN_UNITS_PER_TICK).map_err(|e| e.to_string());
        self.kick();
        sent
    }

    /// Rotates the device 90° clockwise from the orientation it's in, whoever set it (#800), and
    /// turns the screen at once to the turn the API will read there (the capture thread's next
    /// read agrees). An iPhone Duo turns through the API's `rotate` (#880): SpringBoard takes its
    /// inner screen's orientation only from a display-tool sweep to where the hinge already is,
    /// which runs for a moment in the device, so it goes on this device's rotate thread, never
    /// blocking this one, the latest press only (a held ⌘→ sends two sweeps, not twenty). Any
    /// other device takes the orientation event directly: one message, milliseconds, what the
    /// API's `rotate` sends it too.
    pub fn rotate(&mut self) -> Result<(), String> {
        let now = Instant::now();
        let info = self.device.info();
        let carplay = self.shared.showing_carplay.load(Ordering::Relaxed);
        let (shown, raw) = self.shared.view();
        let raw = raw.unwrap_or_default();
        if sim_core::duo::folds(&info.device_type_id) && !carplay {
            // Never blocks: the sweep runs on the rotate thread, which sends only the latest press.
            let (press, next, changed) = crate::device::press_duo(&self.shared, &info.device_type_id, info.form_factor, raw, now);
            if changed {
                self.shared.wake();
            }
            let (udid, shared) = (self.udid.clone(), self.shared.clone());
            let pushed = crate::device::push_press(&mut self.rotator, || api_rotator(udid, shared), press, next);
            self.kick();
            if !pushed {
                self.shared.abandon_turn(press);
                return Err("no rotate thread".into());
            }
            return Ok(());
        }
        let result = {
            let next = self.shared.rotate_from(|| self.device.orientation().ok().flatten(), now).clockwise();
            let turn = crate::device::turn_at(&info.device_type_id, info.form_factor, raw, next, shown);
            self.device.set_orientation(next).map(|()| {
                if self.shared.turned_to(next, turn, carplay, now, crate::device::TURN_SETTLE) {
                    self.shared.wake();
                }
            })
        };
        self.kick();
        result.map_err(|e| e.to_string())
    }

    /// The device's data directory on the host.
    pub fn data_path(&self) -> String {
        self.device.data_path()
    }

    /// Copies the current frame of the screen shown (for saving screenshots).
    pub fn capture(&self) -> Result<Frame, String> {
        if self.shared.showing_carplay.load(Ordering::Relaxed) {
            return self.device.external_display().and_then(|d| d.capture()).map_err(|e| e.to_string());
        }
        let (main, inner) = self.device.builtin_displays().map_err(|e| e.to_string())?;
        let shown = self.shared.screen_id.load(Ordering::Relaxed);
        let display = inner.filter(|d| shown != 0 && d.screen_id() == Some(shown)).unwrap_or(main);
        display.capture().map_err(|e| e.to_string())
    }

    pub fn strokes(&self, strokes: &[KeyStroke]) {
        let Some(hid) = &self.hid else { return };
        crate::record::note_strokes(&self.udid, strokes);
        for s in strokes {
            let r = (|| {
                if s.shift {
                    hid.key(KEY_LEFT_SHIFT, Direction::Down)?;
                }
                hid.key(s.usage, Direction::Down)?;
                hid.key(s.usage, Direction::Up)?;
                if s.shift {
                    hid.key(KEY_LEFT_SHIFT, Direction::Up)?;
                }
                Ok::<(), sim_coresim::Error>(())
            })();
            if let Err(e) = r {
                dlog!("key: {e}");
            }
        }
        self.kick();
    }

    pub fn toggle_appearance(&mut self) -> Result<(), String> {
        self.dark = !self.dark;
        let mode = if self.dark { Appearance::Dark } else { Appearance::Light };
        let set = self.device.set_appearance(mode).map_err(|e| e.to_string());
        self.kick();
        set
    }

    pub fn shutdown(&self) -> Result<(), String> {
        sim_api::shutdown_device(&self.device)
    }
}

/// An iPhone Duo's rotate thread ([`crate::device::spawn_rotator`]) over the API's `rotate`, on
/// a session it opens on that thread.
fn api_rotator(udid: String, shared: Arc<Shared>) -> Option<crate::device::Rotator> {
    crate::device::spawn_rotator(shared, move || {
        let mut session = sim_api::Session::default();
        move |next: Orientation| {
            let params = serde_json::json!({"device": udid, "orientation": next.as_str()});
            sim_api::call_method(&mut session, "rotate", &params).map(drop)
        }
    })
}

impl Drop for Live {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Closes the rotate queue without waiting for a sweep in progress (#912 review).
        self.rotator = None;
        self.hid = None;
        if let Some(t) = self.capture.take() {
            t.thread().unpark();
            t.join().ok();
        }
    }
}

/// Shows the device framebuffer without copying it: wraps its IOSurface once (again when the
/// device swaps surfaces, e.g. on rotation) and re-presents it whenever its seed changes. The
/// device announces each frame (the display's frame callback wakes this thread), so a still screen
/// costs a safety look every 100 ms; without announcements (or once they stop matching the seed)
/// it polls, fast while the screen changes and backing off to 32 ms when still, and input from
/// the window wakes it at once. A size change wakes the window the device is in now
/// ([`Shared::wake`]). The thread opens its own service connection: service objects stay on the
/// thread that made them.
///
/// While the window asks for an iPhone's CarPlay display ([`Shared::carplay`]) it presents that
/// display's surface instead, the same way and as soon as it has rendered, and says so
/// ([`Shared::showing_carplay`]); its frame callback replaces the iPhone's. Whether that TVOut
/// surface's seed counts its frames is unmeasured (#505), so until its seed is seen to move its
/// contents' hash (read in place, never copied) is compared at the 250 ms check, and if they change
/// under a still seed the hash tells its frames from then on ([`Change`]). Either way the view
/// samples the surface itself: no pixel is copied to show it.
///
/// While the window is hidden (`hidden`, [`Live::set_visible`]) the thread drops its frame watch
/// and parks with no timeout ([`hold`]); shown again, it watches the screen presented again and
/// looks at its surface and presents its frame at once ([`look_again`]).
fn spawn_capture(
    udid: String,
    native: NativeSurface,
    shared: Arc<Shared>,
    kicked: Arc<AtomicBool>,
    hidden: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name("simee-capture".into())
        .spawn(move || {
            let opened = open().and_then(|c| c.device(&udid)).and_then(|d| d.builtin_displays().map(|(m, i)| (d, m, i)));
            let (device, main, inner) = match opened {
                Ok(d) => d,
                Err(e) => return dlog!("capture: {e}"),
            };
            // Only an iPhone or iPad turns; a watch, TV or headset keeps its panel's orientation.
            let turns = device.info().form_factor.is_none_or(sim_core::rotation::turns);
            let announced = Arc::new(AtomicBool::new(false));
            let watch_frames = |display: &Display| {
                let (announced, this) = (announced.clone(), std::thread::current());
                display.watch_frames(move || {
                    announced.store(true, Ordering::Release);
                    this.unpark();
                })
            };
            let mut watch = watch_frames(&main);
            // An iPhone Duo's inner screen announces its frames too; without, the safety look finds them.
            let mut inner_watch = inner.as_ref().and_then(|d| watch_frames(d).ok());
            let mut shown = Screen::Outer;
            let mut pacer = pacer_for(&watch, Instant::now());
            // The CarPlay display while it is presented, and how its frames (or the iPhone's) are told.
            let mut carplay: Option<Display> = None;
            let mut change = Change::Seed;
            let mut verify = false;
            let mut hash_rate = HashRate::new();
            let mut current: Option<(Surface, PixelBuffer)> = None;
            let mut last_seed = None;
            let mut frame_id = 0u64;
            let mut next_check = Instant::now();
            let mut watched_blank = false;
            let mut turn_hold = sim_core::duo::TurnHold::default();
            // The view showed no screen of the device's own (CarPlay's, or none yet): the next
            // read is the turn.
            let mut unturned = true;
            while !shared.stop.load(Ordering::Relaxed) {
                if hidden.load(Ordering::Acquire) {
                    drop((watch, inner_watch));
                    hold(&hidden, &shared.stop, std::thread::park);
                    if shared.stop.load(Ordering::Relaxed) {
                        shared.showing_carplay.store(false, Ordering::Relaxed);
                        return native.clear();
                    }
                    watch = watch_frames(carplay.as_ref().unwrap_or(&main));
                    inner_watch = if carplay.is_some() { None } else { inner.as_ref().and_then(|d| watch_frames(d).ok()) };
                    pacer = pacer_for(&watch, Instant::now());
                    look_again(&mut next_check, &mut last_seed);
                    continue;
                }
                if kicked.swap(false, Ordering::Relaxed) {
                    pacer.kick(Instant::now());
                }
                let announced = announced.swap(false, Ordering::Acquire);
                if current.is_none() || Instant::now() >= next_check {
                    next_check = Instant::now() + Duration::from_millis(250);
                    verify = true;
                    sim_coresim::autoreleasepool(|| {
                        // CarPlay follows the window's switch: on once its display has rendered, off at once.
                        // It also notices the display going away from outside the window.
                        let switch = match carplay_switch(&shared, carplay.is_some(), || device.external_display().is_ok()) {
                            Some(Switch::Attach) => device.external_display().ok().map(Some),
                            Some(Switch::Detach | Switch::Lost) => Some(None),
                            None => None,
                        };
                        if let Some(next) = switch {
                            carplay = next;
                            current = None;
                            shared.showing_carplay.store(carplay.is_some(), Ordering::Relaxed);
                            // Only the screen presented wakes this thread with its frames.
                            watch = watch_frames(carplay.as_ref().unwrap_or(&main));
                            inner_watch = if carplay.is_some() { None } else { inner.as_ref().and_then(|d| watch_frames(d).ok()) };
                            pacer = pacer_for(&watch, Instant::now());
                            change = if carplay.is_some() { Change::Unverified(None) } else { Change::Seed };
                            unturned = true;
                        }
                        // The screen's turn, whoever turned the device (#800), by the API's own
                        // rule (#912): its interface orientation, an iPhone Duo's inner screen's
                        // stored quarter counted. Read here, off the UI thread, once per look; the
                        // window redraws only when it changed.
                        let on_carplay = carplay.is_some();
                        let read = |display: &Display, surface: &Option<Surface>| match surface {
                            Some(s) if !on_carplay && turns => Some(sim_api::upright_turn(&device, display, s.size())),
                            _ => None,
                        };
                        let (surface, mut turn) = match (&carplay, &inner) {
                            (Some(carplay), _) => (carplay.surface_handle(), None),
                            // An iPhone Duo shows the screen in use. Its fold changes the
                            // orientation every screen reports, before or after they swap
                            // (#3054): `TurnHold` keeps the turn a screen shows until the swap or
                            // the read settles, looking again soon, so no frame shows sideways.
                            (None, Some(inner)) => {
                                let screen = |s: Screen| if s == Screen::Inner { inner } else { &main };
                                let next = sim_core::duo::follow(shown, main.lit(), inner.lit());
                                let surface = screen(next).surface_handle();
                                let step = match read(screen(next), &surface) {
                                    Some(r) => {
                                        let look = match (std::mem::take(&mut unturned), next != shown) {
                                            (true, _) => Look::First,
                                            (false, true) => Look::Swap,
                                            (false, false) => Look::Same,
                                        };
                                        turn_hold.look(look, shared.rotation(), r, Instant::now())
                                    }
                                    None => Step::Keep,
                                };
                                if turn_hold.holding() {
                                    next_check = next_check.min(Instant::now() + sim_core::duo::TURN_RECHECK);
                                }
                                let (surface, turn) = match step {
                                    Step::Wait => (screen(shown).surface_handle(), None),
                                    Step::Keep => (surface, None),
                                    Step::Turn(t) => (surface, Some(t)),
                                };
                                if step != Step::Wait && next != shown {
                                    shown = next;
                                    current = None;
                                }
                                shared.screen_id.store(screen(shown).screen_id().unwrap_or(0), Ordering::Relaxed);
                                (surface, turn)
                            }
                            (None, None) => {
                                let surface = main.surface_handle();
                                let turn = read(&main, &surface);
                                (surface, turn)
                            }
                        };
                        // A new surface (a fold swapping screens) publishes its size with its turn,
                        // in one store, then wakes the window once (#912 review): no redraw or
                        // touch sees one screen's turn with the other's size. A surface that can't
                        // be wrapped keeps the old one shown, and its turn.
                        let mut raw = None;
                        if let Some(surface) = surface
                            && current.as_ref().is_none_or(|(s, _)| s.as_raw() != surface.as_raw())
                        {
                            match crate::surface::wrap(&surface) {
                                Ok(buffer) => {
                                    raw = Some(surface.size());
                                    current = Some((surface, buffer));
                                    last_seed = None;
                                }
                                Err(e) => {
                                    turn = None;
                                    dlog!("capture: {e}");
                                }
                            }
                        }
                        if shared.follow_screen(turn, raw, on_carplay) {
                            shared.wake();
                        }
                    });
                }
                let mut changed = false;
                if let Some((surface, buffer)) = &current {
                    let seed = surface.seed();
                    let first = last_seed.is_none();
                    let moved = !first && last_seed != Some(seed);
                    last_seed = Some(seed);
                    let verifying = first || std::mem::take(&mut verify);
                    let readable = hash_rate.allow(Instant::now(), verifying);
                    let contents = || {
                        let d = carplay.as_ref().filter(|_| readable)?;
                        sim_coresim::autoreleasepool(|| d.content_hash().ok()).map(|(_, h)| h)
                    };
                    let before = change;
                    let fresh = change.look(moved, verifying, contents);
                    if matches!((before, change), (Change::Unverified(_), Change::Contents(_))) {
                        dlog!("capture: the CarPlay surface's seed doesn't follow its frames; comparing its contents");
                    }
                    // While the window asks (a foldable's posture change in 3D), each frame's verdict
                    // goes before it does, and once at the ask: blank or lit (sim_body::screen_hold).
                    shared.note_blank(&mut watched_blank, first || fresh, || match (&carplay, &inner) {
                        (Some(_), _) => true,
                        (None, Some(inner)) if shown == Screen::Inner => sim_coresim::autoreleasepool(|| inner.lit()),
                        _ => sim_coresim::autoreleasepool(|| main.lit()),
                    });
                    if first || fresh {
                        changed = fresh;
                        frame_id += 1;
                        if let Err(e) = native.push(buffer.clone(), frame_id) {
                            dlog!("present: {e}");
                        }
                        shared.frames.fetch_add(1, Ordering::Relaxed);
                        if let Ok(mut m) = shared.monitor.lock() {
                            m.record(sim_core::frames::now_ns());
                        }
                    }
                }
                let trusted = pacer.trusts_announcements();
                let wait = pacer.polled(changed, announced, Instant::now());
                if trusted && !pacer.trusts_announcements() {
                    dlog!("capture: frames changed without their callback; polling");
                }
                std::thread::park_timeout(wait);
            }
            drop((watch, inner_watch));
            shared.showing_carplay.store(false, Ordering::Relaxed);
            native.clear();
        })
        .map_err(|e| e.to_string())
}

/// Marks the window hidden or shown and wakes the capture thread to act on it: drop its frame
/// watch and park, or look at its screen again.
fn show(hidden: &AtomicBool, capture: Option<&std::thread::Thread>, visible: bool) {
    if hidden.swap(!visible, Ordering::AcqRel) == visible {
        capture.inspect(|t| t.unpark());
    }
}

/// Parks the capture thread, with no timeout, while its window is hidden and it isn't stopping.
/// A wake for anything else (input's kick) parks it again.
fn hold(hidden: &AtomicBool, stop: &AtomicBool, mut park: impl FnMut()) {
    while hidden.load(Ordering::Acquire) && !stop.load(Ordering::Relaxed) {
        park();
    }
}

/// The window shows again: the next look checks the surface at once (it may have been swapped,
/// by a rotation, while hidden) and presents its frame whatever its seed, so a frame that landed as
/// the window hid shows.
fn look_again(next_check: &mut Instant, last_seed: &mut Option<u32>) {
    *next_check = Instant::now();
    *last_seed = None;
}

/// A pacer for a screen whose frame callback is `watch`: trusting its announcements when it
/// registered, polling when it didn't.
fn pacer_for(watch: &sim_coresim::Result<FrameWatch>, now: Instant) -> Pacer {
    let pacer = Pacer::new(Pacing::FRAMEBUFFER, now);
    match watch {
        Ok(_) => pacer.announcing(),
        Err(e) => {
            dlog!("capture: no frame callback ({e}); polling");
            pacer
        }
    }
}

/// How the capture thread tells a new frame of the screen it presents. The main screen's surface
/// seed counts its frames ([`Change::Seed`]). CarPlay's TVOut surface starts unverified: a seed
/// that moves makes it seeded for good; contents that change under a still seed (their hash, read
/// in place) make it [`Change::Contents`], whose every look compares the hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Seed,
    /// The contents' hash at the last verification, if one was read.
    Unverified(Option<u64>),
    /// The contents' hash at the last look.
    Contents(u64),
}

impl Change {
    /// One look: whether the seed moved since the last, whether this look verifies (an unverified
    /// surface reads its contents only then) and the contents' hash, read only when needed (`None`
    /// when unreadable). Returns whether a new frame is there.
    fn look(&mut self, moved: bool, verify: bool, hash: impl FnOnce() -> Option<u64>) -> bool {
        match *self {
            Change::Seed => moved,
            Change::Unverified(_) if moved => {
                *self = Change::Seed;
                true
            }
            Change::Unverified(_) if !verify => false,
            Change::Unverified(before) => {
                let Some(now) = hash() else { return false };
                let changed = before.is_some_and(|b| b != now);
                *self = if changed { Change::Contents(now) } else { Change::Unverified(Some(now)) };
                changed
            }
            Change::Contents(before) => {
                let Some(now) = hash() else { return false };
                *self = Change::Contents(now);
                now != before
            }
        }
    }
}

/// Where a touch on the view goes: the CarPlay display's HID service while it shows, else the
/// device's main digitizer or the screen shown by its ID (an iPhone Duo's inner screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    CarPlay,
    Main,
    Screen(u32),
}

impl Target {
    fn of(showing_carplay: bool, screen_id: u32) -> Target {
        match (showing_carplay, screen_id) {
            (true, _) => Target::CarPlay,
            (false, 0) => Target::Main,
            (false, id) => Target::Screen(id),
        }
    }
}

/// The digitizer a two-finger sample routed to `target` goes to: `Some(None)` the main one,
/// `Some(Some(id))` a screen by its ID, `None` for the CarPlay display, which takes one finger.
fn pair_digitizer(target: Target) -> Option<Option<u32>> {
    match target {
        Target::CarPlay => None,
        Target::Main => Some(None),
        Target::Screen(id) => Some(Some(id)),
    }
}

/// What the 250 ms check does about the CarPlay display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Switch {
    /// The window asked for it and it isn't presented yet.
    Attach,
    /// The window turned it off while it is presented.
    Detach,
    /// It was presented and is gone: detached from outside the window (the API's `carplay off`, a
    /// reboot, the device shutting down). The window's state is cleared with it.
    Lost,
}

/// The check's decision. `present` says whether the external display still exists (a cheap look
/// the check makes only while it presents CarPlay). A lost display clears [`Shared::carplay`], so
/// the view falls back to the iPhone as the toggle's off does and the next press attaches anew.
fn carplay_switch(shared: &Shared, presented: bool, present: impl FnOnce() -> bool) -> Option<Switch> {
    match (shared.carplay.load(Ordering::Relaxed), presented) {
        (true, false) => Some(Switch::Attach),
        (false, true) => Some(Switch::Detach),
        (true, true) if !present() => {
            shared.carplay.store(false, Ordering::Relaxed);
            Some(Switch::Lost)
        }
        _ => None,
    }
}

/// Bounds how often the contents' hash is read to the 250 ms check's cadence: the pacer may look
/// every 4 ms while a screen moves, and a hash of a whole surface is not cheap. A verification
/// (the check itself) always reads.
struct HashRate {
    last: Option<Instant>,
}

impl HashRate {
    const EVERY: Duration = Duration::from_millis(250);

    fn new() -> Self {
        Self { last: None }
    }

    fn allow(&mut self, now: Instant, verifying: bool) -> bool {
        let due = verifying || self.last.is_none_or(|t| now.saturating_duration_since(t) >= Self::EVERY);
        if due {
            self.last = Some(now);
        }
        due
    }
}

/// Routes a touch's samples to the target that took its start. A drag that spans a switch of
/// target (CarPlay on or off) lifts the old target's touch where it last was, so none is left
/// held, and the rest of that drag goes nowhere: the next touch starts on the new target. `P` is
/// one finger's point, or both of a two-finger gesture's.
struct TouchRoute<P = Point> {
    held: Option<(Target, P)>,
    /// The rest of a drag the switch cut, until its up.
    cut: bool,
}

impl<P> Default for TouchRoute<P> {
    fn default() -> Self {
        Self { held: None, cut: false }
    }
}

impl<P: Copy> TouchRoute<P> {
    /// The samples to send for one touch sample at `at` (normalized) toward `target`.
    fn route(&mut self, target: Target, at: P, phase: Phase) -> Vec<(Target, P, Phase)> {
        if phase == Phase::Down {
            self.cut = false;
        }
        let mut out = Vec::new();
        if let Some((old, last)) = self.held.filter(|(old, _)| *old != target) {
            out.push((old, last, Phase::Up));
            self.held = None;
            self.cut = true;
        }
        if self.cut {
            if phase == Phase::Up {
                self.cut = false;
            }
            return out;
        }
        self.held = (phase != Phase::Up).then_some((target, at));
        out.push((target, at, phase));
        out
    }
}

/// Connects to the device set the window is scoped to (`SIMEE_SET`; the default set without one):
/// a set that can't be used is an error, never the default set (#554).
fn open() -> sim_coresim::Result<Context> {
    let scope = crate::scope::Scope::from_env().map_err(sim_coresim::Error::Invalid)?;
    Context::open(scope.ios_set.as_deref())
}

/// [`open`] with its error as the window's status text; for a set nothing has made yet it is
/// [`ScanCause::NoSet`].
pub fn open_context() -> Result<Context, ScanError> {
    let set = crate::scope::Scope::from_env().map_err(ScanError::other)?.ios_set;
    match ScanError::unmade_set(set.as_deref()) {
        Some(e) => Err(e),
        None => open().map_err(scan_error),
    }
}

/// Whether the service answers and lists its devices, for [`crate::service_link::Link`]: the calls that
/// can block until their deadline, on a thread that holds nothing up.
pub fn probe_service() -> Result<(), ScanError> {
    open_context()?.devices().map(drop).map_err(scan_error)
}

/// A service error with its cause: the variant says it, never the text.
fn scan_error(e: sim_coresim::Error) -> ScanError {
    // Out of time, or an earlier call still is: the service may yet answer (#5898).
    if matches!(e, sim_coresim::Error::TimedOut { .. } | sim_coresim::Error::Stuck { .. }) {
        return crate::service_link::waiting();
    }
    let cause = match &e {
        sim_coresim::Error::Setup(_) => ScanCause::Xcode,
        sim_coresim::Error::Unavailable(_) => ScanCause::Service,
        _ => ScanCause::Other,
    };
    ScanError::new(cause, e.to_string())
}

/// Lists devices for the picker. Errors become an empty list plus a message.
pub fn list(ctx: &Context) -> Result<Vec<DeviceInfo>, ScanError> {
    let mut devices: Vec<DeviceInfo> = ctx.devices().map_err(scan_error)?.iter().map(Device::info).filter(|d| d.available).collect();
    devices.sort_by_key(|d| (d.state != DeviceState::Booted, d.runtime_id.clone(), d.name.clone()));
    Ok(devices)
}

/// Boots a device and waits until its home screen draws (booting blocks for seconds): the window
/// runs it as the device's job ([`crate::jobs`]).
pub fn boot(udid: &str) -> Result<(), String> {
    // Not while a canceled call is shutting it down.
    sim_api::refuse_undone(sim_core::platform::Platform::Ios, udid)?;
    let result = open().and_then(|c| c.device(udid)).and_then(|d| {
        if d.state() != DeviceState::Booted {
            d.boot()?;
        }
        for _ in 0..1200 {
            if d.boot_finished().unwrap_or(true) && d.display().is_ok_and(|x| x.surface().is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    });
    result.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A look that must not read the contents.
    fn unread() -> Option<u64> {
        panic!("the contents were read")
    }

    /// The main screen's seed counts its frames: only the seed is looked at, never the pixels.
    #[test]
    fn a_seeded_screen_changes_with_its_seed_and_never_reads_its_contents() {
        let mut change = Change::Seed;
        assert!(change.look(true, true, unread));
        assert!(!change.look(false, true, unread));
        assert_eq!(change, Change::Seed);
    }

    /// CarPlay's TVOut surface (#505): a seed that moves makes it a seeded screen for good, with no
    /// more reads of its contents.
    #[test]
    fn an_unverified_screen_whose_seed_moves_is_seeded_from_then_on() {
        let mut change = Change::Unverified(None);
        assert!(!change.look(false, true, || Some(7)), "the first read is the baseline");
        assert!(!change.look(false, false, unread), "between verifications nothing is read");
        assert!(change.look(true, true, unread));
        assert_eq!(change, Change::Seed);
        assert!(!change.look(false, true, unread));
    }

    /// A surface whose contents change under a still seed has no usable seed: from then on each
    /// look compares the contents' hash (read in place; the view still samples the surface).
    #[test]
    fn contents_that_change_under_a_still_seed_are_followed_by_their_hash() {
        let mut change = Change::Unverified(None);
        assert!(!change.look(false, true, || Some(1)));
        assert!(!change.look(false, true, || Some(1)), "still contents: still unverified");
        assert_eq!(change, Change::Unverified(Some(1)));
        assert!(change.look(false, true, || Some(2)), "changed under a still seed");
        assert_eq!(change, Change::Contents(2));
        assert!(!change.look(false, false, || Some(2)), "every look reads now, and still is still");
        assert!(change.look(false, false, || Some(3)));
        assert!(!change.look(false, false, || None), "an unreadable surface is no change");
        assert_eq!(change, Change::Contents(3));
    }

    /// Touches go to CarPlay's HID service while its display shows, else to the screen shown
    /// (the main digitizer, or an iPhone Duo's inner screen by its ID).
    #[test]
    fn touches_go_to_the_screen_shown() {
        assert_eq!(Target::of(true, 0), Target::CarPlay);
        assert_eq!(Target::of(true, 3), Target::CarPlay);
        assert_eq!(Target::of(false, 0), Target::Main);
        assert_eq!(Target::of(false, 3), Target::Screen(3));
    }

    fn shared(carplay: bool) -> Shared {
        let s = Shared::default();
        s.carplay.store(carplay, Ordering::Relaxed);
        s
    }

    /// CarPlay detached from outside the window (the API's `carplay off`, a reboot, a shutdown): the
    /// display is gone while the view presents it. The switch is cleared with it, the view goes back
    /// to the iPhone's screen and touches route to the iPhone.
    #[test]
    fn carplay_detached_from_outside_returns_the_view_to_the_iphone() {
        let shared = shared(true);
        shared.showing_carplay.store(true, Ordering::Relaxed);
        assert_eq!(Target::of(true, 0), Target::CarPlay);
        let next = carplay_switch(&shared, true, || false);
        assert_eq!(next, Some(Switch::Lost));
        assert!(!shared.carplay.load(Ordering::Relaxed), "the window's CarPlay state is cleared");
        // The capture thread drops the display and says it no longer shows it.
        shared.showing_carplay.store(false, Ordering::Relaxed);
        let target = Target::of(shared.showing_carplay.load(Ordering::Relaxed), shared.screen_id.load(Ordering::Relaxed));
        assert_eq!(target, Target::Main, "touches go to the iPhone");
        assert_eq!(carplay_switch(&shared, false, || false), None, "nothing more to do");
        // Pressing the toggle again attaches.
        shared.carplay.store(true, Ordering::Relaxed);
        assert_eq!(carplay_switch(&shared, false, || false), Some(Switch::Attach));
    }

    /// Neighboring behavior: a display that is still there is left alone, and the toggle's own
    /// off detaches.
    #[test]
    fn a_present_display_stays_and_the_toggle_still_attaches_and_detaches() {
        let on = shared(true);
        assert_eq!(carplay_switch(&on, true, || true), None);
        assert!(on.carplay.load(Ordering::Relaxed));
        assert_eq!(carplay_switch(&on, false, || panic!("not probed")), Some(Switch::Attach));
        let off = shared(false);
        assert_eq!(carplay_switch(&off, true, || panic!("not probed")), Some(Switch::Detach));
    }

    /// The hash fallback never runs faster than the 250 ms check, however fast the loop spins
    /// (4 ms polls), but a verification always reads.
    #[test]
    fn the_contents_hash_is_read_at_most_every_250_ms() {
        let start = Instant::now();
        let mut rate = HashRate::new();
        let reads = (0..1000u64).filter(|i| rate.allow(start + Duration::from_millis(i * 4), false)).count();
        // 4 s of 4 ms polls: one read per 250 ms (the first at once).
        assert_eq!(reads, 16);
        let mut rate = HashRate::new();
        assert!(rate.allow(start, false));
        assert!(!rate.allow(start + Duration::from_millis(4), false));
        assert!(rate.allow(start + Duration::from_millis(8), true), "a verification reads");
        assert!(!rate.allow(start + Duration::from_millis(12), false), "and restarts the interval");
        assert!(rate.allow(start + Duration::from_millis(8) + HashRate::EVERY, false));
    }

    /// A stand-in for the capture thread: the same hold, show and look-again steps around a fake
    /// surface whose seed the test moves. It counts surface lookups (the 250 ms check), loop turns
    /// (the safety poll) and the seed of each frame it presents.
    struct FakeCapture {
        hidden: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        seed: Arc<std::sync::atomic::AtomicU32>,
        lookups: Arc<std::sync::atomic::AtomicU32>,
        turns: Arc<std::sync::atomic::AtomicU32>,
        presented: Arc<std::sync::Mutex<Vec<u32>>>,
        thread: Option<JoinHandle<()>>,
    }

    impl FakeCapture {
        fn start() -> Self {
            let mut fake = Self {
                hidden: Arc::default(),
                stop: Arc::default(),
                seed: Arc::new(1.into()),
                lookups: Arc::default(),
                turns: Arc::default(),
                presented: Arc::default(),
                thread: None,
            };
            let (hidden, stop, seed) = (fake.hidden.clone(), fake.stop.clone(), fake.seed.clone());
            let (lookups, turns, presented) = (fake.lookups.clone(), fake.turns.clone(), fake.presented.clone());
            fake.thread = Some(std::thread::spawn(move || {
                let mut next_check = Instant::now();
                let mut last_seed: Option<u32> = None;
                while !stop.load(Ordering::Relaxed) {
                    if hidden.load(Ordering::Acquire) {
                        hold(&hidden, &stop, std::thread::park);
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        look_again(&mut next_check, &mut last_seed);
                        continue;
                    }
                    turns.fetch_add(1, Ordering::Relaxed);
                    if Instant::now() >= next_check {
                        next_check = Instant::now() + Duration::from_millis(250);
                        lookups.fetch_add(1, Ordering::Relaxed);
                    }
                    let now = seed.load(Ordering::Relaxed);
                    if last_seed != Some(now) {
                        last_seed = Some(now);
                        presented.lock().unwrap().push(now);
                    }
                    std::thread::park_timeout(Duration::from_millis(10));
                }
            }));
            fake
        }

        fn show(&self, visible: bool) {
            show(&self.hidden, self.thread.as_ref().map(JoinHandle::thread), visible);
        }

        fn counts(&self) -> (u32, u32) {
            (self.lookups.load(Ordering::Relaxed), self.turns.load(Ordering::Relaxed))
        }

        fn last_presented(&self) -> Option<u32> {
            self.presented.lock().unwrap().last().copied()
        }

        /// Waits up to a second for `done`.
        fn wait(&self, done: impl Fn(&Self) -> bool) -> bool {
            let until = Instant::now() + Duration::from_secs(1);
            while Instant::now() < until {
                if done(self) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            done(self)
        }
    }

    impl Drop for FakeCapture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                t.thread().unpark();
                t.join().ok();
            }
        }
    }

    /// A hidden window's capture thread parks (#205): no safety poll, no surface lookup and no
    /// present, however long it stays hidden, and input kicks don't start it again.
    #[test]
    fn a_hidden_window_does_no_capture_work() {
        let fake = FakeCapture::start();
        assert!(fake.wait(|f| f.last_presented() == Some(1)), "the first frame shows");
        fake.show(false);
        // The loop sees the hide at its next turn (one 10 ms wait at most).
        std::thread::sleep(Duration::from_millis(50));
        let parked = fake.counts();
        fake.seed.store(2, Ordering::Relaxed);
        for _ in 0..5 {
            // A kick (input to the hidden window) wakes the thread, which parks again.
            fake.thread.as_ref().unwrap().thread().unpark();
            std::thread::sleep(Duration::from_millis(60));
        }
        assert_eq!(fake.counts(), parked, "no lookups or polls while hidden");
        assert_eq!(fake.last_presented(), Some(1), "nothing presented while hidden");
    }

    /// Shown again, the thread looks at the surface at once and presents the frame there now: one
    /// that landed as the window hid shows, even when the seed is the one it last saw.
    #[test]
    fn a_window_shown_again_presents_the_current_frame_at_once() {
        let fake = FakeCapture::start();
        assert!(fake.wait(|f| f.last_presented() == Some(1)));
        fake.show(false);
        fake.seed.store(2, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(50));
        let (lookups, _) = fake.counts();
        fake.show(true);
        assert!(fake.wait(|f| f.last_presented() == Some(2)), "the frame that landed while hidden shows");
        assert!(fake.counts().0 > lookups, "the surface is looked up again at once, not after 250 ms");
        // The same seed as before the hide is still presented again: the view's frame is current.
        let shown = fake.presented.lock().unwrap().len();
        fake.show(false);
        std::thread::sleep(Duration::from_millis(50));
        fake.show(true);
        assert!(fake.wait(|f| f.presented.lock().unwrap().len() > shown), "presented again on show");
    }

    /// Neighboring behavior: telling a shown window it shows, or a hidden one it hides, changes
    /// nothing, and a stopping thread leaves its hold.
    #[test]
    fn repeated_visibility_is_a_no_op_and_stop_ends_the_hold() {
        let fake = FakeCapture::start();
        assert!(fake.wait(|f| f.last_presented() == Some(1)));
        fake.show(true);
        let (_, turns) = fake.counts();
        assert!(fake.wait(|f| f.counts().1 > turns), "a shown window keeps polling");
        fake.show(false);
        fake.show(false);
        drop(fake); // joins: the hold ends on stop
    }

    /// A drag that spans the switch to CarPlay (or back) lifts the old target's touch, and the rest
    /// of that drag goes nowhere; the next touch starts on the new target.
    #[test]
    fn a_drag_spanning_the_switch_lifts_the_old_touch() {
        let (a, b) = (Point::new(0.1, 0.2), Point::new(0.3, 0.4));
        let mut route = TouchRoute::default();
        assert_eq!(route.route(Target::Main, a, Phase::Down), [(Target::Main, a, Phase::Down)]);
        assert_eq!(route.route(Target::Main, b, Phase::Move), [(Target::Main, b, Phase::Move)]);
        let moved = route.route(Target::CarPlay, a, Phase::Move);
        assert_eq!(moved, [(Target::Main, b, Phase::Up)], "the iPhone's touch lifts where it last was");
        assert!(route.route(Target::CarPlay, b, Phase::Move).is_empty());
        assert!(route.route(Target::CarPlay, b, Phase::Up).is_empty());
        assert_eq!(route.route(Target::CarPlay, a, Phase::Down), [(Target::CarPlay, a, Phase::Down)]);
        assert_eq!(route.route(Target::CarPlay, b, Phase::Up), [(Target::CarPlay, b, Phase::Up)]);
        // An up that lands after the switch lifts the old touch too, rather than going to CarPlay.
        route.route(Target::Main, a, Phase::Down);
        assert_eq!(route.route(Target::CarPlay, b, Phase::Up), [(Target::Main, a, Phase::Up)]);
    }

    /// Two fingers route as one does (#1176): CarPlay coming up mid-pinch lifts both on the
    /// iPhone, and an iPhone Duo's switch of screen sends the release to the digitizer that took
    /// the press; a pair aimed at CarPlay goes nowhere.
    #[test]
    fn a_pinch_spanning_a_switch_lifts_both_fingers_where_it_started() {
        let (a, b, c) = (Point::new(0.1, 0.2), Point::new(0.9, 0.8), Point::new(0.3, 0.4));
        let mut route = TouchRoute::<[Point; 2]>::default();
        assert_eq!(route.route(Target::Main, [a, b], Phase::Down), [(Target::Main, [a, b], Phase::Down)]);
        assert_eq!(route.route(Target::Main, [c, b], Phase::Move), [(Target::Main, [c, b], Phase::Move)]);
        assert_eq!(route.route(Target::CarPlay, [a, c], Phase::Move), [(Target::Main, [c, b], Phase::Up)], "both fingers lift");
        assert!(route.route(Target::CarPlay, [a, c], Phase::Up).is_empty());
        // A Duo unfolded mid-pinch: the outer screen's digitizer gets the release.
        assert_eq!(route.route(Target::Screen(1), [a, b], Phase::Down), [(Target::Screen(1), [a, b], Phase::Down)]);
        assert_eq!(route.route(Target::Screen(2), [c, b], Phase::Up), [(Target::Screen(1), [a, b], Phase::Up)]);
        assert_eq!(pair_digitizer(Target::Screen(1)), Some(Some(1)));
        assert_eq!(pair_digitizer(Target::Main), Some(None));
        assert_eq!(pair_digitizer(Target::CarPlay), None, "CarPlay takes one finger");
    }
}
