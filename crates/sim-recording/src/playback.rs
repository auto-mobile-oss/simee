//! The player's pure logic (#1054, docs/design/record-playback.md "The player"): what a transport
//! key does to the shared [`Cursor`], the speed ladder, a recording's frame index (each frame's
//! time on the recording clock, whichever file holds it) and the decoded GOP the player keeps, so
//! scrubbing within it is a copy and a step forward decodes one more frame.
//!
//! Nothing here decodes or draws: the desktop's `player.rs` runs its decoder thread over these.

#[cfg(not(target_family = "wasm"))]
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
#[cfg(not(target_family = "wasm"))]
use std::path::{Component, Path, PathBuf};

use crate::fmp4_read;
#[cfg(not(target_family = "wasm"))]
use crate::recording::device_state::DeviceStates;
#[cfg(not(target_family = "wasm"))]
use crate::recording::{Tracks, Video};
use crate::timeline::{self, Cursor, Dir, Track};
use crate::webm;

mod pictures;
#[cfg(not(target_family = "wasm"))]
pub use pictures::segment_pictures;
pub use pictures::{glass_at, picture_at, same_shape};

// ----- transport ------------------------------------------------------------------------------

/// What a transport key or button asks of the cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    /// Space: play or pause.
    Toggle,
    /// `]` and `[`: the next speed up or down the ladder ([`SPEEDS`]).
    Faster,
    Slower,
    /// ← and →: the previous or next frame.
    Frame(Dir),
    /// ⇧← and ⇧→: the previous or next event (an input, device or app row).
    Event(Dir),
    /// M and ⇧M: the next or previous marker.
    Marker(Dir),
    /// I and O: the selected range starts or ends at the playhead.
    RangeStart,
    RangeEnd,
    /// L: loop the selected range, the whole recording when none is selected; again, stop looping.
    ToggleLoop,
    /// Home and End: the start and the end of the recording.
    Start,
    End,
    /// A click on the timeline or the scrubber.
    Seek(u64),
}

/// The keys the transport reads, whatever the window toolkit calls them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Space,
    Left,
    Right,
    Home,
    End,
    Char(char),
}

/// The transport command a key makes, `shift` held or not (an upper-case letter counts as
/// shifted). `None` for a key the transport doesn't use.
pub fn command_for(key: Key, shift: bool) -> Option<Command> {
    Some(match (key, shift) {
        (Key::Space, false) => Command::Toggle,
        (Key::Left, false) => Command::Frame(Dir::Back),
        (Key::Right, false) => Command::Frame(Dir::Forward),
        (Key::Left, true) => Command::Event(Dir::Back),
        (Key::Right, true) => Command::Event(Dir::Forward),
        (Key::Home, _) => Command::Start,
        (Key::End, _) => Command::End,
        (Key::Char(c), shift) => match (c.to_ascii_lowercase(), shift || c.is_ascii_uppercase()) {
            ('m', false) => Command::Marker(Dir::Forward),
            ('m', true) => Command::Marker(Dir::Back),
            ('i', false) => Command::RangeStart,
            ('o', false) => Command::RangeEnd,
            ('l', false) => Command::ToggleLoop,
            (']', _) => Command::Faster,
            ('[', _) => Command::Slower,
            _ => return None,
        },
        (Key::Space, true) => return None,
    })
}

/// The speeds `]` and `[` step through.
pub const SPEEDS: [f64; 6] = [0.25, 0.5, 1.0, 1.5, 2.0, 4.0];

/// The next speed up the ladder from `speed` (the fastest stays).
pub fn faster(speed: f64) -> f64 {
    SPEEDS.into_iter().find(|&s| s > speed + 1e-9).unwrap_or(timeline::MAX_SPEED)
}

/// The next speed down the ladder from `speed` (the slowest stays).
pub fn slower(speed: f64) -> f64 {
    SPEEDS.into_iter().rev().find(|&s| s < speed - 1e-9).unwrap_or(timeline::MIN_SPEED)
}

/// A speed as the transport shows it: `0.25×`, `1×`, `1.5×`.
pub fn speed_label(speed: f64) -> String {
    format!("{speed}×")
}

/// A time on the recording clock as the transport shows it: `m:ss.cc`.
pub fn clock(t_ns: u64) -> String {
    let cs = t_ns / 10_000_000;
    format!("{}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
}

/// The rows the transport steps through: the video's frame times, the events (input, device and
/// app rows, in time order) and the markers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rows<'a> {
    pub frames: &'a [u64],
    pub events: &'a [u64],
    pub markers: &'a [u64],
}

/// The track an event step anchors on: the events track's rows are stepped as one list until the
/// timeline (#1066) says which lane has the focus.
pub const EVENT_TRACK: Track = Track::Input;

/// Adds the times of a `recording_events {track: "events"}` page's rows: a row whose `track` is
/// `marker` to `markers`, any other to `events`. A row before the origin is at 0; one with no
/// time is skipped.
pub fn event_times(rows: &[serde_json::Value], events: &mut Vec<u64>, markers: &mut Vec<u64>) {
    for row in rows {
        let Some(t) = row["t"].as_i64() else { continue };
        let t = u64::try_from(t).unwrap_or(0);
        if row["track"] == "marker" { markers.push(t) } else { events.push(t) }
    }
}

