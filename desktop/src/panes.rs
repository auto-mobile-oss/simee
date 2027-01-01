//! The window's side panes: the device list on the left and the platform panel (the inspector)
//! on the right. Each has a drag handle on its inner edge (double-click puts the default width
//! back) and shows and hides from its toggle ([`pane_toggle`]), the View menu (macOS) or a
//! shortcut: ⌘⌥S the sidebar, ⌘⌥I the inspector, ⌘⌥R the sidebar's resource mode. The inspector is
//! the right sidebar's pane host ([`crate::sidebar`], #662). Their widths and visibility, the
//! selected device and pane, and the window's frame persist through [`crate::settings`].
//!
//! A pane shows or hides only on one of those explicit actions (#559, #560, #561), never on a
//! rescan, a selection change, a boot finishing or a pop-out: the inspector shows with no device
//! on screen too. The one exception is room. A window too narrow for the panes beside the stage's
//! [`STAGE_MIN`] squeezes them to their minimum widths, then collapses the inspector (and then
//! the list) with a note on the stage, and brings it back as soon as there's room. Every change
//! is logged with its [`Cause`] ([`Change`]): on stderr, and in [`Panes::changes`].
//!
//! The window is seamless (#607): there is no title bar across it. Each column (the list, the
//! stage, the panel) runs from the window's top edge to its bottom, with a [`title_h`] top area of
//! its own that moves the window, under macOS's transparent titlebar ([`CHROME`]). Columns are
//! told apart by their tone and a hairline on each pane's inner edge, never by a horizontal rule.
//! Each pane's toggle sits in that pane's top area while it's open (the list's beside the traffic
//! lights, the panel's at its top-right) and docks to the stage's top edge, at the same place,
//! while it's closed (#601), so it is always where the pointer left it. The toggles are pinned to
//! the window, over a slot the top areas keep for them, so they never move or remount while a
//! pane slides (#846).
//!
//! The toggles and the slide follow macOS (#846, measured from Finder's and Claude desktop's
//! sidebars): a borderless glyph with no fill at rest or while its pane is open, a neutral
//! highlight under the pointer and a stronger one while pressed ([`glyph_toggle`]); a pane slides
//! out through its outer edge while the stage widens with it, and back ([`SLIDE_OPEN`],
//! [`SLIDE_CLOSE`]). Reduce Motion and instant commits land at once.
//!
//! rune-kit's `SplitView` would do this; the desktop took rune-kit on for the split canvas's
//! `SplitPane` (#851), and these handles, which predate it, are still the small ones here.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use rune::tok::Theme;
use rune::{Anim, Color, Cursor, Curve, Drag, Easing, Edge, El, KeyEvent, Phase, Transition, Tx, el, row};

use crate::State;
use crate::settings::{Pane, Settings, Store, WindowFrame};
use crate::sidebar::PaneId;
use sim_core::window_place;

/// A pane's width range, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub default: f32,
    pub min: f32,
    pub max: f32,
}

/// Which pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Sidebar,
    Inspector,
}

impl Side {
    pub fn range(self) -> Range {
        match self {
            Side::Sidebar => Range { default: SIDEBAR_DEFAULT, min: 180.0, max: 420.0 },
            // The right sidebar (#662): by default wide enough for the Network table's first
            // columns (Time to Path) and the tab bar with only the chosen pane named; widened, the
            // whole table (it scrolls sideways when narrower).
            Side::Inspector => Range { default: INSPECTOR_DEFAULT, min: 280.0, max: 1100.0 },
        }
    }

    fn pane(self, s: &Settings) -> Pane {
        match self {
            Side::Sidebar => s.sidebar,
            Side::Inspector => s.inspector,
        }
    }

    fn pane_mut(self, s: &mut Settings) -> &mut Pane {
        match self {
            Side::Sidebar => &mut s.sidebar,
            Side::Inspector => &mut s.inspector,
        }
    }

    fn other(self) -> Side {
        match self {
            Side::Sidebar => Side::Inspector,
            Side::Inspector => Side::Sidebar,
        }
    }

    fn handle_key(self) -> &'static str {
        match self {
            Side::Sidebar => "sidebar-handle",
            Side::Inspector => "inspector-handle",
        }
    }

    /// The hairline between this pane and the stage (#607).
    pub fn divider_key(self) -> &'static str {
        match self {
            Side::Sidebar => "sidebar-divider",
            Side::Inspector => "inspector-divider",
        }
    }
}

/// The device list's default width.
pub const SIDEBAR_DEFAULT: f32 = 240.0;

/// The right sidebar's default width (#662): the Network table's Time to Path columns.
pub const INSPECTOR_DEFAULT: f32 = 440.0;

/// The narrowest the stage between the panes gets from a drag: the toolbar still fits.
pub const STAGE_MIN: f32 = 420.0;

/// The narrowest and shortest the main window gets live: the stage alone at its [`STAGE_MIN`],
/// with both panes collapsed for room (docs/desktop.md "Panes"). A pop-out's minimum is the same
/// width.
pub const MIN_WINDOW: (f32, f32) = (STAGE_MIN, 560.0);

/// The drag handle's width; it straddles the pane's inner edge.
pub const HANDLE: f32 = 8.0;

/// This build's top area's height ([`title_h`] on a frame that emulates no other host's): what a
/// native window's size is worked out with before any view builds (a pop-out's fit, the main
/// window's), 40 pt, or 48 on a Windows build (#2017, [`crate::window_frame::title_h_on`]).
pub const TITLE_H: f32 = crate::window_frame::title_h_on(crate::host_terms::HOST);

/// The height of every column's top area (#607) in the frame being built: the macOS traffic
/// lights sit centered in it ([`TRAFFIC_LIGHTS`]), with the panes' toggles and the stage's toolbar
/// beside them, and its empty parts move the window. A pop-out's toolbar is the same height. On
/// Windows it is the window's title band, 48 pt tall (#2017), in a scene that emulates Windows'
/// frame on another host too ([`crate::window_frame::host`]).
pub fn title_h() -> f32 {
    crate::window_frame::title_h_on(crate::window_frame::host())
}

/// Where macOS draws the close button (its top-left, in points): 16 in, and centered in its
/// 40-pt top area, as Claude desktop places its traffic lights in a taller top area. macOS's own
/// top area on every build, so the value is the same wherever it is read.
pub const TRAFFIC_LIGHTS: (f32, f32) =
    (16.0, (crate::window_frame::title_h_on(crate::host_terms::Host::Macos) - rune::Chrome::TRAFFIC_LIGHT) / 2.0);

/// The main window's and the pop-outs' frame (#607): on macOS the content runs to the window's
/// top edge under a transparent titlebar, only `.window_drag()` areas move the window (so the
/// controls in the top areas take presses), and the traffic lights sit in [`title_h`]. Windows
/// draws its title band through Rune's titlebar instead, and Linux keeps its native frame
/// ([`crate::window_frame`], #2017).
pub const CHROME: rune::Chrome = rune::Chrome { full_size_content: true, traffic_lights: Some(TRAFFIC_LIGHTS), drag_regions: true };

/// The panes' toggles' gap from the traffic lights and from the window's right edge.
pub const TOGGLE_INSET: f32 = 8.0;

/// A pane toggle's size and corner radius, in points: the highlight Claude desktop draws under
/// the pointer on its sidebar toggle (28 by 24, about 5 round; #846).
pub const TOGGLE_SIZE: (f32, f32) = (28.0, 24.0);
pub const TOGGLE_RADIUS: f32 = 5.0;

/// The toggle's highlight under the pointer and while pressed: the label color, faint (white
/// on dark, black on light). Claude desktop's measures 6.5% white on its dark sidebar (#846).
pub const TOGGLE_HOVER_ALPHA: f32 = 0.07;
pub const TOGGLE_PRESS_ALPHA: f32 = 0.13;

/// How long the highlight takes to come and to go, in seconds.
pub const TOGGLE_HOVER_IN: f32 = 0.10;
pub const TOGGLE_HOVER_OUT: f32 = 0.15;

/// A pane opening: its duration in seconds and its curve, fitted to Finder's sidebar on macOS 26
/// (NSSplitView, frame by frame at 60 fps; #846): about 0.18 s, easing out.
pub const SLIDE_OPEN: (f32, Easing) = (0.18, Easing::cubic(0.10, 0.0, 0.70, 1.0));

/// A pane closing: about 0.19 s, easing in and out (#846).
pub const SLIDE_CLOSE: (f32, Easing) = (0.19, Easing::cubic(0.42, 0.0, 0.70, 1.0));

/// The curve a pane opens (`open`) or closes on.
pub fn slide(open: bool) -> Anim {
    let (secs, easing) = if open { SLIDE_OPEN } else { SLIDE_CLOSE };
    Curve::tween(secs, easing).into()
}

/// `width` for `side`, in its range: a width that isn't a number (or 0, unset) is the default.
/// With the window's width known (`window_w` > 0), a wider pane leaves the stage at least
/// [`STAGE_MIN`] beside `other_w`, the other pane's width (0 when hidden), but never below the
/// pane's own minimum.
pub fn clamp(side: Side, width: f32, window_w: f32, other_w: f32) -> f32 {
    let r = side.range();
    let w = if width.is_finite() && width > 0.0 { width.clamp(r.min, r.max) } else { r.default };
    if window_w > 0.0 { w.min(window_w - STAGE_MIN - other_w).max(r.min) } else { w }
}

/// The width `side` draws at (whether or not it shows).
pub fn width(s: &Settings, side: Side) -> f32 {
    clamp(side, side.pane(s).width, 0.0, 0.0)
}

/// What `side` takes of the window: its width, or 0 when hidden.
fn taken(s: &Settings, side: Side) -> f32 {
    if side.pane(s).visible { width(s, side) } else { 0.0 }
}

/// How much wider (or, negative, narrower) the panes make the window than the default layout
/// `fit_window` budgets: hidden or resized panes change the fitted window by as much.
pub fn chrome_delta(s: &Settings, inspector: bool) -> f32 {
    let inspector = if inspector { taken(s, Side::Inspector) - Side::Inspector.range().default } else { 0.0 };
    taken(s, Side::Sidebar) - Side::Sidebar.range().default + inspector
}

/// Brings loaded settings into range: pane widths; a file from before the sidebar's panes gets
/// its pane ([`crate::sidebar::migrate`]).
pub fn sanitize(s: &mut Settings) {
    for side in [Side::Sidebar, Side::Inspector] {
        let pane = side.pane_mut(s);
        pane.width = if pane.width.is_finite() && pane.width > 0.0 { clamp(side, pane.width, 0.0, 0.0) } else { 0.0 };
    }
    crate::sidebar::migrate(s);
}

/// What made a pane show or hide, or the panel change mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// ⌘⌥S, ⌘⌥I or ⌘⌥R.
    Key,
    /// A toolbar button, or the panel's gauge button.
    Button,
    /// The View menu.
    Menu,
    /// The settings file, at start.
    Restore,
    /// The window got too narrow for the pane.
    Narrow,
    /// The window has room for it again.
    Room,
    /// The admission sheet's "Why?".
    Admission,
}

impl Cause {
    pub fn as_str(self) -> &'static str {
        match self {
            Cause::Key => "key",
            Cause::Button => "button",
            Cause::Menu => "menu",
            Cause::Restore => "restore",
            Cause::Narrow => "narrow",
            Cause::Room => "room",
            Cause::Admission => "admission",
        }
    }
}

/// What changed: a pane, or the device list's mode (resource mode, #701).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Sidebar,
    Inspector,
    Resources,
}

impl Target {
    fn name(self) -> &'static str {
        match self {
            Target::Sidebar => "device list",
            Target::Inspector => "panel",
            Target::Resources => "resource mode",
        }
    }
}

impl From<Side> for Target {
    fn from(side: Side) -> Target {
        match side {
            Side::Sidebar => Target::Sidebar,
            Side::Inspector => Target::Inspector,
        }
    }
}

/// One logged change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub target: Target,
    pub shown: bool,
    pub cause: Cause,
}

impl std::fmt::Display for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let verb = match (self.target, self.shown) {
            (Target::Resources, true) => "on",
            (Target::Resources, false) => "off",
            (_, true) => "shown",
            (_, false) => "hidden",
        };
        write!(f, "{} {verb} ({})", self.target.name(), self.cause.as_str())
    }
}

/// Changes [`Panes::changes`] keeps, newest last.
const KEPT_CHANGES: usize = 64;

/// Which panes the window is too narrow for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Collapsed {
    pub sidebar: bool,
    pub inspector: bool,
}

impl Collapsed {
    fn of(self, side: Side) -> bool {
        match side {
            Side::Sidebar => self.sidebar,
            Side::Inspector => self.inspector,
        }
    }
}

/// The window's own state for the panes, which isn't saved.
#[derive(Debug, Default)]
pub struct Panes {
    /// The window's width in points, as the view last read it (`Cx::window_size`,
    /// anomalyco/rune#3092; 0 before the first view): set by [`size_to`] as the view starts, so a
    /// view's first pass at a new width lays out for it, and read by handlers and the poll.
    pub window_w: Cell<f32>,
    /// The stage toolbar's width in points, as last laid out (0 before the first layout): what the
    /// layout leaves it between the stage's padding and the toggles docked there.
    pub toolbar_w: f32,
    /// Chosen panes the window is too narrow for right now ([`size_to`]): back once there's room.
    pub collapsed: Cell<Collapsed>,
    /// The collapse [`fit`] last logged, so the log follows what the view drew.
    noted: Collapsed,
    /// The last changes, newest last; each is also on stderr.
    pub changes: Vec<Change>,
    /// What the View menu said when it was last titled: each [`ViewItem::ALL`]'s `on`.
    pub menu: Option<Vec<bool>>,
    /// The window opened at its saved size for this device: its first fit keeps that size.
    pub keep_window: Option<String>,
    /// The window opened at a saved position: the first live poll checks it's on a display.
    pub check_position: Option<(i32, i32)>,
    /// The stage toolbar's overflow menu is open (`crate::view`'s toolbar).
    pub toolbar_menu: bool,
    /// The in-window menu bar on Windows (#2018, [`crate::menubar`]).
    pub bar: crate::menubar::Bar,
}

/// Starts the window from `store`: the selected device (unless `SIMEE_DEVICE` chose one), the
/// sidebar's pane (#662: nothing ever opens in the canvas), and where the window opened.
pub fn restore(s: &mut State, mut store: Store) {
    sanitize(&mut store.current);
    let c = &store.current;
    if let Err(why) = c.apply_emu_ports() {
        dlog!("simee: {why}");
    }
    crate::android::set_gpu_metal(c.android_gpu_metal);
    // What the saved settings change from the defaults, so the next "it hid on its own" can
    // tell a restored pane from one hidden this run.
    let restored = [
        (Target::Sidebar, c.sidebar.visible, true),
        (Target::Inspector, c.inspector.visible, true),
        (Target::Resources, c.resources.visible, false),
    ];
    for (target, shown, default) in restored {
        if shown != default {
            note(&mut s.panes, Change { target, shown, cause: Cause::Restore });
        }
    }
    if s.selected.is_none() {
        s.selected = c.last_device.clone();
    }
    if let Some(frame) = c.window
        && store.persistent()
    {
        s.panes.keep_window = s.selected.clone().filter(|sel| c.last_device.as_ref() == Some(sel));
        s.panes.check_position = Some((frame.x, frame.y));
    }
    s.prefs = store;
}

/// Which of the panes `c` chooses can't fit a window `window_w` wide (0, not laid out yet, fits
/// both) beside the stage's [`STAGE_MIN`], even at their minimum widths: the inspector goes
/// first, then the list.
///
/// `rail` is the rail layout ([`crate::layouts::Layout::Rail`]): its [`RAIL_W`](crate::layouts::RAIL_W)
/// column takes room whenever the inspector isn't on screen (hidden, or collapsed here), so the
/// list gives way for it.
pub fn collapse(c: &Settings, window_w: f32, rail: bool) -> Collapsed {
    if window_w <= 0.0 {
        return Collapsed::default();
    }
    let room = window_w - STAGE_MIN;
    let (s_min, i_min) = (Side::Sidebar.range().min, Side::Inspector.range().min);
    let sidebar_min = if c.sidebar.visible { s_min } else { 0.0 };
    let inspector = c.inspector.visible && sidebar_min + i_min > room;
    // The inspector off screen, by choice or for room, is where the rail stands.
    let rail_w = if rail && (inspector || !c.inspector.visible) && rail_fits(window_w) { crate::layouts::RAIL_W } else { 0.0 };
    Collapsed { sidebar: c.sidebar.visible && s_min > room - rail_w, inspector }
}

/// Whether the rail's column fits a window `window_w` wide beside the stage's [`STAGE_MIN`] (0, not
/// laid out yet, fits). In a window too narrow for it the rail isn't drawn: the stage comes first.
pub fn rail_fits(window_w: f32) -> bool {
    window_w <= 0.0 || window_w - STAGE_MIN >= crate::layouts::RAIL_W
}

