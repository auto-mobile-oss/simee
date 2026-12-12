//! The environment cube map's pure logic (#3204, docs/research/environment-maps.md section 5): the
//! cube's face bases, the mip chain and its roughness table, the GGX prefilter's sampling, the L2
//! spherical-harmonic projection and the key that says when the map must be captured again. No GPU:
//! the desktop's passes and WGSL must agree with these, and CPU references of them live here.
//!
//! Directions are +y up, +z toward the viewer, +x right, as in [`crate::environment`]. Faces follow
//! wgpu's cube views: +X, -X, +Y, -Y, +Z, -Z, with texel row 0 at the top of the face's image.

use crate::environment::{Quality, Settings, Weather};

/// Faces of a cube.
pub const FACES: usize = 6;
/// Edge of mip 0, texels.
pub const BASE_SIZE: u32 = 256;
/// Mips in the chain: 256, 128, 64, 32, 16, 8.
pub const MIP_COUNT: u32 = 6;
/// The perceptual roughness each mip adds: mip m is prefiltered at `m * ROUGHNESS_STEP`, so the
/// lookup is `rough / ROUGHNESS_STEP` (the shader's `rough * 5.0`). The WGSL's constants must equal it.
pub const ROUGHNESS_STEP: f32 = 1.0 / (MIP_COUNT - 1) as f32;
/// GGX importance samples a prefiltered texel takes.
pub const PREFILTER_SAMPLES: u32 = 32;
/// The mip the SH projection reads (32 x 32: 6,144 texels).
pub const SH_MIP: u32 = 3;
/// Coefficients of an L2 SH expansion.
pub const SH_COEFFS: usize = 9;

/// A texel format a map can be stored in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapFormat {
    /// Filterable and renderable in core WebGPU: the default.
    Rgba16Float,
    /// Half the memory; rendering into it needs `RG11B10UFLOAT_RENDERABLE`.
    Rg11b10Ufloat,
}

impl MapFormat {
    pub fn bytes_per_texel(self) -> u64 {
        match self {
            MapFormat::Rgba16Float => 8,
            MapFormat::Rg11b10Ufloat => 4,
        }
    }
}

/// Edge of mip `level`, texels.
pub fn mip_size(level: u32) -> u32 {
    BASE_SIZE >> level.min(MIP_COUNT - 1)
}

/// Bytes of all six faces of mip `level`.
pub fn mip_bytes(format: MapFormat, level: u32) -> u64 {
    let s = u64::from(mip_size(level));
    FACES as u64 * s * s * format.bytes_per_texel()
}

/// Bytes of the whole chain.
pub fn chain_bytes(format: MapFormat) -> u64 {
    (0..MIP_COUNT).map(|l| mip_bytes(format, l)).sum()
}

/// Perceptual roughness mip `level` is prefiltered at: 0 (a mirror) to 1.
pub fn mip_roughness(level: u32) -> f32 {
    level.min(MIP_COUNT - 1) as f32 * ROUGHNESS_STEP
}

/// GGX alpha (`roughness²`) of mip `level`.
pub fn mip_alpha(level: u32) -> f32 {
    mip_roughness(level).powi(2)
}

/// The width of mip `level`'s lobe: its GGX alpha, which is the median angle (radians) between the
/// lobe's half vector and the normal. The glass's blur (`lobe_sigma`, radians) is compared with it.
pub fn lobe_width(level: u32) -> f32 {
    mip_alpha(level)
}

/// The (fractional) mip to read for `rough`, a body's perceptual roughness.
pub fn level_for_roughness(rough: f32) -> f32 {
    (rough / ROUGHNESS_STEP).clamp(0.0, (MIP_COUNT - 1) as f32)
}

