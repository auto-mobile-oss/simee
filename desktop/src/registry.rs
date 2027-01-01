//! The panel's registries (#279): its panes, the sections of the Tools pane, and the tools in
//! them, as data, so adding one is a registration and not a change to the panel's code.
//!
//! - **Panes**: what the right sidebar can show are [`PaneId::ALL`] ([`crate::sidebar::PANES`] has
//!   each one's name, icon and body, #662); the command palette lists them ([`crate::palette`])
//!   with what each is for ([`about`]). A pane whose data a platform can't supply yet still shows,
//!   with an empty state that says why.
//! - **Sections** ([`SectionSpec`], [`SECTIONS`]): the collapsible, reorderable, hideable groups
//!   of the Tools pane. iOS's controls and Android's tools are in them alike.
//! - **Tools** ([`crate::tools::Tool`]): what the sections list, from providers that take the
//!   device's [`Context`]: the hand-built controls and the API's method table.
//! - **View slots** ([`ViewSlot`], [`VIEWS`], #1765): the window's places a pane or overlay draws
//!   into (the left pane's bottom group, over and under the stage, over the window), so placing
//!   one is a row here and not an edit to [`crate::view`]'s `view()` or `stage()`.
//!
//! What the user changed (section order, collapsed and hidden sections, the pinned tools) is
//! [`Prefs`], in the settings file, shared by both platforms. A section the platform doesn't have
//! keeps its place in the order for the platform that does.
//!
//! Adding a section (a camera section, #324): a [`SectionSpec`] in [`SECTIONS`] and its tools from
//! a provider in [`PROVIDERS`] (each [`crate::tools::Tool`] names the section). Adding a pane: a
//! pane is a row in [`crate::sidebar::PANES`]. A test names a tool whose section isn't registered.

use rune::{Drag, Icon, Phase};
use serde::{Deserialize, Serialize};
use sim_core::device::DeviceInfo;
use sim_core::inspector::{self, Kind};
use sim_core::platform::Platform;
use sim_recording::timeline::Track;
use sim_recording::timeline::lanes;

use crate::State;
use crate::debug::Debug as Data;
use crate::icons;
use crate::sidebar::PaneId;
use crate::tools::{Facts, Tool};

/// A Tools pane section's stable id.
pub type SectionId = &'static str;

/// What the panel knows of the device on screen, which decides what it offers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context {
    pub platform: Option<Platform>,
    pub facts: Facts,
    /// The iOS device's network shaping is injected at boot (it reboots to change).
    pub boot_injected: bool,
}

impl Context {
    pub fn of(d: &DeviceInfo, data: &Data) -> Context {
        Context { platform: Some(d.platform), facts: Facts::of(d), boot_injected: data.net_state["boot_injected"] == true }
    }

    /// For the device the panel shows; `None` while none is selected.
    pub fn of_state(s: &State) -> Option<Context> {
        s.selected_info().map(|d| Context::of(d, &s.debug))
    }

    pub fn is(&self, platform: Platform) -> bool {
        self.platform == Some(platform)
    }

    /// The device's kind, which decides what the inspector offers it (#1350).
    pub fn kind(&self) -> Option<Kind> {
        self.platform.map(|p| Kind::new(p, self.facts.form_factor))
    }

    /// Why a tool, section or pane isn't for this device; `None` when it is, or with no device.
    pub fn tool_not_for(&self, tool: &Tool) -> Option<&'static str> {
        self.kind().and_then(|k| inspector::method(k, &tool.id))
    }

    pub fn section_not_for(&self, id: SectionId) -> Option<&'static str> {
        self.kind().and_then(|k| inspector::section(k, id))
    }

    pub fn pane_not_for(&self, pane: PaneId) -> Option<&'static str> {
        self.kind().and_then(|k| inspector::pane(k, pane.id()))
    }
}

// ----- panes ------------------------------------------------------------------------------------

/// What a pane is for: the palette's line under its name.
pub fn about(pane: PaneId) -> &'static str {
    match pane {
        PaneId::Tools => "The device's tools: sections you can collapse, reorder, hide and pin from",
        PaneId::Logs => "The device's log",
        PaneId::Network => "Shaping, then one row per request or connection simee can see",
        PaneId::Storage => "App containers",
        PaneId::Processes => "Processes, with CPU and memory",
        PaneId::Preferences => "Shared preferences, DataStore and user defaults, live: edit, add and delete keys",
        PaneId::Database => "Apps' SQLite databases, live: tables, paged rows, read-only queries, and writes that ask first",
        PaneId::Certificates => "Trusted CAs and simee's inspection CA",
        PaneId::Memory => "The memory tools",
        PaneId::Camera => "Each camera's linked source, with previews: link a webcam, a virtual camera or a pattern",
        PaneId::Tooling => {
            "The host's tooling by platform. Android SDK: what it takes, updates to stage and apply, and a cleanup plan. \
             Xcode: simulator runtimes, SDK mismatches and a simulator cleanup plan"
        }
        PaneId::Recordings => "Every recording on this host: open, keep, rename and delete",
        PaneId::Storyboard => "A timeline script's steps as lanes on a timeline, with play and scrub, previewed on the 3D view",
        PaneId::Events => "The playing recording's input, device, app and marker events, following its playhead",
        PaneId::Performance => "The device's recorded frame rate, jank and CPU, with its budget's breaches marked and a pass/fail line",
        PaneId::CameraSources => "The host's cameras and patterns with live previews, the camera permission, and which devices use each",
        PaneId::Failures => {
            "Crashes, ANRs and native crashes from watched devices, grouped by cause, with each group's timeline and report"
        }
        PaneId::Navigation => {
            "The app's screen graph from its navigation events: screens, transitions, the current screen, with zoom and pan"
        }
        PaneId::Health => "What `doctor` found on this host, by area, with a fix button for each finding that has one",
        PaneId::Accessibility => "The device's accessibility tree: search it, see an element's properties, and Pick one on the screen",
    }
}

