//! Perceptual screenshot diff (#2586, docs/research/differential-testing.md "The diff engines").
//!
//! A pixelmatch-style test per pixel (YIQ distance, with anti-aliased pixels set aside), the
//! differing pixels grouped into connected regions, an SSIM score per region that tells rendering
//! noise (font hinting, GPU rounding) from content, masks (system windows, masked nodes, rectangles)
//! that blank pixels before the test, and each region named by the deepest observe node that
//! contains it. Pure logic over [`Frame`]; it needs no device. Both frames must have the same size:
//! cells of different density are scaled to a common size by the caller.

use serde::{Deserialize, Serialize};

use sim_a11y::Bounds;
use sim_a11y::wire::{Node, ObserveFrame};
use sim_core::frame::Frame;

use super::delta_e;
use super::tree::{NodeRef, ident, node_ref};

/// pixelmatch's default: the share of the maximum YIQ distance a pixel may differ by.
pub const DEFAULT_THRESHOLD: f64 = 0.1;
/// Differing pixels this close (in pixels, per axis) belong to one region.
pub const DEFAULT_GAP: u32 = 4;
/// A region whose lowest per-channel (Y, I, Q) mean SSIM is below this is content; at or above it,
/// and with a mean shift under [`NOISE_SHIFT`], rendering noise.
pub const DEFAULT_CONTENT_SSIM: f64 = 0.95;
/// The most a region's box may shift on average, in YIQ units (0-255 like a color channel), and
/// still be noise: GPU rounding is a level or two. SSIM alone forgives a flat tint, which this does not.
pub const NOISE_SHIFT: f64 = 6.0;
/// One just-noticeable color difference in CIEDE2000 units: the default per-pixel threshold of
/// [`Metric::DeltaE`].
pub const DEFAULT_DELTA_E: f64 = 2.3;
/// A region whose differing pixels average this many times the per-pixel [`Options::delta_e`] is
/// content under [`Metric::DeltaE`]: a clearly different color, which the YIQ shift can miss. Under
/// two of them, a region near black is noise in every metric.
const DELTA_E_CONTENT_FACTOR: f64 = 2.0;
/// CIELAB lightness (0 black, 100 white) up to which a pixel is "near black" for the
/// just-noticeable cutoff, which forgives a region under two just-noticeable steps (4.6): about
/// sRGB gray 28. CIEDE2000's lightness weight is smallest there, so two steps are a few levels.
const BLACK_L: f64 = 10.0;
/// The lightness up to which a pixel is "dark" for the narrower cutoff of a dark-mode surface
/// above black, which forgives a region under one just-noticeable step (2.3): about sRGB gray 44.
///
/// Calibrated on synthetic dark-mode frames (no device). The iOS surface #1C1C1E is L* 10.3, just
/// over [`BLACK_L`], and a faint tint on it scored as content. But a cutoff of two steps up to
/// L* 18 swallows real steps of Android's dark surfaces: a card from #121212 to #1E1E1E (ΔE 3.6)
/// or #141218 to #211F26 (ΔE 4.1) is a change. So the wider tier stays at black, where the base's
/// two steps are a few levels, and surfaces above it forgive one step. Measured (ΔE):
/// - #1C1C1E lifted by 4 levels, #202022: 1.3 (L* 12.3), noise. The most one step allows is +7,
///   L* 14.0 (2.2); 18 is that rounded up, and takes in M3's #2B2930 (L* 17.1).
/// - Content, all over one step: #121212 to #1E1E1E 3.6, to #222222 4.8; #141218 to #1D1B20 2.7,
///   to #211F26 4.1; #1D1B20 to #2B2930 4.6; #1C1C1E to the elevated card #2C2C2E 5.0, to #3A3A3C
///   9.5; #8E8E93 text on #1C1C1E 40, white text 85 (L* 59 and 100, far over 18).
/// - Steps under one JND on a dark surface stay noise: #1E1E1E to #222222 (1.3), #1D1B20 to
///   #211F26 (1.8). That is the trade: a card whose elevation overlay is under one step on its
///   surface is not reported.
/// - The cutoff stays under the deep blue and cyan steps this exists to keep: #000099 to #330099
///   (ΔE 3.2) ends at L* 20.1, and #00FFFF to #77FFFF (ΔE 4.0) at L* 91.
const DARK_L: f64 = 18.0;
/// The largest `gap` honored: the grouping scan costs about `gap`² per differing pixel.
pub const MAX_GAP: u32 = 32;
/// Pixels around a region's box that its SSIM is computed over, for context.
const SSIM_PAD: u32 = 4;
const SSIM_WINDOW: u32 = 8;
/// The largest YIQ distance (black against white).
const MAX_DELTA: f64 = 35215.0;

