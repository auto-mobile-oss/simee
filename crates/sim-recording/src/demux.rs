//! The encoded frames of the video and of the sound, for a player that fetches bytes itself (#6293): which bytes of which file a
//! time needs, and then where each frame lies in them. Nothing here reads, waits or decodes.
//!
//! - [`Demux::need_open`] says what to fetch before anything else ([`Need`]); every fetched piece goes to
//!   [`Demux::feed`]. Ask again until nothing is needed.
//! - [`Demux::frame_at`], [`Demux::keyframe_of`] and [`Demux::next`] name a frame ([`At`]), or say what
//!   finding it needs first ([`Found`]). [`Demux::frame`] is where its bytes are ([`Encoded`]).
//!
//! The video is read in chunks: in a WebM the Clusters from one Cue to the next, else one H.264 segment.
//! A chunk is read when a frame in it is asked for, so a long recording costs its Cues, or its
//! `video/index.jsonl`, and what is played. Once all are read, the frames are those of
//! [`crate::playback::read_index`], which reads the files.
//!
//! While a recording is made its list of segments grows: [`Demux::need_more`] asks for it again, and what it
//! has more is added. A frame that was found keeps its [`At`].
//!
//! The sound has a demuxer of its own ([`Demux::sound`]), which is asked in the same way. In a WebM its chunks are the
//! video's, so a player that keeps what it fetched fetches them once. Before the transcode it is PCM: a frame is a whole
//! `audio/seg-<n>.pcm`, and `audio/index.jsonl` says everything about it.
//!
//! The files are untrusted: see [`crate::untrusted`].

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};

use sim_core::color::Color;

use crate::playback::{SegmentLine, segment_lines, segments_base};
use crate::recording::{Manifest, VideoState};
use crate::untrusted::{self, Error};
use crate::{fmp4, fmp4_read, webm};

type Result<T> = std::result::Result<T, Error>;
/// An answer, or what giving it needs.
type Ask<T> = std::result::Result<T, Vec<Need>>;

/// Bytes to fetch.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Need {
    /// Its path in the recording.
    pub file: String,
    pub start: u64,
    /// Exclusive, and it may be past the file's end; `None` is the whole file.
    pub end: Option<u64>,
}

/// The first bytes of a WebM asked for.
const HEAD_BYTES: u64 = 16 << 10;
/// How many are asked for next until its Cues are read: twice as many each time, up to the most one of
/// its elements has.
const MORE_BYTES: u64 = 256 << 10;
const MOST_BYTES: u64 = 16 << 20;
/// The most pieces its start may take.
const MAX_HEAD_PIECES: usize = 12;
/// Read past a chunk's end: the next Cluster's header, which says when it starts.
const PEEK_BYTES: u64 = 64;
/// The largest chunk. ffmpeg cuts a Cluster at 5 MB, and a segment has 2 s.
pub const MAX_CHUNK_BYTES: u64 = 64 << 20;
/// The largest `video/index.jsonl`, the most segments (six days of them) and the largest init segment.
const MAX_LIST_BYTES: usize = 64 << 20;
const MAX_SEGMENTS: usize = 1 << 18;
const MAX_INIT_BYTES: usize = 1 << 20;
/// The most frames in one segment, and in all chunks that were read: 19 hours at 60 a second.
const MAX_SAMPLES: usize = 1 << 16;
const MAX_FRAMES: usize = 1 << 22;
/// The most chunks one question goes through. Next to the chunk that the list or the Cues name there is the
/// frame, or a file that says of itself what isn't so, and each of its chunks is a request.
const MAX_WALK: usize = 64;
const LIST: &str = "video/index.jsonl";
const SOUND_LIST: &str = "audio/index.jsonl";
/// The longest line of the sound's list that is read.
const MAX_SOUND_LINE: usize = 1 << 10;
/// PCM is 16 bits a sample, two channels interleaved; its rate where a line says none, and those that sound has.
const PCM_CHANNELS: u32 = 2;
const PCM_FRAME_BYTES: u64 = 4;
/// The different rates in a list. A device has two or three.
const MAX_SOUND_RATES: usize = 16;
const PCM_RATE: u32 = 48_000;
const PCM_RATES: std::ops::RangeInclusive<u32> = 3_000..=384_000;
/// What Opus decodes to, whatever was recorded.
const OPUS_RATE: u32 = 48_000;
/// The most channels, and the longest `OpusHead`: 21 bytes and one for each of 255 channels.
const MAX_CHANNELS: u32 = 8;
const MAX_OPUS_HEAD: usize = 276;

/// `video/index.jsonl` has a segment's exact time, and the segment has it cut down to a tick of 90 kHz.
const TICK_NS: u64 = 11_112;

/// Which files the video is played from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Webm,
    Segments,
}

/// A frame: its chunk, and its place in it. Later frames are greater.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct At {
    pub chunk: usize,
    pub frame: usize,
}

/// The answer to a question about frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Frame(At),
    /// Fetch and feed these, then ask again.
    Need(Vec<Need>),
    /// There is no such frame, or it is far from where the list or the Cues say.
    None,
}

