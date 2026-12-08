//! Prototype window layouts for a host with many devices (#281, #272), behind `SIMEE_LAYOUT`.
//!
//! The default is (a), the rail ([`Layout::Rail`], the owner's pick on #281); `SIMEE_LAYOUT=panes`
//! is the window as it was, with nothing here running. The layouts (docs/design/desktop-layouts.md):
//!
//! - `SIMEE_LAYOUT=rail` (a), the default: the same three panes, and the inspector, when it is closed,
//!   leaves a rail of its panes' icons instead of nothing; a click opens that pane.
//! - `SIMEE_LAYOUT=grid` (b): no list. Every device is a tile in a grid showing its last frame at
//!   low resolution ([`crate::thumbs`], #1351), and the inspector is a card floating over its right
//!   edge, holding the selected device's screen and panes. Double-click opens a device in the rail.
//! - `SIMEE_LAYOUT=tabs` (c), a supported layout (#1352, [`crate::tabs`]): a tab per group of
//!   devices (the user's groups, then one per runtime); the list beside the stage holds only the
//!   open tab's devices.
//!
//! Rail and Tabs are the supported layouts: the View menu's Tabs Layout (⌘⌥T) and the left
//! pane's switch move between them, and the settings keep the choice ([`choose`]).
//!
//! Each reuses the window's own pieces (device rows, the stage, the sidebar's panes), so a
//! prototype costs the layout and no more. The headless `layout-<name>-<n>` scenes render each at
//! 5, 30 and 100 devices ([`SCENES`]).

use rune::tok::{self, Theme, radius, type_};
use rune::{Cx, El, GrowthSpec, ScrollPos, ScrollSpec, col, el, row, text};
use sim_core::device::DeviceState;

use crate::panes::{Cause, title_h};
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

    /// `SIMEE_LAYOUT`, when it is set and not empty: it chooses the layout over the settings. Only
    /// the binary's startup calls this: `init()` doesn't read `SIMEE_LAYOUT`, and `init_with` takes
    /// the layout, so no test sees the host's.
    pub fn env() -> Option<String> {
        std::env::var("SIMEE_LAYOUT").ok().filter(|v| !v.trim().is_empty())
    }

    /// The layout `SIMEE_LAYOUT` names, if it is set ([`Layout::env`]; startup only, likewise).
    pub fn from_env() -> Option<Layout> {
        Layout::env().map(|v| Layout::named(&v))
    }

    /// The layout the settings keep (`Settings::layout`): only the supported ones, Rail and Tabs;
    /// anything else is the rail.
    pub fn saved(name: &str) -> Layout {
        if name == "tabs" { Layout::Tabs } else { Layout::Rail }
    }
}

/// Switches the window to `layout` and, for a supported one (Rail, Tabs), keeps it in the
/// settings.
pub fn choose(s: &mut State, layout: Layout) {
    s.layout = layout;
    match layout {
        Layout::Rail => s.prefs.current.layout = "rail".into(),
        Layout::Tabs => s.prefs.current.layout = "tabs".into(),
        _ => {}
    }
    // A page belongs to the layouts that have them.
    if layout == Layout::Grid {
        s.layouts.page = None;
    }
}

/// The View menu's Tabs Layout and the left pane's switch: tabs, or back to the rail.
pub fn toggle_tabs(s: &mut State) {
    choose(s, if s.layout == Layout::Tabs { Layout::Rail } else { Layout::Tabs });
}

/// What the prototypes keep: the grid's inspector card (the tabs layout's is [`crate::tabs::Ui`]).
#[derive(Clone, Debug)]
pub struct Ui {
    pub card_open: bool,
    /// The pane whose page is in the stage's place (`SIMEE_LAYOUT=placed`, #1348).
    pub page: Option<PaneId>,
    /// The left pane's folded pages are shown ([`crate::placement::folds`], #1372).
    pub pages_open: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Ui { card_open: true, page: None, pages_open: false }
    }
}

