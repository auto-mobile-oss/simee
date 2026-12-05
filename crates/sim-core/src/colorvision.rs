//! Color-vision simulation (#675): how a frame looks to a viewer with a color-vision deficiency
//! or low acuity, computed on the host so it is the same for iOS and Android and never touches the
//! device. Pure logic over RGBA frames; the desktop's overlay and `screenshot {simulate}` both use it.
//!
//! The dichromacy modes use the matrices of Machado, Oliveira and Fernandes, "A Physiologically-based
//! Model for Simulation of Color Vision Deficiency" (IEEE TVCG 15(6), 2009), severity 1.0, applied to
//! linear RGB (sRGB decoded, 3x3, re-encoded, clamped). The paper tabulates a matrix per 0.1 of
//! severity; this module has only the severity 1.0 ones and takes a lesser severity as a straight
//! blend from the identity (`(1 - s) I + s M`), which is the approximation most implementations use
//! and is exact at 0 and 1. Achromatopsia is BT.709 relative luminance, also blended by severity.
//! Blur (low acuity) is a separable Gaussian whose sigma is `severity` percent of the shorter side.
//! Alpha is left alone.

use crate::frame::Frame;

/// What to simulate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Protanopia,
    Deuteranopia,
    Tritanopia,
    Achromatopsia,
    Blur,
}

/// A mode and how strongly, 0 (the frame as it is) to 1 (full).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Simulation {
    pub mode: Mode,
    pub severity: f32,
}

type Matrix = [[f32; 3]; 3];

const IDENTITY: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
const PROTAN: Matrix = [[0.152286, 1.052583, -0.204868], [0.114503, 0.786281, 0.099216], [-0.003882, -0.048116, 1.051998]];
const DEUTAN: Matrix = [[0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.011820, 0.042940, 0.968881]];
const TRITAN: Matrix = [[1.255528, -0.076749, -0.178779], [-0.078411, 0.930809, 0.147602], [0.004733, 0.691367, 0.303900]];
/// Every row is BT.709 luminance: all three channels become Y.
const LUMA: Matrix = [[0.2126, 0.7152, 0.0722]; 3];

/// Default severity when a caller gives none.
pub const DEFAULT_SEVERITY: f32 = 1.0;

impl Mode {
    pub const ALL: [Mode; 5] = [Mode::Protanopia, Mode::Deuteranopia, Mode::Tritanopia, Mode::Achromatopsia, Mode::Blur];

    pub fn parse(name: &str) -> Result<Mode, String> {
        Mode::ALL.into_iter().find(|m| m.name() == name).ok_or_else(|| {
            let names: Vec<_> = Mode::ALL.iter().map(|m| m.name()).collect();
            format!("unknown `simulate` mode `{name}` (one of {})", names.join(", "))
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Protanopia => "protanopia",
            Mode::Deuteranopia => "deuteranopia",
            Mode::Tritanopia => "tritanopia",
            Mode::Achromatopsia => "achromatopsia",
            Mode::Blur => "blur",
        }
    }

    /// The full-severity matrix, none for blur.
    fn matrix(self) -> Option<Matrix> {
        match self {
            Mode::Protanopia => Some(PROTAN),
            Mode::Deuteranopia => Some(DEUTAN),
            Mode::Tritanopia => Some(TRITAN),
            Mode::Achromatopsia => Some(LUMA),
            Mode::Blur => None,
        }
    }
}

impl Simulation {
    /// A simulation checked: `severity` must be in [0, 1] (default 1).
    pub fn new(mode: Mode, severity: Option<f64>) -> Result<Simulation, String> {
        let s = severity.unwrap_or(f64::from(DEFAULT_SEVERITY));
        if !(0.0..=1.0).contains(&s) {
            return Err(format!("`severity` must be between 0 and 1, not {s}"));
        }
        Ok(Simulation { mode, severity: s as f32 })
    }

    /// True when applying it changes nothing.
    pub fn is_identity(&self) -> bool {
        self.severity <= 0.0
    }

    /// The matrix at this severity (blend from the identity), none for blur.
    pub fn matrix(&self) -> Option<Matrix> {
        let m = self.mode.matrix()?;
        let s = self.severity;
        let mut out = IDENTITY;
        for (o_row, (m_row, i_row)) in out.iter_mut().zip(m.iter().zip(IDENTITY.iter())) {
            for (o, (a, b)) in o_row.iter_mut().zip(m_row.iter().zip(i_row.iter())) {
                *o = (1.0 - s) * b + s * a;
            }
        }
        Some(out)
    }

