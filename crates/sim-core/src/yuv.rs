//! BGRA camera frames to the layouts a camera HAL asks for, named by V4L2 fourcc as the goldfish
//! camera protocol names them: NV21, NV12, YV12, YU12 (I420) and RGB32; and 4:2:0 planes already in
//! the HAL's color repacked into those layouts with no arithmetic ([`from_planes`]).
//!
//! YUV is BT.601 limited range (Y 16..=235, chroma 16..=240), as the stock emulator's converters
//! produce it. Chroma is the average of each 2x2 block (odd edges repeat the last row or column).
//! Planes are tightly packed: chroma rows are `(width + 1) / 2` samples.

/// A frame layout from the guest's `pix=` parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraFormat {
    /// Y plane, then interleaved V,U (`V4L2_PIX_FMT_NV21`, Android's default camera format).
    Nv21,
    /// Y plane, then interleaved U,V (`V4L2_PIX_FMT_NV12`).
    Nv12,
    /// Y plane, V plane, U plane (`V4L2_PIX_FMT_YVU420`).
    Yv12,
    /// Y plane, U plane, V plane (`V4L2_PIX_FMT_YUV420`, I420).
    Yu12,
    /// `V4L2_PIX_FMT_RGB32` as the goldfish HAL reads it: R, G, B, A bytes (its RGBA_8888 buffers).
    Rgb32,
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

impl CameraFormat {
    pub const ALL: [CameraFormat; 5] = [Self::Nv21, Self::Nv12, Self::Yv12, Self::Yu12, Self::Rgb32];

    /// The V4L2 fourcc, as the protocol sends it (a decimal `u32`).
    pub const fn fourcc(self) -> u32 {
        match self {
            Self::Nv21 => fourcc(b"NV21"),
            Self::Nv12 => fourcc(b"NV12"),
            Self::Yv12 => fourcc(b"YV12"),
            Self::Yu12 => fourcc(b"YU12"),
            Self::Rgb32 => fourcc(b"RGB4"),
        }
    }

    pub fn from_fourcc(code: u32) -> Option<CameraFormat> {
        Self::ALL.into_iter().find(|f| f.fourcc() == code)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Nv21 => "NV21",
            Self::Nv12 => "NV12",
            Self::Yv12 => "YV12",
            Self::Yu12 => "YU12",
            Self::Rgb32 => "RGB32",
        }
    }

    /// Bytes in one `width` x `height` frame.
    pub const fn frame_size(self, width: usize, height: usize) -> usize {
        match self {
            Self::Rgb32 => width * height * 4,
            _ => width * height + 2 * width.div_ceil(2) * height.div_ceil(2),
        }
    }
}

/// BT.601 limited-range luma of one pixel.
fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

/// BT.601 limited-range (U, V) of one pixel (or of a block's mean).
fn chroma(r: i32, g: i32, b: i32) -> (u8, u8) {
    let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
    let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
    (u.clamp(0, 255) as u8, v.clamp(0, 255) as u8)
}

/// Converts tightly packed BGRA (`width * 4` bytes per row) into `out`, which must be exactly
/// [`CameraFormat::frame_size`] bytes. False (and `out` untouched) when a size doesn't match.
pub fn from_bgra(bgra: &[u8], width: usize, height: usize, format: CameraFormat, out: &mut [u8]) -> bool {
    if width == 0 || height == 0 || bgra.len() != width * height * 4 || out.len() != format.frame_size(width, height) {
        return false;
    }
    let (pixels, _) = bgra.as_chunks::<4>();
    if format == CameraFormat::Rgb32 {
        for (d, &[b, g, r, _]) in out.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
            *d = [r, g, b, 255];
        }
        return true;
    }
    let (y_plane, uv) = out.split_at_mut(width * height);
    for (d, &[b, g, r, _]) in y_plane.iter_mut().zip(pixels) {
        *d = luma(i32::from(r), i32::from(g), i32::from(b));
    }
    let cw = width.div_ceil(2);
    let plane = cw * height.div_ceil(2);
    // An odd width's rows with their last pixel repeated, so every row below is whole pairs.
    let mut padded = if width.is_multiple_of(2) { Vec::new() } else { vec![0; cw * 16] };
    for (cy, pair) in bgra.chunks(width * 8).enumerate() {
        // An odd height's last row stands for both.
        let (top, bottom) = pair.split_at(width * 4);
        let bottom = if bottom.is_empty() { top } else { bottom };
        let (top, bottom) = if padded.is_empty() {
            (top, bottom)
        } else {
            for (wide, row) in padded.chunks_exact_mut(cw * 8).zip([top, bottom]) {
                wide[..width * 4].copy_from_slice(row);
                wide[width * 4..].copy_from_slice(&row[(width - 1) * 4..]);
            }
            padded.split_at(cw * 8)
        };
        match format {
            CameraFormat::Nv21 => chroma_row(top, bottom, uv[cy * cw * 2..][..cw * 2].as_chunks_mut().0.iter_mut().map(|[v, u]| (u, v))),
            CameraFormat::Nv12 => chroma_row(top, bottom, uv[cy * cw * 2..][..cw * 2].as_chunks_mut().0.iter_mut().map(|[u, v]| (u, v))),
            CameraFormat::Yv12 | CameraFormat::Yu12 => {
                let (first, second) = uv.split_at_mut(plane);
                let (first, second) = (first[cy * cw..][..cw].iter_mut(), second[cy * cw..][..cw].iter_mut());
                if format == CameraFormat::Yu12 {
                    chroma_row(top, bottom, first.zip(second));
                } else {
                    chroma_row(top, bottom, second.zip(first));
                }
            }
            CameraFormat::Rgb32 => unreachable!("handled above"),
        }
    }
    true
}

