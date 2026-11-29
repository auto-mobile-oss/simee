//! The panel's registries (#279): its panes, the sections of the Tools pane, and the tools in
//! them, as data, so adding one is a registration and not a change to the panel's code.
//!
//! - **Panes** ([`PaneSpec`], [`PANES`]): what the right panel can show, one registration each: its
//!   id, name, icon, the platforms that have it, how it builds its view, and its empty state (a
//!   pane whose data a platform can't supply yet still shows, with a reason, [`pane_state`]).
//!   Today's four tabs and the two streams (Logs, Network requests) are registered. The panel
//!   draws its body from here ([`crate::debug::panel_with`]), the command palette lists them
//!   ([`crate::palette`]), and `Show` says how the window brings one to the front for now (a tab,
//!   a stream in the stage split): the tabbed pane host (#662) replaces it with the pane's id.
//! - **Sections** ([`SectionSpec`], [`SECTIONS`]): the collapsible, reorderable, hideable groups
//!   of the Tools pane. iOS's controls and Android's tools are in them alike.
//! - **Tools** ([`crate::tools::Tool`]): what the sections list, from providers that take the
//!   device's [`Context`]: the hand-built controls and the API's method table.
//!
//! What the user changed (section order, collapsed and hidden sections, the pinned tools) is
//! [`Prefs`], in the settings file, shared by both platforms. A section the platform doesn't have
//! keeps its place in the order for the platform that does.
//!
//! Adding a section (a camera section, #324): a [`SectionSpec`] in [`SECTIONS`] and its tools from
//! a provider in [`PROVIDERS`] (each [`crate::tools::Tool`] names the section). Adding a pane: a
//! [`PaneSpec`] in [`PANES`]. A test names a tool whose section isn't registered.

use rune::tok::Theme;
use rune::{Drag, El, Icon, Phase};
use serde::{Deserialize, Serialize};
use sim_core::device::DeviceInfo;
use sim_core::platform::Platform;

use crate::State;
use crate::debug::{Debug as Data, Tab};
use crate::icons;
use crate::split::View;
use crate::tools::{Facts, Tool};

/// A pane's stable id: what the settings and the palette name it by.
pub type PaneId = &'static str;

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
}

// ----- panes ------------------------------------------------------------------------------------

/// How the window brings a pane to the front today.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    /// One of the panel's tabs.
    Tab(Tab),
    /// A stream in the stage split.
    Stream(View),
}

/// One pane of the right panel.
#[derive(Clone, Copy)]
pub struct PaneSpec {
    pub id: PaneId,
    pub label: &'static str,
    pub icon: &'static Icon,
    /// A tooltip: what the pane is for.
    pub help: &'static str,
    /// The platforms that supply its data. On another it still shows, with the reason.
    pub platforms: &'static [Platform],
    /// Its shortcut, for the palette to show.
    pub shortcut: Option<&'static str>,
    pub show: Show,
    /// Builds its view for the device in `Context`.
    pub view: fn(&State, Theme, &Context) -> El,
    /// Why it has nothing to show for this device yet, when it can't (an API level, no root).
    pub empty: fn(&Context) -> Option<String>,
}

const BOTH: &[Platform] = &[Platform::Ios, Platform::Android];

fn never_empty(_: &Context) -> Option<String> {
    None
}

/// Every pane, in the panel's order. One registration each.
pub static PANES: &[PaneSpec] = &[
    PaneSpec {
        id: "device",
        label: "Device",
        icon: &icons::ISLAND,
        help: "The device's tools: sections you can collapse, reorder, hide and pin from",
        platforms: BOTH,
        shortcut: None,
        show: Show::Tab(Tab::Device),
        view: |s, t, _| crate::tools::pane(s, t),
        empty: never_empty,
    },
    PaneSpec {
        id: "network",
        label: "Network",
        icon: &icons::GLOBE,
        help: "Shaping, traffic totals and the socket list",
        platforms: BOTH,
        shortcut: None,
        show: Show::Tab(Tab::Network),
        view: |s, t, _| crate::debug::network_view(s, t),
        empty: never_empty,
    },
    PaneSpec {
        id: "storage",
        label: "Storage",
        icon: &icons::FOLDER,
        help: "App containers",
        platforms: BOTH,
        shortcut: None,
        show: Show::Tab(Tab::Storage),
        view: |s, t, _| crate::debug::storage_view::<State>(&s.debug, t),
        empty: never_empty,
    },
    PaneSpec {
        id: "processes",
        label: "Processes",
        icon: &icons::CPU,
        help: "Processes, with CPU and memory",
        platforms: BOTH,
        shortcut: None,
        show: Show::Tab(Tab::Processes),
        view: |s, t, _| crate::debug::processes_view::<State>(&s.debug, t),
        empty: never_empty,
    },
    PaneSpec {
        id: "logs",
        label: "Logs",
        icon: &icons::TERMINAL,
        help: "The device's log",
        platforms: BOTH,
        shortcut: Some("⌘⌥L"),
        show: Show::Stream(View::Logs),
        view: |s, t, ctx| {
            if ctx.is(Platform::Android) {
                crate::view::android_log(&s.console_log, "pane-log", None, t)
            } else {
                crate::debug::stream_body::<State>(&s.debug, View::Logs, t)
            }
        },
        empty: never_empty,
    },
    PaneSpec {
        id: "requests",
        label: "Network requests",
        icon: &icons::GLOBE,
        help: "One row per request or connection simee can see",
        platforms: BOTH,
        shortcut: Some("⌘⌥N"),
        show: Show::Stream(View::Network),
        view: |s, t, _| crate::debug::stream_body::<State>(&s.debug, View::Network, t),
        empty: never_empty,
    },
];

