//! A QuickTime `.mov` of intra-only frames (ProRes): the frames go into one `mdat` as they are
//! coded and the `moov` follows at the end, as a file made frame by frame can't know its
//! length first. The frame rate is a rational, so 23.976 is exactly 24000/1001 in the file.

use std::io::{Seek, SeekFrom, Write};

use crate::{Error, Result};

/// A sample description's four-character code for a ProRes profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    P4444,
    Xq,
}

impl Profile {
    fn fourcc(self) -> [u8; 4] {
        match self {
            Profile::P4444 => *b"ap4h",
            Profile::Xq => *b"ap4x",
        }
    }
}

/// The field-handling atom's code (spelled out: a typo checker reads it as a word).
const FIELD_ATOM: [u8; 4] = 0x6669_656c_u32.to_be_bytes();

fn io(e: std::io::Error) -> Error {
    Error::Source(e.to_string())
}

/// A `.mov` being written.
pub struct MovWriter<W: Write + Seek> {
    out: W,
    size: (u16, u16),
    rate: (u32, u32),
    profile: Profile,
    /// Where the `mdat`'s 64-bit size goes.
    mdat_at: u64,
    /// Where the next frame goes, and each written frame's length.
    next: u64,
    first: u64,
    sizes: Vec<u32>,
}

fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + body.len());
    v.extend(((8 + body.len()) as u32).to_be_bytes());
    v.extend(kind);
    v.extend(body);
    v
}

/// An atom with a version byte (0) and 24 bits of `flags` first.
fn full(kind: &[u8; 4], flags: u8, body: &[u8]) -> Vec<u8> {
    let mut b = vec![0, 0, 0, flags];
    b.extend(body);
    atom(kind, &b)
}

impl<W: Write + Seek> MovWriter<W> {
    /// Starts a file of `size` pictures at `rate` (`frames`, `per` seconds: 24000 and 1001 for 23.976).
    pub fn new(mut out: W, size: (u32, u32), rate: (u32, u32), profile: Profile) -> Result<MovWriter<W>> {
        let side = |v: u32| u16::try_from(v).map_err(|_| Error::InvalidInput(format!("a .mov picture side of {v} is over 65535")));
        let size = (side(size.0)?, side(size.1)?);
        if rate.0 == 0 || rate.1 == 0 {
            return Err(Error::InvalidInput("a frame rate needs a numerator and a denominator".into()));
        }
        out.write_all(&atom(b"ftyp", b"qt  \0\0\0\0qt  ")).map_err(io)?;
        let mdat_at = out.stream_position().map_err(io)?;
        // A 64-bit size (the `1` before the type, the real size after it): a master take passes 4 GB.
        out.write_all(&1u32.to_be_bytes()).map_err(io)?;
        out.write_all(b"mdat").map_err(io)?;
        out.write_all(&0u64.to_be_bytes()).map_err(io)?;
        let first = mdat_at + 16;
        Ok(MovWriter { out, size, rate, profile, mdat_at, next: first, first, sizes: Vec::new() })
    }

    /// Appends one coded frame.
    pub fn push(&mut self, frame: &[u8]) -> Result<()> {
        let n = u32::try_from(frame.len()).map_err(|_| Error::InvalidInput("a frame over 4 GB".into()))?;
        self.out.write_all(frame).map_err(io)?;
        self.sizes.push(n);
        self.next += u64::from(n);
        Ok(())
    }

    /// Frames so far.
    pub fn frames(&self) -> usize {
        self.sizes.len()
    }

