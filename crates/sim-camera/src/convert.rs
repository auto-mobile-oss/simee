//! Camera pixel formats to BGRA: packed YUYV (4:2:2, BT.601 limited range, what UVC webcams send
//! uncompressed), the planar 4:2:0 formats NV12 and I420 (`YU12`; also what a video decoder
//! produces, in either matrix) and Motion JPEG (each frame a JPEG, often without its Huffman
//! tables).

use crate::error::{Error, Result};

/// `V4L2_PIX_FMT_YUYV`.
pub(crate) const YUYV: u32 = u32::from_le_bytes(*b"YUYV");
/// `V4L2_PIX_FMT_NV12`: a Y plane, then interleaved U,V at half size each way.
pub(crate) const NV12: u32 = u32::from_le_bytes(*b"NV12");
/// `V4L2_PIX_FMT_YUV420` (I420): a Y plane, a U plane, a V plane, the chroma at half size each way.
pub(crate) const YU12: u32 = u32::from_le_bytes(*b"YU12");
/// `V4L2_PIX_FMT_MJPEG`.
pub(crate) const MJPG: u32 = u32::from_le_bytes(*b"MJPG");
/// `V4L2_PIX_FMT_JPEG`: the same frames under another name (some older drivers).
pub(crate) const JPEG: u32 = u32::from_le_bytes(*b"JPEG");

/// The largest frame side a camera frame may decode to (the hub's own limit).
const MAX_SIDE: u32 = crate::frame::FrameSpec::MAX_SIDE;

/// A V4L2 fourcc (little-endian) as its four characters.
pub(crate) fn fourcc_text(code: u32) -> String {
    code.to_le_bytes().iter().map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' }).collect()
}

/// A pixel format this crate converts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pixel {
    Yuyv,
    Nv12,
    Yu12,
    Mjpeg,
}

impl Pixel {
    pub(crate) fn from_fourcc(code: u32) -> Option<Pixel> {
        match code {
            YUYV => Some(Pixel::Yuyv),
            NV12 => Some(Pixel::Nv12),
            YU12 => Some(Pixel::Yu12),
            MJPG | JPEG => Some(Pixel::Mjpeg),
            _ => None,
        }
    }

    /// The preference among formats of equal size and rate: the uncompressed ones convert with
    /// arithmetic (the packed one first), MJPEG needs a decode.
    pub(crate) fn rank(self) -> u32 {
        match self {
            Pixel::Yuyv => 0,
            Pixel::Nv12 => 1,
            Pixel::Yu12 => 2,
            Pixel::Mjpeg => 3,
        }
    }
}

/// One frame from the camera as it arrived: its pixel format, the negotiated size and row stride
/// (of the Y plane, for the planar formats), and the bytes the driver filled.
pub(crate) fn to_bgra(pixel: Pixel, width: u32, height: u32, stride: usize, data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    match pixel {
        Pixel::Yuyv => yuyv_to_bgra(data, width, height, stride).map(|px| (width, height, px)).ok_or_else(|| {
            Error::Capture(format!(
                "a {width}x{height} YUYV frame needs {} bytes, the camera filled {}",
                stride * height as usize,
                data.len()
            ))
        }),
        Pixel::Nv12 | Pixel::Yu12 => {
            let layout = if pixel == Pixel::Nv12 { Chroma::Interleaved } else { Chroma::Planar };
            planar_to_bgra(data, width, height, stride, layout, Matrix::Bt601).map(|px| (width, height, px)).ok_or_else(|| {
                Error::Capture(format!(
                    "a {width}x{height} {} frame with {stride}-byte rows needs {} bytes, the camera filled {}",
                    if pixel == Pixel::Nv12 { "NV12" } else { "YU12" },
                    layout.size(width as usize, height as usize, stride),
                    data.len()
                ))
            })
        }
        Pixel::Mjpeg => mjpeg_to_bgra(data),
    }
}

/// The YUV to RGB matrix of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Matrix {
    Bt601,
    Bt709,
}

impl Matrix {
    /// The matrix a player assumes for a stream that doesn't say: BT.709 for HD, BT.601 below.
    pub(crate) fn for_size(width: u32, height: u32) -> Matrix {
        if width >= 1280 || height >= 720 { Matrix::Bt709 } else { Matrix::Bt601 }
    }

