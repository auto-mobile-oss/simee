//! Split view on the stage (#1457, #1458; epic #1461): the window's side of [`crate::split`].
//!
//! The stage is a tree of panes, each showing one device's live screen. The focused pane is the
//! stage as it always was: the window's selection, its connection (`State::live`, `State::screen`),
//! the toolbar, keys, the inspector, the Tools pane and the 3D view all follow it. Every other pane
//! shows its device from a connection of its own ([`SplitView::side`]), a [`Popped`] like a pop-out
//! window's: focusing that pane moves its connection into the window's place and the one it had out
//! to the side ([`before_select`]), so nothing reconnects and the last frame stays up.
//!
//! Frames: a device streams once however many panes show it (the focused device's panes draw the
//! window's own surface; another device's panes share its one side connection), and only devices
//! on screen stream: a device that leaves every pane lets go of its connection (an Android screen is
//! paused, as a switch away from it always was) on the next poll ([`prune`]).
//!
//! Splitting: each pane's title has Split Right, Split Below, its 2D/3D toggle, a menu and Close
//! (a narrow pane's put what doesn't fit into its menu, [`split::title_fit`], #1545);
//! ⌘D and ⌘⇧D split the focused pane, ⌘⌥W closes it, ⌘⌥ and an arrow focuses the pane that way and
//! ⌘⌥⇧ and an arrow swaps it with that pane. A new pane shows the next running device that isn't on
//! screen yet (the same device again when every one is). Dividers resize: each split is rune-kit's
//! `SplitPane` ([`node`], #851).
//!
//! Drag and drop (#1458): a device row dragged onto a pane shows it there (the middle) or splits
//! the pane toward the edge it's near, with the zone highlighted while it's over it; a pane's title
//! dragged onto another pane swaps the two (the middle) or moves it to that edge. The device menu's
//! Open In › Split Right / Split Below and the pane menu's Move to Pane do the same from the keyboard.
//!
//! Every pane takes the pointer: the first press in a pane that isn't focused focuses it and does
//! its job in the same gesture (a tap, swipe or drag on its screen goes to its device; in 3D, a
//! drag beside the device orbits), so the toolbar, inspector and keys follow at once. A ⌘ move of
//! the mouse over a headset's pane does the same: that pane takes focus and its head turns
//! ([`look`], `vision_nav`). Plain hover, the stylus and gaze never move focus.
//!
//! 3D: each pane keeps its own 2D/3D choice and its own camera ([`SplitView::views`]: orbit, zoom
//! and pan), and every 3D pane draws at once, each its own scene and GPU job in the compositor
//! ([`scenes`], `scene::gpu::Scene`). The focused pane's camera is the window's
//! (`State::scene.view3d.view`); a pane's camera moves there as it takes focus and back as it loses it.
//! Each pane's camera at rest is kept in the tree ([`split::Pose`], [`keep_cameras`]), so a
//! relaunch puts every 3D pane back where it was looked at from (#1460), pop-outs' panes too.
//!
//! Linked devices (#1460): a device with a second one standing beside it in the focused pane's
//! scene (the CarPlay head unit beside its iPhone, `scene::Companion`) has it beside it in any 3D
//! pane that shows it, the head unit's screen laid out in the pane's right margin as the focused
//! stage lays it out. Each pane is lit by its own device's environment (#1378,
//! `scene::pane_env`); all of them draw at the quality the one governor holds, which is fed the
//! sum of every pane's GPU time (#1493).
//!
//! The tree is kept in the settings ([`crate::settings::Settings::stage_splits`], by window) and
//! restored on launch; a pane whose device is gone says so and can be closed.

use std::sync::{Arc, Mutex};

use rune::tok::{self, Theme, radius, type_};
use rune::{
    Align, Color, Cursor, Drag, El, Icon, Key, KeyEvent, NativeSurface, Phase, Pixels, PointerEvent, Side, SurfaceFit, Tx, col, el, row,
    text,
};
use rune_kit::{Kit, MinApplies, SplitAxis, SplitPane};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::form_factor::Shape;
use sim_core::hid::Direction;
use sim_core::platform::Platform;
use sim_core::rotation::Rotation;

use crate::popout::Popped;
use crate::shortcut_label::{self, CLOSE_PANE, SPLIT_DOWN, SPLIT_RIGHT};
use crate::split::{self, Axis, Edge, Node, Pane, PaneId, Pose, Tree, Zone};
use crate::{Action, State, android, icons, work};

/// The main window's tree in the settings (pop-outs key theirs `popout-1`, …, [`crate::windows`]).
pub const MAIN: &str = "main";

/// Points a press moves before it's a drag of a device or a pane, not a click.
const SLOP: f32 = 6.0;

/// Seconds before a side connection that failed is tried again.
const RETRY: f64 = 3.0;

/// A pane's title bar.
pub const TITLE_H: f32 = 28.0;

/// What a drag carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// A device row from the list.
    Device(String),
    /// A pane, by its title.
    Pane(PaneId),
}

/// A drag in progress: what it carries, where the pointer is (window points) and the drop it
/// would make there.
#[derive(Clone, Debug, PartialEq)]
pub struct Dragging {
    pub source: Source,
    pub at: [f32; 2],
    pub target: Option<(PaneId, Zone)>,
}

/// The stage's panes and the connections of the devices in the ones that aren't focused.
#[derive(Default)]
pub struct SplitView {
    pub tree: Tree,
    /// One connection per device on screen that isn't the window's selection.
    pub side: Vec<Popped>,
    /// Each pane's rectangle as laid out, window points: where drops land.
    pub rects: Vec<(PaneId, [f32; 4])>,
    /// The stage's rectangle with one pane: a drop near its edge splits it.
    pub stage_rect: Option<[f32; 4]>,
    pub drag: Option<Dragging>,
    /// The compare sheet (#2499), the main window's.
    pub compare: crate::compare::Compare,
    /// The pane whose menu is open.
    pub menu: Option<PaneId>,
    /// The pane whose 2D/3D choice the window's 3D view was last set from.
    synced_focus: Option<PaneId>,
    /// Devices whose side connection failed, and when.
    failed: Vec<(String, f64)>,
    /// What the side screens were last drawn at: a change (a first frame, a turn) redraws.
    drawn: Vec<(String, (u32, u32), Rotation)>,
    /// Each unfocused pane's 3D camera (the focused pane's is `State::scene.view3d.view`).
    pub views: Vec<(PaneId, crate::scene::View)>,
    /// The pane a press began in while it wasn't the focused stage: it keeps drawing as it was
    /// until the gesture ends, so the press keeps its element.
    pub gesture: Option<PaneId>,
    /// The device list has been scanned: a device not in it is gone, not still being looked for.
    pub listed: bool,
    /// Android devices being connected on a thread of their own: resolving the AVD and opening
    /// its display read files and sockets, which the UI thread never waits on.
    connecting: Vec<Connecting>,
    /// The environments of the devices in 3D panes that draw scenes of their own (the main
    /// window's focused device's is `State::scene.envfx`).
    pub envs: crate::scene::pane_env::PaneEnvs,
}

/// An Android side connection in the making: the device and where its thread leaves the result.
struct Connecting {
    info: DeviceInfo,
    /// The pop-out it is for (#1459): its connection goes there, not to a pane here.
    to: Option<String>,
    slot: Arc<Mutex<Option<Result<Linked, String>>>>,
}

/// What the connecting thread made: the display, and the device's shape and screen size.
struct Linked {
    screen: android::Screen,
    shape: Shape,
    size: (u32, u32),
    /// The AVD as read (its profile and hinge), for the pane's 3D body.
    device: sim_android::Device,
}

/// The first effect mark of a pane's 3D slot: the pane's id is added.
pub const SCENE_MARK: u32 = 0x1457_0000;

// ----- state ------------------------------------------------------------------------------------

/// The saved tree, at launch: its focused pane's device is the selection (unless `SIMEE_DEVICE`
/// named one). With none saved, one pane showing the selection.
pub fn restore(s: &mut State) {
    match s.prefs.current.stage_splits.get(MAIN).cloned() {
        Some(mut tree) => {
            tree.repair();
            if std::env::var_os("SIMEE_DEVICE").is_none()
                && let Some(d) = tree.focused().device.clone()
            {
                s.selected = Some(d);
            }
            // The focused pane's camera is the window's; the others' are made from their poses
            // as the poll first sees them ([`keep_cameras`]). A camera named at launch wins.
            if std::env::var_os("SIMEE_SCENE_CAMERA").is_none()
                && let Some(pose) = tree.focused().camera
            {
                s.scene.view3d.view = view_of(pose);
            }
            s.split.tree = tree;
        }
        None => s.split.tree = Tree::new(s.selected.clone()),
    }
}

/// A device's name for a pane (its UDID or AVD name when it's not listed).
pub fn name_of(s: &State, udid: &str) -> String {
    s.devices.iter().find(|d| d.udid == udid).map_or_else(|| udid.to_owned(), crate::list::display_name)
}

/// The device a new pane shows: the next running device that isn't on screen or out in a window
/// of its own, in the list's order; else `fallback` (the pane split's own device).
pub fn next_device(s: &State, fallback: Option<String>) -> Option<String> {
    let shown = s.split.tree.devices();
    let order = crate::list::order(s);
    order
        .into_iter()
        .map(|i| &s.devices[i])
        .find(|d| d.state == DeviceState::Booted && !shown.contains(&d.udid) && !s.popouts.is_open(&d.udid))
        .map(|d| d.udid.clone())
        .or(fallback)
}

/// Splits pane `id` toward `edge` with the next device in the new pane, and focuses it.
pub fn split_pane(s: &mut State, id: PaneId, edge: Edge) {
    let fallback = s.split.tree.pane(id).and_then(|p| p.device.clone());
    let device = next_device(s, fallback);
    if let Some(new) = s.split.tree.split(id, edge, device, false) {
        focus_pane(s, new);
    }
}

/// Opens `udid` in a new pane beside the focused one (the device menu's Open In › Split Right or
/// Split Below).
pub fn open_in_split(s: &mut State, udid: &str, edge: Edge) {
    let focus = s.split.tree.focus;
    // Out in a pop-out: it comes from that window, with its connection (#1459).
    if s.popouts.is_open(udid) {
        crate::popout::recall(s, udid, Some((focus, Zone::Edge(edge))));
        return;
    }
    if let Some(new) = s.split.tree.split(focus, edge, Some(udid.to_owned()), false) {
        s.split.tree.focus(new);
        after_tree_change(s);
    }
}

/// Closes pane `id`; the pane beside it takes the room (and focus).
pub fn close_pane(s: &mut State, id: PaneId) {
    if s.split.tree.close(id) {
        s.split.menu = None;
        after_tree_change(s);
    }
}

/// Focuses pane `id`: the window's selection becomes its device, whose connection moves in from
/// the side ([`before_select`]).
pub fn focus_pane(s: &mut State, id: PaneId) {
    if !s.split.tree.focus(id) {
        return;
    }
    after_tree_change(s);
}

/// The focused pane changed or shows another device: the window selects that device.
pub fn after_tree_change(s: &mut State) {
    // A closed pane's place is nobody's: a drop there must find the pane that grew into it.
    let tree = &s.split.tree;
    s.split.rects.retain(|(p, _)| tree.has_pane(*p));
    // A move that left focus on the same pane put another pane's view in it: the window's 3D
    // toggle follows, or the poll would copy the old choice back onto the arrived pane.
    if s.split.synced_focus == Some(tree.focus) {
        s.scene.view3d.on = tree.focused().view3d && s.scene.view3d.supported;
    }
    if let Some(d) = s.split.tree.focused().device.clone()
        && s.selected.as_ref() != Some(&d)
    {
        s.actions.push(Action::Select(d));
    }
}

/// A key on an unfocused pane's screen (reached with Tab): the pane takes focus first, so the key
/// goes to its device and not the focused pane's.
fn pane_key(s: &mut State, id: PaneId, k: &KeyEvent, tx: &mut Tx) -> bool {
    // The panes' own shortcuts act on the focused pane, wherever the keyboard's focus is.
    if on_key(s, k, tx) {
        return true;
    }
    if crate::keys::map(k) == crate::keys::KeyAction::Ignore {
        return false;
    }
    if id != s.split.tree.focus && !focus_now(s, id) {
        return false;
    }
    crate::view::device_key(s, k, tx)
}

/// Pane `id`'s 2D/3D choice flips: the focused pane's through ⌘3's action; another pane's on its
/// own (it draws its own scene).
pub fn toggle_pane_3d(s: &mut State, id: PaneId) {
    if id == s.split.tree.focus {
        s.actions.push(Action::ToggleView3d);
        return;
    }
    if let Some(p) = s.split.tree.pane_mut(id) {
        p.view3d = !p.view3d;
    }
}

/// Focus moved from pane `old` to the focused one: the old pane keeps its camera, the new one's
/// becomes the window's, and the window's 3D view is the new pane's choice.
fn focus_moved(s: &mut State, old: Option<PaneId>) {
    let new = s.split.tree.focus;
    s.split.synced_focus = Some(new);
    if let Some(old) = old.filter(|&o| o != new) {
        s.split.views.retain(|(p, _)| *p != old);
        s.split.views.push((old, s.scene.view3d.view));
        let at = s.split.views.iter().position(|(p, _)| *p == new);
        let saved = s.split.tree.focused().camera.map(view_of);
        s.scene.view3d.view = at.map(|i| s.split.views.remove(i).1).or(saved).unwrap_or_default();
    }
    s.scene.view3d.on = s.split.tree.focused().view3d && s.scene.view3d.supported;
}

/// Focuses pane `id` now, within the press that asked (a touch on its screen, a drag beside its
/// body): the window selects its device and takes its connection before the press's input is
/// queued. False when the pane has no device.
pub fn focus_now(s: &mut State, id: PaneId) -> bool {
    let Some(dev) = s.split.tree.pane(id).and_then(|p| p.device.clone()) else { return false };
    let old = s.split.tree.focus;
    if old != id {
        s.split.tree.focus(id);
        focus_moved(s, Some(old));
    }
    if s.selected.as_ref() != Some(&dev) {
        s.debug.log_view.logs.clear();
        before_select(s, &dev);
        s.selected = Some(dev.clone());
        s.actions.push(Action::Select(dev));
    }
    true
}

/// Pane `id`'s 3D camera: the window's while it's focused, else its own.
fn view_mut(s: &mut State, id: PaneId) -> &mut crate::scene::View {
    if id == s.split.tree.focus {
        return &mut s.scene.view3d.view;
    }
    if !s.split.views.iter().any(|(p, _)| *p == id) {
        s.split.views.push((id, crate::scene::View::default()));
    }
    &mut s.split.views.iter_mut().find(|(p, _)| *p == id).expect("pushed above").1
}

/// A drag on pane `id`'s flat screen: its press focuses the pane (and its device) and every phase
/// goes to that device, in its pixels.
fn touch(s: &mut State, id: PaneId, d: &Drag, tx: &mut Tx) {
    match d.phase {
        Phase::Down => {
            if !focus_now(s, id) {
                return;
            }
            s.split.gesture = Some(id);
        }
        _ if s.split.gesture != Some(id) => return,
        _ => {}
    }
    let (w, h) = s.screen_size();
    let (x, y) = (d.x / d.w.max(1.0) * w as f32, d.y / d.h.max(1.0) * h as f32);
    s.inputs.push(match d.phase {
        Phase::Down => crate::Input::Down(x, y),
        Phase::Move => crate::Input::Move(x, y),
        Phase::Up => crate::Input::Up(x, y),
    });
    if d.phase == Phase::Up {
        s.split.gesture = None;
        // The pane is the window's stage again: keys go to its screen.
        tx.focus_when_shown("device-screen", false);
    }
    tx.request_poll();
}

/// The headset pane `id` shows, if it shows one (`vision_nav::is_headset`).
fn pane_headset<S: Host>(s: &S, id: PaneId) -> bool {
    let Some(udid) = s.sv().tree.pane(id).and_then(|p| p.device.as_deref()) else { return false };
    s.info_of(udid).is_some_and(crate::vision_nav::is_headset)
}

/// Whether pane `id` is the focused pane and shows the window's own device: its pointer is that
/// device's (a pop-out's panes, the main window's stage).
fn shows_window_device<S: Host>(s: &S, id: PaneId) -> bool {
    let tree = &s.sv().tree;
    tree.focus == id && tree.focused().device.is_some() && tree.focused().device.as_deref() == s.head_device().map(|d| d.udid.as_str())
}

/// The pointer moving over pane `id`'s flat screen, in either window (#1536). With ⌘ held over a
/// headset in a pane that isn't focused, the pane takes focus, as a touch's press does, and the
/// move turns that device's head (`vision_nav::command_move`); keys then go to its screen
/// ([`Host::screen_key`]). Over the focused pane's own device, ⌘ turns the head and a plain move
/// is a Vision Pro's gaze, as on the main window's stage. Hover and gaze never move focus, and a
/// gaze goes only to the focused pane's Vision Pro.
pub fn look<S: Host>(s: &mut S, id: PaneId, p: &PointerEvent, tx: &mut Tx) {
    if p.pressing {
        return;
    }
    // Only a ⌘ move over a pane that isn't the window's own takes focus ([`look_at`]).
    let takes_focus = !shows_window_device(s, id);
    if !look_at(s, id, (p.x / p.w.max(1.0), p.y / p.h.max(1.0)), tx.mods().cmd) {
        return;
    }
    if takes_focus {
        tx.focus_when_shown(s.screen_key(id), false);
    }
    tx.request_poll();
}

