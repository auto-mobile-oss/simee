//! `webm`: a reader for the WebM a recording keeps (#1046, `docs/design/record-playback.md`).
//!
//! A recording's video ends up as `video.webm`, written by ffmpeg. Before the transcode's
//! `video.webm.part` is renamed into place, [`check`] looks at it without ffprobe: the EBML header
//! parses, the tracks and Cues are there, the first frame is at presentation time 0 and the last
//! one at the recording's span, and each Cue points at a Cluster. A player seeks through
//! [`Info::seek_cue`].
//!
//! [`parse`] reads any `Read + Seek` (a file, or a `Cursor` in tests) and never loads the media:
//! it reads the small header elements into memory and walks each Cluster's blocks by seeking, so
//! a multi-hundred-megabyte file costs one short read per frame. Input is untrusted: sizes are
//! checked against the file's length before anything is allocated, nothing recurses, and a file
//! cut short (a crashed transcode) parses as far as it goes with [`Info::truncated`] set.
//!
//! Limits: the Tracks element must come before the first Cluster (ffmpeg writes it so); only the
//! first video and first audio track are described; laced blocks are read by their first
//! timestamp, which is all a video track has.

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

use sim_core::color::Color;

use crate::order::sort_by_key;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_DOCTYPE: u32 = 0x4282;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEKHEAD: u32 = 0x114D_9B74;
const ID_SEEK: u32 = 0x4DBB;
const ID_SEEK_ID: u32 = 0x53AB;
const ID_SEEK_POSITION: u32 = 0x53AC;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMECODE_SCALE: u32 = 0x2A_D7B1;
const ID_DURATION: u32 = 0x4489;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_CODEC_DELAY: u32 = 0x56AA;
const ID_DEFAULT_DURATION: u32 = 0x23_E383;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_COLOR: u32 = 0x55B0;
const ID_MATRIX: u32 = 0x55B1;
const ID_RANGE: u32 = 0x55B9;
const ID_TRANSFER: u32 = 0x55BA;
const ID_PRIMARIES: u32 = 0x55BB;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQUENCY: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CLUSTER_TIMECODE: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_REFERENCE_BLOCK: u32 = 0xFB;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_TRACK: u32 = 0xF7;
const ID_CUE_CLUSTER_POSITION: u32 = 0xF1;
const ID_TAGS: u32 = 0x1254_C367;
const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_ATTACHMENTS: u32 = 0x1941_A469;

const TRACK_TYPE_VIDEO: u64 = 1;
const TRACK_TYPE_AUDIO: u64 = 2;

/// Matroska's default: one timecode tick is a millisecond.
const DEFAULT_TIMECODE_SCALE: u64 = 1_000_000;
/// The largest header element (Info, Tracks, Cues, the EBML header) read into memory.
const MAX_META_BYTES: u64 = 16 << 20;
/// The most children one header element may hold: a 16 MiB element of two-byte children would
/// otherwise build a vector twelve times its size.
const MAX_CHILDREN: usize = 1 << 18;
/// The most elements [`index`] reads before the first Cluster, and the most places its SeekHead names: ffmpeg
/// writes fewer than ten of each.
const MAX_HEAD_ELEMENTS: usize = 1 << 12;
/// The most elements [`cluster_time`] looks for a Cluster's time in.
const MAX_CLUSTER_HEAD: usize = 16;
/// The most blocks [`blocks_in`] reads from one range.
const MAX_BLOCKS: usize = 1 << 20;
/// The most cue entries one file yields (a Cues element keeps one per track position).
const MAX_CUES: usize = 1 << 20;
/// How far the Info duration may be from the span: the design's two-second segment.
pub const DURATION_SLACK_NS: u64 = 2_000_000_000;
/// How far the first frame may be from presentation time 0.
pub const FIRST_FRAME_SLACK_NS: u64 = 1_000_000;

/// Why a file could not be read at all (a cut-short Cluster is not an error: see [`Info::truncated`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The file ended inside a header element (the EBML header, Info, Tracks or the Segment's start).
    Truncated,
    /// Not EBML, or an EBML document that isn't WebM.
    NotWebm(String),
    /// EBML that breaks its own rules (a bad length, an oversized element, a field out of range).
    Malformed(&'static str),
    /// The host failed to read the file.
    Io(io::ErrorKind),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated => f.write_str("file ends inside a header element"),
            Error::NotWebm(why) => write!(f, "not a WebM file: {why}"),
            Error::Malformed(why) => write!(f, "malformed WebM: {why}"),
            Error::Io(kind) => write!(f, "read failed: {kind}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof { Error::Truncated } else { Error::Io(e.kind()) }
    }
}

type Result<T> = std::result::Result<T, Error>;

/// A track's color element: what it leaves out is unspecified (2), and its range 2 is the full one.
fn read_color(data: &[u8]) -> Result<Color> {
    let (mut codes, mut full) = ([2u8; 3], false);
    for (id, d) in children(data)? {
        let code = || uint(d).map(|v| u8::try_from(v).unwrap_or(2));
        match id {
            ID_PRIMARIES => codes[0] = code()?,
            ID_TRANSFER => codes[1] = code()?,
            ID_MATRIX => codes[2] = code()?,
            ID_RANGE => full = code()? == 2,
            _ => {}
        }
    }
    Ok(Color::from_codes(codes, full))
}

/// The video track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoTrack {
    pub number: u64,
    /// `V_VP9`, `V_VP8`, `V_AV1`.
    pub codec: String,
    pub width: u32,
    pub height: u32,
    /// The track's `DefaultDuration`: one frame, when the muxer wrote it.
    pub default_duration_ns: Option<u64>,
    /// What the track's color element says; [`Color::SCREEN`] without one (a transcode of a Mac's recording from
    /// before #6476).
    pub color: Color,
}

/// The audio track.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AudioTrack {
    pub number: u64,
    /// `A_OPUS`, `A_VORBIS`.
    pub codec: String,
    pub channels: u32,
    pub sample_rate: f64,
    /// How much of what the decoder gives first isn't sound: a block plays this much before its time.
    pub delay_ns: u64,
    /// What the decoder is set up with: an `OpusHead` for Opus.
    pub private: Vec<u8>,
}

/// One Cues entry: a keyframe's time and where its Cluster starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cue {
    pub time_ns: u64,
    pub track: u64,
    /// The Cluster's offset from the start of the Segment's data (see [`Info::file_offset`]).
    pub cluster_offset: u64,
}

/// What [`parse`] found.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Info {
    /// Nanoseconds per timecode tick.
    pub timecode_scale_ns: u64,
    /// The Info element's `Duration`; ffmpeg writes it.
    pub duration_ns: Option<u64>,
    pub video: Option<VideoTrack>,
    pub audio: Option<AudioTrack>,
    /// Cues sorted by time (a Cues element is written in order, a hostile one isn't).
    pub cues: Vec<Cue>,
    /// Each Cluster's offset from the start of the Segment's data, in file order.
    pub clusters: Vec<u64>,
    /// Where the Segment's data starts in the file: Cue and Cluster offsets are relative to it.
    pub segment_data_offset: u64,
    /// Presentation time of the earliest and latest video block.
    pub first_pts_ns: Option<u64>,
    pub last_pts_ns: Option<u64>,
    /// Video blocks, and how many of them are keyframes.
    pub frames: u64,
    pub keyframes: u64,
    /// The file ended before the Segment did: everything above is what came before the cut.
    pub truncated: bool,
}

