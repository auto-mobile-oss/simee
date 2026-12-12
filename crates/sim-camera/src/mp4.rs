//! A demuxer for the first video track of an ISO base media file (MP4, M4V) or a QuickTime movie
//! (MOV): the sample table (`stbl`) and, in a fragmented file, each movie fragment's track runs
//! (`moof`, `traf`, `trun`) read into one entry per frame (where it is in the file, when it shows,
//! whether it is a keyframe), the codec's configuration, the size, and the rotation the track's
//! matrix asks for. The frames' bytes stay in the file and are read one at a time
//! ([`Movie::read`]).
//!
//! The file is untrusted: every count is checked against the box it sits in before anything is
//! allocated, every sample must lie inside the file, and the number of frames is capped. An edit
//! list (`elst`) of one segment, or of segments that follow on from each other, picks the part of
//! the media that plays (a trimmed clip's, an encoder's B-frame delay); empty edits before it are
//! dropped. Refused by name: an edit list that splices, holds a frame or changes the rate, and
//! WebM, Matroska and AVI files. Not read: more than one video track (the first plays).
//! Specs: ISO/IEC 14496-12 (the box structure, sample tables and movie fragments), ISO/IEC
//! 14496-15 (`avcC`, `hvcC`), the AV1 Codec ISO Media File Format Binding (`av1C`), VP Codec ISO
//! Media File Format Binding (`vp09`) and Apple's QuickTime File Format Specification (`raw ` and
//! `jpeg` sample descriptions).

use std::fs::File;
use std::path::Path;
use std::time::Duration;

use sim_core::hostfs::FileExt;

use crate::error::{Error, Result};

/// The most frames a file may hold (nine hours at 60 fps): a bound on the table built from it.
const MAX_SAMPLES: usize = 2_000_000;
/// The largest `moov` box read (a sample table is 4 to 16 bytes a frame, so a few megabytes).
const MAX_MOOV: u64 = 256 << 20;
/// The largest single frame read.
const MAX_SAMPLE_BYTES: u32 = 256 << 20;
/// The most bytes of movie fragment headers (`moof`) read, all fragments together: their track
/// runs are 4 to 16 bytes a frame, like a sample table.
const MAX_MOOF: u64 = 256 << 20;
/// The box that holds a track, spelled with an escape since the spell checker reads it as a typo.
const TRACK: &[u8; 4] = b"\x74rak";

/// How a track's frames are coded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    /// H.264 (`avc1`, `avc3`): length-prefixed NAL units, with the parameter sets from `avcC`.
    Avc(AvcConfig),
    /// HEVC (`hvc1`, `hev1`): length-prefixed NAL units, with the parameter sets from `hvcC` (in
    /// an `hev1` track they may also be in the samples).
    Hevc(AvcConfig),
    /// VP9 (`vp09`): each sample one frame or a superframe, as the decoder takes it.
    Vp9,
    /// AV1 (`av01`): each sample a temporal unit of OBUs; `av1C`'s configuration OBUs (the
    /// sequence header, usually also in every keyframe) go before the first.
    Av1(Vec<u8>),
    /// Motion JPEG (`jpeg`): every frame a JPEG.
    Jpeg,
    /// Uncompressed 24-bit RGB (`raw `): `width * height * 3` bytes a frame, rows packed.
    Raw24,
    /// Anything else, by its four characters (`hvc1`, `vp09`, `av01`, `ap4h`, ...).
    Other(String),
}

/// `avcC` or `hvcC`: how to read H.264 or HEVC samples and the parameter sets they may leave out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AvcConfig {
    /// Bytes of each NAL unit's length prefix (1 to 4).
    pub length_size: usize,
    /// The parameter sets, in the order they are fed: H.264's sequence and picture sets, HEVC's
    /// video, sequence and picture sets.
    pub sets: Vec<Vec<u8>>,
}

/// One frame of the track, in decoding order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub offset: u64,
    pub size: u32,
    /// When it shows, in the track's time scale, the start of the edit (or with no edit list the
    /// earliest frame) at 0; a frame cut by the edit list is before 0.
    pub pts: i64,
    pub sync: bool,
}

/// The first video track.
#[derive(Clone, Debug)]
pub(crate) struct Track {
    pub timescale: u32,
    pub width: u32,
    pub height: u32,
    pub codec: Codec,
    /// Quarter turns clockwise the track's matrix turns the picture by, after `mirror`.
    pub quarter_turns: u8,
    /// The matrix mirrors the picture (a front camera's recording): each row is reversed before
    /// the turn.
    pub mirror: bool,
    pub frames: Vec<Entry>,
    /// Where the track ends, in the time scale: the last frame to finish showing, or the end of
    /// the edit list's segment. Frames from here on are not shown.
    pub end: i64,
    /// The earliest presentation time shown: frames before it (cut by the edit list) are decoded
    /// as references and never shown. At most 0: the frame showing when the edit starts is
    /// stamped 0 when shown.
    pub shown_from: i64,
    /// Some frame shows before one decoded earlier (B-frames), so presentation order differs.
    pub reorders: bool,
}

impl Track {
    /// A time in the track's scale as a `Duration` (never negative).
    pub(crate) fn time(&self, t: i64) -> Duration {
        let t = u128::try_from(t.max(0)).unwrap_or(0);
        let ns = t * 1_000_000_000 / u128::from(self.timescale.max(1));
        Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX))
    }

    /// A time as the track's units, rounded down.
    pub(crate) fn units(&self, t: Duration) -> i64 {
        i64::try_from(t.as_nanos() * u128::from(self.timescale) / 1_000_000_000).unwrap_or(i64::MAX)
    }
}

/// An open movie: its track and the file the frames are read from.
pub(crate) struct Movie {
    file: Source,
    pub track: Track,
}

/// Where a movie's bytes are read from: a file, or a slice already in memory.
enum Source {
    File(File),
    #[cfg(test)]
    Bytes(Vec<u8>),
}

impl Source {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        match self {
            Source::File(f) => f.read_exact_at(buf, offset),
            #[cfg(test)]
            Source::Bytes(b) => {
                let end = usize::try_from(offset).ok().and_then(|o| o.checked_add(buf.len()).map(|e| (o, e)));
                match end.and_then(|(o, e)| b.get(o..e)) {
                    Some(src) => {
                        buf.copy_from_slice(src);
                        Ok(())
                    }
                    None => Err(std::io::ErrorKind::UnexpectedEof.into()),
                }
            }
        }
    }
}

impl Movie {
    pub(crate) fn open(path: &Path) -> Result<Movie> {
        let name = path.display().to_string();
        let file = File::open(path).map_err(|e| Error::Io(format!("{name}: {e}")))?;
        let len = file.metadata().map_err(|e| Error::Io(format!("{name}: {e}")))?.len();
        Movie::from_source(Source::File(file), len, &name)
    }

    /// A movie parsed from bytes in memory, for tests that would otherwise write a file each.
    #[cfg(test)]
    pub(crate) fn from_bytes(bytes: Vec<u8>) -> Result<Movie> {
        let len = bytes.len() as u64;
        Movie::from_source(Source::Bytes(bytes), len, "memory")
    }

    fn from_source(file: Source, len: u64, name: &str) -> Result<Movie> {
        let mut magic = [0u8; 12];
        let take = usize::try_from(len).unwrap_or(12).min(12);
        file.read_exact_at(&mut magic[..take], 0).map_err(|e| Error::Io(format!("{name}: {e}")))?;
        if let Some(why) = other_container(&magic) {
            return Err(Error::Unsupported(format!("{name}: {why}")));
        }
        let (moov, fragments) = headers(&file, len, name)?;
        let track = parse_moov(&moov, &fragments, len).map_err(|e| match e {
            Error::Invalid(m) => Error::Invalid(format!("{name}: {m}")),
            Error::Unsupported(m) => Error::Unsupported(format!("{name}: {m}")),
            other => other,
        })?;
        Ok(Movie { file, track })
    }

    /// The bytes of frame `index`.
    pub(crate) fn read(&self, index: usize) -> Result<Vec<u8>> {
        let entry = self.track.frames.get(index).ok_or_else(|| Error::Capture(format!("no frame {index} in the movie")))?;
        let mut bytes = vec![0; entry.size as usize];
        self.file.read_exact_at(&mut bytes, entry.offset).map_err(|e| Error::Io(format!("reading frame {index}: {e}")))?;
        Ok(bytes)
    }
}

/// Containers this demuxer doesn't read, by their first bytes: what the file is and what to do.
fn other_container(magic: &[u8; 12]) -> Option<&'static str> {
    if magic[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        // EBML's header: WebM is Matroska with a document type of its own.
        Some(
            "it is a WebM or Matroska file, which this host doesn't read; it reads MP4, M4V and MOV. Remux it (ffmpeg -i in.mkv -c copy out.mp4) when its video is H.264, or re-encode it as H.264 in an MP4",
        )
    } else if &magic[..4] == b"RIFF" && &magic[8..12] == b"AVI " {
        Some(
            "it is an AVI file, which this host doesn't read; it reads MP4, M4V and MOV. Remux or re-encode it as an MP4 (ffmpeg -i in.avi out.mp4)",
        )
    } else {
        None
    }
}

fn invalid(why: impl Into<String>) -> Error {
    Error::Invalid(why.into())
}

/// A four-character code as text.
fn text(code: &[u8]) -> String {
    code.iter().map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' }).collect()
}

/// A top-level box of the file, by its header: its kind, where it starts, and its header's and its
/// own size.
struct TopBox {
    kind: [u8; 4],
    at: u64,
    header: u64,
    size: u64,
}

