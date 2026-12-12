//! The tabs layout (#1352, (c) of #281): a tab per group of devices over the window's panes, the
//! list beside the stage holding only the open tab's devices.
//!
//! The tabs are the user's own groups (a farm, a project, a test run), then one per runtime for
//! the devices in none ([`sim_core::device_groups`] has the grouping, order and overflow; this
//! file draws them). Every device is in one tab; Booted is a filter over them, not a tab that
//! repeats them. A device dragged from the list onto a group's tab moves into it, and onto its own
//! runtime's tab back out. `+` makes a group; a group's right-click menu renames or deletes it.
//! Tabs that don't fit go to a More menu at the strip's end; the open tab always stays in the strip.
//! The settings keep the groups, the filter and the open tab, and a deleted device leaves its group
//! ([`crate::settings::Settings::prune_popouts`]). The host's panes (Tooling) are pages in the left
//! pane's bottom group, as #1348 places them, never inside a tab.

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text};
use sim_core::device_groups::{self as groups, Fit, Kind, Member, Tab};

use crate::panes::title_h;
use crate::{Scene, State};

/// The tabs layout's live state: what the strip laid out, its menus and a group's rename.
pub struct Ui {
    /// Each tab's rectangle as last laid out (window points): where a dragged device drops.
    pub rects: Vec<(String, [f32; 4])>,
    /// The More menu is open.
    pub more: bool,
    /// The group whose menu is open.
    pub menu: Option<String>,
    /// The group being renamed, and its field.
    pub renaming: Option<String>,
    pub name: TextEdit,
    /// The strip's width and what its ends keep clear (the traffic lights' inset and Windows'
    /// caption buttons, #2017) as last laid out: which tabs it shows.
    pub strip: Option<(f32, f32)>,
}

impl Default for Ui {
    fn default() -> Self {
        Ui { rects: Vec::new(), more: false, menu: None, renaming: None, name: TextEdit::new(""), strip: None }
    }
}

/// The rename field's key.
pub const RENAME_KEY: &str = "group-rename";

/// A tab's height, and the gap between tabs.
const TAB_H: f32 = 26.0;
const GAP: f32 = 4.0;
/// About how wide a character of a tab's label and count is, points.
const CHAR_W: f32 = 7.0;
/// What the strip keeps for its end: the Booted filter, `+` and the layout's switch.
const END_W: f32 = 160.0;
/// The More button's width with its gap.
const MORE_W: f32 = 76.0;

/// The tabs for the window as it is: the user's groups, then the runtimes, filtered by Booted.
pub fn tabs(s: &State) -> Vec<Tab> {
    let order = crate::list::sorted(s);
    let labels: Vec<String> = order.iter().map(|&i| crate::view::runtime_label(&s.devices[i].runtime_id)).collect();
    let members: Vec<Member> = order
        .iter()
        .zip(&labels)
        .map(|(&i, label)| {
            let d = &s.devices[i];
            Member { id: &d.udid, runtime: &d.runtime_id, runtime_label: label, up: crate::list::up(s, d) }
        })
        .collect();
    let mut out = groups::tabs(&members, &s.prefs.current.device_groups, s.prefs.current.tabs_booted);
    // Back from the members' indices to the devices'.
    for t in &mut out {
        for i in &mut t.devices {
            *i = order[*i];
        }
    }
    out
}

/// The open tab's index among `tabs`.
fn open_index(s: &State, tabs: &[Tab]) -> Option<usize> {
    groups::open(tabs, s.prefs.current.open_tab.as_deref())
}

/// About how wide tab `t` is in the strip, with its gap.
fn tab_w(t: &Tab) -> f32 {
    let chars = t.label.chars().count() + t.devices.len().to_string().len();
    20.0 + 6.0 + CHAR_W * chars as f32 + GAP
}

/// Which tabs show in a strip `strip_w` wide (`None`: not laid out yet, all of them), whose ends
/// keep `ends` clear ([`ends`]).
fn fit(tabs: &[Tab], open: Option<usize>, strip_w: Option<f32>, ends: f32) -> Fit {
    let widths: Vec<f32> = tabs.iter().map(tab_w).collect();
    let room = strip_w.map_or(f32::INFINITY, |w| w - (ends + 12.0) - 12.0 - END_W);
    groups::fit(&widths, room, MORE_W, open)
}

/// The ids of the tabs the strip shows as last laid out.
fn shown(s: &State) -> Vec<String> {
    let tabs = tabs(s);
    let open = open_index(s, &tabs);
    let (w, ends) = s.tabs.strip.map_or((None, 0.0), |(w, e)| (Some(w), e));
    fit(&tabs, open, w, ends).shown.into_iter().map(|i| tabs[i].id.clone()).collect()
}

