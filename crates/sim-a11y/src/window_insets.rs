//! A display's `insets` from `dumpsys window displays`' text (#4568): the one host parser the
//! stock path and `sim-core`'s `safe_area` share, written to give what `SimeeUi.parseInsetSources`,
//! `edges`, `cutoutInfo` and `insetsJson` (`crates/sim-android/native/SimeeUi.java`) give the native
//! reader in-process, so a stock frame and a native one read from the same window manager state
//! carry the same `insets`:
//!
//! - A display's sources are the `InsetsSource` lines of its `Display: … mDisplayId=<id>` section,
//!   each source once (the dump lists one again under its provider), and only the types a bar, a
//!   gesture area or the cutout has ([`insets_type`]; the keyboard's and the extra and climate
//!   bars' are left out). A source needs a `type=` and a `frame=`.
//! - On each side the largest source counts, and only visible ones unless the bars' `stable` edges
//!   or the cutout's are asked for ([`edges`]).
//! - A frame names its side with `sideHint=`, else by lying along an edge ([`side_of`]).
//! - `tappable_element` and the gesture areas are the sources of those types as they are now; the
//!   chrome's `status_bar` and `navigation_bar` are `visible` when any source of that type is.
//! - The cutout's shape is [`cutout_info`] over the bounding rects of the section's
//!   `mDisplayCutout=`.
//! - API 30 and up ([`API_FLOOR`]); a display with no source has no insets.
//!
//! What the host adds, because it reads the dump beside a frame and not in the process that took
//! the frame ([`display_insets`]): the dump must be whole, and describe the screen the frame does
//! (the same size and rotation), else the display has no `insets`.
//!
//! The same lines say where the software keyboard is ([`keyboard`], #4502): a `uiautomator dump`
//! lists no input method window, and a tap must keep off it. A floating keyboard takes no room from
//! the app, so its source is empty; the part of its window that takes touches says where it is
//! (`dumpsys window InputMethod`'s, #4735).

use std::collections::{HashMap, HashSet};

use crate::Bounds;
use crate::wire::{CutoutInfo, DisplayInsets, EdgeInsets, SystemBarsInsets, SystemChrome};

/// The first API level with `InsetsSource` lines in the dump and `WindowInsets` to match
/// (`SimeeUi.INSETS_API`).
pub const API_FLOOR: u32 = 30;

/// The line the stock read prints before `dumpsys window displays`' lines, with the device's API
/// level after it, and the line after them: a dump without the second was cut short.
pub const BEGIN: &str = "--simee-window-displays--";
pub const END: &str = "--simee-window-displays-end--";

/// The lines of `dumpsys window displays` that [`sources`], [`display_frames`] and [`cutout_rects`]
/// read, as the `grep -E` pattern the stock read filters the dump through on the device: a
/// display's header, its `DisplayFrames` line, its `InsetsSource` lines and its `mDisplayCutout=`.
pub const FILTER: &str = r"^ *(Display: |DisplayFrames |InsetsSource)|^ *mDisplayCutout=";

/// The lines of `dumpsys window InputMethod` that [`keyboard`] reads, filtered the same way: which
/// display the input method's window is on and the part of it that takes touches.
pub const KEYBOARD_FILTER: &str = r"^ *(mDisplayId=|touchable region=)";

/// One source's side of the display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

/// One `InsetsSource` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// A `WindowInsets.Type` name: `statusBars`, `navigationBars`, `captionBar`, `displayCutout`,
    /// `systemGestures`, `mandatorySystemGestures` or `tappableElement`.
    pub kind: &'static str,
    /// Left, top, right, bottom.
    pub frame: [i64; 4],
    pub visible: bool,
    /// `sideHint=`, when the dump names one of the four.
    pub side: Option<Side>,
}

