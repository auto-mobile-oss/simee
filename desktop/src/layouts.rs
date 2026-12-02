//! Prototype window layouts for a host with many devices (#281, #272), behind `SIMEE_LAYOUT`.
//!
//! The default is (a), the rail ([`Layout::Rail`], the owner's pick on #281); `SIMEE_LAYOUT=panes`
//! is the window as it was, with nothing here running. The layouts (docs/design/desktop-layouts.md):
//!
//! - `SIMEE_LAYOUT=rail` (a), the default: the same three panes, and the inspector, when it is closed,
//!   leaves a rail of its panes' icons instead of nothing; a click opens that pane.
//! - `SIMEE_LAYOUT=grid` (b): no list. Every device is a tile in a grid, and the inspector is
//!   a card floating over its right edge, holding the selected device's screen and panes.
//! - `SIMEE_LAYOUT=tabs` (c): a tab per group of devices (Booted, then one per runtime); the
//!   list beside the stage holds only the open tab's devices.
//!
//! Each reuses the window's own pieces (device rows, the stage, the sidebar's panes), so a
//! prototype costs the layout and no more. The headless `layout-<name>-<n>` scenes render each at
//! 5, 30 and 100 devices ([`SCENES`]).

use rune::tok::{self, Theme, radius, type_};
use rune::{Cx, El, ScrollSpec, col, el, row, text};
use sim_core::device::{DeviceInfo, DeviceState};

use crate::panes::{Cause, TITLE_H};
use crate::sidebar::PaneId;
use crate::{Scene, State};

/// Which layout the window has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// The list, stage and inspector as they were before the rail.
    Panes,
    /// (a) The panes, with a rail where the closed inspector was. The default.
    #[default]
    Rail,
    /// (b) A grid of devices and a floating inspector.
    Grid,
    /// (c) A tab per group of devices.
    Tabs,
    /// The panes as ever, with each pane where its scope puts it (#1348, [`crate::placement`]):
    /// the inspector holds the device's panes, and Tooling is a page in the left pane's bottom group.
    Placed,
}

impl Layout {
    /// What `SIMEE_LAYOUT` says (`panes`, `rail`/`a`, `grid`/`b`, `tabs`/`c`); an empty or unknown
    /// name is the default.
    pub fn named(name: &str) -> Layout {
        match name.trim().to_ascii_lowercase().as_str() {
            "panes" => Layout::Panes,
            "grid" | "b" => Layout::Grid,
            "tabs" | "c" => Layout::Tabs,
            "placed" => Layout::Placed,
            _ => Layout::default(),
        }
    }

    /// Its name, as `SIMEE_LAYOUT` and the settings' `layout` take it.
    pub fn id(self) -> &'static str {
        match self {
            Layout::Panes => "panes",
            Layout::Rail => "rail",
            Layout::Grid => "grid",
            Layout::Tabs => "tabs",
            Layout::Placed => "placed",
        }
    }

    /// The layout the window starts with: what `SIMEE_LAYOUT` (`env`) names when it is set and not
    /// empty, else the Settings window's choice (`setting`, empty for the default).
    pub fn chosen(env: Option<&str>, setting: &str) -> Layout {
        match env.filter(|v| !v.trim().is_empty()) {
            Some(v) => Layout::named(v),
            None => Layout::named(setting),
        }
    }

    /// `SIMEE_LAYOUT`, when it is set and not empty: it chooses the layout over the settings. Only
    /// the binary's startup calls this: `init()` doesn't read `SIMEE_LAYOUT`, and `init_with` takes
    /// the layout, so no test sees the host's.
    pub fn env() -> Option<String> {
        std::env::var("SIMEE_LAYOUT").ok().filter(|v| !v.trim().is_empty())
    }
}

/// What the prototypes keep: the grid's inspector card, and the open tab.
#[derive(Clone, Debug)]
pub struct Ui {
    pub card_open: bool,
    /// The open tab's id ([`Group::id`]); the first group when it names none.
    pub tab: Option<String>,
    /// The pane whose page is in the stage's place (`SIMEE_LAYOUT=placed`, #1348).
    pub page: Option<PaneId>,
}

impl Default for Ui {
    fn default() -> Self {
        Ui { card_open: true, tab: None, page: None }
    }
}

/// The rail's width.
pub const RAIL_W: f32 = 48.0;
/// A grid tile's size and the gap between tiles.
pub const TILE_W: f32 = 168.0;
pub const TILE_H: f32 = 76.0;
const GAP: f32 = 8.0;
/// The floating inspector's width.
pub const CARD_W: f32 = 400.0;

