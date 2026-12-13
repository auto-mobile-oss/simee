//! The DevTools host (#3862, part of #3842): a panel registry docked in simee's own window, and a
//! Console over simee's own log as its first panel. It is built only with the `devtools` Cargo
//! feature (and in test builds, so `cargo test devtools` runs on every host); a release build
//! leaves the feature off and gets `devtools_off.rs`, whose every function does nothing, and
//! `scripts/check-devtools-absent.sh` proves the binary has none of this.
//!
//! - **The ring** is [`sim_core::devtools::Ring`] behind a process-wide lock: [`dlog!`] (the
//!   desktop's replacement for `eprintln!`) prints the line as before and records it, redacted as
//!   it enters, from launch and from any thread, whether or not the host is open.
//! - **Closed, it costs nothing**: [`dock`] returns the window unchanged, [`poll`] asks for no
//!   frame and no wake, and a recorded event wakes the window only while the host is open
//!   ([`OPEN`]). A test asserts it.
//! - **The panels** are rows of [`PANELS`]: a type with a view and a JSON `snapshot`. The
//!   snapshots reach the API through [`publisher`]: a thread that writes them to
//!   `<state dir>/devtools/host.json` (`sim_core::devtools_store`) a moment after they change,
//!   which the `devtools` method reads. It is not the window's thread and wakes no frame.
//! - **Persistence**: the dock side, the size and the selected panel are the settings'
//!   `devtools` ([`crate::settings::DevtoolsPrefs`]), written like every other setting.
//!
//! The ring, the filters and the commands are `sim_core::devtools` (no Rune types); the Console's
//! view is `devtools/console.rs`.

#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rune::tok::{Theme, radius, type_};
use rune::{Color, El, KeyEvent, Tx, Waker, col, row, text};
use serde_json::Value;
use sim_core::devtools::{self, Dock, Level, PanelInfo, Ring};

use crate::State;
use crate::shortcut_label::Shortcut;

mod actions;
mod console;
mod elements;
pub mod publisher;
mod state;

/// Present in the binary only when the host is (it names the publisher thread):
/// `scripts/check-devtools-absent.sh` looks for it.
pub const MARKER: &str = "simee-devtools-host-present-marker";

/// Opens and closes the host: ⌘⌥J, or Ctrl+Shift+J on Windows (where Ctrl+Alt is AltGr).
pub const CHORD: Shortcut = Shortcut::new("mod+alt+j").on_windows("mod+shift+j");

// ----- the ring ---------------------------------------------------------------------------------

#[cfg(not(test))]
static RING: OnceLock<Mutex<Ring>> = OnceLock::new();

/// Whether the host is open: while it is not, a recorded event wakes nothing.
static OPEN: AtomicBool = AtomicBool::new(false);

static WAKER: Mutex<Option<Waker>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The process's event ring.
#[cfg(not(test))]
pub fn ring() -> MutexGuard<'static, Ring> {
    lock(RING.get_or_init(|| Mutex::new(Ring::default())))
}

/// Under test, one ring per thread, so another test's log line never lands in this one's (as for
/// `actions::log`). Each thread's ring is leaked, a few KB per test thread.
#[cfg(test)]
pub fn ring() -> MutexGuard<'static, Ring> {
    thread_local! {
        static RING: &'static Mutex<Ring> = Box::leak(Box::new(Mutex::new(Ring::default())));
    }
    lock(RING.with(|r| *r))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Records one line of simee's own log: its level read from what it says ([`Level::infer`]), the
/// module it came from as the target. Redacted as it enters the ring.
pub fn record(target: &str, line: &str) {
    record_at(Level::infer(line), target, line);
}

/// Records an event of a given level.
pub fn record_at(level: Level, target: &str, message: &str) {
    ring().push(now_ms(), level, target, message, &[]);
    publisher::dirty();
    wake();
}

/// Wakes the window, while the host is open.
fn wake() {
    if OPEN.load(Ordering::Relaxed)
        && let Some(wake) = lock(&WAKER).clone()
    {
        wake();
    }
}

// ----- the host's state -------------------------------------------------------------------------

