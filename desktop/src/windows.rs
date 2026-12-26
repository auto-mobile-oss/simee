//! The desktop's windows as one set (#1459, epic #1461): pure logic, no Rune and no devices.
//!
//! The main window and every pop-out each hold a split tree ([`crate::split::Tree`]). Panes move
//! between them, and a device is in one window at a time, so it streams once however many windows
//! are open. This module says which window a key names ([`MAIN`], [`popout_key`]), which key a new
//! pop-out takes ([`next_key`]), where a drag that leaves its window lands ([`drop_at`]: a pane in
//! another window, the blank part of another window, or outside every window, which opens a new
//! one), and which saved pop-outs reopen at launch with which devices ([`restore_plan`]).
//!
//! [`crate::popout`] runs it: the `Hub` the windows share keeps each window's [`Geometry`] and pane
//! rectangles, and carries a moving pane's connection from one window to the other.
//!
//! A saved window reopens on the monitors there are now through `sim_core::window_place`
//! ([`reopen`], #2025): Rune's displays become its monitors here, the one place this module reads
//! Rune. A window opened by a drop goes wholly inside the work area under the pointer
//! ([`open_under`]), and a maximized, full-screen or (on Windows) snapped window is one a pop-out's
//! fit leaves at its size ([`held`]). A pop-out's own title names its device ([`popout_title`]),
//! which Alt+Tab and the taskbar show.

use std::collections::BTreeMap;

use sim_core::window_place::{self, Monitor, Observed, Rect, Restored};

use crate::settings::WindowFrame;
use crate::split::{self, PaneId, Tree, Zone};

/// The main window's key, in the settings' `stage_splits` and in the hub.
pub const MAIN: &str = "main";

/// The prefix of a pop-out window's key: `popout-1`, `popout-2`, …
const POPOUT: &str = "popout-";

/// Pop-out `n`'s key.
pub fn popout_key(n: u32) -> String {
    format!("{POPOUT}{n}")
}

/// The number in a pop-out's key; `None` for the main window's or any other.
pub fn popout_number(key: &str) -> Option<u32> {
    key.strip_prefix(POPOUT)?.parse().ok().filter(|&n| n > 0)
}

/// The key a new pop-out takes: the smallest number no key in `taken` has (the windows open now
/// and those saved to reopen), so keys stay short and a closed window's is reused.
pub fn next_key<'a>(taken: impl IntoIterator<Item = &'a str>) -> String {
    let used: Vec<u32> = taken.into_iter().filter_map(popout_number).collect();
    let n = (1..).find(|n| !used.contains(n)).expect("a free number");
    popout_key(n)
}

/// Where a window's content is on the desktop: its top-left and size in physical pixels, and the
/// pixels per point (`rune::WindowPlacement`'s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub position: (i32, i32),
    pub size: (u32, u32),
    pub scale: f64,
}

impl Geometry {
    /// A desktop point in this window's points, when it is inside the window.
    pub fn local(&self, (x, y): (i32, i32)) -> Option<[f32; 2]> {
        if self.scale <= 0.0 {
            return None;
        }
        let (dx, dy) = (i64::from(x) - i64::from(self.position.0), i64::from(y) - i64::from(self.position.1));
        let inside = dx >= 0 && dy >= 0 && dx < i64::from(self.size.0) && dy < i64::from(self.size.1);
        inside.then(|| [(dx as f64 / self.scale) as f32, (dy as f64 / self.scale) as f32])
    }
}

/// One window as the drop finder sees it: its key, where it is, and where its panes are (window
/// points; one pane's rectangle is its whole stage while it isn't split).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub key: String,
    pub geometry: Option<Geometry>,
    pub panes: Vec<(PaneId, [f32; 4])>,
}

/// Where a drag let go outside the window it started in.
#[derive(Clone, Debug, PartialEq)]
pub enum Drop {
    /// On a pane of another window, at that zone.
    Pane { window: String, pane: PaneId, zone: Zone },
    /// On another window, away from its panes (its toolbar, a sidebar): beside its focused pane.
    Window(String),
    /// Outside every window: the pane opens in a new window there.
    Outside((i32, i32)),
    /// Inside the window it started in: the window's own drop handled it, or nothing happens.
    Own,
}

