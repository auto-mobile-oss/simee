//! The player's persistent decoder (#1054, docs/design/record-playback.md "The player"): a
//! recording's frames, one at a time, into a decoder that stays open between calls, so a step
//! forward decodes one frame and a seek into another GOP decodes from its keyframe, with no
//! process started and no file re-read per frame (as `recording_frame` does per call).
//!
//! [`RecordingDecoder`] reads each frame's bytes where the frame index (`sim_recording::playback`) says
//! they are (an H.264 sample of a segment, as Annex B with the SPS and PPS before a keyframe; a
//! WebM block's VP9 frame) and hands them to a [`Codec`]:
//!
//! - [`FfmpegPipe`]: the host's ffmpeg, kept running, reading IVF (`sim_core::ivf`) on its stdin
//!   and writing RGBA on its stdout. IVF frames each unit, so ffmpeg decodes it as soon as it is
//!   written (a raw Annex B stream waits for the next frame's start code: one frame behind). A
//!   unit's IVF time says whether its picture is wanted: a seek decodes from the keyframe but
//!   converts only the last few frames ([`SHOWN_BEFORE`]), half the cost of each one dropped; and
//!   the probing and threading options keep it from holding frames back ([`pipe_args`]). Measured
//!   on ffmpeg 4.4 and 7.0: about 95 ms to the first frame, then a fraction of a millisecond per
//!   small frame.
//! - OpenH264 in a Linux or Windows build with `--features openh264`, for H.264 (the WebM still needs ffmpeg).
//!
//! VideoToolbox's decoder (`sim_encode::Decoder` on macOS) reports a picture's size, not its
//! pixels, so macOS decodes through ffmpeg too until it does.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sim_core::color::Color;
use sim_core::ffmpeg;
use sim_core::frame::Frame;
use sim_core::ivf::{self, Fourcc};
use sim_recording::fmp4_read::{self, Init};
use sim_recording::playback::{self, FrameIndex, Loc};
use sim_recording::recording::{Manifest, Video};
use sim_recording::webm::{self, VideoBlock};

use super::frame::{check_frame_size, ffmpeg_path, passthrough, webm_clock};
use super::read::inside;

/// What a codec decodes: the codec, the picture's size and its colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoStream {
    pub fourcc: Fourcc,
    pub width: u32,
    pub height: u32,
    /// How the samples are read, whatever the stream itself says ([`sim_core::color::Color::SCREEN`] for a
    /// recording that doesn't).
    pub color: Color,
}

/// A decoder that keeps its state between units, fed in decode order.
pub trait Codec: Send {
    /// Readies the codec for `stream`. One already decoding the same stream carries on (a
    /// keyframe needs no restart); another starts over.
    fn start(&mut self, stream: VideoStream) -> Result<(), String>;
    /// Sends one unit (an access unit, a VP9 frame). With `show` its picture comes back from
    /// [`Codec::receive`]; without, the unit is decoded (the units after it need it) and its
    /// picture dropped before it is converted to RGBA.
    fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String>;
    /// The picture of the next unit sent with `show`, in order.
    fn receive(&mut self) -> Result<Frame, String>;
    /// Forgets the stream after a failure: the next [`Codec::start`] starts over.
    fn stop(&mut self);
}

/// The codec this host has for `fourcc`: OpenH264 for H.264 where it is compiled in, else the
/// host's ffmpeg.
pub fn host_codec() -> Box<dyn Codec> {
    Box::new(Host::default())
}

#[derive(Default)]
struct Host {
    pipe: FfmpegPipe,
    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    openh264: Option<OpenH264>,
    /// Whether the stream started goes to OpenH264.
    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    native: bool,
}

impl Codec for Host {
    fn start(&mut self, stream: VideoStream) -> Result<(), String> {
        #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
        {
            self.native = stream.fourcc == Fourcc::H264;
            if self.native {
                self.pipe.stop();
                return self.openh264.get_or_insert_with(OpenH264::default).start(stream);
            }
        }
        self.pipe.start(stream)
    }

    fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
        #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
        if self.native {
            return self.openh264.get_or_insert_with(OpenH264::default).send(unit, show);
        }
        self.pipe.send(unit, show)
    }

    fn receive(&mut self) -> Result<Frame, String> {
        #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
        if self.native {
            return self.openh264.get_or_insert_with(OpenH264::default).receive();
        }
        self.pipe.receive()
    }

    fn stop(&mut self) {
        #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
        if let Some(o) = &mut self.openh264 {
            o.stop();
        }
        self.pipe.stop();
    }
}

/// OpenH264's decoder, kept between access units.
#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
#[derive(Default)]
struct OpenH264 {
    decoder: Option<(VideoStream, sim_encode::Decoder)>,
    shown: std::collections::VecDeque<Frame>,
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
impl Codec for OpenH264 {
    fn start(&mut self, stream: VideoStream) -> Result<(), String> {
        if self.decoder.as_ref().is_none_or(|(s, _)| *s != stream) {
            let d = sim_encode::Decoder::new().map_err(|e| format!("unsupported: the H.264 decoder: {e}"))?;
            self.decoder = Some((stream, d));
        }
        Ok(())
    }

    fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
        let (stream, d) = self.decoder.as_mut().ok_or("the decoder isn't started")?;
        let p = d.decode_planes(unit).map_err(|e| e.to_string())?;
        if show {
            check_frame_size(p.width, p.height)?;
            let frame = sim_core::frame::from_i420(stream.color.matrix, p.width, p.height, &p.y, &p.u, &p.v)
                .ok_or("the decoder's planes are shorter than its picture")?;
            self.shown.push_back(frame);
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Frame, String> {
        self.shown.pop_front().ok_or_else(|| "no picture was asked for".into())
    }

    fn stop(&mut self) {
        self.decoder = None;
        self.shown.clear();
    }
}

// ----- the ffmpeg pipe ------------------------------------------------------------------------

/// How long ffmpeg may take for its first picture (it starts and probes first), and for each one
/// after, plus [`PER_DROPPED`] for each unit decoded and dropped before it.
const FIRST_FRAME: Duration = Duration::from_secs(10);
const NEXT_FRAME: Duration = Duration::from_secs(5);
const PER_DROPPED: Duration = Duration::from_millis(100);
/// How much of ffmpeg's log is kept for an error.
const LOG_BYTES: usize = 4096;

/// The host's ffmpeg decoding one stream for as long as it lasts: IVF in, RGBA out.
pub struct FfmpegPipe {
    status: fn() -> ffmpeg::Status,
    running: Option<Running>,
    first_frame: Duration,
    next_frame: Duration,
}

impl Default for FfmpegPipe {
    fn default() -> FfmpegPipe {
        FfmpegPipe { status: ffmpeg::status, running: None, first_frame: FIRST_FRAME, next_frame: NEXT_FRAME }
    }
}

struct Running {
    stream: VideoStream,
    child: Child,
    stdin: ChildStdin,
    /// Each picture as ffmpeg wrote it, read on a thread of its own so ffmpeg never waits on its
    /// stdout while this side writes its stdin.
    pictures: Receiver<Vec<u8>>,
    log: Arc<Mutex<String>>,
    /// Pictures received so far: the first may take longer.
    got: u64,
    /// Units sent so far: unit `n`'s time in the IVF stream is `2n`, plus one when it is shown.
    sent: u64,
    /// Units sent without `show` since the last picture: time ffmpeg spends before the next.
    dropped: u32,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// ffmpeg's arguments: read IVF from stdin without buffering frames to probe it (`-probesize`,
/// `-analyzeduration`, `-fpsprobesize`), decode with no frame delay (`-flags low_delay`, one
/// decoder thread), keep the units' own times (`-copyts`) and drop the pictures whose time is
/// even before they are converted (`select`), and write each picture as RGBA, read by the `color` the
/// recording says and not by a guess, as it comes (no
/// frame repeated or dropped to fill a rate). The output's `-threads 1` matters too: the rawvideo
/// encoder is frame-threaded in newer ffmpeg (7.0 measured), which holds each picture back until
/// the next one arrives.
pub(super) fn pipe_args(version: &str, color: Color) -> Vec<String> {
    let filter = format!("select='mod(pts,2)',{}", color.ffmpeg_to_rgba());
    let mut args = vec!["-hide_banner", "-nostats", "-loglevel", "error"];
    args.extend(["-probesize", "32", "-analyzeduration", "0", "-fpsprobesize", "0", "-flags", "low_delay", "-threads", "1"]);
    args.extend(["-copyts", "-f", "ivf", "-i", "pipe:0", "-an", "-vf", &filter]);
    args.extend(passthrough(version));
    args.extend(["-threads", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]);
    args.into_iter().map(String::from).collect()
}

impl FfmpegPipe {
    /// A pipe through the ffmpeg `status` finds, waiting `first_frame` for the first picture and
    /// `next_frame` for each after (tests shorten them).
    pub fn with(status: fn() -> ffmpeg::Status, first_frame: Duration, next_frame: Duration) -> FfmpegPipe {
        FfmpegPipe { status, running: None, first_frame, next_frame }
    }