/// Whether the rail layout's column is on screen: the inspector isn't, and the window has room.
pub fn rail_shown(s: &State) -> bool {
    s.layout == crate::layouts::Layout::Rail && !s.presenting && !shown(s, Side::Inspector) && rail_fits(s.panes.window_w.get())
}

/// Whether `side` is on screen: chosen, and with room for it.
pub fn shown(s: &State, side: Side) -> bool {
    !s.presenting && side.pane(&s.prefs.current).visible && !s.panes.collapsed.get().of(side)
}

/// The width `side` draws at now: its own, narrower while the window is (never under its
/// minimum), so the stage keeps [`STAGE_MIN`]. The list keeps its width first; the inspector
/// gives way. Nothing saved changes: a wider window gives the panes their widths back.
pub fn shown_width(s: &State, side: Side) -> f32 {
    let c = &s.prefs.current;
    let window_w = s.panes.window_w.get();
    let w = if window_w > 0.0 && rail_shown(s) { window_w - crate::layouts::RAIL_W } else { window_w };
    let inspector_min = if shown(s, Side::Inspector) { Side::Inspector.range().min } else { 0.0 };
    let sidebar = clamp(Side::Sidebar, c.sidebar.width, w, inspector_min);
    match side {
        Side::Sidebar => sidebar,
        Side::Inspector => clamp(Side::Inspector, c.inspector.width, w, if shown(s, Side::Sidebar) { sidebar } else { 0.0 }),
    }
}

/// The window is `window_w` wide (the view's `Cx::window_size`, read before anything is laid
/// out): brings [`Panes::window_w`] and [`Panes::collapsed`] up to date with it and the panes
/// chosen, so the same pass lays out for that width (#1364).
pub fn size_to(s: &State, window_w: f32) {
    s.panes.window_w.set(window_w);
    refit(s);
}

/// Brings [`Panes::collapsed`] up to date with the width last read and the panes chosen.
fn refit(s: &State) -> Collapsed {
    let now = collapse(&s.prefs.current, s.panes.window_w.get(), s.layout == crate::layouts::Layout::Rail);
    s.panes.collapsed.set(now);
    now
}

/// [`refit`], and logs each chosen pane the window collapses for room or has room for again
/// since the last log. Every poll and every change of the panes chosen.
pub fn fit(s: &mut State) {
    let (was, now) = (s.panes.noted, refit(s));
    if now == was {
        return;
    }
    s.panes.noted = now;
    for side in [Side::Sidebar, Side::Inspector] {
        // A pane hidden by hand neither comes back with room nor is hidden again without it.
        if now.of(side) != was.of(side) && side.pane(&s.prefs.current).visible {
            let cause = if now.of(side) { Cause::Narrow } else { Cause::Room };
            note(&mut s.panes, Change { target: side.into(), shown: !now.of(side), cause });
        }
    }
}

/// What the stage says while the window is too narrow for a chosen pane.
pub fn narrow_note(s: &State) -> Option<&'static str> {
    let c = s.panes.collapsed.get();
    match (c.sidebar, c.inspector) {
        (true, true) => Some("The window is too narrow for the device list and the panel: widen it to bring them back"),
        (true, false) => Some("The window is too narrow for the device list: widen it to bring it back"),
        (false, true) => Some("The window is too narrow for the panel: widen it to bring it back"),
        (false, false) => None,
    }
}

/// The window's layout (#607): the sidebar with its handle, the stage, and the inspector with its
/// handle, side by side, each running the window's full height, each pane at its width or left
/// out while hidden (or collapsed for room). There is no title bar: each column has its own top
/// area ([`sidebar_bar`], [`stage_bar`], [`inspector_bar`]).
///
/// A pane comes and goes by sliding (#846): it moves out through its outer edge and in from it
/// ([`Transition::move_edge`]), while the stage and everything in it ease to their new places on
/// the same curve ([`slide_commit`]), so the pane's inner edge and the stage's stay together and
/// the screen moves with the stage rather than on springs of its own. Under Reduce Motion
/// (`reduce_motion`, `Cx::is_reduced_motion`) a pane comes and goes at once, with no slide and no
/// fade. The toggles are pinned over the top areas after the columns, so they paint over them
/// and stay put while the columns move, and under every sheet, menu and palette the view adds
/// after this row ([`toggles`]). `leading` is what the traffic lights take
/// (`Cx::titlebar_inset`).
pub fn layout(s: &State, t: Theme, leading: f32, reduce_motion: bool, sidebar: El, stage: El, platform: El) -> El {
    let mut root = row().key("window").w_full().h_full().fill(t.bg);
    let motion = |e: El, edge: Edge| {
        if reduce_motion {
            // No motion, and Reduce Motion doesn't stretch it into a fade: the pane unmounts at once.
            e.transition(Transition::none())
        } else {
            // The pane slides out whole, as Finder's does: it fades only over its last 1%.
            e.transition(Transition::move_edge(edge).fade_last(0.01)).transition_motion(slide(true), slide(false))
        }
    };
    if shown(s, Side::Sidebar) {
        let w = shown_width(s, Side::Sidebar);
        let pane = sidebar.w(w).min_w(w).child(handle(Side::Sidebar, t).pin(None, Some(0.0), Some(-HANDLE / 2.0), Some(0.0)));
        root = root.child(motion(pane, Edge::Leading));
    }
    root = root.child(stage.key("stage").h_full());
    if shown(s, Side::Inspector) {
        let w = shown_width(s, Side::Inspector);
        // The panel runs to the window's top edge, its toggle at the top-right over its first
        // [`title_h`] points (#601).
        let panel = platform.pt(title_h()).child(inspector_bar().pin(Some(0.0), Some(0.0), Some(0.0), None));
        let pane = panel.w(w).min_w(w).child(handle(Side::Inspector, t).pin(Some(-HANDLE / 2.0), Some(0.0), None, Some(0.0)));
        root = root.child(motion(pane, Edge::Trailing));
    }
    // Presenting, no toggle floats over the canvas (#842).
    if s.presenting { root } else { root.children(toggles(s, t, leading)) }
}

/// Whether the latest pane change made by hand opened one: the window eases on the opening curve
/// then, else on the closing one. A pane [`fit`] collapses or restores alongside it (`Narrow`,
/// `Room`) follows: the stage moves with the pane that was asked for.
fn opening(s: &State) -> bool {
    let chosen = s.panes.changes.iter().rev().find(|c| c.target != Target::Resources && !matches!(c.cause, Cause::Narrow | Cause::Room));
    chosen.or(s.panes.changes.last()).is_none_or(|c| c.shown)
}

/// Lays out a commit that showed or hid a pane on the slide's curve ([`slide`]) instead of each
/// element's own spring, so the stage, its toolbar and the screen all move with the pane (#846).
pub fn slide_commit(s: &State, tx: &mut Tx) {
    tx.motion_curve(slide(opening(s)));
}

/// Which of the list and the panel are on screen.
fn on_screen(s: &State) -> [bool; 2] {
    [shown(s, Side::Sidebar), shown(s, Side::Inspector)]
}

/// Runs `act` and, when it showed or hid the list or the panel, slides the commit
/// ([`slide_commit`]). Every way to show or hide a pane (its toggle, the View menu and its
/// shortcuts, the list's Resources item, the palette, a queued [`crate::Action::Pane`]) goes
/// through here, so the pane and the stage always move together.
pub fn sliding<R>(s: &mut State, tx: &mut Tx, act: impl FnOnce(&mut State) -> R) -> R {
    let before = on_screen(s);
    let out = act(s);
    if on_screen(s) != before {
        slide_commit(s, tx);
    }
    out
}

/// The two toggles, pinned to the window's top corners where their slots are ([`toggle_slot`]):
/// the list's just past the traffic lights, the panel's [`TOGGLE_INSET`] from the right edge.
/// They come after the columns in the tree and keep the default paint order, so the columns
/// can't cover them and a modal's scrim, which comes later still, dims them (#846). The list's
/// is still the first Tab stop, as it was in the list's top area.
fn toggles(s: &State, t: Theme, leading: f32) -> [El; 2] {
    let top = Some((title_h() - TOGGLE_SIZE.1) / 2.0);
    let list = pane_toggle(s, Side::Sidebar, t).pin(Some(leading.max(0.0) + TOGGLE_INSET), top, None, None).tab_index(1);
    let panel = pane_toggle(s, Side::Inspector, t).pin(None, top, Some(trailing_inset()), None);
    [list, panel]
}

/// The room a top area keeps for `side`'s toggle, which is pinned over it ([`toggles`]): the
/// toolbar and the list's own buttons lay out around it, and it is no blank part to drag.
fn toggle_slot(side: Side) -> El {
    let key = match side {
        Side::Sidebar => "sidebar-toggle-slot",
        Side::Inspector => "inspector-toggle-slot",
    };
    el().key(key).w(TOGGLE_SIZE.0).min_w(TOGGLE_SIZE.0).h(TOGGLE_SIZE.1)
}

/// A pane's tone: the list and the panel sit a step off the stage's background, so the columns
/// read apart with only a hairline between them (#607).
pub fn pane_fill(t: Theme) -> rune::Color {
    t.card
}

/// A column's top area: [`title_h`] tall, moving the window from its empty parts.
fn top_bar(key: &str) -> El {
    drag_band(row().key(key.to_owned()).h(title_h()).min_h(title_h()).gap(8.0).center_y())
}

/// The list's top area (#601): its toggle beside the traffic lights (`leading` is what they take,
/// `Cx::titlebar_inset`), then whatever the list adds at its end.
pub fn sidebar_bar(leading: f32) -> El {
    top_bar("sidebar-bar").w_full().pl(leading.max(0.0) + TOGGLE_INSET).pr(12.0).child(toggle_slot(Side::Sidebar)).child(el().grow(1.0))
}

/// What the right end of the top areas keeps clear: [`TOGGLE_INSET`], past Windows' caption
/// buttons as the window reports them (#2017, `crate::window_frame::trailing`; none on macOS and
/// Linux).
fn trailing_inset() -> f32 {
    crate::window_frame::trailing() + TOGGLE_INSET
}

/// The panel's top area (#601): its toggle at the top-right, left of Windows' caption buttons.
pub fn inspector_bar() -> El {
    top_bar("inspector-bar").pl(12.0).pr(trailing_inset()).child(el().grow(1.0)).child(toggle_slot(Side::Inspector))
}

/// The stage's top area (#601, #607): its toolbar (`controls`) floating on the stage's own
/// background, with no border under it. A closed pane's toggle docks here, at the stage's edge:
/// the list's after the traffic lights, the panel's at the top-right, each where it sits while
/// its pane is open. Neither can be pushed off: the toolbar's room is what's left between them
/// (the `controls` row's own width, which the toolbar reads back from the layout).
pub fn stage_bar(s: &State, leading: f32, controls: El) -> El {
    let (left, right) = (shown(s, Side::Sidebar), shown(s, Side::Inspector));
    let pl = if left { 16.0 } else { leading.max(0.0) + TOGGLE_INSET };
    let mut bar = top_bar("stage-bar").w_full().pl(pl).pr(if right { 16.0 } else { trailing_inset() });
    if !left {
        bar = bar.child(toggle_slot(Side::Sidebar));
    }
    // Windows' menu bar at the band's leading end (#2018; none on macOS and Linux).
    bar = bar.children(crate::menubar::band(s));
    bar = bar.child(controls.grow(1.0).min_w(0.0));
    if !right {
        bar = bar.child(toggle_slot(Side::Inspector));
    }
    bar
}

/// Marks a top area as moving (and zooming) the window where simee draws the title band: macOS,
/// whose content runs under a transparent titlebar with its own drag off ([`CHROME`]), and
/// Windows, where Rune answers these areas as `HTCAPTION` (a press drags, a double click
/// maximizes, a right click opens the window menu; #2017). Linux keeps its native frame's
/// caption, so its top areas are plain rows.
pub fn drag_band(band: El) -> El {
    if crate::window_frame::draws_band(crate::window_frame::host()) { band.window_drag() } else { band }
}

/// Test support (#627): a top area `bar` of `rt` spans the window's top, from y = 0, [`title_h`]
/// tall; where simee draws the title band (macOS, Windows) a press on its blank part (no control
/// of its own there) drags the window, and a second one zooms it. On Linux the native frame's
/// caption does both and the bar is a plain row.
#[cfg(test)]
pub(crate) fn assert_top_area_moves_window<S>(rt: &mut rune::Runtime<S>, bar: &str) {
    let (x, y) = top_area_blank_point(rt, bar);
    assert_point_moves_window(rt, bar, (x, y));
}

/// Test support (#2017): where simee draws the title band (macOS, Windows), a press at `(x, y)` of
/// `rt` (in the band `bar`, named for the messages) drags the window and a second one zooms it; on
/// Linux the native frame's caption does both, and a press there asks nothing of the window.
#[cfg(test)]
pub(crate) fn assert_point_moves_window<S>(rt: &mut rune::Runtime<S>, bar: &str, (x, y): (f32, f32)) {
    if !crate::window_frame::draws_band(crate::window_frame::host()) {
        rt.pointer_down(x, y);
        assert_eq!(rt.take_titlebar_action(), None, "{bar}: the native frame moves the window");
        rt.pointer_up(x, y);
        return;
    }
    {
        use rune::TitlebarAction;
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        // A Linux build's Rune holds the drag until the pointer moves 8 pt (GTK's drag
        // threshold, `DEFER_MOUSE_DRAG`): the compositor's move grab would swallow a double
        // click's second press. macOS and Windows drag on the press itself.
        if cfg!(all(unix, not(target_os = "macos"))) {
            assert_eq!(rt.take_titlebar_action(), None, "{bar}: a press alone waits for motion on Linux");
            rt.pointer_move(x + 8.0, y);
        }
        assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag), "{bar}: a press drags");
        rt.pointer_up(x, y);
        rt.pointer_down(x, y);
        assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick), "{bar}: a double press zooms");
        rt.pointer_up(x, y);
    }
}

/// Test support: the blank point of a top area `bar` nearest its middle, checking that the bar
/// spans the window's top, from y = 0, [`title_h`] tall.
#[cfg(test)]
pub(crate) fn top_area_blank_point<S>(rt: &rune::Runtime<S>, bar: &str) -> (f32, f32) {
    let all = rt.elements();
    let i = all.iter().position(|e| e.key.as_deref() == Some(bar)).unwrap_or_else(|| panic!("{bar} is on screen"));
    let r = all[i].rect;
    assert_eq!((r[1], r[3]), (0.0, title_h()), "{bar}: from the window's top edge, a top area tall: {r:?}");
    let y = title_h() / 2.0;
    // Anything with a role that sits within the bar (its controls, however deep) is not blank.
    let within = |c: [f32; 4]| c[0] >= r[0] - 0.5 && c[0] + c[2] <= r[0] + r[2] + 0.5 && c[1] + c[3] <= r[1] + r[3] + 0.5;
    let controls: Vec<[f32; 4]> =
        all.iter().enumerate().filter(|(j, e)| *j != i && !e.role.is_empty() && within(e.rect)).map(|(_, e)| e.rect).collect();
    // The blank point nearest the middle: a pane's resize handle takes the strip on its edge.
    let middle = r[0] + r[2] / 2.0;
    let x = (r[0] as i32..(r[0] + r[2]) as i32)
        .map(|x| x as f32 + 0.5)
        .filter(|&x| controls.iter().all(|c| x < c[0] - 4.0 || x > c[0] + c[2] + 4.0))
        .min_by(|a, b| (a - middle).abs().total_cmp(&(b - middle).abs()))
        .unwrap_or_else(|| panic!("{bar} has a blank part"));
    (x, y)
}

/// A pane's drag handle: a strip on its inner edge. Dragging sets the width (canceling puts it
/// back); a double-click puts the default back.
/// Its middle is the hairline between the pane and the stage (#607): the only line between
/// columns, a vertical one.
fn handle(side: Side, t: Theme) -> El {
    let label = match side {
        Side::Sidebar => "Resize the device list",
        Side::Inspector => "Resize the panel",
    };
    let line = el().key(side.divider_key()).w(1.0).h_full().fill(t.separator);
    row().key(side.handle_key()).role("separator").label(label).w(HANDLE).h_full().center().child(line).cursor(Cursor::ResizeEw).on_drag(
        move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Down {
                // From the width it draws at, which a narrow window may have squeezed.
                d.data = shown_width(s, side);
                if d.clicks == 2 {
                    side.pane_mut(&mut s.prefs.current).width = 0.0;
                }
                return;
            }
            let travel = if side == Side::Sidebar { d.dx } else { -d.dx };
            let want = if d.cancelled() { d.data } else { d.data + travel };
            let other = if shown(s, side.other()) { shown_width(s, side.other()) } else { 0.0 };
            side.pane_mut(&mut s.prefs.current).width = clamp(side, want, s.panes.window_w.get(), other);
            tx.request_poll();
        },
    )
}

