//! Where each pane lives by what it is about (#1348).
//!
//! Every pane is about one device or about the whole host ([`Scope`]). The inspector beside the
//! stage is for the first: the selected device's panes. The others are not about that device, so
//! they leave its tab bar for a place of their own: a page in the left pane's bottom group, next
//! to Resources and API ([`crate::view::sidebar_bottom`]), shown in the stage's place ([`page`]).
//! Tooling (#1349), Recordings and Camera sources (#1372) Health (#2382) and Failures (#3495) and Navigation (#3439) are such pages in every layout with a
//! left pane ([`pages_in`]); past [`GROUP_MAX`] entries the group folds them into a disclosure
//! ([`folds`]). docs/design/desktop-layouts.md has the whole inventory and the reasoning; the
//! headless `placed-*` scenes ([`SCENES`]) render it at 5, 30 and 100 devices.

use rune::tok::{Theme, type_};
use rune::{El, col, row, text};

use crate::layouts::Layout;
use crate::sidebar::PaneId;
use crate::{Scene, State};

/// What a pane is about, which decides where it lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The selected device: the inspector beside its screen.
    Device,
    /// The whole host, whatever platforms its devices are: SDKs, runtimes and the setup they need.
    /// Resources and API are entries of the left pane's bottom group, not `PaneId`s
    /// ([`crate::view::sidebar_bottom`]); Tooling, Recordings and Camera sources are panes of this
    /// scope (docs/design/desktop-layouts.md).
    Host,
}

/// What `pane` is about. A match with no default arm, so a new pane has to be classified.
pub fn scope(pane: PaneId) -> Scope {
    match pane {
        PaneId::Tools
        | PaneId::Logs
        | PaneId::Network
        | PaneId::Storage
        | PaneId::Processes
        | PaneId::Preferences
        | PaneId::Database
        | PaneId::Certificates
        | PaneId::Memory
        | PaneId::Camera
        | PaneId::Performance
        | PaneId::Storyboard
        // The device's accessibility tree (#671).
        | PaneId::Accessibility
        // The playing recording's events: what was done to the device on the stage (#1056).
        | PaneId::Events => Scope::Device,
        // The host's SDKs: Android system images, emulator and platform-tools, their updates and
        // the cleanup of images no device uses; Xcodes, simulator runtimes, SDK mismatches and the
        // simulator cleanup (#1371). Apple setup joins it (#1357).
        PaneId::Tooling => Scope::Host,
        // Every recording on the host, with no device named (#1065).
        PaneId::Recordings => Scope::Host,
        // The camera sources the host has, its camera permission, and which devices use each
        // (#1372). The device's own links stay in its Camera pane.
        PaneId::CameraSources => Scope::Host,
        // What `doctor` found on this host and how to fix it (#2382).
        PaneId::Health => Scope::Host,
        // Crashes and ANRs grouped across every device that was watched (#3495).
        PaneId::Failures => Scope::Host,
        // The app's screen graph (#3439): the SDK's navigation events, not one device's pane.
        PaneId::Navigation => Scope::Host,
    }
}

/// The most entries the left pane's bottom group shows unfolded: Resources, its pages and API. Six
/// since the Health page (#2382) made four pages; a fifth, Failures (#3495), folds them.
pub const GROUP_MAX: usize = 6;

/// Whether the bottom group folds `pages` pages into a disclosure: past [`GROUP_MAX`] entries
/// with Resources and API (docs/design/desktop-layouts.md, "Recommendation").
pub fn folds(pages: usize) -> bool {
    pages + 2 > GROUP_MAX
}

/// The panes that have a page in the left pane's bottom group.
pub fn pages() -> Vec<PaneId> {
    PaneId::ALL.into_iter().filter(|p| scope(*p) != Scope::Device).collect()
}

/// The panes that are pages of the left pane's bottom group in this window, not inspector tabs:
/// every host pane in every layout with a left pane. Tooling (#1349) is about the host's SDKs,
/// Recordings and Camera sources (#1372) about every device; none is about the selected one. The
/// grid has no left pane, so its card keeps every pane.
pub fn pages_in(s: &State) -> Vec<PaneId> {
    match s.layout {
        Layout::Grid => Vec::new(),
        Layout::Placed | Layout::Panes | Layout::Rail | Layout::Tabs => pages(),
    }
}