impl Info {
    /// The last Cue for `track` (the video track when `None`) at or before `pts_ns`: where a seek
    /// starts reading. `None` before the first Cue.
    pub fn seek_cue(&self, pts_ns: u64, track: Option<u64>) -> Option<&Cue> {
        let track = track.or(self.video.as_ref().map(|v| v.number));
        let end = self.cues.partition_point(|c| c.time_ns <= pts_ns);
        self.cues[..end].iter().rev().find(|c| track.is_none_or(|t| c.track == t))
    }

    /// A Cue's Cluster as an absolute file offset.
    pub fn file_offset(&self, cue: &Cue) -> u64 {
        self.segment_data_offset.saturating_add(cue.cluster_offset)
    }
}

/// A recording's time `t_ns` (from the recording clock's origin) as the WebM's presentation time.
/// The first frame arrives `offset_ns` after the origin and ffmpeg moves it to 0, so this is the
/// one place that subtracts it; a `t_ns` before the first frame is 0.
pub fn time_of(t_ns: u64, offset_ns: u64) -> u64 {
    t_ns.saturating_sub(offset_ns)
}

/// The inverse of [`time_of`]: a presentation time as a time on the recording clock.
pub fn recording_time(pts_ns: u64, offset_ns: u64) -> u64 {
    pts_ns.saturating_add(offset_ns)
}

/// What a finished transcode must satisfy, from the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expect {
    /// The recording's span.
    pub span_ns: u64,
    /// `video.offset_ns`.
    pub offset_ns: u64,
    /// One frame at the recording's frame rate: the last frame may be this far from the span.
    pub frame_interval_ns: u64,
}

/// Why [`check`] refused a file. `Display` is the `transcode_failed:<reason>` text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    Truncated,
    NoVideo,
    NoFrames,
    NoCues,
    FirstFrame { pts_ns: u64 },
    LastFrame { pts_ns: u64, want_ns: u64 },
    Duration { duration_ns: Option<u64>, want_ns: u64 },
    CueOutsideCluster { cluster_offset: u64 },
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckError::Truncated => f.write_str("webm_truncated"),
            CheckError::NoVideo => f.write_str("webm_no_video_track"),
            CheckError::NoFrames => f.write_str("webm_no_frames"),
            CheckError::NoCues => f.write_str("webm_no_cues"),
            CheckError::FirstFrame { pts_ns } => write!(f, "webm_first_frame_at_{pts_ns}ns"),
            CheckError::LastFrame { pts_ns, want_ns } => {
                write!(f, "webm_last_frame_at_{pts_ns}ns_want_{want_ns}ns")
            }
            CheckError::Duration { duration_ns: Some(d), want_ns } => write!(f, "webm_duration_{d}ns_want_{want_ns}ns"),
            CheckError::Duration { duration_ns: None, .. } => f.write_str("webm_no_duration"),
            CheckError::CueOutsideCluster { cluster_offset } => {
                write!(f, "webm_cue_not_at_cluster_{cluster_offset}")
            }
        }
    }
}

impl std::error::Error for CheckError {}

/// Whether a parsed file is the recording's WebM: whole, with Cues that point at Clusters, the
/// first frame at presentation time 0 (within 1 ms), the last at `span - offset` within one
/// frame interval and one tick of the file's timecode scale, and the Info duration within [`DURATION_SLACK_NS`] of that.
pub fn check(info: &Info, expect: Expect) -> std::result::Result<(), CheckError> {
    if info.truncated {
        return Err(CheckError::Truncated);
    }
    if info.video.is_none() {
        return Err(CheckError::NoVideo);
    }
    let (Some(first), Some(last)) = (info.first_pts_ns, info.last_pts_ns) else {
        return Err(CheckError::NoFrames);
    };
    if info.cues.is_empty() {
        return Err(CheckError::NoCues);
    }
    if let Some(c) = info.cues.iter().find(|c| info.clusters.binary_search(&c.cluster_offset).is_err()) {
        return Err(CheckError::CueOutsideCluster { cluster_offset: c.cluster_offset });
    }
    if first > FIRST_FRAME_SLACK_NS {
        return Err(CheckError::FirstFrame { pts_ns: first });
    }
    let want = time_of(expect.span_ns, expect.offset_ns);
    // The file stores times in ticks of its timecode scale (1 ms from ffmpeg): a frame a hair
    // under one interval from the end can read a tick further.
    if last.abs_diff(want) > expect.frame_interval_ns.saturating_add(info.timecode_scale_ns) {
        return Err(CheckError::LastFrame { pts_ns: last, want_ns: want });
    }
    match info.duration_ns {
        Some(d) if d.abs_diff(want) <= DURATION_SLACK_NS => Ok(()),
        duration_ns => Err(CheckError::Duration { duration_ns, want_ns: want }),
    }
}

struct Header {
    id: u32,
    /// `None`: unknown size.
    size: Option<u64>,
    len: u64,
}

/// One variable-length integer: its value with the length marker removed, whether every value bit
/// was set (an unknown size), the raw bytes (an ID keeps its marker) and the byte count.
struct Vint {
    value: u64,
    raw: u64,
    all_ones: bool,
    len: u64,
}

fn read_vint<R: Read>(r: &mut R) -> Result<Vint> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    vint_rest(r, first[0])
}

fn vint_rest<R: Read>(r: &mut R, first: u8) -> Result<Vint> {
    if first == 0 {
        return Err(Error::Malformed("length wider than 8 bytes"));
    }
    let len = first.leading_zeros() as usize + 1;
    let mut raw = u64::from(first);
    let mut value = if len == 8 { 0 } else { u64::from(first & (0xFF >> len)) };
    for _ in 1..len {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        raw = raw << 8 | u64::from(b[0]);
        value = value << 8 | u64::from(b[0]);
    }
    let all_ones = value == (1u64 << (7 * len)) - 1;
    Ok(Vint { value, raw, all_ones, len: len as u64 })
}

/// The next element header, or `None` at a clean end of input.
fn read_header<R: Read>(r: &mut R) -> Result<Option<Header>> {
    let mut first = [0u8; 1];
    match r.read(&mut first) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) => return Err(e.into()),
    }
    let id = vint_rest(r, first[0])?;
    if id.len > 4 {
        return Err(Error::Malformed("element id wider than 4 bytes"));
    }
    let size = read_vint(r)?;
    Ok(Some(Header { id: id.raw as u32, size: if size.all_ones { None } else { Some(size.value) }, len: id.len + size.len }))
}

fn uint(data: &[u8]) -> Result<u64> {
    if data.len() > 8 {
        return Err(Error::Malformed("integer wider than 8 bytes"));
    }
    Ok(data.iter().fold(0, |v, &b| v << 8 | u64::from(b)))
}

fn float(data: &[u8]) -> Result<f64> {
    match data.len() {
        4 => Ok(f64::from(f32::from_be_bytes([data[0], data[1], data[2], data[3]]))),
        8 => Ok(f64::from_be_bytes([data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7]])),
        _ => Err(Error::Malformed("float is not 4 or 8 bytes")),
    }
}

fn string(data: &[u8]) -> String {
    let data = data.split(|&b| b == 0).next().unwrap_or(&[]);
    String::from_utf8_lossy(data).into_owned()
}

/// The children of a master element held in memory.
fn children(data: &[u8]) -> Result<Vec<(u32, &[u8])>> {
    let mut out = Vec::new();
    let mut cur = io::Cursor::new(data);
    while let Some(h) = read_header(&mut cur)? {
        let size = h.size.ok_or(Error::Malformed("unknown size in a header element"))?;
        let start = cur.position();
        let end = start.checked_add(size).filter(|&e| e <= data.len() as u64);
        let end = end.ok_or(Error::Truncated)?;
        if out.len() >= MAX_CHILDREN {
            return Err(Error::Malformed("too many children in a header element"));
        }
        out.push((h.id, &data[start as usize..end as usize]));
        cur.set_position(end);
    }
    Ok(out)
}

