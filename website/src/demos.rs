//! Demos: emu and the SDK's emulator live, side by side, then the desktop window and its 3D
//! device view as figures.
//!
//! The live figures are boxes this page keys `live-emu` and `live-sdk`; `public/live.js` lays a
//! video over each and plays the relay's stream for it (`website/media`, fed by
//! `scripts/live-demo.sh`). Rune's canvas can't hold a video, so the box is all Rune draws.
//!
//! The still figures are the desktop's own headless renders (`--snap`, `SIMEE_VIEW=3d`) in
//! `website/assets/demos/` (`content::FIGURES`); `website/README.md` says how to redraw them.

use rune::{Cx, El, col, el, row, text};

use crate::tokens::*;
use crate::ui::{centered, link_text, prose, section};
use crate::{State, shot};

/// Whether the page shows the live demo. Off until the relay is set up and a demo Mac streams
/// (website/media/README.md); `public/live.js` does nothing without the figures.
const LIVE: bool = false;

/// A phone's screen, width over height: the live boxes' shape before a stream says otherwise
/// (the video keeps its own aspect inside).
const PHONE: f32 = 1080.0 / 2400.0;

/// The window figures' shape: the desktop's default window (1340x870 points).
const WINDOW: f32 = 1340.0 / 870.0;

/// A 3D panel's shape: the window's 3D stage (`--crop scene-3d`, 628x810 points), the same for
/// every body.
const PANEL: f32 = 628.0 / 810.0;