    fn spawn(&self, stream: VideoStream) -> Result<Running, String> {
        let size = check_frame_size(stream.width, stream.height)?;
        let status = (self.status)();
        let (path, version) =
            ffmpeg_path(&status).map_err(|e| e.replace("this build has no H.264 decoder and ", "playback needs ffmpeg and "))?;
        let mut child = Command::new(path)
            .args(pipe_args(version, stream.color))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ffmpeg: {e}"))?;
        let (mut stdin, stdout, stderr) = match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
            (Some(i), Some(o), Some(e)) => (i, o, e),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("ffmpeg's pipes".into());
            }
        };
        let (tx, pictures) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("simee-player-ffmpeg".into())
            .spawn(move || {
                let mut out = BufReader::with_capacity(1 << 20, stdout);
                loop {
                    let mut picture = vec![0u8; size];
                    if out.read_exact(&mut picture).is_err() || tx.send(picture).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| format!("ffmpeg's reader: {e}"))?;
        let log = Arc::new(Mutex::new(String::new()));
        let kept = log.clone();
        std::thread::Builder::new()
            .name("simee-player-ffmpeg-log".into())
            .spawn(move || {
                let mut err = BufReader::new(stderr);
                let mut chunk = [0u8; 1024];
                while let Ok(n @ 1..) = err.read(&mut chunk) {
                    let mut log = kept.lock().unwrap_or_else(|p| p.into_inner());
                    log.push_str(&String::from_utf8_lossy(&chunk[..n]));
                    if log.len() > LOG_BYTES {
                        let cut = log.ceil_char_boundary(log.len() - LOG_BYTES);
                        log.drain(..cut);
                    }
                }
            })
            .map_err(|e| format!("ffmpeg's log: {e}"))?;
        stdin.write_all(&ivf::header(stream.fourcc, stream.width, stream.height)).map_err(|e| format!("writing to ffmpeg: {e}"))?;
        Ok(Running { stream, child, stdin, pictures, log, got: 0, sent: 0, dropped: 0 })
    }
}

impl Running {
    /// What ffmpeg last said, for an error.
    fn said(&self) -> String {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        log.lines().rev().find(|l| !l.trim().is_empty()).map_or_else(String::new, |l| format!(": {}", l.trim()))
    }
}

impl Codec for FfmpegPipe {
    fn start(&mut self, stream: VideoStream) -> Result<(), String> {
        if self.running.as_ref().is_none_or(|r| r.stream != stream) {
            self.running = None;
            self.running = Some(self.spawn(stream)?);
        }
        Ok(())
    }

    fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
        let r = self.running.as_mut().ok_or("the decoder isn't started")?;
        let header = ivf::frame_header(unit.len(), 2 * r.sent + u64::from(show)).ok_or("a frame over 4 GiB")?;
        r.sent += 1;
        if !show {
            r.dropped += 1;
        }
        let wrote = r.stdin.write_all(&header).and_then(|()| r.stdin.write_all(unit)).and_then(|()| r.stdin.flush());
        if let Err(e) = wrote {
            let error = format!("ffmpeg stopped reading ({e}){}", r.said());
            self.running = None;
            return Err(error);
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Frame, String> {
        let r = self.running.as_mut().ok_or("the decoder isn't started")?;
        let wait = if r.got == 0 { self.first_frame } else { self.next_frame } + PER_DROPPED * r.dropped;
        let picture = match r.pictures.recv_timeout(wait) {
            Ok(p) => Ok(p),
            Err(RecvTimeoutError::Timeout) => Err(format!("ffmpeg gave no picture in {} s{}", wait.as_secs_f32(), r.said())),
            Err(RecvTimeoutError::Disconnected) => {
                // Give the log a moment to arrive before saying why.
                let status = r.child.wait().map_or_else(|e| e.to_string(), |s| s.to_string());
                std::thread::sleep(Duration::from_millis(20));
                Err(format!("ffmpeg ended ({status}){}", r.said()))
            }
        };
        match picture {
            Ok(rgba) => {
                r.got += 1;
                r.dropped = 0;
                Ok(Frame { width: r.stream.width, height: r.stream.height, rgba })
            }
            Err(e) => {
                self.running = None;
                Err(e)
            }
        }
    }

    fn stop(&mut self) {
        self.running = None;
    }
}

// ----- a recording's frames -------------------------------------------------------------------

/// Where a recording's frame bytes come from.
enum Media {
    Segments {
        video_dir: PathBuf,
        /// Each segment's init segment's name, from `index.jsonl` (read again for a segment it
        /// doesn't name yet: a take still writing).
        init_of: HashMap<u32, String>,
        inits: HashMap<String, Init>,
        /// The segment read last.
        segment: Option<(u32, Vec<u8>, fmp4_read::Segment)>,
    },
    Webm {
        file: File,
        blocks: Vec<VideoBlock>,
        stream: VideoStream,
        /// The blocks as frames on the recording clock, in the same order: where a frame of the
        /// segments' index is in the WebM, after the transcode replaced them.
        frames: FrameIndex,
        /// `video.offset_ns`: where the WebM's time 0 is on the recording clock.
        offset_ns: u64,
    },
}

/// One frame's bytes: a segment's sample, or the WebM's block at this position.
#[derive(Clone, Copy)]
enum Unit {
    Sample { seq: u32, sample: usize },
    Block(usize),
}

/// Why a decode failed: `Gone` when a file the media named is no longer there (the transcode
/// committed and removed `video/`), so the media is read again from the manifest.
enum Failure {
    Gone(String),
    Other(String),
}

impl From<String> for Failure {
    fn from(e: String) -> Failure {
        Failure::Other(e)
    }
}

impl From<&str> for Failure {
    fn from(e: &str) -> Failure {
        Failure::Other(e.to_owned())
    }
}

impl Failure {
    fn message(self) -> String {
        match self {
            Failure::Gone(e) | Failure::Other(e) => e,
        }
    }