/// The rail's width.
pub const RAIL_W: f32 = 48.0;
/// A grid tile's size and the gap between tiles.
pub const TILE_W: f32 = 168.0;
pub const TILE_H: f32 = 288.0;
const GAP: f32 = 8.0;
/// A row of tiles, with the gap under it.
pub const ROW_H: f32 = TILE_H + GAP;
/// The box a tile's thumbnail fits in.
const THUMB_H: f32 = 200.0;
/// The floating inspector's width.
pub const CARD_W: f32 = 400.0;
/// What the card's tab bar has to lay its tabs out in: the card less the panel's padding on both
/// sides (the border is drawn over the edge and takes no room), the width the … menu reads back
/// from the laid-out bar. Planned for the whole card, the last tab ran past the bar's right edge
/// and was clipped (#1553).
pub const CARD_TABS_W: f32 = CARD_W - 2.0 * crate::sidebar::PAD;

// ----- (a) the rail ---------------------------------------------------------------------------

/// The rail of the closed inspector: one button per pane, the selected pane marked.
pub fn rail(s: &State, t: Theme) -> El {
    let selected = crate::sidebar::selected(s);
    let mut r = col().key("tool-rail").w(RAIL_W).min_w(RAIL_W).h_full().pb(8.0).px(10.0).gap(4.0).fill(crate::panes::pane_fill(t));
    // The top area moves the window (on macOS and Windows), as every column's does; on Windows
    // the caption buttons sit over it, and the rail's buttons start below the band (#2017).
    r = r.child(crate::panes::drag_band(row().key("rail-drag-band").w_full().h(title_h()).min_h(title_h())));
    for pane in PaneId::ALL {
        let b = crate::debug::icon_button(format!("rail-{}", pane.id()), pane.icon(), pane.name(), false, t, move |s: &mut State| {
            crate::sidebar::select(s, pane, Cause::Button)
        });
        r = r.child(if pane == selected { b.fill(tok::accent(0, true)) } else { b });
    }
    r
}

// ----- (b) the grid ---------------------------------------------------------------------------

/// A tile's thumbnail: the device's last frame fitted in its box, or a placeholder that says there
/// is none yet.
fn thumbnail(s: &State, udid: &str, t: Theme) -> El {
    let frame = el().w_full().h(THUMB_H).min_h(THUMB_H).center().radius(radius::SM).fill(t.bg);
    match s.thumbs.tile(udid) {
        Some(tile) => {
            let (w, h) = tile.pixels.size();
            frame.child(
                el().key(crate::view::row_key("device-thumb", udid))
                    .aspect_fit(w as f32 / h.max(1) as f32)
                    .radius(radius::SM)
                    .pixels(&tile.pixels),
            )
        }
        None => frame.child(
            text("no frame yet").key(crate::view::row_key("device-thumb-none", udid)).font(type_::MONO_CAPTION).color(t.text_secondary),
        ),
    }
}

/// One device's tile: its last frame, then its mark, name, runtime, state and the frame's age. A
/// click selects it (⌥ is not needed: a tile never boots, the inspector's Boot does); a double-click
/// opens it in the rail layout.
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
        .on_press({
            let udid = udid.clone();
            move |s: &mut State| crate::list::activate(s, &udid, true)
        })
        .on_double_press(move |s: &mut State| open(s, &udid))
        .child(thumbnail(s, &d.udid, t))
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
        )
        .child(
            text(crate::thumbs::age(s, &d.udid))
                .key(crate::view::row_key("device-age", &d.udid))
                .font(type_::MONO_CAPTION)
                .color(t.text_secondary)
                .truncate(),
        );
    if selected {
        b = b.border(1.5, sel.bar);
    }
    b
}

