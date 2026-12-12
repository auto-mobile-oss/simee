//! Where a desktop window reopens (#2025, after #288's saved placement): a saved frame put back
//! onto the monitors there are now.
//!
//! A frame is saved as its top-left in desktop pixels, its content size in points, and, when they
//! are known, the scale, the monitor and its work area it was on, and its state: normal,
//! maximized, or snapped to a zone of the work area (a half, a quarter, a Snap Layouts column).
//! [`capture`] makes one from what the window system reports; [`restore`] puts it back:
//!
//! - on the same monitor when it is still there, at the same place;
//! - on that monitor at its new place when the monitors were rearranged (one monitor of its size
//!   and scale, somewhere else);
//! - else on the monitor the frame overlaps most, else the nearest one (the primary breaks a tie),
//!   moved onto it;
//! - at its size in points, so a monitor of another scale shows it as large as before, never
//!   larger than the work area;
//! - inside the work area, which leaves out the taskbar, Dock and menu bar on whatever edge they
//!   are: a frame whose title bar is out of it, or that was moved, is put wholly inside it;
//! - maximized or snapped as it was: a snapped frame fills the same zone of the new work area.
//!
//! A frame saved before #2025 (no monitor recorded) keeps #288's rule, so pop-outs saved then
//! reopen where they did: kept as it was while a point on its title bar (`LEGACY_GRAB` pixels
//! in) is inside any monitor's bounds, work area or not.
//!
//! A new window opened by a drop goes wholly inside the work area under the pointer
//! ([`open_at`]), and a window the system holds (maximized, full screen, snapped) is one the app
//! leaves at its size ([`held`]).
//!
//! Pure geometry, no window system: the desktop turns its displays into [`Monitor`]s.

use serde::{Deserialize, Serialize};

/// A rectangle in desktop pixels; origins may be negative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect { x, y, width, height }
    }

    /// From the `(origin, size)` pairs window systems report.
    pub const fn of(((x, y), (width, height)): ((i32, i32), (u32, u32))) -> Rect {
        Rect { x, y, width, height }
    }

    fn right(&self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }

    fn bottom(&self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }

    fn contains(&self, (x, y): (i64, i64)) -> bool {
        x >= i64::from(self.x) && y >= i64::from(self.y) && x < self.right() && y < self.bottom()
    }

    /// How many pixels this and `other` share.
    fn overlap(&self, other: &Rect) -> u64 {
        let w = self.right().min(other.right()) - i64::from(self.x).max(i64::from(other.x));
        let h = self.bottom().min(other.bottom()) - i64::from(self.y).max(i64::from(other.y));
        if w <= 0 || h <= 0 { 0 } else { w as u64 * h as u64 }
    }

    /// How far apart this and `other` are: the gaps across and down, added; 0 when they touch.
    fn distance(&self, other: &Rect) -> i64 {
        let gap = |lo: i64, hi: i64, olo: i64, ohi: i64| (olo - hi).max(lo - ohi).max(0);
        gap(i64::from(self.x), self.right(), i64::from(other.x), other.right())
            + gap(i64::from(self.y), self.bottom(), i64::from(other.y), other.bottom())
    }
}

/// One monitor: its bounds and its work area (the bounds less the taskbar, Dock, menu bar and
/// docked panels) in desktop pixels, its pixels per point, and whether it is the primary one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub bounds: Rect,
    pub work: Rect,
    pub scale: f64,
    pub primary: bool,
}

impl Monitor {
    /// Its scale, 1 when the system gave none that makes sense.
    fn scale(&self) -> f64 {
        sane_scale(self.scale).unwrap_or(1.0)
    }
}

fn sane_scale(scale: f64) -> Option<f64> {
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

/// A zone of a work area, each part a fraction of it: `{0, 0, 0.5, 1}` is its left half.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Zone {
    /// This zone of `work`, in pixels.
    pub fn of(&self, work: Rect) -> Rect {
        let at = |frac: f32, len: u32| (f64::from(frac) * f64::from(len)).round() as i64;
        let (x0, y0) = (at(self.x, work.width), at(self.y, work.height));
        let (x1, y1) = (at(self.x + self.width, work.width), at(self.y + self.height, work.height));
        Rect {
            x: (i64::from(work.x) + x0) as i32,
            y: (i64::from(work.y) + y0) as i32,
            width: (x1 - x0).max(1) as u32,
            height: (y1 - y0).max(1) as u32,
        }
    }
}