    /// A failed read of `name`: `Gone` when the file isn't there.
    fn reading(name: &str, e: &std::io::Error) -> Failure {
        let message = format!("{name}: {e}");
        if e.kind() == std::io::ErrorKind::NotFound { Failure::Gone(message) } else { Failure::Other(message) }
    }
}

/// Pictures handed out before the one asked for, when decoding from a keyframe: the frames a
/// step back most likely wants. Earlier ones are decoded and dropped unconverted.
pub const SHOWN_BEFORE: usize = 8;

/// A recording's frames through one [`Codec`] that stays open: see the module comment.
pub struct RecordingDecoder {
    dir: PathBuf,
    media: Media,
    codec: Box<dyn Codec>,
    /// The stream the codec was started on.
    stream: Option<VideoStream>,
    /// The frame the codec decodes next when carrying on (of the media's own frames): `None` when
    /// it must start at a keyframe.
    next: Option<usize>,
}

impl RecordingDecoder {
    /// The decoder of the recording in `dir`: its segments while `video/index.jsonl` is there
    /// (as `playback::read_index` and `recording_frame` prefer them), else its WebM. When the
    /// transcode replaces the segments with the WebM mid-session, the decoder reads the manifest
    /// again and carries on with the WebM, finding each frame asked for by its time.
    pub fn open(dir: &Path, video: &Video, codec: Box<dyn Codec>) -> Result<RecordingDecoder, String> {
        Ok(RecordingDecoder { dir: dir.to_owned(), media: Media::open(dir, video)?, codec, stream: None, next: None })
    }

    /// Decodes frames `from..=to` of `index` (`fresh`: `from` is a keyframe and nothing carries
    /// on), handing `out` the pictures of `to` and of the `SHOWN_BEFORE` (8) frames before it (not
    /// before `from`), in order; the earlier ones are decoded and dropped. A codec that can't carry
    /// on from `from` (nothing decoded yet, or a failure since) starts at the keyframe of `to`'s
    /// GOP instead. Every unit is sent before the first picture is read, so the codec never waits.
    ///
    /// A segment or init file that is gone (the transcode committed: the manifest says `webm`
    /// before `video/` is removed) re-opens the media from the manifest and decodes once more.
    pub fn decode(
        &mut self,
        index: &FrameIndex,
        from: usize,
        to: usize,
        fresh: bool,
        out: &mut dyn FnMut(usize, Frame),
    ) -> Result<(), String> {
        let mut result = self.decode_once(index, from, to, fresh, out);
        if matches!(result, Err(Failure::Gone(_))) {
            self.reset();
            result = match self.reopen() {
                Ok(()) => self.decode_once(index, from, to, true, out),
                Err(e) => Err(e.into()),
            };
        }
        if result.is_err() {
            self.reset();
        }
        result.map_err(Failure::message)
    }

    fn reset(&mut self) {
        self.codec.stop();
        (self.stream, self.next) = (None, None);
    }

    /// The media as the manifest names it now.
    fn reopen(&mut self) -> Result<(), String> {
        let bytes = std::fs::read(self.dir.join("manifest.json")).map_err(|e| format!("manifest.json: {e}"))?;
        let manifest = Manifest::parse(&bytes).map_err(|e| format!("manifest.json: {e}"))?;
        let video = manifest.video.ok_or("the recording has no video")?;
        self.media = Media::open(&self.dir, &video)?;
        Ok(())
    }

    fn decode_once(
        &mut self,
        index: &FrameIndex,
        from: usize,
        to: usize,
        fresh: bool,
        out: &mut dyn FnMut(usize, Frame),
    ) -> Result<(), Failure> {
        let shown_from = to.saturating_sub(SHOWN_BEFORE).max(from);
        let frame = |i: usize| index.get(i).ok_or("no such frame");
        if let (Media::Webm { frames, offset_ns, .. }, Loc::Segment { .. }) = (&self.media, frame(to)?.loc) {
            // The segments' index on the WebM that replaced them: each frame is the WebM's frame
            // at its time, the way `recording_frame` finds it.
            let at = |i: usize| frame(i).map(|f| webm_frame_at(frames, *offset_ns, f.t_ns));
            let mut wanted = Vec::with_capacity(to + 1 - shown_from);
            for i in shown_from..=to {
                wanted.push((i, at(i)?));
            }
            let (first, last) = (wanted[0].1, wanted[wanted.len() - 1].1);
            let carry_on = at(from)?;
            let start = if !fresh && self.next == Some(carry_on) { carry_on } else { frames.gop(first).start };
            let units: Vec<(usize, Unit)> = (start..=last).map(|j| (j, Unit::Block(j))).collect();
            return self.run(&units, first, &mut |j, picture| {
                let mut to_hand: Vec<usize> = wanted.iter().filter(|w| w.1 == j).map(|w| w.0).collect();
                if let Some(last) = to_hand.pop() {
                    for i in to_hand {
                        out(i, picture.clone());
                    }
                    out(last, picture);
                }
            });
        }
        let start = if !fresh && self.next == Some(from) { from } else { index.gop(to).start.min(from) };
        let mut units = Vec::with_capacity(to + 1 - start);
        for i in start..=to {
            units.push((i, self.media.locate(frame(i)?.loc)?));
        }
        self.run(&units, shown_from, out)
    }