const BOTH: &[Platform] = &[Platform::Ios, Platform::Android];

// ----- sections and tools -----------------------------------------------------------------------

/// A collapsible group of tools in a pane.
#[derive(Clone, Copy)]
pub struct SectionSpec {
    pub id: SectionId,
    pub label: &'static str,
    pub icon: &'static Icon,
    /// The pane that lists it: only the Tools pane has movable sections today.
    pub pane: PaneId,
    pub platforms: &'static [Platform],
}

const IOS: &[Platform] = &[Platform::Ios];
const ANDROID: &[Platform] = &[Platform::Android];

/// The Tools pane's sections, in each platform's default order (a section both have, like Audio,
/// is registered once for each so it can sit where each has it), and the Network pane's shaping presets' (listed there by the pane
/// itself, so not movable).
pub static SECTIONS: &[SectionSpec] = &[
    // iOS's controls.
    SectionSpec { id: "overlays", label: "Render overlays", icon: &icons::LAYERS, pane: PaneId::Tools, platforms: IOS },
    SectionSpec { id: "accessibility", label: "Accessibility", icon: &icons::CONTRAST, pane: PaneId::Tools, platforms: IOS },
    SectionSpec { id: "hardware", label: "Hardware", icon: &icons::KEYBOARD, pane: PaneId::Tools, platforms: IOS },
    SectionSpec { id: "audio", label: "Audio", icon: &icons::SPEAKER_OFF, pane: PaneId::Tools, platforms: IOS },
    SectionSpec { id: "biometrics", label: "Biometrics", icon: &icons::FINGERPRINT, pane: PaneId::Tools, platforms: IOS },
    SectionSpec { id: "status-bar", label: "Status bar", icon: &icons::SIGNAL, pane: PaneId::Tools, platforms: IOS },
    SectionSpec { id: "location", label: "Location", icon: &icons::PIN, pane: PaneId::Tools, platforms: IOS },
    SectionSpec { id: crate::overlays::SECTION, label: "Dev overlays", icon: &crate::overlays::GRID, pane: PaneId::Tools, platforms: IOS },
    // The method table's tools, grouped by name ([`crate::tools::Group`]): the same sections on
    // both platforms, after iOS's controls. iOS's Audio is its controls' section above.
    SectionSpec { id: "state", label: "State", icon: &icons::ISLAND, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "network", label: "Network", icon: &icons::GLOBE, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "files", label: "Files", icon: &icons::FOLDER, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "apps", label: "Apps and processes", icon: &icons::CPU, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "audio", label: "Audio", icon: &icons::SPEAKER_OFF, pane: PaneId::Tools, platforms: ANDROID },
    SectionSpec { id: "notifications", label: "Notifications", icon: &icons::BELL, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "camera", label: "Camera", icon: &icons::CAMERA, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "pairing", label: "Pairing", icon: &icons::KEY, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "car", label: "Car", icon: &icons::CAR, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "capture", label: "Screen, streaming and logs", icon: &icons::TERMINAL, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec { id: "input", label: "Input", icon: &icons::SELECT, pane: PaneId::Tools, platforms: BOTH },
    SectionSpec {
        id: crate::overlays::SECTION,
        label: "Dev overlays",
        icon: &crate::overlays::GRID,
        pane: PaneId::Tools,
        platforms: ANDROID,
    },
    SectionSpec { id: "more", label: "More", icon: &icons::PLUS, pane: PaneId::Tools, platforms: BOTH },
    // The Network pane's shaping presets.
    SectionSpec { id: "shaping", label: "Shaping", icon: &icons::GAUGE, pane: PaneId::Network, platforms: BOTH },
];

/// Where tools come from: each gives the tools it has for a device. A tool listed twice (same id)
/// keeps its first.
pub static PROVIDERS: &[fn(&Context) -> Vec<Tool>] =
    &[crate::tools::curated, crate::tools::from_methods, crate::overlays::tools, crate::record::tools, crate::share::tools];

/// A section as the pane lists it, in the user's order.
#[derive(Clone)]
pub struct Slot {
    pub spec: SectionSpec,
    /// Its tools worth listing: never empty.
    pub tools: Vec<Tool>,
    pub collapsed: bool,
    pub hidden: bool,
}

/// The registries. [`Registry::standard`] is the app's; tests build their own from fakes.
pub struct Registry {
    pub panes: Vec<PaneId>,
    pub sections: Vec<SectionSpec>,
    pub providers: Vec<fn(&Context) -> Vec<Tool>>,
}

impl Registry {
    pub fn standard() -> Registry {
        Registry { panes: PaneId::ALL.to_vec(), sections: SECTIONS.to_vec(), providers: PROVIDERS.to_vec() }
    }

    /// Every tool this device has, from every provider, each id once. A tool that isn't for this
    /// kind of device (a fold control on a phone, CarPlay on an iPad) isn't offered at all
    /// ([`sim_core::inspector`]).
    pub fn tools(&self, ctx: &Context) -> Vec<Tool> {
        let mut out: Vec<Tool> = Vec::new();
        for provider in &self.providers {
            for tool in provider(ctx) {
                if ctx.tool_not_for(&tool).is_none() && !out.iter().any(|t| t.id == tool.id) {
                    out.push(tool);
                }
            }
        }
        out
    }

    /// The sections of `pane` for this device, in `prefs`' order, hidden ones included (and
    /// marked); a section with no tool to list is left out.
    pub fn layout(&self, ctx: &Context, prefs: &Prefs, pane: PaneId) -> Vec<Slot> {
        let Some(platform) = ctx.platform else { return Vec::new() };
        let specs: Vec<&SectionSpec> = self
            .sections
            .iter()
            .filter(|s| s.pane == pane && s.platforms.contains(&platform) && ctx.section_not_for(s.id).is_none())
            .collect();
        let tools = self.tools(ctx);
        let ids: Vec<SectionId> = specs.iter().map(|s| s.id).collect();
        prefs
            .ordered(&ids)
            .into_iter()
            .filter_map(|id| {
                let spec = **specs.iter().find(|s| s.id == id)?;
                let listed: Vec<Tool> = tools.iter().filter(|t| t.section == id && t.pane == pane && t.listed).cloned().collect();
                (!listed.is_empty()).then(|| Slot { spec, tools: listed, collapsed: prefs.is_collapsed(id), hidden: prefs.is_hidden(id) })
            })
            .collect()
    }

    /// The tools pinned in `prefs` that this device has, in the order they were pinned.
    pub fn favorites(&self, ctx: &Context, prefs: &Prefs) -> Vec<Tool> {
        let tools = self.tools(ctx);
        prefs.favorites.iter().filter_map(|id| tools.iter().find(|t| &t.id == id && t.runnable()).cloned()).collect()
    }
}

// ----- view slots -------------------------------------------------------------------------------

/// Where in the window a [`VIEWS`] entry's elements go (#1765). `view()` and `stage()`
/// ([`crate::view`]) place each slot's entries in table order, so a pane or overlay that sits in
/// one of these places is a row here, not an edit to the window's layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewSlot {
    /// The left pane's bottom group, under the device list (#602).
    SidebarBottom,
    /// Over the stage's device box, in screen space: HUDs, the record bar, pickers, readouts.
    StageOverlay,
    /// Lines under the stage's device box: why a pane is gone, the scripted note, the status.
    StageNote,
    /// Menus over the window, after the toolbar's … menu and before the sidebar tab bar's.
    WindowMenu,
    /// Over the whole window, last to first beneath: menus, sheets, the palette, Settings.
    WindowOverlay,
}