/// `ticks` timecode ticks in nanoseconds, saturating.
fn ticks_to_ns(ticks: u64, scale: u64) -> u64 {
    ticks.saturating_mul(scale)
}

struct Parser<R> {
    r: R,
    len: u64,
    info: Info,
    /// The video track's number, once Tracks has been read.
    video_number: Option<u64>,
    /// Each video block, when asked for ([`video_blocks`]).
    blocks: Option<Vec<VideoBlock>>,
    max_blocks: usize,
    /// Reading only what comes before the media ([`index`]).
    head: Option<Head>,
}

/// What [`index`] notes of a file's start, as offsets from the Segment's data.
#[derive(Default)]
struct Head {
    first_cluster: Option<u64>,
    /// How many elements came before it so far.
    elements: usize,
    /// Where the Segment ends, as a file offset.
    end: u64,
    /// The elements the SeekHead places, by ID.
    listed: Vec<(u32, u64)>,
}

impl<R: Read + Seek> Parser<R> {
    fn new(r: R, len: u64) -> Parser<R> {
        let info = Info { timecode_scale_ns: DEFAULT_TIMECODE_SCALE, ..Info::default() };
        Parser { r, len, info, video_number: None, blocks: None, max_blocks: usize::MAX, head: None }
    }
}

/// Reads a file's structure: see the module comment.
pub fn parse<R: Read + Seek>(mut r: R) -> Result<Info> {
    let len = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(0))?;
    let mut p = Parser::new(r, len);
    p.run()?;
    sort_by_key(&mut p.info.cues, |c| (c.time_ns, 0));
    Ok(p.info)
}

/// Every video frame's presentation time and whether it is a keyframe, in file order (the
/// player's frame index, #1054): the same walk as [`parse`], keeping each block.
pub fn video_frames<R: Read + Seek>(r: R) -> Result<Vec<(u64, bool)>> {
    Ok(video_blocks(r)?.into_iter().map(|b| (b.pts_ns, b.keyframe)).collect())
}

/// One video block: its frame's presentation time, whether it is a keyframe, and where the
/// frame's bytes are in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoBlock {
    pub pts_ns: u64,
    pub keyframe: bool,
    /// The payload after the block's header: the frame, unless `laced`.
    pub offset: u64,
    pub len: u64,
    /// The block holds several frames behind a lacing header (no muxer laces video; a reader of
    /// the payload refuses it).
    pub laced: bool,
}

/// Every video block in file order ([`video_frames`] with where each frame's bytes are): what
/// the player's decoder reads a frame from (#1054).
pub fn video_blocks<R: Read + Seek>(mut r: R) -> Result<Vec<VideoBlock>> {
    let len = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(0))?;
    let mut p = Parser { blocks: Some(Vec::new()), ..Parser::new(r, len) };
    p.run()?;
    Ok(p.blocks.unwrap_or_default())
}

/// A file's structure without its media ([`index`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Index {
    /// Its tracks and Cues. The Clusters and the frame counts stay empty.
    pub info: Info,
    /// The bytes the Clusters are in, as file offsets.
    pub media: std::ops::Range<u64>,
}

/// The tracks and the Cues, reading only the file's start and the Cues, which the SeekHead places
/// (behind the media in a file from ffmpeg). For a reader that fetches a file piece by piece: an
/// [`Error::Io`] of its own comes back as it was.
pub fn index<R: Read + Seek>(mut r: R) -> Result<Index> {
    let len = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(0))?;
    let mut p = Parser { head: Some(Head::default()), ..Parser::new(r, len) };
    p.run()?;
    let base = p.info.segment_data_offset;
    let head = p.head.take().unwrap_or_default();
    let first = base.saturating_add(head.first_cluster.ok_or(Error::Truncated)?);
    let after = |at: u64| Some(base.saturating_add(at)).filter(|&at| at > first && at < head.end);
    if p.info.cues.is_empty()
        && let Some(at) = head.listed.iter().find_map(|&(id, at)| after(at).filter(|_| id == ID_CUES))
    {
        p.r.seek(SeekFrom::Start(at))?;
        match read_header(&mut p.r) {
            Ok(Some(Header { id: ID_CUES, size: Some(size), .. })) => match p.payload(size) {
                Ok(data) => p.read_cues(&data)?,
                Err(Error::Truncated) => {}
                Err(e) => return Err(e),
            },
            // A SeekHead that is wrong, or a file cut in its Cues: it plays without them.
            Ok(_) | Err(Error::Truncated | Error::Malformed(_)) => {}
            Err(e) => return Err(e),
        }
    }
    sort_by_key(&mut p.info.cues, |c| (c.time_ns, 0));
    let end = head.listed.iter().filter_map(|&(id, at)| after(at).filter(|_| id != ID_CLUSTER)).min();
    Ok(Index { info: p.info, media: first..end.unwrap_or(head.end) })
}

/// The blocks of the track with a number, the video's or the sound's, in the Clusters in `range` (whole Clusters, as
/// file offsets) of the file `index` is of, and whether the file ends inside them.
pub fn blocks_in<R: Read + Seek>(mut r: R, index: &Index, track: u64, range: std::ops::Range<u64>) -> Result<(Vec<VideoBlock>, bool)> {
    let len = r.seek(SeekFrom::End(0))?;
    let mut p = Parser { blocks: Some(Vec::new()), max_blocks: MAX_BLOCKS, ..Parser::new(r, len) };
    p.info.timecode_scale_ns = index.info.timecode_scale_ns;
    p.video_number = Some(track);
    p.segment(range.start, range.end)?;
    Ok((p.blocks.unwrap_or_default(), p.info.truncated))
}

/// The time the Cluster at file offset `at` says, which no block of it is before in a file from ffmpeg.
/// `None` when it says none before its first block.
pub fn cluster_time<R: Read + Seek>(mut r: R, index: &Index, at: u64) -> Result<Option<u64>> {
    r.seek(SeekFrom::Start(at))?;
    if read_header(&mut r)?.is_none_or(|h| h.id != ID_CLUSTER) {
        return Ok(None);
    }
    // A checksum or a Void may come before it.
    for _ in 0..MAX_CLUSTER_HEAD {
        match read_header(&mut r)? {
            Some(Header { id: ID_CLUSTER_TIMECODE, size: Some(n @ 0..=8), .. }) => {
                let mut buf = [0u8; 8];
                let buf = &mut buf[..n as usize];
                r.read_exact(buf)?;
                return Ok(Some(ticks_to_ns(uint(buf)?, index.info.timecode_scale_ns)));
            }
            Some(Header { id, size: Some(n), .. })
                if !matches!(id, ID_CLUSTER | ID_CLUSTER_TIMECODE | ID_SIMPLE_BLOCK | ID_BLOCK_GROUP) =>
            {
                let next = r.stream_position()?.checked_add(n).ok_or(Error::Malformed("an element past the end of any file"))?;
                r.seek(SeekFrom::Start(next))?;
            }
            _ => break,
        }
    }
    Ok(None)
}