/// One frame as it lies in its file, for a decoder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoded {
    /// On the recording's clock, never before the frame ahead of it in its chunk. The files' reader holds that
    /// over the whole video; here it would take every chunk before this one, and only a damaged file has a chunk
    /// that starts before the last one ends.
    pub t_ns: u64,
    pub keyframe: bool,
    pub file: String,
    pub offset: u64,
    pub len: u64,
    /// The [`Demux::config`] it is decoded with. When it changes, the decoder is set up again.
    pub config: usize,
}

/// What a decoder is set up with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// As WebCodecs names it: `vp09.00.31.08.01.01.13.01.00`, `avc1.42c01e`, `opus`, `pcm-s16`.
    pub codec: String,
    /// 0 for sound.
    pub width: u32,
    pub height: u32,
    /// 0 for a picture.
    pub sample_rate: u32,
    pub channels: u32,
    /// H.264's `avcC`: with it a frame is decoded as it lies in the file. Opus's `OpusHead`. Empty for VP9 and PCM.
    pub description: Vec<u8>,
}

/// A line of `audio/index.jsonl`.
#[derive(serde::Deserialize)]
struct SoundLine {
    seq: u32,
    t_ns: u64,
    samples: u64,
    rate: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    t_ns: u64,
    keyframe: bool,
    offset: u64,
    len: u64,
}

#[derive(Debug)]
enum Place {
    /// These bytes of the WebM.
    Range(u64, u64),
    /// This segment's file.
    Segment(u32),
    /// This segment of PCM.
    Pcm(u32),
}

/// The frames that are fetched together.
#[derive(Debug)]
struct Chunk {
    place: Place,
    /// When it starts, by the Cues or the list. A WebM's first Cluster may start before its first Cue.
    t_ns: u64,
    /// When the next one starts, by its Cluster.
    next_ns: Option<u64>,
    init: usize,
    /// A segment that waits for its init segment's timescale.
    waiting: Option<fmp4_read::Segment>,
    video: Option<Vec<Frame>>,
}

impl Chunk {
    fn new(place: Place, t_ns: u64, init: usize) -> Chunk {
        Chunk { place, t_ns, next_ns: None, init, waiting: None, video: None }
    }
}

#[derive(Debug)]
struct Init {
    /// Its path; empty for a WebM, which has none.
    file: String,
    timescale: u32,
    config: Option<Config>,
}

#[derive(Debug, Default)]
struct Webm {
    file: String,
    offset_ns: u64,
    fps: u32,
    /// The sound is read, and not the video.
    sound: bool,
    /// The file's length, by the first piece.
    len: Option<u64>,
    /// The pieces that were read to open it, by where they start.
    head: Vec<(u64, Vec<u8>)>,
    /// The piece that was asked for last.
    asked: (u64, u64),
    index: Option<webm::Index>,
}

#[derive(Debug)]
enum Source {
    Webm(Box<Webm>),
    Segments {
        /// What to take off the segments' own times; `None` until the first of them says it.
        base_ns: Option<u64>,
        /// The first segment's time by the list.
        first_ns: Option<u64>,
        /// The chunk with a segment's number, and the init with a name.
        by_seq: HashMap<u32, usize>,
        by_init: HashMap<String, usize>,
        /// The chunks that were read and wait for their init segment, or for the first segment.
        waiting: Vec<usize>,
    },
    Pcm,
}

/// See the module's comment.
#[derive(Debug)]
pub struct Demux {
    source: Source,
    chunks: Vec<Chunk>,
    inits: Vec<Init>,
    open: bool,
    /// The frames of all chunks that were read.
    frames: usize,
    /// How much earlier than its frames' times the sound is played.
    delay_ns: u64,
}

impl Form {
    /// The form `video.state` names. When its files aren't there, the other one may be.
    pub fn of(m: &Manifest) -> Option<Form> {
        let webm = m.video.as_ref()?.state == VideoState::Webm;
        Some(if webm { Form::Webm } else { Form::Segments })
    }
}

impl Demux {
    pub fn new(m: &Manifest, form: Form) -> Result<Demux> {
        let v = m.video.as_ref().ok_or_else(|| Error::Missing("the recording has no video".into()))?;
        let source = match form {
            Form::Webm => Source::Webm(Box::new(Webm {
                file: untrusted::path(v.file.as_deref().unwrap_or("video.webm"))?.to_owned(),
                offset_ns: v.offset_ns,
                // The most a recorder takes, where the manifest doesn't say.
                fps: if v.fps_max == 0 { 60 } else { v.fps_max },
                asked: (0, HEAD_BYTES),
                ..Webm::default()
            })),
            Form::Segments => {
                // A rebuilt manifest has 0 for the base, whatever it was.
                let lost = v.tfdt_base_ns == 0 && m.warnings.iter().any(|w| w == "manifest_rebuilt");
                Source::Segments {
                    base_ns: (!lost).then_some(v.tfdt_base_ns),
                    first_ns: None,
                    by_seq: HashMap::new(),
                    by_init: HashMap::new(),
                    waiting: Vec::new(),
                }
            }
        };
        Ok(Demux { source, chunks: Vec::new(), inits: Vec::new(), open: false, frames: 0, delay_ns: 0 })
    }