/// Opens tab `id` and keeps it.
pub fn open(s: &mut State, id: &str) {
    s.prefs.current.open_tab = Some(id.to_owned());
    s.tabs.more = false;
}

/// Makes a group, opens it and starts naming it.
pub fn new_group(s: &mut State) {
    let id = groups::create(&mut s.prefs.current.device_groups, "");
    open(s, &id);
    start_rename(s, &id);
}

/// Opens group `id`'s name for editing, all of it selected.
pub fn start_rename(s: &mut State, id: &str) {
    let Some(g) = s.prefs.current.device_groups.iter().find(|g| g.id == id) else { return };
    let mut name = TextEdit::new(g.name.clone());
    name.set_selection(0, name.text.len());
    name.focused = true;
    s.tabs.name = name;
    s.tabs.renaming = Some(id.to_owned());
    s.tabs.menu = None;
}

/// Return or a click away: the field's name, unless it is blank.
pub fn commit_rename(s: &mut State) {
    if let Some(id) = s.tabs.renaming.take() {
        groups::rename(&mut s.prefs.current.device_groups, &id, &s.tabs.name.text);
    }
}

fn rename_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    match k.key {
        Key::Enter => commit_rename(s),
        Key::Escape => s.tabs.renaming = None,
        _ => return false,
    }
    true
}

/// Deletes group `id`; its devices go back to their runtimes' tabs.
pub fn delete_group(s: &mut State, id: &str) {
    let name = s.prefs.current.device_groups.iter().find(|g| g.id == id).map(|g| g.name.clone());
    if groups::remove(&mut s.prefs.current.device_groups, id) {
        s.status = name.map(|n| format!("Deleted the group {n}; its devices are back in their runtimes' tabs"));
    }
    s.tabs.menu = None;
    if s.prefs.current.open_tab.as_deref() == Some(id) {
        s.prefs.current.open_tab = None;
    }
}

/// Whether device `udid` dropped on tab `tab` would move it: into a group it isn't in, or onto
/// its own runtime's tab out of a group.
fn accepts(s: &State, udid: &str, tab: &str) -> bool {
    let Some(d) = s.devices.iter().find(|d| d.udid == udid) else { return false };
    let in_group = groups::group_of(&s.prefs.current.device_groups, udid);
    if tab.starts_with(groups::GROUP_PREFIX) {
        in_group.is_none_or(|g| g.id != tab)
    } else {
        in_group.is_some() && tab == groups::runtime_tab(&d.runtime_id)
    }
}

/// The tab under `at` (window points) that would take device `udid`: one the strip shows (a tab
/// in More keeps the rectangle it last had in the strip).
fn target(s: &State, udid: &str, at: [f32; 2]) -> Option<String> {
    let [x, y] = at;
    let shown = shown(s);
    let (id, _) =
        s.tabs.rects.iter().find(|(id, [rx, ry, rw, rh])| x >= *rx && x < rx + rw && y >= *ry && y < ry + rh && shown.contains(id))?;
    accepts(s, udid, id).then(|| id.clone())
}

/// A device let go at `at` (window points): onto a tab that takes it, it moves there. Returns
/// whether it did, so the drag is done ([`crate::split_view::drag`]).
pub fn drop(s: &mut State, udid: &str, at: [f32; 2]) -> bool {
    if s.layout != crate::layouts::Layout::Tabs {
        return false;
    }
    let Some(tab) = target(s, udid, at) else { return false };
    let to = tab.starts_with(groups::GROUP_PREFIX).then_some(tab.as_str());
    groups::assign(&mut s.prefs.current.device_groups, udid, to);
    let name = s.devices.iter().find(|d| d.udid == udid).map_or_else(|| udid.to_owned(), crate::list::display_name);
    let place = match to.and_then(|id| s.prefs.current.device_groups.iter().find(|g| g.id == id)) {
        Some(g) => format!("Moved {name} to {}", g.name),
        None => format!("Moved {name} back to its runtime's tab"),
    };
    s.status = Some(place);
    true
}

/// The layout's switch, in the left pane's top area (rail) or the strip's end (tabs): pressed
/// while the tabs show. The View menu's Tabs Layout (⌘⌥T) does the same.
pub fn layout_switch(s: &State, t: Theme) -> El {
    let on = s.layout == crate::layouts::Layout::Tabs;
    let label = format!("Tabs layout ({})", crate::panes::ViewItem::TabsLayout.shortcut());
    crate::view::toggle_button("layout-switch", &crate::icons::TABS, &label, on, None, t)
        .on_press(|s: &mut State| crate::layouts::toggle_tabs(s))
}