impl<R: Read + Seek> Parser<R> {
    fn run(&mut self) -> Result<()> {
        let h = read_header(&mut self.r)?.ok_or(Error::Truncated)?;
        if h.id != ID_EBML {
            return Err(Error::NotWebm("no EBML header".into()));
        }
        let size = h.size.ok_or(Error::Malformed("EBML header of unknown size"))?;
        let body = self.payload(size)?;
        let doc_type = children(&body)?.into_iter().find(|(id, _)| *id == ID_DOCTYPE).map(|(_, d)| string(d));
        match doc_type.as_deref() {
            Some("webm") => {}
            Some(other) => return Err(Error::NotWebm(format!("document type {other:?}"))),
            None => return Err(Error::NotWebm("no document type".into())),
        }
        let mut pos = h.len + size;
        // Anything between the header and the Segment (a Void) is skipped.
        loop {
            self.r.seek(SeekFrom::Start(pos))?;
            let h = read_header(&mut self.r)?.ok_or(Error::Truncated)?;
            let body = pos + h.len;
            if h.id == ID_SEGMENT {
                let end = match h.size {
                    Some(s) => body.saturating_add(s),
                    None => self.len,
                };
                if end > self.len {
                    self.info.truncated = true;
                }
                self.info.segment_data_offset = body;
                if let Some(head) = &mut self.head {
                    head.end = end.min(self.len);
                }
                return self.segment(body, end.min(self.len));
            }
            let size = h.size.ok_or(Error::Malformed("unknown size outside the Segment"))?;
            pos = body.saturating_add(size);
            if pos >= self.len {
                return Err(Error::NotWebm("no Segment".into()));
            }
        }
    }

