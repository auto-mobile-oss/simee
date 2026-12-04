//! A device's safe area as the running OS reports it (#190): the insets a full-screen app keeps
//! clear of, the cutout, and where the numbers came from, for the `safe_area` API method and the
//! desktop's safe-area overlay.
//!
//! - **Android** reports it live. `dumpsys window displays` prints the window manager's
//!   `InsetsState`: one `InsetsSource` per status bar, navigation bar and cutout side, with its
//!   frame in the display's current orientation, and `mDisplayCutout`, whose bounding rects are
//!   what `DisplayCutout.getBoundingRects()` gives an app and whose `cutoutSpec` is the cutout's
//!   path. [`android`] reads that text: the safe area is what an app's
//!   `getInsets(systemBars() | displayCutout())` would be, the largest inset any visible status
//!   bar, navigation bar, caption bar or cutout source makes on each side.
//! - **iOS** has no live source a host process can read without an app of its own on the device.
//!   A full-screen app's `safeAreaInsets` are computed by UIKit inside an app's scene (an iPhone
//!   17 Pro's 62 pt top is the status bar's height, its 34 pt bottom the home indicator's); no
//!   device-type plist carries them (`profile.plist` and `capabilities.plist` hold only
//!   `DeviceCornerRadius` and `DeviceSupportsDynamicIsland`), and a plain process spawned in the
//!   device reads `UIScreen`'s `_exclusionArea` (the island, matching
//!   [`crate::ios_display`]) but a `_peripheryInsets` (50.67 pt top and bottom) that isn't the
//!   safe area. So iOS answers with [`crate::ios_display`]'s rows, which a probe app read from
//!   booted simulators of each device type ([`Source::Measured`]).
//! - Anything else answers with simee's screen model ([`crate::overlay::Keepout::of`]),
//!   [`Source::Model`].
//!
//! Lengths are the screen's pixels as it shows (turned upright), with points beside them: iOS's
//! points, Android's dp.

use serde_json::{Value, json};

use crate::body::{Face, Screen};
use crate::device::DeviceInfo;
use crate::form_factor::Density;
use crate::ios_display::IosDisplay;
use crate::overlay::{Insets, Keepout, Rect, turn_rect};
use crate::rotation::Rotation;

/// Where a [`SafeArea`] came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Read from the running OS just now (Android's window manager).
    Os,
    /// What the OS reported for this device type and orientation, read once by a probe app on a
    /// booted device ([`crate::ios_display`]), not on this device now.
    Measured,
    /// simee's screen model: no report could be read.
    Model,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Os => "os",
            Source::Measured => "measured",
            Source::Model => "model",
        }
    }

    pub fn parse(s: &str) -> Option<Source> {
        match s {
            "os" => Some(Source::Os),
            "measured" => Some(Source::Measured),
            "model" => Some(Source::Model),
            _ => None,
        }
    }
}

/// A screen's safe area in its pixels as it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct SafeArea {
    pub source: Source,
    /// The screen as it shows: width, height in pixels.
    pub size: (u32, u32),
    /// How far the shown screen is turned clockwise from the panel (the turn the overlays and
    /// [`Keepout`] take).
    pub rotation: Rotation,
    /// Pixels per point (iOS) or per dp (Android); `None` when the OS didn't say.
    pub scale: Option<f32>,
    /// How far each edge is kept clear, in pixels.
    pub insets: Insets,
    /// The cutout's bounding rects as the OS reports them: left, top, width, height in pixels.
    pub cutouts: Vec<Rect>,
    /// Android: the cutout's path (`cutoutSpec`) and its bounds on the shown screen, when the
    /// path could be read (absolute commands only).
    pub cutout_path: Option<(String, Option<Rect>)>,
}

impl SafeArea {
    /// The safe area from a [`Keepout`] (simee's model, or iOS's measured rows laid on it), on a
    /// screen shown `size` turned by `rotation`.
    pub fn from_keepout(k: &Keepout, source: Source, rotation: Rotation, scale: Option<f32>) -> SafeArea {
        SafeArea {
            source,
            size: (k.size.0.round() as u32, k.size.1.round() as u32),
            rotation,
            scale,
            insets: k.insets,
            cutouts: k.cutout.map(|(_, r)| r).into_iter().collect(),
            cutout_path: None,
        }
    }