/// Logs `change`: on stderr, the app's log (not in tests), and in [`Panes::changes`].
pub fn note(p: &mut Panes, change: Change) {
    if !cfg!(test) {
        dlog!("simee-desktop: panes: {change}");
    }
    p.changes.push(change);
    if p.changes.len() > KEPT_CHANGES {
        p.changes.remove(0);
    }
}

/// Shows or hides `target` for `cause`, and logs it when that changes anything. Returns whether
/// it did.
pub fn set(s: &mut State, target: Target, visible: bool, cause: Cause) -> bool {
    let c = &mut s.prefs.current;
    let field = match target {
        Target::Sidebar => &mut c.sidebar.visible,
        Target::Inspector => &mut c.inspector.visible,
        // A mode of the device list (#701).
        Target::Resources => &mut c.resources.visible,
    };
    if *field == visible {
        return false;
    }
    *field = visible;
    note(&mut s.panes, Change { target, shown: visible, cause });
    fit(s);
    true
}

/// Hides `side` when it's on screen, else shows it, for `cause`. A pane the window is too narrow
/// for stays chosen, and the status line says why it doesn't show.
pub fn toggle(s: &mut State, side: Side, cause: Cause) {
    if shown(s, side) {
        set(s, side.into(), false, cause);
    } else {
        show(s, side, cause);
    }
}

/// Shows `side` for `cause`; while the window is too narrow for it, the status line says so.
pub fn show(s: &mut State, side: Side, cause: Cause) {
    set(s, side.into(), true, cause);
    if s.panes.collapsed.get().of(side) {
        s.status = narrow_note(s).map(str::to_owned);
    }
}

/// ⌘⌥S shows or hides the sidebar, ⌘⌥I the inspector, ⌘⌥R the sidebar's resource mode, ⌘⌥F the
/// framerate HUD, ⌘⌥T the tabs layout; ⌘⌥L and ⌘⌥N pick the sidebar's Logs and Network panes.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if crate::menubar::on_key(s, k, tx) || windows_key(s, k, tx) {
        return true;
    }
    let Some(item) = ViewItem::for_key(k) else { return false };
    sliding(s, tx, |s| item.perform(s, Cause::Key));
    focus_when_presenting(s, tx);
    tx.request_poll();
    true
}

/// Windows' own conventions (#2015), which macOS answers natively or not at all: F11 toggles
/// full screen; F1 opens the documentation; Ctrl+Tab and Ctrl+Shift+Tab step through the tabs layout's tabs.
fn windows_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    use crate::shortcut_label::{host, matches};
    if host() != crate::host_terms::Host::Windows {
        return false;
    }
    if matches("f11", k) {
        tx.toggle_full_screen();
        return true;
    }
    if matches("f1", k) {
        crate::menubar::open_docs(s, tx);
        tx.request_poll();
        return true;
    }
    let step = if matches("mod+tab", k) {
        1
    } else if matches("mod+shift+tab", k) {
        -1
    } else {
        return false;
    };
    if s.layout != crate::layouts::Layout::Tabs {
        return false;
    }
    let tabs = crate::tabs::tabs(s);
    if tabs.is_empty() {
        return true;
    }
    let at = tabs.iter().position(|t| s.prefs.current.open_tab.as_deref() == Some(t.id.as_str())).unwrap_or(0);
    let next = (at as isize + step).rem_euclid(tabs.len() as isize) as usize;
    crate::tabs::open(s, &tabs[next].id);
    tx.request_poll();
    true
}

/// The band above a presenting window's device, points, where the traffic lights are drawn: Rune can
/// hide them at run time (`Titlebar::controls`), which would let it go (#842).
pub const PRESENT_BAND: f32 = 28.0;

/// Presenting, the device's screen takes the keyboard, so typing goes to the device straight away
/// (#842).
fn focus_when_presenting(s: &State, tx: &mut Tx) {
    if s.presenting {
        tx.focus("device-screen", true);
    }
}

/// The View menu's items, which the shortcuts and the toolbar's buttons also do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewItem {
    /// ⌘⌥S.
    Sidebar,
    /// ⌘⌥I.
    Inspector,
    /// ⌘⌥R: resource mode, in the device list (#701).
    Resources,
    /// ⌘⌥L, ⌘⌥N: the sidebar's Logs and Network panes (#662).
    Data(PaneId),
    /// ⌘⌥F: the framerate HUD over the stage (#667, [`crate::hud`]).
    FrameRate,
    /// ⌘⌥T: the tabs layout, or back to the rail (#1352, [`crate::layouts::toggle_tabs`]).
    TabsLayout,
    /// ⌘⌥P: presentation mode, the device's canvas alone (#842, [`crate::presentation`]).
    Presentation,
}

impl ViewItem {
    pub const ALL: [ViewItem; 8] = [
        ViewItem::Sidebar,
        ViewItem::Inspector,
        ViewItem::Resources,
        ViewItem::Data(PaneId::Logs),
        ViewItem::Data(PaneId::Network),
        ViewItem::FrameRate,
        ViewItem::TabsLayout,
        ViewItem::Presentation,
    ];

    /// Its shortcut as the host writes it: "⌘⌥S", "Ctrl+Shift+S" on Windows.
    pub fn shortcut(self) -> String {
        let h = crate::shortcut_label::shown();
        crate::shortcut_label::label_on(h, &self.chord_on(h))
    }

    /// Its chord in Rune's spelling: ⌘⌥ and its letter on macOS, Ctrl+Shift and its Windows
    /// letter on Windows (#2015: Ctrl+Alt is AltGr there).
    pub fn chord(self) -> String {
        self.chord_on(crate::shortcut_label::host())
    }

    /// [`ViewItem::chord`] as `h` spells it.
    pub fn chord_on(self, h: crate::host_terms::Host) -> String {
        crate::shortcut_label::view_toggle_on(h, self.key(), self.windows_key())
    }

    /// The letter of its Ctrl+Shift chord on Windows: macOS's, but Resources' is U, as
    /// Ctrl+Shift+R is Record.
    pub fn windows_key(self) -> char {
        match self {
            ViewItem::Resources => 'u',
            // Ctrl+Shift+P is the palette there.
            ViewItem::Presentation => 'm',
            other => other.key(),
        }
    }

    /// The key of its ⌘⌥ chord (macOS).
    pub fn key(self) -> char {
        match self {
            ViewItem::Sidebar => 's',
            ViewItem::Inspector => 'i',
            ViewItem::Resources => 'r',
            ViewItem::Data(v) => v.letter().unwrap_or('?'),
            ViewItem::FrameRate => 'f',
            ViewItem::TabsLayout => 't',
            ViewItem::Presentation => 'p',
        }
    }

    pub fn for_key(k: &KeyEvent) -> Option<ViewItem> {
        ViewItem::ALL.into_iter().find(|a| crate::shortcut_label::matches(&a.chord(), k))
    }

    pub fn id(self) -> &'static str {
        match self {
            ViewItem::Sidebar => "view-device-list",
            ViewItem::Inspector => "view-panel",
            ViewItem::Resources => "view-resources",
            ViewItem::Data(PaneId::Network) => "view-network",
            ViewItem::Data(_) => "view-logs",
            ViewItem::FrameRate => "view-frame-rate",
            ViewItem::TabsLayout => "view-tabs-layout",
            ViewItem::Presentation => "view-presentation",
        }
    }

    /// Whether what it shows is on screen: a pane shown, resource mode in a shown device list, a
    /// sidebar pane on screen.
    pub fn on(self, s: &State) -> bool {
        match self {
            ViewItem::Sidebar => shown(s, Side::Sidebar),
            ViewItem::Inspector => shown(s, Side::Inspector),
            ViewItem::Resources => shown(s, Side::Sidebar) && s.prefs.current.resources.visible,
            ViewItem::Data(v) => crate::sidebar::on_screen(s) == Some(v),
            ViewItem::FrameRate => s.prefs.current.frame_rate,
            ViewItem::TabsLayout => s.layout == crate::layouts::Layout::Tabs,
            ViewItem::Presentation => s.presenting,
        }
    }

    /// Its title as the window is now: Show or Hide for a pane; a view's item has a checkmark
    /// instead.
    pub fn title(self, s: &State) -> &'static str {
        match (self, self.on(s)) {
            (ViewItem::Sidebar, true) => "Hide Device List",
            (ViewItem::Sidebar, false) => "Show Device List",
            (ViewItem::Inspector, true) => "Hide Panel",
            (ViewItem::Inspector, false) => "Show Panel",
            (ViewItem::Resources, _) => "Resources",
            (ViewItem::Data(v), _) => v.name(),
            (ViewItem::FrameRate, _) => "Frame Rate",
            (ViewItem::TabsLayout, _) => "Tabs Layout",
            (ViewItem::Presentation, _) => "Presentation Mode",
        }
    }

    pub fn perform(self, s: &mut State, cause: Cause) {
        // A pane's shortcut while presenting leaves presentation first, so it never does nothing
        // (#842): the pane is on screen when it returns, shown if it was chosen.
        if s.presenting && matches!(self, ViewItem::Sidebar | ViewItem::Inspector | ViewItem::Resources | ViewItem::Data(_)) {
            s.presenting = false;
            if self.on(s) {
                return;
            }
        }
        match self {
            ViewItem::Sidebar => toggle(s, Side::Sidebar, cause),
            ViewItem::Inspector => toggle(s, Side::Inspector, cause),
            ViewItem::Resources => crate::resources::toggle(s, cause),
            ViewItem::Data(v) => crate::sidebar::select(s, v, cause),
            ViewItem::FrameRate => crate::hud::toggle_main(s),
            ViewItem::TabsLayout => crate::layouts::toggle_tabs(s),
            ViewItem::Presentation => s.presenting = !s.presenting,
        }
    }

    /// Picked in the View menu.
    pub fn pick(self, s: &mut State, tx: &mut Tx) {
        sliding(s, tx, |s| self.perform(s, Cause::Menu));
        focus_when_presenting(s, tx);
        tx.request_poll();
    }
}

/// One of the menu bar's own items, as data (#1557): what it says, where it goes and what it does.
/// The menus are built from these on every host, so their tests run everywhere; installing them
/// ([`sync_menu`], the pop-out's `set_menu`) is macOS's, and Windows draws the main window's in its
/// title band from the same entries ([`crate::menubar`], #2018). Rune's native Win32 menu bar
/// (anomalyco/rune#3168) attaches only to standard-frame windows, and every simee window on
/// Windows draws Rune's titlebar (#2017), so nothing is installed there (#1365).
#[derive(Clone, Debug)]
pub struct MenuEntry<S> {
    pub id: &'static str,
    pub title: String,
    /// Its top-level menu: `Some("View")`, or `None` for the app menu (after About).
    pub menu: Option<&'static str>,
    /// Its key equivalent as Rune parses it: "mod+alt+s"; empty for none.
    pub shortcut: String,
    pub checked: bool,
    pub action: fn(&mut S, &mut Tx),
}

impl<S> MenuEntry<S> {
    /// Rune's item for it. Its shortcut goes to the window's keys first
    /// ([`rune::MenuItem::keys_first`]), so a press is logged as a key and a click in the menu as
    /// the menu.
    #[cfg_attr(not(any(target_os = "macos", test)), expect(dead_code, reason = "only macOS has a menu bar to install it in"))]
    pub fn item(&self) -> rune::MenuItem<S> {
        let mut item = rune::MenuItem::new(self.title.clone(), self.action).id(self.id).checked(self.checked);
        if !self.shortcut.is_empty() {
            let shortcut = self.shortcut.parse().unwrap_or_else(|e| panic!("{}: shortcut {:?}: {e:?}", self.id, self.shortcut));
            item = item.key_equivalent(shortcut).keys_first();
        }
        match self.menu {
            Some(menu) => item.menu(menu),
            None => item,
        }
    }
}

/// The View menu, titled for the window as it is: macOS's menu bar, and Windows' in-window bar
/// ([`crate::menubar`], #2018).
#[cfg_attr(not(any(target_os = "macos", test)), expect(dead_code, reason = "only macOS installs the menu from the build host's spellings"))]
pub fn menu(s: &State) -> Vec<MenuEntry<State>> {
    menu_on(s, crate::shortcut_label::host())
}

/// [`menu`] with the shortcuts `h` spells, for the bar drawn for `h`.
pub fn menu_on(s: &State, h: crate::host_terms::Host) -> Vec<MenuEntry<State>> {
    let item = |a: ViewItem, action: fn(&mut State, &mut Tx)| MenuEntry {
        id: a.id(),
        title: a.title(s).to_owned(),
        menu: Some("View"),
        shortcut: a.chord_on(h),
        checked: matches!(a, ViewItem::Resources | ViewItem::Data(_) | ViewItem::FrameRate | ViewItem::TabsLayout | ViewItem::Presentation)
            && a.on(s),
        action,
    };
    vec![
        item(ViewItem::Sidebar, |s, tx| ViewItem::Sidebar.pick(s, tx)),
        item(ViewItem::Inspector, |s, tx| ViewItem::Inspector.pick(s, tx)),
        item(ViewItem::Resources, |s, tx| ViewItem::Resources.pick(s, tx)),
        item(ViewItem::Data(PaneId::Logs), |s, tx| ViewItem::Data(PaneId::Logs).pick(s, tx)),
        item(ViewItem::Data(PaneId::Network), |s, tx| ViewItem::Data(PaneId::Network).pick(s, tx)),
        item(ViewItem::FrameRate, |s, tx| ViewItem::FrameRate.pick(s, tx)),
        item(ViewItem::TabsLayout, |s, tx| ViewItem::TabsLayout.pick(s, tx)),
        item(ViewItem::Presentation, |s, tx| ViewItem::Presentation.pick(s, tx)),
    ]
}

/// The app menu's own items: Settings…, after About, where macOS apps put it (#1370). Rune's
/// `set_menu` replaces every custom item, so [`sync_menu`] installs these with the View menu.
#[cfg_attr(not(any(target_os = "macos", test)), expect(dead_code, reason = "only macOS installs the menu from the build host's spellings"))]
pub fn app_menu() -> Vec<MenuEntry<State>> {
    app_menu_on(crate::shortcut_label::host())
}

/// [`app_menu`] with the shortcut `h` spells.
pub fn app_menu_on(h: crate::host_terms::Host) -> Vec<MenuEntry<State>> {
    vec![MenuEntry {
        id: "app-settings",
        title: format!("{}…", crate::settings_window::TITLE),
        menu: None,
        shortcut: crate::shortcut_label::SETTINGS.spelling_on(h).to_owned(),
        checked: false,
        action: crate::settings_window::open,
    }]
}

#[cfg(target_os = "macos")]
thread_local! {
    /// The main window's app, to retitle its View menu (on the UI thread, where `poll` runs).
    static APP: RefCell<Option<rune::AppHandle<State>>> = const { RefCell::new(None) };
}

/// Keeps the main window's app for its View menu.
#[cfg(target_os = "macos")]
pub fn remember_app(handle: rune::AppHandle<State>) {
    APP.with(|cell| *cell.borrow_mut() = Some(handle));
}

/// The toggle for `side` (macOS's sidebar.left and sidebar.right), checked while its pane is on
/// screen; its tooltip says what a press does and the shortcut, as macOS's does ("Hide Device
/// List ⌘⌥S"). It sits over its pane's top area while the pane shows and over the stage's edge
/// while it doesn't ([`toggles`]).
pub fn pane_toggle(s: &State, side: Side, t: Theme) -> El {
    let (key, glyph, item) = match side {
        Side::Sidebar => ("sidebar-toggle", &crate::icons::SIDEBAR_LEFT, ViewItem::Sidebar),
        Side::Inspector => ("inspector-toggle", &crate::icons::SIDEBAR_RIGHT, ViewItem::Inspector),
    };
    glyph_toggle(key, glyph, item.title(s), &item.shortcut(), shown(s, side), t).on_press(move |s: &mut State, tx: &mut Tx| {
        sliding(s, tx, |s| toggle(s, side, Cause::Button));
    })
}

/// A sidebar toggle as macOS draws one (#846): a borderless glyph with no fill at rest or while
/// `on` (its pane open: the glyph and the tooltip say which), a faint neutral highlight under the
/// pointer and a stronger one while pressed, never the accent. Its tooltip is `title` with the
/// `shortcut` after it. A pop-out's sidebar toggle is one too.
pub fn glyph_toggle(key: &str, glyph: &'static rune::Icon, title: &str, shortcut: &str, on: bool, t: Theme) -> El {
    let mut b = row().key(key.to_owned()).role("button").label(title.to_owned()).help(title.to_owned());
    if !shortcut.is_empty() {
        b = b.help_keys([shortcut.to_owned()]);
    }
    b.checked(on)
        .w(TOGGLE_SIZE.0)
        .h(TOGGLE_SIZE.1)
        .center()
        .radius(TOGGLE_RADIUS)
        .fill(Color::TRANSPARENT)
        .hover_fill(toggle_highlight(t, false))
        .press_fill(toggle_highlight(t, true))
        .hover_motion(Curve::tween(TOGGLE_HOVER_IN, Easing::EASE_OUT), Curve::tween(TOGGLE_HOVER_OUT, Easing::EASE_OUT))
        .child(rune::icon(glyph, 15.0).color(t.text))
}