/// One body in the 3D view: its image in `content::FIGURES`, its alt text and its label.
type Panel = (&'static str, &'static str, &'static str);

/// The 3D figures: a key, the panels and the caption.
pub(crate) const BODIES: [(&str, &[Panel], &str); 4] = [
    (
        "phones",
        &[
            ("iphone.webp", "An iPhone in the 3D view, from three-quarters", "iPhone"),
            ("pixel.webp", "A Pixel phone in the 3D view, from three-quarters", "Pixel"),
        ],
        "Phones in the 3D view: the device's body in perspective, with its screen on the screen face.",
    ),
    (
        "foldables",
        &[
            ("duo-open.webp", "An iPhone Duo open flat in the 3D view", "iPhone Duo, open"),
            ("duo-half.webp", "An iPhone Duo half folded in the 3D view", "iPhone Duo, half open"),
            ("duo-folded.webp", "An iPhone Duo folded, its cover screen lit", "iPhone Duo, folded"),
            ("fold-open.webp", "A Pixel Fold open flat in the 3D view", "Pixel Fold, open"),
            ("fold-half.webp", "A Pixel Fold half folded in the 3D view", "Pixel Fold, half open"),
            ("fold-folded.webp", "A Pixel Fold folded, its outer screen lit", "Pixel Fold, folded"),
        ],
        "Foldables: the slider under the body sets the hinge's angle, and the body folds with it.",
    ),
    (
        "watches",
        &[
            ("apple-watch.webp", "An Apple Watch in the 3D view", "Apple Watch"),
            ("wear-os.webp", "A round Wear OS watch in the 3D view", "Wear OS"),
        ],
        "Watches, with the crown and the band on the body.",
    ),
    (
        "others",
        &[
            ("ipad.webp", "An iPad in the 3D view", "iPad"),
            ("apple-tv.webp", "An Apple TV's display in the 3D view", "Apple TV"),
            ("carplay.webp", "A CarPlay head unit in the 3D view", "CarPlay"),
            ("automotive.webp", "An Android Automotive head unit in the 3D view", "Android Automotive"),
        ],
        "A tablet, a TV, and the car head units of CarPlay and Android Automotive.",
    ),
];

pub fn page(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    // Figure numbers follow the live figure when it shows.
    let first = if LIVE { 2 } else { 1 };
    let figure = |n: usize, name: &str, alt: &str, cap: &str| {
        col()
            .key(format!("fig{n}"))
            .role("figure")
            .w_full()
            .mt(28.0)
            .child(shot(s, cx, name, alt, WINDOW))
            .child(centered(&format!("fig{n}-cap"), &format!("Figure {n}. {cap}"), SMALL, fg2()).mt(8.0))
    };
    let bodies = |n: usize, key: &str, panels: &[Panel], cap: &str| {
        let w = if bp.phone() { 150.0 } else { 200.0 };
        let grid = panels.iter().fold(
            row().key(format!("{key}-grid")).w_full().flex_wrap().justify_center().gap(if bp.phone() { 10.0 } else { 16.0 }),
            |grid, (name, alt, label)| {
                grid.child(
                    col()
                        .key(format!("{key}-{name}"))
                        .w(w)
                        .items_center()
                        .gap(6.0)
                        .child(shot(s, cx, name, alt, PANEL))
                        .child(text((*label).to_owned()).key(format!("{key}-{name}-label")).font(SMALL).color(fg())),
                )
            },
        );
        col()
            .key(format!("fig{n}"))
            .role("figure")
            .w_full()
            .mt(28.0)
            .child(grid)
            .child(centered(&format!("fig{n}-cap"), &format!("Figure {n}. {cap}"), SMALL, fg2()).mt(10.0))
    };
    let mut view3d = section("view3d", if LIVE { "3" } else { "2" }, "The 3D device view", bp).child(prose(
        "view3d-p",
        "⌘3, or the stage toolbar's cube, turns the screen into the device's body in perspective. Drag beside the body to orbit it, scroll to zoom, and ⌘0 faces the screen again. Each figure is the desktop's own render of a body from three-quarters.",
        BODY,
        fg(),
    ));
    for (i, (key, panels, cap)) in BODIES.iter().enumerate() {
        view3d = view3d.child(bodies(first + 2 + i, key, panels, cap));
    }
    view3d = view3d.child(link_text("demos-3d-more", "How the 3D view works", "/docs/desktop/#3d-device-view", BODY).mt(24.0));
    col()
        .key("demos")
        .w_full()
        .pt(if bp.phone() { 28.0 } else { 44.0 })
        .child(text("Demos").key("demos-h1").role("heading").level(1).font(bp.title()).color(fg()).wrap())
        .child(if LIVE { live(bp) } else { col().key("live-off") })
        .child(
            section("window", if LIVE { "2" } else { "1" }, "The desktop window", bp)
                .child(figure(
                    first,
                    "window.webp",
                    "The desktop window with iOS and Android devices and the Tools pane",
                    "iOS and Android devices in one window: the device list, the stage and the Tools pane.",
                ))
                .child(figure(
                    first + 1,
                    "window-3d.webp",
                    "The desktop window with an iPhone Duo half folded in the 3D view",
                    "The same window in the 3D view: an iPhone Duo half folded, with the hinge slider under the body.",
                ))
                .child(link_text("demos-more", "The desktop window's controls and shortcuts", "/docs/desktop/", BODY).mt(24.0)),
        )
        .child(view3d)
}

fn live(bp: Bp) -> El {
    let screen = |key: &str, label: &str, who: &str| {
        let w = if bp.phone() { 150.0 } else { 240.0 };
        col()
            .key(format!("{key}-fig"))
            .items_center()
            .gap(8.0)
            .child(el().key(key.to_owned()).role("figure").label(format!("{who}, streaming live")).size(w, w / PHONE).fill(fg()))
            .child(text(label.to_owned()).key(format!("{key}-label")).font(SMALL).color(fg()))
    };
    section("live", "1", "Live", bp)
        .child(prose(
            "live-p",
            "The same AVD under emu and under the Android SDK's emulator, on one Mac, taking the same input. Each screen is the device's own `screenrecord` stream.",
            BODY,
            fg(),
        ))
        .child(
            row()
                .key("live-row")
                .w_full()
                .justify_center()
                .gap(if bp.phone() { 12.0 } else { 32.0 })
                .mt(20.0)
                .items_start()
                .child(screen("live-emu", "emu (simee)", "emu"))
                .child(screen("live-sdk", "SDK emulator", "The SDK emulator")),
        )
        .child(centered("live-cap", "Figure 1. Live, when the demo Mac is streaming; otherwise each screen says offline.", SMALL, fg2()).mt(10.0))
}
