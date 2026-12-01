//! A device's case color (#1471): the real finishes each body is sold in, a custom color, and the
//! choice kept per device. The 3D view draws a body with the [`Finish`] the choice resolves to
//! ([`resolve`]); the body's own finish is the default, so a device nobody set looks as it always
//! did. The choice only changes how the device is drawn, never its frames.
//!
//! Colors here are sRGB bytes (what a maker's color name looks like); a [`Finish`] holds linear
//! RGB, converted on the way in. A choice keeps the body's own surfaces (aluminum, glass, ...) and
//! swaps the colors, so a body's look stays its own and only its color changes.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::body::{Body, Finish};
use crate::form_factor::FormFactor;
use crate::hostfs::OpenOptionsExt as _;

/// The name of the body's own finish.
pub const DEFAULT: &str = "default";

/// One finish a body is offered in: sRGB bytes for the band and the back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Swatch {
    pub id: &'static str,
    pub label: &'static str,
    pub frame: [u8; 3],
    pub back: [u8; 3],
}

const fn sw(id: &'static str, label: &'static str, frame: u32, back: u32) -> Swatch {
    Swatch { id, label, frame: hex(frame), back: hex(back) }
}

const fn hex(c: u32) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

const IPHONE_17_PRO: &[Swatch] = &[
    sw("silver", "Silver", 0xc9cacc, 0xc9cacc),
    sw("cosmic-orange", "Cosmic Orange", 0xe3722f, 0xe3722f),
    sw("deep-blue", "Deep Blue", 0x3c4d6c, 0x3c4d6c),
];
const IPHONE_17: &[Swatch] = &[
    sw("black", "Black", 0x2b2c2e, 0x1c1d1f),
    sw("white", "White", 0xe9e8e4, 0xeeede9),
    sw("mist-blue", "Mist Blue", 0x8da1bd, 0x9fb3cb),
    sw("sage", "Sage", 0x9aa88e, 0xaab79d),
    sw("lavender", "Lavender", 0xb7a8cc, 0xc4b7d6),
];
const IPHONE_AIR: &[Swatch] = &[
    sw("space-black", "Space Black", 0x2e2f31, 0x232426),
    sw("cloud-white", "Cloud White", 0xe6e6e3, 0xeeeeeb),
    sw("light-gold", "Light Gold", 0xd8c8a7, 0xe2d4b6),
    sw("sky-blue", "Sky Blue", 0xa9c3d8, 0xbbd0e1),
];
const IPHONE: &[Swatch] = &[
    sw("black", "Black", 0x2b2c2e, 0x1c1d1f),
    sw("white", "White", 0xe9e8e4, 0xeeede9),
    sw("pink", "Pink", 0xe7b9c4, 0xedc6cf),
    sw("teal", "Teal", 0x6e9c9a, 0x7fa9a7),
    sw("ultramarine", "Ultramarine", 0x4a5fc4, 0x5a6fd0),
];
const IPHONE_16_PRO: &[Swatch] = &[
    sw("black-titanium", "Black Titanium", 0x3a3a3c, 0x2e2e30),
    sw("white-titanium", "White Titanium", 0xd8d6d0, 0xe0ded8),
    sw("natural-titanium", "Natural Titanium", 0xb5aea3, 0xbfb8ac),
    sw("desert-titanium", "Desert Titanium", 0xbfa48f, 0xc9b09c),
];
const PIXEL_9: &[Swatch] = &[
    sw("obsidian", "Obsidian", 0x2f3033, 0x1c1d1f),
    sw("porcelain", "Porcelain", 0xcdc6b8, 0xe0d9cb),
    sw("wintergreen", "Wintergreen", 0xa9c1b3, 0xb8cdc0),
    sw("peony", "Peony", 0xe3b8c0, 0xecc8cf),
];
const PIXEL_9_PRO: &[Swatch] = &[
    sw("obsidian", "Obsidian", 0x2f3033, 0x1c1d1f),
    sw("porcelain", "Porcelain", 0xcdc6b8, 0xe0d9cb),
    sw("hazel", "Hazel", 0x8e9b8a, 0x6f7d6c),
    sw("rose-quartz", "Rose Quartz", 0xd9b4b4, 0xe4c6c6),
];
const PIXEL_8: &[Swatch] =
    &[sw("obsidian", "Obsidian", 0x2f3033, 0x1c1d1f), sw("hazel", "Hazel", 0x8e9b8a, 0x7b8977), sw("rose", "Rose", 0xe3b9b9, 0xedc9c9)];
