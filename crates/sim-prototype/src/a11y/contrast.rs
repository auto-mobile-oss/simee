//! Host-side colors for the spec accessibility lint: the Material 3 baseline scheme a device falls
//! back to, a spec's role overrides, color compositing and WCAG contrast, ported from AutoMobile's
//! `prototypeContrast.ts` (kept local: this crate does not depend on sim-core).

use serde_json::Value;
use std::collections::HashMap;

/// The color mode a ratio was computed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Light,
    Dark,
}

impl Mode {
    pub const ALL: [Mode; 2] = [Mode::Light, Mode::Dark];

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Light => "light",
            Mode::Dark => "dark",
        }
    }
}

/// A color with channels 0..255 and alpha 0..1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

/// Role name to color, for one mode.
pub type Palette = HashMap<&'static str, Rgba>;
/// Role overrides a spec carries, by name (a name outside the baseline never reaches here).
type Overrides = Vec<(&'static str, Rgba)>;

const LIGHT: [(&str, u32); 36] = [
    ("primary", 0x6750a4),
    ("onPrimary", 0xffffff),
    ("primaryContainer", 0xeaddff),
    ("onPrimaryContainer", 0x4f378b),
    ("inversePrimary", 0xd0bcff),
    ("secondary", 0x625b71),
    ("onSecondary", 0xffffff),
    ("secondaryContainer", 0xe8def8),
    ("onSecondaryContainer", 0x4a4458),
    ("tertiary", 0x7d5260),
    ("onTertiary", 0xffffff),
    ("tertiaryContainer", 0xffd8e4),
    ("onTertiaryContainer", 0x633b48),
    ("background", 0xfef7ff),
    ("onBackground", 0x1d1b20),
    ("surface", 0xfef7ff),
    ("onSurface", 0x1d1b20),
    ("surfaceVariant", 0xe7e0ec),
    ("onSurfaceVariant", 0x49454f),
    ("surfaceTint", 0x6750a4),
    ("inverseSurface", 0x322f35),
    ("inverseOnSurface", 0xf5eff7),
    ("error", 0xb3261e),
    ("onError", 0xffffff),
    ("errorContainer", 0xf9dedc),
    ("onErrorContainer", 0x410e0b),
    ("outline", 0x79747e),
    ("outlineVariant", 0xcac4d0),
    ("scrim", 0x000000),
    ("surfaceBright", 0xfef7ff),
    ("surfaceDim", 0xded8e1),
    ("surfaceContainerLowest", 0xffffff),
    ("surfaceContainerLow", 0xf7f2fa),
    ("surfaceContainer", 0xf3edf7),
    ("surfaceContainerHigh", 0xece6f0),
    ("surfaceContainerHighest", 0xe6e0e9),
];

const DARK: [(&str, u32); 36] = [
    ("primary", 0xd0bcff),
    ("onPrimary", 0x381e72),
    ("primaryContainer", 0x4f378b),
    ("onPrimaryContainer", 0xeaddff),
    ("inversePrimary", 0x6750a4),
    ("secondary", 0xccc2dc),
    ("onSecondary", 0x332d41),
    ("secondaryContainer", 0x4a4458),
    ("onSecondaryContainer", 0xe8def8),
    ("tertiary", 0xefb8c8),
    ("onTertiary", 0x492532),
    ("tertiaryContainer", 0x633b48),
    ("onTertiaryContainer", 0xffd8e4),
    ("background", 0x141218),
    ("onBackground", 0xe6e0e9),
    ("surface", 0x141218),
    ("onSurface", 0xe6e0e9),
    ("surfaceVariant", 0x49454f),
    ("onSurfaceVariant", 0xcac4d0),
    ("surfaceTint", 0xd0bcff),
    ("inverseSurface", 0xe6e0e9),
    ("inverseOnSurface", 0x322f35),
    ("error", 0xf2b8b5),
    ("onError", 0x601410),
    ("errorContainer", 0x8c1d18),
    ("onErrorContainer", 0xf9dedc),
    ("outline", 0x938f99),
    ("outlineVariant", 0x49454f),
    ("scrim", 0x000000),
    ("surfaceBright", 0x3b383e),
    ("surfaceDim", 0x141218),
    ("surfaceContainerLowest", 0x0f0d13),
    ("surfaceContainerLow", 0x1d1b20),
    ("surfaceContainer", 0x211f26),
    ("surfaceContainerHigh", 0x2b2930),
    ("surfaceContainerHighest", 0x36343b),
];

fn baseline(mode: Mode) -> &'static [(&'static str, u32)] {
    match mode {
        Mode::Light => &LIGHT,
        Mode::Dark => &DARK,
    }
}