/// The pane with `id`.
pub fn pane(id: &str) -> Option<&'static PaneSpec> {
    PANES.iter().find(|p| p.id == id)
}

/// The built-in pane that is `tab`.
pub fn tab_pane(tab: Tab) -> &'static PaneSpec {
    PANES.iter().find(|p| p.show == Show::Tab(tab)).expect("every tab is a registered pane")
}

/// Why `spec` shows its empty state for this device, or `None` when it has its data.
pub fn pane_state(spec: &PaneSpec, ctx: &Context) -> Option<String> {
    if let Some(p) = ctx.platform
        && !spec.platforms.contains(&p)
    {
        return Some(format!("{} isn't available on {} yet", spec.label, p.label()));
    }
    (spec.empty)(ctx)
}

// ----- sections and tools -----------------------------------------------------------------------

/// A collapsible group of tools in a pane.
#[derive(Clone, Copy)]
pub struct SectionSpec {
    pub id: SectionId,
    pub label: &'static str,
    pub icon: &'static Icon,
    /// The pane that lists it: only the Tools pane (`device`) has movable sections today.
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
    SectionSpec { id: "overlays", label: "Render overlays", icon: &icons::LAYERS, pane: "device", platforms: IOS },
    SectionSpec { id: "accessibility", label: "Accessibility", icon: &icons::CONTRAST, pane: "device", platforms: IOS },
    SectionSpec { id: "hardware", label: "Hardware", icon: &icons::KEYBOARD, pane: "device", platforms: IOS },
    SectionSpec { id: "audio", label: "Audio", icon: &icons::SPEAKER_OFF, pane: "device", platforms: IOS },
    SectionSpec { id: "biometrics", label: "Biometrics", icon: &icons::FINGERPRINT, pane: "device", platforms: IOS },
    SectionSpec { id: "status-bar", label: "Status bar", icon: &icons::SIGNAL, pane: "device", platforms: IOS },
    SectionSpec { id: "location", label: "Location", icon: &icons::PIN, pane: "device", platforms: IOS },
    // Android's tools, grouped by name ([`crate::tools::Group`]).
    SectionSpec { id: "state", label: "State", icon: &icons::ISLAND, pane: "device", platforms: ANDROID },
    SectionSpec { id: "network", label: "Network", icon: &icons::GLOBE, pane: "device", platforms: ANDROID },
    SectionSpec { id: "files", label: "Files", icon: &icons::FOLDER, pane: "device", platforms: ANDROID },
    SectionSpec { id: "apps", label: "Apps and processes", icon: &icons::CPU, pane: "device", platforms: ANDROID },
    SectionSpec { id: "audio", label: "Audio", icon: &icons::SPEAKER_OFF, pane: "device", platforms: ANDROID },
    SectionSpec { id: "notifications", label: "Notifications", icon: &icons::BELL, pane: "device", platforms: ANDROID },
    SectionSpec { id: "camera", label: "Camera", icon: &icons::CAMERA, pane: "device", platforms: ANDROID },
    SectionSpec { id: "pairing", label: "Pairing", icon: &icons::KEY, pane: "device", platforms: ANDROID },
    SectionSpec { id: "car", label: "Car", icon: &icons::CAR, pane: "device", platforms: ANDROID },
    SectionSpec { id: "capture", label: "Screen, streaming and logs", icon: &icons::TERMINAL, pane: "device", platforms: ANDROID },
    SectionSpec { id: "input", label: "Input", icon: &icons::SELECT, pane: "device", platforms: ANDROID },
    SectionSpec { id: "more", label: "More", icon: &icons::PLUS, pane: "device", platforms: ANDROID },
    // The Network pane's shaping presets.
    SectionSpec { id: "shaping", label: "Shaping", icon: &icons::GAUGE, pane: "network", platforms: BOTH },
];

/// Where tools come from: each gives the tools it has for a device. A tool listed twice (same id)
/// keeps its first.
pub static PROVIDERS: &[fn(&Context) -> Vec<Tool>] = &[crate::tools::curated, crate::tools::from_methods];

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
    pub panes: Vec<PaneSpec>,
    pub sections: Vec<SectionSpec>,
    pub providers: Vec<fn(&Context) -> Vec<Tool>>,
}