/// The host in the window's [`State`].
#[derive(Default)]
pub struct Host {
    pub open: bool,
    pub console: console::Ui,
    pub state: state::Ui,
    pub actions: actions::Ui,
    pub elements: elements::Ui,
    /// The ring's `next_seq` the last frame drew, so a poll redraws only for new events.
    drawn_seq: u64,
}

/// One panel of the registry: what it is, how it draws and what its JSON snapshot says.
pub struct Panel {
    pub info: &'static PanelInfo,
    pub view: fn(&State, Theme) -> El,
    pub snapshot: fn(&State) -> Value,
}

/// The registered panels, in tab order; `sim_core::devtools::PANELS` names the same ones.
pub static PANELS: &[Panel] = &[
    Panel { info: &devtools::PANELS[0], view: console::view, snapshot: console::snapshot },
    Panel { info: &devtools::PANELS[1], view: state::view, snapshot: state::snapshot },
    Panel { info: &devtools::PANELS[2], view: actions::view, snapshot: actions::snapshot },
    Panel { info: &devtools::PANELS[3], view: elements::view, snapshot: elements::snapshot },
];

/// The selected panel: the settings' choice, or the first when it names none that exists.
pub fn selected(s: &State) -> &'static Panel {
    PANELS.iter().find(|p| p.info.id == s.prefs.current.devtools.panel).unwrap_or(&PANELS[0])
}

/// Every panel's snapshot as the window shows it, for the tests.
#[cfg(test)]
pub fn snapshots(s: &State) -> Vec<(&'static str, Value)> {
    PANELS.iter().map(|p| (p.info.id, (p.snapshot)(s))).collect()
}

/// The dock side the window uses now.
pub fn dock_side(s: &State) -> Dock {
    s.prefs.current.devtools.dock
}

/// The host's size along its dock's axis, kept sane.
pub fn size(s: &State) -> f32 {
    devtools::clamp_size(s.prefs.current.devtools.size, dock_side(s))
}

/// Opens the host, or closes it.
pub fn toggle(s: &mut State) {
    s.devtools.open = !s.devtools.open;
    OPEN.store(s.devtools.open, Ordering::Relaxed);
    if !s.devtools.open {
        // A pause held actions the user never sees now: they run.
        actions::release(s);
        // The API's copy of the tree goes with the host: a closed host publishes none.
        *lock(&state::PUBLISHED) = None;
        s.devtools.actions.tree_digest = None;
        elements::release(s);
        publisher::dirty();
    }
}

/// The actions `poll` runs now, each with whether Step let it out (#3849): the queue, past the
/// Actions panel's pause.
pub fn take_actions(s: &mut State) -> Vec<(crate::Action, bool)> {
    actions::take(s)
}

pub use actions::Probe;

/// Starts timing an action `poll` is about to run.
pub fn before_action(s: &State, action: &crate::Action, stepped: bool) -> Probe {
    actions::before(s, action, stepped)
}

/// Records the action [`before_action`] timed.
pub fn after_action(s: &State, probe: Probe) {
    actions::after(s, probe);
}

/// Called once the window has a waker: the host wakes the window for new events while it is open,
/// and the snapshots are published for the API.
pub fn start(waker: Waker) {
    *lock(&WAKER) = Some(waker);
    if !crate::headless()
        && let Some(dir) = crate::state_dir::get()
    {
        publisher::start(sim_core::devtools_store::dir_in(&dir));
    }
}

/// Every poll: while the host is open, a frame for events that arrived since the last one.
/// Closed, nothing: no frame and no wake.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    if !s.devtools.open {
        return false;
    }
    elements::poll(s, tx);
    let seq = ring().next_seq() + actions::log().next_seq();
    let mut changed = std::mem::replace(&mut s.devtools.drawn_seq, seq) != seq;
    // The State panel follows the state, and the API's copy of it follows the panel.
    let tree = state::tree(s);
    let digest = sim_core::devtools_actions::digest(&tree);
    if s.devtools.actions.tree_digest.replace(digest) != Some(digest) {
        *lock(&state::PUBLISHED) = Some(tree);
        publisher::dirty();
        changed = true;
    }
    changed
}