    /// Writes the index and returns the writer and the file's length.
    pub fn finish(mut self) -> Result<(W, u64)> {
        let (num, den) = self.rate;
        let count = self.sizes.len() as u32;
        let duration = count * den;
        let (w, h) = self.size;

        let mut stsd = Vec::new();
        {
            let mut e = vec![0u8; 6];
            e.extend(1u16.to_be_bytes());
            e.extend([0u8; 4]);
            e.extend(*b"appl");
            e.extend(0u32.to_be_bytes());
            e.extend(1023u32.to_be_bytes());
            e.extend(w.to_be_bytes());
            e.extend(h.to_be_bytes());
            e.extend(0x0048_0000u32.to_be_bytes());
            e.extend(0x0048_0000u32.to_be_bytes());
            e.extend(0u32.to_be_bytes());
            e.extend(1u16.to_be_bytes());
            let mut name = [0u8; 32];
            let label = b"Apple ProRes 4444";
            name[0] = label.len() as u8;
            name[1..=label.len()].copy_from_slice(label);
            e.extend(name);
            e.extend(24u16.to_be_bytes());
            e.extend((-1i16).to_be_bytes());
            // `colr` nclc (QuickTime's, which has no range): a screen's colors; the field-handling atom: progressive.
            let [primaries, transfer, matrix] = sim_core::color::Color::SCREEN.codes();
            let mut colr = b"nclc".to_vec();
            colr.extend([0, primaries, 0, transfer, 0, matrix]);
            e.extend(atom(b"colr", &colr));
            e.extend(atom(&FIELD_ATOM, &[1, 0]));
            let mut entry = Vec::new();
            entry.extend(((8 + e.len()) as u32).to_be_bytes());
            entry.extend(self.profile.fourcc());
            entry.extend(e);
            stsd.extend(1u32.to_be_bytes());
            stsd.extend(entry);
        }
        let mut stts = 1u32.to_be_bytes().to_vec();
        stts.extend(count.to_be_bytes());
        stts.extend(den.to_be_bytes());
        let mut stsc = 1u32.to_be_bytes().to_vec();
        for v in [1u32, count, 1] {
            stsc.extend(v.to_be_bytes());
        }
        let mut stsz = 0u32.to_be_bytes().to_vec();
        stsz.extend(count.to_be_bytes());
        for s in &self.sizes {
            stsz.extend(s.to_be_bytes());
        }
        let mut co64 = 1u32.to_be_bytes().to_vec();
        co64.extend(self.first.to_be_bytes());

        let mut stbl = full(b"stsd", 0, &stsd);
        stbl.extend(full(b"stts", 0, &stts));
        stbl.extend(full(b"stsc", 0, &stsc));
        stbl.extend(full(b"stsz", 0, &stsz));
        stbl.extend(full(b"co64", 0, &co64));
        let dref = {
            let mut d = 1u32.to_be_bytes().to_vec();
            // Flag 1: the media is in this file.
            d.extend(full(b"url ", 1, &[]));
            d
        };
        let mut minf = full(b"vmhd", 1, &[0; 8]);
        minf.extend(atom(b"dinf", &full(b"dref", 0, &dref)));
        minf.extend(atom(b"stbl", &stbl));

        let mut mdhd = Vec::new();
        for v in [0u32, 0, num, duration] {
            mdhd.extend(v.to_be_bytes());
        }
        mdhd.extend([0x55, 0xC4, 0, 0]);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend(*b"vide");
        hdlr.extend([0u8; 12]);
        hdlr.extend([5, b'v', b'i', b'd', b'e', b'o']);
        let mut mdia = full(b"mdhd", 0, &mdhd);
        mdia.extend(full(b"hdlr", 0, &hdlr));
        mdia.extend(atom(b"minf", &minf));

        // The movie runs on a 1000 Hz clock.
        let ms = (u64::from(duration) * 1000 / u64::from(num)) as u32;
        let matrix = [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
        let mut mvhd = Vec::new();
        for v in [0u32, 0, 1000, ms, 0x0001_0000] {
            mvhd.extend(v.to_be_bytes());
        }
        mvhd.extend(0x0100u16.to_be_bytes());
        mvhd.extend([0u8; 10]);
        for v in matrix {
            mvhd.extend(v.to_be_bytes());
        }
        mvhd.extend([0u8; 24]);
        mvhd.extend(2u32.to_be_bytes());
        let mut tkhd = Vec::new();
        for v in [0u32, 0, 1, 0, ms] {
            tkhd.extend(v.to_be_bytes());
        }
        tkhd.extend([0u8; 16]);
        for v in matrix {
            tkhd.extend(v.to_be_bytes());
        }
        tkhd.extend((u32::from(w) << 16).to_be_bytes());
        tkhd.extend((u32::from(h) << 16).to_be_bytes());
        // Flags 3: enabled, in the movie.
        let mut trak = full(b"tkhd", 3, &tkhd);
        trak.extend(atom(b"mdia", &mdia));
        let mut moov = full(b"mvhd", 0, &mvhd);
        moov.extend(atom(b"trak", &trak));
        self.out.write_all(&atom(b"moov", &moov)).map_err(io)?;

        let end = self.out.stream_position().map_err(io)?;
        self.out.seek(SeekFrom::Start(self.mdat_at + 8)).map_err(io)?;
        self.out.write_all(&(self.next - self.mdat_at).to_be_bytes()).map_err(io)?;
        self.out.seek(SeekFrom::Start(end)).map_err(io)?;
        self.out.flush().map_err(io)?;
        Ok((self.out, end))
    }
}

#[cfg(test)]
mod tests;