/// [`look`]'s decision, the pointer at `frac` of pane `id`'s screen across and down: true when
/// the move went to a head (the pane taking focus for a ⌘ move over its headset) or became a gaze.
pub fn look_at<S: Host>(s: &mut S, id: PaneId, (fx, fy): (f32, f32), command: bool) -> bool {
    let at = |s: &S| {
        let (w, h) = s.head_screen_size();
        (fx * w as f32, fy * h as f32)
    };
    if !shows_window_device(s, id) {
        if !command || !pane_headset(s, id) || !s.focus_now(id) {
            return false;
        }
        crate::vision_nav::command_move(s, at(s), true);
        return true;
    }
    let at = at(s);
    if crate::vision_nav::command_move(s, at, command) {
        return true;
    }
    if crate::vision_nav::wants_hover(s) {
        s.push_input(crate::Input::Hover(at.0, at.1));
        return true;
    }
    false
}

/// The pointer coming over or leaving pane `id`'s flat screen: over a headset the status line
/// says how to look around; leaving ends a ⌘ look.
pub fn hovered<S: Host>(s: &mut S, id: PaneId, inside: bool) {
    if !inside {
        crate::vision_nav::left(s);
    } else if pane_headset(s, id) && s.status_mut().is_none() {
        *s.status_mut() = Some(crate::vision_nav::mouse_look_hint());
    }
}

/// A pane's flat screen taking the pointer and keys, in either window: a press focuses the pane
/// and its drag goes to its device ([`Host::touch`]), its keys too ([`Host::pane_key`]), and the
/// pointer moving over it turns a headset's head or gazes ([`look`], [`hovered`]).
pub fn flat_pane<S: Host>(flat: El, id: PaneId) -> El {
    flat.focusable(true)
        .on_key(move |s: &mut S, k: &KeyEvent, tx: &mut Tx| s.pane_key(id, k, tx))
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| s.touch(id, d, tx))
        .on_pointer_move_local(move |s: &mut S, p: PointerEvent, tx: &mut Tx| look(s, id, &p, tx))
        .on_hover_change(move |s: &mut S, inside: bool, _: &mut Tx| hovered(s, id, inside))
}

/// A drag on pane `id`'s 3D slot: its press focuses the pane, then it is the 3D view's drag (a
/// touch on the drawn screen, else the camera's orbit or pan).
fn orbit(s: &mut State, id: PaneId, d: &Drag, tx: &mut Tx) {
    match d.phase {
        Phase::Down => {
            if !focus_now(s, id) {
                return;
            }
            s.split.gesture = Some(id);
        }
        _ if s.split.gesture != Some(id) => return,
        _ => {}
    }
    crate::scene::on_drag(s, d, tx.mods(), tx.clock());
    if d.phase == Phase::Up {
        s.split.gesture = None;
        tx.focus_when_shown("scene-3d", false);
    }
    tx.request_poll();
}

/// A 3D pane drawn by its own scene: what the compositor needs of it ([`scenes`]).
pub struct PaneScene {
    pub mark: u32,
    /// It is the focused pane mid-gesture: the window's own scene.
    pub focused: bool,
    pub body: std::sync::Arc<sim_body::body::Body>,
    pub size: (u32, u32),
    pub turn: Rotation,
    pub device: String,
    pub view: crate::scene::View,
}

/// Pane `p`'s body and screen, when it draws a scene of its own: a 3D pane, split, that isn't the
/// window's stage (unfocused, or focused mid-gesture), whose device is connected and has a body.
fn pane_body(s: &State, p: &Pane) -> Option<(std::sync::Arc<sim_body::body::Body>, (u32, u32), Rotation)> {
    let own = p.id != s.split.tree.focus || s.split.gesture == Some(p.id);
    if !(s.split.tree.is_split() && p.view3d && own && s.scene.view3d.supported) {
        return None;
    }
    let udid = p.device.as_deref()?;
    let info = s.devices.iter().find(|d| d.udid == udid)?;
    let ((size, turn), android) = match s.split.side.iter().find(|q| q.info.udid == udid) {
        Some(q) => (q.screen_view(), q.android.as_ref()),
        None if s.selected.as_deref() == Some(udid) && s.showing_screen() => (s.screen_view(), None),
        None => return None,
    };
    let body = crate::scene::body_with(info, android.or(s.scan.android.as_ref()))?;
    crate::scene::place(&body, size, turn)?;
    Some((body, size, turn))
}

/// The 3D panes that draw scenes of their own this frame.
pub fn scenes(s: &State) -> Vec<PaneScene> {
    let mut out = Vec::new();
    for p in s.split.tree.panes() {
        let Some((body, size, turn)) = pane_body(s, p) else { continue };
        let focused = p.id == s.split.tree.focus;
        let view = if focused {
            s.scene.view3d.view
        } else {
            s.split.views.iter().find(|(q, _)| *q == p.id).map_or_else(Default::default, |(_, v)| *v)
        };
        let device = p.device.clone().unwrap_or_default();
        out.push(PaneScene { mark: SCENE_MARK + p.id, focused, body, size, turn, device, view });
    }
    out
}

/// The window is about to select `new` (a list click, a pane focused, a drop): the focused pane
/// shows it (or the pane already showing it takes focus), the device it had moves its connection
/// to the side when a pane still shows it, and `new`'s side connection, when it has one, moves in.
pub fn before_select(s: &mut State, new: &str) {
    let old = s.selected.clone();
    let tree = &mut s.split.tree;
    if tree.focused().device.as_deref() != Some(new) {
        let focus = tree.focus;
        match tree.panes_of(new).into_iter().find(|&p| p != focus) {
            Some(p) => {
                tree.focus(p);
            }
            None => tree.focused_mut().device = Some(new.to_owned()),
        }
    }
    if old.as_deref() == Some(new) {
        return;
    }
    // Head steps, a gaze point or a look drag still waiting were meant for the device being left,
    // and so were the pointer samples queued over its screen (a gaze's hover among them): they
    // never go to the next one, even when it is a headset too.
    s.nav.forget();
    s.inputs.retain(|i| !i.on_screen());
    if let Some(old) = old
        && !s.split.tree.panes_of(&old).is_empty()
        && !s.popouts.is_open(&old)
    {
        park(s);
    }
    if let Some(i) = s.split.side.iter().position(|p| p.info.udid == new) {
        let p = s.split.side.remove(i);
        unpark(s, p);
    }
}

/// Moves the window's connection (its selected device's) to the side, for a pane that isn't
/// focused to keep showing.
fn park(s: &mut State) {
    let Some(info) = s.selected_info().cloned() else { return };
    if s.live.is_none() && s.screen.is_none() && !s.offline_screen {
        return;
    }
    if let Some((button, _)) = s.held.take()
        && let Some(l) = &s.live
    {
        crate::controls::press(l, &mut s.status, button, Direction::Up);
    }
    crate::stylus_off(s);
    s.live.iter().for_each(|l| {
        l.shared.leave_carplay();
    });
    let size = s.screen_size();
    let p = Popped {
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
    // The next device presents into a surface of its own.
    if let Some(w) = &s.waker {
        s.native.set_waker(w.clone());
    }
    s.sized_for = None;
    s.split.side.retain(|q| q.info.udid != p.info.udid);
    s.split.side.push(p);
}

/// Makes a side connection the window's: the focused pane's device, connected already.
fn unpark(s: &mut State, mut p: Popped) {
    let udid = p.info.udid.clone();
    if p.stopped() {
        p.let_go();
    }
    if !s.offline {
        if let Some((button, _)) = s.held.take()
            && let Some(l) = &s.live
        {
            crate::controls::press(l, &mut s.status, button, Direction::Up);
        }
        crate::stylus_off(s);
        // What the window showed and no pane does: paused (Android) or closed (iOS), as a
        // switch away always does.
        s.pause_screen();
        s.live = None;
        if let Some(live) = &p.live {
            s.debug.data_path = Some(live.data_path());
            s.debug.aim(&udid, false);
            s.debug.reload(&udid);
        } else if p.screen.is_some() {
            s.debug.aim(&udid, true);
            s.debug.reload(&udid);
        }
    } else {
        s.pixels = p.pixels.clone();
        s.offline_turn = p.turn;
    }
    s.live = p.live;
    s.screen = p.screen;
    s.native = p.native;
    s.shape = p.shape;
    s.offline_size = p.size;
    s.sized_for = None;
}

/// Lets go of a side connection no pane shows: an Android screen is paused (kept for a switch
/// back, as the window's own are), an iOS connection closes.
pub fn release(s: &mut State, mut p: Popped) {
    if let Some(mut screen) = p.screen.take()
        && screen.alive()
    {
        screen.pause();
        s.paused.retain(|q| q.screen.udid != screen.udid);
        s.paused.push(crate::Paused { screen, shape: p.shape, size: p.size });
        if s.paused.len() > crate::PAUSED_LIMIT {
            s.paused.remove(0);
        }
    }
}

/// Drops the side connections no unfocused pane needs: a device off screen, the window's own
/// selection, one out in its own window, one that stopped.
fn prune(s: &mut State) -> bool {
    let wanted = |s: &State, udid: &str| s.split.tree.shows(udid) && s.selected.as_deref() != Some(udid) && !s.popouts.is_open(udid);
    s.split
        .connecting
        .retain(|c| c.to.is_some() || (s.split.tree.shows(&c.info.udid) && s.selected.as_deref() != Some(c.info.udid.as_str())));
    if s.split.side.is_empty() {
        return false;
    }
    let listed = !s.devices.is_empty();
    let mut keep = Vec::new();
    let mut changed = false;
    for p in std::mem::take(&mut s.split.side) {
        let udid = p.info.udid.clone();
        let running = !listed || s.devices.iter().any(|d| d.udid == udid && d.state == DeviceState::Booted);
        if wanted(s, &udid) && running && !p.stopped() && !keep.iter().any(|q: &Popped| q.info.udid == udid) {
            keep.push(p);
        } else {
            changed = true;
            release(s, p);
        }
    }
    s.split.side = keep;
    changed
}

/// Connects a device an unfocused pane shows: an iOS device's capture into a surface of its own, an
/// Android device's display stream (resumed when it was paused).
pub fn connect_side(s: &mut State, info: &DeviceInfo) -> Result<Option<Popped>, String> {
    let waker = s.waker.clone().ok_or("the window hasn't set up")?;
    let shape = info.kind().map_or(Shape::Rounded, |k| k.profile().shape);
    let backend = s.android_backend.clone();
    let (p_shape, p_size) = (shape, (1206, 2622));
    let mut p = Popped {
        info: info.clone(),
        live: None,
        screen: None,
        native: NativeSurface::new(),
        pixels: Pixels::new(),
        size: (1206, 2622),
        turn: Rotation::Deg0,
        shape,
        backend: backend.clone(),
        scene_frames: None,
        android: None,
    };
    match info.platform {
        Platform::Ios => {
            if !matches!(s.ctx, Some(Ok(_))) {
                s.ctx = Some(crate::device::open_context().map_err(|e| e.message));
            }
            let ctx = match &s.ctx {
                Some(Ok(ctx)) => ctx,
                Some(Err(e)) => return Err(e.clone()),
                None => return Err("no simulator service".into()),
            };
            p.native.set_waker(waker.clone());
            let live = crate::device::Live::connect(ctx, &info.udid, p.native.clone(), waker)?;
            live.set_visible(s.visible);
            p.live = Some(live);
        }
        Platform::Android => {
            let backend = backend.ok_or("no Android backend")?;
            let console =
                work::Worker::start("simee-android-console", android::lookup(backend.clone(), info.udid.clone()), s.outbox.clone());
            if let Some(i) = s.paused.iter().position(|q| q.screen.udid == info.udid) {
                let mut q = s.paused.remove(i);
                q.screen.resume(console, s.visible);
                if q.screen.alive() {
                    (p.shape, p.size) = (q.shape, q.size);
                    p.screen = Some(q.screen);
                    return Ok(Some(p));
                }
                return Err(format!("{} stopped", info.name));
            }
            // The AVD's config and its display socket are read off the UI thread, as the main
            // window's own connection reads them on the scanner's.
            let slot: Arc<Mutex<Option<Result<Linked, String>>>> = Arc::default();
            let (out, udid, name, wake) = (slot.clone(), info.udid.clone(), info.name.clone(), s.waker.clone());
            let spawned = std::thread::Builder::new().name("simee-split-connect".into()).spawn(move || {
                let linked = (|| {
                    let device = backend.device(&udid)?;
                    let mut shape = p_shape;
                    if let Ok(profile) = device.profile() {
                        shape = profile.shape;
                    }
                    let size = device.screen_size().unwrap_or(p_size);
                    let dir = device.avd.as_ref().map(|a| a.dir.clone()).ok_or_else(|| format!("{name} has no AVD folder"))?;
                    let screen = android::Screen::open(&udid, dir, android::stream_max_width(size), console, android::surfaces_wanted())?;
                    Ok(Linked { screen, shape, size, device })
                })();
                if let Ok(mut o) = out.lock() {
                    *o = Some(linked);
                }
                if let Some(w) = wake {
                    w();
                }
            });
            if let Err(e) = spawned {
                return Err(format!("{}: {e}", info.name));
            }
            s.split.connecting.push(Connecting { info: info.clone(), to: None, slot });
            return Ok(None);
        }
    }
    Ok(Some(p))
}

/// Connects the devices unfocused panes show that have no connection yet, and takes in the ones
/// whose threads are done.
fn connect_missing(s: &mut State, t: f64) -> bool {
    let mut changed = take_connected(s, t);
    s.split.failed.retain(|(_, at)| t - at < RETRY);
    if !s.split.tree.is_split() {
        return changed;
    }
    // Only a device still to connect is cloned out: a settled stage allocates nothing here.
    let mut missing: Vec<DeviceInfo> = Vec::new();
    s.split.tree.each_pane(|p| {
        let Some(udid) = p.device.as_deref() else { return };
        if s.selected.as_deref() == Some(udid)
            || s.split.side.iter().any(|q| q.info.udid == udid)
            || s.split.connecting.iter().any(|c| c.info.udid == udid)
            || s.popouts.is_open(udid)
            || s.split.failed.iter().any(|(u, _)| u == udid)
            || missing.iter().any(|d| d.udid == udid)
        {
            return;
        }
        if let Some(info) = s.devices.iter().find(|d| d.udid == udid && d.state == DeviceState::Booted) {
            missing.push(info.clone());
        }
    });
    for info in missing {
        match connect_side(s, &info) {
            Ok(Some(p)) => {
                s.split.side.push(p);
                changed = true;
            }
            Ok(None) => {}
            Err(e) => {
                s.split.failed.push((info.udid.clone(), t));
                s.status = Some(format!("{}: {e}", info.name));
                changed = true;
            }
        }
    }
    changed
}

/// Connects a device for pop-out `key` (#1459): as [`connect_side`], and an Android display made on
/// its thread goes to that window when it's ready.
pub fn connect_for_window(s: &mut State, info: &DeviceInfo, key: &str) -> Result<Option<Popped>, String> {
    let made = connect_side(s, info)?;
    if made.is_none()
        && let Some(c) = s.split.connecting.iter_mut().rev().find(|c| c.info.udid == info.udid)
    {
        c.to = Some(key.to_owned());
    }
    Ok(made)
}

/// Android connections their threads finished: a screen joins the side connections, a failure is
/// retried after [`RETRY`] like any other.
fn take_connected(s: &mut State, t: f64) -> bool {
    if s.split.connecting.is_empty() {
        return false;
    }
    let mut changed = false;
    let mut waiting = Vec::new();
    for c in std::mem::take(&mut s.split.connecting) {
        let done = c.slot.lock().ok().and_then(|mut o| o.take());
        let Some(done) = done else {
            waiting.push(c);
            continue;
        };
        changed = true;
        match done {
            Ok(link) => {
                link.screen.set_visible(s.visible);
                let p = Popped {
                    info: c.info,
                    live: None,
                    screen: Some(link.screen),
                    native: NativeSurface::new(),
                    pixels: Pixels::new(),
                    size: link.size,
                    turn: Rotation::Deg0,
                    shape: link.shape,
                    backend: s.android_backend.clone(),
                    scene_frames: None,
                    android: Some(link.device),
                };
                match c.to {
                    Some(key) => crate::popout::deliver(s, &key, p),
                    None => s.split.side.push(p),
                }
            }
            Err(e) => {
                s.split.failed.push((c.info.udid.clone(), t));
                s.status = Some(format!("{}: {e}", c.info.name));
            }
        }
    }
    s.split.connecting = waiting;
    changed
}

/// The window was hidden or shown: side screens read frames only while it shows.
pub fn set_visible(s: &State, visible: bool) {
    for p in &s.split.side {
        p.live.iter().for_each(|l| l.set_visible(visible));
        p.screen.iter().for_each(|sc| sc.set_visible(visible));
    }
}

/// Every poll, after the actions: the focused pane follows the selection, the window's 3D view
/// follows the focused pane, side connections are made and let go, and the tree is saved.
pub fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    s.split.listed = !s.devices.is_empty();
    // A selection made elsewhere (a scan resolving it, a pop-out moving on): the focused pane
    // shows it, or the pane already showing it takes focus. An empty pane focused in a split
    // stays empty.
    if let Some(sel) = s.selected.clone() {
        let focused = s.split.tree.focused().device.clone();
        if focused.as_ref() != Some(&sel) && (focused.is_some() || !s.split.tree.is_split()) {
            let tree = &mut s.split.tree;
            match tree.panes_of(&sel).first() {
                Some(&p) => {
                    tree.focus(p);
                }
                None => tree.focused_mut().device = Some(sel),
            }
            changed = true;
        }
    }
    // Each pane's 2D or 3D: a pane taking focus sets the window's view; then the view's toggle
    // (⌘3, the toolbar) is the focused pane's.
    let focus = s.split.tree.focus;
    if s.split.synced_focus != Some(focus) {
        let old = s.split.synced_focus;
        if old.is_none() && !s.split.tree.is_split() {
            s.split.synced_focus = Some(focus);
            s.split.tree.focused_mut().view3d = s.scene.view3d.on;
        } else {
            focus_moved(s, old);
            tx.instant();
            changed = true;
        }
    } else if s.split.tree.focused().view3d != s.scene.view3d.on {
        s.split.tree.focused_mut().view3d = s.scene.view3d.on;
    }
    // Each pane's own camera: its motion's frames, then nothing; a closed pane's goes. The
    // rectangle of a pane that closed goes with it.
    let tree = &s.split.tree;
    s.split.views.retain(|(p, _)| tree.has_pane(*p) && *p != focus);
    s.split.rects.retain(|(p, _)| tree.has_pane(*p));
    for (_, v) in &mut s.split.views {
        if v.step(t) {
            changed = true;
            if v.moving() {
                tx.wake_after(std::time::Duration::ZERO);
                crate::scene::environment::ask_frame();
            }
        }
    }
    if s.split.tree.is_split() {
        let window = s.scene.view3d.view;
        keep_cameras(&mut s.split, Some(&window));
    }
    changed |= crate::scene::pane_env::poll(s, t, tx);
    changed |= prune(s);
    if !s.offline {
        changed |= connect_missing(s, t);
        if !s.split.failed.is_empty() {
            tx.wake_after(std::time::Duration::from_secs_f64(RETRY));
        }
    }
    // A side screen's first frame or turn changes its box. Compared in place: nothing is
    // allocated unless one did change.
    let unchanged = s.split.drawn.len() == s.split.side.len()
        && s.split.side.iter().zip(&s.split.drawn).all(|(p, (udid, size, turn))| {
            let (now_size, now_turn) = p.screen_view();
            p.info.udid == *udid && now_size == *size && now_turn == *turn
        });
    if !unchanged {
        s.split.drawn = s
            .split
            .side
            .iter()
            .map(|p| {
                let (size, turn) = p.screen_view();
                (p.info.udid.clone(), size, turn)
            })
            .collect();
        changed = true;
    }
    // Saved while split; one pane is the window as it always was. Compared with the saved tree
    // where it lies: the tree is cloned only when it differs.
    if s.split.tree.is_split() {
        if s.prefs.current.stage_splits.get(MAIN) != Some(&s.split.tree) {
            s.prefs.current.stage_splits.insert(MAIN.into(), s.split.tree.clone());
        }
    } else if s.prefs.current.stage_splits.contains_key(MAIN) {
        s.prefs.current.stage_splits.remove(MAIN);
    }
    changed
}