/// How a pixel counts as different, and how a region is told from noise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    /// The YIQ distance against [`Options::threshold`]; a region is content by SSIM or mean shift,
    /// unless it is near black on both sides and its mean CIEDE2000 difference is under two
    /// just-noticeable steps.
    #[default]
    Pixel,
    /// The same pixels, but a region is content by SSIM alone: a flat tint is not structure. The
    /// near-black cutoff of [`Metric::Pixel`] applies too.
    Ssim,
    /// The CIEDE2000 difference against [`Options::delta_e`], which weighs hue and chroma as an eye
    /// does: a hue change at the same brightness is caught. A region is also content when its mean
    /// difference is over two steps, whatever its structure or YIQ shift; near black, under two
    /// steps is noise.
    DeltaE,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub metric: Metric,
    /// The CIEDE2000 difference a pixel may have and still match, for [`Metric::DeltaE`]. Every metric
    /// also takes two of them as the most a near-black region may differ by and be noise.
    pub delta_e: f64,
    /// 0 (any difference counts) to 1 (nothing does).
    pub threshold: f64,
    /// Count anti-aliased pixels as differences too.
    pub include_aa: bool,
    pub gap: u32,
    pub content_ssim: f64,
    /// Rectangles blanked in both frames before the test.
    pub masks: Vec<Bounds>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            metric: Metric::Pixel,
            delta_e: DEFAULT_DELTA_E,
            threshold: DEFAULT_THRESHOLD,
            include_aa: false,
            gap: DEFAULT_GAP,
            content_ssim: DEFAULT_CONTENT_SSIM,
            masks: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// Structurally the same (SSIM at or above the threshold): font hinting, GPU rounding.
    Noise,
    /// Structurally different: a moved button, a missing row, other text.
    Content,
}

/// A group of nearby differing pixels.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Differing pixels inside the box.
    pub pixels: u32,
    /// Lowest mean SSIM of the box (with a little context) over the Y, I and Q planes, 1 for
    /// identical. Chroma counts: a red button turned green at the same brightness is content.
    pub ssim: f64,
    /// Mean absolute difference of the box over the worst of Y, I and Q (0-255 units).
    pub shift: f64,
    pub class: Class,
    /// The deepest node containing the box, once [`name_regions`] ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PixelDiff {
    pub width: u32,
    pub height: u32,
    /// Pixels compared (not masked).
    pub compared: u64,
    /// Pixels over the threshold, anti-aliased ones aside.
    pub differing: u64,
    /// Pixels over the threshold that anti-aliasing explains.
    pub antialiased: u64,
    pub regions: Vec<Region>,
}

impl PixelDiff {
    /// Regions that are content, not noise.
    pub fn content(&self) -> impl Iterator<Item = &Region> {
        self.regions.iter().filter(|r| r.class == Class::Content)
    }

    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    /// The mismatch score: the share of compared pixels that differ, 0 (the same) to 1 (every
    /// one), anti-aliased and masked pixels left out. 0 when nothing was compared.
    pub fn mismatch(&self) -> f64 {
        if self.compared == 0 { 0.0 } else { self.differing as f64 / self.compared as f64 }
    }

    /// The similarity score: 1 for images that match, down to 0 when every compared pixel differs
    /// (`1 - mismatch`).
    pub fn score(&self) -> f64 {
        1.0 - self.mismatch()
    }
}

