//! Highlights (#2525): shapes drawn over a device's frames on the host, on both platforms. The
//! device's windows and observe tree never change: the desktop, screenshots (opt-in), recordings
//! and streams composite these over the frames they already read (docs/automobile-observe.md).
//!
//! - **Model** ([`Shape`]): a rectangle, an ellipse, a hand-drawn circle or a label, each in a
//!   [`Bounds`] box. A box may be given in another image's pixels (`source_width` and
//!   `source_height`, as AutoMobile's `HighlightBounds` does); it is scaled to the frame drawn on.
//!   [`check`] says what is wrong with a request, naming the shape by its index.
//! - **Rasterizer** ([`draw`]): anti-aliased strokes as round-capped capsules, each shape's
//!   coverage kept as a maximum (no darker seams where segments overlap) and blended once, into
//!   RGBA or BGRA pixels ([`Order`]). Labels use the 8x8 bitmap font at a whole scale.
//!
//! The hand-drawn circle follows AutoMobile's `HighlightGeometry.kt`: 64 arcs, each on an oval
//! jittered by 3.5% at its own angle, starting near the top, the stroke from 0.75x to 2x its
//! width (thick at the top and bottom, thin at the sides). Its randomness comes from `seed`, so a
//! highlight draws the same on every frame and in every front end.

use serde::{Deserialize, Serialize};

/// The most shapes one request may hold.
pub const MAX_SHAPES: usize = 32;
/// The most characters a label may hold.
pub const MAX_LABEL_CHARS: usize = 200;
/// The stroke width when a shape gives none, in frame pixels (AutoMobile's `DEFAULT_STROKE_WIDTH`).
pub const DEFAULT_STROKE: f32 = 8.0;
/// The widest stroke a shape may ask for, in frame pixels.
pub const MAX_STROKE: f32 = 64.0;
/// The largest side or offset a box may have, in pixels: far beyond any screen, small enough
/// that scaling never overflows.
pub const MAX_COORD: u32 = 1 << 16;
/// A glyph's width and height in font pixels.
const GLYPH: u32 = 8;

/// AutoMobile's hand-drawn circle: arcs, jitter and stroke variation (`HighlightGeometry.kt`).
const ELLIPSE_SEGMENTS: usize = 64;
const JITTER_RATIO: f32 = 0.035;
const JITTER_FREQ_X: f32 = 2.3;
const JITTER_FREQ_Y: f32 = 3.7;
const START_ANGLE: f32 = -90.0;
const START_ANGLE_JITTER: f32 = 8.0;
const MIN_WIDTH_FACTOR: f32 = 0.75;
const MAX_WIDTH_FACTOR: f32 = 2.0;
/// Straight pieces each hand-drawn arc is drawn as.
const ARC_PIECES: usize = 3;

/// An sRGB color with straight (not premultiplied) alpha, written `#rrggbb` or `#rrggbbaa`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Color(pub [u8; 4]);

impl Color {
    /// AutoMobile's highlight color, `Color.RED`.
    pub const RED: Color = Color([255, 0, 0, 255]);

    /// Parses `#rrggbb` or `#rrggbbaa` (the `#` optional, either case).
    pub fn parse(s: &str) -> Result<Color, String> {
        let hex = s.strip_prefix('#').unwrap_or(s);
        let bad = || format!("color {s:?} is not #rrggbb or #rrggbbaa");
        if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| bad());
        let a = if hex.len() == 8 { byte(6)? } else { 255 };
        Ok(Color([byte(0)?, byte(2)?, byte(4)?, a]))
    }
}

impl TryFrom<String> for Color {
    type Error = String;
    fn try_from(s: String) -> Result<Color, String> {
        Color::parse(&s)
    }
}

impl From<Color> for String {
    fn from(Color([r, g, b, a]): Color) -> String {
        if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
    }
}

/// A shape's box: left, top, width and height in frame pixels, or in the pixels of a
/// `source_width` x `source_height` image (a screenshot taken at another size) when both are given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "sourceWidth")]
    pub source_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "sourceHeight")]
    pub source_height: Option<u32>,
}

impl Bounds {
    /// A box in frame pixels.
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Bounds {
        Bounds { x, y, width, height, source_width: None, source_height: None }
    }