    /// The sound's frames, which are each a keyframe; `None` for a recording without sound. `audio.state` says where it
    /// is, whatever `video.state` says.
    pub fn sound(m: &Manifest) -> Result<Option<Demux>> {
        let Some(audio) = &m.audio else { return Ok(None) };
        let mut d = if audio.state == VideoState::Webm {
            let mut d = Demux::new(m, Form::Webm)?;
            if let Source::Webm(w) = &mut d.source {
                w.sound = true;
            }
            d
        } else {
            Demux { source: Source::Pcm, chunks: Vec::new(), inits: Vec::new(), open: false, frames: 0, delay_ns: 0 }
        };
        d.delay_ns = u64::from(audio.offset_ms.unwrap_or(0)) * 1_000_000;
        Ok(Some(d))
    }

    /// Play the sound this much earlier than its frames' times: what the recorder heard late, and what the decoder gives
    /// before the sound begins. Known once it is open; 0 for the video.
    pub fn delay_ns(&self) -> u64 {
        self.delay_ns
    }

    /// What opening the video still needs; nothing once it is open.
    pub fn need_open(&mut self) -> Result<Vec<Need>> {
        if self.open {
            return Ok(Vec::new());
        }
        let list = self.need_more();
        let Source::Webm(w) = &mut self.source else { return Ok(list) };
        let need = |w: &Webm| vec![Need { file: w.file.clone(), start: w.asked.0, end: Some(w.asked.1) }];
        let Some(len) = w.len else { return Ok(need(w)) };
        let missed = Cell::new(None);
        let parts = w.head.iter().map(|(at, b)| (*at, b.as_slice())).collect();
        let index = match (webm::index(Pieces { len, parts, at: 0, missed: &missed }), missed.get()) {
            (Ok(index), _) => index,
            (Err(webm::Error::Io(_)), Some(at)) => {
                if w.head.len() >= MAX_HEAD_PIECES {
                    return Err(Error::Limit(format!("{}: its tracks and Cues are in too many places", w.file)));
                }
                w.asked = (at, at.saturating_add((MORE_BYTES << w.head.len()).min(MOST_BYTES)).min(len));
                return Ok(need(w));
            }
            (Err(e), _) => return Err(Error::Format(format!("{}: {e}", w.file))),
        };
        self.chunks = w.chunks(&index)?;
        self.inits = vec![Init { file: String::new(), timescale: 0, config: Some(w.config(&index)?) }];
        if let Some(audio) = index.info.audio.as_ref().filter(|_| w.sound) {
            self.delay_ns = self.delay_ns.saturating_add(audio.delay_ns);
        }
        w.head = Vec::new();
        w.index = Some(index);
        self.open = true;
        Ok(Vec::new())
    }

    /// What to fetch to see whether a recording that is still being made has more video: the list of segments.
    /// Nothing for a WebM, which is written once.
    pub fn need_more(&self) -> Vec<Need> {
        match self.source {
            Source::Webm(_) => Vec::new(),
            Source::Segments { .. } => vec![Need { file: LIST.into(), start: 0, end: None }],
            Source::Pcm => vec![Need { file: SOUND_LIST.into(), start: 0, end: None }],
        }
    }

    /// Takes in the bytes of `file` from `start`, as a [`Need`] asked for them, or as many of them as the
    /// file has; `total` is the file's length. From a host that sends the whole file whatever is asked,
    /// give the part.
    pub fn feed(&mut self, file: &str, start: u64, bytes: &[u8], total: u64) -> Result<()> {
        let end = start.saturating_add(bytes.len() as u64);
        if end > total {
            return Err(Error::Changed(format!("{file}: {total} bytes long, and there are some at {end}")));
        }
        match &mut self.source {
            Source::Webm(w) if w.file == file => {
                if w.len.is_some_and(|len| len != total) {
                    return Err(Error::Changed(format!("{file} changed while it was read")));
                }
                if self.open {
                    return self.feed_clusters(start, bytes, total);
                }
                let wanted = w.asked.1.min(total);
                if start != w.asked.0 || end < wanted {
                    return Err(short(file));
                }
                w.len = Some(total);
                w.head.push((start, bytes[..(wanted - start) as usize].to_vec()));
                Ok(())
            }
            Source::Webm(_) => Ok(()),
            Source::Segments { .. } | Source::Pcm if start != 0 || end != total => Err(short(file)),
            Source::Pcm if file == SOUND_LIST => self.read_sound_list(bytes),
            Source::Pcm => Ok(()),
            Source::Segments { .. } if file == LIST => self.read_list(bytes),
            Source::Segments { by_seq, by_init, .. } => {
                let name = file.strip_prefix("video/").unwrap_or_default();
                let seq = name.strip_prefix("seg-").and_then(|n| n.strip_suffix(".m4s")).and_then(|n| n.parse().ok());
                match (by_init.get(name).copied(), seq.filter(|s| segment_file(*s) == file).and_then(|s| by_seq.get(&s)).copied()) {
                    (Some(i), _) => self.feed_init(i, bytes),
                    (None, Some(c)) => self.feed_segment(c, file, bytes),
                    (None, None) => Ok(()),
                }
            }
        }
    }

