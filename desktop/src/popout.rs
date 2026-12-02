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
//! Pop-outs are flat: the 3D device view (#304) stays in the main window, and a pop-out's 3D
//! toggle is dimmed with that reason ([`FLAT`]). A pop-out has no device list of its own, so ⌘⌥S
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
use rune::{AppSpec, Cx, Drag, El, Icon, Key, KeyEvent, NativeSurface, Phase, Pixels, SurfaceFit, Tx, Waker, col, el, icon, row, text};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::form_factor::Shape;
use sim_core::hid::{Button, Direction};
use sim_core::rotation::Rotation;

use crate::device::Live;
use crate::keys::KeyAction;
use crate::settings::WindowFrame;
use crate::{Action, Input, State, android, icons, work};

/// The narrowest fitted pop-out, and the narrowest with no shape lock; narrower, its toolbar
/// collapses into the "…" menu.
/// A portrait phone's lock lets it narrower ([`min_size_for`]); its toolbar then overflows into
/// its … menu ([`Bar`]).
pub const MIN_W: f32 = 420.0;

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
/// than [`MAX_W`] (a landscape tablet, a TV), and never narrower than [`MIN_W`].
pub fn fit(size: (u32, u32)) -> (f32, f32) {
    let aspect = size.0.max(1) as f32 / size.1.max(1) as f32;
    let screen_w = (android::SCREEN_POINTS * aspect).min(MAX_W - CHROME_W);
    let screen_h = screen_w / aspect;
    ((screen_w + CHROME_W).max(MIN_W), screen_h + CHROME_H)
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
/// [`MIN_W`] by [`MIN_H`].
pub fn min_size_for(shape: Option<(f32, f32)>) -> (f32, f32) {
    match shape.filter(|(w, h)| *w > 0.0 && *h > 0.0) {
        Some((w, h)) => (MIN_H * w / h, MIN_H),
        None => (MIN_W, MIN_H),
    }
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

/// `size` held to `room` (the usable area of the window's display, [`crate::room_on_display`]).
/// Under a `shape` lock it scales down whole, so it opens on its shape rather than clamped one
/// axis at a time (Rune clamps each axis to the usable area, and the lock snaps it back on the
/// first drag); never below [`min_size_for`]. Without a lock each axis is held on its own.
pub fn fit_in_room(size: (f32, f32), shape: Option<(f32, f32)>, room: Option<(f32, f32)>) -> (f32, f32) {
    let Some(room) = room.filter(|r| r.0 > 0.0 && r.1 > 0.0) else { return size };
    let min = min_size_for(shape);
    if shape.is_some() && size.0 > 0.0 && size.1 > 0.0 {
        let k = (room.0 / size.0).min(room.1 / size.1).min(1.0).max(min.1 / size.1);
        (size.0 * k, size.1 * k)
    } else {
        (size.0.min(room.0).max(min.0), size.1.min(room.1).max(min.1))
    }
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
    /// The devices out in a window of their own, in the order they popped out.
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
}

struct Open {
    udid: String,
    /// The native window (none in headless runs and tests).
    window: Option<rune::WindowHandle>,
    /// Wakes the pop-out, once it has set up.
    waker: Option<Waker>,
    /// Its device stopped: the window lets go of it and says so.
    stopped: bool,
}

/// A device on its way back to the main window, with where its window was.
pub struct Returned {
    pub device: Popped,
    pub frame: Option<WindowFrame>,
}

impl Hub {
    pub fn is_open(&self, udid: &str) -> bool {
        self.open.iter().any(|o| o.udid == udid)
    }

    pub fn open_udids(&self) -> Vec<String> {
        self.open.iter().map(|o| o.udid.clone()).collect()
    }

    fn window(&self, udid: &str) -> Option<&rune::WindowHandle> {
        self.open.iter().find(|o| o.udid == udid)?.window.as_ref()
    }

    /// Where `udid`'s window is now, as the settings keep it. On the UI thread.
    fn frame(&self, udid: &str) -> Option<WindowFrame> {
        self.window(udid)?.placement().as_ref().and_then(crate::panes::frame_of)
    }

    /// `udid`'s device stopped, shut down here or elsewhere: its window lets go of the
    /// connection (the capture thread and HID session, or the display stream) and says so.
    pub fn stop(&mut self, udid: &str) {
        if let Some(o) = self.open.iter_mut().find(|o| o.udid == udid && !o.stopped) {
            o.stopped = true;
            if let Some(wake) = &o.waker {
                wake();
            }
        }
    }

    fn stopped(&self, udid: &str) -> bool {
        self.open.iter().any(|o| o.udid == udid && o.stopped)
    }

    fn give_back(&mut self, returned: Returned) {
        self.returned.push(returned);
        if let Some(wake) = &self.main_waker {
            wake();
        }
    }
}

/// The main window's side: the hub, and a device to pop out once it's connected.
#[derive(Default)]
pub struct Popouts {
    pub hub: Rc<RefCell<Hub>>,
    /// Pop this device out once the main window has connected it (a list row's menu on a device
    /// that wasn't selected), unless that takes longer than [`PENDING_FOR`].
    pending: Option<Pending>,
    /// Pop-outs made where no window can open (headless runs and tests), for the caller to drive.
    pub unopened: Vec<Window>,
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
    outbox: work::Outbox,
    screenshot_dir: Option<std::path::PathBuf>,
    /// The screen size the window was last fitted to; a window opened at its saved frame starts
    /// with its size, so its first fit keeps it.
    sized_for: Option<(u32, u32)>,
    /// The screen's turn the view was last built with ([`crate::State`]'s `drawn_turn`).
    drawn_turn: Rotation,
    keep_size: bool,
    /// Whether the last fit made room for the sidebar.
    fitted_panel: bool,
    /// The content shape the window holds to as the user resizes it ([`aspect_for`]), as last
    /// asked of Rune.
    aspect: Option<(f32, f32)>,
    /// The minimum content size that agrees with it ([`min_size_for`]), as last asked of Rune.
    min_size: (f32, f32),
    /// The maximum content size ([`max_size_for`]: a watch's), as last asked of Rune.
    max_size: Option<(f32, f32)>,
    /// The size the last fit asked for, held to the display ([`fit_in_room`]); none when it kept
    /// the window's size.
    resized_to: Option<(f32, f32)>,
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
    /// Its record button and ring dot (#1053), and the device's "Keep the last 60 s" as this window knows it.
    pub rec: crate::record::Rec,
    keep_ring: bool,
    /// Its app, to check or uncheck View > Frame Rate (macOS's menu bar).
    #[cfg(target_os = "macos")]
    app: Option<rune::AppHandle<Window>>,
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

    /// Where this window is, from its native window (tests set one through
    /// `panes::set_test_placement`).
    fn placement(&self) -> Option<rune::WindowPlacement> {
        #[cfg(test)]
        if let Some(p) = crate::panes::window_placement() {
            return Some(p);
        }
        let udid = self.udid()?;
        self.hub.borrow().window(udid).and_then(rune::WindowHandle::placement)
    }

    /// Hands the device back to the main window (once), with where this window is.
    fn give_back(&mut self) {
        let Some(device) = self.device.take() else { return };
        if let (Some((button, _)), Some(live)) = (self.held.take(), &device.live) {
            live.button(button, Direction::Up);
        }
        let mut hub = self.hub.borrow_mut();
        let frame = hub.frame(&device.info.udid);
        hub.give_back(Returned { device, frame });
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
            let window = s.popouts.hub.borrow().window(udid).cloned();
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

/// A headless pop-out closes by handing its device straight back.
fn return_unopened(s: &mut State, udid: &str) {
    if let Some(i) = s.popouts.unopened.iter().position(|w| w.udid() == Some(udid)) {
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

/// Moves the selected device's connection into a new pop-out window. False when there's none to
/// move yet (still connecting); a device that isn't running says so on the status line.
fn move_out(s: &mut State) -> bool {
    let Some(info) = s.selected_info().cloned() else { return true };
    if info.state != DeviceState::Booted {
        s.status = Some(format!("Boot {} to pop it out", info.name));
        return true;
    }
    if s.live.is_none() && s.screen.is_none() && !s.offline_screen {
        return false;
    }
    if let Some((button, _)) = s.held.take() {
        s.live.iter().for_each(|l| l.button(button, Direction::Up));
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
        info,
    };
    // The main window's next device presents into a surface of its own.
    if let Some(w) = &s.waker {
        s.native.set_waker(w.clone());
    }
    s.sized_for = None;
    let udid = device.info.udid.clone();
    let frame = s.prefs.current.popouts.get(&udid).copied().filter(|f| f.width > 0.0 && f.height > 0.0);
    // Its own sidebar, as it was the last time this device was out (#662).
    let panel = s.prefs.current.popout_panes.get(&udid).copied().unwrap_or_default();
    // Its framerate HUD, as it was the last time this device was out (#667).
    let frame_rate = s.prefs.current.popout_frame_rate.get(&udid).copied().unwrap_or(false);
    let mut w = Window {
        hub: s.popouts.hub.clone(),
        screenshot_dir: s.prefs.current.screenshot_dir.clone(),
        keep_size: frame.is_some(),
        drawn_turn: Rotation::Deg0,
        synced: Some(panel),
        panel,
        frame_rate,
        frame_rate_synced: Some(frame_rate),
        keep_ring: crate::record::keeping(s, &udid),
        logs_synced: Some(s.prefs.current.popout_logs.get(&udid).cloned().unwrap_or_default()),
        ..Window::default()
    };
    w.debug.aim(&udid, device.info.platform == sim_core::platform::Platform::Android);
    // Its Logs pane, as it was the last time this device was out (#1468).
    w.debug.log_view.prefs = s.prefs.current.popout_logs.get(&udid).cloned().unwrap_or_default();
    w.debug.log_view.loaded = true;
    // Storage's "Reveal in Finder" opens the iOS device's data folder.
    w.debug.data_path = device.live.as_ref().map(Live::data_path);
    w.debug.pane = w.loading();
    w.fitted_panel = w.panel.open;
    let fitted = fit_panel(device.screen_size(), w.fitted_panel);
    w.min_size = min_size_for(aspect_for(device.screen_size(), w.fitted_panel));
    w.max_size = max_size_for(device.screen_size(), w.fitted_panel, device.is_watch());
    w.device = Some(device);
    let n = {
        let mut hub = s.popouts.hub.borrow_mut();
        hub.main_waker = s.waker.clone();
        if w.keep_ring {
            hub.kept.insert(udid.clone());
        }
        hub.open.push(Open { udid: udid.clone(), window: None, waker: None, stopped: false });
        hub.opened += 1;
        hub.opened
    };
    // A frame saved on a display that's gone opens on one that's there.
    w.placed = frame.map(|f| placed(f, &if s.offline { Vec::new() } else { rune::displays() }));
    // Tests drive the window themselves: they can't open native ones.
    if s.offline || cfg!(test) {
        s.popouts.unopened.push(w);
    } else {
        let size = frame.map_or(fitted, |f| within((f.width, f.height), w.min_size, w.max_size));
        // Keyed by count too: the device's last window may still be closing this turn.
        let key = format!("popout-{udid}-{n}");
        let position = w.placed;
        let window = rune::open_window(spec(key, w, size, position));
        if let Some(o) = s.popouts.hub.borrow_mut().open.iter_mut().find(|o| o.udid == udid) {
            o.window = Some(window);
        }
    }
    // The main window moves on to the next running device that's still in it.
    let next = s.devices.iter().find(|d| d.state == DeviceState::Booted && d.udid != udid && !s.popouts.is_open(&d.udid));
    if let Some(next) = next.map(|d| d.udid.clone()) {
        s.actions.push(Action::Select(next));
    }
    s.status = Some(format!("{} is in its own window", s.devices.iter().find(|d| d.udid == udid).map_or(udid.as_str(), |d| &d.name)));
    true
}

/// Where a window saved at `frame` opens: there while its title bar is on one of `displays`
/// (as the main window's restore checks), else moved onto the display nearest it (the primary
/// one breaks a tie), whole where it fits. With no displays to check (a headless run), where it
/// was.
fn placed(frame: WindowFrame, displays: &[rune::Display]) -> (i32, i32) {
    let at = (frame.x, frame.y);
    if displays.is_empty() || displays.iter().any(|d| crate::panes::in_title_bar(at, d)) {
        return at;
    }
    let distance = |d: &rune::Display| {
        let gap = |v: i32, lo: i32, len: u32| {
            let (v, lo) = (i64::from(v), i64::from(lo));
            (lo - v).max(v - (lo + i64::from(len))).max(0)
        };
        gap(at.0, d.position.0, d.size.0) + gap(at.1, d.position.1, d.size.1)
    };
    let Some(d) = displays.iter().min_by_key(|d| (distance(d), !d.primary)) else { return at };
    // The frame's size is in points; the display, like the position, in physical pixels.
    let size = |points: f32| (f64::from(points) * d.scale) as i64;
    let clamp = |v: i32, lo: i32, len: u32, size: i64| {
        let hi = (i64::from(lo) + i64::from(len) - size).max(i64::from(lo));
        i64::from(v).clamp(i64::from(lo), hi) as i32
    };
    (clamp(at.0, d.position.0, d.size.0, size(frame.width)), clamp(at.1, d.position.1, d.size.1, size(frame.height)))
}

/// The pop-out window's spec: its own state, view and hooks, flat (no 3D compositor), at
/// `position` when it has a saved frame.
fn spec(key: String, w: Window, size: (f32, f32), position: Option<(i32, i32)>) -> rune::WindowSpec<Window> {
    let spec = AppSpec::<Window> {
        setup: Some(setup),
        poll: Some(poll_window),
        on_key: Some(window_key),
        min_size: Some(w.min_size),
        ..AppSpec::new("simee", size, Window::default, view)
    };
    // The main window's seamless frame (#607): content to the top edge, the traffic lights in
    // the toolbar's top area, which moves the window from its empty parts.
    let app = rune::App::new(spec).chrome(crate::panes::CHROME).on_close(on_close).on_quit(on_quit).on_visibility(on_visibility);
    // A menu of its own, so the menu bar is this window's while it has focus: the main window's
    // View items (⌘⌥S, ⌘⌥I, ⌘⌥R) leave with it and can't change the main window's panes from here
    // (#560). An App without items would leave the bar to the main window's.
    #[cfg(target_os = "macos")]
    let app = menu(w.frame_rate).into_iter().fold(app, rune::App::menu_item);
    #[cfg(target_os = "macos")]
    let w = Window { app: Some(app.handle()), ..w };
    rune::WindowSpec::from_app(key, app).state(w).options(rune::WindowOptions { position, ..rune::WindowOptions::default() })
}

/// A pop-out's View menu: Pop Back In, and its own Frame Rate (checked while its HUD is on).
#[cfg(target_os = "macos")]
fn menu(frame_rate: bool) -> Vec<rune::MenuItem<Window>> {
    vec![
        rune::MenuItem::new("Pop Back In", |w: &mut Window, tx: &mut Tx| {
            w.actions.push(Action::PopIn(w.udid().unwrap_or_default().to_owned()));
            tx.request_poll();
        })
        .id("popout-pop-in")
        .menu("View")
        .key_equivalent("cmd+shift+o".parse().expect("a valid shortcut"))
        .keys_first(),
        rune::MenuItem::new("Frame Rate", |w: &mut Window, tx: &mut Tx| {
            w.frame_rate = !w.frame_rate;
            tx.request_poll();
        })
        .id("popout-frame-rate")
        .menu("View")
        .key_equivalent("cmd+alt+f".parse().expect("a valid shortcut"))
        .keys_first()
        .checked(frame_rate),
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
        Some(Popped { screen: Some(sc), backend, .. }) => {
            crate::hud::Source::Android { udid: &sc.udid, backend: backend.as_ref(), view_frames: sc.frames_read() }
        }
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
            && let Err(e) = app.set_menu(menu(w.frame_rate))
        {
            eprintln!("simee-desktop: pop-out View menu: {e}");
        }
        let mut hub = w.hub.borrow_mut();
        hub.frame_rates.push((udid, w.frame_rate));
        if let Some(wake) = &hub.main_waker {
            wake();
        }
    }
    changed
}

/// A pop-out's record button and ring dot (#1053): read from its own device while it is shown.
fn poll_record(w: &mut Window, t: f64, tx: &mut Tx) -> bool {
    let device = w.device.as_ref().filter(|d| !d.stopped()).map(|d| d.info.udid.clone());
    let on = !w.hidden;
    if let Some(udid) = &device {
        w.keep_ring = w.hub.borrow().kept.contains(udid);
    }
    let changed = w.rec.poll(on, device.as_deref(), w.keep_ring, t, tx);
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
            .filter(|o| !o.stopped && !in_flight(&o.udid) && s.devices.iter().any(|d| d.udid == o.udid && d.state != DeviceState::Booted))
            .map(|o| o.udid.clone())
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

/// Shows a device handed back from its window in the main window again, as its selected device,
/// on the connection it had: the device the main window showed meanwhile is switched away from.
fn move_in(s: &mut State, r: Returned) {
    let Returned { device: mut p, frame } = r;
    let udid = p.info.udid.clone();
    // One that stopped comes back as a device that isn't running, never with its last frame.
    if p.stopped() || s.devices.iter().any(|d| d.udid == udid && d.state != DeviceState::Booted) {
        p.let_go();
    }
    s.popouts.hub.borrow_mut().open.retain(|o| o.udid != udid);
    if let Some(f) = frame {
        s.prefs.current.popouts.insert(udid.clone(), f);
    }
    if !s.offline {
        if let Some((button, _)) = s.held.take() {
            s.live.iter().for_each(|l| l.button(button, Direction::Up));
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
        s.connect_pending = true;
    }
    if let Some(sc) = &s.scanner {
        sc.follow(s.selected.as_deref());
        sc.ask(s.selected.as_deref());
    }
    s.status = None;
}

/// `App::on_close` and `App::on_quit` of the main window: notes where each pop-out is for the
/// settings; closing the main window ends the app, pop-outs included, as it did before them.
pub fn on_main_close(s: &mut State, tx: &mut Tx) {
    {
        let hub = s.popouts.hub.borrow();
        for udid in hub.open_udids() {
            if let Some(f) = hub.frame(&udid) {
                s.prefs.current.popouts.insert(udid, f);
            }
        }
        if !hub.open.is_empty() && !rune::quitting() {
            tx.quit();
        }
    }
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
    k.key == Key::Command('o') && k.mods.shift && !k.mods.alt
}

/// Headless scene: the demo with its iPhone out in a window of its own, still selected, so the
/// stage says where it went and the list marks it. Headless runs open no native windows (Rune's
/// `open_window`), so the pop-out itself renders in the tests, not in a snapshot.
pub fn scene(s: &mut State) {
    crate::demo(s);
    move_out(s);
    s.actions.clear();
    s.status = None;
}

/// What a pop-out's 3D toggle says: the view is the main window's (#304, #591).
pub const FLAT: &str = "Pop-outs are flat: pop back in (⌘⇧O) for the 3D view (⌘3)";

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
    // The sidebar's data, on API lanes of the window's own: for a live device only (a test's or a
    // headless scene's has nothing to list).
    if let Some(udid) = w.device.as_ref().filter(|d| !d.offline()).map(|d| d.info.udid.clone()) {
        w.debug.start(waker.clone());
        w.rec.start(waker.clone());
        w.debug.reload(&udid);
    }
    let Some(d) = &mut w.device else { return };
    d.native.set_waker(waker.clone());
    d.live.iter().for_each(|l| l.shared.set_waker(waker.clone()));
    // A new window shows: its iOS device presents even if the window it left was hidden.
    d.live.iter().for_each(|l| l.set_visible(true));
    if let Some(sc) = &mut d.screen {
        // Its console work (rotate, fold, screenshots) reports in this window.
        let find = android::lookup(d.backend.clone().unwrap_or_default(), d.info.udid.clone());
        sc.set_console(work::Worker::start("simee-popout-console", find, w.outbox.clone()));
    }
    let mut hub = w.hub.borrow_mut();
    if let Some(o) = hub.open.iter_mut().find(|o| o.udid == d.info.udid) {
        o.waker = Some(waker);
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
    if let Some(sc) = w.device.as_ref().and_then(|d| d.screen.as_ref()) {
        sc.set_visible(visible);
    }
    if let Some(live) = w.device.as_ref().and_then(|d| d.live.as_ref()) {
        live.set_visible(visible);
    }
}

/// ⌘⇧O pops the device back in; ⌘S saves a screenshot wherever the focus is. ⌘⌥I shows and hides
/// the window's own sidebar, and ⌘⌥L, ⌘⌥N and ⌘⌥1…⌘⌥9 pick its pane (#662). The device list and
/// Resources are the main window's: their shortcuts only say so here, and change nothing there
/// (#560).
fn window_key(w: &mut Window, k: &KeyEvent, tx: &mut Tx) -> bool {
    use crate::sidebar::Host;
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

/// The toolbar controls a pop-out performs: the device's own, without the stylus, CarPlay or a
/// Vision Pro's Look around and head (main-window modes) or the 3D view's.
pub fn controls(d: &DeviceInfo) -> Vec<crate::controls::Control> {
    crate::controls::for_device(d)
        .into_iter()
        .filter(|c| {
            !matches!(
                c.action,
                Action::ToggleStylus
                    | Action::ToggleCarPlay
                    | Action::ToggleView3d
                    | Action::View3d(_)
                    | Action::ToggleLookAround
                    | Action::Head(_)
                    | Action::Recenter
            )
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
            // The 3D toggle is there, dimmed with the reason, so the view stays discoverable: the
            // scene's compositor draws only in the main window.
            tools.push(Tool {
                key: "view3d-button".into(),
                glyph: &crate::view::CUBE,
                label: crate::view::VIEW3D_LABEL.into(),
                press: Press::Dimmed(FLAT),
            });
        }
        tools.push(Tool {
            key: "popin-button".into(),
            glyph: &icons::RECENTS,
            label: "Pop back in (⌘⇧O)".into(),
            press: Press::Action(Action::PopIn(d.info.udid.clone())),
        });
        // The window's own sidebar (#662).
        let title = if w.panel.open { "Hide Sidebar" } else { "Show Sidebar" };
        tools.push(Tool { key: "popout-sidebar-toggle".into(), glyph: &icons::SIDEBAR_RIGHT, label: title.into(), press: Press::Sidebar });
        let n = tools.len();
        // The sidebar toggle is a point narrower than [`TOOL_W`].
        let fit = room.map_or(n, |r| ((r - TITLE_MIN + 1.0) / TOOL_W).floor().max(0.0) as usize);
        if fit >= n {
            return Bar { shown: tools, more: Vec::new() };
        }
        // The … takes one place. What stays, most needed first.
        let rank = |i: usize| match tools[i].press {
            Press::Action(Action::PopIn(_)) => 0,
            Press::Sidebar => 1,
            Press::Dimmed(_) => n + 2,
            Press::Action(_) => 2 + i,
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
                Press::Sidebar => crate::panes::glyph_toggle(&c.key, c.glyph, &c.label, "⌘⌥I", w.panel.open, t)
                    .on_press(|w: &mut Window| w.panel.open = !w.panel.open),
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
    let t = tok::theme(true);
    let root = col().key("popout-window").w_full().h_full().fill(t.bg);
    let Some(d) = &w.device else {
        return root.center().child(text("Back in the main window").key("popout-empty").font(type_::BODY).color(t.text_secondary));
    };
    let title = format!("{} · {}", d.info.name, d.info.label());
    // The buttons' room is what the layout gave the bar, read back in the same commit (the first
    // frame too), less its leading padding: the last button may take the trailing inset, as it
    // does at a phone's fitted width ([`MIN_W`]).
    let pad = cx.titlebar_inset().max(0.0) + crate::panes::TOGGLE_INSET;
    let tools = Bar::of(w, cx.layout_with("popout-controls", |r| r[2].floor()).map(|r| r - pad));
    let mut bar = crate::panes::drag_band(
        row()
            .key("popout-controls")
            .w_full()
            .h(crate::panes::TITLE_H)
            .min_h(crate::panes::TITLE_H)
            .pl(pad)
            .pr(crate::panes::TOGGLE_INSET)
            .gap(8.0)
            .center_y()
            .on_layout(move |w: &mut Window, r: [f32; 4]| w.bar_room = Some(r[2].floor() - pad)),
    );
    bar = bar.child(text(title).key("popout-title").font(type_::SECTION).color(t.text).grow(1.0).min_w(0.0).truncate());
    bar = bar.children(tools.buttons(w, t));
    let body = if d.stopped() {
        col().key("popout-stopped").w_full().grow(1.0).center().child(text("The device stopped").font(type_::BODY).color(t.text_secondary))
    } else {
        screen(d)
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
            .child(body)
            // Its framerate HUD over the stage's corner (#667): inert.
            .children((w.frame_rate && !d.stopped()).then(|| crate::hud::overlay(&w.hud.readout())))
            // Its record button and ring dot (#1053).
            .children((!d.stopped()).then(|| crate::record::overlay::<Window>(&crate::record::View::of(&w.rec, w.keep_ring), area_w))),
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
}

/// The pop-out's sidebar (`popout-sidebar`, #662): the main window's tab bar over the selected
/// pane, for this window's own device; a pane the main window keeps says so.
fn sidebar(w: &Window, tabs_w: Option<f32>, t: Theme) -> El {
    use crate::sidebar::{PaneId, body_area};
    let pane = w.panel.pane;
    let body = match pane.pane().popout {
        Some(body) => body(w, t),
        None => {
            crate::sidebar::no_device(pane, &format!("{} is the main window's: pop the device back in (⌘⇧O) to see it", pane.name()), t)
        }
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

/// Keys on the focused screen go to the device; what maps to nothing is left to the window.
fn device_key(w: &mut Window, k: &KeyEvent, _: &mut Tx) -> bool {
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
        (None, Some(sc)) if turn != Rotation::Deg0 => crate::view::turned(device, &sc.pixels, turn, ratio, corners),
        (None, Some(sc)) => device.pixels_fit(&sc.pixels, SurfaceFit::Fill),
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
        .on_key(device_key);
    col().w_full().grow(1.0).min_h(0.0).center().child(device)
}

/// Every pop-out poll: the toolbar's actions and the screen's input, on this window's device
/// only; status lines; the window's title and its fit to the screen.
pub fn poll_window(w: &mut Window, t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if !w.titled
        && let Some(d) = &w.device
    {
        tx.set_title(format!("{} · {}", d.info.name, d.info.label()));
        w.titled = true;
    }
    if let Some((button, due)) = w.held
        && t >= due
    {
        w.held = None;
        if let Some(live) = w.device.as_ref().and_then(|d| d.live.as_ref()) {
            live.button(button, Direction::Up);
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
            action => perform_action(w, action, t, tx),
        }
    }
    let (debug_changed, debug_status) = w.debug.drain();
    changed |= debug_changed;
    if let Some(msg) = debug_status {
        w.status = Some(msg);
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
        perform_input(w, input, t, tx);
    }
    for line in w.outbox.take() {
        w.status = Some(line);
        changed = true;
    }
    // The overflow menu's flag goes once nothing overflows (a wider window, a stopped device), so
    // it doesn't reopen on its own when the toolbar next overflows.
    if w.toolbar_menu && Bar::of(w, w.bar_room).more.is_empty() {
        w.toolbar_menu = false;
        changed = true;
    }
    let open = w.panel.open;
    if let Some(size) = w.device.as_ref().map(Popped::screen_size)
        && (w.sized_for != Some(size) || (w.sized_for.is_some() && w.fitted_panel != open))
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
        let to = if w.sized_for.is_some() || !std::mem::take(&mut w.keep_size) {
            Some(fit_panel(size, open))
        } else {
            // Opened at its saved frame: kept, unless it is off the device's shape or its display.
            placement.as_ref().map(rune::WindowPlacement::logical_content_size).and_then(|now| {
                let to = on_shape(now, w.aspect);
                ((to.0 - now.0).abs() > 1.0 || (to.1 - now.1).abs() > 1.0 || fit_in_room(to, w.aspect, room) != to).then_some(to)
            })
        };
        w.resized_to = to.map(|to| within(fit_in_room(to, w.aspect, room), w.min_size, w.max_size));
        if let Some(to) = w.resized_to {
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
        match button.android_key() {
            Some(key) => sc.key(key),
            None => w.status = Some(format!("the {} button doesn't exist on Android", button.as_str())),
        }
        return;
    }
    let Some(live) = &d.live else { return };
    if let Some((held, _)) = w.held.take() {
        live.button(held, Direction::Up);
    }
    live.button(button, Direction::Down);
    w.held = Some((button, t + 0.06));
    tx.wake_after(Duration::from_millis(60));
}

fn console(w: &Window, job: impl FnOnce(&sim_android::Device) -> Result<(), String> + Send + 'static) {
    if let Some(sc) = w.device.as_ref().and_then(|d| d.screen.as_ref()) {
        sc.console(move |d| job(d).map(|()| None));
    }
}

fn perform_action(w: &mut Window, action: Action, t: f64, tx: &mut Tx) {
    if w.device.as_ref().is_none_or(|d| d.offline() || d.stopped()) {
        return;
    }
    match action {
        Action::Button(b) => press(w, b, t, tx),
        Action::Rotate => match w.device.as_mut().and_then(|d| d.live.as_mut()) {
            Some(live) => live.rotate(),
            // The status line gets the note when the guest stayed upright.
            None => {
                if let Some(d) = w.device.as_ref()
                    && let Some(sc) = d.screen.as_ref()
                {
                    let backend = d.backend.clone().unwrap_or_default();
                    sc.console(move |dev| dev.rotate(&backend).map(|r| r.note));
                }
            }
        },
        Action::ToggleAppearance => {
            if let Some(live) = w.device.as_mut().and_then(|d| d.live.as_mut()) {
                live.toggle_appearance();
            }
        }
        Action::Rotary(ticks) => {
            if let Some(d) = &w.device {
                d.live.iter().for_each(|l| l.crown(ticks));
                d.screen.iter().for_each(|sc| sc.wheel(ticks));
            }
        }
        Action::Fold(posture) => match w.device.as_ref().and_then(|d| d.live.as_ref()).map(|l| l.udid.clone()) {
            Some(udid) => {
                let outbox = w.outbox.clone();
                std::thread::spawn(move || {
                    let params = serde_json::json!({"device": udid, "posture": posture});
                    if let Err(e) = sim_api::call_method(&mut sim_api::Session::default(), "fold", &params) {
                        outbox.post(e.to_string());
                    }
                });
            }
            None => console(w, move |d| crate::fold_to(d, posture)),
        },
        Action::Xr(command) => console(w, move |d| d.xr(&command).map(drop)),
        Action::Screenshot => screenshot(w),
        _ => {}
    }
}

fn perform_input(w: &mut Window, input: Input, t: f64, tx: &mut Tx) {
    let Some(d) = &w.device else { return };
    if d.stopped() {
        return;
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

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Mods, Runtime};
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
    fn live_pixel(name: &str) -> (Runtime<State>, std::path::PathBuf, Arc<Mutex<Vec<String>>>) {
        let (dir, lines) = crate::tests::recording_display(&format!("popout-{name}"));
        let mut main = main_window(crate::android_scene);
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
        assert_eq!((root.rect[1], bar.rect[1], bar.rect[3]), (0.0, 0.0, crate::panes::TITLE_H), "{:?}", bar.rect);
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

    /// #850: a portrait phone's pop-out drags narrower than its toolbar is wide, so the buttons
    /// that don't fit go to an overflow menu (…) at the end instead of past the window's edge;
    /// pop back in stays longest, the dimmed 3D toggle leaves first, and a pick
    /// from the menu does what its button does. At the fitted width the toolbar shows whole.
    #[test]
    fn a_narrow_pop_out_overflows_its_toolbar_into_a_menu() {
        let mut main = main_window(two_running);
        act(&mut main, Action::PopOut("A1".into()));
        let mut win = take_window(&mut main, "A1");
        win.set_titlebar_inset(crate::panes::CHROME.titlebar_inset());
        let keys = |win: &Runtime<Window>| -> Vec<(String, [f32; 4])> {
            win.elements()
                .into_iter()
                .filter(|e| e.role == "button" && e.rect[1] < crate::panes::TITLE_H)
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
        assert!(min.0 < MIN_W, "a portrait phone drags narrower than the old floor: {min:?}");
        win.set_viewport(min, 2.0);
        settle_window(&mut win);
        let narrow = keys(&win);
        let names: Vec<&str> = narrow.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names.last(), Some(&"popout-more"), "the overflow menu ends it: {names:?}");
        assert!(names.contains(&"popin-button"), "pop back in stays longest: {names:?}");
        assert!(!names.contains(&"view3d-button"), "the dimmed 3D toggle leaves first: {names:?}");
        for (k, r) in &narrow {
            assert!(r[0] >= 0.0 && r[0] + r[2] <= min.0, "{k} inside the window ({}): {r:?}", min.0);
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
        assert_eq!(shape, (MIN_W, 848.0), "a portrait phone's fit is floored at the toolbar's width");
        let min = min_size_for(Some(shape));
        assert_eq!(min.1, MIN_H);
        assert!((min.0 / min.1 - shape.0 / shape.1).abs() < 1e-4, "the minimum is on the lock's shape: {min:?}");
        // A drag to 400 points tall, below the old effective minimum of 848, stays on the shape
        // and above the minimum on both axes.
        let dragged = (400.0 * shape.0 / shape.1, 400.0);
        assert!(dragged.0 >= min.0 && dragged.1 >= min.1, "{dragged:?} is allowed by {min:?}");
        // No lock (the sidebar shows): the toolbar's width and the shortest height.
        assert_eq!(min_size_for(None), (MIN_W, MIN_H));
    }

    /// #850: on a display whose usable area is shorter than the fit, the pop-out is scaled down
    /// whole, so it opens on its shape and the lock has nothing to snap back on the first drag.
    #[test]
    fn a_pop_out_fits_a_short_usable_area_on_its_shape() {
        let phone = (1080, 2400);
        let shape = aspect_for(phone, false);
        let fitted = fit(phone);
        // A 1440 by 900 display with a bottom Dock: about 800 points usable.
        let to = fit_in_room(fitted, shape, Some((1440.0, 800.0)));
        assert!((to.1 - 800.0).abs() < 0.01, "as tall as the room: {to:?}");
        assert!((to.0 / to.1 - fitted.0 / fitted.1).abs() < 1e-4, "on its shape: {to:?}");
        assert!(to.0 >= min_size_for(shape).0);
        // A landscape tablet on a display narrower than its fit.
        let tablet = (2560, 1600);
        let (shape, fitted) = (aspect_for(tablet, false), fit(tablet));
        let to = fit_in_room(fitted, shape, Some((1280.0, 760.0)));
        assert!(to.0 <= 1280.0 + 0.01 && to.1 <= 760.0 + 0.01, "{to:?}");
        assert!((to.0 / to.1 - fitted.0 / fitted.1).abs() < 1e-4, "on its shape: {to:?}");
        // A fit that fits is kept; no room to read keeps it too.
        assert_eq!(fit_in_room(fitted, shape, Some((3000.0, 2000.0))), fitted);
        assert_eq!(fit_in_room(fitted, shape, None), fitted);
        // Never below the minimum height.
        assert_eq!(fit_in_room(fit(phone), aspect_for(phone, false), Some((1440.0, 200.0))).1, MIN_H);
        // Unlocked (the sidebar shows): each axis on its own.
        assert_eq!(fit_in_room((1300.0, 1000.0), None, Some((1200.0, 800.0))), (1200.0, 800.0));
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
        let mut main = main_window(crate::watch_scene);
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

    /// #850, in the window: its first fit is held to the usable area on its shape, the minimum it
    /// asks of Rune agrees with its lock, and a turn updates both.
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
        assert!(to.1 <= 800.0 + 0.01, "held to the usable area: {to:?}");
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
        let frame = WindowFrame { x: 1500, y: 60, width: 500.0, height: 980.0 };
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
        rune::Display { id: None, name: None, position, size, scale: 2.0, primary }
    }

    /// A frame saved on a display that's gone (an unplugged monitor) opens on one that's there,
    /// whole where it fits; one on a connected display opens where it was.
    #[test]
    fn a_saved_frame_off_every_display_opens_on_one() {
        let laptop = display((0, 0), (3024, 1964), true);
        let monitor = display((3024, 0), (3840, 2160), false);
        let frame = |x, y| WindowFrame { x, y, width: 500.0, height: 980.0 };
        // On the laptop, and on the monitor while it's plugged in.
        assert_eq!(placed(frame(100, 60), std::slice::from_ref(&laptop)), (100, 60));
        assert_eq!(placed(frame(4000, 60), &[laptop.clone(), monitor.clone()]), (4000, 60));
        // The monitor unplugged: right of the laptop, left of it, below it.
        for (x, y) in [(4000, 60), (-800, 60), (100, 5000)] {
            let (px, py) = placed(frame(x, y), std::slice::from_ref(&laptop));
            assert!((0..=3024 - 1000).contains(&px) && (0..=1964 - 1960).contains(&py), "({x}, {y}) opens at ({px}, {py})");
        }
        // The laptop's lid shut, a monitor left of where the window was: on the monitor.
        let (px, _) = placed(frame(100, 60), &[display((-3840, 0), (3840, 2160), true)]);
        assert!((-3840..=-1000).contains(&px), "{px}");
        // No displays to check against (a headless run): where it was.
        assert_eq!(placed(frame(-800, 60), &[]), (-800, 60));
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
    static LOG_CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// A stand-in for the API's `logs`: one line naming the device it was asked for.
    fn logcat_call(_: &mut sim_api::Session, method: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        if method != "logs" {
            return Ok(serde_json::json!([]));
        }
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        let line = format!("11-29 10:00:00.000 1 1 I ActivityManager: {device} started");
        LOG_CALLS.lock().map_err(|e| e.to_string())?.push(device);
        Ok(serde_json::json!([line]))
    }

    fn log_reads() -> usize {
        LOG_CALLS.lock().expect("calls").len()
    }

    /// #656: an Android pop-out's Logs pane shows its own device's guest log, read on the window's
    /// own API lane (the main window reads nothing for it), keeps reading while it shows and
    /// stops asking once another pane is selected.
    #[test]
    fn an_android_pop_outs_logs_pane_reads_its_own_device() {
        let cmd_alt = |c| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } };
        let (mut main, dir, _lines) = live_pixel("popout-log");
        act(&mut main, Action::PopOut("pixel_9".into()));
        let mut win = take_window(&mut main, "pixel_9");
        win.update(|w, _| w.debug.start_with(Arc::new(|| {}), logcat_call));
        win.key(cmd_alt('l'));
        until(&mut win, "its own log shows", |w| w.find("pane-log-0").is_some());
        assert!(win.find("pane-no-device").is_none(), "no more telling it to pop back in");
        assert_eq!(win.state.debug.logs, ["11-29 10:00:00.000 1 1 I ActivityManager: pixel_9 started"]);
        assert!(LOG_CALLS.lock().expect("calls").iter().all(|d| d == "pixel_9"));
        assert!(main.state.debug.logs.is_empty(), "the main window reads nothing for a device that's out");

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
    fn shutdown_call(_: &mut sim_api::Session, _: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({}))
    }

    /// One where every shutdown is refused.
    fn refusing_call(_: &mut sim_api::Session, _: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
        Err("device busy".into())
    }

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
        assert!(main.state.connect_pending, "the next scan connects it if it's running again");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Shut down the API refuses leaves the device running: its pop-out keeps its connection
    /// and the error shows.
    #[test]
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
        crate::duo_scene(&mut s);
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
        let mut main = main_window(crate::duo_scene);
        act(&mut main, Action::PopOut("H8".into()));
        let win = take_window(&mut main, "H8");
        let d = win.state.device.as_ref().expect("the popped Duo");
        assert_eq!((d.screen_size(), d.rotation()), ((h, w), crate::DUO_INNER_TURN));
        assert_eq!(d.screen_view(), ((h, w), crate::DUO_INNER_TURN), "read together, the same (#957)");
        let r = win.elements().into_iter().find(|e| e.key.as_deref() == Some("popout-screen")).expect("the screen").rect;
        assert!(r[2] > r[3], "landscape: {r:?}");
    }
}