/// The (fractional) mip a blur of `blur` radians reads. Monotonic in `blur`; a blur no wider than
/// mip 1's lobe reads mip 0 alone (mixing in mip 1 would add a wide skirt rather than widen the
/// core); a wider one interpolates between the two mips whose lobes bracket it; past the last
/// mip's lobe it reads the last.
pub fn level_for_blur(blur: f32) -> f32 {
    let last = MIP_COUNT - 1;
    if blur.is_nan() || blur <= lobe_width(1) {
        return 0.0;
    }
    for l in 1..last {
        let (lo, hi) = (lobe_width(l), lobe_width(l + 1));
        if blur <= hi {
            return l as f32 + (blur - lo) / (hi - lo);
        }
    }
    last as f32
}

// ---- Cube faces ----

/// A face's image axes: the direction through its middle and where the image's right (`s`) and
/// down (`t`) go, as wgpu/Vulkan's cube table has them.
struct FaceBasis {
    axis: [f32; 3],
    s: [f32; 3],
    t: [f32; 3],
}

const BASES: [FaceBasis; FACES] = [
    FaceBasis { axis: [1.0, 0.0, 0.0], s: [0.0, 0.0, -1.0], t: [0.0, -1.0, 0.0] },
    FaceBasis { axis: [-1.0, 0.0, 0.0], s: [0.0, 0.0, 1.0], t: [0.0, -1.0, 0.0] },
    FaceBasis { axis: [0.0, 1.0, 0.0], s: [1.0, 0.0, 0.0], t: [0.0, 0.0, 1.0] },
    FaceBasis { axis: [0.0, -1.0, 0.0], s: [1.0, 0.0, 0.0], t: [0.0, 0.0, -1.0] },
    FaceBasis { axis: [0.0, 0.0, 1.0], s: [1.0, 0.0, 0.0], t: [0.0, -1.0, 0.0] },
    FaceBasis { axis: [0.0, 0.0, -1.0], s: [-1.0, 0.0, 0.0], t: [0.0, -1.0, 0.0] },
];

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    [v[0] / n, v[1] / n, v[2] / n]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The unit direction of the point `(s, t)` on `face`, each from -1 (left, top) to 1 (right,
/// bottom) across the face.
pub fn face_dir(face: usize, s: f32, t: f32) -> [f32; 3] {
    let b = &BASES[face];
    normalize([b.axis[0] + s * b.s[0] + t * b.t[0], b.axis[1] + s * b.s[1] + t * b.t[1], b.axis[2] + s * b.s[2] + t * b.t[2]])
}

/// The unit direction through the middle of texel `(x, y)` of a face of `size` texels.
pub fn texel_dir(face: usize, size: u32, x: u32, y: u32) -> [f32; 3] {
    let k = 2.0 / size as f32;
    face_dir(face, (x as f32 + 0.5) * k - 1.0, (y as f32 + 0.5) * k - 1.0)
}

/// Which face `dir` (any length) lands on and where, `(face, s, t)`. On an edge the lowest face wins.
pub fn dir_face(dir: [f32; 3]) -> (usize, f32, f32) {
    let a = [dir[0].abs(), dir[1].abs(), dir[2].abs()];
    let axis = if a[0] >= a[1] && a[0] >= a[2] {
        0
    } else if a[1] >= a[2] {
        1
    } else {
        2
    };
    let face = axis * 2 + usize::from(dir[axis] < 0.0);
    let b = &BASES[face];
    let inv = 1.0 / dot(dir, b.axis);
    (face, dot(dir, b.s) * inv, dot(dir, b.t) * inv)
}

/// The texel of a face of `size` texels `dir` lands in, `(face, x, y)`.
pub fn dir_texel(dir: [f32; 3], size: u32) -> (usize, u32, u32) {
    let (face, s, t) = dir_face(dir);
    let n = size as f32;
    let at = |v: f32| (((v + 1.0) * 0.5 * n).floor().max(0.0) as u32).min(size - 1);
    (face, at(s), at(t))
}

/// The solid angle of texel `(x, y)` of a face of `size` texels, steradians (exact: the area of a
/// square on the unit-distance plane projected on the sphere). The six faces' texels sum to 4π.
pub fn texel_solid_angle(size: u32, x: u32, y: u32) -> f64 {
    // The integral of 1 / (1 + u² + v²)^1.5 up to (u, v) is atan(uv / sqrt(1 + u² + v²)).
    let corner = |u: f64, v: f64| (u * v).atan2((1.0 + u * u + v * v).sqrt());
    let k = 2.0 / f64::from(size);
    let (u0, v0) = (f64::from(x) * k - 1.0, f64::from(y) * k - 1.0);
    let (u1, v1) = (u0 + k, v0 + k);
    corner(u1, v1) - corner(u0, v1) - corner(u1, v0) + corner(u0, v0)
}

// ---- Prefilter sampling ----

/// The `i`th of `n` points of the Hammersley set in the unit square.
pub fn hammersley(i: u32, n: u32) -> [f32; 2] {
    [(f64::from(i) / f64::from(n)) as f32, (f64::from(i.reverse_bits()) / 4_294_967_296.0) as f32]
}

/// A GGX half vector in tangent space (z is the normal) for `xi` in the unit square and `alpha`
/// (`roughness²`): the median angle from z is `alpha`.
pub fn ggx_half_vector(xi: [f32; 2], alpha: f32) -> [f32; 3] {
    let phi = std::f32::consts::TAU * xi[0];
    let cos = ((1.0 - xi[1]) / (1.0 + (alpha * alpha - 1.0) * xi[1])).sqrt();
    let sin = (1.0 - cos * cos).max(0.0).sqrt();
    [sin * phi.cos(), sin * phi.sin(), cos]
}

/// The light direction in tangent space of half vector `h` under Karis's `n = v = r`: the view
/// (z) mirrored about `h`.
pub fn ggx_light(h: [f32; 3]) -> [f32; 3] {
    [2.0 * h[2] * h[0], 2.0 * h[2] * h[1], 2.0 * h[2] * h[2] - 1.0]
}

/// GGX's normal distribution D at `n·h`.
pub fn ggx_d(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    a2 / (std::f32::consts::PI * d * d)
}

/// The density, per steradian, of [`ggx_light`] under `n = v = r`: `D·n·h / 4·v·h` with
/// `n·h = v·h` is `D / 4`.
pub fn ggx_light_pdf(n_dot_h: f32, alpha: f32) -> f32 {
    ggx_d(n_dot_h, alpha) / 4.0
}

/// The mip a sample of density `pdf` reads in filtered importance sampling (Krivanek and Colbert,
/// GPU Gems 3 ch. 20): the one whose texel subtends the sample's solid angle `1 / (samples · pdf)`,
/// from a source map `source_size` texels across. Never below 0.
pub fn fis_level(pdf: f32, samples: u32, source_size: u32) -> f32 {
    let sample = 1.0 / (samples as f32 * pdf.max(1e-8));
    let texel = 4.0 * std::f32::consts::PI / (FACES as f32 * (source_size * source_size) as f32);
    (0.5 * (sample / texel).log2() + 1.0).max(0.0)
}

/// A tangent frame with `n` as z.
fn frame(n: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let up = if n[2].abs() < 0.999 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    let x = normalize([up[1] * n[2] - up[2] * n[1], up[2] * n[0] - up[0] * n[2], up[0] * n[1] - up[1] * n[0]]);
    let y = [n[1] * x[2] - n[2] * x[1], n[2] * x[0] - n[0] * x[2], n[0] * x[1] - n[1] * x[0]];
    (x, y)
}

/// CPU reference of one prefiltered texel: Karis's split-sum average of `radiance(direction, fis
/// level)` over [`PREFILTER_SAMPLES`] GGX samples of `rough` around `n`, weighted by `n·l`.
/// `source_size` is the edge of the map `radiance` reads. A constant map returns the constant.
pub fn prefilter(n: [f32; 3], rough: f32, source_size: u32, mut radiance: impl FnMut([f32; 3], f32) -> f32) -> f32 {
    if rough <= 0.0 {
        return radiance(n, 0.0);
    }
    let alpha = rough * rough;
    let (tx, ty) = frame(n);
    let (mut sum, mut weight) = (0.0, 0.0);
    for i in 0..PREFILTER_SAMPLES {
        let h = ggx_half_vector(hammersley(i, PREFILTER_SAMPLES), alpha);
        let l = ggx_light(h);
        if l[2] <= 0.0 {
            continue;
        }
        let level = fis_level(ggx_light_pdf(h[2], alpha), PREFILTER_SAMPLES, source_size);
        let w = [
            tx[0] * l[0] + ty[0] * l[1] + n[0] * l[2],
            tx[1] * l[0] + ty[1] * l[1] + n[1] * l[2],
            tx[2] * l[0] + ty[2] * l[1] + n[2] * l[2],
        ];
        sum += radiance(w, level) * l[2];
        weight += l[2];
    }
    if weight > 0.0 { sum / weight } else { radiance(n, 0.0) }
}

// ---- L2 spherical harmonics ----

/// The nine real SH basis functions at unit `d`, in the order 00, 1-1, 10, 11, 2-2, 2-1, 20, 21, 22.
pub fn sh_basis(d: [f32; 3]) -> [f32; SH_COEFFS] {
    let [x, y, z] = d;
    [
        0.282_095,
        0.488_603 * y,
        0.488_603 * z,
        0.488_603 * x,
        1.092_548 * x * y,
        1.092_548 * y * z,
        0.315_392 * (3.0 * z * z - 1.0),
        1.092_548 * x * z,
        0.546_274 * (x * x - y * y),
    ]
}

/// What band `l` of a radiance expansion is scaled by to give irradiance: π, 2π/3, π/4.
pub const SH_BAND_FACTOR: [f32; 3] = [std::f32::consts::PI, 2.0 * std::f32::consts::PI / 3.0, std::f32::consts::FRAC_PI_4];

/// The band of coefficient `i`.
fn band(i: usize) -> usize {
    match i {
        0 => 0,
        1..=3 => 1,
        _ => 2,
    }
}

/// Projects radiance onto the SH basis: `radiance(face, x, y)` over a cube of `size` texels a face,
/// each texel weighted by its solid angle.
pub fn sh_project(size: u32, mut radiance: impl FnMut(usize, u32, u32) -> f32) -> [f32; SH_COEFFS] {
    let mut c = [0.0f64; SH_COEFFS];
    for face in 0..FACES {
        for y in 0..size {
            for x in 0..size {
                let (w, l) = (texel_solid_angle(size, x, y), f64::from(radiance(face, x, y)));
                for (acc, b) in c.iter_mut().zip(sh_basis(texel_dir(face, size, x, y))) {
                    *acc += l * w * f64::from(b);
                }
            }
        }
    }
    c.map(|v| v as f32)
}

/// The irradiance at normal `n` from projected radiance `coeffs`.
pub fn sh_irradiance(coeffs: &[f32; SH_COEFFS], n: [f32; 3]) -> f32 {
    coeffs.iter().zip(sh_basis(n)).enumerate().map(|(i, (c, b))| c * b * SH_BAND_FACTOR[band(i)]).sum()
}

// ---- Re-capture key ----

/// What a captured map depends on: when two keys are equal the map is still right. Time, heading
/// and the device's pose are not in it, because the sun's disk is not in the map (a heading turn
/// rotates the lookup) and live terms stay analytic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureKey {
    preset: String,
    time_of_day: Option<u32>,
    weather: Weather,
    intensity: Option<u32>,
    quality: Quality,
}

