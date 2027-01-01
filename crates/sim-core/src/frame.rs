//! Captured frames and their PNG encoding, shared by every screenshot path (CLI, API, desktop).

/// One captured frame: tightly packed opaque RGBA, top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A frame with 16 bits per channel (a master take's PNG sequence): tightly packed RGBA, top row
/// first, each channel `0..=65535` over the 8-bit frame's `0..=255`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame16 {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u16>,
}

impl Frame16 {
    /// The 8-bit frame these samples round to.
    pub fn to_8bit(&self) -> Frame {
        let rgba = self.rgba.iter().map(|&v| ((u32::from(v) + 128) / 257) as u8).collect();
        Frame { width: self.width, height: self.height, rgba }
    }
}

/// Encodes a frame as a 16-bit RGBA PNG (big-endian samples, as PNG stores them). Slower and
/// larger than [`encode_png`]: it is for a master, not a screenshot.
pub fn encode_png16(frame: &Frame16) -> Result<Vec<u8>, String> {
    let want = frame.width as usize * frame.height as usize * 4;
    if frame.rgba.len() != want {
        return Err(format!("{} samples is not a {}x{} RGBA picture", frame.rgba.len(), frame.width, frame.height));
    }
    let bytes: Vec<u8> = frame.rgba.iter().flat_map(|v| v.to_be_bytes()).collect();
    let mut out = Vec::with_capacity(bytes.len() / 2 + 1024);
    let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Sixteen);
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header().and_then(|mut w| w.write_image_data(&bytes)).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Decodes a 16-bit RGBA PNG (what [`encode_png16`] writes).
pub fn decode_png16(png: &[u8]) -> Result<Frame16, String> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("the PNG is too large to decode")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    if info.bit_depth != png::BitDepth::Sixteen || info.color_type != png::ColorType::Rgba {
        return Err(format!("only 16-bit RGBA PNGs decode here, not {:?} {:?}", info.bit_depth, info.color_type));
    }
    buf.truncate(info.buffer_size());
    let rgba = buf.as_chunks::<2>().0.iter().map(|b| u16::from_be_bytes(*b)).collect();
    Ok(Frame16 { width: info.width, height: info.height, rgba })
}

/// Encodes a frame as an 8-bit PNG, favoring speed over size: screenshots are taken after nearly
/// every automated step. It is RGB when every alpha byte is 0xff (all of the iOS and Android
/// frames: 25% fewer bytes to filter and compress), RGBA otherwise.
pub fn encode_png(frame: &Frame) -> Result<Vec<u8>, String> {
    encode_rgba(frame.width, frame.height, &frame.rgba)
}

/// [`encode_png`] for RGBA rows held elsewhere (a capture shared with the display stream), with no
/// copy into a [`Frame`] first.
///
/// [`sim_png`] compresses strips of the picture on up to four threads, with fdeflate and the `Up`
/// filter alone, as the `png` crate's `Fastest` does on one. `Fast` also filters each row five ways
/// and keeps the smallest, which on a 1206x2622 home screen costs 1.3x the time for a file half the
/// size (`examples/frame_bench.rs`); a screenshot goes to a local file or a socket, so time wins.
pub fn encode_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    sim_png::encode(width, height, sim_png::Pixels::Rgba(rgba)).map_err(|e| e.to_string())
}

/// A PNG's width and height, from its header, without decoding it.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || !png.starts_with(b"\x89PNG\r\n\x1a\n") || &png[12..16] != b"IHDR" {
        return None;
    }
    let be = |o: usize| u32::from_be_bytes([png[o], png[o + 1], png[o + 2], png[o + 3]]);
    Some((be(16), be(20)))
}

/// Decodes an 8-bit RGB or RGBA PNG (what [`encode_png`] writes) into a [`Frame`], opaque where the
/// PNG has no alpha. One [`encode_png`] wrote is read on several threads.
pub fn decode_png(png: &[u8]) -> Result<Frame, String> {
    if let Some(sim_png::Decoded { width, height, rgba }) = sim_png::decode(png) {
        return Ok(Frame { width, height, rgba });
    }
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("the PNG is too large to decode")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    if info.bit_depth != png::BitDepth::Eight {
        return Err(format!("only 8-bit PNGs decode, not {:?}", info.bit_depth));
    }
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 0xff]).collect(),
        other => return Err(format!("only RGB and RGBA PNGs decode, not {other:?}")),
    };
    Ok(Frame { width: info.width, height: info.height, rgba })
}

