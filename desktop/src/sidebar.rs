//! The right sidebar (#662): a host for the device's data panes, one at a time, under an animated
//! tab bar. The canvas shows the device alone; everything about it that is data (its tools, its
//! log, its network, its storage and so on) is a pane here.
//!
//! - **Panes**, in a stable order ([`PaneId::ALL`]): Tools, Logs, Network, Storage, Processes,
//!   Preferences, Database, Certificates and Memory. Each has an icon and a name, and
//!   is the same on iOS and Android: a pane whose data a platform can't supply yet still shows,
//!   with an empty state that says why and links the issue for it ([`empty_state`]).
//! - **The tab bar** at the sidebar's top has a tab per pane and an indicator that slides to the
//!   selected one ([`tab_bar`], [`plan`]). With room, every tab shows its icon and name; narrower,
//!   only the selected tab keeps its name; narrower still, the tabs that don't fit go into a …
//!   menu at the bar's end, and the selected tab always stays on the bar.
//! - **Choosing a pane:** a tab, the … menu, ⌘⌥1…⌘⌥9 (in order), ⌘⌥L and ⌘⌥N (Logs and Network),
//!   the View menu, Android's tool chips and the stage toolbar's Logs button. Choosing shows the
//!   sidebar if it is hidden.
//! - **Resources** is not a pane, nor in this panel at all (#701): its toggle at the bottom of the
//!   device list and ⌘⌥R turn the list into resource mode ([`crate::resources`]), and leave this
//!   panel as it is.
//! - **Per window:** the main window's choice is [`crate::settings::Settings::pane`], its width
//!   the inspector's ([`crate::panes`]); each pop-out has a sidebar of its own, closed until its
//!   user opens it ([`Popout`], by device in [`crate::settings::Settings::popout_panes`]).
//! - **Loading:** a pane's data loads while it is on screen, and only then ([`loading`]): the
//!   Network pane lists every few seconds while it shows in a visible window, and nothing at all
//!   while another pane is chosen or the sidebar is closed.
//!
//! The pane list is a table ([`PANES`]): one registration per pane, with its body for the main
//! window and, where it has one, for a pop-out. It is the seam #279's pane registry replaces:
//! adding a pane is a row here and a [`PaneId`].

use rune::tok::{self, Theme, radius, type_};
use rune::{El, Icon, KeyEvent, ScrollSpec, Tx, col, el, icon, row, text};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sim_core::platform::Platform;

use crate::panes::{Cause, Side};
use crate::{State, icons};

/// A pane of the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PaneId {
    /// The device's controls (iOS) and tools (Android, #562).
    #[default]
    Tools,
    /// The device's log, streaming.
    Logs,
    /// Shaping at the top, then one row per request ([`crate::requests`]).
    Network,
    /// App containers.
    Storage,
    Processes,
    /// Shared preferences (Android) and user defaults (iOS), live ([`crate::data`]).
    Preferences,
    /// Apps' SQLite databases (#185).
    Database,
    /// Trusted CAs and simee's inspection CA.
    Certificates,
    /// The memory tools (iOS `mem_*`, Android #415).
    Memory,
    /// Each camera's linked source, with previews (#324, [`crate::camera_tool`]).
    Camera,
    /// The Android SDK's inventory, updates and cleanup plan (#868, [`crate::tooling_pane`]).
    Tooling,
    /// Every recording on this host: list, open, keep, rename, delete (#1065, [`crate::recordings`]).
    Recordings,
    /// The device's recorded metrics, its budget's breaches marked on them and a pass/fail line
    /// (#670, [`crate::perf_pane`]).
    Performance,
    /// The host's camera sources: the permission, every source's preview and which devices use
    /// it (#1372, [`crate::camera_tool::sources_page`]). The Camera pane links the device's.
    CameraSources,
    /// The playing recording's input, device, app and marker events (#1056, [`crate::events`]).
    Events,
    /// A timeline script's steps as lanes, with play and scrub (#2161, [`crate::storyboard`]).
    Storyboard,
    /// What `doctor` found on this host, with a fix for each finding (#2382, [`crate::health`]).
    Health,
    /// Crashes, ANRs and native crashes of the watched devices, grouped (#3495, [`crate::failures_pane`]).
    Failures,
    /// The app's screen graph and the current screen (#3439, [`crate::nav_pane`]).
    Navigation,
    /// The device's accessibility tree: search, properties and Pick (#671, [`crate::a11y_pane`]).
    Accessibility,
}

impl PaneId {
    /// Whether the pane scrolls its own content, so its frame doesn't ([`body_area`]).
    pub fn scrolls_itself(self) -> bool {
        matches!(self, PaneId::Network | PaneId::Logs)
    }