/// `#RRGGBB` or `#AARRGGBB`, the spec's Android-style hex; anything else is `None`.
pub fn parse_hex(value: &str) -> Option<Rgba> {
    let digits = value.strip_prefix('#')?;
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) || !matches!(digits.len(), 6 | 8) {
        return None;
    }
    let (alpha, rgb) = digits.split_at(digits.len() - 6);
    let rgb = u32::from_str_radix(rgb, 16).ok()?;
    let alpha = if alpha.is_empty() { 1.0 } else { f64::from(u32::from_str_radix(alpha, 16).ok()?) / 255.0 };
    Some(Rgba { a: alpha, ..from_int(rgb) })
}

fn from_int(value: u32) -> Rgba {
    let channel = |shift: u32| f64::from((value >> shift) & 0xff);
    Rgba { r: channel(16), g: channel(8), b: channel(0), a: 1.0 }
}

fn colors(spec: &Value) -> Option<&serde_json::Map<String, Value>> {
    spec.get("theme")?.get("colors")?.as_object()
}

/// A spec's explicit role colors for one mode, in paint order: flat overrides hold in both modes,
/// and the mode's own map is painted over them.
fn role_overrides(spec: &Value, mode: Mode) -> Overrides {
    let flat = colors(spec);
    let own = flat.and_then(|colors| colors.get(mode.as_str())).and_then(Value::as_object);
    [flat, own].into_iter().flatten().flat_map(overrides_of).collect()
}

fn overrides_of(colors: &serde_json::Map<String, Value>) -> Overrides {
    colors
        .iter()
        .filter_map(|(role, value)| {
            let (name, _) = LIGHT.iter().find(|(name, _)| name == role)?;
            Some((*name, parse_hex(value.as_str()?)?))
        })
        .collect()
}

/// Role colors a spec resolves to in one mode. A seed or device source makes the device derive its
/// own scheme, which the host does not reproduce, so only explicitly overridden roles are known then.
pub fn role_palette(spec: &Value, mode: Mode) -> Palette {
    let derived = colors(spec).is_some_and(|colors| colors.contains_key("seed") || colors.contains_key("source"));
    let mut palette: Palette =
        if derived { Palette::new() } else { baseline(mode).iter().map(|&(role, value)| (role, from_int(value))).collect() };
    palette.extend(role_overrides(spec, mode));
    palette
}

/// A color slot (hex, role or `{light, dark}` pair) in one mode, or `None` when unknown.
pub fn resolve_color(value: &Value, mode: Mode, palette: &Palette) -> Option<Rgba> {
    let token = value.get(mode.as_str()).filter(|token| !token.is_null()).unwrap_or(value);
    let token = token.as_str()?;
    if token.starts_with('#') { parse_hex(token) } else { palette.get(token).copied() }
}

/// `over` painted on an opaque `under`.
pub fn composite(over: Rgba, under: Rgba) -> Rgba {
    let mix = |top: f64, bottom: f64| top * over.a + bottom * (1.0 - over.a);
    Rgba { r: mix(over.r, under.r), g: mix(over.g, under.g), b: mix(over.b, under.b), a: 1.0 }
}

fn channel(value: f64) -> f64 {
    let srgb = value / 255.0;
    if srgb <= 0.03928 { srgb / 12.92 } else { ((srgb + 0.055) / 1.055).powf(2.4) }
}

/// WCAG relative luminance, 0 (black) to 1 (white).
pub fn luminance(color: Rgba) -> f64 {
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

/// WCAG 2.x contrast ratio of two opaque colors, 1..21.
pub fn contrast_ratio(first: Rgba, second: Rgba) -> f64 {
    let (a, b) = (luminance(first), luminance(second));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_has_alpha_first() {
        assert_eq!(parse_hex("#80FF0000"), Some(Rgba { r: 255.0, g: 0.0, b: 0.0, a: 128.0 / 255.0 }));
        assert_eq!(parse_hex("red"), None);
        assert_eq!(parse_hex("#FFFFF"), None);
        assert_eq!(parse_hex("#FFFFFFF"), None);
    }

    #[test]
    fn black_on_white_is_21() {
        let ratio = contrast_ratio(parse_hex("#000000").expect("set"), parse_hex("#FFFFFF").expect("set"));
        assert!((ratio - 21.0).abs() < 1e-5);
    }

    #[test]
    fn baselines_cover_the_same_roles() {
        assert!(LIGHT.iter().zip(DARK.iter()).all(|(light, dark)| light.0 == dark.0));
    }
}
