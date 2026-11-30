//! Demos: emu and the SDK's emulator live, side by side, then the desktop window and its 3D
//! device view as figures.
//!
//! The live figures are boxes this page keys `live-emu` and `live-sdk`; `public/live.js` lays a
//! video over each and plays the relay's stream for it (`website/media`, fed by
//! `scripts/live-demo.sh`). Rune's canvas can't hold a video, so the box is all Rune draws.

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

/// The 3D device view's figures: the image under `docs/`, its alt text and caption. Each is the
/// desktop's headless scene with the view on (`SIMEE_VIEW=3d simee-desktop --snap … --scene <scene>
/// --scale 1.5`), so they change only when someone renders them again.
const BODIES: &[(&str, &str, &str)] = &[
    ("desktop-3d-iphone.png", "An iPhone 17 Pro in the 3D view", "An iPhone 17 Pro, its live screen on the body's screen face."),
    ("desktop-3d-pixel.png", "A Pixel 9 Pro in the 3D view", "A Pixel 9 Pro on emu."),
    (
        "desktop-3d-foldable.png",
        "A Pixel Fold half-opened in the 3D view",
        "A Pixel Fold half-opened. The bar under the stage moves the hinge; Close and Open sweep it.",
    ),
    (
        "desktop-3d-duo.png",
        "An iPhone Duo half-opened in the 3D view",
        "An iPhone Duo, iOS's foldable, half-opened on the same hinge control.",
    ),
    ("desktop-3d-apple-watch.png", "An Apple Watch in the 3D view", "An Apple Watch on its band."),
    ("desktop-3d-wear-os.png", "A round Wear OS watch in the 3D view", "A round Wear OS watch on emu."),
    ("desktop-3d-ipad.png", "An iPad Pro in the 3D view", "An iPad Pro 11-inch."),
    ("desktop-3d-android-tv.png", "An Android TV on its stand in the 3D view", "Android TV on its stand."),
    (
        "desktop-3d-carplay.png",
        "An iPhone beside its CarPlay head unit in the 3D view",
        "An iPhone and its CarPlay head unit in one scene.",
    ),
    ("desktop-3d-vision-pro.png", "An Apple Vision Pro headset in the 3D view", "Apple Vision Pro."),
];

pub fn page(s: &State, cx: &Cx<State>, bp: Bp) -> El {
    let first = if LIVE { 2 } else { 1 };
    let figure = |n: usize, name: &str, alt: &str, cap: &str, aspect: f32| {
        col()
            .key(format!("fig{n}"))
            .role("figure")
            .w_full()
            .mt(28.0)
            .child(shot(s, cx, name, alt, aspect))
            .child(centered(&format!("fig{n}-cap"), &format!("Figure {n}. {cap}"), SMALL, fg2()).mt(8.0))
    };
    let number = |n: u32| if LIVE { (n + 1).to_string() } else { n.to_string() };
    let mut bodies = section("bodies", &number(2), "The 3D device view", bp).child(prose(
        "bodies-p",
        "⌘3, or the toolbar's cube, turns the screen into the device: a body built to the maker's published size, with the live screen on it. Drag to turn it; ⌘1, ⌘2, ⌘4 and ⌘5 are the 3/4, front, side and back views, and ⌘0 brings it face on. Every form factor has a body.",
        BODY,
        fg(),
    ));
    for (i, (name, alt, cap)) in BODIES.iter().enumerate() {
        bodies = bodies.child(figure(first + 2 + i, name, alt, cap, 2010.0 / 1305.0));
    }
    col()
        .key("demos")
        .w_full()
        .pt(if bp.phone() { 28.0 } else { 44.0 })
        .child(text("Demos").key("demos-h1").role("heading").level(1).font(bp.title()).color(fg()).wrap())
        .child(if LIVE { live(bp) } else { col().key("live-off") })
        .child(
            section("window", &number(1), "The desktop window", bp)
                .child(figure(
                    first,
                    "desktop.png",
                    "The desktop window with iOS and Android devices",
                    "iOS and Android devices in one list, an iPhone on the stage and the Tools pane beside it.",
                    2680.0 / 1740.0,
                ))
                .child(figure(
                    first + 1,
                    "desktop-android.png",
                    "The desktop window with an Android device",
                    "An Android phone on emu, simee's emulator, with its boot log and tools.",
                    2680.0 / 1740.0,
                )),
        )
        .child(bodies.child(link_text("demos-more", "The desktop window's controls and shortcuts", "/docs/desktop/", BODY).mt(24.0)))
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