/// Opens a device from the grid: selected, in the rail layout, with its screen on the stage.
pub fn open(s: &mut State, udid: &str) {
    crate::list::activate(s, udid, true);
    s.layout = Layout::Rail;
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
    // Its right end keeps clear of Windows' caption buttons (#2017; nothing on macOS and Linux),
    // which the open card's room (`clear`, the body's own right padding) may already keep.
    let trailing = (crate::window_frame::trailing() - clear).max(0.0);
    let bar = crate::panes::drag_band(
        row().key("grid-bar").w_full().h(title_h()).min_h(title_h()).pl(leading.max(0.0) + 16.0).pr(16.0 + trailing).gap(12.0).center_y(),
    )
    .child(text("Devices").font(type_::TITLE).color(t.text))
    .child(
        text(format!("{} devices · {booted} booted", s.devices.len())).key("grid-count").font(type_::MONO_CAPTION).color(t.text_secondary),
    )
    .child(el().grow(1.0))
    .child(toggle);
    // The capture worker reads which rows are in view from here (`thumbs::poll`).
    s.thumbs.geometry.lock().unwrap_or_else(std::sync::PoisonError::into_inner).per_row = per_row;
    // Worked out once per view build, not once per row the window mounts.
    let order: std::rc::Rc<[usize]> = crate::list::order(s).into();
    let rows = order.len().div_ceil(per_row);
    // Only the rows in view (and a little past) are built: a few hundred devices cost what a
    // screenful does, and a tile out of view draws no thumbnail.
    let tiles = col().key("grid-tiles").w_full().px(16.0).pt(4.0).pb(16.0).growth(GrowthSpec::default()).virtual_rows(
        rows,
        ROW_H,
        |_: &State, r| std::borrow::Cow::Owned(format!("grid-row-{r}")),
        move |s: &State, r| {
            let mut cells = row().h(ROW_H).gap(GAP);
            for &i in order.iter().skip(r * per_row).take(per_row) {
                cells = cells.child(tile(s, i, t, clock));
            }
            cells
        },
    );
    let geometry = s.thumbs.geometry.clone();
    let viewport = col()
        .key("grid-scroll")
        .w_full()
        .child(tiles)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |at: ScrollPos| {
            let mut g = geometry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (g.offset, g.viewport) = (at.offset[1], at.viewport[1]);
        })
        .shrink()
        .grow(1.0)
        .min_h(0.0);
    let body = col().key("device-grid").w_full().pr(clear).grow(1.0).min_w(0.0).child(bar).child(viewport);
    let mut root = row().key("window").w_full().h_full().fill(t.bg).child(body);
    if s.layouts.card_open {
        // The band over the card, past the bar's end, moves the window too (#2017).
        let band = el().key("grid-card-band").w(clear).h(title_h()).pin(None, Some(0.0), Some(0.0), None);
        root = root.child(crate::panes::drag_band(band)).child(card(s, t));
    }
    root
}

/// The floating inspector: the selected device's screen over its panes, a card with a shadow,
/// pinned inside the window's right edge.
fn card(s: &State, t: Theme) -> El {
    let panel = crate::sidebar::panel(s, t, Some(CARD_TABS_W));
    let mut c = col()
        .key("floating-inspector")
        .w(CARD_W)
        .radius(radius::LG)
        .clip_rounded(radius::LG)
        .fill(crate::panes::pane_fill(t))
        .border(1.0, t.text_secondary.alpha(0.25))
        .shadow(6.0, 24.0, rune::Color::BLACK.alpha(0.4))
        .pin(None, Some(title_h()), Some(12.0), Some(12.0));
    if s.showing_screen() {
        c = c.child(col().key("card-screen").w_full().h(300.0).padding(8.0).child(crate::view::screen(s)));
    }
    c.child(panel)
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
    if layout == Layout::Grid {
        fake_thumbnails(s);
    }
}

