//! The desktop's dev overlays (#190), as geometry and color: what the grid, the keep-out
//! (cutout and corners), the ruler and the magnifier draw and read, in the screen's pixels as it
//! shows (upright). Nothing here draws; the window lays these out over the device's frame.
//!
//! - **Grid** ([`grid_step_px`], [`grid_lines`]): a line every `step` points or pixels. A step
//!   too fine for the screen is doubled until at most [`MAX_LINES`] lines run each way, so the
//!   grid never costs more than a fixed number of elements.
//! - **Keep-out** ([`Keepout::of`]): the cutout (notch, Dynamic Island, punch hole) and the
//!   rounded corners of simee's screen model ([`crate::body::Screen`]), scaled to the frame and
//!   turned as the screen shows. That is the shape's own keep-out; for an Apple device type iOS
//!   has reported ([`crate::ios_display`]), [`Keepout::with_display`] swaps in the system's
//!   cutout and a full-screen app's safe-area insets (status bar and home indicator included).
//! - **Ruler** ([`measure`], [`snap`]): the distance between two points in pixels and points,
//!   and its angle; an end snaps to the strongest edge of high-contrast content near it.
//! - **Color** ([`pixel`], [`hsl`], [`contrast_label`]): a pixel's color as hex, RGB and HSL,
//!   and the WCAG contrast of two picked colors ([`crate::contrast::contrast_ratio`]).

use crate::body::{CutoutKind, MM_PER_INCH, Screen};
use crate::contrast::{self, Rgb};
use crate::form_factor::{Density, Shape};
use crate::frame::Frame;
use crate::ios_display::IosDisplay;
use crate::rotation::{Rotation, rotate_rgba_into};
use crate::safe_area::SafeArea;

/// The most grid lines drawn each way.
pub const MAX_LINES: usize = 128;
/// How far, in screen pixels, a ruler end looks for an edge to snap to.
pub const SNAP_RADIUS: u32 = 6;
/// The least WCAG contrast between two neighboring pixels that makes an edge a ruler snaps to.
pub const SNAP_CONTRAST: f64 = 1.6;

/// A rectangle in screen pixels: left, top, width, height.
pub type Rect = [f32; 4];

/// RGBA pixels, row-major and unpadded, borrowed: a [`Frame`]'s, or an image the caller holds
/// elsewhere (the desktop keeps its snapshot as Rune pixels), read without copying.
#[derive(Clone, Copy, Debug)]
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

impl<'a> From<&'a Frame> for Image<'a> {
    fn from(f: &'a Frame) -> Image<'a> {
        Image { width: f.width, height: f.height, rgba: &f.rgba }
    }
}

/// What a grid step counts in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    /// Points: iOS's points, Android's dp.
    #[default]
    Pt,
    Px,
}

impl Unit {
    pub fn label(self) -> &'static str {
        match self {
            Unit::Pt => "pt",
            Unit::Px => "px",
        }
    }

    pub fn other(self) -> Unit {
        match self {
            Unit::Pt => Unit::Px,
            Unit::Px => Unit::Pt,
        }
    }
}

/// Device pixels per point: iOS's scale, Android's density over 160 (pixels per dp).
pub fn px_per_pt(density: Density) -> f32 {
    match density {
        Density::Scale(s) => s.max(1) as f32,
        Density::Dpi(dpi) => dpi.max(1) as f32 / 160.0,
    }
}

/// The grid's step in screen pixels: `step` in `unit`, doubled until no more than [`MAX_LINES`]
/// lines run either way across a `w` x `h` screen.
pub fn grid_step_px(step: f32, unit: Unit, px_per_pt: f32, (w, h): (u32, u32)) -> f32 {
    let mut px = match unit {
        Unit::Pt => step * px_per_pt.max(f32::EPSILON),
        Unit::Px => step,
    }
    .max(1.0);
    let longest = w.max(h) as f32;
    while longest / px > MAX_LINES as f32 {
        px *= 2.0;
    }
    px
}

/// Where the grid's lines fall across `len` pixels: every `step_px`, the edges left out.
pub fn grid_lines(step_px: f32, len: u32) -> Vec<f32> {
    if step_px < 1.0 || !step_px.is_finite() {
        return Vec::new();
    }
    (1..).map(|i| i as f32 * step_px).take_while(|&p| p < len as f32).take(MAX_LINES).collect()
}