/// The toggle's highlight in theme `t`: under the pointer, or (`pressed`) while held.
pub fn toggle_highlight(t: Theme, pressed: bool) -> Color {
    t.text.alpha(if pressed { TOGGLE_PRESS_ALPHA } else { TOGGLE_HOVER_ALPHA })
}

/// Retitles the View menu, and dims the Device menu's items, when what they say changed.
fn sync_menu(s: &mut State) {
    let host_app = crate::host_app::menu(s);
    let now: Vec<bool> = ViewItem::ALL.iter().map(|a| a.on(s)).chain(host_app.iter().map(|(_, why)| why.is_none())).collect();
    if s.panes.menu.as_ref() == Some(&now) {
        return;
    }
    s.panes.menu = Some(now);
    #[cfg(target_os = "macos")]
    APP.with(|cell| {
        if let Some(app) = cell.borrow().as_ref()
            && let Err(e) = app.set_menu(
                menu(s)
                    .iter()
                    .chain(&app_menu())
                    .chain([&crate::shortcuts::menu()])
                    .map(MenuEntry::item)
                    // The Device menu: both directions of Host App, dimmed when they can't be picked (#6472).
                    .chain(host_app.iter().map(|(e, why)| e.item().enabled(why.is_none()))),
            )
        {
            dlog!("simee-desktop: View menu: {e}");
        }
    });
}

/// Every poll: notes the selection, writes the settings once they've settled, and
/// checks a restored window landed on a display. Returns whether the window should redraw.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    fit(s);
    sync_menu(s);
    if s.selected_info().is_some() && s.prefs.current.last_device != s.selected {
        s.prefs.current.last_device = s.selected.clone();
    }
    if let Some(secs) = s.prefs.tick(t) {
        tx.wake_after(Duration::from_secs_f64(secs));
    }
    if let Some(w) = s.prefs.take_warning() {
        s.status = Some(w);
        changed = true;
    }
    if !s.offline {
        note_placement(t);
    }
    if !s.offline
        && let Some((x, y)) = s.panes.check_position.take()
    {
        let displays = rune::displays();
        if !displays.is_empty() && !displays.iter().any(|d| in_title_bar((x, y), d)) {
            tx.center_window();
        }
    }
    changed
}

/// Whether a window whose frame's top-left is at `(x, y)` has its title bar on `d`, so it can
/// be dragged from there.
pub fn in_title_bar((x, y): (i32, i32), d: &rune::Display) -> bool {
    let (px, py) = (x.saturating_add(80), y.saturating_add(10));
    let (dx, dy) = d.position;
    px >= dx && py >= dy && i64::from(px) < i64::from(dx) + i64::from(d.size.0) && i64::from(py) < i64::from(dy) + i64::from(d.size.1)
}

thread_local! {
    /// The window, for its frame as it closes (on the UI thread, where `placement` is read).
    static WINDOW: RefCell<Option<rune::WindowHandle>> = const { RefCell::new(None) };
    /// The window's frame as a poll last read it, and when: what closing saves when the window
    /// can no longer be read. On Windows it is already destroyed when `on_close` runs, and Rune's
    /// `placement` answers `None` for it (anomalyco/rune#3967, #2077).
    static LAST_PLACEMENT: std::cell::Cell<Option<(f64, rune::WindowPlacement)>> = const { std::cell::Cell::new(None) };
}

/// How often a poll rereads the window's frame for [`LAST_PLACEMENT`] (seconds).
const PLACEMENT_EVERY: f64 = 0.5;

/// Rereads the window's frame into [`LAST_PLACEMENT`] at most every [`PLACEMENT_EVERY`].
fn note_placement(t: f64) {
    if LAST_PLACEMENT.get().is_some_and(|(at, _)| t - at < PLACEMENT_EVERY) {
        return;
    }
    if let Some(p) = window_placement() {
        LAST_PLACEMENT.set(Some((t, p)));
    }
}

/// The frame closing saves: the window's own where it can still be read, else the last poll's
/// (see [`LAST_PLACEMENT`]).
fn closing_placement() -> Option<rune::WindowPlacement> {
    window_placement().or_else(|| LAST_PLACEMENT.get().map(|(_, p)| p))
}

/// `App::on_window`: keeps the window's handle.
pub fn remember_window(w: &rune::WindowHandle) {
    WINDOW.with(|cell| *cell.borrow_mut() = Some(w.clone()));
}

/// Where the main window is now: none before it exists or headless. Tests set it with
/// `set_test_placement`.
pub fn window_placement() -> Option<rune::WindowPlacement> {
    #[cfg(test)]
    if let Some(p) = TEST_PLACEMENT.with(|cell| *cell.borrow()) {
        return Some(p);
    }
    WINDOW.with(|cell| cell.borrow().as_ref().and_then(rune::WindowHandle::placement))
}

#[cfg(test)]
thread_local! {
    static TEST_PLACEMENT: RefCell<Option<rune::WindowPlacement>> = const { RefCell::new(None) };
}

/// A window of `points` (content) at 2x on a display of `display` physical pixels, for tests.
#[cfg(test)]
pub fn set_test_placement(points: Option<(f32, f32)>, display: (u32, u32)) {
    set_test_placement_in(points, display, None);
}

/// [`set_test_placement`] on a display whose usable area (below the menu bar, above the Dock) is
/// `work_area`, in physical pixels.
#[cfg(test)]
pub fn set_test_placement_in(points: Option<(f32, f32)>, display: (u32, u32), work_area: Option<((i32, i32), (u32, u32))>) {
    let p = points.map(|(w, h)| rune::WindowPlacement {
        position: (0, 0),
        content_position: (0, 0),
        content_size: ((w * 2.0).round() as u32, (h * 2.0).round() as u32),
        scale: 2.0,
        maximized: false,
        minimized: false,
        full_screen: false,
        restore: None,
        display: Some(((0, 0), display)),
        work_area,
    });
    TEST_PLACEMENT.with(|cell| *cell.borrow_mut() = p);
}

/// The frame to save from where the window is (`sim_core::window_place::capture`): the display it
/// is on and whether it is maximized or, on Windows, snapped, a maximized window as the frame it restores to.
/// None while minimized or full screen with no frame to return to.
pub fn frame_of(p: &rune::WindowPlacement) -> Option<WindowFrame> {
    window_place::capture(&crate::windows::observed(p), crate::shortcut_label::host() == crate::host_terms::Host::Windows)
        .map(WindowFrame::from_saved)
}

/// `App::on_close` and `App::on_quit`: notes the window's frame and writes the settings now.
pub fn on_close(s: &mut State, _: &mut Tx) {
    let placement = closing_placement();
    if let Some(frame) = placement.as_ref().and_then(frame_of) {
        s.prefs.current.window = Some(frame);
    }
    s.prefs.flush();
}

/// Opens the window where `store` says it was: its size (points) and its frame's position.
pub fn open_at<S>(spec: &mut rune::AppSpec<S>, store: &Store) -> Option<rune::WindowOptions> {
    let frame = store.current.window?;
    if !(frame.width.is_finite() && frame.height.is_finite() && frame.width > 0.0 && frame.height > 0.0) {
        return None;
    }
    let (min_w, min_h) = spec.min_size.unwrap_or((0.0, 0.0));
    spec.size = (frame.width.max(min_w), frame.height.max(min_h));
    Some(rune::WindowOptions::default().position((frame.x, frame.y)))
}

/// Headless scenes: the demo with its panes hidden or resized.
pub fn sidebar_hidden_scene(s: &mut State) {
    crate::demo(s);
    s.prefs.current.sidebar.visible = false;
}

pub fn inspector_hidden_scene(s: &mut State) {
    crate::demo(s);
    s.prefs.current.inspector.visible = false;
}

pub fn panes_hidden_scene(s: &mut State) {
    crate::demo(s);
    s.prefs.current.sidebar.visible = false;
    s.prefs.current.inspector.visible = false;
}

/// The toolbar's toggles: the list hidden by its button (the button stays at the stage's
/// leading edge to bring it back), and the panel hidden by its.
pub fn toggled_list_scene(s: &mut State) {
    crate::demo(s);
    toggle(s, Side::Sidebar, Cause::Button);
}

pub fn toggled_panel_scene(s: &mut State) {
    crate::demo(s);
    toggle(s, Side::Inspector, Cause::Button);
}

/// The panel with no device on screen (a shut-down device selected): still there, as it was.
pub fn panel_empty_scene(s: &mut State) {
    crate::demo(s);
    s.selected = Some("B2".into());
    s.offline_screen = false;
}

pub fn panes_wide_scene(s: &mut State) {
    crate::demo(s);
    s.prefs.current.sidebar.width = 340.0;
    s.prefs.current.inspector.width = 460.0;
}