/// A pane's saved pose as a camera at rest (`scene::View`).
pub fn view_of(p: Pose) -> crate::scene::View {
    let mut v = crate::scene::View::default();
    let camera =
        crate::scene::Camera { yaw: p.yaw, pitch: p.pitch, zoom: p.zoom, pan: p.pan, one_to_one: p.one_to_one, ..Default::default() };
    v.camera = crate::scene::Motion::still(camera);
    v.flip = crate::scene::Motion::still(p.flip);
    v.spin = crate::scene::Motion::still(p.spin);
    v
}

/// Where a camera comes to rest: its motions' ends, as the settings keep it.
pub fn pose_of(v: &crate::scene::View) -> Pose {
    let c = v.camera.target();
    Pose { yaw: c.yaw, pitch: c.pitch, zoom: c.zoom, pan: c.pan, one_to_one: c.one_to_one, flip: v.flip.target(), spin: v.spin.target() }
}

/// Each pane's camera in the tree, so the saved layout brings it back (#1460): a pane with a
/// saved pose and no camera yet (just launched, or just moved to its place) gets one made from it,
/// and every camera at rest is written back. One mid-drag or mid-motion is left until it settles,
/// so an orbit doesn't rewrite the settings every frame. `window` is the focused pane's camera
/// when it is the window's own (the main window's), kept once the pane is 3D or already had one; a
/// pop-out's panes all keep theirs in `views`. Allocates nothing.
pub fn keep_cameras(sv: &mut SplitView, window: Option<&crate::scene::View>) {
    let focus = sv.tree.focus;
    let own = |id: PaneId| window.is_some() && id == focus;
    let SplitView { tree, views, .. } = sv;
    tree.each_pane(|p| {
        if let Some(pose) = p.camera
            && !own(p.id)
            && !views.iter().any(|(q, _)| *q == p.id)
        {
            views.push((p.id, view_of(pose)));
        }
    });
    tree.each_pane_mut(|p| {
        let view = match own(p.id) {
            true => window.filter(|_| p.view3d || p.camera.is_some()),
            false => views.iter().find(|(q, _)| *q == p.id).map(|(_, v)| v),
        };
        if let Some(v) = view.filter(|v| !v.grabbing() && !v.moving()) {
            let pose = pose_of(v);
            if p.camera != Some(pose) {
                p.camera = Some(pose);
            }
        }
    });
}

// ----- keys ---------------------------------------------------------------------------------------

/// The arrow key's edge, and its name in a chord.
fn arrow(k: &Key) -> Option<(Edge, &'static str)> {
    match k {
        Key::Left => Some((Edge::Left, "left")),
        Key::Right => Some((Edge::Right, "right")),
        Key::Up => Some((Edge::Top, "up")),
        Key::Down => Some((Edge::Bottom, "down")),
        _ => None,
    }
}

/// The room the tree is laid out in, for moving focus: the stage as last laid out.
fn room(sv: &SplitView) -> [f32; 4] {
    sv.stage_rect.unwrap_or([0.0, 0.0, 1000.0, 800.0])
}

/// ⌘D splits right, ⌘⇧D below; ⌘⌥W closes the focused pane; ⌘⌥ and an arrow focuses the pane that
/// way, with ⇧ swaps with it. On Windows, Ctrl+Shift+W closes, Alt and an arrow focuses and
/// Alt+Shift swaps ([`shortcut_label`]: Ctrl+Alt is AltGr there). The same in every window. Matched as chords, where ⌘ is the platform's
/// primary key: off macOS that is Ctrl, and a key event reports `ctrl` with `cmd`, so comparing the
/// flags (`cmd && !ctrl`) never matched there, from a keyboard or a script (#1547).
pub fn on_key<S: Host>(s: &mut S, k: &KeyEvent, tx: &mut Tx) -> bool {
    let is = |spec: &str| shortcut_label::matches_tx(spec, k, tx);
    let focus = s.sv().tree.focus;
    let split = s.sv().tree.is_split();
    // The direction is the matched action's, not Shift's: either may be rebound to any chord.
    let split_to = if is(SPLIT_RIGHT.spelling()) {
        Some(Edge::Right)
    } else if is(SPLIT_DOWN.spelling()) {
        Some(Edge::Bottom)
    } else {
        None
    };
    let done = if let Some(edge) = split_to {
        s.split_pane(focus, edge);
        true
    } else if split && is(CLOSE_PANE.spelling()) {
        s.close_pane(focus);
        true
    } else if let Some((edge, name)) = arrow(&k.key).filter(|_| split) {
        let swap = is(&shortcut_label::swap_pane(name));
        if !swap && !is(&shortcut_label::focus_pane(name)) {
            return false;
        }
        if let Some(to) = s.sv().tree.neighbor(focus, edge, room(s.sv())) {
            if swap {
                s.move_pane(focus, to, Zone::Center);
            } else {
                s.focus_pane(to);
            }
        }
        true
    } else {
        false
    };
    if done {
        tx.request_poll();
    }
    done
}

// ----- the window a tree is in ------------------------------------------------------------------

/// What a window that holds a split tree does for its panes (#1459): the main window ([`State`])
/// and every pop-out (`popout::Window`) implement it, so the panes, their titles, dividers, menus,
/// drops and 3D slots are drawn and handled by the same code in each.
pub trait Host: crate::vision_nav::Host + Sized + 'static {
    fn sv(&self) -> &SplitView;
    fn sv_mut(&mut self) -> &mut SplitView;
    fn dark(&self) -> bool;
    /// A device's name for a pane title.
    fn name_of(&self, udid: &str) -> String;
    /// A device as the window last heard of it.
    fn info_of(&self, udid: &str) -> Option<&DeviceInfo>;
    fn split_pane(&mut self, id: PaneId, edge: Edge);
    fn close_pane(&mut self, id: PaneId);
    fn focus_pane(&mut self, id: PaneId);
    fn toggle_pane_3d(&mut self, id: PaneId);
    /// Pane `from` dropped on pane `to` of the same window ([`Tree::move_pane`]).
    fn move_pane(&mut self, from: PaneId, to: PaneId, zone: Zone);
    /// A drag dropped on one of this window's panes.
    fn drop_on(&mut self, source: Source, pane: PaneId, zone: Zone);
    /// A drag let go outside this window, at a desktop point (#1459).
    fn drop_outside(&mut self, source: Source, at: (i32, i32));
    /// A drag let go at `at` (window points) over one of the window's device-group tabs (#1352):
    /// whether a tab took it. Only the main window has tabs.
    fn drop_on_tab(&mut self, _source: &Source, _at: [f32; 2]) -> bool {
        false
    }
    /// The other windows a pane can move to, by key, with their names (the pane menu's Move to).
    fn other_windows(&self) -> Vec<(String, String)>;
    /// Moves pane `id` to the window `key` names, or a new one (#1459).
    fn move_to_window(&mut self, id: PaneId, key: Option<String>);
    /// Queues an action of the window's (a pane's Boot).
    fn queue(&mut self, a: Action);
    /// Pane `id`'s 3D camera.
    fn pane_view(&self, id: PaneId) -> crate::scene::View;
    fn pane_view_mut(&mut self, id: PaneId) -> &mut crate::scene::View;
    /// A drag on pane `id`'s 3D slot.
    fn orbit(&mut self, id: PaneId, d: &Drag, tx: &mut Tx);
    /// A key on pane `id`'s screen: the panes' shortcuts, else its device's (focusing it first).
    fn pane_key(&mut self, id: PaneId, k: &KeyEvent, tx: &mut Tx) -> bool;
    /// The second device standing beside `udid` in its scene, if one does (#1460).
    fn companion(&self, _udid: &str) -> Option<&crate::scene::Companion> {
        None
    }
    /// The environment `udid`'s 3D pane is lit by, if any (#1460).
    fn lit(&self, udid: &str) -> Option<&sim_body::environment::Resolved> {
        self.sv().envs.resolved(udid)
    }
    /// A drag on pane `id`'s flat screen: its press focuses the pane, and it goes to its device.
    fn touch(&mut self, id: PaneId, d: &Drag, tx: &mut Tx);
    /// Focuses pane `id` now, within the gesture that asked: true when the window's device is
    /// then the pane's, so what follows reaches that device and no other.
    fn focus_now(&mut self, id: PaneId) -> bool;
    /// The element keys go to once pane `id` has focus: the window's stage screen.
    fn screen_key(&self, id: PaneId) -> String;
    /// Queues a pointer sample for the window's device (a Vision Pro's gaze).
    fn push_input(&mut self, input: crate::Input);
    /// Opens the compare sheet on pane `id`'s device (#2499): only the main window has it.
    fn compare(&mut self, _id: PaneId) {}
    fn can_compare(&self) -> bool {
        false
    }
}

impl Host for State {
    fn sv(&self) -> &SplitView {
        &self.split
    }

    fn sv_mut(&mut self) -> &mut SplitView {
        &mut self.split
    }

    fn dark(&self) -> bool {
        self.dark
    }

    fn name_of(&self, udid: &str) -> String {
        name_of(self, udid)
    }

    fn info_of(&self, udid: &str) -> Option<&DeviceInfo> {
        self.devices.iter().find(|d| d.udid == udid)
    }

    fn split_pane(&mut self, id: PaneId, edge: Edge) {
        split_pane(self, id, edge);
    }

    fn close_pane(&mut self, id: PaneId) {
        close_pane(self, id);
    }

    fn focus_pane(&mut self, id: PaneId) {
        focus_pane(self, id);
    }

    fn toggle_pane_3d(&mut self, id: PaneId) {
        toggle_pane_3d(self, id);
    }

    fn move_pane(&mut self, from: PaneId, to: PaneId, zone: Zone) {
        self.split.tree.move_pane(from, to, zone);
        after_tree_change(self);
    }

    fn drop_on(&mut self, source: Source, pane: PaneId, zone: Zone) {
        drop_on(self, source, pane, zone);
    }

    fn drop_outside(&mut self, source: Source, at: (i32, i32)) {
        crate::popout::drop_outside_main(self, source, at);
    }

    fn drop_on_tab(&mut self, source: &Source, at: [f32; 2]) -> bool {
        match source {
            Source::Device(udid) => crate::tabs::drop(self, udid, at),
            Source::Pane(_) => false,
        }
    }

    fn other_windows(&self) -> Vec<(String, String)> {
        self.popouts.hub.borrow().windows_for(crate::windows::MAIN)
    }

    fn move_to_window(&mut self, id: PaneId, key: Option<String>) {
        crate::popout::move_from_main(self, Source::Pane(id), key, None, None);
    }

    fn compare(&mut self, id: PaneId) {
        crate::compare::open(self, id);
    }

    fn can_compare(&self) -> bool {
        true
    }

    fn queue(&mut self, a: Action) {
        self.actions.push(a);
    }

    fn pane_view(&self, id: PaneId) -> crate::scene::View {
        if id == self.split.tree.focus {
            return self.scene.view3d.view;
        }
        self.split.views.iter().find(|(q, _)| *q == id).map_or_else(Default::default, |(_, v)| *v)
    }

    fn pane_view_mut(&mut self, id: PaneId) -> &mut crate::scene::View {
        view_mut(self, id)
    }

    fn orbit(&mut self, id: PaneId, d: &Drag, tx: &mut Tx) {
        orbit(self, id, d, tx);
    }

    fn pane_key(&mut self, id: PaneId, k: &KeyEvent, tx: &mut Tx) -> bool {
        pane_key(self, id, k, tx)
    }

    fn companion(&self, udid: &str) -> Option<&crate::scene::Companion> {
        crate::scene::companion_for(self, udid)
    }

    fn lit(&self, udid: &str) -> Option<&sim_body::environment::Resolved> {
        crate::scene::pane_env::resolved_for(self, udid)
    }

    fn touch(&mut self, id: PaneId, d: &Drag, tx: &mut Tx) {
        touch(self, id, d, tx);
    }

    fn focus_now(&mut self, id: PaneId) -> bool {
        focus_now(self, id)
    }

    /// Once focused, the pane is the stage's own screen.
    fn screen_key(&self, _: PaneId) -> String {
        "device-screen".into()
    }

    fn push_input(&mut self, input: crate::Input) {
        self.inputs.push(input);
    }
}

// ----- drag and drop ----------------------------------------------------------------------------

/// The pane and zone under `at` (window points): any pane's while split; the stage's one pane
/// otherwise.
pub fn target_at<S: Host>(s: &S, at: [f32; 2]) -> Option<(PaneId, Zone)> {
    let sv = s.sv();
    if sv.tree.is_split() {
        return sv.rects.iter().find_map(|&(id, r)| split::zone_at(r, at).map(|z| (id, z)));
    }
    sv.stage_rect.and_then(|r| split::zone_at(r, at)).map(|z| (sv.tree.focus, z))
}

/// A drag of `source`: past [`SLOP`] it carries it, its target following the pointer; letting go
/// over a pane drops it there ([`Host::drop_on`]), and outside the window on another window or
/// none ([`Host::drop_outside`], #1459). Escape cancels.
pub fn drag<S: Host>(s: &mut S, source: Source, d: &Drag) {
    match d.phase {
        Phase::Down => {}
        Phase::Move => {
            if s.sv().drag.is_none() && d.dx.abs().max(d.dy.abs()) < SLOP {
                return;
            }
            let at = d.window_point();
            let target = target_at(s, at).filter(|t| !is_noop(s, &source, *t));
            s.sv_mut().drag = Some(Dragging { source, at, target });
        }
        Phase::Up => {
            let Some(g) = s.sv_mut().drag.take() else { return };
            if d.cancelled() {
                return;
            }
            // Onto a group's tab, the device moves into that group (#1352).
            if s.drop_on_tab(&g.source, d.window_point()) {
                return;
            }
            match target_at(s, d.window_point()).or(g.target) {
                Some((pane, zone)) => s.drop_on(g.source, pane, zone),
                None => {
                    if let Some(at) = d.screen_point() {
                        s.drop_outside(g.source, at);
                    }
                }
            }
        }
    }
}