    /// Reads the `size` bytes of a header element from the reader's current position.
    fn payload(&mut self, size: u64) -> Result<Vec<u8>> {
        let start = self.r.stream_position()?;
        if size > MAX_META_BYTES {
            return Err(Error::Malformed("header element too large"));
        }
        if start.saturating_add(size) > self.len {
            return Err(Error::Truncated);
        }
        let mut buf = vec![0u8; size as usize];
        self.r.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn segment(&mut self, start: u64, end: u64) -> Result<()> {
        let mut pos = start;
        while pos < end {
            self.r.seek(SeekFrom::Start(pos))?;
            let h = match read_header(&mut self.r) {
                Ok(Some(h)) => h,
                Ok(None) => break,
                Err(Error::Truncated) => {
                    self.info.truncated = true;
                    break;
                }
                Err(e) => return Err(e),
            };
            let body = pos + h.len;
            if let (ID_CLUSTER, Some(head)) = (h.id, &mut self.head) {
                head.first_cluster = Some(pos - start);
                break;
            }
            if let Some(head) = &mut self.head {
                head.elements += 1;
                if head.elements > MAX_HEAD_ELEMENTS {
                    return Err(Error::Malformed("too many elements before the first Cluster"));
                }
            }
            if h.id == ID_CLUSTER {
                self.info.clusters.push(pos - start);
                pos = self.cluster(body, h.size.map(|s| body.saturating_add(s)))?;
                continue;
            }
            let size = h.size.ok_or(Error::Malformed("unknown size outside a Cluster"))?;
            let next = body.saturating_add(size);
            if next > end {
                self.info.truncated = true;
                break;
            }
            if matches!(h.id, ID_INFO | ID_TRACKS | ID_CUES) {
                let data = self.payload(size)?;
                match h.id {
                    ID_INFO => self.read_info(&data)?,
                    ID_TRACKS => self.read_tracks(&data)?,
                    _ => self.read_cues(&data)?,
                }
            }
            if h.id == ID_SEEKHEAD && self.head.is_some() {
                let data = self.payload(size)?;
                self.read_seek_head(&data)?;
            }
            pos = next;
        }
        Ok(())
    }

    fn read_seek_head(&mut self, data: &[u8]) -> Result<()> {
        let Some(head) = &mut self.head else { return Ok(()) };
        for (_, seek) in children(data)?.into_iter().filter(|(id, _)| *id == ID_SEEK) {
            if head.listed.len() >= MAX_HEAD_ELEMENTS {
                return Err(Error::Malformed("too many entries in the SeekHead"));
            }
            let (mut id, mut at) = (0, None);
            for (field, d) in children(seek)? {
                match field {
                    ID_SEEK_ID => id = u32::try_from(uint(d)?).unwrap_or(0),
                    ID_SEEK_POSITION => at = Some(uint(d)?),
                    _ => {}
                }
            }
            head.listed.extend(at.map(|at| (id, at)));
        }
        Ok(())
    }

    fn read_info(&mut self, data: &[u8]) -> Result<()> {
        let mut scale = DEFAULT_TIMECODE_SCALE;
        let mut duration = None;
        for (id, d) in children(data)? {
            match id {
                ID_TIMECODE_SCALE => scale = uint(d)?,
                ID_DURATION => duration = Some(float(d)?),
                _ => {}
            }
        }
        if scale == 0 {
            return Err(Error::Malformed("timecode scale of 0"));
        }
        self.info.timecode_scale_ns = scale;
        self.info.duration_ns = duration.filter(|d| d.is_finite() && *d >= 0.0).map(|d| (d * scale as f64).min(u64::MAX as f64) as u64);
        Ok(())
    }

    fn read_tracks(&mut self, data: &[u8]) -> Result<()> {
        for (id, entry) in children(data)? {
            if id != ID_TRACK_ENTRY {
                continue;
            }
            let (mut number, mut kind, mut codec) = (0, 0, String::new());
            let (mut default_duration, mut video, mut audio) = (None, None, None);
            let (mut delay_ns, mut private): (_, &[u8]) = (0, &[]);
            for (id, d) in children(entry)? {
                match id {
                    ID_TRACK_NUMBER => number = uint(d)?,
                    ID_TRACK_TYPE => kind = uint(d)?,
                    ID_CODEC_ID => codec = string(d),
                    ID_CODEC_DELAY => delay_ns = uint(d)?,
                    ID_CODEC_PRIVATE => private = d,
                    ID_DEFAULT_DURATION => default_duration = Some(uint(d)?),
                    ID_VIDEO => video = Some(children(d)?),
                    ID_AUDIO => audio = Some(children(d)?),
                    _ => {}
                }
            }
            if number == 0 {
                return Err(Error::Malformed("track number 0"));
            }
            let dim = |v: u64| u32::try_from(v).map_err(|_| Error::Malformed("dimension too large"));
            if kind == TRACK_TYPE_VIDEO && self.info.video.is_none() {
                let (mut width, mut height, mut color) = (0, 0, Color::SCREEN);
                for (id, d) in video.unwrap_or_default() {
                    match id {
                        ID_COLOR => color = read_color(d)?,
                        ID_PIXEL_WIDTH => width = dim(uint(d)?)?,
                        ID_PIXEL_HEIGHT => height = dim(uint(d)?)?,
                        _ => {}
                    }
                }
                self.video_number = Some(number);
                self.info.video = Some(VideoTrack { number, codec, width, height, default_duration_ns: default_duration, color });
            } else if kind == TRACK_TYPE_AUDIO && self.info.audio.is_none() {
                let (mut channels, mut sample_rate) = (1, 8000.0);
                for (id, d) in audio.unwrap_or_default() {
                    match id {
                        ID_CHANNELS => channels = dim(uint(d)?)?,
                        ID_SAMPLING_FREQUENCY => sample_rate = float(d)?,
                        _ => {}
                    }
                }
                self.info.audio = Some(AudioTrack { number, codec, channels, sample_rate, delay_ns, private: private.to_vec() });
            }
        }
        Ok(())
    }

    fn read_cues(&mut self, data: &[u8]) -> Result<()> {
        let scale = self.info.timecode_scale_ns;
        // A repeated Cues element replaces the one before it, so they can't add up.
        self.info.cues.clear();
        for (id, point) in children(data)? {
            if id != ID_CUE_POINT {
                continue;
            }
            let mut time = 0;
            let mut positions = Vec::new();
            for (id, d) in children(point)? {
                match id {
                    ID_CUE_TIME => time = uint(d)?,
                    ID_CUE_TRACK_POSITIONS => {
                        let (mut track, mut pos) = (0, None);
                        for (id, d) in children(d)? {
                            match id {
                                ID_CUE_TRACK => track = uint(d)?,
                                ID_CUE_CLUSTER_POSITION => pos = Some(uint(d)?),
                                _ => {}
                            }
                        }
                        if let Some(cluster_offset) = pos {
                            positions.push((track, cluster_offset));
                        }
                    }
                    _ => {}
                }
            }
            for (track, cluster_offset) in positions {
                if self.info.cues.len() >= MAX_CUES {
                    return Err(Error::Malformed("too many cue entries"));
                }
                self.info.cues.push(Cue { time_ns: ticks_to_ns(time, scale), track, cluster_offset });
            }
        }
        Ok(())
    }

    /// Walks a Cluster whose children start at `body`; `end` is `None` for an unknown size (it
    /// then ends at the next top-level element). Returns where the next element starts.
    fn cluster(&mut self, body: u64, end: Option<u64>) -> Result<u64> {
        let limit = match end {
            Some(e) if e > self.len => {
                self.info.truncated = true;
                self.len
            }
            Some(e) => e,
            None => self.len,
        };
        let mut timecode = None;
        let mut pos = body;
        while pos < limit {
            self.r.seek(SeekFrom::Start(pos))?;
            let h = match read_header(&mut self.r) {
                Ok(Some(h)) => h,
                Ok(None) => return Ok(pos),
                Err(Error::Truncated) => {
                    self.info.truncated = true;
                    return Ok(self.len);
                }
                Err(e) => return Err(e),
            };
            if end.is_none() && is_top_level(h.id) {
                return Ok(pos);
            }
            let size = h.size.ok_or(Error::Malformed("unknown size inside a Cluster"))?;
            let child = pos + h.len;
            let next = child.saturating_add(size);
            if next > limit {
                // A block or field cut by the end of the file (or lying about its size).
                self.info.truncated = true;
                return Ok(self.len);
            }
            match h.id {
                ID_CLUSTER_TIMECODE => {
                    let data = self.read_small(size)?;
                    timecode = Some(uint(&data)?);
                }
                ID_SIMPLE_BLOCK => self.block(child, size, timecode, None)?,
                ID_BLOCK_GROUP => self.group(child, next, timecode)?,
                _ => {}
            }
            pos = next;
        }
        Ok(limit)
    }

    fn group(&mut self, start: u64, end: u64, timecode: Option<u64>) -> Result<()> {
        let mut block = None;
        let mut referenced = false;
        let mut pos = start;
        while pos < end {
            self.r.seek(SeekFrom::Start(pos))?;
            let h = read_header(&mut self.r)?.ok_or(Error::Truncated)?;
            let size = h.size.ok_or(Error::Malformed("unknown size inside a BlockGroup"))?;
            let child = pos + h.len;
            let next = child.saturating_add(size);
            if next > end {
                return Err(Error::Malformed("element overruns its BlockGroup"));
            }
            match h.id {
                ID_BLOCK => block = Some((child, size)),
                ID_REFERENCE_BLOCK => referenced = true,
                _ => {}
            }
            pos = next;
        }
        if let Some((child, size)) = block {
            self.block(child, size, timecode, Some(!referenced))?;
        }
        Ok(())
    }

    /// A (Simple)Block at `at`: `keyframe` is known for a Block in a group, and read from the
    /// flags for a SimpleBlock.
    fn block(&mut self, at: u64, size: u64, timecode: Option<u64>, keyframe: Option<bool>) -> Result<()> {
        if size < 4 {
            return Err(Error::Malformed("block shorter than its header"));
        }
        self.r.seek(SeekFrom::Start(at))?;
        let track = read_vint(&mut self.r)?;
        if track.len + 3 > size {
            return Err(Error::Malformed("block shorter than its header"));
        }
        let mut rest = [0u8; 3];
        self.r.read_exact(&mut rest)?;
        if Some(track.value) != self.video_number {
            return Ok(());
        }
        let timecode = timecode.ok_or(Error::Malformed("block before its Cluster's timecode"))?;
        let relative = i64::from(i16::from_be_bytes([rest[0], rest[1]]));
        let keyframe = keyframe.unwrap_or(rest[2] & 0x80 != 0);
        let ticks = (i128::from(timecode) + i128::from(relative)).max(0) as u64;
        let pts = ticks_to_ns(ticks, self.info.timecode_scale_ns);
        let info = &mut self.info;
        info.first_pts_ns = Some(info.first_pts_ns.map_or(pts, |f| f.min(pts)));
        info.last_pts_ns = Some(info.last_pts_ns.map_or(pts, |l| l.max(pts)));
        info.frames += 1;
        info.keyframes += u64::from(keyframe);
        if let Some(blocks) = &mut self.blocks {
            if blocks.len() >= self.max_blocks {
                return Err(Error::Malformed("too many blocks"));
            }
            let header = track.len + 3;
            blocks.push(VideoBlock { pts_ns: pts, keyframe, offset: at + header, len: size - header, laced: rest[2] & 0x06 != 0 });
        }
        Ok(())
    }

    fn read_small(&mut self, size: u64) -> Result<Vec<u8>> {
        if size > 8 {
            return Err(Error::Malformed("integer wider than 8 bytes"));
        }
        let mut buf = vec![0u8; size as usize];
        self.r.read_exact(&mut buf)?;
        Ok(buf)
    }
}

/// Elements that can follow a Cluster in a Segment: what ends a Cluster of unknown size.
fn is_top_level(id: u32) -> bool {
    matches!(id, ID_CLUSTER | ID_CUES | ID_INFO | ID_TRACKS | ID_SEEKHEAD | ID_TAGS | ID_CHAPTERS | ID_ATTACHMENTS)
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use io::Cursor;

    fn id_bytes(id: u32) -> Vec<u8> {
        let b = id.to_be_bytes();
        let skip = b.iter().take_while(|&&x| x == 0).count();
        b[skip..].to_vec()
    }

    /// An element with a minimal-width size.
    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        let n = payload.len() as u64;
        let mut width = 1;
        while n >= (1u64 << (7 * width)) - 1 {
            width += 1;
        }
        let mut out = id_bytes(id);
        let size = n | 1 << (7 * width);
        out.extend_from_slice(&size.to_be_bytes()[8 - width..]);
        out.extend_from_slice(payload);
        out
    }

    fn unknown(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = id_bytes(id);
        out.push(0xFF);
        out.extend_from_slice(payload);
        out
    }

    fn uint_el(id: u32, v: u64) -> Vec<u8> {
        let b = v.to_be_bytes();
        let skip = b.iter().take_while(|&&x| x == 0).count().min(7);
        el(id, &b[skip..])
    }

    fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    fn simple_block(track: u8, rel: i16, key: bool, payload: &[u8]) -> Vec<u8> {
        let mut b = vec![0x80 | track];
        b.extend_from_slice(&rel.to_be_bytes());
        b.push(if key { 0x80 } else { 0 });
        b.extend_from_slice(payload);
        el(ID_SIMPLE_BLOCK, &b)
    }

