//! `video:<path>` on hosts without AVFoundation (Linux): the movie's first video track, demuxed by
//! [`crate::mp4`] and decoded here, played by the same looping [`Player`] macOS uses. Frames are
//! mirrored and turned upright (the track's matrix) as they are copied out.
//!
//! What plays: uncompressed 24-bit RGB (`raw `) and Motion JPEG (`jpeg`) always (the JPEG decoder is
//! already a dependency, for webcams), and H.264 (`avc1`, `avc3`) in a build with the `openh264`
//! feature, which brings Cisco's decoder ([`crate::avc`]). Anything else (HEVC, VP9, AV1, ProRes)
//! is refused at open and the error names the codec and what plays.
//!
//! Only intra-coded frames (`raw `, `jpeg`) are read on demand; H.264 frames are decoded forward from
//! a keyframe. A decoder gives pictures in display order, which a stream with B-frames differs
//! from decoding order in, so each picture is stamped with the earliest time of those fed and not
//! yet shown.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::path::Path;
use std::time::Duration;

use crate::convert::{self, Chroma, Matrix, Range};
use crate::error::{Error, Result};
use crate::frame::turn;
use crate::mp4::{AvcConfig, Codec, Movie};
use crate::source::Source;
use crate::synth::check_size_of;
use crate::video::{DECODES_PER_TICK, Decode, Player, Sample};

/// Opens `video:<path>`: the file's first video track, decoded and looped at its own rate.
pub(crate) fn open(path: &Path) -> Result<Box<dyn Source>> {
    let name = format!("video:{}", path.display());
    let movie = Movie::open(path).map_err(|e| match e {
        Error::Invalid(m) => Error::Invalid(format!("video:{m}")),
        Error::Io(m) => Error::Io(format!("video:{m}")),
        Error::Unsupported(m) => Error::Unsupported(format!("video:{m}")),
        other => other,
    })?;
    let decoder = MovieDecoder::new(&name, movie, h264_decoder)?;
    Ok(Box::new(Player::new(name, decoder)?))
}

#[cfg(all(target_os = "linux", feature = "openh264"))]
fn h264_decoder() -> Result<Box<dyn H264>> {
    Ok(Box::new(crate::avc::OpenH264::new()?))
}

#[cfg(not(all(target_os = "linux", feature = "openh264")))]
fn h264_decoder() -> Result<Box<dyn H264>> {
    Err(Error::Unsupported(
        "its video is H.264, and this build has no H.264 decoder: build simee with the openh264 feature (cargo build --features openh264), or use a Motion JPEG or uncompressed movie"
            .into(),
    ))
}

/// One decoded H.264 picture: tight I420 planes (Y, then U, then V), both sides even.
pub(crate) struct Yuv {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// An H.264 decoder: Annex B in, pictures in display order out, possibly late (a stream with
/// B-frames holds pictures back until `flush`).
pub(crate) trait H264: Send {
    /// Forgets everything decoded: the next packet starts a stream.
    fn reset(&mut self) -> Result<()>;
    /// Feeds one access unit; the picture released by it, if any.
    fn decode(&mut self, annexb: &[u8]) -> Result<Option<Yuv>>;
    /// The pictures still held back, in display order.
    fn flush(&mut self) -> Result<Vec<Yuv>>;
}

/// A frame out of the demuxer or the H.264 decoder, not yet turned into pixels.
pub(crate) enum Frame {
    /// A `raw ` or `jpeg` frame's bytes.
    Encoded(Vec<u8>),
    I420(Yuv),
}

/// How frames are produced.
enum Mode {
    /// Every frame stands alone: read in presentation order, `next` being a position in it.
    Intra {
        next: usize,
    },
    Avc(Box<Avc>),
}

/// The H.264 side: samples fed in decoding order from a keyframe.
struct Avc {
    h264: Box<dyn H264>,
    config: AvcConfig,
    /// The next sample to feed, in decoding order.
    feed: usize,
    /// One past the last sample (decoding order) shown: the samples after it only show after
    /// the edit list's end, so the stream ends here.
    feed_end: usize,
    /// Pictures from this time on are past the edit list's end and dropped.
    end: i64,
    /// The parameter sets have been fed since the last reset.
    primed: bool,
    /// Presentation times of the samples fed and not yet shown; a picture released is the
    /// earliest of them.
    waiting: BinaryHeap<Reverse<i64>>,
    ready: VecDeque<(i64, Yuv)>,
    /// Pictures before this time are decoded (they are references) and dropped unseen: a seek's
    /// time, or the start of the edit list.
    skip_before: i64,
    flushed: bool,
    /// Samples fed since the last picture came out.
    silent: usize,
    /// The stream has no B-frames: the picture a decoder releases is the sample just fed, so its
    /// time is that sample's, whatever pictures the decoder has dropped before.
    in_order: bool,
    /// The decoder is to be reset before the next sample (a restart, put off until something is
    /// decoded: a seek past the end never decodes).
    stale: bool,
}

/// Samples a decoder may take without releasing a picture before the stream is called undecodable:
/// far more than any reorder buffer holds or a clip that opens on a few non-keyframes needs, and
/// few enough that a stream the decoder can't read fails in one tick instead of being fed the
/// whole file.
const MAX_SILENT: usize = 300;

/// The decoder `Player` drives, over an open movie.
pub(crate) struct MovieDecoder {
    movie: Movie,
    /// Frame indexes (decoding order) in presentation order.
    order: Vec<u32>,
    interval: Duration,
    mode: Mode,
}

impl MovieDecoder {
    /// A decoder at the first frame. `h264` makes the H.264 decoder when the track needs one.
    pub(crate) fn new(name: &str, movie: Movie, h264: impl FnOnce() -> Result<Box<dyn H264>>) -> Result<MovieDecoder> {
        let track = &movie.track;
        let refuse = |why: String| Error::Unsupported(format!("{name}: {why}"));
        // The frames shown, by index: those the edit list keeps.
        let shown = |f: &crate::mp4::Entry| f.pts >= track.shown_from && f.pts < track.end;
        let mode = match &track.codec {
            Codec::Raw24 | Codec::Jpeg => Mode::Intra { next: 0 },
            Codec::Avc(config) => {
                let h264 = h264().map_err(|e| match e {
                    Error::Unsupported(m) => refuse(m),
                    other => other,
                })?;
                let feed_end = track.frames.iter().rposition(shown).map_or(0, |i| i + 1);
                Mode::Avc(Box::new(Avc {
                    h264,
                    config: config.clone(),
                    feed: 0,
                    feed_end,
                    end: track.end,
                    primed: false,
                    waiting: BinaryHeap::new(),
                    ready: VecDeque::new(),
                    skip_before: i64::MIN,
                    flushed: false,
                    silent: 0,
                    in_order: !track.reorders,
                    stale: false,
                }))
            }
            Codec::Other(code) => return Err(refuse(unsupported_codec(code))),
        };
        if track.width == 0 || track.height == 0 {
            return Err(Error::Invalid(format!("{name}: its video track has no size")));
        }
        check_size_of("video", track.width, track.height).map_err(|e| Error::Invalid(format!("{name}: {e}")))?;
        let mut order: Vec<u32> = (0..track.frames.len() as u32).filter(|&i| shown(&track.frames[i as usize])).collect();
        if track.reorders {
            order.sort_by_key(|&i| (track.frames[i as usize].pts, i));
        }
        let each = (track.end / i64::try_from(order.len()).unwrap_or(1).max(1)).max(1);
        let interval = track.time(each).max(Duration::from_millis(1));
        let mut decoder = MovieDecoder { movie, order, interval, mode };
        if track_is_cut(&decoder.movie.track) {
            // H.264 starts at the keyframe before the edit and drops the pictures before it.
            decoder.seek(Duration::ZERO)?;
        }
        Ok(decoder)
    }

