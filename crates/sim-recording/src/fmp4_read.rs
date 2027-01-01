//! A reader for what [`crate::fmp4`] writes (#1050, design: docs/design/record-playback.md "Segments"
//! and "Frame at time"): an `init.mp4`'s parameter sets and a `.m4s`'s samples with their times,
//! and a sample back as an Annex B access unit for a decoder. Pure: bytes in, values out; a short
//! or malformed file is an [`Error`], never a panic.

use std::fmt;

use sim_core::color::Color;

use crate::fmp4::{self, ticks_to_ns};

/// A box that doesn't fit its parent, a box that should be there and isn't.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "malformed fMP4: {}", self.0)
    }
}

impl std::error::Error for Error {}

type Result<T> = std::result::Result<T, Error>;

/// What an init segment says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Init {
    /// SPS and PPS NAL units, without start codes. An SPS that doesn't say its colors gets [`Init::color`] here,
    /// so whatever decodes with it reads the samples as they were written.
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    /// The colors: the SPS's, else the `colr` box's, else [`Color::SCREEN`] (a Mac's recording from before #6476).
    pub color: Color,
    /// The picture size the SPS says (0 when it can't be read).
    pub width: u32,
    pub height: u32,
    /// Ticks per second of the media's times.
    pub timescale: u32,
    /// Bytes of each sample's length prefix.
    pub length_size: usize,
}

/// One sample of a media segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleRef {
    /// The sample's time in ticks: the segment's `tfdt` plus the durations before it.
    pub ticks: u64,
    pub duration: u32,
    pub keyframe: bool,
    /// Where its bytes are in the segment, and how many.
    pub offset: usize,
    pub size: usize,
}

/// A media segment's samples, in decode order (which is presentation order: no B-frames).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub tfdt_ticks: u64,
    pub samples: Vec<SampleRef>,
}

impl Segment {
    /// The time of sample `i` in nanoseconds, `base_ns` taken off (`video.tfdt_base_ns`: a ring
    /// save's epoch is that far from its new origin).
    pub fn time_ns(&self, i: usize, timescale: u32, base_ns: u64) -> Option<u64> {
        let s = self.samples.get(i)?;
        Some(ticks_to_ns(s.ticks, timescale).saturating_sub(base_ns))
    }
}

struct Boxes<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Iterator for Boxes<'a> {
    /// The box's type, its body, and where it starts in the parent.
    type Item = Result<([u8; 4], &'a [u8], usize)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.at >= self.data.len() {
            return None;
        }
        let start = self.at;
        let rest = &self.data[start..];
        let Some(head) = rest.get(..8) else {
            self.at = self.data.len();
            return Some(Err(Error("a box header is cut short")));
        };
        let mut size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        let mut header = 8;
        if size == 1 {
            let Some(big) = rest.get(8..16) else {
                self.at = self.data.len();
                return Some(Err(Error("a box header is cut short")));
            };
            size = u64::from_be_bytes(big.try_into().unwrap_or([0; 8]));
            header = 16;
        } else if size == 0 {
            size = rest.len() as u64;
        }
        let Ok(size) = usize::try_from(size) else {
            self.at = self.data.len();
            return Some(Err(Error("a box is larger than memory")));
        };
        if size < header || size > rest.len() {
            self.at = self.data.len();
            return Some(Err(Error("a box is longer than its parent")));
        }
        self.at = start + size;
        Some(Ok(([head[4], head[5], head[6], head[7]], &rest[header..size], start)))
    }
}

fn boxes(data: &[u8]) -> Boxes<'_> {
    Boxes { data, at: 0 }
}

/// The first child of `kind`.
fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<&'a [u8]> {
    for b in boxes(data) {
        let (k, body, _) = b?;
        if &k == kind {
            return Ok(body);
        }
    }
    Err(Error("a required box is missing"))
}