/// Applies `command` to the cursor. Returns whether anything changed.
pub fn apply(c: &mut Cursor, command: Command, rows: Rows<'_>) -> bool {
    let before = c.clone();
    match command {
        Command::Toggle => c.toggle(),
        Command::Faster => c.set_speed(faster(c.speed)),
        Command::Slower => c.set_speed(slower(c.speed)),
        Command::Frame(dir) => {
            c.step_frame(dir, rows.frames);
        }
        Command::Event(dir) => {
            c.step_row(EVENT_TRACK, rows.events, dir);
        }
        Command::Marker(dir) => {
            c.step_row(Track::Markers, rows.markers, dir);
        }
        Command::RangeStart => {
            let end = c.range.map(|(_, e)| e).filter(|&e| e > c.t_ns).unwrap_or(c.duration_ns());
            c.select_range(c.t_ns, end);
        }
        Command::RangeEnd => {
            let start = c.range.map(|(s, _)| s).filter(|&s| s < c.t_ns).unwrap_or(0);
            c.select_range(start, c.t_ns);
        }
        Command::ToggleLoop => {
            if c.range.is_none() {
                c.select_range(0, c.duration_ns());
            }
            c.loop_range = c.range.is_some() && !c.loop_range;
        }
        Command::Start => c.seek(0),
        Command::End => c.seek(c.duration_ns()),
        Command::Seek(t) => c.seek(t),
    }
    *c != before
}

// ----- the frame index ------------------------------------------------------------------------

/// Where a frame's bytes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loc {
    /// Sample `sample` of `video/seg-<seq>.m4s`.
    Segment { seq: u32, sample: usize },
    /// The WebM's frame at this presentation time.
    Webm { pts_ns: u64 },
}

/// One frame: its time on the recording clock, whether it is a keyframe, and where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRef {
    pub t_ns: u64,
    pub keyframe: bool,
    pub loc: Loc,
}

/// A recording's frames in decode order (presentation order too: the encoder makes no B-frames).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameIndex {
    frames: Vec<FrameRef>,
    /// Each frame's time, never going backwards (a hostile file's are held at the latest before),
    /// so the timeline's searches work on it.
    times: Vec<u64>,
}

impl FrameIndex {
    pub fn new(frames: Vec<FrameRef>) -> FrameIndex {
        let mut latest = 0;
        let times = frames
            .iter()
            .map(|f| {
                latest = latest.max(f.t_ns);
                latest
            })
            .collect();
        FrameIndex { frames, times }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn get(&self, i: usize) -> Option<&FrameRef> {
        self.frames.get(i)
    }

    /// The frames' times, ascending.
    pub fn times(&self) -> &[u64] {
        &self.times
    }

    /// The frame the screen showed at `t`: the last at or before it (of several at one time, the
    /// last), the first for an earlier time. `None` with no frames.
    pub fn frame_at(&self, t: u64) -> Option<usize> {
        timeline::row_at(&self.times, t).or((!self.is_empty()).then_some(0))
    }

    /// The GOP frame `i` is in: from the keyframe at or before it (the first frame when there is
    /// none) to the next keyframe.
    pub fn gop(&self, i: usize) -> Range<usize> {
        let len = self.frames.len();
        let i = i.min(len.saturating_sub(1));
        let start = (0..=i).rev().find(|&k| self.frames.get(k).is_some_and(|f| f.keyframe)).unwrap_or(0);
        let end = (i + 1..len).find(|&k| self.frames[k].keyframe).unwrap_or(len);
        start..end.max(start)
    }
}

/// The frames of a recording's segments, `segments` as `(seq, its init's timescale, the
/// segment)` in `index.jsonl` order. A frame's time is `tfdt - video.tfdt_base_ns`, saturating: a
/// ring save's frames from before its origin are all at 0, and the last of them is what the
/// screen showed at the origin.
pub fn segment_index(segments: &[(u32, u32, fmp4_read::Segment)], base_ns: u64) -> FrameIndex {
    let mut frames = Vec::new();
    for (seq, timescale, segment) in segments {
        for (sample, s) in segment.samples.iter().enumerate() {
            let t_ns = segment.time_ns(sample, *timescale, base_ns).unwrap_or(0);
            frames.push(FrameRef { t_ns, keyframe: s.keyframe, loc: Loc::Segment { seq: *seq, sample } });
        }
    }
    FrameIndex::new(frames)
}

/// The frames of a WebM ([`webm::video_frames`]) on the recording clock: `pts + video.offset_ns`
/// ([`webm::recording_time`]).
pub fn webm_index(blocks: &[(u64, bool)], offset_ns: u64) -> FrameIndex {
    FrameIndex::new(
        blocks
            .iter()
            .map(|&(pts_ns, keyframe)| FrameRef { t_ns: webm::recording_time(pts_ns, offset_ns), keyframe, loc: Loc::Webm { pts_ns } })
            .collect(),
    )
}

/// A file named by the recording (`index.jsonl`'s `init`, the manifest's `video.file`) inside
/// `dir`: one plain name, never a path that leaves it.
#[cfg(not(target_family = "wasm"))]
fn child(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(_)), None) => Ok(dir.join(name)),
        _ => Err(format!("`{name}` is not a file name in the recording")),
    }
}

/// The init segment a `index.jsonl` line reads with: the one it names, else the one before it
/// (only the line that brings a new init names it), else `init.mp4`. `current` is the init the
/// previous line used, empty before the first.
pub fn carry_init<'a>(current: &'a mut String, named: Option<&str>) -> &'a str {
    match named {
        Some(n) => {
            n.clone_into(current);
        }
        None if current.is_empty() => "init.mp4".clone_into(current),
        None => {}
    }
    current
}

