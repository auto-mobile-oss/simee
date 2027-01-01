//! One progressive MP4 (`ftyp`, `moov`, `mdat`, in that order, so a player starts before the whole
//! file is there) out of the recording's fragmented segments (#4771): the samples as they are, no
//! re-encode, and one sample table in place of a `moof` each. [`header`] writes everything in front
//! of the first sample's bytes; the caller then copies the samples in order. Pure: no I/O.

use crate::fmp4::{self, bx, cat, full, matrix};
use crate::fmp4_read::Init;

/// Ticks a second of `mvhd` and `tkhd`; the track keeps the segments' own timescale.
const MOVIE_TIMESCALE: u64 = 1000;

/// One sample of the file: when it is shown (in the track's ticks), its bytes and whether it is an IDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub ticks: u64,
    pub size: u32,
    pub keyframe: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Error {}

/// Everything before the samples: `ftyp`, `moov` and `mdat`'s own header. `frames` are in order and
/// start at an IDR; the first is shown at 0 and the last until `end_ticks` (at least a tick).
/// `chunks` is how many frames each run of the file holds (a recording's segments), summing to
/// `frames.len()`.
pub fn header(init: &Init, frames: &[Frame], chunks: &[usize], end_ticks: u64) -> Result<Vec<u8>, Error> {
    let first = frames.first().ok_or(Error("an MP4 needs at least one frame"))?;
    if !first.keyframe {
        return Err(Error("an MP4 must start at a keyframe"));
    }
    if init.length_size != 4 {
        return Err(Error("the segments' NAL units don't have 4-byte lengths"));
    }
    if chunks.iter().sum::<usize>() != frames.len() || chunks.contains(&0) {
        return Err(Error("the chunks don't add up to the frames"));
    }
    let durations = durations(frames, end_ticks)?;
    let payload: u64 = frames.iter().map(|f| u64::from(f.size)).sum();
    // The offsets are absolute, so they need the header's length, which only depends on their width:
    // written once with zeros to measure it.
    let wide = payload > u64::from(u32::MAX) - 64 * 1024 * 1024;
    let mdat = if wide { 16 } else { 8 };
    let build = |base: u64| {
        let mut at = base;
        let mut rest = frames.iter();
        let offsets: Vec<u64> = chunks
            .iter()
            .map(|&n| {
                let here = at;
                at += rest.by_ref().take(n).map(|f| u64::from(f.size)).sum::<u64>();
                here
            })
            .collect();
        moov(init, frames, &durations, chunks, &offsets, wide)
    };
    let ftyp = bx(b"ftyp", [b"isom".as_slice(), &0x200u32.to_be_bytes(), b"isom", b"iso2", b"avc1", b"mp41"].concat());
    let base = (ftyp.len() + build(0)?.len() + mdat) as u64;
    if !wide && base + payload > u64::from(u32::MAX) {
        return Err(Error("the MP4's sample table is too large"));
    }
    let mut out = [ftyp, build(base)?].concat();
    if wide {
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(b"mdat");
        out.extend_from_slice(&(payload + 16).to_be_bytes());
    } else {
        out.extend_from_slice(&((payload + 8) as u32).to_be_bytes());
        out.extend_from_slice(b"mdat");
    }
    Ok(out)
}

/// How long each frame is shown: until the next one, and the last until `end_ticks`.
fn durations(frames: &[Frame], end_ticks: u64) -> Result<Vec<u32>, Error> {
    let nexts = frames.iter().skip(1).map(|f| Some(f.ticks)).chain([None]);
    frames
        .iter()
        .zip(nexts)
        .map(|(f, next)| {
            let d = match next {
                Some(next) => next.checked_sub(f.ticks).ok_or(Error("a frame's time goes backwards"))?,
                None => end_ticks.saturating_sub(f.ticks).max(1),
            };
            u32::try_from(d).map_err(|_| Error("a frame is shown for too long for an MP4"))
        })
        .collect()
}

/// Equal neighbors as `(count, value)`.
fn runs(values: impl Iterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for v in values {
        match out.last_mut() {
            Some((n, last)) if *last == v => *n += 1,
            _ => out.push((1, v)),
        }
    }
    out
}