/// How long an MP4 says it runs, from the start of the file to the end of its `moov` (`file` may
/// be cut after that).
pub fn movie_duration_ns(file: &[u8]) -> Result<u64> {
    let mvhd = child(child(file, b"moov")?, b"mvhd")?;
    let (scale, duration) = if mvhd.first() == Some(&1) {
        (be32(mvhd, 20)?, u64::from(be32(mvhd, 24)?) << 32 | u64::from(be32(mvhd, 28)?))
    } else {
        (be32(mvhd, 12)?, u64::from(be32(mvhd, 16)?))
    };
    let ns = (u128::from(duration) * 1_000_000_000).checked_div(u128::from(scale)).ok_or(Error("a movie with no timescale"))?;
    u64::try_from(ns).map_err(|_| Error("a movie too long to say"))
}

fn be32(d: &[u8], at: usize) -> Result<u32> {
    d.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])).ok_or(Error("a box is shorter than its fields"))
}

fn be16(d: &[u8], at: usize) -> Result<usize> {
    d.get(at..at + 2).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]]))).ok_or(Error("a box is shorter than its fields"))
}

/// The parameter sets, size and timescale of an `init.mp4`.
pub fn read_init(init: &[u8]) -> Result<Init> {
    let moov = child(init, b"moov")?;
    let mdia = child(child(moov, b"trak")?, b"mdia")?;
    let mdhd = child(mdia, b"mdhd")?;
    let timescale = if mdhd.first() == Some(&1) { be32(mdhd, 20)? } else { be32(mdhd, 12)? };
    let stbl = child(child(mdia, b"minf")?, b"stbl")?;
    // stsd: version and flags, an entry count, then the entries; avc1: 78 bytes of visual sample entry, then boxes.
    let stsd = child(stbl, b"stsd")?.get(8..).ok_or(Error("stsd is cut short"))?;
    let avc1 = child(stsd, b"avc1")?.get(78..).ok_or(Error("avc1 is cut short"))?;
    let avcc = child(avc1, b"avcC")?;
    if avcc.len() < 7 || avcc[0] != 1 {
        return Err(Error("avcC is not version 1"));
    }
    let length_size = usize::from(avcc[4] & 3) + 1;
    if avcc[5] & 0x1f == 0 {
        return Err(Error("avcC holds no SPS"));
    }
    let sps_len = be16(avcc, 6)?;
    let sps = avcc.get(8..8 + sps_len).ok_or(Error("avcC's SPS is cut short"))?.to_vec();
    let at = 8 + sps_len;
    if avcc.get(at).copied().unwrap_or(0) == 0 {
        return Err(Error("avcC holds no PPS"));
    }
    let pps_len = be16(avcc, at + 1)?;
    let pps = avcc.get(at + 3..at + 3 + pps_len).ok_or(Error("avcC's PPS is cut short"))?.to_vec();
    let (width, height) = fmp4::sps_size(&sps).unwrap_or((0, 0));
    let said = fmp4::sps_color(&sps);
    let color = said.or_else(|| Color::from_colr(child(avc1, b"colr").ok()?)).unwrap_or_default();
    let sps = if said.is_none() { sim_core::sps::labeled_sps(&sps, color).unwrap_or(sps) } else { sps };
    Ok(Init { sps, pps, color, width, height, timescale: timescale.max(1), length_size })
}

/// The samples of a media segment (`styp`, `moof`, `mdat`).
pub fn read_segment(media: &[u8]) -> Result<Segment> {
    samples_of(media, media.len(), usize::MAX)
}

/// [`read_segment`] of a segment of `len` bytes from its `head` alone: its whole boxes before the `mdat`,
/// which say where each sample is.
#[cfg(not(target_family = "wasm"))]
pub fn read_sample_table(head: &[u8], len: usize) -> Result<Segment> {
    samples_of(head, len, usize::MAX)
}

/// [`read_segment`] of a file nobody vouches for, which may count a sample for each of its bytes: more than
/// `max_samples` is an error.
pub fn read_segment_of(media: &[u8], max_samples: usize) -> Result<Segment> {
    samples_of(media, media.len(), max_samples)
}

