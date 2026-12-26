//! A PNG that [`crate::encode()`] wrote, back to pixels.

use crate::strips::{each, threads};
use crate::{FINAL_BLOCK, SIGNATURE, STRIPS, STRIPS_VERSION, ZLIB_HEADER};

/// A decoded picture: tightly packed RGBA, top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The pixels of a PNG this crate wrote, its strips read on several threads. `None` for anything
/// else, a damaged file included: a general reader then decodes it or says what is wrong. The file
/// is not trusted: a size its data can't fill is refused before memory is set aside for it.
pub fn decode(png: &[u8]) -> Option<Decoded> {
    let file = File::read(png)?;
    let (w, h) = (file.width as usize, file.height as usize);
    let line = w.checked_mul(file.channels)?.checked_add(1)?;
    let row = w.checked_mul(4)?;
    // Each strip's scanlines must be bytes its data can hold.
    for (i, strip) in file.strips.iter().enumerate() {
        let rows = file.rows.min(h - i * file.rows);
        if line.checked_mul(rows)? > strip.data.len().saturating_mul(MAX_RATIO) {
            return None;
        }
    }
    let mut rgba = vec![0; row.checked_mul(h)?];
    let jobs: Vec<_> = file.strips.iter().zip(rgba.chunks_mut(row.checked_mul(file.rows)?)).collect();
    let read = each(jobs, threads(), |(strip, out)| {
        let mut raw = vec![0; out.len() / row * line];
        strip.inflate(&mut raw)?;
        if file.channels == 3 { unfilter::<3>(&mut raw, out, line, row) } else { unfilter::<4>(&mut raw, out, line, row) }
    });
    read.into_iter().collect::<Option<Vec<()>>>()?;
    Some(Decoded { width: file.width, height: file.height, rgba })
}

/// Deflate's longest match, 258 bytes, takes at least two bits.
const MAX_RATIO: usize = 258 * 4;

/// The parts of a file laid out exactly as `encode` does.
struct File<'a> {
    width: u32,
    height: u32,
    /// 3 or 4 bytes a pixel.
    channels: usize,
    /// Rows in a strip.
    rows: usize,
    strips: Vec<Strip<'a>>,
}

struct Strip<'a> {
    /// The deflate blocks, without the zlib header.
    data: &'a [u8],
    /// The whole chunk but its length: the name, the data and the CRC-32 of both.
    checked: &'a [u8],
}

impl<'a> File<'a> {
    fn read(png: &'a [u8]) -> Option<Self> {
        let mut rest = png.strip_prefix(SIGNATURE)?;
        let header = Chunk::next(&mut rest, b"IHDR")?;
        let (&[w0, w1, w2, w3, h0, h1, h2, h3, 8, color, 0, 0, 0], true) = (<&[u8; 13]>::try_from(header.data).ok()?, header.intact())
        else {
            return None;
        };
        let (width, height) = (u32::from_be_bytes([w0, w1, w2, w3]), u32::from_be_bytes([h0, h1, h2, h3]));
        let channels = match color {
            2 => 3,
            6 => 4,
            _ => return None,
        };
        let cut = Chunk::next(&mut rest, STRIPS)?;
        let (&[STRIPS_VERSION, r0, r1, r2, r3], true) = (<&[u8; 5]>::try_from(cut.data).ok()?, cut.intact()) else {
            return None;
        };
        let rows = u32::from_be_bytes([r0, r1, r2, r3]);
        if width == 0 || height == 0 || rows == 0 || rows > height {
            return None;
        }
        // Not set aside from the count, which the file could make huge: a missing chunk ends the loop.
        let mut strips = Vec::new();
        for i in 0..height.div_ceil(rows) {
            let chunk = Chunk::next(&mut rest, b"IDAT")?;
            let data = if i == 0 { chunk.data.strip_prefix(&ZLIB_HEADER)? } else { chunk.data };
            strips.push(Strip { data, checked: chunk.checked });
        }
        let end = Chunk::next(&mut rest, b"IDAT")?;
        if end.data.len() != FINAL_BLOCK.len() + 4 || !end.data.starts_with(&FINAL_BLOCK) || !end.intact() {
            return None;
        }
        Chunk::next(&mut rest, b"IEND")?;
        Some(Self { width, height, channels, rows: rows as usize, strips })
    }
}

