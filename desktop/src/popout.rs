//! Pop-out windows: any running device leaves the main window for a native window of its own,
//! sized to its screen, and comes back (#286).
//!
//! Pop out from the device's actions menu (Open In, on the stage's title or a list row's
//! right-click, [`crate::device_menu`]) or ⌘⇧O; the main window then shows the next running
//! device. Pop back in from the pop-out's toolbar, ⌘⇧O in it, Open In › Main Window, or by
//! closing it: closing returns the device to the main window, it never shuts it
//! down. Several devices can be out at once, each in its own window.
//!
//! The device's connection itself moves, not a copy of it: an iOS device's capture thread and HID
//! session (the [`NativeSurface`] it presents into keeps its latest frame, and its waker becomes
//! the pop-out's), an Android device's display stream and console worker (its [`rune::Pixels`]
//! wake whichever window draws them). Nothing reconnects, so the first frame the pop-out draws is
//! the one the main window last showed. Each window owns the connection it shows, so its touches
//! and keys can only reach that device, and it keeps drawing while the main window is hidden.
//!
//! Rune opens the windows at run time ([`rune::open_window`]), each with its own state, view tree,
//! focus and clocks, on the event loop and GPU device the main window has. The windows take turns
//! on the UI thread, so the [`Hub`] they share is an `Rc`: it lists the open pop-outs (for the
//! device list's marks and their frames) and carries a device handed back to the main window.
//!
//! A pop-out holds a split tree as the main window does (#1459, [`crate::split_view::Host`]):
//! split, resize, close, each pane in 2D or 3D (every 3D pane drawn at once by the window's own
//! compositor), a first press in a pane focusing it. Panes move between windows by dragging a
//! pane's title (or a device row from the main window's list) onto another window, or out of every
//! window into a new one, and by the pane menu's Move to; the device's connection travels with it
//! through the [`Hub`], so a device streams once however many windows are open. Each pop-out's tree
//! is saved under its key ([`windows::popout_key`]) and the pop-outs open at quit reopen at launch;
//! closing one with several panes asks nothing and keeps its devices running. Where the scene's
//! compositor isn't there (live Rust editing, tests), the 3D toggle is dimmed with that reason
//! ([`FLAT`]). A pop-out has no device list of its own, so ⌘⌥S
//! there says it's the main window's. It has a right sidebar of its own (#662, [`crate::sidebar`]):
//! closed until its user opens it (its toolbar's toggle, ⌘⌥I, ⌘⌥L, ⌘⌥N or ⌘⌥1…⌘⌥9), with the same
//! tab bar as the main window's; Logs, Network, Storage and Processes load for its own device on
//! API lanes of its own, and the other panes say they're the main window's. Each window's frame is
//! kept in the settings by device ([`crate::settings::Settings::popouts`]), so popping the same
//! device out again, in this run or the next, opens it where it was.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rune::tok::{self, Theme, radius, type_};
use rune::{AppSpec, Cx, Drag, El, Icon, KeyEvent, NativeSurface, Phase, Pixels, Tx, Waker, col, el, icon, row, text};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::form_factor::Shape;
use sim_core::hid::{Button, Direction};
use sim_core::rotation::Rotation;

use crate::device::Live;
use crate::keys::KeyAction;
use crate::panes::MenuEntry;
use crate::settings::WindowFrame;
use crate::split::{Edge, Pane, PaneId, Tree, Zone};
use crate::split_view::{Host, Source, SplitView};
use crate::{Action, Input, State, android, icons, windows, work};

/// The narrowest fitted pop-out, and the narrowest with no shape lock; narrower, its toolbar
/// collapses into the "…" menu.
/// A portrait phone's lock lets it narrower ([`min_size_for`]); its toolbar then overflows into
/// its … menu ([`Bar`]).
pub const MIN_W: f32 = 420.0;

/// [`MIN_W`] on this host: wider by the caption buttons' room on Windows ([`crate::window_frame::trailing_on`]),
/// so a phone's fitted pop-out still shows its toolbar whole beside them.
pub fn min_w() -> f32 {
    MIN_W + crate::window_frame::trailing_on(crate::window_frame::host())
}

/// The widest a fitted pop-out gets, in points: a 13-inch laptop's display holds it whole.
const MAX_W: f32 = 1440.0;

/// Points around the screen: the gutters, and the toolbar (in the window's top area, beside the
/// traffic lights, #607), the gaps and the status line above and below it.
const CHROME_W: f32 = 32.0;
const CHROME_H: f32 = crate::panes::TITLE_H + 4.0 + 12.0 + 16.0 + 16.0;

/// Seconds a pop-out asked for waits for its device to connect before it gives up.
const PENDING_FOR: f64 = 10.0;

/// The window that fits a device screen of `size` pixels: the screen at
/// [`android::SCREEN_POINTS`] tall, as the main window shows it, shorter when that would be wider
/// than [`MAX_W`] (a landscape tablet, a TV), and never narrower than [`min_w`].
pub fn fit(size: (u32, u32)) -> (f32, f32) {
    let aspect = size.0.max(1) as f32 / size.1.max(1) as f32;
    let screen_w = (android::SCREEN_POINTS * aspect).min(MAX_W - CHROME_W);
    let screen_h = screen_w / aspect;
    ((screen_w + CHROME_W).max(min_w()), screen_h + CHROME_H)
}

/// A pop-out's sidebar's width (#662): the main window's default.
pub const PANEL_W: f32 = 440.0;

/// The window that fits a device screen of `size` with its sidebar `open` or not: [`fit`], wider
/// by [`PANEL_W`] while the sidebar shows (never past [`MAX_W`]).
pub fn fit_panel(size: (u32, u32), open: bool) -> (f32, f32) {
    let (w, h) = fit(size);
    if open { ((w + PANEL_W).min(MAX_W).max(w), h) } else { (w, h) }
}

/// The content shape a pop-out keeps as the user resizes it (#850): the fitted window's, so the
/// screen grows and shrinks with the window rather than leaving bands beside it. None while the
/// sidebar shows: its width doesn't scale with the window.
pub fn aspect_for(size: (u32, u32), open: bool) -> Option<(f32, f32)> {
    (!open).then(|| fit(size))
}

/// The shortest a pop-out gets, in points.
const MIN_H: f32 = 320.0;

/// A pop-out's minimum content size while it holds to `shape` ([`aspect_for`]): [`MIN_H`] tall
/// at that shape, so the minimum and the lock agree (#850). A floor of [`MIN_W`] under a portrait
/// phone's lock would make its minimum height 848 points. With no shape (the sidebar shows),
/// [`min_w`] by [`MIN_H`]. Never narrower than the title band needs on this host
/// ([`band_min_w`]): on Windows a portrait phone's lock is then taller than [`MIN_H`] at its
/// minimum, so the caption buttons, pop back in and the … menu all fit.
pub fn min_size_for(shape: Option<(f32, f32)>) -> (f32, f32) {
    let floor = band_min_w(crate::window_frame::host());
    match shape.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
        Some((w, h)) if MIN_H * w / h >= floor => (MIN_H * w / h, MIN_H),
        Some((w, h)) => (floor, floor * h / w),
        None => (min_w().max(floor), MIN_H),
    }
}

/// The narrowest title band on `h` that keeps its window controls and two toolbar buttons (pop
/// back in and the … menu, [`Bar`]): the traffic lights' room (macOS) or the app icon's
/// (Windows), the bar's leading gap,
/// the buttons, and the caption buttons' room (Windows). The last button takes the bar's
/// trailing gap, as at a phone's fitted width.
pub fn band_min_w(h: crate::host_terms::Host) -> f32 {
    crate::window_frame::leading_on(h)
        + crate::window_frame::app_icon_room_on(h)
        + crate::panes::TOGGLE_INSET
        + TITLE_MIN
        + 2.0 * TOOL_W
        + crate::window_frame::trailing_on(h)
}

/// The largest a watch's pop-out gets (#849): its fit, the screen [`android::SCREEN_POINTS`]
/// tall, already several times a real watch's size, and past it a few hundred pixels stretched
/// over a window. With the sidebar showing (no shape lock) only its height is capped, so the
/// sidebar can still widen. Other devices: no cap, the display bounds them.
///
/// The smallest is the shape lock's [`min_size_for`] for every device: a watch's screen is then
/// about 230 points tall, a real watch's size, with its toolbar in the … menu.
pub fn max_size_for(size: (u32, u32), open: bool, watch: bool) -> Option<(f32, f32)> {
    watch.then(|| {
        let fitted = fit(size);
        if open { (MAX_W, fitted.1) } else { fitted }
    })
}

/// `size` inside `min` and `max`, each axis on its own (a cap wins over a floor, as Rune's).
fn within(size: (f32, f32), min: (f32, f32), max: Option<(f32, f32)>) -> (f32, f32) {
    let (w, h) = (size.0.max(min.0), size.1.max(min.1));
    max.map_or((w, h), |m| (w.min(m.0), h.min(m.1)))
}

/// `size` held to `room` (the usable area of the window's display, [`crate::room_on_display`]),
/// each axis on its own, never below [`min_size_for`] an unlocked window: the split window's size
/// and a sidebar-wide pop-out's. A window under a shape lock passes its size to Rune whole, which
/// scales it down at the lock's ratio to fit (anomalyco/rune#3091).
pub fn fit_in_room(size: (f32, f32), room: Option<(f32, f32)>) -> (f32, f32) {
    let Some(room) = room.filter(|r| r.0 > 0.0 && r.1 > 0.0) else { return size };
    let min = min_size_for(None);
    (size.0.min(room.0).max(min.0), size.1.min(room.1).max(min.1))
}

/// Whether `size` is inside `room` (none to read: it is).
fn fits_room(size: (f32, f32), room: Option<(f32, f32)>) -> bool {
    room.filter(|r| r.0 > 0.0 && r.1 > 0.0).is_none_or(|r| size.0 <= r.0 && size.1 <= r.1)
}

/// Whether a window `now` this size is still at the size `asked` of the system: the same size, or
/// under a shape lock, on `shape` and no larger (Rune scaled it down whole to fit its display,
/// anomalyco/rune#3091).
fn at_asked(now: (f32, f32), asked: (f32, f32), shape: Option<(f32, f32)>) -> bool {
    let same = (asked.0 - now.0).abs() <= 1.0 && (asked.1 - now.1).abs() <= 1.0;
    let scaled = shape
        .filter(|(w, h)| *w > 0.0 && *h > 0.0)
        .is_some_and(|(w, h)| now.0 <= asked.0 + 1.0 && now.1 <= asked.1 + 1.0 && (now.1 * w / h - now.0).abs() <= 1.0);
    same || scaled
}

/// `size` reshaped to `shape` at the same height, when it is more than a point off it: a frame
/// saved before the lock, or clamped by its display, reopens on the device's shape instead of
/// jumping to it on the first drag.
fn on_shape(size: (f32, f32), shape: Option<(f32, f32)>) -> (f32, f32) {
    match shape.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
        Some((w, h)) if (size.1 * w / h - size.0).abs() > 1.0 => (size.1 * w / h, size.1),
        _ => size,
    }
}

/// What the main window and its pop-outs share (on the UI thread, where they take turns).
#[derive(Default)]
pub struct Hub {
    /// The pop-out windows, in the order they opened, each with the devices its panes show.
    open: Vec<Open>,
    /// Devices handed back, for the main window's next poll.
    returned: Vec<Returned>,
    /// Pop-outs' sidebars as they changed, by device, for the main window's settings.
    panels: Vec<(String, crate::sidebar::Popout)>,
    /// Pop-outs' framerate HUDs as they were turned on or off, by device, for the settings.
    frame_rates: Vec<(String, bool)>,
    /// Pop-outs' "Keep the last 60 s" as it was changed, by device, for the settings ([`crate::record`]).
    pub(crate) keep_rings: Vec<(String, bool)>,
    /// The devices whose ring the settings keep, as the main window last mirrored them, so a
    /// pop-out follows a change made anywhere.
    pub(crate) kept: std::collections::BTreeSet<String>,
    /// Pop-outs' Logs panes' wrap, find options and rules as they changed, by device.
    log_prefs: Vec<(String, crate::logs::LogPrefs)>,
    /// Wakes the main window for what's returned.
    main_waker: Option<Waker>,
    /// Pop-outs opened so far, for unique window keys.
    opened: u64,
    /// Panes on their way to another window (#1459), each with its device's connection when the
    /// window it left had one, so it moves without reconnecting.
    transfers: Vec<Transfer>,
    /// Devices a pop-out's panes show that have no connection yet, by window: the main window
    /// connects them (it has the simulator service and the Android backend) and hands them over.
    connects: Vec<(String, String)>,
    /// Connections the main window made for a pop-out, by window.
    deliveries: Vec<(String, Popped)>,
    /// Connections a pop-out let go of (a device left its panes): the main window keeps an Android
    /// screen paused for a switch back, as it does its own.
    released: Vec<Popped>,
    /// Panes a pop-out sends to a window of their own (dropped outside every window, or Move to
    /// New Window), for the main window to open.
    new_windows: Vec<NewWindow>,
    /// Devices wanted out of the pop-out showing them, into another window.
    recalls: Vec<Recall>,
    /// What a pop-out's panes asked of the main window (a Boot).
    actions: Vec<Action>,
    /// Each pop-out's tree as it changed, by window key, for the settings; `None` once the window
    /// closed.
    trees: Vec<(String, Option<Tree>)>,
    /// The devices as the main window last listed them: pop-outs' pane titles and boot states.
    pub devices: Vec<DeviceInfo>,
    /// The main window's place and panes, for drops from a pop-out.
    main: windows::Window,
    /// The devices the main window's panes show: a pop-out's new pane takes another.
    main_devices: Vec<String>,
}

struct Open {
    /// The window's key ([`windows::popout_key`]): its tree's in the settings.
    key: String,
    /// The devices its panes show, focused first.
    devices: Vec<String>,
    /// What the main window's menus call it: its focused device's name.
    title: String,
    /// Its panes' rectangles (window points), for drops from another window.
    panes: Vec<(PaneId, [f32; 4])>,
    /// The native window (none in headless runs and tests).
    window: Option<rune::WindowHandle>,
    /// Wakes the pop-out, once it has set up.
    waker: Option<Waker>,
    /// Its devices that stopped: the window lets go of them and says so.
    stopped: Vec<String>,
    /// Where a headless window is (tests).
    geometry: Option<windows::Geometry>,
}

/// A device on its way back to the main window, with where its window was.
pub struct Returned {
    pub device: Popped,
    pub frame: Option<WindowFrame>,
}

/// A connection for a pop-out, by its key.
type Delivery = (String, Popped);

/// A pane moving to the window `to` names (#1459): dropped on `target` there (a drag), or beside
/// its focused pane (a menu); its device's connection with it when the window it left had one.
pub struct Transfer {
    pub to: String,
    pub pane: Pane,
    pub target: Option<(PaneId, Zone)>,
    pub device: Option<Popped>,
}

/// A pane for a new window, opened at a desktop point (a drop outside every window).
pub struct NewWindow {
    pub pane: Pane,
    pub device: Option<Popped>,
    pub at: Option<(i32, i32)>,
}

/// Device `udid` wanted out of pop-out `from` into the window `to` names (a new one when `None`).
struct Recall {
    from: String,
    udid: String,
    to: Option<String>,
    target: Option<(PaneId, Zone)>,
}

/// A connection taking up residence in another window: its waker becomes the window's, its
/// screen reads frames while that window shows, and its Android console work reports there.
fn adopt(p: &mut Popped, waker: Option<&Waker>, outbox: &work::Outbox, visible: bool) {
    if let Some(w) = waker {
        p.native.set_waker(w.clone());
        p.live.iter().for_each(|l| l.shared.set_waker(w.clone()));
    }
    p.live.iter().for_each(|l| l.set_visible(visible));
    // Its controls' failures say so on this window's status line, not the one it left.
    p.live.iter().for_each(|l| l.shared.set_outbox(outbox.clone(), &p.info.udid));
    if let Some(sc) = &mut p.screen {
        let find = android::lookup(p.backend.clone().unwrap_or_default(), p.info.udid.clone());
        sc.set_console(work::Worker::start("simee-android-console", find, outbox.clone()));
        sc.set_visible(visible);
    }
}

impl Hub {
    pub fn is_open(&self, udid: &str) -> bool {
        self.open.iter().any(|o| o.devices.iter().any(|d| d == udid))
    }

    pub fn open_udids(&self) -> Vec<String> {
        self.open.iter().flat_map(|o| o.devices.iter().cloned()).collect()
    }

    /// The pop-out showing `udid`.
    fn holder(&self, udid: &str) -> Option<&Open> {
        self.open.iter().find(|o| o.devices.iter().any(|d| d == udid))
    }

    fn entry(&self, key: &str) -> Option<&Open> {
        self.open.iter().find(|o| o.key == key)
    }

    fn entry_mut(&mut self, key: &str) -> Option<&mut Open> {
        self.open.iter_mut().find(|o| o.key == key)
    }

    fn window(&self, udid: &str) -> Option<&rune::WindowHandle> {
        self.holder(udid)?.window.as_ref()
    }

    fn window_of(&self, key: &str) -> Option<&rune::WindowHandle> {
        self.entry(key)?.window.as_ref()
    }

    /// Where pop-out `key` is now, as the settings keep it. On the UI thread.
    fn frame_of(&self, key: &str) -> Option<WindowFrame> {
        self.window_of(key)?.placement().as_ref().and_then(crate::panes::frame_of)
    }

    /// `udid`'s device stopped, shut down here or elsewhere: the window showing it lets go of the
    /// connection (the capture thread and HID session, or the display stream) and says so.
    pub fn stop(&mut self, udid: &str) {
        if let Some(o) = self.open.iter_mut().find(|o| o.devices.iter().any(|d| d == udid) && !o.stopped.iter().any(|d| d == udid)) {
            o.stopped.push(udid.to_owned());
            if let Some(wake) = &o.waker {
                wake();
            }
        }
    }

    fn stopped(&self, udid: &str) -> bool {
        self.open.iter().any(|o| o.stopped.iter().any(|d| d == udid))
    }

    fn give_back(&mut self, returned: Returned) {
        self.returned.push(returned);
        self.wake_main();
    }

    fn wake_main(&self) {
        if let Some(wake) = &self.main_waker {
            wake();
        }
    }

    /// Wakes the window `key` names.
    fn wake(&self, key: &str) {
        if key == windows::MAIN {
            return self.wake_main();
        }
        if let Some(wake) = self.entry(key).and_then(|o| o.waker.as_ref()) {
            wake();
        }
    }

    /// `udid` is the window `key`'s now: no other pop-out lists it.
    fn claim(&mut self, key: &str, udid: &str) {
        for o in &mut self.open {
            if o.key != key {
                o.devices.retain(|d| d != udid);
                o.stopped.retain(|d| d != udid);
            } else if !o.devices.iter().any(|d| d == udid) {
                o.devices.push(udid.to_owned());
            }
        }
    }

    /// Sends a pane to another window, which takes it on its next poll.
    fn send(&mut self, mut t: Transfer) {
        // A window that isn't open (it closed meanwhile) would park the pane for a window later
        // opened under its key: the main window takes it, at no pane of this window's tree.
        if t.to != windows::MAIN && self.entry(&t.to).is_none() {
            t.to = windows::MAIN.to_owned();
            t.target = None;
        }
        if let Some(udid) = t.pane.device.clone() {
            self.claim(&t.to, &udid);
        }
        let to = t.to.clone();
        self.transfers.push(t);
        self.wake(&to);
    }

    /// Every window as a drop sees it ([`windows::drop_at`]): the pop-outs, front first as far as
    /// the hub knows (the latest opened), then the main window.
    fn drop_windows(&self) -> Vec<windows::Window> {
        let mut out: Vec<windows::Window> = self
            .open
            .iter()
            .rev()
            .map(|o| {
                let geometry =
                    o.geometry.or_else(|| o.window.as_ref().and_then(rune::WindowHandle::placement).as_ref().and_then(geometry_of));
                windows::Window { key: o.key.clone(), geometry, panes: o.panes.clone() }
            })
            .collect();
        out.push(self.main.clone());
        out
    }

    /// The windows a pane in window `from` can move to, by key, with their names.
    pub fn windows_for(&self, from: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if from != windows::MAIN {
            out.push((windows::MAIN.to_owned(), "Main Window".to_owned()));
        }
        for o in self.open.iter().filter(|o| o.key != from) {
            let n = windows::popout_number(&o.key).unwrap_or(0);
            out.push((o.key.clone(), if o.title.is_empty() { format!("Window {n}") } else { format!("Window {n} · {}", o.title) }));
        }
        out
    }

    /// The keys taken by open windows.
    fn keys(&self) -> Vec<String> {
        self.open.iter().map(|o| o.key.clone()).collect()
    }
}

/// A window's content place, as [`windows::drop_at`] takes it; none while it's minimized.
fn geometry_of(p: &rune::WindowPlacement) -> Option<windows::Geometry> {
    (!p.minimized).then_some(windows::Geometry { position: p.content_position, size: p.content_size, scale: p.scale })
}

/// The main window's side: the hub, and a device to pop out once it's connected.
#[derive(Default)]
pub struct Popouts {
    pub hub: Rc<RefCell<Hub>>,
    /// Pop this device out once the main window has connected it (a list row's menu on a device
    /// that wasn't selected), unless that takes longer than [`PENDING_FOR`].
    pending: Option<Pending>,
    /// Pop-outs made where no window can open (unit tests), for the caller to drive.
    pub unopened: Vec<Window>,
    /// The saved pop-outs have been reopened (or there were none), once the devices were listed.
    restored: bool,
}

impl Popouts {
    pub fn is_open(&self, udid: &str) -> bool {
        self.hub.borrow().is_open(udid)
    }

    fn wait_for(&mut self, udid: &str) {
        self.pending = Some(Pending { udid: udid.to_owned(), since: None });
    }
}

/// A pop-out waiting for its device to connect, since the first poll that saw it.
struct Pending {
    udid: String,
    since: Option<f64>,
}

/// A device's connection and what its screen is shown with, as it moves between windows.
pub struct Popped {
    pub info: DeviceInfo,
    pub live: Option<Live>,
    pub screen: Option<android::Screen>,
    /// The iOS framebuffer the capture thread presents into.
    pub native: NativeSurface,
    /// A headless scene's screen.
    pub pixels: Pixels,
    /// The screen size before the first frame says it (and a headless scene's), and its turn.
    pub size: (u32, u32),
    pub turn: Rotation,
    pub shape: Shape,
    /// Finds an Android device for its console work (the main window's backend).
    pub backend: Option<sim_android::Android>,
    /// A headless scene's fixed frame rollup, for the framerate HUD.
    pub scene_frames: Option<sim_core::frames::Rollup>,
    /// The running Android device as the main window read it (its profile and hinge), for a 3D
    /// pane's body; `None` for iOS and where nothing read it.
    pub android: Option<sim_android::Device>,
}

/// A live iOS screen's size upright, as a pop-out's box takes it: the main window's
/// ([`crate::device::Shared::size`]); `None` before a device connects or its first frame.
fn live_size_on(shared: Option<&crate::device::Shared>) -> Option<(u32, u32)> {
    shared.and_then(crate::device::Shared::size)
}

/// Where a touch at `p` on a live iOS screen shown upright lands on its stored panel, by the turn
/// and size of the screen shown read together ([`crate::device::Shared::view`]), as the main
/// window's touches do ([`crate::live_point_of`]); as it is before a device connects.
fn live_touch_on(shared: Option<&crate::device::Shared>, p: (f32, f32)) -> (f32, f32) {
    let (turn, raw) = shared.map_or((Rotation::Deg0, None), crate::device::Shared::view);
    crate::live_point_of(turn, raw, p, None).0
}

impl Popped {
    /// The device screen in pixels, upright (an iPhone Duo's inner screen turned, as the main
    /// window shows it).
    pub fn screen_size(&self) -> (u32, u32) {
        let live = live_size_on(self.shared());
        live.or_else(|| self.screen.as_ref().and_then(android::Screen::device_size)).unwrap_or(self.size)
    }

    /// Whether it is a watch (Wear OS or Apple Watch): its pop-out has a cap ([`max_size_for`]).
    fn is_watch(&self) -> bool {
        self.info.form_factor == Some(sim_core::form_factor::FormFactor::Watch)
    }

    /// [`Popped::screen_size`] and the turn its pixels take, read together: a live iOS screen's
    /// from one snapshot ([`crate::live_view_of`]), as the main window's redraw reads them (#957).
    pub fn screen_view(&self) -> ((u32, u32), Rotation) {
        let (live, turn) = match self.shared() {
            Some(shared) => crate::live_view_of(Some(shared)),
            None => (None, self.rotation()),
        };
        (live.or_else(|| self.screen.as_ref().and_then(android::Screen::device_size)).unwrap_or(self.size), turn)
    }

    /// How far to turn the screen's pixels clockwise to show them upright: a live iOS device's
    /// turn (the Duo's inner screen, then the device's orientation), a turned Android panel's, or
    /// a headless scene's.
    fn rotation(&self) -> Rotation {
        if self.live.is_some() {
            return self.live_turn();
        }
        self.screen.as_ref().map_or(self.turn, android::Screen::rotation)
    }

    /// The live iOS device's shared state, while connected.
    fn shared(&self) -> Option<&crate::device::Shared> {
        self.live.as_ref().map(|l| &*l.shared)
    }

    /// The live iOS device's whole turn: the main window's rule ([`crate::live_turn_of`]); a
    /// pop-out never shows CarPlay.
    fn live_turn(&self) -> Rotation {
        crate::live_turn_of(self.shared())
    }

    /// Where a touch at `p` on the upright screen lands on the live frame ([`live_touch_on`]).
    fn live_touch(&self, p: (f32, f32)) -> (f32, f32) {
        live_touch_on(self.shared(), p)
    }

    /// No live connection: a headless scene's device.
    fn offline(&self) -> bool {
        self.live.is_none() && self.screen.is_none()
    }

    /// The device stopped: shut down (here or elsewhere), or its emulator went away.
    pub fn stopped(&self) -> bool {
        self.info.state != DeviceState::Booted || self.screen.as_ref().is_some_and(|sc| !sc.alive())
    }

    /// Lets go of a stopped device's connection: the capture thread and HID session, or the
    /// display stream, and the last frame, so it never shows again.
    pub fn let_go(&mut self) {
        self.info.state = DeviceState::Shutdown;
        self.live = None;
        self.screen = None;
        self.native.clear();
    }
}

/// A pop-out window's state: the device it owns and what its toolbar and screen queued.
#[derive(Default)]
pub struct Window {
    pub device: Option<Popped>,
    hub: Rc<RefCell<Hub>>,
    pub actions: Vec<Action>,
    pub inputs: Vec<Input>,
    /// What a headless device would have been sent, in order.
    pub sent: Vec<Input>,
    held: Option<(Button, f64)>,
    pub status: Option<String>,
    /// The controls' outcomes already shown ([`crate::controls::Settled`]).
    settled: crate::controls::Settled,
    outbox: work::Outbox,
    screenshot_dir: Option<std::path::PathBuf>,
    /// The screen size the window was last fitted to; a window opened at its saved frame starts
    /// with its size, so its first fit keeps it.
    sized_for: Option<(u32, u32)>,
    /// The screen's turn the view was last built with ([`crate::State`]'s `drawn_turn`).
    drawn_turn: Rotation,
    keep_size: bool,
    /// Opens maximized: it was saved maximized, and its frame is the one restoring returns to.
    maximized: bool,
    /// Reopened maximized or snapped: its first fit leaves it there, and the size it was given
    /// doesn't count as ours (it is the zone's) until the system lets it go.
    reopened_held: bool,
    /// Whether the last fit made room for the sidebar.
    fitted_panel: bool,
    /// The content shape the window holds to as the user resizes it ([`aspect_for`]), as last
    /// asked of Rune.
    aspect: Option<(f32, f32)>,
    /// The minimum content size that agrees with it ([`min_size_for`]), as last asked of Rune.
    min_size: (f32, f32),
    /// The maximum content size ([`max_size_for`]: a watch's), as last asked of Rune.
    max_size: Option<(f32, f32)>,
    /// The size the last fit asked for (unlocked, held to the display: [`fit_in_room`]); none when it kept
    /// the window's size.
    resized_to: Option<(f32, f32)>,
    /// The content size, in points, last asked of the system: the size the window opened at (its
    /// saved frame's, or its fit), then each resize. A window at it is where this app put it, not
    /// where Snap did ([`Window::held`]).
    asked_size: Option<(f32, f32)>,
    /// A fit was skipped while the system held the window (maximized, full screen, snapped): it
    /// runs once the window is let go (#2025).
    refit_held: bool,
    titled: bool,
    /// The screen element's size in points.
    screen_view: (f32, f32),
    /// Where the window opened: its saved frame's place, on a connected display.
    placed: Option<(i32, i32)>,
    /// The window's own sidebar (#662), its tab bar's … menu, the data its panes show (on API
    /// lanes of its own), and the sidebar as the hub last heard it.
    pub panel: crate::sidebar::Popout,
    pub menu: bool,
    /// The toolbar's overflow menu (…) is open ([`Bar`]).
    pub toolbar_menu: bool,
    /// The width the toolbar's buttons and title last had, past its leading padding ([`Bar::of`]).
    bar_room: Option<f32>,
    /// A tool that asks first, waiting on its answer ([`crate::palette::sheet`]).
    pub confirm: Option<crate::tools::Tool>,
    pub debug: crate::debug::Debug,
    synced: Option<crate::sidebar::Popout>,
    /// Hidden or minimized: its Network requests stream asks for nothing.
    hidden: bool,
    /// Its framerate HUD (#667): on or off for this window, as the hub last heard it, and what
    /// it shows.
    pub frame_rate: bool,
    frame_rate_synced: Option<bool>,
    /// Its Logs pane's prefs as the hub last heard them.
    logs_synced: Option<crate::logs::LogPrefs>,
    pub hud: crate::hud::Hud,
    /// Its key among the windows ([`windows::popout_key`]): its tree's in the settings (#1459).
    pub key: String,
    /// Its panes (#1459): the focused pane's device is [`Window::device`]; every other device on
    /// screen has its connection in `split.side`, as the main window's do.
    pub split: SplitView,
    /// Devices asked of the main window to connect, and when.
    asked: Vec<(String, f64)>,
    /// Its waker, once it has set up: for connections that arrive later.
    waker: Option<Waker>,
    /// Its sidebar's API lanes have started (on the first live device it shows).
    debug_started: bool,
    /// The tree as the hub last heard it.
    synced_tree: Option<Tree>,
    /// The window was last laid out for several panes (not fitted to one screen).
    fitted_split: bool,
    /// It had a device in it: once its panes are all gone, it closes.
    had_device: bool,
    /// The devices as the main window last listed them (pane titles, boot states).
    devices: Vec<DeviceInfo>,
    /// Its record button and ring dot (#1053), and the device's "Keep the last 60 s" as this window knows it.
    pub rec: crate::record::Rec,
    keep_ring: bool,
    /// Its 3D panes' devices' case colors, as this window last read them (#1515).
    pub finishes: crate::look::Finishes,
    /// Its focused device's head (#1536): Look around, the steps and gaze waiting, a ⌘ look
    /// ([`crate::vision_nav`]), dropped when the window's device changes.
    pub nav: crate::vision_nav::Nav,
    /// Its own line to the API, which its Vision Pro's `vision` calls go out on.
    pub line: crate::bezel::Bezel,
    /// Its app, to check or uncheck View > Frame Rate (macOS's menu bar).
    #[cfg(target_os = "macos")]
    app: Option<rune::AppHandle<Window>>,
    /// The host whose window frame a scene draws (`windows-popout`, #2017); `None` is this build's.
    pub frame: Option<crate::host_terms::Host>,
    /// The window lost focus, so on Windows its band's title and caption glyphs dim (#2017).
    pub inactive: bool,
}

impl crate::logs::LogHost for Window {
    fn log_data(&self) -> &crate::debug::Debug {
        &self.debug
    }

    fn log_edit(&mut self) -> &mut crate::logs::LogView {
        &mut self.debug.log_view
    }
}

impl crate::debug::Queue for Window {
    fn queue(&mut self, a: Action) {
        self.actions.push(a);
    }

    /// Its Network pane's rebooting shape: the same question as the main window's, over this one.
    fn ask(&mut self, tool: &crate::tools::Tool) {
        self.confirm = Some(tool.clone());
    }
}

impl crate::palette::Asks for Window {
    fn answer(&mut self, yes: bool) {
        use crate::tools::Does;
        let Some(tool) = self.confirm.take().filter(|_| yes) else { return };
        match tool.does {
            Does::Act(a) => self.actions.push(a),
            Does::Pane(pane) => self.actions.push(Action::Pane(pane)),
            Does::Nothing => self.status = Some(tool.help()),
        }
    }
}

impl crate::sidebar::Host for Window {
    /// A tab, the … menu or a key: the pane, in the window's sidebar (opened if it was closed).
    fn pick(&mut self, pane: crate::sidebar::PaneId) {
        self.panel.pane = pane;
        self.panel.open = true;
        self.menu = false;
    }

    fn tab_menu(&mut self) -> &mut bool {
        &mut self.menu
    }
}

impl Window {
    /// The pane whose data loads: the selected one while the sidebar shows in a window on screen,
    /// if this window hosts it.
    pub fn loading(&self) -> Option<crate::sidebar::PaneId> {
        let pane = self.panel.pane;
        (self.panel.open && !self.hidden && pane.pane().popout.is_some()).then_some(pane)
    }
}

impl crate::requests::Streams for Window {
    fn requests(&mut self) -> &mut crate::requests::Stream {
        &mut self.debug.requests
    }

    fn stream(&self) -> &crate::requests::Stream {
        &self.debug.requests
    }

    fn ask_first(&mut self, tool: crate::tools::Tool) {
        self.confirm = Some(tool);
    }
}