/// One tab: its label (or the rename field) and count. A press opens it; a group's right-click
/// opens its menu; a dragged device over it that it would take lights it.
fn tab(s: &State, tab: &Tab, place: (usize, usize), on: bool, t: Theme) -> El {
    let id = tab.id.clone();
    let (open_id, layout_id, menu_id) = (id.clone(), id.clone(), id.clone());
    let dragging = s.split.drag.as_ref().and_then(|g| match &g.source {
        crate::split_view::Source::Device(u) => Some((u.as_str(), g.at)),
        crate::split_view::Source::Pane(_) => None,
    });
    let lit = dragging.is_some_and(|(u, at)| target(s, u, at).as_deref() == Some(id.as_str()));
    let label = match s.tabs.renaming.as_deref() {
        Some(r) if r == id => rune::text_input(&s.tabs.name, type_::LABEL)
            .key(RENAME_KEY)
            .label("Group name")
            .single_line()
            .color(t.text)
            .w(140.0)
            .px(4.0)
            .radius(radius::SM)
            .fill(t.control_off)
            .border(1.0, tok::accent(0, s.dark))
            .on_edit(|s: &mut State| &mut s.tabs.name)
            .on_input_key(rename_key)
            .on_focus_change(|s: &mut State, focused: bool, _: &mut Tx| {
                if !focused {
                    commit_rename(s);
                }
            }),
        _ => text(tab.label.clone()).font(type_::LABEL).color(if on { t.text } else { t.text_secondary }),
    };
    let help = match tab.kind {
        Kind::User => "A group of yours: drag devices here; right-click to rename or delete it",
        Kind::Runtime => "The devices of this runtime in none of your groups",
    };
    let mut b = row()
        .key(format!("group-tab:{id}"))
        .role("tab")
        .label(tab.label.clone())
        .position_in_set(place.0, place.1)
        .help(help)
        .checked(on)
        .h(TAB_H)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { crate::panes::pane_fill(t) } else { t.bg })
        .hover(t.hover)
        .on_layout(move |s: &mut State, r: [f32; 4]| match s.tabs.rects.iter_mut().find(|(k, _)| *k == layout_id) {
            Some(slot) => slot.1 = r,
            None => s.tabs.rects.push((layout_id.clone(), r)),
        })
        .on_press(move |s: &mut State| open(s, &open_id))
        .child(label)
        .child(text(tab.devices.len().to_string()).font(type_::MONO_CAPTION).color(t.text_secondary));
    if tab.kind == Kind::User {
        b = b.on_secondary_press(move |s: &mut State, _, _: &mut Tx| {
            s.tabs.menu = Some(menu_id.clone());
            s.tabs.more = false;
        });
    }
    if lit {
        let accent = tok::accent(0, s.dark);
        b = b.fill(accent.alpha(0.18)).border(1.5, accent);
    }
    b
}

/// What the strip's ends keep clear: the traffic lights at its start (`leading`), and Windows'
/// caption buttons at its end (#2017; nothing on macOS and Linux).
fn ends(leading: f32) -> f32 {
    leading.max(0.0) + crate::window_frame::trailing()
}

/// The strip: past the traffic lights, the tabs that fit, More with the rest, then the Booted
/// filter, `+` and the layout's switch, before Windows' caption buttons. Its blank parts move the
/// window (on macOS and Windows), as every column's top area does.
fn strip(s: &State, tabs: &[Tab], fit: &Fit, open: Option<usize>, t: Theme, leading: f32) -> El {
    let ends = ends(leading);
    let strip = row()
        .key("group-tabs")
        .on_layout(move |s: &mut State, r: [f32; 4]| s.tabs.strip = Some((r[2], ends)))
        .w_full()
        .h(title_h())
        .min_h(title_h())
        .pl(leading.max(0.0) + 12.0)
        .pr(12.0 + crate::window_frame::trailing())
        .gap(GAP)
        .center_y()
        .fill(t.bg);
    let mut strip = crate::panes::drag_band(strip);
    for (at, &i) in fit.shown.iter().enumerate() {
        strip = strip.child(tab(s, &tabs[i], (at + 1, fit.shown.len()), open == Some(i), t));
    }
    if !fit.more.is_empty() {
        let label = format!("More: {}", fit.more.iter().map(|&i| tabs[i].label.as_str()).collect::<Vec<_>>().join(", "));
        strip = strip.child(
            row()
                .key("group-tabs-more")
                .role("button")
                .label(label.clone())
                .help(label)
                .checked(s.tabs.more)
                .h(TAB_H)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(radius::SM)
                .fill(if s.tabs.more { tok::accent(0, s.dark) } else { t.control_off })
                .on_press(|s: &mut State| {
                    s.tabs.more = !s.tabs.more;
                    s.tabs.menu = None;
                })
                .child(rune::icon(&crate::view::MORE, 14.0).color(t.text))
                .child(text(format!("{}", fit.more.len())).key("group-tabs-more-count").font(type_::MONO_CAPTION).color(t.text)),
        );
    }
    let booted = s.devices.iter().filter(|d| crate::list::up(s, d)).count();
    let filter = s.prefs.current.tabs_booted;
    let booted_chip = row()
        .key("tabs-booted")
        .role("button")
        .label("Booted only")
        .help("Show only the devices that are up, in every tab")
        .checked(filter)
        .h(TAB_H)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(if filter { tok::accent(0, s.dark) } else { t.control_off })
        .on_press(|s: &mut State| s.prefs.current.tabs_booted = !s.prefs.current.tabs_booted)
        .child(text("Booted").font(type_::LABEL).color(t.text))
        .child(text(booted.to_string()).font(type_::MONO_CAPTION).color(t.text_secondary));
    let add = crate::debug::icon_button("group-new", &crate::icons::PLUS, "New group", false, t, new_group);
    strip.child(el().grow(1.0)).child(booted_chip).child(add).child(layout_switch(s, t))
}