    /// The Clusters of the chunk that starts at `start`.
    fn feed_clusters(&mut self, start: u64, bytes: &[u8], total: u64) -> Result<()> {
        let Source::Webm(w) = &self.source else { return Ok(()) };
        let Some(index) = &w.index else { return Ok(()) };
        let Ok(c) = self.chunks.binary_search_by_key(&start, |c| if let Place::Range(from, _) = c.place { from } else { 0 }) else {
            return Ok(());
        };
        let Place::Range(from, to) = self.chunks[c].place else { return Ok(()) };
        if self.chunks[c].video.is_some() {
            return Ok(());
        }
        if start + (bytes.len() as u64) < to.saturating_add(PEEK_BYTES).min(total) {
            return Err(short(&w.file));
        }
        let missed = Cell::new(None);
        let pieces = || Pieces { len: total, parts: vec![(start, bytes)], at: 0, missed: &missed };
        let bad = |e: webm::Error| Error::Format(format!("{} at {from}: {e}", w.file));
        let (blocks, cut) = webm::blocks_in(pieces(), index, w.track(index), from..to).map_err(bad)?;
        if blocks.iter().any(|b| b.laced) {
            return Err(Error::Format(format!("{} at {from}: several frames in a block", w.file)));
        }
        let next = self.chunks.get(c + 1).map(|n| n.t_ns);
        // A file cut short plays as far as it goes: only its last chunk ends early.
        if cut && next.is_some() {
            return Err(bad(webm::Error::Truncated));
        }
        let next_ns = match next {
            Some(cue_ns) => {
                let t = match webm::cluster_time(pieces(), index, to) {
                    // Cut in the next Cluster's header, or its time is past what was read: this one is whole.
                    Err(webm::Error::Truncated | webm::Error::Io(_)) => None,
                    t => t.map_err(bad)?,
                };
                Some(t.map_or(cue_ns, |t| webm::recording_time(t, w.offset_ns)))
            }
            None => None,
        };
        let read = counted(self.frames, blocks.len(), &w.file)?;
        let t_ns = |pts_ns| webm::recording_time(pts_ns, w.offset_ns);
        let frames = blocks.iter().map(|b| Frame { t_ns: t_ns(b.pts_ns), keyframe: b.keyframe, offset: b.offset, len: b.len });
        let video = Some(in_order(frames));
        let chunk = &mut self.chunks[c];
        (chunk.next_ns, chunk.video) = (next_ns, video);
        self.frames = read;
        Ok(())
    }

    /// `video/index.jsonl`, a chunk for each line. Read again, it begins with the segments it had, and the
    /// others are added.
    fn read_list(&mut self, bytes: &[u8]) -> Result<()> {
        let over = || Error::Limit(format!("{LIST} has more than {MAX_SEGMENTS} segments or {} MiB", MAX_LIST_BYTES >> 20));
        if bytes.len() > MAX_LIST_BYTES {
            return Err(over());
        }
        let text = std::str::from_utf8(bytes).map_err(|e| Error::Format(format!("{LIST}: {e}")))?;
        let (mut chunks, mut inits, mut seqs, mut names) = (Vec::new(), Vec::new(), HashMap::new(), HashMap::new());
        let mut init = None;
        let mut first = None;
        for SegmentLine { seq, t_ns, init: named } in segment_lines(text) {
            if chunks.len() >= MAX_SEGMENTS {
                return Err(over());
            }
            // The last one that was named, and `init.mp4` before any was (`playback::carry_init`).
            let named = named.or_else(|| init.is_none().then(|| "init.mp4".to_owned()));
            if let Some(name) = named {
                if !is_init(&name) {
                    return Err(Error::Format(format!(
                        "{LIST}: segment {seq} names an init segment that isn't init.mp4 or init-<number>.mp4"
                    )));
                }
                init = Some(*names.entry(name).or_insert_with_key(|name| {
                    inits.push(Init { file: format!("video/{name}"), timescale: 0, config: None });
                    inits.len() - 1
                }));
            }
            // Each segment is a file of its own, and one that is listed again would be kept again.
            if seqs.insert(seq, chunks.len()).is_some() {
                return Err(Error::Format(format!("{LIST}: segment {seq} is listed twice")));
            }
            if chunks.is_empty() {
                first = t_ns;
            }
            chunks.push(Chunk::new(Place::Segment(seq), t_ns.unwrap_or(0), init.unwrap_or(0)));
        }
        let same = |old: &Chunk, new: &Chunk| {
            let seq = |c: &Chunk| if let Place::Segment(seq) = c.place { Some(seq) } else { None };
            (seq(old), old.t_ns, old.init) == (seq(new), new.t_ns, new.init)
        };
        // The inits are numbered as they are named, so equal numbers mean equal names once these are equal.
        if chunks.len() < self.chunks.len()
            || !self.chunks.iter().zip(&chunks).all(|(old, new)| same(old, new))
            || !self.inits.iter().zip(&inits).all(|(old, new)| old.file == new.file)
        {
            return Err(Error::Changed(format!("{LIST} no longer begins with the segments it had")));
        }
        if let Source::Segments { first_ns, by_seq, by_init, .. } = &mut self.source {
            (*first_ns, *by_seq, *by_init) = (first, seqs, names);
        }
        self.chunks.extend(chunks.drain(self.chunks.len()..));
        self.inits.extend(inits.drain(self.inits.len()..));
        self.open = true;
        Ok(())
    }