    /// iOS's measured row for a `panel` (the framebuffer's size, as stored) shown turned by
    /// `turn`.
    pub fn ios(d: &IosDisplay, panel: (u32, u32), turn: Rotation) -> SafeArea {
        let (pw, ph) = (panel.0 as f32, panel.1 as f32);
        SafeArea {
            source: Source::Measured,
            size: turn.turned(panel),
            rotation: turn,
            scale: Some(d.px_per_pt(panel)),
            insets: d.safe_area_px(panel, turn),
            cutouts: d.cutout_px(panel).map(|(_, r)| turn_rect(r, (pw, ph), turn)).into_iter().collect(),
            cutout_path: None,
        }
    }

    /// The area clear of the insets: left, top, width, height in pixels.
    pub fn safe(&self) -> Rect {
        let Insets { top, right, bottom, left } = self.insets;
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        [left, top, (w - left - right).max(0.0), (h - top - bottom).max(0.0)]
    }

    /// The cutout the overlay draws: the path's bounds when read, else the first bounding rect.
    pub fn cutout(&self) -> Option<Rect> {
        self.cutout_path.as_ref().and_then(|(_, b)| *b).or_else(|| self.cutouts.first().copied())
    }

    /// The `safe_area` method's answer (without `platform`, which the caller adds).
    pub fn to_json(&self) -> Value {
        let round = |v: f32| (f64::from(v) * 1000.0).round() / 1000.0;
        let pt = |v: f32| self.scale.map(|k| round(v / k.max(f32::EPSILON)));
        let insets = |f: &dyn Fn(f32) -> Value| {
            let Insets { top, right, bottom, left } = self.insets;
            json!({"top": f(top), "left": f(left), "bottom": f(bottom), "right": f(right)})
        };
        let rect = |r: &Rect, f: &dyn Fn(f32) -> Value| json!({"left": f(r[0]), "top": f(r[1]), "width": f(r[2]), "height": f(r[3])});
        let px = |v: f32| json!(round(v));
        let pts = |v: f32| json!(pt(v));
        let mut out = json!({
            "source": self.source.as_str(),
            "width": self.size.0,
            "height": self.size.1,
            "rotation": self.rotation.degrees(),
            "scale": self.scale.map(round),
            "insets": insets(&px),
            "cutouts": self.cutouts.iter().map(|r| rect(r, &px)).collect::<Vec<_>>(),
        });
        if self.scale.is_some() {
            out["insets_pt"] = insets(&pts);
            out["cutouts_pt"] = json!(self.cutouts.iter().map(|r| rect(r, &pts)).collect::<Vec<_>>());
        }
        if let Some((spec, bounds)) = &self.cutout_path {
            out["cutout_path"] = json!({"spec": spec, "bounds": bounds.as_ref().map(|b| rect(b, &px))});
        }
        out
    }

    /// Reads [`to_json`](Self::to_json)'s answer back (the desktop's overlay).
    pub fn from_json(v: &Value) -> Option<SafeArea> {
        let f = |v: &Value| v.as_f64().map(|n| n as f32);
        let rect = |r: &Value| Some([f(&r["left"])?, f(&r["top"])?, f(&r["width"])?, f(&r["height"])?]);
        let i = &v["insets"];
        Some(SafeArea {
            source: Source::parse(v["source"].as_str()?)?,
            size: (u32::try_from(v["width"].as_u64()?).ok()?, u32::try_from(v["height"].as_u64()?).ok()?),
            rotation: Rotation::from_degrees(u32::try_from(v["rotation"].as_u64()?).ok()?)?,
            scale: f(&v["scale"]),
            insets: Insets { top: f(&i["top"])?, right: f(&i["right"])?, bottom: f(&i["bottom"])?, left: f(&i["left"])? },
            cutouts: v["cutouts"].as_array().map(|a| a.iter().filter_map(rect).collect()).unwrap_or_default(),
            cutout_path: v["cutout_path"]["spec"].as_str().map(|s| (s.to_owned(), rect(&v["cutout_path"]["bounds"]))),
        })
    }
}