/// How a window was: as its frame says, maximized, or snapped to a zone of its work area.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum State {
    #[default]
    Normal,
    Maximized,
    Snapped {
        zone: Zone,
    },
}

/// A window's saved place.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// The frame's top-left, in desktop pixels. While maximized, the frame it restores to.
    pub position: (i32, i32),
    /// The content's size in points; while maximized, the restored frame's.
    pub size: (f32, f32),
    /// The monitor's scale when it was saved; none in a frame from before #2025.
    #[serde(default)]
    pub scale: Option<f64>,
    /// The bounds of the monitor it was on.
    #[serde(default)]
    pub monitor: Option<Rect>,
    #[serde(default)]
    pub state: State,
}

impl Saved {
    /// A frame as #288 saved it: a place and a size, nothing about its monitor or state.
    pub fn frame(position: (i32, i32), size: (f32, f32)) -> Saved {
        Saved { position, size, scale: None, monitor: None, state: State::Normal }
    }
}

/// How [`restore`] found the monitor a window reopens on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// The monitor it was saved on, where it was.
    Same,
    /// The monitor it was saved on, somewhere else now (the monitors were rearranged).
    Moved,
    /// The monitor the saved frame overlaps most.
    Overlap,
    /// None it overlaps: the nearest.
    Nearest,
    /// No monitors to check (a headless run): where it was.
    Unchecked,
}

/// Where a window reopens: its frame's top-left in desktop pixels, its content size in points,
/// the scale of the monitor it is on, and how it was.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Restored {
    pub position: (i32, i32),
    pub size: (f32, f32),
    pub scale: f64,
    pub state: State,
    pub found: Found,
}

/// How far into a frame, in points, the place that drags it is: on its title bar.
const GRAB: (f64, f64) = (40.0, 5.0);

/// #288's title-bar point, in pixels from a frame's top-left, for frames that know no monitor.
const LEGACY_GRAB: (i64, i64) = (80, 10);

/// Puts `saved` back onto `monitors` (the module's rules).
pub fn restore(saved: &Saved, monitors: &[Monitor]) -> Restored {
    let size = (positive(saved.size.0), positive(saved.size.1));
    let Some((m, found)) = pick(saved, size, monitors) else {
        return Restored {
            position: saved.position,
            size,
            scale: saved.scale.and_then(sane_scale).unwrap_or(1.0),
            state: saved.state,
            found: Found::Unchecked,
        };
    };
    let scale = m.scale();
    // A frame from before #2025 whose title bar is on a monitor stays exactly as it was (#288).
    let legacy = (i64::from(saved.position.0) + LEGACY_GRAB.0, i64::from(saved.position.1) + LEGACY_GRAB.1);
    if saved.monitor.is_none() && !matches!(saved.state, State::Snapped { .. }) && monitors.iter().any(|m| m.bounds.contains(legacy)) {
        return Restored { position: saved.position, size, scale, state: saved.state, found };
    }
    let old_scale = saved.scale.and_then(sane_scale).unwrap_or(scale);
    // Its place: the same offset from its monitor's corner, in points, when the monitor it was on
    // is known and it moves off where it was; else where it was.
    let position = match (found, saved.monitor) {
        (Found::Same | Found::Moved | Found::Nearest, Some(old)) => {
            let at = |p: i32, old: i32, new: i32| {
                let points = (f64::from(p) - f64::from(old)) / old_scale;
                (f64::from(new) + points * scale).round() as i32
            };
            (at(saved.position.0, old.x, m.bounds.x), at(saved.position.1, old.y, m.bounds.y))
        }
        _ => saved.position,
    };
    // Never larger than the work area.
    let w = m.work;
    let size = (size.0.min((f64::from(w.width) / scale) as f32), size.1.min((f64::from(w.height) / scale) as f32));
    let px = |points: f32| (f64::from(points) * scale).round() as i64;
    let grab = (i64::from(position.0) + (GRAB.0 * scale) as i64, i64::from(position.1) + (GRAB.1 * scale) as i64);
    let stays = matches!(found, Found::Same | Found::Overlap) && w.contains(grab);
    let position = if stays {
        position
    } else {
        let clamp = |v: i32, lo: i32, len: u32, size: i64| {
            let hi = (i64::from(lo) + i64::from(len) - size).max(i64::from(lo));
            i64::from(v).clamp(i64::from(lo), hi) as i32
        };
        (clamp(position.0, w.x, w.width, px(size.0)), clamp(position.1, w.y, w.height, px(size.1)))
    };
    match saved.state {
        State::Snapped { zone } => {
            let r = zone.of(w);
            let points = |len: u32| (f64::from(len) / scale) as f32;
            Restored { position: (r.x, r.y), size: (points(r.width), points(r.height)), scale, state: saved.state, found }
        }
        state => Restored { position, size, scale, state, found },
    }
}