/// How far each edge of the screen is kept out, in screen pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Insets {
    /// The same insets after the screen turns clockwise by `turn`: a quarter turn puts the top
    /// on the right.
    pub fn turned(self, turn: Rotation) -> Insets {
        let Insets { top, right, bottom, left } = self;
        match turn {
            Rotation::Deg0 => self,
            Rotation::Deg90 => Insets { top: left, right: top, bottom: right, left: bottom },
            Rotation::Deg180 => Insets { top: bottom, right: left, bottom: top, left: right },
            Rotation::Deg270 => Insets { top: right, right: bottom, bottom: left, left: top },
        }
    }
}

/// The screen model's keep-out on a frame, in the screen's pixels as it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Keepout {
    /// The screen as it shows: width, height.
    pub size: (f32, f32),
    pub cutout: Option<(CutoutKind, Rect)>,
    /// The corners' radius; a round screen's is half its width.
    pub corner_radius: f32,
    pub round: bool,
    /// Clear of the cutout and the corners: the cutout's lower edge, and how deep a corner's
    /// curve cuts in along its diagonal.
    pub insets: Insets,
}

impl Keepout {
    /// For `screen` shown as a `panel` (the frame's size, as the panel lies) turned clockwise by
    /// `turn`. The model is in millimeters on the body; it is scaled to the frame along each axis,
    /// so a frame drawn smaller than the panel (a headless scene) keeps its proportions.
    pub fn of(screen: &Screen, panel: (u32, u32), turn: Rotation) -> Keepout {
        let (pw, ph) = (panel.0.max(1) as f32, panel.1.max(1) as f32);
        let (sw, sh) = (screen.px.0.max(1) as f32, screen.px.1.max(1) as f32);
        // Millimeters to the frame's pixels.
        let per_mm = screen.ppi / MM_PER_INCH;
        let (kx, ky) = (per_mm * pw / sw, per_mm * ph / sh);
        let corner_radius = match screen.shape {
            Shape::Round => pw / 2.0,
            Shape::Rounded => screen.corner_radius * kx,
            Shape::Rectangle => 0.0,
        };
        let depth = corner_radius * (1.0 - std::f32::consts::FRAC_1_SQRT_2);
        // Body coordinates have y up; the frame's go down.
        let cutout = screen.cutout.map(|c| {
            let (w, h) = (c.size[0] * kx, c.size[1] * ky);
            let (cx, cy) = (pw / 2.0 + c.center[0] * kx, ph / 2.0 - c.center[1] * ky);
            (c.kind, [cx - w / 2.0, cy - h / 2.0, w, h])
        });
        let cut_bottom = cutout.map_or(0.0, |(_, r)| r[1] + r[3]);
        let insets = match screen.shape {
            Shape::Round => Insets { top: depth, right: depth, bottom: depth, left: depth },
            _ => Insets { top: cut_bottom.max(depth), right: 0.0, bottom: depth, left: 0.0 },
        };
        Keepout {
            size: if turn.is_sideways() { (ph, pw) } else { (pw, ph) },
            cutout: cutout.map(|(k, r)| (k, turn_rect(r, (pw, ph), turn))),
            corner_radius,
            round: screen.shape == Shape::Round,
            insets: insets.turned(turn),
        }
    }

    /// The keep-out as iOS reports it for the device type (`d`) instead of the model's: the
    /// system's cutout and a full-screen app's safe-area insets for the orientation shown, on a
    /// `panel` frame turned by `turn`. The corners stay the model's.
    pub fn with_display(mut self, d: &IosDisplay, panel: (u32, u32), turn: Rotation) -> Keepout {
        let (pw, ph) = (panel.0.max(1) as f32, panel.1.max(1) as f32);
        if let Some((kind, r)) = d.cutout_px(panel) {
            self.cutout = Some((kind, turn_rect(r, (pw, ph), turn)));
        }
        self.insets = d.safe_area_px(panel, turn);
        self
    }