/// One row of (U, V) samples from two rows of BGRA with an even number of pixels: a loop of its own
/// for each layout, with no lookup or choice per sample, so the compiler vectorizes it (#5155).
fn chroma_row<'a>(top: &[u8], bottom: &[u8], out: impl Iterator<Item = (&'a mut u8, &'a mut u8)>) {
    for ((p, q), (u, v)) in top.as_chunks::<8>().0.iter().zip(bottom.as_chunks::<8>().0).zip(out) {
        let mean = |c: usize| (i32::from(p[c]) + i32::from(p[c + 4]) + i32::from(q[c]) + i32::from(q[c + 4]) + 2) >> 2;
        (*u, *v) = chroma(mean(2), mean(1), mean(0));
    }
}

/// A converted copy: [`from_bgra`] into a new buffer, or `None` when the sizes don't match.
pub fn convert(bgra: &[u8], width: usize, height: usize, format: CameraFormat) -> Option<Vec<u8>> {
    let mut out = vec![0; format.frame_size(width, height)];
    from_bgra(bgra, width, height, format, &mut out).then_some(out)
}

/// A tight 4:2:0 picture's planes (chroma rows `(width + 1) / 2` samples): NV12's Y and
/// interleaved U,V, or I420's Y, U and V.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Planes<'a> {
    Nv12 { y: &'a [u8], uv: &'a [u8] },
    I420 { y: &'a [u8], u: &'a [u8], v: &'a [u8] },
}

