//! Named screenshot baselines (#4772): `<dir>/<name>/<profile key>.png` with a `.json` beside it
//! that holds the [`Profile`] it was recorded on and the text that was in it, so a baseline of one
//! screen size, density, text size or theme is never compared with another's. `sim-api`'s
//! `screenshot_compare` records and compares them; [`text_changes`] and [`picture`] say what changed.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sim_a11y::Bounds;
use sim_a11y::wire::ObserveFrame;

use crate::diff::pixels::Region;
use crate::frame::Frame;
use crate::hostfs::OpenOptionsExt as _;

/// The most text changes an answer lists (AutoMobile's cap).
pub const MAX_TEXT_CHANGES: usize = 50;

/// What a baseline is only valid for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub platform: String,
    /// The whole screenshot, as the display is turned.
    pub width: u32,
    pub height: u32,
    /// Pixels per point.
    pub density: f64,
    /// Android's font scale, or the iOS Dynamic Type size's index; `None` when it couldn't be read.
    pub font_scale: Option<f64>,
    pub theme: Option<String>,
}

impl Profile {
    /// A file name that differs whenever the profile does.
    pub fn key(&self) -> String {
        let clean = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' }).collect::<String>();
        let theme = self.theme.as_deref().map_or("na".to_owned(), clean);
        let font = self.font_scale.map_or("na".to_owned(), |f| f.to_string());
        format!("{}-{}x{}-d{}-f{font}-{theme}", clean(&self.platform), self.width, self.height, self.density)
    }

    /// What `self`, the baseline's, has that `now` doesn't, one phrase each.
    pub fn differences(&self, now: &Profile) -> Vec<String> {
        let or_none = |v: Option<String>| v.unwrap_or_else(|| "unknown".to_owned());
        [
            ("platform", self.platform.clone(), now.platform.clone()),
            ("size", format!("{}x{}", self.width, self.height), format!("{}x{}", now.width, now.height)),
            ("density", self.density.to_string(), now.density.to_string()),
            ("font_scale", or_none(self.font_scale.map(|f| f.to_string())), or_none(now.font_scale.map(|f| f.to_string()))),
            ("theme", or_none(self.theme.clone()), or_none(now.theme.clone())),
        ]
        .into_iter()
        .filter(|(_, was, is)| was != is)
        .map(|(what, was, is)| format!("{what} {was}, not {is}"))
        .collect()
    }
}

/// A piece of text on a screen, in the screen's pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Text {
    pub text: String,
    pub bounds: Bounds,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// What the `.json` holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub profile: Profile,
    /// Seconds since the Unix epoch.
    pub recorded_unix: u64,
    pub texts: Vec<Text>,
}

/// Where the baselines are.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

/// One baseline's files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub png: PathBuf,
    pub meta: PathBuf,
    /// Where a comparison that fails draws what changed.
    pub diff: PathBuf,
}

impl Store {
    pub fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    /// The store under simee's state directory, when there is one.
    pub fn in_state_dir() -> Option<Store> {
        crate::state_dir::state_dir().map(|d| Store::at(d.join("visual-baselines")))
    }

    fn folder(&self, name: &str) -> Result<PathBuf, String> {
        let first = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
        let rest = name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !first || !rest || name.len() > 128 || name.contains("..") {
            return Err(format!("`baseline` is 1 to 128 letters, digits, `.`, `_` or `-`, starting with a letter or digit, not `{name}`"));
        }
        Ok(self.dir.join(name))
    }

    pub fn paths(&self, name: &str, profile: &Profile) -> Result<Paths, String> {
        let (dir, key) = (self.folder(name)?, profile.key());
        let file = |ext: &str| dir.join(format!("{key}.{ext}"));
        Ok(Paths { png: file("png"), meta: file("json"), diff: file("diff.png") })
    }