/// The top-level boxes, by their headers, up to the end of the file or the first that doesn't
/// parse.
fn top_level(file: &Source, len: u64, name: &str) -> Result<Vec<TopBox>> {
    let mut out = Vec::new();
    let mut at = 0u64;
    while at + 8 <= len {
        let mut head = [0u8; 16];
        let take = usize::try_from(len - at).unwrap_or(16).min(16);
        file.read_exact_at(&mut head[..take], at).map_err(|e| Error::Io(format!("{name}: {e}")))?;
        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
        let (header, size) = match size32 {
            0 => (8, len - at),
            1 if take >= 16 => (16, u64::from_be_bytes([head[8], head[9], head[10], head[11], head[12], head[13], head[14], head[15]])),
            1 => break,
            n => (8, u64::from(n)),
        };
        if size < header {
            break;
        }
        out.push(TopBox { kind, at, header, size });
        at = at.saturating_add(size);
    }
    Ok(out)
}

/// A movie fragment: where its `moof` starts in the file, and the box's body.
type Fragment = (u64, Vec<u8>);

/// The body of `moov` and, when it says the movie is fragmented (`mvex`), the body of each movie
/// fragment (`moof`) with where the fragment starts in the file. A fragment cut short by the end
/// of the file is left out with the ones after it: the frames before it still play.
fn headers(file: &Source, len: u64, name: &str) -> Result<(Vec<u8>, Vec<Fragment>)> {
    let top = top_level(file, len, name)?;
    let read = |b: &TopBox| -> Result<Vec<u8>> {
        let mut body = vec![0; usize::try_from(b.size - b.header).unwrap_or(0)];
        file.read_exact_at(&mut body, b.at + b.header).map_err(|e| Error::Io(format!("{name}: {e}")))?;
        Ok(body)
    };
    let Some(moov) = top.iter().find(|b| &b.kind == b"moov") else {
        let kinds: Vec<String> = top.iter().map(|b| text(&b.kind)).collect();
        return Err(invalid(format!(
            "{name} has no movie header (moov); is it a movie file? (it holds: {})",
            if kinds.is_empty() { "nothing recognizable".to_string() } else { kinds.join(", ") }
        )));
    };
    let body = moov.size - moov.header;
    if body > MAX_MOOV || moov.at + moov.size > len {
        return Err(invalid(format!(
            "{name}: the movie header is {} bytes, past the end of the file or the {} MiB limit",
            body,
            MAX_MOOV >> 20
        )));
    }
    let moov = read(moov)?;
    let mut fragments = Vec::new();
    if child(&moov, b"mvex").ok().flatten().is_some() {
        let mut total = 0u64;
        for b in top.iter().filter(|b| &b.kind == b"moof") {
            if b.at + b.size > len {
                break;
            }
            total += b.size - b.header;
            if total > MAX_MOOF {
                return Err(invalid(format!("{name}: its movie fragment headers are over the {} MiB limit", MAX_MOOF >> 20)));
            }
            fragments.push((b.at, read(b)?));
        }
    }
    Ok((moov, fragments))
}

/// The boxes in `data`: each one's kind and body. A box that overruns `data` ends the list with
/// an error.
fn boxes(data: &[u8]) -> Result<Vec<([u8; 4], &[u8])>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < data.len() {
        let rest = &data[at..];
        if rest.iter().all(|&b| b == 0) {
            // QuickTime ends some containers with a zero word; others pad with zeros.
            break;
        }
        if rest.len() < 8 {
            return Err(invalid("a box is cut short"));
        }
        let size32 = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]);
        let kind = [rest[4], rest[5], rest[6], rest[7]];
        let (header, size) = match size32 {
            0 => (8, rest.len() as u64),
            1 => {
                let big = rest.get(8..16).ok_or_else(|| invalid("a box is cut short"))?;
                (16, u64::from_be_bytes([big[0], big[1], big[2], big[3], big[4], big[5], big[6], big[7]]))
            }
            n => (8, u64::from(n)),
        };
        if size < header || size > rest.len() as u64 {
            return Err(invalid(format!("the {} box says it is {size} bytes, in {} left", text(&kind), rest.len())));
        }
        out.push((kind, &rest[header as usize..size as usize]));
        at += size as usize;
    }
    Ok(out)
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    Ok(boxes(data)?.into_iter().find(|(k, _)| k == kind).map(|(_, body)| body))
}

fn need<'a>(data: &'a [u8], kind: &[u8; 4], within: &str) -> Result<&'a [u8]> {
    child(data, kind)?.ok_or_else(|| invalid(format!("no {} box in {within}", text(kind))))
}

/// Big-endian reads at an offset of a box body.
struct Be<'a>(&'a [u8], &'static str);

impl Be<'_> {
    fn bytes<const N: usize>(&self, at: usize) -> Result<[u8; N]> {
        self.0.get(at..at + N).and_then(|s| s.try_into().ok()).ok_or_else(|| invalid(format!("the {} box is cut short", self.1)))
    }

    fn u16(&self, at: usize) -> Result<u16> {
        self.bytes(at).map(u16::from_be_bytes)
    }

    fn u32(&self, at: usize) -> Result<u32> {
        self.bytes(at).map(u32::from_be_bytes)
    }

    fn i32(&self, at: usize) -> Result<i32> {
        self.bytes(at).map(i32::from_be_bytes)
    }

    fn u64(&self, at: usize) -> Result<u64> {
        self.bytes(at).map(u64::from_be_bytes)
    }

    /// The entry count at `at` for a table of `entry` bytes each starting at `at + 4`: checked
    /// against the body, so a lying count allocates nothing.
    fn count(&self, at: usize, entry: usize) -> Result<usize> {
        let n = self.u32(at)? as usize;
        if n > MAX_SAMPLES || n.checked_mul(entry).and_then(|b| b.checked_add(at + 4)).is_none_or(|end| end > self.0.len()) {
            return Err(invalid(format!("the {} box lists {n} entries but is only {} bytes", self.1, self.0.len())));
        }
        Ok(n)
    }
}

fn parse_moov(moov: &[u8], fragments: &[Fragment], file_len: u64) -> Result<Track> {
    let mut video = None;
    for (kind, track_box) in boxes(moov)? {
        if &kind != TRACK {
            continue;
        }
        // A track that doesn't parse is skipped: a video track may follow it.
        let handler = child(track_box, b"mdia").ok().flatten().and_then(|mdia| {
            let hdlr = child(mdia, b"hdlr").ok().flatten()?;
            Some((mdia, Be(hdlr, "hdlr").bytes::<4>(8).ok()?))
        });
        if let Some((mdia, handler)) = handler
            && &handler == b"vide"
        {
            video = Some((track_box, mdia));
            break;
        }
    }
    let Some((track_box, mdia)) = video else {
        return Err(invalid("it has no video track"));
    };
    let tkhd = need(track_box, b"tkhd", "the video track")?;
    let (quarter_turns, mirror) = orientation(tkhd)?;
    let timescale = time_scale(need(mdia, b"mdhd", "the video track's media")?, "mdhd")?;
    let edit = match child(track_box, b"edts")?.map(|edts| child(edts, b"elst")).transpose()?.flatten() {
        Some(elst) => edit(elst, time_scale(need(moov, b"mvhd", "the movie")?, "mvhd")?, timescale)?,
        None => None,
    };
    let stbl = need(need(mdia, b"minf", "the video track's media")?, b"stbl", "the video track")?;
    let (codec, width, height) = sample_description(need(stbl, b"stsd", "the sample table")?)?;

    let mut samples = sample_table(stbl)?;
    if let Some(mvex) = child(moov, b"mvex")? {
        let id = track_id(tkhd)?;
        let defaults = trex(mvex, id)?;
        for (at, moof) in fragments {
            fragment(moof, *at, id, defaults, &mut samples)?;
        }
    }
    if samples.is_empty() {
        return Err(invalid("its video track has no frames"));
    }

    let mut frames = Vec::with_capacity(samples.len());
    let (mut earliest, mut latest) = (i64::MAX, i64::MIN);
    for (i, s) in samples.iter().enumerate() {
        if s.offset.checked_add(u64::from(s.size)).is_none_or(|end| end > file_len) {
            return Err(invalid(format!("frame {i} lies past the end of the file: it is truncated")));
        }
        if s.size > MAX_SAMPLE_BYTES {
            return Err(invalid(format!("frame {i} is {} bytes", s.size)));
        }
        let too_long = || invalid(format!("frame {i}'s time overflows"));
        let pts = s.dts.checked_add(s.offset_to_show).ok_or_else(too_long)?;
        let frame_end = pts.checked_add(i64::from(s.duration)).ok_or_else(too_long)?;
        earliest = earliest.min(pts);
        latest = latest.max(frame_end);
        frames.push(Entry { offset: s.offset, size: s.size, pts, sync: s.sync });
    }
    // The edit's start is time 0, or with no edit list the earliest frame.
    let (start, length) = edit.unwrap_or((earliest, None));
    let past = |start: i64| {
        invalid(format!(
            "its edit list plays from {} s, after the last frame",
            Duration::from_nanos(u64::try_from(i128::from(start) * 1_000_000_000 / i128::from(timescale)).unwrap_or(0)).as_secs_f64()
        ))
    };
    // Refuse a start past the last frame before any subtraction from it.
    if start >= latest {
        return Err(past(start));
    }
    let available = latest - start;
    let end = length.map_or(available, |l| l.min(available));
    for f in &mut frames {
        f.pts = f.pts.checked_sub(start).ok_or_else(|| invalid("its edit list starts too far from its frames"))?;
    }
    // The frame showing when the edit starts: the last to start at or before it, else the first after.
    let shown_from = frames.iter().map(|f| f.pts).filter(|&p| p <= 0).max().unwrap_or(0);
    if end <= 0 || !frames.iter().any(|f| f.pts >= shown_from && f.pts < end) {
        return Err(past(start));
    }
    let reorders = frames.windows(2).any(|w| w[1].pts < w[0].pts);
    Ok(Track { timescale, width, height, codec, quarter_turns, mirror, frames, end, shown_from, reorders })
}