/// Where a drag from window `from` that let go at desktop point `at` lands. Windows are checked
/// in `windows`' order (the front one first, as the hub keeps them); one whose place isn't known
/// (headless, minimized) is passed over.
pub fn drop_at(windows: &[Window], from: &str, at: (i32, i32)) -> Drop {
    for w in windows {
        let Some(p) = w.geometry.and_then(|g| g.local(at)) else { continue };
        if w.key == from {
            return Drop::Own;
        }
        return match w.panes.iter().find_map(|&(id, r)| split::zone_at(r, p).map(|z| (id, z))) {
            Some((pane, zone)) => Drop::Pane { window: w.key.clone(), pane, zone },
            None => Drop::Window(w.key.clone()),
        };
    }
    Drop::Outside(at)
}

/// Rune's displays as `window_place` sees them, each with its work area (the taskbar, Dock and
/// menu bar left out; a headless display's is its bounds).
pub fn monitors(displays: &[rune::Display]) -> Vec<Monitor> {
    displays
        .iter()
        .map(|d| Monitor { bounds: Rect::of((d.position, d.size)), work: Rect::of(d.work_area()), scale: d.scale, primary: d.primary })
        .collect()
}

/// Where a window saved at `frame` reopens on `displays` (#288): on the display it was on while
/// that is still connected (following it if the displays were rearranged), else on the monitor it
/// overlaps most, else the nearest, its size in points no larger than that monitor's work area and
/// the frame inside it. A frame without a saved display keeps where it was while its title bar is
/// on any display. Its maximized or snapped state comes back too. With no displays (headless),
/// where it was.
pub fn reopen(frame: WindowFrame, displays: &[rune::Display]) -> Restored {
    window_place::restore(&frame.saved(), &monitors(displays))
}

/// Where a new window of `size` points opens for a drop at desktop point `at`: its title bar under
/// the pointer, wholly inside the work area of the display under it, else the nearest
/// (`window_place::open_at`). With no displays (headless), its title bar under the pointer.
pub fn open_under(at: (i32, i32), size: (f32, f32), displays: &[rune::Display]) -> (i32, i32) {
    window_place::open_at(at, size, &monitors(displays))
}

/// Rune's report of where a window is, as `window_place` reads it.
pub fn observed(p: &rune::WindowPlacement) -> Observed {
    Observed {
        position: p.position,
        content: Rect::of((p.content_position, p.content_size)),
        scale: p.scale,
        maximized: p.maximized,
        minimized: p.minimized,
        full_screen: p.full_screen,
        restore: p.restore.map(Rect::of),
        monitor: p.display.map(Rect::of),
        work: p.work_area.map(Rect::of),
    }
}

/// Whether the system holds the window `p` reports where it is (`window_place::held`): maximized,
/// full screen, or on Windows snapped to a zone of its work area (halves, quarters, Snap Layouts),
/// so a pop-out's fit leaves its size alone rather than fighting Snap.
pub fn held(p: &rune::WindowPlacement, host: crate::host_terms::Host) -> bool {
    window_place::held(&observed(p), host == crate::host_terms::Host::Windows)
}

/// A pop-out's own title: its device's name and kind (`iPhone 17 · iOS 26.5`), which the taskbar,
/// Alt+Tab and the Window menu show; the app's name before it has a device.
pub fn popout_title(name: &str, label: &str) -> String {
    match (name.trim(), label.trim()) {
        ("", _) => "simee".to_owned(),
        (name, "") => name.to_owned(),
        (name, label) => format!("{name} · {label}"),
    }
}