fn positive(points: f32) -> f32 {
    if points.is_finite() && points >= 1.0 { points } else { 1.0 }
}

/// The monitor a saved frame of `size` points reopens on, and how it was found.
fn pick(saved: &Saved, size: (f32, f32), monitors: &[Monitor]) -> Option<(Monitor, Found)> {
    let first = *monitors.first()?;
    if let Some(old) = saved.monitor {
        let same_scale = |m: &Monitor| saved.scale.is_none_or(|s| (s - m.scale).abs() < 1e-6);
        if let Some(m) = monitors.iter().find(|m| m.bounds == old) {
            return Some((*m, Found::Same));
        }
        let mut like = monitors.iter().filter(|m| (m.bounds.width, m.bounds.height) == (old.width, old.height) && same_scale(m));
        if let (Some(m), None) = (like.next(), like.next()) {
            return Some((*m, Found::Moved));
        }
    }
    // The frame in pixels, one rect measured against every monitor. Its scale when saved; for a
    // frame that knows none, that of the monitor under its top-left (the primary's, else 1), so a
    // frame straddling monitors of two scales isn't counted larger on the denser one.
    let scale = saved.scale.and_then(sane_scale).unwrap_or_else(|| {
        let at = (i64::from(saved.position.0), i64::from(saved.position.1));
        monitors.iter().find(|m| m.bounds.contains(at)).or_else(|| monitors.iter().find(|m| m.primary)).map_or(1.0, Monitor::scale)
    });
    let px = |points: f32| (f64::from(points) * scale).round().min(f64::from(u32::MAX)) as u32;
    let frame = Rect { x: saved.position.0, y: saved.position.1, width: px(size.0), height: px(size.1) };
    let best = monitors.iter().map(|m| (m, m.bounds.overlap(&frame))).max_by_key(|&(m, area)| (area, m.primary));
    if let Some((m, area)) = best
        && area > 0
    {
        return Some((*m, Found::Overlap));
    }
    let nearest = monitors.iter().min_by_key(|m| (m.bounds.distance(&frame), !m.primary)).copied().unwrap_or(first);
    Some((nearest, Found::Nearest))
}

/// What a window system reports of a window's place (Rune's `WindowPlacement`), in desktop pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Observed {
    /// The frame's top-left.
    pub position: (i32, i32),
    /// The content: its top-left and size.
    pub content: Rect,
    pub scale: f64,
    pub maximized: bool,
    pub minimized: bool,
    pub full_screen: bool,
    /// While maximized or minimized, the frame restoring returns to (its top-left and content
    /// size), where the system keeps one.
    pub restore: Option<Rect>,
    /// The monitor it is on, and that monitor's work area.
    pub monitor: Option<Rect>,
    pub work: Option<Rect>,
}

/// What to save of a window's place: none while it is minimized or full screen with no frame to
/// return to, or when its scale makes no sense. A maximized window saves the frame it restores to;
/// where `snaps` (Windows' Snap, as in [`held`]) a frame that fills a zone of its work area is saved as
/// snapped there ([`snap_zone`]); elsewhere nothing holds it in the zone, so it is saved plain.
pub fn capture(o: &Observed, snaps: bool) -> Option<Saved> {
    let scale = sane_scale(o.scale)?;
    let points = |px: u32| (f64::from(px) / scale) as f32;
    let saved = |position: (i32, i32), size: (u32, u32), state| Saved {
        position,
        size: (points(size.0), points(size.1)),
        scale: Some(scale),
        monitor: o.monitor,
        state,
    };
    if o.full_screen || o.minimized {
        let r = o.restore.filter(|_| !o.full_screen)?;
        return Some(saved((r.x, r.y), (r.width, r.height), if o.maximized { State::Maximized } else { State::Normal }));
    }
    if o.maximized {
        let r = o.restore.unwrap_or(Rect { x: o.position.0, y: o.position.1, ..o.content });
        return Some(saved((r.x, r.y), (r.width, r.height), State::Maximized));
    }
    let state = o.work.filter(|_| snaps).and_then(|w| snap_zone(o.content, w)).map_or(State::Normal, |zone| State::Snapped { zone });
    Some(saved(o.position, (o.content.width, o.content.height), state))
}