/// What a [`VIEWS`] entry is drawn with besides the [`State`].
#[derive(Clone, Copy, Debug)]
pub struct ViewCx {
    pub t: rune::tok::Theme,
    /// The stage shows the live device, not an opened recording (#1054).
    pub live: bool,
    /// The stage's width as the last layout gave it.
    pub stage_w: Option<f32>,
}

/// One entry of [`VIEWS`]: the elements it draws now, none when it has nothing to show.
pub type ViewFn = fn(&State, &ViewCx) -> Vec<rune::El>;

/// The window's slotted panes and overlays, each slot's entries in drawing order (later is on top).
#[rustfmt::skip]
pub static VIEWS: &[(ViewSlot, ViewFn)] = &[
    (ViewSlot::SidebarBottom, |s, c| vec![crate::view::resources_entry(s, c.t)]),
    (ViewSlot::SidebarBottom, |s, c| crate::view::page_entries(s, c.t)),
    (ViewSlot::SidebarBottom, |s, c| vec![crate::view::settings_entry(s, c.t)]),
    (ViewSlot::SidebarBottom, |s, c| vec![crate::view::api_status(s, c.t)]),
    (ViewSlot::StageOverlay, |s, c| crate::split_view::stage_highlight(s, c.t).into_iter().collect()),
    // The framerate HUD (#667), over the stage's corner in screen space (in 3D too): inert.
    (ViewSlot::StageOverlay, |s, c| (!s.media && c.live).then(|| crate::hud::main_overlay(s)).flatten().into_iter().collect()),
    // The record button and the ring dot (#1053), over the bottom center.
    (ViewSlot::StageOverlay, |s, c| c.live.then(|| crate::record::main_overlay(s, c.stage_w)).flatten().into_iter().collect()),
    // The Share control's plate (#266), above the record bar while a stream is out.
    (ViewSlot::StageOverlay, |s, c| c.live.then(|| crate::share::main_overlay(s, c.stage_w)).flatten().into_iter().collect()),
    // A foldable's hinge controls in 3D (#154), over the bottom-left corner.
    (ViewSlot::StageOverlay, |s, c| (!s.media && c.live).then(|| crate::scene::hinge_controls(s)).flatten().into_iter().collect()),
    // The environment's frame-time HUD (#1378), over the bottom-left corner.
    (ViewSlot::StageOverlay, |s, c| (!s.media && s.scene.view3d.on).then(|| crate::scene::envfx::hud(s, c.stage_w)).flatten().into_iter().collect()),
    // The 3D view's case color and environment pickers (#1471), over the bottom-right corner.
    (ViewSlot::StageOverlay, |s, _| crate::look::overlay(s).into_iter().collect()),
    // The dev overlays' readout (#190), over the opposite corner.
    (ViewSlot::StageOverlay, |s, _| crate::overlays::readout(s).into_iter().collect()),
    (ViewSlot::StageNote, |s, c| crate::view::narrow_note(s, c.t).into_iter().collect()),
    (ViewSlot::StageNote, |s, c| crate::view::scripted_note(s, c.t).into_iter().collect()),
    (ViewSlot::StageNote, |s, c| crate::host_app::strip(s, c.t).into_iter().collect()),
    (ViewSlot::StageNote, |s, c| crate::view::status_line(s, c.t).into_iter().collect()),
    // The Link control's picker of phones or glasses (#1451).
    (ViewSlot::WindowMenu, |s, c| crate::link_control::picker(s, c.t).into_iter().collect()),
    (ViewSlot::WindowOverlay, |s, c| crate::list::sort_menu(s, c.t).into_iter().collect()),
    // The device's actions menu (#608), and the confirmation an erase or delete asks first.
    (ViewSlot::WindowOverlay, |s, c| crate::device_menu::rename_error(s, c.t).into_iter().collect()),
    (ViewSlot::WindowOverlay, |s, c| crate::device_menu::menu(s, c.t).into_iter().collect()),
    (ViewSlot::WindowOverlay, |s, c| crate::device_menu::sheet(s, c.t).into_iter().collect()),
    // Host App's sheets: what it needs, a run's result, the devices to send an app to (#6472).
    (ViewSlot::WindowOverlay, |s, c| crate::host_app::sheet(s, c.t).into_iter().collect()),
    // The New device sheet (#602) over the window, and the list a picker opened over it.
    (ViewSlot::WindowOverlay, |s, c| crate::new_device::sheet(s, c.t)),
    // A pane's menu, and what follows the pointer while a device or a pane is dragged (#1457, #1458).
    (ViewSlot::WindowOverlay, |s, c| crate::split_view::menu(s, c.t).into_iter().collect()),
    (ViewSlot::WindowOverlay, |s, c| crate::split_view::ghost(s, c.t).into_iter().collect()),
    (ViewSlot::WindowOverlay, |s, c| crate::compare::sheet(s, c.t).into_iter().collect()),
    // The Tools pane's Customize popover, the command palette (#279) and a destructive tool's
    // question, over everything.
    (ViewSlot::WindowOverlay, |s, c| crate::tools::customize(s, c.t).into_iter().collect()),
    (ViewSlot::WindowOverlay, |s, c| crate::palette::overlay(s, c.t)),
    (ViewSlot::WindowOverlay, |s, c| crate::record::quit_sheet(s, c.t).into_iter().collect()),
    // The Settings window's pages, drawn here where Rune opens no native windows (#1370, #1362).
    (ViewSlot::WindowOverlay, |s, c| crate::settings_window::overlay(s, c.t).into_iter().collect()),
    // The keyboard shortcut cheat sheet and keymap editor (⌘/, #2501).
    (ViewSlot::WindowOverlay, |s, c| crate::shortcuts::overlay(s, c.t).into_iter().collect()),
];