/// A PNG sized for a reader that doesn't need every pixel (an agent's context): shrunk by the
/// smallest whole factor that brings its longest side to at most `max_side`, each block averaged.
/// A PNG already that small is returned as it is, undecoded.
pub fn shrink_png(png: &[u8], max_side: u32) -> Result<Vec<u8>, String> {
    let (width, height) = png_size(png).ok_or("not a PNG")?;
    let factor = crate::pixels::downscale_factor(width.max(height), max_side);
    if factor <= 1 {
        return Ok(png.to_vec());
    }
    let frame = decode_png(png)?;
    let (w, h, rgba) = crate::pixels::downscale(frame.width, frame.height, &frame.rgba, factor);
    encode_rgba(w, h, &rgba)
}

/// An opaque RGBA frame from tightly packed I420 planes, BT.709 limited range (Y 16..=235,
/// chroma 16..=240): the color `simee-encode` writes, so a decoded recording shows what the
/// device showed. `None` when a plane is shorter than `width` x `height` says.
pub fn from_i420_bt709(width: u32, height: u32, y: &[u8], u: &[u8], v: &[u8]) -> Option<Frame> {
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if w == 0 || y.len() < w * h || u.len() < cw * ch || v.len() < cw * ch {
        return None;
    }
    let mut rgba = vec![0u8; w * h * 4];
    // Each chroma row at full width, so a row is a plain walk over four slices, which the compiler
    // turns into vector code (#5155).
    let (mut wide_u, mut wide_v) = (vec![0u8; cw * 2], vec![0u8; cw * 2]);
    for (row, (out, y)) in rgba.chunks_exact_mut(w * 4).zip(y.chunks_exact(w)).enumerate() {
        if row % 2 == 0 {
            widen(&u[row / 2 * cw..], &mut wide_u);
            widen(&v[row / 2 * cw..], &mut wide_v);
        }
        for (((px, &y), &u), &v) in out.as_chunks_mut::<4>().0.iter_mut().zip(y).zip(&wide_u).zip(&wide_v) {
            // R = (298c + 459e + 128) / 256, G = (298c - 55d - 136e + 128) / 256 and B = (298c + 541d +
            // 128) / 256, with the multiples of 256 taken out of each: what is left fits 16 bits, and
            // plain x86-64 multiplies those in vectors but not 32-bit numbers (#5158).
            let (c, d, e) = (i16::from(y) - 16, i16::from(u) - 128, i16::from(v) - 128);
            let luma = 42 * c + 128;
            *px = [
                (c + 2 * e + ((luma - 53 * e) >> 8)).clamp(0, 255) as u8,
                (c - e + ((luma - 55 * d + 120 * e) >> 8)).clamp(0, 255) as u8,
                (c + 2 * d + ((luma + 29 * d) >> 8)).clamp(0, 255) as u8,
                0xff,
            ];
        }
    }
    Some(Frame { width, height, rgba })
}

/// [`from_i420_bt709`] for a stream of `matrix` (limited range): a stock `screenrecord` may say BT.601.
pub fn from_i420(matrix: crate::color::Matrix, width: u32, height: u32, y: &[u8], u: &[u8], v: &[u8]) -> Option<Frame> {
    if matrix == crate::color::Matrix::Bt709 {
        return from_i420_bt709(width, height, y, u, v);
    }
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if w == 0 || y.len() < w * h || u.len() < cw * ch || v.len() < cw * ch {
        return None;
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for (row, y) in y.chunks_exact(w).take(h).enumerate() {
        for (x, &y) in y.iter().enumerate() {
            let at = row / 2 * cw + x / 2;
            let (c, d, e) = (298 * (i32::from(y) - 16) + 128, i32::from(u[at]) - 128, i32::from(v[at]) - 128);
            let px = [c + 409 * e, c - 100 * d - 208 * e, c + 516 * d].map(|v| (v >> 8).clamp(0, 255) as u8);
            rgba.extend_from_slice(&[px[0], px[1], px[2], 0xff]);
        }
    }
    Some(Frame { width, height, rgba })
}

/// Each sample twice, until `wide` is full.
fn widen(samples: &[u8], wide: &mut [u8]) {
    for (pair, &s) in wide.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
        *pair = [s; 2];
    }
}