/// Whether the window system holds a window where it is, so the app shouldn't resize it (a
/// device's turn, a sidebar shown): maximized, full screen, or, where `snaps` (Windows' Snap),
/// filling a zone of its work area ([`snap_zone`]) or its full height at any width (Windows'
/// vertical maximize: a double-click on the top edge, or Win+Shift+Up). A resize would take it
/// out of that state.
pub fn held(o: &Observed, snaps: bool) -> bool {
    o.maximized || o.full_screen || (snaps && o.work.is_some_and(|w| snap_zone(o.content, w).is_some() || fills_height(o.content, w)))
}

/// Whether `frame` spans `work`'s full height, top to bottom, at any width, within 8 pixels or 1%
/// of it ([`snap_zone`]'s tolerance). Not a zone: a restore can't put a window back at it.
fn fills_height(frame: Rect, work: Rect) -> bool {
    let tolerance = (f64::from(work.height) / 100.0).max(8.0);
    work.height > 0
        && (f64::from(frame.y) - f64::from(work.y)).abs() <= tolerance
        && (f64::from(frame.height) - f64::from(work.height)).abs() <= tolerance
}

/// How far into a new window, in points, the pointer that opened it is: on its title bar.
const DROP_GRAB: (f64, f64) = (80.0, 10.0);

/// Where a new window of `size` points opened by a drop at desktop point `at` goes: its title bar
/// under the pointer, on the monitor under it (else the nearest; the primary breaks a tie), and
/// wholly inside that monitor's work area, so a drop by a screen's edge or on the taskbar opens
/// no window off-screen or under the taskbar. A window larger than the work area keeps its
/// top-left corner in it. With no monitors to check (a headless run), the title bar under the
/// pointer at 2x. On macOS with displays of mixed scales, the physical rects the desktop builds
/// its monitors from can overlap, so the monitor picked (and so the work area) can be the wrong
/// one near where they meet; that waits on Rune reporting logical rects.
pub fn open_at(at: (i32, i32), size: (f32, f32), monitors: &[Monitor]) -> (i32, i32) {
    let point = (i64::from(at.0), i64::from(at.1));
    let under = monitors.iter().find(|m| m.bounds.contains(point)).or_else(|| {
        let spot = Rect::new(at.0, at.1, 1, 1);
        monitors.iter().min_by_key(|m| (m.bounds.distance(&spot), !m.primary))
    });
    let Some(m) = under else {
        return (at.0.saturating_sub((DROP_GRAB.0 * 2.0) as i32), at.1.saturating_sub((DROP_GRAB.1 * 2.0) as i32));
    };
    let scale = m.scale();
    let px = |points: f32| (f64::from(positive(points)) * scale).round() as i64;
    let start = (point.0 - (DROP_GRAB.0 * scale).round() as i64, point.1 - (DROP_GRAB.1 * scale).round() as i64);
    let w = m.work;
    let clamp = |v: i64, lo: i32, len: u32, size: i64| {
        let hi = (i64::from(lo) + i64::from(len) - size).max(i64::from(lo));
        v.clamp(i64::from(lo), hi) as i32
    };
    (clamp(start.0, w.x, w.width, px(size.0)), clamp(start.1, w.y, w.height, px(size.1)))
}

/// The fractions a snapped frame's size takes of its work area, and those its offset takes.
const SIZES: [f32; 6] = [0.25, 1.0 / 3.0, 0.5, 2.0 / 3.0, 0.75, 1.0];
const OFFSETS: [f32; 6] = [0.0, 0.25, 1.0 / 3.0, 0.5, 2.0 / 3.0, 0.75];

