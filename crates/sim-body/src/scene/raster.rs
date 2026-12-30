//! A software render of one device's scene (#156): the body the desktop's 3D view draws, under the
//! same camera and projection ([`super::frame::solve`]), in its finish, with the live screen's
//! picture on its screen face, as RGBA with no GPU and no window. What `scene_render` returns.
//!
//! It is a preview, not the desktop's compositor: one studio light set (a key from the viewer's
//! upper left, a fill from the right, the room's ambient), per-vertex shading over the body's own
//! mesh, a depth buffer and 2x2 supersampling, and none of the environment's glare, reflections or
//! weather (`crate::environment`). So every host draws it the same, up to the last bit of `sin` and
//! `powf`, which is what a reference image a test compares against needs.
//!
//! Triangles are filled by edge functions over their bounding box (Pineda, "A Parallel Algorithm
//! for Polygon Rasterization", 1988), back faces culled (the mesh is wound counter-clockwise from
//! outside), depth compared on 1/w (view depth, so a cutout 0.05 mm over its screen stays in
//! front), and the screen's UV interpolated perspective-correct (u/w, v/w and 1/w, then divided).
//!
//! An open lens (#2156) is drawn by aperture accumulation: [`render_through`] draws the scene once
//! from each point of the pupil the camera gives (`Camera::solve_lens`) and averages the draws,
//! premultiplied, so what lies off the focus plane spreads by its circle of confusion with no
//! blur pass and nothing bleeding across a depth edge.

use super::camera;
use super::frame::{Shot, frame_uv};
use crate::body::{Display, Finish, Mesh, Role, Surface};
use sim_core::frame::{Frame, Frame16};

/// The stage's color behind the body (sRGB): the desktop window's dark stage.
pub const STAGE: [u8; 3] = [0x1c, 0x1c, 0x1e];
/// The longest side a render may have, pixels.
pub const MAX_SIDE: u32 = 4096;
/// The shortest.
pub const MIN_SIDE: u32 = 16;
/// Samples per pixel along each axis when a render doesn't say (any size: a render is drawn in
/// bands of at most `BAND_SAMPLES` samples, so a 4K frame supersamples as a small one does).
pub const DEFAULT_SUPERSAMPLE: u32 = 2;
/// The most samples along each axis a render may take per pixel.
pub const MAX_SUPERSAMPLE: u32 = 4;
/// The most samples one band of a render holds at once (about 17 bytes each).
pub const BAND_SAMPLES: u64 = 4096 * 4096 / 4;
/// Bytes a sample holds while its band is drawn: depth, color and coverage in floats and the
/// triangle's coordinates, about 17.
const SAMPLE_BYTES: u64 = 17;

/// The bytes one draw of a `size` picture at `ss` samples a side holds at its peak: the float
/// accumulator (16 bytes a pixel, whatever the supersampling) and one band of samples (capped, so
/// supersampling past a 4 MP picture doesn't grow it). A render's frame comes on top.
pub fn working_bytes(size: (u32, u32), ss: Option<u32>) -> u64 {
    let (w, h) = clamp_size(size);
    let ss = u64::from(ss.unwrap_or(DEFAULT_SUPERSAMPLE).clamp(1, MAX_SUPERSAMPLE));
    let pixels = u64::from(w) * u64::from(h);
    pixels * 16 + SAMPLE_BYTES * (pixels * ss * ss).min(BAND_SAMPLES)
}

/// How the scene looks: what the body is made of, what its screen shows and what is behind it.
pub struct Look<'a> {
    pub finish: Finish,
    /// The live screen's display (the face its picture goes on).
    pub live: Display,
    /// Quarter turns the body is rolled by (`Placement::quarters`): the picture reads upright.
    pub quarters: u32,
    /// The live screen's picture, upright; none draws the screen as dark glass.
    pub screen: Option<&'a Frame>,
    /// The body's other screen, when it has a picture too; none draws it as dark glass.
    pub other: Option<Second<'a>>,
    /// The stage's color (sRGB), or none for a transparent background.
    pub background: Option<[u8; 3]>,
}

/// The picture on the screen that isn't live ([`super::glasses`]).
#[derive(Clone, Copy)]
pub struct Second<'a> {
    pub display: Display,
    /// The quarter turns its picture was shown at.
    pub quarters: u32,
    /// How lit it is, 0 (dark glass) to 1.
    pub light: f32,
    pub picture: &'a Frame,
}

/// Which picture a part shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shows {
    Nothing,
    Live,
    Other,
}