    /// Every pane, in the tab bar's order.
    pub const ALL: [PaneId; 20] = [
        PaneId::Tools,
        PaneId::Logs,
        PaneId::Network,
        PaneId::Storage,
        PaneId::Processes,
        PaneId::Preferences,
        PaneId::Database,
        PaneId::Certificates,
        PaneId::Memory,
        PaneId::Camera,
        PaneId::Tooling,
        PaneId::Recordings,
        PaneId::Performance,
        PaneId::CameraSources,
        PaneId::Events,
        PaneId::Storyboard,
        PaneId::Health,
        PaneId::Failures,
        PaneId::Navigation,
        PaneId::Accessibility,
    ];

    /// Its registration in [`PANES`].
    pub fn pane(self) -> &'static Pane {
        &PANES[self as usize]
    }

    /// Its name in the settings and in element keys.
    pub fn id(self) -> &'static str {
        self.pane().id
    }

    /// The pane a settings file names, if this build has it.
    pub fn named(name: &str) -> Option<PaneId> {
        PaneId::ALL.into_iter().find(|p| p.id() == name)
    }

    pub fn name(self) -> &'static str {
        self.pane().name
    }

    pub fn icon(self) -> &'static Icon {
        self.pane().icon
    }

    /// The digit of its ⌘⌥ chord, by its place in the order: 1…9.
    pub fn digit(self) -> Option<char> {
        char::from_digit(self as u32 + 1, 10).filter(|c| *c != '0')
    }

    /// Its letter chord's key, kept from the streams that had one: L and N.
    pub fn letter(self) -> Option<char> {
        match self {
            PaneId::Logs => Some('l'),
            PaneId::Network => Some('n'),
            _ => None,
        }
    }

    /// Its shortcuts as the host writes them: `⌘⌥2, ⌘⌥L`; `Alt+2, Ctrl+Shift+L` on Windows.
    pub fn shortcuts(self) -> String {
        use crate::shortcut_label::{label_on, shown, sidebar_pane_on, view_toggle_on};
        let h = shown();
        let digit = self.digit().map(|d| sidebar_pane_on(h, d));
        let letter = self.letter().map(|c| view_toggle_on(h, c, c));
        digit.into_iter().chain(letter).map(|c| label_on(h, &c)).collect::<Vec<_>>().join(", ")
    }

    /// What its tab and buttons say: "Logs (⌘⌥2, ⌘⌥L)".
    pub fn help(self) -> String {
        format!("{} ({})", self.name(), self.shortcuts())
    }
}

impl Serialize for PaneId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.id())
    }
}

/// A pane a file names that this build doesn't have (`resources`, which #701 moved to the left
/// pane, or a later build's) is Tools, never a corrupt file; no pane at all is none.
pub fn lenient_pane<'de, D: Deserializer<'de>>(d: D) -> Result<Option<PaneId>, D::Error> {
    Ok(serde_json::Value::deserialize(d)?.as_str().map(|n| PaneId::named(n).unwrap_or_default()))
}

fn lenient_pane_or_default<'de, D: Deserializer<'de>>(d: D) -> Result<PaneId, D::Error> {
    lenient_pane(d).map(Option::unwrap_or_default)
}

// ----- the registry seam ------------------------------------------------------------------------

/// One pane's registration: what the tab bar shows for it, and its body in each window. #279's
/// pane registry takes this table's place (a registration per pane).
pub struct Pane {
    pub pane: PaneId,
    /// Its name in the settings and in element keys.
    pub id: &'static str,
    pub name: &'static str,
    pub icon: &'static Icon,
    /// Its body in the main window, for the device on the stage.
    pub body: fn(&State, Theme) -> El,
    /// Its body in a pop-out, for the pop-out's own device; `None`: the pane is the main window's.
    pub popout: Option<fn(&crate::popout::Window, Theme) -> El>,
}