/// The list beside the stage: the open tab's devices, then the left pane's bottom group (with
/// the host's pages, #1348).
fn group_list(s: &State, tab: Option<&Tab>, t: Theme, clock: Option<f32>, leading: f32) -> El {
    let mut rows = col().key("group-rows").w_full().px(8.0).gap(2.0);
    let devices = tab.map_or(&[][..], |g| &g.devices);
    for &i in devices {
        rows = rows.child(crate::view::device_row(s, i, false, t, clock));
    }
    if devices.is_empty() {
        let why = match tab {
            _ if s.prefs.current.tabs_booted => "No device in this tab is up",
            Some(g) if g.kind == Kind::User => "Drag devices here from another tab",
            _ => "No devices",
        };
        rows = rows.child(text(why).key("group-empty").font(type_::LABEL).color(t.text_secondary).wrap().px(8.0).pt(8.0));
    }
    let title = tab.map_or("No devices".to_owned(), |g| format!("{} · {}", g.label, g.devices.len()));
    col()
        .key("sidebar-content")
        .w_full()
        .h_full()
        .child(
            crate::panes::sidebar_bar(leading)
                .child(text(title).key("group-title").font(type_::LABEL).color(t.text_secondary).truncate().min_w(0.0)),
        )
        .child(col().w_full().child(rows).scroll(ScrollSpec { stick_bottom: false }).shrink().grow(1.0).min_h(0.0))
        .child(crate::view::sidebar_bottom(s, t))
}

/// The tabbed window: the strip over the panes, whose list holds the open tab.
#[allow(clippy::too_many_arguments)]
pub fn window(s: &State, t: Theme, clock: Option<f32>, leading: f32, reduce_motion: bool, stage: El, panel: El, cx: &mut Cx<State>) -> El {
    let strip_w = cx.layout_with("group-tabs", |r| r[2].floor());
    let tabs = tabs(s);
    let open = open_index(s, &tabs);
    let fit = fit(&tabs, open, strip_w, ends(leading));
    let list = group_list(s, open.map(|i| &tabs[i]), t, clock, leading);
    let panes = crate::panes::layout(s, t, leading, reduce_motion, list, stage, panel);
    col()
        .key("tabbed-window")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(strip(s, &tabs, &fit, open, t, leading))
        .child(panes.grow(1.0).min_h(0.0))
        .children(menus(s, &tabs, &fit, open, t))
}

/// A menu over the window, anchored under `anchor`.
fn menu(key: &str, anchor: &str, t: Theme, close: fn(&mut State)) -> El {
    col()
        .key(key.to_owned())
        .role("menu")
        .anchored(anchor.to_owned(), rune::Side::Bottom, rune::Align::Start, 4.0)
        .modal(true, close)
        .min_w(200.0)
        .padding(4.0)
        .gap(2.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, Color::BLACK.alpha(0.45))
}

fn item(key: String, label: String, checked: bool, t: Theme) -> El {
    row()
        .key(key)
        .role("menuitem")
        .label(label.clone())
        .checked(checked)
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .hover(t.hover)
        .child(text(label).font(type_::LABEL).color(t.text).grow(1.0))
}

