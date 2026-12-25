//! Round trips through this crate's reader and the `png` crate's, and files neither should trust.

use super::*;

/// xorshift64: the same pictures on every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// An opaque picture of blocks of flat color, gradients and noise, `noise` of 8 parts noise.
fn picture(random: &mut Random, width: usize, height: usize, noise: usize) -> Vec<u8> {
    let kinds: Vec<(bool, [u8; 3])> =
        (0..64).map(|_| (random.below(8) < noise, [random.next() as u8, random.next() as u8, random.next() as u8])).collect();
    (0..width * height)
        .flat_map(|i| {
            let (x, y) = (i % width, i / width);
            let (noisy, [r, g, b]) = kinds[(y / 37 % 8) * 8 + x / 41 % 8];
            if noisy {
                let v = random.next();
                [v as u8, (v >> 8) as u8, (v >> 16) as u8, 0xff]
            } else {
                [r.wrapping_add((y / 3) as u8), g, b.wrapping_add((x / 5) as u8), 0xff]
            }
        })
        .collect()
}

/// The `png` crate's reading, as RGBA.
fn other_reader(file: &[u8]) -> Result<(u32, u32, png::ColorType, Vec<u8>), png::DecodingError> {
    // Off by default there; here it checks the joined Adler-32.
    let mut options = png::DecodeOptions::default();
    options.set_ignore_adler32(false);
    let mut decoder = png::Decoder::new_with_options(std::io::Cursor::new(file), options);
    decoder.set_transformations(png::Transformations::IDENTITY);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0; reader.output_buffer_size().expect("size")];
    let info = reader.next_frame(&mut buf)?;
    reader.finish()?;
    buf.truncate(info.buffer_size());
    if info.color_type == png::ColorType::Rgb {
        buf = buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 0xff]).collect();
    }
    Ok((info.width, info.height, info.color_type, buf))
}

#[test]
fn every_size_and_kind_of_picture_reads_back_exactly_in_both_readers() {
    let mut random = Random(88_172_645_463_325_252);
    let sizes = [(1, 1), (1, 900), (900, 1), (2, 3), (61, 37), (640, 480), (1023, 511), (540, 1200)];
    for (w, h) in sizes {
        for noise in [0, 1, 8] {
            let rgba = picture(&mut random, w, h, noise);
            let (width, height) = (w as u32, h as u32);
            let file = encode(width, height, Pixels::Rgba(&rgba)).expect("encode");
            let what = format!("{w}x{h}, noise {noise}");
            assert_eq!(decode(&file), Some(Decoded { width, height, rgba: rgba.clone() }), "{what}");
            assert_eq!(other_reader(&file).expect(&what), (width, height, png::ColorType::Rgb, rgba.clone()), "{what}");
            for threads in [0, 1, 3, 16] {
                assert!(encode_on(threads, width, height, Pixels::Rgba(&rgba)) == Ok(file.clone()), "{what} on {threads} threads");
            }
            let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            assert!(encode(width, height, Pixels::Rgb(&rgb)) == Ok(file), "{what} from RGB");
        }
    }
}

#[test]
fn many_block_endings_join() {
    // Each width ends the strip's last code at another bit; short pictures reach every one.
    let mut random = Random(7);
    for n in 0..3000 {
        let (w, h) = (1 + n % 97, 1 + n % 5);
        let rgba = picture(&mut random, w, h, n % 9);
        let file = encode(w as u32, h as u32, Pixels::Rgba(&rgba)).expect("encode");
        assert_eq!(other_reader(&file).expect("reads").3, rgba, "{n}: {w}x{h}");
        assert_eq!(decode(&file).expect("reads").rgba, rgba, "{n}: {w}x{h}");
    }
}

#[test]
fn one_pixel_that_is_not_opaque_keeps_the_alpha() {
    let mut random = Random(3);
    let (w, h) = (700, 900);
    for at in [0, 333_333, w * h - 1] {
        let mut rgba = picture(&mut random, w, h, 1);
        rgba[at * 4 + 3] = 0x7f;
        let file = encode(w as u32, h as u32, Pixels::Rgba(&rgba)).expect("encode");
        let (.., color, pixels) = other_reader(&file).expect("reads");
        assert_eq!(color, png::ColorType::Rgba);
        assert!(pixels == rgba && decode(&file).expect("reads").rgba == rgba);
    }
}

#[test]
fn noise_is_stored_so_a_file_never_outgrows_its_pixels() {
    let mut random = Random(11);
    let rgba = picture(&mut random, 800, 800, 8);
    let file = encode(800, 800, Pixels::Rgba(&rgba)).expect("encode");
    assert!(file.len() < 800 * 800 * 3 + 800 + 1000, "{}", file.len());
}