    /// The keep-out as the running OS reported it ([`SafeArea`], the `safe_area` method's answer)
    /// instead of the model's: its insets and cutout scaled to this frame. The caller checks it is
    /// for the turn shown. The corners stay the model's.
    pub fn with_safe_area(mut self, a: &SafeArea) -> Keepout {
        let (kx, ky) = (self.size.0 / a.size.0.max(1) as f32, self.size.1 / a.size.1.max(1) as f32);
        let Insets { top, right, bottom, left } = a.insets;
        self.insets = Insets { top: top * ky, right: right * kx, bottom: bottom * ky, left: left * kx };
        let kind = self.cutout.map_or(CutoutKind::PunchHole, |(k, _)| k);
        self.cutout = a.cutout().map(|[x, y, w, h]| (kind, [x * kx, y * ky, w * kx, h * ky]));
        self
    }

    /// The area clear of the keep-out: left, top, width, height.
    pub fn safe(&self) -> Rect {
        let Insets { top, right, bottom, left } = self.insets;
        [left, top, (self.size.0 - left - right).max(0.0), (self.size.1 - top - bottom).max(0.0)]
    }
}

/// `r`, on a `w` x `h` panel, where it shows once the panel turns clockwise by `turn`.
pub fn turn_rect([x, y, rw, rh]: Rect, (w, h): (f32, f32), turn: Rotation) -> Rect {
    match turn {
        Rotation::Deg0 => [x, y, rw, rh],
        Rotation::Deg90 => [h - (y + rh), x, rh, rw],
        Rotation::Deg180 => [w - (x + rw), h - (y + rh), rw, rh],
        Rotation::Deg270 => [y, w - (x + rw), rh, rw],
    }
}

/// A frame as the panel lies, turned clockwise by `turn` so it shows upright.
pub fn upright(frame: Frame, turn: Rotation) -> Frame {
    if turn == Rotation::Deg0 {
        return frame;
    }
    let mut rgba = vec![0; frame.rgba.len()];
    let (width, height) = rotate_rgba_into(&frame.rgba, frame.width, frame.height, turn, &mut rgba);
    Frame { width, height, rgba }
}

// ----- the ruler --------------------------------------------------------------------------------

/// A ruler's reading between two points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measure {
    pub dx: f32,
    pub dy: f32,
    /// The distance in screen pixels, and in points.
    pub px: f32,
    pub pt: f32,
    /// Counter-clockwise from the right, -180 to 180 (the screen's y runs down).
    pub degrees: f32,
}

impl Measure {
    /// `120 px · 40 pt · 30°`; the run along each axis follows when it is a diagonal.
    pub fn label(&self) -> String {
        let main = format!("{} px · {} pt · {}°", fmt1(self.px), fmt1(self.pt), self.degrees.round() as i32);
        if self.dx.abs() >= 0.5 && self.dy.abs() >= 0.5 {
            format!("{main} (Δ{} × {})", fmt1(self.dx.abs()), fmt1(self.dy.abs()))
        } else {
            main
        }
    }
}

/// A number with at most one decimal, none when it is whole.
fn fmt1(v: f32) -> String {
    let r = (v * 10.0).round() / 10.0;
    if r.fract() == 0.0 { format!("{}", r as i64) } else { format!("{r:.1}") }
}

/// The ruler from `a` to `b` (screen pixels), on a screen of `px_per_pt`.
pub fn measure(a: (f32, f32), b: (f32, f32), px_per_pt: f32) -> Measure {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let px = dx.hypot(dy);
    let degrees = if px == 0.0 { 0.0 } else { (-dy).atan2(dx).to_degrees() };
    Measure { dx, dy, px, pt: px / px_per_pt.max(f32::EPSILON), degrees: if degrees == -180.0 { 180.0 } else { degrees } }
}

/// `p` moved, along each axis on its own, onto the strongest edge within [`SNAP_RADIUS`] whose
/// two sides differ by at least [`SNAP_CONTRAST`]; an axis with no such edge keeps its value. An
/// edge lies between two pixels, so a snapped coordinate is a whole number.
pub fn snap<'a>(frame: impl Into<Image<'a>>, (x, y): (f32, f32)) -> (f32, f32) {
    let frame = frame.into();
    let (w, h) = (frame.width, frame.height);
    if w < 2 || h < 2 || !x.is_finite() || !y.is_finite() {
        return (x, y);
    }
    let row = (y.floor().max(0.0) as u32).min(h - 1);
    let col = (x.floor().max(0.0) as u32).min(w - 1);
    let sx = edge_near(x, w, |b| (rgb_at(&frame, b - 1, row), rgb_at(&frame, b, row)));
    let sy = edge_near(y, h, |b| (rgb_at(&frame, col, b - 1), rgb_at(&frame, col, b)));
    (sx.unwrap_or(x), sy.unwrap_or(y))
}