/// Compares two same-size frames.
pub fn diff(a: &Frame, b: &Frame, opts: &Options) -> Result<PixelDiff, String> {
    check(a)?;
    check(b)?;
    if (a.width, a.height) != (b.width, b.height) {
        return Err(format!("frames differ in size: {}x{} against {}x{}", a.width, a.height, b.width, b.height));
    }
    let (w, h) = (a.width as usize, a.height as usize);
    let masked = mask_grid(w, h, &opts.masks);
    let gap = opts.gap.min(MAX_GAP) as usize;
    // Counted here, not pixel by pixel below, where most rows are never looked at.
    let compared = (w * h - masked.iter().filter(|m| **m).count()) as u64;
    let max_delta = MAX_DELTA * opts.threshold * opts.threshold;

    // A zeroed buffer costs only the pages it is written on, so this one is cheap when little
    // changed.
    let mut hit = vec![false; w * h];
    let mut hit_rows = Vec::new();
    let (mut differing, mut antialiased) = (0u64, 0u64);
    for y in 0..h {
        // Two screens mostly hold the same rows, and comparing a row's bytes is far cheaper than a
        // look at each pixel.
        let row = y * w * 4..(y + 1) * w * 4;
        if a.rgba[row.clone()] == b.rgba[row] {
            continue;
        }
        let before = differing;
        for x in 0..w {
            let i = y * w + x;
            if masked[i] {
                continue;
            }
            if pixel(&a.rgba, i) == pixel(&b.rgba, i) {
                continue;
            }
            let over = if opts.metric == Metric::DeltaE {
                delta_e::between(blended(&a.rgba, i), blended(&b.rgba, i)) > opts.delta_e
            } else {
                delta(&a.rgba, &b.rgba, i, i, false).abs() > max_delta
            };
            if !over {
                continue;
            }
            if !opts.include_aa && (is_antialiased(&a.rgba, &b.rgba, x, y, w, h) || is_antialiased(&b.rgba, &a.rgba, x, y, w, h)) {
                antialiased += 1;
                continue;
            }
            differing += 1;
            hit[i] = true;
        }
        if differing > before {
            hit_rows.push(y);
        }
    }

    let regions = group(&hit, &hit_rows, w, gap)
        .into_iter()
        .map(|g| {
            let (ssim, shift) = region_score(&a.rgba, &b.rgba, &masked, w, h, &g);
            let limit = opts.delta_e * DELTA_E_CONTENT_FACTOR;
            let structural = ssim < opts.content_ssim || (opts.metric != Metric::Ssim && shift > NOISE_SHIFT);
            // The mean CIEDE2000 difference of the region's pixels weighs a color change as an eye
            // does. Under `DeltaE` a region over two just-noticeable steps is content. Where every
            // pixel on both sides is near black, a region under that is noise whatever its structure:
            // a faint tint on black has little contrast in YIQ units, and its edge would score as
            // structure. On a dark surface above black the cutoff is one step, and brighter it is not applied:
            // a small step can be a real change.
            let (mean_de, lightest) = if structural || opts.metric == Metric::DeltaE {
                mean_delta_e(&a.rgba, &b.rgba, &hit, w, &g, opts.metric == Metric::DeltaE)
            } else {
                (0.0, f64::INFINITY)
            };
            let over = opts.metric == Metric::DeltaE && mean_de > limit;
            // Two steps where every pixel is near black, one where it is a dark surface.
            let forgiven = if lightest <= BLACK_L {
                limit
            } else if lightest <= DARK_L {
                opts.delta_e
            } else {
                -1.0
            };
            let content = (structural || over) && mean_de > forgiven;
            let class = if content { Class::Content } else { Class::Noise };
            Region {
                x: g.x0 as u32,
                y: g.y0 as u32,
                width: (g.x1 - g.x0 + 1) as u32,
                height: (g.y1 - g.y0 + 1) as u32,
                pixels: g.pixels,
                shift,
                ssim,
                class,
                node: None,
            }
        })
        .collect();
    Ok(PixelDiff { width: a.width, height: a.height, compared, differing, antialiased, regions })
}