// ----- (a) the rail ---------------------------------------------------------------------------

/// The rail of the closed inspector: one button per pane, the selected pane marked.
pub fn rail(s: &State, t: Theme) -> El {
    let selected = crate::sidebar::selected(s);
    let mut r = col().key("tool-rail").w(RAIL_W).min_w(RAIL_W).h_full().pb(8.0).px(10.0).gap(4.0).fill(crate::panes::pane_fill(t));
    // The top area moves the window (on macOS), as every column's does.
    r = r.child(crate::panes::drag_band(row().key("rail-drag-band").w_full().h(TITLE_H).min_h(TITLE_H)));
    for pane in PaneId::ALL {
        let b = crate::debug::icon_button(format!("rail-{}", pane.id()), pane.icon(), pane.name(), false, t, move |s: &mut State| {
            crate::sidebar::select(s, pane, Cause::Button)
        });
        r = r.child(if pane == selected { b.fill(tok::accent(0, true)) } else { b });
    }
    r
}

// ----- (b) the grid ---------------------------------------------------------------------------

/// One device's tile: its mark, name, runtime and state; a click selects it (⌥ is not needed:
/// a tile never boots, the inspector's Boot does).
fn tile(s: &State, i: usize, t: Theme, clock: Option<f32>) -> El {
    let d = &s.devices[i];
    let selected = s.selected.as_deref() == Some(d.udid.as_str());
    let sel = crate::view::selection(t, s.dark);
    let udid = d.udid.clone();
    let up = crate::list::up(s, d);
    let state = match d.state {
        DeviceState::Booted => "Booted",
        DeviceState::Booting => "Booting",
        _ if up => "Booting",
        _ => "Off",
    };
    let mark = crate::mark::toned(
        crate::mark::for_device(d.state),
        clock.filter(|_| crate::mark::moves(d.state)),
        Some(crate::mark::tone(d.platform)),
        16.0,
    );
    let mut b = col()
        .key(crate::view::row_key("device-tile", &d.udid))
        .role("button")
        .label(crate::list::display_name(d))
        .w(TILE_W)
        .h(TILE_H)
        .padding(10.0)
        .gap(3.0)
        .radius(radius::MD)
        .fill(if selected { sel.fill } else { crate::panes::pane_fill(t) })
        .on_press(move |s: &mut State| crate::list::activate(s, &udid, true))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(mark)
                .child(text(crate::list::display_name(d)).font(type_::LABEL).color(t.text).truncate().min_w(0.0).grow(1.0)),
        )
        .child(text(crate::view::runtime_label(&d.runtime_id)).font(type_::MONO_CAPTION).color(t.text_secondary).truncate())
        .child(
            text(format!("{} · {state}", d.sub_platform.map_or_else(|| d.platform.label(), |p| p.label())))
                .font(type_::MONO_CAPTION)
                .color(t.text_secondary)
                .truncate(),
        );
    if selected {
        b = b.border(1.5, sel.bar);
    }
    b
}

/// How many tiles a row of `width` points holds.
fn columns(width: f32) -> usize {
    (((width - 2.0 * 16.0 + GAP) / (TILE_W + GAP)) as usize).max(1)
}

/// The grid window: the tiles under a top area with the device count and the inspector's
/// toggle, and the inspector as a card over the right edge.
pub fn grid(s: &State, t: Theme, clock: Option<f32>, leading: f32, cx: &mut Cx<State>) -> El {
    let width = cx.layout_with("device-grid", |r| r[2].floor()).unwrap_or(1000.0);
    // The card floats over the right edge: the tiles keep clear of it.
    let clear = if s.layouts.card_open { CARD_W + 12.0 } else { 0.0 };
    let per_row = columns(width - clear);
    let booted = s.devices.iter().filter(|d| d.state == DeviceState::Booted).count();
    let toggle = row()
        .key("grid-inspector-toggle")
        .role("button")
        .label("Inspector")
        .checked(s.layouts.card_open)
        .h(28.0)
        .px(10.0)
        .center_y()
        .radius(radius::SM)
        .fill(if s.layouts.card_open { tok::accent(0, true) } else { t.control_off })
        .on_press(|s: &mut State| s.layouts.card_open = !s.layouts.card_open)
        .child(text("Inspector").font(type_::LABEL).color(t.text));
    let bar = crate::panes::drag_band(
        row().key("grid-bar").w_full().h(TITLE_H).min_h(TITLE_H).pl(leading.max(0.0) + 16.0).pr(16.0).gap(12.0).center_y(),
    )
    .child(text("Devices").font(type_::TITLE).color(t.text))
    .child(
        text(format!("{} devices · {booted} booted", s.devices.len())).key("grid-count").font(type_::MONO_CAPTION).color(t.text_secondary),
    )
    .child(el().grow(1.0))
    .child(toggle);
    let order = crate::list::order(s);
    let mut tiles = col().key("grid-tiles").w_full().px(16.0).pt(4.0).pb(16.0).gap(GAP);
    for chunk in order.chunks(per_row) {
        let mut r = row().gap(GAP);
        for &i in chunk {
            r = r.child(tile(s, i, t, clock));
        }
        tiles = tiles.child(r);
    }
    let body = col()
        .key("device-grid")
        .w_full()
        .pr(clear)
        .grow(1.0)
        .min_w(0.0)
        .child(bar)
        .child(col().w_full().child(tiles).scroll(ScrollSpec { stick_bottom: false }).shrink().grow(1.0).min_h(0.0));
    let mut root = row().key("window").w_full().h_full().fill(t.bg).child(body);
    if s.layouts.card_open {
        root = root.child(card(s, t));
    }
    root
}