    /// A sample's size as shown, after the track's rotation.
    fn shown(&self, width: u32, height: u32) -> (u32, u32) {
        if self.movie.track.quarter_turns % 2 == 1 { (height, width) } else { (width, height) }
    }

    fn sample(&self, pts: i64, width: u32, height: u32, data: Frame) -> Sample<Frame> {
        let (width, height) = self.shown(width, height);
        Sample { pts: self.movie.track.time(pts), width, height, data }
    }
}

/// The edit list cuts frames from the start: decoding starts at a keyframe before the first shown.
fn track_is_cut(track: &crate::mp4::Track) -> bool {
    track.frames.iter().any(|f| f.pts < track.shown_from)
}

fn unsupported_codec(code: &str) -> String {
    let what = match code {
        "hvc1" | "hev1" => "HEVC (H.265)",
        "vp08" => "VP8",
        "vp09" => "VP9",
        "av01" => "AV1",
        "mp4v" => "MPEG-4 Part 2",
        "apch" | "apcn" | "apcs" | "apco" | "ap4h" | "ap4x" => "Apple ProRes",
        "mjpa" | "mjpb" => "interlaced Motion JPEG",
        _ => "a codec",
    };
    format!(
        "its video is {what} ({code}), which this host doesn't decode; it plays H.264 (in a build with the openh264 feature), Motion JPEG and uncompressed movies. Re-encode it as H.264 in an MP4 or MOV"
    )
}

/// Reverses each row of tight BGRA pixels `width` wide: a mirrored track shown as recorded.
fn mirror(bgra: &mut [u8], width: usize) {
    for row in bgra.chunks_exact_mut(width * 4) {
        row.as_chunks_mut::<4>().0.reverse();
    }
}

/// Length-prefixed NAL units (an MP4 sample) as Annex B, with `sets` (SPS and PPS) first when
/// given.
fn annexb(sample: &[u8], length_size: usize, sets: &[&[u8]]) -> Result<Vec<u8>> {
    const START: [u8; 4] = [0, 0, 0, 1];
    let mut out = Vec::with_capacity(sample.len() + sets.iter().map(|s| s.len() + 4).sum::<usize>());
    for set in sets {
        out.extend_from_slice(&START);
        out.extend_from_slice(set);
    }
    let mut rest = sample;
    while !rest.is_empty() {
        let prefix = rest.get(..length_size).ok_or_else(|| Error::Capture("an H.264 frame is cut short".into()))?;
        let len = prefix.iter().fold(0usize, |n, &b| n << 8 | usize::from(b));
        let end = length_size.saturating_add(len);
        let nal = rest.get(length_size..end).ok_or_else(|| Error::Capture("an H.264 NAL unit overruns its frame".into()))?;
        // An empty NAL unit is no unit: a bare start code is a decode error to some decoders.
        if !nal.is_empty() {
            out.extend_from_slice(&START);
            out.extend_from_slice(nal);
        }
        rest = &rest[end..];
    }
    Ok(out)
}

impl Avc {
    /// Starts decoding over at sample `at`, dropping the pictures before `skip_before`.
    fn restart(&mut self, at: usize, skip_before: i64) {
        self.stale = true;
        self.feed = at;
        self.primed = false;
        self.waiting.clear();
        self.ready.clear();
        self.skip_before = skip_before;
        self.flushed = false;
        self.silent = 0;
    }

    /// Takes a released picture, stamped with `fed`'s time when the stream has no reordering and
    /// otherwise with the earliest of those waiting. Kept unless it is before the time a seek
    /// asked for.
    fn release(&mut self, yuv: Yuv, fed: Option<i64>) {
        self.silent = 0;
        let pts = if self.in_order { fed } else { self.waiting.pop().map(|Reverse(pts)| pts) };
        if let Some(pts) = pts.filter(|&pts| pts >= self.skip_before && pts < self.end) {
            self.ready.push_back((pts, yuv));
        }
    }

    /// Feeds the next sample, or at the end of the file flushes what the decoder holds.
    fn advance(&mut self, movie: &Movie) -> Result<()> {
        let frames = &movie.track.frames;
        let Some(entry) = frames.get(self.feed).filter(|_| self.feed < self.feed_end) else {
            if !self.flushed {
                self.flushed = true;
                let tail = self.h264.flush()?;
                // Without reordering the pictures a decoder still holds are those of the last
                // samples it was fed, in order; with it, the waiting times say which they are.
                let first = self.feed.saturating_sub(tail.len());
                for (n, yuv) in tail.into_iter().enumerate() {
                    let fed = if self.in_order { frames.get(first + n).map(|f| f.pts) } else { None };
                    self.release(yuv, fed);
                }
            }
            return Ok(());
        };
        if std::mem::take(&mut self.stale) {
            self.h264.reset()?;
        }
        let bytes = movie.read(self.feed)?;
        let sets: Vec<&[u8]> =
            if self.primed { Vec::new() } else { self.config.sps.iter().chain(&self.config.pps).map(Vec::as_slice).collect() };
        let unit = annexb(&bytes, self.config.length_size, &sets)?;
        self.primed = true;
        if !self.in_order {
            self.waiting.push(Reverse(entry.pts));
        }
        self.feed += 1;
        self.silent += 1;
        if let Some(yuv) = self.h264.decode(&unit)? {
            self.release(yuv, Some(entry.pts));
        } else if self.silent > MAX_SILENT {
            return Err(Error::Capture(format!(
                "the H.264 decoder released no picture in {MAX_SILENT} frames: the stream isn't decodable"
            )));
        }
        Ok(())
    }
}

impl Decode for MovieDecoder {
    type Data = Frame;

    fn next(&mut self) -> Result<Option<Sample<Frame>>> {
        let track = &self.movie.track;
        match &mut self.mode {
            Mode::Intra { next } => {
                let Some(&index) = self.order.get(*next) else { return Ok(None) };
                *next += 1;
                let (pts, width, height) = (track.frames[index as usize].pts, track.width, track.height);
                let bytes = self.movie.read(index as usize)?;
                Ok(Some(self.sample(pts, width, height, Frame::Encoded(bytes))))
            }
            Mode::Avc(avc) => {
                while avc.ready.is_empty() {
                    if avc.flushed {
                        return Ok(None);
                    }
                    avc.advance(&self.movie)?;
                }
                let (pts, yuv) = avc.ready.pop_front().ok_or_else(|| Error::Capture("no picture".into()))?;
                let (width, height) = (yuv.width, yuv.height);
                Ok(Some(self.sample(pts, width, height, Frame::I420(yuv))))
            }
        }
    }

