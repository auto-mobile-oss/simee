//! A fragmented-MP4 muxer for live H.264 segments (#1037, design: docs/design/record-playback.md
//! "Segments"). Pure: bytes in, bytes out, no I/O.
//!
//! One `init.mp4` ([`Fmp4Muxer::init`]: `ftyp`, `moov` with one video track, `avc1`/`avcC` and
//! `mvex`) plus a `.m4s` per segment ([`Fmp4Muxer::segment`]: `styp`, `moof` with `traf`/`tfdt`/
//! `trun`, `mdat`). A segment starts at an IDR, so it decodes with the init segment alone.
//!
//! Annex B access units go in; 4-byte length-prefixed samples come out, with the SPS, PPS and
//! access unit delimiters left to `avcC`. There are no B-frames, so the composition offset is 0
//! and decode order is presentation order. A sample's duration is the gap to the next sample's
//! `pts`; the last sample of a segment repeats the one before it. The SPS and PPS come from the
//! segment's first IDR; when they differ from the ones the init segment carries, the output holds
//! a new init segment ([`SegmentOut::new_init`]) and the muxer carries on with the new pair.
//! A bare first IDR counts as the current pair, so a later IDR in the segment with a new pair is
//! an error: the caller cuts the segment there.

use std::fmt;

/// The 90 kHz timescale the recorder uses.
pub const TIMESCALE: u32 = 90_000;

const NAL_IDR: u8 = 5;
const NAL_AUD: u8 = 9;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;

/// `sample_flags` of a sync sample (`sample_depends_on` 2) and of a dependent one
/// (`sample_depends_on` 1, `sample_is_non_sync_sample`), ISO/IEC 14496-12 8.8.3.1.
const FLAGS_SYNC: u32 = 0x0200_0000;
const FLAGS_NON_SYNC: u32 = 0x0101_0000;

/// One encoded picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample<'a> {
    /// The access unit as Annex B (3- or 4-byte start codes).
    pub annexb: &'a [u8],
    /// Capture time on the recording clock, in nanoseconds.
    pub pts_ns: u64,
    /// The encoder's keyframe flag; it must agree with the NAL units (an IDR slice).
    pub keyframe: bool,
}

/// What [`Fmp4Muxer::segment`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentOut {
    /// The media segment (`.m4s`).
    pub media: Vec<u8>,
    /// A new init segment when this segment's SPS or PPS differ from the init segment before it.
    pub new_init: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A segment with no samples.
    Empty,
    /// The segment's first sample isn't an IDR.
    NotAtIdr,
    /// A sample's keyframe flag disagrees with its NAL units.
    KeyframeMismatch { index: usize },
    /// A sample with no picture data (no NAL units besides SPS, PPS and delimiters).
    NoPicture { index: usize },
    /// An IDR with no SPS or PPS, and none seen before.
    NoParameterSets,
    /// The SPS or PPS changed inside one segment: cut the segment at that IDR.
    ParameterSetsChangedMidSegment { index: usize },
    /// `pts_ns` went backwards.
    NonMonotonicPts { index: usize },
    /// An SPS shorter than its profile and level bytes, or a parameter set over 65535 bytes.
    BadParameterSet,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Empty => f.write_str("a segment needs at least one sample"),
            Error::NotAtIdr => f.write_str("a segment must start at an IDR"),
            Error::KeyframeMismatch { index } => write!(f, "sample {index}: the keyframe flag disagrees with its NAL units"),
            Error::NoPicture { index } => write!(f, "sample {index} has no picture data"),
            Error::NoParameterSets => f.write_str("an IDR with no SPS and PPS, and none seen before"),
            Error::ParameterSetsChangedMidSegment { index } => {
                write!(f, "sample {index}: the SPS or PPS changed inside a segment; cut the segment at this IDR")
            }
            Error::NonMonotonicPts { index } => write!(f, "sample {index}: pts went backwards"),
            Error::BadParameterSet => f.write_str("a malformed SPS or PPS"),
        }
    }
}

impl std::error::Error for Error {}

/// The muxer for one video track.
#[derive(Debug, Clone)]
pub struct Fmp4Muxer {
    width: u16,
    height: u16,
    timescale: u32,
    sets: Option<(Vec<u8>, Vec<u8>)>,
}

impl Fmp4Muxer {
    pub fn new(width: u16, height: u16, timescale: u32) -> Fmp4Muxer {
        Fmp4Muxer { width, height, timescale: timescale.max(1), sets: None }
    }

    /// The init segment for `sps` and `pps` (NAL units without start codes); later segments are
    /// checked against this pair.
    pub fn init(&mut self, sps: &[u8], pps: &[u8]) -> Result<Vec<u8>, Error> {
        let init = build_init(self.width, self.height, self.timescale, sps, pps)?;
        self.sets = Some((sps.to_vec(), pps.to_vec()));
        Ok(init)
    }