/// The floating inspector: the selected device's screen over its panes, a card with a shadow,
/// pinned inside the window's right edge.
fn card(s: &State, t: Theme) -> El {
    let panel = crate::sidebar::panel(s, t, Some(CARD_W));
    let mut c = col()
        .key("floating-inspector")
        .w(CARD_W)
        .radius(radius::LG)
        .clip_rounded(radius::LG)
        .fill(crate::panes::pane_fill(t))
        .border(1.0, t.text_secondary.alpha(0.25))
        .shadow(6.0, 24.0, rune::Color::BLACK.alpha(0.4))
        .pin(None, Some(TITLE_H), Some(12.0), Some(12.0));
    if s.showing_screen() {
        c = c.child(col().key("card-screen").w_full().h(300.0).padding(8.0).child(crate::view::screen(s)));
    }
    c.child(panel)
}

// ----- (c) tabs per group ---------------------------------------------------------------------

/// A group of devices, a tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub id: String,
    pub label: String,
    pub devices: Vec<usize>,
}

/// The groups: "Booted" when anything runs, then one per runtime, the most devices first.
pub fn groups(s: &State) -> Vec<Group> {
    let mut out = Vec::new();
    let up: Vec<usize> = (0..s.devices.len()).filter(|&i| crate::list::up(s, &s.devices[i])).collect();
    if !up.is_empty() {
        out.push(Group { id: "booted".into(), label: "Booted".into(), devices: up });
    }
    let mut by_runtime: Vec<Group> = Vec::new();
    for i in crate::list::order(s) {
        let d: &DeviceInfo = &s.devices[i];
        match by_runtime.iter_mut().find(|g| g.id == d.runtime_id) {
            Some(g) => g.devices.push(i),
            None => by_runtime.push(Group { id: d.runtime_id.clone(), label: crate::view::runtime_label(&d.runtime_id), devices: vec![i] }),
        }
    }
    by_runtime.sort_by(|a, b| b.devices.len().cmp(&a.devices.len()).then_with(|| a.label.cmp(&b.label)));
    out.extend(by_runtime);
    out
}

/// The tab that is open: the chosen one, else the first.
pub fn open_tab<'a>(s: &State, groups: &'a [Group]) -> Option<&'a Group> {
    s.layouts.tab.as_deref().and_then(|id| groups.iter().find(|g| g.id == id)).or(groups.first())
}

fn tab_strip(s: &State, groups: &[Group], t: Theme, leading: f32) -> El {
    let open = open_tab(s, groups).map(|g| g.id.clone());
    // A top area like the panes' (`panes::TITLE_H`): past the traffic lights, and blank parts move the window.
    let strip =
        row().key("group-tabs").w_full().h(TITLE_H).min_h(TITLE_H).pl(leading.max(0.0) + 12.0).pr(12.0).gap(4.0).center_y().fill(t.bg);
    let mut strip = crate::panes::drag_band(strip);
    for g in groups {
        let on = open.as_deref() == Some(g.id.as_str());
        let id = g.id.clone();
        strip = strip.child(
            row()
                .key(format!("group-tab:{}", g.id))
                .role("tab")
                .label(g.label.clone())
                .checked(on)
                .h(26.0)
                .px(10.0)
                .gap(6.0)
                .center_y()
                .radius(radius::SM)
                .fill(if on { crate::panes::pane_fill(t) } else { t.bg })
                .on_press(move |s: &mut State| s.layouts.tab = Some(id.clone()))
                .child(text(g.label.clone()).font(type_::LABEL).color(if on { t.text } else { t.text_secondary }))
                .child(text(g.devices.len().to_string()).font(type_::MONO_CAPTION).color(t.text_secondary)),
        );
    }
    strip
}