/// The `WindowInsets.Type` an `InsetsSource`'s type names (`statusBars`, or older releases'
/// `ITYPE_STATUS_BAR`), or `None` for one that isn't a bar, gesture area or cutout (the keyboard).
/// `SimeeUi.insetType`.
pub fn insets_type(raw: &str) -> Option<&'static str> {
    let t = raw.to_uppercase().replace('_', "");
    if t.contains("EXTRA") || t.contains("CLIMATE") {
        None
    } else if t.contains("MANDATORY") && t.contains("GESTURE") {
        Some("mandatorySystemGestures")
    } else if t.contains("GESTURE") {
        Some("systemGestures")
    } else if t.contains("TAPPABLE") {
        Some("tappableElement")
    } else if t.contains("STATUSBAR") {
        Some("statusBars")
    } else if t.contains("NAVIGATIONBAR") {
        Some("navigationBars")
    } else if t.contains("CAPTION") {
        Some("captionBar")
    } else if t.contains("CUTOUT") {
        Some("displayCutout")
    } else {
        None
    }
}

/// Each display's section of the dump by display id: the lines from its `Display: …` header to the
/// next one. A header with no `mDisplayId=<n>` starts a section nobody reads. A display listed
/// twice reads as one section, as `SimeeUi.parseInsetSources` does.
pub fn sections(dump: &str) -> HashMap<i64, Vec<&str>> {
    let mut out: HashMap<i64, Vec<&str>> = HashMap::new();
    let mut current: Option<i64> = None;
    for line in dump.lines() {
        if line.trim().starts_with("Display: ") {
            current = after(line, &["mDisplayId="]).and_then(|v| digits(v)?.parse().ok());
            if let Some(id) = current {
                out.entry(id).or_default().push(line);
            }
        } else if let Some(id) = current {
            out.entry(id).or_default().push(line);
        }
    }
    out
}

/// The sources of a display's section (`SimeeUi.parseInsetSources`): each once.
pub fn sources(section: &[&str]) -> Vec<Source> {
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for raw in section {
        let line = raw.trim();
        if line.starts_with("Display: ") {
            seen.clear();
        } else if line.starts_with("InsetsSource") {
            let Some(raw_type) = after(line, &["type=", "Type="]).and_then(token) else { continue };
            let Some(frame) = after(line, &["frame=", "Frame="]).and_then(frame_numbers) else { continue };
            let Some(kind) = insets_type(raw_type) else { continue };
            let key = after_word(line, "id=").and_then(token).unwrap_or(line);
            if !seen.insert(key) {
                continue;
            }
            let visible = after(line, &["visible=", "Visible="]).is_some_and(|v| v.starts_with("true"));
            let side = match after(line, &["sideHint="]).and_then(word) {
                Some("TOP") => Some(Side::Top),
                Some("BOTTOM") => Some(Side::Bottom),
                Some("LEFT") => Some(Side::Left),
                Some("RIGHT") => Some(Side::Right),
                _ => None,
            };
            out.push(Source { kind, frame, visible, side });
        }
    }
    out
}

/// `DisplayFrames w=720 h=1280 r=0`: the display's size as it shows and its `Surface` rotation.
pub fn display_frames(section: &[&str]) -> Option<(i32, i32, u8)> {
    let line = section.iter().map(|l| l.trim_start()).find(|l| l.starts_with("DisplayFrames "))?;
    let field = |key: &str| line.split_whitespace().find_map(|f| f.strip_prefix(key)?.parse::<i32>().ok());
    Some((field("w=")?, field("h=")?, u8::try_from(field("r=")?).ok()?))
}

/// The non-empty bounding rects of a section's `mDisplayCutout=`, as left, top, right, bottom: the
/// rects `DisplayCutout.getBoundingRects()` gives an app. `None` when the section has no such line
/// (the host can't say), `Some(empty)` for no cutout.
pub fn cutout_rects(section: &[&str]) -> Option<Vec<[i64; 4]>> {
    let line = section.iter().map(|l| l.trim_start()).find(|l| l.starts_with("mDisplayCutout="))?;
    let Some(bounds) = line.find("boundingRect={").map(|i| &line[i..]) else { return Some(Vec::new()) };
    let bounds = bounds.split(']').next().unwrap_or_default();
    Some(
        bounds
            .split("Rect(")
            .skip(1)
            .filter_map(|r| {
                let body = r.split(')').next()?;
                let n: Vec<i64> = body.split([',', '-']).filter_map(|s| s.trim().parse().ok()).collect();
                let rect: [i64; 4] = n.try_into().ok()?;
                (rect[2] > rect[0] && rect[3] > rect[1]).then_some(rect)
            })
            .collect(),
    )
}