    /// `audio/index.jsonl`, a chunk of one frame for each line. A line that isn't one is skipped, as the torn last one of
    /// a take that is still written, and so is one at a rate that no sound has. What is new in a longer list is added.
    fn read_sound_list(&mut self, bytes: &[u8]) -> Result<()> {
        let over = || {
            Error::Limit(format!(
                "{SOUND_LIST} has more than {MAX_SEGMENTS} segments, {MAX_SOUND_RATES} rates or {} MiB",
                MAX_LIST_BYTES >> 20
            ))
        };
        if bytes.len() > MAX_LIST_BYTES {
            return Err(over());
        }
        let text = std::str::from_utf8(bytes).map_err(|e| Error::Format(format!("{SOUND_LIST}: {e}")))?;
        let lines = text.lines().filter(|l| l.len() <= MAX_SOUND_LINE).filter_map(|l| serde_json::from_str::<SoundLine>(l).ok());
        let mut n = 0;
        let mut latest = 0;
        let mut seqs = HashMap::new();
        for SoundLine { seq, t_ns, samples, rate } in lines {
            let rate = rate.unwrap_or(PCM_RATE);
            if samples == 0 || !PCM_RATES.contains(&rate) {
                continue;
            }
            let len = samples.saturating_mul(PCM_FRAME_BYTES);
            if len > MAX_CHUNK_BYTES {
                return Err(Error::Limit(format!("{SOUND_LIST}: segment {seq} is larger than {} MiB", MAX_CHUNK_BYTES >> 20)));
            }
            // Each is a file of its own, and one that is listed again would be read again.
            if seqs.insert(seq, n).is_some() {
                return Err(Error::Format(format!("{SOUND_LIST}: segment {seq} is listed twice")));
            }
            latest = t_ns.min(untrusted::MAX_NS).max(latest);
            if let Some(chunk) = self.chunks.get(n) {
                let had = chunk.video.as_ref().and_then(|f| f.first()).map(|f| (f.t_ns, f.len));
                if !matches!(chunk.place, Place::Pcm(s) if s == seq) || had != Some((latest, len)) {
                    return Err(Error::Changed(format!("{SOUND_LIST} no longer begins with the segments it had")));
                }
            } else if n < MAX_SEGMENTS {
                let has = |i: &Init| i.config.as_ref().is_some_and(|c| c.sample_rate == rate);
                let init = self.inits.iter().position(has).unwrap_or_else(|| {
                    let config = Config { codec: "pcm-s16".into(), sample_rate: rate, channels: PCM_CHANNELS, ..Config::default() };
                    self.inits.push(Init { file: String::new(), timescale: 0, config: Some(config) });
                    self.inits.len() - 1
                });
                if init >= MAX_SOUND_RATES {
                    return Err(over());
                }
                let frame = Frame { t_ns: latest, keyframe: true, offset: 0, len };
                self.chunks.push(Chunk { video: Some(vec![frame]), ..Chunk::new(Place::Pcm(seq), latest, init) });
            } else {
                return Err(over());
            }
            n += 1;
        }
        if n < self.chunks.len() {
            return Err(Error::Changed(format!("{SOUND_LIST} no longer has the segments it had")));
        }
        self.open = true;
        Ok(())
    }

    fn feed_init(&mut self, i: usize, bytes: &[u8]) -> Result<()> {
        let file = &self.inits[i].file;
        if bytes.len() > MAX_INIT_BYTES {
            return Err(Error::Limit(format!("{file} is larger than {} MiB", MAX_INIT_BYTES >> 20)));
        }
        let bad = |why: &str| Error::Format(format!("{file}: {why}"));
        let init = fmp4_read::read_init(bytes).map_err(|e| bad(&e.to_string()))?;
        if init.length_size != 4 {
            return Err(bad("its samples' lengths aren't of 4 bytes"));
        }
        if init.width == 0 || init.height == 0 {
            return Err(bad("no picture size"));
        }
        untrusted::side(init.width, init.height, file)?;
        let description = fmp4::avcc_record(&init.sps, &init.pps).ok_or_else(|| bad("unusable parameter sets"))?;
        let profile: String = init.sps.iter().skip(1).take(3).map(|b| format!("{b:02x}")).collect();
        let config = Config { codec: format!("avc1.{profile}"), width: init.width, height: init.height, description, ..Config::default() };
        (self.inits[i].timescale, self.inits[i].config) = (init.timescale, Some(config));
        self.place();
        Ok(())
    }

    fn feed_segment(&mut self, c: usize, file: &str, bytes: &[u8]) -> Result<()> {
        if self.chunks[c].video.is_some() || self.chunks[c].waiting.is_some() {
            return Ok(());
        }
        if bytes.len() as u64 > MAX_CHUNK_BYTES {
            return Err(Error::Limit(format!("{file} is larger than {} MiB", MAX_CHUNK_BYTES >> 20)));
        }
        let segment = fmp4_read::read_segment_of(bytes, MAX_SAMPLES).map_err(|e| Error::Format(format!("{file}: {e}")))?;
        self.frames = counted(self.frames, segment.samples.len(), file)?;
        self.chunks[c].waiting = Some(segment);
        if let Source::Segments { waiting, .. } = &mut self.source {
            waiting.push(c);
        }
        self.place();
        Ok(())
    }