    /// The baseline's PNG and what was kept with it; `None` when this profile has none.
    pub fn read(&self, name: &str, profile: &Profile) -> Result<Option<(Vec<u8>, Meta)>, String> {
        let paths = self.paths(name, profile)?;
        let Some(meta) = read_if_there(&paths.meta)? else { return Ok(None) };
        let Some(png) = read_if_there(&paths.png)? else { return Ok(None) };
        let meta = serde_json::from_slice(&meta).map_err(|e| format!("{}: {e}", paths.meta.display()))?;
        Ok(Some((png, meta)))
    }

    /// The other profiles `name` was recorded on.
    pub fn others(&self, name: &str, profile: &Profile) -> Result<Vec<Profile>, String> {
        let dir = self.folder(name)?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        };
        let mut found: Vec<Profile> = entries
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| serde_json::from_slice::<Meta>(&std::fs::read(p).ok()?).ok())
            .map(|m| m.profile)
            .filter(|p| p != profile)
            .collect();
        found.sort_by_key(Profile::key);
        Ok(found)
    }

    /// Keeps `png` as `name`'s baseline for `meta`'s profile, in place of one already there. The
    /// JSON goes last: [`Store::read`] finds nothing until both are there.
    pub fn write(&self, name: &str, png: &[u8], meta: &Meta) -> Result<Paths, String> {
        let paths = self.paths(name, &meta.profile)?;
        write_private(&paths.png, png)?;
        let json = serde_json::to_vec_pretty(meta).map_err(|e| e.to_string())?;
        write_private(&paths.meta, &json)?;
        Ok(paths)
    }
}