/// Repacks a BT.601 limited-range 4:2:0 picture into `out` as `format` (any but
/// [`CameraFormat::Rgb32`]), copying planes and reordering chroma: no color arithmetic. False
/// (and `out` untouched) when a plane or `out` isn't the size `width` x `height` needs, or for
/// RGB32, which only [`from_bgra`] makes.
pub fn from_planes(planes: Planes<'_>, width: usize, height: usize, format: CameraFormat, out: &mut [u8]) -> bool {
    let (luma, plane) = (width * height, width.div_ceil(2) * height.div_ceil(2));
    let ok = match planes {
        Planes::Nv12 { y, uv } => y.len() == luma && uv.len() == 2 * plane,
        Planes::I420 { y, u, v } => y.len() == luma && u.len() == plane && v.len() == plane,
    };
    if !ok || width == 0 || height == 0 || format == CameraFormat::Rgb32 || out.len() != format.frame_size(width, height) {
        return false;
    }
    let (y_out, c_out) = out.split_at_mut(luma);
    let y = match planes {
        Planes::Nv12 { y, .. } | Planes::I420 { y, .. } => y,
    };
    y_out.copy_from_slice(y);
    match (format, planes) {
        (CameraFormat::Nv12, Planes::Nv12 { uv, .. }) => c_out.copy_from_slice(uv),
        (CameraFormat::Yu12, Planes::I420 { u, v, .. }) => {
            c_out[..plane].copy_from_slice(u);
            c_out[plane..].copy_from_slice(v);
        }
        (CameraFormat::Yv12, Planes::I420 { u, v, .. }) => {
            c_out[..plane].copy_from_slice(v);
            c_out[plane..].copy_from_slice(u);
        }
        _ => {
            for i in 0..plane {
                // The source's (U, V) of chroma sample `i`.
                let (u, v) = match planes {
                    Planes::Nv12 { uv, .. } => (uv[2 * i], uv[2 * i + 1]),
                    Planes::I420 { u, v, .. } => (u[i], v[i]),
                };
                match format {
                    CameraFormat::Nv21 => (c_out[2 * i], c_out[2 * i + 1]) = (v, u),
                    CameraFormat::Nv12 => (c_out[2 * i], c_out[2 * i + 1]) = (u, v),
                    CameraFormat::Yv12 => (c_out[i], c_out[plane + i]) = (v, u),
                    CameraFormat::Yu12 => (c_out[i], c_out[plane + i]) = (u, v),
                    CameraFormat::Rgb32 => unreachable!("refused above"),
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planes_repack_into_every_yuv_layout_as_the_bgra_path_would() {
        // A 3x3 picture (odd sides: two chroma samples each way), from BGRA through NV12 and I420.
        let bgra: Vec<u8> = (0..9u8).flat_map(|i| [20 * i, 255 - 20 * i, 10 * i, 255]).collect();
        let (nv12, i420) =
            (convert(&bgra, 3, 3, CameraFormat::Nv12).unwrap_or_default(), convert(&bgra, 3, 3, CameraFormat::Yu12).unwrap_or_default());
        let (y, uv) = nv12.split_at(9);
        let (_, uv420) = i420.split_at(9);
        let (u, v) = uv420.split_at(4);
        for planes in [Planes::Nv12 { y, uv }, Planes::I420 { y, u, v }] {
            for format in [CameraFormat::Nv21, CameraFormat::Nv12, CameraFormat::Yv12, CameraFormat::Yu12] {
                let mut out = vec![0; format.frame_size(3, 3)];
                assert!(from_planes(planes, 3, 3, format, &mut out), "{planes:?} to {format:?}");
                assert_eq!(Some(out), convert(&bgra, 3, 3, format), "{planes:?} to {format:?}");
            }
            let mut rgb = vec![0; CameraFormat::Rgb32.frame_size(3, 3)];
            assert!(!from_planes(planes, 3, 3, CameraFormat::Rgb32, &mut rgb), "RGB32 needs the color conversion");
            let mut short = vec![0; CameraFormat::Nv21.frame_size(3, 3) - 1];
            assert!(!from_planes(planes, 3, 3, CameraFormat::Nv21, &mut short));
            let mut out = vec![0; CameraFormat::Nv21.frame_size(4, 3)];
            assert!(!from_planes(planes, 4, 3, CameraFormat::Nv21, &mut out), "planes of another size");
        }
    }

    #[test]
    fn every_sample_is_its_blocks_mean_at_odd_and_even_sizes() {
        for (w, h) in [(1usize, 1usize), (2, 2), (3, 5), (6, 3), (7, 4), (33, 18), (64, 31), (130, 6)] {
            let bgra: Vec<u8> = (0..w * h * 4).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            // Each sample by itself, straight from the module's description.
            let samples: Vec<(u8, u8)> = (0..cw * ch)
                .map(|i| {
                    let mean = |c: usize| {
                        let at = |dx: usize, dy: usize| {
                            let (x, y) = ((i % cw * 2 + dx).min(w - 1), (i / cw * 2 + dy).min(h - 1));
                            i32::from(bgra[(y * w + x) * 4 + c])
                        };
                        (at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4
                    };
                    chroma(mean(2), mean(1), mean(0))
                })
                .collect();
            let (us, vs): (Vec<u8>, Vec<u8>) = samples.iter().copied().unzip();
            for (format, want) in [
                (CameraFormat::Nv12, samples.iter().flat_map(|&(u, v)| [u, v]).collect()),
                (CameraFormat::Nv21, samples.iter().flat_map(|&(u, v)| [v, u]).collect()),
                (CameraFormat::Yu12, [us.clone(), vs.clone()].concat()),
                (CameraFormat::Yv12, [vs.clone(), us.clone()].concat()),
            ] {
                let got = convert(&bgra, w, h, format).expect("sizes match");
                assert_eq!(got[w * h..], want, "{w}x{h} {format:?}");
            }
        }
    }

    fn solid(width: usize, height: usize, [r, g, b]: [u8; 3]) -> Vec<u8> {
        [b, g, r, 255].repeat(width * height)
    }

    #[test]
    fn fourccs_match_v4l2() {
        // The decimal values a guest sends in `pix=`.
        assert_eq!(CameraFormat::Nv21.fourcc(), 825_382_478);
        assert_eq!(CameraFormat::Yv12.fourcc(), 842_094_169);
        assert_eq!(CameraFormat::Yu12.fourcc(), 842_093_913);
        assert_eq!(CameraFormat::Nv12.fourcc(), 842_094_158);
        assert_eq!(CameraFormat::Rgb32.fourcc(), 876_758_866);
        for f in CameraFormat::ALL {
            assert_eq!(CameraFormat::from_fourcc(f.fourcc()), Some(f));
        }
        assert_eq!(CameraFormat::from_fourcc(0x5659_5559), None, "YUYV isn't offered");
    }

    #[test]
    fn frame_sizes() {
        assert_eq!(CameraFormat::Nv21.frame_size(640, 480), 640 * 480 * 3 / 2);
        assert_eq!(CameraFormat::Yv12.frame_size(3, 3), 9 + 2 * 4);
        assert_eq!(CameraFormat::Rgb32.frame_size(640, 480), 640 * 480 * 4);
    }

    #[test]
    fn primaries_in_bt601_limited_range() {
        // (rgb, y, u, v) as BT.601 limited range gives them.
        for (rgb, y, u, v) in [
            ([0, 0, 0], 16, 128, 128),
            ([255, 255, 255], 235, 128, 128),
            ([255, 0, 0], 82, 90, 240),
            ([0, 255, 0], 144, 54, 34),
            ([0, 0, 255], 41, 240, 110),
        ] {
            let nv21 = convert(&solid(2, 2, rgb), 2, 2, CameraFormat::Nv21).expect("nv21");
            assert_eq!(nv21, [y, y, y, y, v, u], "{rgb:?}");
            let nv12 = convert(&solid(2, 2, rgb), 2, 2, CameraFormat::Nv12).expect("nv12");
            assert_eq!(nv12, [y, y, y, y, u, v], "{rgb:?}");
            let yv12 = convert(&solid(2, 2, rgb), 2, 2, CameraFormat::Yv12).expect("yv12");
            assert_eq!(yv12, [y, y, y, y, v, u], "{rgb:?}");
            let i420 = convert(&solid(2, 2, rgb), 2, 2, CameraFormat::Yu12).expect("yu12");
            assert_eq!(i420, [y, y, y, y, u, v], "{rgb:?}");
        }
    }

    #[test]
    fn planes_are_laid_out_by_format() {
        // 4x2: left half red, right half blue. One chroma row of two samples.
        let mut bgra = Vec::new();
        for _ in 0..2 {
            bgra.extend(solid(2, 1, [255, 0, 0]));
            bgra.extend(solid(2, 1, [0, 0, 255]));
        }
        let (red, blue) = ((90, 240), (240, 110));
        let nv21 = convert(&bgra, 4, 2, CameraFormat::Nv21).expect("nv21");
        assert_eq!(nv21[..8], [82, 82, 41, 41, 82, 82, 41, 41]);
        assert_eq!(nv21[8..], [red.1, red.0, blue.1, blue.0], "V,U pairs");
        let yv12 = convert(&bgra, 4, 2, CameraFormat::Yv12).expect("yv12");
        assert_eq!(yv12[8..], [red.1, blue.1, red.0, blue.0], "V plane, then U");
        let i420 = convert(&bgra, 4, 2, CameraFormat::Yu12).expect("yu12");
        assert_eq!(i420[8..], [red.0, blue.0, red.1, blue.1], "U plane, then V");
    }

    #[test]
    fn chroma_averages_each_block_and_odd_edges() {
        // 3x1: black, white, red. Block 0 averages black and white (gray); block 1 is red alone.
        let bgra = [solid(1, 1, [0, 0, 0]), solid(1, 1, [255, 255, 255]), solid(1, 1, [255, 0, 0])].concat();
        let yu12 = convert(&bgra, 3, 1, CameraFormat::Yu12).expect("yu12");
        assert_eq!(yu12.len(), 3 + 2 + 2);
        assert_eq!(yu12[..3], [16, 235, 82]);
        assert_eq!(yu12[3..], [128, 90, 128, 240]);
    }

    #[test]
    fn rgb32_is_rgba_bytes() {
        let out = convert(&[10, 20, 30, 0], 1, 1, CameraFormat::Rgb32).expect("rgb32");
        assert_eq!(out, [30, 20, 10, 255], "opaque, red first");
    }

    #[test]
    fn wrong_sizes_are_refused() {
        assert_eq!(convert(&[0; 15], 2, 2, CameraFormat::Nv21), None);
        assert_eq!(convert(&[], 0, 0, CameraFormat::Nv21), None);
        let mut out = [7u8; 5];
        assert!(!from_bgra(&[0; 16], 2, 2, CameraFormat::Nv21, &mut out));
        assert_eq!(out, [7; 5], "untouched");
    }
}
