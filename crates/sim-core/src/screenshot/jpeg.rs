//! A JPEG encoded in bands on several threads (#5152).
//!
//! JPEG allows a restart marker every so many blocks: there the predictors go back to zero and the
//! bits start on a new byte, so what follows doesn't depend on what came before. The picture is cut
//! into bands of rows one restart interval long, each is encoded alone, and their scans are joined
//! with the markers between them. The file is byte for byte what `jpeg-encoder` writes on one
//! thread with the same restart interval, and every JPEG reader opens it.

use sim_png::strips;

/// Encodes 8-bit RGBA rows, alpha dropped, on up to `threads` threads.
pub(super) fn encode(rgba: &[u8], width: u16, height: u16, quality: u8, threads: usize) -> Result<Vec<u8>, String> {
    let (w, h) = (usize::from(width), usize::from(height));
    let Some(rgba) = rgba.get(..w * h * 4) else {
        return Err(format!("a {w}x{h} picture holds {} bytes, not {}", rgba.len(), w * h * 4));
    };
    let (rows, interval) = band(w, h, quality);
    if rows >= h {
        return one(rgba, width, height, quality, None);
    }
    let bands = strips::each(rgba.chunks(rows * w * 4).collect(), threads, |band: &[u8]| {
        // At most `height` rows, so it fits.
        one(band, width, (band.len() / (w * 4)) as u16, quality, Some(interval))
    });
    join(&bands.into_iter().collect::<Result<Vec<_>, _>>()?, height).ok_or_else(|| "the JPEG encoder wrote a file simee can't read".into())
}

/// Rows in each band but perhaps the last, and the blocks (MCUs) they hold: the restart interval.
/// They depend on the picture's size and quality alone, so one screen always makes the same file.
fn band(w: usize, h: usize, quality: u8) -> (usize, u16) {
    // `jpeg-encoder` halves the chroma below quality 90, and a block then covers 16 pixels, not 8.
    let block = if quality < 90 { 16 } else { 8 };
    let across = w.div_ceil(block);
    // The interval is a u16. A row has at most 8,192 blocks, so at least 7 rows of them fit.
    let most = usize::from(u16::MAX) / across;
    let down = strips::rows_per_strip(w, h).div_ceil(block).min(most);
    (down * block, (down * across) as u16)
}

fn one(rgba: &[u8], width: u16, height: u16, quality: u8, interval: Option<u16>) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(rgba.len() / 16 + 1024);
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, quality);
    // Written in the header. A band is one interval long, so it has no marker inside.
    encoder.set_restart_interval(interval.unwrap_or(0));
    encoder.encode_image(Rgba { rgba, width, height }).map_err(|e| e.to_string())?;
    Ok(out)
}

/// The picture as `jpeg-encoder` reads it. Its own reader converts and pushes one pixel at a time;
/// a pass over a whole row is a shape the compiler turns into vector code.
struct Rgba<'a> {
    rgba: &'a [u8],
    width: u16,
    height: u16,
}

impl jpeg_encoder::ImageBuffer for Rgba<'_> {
    fn get_jpeg_color_type(&self) -> jpeg_encoder::JpegColorType {
        jpeg_encoder::JpegColorType::Ycbcr
    }

    fn width(&self) -> u16 {
        self.width
    }

    fn height(&self) -> u16 {
        self.height
    }

    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        let w = usize::from(self.width);
        let row = self.rgba[usize::from(y) * w * 4..][..w * 4].as_chunks::<4>().0;
        let [luma, cb, cr, _] = buffers;
        // Rows are added after those already there.
        let at = luma.len();
        for plane in [&mut *luma, &mut *cb, &mut *cr] {
            plane.resize(at + w, 0);
        }
        let planes = luma[at..].iter_mut().zip(&mut cb[at..]).zip(&mut cr[at..]);
        for (p, ((luma, cb), cr)) in row.iter().zip(planes) {
            // `jpeg_encoder::rgb_to_ycbcr`'s sums, 65,536 to a level.
            let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
            *luma = ((19595 * r + 38470 * g + 7471 * b + 0x7fff) >> 16) as u8;
            *cb = ((32768 * b - 11059 * r - 21709 * g + (128 << 16) + 0x7fff) >> 16) as u8;
            *cr = ((32768 * r - 27439 * g - 5329 * b + (128 << 16) + 0x7fff) >> 16) as u8;
        }
    }
}

