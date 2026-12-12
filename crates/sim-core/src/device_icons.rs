//! Device icons (#835): what each platform and form factor looks like as a small stroked
//! outline, in one place for every front end. The website's devices page and the desktop's
//! create-device window both draw from here, so the two never drift.
//!
//! An icon is either a drawing (an SVG path, for the kinds whose screen isn't the device: a car
//! for automotive, Apple Vision Pro, Android XR's glasses) or the device's screen at its natural
//! orientation: its aspect from the reference profile's pixels, its corners from the profile's
//! shape, and a hinge line on a foldable. Every size is in points inside a [`BOX`] × [`BOX`]
//! view box, stroked [`STROKE`] wide with round caps. No drawing code: each front end renders
//! the description with its own toolkit.

use crate::form_factor::{FormFactor, Kind, Profile, Shape};
use crate::platform::Platform;

/// The icon's square view box, in points.
pub const BOX: f32 = 56.0;

/// The outline's stroke width, in points.
pub const STROKE: f32 = 1.25;

/// The smallest a screen outline's side is drawn, so a very wide or tall screen stays visible.
pub const MIN_SIDE: f32 = 10.0;

/// How the hinge line falls short of the screen's height, in points (the outline's stroke and a
/// gap at each end).
pub const HINGE_INSET: f32 = 2.5;

/// What a device of one kind looks like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Icon {
    /// An SVG path (`d`) in the [`BOX`] view box, stroked with round caps.
    Drawn(&'static str),
    /// The screen's outline, centered in the box.
    Screen {
        width: f32,
        height: f32,
        /// The corner radius: half the short side for a round screen.
        radius: f32,
        /// A foldable's hinge: a vertical line through the middle.
        hinge: bool,
    },
}

/// The icon for a device with this profile.
pub fn icon(p: &Profile) -> Icon {
    if let Some(d) = drawing(p.kind.platform, p.kind.form_factor) {
        return Icon::Drawn(d);
    }
    let (w, h) = (p.width.max(1) as f32, p.height.max(1) as f32);
    let scale = BOX / w.max(h);
    let (width, height) = ((w * scale).max(MIN_SIDE), (h * scale).max(MIN_SIDE));
    let radius = match p.shape {
        Shape::Round => width.min(height) / 2.0,
        Shape::Rounded => (width.min(height) * 0.16).max(3.0),
        Shape::Rectangle => 1.5,
    };
    Icon::Screen { width, height, radius, hinge: p.fold.is_some() }
}

/// The icon for a new device of `kind`: its reference profile's.
pub fn for_kind(kind: Kind) -> Icon {
    icon(&kind.profile())
}

/// The drawing for a kind whose screen isn't the device, if it is one.
pub fn drawing(platform: Platform, form_factor: FormFactor) -> Option<&'static str> {
    match (platform, form_factor) {
        (_, FormFactor::Auto) => Some(CAR),
        (Platform::Ios, FormFactor::Vision) => Some(VISION_PRO),
        (Platform::Android, FormFactor::Vision) => Some(GLASSES),
        _ => None,
    }
}

/// A car from the side: body, windows and wheels.
pub const CAR: &str = "M4 36 L4 29 Q4 27 6 26.5 L13 25 L19 18.5 Q20.5 17 23 17 L34 17 Q36 17 37.5 18.5 L43 24.5 L50 26 \
                       Q52.5 26.8 52.5 29 L52.5 36 L46 36 A5 5 0 0 0 36 36 L20 36 A5 5 0 0 0 10 36 Z \
                       M21 24.5 L24 19.5 L29 19.5 L29 24.5 Z M31 19.5 L35 19.5 L39.5 24.5 L31 24.5 Z \
                       M37.5 36 A3.5 3.5 0 1 0 44.5 36 A3.5 3.5 0 1 0 37.5 36 Z \
                       M11.5 36 A3.5 3.5 0 1 0 18.5 36 A3.5 3.5 0 1 0 11.5 36 Z";

/// Apple Vision Pro from the front: the curved glass over the nose bridge, and the band's ends.
pub const VISION_PRO: &str = "M8 22 Q28 14 48 22 Q51 24 50.5 30 Q50 36 44 37.5 Q38 38.5 34 35 Q31 32 28 32 Q25 32 22 35 \
                              Q18 38.5 12 37.5 Q6 36 5.5 30 Q5 24 8 22 Z M10 24.5 Q28 18 46 24.5 \
                              M5.5 27 L1 29 M50.5 27 L55 29";

