//! Where each pane lives by what it is about (#1348), a prototype behind `SIMEE_LAYOUT=placed`.
//!
//! Every pane is about one device or about the whole host ([`Scope`]). The inspector beside the
//! stage is for the first: the selected device's panes. The others are not about that device, so the prototype takes them
//! out of its tab bar and gives them a place of their own: a page in the left pane's bottom
//! group, next to Resources and API ([`crate::view::sidebar_bottom`]), shown in the stage's place
//! ([`page`]). Today only Tooling is such a pane. docs/design/desktop-layouts.md has the whole
//! inventory and the reasoning; the headless `placed-*` scenes ([`SCENES`]) render it at 5, 30 and
//! 100 devices.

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
    /// ([`crate::view::sidebar_bottom`]); the Recordings and Camera source catalogs will be panes
    /// of this scope (docs/design/desktop-layouts.md).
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
        | PaneId::Performance => Scope::Device,
        // The host's SDKs: Android system images, emulator and platform-tools, their updates and
        // the cleanup of images no device uses; Xcodes, simulator runtimes, SDK mismatches and the
        // simulator cleanup (#1371). Apple setup joins it (#1357).
        PaneId::Tooling => Scope::Host,
        // Every recording on the host, with no device named (#1065).
        PaneId::Recordings => Scope::Host,
    }
}

/// The panes the inspector offers: the device's own.
pub fn inspector_panes() -> Vec<PaneId> {
    PaneId::ALL.into_iter().filter(|p| scope(*p) == Scope::Device).collect()
}

/// The panes that have a page in the left pane's bottom group.
pub fn pages() -> Vec<PaneId> {
    PaneId::ALL.into_iter().filter(|p| scope(*p) != Scope::Device).collect()
}

/// The panes the inspector offers in this window: all of them, unless the layout puts the host's
/// panes in the left pane (`placed`, and the tabs layout: [`Layout::places_host_panes`]), less
/// those that aren't for the selected device's kind (#1350: no Camera for a watch).
pub fn offered(s: &State) -> Vec<PaneId> {
    let panes = if s.layout.places_host_panes() { inspector_panes() } else { PaneId::ALL.to_vec() };
    let ctx = crate::registry::Context::of_state(s);
    panes.into_iter().filter(|p| ctx.as_ref().and_then(|c| c.pane_not_for(*p)).is_none()).collect()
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
        let panes = inspector_panes();
        assert!(!panes.contains(&PaneId::Tooling));
        assert_eq!(panes.len() + pages().len(), PaneId::ALL.len());
        assert!(!panes.contains(&PaneId::Recordings));
        assert_eq!(pages().len(), 2);
        assert!(pages().contains(&PaneId::Tooling) && pages().contains(&PaneId::Recordings));
        assert_eq!(scope(PaneId::Tooling), Scope::Host);
        assert_eq!(scope(PaneId::Recordings), Scope::Host);
    }

    #[test]
    fn the_default_layout_offers_every_pane() {
        assert_eq!(offered(&crate::init()), PaneId::ALL.to_vec());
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
            let rt = window(scene);
            let name = scene.0;
            assert!(rt.find("fleet-page-title").is_some(), "{name}: the page");
            assert!(rt.find("panel-tooling").is_some(), "{name}: the pane body");
            assert!(rt.find("tooling-toggle").is_some(), "{name}: the entry beside Resources");
            assert!(rt.find("resources-toggle").is_some() && rt.find("api-status").is_some(), "{name}: the group's others");
            assert!(rt.find("sidebar-tab-tooling").is_none(), "{name}: no Tooling tab");
            assert!(rt.find("sidebar-tab-tools").is_some(), "{name}: the device's own tabs");
        }
    }

    /// #1412: a saved Tooling pane, the palette and ⌘⌥ digits open the page under `placed`, never
    /// a Tooling body in the inspector; elsewhere they select the tab as before.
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
        let mut s = crate::init();
        select(&mut s, PaneId::Tooling, Cause::Key);
        assert_eq!((selected(&s), s.layouts.page), (PaneId::Tooling, None), "other layouts keep the tab");
    }

    #[test]
    fn the_page_says_which_platforms_tools_it_holds() {
        assert_eq!(page_title(PaneId::Tooling), "Tooling · Android SDK and Xcode");
        let help = page_help(PaneId::Tooling);
        assert!(help.contains("Android") && help.contains("simulator runtimes"), "{help}");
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