impl CaptureKey {
    /// The key of `settings` drawn at `quality` (the governor's, where the settings leave it unset).
    pub fn new(settings: &Settings, quality: Quality) -> CaptureKey {
        // Equal floats key alike, and -0.0 is 0.0.
        let bits = |v: f32| (v + 0.0).to_bits();
        CaptureKey {
            preset: settings.name.trim().to_ascii_lowercase(),
            time_of_day: settings.time_of_day.map(bits),
            weather: settings.weather.unwrap_or_default(),
            intensity: settings.intensity.map(bits),
            quality,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;
    use std::f64::consts::PI as PI64;

    fn close(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    fn angle(a: [f32; 3], b: [f32; 3]) -> f32 {
        dot(a, b).clamp(-1.0, 1.0).acos()
    }

    #[test]
    fn face_middles_are_their_axes() {
        let axes = [[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0]];
        for (face, axis) in axes.iter().enumerate() {
            assert_eq!(face_dir(face, 0.0, 0.0), *axis);
            assert!(angle(texel_dir(face, 256, 128, 128), *axis) < 0.01);
        }
    }

    #[test]
    fn image_axes_match_the_cube_convention() {
        // +X's image: right is -z, down is -y.
        assert!(face_dir(0, 0.5, 0.0)[2] < 0.0);
        assert!(face_dir(0, 0.0, 0.5)[1] < 0.0);
        // +Y's image: down is +z. -Y's: down is -z.
        assert!(face_dir(2, 0.0, 0.5)[2] > 0.0);
        assert!(face_dir(3, 0.0, 0.5)[2] < 0.0);
        // +Z's image: right is +x, down is -y. -Z's: right is -x.
        assert!(face_dir(4, 0.5, 0.0)[0] > 0.0);
        assert!(face_dir(5, 0.5, 0.0)[0] < 0.0);
    }

    #[test]
    fn directions_are_unit_and_round_trip() {
        for face in 0..FACES {
            for &(s, t) in &[(0.3, -0.7), (-0.9, 0.2), (0.0, 0.0), (0.99, 0.99)] {
                let d = face_dir(face, s, t);
                assert!(close(dot(d, d), 1.0, 1e-5));
                let (f, s2, t2) = dir_face(d);
                assert_eq!((f, close(s, s2, 1e-4), close(t, t2, 1e-4)), (face, true, true));
            }
        }
    }

    #[test]
    fn shared_edges_give_the_same_direction() {
        // The four edges of every face: the neighbor across it, found by direction, lands on the
        // same direction at its own edge.
        for face in 0..FACES {
            for k in [-1.0f32, 1.0] {
                for u in [-0.6f32, 0.0, 0.8] {
                    for (s, t) in [(k, u), (u, k)] {
                        let d = face_dir(face, s, t);
                        // Nudge past the edge to find the neighbor.
                        let out = face_dir(face, s * 1.001, t * 1.001);
                        let (nf, ns, nt) = dir_face(out);
                        assert_ne!(nf, face);
                        let back = face_dir(nf, ns.clamp(-1.0, 1.0), nt.clamp(-1.0, 1.0));
                        assert!(angle(d, back) < 2e-3, "face {face} ({s}, {t}) vs {nf}");
                        assert!(ns.abs() > 0.99 || nt.abs() > 0.99);
                    }
                }
            }
        }
    }

    #[test]
    fn texel_lookup_inverts_texel_dir() {
        for face in 0..FACES {
            for &(x, y) in &[(0, 0), (255, 0), (17, 200), (255, 255), (128, 3)] {
                assert_eq!(dir_texel(texel_dir(face, 256, x, y), 256), (face, x, y));
            }
        }
    }

    #[test]
    fn texel_solid_angles_sum_to_four_pi() {
        for size in [8u32, 32, 256] {
            let one_face: f64 = (0..size).flat_map(|y| (0..size).map(move |x| texel_solid_angle(size, x, y))).sum();
            assert!((one_face * 6.0 - 4.0 * PI64).abs() < 1e-9, "size {size}");
        }
        // The middle texel is bigger than the corner's.
        assert!(texel_solid_angle(256, 128, 128) > texel_solid_angle(256, 0, 0));
        assert!(close(texel_solid_angle(256, 128, 128) as f32, (2.0f32 / 256.0).powi(2), 1e-7));
    }

    #[test]
    fn mip_table_matches_the_doc() {
        let sizes: Vec<u32> = (0..MIP_COUNT).map(mip_size).collect();
        assert_eq!(sizes, [256, 128, 64, 32, 16, 8]);
        let mib = |b: u64| b as f64 / (1024.0 * 1024.0);
        assert_eq!(mip_bytes(MapFormat::Rgba16Float, 0), 3 * 1024 * 1024);
        assert_eq!(mip_bytes(MapFormat::Rg11b10Ufloat, 0), 3 * 512 * 1024);
        assert!((mib(chain_bytes(MapFormat::Rgba16Float)) - 4.0).abs() < 0.01);
        assert!((mib(chain_bytes(MapFormat::Rg11b10Ufloat)) - 2.0).abs() < 0.01);
        // 128 texels a face: 0.75 MiB, 1.0 with mips.
        let small: u64 = (0..MIP_COUNT - 1).map(|l| 6 * u64::from(mip_size(l + 1)).pow(2) * 8).sum();
        assert!((mib(small) - 1.0).abs() < 0.01);
        assert_eq!(mip_size(99), 8);
    }

    #[test]
    fn mip_roughness_steps_by_a_fifth() {
        let r: Vec<f32> = (0..MIP_COUNT).map(mip_roughness).collect();
        for (got, want) in r.iter().zip([0.0, 0.2, 0.4, 0.6, 0.8, 1.0]) {
            assert!(close(*got, want, 1e-6));
        }
        assert!(close(ROUGHNESS_STEP * 5.0, 1.0, 1e-6));
        assert_eq!(lobe_width(0), 0.0);
        assert!(close(lobe_width(1), 0.04, 1e-6));
        assert!((1..MIP_COUNT).all(|l| lobe_width(l) > lobe_width(l - 1)));
        assert!(close(level_for_roughness(0.4), 2.0, 1e-5));
        assert_eq!(level_for_roughness(3.0), 5.0);
    }

    #[test]
    fn blur_to_level_is_monotonic_and_brackets() {
        let mut last = 0.0;
        for i in 0..=2000 {
            let l = level_for_blur(i as f32 * 0.001);
            assert!(l >= last && (0.0..=5.0).contains(&l));
            last = l;
        }
        assert_eq!(level_for_blur(0.0), 0.0);
        assert_eq!(level_for_blur(f32::NAN), 0.0);
        // Glossy and wet glass (`lobe_sigma` of roughness 0.02 and 0.01) read mip 0 alone.
        for blur in [crate::environment::lobe_sigma(0.02), crate::environment::lobe_sigma(0.01)] {
            assert_eq!(level_for_blur(blur), 0.0);
        }
        // Matte glass (roughness 0.35, 0.1575 rad) lands between the mips whose lobes bracket it.
        let matte = crate::environment::lobe_sigma(0.35);
        assert!(close(matte, 0.1575, 1e-6));
        let l = level_for_blur(matte);
        assert!(l > 1.0 && l < 2.0, "{l}");
        assert!(lobe_width(1) < matte && matte < lobe_width(2));
        // Mip 1's own width is the edge of mip 0 alone; each wider lobe's width is its level.
        assert_eq!(level_for_blur(lobe_width(1)), 0.0);
        for m in 2..MIP_COUNT {
            assert!(close(level_for_blur(lobe_width(m)), m as f32, 1e-4));
        }
        assert_eq!(level_for_blur(10.0), 5.0);
    }

    #[test]
    fn hammersley_covers_the_square() {
        assert_eq!(hammersley(0, 32), [0.0, 0.0]);
        assert_eq!(hammersley(1, 32)[1], 0.5);
        assert_eq!(hammersley(2, 32)[1], 0.25);
        let pts: Vec<[f32; 2]> = (0..32).map(|i| hammersley(i, 32)).collect();
        assert!(pts.iter().all(|p| (0.0..1.0).contains(&p[0]) && (0.0..1.0).contains(&p[1])));
        // One point in each 1/32 column and in each 1/32 row.
        for k in 0..32 {
            let col = pts.iter().filter(|p| (p[0] * 32.0) as usize == k).count();
            let row = pts.iter().filter(|p| (p[1] * 32.0) as usize == k).count();
            assert_eq!((col, row), (1, 1));
        }
    }

    #[test]
    fn ggx_samples_have_the_tables_lobe_width() {
        for m in 1..MIP_COUNT {
            let alpha = mip_alpha(m);
            let n = 1024;
            let mut angles: Vec<f32> = (0..n)
                .map(|i| {
                    let h = ggx_half_vector(hammersley(i, n), alpha);
                    assert!(close(dot(h, h), 1.0, 1e-4));
                    h[2].acos()
                })
                .collect();
            angles.sort_by(f32::total_cmp);
            let median = angles[n as usize / 2];
            // The median half-vector angle is alpha (atan: exact for the GGX distribution).
            assert!(close(median, alpha.atan(), 0.03 * alpha.atan()), "mip {m}: {median}");
        }
    }

    #[test]
    fn ggx_light_mirrors_the_view() {
        let h = ggx_half_vector([0.3, 0.6], 0.3);
        let l = ggx_light(h);
        assert!(close(dot(l, l), 1.0, 1e-5));
        assert!(close(angle(l, [0.0, 0.0, 1.0]), 2.0 * angle(h, [0.0, 0.0, 1.0]), 1e-4));
        // D integrates (against n·h) to 1 over the hemisphere.
        let alpha = 0.4f32;
        let steps = 20000;
        let mut total = 0.0f64;
        for i in 0..steps {
            let th = (i as f32 + 0.5) / steps as f32 * std::f32::consts::FRAC_PI_2;
            total += f64::from(ggx_d(th.cos(), alpha) * th.cos() * th.sin())
                * f64::from(std::f32::consts::FRAC_PI_2 / steps as f32)
                * 2.0
                * PI64;
        }
        assert!((total - 1.0).abs() < 1e-3, "{total}");
        assert!(close(ggx_light_pdf(1.0, alpha), ggx_d(1.0, alpha) / 4.0, 1e-6));
    }

    #[test]
    fn fis_reads_coarser_mips_for_rarer_samples() {
        // A dense sample (high pdf) reads a fine mip; a sparse one a coarse mip; never below 0.
        let fine = fis_level(1e6, 32, 256);
        let coarse = fis_level(0.05, 32, 256);
        assert_eq!(fine, 0.0);
        assert!(coarse > 3.0);
        assert!(fis_level(0.2, 32, 256) < fis_level(0.1, 32, 256));
        // A smaller source map has bigger texels: the same sample reads a finer mip of it.
        assert!(fis_level(0.1, 32, 64) < fis_level(0.1, 32, 256));
    }

    #[test]
    fn prefiltering_a_constant_map_returns_the_constant() {
        for rough in [0.0, 0.2, 0.6, 1.0] {
            for n in [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], normalize([1.0, 2.0, -0.5])] {
                let got = prefilter(n, rough, 256, |_, _| 2.5);
                assert!(close(got, 2.5, 1e-5), "rough {rough}: {got}");
            }
        }
    }

    #[test]
    fn prefiltering_a_bright_texel_spreads_it_over_the_lobe() {
        // One bright texel (nearest sampling of a 64-texel map, FIS off) on +z.
        let size = 64;
        let bright = dir_texel([0.0, 0.0, 1.0], size);
        let at = |n: [f32; 3], rough: f32| prefilter(n, rough, size, |d, _| if dir_texel(d, size) == bright { 1.0 } else { 0.0 });
        // Facing it, the texel is seen; the wider the lobe the smaller its share; away from it, none.
        assert!(at([0.0, 0.0, 1.0], 0.0) == 1.0);
        let (narrow, wide) = (at([0.0, 0.0, 1.0], 0.1), at([0.0, 0.0, 1.0], 0.5));
        assert!(narrow > wide, "{narrow} {wide}");
        assert_eq!(at([0.0, 0.0, -1.0], 0.5), 0.0);
        // A normal one lobe-width off (the lobe's reflection spans twice the half angle) sees less
        // than on axis.
        let off = normalize([0.3, 0.0, 1.0]);
        assert!(at(off, 0.5) <= at([0.0, 0.0, 1.0], 0.5) + 1e-6);
    }

    #[test]
    fn a_constant_radiance_projects_to_irradiance_pi_l() {
        let l = 0.8;
        let c = sh_project(16, |_, _, _| l);
        assert!(close(c[0], l * 0.282_095 * 4.0 * PI, 1e-3));
        assert!(c[1..].iter().all(|v| v.abs() < 1e-4));
        for n in [[0.0, 1.0, 0.0], [0.0, 0.0, -1.0], normalize([1.0, 1.0, 1.0])] {
            assert!(close(sh_irradiance(&c, n), PI * l, 1e-3), "{n:?}");
        }
        assert!(close(SH_BAND_FACTOR[1], 2.0 * PI / 3.0, 1e-6));
        assert!(close(SH_BAND_FACTOR[2], PI / 4.0, 1e-6));
    }

    #[test]
    fn a_cosine_lobe_has_the_expected_coefficients() {
        let size = 32;
        let c = sh_project(size, |f, x, y| texel_dir(f, size, x, y)[2].max(0.0));
        let want = [PI.sqrt() / 2.0, 0.0, (PI / 3.0).sqrt(), 0.0, 0.0, 0.0, (5.0 * PI).sqrt() / 8.0, 0.0, 0.0];
        for (i, (got, want)) in c.iter().zip(want).enumerate() {
            assert!(close(*got, want, 0.01), "coefficient {i}: {got} vs {want}");
        }
        // Irradiance of a lobe peaks facing it and is lower behind.
        assert!(sh_irradiance(&c, [0.0, 0.0, 1.0]) > sh_irradiance(&c, [0.0, 0.0, -1.0]));
    }

    #[test]
    fn sh_basis_is_orthonormal_over_the_sphere() {
        let size = 32;
        let mut gram = [[0.0f64; SH_COEFFS]; SH_COEFFS];
        for f in 0..FACES {
            for y in 0..size {
                for x in 0..size {
                    let (w, b) = (texel_solid_angle(size, x, y), sh_basis(texel_dir(f, size, x, y)));
                    for i in 0..SH_COEFFS {
                        for j in 0..SH_COEFFS {
                            gram[i][j] += w * f64::from(b[i]) * f64::from(b[j]);
                        }
                    }
                }
            }
        }
        for (i, row) in gram.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                let want = if i == j { 1.0 } else { 0.0 };
                assert!((v - want).abs() < 2e-3, "{i},{j}: {v}");
            }
        }
    }