/// Every pane, in [`PaneId::ALL`]'s order (a test checks).
pub static PANES: [Pane; 20] = [
    Pane { pane: PaneId::Tools, id: "tools", name: "Tools", icon: &icons::WRENCH, body: tools_body, popout: None },
    Pane { pane: PaneId::Logs, id: "logs", name: "Logs", icon: &icons::TERMINAL, body: logs_body, popout: Some(crate::popout::logs_body) },
    Pane {
        pane: PaneId::Network,
        id: "network",
        name: "Network",
        icon: &icons::GLOBE,
        body: network_body,
        popout: Some(crate::popout::network_body),
    },
    Pane {
        pane: PaneId::Storage,
        id: "storage",
        name: "Storage",
        icon: &icons::FOLDER,
        body: storage_body,
        popout: Some(crate::popout::storage_body),
    },
    Pane {
        pane: PaneId::Processes,
        id: "processes",
        name: "Processes",
        icon: &icons::CPU,
        body: processes_body,
        popout: Some(crate::popout::processes_body),
    },
    Pane {
        pane: PaneId::Preferences,
        id: "preferences",
        name: "Preferences",
        icon: &icons::PREFERENCES,
        body: preferences_body,
        popout: None,
    },
    Pane { pane: PaneId::Database, id: "database", name: "Database", icon: &icons::DATABASE, body: database_body, popout: None },
    Pane {
        pane: PaneId::Certificates,
        id: "certificates",
        name: "Certificates",
        icon: &icons::CERTIFICATE,
        body: certificates_body,
        popout: None,
    },
    Pane { pane: PaneId::Memory, id: "memory", name: "Memory", icon: &icons::MEMORY, body: memory_body, popout: None },
    Pane {
        pane: PaneId::Camera,
        id: "camera",
        name: "Camera",
        icon: &icons::CAMERA,
        body: camera_body,
        popout: Some(crate::camera_tool::popout_body),
    },
    Pane { pane: PaneId::Tooling, id: "tooling", name: "Tooling", icon: &icons::SLIDERS, body: tooling_body, popout: None },
    Pane { pane: PaneId::Recordings, id: "recordings", name: "Recordings", icon: &icons::RECORDINGS, body: recordings_body, popout: None },
    Pane { pane: PaneId::Performance, id: "performance", name: "Performance", icon: &icons::GAUGE, body: performance_body, popout: None },
    Pane {
        pane: PaneId::CameraSources,
        id: "camera-sources",
        name: "Camera sources",
        icon: &icons::LAYERS,
        body: camera_sources_body,
        popout: None,
    },
    Pane { pane: PaneId::Events, id: "events", name: "Events", icon: &icons::EVENTS, body: crate::events::events_body, popout: None },
    Pane {
        pane: PaneId::Storyboard,
        id: "storyboard",
        name: "Storyboard",
        icon: &icons::LAYERS,
        body: crate::storyboard::body,
        popout: None,
    },
    Pane { pane: PaneId::Health, id: "health", name: "Health", icon: &icons::WRENCH, body: crate::health::body, popout: None },
    Pane { pane: PaneId::Failures, id: "failures", name: "Failures", icon: &icons::ALERT, body: crate::failures_pane::body, popout: None },
    Pane {
        pane: PaneId::Navigation,
        id: "navigation",
        name: "Navigation",
        icon: &icons::SELECT,
        body: crate::nav_pane::body,
        popout: None,
    },
    Pane {
        pane: PaneId::Accessibility,
        id: "accessibility",
        name: "Accessibility",
        icon: &icons::SELECT,
        body: crate::a11y_pane::body,
        popout: None,
    },
];

// ----- settings ---------------------------------------------------------------------------------

/// A pop-out's sidebar, as the settings keep it by device: closed until its user opens it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Popout {
    pub open: bool,
    #[serde(deserialize_with = "lenient_pane_or_default")]
    pub pane: PaneId,
}

/// A stage split as #603's and #652's builds saved it (`split`, `popout_splits`): read once, to
/// choose the pane it showed ([`migrate`]), and never written again.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct LegacySplit {
    #[serde(deserialize_with = "lenient_names")]
    pub tabs: Vec<String>,
    #[serde(deserialize_with = "lenient_name")]
    pub active: Option<String>,
}

fn lenient_names<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_owned)).collect()).unwrap_or_default())
}

fn lenient_name<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(serde_json::Value::deserialize(d)?.as_str().map(str::to_owned))
}

impl LegacySplit {
    /// The stream it showed in front of the canvas (Logs or Network), if any: its `active` tab
    /// when that's open, else its first.
    pub fn shown(&self) -> Option<PaneId> {
        let stream = |n: &str| matches!(n, "logs" | "network").then(|| PaneId::named(n)).flatten();
        let open: Vec<PaneId> = self.tabs.iter().filter_map(|n| stream(n)).collect();
        self.active.as_deref().and_then(stream).filter(|p| open.contains(p)).or_else(|| open.first().copied())
    }
}

/// Brings a settings file from before the sidebar's panes (#662) to them, opening nothing: the
/// main window's pane is the stream its split showed, else the panel's section (`last_tab`),
/// else Tools; each pop-out's sidebar is open on
/// the stream its split showed. The canvas never hosts a data view again, so nothing is opened
/// there, and the old fields are not written back.
pub fn migrate(c: &mut crate::settings::Settings) {
    if c.pane.is_none() {
        let section = |t: &str| match t {
            "device" => Some(PaneId::Tools),
            t => PaneId::named(t).filter(|p| matches!(p, PaneId::Network | PaneId::Storage | PaneId::Processes)),
        };
        let from_split = c.legacy_split.shown();
        let from_tab = c.last_tab.as_deref().and_then(section);
        c.pane = Some(from_split.or(from_tab).unwrap_or_default());
    }
    for (udid, split) in std::mem::take(&mut c.legacy_popout_splits) {
        c.popout_panes.entry(udid).or_insert(Popout { open: split.shown().is_some(), pane: split.shown().unwrap_or(PaneId::Logs) });
    }
    c.legacy_split = LegacySplit::default();
}

// ----- the main window --------------------------------------------------------------------------

/// The main window's own sidebar state, which isn't saved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Live {
    /// The pane before the selected one: a second press of the toolbar's Logs button goes back
    /// to it.
    pub previous: Option<PaneId>,
    /// The tab bar's … menu is open.
    pub menu: bool,
}