/// The side of the display a source's frame lies along when the dump names none, as
/// `InsetsSource.calculateInsets` decides.
pub fn side_of(s: &Source, (w, h): (i64, i64)) -> Option<Side> {
    if s.side.is_some() {
        return s.side;
    }
    let [l, t, r, b] = s.frame;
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

/// The edges the sources of `types` take from a display `w` by `h`: on each side the largest of
/// them, as `WindowInsets.getInsets` takes it. Only the visible ones count unless
/// `ignore_visibility` (`getInsetsIgnoringVisibility`). `SimeeUi.edges`.
pub fn edges(sources: &[Source], ignore_visibility: bool, (w, h): (i32, i32), types: &[&str]) -> EdgeInsets {
    let mut e = EdgeInsets::default();
    let (wide, high) = (i64::from(w), i64::from(h));
    for s in sources {
        let [l, t, r, b] = s.frame;
        if !types.contains(&s.kind) || !(ignore_visibility || s.visible) || r <= l || b <= t {
            continue;
        }
        let Some(side) = side_of(s, (wide, high)) else { continue };
        let (slot, inset) = match side {
            Side::Top => (&mut e.top, b),
            Side::Bottom => (&mut e.bottom, high - t),
            Side::Left => (&mut e.left, r),
            Side::Right => (&mut e.right, wide - l),
        };
        let inset = inset.clamp(0, wide.max(high));
        *slot = (*slot).max(i32::try_from(inset).unwrap_or(i32::MAX));
    }
    e
}

fn shows(sources: &[Source], kind: &str) -> bool {
    sources.iter().any(|s| s.kind == kind && s.visible)
}

/// The shape of a display's cutout (`SimeeUi.cutoutInfo`, AutoMobile's
/// `DisplayCutoutInfo.fromBoundingRects`): `none` for no cutout, `notch` for one broad shallow
/// obstruction along an edge, `hole_punch` for one small obstruction clear of every edge, else
/// `unknown`, with the bounds kept. `rects` is each non-empty box, `None` when there is no cutout.
pub fn cutout_info(rects: Option<&[[i64; 4]]>, (w, h): (i32, i32)) -> CutoutInfo {
    let unknown = CutoutInfo { classification: "unknown".into(), bounds: None };
    let Some(rects) = rects else { return CutoutInfo { classification: "none".into(), bounds: None } };
    let (w, h) = (i64::from(w), i64::from(h));
    if w <= 0 || h <= 0 || rects.is_empty() {
        return unknown;
    }
    let mut bounds = Vec::new();
    for r in rects {
        if r[2] - r[0] <= 0 || r[3] - r[1] <= 0 || r[0] < 0 || r[1] < 0 || r[2] > w || r[3] > h {
            return unknown;
        }
        // Inside the display, so inside an i32.
        let to = |v: i64| i32::try_from(v).unwrap_or(i32::MAX);
        let b = Bounds { x: to(r[0]), y: to(r[1]), width: to(r[2] - r[0]), height: to(r[3] - r[1]) };
        bounds.push(b);
    }
    let mut kind = "unknown";
    if let [r] = rects {
        let (bw, bh) = (r[2] - r[0], r[3] - r[1]);
        let notch = ((r[1] == 0 || r[3] == h) && bw * 5 >= w && bh * 4 <= h) || ((r[0] == 0 || r[2] == w) && bh * 5 >= h && bw * 4 <= w);
        let touches = r[0] == 0 || r[1] == 0 || r[2] == w || r[3] == h;
        let hole = !touches && bw * 6 <= w && bh * 6 <= h && bw * bh * 100 <= w * h;
        kind = if notch {
            "notch"
        } else if hole {
            "hole_punch"
        } else {
            "unknown"
        };
    }
    CutoutInfo { classification: kind.into(), bounds: Some(bounds) }
}

/// A display's insets from its sources (`SimeeUi.insetsJson`), `None` when the dump has no source
/// for it. `cutout` is [`cutout_rects`].
pub fn insets_of(sources: &[Source], size: (i32, i32), cutout: Option<&[[i64; 4]]>) -> Option<DisplayInsets> {
    if sources.is_empty() {
        return None;
    }
    let bars = ["statusBars", "navigationBars", "captionBar"];
    let (status, nav) = (shows(sources, "statusBars"), shows(sources, "navigationBars"));
    let state = |on: bool| if on { "visible" } else { "hidden" };
    Some(DisplayInsets {
        source: "window-manager-dump".into(),
        units: "physical-pixels".into(),
        system_bars: SystemBarsInsets { visible: edges(sources, false, size, &bars), stable: edges(sources, true, size, &bars) },
        display_cutout: edges(sources, true, size, &["displayCutout"]),
        display_cutout_info: cutout_info(cutout, size),
        system_gestures: edges(sources, false, size, &["systemGestures"]),
        mandatory_system_gestures: edges(sources, false, size, &["mandatorySystemGestures"]),
        tappable_element: edges(sources, false, size, &["tappableElement"]),
        system_chrome: SystemChrome {
            visibility: if status && nav {
                "visible"
            } else if !status && !nav {
                "hidden"
            } else {
                "partial"
            }
            .into(),
            status_bar: state(status).into(),
            navigation_bar: state(nav).into(),
        },
    })
}

/// What the stock read printed of `dumpsys window displays`, taken apart by [`Window::split`]: the
/// device's API level and the dump when it came whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Window {
    /// `ro.build.version.sdk`, when the read said.
    pub api: Option<u32>,
    /// The dump's lines, only when [`END`] followed them (a dump cut short is `None`) and the
    /// device was at [`API_FLOOR`] or above (a lower one prints none).
    pub dump: Option<String>,
}