impl Window {
    /// The Logs pane's prefs when they changed since the hub last heard them.
    fn logs_unsynced(&mut self) -> Option<crate::logs::LogPrefs> {
        let now = &self.debug.log_view.prefs;
        (self.logs_synced.as_ref() != Some(now)).then(|| {
            self.logs_synced = Some(now.clone());
            now.clone()
        })
    }

    pub fn udid(&self) -> Option<&str> {
        self.device.as_ref().map(|d| d.info.udid.as_str())
    }

    /// Whether the system holds this window at its size ([`windows::held`]: maximized, full
    /// screen, or snapped on Windows). Snapped is read from the frame alone (it fills a zone of
    /// its work area), which a window this app sized can also do: a fit, or a saved frame
    /// reopened, of a tall phone at the full height of a 1.25x 1080p work area reads as a third
    /// or a quarter. So a window still at the size last asked of the system ([`Window::asked_size`]) is
    /// where this app put it, and is taken for snapped only once the system changes its size.
    /// (A window snapped to a zone of exactly that size is missed: the next fit takes it out.)
    fn held(&self, placement: Option<&rune::WindowPlacement>) -> bool {
        placement.is_some_and(|p| {
            let now = p.logical_content_size();
            let ours = !self.reopened_held && self.asked_size.is_some_and(|to| at_asked(now, to, self.aspect));
            windows::held(p, crate::shortcut_label::host()) && (p.maximized || p.full_screen || !ours)
        })
    }

    /// Where this window is, from its native window (tests set one through
    /// `panes::set_test_placement`).
    fn placement(&self) -> Option<rune::WindowPlacement> {
        #[cfg(test)]
        if let Some(p) = crate::panes::window_placement() {
            return Some(p);
        }
        self.hub.borrow().window_of(&self.key).and_then(rune::WindowHandle::placement)
    }

    /// The window closes (once): its focused device goes back to the main window with where this
    /// window is, the other panes' connections are let go (their devices keep running, #1459), and
    /// it leaves the hub and the settings.
    fn give_back(&mut self) {
        let mut hub = self.hub.borrow_mut();
        let frame = hub.frame_of(&self.key);
        for p in self.split.side.drain(..) {
            if !p.stopped() {
                hub.released.push(p);
            }
        }
        if let Some(device) = self.device.take() {
            if let (Some((button, _)), Some(live)) = (self.held.take(), &device.live) {
                crate::controls::release_quietly(live, button);
            }
            hub.give_back(Returned { device, frame });
        }
        // What was on its way to this window lapses, so a window reopened under its key inherits
        // none of it: connections made for it go back to the main window (an Android screen kept
        // paused), panes sent to it land in the main window, and asks of it and by it are dropped.
        let key = self.key.clone();
        let (late, rest): (Vec<Delivery>, Vec<Delivery>) = std::mem::take(&mut hub.deliveries).into_iter().partition(|(k, _)| *k == key);
        hub.deliveries = rest;
        hub.released.extend(late.into_iter().map(|(_, p)| p).filter(|p| !p.stopped()));
        for t in hub.transfers.iter_mut().filter(|t| t.to == key) {
            t.to = windows::MAIN.to_owned();
            // Its pane ids are this window's (they restart at 1 per tree).
            t.target = None;
        }
        hub.recalls.retain(|r| r.from != key);
        for r in hub.recalls.iter_mut().filter(|r| r.to.as_deref() == Some(key.as_str())) {
            r.to = Some(windows::MAIN.to_owned());
            r.target = None;
        }
        hub.connects.retain(|(k, _)| *k != key);
        // Nothing is left to show or to ask for.
        self.split.tree = Tree::new(None);
        self.had_device = false;
        if hub.entry(&self.key).is_some() {
            hub.open.retain(|o| o.key != self.key);
            hub.trees.push((self.key.clone(), None));
        }
        hub.wake_main();
    }

    /// Several panes, or a pane in 3D: the window draws its tree, not the one screen fitted to it.
    pub fn split_mode(&self) -> bool {
        self.split.tree.is_split() || self.split.tree.focused().view3d
    }

    /// The connection pane `p` shows: the focused device's, or its side connection.
    fn connection(&self, udid: &str) -> Option<&Popped> {
        match &self.device {
            Some(d) if d.info.udid == udid => Some(d),
            _ => self.split.side.iter().find(|q| q.info.udid == udid),
        }
    }

    /// Takes `udid`'s connection out of the window (it moves to another).
    fn take_connection(&mut self, udid: &str) -> Option<Popped> {
        if self.udid() == Some(udid) {
            if let (Some((button, _)), Some(live)) = (self.held.take(), self.device.as_ref().and_then(|d| d.live.as_ref())) {
                crate::controls::release_quietly(live, button);
            }
            self.nav.forget();
            self.inputs.retain(|i| !i.on_screen());
            return self.device.take();
        }
        let i = self.split.side.iter().position(|p| p.info.udid == udid)?;
        Some(self.split.side.remove(i))
    }

    /// Lets go of a connection no pane here needs: the main window keeps an Android screen paused.
    fn release(&mut self, p: Popped) {
        if p.stopped() {
            return;
        }
        let mut hub = self.hub.borrow_mut();
        hub.released.push(p);
        hub.wake_main();
    }

    /// The window's API lanes for its sidebar, started on the first live device it shows.
    fn start_debug(&mut self) {
        if self.debug_started {
            return;
        }
        if let Some(waker) = self.waker.clone() {
            self.debug.start(waker.clone());
            self.rec.start(waker);
            self.debug_started = true;
        }
    }

    /// The focused device changed: the title, the fit, and the sidebar follow it.
    fn device_changed(&mut self) {
        // What its head had waiting was for the device it showed before, and so were the pointer
        // samples queued over that device's screen (a gaze's hover among them).
        self.nav.forget();
        self.inputs.retain(|i| !i.on_screen());
        self.titled = false;
        self.sized_for = None;
        let Some(d) = &self.device else { return };
        let udid = d.info.udid.clone();
        let live = !d.offline();
        self.debug.aim(&udid, d.info.platform == sim_core::platform::Platform::Android);
        self.debug.data_path = d.live.as_ref().map(Live::data_path);
        if live {
            self.start_debug();
            self.debug.reload(&udid);
        }
    }

    /// Focuses pane `id`: its device becomes the window's (the toolbar, keys and sidebar follow),
    /// its side connection moving in and the one the window had moving out, so nothing reconnects.
    pub fn focus_pane_now(&mut self, id: PaneId) {
        if !self.split.tree.focus(id) {
            return;
        }
        self.sync_focus();
    }

    /// The window's device is the focused pane's.
    fn sync_focus(&mut self) {
        let want = self.split.tree.focused().device.clone();
        if self.udid().map(str::to_owned) == want {
            return;
        }
        if let (Some((button, _)), Some(live)) = (self.held.take(), self.device.as_ref().and_then(|d| d.live.as_ref())) {
            crate::controls::release_quietly(live, button);
        }
        let incoming =
            want.as_ref().and_then(|u| self.split.side.iter().position(|p| &p.info.udid == u)).map(|i| self.split.side.remove(i));
        if let Some(old) = self.device.take() {
            self.split.side.push(old);
        }
        self.device = incoming;
        self.device_changed();
    }

    /// Sends pane `id` to the window `to` names, or to a new one (opened at `at`, a desktop point),
    /// with its device's connection; every pane here showing that device goes with it.
    fn send_pane(&mut self, id: PaneId, to: Option<String>, target: Option<(PaneId, Zone)>, at: Option<(i32, i32)>) {
        let Some(pane) = self.split.tree.pane(id).cloned() else { return };
        let Some(udid) = pane.device.clone() else { return };
        if to.as_deref() == Some(self.key.as_str()) {
            return;
        }
        let device = self.take_connection(&udid);
        self.split.tree.remove_device(&udid);
        self.split.menu = None;
        {
            let mut hub = self.hub.borrow_mut();
            match to {
                Some(to) => hub.send(Transfer { to, pane, target, device }),
                None => {
                    if let Some(o) = hub.entry_mut(&self.key) {
                        o.devices.retain(|d| *d != udid);
                    }
                    hub.new_windows.push(NewWindow { pane, device, at });
                    hub.wake_main();
                }
            }
        }
        self.sync_focus();
    }

    /// The next running device in no window, for a new pane; else `fallback`.
    fn free_device(&self, fallback: Option<String>) -> Option<String> {
        let hub = self.hub.borrow();
        let shown = self.split.tree.devices();
        hub.devices
            .iter()
            .find(|d| {
                d.state == DeviceState::Booted && !shown.contains(&d.udid) && !hub.is_open(&d.udid) && !hub.main_devices.contains(&d.udid)
            })
            .map(|d| d.udid.clone())
            .or(fallback)
    }
}

/// A pop-out moves its focused device's head on its own line (#1536): nothing it sends can reach
/// another window's device.
impl crate::vision_nav::Host for Window {
    fn nav(&self) -> &crate::vision_nav::Nav {
        &self.nav
    }

    fn nav_mut(&mut self) -> &mut crate::vision_nav::Nav {
        &mut self.nav
    }

    fn head_device(&self) -> Option<&DeviceInfo> {
        self.device.as_ref().map(|d| &d.info)
    }

    fn head_screen_size(&self) -> (u32, u32) {
        self.device.as_ref().map(Popped::screen_size).unwrap_or_default()
    }

    fn head_screen(&self) -> Option<&android::Screen> {
        self.device.as_ref().and_then(|d| d.screen.as_ref())
    }

    fn head_line(&self) -> &crate::bezel::Bezel {
        &self.line
    }

    fn status_mut(&mut self) -> &mut Option<String> {
        &mut self.status
    }
}

impl Host for Window {
    fn sv(&self) -> &SplitView {
        &self.split
    }

    fn sv_mut(&mut self) -> &mut SplitView {
        &mut self.split
    }

    fn dark(&self) -> bool {
        true
    }

    fn name_of(&self, udid: &str) -> String {
        self.info_of(udid).map_or_else(|| udid.to_owned(), crate::list::display_name)
    }

    fn info_of(&self, udid: &str) -> Option<&DeviceInfo> {
        self.devices.iter().find(|d| d.udid == udid).or_else(|| self.connection(udid).map(|p| &p.info))
    }

    fn split_pane(&mut self, id: PaneId, edge: Edge) {
        let fallback = self.split.tree.pane(id).and_then(|p| p.device.clone());
        let device = self.free_device(fallback);
        if let Some(new) = self.split.tree.split(id, edge, device, false) {
            self.focus_pane_now(new);
        }
    }

    fn close_pane(&mut self, id: PaneId) {
        if self.split.tree.close(id) {
            self.split.menu = None;
            self.sync_focus();
        }
    }

    fn focus_pane(&mut self, id: PaneId) {
        self.focus_pane_now(id);
    }

    fn toggle_pane_3d(&mut self, id: PaneId) {
        if let Some(p) = self.split.tree.pane_mut(id) {
            p.view3d = !p.view3d;
        }
    }

    fn move_pane(&mut self, from: PaneId, to: PaneId, zone: Zone) {
        self.split.tree.move_pane(from, to, zone);
        self.sync_focus();
    }

    fn drop_on(&mut self, source: Source, pane: PaneId, zone: Zone) {
        if let Source::Pane(from) = source {
            self.move_pane(from, pane, zone);
        }
    }

    fn drop_outside(&mut self, source: Source, at: (i32, i32)) {
        let Source::Pane(id) = source else { return };
        let found = windows::drop_at(&self.hub.borrow().drop_windows(), &self.key, at);
        match found {
            windows::Drop::Own => {}
            windows::Drop::Pane { window, pane, zone } => self.send_pane(id, Some(window), Some((pane, zone)), None),
            windows::Drop::Window(window) => self.send_pane(id, Some(window), None, None),
            windows::Drop::Outside(at) => self.send_pane(id, None, None, Some(at)),
        }
    }

    fn other_windows(&self) -> Vec<(String, String)> {
        self.hub.borrow().windows_for(&self.key)
    }

    fn move_to_window(&mut self, id: PaneId, key: Option<String>) {
        self.send_pane(id, key, None, None);
    }

    fn queue(&mut self, a: Action) {
        match a {
            // A device is booted by the main window's booter.
            Action::Boot(_) => {
                let mut hub = self.hub.borrow_mut();
                hub.actions.push(a);
                hub.wake_main();
            }
            a => self.actions.push(a),
        }
    }

    fn pane_view(&self, id: PaneId) -> crate::scene::View {
        self.split.views.iter().find(|(q, _)| *q == id).map_or_else(Default::default, |(_, v)| *v)
    }

    fn pane_view_mut(&mut self, id: PaneId) -> &mut crate::scene::View {
        if !self.split.views.iter().any(|(p, _)| *p == id) {
            self.split.views.push((id, crate::scene::View::default()));
        }
        &mut self.split.views.iter_mut().find(|(p, _)| *p == id).expect("pushed above").1
    }

    /// A drag on a 3D pane: its press focuses the pane; the drag turns (⇧ pans) its own camera.
    fn orbit(&mut self, id: PaneId, d: &Drag, tx: &mut Tx) {
        if d.phase == Phase::Down {
            self.focus_pane_now(id);
        }
        let (mods, now) = (tx.mods(), tx.clock());
        let view = self.pane_view_mut(id);
        let size = view.slot;
        view.drag(d.phase, [d.dx, d.dy], size, mods, now, false);
        tx.request_poll();
    }

    /// The panes' shortcuts act on the focused pane wherever the keyboard is; another key focuses
    /// pane `id` and goes to its device.
    fn pane_key(&mut self, id: PaneId, k: &KeyEvent, tx: &mut Tx) -> bool {
        if crate::split_view::on_key(self, k, tx) {
            return true;
        }
        // The focused pane's Vision Pro in Look around walks and turns with the keys, Esc included.
        if id == self.split.tree.focus && crate::vision_nav::key(self, k) {
            tx.request_poll();
            return true;
        }
        if crate::keys::map(k) == KeyAction::Ignore {
            return false;
        }
        self.focus_pane_now(id);
        device_key(self, k, tx)
    }

    fn touch(&mut self, id: PaneId, d: &Drag, tx: &mut Tx) {
        touch(self, id, d, tx);
    }

    fn focus_now(&mut self, id: PaneId) -> bool {
        let Some(udid) = self.split.tree.pane(id).and_then(|p| p.device.clone()) else { return false };
        self.focus_pane_now(id);
        self.udid() == Some(udid.as_str())
    }

    /// Several panes: the pane's own screen; one: the window's.
    fn screen_key(&self, id: PaneId) -> String {
        if self.split_mode() { format!("pane-screen-{id}") } else { "popout-screen".into() }
    }

    fn push_input(&mut self, input: Input) {
        self.inputs.push(input);
    }
}

/// What the main window's poll does with a pop-out action; `false` leaves it to the poll. A
/// selected device that's out focuses its window instead.
pub fn perform(s: &mut State, action: &Action, tx: &mut Tx) -> bool {
    match action {
        Action::PopOut(udid) => {
            pop_out(s, udid, tx);
            true
        }
        Action::PopIn(udid) => {
            let (window, shared) = {
                let hub = s.popouts.hub.borrow();
                (hub.window(udid).cloned(), hub.holder(udid).is_some_and(|o| o.devices.len() > 1))
            };
            if shared {
                // One device of a split pop-out: its panes come back, the window stays.
                recall(s, udid, None);
                return true;
            }
            match window {
                Some(w) => w.close(),
                None => return_unopened(s, udid),
            }
            true
        }
        Action::Select(udid) if s.popouts.is_open(udid) => {
            focus(s, udid);
            true
        }
        _ => false,
    }
}

/// A pop-out a unit test drives closes by handing its device straight back.
fn return_unopened(s: &mut State, udid: &str) {
    if let Some(i) = s.popouts.unopened.iter().position(|w| w.udid() == Some(udid) || w.split.tree.shows(udid)) {
        let mut w = s.popouts.unopened.remove(i);
        w.give_back();
    }
}

fn focus(s: &State, udid: &str) {
    if let Some(w) = s.popouts.hub.borrow().window(udid) {
        w.focus();
    }
}

/// Pops `udid` out: at once when the main window shows it, else once it's selected and connected.
fn pop_out(s: &mut State, udid: &str, tx: &mut Tx) {
    if s.popouts.is_open(udid) {
        return focus(s, udid);
    }
    if s.selected.as_deref() != Some(udid) {
        s.popouts.wait_for(udid);
        s.actions.push(Action::Select(udid.to_owned()));
        tx.request_poll();
        return;
    }
    if !move_out(s) {
        s.popouts.wait_for(udid);
    }
}

/// The main window's selected device's connection, taken out of it (to pop out, or for a pane
/// moving to another window): `None` while it's still connecting.
fn take_selected(s: &mut State) -> Option<Popped> {
    let info = s.selected_info().cloned()?;
    if s.live.is_none() && s.screen.is_none() && !s.offline_screen {
        return None;
    }
    if let Some((button, _)) = s.held.take()
        && let Some(l) = &s.live
    {
        crate::controls::press(l, &mut s.status, button, Direction::Up);
    }
    crate::stylus_off(s);
    // A pop-out has no CarPlay control: the device shows its iPhone screen there.
    s.live.iter().for_each(|l| {
        l.shared.leave_carplay();
    });
    let size = s.screen_size();
    let device = Popped {
        live: s.live.take(),
        screen: s.screen.take(),
        native: std::mem::take(&mut s.native),
        pixels: s.pixels.clone(),
        size,
        turn: s.screen_rotation(),
        shape: s.shape,
        backend: s.android_backend.clone(),
        scene_frames: s.hud_scene,
        android: s.scan.android.clone().filter(|a| a.info.udid == info.udid),
        info,
    };
    // The main window's next device presents into a surface of its own.
    if let Some(w) = &s.waker {
        s.native.set_waker(w.clone());
    }
    s.sized_for = None;
    Some(device)
}

/// `udid`'s connection in the main window, taken out of it: the selection's, or a side pane's.
fn take_main(s: &mut State, udid: &str) -> Option<Popped> {
    if s.selected.as_deref() == Some(udid) {
        return take_selected(s);
    }
    let i = s.split.side.iter().position(|p| p.info.udid == udid)?;
    Some(s.split.side.remove(i))
}

/// The keys a new pop-out can't take: the open windows' and those saved to reopen.
fn taken_keys(s: &State) -> Vec<String> {
    let mut keys = s.popouts.hub.borrow().keys();
    keys.extend(s.prefs.current.popout_windows.keys().cloned());
    keys.extend(s.popouts.unopened.iter().map(|w| w.key.clone()));
    keys
}

/// The size a pop-out with several panes opens at, before its user resizes it.
const SPLIT_SIZE: (f32, f32) = (1100.0, 760.0);

/// Opens pop-out `key` on `tree`, with the focused pane's connection (`device`, when it has one)
/// and the other panes' (`side`), at its saved `frame` or under a desktop point (`at`).
fn open_window(
    s: &mut State,
    key: String,
    tree: Tree,
    device: Option<Popped>,
    side: Vec<Popped>,
    frame: Option<WindowFrame>,
    at: Option<(i32, i32)>,
) {
    let first = tree.focused().device.clone();
    // Its own sidebar and framerate HUD, as they were the last time this device was out (#662, #667).
    let panel = first.as_ref().and_then(|u| s.prefs.current.popout_panes.get(u).copied()).unwrap_or_default();
    let frame_rate = first.as_ref().and_then(|u| s.prefs.current.popout_frame_rate.get(u).copied()).unwrap_or(false);
    let mut w = Window {
        hub: s.popouts.hub.clone(),
        screenshot_dir: s.prefs.current.screenshot_dir.clone(),
        keep_size: frame.is_some(),
        maximized: false,
        reopened_held: false,
        drawn_turn: Rotation::Deg0,
        synced: Some(panel),
        panel,
        frame_rate,
        frame_rate_synced: Some(frame_rate),
        key: key.clone(),
        devices: s.devices.clone(),
        keep_ring: first.as_deref().is_some_and(|u| crate::record::keeping(s, u)),
        finishes: crate::look::Finishes::default(),
        logs_synced: first.as_ref().map(|u| s.prefs.current.popout_logs.get(u).cloned().unwrap_or_default()),
        ..Window::default()
    };
    w.split.tree = tree;
    w.split.side = side;
    w.split.listed = !s.devices.is_empty();
    w.had_device = !w.split.tree.devices().is_empty();
    // Its Logs pane, as it was the last time this device was out (#1468).
    if let Some(u) = &first {
        w.debug.log_view.prefs = s.prefs.current.popout_logs.get(u).cloned().unwrap_or_default();
        w.debug.log_view.loaded = true;
    }
    if let Some(d) = &device {
        w.debug.aim(&d.info.udid, d.info.platform == sim_core::platform::Platform::Android);
        // Storage's "Reveal in Finder" opens the iOS device's data folder.
        w.debug.data_path = d.live.as_ref().map(Live::data_path);
    }
    w.debug.pane = w.loading();
    w.fitted_panel = w.panel.open;
    let split = w.split_mode();
    let fitted = match &device {
        Some(d) if !split => {
            w.min_size = min_size_for(aspect_for(d.screen_size(), w.fitted_panel));
            w.max_size = max_size_for(d.screen_size(), w.fitted_panel, d.is_watch());
            fit_panel(d.screen_size(), w.fitted_panel)
        }
        _ => {
            w.min_size = (min_w(), MIN_H);
            w.fitted_split = split;
            SPLIT_SIZE
        }
    };
    w.device = device;
    let title = first.as_deref().map(|u| w.name_of(u)).unwrap_or_default();
    let n = {
        let mut hub = s.popouts.hub.borrow_mut();
        hub.main_waker = s.waker.clone();
        let devices = w.split.tree.devices();
        for d in &devices {
            hub.claim(&key, d);
        }
        hub.open.push(Open {
            key: key.clone(),
            devices,
            title,
            panes: Vec::new(),
            window: None,
            waker: None,
            stopped: Vec::new(),
            geometry: None,
        });
        hub.trees.push((key.clone(), Some(w.split.tree.clone())));
        // The rings kept, before the main window's next poll says so (#1053).
        hub.kept = s.prefs.current.keep_ring.iter().filter(|(_, on)| **on).map(|(u, _)| u.clone()).collect();
        hub.opened += 1;
        hub.opened
    };
    w.synced_tree = Some(w.split.tree.clone());
    // A frame saved on a display that's gone opens on one that's there; a drop opens under the
    // pointer, its title bar there, and wholly inside the work area (by a screen's edge or on the
    // taskbar).
    let displays = displays(s);
    let reopened = frame.map(|f| placed(f, &displays));
    w.maximized = frame.is_some_and(|f| f.state == sim_core::window_place::State::Maximized);
    w.reopened_held = frame.is_some_and(|f| f.state != sim_core::window_place::State::Normal);
    w.placed = reopened.map(|(position, _)| position).or(at.map(|at| windows::open_under(at, fitted, &displays)));
    let size = reopened.map_or(fitted, |(_, size)| within(size, w.min_size, w.max_size));
    w.asked_size = Some(size);
    // Tests drive the window themselves: they can't open native ones. Headless runs host it
    // (anomalyco/rune#3094): `--window popout-1-1` snaps a scene's first pop-out ([`native_key`]).
    if cfg!(test) {
        s.popouts.unopened.push(w);
    } else {
        let native_key = native_key(&key, n);
        let position = w.placed;
        let window = rune::open_window(spec(native_key, w, size, position));
        if let Some(o) = s.popouts.hub.borrow_mut().entry_mut(&key) {
            o.window = Some(window);
        }
    }
}

/// The key Rune hosts pop-out `key`'s native window under, the `n`th this run opened: keyed by
/// count too, as the window's last native window may still be closing this turn. Headless
/// `--window` names it.
pub fn native_key(key: &str, n: u64) -> String {
    format!("{key}-{n}")
}

/// The displays a new window is placed on: none offline (tests name their own through
/// `set_test_displays`).
fn displays(s: &State) -> Vec<rune::Display> {
    #[cfg(test)]
    if let Some(d) = TEST_DISPLAYS.with(|cell| cell.borrow().clone()) {
        return d;
    }
    if s.offline { Vec::new() } else { rune::displays() }
}

#[cfg(test)]
thread_local! {
    static TEST_DISPLAYS: std::cell::RefCell<Option<Vec<rune::Display>>> = const { std::cell::RefCell::new(None) };
}

/// The displays new pop-outs are placed on in this test thread; none for the offline default.
#[cfg(test)]
fn set_test_displays(displays: Option<Vec<rune::Display>>) {
    TEST_DISPLAYS.with(|cell| *cell.borrow_mut() = displays);
}

/// Moves the selected device's connection into a new pop-out window. False when there's none to
/// move yet (still connecting); a device that isn't running says so on the status line.
fn move_out(s: &mut State) -> bool {
    let Some(info) = s.selected_info().cloned() else { return true };
    if info.state != DeviceState::Booted {
        s.status = Some(format!("Boot {} to pop it out", info.name));
        return true;
    }
    let Some(device) = take_selected(s) else { return false };
    let udid = device.info.udid.clone();
    let frame = s.prefs.current.popouts.get(&udid).copied().filter(|f| f.width > 0.0 && f.height > 0.0);
    let key = windows::next_key(taken_keys(s).iter().map(String::as_str));
    open_window(s, key, Tree::new(Some(udid.clone())), Some(device), Vec::new(), frame, None);
    // The main window moves on to the next running device that's still in it.
    let next = s.devices.iter().find(|d| d.state == DeviceState::Booted && d.udid != udid && !s.popouts.is_open(&d.udid));
    if let Some(next) = next.map(|d| d.udid.clone()) {
        s.actions.push(Action::Select(next));
    }
    s.status = Some(format!("{} is in its own window", s.devices.iter().find(|d| d.udid == udid).map_or(udid.as_str(), |d| &d.name)));
    true
}

/// A device or a pane of the main window, sent to the pop-out `to` names (on `target` there, or
/// beside its focused pane), or to a new window (under the desktop point `at`), with the device's
/// connection (#1459). Every pane of the main window showing the device goes with it; a device
/// already out in another pop-out comes from there.
pub fn move_from_main(s: &mut State, source: Source, to: Option<String>, target: Option<(PaneId, Zone)>, at: Option<(i32, i32)>) {
    let (udid, view3d, camera) = match &source {
        Source::Device(u) => (u.clone(), false, None),
        // A pane takes its camera along (#1460): as it is now, else as last kept.
        Source::Pane(id) => match s.split.tree.pane(*id) {
            Some(Pane { device: Some(u), view3d, camera, .. }) => {
                let live = (*view3d).then(|| crate::split_view::pose_of(&crate::split_view::Host::pane_view(s, *id)));
                (u.clone(), *view3d, live.or(*camera))
            }
            _ => return,
        },
    };
    s.split.menu = None;
    let from = s.popouts.hub.borrow().holder(&udid).map(|o| o.key.clone());
    if let Some(from) = from {
        if to.as_deref() == Some(from.as_str()) {
            return focus(s, &udid);
        }
        return recall_into(s, &udid, &from, to, target);
    }
    if s.devices.iter().any(|d| d.udid == udid && d.state != DeviceState::Booted) && to.is_none() {
        s.status = Some(format!("Boot {} to pop it out", name_of(s, &udid)));
        return;
    }
    let device = take_main(s, &udid);
    s.split.tree.remove_device(&udid);
    let pane = Pane { camera, ..Pane::new(0, Some(udid.clone()), view3d) };
    match to {
        Some(to) => {
            let mut hub = s.popouts.hub.borrow_mut();
            hub.main_waker = s.waker.clone();
            hub.send(Transfer { to, pane, target, device });
        }
        None => {
            let mut tree = Tree::new(Some(udid.clone()));
            let pane = tree.focused_mut();
            (pane.view3d, pane.camera) = (view3d, camera);
            let key = windows::next_key(taken_keys(s).iter().map(String::as_str));
            open_window(s, key, tree, device, Vec::new(), None, at);
        }
    }
    refocus_main(s);
    s.status = Some(format!("{} moved to another window", name_of(s, &udid)));
}

/// The main window's focused pane after one of its devices left: the pane beside it, or the next
/// running device in an empty stage; the window selects it.
fn refocus_main(s: &mut State) {
    if s.split.tree.focused().device.is_none()
        && let Some(next) = crate::split_view::next_device(s, None)
    {
        s.split.tree.focused_mut().device = Some(next);
    }
    let focus = s.split.tree.focus;
    crate::split_view::focus_now(s, focus);
}

/// A device's name, from the main window's list.
fn name_of(s: &State, udid: &str) -> String {
    s.devices.iter().find(|d| d.udid == udid).map_or_else(|| udid.to_owned(), crate::list::display_name)
}

/// Brings `udid` from the pop-out showing it into the main window (on `target`, or beside the
/// focused pane): Pop Back In on one device of a split pop-out, a drop of a device that's out.
pub fn recall(s: &mut State, udid: &str, target: Option<(PaneId, Zone)>) {
    let from = s.popouts.hub.borrow().holder(udid).map(|o| o.key.clone());
    if let Some(from) = from {
        recall_into(s, udid, &from, Some(windows::MAIN.to_owned()), target);
    }
}

/// Asks pop-out `from` to send `udid`'s panes to the window `to` names (a new one when `None`).
fn recall_into(s: &mut State, udid: &str, from: &str, to: Option<String>, target: Option<(PaneId, Zone)>) {
    let mut hub = s.popouts.hub.borrow_mut();
    hub.main_waker = s.waker.clone();
    hub.recalls.push(Recall { from: from.to_owned(), udid: udid.to_owned(), to, target });
    hub.wake(from);
}

/// A drag from the main window (a device row, a pane's title) let go outside it: onto another
/// window's pane or blank part, or outside every window, which opens a new one there (#1459).
pub fn drop_outside_main(s: &mut State, source: Source, at: (i32, i32)) {
    let found = windows::drop_at(&s.popouts.hub.borrow().drop_windows(), windows::MAIN, at);
    match found {
        windows::Drop::Own => {}
        windows::Drop::Pane { window, pane, zone } => move_from_main(s, source, Some(window), Some((pane, zone)), None),
        windows::Drop::Window(window) => move_from_main(s, source, Some(window), None, None),
        windows::Drop::Outside(at) => move_from_main(s, source, None, None, Some(at)),
    }
}

/// Where a window saved at `frame` opens, and its size in points: [`windows::reopen`]'s place and
/// size, capped to the work area. With no displays to check (a headless run), where it was.
fn placed(frame: WindowFrame, displays: &[rune::Display]) -> ((i32, i32), (f32, f32)) {
    let r = windows::reopen(frame, displays);
    (r.position, r.size)
}

/// The pop-out window's spec: its own state, view, hooks and 3D compositor, at
/// `position` when it has a saved frame.
fn spec(key: String, w: Window, size: (f32, f32), position: Option<(i32, i32)>) -> rune::WindowSpec<Window> {
    let maximized = w.maximized;
    let spec = AppSpec::<Window> {
        setup: Some(setup),
        poll: Some(poll_window),
        on_key: Some(window_key),
        min_size: Some(w.min_size),
        ..AppSpec::new("simee", size, Window::default, view)
    };
    // The main window's seamless frame (#607): content to the top edge, the traffic lights in
    // the toolbar's top area, which moves the window from its empty parts; on Windows that area
    // is the title band, Rune's caption buttons at its right (#2017).
    let app = crate::window_frame::apply(rune::App::new(spec))
        .on_close(on_close)
        .on_quit(on_quit)
        .on_visibility(on_visibility)
        .on_focus(on_focus)
        .maximized(maximized);
    // Its 3D panes, each its own scene (#1459).
    #[cfg(not(feature = "hot"))]
    let app = app.compositor(crate::scene::Scene::default());
    // A menu of its own, so the menu bar is this window's while it has focus: the main window's
    // View items (⌘⌥S, ⌘⌥I, ⌘⌥R) leave with it and can't change the main window's panes from here
    // (#560). An App without items would leave the bar to the main window's.
    #[cfg(target_os = "macos")]
    let app = menu(w.frame_rate).iter().map(MenuEntry::item).fold(app, rune::App::menu_item);
    #[cfg(target_os = "macos")]
    let w = Window { app: Some(app.handle()), ..w };
    rune::WindowSpec::from_app(key, app).state(w).options({
        let mut options = rune::WindowOptions::default();
        options.position = position;
        options
    })
}

/// A pop-out's View menu: Pop Back In, and its own Frame Rate (checked while its HUD is on).
/// Data on every host, so its test runs everywhere (#1557); macOS installs it.
#[cfg_attr(not(any(target_os = "macos", test)), expect(dead_code, reason = "only macOS has a menu bar to install it in"))]
fn menu(frame_rate: bool) -> Vec<MenuEntry<Window>> {
    vec![
        MenuEntry {
            id: "popout-pop-in",
            title: "Pop Back In".to_owned(),
            menu: Some("View"),
            shortcut: crate::shortcut_label::POP_OUT.spelling().to_owned(),
            checked: false,
            action: |w: &mut Window, tx: &mut Tx| {
                w.actions.push(Action::PopIn(w.udid().unwrap_or_default().to_owned()));
                tx.request_poll();
            },
        },
        MenuEntry {
            id: "popout-frame-rate",
            title: "Frame Rate".to_owned(),
            menu: Some("View"),
            shortcut: crate::panes::ViewItem::FrameRate.chord(),
            checked: frame_rate,
            action: |w: &mut Window, tx: &mut Tx| {
                w.frame_rate = !w.frame_rate;
                tx.request_poll();
            },
        },
    ]
}