/// The boundary (1..len) within reach of `at` whose two sides `pair` gives the most contrast,
/// the nearest on a tie; `None` when none reaches [`SNAP_CONTRAST`].
fn edge_near(at: f32, len: u32, pair: impl Fn(u32) -> (Rgb, Rgb)) -> Option<f32> {
    let center = at.round().clamp(1.0, (len - 1) as f32) as u32;
    let lo = center.saturating_sub(SNAP_RADIUS).max(1);
    let hi = (center + SNAP_RADIUS).min(len - 1);
    let mut best: Option<(f64, f32, u32)> = None;
    for b in lo..=hi {
        let (l, r) = pair(b);
        let ratio = contrast::contrast_ratio(l, r);
        if ratio < SNAP_CONTRAST {
            continue;
        }
        let dist = (b as f32 - at).abs();
        let better = match best {
            None => true,
            Some((br, bd, _)) => ratio > br + 1e-9 || ((ratio - br).abs() <= 1e-9 && dist < bd),
        };
        if better {
            best = Some((ratio, dist, b));
        }
    }
    best.map(|(_, _, b)| b as f32)
}

fn rgb_at(frame: &Image<'_>, x: u32, y: u32) -> Rgb {
    let i = (y as usize * frame.width as usize + x as usize) * 4;
    match frame.rgba.get(i..i + 3) {
        Some(&[r, g, b]) => [r, g, b],
        _ => [0, 0, 0],
    }
}

// ----- color -----------------------------------------------------------------------------------

/// The color of the pixel under `(x, y)` (screen pixels); `None` off the frame.
pub fn pixel<'a>(frame: impl Into<Image<'a>>, (x, y): (f32, f32)) -> Option<Rgb> {
    let frame = frame.into();
    if !(x >= 0.0 && y >= 0.0) {
        return None;
    }
    let (px, py) = (x.floor() as u32, y.floor() as u32);
    (px < frame.width && py < frame.height).then(|| rgb_at(&frame, px, py))
}

/// `#rrggbb`.
pub fn hex(c: Rgb) -> String {
    contrast::hex(c)
}

/// `rgb(51, 102, 204)`.
pub fn rgb_label([r, g, b]: Rgb) -> String {
    format!("rgb({r}, {g}, {b})")
}

/// Hue (degrees, 0 to 360), saturation and lightness (percent, 0 to 100).
pub fn hsl([r, g, b]: Rgb) -> (f32, f32, f32) {
    let [r, g, b] = [r, g, b].map(|c| f32::from(c) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0.0, 0.0, l * 100.0);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, s * 100.0, l * 100.0)
}

/// `hsl(220, 60%, 50%)`, each rounded.
pub fn hsl_label(c: Rgb) -> String {
    let (h, s, l) = hsl(c);
    format!("hsl({}, {}%, {}%)", h.round() as u32 % 360, s.round() as u32, l.round() as u32)
}

/// What WCAG 2.x makes of a contrast ratio: `AAA` (7:1), `AA` (4.5:1, normal text), `AA large`
/// (3:1, large text and graphics) or `fails`.
pub fn wcag(ratio: f64) -> &'static str {
    if ratio >= 7.0 {
        "AAA"
    } else if ratio >= contrast::NORMAL_TEXT {
        "AA"
    } else if ratio >= contrast::LARGE_TEXT {
        "AA large"
    } else {
        "fails"
    }
}