/// A line of `video/index.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentLine {
    /// The segment is `seg-<seq, six digits>.m4s`.
    pub seq: u32,
    /// Its first frame's time, exact where the file's is cut to a tick.
    pub t_ns: Option<u64>,
    /// The init segment it brings, as the file names it: not checked. [`carry_init`] says which one it reads with.
    pub init: Option<String>,
}

/// The longest line of `video/index.jsonl` that is read: a segment of 2 s takes a few hundred bytes.
const MAX_LIST_LINE: usize = 1 << 20;

/// The segments `video/index.jsonl` lists. A line that isn't one is skipped, as the torn last one of a take
/// that is still written.
pub fn segment_lines(text: &str) -> impl Iterator<Item = SegmentLine> {
    let lines = text.lines().filter(|l| l.len() <= MAX_LIST_LINE);
    lines.filter_map(|l| serde_json::from_slice::<serde_json::Value>(l.as_bytes()).ok()).filter_map(|line| {
        let seq = line["seq"].as_u64().and_then(|s| u32::try_from(s).ok())?;
        Some(SegmentLine { seq, t_ns: line["t_ns"].as_u64(), init: line["init"].as_str().map(str::to_owned) })
    })
}

/// What to take off the segments' own times: `video.tfdt_base_ns`, and where that is 0 how far the `first`
/// segment is past `t_ns`, its time in the list. That is 0 too, but for a ring save whose manifest was lost:
/// the rebuilt one doesn't know the base (docs/recording-format.md, "A rebuilt manifest").
pub fn segments_base(tfdt_base_ns: u64, first: &fmp4_read::Segment, timescale: u32, t_ns: Option<u64>) -> u64 {
    match (tfdt_base_ns, t_ns) {
        (0, Some(t)) => first.time_ns(0, timescale, t).unwrap_or(0),
        (base, _) => base,
    }
}

/// An `.ffconcat` list of `files` (the runs of one take). `starts_ns[i]` is run `i`'s first
/// sample's time on the segments' clock; each run but the last gets a `duration` of the gap to
/// the next run's first sample. Without it ffmpeg starts a run where the previous file's last
/// sample ends, and that sample's duration is only a copy of the gap before it.
pub fn ffconcat_list(files: &[String], starts_ns: &[Option<u64>]) -> String {
    let mut text = String::new();
    for (i, file) in files.iter().enumerate() {
        text.push_str(&format!("file '{}'\n", file.replace('\'', "'\\''")));
        let next = starts_ns.get(i + 1).copied().flatten();
        if let (Some(a), Some(b)) = (starts_ns.get(i).copied().flatten(), next)
            && b > a
        {
            let d = b - a;
            text.push_str(&format!("duration {}.{:09}\n", d / 1_000_000_000, d % 1_000_000_000));
        }
    }
    text
}

/// The samples of the segment `name` in `video_dir`, its media left unread: a long recording has hundreds of
/// megabytes of it.
#[cfg(not(target_family = "wasm"))]
fn sample_table(video_dir: &Path, name: &str) -> Result<fmp4_read::Segment, String> {
    let fail = |e: &dyn std::fmt::Display| format!("video/{name}: {e}");
    let mut file = std::fs::File::open(child(video_dir, name)?).map_err(|e| fail(&e))?;
    let (head, len) = segment_head(&mut file).map_err(|e| fail(&e))?;
    fmp4_read::read_sample_table(&head, len).map_err(|e| fail(&e))
}

/// The boxes of a segment before its `mdat`, and the segment's length.
#[cfg(not(target_family = "wasm"))]
fn segment_head(file: &mut (impl Read + Seek)) -> std::io::Result<(Vec<u8>, usize)> {
    use std::io::{Error, ErrorKind};
    let len = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    let (mut head, mut at) = (Vec::new(), 0u64);
    while at < len {
        let mut header = [0u8; 8];
        file.read_exact(&mut header)?;
        let [a, b, c, d, kind @ ..] = header;
        let size = u64::from(u32::from_be_bytes([a, b, c, d]));
        if &kind == b"mdat" {
            // One cut short is a torn segment, whatever its samples say.
            let whole = match size {
                0 => true,
                1 => {
                    let mut large = [0u8; 8];
                    file.read_exact(&mut large)?;
                    at.checked_add(u64::from_be_bytes(large)).is_some_and(|end| end <= len)
                }
                _ => at + size <= len,
            };
            if !whole {
                return Err(Error::new(ErrorKind::InvalidData, "its media is cut short"));
            }
            break;
        }
        // The boxes before the media are small: none has a 64-bit size, or runs to the end of the file.
        if size < 8 || at + size > len {
            return Err(Error::new(ErrorKind::InvalidData, "malformed fMP4: a box of an impossible size"));
        }
        head.extend_from_slice(&header);
        let body = head.len();
        head.resize(body + (size - 8) as usize, 0);
        file.read_exact(&mut head[body..])?;
        at += size;
    }
    Ok((head, usize::try_from(len).unwrap_or(usize::MAX)))
}