/// Every element `slot`'s [`VIEWS`] entries draw now, in table order.
pub fn views(slot: ViewSlot, s: &State, cx: &ViewCx) -> Vec<rune::El> {
    VIEWS.iter().filter(|(at, _)| *at == slot).flat_map(|(_, f)| f(s, cx)).collect()
}

// ----- what the user changed --------------------------------------------------------------------

/// The Tools pane's organization, as the settings file keeps it (`tool_layout`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Section ids, first to last. Sections it doesn't name follow, in registration order.
    pub order: Vec<String>,
    /// Sections shown as their header only.
    pub collapsed: Vec<String>,
    /// Sections left out of the pane (the palette and Customize bring them back).
    pub hidden: Vec<String>,
    /// Pinned tool ids, in the order they were pinned: the strip at the top of the pane.
    pub favorites: Vec<String>,
    /// The recording timeline's hidden lanes, by name ([`lanes::Data::lane_name`]).
    pub timeline_hidden: Vec<String>,
}

impl Prefs {
    pub fn is_collapsed(&self, id: &str) -> bool {
        self.collapsed.iter().any(|c| c == id)
    }

    pub fn is_hidden(&self, id: &str) -> bool {
        self.hidden.iter().any(|c| c == id)
    }

    pub fn is_favorite(&self, id: &str) -> bool {
        self.favorites.iter().any(|c| c == id)
    }

    fn flip(list: &mut Vec<String>, id: &str, on: bool) {
        list.retain(|c| c != id);
        if on {
            list.push(id.to_owned());
        }
    }

    pub fn set_collapsed(&mut self, id: &str, on: bool) {
        Prefs::flip(&mut self.collapsed, id, on);
    }

    pub fn set_hidden(&mut self, id: &str, on: bool) {
        Prefs::flip(&mut self.hidden, id, on);
    }

    /// Pins `id`, or unpins it; returns whether it is pinned now.
    pub fn toggle_favorite(&mut self, id: &str) -> bool {
        let on = !self.is_favorite(id);
        Prefs::flip(&mut self.favorites, id, on);
        on
    }

    /// The hidden lanes of a timeline over `data`, in lane order; names no track of it has are left out.
    pub fn hidden_lanes(&self, data: &lanes::Data) -> Vec<Track> {
        data.tracks().filter(|t| self.timeline_hidden.iter().any(|h| *h == data.lane_name(*t))).collect()
    }

    /// Hides the timeline lane `name` ([`lanes::Data::lane_name`]) (true) or shows it again (false).
    pub fn set_lane_hidden(&mut self, name: &str, on: bool) {
        Prefs::flip(&mut self.timeline_hidden, name, on);
    }

    /// `ids` in the user's order: those the order names, then the rest as given.
    pub fn ordered(&self, ids: &[SectionId]) -> Vec<SectionId> {
        let at = |id: &str| self.order.iter().position(|o| o == id).unwrap_or(usize::MAX);
        let mut out = ids.to_vec();
        out.sort_by_key(|id| at(id));
        out
    }

    /// Keeps `full` as the order, and the places of sections this device doesn't have.
    pub fn set_order(&mut self, full: &[SectionId]) {
        let mut order: Vec<String> = full.iter().map(|s| (*s).to_owned()).collect();
        order.extend(self.order.iter().filter(|o| !full.contains(&o.as_str())).cloned());
        self.order = order;
    }

    /// The order, collapsed and hidden sections back to their defaults; the pins stay.
    pub fn reset_layout(&mut self) {
        self.order.clear();
        self.collapsed.clear();
        self.hidden.clear();
    }

    /// Drops repeats a hand-edited file may hold: the first of each stays.
    pub fn tidy(&mut self) {
        for list in [&mut self.order, &mut self.collapsed, &mut self.hidden, &mut self.favorites, &mut self.timeline_hidden] {
            let mut seen = Vec::new();
            list.retain(|id| {
                let fresh = !seen.contains(id);
                seen.push(id.clone());
                fresh
            });
        }
    }
}

/// `full` with `id` moved so that it is `to`th among the `visible` sections (hidden ones keep
/// their places: the visible sections fill the visible places in the new order).
pub fn reordered(full: &[SectionId], visible: &[SectionId], id: SectionId, to: usize) -> Vec<SectionId> {
    if !visible.contains(&id) {
        return full.to_vec();
    }
    let mut v: Vec<SectionId> = visible.iter().copied().filter(|&x| x != id).collect();
    v.insert(to.min(v.len()), id);
    let mut fill = v.into_iter();
    full.iter().map(|&x| if visible.contains(&x) { fill.next().unwrap_or(x) } else { x }).collect()
}

