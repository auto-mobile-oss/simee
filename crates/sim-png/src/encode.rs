//! Pixels to a PNG.

use crate::strips::{each, rows_per_strip, threads};
use crate::{FINAL_BLOCK, SIGNATURE, STRIPS, STRIPS_VERSION, ZLIB_HEADER};

/// Tightly packed 8-bit pixels, top row first.
#[derive(Clone, Copy, Debug)]
pub enum Pixels<'a> {
    Rgb(&'a [u8]),
    /// Written as RGB when every alpha byte is 0xff (25% fewer bytes to compress), else as RGBA.
    Rgba(&'a [u8]),
}

/// Why a picture can't be a PNG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A side is 0 or over 2^31 - 1, or the picture doesn't fit in memory.
    Size { width: u32, height: u32 },
    /// The pixels aren't as many as the size says.
    Length { want: usize, got: usize },
    /// The compressor failed, which writing to memory never does.
    Compress(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Size { width, height } => write!(f, "a PNG can't be {width}x{height}"),
            Self::Length { want, got } => write!(f, "{got} bytes of pixels, where the size needs {want}"),
            Self::Compress(why) => write!(f, "can't compress the picture: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// `pixels` as a PNG, favoring speed over size. The same picture gives the same bytes on every host.
pub fn encode(width: u32, height: u32, pixels: Pixels<'_>) -> Result<Vec<u8>, Error> {
    encode_on(threads(), width, height, pixels)
}

/// [`encode`] on up to `threads` threads, counting the caller's. The bytes don't depend on it.
pub fn encode_on(threads: usize, width: u32, height: u32, pixels: Pixels<'_>) -> Result<Vec<u8>, Error> {
    let too_large = Error::Size { width, height };
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(too_large);
    }
    let (src, channels) = match pixels {
        Pixels::Rgb(src) => (src, 3),
        Pixels::Rgba(src) => (src, 4),
    };
    let (w, h) = (width as usize, height as usize);
    let want = w.checked_mul(h).and_then(|n| n.checked_mul(channels)).ok_or(too_large)?;
    if src.len() != want {
        return Err(Error::Length { want, got: src.len() });
    }
    let rows = rows_per_strip(w, h);
    let picture = Picture { src, row: w * channels, rows };
    match pixels {
        Pixels::Rgb(_) => picture.write(threads, (width, height), Form::Rgb),
        Pixels::Rgba(_) => match picture.write(threads, (width, height), Form::RgbOfRgba) {
            // Real alpha, which no iOS or Android screen has: start again and keep it.
            Err(Stop::Alpha) => picture.write(threads, (width, height), Form::Rgba),
            done => done,
        },
    }
    .map_err(|stop| match stop {
        Stop::Alpha => Error::Compress("the alpha was not kept".into()),
        Stop::Failed(why) => Error::Compress(why),
    })
}

/// What a file's pixels are, and what they are made from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Rgb,
    Rgba,
    /// RGB out of opaque RGBA.
    RgbOfRgba,
}

/// Why a picture's file wasn't finished.
enum Stop {
    /// A pixel isn't opaque, so the file can't be RGB.
    Alpha,
    Failed(String),
}

struct Picture<'a> {
    src: &'a [u8],
    /// Bytes in a source row.
    row: usize,
    /// Rows in a strip.
    rows: usize,
}

/// One strip's finished `IDAT` chunk, and its share of the stream's Adler-32.
struct Strip {
    chunk: Vec<u8>,
    adler: u32,
    /// Bytes before compression.
    raw: usize,
}