/// The list beside the stage: the open tab's devices only.
fn group_list(s: &State, group: Option<&Group>, t: Theme, clock: Option<f32>, leading: f32) -> El {
    let mut rows = col().key("group-rows").w_full().px(8.0).gap(2.0);
    for &i in group.map_or(&[][..], |g| &g.devices) {
        rows = rows.child(crate::view::device_row(s, i, false, t, clock));
    }
    let title = group.map_or("No devices".to_owned(), |g| format!("{} · {}", g.label, g.devices.len()));
    col()
        .key("sidebar-content")
        .w_full()
        .h_full()
        .child(
            crate::panes::sidebar_bar(leading)
                .child(text(title).key("group-title").font(type_::LABEL).color(t.text_secondary).truncate().min_w(0.0)),
        )
        .child(col().w_full().child(rows).scroll(ScrollSpec { stick_bottom: false }).shrink().grow(1.0).min_h(0.0))
}

/// The tabbed window: the tab strip over today's panes, whose list holds the open tab.
pub fn tabs(s: &State, t: Theme, clock: Option<f32>, leading: f32, reduce_motion: bool, stage: El, panel: El) -> El {
    let groups = groups(s);
    let list = group_list(s, open_tab(s, &groups), t, clock, leading);
    let panes = crate::panes::layout(s, t, leading, reduce_motion, list, stage, panel);
    col().key("tabbed-window").w_full().h_full().fill(t.bg).child(tab_strip(s, &groups, t, leading)).child(panes.grow(1.0).min_h(0.0))
}

// ----- scenes ---------------------------------------------------------------------------------

/// The demo's booted, selected iPhone and its screen, among `n` devices in all.
fn populate(s: &mut State, layout: Layout, n: usize) {
    crate::demo(s);
    let first = s.devices[0].clone();
    s.devices = std::iter::once(first).chain(crate::list::many_devices(n.saturating_sub(1))).collect();
    s.selected = Some("A1".into());
    s.layout = layout;
    // The rail is what the closed inspector leaves.
    s.prefs.current.inspector.visible = layout != Layout::Rail;
    s.status = None;
}

macro_rules! layout_scenes {
    ($($name:literal, $layout:expr, $n:literal, $f:ident;)*) => {
        $(fn $f(s: &mut State) { populate(s, $layout, $n); })*
        /// `layout-<name>-<devices>`: each layout at each count, and today's panes for reference.
        pub static SCENES: [Scene; 12] = [$(($name, $f)),*];
    };
}