/// One frame as a sample table or a track run lists it, before the edit list moves it.
#[derive(Clone, Copy, Debug)]
struct Sample {
    offset: u64,
    size: u32,
    /// Decoding time, in the track's time scale.
    dts: i64,
    duration: u32,
    /// Presentation time minus decoding time (`ctts`, a run's composition offset).
    offset_to_show: i64,
    sync: bool,
}

/// The frames the sample table (`stbl`) lists, decoding times running from 0. A fragmented
/// movie's table may list none.
fn sample_table(stbl: &[u8]) -> Result<Vec<Sample>> {
    let sizes = sample_sizes(need(stbl, b"stsz", "the sample table")?)?;
    let offsets = chunk_offsets(stbl, &sizes)?;
    let durations = durations(need(stbl, b"stts", "the sample table")?, sizes.len())?;
    let composition = match child(stbl, b"ctts")? {
        Some(ctts) => Some(composition_offsets(ctts, sizes.len())?),
        None => None,
    };
    let syncs = match child(stbl, b"stss")? {
        Some(stss) => Some(sync_samples(stss, sizes.len())?),
        None => None,
    };
    let mut out = Vec::with_capacity(sizes.len());
    let mut dts = 0i64;
    for (i, (&size, &offset)) in sizes.iter().zip(&offsets).enumerate() {
        let sync = syncs.as_ref().is_none_or(|s| s.binary_search(&(i as u32)).is_ok());
        let offset_to_show = composition.as_ref().map_or(0, |c| i64::from(c[i]));
        out.push(Sample { offset, size, dts, duration: durations[i], offset_to_show, sync });
        dts = dts.checked_add(i64::from(durations[i])).ok_or_else(|| invalid(format!("frame {i}'s time overflows")))?;
    }
    Ok(out)
}

/// `tkhd`'s track ID: what a movie fragment's track fragments (`tfhd`) name.
fn track_id(tkhd: &[u8]) -> Result<u32> {
    let b = Be(tkhd, "tkhd");
    b.u32(if b.bytes::<1>(0)?[0] == 1 { 20 } else { 12 })
}

/// A sample flags word's `sample_is_non_sync_sample` bit (ISO/IEC 14496-12 8.8.3.1).
const NON_SYNC: u32 = 0x0001_0000;

/// What a track's fragments leave out of a frame: its duration, size and flags.
#[derive(Clone, Copy, Debug, Default)]
struct Defaults {
    duration: u32,
    size: u32,
    flags: u32,
}

/// The track's defaults for its fragments (`trex` in `mvex`): none when it has no entry.
fn trex(mvex: &[u8], id: u32) -> Result<Defaults> {
    for (kind, body) in boxes(mvex)? {
        let b = Be(body, "trex");
        if &kind == b"trex" && b.u32(4)? == id {
            return Ok(Defaults { duration: b.u32(12)?, size: b.u32(16)?, flags: b.u32(20)? });
        }
    }
    Ok(Defaults::default())
}

/// Appends the frames movie fragment `moof` (starting at `moof_at` in the file) holds of track
/// `id`: each track fragment's (`traf`) runs (`trun`), with the fragment header's (`tfhd`) and
/// the movie's (`trex`) defaults for what a run leaves out. A fragment's decoding time is its
/// `tfdt`, or without one the end of the frames before it.
fn fragment(moof: &[u8], moof_at: u64, id: u32, trex: Defaults, samples: &mut Vec<Sample>) -> Result<()> {
    // A track fragment with no base of its own starts where the one before it in this fragment
    // ended, the first at the fragment's start.
    let mut data_end = moof_at;
    for (kind, traf) in boxes(moof)? {
        if &kind != b"traf" {
            continue;
        }
        let tfhd = Be(need(traf, b"tfhd", "a track fragment")?, "tfhd");
        let flags = tfhd.u32(0)? & 0x00ff_ffff;
        if tfhd.u32(4)? != id {
            continue;
        }
        let mut at = 8;
        let mut field = |present: bool, wide: bool| -> Result<Option<u64>> {
            if !present {
                return Ok(None);
            }
            let v = if wide { tfhd.u64(at)? } else { u64::from(tfhd.u32(at)?) };
            at += if wide { 8 } else { 4 };
            Ok(Some(v))
        };
        let base_offset = field(flags & 0x01 != 0, true)?;
        field(flags & 0x02 != 0, false)?; // the sample description: the track's first is read
        let narrow = |v: Option<u64>, default: u32| v.map_or(default, |v| v as u32);
        let defaults = Defaults {
            duration: narrow(field(flags & 0x08 != 0, false)?, trex.duration),
            size: narrow(field(flags & 0x10 != 0, false)?, trex.size),
            flags: narrow(field(flags & 0x20 != 0, false)?, trex.flags),
        };
        let base = match base_offset {
            Some(offset) => offset,
            None if flags & 0x02_0000 != 0 => moof_at,
            None => data_end,
        };
        let mut dts = match child(traf, b"tfdt")? {
            Some(tfdt) => {
                let b = Be(tfdt, "tfdt");
                let time = if b.bytes::<1>(0)?[0] == 1 { b.u64(4)? } else { u64::from(b.u32(4)?) };
                i64::try_from(time).map_err(|_| invalid("a movie fragment's decoding time overflows"))?
            }
            None => samples
                .last()
                .map_or(Some(0), |s| s.dts.checked_add(i64::from(s.duration)))
                .ok_or_else(|| invalid("a movie fragment's decoding time overflows"))?,
        };
        let mut cursor = base;
        for (kind, trun) in boxes(traf)? {
            if &kind != b"trun" {
                continue;
            }
            cursor = track_run(trun, base, cursor, defaults, &mut dts, samples)?;
        }
        data_end = cursor;
    }
    Ok(())
}

/// Appends a track run's (`trun`) frames, the first at its data offset from `base` or else at
/// `cursor`, decoding times from `dts` on; where its data ends.
fn track_run(trun: &[u8], base: u64, cursor: u64, defaults: Defaults, dts: &mut i64, samples: &mut Vec<Sample>) -> Result<u64> {
    let b = Be(trun, "trun");
    let flags = b.u32(0)? & 0x00ff_ffff;
    let mut at = 8;
    let mut offset = cursor;
    if flags & 0x01 != 0 {
        offset = base.checked_add_signed(i64::from(b.i32(at)?)).ok_or_else(|| invalid("a track run's data offset is before the file"))?;
        at += 4;
    }
    let first_flags = if flags & 0x04 != 0 {
        at += 4;
        Some(b.u32(at - 4)?)
    } else {
        None
    };
    let each = [0x100, 0x200, 0x400, 0x800].iter().filter(|&&f| flags & f != 0).count() * 4;
    let n = b.u32(4)? as usize;
    if n > MAX_SAMPLES.saturating_sub(samples.len()) {
        return Err(invalid(format!("its fragments hold more than {MAX_SAMPLES} frames")));
    }
    if n.checked_mul(each).and_then(|bytes| bytes.checked_add(at)).is_none_or(|end| end > trun.len()) {
        return Err(invalid(format!("the trun box lists {n} entries but is only {} bytes", trun.len())));
    }
    samples.reserve(n);
    for i in 0..n {
        let mut next = |present: bool| -> Result<Option<u32>> {
            if !present {
                return Ok(None);
            }
            at += 4;
            b.u32(at - 4).map(Some)
        };
        let duration = next(flags & 0x100 != 0)?.unwrap_or(defaults.duration);
        let size = next(flags & 0x200 != 0)?.unwrap_or(defaults.size);
        let sample_flags = next(flags & 0x400 != 0)?.or(first_flags.filter(|_| i == 0)).unwrap_or(defaults.flags);
        // Version 0's offsets are unsigned, but writers put negative ones in them too: read as
        // `ctts` is.
        let offset_to_show = next(flags & 0x800 != 0)?.map_or(0, |o| i64::from(o as i32));
        if size == 0 {
            return Err(invalid(format!("frame {} of a movie fragment has no size", samples.len())));
        }
        samples.push(Sample { offset, size, dts: *dts, duration, offset_to_show, sync: sample_flags & NON_SYNC == 0 });
        offset = offset.saturating_add(u64::from(size));
        *dts = dts.checked_add(i64::from(duration)).ok_or_else(|| invalid("a movie fragment's decoding time overflows"))?;
    }
    Ok(offset)
}

/// `mvhd`'s or `mdhd`'s time scale: units a second, never 0.
fn time_scale(header: &[u8], kind: &'static str) -> Result<u32> {
    let b = Be(header, kind);
    let scale = if b.bytes::<1>(0)?[0] == 1 { b.u32(20)? } else { b.u32(12)? };
    if scale == 0 {
        return Err(invalid(format!("its {kind} box has a time scale of 0")));
    }
    Ok(scale)
}