    fn pixels(&mut self, sample: &Sample<Frame>) -> Result<Vec<u8>> {
        let track = &self.movie.track;
        let (width, height) = match sample.data {
            Frame::I420(ref yuv) => (yuv.width, yuv.height),
            Frame::Encoded(_) => (track.width, track.height),
        };
        let mut bgra = match &sample.data {
            Frame::I420(yuv) => convert::planar_to_bgra(
                &yuv.data,
                yuv.width,
                yuv.height,
                yuv.width as usize,
                Chroma::Planar,
                Matrix::for_size(width, height),
                Range::Limited,
            )
            .ok_or_else(|| Error::Capture("a decoded H.264 picture is shorter than its size".into()))?,
            Frame::Encoded(bytes) if track.codec == Codec::Jpeg => {
                let (w, h, bgra) = convert::mjpeg_to_bgra(bytes)?;
                if (w, h) != (width, height) {
                    return Err(Error::Capture(format!("a Motion JPEG frame is {w}x{h} in a {width}x{height} track")));
                }
                bgra
            }
            Frame::Encoded(bytes) => {
                if bytes.len() != width as usize * height as usize * 3 {
                    return Err(Error::Capture(format!(
                        "a {width}x{height} uncompressed frame is {} bytes, not {}",
                        bytes.len(),
                        width * height * 3
                    )));
                }
                bytes.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0], 0xff]).collect()
            }
        };
        if track.mirror {
            mirror(&mut bgra, width as usize);
        }
        match track.quarter_turns % 4 {
            0 => Ok(bgra),
            turns => turn(&bgra, width as usize * 4, width, height, turns)
                .map(|(_, _, turned)| turned)
                .ok_or_else(|| Error::Capture("a frame is shorter than its size".into())),
        }
    }

    fn seek(&mut self, to: Duration) -> Result<()> {
        let track = &self.movie.track;
        let t = track.units(to);
        let last = self.order.last().map_or(0, |&i| track.frames[i as usize].pts);
        // Past the last frame by more than a frame: the track's end is a gap, with nothing showing.
        let past = t > last + track.units(self.interval);
        let position = self.order.partition_point(|&i| track.frames[i as usize].pts <= t).saturating_sub(1);
        match &mut self.mode {
            Mode::Intra { next } => *next = if past { self.order.len() } else { position },
            Mode::Avc(avc) => {
                if past {
                    avc.restart(avc.feed_end, i64::MIN);
                    avc.flushed = true;
                } else {
                    let target = self.order[position] as usize;
                    let keyframe = track.frames[..=target].iter().rposition(|f| f.sync).unwrap_or(0);
                    // H.264 has to decode every sample from the keyframe to the target. Up to one
                    // tick's work that is done here and the first picture is the target's; beyond
                    // it the first picture is the keyframe's and the player catches up over its
                    // next ticks, as it does with any decoder that seeks to a keyframe.
                    let skip_before = if target - keyframe <= DECODES_PER_TICK { track.frames[target].pts } else { track.shown_from };
                    avc.restart(keyframe, skip_before);
                }
            }
        }
        Ok(())
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn end(&self) -> Option<Duration> {
        Some(self.movie.track.time(self.movie.track.end)).filter(|d| !d.is_zero())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::frame::{FrameSpec, Tick};
    use crate::mp4::build::{Build, Edit, matrix};

    pub(super) const W: u16 = 64;
    pub(super) const H: u16 = 48;

    /// The raw clip's frame colours (RGB): frame `i` is `COLOURS[i]` over its top half, grey below.
    pub(super) const COLOURS: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];

    pub(super) fn raw_frames() -> Vec<Vec<u8>> {
        COLOURS.iter().map(|c| (0..H).flat_map(|y| if y < H / 2 { *c } else { [128; 3] }.repeat(usize::from(W))).collect()).collect()
    }

    fn raw_clip() -> Build {
        Build::new(b"raw ", W, H, raw_frames())
    }

    pub(super) fn tick(ms: u64) -> Tick {
        Tick { seq: 0, pts: Duration::from_millis(ms), wall: std::time::SystemTime::now() }
    }

    fn spec(w: u32, h: u32) -> FrameSpec {
        FrameSpec { width: w, height: h, fps: 10 }
    }

    /// Which colour a frame's top-left pixel is (BGRA), as an index into [`COLOURS`].
    fn which(px: [u8; 4]) -> Option<usize> {
        COLOURS.iter().position(|c| [c[2], c[1], c[0], 255] == px)
    }

    fn open_clip(b: &Build, name: &str) -> (crate::mp4::build::Clip, Result<Box<dyn Source>>) {
        let clip = b.write(name);
        let source = open(&clip.0);
        (clip, source)
    }

    fn play(source: &mut dyn Source, w: u32, h: u32, ms: u64) -> crate::frame::CameraFrame {
        source.frame(spec(w, h), tick(ms)).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn a_raw_movie_plays_at_its_own_rate_and_loops() {
        let (_clip, source) = open_clip(&raw_clip(), "raw-play");
        let mut source = source.unwrap_or_else(|e| panic!("{e}"));
        // 10 fps: each frame shows for 100 ms; four frames make a 400 ms pass.
        for (ms, want) in [(0, 0), (50, 0), (100, 1), (250, 2), (399, 3), (400, 0), (550, 1), (1_450, 2)] {
            let f = play(&mut *source, u32::from(W), u32::from(H), ms);
            assert_eq!(which(f.pixel(1, 1)), Some(want), "at {ms} ms");
            assert_eq!(
                f.pixel(1, u32::from(H) - 2),
                [128, 128, 128, 255],
                "the bottom half stays grey: nothing upside down, no swapped channels"
            );
        }
        // A request at another size fills the frame the way every source does.
        let f = play(&mut *source, 32, 24, 1_700);
        assert_eq!((f.width, f.height, which(f.pixel(1, 1))), (32, 24, Some(1)));
    }

    #[test]
    fn a_turned_track_plays_upright() {
        for turns in 0..4u8 {
            let mut b = raw_clip();
            b.matrix = matrix(turns, false);
            let (_clip, source) = open_clip(&b, "raw-turn");
            let mut source = source.unwrap_or_else(|e| panic!("{e}"));
            let (w, h) = if turns % 2 == 1 { (u32::from(H), u32::from(W)) } else { (u32::from(W), u32::from(H)) };
            let f = play(&mut *source, w, h, 0);
            let (top, bottom, left, right) = ([w / 2, 1], [w / 2, h - 2], [1, h / 2], [w - 2, h / 2]);
            let at = |p: [u32; 2]| f.pixel(p[0], p[1]);
            // The source is red over grey: after n clockwise turns red is at the top, right, bottom, left.
            let (red, grey) = match turns {
                0 => ([top], [bottom]),
                1 => ([right], [left]),
                2 => ([bottom], [top]),
                _ => ([left], [right]),
            };
            assert_eq!(at(red[0]), [0, 0, 255, 255], "{turns} turns: red side");
            assert_eq!(at(grey[0]), [128, 128, 128, 255], "{turns} turns: grey side");
        }
    }

    #[test]
    fn a_mirrored_track_plays_as_recorded() {
        // Red over the left half, grey over the right.
        let frame: Vec<u8> = (0..H).flat_map(|_| (0..W).flat_map(|x| if x < W / 2 { [255, 0, 0] } else { [128; 3] })).collect();
        for (turns, red_at) in [(0u8, "right"), (1, "bottom"), (2, "left"), (3, "top")] {
            let mut b = Build::new(b"raw ", W, H, vec![frame.clone()]);
            b.matrix = matrix(turns, true);
            let (_clip, source) = open_clip(&b, "raw-mirror");
            let mut source = source.unwrap_or_else(|e| panic!("{e}"));
            let (w, h) = if turns % 2 == 1 { (u32::from(H), u32::from(W)) } else { (u32::from(W), u32::from(H)) };
            let f = play(&mut *source, w, h, 0);
            let (red, grey) = match red_at {
                "right" => ([w - 2, h / 2], [1, h / 2]),
                "left" => ([1, h / 2], [w - 2, h / 2]),
                "bottom" => ([w / 2, h - 2], [w / 2, 1]),
                _ => ([w / 2, 1], [w / 2, h - 2]),
            };
            assert_eq!(f.pixel(red[0], red[1]), [0, 0, 255, 255], "{turns} turns, mirrored: red on the {red_at}");
            assert_eq!(f.pixel(grey[0], grey[1]), [128, 128, 128, 255], "{turns} turns, mirrored: grey opposite");
        }
    }

    #[test]
    fn an_edited_movie_plays_and_loops_only_its_edit() {
        // The raw clip's four frames, 100 ms each; the edit plays 200 ms from 100 ms: frames 1 and 2.
        let mut b = raw_clip();
        b.edits = Some(vec![Edit::new(200, 100)]);
        let (_clip, source) = open_clip(&b, "raw-edit");
        let mut source = source.unwrap_or_else(|e| panic!("{e}"));
        for (ms, want) in [(0, 1), (99, 1), (100, 2), (199, 2), (200, 1), (300, 2), (400, 1)] {
            assert_eq!(which(play(&mut *source, u32::from(W), u32::from(H), ms).pixel(1, 1)), Some(want), "at {ms} ms");
        }
        // Starting inside frame 0: it shows first, for what is left of it. (The pass then lasts
        // as the player measures every file's: the last frame shows for the gap before it.)
        let mut b = raw_clip();
        b.edits = Some(vec![Edit::new(200, 50)]);
        let (_clip, source) = open_clip(&b, "raw-edit-mid");
        let mut source = source.unwrap_or_else(|e| panic!("{e}"));
        for (ms, want) in [(0, 0), (49, 0), (50, 1), (149, 1), (150, 2)] {
            assert_eq!(which(play(&mut *source, u32::from(W), u32::from(H), ms).pixel(1, 1)), Some(want), "at {ms} ms");
        }
    }

    #[test]
    fn a_motion_jpeg_movie_decodes_each_frame() {
        let jpeg = crate::convert::tests::fixture_jpeg();
        let (_clip, source) = open_clip(&Build::new(b"jpeg", 16, 16, vec![jpeg.clone(), jpeg.clone(), jpeg]), "jpeg-play");
        let mut source = source.unwrap_or_else(|e| panic!("{e}"));
        let f = play(&mut *source, 16, 16, 150);
        let [b, g, r, a] = f.pixel(8, 8);
        assert!(r > 230 && g < 30 && b < 30 && a == 255, "red: {r},{g},{b}");
        // The track claims another size than its frames: refused at open, naming both.
        let (_clip, source) = open_clip(&Build::new(b"jpeg", 32, 32, vec![crate::convert::tests::fixture_jpeg()]), "jpeg-size");
        assert!(matches!(source.err(), Some(Error::Capture(m)) if m.contains("16x16") && m.contains("32x32")));
    }

    #[test]
    fn frames_that_do_not_match_their_track_are_refused() {
        let mut b = raw_clip();
        b.samples[0].pop();
        let (_clip, source) = open_clip(&b, "raw-short");
        assert!(matches!(source.err(), Some(Error::Capture(m)) if m.contains("uncompressed frame")));
        let (_clip, source) = open_clip(&Build::new(b"raw ", 0, 0, vec![vec![]]), "raw-empty");
        assert!(matches!(source.err(), Some(Error::Invalid(m)) if m.contains("no size")));
        let (_clip, source) = open_clip(&Build::new(b"raw ", 9000, 9000, vec![vec![0]]), "raw-huge");
        assert!(matches!(source.err(), Some(Error::Invalid(m)) if m.contains("9000x9000")));
    }

    #[test]
    fn unsupported_codecs_are_named_with_what_plays() {
        for (code, what) in [(b"hvc1", "HEVC"), (b"av01", "AV1"), (b"vp09", "VP9"), (b"ap4h", "ProRes"), (b"zzzz", "a codec (zzzz)")] {
            let (_clip, source) = open_clip(&Build::new(code, W, H, raw_frames()), "other-codec");
            let err = source.err();
            assert!(
                matches!(&err, Some(Error::Unsupported(m)) if m.starts_with("video:") && m.contains(what) && m.contains("Motion JPEG")),
                "{err:?}"
            );
        }
    }

    #[cfg(not(all(target_os = "linux", feature = "openh264")))]
    #[test]
    fn h264_without_the_decoder_says_how_to_get_it() {
        let mut b = Build::new(b"avc1", W, H, raw_frames());
        b.avcc = Some(avcc(&[0x67, 1], &[0x68, 2]));
        let (_clip, source) = open_clip(&b, "h264-off");
        assert!(matches!(source.err(), Some(Error::Unsupported(m)) if m.contains("openh264 feature") && m.contains("video:")));
    }

    /// `avcC` for one SPS and one PPS with 4-byte NAL lengths.
    fn avcc(sps: &[u8], pps: &[u8]) -> Vec<u8> {
        let mut v = vec![1, 66, 0xc0, 30, 0xff, 0xe1];
        v.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        v.extend_from_slice(sps);
        v.push(1);
        v.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        v.extend_from_slice(pps);
        v
    }

    /// One H.264 sample of one NAL unit whose second byte says which frame it is.
    fn nal(id: u8) -> Vec<u8> {
        vec![0, 0, 0, 2, 0x65, id]
    }

    /// What a fake decoder saw.
    #[derive(Default)]
    struct Seen {
        units: Vec<Vec<u8>>,
        resets: usize,
        flushes: usize,
    }

    /// A decoder that releases pictures in `display` order (frame ids), holding each back until
    /// `delay` further frames have been fed, as a decoder with a reorder buffer does.
    struct Fake {
        display: Vec<u8>,
        delay: usize,
        fed: Vec<u8>,
        out: usize,
        /// Frames with this id or more are released only by `flush`: a decoder that holds its
        /// last pictures back until the end of the stream.
        hold_from: u8,
        seen: Arc<Mutex<Seen>>,
    }

    impl Fake {
        fn picture(id: u8) -> Yuv {
            // 2x2 of luma `id` and neutral chroma, so the picture says which frame it is.
            Yuv { width: 2, height: 2, data: vec![id, id, id, id, 128, 128] }
        }
    }

    impl H264 for Fake {
        fn reset(&mut self) -> Result<()> {
            self.fed.clear();
            self.out = 0;
            self.seen.lock().map(|mut s| s.resets += 1).unwrap_or_default();
            Ok(())
        }

        fn decode(&mut self, annexb: &[u8]) -> Result<Option<Yuv>> {
            self.seen.lock().map(|mut s| s.units.push(annexb.to_vec())).unwrap_or_default();
            self.fed.push(*annexb.last().unwrap_or(&0));
            // The pictures still to come, from the first frame fed (a restart at a keyframe skips
            // the ones before it).
            let wanted: Vec<u8> = self.display.iter().copied().filter(|d| self.fed.contains(d) || *d >= self.fed[0]).collect();
            let released = self.fed.len().saturating_sub(self.delay);
            match wanted.get(self.out) {
                Some(&id) if self.out < released && self.fed.contains(&id) && id < self.hold_from => {
                    self.out += 1;
                    Ok(Some(Fake::picture(id)))
                }
                _ => Ok(None),
            }
        }

        fn flush(&mut self) -> Result<Vec<Yuv>> {
            self.seen.lock().map(|mut s| s.flushes += 1).unwrap_or_default();
            let wanted: Vec<u8> = self.display.iter().copied().filter(|d| self.fed.contains(d)).collect();
            let rest = wanted.get(self.out..).unwrap_or_default().iter().map(|&id| Fake::picture(id)).collect();
            self.out = wanted.len();
            Ok(rest)
        }
    }

    /// An H.264 movie of `n` frames, decoded in order 0, 1, 2, ... and shown in `display` order
    /// (each frame's own id), keyframes `sync`, played by a [`Fake`] holding pictures back `delay`.
    fn avc_movie(display: &[u8], delay: usize, sync: Option<Vec<u32>>) -> (crate::mp4::build::Clip, MovieDecoder, Arc<Mutex<Seen>>) {
        avc_movie_dropping(display, delay, sync, &[])
    }

    /// [`avc_movie`] with a decoder that keeps the pictures of frames `hold_from` and later until
    /// the stream is flushed.
    fn avc_movie_holding(
        display: &[u8],
        delay: usize,
        sync: Option<Vec<u32>>,
        hold_from: u8,
    ) -> (crate::mp4::build::Clip, MovieDecoder, Arc<Mutex<Seen>>) {
        avc_movie_with(display, delay, sync, &[], hold_from)
    }

    /// [`avc_movie`] with a decoder that never releases the pictures of the frames in `dropped`
    /// (an undecodable or concealed sample), which no later picture stands in for.
    fn avc_movie_dropping(
        display: &[u8],
        delay: usize,
        sync: Option<Vec<u32>>,
        dropped: &[u8],
    ) -> (crate::mp4::build::Clip, MovieDecoder, Arc<Mutex<Seen>>) {
        avc_movie_with(display, delay, sync, dropped, u8::MAX)
    }

    fn avc_movie_with(
        display: &[u8],
        delay: usize,
        sync: Option<Vec<u32>>,
        dropped: &[u8],
        hold_from: u8,
    ) -> (crate::mp4::build::Clip, MovieDecoder, Arc<Mutex<Seen>>) {
        let n = display.len() as u8;
        let mut b = Build::new(b"avc1", W, H, (0..n).map(nal).collect());
        b.avcc = Some(avcc(&[0x67, 1], &[0x68, 2]));
        b.sync = sync;
        // Presentation time of frame i: its position in `display`, one frame (100) later than its
        // decode time to keep every offset non-negative.
        b.composition =
            Some((0..n).map(|i| (display.iter().position(|&d| d == i).unwrap_or(0) as i32 - i32::from(i)) * 100 + 100).collect());
        let clip = b.write("avc-fake");
        let seen = Arc::new(Mutex::new(Seen::default()));
        let shown: Vec<u8> = display.iter().copied().filter(|d| !dropped.contains(d)).collect();
        let fake = Fake { display: shown, delay, fed: Vec::new(), out: 0, hold_from, seen: seen.clone() };
        let movie = Movie::open(&clip.0).unwrap_or_else(|e| panic!("{e}"));
        let decoder = MovieDecoder::new("video:test", movie, || Ok(Box::new(fake))).unwrap_or_else(|e| panic!("{e}"));
        (clip, decoder, seen)
    }

    /// The (time in ms, frame id) of the next `n` pictures.
    fn shown(d: &mut MovieDecoder, n: usize) -> Vec<(u128, u8)> {
        (0..n)
            .map_while(|_| d.next().unwrap_or_else(|e| panic!("{e}")))
            .map(|s| match s.data {
                Frame::I420(y) => (s.pts.as_millis(), y.data[0]),
                Frame::Encoded(_) => panic!("an H.264 movie gave an intra frame"),
            })
            .collect()
    }

    #[test]
    fn an_edit_list_starts_h264_at_the_keyframe_before_it_and_stops_feeding_after_it() {
        // Eight frames in order, keyframes 0 and 4 (1-based 1 and 5); the edit shows 2, 3 and 4.
        let mut b = Build::new(b"avc1", W, H, (0..8).map(nal).collect());
        b.avcc = Some(avcc(&[0x67, 1], &[0x68, 2]));
        b.sync = Some(vec![1, 5]);
        b.edits = Some(vec![Edit::new(300, 200)]);
        let clip = b.write("avc-edit");
        let seen = Arc::new(Mutex::new(Seen::default()));
        let fake = Fake { display: (0..8).collect(), delay: 0, fed: Vec::new(), out: 0, hold_from: u8::MAX, seen: seen.clone() };
        let movie = Movie::open(&clip.0).unwrap_or_else(|e| panic!("{e}"));
        let mut d = MovieDecoder::new("video:test", movie, || Ok(Box::new(fake))).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 10), [(0, 2), (100, 3), (200, 4)]);
        let fed: Vec<u8> = seen.lock().map(|s| s.units.iter().map(|u| *u.last().unwrap_or(&0)).collect()).unwrap_or_default();
        assert_eq!(fed, [0, 1, 2, 3, 4], "from the keyframe before the edit, and nothing after it");
        // A jump back to the start decodes from frame 0 again and shows frame 2 first.
        d.seek(Duration::ZERO).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 1), [(0, 2)]);
        // The interval is the edit's: three frames over 300 ms.
        assert_eq!(d.interval(), Duration::from_millis(100));
        assert_eq!(d.end(), Some(Duration::from_millis(300)));
    }

    #[test]
    fn pictures_come_out_in_display_order_and_are_stamped_by_the_earliest_waiting() {
        // I P B B P B B: decoded 0 1 2 3 4 5 6, shown 0 2 3 1 5 6 4.
        let display = [0, 2, 3, 1, 5, 6, 4];
        for delay in [0, 1, 2, 3] {
            let (_clip, mut d, _) = avc_movie(&display, delay, Some(vec![1]));
            let got = shown(&mut d, 20);
            let want: Vec<(u128, u8)> = display.iter().enumerate().map(|(i, &id)| (i as u128 * 100, id)).collect();
            assert_eq!(got, want, "a decoder holding {delay} back");
            assert!(d.next().unwrap_or_default().is_none(), "the end stays the end");
        }
    }

    #[test]
    fn a_stream_the_decoder_cannot_read_fails_in_one_call_not_after_the_whole_file() {
        // A decoder that never releases a picture, over a file of 1000 frames.
        let mut b = Build::new(b"avc1", W, H, (0..1000u32).map(|i| nal(i as u8)).collect());
        b.avcc = Some(avcc(&[0x67, 1], &[0x68, 2]));
        let clip = b.write("avc-silent");
        let seen = Arc::new(Mutex::new(Seen::default()));
        let fake = Fake { display: Vec::new(), delay: 0, fed: Vec::new(), out: 0, hold_from: u8::MAX, seen: seen.clone() };
        let movie = Movie::open(&clip.0).unwrap_or_else(|e| panic!("{e}"));
        let mut d = MovieDecoder::new("video:test", movie, || Ok(Box::new(fake))).unwrap_or_else(|e| panic!("{e}"));
        let err = d.next().err();
        assert!(matches!(&err, Some(Error::Capture(m)) if m.contains("isn't decodable")), "{err:?}");
        let fed = seen.lock().map(|s| s.units.len()).unwrap_or(0);
        assert_eq!(fed, MAX_SILENT + 1, "fed {fed} of 1000 frames");
    }

    #[test]
    fn a_dropped_picture_does_not_skew_the_times_of_the_ones_after_it() {
        // Frame 1 is never released. Without reordering each picture is its own sample's, so the
        // pictures after the gap keep their times.
        let (_clip, mut d, _) = avc_movie_dropping(&[0, 1, 2, 3, 4], 0, Some(vec![1]), &[1]);
        assert_eq!(shown(&mut d, 10), [(0, 0), (200, 2), (300, 3), (400, 4)]);
    }

    #[test]
    fn a_seek_resets_the_decoder_only_when_something_is_decoded() {
        let (_clip, mut d, seen) = avc_movie(&[0, 1, 2, 3], 0, Some(vec![1]));
        let resets = || seen.lock().map(|s| s.resets).unwrap_or(0);
        d.seek(Duration::from_millis(900)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((shown(&mut d, 1), resets()), (vec![], 0), "past the end: nothing to decode, nothing to reset");
        d.seek(Duration::from_millis(100)).unwrap_or_else(|e| panic!("{e}"));
        d.seek(Duration::from_millis(200)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(resets(), 0, "two seeks in a row");
        assert_eq!(shown(&mut d, 1), [(200, 2)]);
        assert_eq!(resets(), 1, "one reset for both");
    }

    #[test]
    fn no_reordering_means_pictures_come_out_as_fed() {
        let (_clip, mut d, seen) = avc_movie(&[0, 1, 2, 3], 0, Some(vec![1]));
        assert_eq!(shown(&mut d, 10), [(0, 0), (100, 1), (200, 2), (300, 3)]);
        assert_eq!(seen.lock().map(|s| s.flushes).unwrap_or(0), 1, "flushed once, at the end of the file");
    }

    #[test]
    fn pictures_a_decoder_holds_back_to_the_end_are_flushed_with_their_own_times() {
        // No reordering, and a decoder that keeps the last two pictures until the stream ends:
        // they are the last two samples fed, and neither is dropped for want of a time.
        let (_clip, mut d, seen) = avc_movie_holding(&[0, 1, 2, 3, 4], 0, Some(vec![1]), 3);
        assert_eq!(shown(&mut d, 10), [(0, 0), (100, 1), (200, 2), (300, 3), (400, 4)]);
        assert_eq!(seen.lock().map(|s| s.flushes).unwrap_or(0), 1);
        // And with a decoder that releases nothing before the flush: the whole clip comes out of it.
        let (_clip, mut d, _) = avc_movie_holding(&[0, 1, 2], 0, Some(vec![1]), 0);
        assert_eq!(shown(&mut d, 10), [(0, 0), (100, 1), (200, 2)]);
    }

    #[test]
    fn flushed_pictures_before_a_seeks_time_are_still_dropped() {
        // Keyframes at 0 and 3; the last two pictures are held to the flush. Seeking to 400 ms
        // (frame 4) shows frame 4 first, then 5: nothing before it from the flushed tail.
        let (_clip, mut d, _) = avc_movie_holding(&[0, 1, 2, 3, 4, 5], 0, Some(vec![1, 4]), 4);
        d.seek(Duration::from_millis(400)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 10), [(400, 4), (500, 5)]);
    }

    #[test]
    fn a_long_seek_starts_at_the_keyframe_instead_of_decoding_up_to_its_time() {
        // 200 frames, one keyframe at frame 0 and another at frame 100; the target is frame 190.
        let display: Vec<u8> = (0..200).collect();
        let target = Duration::from_millis(190 * 100);
        // 90 frames after its keyframe, within one tick's work: the first picture is the target's.
        let (_clip, mut d, seen) = avc_movie(&display, 0, Some(vec![1, 101]));
        d.seek(target).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 1), [(19_000, 190)]);
        assert_eq!(seen.lock().map(|s| s.units.len()).unwrap_or(0), 91);
        // 190 frames after its keyframe, more than a tick decodes: the first picture is the
        // keyframe's and one sample has been decoded; playback decodes the frames after it as the
        // file's time reaches them, as it does after the keyframe-first seek of any decoder.
        const { assert!(190 > crate::video::DECODES_PER_TICK) };
        let (_clip, mut d, seen) = avc_movie(&display, 0, Some(vec![1]));
        d.seek(target).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 3), [(0, 0), (100, 1), (200, 2)]);
        assert_eq!(seen.lock().map(|s| s.units.len()).unwrap_or(0), 3);
    }

    #[test]
    fn the_player_spreads_a_long_jump_over_its_ticks() {
        let display: Vec<u8> = (0..200).collect();
        let (_clip, d, seen) = avc_movie(&display, 0, Some(vec![1]));
        let mut player = Player::new("video:test".into(), d).unwrap_or_else(|e| panic!("{e}"));
        let decoded = || seen.lock().map(|s| s.units.len()).unwrap_or(0);
        let before = decoded();
        // 19 s in, from the first frame: one tick decodes no more than its budget, not the 190
        // frames between the keyframe and the target.
        play(&mut player, 2, 2, 19_000);
        let first = decoded() - before;
        assert!(first <= DECODES_PER_TICK + 3, "{first} frames decoded in one tick");
        play(&mut player, 2, 2, 19_000);
        assert!(decoded() > 190, "the next tick catches up: {} decoded", decoded());
    }

    #[test]
    fn the_parameter_sets_lead_the_first_unit_after_each_start_only() {
        let (_clip, mut d, seen) = avc_movie(&[0, 1, 2, 3], 0, Some(vec![1, 3]));
        shown(&mut d, 2);
        let start = [0, 0, 0, 1];
        let first = [&start[..], &[0x67, 1], &start, &[0x68, 2], &start, &[0x65, 0]].concat();
        let second = [&start[..], &[0x65, 1]].concat();
        assert_eq!(seen.lock().map(|s| s.units.clone()).unwrap_or_default()[..2], [first.clone(), second]);
        // After a seek the decoder starts over, with the sets in front again.
        d.seek(Duration::from_millis(250)).unwrap_or_else(|e| panic!("{e}"));
        shown(&mut d, 1);
        let units = seen.lock().map(|s| s.units.clone()).unwrap_or_default();
        assert_eq!(units[2][..4], start);
        assert_eq!(units[2][4..6], [0x67, 1], "the parameter sets again");
    }

    #[test]
    fn a_seek_starts_at_the_keyframe_and_the_first_picture_is_the_one_showing() {
        // Keyframes at frames 0 and 4; IPBB pairs shown 0 2 3 1 | 4 6 7 5.
        let display = [0, 2, 3, 1, 4, 6, 7, 5];
        let (_clip, mut d, seen) = avc_movie(&display, 1, Some(vec![1, 5]));
        // 650 ms is display slot 6 (id 7), decoded in the second group: decoding restarts at frame 4.
        d.seek(Duration::from_millis(650)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(seen.lock().map(|s| s.resets).unwrap_or(0), 0, "the decoder is reset when something is decoded");
        assert_eq!(shown(&mut d, 5), [(600, 7), (700, 5)].map(|(t, id)| (t, id)), "the picture showing at 650, then the one after");
        assert_eq!(seen.lock().map(|s| s.resets).unwrap_or(0), 1);
        let first_unit = seen.lock().map(|s| s.units[0].clone()).unwrap_or_default();
        assert_eq!(first_unit.last(), Some(&4), "the first frame fed after the seek is the keyframe");
        // Back to the start.
        d.seek(Duration::ZERO).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 2), [(0, 0), (100, 2)]);
        // Before the first frame: the first frame.
        d.seek(Duration::from_millis(0)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 1), [(0, 0)]);
    }

    #[test]
    fn a_seek_past_the_last_frame_finds_nothing_and_inside_the_last_frame_finds_it() {
        let (_clip, mut d, _) = avc_movie(&[0, 1, 2, 3], 0, Some(vec![1]));
        d.seek(Duration::from_millis(390)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 2), [(300, 3)], "within the last frame's time");
        d.seek(Duration::from_millis(900)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 2), [], "in the gap after the track");
        d.seek(Duration::ZERO).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(shown(&mut d, 1), [(0, 0)], "and a seek back works again");
    }

    #[test]
    fn intra_movies_seek_by_position() {
        let clip = raw_clip().write("raw-seek");
        let movie = Movie::open(&clip.0).unwrap_or_else(|e| panic!("{e}"));
        let mut d = MovieDecoder::new("video:test", movie, || Err(Error::Unsupported("no".into()))).unwrap_or_else(|e| panic!("{e}"));
        let times = |d: &mut MovieDecoder| (0..6).map_while(|_| d.next().unwrap_or(None)).map(|s| s.pts.as_millis()).collect::<Vec<_>>();
        assert_eq!(times(&mut d), [0, 100, 200, 300]);
        d.seek(Duration::from_millis(250)).unwrap_or_default();
        assert_eq!(times(&mut d), [200, 300]);
        d.seek(Duration::from_millis(1_000)).unwrap_or_default();
        assert_eq!(times(&mut d), []);
        assert_eq!((d.interval(), d.end()), (Duration::from_millis(100), Some(Duration::from_millis(400))));
    }

    #[test]
    fn annexb_converts_every_length_size_and_refuses_overruns() {
        let sample = [0, 3, 0x65, 1, 2, 0, 1, 0x41];
        assert_eq!(annexb(&sample, 2, &[]).unwrap_or_default(), [0, 0, 0, 1, 0x65, 1, 2, 0, 0, 0, 1, 0x41]);
        assert_eq!(annexb(&[3, 0x65, 1, 2], 1, &[&[0x67]]).unwrap_or_default(), [0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x65, 1, 2]);
        assert!(annexb(&[0, 9, 1], 2, &[]).is_err(), "a NAL unit longer than the frame");
        assert!(annexb(&[0xff, 0xff, 0xff, 0xff, 1], 4, &[]).is_err(), "a length that would overflow a 32-bit index");
        assert_eq!(annexb(&[0, 0, 0, 1, 0x65], 2, &[]).unwrap_or_default(), [0, 0, 0, 1, 0x65], "an empty NAL unit is skipped");
        assert!(annexb(&[0, 0, 1], 4, &[]).is_err(), "a length prefix cut short");
        assert_eq!(annexb(&[], 4, &[]).unwrap_or_default(), Vec::<u8>::new());
    }
}