/// The More menu (the tabs that didn't fit, each with its count, the open one checked) and a
/// group's menu (Rename, Delete Group), while open.
fn menus(s: &State, tabs: &[Tab], fit: &Fit, open_at: Option<usize>, t: Theme) -> Vec<El> {
    let mut out = Vec::new();
    if s.tabs.more && !fit.more.is_empty() {
        let mut m = menu("group-more-menu", "group-tabs-more", t, |s| s.tabs.more = false).label("More tabs");
        for &i in &fit.more {
            let tab = &tabs[i];
            let id = tab.id.clone();
            m = m.child(
                item(format!("group-more:{}", tab.id), tab.label.clone(), open_at == Some(i), t)
                    .child(text(tab.devices.len().to_string()).font(type_::MONO_CAPTION).color(t.text_secondary))
                    .on_press(move |s: &mut State| open(s, &id)),
            );
        }
        out.push(m);
    }
    if let Some(id) = s.tabs.menu.clone().filter(|id| fit.shown.iter().any(|&i| tabs[i].id == *id)) {
        let (rename_id, delete_id) = (id.clone(), id.clone());
        let anchor = format!("group-tab:{id}");
        let m = menu("group-menu", &anchor, t, |s| s.tabs.menu = None)
            .label("Group")
            .child(item("group-menu-rename".into(), "Rename".into(), false, t).on_press(move |s: &mut State| start_rename(s, &rename_id)))
            .child(
                item("group-menu-delete".into(), "Delete Group".into(), false, t)
                    .help("Its devices go back to their runtimes' tabs; no device is deleted")
                    .on_press(move |s: &mut State| delete_group(s, &delete_id)),
            );
        out.push(m);
    }
    out
}

// ----- scenes -----------------------------------------------------------------------------------

/// The demo's booted iPhone among `n` devices, in the tabs layout, with `groups` of the user's.
fn populate(s: &mut State, n: usize, groups: &[(&str, &[&str])]) {
    crate::demo(s);
    let first = s.devices[0].clone();
    s.devices = std::iter::once(first).chain(crate::list::many_devices(n.saturating_sub(1))).collect();
    s.selected = Some("A1".into());
    s.layout = crate::layouts::Layout::Tabs;
    for (name, members) in groups {
        let id = groups::create(&mut s.prefs.current.device_groups, name);
        for m in *members {
            groups::assign(&mut s.prefs.current.device_groups, m, Some(&id));
        }
    }
    s.prefs.current.open_tab = s.prefs.current.device_groups.first().map(|g| g.id.clone());
    s.status = None;
}

/// Two groups: a farm of the booted iPhone and two lanes, and a test run.
const FARM: &[(&str, &[&str])] = &[("Checkout farm", &["A1", "lane-003", "lane-000", "U001"]), ("Nightly run", &["U002", "U004"])];

/// Eight groups, more than the strip holds at 100 devices.
const MANY: &[(&str, &[&str])] = &[
    ("Checkout farm", &["A1", "lane-003", "lane-000"]),
    ("Nightly run", &["U002", "U004"]),
    ("Release 27 smoke", &["U005"]),
    ("Wear pairing", &[]),
    ("Payments project", &["U007", "U008"]),
    ("Accessibility audit", &["U010"]),
    ("Localization pass", &["U011"]),
    ("Perf lab", &["U013"]),
];

fn tabs_5(s: &mut State) {
    populate(s, 5, &[("Checkout farm", &["A1", "lane-000"])]);
}
fn tabs_30(s: &mut State) {
    populate(s, 30, FARM);
}
fn tabs_100(s: &mut State) {
    populate(s, 100, MANY);
}
/// The open tab is the last group, which the strip only shows by sending others to More.
fn tabs_overflow(s: &mut State) {
    populate(s, 100, MANY);
    s.prefs.current.open_tab = s.prefs.current.device_groups.last().map(|g| g.id.clone());
}
fn tabs_more(s: &mut State) {
    tabs_100(s);
    s.tabs.more = true;
}
fn tabs_booted(s: &mut State) {
    populate(s, 30, FARM);
    s.prefs.current.tabs_booted = true;
}
fn tabs_menu(s: &mut State) {
    populate(s, 30, FARM);
    s.tabs.menu = s.prefs.current.device_groups.first().map(|g| g.id.clone());
}
fn tabs_light(s: &mut State) {
    populate(s, 30, FARM);
    s.dark = false;
}
/// The Tooling page in the stage's place, its entry in the list's bottom group: not a tab.
fn tabs_tooling(s: &mut State) {
    populate(s, 30, FARM);
    s.layouts.page = Some(crate::sidebar::PaneId::Tooling);
}