/// The part of the media an edit list (`elst`) plays: where it starts and, unless it runs to the
/// media's end, how long it is, both in the media's time scale. Segment lengths are in the
/// movie's (`mvhd`) time scale. Empty edits at the start (a delay before the video) are dropped:
/// a looping camera has nothing to show then. Segments that follow on from each other in the
/// media are one; anything else (a splice, a held frame, another rate, an empty edit after the
/// video starts) is refused, naming it. `None` when the list holds only empty edits.
fn edit(elst: &[u8], movie_scale: u32, media_scale: u32) -> Result<Option<(i64, Option<i64>)>> {
    let b = Be(elst, "elst");
    let wide = b.bytes::<1>(0)?[0] == 1;
    let entry = if wide { 20 } else { 12 };
    let refuse = |what: &str| {
        Err(Error::Unsupported(format!(
            "its edit list {what}, which this host doesn't play; export it again (flattened), or re-encode it as H.264 in an MP4"
        )))
    };
    let mut span: Option<(i64, Option<i64>)> = None;
    for i in 0..b.count(4, entry)? {
        let at = 8 + entry * i;
        let (duration, media_time, rate) = if wide {
            (b.u64(at)?, b.bytes::<8>(at + 8).map(i64::from_be_bytes)?, b.i32(at + 16)?)
        } else {
            (u64::from(b.u32(at)?), i64::from(b.i32(at + 4)?), b.i32(at + 8)?)
        };
        // A length of 0 runs to the end of the media.
        let length = (duration > 0)
            .then(|| i64::try_from(i128::from(duration) * i128::from(media_scale) / i128::from(movie_scale)).unwrap_or(i64::MAX));
        if media_time == -1 {
            if span.is_some() {
                return refuse("leaves a gap after the video starts");
            }
            continue;
        }
        if media_time < 0 {
            return refuse(&format!("starts at {media_time}"));
        }
        if rate != 0x0001_0000 {
            return refuse(if rate == 0 { "holds a frame (a dwell)" } else { "changes the playback rate" });
        }
        span = match span {
            None => Some((media_time, length)),
            Some((start, Some(len))) if start.checked_add(len) == Some(media_time) => Some((start, length.map(|l| len.saturating_add(l)))),
            Some(_) => return refuse("splices segments together"),
        };
    }
    Ok(span)
}

/// `tkhd`'s matrix as quarter turns clockwise and whether it mirrors: a portrait recording's
/// turn, a front camera's mirror. A mirrored matrix (negative determinant) is a mirror of x
/// followed by the turn, which is the nearest quarter turn to the matrix's first column with the
/// mirror taken out. A scale or an unusable matrix (all zeros, no turn and no mirror) doesn't
/// stop the file playing.
fn orientation(tkhd: &[u8]) -> Result<(u8, bool)> {
    let b = Be(tkhd, "tkhd");
    // Version 0 has 32-bit times, version 1 64-bit ones; then the track's layer, group and volume.
    let at = if b.bytes::<1>(0)?[0] == 1 { 52 } else { 40 };
    // The matrix (a b u c d v x y w) is 16.16 fixed point but for its last column; `x' = a x + c y`
    // and `y' = b x + d y` on screen coordinates, so a clockwise quarter turn is (0, 1, -1, 0).
    let (a, bb, c, d) = (b.i32(at)?, b.i32(at + 4)?, b.i32(at + 12)?, b.i32(at + 16)?);
    let mirror = i64::from(a) * i64::from(d) < i64::from(bb) * i64::from(c);
    // `M = R H` with `H` mirroring x, so `R`'s first column is `M`'s negated.
    let (a, bb) = if mirror { (a.saturating_neg(), bb.saturating_neg()) } else { (a, bb) };
    let turns = match (a.unsigned_abs() >= bb.unsigned_abs(), a > 0, bb > 0) {
        _ if a == 0 && bb == 0 => 0,
        (true, true, _) => 0,
        (true, false, _) => 2,
        (false, _, true) => 1,
        (false, _, false) => 3,
    };
    Ok((turns, mirror))
}

/// The first sample entry of `stsd`: its codec, width and height.
fn sample_description(stsd: &[u8]) -> Result<(Codec, u32, u32)> {
    let b = Be(stsd, "stsd");
    if b.u32(4)? == 0 {
        return Err(invalid("its video track has no sample description"));
    }
    let (kind, entry) =
        boxes(&stsd[8..]).and_then(|v| v.into_iter().next().ok_or_else(|| invalid("its video track has no sample description")))?;
    let e = Be(entry, "sample entry");
    // 6 reserved bytes and the data reference, then the visual sample entry's 70 bytes. A codec
    // that isn't read is named even when its entry is short or odd.
    let (width, height) = (u32::from(e.u16(24).unwrap_or(0)), u32::from(e.u16(26).unwrap_or(0)));
    let depth = e.u16(74).unwrap_or(0);
    let codec = match &kind {
        b"avc1" | b"avc3" => {
            let config =
                child(entry.get(78..).unwrap_or_default(), b"avcC")?.ok_or_else(|| invalid("an H.264 track without its avcC box"))?;
            Codec::Avc(avc_config(config)?)
        }
        b"hvc1" | b"hev1" => {
            let config =
                child(entry.get(78..).unwrap_or_default(), b"hvcC")?.ok_or_else(|| invalid("an HEVC track without its hvcC box"))?;
            Codec::Hevc(hevc_config(config)?)
        }
        b"vp09" => Codec::Vp9,
        // `av1C`: a marker and version byte, three bytes of profile and layout, then the
        // configuration OBUs. A track without it has them in its samples.
        b"av01" => match child(entry.get(78..).unwrap_or_default(), b"av1C")? {
            Some(av1c) if av1c.len() >= 4 && av1c[0] == 0x81 => Codec::Av1(av1c[4..].to_vec()),
            Some(_) => return Err(invalid("an AV1 track's av1C box isn't version 1")),
            None => Codec::Av1(Vec::new()),
        },
        b"jpeg" => Codec::Jpeg,
        b"raw " if depth == 24 => Codec::Raw24,
        b"raw " => Codec::Other(format!("raw {depth}-bit")),
        other => Codec::Other(text(other)),
    };
    Ok((codec, width, height))
}

fn avc_config(avcc: &[u8]) -> Result<AvcConfig> {
    let b = Be(avcc, "avcC");
    let length_size = usize::from(b.bytes::<1>(4)?[0] & 3) + 1;
    let mut at = 5;
    let mut sets = |mask: u8| -> Result<Vec<Vec<u8>>> {
        let n = usize::from(b.bytes::<1>(at)?[0] & mask);
        at += 1;
        (0..n)
            .map(|_| {
                let len = usize::from(b.u16(at)?);
                let set = avcc.get(at + 2..at + 2 + len).ok_or_else(|| invalid("the avcC box is cut short"))?.to_vec();
                at += 2 + len;
                Ok(set)
            })
            .collect()
    };
    let mut sets_out = sets(0x1f)?;
    sets_out.extend(sets(0xff)?);
    Ok(AvcConfig { length_size, sets: sets_out })
}

/// `hvcC`: 22 bytes of profile, level and layout (the length size in the last), then arrays of
/// NAL units by type. The video, sequence and picture parameter sets (types 32, 33 and 34) are
/// kept, in that order; SEI and anything else is left out.
fn hevc_config(hvcc: &[u8]) -> Result<AvcConfig> {
    let b = Be(hvcc, "hvcC");
    let length_size = usize::from(b.bytes::<1>(21)?[0] & 3) + 1;
    let arrays = b.bytes::<1>(22)?[0];
    let mut at = 23;
    let mut by_type: [Vec<Vec<u8>>; 3] = Default::default();
    for _ in 0..arrays {
        let kind = b.bytes::<1>(at)?[0] & 0x3f;
        let n = b.u16(at + 1)?;
        at += 3;
        for _ in 0..n {
            let len = usize::from(b.u16(at)?);
            let unit = hvcc.get(at + 2..at + 2 + len).ok_or_else(|| invalid("the hvcC box is cut short"))?;
            if let Some(list) = kind.checked_sub(32).and_then(|i| by_type.get_mut(usize::from(i))) {
                list.push(unit.to_vec());
            }
            at += 2 + len;
        }
    }
    Ok(AvcConfig { length_size, sets: by_type.into_iter().flatten().collect() })
}

fn sample_sizes(stsz: &[u8]) -> Result<Vec<u32>> {
    let b = Be(stsz, "stsz");
    let (uniform, n) = (b.u32(4)?, b.u32(8)? as usize);
    if n > MAX_SAMPLES {
        return Err(invalid(format!("it has {n} frames; the limit is {MAX_SAMPLES}")));
    }
    if uniform != 0 {
        return Ok(vec![uniform; n]);
    }
    let n = b.count(8, 4)?;
    (0..n).map(|i| b.u32(12 + 4 * i)).collect()
}