    /// What is wrong with this box, if anything.
    pub fn check(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 {
            return Err(format!("bounds must have a positive width and height, not {}x{}", self.width, self.height));
        }
        let far = |v: i64| v.unsigned_abs() > u64::from(MAX_COORD);
        if far(self.x.into()) || far(self.y.into()) || self.width > MAX_COORD || self.height > MAX_COORD {
            return Err(format!("bounds must lie within {MAX_COORD} pixels of the origin"));
        }
        match (self.source_width, self.source_height) {
            (None, None) => Ok(()),
            (Some(w), Some(h)) if w > 0 && h > 0 && w <= MAX_COORD && h <= MAX_COORD => Ok(()),
            (Some(_), Some(_)) => Err(format!("source_width and source_height must be from 1 to {MAX_COORD}")),
            _ => Err("source_width and source_height go together: give both or neither".into()),
        }
    }

    /// The box in the pixels of a `width` x `height` frame: left, top, width, height.
    pub fn on_frame(&self, width: u32, height: u32) -> [f32; 4] {
        let (sx, sy) = match (self.source_width, self.source_height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => (width as f32 / w as f32, height as f32 / h as f32),
            _ => (1.0, 1.0),
        };
        [self.x as f32 * sx, self.y as f32 * sy, self.width as f32 * sx, self.height as f32 * sy]
    }
}

/// One highlight shape. Strokes are centered on the box's outline, as Android's paint draws them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Shape {
    /// A rectangle's outline with round joins.
    Rect {
        bounds: Bounds,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<Color>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    /// The outline of the ellipse inscribed in the box.
    Circle {
        bounds: Bounds,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<Color>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
    },
    /// AutoMobile's hand-drawn circle around the box; `seed` picks its wobble.
    HandDrawnCircle {
        bounds: Bounds,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<Color>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stroke_width: Option<f32>,
        #[serde(default)]
        seed: u64,
    },
    /// Text on a filled box of `color`, in white or black (whichever reads better on it).
    Label {
        bounds: Bounds,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<Color>,
    },
}

impl Shape {
    /// The shape's box.
    pub fn bounds(&self) -> &Bounds {
        match self {
            Shape::Rect { bounds, .. }
            | Shape::Circle { bounds, .. }
            | Shape::HandDrawnCircle { bounds, .. }
            | Shape::Label { bounds, .. } => bounds,
        }
    }

    /// The color it draws in: its own, else [`Color::RED`].
    pub fn color(&self) -> Color {
        match self {
            Shape::Rect { color, .. } | Shape::Circle { color, .. } | Shape::HandDrawnCircle { color, .. } | Shape::Label { color, .. } => {
                color.unwrap_or(Color::RED)
            }
        }
    }

    /// The stroke width, for the shapes that have one.
    pub fn stroke_width(&self) -> Option<f32> {
        match self {
            Shape::Rect { stroke_width, .. } | Shape::Circle { stroke_width, .. } | Shape::HandDrawnCircle { stroke_width, .. } => {
                Some(stroke_width.unwrap_or(DEFAULT_STROKE))
            }
            Shape::Label { .. } => None,
        }
    }

    /// What is wrong with this shape, if anything.
    pub fn check(&self) -> Result<(), String> {
        self.bounds().check()?;
        if let Some(w) = self.stroke_width()
            && !(w.is_finite() && w > 0.0 && w <= MAX_STROKE)
        {
            return Err(format!("stroke_width must be above 0 and at most {MAX_STROKE}, not {w}"));
        }
        if let Shape::Label { text, .. } = self {
            if text.trim().is_empty() {
                return Err("a label needs text".into());
            }
            if text.chars().count() > MAX_LABEL_CHARS {
                return Err(format!("a label holds at most {MAX_LABEL_CHARS} characters"));
            }
            if text.chars().any(char::is_control) {
                return Err("a label's text is one line with no control characters".into());
            }
        }
        Ok(())
    }
}

/// What is wrong with a request's shapes, naming the first bad one as `shapes[i]`.
pub fn check(shapes: &[Shape]) -> Result<(), String> {
    if shapes.len() > MAX_SHAPES {
        return Err(format!("at most {MAX_SHAPES} shapes, not {}", shapes.len()));
    }
    shapes.iter().enumerate().try_for_each(|(i, s)| s.check().map_err(|e| format!("shapes[{i}]: {e}")))
}

/// The byte order of a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Rgba,
    Bgra,
}

/// Pixels to draw on: row-major and unpadded, four bytes each.
#[derive(Debug)]
pub struct Canvas<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a mut [u8],
    pub order: Order,
}