    #[test]
    fn the_capture_key_follows_the_look_and_not_the_pose() {
        let base = Settings { name: "daylight".into(), time_of_day: Some(14.0), intensity: Some(1.0), ..Settings::default() };
        let key = |s: &Settings| CaptureKey::new(s, Quality::High);
        let k = key(&base);
        // Changes that invalidate the map.
        let changed = [
            Settings { name: "forest".into(), ..base.clone() },
            Settings { time_of_day: Some(15.0), ..base.clone() },
            Settings { weather: Some(Weather::Rain), ..base.clone() },
            Settings { intensity: Some(2.0), ..base.clone() },
        ];
        for s in &changed {
            assert_ne!(key(s), k, "{s:?}");
        }
        assert_ne!(CaptureKey::new(&base, Quality::Medium), k);
        // Changes that don't: heading, pose, motion time, screen and glass, and spelling.
        let same = [
            Settings { heading: Some(90.0), ..base.clone() },
            Settings { tilt: Some(30.0), roll: Some(90.0), ..base.clone() },
            Settings { paused: Some(true), motion_time: Some(12.0), ..base.clone() },
            Settings { brightness: Some(1.0), polarized: Some(true), ..base.clone() },
            Settings { name: " Daylight ".into(), ..base.clone() },
            Settings { weather: Some(Weather::Clear), ..base.clone() },
        ];
        for s in &same {
            assert_eq!(key(s), k, "{s:?}");
        }
        assert_eq!(key(&Settings { time_of_day: Some(-0.0), ..base.clone() }), key(&Settings { time_of_day: Some(0.0), ..base }));
    }
}