    /// `rgba` as this viewer sees it, in place.
    pub fn apply(&self, width: u32, height: u32, rgba: &mut [u8]) {
        if self.is_identity() {
            return;
        }
        match self.matrix() {
            Some(m) => apply_matrix(&m, rgba),
            None => blur(width as usize, height as usize, rgba, f64::from(self.severity) * f64::from(width.min(height)) / 100.0),
        }
    }

    /// A copy of `frame` as this viewer sees it.
    pub fn frame(&self, frame: &Frame) -> Frame {
        let mut out = frame.clone();
        self.apply(out.width, out.height, &mut out.rgba);
        out
    }

    /// One color as this viewer sees it (blur leaves a single color alone).
    pub fn color(&self, rgb: [u8; 3]) -> [u8; 3] {
        let mut px = [rgb[0], rgb[1], rgb[2], 255];
        self.apply(1, 1, &mut px);
        [px[0], px[1], px[2]]
    }
}

/// sRGB byte to linear light.
fn decode_table() -> [f32; 256] {
    let mut t = [0.0; 256];
    for (i, v) in t.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        *v = if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
    }
    t
}

const ENCODE_STEPS: usize = 4096;

/// Linear light in [0, 1] (sampled at `ENCODE_STEPS`) to an sRGB byte.
fn encode_table() -> Vec<u8> {
    (0..=ENCODE_STEPS)
        .map(|i| {
            let l = i as f32 / ENCODE_STEPS as f32;
            let c = if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
            (c * 255.0 + 0.5).clamp(0.0, 255.0) as u8
        })
        .collect()
}

fn apply_matrix(m: &Matrix, rgba: &mut [u8]) {
    let (dec, enc) = (decode_table(), encode_table());
    let out = |l: f32| enc[(l.clamp(0.0, 1.0) * ENCODE_STEPS as f32 + 0.5) as usize];
    // Flat colors are most of a UI: remember the last pixel's answer.
    let mut last = ([0u8; 3], [0u8; 3]);
    let mut primed = false;
    for px in rgba.as_chunks_mut::<4>().0 {
        let rgb = [px[0], px[1], px[2]];
        if !(primed && last.0 == rgb) {
            let (r, g, b) = (dec[rgb[0] as usize], dec[rgb[1] as usize], dec[rgb[2] as usize]);
            let row = |k: usize| out(m[k][0] * r + m[k][1] * g + m[k][2] * b);
            last = (rgb, [row(0), row(1), row(2)]);
            primed = true;
        }
        px[..3].copy_from_slice(&last.1);
    }
}