/// The zone of `work` a frame fills, as snapping makes them: it spans the work area's height or
/// width (halves, Snap Layouts' columns and a portrait monitor's rows) or is a quarter in a
/// corner, each edge on a quarter or third of it, within 8 pixels or 1% of it (Windows' invisible
/// resize borders). None for any other frame.
pub fn snap_zone(frame: Rect, work: Rect) -> Option<Zone> {
    if work.width == 0 || work.height == 0 {
        return None;
    }
    let axis = |at: i32, len: u32, lo: i32, span: u32| -> Option<(f32, f32)> {
        let tolerance = (f64::from(span) / 100.0).max(8.0);
        let near = |px: f64, frac: f32| (px - f64::from(frac) * f64::from(span)).abs() <= tolerance;
        let offset = f64::from(at) - f64::from(lo);
        let o = OFFSETS.iter().copied().find(|&f| near(offset, f))?;
        let s = SIZES.iter().copied().find(|&f| near(f64::from(len), f))?;
        // It ends inside the work area.
        (o + s <= 1.0 + 1e-4).then_some((o, s))
    };
    let (x, width) = axis(frame.x, frame.width, work.x, work.width)?;
    let (y, height) = axis(frame.y, frame.height, work.y, work.height)?;
    let full = |f: f32| (f - 1.0).abs() < 1e-4;
    let half = |f: f32| (f - 0.5).abs() < 1e-4;
    let corner = |o: f32| o.abs() < 1e-4 || half(o);
    let quarter = half(width) && half(height) && corner(x) && corner(y);
    (full(width) || full(height) || quarter).then_some(Zone { x, y, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x laptop, 3024 x 1964, its menu bar 74 px.
    fn laptop() -> Monitor {
        Monitor { bounds: Rect::new(0, 0, 3024, 1964), work: Rect::new(0, 74, 3024, 1890), scale: 2.0, primary: true }
    }

    /// A 1.5x 4K monitor right of it, its taskbar along the bottom (72 px).
    fn monitor_at(x: i32, y: i32) -> Monitor {
        Monitor { bounds: Rect::new(x, y, 3840, 2160), work: Rect::new(x, y, 3840, 2088), scale: 1.5, primary: false }
    }

    fn saved_on(m: &Monitor, position: (i32, i32), size: (f32, f32), state: State) -> Saved {
        Saved { position, size, scale: Some(m.scale), monitor: Some(m.bounds), state }
    }

    #[test]
    fn a_frame_on_a_monitor_still_there_reopens_where_it_was() {
        let (l, m) = (laptop(), monitor_at(3024, 0));
        let s = saved_on(&m, (3500, 200), (800.0, 600.0), State::Normal);
        let r = restore(&s, &[l, m]);
        assert_eq!((r.position, r.size, r.scale, r.found), ((3500, 200), (800.0, 600.0), 1.5, Found::Same));
        // A frame from before #2025 knows no monitor: the one it overlaps.
        let r = restore(&Saved::frame((3500, 200), (800.0, 600.0)), &[l, m]);
        assert_eq!((r.position, r.scale, r.found), ((3500, 200), 1.5, Found::Overlap));
    }

    #[test]
    fn rearranged_monitors_carry_the_window_with_its_monitor() {
        let (l, m) = (laptop(), monitor_at(3024, 0));
        let s = saved_on(&m, (3500, 200), (800.0, 600.0), State::Normal);
        // The monitor now left of the laptop and lower.
        let moved = monitor_at(-3840, 300);
        let r = restore(&s, &[l, moved]);
        assert_eq!(r.found, Found::Moved);
        assert_eq!(r.position, (-3840 + 476, 300 + 200), "the same offset from its corner");
        // Two monitors like it: which one is unknown, so the frame's own place decides.
        let r = restore(&s, &[l, moved, monitor_at(0, -2160)]);
        assert_ne!(r.found, Found::Moved);
    }

    #[test]
    fn an_unplugged_monitors_window_comes_onto_one_there_whole() {
        let (l, m) = (laptop(), monitor_at(3024, 0));
        let s = saved_on(&m, (6000, 1500), (800.0, 600.0), State::Normal);
        let r = restore(&s, &[l]);
        assert_eq!((r.found, r.scale), (Found::Nearest, 2.0));
        assert_eq!(r.size, (800.0, 600.0), "as large in points on the 2x laptop");
        let (x, y) = r.position;
        assert!(x >= 0 && x + 1600 <= 3024, "{x}");
        assert!(y >= 74 && y + 1200 <= 1964, "{y}: below the menu bar, wholly on it");
        // With no monitor recorded, the nearest by its frame: below the laptop, onto it.
        let r = restore(&Saved::frame((100, 5000), (500.0, 400.0)), &[l]);
        assert_eq!((r.found, r.position), (Found::Nearest, (100, 1964 - 800)));
        // Left of a lone monitor at a negative origin.
        let r = restore(&Saved::frame((100, 60), (500.0, 400.0)), &[monitor_at(-3840, 0)]);
        assert_eq!(r.position, (-750, 60), "flush with its right edge: 500 pt at 1.5x is 750 px");
    }

    #[test]
    fn a_monitor_whose_scale_changed_keeps_the_window_size_in_points() {
        let m = monitor_at(3024, 0);
        let s = saved_on(&m, (3024 + 300, 150), (800.0, 600.0), State::Normal);
        let rescaled = Monitor { scale: 1.0, ..m };
        let r = restore(&s, &[laptop(), rescaled]);
        assert_eq!(r.found, Found::Same);
        assert_eq!((r.size, r.scale), ((800.0, 600.0), 1.0));
        assert_eq!(r.position, (3024 + 200, 100), "its offset in points, at the new scale");
        // A window larger than the work area at the new scale shrinks to fit it.
        let big = saved_on(&m, (3024, 0), (2400.0, 1300.0), State::Normal);
        let r = restore(&big, &[Monitor { scale: 2.0, ..m }]);
        assert_eq!(r.size, (1920.0, 1044.0));
        assert_eq!(r.position, (3024, 0));
    }

    #[test]
    fn the_work_area_leaves_out_a_taskbar_on_any_edge() {
        let bounds = Rect::new(0, 0, 1920, 1080);
        for (work, edge) in [
            (Rect::new(0, 48, 1920, 1032), "top"),
            (Rect::new(0, 0, 1920, 1032), "bottom"),
            (Rect::new(62, 0, 1858, 1080), "left"),
            (Rect::new(0, 0, 1858, 1080), "right"),
        ] {
            let m = Monitor { bounds, work, scale: 1.0, primary: true };
            // At the top-left corner, under a top or left taskbar's edge.
            let r = restore(&saved_on(&m, (0, 0), (800.0, 600.0), State::Normal), &[m]);
            assert!(work.contains((i64::from(r.position.0) + 40, i64::from(r.position.1) + 5)), "{edge}: {r:?}");
            // A window as large as the monitor: no larger than the work area, inside it.
            let r = restore(&saved_on(&m, (0, 0), (1920.0, 1080.0), State::Normal), &[m]);
            assert_eq!((r.position, r.size), ((work.x, work.y), (work.width as f32, work.height as f32)), "{edge}");
        }
        // A window left hanging past the bottom edge with its title bar in reach stays put.
        let m = Monitor { bounds, work: Rect::new(0, 0, 1920, 1032), scale: 1.0, primary: true };
        assert_eq!(restore(&saved_on(&m, (100, 600), (800.0, 600.0), State::Normal), &[m]).position, (100, 600));
    }

    /// Frames saved before #2025 reopen where #288 put them: their title bar on any monitor's
    /// bounds keeps them, though a Dock or another monitor's work area would not.
    #[test]
    fn old_frames_keep_the_old_title_bar_rule() {
        // A left Dock, a window at its edge: kept under the Dock, as before.
        let m = Monitor { bounds: Rect::new(0, 0, 1920, 1080), work: Rect::new(80, 25, 1840, 1055), scale: 1.0, primary: true };
        let r = restore(&Saved::frame((0, 30), (800.0, 600.0)), &[m]);
        assert_eq!((r.position, r.size), ((0, 30), (800.0, 600.0)));
        // Its title bar on display A, most of it on display B: kept, not moved onto B's work area.
        let a = Monitor { bounds: Rect::new(0, 0, 1920, 1080), work: Rect::new(0, 25, 1920, 1055), scale: 1.0, primary: true };
        let b = Monitor { bounds: Rect::new(1920, 0, 1920, 1080), work: Rect::new(1920, 25, 1920, 1055), scale: 1.0, primary: false };
        let r = restore(&Saved::frame((1800, 5), (1000.0, 600.0)), &[a, b]);
        assert_eq!((r.position, r.found), ((1800, 5), Found::Overlap));
        assert_eq!(r.scale, 1.0);
        // A frame with its monitor recorded follows the new rule: moved out from under the Dock.
        let r = restore(&saved_on(&m, (0, 30), (800.0, 600.0), State::Normal), &[m]);
        assert_eq!(r.position, (80, 30));
    }

    /// A frame with no scale straddling a 1x and a 2x monitor is measured at one scale, so the
    /// monitor holding most of it wins, not the denser one.
    #[test]
    fn an_old_frame_across_two_scales_picks_the_monitor_holding_most_of_it() {
        let one = Monitor { bounds: Rect::new(0, 0, 1920, 1080), work: Rect::new(0, 0, 1920, 1080), scale: 1.0, primary: true };
        let two = Monitor { bounds: Rect::new(1920, 0, 3024, 1964), work: Rect::new(1920, 0, 3024, 1964), scale: 2.0, primary: false };
        // 600 pt wide from x 1500: 420 px on the 1x monitor, 180 on the 2x (per-monitor scales
        // would count 780 px there).
        let r = restore(&Saved::frame((1500, 100), (600.0, 400.0)), &[one, two]);
        assert_eq!((r.found, r.scale), (Found::Overlap, 1.0));
    }

    #[test]
    fn maximized_and_snapped_windows_restore_as_such() {
        let (l, m) = (laptop(), monitor_at(3024, 0));
        let s = saved_on(&m, (3324, 200), (800.0, 600.0), State::Maximized);
        let r = restore(&s, &[l, m]);
        assert_eq!((r.state, r.position, r.found), (State::Maximized, (3324, 200), Found::Same), "maximized there");
        // Its monitor gone: maximized on the laptop, its restored frame there.
        let r = restore(&s, &[l]);
        assert_eq!(r.state, State::Maximized);
        assert!(r.position.0 >= 0 && r.position.0 < 3024);
        // Snapped to the monitor's right half: the laptop's right half when it's gone.
        let zone = Zone { x: 0.5, y: 0.0, width: 0.5, height: 1.0 };
        let s = saved_on(&m, (3024 + 1920, 0), (1280.0, 1392.0), State::Snapped { zone });
        let r = restore(&s, &[l, m]);
        assert_eq!((r.position, r.size), ((3024 + 1920, 0), (1280.0, 1392.0)));
        let r = restore(&s, &[l]);
        assert_eq!(r.state, State::Snapped { zone });
        assert_eq!((r.position, r.size), ((1512, 74), (756.0, 945.0)), "the laptop's work area's right half");
    }

    #[test]
    fn snapped_zones_are_halves_quarters_and_columns() {
        let work = Rect::new(0, 0, 2560, 1392);
        let zone = |x, y, width, height| Some(Zone { x, y, width, height });
        assert_eq!(snap_zone(Rect::new(0, 0, 1280, 1392), work), zone(0.0, 0.0, 0.5, 1.0), "left half");
        assert_eq!(snap_zone(Rect::new(1287, -7, 1280, 1399), work), zone(0.5, 0.0, 0.5, 1.0), "right half, invisible borders");
        assert_eq!(snap_zone(Rect::new(1280, 696, 1280, 696), work), zone(0.5, 0.5, 0.5, 0.5), "bottom-right quarter");
        let third = 1.0 / 3.0;
        assert_eq!(snap_zone(Rect::new(853, 0, 853, 1392), work), zone(third, 0.0, third, 1.0), "the middle column");
        assert_eq!(snap_zone(Rect::new(0, 0, 1707, 1392), work), zone(0.0, 0.0, 2.0 * third, 1.0), "two thirds");
        assert_eq!(snap_zone(Rect::new(0, 0, 2560, 1392), work), zone(0.0, 0.0, 1.0, 1.0), "the whole work area");
        // Not snapped: floating, a quarter's size off its corner, a half's width short of full height.
        assert_eq!(snap_zone(Rect::new(300, 200, 1280, 900), work), None);
        assert_eq!(snap_zone(Rect::new(640, 348, 1280, 696), work), None);
        assert_eq!(snap_zone(Rect::new(0, 0, 1280, 1000), work), None);
        assert_eq!(snap_zone(Rect::new(0, 0, 10, 10), Rect::new(0, 0, 0, 0)), None);
    }

    #[test]
    fn capture_saves_the_frame_a_window_returns_to() {
        let l = laptop();
        let base = Observed {
            position: (200, 300),
            content: Rect::new(200, 300, 1600, 1200),
            scale: 2.0,
            monitor: Some(l.bounds),
            work: Some(l.work),
            ..Observed::default()
        };
        let s = capture(&base, true).expect("a frame");
        assert_eq!((s.position, s.size, s.scale, s.state), ((200, 300), (800.0, 600.0), Some(2.0), State::Normal));
        assert_eq!(s.monitor, Some(l.bounds));
        // Maximized: the frame it restores to.
        let max = Observed { maximized: true, restore: Some(Rect::new(10, 100, 1000, 800)), ..base };
        let s = capture(&max, true).expect("maximized");
        assert_eq!((s.position, s.size, s.state), ((10, 100), (500.0, 400.0), State::Maximized));
        // Snapped to the left half of the work area.
        let half = Observed { position: (0, 74), content: Rect::new(0, 74, 1512, 1890), ..base };
        assert_eq!(capture(&half, true).expect("snapped").state, State::Snapped { zone: Zone { x: 0.0, y: 0.0, width: 0.5, height: 1.0 } });
        // Where nothing holds a window in a zone (macOS), the same frame is saved plain.
        assert_eq!(capture(&half, false).expect("plain").state, State::Normal);
        // Minimized with a frame to return to keeps it; full screen and a broken scale save nothing.
        let min = Observed { minimized: true, restore: Some(Rect::new(10, 100, 1000, 800)), ..base };
        assert_eq!(capture(&min, true).map(|s| s.position), Some((10, 100)));
        assert_eq!(capture(&Observed { minimized: true, ..base }, true), None);
        assert_eq!(capture(&Observed { full_screen: true, ..base }, true), None);
        assert_eq!(capture(&Observed { scale: 0.0, ..base }, true), None);
    }

    #[test]
    fn maximized_full_screen_and_snapped_windows_are_held_where_they_are() {
        let l = laptop();
        let base = Observed {
            position: (200, 300),
            content: Rect::new(200, 300, 1600, 1200),
            scale: 2.0,
            monitor: Some(l.bounds),
            work: Some(l.work),
            ..Observed::default()
        };
        assert!(!held(&base, true), "a floating window");
        assert!(held(&Observed { maximized: true, ..base }, false));
        assert!(held(&Observed { full_screen: true, ..base }, false));
        // Snapped to the work area's left half: held where Snap is, not elsewhere.
        let half = Observed { position: (0, 74), content: Rect::new(0, 74, 1512, 1890), ..base };
        assert!(held(&half, true));
        assert!(!held(&half, false));
        // No work area known: nothing to be snapped to.
        assert!(!held(&Observed { work: None, ..half }, true));
        // Vertically maximized: the work area's full height at a width no zone has.
        let tall = Observed { position: (500, 74), content: Rect::new(500, 74, 900, 1890), ..base };
        assert_eq!(snap_zone(tall.content, l.work), None, "no zone to restore it to");
        assert!(held(&tall, true));
        assert!(!held(&tall, false));
        assert!(!held(&Observed { content: Rect::new(500, 200, 900, 1700), ..tall }, true), "short of the work area's top");
    }

    #[test]
    fn a_window_opened_by_a_drop_is_whole_inside_the_work_area() {
        // A 1.5x monitor, its taskbar along the bottom (2088 px of 2160 usable), right of the laptop.
        let (l, m) = (laptop(), monitor_at(3024, 0));
        // In the middle of the monitor: its title bar under the pointer (80, 10 points in).
        assert_eq!(open_at((5000, 1000), (500.0, 400.0), &[l, m]), (5000 - 120, 1000 - 15));
        // On the taskbar at the bottom-right corner: above the taskbar, left of the edge.
        assert_eq!(open_at((3024 + 3830, 2150), (500.0, 400.0), &[l, m]), (3024 + 3840 - 750, 2088 - 600));
        // Under the laptop's menu bar at its top-left: below it.
        assert_eq!(open_at((5, 5), (500.0, 400.0), &[l, m]), (0, 74));
        // Off every monitor (a drop past the right edge): onto the nearest, whole.
        assert_eq!(open_at((9000, 500), (500.0, 400.0), &[l, m]), (3024 + 3840 - 750, 500 - 15));
        // Larger than the work area: its top-left corner in it.
        assert_eq!(open_at((5000, 1000), (4000.0, 3000.0), &[l, m]), (3024, 0));
        // No monitors (headless): the title bar under the pointer at 2x.
        assert_eq!(open_at((1000, 500), (500.0, 400.0), &[]), (840, 480));
    }

    #[test]
    fn no_monitors_reopens_where_it_was() {
        let r = restore(&Saved::frame((-800, 60), (500.0, f32::NAN)), &[]);
        assert_eq!((r.position, r.size, r.found), ((-800, 60), (500.0, 1.0), Found::Unchecked));
    }

    #[test]
    fn saved_places_round_trip_and_old_ones_read() {
        let s = Saved {
            position: (1, 2),
            size: (3.0, 4.0),
            scale: Some(1.5),
            monitor: Some(Rect::new(0, 0, 10, 10)),
            state: State::Snapped { zone: Zone { x: 0.0, y: 0.0, width: 0.5, height: 1.0 } },
        };
        let json = serde_json::to_string(&s).expect("json");
        assert_eq!(serde_json::from_str::<Saved>(&json).expect("back"), s);
        let old: Saved = serde_json::from_str(r#"{"position":[1,2],"size":[3.0,4.0]}"#).expect("old");
        assert_eq!(old, Saved::frame((1, 2), (3.0, 4.0)));
    }
}