/// Writes a file only its owner can read, whole or not at all: screenshots can show anything.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or_else(|| format!("{} has no directory", path.display()))?;
    let tmp = dir.join(format!(".{}.{}.tmp", std::process::id(), WRITES.fetch_add(1, Ordering::Relaxed)));
    let write = || {
        std::fs::create_dir_all(dir)?;
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?.write_all(bytes)?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

fn read_if_there(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// `b` cut to `a`; `None` when they don't overlap.
pub fn overlap(a: Bounds, b: Bounds) -> Option<Bounds> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let right = (a.x.saturating_add(a.width)).min(b.x.saturating_add(b.width));
    let bottom = (a.y.saturating_add(a.height)).min(b.y.saturating_add(b.height));
    (right > x && bottom > y).then(|| Bounds { x, y, width: right - x, height: bottom - y })
}

/// The part of `frame` inside `region`, which must lie in it.
pub fn crop(frame: &Frame, region: Bounds) -> Result<Frame, String> {
    let whole = Bounds { x: 0, y: 0, width: frame.width as i32, height: frame.height as i32 };
    if overlap(whole, region) != Some(region) {
        return Err(format!("the region {region:?} isn't inside the {}x{} screenshot", frame.width, frame.height));
    }
    let (x, y, w, h) = (region.x as usize, region.y as usize, region.width as usize, region.height as usize);
    let stride = frame.width as usize * 4;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in y..y + h {
        let at = row * stride + x * 4;
        rgba.extend_from_slice(frame.rgba.get(at..at + w * 4).ok_or("the screenshot is cut short")?);
    }
    Ok(Frame { width: region.width as u32, height: region.height as u32, rgba })
}

/// The frame's visible text inside `region`.
pub fn texts(frame: &ObserveFrame, region: Bounds) -> Vec<Text> {
    let filled = |s: &Option<String>| s.clone().filter(|s| !s.trim().is_empty());
    let mut out = Vec::new();
    // The bars' clock and battery are masked in the picture too.
    for w in frame.windows.iter().filter(|w| !matches!(w.kind.as_str(), "system" | "status_bar" | "keyboard")) {
        for n in w.root.iter().flat_map(|r| r.walk()) {
            let (Some(text), Some(bounds)) = (filled(&n.label).or_else(|| filled(&n.value)), n.bounds) else { continue };
            if overlap(bounds, region).is_none() {
                continue;
            }
            let id = filled(&n.identifier)
                .or_else(|| n.native.get("resource-id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_owned));
            out.push(Text { text, bounds, id });
        }
    }
    out
}

/// How a piece of text differs between two screens.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TextChange {
    Changed { text: String, was: String, bounds: Bounds },
    Moved { text: String, bounds: Bounds, from: Bounds },
    Appeared { text: String, bounds: Bounds },
    Disappeared { text: String, bounds: Bounds },
}

/// Takes each text of `before` with the nearest of `after` that `same` accepts out of both.
fn pair(before: &mut Vec<Text>, after: &mut Vec<Text>, same: impl Fn(&Text, &Text) -> bool) -> Vec<(Text, Text)> {
    let center = |b: &Bounds| (i64::from(b.x) * 2 + i64::from(b.width), i64::from(b.y) * 2 + i64::from(b.height));
    let apart = |a: &Text, b: &Text| {
        let ((ax, ay), (bx, by)) = (center(&a.bounds), center(&b.bounds));
        (ax - bx).pow(2) + (ay - by).pow(2)
    };
    let mut pairs = Vec::new();
    before.retain(|was| {
        let nearest = (0..after.len()).filter(|&i| same(was, &after[i])).min_by_key(|&i| apart(was, &after[i]));
        if let Some(i) = nearest {
            pairs.push((was.clone(), after.remove(i)));
        }
        nearest.is_none()
    });
    pairs
}

/// What text changed, as AutoMobile pairs it: the same text in the same place first, then the same
/// text elsewhere (moved), then the same id or place with other text (changed); what is left
/// appeared or disappeared. Changed first, then moved, appeared, disappeared.
pub fn text_changes(baseline: &[Text], now: &[Text]) -> Vec<TextChange> {
    let (mut before, mut after) = (baseline.to_vec(), now.to_vec());
    pair(&mut before, &mut after, |a, b| a.text == b.text && a.bounds == b.bounds);
    let moved = pair(&mut before, &mut after, |a, b| a.text == b.text);
    let changed = pair(&mut before, &mut after, |a, b| (a.id.is_some() && a.id == b.id) || a.bounds == b.bounds);
    let changed = changed.into_iter().map(|(was, now)| TextChange::Changed { text: now.text, was: was.text, bounds: now.bounds });
    let moved = moved.into_iter().map(|(was, now)| TextChange::Moved { text: now.text, bounds: now.bounds, from: was.bounds });
    let appeared = after.into_iter().map(|t| TextChange::Appeared { text: t.text, bounds: t.bounds });
    let gone = before.into_iter().map(|t| TextChange::Disappeared { text: t.text, bounds: t.bounds });
    changed.chain(moved).chain(appeared).chain(gone).collect()
}

/// `now` faded to gray, with the pixels of `regions` that differ from `baseline` in red.
pub fn picture(baseline: &Frame, now: &Frame, regions: &[Region]) -> Frame {
    let mut out = now.clone();
    for px in out.rgba.as_chunks_mut::<4>().0 {
        let luma = (u32::from(px[0]) * 299 + u32::from(px[1]) * 587 + u32::from(px[2]) * 114) / 1000;
        let gray = (255 - (255 - luma.min(255)) / 4) as u8;
        px.copy_from_slice(&[gray, gray, gray, 255]);
    }
    let width = now.width as usize;
    for r in regions {
        for y in r.y..r.y.saturating_add(r.height).min(now.height) {
            for x in r.x..r.x.saturating_add(r.width).min(now.width) {
                let at = (y as usize * width + x as usize) * 4;
                if let (Some(a), Some(b), Some(px)) =
                    (baseline.rgba.get(at..at + 3), now.rgba.get(at..at + 3), out.rgba.get_mut(at..at + 3))
                    && a != b
                {
                    px.copy_from_slice(&[220, 0, 0]);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::diff::pixels;

    fn profile() -> Profile {
        Profile { platform: "ios".into(), width: 1206, height: 2622, density: 3.0, font_scale: Some(3.0), theme: Some("light".into()) }
    }

    fn at(x: i32, y: i32) -> Bounds {
        Bounds { x, y, width: 10, height: 10 }
    }

    fn text(t: &str, x: i32, id: Option<&str>) -> Text {
        Text { text: t.into(), bounds: at(x, 0), id: id.map(str::to_owned) }
    }

    #[test]
    fn a_baseline_is_kept_per_profile() {
        let dir = crate::scratch::Scratch::new("simee-baselines");
        let store = Store::at(dir.join("b"));
        let meta = Meta { profile: profile(), recorded_unix: 7, texts: vec![text("Hi", 0, None)] };
        assert_eq!(store.read("home", &profile()), Ok(None));
        assert_eq!(store.others("home", &profile()), Ok(vec![]));
        let paths = store.write("home", b"png", &meta).unwrap();
        assert!(paths.png.ends_with("home/ios-1206x2622-d3-f3-light.png"), "{paths:?}");
        assert_eq!(store.read("home", &profile()), Ok(Some((b"png".to_vec(), meta))));
        // Another theme has none, and is told what the kept one is.
        let dark = Profile { theme: Some("dark".into()), font_scale: None, ..profile() };
        assert_eq!(store.read("home", &dark), Ok(None));
        let others = store.others("home", &dark).unwrap();
        assert_eq!(others[0].differences(&dark), ["font_scale 3, not unknown", "theme light, not dark"]);
        for bad in ["", "../x", "a/b", ".hidden", "a..b", &"x".repeat(129)] {
            assert!(store.paths(bad, &profile()).is_err(), "{bad}");
        }
    }

    #[test]
    fn text_changes_are_paired_before_they_are_told_as_new() {
        let before = [text("Same", 0, None), text("Count 1", 20, Some("count")), text("Moves", 40, None), text("Goes", 60, None)];
        let after = [text("Same", 0, None), text("Count 2", 25, Some("count")), text("Moves", 90, None), text("New", 200, None)];
        assert_eq!(
            text_changes(&before, &after),
            [
                TextChange::Changed { text: "Count 2".into(), was: "Count 1".into(), bounds: at(25, 0) },
                TextChange::Moved { text: "Moves".into(), bounds: at(90, 0), from: at(40, 0) },
                TextChange::Appeared { text: "New".into(), bounds: at(200, 0) },
                TextChange::Disappeared { text: "Goes".into(), bounds: at(60, 0) },
            ]
        );
        assert_eq!(text_changes(&before, &before), []);
        // Of two equal texts the nearer one is the one that moved.
        let twins = text_changes(&[text("OK", 0, None)], &[text("OK", 100, None), text("OK", 5, None)]);
        assert_eq!(twins[0], TextChange::Moved { text: "OK".into(), bounds: at(5, 0), from: at(0, 0) });
    }

    #[test]
    fn a_crop_and_the_picture_of_what_changed() {
        let white = Frame { width: 40, height: 30, rgba: vec![255; 40 * 30 * 4] };
        let mut now = white.clone();
        for y in 10..20 {
            for x in 10..20 {
                now.rgba[(y * 40 + x) * 4..][..3].copy_from_slice(&[0, 0, 0]);
            }
        }
        let cut = crop(&now, Bounds { x: 10, y: 10, width: 11, height: 10 }).unwrap();
        assert_eq!((cut.width, cut.height, &cut.rgba[..4], &cut.rgba[40..44]), (11, 10, &[0, 0, 0, 255][..], &[255; 4][..]));
        assert!(crop(&now, Bounds { x: 35, y: 0, width: 10, height: 10 }).is_err());
        assert_eq!(overlap(at(0, 0), at(20, 0)), None);

        let diff = pixels::diff(&white, &now, &pixels::Options::default()).unwrap();
        let picture = picture(&white, &now, &diff.regions);
        let red = picture.rgba.as_chunks::<4>().0.iter().filter(|p| p[..3] == [220, 0, 0]).count();
        assert_eq!(red, 100, "the square and nothing else");
    }
}