    fn header() -> Vec<u8> {
        el(ID_EBML, &cat(&[uint_el(0x4286, 1), el(ID_DOCTYPE, b"webm")]))
    }

    fn tracks() -> Vec<u8> {
        let video = el(
            ID_TRACK_ENTRY,
            &cat(&[
                uint_el(ID_TRACK_NUMBER, 1),
                uint_el(ID_TRACK_TYPE, 1),
                el(ID_CODEC_ID, b"V_VP9"),
                uint_el(ID_DEFAULT_DURATION, 33_333_333),
                el(ID_VIDEO, &cat(&[uint_el(ID_PIXEL_WIDTH, 1280), uint_el(ID_PIXEL_HEIGHT, 576)])),
            ]),
        );
        let audio = el(
            ID_TRACK_ENTRY,
            &cat(&[
                uint_el(ID_TRACK_NUMBER, 2),
                uint_el(ID_TRACK_TYPE, 2),
                el(ID_CODEC_ID, b"A_OPUS"),
                el(ID_AUDIO, &cat(&[el(ID_SAMPLING_FREQUENCY, &48000f64.to_be_bytes()), uint_el(ID_CHANNELS, 2)])),
            ]),
        );
        el(ID_TRACKS, &cat(&[video, audio]))
    }

    #[test]
    fn a_tracks_color_is_read_and_what_it_leaves_out_is_a_screens() {
        let color = |kids: &[Vec<u8>]| read_color(&cat(kids)).unwrap();
        assert_eq!(color(&[]), Color::SCREEN);
        let bt601 = color(&[uint_el(ID_MATRIX, 6), uint_el(ID_RANGE, 1)]);
        assert_eq!(bt601, Color { matrix: sim_core::color::Matrix::Bt601, ..Color::SCREEN });
        assert_eq!(color(&[uint_el(ID_MATRIX, 1), uint_el(ID_RANGE, 2)]).range, sim_core::color::Range::Full);
        assert_eq!(color(&[uint_el(ID_MATRIX, 70_000)]), Color::SCREEN);
    }

    fn info_el(duration_ms: f64) -> Vec<u8> {
        el(ID_INFO, &cat(&[uint_el(ID_TIMECODE_SCALE, 1_000_000), el(ID_DURATION, &duration_ms.to_be_bytes())]))
    }

    /// Clusters at 0 ms and 1000 ms, 1 s of 4 frames each (250 ms apart), so frames at 0..=1750.
    fn clusters() -> Vec<Vec<u8>> {
        (0..2u64)
            .map(|i| {
                let mut kids = vec![uint_el(ID_CLUSTER_TIMECODE, i * 1000)];
                for f in 0..4i16 {
                    kids.push(simple_block(1, f * 250, f == 0, &[7; 20]));
                }
                kids.push(simple_block(2, 0, true, &[1; 5]));
                el(ID_CLUSTER, &cat(&kids))
            })
            .collect()
    }

    /// A whole file: header, Segment(Info, Tracks, Clusters, Cues). Also the player's WebM
    /// fixture (`playback`'s tests).
    pub(crate) fn file() -> Vec<u8> {
        let cl = clusters();
        let mut seg = cat(&[info_el(2000.0), tracks()]);
        let mut offsets = Vec::new();
        for c in &cl {
            offsets.push(seg.len() as u64);
            seg.extend_from_slice(c);
        }
        let cues = el(
            ID_CUES,
            &cat(&offsets
                .iter()
                .enumerate()
                .map(|(i, &o)| {
                    el(
                        ID_CUE_POINT,
                        &cat(&[
                            uint_el(ID_CUE_TIME, i as u64 * 1000),
                            el(ID_CUE_TRACK_POSITIONS, &cat(&[uint_el(ID_CUE_TRACK, 1), uint_el(ID_CUE_CLUSTER_POSITION, o)])),
                        ]),
                    )
                })
                .collect::<Vec<_>>()),
        );
        seg.extend_from_slice(&cues);
        cat(&[header(), el(ID_SEGMENT, &seg)])
    }

    fn parse_bytes(b: &[u8]) -> Result<Info> {
        parse(Cursor::new(b))
    }

    #[test]
    fn reads_tracks_info_and_frames() {
        let info = parse_bytes(&file()).unwrap();
        assert!(!info.truncated);
        assert_eq!(info.timecode_scale_ns, 1_000_000);
        assert_eq!(info.duration_ns, Some(2_000_000_000));
        let v = info.video.as_ref().unwrap();
        assert_eq!((v.number, v.codec.as_str(), v.width, v.height), (1, "V_VP9", 1280, 576));
        assert_eq!(v.default_duration_ns, Some(33_333_333));
        let a = info.audio.as_ref().unwrap();
        assert_eq!((a.number, a.codec.as_str(), a.channels, a.sample_rate), (2, "A_OPUS", 2, 48000.0));
        assert_eq!((info.frames, info.keyframes), (8, 2));
        assert_eq!(info.first_pts_ns, Some(0));
        assert_eq!(info.last_pts_ns, Some(1_750_000_000));
        assert_eq!(info.clusters.len(), 2);
        assert_eq!(info.cues.len(), 2);
    }

    #[test]
    fn video_frames_lists_each_video_blocks_time_and_kind() {
        let frames = video_frames(Cursor::new(file())).unwrap();
        let ms = |t: u64| t * 1_000_000;
        let want: Vec<(u64, bool)> = (0..8).map(|n| (ms(n * 250), n % 4 == 0)).collect();
        // The audio blocks are not frames.
        assert_eq!(frames, want);
    }

    #[test]
    fn video_blocks_say_where_each_frames_bytes_are() {
        let f = file();
        let blocks = video_blocks(Cursor::new(&f)).unwrap();
        assert_eq!(blocks.len(), 8);
        for (b, (pts, key)) in blocks.iter().zip(video_frames(Cursor::new(&f)).unwrap()) {
            assert_eq!((b.pts_ns, b.keyframe, b.laced), (pts, key, false));
            assert_eq!(&f[b.offset as usize..(b.offset + b.len) as usize], &[7; 20], "the frame's payload, after the block header");
        }
    }

    #[test]
    fn a_laced_video_block_says_so() {
        let mut laced = simple_block(1, 0, true, &[7; 20]);
        // The flags byte follows the element header (2 bytes), the track (1) and the timecode (2).
        laced[5] |= 0x02;
        let cluster = el(ID_CLUSTER, &cat(&[uint_el(ID_CLUSTER_TIMECODE, 0), laced]));
        let f = cat(&[header(), el(ID_SEGMENT, &cat(&[info_el(100.0), tracks(), cluster]))]);
        let blocks = video_blocks(Cursor::new(f)).unwrap();
        assert!(blocks[0].laced);
    }

    #[test]
    fn a_header_element_with_too_many_children_is_refused() {
        // Two-byte children: an Info of 300k Voids is under the size limit but over the child cap.
        let void = [0xec, 0x80];
        let kids = void.repeat(MAX_CHILDREN + 1);
        assert!(matches!(children(&kids), Err(Error::Malformed(_))));
        assert_eq!(children(&void.repeat(MAX_CHILDREN)).unwrap().len(), MAX_CHILDREN);
    }