/// The window's panes hidden, toggled, widened and empty.
pub static SCENES: &[crate::Scene] = &[
    ("inspector-hidden", inspector_hidden_scene),
    ("panel-empty", panel_empty_scene),
    ("panes-hidden", panes_hidden_scene),
    ("panes-wide", panes_wide_scene),
    ("sidebar-hidden", sidebar_hidden_scene),
    ("toggled-list", toggled_list_scene),
    ("toggled-panel", toggled_panel_scene),
];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    /// #2071, #2077: closing saves the window's live frame where it can be read, and the frame the
    /// last poll read once it can't (a destroyed window on Windows, whose `placement` is `None`).
    #[test]
    fn closing_saves_the_last_polled_frame_once_the_window_is_gone() {
        set_test_placement(Some((900.0, 700.0)), (2880, 1800));
        LAST_PLACEMENT.set(None);
        note_placement(10.0);
        let polled = LAST_PLACEMENT.get().map(|(_, p)| p.content_size);
        assert_eq!(polled, Some((1800, 1400)), "a poll notes the frame");
        set_test_placement(Some((500.0, 600.0)), (2880, 1800));
        note_placement(10.2);
        assert_eq!(LAST_PLACEMENT.get().map(|(_, p)| p.content_size), polled, "not reread within the interval");
        // The live frame wins while it can be read; once the window is gone, the poll's.
        assert_eq!(closing_placement().map(|p| p.content_size), Some((1000, 1200)));
        set_test_placement(None, (2880, 1800));
        assert_eq!(closing_placement().map(|p| p.content_size), polled);
        LAST_PLACEMENT.set(None);
    }

    fn runtime(scene: fn(&mut State)) -> Runtime<State> {
        runtime_with(scene, true)
    }

    /// `runtime`, in the rail layout (the default) instead of the bare panes.
    fn rail_runtime(scene: fn(&mut State)) -> Runtime<State> {
        runtime_in(scene, true, crate::layouts::Layout::Rail)
    }

    /// The window for `scene`, with the app's poll or (`polled` false: a scene the poll would
    /// change, as the admission sheet's demo device list) without it.
    fn runtime_with(scene: fn(&mut State), polled: bool) -> Runtime<State> {
        // Most tests are of the panes themselves; the rail layout (the default) adds its own column.
        runtime_in(scene, polled, crate::layouts::Layout::Panes)
    }

    fn runtime_in(scene: fn(&mut State), polled: bool, layout: crate::layouts::Layout) -> Runtime<State> {
        let mut s = crate::init();
        s.layout = layout;
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::admission::view, (1240.0, 870.0), Env::new(true, 2.0));
        if polled {
            rt.poll = Some(crate::poll);
        }
        rt.on_key = Some(crate::on_key);
        rt.frame(0.0);
        rt
    }

    fn target(rt: &Runtime<State>, key: &str) -> Option<[f32; 4]> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.target)
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..12 {
            rt.frame(1.0 / 12.0);
        }
    }

    fn cmd_alt(c: char) -> KeyEvent {
        KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, alt: true, ..Mods::default() } }
    }

    #[test]
    fn pane_widths_stay_in_range() {
        let r = Side::Sidebar.range();
        assert_eq!(clamp(Side::Sidebar, 100.0, 0.0, 0.0), r.min);
        assert_eq!(clamp(Side::Sidebar, 9_000.0, 0.0, 0.0), r.max);
        assert_eq!(clamp(Side::Sidebar, 300.0, 0.0, 0.0), 300.0);
        for odd in [0.0, -5.0, f32::NAN, f32::INFINITY] {
            assert_eq!(clamp(Side::Inspector, odd, 0.0, 0.0), Side::Inspector.range().default, "{odd}");
        }
        // The stage keeps STAGE_MIN beside the other pane...
        assert_eq!(clamp(Side::Inspector, 600.0, 1240.0, 240.0), 1240.0 - STAGE_MIN - 240.0);
        // ...but a pane never goes below its own minimum for it.
        assert_eq!(clamp(Side::Sidebar, 400.0, 1000.0, 600.0), r.min);
    }

    #[test]
    fn loaded_settings_are_brought_into_range() {
        let mut s = Settings::default();
        s.sidebar.width = 5_000.0;
        s.inspector.width = -3.0;
        s.last_tab = Some("bogus".into());
        sanitize(&mut s);
        assert_eq!(s.sidebar.width, Side::Sidebar.range().max);
        assert_eq!(s.inspector.width, 0.0, "the default");
        assert_eq!(s.pane, Some(PaneId::Tools), "an unknown section is the first pane");
        assert_eq!(width(&s, Side::Inspector), INSPECTOR_DEFAULT);
    }

    #[test]
    fn the_default_layout_is_the_one_before_panes() {
        let rt = runtime(crate::demo);
        assert_eq!(target(&rt, "device-list").map(|r| r[0] > 0.0), Some(true));
        let panel = target(&rt, "pane-host").unwrap();
        assert_eq!(panel[2], INSPECTOR_DEFAULT);
        assert_eq!(panel[0] + panel[2], 1240.0);
        assert!(target(&rt, "sidebar-handle").is_some() && target(&rt, "inspector-handle").is_some());
        assert_eq!(chrome_delta(&rt.state.prefs.current, true), 0.0, "the fitted window is as before");
    }

    #[test]
    fn shortcuts_hide_and_show_the_panes() {
        let mut rt = runtime(crate::demo);
        rt.key(cmd_alt('s'));
        settle(&mut rt);
        assert!(target(&rt, "device-list").is_none(), "the sidebar is hidden");
        assert!(!rt.state.prefs.current.sidebar.visible);
        assert!(rt.state.actions.is_empty(), "⌘⌥S is not a screenshot");
        rt.key(cmd_alt('i'));
        settle(&mut rt);
        assert!(target(&rt, "pane-host").is_none(), "the inspector is hidden");
        assert!(target(&rt, "device-screen").is_some(), "the screen still shows");
        assert_eq!(
            chrome_delta(&rt.state.prefs.current, true),
            -(SIDEBAR_DEFAULT + INSPECTOR_DEFAULT),
            "a fitted window is narrower by both panes"
        );
        rt.key(cmd_alt('s'));
        rt.key(cmd_alt('i'));
        settle(&mut rt);
        assert!(target(&rt, "device-list").is_some() && target(&rt, "pane-host").is_some());
        let changes = &rt.state.prefs.current;
        assert!(changes.sidebar.visible && changes.inspector.visible);
        let logged: Vec<(Target, bool, Cause)> = rt.state.panes.changes.iter().map(|c| (c.target, c.shown, c.cause)).collect();
        assert_eq!(
            logged,
            [
                (Target::Sidebar, false, Cause::Key),
                (Target::Inspector, false, Cause::Key),
                (Target::Sidebar, true, Cause::Key),
                (Target::Inspector, true, Cause::Key)
            ]
        );
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn label(rt: &Runtime<State>, key: &str) -> String {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.label).unwrap_or_default()
    }

    fn help(rt: &Runtime<State>, key: &str) -> String {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.help).unwrap_or_default()
    }

    /// Where the two toggles are: each one's target rect.
    fn toggles(rt: &Runtime<State>) -> ([f32; 4], [f32; 4]) {
        let at = |k| target(rt, k).unwrap_or_else(|| panic!("{k} is on screen"));
        (at("sidebar-toggle"), at("inspector-toggle"))
    }

    /// Both toggles in the windows' top area, at their fixed places in a window `w` wide: the list's at
    /// the leading end (past the traffic lights), the panel's `TOGGLE_INSET` from the right edge.
    fn assert_in_place(rt: &Runtime<State>, w: f32, what: &str) {
        let (left, right) = toggles(rt);
        for r in [left, right] {
            assert!(r[1] >= 0.0 && r[1] + r[3] <= title_h() + 0.5, "{what}: in the top area: {r:?}");
        }
        assert!(left[0] >= TOGGLE_INSET - 0.5 && left[0] < 120.0, "{what}: beside the traffic lights: {left:?}");
        assert!((right[0] + right[2] - (w - TOGGLE_INSET)).abs() < 0.5, "{what}: at the top-right: {right:?}");
    }

    /// #559, #560, #588, #846: the panes' toggles hide and show each pane with the mouse alone,
    /// stay where they are while the panes come and go, and say which is open by what a press
    /// would do, with the shortcut in the tooltip. Neither is ever filled, open or closed: no
    /// accent, as macOS's sidebar toggles.
    #[test]
    fn the_pane_toggles_hide_and_show_the_panes() {
        let mut rt = runtime(crate::demo);
        assert_eq!(label(&rt, "sidebar-toggle"), "Hide Device List");
        assert_eq!(label(&rt, "inspector-toggle"), "Hide Panel");
        let filled = |rt: &Runtime<State>, k: &str| info(rt, k).fill.a > 0.0;
        assert!(!filled(&rt, "sidebar-toggle") && !filled(&rt, "inspector-toggle"), "both panes open, no fill");
        let home = toggles(&rt);
        assert_in_place(&rt, 1240.0, "both shown");
        press(&mut rt, "sidebar-toggle");
        assert!(target(&rt, "device-list").is_none(), "the list is hidden");
        assert_eq!(label(&rt, "sidebar-toggle"), "Show Device List");
        assert!(!filled(&rt, "sidebar-toggle") && !filled(&rt, "inspector-toggle"));
        press(&mut rt, "inspector-toggle");
        assert!(target(&rt, "pane-host").is_none());
        assert_eq!(label(&rt, "inspector-toggle"), "Show Panel");
        assert!(!filled(&rt, "inspector-toggle"));
        assert_eq!(toggles(&rt), home, "neither moved with the panes");
        press(&mut rt, "sidebar-toggle");
        press(&mut rt, "inspector-toggle");
        assert!(target(&rt, "device-list").is_some() && target(&rt, "pane-host").is_some());
        assert_eq!(toggles(&rt), home);
        assert!(rt.state.panes.changes.iter().all(|c| c.cause == Cause::Button) && rt.state.panes.changes.len() == 4);
        assert!(rt.state.actions.is_empty(), "the buttons queue nothing for the device");
    }

    /// #588: both toggles are there and in place whatever the stage shows (no device, one shut
    /// down, one booting, one in its own window, a running one with a crowded toolbar), at the
    /// default size and the minimum window width, and each still works there.
    #[test]
    fn the_pane_toggles_are_always_there() {
        fn no_device(s: &mut State) {
            crate::demo(s);
            s.selected = None;
        }
        fn booting(s: &mut State) {
            panel_empty_scene(s);
            s.devices.iter_mut().filter(|d| d.udid == "B2").for_each(|d| d.state = sim_core::device::DeviceState::Booting);
        }
        type Scene = fn(&mut State);
        let scenes: [(&str, Scene); 7] = [
            ("demo", crate::demo),
            ("no device", no_device),
            ("shut down", panel_empty_scene),
            ("booting", booting),
            ("popped out", crate::popout::scene),
            ("crowded", crate::view::crowded_toolbar_scene),
            ("lists hidden", panes_hidden_scene),
        ];
        for (name, scene) in scenes {
            for w in [1240.0, 1000.0] {
                let mut rt = runtime(scene);
                rt.set_viewport((w, 560.0), 2.0);
                settle(&mut rt);
                assert_in_place(&rt, w, &format!("{name} at {w}"));
                let list = rt.state.prefs.current.sidebar.visible;
                press(&mut rt, "sidebar-toggle");
                assert_ne!(rt.state.prefs.current.sidebar.visible, list, "{name} at {w}: the list's toggle works");
                let panel = rt.state.prefs.current.inspector.visible;
                press(&mut rt, "inspector-toggle");
                assert_ne!(rt.state.prefs.current.inspector.visible, panel, "{name} at {w}: the panel's toggle works");
                assert_in_place(&rt, w, &format!("{name} at {w}, toggled"));
            }
        }
    }

    /// Picks the View menu's item `id` as the menu bar would: the action its entry carries.
    fn pick_menu(rt: &mut Runtime<State>, id: &str) {
        let entry = menu(&rt.state).into_iter().find(|e| e.id == id).unwrap_or_else(|| panic!("the View menu has {id}"));
        rt.update(move |s, tx| (entry.action)(s, tx));
    }

    /// The View menu's items (macOS's menu bar) do what the buttons do, titled for what they'll
    /// do next, and logged as the menu. Built as data, so this runs on every host (#1557).
    #[test]
    fn the_view_menu_hides_and_shows_the_panes() {
        let mut rt = runtime(crate::demo);
        let titles = |rt: &Runtime<State>| ViewItem::ALL.map(|a| a.title(&rt.state));
        assert_eq!(
            titles(&rt),
            ["Hide Device List", "Hide Panel", "Resources", "Logs", "Network", "Frame Rate", "Tabs Layout", "Presentation Mode"]
        );
        assert!(!ViewItem::Resources.on(&rt.state));
        for id in ["view-device-list", "view-panel", "view-resources"] {
            pick_menu(&mut rt, id);
        }
        settle(&mut rt);
        // Hide Device List, then Resources: resource mode, with its list shown again (#701).
        assert!(target(&rt, "device-list").is_some() && target(&rt, "resources-host").is_some());
        assert!(target(&rt, "pane-host").is_none(), "Hide Panel");
        assert_eq!(titles(&rt)[..3], ["Hide Device List", "Show Panel", "Resources"]);
        assert!(ViewItem::Resources.on(&rt.state));
        assert!(rt.state.panes.changes.iter().all(|c| c.cause == Cause::Menu), "{:?}", rt.state.panes.changes);
        // Logs' item selects the sidebar's Logs pane; resource mode, in the list, stays.
        pick_menu(&mut rt, "view-logs");
        settle(&mut rt);
        assert!(ViewItem::Data(PaneId::Logs).on(&rt.state) && ViewItem::Resources.on(&rt.state));
        assert!(target(&rt, "resources-host").is_some() && target(&rt, "pane-host").is_some());
        assert_eq!(crate::sidebar::selected(&rt.state), PaneId::Logs);
        pick_menu(&mut rt, "view-resources");
        settle(&mut rt);
        assert!(!ViewItem::Resources.on(&rt.state) && target(&rt, "resources-host").is_none(), "the plain list");
        assert!(target(&rt, "pane-host").is_some() && crate::sidebar::selected(&rt.state) == PaneId::Logs, "the panel as it was");
        assert_eq!(
            ViewItem::ALL.map(ViewItem::id),
            [
                "view-device-list",
                "view-panel",
                "view-resources",
                "view-logs",
                "view-network",
                "view-frame-rate",
                "view-tabs-layout",
                "view-presentation"
            ]
        );
        // Tabs Layout switches the window to tabs and back to the rail, checked while on (#1352).
        pick_menu(&mut rt, "view-tabs-layout");
        settle(&mut rt);
        assert!(ViewItem::TabsLayout.on(&rt.state) && target(&rt, "group-tabs").is_some());
        assert!(menu(&rt.state).iter().any(|e| e.id == "view-tabs-layout" && e.checked), "checked while on");
        pick_menu(&mut rt, "view-tabs-layout");
        settle(&mut rt);
        assert!(!ViewItem::TabsLayout.on(&rt.state) && target(&rt, "group-tabs").is_none());
    }

    /// The menu bar's items as macOS installs them, checked on every host (#1557): the seven View
    /// items in order, each on its ⌘⌥ chord and checked only for a view that is on, then the app
    /// menu's Settings… (#1370); every shortcut parses, so none panics as the menu is installed.
    #[test]
    fn the_menu_bar_lists_the_view_items_and_settings() {
        let mut rt = runtime(crate::demo);
        let rows =
            |rt: &Runtime<State>| menu(&rt.state).into_iter().map(|e| (e.id, e.title, e.menu, e.shortcut, e.checked)).collect::<Vec<_>>();
        let row = |id, title: &str, key, checked| (id, title.to_owned(), Some("View"), format!("mod+alt+{key}"), checked);
        assert_eq!(
            rows(&rt),
            [
                row("view-device-list", "Hide Device List", 's', false),
                row("view-panel", "Hide Panel", 'i', false),
                row("view-resources", "Resources", 'r', false),
                row("view-logs", "Logs", 'l', false),
                row("view-network", "Network", 'n', false),
                row("view-frame-rate", "Frame Rate", 'f', false),
                row("view-tabs-layout", "Tabs Layout", 't', false),
                row("view-presentation", "Presentation Mode", 'p', false),
            ]
        );
        // Every View item is a ViewItem, on that item's own chord (what ⌘⌥ in the window does too).
        assert_eq!(menu(&rt.state).iter().map(|e| e.id).collect::<Vec<_>>(), ViewItem::ALL.map(ViewItem::id));
        // A pane's item retitles; a view's is checked instead.
        pick_menu(&mut rt, "view-panel");
        pick_menu(&mut rt, "view-resources");
        settle(&mut rt);
        let now = rows(&rt);
        assert_eq!((now[1].1.as_str(), now[1].4), ("Show Panel", false));
        assert_eq!((now[2].1.as_str(), now[2].4), ("Resources", true));
        let app = app_menu();
        assert_eq!(
            app.iter().map(|e| (e.id, e.title.as_str(), e.menu, e.shortcut.as_str(), e.checked)).collect::<Vec<_>>(),
            [("app-settings", "Settings…", None, "mod+comma", false)]
        );
        for entry in menu(&rt.state).iter().chain(&app) {
            let _ = entry.item();
        }
    }

    /// #559, #560: a window too narrow for the panel collapses it with a note on the stage, logs
    /// why, and brings it back once it's wide again. Narrowing first squeezes the panes, saving
    /// nothing.
    #[test]
    fn a_narrow_window_collapses_the_panel_and_widening_brings_it_back() {
        let mut rt = runtime(panes_wide_scene);
        rt.set_viewport((1000.0, 870.0), 2.0);
        settle(&mut rt);
        let (list, panel) = (target(&rt, "device-list").unwrap(), target(&rt, "pane-host").unwrap());
        assert!(list[2] + panel[2] <= 1000.0 - STAGE_MIN + 0.5, "squeezed to fit: {list:?} {panel:?}");
        assert_eq!((rt.state.prefs.current.sidebar.width, rt.state.prefs.current.inspector.width), (340.0, 460.0), "nothing saved");
        assert!(rt.find("narrow-note").is_none() && rt.state.panes.changes.is_empty());
        rt.set_viewport((800.0, 870.0), 2.0);
        settle(&mut rt);
        assert!(target(&rt, "pane-host").is_none(), "no room for the panel");
        assert!(target(&rt, "device-list").is_some(), "the list stays");
        assert!(rt.find("narrow-note").is_some(), "the stage says why");
        assert!(rt.state.prefs.current.inspector.visible, "the panel is still chosen");
        // Asking for it while there's no room says so, and leaves it chosen.
        rt.key(cmd_alt('i'));
        settle(&mut rt);
        assert!(rt.state.prefs.current.inspector.visible && rt.state.status.as_deref().is_some_and(|s| s.contains("too narrow")));
        rt.set_viewport((1240.0, 870.0), 2.0);
        settle(&mut rt);
        assert!(target(&rt, "pane-host").is_some(), "back with room");
        assert!(rt.find("narrow-note").is_none());
        let logged: Vec<(Target, bool, Cause)> = rt.state.panes.changes.iter().map(|c| (c.target, c.shown, c.cause)).collect();
        assert_eq!(logged, [(Target::Inspector, false, Cause::Narrow), (Target::Inspector, true, Cause::Room)]);
        // Narrower still: the list goes too, and both come back.
        rt.set_viewport((560.0, 870.0), 2.0);
        settle(&mut rt);
        assert!(target(&rt, "device-list").is_none() && target(&rt, "sidebar-toggle").is_some());
        assert_in_place(&rt, 560.0, "both collapsed for room");
        rt.set_viewport((1240.0, 870.0), 2.0);
        settle(&mut rt);
        assert!(target(&rt, "device-list").is_some() && target(&rt, "pane-host").is_some());
    }

    /// #600: the documented widths. Both panes show from 880 (the stage's 420 plus the list's and
    /// the panel's minimums); below it the panel goes, below 600 the list too; a pane hidden by
    /// hand never counts; and the window's minimum is the stage alone.
    #[test]
    fn panes_collapse_at_the_documented_widths() {
        let c = Settings::default();
        let at = |w| {
            let k = collapse(&c, w, false);
            (k.sidebar, k.inspector)
        };
        assert_eq!(at(0.0), (false, false), "not laid out yet");
        assert_eq!(at(1240.0), (false, false));
        assert_eq!(at(880.0), (false, false));
        assert_eq!(at(879.0), (false, true), "the panel first");
        assert_eq!(at(800.0), (false, true));
        assert_eq!(at(600.0), (false, true));
        assert_eq!(at(599.0), (true, true), "then the list");
        assert_eq!(at(MIN_WINDOW.0), (true, true));
        assert!(MIN_WINDOW.0 <= 600.0, "a live window can narrow to where both are collapsed");
    }

    /// #600: at 800 wide a headless scene shows the panel collapsed and the narrow note, and at the
    /// window's minimum both panes are collapsed with the toggles still docked at the stage edges.
    #[test]
    fn the_narrow_scenes_show_the_collapse_and_the_note() {
        for scene in [crate::demo as fn(&mut State), panes_wide_scene, inspector_hidden_scene] {
            let mut rt = runtime(scene);
            let chosen = rt.state.prefs.current.inspector.visible;
            assert_eq!(target(&rt, "pane-host").is_some(), chosen, "wide, the sidebar shows when chosen");
            rt.set_viewport((800.0, 870.0), 2.0);
            settle(&mut rt);
            assert!(target(&rt, "pane-host").is_none(), "the panel is collapsed or hidden");
            assert!(target(&rt, "device-list").is_some());
            assert_eq!(rt.find("narrow-note").is_some(), chosen, "the note says why, only for a chosen pane");
        }
        let mut rt = runtime(crate::demo);
        rt.set_viewport(MIN_WINDOW, 2.0);
        settle(&mut rt);
        assert!(target(&rt, "device-list").is_none() && target(&rt, "pane-host").is_none());
        assert!(rt.find("narrow-note").is_some(), "the note at the minimum");
        assert_in_place(&rt, MIN_WINDOW.0, "at the minimum window");
    }

    /// #1364: a window that opens narrow lays out for its width on its first pass (the view reads
    /// `Cx::window_size`, anomalyco/rune#3092): the panel collapsed and the note there, with no
    /// layout round trip, as a headless `--snap` without `--settle` captures it; a resize lays out
    /// for the new width in its own first frame too, and the poll logs the collapse.
    #[test]
    fn a_narrow_window_lays_out_for_its_width_on_its_first_pass() {
        let mut s = crate::init();
        s.layout = crate::layouts::Layout::Panes;
        crate::demo(&mut s);
        let mut rt = Runtime::new(s, crate::admission::view, (800.0, 870.0), Env::new(true, 2.0));
        rt.frame(0.0);
        assert_eq!(rt.state.panes.window_w.get(), 800.0);
        assert!(rt.find("pane-host").is_none(), "the panel collapsed on the first pass");
        assert!(rt.find("device-list").is_some());
        assert!(rt.find("narrow-note").is_some(), "the note on the first pass");
        rt.set_viewport((MIN_WINDOW.0, 870.0), 2.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find("device-list").is_none(), "both collapsed in the resize's first frame");
        rt.set_viewport((1240.0, 870.0), 2.0);
        rt.frame(2.0 / 60.0);
        assert!(rt.find("device-list").is_some() && rt.find("narrow-note").is_none(), "room again in one frame");
        // The poll logs what the view drew, once.
        rt.set_viewport((800.0, 870.0), 2.0);
        rt.frame(3.0 / 60.0);
        let logged = rt.state.panes.changes.len();
        rt.update(|s, _| fit(s));
        rt.update(|s, _| fit(s));
        assert_eq!(rt.state.panes.changes.len(), logged + 1, "one note: {:?}", rt.state.panes.changes);
        assert_eq!(rt.state.panes.changes.last().map(|c| (c.target, c.shown, c.cause)), Some((Target::Inspector, false, Cause::Narrow)));
    }

    /// The rail layout counts its column: the narrow scenes collapse the same panes, the toggles
    /// stay in place at the minimum window, and the stage keeps [`STAGE_MIN`] at the minimum and
    /// at about 600 with the list shown.
    #[test]
    fn the_rail_layout_keeps_the_stage_its_room() {
        use crate::layouts::RAIL_W;
        for scene in [crate::demo as fn(&mut State), panes_wide_scene, inspector_hidden_scene] {
            let mut rt = rail_runtime(scene);
            rt.set_viewport((800.0, 870.0), 2.0);
            settle(&mut rt);
            assert!(target(&rt, "pane-host").is_none() && target(&rt, "device-list").is_some());
            assert!(target(&rt, "tool-rail").is_some(), "the rail stands where the panel was");
        }
        let mut rt = rail_runtime(crate::demo);
        rt.set_viewport(MIN_WINDOW, 2.0);
        settle(&mut rt);
        assert!(target(&rt, "device-list").is_none() && target(&rt, "pane-host").is_none());
        assert!(rt.find("narrow-note").is_some(), "the note at the minimum");
        assert_in_place(&rt, MIN_WINDOW.0, "at the minimum window, rail");
        let stage = target(&rt, "stage").expect("the stage");
        assert!(stage[2] >= STAGE_MIN - 0.5, "the stage keeps its minimum at the minimum window: {stage:?}");
        assert!(target(&rt, "tool-rail").is_none(), "no room for the rail at the minimum window");
        // Beside the rail, the list shows only where the stage keeps its minimum.
        let s = rail_runtime(crate::demo).state;
        let c = s.prefs.current.clone();
        let list_min = Side::Sidebar.range().min;
        let edge = STAGE_MIN + RAIL_W + list_min;
        assert!(!collapse(&c, edge, true).sidebar && collapse(&c, edge - 1.0, true).sidebar, "the list needs the rail's column too");
        for w in [MIN_WINDOW.0, 600.0, edge, 1000.0] {
            size_to(&s, w);
            let rail = if rail_shown(&s) { RAIL_W } else { 0.0 };
            let list = if shown(&s, Side::Sidebar) { shown_width(&s, Side::Sidebar) } else { 0.0 };
            assert!(w - rail - list >= STAGE_MIN - 0.5, "at {w}: the stage keeps its minimum ({rail} rail, {list} list)");
        }
    }

    /// A pane hidden by hand stays hidden when the window narrows and widens again.
    #[test]
    fn room_brings_back_only_what_was_chosen() {
        let mut rt = runtime(crate::demo);
        rt.key(cmd_alt('i'));
        rt.set_viewport((800.0, 870.0), 2.0);
        settle(&mut rt);
        rt.set_viewport((1240.0, 870.0), 2.0);
        settle(&mut rt);
        assert!(target(&rt, "pane-host").is_none());
        assert_eq!(rt.state.panes.changes.len(), 1, "only the key: {:?}", rt.state.panes.changes);
    }

    /// #559: a list saved hidden opens hidden, says so in the log, and the toolbar brings it back.
    #[test]
    fn a_list_saved_hidden_opens_hidden_and_the_toolbar_brings_it_back() {
        let mut store = Store::default();
        store.current.sidebar.visible = false;
        store.current.resources.visible = true;
        let mut s = crate::init();
        restore(&mut s, store);
        let restored: Vec<(Target, bool, Cause)> = s.panes.changes.iter().map(|c| (c.target, c.shown, c.cause)).collect();
        assert_eq!(restored, [(Target::Sidebar, false, Cause::Restore), (Target::Resources, true, Cause::Restore)]);
        assert_eq!(s.panes.changes[0].to_string(), "device list hidden (restore)");
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        crate::demo(&mut rt.state);
        rt.frame(0.0);
        assert!(target(&rt, "device-list").is_none());
        press(&mut rt, "sidebar-toggle");
        assert!(target(&rt, "device-list").is_some());
    }

    #[test]
    fn dragging_a_handle_resizes_its_pane() {
        let mut rt = runtime(crate::demo);
        let (x, y) = rt.find("sidebar-handle").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_move(x + 30.0, y);
        rt.pointer_move(x + 60.0, y);
        rt.pointer_up(x + 60.0, y);
        settle(&mut rt);
        assert_eq!(rt.state.prefs.current.sidebar.width, 300.0);
        // The inspector's handle drags the other way, and stops where the stage would get too narrow.
        let (x, y) = rt.find("inspector-handle").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_move(x - 300.0, y);
        rt.pointer_move(x - 900.0, y);
        rt.pointer_up(x - 900.0, y);
        settle(&mut rt);
        assert_eq!(rt.state.prefs.current.inspector.width, 1240.0 - STAGE_MIN - 300.0);
        assert_eq!(target(&rt, "pane-host").map(|r| r[2]), Some(1240.0 - STAGE_MIN - 300.0));
    }

    #[test]
    fn the_selection_and_pane_come_back() {
        let mut store = Store::default();
        store.current.last_device = Some("A".into());
        store.current.pane = Some(PaneId::Storage);
        let mut s = crate::init();
        s.selected = None;
        restore(&mut s, store);
        assert_eq!(s.selected.as_deref(), Some("A"));
        assert_eq!(crate::sidebar::selected(&s), PaneId::Storage);
        assert_eq!(s.panes.keep_window, None, "no saved frame: the window fits as usual");
    }

    #[test]
    fn a_saved_frame_opens_the_window_there() {
        let mut spec = rune::AppSpec::<State>::new("t", (1240.0, 870.0), crate::init, crate::view::view);
        spec.min_size = Some(MIN_WINDOW);
        let mut store = Store::default();
        assert!(open_at(&mut spec, &store).is_none());
        store.current.window = Some(WindowFrame::at(10, 20, 700.0, 900.0));
        let options = open_at(&mut spec, &store).unwrap();
        assert_eq!(options.position, Some((10, 20)));
        assert_eq!(spec.size, (700.0, 900.0), "above the minimum, kept");
        store.current.window = Some(WindowFrame::at(10, 20, 100.0, 900.0));
        open_at(&mut spec, &store).unwrap();
        assert_eq!(spec.size, (MIN_WINDOW.0, 900.0), "never under the minimum");
        let p = rune::WindowPlacement { position: (5, 6), content_size: (2400, 1600), scale: 2.0, ..Default::default() };
        assert_eq!(frame_of(&p), Some(WindowFrame { scale: Some(2.0), ..WindowFrame::at(5, 6, 1200.0, 800.0) }));
        assert_eq!(frame_of(&rune::WindowPlacement { full_screen: true, ..p }), None);
        // Maximized: the frame it restores to, kept as maximized, with its display.
        let screen = ((0, 0), (3000, 2000));
        let m = rune::WindowPlacement { maximized: true, restore: Some(((50, 60), (1000, 700))), display: Some(screen), ..p };
        let f = frame_of(&m).unwrap();
        assert_eq!((f.x, f.y, f.width, f.height), (50, 60, 500.0, 350.0));
        assert_eq!(f.state, sim_core::window_place::State::Maximized);
        assert_eq!(f.display.map(|d| d.width), Some(3000));
        // Filling the left half of its work area: snapped on Windows, which holds it there, plain
        // elsewhere, where nothing would.
        let half = rune::WindowPlacement {
            position: (0, 0),
            content_position: (0, 0),
            content_size: (1500, 2000),
            display: Some(screen),
            work_area: Some(screen),
            ..p
        };
        assert_eq!(frame_of(&half).unwrap().state, sim_core::window_place::State::Normal, "{:?}", crate::shortcut_label::host());
        let _h = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        assert!(matches!(frame_of(&half).unwrap().state, sim_core::window_place::State::Snapped { .. }));
    }

    // ----- #607 and #601: the seamless window and where the toggles live ---------------------------

    fn info(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} is on screen"))
    }

    fn inside(outer: [f32; 4], inner: [f32; 4]) -> bool {
        inner[0] >= outer[0] - 0.5
            && inner[1] >= outer[1] - 0.5
            && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
            && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5
    }

    /// The runtime as macOS lays it out: the traffic lights take the leading edge.
    fn mac_runtime(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut rt = runtime(scene);
        rt.set_titlebar_inset(CHROME.titlebar_inset());
        rt.set_viewport(size, 2.0);
        settle(&mut rt);
        rt
    }

    /// #607: no title bar and no horizontal rule. The list, the stage and the panel each run from
    /// the window's top edge (y = 0) to its bottom, the stage's background and device included;
    /// the only lines are the panes' vertical hairlines, and no pane draws a border. In both
    /// themes, wide and with the panes closed.
    #[test]
    fn the_columns_run_full_height_with_no_title_bar_divider() {
        fn light(s: &mut State) {
            crate::demo(s);
            s.dark = false;
        }
        type Scene = fn(&mut State);
        let scenes: [(&str, Scene); 3] = [("dark", crate::demo), ("light", light), ("closed", panes_hidden_scene)];
        for (name, scene) in scenes {
            let rt = mac_runtime(scene, (1240.0, 870.0));
            let all = rt.elements();
            assert!(all.iter().all(|e| e.key.as_deref() != Some("title-bar")), "{name}: no title bar");
            let stage = info(&rt, "stage").rect;
            assert_eq!((stage[1], stage[3]), (0.0, 870.0), "{name}: the stage runs top to bottom: {stage:?}");
            assert!(info(&rt, "stage-bar").rect[1] == 0.0, "{name}: its toolbar is in the top area");
            let panes: &[&str] = if name == "closed" { &[] } else { &["sidebar", "pane-host"] };
            for key in panes {
                let e = info(&rt, key);
                assert_eq!((e.rect[1], e.rect[3]), (0.0, 870.0), "{name}: {key} runs top to bottom");
                assert!(e.border_color.is_none(), "{name}: {key} draws no border (no rule under its top area)");
            }
            for e in &all {
                let wide_and_thin = e.rect[2] > 100.0 && e.rect[3] > 0.0 && e.rect[3] <= 2.0;
                assert!(!(wide_and_thin && e.fill.a > 0.0), "{name}: a horizontal rule: {:?} {:?}", e.key, e.rect);
            }
            for side in [Side::Sidebar, Side::Inspector] {
                let line = all.iter().find(|e| e.key.as_deref() == Some(side.divider_key()));
                match line {
                    Some(l) => assert!(l.rect[2] <= 1.0 && l.rect[3] >= 869.0, "{name}: {side:?}'s hairline is vertical: {:?}", l.rect),
                    None => assert_eq!(name, "closed", "{name}: {side:?} has its hairline"),
                }
            }
            // The device is centered below the toolbar, never under it.
            let (bar, screen) = (info(&rt, "stage-bar").rect, info(&rt, "device-screen").rect);
            assert!(screen[1] >= bar[1] + bar[3], "{name}: the toolbar covers the device: {bar:?} {screen:?}");
            let mid = stage[0] + stage[2] / 2.0;
            assert!((screen[0] + screen[2] / 2.0 - mid).abs() < 1.0, "{name}: centered in the stage");
        }
    }

    /// Where each toggle is: `Open` inside its pane's top area, `Docked` on the stage's top area.
    #[derive(Debug, PartialEq)]
    enum At {
        Open,
        Docked,
    }

    fn where_is(rt: &Runtime<State>, toggle: &str, pane_bar: &str) -> At {
        let r = info(rt, toggle).rect;
        if rt.find(pane_bar).is_some() && inside(info(rt, pane_bar).rect, r) {
            return At::Open;
        }
        assert!(inside(info(rt, "stage-bar").rect, r), "{toggle} is in its pane or on the stage: {r:?}");
        At::Docked
    }

    /// #601: each toggle is inside its open pane's top area (the list's just past the traffic
    /// lights, the panel's at its top-right) and docks to the stage's edge at the same place when
    /// its pane is closed, by hand or for room, and the same with the device popped out.
    #[test]
    fn the_toggles_live_in_their_open_panes_and_dock_to_the_stage_when_closed() {
        let lights = CHROME.titlebar_inset();
        type Case = (&'static str, fn(&mut State), (f32, f32), At, At);
        let cases: [Case; 6] = [
            ("open", crate::demo, (1240.0, 870.0), At::Open, At::Open),
            ("closed", panes_hidden_scene, (1240.0, 870.0), At::Docked, At::Docked),
            ("list closed", sidebar_hidden_scene, (1240.0, 870.0), At::Docked, At::Open),
            ("panel closed", inspector_hidden_scene, (1240.0, 870.0), At::Open, At::Docked),
            ("collapsed for room", crate::demo, (560.0, 870.0), At::Docked, At::Docked),
            ("popped out", crate::popout::scene, (1240.0, 870.0), At::Open, At::Open),
        ];
        for (name, scene, size, list, panel) in cases {
            let rt = mac_runtime(scene, size);
            assert_eq!(where_is(&rt, "sidebar-toggle", "sidebar-bar"), list, "{name}: the list's toggle");
            assert_eq!(where_is(&rt, "inspector-toggle", "inspector-bar"), panel, "{name}: the panel's toggle");
            let (left, right) = toggles(&rt);
            assert!((left[0] - (lights + TOGGLE_INSET)).abs() < 0.5, "{name}: just past the traffic lights: {left:?}");
            assert!((right[0] + right[2] - (size.0 - TOGGLE_INSET)).abs() < 0.5, "{name}: at the top-right: {right:?}");
            for r in [left, right] {
                assert!(r[1] + r[3] <= title_h() + 0.5, "{name}: in the top area: {r:?}");
            }
        }
    }

    /// #627: every column's top area moves and zooms the main window from its blank part: the
    /// list's, the stage's and the panel's; with a device popped out too.
    #[test]
    fn the_columns_top_areas_drag_and_zoom_the_window() {
        for scene in [crate::demo as fn(&mut State), crate::popout::scene] {
            let mut rt = mac_runtime(scene, (1240.0, 870.0));
            for bar in ["sidebar-bar", "stage-bar", "inspector-bar"] {
                assert_top_area_moves_window(&mut rt, bar);
            }
        }
    }

    /// The runtime as `h`'s window lays it out (#2017): `h`'s host chosen for the view, and the
    /// traffic lights' or the caption buttons' room reported as that window reports it.
    fn host_runtime(h: crate::host_terms::Host, scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut rt = runtime(scene);
        rt.set_titlebar_inset(crate::window_frame::leading_on(h));
        rt.set_chrome_insets(crate::window_frame::insets_on(h));
        rt.set_viewport(size, 2.0);
        settle(&mut rt);
        rt
    }

    /// #2017: macOS's frame is unchanged: the list's toggle just past the traffic lights, the
    /// panel's [`TOGGLE_INSET`] from the right edge, every top area 40 pt and moving the window.
    #[test]
    fn macos_top_areas_keep_the_traffic_lights_frame() {
        use crate::host_terms::Host;
        let _h = crate::shortcut_label::as_host(Host::Macos);
        for (scene, size) in [(crate::demo as fn(&mut State), (1240.0, 870.0)), (panes_hidden_scene, (1240.0, 870.0))] {
            let mut rt = host_runtime(Host::Macos, scene, size);
            let (left, right) = toggles(&rt);
            assert!((left[0] - (CHROME.titlebar_inset() + TOGGLE_INSET)).abs() < 0.5, "past the traffic lights: {left:?}");
            assert!((right[0] + right[2] - (size.0 - TOGGLE_INSET)).abs() < 0.5, "at the top-right: {right:?}");
            let bars: &[&str] =
                if rt.find("sidebar-bar").is_some() { &["sidebar-bar", "stage-bar", "inspector-bar"] } else { &["stage-bar"] };
            for bar in bars {
                assert_top_area_moves_window(&mut rt, bar);
            }
        }
    }

    /// #2017: on Windows the top areas are the title band: no traffic-light inset (the list's
    /// toggle [`TOGGLE_INSET`] past the app icon's room), the caption buttons' 138 pt kept clear at the
    /// right (the panel's toggle and the docked toolbar end before them), and every top area's
    /// blank part drags the window and maximizes it on a double press.
    #[test]
    fn windows_top_areas_are_the_title_band() {
        use crate::host_terms::Host;
        let _h = crate::shortcut_label::as_host(Host::Windows);
        let caption = crate::window_frame::trailing_on(Host::Windows);
        assert_eq!(caption, 138.0);
        for (scene, size) in [(crate::demo as fn(&mut State), (1240.0, 870.0)), (panes_hidden_scene, (1240.0, 870.0))] {
            let mut rt = host_runtime(Host::Windows, scene, size);
            let (left, right) = toggles(&rt);
            let lead = crate::window_frame::band_leading_on(Host::Windows) + TOGGLE_INSET;
            assert!((left[0] - lead).abs() < 0.5, "no traffic-light inset, past the app icon: {left:?}");
            assert!((right[0] + right[2] - (size.0 - caption - TOGGLE_INSET)).abs() < 0.5, "left of the caption buttons: {right:?}");
            let caption_x = size.0 - caption;
            let all = rt.elements();
            for e in all.iter().filter(|e| e.role == "button" && e.rect[1] < title_h()) {
                assert!(e.rect[0] + e.rect[2] <= caption_x + 0.5, "{:?} is under the caption buttons: {:?}", e.key, e.rect);
            }
            let bars: &[&str] =
                if rt.find("sidebar-bar").is_some() { &["sidebar-bar", "stage-bar", "inspector-bar"] } else { &["stage-bar"] };
            for bar in bars {
                assert_top_area_moves_window(&mut rt, bar);
            }
        }
    }

    /// #2017: the main window keeps clear of the caption buttons as Rune lays them out: at 125%
    /// they snap to 139.2 pt, past the fixed 138, and the panel's toggle and the docked toolbar
    /// end before them.
    #[test]
    fn windows_top_areas_follow_the_reported_caption_buttons() {
        use crate::host_terms::Host;
        let _h = crate::shortcut_label::as_host(Host::Windows);
        let size = (1240.0, 870.0);
        for scene in [crate::demo as fn(&mut State), panes_hidden_scene] {
            let mut rt = runtime(scene);
            let mut insets = crate::window_frame::insets_on(Host::Windows);
            insets.trailing = 139.2;
            rt.set_titlebar_inset(0.0);
            rt.set_chrome_insets(insets);
            rt.set_viewport(size, 2.0);
            settle(&mut rt);
            let (_, right) = toggles(&rt);
            assert!((right[0] + right[2] - (size.0 - 139.2 - TOGGLE_INSET)).abs() < 0.5, "left of the caption buttons: {right:?}");
            for e in rt.elements().iter().filter(|e| e.role == "button" && e.rect[1] < title_h()) {
                assert!(e.rect[0] + e.rect[2] <= size.0 - 139.2 + 0.5, "{:?} is under the caption buttons: {:?}", e.key, e.rect);
            }
        }
    }

    /// #2017: Linux keeps its native frame: the top areas are plain rows, so no press in them asks
    /// to move the window.
    #[test]
    fn linux_top_areas_leave_the_window_to_its_native_frame() {
        use crate::host_terms::Host;
        let _h = crate::shortcut_label::as_host(Host::Linux);
        let mut rt = host_runtime(Host::Linux, crate::demo, (1240.0, 870.0));
        for bar in ["sidebar-bar", "stage-bar", "inspector-bar"] {
            let (x, y) = top_area_blank_point(&rt, bar);
            rt.pointer_down(x, y);
            assert_eq!(rt.take_titlebar_action(), None, "{bar}: the native frame moves the window");
            rt.pointer_up(x, y);
        }
    }

    /// #588 kept: a crowded toolbar with both panes closed at the minimum width leaves both docked
    /// toggles whole, its buttons ending before the panel's toggle and starting after the list's.
    #[test]
    fn docked_toggles_are_never_pushed_off_by_a_crowded_toolbar() {
        fn crowded_closed(s: &mut State) {
            crate::view::crowded_toolbar_scene(s);
            s.prefs.current.sidebar.visible = false;
            s.prefs.current.inspector.visible = false;
        }
        let rt = mac_runtime(crowded_closed, (1000.0, 560.0));
        let (left, right) = toggles(&rt);
        let all = rt.elements();
        let controls = all.iter().position(|e| e.key.as_deref() == Some("controls")).expect("the toolbar");
        for b in all.iter().filter(|e| e.parent == Some(controls) && e.role == "button") {
            assert!(
                b.rect[0] >= left[0] + left[2] && b.rect[0] + b.rect[2] <= right[0] + 0.5,
                "{:?} overlaps a toggle: {:?}",
                b.key,
                b.rect
            );
        }
    }

    /// #602: the left pane from the top: its top area, search, Booted, Not running, the New device
    /// button, and the simee-wide toggles (Resources, API) pinned at the bottom. However long the
    /// list grows, it scrolls between the search field and the button, which stay in sight.
    #[test]
    fn the_left_pane_is_a_navigation_column() {
        fn crowded_list(s: &mut State) {
            crate::demo(s);
            for i in 0..60 {
                let name = format!("lane-x-{i}");
                s.devices.push(crate::android_info(
                    &name,
                    sim_core::form_factor::FormFactor::Phone,
                    "android-36;google_apis",
                    sim_core::device::DeviceState::Shutdown,
                ));
            }
        }
        type Scene = fn(&mut State);
        let scenes: [Scene; 2] = [crate::demo, crowded_list];
        for scene in scenes {
            let rt = mac_runtime(scene, (1240.0, 870.0));
            let y = |k: &str| info(&rt, k).rect[1];
            let order = [
                "sidebar-toggle",
                crate::list::SEARCH_KEY,
                "group-booted",
                "group-not-running",
                "new-device-button",
                "resources-toggle",
                "api-status",
            ];
            for pair in order.windows(2) {
                assert!(y(pair[0]) < y(pair[1]), "{} above {}", pair[0], pair[1]);
            }
            let sidebar = info(&rt, "sidebar").rect;
            for k in ["new-device-button", "resources-toggle", "api-status"] {
                let e = info(&rt, k);
                assert!(inside(sidebar, e.rect) && e.visible == e.rect, "{k} stays in sight: {:?} of {:?}", e.visible, e.rect);
            }
            let api = info(&rt, "api-status").rect;
            assert!(sidebar[3] - (api[1] + api[3]) < 16.0, "pinned at the bottom: {api:?}");
        }
    }

    /// #602, #701: the Resources toggle at the bottom of the list turns the list into resource
    /// mode, never the canvas or the right panel (which stays closed), and back, pressed while
    /// the mode is on.
    #[test]
    fn the_resources_toggle_opens_and_closes_the_resource_view() {
        let mut rt = mac_runtime(inspector_hidden_scene, (1240.0, 870.0));
        let pressed = |rt: &Runtime<State>| info(rt, "resources-toggle").fill.a > 0.0;
        assert!(!pressed(&rt) && rt.find("resources-host").is_none());
        press(&mut rt, "resources-toggle");
        assert!(rt.find("resources-host").is_some() && !shown(&rt.state, Side::Inspector), "in the list; the panel stays closed");
        let (stage, host, list) = (info(&rt, "stage").rect, info(&rt, "resources-host").rect, info(&rt, "sidebar").rect);
        assert!(host[0] + host[2] <= stage[0] + 0.5 && host[0] >= list[0], "in the left pane, never the canvas: {host:?} {stage:?}");
        assert!(pressed(&rt), "pressed while it shows");
        press(&mut rt, "resources-toggle");
        assert!(rt.find("resources-host").is_none() && rt.find("device-list").is_some(), "the plain list is back");
        assert!(!pressed(&rt));
        assert!(rt.state.panes.changes.iter().all(|c| c.cause == Cause::Button));
        assert!(rt.find("resources-button").is_none(), "no gauge button left in the panel");
    }

    /// The quad drawn exactly under `key` (its highlight), in the premultiplied color the
    /// renderer gets, if any.
    fn quad_under(rt: &Runtime<State>, key: &str) -> Option<[f32; 4]> {
        let r = target(rt, key).unwrap_or_else(|| panic!("{key} is on screen"));
        let near = |a: f32, b: f32| (a - 2.0 * b).abs() < 1.5;
        rt.instances
            .iter()
            .find(|i| near(i.rect[0], r[0]) && near(i.rect[1], r[1]) && near(i.rect[2], r[2]) && near(i.rect[3], r[3]))
            .map(|i| i.fill)
    }

    fn premul(rt: &Runtime<State>, c: rune::Color) -> [f32; 4] {
        if rt.srgb_blend() { c.premul_srgb(1.0) } else { c.premul(1.0) }
    }

    fn assert_close(a: [f32; 4], b: [f32; 4], what: &str) {
        assert!(a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01), "{what}: {a:?} is not {b:?}");
    }

    /// #846: each toggle is a borderless glyph, 28 by 24 and 5 round as Claude desktop's: nothing
    /// under it at rest, its pane open or closed; under the pointer a faint highlight in the
    /// label color (white on dark, black on light), stronger while pressed. Never the accent.
    #[test]
    fn the_toggles_are_glyphs_with_a_neutral_highlight() {
        fn light(s: &mut State) {
            crate::demo(s);
            s.dark = false;
        }
        for (scene, dark) in [(crate::demo as fn(&mut State), true), (light, false)] {
            for key in ["sidebar-toggle", "inspector-toggle"] {
                let mut rt = runtime(scene);
                let t = rune::tok::theme(dark);
                let e = info(&rt, key);
                assert_eq!((e.rect[2], e.rect[3], e.radius), (TOGGLE_SIZE.0, TOGGLE_SIZE.1, TOGGLE_RADIUS), "{key}: its size");
                assert_eq!(quad_under(&rt, key), None, "{key} (dark: {dark}): nothing under it at rest, open");
                let (x, y) = rt.find(key).expect("on screen");
                rt.pointer_move(x, y);
                settle(&mut rt);
                let hover = quad_under(&rt, key).expect("a highlight under the pointer");
                assert_close(hover, premul(&rt, toggle_highlight(t, false)), &format!("{key} (dark: {dark}) hovered"));
                assert!(hover[3] < 0.1, "{key}: faint: {hover:?}");
                rt.pointer_down(x, y);
                settle(&mut rt);
                let held = quad_under(&rt, key).expect("a highlight while pressed");
                assert_close(held, premul(&rt, toggle_highlight(t, true)), &format!("{key} (dark: {dark}) pressed"));
                assert!(held[3] > hover[3], "{key}: pressed is stronger");
                assert_ne!(held, premul(&rt, rune::tok::accent(0, dark)), "{key}: never the accent");
                rt.pointer_up(x, y);
                rt.pointer_move(x, 600.0);
                settle(&mut rt);
                assert_eq!(quad_under(&rt, key), None, "{key} (dark: {dark}): nothing under it at rest, closed");
            }
        }
    }

    /// #2015: on Windows the View toggles are Ctrl+Shift and macOS's letter (Resources' is U, as
    /// Ctrl+Shift+R records); Ctrl+Alt, which AltGr sends, does nothing; the tooltips say so in
    /// words, and nothing on screen draws a macOS glyph.
    #[test]
    fn on_windows_the_toggles_are_ctrl_shift_and_no_string_draws_a_mac_glyph() {
        let _windows = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let ctrl_shift = |c| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, shift: true, ..Mods::default() } };
        let mut rt = runtime(crate::demo);
        let words = |rt: &Runtime<State>, k: &str| help(rt, k).replace(['\u{1f}', '\u{1e}'], " ");
        assert_eq!(words(&rt, "sidebar-toggle"), "Hide Device List Ctrl+Shift+S");
        assert_eq!(words(&rt, "inspector-toggle"), "Hide Panel Ctrl+Shift+I");
        for c in ['s', 'i', 'l', 'n', 'r', 'u', 'f', 't', 'p'] {
            assert_eq!(ViewItem::for_key(&cmd_alt(c)), None, "Ctrl+Alt+{c} is AltGr's");
        }
        assert_eq!(ViewItem::for_key(&ctrl_shift('u')), Some(ViewItem::Resources));
        assert_eq!(ViewItem::for_key(&ctrl_shift('r')), None, "Ctrl+Shift+R is Record");
        assert_eq!(ViewItem::for_key(&ctrl_shift('l')), Some(ViewItem::Data(PaneId::Logs)));
        rt.key(cmd_alt('s'));
        settle(&mut rt);
        assert!(rt.state.prefs.current.sidebar.visible, "Ctrl+Alt+S changes nothing");
        rt.key(ctrl_shift('s'));
        settle(&mut rt);
        assert!(!rt.state.prefs.current.sidebar.visible, "Ctrl+Shift+S hides the sidebar");
        assert_eq!(words(&rt, "sidebar-toggle"), "Show Device List Ctrl+Shift+S");
        rt.key(ctrl_shift('s'));
        settle(&mut rt);
        assert_eq!(
            menu(&rt.state).iter().map(|e| e.shortcut.as_str()).collect::<Vec<_>>(),
            ["mod+shift+s", "mod+shift+i", "mod+shift+u", "mod+shift+l", "mod+shift+n", "mod+shift+f", "mod+shift+t", "mod+shift+m"]
        );
        for e in rt.elements() {
            for s in [&e.label, &e.help, &e.text].into_iter().flatten() {
                assert!(!s.contains(['⌘', '⌥', '⇧', '⌃']), "{:?} draws {s:?} on Windows", e.key);
            }
        }
    }

    fn emulated_windows(s: &mut State) {
        crate::demo(s);
        s.settings_ui.frame = Some(crate::host_terms::Host::Windows);
    }

    /// #2015, #2016: the words follow the host the window is drawn for, not the host the build
    /// runs on: a scene emulating Windows on a macOS build says Ctrl+Shift+S, Show in File
    /// Explorer and Exit, and the same scene without the emulation keeps the macOS glyphs.
    #[test]
    fn a_scene_emulating_windows_says_windows_on_any_host() {
        use crate::host_terms::Host;
        let _build = crate::shortcut_label::as_host(Host::Macos);
        let words = |rt: &Runtime<State>, k: &str| help(rt, k).replace(['\u{1f}', '\u{1e}'], " ");
        let rt = runtime(crate::demo);
        assert_eq!(words(&rt, "sidebar-toggle"), "Hide Device List ⌘⌥S");
        assert_eq!(crate::host_terms::show_in_files(), "Show in Finder");
        assert_eq!(crate::host_terms::quit_without_saving(), "Quit without saving");
        assert_eq!(crate::palette::SHORTCUT.label(), "⌘⇧P");

        let rt = runtime(emulated_windows);
        assert_eq!(words(&rt, "sidebar-toggle"), "Hide Device List Ctrl+Shift+S");
        assert_eq!(words(&rt, "inspector-toggle"), "Hide Panel Ctrl+Shift+I");
        assert_eq!(crate::host_terms::show_in_files(), "Show in File Explorer");
        assert_eq!(crate::host_terms::quit_without_saving(), "Exit without saving");
        assert_eq!(crate::palette::SHORTCUT.label(), "Ctrl+Shift+P");
        assert_eq!(crate::sidebar::PaneId::Logs.shortcuts(), "Alt+2, Ctrl+Shift+L");
        assert!(!crate::scene::on().contains('⌘'));
        // The bar's lines are spelled for the frame too, so an emulated bar never says Ctrl+Alt.
        let menus = crate::menubar::menus(&rt.state);
        let sidebar = menus.iter().flat_map(|m| &m.rows).find_map(|r| match r {
            crate::menubar::Row::Line(l) if l.entry.id == ViewItem::Sidebar.id() => Some(l.entry.shortcut.clone()),
            _ => None,
        });
        assert_eq!(sidebar.as_deref(), Some("mod+shift+s"));
        for e in rt.elements() {
            for s in [&e.label, &e.help, &e.text].into_iter().flatten() {
                assert!(!s.contains(['⌘', '⌥', '⇧', '⌃']), "{:?} draws {s:?} under the Windows frame", e.key);
            }
        }
    }

    /// #2015: F1 opens the documentation on Windows; macOS has no such key.
    #[test]
    fn on_windows_f1_opens_the_documentation() {
        let f1 = KeyEvent { key: Key::Function(1), mods: Mods::default() };
        let mut rt = runtime(crate::demo);
        assert!(!windows_key(&mut rt.state, &f1, &mut Tx::default()), "macOS binds no F1");
        let _windows = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let handled = windows_key(&mut rt.state, &f1, &mut Tx::default());
        assert!(handled, "F1 is Windows' help key");
    }

    /// #2015: Ctrl+Tab and Ctrl+Shift+Tab step through the tabs layout's tabs on Windows, round
    /// at the ends; macOS binds neither.
    #[test]
    fn on_windows_ctrl_tab_steps_through_the_tabs() {
        let ctrl_tab = |shift| KeyEvent { key: Key::Tab, mods: Mods { cmd: true, shift, ..Mods::default() } };
        let mut rt = runtime_in(crate::demo, false, crate::layouts::Layout::Tabs);
        let ids: Vec<String> = crate::tabs::tabs(&rt.state).into_iter().map(|t| t.id).collect();
        assert!(ids.len() > 1, "the demo has tabs: {ids:?}");
        crate::tabs::open(&mut rt.state, &ids[0]);
        rt.key(ctrl_tab(false));
        settle(&mut rt);
        assert_eq!(rt.state.prefs.current.open_tab.as_deref(), Some(ids[0].as_str()), "macOS binds no Ctrl+Tab");
        let _windows = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        rt.key(ctrl_tab(false));
        settle(&mut rt);
        assert_eq!(rt.state.prefs.current.open_tab.as_deref(), Some(ids[1].as_str()));
        rt.key(ctrl_tab(true));
        rt.key(ctrl_tab(true));
        settle(&mut rt);
        assert_eq!(rt.state.prefs.current.open_tab.as_deref(), ids.last().map(String::as_str), "round past the first");
    }

    /// #846: the tooltips say what a press does, then the shortcut, as macOS's "Hide Sidebar ⌘B".
    #[test]
    fn the_toggles_tooltips_name_the_action_and_the_shortcut() {
        let words = |rt: &Runtime<State>, k: &str| help(rt, k).replace(['\u{1f}', '\u{1e}'], " ");
        let mut rt = runtime(crate::demo);
        assert_eq!(words(&rt, "sidebar-toggle"), "Hide Device List ⌘⌥S");
        assert_eq!(words(&rt, "inspector-toggle"), "Hide Panel ⌘⌥I");
        rt.key(cmd_alt('s'));
        rt.key(cmd_alt('i'));
        settle(&mut rt);
        assert_eq!(words(&rt, "sidebar-toggle"), "Show Device List ⌘⌥S");
        assert_eq!(words(&rt, "inspector-toggle"), "Show Panel ⌘⌥I");
    }

    /// Where the drawn frames of `stage`, the pane `pane` and the screen are, frame by frame for
    /// `frames` frames after `act`, from the frame the change lands.
    fn frames_after(rt: &mut Runtime<State>, act: impl FnOnce(&mut Runtime<State>), frames: usize) -> Vec<Frame> {
        act(rt);
        let mut out = Vec::new();
        for _ in 0..frames {
            rt.frame(1.0 / 60.0);
            let all = rt.elements();
            let rect = |k: &str| all.iter().find(|e| e.key.as_deref() == Some(k)).map(|e| (e.rect, e.opacity));
            out.push(Frame {
                stage: rect("stage").expect("the stage").0,
                list: rect("sidebar").map(|r| r.0),
                panel: rect("pane-host").map(|r| r.0),
                screen: rect("device-screen").expect("the screen").0,
                toggles: [rect("sidebar-toggle").expect("the list's toggle"), rect("inspector-toggle").expect("the panel's toggle")],
            });
        }
        out
    }

    #[derive(Debug)]
    struct Frame {
        stage: [f32; 4],
        list: Option<[f32; 4]>,
        panel: Option<[f32; 4]>,
        screen: [f32; 4],
        toggles: [([f32; 4], f32); 2],
    }

    /// How far along `(secs, easing)` should be `k` frames in, give or take a frame: the drawn
    /// value lies within those.
    fn assert_on_curve(progress: f32, k: usize, (secs, easing): (f32, rune::Easing), what: &str) {
        let at = |k: f32| easing.eval((k / 60.0 / secs).clamp(0.0, 1.0));
        let (lo, hi) = (at(k as f32 - 1.0) - 0.02, at(k as f32 + 1.0) + 0.02);
        assert!(progress >= lo && progress <= hi, "{what}: frame {k} is {progress:.3} along, not within {lo:.3}..{hi:.3}");
    }

    /// The checks every frame of a slide shares: the pane's inner edge stays on the stage's, the
    /// screen keeps its size and its place in the stage (it moves with the stage, never re-fits
    /// or springs on its own), and neither toggle moves or fades.
    fn assert_slides_together(frames: &[Frame], screen_size: (f32, f32), toggles: [[f32; 4]; 2], what: &str) {
        for (k, f) in frames.iter().enumerate() {
            if let Some(l) = f.list {
                assert!((l[0] + l[2] - f.stage[0]).abs() < 1.0, "{what} {k}: the list's edge {l:?} on the stage's {:?}", f.stage);
            }
            if let Some(p) = f.panel {
                assert!((p[0] - (f.stage[0] + f.stage[2])).abs() < 1.0, "{what} {k}: the panel's edge {p:?} on the stage's {:?}", f.stage);
            }
            let same = (f.screen[2] - screen_size.0).abs() < 0.01 && (f.screen[3] - screen_size.1).abs() < 0.01;
            assert!(same, "{what} {k}: the screen keeps its size: {:?}, not {screen_size:?}", f.screen);
            let center = |r: [f32; 4]| r[0] + r[2] / 2.0;
            assert!((center(f.screen) - center(f.stage)).abs() < 1.0, "{what} {k}: the screen moves with the stage");
            for (i, (r, opacity)) in f.toggles.iter().enumerate() {
                assert_eq!((*r, *opacity), (toggles[i], 1.0), "{what} {k}: toggle {i} stays put");
            }
        }
    }

    /// #846: a pane slides out through its outer edge on Finder's closing curve and back on its
    /// opening one, the stage widening and narrowing with it, from the toggle, the shortcut and
    /// the menu alike; the screen and the toggles don't jank meanwhile.
    #[test]
    fn a_pane_slides_on_the_measured_curves() {
        let mut rt = runtime(crate::demo);
        let screen = target(&rt, "device-screen").unwrap();
        let toggles = [target(&rt, "sidebar-toggle").unwrap(), target(&rt, "inspector-toggle").unwrap()];
        let list_w = target(&rt, "sidebar").unwrap()[2];
        let n = 16;
        // The list, closed by its toggle and opened by the shortcut.
        let (x, y) = rt.find("sidebar-toggle").unwrap();
        let close = frames_after(
            &mut rt,
            |rt| {
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
            },
            n,
        );
        assert_slides_together(&close, (screen[2], screen[3]), toggles, "list closing");
        let mid = 6;
        assert_on_curve(1.0 - close[mid].stage[0] / list_w, mid + 1, SLIDE_CLOSE, "list closing");
        assert!(close[0].stage[0] > list_w * 0.9, "it starts where it was: {:?}", close[0].stage);
        assert!(close[mid].list.is_some_and(|l| l[0] < 0.0), "the list moves out to the left: {:?}", close[mid].list);
        let last = close.last().unwrap();
        assert_eq!((last.stage[0], last.list), (0.0, None), "closed by {:.2} s", n as f32 / 60.0);
        let open = frames_after(&mut rt, |rt| rt.key(cmd_alt('s')), n);
        assert_slides_together(&open, (screen[2], screen[3]), toggles, "list opening");
        assert_on_curve(open[mid].stage[0] / list_w, mid + 1, SLIDE_OPEN, "list opening");
        assert_eq!(open.last().unwrap().stage[0], list_w, "open again");
        // The panel, closed from the View menu and opened by its toggle.
        let panel_w = target(&rt, "pane-host").unwrap()[2];
        let right = |f: &Frame| 1240.0 - (f.stage[0] + f.stage[2]);
        let close = frames_after(&mut rt, |rt| rt.update(|s, tx| ViewItem::Inspector.pick(s, tx)), n);
        assert_slides_together(&close, (screen[2], screen[3]), toggles, "panel closing");
        assert_on_curve(1.0 - right(&close[mid]) / panel_w, mid + 1, SLIDE_CLOSE, "panel closing");
        assert!(close[mid].panel.is_some_and(|p| p[0] + p[2] > 1240.0), "the panel moves out to the right: {:?}", close[mid].panel);
        assert_eq!(close.last().unwrap().panel, None);
        let (x, y) = rt.find("inspector-toggle").unwrap();
        let open = frames_after(
            &mut rt,
            |rt| {
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
            },
            n,
        );
        assert_slides_together(&open, (screen[2], screen[3]), toggles, "panel opening");
        assert_on_curve(right(&open[mid]) / panel_w, mid + 1, SLIDE_OPEN, "panel opening");
        assert_eq!(right(open.last().unwrap()), panel_w);
    }

    /// #846: dragging a pane's edge follows the pointer at once; only showing and hiding slide.
    #[test]
    fn a_resize_drag_does_not_slide() {
        let mut rt = runtime(crate::demo);
        let (x, y) = rt.find("sidebar-handle").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_move(x + 40.0, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(info(&rt, "stage").rect[0], SIDEBAR_DEFAULT + 40.0, "the stage is where the pointer put it");
        rt.pointer_up(x + 40.0, y);
    }

    /// #846: under Reduce Motion a pane shows and hides at once: the stage jumps, and the pane
    /// neither slides nor fades (it is gone the next frame, and back whole the frame after).
    #[test]
    fn reduce_motion_lands_a_pane_at_once() {
        let mut rt = runtime(crate::demo);
        rt.set_system_reduced_motion(true);
        rt.update(|_, _| {});
        rt.frame(1.0 / 60.0);
        let list_w = info(&rt, "sidebar").rect[2];
        rt.key(cmd_alt('s'));
        rt.frame(1.0 / 60.0);
        assert_eq!(info(&rt, "stage").rect[0], 0.0);
        let gone = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sidebar")).map(|e| (e.rect, e.opacity));
        assert!(gone.is_none(), "the list doesn't fade out: it's gone: {gone:?}");
        rt.key(cmd_alt('i'));
        rt.frame(1.0 / 60.0);
        assert!(target(&rt, "pane-host").is_none(), "the panel doesn't fade out: it's gone");
        rt.key(cmd_alt('s'));
        rt.frame(1.0 / 60.0);
        let list = info(&rt, "sidebar");
        assert_eq!((list.rect[0], list.rect[2], list.opacity), (0.0, list_w, 1.0), "the list is back whole, not fading in");
        assert_eq!(info(&rt, "stage").rect[0], list_w);
    }

    /// #858: a pane slides out whole: it stays opaque until it is almost off screen, rather than
    /// going see-through as it moves.
    #[test]
    fn a_pane_slides_out_opaque() {
        let mut rt = runtime(crate::demo);
        settle(&mut rt);
        let w = info(&rt, "sidebar").rect[2];
        rt.key(cmd_alt('s'));
        let mut moving = 0;
        for _ in 0..90 {
            rt.frame(1.0 / 120.0);
            let Some(e) = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sidebar")) else { break };
            if e.rect[0] < -1.0 && e.rect[0] > -0.9 * w {
                moving += 1;
                assert!(e.opacity > 0.99, "opaque while sliding at x {}: {}", e.rect[0], e.opacity);
            }
        }
        assert!(moving > 0, "the pane was seen sliding");
    }

    /// #858: tooltips are Rune's own, in the window, after 320 ms rather than Rune's default.
    #[test]
    fn tooltips_show_in_the_window_after_320_ms() {
        let mut rt = runtime(crate::demo);
        settle(&mut rt);
        let r = target(&rt, "sidebar-toggle").expect("the toggle is on screen");
        rt.pointer_move(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.frame(0.0);
        rt.frame(0.28);
        assert!(rt.help_tooltip().is_none(), "no tooltip before 320 ms");
        rt.frame(0.1);
        let tip = rt.help_tooltip().map(|(t, _)| t.to_owned());
        assert!(tip.as_deref().is_some_and(|t| t.starts_with("Hide Device List")), "{tip:?}: the tooltip is drawn by Rune after 320 ms");
    }

    /// #846: a toggle pressed again mid-slide turns the pane back from where it is: the stage
    /// never jumps, the pane's edge stays on the stage's, and it lands open.
    #[test]
    fn reversing_a_slide_continues_from_where_it_is() {
        let mut rt = runtime(crate::demo);
        let screen = target(&rt, "device-screen").unwrap();
        let toggles = [target(&rt, "sidebar-toggle").unwrap(), target(&rt, "inspector-toggle").unwrap()];
        let list_w = target(&rt, "sidebar").unwrap()[2];
        let close = frames_after(&mut rt, |rt| rt.key(cmd_alt('s')), 6);
        let back = frames_after(&mut rt, |rt| rt.key(cmd_alt('s')), 30);
        let all: Vec<Frame> = close.into_iter().chain(back).collect();
        assert_slides_together(&all, (screen[2], screen[3]), toggles, "reversed");
        for (k, w) in all.windows(2).enumerate() {
            let step = (w[1].stage[0] - w[0].stage[0]).abs();
            assert!(step < list_w * 0.2, "frame {k}: the stage moves {step:.1} pt in a frame, a jump");
        }
        let turn = &all[5..8];
        assert!(turn.iter().all(|f| f.stage[0] > 0.0 && f.stage[0] < list_w), "it turns mid-way: {turn:?}");
        assert_eq!(all.last().unwrap().stage[0], list_w, "and lands open");
    }

    /// #846: the stage eases on the curve of the pane that was asked for, even when the window
    /// collapses or restores the other pane for room in the same change.
    #[test]
    fn the_curve_follows_the_pane_asked_for_not_the_one_fit_moves() {
        let mut s = crate::init();
        crate::demo(&mut s);
        s.prefs.current.sidebar.visible = false;
        s.panes.window_w.set(STAGE_MIN + Side::Sidebar.range().min + Side::Inspector.range().min - 1.0);
        fit(&mut s);
        assert!(shown(&s, Side::Inspector), "room for the panel alone");
        toggle(&mut s, Side::Sidebar, Cause::Button);
        assert!(shown(&s, Side::Sidebar) && !shown(&s, Side::Inspector), "the list in, the panel out for room");
        assert_eq!(s.panes.changes.last().map(|c| c.cause), Some(Cause::Narrow), "fit's change comes last");
        assert!(opening(&s), "the list opened: the opening curve");
        toggle(&mut s, Side::Sidebar, Cause::Button);
        assert!(!shown(&s, Side::Sidebar) && shown(&s, Side::Inspector), "the list out, the panel back");
        assert_eq!(s.panes.changes.last().map(|c| c.cause), Some(Cause::Room));
        assert!(!opening(&s), "the list closed: the closing curve");
    }

    /// #846: every way to show a hidden pane slides it with the stage, not only the toggles and
    /// ⌘⌥S/⌘⌥I: ⌘⌥L and ⌘⌥N, the palette, and a queued `Action::Pane`. (The list's Resources
    /// item and the admission sheet's "why" open resource mode in the list, not this panel: #701.)
    #[test]
    fn every_way_to_show_a_pane_slides_it() {
        fn hidden(s: &mut State) {
            crate::demo(s);
            s.prefs.current.inspector.visible = false;
        }
        type Act = fn(&mut Runtime<State>);
        type Scene = fn(&mut State);
        let ways: [(&str, Scene, bool, Act); 4] = [
            ("⌘⌥L", hidden, true, |rt| rt.key(cmd_alt('l'))),
            ("⌘⌥N", hidden, true, |rt| rt.key(cmd_alt('n'))),
            ("the palette", hidden, true, |rt| {
                rt.key(KeyEvent { key: Key::Command('p'), mods: Mods { cmd: true, shift: true, ..Mods::default() } });
                settle(rt);
                rt.key(KeyEvent::from(Key::Text("network".into())));
                settle(rt);
                assert!(rt.state.palette.open, "the palette is open");
                rt.key(KeyEvent::from(Key::Enter));
            }),
            ("Action::Pane", hidden, true, |rt| {
                rt.update(|s, tx| {
                    s.actions.push(crate::Action::Pane(crate::sidebar::PaneId::Logs));
                    tx.request_poll();
                })
            }),
        ];
        for (what, scene, polled, act) in ways {
            let mut rt = runtime_with(scene, polled);
            settle(&mut rt);
            assert!(target(&rt, "pane-host").is_none(), "{what}: the panel starts hidden");
            let screen = target(&rt, "device-screen").unwrap();
            let toggles = [target(&rt, "sidebar-toggle").unwrap(), target(&rt, "inspector-toggle").unwrap()];
            let right = |f: &Frame| 1240.0 - (f.stage[0] + f.stage[2]);
            let frames = frames_after(&mut rt, act, 20);
            assert_slides_together(&frames, (screen[2], screen[3]), toggles, what);
            let end = right(frames.last().unwrap());
            assert!(end > 100.0, "{what}: the panel opened: {end}");
            let mid = frames.iter().map(right).find(|r| *r > 0.0).expect("it moves");
            assert!(mid < end * 0.9, "{what}: it slides in, not at once: {mid} of {end}");
        }
    }

    /// #846: the toggles paint under every modal's scrim, as they did inside the columns: the
    /// New device sheet, the palette, its tool confirmation and the admission sheet each dim them.
    #[test]
    fn a_modal_scrim_dims_the_toggles() {
        type Scene = fn(&mut State);
        let scenes: [(&str, Scene, bool); 4] = [
            ("new-device", crate::new_device::scene, true),
            ("palette", crate::palette::scene, true),
            ("tool-confirm", crate::palette::confirm_scene, true),
            ("admission", crate::admission::scene, false),
        ];
        for (what, scene, polled) in scenes {
            let mut rt = runtime_with(scene, polled);
            settle(&mut rt);
            let scale = 2.0;
            let full = |r: [f32; 4]| r[0] <= 0.5 && r[1] <= 0.5 && r[2] >= 1240.0 * scale - 1.0 && r[3] >= 870.0 * scale - 1.0;
            let scrim = rt.instances.iter().rposition(|i| full(i.rect) && i.fill[3] > 0.0).unwrap_or_else(|| panic!("{what}: a scrim"));
            assert!(scrim > 0, "{what}: the scrim isn't the window's own background");
            for key in ["sidebar-toggle", "inspector-toggle"] {
                let r = target(&rt, key).unwrap_or_else(|| panic!("{what}: {key} is on screen")).map(|v| v * scale);
                let within = |q: [f32; 4]| {
                    q[0] >= r[0] - 0.5 && q[1] >= r[1] - 0.5 && q[0] + q[2] <= r[0] + r[2] + 0.5 && q[1] + q[3] <= r[1] + r[3] + 0.5
                };
                let drawn: Vec<usize> = rt.instances.iter().enumerate().filter(|(_, i)| within(i.rect)).map(|(k, _)| k).collect();
                assert!(!drawn.is_empty(), "{what}: {key}'s glyph is drawn");
                let last = *drawn.last().unwrap();
                assert!(last < scrim, "{what}: {key} (drawn at {last}) paints under the scrim (at {scrim})");
            }
        }
    }

    /// #846: the toggles are pinned over the top areas, not in them: a press on one is the
    /// toggle's, never the window's drag. macOS only: Linux and Windows keep the native frame's
    /// caption, so no press in the window's own top area drags it there.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_press_on_a_toggle_never_drags_the_window() {
        for key in ["sidebar-toggle", "inspector-toggle"] {
            let mut rt = mac_runtime(crate::demo, (1240.0, 870.0));
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            assert_eq!(rt.take_titlebar_action(), None, "{key}");
            rt.pointer_up(x, y);
            settle(&mut rt);
            assert_eq!(rt.state.panes.changes.len(), 1, "{key} toggled its pane");
        }
    }
}