/// Each sample's file offset, from the chunk offsets (`stco`, `co64`) and how many samples each
/// chunk holds (`stsc`).
fn chunk_offsets(stbl: &[u8], sizes: &[u32]) -> Result<Vec<u64>> {
    let samples = sizes.len();
    let chunks: Vec<u64> = if let Some(stco) = child(stbl, b"stco")? {
        let b = Be(stco, "stco");
        (0..b.count(4, 4)?).map(|i| b.u32(8 + 4 * i).map(u64::from)).collect::<Result<_>>()?
    } else {
        let co64 = need(stbl, b"co64", "the sample table (no stco either)")?;
        let b = Be(co64, "co64");
        (0..b.count(4, 8)?).map(|i| b.u64(8 + 8 * i)).collect::<Result<_>>()?
    };
    let stsc = Be(need(stbl, b"stsc", "the sample table")?, "stsc");
    let runs: Vec<(usize, usize)> =
        (0..stsc.count(4, 12)?).map(|i| Ok((stsc.u32(8 + 12 * i)? as usize, stsc.u32(12 + 12 * i)? as usize))).collect::<Result<_>>()?;
    let mut out = Vec::with_capacity(samples);
    for (chunk, &base) in chunks.iter().enumerate() {
        let per = match runs.iter().rposition(|&(first, _)| first <= chunk + 1) {
            Some(i) => runs[i].1,
            None => return Err(invalid("the first chunk has no entry in the sample-to-chunk table")),
        };
        let mut at = base;
        for _ in 0..per {
            let i = out.len();
            if i >= samples {
                return Ok(out);
            }
            out.push(at);
            at = at.saturating_add(u64::from(sizes[i]));
        }
    }
    if out.len() != samples {
        return Err(invalid(format!("its chunks hold {} frames but the table lists {samples}", out.len())));
    }
    Ok(out)
}

/// Each sample's duration, in the time scale, from the run-length table (`stts`).
fn durations(stts: &[u8], samples: usize) -> Result<Vec<u32>> {
    let b = Be(stts, "stts");
    let mut out = Vec::with_capacity(samples);
    for i in 0..b.count(4, 8)? {
        let (count, delta) = (b.u32(8 + 8 * i)? as usize, b.u32(12 + 8 * i)?);
        // A table that runs past the frames listed (a cut recording) is cut to them.
        out.extend(std::iter::repeat_n(delta, count.min(samples.saturating_sub(out.len()))));
    }
    if out.len() < samples {
        // Frames past the table last as long as the last entry.
        let last = out.last().copied().unwrap_or(0);
        out.resize(samples, last);
    }
    Ok(out)
}

/// Each sample's offset from its decoding time to its presentation time (`ctts`).
fn composition_offsets(ctts: &[u8], samples: usize) -> Result<Vec<i32>> {
    let b = Be(ctts, "ctts");
    let mut out = Vec::with_capacity(samples);
    for i in 0..b.count(4, 8)? {
        let (count, offset) = (b.u32(8 + 8 * i)? as usize, b.i32(12 + 8 * i)?);
        out.extend(std::iter::repeat_n(offset, count.min(samples.saturating_sub(out.len()))));
    }
    out.resize(samples, 0);
    Ok(out)
}

/// The keyframes (`stss`): zero-based, ascending.
fn sync_samples(stss: &[u8], samples: usize) -> Result<Vec<u32>> {
    let b = Be(stss, "stss");
    let mut out = (0..b.count(4, 4)?).map(|i| b.u32(8 + 4 * i).map(|n| n.saturating_sub(1))).collect::<Result<Vec<u32>>>()?;
    out.retain(|&n| (n as usize) < samples);
    out.sort_unstable();
    Ok(out)
}

#[cfg(test)]
pub(crate) mod build;

#[cfg(test)]
mod tests {
    use super::build::{Build, Edit, Fragments, matrix};
    use super::*;

    fn frames(n: u8) -> Vec<Vec<u8>> {
        (0..n).map(|i| vec![i; 10 + usize::from(i)]).collect()
    }

    fn open(b: &Build, name: &str) -> Result<Movie> {
        let clip = b.write(name);
        Movie::open(&clip.0)
    }

    fn ok(r: Result<Movie>) -> Movie {
        r.unwrap_or_else(|e| panic!("{e}"))
    }

    fn pts(m: &Movie) -> Vec<i64> {
        m.track.frames.iter().map(|f| f.pts).collect()
    }

    #[test]
    fn a_plain_track_reads_back_with_its_times_size_and_frames() {
        let m = ok(open(&Build::new(b"raw ", 64, 48, frames(4)), "plain"));
        let t = &m.track;
        assert_eq!((t.width, t.height, t.timescale, t.codec.clone()), (64, 48, 1000, Codec::Raw24));
        assert_eq!(pts(&m), [0, 100, 200, 300]);
        assert_eq!((t.end, t.quarter_turns, t.reorders), (400, 0, false));
        assert!(t.frames.iter().all(|f| f.sync), "no stss: every frame is a keyframe");
        for i in 0..4 {
            assert_eq!(m.read(i).unwrap_or_default(), vec![i as u8; 10 + i], "frame {i}");
        }
        assert!(m.read(4).is_err());
        assert_eq!((t.time(250), t.units(Duration::from_millis(250))), (Duration::from_millis(250), 250));
        assert_eq!(t.time(-5), Duration::ZERO);
    }

    #[test]
    fn durations_vary_and_keyframes_come_from_stss() {
        let mut b = Build::new(b"raw ", 64, 48, frames(5));
        b.durations = vec![100, 100, 50, 200];
        b.sync = Some(vec![1, 4]);
        let m = ok(open(&b, "stss"));
        assert_eq!(pts(&m), [0, 100, 200, 250, 450]);
        assert_eq!(m.track.end, 650, "a frame past the table lasts as long as the last entry");
        assert_eq!(m.track.frames.iter().map(|f| f.sync).collect::<Vec<_>>(), [true, false, false, true, false]);
    }

    #[test]
    fn chunks_of_any_size_in_either_offset_width_and_the_moov_either_side() {
        for (per, co64, moov_first) in [(1, false, false), (3, false, true), (3, true, false), (7, true, true), (usize::MAX, false, true)] {
            let mut b = Build::new(b"raw ", 64, 48, frames(7));
            (b.per_chunk, b.co64, b.moov_first) = (per, co64, moov_first);
            let m = ok(open(&b, "chunks"));
            for i in 0..7 {
                assert_eq!(
                    m.read(i).unwrap_or_default(),
                    vec![i as u8; 10 + i],
                    "frame {i}, {per} a chunk, co64 {co64}, moov first {moov_first}"
                );
            }
        }
    }

    #[test]
    fn b_frames_reorder_and_the_earliest_picture_is_time_zero() {
        // Decoding order I P B B shows as I B B P; the usual offset puts the first picture at one
        // frame, which the track's own clock then drops.
        let mut b = Build::new(b"raw ", 64, 48, frames(4));
        b.composition = Some(vec![100, 300, 0, 0]);
        let m = ok(open(&b, "bframes"));
        assert_eq!(pts(&m), [0, 300, 100, 200]);
        assert_eq!(m.track.end, 400, "the last picture finishes at 400, not at the decode clock's 300");
        assert!(m.track.reorders);
        // Negative offsets (version 1): the same order without the shift.
        b.composition = Some(vec![0, 200, -100, -100]);
        let m = ok(open(&b, "bframes-v1"));
        assert_eq!(pts(&m), [0, 300, 100, 200]);
        assert_eq!(m.track.end, 400);
    }

    fn orientation_of(m: &Movie) -> (u8, bool) {
        (m.track.quarter_turns, m.track.mirror)
    }

    #[test]
    fn rotation_and_mirror_come_from_the_matrix() {
        for turns in 0..4 {
            for mirror in [false, true] {
                let mut b = Build::new(b"raw ", 64, 48, frames(1));
                b.matrix = matrix(turns, mirror);
                assert_eq!(orientation_of(&ok(open(&b, "turn"))), (turns, mirror), "{turns} turns, mirrored {mirror}");
            }
        }
        // A vertical flip (y negated) is a mirror of x turned upside down.
        let mut b = Build::new(b"raw ", 64, 48, frames(1));
        b.matrix = [0x0001_0000, 0, 0, 0, -0x0001_0000, 0, 0, 0, 0x4000_0000];
        assert_eq!(orientation_of(&ok(open(&b, "vflip"))), (2, true));
        // A matrix that isn't exactly a quarter turn still plays: its nearest quarter turn, and no
        // turn for one that says nothing.
        for (matrix, turns) in [
            ([0x0001_0000, 0x0001_0000, 0, 0x0001_0000, 0x0001_0000, 0, 0, 0, 0x4000_0000], 0),
            ([0x0000_0100, 0x0001_0000, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000], 1),
            ([-0x0002_0000, 0x0000_0100, 0, 0, -0x0002_0000, 0, 0, 0, 0x4000_0000], 2),
            ([0x0000_0100, -0x0001_0000, 0, 0, 0, 0, 0, 0, 0], 3),
            ([0; 9], 0),
        ] {
            let mut b = Build::new(b"raw ", 64, 48, frames(1));
            b.matrix = matrix;
            assert_eq!(orientation_of(&ok(open(&b, "odd-matrix"))), (turns, false), "{matrix:?}");
        }
    }

    #[test]
    fn a_track_that_does_not_parse_is_skipped_for_the_video_track_after_it() {
        // A first track with no media box at all, then the real one: spliced in front of it.
        let bytes = Build::new(b"raw ", 64, 48, frames(2)).bytes();
        let at = bytes.windows(4).position(|w| w == TRACK).expect("track box") - 4;
        let stub = [&12u32.to_be_bytes()[..], TRACK, &[0; 4]].concat();
        let mut spliced = [&bytes[..at], &stub, &bytes[at..]].concat();
        let moov = spliced.windows(4).position(|w| w == b"moov").expect("moov") - 4;
        let len = u32::from_be_bytes([spliced[moov], spliced[moov + 1], spliced[moov + 2], spliced[moov + 3]]) + 12;
        spliced[moov..moov + 4].copy_from_slice(&len.to_be_bytes());
        let clip = Build::new(b"raw ", 64, 48, frames(1)).write("skip-track");
        std::fs::write(&clip.0, &spliced).unwrap_or_default();
        let m = ok(Movie::open(&clip.0));
        assert_eq!((m.track.frames.len(), m.track.codec.clone()), (2, Codec::Raw24));
    }