/// A color whose weighted sRGB channel mean (Rec. 709 weights) is over this is not near black. The
/// sRGB curve is convex, so a color's linear luminance is at least that of its channel mean's gray,
/// and gray 46 is L* 19.6, over [`DARK_L`]: no near-black pixel is over it, and the test costs
/// three multiplies where CIELAB costs three `powf` and a `cbrt`.
const NOT_DARK_LUMA: f64 = 46.0;

fn far_from_black(c: [f64; 3]) -> bool {
    c[0] * 0.2127 + c[1] * 0.7152 + c[2] * 0.0722 > NOT_DARK_LUMA
}

/// The mean CIEDE2000 difference of the group's hit pixels, and the greatest CIELAB lightness over
/// both sides of them (infinite when it is known to be over [`DARK_L`]). Without `need_mean`, only
/// the second is wanted, so the scan stops at the first pixel far from black, with no color math.
fn mean_delta_e(a: &[u8], b: &[u8], hit: &[bool], w: usize, g: &Group, need_mean: bool) -> (f64, f64) {
    let mut sum = 0.0;
    let mut lightest = 0.0_f64;
    for y in g.y0..=g.y1 {
        for x in g.x0..=g.x1 {
            let i = y * w + x;
            if hit[i] {
                let (pa, pb) = (blended(a, i), blended(b, i));
                if !need_mean && (far_from_black(pa) || far_from_black(pb)) {
                    return (0.0, f64::INFINITY);
                }
                let (p, q) = (delta_e::lab(pa), delta_e::lab(pb));
                lightest = lightest.max(p.l).max(q.l);
                sum += delta_e::ciede2000(p, q);
            }
        }
    }
    (sum / f64::from(g.pixels.max(1)), lightest)
}

fn check(f: &Frame) -> Result<(), String> {
    if u64::from(f.width) * u64::from(f.height) > u64::from(u32::MAX) {
        return Err(format!("a {}x{} frame is too large to compare", f.width, f.height));
    }
    let want = (f.width as usize).checked_mul(f.height as usize).and_then(|n| n.checked_mul(4));
    if want != Some(f.rgba.len()) {
        return Err(format!("a {}x{} frame holds {} bytes, not {:?}", f.width, f.height, f.rgba.len(), want));
    }
    Ok(())
}

fn mask_grid(w: usize, h: usize, masks: &[Bounds]) -> Vec<bool> {
    let mut grid = vec![false; w * h];
    for m in masks {
        let x0 = m.x.max(0) as i64;
        let y0 = m.y.max(0) as i64;
        let x1 = (i64::from(m.x) + i64::from(m.width)).clamp(0, w as i64);
        let y1 = (i64::from(m.y) + i64::from(m.height)).clamp(0, h as i64);
        for y in y0..y1 {
            grid[y as usize * w + x0 as usize..y as usize * w + x1.max(x0) as usize].fill(true);
        }
    }
    grid
}

fn pixel(buf: &[u8], i: usize) -> [u8; 4] {
    [buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2], buf[i * 4 + 3]]
}

/// The color blended onto white by its alpha, as floats.
fn blended(buf: &[u8], i: usize) -> [f64; 3] {
    let p = pixel(buf, i);
    let a = f64::from(p[3]) / 255.0;
    [0, 1, 2].map(|c| 255.0 + (f64::from(p[c]) - 255.0) * a)
}

fn yiq(c: [f64; 3]) -> (f64, f64, f64) {
    let [r, g, b] = c;
    (r * 0.299 + g * 0.587 + b * 0.114, r * 0.59597799 - g * 0.27417610 - b * 0.32180189, r * 0.21147017 - g * 0.52261711 + b * 0.31114694)
}

/// The YIQ distance between pixel `i` of `a` and pixel `j` of `b`, signed by brightness (positive
/// when `b` is brighter). With `y_only` it is the brightness difference alone.
fn delta(a: &[u8], b: &[u8], i: usize, j: usize, y_only: bool) -> f64 {
    let (y1, i1, q1) = yiq(blended(a, i));
    let (y2, i2, q2) = yiq(blended(b, j));
    let y = y1 - y2;
    if y_only {
        return y;
    }
    let (di, dq) = (i1 - i2, q1 - q2);
    let d = 0.5053 * y * y + 0.299 * di * di + 0.1957 * dq * dq;
    if y1 > y2 { -d } else { d }
}