/// A drop that would change nothing: a pane onto itself.
fn is_noop<S: Host>(s: &S, source: &Source, (pane, _): (PaneId, Zone)) -> bool {
    match source {
        Source::Pane(from) => *from == pane || !s.sv().tree.is_split(),
        Source::Device(_) => false,
    }
}

/// Drops `source` on `pane` at `zone` ([`Tree::drop_device`], [`Tree::move_pane`]). A device out
/// in a pop-out comes from that window, with its connection (#1459).
pub fn drop_on(s: &mut State, source: Source, pane: PaneId, zone: Zone) {
    match source {
        Source::Device(udid) => {
            if s.popouts.is_open(&udid) {
                crate::popout::recall(s, &udid, Some((pane, zone)));
                return;
            }
            s.split.tree.drop_device(pane, zone, &udid);
        }
        Source::Pane(from) => {
            s.split.tree.move_pane(from, pane, zone);
        }
    }
    after_tree_change(s);
}

/// The drop highlight over the one-pane stage, while a drag is over it.
pub fn stage_highlight<S: Host>(s: &S, t: Theme) -> Option<El> {
    let sv = s.sv();
    if sv.tree.is_split() {
        return None;
    }
    let [x, y, w, h] = sv.stage_rect?;
    highlight(s, sv.tree.focus, [x, y, w, h], t)
}

/// The highlight of the zone a drag would drop in, over pane `id` at `rect` (window points),
/// pinned inside it.
fn highlight<S: Host>(s: &S, id: PaneId, [_, _, w, h]: [f32; 4], t: Theme) -> Option<El> {
    let (pane, zone) = s.sv().drag.as_ref()?.target?;
    if pane != id {
        return None;
    }
    let [zx, zy, zw, zh] = split::zone_rect([0.0, 0.0, w, h], zone);
    let accent = tok::accent(0, s.dark());
    let label = match zone {
        Zone::Center => "Show here".to_owned(),
        Zone::Edge(e) => format!("Split {}", e.label()),
    };
    Some(
        col()
            .key(format!("pane-drop-{id}"))
            .pin(Some(zx), Some(zy), Some((w - zx - zw).max(0.0)), Some((h - zy - zh).max(0.0)))
            .radius(radius::MD)
            .fill(accent.alpha(0.18))
            .border(2.0, accent)
            .center()
            .child(text(label).font(type_::LABEL).color(t.text)),
    )
}

/// What follows the pointer during a drag: the device's or the pane's name.
pub fn ghost<S: Host>(s: &S, t: Theme) -> Option<El> {
    let g = s.sv().drag.as_ref()?;
    let name = match &g.source {
        Source::Device(udid) => s.name_of(udid),
        Source::Pane(id) => s.sv().tree.pane(*id).and_then(|p| p.device.as_deref()).map_or_else(|| "Empty pane".into(), |u| s.name_of(u)),
    };
    Some(
        row()
            .key("split-drag-ghost")
            .absolute(g.at[0] + 14.0, g.at[1] + 10.0)
            .h(24.0)
            .px(10.0)
            .center_y()
            .radius(radius::SM)
            .fill(t.card)
            .border(1.0, t.card_border)
            .child(text(name).font(type_::LABEL).color(t.text)),
    )
}

// ----- view ---------------------------------------------------------------------------------------

/// The stage's body: `focused` (the stage as it always was) alone with one pane; the tree of
/// panes, `focused` in the focused one, while split.
pub fn stage_body(s: &State, focused: El, t: Theme) -> El {
    if !s.split.tree.is_split() {
        return focused;
    }
    let mut focused = Some(focused);
    tree_body(s, &mut |s: &State, p: &Pane| pane(s, p, &mut focused, t))
}

/// A window's tree of panes, each drawn by `pane`.
pub fn tree_body<S: Host>(s: &S, pane: &mut dyn FnMut(&S, &Pane) -> El) -> El {
    let kit = Kit::neutral(s.dark());
    node(s, &s.sv().tree.root, String::new(), &kit, pane).key("split-root").w_full().grow(1.0).min_h(0.0).min_w(0.0)
}

/// A split is rune-kit's two-pane [`SplitPane`] (#851), nested as the tree is: its divider is the
/// 6 pt gap between the panes, drawn as nothing; a drag sets the split's share and Escape puts it
/// back. The kit holds drags, keys and assistive steps to [`split::MIN_PANE`] per pane, and with
/// `MinApplies::Changes` leaves the drawn share alone: a pane keeps the share it has when a narrow
/// window leaves it less than the minimum (#1545), and the tree's geometry ([`Tree::layout`])
/// stays what is on screen.
fn node<S: Host>(s: &S, n: &Node, path: String, kit: &Kit, pane: &mut dyn FnMut(&S, &Pane) -> El) -> El {
    match n {
        Node::Pane(p) => pane(s, p),
        Node::Split(sp) => {
            let first = node(s, &sp.first, format!("{path}0"), kit, pane);
            let second = node(s, &sp.second, format!("{path}1"), kit, pane);
            let axis = match sp.axis {
                Axis::Row => SplitAxis::Horizontal,
                Axis::Column => SplitAxis::Vertical,
            };
            SplitPane::new(axis, sp.ratio, first, second)
                .key(format!("split-{path}"))
                .handle_key(format!("split-divider-{path}"))
                .divider_width(split::DIVIDER)
                .handle_size(split::DIVIDER)
                .divider_color(Color::TRANSPARENT)
                .active_color(Color::TRANSPARENT)
                .label("Pane divider")
                .help("Drag to resize the panes")
                .min_sizes(split::MIN_PANE, split::MIN_PANE)
                .min_applies(MinApplies::Changes)
                .on_change(move |s: &mut S, ratio: f32| {
                    s.sv_mut().tree.set_ratio(&path, ratio);
                })
                .build(kit)
        }
    }
}

/// A small icon button in a pane's title.
fn title_button<S: Host>(key: String, glyph: &'static Icon, label: &str, on: bool, t: Theme, press: impl Fn(&mut S) + 'static) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .help(label.to_owned())
        .checked(on)
        .h(22.0)
        .px(5.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { Color::TRANSPARENT })
        .hover(t.hover)
        .on_press(press)
        .child(rune::icon(glyph, 13.0).color(t.text))
}

/// The platform badge's text of a pane's device (`iPadOS`), if it has one listed.
fn platform_of<S: Host>(s: &S, p: &Pane) -> Option<&'static str> {
    p.device.as_deref().and_then(|u| s.info_of(u)).map(crate::view::platform_name)
}

/// The environment a 3D pane's device is lit by (#1460), if it is in 3D.
fn lit_of<'a, S: Host>(s: &'a S, p: &Pane) -> Option<&'a sim_body::environment::Resolved> {
    p.device.as_deref().filter(|_| p.view3d).and_then(|u| s.lit(u))
}

/// What a pane's title has room for at the pane's width as last laid out (#1545): the rest is in
/// its menu.
fn title_fit<S: Host>(s: &S, p: &Pane) -> split::TitleFit {
    // The pane's frame: its focused border is 1.5 pt each side.
    let width = s.sv().rects.iter().find(|(q, _)| *q == p.id).map(|(_, r)| r[2] - 3.0);
    split::title_fit(width, platform_of(s, p).map(|b| b.chars().count()), lit_of(s, p).map(|r| r.name.chars().count()))
}

/// A pane's title: its device's name (a press focuses it, a drag moves it), its platform, its 2D/3D
/// toggle, the split buttons, its menu and Close. A narrow pane's name truncates and the items
/// between it and the menu go into the menu ([`split::title_fit`]), then Close (the menu has it);
/// the menu's button stays down to [`split::TITLE_BUTTON_MIN`].
fn title<S: Host>(s: &S, p: &Pane, t: Theme) -> El {
    let id = p.id;
    let sv = s.sv();
    let focused = id == sv.tree.focus;
    let fit = title_fit(s, p);
    let name = p.device.as_deref().map_or_else(|| "Empty pane".to_owned(), |u| s.name_of(u));
    let platform = p
        .device
        .as_deref()
        .and_then(|u| s.info_of(u))
        .filter(|_| fit.badge)
        .map(|d| crate::view::platform_badge(d, t).key(format!("pane-badge-{id}")).truncate());
    let label3d = if p.view3d { "Show in 2D" } else { "Show in 3D" };
    let help3d = if p.view3d && !focused { "3D: shown in 3D while this pane is focused" } else { label3d };
    let view3d = fit.view3d.then(|| {
        title_button(format!("pane-3d-{id}"), &crate::view::CUBE, label3d, p.view3d, t, move |s: &mut S| s.toggle_pane_3d(id))
            .help(help3d.to_owned())
    });
    // The environment this pane's device is lit by in 3D (#1460): each pane its own device's.
    let lit = lit_of(s, p).filter(|_| fit.env).map(|r| {
        text(r.name)
            .key(format!("pane-env-{id}"))
            .label(format!("Environment: {}", r.describe()))
            .help(format!("Lit by this device's environment: {}", r.describe()))
            .font(type_::LABEL)
            .color(t.text_secondary)
            .px(6.0)
            .radius(radius::SM)
            .fill(t.control_off)
            .truncate()
    });
    let split_right = fit.split_right.then(|| {
        title_button(
            format!("pane-split-right-{id}"),
            &icons::SPLIT_RIGHT,
            &format!("Split Right ({})", SPLIT_RIGHT.label()),
            false,
            t,
            move |s: &mut S| s.split_pane(id, Edge::Right),
        )
    });
    let split_down = fit.split_down.then(|| {
        title_button(
            format!("pane-split-down-{id}"),
            &icons::SPLIT_DOWN,
            &format!("Split Below ({})", SPLIT_DOWN.label()),
            false,
            t,
            move |s: &mut S| s.split_pane(id, Edge::Bottom),
        )
    });
    let ((pad_l, pad_r), gap) = fit.padding();
    let menu = fit.menu.then(|| {
        title_button(format!("pane-more-{id}"), &crate::view::MORE, "Pane menu", sv.menu == Some(id), t, move |s: &mut S| {
            let sv = s.sv_mut();
            sv.menu = if sv.menu == Some(id) { None } else { Some(id) };
        })
    });
    row()
        .key(format!("pane-title-{id}"))
        .w_full()
        .h(TITLE_H)
        .min_h(TITLE_H)
        .pl(pad_l)
        .pr(pad_r)
        .gap(gap)
        .center_y()
        .cursor(Cursor::Grab)
        .help("Drag to move this pane onto another, to an edge, or to another window")
        .on_press(move |s: &mut S| s.focus_pane(id))
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            drag(s, Source::Pane(id), d);
            tx.request_poll();
        })
        .child(
            text(name.clone())
                .key(format!("pane-name-{id}"))
                .help(name)
                .font(type_::LABEL)
                .color(if focused { t.text } else { t.text_secondary })
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .children(platform)
        .children(lit)
        .children(view3d)
        .children(split_right)
        .children(split_down)
        .children(menu)
        .children(fit.close.then(|| {
            title_button(
                format!("pane-close-{id}"),
                &icons::CLOSE,
                &format!("Close Pane ({})", CLOSE_PANE.label()),
                false,
                t,
                move |s: &mut S| s.close_pane(id),
            )
        }))
}

/// One pane: its title over `content`, framed in the accent while it's focused, with the zone a
/// drag would drop in lit over it.
pub fn pane_frame<S: Host>(s: &S, p: &Pane, content: El, t: Theme) -> El {
    let id = p.id;
    let sv = s.sv();
    let is_focus = id == sv.tree.focus;
    let accent = tok::accent(0, s.dark());
    let rect = sv.rects.iter().find(|(p, _)| *p == id).map(|(_, r)| *r);
    col()
        .key(format!("pane-{id}"))
        .role("group")
        .label(format!("Pane {}", sv.tree.panes().iter().position(|q| q.id == id).map_or(0, |i| i + 1)))
        .radius(radius::MD)
        .border(if is_focus { 1.5 } else { 1.0 }, if is_focus { accent } else { t.separator })
        .on_layout(move |s: &mut S, r: [f32; 4]| {
            let rects = &mut s.sv_mut().rects;
            rects.retain(|(p, _)| *p != id);
            rects.push((id, r));
            // A pane narrowed past its menu's button (#1545) closes the menu it anchored.
            let sv = s.sv();
            if sv.menu == Some(id) && sv.tree.pane(id).cloned().is_some_and(|p| !title_fit(s, &p).menu) {
                s.sv_mut().menu = None;
            }
        })
        .child(title(s, p, t))
        .child(col().w_full().grow(1.0).min_h(0.0).px(8.0).pb(8.0).child(content))
        .children(rect.and_then(|r| highlight(s, id, r, t)))
}

/// A pane's body that isn't the window's own stage: what it shows, centered; a press focuses it.
pub fn pane_body_el<S: Host>(id: PaneId, shown: El) -> El {
    col().key(format!("pane-body-{id}")).w_full().grow(1.0).min_h(0.0).center().on_press(move |s: &mut S| s.focus_pane(id)).child(shown)
}

/// One pane: its title over its screen, framed in the accent while it's focused.
fn pane(s: &State, p: &Pane, focused: &mut Option<El>, t: Theme) -> El {
    let id = p.id;
    let is_focus = id == s.split.tree.focus;
    let own = is_focus && p.device.is_some() && p.device == s.selected && s.split.gesture != Some(id);
    let content = match focused.take_if(|_| own) {
        Some(body) => body,
        None => pane_body_el::<State>(id, mirror(s, p, t)),
    };
    pane_frame(s, p, content, t)
}

/// What a pane that isn't the window's focused screen shows: its device's side connection, the
/// window's own surface when it shows the selected device too, or why there's nothing.
fn mirror(s: &State, p: &Pane, t: Theme) -> El {
    let id = p.id;
    let Some(udid) = p.device.as_deref() else {
        return empty::<State>(id, "Drag a device here from the list".into(), None, t);
    };
    if s.popouts.is_open(udid) {
        return empty::<State>(id, format!("{} is in its own window", name_of(s, udid)), None, t);
    }
    let key = format!("pane-screen-{id}");
    let three = pane_body(s, p);
    let shown = match s.split.side.iter().find(|q| q.info.udid == udid) {
        Some(side) => {
            let (size, turn) = side.screen_view();
            Some(screen(key, size, turn, side.shape, (&side.live, &side.screen), &side.native, &side.pixels, three.is_some()))
        }
        None if s.selected.as_deref() == Some(udid) && s.showing_screen() => {
            let (size, turn) = s.screen_view();
            Some(screen(key, size, turn, s.shape, (&s.live, &s.screen), &s.native, &s.pixels, three.is_some()))
        }
        None => None,
    };
    if let Some(flat) = shown {
        return match three {
            Some((body, size, turn)) => scene_stage(s, p, flat, body, size, turn),
            None => flat_pane::<State>(flat, id),
        };
    }
    why_not(s, id, udid, t)
}

/// What a pane whose device has no screen to show says: gone, being looked for, connecting, or
/// not running (with Boot).
pub fn why_not<S: Host>(s: &S, id: PaneId, udid: &str, t: Theme) -> El {
    match s.info_of(udid) {
        None if s.sv().listed => {
            let close = (format!("pane-empty-close-{id}"), "Close Pane", Action::Refresh);
            empty::<S>(id, format!("{udid} isn't on this Mac any more"), Some(close), t)
        }
        None => empty::<S>(id, format!("Looking for {udid}…"), None, t),
        Some(d) if d.state == DeviceState::Booted => empty::<S>(id, format!("Connecting to {}…", crate::list::display_name(d)), None, t),
        Some(d) => {
            let boot = (format!("pane-boot-{id}"), "Boot", Action::Boot(d.udid.clone()));
            empty::<S>(id, format!("{} isn't running", crate::list::display_name(d)), Some(boot), t)
        }
    }
}