/// Whether `pane` is a page in this window ([`pages_in`]).
pub fn is_page(s: &State, pane: PaneId) -> bool {
    pages_in(s).contains(&pane)
}

/// The panes the inspector offers in this window: every pane that isn't a page ([`pages_in`]),
/// less those that aren't for the selected device's kind (#1350: no Camera for a watch).
pub fn offered(s: &State) -> Vec<PaneId> {
    let pages = pages_in(s);
    let ctx = crate::registry::Context::of_state(s);
    PaneId::ALL.into_iter().filter(|p| !pages.contains(p)).filter(|p| ctx.as_ref().and_then(|c| c.pane_not_for(*p)).is_none()).collect()
}

/// The page shown in the stage's place, if one is open and is a page in this layout.
pub fn open_page(s: &State) -> Option<PaneId> {
    s.layouts.page.filter(|p| is_page(s, *p))
}

/// The page whose data loads now: the one in the stage's place, while the window shows.
pub fn loading_page(s: &State) -> Option<PaneId> {
    open_page(s).filter(|_| s.visible)
}

/// Opens or closes a pane's page in the stage's place.
pub fn toggle_page(s: &mut State, pane: PaneId) {
    s.layouts.page = if s.layouts.page == Some(pane) { None } else { Some(pane) };
}

/// The page in the stage's place: a top area with its title, then the pane's own body, as wide
/// as a settings page reads.
pub fn page(s: &State, pane: PaneId, leading: f32, t: Theme) -> El {
    let title = row()
        .key("fleet-page-title")
        .gap(8.0)
        .center_y()
        .child(rune::icon(pane.icon(), 16.0).color(t.text))
        .child(text(page_title(pane)).font(type_::TITLE).color(t.text));
    col().w_full().grow(1.0).min_w(0.0).child(crate::panes::stage_bar(s, leading, title)).child(
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(24.0)
            .pb(16.0)
            .child(crate::sidebar::body_area((pane.pane().body)(s, t), pane.scrolls_itself()).max_w(720.0)),
    )
}

/// What a page's entry in the left pane's bottom group says on hover.
pub fn page_help(pane: PaneId) -> &'static str {
    match pane {
        PaneId::Tooling => "The host's SDKs: Android images, emulator, updates and cleanup; Xcodes, simulator runtimes and their cleanup",
        PaneId::Recordings => "Every recording on this host: open, keep, rename and delete",
        PaneId::CameraSources => "The host's cameras and patterns: previews, the camera permission, and which devices use each",
        PaneId::Health => {
            "What simee checked on this host (Xcode, the Android SDK, the hypervisor, disk space) and the fix for each problem"
        }
        PaneId::Navigation => "The app's screens and the transitions between them, with the current screen marked",
        PaneId::Failures => "Crashes, ANRs and native crashes from the watched devices, grouped by cause across devices",
        _ => "",
    }
}

/// The page's title: the pane's name and what it is about. Tooling names its platform sections
/// (#1371), so the title says which platforms' tools it holds.
fn page_title(pane: PaneId) -> String {
    match (scope(pane), pane) {
        (Scope::Host, PaneId::Tooling) => format!("{} · Android SDK and Xcode", pane.name()),
        (Scope::Device, _) => pane.name().to_owned(),
        (Scope::Host, _) => format!("{} · this host", pane.name()),
    }
}

// ----- scenes -----------------------------------------------------------------------------------

/// The demo's booted iPhone among `n` devices in all, the Tooling page open in the stage's place.
fn populate(s: &mut State, n: usize, android: bool) {
    crate::sidebar::scene(s, PaneId::Tooling, android, true);
    if n > 1 {
        let first = s.devices[0].clone();
        s.devices = std::iter::once(first).chain(crate::list::many_devices(n - 1)).collect();
    }
    s.selected = Some(if android { s.selected.clone().unwrap_or_default() } else { "A1".into() });
    s.layout = Layout::Placed;
    // Tooling is not an inspector pane: the inspector shows the device's Tools.
    s.prefs.current.pane = Some(PaneId::Tools);
    s.debug.pane = Some(PaneId::Tools);
    s.layouts.page = Some(PaneId::Tooling);
    s.status = None;
}