    fn run(&mut self, units: &[(usize, Unit)], shown_from: usize, out: &mut dyn FnMut(usize, Frame)) -> Result<(), Failure> {
        let mut shown = std::collections::VecDeque::new();
        for &(i, at) in units {
            let (stream, unit) = self.media.unit(at)?;
            if self.stream != Some(stream) {
                // A new stream starts the codec over: what the old one still holds comes out first.
                while let Some(n) = shown.pop_front() {
                    out(n, self.codec.receive()?);
                }
                self.codec.start(stream)?;
                self.stream = Some(stream);
            }
            let show = i >= shown_from;
            self.codec.send(&unit, show)?;
            self.next = Some(i + 1);
            if show {
                shown.push_back(i);
            }
        }
        while let Some(n) = shown.pop_front() {
            out(n, self.codec.receive()?);
        }
        Ok(())
    }
}

/// The WebM frame showing at `t_ns` on the recording clock: its times are whole milliseconds, so
/// the time is rounded to the WebM's clock first (a frame the muxer rounded late is still found
/// at its true time), as `recording_frame` does.
fn webm_frame_at(frames: &FrameIndex, offset_ns: u64, t_ns: u64) -> usize {
    let t = webm::recording_time(webm_clock(webm::time_of(t_ns, offset_ns)), offset_ns);
    frames.frame_at(t).unwrap_or(0)
}

impl Media {
    fn open(dir: &Path, video: &Video) -> Result<Media, String> {
        let video_dir = dir.join("video");
        if video_dir.join("index.jsonl").is_file() {
            let mut media = Media::Segments { video_dir, init_of: HashMap::new(), inits: HashMap::new(), segment: None };
            media.read_index().map_err(Failure::message)?;
            return Ok(media);
        }
        let name = video.file.as_deref().ok_or("the recording has no video yet (no sealed segment and no WebM)")?;
        let path = inside(dir, name)?;
        let open = || File::open(&path).map_err(|e| format!("{name}: {e}"));
        let info = webm::parse(BufReader::new(open()?)).map_err(|e| format!("{name}: {e}"))?;
        let track = info.video.ok_or_else(|| format!("{name} has no video track"))?;
        let fourcc = Fourcc::of_webm(&track.codec).ok_or_else(|| format!("unsupported: playing a {} track", track.codec))?;
        let blocks = webm::video_blocks(BufReader::new(open()?)).map_err(|e| format!("{name}: {e}"))?;
        let frames = playback::webm_index(&blocks.iter().map(|b| (b.pts_ns, b.keyframe)).collect::<Vec<_>>(), video.offset_ns);
        Ok(Media::Webm {
            file: open()?,
            blocks,
            stream: VideoStream { fourcc, width: track.width, height: track.height, color: track.color },
            frames,
            offset_ns: video.offset_ns,
        })
    }

    /// `index.jsonl`'s segments and their init segments' names, a torn last line skipped.
    fn read_index(&mut self) -> Result<(), Failure> {
        let Media::Segments { video_dir, init_of, .. } = self else { return Ok(()) };
        let text = std::fs::read_to_string(video_dir.join("index.jsonl")).map_err(|e| Failure::reading("video/index.jsonl", &e))?;
        let mut current = String::new();
        for line in text.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()) {
            let Some(seq) = line["seq"].as_u64().and_then(|s| u32::try_from(s).ok()) else { continue };
            init_of.insert(seq, sim_recording::playback::carry_init(&mut current, line["init"].as_str()).to_owned());
        }
        Ok(())
    }