/// `list` with `id` moved `by` places, stopping at either end.
pub fn shifted(list: &[SectionId], id: SectionId, by: isize) -> Vec<SectionId> {
    let Some(at) = list.iter().position(|&x| x == id) else { return list.to_vec() };
    let to = at.saturating_add_signed(by).min(list.len() - 1);
    reordered(list, list, id, to)
}

// ----- the window's state -----------------------------------------------------------------------

/// A section header being dragged: the sections show as headers alone while it moves, so each
/// is [`PITCH`] below the one before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dragging {
    pub id: SectionId,
    /// Its place among the visible sections when the drag began, and where it would land.
    pub from: usize,
    pub to: usize,
}

/// What the Tools pane keeps beyond the settings.
#[derive(Debug, Default)]
pub struct Ui {
    /// The Customize popover is open.
    pub customizing: bool,
    pub drag: Option<Dragging>,
    /// A section to scroll into view at the next poll.
    pub reveal: Option<SectionId>,
}

/// A section header's height and the gap under it, in points.
pub const HEADER_H: f32 = 28.0;
pub const PITCH: f32 = HEADER_H + 4.0;
/// A press that moves less than this is a click, not a drag.
pub const SLOP: f32 = 4.0;

/// The Tools pane's sections for the device on screen, in the user's order.
pub fn layout(s: &State) -> Vec<Slot> {
    match Context::of_state(s) {
        Some(ctx) => Registry::standard().layout(&ctx, &s.prefs.current.tool_layout, PaneId::Tools),
        None => Vec::new(),
    }
}

/// The sections as the pane draws them: the hidden ones left out, and a drag in progress showing
/// the order it would leave.
pub fn arrange(mut slots: Vec<Slot>, drag: Option<Dragging>) -> Vec<Slot> {
    slots.retain(|sl| !sl.hidden);
    if let Some(d) = drag {
        let ids: Vec<SectionId> = slots.iter().map(|sl| sl.spec.id).collect();
        let order = reordered(&ids, &ids, d.id, d.to);
        slots.sort_by_key(|sl| order.iter().position(|&o| o == sl.spec.id));
    }
    slots
}

/// Hides a lane of the recording timeline (true) or shows it again (false).
pub fn hide_lane(s: &mut State, track: Track, on: bool) {
    // A client's lane is hidden by its track's name, in every recording that has one of that name.
    let timeline = s.player.shown().and_then(|p| p.timeline.as_ref());
    let name = timeline.map_or(track.name().into(), |tl| tl.data.lane_name(track));
    s.prefs.current.tool_layout.set_lane_hidden(&name, on);
}

/// Collapses or expands a section.
pub fn toggle_collapsed(s: &mut State, id: SectionId) {
    let p = &mut s.prefs.current.tool_layout;
    p.set_collapsed(id, !p.is_collapsed(id));
}

/// Hides a section, or shows it again.
pub fn toggle_hidden(s: &mut State, id: SectionId) {
    let p = &mut s.prefs.current.tool_layout;
    p.set_hidden(id, !p.is_hidden(id));
}

/// Moves a section `by` places among all of the device's sections (Customize's buttons), or
/// only among the visible ones (a header's ⌥↑ and ⌥↓).
pub fn move_section(s: &mut State, id: SectionId, by: isize, visible_only: bool) {
    let slots = layout(s);
    let full: Vec<SectionId> = slots.iter().map(|sl| sl.spec.id).collect();
    let visible: Vec<SectionId> = slots.iter().filter(|sl| !sl.hidden).map(|sl| sl.spec.id).collect();
    let order = if visible_only {
        let Some(at) = visible.iter().position(|&x| x == id) else { return };
        reordered(&full, &visible, id, at.saturating_add_signed(by).min(visible.len().saturating_sub(1)))
    } else {
        shifted(&full, id, by)
    };
    s.prefs.current.tool_layout.set_order(&order);
}

/// Pins a tool to the strip at the top of the Tools pane, or unpins it; the status line says which.
pub fn toggle_favorite(s: &mut State, tool: &Tool) {
    if !tool.runnable() {
        s.status = Some(format!("{} only says how to reach it (`simee …`): there's nothing to pin", tool.label));
        return;
    }
    let on = s.prefs.current.tool_layout.toggle_favorite(&tool.id);
    s.status = Some(if on { format!("Pinned {}", tool.label) } else { format!("Unpinned {}", tool.label) });
}

/// Shows the Tools pane at a section: it comes back if hidden, opens if collapsed, and scrolls
/// into view at the next poll.
pub fn reveal(s: &mut State, id: SectionId) {
    let p = &mut s.prefs.current.tool_layout;
    p.set_hidden(id, false);
    p.set_collapsed(id, false);
    s.tool_ui.reveal = Some(id);
}

/// Everything about the layout back to the default; the pins stay.
pub fn reset(s: &mut State) {
    s.prefs.current.tool_layout.reset_layout();
    s.tool_ui.drag = None;
}