/// What a part is shaded as: a linear base color, how metallic and how rough.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Material {
    base: [f32; 3],
    metallic: f32,
    roughness: f32,
    shows: Shows,
}

const fn lit(base: [f32; 3], metallic: f32, roughness: f32) -> Material {
    Material { base, metallic, roughness, shows: Shows::Nothing }
}

// The desktop's palette (`desktop/src/scene/layout.rs`), base colors and roughness alike; the
// patterned kinds (leather grain, carbon weave, glows) are drawn plain.
const BLACK_GLASS: Material = lit([0.003, 0.003, 0.004], 0.0, 0.03);
const CAMERA: Material = lit([0.002, 0.003, 0.008], 0.0, 0.03);
const CUTOUT: Material = lit([0.001, 0.001, 0.0015], 0.0, 0.35);
const RECESS: Material = lit([0.004, 0.004, 0.005], 0.0, 0.9);
const LENS_RING: Material = lit([0.055, 0.055, 0.06], 1.0, 0.16);
const FLASH: Material = lit([0.80, 0.74, 0.56], 0.0, 0.45);
const STRAP: Material = lit([0.035, 0.037, 0.043], 0.0, 0.7);
const TRIM: Material = lit([0.022, 0.023, 0.026], 0.0, 0.8);
const STAND: Material = lit([0.20, 0.20, 0.21], 1.0, 0.38);
const LEATHER: Material = lit([0.026, 0.022, 0.020], 0.0, 0.55);
const RIBBED: Material = lit([0.032, 0.024, 0.019], 0.0, 0.5);
const SUEDE: Material = lit([0.026, 0.026, 0.028], 0.0, 0.95);
const CARBON: Material = lit([0.030, 0.031, 0.034], 0.0, 0.05);
const GRILLE: Material = lit([0.10, 0.10, 0.105], 1.0, 0.45);
const ACCENT: Material = lit([1.0, 0.09, 0.03], 0.0, 1.0);
const STITCH: Material = lit([0.30, 0.085, 0.02], 0.0, 0.7);
const GLOSS_BLACK: Material = lit([0.004, 0.004, 0.005], 0.0, 0.04);
const METAL: Material = lit([0.56, 0.57, 0.59], 1.0, 0.24);
const TITANIUM: Material = lit([0.11, 0.115, 0.125], 1.0, 0.34);
const LIGHT: Material = lit([1.0, 0.52, 0.06], 0.0, 1.0);
const NEON: Material = lit([1.0, 0.80, 0.08], 0.0, 1.0);
const PAINT: Material = lit([0.24, 0.06, 0.014], 0.0, 0.55);
const GAUGE: Material = lit([0.003, 0.004, 0.006], 0.0, 0.05);
const WINDOW: Material = lit([0.4, 0.5, 0.6], 0.0, 1.0);
const DETAIL: Material = lit([0.10, 0.10, 0.11], 1.0, 0.45);
const SEAL: Material = lit([0.20, 0.20, 0.205], 0.0, 0.92);
const KNIT: Material = lit([0.055, 0.056, 0.060], 0.0, 0.9);
const AUDIO_STRAP: Material = lit([0.66, 0.66, 0.65], 0.0, 0.48);

fn surface(surface: Surface, color: [f32; 3]) -> Material {
    let (metallic, roughness) = match surface {
        Surface::Aluminum => (1.0, 0.40),
        Surface::Polished => (1.0, 0.10),
        Surface::Titanium => (1.0, 0.32),
        Surface::Glass => (0.0, 0.05),
        Surface::MatteGlass => (0.0, 0.52),
        Surface::Ceramic => (0.0, 0.08),
        Surface::Plastic => (0.0, 0.45),
        Surface::Fabric => (0.0, 0.95),
    };
    lit(color, metallic, roughness)
}