fn samples_of(head: &[u8], len: usize, max_samples: usize) -> Result<Segment> {
    let mut moof = None;
    for b in boxes(head) {
        let (k, body, start) = b?;
        if &k == b"moof" {
            moof = Some((body, start));
        }
    }
    let (moof, moof_at) = moof.ok_or(Error("no moof"))?;
    let traf = child(moof, b"traf")?;
    let tfhd = child(traf, b"tfhd")?;
    let tfhd_flags = be32(tfhd, 0)? & 0xff_ffff;
    // track id, then the optional fields in flag order.
    let mut at = 8;
    if tfhd_flags & 0x1 != 0 {
        at += 8;
    }
    if tfhd_flags & 0x2 != 0 {
        at += 4;
    }
    let default_duration = if tfhd_flags & 0x8 != 0 {
        let d = be32(tfhd, at)?;
        at += 4;
        d
    } else {
        0
    };
    let default_size = if tfhd_flags & 0x10 != 0 {
        let d = be32(tfhd, at)?;
        at += 4;
        d
    } else {
        0
    };
    let default_flags = if tfhd_flags & 0x20 != 0 { be32(tfhd, at)? } else { 0 };
    let tfdt = child(traf, b"tfdt")?;
    let tfdt_ticks = if tfdt.first() == Some(&1) {
        u64::from_be_bytes(tfdt.get(4..12).ok_or(Error("tfdt is cut short"))?.try_into().unwrap_or([0; 8]))
    } else {
        u64::from(be32(tfdt, 4)?)
    };
    let trun = child(traf, b"trun")?;
    let flags = be32(trun, 0)? & 0xff_ffff;
    let count = be32(trun, 4)? as usize;
    let mut at = 8;
    let data_offset = if flags & 0x1 != 0 {
        let o = be32(trun, at)? as i32;
        at += 4;
        o
    } else {
        0
    };
    let first_flags = if flags & 0x4 != 0 {
        let f = be32(trun, at)?;
        at += 4;
        Some(f)
    } else {
        None
    };
    // `count` is the file's word: a sample takes at least a byte of the run, so bound it by that.
    if count > trun.len() {
        return Err(Error("trun counts more samples than it holds"));
    }
    if count > max_samples {
        return Err(Error("too many samples in a segment"));
    }
    let mut offset = usize::try_from(i64::try_from(moof_at).unwrap_or(0) + i64::from(data_offset))
        .map_err(|_| Error("trun's data offset is negative"))?;
    let mut ticks = tfdt_ticks;
    let mut samples = Vec::with_capacity(count);
    for i in 0..count {
        let mut field = |present: u32, default: u32| -> Result<u32> {
            if flags & present != 0 {
                let v = be32(trun, at)?;
                at += 4;
                Ok(v)
            } else {
                Ok(default)
            }
        };
        let duration = field(0x100, default_duration)?;
        let size = field(0x200, default_size)? as usize;
        let sample_flags = field(0x400, if i == 0 { first_flags.unwrap_or(default_flags) } else { default_flags })?;
        let _composition_offset = field(0x800, 0)?;
        if offset.checked_add(size).is_none_or(|end| end > len) {
            return Err(Error("a sample runs past the end of the segment"));
        }
        samples.push(SampleRef { ticks, duration, keyframe: sample_flags & 0x1_0000 == 0, offset, size });
        offset += size;
        ticks = ticks.checked_add(u64::from(duration)).ok_or(Error("a sample's time overflows"))?;
    }
    Ok(Segment { tfdt_ticks, samples })
}