    #[test]
    fn an_index_reads_only_so_many_elements_and_places() {
        let made = |before: &[Vec<u8>]| {
            let seg = cat(&[cat(before), info_el(2000.0), tracks(), cat(&clusters())]);
            index(Cursor::new(cat(&[header(), el(ID_SEGMENT, &seg)])))
        };
        let seek = el(ID_SEEK, &cat(&[uint_el(ID_SEEK_ID, u64::from(ID_CUES)), uint_el(ID_SEEK_POSITION, 1)]));
        let head = |n: usize| el(ID_SEEKHEAD, &seek.repeat(n));
        assert!(made(&[head(MAX_HEAD_ELEMENTS)]).is_ok());
        assert!(matches!(made(&[head(MAX_HEAD_ELEMENTS / 2), head(MAX_HEAD_ELEMENTS / 2 + 1)]), Err(Error::Malformed(_))));
        assert!(made(&[[0xec, 0x80].repeat(1_000)]).is_ok());
        assert!(matches!(made(&[[0xec, 0x80].repeat(MAX_HEAD_ELEMENTS)]), Err(Error::Malformed(_))));
    }

    #[test]
    fn a_clusters_time_may_come_after_other_elements() {
        let of = |kids: &[Vec<u8>]| {
            let first = clusters().remove(0);
            let front = cat(&[info_el(2000.0), tracks(), first]);
            let file = cat(&[header(), el(ID_SEGMENT, &cat(&[front.clone(), el(ID_CLUSTER, &cat(kids))]))]);
            let index = index(Cursor::new(&file)).unwrap();
            cluster_time(Cursor::new(&file), &index, index.info.segment_data_offset + front.len() as u64)
        };
        let (void, time, block) = (el(0xec, &[0; 9]), uint_el(ID_CLUSTER_TIMECODE, 70), simple_block(1, 0, true, &[7; 20]));
        assert_eq!(of(&[void.clone(), el(0xbf, &[0; 4]), time.clone(), block.clone()]), Ok(Some(70_000_000)));
        assert_eq!(of(&[void.clone(), block, time.clone()]), Ok(None), "a block before it");
        assert_eq!(of(&[void.repeat(MAX_CLUSTER_HEAD), time]), Ok(None));
    }

    #[test]
    fn repeated_cues_keep_only_the_last() {
        let cl = clusters();
        let mut seg = cat(&[info_el(2000.0), tracks()]);
        let mut offsets = Vec::new();
        for c in &cl {
            offsets.push(seg.len() as u64);
            seg.extend_from_slice(c);
        }
        let cues = |upto: usize| {
            el(
                ID_CUES,
                &cat(&offsets[..upto]
                    .iter()
                    .enumerate()
                    .map(|(i, &o)| {
                        el(
                            ID_CUE_POINT,
                            &cat(&[
                                uint_el(ID_CUE_TIME, i as u64 * 1000),
                                el(ID_CUE_TRACK_POSITIONS, &cat(&[uint_el(ID_CUE_TRACK, 1), uint_el(ID_CUE_CLUSTER_POSITION, o)])),
                            ]),
                        )
                    })
                    .collect::<Vec<_>>()),
            )
        };
        for _ in 0..5 {
            seg.extend_from_slice(&cues(2));
        }
        seg.extend_from_slice(&cues(1));
        let info = parse_bytes(&cat(&[header(), el(ID_SEGMENT, &seg)])).unwrap();
        assert_eq!(info.cues.len(), 1);
    }

    #[test]
    fn cues_point_at_clusters_and_seek() {
        let bytes = file();
        let info = parse_bytes(&bytes).unwrap();
        for c in &info.cues {
            let at = info.file_offset(c) as usize;
            assert_eq!(&bytes[at..at + 4], &id_bytes(ID_CLUSTER)[..]);
        }
        assert_eq!(info.seek_cue(0, None).unwrap().time_ns, 0);
        assert_eq!(info.seek_cue(999_999_999, None).unwrap().time_ns, 0);
        assert_eq!(info.seek_cue(1_000_000_000, None).unwrap().time_ns, 1_000_000_000);
        assert_eq!(info.seek_cue(u64::MAX, None).unwrap().time_ns, 1_000_000_000);
        assert!(info.seek_cue(0, Some(2)).is_none(), "no cues for the audio track");
        assert!(Info::default().seek_cue(5, None).is_none());
    }

    #[test]
    fn check_accepts_a_matching_recording() {
        let info = parse_bytes(&file()).unwrap();
        // First sample at 33 ms; span 1.783 s: the last frame (1.75 s) is at span - offset.
        let e = Expect { span_ns: 1_783_000_000, offset_ns: 33_000_000, frame_interval_ns: 33_333_333 };
        assert_eq!(check(&info, e), Ok(()));
    }

    #[test]
    fn a_last_frame_a_tick_past_one_interval_is_accepted() {
        // A device take (#1048): the source's last frame 33.25 ms before the end, which needs no
        // hold, reads 5.558 s in the WebM's 1 ms ticks, 33.36 ms before it.
        let mut info = parse_bytes(&file()).unwrap();
        assert_eq!(info.timecode_scale_ns, 1_000_000);
        info.last_pts_ns = Some(5_558_000_000);
        info.duration_ns = Some(5_591_000_000);
        let e = Expect { span_ns: 5_710_408_250, offset_ns: 119_046_334, frame_interval_ns: 33_333_333 };
        assert_eq!(check(&info, e), Ok(()));
        // A whole tick further is a missing frame.
        info.last_pts_ns = Some(5_557_000_000);
        assert!(matches!(check(&info, e), Err(CheckError::LastFrame { .. })));
    }

    #[test]
    fn check_names_each_failure() {
        let info = parse_bytes(&file()).unwrap();
        let ok = Expect { span_ns: 1_750_000_000, offset_ns: 0, frame_interval_ns: 33_333_333 };
        assert_eq!(check(&info, ok), Ok(()));
        let late = Expect { span_ns: 1_900_000_000, ..ok };
        assert!(matches!(check(&info, late), Err(CheckError::LastFrame { .. })));
        let far = Expect { span_ns: 9_000_000_000, ..ok };
        assert!(matches!(check(&info, far), Err(CheckError::LastFrame { .. })));

        let mut shifted = info.clone();
        shifted.first_pts_ns = Some(5_000_000);
        assert_eq!(check(&shifted, ok), Err(CheckError::FirstFrame { pts_ns: 5_000_000 }));
        let mut no_cues = info.clone();
        no_cues.cues.clear();
        assert_eq!(check(&no_cues, ok), Err(CheckError::NoCues));
        let mut stray = info.clone();
        stray.cues[0].cluster_offset += 1;
        assert!(matches!(check(&stray, ok), Err(CheckError::CueOutsideCluster { .. })));
        let mut cut = info.clone();
        cut.truncated = true;
        assert_eq!(check(&cut, ok), Err(CheckError::Truncated));
        let mut dur = info.clone();
        dur.duration_ns = Some(60_000_000_000);
        assert!(matches!(check(&dur, ok), Err(CheckError::Duration { .. })));
        dur.duration_ns = None;
        assert_eq!(check(&dur, ok).unwrap_err().to_string(), "webm_no_duration");
        let mut none = info.clone();
        none.first_pts_ns = None;
        assert_eq!(check(&none, ok), Err(CheckError::NoFrames));
        none.video = None;
        assert_eq!(check(&none, ok), Err(CheckError::NoVideo));
    }

    #[test]
    fn time_of_subtracts_the_offset_once() {
        assert_eq!(time_of(1_033_000_000, 33_000_000), 1_000_000_000);
        assert_eq!(time_of(10, 33), 0);
        assert_eq!(recording_time(1_000_000_000, 33_000_000), 1_033_000_000);
    }