const PIXEL_8_PRO: &[Swatch] = &[
    sw("obsidian", "Obsidian", 0x2f3033, 0x1c1d1f),
    sw("porcelain", "Porcelain", 0xcdc6b8, 0xe0d9cb),
    sw("bay", "Bay", 0xa7bfd0, 0xb8cddb),
];
const IPAD: &[Swatch] = &[
    sw("space-gray", "Space Gray", 0x6b6c70, 0x6b6c70),
    sw("silver", "Silver", 0xd7d8da, 0xd7d8da),
    sw("blue", "Blue", 0x8aa6c6, 0x8aa6c6),
    sw("purple", "Purple", 0xb8a8d0, 0xb8a8d0),
    sw("starlight", "Starlight", 0xe3ddd0, 0xe3ddd0),
];
const APPLE_WATCH: &[Swatch] = &[
    sw("jet-black", "Jet Black", 0x1b1b1d, 0x1b1b1d),
    sw("silver", "Silver", 0xd6d7d9, 0xd6d7d9),
    sw("rose-gold", "Rose Gold", 0xe0b9a8, 0xe0b9a8),
    sw("space-gray", "Space Gray", 0x62646a, 0x62646a),
    sw("gold", "Gold", 0xd9c39a, 0xd9c39a),
];
const APPLE_WATCH_ULTRA: &[Swatch] =
    &[sw("natural", "Natural Titanium", 0xb4aea4, 0xb4aea4), sw("black", "Black Titanium", 0x2a2a2c, 0x2a2a2c)];
const PIXEL_WATCH: &[Swatch] = &[
    sw("matte-black", "Matte Black", 0x26272a, 0x26272a),
    sw("polished-silver", "Polished Silver", 0xd3d4d6, 0xd3d4d6),
    sw("champagne-gold", "Champagne Gold", 0xd8c6a0, 0xd8c6a0),
];
/// A body with no maker's list: plain case colors.
const GENERIC: &[Swatch] = &[
    sw("graphite", "Graphite", 0x3a3b3f, 0x25262a),
    sw("silver", "Silver", 0xc9cacc, 0xdcdcde),
    sw("gold", "Gold", 0xd8c39a, 0xe3d3b0),
    sw("blue", "Blue", 0x4f6f9f, 0x5f7fae),
    sw("red", "Red", 0xb3322e, 0xc2423d),
];

/// The finishes `body` is offered in. A body whose maker sells one finish has none: only its own
/// ([`DEFAULT`]) and a custom color apply (a TV, a head unit, a headset).
pub fn swatches(body: &Body) -> &'static [Swatch] {
    let id = body.id.as_str();
    match body.form_factor {
        FormFactor::Phone | FormFactor::Foldable if id.starts_with("pixel_") => match id {
            "pixel_9" => PIXEL_9,
            "pixel_8" => PIXEL_8,
            "pixel_8_pro" => PIXEL_8_PRO,
            _ if id.starts_with("pixel_9") => PIXEL_9_PRO,
            _ => GENERIC,
        },
        FormFactor::Phone if id.starts_with("iPhone-17-Pro") || id.starts_with("iPhone-18-Pro") => IPHONE_17_PRO,
        FormFactor::Phone if id == "iPhone-17" => IPHONE_17,
        FormFactor::Phone if id == "iPhone-Air" => IPHONE_AIR,
        FormFactor::Phone if id.starts_with("iPhone-16-Pro") => IPHONE_16_PRO,
        FormFactor::Phone if id.starts_with("iPhone-") => IPHONE,
        FormFactor::Tablet if id.starts_with("iPad") => IPAD,
        FormFactor::Watch if id.contains("Ultra") => APPLE_WATCH_ULTRA,
        FormFactor::Watch if id.starts_with("Apple-Watch") => APPLE_WATCH,
        FormFactor::Watch if id.starts_with("wearos") => PIXEL_WATCH,
        FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable | FormFactor::Watch => GENERIC,
        FormFactor::Tv | FormFactor::Auto | FormFactor::Vision => &[],
    }
}

/// Whether some body is offered a finish by this id (what a device's choice may name before its
/// body is known).
pub fn known(id: &str) -> bool {
    ALL.iter().any(|set| set.iter().any(|s| s.id == id))
}