    /// Gives the segments that wait their frames, once their timescale and the base are known too.
    fn place(&mut self) {
        let Source::Segments { base_ns, first_ns, waiting, .. } = &mut self.source else { return };
        if base_ns.is_none()
            && let Some(first) = self.chunks.first()
            && let (Some(segment), Some(init)) = (&first.waiting, self.inits.get(first.init).filter(|i| i.config.is_some()))
        {
            *base_ns = Some(segments_base(0, segment, init.timescale, *first_ns));
        }
        let Some(base_ns) = *base_ns else { return };
        waiting.retain(|&c| {
            let chunk = &mut self.chunks[c];
            let init = &self.inits[chunk.init];
            if init.config.is_none() {
                return true;
            }
            if let Some(segment) = chunk.waiting.take() {
                chunk.video = Some(in_order(segment.samples.iter().enumerate().map(|(i, s)| Frame {
                    t_ns: segment.time_ns(i, init.timescale, base_ns).unwrap_or(0),
                    keyframe: s.keyframe,
                    offset: s.offset as u64,
                    len: s.size as u64,
                })));
            }
            false
        });
    }

    fn file_of(&self, chunk: &Chunk) -> String {
        match (&chunk.place, &self.source) {
            (Place::Segment(seq), _) => segment_file(*seq),
            (Place::Pcm(seq), _) => format!("audio/seg-{seq:06}.pcm"),
            (_, Source::Webm(w)) => w.file.clone(),
            _ => String::new(),
        }
    }

    /// The frames of chunk `c`, or what reading them needs.
    fn frames(&self, c: usize) -> Ask<&[Frame]> {
        let Some(chunk) = self.chunks.get(c) else { return Ok(&[]) };
        if let Some(frames) = &chunk.video {
            return Ok(frames);
        }
        let mut need = Vec::new();
        // The first segment says the base where the manifest doesn't.
        if c > 0 && matches!(self.source, Source::Segments { base_ns: None, .. }) {
            need = self.missing(&self.chunks[0]);
        }
        for n in self.missing(chunk) {
            if !need.contains(&n) {
                need.push(n);
            }
        }
        Err(need)
    }

    /// What a chunk that has no frames yet needs itself.
    fn missing(&self, chunk: &Chunk) -> Vec<Need> {
        let mut need = Vec::new();
        if let Some(init) = self.inits.get(chunk.init).filter(|i| i.config.is_none()) {
            need.push(Need { file: init.file.clone(), start: 0, end: None });
        }
        if chunk.waiting.is_none() {
            let (start, end) = match (&chunk.place, &self.source) {
                (Place::Range(from, to), Source::Webm(w)) => (*from, Some(to.saturating_add(PEEK_BYTES).min(w.len.unwrap_or(u64::MAX)))),
                _ => (0, None),
            };
            need.push(Need { file: self.file_of(chunk), start, end });
        }
        need
    }

    /// The frame the screen showed at `t_ns`: the last one at or before it, and the first for an earlier time.
    pub fn frame_at(&self, t_ns: u64) -> Found {
        self.find(t_ns).unwrap_or_else(Found::Need)
    }

    fn find(&self, t_ns: u64) -> Ask<Found> {
        let mut c = self.chunks.partition_point(|c| c.t_ns <= t_ns.saturating_add(TICK_NS)).saturating_sub(1);
        // A Cluster may start before its Cue says.
        for _ in 0..MAX_WALK {
            if c + 1 >= self.chunks.len() {
                break;
            }
            self.frames(c)?;
            if self.chunks[c].next_ns.is_none_or(|next| next > t_ns) {
                break;
            }
            c += 1;
        }
        for c in (0..=c).rev().take(MAX_WALK) {
            if let Some(frame) = self.frames(c)?.partition_point(|f| f.t_ns <= t_ns).checked_sub(1) {
                return Ok(Found::Frame(At { chunk: c, frame }));
            }
        }
        if c < MAX_WALK { self.first_from(0) } else { Ok(Found::None) }
    }

    /// The first frame of chunk `c` or a later one.
    fn first_from(&self, c: usize) -> Ask<Found> {
        for chunk in (c..self.chunks.len()).take(MAX_WALK) {
            if !self.frames(chunk)?.is_empty() {
                return Ok(Found::Frame(At { chunk, frame: 0 }));
            }
        }
        Ok(Found::None)
    }

    /// The keyframe that decoding `at` starts from: itself or the last one before it, and the video's first
    /// frame when there is none.
    pub fn keyframe_of(&self, at: At) -> Found {
        let find = || -> Ask<Found> {
            for chunk in (0..=at.chunk.min(self.chunks.len().saturating_sub(1))).rev().take(MAX_WALK) {
                let frames = self.frames(chunk)?;
                let upto = if chunk == at.chunk { at.frame.saturating_add(1).min(frames.len()) } else { frames.len() };
                if let Some(frame) = frames[..upto].iter().rposition(|f| f.keyframe) {
                    return Ok(Found::Frame(At { chunk, frame }));
                }
            }
            if at.chunk < MAX_WALK { self.first_from(0) } else { Ok(Found::None) }
        };
        find().unwrap_or_else(Found::Need)
    }