    #[test]
    fn unknown_sizes_are_read() {
        // Live-style: Segment and both Clusters of unknown size, Cues after.
        let mut seg = cat(&[info_el(2000.0), tracks()]);
        for i in 0..2u64 {
            let mut kids = vec![uint_el(ID_CLUSTER_TIMECODE, i * 1000)];
            for f in 0..4i16 {
                kids.push(simple_block(1, f * 250, f == 0, &[7; 3]));
            }
            seg.extend_from_slice(&unknown(ID_CLUSTER, &cat(&kids)));
        }
        let bytes = cat(&[header(), unknown(ID_SEGMENT, &seg)]);
        let info = parse_bytes(&bytes).unwrap();
        assert!(!info.truncated);
        assert_eq!((info.frames, info.clusters.len()), (8, 2));
        assert_eq!(info.last_pts_ns, Some(1_750_000_000));
    }

    #[test]
    fn block_groups_and_scaled_timecodes() {
        let group = |rel: i16, referenced: bool| {
            let mut block = vec![0x81];
            block.extend_from_slice(&rel.to_be_bytes());
            block.push(0);
            block.extend_from_slice(&[9; 4]);
            let mut kids = vec![el(ID_BLOCK, &block), uint_el(0x9B, 33)];
            if referenced {
                kids.push(el(ID_REFERENCE_BLOCK, &[0x81]));
            }
            el(ID_BLOCK_GROUP, &cat(&kids))
        };
        // Scale of 100 µs ticks.
        let info = el(ID_INFO, &cat(&[uint_el(ID_TIMECODE_SCALE, 100_000), el(ID_DURATION, &20000f32.to_be_bytes())]));
        let cluster = el(ID_CLUSTER, &cat(&[uint_el(ID_CLUSTER_TIMECODE, 5000), group(0, false), group(333, true), group(-50, true)]));
        let bytes = cat(&[header(), el(ID_SEGMENT, &cat(&[info, tracks(), cluster]))]);
        let info = parse_bytes(&bytes).unwrap();
        assert_eq!(info.duration_ns, Some(2_000_000_000));
        assert_eq!((info.frames, info.keyframes), (3, 1));
        assert_eq!(info.first_pts_ns, Some(495_000_000));
        assert_eq!(info.last_pts_ns, Some(533_300_000));
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(parse_bytes(b""), Err(Error::Truncated));
        assert!(matches!(parse_bytes(b"RIFF....WAVE"), Err(Error::NotWebm(_) | Error::Malformed(_))));
        let mkv = el(ID_EBML, &el(ID_DOCTYPE, b"matroska"));
        assert!(matches!(parse_bytes(&mkv), Err(Error::NotWebm(_))));
        let no_type = el(ID_EBML, &uint_el(0x4286, 1));
        assert!(matches!(parse_bytes(&no_type), Err(Error::NotWebm(_))));
        // A header and nothing else.
        assert!(parse_bytes(&header()).is_err());
    }

    #[test]
    fn every_prefix_parses_or_errors_without_panicking() {
        let bytes = file();
        for n in 0..bytes.len() {
            if let Ok(info) = parse_bytes(&bytes[..n]) {
                assert!(info.truncated, "prefix {n} claims to be whole");
            }
        }
        assert!(!parse_bytes(&bytes).unwrap().truncated);
    }

    #[test]
    fn a_cut_cluster_keeps_what_came_before_it() {
        let bytes = file();
        let info_full = parse_bytes(&bytes).unwrap();
        // Cut in the middle of the second Cluster.
        let cut = info_full.segment_data_offset as usize + info_full.clusters[1] as usize + 40;
        let info = parse_bytes(&bytes[..cut]).unwrap();
        assert!(info.truncated);
        assert_eq!(info.clusters.len(), 2);
        assert!(info.frames >= 4 && info.frames < 8);
        assert!(info.cues.is_empty(), "the Cues were at the end");
        assert_eq!(check(&info, Expect { span_ns: 1, offset_ns: 0, frame_interval_ns: 1 }), Err(CheckError::Truncated));
    }

    #[test]
    fn lying_sizes_are_bounded() {
        // A Tracks element claiming 4 GiB, and a Cluster claiming more than the file has.
        let mut big = id_bytes(ID_TRACKS);
        big.extend_from_slice(&[0x01, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFE]);
        let bytes = cat(&[header(), el(ID_SEGMENT, &big)]);
        assert!(parse_bytes(&bytes).unwrap().truncated);

        let mut huge = id_bytes(ID_CLUSTER);
        huge.extend_from_slice(&[0x01, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]);
        huge.extend_from_slice(&uint_el(ID_CLUSTER_TIMECODE, 0));
        let seg = cat(&[tracks(), huge]);
        let info = parse_bytes(&cat(&[header(), el(ID_SEGMENT, &seg)])).unwrap();
        assert!(info.truncated);

        // A size that overflows u64 when added to its offset.
        let mut wrap = id_bytes(ID_INFO);
        wrap.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]);
        let _ = parse_bytes(&cat(&[header(), el(ID_SEGMENT, &wrap)]));
    }

    #[test]
    fn malformed_fields_are_errors() {
        let seg = |kids: &[Vec<u8>]| cat(&[header(), el(ID_SEGMENT, &cat(kids))]);
        // Timecode scale of 0.
        let bad = el(ID_INFO, &uint_el(ID_TIMECODE_SCALE, 0));
        assert_eq!(parse_bytes(&seg(&[bad])), Err(Error::Malformed("timecode scale of 0")));
        // A float of 3 bytes.
        let bad = el(ID_INFO, &el(ID_DURATION, &[1, 2, 3]));
        assert!(parse_bytes(&seg(&[bad])).is_err());
        // An ID wider than 4 bytes.
        assert!(parse_bytes(&cat(&[header(), vec![0x08, 0x80]])).is_err());
        // A block before the Cluster's timecode.
        let cluster = el(ID_CLUSTER, &simple_block(1, 0, true, &[1]));
        assert!(parse_bytes(&seg(&[tracks(), cluster])).is_err());
        // A block shorter than its header.
        let cluster = el(ID_CLUSTER, &cat(&[uint_el(ID_CLUSTER_TIMECODE, 0), el(ID_SIMPLE_BLOCK, &[0x81])]));
        assert!(parse_bytes(&seg(&[tracks(), cluster])).is_err());
        // Track number 0 and a dimension past u32.
        let entry = el(ID_TRACK_ENTRY, &uint_el(ID_TRACK_TYPE, 1));
        assert!(parse_bytes(&seg(&[el(ID_TRACKS, &entry)])).is_err());
        let entry = el(
            ID_TRACK_ENTRY,
            &cat(&[uint_el(ID_TRACK_NUMBER, 1), uint_el(ID_TRACK_TYPE, 1), el(ID_VIDEO, &uint_el(ID_PIXEL_WIDTH, 1 << 40))]),
        );
        assert!(parse_bytes(&seg(&[el(ID_TRACKS, &entry)])).is_err());
    }

    #[test]
    fn corrupted_bytes_never_panic() {
        let bytes = file();
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..4000 {
            let mut b = bytes.clone();
            for _ in 0..1 + next() % 4 {
                let i = (next() % b.len() as u64) as usize;
                b[i] = next() as u8;
            }
            if next() % 4 == 0 {
                b.truncate((next() % b.len() as u64) as usize);
            }
            if let Ok(info) = parse_bytes(&b) {
                // Whatever came back is usable.
                let _ = check(&info, Expect { span_ns: 1_750_000_000, offset_ns: 0, frame_interval_ns: 33_333_333 });
                let _ = info.seek_cue(1_000_000_000, None);
            }
        }
    }
}