/// The main window's selected pane.
/// A saved pane the inspector doesn't offer (Tooling is a page, #1349) is the default.
pub fn selected(s: &State) -> PaneId {
    let pane = s.prefs.current.pane.unwrap_or_default();
    if crate::placement::offered(s).contains(&pane) { pane } else { PaneId::default() }
}

/// The pane on screen in the main window: the selected one while the sidebar shows.
pub fn on_screen(s: &State) -> Option<PaneId> {
    crate::panes::shown(s, Side::Inspector).then(|| selected(s))
}

/// The pane whose data loads now: the one on screen. Nothing loads while the sidebar is closed
/// or the window is hidden or minimized (#718): a pane that goes is let go as when the sidebar
/// closes (Preferences releases its feed, Camera its previews), and comes back reloaded.
pub fn loading(s: &State) -> Option<PaneId> {
    on_screen(s).filter(|_| s.visible)
}

/// Selects `pane` for `cause` and shows the sidebar. Resource mode, in the device list, stays as
/// it is.
pub fn select(s: &mut State, pane: PaneId, cause: Cause) {
    // A pane this kind of device doesn't have (#1350): say so where it was asked for.
    if let Some(why) = crate::registry::Context::of_state(s).and_then(|c| c.pane_not_for(pane)) {
        s.status = Some(format!("{}: not for this device. {why}", pane.name()));
        return;
    }
    if !crate::placement::offered(s).contains(&pane) {
        // A pane with a page of its own (Tooling, #1349): open the page, not a tab that isn't there.
        s.layouts.page = Some(pane);
        return;
    }
    let before = selected(s);
    if before != pane {
        s.sidebar.previous = Some(before);
        s.prefs.current.pane = Some(pane);
    }
    s.sidebar.menu = false;
    crate::panes::show(s, Side::Inspector, cause);
}

/// Shows `pane`, or, when it is already on screen, goes back to the pane before it.
pub fn toggle(s: &mut State, pane: PaneId, cause: Cause) {
    if on_screen(s) == Some(pane) {
        let back = s.sidebar.previous.filter(|p| *p != pane).unwrap_or(if pane == PaneId::Tools { PaneId::Logs } else { PaneId::Tools });
        select(s, back, cause);
    } else {
        select(s, pane, cause);
    }
}

/// The pane ⌘⌥`key` picks (Alt and the key on Windows): a digit by its place. (L and N, Logs and Network, are the View menu's,
/// [`crate::panes::ViewItem`].)
pub fn for_key(k: &KeyEvent) -> Option<PaneId> {
    PaneId::ALL.into_iter().find(|p| p.digit().is_some_and(|d| crate::shortcut_label::matches(&crate::shortcut_label::sidebar_pane(d), k)))
}

/// ⌘⌥1…⌘⌥9 select a pane and show the sidebar.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(pane) = for_key(k) else { return false };
    select(s, pane, Cause::Key);
    tx.request_poll();
    true
}

/// A window with a sidebar: the main window and each pop-out.
pub trait Host: 'static {
    fn pick(&mut self, pane: PaneId);
    fn tab_menu(&mut self) -> &mut bool;
}

impl Host for State {
    fn pick(&mut self, pane: PaneId) {
        select(self, pane, Cause::Button);
    }

    fn tab_menu(&mut self) -> &mut bool {
        &mut self.sidebar.menu
    }
}

// ----- the tab bar ------------------------------------------------------------------------------

/// A tab's height and its icon-only width; the gap between tabs; a name's width per character
/// (an estimate of the label font that errs wide, so a name fits the width it is given).
pub const TAB_H: f32 = 28.0;
/// 25 so the thirteen panes' tabs (the Performance pane, #670) still fit the default width.
pub const ICON_TAB_W: f32 = 25.0;
pub const TAB_GAP: f32 = 2.0;
const CHAR_W: f32 = 8.5;
/// The … button's width.
pub const MORE_W: f32 = 30.0;

/// The width of `pane`'s tab, with its name or without.
pub fn tab_width(pane: PaneId, named: bool) -> f32 {
    if named { ICON_TAB_W + 4.0 + CHAR_W * pane.name().chars().count() as f32 } else { ICON_TAB_W }
}

/// One tab on the bar, where the layout puts it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub pane: PaneId,
    pub named: bool,
    pub x: f32,
    pub w: f32,
}

/// How the tab bar lays out in `width` points: the tabs on it (left to right) and the panes in
/// its … menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub tabs: Vec<Placed>,
    pub more: Vec<PaneId>,
}

impl Plan {
    /// Where the selected tab is: the indicator's place.
    pub fn indicator(&self, selected: PaneId) -> Option<(f32, f32)> {
        self.tabs.iter().find(|p| p.pane == selected).map(|p| (p.x, p.w))
    }
}