/// `tabs-<what>`: the tabs layout at 5, 30 and 100 devices, overflowing, its menus, the Booted
/// filter, light, and the host's Tooling page.
pub static SCENES: [Scene; 9] = [
    ("tabs-5", tabs_5),
    ("tabs-30", tabs_30),
    ("tabs-100", tabs_100),
    ("tabs-overflow", tabs_overflow),
    ("tabs-more", tabs_more),
    ("tabs-booted", tabs_booted),
    ("tabs-menu", tabs_menu),
    ("tabs-light", tabs_light),
    ("tabs-tooling", tabs_tooling),
];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn window_at(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::admission::view, size, Env::new(true, 2.0));
        rt.on_key = Some(crate::on_key);
        settle(&mut rt);
        rt
    }

    fn window(scene: fn(&mut State)) -> Runtime<State> {
        window_at(scene, (1340.0, 870.0))
    }

    fn rect(rt: &Runtime<State>, key: &str) -> Option<[f32; 4]> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).map(|e| e.rect)
    }

    fn center(rt: &Runtime<State>, key: &str) -> (f32, f32) {
        let r = rect(rt, key).unwrap_or_else(|| panic!("{key} on screen"));
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = center(rt, key);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn drag_to(rt: &mut Runtime<State>, from: &str, to: &str) {
        let ((x0, y0), (x1, y1)) = (center(rt, from), center(rt, to));
        rt.pointer_down(x0, y0);
        for i in 1..=8 {
            let f = i as f32 / 8.0;
            rt.pointer_move(x0 + (x1 - x0) * f, y0 + (y1 - y0) * f);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_up(x1, y1);
        settle(rt);
    }

    fn group_of(rt: &Runtime<State>, udid: &str) -> Option<String> {
        groups::group_of(&rt.state.prefs.current.device_groups, udid).map(|g| g.name.clone())
    }

    fn row(udid: &str) -> String {
        crate::view::row_key("device-row", udid)
    }

    const IOS_26: &str = "group-tab:runtime:com.apple.CoreSimulator.SimRuntime.iOS-26-5";

    /// #1352: at 5, 30 and 100 devices the strip, the open group's list, the stage, the Booted
    /// filter, `+` and the layout's switch are there, and no tab is Booted.
    #[test]
    fn the_tabs_layout_renders_at_5_30_and_100_devices() {
        for (n, scene) in [(5, tabs_5 as fn(&mut State)), (30, tabs_30), (100, tabs_100)] {
            let rt = window(scene);
            for key in
                ["tabbed-window", "group-tabs", "group-rows", "stage", "tabs-booted", "group-new", "layout-switch", "group-tab:group:1"]
            {
                assert!(rect(&rt, key).is_some(), "{n}: {key}");
            }
            assert!(rect(&rt, "group-tab:booted").is_none(), "{n}: Booted is a filter, not a tab");
            assert!(rect(&rt, &row("A1")).is_some(), "{n}: the open group lists its devices");
            let tabs = tabs(&rt.state);
            assert_eq!(tabs.iter().map(|t| t.devices.len()).sum::<usize>(), n, "{n}: every device in exactly one tab");
            assert_eq!(tabs[0].label, "Checkout farm", "{n}: the user's groups first");
        }
    }

    /// The strip sits past the traffic lights and moves the window from its blank part (#1266).
    #[test]
    fn the_strip_clears_the_traffic_lights_and_drags() {
        let mut s = crate::init();
        tabs_30(&mut s);
        let mut rt = Runtime::new(s, crate::admission::view, (1340.0, 870.0), Env::new(true, 2.0));
        rt.set_titlebar_inset(crate::panes::CHROME.titlebar_inset());
        settle(&mut rt);
        let lights = crate::panes::CHROME.titlebar_inset();
        let first = rect(&rt, "group-tab:group:1").expect("the first tab");
        assert!(first[0] >= lights, "the first tab starts past the traffic lights: {first:?} vs {lights}");
        crate::panes::assert_top_area_moves_window(&mut rt, "group-tabs");
    }

    /// #2017: the strip on each host, as its window reports its frame: the first tab past the
    /// traffic lights on macOS, past the app icon on Windows and at the edge on Linux, the layout's switch 12 pt from the right
    /// edge on macOS and Linux and before the caption buttons on Windows (every button in the band
    /// ends before them), the blank part moving the window where simee draws the band.
    #[test]
    fn the_strip_clears_each_hosts_window_controls() {
        use crate::host_terms::Host;
        use crate::window_frame::{assert_band_on, band_leading_on, report, trailing_on};
        let size = (1340.0, 870.0);
        for h in [Host::Macos, Host::Windows, Host::Linux] {
            let _h = crate::shortcut_label::as_host(h);
            let mut s = crate::init();
            tabs_30(&mut s);
            let mut rt = Runtime::new(s, crate::admission::view, size, Env::new(true, 2.0));
            report(&mut rt, h);
            settle(&mut rt);
            let first = rect(&rt, "group-tab:group:1").expect("the first tab");
            assert!((first[0] - (band_leading_on(h) + 12.0)).abs() < 0.5, "{h:?}: the first tab: {first:?}");
            let switch = rect(&rt, "layout-switch").expect("the layout's switch");
            let end = size.0 - 12.0 - trailing_on(h);
            assert!((switch[0] + switch[2] - end).abs() < 0.5, "{h:?}: the switch ends at {end}: {switch:?}");
            assert_band_on(&mut rt, h, size.0, "group-tabs");
        }
    }

    /// A booted device is listed once, in its group; the filter keeps each tab's booted devices.
    #[test]
    fn booted_is_a_filter_over_the_tabs() {
        let mut rt = window(tabs_30);
        let all = tabs(&rt.state);
        press(&mut rt, "tabs-booted");
        assert!(rt.state.prefs.current.tabs_booted);
        let up = tabs(&rt.state);
        for t in &up {
            assert!(t.devices.iter().all(|&i| crate::list::up(&rt.state, &rt.state.devices[i])), "{}: only devices that are up", t.id);
        }
        let booted = rt.state.devices.iter().filter(|d| crate::list::up(&rt.state, d)).count();
        assert_eq!(up.iter().map(|t| t.devices.len()).sum::<usize>(), booted);
        assert!(up.len() <= all.len());
        assert!(up.iter().any(|t| t.id == "group:2"), "a group stays to drop into, empty or not");
        press(&mut rt, "tabs-booted");
        assert!(!rt.state.prefs.current.tabs_booted);
    }

    /// At 100 devices the groups and runtimes overflow into More, the open tab stays in the strip,
    /// and a pick in More opens its tab there.
    #[test]
    fn tabs_that_dont_fit_go_to_more_and_the_open_one_stays() {
        let mut rt = window(tabs_overflow);
        let last = rt.state.prefs.current.device_groups.last().unwrap().id.clone();
        assert!(rect(&rt, "group-tabs-more").is_some(), "a More button");
        assert!(rect(&rt, &format!("group-tab:{last}")).is_some(), "the open tab is in the strip");
        let shown = shown(&rt.state);
        let all = tabs(&rt.state);
        assert!(shown.len() < all.len());
        let hidden: Vec<String> = all.iter().map(|t| t.id.clone()).filter(|id| !shown.contains(id)).collect();
        for id in &hidden {
            assert!(rect(&rt, &format!("group-tab:{id}")).is_none(), "{id} is in More, not the strip");
        }
        let strip = rect(&rt, "group-tabs").unwrap();
        let more = rect(&rt, "group-tabs-more").unwrap();
        assert!(more[0] + more[2] <= strip[0] + strip[2], "More is inside the strip");
        press(&mut rt, "group-tabs-more");
        assert!(rect(&rt, "group-more-menu").is_some());
        let pick = &hidden[0];
        assert!(rect(&rt, &format!("group-more:{pick}")).is_some());
        press(&mut rt, &format!("group-more:{pick}"));
        assert_eq!(rt.state.prefs.current.open_tab.as_deref(), Some(pick.as_str()));
        assert!(!rt.state.tabs.more, "a pick closes the menu");
        assert!(rect(&rt, &format!("group-tab:{pick}")).is_some(), "the picked tab is in the strip");
    }

    /// A narrow window overflows even at 30 devices; a wide one shows every tab.
    #[test]
    fn the_strip_overflows_by_its_width() {
        let rt = window_at(tabs_30, (900.0, 870.0));
        assert!(rect(&rt, "group-tabs-more").is_some(), "900 points: More");
        let rt = window_at(tabs_5, (1340.0, 870.0));
        assert!(rect(&rt, "group-tabs-more").is_none(), "5 devices: every tab fits");
    }

    /// A device row dragged onto a group's tab moves into it; onto its own runtime's tab, back out;
    /// onto another runtime's, nothing.
    #[test]
    fn a_device_dragged_onto_a_tab_moves_between_groups() {
        let mut rt = window(tabs_30);
        assert_eq!(group_of(&rt, "U001").as_deref(), Some("Checkout farm"));
        drag_to(&mut rt, &row("U001"), "group-tab:group:2");
        assert_eq!(group_of(&rt, "U001").as_deref(), Some("Nightly run"));
        assert!(rt.state.status.as_deref().is_some_and(|m| m.contains("Nightly run")), "{:?}", rt.state.status);
        assert!(rect(&rt, &row("U001")).is_none(), "it left the open tab");
        press(&mut rt, "group-tab:group:2");
        let other = rt.state.prefs.current.device_groups.iter().find(|g| g.id == "group:2").unwrap().clone();
        assert!(other.devices.contains(&"U001".to_owned()));
        // Another runtime's tab doesn't take it.
        let android = rect(&rt, "group-tab:runtime:system-images;android-36;google_apis;arm64-v8a")
            .map(|_| "group-tab:runtime:system-images;android-36;google_apis;arm64-v8a");
        if let Some(android) = android {
            drag_to(&mut rt, &row("U001"), android);
            assert_eq!(group_of(&rt, "U001").as_deref(), Some("Nightly run"));
        }
        drag_to(&mut rt, &row("U001"), IOS_26);
        assert_eq!(group_of(&rt, "U001"), None, "back in its runtime's tab");
        assert!(
            tabs(&rt.state)
                .iter()
                .any(|t| t.id == IOS_26.trim_start_matches("group-tab:") && t.devices.iter().any(|&i| rt.state.devices[i].udid == "U001"))
        );
    }

    /// `+` makes a group, opens it and names it from the field; its menu renames and deletes it,
    /// and a deleted group's devices go back to their runtimes.
    #[test]
    fn groups_are_made_renamed_and_deleted_in_the_strip() {
        let mut rt = window(tabs_30);
        press(&mut rt, "group-new");
        let id = rt.state.prefs.current.device_groups.last().unwrap().id.clone();
        assert_eq!(rt.state.prefs.current.open_tab.as_deref(), Some(id.as_str()));
        assert!(rect(&rt, RENAME_KEY).is_some(), "the name field");
        assert!(rect(&rt, "group-empty").is_some(), "a new group says how to fill it");
        rt.key(KeyEvent::from(Key::Text("Lab".into())));
        rt.key(KeyEvent::from(Key::Enter));
        settle(&mut rt);
        assert_eq!(rt.state.prefs.current.device_groups.last().unwrap().name, "Lab");
        assert!(rect(&rt, RENAME_KEY).is_none());
        // The farm's menu: Rename, Delete Group.
        let (x, y) = center(&rt, "group-tab:group:1");
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(&mut rt);
        assert!(rect(&rt, "group-menu-rename").is_some() && rect(&rt, "group-menu-delete").is_some());
        press(&mut rt, "group-menu-delete");
        assert!(rt.state.prefs.current.device_groups.iter().all(|g| g.id != "group:1"));
        assert_eq!(group_of(&rt, "A1"), None, "its devices are back in their runtimes' tabs");
        assert!(rt.state.devices.iter().any(|d| d.udid == "A1"), "no device is deleted");
        assert_eq!(tabs(&rt.state).iter().map(|t| t.devices.len()).sum::<usize>(), 30);
    }

    /// Runtime tabs have no menu: only the user's groups can be renamed or deleted.
    #[test]
    fn a_runtime_tab_has_no_menu() {
        let mut rt = window(tabs_30);
        let (x, y) = center(&rt, IOS_26);
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(&mut rt);
        assert!(rect(&rt, "group-menu").is_none());
    }

    /// The host's panes follow #1348: Tooling is a page from the list's bottom group, never an
    /// inspector tab or inside a group's tab.
    #[test]
    fn the_hosts_tooling_is_a_page_not_a_tab() {
        let mut rt = window(tabs_tooling);
        // Five pages fold under a disclosure (Failures, #3495): unfold it to see the entry.
        rt.update(|s, _| s.layouts.pages_open = true);
        settle(&mut rt);
        assert!(rect(&rt, "fleet-page-title").is_some(), "the page in the stage's place");
        assert!(rect(&rt, "tooling-toggle").is_some(), "its entry beside Resources and API");
        assert!(rect(&rt, "sidebar-tab-tooling").is_none(), "no Tooling tab in the inspector");
        assert!(rect(&rt, "group-tab:tooling").is_none());
        assert!(!crate::placement::offered(&rt.state).contains(&crate::sidebar::PaneId::Tooling));
    }

    /// The switch moves between the rail and tabs, and the settings keep it for the next run,
    /// which `SIMEE_LAYOUT` (given to `init_with`) overrides.
    #[test]
    fn the_switch_and_the_settings_choose_the_layout() {
        use crate::layouts::Layout;
        let mut rt = window(crate::demo);
        assert_eq!(rt.state.layout, Layout::Rail);
        press(&mut rt, "layout-switch");
        assert_eq!((rt.state.layout, rt.state.prefs.current.layout.as_str()), (Layout::Tabs, "tabs"));
        assert!(rect(&rt, "group-tabs").is_some());
        press(&mut rt, "layout-switch");
        assert_eq!((rt.state.layout, rt.state.prefs.current.layout.as_str()), (Layout::Rail, "rail"));
        let saved = crate::settings::Settings { layout: "tabs".into(), ..crate::settings::Settings::default() };
        assert_eq!(crate::init_with(crate::settings::Store::memory(saved.clone()), None).layout, Layout::Tabs);
        assert_eq!(crate::init_with(crate::settings::Store::memory(saved), Some(Layout::Grid)).layout, Layout::Grid);
        assert_eq!(crate::init_with(crate::settings::Store::default(), None).layout, Layout::Rail);
    }

    /// Every scene of this file draws its window.
    #[test]
    fn every_tabs_scene_renders() {
        for (name, scene) in SCENES {
            let rt = window(scene);
            assert!(rect(&rt, "tabbed-window").is_some(), "{name}");
        }
        assert!(rect(&window(tabs_more), "group-more-menu").is_some());
        assert!(rect(&window(tabs_menu), "group-menu").is_some());
    }
}