/// A pop-out's framerate HUD (#667): sampled from its own device while on; a change goes to the
/// settings through the main window, and to its menu's checkmark.
fn poll_hud(w: &mut Window, t: f64, tx: &mut Tx) -> bool {
    let on = w.frame_rate && !w.hidden && w.device.as_ref().is_some_and(|d| !d.stopped());
    let source = match w.device.as_ref() {
        _ if !on => crate::hud::Source::Nothing,
        Some(Popped { live: Some(l), .. }) => crate::hud::Source::Ios {
            monitor: &l.shared.monitor,
            view_frames: u64::from(l.shared.frames.load(std::sync::atomic::Ordering::Relaxed)),
        },
        Some(Popped { screen: Some(sc), backend, .. }) => crate::hud::Source::Android {
            udid: &sc.udid,
            backend: backend.as_ref(),
            view_frames: sc.frames_read(),
            lost: sc.frames_lost(),
            zero_copy: sc.frames_zero_copy(),
        },
        Some(Popped { scene_frames: Some(r), .. }) => crate::hud::Source::Fixed(*r),
        _ => crate::hud::Source::Nothing,
    };
    let mut changed = w.hud.poll(on, t, source, tx);
    // Its Logs pane's wrap and rules go to the settings by device, as its sidebar does (#1468).
    if let Some(udid) = w.udid().map(str::to_owned)
        && let Some(prefs) = w.logs_unsynced()
    {
        let mut hub = w.hub.borrow_mut();
        hub.log_prefs.push((udid, prefs));
        if let Some(wake) = &hub.main_waker {
            wake();
        }
    }
    if w.frame_rate_synced != Some(w.frame_rate)
        && let Some(udid) = w.udid().map(str::to_owned)
    {
        changed = true;
        w.frame_rate_synced = Some(w.frame_rate);
        #[cfg(target_os = "macos")]
        if let Some(app) = &w.app
            && let Err(e) = app.set_menu(menu(w.frame_rate).iter().map(MenuEntry::item))
        {
            dlog!("simee-desktop: pop-out View menu: {e}");
        }
        let mut hub = w.hub.borrow_mut();
        hub.frame_rates.push((udid, w.frame_rate));
        if let Some(wake) = &hub.main_waker {
            wake();
        }
    }
    changed
}

/// A pop-out's record button and ring dot (#1053): read from its focused pane's device while it is
/// shown, with that device's "Keep the last 60 s" as the hub has it now.
fn poll_record(w: &mut Window, t: f64, tx: &mut Tx) -> bool {
    let device = w.device.as_ref().filter(|d| !d.stopped()).map(|d| d.info.udid.clone());
    let on = !w.hidden;
    let mut changed = false;
    if let Some(udid) = &device {
        let keep = w.hub.borrow().kept.contains(udid);
        changed |= keep != w.keep_ring;
        w.keep_ring = keep;
    }
    changed |= w.rec.poll(on, device.as_deref(), w.keep_ring, t, tx);
    if let Some(note) = w.rec.take_note() {
        w.status = Some(note);
        return true;
    }
    changed
}

/// A press or ⌘⌥R in a pop-out: its own device's recorder. The setting goes to the main window's
/// settings through the hub.
fn record_op(w: &mut Window, op: crate::record::Op) {
    let Some(udid) = w.udid().map(str::to_owned) else { return };
    match op {
        crate::record::Op::Toggle => w.rec.toggle(&udid),
        crate::record::Op::ToggleAudio => {
            if let Some(platform) = w.device.as_ref().map(|d| d.info.platform) {
                w.rec.toggle_audio(&udid, platform);
            }
        }
        crate::record::Op::Save => w.rec.save(&udid),
        crate::record::Op::KeepRing => {
            w.keep_ring = !w.keep_ring;
            {
                let mut hub = w.hub.borrow_mut();
                if w.keep_ring {
                    hub.kept.insert(udid.clone());
                } else {
                    hub.kept.remove(&udid);
                }
                hub.keep_rings.push((udid, w.keep_ring));
            }
            if let Some(wake) = &w.hub.borrow().main_waker {
                wake();
            }
            w.status = Some(format!("{}: {}", crate::record::KEEP_LABEL, if w.keep_ring { "on" } else { "off" }));
        }
    }
}

/// Every main-window poll: brings handed-back devices home and pops out a pending one once
/// it's connected. Returns whether the window should redraw.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let returned = std::mem::take(&mut s.popouts.hub.borrow_mut().returned);
    let mut changed = !returned.is_empty();
    // Each pop-out's sidebar goes to the settings by device, as its frame does.
    for (udid, panel) in std::mem::take(&mut s.popouts.hub.borrow_mut().panels) {
        s.prefs.current.popout_panes.insert(udid, panel);
    }
    for (udid, prefs) in std::mem::take(&mut s.popouts.hub.borrow_mut().log_prefs) {
        s.prefs.current.popout_logs.insert(udid, prefs);
    }
    for (udid, on) in std::mem::take(&mut s.popouts.hub.borrow_mut().frame_rates) {
        s.prefs.current.popout_frame_rate.insert(udid, on);
    }
    for r in returned {
        move_in(s, r);
    }
    changed |= poll_windows(s, t, tx);
    // A device out in its own window that stopped (here or elsewhere): its window lets go of it.
    // One whose shutdown from here is still under way keeps its connection until the stop is done
    // (a refused one keeps running): its stream ends with the emulator anyway, and the window lets
    // go in the frame the stop finishes, not on a later scan (#1462).
    {
        let mut hub = s.popouts.hub.borrow_mut();
        let in_flight = |udid: &str| s.stopping.shown(udid) == Some(DeviceState::ShuttingDown);
        let stopped: Vec<String> = hub
            .open
            .iter()
            .flat_map(|o| o.devices.iter().filter(|u| !o.stopped.contains(u) && !in_flight(u)).cloned().collect::<Vec<_>>())
            .filter(|u| s.devices.iter().any(|d| d.udid == *u && d.state != DeviceState::Booted))
            .collect();
        stopped.iter().for_each(|udid| hub.stop(udid));
    }
    if let Some(p) = &mut s.popouts.pending {
        let since = *p.since.get_or_insert(t);
        let udid = p.udid.clone();
        if s.selected.as_deref() != Some(udid.as_str()) {
            // Selected elsewhere since: that wins (its own selection may still be queued).
            if !s.actions.contains(&Action::Select(udid)) {
                s.popouts.pending = None;
            }
        } else if t - since > PENDING_FOR {
            // It never connected: a scan connecting it later doesn't pop it out unasked.
            s.popouts.pending = None;
            let name = s.selected_info().map_or(udid, |d| d.name.clone());
            let timeout = format!("{name} didn't connect in time: pop it out again once it shows");
            // The connect's own error, if it failed, is the reason: the timeout follows it.
            s.status = Some(match s.status.take() {
                Some(error) => format!("{error} ({timeout})"),
                None => timeout,
            });
            changed = true;
        } else if move_out(s) {
            s.popouts.pending = None;
            changed = true;
            tx.request_poll();
        } else {
            tx.wake_after(Duration::from_secs_f64(PENDING_FOR - (t - since) + 0.05));
        }
    }
    changed
}

/// The main window's part in the windows' traffic (#1459), every poll: it tells the pop-outs what
/// it lists and where it is, takes the panes sent to it, connects devices pop-outs ask for, keeps
/// their let-go screens paused, opens the windows they ask for, saves their trees, and reopens
/// the saved pop-outs once the devices are listed at launch.
fn poll_windows(s: &mut State, _t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let (transfers, connects, released, new_windows, actions, trees) = {
        let mut hub = s.popouts.hub.borrow_mut();
        if hub.main_waker.is_none() {
            hub.main_waker = s.waker.clone();
        }
        if hub.devices != s.devices {
            hub.devices = s.devices.clone();
            for o in &hub.open {
                if let Some(wake) = &o.waker {
                    wake();
                }
            }
        }
        hub.main_devices = s.split.tree.devices();
        let panes = if s.split.tree.is_split() {
            s.split.rects.clone()
        } else {
            s.split.stage_rect.map(|r| vec![(s.split.tree.focus, r)]).unwrap_or_default()
        };
        let geometry = if s.offline { hub.main.geometry } else { crate::panes::window_placement().as_ref().and_then(geometry_of) };
        hub.main = windows::Window { key: windows::MAIN.into(), geometry, panes };
        let (mine, rest): (Vec<Transfer>, Vec<Transfer>) =
            std::mem::take(&mut hub.transfers).into_iter().partition(|t| t.to == windows::MAIN);
        hub.transfers = rest;
        (
            mine,
            std::mem::take(&mut hub.connects),
            std::mem::take(&mut hub.released),
            std::mem::take(&mut hub.new_windows),
            std::mem::take(&mut hub.actions),
            std::mem::take(&mut hub.trees),
        )
    };
    // Trees first: a window that just closed frees its key for one opening now.
    for (key, tree) in trees {
        match tree {
            Some(tree) => {
                s.prefs.current.stage_splits.insert(key.clone(), tree);
                s.prefs.current.popout_windows.entry(key).or_insert(None);
            }
            None => {
                s.prefs.current.stage_splits.remove(&key);
                s.prefs.current.popout_windows.remove(&key);
            }
        }
    }
    for t in transfers {
        receive_main(s, t);
        changed = true;
    }
    for (key, udid) in connects {
        connect_for(s, &key, &udid);
        changed = true;
    }
    for p in released {
        crate::split_view::release(s, p);
    }
    for nw in new_windows {
        let NewWindow { pane, device, at } = nw;
        let Some(udid) = pane.device.clone() else { continue };
        let mut tree = Tree::new(Some(udid));
        let first = tree.focused_mut();
        (first.view3d, first.camera) = (pane.view3d, pane.camera);
        let key = windows::next_key(taken_keys(s).iter().map(String::as_str));
        open_window(s, key, tree, device, Vec::new(), None, at);
        changed = true;
    }
    if !actions.is_empty() {
        s.actions.extend(actions);
        tx.request_poll();
    }
    if !s.popouts.restored && (s.offline || (!s.devices.is_empty() && s.waker.is_some())) {
        s.popouts.restored = true;
        if !s.offline {
            restore_windows(s);
            changed = true;
        }
    }
    changed
}

/// A pane sent to the main window by a pop-out: it lands where the drag dropped it, on the pane
/// already showing its device, in a pane whose device is out in a pop-out, or beside the focused
/// pane; it takes focus, on the connection it came with.
fn receive_main(s: &mut State, t: Transfer) {
    let Transfer { pane, target, device, .. } = t;
    let Some(udid) = pane.device.clone() else { return };
    if let Some(mut p) = device {
        adopt(&mut p, s.waker.as_ref(), &s.outbox, s.visible);
        if s.selected.as_deref() == Some(udid.as_str()) && !s.showing_screen() {
            // The main window still selects it (it showed where it went): it is its stage again.
            s.live = p.live;
            s.screen = p.screen;
            s.native = p.native;
            s.shape = p.shape;
            s.offline_size = p.size;
            s.sized_for = None;
        } else {
            s.split.side.retain(|q| q.info.udid != udid);
            s.split.side.push(p);
        }
    }
    let tree = &s.split.tree;
    let target = target.or_else(|| {
        if let Some(&p) = tree.panes_of(&udid).first() {
            return Some((p, Zone::Center));
        }
        let f = tree.focused();
        f.device.as_ref().is_some_and(|d| *d == udid || s.popouts.is_open(d)).then_some((f.id, Zone::Center))
    });
    if let Some(id) = s.split.tree.receive(pane, target) {
        crate::split_view::focus_now(s, id);
    }
    s.status = None;
}

/// A pop-out asks for `udid`'s connection: the main window's own when it still has one (it is
/// the pop-out's device now), else a new one; a device that isn't running yet is left for the
/// pop-out to ask again.
fn connect_for(s: &mut State, key: &str, udid: &str) {
    if s.popouts.hub.borrow().holder(udid).map(|o| o.key.as_str()) != Some(key) {
        return;
    }
    let p = match take_main(s, udid) {
        Some(p) => Some(p),
        // Headless runs connect nothing.
        None if s.offline => None,
        None => match s.devices.iter().find(|d| d.udid == udid && d.state == DeviceState::Booted).cloned() {
            // An Android display is made on a thread of its own and delivered when it's ready.
            Some(info) => match crate::split_view::connect_for_window(s, &info, key) {
                Ok(p) => p,
                Err(e) => {
                    s.status = Some(format!("{}: {e}", info.name));
                    None
                }
            },
            None => None,
        },
    };
    if let Some(p) = p {
        deliver(s, key, p);
    }
}

/// A connection the main window made for pop-out `key`, handed over on its next poll.
pub fn deliver(s: &mut State, key: &str, p: Popped) {
    // A window that closed (or a new one under its key that doesn't show the device) gets
    // nothing: the main window keeps it as it does a connection a pop-out let go of.
    if s.popouts.hub.borrow().holder(&p.info.udid).map(|o| o.key.as_str()) != Some(key) {
        return crate::split_view::release(s, p);
    }
    let mut hub = s.popouts.hub.borrow_mut();
    hub.deliveries.push((key.to_owned(), p));
    hub.wake(key);
}

/// At launch: the pop-outs open when the app last quit reopen with their trees, their devices
/// connecting as each window asks; a device the main window shows stays there.
fn restore_windows(s: &mut State) {
    let open: Vec<String> = s.prefs.current.popout_windows.keys().cloned().collect();
    let mut trees = s.prefs.current.stage_splits.clone();
    // The main window's selection is its own even when its stage isn't split.
    if let Some(sel) = &s.selected {
        let main = trees.entry(windows::MAIN.into()).or_insert_with(|| Tree::new(None));
        if !main.devices().contains(sel) {
            main.split(main.focus, Edge::Right, Some(sel.clone()), false);
        }
    }
    // A device deleted since the app quit doesn't come back as a pane that never connects.
    // Only a scan that succeeded says what exists, and a scope's own list leaves out devices
    // that still exist outside it.
    let trust = !s.scan_error && !crate::scope::Scope::from_env().is_ok_and(|sc| sc.is_scoped());
    let devices = &s.devices;
    let plan = windows::restore_plan(&trees, open, |d| !trust || devices.iter().any(|x| x.udid == d));
    // What doesn't reopen is forgotten.
    let keys: Vec<String> = s.prefs.current.stage_splits.keys().filter(|k| windows::popout_number(k).is_some()).cloned().collect();
    for k in keys.iter().chain(s.prefs.current.popout_windows.keys().cloned().collect::<Vec<_>>().iter()) {
        if !plan.iter().any(|(p, _)| p == k) {
            s.prefs.current.stage_splits.remove(k);
            s.prefs.current.popout_windows.remove(k);
        }
    }
    for (key, tree) in plan {
        let frame = s.prefs.current.popout_windows.get(&key).copied().flatten();
        open_window(s, key, tree, None, Vec::new(), frame, None);
    }
}

/// Notes where each pop-out is and what it shows, for the settings: it reopens there at launch
/// (#1459); a single device's frame is kept by device too, for popping it out again.
fn save_windows(s: &mut State) {
    let mut hub = s.popouts.hub.borrow_mut();
    for (key, tree) in std::mem::take(&mut hub.trees) {
        match tree {
            Some(tree) => {
                s.prefs.current.stage_splits.insert(key, tree);
            }
            None => {
                s.prefs.current.stage_splits.remove(&key);
                s.prefs.current.popout_windows.remove(&key);
            }
        }
    }
    for o in &hub.open {
        let frame = hub.frame_of(&o.key);
        s.prefs.current.popout_windows.insert(o.key.clone(), frame);
        if let ([udid], Some(f)) = (o.devices.as_slice(), frame) {
            s.prefs.current.popouts.insert(udid.clone(), f);
        }
    }
}

/// Shows a device handed back from its window in the main window again, as its selected device,
/// on the connection it had: the device the main window showed meanwhile is switched away from.
fn move_in(s: &mut State, r: Returned) {
    let Returned { device: mut p, frame } = r;
    let udid = p.info.udid.clone();
    // One that stopped comes back as a device that isn't running, never with its last frame.
    if p.stopped() || s.devices.iter().any(|d| d.udid == udid && d.state != DeviceState::Booted) {
        p.let_go();
    }
    if let Some(f) = frame {
        s.prefs.current.popouts.insert(udid.clone(), f);
    }
    if !s.offline {
        if let Some((button, _)) = s.held.take()
            && let Some(l) = &s.live
        {
            crate::controls::press(l, &mut s.status, button, Direction::Up);
        }
        crate::stylus_off(s);
        s.pause_screen();
        s.live = None;
        if let Some(sc) = &mut p.screen {
            // Its console work reports in the main window again.
            let backend = s.android_backend.clone().unwrap_or_default();
            sc.set_console(work::Worker::start("simee-android-console", android::lookup(backend, udid.clone()), s.outbox.clone()));
            sc.set_visible(s.visible);
        }
        p.live.iter().for_each(|l| l.set_visible(s.visible));
        if let Some(w) = &s.waker {
            p.native.set_waker(w.clone());
            p.live.iter().for_each(|l| l.shared.set_waker(w.clone()));
        }
        if let Some(live) = &p.live {
            s.debug.data_path = Some(live.data_path());
            s.debug.aim(&udid, false);
            s.debug.reload(&udid);
        } else if p.screen.is_some() {
            s.debug.aim(&udid, true);
            s.debug.reload(&udid);
        }
    }
    s.live = p.live;
    s.screen = p.screen;
    s.native = p.native;
    s.shape = p.shape;
    s.offline_size = p.size;
    s.sized_for = None;
    s.selected = Some(udid);
    // Back without a connection (it stopped): the scan asked for below connects it if it's
    // running again by then.
    if !s.offline && !s.showing_screen() {
        s.scan.connect_pending = true;
    }
    if let Some(sc) = &s.scan.scanner {
        sc.follow(s.selected.as_deref());
        sc.ask(s.selected.as_deref());
    }
    s.status = None;
}

/// `App::on_close` and `App::on_quit` of the main window: notes where each pop-out is for the
/// settings; closing the main window ends the app, pop-outs included, as it did before them.
pub fn on_main_close(s: &mut State, tx: &mut Tx) {
    save_windows(s);
    {
        let hub = s.popouts.hub.borrow();
        if !hub.open.is_empty() && !rune::quitting() {
            tx.quit();
        }
    }
    // The Settings window goes with the main window (#1370).
    crate::settings_window::close(s);
    // The camera feeds this window serves end with it: remove their sockets (#870).
    sim_api::stop_feeds();
    crate::panes::on_close(s, tx);
}

/// ⌘⇧O in the main window: pops the selected device out, or back in when it's out.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_toggle(k) {
        return false;
    }
    let Some(udid) = s.selected.clone() else { return true };
    s.actions.push(if s.popouts.is_open(&udid) { Action::PopIn(udid) } else { Action::PopOut(udid) });
    tx.request_poll();
    true
}

fn is_toggle(k: &KeyEvent) -> bool {
    crate::shortcut_label::POP_OUT.matches(k)
}

/// Headless scene `popped`: the demo with its iPhone out in a window of its own, still selected,
/// so the stage says where it went and the list marks it. The pop-out is hosted headless too:
/// `--scene popped --window popout-1-1 --snap x.png` captures it (`tests/popout_snaps.rs`).
pub fn scene(s: &mut State) {
    crate::demo(s);
    move_out(s);
    s.actions.clear();
    s.status = None;
}

// Headless scenes of a pop-out on its own (#1459): `simee-desktop --snap x.png --scene popout-split`.

/// A pop-out whose panes show the demo's iPhone and Pixel (focused), synthetic screens in place of
/// connections.
fn split_window(w: &mut Window) {
    let mut s = crate::init();
    crate::demo(&mut s);
    for d in &mut s.devices {
        if ["A1", "pixel_9", "D4"].contains(&d.udid.as_str()) {
            d.state = DeviceState::Booted;
        }
    }
    w.devices = s.devices.clone();
    w.key = windows::popout_key(1);
    w.split.listed = true;
    w.split.tree = Tree::new(Some("A1".into()));
    w.split.tree.split(1, Edge::Right, Some("pixel_9".into()), false);
    w.split.tree.focus(2);
    w.device = crate::split_view::side_device(&s, "pixel_9", (360, 800), Shape::Rounded, [40, 120, 60]);
    w.split.side.extend(crate::split_view::side_device(&s, "A1", (402, 874), Shape::Rounded, [40, 60, 140]));
    w.fitted_split = true;
}

/// `popout-split`: a pop-out split in two, the iPhone beside the Pixel (focused).
pub fn split_scene(w: &mut Window) {
    split_window(w);
}

/// `popout-split-3`: three panes, the iPad below the iPhone in 3D.
pub fn split_3_scene(w: &mut Window) {
    split_window(w);
    let mut s = crate::init();
    crate::demo(&mut s);
    s.devices.iter_mut().filter(|d| d.udid == "D4").for_each(|d| d.state = DeviceState::Booted);
    w.split.tree.split(1, Edge::Bottom, Some("D4".into()), true);
    w.split.side.extend(crate::split_view::side_device(&s, "D4", (834, 1194), Shape::Rounded, [120, 60, 40]));
}

/// `popout-vision` (#1536): a Vision Pro popped out alone, its toolbar with Look around, the
/// turns and Recenter.
pub fn vision_scene(w: &mut Window) {
    let mut s = crate::init();
    crate::bodies::vision_pro_scene(&mut s);
    w.devices = s.devices.clone();
    w.key = windows::popout_key(1);
    w.split.listed = true;
    w.split.tree = Tree::new(Some("G7".into()));
    w.device = crate::split_view::side_device(&s, "G7", (1366, 1024), Shape::Rectangle, [60, 60, 120]);
}

/// `windows-popout` (#2017, docs/design/desktop-windows.md): the demo's Pixel popped out alone,
/// under Windows' frame: no traffic-light inset, the toolbar ending before the caption buttons
/// (drawn as stand-ins off Windows), the band's blank part moving the window.
pub fn windows_scene(w: &mut Window) {
    let mut s = crate::init();
    crate::demo(&mut s);
    s.devices.iter_mut().filter(|d| d.udid == "pixel_9").for_each(|d| d.state = DeviceState::Booted);
    w.devices = s.devices.clone();
    w.key = windows::popout_key(1);
    w.split.listed = true;
    w.split.tree = Tree::new(Some("pixel_9".into()));
    w.device = crate::split_view::side_device(&s, "pixel_9", (360, 800), Shape::Rounded, [40, 120, 60]);
    w.frame = Some(crate::host_terms::Host::Windows);
}

/// `popout-split-drop`: a pane of the pop-out dragged over its other pane's left edge.
pub fn split_drop_scene(w: &mut Window) {
    split_window(w);
    w.split.drag =
        Some(crate::split_view::Dragging { source: Source::Pane(1), at: [700.0, 400.0], target: Some((2, Zone::Edge(Edge::Left))) });
}