    #[test]
    fn tables_that_run_past_the_frames_are_cut_to_them() {
        // The time-to-sample table says 6 frames, the size table lists 4.
        let mut b = Build::new(b"raw ", 64, 48, frames(4));
        b.durations = vec![100; 4];
        let bytes = b.bytes();
        let at = bytes.windows(4).position(|w| w == b"stts").expect("stts") + 12;
        let mut long = bytes.clone();
        long[at..at + 4].copy_from_slice(&6u32.to_be_bytes());
        let clip = b.write("long-stts");
        std::fs::write(&clip.0, &long).unwrap_or_default();
        let m = ok(Movie::open(&clip.0));
        assert_eq!((pts(&m), m.track.end), (vec![0, 100, 200, 300], 400));
    }

    #[test]
    fn a_short_entry_for_a_codec_that_isnt_read_still_names_it() {
        let bytes = Build::new(b"ap4h", 64, 48, frames(2)).bytes();
        // Cut the entry's body to 20 bytes: `stsd`, `stbl`, `minf`, `mdia`, the track box and `moov` sizes
        // shrink with it, which is all the demuxer reads of them.
        let at = bytes.windows(4).position(|w| w == b"ap4h").expect("ap4h") - 4;
        let old = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        let cut = old - 28;
        let mut short = [&bytes[..at + 8 + 20], &bytes[at + old..]].concat();
        short[at..at + 4].copy_from_slice(&28u32.to_be_bytes());
        for kind in [&b"stsd"[..], b"stbl", b"minf", b"mdia", TRACK, b"moov"] {
            let p = short.windows(4).position(|w| w == kind).expect("box") - 4;
            let size = u32::from_be_bytes([short[p], short[p + 1], short[p + 2], short[p + 3]]) as usize - cut;
            short[p..p + 4].copy_from_slice(&(size as u32).to_be_bytes());
        }
        let clip = Build::new(b"raw ", 64, 48, frames(1)).write("short-entry");
        std::fs::write(&clip.0, &short).unwrap_or_default();
        let m = ok(Movie::open(&clip.0));
        assert_eq!((m.track.codec.clone(), m.track.width, m.track.height), (Codec::Other("ap4h".into()), 0, 0));
    }

    #[test]
    fn sample_entries_name_their_codec() {
        let avcc = |sps: &[u8], pps: &[u8]| {
            let mut v = vec![1, 66, 0xc0, 30, 0xff, 0xe1];
            v.extend_from_slice(&(sps.len() as u16).to_be_bytes());
            v.extend_from_slice(sps);
            v.push(1);
            v.extend_from_slice(&(pps.len() as u16).to_be_bytes());
            v.extend_from_slice(pps);
            v
        };
        let mut b = Build::new(b"avc1", 64, 48, frames(2));
        b.avcc = Some(avcc(&[0x67, 1, 2, 3], &[0x68, 4]));
        let m = ok(open(&b, "avc"));
        assert_eq!(m.track.codec, Codec::Avc(AvcConfig { length_size: 4, sets: vec![vec![0x67, 1, 2, 3], vec![0x68, 4]] }));
        let mut b = Build::new(b"avc1", 64, 48, frames(2));
        b.avcc = Some(avcc(&[0x67, 1, 2, 3], &[0x68, 4])[..9].to_vec());
        assert!(matches!(open(&b, "avc-cut").err(), Some(Error::Invalid(m)) if m.contains("avcC")), "a cut avcC box");
        let b = Build::new(b"avc1", 64, 48, frames(2));
        assert!(matches!(open(&b, "avc-none").err(), Some(Error::Invalid(m)) if m.contains("avcC")), "no avcC box");

        assert_eq!(ok(open(&Build::new(b"jpeg", 64, 48, frames(2)), "jpeg")).track.codec, Codec::Jpeg);
        let mut b = Build::new(b"raw ", 64, 48, frames(2));
        b.depth = 16;
        assert_eq!(ok(open(&b, "raw16")).track.codec, Codec::Other("raw 16-bit".into()));
        assert_eq!(ok(open(&Build::new(b"ap4h", 64, 48, frames(2)), "prores")).track.codec, Codec::Other("ap4h".into()));

        // HEVC: the video, sequence and picture parameter sets in that order whatever order the
        // arrays come in, SEI left out, the length size from the 22nd byte.
        let array = |kind: u8, units: &[&[u8]]| {
            let mut v = vec![0x80 | kind];
            v.extend_from_slice(&(units.len() as u16).to_be_bytes());
            for u in units {
                v.extend_from_slice(&(u.len() as u16).to_be_bytes());
                v.extend_from_slice(u);
            }
            v
        };
        let mut hvcc = vec![1; 21];
        hvcc.push(0xfc | 1);
        hvcc.push(4);
        for a in [array(34, &[&[0x44, 1]]), array(39, &[&[0x4e, 9]]), array(32, &[&[0x40, 1]]), array(33, &[&[0x42, 1], &[0x42, 2]])] {
            hvcc.extend_from_slice(&a);
        }
        for code in [b"hvc1", b"hev1"] {
            let mut b = Build::new(code, 64, 48, frames(2));
            b.avcc = Some(hvcc.clone());
            b.config_box = *b"hvcC";
            let want = Codec::Hevc(AvcConfig { length_size: 2, sets: vec![vec![0x40, 1], vec![0x42, 1], vec![0x42, 2], vec![0x44, 1]] });
            assert_eq!(ok(open(&b, "hevc")).track.codec, want);
            let mut b = Build::new(code, 64, 48, frames(2));
            b.avcc = Some(hvcc[..30].to_vec());
            b.config_box = *b"hvcC";
            assert!(matches!(open(&b, "hevc-cut").err(), Some(Error::Invalid(m)) if m.contains("hvcC")), "a cut hvcC box");
            assert!(
                matches!(open(&Build::new(code, 64, 48, frames(2)), "hevc-none").err(), Some(Error::Invalid(m)) if m.contains("hvcC")),
                "no hvcC box"
            );
        }
        // VP9 needs nothing from its entry; AV1 keeps av1C's configuration OBUs, or none without it.
        assert_eq!(ok(open(&Build::new(b"vp09", 64, 48, frames(2)), "vp9")).track.codec, Codec::Vp9);
        assert_eq!(ok(open(&Build::new(b"av01", 64, 48, frames(2)), "av1-bare")).track.codec, Codec::Av1(Vec::new()));
        let mut b = Build::new(b"av01", 64, 48, frames(2));
        b.avcc = Some(vec![0x81, 0, 0x0c, 0, 0x0a, 0x0b, 0, 0, 0]);
        b.config_box = *b"av1C";
        assert_eq!(ok(open(&b, "av1")).track.codec, Codec::Av1(vec![0x0a, 0x0b, 0, 0, 0]));
        b.avcc = Some(vec![0x01, 0, 0, 0]);
        assert!(matches!(open(&b, "av1-v0").err(), Some(Error::Invalid(m)) if m.contains("av1C")));
    }

    #[test]
    fn files_that_are_not_readable_movies_say_why() {
        fn invalid(b: &Build, name: &str) -> String {
            match open(b, name).err() {
                Some(Error::Invalid(m)) => m,
                other => panic!("{other:?}"),
            }
        }
        // No movie header: only the other boxes.
        let clip = Build::new(b"raw ", 64, 48, frames(1)).write("no-moov");
        let bytes = std::fs::read(&clip.0).unwrap_or_default();
        std::fs::write(&clip.0, &bytes[..bytes.len() - moov_len(&bytes)]).unwrap_or_default();
        let err = Movie::open(&clip.0).err();
        assert!(matches!(&err, Some(Error::Invalid(m)) if m.contains("no movie header") && m.contains("ftyp, mdat")), "{err:?}");
        std::fs::write(&clip.0, b"this is a text file, not a movie").unwrap_or_default();
        assert!(matches!(Movie::open(&clip.0).err(), Some(Error::Invalid(m)) if m.contains("no movie header")));
        std::fs::write(&clip.0, b"").unwrap_or_default();
        assert!(matches!(Movie::open(&clip.0).err(), Some(Error::Invalid(m)) if m.contains("no movie header")));

        let mut b = Build::new(b"raw ", 64, 48, frames(2));
        b.handler = *b"soun";
        assert!(invalid(&b, "audio").contains("no video track"));
        // A fragmented movie whose header and fragments hold no frames.
        let mut b = Build::new(b"raw ", 64, 48, frames(0));
        b.fragments = Some(Fragments::new(0, 2));
        assert!(invalid(&b, "fragmented-empty").contains("no frames"));
        assert!(invalid(&Build::new(b"raw ", 64, 48, frames(0)), "empty").contains("no frames"));

        // The media data cut short: the last frame lies past the end.
        let mut b = Build::new(b"raw ", 64, 48, frames(4));
        b.moov_first = true;
        let clip = b.write("cut");
        let bytes = std::fs::read(&clip.0).unwrap_or_default();
        std::fs::write(&clip.0, &bytes[..bytes.len() - 5]).unwrap_or_default();
        let err = Movie::open(&clip.0).err();
        assert!(matches!(&err, Some(Error::Invalid(m)) if m.contains("frame 3") && m.contains("truncated")), "{err:?}");

        // A missing file is an I/O error naming it.
        let err = Movie::open(Path::new("/nonexistent/clip.mp4")).err();
        assert!(matches!(&err, Some(Error::Io(m)) if m.contains("/nonexistent/clip.mp4")), "{err:?}");
    }