fn place(panes: &[(PaneId, bool)]) -> Vec<Placed> {
    let mut x = 0.0;
    panes
        .iter()
        .map(|&(pane, named)| {
            let w = tab_width(pane, named);
            let p = Placed { pane, named, x, w };
            x += w + TAB_GAP;
            p
        })
        .collect()
}

fn span(panes: &[(PaneId, bool)]) -> f32 {
    panes.iter().map(|&(p, n)| tab_width(p, n)).sum::<f32>() + TAB_GAP * panes.len().saturating_sub(1) as f32
}

/// The tab bar for `offered` panes in `width` points (`None`: not laid out yet, the default
/// width) with `selected` chosen. Every tab named, if they fit; else only the selected one; else
/// as many as fit beside the … button, the selected one always among them, the rest in the menu.
pub fn plan(offered: &[PaneId], selected: PaneId, width: Option<f32>) -> Plan {
    let width = width.unwrap_or(Side::Inspector.range().default - 2.0 * PAD);
    let all: Vec<(PaneId, bool)> = offered.iter().map(|&p| (p, true)).collect();
    if span(&all) <= width {
        return Plan { tabs: place(&all), more: Vec::new() };
    }
    let compact: Vec<(PaneId, bool)> = offered.iter().map(|&p| (p, p == selected)).collect();
    if span(&compact) <= width {
        return Plan { tabs: place(&compact), more: Vec::new() };
    }
    // As many as fit beside the … button, in order; the selected one takes the last place when
    // it wouldn't be among them.
    let room = width - MORE_W - TAB_GAP;
    let mut shown: Vec<(PaneId, bool)> = Vec::new();
    for &(p, named) in &compact {
        let mut next = shown.clone();
        next.push((p, named));
        let with_selected =
            if next.iter().any(|(q, _)| *q == selected) { next.clone() } else { [next.clone(), vec![(selected, true)]].concat() };
        if span(&with_selected) > room {
            break;
        }
        shown = next;
    }
    if !shown.iter().any(|(q, _)| *q == selected) {
        shown.push((selected, true));
    }
    shown.sort_by_key(|(p, _)| offered.iter().position(|q| q == p));
    let more = offered.iter().copied().filter(|p| !shown.iter().any(|(q, _)| q == p)).collect();
    Plan { tabs: place(&shown), more }
}

/// The sidebar's padding.
pub const PAD: f32 = 12.0;

/// The tab bar (`sidebar-tabs`): the tabs [`plan`] lays out for `width`, the indicator under the
/// selected one, and the … button with its menu's panes. The indicator is one element, so a new
/// selection slides it (on [`tok::motion::GLIDE`]) from the old tab to the new one rather than
/// moving the highlight at once; under Reduce Motion it lands at once.
pub fn tab_bar<S: Host>(offered: &[PaneId], selected: PaneId, width: Option<f32>, menu_open: bool, t: Theme) -> El {
    let plan = plan(offered, selected, width);
    // A focus group: VoiceOver hears the selected tab as selected, and the arrow keys move
    // between tabs.
    let mut bar = row()
        .key("sidebar-tabs")
        .role("tablist")
        .label("Panes")
        .focus_group()
        .w_full()
        .min_w(0.0)
        .h(TAB_H)
        .min_h(TAB_H)
        .gap(TAB_GAP)
        .center_y();
    if let Some((x, w)) = plan.indicator(selected) {
        bar = bar.child(
            el().key("sidebar-tab-indicator")
                .w(w)
                .h(TAB_H)
                .radius(radius::SM)
                .fill(tok::accent(0, true))
                .pin(Some(x), Some(0.0), None, None)
                .frame_motion(tok::motion::GLIDE),
        );
    }
    let shown = plan.tabs.len();
    for (i, p) in plan.tabs.iter().enumerate() {
        let pane = p.pane;
        let on = pane == selected;
        let mut tab = row()
            .key(format!("sidebar-tab-{}", pane.id()))
            .role("tab")
            .label(pane.name())
            // Its place among the tabs shown (#2026): UI Automation reads "3 of 8".
            .position_in_set(i + 1, shown)
            .help(pane.help())
            // Focusable, so the group's arrows reach the tabs (#718); the group stays one Tab
            // stop, on the selected tab.
            .focusable(true)
            .focus_selected(on)
            .w(p.w)
            .min_w(p.w)
            .h(TAB_H)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(radius::SM)
            .on_press(move |s: &mut S| s.pick(pane))
            .child(icon(pane.icon(), 14.0).color(t.text));
        if !on {
            tab = tab.hover(t.hover);
        }
        if p.named {
            tab = tab.child(text(pane.name()).font(type_::LABEL).color(t.text).truncate().min_w(0.0));
        }
        bar = bar.child(tab);
    }
    if !plan.more.is_empty() {
        let names: Vec<&str> = plan.more.iter().map(|p| p.name()).collect();
        bar = bar.child(el().grow(1.0)).child(
            crate::view::toggle_button(
                "sidebar-tabs-more",
                &crate::view::MORE,
                &format!("More panes: {}", names.join(", ")),
                menu_open,
                None,
                t,
            )
            .w(MORE_W)
            .on_press(|s: &mut S| {
                let m = s.tab_menu();
                *m = !*m;
            }),
        );
    }
    bar
}