impl Registry {
    pub fn standard() -> Registry {
        Registry { panes: PANES.to_vec(), sections: SECTIONS.to_vec(), providers: PROVIDERS.to_vec() }
    }

    /// Every tool this device has, from every provider, each id once.
    pub fn tools(&self, ctx: &Context) -> Vec<Tool> {
        let mut out: Vec<Tool> = Vec::new();
        for provider in &self.providers {
            for tool in provider(ctx) {
                if !out.iter().any(|t| t.id == tool.id) {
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
        let specs: Vec<&SectionSpec> = self.sections.iter().filter(|s| s.pane == pane && s.platforms.contains(&platform)).collect();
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
        for list in [&mut self.order, &mut self.collapsed, &mut self.hidden, &mut self.favorites] {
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
        Some(ctx) => Registry::standard().layout(&ctx, &s.prefs.current.tool_layout, "device"),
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
        let spec = |id, platforms| SectionSpec { id, label: id, icon: &icons::PLUS, pane: "device", platforms };
        Registry {
            panes: vec![PaneSpec {
                id: "fake",
                label: "Fake",
                icon: &icons::PLUS,
                help: "",
                platforms: IOS,
                shortcut: None,
                show: Show::Stream(View::Logs),
                view: |_, _, _| rune::el(),
                empty: |ctx| ctx.facts.api.map(|api| format!("Needs API 40; this is {api}")),
            }],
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
        let layout = |ctx: &Context, p: &Prefs| reg.layout(ctx, p, "device").iter().map(|s| s.spec.id).collect::<Vec<_>>();
        let none = Prefs::default();
        assert_eq!(layout(&ios, &none), ["s-both", "s-ios"], "an empty section has no header");
        assert_eq!(layout(&android, &none), ["s-both", "s-android"]);
        let mut moved = Prefs::default();
        moved.set_order(&["s-ios", "s-both"]);
        assert_eq!(layout(&ios, &moved), ["s-ios", "s-both"]);
        assert_eq!(layout(&android, &moved), ["s-both", "s-android"], "the other platform's section only had its place kept");
        assert_eq!(layout(&Context::default(), &none), Vec::<&str>::new(), "no device: nothing");
        // Each tool once, the palette-only one not listed, an id from two providers once.
        let slots = reg.layout(&android, &none, "device");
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
        let slots = reg.layout(&ctx, &p, "device");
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

    #[test]
    fn a_pane_says_why_it_has_nothing_yet() {
        let reg = fake();
        let spec = &reg.panes[0];
        assert_eq!(pane_state(spec, &on(Platform::Ios)), None);
        assert_eq!(pane_state(spec, &on(Platform::Android)).as_deref(), Some("Fake isn't available on Android yet"));
        let mut old = on(Platform::Ios);
        old.facts.api = Some(30);
        assert_eq!(pane_state(spec, &old).as_deref(), Some("Needs API 40; this is 30"));
    }

    /// The app's own registrations: every pane builds a view for both platforms, tabs are panes, ids
    /// are unique, and every tool a section lists has its section registered for that platform (the
    /// mistake a new section would make).
    #[test]
    fn the_standard_registry_is_complete() {
        let mut s = crate::init();
        crate::demo(&mut s);
        let t = rune::tok::theme(true);
        let mut seen = Vec::new();
        for spec in PANES {
            assert!(!seen.contains(&spec.id), "{} twice", spec.id);
            seen.push(spec.id);
            for platform in [Platform::Ios, Platform::Android] {
                let ctx = on(platform);
                assert_eq!(pane_state(spec, &ctx), None, "{} has its data on {platform:?}", spec.id);
                let _ = (spec.view)(&s, t, &ctx);
            }
        }
        for tab in Tab::ALL {
            assert_eq!(tab_pane(tab).id, tab.id(), "a tab's pane id is its settings name");
        }
        let mut sections = Vec::new();
        for spec in SECTIONS {
            for p in spec.platforms {
                assert!(!sections.contains(&(spec.id, spec.pane, *p)), "{} twice on {p:?}", spec.id);
                sections.push((spec.id, spec.pane, *p));
            }
            assert!(pane(spec.pane).is_some(), "{}'s pane", spec.id);
        }
        for platform in [Platform::Ios, Platform::Android] {
            let ctx = on(platform);
            let mut ids = Vec::new();
            for tool in Registry::standard().tools(&ctx) {
                assert!(!ids.contains(&tool.id), "{} twice on {platform:?}", tool.id);
                ids.push(tool.id.clone());
                assert!(pane(tool.pane).is_some(), "{}'s pane", tool.id);
                if tool.listed {
                    let has =
                        SECTIONS.iter().any(|sec| sec.id == tool.section && sec.pane == tool.pane && sec.platforms.contains(&platform));
                    assert!(has, "{} is in a section that {platform:?} doesn't have: {}", tool.id, tool.section);
                }
            }
        }
        assert!(matches!(Look::Toggle(Switch::Mute), Look::Toggle(_)));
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