/// `fixtures/clip-x264-64x48.mp4`, made by ffmpeg's libx264 (README beside it): the same eight
/// frames as the OpenH264 clip, in Main profile with B-frames, so frames are stored out of order
/// and the container carries an edit list. A different encoder and muxer than the one that made
/// the other fixture, read with no decoder at all.
#[cfg(test)]
mod x264 {
    use super::*;

    pub(super) fn fixture() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/clip-x264-64x48.mp4")
    }

    #[test]
    fn the_x264_clip_demuxes_with_its_frames_in_presentation_order() {
        let movie = Movie::open(&fixture()).unwrap_or_else(|e| panic!("{e}"));
        let t = &movie.track;
        assert_eq!((t.width, t.height, t.frames.len(), t.time(t.end)), (64, 48, 8, Duration::from_millis(800)));
        assert!(t.reorders, "B-frames: decoding order isn't presentation order");
        assert!(matches!(t.codec, Codec::Avc(_)));
        let sync: Vec<usize> = (0..8).filter(|&i| t.frames[i].sync).collect();
        assert_eq!(sync, [0, 4]);
        // Every slot of the 100 ms grid is taken once.
        let times: Vec<i64> = t.frames.iter().map(|f| t.time(f.pts).as_millis() as i64).collect();
        let mut sorted = times.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, [0, 100, 200, 300, 400, 500, 600, 700], "{times:?}");
        assert_ne!(times, sorted, "stored out of order");
    }
}