/// simee's screen model for device `info` ([`Keepout::of`] on its body's front screen whose shape
/// is the panel's), on a `panel` (the frame's size, as the panel lies) shown turned by `turn`;
/// `None` for a device with no screen model. Its scale is `density` (an AVD's own) when known,
/// else the device kind's reference density.
pub fn model(info: &DeviceInfo, panel: (u32, u32), turn: Rotation, density: Option<Density>) -> Option<SafeArea> {
    let body = crate::body::for_device(info, None)?;
    let aspect = panel.0 as f32 / panel.1.max(1) as f32;
    let shape = |sc: &Screen| (sc.px.0 as f32 / sc.px.1.max(1) as f32 - aspect).abs();
    let screen = body.screens.iter().filter(|sc| sc.face == Face::Front).min_by(|a, b| shape(a).total_cmp(&shape(b)))?;
    let scale = density.or_else(|| info.kind().map(|k| k.profile().density)).map(crate::overlay::px_per_pt);
    Some(SafeArea::from_keepout(&Keepout::of(screen, panel, turn), Source::Model, turn, scale))
}

// ----- Android ----------------------------------------------------------------------------------

/// The inset types an app's `systemBars() | displayCutout()` covers, as `InsetsSource`'s `type=`
/// names them (API 36).
const SAFE_TYPES: [&str; 4] = ["statusBars", "navigationBars", "captionBar", "displayCutout"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Top,
    Left,
    Bottom,
    Right,
}

/// One `InsetsSource` line: its id, type, frame (left, top, right, bottom), visibility and side.
#[derive(Clone, Debug, PartialEq)]
struct InsetsSource<'a> {
    id: &'a str,
    kind: &'a str,
    frame: [i64; 4],
    visible: bool,
    side: Option<Side>,
}

/// The safe area an Android guest's window manager reports, from `dumpsys window displays`' text
/// (display 0). `None` when it carries no `InsetsSource` lines in the form this reads (checked on
/// API 36; older guests name their sources differently) or no `DisplayFrames` line.
pub fn android(text: &str) -> Option<SafeArea> {
    let display = crate::window::display_zero(text);
    let (w, h, surface) = display_frames(display)?;
    let rotation = Rotation::from_surface(surface)?;
    let mut seen: Vec<&str> = Vec::new();
    let mut insets = Insets::default();
    let mut any = false;
    for line in display.lines() {
        let Some(source) = insets_source(line.trim_start()) else { continue };
        if seen.contains(&source.id) {
            continue;
        }
        seen.push(source.id);
        any = true;
        if !source.visible || !SAFE_TYPES.contains(&source.kind) {
            continue;
        }
        let [l, t, r, b] = source.frame;
        if r <= l || b <= t {
            continue;
        }
        let Some(side) = source.side.or_else(|| side_of(source.frame, (w, h))) else { continue };
        let (slot, inset) = match side {
            Side::Top => (&mut insets.top, b),
            Side::Bottom => (&mut insets.bottom, i64::from(h) - t),
            Side::Left => (&mut insets.left, r),
            Side::Right => (&mut insets.right, i64::from(w) - l),
        };
        *slot = slot.max(inset.clamp(0, i64::from(w.max(h))) as f32);
    }
    if !any {
        return None;
    }
    let cutout = display.lines().map(str::trim_start).find_map(|l| l.strip_prefix("mDisplayCutout="));
    let cutouts = cutout.map(bounding_rects).unwrap_or_default();
    let cutout_path = cutout.and_then(|c| {
        let spec = braced(c, "cutoutSpec={")?.trim();
        (!spec.is_empty()).then(|| (spec.to_owned(), path_bounds(c, spec, rotation)))
    });
    Some(SafeArea { source: Source::Os, size: (w, h), rotation, scale: dpi(display).map(|d| d / 160.0), insets, cutouts, cutout_path })
}