/// The pop-out scenes: a run naming one opens the pop-out as its window ([`run_scene`]).
/// A pop-out scene: its name and what it sets up.
type PopScene = (&'static str, fn(&mut Window));

pub static SCENES: [PopScene; 5] = [
    ("popout-split", split_scene),
    ("popout-split-3", split_3_scene),
    ("popout-split-drop", split_drop_scene),
    ("popout-vision", vision_scene),
    ("windows-popout", windows_scene),
];

/// Whether `args` name one of [`SCENES`].
pub fn names_scene(args: &[String]) -> bool {
    args.windows(2).any(|a| a[0] == "--scene" && SCENES.iter().any(|(n, _)| *n == a[1]))
}

/// Runs a pop-out scene headless: the pop-out is the app's one window, with its compositor.
#[cfg(not(feature = "hot"))]
pub fn run_scene(args: Vec<String>) {
    let spec = AppSpec::<Window> {
        scenes: &SCENES,
        poll: Some(poll_window),
        on_key: Some(window_key),
        ..AppSpec::new("simee", SPLIT_SIZE, Window::default, view)
    };
    crate::window_frame::apply(rune::App::new(spec)).args(args).compositor(crate::scene::Scene::default()).run();
}

/// What a pop-out's 3D toggle says: the view is the main window's (#304, #591).
pub const FLAT: &str = "The 3D view needs the scene's compositor, which this run doesn't have";

/// The device list's mark on a device that's out in its own window.
pub fn row_mark(udid: &str, t: Theme) -> El {
    icon(&icons::REVEAL, 13.0).key(crate::view::row_key("device-popped", udid)).label("In its own window").color(t.text_secondary)
}

/// What the stage shows for a selected device that's out in its own window.
pub fn placeholder(udid: &str, t: Theme) -> El {
    let (focus_udid, in_udid) = (udid.to_owned(), udid.to_owned());
    col()
        .key("popped-placeholder")
        .w_full()
        .grow(1.0)
        .center()
        .gap(14.0)
        .child(icon(&icons::REVEAL, 48.0).color(t.text_secondary))
        .child(text("This device is in its own window").font(type_::BODY).color(t.text_secondary))
        .child(
            row()
                .gap(8.0)
                .child(crate::debug::icon_button("popout-show", &icons::REVEAL, "Show Window", true, t, move |s: &mut State| {
                    focus(s, &focus_udid)
                }))
                .child(crate::debug::icon_button("popout-return", &icons::RECENTS, "Pop Back In", true, t, move |s: &mut State| {
                    s.actions.push(Action::PopIn(in_udid.clone()))
                })),
        )
}

// The pop-out window.

fn setup(w: &mut Window, waker: Waker) {
    w.outbox = work::Outbox::new(Some(waker.clone()));
    w.line.set_outbox(w.outbox.clone());
    w.waker = Some(waker.clone());
    // The sidebar's data, on API lanes of the window's own: for a live device only (a test's or a
    // headless scene's has nothing to list).
    if let Some(udid) = w.device.as_ref().filter(|d| !d.offline()).map(|d| d.info.udid.clone()) {
        w.start_debug();
        w.debug.reload(&udid);
    }
    // A new window shows: its iOS devices present even if the window they left was hidden.
    let outbox = w.outbox.clone();
    for d in w.device.iter_mut().chain(w.split.side.iter_mut()) {
        adopt(d, Some(&waker), &outbox, true);
    }
    let mut hub = w.hub.borrow_mut();
    if let Some(o) = hub.entry_mut(&w.key) {
        o.waker = Some(waker);
    }
}

/// The pop-out gained or lost focus: its band dims while it is inactive (#2017), and on losing it a
/// key held for its device's head is let go, its key-up won't arrive.
fn on_focus(w: &mut Window, focused: bool, _: &mut Tx) {
    w.inactive = !focused;
    if !focused {
        crate::vision_nav::focus_lost(w);
    }
}

/// Closing the window hands the device back to the main window; the app quitting doesn't.
fn on_close(w: &mut Window, _: &mut Tx) {
    if !rune::quitting() {
        w.give_back();
    }
}

fn on_quit(_: &mut Window, _: &mut Tx) {}

/// A hidden or minimized pop-out's Android screen reads no frames and its iOS device's capture
/// thread parks, as the main window's do.
fn on_visibility(w: &mut Window, visible: bool, tx: &mut Tx) {
    w.hidden = !visible;
    if visible && w.frame_rate {
        // Its HUD resumes sampling at once.
        tx.wake_after(std::time::Duration::from_millis(1));
    }
    for d in w.device.iter().chain(w.split.side.iter()) {
        d.screen.iter().for_each(|sc| sc.set_visible(visible));
        d.live.iter().for_each(|l| l.set_visible(visible));
    }
}

/// ⌘⇧O pops the device back in; ⌘S saves a screenshot wherever the focus is. ⌘⌥I shows and hides
/// the window's own sidebar, and ⌘⌥L, ⌘⌥N and ⌘⌥1…⌘⌥9 pick its pane (#662). The device list and
/// Resources are the main window's: their shortcuts only say so here, and change nothing there
/// (#560).
fn window_key(w: &mut Window, k: &KeyEvent, tx: &mut Tx) -> bool {
    use crate::sidebar::Host;
    // Its panes' keys, as the main window's (#1459): ⌘D, ⌘⇧D, ⌘⌥W, ⌘⌥ and an arrow.
    if crate::split_view::on_key(w, k, tx) {
        return true;
    }
    // Ctrl+W closes it on Windows, as a document window there closes (#2015); it hands the device
    // back as its close button does. macOS's ⌘W is the window's own.
    if crate::shortcut_label::host() == crate::host_terms::Host::Windows && crate::shortcut_label::CLOSE_WINDOW.matches(k) {
        w.give_back();
        tx.close_window();
        return true;
    }
    // Windows' F11 (full screen) and F1 (the documentation), as the main window's (#2262).
    if crate::view::windows_window_key(k) {
        if crate::shortcut_label::matches("f11", k) {
            tx.toggle_full_screen();
            return true;
        }
        if crate::shortcut_label::matches("f1", k) {
            if let Err(e) = tx.open_url(crate::menubar::DOCS_URL) {
                w.status = Some(format!("couldn't open the documentation: {e:?}"));
            }
            tx.request_poll();
            return true;
        }
    }
    let pane = match crate::panes::ViewItem::for_key(k) {
        Some(crate::panes::ViewItem::Data(pane)) => Some(pane),
        Some(crate::panes::ViewItem::Inspector) => {
            w.panel.open = !w.panel.open;
            tx.request_poll();
            return true;
        }
        // This window's own framerate HUD (#667).
        Some(crate::panes::ViewItem::FrameRate) => {
            w.frame_rate = !w.frame_rate;
            tx.request_poll();
            return true;
        }
        Some(_) => {
            w.status = Some("The device list and Resources are in the main window".into());
            return true;
        }
        None => crate::sidebar::for_key(k),
    };
    if let Some(pane) = pane {
        w.pick(pane);
        tx.request_poll();
        return true;
    }
    let action = if is_toggle(k) {
        Action::PopIn(w.udid().unwrap_or_default().to_owned())
    } else if crate::record::is_key(k) {
        Action::Record(crate::record::Op::Toggle)
    } else if crate::keys::map(k) == KeyAction::Screenshot {
        Action::Screenshot
    } else {
        return false;
    };
    w.actions.push(action);
    tx.request_poll();
    true
}

/// The toolbar controls a pop-out performs: the device's own (a Vision Pro's Look around, head
/// turns and Recenter included, #1536), without the stylus or CarPlay (main-window modes) or the
/// 3D view's.
pub fn controls(d: &DeviceInfo) -> Vec<crate::controls::Control> {
    crate::controls::for_device(d)
        .into_iter()
        .filter(|c| {
            !matches!(c.action, Action::ToggleStylus | Action::ToggleCarPlay | Action::ToggleCar | Action::ToggleView3d | Action::View3d(_))
        })
        .collect()
}

fn button(key: &str, glyph: &'static Icon, label: &str, action: Action, t: Theme) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(28.0)
        .px(7.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .on_press(move |w: &mut Window| w.actions.push(action.clone()))
        .child(icon(glyph, 15.0).color(t.text))
}

/// One of the pop-out toolbar's buttons after its title: on the bar while there's room, else in
/// its overflow menu (…, [`Bar`]).
struct Tool {
    key: String,
    glyph: &'static Icon,
    label: String,
    press: Press,
}

/// What a toolbar button does.
#[derive(Clone)]
enum Press {
    Action(Action),
    /// Shows or hides the window's sidebar.
    Sidebar,
    /// Nothing: dimmed, with the reason.
    Dimmed(&'static str),
    /// The focused pane's 2D/3D choice flips.
    View3d,
}

/// A toolbar button and the gap before it, in points: the icon (15) and its padding (7 each
/// side), and the toolbar's gap (8). The sidebar toggle (28) is a point narrower.
const TOOL_W: f32 = 15.0 + 14.0 + 8.0;

/// What the device title keeps of the toolbar before buttons go to the overflow menu: none, as
/// at a phone's fitted width (the window's own title names the device too).
const TITLE_MIN: f32 = 0.0;

/// The pop-out toolbar's buttons (#850): a portrait phone's pop-out can be dragged narrower than
/// the toolbar is wide, so the buttons that don't fit after the title go to an overflow menu (…)
/// at the end instead of past the window's edge. Pop back in and the sidebar toggle stay longest,
/// then the device's own buttons in order; the dimmed 3D toggle leaves first.
struct Bar {
    shown: Vec<Tool>,
    more: Vec<Tool>,
}

impl Bar {
    /// `room` is the width past the toolbar's leading padding (`None` before its first layout).
    fn of(w: &Window, room: Option<f32>) -> Bar {
        let Some(d) = &w.device else { return Bar { shown: Vec::new(), more: Vec::new() } };
        let mut tools = Vec::new();
        if !d.stopped() {
            for c in controls(&d.info) {
                tools.push(Tool { key: c.key.into(), glyph: c.icon, label: c.label.into(), press: Press::Action(c.action) });
            }
            // The focused pane's 3D toggle (#1459); dimmed with the reason without the compositor.
            let press = if crate::scene::supported() { Press::View3d } else { Press::Dimmed(FLAT) };
            tools.push(Tool { key: "view3d-button".into(), glyph: &crate::view::CUBE, label: crate::view::view3d_label(), press });
        }
        tools.push(Tool {
            key: "popin-button".into(),
            glyph: &icons::RECENTS,
            label: format!("Pop back in ({})", crate::shortcut_label::POP_OUT.label()),
            press: Press::Action(Action::PopIn(d.info.udid.clone())),
        });
        // The window's own sidebar (#662).
        let title = if w.panel.open { "Hide Sidebar" } else { "Show Sidebar" };
        tools.push(Tool { key: "popout-sidebar-toggle".into(), glyph: &icons::SIDEBAR_RIGHT, label: title.into(), press: Press::Sidebar });
        let n = tools.len();
        // Whole, the sidebar toggle ends it, a point narrower than [`TOOL_W`]; overflowing, the …
        // ends it at a whole [`TOOL_W`], so that point isn't there to borrow.
        let Some(room) = room.map(|r| r - TITLE_MIN).filter(|&r| r + 1.0 < n as f32 * TOOL_W) else {
            return Bar { shown: tools, more: Vec::new() };
        };
        let fit = (room / TOOL_W).floor().max(0.0) as usize;
        // The … takes one place. What stays, most needed first.
        let rank = |i: usize| match tools[i].press {
            Press::Action(Action::PopIn(_)) => 0,
            Press::Sidebar => 1,
            Press::Dimmed(_) => n + 2,
            Press::Action(_) | Press::View3d => 2 + i,
        };
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| rank(i));
        let keep: Vec<bool> = (0..n).map(|i| order.iter().take(fit.saturating_sub(1)).any(|&j| j == i)).collect();
        let (mut shown, mut more) = (Vec::new(), Vec::new());
        for (tool, keep) in tools.into_iter().zip(keep) {
            if keep { shown.push(tool) } else { more.push(tool) }
        }
        Bar { shown, more }
    }

    /// The toolbar's buttons after the title.
    fn buttons(&self, w: &Window, t: Theme) -> Vec<El> {
        let mut out: Vec<El> = self
            .shown
            .iter()
            .map(|c| match &c.press {
                Press::Action(a) => button(&c.key, c.glyph, &c.label, a.clone(), t),
                Press::Dimmed(why) => crate::view::toggle_button(&c.key, c.glyph, &c.label, false, Some(why), t),
                Press::Sidebar => {
                    crate::panes::glyph_toggle(&c.key, c.glyph, &c.label, &crate::panes::ViewItem::Inspector.shortcut(), w.panel.open, t)
                        .on_press(|w: &mut Window| w.panel.open = !w.panel.open)
                }
                Press::View3d => crate::view::toggle_button(&c.key, c.glyph, &c.label, w.split.tree.focused().view3d, None, t)
                    .on_press(|w: &mut Window| w.split.tree.focused_mut().view3d ^= true),
            })
            .collect();
        if !self.more.is_empty() {
            let names: Vec<&str> = self.more.iter().map(|c| c.label.as_str()).collect();
            let label = format!("More: {}", names.join(", "));
            out.push(
                crate::view::toggle_button("popout-more", &crate::view::MORE, &label, w.toolbar_menu, None, t)
                    .on_press(|w: &mut Window| w.toolbar_menu = !w.toolbar_menu),
            );
        }
        out
    }

    /// The overflow menu, while it's open: under its button, over the window. A pick, a press
    /// outside it or Escape closes it.
    fn menu(&self, w: &Window, t: Theme) -> Option<El> {
        if !w.toolbar_menu || self.more.is_empty() {
            return None;
        }
        let mut menu = col()
            .key("popout-toolbar-menu")
            .role("menu")
            .label("More")
            .anchored("popout-more", rune::Side::Bottom, rune::Align::End, 4.0)
            .modal(true, |w: &mut Window| w.toolbar_menu = false)
            .min_w(180.0)
            .padding(4.0)
            .gap(2.0)
            .radius(radius::MD)
            .fill(t.card)
            .border(1.0, t.card_border)
            .shadow(6.0, 18.0, rune::Color::BLACK.alpha(0.45));
        for c in &self.more {
            let item = row()
                .key(format!("{}-more", c.key))
                .role("menuitem")
                .label(c.label.clone())
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(radius::SM);
            let item = match c.press.clone() {
                Press::Dimmed(why) => item
                    .help(why.to_owned())
                    .disabled(true)
                    .child(icon(c.glyph, 15.0).color(t.text_secondary.alpha(0.5)))
                    .child(text(c.label.clone()).font(type_::LABEL).color(t.text_secondary)),
                press => item
                    .hover(t.hover)
                    .on_press(move |w: &mut Window| {
                        w.toolbar_menu = false;
                        match &press {
                            Press::Action(a) => w.actions.push(a.clone()),
                            Press::Sidebar => w.panel.open = !w.panel.open,
                            Press::View3d => w.split.tree.focused_mut().view3d ^= true,
                            Press::Dimmed(_) => {}
                        }
                    })
                    .child(icon(c.glyph, 15.0).color(t.text))
                    .child(text(c.label.clone()).font(type_::LABEL).color(t.text)),
            };
            menu = menu.child(item);
        }
        Some(menu)
    }
}

/// A pop-out (#607): seamless like the main window. Its toolbar floats in the window's top area
/// beside the traffic lights, on the window's own background with no rule under it, and its
/// empty parts move the window; the screen is centered below it.
pub fn view(w: &Window, cx: &mut Cx<Window>) -> El {
    // Windows' text size (#2020), as the main window follows it.
    cx.zoom(crate::host_look::text_zoom(crate::host_look::Look::from_env().is_windows(), cx.system_text_scale(), None));
    // Its 3D panes hold their environments' motion still under reduced motion (#1383).
    w.split.envs.note_reduced_motion(cx.is_reduced_motion());
    // The frame's facts (#2017): the host a scene emulates, and what the caption buttons take.
    crate::window_frame::begin_frame(w.frame, cx.chrome_insets());
    let t = tok::theme(true);
    // An inactive window dims its title and caption glyphs on Windows, as Windows does (#2017).
    let inactive = crate::window_frame::inactive_ink(crate::window_frame::host(), !w.inactive, true, None);
    if let Some(ink) = inactive {
        cx.caption_color(ink);
    }
    let root = col().key("popout-window").w_full().h_full().fill(t.bg);
    let split = w.split_mode();
    // Waiting for its focused device's connection (a window reopened at launch): its panes say so.
    let waiting = w.device.is_none() && (split || w.split.tree.focused().device.is_some());
    let d = match &w.device {
        Some(d) => Some(d),
        None if waiting => None,
        None => {
            return root.center().child(text("Back in the main window").key("popout-empty").font(type_::BODY).color(t.text_secondary));
        }
    };
    let title = match d {
        Some(d) => format!("{} · {}", d.info.name, d.info.label()),
        None => w.split.tree.focused().device.as_deref().map_or_else(|| "simee".into(), |u| w.name_of(u)),
    };
    // The buttons' room is what the layout gave the bar, read back in the same commit (the first
    // frame too), less its leading padding: the last button may take the trailing inset, as it
    // does at a phone's fitted width ([`MIN_W`]). Windows' caption buttons take the band's right
    // end (#2017): the bar ends before them, and its room leaves them out.
    let caption = crate::window_frame::trailing();
    let pad = crate::window_frame::leading(cx.titlebar_inset()).max(0.0) + crate::panes::TOGGLE_INSET;
    let tools = Bar::of(w, cx.layout_with("popout-controls", |r| r[2].floor()).map(|r| r - pad - caption));
    let mut bar = crate::panes::drag_band(
        row()
            .key("popout-controls")
            .w_full()
            .h(crate::panes::title_h())
            .min_h(crate::panes::title_h())
            .pl(pad)
            .pr(crate::panes::TOGGLE_INSET + caption)
            .gap(8.0)
            .center_y()
            .on_layout(move |w: &mut Window, r: [f32; 4]| w.bar_room = Some(r[2].floor() - pad - caption)),
    );
    bar = bar.child(text(title).key("popout-title").font(type_::SECTION).color(inactive.unwrap_or(t.text)).grow(1.0).min_w(0.0).truncate());
    bar = bar.children(tools.buttons(w, t));
    let stopped = d.is_some_and(Popped::stopped);
    let body = match d {
        // Several panes, or one in 3D (#1459): the window's tree, each pane its own device.
        _ if split || waiting => crate::split_view::tree_body(w, &mut |w: &Window, p: &Pane| pane(w, p, t)),
        Some(d) if d.stopped() => col()
            .key("popout-stopped")
            .w_full()
            .grow(1.0)
            .center()
            .child(text("The device stopped").font(type_::BODY).color(t.text_secondary)),
        Some(d) => screen(d),
        None => el(),
    };
    // The record bar centers on the stage's width as the last layout gave it.
    let area_w = cx.layout_with("popout-area", |r| r[2].floor());
    // The device alone in its canvas (#662), with the window's sidebar beside it when open.
    let mut below = col().key("popout-body").w_full().grow(1.0).min_h(0.0).px(16.0).pt(4.0).pb(16.0).gap(12.0).child(
        col()
            .key("popout-area")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .on_layout(|w: &mut Window, r: [f32; 4]| w.split.stage_rect = Some(r))
            .child(body)
            // Its framerate HUD over the stage's corner (#667): inert.
            .children((w.frame_rate && d.is_some() && !stopped).then(|| crate::hud::overlay(&w.hud.readout())))
            .children(crate::split_view::stage_highlight(w, t).filter(|_| !split))
            // Its record button and ring dot (#1053), for the focused pane's device.
            .children(
                (d.is_some() && !stopped).then(|| crate::record::overlay::<Window>(&crate::record::View::of(&w.rec, w.keep_ring), area_w)),
            ),
    );
    if let Some(msg) = &w.status {
        below = below.child(text(msg.clone()).key("popout-status").font(type_::MONO_CAPTION).color(t.text_secondary).truncate());
    }
    let tabs_w = cx.layout_with("sidebar-tabs", |r| r[2].floor());
    let main = row().key("popout-main").w_full().grow(1.0).min_h(0.0).child(col().grow(1.0).min_w(0.0).h_full().child(below));
    let main = if w.panel.open { main.child(sidebar(w, tabs_w, t)) } else { main };
    root.child(bar)
        .child(main)
        .children(crate::sidebar::tab_menu::<Window>(&crate::sidebar::PaneId::ALL, w.panel.pane, tabs_w, w.menu && w.panel.open, t))
        .children(tools.menu(w, t))
        .children(w.confirm.as_ref().map(|tool| crate::palette::sheet::<Window>(tool, true, t)))
        .children(crate::split_view::menu(w, t))
        .children(crate::split_view::ghost(w, t))
        // A scene emulating Windows' frame on another host draws the caption buttons Rune draws there.
        .children(crate::window_frame::stand_in_caption(inactive.unwrap_or(t.text)))
        // Windows' app icon at the band's left (#2017).
        .children(crate::window_frame::app_icon())
}

/// One of a pop-out's panes (#1459): its title over its device's screen (flat, or in 3D under its
/// own camera), or why there's nothing to show.
fn pane(w: &Window, p: &Pane, t: Theme) -> El {
    let id = p.id;
    let content = match p.device.as_deref() {
        None => crate::split_view::empty::<Window>(id, "Drag a pane here from another window".into(), None, t),
        Some(udid) => match w.connection(udid) {
            Some(c) if c.stopped() => crate::split_view::empty::<Window>(id, format!("{} stopped", c.info.name), None, t),
            Some(c) => {
                let (size, turn) = c.screen_view();
                let three = pane_body(w, p, c);
                let key = format!("pane-screen-{id}");
                let flat = crate::split_view::screen(key, size, turn, c.shape, (&c.live, &c.screen), &c.native, &c.pixels, three.is_some());
                match three {
                    Some((body, size, turn)) => crate::split_view::scene_stage(w, p, flat, body, size, turn),
                    None => crate::split_view::flat_pane::<Window>(flat, id),
                }
            }
            None => crate::split_view::why_not(w, id, udid, t),
        },
    };
    crate::split_view::pane_frame(w, p, crate::split_view::pane_body_el::<Window>(id, content), t)
}

/// Reads the case colors of the devices its 3D panes show when their files change (#1515).
fn poll_finishes(w: &mut Window, t: f64) -> bool {
    let mut devices: Vec<String> = Vec::new();
    w.split.tree.each_pane(|p| {
        if let Some(d) = p.device.as_ref().filter(|d| p.view3d && !devices.contains(d)) {
            devices.push(d.clone());
        }
    });
    crate::look::poll_finishes(&mut w.finishes, &devices, t)
}

/// Pane `p`'s body and screen when it shows its device in 3D: where the compositor draws.
fn pane_body(w: &Window, p: &Pane, c: &Popped) -> Option<(std::sync::Arc<sim_body::body::Body>, (u32, u32), Rotation)> {
    if !(p.view3d && crate::scene::supported()) {
        return None;
    }
    let (size, turn) = c.screen_view();
    let body = device_body(&w.devices, c)?;
    crate::scene::place(&body, size, turn)?;
    Some((body, size, turn))
}

/// A connection's device body, as the main window finds its own ([`crate::scene::body_with`]):
/// decided by the device as the main window last listed it (`listed`; the connection's own copy
/// while it lists nothing), so a running Android device's comes from its AVD as read.
fn device_body(listed: &[DeviceInfo], c: &Popped) -> Option<std::sync::Arc<sim_body::body::Body>> {
    let info = listed.iter().find(|d| d.udid == c.info.udid).unwrap_or(&c.info);
    crate::scene::body_with(info, c.android.as_ref())
}

/// The body pop-out pane `p` is drawn as: its device's, in that device's case color (#1515).
pub fn drawn(w: &Window, p: &crate::split_view::PaneScene) -> std::sync::Arc<sim_body::body::Body> {
    w.finishes.styled(&p.device, p.body.clone())
}

/// The 3D panes a pop-out's compositor draws this frame, each its own scene (#1459).
pub fn scenes(w: &Window) -> Vec<crate::split_view::PaneScene> {
    let mut out = Vec::new();
    // Every frame: no list of the panes, and none of the scenes unless a pane is in 3D.
    w.split.tree.each_pane(|p| {
        let Some(c) = p.device.as_deref().and_then(|u| w.connection(u)) else { return };
        let Some((body, size, turn)) = pane_body(w, p, c) else { return };
        out.push(crate::split_view::PaneScene {
            mark: crate::split_view::SCENE_MARK + p.id,
            focused: false,
            body,
            size,
            turn,
            device: c.info.udid.clone(),
            view: w.pane_view(p.id),
        });
    });
    out
}

/// A drag on pane `id`'s flat screen: its press focuses the pane (and its device), and every
/// phase goes to that device, in its pixels.
fn touch(w: &mut Window, id: PaneId, d: &Drag, tx: &mut Tx) {
    if d.phase == Phase::Down {
        w.focus_pane_now(id);
    }
    let focused = w.split.tree.focused();
    if focused.id != id || w.udid() != focused.device.as_deref() {
        return;
    }
    let Some((dw, dh)) = w.device.as_ref().map(Popped::screen_size) else { return };
    let (x, y) = (d.x / d.w.max(1.0) * dw as f32, d.y / d.h.max(1.0) * dh as f32);
    w.inputs.push(match d.phase {
        Phase::Down => Input::Down(x, y),
        Phase::Move => Input::Move(x, y),
        Phase::Up => Input::Up(x, y),
    });
    tx.request_poll();
}

/// The pop-out's sidebar (`popout-sidebar`, #662): the main window's tab bar over the selected
/// pane, for this window's own device; a pane the main window keeps says so.
fn sidebar(w: &Window, tabs_w: Option<f32>, t: Theme) -> El {
    use crate::sidebar::{PaneId, body_area};
    let pane = w.panel.pane;
    let body = match pane.pane().popout {
        Some(body) => body(w, t),
        None => crate::sidebar::no_device(
            pane,
            &format!("{} is the main window's: pop the device back in ({}) to see it", pane.name(), crate::shortcut_label::POP_OUT.label()),
            t,
        ),
    };
    col()
        .key("popout-sidebar")
        .w(PANEL_W)
        .min_w(PANEL_W)
        .h_full()
        .padding(crate::sidebar::PAD)
        .pt(4.0)
        .gap(10.0)
        .fill(crate::panes::pane_fill(t))
        .child(el().key("popout-sidebar-line").w(1.0).h_full().fill(t.separator).pin(Some(0.0), Some(0.0), None, Some(0.0)))
        .child(crate::sidebar::tab_bar::<Window>(&PaneId::ALL, pane, tabs_w, w.menu, t))
        .child(body_area(body, pane.scrolls_itself()))
}

/// Why a pop-out's pane has nothing to show for its device, if it hasn't.
fn why_empty(w: &Window) -> Option<String> {
    let d = w.device.as_ref()?;
    d.stopped().then(|| format!("{} stopped", d.info.name))
}

/// The pop-out's Logs pane: the log of its own device. iOS's is loaded by its buttons; an Android
/// device's guest log is read on the window's own API lane while the pane shows.
pub fn logs_body(w: &Window, t: Theme) -> El {
    use crate::sidebar::{PaneId, header, no_device};
    if let Some(why) = why_empty(w) {
        return no_device(PaneId::Logs, &why, t);
    }
    if w.device.as_ref().is_some_and(|d| d.info.platform == sim_core::platform::Platform::Android) {
        return col().w_full().h_full().gap(6.0).child(header(PaneId::Logs, Vec::new(), t)).child(crate::logs::pane::<Window>(
            &w.debug,
            "pane-log",
            None,
            crate::view::EMPTY_LOG,
            t,
        ));
    }
    col()
        .w_full()
        .h_full()
        .gap(6.0)
        .child(header(PaneId::Logs, crate::debug::view_trailing::<Window>(&w.debug, t), t))
        .child(crate::debug::logs_view::<Window>(&w.debug, t))
}

/// The pop-out's Network pane: shaping and the requests table, for its device.
pub fn network_body(w: &Window, t: Theme) -> El {
    use crate::sidebar::{PaneId, no_device};
    if let Some(why) = why_empty(w) {
        return no_device(PaneId::Network, &why, t);
    }
    crate::debug::network_pane::<Window>(&w.debug, PANEL_W - 2.0 * crate::sidebar::PAD, t)
}

/// The pop-out's Storage pane.
pub fn storage_body(w: &Window, t: Theme) -> El {
    use crate::sidebar::{PaneId, header, no_device};
    if let Some(why) = why_empty(w) {
        return no_device(PaneId::Storage, &why, t);
    }
    col()
        .w_full()
        .gap(6.0)
        .child(header(PaneId::Storage, crate::debug::view_trailing::<Window>(&w.debug, t), t))
        .child(crate::debug::storage_view::<Window>(&w.debug, t))
}

/// The pop-out's Processes pane.
pub fn processes_body(w: &Window, t: Theme) -> El {
    use crate::sidebar::{PaneId, header, no_device};
    if let Some(why) = why_empty(w) {
        return no_device(PaneId::Processes, &why, t);
    }
    col()
        .w_full()
        .gap(6.0)
        .child(header(PaneId::Processes, crate::debug::view_trailing::<Window>(&w.debug, t), t))
        .child(crate::debug::processes_view::<Window>(&w.debug, t))
}

/// Keys on the focused screen go to the device (a Vision Pro in Look around walks and turns with
/// them instead, [`crate::vision_nav::key`]); what maps to nothing is left to the window.
fn device_key(w: &mut Window, k: &KeyEvent, tx: &mut Tx) -> bool {
    // Windows' own window keys (F1, F11, Alt and a digit) are the window's, not the device's (#2262).
    if crate::view::windows_window_key(k) {
        return false;
    }
    if crate::vision_nav::key(w, k) {
        tx.request_poll();
        return true;
    }
    let action = crate::keys::map(k);
    let handled = action != KeyAction::Ignore;
    if handled {
        w.inputs.push(Input::Key(action));
    }
    handled
}

/// The live screen, flat, filling the window at the device's aspect ratio. Pointer positions are
/// local to it, so they map to device pixels by scaling alone.
fn screen(d: &Popped) -> El {
    // One snapshot of the size and the turn, as the main window's redraw takes them (#957).
    let ((w, h), turn) = d.screen_view();
    let ratio = w as f32 / h.max(1) as f32;
    let corners = crate::view::screen_radius(d.shape, 10_000.0);
    let device = el().key("popout-screen").aspect_fit(ratio).radius(corners);
    let device = match (&d.live, &d.screen) {
        // Turned upright as the main window does: the Duo's inner screen, a turned iPhone (#800).
        (Some(_), _) => crate::view::live_surface(device, &d.native, turn, ratio, corners, "popout-pixels"),
        (None, Some(sc)) => crate::view::android_screen(device, sc, turn, ratio, corners),
        (None, None) if turn != Rotation::Deg0 => crate::view::turned(device, &d.pixels, turn, ratio, corners),
        (None, None) => device.pixels(&d.pixels),
    };
    let device = device
        .focusable(true)
        .on_layout(|w: &mut Window, r: [f32; 4]| w.screen_view = (r[2], r[3]))
        .on_drag(|w: &mut Window, drag: &mut Drag, _: &mut Tx| {
            let Some((dw, dh)) = w.device.as_ref().map(Popped::screen_size) else { return };
            let (x, y) = (drag.x / drag.w.max(1.0) * dw as f32, drag.y / drag.h.max(1.0) * dh as f32);
            w.inputs.push(match drag.phase {
                Phase::Down => Input::Down(x, y),
                Phase::Move => Input::Move(x, y),
                Phase::Up => Input::Up(x, y),
            });
        })
        .on_key(device_key)
        .on_key_up(|w: &mut Window, k: &KeyEvent, _: &mut Tx| crate::vision_nav::key_up(w, k))
        .on_wheel(|w: &mut Window, e: rune::WheelEvent, tx: &mut Tx| {
            let on = crate::vision_nav::wheel(w, e.dy);
            if on {
                tx.request_poll();
            }
            on
        })
        // A headset's head turns with ⌘ and the mouse, and a Vision Pro's gaze follows the
        // pointer, as on the main window's stage (#1536).
        .on_pointer_move_local(|w: &mut Window, p: rune::PointerEvent, tx: &mut Tx| {
            let id = w.split.tree.focus;
            crate::split_view::look(w, id, &p, tx);
        })
        .on_hover_change(|w: &mut Window, inside: bool, _: &mut Tx| {
            let id = w.split.tree.focus;
            crate::split_view::hovered(w, id, inside);
        });
    col().w_full().grow(1.0).min_h(0.0).center().child(device)
}

/// Seconds before a pop-out asks again for a connection that didn't come.
const ASK_AGAIN: f64 = 3.0;

/// A pop-out's panes, every poll (#1459): panes sent here land and take focus with the
/// connections they came with; connections the main window made arrive; devices wanted elsewhere
/// leave; the focused pane's device is the window's; connections no pane needs are let go,
/// missing ones asked of the main window; the hub hears what this window shows and where its
/// panes are, and the settings its tree. A window whose last pane left closes.
fn poll_split(w: &mut Window, t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let key = w.key.clone();
    let (transfers, deliveries, recalls) = {
        let mut hub = w.hub.borrow_mut();
        if !hub.devices.is_empty() && hub.devices != w.devices {
            w.devices = hub.devices.clone();
            changed = true;
        }
        let (mine, rest): (Vec<Transfer>, Vec<Transfer>) = std::mem::take(&mut hub.transfers).into_iter().partition(|t| t.to == key);
        hub.transfers = rest;
        let (got, rest): (Vec<Delivery>, Vec<Delivery>) = std::mem::take(&mut hub.deliveries).into_iter().partition(|(k, _)| *k == key);
        hub.deliveries = rest;
        let (recalled, rest): (Vec<Recall>, Vec<Recall>) = std::mem::take(&mut hub.recalls).into_iter().partition(|r| r.from == key);
        hub.recalls = rest;
        (mine, got, recalled)
    };
    w.split.listed = !w.devices.is_empty();
    let outbox = w.outbox.clone();
    for tr in transfers {
        changed = true;
        let Transfer { pane, target, device, .. } = tr;
        if let Some(mut p) = device {
            adopt(&mut p, w.waker.as_ref(), &outbox, !w.hidden);
            let udid = p.info.udid.clone();
            if let Some(old) = w.take_connection(&udid) {
                w.release(old);
            }
            w.split.side.push(p);
        }
        // A window that was waiting on nothing (it had just one empty pane) takes it whole.
        if let Some(id) = w.split.tree.receive(pane, target) {
            w.focus_pane_now(id);
        }
        w.had_device = true;
    }
    for (_, mut p) in deliveries {
        changed = true;
        adopt(&mut p, w.waker.as_ref(), &outbox, !w.hidden);
        let udid = p.info.udid.clone();
        w.asked.retain(|(u, _)| *u != udid);
        if !w.split.tree.shows(&udid) || w.connection(&udid).is_some() {
            w.release(p);
        } else if w.split.tree.focused().device.as_deref() == Some(udid.as_str()) && w.device.is_none() {
            w.device = Some(p);
            w.device_changed();
        } else {
            w.split.side.push(p);
        }
    }
    for r in recalls {
        if let Some(&id) = w.split.tree.panes_of(&r.udid).first() {
            w.send_pane(id, r.to, r.target, None);
            changed = true;
        }
    }
    w.sync_focus();
    // Side connections no pane needs (and a device's second one) go.
    let shown = w.split.tree.devices();
    let focused = w.udid().map(str::to_owned);
    let mut keep: Vec<Popped> = Vec::new();
    for p in std::mem::take(&mut w.split.side) {
        let udid = p.info.udid.clone();
        let stopped = w.hub.borrow().stopped(&udid);
        if shown.contains(&udid) && focused.as_ref() != Some(&udid) && !keep.iter().any(|q| q.info.udid == udid) && !stopped {
            keep.push(p);
        } else {
            changed = true;
            if stopped && let Some(o) = w.hub.borrow_mut().entry_mut(&key) {
                o.stopped.retain(|u| *u != udid);
            }
            w.release(p);
        }
    }
    w.split.side = keep;
    // Devices on screen with no connection yet: the main window connects them.
    w.asked.retain(|(u, at)| shown.contains(u) && t - at < ASK_AGAIN);
    for udid in &shown {
        let running = w.devices.iter().any(|d| d.udid == *udid && d.state == DeviceState::Booted);
        if !running || w.connection(udid).is_some() || w.asked.iter().any(|(u, _)| u == udid) {
            continue;
        }
        w.asked.push((udid.clone(), t));
        let mut hub = w.hub.borrow_mut();
        hub.claim(&key, udid);
        hub.connects.push((key.clone(), udid.clone()));
        hub.wake_main();
        tx.wake_after(Duration::from_secs_f64(ASK_AGAIN));
    }
    // Each unfocused 3D pane's camera: its motion's frames; a closed pane's goes.
    let tree = &w.split.tree;
    w.split.views.retain(|(p, _)| tree.has_pane(*p));
    w.split.rects.retain(|(p, _)| tree.has_pane(*p));
    for (_, v) in &mut w.split.views {
        if v.step(t) {
            changed = true;
            if v.moving() {
                tx.wake_after(Duration::ZERO);
            }
        }
    }
    // Each camera at rest kept with its pane, so the saved layout brings it back (#1460), and each
    // 3D pane lit by its own device's environment.
    crate::split_view::keep_cameras(&mut w.split, None);
    let supported = crate::scene::supported();
    changed |= w.split.envs.poll(&w.split.tree, |p| supported && p.view3d, t, tx);
    // What the hub knows of this window: its devices, name and panes.
    {
        let title = w.split.tree.focused().device.as_deref().map(|u| w.name_of(u)).unwrap_or_default();
        let panes = if w.split_mode() {
            w.split.rects.clone()
        } else {
            w.split.stage_rect.map(|r| vec![(w.split.tree.focus, r)]).unwrap_or_default()
        };
        let mut hub = w.hub.borrow_mut();
        for d in &shown {
            hub.claim(&key, d);
        }
        if let Some(o) = hub.entry_mut(&key) {
            o.devices.retain(|d| shown.contains(d));
            o.title = title;
            o.panes = panes;
        }
    }
    if w.synced_tree.as_ref() != Some(&w.split.tree) {
        w.synced_tree = Some(w.split.tree.clone());
        let mut hub = w.hub.borrow_mut();
        if hub.entry(&key).is_some() {
            hub.trees.push((key.clone(), Some(w.split.tree.clone())));
            hub.wake_main();
        }
        changed = true;
    }
    if !shown.is_empty() {
        w.had_device = true;
    }
    // Its last pane left for another window: it closes, asking nothing.
    if w.had_device && w.split.tree.is_empty() && w.device.is_none() && w.split.side.is_empty() {
        w.give_back();
        tx.close_window();
        return true;
    }
    changed
}

/// Every pop-out poll: the toolbar's actions and the screen's input, on this window's device
/// only; status lines; the window's title and its fit to the screen.
pub fn poll_window(w: &mut Window, t: f64, tx: &mut Tx) -> bool {
    let mut changed = poll_split(w, t, tx);
    if w.device.is_none() && w.had_device && w.split.tree.is_empty() {
        return true;
    }
    changed |= poll_finishes(w, t);
    if !w.titled
        && let Some(d) = &w.device
    {
        tx.set_title(windows::popout_title(&d.info.name, &d.info.label()));
        w.titled = true;
    }
    if let Some((button, due)) = w.held
        && t >= due
    {
        w.held = None;
        if let Some(live) = w.device.as_ref().and_then(|d| d.live.as_ref()) {
            crate::controls::press(live, &mut w.status, button, Direction::Up);
        }
    }
    if let Some(d) = &mut w.device
        && d.info.state == DeviceState::Booted
        && w.hub.borrow().stopped(&d.info.udid)
    {
        w.held = None;
        d.let_go();
        changed = true;
    }
    for action in std::mem::take(&mut w.actions) {
        changed = true;
        match action {
            // One pane of several goes back alone; the window's last closes it (#1459).
            Action::PopIn(_) if w.split.tree.is_split() => {
                let focus = w.split.tree.focus;
                w.send_pane(focus, Some(windows::MAIN.to_owned()), None, None);
            }
            Action::PopIn(_) => {
                w.give_back();
                tx.close_window();
                return true;
            }
            Action::Pane(pane) | Action::TogglePane(pane) => crate::sidebar::Host::pick(w, pane),
            // The sidebar's data, on this window's own device.
            Action::Debug(a) => {
                if let Some(udid) = w.udid().map(str::to_owned)
                    && let Some(msg) = w.debug.perform(&udid, a)
                {
                    w.status = Some(msg);
                }
            }
            Action::Record(op) => record_op(w, op),
            // Its streams are the main window's (#266): share a device from there.
            Action::Share(_) => w.status = Some("Share runs in the main window: put the device back there to share it".into()),
            // Its Vision Pro's head (#1536), on this window's own line.
            Action::ToggleLookAround => crate::vision_nav::toggle(w),
            Action::Head(step) => crate::vision_nav::step(w, step),
            Action::Recenter => crate::vision_nav::recenter(w),
            Action::CycleHeadSpeed => crate::vision_nav::cycle_speed(w),
            action => perform_action(w, action, t, tx),
        }
    }
    let (debug_changed, debug_status) = w.debug.drain();
    changed |= debug_changed;
    if let Some(note) = debug_status {
        w.status = Some(note.msg);
    }
    // The pane on screen loads; none does while the sidebar is closed or the window hidden.
    let loading = w.loading();
    if loading != w.debug.pane {
        match w.device.as_ref().filter(|d| !d.offline() && !d.stopped()).map(|d| d.info.udid.clone()) {
            Some(udid) => {
                w.debug.perform(&udid, crate::debug::DebugAction::Showing(loading));
            }
            None => w.debug.pane = loading,
        }
        changed = true;
    }
    // Its Camera pane captures only while it is on screen in a window on screen, with its device
    // running (every poll says so, so a stopped device or a hidden window releases the cameras).
    let running = w.device.as_ref().filter(|d| !d.offline() && !d.stopped()).map(|d| d.info.udid.clone());
    w.debug.camera_tick(running.as_deref(), !w.hidden);
    // Its Network pane, every few seconds while on screen in a window on screen.
    if !w.hidden
        && let Some(udid) = w.udid().map(str::to_owned)
        && let Some(secs) = w.debug.due(&udid, t)
    {
        tx.wake_after(std::time::Duration::from_secs_f64(secs.max(0.05)));
    }
    changed |= poll_hud(w, t, tx);
    changed |= poll_record(w, t, tx);
    // Its sidebar goes to the settings, by device, through the main window.
    if w.synced != Some(w.panel)
        && let Some(udid) = w.udid().map(str::to_owned)
    {
        w.synced = Some(w.panel);
        let mut hub = w.hub.borrow_mut();
        hub.panels.push((udid, w.panel));
        if let Some(wake) = &hub.main_waker {
            wake();
        }
    }
    for input in crate::coalesce_moves(std::mem::take(&mut w.inputs)) {
        // A Vision Pro's gaze, and its Look around drags, turn its head instead of touching.
        if !crate::vision_nav::input(w, &input) {
            perform_input(w, input, t, tx);
        }
    }
    if crate::vision_nav::flush(w) {
        tx.request_poll();
    }
    for posted in w.outbox.take_posted() {
        changed |= crate::work::show(posted, &mut w.status, &mut w.settled, w.device.as_ref().map(|d| d.info.udid.as_str()));
    }
    // The overflow menu's flag goes once nothing overflows (a wider window, a stopped device), so
    // it doesn't reopen on its own when the toolbar next overflows.
    if w.toolbar_menu && Bar::of(w, w.bar_room).more.is_empty() {
        w.toolbar_menu = false;
        changed = true;
    }
    let open = w.panel.open;
    // Several panes (#1459): no shape lock, room for them all; back to one, fitted to it again.
    let split = w.split_mode();
    if split != w.fitted_split {
        w.fitted_split = split;
        changed = true;
        if split {
            w.aspect = None;
            w.min_size = (min_w(), MIN_H);
            w.max_size = None;
            tx.set_window_aspect_ratio(None);
            tx.set_window_size_limits(Some(w.min_size), None);
            let placement = w.placement();
            let room = placement.as_ref().and_then(crate::room_on_display);
            let now = placement.as_ref().map_or(SPLIT_SIZE, rune::WindowPlacement::logical_content_size);
            let to = fit_in_room((now.0.max(SPLIT_SIZE.0), now.1.max(SPLIT_SIZE.1 * 0.8)), room);
            if !w.held(placement.as_ref()) && ((to.0 - now.0).abs() > 1.0 || (to.1 - now.1).abs() > 1.0) {
                w.resized_to = Some(to);
                w.asked_size = Some(to);
                tx.resize_window(to);
            }
        } else {
            w.sized_for = None;
        }
    }
    // A fit skipped while the system held the window runs once it lets the window go (#2025):
    // restored from maximized or full screen, or out of a Snap zone.
    let released = w.refit_held && !split && !w.held(w.placement().as_ref());
    if let Some(size) = w.device.as_ref().map(Popped::screen_size).filter(|_| !split)
        && (w.sized_for != Some(size) || (w.sized_for.is_some() && w.fitted_panel != open) || released)
    {
        // Resizes keep the device's shape (#850), which a turn or a fold changes, with a minimum
        // that agrees with it and a watch's cap (#849), applied before the resize below in the
        // same turn.
        w.aspect = aspect_for(size, open);
        w.min_size = min_size_for(w.aspect);
        w.max_size = max_size_for(size, open, w.device.as_ref().is_some_and(Popped::is_watch));
        tx.set_window_aspect_ratio(w.aspect);
        tx.set_window_size_limits(Some(w.min_size), w.max_size);
        let placement = w.placement();
        let room = placement.as_ref().and_then(crate::room_on_display);
        // Maximized, full screen or snapped (Windows' Snap, #2025): a refit would take the
        // window out of it, so it keeps the size the system gave it until it is let go.
        let first = w.sized_for.is_none();
        let kept = first && w.reopened_held;
        let held_now = w.held(placement.as_ref());
        if !held_now && !kept {
            w.reopened_held = false;
        }
        // The first fit of a window reopened maximized or snapped keeps it there too.
        w.refit_held = (!first && held_now) || kept;
        let to = if w.refit_held {
            None
        } else if w.sized_for.is_some() || !std::mem::take(&mut w.keep_size) {
            Some(fit_panel(size, open))
        } else {
            // Opened at its saved frame: kept, unless it is off the device's shape or its display.
            placement.as_ref().map(rune::WindowPlacement::logical_content_size).and_then(|now| {
                let to = on_shape(now, w.aspect);
                ((to.0 - now.0).abs() > 1.0 || (to.1 - now.1).abs() > 1.0 || !fits_room(to, room)).then_some(to)
            })
        };
        // Under the shape lock Rune scales an oversized request down whole (anomalyco/rune#3091).
        w.resized_to = to.map(|to| within(if w.aspect.is_some() { to } else { fit_in_room(to, room) }, w.min_size, w.max_size));
        if let Some(to) = w.resized_to {
            w.asked_size = Some(to);
            tx.resize_window(to);
        }
        w.sized_for = Some(size);
        w.fitted_panel = open;
        changed = true;
    }
    // A turn the size doesn't show redraws the screen turned (#800).
    if let Some(turn) = w.device.as_ref().map(Popped::rotation)
        && w.drawn_turn != turn
    {
        w.drawn_turn = turn;
        changed = true;
    }
    changed
}

/// Presses a button: on iOS now, releasing it on a later frame; on Android as one key tap.
fn press(w: &mut Window, button: Button, t: f64, tx: &mut Tx) {
    let Some(d) = &w.device else { return };
    if let Some(sc) = &d.screen {
        crate::controls::android_key(&mut w.status, button, |key| sc.key(key));
        return;
    }
    let Some(live) = &d.live else { return };
    if let Some((held, _)) = w.held.take() {
        crate::controls::press(live, &mut w.status, held, Direction::Up);
    }
    crate::controls::press(live, &mut w.status, button, Direction::Down);
    w.held = Some((button, t + 0.06));
    tx.wake_after(Duration::from_millis(60));
}

fn console(w: &Window, what: &'static str, job: impl FnOnce(&sim_android::Device) -> Result<(), String> + Send + 'static) {
    if let Some(sc) = w.device.as_ref().and_then(|d| d.screen.as_ref()) {
        sc.control(what, move |d| job(d).map(|()| None));
    }
}

fn perform_action(w: &mut Window, action: Action, t: f64, tx: &mut Tx) {
    if w.device.as_ref().is_none_or(|d| d.offline() || d.stopped()) {
        return;
    }
    match action {
        Action::Button(b) => press(w, b, t, tx),
        Action::Rotate => match w.device.as_mut().and_then(|d| d.live.as_mut()) {
            Some(live) => crate::controls::rotate(live, &mut w.status),
            // The status line gets the note when the guest stayed upright.
            None => {
                if let Some(d) = w.device.as_ref()
                    && let Some(sc) = d.screen.as_ref()
                {
                    let backend = d.backend.clone().unwrap_or_default();
                    sc.control(crate::controls::ROTATE, move |dev| dev.rotate(&backend).map(|r| r.note));
                }
            }
        },
        Action::ToggleAppearance => {
            if let Some(live) = w.device.as_mut().and_then(|d| d.live.as_mut()) {
                crate::controls::toggle_appearance(live, &mut w.status);
            }
        }
        Action::Rotary(ticks) => {
            if let Some(d) = &w.device {
                if let Some(live) = &d.live {
                    crate::controls::crown(live, &mut w.status, ticks);
                }
                d.screen.iter().for_each(|sc| sc.wheel(ticks));
            }
        }
        Action::Fold(posture) => match w.device.as_ref().and_then(|d| d.live.as_ref()).map(|l| l.udid.clone()) {
            Some(udid) => {
                let (outbox, seq) = (w.outbox.clone(), crate::work::next_seq());
                std::thread::spawn(move || {
                    let params = serde_json::json!({"device": udid, "posture": posture});
                    let result =
                        sim_api::call_method(&mut sim_api::Session::default(), "fold", &params).map(drop).map_err(|e| e.to_string());
                    outbox.post_control(crate::work::Done { what: crate::controls::FOLD, device: udid, seq, result });
                });
            }
            None => console(w, crate::controls::FOLD, move |d| crate::fold_to(d, posture)),
        },
        Action::Xr(command) => console(w, crate::controls::XR, move |d| d.xr(&command).map(drop)),
        Action::Screenshot => screenshot(w),
        _ => {}
    }
}

fn perform_input(w: &mut Window, input: Input, t: f64, tx: &mut Tx) {
    let Some(d) = &w.device else { return };
    if d.stopped() {
        return;
    }
    // A Vision Pro takes no touch: a press is a pinch, on the window's line after its gaze and
    // head steps; an Android XR headset's is a hand ray (#1536).
    if let Input::Down(x, y) | Input::Move(x, y) | Input::Up(x, y) = input {
        let phase = match input {
            Input::Down(..) => sim_core::gesture::Phase::Down,
            Input::Move(..) => sim_core::gesture::Phase::Move,
            _ => sim_core::gesture::Phase::Up,
        };
        if crate::vision_nav::press(w, Some(d.info.udid.as_str()), phase, x, y) {
            return;
        }
    }
    if d.offline() {
        w.sent.push(input);
        return;
    }
    match input {
        Input::Key(KeyAction::Home) => press(w, Button::Home, t, tx),
        Input::Key(KeyAction::Lock) => press(w, Button::Lock, t, tx),
        Input::Key(KeyAction::Screenshot) => screenshot(w),
        Input::Key(KeyAction::Strokes(strokes)) => {
            d.live.iter().for_each(|l| l.strokes(&strokes));
            if let Some(sc) = &d.screen {
                sc.strokes(strokes);
            }
        }
        Input::Down(x, y) | Input::Move(x, y) | Input::Up(x, y) => {
            let phase = match input {
                Input::Down(..) => sim_core::gesture::Phase::Down,
                Input::Move(..) => sim_core::gesture::Phase::Move,
                _ => sim_core::gesture::Phase::Up,
            };
            // Upright on screen, as the stored panel takes it (the Duo's inner screen).
            let (lx, ly) = d.live_touch((x, y));
            d.live.iter().for_each(|l| l.touch(lx, ly, phase));
            d.screen.iter().for_each(|sc| sc.touch(x, y, phase));
        }
        Input::Key(KeyAction::Ignore) | Input::Hover(..) | Input::Leave | Input::Edge(..) | Input::Companion(..) => {}
    }
}

/// Saves the device's current frame off the UI thread, as the main window's ⌘S does; the status
/// line says where.
fn screenshot(w: &mut Window) {
    let Some(d) = &w.device else { return };
    let path = work::screenshot_path(w.screenshot_dir.as_deref());
    if let Some(sc) = &d.screen {
        let outbox = w.outbox.clone();
        sc.console(move |dev| match dev.screenshot_png_to(&path) {
            Ok(_) => {
                outbox.post(format!("saved {}", path.display()));
                Ok(None)
            }
            Err(e) => Err(format!("screenshot failed: {e}")),
        });
        return;
    }
    match d.live.as_ref().map(|l| l.capture().map(|f| sim_core::overlay::upright(f, d.rotation()))) {
        Some(Ok(frame)) if frame.width > 0 && frame.height > 0 => work::save_png(frame, path, w.outbox.clone(), |_, _| {}),
        Some(Ok(_)) => w.status = Some("no frame to save".into()),
        Some(Err(e)) => w.status = Some(format!("screenshot failed: {e}")),
        None => {}
    }
}

/// The main window's scenes of a popped-out pane (the pop-out's own windows are [`SCENES`]).
pub static MAIN_SCENES: &[crate::Scene] = &[("popped", scene)];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};
    use std::sync::{Arc, Mutex};

    fn cmd_shift(c: char) -> KeyEvent {
        KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, shift: true, ..Mods::default() } }
    }

    /// The main window on the demo, polling as the app does.
    fn main_window(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        rt.frame(0.0);
        rt
    }

    /// The demo with an iPhone and a Pixel both running.
    fn two_running(s: &mut State) {
        crate::demo(s);
        for d in &mut s.devices {
            if d.udid == "pixel_9" || d.udid == "A1" {
                d.state = DeviceState::Booted;
            }
        }
    }

    /// Queues `action` and runs frames until what it queued in turn has run.
    fn act(rt: &mut Runtime<State>, action: Action) {
        rt.state.actions.push(action);
        settle(rt);
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// The pop-out `udid` went to, as a runtime of its own.
    fn take_window(rt: &mut Runtime<State>, udid: &str) -> Runtime<Window> {
        let i = rt.state.popouts.unopened.iter().position(|w| w.udid() == Some(udid)).expect("a pop-out window");
        let w = rt.state.popouts.unopened.remove(i);
        let size = fit(w.device.as_ref().unwrap().screen_size());
        let mut win = Runtime::new(w, view, size, Env::new(true, 2.0));
        win.poll = Some(poll_window);
        win.on_key = Some(window_key);
        win.update(|w, _| setup(w, Arc::new(|| {})));
        win.frame(0.0);
        win
    }

    /// Runs frames of `rt` until `done`, failing after 5 s.
    fn until<S>(rt: &mut Runtime<S>, what: &str, done: impl Fn(&Runtime<S>) -> bool) {
        let start = std::time::Instant::now();
        while !done(rt) {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(2));
            rt.frame(1.0 / 60.0);
        }
    }

    /// The main window live (not a headless scene) on a running Pixel whose screen is connected
    /// to a display socket that records what it's sent; its AVD lookups find nothing.
    #[cfg(unix)]
    fn live_pixel(name: &str) -> (Runtime<State>, std::path::PathBuf, Arc<Mutex<Vec<String>>>) {
        let (dir, lines) = crate::tests::recording_display(&format!("popout-{name}"));
        let mut main = main_window(crate::bodies::android_scene);
        main.update(|s, _| {
            s.offline = false;
            s.offline_screen = false;
            let mut backend = sim_android::Android::new(sim_android::Env { sdk_root: None, avd_home: dir.join("no-avds") });
            backend.running_dir = Some(dir.join("no-instances"));
            s.android_backend = Some(backend.clone());
            let console = work::Worker::start("test-console", android::lookup(backend, "pixel_9".into()), s.outbox.clone());
            let sc = android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect");
            sc.pixels.set(2, 1, vec![9; 8]);
            s.screen = Some(sc);
        });
        main.frame(1.0 / 60.0);
        assert!(main.find("device-screen").is_some(), "the live screen");
        (main, dir, lines)
    }

    fn set_state(rt: &mut Runtime<State>, udid: &str, state: DeviceState) {
        rt.state.devices.iter_mut().filter(|d| d.udid == udid).for_each(|d| d.state = state);
    }

    #[test]
    fn a_pop_out_fits_the_device_screen() {
        let (w, h) = fit((1206, 2622));
        assert!((h - CHROME_H - android::SCREEN_POINTS).abs() < 0.5, "the screen at the main window's height: {h}");
        assert!(w >= MIN_W);
        // A wide head unit is shown shorter rather than wider than a laptop's display.
        let (w, h) = fit((2400, 720));
        assert_eq!(w, MAX_W);
        assert!(h < android::SCREEN_POINTS + CHROME_H);
        // A tall, narrow screen still gets its toolbar.
        assert_eq!(fit((300, 1000)).0, MIN_W);
    }

    /// Pop out: the device's screen moves to a window of its own, the main window moves on to
    /// the next running device and marks the one that's out; popping back in brings it home as
    /// the selected device and frees the window.
    #[test]
    fn popping_out_and_back_in() {
        let mut main = main_window(two_running);
        assert!(main.find(crate::device_menu::CHEVRON_KEY).is_some(), "the title's menu has Open In");
        act(&mut main, Action::PopOut("A1".into()));
        assert!(main.state.popouts.is_open("A1"));
        assert_eq!(main.state.selected.as_deref(), Some("pixel_9"), "the main window shows the next running device");
        main.frame(1.0 / 60.0);
        assert!(main.find("device-popped:A1").is_some(), "the list marks the device that's out");
        let mut win = take_window(&mut main, "A1");
        assert!(win.find("popout-screen").is_some() && win.find("home-button").is_some() && win.find("popin-button").is_some());
        assert!(win.find("scene-3d").is_none(), "pop-outs are flat");
        // #591: its 3D toggle is there, dimmed, saying where the view is; a press does nothing.
        let cube = win.elements().into_iter().find(|e| e.key.as_deref() == Some("view3d-button")).expect("the 3D toggle");
        assert_eq!(cube.help.as_deref(), Some(FLAT));
        let (x, y) = win.find("view3d-button").unwrap();
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        assert!(win.state.actions.is_empty() && win.find("scene-3d").is_none());
        // #588: a pop-out has no panes, so no pane toggles.
        assert!(win.find("sidebar-toggle").is_none() && win.find("inspector-toggle").is_none());
        // #607: seamless like the main window: the toolbar is the window's top area, from y = 0,
        // on the window's own background with no border, and the screen sits below it.
        let at = |win: &rune::Runtime<Window>, k: &str| win.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).expect(k);
        let (root, bar, screen) = (at(&win, "popout-window"), at(&win, "popout-controls"), at(&win, "popout-screen"));
        assert_eq!((root.rect[1], bar.rect[1], bar.rect[3]), (0.0, 0.0, crate::panes::title_h()), "{:?}", bar.rect);
        assert!(bar.border_color.is_none() && bar.fill.a == 0.0, "no bar of its own");
        assert!(screen.rect[1] >= bar.rect[3], "the screen is below the toolbar: {:?}", screen.rect);
        // #627: its top area moves and zooms the window from its blank part, as the main window's do.
        crate::panes::assert_top_area_moves_window(&mut win, "popout-controls");
        // Selecting it in the list focuses its window rather than showing it twice.
        act(&mut main, Action::Select("A1".into()));
        assert_eq!(main.state.selected.as_deref(), Some("pixel_9"));
        let (x, y) = win.find("popin-button").unwrap();
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        assert!(win.state.device.is_none(), "handed back");
        assert!(win.find("popout-empty").is_some());
        main.frame(1.0 / 60.0);
        assert!(!main.state.popouts.is_open("A1"));
        assert_eq!(main.state.selected.as_deref(), Some("A1"), "back as the main window's device");
        assert!(main.find("device-popped:A1").is_none());
        assert!(main.find("device-screen").is_some());
    }

    /// #720: the pop-out's Network pane asks before the rebooting shape runs, as the main
    /// window's does: Cancel runs nothing, Run queues the shape on the window's own device.
    #[test]
    fn a_pop_outs_rebooting_shape_asks_first() {
        let cmd_alt = |c| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } };
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        win.poll = None;
        win.key(cmd_alt('n'));
        win.frame(1.0 / 60.0);
        let press = |win: &mut Runtime<Window>, key: &str| {
            let (x, y) = win.find(key).unwrap_or_else(|| panic!("{key}"));
            win.pointer_down(x, y);
            win.pointer_up(x, y);
            win.frame(1.0 / 60.0);
        };
        press(&mut win, "net-boot");
        assert!(win.find("tool-confirm-sheet").is_some() && win.state.actions.is_empty(), "asked, not run");
        assert!(win.state.confirm.as_ref().is_some_and(|t| t.consequence == crate::tools::REBOOTS));
        // #811: the pop-out's sheet says it reboots once, as the main window's does.
        let body = win.elements().into_iter().find(|e| e.key.as_deref() == Some("tool-confirm-body") && !e.exiting).and_then(|e| e.text);
        assert_eq!(body.as_deref(), Some(crate::tools::REBOOTED_SHAPE_QUESTION));
        press(&mut win, "tool-confirm-cancel");
        assert!(win.find("tool-confirm-sheet").is_none() && win.state.actions.is_empty(), "Cancel runs nothing");
        press(&mut win, "net-boot");
        press(&mut win, "tool-confirm-yes");
        assert!(
            matches!(&win.state.actions[..], [Action::Debug(crate::debug::DebugAction::Api { method: "network_shape", .. })]),
            "{:?}",
            win.state.actions
        );
        // A preset that doesn't reboot runs at once.
        win.state.actions.clear();
        press(&mut win, "net-lte");
        assert!(win.find("tool-confirm-sheet").is_none() && win.state.actions.len() == 1, "{:?}", win.state.actions);
    }

    /// #1541: a pop-out's confirmation covers the window, its sidebar included: drawn after the
    /// sidebar, over a scrim that dims it.
    #[test]
    fn a_pop_outs_sheet_covers_and_dims_its_sidebar() {
        let cmd_alt = |c| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } };
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        win.poll = None;
        win.key(cmd_alt('n'));
        win.frame(1.0 / 60.0);
        let (x, y) = win.find("net-boot").expect("the Network pane's rebooting preset");
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        for _ in 0..30 {
            win.frame(1.0 / 60.0);
        }
        let size = fit(win.state.device.as_ref().unwrap().screen_size());
        let over = crate::view::sheet_pixels::check(&win, "pop-out", "tool-confirm-sheet", &["popout-sidebar"], size, 2.0);
        assert!(over[0] > 0, "the sheet reaches over the sidebar, which it is drawn over");
    }

    /// #662: a pop-out has a sidebar of its own, closed until its user opens it. Its keys, toggle
    /// and tabs pick its own device's panes there and leave the main window's pane alone (and the
    /// other way round); the device list and Resources stay the main window's. Its sidebar is
    /// saved by device and comes back when the device pops out again.
    #[test]
    fn a_pop_out_has_its_own_sidebar() {
        use crate::sidebar::{PaneId, Popout};
        let cmd_alt = |c| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } };
        let mut main = main_window(two_running);
        main.update(|s, _| crate::sidebar::select(s, PaneId::Logs, crate::panes::Cause::Key));
        settle(&mut main);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        assert!(!win.state.panel.open && win.find("popout-sidebar").is_none(), "a new pop-out starts with the device alone");
        assert_eq!(crate::sidebar::selected(&main.state), PaneId::Logs, "popping out changes nothing in the main window");
        win.key(cmd_alt('n'));
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.panel, Popout { open: true, pane: PaneId::Network });
        assert!(win.find("popout-sidebar").is_some() && win.find("popout-screen").is_some(), "the device beside its sidebar");
        assert!(win.find("requests").is_some(), "the Network pane");
        assert_eq!(win.state.debug.pane, Some(PaneId::Network), "its own data loads");
        // A pane the main window keeps says so; Resources and the list are the main window's.
        win.key(cmd_alt('7'));
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.panel.pane, PaneId::Database);
        assert!(win.find("pane-no-device").is_some() && win.state.debug.pane.is_none(), "nothing loads for it here");
        win.key(cmd_alt('r'));
        win.frame(1.0 / 60.0);
        assert!(win.find("popout-status").is_some());
        let press = |win: &mut Runtime<Window>, key: &str| {
            let (x, y) = win.find(key).unwrap_or_else(|| panic!("{key}"));
            win.pointer_down(x, y);
            win.pointer_up(x, y);
            for _ in 0..60 {
                win.frame(1.0 / 60.0);
            }
        };
        press(&mut win, "sidebar-tab-storage");
        assert_eq!(win.state.panel.pane, PaneId::Storage);
        // The window widens to make room for the sidebar, and narrows again.
        let size = win.state.device.as_ref().map(Popped::screen_size).expect("a device");
        assert_eq!(fit_panel(size, true).0, fit(size).0 + PANEL_W);
        assert_eq!(fit_panel(size, false), fit(size));
        assert!(win.state.fitted_panel);
        settle(&mut main);
        assert_eq!(crate::sidebar::selected(&main.state), PaneId::Logs, "the main window's pane is its own");
        let saved = main.state.prefs.current.popout_panes.get("A1").copied().expect("saved by device");
        assert_eq!(saved, win.state.panel);
        // The main window's changes don't reach the pop-out.
        main.update(|s, _| crate::sidebar::select(s, PaneId::Tools, crate::panes::Cause::Key));
        settle(&mut main);
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.panel.pane, PaneId::Storage);
        // Its toggle and ⌘⌥I close it; nothing loads then.
        press(&mut win, "popout-sidebar-toggle");
        assert!(!win.state.panel.open && win.state.debug.pane.is_none() && win.find("popout-sidebar").is_none());
        win.key(cmd_alt('i'));
        win.frame(1.0 / 60.0);
        assert!(win.state.panel.open);
        // Back in and out again: the pop-out's sidebar as it was.
        press(&mut win, "popin-button");
        settle(&mut main);
        assert!(!main.state.popouts.is_open("A1"));
        let saved = main.state.prefs.current.popout_panes.get("A1").copied().expect("saved by device");
        act(&mut main, Action::PopOut("A1".into()));
        let again = take_window(&mut main, "A1");
        assert_eq!(again.state.panel, saved);
        assert!(again.find("popout-sidebar").is_some());
        // Another device's pop-out has its own.
        act(&mut main, Action::PopOut("pixel_9".into()));
        let pixel = take_window(&mut main, "pixel_9");
        assert!(!pixel.state.panel.open);
    }

    /// #850: a pop-out keeps its device's shape as the user resizes it: the fitted window's, which
    /// follows a turn (or a fold) of the device, and none while its sidebar shows.
    #[test]
    fn a_pop_out_keeps_its_device_s_shape() {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        let size = win.state.device.as_ref().map(Popped::screen_size).expect("a device");
        assert!(size.1 > size.0, "portrait: {size:?}");
        assert_eq!(win.state.aspect, Some(fit(size)), "the fitted shape");
        // The device turns: the window's shape turns with it.
        let turned = (size.1, size.0);
        win.state.device.as_mut().expect("a device").size = turned;
        win.frame(1.0 / 60.0);
        let aspect = win.state.aspect.expect("a shape");
        assert_eq!(aspect, fit(turned));
        assert!(aspect.0 > aspect.1, "landscape: {aspect:?}");
        // The sidebar's width doesn't scale, so the window takes any shape while it shows.
        win.update(|w, _| w.panel.open = true);
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.aspect, None);
        win.update(|w, _| w.panel.open = false);
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.aspect, Some(fit(turned)));
    }

    /// Frames of `win` until what a resize removed has faded out.
    fn settle_window(win: &mut Runtime<Window>) {
        for _ in 0..5 {
            win.frame(0.5);
        }
    }

    /// #2017: a pop-out's frame per host. macOS: the title just past the traffic lights and the
    /// toolbar to the window's right edge. Windows: the title past the app icon, the toolbar ending
    /// before the caption buttons' 138 pt, and the band's blank part moving the window.
    #[test]
    fn a_pop_out_band_keeps_clear_of_each_hosts_window_controls() {
        use crate::host_terms::Host;
        for h in [Host::Macos, Host::Windows] {
            let _h = crate::shortcut_label::as_host(h);
            let mut main = main_window(two_running);
            act(&mut main, Action::PopOut("A1".into()));
            let mut win = take_window(&mut main, "A1");
            win.set_titlebar_inset(crate::window_frame::leading_on(h));
            win.set_chrome_insets(crate::window_frame::insets_on(h));
            let size = (900.0, 800.0);
            win.set_viewport(size, 2.0);
            settle_window(&mut win);
            let all = win.elements();
            let title = all.iter().find(|e| e.key.as_deref() == Some("popout-title")).expect("the title").rect;
            let lead = crate::window_frame::band_leading_on(h) + crate::panes::TOGGLE_INSET;
            assert!((title[0] - lead).abs() < 0.5, "{h:?}: the title starts at {lead}: {title:?}");
            let end = size.0 - crate::window_frame::trailing_on(h) - crate::panes::TOGGLE_INSET;
            let buttons: Vec<_> = all.iter().filter(|e| e.role == "button" && e.rect[1] < crate::panes::title_h()).collect();
            assert!(!buttons.is_empty(), "{h:?}: the toolbar is in the band");
            for b in &buttons {
                assert!(b.rect[0] + b.rect[2] <= end + 0.5, "{h:?}: {:?} ends past {end}: {:?}", b.key, b.rect);
            }
            crate::panes::assert_top_area_moves_window(&mut win, "popout-controls");
        }
    }

    /// #2017: `windows-popout` draws Windows' band on any build, as a Mac's headless run reports
    /// its frame (the traffic lights' inset, no caption buttons): 48 pt tall as on a Windows
    /// build, the title at the edge, every band button before the caption buttons and taking its
    /// own presses, the stand-ins at the top-right off Windows, and the band's blank part moving
    /// the window.
    #[test]
    fn the_windows_popout_scene_draws_the_windows_band() {
        use crate::host_terms::Host;
        let mut w = Window::default();
        windows_scene(&mut w);
        let size = (900.0, 800.0);
        let mut win = Runtime::new(w, view, size, Env::new(true, 2.0));
        win.set_titlebar_inset(crate::panes::CHROME.titlebar_inset());
        settle_window(&mut win);
        let rect = |win: &Runtime<Window>, k: &str| {
            win.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).map(|e| e.rect).unwrap_or_else(|| panic!("{k}"))
        };
        let band = 48.0;
        let bar = rect(&win, "popout-controls");
        assert_eq!((bar[1], bar[3]), (0.0, band), "Windows' 48-pt band: {bar:?}");
        let title = rect(&win, "popout-title");
        // The app icon at the left, 16 in and centered, and the title 16 pt past it (#2017).
        assert_eq!(rect(&win, "app-icon-glyph"), [16.0, 16.0, 16.0, 16.0], "the app icon");
        assert!((title[0] - (32.0 + 16.0)).abs() < 0.5, "no traffic-light inset, the title past the icon: {title:?}");
        if crate::host_terms::HOST != Host::Windows {
            assert_eq!(rect(&win, "caption-stand-in"), [size.0 - 138.0, 0.0, 138.0, band]);
        }
        let _w = crate::shortcut_label::as_host(Host::Windows);
        crate::window_frame::assert_band_on(&mut win, Host::Windows, size.0, "popout-controls");
        let pressed = crate::window_frame::assert_band_controls_take_presses(&mut win, "popout-controls");
        assert!(pressed > 0, "the toolbar's buttons are in the band");
    }

    /// #2017: a pop-out losing focus on Windows dims its band's title (and its caption glyphs,
    /// the stand-ins off Windows) to `TextFillColorTertiary`, and gaining it back restores them;
    /// macOS's title keeps its ink, its frame showing the state.
    #[test]
    fn an_inactive_windows_popout_dims_its_band() {
        use crate::host_terms::Host;
        let mut w = Window::default();
        windows_scene(&mut w);
        let mut win = Runtime::new(w, view, (900.0, 800.0), Env::new(true, 2.0));
        settle_window(&mut win);
        let ink = |win: &Runtime<Window>, k: &str| {
            let all = win.elements();
            let path = all.iter().find(|e| e.key.as_deref() == Some(k)).map(|e| e.path.clone()).unwrap_or_else(|| panic!("{k}"));
            all.iter().find(|e| e.path.starts_with(&path) && e.text_color.is_some()).and_then(|e| e.text_color)
        };
        let t = tok::theme(true);
        assert_eq!(ink(&win, "popout-title"), Some(t.text));
        win.update(|w, tx| on_focus(w, false, tx));
        settle_window(&mut win);
        let dim = crate::host_look::neutrals::TEXT_TERTIARY.get(true);
        assert_eq!(ink(&win, "popout-title"), Some(dim), "the title dims");
        if crate::host_terms::HOST != Host::Windows {
            assert_eq!(ink(&win, "caption-stand-in-close"), Some(dim), "the caption glyphs dim");
        }
        win.update(|w, tx| on_focus(w, true, tx));
        settle_window(&mut win);
        assert_eq!(ink(&win, "popout-title"), Some(t.text), "and come back");
        // macOS's frame shows the state itself: the title keeps its ink.
        win.update(|w, tx| {
            w.frame = Some(Host::Macos);
            on_focus(w, false, tx);
        });
        settle_window(&mut win);
        assert_eq!(ink(&win, "popout-title"), Some(t.text));
    }

    /// #850: a portrait phone's pop-out drags narrower than its toolbar is wide, so the buttons
    /// that don't fit go to an overflow menu (…) at the end instead of past the window's edge;
    /// pop back in stays longest, the dimmed 3D toggle leaves first, and a pick
    /// from the menu does what its button does. At the fitted width the toolbar shows whole.
    #[test]
    fn a_narrow_pop_out_overflows_its_toolbar_into_a_menu() {
        use crate::host_terms::Host;
        for h in [Host::Macos, Host::Windows] {
            let _h = crate::shortcut_label::as_host(h);
            narrow_pop_out_on(h);
        }
    }

    /// [`a_narrow_pop_out_overflows_its_toolbar_into_a_menu`] with `h`'s window controls: the
    /// toolbar keeps clear of Windows' caption buttons at the narrowest too.
    fn narrow_pop_out_on(h: crate::host_terms::Host) {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        win.set_titlebar_inset(crate::window_frame::leading_on(h));
        win.set_chrome_insets(crate::window_frame::insets_on(h));
        let keys = |win: &Runtime<Window>| -> Vec<(String, [f32; 4])> {
            win.elements()
                .into_iter()
                .filter(|e| e.role == "button" && e.rect[1] < crate::panes::title_h())
                .filter_map(|e| e.key.map(|k| (k, e.rect)))
                .collect()
        };
        let fitted = fit(win.state.device.as_ref().map(Popped::screen_size).unwrap());
        win.set_viewport(fitted, 2.0);
        settle_window(&mut win);
        let whole = keys(&win);
        assert!(!whole.iter().any(|(k, _)| k == "popout-more"), "fits whole at its fitted width: {whole:?}");
        assert!(whole.iter().any(|(k, _)| k == "view3d-button") && whole.iter().any(|(k, _)| k == "home-button"));
        // The narrowest the shape lock lets it go.
        let min = min_size_for(win.state.aspect);
        assert!(min.0 < MIN_W, "{h:?}: a portrait phone drags narrower than the old floor: {min:?}");
        win.set_viewport(min, 2.0);
        settle_window(&mut win);
        let narrow = keys(&win);
        let names: Vec<&str> = narrow.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names.last(), Some(&"popout-more"), "the overflow menu ends it: {names:?}");
        assert!(names.contains(&"popin-button"), "pop back in stays longest: {names:?}");
        assert!(!names.contains(&"view3d-button"), "the dimmed 3D toggle leaves first: {names:?}");
        let end = min.0 - crate::window_frame::trailing_on(h);
        for (k, r) in &narrow {
            assert!(r[0] >= 0.0 && r[0] + r[2] <= end + 0.01, "{h:?}: {k} inside the window, clear of its controls ({end}): {r:?}");
        }
        // The menu holds the rest, the 3D toggle dimmed with its reason.
        let (x, y) = win.find("popout-more").unwrap();
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        assert!(win.state.toolbar_menu && win.find("popout-toolbar-menu").is_some());
        let cube = win.elements().into_iter().find(|e| e.key.as_deref() == Some("view3d-button-more")).expect("the 3D toggle in the menu");
        assert_eq!(cube.help.as_deref(), Some(FLAT));
        assert!(win.find("popout-sidebar-toggle-more").is_some(), "the sidebar toggle, at the narrowest");
        let item = win
            .elements()
            .into_iter()
            .filter(|e| e.role == "menuitem")
            .find_map(|e| e.key.filter(|k| k != "view3d-button-more"))
            .expect("a device button in the menu");
        let control = controls(&win.state.device.as_ref().unwrap().info)
            .into_iter()
            .find(|c| format!("{}-more", c.key) == item)
            .expect("one of the device's buttons");
        // Not performed, so what it queued shows.
        win.poll = None;
        let (x, y) = win.find(&item).unwrap();
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        assert_eq!(std::mem::take(&mut win.state.actions), vec![control.action], "{item} queues what its button does");
        win.poll = Some(poll_window);
        assert!(!win.state.toolbar_menu && win.find("popout-toolbar-menu").is_none(), "a pick closes it");
        // The sidebar toggle's pick opens the sidebar.
        let press = |win: &mut Runtime<Window>, key: &str| {
            let (x, y) = win.find(key).unwrap_or_else(|| panic!("{key}"));
            win.pointer_down(x, y);
            win.pointer_up(x, y);
            win.frame(1.0 / 60.0);
        };
        let open = win.state.panel.open;
        press(&mut win, "popout-more");
        press(&mut win, "popout-sidebar-toggle-more");
        assert_eq!(win.state.panel.open, !open);
        win.state.panel.open = open;
        // Wider again: whole, and the menu's flag doesn't linger.
        win.state.toolbar_menu = true;
        win.set_viewport(fitted, 2.0);
        settle_window(&mut win);
        assert!(!win.state.toolbar_menu && win.find("popout-more").is_none());
    }

    /// #850: the minimum agrees with the shape lock, so a portrait phone's pop-out drags down to
    /// [`MIN_H`] tall (under a [`MIN_W`] floor the lock held it at 848 points or taller).
    #[test]
    fn a_locked_pop_out_drags_below_the_old_minimum() {
        let phone = (1080, 2400);
        let shape = aspect_for(phone, false).expect("a shape");
        // The screen 760 points tall under this build's band: 848 points, 856 under Windows' taller one.
        assert_eq!(shape, (MIN_W, android::SCREEN_POINTS + CHROME_H), "a portrait phone's fit is floored at the toolbar's width");
        let min = min_size_for(Some(shape));
        assert_eq!(min.1, MIN_H);
        assert!((min.0 / min.1 - shape.0 / shape.1).abs() < 1e-4, "the minimum is on the lock's shape: {min:?}");
        // A drag to 400 points tall, below the old effective minimum of 848, stays on the shape
        // and above the minimum on both axes.
        let dragged = (400.0 * shape.0 / shape.1, 400.0);
        assert!(dragged.0 >= min.0 && dragged.1 >= min.1, "{dragged:?} is allowed by {min:?}");
        // No lock (the sidebar shows): the toolbar's width and the shortest height.
        assert_eq!(min_size_for(None), (MIN_W, MIN_H));
        // Windows: the caption buttons' 138 points, pop back in and the … menu keep the minimum
        // wider than the shape's at MIN_H, so it is taller there, still on the shape.
        let _h = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let min = min_size_for(Some(shape));
        assert_eq!(min.0, band_min_w(crate::host_terms::Host::Windows));
        assert!(min.0 > MIN_H * shape.0 / shape.1 && min.1 > MIN_H, "{min:?}");
        assert!((min.0 / min.1 - shape.0 / shape.1).abs() < 1e-4, "the minimum is on the lock's shape: {min:?}");
    }

    /// #2055: a portrait phone's lock on macOS (420 by 848) has a minimum width above the title
    /// band's floor, so the floor never resizes a macOS pop-out: a 1-point change to the band's
    /// constants would otherwise start to.
    // The lock's shape carries the build's `TITLE_H` (48 on Windows builds), so the macOS numbers
    // only hold where the band is macOS' 40 pt.
    #[cfg(not(windows))]
    #[test]
    fn the_macos_band_floor_never_applies_to_a_phones_lock() {
        let shape = aspect_for((1080, 2400), false).expect("a shape");
        let _h = crate::shortcut_label::as_host(crate::host_terms::Host::Macos);
        let floor = band_min_w(crate::host_terms::Host::Macos);
        let min = min_size_for(Some(shape));
        assert_eq!(min.1, MIN_H, "the minimum is MIN_H tall on the lock's shape, not floored: {min:?}");
        assert!(min.0 > floor, "the minimum width {} is above macOS' band floor {floor}", min.0);
    }

    /// #850, #1361: a locked pop-out asks Rune for its fit whole (Rune scales it down at the lock's
    /// ratio, anomalyco/rune#3091), and a window Rune scaled is still at the size asked, not
    /// snapped. An unlocked one is held to the usable area an axis at a time.
    #[test]
    fn a_pop_out_fits_a_short_usable_area_on_its_shape() {
        let phone = (1080, 2400);
        let (shape, fitted) = (aspect_for(phone, false), fit(phone));
        // Rune's answer on a 1440 by 900 display with a bottom Dock: about 800 points usable.
        let k = 800.0 / fitted.1;
        let scaled = (fitted.0 * k, fitted.1 * k);
        assert!(at_asked(scaled, fitted, shape), "scaled down on its shape: ours");
        assert!(at_asked(fitted, fitted, shape) && at_asked(fitted, fitted, None));
        assert!(!at_asked((scaled.0 + 40.0, scaled.1), fitted, shape), "off its shape: a zone's");
        assert!(!at_asked(scaled, fitted, None), "unlocked, only the size asked");
        assert!(!at_asked((fitted.0 * 1.1, fitted.1 * 1.1), fitted, shape), "larger than asked");
        // Whether a saved frame is off its display.
        assert!(fits_room(fitted, None) && fits_room(fitted, Some((3000.0, 2000.0))));
        assert!(!fits_room(fitted, Some((1440.0, 800.0))));
        // Unlocked (the sidebar shows): each axis on its own, never below the minimum.
        assert_eq!(fit_in_room((1300.0, 1000.0), Some((1200.0, 800.0))), (1200.0, 800.0));
        assert_eq!(fit_in_room((1300.0, 1000.0), Some((1200.0, 100.0))).1, MIN_H);
        assert_eq!(fit_in_room((1300.0, 1000.0), None), (1300.0, 1000.0));
    }

    /// #849: a watch's pop-out is capped at its fit, on its shape, so it can't grow past a few
    /// hundred pixels stretched over a large window; its floor is the shape lock's. Other devices
    /// have no cap.
    #[test]
    fn a_watch_s_pop_out_is_capped_at_its_fit() {
        for size in [(454, 454), (416, 496)] {
            let shape = aspect_for(size, false).expect("a shape");
            let max = max_size_for(size, false, true).expect("a watch's cap");
            assert_eq!(max, fit(size));
            assert!((max.0 / max.1 - shape.0 / shape.1).abs() < 1e-4, "the cap is on the lock's shape: {max:?}");
            let min = min_size_for(Some(shape));
            assert!(min.0 < max.0 && min.1 < max.1, "{min:?} below {max:?}");
            assert!(min.1 - CHROME_H >= 200.0, "the smallest still shows a watch-sized screen: {min:?}");
            // With the sidebar showing, only the height.
            assert_eq!(max_size_for(size, true, true), Some((MAX_W, max.1)));
            // A frame saved larger reopens at the cap; one smaller is kept.
            assert_eq!(within((2000.0, 2000.0), min, Some(max)), max);
            assert_eq!(within((400.0, 430.0), min, Some(max)), (400.0, 430.0));
        }
        assert_eq!(max_size_for((1080, 2400), false, false), None, "a phone has no cap");
        assert_eq!(within((5000.0, 100.0), (MIN_W, MIN_H), None), (5000.0, MIN_H));
    }

    /// #849, in the window: a Wear OS watch's pop-out asks Rune for its cap with its floor, keeps
    /// them through a refit, and drops the cap's width while its sidebar shows.
    #[test]
    fn a_watch_s_pop_out_asks_for_its_limits() {
        let mut main = main_window(crate::bodies::watch_scene);
        act(&mut main, Action::PopOut("wear_round".into()));
        let mut win = take_window(&mut main, "wear_round");
        win.frame(1.0 / 60.0);
        let size = win.state.device.as_ref().map(Popped::screen_size).expect("a device");
        assert!(win.state.device.as_ref().is_some_and(Popped::is_watch));
        let shape = win.state.aspect.expect("a shape");
        assert_eq!(win.state.min_size, min_size_for(Some(shape)));
        assert_eq!(win.state.max_size, Some(fit(size)));
        if let Some(to) = win.state.resized_to {
            assert!(to.0 <= fit(size).0 + 0.01 && to.1 <= fit(size).1 + 0.01, "inside the cap: {to:?}");
        }
        // The window at its floor still lays out: the screen and the overflow menu.
        win.set_viewport(win.state.min_size, 2.0);
        settle_window(&mut win);
        assert!(win.find("popout-more").is_some(), "the toolbar folds into its menu at the floor");
        win.update(|w, _| w.panel.open = true);
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.max_size, Some((MAX_W, fit(size).1)));
        // A phone's pop-out has none.
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut phone = take_window(&mut main, "A1");
        phone.frame(1.0 / 60.0);
        assert_eq!(phone.state.max_size, None);
    }

    /// #850, #1361, in the window: its first fit goes to Rune whole on its shape (Rune holds it to
    /// the usable area), the minimum it asks of Rune agrees with its lock, and a turn updates both.
    #[test]
    fn a_pop_out_s_fit_and_minimum_follow_its_display_and_shape() {
        let mut main = main_window(two_running);
        // 1440 by 800 usable points at 2x, below a menu bar.
        crate::panes::set_test_placement_in(Some((400.0, 700.0)), (2880, 1800), Some(((0, 50), (2880, 1600))));
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        win.frame(1.0 / 60.0);
        let size = win.state.device.as_ref().map(Popped::screen_size).expect("a device");
        let shape = win.state.aspect.expect("a shape");
        assert_eq!(win.state.min_size, min_size_for(Some(shape)));
        let to = win.state.resized_to.expect("fitted");
        assert_eq!(to, within(fit(size), win.state.min_size, win.state.max_size), "asked whole, not scaled here");
        assert!((to.0 / to.1 - shape.0 / shape.1).abs() < 1e-4, "on its shape: {to:?}");
        // The device turns: a new shape, a new minimum.
        win.state.device.as_mut().expect("a device").size = (size.1, size.0);
        win.frame(1.0 / 60.0);
        let turned = win.state.aspect.expect("a shape");
        assert!(turned.0 > turned.1);
        assert_eq!(win.state.min_size, min_size_for(Some(turned)));
        // The sidebar shows: no lock, the toolbar's width again.
        win.update(|w, _| w.panel.open = true);
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.min_size, (MIN_W, MIN_H));
        crate::panes::set_test_placement(None, (2880, 1800));
    }

    /// #2025: a pop-out snapped by Windows' Snap (here the left half of the work area) keeps
    /// Snap's size when its device turns or its sidebar shows, rather than refitting out of the
    /// zone; on macOS, which has no Snap, the same frame is refitted as ever.
    #[test]
    fn a_snapped_pop_out_keeps_snap_s_size_on_windows() {
        use crate::host_terms::Host;
        for (host, kept) in [(Host::Windows, true), (Host::Macos, false)] {
            let _h = crate::shortcut_label::as_host(host);
            let mut main = main_window(two_running);
            // 720 by 800 points at 2x: the left half of a 1440 by 800 point work area.
            crate::panes::set_test_placement_in(Some((720.0, 800.0)), (2880, 1800), Some(((0, 0), (2880, 1600))));
            act(&mut main, Action::PopOut("A1".into()));
            let mut win = take_window(&mut main, "A1");
            win.frame(1.0 / 60.0);
            assert!(win.state.resized_to.is_some(), "{host:?}: its first fit");
            let size = win.state.device.as_ref().map(Popped::screen_size).expect("a device");
            win.state.device.as_mut().expect("a device").size = (size.1, size.0);
            win.frame(1.0 / 60.0);
            assert_eq!(win.state.resized_to.is_none(), kept, "{host:?}: after a turn {:?}", win.state.resized_to);
            assert!(win.state.aspect.is_some_and(|a| a.0 > a.1), "{host:?}: the lock still follows the turn");
            win.update(|w, _| w.panel.open = true);
            win.frame(1.0 / 60.0);
            assert_eq!(win.state.resized_to.is_none(), kept, "{host:?}: after the sidebar shows");
            crate::panes::set_test_placement(None, (2880, 1800));
        }
    }

    /// #2025: a fitted pop-out whose frame happens to fill a zone of its work area (here the left
    /// half) is where its fit put it, not snapped: a turn refits it on Windows too.
    #[test]
    fn a_fitted_pop_out_that_fills_a_zone_is_not_taken_for_snapped() {
        let _h = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let mut main = main_window(two_running);
        crate::panes::set_test_placement(None, (4000, 4000));
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        win.frame(1.0 / 60.0);
        let to = win.state.resized_to.expect("its first fit");
        // At its fit, the left half of a work area twice as wide.
        let px = ((to.0 * 2.0).round() as u32, (to.1 * 2.0).round() as u32);
        crate::panes::set_test_placement_in(Some(to), (4000, 4000), Some(((0, 0), (px.0 * 2, px.1))));
        let size = win.state.device.as_ref().map(Popped::screen_size).expect("a device");
        win.state.device.as_mut().expect("a device").size = (size.1, size.0);
        win.frame(1.0 / 60.0);
        assert!(win.state.resized_to.is_some(), "refitted after a turn, not held");
        crate::panes::set_test_placement(None, (2880, 1800));
    }

    /// #2025: a pop-out reopened at its saved frame, which fills a zone of its work area, is where
    /// this app put it, not snapped: a turn refits it on Windows.
    #[test]
    fn a_pop_out_reopened_at_its_frame_is_not_taken_for_snapped() {
        let _h = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let mut main = main_window(two_running);
        let saved = fit(popped("A1").screen_size());
        let frame = WindowFrame::at(0, 0, saved.0, saved.1);
        main.state.popouts.hub.borrow_mut().give_back(Returned { device: popped("A1"), frame: Some(frame) });
        main.frame(1.0 / 60.0);
        act(&mut main, Action::PopOut("A1".into()));
        assert!(main.state.popouts.unopened[0].keep_size, "opened at its saved frame");
        // At that frame, the left half of its work area (within Snap's borders).
        let px = ((saved.0 * 2.0).round() as u32, (saved.1 * 2.0).round() as u32);
        crate::panes::set_test_placement_in(Some(saved), (4000, 4000), Some(((0, 0), (px.0 * 2 + 6, px.1 + 6))));
        let mut win = take_window(&mut main, "A1");
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.resized_to, None, "its first fit keeps its saved size");
        let size = win.state.device.as_ref().map(Popped::screen_size).expect("a device");
        win.state.device.as_mut().expect("a device").size = (size.1, size.0);
        win.frame(1.0 / 60.0);
        assert!(win.state.resized_to.is_some(), "refitted after a turn, not held");
        crate::panes::set_test_placement(None, (2880, 1800));
    }

    /// #2025: a fit skipped while Snap held the window runs once Snap lets it go: turned while
    /// snapped, the window refits when it is dragged out of the zone.
    #[test]
    fn a_pop_out_let_go_by_snap_refits_for_a_turn_it_missed() {
        let _h = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let mut main = main_window(two_running);
        crate::panes::set_test_placement(None, (2880, 1800));
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        win.frame(1.0 / 60.0);
        let fitted = win.state.resized_to.expect("its first fit");
        // Snapped to the left half of a 1440 by 800 point work area, then turned.
        crate::panes::set_test_placement_in(Some((720.0, 800.0)), (2880, 1800), Some(((0, 0), (2880, 1600))));
        let size = win.state.device.as_ref().map(Popped::screen_size).expect("a device");
        win.state.device.as_mut().expect("a device").size = (size.1, size.0);
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.resized_to, None, "held while snapped");
        win.frame(1.0 / 60.0);
        assert_eq!(win.state.resized_to, None, "still held");
        // Out of the zone, back at its frame from before: the turn's fit runs.
        crate::panes::set_test_placement_in(Some(fitted), (2880, 1800), Some(((0, 0), (2880, 1600))));
        win.frame(1.0 / 60.0);
        let to = win.state.resized_to.expect("refitted once let go");
        assert!(to.0 > to.1, "to the turned device's shape: {to:?}");
        crate::panes::set_test_placement(None, (2880, 1800));
    }

    /// #2025: a pop-out snapped on Windows keeps Snap's size as it splits into two panes; on macOS
    /// it grows to room for them as ever.
    #[test]
    fn a_snapped_pop_out_keeps_snap_s_size_as_it_splits_on_windows() {
        use crate::host_terms::Host;
        for (host, kept) in [(Host::Windows, true), (Host::Macos, false)] {
            let _h = crate::shortcut_label::as_host(host);
            let mut main = main_window(three_running);
            crate::panes::set_test_placement(None, (2880, 1800));
            act(&mut main, Action::PopOut("A1".into()));
            let mut win = take_key(&mut main, "popout-1");
            both(&mut main, &mut win);
            crate::panes::set_test_placement_in(Some((720.0, 800.0)), (2880, 1800), Some(((0, 0), (2880, 1600))));
            win.state.resized_to = None;
            main.update(|s, _| move_from_main(s, Source::Device("D4".into()), Some("popout-1".into()), None, None));
            both(&mut main, &mut win);
            assert!(win.state.split_mode(), "{host:?}: two panes");
            assert_eq!(win.state.resized_to.is_none(), kept, "{host:?}: {:?}", win.state.resized_to);
            crate::panes::set_test_placement(None, (2880, 1800));
        }
    }

    /// #2025: a device dropped by a screen's corner opens its window wholly on the display, not
    /// past its edges with its title bar under the pointer.
    #[test]
    fn a_device_dropped_by_a_screen_s_corner_opens_inside_the_work_area() {
        let mut main = main_window(two_running);
        set_test_displays(Some(vec![display((0, 0), (2880, 1800), true)]));
        main.update(|s, _| move_from_main(s, Source::Device("A1".into()), None, None, Some((2870, 1790))));
        set_test_displays(None);
        let w = main.state.popouts.unopened.iter().find(|w| w.udid() == Some("A1")).expect("a new window");
        let (x, y) = w.placed.expect("placed under the drop");
        let size = w.asked_size.expect("its size");
        assert!(x >= 0 && y >= 0, "({x}, {y})");
        assert!(x + (size.0 * 2.0) as i32 <= 2880 && y + (size.1 * 2.0) as i32 <= 1800, "({x}, {y}) at {size:?}: wholly on the display");
    }

    /// #1053: a pop-out has its own record button and ring dot over its stage, for its own device,
    /// and its "Keep the last 60 s" goes to the settings through the main window.
    #[test]
    fn a_pop_out_has_its_own_record_button_and_keeps_the_ring_setting_by_device() {
        let cmd_shift_r = KeyEvent { key: Key::Command('r'), mods: Mods { cmd: true, shift: true, ..Mods::default() } };
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        for _ in 0..30 {
            win.frame(1.0 / 60.0);
        }
        assert!(win.find(crate::record::BUTTON_KEY).is_some(), "the button is in the pop-out");
        assert!(win.find(crate::record::RING_KEY).is_none(), "no ring dot while the device keeps none");
        win.state.actions.clear();
        win.key(cmd_shift_r);
        win.frame(1.0 / 60.0);
        assert!(win.state.rec.starting() || win.state.rec.status().take.is_none(), "⌘⇧R asked this window's recorder");
        // The setting goes by device to the main window's settings.
        win.state.actions.push(Action::Record(crate::record::Op::KeepRing));
        win.frame(1.0 / 60.0);
        assert!(win.find(crate::record::RING_KEY).is_some(), "asked for: the dot waits for the ring");
        settle(&mut main);
        assert!(crate::record::keeping(&main.state, "A1"), "saved by device");
        assert!(!crate::record::keeping(&main.state, "B2"));
        // Out again: on, as it was.
        let (x, y) = win.find("popin-button").expect("pop back in");
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        settle(&mut main);
        act(&mut main, Action::PopOut("A1".into()));
        let again = take_window(&mut main, "A1");
        assert!(again.state.keep_ring);
    }

    /// #1053: with the selected device out in a window of its own, a press or key in the main
    /// window leaves it alone (the main stage shows another device), and the setting changed from
    /// the main window reaches the pop-out's ring dot.
    #[test]
    fn the_main_window_leaves_a_popped_out_device_to_its_window_and_the_pop_out_follows_the_setting() {
        let mut main = main_window(two_running);
        main.state.selected = Some("A1".into());
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        main.state.selected = Some("A1".into());
        let said = main.state.status.clone();
        crate::record::apply_main(&mut main.state, crate::record::Op::KeepRing);
        assert!(!crate::record::keeping(&main.state, "A1"), "not the popped-out device's setting");
        assert_eq!(main.state.status, said, "nothing said about a device the stage doesn't show");
        // Changed from the main window's side: the pop-out reads it live.
        crate::record::set_keep(&mut main.state, "A1", true);
        settle(&mut main);
        for _ in 0..4 {
            win.frame(1.0 / 60.0);
        }
        assert!(win.state.keep_ring, "turned on in the settings");
        assert!(win.find(crate::record::RING_KEY).is_some(), "the dot waits for the ring");
        crate::record::set_keep(&mut main.state, "A1", false);
        settle(&mut main);
        for _ in 0..4 {
            win.frame(1.0 / 60.0);
        }
        assert!(!win.state.keep_ring, "turned off in the settings");
    }

    /// #850: a pop-out reopened at a saved frame off its device's shape is reshaped to it at the
    /// same height; one already on its shape is kept.
    #[test]
    fn a_saved_frame_off_its_shape_reopens_on_it() {
        let shape = Some((MIN_W, 848.0));
        assert_eq!(on_shape((600.0, 848.0), shape), (MIN_W, 848.0));
        assert_eq!(on_shape((MIN_W, 848.0), shape), (MIN_W, 848.0));
        assert_eq!(on_shape((600.0, 500.0), None), (600.0, 500.0));
    }

    /// #1468: a pop-out's Logs pane has its own wrap and rules, remembered by device through the
    /// main window; the main window's are its own.
    #[test]
    fn a_pop_outs_logs_pane_keeps_its_own_wrap_and_rules() {
        let mut main = main_window(two_running);
        main.update(|s, _| {
            s.prefs.current.popout_logs.insert("A1".into(), crate::logs::LogPrefs { wrap: true, ..Default::default() });
        });
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        assert!(win.state.debug.log_view.prefs.wrap, "opens as it was left");
        assert!(!main.state.debug.log_view.prefs.wrap, "the main window's is its own");
        win.update(|w, _| {
            w.debug.log_view.prefs.wrap = false;
            w.debug.log_view.find = rune::TextEdit::new("boom");
            w.debug.log_view.add_rule();
        });
        for _ in 0..8 {
            win.frame(1.0 / 60.0);
        }
        settle(&mut main);
        let saved = main.state.prefs.current.popout_logs.get("A1").expect("saved by device");
        assert!(!saved.wrap && saved.rules.len() == 1 && saved.rules[0].pattern == "boom", "{saved:?}");
    }

    /// #667: a pop-out has its own framerate HUD, toggled with ⌘⌥F, over its stage's corner,
    /// inert, and remembered by device through the main window; the main window's is its own.
    #[test]
    fn a_pop_out_has_its_own_framerate_hud() {
        let cmd_alt_f = KeyEvent { key: Key::Command('f'), mods: Mods { cmd: true, alt: true, ..Mods::default() } };
        let scene = |s: &mut State| {
            two_running(s);
            s.hud_scene = Some(crate::hud::scene_rollup(58.0, 1));
        };
        let mut main = main_window(scene);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        assert!(win.find(crate::hud::KEY).is_none(), "off in a new pop-out");
        win.key(cmd_alt_f);
        for _ in 0..80 {
            win.frame(1.0 / 60.0);
        }
        assert!(win.state.frame_rate);
        let hud = win.elements().into_iter().find(|e| e.key.as_deref() == Some(crate::hud::KEY)).expect("the HUD");
        let area = win.elements().into_iter().find(|e| e.key.as_deref() == Some("popout-area")).expect("the stage");
        assert!(hud.inert);
        assert!(
            (hud.rect[0] - area.rect[0] - crate::hud::INSET).abs() < 0.5 && (hud.rect[1] - area.rect[1] - crate::hud::INSET).abs() < 0.5
        );
        let rate = win.elements().into_iter().find(|e| e.key.as_deref() == Some("fps-hud-rate")).and_then(|e| e.text);
        assert_eq!(rate.as_deref(), Some("58 fps"), "the same readout as the main window's");
        settle(&mut main);
        assert_eq!(main.state.prefs.current.popout_frame_rate.get("A1"), Some(&true), "saved by device");
        assert!(!main.state.prefs.current.frame_rate, "the main window's is its own");
        // Back in and out again: on, as it was.
        let (x, y) = win.find("popin-button").expect("pop back in");
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        settle(&mut main);
        act(&mut main, Action::PopOut("A1".into()));
        let again = take_window(&mut main, "A1");
        assert!(again.state.frame_rate);
    }

    /// A pop-out's own View menu (macOS's menu bar), checked on every host (#1557): Pop Back In
    /// on ⌘⇧O, Frame Rate on ⌘⌥F and checked while its HUD is on, each doing what its button and
    /// key do; every shortcut parses, so none panics as the menu is installed.
    #[test]
    fn a_pop_outs_view_menu_pops_back_in_and_toggles_its_framerate() {
        let rows = |on| menu(on).into_iter().map(|e| (e.id, e.title, e.menu, e.shortcut, e.checked)).collect::<Vec<_>>();
        let row = |id, title: &str, key: &str, checked| (id, title.to_owned(), Some("View"), key.to_owned(), checked);
        assert_eq!(
            rows(false),
            [row("popout-pop-in", "Pop Back In", "mod+shift+o", false), row("popout-frame-rate", "Frame Rate", "mod+alt+f", false)]
        );
        assert!(rows(true)[1].4, "Frame Rate is checked while the HUD is on");
        menu(true).iter().for_each(|e| drop(e.item()));
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        let pick = |win: &mut Runtime<Window>, id: &str| {
            let entry = menu(win.state.frame_rate).into_iter().find(|e| e.id == id).expect("the item");
            win.update(move |w, tx| (entry.action)(w, tx));
        };
        pick(&mut win, "popout-frame-rate");
        assert!(win.state.frame_rate, "Frame Rate turns its HUD on");
        pick(&mut win, "popout-frame-rate");
        assert!(!win.state.frame_rate, "and off");
        pick(&mut win, "popout-pop-in");
        assert!(matches!(win.state.actions.as_slice(), [Action::PopIn(u)] if u == "A1"), "{:?}", win.state.actions);
    }

    /// #560: popping a device out and back in leaves the main window's panes as they were (the
    /// list in resource mode), the panel stays on screen while the main window
    /// shows no device, and the panes' shortcuts in the pop-out change nothing in the main window.
    #[test]
    fn popping_out_and_back_leaves_each_windows_panes_alone() {
        let mut main = main_window(crate::demo);
        main.update(|s, _| crate::resources::toggle(s, crate::panes::Cause::Key));
        settle(&mut main);
        let shown = |rt: &Runtime<State>| (rt.find("device-list").is_some(), rt.find("resources-host").is_some());
        assert_eq!(shown(&main), (true, true));
        let logged = main.state.panes.changes.clone();
        act(&mut main, Action::PopOut("A1".into()));
        assert!(main.state.popouts.is_open("A1"));
        assert_eq!(shown(&main), (true, true), "popping out changes no pane");
        let mut win = take_window(&mut main, "A1");
        for c in ['s', 'i', 'r'] {
            win.key(KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } });
        }
        win.frame(1.0 / 60.0);
        settle(&mut main);
        assert_eq!(shown(&main), (true, true), "the pop-out's ⌘⌥ keys aren't the main window's");
        assert!(win.find("popout-status").is_some(), "the pop-out says where the panes are");
        // The platform panel too: with resource mode off, the panel stays while A1 is out,
        // empty when the main window shows no screen.
        main.update(|s, _| {
            crate::resources::toggle(s, crate::panes::Cause::Key);
            s.offline_screen = false;
        });
        settle(&mut main);
        assert!(main.find("pane-no-device").is_some(), "the sidebar stays, saying why, while no screen shows");
        main.update(|s, _| s.offline_screen = true);
        let (x, y) = win.find("popin-button").unwrap();
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        settle(&mut main);
        assert!(!main.state.popouts.is_open("A1"));
        assert_eq!(shown(&main), (true, false), "docked: the panes as they were");
        assert!(main.find("pane-host").is_some());
        assert_eq!(main.state.panes.changes.len(), logged.len() + 1, "only resource mode's key: {:?}", main.state.panes.changes);
    }

    /// Closing a pop-out returns its device; it doesn't shut it down.
    #[test]
    fn closing_a_pop_out_returns_its_device() {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        assert!(win.find("back-button").is_some(), "the Android toolbar");
        win.update(on_close);
        main.frame(1.0 / 60.0);
        assert!(!main.state.popouts.is_open("pixel_9"));
        assert_eq!(main.state.selected.as_deref(), Some("pixel_9"));
        let info = main.state.devices.iter().find(|d| d.udid == "pixel_9").unwrap();
        assert_eq!(info.state, DeviceState::Booted, "still running");
        assert!(main.state.actions.iter().all(|a| *a != Action::Shutdown));
    }

    /// #2015: Ctrl+W closes a pop-out on Windows and returns its device, as its close button does.
    #[test]
    fn on_windows_ctrl_w_closes_a_pop_out() {
        let _windows = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        win.key(KeyEvent { key: Key::Command('w'), mods: Mods { cmd: true, ..Mods::default() } });
        win.frame(1.0 / 60.0);
        assert!(win.state.device.is_none(), "it gave the device back");
        main.frame(1.0 / 60.0);
        assert!(!main.state.popouts.is_open("pixel_9"), "the device is back");
        assert_eq!(main.state.selected.as_deref(), Some("pixel_9"));
    }

    /// #2262: F1 and F11 in a pop-out are the window's on Windows (the documentation, full screen),
    /// not the device's; macOS and Linux have no such keys, so the window leaves them.
    #[test]
    fn on_windows_f1_and_f11_in_a_pop_out_are_the_windows() {
        use crate::host_terms::Host;
        for (host, taken) in [(Host::Windows, true), (Host::Macos, false), (Host::Linux, false)] {
            let _h = crate::shortcut_label::as_host(host);
            let mut main = main_window(two_running);
            act(&mut main, Action::PopOut("pixel_9".into()));
            let mut win = take_window(&mut main, "pixel_9");
            for n in [1, 11] {
                let k = KeyEvent { key: Key::Function(n), mods: Mods::default() };
                assert_eq!(window_key(&mut win.state, &k, &mut Tx::default()), taken, "{host:?}: F{n} taken by the window");
                assert!(!device_key(&mut win.state, &k, &mut Tx::default()), "{host:?}: F{n} sends nothing to the device");
                assert!(win.state.inputs.is_empty(), "{host:?}: F{n} reached the device");
            }
            // A key the window doesn't bind still reaches the device on every host.
            let a = KeyEvent::from(Key::Text("a".into()));
            assert!(device_key(&mut win.state, &a, &mut Tx::default()), "{host:?}: a letter reaches the device");
        }
    }

    /// Two devices out at once, each in its own window; ⌘⇧O pops the main window's out, and in
    /// a pop-out pops it back.
    #[test]
    fn several_pop_outs_at_once() {
        let mut main = main_window(two_running);
        main.key(cmd_shift('o'));
        main.frame(1.0 / 60.0);
        main.frame(1.0 / 60.0);
        assert!(main.state.popouts.is_open("A1"), "⌘⇧O popped the selected device out");
        assert_eq!(main.state.selected.as_deref(), Some("pixel_9"));
        main.key(cmd_shift('o'));
        main.frame(1.0 / 60.0);
        main.frame(1.0 / 60.0);
        assert_eq!(main.state.popouts.hub.borrow().open_udids(), ["A1", "pixel_9"]);
        assert_eq!(main.state.popouts.unopened.len(), 2);
        main.frame(1.0 / 60.0);
        assert!(main.find("popped-placeholder").is_some(), "nothing left to show: the stage says where it went");
        // Popping out again is focusing the window that's there.
        act(&mut main, Action::PopOut("A1".into()));
        assert_eq!(main.state.popouts.unopened.len(), 2);
        let mut pixel = take_window(&mut main, "pixel_9");
        pixel.key(cmd_shift('o'));
        pixel.frame(1.0 / 60.0);
        main.frame(1.0 / 60.0);
        assert_eq!(main.state.popouts.hub.borrow().open_udids(), ["A1"]);
        assert_eq!(main.state.selected.as_deref(), Some("pixel_9"));
        // From the main window: the placeholder's or the menu's Pop Back In.
        act(&mut main, Action::PopIn("A1".into()));
        assert!(main.state.popouts.hub.borrow().open_udids().is_empty());
        assert_eq!(main.state.selected.as_deref(), Some("A1"));
    }

    /// A device that isn't selected pops out once the main window has it; one that isn't running
    /// can't.
    #[test]
    fn the_list_menu_pops_out_any_running_device() {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("pixel_9".into()));
        assert!(main.state.popouts.is_open("pixel_9"));
        assert_eq!(main.state.selected.as_deref(), Some("A1"), "the device the main window showed stays");
        act(&mut main, Action::PopOut("B2".into()));
        assert!(!main.state.popouts.is_open("B2"));
        assert_eq!(main.state.status.as_deref(), Some("Boot iPhone 17 Pro Max to pop it out"));
        // The menu itself (#608): a row's right-click opens the device's actions menu, whose
        // Open In › New Window pops it out, and Main Window brings it back.
        let (x, y) = main.find("device-row:A1").unwrap();
        main.secondary_down(x, y);
        main.secondary_up(x, y);
        settle(&mut main);
        assert!(main.find("device-menu").is_some(), "the row's menu");
        let (x, y) = main.find("device-menu-open-in").unwrap();
        main.pointer_down(x, y);
        main.pointer_up(x, y);
        settle(&mut main);
        let (x, y) = main.find("device-menu-own-window").expect("Open In's New Window");
        main.pointer_down(x, y);
        main.pointer_up(x, y);
        settle(&mut main);
        settle(&mut main);
        assert!(main.state.popouts.is_open("A1"));
        assert!(main.find("device-menu").is_none(), "a pick closes the menu");
        main.update(|s, _| crate::device_menu::toggle(s, "A1", crate::device_menu::Place::Row));
        settle(&mut main);
        let (x, y) = main.find("device-menu-open-in").unwrap();
        main.pointer_down(x, y);
        main.pointer_up(x, y);
        settle(&mut main);
        assert!(main.find("device-menu-own-window-checked").is_some(), "it's in its own window");
        let (x, y) = main.find("device-menu-main-window").unwrap();
        main.pointer_down(x, y);
        main.pointer_up(x, y);
        settle(&mut main);
        settle(&mut main);
        assert!(!main.state.popouts.is_open("A1"), "back in the main window");
    }

    /// Each window's touches and keys go to its own device, in its own screen's pixels; the main
    /// window's go to the device it shows now.
    #[test]
    fn input_goes_to_the_device_of_the_window_it_lands_in() {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        // The Pixel's screen, as the Android scene has it.
        main.state.offline_size = (360, 800);
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut iphone = take_window(&mut main, "A1");
        let mut pixel = take_window(&mut main, "pixel_9");
        let ([x, y, w, h], _) = iphone.presented("popout-screen").expect("the iPhone's screen");
        iphone.pointer_down(x + w / 2.0, y + h / 2.0);
        iphone.pointer_up(x + w / 2.0, y + h / 2.0);
        iphone.key(KeyEvent::from(Key::Text("a".into())));
        iphone.frame(1.0 / 60.0);
        assert_eq!(iphone.state.sent.len(), 3, "{:?}", iphone.state.sent);
        match iphone.state.sent[0] {
            Input::Down(dx, dy) => assert!((dx - 201.0).abs() < 2.0 && (dy - 437.0).abs() < 2.0, "the iPhone's pixels: {dx},{dy}"),
            ref other => panic!("a touch first: {other:?}"),
        }
        assert!(pixel.state.sent.is_empty(), "nothing reached the other window's device");
        let ([x, y, w, h], _) = pixel.presented("popout-screen").expect("the Pixel's screen");
        pixel.pointer_down(x + w / 4.0, y + h / 4.0);
        pixel.pointer_up(x + w / 4.0, y + h / 4.0);
        pixel.frame(1.0 / 60.0);
        match pixel.state.sent[0] {
            Input::Down(dx, dy) => assert!((dx - 90.0).abs() < 2.0 && (dy - 200.0).abs() < 2.0, "the Pixel's pixels: {dx},{dy}"),
            ref other => panic!("a touch first: {other:?}"),
        }
        assert_eq!(iphone.state.sent.len(), 3, "and nothing from it reached the iPhone");
        assert!(main.state.inputs.is_empty());
    }

    /// The window's frame is kept by device as it pops back in, and the next pop-out of that
    /// device opens there, keeping its size on the first fit.
    #[test]
    fn a_pop_out_reopens_where_it_was() {
        let mut main = main_window(two_running);
        let frame = WindowFrame::at(1500, 60, 500.0, 980.0);
        main.state.popouts.hub.borrow_mut().give_back(Returned { device: popped("A1"), frame: Some(frame) });
        main.frame(1.0 / 60.0);
        assert_eq!(main.state.prefs.current.popouts.get("A1"), Some(&frame), "kept in the settings");
        act(&mut main, Action::PopOut("A1".into()));
        let w = &main.state.popouts.unopened[0];
        assert!(w.keep_size, "opened at its saved size, which its first fit keeps");
        assert_eq!(w.placed, Some((1500, 60)), "at its saved place (the tests have no displays to check it on)");
        // A device without a saved frame is fitted to its screen.
        act(&mut main, Action::PopOut("pixel_9".into()));
        assert!(!main.state.popouts.unopened[1].keep_size);
        assert_eq!(main.state.popouts.unopened[1].placed, None, "where the system puts it");
    }

    fn display(position: (i32, i32), size: (u32, u32), primary: bool) -> rune::Display {
        rune::Display { id: None, key: None, name: None, position, size, scale: 2.0, primary }
    }

    /// A frame saved on a display that's gone (an unplugged monitor) opens on one that's there,
    /// whole where it fits; one on a connected display opens where it was.
    #[test]
    fn a_saved_frame_off_every_display_opens_on_one() {
        let laptop = display((0, 0), (3024, 1964), true);
        let monitor = display((3024, 0), (3840, 2160), false);
        let frame = |x, y| WindowFrame::at(x, y, 500.0, 980.0);
        // On the laptop, and on the monitor while it's plugged in.
        assert_eq!(placed(frame(100, 60), std::slice::from_ref(&laptop)).0, (100, 60));
        assert_eq!(placed(frame(4000, 60), &[laptop.clone(), monitor.clone()]).0, (4000, 60));
        // The monitor unplugged: right of the laptop, left of it, below it.
        for (x, y) in [(4000, 60), (-800, 60), (100, 5000)] {
            let ((px, py), size) = placed(frame(x, y), std::slice::from_ref(&laptop));
            assert_eq!(size, (500.0, 980.0), "it fits: its saved size");
            assert!((0..=3024 - 1000).contains(&px) && (0..=1964 - 1960).contains(&py), "({x}, {y}) opens at ({px}, {py})");
        }
        // The laptop's lid shut, a monitor left of where the window was: on the monitor.
        let ((px, _), _) = placed(frame(100, 60), &[display((-3840, 0), (3840, 2160), true)]);
        assert!((-3840..=-1000).contains(&px), "{px}");
        // No displays to check against (a headless run): where it was.
        assert_eq!(placed(frame(-800, 60), &[]).0, (-800, 60));
        // Taller than the only display at its scale: no taller than it, whole on it.
        let tall = WindowFrame::at(4000, 60, 500.0, 1200.0);
        assert_eq!(placed(tall, std::slice::from_ref(&laptop)), ((3024 - 1000, 0), (500.0, 982.0)));
    }

    /// A frame saved on a display records it: its monitor is found again when the monitors were
    /// rearranged, a maximized window reopens maximized, and a snapped one fills the same zone.
    #[test]
    fn a_saved_display_and_state_come_back() {
        use sim_core::window_place::{Rect, State, Zone};
        let laptop = display((0, 0), (3024, 1964), true);
        let monitor = display((3024, 0), (3840, 2160), false);
        let mut frame = WindowFrame::at(4000, 60, 500.0, 980.0);
        frame.scale = Some(2.0);
        frame.display = Some(Rect { x: 3024, y: 0, width: 3840, height: 2160 });
        // Both displays there, the monitor's frame stays on it.
        assert_eq!(windows::reopen(frame, &[laptop.clone(), monitor.clone()]).position, (4000, 60));
        // The monitor moved to the laptop's left: the frame goes with it.
        let moved = display((-3840, 0), (3840, 2160), false);
        let r = windows::reopen(frame, &[laptop.clone(), moved]);
        assert_eq!(r.position, (-3840 + 976, 60), "the same offset from its monitor's corner");
        // The monitor unplugged: on the laptop, whole.
        let r = windows::reopen(frame, std::slice::from_ref(&laptop));
        assert!(r.position.0 >= 0 && r.position.0 + 1000 <= 3024, "{:?}", r.position);
        // Snapped to the right half of the monitor's work area, it fills the laptop's right half.
        frame.state = State::Snapped { zone: Zone { x: 0.5, y: 0.0, width: 0.5, height: 1.0 } };
        let r = windows::reopen(frame, std::slice::from_ref(&laptop));
        assert_eq!(r.state, frame.state);
        assert_eq!(r.position.0, 1512);
    }

    /// #288: a pop-out reopened maximized or snapped keeps that through its first fit, which would
    /// resize it to the device's shape and so take it out.
    #[test]
    fn a_pop_out_reopened_maximized_or_snapped_keeps_it_through_its_first_fit() {
        use sim_core::window_place::{State, Zone};
        let _h = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        for state in [State::Maximized, State::Snapped { zone: Zone { x: 0.0, y: 0.0, width: 0.5, height: 1.0 } }] {
            let mut main = main_window(two_running);
            crate::panes::set_test_placement(None, (2880, 1800));
            let mut frame = WindowFrame::at(0, 0, 500.0, 980.0);
            frame.state = state;
            main.state.popouts.hub.borrow_mut().give_back(Returned { device: popped("A1"), frame: Some(frame) });
            main.frame(1.0 / 60.0);
            act(&mut main, Action::PopOut("A1".into()));
            // `take_window` runs its first fit.
            let win = take_window(&mut main, "A1");
            assert_eq!(win.state.resized_to, None, "{state:?}: its first fit leaves it where it is");
            assert!(win.state.refit_held, "{state:?}: refit once the system lets it go");
        }
    }

    /// A pop-out saved maximized opens maximized.
    #[test]
    fn a_maximized_pop_out_reopens_maximized() {
        let mut main = main_window(two_running);
        let mut frame = WindowFrame::at(1500, 60, 500.0, 980.0);
        frame.state = sim_core::window_place::State::Maximized;
        main.state.popouts.hub.borrow_mut().give_back(Returned { device: popped("A1"), frame: Some(frame) });
        main.frame(1.0 / 60.0);
        act(&mut main, Action::PopOut("A1".into()));
        assert!(main.state.popouts.unopened[0].maximized);
        act(&mut main, Action::PopOut("pixel_9".into()));
        assert!(!main.state.popouts.unopened[1].maximized);
    }

    /// An iOS pop-out whose device stopped elsewhere (the CLI, a script) says so and lets go of
    /// it, and pops back in as a device that isn't running rather than with its last frame.
    #[test]
    fn a_pop_out_notices_its_device_stopped() {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        assert!(win.find("home-button").is_some() && win.find("popout-stopped").is_none());
        set_state(&mut main, "A1", DeviceState::Shutdown);
        main.frame(1.0 / 60.0);
        win.frame(1.0 / 60.0);
        assert!(win.find("popout-stopped").is_some(), "the pop-out says the device stopped");
        assert!(win.find("home-button").is_none() && win.find("popout-screen").is_none(), "no toolbar, no frozen screen");
        assert!(win.find("popin-button").is_some(), "it can still go back");
        win.state.inputs.push(Input::Down(1.0, 1.0));
        win.frame(1.0 / 60.0);
        assert!(win.state.sent.is_empty(), "nothing is sent to a stopped device");
        let (x, y) = win.find("popin-button").unwrap();
        win.pointer_down(x, y);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        main.frame(1.0 / 60.0);
        assert_eq!(main.state.selected.as_deref(), Some("A1"), "back in the main window, which shows it isn't running");
        assert!(main.find("boot-button").is_some());
    }

    /// An Android pop-out on a live screen: touches reach its device, hiding it pauses the
    /// stream, popping it back in shows the same screen in the main window (no reconnect) and
    /// streams again; nothing it does reaches the main window's input.
    #[test]
    #[cfg(unix)]
    fn an_android_pop_out_moves_its_live_screen_and_back() {
        let (mut main, dir, lines) = live_pixel("roundtrip");
        let signature = main.state.screen.as_ref().map(|sc| sc.pixels.signature());
        act(&mut main, Action::PopOut("pixel_9".into()));
        assert!(main.state.screen.is_none(), "the screen moved out");
        let mut win = take_window(&mut main, "pixel_9");
        assert_eq!(win.state.device.as_ref().and_then(|d| d.screen.as_ref()).map(|sc| sc.pixels.signature()), signature);
        let ([x, y, w, h], _) = win.presented("popout-screen").expect("the Pixel's screen");
        win.pointer_down(x + w / 2.0, y + h / 2.0);
        win.pointer_up(x + w / 2.0, y + h / 2.0);
        win.frame(1.0 / 60.0);
        let touched = |_: &Runtime<Window>| lines.lock().expect("lines").iter().any(|l| l.starts_with("touch"));
        until(&mut win, "the tap reached the Pixel's socket", touched);
        assert!(main.state.inputs.is_empty(), "and not the main window");
        let last_hello = || lines.lock().expect("lines").iter().rev().find(|l| l.starts_with("hello")).cloned();
        win.update(|w, tx| on_visibility(w, false, tx));
        until(&mut win, "a hidden pop-out pauses the stream", |_| last_hello().as_deref() == Some("hello 0"));
        win.update(on_close);
        main.frame(1.0 / 60.0);
        assert_eq!(main.state.screen.as_ref().map(|sc| sc.pixels.signature()), signature, "the same screen, back");
        until(&mut main, "the visible main window streams it again", |_| last_hello().as_deref() == Some("hello 1080"));
        assert!(main.find("device-screen").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The device of every `logs` call [`logcat_call`] answered.
    #[cfg(unix)]
    static LOG_CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// A stand-in for the API's `logs`: one line naming the device it was asked for.
    #[cfg(unix)]
    fn logcat_call(_: &mut sim_api::Session, method: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        if method != "logs" {
            return Ok(serde_json::json!([]));
        }
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        let line = format!("11-29 10:00:00.000 1 1 I ActivityManager: {device} started");
        LOG_CALLS.lock().map_err(|e| e.to_string())?.push(device);
        Ok(serde_json::json!([line]))
    }

    #[cfg(unix)]
    fn log_reads() -> usize {
        LOG_CALLS.lock().expect("calls").len()
    }

    /// #656: an Android pop-out's Logs pane shows its own device's guest log, read on the window's
    /// own API lane (the main window reads nothing for it), keeps reading while it shows and
    /// stops asking once another pane is selected.
    #[test]
    #[cfg(unix)]
    fn an_android_pop_outs_logs_pane_reads_its_own_device() {
        let cmd_alt = |c| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } };
        let (mut main, dir, _lines) = live_pixel("popout-log");
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        win.update(|w, _| w.debug.start_with(Arc::new(|| {}), logcat_call));
        win.key(cmd_alt('l'));
        until(&mut win, "its own log shows", |w| w.find("pane-log-0").is_some());
        assert!(win.find("pane-no-device").is_none(), "no more telling it to pop back in");
        assert_eq!(win.state.debug.log_view.logs, ["11-29 10:00:00.000 1 1 I ActivityManager: pixel_9 started"]);
        assert!(LOG_CALLS.lock().expect("calls").iter().all(|d| d == "pixel_9"));
        assert!(main.state.debug.log_view.logs.is_empty(), "the main window reads nothing for a device that's out");

        // It reads again as time passes while the pane shows.
        let reads = log_reads();
        win.frame(2.5);
        until(&mut win, "another read", |_| log_reads() > reads);

        // Another pane: nothing is asked for, however long the window runs.
        win.key(cmd_alt('4'));
        win.frame(1.0 / 60.0);
        assert!(win.find("pane-log-0").is_none() && win.state.debug.pane == Some(crate::sidebar::PaneId::Storage));
        std::thread::sleep(Duration::from_millis(50));
        let reads = log_reads();
        for _ in 0..6 {
            win.frame(2.5);
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(log_reads(), reads, "no read for a log nobody shows");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A stand-in resources API where every shutdown works.
    #[cfg(unix)]
    fn shutdown_call(_: &mut sim_api::Session, _: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({}))
    }

    /// One where every shutdown is refused.
    #[cfg(unix)]
    fn refusing_call(_: &mut sim_api::Session, _: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
        Err("device busy".into())
    }

    #[cfg(unix)]
    fn with_api(rt: &mut Runtime<State>, call: crate::resources::Call) {
        rt.update(|s, _| {
            s.resources = crate::resources::Resources::with_call(call);
            s.resources.connect(Arc::new(|| {}));
        });
    }

    /// Resource mode's Shut down on a device that's out: once the API says it shut down, its
    /// window lets go of the connection, so popping it back in brings no frozen frame to the main
    /// window.
    #[test]
    #[cfg(unix)]
    fn shutting_down_a_popped_device_drops_its_connection() {
        let (mut main, dir, _lines) = live_pixel("shutdown");
        with_api(&mut main, shutdown_call);
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        crate::resources::shut_down(&mut main.state, "pixel_9", "android", "Pixel 9");
        assert!(!main.state.popouts.hub.borrow().stopped("pixel_9"), "not before the API has answered");
        until(&mut main, "the shutdown answered", |m| m.state.popouts.hub.borrow().stopped("pixel_9"));
        win.frame(1.0 / 60.0);
        assert!(win.state.device.as_ref().is_some_and(|d| d.screen.is_none() && d.live.is_none()), "the connection is gone");
        assert!(win.find("popout-stopped").is_some());
        win.update(on_close);
        main.frame(1.0 / 60.0);
        assert_eq!(main.state.selected.as_deref(), Some("pixel_9"));
        assert!(main.state.screen.is_none() && main.find("device-screen").is_none(), "no frozen frame came back");
        assert!(main.state.scan.connect_pending, "the next scan connects it if it's running again");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Shut down the API refuses leaves the device running: its pop-out keeps its connection
    /// and the error shows.
    #[test]
    #[cfg(unix)]
    fn a_failed_shutdown_keeps_the_pop_out_connected() {
        let (mut main, dir, _lines) = live_pixel("shutdown-fails");
        with_api(&mut main, refusing_call);
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        crate::resources::shut_down(&mut main.state, "pixel_9", "android", "Pixel 9");
        until(&mut main, "the failure shows", |m| m.state.status.as_deref().is_some_and(|l| l.contains("device busy")));
        win.frame(1.0 / 60.0);
        assert!(!main.state.popouts.hub.borrow().stopped("pixel_9"), "the device still runs");
        assert!(win.state.device.as_ref().is_some_and(|d| d.screen.is_some()), "the connection is kept");
        assert!(win.find("popout-stopped").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An iOS pop-out whose device stops lets go of its framebuffer (what its [`Live`] presented),
    /// so neither the pop-out nor the main window it returns to shows the last frame. (A real
    /// [`Live`] needs the simulator service; its drop is what `let_go` does with `live`.)
    #[test]
    fn a_stopped_ios_pop_out_lets_go_of_its_frame() {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        let frame = rune::native_surface::ByteFrame {
            width: 2,
            height: 2,
            format: rune::native_surface::Format::Bgra,
            color: Default::default(),
            planes: [vec![7; 16], Vec::new()],
        };
        win.state.device.as_ref().unwrap().native.push_bytes(frame, 1).expect("a frame");
        assert!(win.state.device.as_ref().unwrap().native.latest().is_some());
        set_state(&mut main, "A1", DeviceState::Shutdown);
        main.frame(1.0 / 60.0);
        win.frame(1.0 / 60.0);
        let d = win.state.device.as_ref().unwrap();
        assert!(d.live.is_none() && d.native.latest().is_none(), "the pop-out let go of the connection and its frame");
        win.update(on_close);
        main.frame(1.0 / 60.0);
        assert_eq!(main.state.selected.as_deref(), Some("A1"));
        assert!(main.state.native.latest().is_none() && main.state.live.is_none(), "nothing frozen came back");
    }

    /// An Android pop-out's console work reports in the pop-out, not the main window.
    #[test]
    #[cfg(unix)]
    fn a_pop_out_shows_its_own_console_results() {
        let (mut main, dir, _lines) = live_pixel("console");
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        let before = main.state.status.clone();
        win.update(|w, _| w.actions.push(Action::Rotate));
        until(&mut win, "the rotate's result in the pop-out", |w| w.state.status.is_some());
        main.frame(1.0 / 60.0);
        assert_eq!(main.state.status, before, "the main window says nothing new");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Once popped back in, the screen's console work reports in the main window again, and the
    /// pop-out it left (closed) isn't told.
    #[test]
    #[cfg(unix)]
    fn console_results_return_to_the_main_window_after_pop_back_in() {
        let (mut main, dir, _lines) = live_pixel("console-back");
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        win.update(on_close);
        main.frame(1.0 / 60.0);
        assert!(main.state.screen.is_some() && main.state.status.is_none(), "back, with a clean status");
        main.update(|s, _| s.actions.push(Action::Rotate));
        until(&mut main, "the rotate's result in the main window", |m| m.state.status.is_some());
        assert!(win.state.status.is_none(), "and not in the pop-out it left");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #4634: a pop-out settles the outcomes of its own device's controls: its failure shows
    /// under the control's name, the control's later success clears it, and an outcome of
    /// another device, or of an older ask, leaves the line alone.
    #[test]
    #[cfg(unix)]
    fn a_pop_out_clears_a_controls_failure_when_it_later_works() {
        use crate::work::{Done, next_seq};
        let (mut main, dir, _lines) = live_pixel("settle");
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        let (older, newer, newest) = (next_seq(), next_seq(), next_seq());
        let mut post = |what, device: &str, seq, result: Result<(), &str>| {
            let done = Done { what, device: device.into(), seq, result: result.map_err(str::to_owned) };
            win.update(|w, _| w.outbox.post_control(done));
            win.frame(1.0 / 60.0);
            win.state.status.clone()
        };
        assert_eq!(post("rotate", "pixel_9", newer, Err("no reply")).as_deref(), Some("rotate failed: no reply"));
        assert_eq!(post("fold", "pixel_9", newest, Ok(())).as_deref(), Some("rotate failed: no reply"), "another control's success");
        assert_eq!(post("rotate", "other", newest, Ok(())).as_deref(), Some("rotate failed: no reply"), "another device's success");
        assert_eq!(post("rotate", "pixel_9", older, Ok(())).as_deref(), Some("rotate failed: no reply"), "an older ask's success");
        assert_eq!(post("rotate", "pixel_9", newest, Ok(())), None, "its own newer success");
        assert_eq!(post("rotate", "pixel_9", newer, Err("stale")), None, "an older ask's failure after it");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A pending pop-out that times out keeps the reason the connect failed.
    #[test]
    fn a_pending_pop_out_keeps_the_connect_error() {
        let mut main = main_window(two_running);
        main.state.offline_screen = false;
        act(&mut main, Action::PopOut("A1".into()));
        main.state.status = Some("couldn't connect: boom".into());
        main.frame(PENDING_FOR + 1.0);
        main.frame(1.0 / 60.0);
        let status = main.state.status.clone().unwrap_or_default();
        assert!(status.contains("couldn't connect: boom"), "the real error stays: {status}");
        assert!(status.contains("didn't connect in time"), "and the timeout joins it: {status}");
    }

    /// A pop-out asked for on a device that never connects gives up rather than popping out
    /// unasked when a later scan connects it.
    #[test]
    fn a_pending_pop_out_gives_up() {
        let mut main = main_window(two_running);
        main.state.offline_screen = false;
        act(&mut main, Action::PopOut("pixel_9".into()));
        assert_eq!(main.state.selected.as_deref(), Some("pixel_9"));
        assert!(!main.state.popouts.is_open("pixel_9"), "not connected yet");
        // Connected in time, it pops out.
        main.state.offline_screen = true;
        settle(&mut main);
        assert!(main.state.popouts.is_open("pixel_9"));
        act(&mut main, Action::PopIn("pixel_9".into()));
        // Not connected for long: given up, and the status says so.
        main.state.offline_screen = false;
        act(&mut main, Action::PopOut("A1".into()));
        main.frame(PENDING_FOR + 1.0);
        main.frame(1.0 / 60.0);
        assert!(main.state.status.as_deref().is_some_and(|s| s.contains("pop it out again")), "{:?}", main.state.status);
        main.state.offline_screen = true;
        settle(&mut main);
        assert!(!main.state.popouts.is_open("A1"), "no pop-out long after it was asked for");
    }

    fn popped(udid: &str) -> Popped {
        let mut s = crate::init();
        two_running(&mut s);
        Popped {
            info: s.devices.iter().find(|d| d.udid == udid).unwrap().clone(),
            live: None,
            screen: None,
            native: NativeSurface::new(),
            pixels: s.pixels.clone(),
            size: (402, 874),
            turn: Rotation::Deg0,
            shape: Shape::Rounded,
            backend: None,
            scene_frames: None,
            android: None,
        }
    }

    /// A pop-out's live turn itself (#903), as the main window's: the turn [`Popped::live_turn`]
    /// gives ([`crate::live_turn_of`]), the size shown ([`live_size_on`]) and where a touch lands
    /// ([`live_touch_on`]) follow the turn the capture thread recorded by the API's rule (#912),
    /// for an iPhone, an iPad and a Duo's inner screen; a device reading CarPlay's display shows
    /// upright.
    #[test]
    fn a_pop_outs_live_turn_follows_the_devices_orientation() {
        use crate::device::Shared;
        use sim_core::hid::Orientation::{LandscapeLeft, LandscapeRight, Portrait};
        let mut s = crate::init();
        crate::demo(&mut s);
        let read = |s: &crate::State, udid: &str, raw, o, carplay| {
            Shared::read_as(s.devices.iter().find(|d| d.udid == udid).expect("a demo device"), raw, o, carplay)
        };
        let phone = (1206, 2622);
        let (w, h) = phone;
        let iphone = read(&s, "A1", phone, LandscapeRight, false);
        assert_eq!((crate::live_turn_of(Some(&iphone)), live_size_on(Some(&iphone))), (Rotation::Deg90, Some((h, w))), "an iPhone");
        // The upright screen's top-left is the panel's bottom-left, a quarter turned.
        assert_eq!(live_touch_on(Some(&iphone), (0.0, 0.0)), (0.0, (h - 1) as f32));
        assert_eq!(crate::live_turn_of(Some(&read(&s, "A1", phone, Portrait, false))), Rotation::Deg0);
        assert_eq!(crate::live_turn_of(None), Rotation::Deg0, "no live device");
        let car = (800, 480);
        assert_eq!(crate::live_turn_of(Some(&read(&s, "A1", car, LandscapeRight, true))), Rotation::Deg0, "CarPlay");
        let pad = (1668, 2420);
        let ipad = read(&s, "D4", pad, LandscapeLeft, false);
        assert_eq!((crate::live_turn_of(Some(&ipad)), live_size_on(Some(&ipad))), (Rotation::Deg270, Some((2420, 1668))), "an iPad");
        crate::bodies::duo_scene(&mut s);
        let inner = sim_core::duo::INNER_PX;
        assert_eq!(crate::live_turn_of(Some(&read(&s, "H8", inner, LandscapeRight, false))), Rotation::Deg180, "the Duo");
        assert_eq!(crate::live_turn_of(Some(&read(&s, "H8", inner, Portrait, false))), crate::DUO_INNER_TURN);
    }

    /// A popped-out iPhone Duo shows its inner screen upright, as the main window does (#880): the
    /// stored frame turns a quarter for display and the box is landscape. A live device's turn is
    /// the main window's (`crate::live_turn_of`, the API's turn the capture thread read, #912).
    #[test]
    fn a_duo_pop_out_turns_its_inner_screen_for_display_and_touches() {
        let (inner, outer) = (sim_core::duo::INNER_PX, sim_core::duo::OUTER_PX);
        let (w, h) = inner;
        // Before a device connects, a live touch goes as it is.
        assert_eq!(popped("A1").live_touch((10.0, 20.0)), (10.0, 20.0));
        assert_eq!((live_size_on(None), crate::live_turn_of(None)), (None, Rotation::Deg0));
        // A live Duo's inner screen, as the capture thread records it (the API's turn, #912): the
        // stored frame turns a quarter, the box is landscape, and an upright touch lands on the
        // stored panel; the upright screen's bottom-left corner is the stored frame's bottom-right.
        let live = crate::device::Shared::default();
        live.follow_screen(Some(crate::DUO_INNER_TURN), Some(inner), false);
        assert_eq!(crate::live_turn_of(Some(&live)), crate::DUO_INNER_TURN);
        assert_eq!(live_size_on(Some(&live)), Some((h, w)), "an upright landscape box");
        assert_eq!(live_touch_on(Some(&live), (0.0, (w - 1) as f32)), ((w - 1) as f32, (h - 1) as f32));
        // Its cover, and any other iPhone, stay as they are.
        let cover = crate::device::Shared::default();
        cover.follow_screen(Some(Rotation::Deg0), Some(outer), false);
        assert_eq!((crate::live_turn_of(Some(&cover)), live_size_on(Some(&cover))), (Rotation::Deg0, Some(outer)), "the cover");
        assert_eq!(live_touch_on(Some(&cover), (10.0, 20.0)), (10.0, 20.0));
        let iphone = crate::device::Shared::default();
        iphone.follow_screen(Some(Rotation::Deg0), Some((1206, 2622)), false);
        assert_eq!(live_touch_on(Some(&iphone), (10.0, 20.0)), (10.0, 20.0), "another iPhone");
        // Connected before its first frame: as it is.
        let unframed = crate::device::Shared::default();
        unframed.follow(Some(crate::DUO_INNER_TURN), false);
        assert_eq!((live_touch_on(Some(&unframed), (10.0, 20.0)), live_size_on(Some(&unframed))), ((10.0, 20.0), None));
        // Popped out of the main window, the Duo keeps the turn and the upright size, and its
        // window draws the turned picture in a landscape box.
        let mut main = main_window(crate::bodies::duo_scene);
        act(&mut main, Action::PopOut("H8".into()));
        let win = take_window(&mut main, "H8");
        let d = win.state.device.as_ref().expect("the popped Duo");
        assert_eq!((d.screen_size(), d.rotation()), ((h, w), crate::DUO_INNER_TURN));
        assert_eq!(d.screen_view(), ((h, w), crate::DUO_INNER_TURN), "read together, the same (#957)");
        let r = win.elements().into_iter().find(|e| e.key.as_deref() == Some("popout-screen")).expect("the screen").rect;
        assert!(r[2] > r[3], "landscape: {r:?}");
    }

    // ----- split pop-outs (#1459) ------------------------------------------------------------------

    /// An Android flip (no row of its own) in a pop-out's 3D pane gets the body its AVD's profile
    /// and hinge make, as the main window draws it, not its form factor's reference body.
    #[test]
    fn a_pop_out_3d_pane_draws_an_unlisted_foldable_from_its_avd() {
        use sim_core::form_factor::FormFactor;
        let info = crate::android_info("flip", FormFactor::Foldable, "android-35;google_apis", DeviceState::Booted);
        let config: std::collections::BTreeMap<String, String> = [
            ("tag.id", "google_apis"),
            ("hw.lcd.width", "1080"),
            ("hw.lcd.height", "2640"),
            ("hw.lcd.density", "420"),
            ("hw.sensor.hinge", "yes"),
            ("hw.sensor.hinge.type", "0"),
            ("hw.sensor.hinge.sub_type", "0"),
            ("hw.sensor.hinge.ranges", "0-180"),
            ("hw.sensor.hinge.defaults", "180"),
            ("hw.displayRegion.0.1.xOffset", "0"),
            ("hw.displayRegion.0.1.yOffset", "0"),
            ("hw.displayRegion.0.1.width", "720"),
            ("hw.displayRegion.0.1.height", "748"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let dir = std::env::temp_dir();
        let avd = sim_android::Avd {
            name: "flip".into(),
            dir: dir.clone(),
            config: Arc::new(config),
            sysdir: dir,
            sdk_root: None,
            features: Default::default(),
        };
        let device = sim_android::Device { info: info.clone(), avd: Some(avd), load_error: None, running: None };
        let mut c = popped("pixel_9");
        c.info = info.clone();
        let fallback = device_body(&[], &c).expect("the reference body, its AVD not read");
        c.android = Some(device.clone());
        let body = device_body(&[], &c).expect("its own body");
        let main = crate::scene::body_with(&info, Some(&device)).expect("the main window's");
        assert_eq!((body.id.as_str(), body.size), (main.id.as_str(), main.size), "the body the main window draws");
        assert_ne!(body.size, fallback.size, "not the foldable reference");
        // As the main window lists it shut down, the same connection is drawn as the API checks it.
        let off = sim_core::device::DeviceInfo { state: DeviceState::Shutdown, ..info.clone() };
        assert_eq!(device_body(std::slice::from_ref(&off), &c).expect("listed").size, fallback.size);
    }

    /// #1515: a pop-out's 3D pane is drawn in its own device's case color, as the main window's
    /// panes are; with none chosen, the body's own.
    #[test]
    fn a_pop_out_3d_pane_is_drawn_in_its_devices_finish() {
        use sim_body::finish::{self, Choice};
        let mut main = main_window(crate::demo);
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        let body = sim_body::body::get("pixel_9").expect("a Pixel 9");
        let scene = |device: &str| crate::split_view::PaneScene {
            mark: crate::split_view::SCENE_MARK,
            focused: false,
            body: body.clone(),
            size: (1080, 2424),
            turn: Rotation::Deg0,
            device: device.into(),
            view: crate::scene::View::default(),
        };
        assert!(Arc::ptr_eq(&drawn(&win.state, &scene("pixel_9")), &body), "none chosen: its own");
        win.state.finishes.set("pixel_9".into(), Choice::Named("peony".into()));
        let peony = finish::resolve(&body, &Choice::Named("peony".into())).expect("peony");
        assert_eq!(drawn(&win.state, &scene("pixel_9")).finish, peony, "its device's color");
        assert_eq!(drawn(&win.state, &scene("A1")).finish, body.finish, "another device's pane keeps its own");
    }

    /// The demo with the iPhone, the Pixel and the iPad running.
    fn three_running(s: &mut State) {
        two_running(s);
        s.devices.iter_mut().filter(|d| d.udid == "D4").for_each(|d| d.state = DeviceState::Booted);
    }

    /// Pop-out `key`, as a runtime of its own (one with no device yet included).
    fn take_key(rt: &mut Runtime<State>, key: &str) -> Runtime<Window> {
        let i = rt.state.popouts.unopened.iter().position(|w| w.key == key).unwrap_or_else(|| panic!("pop-out {key}"));
        let w = rt.state.popouts.unopened.remove(i);
        let mut win = Runtime::new(w, view, SPLIT_SIZE, Env::new(true, 2.0));
        win.poll = Some(poll_window);
        win.on_key = Some(window_key);
        win.update(|w, _| setup(w, Arc::new(|| {})));
        win.frame(0.0);
        win
    }

    /// Frames of both windows, each seeing what the other sent.
    fn both(main: &mut Runtime<State>, win: &mut Runtime<Window>) {
        for _ in 0..4 {
            main.frame(1.0 / 60.0);
            win.frame(1.0 / 60.0);
        }
    }

    fn press_in<S: 'static>(rt: &mut Runtime<S>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn pane_devices(w: &Window) -> Vec<Option<String>> {
        w.split.tree.panes().iter().map(|p| p.device.clone()).collect()
    }

    /// A pop-out splits like the main window, and panes move between it and the main window on
    /// their connections: the main window's focused pane to the pop-out (Move to Window), a pane
    /// back (the pop-out's pane menu), and the pop-out's last pane to a new window, which closes it.
    #[test]
    fn a_pop_out_splits_and_panes_move_between_windows() {
        let mut main = main_window(three_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_key(&mut main, "popout-1");
        assert_eq!(win.state.udid(), Some("A1"));
        assert!(!win.state.split_mode() && win.find("popout-screen").is_some(), "one pane: the pop-out as it always was");
        // The main window's focused pane moves to the pop-out with its connection.
        let moved = main.state.selected.clone().expect("the main window shows the next running device");
        let other = if moved == "pixel_9" { "D4" } else { "pixel_9" };
        main.update(|s, _| {
            let focus = s.split.tree.focus;
            Host::move_to_window(s, focus, Some("popout-1".into()));
        });
        both(&mut main, &mut win);
        assert_eq!(pane_devices(&win.state), [Some("A1".into()), Some(moved.clone())]);
        assert_eq!(win.state.udid(), Some(moved.as_str()), "the arrived pane takes focus, on its connection");
        assert!(win.state.split.side.iter().any(|p| p.info.udid == "A1"), "the iPhone streams on beside it");
        assert!(main.state.popouts.is_open(&moved) && !main.state.split.tree.shows(&moved));
        assert_eq!(main.state.selected.as_deref(), Some(other), "the main window moves on to the next running device");
        assert!(win.find("pane-screen-1").is_some() && win.find("pane-screen-2").is_some(), "both panes draw");
        // A press on a pane's title focuses it: the window's device follows, nothing reconnects.
        press_in(&mut win, "pane-name-1");
        assert_eq!(win.state.udid(), Some("A1"));
        assert!(win.state.split.side.iter().any(|p| p.info.udid == moved));
        // The pop-out splits again; its new pane shows the next device in no window (none: the
        // same device), and ⌘⌥W closes it.
        win.key(KeyEvent { key: Key::Command('d'), mods: Mods { cmd: true, ..Mods::default() } });
        both(&mut main, &mut win);
        assert_eq!(win.state.split.tree.len(), 3);
        win.key(KeyEvent { key: Key::Command('w'), mods: Mods { cmd: true, alt: true, ..Mods::default() } });
        both(&mut main, &mut win);
        assert_eq!(win.state.split.tree.len(), 2);
        // The Pixel's pane goes back through its menu: the main window shows it, focused.
        press_in(&mut win, "pane-more-2");
        press_in(&mut win, "pane-menu-window-main");
        both(&mut main, &mut win);
        assert_eq!(pane_devices(&win.state), [Some("A1".into())]);
        assert!(!main.state.popouts.is_open(&moved));
        assert!(main.state.split.tree.shows(&moved));
        assert_eq!(main.state.selected.as_deref(), Some(moved.as_str()), "it arrives focused");
        // Its last pane to a new window: the pop-out closes, a new one opens with the iPhone.
        win.update(|w, _| w.send_pane(w.split.tree.focus, None, None, Some((900, 400))));
        both(&mut main, &mut win);
        assert!(win.state.device.is_none() && win.find("popout-empty").is_some(), "closed, asking nothing");
        let opened: Vec<(String, Option<String>)> =
            main.state.popouts.unopened.iter().map(|w| (w.key.clone(), w.udid().map(str::to_owned))).collect();
        assert!(opened.iter().any(|(_, u)| u.as_deref() == Some("A1")), "a new window with the iPhone: {opened:?}");
        assert!(main.state.popouts.is_open("A1"));
        for d in ["A1", "pixel_9", "D4"] {
            assert!(main.state.devices.iter().any(|x| x.udid == d && x.state == DeviceState::Booted), "{d} keeps running");
        }
    }

    /// A pop-out's narrow panes collapse their titles as the main window's do (#1545): every item
    /// stays inside its title, what doesn't fit goes into the pane menu, and that menu says the
    /// pane's name in full.
    #[test]
    fn a_pop_outs_narrow_pane_collapses_its_title_into_the_menu() {
        let mut main = main_window(three_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_key(&mut main, "popout-1");
        // Each ⌘D halves the focused pane: 1100 pt becomes a half, a quarter and two eighths.
        for _ in 0..3 {
            win.key(KeyEvent { key: Key::Command('d'), mods: Mods { cmd: true, ..Mods::default() } });
            both(&mut main, &mut win);
        }
        assert_eq!(win.state.split.tree.len(), 4);
        // Long enough for the buttons a title gave up to finish leaving.
        for _ in 0..30 {
            win.frame(1.0 / 60.0);
        }
        let rect = |win: &Runtime<Window>, key: &str| {
            win.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).map(|e| e.rect)
        };
        let items = ["name", "badge", "env", "3d", "split-right", "split-down", "more", "close"];
        for p in win.state.split.tree.panes() {
            let id = p.id;
            let bar = rect(&win, &format!("pane-title-{id}")).unwrap_or_else(|| panic!("pane {id}'s title"));
            let shown: Vec<(&str, [f32; 4])> =
                items.iter().filter_map(|k| rect(&win, &format!("pane-{k}-{id}")).map(|r| (*k, r))).collect();
            assert!(shown.iter().any(|(k, _)| *k == "more"), "pane {id} keeps its menu: {shown:?}");
            for (k, r) in &shown {
                assert!(r[0] >= bar[0] - 0.5 && r[0] + r[2] <= bar[0] + bar[2] + 0.5, "pane {id}'s {k} {r:?} is inside {bar:?}");
            }
            for (i, (a, ra)) in shown.iter().enumerate() {
                for (b, rb) in &shown[i + 1..] {
                    assert!(ra[0] + ra[2] <= rb[0] + 0.5, "pane {id}'s {a} {ra:?} runs into its {b} {rb:?}");
                }
            }
        }
        let widths: Vec<(u32, f32)> =
            win.state.split.tree.panes().iter().map(|p| (p.id, rect(&win, &format!("pane-title-{}", p.id)).unwrap()[2])).collect();
        let &(wide, _) = widths.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        let &(narrow, w) = widths.iter().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        assert!(rect(&win, &format!("pane-split-down-{wide}")).is_some(), "the wide pane keeps everything: {widths:?}");
        assert!(rect(&win, &format!("pane-split-down-{narrow}")).is_none(), "the {w} pt pane collapses: {widths:?}");
        press_in(&mut win, &format!("pane-more-{narrow}"));
        for k in ["pane-menu-about", "pane-menu-split-down", "pane-menu-close"] {
            assert!(win.find(k).is_some(), "the narrow pane's menu has {k}");
        }
    }

    /// A drag let go outside its window lands by desktop point: on another window's pane (at its
    /// zone), or outside every window, which opens a new one; a device row dragged from the main
    /// window's list moves the device whole.
    #[test]
    fn a_drag_between_windows_lands_by_desktop_point() {
        let mut main = main_window(three_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_key(&mut main, "popout-1");
        both(&mut main, &mut win);
        {
            let mut hub = main.state.popouts.hub.borrow_mut();
            hub.main.geometry = Some(windows::Geometry { position: (0, 0), size: (2480, 1740), scale: 2.0 });
            let o = hub.entry_mut("popout-1").unwrap();
            o.geometry = Some(windows::Geometry { position: (3000, 0), size: (2200, 1520), scale: 2.0 });
        }
        let rect = win.state.split.stage_rect.expect("the pop-out's stage laid out");
        // The iPad's row, dropped on the pop-out's one pane, near its right edge.
        let at = (3000 + ((rect[0] + rect[2] - 10.0) * 2.0) as i32, ((rect[1] + rect[3] / 2.0) * 2.0) as i32);
        main.update(|s, _| drop_outside_main(s, Source::Device("D4".into()), at));
        both(&mut main, &mut win);
        assert_eq!(pane_devices(&win.state), [Some("A1".into()), Some("D4".into())], "split toward the edge it was dropped on");
        assert!(main.state.popouts.is_open("D4"));
        // The pop-out's iPad pane dropped back on the main window's stage.
        let main_rect = main.state.split.stage_rect.expect("the main stage laid out");
        let at = (((main_rect[0] + main_rect[2] / 2.0) * 2.0) as i32, ((main_rect[1] + main_rect[3] / 2.0) * 2.0) as i32);
        let id = win.state.split.tree.panes_of("D4")[0];
        win.update(|w, _| w.drop_outside(Source::Pane(id), at));
        both(&mut main, &mut win);
        assert_eq!(pane_devices(&win.state), [Some("A1".into())]);
        assert!(main.state.split.tree.shows("D4") && !main.state.popouts.is_open("D4"));
        // Back over its own window: nothing moves.
        win.update(|w, _| w.drop_outside(Source::Pane(w.split.tree.focus), (3100, 100)));
        both(&mut main, &mut win);
        assert_eq!(pane_devices(&win.state), [Some("A1".into())]);
        // A main pane dropped outside every window: a window of its own.
        main.update(|s, _| {
            let focus = s.split.tree.focus;
            drop_outside_main(s, Source::Pane(focus), (9000, 9000));
        });
        both(&mut main, &mut win);
        let shown = main.state.selected.clone();
        assert!(main.state.popouts.unopened.iter().any(|w| w.key == "popout-2"), "a new window: {shown:?}");
    }

    /// Closing a pop-out with several panes asks nothing: its focused device comes back to the main
    /// window, the others keep running, and its saved tree goes. While it's open its tree is saved
    /// under its key, and quitting notes it to reopen.
    #[test]
    fn closing_a_split_pop_out_keeps_its_devices_running_and_forgets_it() {
        let mut main = main_window(three_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_key(&mut main, "popout-1");
        main.update(|s, _| move_from_main(s, Source::Device("D4".into()), Some("popout-1".into()), None, None));
        both(&mut main, &mut win);
        assert_eq!(win.state.split.tree.len(), 2);
        let saved = main.state.prefs.current.stage_splits.get("popout-1").cloned().expect("saved under its key");
        assert_eq!(saved.devices(), ["A1", "D4"]);
        main.update(|s, tx| {
            save_windows(s);
            let _ = tx;
        });
        assert!(main.state.prefs.current.popout_windows.contains_key("popout-1"), "noted to reopen");
        win.update(|w, _| on_close(w, &mut Tx::default()));
        both(&mut main, &mut win);
        assert!(!main.state.popouts.is_open("A1") && !main.state.popouts.is_open("D4"));
        assert_eq!(main.state.selected.as_deref(), Some("D4"), "its focused device is back in the main window");
        assert!(main.state.paused.is_empty() || main.state.paused.iter().all(|p| p.screen.udid != "D4"));
        assert!(
            !main.state.prefs.current.stage_splits.contains_key("popout-1")
                && !main.state.prefs.current.popout_windows.contains_key("popout-1")
        );
        assert!(main.state.actions.iter().all(|a| !matches!(a, Action::Debug(_))), "nothing shut down: {:?}", main.state.actions);
        for d in ["A1", "pixel_9", "D4"] {
            assert!(main.state.devices.iter().any(|x| x.udid == d && x.state == DeviceState::Booted), "{d} keeps running");
        }
    }

    /// Closing a pop-out with traffic still on its way to it: a pane sent to it lands in the main
    /// window with its device, a connection made for it (or made late) goes back to the main
    /// window, a recall of it lapses, and a new window under its key inherits none of it.
    #[test]
    fn closing_a_pop_out_drains_what_was_on_its_way_to_it() {
        let mut main = main_window(three_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_key(&mut main, "popout-1");
        both(&mut main, &mut win);
        // In flight, and the window closes before its next poll.
        main.update(|s, _| {
            move_from_main(s, Source::Device("D4".into()), Some("popout-1".into()), None, None);
            deliver(s, "popout-1", popped("A1"));
            recall(s, "A1", None);
        });
        assert_eq!(main.state.popouts.hub.borrow().deliveries.len(), 1, "a connection on its way");
        win.update(|w, _| on_close(w, &mut Tx::default()));
        settle(&mut main);
        {
            let hub = main.state.popouts.hub.borrow();
            assert!(hub.deliveries.is_empty() && hub.transfers.is_empty() && hub.recalls.is_empty() && hub.connects.is_empty());
        }
        assert!(main.state.split.tree.shows("D4") && !main.state.popouts.is_open("D4"), "the pane sent to it is in the main window");
        assert!(!main.state.popouts.is_open("A1"));
        // A connection finishing after the window closed goes nowhere but the main window.
        main.update(|s, _| deliver(s, "popout-1", popped("A1")));
        assert!(main.state.popouts.hub.borrow().deliveries.is_empty(), "nothing for a closed window");
        // A new window takes the key and shows only its own device.
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut again = take_key(&mut main, "popout-1");
        both(&mut main, &mut again);
        assert_eq!(pane_devices(&again.state), [Some("pixel_9".into())]);
        assert_eq!(again.state.udid(), Some("pixel_9"));
        assert!(
            again.state.split.side.is_empty(),
            "no stale connection: {:?}",
            again.state.split.side.iter().map(|p| &p.info.udid).collect::<Vec<_>>()
        );
    }

    /// A pane sent to a window that closed lands in the main window, with no stale target pane id
    /// from the closed window's tree; a recall aimed at it goes to the main window too.
    #[test]
    fn panes_for_a_closed_window_land_in_main_without_a_stale_target() {
        let mut main = main_window(three_running);
        act(&mut main, Action::PopOut("A1".into()));
        act(&mut main, Action::PopOut("D4".into()));
        let mut one = take_key(&mut main, "popout-1");
        let mut two = take_key(&mut main, "popout-2");
        both(&mut main, &mut one);
        both(&mut main, &mut two);
        two.update(|w, _| on_close(w, &mut Tx::default()));
        settle(&mut main);
        // popout-1 sends its pane to the window that is gone.
        one.update(|w, _| {
            let id = w.split.tree.panes_of("A1")[0];
            w.send_pane(id, Some("popout-2".into()), None, None);
        });
        assert!(main.state.popouts.hub.borrow().transfers.iter().all(|t| t.to == windows::MAIN), "nothing waits for popout-2");
        settle(&mut main);
        assert!(main.state.split.tree.shows("A1") && !main.state.popouts.is_open("A1"), "the device landed in main");
        assert!(main.state.popouts.hub.borrow().transfers.is_empty());
    }

    /// What was in flight to a closing window keeps no pane id of its tree.
    #[test]
    fn closing_a_window_clears_the_targets_and_recalls_aimed_at_it() {
        let mut main = main_window(three_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_key(&mut main, "popout-1");
        both(&mut main, &mut win);
        {
            let mut hub = main.state.popouts.hub.borrow_mut();
            hub.transfers.push(Transfer {
                to: "popout-1".into(),
                pane: Pane::new(0, Some("D4".into()), false),
                target: Some((1, Zone::Center)),
                device: None,
            });
            hub.recalls.push(Recall {
                from: "popout-9".into(),
                udid: "x".into(),
                to: Some("popout-1".into()),
                target: Some((1, Zone::Center)),
            });
        }
        win.update(|w, _| w.give_back());
        let hub = main.state.popouts.hub.borrow();
        assert!(hub.transfers.iter().all(|t| t.to == windows::MAIN && t.target.is_none()));
        assert!(hub.recalls.iter().all(|r| r.to.as_deref() == Some(windows::MAIN) && r.target.is_none()));
    }

    /// A scan that failed, or a scope, can't tell a deleted device from one it doesn't list.
    #[test]
    fn restore_keeps_windows_when_the_scan_cannot_vouch_for_devices() {
        let mut s = crate::init();
        three_running(&mut s);
        s.scan_error = true;
        s.prefs.current.stage_splits.insert("popout-3".into(), Tree::new(Some("elsewhere".into())));
        s.prefs.current.popout_windows.insert("popout-3".into(), None);
        restore_windows(&mut s);
        assert_eq!(s.popouts.unopened.len(), 1, "a failed scan doesn't drop the window");
    }

    /// #1460: a pop-out's panes keep their cameras: a saved pose comes back as its pane's camera,
    /// and a camera brought to rest is what its pane saves; a 2D pane that never had one saves none.
    #[test]
    fn pop_out_panes_keep_their_cameras() {
        let mut s = crate::init();
        three_running(&mut s);
        s.selected = Some("A1".into());
        let mut tree = Tree::new(Some("pixel_9".into()));
        let d4 = tree.split(1, Edge::Right, Some("D4".into()), true).unwrap();
        let pose = crate::split::Pose { yaw: 0.8, spin: std::f32::consts::FRAC_PI_2, ..Default::default() };
        tree.pane_mut(d4).unwrap().camera = Some(pose);
        s.prefs.current.stage_splits.insert("popout-3".into(), tree);
        s.prefs.current.popout_windows.insert("popout-3".into(), None);
        restore_windows(&mut s);
        let w = &mut s.popouts.unopened[0];
        crate::split_view::keep_cameras(&mut w.split, None);
        assert_eq!(crate::split_view::pose_of(&w.pane_view(d4)), pose, "the saved camera is the pane's");
        w.pane_view_mut(d4).spin = crate::scene::Motion::still(0.0);
        crate::split_view::keep_cameras(&mut w.split, None);
        assert_eq!(w.split.tree.pane(d4).unwrap().camera, Some(crate::split::Pose { spin: 0.0, ..pose }), "its rest is saved");
        assert_eq!(w.split.tree.pane(1).unwrap().camera, None, "the flat Pixel saves none");
    }

    /// At launch the pop-outs open at quit reopen with their trees; a device the main window shows
    /// stays there, and each window asks the main window for its devices' connections.
    #[test]
    fn saved_pop_outs_reopen_at_launch() {
        let mut s = crate::init();
        three_running(&mut s);
        s.selected = Some("A1".into());
        let mut tree = Tree::new(Some("pixel_9".into()));
        tree.split(1, Edge::Right, Some("D4".into()), true);
        tree.split(1, Edge::Bottom, Some("A1".into()), false);
        s.prefs.current.stage_splits.insert("popout-3".into(), tree);
        s.prefs.current.stage_splits.insert("popout-7".into(), Tree::new(Some("gone".into())));
        s.prefs.current.popout_windows.insert("popout-3".into(), None);
        // A window open at quit holding only a device deleted since.
        s.prefs.current.stage_splits.insert("popout-8".into(), Tree::new(Some("gone".into())));
        s.prefs.current.popout_windows.insert("popout-8".into(), None);
        restore_windows(&mut s);
        assert_eq!(s.popouts.unopened.len(), 1);
        let w = &s.popouts.unopened[0];
        assert_eq!(w.key, "popout-3");
        assert_eq!(w.split.tree.devices(), ["pixel_9", "D4"], "A1 is the main window's");
        assert!(w.split.tree.pane(w.split.tree.panes_of("D4")[0]).unwrap().view3d, "each pane's view comes back");
        assert!(s.popouts.is_open("pixel_9") && s.popouts.is_open("D4") && !s.popouts.is_open("A1"));
        assert!(!s.prefs.current.stage_splits.contains_key("popout-7"), "a window that wasn't open is forgotten");
        assert!(
            !s.prefs.current.stage_splits.contains_key("popout-8") && !s.prefs.current.popout_windows.contains_key("popout-8"),
            "a window holding only a deleted device doesn't reopen"
        );
        let mut win = Runtime::new(s.popouts.unopened.remove(0), view, SPLIT_SIZE, Env::new(true, 2.0));
        win.poll = Some(poll_window);
        win.update(|w, _| setup(w, Arc::new(|| {})));
        win.frame(0.0);
        win.frame(1.0 / 60.0);
        let asked: Vec<String> = s.popouts.hub.borrow().connects.iter().map(|(_, u)| u.clone()).collect();
        assert_eq!(asked, ["pixel_9", "D4"], "it asks for its devices' connections");
        assert!(
            win.find("pane-title-1").is_some() && win.elements().iter().any(|e| e.key.as_deref() == Some("pane-empty-text-1")),
            "its panes say they're connecting"
        );
    }

    /// Pop Back In on one device of a split pop-out brings that device's pane home; the window stays.
    #[test]
    fn popping_one_device_of_a_split_back_in_leaves_the_window() {
        let mut main = main_window(three_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_key(&mut main, "popout-1");
        main.update(|s, _| move_from_main(s, Source::Device("D4".into()), Some("popout-1".into()), None, None));
        both(&mut main, &mut win);
        act(&mut main, Action::PopIn("D4".into()));
        both(&mut main, &mut win);
        assert_eq!(pane_devices(&win.state), [Some("A1".into())]);
        assert!(main.state.split.tree.shows("D4") && main.state.popouts.is_open("A1"));
        // Each pane's 2D/3D is its own in a pop-out too.
        win.update(|w, _| w.toggle_pane_3d(w.split.tree.focus));
        win.frame(1.0 / 60.0);
        assert!(win.state.split_mode() && win.find("pane-title-1").is_some(), "a 3D pane draws as a pane, with its title");
    }

    /// A pop-out that loses focus lets the keys held for its device's head go: their key-up goes to
    /// another window.
    #[test]
    fn a_pop_out_losing_focus_lets_held_keys_go() {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        win.state.nav.held.press(sim_body::headnav::NavKey::Forward);
        assert!(!win.state.nav.held.is_idle());
        win.update(|w, tx| on_focus(w, true, tx));
        assert!(!win.state.nav.held.is_idle(), "gaining focus keeps them");
        win.update(|w, tx| on_focus(w, false, tx));
        assert!(win.state.nav.held.is_idle());
    }

    // ----- a Vision Pro's head in a pop-out (#1536) ------------------------------------------------

    static POP_NAV: Mutex<Vec<serde_json::Value>> = Mutex::new(Vec::new());

    fn pop_nav_call(_: &mut sim_api::Session, method: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        assert_eq!(method, "vision");
        POP_NAV.lock().map_err(|e| e.to_string())?.push(params.clone());
        Ok(serde_json::Value::Null)
    }

    /// Frames of `win` until `rec` holds `n` calls, the window's line is idle and nothing waits to
    /// go out (a head step or gaze queued while a call was in flight goes on a later frame, #1564);
    /// the calls.
    fn nav_calls(win: &mut Runtime<Window>, rec: &'static Mutex<Vec<serde_json::Value>>, n: usize) -> Vec<serde_json::Value> {
        let drained = |w: &Runtime<Window>| !w.state.line.busy() && w.state.nav.head.is_empty() && w.state.nav.gaze.is_none();
        until(win, &format!("{n} calls"), |w| rec.lock().expect("calls").len() >= n && drained(w));
        rec.lock().expect("calls").clone()
    }

    static GATED_NAV: Mutex<Vec<serde_json::Value>> = Mutex::new(Vec::new());
    static NAV_GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// A device that answers only once [`NAV_GATE`] opens: a call stays in flight as long as the
    /// test wants.
    fn gated_nav_call(_: &mut sim_api::Session, _: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        while !NAV_GATE.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        GATED_NAV.lock().map_err(|e| e.to_string())?.push(params.clone());
        Ok(serde_json::Value::Null)
    }

    /// #1564: a turn made while another is in flight waits in the window; [`nav_calls`] counts it
    /// gone only once it is sent, so the next key's call can't land behind it. The line goes idle
    /// with no frame between (the moment a loaded CI runner hit), and the turn still goes first.
    #[test]
    fn nav_calls_waits_for_a_turn_queued_behind_a_call_in_flight() {
        use sim_body::headnav::Step;
        let mut main = main_window(crate::bodies::vision_pro_scene);
        act(&mut main, Action::PopOut("G7".into()));
        let mut win = take_window(&mut main, "G7");
        win.state.line = crate::bezel::Bezel::with_call(gated_nav_call);
        let turn = |yaw: f32| Step { yaw, ..Step::default() };
        win.update(|w, _| crate::vision_nav::step(w, turn(5.0)));
        win.frame(1.0 / 60.0);
        assert!(win.state.line.busy(), "the first turn is in flight");
        win.update(|w, _| crate::vision_nav::step(w, turn(7.0)));
        win.frame(1.0 / 60.0);
        assert!(!win.state.nav.head.is_empty(), "the second waits for the line");
        NAV_GATE.store(true, std::sync::atomic::Ordering::Release);
        let start = std::time::Instant::now();
        while GATED_NAV.lock().expect("calls").is_empty() || win.state.line.busy() {
            assert!(start.elapsed() < Duration::from_secs(5), "the first turn lands");
            std::thread::sleep(Duration::from_millis(1));
        }
        let calls = nav_calls(&mut win, &GATED_NAV, 1);
        let yaws: Vec<f64> = calls.iter().filter_map(|c| c["yaw"].as_f64()).collect();
        assert_eq!(yaws, [5.0, 7.0], "both turns, in order, before it returns: {calls:?}");
    }

    /// A popped-out Vision Pro moves its head as the main window's does (#1536): its toolbar has
    /// Look around, the turns and Recenter, the pointer gazes, ⌘ and the mouse turn the head, a
    /// Look around drag turns it and W walks, Esc stops, and a click is a pinch again; every call
    /// on the pop-out's own line, for its device.
    #[test]
    fn a_popped_out_vision_pro_looks_around() {
        use sim_body::headnav::{BUTTON_TURN, MOVE_STEP};
        let mut main = main_window(crate::bodies::vision_pro_scene);
        act(&mut main, Action::PopOut("G7".into()));
        let mut win = take_window(&mut main, "G7");
        win.state.line = crate::bezel::Bezel::with_call(pop_nav_call);
        for key in ["look-around", "look-left", "recenter", "look-right"] {
            assert!(win.find(key).is_some(), "the pop-out's toolbar has {key}");
        }
        press_in(&mut win, "look-left");
        let calls = nav_calls(&mut win, &POP_NAV, 1);
        assert_eq!((calls[0]["action"].as_str(), calls[0]["device"].as_str()), (Some("look"), Some("G7")), "{calls:?}");
        assert!((calls[0]["yaw"].as_f64().unwrap_or(0.0) - f64::from(BUTTON_TURN)).abs() < 1e-3, "{calls:?}");
        // A plain move over the screen is a gaze.
        let screen = win.elements().into_iter().find(|e| e.key.as_deref() == Some("popout-screen")).expect("the screen").rect;
        let (x, y) = (screen[0] + screen[2] / 2.0, screen[1] + screen[3] / 2.0);
        win.pointer_move(x, y);
        win.frame(1.0 / 60.0);
        assert_eq!(nav_calls(&mut win, &POP_NAV, 2)[1]["action"], "gaze");
        // ⌘ and the mouse: 1/10 of the screen right turns 9° right.
        win.update(|w, _| {
            let id = w.split.tree.focus;
            assert!(crate::split_view::look_at(w, id, (0.0, 0.5), true), "the anchor");
            assert!(crate::split_view::look_at(w, id, (0.1, 0.5), true));
        });
        let calls = nav_calls(&mut win, &POP_NAV, 3);
        assert_eq!((calls[2]["action"].as_str(), calls[2]["device"].as_str()), (Some("look"), Some("G7")), "{calls:?}");
        assert!((calls[2]["yaw"].as_f64().unwrap_or(0.0) + 9.0).abs() < 1e-2, "{calls:?}");
        // Look around: a drag 1/10 of the screen right turns 9° left, W walks, Esc stops.
        win.update(|w, _| crate::vision_nav::left(w));
        press_in(&mut win, "look-around");
        assert!(win.state.nav.look_around, "Look around is on");
        assert_eq!(win.state.status.as_deref(), Some(crate::vision_nav::LOOK_HELP));
        win.pointer_down(x, y);
        win.frame(1.0 / 60.0);
        win.pointer_move(x + screen[2] / 10.0, y);
        win.frame(1.0 / 60.0);
        win.pointer_up(x + screen[2] / 10.0, y);
        win.frame(1.0 / 60.0);
        let calls = nav_calls(&mut win, &POP_NAV, 4);
        assert_eq!(calls[3]["action"], "look", "{calls:?}");
        let yaw: f64 = calls[3..].iter().map(|c| c["yaw"].as_f64().unwrap_or(0.0)).sum();
        assert!((yaw - 9.0).abs() < 0.1, "turned {yaw}°: {calls:?}");
        let n = calls.len();
        win.key(KeyEvent::from(Key::Text("w".into())));
        let calls = nav_calls(&mut win, &POP_NAV, n + 1);
        assert_eq!(calls[n]["action"], "move", "{calls:?}");
        assert!((calls[n]["dz"].as_f64().unwrap_or(0.0) + f64::from(MOVE_STEP)).abs() < 1e-6, "{calls:?}");
        win.key(KeyEvent::from(Key::Escape));
        win.frame(1.0 / 60.0);
        assert!(!win.state.nav.look_around, "Esc stops it");
        // Look around off, a click is a pinch, after the gaze.
        win.pointer_down(x, y);
        win.frame(1.0 / 60.0);
        win.pointer_up(x, y);
        win.frame(1.0 / 60.0);
        let calls = nav_calls(&mut win, &POP_NAV, n + 3);
        let pinches: Vec<&str> = calls[n + 1..].iter().filter(|c| c["action"] == "pinch").filter_map(|c| c["phase"].as_str()).collect();
        assert_eq!(pinches, ["down", "up"], "{calls:?}");
        assert!(calls.iter().all(|c| c["device"] == "G7"), "{calls:?}");
        press_in(&mut win, "recenter");
        let calls = nav_calls(&mut win, &POP_NAV, calls.len() + 1);
        assert_eq!(calls.last().map(|c| c["action"].clone()), Some("recenter".into()));
        assert!(main.state.nav.head.is_empty(), "nothing went to the main window");
    }

    static WIN_NAV: Mutex<Vec<serde_json::Value>> = Mutex::new(Vec::new());
    static MAIN_NAV: Mutex<Vec<serde_json::Value>> = Mutex::new(Vec::new());

    fn win_nav_call(_: &mut sim_api::Session, _: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        WIN_NAV.lock().map_err(|e| e.to_string())?.push(params.clone());
        Ok(serde_json::Value::Null)
    }

    fn main_nav_call(_: &mut sim_api::Session, _: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        MAIN_NAV.lock().map_err(|e| e.to_string())?.push(params.clone());
        Ok(serde_json::Value::Null)
    }

    /// Two Vision Pros running, the first selected.
    fn two_headsets(s: &mut State) {
        crate::bodies::vision_pro_scene(s);
        let mut second = s.devices.iter().find(|d| d.udid == "G7").cloned().expect("the demo's Vision Pro");
        (second.udid, second.name) = ("G8".into(), "Apple Vision Pro (2)".into());
        s.devices.push(second);
    }

    /// Two headsets in two windows (#1536): each window's ⌘ moves turn only its own device's head,
    /// on its own line. With both in one pop-out, a ⌘ move over the other pane focuses it and turns
    /// that head, and what waited for one device is dropped when focus moves to the other, so it
    /// never reaches the wrong head.
    #[test]
    fn two_headsets_in_two_windows_never_turn_each_other() {
        let mut main = main_window(two_headsets);
        act(&mut main, Action::PopOut("G7".into()));
        let mut win = take_window(&mut main, "G7");
        settle(&mut main);
        assert_eq!(main.state.selected.as_deref(), Some("G8"), "the main window moves on to the other headset");
        win.state.line = crate::bezel::Bezel::with_call(win_nav_call);
        main.state.bezel = crate::bezel::Bezel::with_call(main_nav_call);
        win.update(|w, _| {
            let id = w.split.tree.focus;
            assert!(crate::split_view::look_at(w, id, (0.5, 0.5), true) && crate::split_view::look_at(w, id, (0.6, 0.5), true));
        });
        main.update(|s, _| {
            let id = s.split.tree.focus;
            assert!(crate::split_view::look_at(s, id, (0.5, 0.5), true) && crate::split_view::look_at(s, id, (0.3, 0.5), true));
        });
        both(&mut main, &mut win);
        let win_calls = nav_calls(&mut win, &WIN_NAV, 1);
        until(&mut main, "the main window's call", |m| !MAIN_NAV.lock().expect("calls").is_empty() && !m.state.bezel.busy());
        let main_calls = MAIN_NAV.lock().expect("calls").clone();
        assert!(win_calls.iter().all(|c| c["action"] == "look" && c["device"] == "G7"), "the pop-out turns its own: {win_calls:?}");
        assert!(main_calls.iter().all(|c| c["action"] == "look" && c["device"] == "G8"), "the main window its own: {main_calls:?}");
        assert!(win_calls[0]["yaw"].as_f64().unwrap_or(0.0) < 0.0 && main_calls[0]["yaw"].as_f64().unwrap_or(0.0) > 0.0);
        // The main window's headset joins the pop-out, focused.
        main.update(|s, _| {
            let focus = s.split.tree.focus;
            Host::move_to_window(s, focus, Some("popout-1".into()));
        });
        both(&mut main, &mut win);
        assert_eq!(win.state.udid(), Some("G8"));
        let first = win.state.split.tree.panes_of("G7")[0];
        let second = win.state.split.tree.panes_of("G8")[0];
        // A ⌘ move over the other headset's pane focuses it and turns that head.
        let before = WIN_NAV.lock().expect("calls").len();
        win.update(|w, _| {
            assert!(crate::split_view::look_at(w, first, (0.5, 0.5), true), "the anchor focuses the pane");
            assert_eq!(w.udid(), Some("G7"));
            assert!(crate::split_view::look_at(w, first, (0.7, 0.5), true));
        });
        let calls = nav_calls(&mut win, &WIN_NAV, before + 1);
        assert!(calls[before..].iter().all(|c| c["device"] == "G7"), "{calls:?}");
        // Steps and a gaze waiting for G7 when focus moves to G8's pane are dropped, not sent to G8.
        let before = calls.len();
        win.update(|w, _| {
            assert!(crate::split_view::look_at(w, first, (0.2, 0.5), true));
            w.nav.gaze = Some((10.0, 10.0));
            assert!(!w.nav.head.is_empty(), "a step waits");
            w.focus_pane_now(second);
            assert!(w.nav.head.is_empty() && w.nav.gaze.is_none() && w.nav.look_drag.is_none() && !w.nav.mouse_look.active());
        });
        both(&mut main, &mut win);
        assert_eq!(win.state.udid(), Some("G8"));
        assert_eq!(WIN_NAV.lock().expect("calls").len(), before, "nothing went, to either headset");
        // A plain move over G8's pane queues its gaze; focus moving to G7 in the same frame drops
        // it, so G7 never gazes at G8's point.
        win.update(|w, _| {
            assert!(crate::split_view::look_at(w, second, (0.25, 0.25), false), "a gaze, queued");
            assert!(w.inputs.iter().any(|i| matches!(i, Input::Hover(..))));
            w.focus_pane_now(first);
            assert!(!w.inputs.iter().any(|i| matches!(i, Input::Hover(..))), "the hover over G8 is dropped");
        });
        both(&mut main, &mut win);
        assert_eq!(win.state.udid(), Some("G7"));
        assert_eq!(WIN_NAV.lock().expect("calls").len(), before, "G7 got no gaze meant for G8");
        assert!(main.state.nav.head.is_empty() && main.state.nav.gaze.is_none());
        assert!(MAIN_NAV.lock().expect("calls").iter().all(|c| c["device"] == "G8"));
    }
}