/// H.264 through OpenH264, on a clip it encoded: `fixtures/clip-64x48.mp4`, eight frames at 10 fps,
/// the colours of the raw clip's four frames twice over (red, green, blue, white, each over a grey
/// bottom half) with a keyframe at frames 0 and 4. `write_the_h264_fixture` makes it again.
#[cfg(all(test, target_os = "linux", feature = "openh264"))]
mod h264 {
    use std::path::PathBuf;

    use openh264::OpenH264API;
    use openh264::encoder::{Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode};
    use openh264::formats::{RgbSliceU8, YUVBuffer};

    use super::tests::{COLOURS, H, W, raw_frames};
    use super::*;
    use crate::frame::FrameSpec;
    use crate::mp4::build::{Build, matrix};

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/clip-64x48.mp4")
    }

    /// The NAL units of an Annex B stream, without their start codes.
    fn nal_units(stream: &[u8]) -> Vec<&[u8]> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= stream.len() {
            if stream[i..i + 3] == [0, 0, 1] {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        starts
            .iter()
            .enumerate()
            .map(|(n, &s)| {
                let end = starts.get(n + 1).map_or(stream.len(), |&next| next - 3);
                // A four-byte start code leaves a zero on the previous unit.
                let mut unit = &stream[s..end];
                while unit.last() == Some(&0) {
                    unit = &unit[..unit.len() - 1];
                }
                unit
            })
            .collect()
    }

    /// Run by hand to make the fixture again:
    /// `cargo test -p simee-camera --features openh264 write_the_h264_fixture -- --ignored`
    #[test]
    #[ignore = "writes fixtures/clip-64x48.mp4"]
    fn write_the_h264_fixture() {
        let config = EncoderConfig::new()
            .max_frame_rate(FrameRate::from_hz(10.0))
            .skip_frames(false)
            .rate_control_mode(RateControlMode::Off)
            .intra_frame_period(IntraFramePeriod::from_num_frames(4));
        let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config).unwrap_or_else(|e| panic!("{e}"));
        let (mut samples, mut sets) = (Vec::new(), (Vec::new(), Vec::new()));
        for i in 0..8 {
            let rgb: Vec<u8> = raw_frames()[i % COLOURS.len()].clone();
            let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (usize::from(W), usize::from(H))));
            let stream = encoder.encode(&yuv).unwrap_or_else(|e| panic!("{e}")).to_vec();
            let mut sample = Vec::new();
            for unit in nal_units(&stream) {
                match unit[0] & 0x1f {
                    7 => sets.0 = unit.to_vec(),
                    8 => sets.1 = unit.to_vec(),
                    _ => {
                        sample.extend_from_slice(&(unit.len() as u32).to_be_bytes());
                        sample.extend_from_slice(unit);
                    }
                }
            }
            samples.push(sample);
        }
        let mut avcc = vec![1, sets.0[1], sets.0[2], sets.0[3], 0xff, 0xe1];
        avcc.extend_from_slice(&(sets.0.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&sets.0);
        avcc.push(1);
        avcc.extend_from_slice(&(sets.1.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&sets.1);
        let mut b = Build::new(b"avc1", W, H, samples);
        b.avcc = Some(avcc);
        b.sync = Some(vec![1, 5]);
        std::fs::write(fixture(), b.bytes()).unwrap_or_else(|e| panic!("{e}"));
    }

    /// How far a decoded channel may be from the colour written: H.264 is lossy, and flat colour
    /// blocks come back within a few levels (the limit is far under the distance between colours).
    const LOSSY: u8 = 24;

    /// Which colour a BGRA pixel is, if any within [`LOSSY`].
    fn which(px: [u8; 4]) -> Option<usize> {
        COLOURS.iter().position(|c| [c[2], c[1], c[0]].iter().zip(px).all(|(&a, b)| a.abs_diff(b) <= LOSSY))
    }

    fn h264_decoder() -> MovieDecoder {
        decoder_of(&fixture())
    }

    fn decoder_of(path: &std::path::Path) -> MovieDecoder {
        let movie = Movie::open(path).unwrap_or_else(|e| panic!("{e}"));
        MovieDecoder::new("video:fixture", movie, super::h264_decoder).unwrap_or_else(|e| panic!("{e}"))
    }

    fn picture(d: &mut MovieDecoder) -> Option<(u128, Vec<u8>, u32)> {
        let s = d.next().unwrap_or_else(|e| panic!("{e}"))?;
        let bgra = d.pixels(&s).unwrap_or_else(|e| panic!("{e}"));
        Some((s.pts.as_millis(), bgra, s.width))
    }

    #[test]
    fn the_fixture_is_the_clip_it_says() {
        let movie = Movie::open(&fixture()).unwrap_or_else(|e| panic!("{e}"));
        let t = &movie.track;
        assert_eq!((t.width, t.height, t.frames.len(), t.end), (u32::from(W), u32::from(H), 8, 800));
        assert_eq!(t.frames.iter().map(|f| f.sync).collect::<Vec<_>>(), [true, false, false, false, true, false, false, false]);
        assert!(matches!(t.codec, Codec::Avc(_)));
    }

    #[test]
    fn openh264_decodes_the_fixture_in_order_and_upright() {
        let mut d = h264_decoder();
        for i in 0..8 {
            let (ms, bgra, width) = picture(&mut d).unwrap_or_else(|| panic!("frame {i} is missing"));
            assert_eq!((ms, width), (i as u128 * 100, u32::from(W)));
            let at = |x: usize, y: usize| <[u8; 4]>::try_from(&bgra[(y * usize::from(W) + x) * 4..][..4]).unwrap_or_default();
            assert_eq!(which(at(8, 8)), Some(i % 4), "frame {i}'s top half");
            let grey = at(8, usize::from(H) - 8);
            assert!(grey[..3].iter().all(|&c| c.abs_diff(128) <= LOSSY), "frame {i}'s bottom half is grey: {grey:?}");
        }
        assert!(picture(&mut d).is_none(), "eight frames");
    }

    /// The x264 clip (B-frames, an edit list) through OpenH264: all eight frames, none lost to the
    /// decoder's reorder buffer at the end of the file, each the colour written, at its time.
    #[test]
    fn openh264_decodes_a_clip_another_encoder_made_with_every_frame_in_order() {
        let mut d = decoder_of(&super::x264::fixture());
        for i in 0..8 {
            let (ms, bgra, width) = picture(&mut d).unwrap_or_else(|| panic!("frame {i} is missing"));
            assert_eq!((ms, width), (i as u128 * 100, u32::from(W)));
            let at = |x: usize, y: usize| <[u8; 4]>::try_from(&bgra[(y * usize::from(W) + x) * 4..][..4]).unwrap_or_default();
            assert_eq!(which(at(8, 8)), Some(i % 4), "frame {i}'s top half");
            let grey = at(8, usize::from(H) - 8);
            assert!(grey[..3].iter().all(|&c| c.abs_diff(128) <= LOSSY), "frame {i}'s bottom half is grey: {grey:?}");
        }
        assert!(picture(&mut d).is_none(), "eight frames");
        // A seek into the second group starts at its keyframe and shows the frame due.
        d.seek(Duration::from_millis(650)).unwrap_or_else(|e| panic!("{e}"));
        let (ms, bgra, _) = picture(&mut d).unwrap_or_else(|| panic!("no frame after the seek"));
        assert_eq!(ms, 600);
        assert_eq!(which(<[u8; 4]>::try_from(&bgra[(8 * usize::from(W) + 8) * 4..][..4]).unwrap_or_default()), Some(2));
        assert_eq!(picture(&mut d).map(|p| p.0), Some(700));
        assert!(picture(&mut d).is_none());
    }

    #[test]
    fn openh264_seeks_to_the_keyframe_and_shows_the_frame_due() {
        let mut d = h264_decoder();
        // 650 ms is frame 6, in the second group (keyframe at frame 4): frames 4 and 5 are
        // decoded and dropped.
        d.seek(Duration::from_millis(650)).unwrap_or_else(|e| panic!("{e}"));
        let (ms, bgra, _) = picture(&mut d).unwrap_or_else(|| panic!("no frame after the seek"));
        assert_eq!(ms, 600);
        assert_eq!(which(<[u8; 4]>::try_from(&bgra[(8 * usize::from(W) + 8) * 4..][..4]).unwrap_or_default()), Some(2));
        assert_eq!(picture(&mut d).map(|p| p.0), Some(700));
        d.seek(Duration::ZERO).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(picture(&mut d).map(|p| p.0), Some(0), "and back to the start");
        d.seek(Duration::from_millis(5_000)).unwrap_or_else(|e| panic!("{e}"));
        assert!(picture(&mut d).is_none());
    }

    #[test]
    fn the_player_loops_an_h264_movie_and_turns_it_upright() {
        let mut bytes = std::fs::read(fixture()).unwrap_or_default();
        let at = bytes.windows(4).position(|w| w == b"tkhd").expect("tkhd") + 4 + 40;
        let turned: Vec<u8> = matrix(1, false).iter().flat_map(|v| v.to_be_bytes()).collect();
        bytes[at..at + 36].copy_from_slice(&turned);
        let clip = Build::new(b"raw ", 1, 1, Vec::new()).write("h264-turned");
        std::fs::write(&clip.0, &bytes).unwrap_or_default();
        let mut source = open(&clip.0).unwrap_or_else(|e| panic!("{e}"));
        let (w, h) = (u32::from(H), u32::from(W));
        // Two passes of 800 ms; the third frame of each is blue over its right half (a quarter turn).
        for (ms, want) in [(0, 0), (250, 2), (800, 0), (1_050, 2), (1_700, 1)] {
            let f = source.frame(FrameSpec { width: w, height: h, fps: 10 }, super::tests::tick(ms)).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(which(f.pixel(w - 8, h / 2)), Some(want), "at {ms} ms, the top half is now the right half");
            assert!(f.pixel(8, h / 2)[..3].iter().all(|&c| c.abs_diff(128) <= LOSSY), "at {ms} ms, the left half is grey");
        }
    }
}