impl Picture<'_> {
    fn write(&self, threads: usize, (width, height): (u32, u32), form: Form) -> Result<Vec<u8>, Stop> {
        let sources: Vec<(usize, &[u8])> = self.src.chunks(self.row * self.rows).enumerate().collect();
        let strips = each(sources, threads, |(i, src)| {
            let (raw, opaque) = filter(src, self.row, form);
            if opaque { compress(&raw, i == 0).map_err(|e| Stop::Failed(e.to_string())) } else { Err(Stop::Alpha) }
        });
        let strips = strips.into_iter().collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(strips.iter().map(|s| s.chunk.len()).sum::<usize>() + 128);
        out.extend_from_slice(SIGNATURE);
        let color = if form == Form::Rgba { 6 } else { 2 };
        let mut header = [0, 0, 0, 0, 0, 0, 0, 0, 8, color, 0, 0, 0];
        header[..4].copy_from_slice(&width.to_be_bytes());
        header[4..8].copy_from_slice(&height.to_be_bytes());
        chunk(&mut out, b"IHDR", &header);
        let mut cut = [STRIPS_VERSION, 0, 0, 0, 0];
        // No more than `height`, which is a u32.
        cut[1..].copy_from_slice(&(self.rows as u32).to_be_bytes());
        chunk(&mut out, STRIPS, &cut);
        let mut adler = 1;
        for strip in &strips {
            out.extend_from_slice(&strip.chunk);
            adler = join_adler(adler, strip.adler, strip.raw);
        }
        let mut end = [0; 9];
        end[..5].copy_from_slice(&FINAL_BLOCK);
        end[5..].copy_from_slice(&adler.to_be_bytes());
        chunk(&mut out, b"IDAT", &end);
        chunk(&mut out, b"IEND", &[]);
        Ok(out)
    }
}

/// A strip's rows as PNG scanlines, each a filter byte and the filtered pixels, and whether every
/// pixel was opaque (always, unless `form` drops the alpha). The first row is told from its left
/// neighbors (`Sub`), the rest from the row above (`Up`): no row needs another strip.
fn filter(src: &[u8], row: usize, form: Form) -> (Vec<u8>, bool) {
    let (line, pixel) = match form {
        Form::Rgb => (row, 3),
        Form::Rgba => (row, 4),
        Form::RgbOfRgba => (row / 4 * 3, 3),
    };
    let mut raw = vec![0; src.len() / row * (line + 1)];
    let lines = raw.chunks_exact_mut(line + 1);
    let mut alpha = 0xff;
    if form == Form::RgbOfRgba {
        let (mut above, mut now) = (vec![0; line], vec![0; line]);
        for (y, (src, out)) in src.chunks_exact(row).zip(lines).enumerate() {
            for (d, p) in now.as_chunks_mut::<3>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                *d = [p[0], p[1], p[2]];
                alpha &= p[3];
            }
            filter_row(out, &now, (y > 0).then_some(&above), pixel);
            std::mem::swap(&mut above, &mut now);
        }
    } else {
        let mut above = None;
        for (src, out) in src.chunks_exact(row).zip(lines) {
            filter_row(out, src, above, pixel);
            above = Some(src);
        }
    }
    (raw, alpha == 0xff)
}

fn filter_row(out: &mut [u8], now: &[u8], above: Option<&[u8]>, pixel: usize) {
    let Some((kind, out)) = out.split_first_mut() else { return };
    if let Some(above) = above {
        *kind = 2;
        for ((d, a), b) in out.iter_mut().zip(now).zip(above) {
            *d = a.wrapping_sub(*b);
        }
    } else {
        *kind = 1;
        out[..pixel].copy_from_slice(&now[..pixel]);
        for ((d, a), b) in out[pixel..].iter_mut().zip(&now[pixel..]).zip(now) {
            *d = a.wrapping_sub(*b);
        }
    }
}

/// Room for a chunk's length and name.
const CHUNK_HEAD: usize = 8;