    /// The limited-range coefficients in 8.8 fixed point: luma gain, then the V term of red, the
    /// U and V terms of green and the U term of blue.
    const fn coefficients(self) -> [i32; 5] {
        match self {
            Matrix::Bt601 => [298, 409, 100, 208, 516],
            Matrix::Bt709 => [298, 459, 55, 136, 541],
        }
    }
}

/// How the chroma of a 4:2:0 picture is stored after its Y plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chroma {
    /// One plane of U,V pairs (NV12), rows as long as the Y plane's.
    Interleaved,
    /// A U plane, then a V plane (I420), rows half as long as the Y plane's.
    Planar,
}

impl Chroma {
    /// Bytes a `width`x`height` picture needs when its Y rows are `stride` apart (the last chroma
    /// row may omit its padding).
    fn size(self, width: usize, height: usize, stride: usize) -> usize {
        let rows = height.div_ceil(2);
        match self {
            Chroma::Interleaved => stride * height + stride * rows.saturating_sub(1) + width.div_ceil(2) * 2,
            Chroma::Planar => {
                // The V plane starts after the whole U plane.
                let c = stride / 2;
                stride * height + c * rows + c * rows.saturating_sub(1) + width.div_ceil(2)
            }
        }
    }
}

/// NV12 or I420 to opaque BGRA in limited range, each chroma sample shared by its 2x2 pixels.
/// The planes follow one another in `src`, the Y plane's rows `stride` bytes apart (chroma rows
/// as [`Chroma`] says). `None` when `src` is shorter than that, or the size is empty.
pub(crate) fn planar_to_bgra(src: &[u8], width: u32, height: u32, stride: usize, chroma: Chroma, matrix: Matrix) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || stride < w || (chroma == Chroma::Planar && !stride.is_multiple_of(2)) || src.len() < chroma.size(w, h, stride) {
        return None;
    }
    let k = matrix.coefficients();
    let luma = &src[..stride * h];
    let rest = &src[stride * h..];
    let cw = w.div_ceil(2);
    let mut out = vec![0u8; w * h * 4];
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        let y_row = &luma[y * stride..][..w];
        // This row's chroma, a (U, V) pair for each pair of pixels.
        match chroma {
            Chroma::Interleaved => {
                let line = &rest[(y / 2) * stride..][..cw * 2];
                paint(row, y_row, line.as_chunks::<2>().0.iter().map(|p| (p[0], p[1])), k);
            }
            Chroma::Planar => {
                let c = stride / 2;
                let (u_row, v_row) = (&rest[(y / 2) * c..][..cw], &rest[c * h.div_ceil(2) + (y / 2) * c..][..cw]);
                paint(row, y_row, u_row.iter().copied().zip(v_row.iter().copied()), k);
            }
        }
    }
    Some(out)
}

/// One row of pixels from its luma and the (U, V) of each pair of them: the chroma terms are worked
/// out once per pair, and an odd last pixel has a pair of its own.
fn paint(row: &mut [u8], luma: &[u8], mut chroma: impl Iterator<Item = (u8, u8)>, k: [i32; 5]) {
    let (pairs, tail) = row.as_chunks_mut::<8>();
    let (lumas, odd) = luma.as_chunks::<2>();
    for ((px, l), (u, v)) in pairs.iter_mut().zip(lumas).zip(&mut chroma) {
        let [blue, green, red] = chroma_terms(u, v, k);
        px[..4].copy_from_slice(&pixel(l[0], blue, green, red, k[0]));
        px[4..].copy_from_slice(&pixel(l[1], blue, green, red, k[0]));
    }
    if let (Some(&l), Some((u, v))) = (odd.first(), chroma.next()) {
        let [blue, green, red] = chroma_terms(u, v, k);
        tail[..4].copy_from_slice(&pixel(l, blue, green, red, k[0]));
    }
}

/// What a (U, V) adds to a pixel's blue, green and red, in 8.8 fixed point with the rounding.
#[inline(always)]
fn chroma_terms(u: u8, v: u8, [_, v_red, u_green, v_green, u_blue]: [i32; 5]) -> [i32; 3] {
    let (d, e) = (i32::from(u) - 128, i32::from(v) - 128);
    [u_blue * d + 128, 128 - u_green * d - v_green * e, v_red * e + 128]
}