/// A section header's drag: the sections fold to their headers, the dragged one follows the
/// pointer one [`PITCH`] at a time, and letting go keeps the order (Escape puts it back).
pub fn drag(s: &mut State, id: SectionId, d: &Drag) {
    let visible: Vec<SectionId> = layout(s).iter().filter(|sl| !sl.hidden).map(|sl| sl.spec.id).collect();
    let Some(from) = visible.iter().position(|&x| x == id) else { return };
    match d.phase {
        Phase::Down => {}
        Phase::Move => {
            if s.tool_ui.drag.is_none() && d.dy.abs() < SLOP {
                return;
            }
            let steps = (d.dy / PITCH).round() as isize;
            let from = s.tool_ui.drag.map_or(from, |g| g.from);
            let to = from.saturating_add_signed(steps).min(visible.len() - 1);
            s.tool_ui.drag = Some(Dragging { id, from, to });
        }
        Phase::Up => {
            let Some(g) = s.tool_ui.drag.take() else { return };
            if d.cancelled() || g.from == g.to {
                return;
            }
            let full: Vec<SectionId> = layout(s).iter().map(|sl| sl.spec.id).collect();
            s.prefs.current.tool_layout.set_order(&reordered(&full, &visible, id, g.to));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{Look, Switch};

    fn ids(v: &[SectionId]) -> Vec<&str> {
        v.to_vec()
    }

    #[test]
    fn every_view_slot_has_its_entries_together() {
        use ViewSlot::*;
        let slots: Vec<ViewSlot> = VIEWS.iter().map(|(at, _)| *at).collect();
        for slot in [SidebarBottom, StageOverlay, StageNote, WindowMenu, WindowOverlay] {
            let first = slots.iter().position(|s| *s == slot).unwrap_or_else(|| panic!("{slot:?} has no entry"));
            let last = slots.iter().rposition(|s| *s == slot).expect("found above");
            assert!(slots[first..=last].iter().all(|s| *s == slot), "{slot:?}'s rows are one run, so its order reads top to bottom");
        }
    }

    #[test]
    fn reordering_moves_one_section_and_leaves_hidden_ones_where_they_are() {
        let full = ["a", "b", "c", "d"];
        assert_eq!(ids(&reordered(&full, &full, "a", 2)), ["b", "c", "a", "d"]);
        assert_eq!(ids(&reordered(&full, &full, "d", 0)), ["d", "a", "b", "c"]);
        assert_eq!(ids(&reordered(&full, &full, "b", 99)), ["a", "c", "d", "b"], "past the end is the end");
        // b is hidden: it keeps its place between the others.
        let visible = ["a", "c", "d"];
        assert_eq!(ids(&reordered(&full, &visible, "d", 0)), ["d", "b", "a", "c"]);
        assert_eq!(ids(&reordered(&full, &visible, "b", 0)), full, "a hidden section isn't dragged");
        assert_eq!(ids(&shifted(&full, "c", -1)), ["a", "c", "b", "d"]);
        assert_eq!(ids(&shifted(&full, "a", -1)), full, "stops at the top");
        assert_eq!(ids(&shifted(&full, "d", 1)), full, "and the bottom");
    }

    #[test]
    fn the_order_names_some_and_the_rest_follow() {
        let mut p = Prefs::default();
        let ids = ["a", "b", "c"];
        assert_eq!(p.ordered(&ids), ids, "no order: registration order");
        p.set_order(&["c", "a", "b"]);
        assert_eq!(p.ordered(&ids), ["c", "a", "b"]);
        // A section added later (not in the order) follows.
        assert_eq!(p.ordered(&["a", "z", "c"]), ["c", "a", "z"]);
        // The other platform's sections keep their places when this one reorders.
        p.set_order(&["b", "c"]);
        assert_eq!(p.order, ["b", "c", "a"]);
    }

    #[test]
    fn timeline_lanes_hide_by_name_and_come_back_in_lane_order() {
        let mut p = Prefs::default();
        p.set_lane_hidden(Track::Perf.name(), true);
        p.set_lane_hidden(Track::Video.name(), true);
        p.set_lane_hidden(Track::Video.name(), true);
        assert_eq!(p.timeline_hidden, ["perf", "video"]);
        assert_eq!(p.hidden_lanes(&lanes::Data::default()), [Track::Video, Track::Perf]);
        p.set_lane_hidden(Track::Perf.name(), false);
        assert_eq!(p.hidden_lanes(&lanes::Data::default()), [Track::Video]);
        // A name from a later build is kept but draws nothing.
        p.timeline_hidden.push("thumbnails".into());
        assert_eq!(p.hidden_lanes(&lanes::Data::default()), [Track::Video]);
        let back: Prefs = serde_json::from_value(serde_json::json!({"timeline_hidden": ["logs"]})).unwrap();
        assert_eq!(back.hidden_lanes(&lanes::Data::default()), [Track::Logs]);
        assert_eq!(serde_json::from_value::<Prefs>(serde_json::json!({})).unwrap().timeline_hidden, Vec::<String>::new());
    }

    #[test]
    fn collapse_hide_and_pin_flip_and_never_repeat() {
        let mut p = Prefs::default();
        p.set_collapsed("a", true);
        p.set_collapsed("a", true);
        p.set_hidden("b", true);
        assert_eq!((p.collapsed.clone(), p.hidden.clone()), (vec!["a".to_owned()], vec!["b".to_owned()]));
        p.set_collapsed("a", false);
        assert!(!p.is_collapsed("a") && p.is_hidden("b"));
        assert!(p.toggle_favorite("screenshot") && p.toggle_favorite("rotate"));
        assert!(!p.toggle_favorite("screenshot"));
        assert_eq!(p.favorites, ["rotate"]);
        p.set_order(&["x", "y"]);
        p.set_collapsed("x", true);
        p.reset_layout();
        assert_eq!(p, Prefs { favorites: vec!["rotate".into()], ..Prefs::default() }, "the pins stay");
    }

    fn fake_tools(ctx: &Context) -> Vec<Tool> {
        let t = |id: &str, section: SectionId| Tool::new(id, format!("key-{id}"), id).section(section, &icons::PLUS).about(id);
        let mut out = vec![
            t("both-1", "s-both").acts(crate::debug::DebugAction::Reload),
            t("both-2", "s-both").acts(crate::debug::DebugAction::Reload),
            t("ios-1", "s-ios"),
            t("android-1", "s-android"),
        ];
        // The same id from another provider: the first stays.
        out.push(t("both-1", "s-android"));
        // A section nobody lists: not shown, and no empty header.
        out.push(Tool { listed: false, ..t("palette-only", "s-both") });
        if ctx.is(Platform::Android) {
            out.push(t("extra", "s-both"));
        }
        out
    }

    fn fake() -> Registry {
        let spec = |id, platforms| SectionSpec { id, label: id, icon: &icons::PLUS, pane: PaneId::Tools, platforms };
        Registry {
            panes: Vec::new(),
            sections: vec![spec("s-both", BOTH), spec("s-ios", IOS), spec("s-android", ANDROID), spec("s-empty", BOTH)],
            providers: vec![fake_tools],
        }
    }

    fn on(platform: Platform) -> Context {
        Context { platform: Some(platform), ..Context::default() }
    }

    /// The registry builds both platforms' panes from the same data: the sections both have come in
    /// the same order, each platform's own are added, and one the user moved is moved on both.
    #[test]
    fn one_registry_builds_the_same_sections_for_both_platforms() {
        let reg = fake();
        let (ios, android) = (on(Platform::Ios), on(Platform::Android));
        let layout = |ctx: &Context, p: &Prefs| reg.layout(ctx, p, PaneId::Tools).iter().map(|s| s.spec.id).collect::<Vec<_>>();
        let none = Prefs::default();
        assert_eq!(layout(&ios, &none), ["s-both", "s-ios"], "an empty section has no header");
        assert_eq!(layout(&android, &none), ["s-both", "s-android"]);
        let mut moved = Prefs::default();
        moved.set_order(&["s-ios", "s-both"]);
        assert_eq!(layout(&ios, &moved), ["s-ios", "s-both"]);
        assert_eq!(layout(&android, &moved), ["s-both", "s-android"], "the other platform's section only had its place kept");
        assert_eq!(layout(&Context::default(), &none), Vec::<&str>::new(), "no device: nothing");
        // Each tool once, the palette-only one not listed, an id from two providers once.
        let slots = reg.layout(&android, &none, PaneId::Tools);
        let both: Vec<&str> = slots[0].tools.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(both, ["both-1", "both-2", "extra"]);
        assert_eq!(reg.tools(&android).iter().filter(|t| t.id == "both-1").count(), 1);
        assert!(reg.tools(&ios).iter().any(|t| t.id == "palette-only"), "the palette has it");
        assert_eq!(reg.tools(&ios).iter().find(|t| t.id == "both-1").map(|t| t.section), Some("s-both"), "the first provider's");
    }

    #[test]
    fn collapsed_hidden_and_pinned_come_through_the_layout() {
        let reg = fake();
        let ctx = on(Platform::Android);
        let mut p = Prefs::default();
        p.set_collapsed("s-both", true);
        p.set_hidden("s-android", true);
        p.toggle_favorite("both-2");
        p.toggle_favorite("ios-1");
        p.toggle_favorite("gone");
        p.toggle_favorite("android-1");
        let slots = reg.layout(&ctx, &p, PaneId::Tools);
        assert_eq!(
            slots.iter().map(|s| (s.spec.id, s.collapsed, s.hidden)).collect::<Vec<_>>(),
            [("s-both", true, false), ("s-android", false, true)]
        );
        // Pins in the order pinned; a tool this device lacks, and one that only says how to reach
        // it, aren't offered.
        assert_eq!(reg.favorites(&ctx, &p).iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["both-2"]);
        let shown = arrange(slots, Some(Dragging { id: "s-both", from: 0, to: 1 }));
        assert_eq!(shown.iter().map(|s| s.spec.id).collect::<Vec<_>>(), ["s-both"], "hidden ones aren't drawn");
    }

    /// The app's own registrations: every pane says what it is for, ids
    /// are unique, and every tool a section lists has its section registered for that platform (the
    /// mistake a new section would make).
    #[test]
    fn the_standard_registry_is_complete() {
        let mut seen = Vec::new();
        for pane in PaneId::ALL {
            assert!(!seen.contains(&pane.id()), "{} twice", pane.id());
            seen.push(pane.id());
            assert!(!about(pane).is_empty(), "{} says what it is for", pane.id());
        }
        let mut sections = Vec::new();
        for spec in SECTIONS {
            for p in spec.platforms {
                assert!(!sections.contains(&(spec.id, spec.pane, *p)), "{} twice on {p:?}", spec.id);
                sections.push((spec.id, spec.pane, *p));
            }
        }
        for platform in [Platform::Ios, Platform::Android] {
            let ctx = on(platform);
            let mut ids = Vec::new();
            for tool in Registry::standard().tools(&ctx) {
                assert!(!ids.contains(&tool.id), "{} twice on {platform:?}", tool.id);
                ids.push(tool.id.clone());
                if tool.listed {
                    let has =
                        SECTIONS.iter().any(|sec| sec.id == tool.section && sec.pane == tool.pane && sec.platforms.contains(&platform));
                    assert!(has, "{} is in a section that {platform:?} doesn't have: {}", tool.id, tool.section);
                }
            }
        }
        assert!(matches!(Look::Toggle(Switch::Mute), Look::Toggle(_)));
    }

    /// What the inspector offers the device a scene selects: its tabs, its Tools sections and the
    /// ids of its tools.
    fn inspector(scene: fn(&mut State)) -> (Vec<PaneId>, Vec<SectionId>, Vec<String>) {
        let mut s = crate::init();
        scene(&mut s);
        let ctx = Context::of_state(&s).expect("the scene selects a device");
        let reg = Registry::standard();
        let sections = reg.layout(&ctx, &s.prefs.current.tool_layout, PaneId::Tools).iter().map(|slot| slot.spec.id).collect();
        let tools = reg.tools(&ctx).into_iter().map(|t| t.id).collect();
        (crate::placement::offered(&s), sections, tools)
    }

    /// Whether `tools` has `method`, as a chip or as a control (`biometric:enroll`).
    fn has(tools: &[String], method: &str) -> bool {
        tools.iter().any(|t| t.split(':').next() == Some(method))
    }

    /// A device's name, the scene that selects it, methods it has and methods it doesn't.
    type Case = (&'static str, fn(&mut State), &'static [&'static str], &'static [&'static str]);

    /// #1350: an iPhone, an Android phone, a watch and a TV each see only what applies to them:
    /// tabs, Tools sections and tools.
    #[test]
    fn each_kind_of_device_sees_only_its_own_tools() {
        let cases: [Case; 6] = [
            (
                "iPhone",
                crate::demo,
                &["carplay", "dynamic_island", "biometric", "status_bar", "camera_link"],
                &["fold", "rotary", "watch_gesture", "remote_swipe", "car_start", "xr"],
            ),
            (
                "Android phone",
                crate::bodies::android_scene,
                &["car_start", "status_bar", "camera_link"],
                &["fold", "rotary", "xr", "touchpad", "vehicle", "carplay", "dynamic_island"],
            ),
            (
                "Apple Watch",
                crate::bodies::apple_watch_scene,
                &["rotary", "watch_gesture"],
                &["carplay", "dynamic_island", "biometric", "remote_swipe", "camera_link"],
            ),
            ("Wear OS watch", crate::bodies::watch_scene, &["rotary"], &["fold", "car_start", "vehicle", "xr", "camera_link"]),
            (
                "Apple TV",
                crate::bodies::apple_tv_scene,
                &["remote_swipe"],
                &["carplay", "dynamic_island", "biometric", "status_bar", "rotary", "camera_link"],
            ),
            ("Google TV", crate::bodies::tv_scene, &[], &["car_start", "fold", "rotary", "status_bar", "camera_link"]),
        ];
        for (name, scene, offered, not) in cases {
            let (panes, sections, tools) = inspector(scene);
            for m in offered {
                assert!(has(&tools, m), "{name} has {m}: {tools:?}");
            }
            for m in not {
                assert!(!has(&tools, m), "{name} doesn't have {m}");
            }
            let watch_or_tv = name.contains("Watch") || name.contains("watch") || name.contains("TV");
            assert_eq!(!panes.contains(&PaneId::Camera), watch_or_tv, "{name}'s Camera tab: {panes:?}");
            assert_eq!(!sections.contains(&"camera"), watch_or_tv, "{name}'s Camera section: {sections:?}");
            assert!(panes.contains(&PaneId::Tools) && panes.contains(&PaneId::Logs), "{name} keeps the panes every device has");
            assert_eq!(sections.contains(&"biometrics"), name == "iPhone", "{name}'s Biometrics section: {sections:?}");
            assert_eq!(sections.contains(&"status-bar"), name == "iPhone" || name == "Apple Watch", "{name}: {sections:?}");
            let car = sections.contains(&"car");
            assert_eq!(car, name == "Android phone", "{name}'s Car section: {sections:?}");
        }
    }

    /// #1350: a pane a watch doesn't have says so where it is asked for (the palette, a shortcut),
    /// and the tab comes back on a device that has it.
    #[test]
    fn a_pane_this_device_lacks_says_why() {
        let mut s = crate::init();
        crate::bodies::apple_watch_scene(&mut s);
        let before = crate::sidebar::selected(&s);
        crate::sidebar::select(&mut s, PaneId::Camera, crate::panes::Cause::Key);
        assert_eq!(crate::sidebar::selected(&s), before, "not selected");
        assert!(s.status.as_deref().is_some_and(|m| m.starts_with("Camera: not for this device")), "{:?}", s.status);
        let camera = crate::palette::candidates(&s).into_iter().find(|i| i.key == "palette-pane:camera").expect("the palette lists it");
        assert!(camera.detail.starts_with("Not for this device"), "{}", camera.detail);
        // Saved on a phone, then a watch is selected: the watch shows Tools; the phone, Camera again.
        let mut s = crate::init();
        crate::demo(&mut s);
        crate::sidebar::select(&mut s, PaneId::Camera, crate::panes::Cause::Key);
        assert_eq!(crate::sidebar::selected(&s), PaneId::Camera);
        s.selected = Some("E5".into());
        assert_eq!(crate::sidebar::selected(&s), PaneId::Tools);
        s.selected = Some("A1".into());
        assert_eq!(crate::sidebar::selected(&s), PaneId::Camera);
    }

    #[test]
    fn a_hand_edited_file_with_repeats_is_tidied() {
        let mut p: Prefs = serde_json::from_str(r#"{"order": ["a", "b", "a"], "favorites": ["x", "x"], "hidden": []}"#).expect("parses");
        p.tidy();
        assert_eq!((p.order, p.favorites), (vec!["a".to_owned(), "b".to_owned()], vec!["x".to_owned()]));
        let none: Prefs = serde_json::from_str("{}").expect("every field is optional");
        assert_eq!(none, Prefs::default());
    }
}

/// What the window tests of the Tools pane, the palette and the registry share.
#[cfg(test)]
pub(crate) mod testing {
    use rune::{Env, Key, KeyEvent, Runtime};

    use crate::State;

    pub fn window(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        settle(&mut rt);
        rt
    }

    pub fn settle(rt: &mut Runtime<State>) {
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
    }

    pub fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    pub fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    pub fn right_click(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(rt);
    }

    pub fn key(rt: &mut Runtime<State>, k: Key) {
        rt.key(KeyEvent::from(k));
        settle(rt);
    }

    pub fn chord(rt: &mut Runtime<State>, k: Key, shift: bool, alt: bool) {
        let mut e = KeyEvent::from(k);
        e.mods.shift = shift;
        e.mods.alt = alt;
        rt.key(e);
        settle(rt);
    }

    pub fn typed(rt: &mut Runtime<State>, s: &str) {
        rt.key(KeyEvent::from(Key::Text(s.into())));
        settle(rt);
    }

    /// The top of a keyed element, for ordering.
    pub fn top(rt: &Runtime<State>, key: &str) -> f32 {
        info(rt, key).unwrap_or_else(|| panic!("{key} is on screen")).rect[1]
    }
}