/// Whether the pixel at (x, y) of `a` looks like anti-aliasing: it sits between a darker and a
/// lighter neighbor, and one of those has several identical neighbors in both images (an edge,
/// not noise). After pixelmatch (Mapbox, ISC), itself after Vysniauskas 2009.
fn is_antialiased(a: &[u8], b: &[u8], x: usize, y: usize, w: usize, h: usize) -> bool {
    let (x0, y0) = (x.saturating_sub(1), y.saturating_sub(1));
    let (x2, y2) = ((x + 1).min(w - 1), (y + 1).min(h - 1));
    let mut zeroes = usize::from(x == x0 || x == x2 || y == y0 || y == y2);
    let (mut min, mut max) = (0.0f64, 0.0f64);
    let (mut min_at, mut max_at) = ((0, 0), (0, 0));
    let center = y * w + x;
    for ny in y0..=y2 {
        for nx in x0..=x2 {
            if (nx, ny) == (x, y) {
                continue;
            }
            let d = delta(a, a, center, ny * w + nx, true);
            if d == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false;
                }
            } else if d < min {
                min = d;
                min_at = (nx, ny);
            } else if d > max {
                max = d;
                max_at = (nx, ny);
            }
        }
    }
    if min == 0.0 || max == 0.0 {
        return false;
    }
    let many = |p: (usize, usize)| has_many_siblings(a, p.0, p.1, w, h) && has_many_siblings(b, p.0, p.1, w, h);
    many(min_at) || many(max_at)
}

fn has_many_siblings(buf: &[u8], x: usize, y: usize, w: usize, h: usize) -> bool {
    let (x0, y0) = (x.saturating_sub(1), y.saturating_sub(1));
    let (x2, y2) = ((x + 1).min(w - 1), (y + 1).min(h - 1));
    let mut zeroes = usize::from(x == x0 || x == x2 || y == y0 || y == y2);
    let here = pixel(buf, y * w + x);
    for ny in y0..=y2 {
        for nx in x0..=x2 {
            if (nx, ny) != (x, y) && pixel(buf, ny * w + nx) == here {
                zeroes += 1;
            }
            if zeroes > 2 {
                return true;
            }
        }
    }
    false
}

struct Group {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    pixels: u32,
}

/// Hit pixels of one row, each within the gap of the next: `x0` and `x1` are the first and last.
struct Run {
    y: usize,
    x0: usize,
    x1: usize,
    pixels: u32,
}

/// The first run of run `i`'s group, as far as the runs joined so far say.
fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Connected groups of hit pixels, joined when within `gap` pixels on both axes, in reading order
/// of their first pixel. `rows` are the rows with a hit pixel, in order.
///
/// Runs are joined, not pixels: a changed screen has hundreds of thousands of those, and each has
/// a whole window of neighbors.
fn group(hit: &[bool], rows: &[usize], w: usize, gap: usize) -> Vec<Group> {
    let mut runs: Vec<Run> = Vec::new();
    for &y in rows {
        let first = runs.len();
        for (x, _) in hit[y * w..(y + 1) * w].iter().enumerate().filter(|(_, hit)| **hit) {
            match runs[first..].last_mut() {
                Some(run) if x - run.x1 <= gap => {
                    run.x1 = x;
                    run.pixels += 1;
                }
                _ => runs.push(Run { y, x0: x, x1: x, pixels: 1 }),
            }
        }
    }
    let mut parent: Vec<usize> = (0..runs.len()).collect();
    // Each row's runs against those of each row above within the gap, both from left to right.
    let by_row: Vec<std::ops::Range<usize>> = runs
        .chunk_by(|a, b| a.y == b.y)
        .scan(0, |at, row| {
            *at += row.len();
            Some(*at - row.len()..*at)
        })
        .collect();
    for (k, row) in by_row.iter().enumerate() {
        for above in by_row[..k].iter().rev().take_while(|above| runs[row.start].y - runs[above.start].y <= gap) {
            let (mut i, mut j) = (row.start, above.start);
            while i < row.end && j < above.end {
                let (a, b) = (&runs[i], &runs[j]);
                // No pixel of a run is further than the gap from the next, so two runs have pixels
                // within the gap exactly when their spans are.
                if a.x0 <= b.x1 + gap && b.x0 <= a.x1 + gap {
                    let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                    parent[a.max(b)] = a.min(b);
                }
                if a.x1 < b.x1 { i += 1 } else { j += 1 }
            }
        }
    }
    // A group's root is its first run, so the groups come out in the order of those.
    let mut out: Vec<Group> = Vec::new();
    let mut slot = vec![0; runs.len()];
    for (i, run) in runs.iter().enumerate() {
        let root = find(&mut parent, i);
        if root == i {
            slot[i] = out.len();
            out.push(Group { x0: run.x0, y0: run.y, x1: run.x1, y1: run.y, pixels: 0 });
        }
        let g = &mut out[slot[root]];
        g.x0 = g.x0.min(run.x0);
        g.x1 = g.x1.max(run.x1);
        g.y1 = g.y1.max(run.y);
        g.pixels += run.pixels;
    }
    out
}