/// The bands as one picture `height` rows high: the first one's header with that height, then every
/// scan, with `RST0` to `RST7` in turn between them. `None` if a band isn't laid out as expected.
fn join(bands: &[Vec<u8>], height: u16) -> Option<Vec<u8>> {
    let (first, _) = parts(bands.first()?)?;
    let mut out = Vec::with_capacity(bands.iter().map(|b| b.len() + 2).sum());
    out.extend_from_slice(&bands[0][..first.scan]);
    out.get_mut(first.height..first.height + 2)?.copy_from_slice(&height.to_be_bytes());
    for (i, band) in bands.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(&[0xff, 0xd0 + ((i - 1) % 8) as u8]);
        }
        out.extend_from_slice(parts(band)?.1);
    }
    out.extend_from_slice(&[0xff, 0xd9]);
    Some(out)
}

/// Where a JPEG's header keeps the picture's height, and where its scan starts.
struct Header {
    height: usize,
    scan: usize,
}

/// A baseline JPEG's header, and its scan without the end marker.
fn parts(jpeg: &[u8]) -> Option<(Header, &[u8])> {
    // Two bytes start the file. Each segment after it is 0xff, its kind and a length that counts
    // itself; the scan follows the start-of-scan segment.
    let mut at = 2;
    let mut height = None;
    loop {
        let &[0xff, kind, hi, lo] = jpeg.get(at..at + 4)? else { return None };
        if kind == 0xc0 {
            // The length and the sample precision come first.
            height = Some(at + 5);
        }
        at += 2 + usize::from(u16::from_be_bytes([hi, lo]));
        if kind == 0xda {
            let scan = jpeg.get(at..)?.strip_suffix(&[0xff, 0xd9])?;
            return Some((Header { height: height?, scan: at }, scan));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;

    /// A gradient with noise and flat tiles: blocks of every kind.
    fn picture(w: usize, h: usize) -> Vec<u8> {
        (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let n = i.wrapping_mul(2_654_435_761) >> 13;
                if (x / 40 + y / 40) % 3 == 0 { [240, 240, 245, 255] } else { [(x + n % 9) as u8, (y / 2) as u8, (n % 60) as u8, 255] }
            })
            .collect()
    }

    fn decode(jpeg: &[u8]) -> (usize, usize, Vec<u8>) {
        let mut decoder = JpegDecoder::new(ZCursor::new(jpeg));
        let pixels = decoder.decode().expect("decode");
        let (w, h) = decoder.dimensions().expect("size");
        (w, h, pixels)
    }

    #[test]
    fn bands_make_the_file_one_thread_makes_and_the_same_pixels() {
        // Sizes on and off the block grid, one with a last band of a single row.
        std::thread::scope(|scope| {
            for (w, h) in [(600, 1300), (601, 1299), (1400, 785), (333, 1185)] {
                scope.spawn(move || {
                    let rgba = picture(w, h);
                    let (width, height) = (w as u16, h as u16);
                    for quality in [20, 80, 90, 100] {
                        let (rows, interval) = band(w, h, quality);
                        assert!(rows < h, "{w}x{h} is cut");
                        let banded = encode(&rgba, width, height, quality, 4).expect("banded");
                        assert!(banded == encode(&rgba, width, height, quality, 1).expect("one thread"), "{w}x{h} q{quality}");
                        assert!(banded == one(&rgba, width, height, quality, Some(interval)).expect("restarts"), "{w}x{h} q{quality}");
                        let plain = one(&rgba, width, height, quality, None).expect("plain");
                        assert!(decode(&banded) == decode(&plain), "{w}x{h} q{quality}");
                        assert!(banded.len() < plain.len() + 200, "{} against {}", banded.len(), plain.len());
                    }
                });
            }
        });
    }

    #[test]
    fn the_file_is_the_one_the_encoders_own_reader_makes() {
        for (w, h) in [(1u16, 1u16), (17, 9), (333, 185)] {
            let rgba = picture(w.into(), h.into());
            for quality in [20, 80, 90, 100] {
                let mut plain = Vec::new();
                let encoder = jpeg_encoder::Encoder::new(&mut plain, quality);
                encoder.encode(&rgba, w, h, jpeg_encoder::ColorType::Rgba).expect("plain");
                assert!(one(&rgba, w, h, quality, None) == Ok(plain), "{w}x{h} q{quality}");
            }
        }
    }

    #[test]
    fn every_color_converts_as_the_encoder_converts_it() {
        use jpeg_encoder::ImageBuffer as _;
        // Every 5th level of red, green and blue, 0 and 255 among them, as one row.
        let levels = || (0..=255u8).step_by(5);
        let rgba: Vec<u8> = levels().flat_map(|r| levels().flat_map(move |g| levels().flat_map(move |b| [r, g, b, 9]))).collect();
        for (i, row) in rgba.chunks(52 * 52 * 4).enumerate() {
            let mut planes: [Vec<u8>; 4] = Default::default();
            Rgba { rgba: row, width: 52 * 52, height: 1 }.fill_buffers(0, &mut planes);
            for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
                assert_eq!((planes[0][x], planes[1][x], planes[2][x]), jpeg_encoder::rgb_to_ycbcr(p[0], p[1], p[2]), "row {i}: {p:?}");
            }
        }
    }

    #[test]
    fn a_small_picture_is_one_band() {
        let rgba = picture(300, 200);
        assert_eq!(encode(&rgba, 300, 200, 80, 4), one(&rgba, 300, 200, 80, None));
    }

    #[test]
    fn a_band_ends_on_a_block_and_its_interval_fits() {
        for (w, h) in [(1206, 2622), (1668, 2420), (1, 65_535), (65_535, 1), (65_535, 4_000), (30_000, 30_000), (9, 9)] {
            for (quality, block) in [(80, 16), (90, 8)] {
                let (rows, interval) = band(w, h, quality);
                assert!(rows > 0 && rows % block == 0, "{w}x{h}: {rows}");
                assert_eq!(usize::from(interval), w.div_ceil(block) * rows / block, "{w}x{h}");
            }
        }
        assert_eq!(2622usize.div_ceil(band(1206, 2622, 80).0), 8);
        assert_eq!(1200usize.div_ceil(band(540, 1200, 80).0), 4);
    }

    /// Medians of 15 at quality 80, on PNGs named in `SIMEE_BENCH_PNGS` (separated by commas) or a
    /// made-up phone screen: `cargo test -p simee-core --release --lib jpeg::tests::bench -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timing, not a check: run it by hand with --release"]
    fn bench_threads() {
        let named = std::env::var("SIMEE_BENCH_PNGS").unwrap_or_default();
        let mut screens: Vec<(String, usize, usize, Vec<u8>)> = Vec::new();
        for path in named.split(',').filter(|p| !p.is_empty()) {
            let f = crate::frame::decode_png(&std::fs::read(path).expect("read")).expect("png");
            screens.push((path.to_owned(), f.width as usize, f.height as usize, f.rgba));
        }
        if screens.is_empty() {
            screens.push(("made up".into(), 1206, 2622, picture(1206, 2622)));
        }
        for (name, w, h, rgba) in &screens {
            let (width, height) = (*w as u16, *h as u16);
            let mut runs: [Vec<f64>; 4] = Default::default();
            let mut bytes = [0; 4];
            for _ in 0..15 {
                for (k, threads) in [0, 1, 4, 8].into_iter().enumerate() {
                    let start = std::time::Instant::now();
                    let jpeg = if threads == 0 { one(rgba, width, height, 80, None) } else { encode(rgba, width, height, 80, threads) };
                    bytes[k] = std::hint::black_box(jpeg.expect("encode")).len();
                    runs[k].push(start.elapsed().as_secs_f64() * 1000.0);
                }
            }
            let ms = runs.map(|mut r| {
                r.sort_by(f64::total_cmp);
                r[7]
            });
            println!(
                "BENCH {name} {w}x{h}: whole {:.2} ms, bands on 1 thread {:.2}, on 4 {:.2}, on 8 {:.2}; {} and {} bytes",
                ms[0], ms[1], ms[2], ms[3], bytes[0], bytes[2]
            );
        }
    }

    #[test]
    fn a_short_buffer_or_a_strange_file_is_refused() {
        assert!(encode(&[0; 15], 2, 2, 80, 4).is_err());
        assert_eq!(join(&[], 8), None);
        for bad in [&b""[..], b"\xff\xd8", b"\xff\xd8\xff\xda\0\x02\xff", b"\xff\xd8\xff\xda\xff\xff\xff\xd9"] {
            assert_eq!(join(&[bad.to_vec()], 8), None, "{bad:?}");
        }
    }
}