/// `4.52:1 · AA`: two colors' contrast, truncated to two decimals so a ratio just short of a
/// threshold never reads as meeting it.
pub fn contrast_label(a: Rgb, b: Rgb) -> String {
    let ratio = contrast::contrast_ratio(a, b);
    format!("{:.2}:1 · {}", (ratio * 100.0 + 1e-9).floor() / 100.0, wcag(ratio))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::Cutout;

    fn frame(w: u32, h: u32, f: impl Fn(u32, u32) -> Rgb) -> Frame {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = f(x, y);
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        Frame { width: w, height: h, rgba }
    }

    fn phone(shape: Shape, cutout: Option<Cutout>) -> Screen {
        // 100 ppi: 1 mm is 100 / 25.4 px.
        Screen {
            display: crate::body::Display::Main,
            face: crate::body::Face::Front,
            px: (400, 800),
            ppi: MM_PER_INCH * 10.0,
            center: [0.0, 0.0],
            shape,
            corner_radius: 4.0,
            cutout,
            published: None,
        }
    }

    #[test]
    fn points_follow_the_platforms_density() {
        assert_eq!(px_per_pt(Density::Scale(3)), 3.0);
        assert_eq!(px_per_pt(Density::Dpi(420)), 2.625);
        assert_eq!(px_per_pt(Density::Dpi(0)), 1.0 / 160.0, "a zero density can't divide by zero");
    }

    #[test]
    fn the_grid_steps_in_points_or_pixels_and_never_runs_past_its_cap() {
        assert_eq!(grid_step_px(8.0, Unit::Pt, 3.0, (1206, 2622)), 24.0);
        assert_eq!(grid_step_px(8.0, Unit::Px, 3.0, (400, 400)), 8.0);
        // 1 px on a 2622 px screen would be 2622 lines: doubled to 32 px (81 lines).
        let fine = grid_step_px(1.0, Unit::Px, 3.0, (1206, 2622));
        assert_eq!(fine, 32.0);
        assert!(grid_lines(fine, 2622).len() <= MAX_LINES);
        assert_eq!(grid_lines(100.0, 350), vec![100.0, 200.0, 300.0], "the edges aren't lines");
        assert_eq!(grid_lines(100.0, 300), vec![100.0, 200.0]);
        assert!(grid_lines(0.0, 300).is_empty() && grid_lines(f32::NAN, 300).is_empty());
    }

    #[test]
    fn an_island_keeps_the_top_out_below_it_and_the_corners_keep_their_depth() {
        let island = Cutout { kind: CutoutKind::Island, center: [0.0, 36.0], size: [12.0, 3.0] };
        let k = Keepout::of(&phone(Shape::Rounded, Some(island)), (400, 800), Rotation::Deg0);
        let (kind, r) = k.cutout.expect("the island");
        assert_eq!(kind, CutoutKind::Island);
        // 10 px per mm: centered, 36 mm above the middle (400 px), 120 x 30 px.
        assert!((r[0] - 140.0).abs() < 1e-3 && (r[1] - 25.0).abs() < 1e-3, "{r:?}");
        assert!((r[2] - 120.0).abs() < 1e-3 && (r[3] - 30.0).abs() < 1e-3, "{r:?}");
        assert!((k.corner_radius - 40.0).abs() < 1e-3);
        assert!((k.insets.top - 55.0).abs() < 1e-3, "below the island: {:?}", k.insets);
        let depth = 40.0 * (1.0 - std::f32::consts::FRAC_1_SQRT_2);
        assert!((k.insets.bottom - depth).abs() < 1e-3 && k.insets.left == 0.0 && k.insets.right == 0.0);
        let safe = k.safe();
        assert!((safe[1] - 55.0).abs() < 1e-3 && (safe[3] - (800.0 - 55.0 - depth)).abs() < 1e-3, "{safe:?}");
    }

    #[test]
    fn a_smaller_frame_scales_the_keepout_and_a_turn_moves_it_to_the_side() {
        let notch = Cutout { kind: CutoutKind::Notch, center: [0.0, 38.0], size: [16.0, 4.0] };
        let screen = phone(Shape::Rounded, Some(notch));
        let half = Keepout::of(&screen, (200, 400), Rotation::Deg0);
        let (_, r) = half.cutout.expect("the notch");
        assert!((r[0] - 60.0).abs() < 1e-3 && (r[1] - 0.0).abs() < 1e-3 && (r[2] - 80.0).abs() < 1e-3, "{r:?}");
        // A quarter turn clockwise: the panel's top shows on the right, the screen is 400 x 200.
        let turned = Keepout::of(&screen, (200, 400), Rotation::Deg90);
        assert_eq!(turned.size, (400.0, 200.0));
        let (_, t) = turned.cutout.expect("the notch");
        assert!((t[0] - 380.0).abs() < 1e-3 && (t[1] - 60.0).abs() < 1e-3 && (t[2] - 20.0).abs() < 1e-3 && (t[3] - 80.0).abs() < 1e-3);
        assert_eq!(turned.insets.right, half.insets.top);
        assert_eq!(turned.insets.top, 0.0);
        // Every turn keeps the cutout inside the screen and its area unchanged.
        for turn in [Rotation::Deg0, Rotation::Deg90, Rotation::Deg180, Rotation::Deg270] {
            let k = Keepout::of(&screen, (200, 400), turn);
            let (_, c) = k.cutout.expect("the notch");
            assert!(c[0] >= -1e-3 && c[1] >= -1e-3 && c[0] + c[2] <= k.size.0 + 1e-3 && c[1] + c[3] <= k.size.1 + 1e-3, "{turn:?} {c:?}");
            assert!((c[2] * c[3] - r[2] * r[3]).abs() < 1e-2);
        }
    }

    #[test]
    fn an_iphone_17_keeps_out_what_ios_reports_upright_and_turned() {
        // The table's iPhone 17 body and the iPhone 17's measured display, on its full frame.
        let body = crate::body::get("iPhone-17").expect("body");
        let d = crate::ios_display::get("iPhone-17").expect("measured");
        let panel = (1206, 2622);
        let k = Keepout::of(&body.screens[0], panel, Rotation::Deg0).with_display(d, panel, Rotation::Deg0);
        let (_, r) = k.cutout.expect("island");
        assert!(
            (r[0] - 415.0).abs() < 0.01 && (r[1] - 42.0).abs() < 0.01 && (r[2] - 375.0).abs() < 0.01 && (r[3] - 110.0).abs() < 0.01,
            "{r:?}"
        );
        // The outline starts where a full-screen app's content does: 62 pt down, 34 pt up.
        assert_eq!(k.safe(), [0.0, 186.0, 1206.0, 2622.0 - 186.0 - 102.0]);
        // The model alone already puts its island on the measured one (the body uses the table).
        let model = Keepout::of(&body.screens[0], panel, Rotation::Deg0).cutout.expect("island").1;
        assert!(model.iter().zip(r).all(|(a, b)| (a - b).abs() < 0.05), "{model:?} vs {r:?}");
        // Landscape, the top turned to the right: the island at the right edge, 62 pt each side.
        let turned = Keepout::of(&body.screens[0], panel, Rotation::Deg90).with_display(d, panel, Rotation::Deg90);
        let (_, t) = turned.cutout.expect("island");
        assert!((t[0] - (2622.0 - 152.0)).abs() < 0.01 && (t[1] - 415.0).abs() < 0.01 && (t[2] - 110.0).abs() < 0.01, "{t:?}");
        assert_eq!(turned.safe(), [186.0, 0.0, 2622.0 - 372.0, 1206.0 - 60.0]);
    }

    #[test]
    fn a_round_screen_keeps_out_its_inscribed_square() {
        let k = Keepout::of(&phone(Shape::Round, None), (400, 400), Rotation::Deg0);
        assert!(k.round && k.cutout.is_none());
        let side = k.safe()[2];
        assert!((side - 400.0 / std::f32::consts::SQRT_2).abs() < 0.5, "{side}");
        let flat = Keepout::of(&phone(Shape::Rectangle, None), (400, 800), Rotation::Deg0);
        assert_eq!(flat.safe(), [0.0, 0.0, 400.0, 800.0]);
    }

    #[test]
    fn the_ruler_reads_pixels_points_and_the_angle() {
        let m = measure((10.0, 10.0), (40.0, 50.0), 2.0);
        assert_eq!((m.px, m.pt), (50.0, 25.0));
        assert!((m.degrees - -53.13).abs() < 0.01, "y runs down, so down-right is negative: {}", m.degrees);
        assert_eq!(m.label(), "50 px · 25 pt · -53° (Δ30 × 40)");
        let level = measure((0.0, 5.0), (-7.5, 5.0), 3.0);
        assert_eq!(level.degrees, 180.0);
        assert_eq!(level.label(), "7.5 px · 2.5 pt · 180°");
        assert_eq!(measure((3.0, 3.0), (3.0, 3.0), 1.0).degrees, 0.0);
        assert_eq!(measure((0.0, 10.0), (0.0, 0.0), 1.0).degrees, 90.0, "straight up");
    }

    #[test]
    fn a_ruler_end_snaps_to_a_strong_edge_nearby_and_ignores_faint_ones() {
        // White left of x = 20, black from it; a faint step at y = 30.
        let f = frame(40, 40, |x, y| {
            if x >= 20 {
                [0, 0, 0]
            } else if y >= 30 {
                [240, 240, 240]
            } else {
                [255, 255, 255]
            }
        });
        assert_eq!(snap(&f, (17.4, 10.0)), (20.0, 10.0), "x onto the edge, y has none");
        assert_eq!(snap(&f, (25.6, 31.2)), (20.0, 31.2), "the faint step at y = 30 isn't high-contrast");
        assert_eq!(snap(&f, (5.0, 5.0)), (5.0, 5.0), "nothing within reach");
        // Two edges in reach: the stronger wins over the nearer.
        let g = frame(40, 4, |x, _| match x {
            0..=9 => [255, 255, 255],
            10..=13 => [128, 128, 128],
            _ => [0, 0, 0],
        });
        let (gx, _) = snap(&g, (10.0, 1.0));
        assert_eq!(gx, 14.0, "gray to black is 5.3:1, white to gray 3.9:1");
        assert_eq!(snap(&Frame { width: 1, height: 1, rgba: vec![0; 4] }, (0.5, 0.5)), (0.5, 0.5));
    }

    #[test]
    fn a_pixel_reads_as_hex_rgb_and_hsl() {
        let f = frame(4, 4, |x, y| [x as u8 * 60, y as u8 * 60, 204]);
        assert_eq!(pixel(&f, (1.9, 2.0)), Some([60, 120, 204]));
        assert_eq!(pixel(&f, (4.0, 0.0)), None);
        assert_eq!(pixel(&f, (-0.1, 0.0)), None);
        assert_eq!(pixel(&f, (f32::NAN, 0.0)), None);
        // A borrowed image reads the same as its frame.
        let view = Image { width: f.width, height: f.height, rgba: &f.rgba };
        assert_eq!(pixel(view, (1.9, 2.0)), Some([60, 120, 204]));
        let c = [51, 102, 204];
        assert_eq!((hex(c), rgb_label(c), hsl_label(c)), ("#3366cc".into(), "rgb(51, 102, 204)".into(), "hsl(220, 60%, 50%)".into()));
        assert_eq!(hsl_label([255, 0, 0]), "hsl(0, 100%, 50%)");
        assert_eq!(hsl_label([0, 255, 0]), "hsl(120, 100%, 50%)");
        assert_eq!(hsl_label([128, 128, 128]), "hsl(0, 0%, 50%)");
        assert_eq!(hsl_label([255, 0, 128]), "hsl(330, 100%, 50%)");
    }

    #[test]
    fn contrast_names_its_wcag_level_and_never_rounds_up_into_one() {
        assert_eq!(contrast_label([0, 0, 0], [255, 255, 255]), "21.00:1 · AAA");
        assert_eq!(contrast_label([255, 255, 255], [118, 118, 118]), "4.54:1 · AA");
        // #777 on white is 4.478:1: it fails AA, and reads 4.47 rather than 4.48 or 4.5.
        assert_eq!(contrast_label([0x77, 0x77, 0x77], [255, 255, 255]), "4.47:1 · AA large");
        assert_eq!(contrast_label([200, 200, 200], [255, 255, 255]), "1.67:1 · fails");
        assert_eq!(wcag(4.5), "AA");
        assert_eq!(wcag(3.0), "AA large");
    }

    #[test]
    fn upright_turns_a_panel_frame_as_the_screen_shows_it() {
        // A 2 x 1 panel, red then green: a quarter turn clockwise puts red on top.
        let f = frame(2, 1, |x, _| if x == 0 { [255, 0, 0] } else { [0, 255, 0] });
        let u = upright(f.clone(), Rotation::Deg90);
        assert_eq!((u.width, u.height), (1, 2));
        assert_eq!(pixel(&u, (0.0, 0.0)), Some([255, 0, 0]));
        assert_eq!(pixel(&u, (0.0, 1.0)), Some([0, 255, 0]));
        // The same pixel `screen_to_panel` names.
        assert_eq!(Rotation::Deg90.screen_to_panel((0.0, 1.0), (2, 1)), (1, 0));
        assert_eq!(upright(f.clone(), Rotation::Deg0), f);
    }
}
