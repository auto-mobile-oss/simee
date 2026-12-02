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

/// Pixel 9: a satin aluminum frame and a polished glass back, each in the color.
pub const PIXEL_9: [Colorway; 4] = [
    way("Porcelain", Surface::Aluminum, [0.70, 0.66, 0.58], Surface::Glass, [0.80, 0.76, 0.67]),
    way("Obsidian", Surface::Aluminum, [0.075, 0.076, 0.082], Surface::Glass, [0.008, 0.0085, 0.010]),
    way("Wintergreen", Surface::Aluminum, [0.48, 0.58, 0.48], Surface::Glass, [0.56, 0.69, 0.54]),
    way("Peony", Surface::Aluminum, [0.78, 0.36, 0.48], Surface::Glass, [0.88, 0.42, 0.56]),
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

/// One metal for the band and the back (an aluminum unibody, a watch case).
const fn solid(name: &'static str, metal: Surface, color: [f32; 3]) -> Colorway {
    way(name, metal, color, metal, color)
}

/// A watch case: [`solid`] under a crystal that curves down to the case.
const fn case(name: &'static str, metal: Surface, color: [f32; 3]) -> Colorway {
    Colorway { name, finish: Finish::new(metal, color, metal, color).wrapped() }
}

// --- Watches (#1470) ---

const JET_BLACK: Colorway = case("Jet Black", Surface::Polished, [0.012, 0.012, 0.014]);
const ROSE_GOLD: Colorway = case("Rose Gold", Surface::Aluminum, [0.78, 0.56, 0.48]);
const WATCH_SILVER: Colorway = case("Silver", Surface::Aluminum, [0.70, 0.70, 0.71]);
const NATURAL_TITANIUM: Colorway = case("Natural Titanium", Surface::Polished, [0.58, 0.56, 0.52]);
const GOLD_TITANIUM: Colorway = case("Gold Titanium", Surface::Polished, [0.72, 0.56, 0.34]);
const SLATE_TITANIUM: Colorway = case("Slate Titanium", Surface::Polished, [0.13, 0.13, 0.14]);
const STARLIGHT: Colorway = case("Starlight", Surface::Aluminum, [0.70, 0.67, 0.61]);
const MIDNIGHT: Colorway = case("Midnight", Surface::Aluminum, [0.035, 0.040, 0.055]);

/// Apple Watch Series 10: aluminum (Jet Black polished, Rose Gold, Silver) and polished titanium,
/// natural titanium first.
pub const APPLE_WATCH_SERIES_10: [Colorway; 6] = [NATURAL_TITANIUM, JET_BLACK, ROSE_GOLD, WATCH_SILVER, GOLD_TITANIUM, SLATE_TITANIUM];

/// Apple Watch Series 11: Jet Black, Space Gray, Silver and Rose Gold aluminum, and polished titanium.
pub const APPLE_WATCH_SERIES_11: [Colorway; 7] = [
    JET_BLACK,
    case("Space Gray", Surface::Aluminum, [0.16, 0.165, 0.17]),
    WATCH_SILVER,
    ROSE_GOLD,
    NATURAL_TITANIUM,
    GOLD_TITANIUM,
    SLATE_TITANIUM,
];

/// Apple Watch Ultra 2 and 3: brushed titanium under a flat sapphire crystal (no wrap).
pub const APPLE_WATCH_ULTRA: [Colorway; 2] =
    [solid("Natural", Surface::Titanium, [0.50, 0.48, 0.44]), solid("Black", Surface::Titanium, [0.035, 0.035, 0.038])];

/// Apple Watch SE 3: Midnight and Starlight aluminum, Starlight first.
pub const APPLE_WATCH_SE_3: [Colorway; 2] = [STARLIGHT, MIDNIGHT];

/// Apple Watch SE (2nd generation): Starlight, Midnight and Silver aluminum.
pub const APPLE_WATCH_SE_2: [Colorway; 3] = [STARLIGHT, MIDNIGHT, WATCH_SILVER];

const POLISHED_SILVER: Colorway = case("Polished Silver", Surface::Polished, [0.66, 0.66, 0.67]);
const MATTE_BLACK: Colorway = case("Matte Black", Surface::Aluminum, [0.030, 0.030, 0.033]);

/// A round Wear OS watch the size of a Pixel Watch 3 (41mm): its aluminum cases.
pub const PIXEL_WATCH_41: [Colorway; 3] = [POLISHED_SILVER, MATTE_BLACK, case("Champagne Gold", Surface::Polished, [0.74, 0.62, 0.46])];

/// A round Wear OS watch the size of a Pixel Watch 3 (45mm): its aluminum cases.
pub const PIXEL_WATCH_45: [Colorway; 3] = [POLISHED_SILVER, MATTE_BLACK, case("Matte Hazel", Surface::Aluminum, [0.22, 0.25, 0.22])];

/// A square Wear OS watch: polished silver or matte black aluminum.
pub const WEAR_SQUARE: [Colorway; 2] = [POLISHED_SILVER, MATTE_BLACK];

// --- iPads (#1470): one anodized aluminum enclosure, band and back alike ---

const IPAD_SILVER: Colorway = solid("Silver", Surface::Aluminum, [0.74, 0.74, 0.75]);
const IPAD_STARLIGHT: Colorway = solid("Starlight", Surface::Aluminum, [0.70, 0.66, 0.60]);
const IPAD_SPACE_GRAY: Colorway = solid("Space Gray", Surface::Aluminum, [0.20, 0.205, 0.21]);
const IPAD_AIR_BLUE: Colorway = solid("Blue", Surface::Aluminum, [0.42, 0.50, 0.60]);
const IPAD_PURPLE: Colorway = solid("Purple", Surface::Aluminum, [0.50, 0.45, 0.58]);

/// iPad Pro (M4): Space Black and Silver.
pub const IPAD_PRO: [Colorway; 2] = [solid("Space Black", Surface::Aluminum, [0.055, 0.055, 0.06]), IPAD_SILVER];

/// iPad Pro 13-inch (M4): Silver first.
pub const IPAD_PRO_13: [Colorway; 2] = [IPAD_PRO[1], IPAD_PRO[0]];

/// iPad Air 11-inch (M3): Blue, Purple, Starlight and Space Gray.
pub const IPAD_AIR_11: [Colorway; 4] = [IPAD_AIR_BLUE, IPAD_PURPLE, IPAD_STARLIGHT, IPAD_SPACE_GRAY];

/// iPad Air 13-inch (M3): Starlight first.
pub const IPAD_AIR_13: [Colorway; 4] = [IPAD_STARLIGHT, IPAD_AIR_BLUE, IPAD_PURPLE, IPAD_SPACE_GRAY];

/// iPad mini (A17 Pro): Purple, Blue, Starlight and Space Gray.
pub const IPAD_MINI: [Colorway; 4] = [
    solid("Purple", Surface::Aluminum, [0.38, 0.36, 0.48]),
    solid("Blue", Surface::Aluminum, [0.40, 0.48, 0.58]),
    IPAD_STARLIGHT,
    IPAD_SPACE_GRAY,
];

/// iPad (A16): Silver, Blue, Pink and Yellow.
pub const IPAD_A16: [Colorway; 4] = [
    IPAD_SILVER,
    solid("Blue", Surface::Aluminum, [0.38, 0.55, 0.72]),
    solid("Pink", Surface::Aluminum, [0.85, 0.48, 0.55]),
    solid("Yellow", Surface::Aluminum, [0.90, 0.78, 0.36]),
];

// --- Foldables (#1470) ---

/// Surface Duo: Glacier, white glass on both outer faces round a white band.
pub const SURFACE_DUO: [Colorway; 1] = [way("Glacier", Surface::Plastic, [0.74, 0.74, 0.74], Surface::Glass, [0.80, 0.80, 0.80])];

/// iPhone Duo (no product: a simulator device type): an aluminum unibody in the iPhone 17 Pro's
/// colors.
pub const IPHONE_DUO: [Colorway; 3] = [
    solid("Silver", Surface::Aluminum, [0.74, 0.74, 0.75]),
    solid("Cosmic Orange", Surface::Aluminum, [0.80, 0.22, 0.045]),
    solid("Deep Blue", Surface::Aluminum, [0.14, 0.20, 0.36]),
];

// --- XR (#1470) ---

/// The SDK's Android XR headset, drawn after the first one sold (Samsung Galaxy XR): Silver
/// Shadow, a satin silver frame round a glossy black visor.
pub const XR_HEADSET: [Colorway; 1] = [solid("Silver Shadow", Surface::Aluminum, [0.40, 0.41, 0.43])];

/// The SDK's AI glasses (no product): molded acetate frames, black or tortoise brown.
pub const AI_GLASSES: [Colorway; 2] = [
    way("Black", Surface::Plastic, [0.014, 0.014, 0.016], Surface::Plastic, [0.014, 0.014, 0.016]),
    way("Tortoise", Surface::Plastic, [0.11, 0.055, 0.025], Surface::Plastic, [0.11, 0.055, 0.025]),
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
        "Apple-Watch-Series-10-46mm" | "Apple-Watch-Series-10-42mm" => &APPLE_WATCH_SERIES_10,
        "Apple-Watch-Series-11-46mm" | "Apple-Watch-Series-11-42mm" => &APPLE_WATCH_SERIES_11,
        "Apple-Watch-Ultra-2-49mm" | "Apple-Watch-Ultra-3-49mm" => &APPLE_WATCH_ULTRA,
        "Apple-Watch-SE-3-44mm" | "Apple-Watch-SE-3-40mm" => &APPLE_WATCH_SE_3,
        "Apple-Watch-SE-44mm-2nd-generation" | "Apple-Watch-SE-40mm-2nd-generation" => &APPLE_WATCH_SE_2,
        "wearos_small_round" => &PIXEL_WATCH_41,
        "wearos_large_round" | "wearos_xl_round" => &PIXEL_WATCH_45,
        "wearos_square" | "wearos_rect" => &WEAR_SQUARE,
        "iPad-Pro-11-inch-M4" => &IPAD_PRO,
        "iPad-Pro-13-inch-M4" => &IPAD_PRO_13,
        "iPad-Air-11-inch-M3" => &IPAD_AIR_11,
        "iPad-Air-13-inch-M3" => &IPAD_AIR_13,
        "iPad-mini-A17-Pro" => &IPAD_MINI,
        "iPad-A16" => &IPAD_A16,
        "surface_duo" => &SURFACE_DUO,
        "iPhone-Duo" => &IPHONE_DUO,
        "xr_headset_device" => &XR_HEADSET,
        "ai_glasses_device" => &AI_GLASSES,
        _ => &[],
    }
}