/// SSIM's constants assume a positive channel far from 0: its luminance term is
/// `2*ma*mb + C1` over `ma^2 + mb^2 + C1`, which swings from 1 to under 0.5 when one mean is 0 and
/// the other 3. Chroma (I, Q) is centered on 0, and Y is 0 on black (dark mode's surface), so a
/// tiny tint on either would score as structure. I spans about +-152 and Q about +-133, so an
/// offset of 255 keeps every plane value well clear of 0 (saturated cyans, whose I is near -152,
/// included) and the constants keep their scale. The offset hides only a flat change of a few
/// levels, which SSIM should forgive: a bigger one is caught by [`NOISE_SHIFT`] and the contrast
/// and structure terms (text on black) don't depend on it. A shift is unaffected.
const PLANE_OFFSET: f64 = 255.0;

/// The Y, I and Q planes, each offset by [`PLANE_OFFSET`], of the box, row-major with the box's width. Only the
/// box and its context are held (`f32`, a region at a time), not the whole frame. A masked pixel
/// takes `a`'s value on both sides, so it adds no difference.
fn box_planes(rgba: &[u8], other: &[u8], masked: &[bool], w: usize, bx: &Rect) -> [Vec<f32>; 3] {
    let n = (bx.x1 - bx.x0 + 1) * (bx.y1 - bx.y0 + 1);
    let mut out = [Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n)];
    for y in bx.y0..=bx.y1 {
        for x in bx.x0..=bx.x1 {
            let i = y * w + x;
            let src = if masked[i] { other } else { rgba };
            let (py, pi, pq) = yiq(blended(src, i));
            out[0].push((py + PLANE_OFFSET) as f32);
            out[1].push((pi + PLANE_OFFSET) as f32);
            out[2].push((pq + PLANE_OFFSET) as f32);
        }
    }
    out
}