impl Window {
    /// The part of a stock read's text from [`BEGIN`] on, taken apart: the API level on the
    /// [`BEGIN`] line, then the dump up to [`END`]. `text` has no marker when the read ended before it.
    pub fn split(text: &str) -> Window {
        let Some(at) = text.rfind(BEGIN) else { return Window::default() };
        let rest = &text[at + BEGIN.len()..];
        let (head, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let api = head.trim().strip_prefix("sdk=").and_then(|v| v.trim().parse::<u32>().ok());
        let dump = body.find(END).filter(|_| api.is_some_and(|a| a >= API_FLOOR)).map(|i| body[..i].to_owned());
        Window { api, dump }
    }
}

/// The section of `window`'s dump that describes the screen a frame read: display `id`'s, when the
/// dump came whole from a device at [`API_FLOOR`] or above and the section's `DisplayFrames` says
/// the display is the `size` and `rotation` the frame read. A display of another size or rotation
/// is not the screen the frame describes (it turned between the dump and the read), and a section
/// with no `DisplayFrames` can't be told to be.
fn section_of(window: &Window, id: i64, size: (i32, i32), rotation: u8) -> Option<Vec<&str>> {
    if window.api? < API_FLOOR {
        return None;
    }
    let section = sections(window.dump.as_deref()?).remove(&id)?;
    (display_frames(&section)? == (size.0, size.1, rotation)).then_some(section)
}

/// Where the software keyboard is on display `id` (`section_of` says when the dump can tell): the
/// box of its visible `ime` source, which is the part of the input method's window that covers the
/// app (the window itself is as tall as the screen). A floating keyboard's source is empty: its box
/// is then the one around the part of its window that takes touches, which is the box Android
/// gives the window to accessibility services, and so the native reader's. It takes in the strip of
/// the navigation bar the window draws. `None` when it is hidden or on another display.
pub fn keyboard(window: &Window, id: i64, size: (i32, i32), rotation: u8) -> Option<Bounds> {
    let screen = Bounds { x: 0, y: 0, width: size.0, height: size.1 };
    section_of(window, id, size, rotation)?.iter().map(|l| l.trim()).filter(|l| l.starts_with("InsetsSource")).find_map(|line| {
        let kind = after(line, &["type=", "Type="]).and_then(token)?;
        // `ime`, or older releases' `ITYPE_IME`.
        if !matches!(kind.to_uppercase().as_str(), "IME" | "ITYPE_IME") || !after(line, &["visible=", "Visible="])?.starts_with("true") {
            return None;
        }
        let [l, t, r, b] = after(line, &["frame=", "Frame="]).and_then(frame_numbers)?.map(|v| i32::try_from(v).unwrap_or(0));
        let shown = |b: Bounds| crate::ios_act::intersect(b, screen).filter(|b| b.width > 0 && b.height > 0);
        shown(Bounds::from_corners(l, t, r, b)).or_else(|| shown(touchable(window.dump.as_deref()?, id)?))
    })
}

/// [`keyboard`] on the display as the dump itself describes it: `Err` when the dump can't tell.
pub fn keyboard_now(window: &Window, id: i64) -> Result<Option<Bounds>, String> {
    let unknown = || format!("no window manager lines for display {id}");
    let mut sections = window.dump.as_deref().map(sections).ok_or_else(unknown)?;
    let (w, h, rotation) = sections.remove(&id).and_then(|s| display_frames(&s)).ok_or_else(unknown)?;
    Ok(keyboard(window, id, (w, h), rotation))
}

/// The box around what takes touches in the input method's window on display `id`: the `touchable
/// region=SkRegion((l,t,r,b)…)` line after that display's `mDisplayId=` line.
fn touchable(dump: &str, id: i64) -> Option<Bounds> {
    let mut on = None;
    let region = dump.lines().map(str::trim).find_map(|line| {
        if let Some(rest) = line.strip_prefix("mDisplayId=") {
            on = digits(rest).and_then(|d| d.parse::<i64>().ok());
        }
        line.strip_prefix("touchable region=SkRegion(").filter(|_| on == Some(id))
    })?;
    let rects = region.split('(').filter_map(|r| {
        let mut sides = r.split(')').next()?.split(',').map(|n| n.trim().parse::<i32>().ok());
        Some((sides.next()??, sides.next()??, sides.next()??, sides.next()??))
    });
    let (l, t, r, b) = rects.reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))?;
    Some(Bounds::from_corners(l, t, r, b))
}