/// A separable Gaussian blur of `sigma` pixels, edges clamped; each channel in sRGB space.
fn blur(w: usize, h: usize, rgba: &mut [u8], sigma: f64) {
    if sigma < 0.3 || w == 0 || h == 0 {
        return;
    }
    let radius = (sigma * 3.0).ceil() as isize;
    let mut kernel: Vec<f32> = (-radius..=radius).map(|i| (-((i * i) as f64) / (2.0 * sigma * sigma)).exp() as f32).collect();
    let sum: f32 = kernel.iter().sum();
    kernel.iter_mut().for_each(|k| *k /= sum);
    let mut tmp = vec![0f32; rgba.len()];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0f32; 3];
            for (k, wt) in kernel.iter().enumerate() {
                let sx = (x as isize + k as isize - radius).clamp(0, w as isize - 1) as usize;
                let i = (y * w + sx) * 4;
                for c in 0..3 {
                    acc[c] += wt * f32::from(rgba[i + c]);
                }
            }
            let o = (y * w + x) * 4;
            tmp[o..o + 3].copy_from_slice(&acc);
        }
    }
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0f32; 3];
            for (k, wt) in kernel.iter().enumerate() {
                let sy = (y as isize + k as isize - radius).clamp(0, h as isize - 1) as usize;
                let i = (sy * w + x) * 4;
                for c in 0..3 {
                    acc[c] += wt * tmp[i + c];
                }
            }
            let o = (y * w + x) * 4;
            for c in 0..3 {
                rgba[o + c] = (acc[c] + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contrast::contrast_ratio;

    fn sim(mode: Mode, s: f64) -> Simulation {
        Simulation::new(mode, Some(s)).expect("severity")
    }

    #[test]
    fn severity_zero_and_black_white_are_unchanged() {
        for mode in Mode::ALL {
            assert_eq!(sim(mode, 0.0).color([200, 30, 90]), [200, 30, 90], "{mode:?}");
        }
        for mode in [Mode::Protanopia, Mode::Deuteranopia, Mode::Achromatopsia] {
            assert_eq!(sim(mode, 1.0).color([0, 0, 0]), [0, 0, 0], "{mode:?}");
            // Rows of these matrices sum to 1 (up to rounding in the published digits).
            let white = sim(mode, 1.0).color([255, 255, 255]);
            assert!(white.iter().all(|&c| c >= 254), "{mode:?} {white:?}");
        }
    }

    /// Pure red, green and blue through the published severity 1.0 matrices, computed independently (a
    /// script over the same matrices) in linear light: the first column of the matrix is what red becomes, and so on.
    #[test]
    fn primaries_follow_the_published_matrices() {
        // Deuteranopia, red (1,0,0) -> linear (0.367322, 0.280085, -0.011820) -> sRGB (163, 144, 0).
        assert_eq!(sim(Mode::Deuteranopia, 1.0).color([255, 0, 0]), [163, 144, 0]);
        // Deuteranopia, green -> linear (0.860646, 0.672501, 0.042940) -> (239, 214, 58).
        assert_eq!(sim(Mode::Deuteranopia, 1.0).color([0, 255, 0]), [239, 214, 58]);
        // Protanopia, red -> linear (0.152286, 0.114503, -0.003882) -> (109, 95, 0).
        assert_eq!(sim(Mode::Protanopia, 1.0).color([255, 0, 0]), [109, 95, 0]);
        // Tritanopia, blue -> linear (-0.178779, 0.147602, 0.303900) -> clamp (0, 107, 150).
        assert_eq!(sim(Mode::Tritanopia, 1.0).color([0, 0, 255]), [0, 107, 150]);
    }

    #[test]
    fn achromatopsia_is_bt709_luminance() {
        // Green's linear luminance 0.7152 -> sRGB 220.
        assert_eq!(sim(Mode::Achromatopsia, 1.0).color([0, 255, 0]), [220, 220, 220]);
        let half = sim(Mode::Achromatopsia, 0.5).color([255, 0, 0]);
        assert!(half[0] > half[1] && half[1] == half[2], "{half:?}");
    }

    #[test]
    fn severity_blends_from_the_identity() {
        let m = sim(Mode::Deuteranopia, 0.5).matrix().expect("matrix");
        assert!((m[0][0] - (0.5 + 0.5 * 0.367322)).abs() < 1e-6 && (m[0][1] - 0.5 * 0.860646).abs() < 1e-6);
        assert_eq!(sim(Mode::Blur, 1.0).matrix(), None);
    }

    /// The UI colors an a11y check cares about: a red and a green status of nearly the same
    /// luminance, told apart by hue alone, are close to one color for a deuteranope.
    #[test]
    fn red_and_green_status_collapse_in_deuteranopia() {
        let (red, green) = ([255u8, 56, 60], [52u8, 199, 89]);
        let d = sim(Mode::Deuteranopia, 1.0);
        let dist = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).map(|(x, y)| (i32::from(*x) - i32::from(y)).abs()).max().unwrap_or(0);
        assert!(dist(d.color(red), d.color(green)) < dist(red, green) / 2, "{:?} {:?}", d.color(red), d.color(green));
        assert!(contrast_ratio(d.color(red), d.color(green)) < 1.5);
    }

    #[test]
    fn a_frame_is_converted_keeping_alpha_and_size() {
        let f = Frame { width: 2, height: 1, rgba: vec![255, 0, 0, 255, 0, 255, 0, 128] };
        let out = sim(Mode::Deuteranopia, 1.0).frame(&f);
        assert_eq!(out.rgba, vec![163, 144, 0, 255, 239, 214, 58, 128]);
        assert_eq!((out.width, out.height), (2, 1));
    }

    #[test]
    fn blur_spreads_an_edge_and_keeps_flat_areas() {
        // 300 px wide, 200 tall: sigma = 1% of the short side = 2 px.
        let mut rgba = Vec::new();
        for _ in 0..200 {
            for x in 0..300 {
                let v = if x < 150 { 0 } else { 255 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let f = Frame { width: 300, height: 200, rgba };
        let out = Simulation::new(Mode::Blur, Some(1.0)).expect("sev").frame(&f);
        let at = |x: usize| out.rgba[x * 4];
        assert!(at(149) > 0 && at(149) < 128 && at(150) > 128 && at(150) < 255, "{} {}", at(149), at(150));
        assert_eq!((at(0), at(299)), (0, 255));
    }

    #[test]
    fn modes_parse_and_severity_is_checked() {
        for m in Mode::ALL {
            assert_eq!(Mode::parse(m.name()), Ok(m));
        }
        assert!(Mode::parse("tetartanopia").expect_err("unknown").contains("deuteranopia"));
        assert!(Simulation::new(Mode::Blur, Some(1.5)).is_err() && Simulation::new(Mode::Blur, Some(-0.1)).is_err());
        assert_eq!(Simulation::new(Mode::Blur, None).map(|s| s.severity), Ok(1.0));
    }
}