/// A pane's 3D stage, as the window's 3D stage is laid out (`view::screen`): the flat screen in
/// margins the body's bleed takes, and over it the pane's own slot, drawn by its own scene.
pub fn scene_stage<S: Host>(s: &S, p: &Pane, flat: El, body: std::sync::Arc<sim_body::body::Body>, size: (u32, u32), turn: Rotation) -> El {
    let id = p.id;
    let ratio = size.0 as f32 / size.1.max(1) as f32;
    let placement = crate::scene::place(&body, size, turn).expect("pane_body placed it");
    let pair = p.device.as_deref().and_then(|u| s.companion(u));
    let reach = crate::scene::reach_of(body, placement, pair);
    let [ml, mr, my] = crate::scene::shares(reach);
    let bezel = p.device.as_deref().and_then(|u| s.info_of(u)).and_then(crate::controls::bezel).is_some();
    let inset = if bezel { crate::bezel::BAND } else { 0.0 };
    let across = |share| el().w_frac(share).min_w(inset);
    let down = || el().h_frac(my).min_h(inset);
    let view = s.pane_view(id);
    let slot = rune::effect(SCENE_MARK + id)
        .key(format!("pane-scene-{id}"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .effect_backdrop(true)
        .effect_data([inset, ratio, reach[0], reach[2]])
        .cursor(if view.grabbing() { Cursor::Grabbing } else { Cursor::Grab })
        .focusable(true)
        .on_key(move |s: &mut S, k: &KeyEvent, tx: &mut Tx| s.pane_key(id, k, tx))
        .on_layout(move |s: &mut S, r: [f32; 4]| s.pane_view_mut(id).slot = [r[2], r[3]])
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| s.orbit(id, d, tx))
        .on_wheel(move |s: &mut S, e: rune::WheelEvent, tx: &mut Tx| {
            s.pane_view_mut(id).wheel(&e, tx.clock());
            tx.request_poll();
            true
        })
        .on_magnify(move |s: &mut S, e: rune::MagnifyEvent, tx: &mut Tx| {
            s.pane_view_mut(id).magnify(&e, tx.clock());
            tx.request_poll();
            true
        })
        .on_rotate(move |s: &mut S, e: rune::RotateEvent, tx: &mut Tx| {
            s.pane_view_mut(id).rotate(&e, tx.clock());
            tx.request_poll();
            true
        });
    let room = row().w_full().grow(1.0).min_h(0.0).center().child(across(ml));
    // A device with a second standing beside it (#1460) lays the pair out as the window's stage
    // does (`view::screen`): its screen centered in what the left margin leaves, and the second's
    // screen in a right margin that is a share of the same (`scene::companion_rect` is where the
    // scene samples it).
    let room = match pair {
        Some(c) => {
            let shown = row().key(format!("pane-device-box-{id}")).h_full().grow(1.0).min_w(0.0).center().child(flat);
            let ratio = c.size.0 as f32 / c.size.1.max(1) as f32;
            let second = el().key(format!("pane-companion-{id}")).aspect_fit(ratio).pixels_fit(&c.pixels, SurfaceFit::Fill);
            let right = el().w_frac(crate::scene::inner_right(reach[1])).min_w(inset).h_full().center().child(second);
            room.child(row().key(format!("pane-pair-{id}")).h_full().grow(1.0).min_w(0.0).child(shown).child(right))
        }
        None => room.child(flat).child(across(mr)),
    };
    col().w_full().grow(1.0).min_h(0.0).center().child(down()).child(room).child(down()).child(slot)
}

/// A live screen drawn upright in a pane, as a pop-out draws its device's; square under a 3D
/// pane's scene (the scene's texture).
#[allow(clippy::too_many_arguments)]
pub fn screen(
    key: String,
    (w, h): (u32, u32),
    turn: Rotation,
    shape: Shape,
    (live, sc): (&Option<crate::device::Live>, &Option<android::Screen>),
    native: &NativeSurface,
    pixels: &Pixels,
    scene: bool,
) -> El {
    let ratio = w as f32 / h.max(1) as f32;
    let corners = if scene { 0.0 } else { crate::view::screen_radius(shape, 10_000.0) };
    let device = el().key(key.clone()).aspect_fit(ratio).radius(corners);
    let inner = format!("{key}-pixels");
    match (live, sc) {
        (Some(_), _) => crate::view::live_surface(device, native, turn, ratio, corners, &inner),
        (None, Some(sc)) => crate::view::android_screen(device, sc, turn, ratio, corners),
        (None, None) if turn != Rotation::Deg0 => crate::view::turned(device, pixels, turn, ratio, corners),
        (None, None) => device.pixels(pixels),
    }
}

/// An empty pane: what it's waiting for, and the one thing to do about it. "Close Pane" closes it;
/// any other button queues its action.
pub fn empty<S: Host>(id: PaneId, message: String, button: Option<(String, &'static str, Action)>, t: Theme) -> El {
    let body = col()
        .key(format!("pane-empty-{id}"))
        .w_full()
        .grow(1.0)
        .center()
        .gap(12.0)
        .child(text(message).key(format!("pane-empty-text-{id}")).font(type_::BODY).color(t.text_secondary).wrap().max_w(320.0));
    match button {
        Some((key, label, action)) => body.child(
            row()
                .key(key)
                .role("button")
                .label(label)
                .h(28.0)
                .px(12.0)
                .center_y()
                .radius(radius::SM)
                .fill(t.control_off)
                .hover(t.hover)
                .child(text(label).font(type_::LABEL).color(t.text))
                .on_press(move |s: &mut S| {
                    if label == "Close Pane" {
                        s.close_pane(id);
                    } else {
                        s.queue(action.clone());
                    }
                }),
        ),
        None => body,
    }
}

/// The pane menu: split, 2D/3D, Move to Pane (swap with another), Move to Window (another window,
/// or a new one, #1459), Close. Over the window, under the pane's … button.
pub fn menu<S: Host>(s: &S, t: Theme) -> Option<El> {
    let sv = s.sv();
    let id = sv.menu?;
    let p = sv.tree.pane(id)?.clone();
    let item = |key: String, label: String, enabled: bool, press: Box<dyn Fn(&mut S)>| {
        row()
            .key(key)
            .role("menuitem")
            .label(label.clone())
            .disabled(!enabled)
            .w_full()
            .h(26.0)
            .px(10.0)
            .center_y()
            .radius(radius::SM)
            .hover(t.hover)
            .on_press(move |s: &mut S| {
                s.sv_mut().menu = None;
                press(s);
            })
            .child(text(label).font(type_::LABEL).color(if enabled { t.text } else { t.text_secondary.alpha(0.55) }))
    };
    let mut card = col()
        .key("pane-menu")
        .role("menu")
        .label("Pane")
        .min_w(220.0)
        .padding(4.0)
        .gap(1.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, Color::BLACK.alpha(0.45))
        .anchored(format!("pane-more-{id}"), Side::Bottom, Align::End, 4.0)
        .modal(true, |s: &mut S| s.sv_mut().menu = None);
    // A narrow pane's title (#1545) left out some of what it says: the menu says it in full.
    if title_fit(s, &p).collapsed() {
        let name = p.device.as_deref().map_or_else(|| "Empty pane".to_owned(), |u| s.name_of(u));
        let about: Vec<&str> = platform_of(s, &p).into_iter().chain(lit_of(s, &p).map(|r| r.name)).collect();
        card = card
            .child(
                col()
                    .key("pane-menu-about")
                    .w_full()
                    .px(10.0)
                    .py(4.0)
                    .child(text(name).font(type_::LABEL).color(t.text).wrap())
                    .children((!about.is_empty()).then(|| text(about.join(" · ")).font(type_::MONO_CAPTION).color(t.text_secondary))),
            )
            .child(el().w_full().h(1.0).my(3.0).fill(t.separator));
    }
    card = card
        .child(item(
            "pane-menu-split-right".into(),
            format!("Split Right  {}", SPLIT_RIGHT.label()),
            true,
            Box::new(move |s| s.split_pane(id, Edge::Right)),
        ))
        .child(item(
            "pane-menu-split-down".into(),
            format!("Split Below  {}", SPLIT_DOWN.label()),
            true,
            Box::new(move |s| s.split_pane(id, Edge::Bottom)),
        ))
        .child(item(
            "pane-menu-3d".into(),
            if p.view3d { "Show in 2D".into() } else { "Show in 3D".into() },
            true,
            Box::new(move |s| s.toggle_pane_3d(id)),
        ));
    if s.can_compare() && p.device.is_some() {
        card = card.child(item("pane-menu-compare".into(), "Compare…".into(), true, Box::new(move |s| s.compare(id))));
    }
    let others: Vec<(PaneId, String)> = sv
        .tree
        .panes()
        .iter()
        .enumerate()
        .filter(|(_, q)| q.id != id)
        .map(|(i, q)| (q.id, format!("Move to Pane {} · {}", i + 1, q.device.as_deref().map_or_else(|| "empty".into(), |u| s.name_of(u)))))
        .collect();
    if !others.is_empty() {
        card = card.child(el().w_full().h(1.0).my(3.0).fill(t.separator));
        for (to, label) in others {
            card = card.child(item(format!("pane-menu-move-{to}"), label, true, Box::new(move |s| s.move_pane(id, to, Zone::Center))));
        }
    }
    // Another window, or a new one: the menu's way of what a drag out of the window does.
    if p.device.is_some() {
        card = card.child(el().w_full().h(1.0).my(3.0).fill(t.separator));
        for (key, name) in s.other_windows() {
            let to = key.clone();
            card = card.child(item(
                format!("pane-menu-window-{key}"),
                format!("Move to {name}"),
                true,
                Box::new(move |s| s.move_to_window(id, Some(to.clone()))),
            ));
        }
        card = card.child(item(
            "pane-menu-window-new".into(),
            "Move to New Window".into(),
            true,
            Box::new(move |s| s.move_to_window(id, None)),
        ));
    }
    let can_close = sv.tree.is_split();
    Some(card.child(el().w_full().h(1.0).my(3.0).fill(t.separator)).child(item(
        "pane-menu-close".into(),
        format!("Close Pane  {}", CLOSE_PANE.label()),
        can_close,
        Box::new(move |s| s.close_pane(id)),
    )))
}

// ----- headless scenes ----------------------------------------------------------------------------

/// A synthetic screen for a scene's side pane, in `color`.
pub fn side_device(s: &State, udid: &str, (w, h): (u32, u32), shape: Shape, tint: [u8; 3]) -> Option<Popped> {
    let info = s.devices.iter().find(|d| d.udid == udid)?.clone();
    let pixels = Pixels::new();
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let a = (x * 255 / w) as u8 / 2;
            let b = (y * 255 / h) as u8 / 2;
            rgba.extend_from_slice(&[tint[0].saturating_add(a), tint[1].saturating_add(b), tint[2], 255]);
        }
    }
    pixels.set(w, h, rgba);
    Some(Popped {
        info,
        live: None,
        screen: None,
        native: NativeSurface::new(),
        pixels,
        size: (w, h),
        turn: Rotation::Deg0,
        shape,
        backend: None,
        scene_frames: None,
        android: None,
    })
}

/// The demo's devices, running: the iPhone (selected), the Pixel, the Pixel Tablet and the iPad.
fn running(s: &mut State) {
    crate::demo(s);
    for d in &mut s.devices {
        if ["A1", "pixel_9", "pixel_tablet", "D4"].contains(&d.udid.as_str()) {
            d.state = DeviceState::Booted;
        }
    }
}

fn add_side(s: &mut State, udid: &str, size: (u32, u32), tint: [u8; 3]) {
    if let Some(p) = side_device(s, udid, size, Shape::Rounded, tint) {
        s.split.side.push(p);
    }
}

/// `split-2`: the iPhone and the Pixel side by side, the iPhone focused.
pub fn split_2_scene(s: &mut State) {
    running(s);
    s.split.tree = Tree::new(Some("A1".into()));
    s.split.tree.split(1, Edge::Right, Some("pixel_9".into()), false);
    add_side(s, "pixel_9", (360, 800), [40, 120, 60]);
}

/// `split-3`: the iPhone, then the Pixel over the iPad.
pub fn split_3_scene(s: &mut State) {
    split_2_scene(s);
    s.split.tree.split(2, Edge::Bottom, Some("D4".into()), false);
    add_side(s, "D4", (834, 1194), [120, 60, 40]);
}

/// `split-4`: four panes, two by two, the Pixel Tablet's pane empty of a device not running and
/// one gone from this Mac.
pub fn split_4_scene(s: &mut State) {
    split_2_scene(s);
    s.split.tree.split(1, Edge::Bottom, Some("pixel_tablet".into()), false);
    s.split.tree.split(2, Edge::Bottom, Some("gone_avd".into()), false);
    if let Some(d) = s.devices.iter_mut().find(|d| d.udid == "pixel_tablet") {
        d.state = DeviceState::Shutdown;
    }
}

/// `split-mixed`: 2D and 3D side by side: the iPhone focused in 3D beside the Pixel flat, and the
/// iPad in 3D under its own camera.
pub fn split_mixed_scene(s: &mut State) {
    split_3_scene(s);
    s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..Default::default() };
    if let Some(p) = s.split.tree.pane_mut(1) {
        p.view3d = true;
    }
    if let Some(p) = s.split.tree.pane_mut(3) {
        p.view3d = true;
    }
    s.split.synced_focus = Some(1);
}

/// `split-3d`: the iPhone and the Pixel side by side, both in 3D at once, each its own scene, the
/// Pixel's camera turned on its own.
pub fn split_3d_scene(s: &mut State) {
    split_2_scene(s);
    s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..Default::default() };
    for id in [1, 2] {
        if let Some(p) = s.split.tree.pane_mut(id) {
            p.view3d = true;
        }
    }
    s.split.synced_focus = Some(1);
    let mut view = crate::scene::View::default();
    view.command(crate::scene::Command::Spin(1), 0.0);
    view.step(10.0);
    s.split.views.push((2, view));
}

/// `split-drop`: a device dragged over the Pixel's pane's right edge, its zone lit.
pub fn split_drop_scene(s: &mut State) {
    split_2_scene(s);
    s.split.drag = Some(Dragging { source: Source::Device("D4".into()), at: [1000.0, 400.0], target: Some((2, Zone::Edge(Edge::Right))) });
}

/// `split-pair` (#1460): the Pixel focused and flat, and beside it the iPhone in 3D with the
/// CarPlay head unit standing beside it, as the window's own scene draws the pair.
pub fn split_pair_scene(s: &mut State) {
    crate::scene::carplay_pair_scene(s);
    if let Some(d) = s.devices.iter_mut().find(|d| d.udid == "pixel_9") {
        d.state = DeviceState::Booted;
    }
    s.selected = Some("pixel_9".into());
    crate::gradient(s, 360, 800);
    s.scene.view3d = crate::scene::Toggle { on: false, supported: true, ..Default::default() };
    s.split.tree = Tree::new(Some("pixel_9".into()));
    s.split.tree.split(1, Edge::Right, Some("A1".into()), true);
    add_side(s, "A1", (402, 874), [70, 70, 150]);
    s.split.synced_focus = Some(1);
    s.split.views.push((2, crate::scene::View::new(crate::scene::Preset::ThreeQuarter)));
}

/// `split-3d-4` (#1460): four 3D panes two by two, each its own scene under its own camera: the
/// iPhone (focused), the Pixel, the iPad and the Pixel Tablet. What the four-pane frame cost is
/// measured on (`--frames`, docs/desktop.md "Split view").
pub fn split_3d_4_scene(s: &mut State) {
    split_2_scene(s);
    s.split.tree.split(1, Edge::Bottom, Some("D4".into()), true);
    s.split.tree.split(2, Edge::Bottom, Some("pixel_tablet".into()), true);
    add_side(s, "D4", (834, 1194), [120, 60, 40]);
    add_side(s, "pixel_tablet", (800, 1280), [40, 90, 130]);
    s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..Default::default() };
    s.scene.view3d.view = crate::scene::View::new(crate::scene::Preset::ThreeQuarter);
    s.split.tree.each_pane_mut(|p| p.view3d = true);
    s.split.synced_focus = Some(1);
    for (id, spins) in [(2, 1), (3, -1), (4, 2)] {
        let mut view = crate::scene::View::new(crate::scene::Preset::ThreeQuarter);
        view.command(crate::scene::Command::Spin(spins), 0.0);
        view.step(10.0);
        s.split.views.push((id, view));
    }
}

/// `split-3d-4-env` (#1460): the same four panes, each lit by its own device's environment: the
/// iPhone in daylight, the Pixel in the noon sun, the iPad in rain and the Pixel Tablet in none.
pub fn split_3d_4_env_scene(s: &mut State) {
    use sim_body::environment::{Quality, Settings, Weather};
    split_3d_4_scene(s);
    let lit = |name: &str| Settings { name: name.into(), quality: Some(Quality::High), ..Settings::default() };
    s.scene.envfx.fix(&Settings { time_of_day: Some(16.2), heading: Some(31.0), ..lit("daylight") });
    s.scene.envfx.set_hud("still · snapshot");
    crate::scene::pane_env::fix(s, "pixel_9", &Settings { time_of_day: Some(12.0), tilt: Some(35.0), ..lit("sunlight") });
    crate::scene::pane_env::fix(s, "D4", &Settings { weather: Some(Weather::Rain), ..lit("daylight") });
}