macro_rules! placed_scenes {
    ($($name:literal, $n:literal, $android:literal, $f:ident;)*) => {
        $(fn $f(s: &mut State) { populate(s, $n, $android); })*
        /// `placed-<devices>[-android]`: the proposed placement, with the Tooling page open.
        pub static SCENES: [Scene; 4] = [$(($name, $f)),*];
    };
}

placed_scenes! {
    "placed-5", 5, false, placed_5;
    "placed-30", 30, false, placed_30;
    "placed-100", 100, false, placed_100;
    "placed-android", 1, true, placed_android;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn the_inspector_keeps_every_device_pane_and_no_other() {
        let mut s = crate::init();
        s.layout = Layout::Placed;
        let panes = offered(&s);
        assert!(!panes.contains(&PaneId::Tooling));
        assert_eq!(panes.len() + pages().len(), PaneId::ALL.len());
        assert!(panes.iter().all(|p| scope(*p) == Scope::Device));
        assert_eq!(
            pages(),
            [PaneId::Tooling, PaneId::Recordings, PaneId::CameraSources, PaneId::Health, PaneId::Failures, PaneId::Navigation]
        );
        assert_eq!(scope(PaneId::Tooling), Scope::Host);
        assert_eq!(scope(PaneId::Recordings), Scope::Host);
        // #1372: the Camera pane splits: the device's links stay, the host's catalog is a page.
        assert_eq!(scope(PaneId::Camera), Scope::Device);
        assert_eq!(scope(PaneId::CameraSources), Scope::Host);
        assert_eq!(page_title(PaneId::CameraSources), "Camera sources · this host");
        assert!(page_help(PaneId::CameraSources).contains("permission"));
    }

    /// #1349, #1372: Tooling, Recordings and Camera sources are pages in every layout with a left
    /// pane, the default included; the grid has none, so its card keeps them.
    #[test]
    fn tooling_is_a_page_in_every_layout_with_a_left_pane() {
        let mut s = crate::init();
        assert_eq!(s.layout, Layout::default());
        for layout in [Layout::Rail, Layout::Panes, Layout::Tabs, Layout::Placed] {
            s.layout = layout;
            assert!(is_page(&s, PaneId::Tooling), "{layout:?}");
            assert!(!offered(&s).contains(&PaneId::Tooling), "{layout:?}: no Tooling tab");
            assert_eq!(offered(&s).len() + pages_in(&s).len(), PaneId::ALL.len(), "{layout:?}");
        }
        for layout in [Layout::Rail, Layout::Panes, Layout::Tabs, Layout::Placed] {
            s.layout = layout;
            assert_eq!(
                pages_in(&s),
                [PaneId::Tooling, PaneId::Recordings, PaneId::CameraSources, PaneId::Health, PaneId::Failures, PaneId::Navigation],
                "{layout:?}"
            );
            assert!(offered(&s).iter().all(|p| scope(*p) == Scope::Device), "{layout:?}: no host tab");
        }
        s.layout = Layout::Grid;
        assert_eq!(offered(&s), PaneId::ALL.to_vec());
        s.layouts.page = Some(PaneId::Tooling);
        assert_eq!(open_page(&s), None, "the grid shows no page");
    }

    /// #1349 with #1350: the inspector drops the pages and then the panes the device's kind lacks,
    /// so a watch or a TV gets neither a Tooling tab nor a Camera tab back, in any layout.
    #[test]
    fn a_watch_or_tv_offers_neither_pages_nor_its_missing_panes() {
        for scene in [
            crate::bodies::apple_watch_scene as fn(&mut State),
            crate::bodies::watch_scene,
            crate::bodies::apple_tv_scene,
            crate::bodies::tv_scene,
        ] {
            let mut s = crate::init();
            scene(&mut s);
            for layout in [Layout::Rail, Layout::Panes, Layout::Tabs, Layout::Placed] {
                s.layout = layout;
                let panes = offered(&s);
                assert!(!panes.contains(&PaneId::Tooling), "{layout:?}: no Tooling tab: {panes:?}");
                assert!(!panes.contains(&PaneId::Camera), "{layout:?}: no Camera tab: {panes:?}");
                assert!(panes.contains(&PaneId::Tools), "{layout:?}: {panes:?}");
            }
        }
    }

    /// #1350's guard runs before #1349's page fallback: asking a watch for Camera says why and
    /// opens no page, while Tooling still opens its page.
    #[test]
    fn a_pane_the_device_lacks_opens_no_page() {
        let mut s = crate::init();
        crate::bodies::apple_watch_scene(&mut s);
        s.layouts.page = None;
        crate::sidebar::select(&mut s, PaneId::Camera, crate::panes::Cause::Key);
        assert_eq!(s.layouts.page, None, "no Camera page");
        assert!(s.status.as_deref().is_some_and(|m| m.starts_with("Camera: not for this device")), "{:?}", s.status);
        crate::sidebar::select(&mut s, PaneId::Tooling, crate::panes::Cause::Key);
        assert_eq!(s.layouts.page, Some(PaneId::Tooling));
    }

    fn window(scene: Scene) -> Runtime<State> {
        let mut s = crate::init();
        scene.1(&mut s);
        let mut rt = Runtime::new(s, crate::admission::view, (1340.0, 870.0), Env::new(true, 2.0));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    /// The Tooling page is in the stage's place and its entry in the left pane's bottom group;
    /// the inspector has no Tooling tab, on either platform.
    #[test]
    fn tooling_is_a_left_page_and_not_an_inspector_tab() {
        for scene in SCENES {
            let mut rt = window(scene);
            // Five pages fold under a disclosure (Failures, #3495): unfold it to see the entries.
            rt.update(|s, _| s.layouts.pages_open = true);
            crate::registry::testing::settle(&mut rt);
            let name = scene.0;
            assert!(rt.find("fleet-page-title").is_some(), "{name}: the page");
            assert!(rt.find("panel-tooling").is_some(), "{name}: the pane body");
            assert!(rt.find("tooling-toggle").is_some(), "{name}: the entry beside Resources");
            assert!(rt.find("resources-toggle").is_some() && rt.find("api-status").is_some(), "{name}: the group's others");
            assert!(rt.find("sidebar-tab-tooling").is_none(), "{name}: no Tooling tab");
            assert!(rt.find("sidebar-tab-tools").is_some(), "{name}: the device's own tabs");
        }
    }

    /// #1412, #1349: a saved Tooling pane, the palette and ⌘⌥ digits open the page, never a
    /// Tooling body in the inspector; only the grid, with no left pane, selects the tab.
    #[test]
    fn tooling_routes_to_the_page_not_the_inspector() {
        use crate::panes::Cause;
        use crate::sidebar::{select, selected};
        let mut s = crate::init();
        s.layout = Layout::Placed;
        s.prefs.current.pane = Some(PaneId::Tooling);
        assert_eq!(selected(&s), PaneId::Tools, "a saved Tooling is the default tab");
        select(&mut s, PaneId::Tooling, Cause::Key);
        assert_eq!(s.layouts.page, Some(PaneId::Tooling));
        assert_eq!(selected(&s), PaneId::Tools, "the inspector still shows a device pane");
        // #1349: the default layout too.
        let mut s = crate::init();
        select(&mut s, PaneId::Tooling, Cause::Key);
        assert_eq!((selected(&s), s.layouts.page), (PaneId::Tools, Some(PaneId::Tooling)), "the default layout opens the page");
        // The grid has no left pane: its card keeps the tab.
        let mut s = crate::init();
        s.layout = Layout::Grid;
        select(&mut s, PaneId::Tooling, Cause::Key);
        assert_eq!((selected(&s), s.layouts.page), (PaneId::Tooling, None), "the grid keeps the tab");
    }

    /// #1349, in the default window and the tabbed one: an iOS device's inspector has no Tooling
    /// tab, and the left pane's entry opens the pane in the stage's place and closes it again.
    #[test]
    fn the_sidebar_entry_opens_tooling_beside_an_ios_device() {
        for layout in [Layout::default(), Layout::Panes, Layout::Tabs] {
            let mut rt = window(("default", |s| {
                crate::demo(s);
                crate::tooling_pane::demo(&mut s.tooling);
                s.selected = Some("A1".into());
                s.prefs.current.inspector.visible = true;
                s.layouts.pages_open = true;
            }));
            rt.update(|s, _| s.layout = layout);
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
            assert!(rt.find("sidebar-tab-tools").is_some(), "{layout:?}: the device's own tabs");
            assert!(rt.find("sidebar-tab-tooling").is_none(), "{layout:?}: no Tooling tab beside the iPhone");
            assert!(rt.find("panel-tooling").is_none(), "{layout:?}: closed");
            let (x, y) = rt.find("tooling-toggle").unwrap_or_else(|| panic!("{layout:?}: the entry"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
            assert_eq!(rt.state.layouts.page, Some(PaneId::Tooling), "{layout:?}");
            assert!(rt.find("fleet-page-title").is_some(), "{layout:?}: the page");
            assert!(rt.find("panel-tooling").is_some(), "{layout:?}: the pane body");
            assert!(rt.find("sidebar-tab-tooling").is_none(), "{layout:?}: still no tab");
            let (x, y) = rt.find("tooling-toggle").expect("the entry");
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
            assert_eq!(rt.state.layouts.page, None, "{layout:?}: a second press closes it");
        }
    }

    #[test]
    fn the_page_says_which_platforms_tools_it_holds() {
        assert_eq!(page_title(PaneId::Tooling), "Tooling · Android SDK and Xcode");
        let help = page_help(PaneId::Tooling);
        assert!(help.contains("Android") && help.contains("simulator runtimes"), "{help}");
    }

    /// #1372: the bottom group (Resources, its pages, API) folds its pages into a disclosure past
    /// six entries; four pages fit unfolded, five (Failures, #3495) fold.
    #[test]
    fn the_group_folds_its_pages_past_five_entries() {
        assert!(folds(pages().len()), "Resources, Tooling, Recordings, Camera sources, Health, Failures and API fold");
        assert!(!folds(4) && folds(5));
        fn five(s: &State, _: &mut rune::Cx<State>) -> El {
            let pages = [PaneId::Tooling, PaneId::Recordings, PaneId::CameraSources, PaneId::Health, PaneId::Memory];
            col().children(crate::view::entries_for(s, &pages, rune::tok::theme(true)))
        }
        let mut rt = Runtime::new(crate::init(), five, (300.0, 400.0), Env::new(true, 2.0));
        rt.frame(1.0 / 60.0);
        assert!(rt.find("pages-disclosure").is_some() && rt.find("tooling-toggle").is_none(), "folded");
        let (x, y) = rt.find("pages-disclosure").expect("the disclosure");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.layouts.pages_open);
        for key in ["tooling-toggle", "recordings-toggle", "camera-sources-toggle", "health-toggle", "memory-toggle"] {
            assert!(rt.find(key).is_some(), "{key} unfolded");
        }
        let (x, y) = rt.find("camera-sources-toggle").expect("entry");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.layouts.page, Some(PaneId::CameraSources));
        // Five pages (Failures, #3495, is the fifth): the real window folds them.
        let rt = window(SCENES[0]);
        assert!(rt.find("pages-disclosure").is_some());
        assert!(rt.find("recordings-toggle").is_none() && rt.find("camera-sources-toggle").is_none());
    }

    /// The folded "Host pages" row counts the Failures page's groups, so a crash shows with the
    /// page closed and the group folded (#4018).
    #[test]
    fn the_folded_row_counts_failures() {
        let has_count = |rt: &Runtime<State>| {
            rt.elements().iter().any(|e| (e.text.as_deref() == Some("2") || e.label.as_deref() == Some("2")) && !e.exiting)
        };
        let rt = window(("empty", |_: &mut State| {}));
        assert!(!has_count(&rt), "no failure, no count");
        let rt = window(("failed", |s: &mut State| crate::failures_pane::demo(&mut s.debug.failures)));
        assert!(has_count(&rt), "two groups, counted on the folded row");
    }

    /// The open page loads in every layout with a left pane, while the window shows (#1372).
    #[test]
    fn the_open_page_loads_while_the_window_shows() {
        let mut s = crate::init();
        s.layouts.page = Some(PaneId::Recordings);
        s.visible = true;
        s.layout = Layout::Grid;
        assert_eq!(loading_page(&s), None, "the grid has no page");
        s.layout = Layout::default();
        assert_eq!(loading_page(&s), Some(PaneId::Recordings), "the default layout");
        s.visible = false;
        assert_eq!(loading_page(&s), None);
    }

    #[test]
    fn the_entry_toggles_the_page() {
        let mut s = crate::init();
        populate(&mut s, 5, false);
        toggle_page(&mut s, PaneId::Tooling);
        assert_eq!(s.layouts.page, None);
        toggle_page(&mut s, PaneId::Tooling);
        assert_eq!(s.layouts.page, Some(PaneId::Tooling));
    }
}