/// The frame index of the recording in `dir`: its sealed segments while `video/index.jsonl` is
/// there (as `recording_frame` prefers them), else the WebM.
#[cfg(not(target_family = "wasm"))]
pub fn read_index(dir: &Path, video: &Video) -> Result<FrameIndex, String> {
    let video_dir = dir.join("video");
    let index = video_dir.join("index.jsonl");
    if index.is_file() {
        let text = std::fs::read_to_string(&index).map_err(|e| format!("video/index.jsonl: {e}"))?;
        let read = |name: &str| std::fs::read(child(&video_dir, name)?).map_err(|e| format!("video/{name}: {e}"));
        let mut segments = Vec::new();
        let mut current = String::new();
        let (mut timescale, mut first_ns) = (0, None);
        for SegmentLine { seq, t_ns, init } in segment_lines(&text) {
            if segments.is_empty() {
                first_ns = t_ns;
            }
            if segments.is_empty() || init.as_ref().is_some_and(|i| *i != current) {
                let init = carry_init(&mut current, init.as_deref());
                timescale = fmp4_read::read_init(&read(init)?).map_err(|e| format!("video/{init}: {e}"))?.timescale;
            }
            let name = format!("seg-{seq:06}.m4s");
            let segment = sample_table(&video_dir, &name)?;
            segments.push((seq, timescale, segment));
        }
        let base_ns = segments.first().map_or(0, |(_, timescale, s)| segments_base(video.tfdt_base_ns, s, *timescale, first_ns));
        return Ok(segment_index(&segments, base_ns));
    }
    let file = video.file.as_deref().ok_or("the recording has no video yet (no sealed segment and no WebM)")?;
    let path = child(dir, file)?;
    let f = std::fs::File::open(&path).map_err(|e| format!("{file}: {e}"))?;
    let blocks = webm::video_frames(std::io::BufReader::new(f)).map_err(|e| format!("{file}: {e}"))?;
    Ok(webm_index(&blocks, video.offset_ns))
}

/// How the device in `dir`'s recording was held: [`DeviceStates::at`] says it for a time. `None` for
/// a recording without the track.
#[cfg(not(target_family = "wasm"))]
pub fn read_device_states(dir: &Path, tracks: &Tracks) -> Result<Option<DeviceStates>, String> {
    let Some(track) = &tracks.device_state else { return Ok(None) };
    DeviceStates::read(&child(dir, &track.file)?).map(Some).map_err(|e| format!("{}: {e}", track.file))
}

// ----- the decoded GOP ------------------------------------------------------------------------

/// What the decoder does for a frame the player wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// The frame is held: show it, decode nothing.
    Copy(usize),
    /// Decode `from..=to`: `fresh` from a keyframe with the decoder reset, else carrying on from
    /// the frame the decoder stopped after.
    Decode { from: usize, to: usize, fresh: bool },
}

/// The most bytes of decoded frames the cache holds, and the most frames.
pub const MAX_HELD_BYTES: usize = 256 << 20;
pub const MAX_HELD_FRAMES: usize = 240;

/// How many decoded frames of `width` x `height` the cache may hold.
pub fn held_frames(width: u32, height: u32) -> usize {
    match (width as usize).checked_mul(height as usize).and_then(|p| p.checked_mul(4)) {
        Some(0) => MAX_HELD_FRAMES,
        Some(bytes) => (MAX_HELD_BYTES / bytes).clamp(1, MAX_HELD_FRAMES),
        None => 1,
    }
}

/// The decoded frames of one GOP, and where the decoder stopped.
#[derive(Clone, Debug)]
pub struct GopCache<T> {
    gop: Range<usize>,
    /// Held frames by index, ascending.
    held: Vec<(usize, T)>,
    /// The frame a decode carrying on from the last one gives next.
    next: Option<usize>,
    max_held: usize,
}

impl<T> GopCache<T> {
    pub fn new(max_held: usize) -> GopCache<T> {
        GopCache { gop: 0..0, held: Vec::new(), next: None, max_held: max_held.max(1) }
    }

    /// What getting frame `target` of `index` takes.
    pub fn plan(&self, index: &FrameIndex, target: usize) -> Plan {
        if self.get(target).is_some() {
            return Plan::Copy(target);
        }
        let gop = index.gop(target);
        match self.next {
            Some(next) if gop == self.gop && next <= target => Plan::Decode { from: next, to: target, fresh: false },
            _ => Plan::Decode { from: gop.start, to: target, fresh: true },
        }
    }

    /// Keeps decoded frame `i`; a frame of another GOP starts the cache over. The decoder's next
    /// frame is `i + 1`. Past the cap, the held frame furthest from `i` goes.
    pub fn put(&mut self, index: &FrameIndex, i: usize, frame: T) {
        let gop = index.gop(i);
        if gop != self.gop {
            self.held.clear();
            self.gop = gop;
        }
        match self.held.binary_search_by_key(&i, |(k, _)| *k) {
            Ok(at) => self.held[at].1 = frame,
            Err(at) => self.held.insert(at, (i, frame)),
        }
        self.next = Some(i + 1);
        while self.held.len() > self.max_held {
            let far = self.held.iter().enumerate().max_by_key(|(_, (k, _))| k.abs_diff(i)).map_or(0, |(n, _)| n);
            self.held.remove(far);
        }
    }

    /// The decoder's state is unknown (a decode failed): the next decode starts fresh.
    pub fn reset_decoder(&mut self) {
        self.next = None;
    }

    pub fn get(&self, i: usize) -> Option<&T> {
        self.held.binary_search_by_key(&i, |(k, _)| *k).ok().map(|at| &self.held[at].1)
    }

    pub fn held(&self) -> usize {
        self.held.len()
    }