    /// One media segment, numbered `seq` (from 1). The first sample must be an IDR.
    pub fn segment(&mut self, samples: &[Sample<'_>], seq: u32) -> Result<SegmentOut, Error> {
        let first = samples.first().ok_or(Error::Empty)?;
        let mut sets_in_segment: Option<(Vec<u8>, Vec<u8>)> = None;
        let mut bodies = Vec::with_capacity(samples.len());
        let mut last_pts = 0;
        for (index, s) in samples.iter().enumerate() {
            let ticks = to_ticks(s.pts_ns, self.timescale);
            if index > 0 && ticks < last_pts {
                return Err(Error::NonMonotonicPts { index });
            }
            last_pts = ticks;
            let (mut sps, mut pps, mut idr) = (None, None, false);
            let mut body = Vec::with_capacity(s.annexb.len());
            for nal in annex_b_units(s.annexb) {
                match nal[0] & 0x1f {
                    NAL_SPS => sps = Some(nal),
                    NAL_PPS => pps = Some(nal),
                    NAL_AUD => {}
                    t => {
                        idr |= t == NAL_IDR;
                        body.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                        body.extend_from_slice(nal);
                    }
                }
            }
            if body.is_empty() {
                return Err(Error::NoPicture { index });
            }
            if idr != s.keyframe {
                return Err(Error::KeyframeMismatch { index });
            }
            if index == 0 && !idr {
                return Err(Error::NotAtIdr);
            }
            if index == 0 && sps.is_none() && pps.is_none() {
                // A bare first IDR decodes with the init segment's pair: later IDRs must match it.
                sets_in_segment = self.sets.clone();
            }
            if let (true, Some(sps), Some(pps)) = (idr, sps, pps) {
                match &sets_in_segment {
                    None => sets_in_segment = Some((sps.to_vec(), pps.to_vec())),
                    Some((a, b)) if a != sps || b != pps => return Err(Error::ParameterSetsChangedMidSegment { index }),
                    Some(_) => {}
                }
            }
            bodies.push(body);
        }
        let new_init = match (sets_in_segment, &self.sets) {
            (Some((sps, pps)), Some((old_sps, old_pps))) if sps == *old_sps && pps == *old_pps => None,
            (Some((sps, pps)), _) => Some(self.init(&sps, &pps)?),
            (None, Some(_)) => None,
            (None, None) => return Err(Error::NoParameterSets),
        };

        let base = to_ticks(first.pts_ns, self.timescale);
        let mut durations: Vec<u32> = samples
            .windows(2)
            .map(|w| {
                to_ticks(w[1].pts_ns, self.timescale).saturating_sub(to_ticks(w[0].pts_ns, self.timescale)).min(u64::from(u32::MAX)) as u32
            })
            .collect();
        durations.push(durations.last().copied().unwrap_or(self.timescale / 30));
        let entries: Vec<(u32, u32, u32)> = samples
            .iter()
            .zip(&bodies)
            .zip(&durations)
            .map(|((s, b), &d)| (d, b.len() as u32, if s.keyframe { FLAGS_SYNC } else { FLAGS_NON_SYNC }))
            .collect();

        let mut out = bx(b"styp", [b"msdh".as_slice(), &0u32.to_be_bytes(), b"msdh", b"msix"].concat());
        out.extend(moof(seq, base, &entries));
        let payload: usize = bodies.iter().map(Vec::len).sum();
        out.extend_from_slice(&((payload + 8) as u32).to_be_bytes());
        out.extend_from_slice(b"mdat");
        for b in &bodies {
            out.extend_from_slice(b);
        }
        Ok(SegmentOut { media: out, new_init })
    }
}

fn to_ticks(ns: u64, timescale: u32) -> u64 {
    (u128::from(ns) * u128::from(timescale) / 1_000_000_000) as u64
}

/// `ns` as the muxer writes it (whole ticks of `timescale`) and read back: the nanoseconds a
/// reader sees for a sample the muxer was given at `ns`.
pub fn tick_floor_ns(ns: u64, timescale: u32) -> u64 {
    ticks_to_ns(to_ticks(ns, timescale.max(1)), timescale)
}

/// Ticks of a `timescale` clock as nanoseconds (rounded down): the one conversion the other way.
pub fn ticks_to_ns(ticks: u64, timescale: u32) -> u64 {
    (u128::from(ticks) * 1_000_000_000 / u128::from(timescale.max(1))) as u64
}

/// The NAL units of an Annex B stream (3- or 4-byte start codes; trailing zeros dropped).
pub(crate) fn annex_b_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(stream.len(), |&n| n - 3);
        while end > s && stream[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            out.push(&stream[s..end]);
        }
    }
    out
}

pub(crate) fn bx(kind: &[u8; 4], body: Vec<u8>) -> Vec<u8> {
    let mut v = Vec::with_capacity(body.len() + 8);
    v.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    v.extend_from_slice(kind);
    v.extend(body);
    v
}