    /// The frame after `at`.
    pub fn next(&self, at: At) -> Found {
        let find = || -> Ask<Found> {
            let frame = at.frame.saturating_add(1);
            if frame < self.frames(at.chunk)?.len() {
                return Ok(Found::Frame(At { frame, ..at }));
            }
            self.first_from(at.chunk.saturating_add(1))
        };
        find().unwrap_or_else(Found::Need)
    }

    /// A frame that was found. `None` for one that wasn't.
    pub fn frame(&self, at: At) -> Option<Encoded> {
        let chunk = self.chunks.get(at.chunk)?;
        let f = chunk.video.as_ref()?.get(at.frame)?;
        Some(Encoded { t_ns: f.t_ns, keyframe: f.keyframe, file: self.file_of(chunk), offset: f.offset, len: f.len, config: chunk.init })
    }

    /// What an [`Encoded::config`] stands for.
    pub fn config(&self, config: usize) -> Option<&Config> {
        self.inits.get(config)?.config.as_ref()
    }
}

impl Webm {
    /// A chunk for each Cluster that a Cue names. What is before the first of them is one of its own.
    fn chunks(&self, index: &webm::Index) -> Result<Vec<Chunk>> {
        let number = index.info.video.as_ref().map(|v| v.number);
        let cues = index.info.cues.iter().filter(|c| Some(c.track) == number);
        let mut starts: Vec<(u64, u64)> = cues.map(|c| (index.info.file_offset(c), c.time_ns)).collect();
        starts.push((index.media.start, 0));
        starts.sort_unstable();
        starts.dedup_by_key(|s| s.0);
        // Where the file was cut, its Cues may name what is gone.
        if starts.iter().any(|s| s.0 < index.media.start) || (starts.iter().any(|s| s.0 >= index.media.end) && !index.info.truncated) {
            return Err(Error::Format(format!("{}: a Cue points outside the Clusters", self.file)));
        }
        starts.retain(|s| s.0 < index.media.end);
        let ends = starts.iter().skip(1).map(|s| s.0).chain([index.media.end]);
        let mut out = Vec::with_capacity(starts.len());
        for (&(from, t_ns), to) in starts.iter().zip(ends) {
            if to - from > MAX_CHUNK_BYTES {
                return Err(Error::Limit(format!("{}: more than {} MiB between two Cues", self.file, MAX_CHUNK_BYTES >> 20)));
            }
            out.push(Chunk::new(Place::Range(from, to), webm::recording_time(t_ns, self.offset_ns), 0));
        }
        Ok(out)
    }

    /// The number of the track that is read; 0, which none has, when it isn't there.
    fn track(&self, index: &webm::Index) -> u64 {
        let (audio, video) = (index.info.audio.as_ref().map(|a| a.number), index.info.video.as_ref().map(|v| v.number));
        if self.sound { audio } else { video }.unwrap_or(0)
    }

    fn sound_config(&self, index: &webm::Index) -> Result<Config> {
        let bad = |why: &str| Error::Format(format!("{}: {why}", self.file));
        let audio = index.info.audio.as_ref().ok_or_else(|| Error::Missing(format!("{}: no track with sound", self.file)))?;
        if audio.codec != "A_OPUS" {
            return Err(Error::Format(format!("{}: its sound is {:?}, and a recording's is Opus", self.file, audio.codec)));
        }
        if !(1..=MAX_CHANNELS).contains(&audio.channels) {
            return Err(bad("its sound has no channels, or too many"));
        }
        if audio.private.len() > MAX_OPUS_HEAD || !(audio.private.is_empty() || audio.private.starts_with(b"OpusHead")) {
            return Err(bad("its sound doesn't begin with an OpusHead"));
        }
        Ok(Config {
            codec: "opus".into(),
            sample_rate: OPUS_RATE,
            channels: audio.channels,
            description: audio.private.clone(),
            ..Config::default()
        })
    }

    fn config(&self, index: &webm::Index) -> Result<Config> {
        if self.sound {
            return self.sound_config(index);
        }
        let video = index.info.video.as_ref().ok_or_else(|| Error::Format(format!("{}: no video track", self.file)))?;
        if video.codec != "V_VP9" {
            return Err(Error::Format(format!("{}: its codec is {:?}, and a recording's is VP9", self.file, video.codec)));
        }
        if video.width == 0 || video.height == 0 {
            return Err(Error::Format(format!("{}: no picture size", self.file)));
        }
        untrusted::side(video.width, video.height, &self.file)?;
        let codec = vp9_codec(video.width, video.height, self.fps, video.color);
        Ok(Config { codec, width: video.width, height: video.height, ..Config::default() })
    }
}

fn short(file: &str) -> Error {
    Error::Format(format!("{file}: fewer bytes came than were asked for"))
}

/// The frames that were read with `more` of them, within the limit.
fn counted(frames: usize, more: usize, file: &str) -> Result<usize> {
    let frames = frames.saturating_add(more);
    if frames <= MAX_FRAMES { Ok(frames) } else { Err(Error::Limit(format!("{file}: the video has more than {MAX_FRAMES} frames"))) }
}