#[inline(always)]
fn pixel(luma: u8, blue: i32, green: i32, red: i32, gain: i32) -> [u8; 4] {
    let c = gain * (i32::from(luma) - 16);
    [clamp((c + blue) >> 8), clamp((c + green) >> 8), clamp((c + red) >> 8), 0xff]
}

fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Packed YUYV (Y0 U Y1 V for each pair of pixels) to opaque BGRA, BT.601 limited range in
/// integer arithmetic. `None` when the buffer is shorter than `height` rows of `stride` bytes, the
/// stride is shorter than a row, or the width is odd.
pub(crate) fn yuyv_to_bgra(src: &[u8], width: u32, height: u32, stride: usize) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || !w.is_multiple_of(2) || stride < w * 2 || src.len() < stride * (h - 1) + w * 2 {
        return None;
    }
    let mut out = vec![0u8; w * h * 4];
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        let line = &src[y * stride..][..w * 2];
        for (quad, px) in line.as_chunks::<4>().0.iter().zip(row.as_chunks_mut::<8>().0) {
            let (d, e) = (i32::from(quad[1]) - 128, i32::from(quad[3]) - 128);
            for (i, luma) in [quad[0], quad[2]].into_iter().enumerate() {
                let c = 298 * (i32::from(luma) - 16);
                px[i * 4] = clamp((c + 516 * d + 128) >> 8);
                px[i * 4 + 1] = clamp((c - 100 * d - 208 * e + 128) >> 8);
                px[i * 4 + 2] = clamp((c + 409 * e + 128) >> 8);
                px[i * 4 + 3] = 0xff;
            }
        }
    }
    Some(out)
}

/// The segments of a JPEG before its scan: whether it carries Huffman tables (`DHT`). UVC cameras
/// usually leave them out and rely on the JPEG standard's (Annex K).
fn has_huffman_tables(bytes: &[u8]) -> bool {
    let mut i = 2;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xff {
            return false;
        }
        match bytes[i + 1] {
            0xc4 => return true,
            0xda | 0xd9 => return false,
            0xff => i += 1,
            0x01 | 0xd0..=0xd7 => i += 2,
            _ => i += 2 + usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]])),
        }
    }
    false
}

/// The `APP0` segment that marks a frame as AVI-style Motion JPEG, which makes the decoder supply
/// the standard Huffman tables a frame leaves out.
const AVI1: [u8; 9] = [0xff, 0xe0, 0x00, 0x07, b'A', b'V', b'I', b'1', 0x00];