impl Canvas<'_> {
    /// Blends `color` at `coverage` (0 to 1) over the pixel at `(x, y)`, which must be inside.
    fn blend(&mut self, x: u32, y: u32, color: Color, coverage: f32) {
        let a = color.0[3] as f32 / 255.0 * coverage.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        // `draw` checked that width x height x 4 fits; checked anyway, so no caller can overflow it.
        let Some(i) = (y as usize).checked_mul(self.width as usize).and_then(|r| r.checked_add(x as usize)).and_then(|p| p.checked_mul(4))
        else {
            return;
        };
        let Some(px) = i.checked_add(4).and_then(|end| self.pixels.get_mut(i..end)) else { return };
        let [r, g, b, _] = color.0;
        let src = match self.order {
            Order::Rgba => [r, g, b],
            Order::Bgra => [b, g, r],
        };
        for (d, s) in px.iter_mut().zip(src) {
            *d = (*d as f32 + (s as f32 - *d as f32) * a).round() as u8;
        }
        px[3] = (px[3] as f32 + (255.0 - px[3] as f32) * a).round() as u8;
    }
}

/// The bytes a `width` x `height` canvas holds, or an error when that overflows `usize` (a 32-bit
/// host, wasm32 among them, asked for a huge canvas).
pub fn canvas_len(width: u32, height: u32) -> Result<usize, String> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("a {width}x{height} canvas is too large to address on this host"))
}

/// Draws `shapes` in order over the canvas, each at `opacity` (0 to 1) times its own alpha (a
/// front end's fade). An error, with nothing drawn, when the canvas's size overflows
/// ([`canvas_len`]) or its buffer is smaller than that size; an empty canvas draws nothing.
pub fn draw(canvas: &mut Canvas, shapes: &[Shape], opacity: f32) -> Result<(), String> {
    let need = canvas_len(canvas.width, canvas.height)?;
    if canvas.pixels.len() < need {
        return Err(format!("a {}x{} canvas needs {need} bytes, not {}", canvas.width, canvas.height, canvas.pixels.len()));
    }
    if need == 0 {
        return Ok(());
    }
    let opacity = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 0.0 };
    for shape in shapes {
        if shape.check().is_err() {
            continue;
        }
        let [x, y, w, h] = shape.bounds().on_frame(canvas.width, canvas.height);
        let mut color = shape.color();
        color.0[3] = (color.0[3] as f32 * opacity).round() as u8;
        let stroke = shape.stroke_width().unwrap_or(DEFAULT_STROKE);
        match shape {
            Shape::Rect { .. } => {
                let corners = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
                let segs: Vec<Capsule> = (0..4).map(|i| Capsule { a: corners[i], b: corners[(i + 1) % 4], r: stroke / 2.0 }).collect();
                stroke_capsules(canvas, &segs, color);
            }
            Shape::Circle { .. } => stroke_capsules(canvas, &ellipse(x, y, w, h, stroke), color),
            Shape::HandDrawnCircle { seed, .. } => stroke_capsules(canvas, &hand_drawn(x, y, w, h, stroke, *seed), color),
            Shape::Label { text, .. } => label(canvas, [x, y, w, h], text, color),
        }
    }
    Ok(())
}

/// Draws `shapes` over a canvas that shows a device whose screen is `device` pixels, at a smaller
/// (or any) size: a shape without a `source_width` and `source_height` is in device pixels, so its
/// box and its stroke are scaled by the canvas's width and height over the device's. At the
/// device's own size it is [`draw`].
pub fn draw_on_device(canvas: &mut Canvas, shapes: &[Shape], opacity: f32, device: (u32, u32)) -> Result<(), String> {
    if device.0 == 0 || device.1 == 0 || (canvas.width, canvas.height) == device {
        return draw(canvas, shapes, opacity);
    }
    let (sx, sy) = (canvas.width as f32 / device.0 as f32, canvas.height as f32 / device.1 as f32);
    let scaled: Vec<Shape> = shapes
        .iter()
        .map(|shape| {
            let mut shape = shape.clone();
            let (bounds, stroke) = match &mut shape {
                Shape::Rect { bounds, stroke_width, .. }
                | Shape::Circle { bounds, stroke_width, .. }
                | Shape::HandDrawnCircle { bounds, stroke_width, .. } => (bounds, Some(stroke_width)),
                Shape::Label { bounds, .. } => (bounds, None),
            };
            if bounds.source_width.is_none() {
                bounds.source_width = Some(device.0);
                bounds.source_height = Some(device.1);
                if let Some(stroke) = stroke {
                    *stroke = Some((stroke.unwrap_or(DEFAULT_STROKE) * sx.min(sy)).max(1.0));
                }
            }
            shape
        })
        .collect();
    draw(canvas, &scaled, opacity)
}