/// A full box: version byte and 24 flag bits first.
pub(crate) fn full(kind: &[u8; 4], version: u8, flags: u32, body: Vec<u8>) -> Vec<u8> {
    let mut b = vec![version];
    b.extend_from_slice(&flags.to_be_bytes()[1..]);
    b.extend(body);
    bx(kind, b)
}

pub(crate) fn cat(parts: Vec<Vec<u8>>) -> Vec<u8> {
    parts.concat()
}

/// The identity matrix of `mvhd` and `tkhd`.
pub(crate) fn matrix() -> Vec<u8> {
    [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000].iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// The `AVCDecoderConfigurationRecord` (`avcC`, ISO/IEC 14496-15 5.3.3.1) for one SPS and PPS,
/// with 4-byte NAL lengths: profile, compatibility and level copied from the SPS. `None` for an
/// SPS too short to carry them, or a set longer than its 16-bit length.
pub fn avcc_record(sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if sps.len() < 4 || sps.len() > 0xffff || pps.is_empty() || pps.len() > 0xffff {
        return None;
    }
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    Some(avcc)
}

/// The `avc1` sample entry of a picture `width` by `height`; `None` where [`avcc_record`] has none.
pub(crate) fn avc1_entry(width: u16, height: u16, sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    let avcc = avcc_record(sps, pps)?;
    let mut avc1 = vec![0; 6];
    avc1.extend_from_slice(&1u16.to_be_bytes()); // data reference index
    avc1.extend_from_slice(&[0; 16]);
    avc1.extend_from_slice(&width.to_be_bytes());
    avc1.extend_from_slice(&height.to_be_bytes());
    avc1.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi
    avc1.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    avc1.extend_from_slice(&0u32.to_be_bytes());
    avc1.extend_from_slice(&1u16.to_be_bytes()); // frame count
    avc1.extend_from_slice(&[0; 32]); // compressor name
    avc1.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
    avc1.extend_from_slice(&0xffffu16.to_be_bytes());
    avc1.extend(bx(b"avcC", avcc));
    Some(bx(b"avc1", avc1))
}

/// The video track's `minf` around its sample table: the media is in this file.
pub(crate) fn video_minf(stbl: Vec<u8>) -> Vec<u8> {
    let dinf = bx(b"dinf", full(b"dref", 0, 0, [1u32.to_be_bytes().to_vec(), full(b"url ", 0, 1, vec![])].concat()));
    let vmhd = full(b"vmhd", 0, 1, vec![0; 8]);
    bx(b"minf", cat(vec![vmhd, dinf, stbl]))
}

/// The video track's `hdlr`.
pub(crate) fn video_hdlr() -> Vec<u8> {
    let mut hdlr = vec![0; 4];
    hdlr.extend_from_slice(b"vide");
    hdlr.extend_from_slice(&[0; 12]);
    hdlr.extend_from_slice(b"simee\0");
    full(b"hdlr", 0, 0, hdlr)
}

/// The video track's `tkhd`: track 1, enabled, `duration` in the movie's timescale (0: unknown).
pub(crate) fn video_tkhd(width: u16, height: u16, duration: u32) -> Vec<u8> {
    let mut tkhd = [0u32, 0, 1, 0, duration].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>(); // times, id, reserved, duration
    tkhd.extend_from_slice(&[0; 8]);
    tkhd.extend_from_slice(&[0; 4]); // layer, alternate group
    tkhd.extend_from_slice(&[0; 4]); // volume, reserved
    tkhd.extend(matrix());
    tkhd.extend_from_slice(&(u32::from(width) << 16).to_be_bytes());
    tkhd.extend_from_slice(&(u32::from(height) << 16).to_be_bytes());
    full(b"tkhd", 0, 3, tkhd)
}

fn build_init(width: u16, height: u16, timescale: u32, sps: &[u8], pps: &[u8]) -> Result<Vec<u8>, Error> {
    let ftyp = bx(b"ftyp", [b"isom".as_slice(), &0x200u32.to_be_bytes(), b"isom", b"iso6", b"avc1", b"msix"].concat());

    let entry = avc1_entry(width, height, sps, pps).ok_or(Error::BadParameterSet)?;
    let stsd = full(b"stsd", 0, 0, [1u32.to_be_bytes().to_vec(), entry].concat());
    let empty = |k: &[u8; 4]| full(k, 0, 0, 0u32.to_be_bytes().to_vec());
    let stsz = full(b"stsz", 0, 0, [0u8; 8].to_vec());
    let stbl = bx(b"stbl", cat(vec![stsd, empty(b"stts"), empty(b"stsc"), stsz, empty(b"stco")]));
    let minf = video_minf(stbl);

    let mut mdhd = [0u32, 0, timescale].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>();
    mdhd.extend_from_slice(&0u32.to_be_bytes()); // duration unknown
    mdhd.extend_from_slice(&0x55c4u16.to_be_bytes()); // "und"
    mdhd.extend_from_slice(&[0, 0]);
    let mdia = bx(b"mdia", cat(vec![full(b"mdhd", 0, 0, mdhd), video_hdlr(), minf]));

    let trak = bx(b"trak", cat(vec![video_tkhd(width, height, 0), mdia]));

    let mut mvhd = [0u32, 0, timescale, 0, 0x0001_0000].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>();
    mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
    mvhd.extend_from_slice(&[0; 10]);
    mvhd.extend(matrix());
    mvhd.extend_from_slice(&[0; 24]);
    mvhd.extend_from_slice(&2u32.to_be_bytes()); // next track id
    let trex = full(b"trex", 0, 0, [1u32, 1, 0, 0, FLAGS_NON_SYNC].iter().flat_map(|v| v.to_be_bytes()).collect());
    let moov = bx(b"moov", cat(vec![full(b"mvhd", 0, 0, mvhd), trak, bx(b"mvex", trex)]));
    Ok([ftyp, moov].concat())
}

/// `moof` for one `traf`. `trun`'s data offset points at the first byte of `mdat`'s payload,
/// from the start of the `moof` (`default-base-is-moof`).
fn moof(seq: u32, base_ticks: u64, entries: &[(u32, u32, u32)]) -> Vec<u8> {
    let build = |data_offset: u32| {
        let mfhd = full(b"mfhd", 0, 0, seq.to_be_bytes().to_vec());
        let tfhd = full(b"tfhd", 0, 0x02_0000, 1u32.to_be_bytes().to_vec());
        let tfdt = full(b"tfdt", 1, 0, base_ticks.to_be_bytes().to_vec());
        let mut trun = (entries.len() as u32).to_be_bytes().to_vec();
        trun.extend_from_slice(&data_offset.to_be_bytes());
        for &(d, size, flags) in entries {
            for v in [d, size, flags] {
                trun.extend_from_slice(&v.to_be_bytes());
            }
        }
        // data-offset, sample-duration, sample-size, sample-flags
        let trun = full(b"trun", 0, 0x0001 | 0x0100 | 0x0200 | 0x0400, trun);
        bx(b"moof", cat(vec![mfhd, bx(b"traf", cat(vec![tfhd, tfdt, trun]))]))
    };
    let len = build(0).len();
    build(len as u32 + 8)
}

/// The picture size (after cropping) an SPS NAL unit says, or `None` for one this can't read
/// (truncated, or a feature it doesn't know). The recorder needs it before the first segment:
/// `Fmp4Muxer::new` takes the track's size.
pub fn sps_size(sps: &[u8]) -> Option<(u32, u32)> {
    let mut r = Bits::new(sps.get(1..)?);
    let profile = r.bits(8)?;
    r.bits(16)?; // constraint flags, level_idc
    r.golomb()?; // seq_parameter_set_id
    let mut chroma = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma = r.golomb()?;
        if chroma == 3 {
            r.bits(1)?; // separate_colour_plane_flag
        }
        r.golomb()?; // bit_depth_luma_minus8
        r.golomb()?; // bit_depth_chroma_minus8
        r.bits(1)?; // qpprime_y_zero_transform_bypass_flag
        if r.bits(1)? == 1 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if r.bits(1)? == 1 {
                    let (mut last, mut next) = (8i64, 8i64);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + r.signed_golomb()? + 256).rem_euclid(256);
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    r.golomb()?; // log2_max_frame_num_minus4
    match r.golomb()? {
        0 => {
            r.golomb()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            r.bits(1)?; // delta_pic_order_always_zero_flag
            r.signed_golomb()?;
            r.signed_golomb()?;
            for _ in 0..r.golomb()? {
                r.signed_golomb()?;
            }
        }
        _ => {}
    }
    r.golomb()?; // max_num_ref_frames
    r.bits(1)?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = r.golomb()?.checked_add(1)?;
    let height_units = r.golomb()?.checked_add(1)?;
    let frame_mbs_only = r.bits(1)?;
    if frame_mbs_only == 0 {
        r.bits(1)?; // mb_adaptive_frame_field_flag
    }
    r.bits(1)?; // direct_8x8_inference_flag
    let (mut left, mut right, mut top, mut bottom) = (0, 0, 0, 0);
    if r.bits(1)? == 1 {
        (left, right, top, bottom) = (r.golomb()?, r.golomb()?, r.golomb()?, r.golomb()?);
    }
    let (unit_x, unit_y) = match chroma {
        0 => (1, 2 - frame_mbs_only),
        1 => (2, 2 * (2 - frame_mbs_only)),
        2 => (2, 2 - frame_mbs_only),
        _ => (1, 2 - frame_mbs_only),
    };
    let less = |whole: u32, unit: u32, a: u32, b: u32| whole.checked_sub(a.checked_add(b)?.checked_mul(unit)?);
    let width = less(width_mbs.checked_mul(16)?, unit_x, left, right)?;
    let height = less(height_units.checked_mul(16 * (2 - frame_mbs_only))?, unit_y, top, bottom)?;
    (width > 0 && height > 0).then_some((width, height))
}

/// A bit reader over an RBSP: emulation prevention bytes (`00 00 03`) are dropped as it is built.
struct Bits {
    data: Vec<u8>,
    at: usize,
}

impl Bits {
    fn new(nal_payload: &[u8]) -> Bits {
        let mut data = Vec::with_capacity(nal_payload.len());
        let mut zeros = 0;
        for &b in nal_payload {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            data.push(b);
        }
        Bits { data, at: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.at / 8)?;
        let bit = u32::from(byte >> (7 - self.at % 8) & 1);
        self.at += 1;
        Some(bit)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |acc, _| Some(acc << 1 | self.bit()?))
    }

    /// An unsigned Exp-Golomb code.
    fn golomb(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = if zeros == 0 { 0 } else { self.bits(zeros)? };
        ((1u64 << zeros) - 1 + u64::from(rest)).try_into().ok()
    }

    /// A signed Exp-Golomb code.
    fn signed_golomb(&mut self) -> Option<i64> {
        let k = i64::from(self.golomb()?);
        Some(if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const SPS: [u8; 6] = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x05];
    const PPS: [u8; 3] = [0x68, 0xce, 0x38];

    fn annexb(units: &[&[u8]]) -> Vec<u8> {
        units.iter().flat_map(|u| [&[0, 0, 0, 1][..], u].concat()).collect()
    }
    fn idr(tag: u8) -> Vec<u8> {
        annexb(&[&SPS, &PPS, &[0x65, 0x88, tag, 0, 7]])
    }
    fn delta(tag: u8) -> Vec<u8> {
        annexb(&[&[0x41, 0x9a, tag, 0x80]])
    }

    /// A box reader: `(type, payload, offset of the box)` for the boxes in `data`.
    fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8], usize)> {
        let (mut at, mut out) = (0, Vec::new());
        while at < data.len() {
            let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            assert!(size >= 8 && at + size <= data.len(), "box at {at} has size {size} in {} bytes", data.len());
            out.push((data[at + 4..at + 8].try_into().unwrap(), &data[at + 8..at + size], at));
            at += size;
        }
        out
    }
    fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
        boxes(data).into_iter().find(|b| &b.0 == kind).unwrap_or_else(|| panic!("no {}", String::from_utf8_lossy(kind))).1
    }
    fn u32_at(d: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(d[at..at + 4].try_into().unwrap())
    }

    struct Parsed {
        seq: u32,
        tfdt: u64,
        /// (duration, size, flags)
        runs: Vec<(u32, u32, u32)>,
        mdat: Vec<u8>,
    }

    fn parse_segment(media: &[u8]) -> Parsed {
        let top = boxes(media);
        let kinds: Vec<_> = top.iter().map(|b| b.0).collect();
        assert_eq!(kinds, [*b"styp", *b"moof", *b"mdat"]);
        let (moof, moof_at) = (top[1].1, top[1].2);
        let seq = u32_at(child(moof, b"mfhd"), 4);
        let traf = child(moof, b"traf");
        let tfhd = child(traf, b"tfhd");
        assert_eq!(u32_at(tfhd, 0) & 0xff_ffff, 0x02_0000);
        assert_eq!(u32_at(tfhd, 4), 1);
        let tfdt = child(traf, b"tfdt");
        assert_eq!(tfdt[0], 1);
        let tfdt = u64::from_be_bytes(tfdt[4..12].try_into().unwrap());
        let trun = child(traf, b"trun");
        assert_eq!(u32_at(trun, 0) & 0xff_ffff, 0x701);
        let n = u32_at(trun, 4) as usize;
        let offset = u32_at(trun, 8) as usize;
        assert_eq!(moof_at + offset, top[2].2 + 8, "data offset lands on the mdat payload");
        let runs: Vec<_> = (0..n).map(|i| (u32_at(trun, 12 + 12 * i), u32_at(trun, 16 + 12 * i), u32_at(trun, 20 + 12 * i))).collect();
        assert_eq!(runs.iter().map(|r| r.1 as usize).sum::<usize>(), top[2].1.len(), "mdat length is the sum of the sizes");
        Parsed { seq, tfdt, runs, mdat: top[2].1.to_vec() }
    }

    fn muxer() -> Fmp4Muxer {
        let mut m = Fmp4Muxer::new(96, 64, TIMESCALE);
        m.init(&SPS, &PPS).unwrap();
        m
    }
    const MS: u64 = 1_000_000;

    fn three() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        (idr(1), delta(2), delta(3))
    }

    #[test]
    fn init_segment_layout() {
        let init = build_init(96, 64, TIMESCALE, &SPS, &PPS).unwrap();
        let top = boxes(&init);
        assert_eq!(top.iter().map(|b| b.0).collect::<Vec<_>>(), [*b"ftyp", *b"moov"]);
        assert_eq!(&top[0].1[..4], b"isom");
        let moov = top[1].1;
        assert_eq!(u32_at(child(moov, b"mvhd"), 12), TIMESCALE);
        child(child(moov, b"mvex"), b"trex");
        let trak = child(moov, b"trak");
        let mdia = child(trak, b"mdia");
        assert_eq!(u32_at(child(mdia, b"mdhd"), 12), TIMESCALE);
        assert_eq!(&child(mdia, b"hdlr")[8..12], b"vide");
        let stbl = child(child(mdia, b"minf"), b"stbl");
        for k in [b"stts", b"stsc", b"stsz", b"stco"] {
            child(stbl, k);
        }
        let stsd = child(stbl, b"stsd");
        assert_eq!(u32_at(stsd, 4), 1);
        let avc1 = boxes(&stsd[8..]);
        assert_eq!(&avc1[0].0, b"avc1");
        let body = avc1[0].1;
        assert_eq!(u16::from_be_bytes([body[24], body[25]]), 96);
        assert_eq!(u16::from_be_bytes([body[26], body[27]]), 64);
        let avcc = child(&body[78..], b"avcC");
        assert_eq!(&avcc[..6], &[1, 0x42, 0xc0, 0x1e, 0xff, 0xe1]);
        assert_eq!(&avcc[6..8], &[0, SPS.len() as u8]);
        assert_eq!(&avcc[8..8 + SPS.len()], SPS);
        let at = 8 + SPS.len();
        assert_eq!(avcc[at], 1);
        assert_eq!(&avcc[at + 3..], PPS);
        // tkhd carries the picture size as 16.16.
        let tkhd = child(trak, b"tkhd");
        assert_eq!(u32_at(tkhd, tkhd.len() - 8) >> 16, 96);
        assert_eq!(u32_at(tkhd, tkhd.len() - 4) >> 16, 64);
    }

    #[test]
    fn segment_layout_tfdt_and_flags() {
        let (a, b, c) = three();
        let mut m = muxer();
        let samples = [
            Sample { annexb: &a, pts_ns: 1_000 * MS, keyframe: true },
            Sample { annexb: &b, pts_ns: 1_100 * MS, keyframe: false },
            Sample { annexb: &c, pts_ns: 1_250 * MS, keyframe: false },
        ];
        let out = m.segment(&samples, 7).unwrap();
        assert_eq!(out.new_init, None);
        let p = parse_segment(&out.media);
        assert_eq!(p.seq, 7);
        assert_eq!(p.tfdt, 90_000);
        // 100 ms and 150 ms; the last repeats the one before.
        assert_eq!(p.runs.iter().map(|r| r.0).collect::<Vec<_>>(), [9_000, 13_500, 13_500]);
        assert_eq!(p.runs.iter().map(|r| r.2).collect::<Vec<_>>(), [FLAGS_SYNC, FLAGS_NON_SYNC, FLAGS_NON_SYNC]);
    }

    #[test]
    fn samples_are_length_prefixed_without_parameter_sets() {
        let (a, b, _) = three();
        let out = muxer()
            .segment(&[Sample { annexb: &a, pts_ns: 0, keyframe: true }, Sample { annexb: &b, pts_ns: 33 * MS, keyframe: false }], 1)
            .unwrap();
        let p = parse_segment(&out.media);
        let mut want = vec![0, 0, 0, 5, 0x65, 0x88, 1, 0, 7];
        assert_eq!(p.runs[0].1 as usize, want.len());
        want.extend_from_slice(&[0, 0, 0, 4, 0x41, 0x9a, 2, 0x80]);
        assert_eq!(p.mdat, want);
    }

    #[test]
    fn three_byte_start_codes_and_delimiters() {
        let au = [&[0, 0, 1, 0x09, 0xf0][..], &[0, 0, 1, 0x65, 0x88, 0x80], &[0, 0, 0]].concat();
        let out = muxer().segment(&[Sample { annexb: &au, pts_ns: 0, keyframe: true }], 1).unwrap();
        assert_eq!(parse_segment(&out.media).mdat, [0, 0, 0, 3, 0x65, 0x88, 0x80]);
    }

    #[test]
    fn single_sample_uses_a_default_duration() {
        let a = idr(1);
        let out = muxer().segment(&[Sample { annexb: &a, pts_ns: 0, keyframe: true }], 1).unwrap();
        assert_eq!(parse_segment(&out.media).runs[0].0, TIMESCALE / 30);
    }

    #[test]
    fn a_segment_must_start_at_an_idr() {
        let b = delta(2);
        let err = muxer().segment(&[Sample { annexb: &b, pts_ns: 0, keyframe: false }], 1).unwrap_err();
        assert_eq!(err, Error::NotAtIdr);
        assert_eq!(muxer().segment(&[], 1).unwrap_err(), Error::Empty);
    }

    #[test]
    fn keyframe_flag_must_match_the_nal_units() {
        let (a, b, _) = three();
        let err = muxer()
            .segment(&[Sample { annexb: &a, pts_ns: 0, keyframe: true }, Sample { annexb: &b, pts_ns: 1, keyframe: true }], 1)
            .unwrap_err();
        assert_eq!(err, Error::KeyframeMismatch { index: 1 });
        let err = muxer().segment(&[Sample { annexb: &a, pts_ns: 0, keyframe: false }], 1).unwrap_err();
        assert_eq!(err, Error::KeyframeMismatch { index: 0 });
    }

    #[test]
    fn pts_must_not_go_backwards() {
        let (a, b, _) = three();
        let err = muxer()
            .segment(&[Sample { annexb: &a, pts_ns: 50 * MS, keyframe: true }, Sample { annexb: &b, pts_ns: 10 * MS, keyframe: false }], 1)
            .unwrap_err();
        assert_eq!(err, Error::NonMonotonicPts { index: 1 });
    }

    #[test]
    fn an_sps_change_yields_a_new_init() {
        let mut m = muxer();
        let a = idr(1);
        assert_eq!(m.segment(&[Sample { annexb: &a, pts_ns: 0, keyframe: true }], 1).unwrap().new_init, None);
        let sps2 = [0x67, 0x42, 0xc0, 0x28, 0xda, 0x05];
        let b = annexb(&[&sps2, &PPS, &[0x65, 0x88, 9]]);
        let out = m.segment(&[Sample { annexb: &b, pts_ns: 2_000 * MS, keyframe: true }], 2).unwrap();
        let init = out.new_init.expect("a new init");
        assert_eq!(init, build_init(96, 64, TIMESCALE, &sps2, &PPS).unwrap());
        // The muxer carries on with the new pair: the same IDR again needs no init.
        assert_eq!(m.segment(&[Sample { annexb: &b, pts_ns: 4_000 * MS, keyframe: true }], 3).unwrap().new_init, None);
    }

    #[test]
    fn a_change_inside_a_segment_is_refused() {
        let a = idr(1);
        let sps2 = [0x67, 0x42, 0xc0, 0x28, 0xda, 0x05];
        let b = annexb(&[&sps2, &PPS, &[0x65, 0x88, 9]]);
        let err = muxer()
            .segment(&[Sample { annexb: &a, pts_ns: 0, keyframe: true }, Sample { annexb: &b, pts_ns: MS, keyframe: true }], 1)
            .unwrap_err();
        assert_eq!(err, Error::ParameterSetsChangedMidSegment { index: 1 });
    }

    #[test]
    fn a_bare_idr_then_new_sets_is_cut_not_mismatched() {
        let bare = annexb(&[&[0x65, 0x88, 1]]);
        let sps2 = [0x67, 0x42, 0xc0, 0x28, 0xda, 0x05];
        let b = annexb(&[&sps2, &PPS, &[0x65, 0x88, 9]]);
        let mut m = muxer();
        let err = m
            .segment(&[Sample { annexb: &bare, pts_ns: 0, keyframe: true }, Sample { annexb: &b, pts_ns: MS, keyframe: true }], 1)
            .unwrap_err();
        assert_eq!(err, Error::ParameterSetsChangedMidSegment { index: 1 });
        // Cut at the second IDR, it gets its own init and the first still decodes with the old one.
        assert_eq!(m.segment(&[Sample { annexb: &bare, pts_ns: 0, keyframe: true }], 1).unwrap().new_init, None);
        let init = m.segment(&[Sample { annexb: &b, pts_ns: MS, keyframe: true }], 2).unwrap().new_init;
        assert_eq!(init, Some(build_init(96, 64, TIMESCALE, &sps2, &PPS).unwrap()));
    }

    #[test]
    fn an_idr_without_parameter_sets_needs_an_init_first() {
        let bare = annexb(&[&[0x65, 0x88, 1]]);
        let mut fresh = Fmp4Muxer::new(96, 64, TIMESCALE);
        assert_eq!(fresh.segment(&[Sample { annexb: &bare, pts_ns: 0, keyframe: true }], 1).unwrap_err(), Error::NoParameterSets);
        // With an init already made, the IDR may come bare.
        muxer().segment(&[Sample { annexb: &bare, pts_ns: 0, keyframe: true }], 1).unwrap();
    }

    #[test]
    fn bad_parameter_sets_are_refused() {
        assert_eq!(Fmp4Muxer::new(1, 1, TIMESCALE).init(&[0x67], &PPS).unwrap_err(), Error::BadParameterSet);
        let empty = annexb(&[&SPS, &PPS]);
        assert_eq!(muxer().segment(&[Sample { annexb: &empty, pts_ns: 0, keyframe: true }], 1).unwrap_err(), Error::NoPicture { index: 0 });
    }

    #[test]
    fn nal_scan_handles_both_start_code_lengths() {
        let s = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4];
        assert_eq!(annex_b_units(&s), [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 4]]);
        assert!(annex_b_units(&[1, 2, 3]).is_empty());
    }

    /// With ffmpeg on the host, mux a libx264 stream and have ffmpeg decode init + segments.
    /// Prints SKIP when ffmpeg isn't installed (like the MediaMTX tests).
    #[test]
    #[cfg(unix)]
    fn ffmpeg_decodes_the_output() {
        use std::process::{Command, Stdio};
        let have =
            |p: &str| Command::new(p).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        if !have("ffmpeg") {
            eprintln!("SKIP ffmpeg_decodes_the_output: ffmpeg is not on this host");
            return;
        }
        let dir = std::env::temp_dir().join(format!("simee-fmp4-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("in.h264");
        let ok = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=96x64:rate=10",
                "-frames:v",
                "10",
                "-c:v",
                "libx264",
                "-profile:v",
                "baseline",
            ])
            .args([
                "-level",
                "3.0",
                "-g",
                "5",
                "-keyint_min",
                "5",
                "-sc_threshold",
                "0",
                "-bf",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-x264-params",
                "slices=1",
                "-f",
                "h264",
            ])
            .arg(&raw)
            .status()
            .unwrap()
            .success();
        assert!(ok, "ffmpeg encoded the fixture");
        let stream = std::fs::read(&raw).unwrap();
        // One slice per picture (`slices=1`): an access unit ends at its slice NAL.
        let mut aus: Vec<Vec<u8>> = vec![Vec::new()];
        for nal in annex_b_units(&stream) {
            let au = aus.last_mut().unwrap();
            au.extend_from_slice(&[0, 0, 0, 1]);
            au.extend_from_slice(nal);
            if matches!(nal[0] & 0x1f, 1 | 5) {
                aus.push(Vec::new());
            }
        }
        aus.pop();
        assert_eq!(aus.len(), 10, "ten access units");
        let sps = annex_b_units(&aus[0]).into_iter().find(|n| n[0] & 0x1f == NAL_SPS).unwrap().to_vec();
        let pps = annex_b_units(&aus[0]).into_iter().find(|n| n[0] & 0x1f == NAL_PPS).unwrap().to_vec();
        let mut m = Fmp4Muxer::new(96, 64, TIMESCALE);
        let mut file = m.init(&sps, &pps).unwrap();
        for (seq, chunk) in aus.chunks(5).enumerate() {
            let samples: Vec<_> = chunk
                .iter()
                .enumerate()
                .map(|(i, au)| Sample { annexb: au, pts_ns: (seq * 5 + i) as u64 * 100 * MS, keyframe: i == 0 })
                .collect();
            let out = m.segment(&samples, seq as u32 + 1).unwrap();
            assert_eq!(out.new_init, None);
            file.extend(out.media);
        }
        let mp4 = dir.join("out.mp4");
        std::fs::write(&mp4, &file).unwrap();
        let out = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&mp4).args(["-f", "null", "-"]).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success() && out.stderr.is_empty(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// x264's 1080p High profile SPS: 1088 coded rows cropped to 1080.
    #[test]
    fn an_sps_says_its_size_with_cropping() {
        let high = [
            0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0xc0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03,
            0x00, 0xf0, 0x3c, 0x60, 0xc6, 0x58,
        ];
        assert_eq!(sps_size(&high), Some((1920, 1080)));
        // Constrained baseline, 96x160 (6 by 10 macroblocks), no cropping: what the tests' display encodes.
        let mut w = BitWriter::default();
        w.bits(0x42, 8);
        w.bits(0xc0, 8);
        w.bits(0x1e, 8);
        w.golomb(0); // sps id
        w.golomb(0); // log2_max_frame_num_minus4
        w.golomb(2); // poc type 2
        w.golomb(1); // max_num_ref_frames
        w.bits(0, 1);
        w.golomb(5);
        w.golomb(9);
        w.bits(1, 1); // frame_mbs_only
        w.bits(1, 1); // direct_8x8
        w.bits(0, 1); // no cropping
        let mut sps = vec![0x67];
        sps.extend(w.finish());
        assert_eq!(sps_size(&sps), Some((96, 160)));
        assert_eq!(sps_size(&sps[..4]), None, "truncated");
        assert_eq!(sps_size(&[]), None);
        // 268,435,536 macroblocks wide, which is 1280 pixels in 32 bits.
        let wide = [0x67, 0x42, 0xc0, 0x1e, 0xf4, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x28, 0x02, 0xdd];
        assert_eq!(sps_size(&wide), None, "a size past 32 bits");
    }

    #[derive(Default)]
    struct BitWriter {
        bits: Vec<bool>,
    }

    impl BitWriter {
        fn bits(&mut self, v: u32, n: u32) {
            self.bits.extend((0..n).rev().map(|i| v >> i & 1 == 1));
        }

        fn golomb(&mut self, v: u32) {
            let x = v + 1;
            let len = 32 - x.leading_zeros();
            self.bits(0, len - 1);
            self.bits(x, len);
        }

        fn finish(mut self) -> Vec<u8> {
            self.bits.push(true);
            self.bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |b, (i, &x)| b | u8::from(x) << (7 - i))).collect()
        }
    }
}
