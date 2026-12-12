//! CIEDE2000 color difference (#3044): sRGB to linear light to XYZ (D65) to CIELAB, then the
//! CIEDE2000 formula of Sharma, Wu and Dalal (2005, "The CIEDE2000 color-difference formula:
//! implementation notes, supplementary test data, and mathematical observations"). Unlike the
//! YIQ distance of [`super::pixels`], it weighs hue and chroma the way an eye does, so a hue change
//! at constant brightness counts. A difference of about 1 is the smallest a person notices under
//! ideal conditions and about 2.3 is one just-noticeable difference.

/// CIELAB coordinates, D65 white.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lab {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

/// D65 reference white in XYZ (Y = 1).
const WHITE: [f64; 3] = [0.950_47, 1.0, 1.088_83];

fn linear(c: f64) -> f64 {
    let c = c / 255.0;
    if c <= 0.040_45 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn lab_f(t: f64) -> f64 {
    const D: f64 = 6.0 / 29.0;
    if t > D * D * D { t.cbrt() } else { t / (3.0 * D * D) + 4.0 / 29.0 }
}

/// An sRGB color (0-255 per channel) in CIELAB.
pub fn lab(rgb: [f64; 3]) -> Lab {
    let [r, g, b] = rgb.map(linear);
    let x = 0.412_456_4 * r + 0.357_576_1 * g + 0.180_437_5 * b;
    let y = 0.212_672_9 * r + 0.715_152_2 * g + 0.072_175_0 * b;
    let z = 0.019_333_9 * r + 0.119_192_0 * g + 0.950_304_1 * b;
    let (fx, fy, fz) = (lab_f(x / WHITE[0]), lab_f(y / WHITE[1]), lab_f(z / WHITE[2]));
    Lab { l: 116.0 * fy - 16.0, a: 500.0 * (fx - fy), b: 200.0 * (fy - fz) }
}

/// The hue angle in degrees, 0 to 360, and 0 for a color with neither component.
fn hue(b: f64, a: f64) -> f64 {
    if a == 0.0 && b == 0.0 {
        return 0.0;
    }
    let h = b.atan2(a).to_degrees();
    if h < 0.0 { h + 360.0 } else { h }
}

/// The CIEDE2000 difference of two colors (parametric factors all 1): 0 for the same color, about
/// 100 for black against white.
pub fn ciede2000(x: Lab, y: Lab) -> f64 {
    let pow7 = |v: f64| v.powi(7);
    let (c1, c2) = (x.a.hypot(x.b), y.a.hypot(y.b));
    let cbar = (c1 + c2) / 2.0;
    let g = 0.5 * (1.0 - (pow7(cbar) / (pow7(cbar) + pow7(25.0))).sqrt());
    let (a1, a2) = ((1.0 + g) * x.a, (1.0 + g) * y.a);
    let (cp1, cp2) = (a1.hypot(x.b), a2.hypot(y.b));
    let (h1, h2) = (hue(x.b, a1), hue(y.b, a2));

    let dl = y.l - x.l;
    let dc = cp2 - cp1;
    let chroma_zero = cp1 * cp2 == 0.0;
    let dh = if chroma_zero {
        0.0
    } else {
        let d = h2 - h1;
        if d.abs() <= 180.0 {
            d
        } else if d > 180.0 {
            d - 360.0
        } else {
            d + 360.0
        }
    };
    let big_dh = 2.0 * (cp1 * cp2).sqrt() * (dh.to_radians() / 2.0).sin();

    let lbar = (x.l + y.l) / 2.0;
    let cpbar = (cp1 + cp2) / 2.0;
    let hbar = if chroma_zero {
        h1 + h2
    } else if (h1 - h2).abs() <= 180.0 {
        (h1 + h2) / 2.0
    } else if h1 + h2 < 360.0 {
        (h1 + h2 + 360.0) / 2.0
    } else {
        (h1 + h2 - 360.0) / 2.0
    };
    let t = 1.0 - 0.17 * (hbar - 30.0).to_radians().cos()
        + 0.24 * (2.0 * hbar).to_radians().cos()
        + 0.32 * (3.0 * hbar + 6.0).to_radians().cos()
        - 0.20 * (4.0 * hbar - 63.0).to_radians().cos();
    let d_theta = 30.0 * (-((hbar - 275.0) / 25.0).powi(2)).exp();
    let rc = 2.0 * (pow7(cpbar) / (pow7(cpbar) + pow7(25.0))).sqrt();
    let sl = 1.0 + 0.015 * (lbar - 50.0).powi(2) / (20.0 + (lbar - 50.0).powi(2)).sqrt();
    let sc = 1.0 + 0.045 * cpbar;
    let sh = 1.0 + 0.015 * cpbar * t;
    let rt = -(2.0 * d_theta).to_radians().sin() * rc;
    let (tl, tc, th) = (dl / sl, dc / sc, big_dh / sh);
    (tl * tl + tc * tc + th * th + rt * tc * th).sqrt()
}

/// The CIEDE2000 difference of two sRGB colors (0-255 per channel).
pub fn between(a: [f64; 3], b: [f64; 3]) -> f64 {
    ciede2000(lab(a), lab(b))
}

#[cfg(test)]
mod tests;