layout_scenes! {
    "layout-panes-5", Layout::Panes, 5, panes_5;
    "layout-panes-30", Layout::Panes, 30, panes_30;
    "layout-panes-100", Layout::Panes, 100, panes_100;
    "layout-rail-5", Layout::Rail, 5, rail_5;
    "layout-rail-30", Layout::Rail, 30, rail_30;
    "layout-rail-100", Layout::Rail, 100, rail_100;
    "layout-grid-5", Layout::Grid, 5, grid_5;
    "layout-grid-30", Layout::Grid, 30, grid_30;
    "layout-grid-100", Layout::Grid, 100, grid_100;
    "layout-tabs-5", Layout::Tabs, 5, tabs_5;
    "layout-tabs-30", Layout::Tabs, 30, tabs_30;
    "layout-tabs-100", Layout::Tabs, 100, tabs_100;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn names_pick_layouts() {
        assert_eq!(Layout::named("rail"), Layout::Rail);
        assert_eq!(Layout::named(" B "), Layout::Grid);
        assert_eq!(Layout::named("tabs"), Layout::Tabs);
        assert_eq!(Layout::named("panes"), Layout::Panes);
        assert_eq!(Layout::named("a"), Layout::Rail);
        assert_eq!(Layout::named("grid"), Layout::Grid);
        assert_eq!(Layout::named("c"), Layout::Tabs);
        assert_eq!(Layout::named("placed"), Layout::Placed);
        assert_eq!(Layout::named(""), Layout::Rail);
        assert_eq!(Layout::named("nonsense"), Layout::Rail);
    }

    /// #1251 item 6: with no `SIMEE_LAYOUT` the window is the rail layout.
    #[test]
    fn no_flag_is_the_rail() {
        assert_eq!(Layout::default(), Layout::Rail);
        assert_eq!(crate::init().layout, Layout::Rail);
    }

    /// #1251 item 7: `init()` ignores the host's `SIMEE_LAYOUT`. Re-runs `no_flag_is_the_rail` in a
    /// child process whose environment says `grid`, so the test never sets the environment itself.
    #[test]
    fn init_ignores_simee_layout() {
        let exe = std::env::current_exe().expect("the test binary");
        let out = std::process::Command::new(exe)
            .args(["--exact", "layouts::tests::no_flag_is_the_rail", "--test-threads=1"])
            .env("SIMEE_LAYOUT", "grid")
            .output()
            .expect("run the child");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "init() followed SIMEE_LAYOUT: {text}");
    }

    /// The rail's top area clears the traffic lights and moves the window from its blank part.
    #[test]
    fn the_rail_top_drags_the_window() {
        let mut s = crate::init();
        populate(&mut s, Layout::Rail, 4);
        s.prefs.current.inspector.visible = false;
        let mut rt = Runtime::new(s, crate::admission::view, (1340.0, 870.0), Env::new(true, 2.0));
        rt.set_titlebar_inset(crate::panes::CHROME.titlebar_inset());
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("tool-rail").is_some());
        crate::panes::assert_top_area_moves_window(&mut rt, "rail-drag-band");
    }

    /// The tab strip sits past the traffic lights and moves the window from its blank part.
    #[test]
    fn the_tab_strip_clears_the_traffic_lights_and_drags() {
        let mut s = crate::init();
        populate(&mut s, Layout::Tabs, 30);
        let mut rt = Runtime::new(s, crate::admission::view, (1340.0, 870.0), Env::new(true, 2.0));
        rt.set_titlebar_inset(crate::panes::CHROME.titlebar_inset());
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        let lights = crate::panes::CHROME.titlebar_inset();
        let tab = rt.elements().iter().find(|e| e.key.as_deref() == Some("group-tab:booted")).map(|e| e.rect).expect("the first tab");
        assert!(tab[0] >= lights, "the first tab starts past the traffic lights: {tab:?} vs {lights}");
        crate::panes::assert_top_area_moves_window(&mut rt, "group-tabs");
    }

    fn window(scene: Scene) -> Runtime<State> {
        let mut s = crate::init();
        scene.1(&mut s);
        let mut rt = Runtime::new(s, crate::admission::view, (1340.0, 870.0), Env::new(true, 2.0));
        rt.on_key = Some(crate::on_key);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    /// Every layout renders at every count, with the parts it is made of.
    #[test]
    fn each_layout_renders_at_each_count() {
        for scene in SCENES.iter() {
            let rt = window(*scene);
            let name = scene.0;
            assert!(rt.find("window").is_some() || rt.find("tabbed-window").is_some(), "{name}: a window");
            assert!(rt.find("stage").is_some() || name.contains("grid"), "{name}: the stage");
            if name.contains("-rail-") {
                assert!(rt.find("tool-rail").is_some(), "{name}: the rail");
            }
            if name.contains("-grid-") {
                assert!(rt.find("device-grid").is_some() && rt.find("floating-inspector").is_some(), "{name}: grid and card");
                assert!(rt.find("device-tile:A1").is_some(), "{name}: the selected tile");
            }
            if name.contains("-tabs-") {
                assert!(rt.find("group-tabs").is_some() && rt.find("group-tab:booted").is_some(), "{name}: tabs");
            }
        }
    }

    /// The default layout is untouched: no rail, grid or tabs.
    #[test]
    fn the_default_layout_has_no_prototype_parts() {
        let rt = window(SCENES[2]);
        for key in ["tool-rail", "device-grid", "group-tabs"] {
            assert!(rt.find(key).is_none(), "{key}");
        }
        assert!(rt.find("stage").is_some());
    }

    #[test]
    fn groups_put_booted_first_then_runtimes_by_size() {
        let mut s = crate::init();
        populate(&mut s, Layout::Tabs, 30);
        let g = groups(&s);
        assert_eq!(g[0].id, "booted");
        assert!(g[1..].windows(2).all(|w| w[0].devices.len() >= w[1].devices.len()));
        let total: usize = g[1..].iter().map(|g| g.devices.len()).sum();
        assert_eq!(total, 30, "every device is in one runtime tab");
    }
}