/// ⌘⌥J.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if !CHORD.matches(k) {
        return false;
    }
    toggle(s);
    tx.request_poll();
    true
}

// ----- the view ---------------------------------------------------------------------------------

/// `root` with the host docked beside it, when it is open; unchanged when it is not.
pub fn dock(root: El, s: &State, t: Theme) -> El {
    if !s.devtools.open {
        return root;
    }
    // Inspect mode's layer and outlines sit over the app, not the host.
    let root = match elements::overlay(s) {
        Some(layer) => root.child(layer),
        None => root,
    };
    let (side, size) = (dock_side(s), size(s));
    let panel = host_panel(s, t, side);
    match side {
        Dock::Bottom => col().key("devtools-dock").w_full().h_full().child(root.grow(1.0).min_h(0.0)).child(panel.w_full().h(size)),
        Dock::Right => row().key("devtools-dock").w_full().h_full().child(root.grow(1.0).min_w(0.0)).child(panel.h_full().w(size)),
        Dock::Left => row().key("devtools-dock").w_full().h_full().child(panel.h_full().w(size)).child(root.grow(1.0).min_w(0.0)),
    }
}

/// A small button of the host's header.
pub(crate) fn chip(key: &str, label: &str, help: &str, on: Option<bool>, t: Theme, press: fn(&mut State)) -> El {
    let selected = on == Some(true);
    let mut c = row()
        .key(key.to_owned())
        .role("button")
        .label(help.to_owned())
        .help(help.to_owned())
        .h(22.0)
        .px(7.0)
        .center_y()
        .radius(radius::SM)
        .fill(if selected { rune::tok::accent(0, true) } else { t.control_off })
        .hover(t.hover)
        .on_press(press)
        .child(text(label.to_owned()).font(type_::LABEL).color(if selected { Color::WHITE } else { t.text }));
    if let Some(on) = on {
        c = c.checked(on);
    }
    c
}

fn set_dock(s: &mut State, dock: Dock) {
    s.prefs.current.devtools.dock = dock;
    // Each dock axis has its own sane size: a bottom panel's height isn't a side panel's width.
    s.prefs.current.devtools.size = 0.0;
}

fn resize(s: &mut State, by: f32) {
    let now = size(s);
    s.prefs.current.devtools.size = devtools::clamp_size(now + by, dock_side(s));
}

fn select_panel(s: &mut State, id: &str) {
    s.prefs.current.devtools.panel = id.to_owned();
}

fn host_panel(s: &State, t: Theme, side: Dock) -> El {
    let current = selected(s);
    let mut tabs = row().key("devtools-tabs").role("tablist").label("DevTools panels").gap(2.0).center_y();
    for (i, p) in PANELS.iter().enumerate() {
        let id = p.info.id;
        tabs = tabs.child(
            row()
                .key(format!("devtools-tab-{id}"))
                .role("tab")
                .label(p.info.name)
                .help(p.info.summary)
                .position_in_set(i + 1, PANELS.len())
                .focusable(true)
                .focus_selected(std::ptr::eq(p, current))
                .h(24.0)
                .px(10.0)
                .center_y()
                .radius(radius::SM)
                .fill(if std::ptr::eq(p, current) { t.control_off } else { Color::TRANSPARENT })
                .hover(t.hover)
                .on_press(move |s: &mut State| select_panel(s, id))
                .child(text(p.info.name).font(type_::LABEL).color(t.text)),
        );
    }
    let docks = row().key("devtools-docks").gap(2.0).center_y().children(Dock::ALL.map(|d| {
        let (key, label, help): (&str, &str, &str) = match d {
            Dock::Bottom => ("devtools-dock-bottom", "Bottom", "Dock DevTools at the bottom"),
            Dock::Right => ("devtools-dock-right", "Right", "Dock DevTools on the right"),
            Dock::Left => ("devtools-dock-left", "Left", "Dock DevTools on the left"),
        };
        let press: fn(&mut State) = match d {
            Dock::Bottom => |s| set_dock(s, Dock::Bottom),
            Dock::Right => |s| set_dock(s, Dock::Right),
            Dock::Left => |s| set_dock(s, Dock::Left),
        };
        chip(key, label, help, Some(d == side), t, press)
    }));
    let header =
        row()
            .key("devtools-header")
            .w_full()
            .px(8.0)
            .py(4.0)
            .gap(8.0)
            .flex_wrap()
            .center_y()
            .child(tabs)
            .child(row().grow(1.0))
            .child(docks)
            .child(chip("devtools-copy", "Copy", "Copy this panel's snapshot as JSON", None, t, |_| {}).on_press(
                |s: &mut State, tx: &mut Tx| tx.copy(serde_json::to_string_pretty(&(selected(s).snapshot)(s)).unwrap_or_default()),
            ))
            .child(chip("devtools-smaller", "−", "Make DevTools smaller", None, t, |s| resize(s, -40.0)))
            .child(chip("devtools-larger", "+", "Make DevTools larger", None, t, |s| resize(s, 40.0)))
            .child(chip("devtools-close", "×", "Close DevTools", None, t, toggle));
    col()
        .key("devtools")
        .role("region")
        .label("DevTools")
        .fill(t.card)
        .border(1.0, t.card_border)
        .child(header)
        .child((current.view)(s, t).grow(1.0).min_h(0.0).min_w(0.0))
}

