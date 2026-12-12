//! CPU references for the scene's post-processing curves (#3003): exposure, the filmic tonemap,
//! the vignette, lift/gamma/gain, the bloom threshold, `.cube` 3D LUTs and subframe averaging in
//! linear light. The GPU passes in the desktop must agree with these; the unit tests here pin the
//! curves, and the desktop's headless snapshots pin the passes. Values are linear light, RGB
//! components in 0..=1 after the tonemap and above 1 before it.

/// The largest 3D LUT edge accepted: 33 is the project's size, 65 is the common maximum.
pub const LUT_MAX_SIZE: usize = 65;

/// Multiplies linear light by `2^stops`.
pub fn exposure(rgb: [f32; 3], stops: f32) -> [f32; 3] {
    let k = stops.exp2();
    rgb.map(|c| c * k)
}

/// The ACES filmic fit (Narkowicz): maps linear light from 0..∞ into 0..=1, 0 to 0.
pub fn aces(x: f32) -> f32 {
    let x = x.max(0.0);
    ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
}

/// [`aces`] on each component.
pub fn tonemap(rgb: [f32; 3]) -> [f32; 3] {
    rgb.map(aces)
}

/// The sRGB transfer, linear 0..=1 to encoded 0..=1.
pub fn srgb_encode(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// The inverse of [`srgb_encode`].
pub fn srgb_decode(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.040_45 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// The vignette's multiplier at `uv` (0..1 each way, the frame's center at 0.5): 1 at the center,
/// falling by `strength` (0 off, 1 black at the corners) with the square of the distance from it.
pub fn vignette(uv: [f32; 2], strength: f32) -> f32 {
    let (dx, dy) = (uv[0] - 0.5, uv[1] - 0.5);
    // Corner distance squared is 0.5, so r2 is 0 at the center and 1 at a corner.
    let r2 = (dx * dx + dy * dy) * 2.0;
    (1.0 - strength.clamp(0.0, 1.0) * r2).max(0.0)
}

/// Lift, gamma and gain, per channel: `gain * (c + lift * (1 - c))` raised to `1 / gamma`.
/// Neutral is lift 0, gamma 1, gain 1.
pub fn lift_gamma_gain(rgb: [f32; 3], lift: [f32; 3], gamma: [f32; 3], gain: [f32; 3]) -> [f32; 3] {
    let mut out = [0.0; 3];
    for i in 0..3 {
        let c = rgb[i].clamp(0.0, 1.0);
        let lifted = gain[i] * (c + lift[i] * (1.0 - c));
        out[i] = lifted.max(0.0).powf(1.0 / gamma[i].max(1e-3));
    }
    out
}

/// How much of a pixel's light the bloom takes: the part of its luminance above `threshold`, with a
/// soft `knee` (0 is a hard edge) so a highlight doesn't pop in. Returns the multiplier on its color.
pub fn bloom_weight(rgb: [f32; 3], threshold: f32, knee: f32) -> f32 {
    let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    if luma <= 0.0 {
        return 0.0;
    }
    let knee = knee.max(0.0);
    let soft = (luma - threshold + knee).clamp(0.0, 2.0 * knee);
    let soft = if knee > 0.0 { soft * soft / (4.0 * knee) } else { 0.0 };
    let over = (luma - threshold).max(soft);
    over / luma
}

/// The mean of subframes in linear light, for motion blur. `None` when there are none.
pub fn average_linear(frames: &[[f32; 3]]) -> Option<[f32; 3]> {
    if frames.is_empty() {
        return None;
    }
    let mut sum = [0.0; 3];
    for f in frames {
        for i in 0..3 {
            sum[i] += f[i];
        }
    }
    let n = frames.len() as f32;
    Some(sum.map(|c| c / n))
}

/// A 3D color lookup table from a `.cube` file: `size`³ entries, red varying fastest.
#[derive(Clone, Debug, PartialEq)]
pub struct Lut3d {
    size: usize,
    data: Vec<[f32; 3]>,
}

impl Lut3d {
    /// The identity LUT of edge `size` (at least 2).
    pub fn identity(size: usize) -> Lut3d {
        let size = size.clamp(2, LUT_MAX_SIZE);
        let step = 1.0 / (size - 1) as f32;
        let mut data = Vec::with_capacity(size * size * size);
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    data.push([r as f32 * step, g as f32 * step, b as f32 * step]);
                }
            }
        }
        Lut3d { size, data }
    }

    /// The edge length.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The entries, red fastest: what the GPU uploads as a 3D texture.
    pub fn data(&self) -> &[[f32; 3]] {
        &self.data
    }

    /// Reads `.cube` text: `LUT_3D_SIZE`, optional `DOMAIN_MIN`/`DOMAIN_MAX` (must be 0 and 1),
    /// `TITLE` and comments, then one `r g b` line per entry.
    pub fn parse_cube(text: &str) -> Result<Lut3d, String> {
        let mut size = None;
        let mut data: Vec<[f32; 3]> = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let at = |msg: &str| format!("line {}: {msg}", n + 1);
            let mut words = line.split_whitespace();
            let first = words.next().unwrap_or("");
            match first {
                "TITLE" => {}
                "LUT_1D_SIZE" => return Err(at("1D LUTs aren't supported")),
                "LUT_3D_SIZE" => {
                    let s: usize = words.next().and_then(|w| w.parse().ok()).ok_or_else(|| at("LUT_3D_SIZE needs a whole number"))?;
                    if !(2..=LUT_MAX_SIZE).contains(&s) {
                        return Err(at(&format!("LUT_3D_SIZE must be 2 to {LUT_MAX_SIZE}")));
                    }
                    size = Some(s);
                }
                "DOMAIN_MIN" | "DOMAIN_MAX" => {
                    let want = if first == "DOMAIN_MIN" { 0.0 } else { 1.0 };
                    let v: Vec<f32> = words.filter_map(|w| w.parse().ok()).collect();
                    if v.len() != 3 || v.iter().any(|&x| x != want) {
                        return Err(at(&format!("{first} must be {want} {want} {want}")));
                    }
                }
                _ => {
                    let v: Vec<f32> = std::iter::once(first)
                        .chain(words)
                        .map(|w| w.parse::<f32>())
                        .collect::<Result<_, _>>()
                        .map_err(|_| at("expected three numbers"))?;
                    if v.len() != 3 || v.iter().any(|x| !x.is_finite()) {
                        return Err(at("expected three finite numbers"));
                    }
                    data.push([v[0], v[1], v[2]]);
                }
            }
        }
        let size = size.ok_or("no LUT_3D_SIZE")?;
        if data.len() != size * size * size {
            return Err(format!("{} entries, LUT_3D_SIZE {size} needs {}", data.len(), size.pow(3)));
        }
        Ok(Lut3d { size, data })
    }

    /// The color for `rgb` (each clamped to 0..=1), trilinearly interpolated.
    pub fn sample(&self, rgb: [f32; 3]) -> [f32; 3] {
        let max = (self.size - 1) as f32;
        let mut lo = [0usize; 3];
        let mut t = [0.0f32; 3];
        for i in 0..3 {
            let x = rgb[i].clamp(0.0, 1.0) * max;
            let f = x.floor().min(max - 1.0);
            lo[i] = f as usize;
            t[i] = x - f;
        }
        let at = |r: usize, g: usize, b: usize| self.data[(b * self.size + g) * self.size + r];
        let mut out = [0.0; 3];
        for corner in 0..8 {
            let (dr, dg, db) = (corner & 1, (corner >> 1) & 1, (corner >> 2) & 1);
            let w = [dr, dg, db].iter().zip(&t).map(|(&d, &t)| if d == 1 { t } else { 1.0 - t }).product::<f32>();
            let c = at(lo[0] + dr, lo[1] + dg, lo[2] + db);
            for i in 0..3 {
                out[i] += w * c[i];
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn exposure_doubles_per_stop() {
        assert_eq!(exposure([0.25, 0.5, 1.0], 1.0), [0.5, 1.0, 2.0]);
        assert_eq!(exposure([0.5; 3], -1.0), [0.25; 3]);
        assert_eq!(exposure([0.5; 3], 0.0), [0.5; 3]);
    }

    #[test]
    fn aces_is_monotonic_bounded_and_keeps_black() {
        assert_eq!(aces(0.0), 0.0);
        assert_eq!(aces(-3.0), 0.0);
        let mut prev = 0.0;
        for i in 1..200 {
            let v = aces(i as f32 * 0.1);
            assert!(v >= prev && v <= 1.0);
            prev = v;
        }
        assert!(near(aces(1000.0), 1.0));
        // Mid grey 0.18 lands near 0.27 in linear light.
        assert!((aces(0.18) - 0.267).abs() < 0.01);
    }

    #[test]
    fn srgb_round_trips() {
        for i in 0..=20 {
            let c = i as f32 / 20.0;
            assert!(near(srgb_decode(srgb_encode(c)), c));
        }
        assert!(near(srgb_encode(0.5), 0.7354));
    }

    #[test]
    fn vignette_is_one_at_center_and_falls_to_corners() {
        assert_eq!(vignette([0.5, 0.5], 1.0), 1.0);
        assert!(near(vignette([0.0, 0.0], 1.0), 0.0));
        assert!(near(vignette([0.0, 1.0], 0.5), 0.5));
        assert_eq!(vignette([0.0, 0.0], 0.0), 1.0);
        assert!(vignette([0.2, 0.5], 0.8) > vignette([0.0, 0.5], 0.8));
    }

    #[test]
    fn lift_gamma_gain_neutral_is_identity() {
        let c = [0.1, 0.5, 0.9];
        let out = lift_gamma_gain(c, [0.0; 3], [1.0; 3], [1.0; 3]);
        for i in 0..3 {
            assert!(near(out[i], c[i]));
        }
    }

    #[test]
    fn lift_gamma_gain_moves_each_end() {
        let lifted = lift_gamma_gain([0.0; 3], [0.1; 3], [1.0; 3], [1.0; 3]);
        assert!(near(lifted[0], 0.1));
        let gained = lift_gamma_gain([1.0; 3], [0.0; 3], [1.0; 3], [0.5; 3]);
        assert!(near(gained[1], 0.5));
        let bright = lift_gamma_gain([0.25; 3], [0.0; 3], [2.0; 3], [1.0; 3]);
        assert!(near(bright[2], 0.5));
    }

    #[test]
    fn bloom_takes_only_light_above_the_threshold() {
        assert_eq!(bloom_weight([0.5; 3], 1.0, 0.0), 0.0);
        assert_eq!(bloom_weight([0.0; 3], 1.0, 0.5), 0.0);
        // Luma 4, threshold 1: three quarters of it.
        assert!(near(bloom_weight([4.0; 3], 1.0, 0.0), 0.75));
        // The knee lets light just under the threshold in, and never more than a hard edge's.
        let soft = bloom_weight([0.9; 3], 1.0, 0.5);
        assert!(soft > 0.0 && soft < 0.1);
        assert!(bloom_weight([4.0; 3], 1.0, 0.5) <= 1.0);
    }

    #[test]
    fn subframes_average_in_linear_light() {
        assert_eq!(average_linear(&[]), None);
        let m = average_linear(&[[1.0, 0.0, 0.0], [0.0, 0.0, 4.0]]).expect("parses");
        assert_eq!(m, [0.5, 0.0, 2.0]);
    }

    #[test]
    fn identity_lut_returns_its_input() {
        let lut = Lut3d::identity(33);
        assert_eq!(lut.size(), 33);
        assert_eq!(lut.data().len(), 33 * 33 * 33);
        for c in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.3, 0.6, 0.12], [0.99, 0.01, 0.5]] {
            let out = lut.sample(c);
            for i in 0..3 {
                assert!(near(out[i], c[i]), "{c:?} -> {out:?}");
            }
        }
    }

    #[test]
    fn cube_text_parses_and_samples() {
        let mut text = String::from("# made here\nTITLE \"swap\"\nLUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n");
        // Swap red and blue: the entry at (r, g, b) holds (b, g, r).
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    text.push_str(&format!("{b} {g} {r}\n"));
                }
            }
        }
        let lut = Lut3d::parse_cube(&text).expect("parses");
        assert_eq!(lut.sample([1.0, 0.0, 0.0]), [0.0, 0.0, 1.0]);
        let mid = lut.sample([0.25, 0.5, 0.75]);
        assert!(near(mid[0], 0.75) && near(mid[1], 0.5) && near(mid[2], 0.25));
    }

    #[test]
    fn cube_errors_say_what_is_wrong() {
        assert!(Lut3d::parse_cube("0 0 0\n").expect_err("rejected").contains("LUT_3D_SIZE"));
        assert!(Lut3d::parse_cube("LUT_3D_SIZE 2\n0 0 0\n").expect_err("rejected").contains("needs 8"));
        assert!(Lut3d::parse_cube("LUT_3D_SIZE 1\n").expect_err("rejected").contains("2 to"));
        assert!(Lut3d::parse_cube("LUT_1D_SIZE 4\n").expect_err("rejected").contains("1D"));
        assert!(Lut3d::parse_cube("LUT_3D_SIZE 2\nDOMAIN_MAX 2 2 2\n").expect_err("rejected").contains("DOMAIN_MAX"));
        assert!(Lut3d::parse_cube("LUT_3D_SIZE 2\n0 x 0\n").expect_err("rejected").contains("line 2"));
    }
}