struct Chunk<'a> {
    data: &'a [u8],
    checked: &'a [u8],
}

impl<'a> Chunk<'a> {
    /// The next chunk, taken off `rest`, if it is a `name`.
    fn next(rest: &mut &'a [u8], name: &[u8; 4]) -> Option<Self> {
        let (len, after) = rest.split_first_chunk::<4>()?;
        let len = usize::try_from(u32::from_be_bytes(*len)).ok()?;
        let (checked, after) = after.split_at_checked(len.checked_add(8)?)?;
        *rest = after;
        let data = checked.strip_prefix(name)?;
        Some(Self { data: &data[..len], checked })
    }

    fn intact(&self) -> bool {
        intact(self.checked)
    }
}

/// Whether a chunk's CRC-32, its last four bytes, is that of the rest.
fn intact(checked: &[u8]) -> bool {
    checked.split_last_chunk::<4>().is_some_and(|(body, crc)| crc32fast::hash(body) == u32::from_be_bytes(*crc))
}

impl Strip<'_> {
    /// Fills `raw` with the strip's scanlines. `None` unless the data is undamaged, stands alone
    /// (no match reaches back into another strip) and is exactly that long.
    fn inflate(&self, raw: &mut [u8]) -> Option<()> {
        if !intact(self.checked) {
            return None;
        }
        let mut inflate = fdeflate::Decompressor::new();
        inflate.ignore_adler32();
        let mut made = 0;
        // A stream of its own: the header, the strip's blocks, and the end every strip's stream lacks.
        let mut end = [0; FINAL_BLOCK.len() + 4];
        end[..FINAL_BLOCK.len()].copy_from_slice(&FINAL_BLOCK);
        for (mut input, last) in [(&ZLIB_HEADER[..], false), (self.data, false), (&end[..], true)] {
            if inflate.is_done() {
                return None;
            }
            loop {
                let (used, wrote) = inflate.read(input, raw, made, last).ok()?;
                input = &input[used..];
                made += wrote;
                if inflate.is_done() || (used, wrote) == (0, 0) || (input.is_empty() && !last) {
                    break;
                }
            }
            if !input.is_empty() {
                return None;
            }
        }
        (inflate.is_done() && made == raw.len()).then_some(())
    }
}

/// Undoes the filters `encode` uses and writes the rows as RGBA. `None` at any other filter, or
/// where the strip's first row looks at the row above.
fn unfilter<const N: usize>(raw: &mut [u8], out: &mut [u8], line: usize, row: usize) -> Option<()> {
    let mut above: Option<&[u8]> = None;
    for (raw, out) in raw.chunks_exact_mut(line).zip(out.chunks_exact_mut(row)) {
        let (kind, now) = raw.split_first_mut()?;
        match (*kind, above) {
            (0, _) => {}
            (1, _) => {
                let mut left = [0u8; N];
                for px in now.as_chunks_mut::<N>().0 {
                    for (p, l) in px.iter_mut().zip(left) {
                        *p = p.wrapping_add(l);
                    }
                    left = *px;
                }
            }
            (2, Some(above)) => {
                for (p, a) in now.iter_mut().zip(above) {
                    *p = p.wrapping_add(*a);
                }
            }
            _ => return None,
        }
        if N == 4 {
            out.copy_from_slice(now);
        } else {
            for (d, p) in out.as_chunks_mut::<4>().0.iter_mut().zip(now.as_chunks::<N>().0) {
                *d = [p[0], p[1], p[2], 0xff];
            }
        }
        above = Some(now);
    }
    Some(())
}