struct Rect {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

/// The lowest per-plane mean SSIM and the largest per-plane mean absolute difference over the
/// region's box plus context.
fn region_score(a: &[u8], b: &[u8], masked: &[bool], w: usize, h: usize, g: &Group) -> (f64, f64) {
    let pad = SSIM_PAD as usize;
    let bx = Rect { x0: g.x0.saturating_sub(pad), y0: g.y0.saturating_sub(pad), x1: (g.x1 + pad).min(w - 1), y1: (g.y1 + pad).min(h - 1) };
    let (pa, pb) = (box_planes(a, a, masked, w, &bx), box_planes(b, a, masked, w, &bx));
    let (rw, rh) = (bx.x1 - bx.x0 + 1, bx.y1 - bx.y0 + 1);
    let (mut ssim, mut shift) = (1.0f64, 0.0f64);
    for c in 0..3 {
        let (s, d) = plane_score(&pa[c], &pb[c], rw, rh);
        ssim = ssim.min(s);
        shift = shift.max(d);
    }
    (ssim, shift)
}

/// Mean SSIM (Wang et al., 2004) over 8x8 windows of the region's box plus a little context.
fn plane_score(a: &[f32], b: &[f32], rw: usize, rh: usize) -> (f64, f64) {
    let mut abs = 0.0;
    for (p, q) in a.iter().zip(b) {
        abs += f64::from(p - q).abs();
    }
    let shift = abs / (rw * rh) as f64;
    let win = (SSIM_WINDOW as usize).min(rw).min(rh);
    let step = (win / 2).max(1);
    let (c1, c2) = ((0.01f64 * 255.0).powi(2), (0.03f64 * 255.0).powi(2));
    let (mut sum, mut n) = (0.0, 0u32);
    let mut wy = 0;
    loop {
        let mut wx = 0;
        loop {
            let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0.0, 0.0, 0.0, 0.0, 0.0);
            for yy in 0..win {
                for xx in 0..win {
                    let i = (wy + yy) * rw + wx + xx;
                    let (p, q) = (f64::from(a[i]), f64::from(b[i]));
                    sa += p;
                    sb += q;
                    saa += p * p;
                    sbb += q * q;
                    sab += p * q;
                }
            }
            let cnt = (win * win) as f64;
            let (ma, mb) = (sa / cnt, sb / cnt);
            let (va, vb, cov) = (saa / cnt - ma * ma, sbb / cnt - mb * mb, sab / cnt - ma * mb);
            sum += ((2.0 * ma * mb + c1) * (2.0 * cov + c2)) / ((ma * ma + mb * mb + c1) * (va + vb + c2));
            n += 1;
            if wx + win >= rw {
                break;
            }
            wx = (wx + step).min(rw - win);
        }
        if wy + win >= rh {
            break;
        }
        wy = (wy + step).min(rh - win);
    }
    ((sum / f64::from(n)).clamp(-1.0, 1.0), shift)
}

/// The rectangles a frame's pixels should be blanked in: its `system` and `status_bar` windows
/// (clocks, battery, the navigation bar) and the boxes of nodes whose identifier is in
/// `masked_nodes` (the node masks of the spec).
pub fn masks_from_frame(frame: &ObserveFrame, masked_nodes: &[String]) -> Vec<Bounds> {
    let mut out = Vec::new();
    for w in &frame.windows {
        if matches!(w.kind.as_str(), "system" | "status_bar") {
            out.push(w.bounds);
        }
        if let Some(root) = &w.root {
            for n in root.walk() {
                if let (Some(b), Some(id)) = (n.bounds, ident(n))
                    && masked_nodes.iter().any(|m| m == id)
                {
                    out.push(b);
                }
            }
        }
    }
    out
}

/// Names each region by the deepest node of the topmost window that contains the region's box
/// (or, when none does, its center). Regions inside no node stay unnamed.
pub fn name_regions(diff: &mut PixelDiff, frame: &ObserveFrame) {
    for r in &mut diff.regions {
        let boxed = Bounds { x: r.x as i32, y: r.y as i32, width: r.width as i32, height: r.height as i32 };
        let center = (r.x as i32 + r.width as i32 / 2, r.y as i32 + r.height as i32 / 2);
        let covers = |b: &Bounds| {
            b.x <= boxed.x && b.y <= boxed.y && b.x + b.width >= boxed.x + boxed.width && b.y + b.height >= boxed.y + boxed.height
        };
        let found = frame.windows.iter().filter_map(|w| w.root.as_ref()).find_map(|root| deepest(root, &covers)).or_else(|| {
            frame
                .windows
                .iter()
                .filter_map(|w| w.root.as_ref())
                .find_map(|root| deepest(root, &|b: &Bounds| b.contains(center.0, center.1)))
        });
        r.node = found.map(node_ref);
    }
}

fn deepest<'a>(node: &'a Node, hits: &dyn Fn(&Bounds) -> bool) -> Option<&'a Node> {
    let own = node.bounds.as_ref().is_some_and(hits);
    let below = node.children.iter().filter_map(|c| deepest(c, hits)).next();
    below.or(if own { Some(node) } else { None })
}

#[cfg(test)]
mod tests;