    /// Where frame `loc` of the index is in this media. Of several WebM blocks at one time (a
    /// hostile file's negative times all read 0), the last, as `FrameIndex::frame_at` picks.
    fn locate(&self, loc: Loc) -> Result<Unit, Failure> {
        match (loc, self) {
            (Loc::Segment { seq, sample }, Media::Segments { .. }) => Ok(Unit::Sample { seq, sample }),
            (Loc::Webm { pts_ns }, Media::Webm { blocks, .. }) => {
                let last = blocks.partition_point(|b| b.pts_ns <= pts_ns).checked_sub(1).filter(|&i| blocks[i].pts_ns == pts_ns);
                // The blocks are in time order in any file a muxer wrote; a scan finds it otherwise.
                Ok(Unit::Block(last.or_else(|| blocks.iter().rposition(|b| b.pts_ns == pts_ns)).ok_or("no such WebM frame")?))
            }
            _ => Err("the frame index doesn't match the recording's video".into()),
        }
    }

    /// The stream a unit belongs to, and its bytes as the codec takes them.
    fn unit(&mut self, at: Unit) -> Result<(VideoStream, Vec<u8>), Failure> {
        match (at, self) {
            (Unit::Sample { seq, sample }, media @ Media::Segments { .. }) => media.sample(seq, sample),
            (Unit::Block(i), Media::Webm { file, blocks, stream, .. }) => {
                let block = blocks.get(i).ok_or("no such WebM frame")?;
                if block.laced {
                    return Err("unsupported: a laced video block".into());
                }
                let len = usize::try_from(block.len)
                    .ok()
                    .filter(|&l| l <= super::frame::MAX_FRAME_BYTES)
                    .ok_or("a WebM frame too large to read")?;
                let mut unit = vec![0u8; len];
                file.seek(SeekFrom::Start(block.offset))
                    .and_then(|_| file.read_exact(&mut unit))
                    .map_err(|e| format!("reading the WebM: {e}"))?;
                Ok((*stream, unit))
            }
            _ => Err("the frame index doesn't match the recording's video".into()),
        }
    }

    fn sample(&mut self, seq: u32, sample: usize) -> Result<(VideoStream, Vec<u8>), Failure> {
        if let Media::Segments { init_of, .. } = self
            && !init_of.contains_key(&seq)
        {
            self.read_index()?;
        }
        let Media::Segments { video_dir, init_of, inits, segment } = self else { return Err("not segments".into()) };
        let init_name = init_of.get(&seq).ok_or_else(|| format!("segment {seq} isn't in video/index.jsonl"))?.clone();
        if !inits.contains_key(&init_name) {
            let name = format!("video/{init_name}");
            let bytes = std::fs::read(inside(video_dir, &init_name)?).map_err(|e| Failure::reading(&name, &e))?;
            inits.insert(init_name.clone(), fmp4_read::read_init(&bytes).map_err(|e| format!("{name}: {e}"))?);
        }
        let init = &inits[&init_name];
        if segment.as_ref().is_none_or(|(s, ..)| *s != seq) {
            let file = format!("seg-{seq:06}.m4s");
            let name = format!("video/{file}");
            let media = std::fs::read(video_dir.join(&file)).map_err(|e| Failure::reading(&name, &e))?;
            let parsed = fmp4_read::read_segment(&media).map_err(|e| format!("{name}: {e}"))?;
            *segment = Some((seq, media, parsed));
        }
        let Some((_, media, parsed)) = segment.as_ref() else { return Err("no segment".into()) };
        let s = parsed.samples.get(sample).ok_or_else(|| format!("segment {seq} has no sample {sample}"))?;
        let unit = fmp4_read::access_unit(init, media, s).map_err(|e| e.to_string())?;
        Ok((VideoStream { fourcc: Fourcc::H264, width: init.width, height: init.height, color: init.color }, unit))
    }
}