/// `n` 3D panes for the environment bench (#1384, `scene::environment::bench_scene`): the demo's
/// iPhone and `n - 1` more like it, each with a synthetic screen, in a square-ish grid (2x2 for
/// 4, 3x3 for 9). Panes split in halves, so a row or column of three isn't even: the bench
/// measures what `n` scenes cost, not a layout. One pane is the stage as it was.
pub fn bench_panes(s: &mut State, n: usize) {
    if n < 2 {
        return;
    }
    let Some(first) = s.devices.iter().find(|d| d.udid == "A1").cloned() else { return };
    let udids: Vec<String> = (1..n).map(|i| format!("bench-{i}")).collect();
    for (i, udid) in udids.iter().enumerate() {
        let mut d = first.clone();
        d.udid = udid.clone();
        d.name = format!("{} {}", first.name, i + 2);
        d.state = DeviceState::Booted;
        s.devices.push(d);
    }
    s.split.tree = Tree::new(Some("A1".into()));
    // Device k (0 is the iPhone) goes in column k % cols: the top row first, then down each column.
    let cols = (1..=3).find(|c| c * c >= n).unwrap_or(3);
    let device = |k: usize| if k == 0 { "A1".to_owned() } else { udids[k - 1].clone() };
    let mut bottoms = vec![1];
    for c in 1..cols {
        bottoms.extend(s.split.tree.split(bottoms[c - 1], Edge::Right, Some(device(c)), true));
    }
    for k in cols..n {
        let c = k % cols;
        if let Some(id) = bottoms.get(c).and_then(|&above| s.split.tree.split(above, Edge::Bottom, Some(device(k)), true)) {
            bottoms[c] = id;
        }
    }
    for id in s.split.tree.panes().into_iter().map(|p| p.id).collect::<Vec<_>>() {
        if let Some(p) = s.split.tree.pane_mut(id) {
            p.view3d = true;
        }
    }
    for udid in &udids {
        add_side(s, udid, (390, 844), [40, 80, 140]);
    }
    s.split.synced_focus = Some(1);
}

/// `split-narrow` (#1545): four 3D panes side by side, two lit by an environment, so each title is
/// narrower than all it has: the names truncate and the rest goes into the pane menu.
pub fn split_narrow_scene(s: &mut State) {
    use sim_body::environment::Settings;
    split_2_scene(s);
    s.split.tree.split(2, Edge::Right, Some("D4".into()), true);
    s.split.tree.split(3, Edge::Right, Some("pixel_tablet".into()), true);
    add_side(s, "D4", (834, 1194), [120, 60, 40]);
    add_side(s, "pixel_tablet", (800, 1280), [40, 90, 130]);
    // Four panes of a quarter each, not a half, a quarter and two eighths.
    for (path, ratio) in [("", 0.25), ("1", 1.0 / 3.0), ("11", 0.5)] {
        if let Some(sp) = s.split.tree.split_at(path) {
            sp.ratio = ratio;
        }
    }
    s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..Default::default() };
    s.split.tree.each_pane_mut(|p| p.view3d = true);
    s.split.synced_focus = Some(1);
    s.scene.envfx.fix(&Settings { name: "daylight".into(), ..Settings::default() });
    crate::scene::pane_env::fix(s, "pixel_9", &Settings { name: "sunlight".into(), ..Settings::default() });
}

/// The split scenes (`--scene split-2`, …).
pub static SCENES: [crate::Scene; 10] = [
    ("split-narrow", split_narrow_scene),
    ("split-2", split_2_scene),
    ("split-3d", split_3d_scene),
    ("split-3", split_3_scene),
    ("split-4", split_4_scene),
    ("split-mixed", split_mixed_scene),
    ("split-drop", split_drop_scene),
    ("split-pair", split_pair_scene),
    ("split-3d-4", split_3d_4_scene),
    ("split-3d-4-env", split_3d_4_env_scene),
];

#[cfg(test)]
mod tests {
    use rune::{Env, KeyEvent, Mods, Runtime};

    use super::*;

    fn runtime(scene: fn(&mut State)) -> Runtime<State> {
        runtime_at(scene, (1500.0, 900.0))
    }

    fn runtime_at(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        runtime_of(s, size)
    }