const ALL: &[&[Swatch]] = &[
    IPHONE_17_PRO,
    IPHONE_17,
    IPHONE_AIR,
    IPHONE,
    IPHONE_16_PRO,
    PIXEL_9,
    PIXEL_9_PRO,
    PIXEL_8,
    PIXEL_8_PRO,
    IPAD,
    APPLE_WATCH,
    APPLE_WATCH_ULTRA,
    PIXEL_WATCH,
    GENERIC,
];

/// What a device's finish is set to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The body's own finish.
    Default,
    /// One of [`swatches`], by id.
    Named(String),
    /// Any color, sRGB.
    Custom([u8; 3]),
}

impl Choice {
    /// `default`, a swatch id (`deep-blue`) or `#rrggbb` (`rgb(r,g,b)` is not accepted).
    pub fn parse(text: &str) -> Result<Choice, String> {
        let t = text.trim();
        if t.is_empty() || t.eq_ignore_ascii_case(DEFAULT) {
            return Ok(Choice::Default);
        }
        if let Some(h) = t.strip_prefix('#') {
            let ok = h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit());
            let n = u32::from_str_radix(h, 16).ok().filter(|_| ok).ok_or_else(|| format!("`{t}` is not a color: write #rrggbb"))?;
            return Ok(Choice::Custom(hex(n)));
        }
        Ok(Choice::Named(t.to_ascii_lowercase()))
    }

    /// An error unless a body could be offered this choice.
    pub fn check(&self) -> Result<(), String> {
        match self {
            Choice::Named(n) if !known(n) => Err(format!("`{n}` is not a finish: a color name such as deep-blue, `default` or #rrggbb")),
            _ => Ok(()),
        }
    }

    /// The text [`parse`](Self::parse) reads back.
    pub fn text(&self) -> String {
        match self {
            Choice::Default => DEFAULT.to_owned(),
            Choice::Named(n) => n.clone(),
            Choice::Custom([r, g, b]) => format!("#{r:02x}{g:02x}{b:02x}"),
        }
    }
}

fn linear(c: u8) -> f32 {
    let s = f32::from(c) / 255.0;
    if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
}

/// An sRGB color as the linear RGB a [`Finish`] holds.
pub fn linear_rgb([r, g, b]: [u8; 3]) -> [f32; 3] {
    [linear(r), linear(g), linear(b)]
}

/// `body`'s finish under `choice`: its own surfaces in the chosen colors. A swatch the body isn't
/// offered in is an error that lists what it is offered in.
pub fn resolve(body: &Body, choice: &Choice) -> Result<Finish, String> {
    let (frame, back) = match choice {
        Choice::Default => return Ok(body.finish),
        Choice::Custom(c) => (*c, *c),
        Choice::Named(name) => {
            let all = swatches(body);
            let s = all.iter().find(|s| s.id == name).ok_or_else(|| {
                let ids: Vec<&str> = all.iter().map(|s| s.id).collect();
                format!("`{name}` is not a finish of {}: {} (or default, or #rrggbb)", body.name, ids.join(", "))
            })?;
            (s.frame, s.back)
        }
    };
    Ok(Finish { frame_color: linear_rgb(frame), back_color: linear_rgb(back), ..body.finish })
}

/// What is saved for a device.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Saved {
    finish: String,
}