// ----- scenes -----------------------------------------------------------------------------------

/// Events a scene's ring holds: every level, a long line, a field and a secret that was masked.
/// A scene event: level, target, message and fields.
type Demo = (Level, &'static str, &'static str, &'static [(&'static str, &'static str)]);

pub fn demo_ring() -> Ring {
    let mut r = Ring::new(devtools::CAPACITY);
    let events: [Demo; 8] = [
        (Level::Info, "simee_desktop", "simee-desktop: started", &[]),
        (Level::Debug, "simee_desktop::scan", "scanned 4 devices in 38 ms", &[("devices", "4")]),
        (Level::Info, "simee_desktop::lease_notice", "lease read for pixel_tablet: free", &[("device", "pixel_tablet")]),
        (Level::Warn, "simee_desktop::health", "simee-desktop: doctor is slow: 2.4 s", &[]),
        (
            Level::Error,
            "simee_desktop::share",
            "simee-desktop: sign in failed: refused (token=abc123secret)",
            &[("authorization", "Bearer abc123")],
        ),
        (Level::Trace, "simee_desktop::view", "frame 118: 3.1 ms", &[]),
        (Level::Info, "simee_desktop::net", "request sent with ghp_a1B2a1B2a1B2a1B2a1B2a1B2a1B2", &[]),
        (
            Level::Info,
            "simee_desktop::player",
            "a long line that runs past the panel's edge so the row has to truncate it instead of growing the window sideways",
            &[],
        ),
    ];
    for (i, (level, target, msg, fields)) in events.iter().enumerate() {
        r.push(1_700_000_000_000 + i as u64 * 1_250, *level, target, msg, fields);
    }
    r
}

fn demo(s: &mut State, side: Dock) {
    crate::demo(s);
    *ring() = demo_ring();
    s.devtools.open = true;
    s.prefs.current.devtools.dock = side;
}

fn scene_bottom(s: &mut State) {
    demo(s, Dock::Bottom);
}

fn scene_right(s: &mut State) {
    demo(s, Dock::Right);
}

fn scene_filtered(s: &mut State) {
    demo(s, Dock::Bottom);
    for line in ["level warn", "find fail", "nonsense"] {
        console::apply(&mut s.devtools.console, line, &ring());
    }
}

fn scene_closed(s: &mut State) {
    demo(s, Dock::Bottom);
    s.devtools.open = false;
}

/// The host's headless scenes.
pub static SCENES: &[crate::Scene] = &[
    ("devtools", scene_bottom),
    ("devtools-closed", scene_closed),
    ("devtools-filtered", scene_filtered),
    ("devtools-right", scene_right),
];

#[cfg(test)]
mod tests;