/// One Motion JPEG frame to opaque BGRA, at the size the frame says.
pub(crate) fn mjpeg_to_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let bad = |why: String| Error::Capture(format!("a Motion JPEG frame doesn't decode: {why}"));
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return Err(bad("no JPEG start marker".into()));
    }
    let patched;
    let input = if has_huffman_tables(bytes) {
        bytes
    } else {
        patched = [&bytes[..2], &AVI1, &bytes[2..]].concat();
        &patched
    };
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(input), options);
    let rgb = decoder.decode().map_err(|e| bad(e.to_string()))?;
    let info = decoder.info().ok_or_else(|| bad("no frame header".into()))?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    if w == 0 || h == 0 || rgb.len() != w as usize * h as usize * 3 {
        return Err(bad(format!("{} bytes for {w}x{h} RGB", rgb.len())));
    }
    Ok((w, h, rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0], 0xff]).collect()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn fixture_jpeg() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/red-16x16.jpg");
        std::fs::read(path).unwrap_or_default()
    }

    /// The fixture with its `DHT` segments cut out, as a UVC camera sends a frame.
    pub(crate) fn without_huffman_tables(jpeg: &[u8]) -> Vec<u8> {
        let mut out = jpeg[..2].to_vec();
        let mut i = 2;
        while i + 4 <= jpeg.len() {
            let len = usize::from(u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]));
            if jpeg[i + 1] == 0xda {
                out.extend_from_slice(&jpeg[i..]);
                break;
            }
            if jpeg[i + 1] != 0xc4 {
                out.extend_from_slice(&jpeg[i..i + 2 + len]);
            }
            i += 2 + len;
        }
        out
    }

    /// One YUYV pair: both pixels the same colour.
    fn pair(y: u8, u: u8, v: u8) -> [u8; 4] {
        [y, u, y, v]
    }

    #[test]
    fn yuyv_converts_with_bt601_limited_range() {
        let cases = [
            (pair(16, 128, 128), [0, 0, 0, 255]),        // black
            (pair(235, 128, 128), [255, 255, 255, 255]), // white
            (pair(126, 128, 128), [128, 128, 128, 255]), // mid grey
            (pair(81, 90, 240), [0, 0, 255, 255]),       // red
            (pair(145, 54, 34), [0, 255, 0, 255]),       // green
            (pair(41, 240, 110), [255, 0, 0, 255]),      // blue
        ];
        for (yuyv, bgra) in cases {
            let px = yuyv_to_bgra(&yuyv, 2, 1, 4).unwrap_or_default();
            for (i, got) in px.as_chunks::<4>().0.iter().enumerate() {
                let close = got.iter().zip(bgra).all(|(&g, w)| g.abs_diff(w) <= 2);
                assert!(close, "{yuyv:?} pixel {i}: {got:?}, want {bgra:?}");
            }
        }
        // Out-of-range luma clamps instead of wrapping.
        assert_eq!(yuyv_to_bgra(&pair(255, 128, 128), 2, 1, 4).unwrap_or_default()[..4], [255, 255, 255, 255]);
        assert_eq!(yuyv_to_bgra(&pair(0, 128, 128), 2, 1, 4).unwrap_or_default()[..4], [0, 0, 0, 255]);
    }

    #[test]
    fn yuyv_pairs_keep_their_own_luma_and_rows_honour_the_stride() {
        // 2x2 with 4 bytes of padding per row: black|white on the first row, white|black below.
        let mut src = vec![16, 128, 235, 128, 0xee, 0xee, 0xee, 0xee];
        src.extend_from_slice(&[235, 128, 16, 128]); // the last row may omit its padding
        let px = yuyv_to_bgra(&src, 2, 2, 8).unwrap_or_default();
        assert_eq!(px.len(), 16);
        assert_eq!((px[0], px[4], px[8], px[12]), (0, 255, 255, 0));
    }

    #[test]
    fn short_or_odd_yuyv_buffers_are_refused() {
        assert_eq!(yuyv_to_bgra(&[0; 7], 2, 2, 4), None, "short");
        assert_eq!(yuyv_to_bgra(&[0; 12], 3, 1, 6), None, "odd width");
        assert_eq!(yuyv_to_bgra(&[0; 8], 2, 2, 2), None, "stride under a row");
        assert_eq!(yuyv_to_bgra(&[], 0, 0, 0), None);
        let err = to_bgra(Pixel::Yuyv, 640, 480, 1280, &[0; 100]).err();
        assert!(matches!(&err, Some(Error::Capture(m)) if m.contains("614400")), "{err:?}");
    }

    #[test]
    fn mjpeg_frames_decode_with_or_without_huffman_tables() {
        let jpeg = fixture_jpeg();
        let stripped = without_huffman_tables(&jpeg);
        assert!(has_huffman_tables(&jpeg));
        assert!(!has_huffman_tables(&stripped) && stripped.len() < jpeg.len());
        let full = mjpeg_to_bgra(&jpeg).unwrap_or_else(|e| panic!("{e}"));
        let bare = mjpeg_to_bgra(&stripped).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((full.0, full.1), (16, 16));
        assert_eq!(full, bare, "the standard tables are the ones the fixture carried");
        let [b, g, r, a] = [full.2[0], full.2[1], full.2[2], full.2[3]];
        assert!(r > 230 && g < 30 && b < 30 && a == 255, "red: {r},{g},{b},{a}");
        assert_eq!(to_bgra(Pixel::Mjpeg, 1, 1, 0, &jpeg).map(|f| (f.0, f.1)), Ok((16, 16)), "the frame's own size");
    }

    #[test]
    fn broken_mjpeg_frames_are_errors() {
        assert!(matches!(mjpeg_to_bgra(b"not a jpeg"), Err(Error::Capture(_))));
        let jpeg = fixture_jpeg();
        assert!(mjpeg_to_bgra(&jpeg[..jpeg.len() / 3]).is_err(), "truncated");
        assert!(mjpeg_to_bgra(&[]).is_err());
    }

    #[test]
    fn fourccs_map_to_the_formats_converted() {
        assert_eq!(Pixel::from_fourcc(YUYV), Some(Pixel::Yuyv));
        assert_eq!(Pixel::from_fourcc(MJPG), Some(Pixel::Mjpeg));
        assert_eq!(Pixel::from_fourcc(JPEG), Some(Pixel::Mjpeg));
        assert_eq!(Pixel::from_fourcc(NV12), Some(Pixel::Nv12));
        assert_eq!(Pixel::from_fourcc(YU12), Some(Pixel::Yu12));
        assert_eq!(Pixel::from_fourcc(u32::from_le_bytes(*b"NV21")), None, "V first isn't read");
        assert_eq!(Pixel::from_fourcc(u32::from_le_bytes(*b"YV12")), None);
        let ranks = [Pixel::Yuyv, Pixel::Nv12, Pixel::Yu12, Pixel::Mjpeg].map(Pixel::rank);
        assert!(ranks.windows(2).all(|w| w[0] < w[1]), "{ranks:?}");
    }

    /// A 4:2:0 picture of `width`x`height` from per-pixel luma and per-block chroma, in `layout`
    /// with Y rows `stride` apart (padding 0xee).
    fn picture(
        layout: Chroma,
        width: usize,
        height: usize,
        stride: usize,
        y: impl Fn(usize, usize) -> u8,
        uv: impl Fn(usize, usize) -> (u8, u8),
    ) -> Vec<u8> {
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let mut out = vec![0xee; stride * height];
        for row in 0..height {
            for col in 0..width {
                out[row * stride + col] = y(col, row);
            }
        }
        match layout {
            Chroma::Interleaved => {
                let mut c = vec![0xee; stride * ch];
                for row in 0..ch {
                    for col in 0..cw {
                        (c[row * stride + 2 * col], c[row * stride + 2 * col + 1]) = uv(col, row);
                    }
                }
                out.extend(c);
            }
            Chroma::Planar => {
                let cs = stride / 2;
                let (mut u, mut v) = (vec![0xee; cs * ch], vec![0xee; cs * ch]);
                for row in 0..ch {
                    for col in 0..cw {
                        (u[row * cs + col], v[row * cs + col]) = uv(col, row);
                    }
                }
                out.extend(u);
                out.extend(v);
            }
        }
        out
    }

    fn close(got: &[u8], want: [u8; 4], tolerance: u8) -> bool {
        got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= tolerance)
    }

    #[test]
    fn nv12_and_i420_convert_with_both_matrices() {
        // (limited-range Y, U, V) and the colour each matrix gives, as BGRA.
        let cases = [
            (Matrix::Bt601, (16, 128, 128), [0, 0, 0, 255]),
            (Matrix::Bt601, (235, 128, 128), [255, 255, 255, 255]),
            (Matrix::Bt601, (81, 90, 240), [0, 0, 255, 255]),  // red
            (Matrix::Bt601, (145, 54, 34), [0, 255, 0, 255]),  // green
            (Matrix::Bt601, (41, 240, 110), [255, 0, 0, 255]), // blue
            (Matrix::Bt709, (63, 102, 240), [0, 0, 255, 255]), // red
            (Matrix::Bt709, (173, 42, 26), [0, 255, 0, 255]),  // green
            (Matrix::Bt709, (32, 240, 118), [255, 0, 0, 255]), // blue
        ];
        for layout in [Chroma::Interleaved, Chroma::Planar] {
            for (matrix, (y, u, v), bgra) in cases {
                let src = picture(layout, 4, 2, 4, |_, _| y, |_, _| (u, v));
                let px = planar_to_bgra(&src, 4, 2, 4, layout, matrix).unwrap_or_default();
                assert_eq!(px.len(), 4 * 2 * 4);
                for (i, got) in px.as_chunks::<4>().0.iter().enumerate() {
                    assert!(close(got, bgra, 3), "{layout:?} {matrix:?} {:?} pixel {i}: {got:?}, want {bgra:?}", (y, u, v));
                }
            }
        }
        // Out-of-range luma clamps instead of wrapping.
        let src = picture(Chroma::Interleaved, 2, 2, 2, |_, _| 255, |_, _| (128, 128));
        assert_eq!(planar_to_bgra(&src, 2, 2, 2, Chroma::Interleaved, Matrix::Bt601).unwrap_or_default()[..4], [255, 255, 255, 255]);
    }

    #[test]
    fn each_chroma_sample_covers_its_own_two_by_two_block() {
        // 4x4: red blocks on the left, blue on the right, top half; green blocks below.
        let uv = |cx: usize, cy: usize| match (cx, cy) {
            (0, 0) => (90, 240),
            (1, 0) => (240, 110),
            _ => (54, 34),
        };
        let luma = |x: usize, y: usize| match (x / 2, y / 2) {
            (0, 0) => 81,
            (1, 0) => 41,
            _ => 145,
        };
        for layout in [Chroma::Interleaved, Chroma::Planar] {
            // A stride wider than the picture: padding mustn't leak in.
            let src = picture(layout, 4, 4, 8, luma, uv);
            let px = planar_to_bgra(&src, 4, 4, 8, layout, Matrix::Bt601).unwrap_or_default();
            let at = |x: usize, y: usize| &px[(y * 4 + x) * 4..][..4];
            for (x, y, want) in [(0, 0, [0, 0, 255, 255]), (1, 1, [0, 0, 255, 255]), (2, 0, [255, 0, 0, 255]), (3, 1, [255, 0, 0, 255])]
                .into_iter()
                .chain([(0, 2, [0, 255, 0, 255]), (3, 3, [0, 255, 0, 255])])
            {
                assert!(close(at(x, y), want, 3), "{layout:?} at {x},{y}: {:?}, want {want:?}", at(x, y));
            }
        }
    }

    #[test]
    fn odd_sizes_share_the_last_chroma_sample_and_short_buffers_are_refused() {
        for layout in [Chroma::Interleaved, Chroma::Planar] {
            // 3x3 with the neutral chroma: three chroma columns and rows are read, two of each exist.
            let src = picture(layout, 3, 3, 4, |x, y| (16 + 20 * (x + y)) as u8, |_, _| (128, 128));
            let px = planar_to_bgra(&src, 3, 3, 4, layout, Matrix::Bt601).unwrap_or_default();
            assert_eq!(px.len(), 3 * 3 * 4);
            assert!(px.as_chunks::<4>().0.windows(2).all(|p| p[0][0] == p[0][1] && p[0][1] == p[0][2]), "grey stays grey");
            assert_eq!(px[0], 0, "luma 16 is black");
            assert!(px[(2 * 3 + 2) * 4] > px[0], "luma grows to the corner");
            assert_eq!(planar_to_bgra(&src[..src.len() - 1], 3, 3, 4, layout, Matrix::Bt601), None, "{layout:?}: one byte short");
            assert_eq!(planar_to_bgra(&src, 0, 3, 4, layout, Matrix::Bt601), None);
            assert_eq!(planar_to_bgra(&src, 3, 3, 2, layout, Matrix::Bt601), None, "stride under a row");
        }
        assert_eq!(planar_to_bgra(&[0; 24], 4, 4, 5, Chroma::Planar, Matrix::Bt601), None, "an odd I420 stride has no chroma stride");
        let err = to_bgra(Pixel::Nv12, 640, 480, 640, &[0; 100]).err();
        assert!(matches!(&err, Some(Error::Capture(m)) if m.contains("NV12") && m.contains("460800")), "{err:?}");
        let err = to_bgra(Pixel::Yu12, 640, 480, 640, &[0; 100]).err();
        assert!(matches!(&err, Some(Error::Capture(m)) if m.contains("YU12")), "{err:?}");
        assert_eq!(to_bgra(Pixel::Nv12, 2, 2, 2, &[16, 16, 16, 16, 128, 128]).map(|f| (f.0, f.1)), Ok((2, 2)));
    }

    #[test]
    fn the_matrix_follows_the_size_unless_told() {
        assert_eq!(Matrix::for_size(640, 480), Matrix::Bt601);
        assert_eq!(Matrix::for_size(1280, 720), Matrix::Bt709);
        assert_eq!(Matrix::for_size(1920, 1080), Matrix::Bt709);
        assert_eq!(Matrix::for_size(720, 1280), Matrix::Bt709, "portrait HD");
        assert_eq!(Matrix::for_size(1024, 576), Matrix::Bt601);
    }
}