/// Linear light of each sRGB-encoded 8-bit level.
fn srgb_table() -> &'static [f32; 256] {
    static TABLE: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|level| {
            let c = level as f32 / 255.0;
            if c <= 0.040_45 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        })
    })
}

/// Linear light to an sRGB-encoded 8-bit level, rounded.
fn linear_to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5) as u8
}

/// The frame's mip chain, level 0 (the frame itself) down to 1x1: each level halves the one above
/// (rounding down, at least 1: an odd side's last row or column is not
/// averaged in, as a GPU's box filter drops it) by averaging each 2x2 block in linear light, as a GPU's sRGB texture filters, so a
/// picture drawn far smaller than itself is sampled from a level near its size and its text doesn't
/// shimmer as the view moves. Alpha averages as it is. Deterministic: no GPU or clock.
pub fn mip_chain(frame: &Frame) -> Vec<Frame> {
    let mut chain = vec![frame.clone()];
    if frame.width == 0 || frame.height == 0 {
        return chain;
    }
    let table = srgb_table();
    while let Some(top) = chain.last().filter(|f| f.width > 1 || f.height > 1) {
        let (w, h) = ((top.width / 2).max(1), (top.height / 2).max(1));
        let at = |x: u32, y: u32, k: usize| {
            let (x, y) = (x.min(top.width - 1) as usize, y.min(top.height - 1) as usize);
            top.rgba.get((y * top.width as usize + x) * 4 + k).copied().unwrap_or(0)
        };
        let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h {
            for x in 0..w {
                let block = [(2 * x, 2 * y), (2 * x + 1, 2 * y), (2 * x, 2 * y + 1), (2 * x + 1, 2 * y + 1)];
                for k in 0..3 {
                    rgba.push(linear_to_srgb(block.iter().map(|&(bx, by)| table[usize::from(at(bx, by, k))]).sum::<f32>() / 4.0));
                }
                rgba.push((block.iter().map(|&(bx, by)| u32::from(at(bx, by, 3))).sum::<u32>() as f32 / 4.0).round() as u8);
            }
        }
        let next = Frame { width: w, height: h, rgba };
        chain.push(next);
    }
    chain
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_16_bit_png_round_trips_and_rounds_to_8_bits() {
        let rgba = vec![0, 257, 65535, 65535, 1000, 40000, 128, 65535];
        let f = Frame16 { width: 2, height: 1, rgba };
        let png = encode_png16(&f).expect("png");
        assert_eq!(decode_png16(&png).expect("decode"), f);
        assert_eq!(f.to_8bit().rgba, vec![0, 1, 255, 255, 4, 156, 0, 255]);
        assert!(encode_png16(&Frame16 { width: 2, height: 2, rgba: vec![0; 3] }).is_err());
        assert!(decode_png16(&encode_png(&f.to_8bit()).expect("8-bit")).is_err(), "an 8-bit PNG isn't 16-bit");
    }

    use super::*;

    #[test]
    fn a_mip_chain_halves_to_one_pixel_and_averages_in_linear_light() {
        // A checker of black and white: its mean in linear light is 0.5, which is sRGB 188, not 128.
        let rgba = [0u8, 255, 255, 0].iter().flat_map(|&v| [v, v, v, 255]).collect();
        let chain = mip_chain(&Frame { width: 2, height: 2, rgba });
        assert_eq!(chain.len(), 2);
        assert_eq!((chain[1].width, chain[1].height), (1, 1));
        assert_eq!(chain[1].rgba, vec![188, 188, 188, 255]);
        let sizes: Vec<_> = mip_chain(&Frame { width: 5, height: 3, rgba: vec![9; 60] }).iter().map(|f| (f.width, f.height)).collect();
        assert_eq!(sizes, vec![(5, 3), (2, 1), (1, 1)]);
        // A flat color is the same at every level, and the chain is the same each time.
        let flat = Frame { width: 4, height: 4, rgba: [10, 120, 250, 255].repeat(16) };
        assert!(mip_chain(&flat).iter().all(|f| f.rgba.chunks(4).all(|p| p == [10, 120, 250, 255])));
        assert_eq!(mip_chain(&flat), mip_chain(&flat));
        // A frame with a side of 0 has no levels below it, and doesn't underflow.
        assert_eq!(mip_chain(&Frame { width: 0, height: 4, rgba: Vec::new() }).len(), 1);
    }

    #[test]
    fn shrinking_averages_blocks_down_to_the_longest_side_and_leaves_small_ones() {
        // 8x4: the left half red, the right half blue; at most 4 on a side is a factor of 2.
        let rgba: Vec<u8> = (0..32).flat_map(|i| if i % 8 < 4 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
        let png = encode_png(&Frame { width: 8, height: 4, rgba }).expect("encode");
        let small = shrink_png(&png, 4).expect("shrink");
        let frame = decode_png(&small).expect("decode");
        assert_eq!((frame.width, frame.height), (4, 2));
        assert_eq!(&frame.rgba[..4], [255, 0, 0, 255]);
        assert_eq!(&frame.rgba[12..16], [0, 0, 255, 255]);
        // A factor is whole: 8 down to at most 5 is still 2; at most 2 is 4.
        assert_eq!(png_size(&shrink_png(&png, 5).expect("shrink")), Some((4, 2)));
        assert_eq!(png_size(&shrink_png(&png, 2).expect("shrink")), Some((2, 1)));
        // Already small enough: the same bytes, not a re-encode.
        assert_eq!(shrink_png(&png, 8).expect("fits"), png);
        assert_eq!(shrink_png(&png, 100).expect("fits"), png);
        assert!(shrink_png(b"nope", 4).is_err());
        let truncated = &png[..png.len() - 20];
        assert!(shrink_png(truncated, 4).is_err());
    }

    #[test]
    fn decoding_gives_opaque_rgba_for_rgb_and_refuses_what_it_cannot_read() {
        let frame = busy_frame(5, 3, |_| 0xff);
        assert_eq!(decode_png(&encode_png(&frame).expect("encode")).expect("decode"), frame);
        let mut gray = Vec::new();
        let mut encoder = png::Encoder::new(&mut gray, 2, 2);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().and_then(|mut w| w.write_image_data(&[0; 4])).expect("write");
        assert!(decode_png(&gray).expect_err("gray").contains("Grayscale"));
    }

    #[test]
    fn encodes_a_decodable_png() {
        let frame = Frame { width: 2, height: 1, rgba: vec![255, 0, 0, 255, 0, 0, 255, 255] };
        let png = encode_png(&frame).expect("encode");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let (info, pixels) = decode(&png);
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(pixels, [255, 0, 0, 0, 0, 255]);
    }

    fn decode(png: &[u8]) -> (png::OutputInfo, Vec<u8>) {
        let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().expect("header");
        let mut buf = vec![0; reader.output_buffer_size().expect("size")];
        let info = reader.next_frame(&mut buf).expect("frame");
        buf.truncate(info.buffer_size());
        (info, buf)
    }

    /// Deterministic busy pixels, with `alpha(i)` for pixel `i`.
    fn busy_frame(width: u32, height: u32, alpha: impl Fn(usize) -> u8) -> Frame {
        let rgba = (0..(width * height) as usize)
            .flat_map(|i| {
                let v = i.wrapping_mul(2_654_435_761) >> 7;
                [v as u8, (v >> 8) as u8, (v >> 16) as u8, alpha(i)]
            })
            .collect();
        Frame { width, height, rgba }
    }

    #[test]
    fn an_opaque_frame_round_trips_as_rgb() {
        let frame = busy_frame(61, 37, |_| 0xff);
        let (info, pixels) = decode(&encode_png(&frame).expect("encode"));
        assert_eq!((info.width, info.height, info.color_type), (61, 37, png::ColorType::Rgb));
        let want: Vec<u8> = frame.rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        assert_eq!(pixels, want);
    }

    #[test]
    fn a_frame_with_real_alpha_stays_rgba() {
        let frame = busy_frame(61, 37, |i| if i == 1000 { 0x7f } else { 0xff });
        let (info, pixels) = decode(&encode_png(&frame).expect("encode"));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(pixels, frame.rgba);
    }

    #[test]
    fn reads_the_size_from_the_header() {
        let png = encode_png(&Frame { width: 3, height: 2, rgba: vec![0; 24] }).expect("encode");
        assert_eq!(png_size(&png), Some((3, 2)));
        assert_eq!(png_size(&png[..20]), None);
        assert_eq!(png_size(b"GIF89a................................"), None);
    }

    #[test]
    fn rejects_a_short_buffer() {
        assert!(encode_png(&Frame { width: 2, height: 2, rgba: vec![0; 4] }).is_err());
        assert!(encode_rgba(2, 2, &[0; 4]).is_err());
        assert_eq!(encode_rgba(1, 1, &[1, 2, 3, 4]), encode_png(&Frame { width: 1, height: 1, rgba: vec![1, 2, 3, 4] }));
    }

    #[test]
    fn i420_of_a_bt601_stream_is_read_with_its_matrix() {
        use crate::color::Matrix;
        for (yuv, rgb) in
            [((81, 90, 240), [255, 0, 0]), ((145, 54, 34), [0, 255, 0]), ((41, 240, 110), [0, 0, 255]), ((126, 128, 128), [128; 3])]
        {
            let f = super::from_i420(Matrix::Bt601, 3, 3, &[yuv.0; 9], &[yuv.1; 4], &[yuv.2; 4]).expect("planes");
            assert!(f.rgba.as_chunks::<4>().0.iter().all(|px| (0..3).all(|i| px[i].abs_diff(rgb[i]) <= 2)), "{rgb:?}: {:?}", &f.rgba[..4]);
        }
        assert!(super::from_i420(Matrix::Bt601, 2, 2, &[0; 3], &[0], &[0]).is_none(), "a short plane is refused");
    }

    #[test]
    fn i420_bt709_limited_range_gives_back_the_primaries() {
        // (Y, U, V) of white, black and BT.709 red, one pixel each in a 2x2 picture of one color.
        for (yuv, rgb) in [((235u8, 128u8, 128u8), [255u8, 255, 255]), ((16, 128, 128), [0, 0, 0]), ((63, 102, 240), [255, 0, 0])] {
            let f = from_i420_bt709(2, 2, &[yuv.0; 4], &[yuv.1], &[yuv.2]).expect("planes");
            for px in f.rgba.chunks(4) {
                assert!((0..3).all(|i| px[i].abs_diff(rgb[i]) <= 3) && px[3] == 255, "{yuv:?} gave {px:?}, wanted {rgb:?}");
            }
        }
        assert!(from_i420_bt709(2, 2, &[0; 3], &[0], &[0]).is_none(), "a short plane is refused");
        assert!(from_i420_bt709(0, 2, &[], &[], &[]).is_none(), "nothing to show");
    }

    #[test]
    fn every_i420_pixel_takes_its_own_samples() {
        for (w, h) in [(1usize, 1usize), (5, 3), (18, 4), (33, 7)] {
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let noise =
                |n: usize, seed: usize| -> Vec<u8> { (0..n).map(|i| ((i + seed).wrapping_mul(2_654_435_761) >> 11) as u8).collect() };
            let (y, u, v) = (noise(w * h, 1), noise(cw * ch, 1000), noise(cw * ch, 2000));
            let f = from_i420_bt709(w as u32, h as u32, &y, &u, &v).expect("planes");
            for (i, px) in f.rgba.as_chunks::<4>().0.iter().enumerate() {
                let (luma, at) = (y[i], i / w / 2 * cw + i % w / 2);
                let alone = from_i420_bt709(1, 1, &[luma], &[u[at]], &[v[at]]).expect("one pixel");
                assert_eq!(px[..], alone.rgba[..], "pixel {i} of {w}x{h}");
            }
        }
    }

    #[test]
    fn i420_sums_are_exact_in_sixteen_bits() {
        // Every luma against chroma across its range, ends included, with the sums in 32 bits.
        let chroma: Vec<u8> = (0..=255).step_by(5).collect();
        for &u in &chroma {
            for &v in &chroma {
                let y: Vec<u8> = (0..=255).collect();
                let f = from_i420_bt709(256, 1, &y, &[u; 128], &[v; 128]).expect("planes");
                for (px, &y) in f.rgba.as_chunks::<4>().0.iter().zip(&y) {
                    let (l, d, e) = (298 * (i32::from(y) - 16) + 128, i32::from(u) - 128, i32::from(v) - 128);
                    let want = [l + 459 * e, l - 55 * d - 136 * e, l + 541 * d].map(|sum| (sum >> 8).clamp(0, 255) as u8);
                    assert_eq!(px[..3], want, "y {y}, u {u}, v {v}");
                }
            }
        }
    }
}