#[test]
fn a_wrong_size_or_length_is_refused() {
    assert_eq!(encode(0, 4, Pixels::Rgb(&[])), Err(Error::Size { width: 0, height: 4 }));
    assert_eq!(encode(4, 0, Pixels::Rgb(&[])), Err(Error::Size { width: 4, height: 0 }));
    assert!(encode(u32::MAX, 1, Pixels::Rgb(&[])).is_err());
    assert!(encode(i32::MAX as u32, i32::MAX as u32, Pixels::Rgba(&[])).is_err());
    let short = encode(2, 2, Pixels::Rgba(&[0; 4])).expect_err("short");
    assert_eq!(short, Error::Length { want: 16, got: 4 });
    assert_eq!(short.to_string(), "4 bytes of pixels, where the size needs 16");
}

/// The file with chunk `name` (its first) replaced by `data`, the CRC made right again.
fn with_chunk(file: &[u8], name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let at = file.windows(4).position(|w| w == name).expect("chunk") - 4;
    let len = u32::from_be_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]]) as usize;
    let mut out = file[..at].to_vec();
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let body = [&name[..], data].concat();
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
    out.extend_from_slice(&file[at + 12 + len..]);
    out
}

#[test]
fn a_file_that_lies_about_its_strips_is_left_to_another_reader() {
    let rgba = picture(&mut Random(5), 600, 900, 1);
    let file = encode(600, 900, Pixels::Rgba(&rgba)).expect("encode");
    assert!(decode(&file).is_some());
    for rows in [0u32, 1, 100, 224, 226, 899, 901, u32::MAX] {
        let lie = with_chunk(&file, STRIPS, &[&[STRIPS_VERSION][..], &rows.to_be_bytes()].concat());
        assert_eq!(decode(&lie), None, "{rows} rows");
        assert_eq!(other_reader(&lie).expect("still a PNG").3, rgba, "{rows} rows");
    }
    assert_eq!(decode(&with_chunk(&file, STRIPS, &[2, 0, 0, 0, 225])), None, "a later version");
    // A huge picture over the same few bytes is refused before any memory is set aside for it.
    let mut header = [0x7f, 0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 8, 2, 0, 0, 0];
    assert_eq!(decode(&with_chunk(&file, b"IHDR", &header)), None);
    header[..8].copy_from_slice(&[0, 0, 0x40, 0, 0, 0, 3, 0x84]);
    assert_eq!(decode(&with_chunk(&file, b"IHDR", &header)), None);
}

#[test]
fn a_plain_png_is_left_to_another_reader() {
    let mut plain = Vec::new();
    let mut encoder = png::Encoder::new(&mut plain, 2, 2);
    encoder.set_color(png::ColorType::Rgb);
    encoder.write_header().and_then(|mut w| w.write_image_data(&[9; 12])).expect("write");
    assert_eq!(decode(&plain), None);
    assert_eq!(decode(b""), None);
    assert_eq!(decode(b"GIF89a"), None);
}

#[test]
fn a_damaged_file_never_panics_or_gives_wrong_pixels() {
    let mut random = Random(99);
    let rgba = picture(&mut random, 600, 460, 1);
    let file = encode(600, 460, Pixels::Rgba(&rgba)).expect("encode");
    for _ in 0..400 {
        let mut bad = file.clone();
        if random.below(4) == 0 {
            bad.truncate(random.below(file.len()));
        } else {
            for _ in 0..1 + random.below(3) {
                let at = random.below(bad.len());
                bad[at] ^= 1 << random.below(8);
            }
        }
        // Two flips can undo each other; then it is the same file.
        assert!(bad == file || decode(&bad).is_none_or(|d| d.rgba == rgba));
    }
}

#[test]
fn damage_under_a_correct_crc_never_panics() {
    // What a hostile file can do: every checksum right, the compressed data anything.
    let mut random = Random(1234);
    let rgba = picture(&mut random, 90, 80, 1);
    let file = encode(90, 80, Pixels::Rgba(&rgba)).expect("encode");
    let at = file.windows(4).position(|w| w == b"IDAT").expect("IDAT");
    let len = u32::from_be_bytes([file[at - 4], file[at - 3], file[at - 2], file[at - 1]]) as usize;
    for _ in 0..3000 {
        let mut data = file[at + 4..at + 4 + len].to_vec();
        for _ in 0..1 + random.below(4) {
            let i = random.below(data.len());
            data[i] = random.next() as u8;
        }
        if let Some(d) = decode(&with_chunk(&file, b"IDAT", &data)) {
            assert_eq!((d.width, d.height, d.rgba.len()), (90, 80, 90 * 80 * 4));
        }
    }
}