/// The … menu, while it is open: the panes that didn't fit on the tab bar, under its button.
pub fn tab_menu<S: Host>(offered: &[PaneId], selected: PaneId, width: Option<f32>, open: bool, t: Theme) -> Option<El> {
    let more = plan(offered, selected, width).more;
    if !open || more.is_empty() {
        return None;
    }
    let mut menu = col()
        .key("sidebar-tabs-menu")
        .role("menu")
        .label("More panes")
        .anchored("sidebar-tabs-more", rune::Side::Bottom, rune::Align::End, 4.0)
        .modal(true, |s: &mut S| *s.tab_menu() = false)
        .min_w(180.0)
        .padding(4.0)
        .gap(2.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, rune::Color::BLACK.alpha(0.45));
    for pane in more {
        menu = menu.child(
            row()
                .key(format!("sidebar-more-{}", pane.id()))
                .role("menuitem")
                .label(pane.name())
                .help(pane.help())
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(radius::SM)
                .hover(t.hover)
                .on_press(move |s: &mut S| {
                    *s.tab_menu() = false;
                    s.pick(pane);
                })
                .child(icon(pane.icon(), 15.0).color(t.text))
                .child(text(pane.name()).font(type_::LABEL).color(t.text).grow(1.0))
                .child(text(pane.shortcuts()).font(type_::MONO_CAPTION).color(t.text_secondary)),
        );
    }
    Some(menu)
}

/// A pane body's frame: it fills the sidebar under the tab bar and scrolls, unless it scrolls
/// its own content (`scrolls_itself`: the Network table, both ways under its search, and the
/// Logs pane's rows under its find box).
pub fn body_area(body: El, scrolls_itself: bool) -> El {
    let area = col().key("sidebar-body").w_full().child(body).shrink().grow(1.0).min_h(0.0);
    if scrolls_itself { area } else { area.scroll(ScrollSpec { stick_bottom: false }) }
}

/// The main window's sidebar (`pane-host`): the tab bar (laid out for `bar_w`, its width as last
/// laid out) over the selected pane's body. It is there whether or not a device is on the stage
/// (#560): each pane says what it shows once one is.
pub fn panel(s: &State, t: Theme, bar_w: Option<f32>) -> El {
    let pane = selected(s);
    col()
        .key("pane-host")
        .h_full()
        .padding(PAD)
        .pt(4.0)
        .gap(10.0)
        .fill(crate::panes::pane_fill(t))
        .child(tab_bar::<State>(&crate::placement::offered(s), pane, bar_w, s.sidebar.menu, t))
        .child(body_area((pane.pane().body)(s, t), pane.scrolls_itself()))
}

// ----- pane bodies ------------------------------------------------------------------------------

/// A pane's header: its name, and what it adds at the end (a reload, a busy mark).
pub fn header(pane: PaneId, trailing: Vec<El>, t: Theme) -> El {
    row()
        .key(format!("pane-header-{}", pane.id()))
        .w_full()
        .h(24.0)
        .gap(6.0)
        .center_y()
        .child(text(pane.name().to_uppercase()).font(type_::SECTION).color(t.text_secondary).grow(1.0))
        .children(trailing)
}

/// What a pane says with no running device on the stage to show it for.
pub fn no_device(pane: PaneId, why: &str, t: Theme) -> El {
    col()
        .key("pane-no-device")
        .w_full()
        .gap(6.0)
        .child(header(pane, Vec::new(), t))
        .child(text(why.to_owned()).key("pane-no-device-note").font(type_::BODY).color(t.text_secondary).wrap())
}

/// Why the main window's `pane` has nothing to show, or `None` with a running device on the stage.
pub(crate) fn why_empty(s: &State, pane: PaneId) -> Option<String> {
    let what = pane.name().to_lowercase();
    let popped = s.selected.as_deref().is_some_and(|u| s.popouts.is_open(u));
    match s.selected_info() {
        None => Some(format!("Select a running device to see its {what} here")),
        Some(d) if popped => Some(format!("{} is in its own window, which has a sidebar of its own", d.name)),
        Some(d) if !s.showing_screen() => Some(format!("Boot {} to see its {what} here", d.name)),
        Some(_) => None,
    }
}

fn android(s: &State) -> bool {
    s.selected_info().is_some_and(|d| d.platform == Platform::Android)
}