    #[test]
    fn webm_matroska_and_avi_files_are_refused_by_name() {
        let clip = Build::new(b"raw ", 64, 48, frames(1)).write("container");
        let webm = [&[0x1a, 0x45, 0xdf, 0xa3][..], &[0x9f, 0x42, 0x86, 0x81, 0x01], b"webm"].concat();
        let avi = [&b"RIFF"[..], &1000u32.to_le_bytes(), b"AVI LIST"].concat();
        for (bytes, what) in [(webm, "WebM or Matroska"), (avi, "AVI")] {
            std::fs::write(&clip.0, &bytes).unwrap_or_default();
            let err = Movie::open(&clip.0).err();
            assert!(
                matches!(&err, Some(Error::Unsupported(m)) if m.contains(what) && m.contains("MP4, M4V and MOV") && m.contains(&clip.0.display().to_string())),
                "{err:?}"
            );
        }
        // A RIFF file that isn't AVI (a WAV) is just not a movie.
        std::fs::write(&clip.0, [&b"RIFF"[..], &4u32.to_le_bytes(), b"WAVE"].concat()).unwrap_or_default();
        assert!(matches!(Movie::open(&clip.0).err(), Some(Error::Invalid(m)) if m.contains("no movie header")));
    }

    /// Five 100-unit frames with the edit list `edits`.
    fn edited(edits: Vec<Edit>) -> Build {
        let mut b = Build::new(b"raw ", 64, 48, frames(5));
        b.edits = Some(edits);
        b
    }

    /// The (first shown, end) of a track and its frames' times.
    fn span(m: &Movie) -> (i64, i64, Vec<i64>) {
        (m.track.shown_from, m.track.end, pts(m))
    }

    #[test]
    fn an_edit_list_picks_the_part_of_the_media_that_plays() {
        // A trimmed clip: 200 units from media time 150. Frame 1 (100..200) shows at the start.
        let m = ok(open(&edited(vec![Edit::new(200, 150)]), "trim"));
        assert_eq!(span(&m), (-50, 200, vec![-150, -50, 50, 150, 250]));
        // Version 1, in a movie time scale of its own: 120 units of 600 a second are 200 of 1000.
        let mut b = edited(vec![Edit::new(120, 100)]);
        (b.edits_v1, b.movie_timescale) = (true, Some(600));
        assert_eq!(span(&ok(open(&b, "trim-v1"))), (0, 200, vec![-100, 0, 100, 200, 300]));
        // Empty edits before it (a delay) are dropped; a length of 0 runs to the media's end.
        let m = ok(open(&edited(vec![Edit::new(500, -1), Edit::new(0, 200)]), "delay"));
        assert_eq!(span(&m), (0, 300, vec![-200, -100, 0, 100, 200]));
        // Segments that follow on in the media are one.
        let m = ok(open(&edited(vec![Edit::new(100, 100), Edit::new(200, 200)]), "joined"));
        assert_eq!(span(&m), (0, 300, vec![-100, 0, 100, 200, 300]));
        // A segment longer than the media ends with it.
        assert_eq!(ok(open(&edited(vec![Edit::new(10_000, 0)]), "long")).track.end, 500);
        // An edit list of empty edits only says nothing: the earliest frame is time 0.
        assert_eq!(span(&ok(open(&edited(vec![Edit::new(100, -1)]), "empty-only"))), (0, 500, vec![0, 100, 200, 300, 400]));
        // An edit starting before the first frame: it shows first, at its own time.
        let mut b = edited(vec![Edit::new(0, 0)]);
        b.composition = Some(vec![50; 5]);
        assert_eq!(span(&ok(open(&b, "early"))), (0, 550, vec![50, 150, 250, 350, 450]));
    }

    #[test]
    fn edit_lists_this_host_does_not_play_are_refused_by_what_they_do() {
        let dwell = Edit { rate: 0, ..Edit::new(100, 100) };
        let fast = Edit { rate: 0x0002_0000, ..Edit::new(100, 100) };
        for (edits, what) in [
            (vec![Edit::new(100, 300), Edit::new(100, 0)], "splices"),
            (vec![dwell], "holds a frame"),
            (vec![fast], "rate"),
            (vec![Edit::new(100, 0), Edit::new(100, -1), Edit::new(100, 100)], "gap"),
            (vec![Edit::new(100, -2)], "starts at -2"),
        ] {
            let err = open(&edited(edits), "edit-refused").err();
            assert!(
                matches!(&err, Some(Error::Unsupported(m)) if m.contains(what) && m.contains("edit list") && m.contains(".mp4")),
                "{what}: {err:?}"
            );
        }
        // An edit after the last frame leaves nothing to show.
        let err = open(&edited(vec![Edit::new(100, 900)]), "edit-past").err();
        assert!(matches!(&err, Some(Error::Invalid(m)) if m.contains("after the last frame")), "{err:?}");
    }

    /// The frames of a movie read back, in decoding order.
    fn contents(m: &Movie) -> Vec<Vec<u8>> {
        (0..m.track.frames.len()).map(|i| m.read(i).unwrap_or_else(|e| panic!("frame {i}: {e}"))).collect()
    }

    #[test]
    fn a_fragmented_movie_reads_its_frames_from_every_fragment() {
        // Seven frames, keyframes 1 and 4 (1-based): none in the header or three, two or three a
        // fragment, with and without decoding times, sizes and durations from the defaults.
        for f in [
            Fragments::new(0, 2),
            Fragments::new(3, 2),
            Fragments::new(1, 3),
            Fragments { tfdt: false, ..Fragments::new(2, 2) },
            Fragments { defaults: true, ..Fragments::new(0, 3) },
        ] {
            let all: Vec<Vec<u8>> = if f.defaults { vec![vec![7; 12]; 7] } else { frames(7) };
            let mut b = Build::new(b"raw ", 64, 48, all.clone());
            b.sync = Some(vec![1, 4]);
            b.fragments = Some(f);
            let m = ok(open(&b, "fragmented"));
            let what = format!("{} in the header, {} a fragment, tfdt {}, defaults {}", f.in_moov, f.per, f.tfdt, f.defaults);
            assert_eq!(pts(&m), [0, 100, 200, 300, 400, 500, 600], "{what}");
            assert_eq!(m.track.end, 700, "{what}");
            assert_eq!(
                m.track.frames.iter().map(|f| f.sync).collect::<Vec<_>>(),
                [true, false, false, true, false, false, false],
                "{what}"
            );
            assert_eq!(contents(&m), all, "{what}");
        }
    }

    #[test]
    fn a_fragmented_movie_reorders_and_takes_its_edit_list() {
        // I P B B in two fragments: shown as I B B P, the first picture at one frame's offset,
        // which the edit list (a B-frame delay of 100) takes out.
        let mut b = Build::new(b"raw ", 64, 48, frames(4));
        b.composition = Some(vec![100, 300, 0, 0]);
        b.fragments = Some(Fragments::new(0, 2));
        b.edits = Some(vec![Edit::new(0, 100)]);
        let m = ok(open(&b, "fragmented-bframes"));
        assert_eq!((pts(&m), m.track.end, m.track.reorders), (vec![0, 300, 100, 200], 400, true));
    }

    #[test]
    fn fragments_that_lie_fail_and_a_cut_last_fragment_leaves_the_frames_before_it() {
        let mut b = Build::new(b"raw ", 64, 48, frames(6));
        b.fragments = Some(Fragments::new(0, 2));
        let bytes = b.bytes();
        let clip = b.write("fragment-lies");
        let runs: Vec<usize> = bytes.windows(4).enumerate().filter(|(_, w)| w == b"trun").map(|(i, _)| i).collect();
        // The first run's sample count (after its version and flags) says four billion.
        let mut lying = bytes.clone();
        lying[runs[0] + 8..runs[0] + 12].copy_from_slice(&u32::MAX.to_be_bytes());
        std::fs::write(&clip.0, &lying).unwrap_or_default();
        let err = Movie::open(&clip.0).err();
        assert!(matches!(&err, Some(Error::Invalid(m)) if m.contains("frames") || m.contains("trun")), "{err:?}");
        // The first run's data offset points past the end of the file.
        let mut past = bytes.clone();
        past[runs[0] + 12..runs[0] + 16].copy_from_slice(&0x7fff_0000u32.to_be_bytes());
        std::fs::write(&clip.0, &past).unwrap_or_default();
        let err = Movie::open(&clip.0).err();
        assert!(matches!(&err, Some(Error::Invalid(m)) if m.contains("truncated")), "{err:?}");
        // The file cut inside its last fragment: the two before it play.
        let last_moof = bytes.windows(4).rposition(|w| w == b"moof").expect("moof") - 4;
        std::fs::write(&clip.0, &bytes[..last_moof + 20]).unwrap_or_default();
        let m = ok(Movie::open(&clip.0));
        assert_eq!((pts(&m), contents(&m)), (vec![0, 100, 200, 300], frames(4)));
    }