/// The `insets` a stock frame's display gets: those of the dump's section for the screen the frame
/// read (`section_of`), else none, and never an error.
pub fn display_insets(window: &Window, id: i64, size: (i32, i32), rotation: u8) -> Option<DisplayInsets> {
    let section = &section_of(window, id, size, rotation)?;
    // The native reader's `Display.getCutout()`: null is no cutout (the dump's rects are all empty),
    // and a cutout it can't read is `unknown` (the section has no `mDisplayCutout=` line). A cutout
    // that is only a waterfall has no rects, so the host reads it as none where the framework
    // says `unknown`.
    let cutout = match cutout_rects(section) {
        Some(rects) if rects.is_empty() => None,
        Some(rects) => Some(rects),
        None => Some(Vec::new()),
    };
    insets_of(&sources(section), size, cutout.as_deref())
}

// ---- Text helpers: the regexes `SimeeUi` reads a line with ----------------------------------------

/// What follows the first of `keys` found in `line` (the earliest, as one regex alternation finds it).
fn after<'a>(line: &'a str, keys: &[&str]) -> Option<&'a str> {
    keys.iter().filter_map(|k| line.find(k).map(|i| (i, k.len()))).min().map(|(i, n)| &line[i + n..])
}

/// What follows the first `key` that starts a word (`\bid=`).
fn after_word<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(i) = line[from..].find(key) {
        let at = from + i;
        if line[..at].chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || c == '_')) {
            return Some(&line[at + key.len()..]);
        }
        from = at + key.len();
    }
    None
}

/// The run of non-space characters at the start of `s` (`\S+`).
fn token(s: &str) -> Option<&str> {
    let t = s.split_whitespace().next()?;
    (!s.starts_with(char::is_whitespace)).then_some(t)
}

/// The run of word characters at the start of `s` (`\w+`).
fn word(s: &str) -> Option<&str> {
    let n = s.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(s.len());
    (n > 0).then(|| &s[..n])
}

fn digits(s: &str) -> Option<&str> {
    let n = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    (n > 0).then(|| &s[..n])
}

/// The four numbers after `frame=`, `[0,0][720,48]` or `Rect(0, 0 - 720, 48)`.
fn frame_numbers(s: &str) -> Option<[i64; 4]> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(4);
    let mut i = 0;
    while i < b.len() && out.len() < 4 {
        let neg = b[i] == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit);
        if b[i].is_ascii_digit() || neg {
            let start = i;
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            out.push(s[start..i].parse::<i64>().ok()?);
        } else {
            i += 1;
        }
    }
    out.try_into().ok()
}

#[cfg(test)]
#[path = "window_insets_tests.rs"]
mod tests;