/// A pane's empty state for what simee can't supply yet on this platform: what's coming, why,
/// and the issue for it (`issue`, in the tooltip and on screen).
pub fn empty_state(pane: PaneId, what: &str, why: &str, issue: u32, t: Theme) -> El {
    let link = format!("https://github.com/auto-mobile-oss/simee/issues/{issue}");
    col().key(format!("pane-empty-{}", pane.id())).w_full().gap(8.0).child(header(pane, Vec::new(), t)).child(
        col()
            .key("pane-empty")
            .role("note")
            .label(format!("{what} {why}"))
            .help(format!("Tracked in #{issue}: {link}"))
            .w_full()
            .padding(10.0)
            .gap(6.0)
            .radius(radius::MD)
            .fill(t.control_off)
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(icon(pane.icon(), 18.0).color(t.text_secondary))
                    .child(text(what.to_owned()).key("pane-empty-title").font(type_::BODY).color(t.text).wrap().grow(1.0).min_w(0.0)),
            )
            .child(text(why.to_owned()).key("pane-empty-why").font(type_::LABEL).color(t.text_secondary).wrap())
            .child(text(format!("Coming in #{issue}")).key("pane-empty-issue").font(type_::MONO_CAPTION).color(tok::accent(0, true))),
    )
}

/// The reload and busy mark a pane's header carries.
fn reload<S: crate::debug::Queue>(d: &crate::debug::Debug, t: Theme) -> Vec<El> {
    crate::debug::view_trailing::<S>(d, t)
}

fn tools_body(s: &State, t: Theme) -> El {
    if let Some(why) = why_empty(s, PaneId::Tools) {
        return no_device(PaneId::Tools, &why, t);
    }
    let head = header(PaneId::Tools, reload::<State>(&s.debug, t), t);
    if android(s) { crate::view::android_tools(s, head, t) } else { crate::debug::ios_tools(s, head, t) }
}