/// The pop-outs to reopen at launch, from the saved trees (`stage_splits`) and the keys that were
/// open when the app quit, in key order: each tree repaired, with a device the main window (or an
/// earlier pop-out) already shows taken out of it, since a device is in one window at a time, and
/// a device no longer `listed` (deleted since) taken out too. A window left with nothing to show
/// doesn't reopen.
pub fn restore_plan(
    trees: &BTreeMap<String, Tree>,
    open: impl IntoIterator<Item = String>,
    listed: impl Fn(&str) -> bool,
) -> Vec<(String, Tree)> {
    let mut shown: Vec<String> = trees.get(MAIN).map(Tree::devices).unwrap_or_default();
    let mut keys: Vec<String> = open.into_iter().filter(|k| popout_number(k).is_some()).collect();
    keys.sort_by_key(|k| popout_number(k));
    keys.dedup();
    let mut out = Vec::new();
    for key in keys {
        let Some(mut tree) = trees.get(&key).cloned() else { continue };
        tree.repair();
        for d in &shown {
            if tree.shows(d) {
                tree.remove_device(d);
            }
        }
        for d in tree.devices() {
            if !listed(&d) {
                tree.remove_device(&d);
            }
        }
        if tree.is_empty() || tree.devices().is_empty() {
            continue;
        }
        shown.extend(tree.devices());
        out.push((key, tree));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::split::Edge;

    #[test]
    fn keys_name_the_main_window_and_numbered_pop_outs() {
        assert_eq!(popout_key(3), "popout-3");
        assert_eq!(popout_number("popout-3"), Some(3));
        assert_eq!(popout_number(MAIN), None);
        assert_eq!(popout_number("popout-0"), None);
        assert_eq!(popout_number("popout-x"), None);
        assert_eq!(next_key([]), "popout-1");
        assert_eq!(next_key(["main", "popout-1", "popout-3"]), "popout-2", "a closed window's number is reused");
        assert_eq!(next_key(["popout-2", "popout-1"]), "popout-3");
    }

    #[test]
    fn a_desktop_point_maps_into_a_window() {
        let g = Geometry { position: (100, 200), size: (800, 600), scale: 2.0 };
        assert_eq!(g.local((100, 200)), Some([0.0, 0.0]));
        assert_eq!(g.local((500, 400)), Some([200.0, 100.0]));
        assert_eq!(g.local((900, 200)), None, "past its right edge");
        assert_eq!(g.local((99, 300)), None);
        assert_eq!(Geometry { scale: 0.0, ..g }.local((150, 250)), None);
    }

    #[test]
    fn a_saved_frame_reopens_on_the_displays_there_are() {
        let display = |position, size, scale, primary| rune::Display { id: None, key: None, name: None, position, size, scale, primary };
        let laptop = display((0, 0), (3024, 1964), 2.0, true);
        let monitor = display((3024, 0), (3840, 2160), 1.5, false);
        let m = monitors(&[laptop.clone(), monitor.clone()]);
        assert_eq!(m[1].bounds, Rect::new(3024, 0, 3840, 2160));
        assert_eq!(m[1].work, m[1].bounds, "a headless display's work area is its bounds");
        let frame = WindowFrame::at(3500, 200, 800.0, 600.0);
        let r = reopen(frame, &[laptop.clone(), monitor]);
        assert_eq!((r.position, r.scale), ((3500, 200), 1.5), "on the monitor, at its scale");
        // The monitor unplugged: on the laptop, whole, as large in points.
        let r = reopen(frame, &[laptop]);
        assert_eq!((r.position, r.size, r.scale), ((3024 - 1600, 200), (800.0, 600.0), 2.0));
        assert_eq!(reopen(frame, &[]).position, (3500, 200), "headless: where it was");
    }

    #[test]
    fn a_dropped_pane_s_window_opens_inside_the_work_area() {
        let display = |position, size, scale, primary| rune::Display { id: None, key: None, name: None, position, size, scale, primary };
        let monitor = display((0, 0), (1920, 1080), 1.0, true);
        // A drop at the bottom-right corner: the window whole on the display, not past its edges.
        assert_eq!(open_under((1915, 1075), (500.0, 400.0), std::slice::from_ref(&monitor)), (1920 - 500, 1080 - 400));
        assert_eq!(open_under((1000, 500), (500.0, 400.0), &[monitor]), (920, 490), "title bar under the pointer");
        assert_eq!(open_under((1000, 500), (500.0, 400.0), &[]), (840, 480), "headless: as before");
    }

    #[test]
    fn a_snapped_window_is_held_on_windows_and_a_maximized_one_everywhere() {
        use crate::host_terms::Host;
        let placement = |content: ((i32, i32), (u32, u32)), maximized| rune::WindowPlacement {
            position: content.0,
            content_position: content.0,
            content_size: content.1,
            scale: 1.0,
            maximized,
            minimized: false,
            full_screen: false,
            restore: None,
            display: Some(((0, 0), (1920, 1080))),
            work_area: Some(((0, 0), (1920, 1032))),
        };
        let left_half = placement(((0, 0), (960, 1032)), false);
        assert!(held(&left_half, Host::Windows));
        assert!(!held(&left_half, Host::Macos), "Snap is Windows'");
        assert!(!held(&placement(((100, 100), (500, 900)), false), Host::Windows), "floating");
        assert!(held(&placement(((100, 100), (500, 900)), true), Host::Macos), "maximized");
    }

    #[test]
    fn a_pop_outs_title_names_its_device() {
        assert_eq!(popout_title("Pixel 9", "Android 16 · phone"), "Pixel 9 · Android 16 · phone");
        assert_eq!(popout_title("Pixel 9", " "), "Pixel 9");
        assert_eq!(popout_title("", "iOS 26.5"), "simee");
    }

    fn windows() -> Vec<Window> {
        vec![
            Window {
                key: MAIN.into(),
                geometry: Some(Geometry { position: (0, 0), size: (2000, 1600), scale: 2.0 }),
                panes: vec![(1, [300.0, 50.0, 400.0, 700.0])],
            },
            Window {
                key: "popout-1".into(),
                geometry: Some(Geometry { position: (2200, 0), size: (1600, 1200), scale: 2.0 }),
                panes: vec![(1, [10.0, 40.0, 380.0, 540.0]), (2, [400.0, 40.0, 380.0, 540.0])],
            },
            Window { key: "popout-2".into(), geometry: None, panes: vec![(1, [0.0, 0.0, 400.0, 400.0])] },
        ]
    }

    #[test]
    fn a_drag_lands_on_another_windows_pane_its_blank_part_or_outside() {
        let w = windows();
        // The pop-out's second pane's middle: (400 + 190, 40 + 270) points.
        let at = (2200 + 590 * 2, 310 * 2);
        assert_eq!(drop_at(&w, MAIN, at), Drop::Pane { window: "popout-1".into(), pane: 2, zone: Zone::Center });
        // Its first pane's left edge.
        assert_eq!(
            drop_at(&w, MAIN, (2200 + 12 * 2, 300 * 2)),
            Drop::Pane { window: "popout-1".into(), pane: 1, zone: Zone::Edge(Edge::Left) }
        );
        // Its toolbar.
        assert_eq!(drop_at(&w, MAIN, (2200 + 200, 20)), Drop::Window("popout-1".into()));
        // The main window's pane, from the pop-out.
        assert_eq!(drop_at(&w, "popout-1", (1000, 800)), Drop::Pane { window: MAIN.into(), pane: 1, zone: Zone::Center });
        // Back over the window it started in.
        assert_eq!(drop_at(&w, MAIN, (10, 10)), Drop::Own);
        // Nowhere: a new window. A window with no known place (headless) is no target.
        assert_eq!(drop_at(&w, MAIN, (5000, 3000)), Drop::Outside((5000, 3000)));
    }

    #[test]
    fn saved_pop_outs_reopen_with_devices_no_other_window_shows() {
        let mut trees = BTreeMap::new();
        let mut main = Tree::new(Some("A".into()));
        main.split(1, Edge::Right, Some("B".into()), false);
        trees.insert(MAIN.to_owned(), main);
        let mut one = Tree::new(Some("B".into()));
        one.split(1, Edge::Right, Some("C".into()), true);
        trees.insert("popout-1".to_owned(), one);
        trees.insert("popout-2".to_owned(), Tree::new(Some("C".into())));
        trees.insert("popout-3".to_owned(), Tree::new(Some("D".into())));
        trees.insert("popout-4".to_owned(), Tree::new(Some("E".into())));
        let open = || ["popout-3".into(), "popout-1".into(), "popout-2".into(), "popout-9".into(), MAIN.into()];
        let plan = restore_plan(&trees, open(), |_| true);
        let keys: Vec<&str> = plan.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["popout-1", "popout-3"], "in key order; popout-2's only device is popout-1's; 9 has no tree; 4 wasn't open");
        assert_eq!(plan[0].1.devices(), ["C"], "B is the main window's");
        assert!(plan[0].1.focused().view3d, "C keeps its 3D");
        assert_eq!(plan[1].1.devices(), ["D"]);
        // A device deleted since: it comes out of its tree, and a window holding only it stays shut.
        let mut split = Tree::new(Some("F".into()));
        split.split(1, Edge::Right, Some("G".into()), false);
        trees.insert("popout-5".to_owned(), split);
        let plan = restore_plan(&trees, [open().to_vec(), vec!["popout-5".into()]].concat(), |d| d != "D" && d != "G");
        let keys: Vec<&str> = plan.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["popout-1", "popout-5"], "popout-3 held only the deleted D");
        assert_eq!(plan[1].1.devices(), ["F"], "the deleted G's pane is gone");
        assert!(!plan[1].1.is_split());
    }
}