/// Sample `s` of `media` as an Annex B access unit: its length-prefixed NAL units behind start
/// codes, with the SPS and PPS first on a keyframe (the decoder takes them from the stream).
pub fn access_unit(init: &Init, media: &[u8], s: &SampleRef) -> Result<Vec<u8>> {
    let body = media.get(s.offset..s.offset + s.size).ok_or(Error("a sample runs past the end of the segment"))?;
    let mut out = Vec::with_capacity(body.len() + init.sps.len() + init.pps.len() + 16);
    if s.keyframe {
        for set in [&init.sps, &init.pps] {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(set);
        }
    }
    let n = init.length_size;
    let mut at = 0;
    while at < body.len() {
        let len_bytes = body.get(at..at + n).ok_or(Error("a NAL length is cut short"))?;
        let len = len_bytes.iter().fold(0usize, |acc, b| acc << 8 | usize::from(*b));
        at += n;
        let nal = at.checked_add(len).and_then(|end| body.get(at..end)).ok_or(Error("a NAL unit runs past its sample"))?;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
        at += len;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::fmp4::{Fmp4Muxer, Sample, TIMESCALE};

    const SPS: [u8; 8] = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80];
    const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];

    fn annexb(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect()
    }

    fn idr(tag: u8) -> Vec<u8> {
        annexb(&[&SPS, &PPS, &[0x65, 0x88, tag, 0, 7]])
    }

    fn delta(tag: u8) -> Vec<u8> {
        annexb(&[&[0x41, 0x9a, tag, 0x80]])
    }

    fn segment() -> (Vec<u8>, Vec<u8>) {
        let mut mux = Fmp4Muxer::new(96, 160, TIMESCALE);
        let init = mux.init(&SPS, &PPS).unwrap();
        let (a, b, c) = (idr(1), delta(2), delta(3));
        let samples = [
            Sample { annexb: &a, pts_ns: 1_000_000_000, keyframe: true },
            Sample { annexb: &b, pts_ns: 1_033_000_000, keyframe: false },
            Sample { annexb: &c, pts_ns: 1_100_000_000, keyframe: false },
        ];
        (init, mux.segment(&samples, 1).unwrap().media)
    }

    #[test]
    fn the_init_gives_back_its_parameter_sets() {
        let (init, _) = segment();
        let init = read_init(&init).unwrap();
        assert_eq!((init.sps.as_slice(), init.pps.as_slice()), (&SPS[..], &PPS[..]));
        assert_eq!((init.timescale, init.length_size), (TIMESCALE, 4));
    }

    #[test]
    fn a_segment_gives_back_each_samples_time_and_kind() {
        let (_, media) = segment();
        let seg = read_segment(&media).unwrap();
        assert_eq!(seg.tfdt_ticks, 90_000);
        let times: Vec<u64> = (0..3).map(|i| seg.time_ns(i, TIMESCALE, 0).unwrap()).collect();
        // The 90 kHz clock rounds each time down to a tick (11 µs).
        assert!(
            times[0] == 1_000_000_000 && times[1].abs_diff(1_033_000_000) < 12_000 && times[2].abs_diff(1_100_000_000) < 12_000,
            "{times:?}"
        );
        assert_eq!(seg.samples.iter().map(|s| s.keyframe).collect::<Vec<_>>(), [true, false, false]);
        assert_eq!(seg.time_ns(0, TIMESCALE, 400_000_000), Some(600_000_000), "the epoch's offset comes off");
        assert_eq!(seg.time_ns(0, TIMESCALE, 5_000_000_000), Some(0), "never below zero");
    }

    #[test]
    fn a_decode_time_too_large_for_its_durations_is_an_error_not_a_wrap() {
        let (_, mut media) = segment();
        let at = media.windows(4).position(|w| w == b"tfdt").unwrap();
        assert_eq!(media[at + 4], 1, "a 64-bit tfdt");
        media[at + 8..at + 16].copy_from_slice(&u64::MAX.to_be_bytes());
        assert_eq!(read_segment(&media).unwrap_err(), Error("a sample's time overflows"));
    }

    #[test]
    fn samples_come_back_as_annex_b_with_the_parameter_sets_on_keyframes() {
        let (init, media) = segment();
        let init = read_init(&init).unwrap();
        let seg = read_segment(&media).unwrap();
        assert_eq!(access_unit(&init, &media, &seg.samples[0]).unwrap(), idr(1));
        assert_eq!(access_unit(&init, &media, &seg.samples[2]).unwrap(), delta(3));
    }

    #[test]
    fn cut_short_input_is_an_error_at_every_length() {
        let (init, media) = segment();
        for n in 0..init.len() {
            let _ = read_init(&init[..n]);
        }
        for n in 0..media.len() {
            let cut = &media[..n];
            assert!(read_segment(cut).is_err(), "{n} of {} bytes read whole", media.len());
        }
        assert!(read_init(&[]).is_err());
    }
}