/// `raw` as one `IDAT` chunk of whole deflate blocks that ends on a byte, so another can follow it.
/// The `first` one starts the zlib stream.
fn compress(raw: &[u8], first: bool) -> std::io::Result<Strip> {
    // fdeflate writes the zlib header itself. Only the first strip's may stay: the others start two
    // bytes early, and the chunk's head goes over it.
    let head = if first { CHUNK_HEAD } else { CHUNK_HEAD - ZLIB_HEADER.len() };
    let mut out = Vec::with_capacity(raw.len() / 2 + 128);
    out.resize(head, 0);
    let block = head + ZLIB_HEADER.len();
    let mut compressor = fdeflate::Compressor::new(out)?;
    compressor.write_data(raw)?;
    let mut out = compressor.finish()?;

    let mut adler = [0; 4];
    adler.copy_from_slice(&out[out.len() - 4..]);
    out.truncate(out.len() - 4);
    if out.len() - block > raw.len() + raw.len().div_ceil(STORED) * 5 {
        // Noise: smaller as it is.
        out.truncate(block);
        for part in raw.chunks(STORED) {
            // At most 65,535.
            let len = part.len() as u16;
            out.push(0);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(part);
        }
    } else {
        join_after(&mut out, block);
    }

    // A strip is at most 2^31 bytes of rows only for a picture of gigabytes; say so rather than wrap.
    let len = u32::try_from(out.len() - CHUNK_HEAD).ok().filter(|n| *n <= i32::MAX as u32);
    let len = len.ok_or_else(|| std::io::Error::other("a strip is over 2 GB"))?;
    out[..4].copy_from_slice(&len.to_be_bytes());
    out[4..CHUNK_HEAD].copy_from_slice(b"IDAT");
    let crc = crc32fast::hash(&out[4..]);
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(Strip { chunk: out, adler: u32::from_be_bytes(adler), raw: raw.len() })
}

/// The most bytes a stored deflate block holds.
const STORED: usize = 65_535;

/// Makes the one block fdeflate wrote at `block`, the last thing in `out`, one that others follow.
///
/// fdeflate marks its block final and pads it to a byte with zero bits, and has no call to do
/// otherwise. The block's last code, end-of-block, ends in a 1 bit, so the last 1 bit in `out` is
/// where the block stops. An empty stored block after it (three zero bits, padding, then its length
/// of 0 and the complement) brings the stream back to a byte. The workspace pins fdeflate's version
/// for this, and the tests read every shape of ending back.
fn join_after(out: &mut Vec<u8>, block: usize) {
    out[block] &= !1;
    while out.len() > block + 1 && out.last() == Some(&0) {
        out.pop();
    }
    if out.last().is_some_and(|b| b.leading_zeros() < 3) {
        out.push(0);
    }
    out.extend_from_slice(&[0, 0, 0xff, 0xff]);
}

/// The Adler-32 of two runs of bytes one after the other, from each one's own and the second's length.
fn join_adler(a: u32, b: u32, b_len: usize) -> u32 {
    const BASE: u64 = 65_521;
    let (a1, a2) = (u64::from(a & 0xffff), u64::from(a >> 16));
    let (b1, b2) = (u64::from(b & 0xffff), u64::from(b >> 16));
    let len = b_len as u64 % BASE;
    // Each sum starts at 1, not 0, so the second run's 1 is counted twice.
    let low = (a1 + b1 + BASE - 1) % BASE;
    let high = (a2 + b2 + len * (a1 + BASE - 1)) % BASE;
    // Both are under 65,521.
    (high << 16 | low) as u32
}

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    // Only for the short chunks: header, strips, the stream's end.
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    let crc = crc32fast::hash(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_checksums_equal_one_over_the_whole() {
        let adler = |d: &[u8]| {
            let z = fdeflate::compress_to_vec(d);
            u32::from_be_bytes([z[z.len() - 4], z[z.len() - 3], z[z.len() - 2], z[z.len() - 1]])
        };
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        for cut in [0, 1, 7, 65_520, 65_521, 65_522, 131_042, 199_999, 200_000] {
            let (a, b) = bytes.split_at(cut);
            assert_eq!(join_adler(adler(a), adler(b), b.len()), adler(&bytes), "cut at {cut}");
        }
        assert_eq!(join_adler(1, adler(&bytes), bytes.len()), adler(&bytes));
        let high = vec![0xff; 140_000];
        assert_eq!(join_adler(adler(&high[..70_000]), adler(&high[70_000..]), 70_000), adler(&high));
    }
}