    fn runtime_of(s: State, size: (f32, f32)) -> Runtime<State> {
        let mut rt = Runtime::new(s, crate::view::view, size, Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        rt.frame(0.0);
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn element(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    fn text_of(rt: &Runtime<State>, key: &str) -> String {
        element(rt, key).and_then(|e| e.text.or(e.label)).unwrap_or_default()
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn drag_to(rt: &mut Runtime<State>, (x0, y0): (f32, f32), (x1, y1): (f32, f32)) {
        rt.pointer_down(x0, y0);
        for i in 1..=8 {
            let f = i as f32 / 8.0;
            rt.pointer_move(x0 + (x1 - x0) * f, y0 + (y1 - y0) * f);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_up(x1, y1);
        settle(rt);
    }

    fn key(rt: &mut Runtime<State>, key: Key, shift: bool, alt: bool) {
        rt.key(KeyEvent { key, mods: Mods { cmd: true, shift, alt, ..Mods::default() } });
        settle(rt);
    }

    fn devices(rt: &Runtime<State>) -> Vec<Option<String>> {
        rt.state.split.tree.panes().iter().map(|p| p.device.clone()).collect()
    }

    #[test]
    fn each_split_scene_draws_every_pane() {
        for (name, scene) in SCENES {
            let rt = runtime(scene);
            for p in rt.state.split.tree.panes() {
                let e = element(&rt, &format!("pane-{}", p.id)).unwrap_or_else(|| panic!("{name}: pane {}", p.id));
                assert!(e.rect[2] > 100.0 && e.rect[3] > 100.0, "{name}: pane {} laid out: {:?}", p.id, e.rect);
            }
            assert!(element(&rt, "device-screen").is_some(), "{name}: the focused pane is the stage's screen");
        }
    }

    /// #1384: the environment bench's 1, 4 and 9 devices are that many 3D panes, each drawing
    /// its own scene beside the focused one's.
    #[test]
    fn the_bench_grid_is_n_panes_in_3d() {
        for n in [1, 4, 9] {
            let mut s = crate::init();
            crate::demo(&mut s);
            s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..Default::default() };
            bench_panes(&mut s, n);
            let rt = runtime_of(s, (1500.0, 900.0));
            assert_eq!(rt.state.split.tree.len(), n);
            assert!(rt.state.split.tree.panes().iter().all(|p| p.view3d && p.device.is_some()), "{n}: every pane 3D with a device");
            assert_eq!(scenes(&rt.state).len(), n - 1, "{n}: the focused pane is the window's scene, the rest their own");
        }
    }

    /// Every item of each pane's title bar, inside the title and clear of each other (#1545).
    fn titles_fit(rt: &Runtime<State>, at: &str) {
        for p in rt.state.split.tree.panes() {
            let id = p.id;
            let bar = element(rt, &format!("pane-title-{id}")).unwrap_or_else(|| panic!("{at}: pane {id}'s title")).rect;
            let items: Vec<(String, [f32; 4])> = [
                "name".to_string(),
                "badge".into(),
                "env".into(),
                "3d".into(),
                "split-right".into(),
                "split-down".into(),
                "more".into(),
                "close".into(),
            ]
            .into_iter()
            .filter_map(|k| element(rt, &format!("pane-{k}-{id}")).map(|e| (k, e.rect)))
            .collect();
            if bar[2] >= split::TITLE_BUTTON_MIN + 1.0 {
                assert!(items.iter().any(|(i, _)| i == "more"), "{at}: pane {id} keeps its menu: {items:?}");
            }
            if bar[2] >= 56.0 {
                assert!(items.iter().any(|(i, _)| i == "close"), "{at}: pane {id} keeps Close: {items:?}");
            }
            for (k, r) in &items {
                assert!(
                    r[0] >= bar[0] - 0.5 && r[0] + r[2] <= bar[0] + bar[2] + 0.5,
                    "{at}: pane {id}'s {k} {r:?} is inside its title {bar:?}"
                );
            }
            for (i, (a, ra)) in items.iter().enumerate() {
                for (b, rb) in &items[i + 1..] {
                    assert!(ra[0] + ra[2] <= rb[0] + 0.5, "{at}: pane {id}'s {a} {ra:?} runs into its {b} {rb:?}");
                }
            }
        }
    }

    #[test]
    fn narrow_panes_truncate_their_names_and_keep_menu_and_close_inside_the_title() {
        for w in [1500.0, 1200.0, 1000.0, 860.0, 760.0] {
            let rt = runtime_at(split_narrow_scene, (w, 900.0));
            titles_fit(&rt, &format!("split-narrow at {w} pt"));
        }
        // #1545's case: three panes in the stage, the second split right.
        let mut rt = runtime(split_2_scene);
        press(&mut rt, "pane-split-right-2");
        press(&mut rt, "pane-title-2");
        titles_fit(&rt, "three panes");
        // The wide first pane keeps everything; the narrow ones put some of it in their menus.
        assert!(element(&rt, "pane-split-down-1").is_some());
        let rt = runtime_at(split_narrow_scene, (760.0, 900.0));
        assert!(element(&rt, "pane-split-down-2").is_none() && element(&rt, "pane-env-2").is_none(), "the narrow pane collapses");
    }

    #[test]
    fn a_squeezed_pane_stays_closable_and_focusable() {
        fn squeeze(s: &mut State, ratio: f32) {
            split_narrow_scene(s);
            s.split.tree.split_at("11").unwrap().ratio = ratio;
        }
        let squeezed = |ratio: f32| {
            let scene: fn(&mut State) = if ratio == 0.25 { |s| squeeze(s, 0.25) } else { |s| squeeze(s, split::MIN_RATIO) };
            let rt = runtime_at(scene, (1000.0, 900.0));
            titles_fit(&rt, &format!("pane 3 at {ratio} of its split"));
            rt
        };
        // Too narrow for its menu's button and Close: the menu stays, with Move to Pane and
        // Window, the 3D toggle and Close in it.
        let mut rt = squeezed(0.25);
        let w = element(&rt, "pane-title-3").unwrap().rect[2];
        assert!((split::TITLE_BUTTON_MIN..56.0).contains(&w), "pane 3 is squeezed: {w}");
        assert!(element(&rt, "pane-close-3").is_none());
        press(&mut rt, "pane-more-3");
        for k in ["pane-menu-3d", "pane-menu-close"] {
            assert!(element(&rt, k).is_some(), "the squeezed pane's menu has {k}");
        }
        press(&mut rt, "pane-menu-close");
        assert_eq!(rt.state.split.tree.len(), 3, "a squeezed pane closes");
        // The smallest share a split gives (a hand-edited file): narrower than a button, its title
        // still focuses it and ⌘⌥W closes it.
        let mut rt = squeezed(split::MIN_RATIO);
        let w = element(&rt, "pane-title-3").unwrap().rect[2];
        assert!(w < split::TITLE_BUTTON_MIN, "pane 3 is narrower than a button: {w}");
        assert!(element(&rt, "pane-more-3").is_none(), "nothing runs out of it");
        press(&mut rt, "pane-title-3");
        assert_eq!(rt.state.split.tree.focus, 3, "a press on its title focuses it");
        key(&mut rt, Key::Command('w'), false, true);
        assert_eq!(rt.state.split.tree.len(), 3, "⌘⌥W closes it");
    }

    /// A pane narrowed past its menu's button while the menu is open: the menu closes rather than
    /// float with no anchor, while a menu whose pane keeps its button stays open.
    #[test]
    fn a_menu_closes_when_its_pane_narrows_past_the_button() {
        // Pane 3 at the smallest share its split gives: wide enough for its button in a wide
        // window, narrower than it at 1000 pt.
        fn squeezed(s: &mut State) {
            split_narrow_scene(s);
            s.split.tree.split_at("11").unwrap().ratio = split::MIN_RATIO;
        }
        let narrow = |rt: &mut Runtime<State>| {
            rt.set_viewport((1000.0, 900.0), 2.0);
            settle(rt);
        };
        let mut rt = runtime_at(squeezed, (3000.0, 900.0));
        press(&mut rt, "pane-more-3");
        assert_eq!(rt.state.split.menu, Some(3));
        narrow(&mut rt);
        assert!(element(&rt, "pane-more-3").is_none(), "pane 3 is narrower than its menu's button");
        assert_eq!(rt.state.split.menu, None, "its menu closed");
        assert!(element(&rt, "pane-menu").is_none());
        let mut rt = runtime_at(squeezed, (3000.0, 900.0));
        press(&mut rt, "pane-more-2");
        narrow(&mut rt);
        assert_eq!(rt.state.split.menu, Some(2), "pane 2 keeps its button, so its menu stays");
        assert!(element(&rt, "pane-menu").is_some());
    }

    #[test]
    fn a_collapsed_title_leaves_the_pane_closable_focusable_and_its_actions_in_the_menu() {
        let mut rt = runtime_at(split_narrow_scene, (760.0, 900.0));
        assert!(element(&rt, "pane-3d-2").is_none(), "the 3D toggle went into the menu");
        press(&mut rt, "pane-title-2");
        assert_eq!(rt.state.split.tree.focus, 2, "a press on a narrow title focuses its pane");
        press(&mut rt, "pane-more-3");
        for k in ["pane-menu-about", "pane-menu-split-right", "pane-menu-split-down", "pane-menu-3d", "pane-menu-close"] {
            assert!(element(&rt, k).is_some(), "the menu has {k}");
        }
        assert!(text_of(&rt, "pane-menu-about").contains("iPad") || rt.elements().iter().any(|e| e.text.as_deref() == Some("iPadOS")));
        press(&mut rt, "pane-menu-3d");
        assert!(!rt.state.split.tree.pane(3).unwrap().view3d, "the menu's Show in 2D did the toggle's job");
        press(&mut rt, "pane-close-4");
        assert_eq!(rt.state.split.tree.len(), 3, "Close works at any width");
        // A wide title has nothing left out: its menu has no header.
        let mut rt = runtime(split_2_scene);
        press(&mut rt, "pane-more-1");
        assert!(element(&rt, "pane-menu-about").is_none());
    }

    #[test]
    fn unfocused_panes_show_their_device_or_why_not() {
        let rt = runtime(split_4_scene);
        assert!(element(&rt, "pane-screen-2").is_some(), "the Pixel's side screen");
        let text = |id: u32| text_of(&rt, &format!("pane-empty-text-{id}"));
        assert!(text(3).contains("isn't running"), "{}", text(3));
        assert!(element(&rt, "pane-boot-3").is_some(), "a Boot button");
        assert!(text(4).contains("isn't on this Mac"), "{}", text(4));
    }

    #[test]
    fn a_split_and_a_close_from_the_keyboard() {
        let mut rt = runtime(|s| {
            running(s);
            s.split.tree = Tree::new(Some("A1".into()));
        });
        assert!(element(&rt, "split-root").is_none(), "one pane is the stage as it was");
        key(&mut rt, Key::Command('d'), false, false);
        assert_eq!(rt.state.split.tree.len(), 2);
        assert!(element(&rt, "split-root").is_some());
        let new = rt.state.split.tree.focus;
        assert_ne!(new, 1, "the new pane is focused");
        let shown = rt.state.split.tree.focused().device.clone().unwrap();
        assert_ne!(shown, "A1", "it shows the next running device");
        assert_eq!(rt.state.selected.as_deref(), Some(shown.as_str()), "the window selects it");
        key(&mut rt, Key::Command('d'), true, false);
        assert_eq!(rt.state.split.tree.len(), 3, "⌘⇧D splits below");
        key(&mut rt, Key::Command('w'), false, true);
        assert_eq!(rt.state.split.tree.len(), 2, "⌘⌥W closes the focused pane");
        assert!(rt.state.prefs.current.stage_splits.contains_key(MAIN), "a split is saved");
        key(&mut rt, Key::Command('w'), false, true);
        assert_eq!(rt.state.split.tree.len(), 1);
        assert!(!rt.state.prefs.current.stage_splits.contains_key(MAIN), "one pane is the default, not saved");
    }

    /// A split shortcut splits the way its action says, whatever modifiers its chord holds: Split
    /// down rebound to ⌘⌥E (no ⇧) splits below, and Split right rebound to ⌘⇧E splits right.
    #[test]
    fn a_rebound_split_splits_the_way_its_action_says() {
        let column = |rt: &Runtime<State>| match &rt.state.split.tree.root {
            crate::split::Node::Split(sp) => sp.axis == crate::split::Axis::Column,
            crate::split::Node::Pane(_) => panic!("not split"),
        };
        let mut rt = runtime(|s| {
            running(s);
            s.split.tree = Tree::new(Some("A1".into()));
            s.prefs.current.keymap.insert("split-down".into(), "mod+alt+e".into());
        });
        key(&mut rt, Key::Command('e'), false, true);
        assert_eq!(rt.state.split.tree.len(), 2, "⌘⌥E is Split down now");
        assert!(column(&rt), "it splits below, though ⇧ isn't held");
        let mut rt = runtime(|s| {
            running(s);
            s.split.tree = Tree::new(Some("A1".into()));
            s.prefs.current.keymap.insert("split-right".into(), "mod+shift+e".into());
        });
        key(&mut rt, Key::Command('e'), true, false);
        assert_eq!(rt.state.split.tree.len(), 2, "⌘⇧E is Split right now");
        assert!(!column(&rt), "it splits right, though ⇧ is held");
        crate::shortcuts::sync(&crate::shortcuts::Keymap::new());
    }

    /// #2015: on Windows Ctrl+Shift+W closes the focused pane and Alt and an arrow moves the
    /// focus, as Windows Terminal's do; Ctrl+Alt, which AltGr sends, does neither. The pane's
    /// buttons and menu say so in words.
    #[test]
    fn on_windows_panes_close_with_ctrl_shift_w_and_focus_with_alt_arrows() {
        let _windows = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let mut rt = runtime(|s| {
            running(s);
            s.split.tree = Tree::new(Some("A1".into()));
        });
        let alt = |rt: &mut Runtime<State>, key: Key| {
            rt.key(KeyEvent { key, mods: Mods { alt: true, ..Mods::default() } });
            settle(rt);
        };
        key(&mut rt, Key::Command('d'), false, false);
        key(&mut rt, Key::Command('d'), true, false);
        assert_eq!(rt.state.split.tree.len(), 3, "Ctrl+D and Ctrl+Shift+D split");
        let help = rt.elements().into_iter().filter_map(|e| e.help.or(e.label)).filter(|h| h.contains("Close Pane")).collect::<Vec<_>>();
        assert!(!help.is_empty() && help.iter().all(|h| h.contains("Ctrl+Shift+W") && !h.contains('⌘')), "{help:?}");
        let focus = rt.state.split.tree.focus;
        key(&mut rt, Key::Up, false, true);
        assert_eq!(rt.state.split.tree.focus, focus, "Ctrl+Alt+Up is AltGr's");
        alt(&mut rt, Key::Up);
        assert_ne!(rt.state.split.tree.focus, focus, "Alt+Up focuses the pane above");
        key(&mut rt, Key::Command('w'), false, true);
        assert_eq!(rt.state.split.tree.len(), 3, "Ctrl+Alt+W closes nothing");
        key(&mut rt, Key::Command('w'), true, false);
        assert_eq!(rt.state.split.tree.len(), 2, "Ctrl+Shift+W closes the focused pane");
    }

    /// ⌘ as this platform's keyboard (and a `--script`'s `"cmd": true`) reports it: with `logo` on
    /// macOS, with `ctrl` elsewhere (#1547).
    fn native(shift: bool, alt: bool) -> Mods {
        let mac = cfg!(target_os = "macos");
        Mods { cmd: true, ctrl: !mac, logo: mac, shift, alt }
    }

    /// #1547: the split shortcuts as a real key event carries them, Ctrl included off macOS: ⌘D
    /// splits, ⌘⌥← and ⌘⌥→ move focus, ⌘⇧D splits below. The same keys with the other control
    /// key held (⌃⌘D on a Mac, Super+Ctrl+D elsewhere) are another chord and do nothing.
    #[test]
    fn the_split_shortcuts_match_as_the_platform_reports_command() {
        let mut rt = runtime(|s| {
            running(s);
            s.split.tree = Tree::new(Some("A1".into()));
        });
        let press = |rt: &mut Runtime<State>, key: Key, mods: Mods| {
            rt.key(KeyEvent { key, mods });
            settle(rt);
        };
        press(&mut rt, Key::Command('d'), native(false, false));
        assert_eq!(rt.state.split.tree.len(), 2, "⌘D splits");
        let right = rt.state.split.tree.focus;
        assert_ne!(right, 1, "the new pane on the right is focused");
        press(&mut rt, Key::Left, native(false, true));
        assert_eq!(rt.state.split.tree.focus, 1, "⌘⌥← focuses the pane on the left");
        press(&mut rt, Key::Right, native(false, true));
        assert_eq!(rt.state.split.tree.focus, right, "⌘⌥→ focuses the pane on the right");
        press(&mut rt, Key::Right, native(false, true));
        assert_eq!(rt.state.split.tree.focus, right, "nothing further right keeps the focus");
        press(&mut rt, Key::Command('d'), native(true, false));
        assert_eq!(rt.state.split.tree.len(), 3, "⌘⇧D splits below");
        let mac = cfg!(target_os = "macos");
        let other = Mods { ctrl: mac, logo: !mac, ..native(false, false) };
        press(&mut rt, Key::Command('d'), other);
        assert_eq!(rt.state.split.tree.len(), 3, "another chord splits nothing");
    }

    /// A ⌘ move over a headset's pane that isn't focused focuses it, as a touch's press does, and
    /// its head takes the moves; a plain move, or ⌘ over a phone's pane, moves no focus.
    #[test]
    fn a_command_move_over_a_headsets_pane_focuses_it_and_turns_its_head() {
        let mut rt = runtime(|s| {
            split_2_scene(s);
            if let Some(d) = s.devices.iter_mut().find(|d| d.udid == "G7") {
                d.state = DeviceState::Booted;
            }
            s.split.tree.split(2, Edge::Bottom, Some("G7".into()), false);
            add_side(s, "G7", (1366, 1024), [60, 60, 120]);
        });
        let s = &mut rt.state;
        assert_eq!(s.split.tree.focus, 1);
        assert!(!look_at(s, 3, (0.5, 0.5), false), "hover alone never moves focus");
        assert!(!look_at(s, 2, (0.5, 0.5), true), "a phone's pane has no head");
        assert_eq!((s.split.tree.focus, s.selected.as_deref()), (1, Some("A1")));
        assert!(look_at(s, 3, (0.0, 0.5), true), "the anchor, in the headset's pane");
        assert_eq!((s.split.tree.focus, s.selected.as_deref()), (3, Some("G7")), "the pane and its device take focus");
        assert!(crate::vision_nav::head_tracked(s));
        // From here the pane is the stage's own screen, whose moves go to `command_move`.
        assert!(crate::vision_nav::command_move(s, (136.6, 512.0), true));
        assert!(!s.nav.head.is_empty(), "the move turned the headset's head");
    }

    /// Head steps still waiting when the selection moves on were for the device being left: they
    /// are dropped at once, so they can't go to the next device (another headset included).
    #[test]
    fn waiting_head_steps_do_not_follow_the_selection_to_another_device() {
        let mut rt = runtime(|s| {
            split_2_scene(s);
            if let Some(d) = s.devices.iter_mut().find(|d| d.udid == "G7") {
                d.state = DeviceState::Booted;
            }
            s.split.tree.split(2, Edge::Bottom, Some("G7".into()), false);
            add_side(s, "G7", (1366, 1024), [60, 60, 120]);
        });
        let s = &mut rt.state;
        assert!(look_at(s, 3, (0.0, 0.5), true));
        assert!(crate::vision_nav::command_move(s, (136.6, 512.0), true));
        s.nav.gaze = Some((0.5, 0.5));
        assert!(!s.nav.head.is_empty());
        // A gaze's hover and a key queued but not yet sent: the hover was over G7's screen.
        s.inputs.push(crate::Input::Hover(10.0, 10.0));
        s.inputs.push(crate::Input::Key(crate::keys::KeyAction::Home));
        before_select(s, "A1");
        assert!(matches!(s.inputs.as_slice(), [crate::Input::Key(_)]), "only the key is left: {:?}", s.inputs);
        assert!(s.nav.head.is_empty() && s.nav.gaze.is_none() && s.nav.look_drag.is_none(), "nothing waits for the device left behind");
        assert!(!s.nav.mouse_look.active() && !s.nav.look_around);
    }

    #[test]
    fn focus_follows_a_press_and_the_arrows_and_the_selection_with_it() {
        let mut rt = runtime(split_3_scene);
        assert_eq!(rt.state.selected.as_deref(), Some("A1"));
        press(&mut rt, "pane-body-2");
        assert_eq!(rt.state.split.tree.focus, 2);
        assert_eq!(rt.state.selected.as_deref(), Some("pixel_9"), "the window selects the pane's device");
        assert!(rt.state.split.side.iter().any(|p| p.info.udid == "A1"), "the iPhone's screen moved to the side");
        assert!(!rt.state.split.side.iter().any(|p| p.info.udid == "pixel_9"), "the Pixel's moved in");
        key(&mut rt, Key::Down, false, true);
        assert_eq!(rt.state.split.tree.focus, 3, "⌘⌥↓");
        assert_eq!(rt.state.selected.as_deref(), Some("D4"));
        key(&mut rt, Key::Left, false, true);
        assert_eq!(rt.state.split.tree.focus, 1, "⌘⌥←");
        assert_eq!(rt.state.selected.as_deref(), Some("A1"));
        key(&mut rt, Key::Right, true, true);
        assert_eq!(devices(&rt)[..2], [Some("pixel_9".into()), Some("A1".into())], "⌘⌥⇧→ swaps");
        assert_eq!(rt.state.selected.as_deref(), Some("A1"), "the moved device keeps focus");
    }

    #[test]
    fn a_list_selection_shows_in_the_focused_pane_or_focuses_the_pane_showing_it() {
        let mut rt = runtime(split_3_scene);
        rt.update(|s, _| s.actions.push(Action::Select("D4".into())));
        settle(&mut rt);
        assert_eq!(rt.state.split.tree.focus, 3, "the iPad's pane takes focus");
        assert_eq!(devices(&rt), [Some("A1".into()), Some("pixel_9".into()), Some("D4".into())], "nothing shows twice");
        rt.update(|s, _| s.actions.push(Action::Select("pixel_tablet".into())));
        settle(&mut rt);
        assert_eq!(devices(&rt)[2], Some("pixel_tablet".into()), "a device on no pane replaces the focused one's");
    }

    #[test]
    fn each_pane_keeps_its_own_view() {
        let mut rt = runtime(split_mixed_scene);
        assert!(rt.state.scene.view3d.on, "the focused pane is 3D");
        press(&mut rt, "pane-screen-2");
        assert_eq!(rt.state.split.tree.focus, 2);
        assert!(!rt.state.scene.view3d.on, "the Pixel's pane is flat");
        press(&mut rt, "pane-title-1");
        assert!(rt.state.scene.view3d.on, "back to the iPhone's 3D");
        press(&mut rt, "pane-3d-1");
        assert!(!rt.state.scene.view3d.on && !rt.state.split.tree.pane(1).unwrap().view3d, "its toggle is ⌘3's");
        press(&mut rt, "pane-3d-2");
        assert_eq!(rt.state.split.tree.focus, 1, "another pane's toggle leaves focus alone");
        assert!(rt.state.split.tree.pane(2).unwrap().view3d);
    }

    #[test]
    fn every_3d_pane_draws_its_own_scene_with_its_own_camera() {
        let mut rt = runtime(split_3d_scene);
        let marks: Vec<u32> = scenes(&rt.state).iter().map(|p| p.mark).collect();
        assert_eq!(marks, [SCENE_MARK + 2], "the unfocused 3D pane has a scene of its own beside the window's");
        assert!(element(&rt, "scene-3d").is_some(), "the focused pane's scene");
        assert!(element(&rt, "pane-scene-2").is_some(), "the Pixel's own scene at the same time");
        let pixel = rt.state.split.views.iter().find(|(p, _)| *p == 2).unwrap().1;
        assert_ne!(pixel.turn_now(), rt.state.scene.view3d.view.turn_now(), "each pane has its own camera");
        // A wheel over the Pixel's scene zooms its camera, not the iPhone's, and moves no focus.
        let window = rt.state.scene.view3d.view;
        rt.update(|s, tx| view_mut(s, 2).command(crate::scene::Command::Spin(1), tx.clock()));
        settle(&mut rt);
        assert_eq!(rt.state.scene.view3d.view.turn_now(), window.turn_now());
        assert_eq!(rt.state.split.tree.focus, 1);
        // Focus swaps the cameras: each pane keeps its own.
        let before = rt.state.split.views.iter().find(|(p, _)| *p == 2).unwrap().1.turn_now();
        rt.update(|s, _| {
            focus_now(s, 2);
        });
        settle(&mut rt);
        assert_eq!(rt.state.scene.view3d.view.turn_now(), before, "the Pixel's camera is the window's now");
        assert!(rt.state.split.views.iter().any(|(p, _)| *p == 1), "the iPhone's is kept");
        assert_eq!(scenes(&rt.state).iter().map(|p| p.mark).collect::<Vec<_>>(), [SCENE_MARK + 1]);
    }

    #[test]
    fn one_press_in_an_unfocused_pane_touches_its_device_and_focuses_it() {
        let mut s = crate::init();
        split_2_scene(&mut s);
        // As the app runs, minus the poll: what the press queued stays to be read.
        let mut rt = Runtime::new(s, crate::view::view, (1500.0, 900.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let (x, y) = rt.find("pane-screen-2").expect("the Pixel's screen");
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.split.tree.focus, 2, "focus moves on the press, not after");
        assert_eq!(rt.state.selected.as_deref(), Some("pixel_9"), "the toolbar, inspector and keys follow at once");
        let down = rt.state.inputs.iter().find_map(|i| match i {
            crate::Input::Down(x, y) => Some((*x, *y)),
            _ => None,
        });
        let (dx, dy) = down.expect("the press is a touch on the Pixel");
        assert!((dx - 180.0).abs() < 4.0 && (dy - 400.0).abs() < 4.0, "in the Pixel's pixels, its middle: {dx},{dy}");
        rt.pointer_move(x + 30.0, y);
        rt.pointer_up(x + 30.0, y);
        rt.frame(1.0 / 60.0);
        let phases: Vec<&str> = rt
            .state
            .inputs
            .iter()
            .filter_map(|i| match i {
                crate::Input::Down(..) => Some("down"),
                crate::Input::Move(..) => Some("move"),
                crate::Input::Up(..) => Some("up"),
                _ => None,
            })
            .collect();
        assert_eq!(phases.first(), Some(&"down"));
        assert_eq!(phases.last(), Some(&"up"), "the whole swipe, nothing swallowed: {phases:?}");
        assert!(rt.state.split.gesture.is_none());
        // Hover moves no focus.
        let (ax, ay) = rt.find("pane-screen-1").expect("the iPhone's pane, now unfocused");
        rt.pointer_move(ax, ay);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.split.tree.focus, 2);
    }

    #[test]
    fn frames_stream_once_per_device_and_only_on_screen() {
        let mut rt = runtime(split_3_scene);
        // The iPhone in a second pane draws the window's own surface: no second connection.
        rt.update(|s, _| {
            s.split.tree.pane_mut(3).unwrap().device = Some("A1".into());
        });
        settle(&mut rt);
        let side: Vec<String> = rt.state.split.side.iter().map(|p| p.info.udid.clone()).collect();
        assert_eq!(side, ["pixel_9"], "the iPad left the screen and its connection went");
        assert!(element(&rt, "pane-screen-3").is_some(), "the iPhone's second pane mirrors the stage");
        rt.update(|s, _| s.split.tree.pane_mut(2).unwrap().device = Some("A1".into()));
        settle(&mut rt);
        assert!(rt.state.split.side.is_empty(), "one device on screen, one connection: the window's");
    }

    #[test]
    fn the_divider_says_how_to_resize() {
        let rt = runtime(split_2_scene);
        let d = element(&rt, "split-divider-").expect("the divider");
        assert_eq!(d.help.as_deref(), Some("Drag to resize the panes"));
    }

    #[test]
    fn a_divider_drag_resizes_and_holds_the_minimum() {
        let mut rt = runtime(split_2_scene);
        let d = element(&rt, "split-divider-").expect("the divider");
        let (x, y) = (d.rect[0] + d.rect[2] / 2.0, d.rect[1] + d.rect[3] / 2.0);
        drag_to(&mut rt, (x, y), (x + 100.0, y));
        let r = rt.state.split.tree.clone().split_at("").unwrap().ratio;
        assert!(r > 0.55, "{r}");
        let d = element(&rt, "split-divider-").expect("the divider");
        let (x, y) = (d.rect[0] + d.rect[2] / 2.0, d.rect[1] + d.rect[3] / 2.0);
        drag_to(&mut rt, (x, y), (x - 2000.0, y));
        let w = element(&rt, "pane-1").unwrap().rect[2];
        assert!(w >= split::MIN_PANE - 1.0, "{w}");
    }

    /// A pane (`pane-3`) or a split's container or divider (`split-01`, `split-divider-01`).
    fn is_geometry(k: &str) -> bool {
        k.strip_prefix("pane-").is_some_and(|id| id.chars().all(|c| c.is_ascii_digit()))
            || k.strip_prefix("split-divider-")
                .or_else(|| k.strip_prefix("split-"))
                .is_some_and(|p| p.chars().all(|c| c == '0' || c == '1'))
    }

    /// The panes and dividers of every split scene: as laid out on the first frame, and settled.
    fn split_layout(rt: &Runtime<State>) -> Vec<(String, [i32; 4])> {
        let mut out: Vec<(String, [i32; 4])> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.key.filter(|k| is_geometry(k)).map(|k| (k, e.rect.map(|v| v.round() as i32))))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn split_scenes_lay_out_on_their_first_frame() {
        for (name, scene) in SCENES {
            let mut s = crate::init();
            scene(&mut s);
            let mut rt = Runtime::new(s, crate::view::view, (1500.0, 900.0), Env::new(true, 2.0));
            rt.poll = Some(crate::poll);
            rt.frame(0.0);
            let first = split_layout(&rt);
            settle(&mut rt);
            let settled = split_layout(&rt);
            let differ: Vec<_> = first.iter().filter(|e| !settled.contains(e)).collect();
            assert!(differ.is_empty(), "{name}: first frame differs from the settled one: {differ:?}");
        }
    }

    /// A nested divider (rune-kit's `SplitPane`, #851) resizes its own split, holds the minimum,
    /// and Escape mid-drag puts its share back.
    #[test]
    fn a_nested_divider_drags_its_own_split_and_escape_puts_it_back() {
        let mut rt = runtime(split_3_scene);
        let ratio = |rt: &Runtime<State>, path: &str| rt.state.split.tree.clone().split_at(path).unwrap().ratio;
        let d = element(&rt, "split-divider-1").expect("the second column's divider");
        assert_eq!(d.role, "separator");
        assert!(d.rect[2] > d.rect[3], "a divider between panes one above the other is wide: {:?}", d.rect);
        let (root, before) = (ratio(&rt, ""), ratio(&rt, "1"));
        let (x, y) = center(&rt, "split-divider-1");
        drag_to(&mut rt, (x, y), (x, y + 80.0));
        let after = ratio(&rt, "1");
        assert!(after > before + 0.05, "{before} -> {after}");
        assert_eq!(ratio(&rt, ""), root, "the outer split keeps its share");
        // Far past the bottom: the lower pane keeps the minimum.
        let (x, y) = center(&rt, "split-divider-1");
        drag_to(&mut rt, (x, y), (x, y + 2000.0));
        let h = element(&rt, "pane-3").unwrap().rect[3];
        assert!(h >= split::MIN_PANE - 1.0, "{h}");
        // Escape mid-drag: the share it had.
        let held = ratio(&rt, "1");
        let (x, y) = center(&rt, "split-divider-1");
        rt.pointer_down(x, y);
        for i in 1..=4 {
            rt.pointer_move(x, y - 40.0 * i as f32);
            rt.frame(1.0 / 60.0);
        }
        assert!(ratio(&rt, "1") < held - 0.05, "the drag moved it");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.pointer_up(x, y - 160.0);
        settle(&mut rt);
        assert!((ratio(&rt, "1") - held).abs() < 1e-4, "Escape put it back: {} vs {held}", ratio(&rt, "1"));
    }

    fn center(rt: &Runtime<State>, key: &str) -> (f32, f32) {
        let r = element(rt, key).unwrap_or_else(|| panic!("{key}")).rect;
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }

    #[test]
    fn a_device_row_dropped_in_each_zone() {
        // The middle of a pane shows it there.
        let mut rt = runtime(split_2_scene);
        let from = center(&rt, &crate::view::row_key("device-row", "D4"));
        let to = center(&rt, "pane-2");
        drag_to(&mut rt, from, to);
        assert_eq!(devices(&rt), [Some("A1".into()), Some("D4".into())]);
        assert_eq!(rt.state.selected.as_deref(), Some("D4"), "the drop is focused");
        assert!(rt.state.split.drag.is_none());
        // Near an edge it splits that way.
        for (edge, want) in [
            (Edge::Right, vec![Some("A1"), Some("pixel_9"), Some("D4")]),
            (Edge::Left, vec![Some("A1"), Some("D4"), Some("pixel_9")]),
            (Edge::Top, vec![Some("A1"), Some("D4"), Some("pixel_9")]),
            (Edge::Bottom, vec![Some("A1"), Some("pixel_9"), Some("D4")]),
        ] {
            let mut rt = runtime(split_2_scene);
            let from = center(&rt, &crate::view::row_key("device-row", "D4"));
            let [x, y, w, h] = element(&rt, "pane-2").unwrap().rect;
            let at = match edge {
                Edge::Left => (x + 6.0, y + h / 2.0),
                Edge::Right => (x + w - 6.0, y + h / 2.0),
                Edge::Top => (x + w / 2.0, y + 6.0),
                Edge::Bottom => (x + w / 2.0, y + h - 6.0),
            };
            drag_to(&mut rt, from, at);
            let got: Vec<Option<String>> = devices(&rt);
            let want: Vec<Option<String>> = want.into_iter().map(|d| d.map(String::from)).collect();
            assert_eq!(got, want, "{edge:?}");
            let Node::Split(root) = &rt.state.split.tree.root else { panic!() };
            let Node::Split(inner) = root.second.as_ref() else { panic!("{edge:?}: the Pixel's pane split") };
            assert_eq!(inner.axis, edge.axis(), "{edge:?}");
        }
    }

    #[test]
    fn a_device_dropped_on_the_one_pane_stage_edge_splits_it() {
        let mut rt = runtime(|s| {
            running(s);
            s.split.tree = Tree::new(Some("A1".into()));
        });
        let from = center(&rt, &crate::view::row_key("device-row", "pixel_9"));
        let [x, y, w, h] = rt.state.split.stage_rect.expect("the stage laid out");
        drag_to(&mut rt, from, (x + w - 8.0, y + h / 2.0));
        assert_eq!(devices(&rt), [Some("A1".into()), Some("pixel_9".into())]);
    }

    #[test]
    fn a_pane_title_dragged_swaps_or_moves() {
        let mut rt = runtime(split_3_scene);
        let from = center(&rt, "pane-name-1");
        let to = center(&rt, "pane-3");
        drag_to(&mut rt, from, to);
        assert_eq!(devices(&rt), [Some("D4".into()), Some("pixel_9".into()), Some("A1".into())], "the middle swaps");
        let mut rt = runtime(split_3_scene);
        let from = center(&rt, "pane-name-3");
        let [x, y, _, h] = element(&rt, "pane-1").unwrap().rect;
        drag_to(&mut rt, from, (x + 6.0, y + h / 2.0));
        assert_eq!(devices(&rt), [Some("D4".into()), Some("A1".into()), Some("pixel_9".into())], "an edge moves it there");
        assert_eq!(rt.state.split.tree.len(), 3);
    }

    #[test]
    fn the_menus_split_and_move() {
        let mut rt = runtime(split_2_scene);
        press(&mut rt, "pane-more-2");
        assert!(element(&rt, "pane-menu").is_some());
        press(&mut rt, "pane-menu-move-1");
        assert_eq!(devices(&rt), [Some("pixel_9".into()), Some("A1".into())], "Move to Pane 1 swaps");
        let mut rt = runtime(split_2_scene);
        rt.update(|s, tx| crate::device_menu::pick(s, "D4", crate::device_menu::Pick::SplitBelow, tx));
        settle(&mut rt);
        assert_eq!(devices(&rt), [Some("A1".into()), Some("D4".into()), Some("pixel_9".into())], "Open In › Split Below");
        assert_eq!(rt.state.selected.as_deref(), Some("D4"));
    }

    #[test]
    fn the_layout_survives_a_relaunch() {
        let mut rt = runtime(split_3_scene);
        settle(&mut rt);
        let saved = rt.state.prefs.current.stage_splits.get(MAIN).cloned().expect("saved");
        let json = serde_json::to_string(&rt.state.prefs.current).unwrap();
        let back: crate::settings::Settings = serde_json::from_str(&json).unwrap();
        let mut s = crate::init();
        s.prefs.current = back;
        restore(&mut s);
        assert_eq!(s.split.tree, saved);
        assert_eq!(s.selected.as_deref(), Some("A1"), "the focused pane's device is selected");
    }
    #[test]
    fn a_closed_panes_old_area_drops_into_the_pane_that_grew() {
        let mut rt = runtime(|s| {
            split_2_scene(s);
            s.split.tree.split(2, Edge::Right, Some("D4".into()), false);
            add_side(s, "D4", (834, 1194), [120, 60, 40]);
        });
        let ids: Vec<PaneId> = rt.state.split.tree.panes().iter().map(|p| p.id).collect();
        assert_eq!(ids.len(), 3);
        let [x, y, w, h] = element(&rt, &format!("pane-{}", ids[1])).expect("the middle pane").rect;
        let at = [x + w / 2.0, y + h / 2.0];
        assert_eq!(target_at(&rt.state, at).map(|(p, _)| p), Some(ids[1]));
        rt.update(|s, _| close_pane(s, ids[1]));
        settle(&mut rt);
        let (pane, _) = target_at(&rt.state, at).expect("something is there");
        assert_ne!(pane, ids[1]);
        assert!(rt.state.split.tree.has_pane(pane), "the drop lands in a pane that exists");
        assert!(rt.state.split.rects.iter().all(|(p, _)| rt.state.split.tree.has_pane(*p)));
    }

    #[test]
    fn a_3d_pane_moved_onto_the_focused_flat_pane_arrives_3d() {
        let mut rt = runtime(split_2_scene);
        rt.update(|s, _| {
            s.scene.view3d = crate::scene::Toggle { on: false, supported: true, ..Default::default() };
            s.split.tree.pane_mut(2).unwrap().view3d = true;
            drop_on(s, Source::Pane(2), 1, Zone::Center);
        });
        settle(&mut rt);
        let t = &rt.state.split.tree;
        assert_eq!(t.focus, 1);
        assert_eq!(t.pane(1).unwrap().device.as_deref(), Some("pixel_9"));
        assert!(t.pane(1).unwrap().view3d, "the 3D pane's choice arrived with it");
        assert!(rt.state.scene.view3d.on, "the window's view follows the focused pane");
        assert!(!t.pane(2).unwrap().view3d);
    }

    #[test]
    fn keys_on_an_unfocused_panes_screen_focus_it_first() {
        let mut rt = runtime(split_2_scene);
        assert_eq!(rt.state.split.tree.focus, 1);
        rt.update(|s, tx| {
            let k = KeyEvent::from(Key::Text("a".into()));
            assert!(pane_key(s, 2, &k, tx));
        });
        assert_eq!(rt.state.split.tree.focus, 2, "the pane took focus");
        assert_eq!(rt.state.selected.as_deref(), Some("pixel_9"), "and its device the window's selection");
        assert!(rt.state.inputs.iter().any(|i| matches!(i, crate::Input::Key(_))));
    }

    #[test]
    fn an_unsplit_poll_leaves_the_saved_tree_alone() {
        let mut rt = runtime(|s| {
            running(s);
            s.split.tree = Tree::new(Some("A1".into()));
        });
        rt.update(|s, tx| {
            assert!(!poll(s, 1.0, tx) || s.split.side.is_empty());
        });
        assert!(!rt.state.prefs.current.stage_splits.contains_key(MAIN));
        assert!(rt.state.split.connecting.is_empty() && rt.state.split.side.is_empty());
    }

    #[test]
    fn each_panes_camera_survives_a_relaunch() {
        let mut rt = runtime(split_3d_scene);
        rt.update(|s, tx| s.scene.view3d.view.command(crate::scene::Command::Spin(-1), tx.clock()));
        settle(&mut rt);
        let window = pose_of(&rt.state.scene.view3d.view);
        let pixel = pose_of(&rt.state.split.views.iter().find(|(p, _)| *p == 2).unwrap().1);
        assert_ne!(window, pixel, "two cameras");
        let saved = rt.state.prefs.current.stage_splits.get(MAIN).cloned().expect("saved");
        assert_eq!(saved.pane(1).unwrap().camera, Some(window), "the focused pane's is the window's");
        assert_eq!(saved.pane(2).unwrap().camera, Some(pixel));
        // Relaunched: the focused pane's camera is the window's again, the other's its own.
        let json = serde_json::to_string(&rt.state.prefs.current).unwrap();
        let mut s = crate::init();
        crate::demo(&mut s);
        s.prefs.current = serde_json::from_str(&json).unwrap();
        restore(&mut s);
        assert_eq!(pose_of(&s.scene.view3d.view), window);
        s.scene.view3d.supported = true;
        add_side(&mut s, "pixel_9", (360, 800), [40, 120, 60]);
        let mut rt = Runtime::new(s, crate::view::view, (1500.0, 900.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.frame(0.0);
        settle(&mut rt);
        assert!(rt.state.scene.view3d.on, "the focused pane was 3D");
        let back = rt.state.split.views.iter().find(|(p, _)| *p == 2).map(|(_, v)| pose_of(v));
        assert_eq!(back, Some(pixel), "the Pixel's pane looks from where it did");
        assert_eq!(scenes(&rt.state).iter().map(|p| pose_of(&p.view)).collect::<Vec<_>>(), [pixel], "and draws from there");
        // Focusing it makes its saved camera the window's.
        rt.update(|s, _| {
            focus_now(s, 2);
        });
        settle(&mut rt);
        assert_eq!(pose_of(&rt.state.scene.view3d.view), pixel);
    }

    #[test]
    fn a_camera_on_its_way_is_saved_where_it_comes_to_rest() {
        let mut rt = runtime(split_3d_scene);
        let before = rt.state.split.tree.pane(2).unwrap().camera.expect("kept");
        rt.update(|s, tx| view_mut(s, 2).command(crate::scene::Command::Spin(1), tx.clock()));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.split.views.iter().any(|(p, v)| *p == 2 && v.moving()), "the turn is on its way");
        assert_eq!(rt.state.split.tree.pane(2).unwrap().camera, Some(before), "not rewritten mid-motion");
        settle(&mut rt);
        let after = rt.state.split.tree.pane(2).unwrap().camera.unwrap();
        assert_ne!(after, before);
        assert_eq!(after, pose_of(&rt.state.split.views.iter().find(|(p, _)| *p == 2).unwrap().1), "its rest");
    }

    #[test]
    fn a_flat_focused_pane_that_never_was_3d_keeps_no_camera() {
        let rt = runtime(split_2_scene);
        assert!(rt.state.split.tree.panes().iter().all(|p| p.camera.is_none()), "nothing 3D, nothing saved");
    }

    #[test]
    fn an_unfocused_3d_pane_shows_its_device_with_its_pair_where_the_scene_samples_it() {
        let rt = runtime(split_pair_scene);
        assert_eq!(rt.state.split.tree.focus, 1);
        assert!(!rt.state.scene.view3d.on, "the focused Pixel is flat");
        assert_eq!(scenes(&rt.state).iter().map(|p| p.mark).collect::<Vec<_>>(), [SCENE_MARK + 2]);
        let (slot, _) = rt.presented("pane-scene-2").expect("the iPhone's own scene");
        let (phone, _) = rt.presented("pane-screen-2").expect("the iPhone's screen");
        let (head, _) = rt.presented("pane-companion-2").expect("the head unit's screen beside it");
        let body = crate::scene::body_of(&rt.state, rt.state.devices.iter().find(|d| d.udid == "A1").unwrap()).unwrap();
        let placement = crate::scene::place(&body, (402, 874), Rotation::Deg0).unwrap();
        let pair = crate::scene::companion_for(&rt.state, "A1");
        assert!(pair.is_some() && crate::scene::companion_for(&rt.state, "pixel_9").is_none(), "the head unit is the iPhone's");
        let [left, right, up] = crate::scene::reach_of(body.clone(), placement, pair);
        let [alone, ..] = crate::scene::reach_of(body, placement, None);
        assert!(right > 4.0 * alone, "the margin holds both bodies: {right} against {alone}");
        let data = [crate::bezel::BAND, 402.0 / 874.0, left, up];
        let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01);
        let want = crate::scene::screen_rect_sides(slot, 1.0, data, right);
        assert!(near(phone, want), "the phone's screen is laid out {phone:?}, the compositor's {want:?}");
        let want = crate::scene::companion_rect(slot, 1.0, data, right, 800.0 / 480.0);
        assert!(near(head, want), "the head unit's screen is laid out {head:?}, the compositor's {want:?}");
        assert!(head[0] >= phone[0] + phone[2], "side by side: {phone:?} then {head:?}");
        // The pair is the iPhone's: the Pixel's pane in 3D stands alone, and the window's scene
        // (the Pixel's) draws no head unit.
        assert!(rt.presented("companion-screen").is_none());
        assert!(!crate::scene::paired(&rt.state));
    }

    #[test]
    fn four_3d_panes_each_draw_their_own_scene_lit_by_their_own_devices_environment() {
        let rt = runtime(split_3d_4_env_scene);
        let mut marks: Vec<u32> = scenes(&rt.state).iter().map(|p| p.mark).collect();
        marks.sort();
        assert_eq!(marks, [SCENE_MARK + 2, SCENE_MARK + 3, SCENE_MARK + 4], "three panes beside the window's own scene");
        assert!(element(&rt, "scene-3d").is_some());
        let lit = |d: &str| crate::scene::pane_env::draw_for(&rt.state, d);
        let (iphone, pixel, ipad) = (lit("A1").expect("daylight"), lit("pixel_9").expect("sun"), lit("D4").expect("rain"));
        assert!(lit("pixel_tablet").is_none(), "the tablet's device has no environment");
        assert_ne!(iphone.uniform, pixel.uniform, "each its own light");
        assert_eq!(ipad.uniform[11], 1.0, "rain on the iPad's glass only");
        assert_eq!((iphone.uniform[11], pixel.uniform[11]), (0.0, 0.0));
        // The pane titles say which.
        let names: Vec<String> = (1..=3).map(|id| text_of(&rt, &format!("pane-env-{id}"))).collect();
        assert_eq!(names, ["daylight", "sunlight", "daylight"]);
        assert!(element(&rt, "pane-env-4").is_none(), "an unlit pane names none");
        let views: Vec<_> = scenes(&rt.state).iter().map(|p| p.view.turn_now()).collect();
        assert!(views[0] != views[1] && views[1] != views[2], "each its own camera");
    }
}