/// The material of a part: the desktop's `layout::material`.
fn material(role: Role, look: &Look) -> Material {
    let finish = &look.finish;
    match role {
        Role::Shell | Role::Button | Role::Crown | Role::Bump => surface(finish.frame, finish.frame_color),
        Role::Back => surface(finish.back, finish.back_color),
        Role::Polish => surface(Surface::Polished, finish.frame_color),
        Role::Satin => surface(Surface::Aluminum, finish.frame_color),
        Role::LensRing => LENS_RING,
        Role::Glass | Role::Lens => BLACK_GLASS,
        Role::Screen(d) if d == look.live => Material { shows: Shows::Live, ..BLACK_GLASS },
        Role::Screen(d) if look.other.is_some_and(|o| o.display == d && o.light > 0.0) => Material { shows: Shows::Other, ..BLACK_GLASS },
        Role::Screen(_) => BLACK_GLASS,
        Role::Cutout => CUTOUT,
        Role::Recess => RECESS,
        Role::Camera => CAMERA,
        Role::Flash => FLASH,
        Role::Strap => STRAP,
        Role::Trim => TRIM,
        Role::Stand | Role::Knob => STAND,
        Role::Leather | Role::Perforated => LEATHER,
        Role::GlossBlack => GLOSS_BLACK,
        Role::Metal => METAL,
        Role::Titanium => TITANIUM,
        Role::Light => LIGHT,
        Role::Gauge => GAUGE,
        Role::Window => WINDOW,
        Role::Detail => DETAIL,
        Role::Carbon => CARBON,
        Role::Suede => SUEDE,
        Role::Grille => GRILLE,
        Role::Accent => ACCENT,
        Role::Stitch => STITCH,
        Role::Neon => NEON,
        Role::Ribbed => RIBBED,
        Role::Paint => PAINT,
        Role::Seal => SEAL,
        Role::Knit => KNIT,
        Role::AudioStrap => AUDIO_STRAP,
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm(a: [f32; 3]) -> [f32; 3] {
    let l = dot(a, a).sqrt();
    if l > 1e-12 { a.map(|v| v / l) } else { [0.0, 0.0, 1.0] }
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn axpy(k: f32, a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| k * a[i] + b[i])
}

/// The studio's lights, world space, set from where the camera looks: they turn with it, so any
/// view is lit from the viewer's side.
struct Lights {
    key: [f32; 3],
    fill: [f32; 3],
    up: [f32; 3],
    eye: [f32; 3],
}

impl Lights {
    fn new(shot: &Shot) -> Lights {
        let toward = norm(std::array::from_fn(|k| shot.eye[k] - shot.framing.center[k]));
        let right = norm(cross([0.0, 1.0, 0.0], toward));
        let up = norm(cross(toward, right));
        let key = norm(axpy(0.7, toward, axpy(0.65, up, right.map(|v| -0.4 * v))));
        let fill = norm(axpy(0.55, toward, axpy(0.6, right, up.map(|v| -0.1 * v))));
        Lights { key, fill, up, eye: shot.eye }
    }

    /// The linear color of a point `p` with normal `n` (world) in `m`.
    fn shade(&self, m: &Material, p: [f32; 3], n: [f32; 3]) -> [f32; 3] {
        let v = norm(std::array::from_fn(|k| self.eye[k] - p[k]));
        let (nk, nf) = (dot(n, self.key).max(0.0), dot(n, self.fill).max(0.0));
        let sky = 0.5 + 0.5 * dot(n, self.up);
        let h = norm(std::array::from_fn(|k| self.key[k] + v[k]));
        let exponent = 4.0 + 220.0 * (1.0 - m.roughness).powi(2);
        let spec = dot(n, h).max(0.0).powf(exponent) * (1.0 - 0.7 * m.roughness) * 1.6;
        let diffuse = (0.16 + 0.85 * nk + 0.3 * nf) * (1.0 - m.metallic);
        // A metal shows the room: brighter facing up toward the studio's lights.
        let room = (0.25 + 0.75 * sky) * m.metallic;
        std::array::from_fn(|k| {
            let spec_color = m.metallic * m.base[k] + (1.0 - m.metallic) * 0.04;
            m.base[k] * (diffuse + room) + spec_color * spec * 6.0
        })
    }
}

/// Linear to sRGB, clamped, as a level between 0 and 255 (not rounded: a draw carries the
/// fraction until it is averaged).
fn srgb_level(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    s * 255.0
}

/// Linear to sRGB, clamped, as a byte.
fn srgb(c: f32) -> u8 {
    (srgb_level(c) + 0.5) as u8
}

/// A linear color as sRGB bytes.
pub fn to_srgb(c: [f32; 3]) -> [u8; 3] {
    c.map(srgb)
}

/// sRGB levels with `light` of their linear light (1 leaves them as they are).
fn dimmed(c: [f32; 3], light: f32) -> [f32; 3] {
    if light >= 1.0 {
        return c;
    }
    c.map(|v| {
        let v = v / 255.0;
        let linear = if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        srgb_level(linear * light.max(0.0))
    })
}

/// The frame's color at `uv` (0..1, top-left first), bilinear, as sRGB.
fn sample(f: &Frame, [u, v]: [f32; 2]) -> [f32; 3] {
    let (w, h) = (f.width.max(1), f.height.max(1));
    let x = (u.clamp(0.0, 1.0) * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let y = (v.clamp(0.0, 1.0) * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x as u32, y as u32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let at = |x: u32, y: u32| {
        let i = (y as usize * w as usize + x as usize) * 4;
        f.rgba.get(i..i + 3).map_or([0.0; 3], |p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])])
    };
    let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    std::array::from_fn(|k| (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy)
}

/// A vertex in the sample grid: x and y in samples (y down), 1/w, its lit color and its UV.
#[derive(Clone, Copy)]
struct Point {
    x: f32,
    y: f32,
    inv_w: f32,
    color: [f32; 3],
    uv: [f32; 2],
}

/// The size a render is drawn at, after the limits: `MIN_SIDE..=MAX_SIDE` each way.
pub fn clamp_size((w, h): (u32, u32)) -> (u32, u32) {
    (w.clamp(MIN_SIDE, MAX_SIDE), h.clamp(MIN_SIDE, MAX_SIDE))
}

/// Renders the body `mesh` as `shot` places it (solved for a slot of `size`, the size drawn) in
/// `look`. Opaque on a stage color, or transparent around the body with none.
pub fn render(mesh: &Mesh, shot: &Shot, size: (u32, u32), look: &Look) -> Frame {
    render_through(mesh, std::slice::from_ref(shot), size, look)
}

/// [`render`] through each of `shots` (an open lens's draws across its pupil), averaged: each
/// pixel the mean of the draws' colors weighted by what each covered, its alpha their mean cover.
/// One shot is [`render`].
pub fn render_through(mesh: &Mesh, shots: &[Shot], size: (u32, u32), look: &Look) -> Frame {
    render_with(mesh, shots, size, look, None)
}

/// [`render_through`] with `ss` samples per pixel along each axis (1 to [`MAX_SUPERSAMPLE`];
/// none is [`DEFAULT_SUPERSAMPLE`]), at any size.
pub fn render_with(mesh: &Mesh, shots: &[Shot], size: (u32, u32), look: &Look, ss: Option<u32>) -> Frame {
    let (w, h, sum, n) = accumulate(mesh, shots, size, look, ss, BAND_SAMPLES);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for (o, p) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(&sum) {
        let cover = p[3] / n;
        if cover <= 0.0 {
            continue;
        }
        for k in 0..3 {
            o[k] = (p[k] / p[3] + 0.5).clamp(0.0, 255.0) as u8;
        }
        o[3] = (cover * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
    }
    Frame { width: w, height: h, rgba }
}

/// [`render_with`] at 16 bits per channel: the same average, kept to 65535 levels instead of 255,
/// so a gradient (a dark glass's sheen, a night sky's stage) doesn't band before an editor grades it.
/// Shading and the supersampled mean are carried in floats; a live screen's picture is 8-bit.
pub fn render_deep(mesh: &Mesh, shots: &[Shot], size: (u32, u32), look: &Look, ss: Option<u32>) -> Frame16 {
    let (w, h, sum, n) = accumulate(mesh, shots, size, look, ss, BAND_SAMPLES);
    let mut rgba = vec![0u16; (w * h * 4) as usize];
    let level = |v: f32| (v * (65535.0 / 255.0) + 0.5).clamp(0.0, 65535.0) as u16;
    for (o, p) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(&sum) {
        let cover = p[3] / n;
        if cover <= 0.0 {
            continue;
        }
        for k in 0..3 {
            o[k] = level(p[k] / p[3]);
        }
        o[3] = level(cover * 255.0);
    }
    Frame16 { width: w, height: h, rgba }
}

/// The draws of `shots` summed: the clamped size, the premultiplied color (sRGB levels times
/// cover) and cover of each pixel, and the number of draws.
fn accumulate(
    mesh: &Mesh,
    shots: &[Shot],
    size: (u32, u32),
    look: &Look,
    ss: Option<u32>,
    band_samples: u64,
) -> (u32, u32, Vec<[f32; 4]>, f32) {
    let (w, h) = clamp_size(size);
    let ss = ss.unwrap_or(DEFAULT_SUPERSAMPLE).clamp(1, MAX_SUPERSAMPLE);
    let mut sum = vec![[0.0f32; 4]; (w * h) as usize];
    for shot in shots {
        draw(&mut sum, mesh, shot, (w, h), look, ss, band_samples);
    }
    (w, h, sum, shots.len().max(1) as f32)
}

/// One draw of `shot` added to `sum` (a `w` by `h` buffer of premultiplied color and cover), at
/// `ss` samples a side, a band of output rows at a time so the sample buffers stay within
/// `band_samples` however large the picture.
fn draw(out: &mut [[f32; 4]], mesh: &Mesh, shot: &Shot, (w, h): (u32, u32), look: &Look, ss: u32, band_samples: u64) {
    let (sw, sh) = (w * ss, h * ss);
    let lights = Lights::new(shot);
    let mut parts = Vec::with_capacity(mesh.parts.len());
    for part in &mesh.parts {
        let m = material(part.role, look);
        let model = shot.models[part.panel.min(1)];
        let mvp = camera::mul(&shot.view_proj, &model);
        let first = part.vertex_first as usize;
        let points: Vec<Option<Point>> = (first..first + part.vertex_count as usize)
            .map(|i| {
                let p = *mesh.positions.get(i)?;
                let clip: [f32; 4] = std::array::from_fn(|r| mvp[0][r] * p[0] + mvp[1][r] * p[1] + mvp[2][r] * p[2] + mvp[3][r]);
                if clip[3] <= 1e-6 {
                    return None;
                }
                let inv_w = 1.0 / clip[3];
                let world = camera::apply(&model, p);
                let n = norm(camera::turn(&model, mesh.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0])));
                Some(Point {
                    x: (clip[0] * inv_w + 1.0) / 2.0 * sw as f32,
                    y: (1.0 - clip[1] * inv_w) / 2.0 * sh as f32,
                    inv_w,
                    // A sculpt's crease or contact (the mesh's ambient occlusion) darkens it as the desktop does.
                    color: lights.shade(&m, world, n).map(|c| c * mesh.ao.get(i).copied().unwrap_or(1.0)),
                    uv: mesh.uvs.get(i).copied().unwrap_or_default(),
                })
            })
            .collect();
        parts.push((m, first, part, points));
    }
    let bg = look.background.map(|c| c.map(f32::from));
    let n = (ss * ss) as f32;
    let band_rows = (band_samples / u64::from(sw).max(1) / u64::from(ss)).clamp(1, u64::from(h)) as u32;
    let mut color = vec![[0.0f32; 3]; (sw * band_rows * ss) as usize];
    let mut depth = vec![0.0f32; color.len()];
    let mut covered = vec![false; color.len()];
    for top in (0..h).step_by(band_rows as usize) {
        let rows = band_rows.min(h - top);
        let band = Band { first: top * ss, rows: rows * ss, width: sw, height: sh };
        let used = (band.width * band.rows) as usize;
        color[..used].fill([0.0; 3]);
        depth[..used].fill(0.0);
        covered[..used].fill(false);
        for (m, first, part, points) in &parts {
            for tri in mesh.part_indices(part).as_chunks::<3>().0 {
                let at = |k: usize| (tri[k] as usize).checked_sub(*first).and_then(|i| points.get(i).copied().flatten());
                let (Some(a), Some(b), Some(c)) = (at(0), at(1), at(2)) else { continue };
                fill(&mut color, &mut depth, &mut covered, &band, [a, b, c], m, look);
            }
        }
        // Down to the output size: each pixel the mean of its samples, the stage behind those the
        // body didn't cover (or transparent, its alpha the share it did).
        for y in 0..rows {
            for x in 0..w {
                let (mut px, mut hits) = ([0.0f32; 3], 0u32);
                for dy in 0..ss {
                    for dx in 0..ss {
                        let i = ((y * ss + dy) * sw + x * ss + dx) as usize;
                        if covered[i] {
                            let c = color[i];
                            px = std::array::from_fn(|k| px[k] + c[k]);
                            hits += 1;
                        } else if let Some(bg) = bg {
                            px = std::array::from_fn(|k| px[k] + bg[k]);
                        }
                    }
                }
                // With a stage every sample is covered (by the body or the stage behind it).
                let cover = if bg.is_some() { 1.0 } else { hits as f32 / n };
                let o = &mut out[((top + y) * w + x) as usize];
                for k in 0..3 {
                    o[k] += px[k] / n;
                }
                o[3] += cover;
            }
        }
    }
}

/// The rows of the sample grid (`width` by `height`) one band of a draw holds: `rows` from `first`.
struct Band {
    first: u32,
    rows: u32,
    width: u32,
    height: u32,
}

/// Fills one triangle into the sample buffers (colors as sRGB 0..255 floats).
fn fill(color: &mut [[f32; 3]], depth: &mut [f32], covered: &mut [bool], band: &Band, [a, b, c]: [Point; 3], m: &Material, look: &Look) {
    let area = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
    // Counter-clockwise from outside is clockwise with y down: a front face has negative area.
    if area >= -1e-9 {
        return;
    }
    let sw = band.width;
    let (top, bottom) = (band.first, (band.first + band.rows).min(band.height));
    let (x0, x1) = (a.x.min(b.x).min(c.x).floor().max(0.0) as u32, a.x.max(b.x).max(c.x).ceil().min(sw as f32) as u32);
    let (y0, y1) = ((a.y.min(b.y).min(c.y).floor().max(top as f32)) as u32, (a.y.max(b.y).max(c.y).ceil().min(bottom as f32)) as u32);
    let edge = |p: &Point, q: &Point, x: f32, y: f32| (q.x - p.x) * (y - p.y) - (x - p.x) * (q.y - p.y);
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            // Barycentric weights: each the sub-triangle opposite its vertex over the whole.
            let (wa, wb, wc) = (edge(&b, &c, px, py) / area, edge(&c, &a, px, py) / area, edge(&a, &b, px, py) / area);
            if wa < 0.0 || wb < 0.0 || wc < 0.0 {
                continue;
            }
            let inv_w = wa * a.inv_w + wb * b.inv_w + wc * c.inv_w;
            let i = ((y - top) * sw + x) as usize;
            // Nearer is a larger 1/w; a later part wins a tie (a cutout drawn over its screen).
            if covered[i] && inv_w < depth[i] {
                continue;
            }
            let picture = match m.shows {
                Shows::Nothing => None,
                Shows::Live => look.screen.map(|f| (f, look.quarters, 1.0)),
                Shows::Other => look.other.map(|o| (o.picture, o.quarters, o.light)),
            };
            let rgb = match picture {
                Some((f, quarters, light)) => {
                    let (pa, pb, pc) = (wa * a.inv_w / inv_w, wb * b.inv_w / inv_w, wc * c.inv_w / inv_w);
                    let uv = [pa * a.uv[0] + pb * b.uv[0] + pc * c.uv[0], pa * a.uv[1] + pb * b.uv[1] + pc * c.uv[1]];
                    dimmed(sample(f, frame_uv(uv, quarters)), light)
                }
                None => std::array::from_fn(|k| srgb_level(wa * a.color[k] + wb * b.color[k] + wc * c.color[k])),
            };
            color[i] = rgb;
            depth[i] = inv_w;
            covered[i] = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::{self, Detail};
    use crate::scene::View;
    use crate::scene::camera::{Camera, Turn};
    use crate::scene::frame::{Subject, place, solve_staged};
    use sim_core::rotation::Rotation;

    fn red(w: u32, h: u32) -> Frame {
        Frame { width: w, height: h, rgba: [255, 0, 0, 255].repeat((w * h) as usize) }
    }

    fn draw(id: &str, view: View, turn: Turn, size: (u32, u32), screen: Option<&Frame>, background: Option<[u8; 3]>) -> Frame {
        let b = body::get(id).expect("a body");
        let mesh = body::cached_mesh_at(&b, Detail::Low);
        let px = b.screens[0].px;
        let p = place(&b, px, Rotation::Deg0).expect("placed");
        let s = Subject { body: &b, mesh: &mesh, placement: p, hinge: p.hinge };
        let aspect = px.0 as f32 / px.1 as f32;
        let shot = solve_staged(&s, &Camera::preset(view), turn, (size.0 as f32, size.1 as f32), aspect);
        let look = Look { finish: b.finish, live: p.display, quarters: p.quarters, screen, other: None, background };
        render(&mesh, &shot, size, &look)
    }

    fn px(f: &Frame, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * f.width + x) * 4) as usize;
        [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2], f.rgba[i + 3]]
    }

    #[test]
    fn face_on_the_screen_shows_its_picture_and_the_stage_shows_round_it() {
        let shot = red(4, 8);
        let f = draw("pixel_9", View::Front, Turn::default(), (240, 320), Some(&shot), Some(STAGE));
        assert_eq!((f.width, f.height), (240, 320));
        assert_eq!(px(&f, 120, 160), [255, 0, 0, 255], "the middle is the screen's picture");
        assert_eq!(px(&f, 2, 2), [STAGE[0], STAGE[1], STAGE[2], 255], "the corner is the stage");
    }

    #[test]
    fn a_transparent_render_is_clear_round_the_body_and_opaque_on_it() {
        let f = draw("pixel_9", View::ThreeQuarter, Turn::default(), (200, 260), None, None);
        assert_eq!(px(&f, 1, 1)[3], 0);
        assert_eq!(px(&f, 100, 130)[3], 255);
        assert!(f.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0 && p[3] < 255), "antialiased edges are partly covered");
    }

    /// The pieces of a three-quarter render of a Pixel 9 at `size`.
    fn staged(size: (u32, u32)) -> (Mesh, Shot, Look<'static>) {
        let b = body::get("pixel_9").expect("a body");
        let mesh = body::cached_mesh_at(&b, Detail::Low);
        let px = b.screens[0].px;
        let p = place(&b, px, Rotation::Deg0).expect("placed");
        let s = Subject { body: &b, mesh: &mesh, placement: p, hinge: p.hinge };
        let aspect = px.0 as f32 / px.1 as f32;
        let shot = solve_staged(&s, &Camera::preset(View::ThreeQuarter), Turn::default(), (size.0 as f32, size.1 as f32), aspect);
        let look = Look { finish: b.finish, live: p.display, quarters: p.quarters, screen: None, other: None, background: Some(STAGE) };
        (mesh.as_ref().clone(), shot, look)
    }

    #[test]
    fn a_band_at_a_time_draws_what_one_buffer_draws() {
        let (mesh, shot, look) = staged((90, 120));
        let one = accumulate(&mesh, std::slice::from_ref(&shot), (90, 120), &look, Some(2), u64::MAX);
        // Seven output rows (14 sample rows of 180) a band: a last band shorter than the rest.
        let banded = accumulate(&mesh, std::slice::from_ref(&shot), (90, 120), &look, Some(2), 180 * 14);
        assert_eq!(one.2, banded.2);
        let one = accumulate(&mesh, std::slice::from_ref(&shot), (90, 120), &look, Some(3), u64::MAX);
        let tiny = accumulate(&mesh, std::slice::from_ref(&shot), (90, 120), &look, Some(3), 1);
        assert_eq!(one.2, tiny.2, "a band is at least one output row");
    }

    #[test]
    fn supersampling_is_chosen_at_any_size_and_softens_an_edge() {
        let (mesh, shot, look) = staged((96, 128));
        let (look, shots) = (&look, std::slice::from_ref(&shot));
        let partial = |ss| {
            let f = render_with(&mesh, shots, (96, 128), &Look { background: None, ..*look }, ss);
            f.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 0 && p[3] < 255).count()
        };
        assert!(partial(Some(1)) < partial(Some(4)), "more samples a pixel, more distinct edge coverage");
        assert_eq!(render_with(&mesh, shots, (96, 128), look, None), render_with(&mesh, shots, (96, 128), look, Some(DEFAULT_SUPERSAMPLE)));
        assert_eq!(render_with(&mesh, shots, (96, 128), look, Some(99)), render_with(&mesh, shots, (96, 128), look, Some(MAX_SUPERSAMPLE)));
        assert_eq!(render_with(&mesh, shots, (96, 128), look, Some(0)), render_with(&mesh, shots, (96, 128), look, Some(1)));
    }

    #[test]
    fn a_deep_render_rounds_to_the_8_bit_one_and_holds_the_levels_between() {
        let (mesh, shot, look) = staged((90, 120));
        let shots = std::slice::from_ref(&shot);
        let flat = render_with(&mesh, shots, (90, 120), &look, Some(2));
        let deep = render_deep(&mesh, shots, (90, 120), &look, Some(2));
        assert_eq!((deep.width, deep.height), (90, 120));
        let off = deep.to_8bit().rgba.iter().zip(&flat.rgba).filter(|(a, b)| a != b).count();
        assert_eq!(off, 0, "the same picture at 8 bits");
        assert!(deep.rgba.iter().any(|v| v % 257 != 0), "a shaded body has levels between the 8-bit ones");
        assert_eq!(&deep.rgba[..4], &[0x1c * 257, 0x1c * 257, 0x1e * 257, 65535], "the stage is exact");
    }

    #[test]
    fn from_behind_the_back_shows_not_the_screen() {
        let shot = red(4, 8);
        let f = draw("pixel_9", View::Back, Turn::default(), (240, 320), Some(&shot), Some(STAGE));
        assert_ne!(px(&f, 120, 160), [255, 0, 0, 255]);
        assert_eq!(px(&f, 120, 160)[3], 255, "the back covers the middle");
        let flipped = draw("pixel_9", View::Back, Turn::default().flip(), (240, 320), Some(&shot), Some(STAGE));
        assert_eq!(px(&flipped, 120, 160), [255, 0, 0, 255], "turned over, the back view shows the screen");
    }

    #[test]
    fn the_picture_reads_upright_top_at_the_top() {
        // Top half red, bottom half blue.
        let (w, h) = (4, 8);
        let rgba = (0..w * h).flat_map(|i| if i < w * h / 2 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
        let shot = Frame { width: w, height: h, rgba };
        let f = draw("pixel_9", View::Front, Turn::default(), (240, 320), Some(&shot), None);
        assert_eq!(px(&f, 120, 120), [255, 0, 0, 255]);
        assert_eq!(px(&f, 120, 200), [0, 0, 255, 255]);
    }

    #[test]
    fn a_render_is_the_same_every_time_and_sizes_are_held_to_the_limits() {
        let a = draw("iPhone-17-Pro", View::ThreeQuarter, Turn::default(), (96, 128), None, Some(STAGE));
        let b = draw("iPhone-17-Pro", View::ThreeQuarter, Turn::default(), (96, 128), None, Some(STAGE));
        assert_eq!(a, b);
        assert_eq!(clamp_size((1, 99_999)), (MIN_SIDE, MAX_SIDE));
    }

    #[test]
    fn half_the_light_is_half_of_it_linear() {
        assert_eq!(dimmed([200.0, 10.0, 0.0], 1.0), [200.0, 10.0, 0.0]);
        assert_eq!(dimmed([200.0, 10.0, 0.0], 0.0), [0.0; 3]);
        let [white, ..] = dimmed([255.0; 3], 0.5);
        assert!((white - 187.5).abs() < 0.5, "half of white's light is level 188: {white}");
    }

    #[test]
    fn a_triangle_seen_from_behind_is_culled() {
        let mesh = Mesh {
            positions: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0; 2]; 3],
            ao: vec![1.0; 3],
            indices: vec![0, 1, 2],
            parts: vec![body::Part { role: Role::Shell, panel: 0, first: 0, count: 3, vertex_first: 0, vertex_count: 3 }],
        };
        let framing = camera::Framing { center: [0.0; 3], half: [1.0, 1.0, 0.1], screen: [0.0; 3], screen_h: 2.0, flat: [0.0, 0.0, 10.0] };
        let look = Look { finish: Finish::GRAPHITE, live: Display::Main, quarters: 0, screen: None, other: None, background: None };
        for (back, seen) in [(false, true), (true, false)] {
            let (view_proj, eye) = Camera::preset(View::Front).solve(&framing, (32, 32), back);
            let shot = Shot { view_proj, eye, models: [camera::IDENTITY; 2], framing, back, screen: None, focus_mm: 1.0, pupil_mm: 0.0 };
            let f = render(&mesh, &shot, (32, 32), &look);
            assert_eq!(px(&f, 16, 16)[3] == 255, seen, "back {back}");
        }
    }

    /// A reference render, compared with a tolerance: `sin`, `powf` and friends may differ in their
    /// last bit between hosts, so a few pixels may be off by a few levels. Regenerate with
    /// `SIMEE_UPDATE_GOLDEN=1 cargo test -p simee-core scene_render_reference`.
    #[test]
    fn scene_render_reference() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/scene-render-iphone-17-pro.png");
        let (w, h) = (6, 13);
        let rgba = (0..w * h).flat_map(|i| [(i * 3) as u8, 120, (255 - i * 3) as u8, 255]).collect();
        let screen = Frame { width: w, height: h, rgba };
        let f = draw("iPhone-17-Pro", View::ThreeQuarter, Turn::default(), (120, 160), Some(&screen), Some(STAGE));
        if std::env::var_os("SIMEE_UPDATE_GOLDEN").is_some() {
            std::fs::write(path, sim_core::frame::encode_png(&f).expect("png")).expect("write the reference");
        }
        let want =
            sim_core::frame::decode_png(&std::fs::read(path).expect("the reference (SIMEE_UPDATE_GOLDEN=1 writes it)")).expect("png");
        assert_eq!((want.width, want.height), (f.width, f.height));
        let off = f.rgba.iter().zip(&want.rgba).filter(|(a, b)| a.abs_diff(**b) > 8).count();
        assert!(off * 200 < f.rgba.len(), "{off} of {} channels differ by more than 8 levels", f.rgba.len());
    }
}