    #[test]
    fn a_fragmented_file_another_muxer_wrote_reads_whole() {
        // fixtures/README.md: ffmpeg's MOV muxer, Motion JPEG, an empty header and three fragments.
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/clip-mjpeg-frag-64x48.mov");
        let m = ok(Movie::open(&path));
        assert_eq!((m.track.codec.clone(), m.track.width, m.track.height), (Codec::Jpeg, 64, 48));
        assert_eq!(
            m.track.frames.iter().map(|f| m.track.time(f.pts).as_millis()).collect::<Vec<_>>(),
            [0, 100, 200, 300, 400, 500, 600, 700]
        );
        assert!(contents(&m).iter().all(|jpeg| jpeg.starts_with(&[0xff, 0xd8])), "every frame is a JPEG");
        // ffmpeg's MP4 muxer, H.264 with B-frames, a fragment for each keyframe.
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/clip-x264-frag-64x48.mp4");
        let m = ok(Movie::open(&path));
        let t = &m.track;
        assert!(matches!(t.codec, Codec::Avc(_)) && t.reorders);
        assert_eq!((0..8).filter(|&i| t.frames[i].sync).collect::<Vec<_>>(), [0, 4]);
        let mut times: Vec<u128> = t.frames.iter().map(|f| t.time(f.pts).as_millis()).collect();
        times.sort_unstable();
        assert_eq!(times, [0, 100, 200, 300, 400, 500, 600, 700]);
    }

    /// The size of the `moov` box at the end of a file `Build` wrote.
    fn moov_len(bytes: &[u8]) -> usize {
        let top = boxes(bytes).unwrap_or_default();
        top.iter().find(|(k, _)| k == b"moov").map_or(0, |(_, body)| body.len() + 8)
    }

    #[test]
    fn a_table_that_lies_about_its_size_allocates_nothing_and_fails() {
        let bytes = Build::new(b"raw ", 64, 48, frames(4)).bytes();
        // The stts entry count is the u32 after its version and flags: claim four billion.
        let at = bytes.windows(4).position(|w| w == b"stts").expect("stts") + 8;
        let mut lying = bytes.clone();
        lying[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        let clip = Build::new(b"raw ", 64, 48, frames(1)).write("lying");
        std::fs::write(&clip.0, &lying).unwrap_or_default();
        let err = Movie::open(&clip.0).err();
        assert!(matches!(&err, Some(Error::Invalid(m)) if m.contains("stts") && m.contains("entries")), "{err:?}");
        // So does a frame count over the limit.
        let at = bytes.windows(4).position(|w| w == b"stsz").expect("stsz") + 12;
        let mut many = bytes.clone();
        many[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        std::fs::write(&clip.0, &many).unwrap_or_default();
        let err = Movie::open(&clip.0).err();
        assert!(matches!(&err, Some(Error::Invalid(m)) if m.contains("frames; the limit")), "{err:?}");
    }

    #[test]
    fn box_sizes_of_every_kind_are_read() {
        let small = [&12u32.to_be_bytes()[..], b"free", b"abcd"].concat();
        let large = [&1u32.to_be_bytes()[..], b"mdat", &20u64.to_be_bytes(), b"wxyz"].concat();
        let to_end = [&0u32.to_be_bytes()[..], b"junk", b"rest"].concat();
        let all = [small.clone(), large.clone(), to_end].concat();
        let found = boxes(&all).unwrap_or_default();
        assert_eq!(
            found.iter().map(|(k, b)| (text(k), b.to_vec())).collect::<Vec<_>>(),
            [("free".to_string(), b"abcd".to_vec()), ("mdat".to_string(), b"wxyz".to_vec()), ("junk".to_string(), b"rest".to_vec()),]
        );
        assert!(boxes(&small[..10]).is_err(), "cut inside a box");
        assert!(boxes(&[&100u32.to_be_bytes()[..], b"free"].concat()).is_err(), "bigger than what is left");
        assert!(boxes(&[&4u32.to_be_bytes()[..], b"free"].concat()).is_err(), "smaller than its own header");
        assert!(boxes(&[0, 0, 0, 1]).is_err(), "a stray word that isn't a box");
        assert_eq!(boxes(&[0, 0, 0, 0]).map(|b| b.len()), Ok(0), "QuickTime's zero terminator");
        assert_eq!(boxes(&[&small[..], &[0; 4]].concat()).map(|b| b.len()), Ok(1), "after a box too");
        assert_eq!(boxes(&[&small[..], &[0; 20]].concat()).map(|b| b.len()), Ok(1), "and padding of any length");
    }

    fn wide(edits: Vec<Edit>, composition: Option<Vec<i32>>) -> Build {
        let mut b = edited(edits);
        b.edits_v1 = true;
        b.composition = composition;
        b
    }

    #[test]
    fn crafted_edit_lists_and_offsets_fail_instead_of_overflowing() {
        // media_time near i64::MAX with a negative ctts offset: refused before the subtraction.
        for media_time in [i64::MAX, i64::MAX - 1, i64::MAX / 2, 1 << 62] {
            let b = wide(vec![Edit::new(100, media_time)], Some(vec![-5; 5]));
            let err = open(&b, "huge-media-time").err();
            assert!(matches!(&err, Some(Error::Invalid(m)) if m.contains("after the last frame")), "{media_time}: {err:?}");
        }
        // A negative ctts offset alone shifts every frame; the edit still plays.
        let m = ok(open(&wide(vec![Edit::new(0, 0)], Some(vec![-5; 5])), "negative-ctts"));
        assert_eq!(pts(&m), vec![-5, 95, 195, 295, 395]);
        // A huge segment_duration runs to the media's end, and doesn't overflow the join of segments.
        let m = ok(open(&wide(vec![Edit::new(u64::MAX, 0)], None), "huge-duration"));
        assert_eq!(m.track.end, 500);
        let b = wide(vec![Edit::new(u64::MAX, 0), Edit::new(u64::MAX, i64::MAX)], None);
        // The segments join (0 + i64::MAX) and the saturated length is cut to the media.
        assert_eq!(ok(open(&b, "huge-join")).track.end, 500);
        let b = wide(vec![Edit::new(u64::MAX, 100), Edit::new(u64::MAX, i64::MAX)], Some(vec![i32::MIN; 5]));
        assert!(open(&b, "huge-both").is_err());
    }

    #[test]
    fn random_edit_lists_and_offsets_never_panic() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let pick = |r: u64| match r % 5 {
            0 => i64::MAX,
            1 => i64::MIN,
            2 => (r >> 8) as i64,
            3 => ((r >> 8) % 1000) as i64,
            _ => -(((r >> 8) % 1000) as i64),
        };
        for _ in 0..200 {
            let edits = (0..=next() % 3).map(|_| Edit::new(next() >> (next() % 64), pick(next()))).collect();
            let composition = (0..5).map(|_| pick(next()) as i32).collect();
            let mut b = wide(edits, Some(composition));
            b.edits_v1 = next() % 4 != 0;
            let _ = open(&b, "fuzz");
        }
    }

    #[test]
    fn a_file_and_the_same_bytes_in_memory_open_alike() {
        let b = Build::new(b"raw ", 64, 48, frames(4));
        let by_path = ok(open(&b, "by-path"));
        let from_memory = ok(Movie::from_bytes(b.bytes()));
        assert_eq!(pts(&by_path), pts(&from_memory));
        assert_eq!(by_path.read(2).ok(), from_memory.read(2).ok());
        assert!(Movie::from_bytes(b.bytes()[..20].to_vec()).is_err());
    }

    #[test]
    fn mutated_files_never_panic() {
        // Whole files, fragmented or not, with edit lists and B-frame offsets, and every
        // checked-in clip: bytes flipped, 32-bit fields and 64-bit fields set to extremes
        // (box sizes, counts, offsets, times) and the file cut short. Each opens or fails; what opens reads every frame.
        let mut x = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut seeds = Vec::new();
        for f in [Fragments::new(0, 2), Fragments::new(2, 3), Fragments { tfdt: false, defaults: true, ..Fragments::new(1, 2) }] {
            let mut b = Build::new(b"raw ", 64, 48, frames(7));
            b.sync = Some(vec![1, 4]);
            b.composition = Some(vec![100, 300, 0, 100, 0, 200, 0]);
            b.edits = Some(vec![Edit::new(500, 100)]);
            b.fragments = Some(f);
            seeds.push(b.bytes());
        }
        let fixtures = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures");
        for entry in std::fs::read_dir(&fixtures).unwrap_or_else(|e| panic!("{e}")) {
            let path = entry.unwrap_or_else(|e| panic!("{e}")).path();
            if matches!(path.extension().and_then(|e| e.to_str()), Some("mp4" | "mov")) {
                seeds.push(std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())));
            }
        }
        for seed in &seeds {
            for _ in 0..500 {
                let mut bytes = seed.clone();
                for _ in 0..=next() % 4 {
                    let at = (next() % bytes.len() as u64) as usize;
                    match next() % 5 {
                        0 => bytes[at] ^= 1 << (next() % 8),
                        4 => {
                            let value = [u64::MAX, i64::MAX as u64, 1 << 63, 1 << 32][(next() % 4) as usize];
                            let end = (at + 8).min(bytes.len());
                            bytes[at..end].copy_from_slice(&value.to_be_bytes()[..end - at]);
                        }
                        1 => {
                            let value = [0u32, 1, 0x7FFF_FFFF, 0x8000_0000, u32::MAX, next() as u32][(next() % 6) as usize];
                            let end = (at + 4).min(bytes.len());
                            bytes[at..end].copy_from_slice(&value.to_be_bytes()[..end - at]);
                        }
                        2 => bytes.truncate(at.max(1)),
                        _ => bytes[at] = next() as u8,
                    }
                }
                if let Ok(m) = Movie::from_bytes(bytes) {
                    for (i, f) in m.track.frames.iter().enumerate() {
                        let _ = m.read(i);
                        let _ = m.track.time(f.pts);
                    }
                    let _ = m.track.units(Duration::from_secs(u64::MAX));
                }
            }
        }
    }
}