/// `DisplayFrames w=720 h=1280 r=0`: the display's size as it shows and its `Surface` rotation.
fn display_frames(text: &str) -> Option<(u32, u32, u32)> {
    let line = text.lines().map(str::trim_start).find(|l| l.starts_with("DisplayFrames "))?;
    let field = |key: &str| line.split_whitespace().find_map(|f| f.strip_prefix(key)?.parse::<u32>().ok());
    Some((field("w=")?, field("h=")?, field("r=")?))
}

/// The display's density from its header: `init=720x1280 320dpi`, or after a `wm density`
/// override (simee's `display_density`) the `base=720x1280 240dpi` AOSP prints beside it, which
/// is the one apps lay out with.
fn dpi(text: &str) -> Option<f32> {
    let line = text.lines().map(str::trim_start).find(|l| l.starts_with("init="))?;
    let fields: Vec<&str> = line.split_whitespace().collect();
    let dpi_after = |key: &str| {
        let i = fields.iter().position(|f| f.starts_with(key))?;
        fields.get(i + 1)?.strip_suffix("dpi")?.parse::<f32>().ok().filter(|d| *d > 0.0)
    };
    dpi_after("base=").or_else(|| dpi_after("init="))
}

/// `InsetsSource id=27 type=displayCutout frame=[0,0][720,136] visible=true flags= sideHint=TOP …`.
fn insets_source(line: &str) -> Option<InsetsSource<'_>> {
    let rest = line.strip_prefix("InsetsSource ")?;
    let field = |key: &str| rest.split_whitespace().find_map(|f| f.strip_prefix(key));
    let frame = field("frame=")?;
    let nums: Vec<i64> =
        frame.split(|c: char| !(c.is_ascii_digit() || c == '-')).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
    let frame: [i64; 4] = nums.try_into().ok()?;
    let side = match field("sideHint=") {
        Some("TOP") => Some(Side::Top),
        Some("BOTTOM") => Some(Side::Bottom),
        Some("LEFT") => Some(Side::Left),
        Some("RIGHT") => Some(Side::Right),
        _ => None,
    };
    Some(InsetsSource { id: field("id=")?, kind: field("type=")?, frame, visible: field("visible=") == Some("true"), side })
}

/// The edge a frame lies along when it names none, as `InsetsSource.calculateInsets` decides: a
/// full-width frame at the top or bottom, a full-height one at the left or right.
fn side_of([l, t, r, b]: [i64; 4], (w, h): (u32, u32)) -> Option<Side> {
    let (w, h) = (i64::from(w), i64::from(h));
    if l <= 0 && r >= w {
        if t <= 0 {
            return Some(Side::Top);
        }
        if b >= h {
            return Some(Side::Bottom);
        }
    }
    if t <= 0 && b >= h {
        if l <= 0 {
            return Some(Side::Left);
        }
        if r >= w {
            return Some(Side::Right);
        }
    }
    None
}

/// What follows `key` up to its closing brace (none nest inside the fields read here).
fn braced<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let start = text.find(key)? + key.len();
    let len = text[start..].find('}')?;
    Some(&text[start..start + len])
}

/// `boundingRect={Bounds=[Rect(0, 0 - 0, 0), Rect(0, 0 - 136, 136), …]}`: the non-empty ones as
/// left, top, width, height.
fn bounding_rects(cutout: &str) -> Vec<Rect> {
    let Some(bounds) = cutout.find("boundingRect={").map(|i| &cutout[i..]) else { return Vec::new() };
    let bounds = bounds.split(']').next().unwrap_or_default();
    bounds
        .split("Rect(")
        .skip(1)
        .filter_map(|r| {
            let body = r.split(')').next()?;
            let n: Vec<f32> = body.split([',', '-']).filter_map(|s| s.trim().parse().ok()).collect();
            let [l, t, rr, b]: [f32; 4] = n.try_into().ok()?;
            (rr > l && b > t).then_some([l, t, rr - l, b - t])
        })
        .collect()
}