/// Whether `name` is one an init segment has: `init.mp4` or `init-<number>.mp4`. Another file of the
/// recording may be named instead, which would be asked for as one and never read as one.
fn is_init(name: &str) -> bool {
    let number = |n: &str| (1..=10).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit());
    name == "init.mp4" || name.strip_prefix("init-").and_then(|n| n.strip_suffix(".mp4")).is_some_and(number)
}

fn segment_file(seq: u32) -> String {
    format!("video/seg-{seq:06}.m4s")
}

/// Frames whose times never go back, as [`crate::playback::FrameIndex`] holds them.
fn in_order(frames: impl Iterator<Item = Frame>) -> Vec<Frame> {
    let mut latest = 0;
    let held = frames.map(|f| {
        latest = latest.max(f.t_ns);
        Frame { t_ns: latest, ..f }
    });
    held.collect()
}

/// `vp09.<profile>.<level>.<depth>.<chroma>.<primaries>.<transfer>.<matrix>.<range>` of the 8-bit 4:2:0 a transcode
/// writes, with the lowest level that allows the size and the rate (the VP9 levels: luma samples a second, and in a
/// picture). The colors are for a stream that doesn't say its own, which a browser would guess.
fn vp9_codec(width: u32, height: u32, fps: u32, color: Color) -> String {
    const LEVELS: [(u32, u64, u64); 14] = [
        (10, 829_440, 36_864),
        (11, 2_764_800, 73_728),
        (20, 4_608_000, 122_880),
        (21, 9_216_000, 245_760),
        (30, 20_736_000, 552_960),
        (31, 36_864_000, 983_040),
        (40, 83_558_400, 2_228_224),
        (41, 160_432_128, 2_228_224),
        (50, 311_951_360, 8_912_896),
        (51, 588_251_136, 8_912_896),
        (52, 1_176_502_272, 8_912_896),
        (60, 1_176_502_272, 35_651_584),
        (61, 2_353_004_544, 35_651_584),
        (62, 4_706_009_088, 35_651_584),
    ];
    let size = u64::from(width) * u64::from(height);
    let rate = size.saturating_mul(u64::from(fps));
    let level = LEVELS.iter().find(|l| rate <= l.1 && size <= l.2).map_or(62, |l| l.0);
    let [primaries, transfer, matrix] = color.codes();
    let full = u8::from(color.range == sim_core::color::Range::Full);
    format!("vp09.00.{level}.08.01.{primaries:02}.{transfer:02}.{matrix:02}.{full:02}")
}

/// The pieces of a file that are here, read as the file. Elsewhere a read says `WouldBlock`, and `missed`
/// where that was.
struct Pieces<'a> {
    len: u64,
    parts: Vec<(u64, &'a [u8])>,
    at: u64,
    missed: &'a Cell<Option<u64>>,
}

impl Read for Pieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.len || buf.is_empty() {
            return Ok(0);
        }
        for (start, bytes) in &self.parts {
            let from = self.at.checked_sub(*start).and_then(|n| usize::try_from(n).ok());
            if let Some(rest) = from.and_then(|n| bytes.get(n..)).filter(|r| !r.is_empty()) {
                let n = rest.len().min(buf.len());
                buf[..n].copy_from_slice(&rest[..n]);
                self.at += n as u64;
                return Ok(n);
            }
        }
        self.missed.set(Some(self.at));
        Err(io::ErrorKind::WouldBlock.into())
    }
}

impl Seek for Pieces<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.at.checked_add_signed(d),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frames_of_all_chunks_are_counted_together() {
        assert_eq!(counted(MAX_FRAMES - 1, 1, "x"), Ok(MAX_FRAMES));
        assert_eq!(counted(MAX_FRAMES, 1, "x").map_err(|e| e.kind()), Err("limit"));
    }

    #[test]
    fn only_the_names_a_recorder_gives_are_init_segments() {
        assert!(["init.mp4", "init-000001.mp4", "init-1.mp4", "init-4294967295.mp4"].into_iter().all(is_init));
        let others =
            ["", "index.jsonl", "seg-000000.m4s", "init-.mp4", "init-a.mp4", "init-1", "../init.mp4", "x/init.mp4", "init-00000000001.mp4"];
        assert!(!others.into_iter().any(is_init));
    }

    #[test]
    fn a_vp9_codec_names_the_lowest_level_that_holds_the_video() {
        assert_eq!(vp9_codec(256, 144, 15, Color::SCREEN), "vp09.00.10.08.01.01.13.01.00");
        assert_eq!(vp9_codec(1280, 720, 30, Color::SCREEN), "vp09.00.31.08.01.01.13.01.00");
        assert_eq!(vp9_codec(1280, 720, 60, Color::SCREEN), "vp09.00.40.08.01.01.13.01.00");
        assert_eq!(vp9_codec(1920, 1080, 60, Color::SCREEN), "vp09.00.41.08.01.01.13.01.00");
        assert_eq!(vp9_codec(8192, 4352, 30, Color::SCREEN), "vp09.00.60.08.01.01.13.01.00");
        assert_eq!(vp9_codec(8192, 8192, u32::MAX, Color::SCREEN), "vp09.00.62.08.01.01.13.01.00");
    }
}