/// Strokes the line through `points`, `width` pixels wide with round caps and joins, blended once. An
/// error, with nothing drawn, when the canvas's buffer doesn't hold its size ([`draw`]'s rule).
pub fn stroke_line(canvas: &mut Canvas, points: &[[f32; 2]], width: f32, color: Color) -> Result<(), String> {
    let need = canvas_len(canvas.width, canvas.height)?;
    if canvas.pixels.len() < need {
        return Err(format!("a {}x{} canvas needs {need} bytes, not {}", canvas.width, canvas.height, canvas.pixels.len()));
    }
    if points.iter().flatten().any(|v| !v.is_finite()) || !width.is_finite() {
        return Ok(());
    }
    let segs: Vec<Capsule> =
        points.windows(2).map(|w| Capsule { a: (w[0][0], w[0][1]), b: (w[1][0], w[1][1]), r: width.max(0.0) / 2.0 }).collect();
    stroke_capsules(canvas, &segs, color);
    Ok(())
}

/// A line segment from `a` to `b` with round caps of radius `r`.
#[derive(Clone, Copy, Debug)]
struct Capsule {
    a: (f32, f32),
    b: (f32, f32),
    r: f32,
}

impl Capsule {
    /// How much of the pixel centered at `p` the capsule covers: 1 inside, 0 outside, a one
    /// pixel ramp across its edge.
    fn coverage(&self, p: (f32, f32)) -> f32 {
        let (dx, dy) = (self.b.0 - self.a.0, self.b.1 - self.a.1);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 0.0 { (((p.0 - self.a.0) * dx + (p.1 - self.a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
        let (qx, qy) = (self.a.0 + t * dx - p.0, self.a.1 + t * dy - p.1);
        (self.r + 0.5 - (qx * qx + qy * qy).sqrt()).clamp(0.0, 1.0)
    }
}

/// Draws the union of `segs` in one color: each pixel takes the most any capsule covers it, then
/// blends once, so joints are no darker than the stroke.
fn stroke_capsules(canvas: &mut Canvas, segs: &[Capsule], color: Color) {
    if segs.is_empty() || color.0[3] == 0 {
        return;
    }
    let (cw, ch) = (canvas.width as f32, canvas.height as f32);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for s in segs {
        let m = s.r + 1.0;
        x0 = x0.min(s.a.0.min(s.b.0) - m);
        y0 = y0.min(s.a.1.min(s.b.1) - m);
        x1 = x1.max(s.a.0.max(s.b.0) + m);
        y1 = y1.max(s.a.1.max(s.b.1) + m);
    }
    let (x0, y0) = (x0.floor().clamp(0.0, cw) as u32, y0.floor().clamp(0.0, ch) as u32);
    let (x1, y1) = (x1.ceil().clamp(0.0, cw) as u32, y1.ceil().clamp(0.0, ch) as u32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let bw = (x1 - x0) as usize;
    let mut cover = vec![0f32; bw * (y1 - y0) as usize];
    for s in segs {
        let m = s.r + 1.0;
        let sx0 = ((s.a.0.min(s.b.0) - m).floor().max(x0 as f32) as u32).min(x1);
        let sy0 = ((s.a.1.min(s.b.1) - m).floor().max(y0 as f32) as u32).min(y1);
        let sx1 = ((s.a.0.max(s.b.0) + m).ceil().max(0.0) as u32).min(x1);
        let sy1 = ((s.a.1.max(s.b.1) + m).ceil().max(0.0) as u32).min(y1);
        for py in sy0..sy1 {
            let row = (py - y0) as usize * bw;
            for px in sx0..sx1 {
                let c = s.coverage((px as f32 + 0.5, py as f32 + 0.5));
                let slot = &mut cover[row + (px - x0) as usize];
                *slot = slot.max(c);
            }
        }
    }
    for py in y0..y1 {
        let row = (py - y0) as usize * bw;
        for px in x0..x1 {
            let c = cover[row + (px - x0) as usize];
            if c > 0.0 {
                canvas.blend(px, py, color, c);
            }
        }
    }
}

/// The ellipse inscribed in a box as a closed run of capsules, finer for a longer outline.
fn ellipse(x: f32, y: f32, w: f32, h: f32, stroke: f32) -> Vec<Capsule> {
    let (rx, ry) = (w / 2.0, h / 2.0);
    let (cx, cy) = (x + rx, y + ry);
    // Ramanujan's perimeter, a piece every 3 pixels.
    let perimeter = std::f32::consts::PI * (3.0 * (rx + ry) - ((3.0 * rx + ry) * (rx + 3.0 * ry)).sqrt());
    let n = ((perimeter / 3.0).ceil() as usize).clamp(24, 1024);
    let at = |i: usize| {
        let t = i as f32 / n as f32 * std::f32::consts::TAU;
        (cx + rx * t.cos(), cy + ry * t.sin())
    };
    (0..n).map(|i| Capsule { a: at(i), b: at(i + 1), r: stroke / 2.0 }).collect()
}

/// AutoMobile's hand-drawn circle around a box (`HighlightGeometry.buildEllipseSegments`), with
/// its random phases and start drawn from `seed`.
fn hand_drawn(x: f32, y: f32, w: f32, h: f32, stroke: f32, seed: u64) -> Vec<Capsule> {
    let (rx, ry) = (w / 2.0, h / 2.0);
    let (cx, cy) = (x + rx, y + ry);
    let mut rng = SplitMix64(seed);
    let phase_x = rng.unit() * std::f32::consts::TAU;
    let phase_y = rng.unit() * std::f32::consts::TAU;
    let start_offset = START_ANGLE + (rng.unit() - 0.5) * START_ANGLE_JITTER;
    let sweep = 360.0 / ELLIPSE_SEGMENTS as f32;
    let mut out = Vec::with_capacity(ELLIPSE_SEGMENTS * ARC_PIECES);
    for i in 0..ELLIPSE_SEGMENTS {
        let start = start_offset + i as f32 * sweep;
        let mid = (start + sweep / 2.0).to_radians();
        let jx = 1.0 + JITTER_RATIO * (mid * JITTER_FREQ_X + phase_x).sin();
        let jy = 1.0 + JITTER_RATIO * (mid * JITTER_FREQ_Y + phase_y).sin();
        let width = stroke * (MIN_WIDTH_FACTOR + (MAX_WIDTH_FACTOR - MIN_WIDTH_FACTOR) * mid.sin().abs());
        let at = |deg: f32| {
            let t = deg.to_radians();
            (cx + rx * jx * t.cos(), cy + ry * jy * t.sin())
        };
        for k in 0..ARC_PIECES {
            let a = start + sweep * k as f32 / ARC_PIECES as f32;
            let b = start + sweep * (k + 1) as f32 / ARC_PIECES as f32;
            out.push(Capsule { a: at(a), b: at(b), r: width / 2.0 });
        }
    }
    out
}

/// A label: its box filled with `color`, the text centered in white or black at the largest whole
/// scale that fits (at least 1), clipped to the box.
fn label(canvas: &mut Canvas, [x, y, w, h]: [f32; 4], text: &str, color: Color) {
    let clip = |v: f32, max: u32| v.round().clamp(0.0, max as f32) as u32;
    let (x0, y0, x1, y1) = (clip(x, canvas.width), clip(y, canvas.height), clip(x + w, canvas.width), clip(y + h, canvas.height));
    for py in y0..y1 {
        for px in x0..x1 {
            canvas.blend(px, py, color, 1.0);
        }
    }
    let [r, g, b, a] = color.0;
    let luma = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
    let ink = Color(if luma > 150.0 { [0, 0, 0, a] } else { [255, 255, 255, a] });
    let chars: Vec<char> = text.chars().collect();
    let text_w = chars.len() as f32 * GLYPH as f32;
    let fit = ((w - 2.0) / text_w).min((h - 2.0) / GLYPH as f32).floor();
    let scale = if fit.is_finite() && fit >= 1.0 { fit as u32 } else { 1 };
    let left = (x + (w - text_w * scale as f32) / 2.0).round() as i64;
    let top = (y + (h - (GLYPH * scale) as f32) / 2.0).round() as i64;
    for (i, ch) in chars.iter().enumerate() {
        for (row, bits) in glyph(*ch).iter().enumerate() {
            for col in 0..GLYPH {
                if bits >> col & 1 == 0 {
                    continue;
                }
                let gx = left + (i as i64 * GLYPH as i64 + col as i64) * scale as i64;
                let gy = top + row as i64 * scale as i64;
                for py in gy.max(y0.into())..(gy + scale as i64).min(y1.into()) {
                    for px in gx.max(x0.into())..(gx + scale as i64).min(x1.into()) {
                        canvas.blend(px as u32, py as u32, ink, 1.0);
                    }
                }
            }
        }
    }
}

/// The 8 rows of a glyph, bit 0 leftmost; `?` for what the font lacks.
fn glyph(ch: char) -> [u8; 8] {
    let i = if ch.is_ascii() && !ch.is_ascii_control() { ch as usize } else { '?' as usize };
    font8x8::legacy::BASIC_LEGACY[i]
}

/// SplitMix64: the same numbers from a seed on every host.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    /// A number in `[0, 1)`.
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
}

#[cfg(test)]
mod tests;