/// The cutout path's bounds on the shown screen, from `cutoutSpec`, the natural display's size
/// (`displayWidth=`, `displayHeight=` in `CutoutPathParserInfo`) and the display's turn. Reads
/// absolute `M L H V C Q A Z` commands and the `@left`, `@right`, `@bottom` and `@dp` markers, as
/// AOSP's `CutoutSpecification` places them (x from the center unless `@left` or `@right`; a
/// `@bottom` section from the bottom edge); arcs count by their end points, curves by their
/// control points. Anything else (a relative command, another marker, a scaled display) is `None`,
/// and the bounding rects stand.
fn path_bounds(info: &str, spec: &str, turn: Rotation) -> Option<Rect> {
    let field = |key: &str| info.split([' ', '{', '}']).find_map(|f| f.strip_prefix(key)?.parse::<f32>().ok());
    let (w, h) = (field("displayWidth=")?, field("displayHeight=")?);
    let ratio = braced(info, "physicalPixelDisplaySizeRatio={").and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0);
    let scale = braced(info, "scale={").and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0);
    if (ratio - 1.0).abs() > f32::EPSILON || (scale - 1.0).abs() > f32::EPSILON {
        return None;
    }
    let density = braced(info, "density={").and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0);
    let (mut x_anchor, mut bottom, mut dp) = (None, false, false);
    let (mut min, mut max) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
    // Each section's points, placed once its markers are known (they follow its path, and a
    // section ends only at `@bottom` or the spec's end, as AOSP parses one).
    let mut section: Vec<(f32, f32)> = Vec::new();
    let mut flush = |section: &mut Vec<(f32, f32)>, x_anchor: Option<f32>, bottom: bool, dp: bool| {
        for (x, y) in section.drain(..) {
            let k = if dp { density } else { 1.0 };
            let x = x * k + x_anchor.unwrap_or(w / 2.0);
            let y = y * k + if bottom { h } else { 0.0 };
            min = (min.0.min(x), min.1.min(y));
            max = (max.0.max(x), max.1.max(y));
        }
    };
    let mut tokens = tokenize(spec)?.into_iter().peekable();
    let (mut cmd, mut cur) = (None::<char>, (0.0f32, 0.0f32));
    while let Some(tok) = tokens.next() {
        match tok {
            Token::Marker(m) => {
                match m.as_str() {
                    "left" => x_anchor = Some(0.0),
                    "right" => x_anchor = Some(w),
                    "dp" => dp = true,
                    "bottom" => {
                        // What came before is the top section; the rest is the bottom's.
                        flush(&mut section, x_anchor, bottom, dp);
                        (x_anchor, bottom) = (None, true);
                    }
                    _ => return None,
                }
            }
            Token::Cmd(c) => {
                if !"MLHVCQAZ".contains(c) {
                    return None;
                }
                cmd = Some(c);
                if c == 'Z' {
                    cmd = None;
                }
            }
            Token::Num(n) => {
                let mut take = |first: f32, k: usize| -> Option<Vec<f32>> {
                    let mut v = vec![first];
                    for _ in 1..k {
                        match tokens.next()? {
                            Token::Num(n) => v.push(n),
                            _ => return None,
                        }
                    }
                    Some(v)
                };
                match cmd? {
                    'M' | 'L' => {
                        let v = take(n, 2)?;
                        cur = (v[0], v[1]);
                        section.push(cur);
                        if cmd == Some('M') {
                            cmd = Some('L');
                        }
                    }
                    'H' => {
                        cur.0 = n;
                        section.push(cur);
                    }
                    'V' => {
                        cur.1 = n;
                        section.push(cur);
                    }
                    'C' => {
                        let v = take(n, 6)?;
                        section.extend([(v[0], v[1]), (v[2], v[3]), (v[4], v[5])]);
                        cur = (v[4], v[5]);
                    }
                    'Q' => {
                        let v = take(n, 4)?;
                        section.extend([(v[0], v[1]), (v[2], v[3])]);
                        cur = (v[2], v[3]);
                    }
                    'A' => {
                        let v = take(n, 7)?;
                        cur = (v[5], v[6]);
                        section.push(cur);
                    }
                    _ => return None,
                }
            }
        }
    }
    flush(&mut section, x_anchor, bottom, dp);
    if max.0 <= min.0 || max.1 <= min.1 {
        return None;
    }
    // The spec is the natural (unturned) display's; the shown screen is turned by `turn`.
    Some(turn_rect([min.0, min.1, max.0 - min.0, max.1 - min.1], (w, h), turn))
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Cmd(char),
    Num(f32),
    Marker(String),
}