/// Stand-in thumbnails for the grid scenes (#1351): a running device's frame is just captured,
/// one that is off was captured minutes to days ago, and every seventh has none yet.
fn fake_thumbnails(s: &mut State) {
    let now = crate::thumbs::now_ms();
    let devices: Vec<(String, bool)> = s.devices.iter().map(|d| (d.udid.clone(), d.state == DeviceState::Booted)).collect();
    for (k, (udid, running)) in devices.into_iter().enumerate() {
        if k % 7 == 5 {
            continue;
        }
        let (w, h) = sim_core::thumbnail::size(1206, 2622, sim_core::thumbnail::LONG_EDGE);
        let ago = if running { 0 } else { [42_000, 9 * 60_000, 5 * 3_600_000, 3 * 86_400_000][k % 4] };
        s.thumbs.put(&udid, w, h, crate::thumbs::fake_frame(k, w, h), now - ago);
    }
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

    /// #1352: the settings keep only the supported layouts; a switch keeps its choice and closes a
    /// page the new layout has no place for.
    #[test]
    fn the_saved_layout_is_rail_or_tabs() {
        assert_eq!(Layout::saved("tabs"), Layout::Tabs);
        for other in ["", "rail", "grid", "placed", "panes", "nonsense"] {
            assert_eq!(Layout::saved(other), Layout::Rail, "{other}");
        }
        let mut s = crate::init();
        toggle_tabs(&mut s);
        assert_eq!((s.layout, s.prefs.current.layout.as_str()), (Layout::Tabs, "tabs"));
        s.layouts.page = Some(PaneId::Tooling);
        toggle_tabs(&mut s);
        // Tooling's page is in every layout with a left pane (#1349), so it stays.
        assert_eq!((s.layout, s.prefs.current.layout.as_str(), s.layouts.page), (Layout::Rail, "rail", Some(PaneId::Tooling)));
        // A prototype isn't saved: the next run opens the last supported one.
        choose(&mut s, Layout::Grid);
        assert_eq!(s.prefs.current.layout, "rail");
        // The grid has no left pane: no page.
        assert_eq!(s.layouts.page, None);
    }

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

    /// #2017: the rail's and the grid's top areas on each host, as its window reports its frame.
    /// macOS and Linux lay out as before (the grid's Inspector toggle 16 pt from the right edge);
    /// on Windows the bars keep clear of the caption buttons (every button in the band ends
    /// before them) and their blank parts move the window; on Linux they're plain rows.
    #[test]
    fn the_rail_and_grid_top_bars_clear_each_hosts_window_controls() {
        use crate::host_terms::Host;
        use crate::window_frame::{assert_band_on, report, trailing_on};
        let size = (1340.0, 870.0);
        for h in [Host::Macos, Host::Windows, Host::Linux] {
            let _h = crate::shortcut_label::as_host(h);
            let bars = [
                (Layout::Rail, "stage-bar"),
                (Layout::Rail, "rail-drag-band"),
                (Layout::Grid, "grid-bar"),
                (Layout::Grid, "grid-card-band"),
            ];
            for (layout, bar) in bars {
                let mut s = crate::init();
                populate(&mut s, layout, 5);
                let mut rt = Runtime::new(s, crate::admission::view, size, Env::new(true, 2.0));
                report(&mut rt, h);
                for _ in 0..30 {
                    rt.frame(1.0 / 60.0);
                }
                let rect = |k: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).map(|e| e.rect);
                match layout {
                    Layout::Grid => {
                        let toggle = rect("grid-inspector-toggle").expect("the grid's Inspector toggle");
                        // The open card's room already clears the caption buttons.
                        let end = size.0 - 16.0 - (CARD_W + 12.0).max(trailing_on(h));
                        assert!((toggle[0] + toggle[2] - end).abs() < 0.5, "{h:?}: the toggle ends at {end}: {toggle:?}");
                    }
                    _ => {
                        let band = rect("rail-drag-band").expect("the rail's top area");
                        assert_eq!((band[1], band[3]), (0.0, title_h()), "{h:?}: the rail's top area");
                        let first = rect(&format!("rail-{}", PaneId::ALL[0].id())).expect("a rail button");
                        assert!(first[1] >= title_h(), "{h:?}: the rail's buttons start below the band: {first:?}");
                    }
                }
                assert_band_on(&mut rt, h, size.0, bar);
                if bar == "grid-bar" {
                    // With the card closed, the bar itself keeps the caption buttons' room.
                    rt.update(|s, _| s.layouts.card_open = false);
                    for _ in 0..30 {
                        rt.frame(1.0 / 60.0);
                    }
                    let toggle = rt
                        .elements()
                        .into_iter()
                        .find(|e| e.key.as_deref() == Some("grid-inspector-toggle"))
                        .map(|e| e.rect)
                        .expect("the toggle");
                    let end = size.0 - 16.0 - trailing_on(h);
                    assert!((toggle[0] + toggle[2] - end).abs() < 0.5, "{h:?}, no card: the toggle ends at {end}: {toggle:?}");
                    assert_band_on(&mut rt, h, size.0, bar);
                }
            }
        }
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
                assert!(rt.find("group-tabs").is_some() && rt.find("tabs-booted").is_some(), "{name}: tabs and the Booted filter");
            }
        }
    }

    /// #1553: the floating inspector's tab bar fits inside the card, whichever pane is selected:
    /// every tab and the … button within the bar, and the bar within the card (it clipped its last
    /// icon at the right edge when its tabs were planned for the card's width, not the bar's).
    #[test]
    fn the_grid_inspectors_tabs_fit_inside_the_card() {
        use crate::sidebar::Host as _;
        let rect = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect);
        let inside = |outer: [f32; 4], inner: [f32; 4]| inner[0] >= outer[0] - 0.5 && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5;
        for scene in [SCENES[6], SCENES[7], SCENES[8]] {
            let mut rt = window(scene);
            for pane in crate::placement::offered(&rt.state) {
                rt.update(move |s, _| s.pick(pane));
                for _ in 0..2 {
                    rt.frame(1.0 / 60.0);
                }
                let what = format!("{} with {} selected", scene.0, pane.id());
                let card = rect(&rt, "floating-inspector").expect("the card");
                let bar = rect(&rt, "sidebar-tabs").expect("the tab bar");
                assert!(inside(card, bar), "{what}: the bar {bar:?} is inside the card {card:?}");
                assert!((bar[2] - CARD_TABS_W).abs() < 0.5, "{what}: its tabs are planned for the bar's own width, {}", bar[2]);
                let mut keys: Vec<String> = crate::sidebar::PaneId::ALL.iter().map(|p| format!("sidebar-tab-{}", p.id())).collect();
                keys.push("sidebar-tabs-more".into());
                let shown: Vec<(String, [f32; 4])> = keys.into_iter().filter_map(|k| rect(&rt, &k).map(|r| (k, r))).collect();
                assert!(shown.iter().any(|(k, _)| *k == format!("sidebar-tab-{}", pane.id())), "{what}: the selected tab is shown");
                for (key, r) in shown {
                    assert!(inside(bar, r), "{what}: {key} {r:?} is clipped by the bar {bar:?}");
                }
            }
        }
    }

    /// #1351: each tile shows its device's thumbnail or says it has none, with the frame's age, and
    /// only the rows in view are built, however many devices there are.
    #[test]
    fn grid_tiles_show_thumbnails_and_only_rows_in_view_are_built() {
        for (scene, n) in [(SCENES[6], 5), (SCENES[7], 30), (SCENES[8], 100)] {
            let rt = window(scene);
            let s = &rt.state;
            let order = crate::list::order(s);
            assert_eq!(order.len(), n, "{}", scene.0);
            let built: Vec<&str> =
                order.iter().map(|&i| s.devices[i].udid.as_str()).filter(|u| rt.find(&format!("device-tile:{u}")).is_some()).collect();
            assert!(!built.is_empty(), "{}: some tiles", scene.0);
            for udid in &built {
                let thumb = rt.find(&format!("device-thumb:{udid}")).is_some();
                let none = rt.find(&format!("device-thumb-none:{udid}")).is_some();
                assert!(thumb != none, "{}: {udid} has a thumbnail or says it has none", scene.0);
                assert_eq!(thumb, s.thumbs.tile(udid).is_some(), "{}: {udid}", scene.0);
                assert!(rt.find(&format!("device-age:{udid}")).is_some(), "{}: {udid}'s age", scene.0);
            }
            if n == 100 {
                // 870 points of window hold three or four rows of five or six: the rest aren't built.
                assert!(built.len() < 60, "{}: {} of 100 tiles built", scene.0, built.len());
                let last = &s.devices[*order.last().expect("a device")].udid;
                assert!(rt.find(&format!("device-tile:{last}")).is_none(), "the last tile is out of view");
            }
        }
    }

    /// #1351: the grid tells the capture worker the devices in its visible rows, running or not.
    #[test]
    fn the_grid_tells_the_worker_what_is_in_view() {
        let rt = window(SCENES[8]);
        let s = &rt.state;
        let g = *s.thumbs.geometry.lock().expect("geometry");
        assert!(g.per_row >= 1 && g.viewport > 0.0, "the view wrote where it is: {g:?}");
        let seen = crate::thumbs::in_view(s, g);
        let order = crate::list::order(s);
        assert!(!seen.is_empty() && seen.len() < order.len(), "a few rows of {}: {}", order.len(), seen.len());
        assert_eq!(seen[0].candidate.id, s.devices[order[0]].udid, "in view order");
        for v in &seen {
            let d = s.devices.iter().find(|d| d.udid == v.candidate.id).expect("a device");
            assert_eq!(v.candidate.live, d.state == DeviceState::Booted, "{}", d.udid);
            assert_eq!(v.candidate.have, s.thumbs.tile(&d.udid).is_some());
        }
    }

    /// #1351: a double-click opens the device in the rail layout; a click only selects it.
    #[test]
    fn a_double_click_opens_a_tile_in_the_rail() {
        let mut s = crate::init();
        populate(&mut s, Layout::Grid, 30);
        let udid = s.devices[3].udid.clone();
        open(&mut s, &udid);
        assert_eq!(s.layout, Layout::Rail);
        assert!(s.actions.contains(&crate::Action::Select(udid)), "selected");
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
}
