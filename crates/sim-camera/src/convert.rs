//! Camera pixel formats to BGRA: packed YUYV (4:2:2, BT.601 limited range, what UVC webcams send
//! uncompressed), the planar 4:2:0 formats NV12 and I420 (`YU12`; also what a video decoder
//! produces, in either matrix) and Motion JPEG (each frame a JPEG, often without its Huffman
//! tables).

use crate::error::{Error, Result};
use crate::frame::Pixels;
pub(crate) use crate::yuv::{Chroma, Matrix, Range, planar_to_bgra};
use crate::yuv::{Yuv420, clamp};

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

    /// The preference among formats of equal size and rate: the planar ones first (they stay
    /// planar all the way to a guest camera, and carry 12 bits a pixel against YUYV's 16), then
    /// the packed one (arithmetic into BGRA), and MJPEG last (it needs a decode).
    pub(crate) fn rank(self) -> u32 {
        match self {
            Pixel::Nv12 => 0,
            Pixel::Yu12 => 1,
            Pixel::Yuyv => 2,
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
            planar_to_bgra(data, width, height, stride, layout, Matrix::Bt601, Range::Limited).map(|px| (width, height, px)).ok_or_else(
                || {
                    Error::Capture(format!(
                        "a {width}x{height} {} frame with {stride}-byte rows needs {} bytes, the camera filled {}",
                        if pixel == Pixel::Nv12 { "NV12" } else { "YU12" },
                        layout.size(width as usize, height as usize, stride),
                        data.len()
                    ))
                },
            )
        }
        Pixel::Mjpeg => mjpeg_to_bgra(data),
    }
}

/// One frame from the camera as the hub carries it: NV12 and I420 stay planar (a tight copy of
/// their planes, BT.601 limited range as UVC cameras send them), converted to BGRA only if a
/// consumer asks; YUYV and Motion JPEG become BGRA here.
pub(crate) fn to_pixels(pixel: Pixel, width: u32, height: u32, stride: usize, data: &[u8]) -> Result<(u32, u32, Pixels)> {
    let chroma = match pixel {
        Pixel::Nv12 => Chroma::Interleaved,
        Pixel::Yu12 => Chroma::Planar,
        Pixel::Yuyv | Pixel::Mjpeg => return to_bgra(pixel, width, height, stride, data).map(|(w, h, px)| (w, h, Pixels::Bgra(px.into()))),
    };
    match Yuv420::from_strided(data, width, height, stride, chroma, Matrix::Bt601, Range::Limited) {
        Some(yuv) => Ok((width, height, Pixels::Yuv(yuv.into()))),
        // The same refusal, with the sizes, as the conversion gives.
        None => to_bgra(pixel, width, height, stride, data).map(|(w, h, px)| (w, h, Pixels::Bgra(px.into()))),
    }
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
    Ok((w, h, crate::synth::rgb_to_bgra(&rgb)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::yuv::tests::{close, picture};

    #[test]
    fn odd_nv12_width_with_a_tight_stride_is_an_error_from_the_capture_path() {
        let src = vec![0x80u8; 5 * 3 + 5 * 2];
        assert!(to_pixels(Pixel::Nv12, 5, 3, 5, &src).is_err());
    }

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

    /// One YUYV pair: both pixels the same color.
    fn pair(y: u8, u: u8, v: u8) -> [u8; 4] {
        [y, u, y, v]
    }

    #[test]
    fn yuyv_converts_with_bt601_limited_range() {
        let cases = [
            (pair(16, 128, 128), [0, 0, 0, 255]),        // black
            (pair(235, 128, 128), [255, 255, 255, 255]), // white
            (pair(126, 128, 128), [128, 128, 128, 255]), // mid gray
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
    fn yuyv_pairs_keep_their_own_luma_and_rows_honor_the_stride() {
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

    /// The decoder has NEON, AVX2 and plain code, and picks by the CPU. They must agree: a picture of
    /// noise, edges and flat color, at sizes off the block grid.
    #[test]
    fn a_jpeg_decodes_to_the_same_pixels_with_and_without_vector_code() {
        use zune_jpeg::zune_core::colorspace::ColorSpace;
        use zune_jpeg::zune_core::options::DecoderOptions;
        for (w, h) in [(211usize, 133usize), (640, 480), (17, 9)] {
            let rgb: Vec<u8> = (0..w * h)
                .flat_map(|i| {
                    let (x, y) = (i % w, i / w);
                    let n = (i.wrapping_mul(2_654_435_761) >> 13) as u8;
                    if (x / 23 + y / 19) % 3 == 0 { [250, 10, 90] } else { [(x as u8).wrapping_add(n % 32), (y * 2) as u8, n] }
                })
                .collect();
            // Each way cameras share chroma between pixels has its own code.
            for sampling in [jpeg_encoder::SamplingFactor::F_1_1, jpeg_encoder::SamplingFactor::F_2_1, jpeg_encoder::SamplingFactor::F_2_2]
            {
                for quality in [60, 95] {
                    let mut jpeg = Vec::new();
                    let mut encoder = jpeg_encoder::Encoder::new(&mut jpeg, quality);
                    encoder.set_sampling_factor(sampling);
                    encoder.encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb).expect("encode");
                    let (dw, dh, bgra) = mjpeg_to_bgra(&jpeg).unwrap_or_else(|e| panic!("{e}"));
                    assert_eq!((dw as usize, dh as usize), (w, h));
                    let plain = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB).set_use_unsafe(false);
                    let plain = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(&jpeg), plain).decode().expect("decode");
                    assert!(bgra == crate::synth::rgb_to_bgra(&plain), "{w}x{h}, quality {quality}, {sampling:?}");
                }
            }
        }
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
        let ranks = [Pixel::Nv12, Pixel::Yu12, Pixel::Yuyv, Pixel::Mjpeg].map(Pixel::rank);
        assert!(ranks.windows(2).all(|w| w[0] < w[1]), "{ranks:?}");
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
            let px = planar_to_bgra(&src, 4, 4, 8, layout, Matrix::Bt601, Range::Limited).unwrap_or_default();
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
            let px = planar_to_bgra(&src, 3, 3, 4, layout, Matrix::Bt601, Range::Limited).unwrap_or_default();
            assert_eq!(px.len(), 3 * 3 * 4);
            assert!(px.as_chunks::<4>().0.windows(2).all(|p| p[0][0] == p[0][1] && p[0][1] == p[0][2]), "gray stays gray");
            assert_eq!(px[0], 0, "luma 16 is black");
            assert!(px[(2 * 3 + 2) * 4] > px[0], "luma grows to the corner");
            assert_eq!(
                planar_to_bgra(&src[..src.len() - 1], 3, 3, 4, layout, Matrix::Bt601, Range::Limited),
                None,
                "{layout:?}: one byte short"
            );
            assert_eq!(planar_to_bgra(&src, 0, 3, 4, layout, Matrix::Bt601, Range::Limited), None);
            assert_eq!(planar_to_bgra(&src, 3, 3, 2, layout, Matrix::Bt601, Range::Limited), None, "stride under a row");
        }
        assert_eq!(
            planar_to_bgra(&[0; 24], 4, 4, 5, Chroma::Planar, Matrix::Bt601, Range::Limited),
            None,
            "an odd I420 stride has no chroma stride"
        );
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