/// A path's commands, numbers and `@markers`; `None` for a relative (lowercase) command.
fn tokenize(spec: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut chars = spec.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || c == ',' {
            chars.next();
        } else if c == '@' {
            chars.next();
            let mut m = String::new();
            while let Some(&c) = chars.peek().filter(|c| c.is_ascii_alphanumeric() || **c == '_') {
                m.push(c);
                chars.next();
            }
            out.push(Token::Marker(m));
        } else if c.is_ascii_alphabetic() {
            if c.is_ascii_lowercase() {
                return None;
            }
            out.push(Token::Cmd(c));
            chars.next();
        } else {
            let mut n = String::new();
            while let Some(&c) = chars.peek().filter(|c| c.is_ascii_digit() || **c == '.' || **c == '-') {
                if c == '-' && !n.is_empty() {
                    break;
                }
                n.push(c);
                chars.next();
            }
            out.push(Token::Num(n.parse().ok()?));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `adb shell dumpsys window displays` from an API 36 google_apis phone AVD (720x1280,
    /// 320 dpi, gesture navigation) on simee's emu with the system's "hole" cutout overlay
    /// (`cmd overlay enable com.android.internal.display.cutout.emulation.hole`), upright and
    /// turned both ways, with Settings in front; and the same AVD with no cutout.
    const HOLE_R0: &str = include_str!("../testdata/dumpsys-window-displays-hole-r0-api36.txt");
    const HOLE_R1: &str = include_str!("../testdata/dumpsys-window-displays-hole-r1-api36.txt");
    const HOLE_R3: &str = include_str!("../testdata/dumpsys-window-displays-hole-r3-api36.txt");
    const NO_CUTOUT: &str = include_str!("../testdata/dumpsys-window-displays-nocutout-api36.txt");

    fn ins(top: f32, left: f32, bottom: f32, right: f32) -> Insets {
        Insets { top, right, bottom, left }
    }

    #[test]
    fn upright_the_status_bar_covers_the_hole_and_the_navigation_bar_is_kept_below() {
        let a = android(HOLE_R0).expect("insets");
        assert_eq!((a.source, a.size, a.rotation, a.scale), (Source::Os, (720, 1280), Rotation::Deg0, Some(2.0)));
        assert_eq!(a.insets, ins(136.0, 0.0, 48.0, 0.0));
        // The bounding rect is the overlay's approximation; the path is the hole the screen shows
        // (a 88 px circle at (40, 39), measured on its screenshot).
        assert_eq!(a.cutouts, vec![[0.0, 0.0, 136.0, 136.0]]);
        let (spec, bounds) = a.cutout_path.clone().expect("path");
        assert!(spec.starts_with("M 128,83 A 44,44") && spec.ends_with("@left"), "{spec}");
        assert_eq!(bounds, Some([40.0, 39.0, 88.0, 88.0]));
        assert_eq!(a.cutout(), Some([40.0, 39.0, 88.0, 88.0]));
        assert_eq!(a.safe(), [0.0, 136.0, 720.0, 1096.0]);
    }

    #[test]
    fn turned_the_cutout_moves_to_its_side_and_the_status_bar_stays_on_top() {
        // Surface rotation 1: the device turned left, the hole on the left.
        let a = android(HOLE_R1).expect("insets");
        assert_eq!((a.size, a.rotation), ((1280, 720), Rotation::Deg270));
        assert_eq!(a.insets, ins(48.0, 136.0, 48.0, 0.0));
        assert_eq!(a.cutouts, vec![[0.0, 584.0, 136.0, 136.0]]);
        assert_eq!(a.cutout(), Some([39.0, 592.0, 88.0, 88.0]));
        // Rotation 3: turned right, the hole on the right.
        let b = android(HOLE_R3).expect("insets");
        assert_eq!((b.size, b.rotation), ((1280, 720), Rotation::Deg90));
        assert_eq!(b.insets, ins(48.0, 0.0, 48.0, 136.0));
        assert_eq!(b.cutouts, vec![[1144.0, 0.0, 136.0, 136.0]]);
        assert_eq!(b.cutout(), Some([1153.0, 40.0, 88.0, 88.0]));
    }

    #[test]
    fn with_no_cutout_only_the_bars_count() {
        let a = android(NO_CUTOUT).expect("insets");
        assert_eq!(a.insets, ins(48.0, 0.0, 48.0, 0.0));
        assert!(a.cutouts.is_empty() && a.cutout().is_none(), "{a:?}");
    }

    #[test]
    fn gestures_tappable_areas_and_hidden_bars_are_not_the_safe_area() {
        let text = "DisplayFrames w=100 h=200 r=0\n\
            InsetsSource id=1 type=systemGestures frame=[0,0][30,200] visible=true flags= sideHint=LEFT\n\
            InsetsSource id=2 type=statusBars frame=[0,0][100,20] visible=false flags= sideHint=TOP\n\
            InsetsSource id=3 type=navigationBars frame=[90,0][100,200] visible=true flags=\n\
            mSource=InsetsSource id=3 type=navigationBars frame=[0,0][100,99] visible=true flags= sideHint=TOP\n";
        let a = android(text).expect("insets");
        // The navigation bar names no side: its full-height frame at the right edge places it.
        assert_eq!(a.insets, ins(0.0, 0.0, 0.0, 10.0));
        assert_eq!(a.scale, None, "no init= line, no density");
    }

    #[test]
    fn a_density_override_reads_from_base() {
        // The fixture's header line, and the same line as AOSP's DisplayContent prints it once
        // `wm density 240` overrides the 320 dpi panel (constructed: the base= field is printed
        // only when the base density differs from the initial one).
        let line = "init=720x1280 320dpi mMinSizeOfResizeableTaskDp=220 cur=720x1280 app=720x1280";
        assert_eq!(dpi(line), Some(320.0));
        let overridden = "init=720x1280 320dpi base=720x1280 240dpi mMinSizeOfResizeableTaskDp=220 cur=720x1280";
        assert_eq!(dpi(overridden), Some(240.0));
        let text = HOLE_R0.replacen("init=720x1280 320dpi", "init=720x1280 320dpi base=720x1280 240dpi", 1);
        assert_eq!(android(&text).expect("insets").scale, Some(1.5));
        assert_eq!(dpi("init=720x1280 base=720x1280"), None, "no density printed");
    }

    #[test]
    fn a_dump_without_insets_sources_reads_as_none() {
        assert_eq!(android(""), None);
        assert_eq!(android("DisplayFrames w=720 h=1280 r=0\n"), None);
        assert_eq!(android(include_str!("../testdata/dumpsys-window-settings-api36.txt")), None, "a `dumpsys window` without InsetsState");
    }

    #[test]
    fn cutout_paths_place_by_their_markers() {
        let info = "displayWidth=1000 displayHeight=2000 density={2.0} scale={1.0} physicalPixelDisplaySizeRatio={1.0}";
        // From the center, by default.
        assert_eq!(path_bounds(info, "M -50,0 L 50,0 L 50,40 L -50,40 Z", Rotation::Deg0), Some([450.0, 0.0, 100.0, 40.0]));
        // In dp from the right.
        assert_eq!(path_bounds(info, "M -50,0 H 0 V 20 H -50 Z @dp @right", Rotation::Deg0), Some([900.0, 0.0, 100.0, 40.0]));
        // A top and a bottom section.
        assert_eq!(
            path_bounds(info, "M -10,0 H 10 V 10 H -10 Z @bottom M -10,-10 H 10 V 0 H -10 Z", Rotation::Deg0),
            Some([490.0, 0.0, 20.0, 2000.0])
        );
        // A curve counts by its control points.
        assert_eq!(path_bounds(info, "M 0,0 C 10,30 20,30 30,0 Z @left", Rotation::Deg0), Some([0.0, 0.0, 30.0, 30.0]));
        // Relative commands, unknown markers and scaled displays aren't read.
        assert_eq!(path_bounds(info, "m 0,0 l 10,10", Rotation::Deg0), None);
        assert_eq!(path_bounds(info, "M 0,0 L 10,10 @bind_right_cutout", Rotation::Deg0), None);
        assert_eq!(path_bounds("displayWidth=10 displayHeight=10 scale={2.0}", "M 0,0 L 5,5 @left", Rotation::Deg0), None);
    }

    #[test]
    fn json_round_trips_with_points_beside_pixels() {
        let a = android(HOLE_R0).expect("insets");
        let v = a.to_json();
        assert_eq!(v["source"], "os");
        assert_eq!(v["rotation"], 0);
        assert_eq!(v["insets"], json!({"top": 136.0, "left": 0.0, "bottom": 48.0, "right": 0.0}));
        assert_eq!(v["insets_pt"], json!({"top": 68.0, "left": 0.0, "bottom": 24.0, "right": 0.0}));
        assert_eq!(v["cutouts_pt"][0]["width"], 68.0);
        assert_eq!(v["cutout_path"]["bounds"]["left"], 40.0);
        assert_eq!(SafeArea::from_json(&v), Some(a));
    }

    #[test]
    fn ios_answers_with_the_measured_row_for_the_orientation() {
        let d = crate::ios_display::get("com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro").expect("row");
        let up = SafeArea::ios(d, (1206, 2622), Rotation::Deg0);
        assert_eq!((up.source, up.size, up.scale), (Source::Measured, (1206, 2622), Some(3.0)));
        assert_eq!(up.insets, ins(186.0, 0.0, 102.0, 0.0));
        let v = up.to_json();
        assert_eq!(v["insets_pt"], json!({"top": 62.0, "left": 0.0, "bottom": 34.0, "right": 0.0}));
        assert_eq!(v["cutouts_pt"][0], json!({"left": 138.333, "top": 14.0, "width": 125.0, "height": 36.667}));
        let side = SafeArea::ios(d, (1206, 2622), Rotation::Deg90);
        assert_eq!(side.size, (2622, 1206));
        assert_eq!(side.to_json()["insets_pt"], json!({"top": 0.0, "left": 62.0, "bottom": 20.0, "right": 62.0}));
        // The island turns with the screen: on the right of a screen turned clockwise.
        let r = side.cutout().expect("island");
        assert!(r[0] > 2400.0 && r[2] < r[3], "{r:?}");
    }

    #[test]
    fn the_model_answers_where_no_report_can_be_read() {
        use crate::form_factor::FormFactor;
        use crate::platform::{AppleOs, Platform, SubPlatform};
        let info = DeviceInfo {
            udid: "U".into(),
            name: "n".into(),
            state: crate::device::DeviceState::Booted,
            runtime_id: "com.apple.CoreSimulator.SimRuntime.iOS-26-5".into(),
            device_type_id: "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro".into(),
            available: true,
            platform: Platform::Ios,
            form_factor: Some(FormFactor::Phone),
            sub_platform: Some(SubPlatform::Apple(AppleOs::Ios)),
            runner: None,
        };
        let m = model(&info, (1206, 2622), Rotation::Deg0, None).expect("a body");
        assert_eq!((m.source, m.size, m.rotation), (Source::Model, (1206, 2622), Rotation::Deg0));
        assert!(m.insets.top > 0.0 && m.insets.left == 0.0 && m.cutouts.len() == 1, "{m:?}");
        let side = model(&info, (1206, 2622), Rotation::Deg90, None).expect("a body");
        assert_eq!(m.scale, Some(3.0), "the kind's reference density");
        let own = model(&info, (1206, 2622), Rotation::Deg0, Some(Density::Dpi(480))).expect("a body");
        assert_eq!(own.scale, Some(3.0));
        let avd = model(&info, (1206, 2622), Rotation::Deg0, Some(Density::Dpi(320))).expect("a body");
        assert_eq!(avd.scale, Some(2.0), "the AVD's own density wins");
        assert_eq!(side.size, (2622, 1206));
        assert!(side.insets.right > 0.0 && side.insets.top == 0.0, "the island's side keeps out: {side:?}");
        let unknown = DeviceInfo { device_type_id: "com.apple.CoreSimulator.SimDeviceType.Nothing".into(), form_factor: None, ..info };
        assert!(model(&unknown, (100, 200), Rotation::Deg0, None).is_none_or(|m| m.source == Source::Model));
    }
}
