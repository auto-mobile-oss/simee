//! The colors a maker sells each body in (#1469), as a table: a row's [`Finish`] is its first
//! colorway, and a front end that offers other colors (#1471: per-device case colors) picks from
//! [`colorways`]. Colors are linear RGB, read off the maker's product photos (an estimate: no maker
//! publishes them as numbers).

use super::{Finish, Surface};

/// One color a device is sold in: its name as the maker sells it, and what it is made of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colorway {
    pub name: &'static str,
    pub finish: Finish,
}

const fn way(name: &'static str, frame: Surface, frame_color: [f32; 3], back: Surface, back_color: [f32; 3]) -> Colorway {
    Colorway { name, finish: Finish::new(frame, frame_color, back, back_color) }
}

/// Pixel 9: a satin aluminum frame and a matte glass back, each in the color.
pub const PIXEL_9: [Colorway; 4] = [
    way("Porcelain", Surface::Aluminum, [0.70, 0.66, 0.58], Surface::MatteGlass, [0.80, 0.76, 0.67]),
    way("Obsidian", Surface::Aluminum, [0.075, 0.076, 0.082], Surface::MatteGlass, [0.008, 0.0085, 0.010]),
    way("Wintergreen", Surface::Aluminum, [0.48, 0.58, 0.48], Surface::MatteGlass, [0.56, 0.69, 0.54]),
    way("Peony", Surface::Aluminum, [0.78, 0.36, 0.48], Surface::MatteGlass, [0.88, 0.42, 0.56]),
];

/// Pixel 9 Pro and Pro XL: a polished aluminum frame and a matte glass back.
pub const PIXEL_9_PRO: [Colorway; 4] = [
    way("Hazel", Surface::Polished, [0.34, 0.37, 0.32], Surface::MatteGlass, [0.25, 0.28, 0.24]),
    way("Obsidian", Surface::Polished, [0.11, 0.11, 0.115], Surface::MatteGlass, [0.020, 0.021, 0.024]),
    way("Porcelain", Surface::Polished, [0.74, 0.70, 0.62], Surface::MatteGlass, [0.80, 0.77, 0.69]),
    way("Rose Quartz", Surface::Polished, [0.78, 0.55, 0.50], Surface::MatteGlass, [0.85, 0.62, 0.58]),
];

/// Pixel 9 Pro XL: the Pro's colors, Obsidian first.
pub const PIXEL_9_PRO_XL: [Colorway; 4] = [PIXEL_9_PRO[1], PIXEL_9_PRO[2], PIXEL_9_PRO[0], PIXEL_9_PRO[3]];

/// Pixel 8: a satin aluminum frame and a glossy glass back.
pub const PIXEL_8: [Colorway; 4] = [
    way("Obsidian", Surface::Aluminum, [0.06, 0.06, 0.065], Surface::Glass, [0.016, 0.017, 0.02]),
    way("Hazel", Surface::Aluminum, [0.26, 0.29, 0.25], Surface::Glass, [0.22, 0.25, 0.21]),
    way("Rose", Surface::Aluminum, [0.80, 0.58, 0.52], Surface::Glass, [0.86, 0.64, 0.58]),
    way("Mint", Surface::Aluminum, [0.58, 0.76, 0.64], Surface::Glass, [0.64, 0.82, 0.70]),
];

/// Pixel 8 Pro: a polished aluminum frame and a matte glass back.
pub const PIXEL_8_PRO: [Colorway; 4] = [
    way("Porcelain", Surface::Polished, [0.66, 0.64, 0.60], Surface::MatteGlass, [0.70, 0.67, 0.61]),
    way("Obsidian", Surface::Polished, [0.10, 0.10, 0.105], Surface::MatteGlass, [0.018, 0.019, 0.022]),
    way("Bay", Surface::Polished, [0.36, 0.52, 0.72], Surface::MatteGlass, [0.42, 0.58, 0.80]),
    way("Mint", Surface::Polished, [0.58, 0.76, 0.64], Surface::MatteGlass, [0.64, 0.82, 0.70]),
];

/// Pixel Fold: a polished aluminum frame and a matte glass back.
pub const PIXEL_FOLD: [Colorway; 2] = [
    way("Porcelain", Surface::Polished, [0.66, 0.64, 0.60], Surface::MatteGlass, [0.74, 0.71, 0.64]),
    way("Obsidian", Surface::Polished, [0.10, 0.10, 0.105], Surface::MatteGlass, [0.018, 0.019, 0.022]),
];

/// Pixel 9 Pro Fold: a polished aluminum frame and a matte glass back.
pub const PIXEL_9_PRO_FOLD: [Colorway; 2] = [
    way("Porcelain", Surface::Polished, [0.74, 0.70, 0.62], Surface::MatteGlass, [0.80, 0.77, 0.69]),
    way("Obsidian", Surface::Polished, [0.11, 0.11, 0.115], Surface::MatteGlass, [0.010, 0.011, 0.013]),
];

/// Pixel Tablet: one aluminum shell under a matte nano-ceramic coating, frame and back alike.
pub const PIXEL_TABLET: [Colorway; 3] = [
    way("Porcelain", Surface::MatteGlass, [0.72, 0.69, 0.62], Surface::MatteGlass, [0.74, 0.71, 0.64]),
    way("Hazel", Surface::MatteGlass, [0.22, 0.25, 0.22], Surface::MatteGlass, [0.23, 0.26, 0.23]),
    way("Rose", Surface::MatteGlass, [0.80, 0.60, 0.55], Surface::MatteGlass, [0.82, 0.62, 0.57]),
];

/// The colors the table's row `id` is sold in, its own finish first; empty for a body the table
/// has no colors for (a generic body, a body of another maker).
pub fn colorways(id: &str) -> &'static [Colorway] {
    match id {
        "pixel_9" => &PIXEL_9,
        "pixel_9_pro" => &PIXEL_9_PRO,
        "pixel_9_pro_xl" => &PIXEL_9_PRO_XL,
        "pixel_8" => &PIXEL_8,
        "pixel_8_pro" => &PIXEL_8_PRO,
        "pixel_fold" => &PIXEL_FOLD,
        "pixel_9_pro_fold" => &PIXEL_9_PRO_FOLD,
        "pixel_tablet" => &PIXEL_TABLET,
        _ => &[],
    }
}