/// The choices kept per device, one private file each under a directory.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    fn file(&self, device: &str) -> Result<PathBuf, String> {
        let ok = !device.is_empty()
            && device.len() <= 128
            && !device.starts_with('.')
            && device.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !ok {
            return Err(format!("`{device}` is not a device id"));
        }
        Ok(self.dir.join(format!("{device}.json")))
    }

    pub fn read(&self, device: &str) -> Result<Choice, String> {
        let path = self.file(device)?;
        match std::fs::read(&path) {
            Ok(bytes) => {
                let saved: Saved = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
                Choice::parse(&saved.finish)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Choice::Default),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Writes a private file by renaming a temporary one over it. Setting the default removes it.
    pub fn write(&self, device: &str, choice: &Choice) -> Result<(), String> {
        let path = self.file(device)?;
        if *choice == Choice::Default {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
                _ => Ok(()),
            };
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let tmp = self.dir.join(format!(".{device}.{}.tmp", std::process::id()));
        let json = serde_json::to_vec_pretty(&Saved { finish: choice.text() }).map_err(|e| e.to_string())?;
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        f.write_all(&json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        drop(f);
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// When the device's file last changed, for a cheap poll.
    pub fn modified(&self, device: &str) -> Option<std::time::SystemTime> {
        std::fs::metadata(self.file(device).ok()?).and_then(|m| m.modified()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body;
    #[cfg(unix)]
    use crate::hostfs::PermissionsExt as _;

    fn body(id: &str) -> std::sync::Arc<Body> {
        body::get(id).unwrap_or_else(|| panic!("{id}"))
    }

    #[test]
    fn default_is_the_bodys_own_finish() {
        let b = body("iPhone-17-Pro");
        assert_eq!(resolve(&b, &Choice::Default).expect("default"), b.finish);
    }

    #[test]
    fn a_swatch_swaps_colors_and_keeps_surfaces() {
        let b = body("iPhone-17");
        let f = resolve(&b, &Choice::parse("lavender").expect("parse")).expect("lavender");
        assert_ne!(f.frame_color, b.finish.frame_color);
        assert_eq!((f.frame, f.back, f.glass_wraps), (b.finish.frame, b.finish.back, b.finish.glass_wraps));
    }

    #[test]
    fn every_swatch_of_every_body_resolves_and_differs_in_color() {
        for b in body::all() {
            for s in swatches(b) {
                let f = resolve(b, &Choice::Named(s.id.into())).unwrap_or_else(|e| panic!("{}: {e}", b.id));
                assert!(f.frame_color.iter().chain(&f.back_color).all(|c| (0.0..=1.0).contains(c)));
            }
            let ids: Vec<_> = swatches(b).iter().map(|s| s.id).collect();
            let mut u = ids.clone();
            u.sort_unstable();
            u.dedup();
            assert_eq!(u.len(), ids.len(), "{}: duplicate ids", b.id);
        }
    }

    #[test]
    fn the_phones_offer_their_makers_colors() {
        let ids = |id| swatches(&body(id)).iter().map(|s| s.id).collect::<Vec<_>>();
        assert!(ids("iPhone-17-Pro").contains(&"cosmic-orange") && ids("iPhone-17-Pro").contains(&"deep-blue"));
        assert!(ids("pixel_9").contains(&"peony") && ids("pixel_9_pro").contains(&"rose-quartz"));
        assert!(ids("Apple-Watch-Ultra-3-49mm").contains(&"natural"));
        assert!(ids("wearos_large_round").contains(&"champagne-gold"));
        assert!(ids("iPad-Pro-13-inch-M4").contains(&"space-gray"));
    }

    #[test]
    fn a_swatch_from_another_body_is_refused_with_the_list() {
        let err = resolve(&body("pixel_9"), &Choice::Named("deep-blue".into())).expect_err("not offered");
        assert!(err.contains("obsidian") && err.contains("#rrggbb"), "{err}");
    }

    #[test]
    fn custom_colors_parse_and_round_trip_and_convert_to_linear() {
        let c = Choice::parse("#FF8000").expect("hex");
        assert_eq!(c, Choice::Custom([255, 128, 0]));
        assert_eq!(c.text(), "#ff8000");
        let f = resolve(&body("iPhone-17"), &c).expect("custom");
        assert_eq!(f.frame_color[0], 1.0);
        assert!((f.frame_color[1] - 0.2158).abs() < 1e-3, "{}", f.frame_color[1]);
        for bad in ["#12345", "#gggggg", "#1234567"] {
            assert!(Choice::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Choice::parse("").expect("empty"), Choice::Default);
    }

    #[test]
    fn bodies_with_one_finish_take_only_default_or_custom() {
        let tv = body::all().iter().find(|b| b.form_factor == FormFactor::Tv).expect("a tv").clone();
        assert!(swatches(&tv).is_empty());
        assert!(resolve(&tv, &Choice::Custom([10, 20, 30])).is_ok());
    }

    #[test]
    fn the_store_keeps_a_choice_privately_and_default_clears_it() {
        let dir = std::env::temp_dir().join(format!("simee-finish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let st = Store::at(&dir);
        assert_eq!(st.read("A1").expect("none"), Choice::Default);
        st.write("A1", &Choice::Custom([1, 2, 3])).expect("write");
        assert_eq!(st.read("A1").expect("read"), Choice::Custom([1, 2, 3]));
        #[cfg(unix)]
        assert_eq!(std::fs::metadata(dir.join("A1.json")).expect("meta").permissions().mode() & 0o777, 0o600);
        st.write("A1", &Choice::Default).expect("clear");
        assert_eq!(st.read("A1").expect("cleared"), Choice::Default);
        assert!(st.read("../x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