/// A table box: version and flags, the number of entries, the entries.
fn table(kind: &[u8; 4], entries: usize, body: Vec<u8>) -> Vec<u8> {
    full(kind, 0, 0, [(entries as u32).to_be_bytes().to_vec(), body].concat())
}

fn moov(init: &Init, frames: &[Frame], durations: &[u32], chunks: &[usize], offsets: &[u64], wide: bool) -> Result<Vec<u8>, Error> {
    let (Ok(width), Ok(height)) = (u16::try_from(init.width), u16::try_from(init.height)) else {
        return Err(Error("the picture is too large for an MP4"));
    };
    let timescale = init.timescale.max(1);
    let total: u64 = durations.iter().map(|&d| u64::from(d)).sum();
    let movie = u32::try_from(total.saturating_mul(MOVIE_TIMESCALE).div_ceil(u64::from(timescale))).unwrap_or(u32::MAX);

    let entry = fmp4::avc1_entry(width, height, &init.sps, &init.pps).ok_or(Error("a malformed SPS or PPS"))?;
    let stts = runs(durations.iter().copied());
    let stsc = runs(chunks.iter().map(|&n| n as u32));
    let mut next_chunk = 1u32;
    let mut stsc_body = Vec::new();
    for &(n, per_chunk) in &stsc {
        for v in [next_chunk, per_chunk, 1] {
            stsc_body.extend_from_slice(&v.to_be_bytes());
        }
        next_chunk += n;
    }
    let keys: Vec<u8> = (1u32..).zip(frames).filter(|(_, f)| f.keyframe).flat_map(|(i, _)| i.to_be_bytes()).collect();
    let mut stsz = 0u32.to_be_bytes().to_vec();
    stsz.extend_from_slice(&(frames.len() as u32).to_be_bytes());
    stsz.extend(frames.iter().flat_map(|f| f.size.to_be_bytes()));
    let chunk_offsets = if wide {
        table(b"co64", offsets.len(), offsets.iter().flat_map(|o| o.to_be_bytes()).collect())
    } else {
        table(b"stco", offsets.len(), offsets.iter().flat_map(|&o| (o as u32).to_be_bytes()).collect())
    };
    let stbl = bx(
        b"stbl",
        cat(vec![
            table(b"stsd", 1, entry),
            table(b"stts", stts.len(), stts.iter().flat_map(|&(n, d)| [n.to_be_bytes(), d.to_be_bytes()].concat()).collect()),
            table(b"stss", keys.len() / 4, keys),
            table(b"stsc", stsc.len(), stsc_body),
            full(b"stsz", 0, 0, stsz),
            chunk_offsets,
        ]),
    );
    let minf = fmp4::video_minf(stbl);

    // Version 1: 64-bit times, since a long recording at 90 kHz outgrows 32 bits.
    let mut mdhd = vec![0; 16];
    mdhd.extend_from_slice(&timescale.to_be_bytes());
    mdhd.extend_from_slice(&total.to_be_bytes());
    mdhd.extend_from_slice(&0x55c4u16.to_be_bytes()); // "und"
    mdhd.extend_from_slice(&[0, 0]);
    let mdia = bx(b"mdia", cat(vec![full(b"mdhd", 1, 0, mdhd), fmp4::video_hdlr(), minf]));
    let trak = bx(b"trak", cat(vec![fmp4::video_tkhd(width, height, movie), mdia]));

    let mut mvhd = [0u32, 0, MOVIE_TIMESCALE as u32, movie, 0x0001_0000].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>();
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
    mvhd.extend_from_slice(&[0; 10]);
    mvhd.extend(matrix());
    mvhd.extend_from_slice(&[0; 24]);
    mvhd.extend_from_slice(&2u32.to_be_bytes()); // next track id
    Ok(bx(b"moov", cat(vec![full(b"mvhd", 0, 0, mvhd), trak])))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn init() -> Init {
        Init {
            sps: vec![0x67, 0x42, 0, 0x1f, 1],
            pps: vec![0x68, 2],
            width: 640,
            height: 360,
            timescale: 90_000,
            length_size: 4,
            color: Default::default(),
        }
    }

    fn frame(ticks: u64, size: u32, keyframe: bool) -> Frame {
        Frame { ticks, size, keyframe }
    }

    /// The body of the first box at `path` under `data`.
    fn find<'a>(mut data: &'a [u8], path: &[&[u8; 4]]) -> &'a [u8] {
        for kind in path {
            loop {
                let len = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
                if &data[4..8] == *kind {
                    data = &data[8..len];
                    break;
                }
                data = &data[len..];
            }
        }
        data
    }

    fn words(body: &[u8]) -> Vec<u32> {
        body.as_chunks::<4>().0.iter().map(|c| u32::from_be_bytes(*c)).collect()
    }

    const STBL: [&[u8; 4]; 5] = [b"moov", b"trak", b"mdia", b"minf", b"stbl"];

    fn stbl<'a>(file: &'a [u8], kind: &'a [u8; 4]) -> Vec<u32> {
        words(find(file, &[&STBL[..], &[kind]].concat()))
    }

    #[test]
    fn the_tables_say_where_each_frame_is_and_how_long_it_shows() {
        // Two segments; the screen is still from the last frame to the end.
        let frames = [frame(900, 100, true), frame(3_900, 10, false), frame(6_900, 20, false), frame(180_900, 90, true)];
        let head = header(&init(), &frames, &[3, 1], 360_900).unwrap();
        assert_eq!(stbl(&head, b"stts"), [0, 3, 2, 3_000, 1, 174_000, 1, 180_000]);
        assert_eq!(stbl(&head, b"stss"), [0, 2, 1, 4]);
        assert_eq!(stbl(&head, b"stsz"), [0, 0, 4, 100, 10, 20, 90]);
        assert_eq!(stbl(&head, b"stsc"), [0, 2, 1, 3, 1, 2, 1, 1]);
        // The chunks start right after the header, and after the first chunk's bytes.
        let at = head.len() as u32;
        assert_eq!(stbl(&head, b"stco"), [0, 2, at, at + 130]);
        assert_eq!(head[head.len() - 8..head.len() - 4], 228u32.to_be_bytes());
        let mdhd = find(&head, &[b"moov", b"trak", b"mdia", b"mdhd"]);
        assert_eq!(u64::from_be_bytes(mdhd[24..32].try_into().unwrap()), 360_000);
        assert_eq!(words(find(&head, &[b"moov", b"mvhd"]))[3..5], [1000, 4000]);
        // As a reader hears it, from the header alone.
        assert_eq!(crate::fmp4_read::movie_duration_ns(&head), Ok(4_000_000_000));
        assert!(crate::fmp4_read::movie_duration_ns(&head[..40]).is_err());
    }

    #[test]
    fn a_file_past_4_gib_has_wide_offsets() {
        let frames = [frame(0, 3_000_000_000, true), frame(3_000, 3_000_000_000, true)];
        let head = header(&init(), &frames, &[1, 1], 6_000).unwrap();
        let co64 = stbl(&head, b"co64");
        assert_eq!(co64[..2], [0, 2]);
        let second = (u64::from(co64[4]) << 32) | u64::from(co64[5]);
        assert_eq!(second, head.len() as u64 + 3_000_000_000);
        assert_eq!(head[head.len() - 16..head.len() - 8], [&1u32.to_be_bytes()[..], b"mdat"].concat());
    }

    #[test]
    fn what_no_player_could_read_is_refused() {
        let key = frame(0, 1, true);
        let e = |frames: &[Frame], chunks: &[usize]| header(&init(), frames, chunks, 10).unwrap_err().0;
        assert!(e(&[], &[]).contains("at least one"));
        assert!(e(&[frame(0, 1, false)], &[1]).contains("keyframe"));
        assert!(e(&[key], &[2]).contains("add up"));
        assert!(e(&[key], &[1, 0]).contains("add up"));
        assert!(e(&[frame(5, 1, true), frame(4, 1, false)], &[2]).contains("backwards"));
        assert!(header(&Init { length_size: 2, ..init() }, &[key], &[1], 10).is_err());
        // An end before the last frame still shows it.
        assert_eq!(stbl(&header(&init(), &[frame(50, 1, true)], &[1], 10).unwrap(), b"stts"), [0, 1, 1, 1]);
    }
}