fn logs_body(s: &State, t: Theme) -> El {
    // A playing recording's lines, the cursor's highlighted (#1056): before the
    // device checks, since the recorded device is usually shut down by playback time.
    if let Some(body) = crate::events::playing_body(s, crate::events::Which::Logs, t) {
        return body;
    }
    if let Some(why) = why_empty(s, PaneId::Logs) {
        return no_device(PaneId::Logs, &why, t);
    }
    if android(s) {
        return col().w_full().h_full().gap(6.0).child(header(PaneId::Logs, Vec::new(), t)).child(crate::logs::pane::<State>(
            &s.debug,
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
        .child(header(PaneId::Logs, reload::<State>(&s.debug, t), t))
        .child(crate::debug::logs_view::<State>(&s.debug, t))
}

fn network_body(s: &State, t: Theme) -> El {
    // A playing recording's flows, the cursor's highlighted (#1056): before the
    // device checks, since the recorded device is usually shut down by playback time.
    if let Some(body) = crate::events::playing_body(s, crate::events::Which::Network, t) {
        return body;
    }
    if let Some(why) = why_empty(s, PaneId::Network) {
        return no_device(PaneId::Network, &why, t);
    }
    crate::debug::network_pane::<State>(&s.debug, pane_width(s), t)
}

/// The width a pane body has in the main window: the sidebar's, inside its padding.
pub fn pane_width(s: &State) -> f32 {
    crate::panes::shown_width(s, crate::panes::Side::Inspector) - 2.0 * PAD
}

fn storage_body(s: &State, t: Theme) -> El {
    if let Some(why) = why_empty(s, PaneId::Storage) {
        return no_device(PaneId::Storage, &why, t);
    }
    col()
        .w_full()
        .gap(6.0)
        .child(header(PaneId::Storage, reload::<State>(&s.debug, t), t))
        .child(crate::debug::storage_view::<State>(&s.debug, t))
}

fn processes_body(s: &State, t: Theme) -> El {
    if let Some(why) = why_empty(s, PaneId::Processes) {
        return no_device(PaneId::Processes, &why, t);
    }
    col()
        .w_full()
        .gap(6.0)
        .child(header(PaneId::Processes, reload::<State>(&s.debug, t), t))
        .child(crate::debug::processes_view::<State>(&s.debug, t))
}

fn preferences_body(s: &State, t: Theme) -> El {
    if let Some(why) = why_empty(s, PaneId::Preferences) {
        return no_device(PaneId::Preferences, &why, t);
    }
    col()
        .w_full()
        .gap(6.0)
        .child(header(PaneId::Preferences, reload::<State>(&s.debug, t), t))
        .child(crate::prefs_pane::preferences(&s.debug, t))
}

fn database_body(s: &State, t: Theme) -> El {
    if let Some(why) = why_empty(s, PaneId::Database) {
        return no_device(PaneId::Database, &why, t);
    }
    col().w_full().gap(6.0).child(header(PaneId::Database, reload::<State>(&s.debug, t), t)).child(crate::database::database(&s.debug, t))
}

fn certificates_body(s: &State, t: Theme) -> El {
    if let Some(why) = why_empty(s, PaneId::Certificates) {
        return no_device(PaneId::Certificates, &why, t);
    }
    col()
        .w_full()
        .gap(6.0)
        .child(header(PaneId::Certificates, reload::<State>(&s.debug, t), t))
        .child(crate::data::certificates(&s.debug, t))
}

fn memory_body(s: &State, t: Theme) -> El {
    if android(s) {
        return crate::data::memory_android(t);
    }
    if let Some(why) = why_empty(s, PaneId::Memory) {
        return no_device(PaneId::Memory, &why, t);
    }
    col().w_full().gap(6.0).child(header(PaneId::Memory, reload::<State>(&s.debug, t), t)).child(crate::data::memory(&s.debug, t))
}

fn tooling_body(s: &State, t: Theme) -> El {
    crate::tooling_pane::body(s, t)
}

fn recordings_body(s: &State, t: Theme) -> El {
    crate::recordings::body(s, t)
}

fn performance_body(s: &State, t: Theme) -> El {
    crate::perf_pane::body(s, t)
}

fn camera_sources_body(s: &State, t: Theme) -> El {
    crate::camera_tool::sources_page(s, t)
}

fn camera_body(s: &State, t: Theme) -> El {
    crate::camera_tool::main_body(s, why_empty(s, PaneId::Camera), t)
}

// ----- scenes -----------------------------------------------------------------------------------

/// The headless pane scenes (`pane-<id>`, `-light`, `-android`, `-android-light`): `pane` selected
/// on the demo's iPhone or Pixel, with the demo data the pane shows.
pub fn scene(s: &mut State, pane: PaneId, on_android: bool, dark: bool) {
    if on_android {
        crate::bodies::android_scene(s);
        s.debug.android = true;
    } else {
        crate::demo(s);
    }
    s.dark = dark;
    s.prefs.current.pane = Some(pane);
    s.debug.pane = Some(pane);
    crate::data::demo(&mut s.debug, pane, on_android);
    if pane == PaneId::Tooling {
        crate::tooling_pane::demo(&mut s.tooling);
    }
    if crate::placement::is_page(s, pane) {
        // Not an inspector pane (#1349): its page is open in the stage's place, and the inspector
        // shows the device's Tools.
        s.layouts.page = Some(pane);
        s.prefs.current.pane = Some(PaneId::Tools);
        s.debug.pane = Some(PaneId::Tools);
    }
    if pane == PaneId::Recordings {
        crate::recordings::demo(&mut s.debug.recordings);
    }
    if pane == PaneId::Performance {
        crate::perf_pane::demo(s);
    }
    if pane == PaneId::Storyboard {
        crate::storyboard::demo(s);
    }
    if pane == PaneId::Health {
        crate::health::demo(&mut s.health);
    }
    if pane == PaneId::Failures {
        crate::failures_pane::demo(&mut s.debug.failures);
    }
    if pane == PaneId::Navigation {
        crate::nav_pane::demo(&mut s.debug.nav);
    }
    if pane == PaneId::Accessibility {
        crate::a11y_pane::demo(s);
    }
}

macro_rules! pane_scenes {
    ($($pane:ident $id:literal),* $(,)?) => {
        [$(
            (concat!("pane-", $id), (|s| scene(s, PaneId::$pane, false, true)) as fn(&mut State)),
            (concat!("pane-", $id, "-light"), |s| scene(s, PaneId::$pane, false, false)),
            (concat!("pane-", $id, "-android"), |s| scene(s, PaneId::$pane, true, true)),
            (concat!("pane-", $id, "-android-light"), |s| scene(s, PaneId::$pane, true, false)),
        )*]
    };
}

/// Each pane's headless scenes: iOS and Android, dark and light (`pane-network-android-light`).
pub static SCENES: [crate::Scene; 76] = pane_scenes![
    Tools "tools",
    Logs "logs",
    Network "network",
    Storage "storage",
    Processes "processes",
    Preferences "preferences",
    Database "database",
    Certificates "certificates",
    Memory "memory",
    Camera "camera",
    Tooling "tooling",
    Recordings "recordings",
    Performance "performance",
    CameraSources "camera-sources",
    Events "events",
    Storyboard "storyboard",
    Failures "failures",
    Navigation "navigation",
    Accessibility "accessibility",
];

/// `sidebar-narrow`: the sidebar at its narrowest, its tabs overflowing into the … menu.
pub fn narrow_scene(s: &mut State) {
    scene(s, PaneId::Network, false, true);
    s.prefs.current.inspector.width = Side::Inspector.range().min;
}

/// `sidebar-narrow-menu`: the same with the … menu open.
pub fn narrow_menu_scene(s: &mut State) {
    narrow_scene(s);
    s.sidebar.menu = true;
}

/// `sidebar-wide`: wide enough for every tab's name.
pub fn wide_scene(s: &mut State) {
    scene(s, PaneId::Processes, false, true);
    s.prefs.current.inspector.width = Side::Inspector.range().max;
}

/// The sidebar narrow (with its menu) and wide.
pub static WIDTH_SCENES: &[crate::Scene] =
    &[("sidebar-narrow", narrow_scene), ("sidebar-narrow-menu", narrow_menu_scene), ("sidebar-wide", wide_scene)];

#[cfg(test)]
mod tests;