/// Glasses from the front: two lenses, the bridge and the temples.
pub const GLASSES: &str = "M8 21 L21 21 Q25 21 25 25 L25 31 Q25 35 21 35 L8 35 Q4 35 4 31 L4 25 Q4 21 8 21 Z \
                           M35 21 L48 21 Q52 21 52 25 L52 31 Q52 35 48 35 L35 35 Q31 35 31 31 L31 25 Q31 21 35 21 Z \
                           M25 25 Q28 22 31 25 M4 24 L1 21 M52 24 L55 21";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form_factor::matrix;

    /// The coordinates in a path, as the commands it uses (`M`, `L`, `Q`, `A`, `Z`) and numbers.
    fn tokens(d: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut num = String::new();
        for c in d.chars() {
            if c.is_ascii_digit() || c == '.' || (c == '-' && num.is_empty()) {
                num.push(c);
                continue;
            }
            if !num.is_empty() {
                out.push(std::mem::take(&mut num));
            }
            if c.is_ascii_alphabetic() {
                out.push(c.to_string());
            }
        }
        if !num.is_empty() {
            out.push(num);
        }
        out
    }

    /// Every pair the support matrix offers has an icon that fits the box, and an unsupported
    /// pair (none today) would still be drawable by its form factor.
    #[test]
    fn every_supported_pair_has_an_icon_inside_the_box() {
        let rows = matrix();
        assert_eq!(rows.len(), FormFactor::ALL.len() * Platform::ALL.len());
        for (ff, platform, kind) in rows {
            let Ok(kind) = kind else { continue };
            match for_kind(kind) {
                Icon::Drawn(d) => assert_eq!(drawing(platform, ff), Some(d), "{ff:?} on {platform:?}"),
                Icon::Screen { width, height, radius, hinge } => {
                    assert!(drawing(platform, ff).is_none(), "{ff:?} on {platform:?} has a drawing");
                    assert!(
                        (MIN_SIDE..=BOX + 1e-3).contains(&width) && (MIN_SIDE..=BOX + 1e-3).contains(&height),
                        "{ff:?} on {platform:?}"
                    );
                    assert!((width.max(height) - BOX).abs() < 1e-3, "the long side fills the box: {ff:?} on {platform:?}");
                    assert!(radius > 0.0 && radius <= width.min(height) / 2.0, "{ff:?} on {platform:?}");
                    assert_eq!(hinge, ff == FormFactor::Foldable, "{ff:?} on {platform:?}");
                }
            }
        }
    }

    /// The drawings use only the commands front ends render, with every coordinate in the box.
    #[test]
    fn drawings_stay_in_the_box() {
        for d in [CAR, VISION_PRO, GLASSES] {
            let t = tokens(d);
            assert!(t.first().is_some_and(|c| c == "M"), "starts with a move: {d}");
            let mut i = 0;
            while i < t.len() {
                let args = match t[i].as_str() {
                    "M" | "L" => 2,
                    "Q" => 4,
                    "A" => 7,
                    "Z" => 0,
                    other => panic!("unexpected `{other}` in {d}"),
                };
                for n in &t[i + 1..i + 1 + args] {
                    let v: f32 = n.parse().unwrap_or_else(|_| panic!("`{n}` is a number in {d}"));
                    assert!((0.0..=BOX).contains(&v), "{v} is outside the box in {d}");
                }
                i += 1 + args;
            }
        }
    }

    /// The shapes follow the profile: a round watch is a circle, a TV a wide rectangle, a phone
    /// a tall one with rounded corners.
    #[test]
    fn screens_follow_the_profile() {
        let k = |p, f| Kind::new(p, f).expect("supported");
        let Icon::Screen { width, height, radius, .. } = for_kind(k(Platform::Android, FormFactor::Watch)) else { panic!() };
        assert_eq!((width, height, radius), (BOX, BOX, BOX / 2.0));
        let Icon::Screen { width, height, radius, .. } = for_kind(k(Platform::Ios, FormFactor::Tv)) else { panic!() };
        assert!(width > height && radius == 1.5);
        let Icon::Screen { width, height, radius, .. } = for_kind(k(Platform::Ios, FormFactor::Phone)) else { panic!() };
        assert!(height > width && radius > 3.0);
    }
}