    pub fn set_max_held(&mut self, max_held: usize) {
        self.max_held = max_held.max(1);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_line_without_an_init_keeps_the_one_in_force() {
        let mut cur = String::new();
        let seen: Vec<String> = [None, None, Some("init-2.mp4"), None, None, Some("init-5.mp4"), None]
            .iter()
            .map(|n| carry_init(&mut cur, *n).to_owned())
            .collect();
        assert_eq!(seen, ["init.mp4", "init.mp4", "init-2.mp4", "init-2.mp4", "init-2.mp4", "init-5.mp4", "init-5.mp4"]);
    }

    #[test]
    fn a_run_lasts_until_the_next_runs_first_sample() {
        let files = ["/w/run-0.mp4".to_owned(), "/w/it's.mp4".to_owned(), "/w/run-2.mp4".to_owned()];
        // The gaps (2.5 s, 1 s + 1 ns) are not the last sample's duration; the last run has none.
        let text = ffconcat_list(&files, &[Some(1_000_000_000), Some(3_500_000_000), Some(4_500_000_001)]);
        assert_eq!(text, "file '/w/run-0.mp4'\nduration 2.500000000\nfile '/w/it'\\''s.mp4'\nduration 1.000000001\nfile '/w/run-2.mp4'\n");
        // A run whose start can't be read, or an out-of-order one, gets no duration.
        let text = ffconcat_list(&files[..2], &[None, Some(5)]);
        assert!(!text.contains("duration"), "{text}");
        assert!(!ffconcat_list(&files[..2], &[Some(9), Some(5)]).contains("duration"));
    }
    use crate::fmp4::{Fmp4Muxer, Sample, TIMESCALE};

    // ----- transport

    #[test]
    fn keys_map_to_transport_commands() {
        assert_eq!(command_for(Key::Space, false), Some(Command::Toggle));
        assert_eq!(command_for(Key::Right, false), Some(Command::Frame(Dir::Forward)));
        assert_eq!(command_for(Key::Left, false), Some(Command::Frame(Dir::Back)));
        assert_eq!(command_for(Key::Right, true), Some(Command::Event(Dir::Forward)));
        assert_eq!(command_for(Key::Left, true), Some(Command::Event(Dir::Back)));
        assert_eq!(command_for(Key::Char('m'), false), Some(Command::Marker(Dir::Forward)));
        assert_eq!(command_for(Key::Char('m'), true), Some(Command::Marker(Dir::Back)));
        assert_eq!(command_for(Key::Char('M'), false), Some(Command::Marker(Dir::Back)), "an upper-case M is shifted");
        assert_eq!(command_for(Key::Char(']'), false), Some(Command::Faster));
        assert_eq!(command_for(Key::Char('['), false), Some(Command::Slower));
        assert_eq!(command_for(Key::Char('i'), false), Some(Command::RangeStart));
        assert_eq!(command_for(Key::Char('o'), false), Some(Command::RangeEnd));
        assert_eq!(command_for(Key::Char('l'), false), Some(Command::ToggleLoop));
        assert_eq!(command_for(Key::Home, false), Some(Command::Start));
        assert_eq!(command_for(Key::End, true), Some(Command::End));
        assert_eq!(command_for(Key::Char('x'), false), None);
        assert_eq!(command_for(Key::Space, true), None, "⇧Space is not play");
    }

    #[test]
    fn the_speed_ladder_steps_and_stops_at_its_ends() {
        let mut s = 1.0;
        let mut up = vec![];
        for _ in 0..4 {
            s = faster(s);
            up.push(s);
        }
        assert_eq!(up, [1.5, 2.0, 4.0, 4.0]);
        let mut down = vec![];
        for _ in 0..6 {
            s = slower(s);
            down.push(s);
        }
        assert_eq!(down, [2.0, 1.5, 1.0, 0.5, 0.25, 0.25]);
        // A speed between rungs goes to the next rung either way.
        assert_eq!((faster(0.75), slower(0.75)), (1.0, 0.5));
        assert_eq!([speed_label(0.25), speed_label(1.0), speed_label(1.5), speed_label(4.0)], ["0.25×", "1×", "1.5×", "4×"]);
    }

    #[test]
    fn the_clock_shows_minutes_seconds_and_hundredths() {
        assert_eq!(clock(0), "0:00.00");
        assert_eq!(clock(3_256_000_000), "0:03.25");
        assert_eq!(clock(61_000_000_000), "1:01.00");
        assert_eq!(clock(600_009_999_999), "10:00.00");
    }

    #[test]
    fn a_recording_says_how_the_device_was_held_when_it_has_the_track() {
        use crate::recording::DeviceStateTrack;
        let dir = std::env::temp_dir().join(format!("simee-playback-states-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The recorder was killed as it wrote the last row.
        std::fs::write(
            dir.join("device_state.jsonl"),
            "{\"t\":0,\"angle\":0.0,\"moving\":true}\n{\"t\":100,\"angle\":90.0}\n{\"t\":200,\"ang",
        )
        .unwrap();
        let mut tracks = Tracks::default();
        assert_eq!(read_device_states(&dir, &tracks), Ok(None), "an older recording");
        let mut named = |file: &str| {
            tracks.device_state = Some(DeviceStateTrack { file: file.into(), ..Default::default() });
            read_device_states(&dir, &tracks)
        };
        let states = named("device_state.jsonl").unwrap().unwrap();
        assert_eq!(states.rows().len(), 2);
        assert_eq!(states.at(50).unwrap().state.angle, Some(45.0));
        assert!(named("gone.jsonl").is_err() && named("../device_state.jsonl").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const FRAMES: [u64; 5] = [0, 100, 200, 300, 400];

    fn rows() -> Rows<'static> {
        Rows { frames: &FRAMES, events: &[150, 150, 350], markers: &[50, 250] }
    }

    #[test]
    fn transport_commands_move_the_cursor() {
        let mut c = Cursor::new(500);
        assert!(apply(&mut c, Command::Toggle, rows()));
        assert!(c.playing);
        assert!(apply(&mut c, Command::Faster, rows()));
        assert_eq!(c.speed, 1.5);
        assert!(apply(&mut c, Command::Frame(Dir::Forward), rows()));
        assert_eq!((c.t_ns, c.playing), (100, false), "a frame step pauses");
        assert!(apply(&mut c, Command::Event(Dir::Forward), rows()));
        assert_eq!(c.t_ns, 150);
        assert_eq!(c.anchor.map(|a| (a.track, a.line)), Some((EVENT_TRACK, 0)));
        assert!(apply(&mut c, Command::Event(Dir::Forward), rows()));
        assert_eq!(c.anchor.map(|a| a.line), Some(1), "rows at one time are stepped one by one");
        assert!(apply(&mut c, Command::Marker(Dir::Forward), rows()));
        assert_eq!(c.t_ns, 250);
        assert!(apply(&mut c, Command::Marker(Dir::Back), rows()));
        assert_eq!(c.t_ns, 50);
        assert!(!apply(&mut c, Command::Marker(Dir::Back), rows()), "no marker before the first");
        assert!(apply(&mut c, Command::End, rows()));
        assert_eq!(c.t_ns, 500);
        assert!(apply(&mut c, Command::Start, rows()));
        assert_eq!(c.t_ns, 0);
        assert!(apply(&mut c, Command::Seek(320), rows()));
        assert_eq!(c.t_ns, 320);
        assert!(!apply(&mut c, Command::Seek(320), rows()), "the same place changes nothing");
    }

    #[test]
    fn i_and_o_set_the_range_and_l_loops_it() {
        let mut c = Cursor::new(500);
        c.seek(100);
        apply(&mut c, Command::RangeStart, rows());
        assert_eq!(c.range, Some((100, 500)), "a start alone runs to the end");
        c.seek(300);
        apply(&mut c, Command::RangeEnd, rows());
        assert_eq!(c.range, Some((100, 300)));
        c.seek(400);
        apply(&mut c, Command::RangeStart, rows());
        assert_eq!(c.range, Some((400, 500)), "a start past the end keeps a range to the recording's end");
        c.seek(50);
        apply(&mut c, Command::RangeEnd, rows());
        assert_eq!(c.range, Some((0, 50)), "an end before the start keeps a range from the recording's start");
        apply(&mut c, Command::ToggleLoop, rows());
        assert!(c.loop_range);
        apply(&mut c, Command::ToggleLoop, rows());
        assert!(!c.loop_range);
        assert_eq!(c.range, Some((0, 50)), "looping off keeps the range");

        let mut whole = Cursor::new(500);
        apply(&mut whole, Command::ToggleLoop, rows());
        assert_eq!((whole.range, whole.loop_range), (Some((0, 500)), true), "with no range L loops the whole recording");
    }

    #[test]
    fn event_rows_split_into_events_and_markers() {
        let rows = [
            serde_json::json!({"t": 10, "track": "input", "type": "tap"}),
            serde_json::json!({"t": 20, "track": "marker", "type": "marker", "args": {"label": "x"}}),
            serde_json::json!({"t": 30, "track": "device", "type": "rotate"}),
            serde_json::json!({"t": -5, "track": "app", "type": "launch"}),
            serde_json::json!({"track": "input"}),
        ];
        let (mut events, mut markers) = (vec![1], vec![]);
        event_times(&rows, &mut events, &mut markers);
        assert_eq!(events, [1, 10, 30, 0], "a row before the origin is at 0; one with no time is skipped");
        assert_eq!(markers, [20]);
    }

    // ----- the frame index

    fn frame(t_ns: u64, keyframe: bool) -> FrameRef {
        FrameRef { t_ns, keyframe, loc: Loc::Webm { pts_ns: t_ns } }
    }

    fn gops() -> FrameIndex {
        // Keyframes at 0 and 3: GOPs 0..3 and 3..6.
        FrameIndex::new((0..6).map(|n| frame(n * 100, n % 3 == 0)).collect())
    }

    #[test]
    fn frame_at_is_the_last_frame_at_or_before_the_time() {
        let index = gops();
        assert_eq!(index.frame_at(0), Some(0));
        assert_eq!(index.frame_at(99), Some(0));
        assert_eq!(index.frame_at(100), Some(1));
        assert_eq!(index.frame_at(10_000), Some(5));
        let late = FrameIndex::new(vec![frame(50, true), frame(60, false)]);
        assert_eq!(late.frame_at(10), Some(0), "before the first frame: the first");
        assert_eq!(FrameIndex::default().frame_at(10), None);
    }

    #[test]
    fn gops_run_from_a_keyframe_to_the_next() {
        let index = gops();
        assert_eq!(index.gop(0), 0..3);
        assert_eq!(index.gop(2), 0..3);
        assert_eq!(index.gop(3), 3..6);
        assert_eq!(index.gop(5), 3..6);
        let no_key = FrameIndex::new(vec![frame(0, false), frame(1, false)]);
        assert_eq!(no_key.gop(1), 0..2, "no keyframe: from the first frame");
    }

    #[test]
    fn times_never_go_backwards() {
        let index = FrameIndex::new(vec![frame(10, true), frame(30, false), frame(20, false), frame(40, false)]);
        assert_eq!(index.times(), [10, 30, 30, 40]);
        assert_eq!(index.get(2).unwrap().loc, Loc::Webm { pts_ns: 20 }, "the frame itself is kept in decode order");
    }

    const SPS: [u8; 8] = [0x67, 0x42, 0xc0, 0x1e, 0xda, 0x18, 0x56, 0x80];
    const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];

    fn annexb(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|n| [&[0, 0, 0, 1][..], n].concat()).collect()
    }

    /// Two segments of three frames 100 ms apart from `first_ns` on the epoch's clock, an IDR
    /// first in each: the init and the media.
    fn fixture(first_ns: u64) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut mux = Fmp4Muxer::new(96, 160, TIMESCALE);
        let init = mux.init(&SPS, &PPS).unwrap();
        let idr = annexb(&[&SPS, &PPS, &[0x65, 0x88, 1, 0, 7]]);
        let delta = annexb(&[&[0x41, 0x9a, 2, 0x80]]);
        let media = (0..2u64)
            .map(|s| {
                let at = |n: u64| first_ns + (s * 3 + n) * 100_000_000;
                let samples = [
                    Sample { annexb: &idr, pts_ns: at(0), keyframe: true },
                    Sample { annexb: &delta, pts_ns: at(1), keyframe: false },
                    Sample { annexb: &delta, pts_ns: at(2), keyframe: false },
                ];
                mux.segment(&samples, s as u32 + 1).unwrap().media
            })
            .collect();
        (init, media)
    }

    fn segments(media: &[Vec<u8>]) -> Vec<(u32, u32, fmp4_read::Segment)> {
        media.iter().enumerate().map(|(n, m)| (n as u32 + 1, TIMESCALE, fmp4_read::read_segment(m).unwrap())).collect()
    }

    #[test]
    fn a_takes_segments_are_indexed_on_the_recording_clock() {
        let (_, media) = fixture(1_000_000_000);
        let index = segment_index(&segments(&media), 0);
        assert_eq!(index.len(), 6);
        let ms: Vec<u64> = index.times().iter().map(|t| (t + 500_000) / 1_000_000).collect();
        assert_eq!(ms, [1000, 1100, 1200, 1300, 1400, 1500]);
        assert_eq!(index.get(4).unwrap().loc, Loc::Segment { seq: 2, sample: 1 });
        assert_eq!(index.gop(4), 3..6, "each segment starts at an IDR");
    }

    /// A ring save (#1049) keeps the GOP before its origin: segments whose `tfdt` is before
    /// `tfdt_base_ns`. Their frames are all at 0, and the screen at 0 is the last of them.
    #[test]
    fn a_ring_saves_frames_before_its_origin_show_the_last_of_them_at_zero() {
        let (_, media) = fixture(10_000_000_000);
        // The origin is 10.25 s on the epoch's clock: frames 0, 1 and 2 (10.0, 10.1, 10.2 s) predate it.
        let index = segment_index(&segments(&media), 10_250_000_000);
        let ms: Vec<u64> = index.times().iter().map(|t| (t + 500_000) / 1_000_000).collect();
        assert_eq!(ms, [0, 0, 0, 50, 150, 250]);
        assert_eq!(index.frame_at(0), Some(2), "the screen at the origin is the last frame before it");
        assert_eq!(index.gop(2), 0..3, "it decodes from the IDR before the origin");
        assert_eq!(index.frame_at(60_000_000), Some(3));
    }

    #[test]
    fn a_webms_frames_are_moved_by_the_offset() {
        let blocks = webm::video_frames(std::io::Cursor::new(crate::webm::tests::file())).unwrap();
        let index = webm_index(&blocks, 40_000_000);
        assert_eq!(index.len(), 8);
        assert_eq!(index.times()[0], 40_000_000);
        assert_eq!(index.times()[5], 1_290_000_000);
        assert_eq!(index.get(5).unwrap().loc, Loc::Webm { pts_ns: 1_250_000_000 }, "the file's own time is kept for the decoder");
        assert_eq!(index.gop(5), 4..8);
        // A time before the first frame shows the first.
        assert_eq!(index.frame_at(0), Some(0));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("simee-playback-{name}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("video")).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn video(tfdt_base_ns: u64, offset_ns: u64, file: Option<&str>) -> Video {
        let mut v: Video = serde_json::from_value(serde_json::json!({"state": "segments", "codec": "h264"})).unwrap();
        v.tfdt_base_ns = tfdt_base_ns;
        v.offset_ns = offset_ns;
        v.file = file.map(str::to_owned);
        v
    }

    /// A recording directory as a take writes it: `init.mp4`, the segments and `index.jsonl`, its
    /// last line torn.
    fn write_segments(dir: &Path, first_ns: u64, base_ns: u64) {
        let (init, media) = fixture(first_ns);
        std::fs::write(dir.join("video/init.mp4"), init).unwrap();
        let mut index = String::new();
        for (n, m) in media.iter().enumerate() {
            let seq = n + 1;
            std::fs::write(dir.join(format!("video/seg-{seq:06}.m4s")), m).unwrap();
            let t = (first_ns + n as u64 * 300_000_000).saturating_sub(base_ns);
            index.push_str(&format!("{{\"seq\":{seq},\"t_ns\":{t}}}\n"));
        }
        index.push_str("{\"seq\":3,\"t_");
        std::fs::write(dir.join("video/index.jsonl"), index).unwrap();
    }

    #[test]
    fn read_index_reads_a_ring_saves_segments() {
        let dir = TempDir::new("ring");
        write_segments(&dir.0, 10_000_000_000, 10_250_000_000);
        let index = read_index(&dir.0, &video(10_250_000_000, 0, None)).unwrap();
        assert_eq!(index.len(), 6, "the torn line is skipped");
        assert_eq!(index.frame_at(0), Some(2));
    }

    /// Only the sample tables are read: the same samples, from a part of each file.
    #[test]
    fn a_segments_index_is_read_without_its_media() {
        struct Counted(std::io::Cursor<Vec<u8>>, usize);
        impl Read for Counted {
            fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.read(into)?;
                self.1 += n;
                Ok(n)
            }
        }
        impl Seek for Counted {
            fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
                self.0.seek(to)
            }
        }
        let name = "../sim-recording/testdata/recordings/v1/fold-duo-segments/video/seg-000001.m4s";
        let media = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(name)).unwrap();
        let mut file = Counted(std::io::Cursor::new(media.clone()), 0);
        let (head, len) = segment_head(&mut file).unwrap();
        assert_eq!(fmp4_read::read_sample_table(&head, len).unwrap(), fmp4_read::read_segment(&media).unwrap());
        assert!(file.1 < media.len() / 5, "{} of {} bytes read", file.1, media.len());
        for n in 0..media.len() {
            let cut = segment_head(&mut std::io::Cursor::new(&media[..n]));
            assert!(cut.map_or(true, |(head, len)| fmp4_read::read_sample_table(&head, len).is_err()), "cut to {n} bytes");
        }
    }

    #[test]
    fn read_index_reads_the_webm_once_the_segments_are_gone() {
        let dir = TempDir::new("webm");
        std::fs::write(dir.0.join("video.webm"), crate::webm::tests::file()).unwrap();
        let index = read_index(&dir.0, &video(0, 5_000_000, Some("video.webm"))).unwrap();
        assert_eq!((index.len(), index.times()[0]), (8, 5_000_000));
        let err = read_index(&dir.0, &video(0, 0, None)).unwrap_err();
        assert!(err.contains("no video"), "{err}");
    }

    #[test]
    fn names_in_the_recording_never_leave_its_directory() {
        let dir = TempDir::new("escape");
        let err = read_index(&dir.0, &video(0, 0, Some("../video.webm"))).unwrap_err();
        assert!(err.contains("not a file name"), "{err}");
        std::fs::write(dir.0.join("video/index.jsonl"), "{\"seq\":1,\"t_ns\":0,\"init\":\"/etc/passwd\"}\n").unwrap();
        let err = read_index(&dir.0, &video(0, 0, None)).unwrap_err();
        assert!(err.contains("not a file name"), "{err}");
    }

    // ----- the decoded GOP

    #[test]
    fn held_frames_follow_the_frame_size() {
        assert_eq!(held_frames(1080, 2400), 25);
        assert_eq!(held_frames(96, 160), MAX_HELD_FRAMES);
        assert_eq!(held_frames(16_384, 16_384), 1);
        assert_eq!(held_frames(0, 0), MAX_HELD_FRAMES);
    }

    #[test]
    fn a_frame_in_the_decoded_gop_is_a_copy() {
        let index = gops();
        let mut cache = GopCache::new(8);
        assert_eq!(cache.plan(&index, 2), Plan::Decode { from: 0, to: 2, fresh: true }, "nothing decoded: from the keyframe");
        for i in 0..=2 {
            cache.put(&index, i, i * 10);
        }
        assert_eq!(cache.plan(&index, 1), Plan::Copy(1), "scrubbing back within the GOP");
        assert_eq!(cache.get(1), Some(&10));
        assert_eq!(cache.plan(&index, 4), Plan::Decode { from: 3, to: 4, fresh: true }, "the next GOP starts at its keyframe");
        cache.put(&index, 3, 30);
        assert_eq!(cache.plan(&index, 4), Plan::Decode { from: 4, to: 4, fresh: false }, "a step forward decodes one frame");
        assert_eq!((cache.get(0), cache.held()), (None, 1), "another GOP starts the cache over");
    }

    #[test]
    fn a_decoder_that_lost_its_place_starts_fresh() {
        let index = gops();
        let mut cache = GopCache::new(8);
        cache.put(&index, 3, ());
        cache.reset_decoder();
        assert_eq!(cache.plan(&index, 4), Plan::Decode { from: 3, to: 4, fresh: true });
        assert_eq!(cache.plan(&index, 3), Plan::Copy(3), "what it held is still held");
    }

    #[test]
    fn past_the_cap_the_frame_furthest_away_goes() {
        let index = FrameIndex::new((0..10).map(|n| frame(n, n == 0)).collect());
        let mut cache = GopCache::new(3);
        for i in 0..5 {
            cache.put(&index, i, i);
        }
        assert_eq!(cache.held(), 3);
        assert_eq!([cache.get(0), cache.get(1), cache.get(2), cache.get(3), cache.get(4)], [None, None, Some(&2), Some(&3), Some(&4)]);
    }
}
