//! `recording_frame` (#1050, design: docs/design/record-playback.md section 6, "Frame at time"):
//! the screen as the recording showed it at a time, the last frame at or before it.
//!
//! - **Segments** (`video/`, until the transcode commits the WebM): the segment whose first sample
//!   is the last at or before `t_ns` (the first segment for an earlier time, the last for a later
//!   one), then the samples from the keyframe before the wanted one decoded in order. A sample's
//!   time is `tfdt - video.tfdt_base_ns` ([`sim_recording::fmp4_read`]).
//! - **WebM** (`video.webm`): the Cues pick the Cluster at or before the time
//!   ([`sim_recording::webm`], which owns the `t - video.offset_ns` arithmetic), and the host's ffmpeg
//!   decodes from it up to the time and gives the last frame.
//!
//! H.264 decodes in process with OpenH264 in a Linux build with `--features openh264`; anywhere
//! else through the host's ffmpeg (VideoToolbox's decoder here reports a picture's size, not its
//! pixels). With neither, the answer is `unsupported: ...` saying what to provision.
//!
//! A foldable's video goes from one screen to the other (`video.pictures`, #6295): `display` asks for the
//! last frame that screen showed at or before `t_ns`, and the answer names the frame's screen. The bars
//! the transcode put around a smaller picture are cut off, so both sources answer with the same picture.
//! An iPhone Duo's screen goes black just before the other takes over: of a screen no longer in use the last
//! frame that isn't black is given ([`last_lit`]).
//!
//! The last [`CACHE_FRAMES`] decoded frames are kept in the process, so stepping through a GOP
//! decodes it once.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use sim_core::ffmpeg;
use sim_core::frame::{Frame, encode_png};
use sim_recording::fmp4::{TIMESCALE, ticks_to_ns};
use sim_recording::fmp4_read::{self, Init};
use sim_recording::playback::{glass_at, picture_at, segment_pictures, segments_base};
use sim_recording::recording::{Picture, Rect, Video};
use sim_recording::webm;

use super::read::inside;
use super::{Recorders, need_id};
use crate::params::{png_result, shaped_result, shot_shape};
use crate::stream::opt_int;

/// Decoded frames kept for the next call.
const CACHE_FRAMES: usize = 8;

/// The most a decoded frame may hold (128 MiB of RGBA, 8192 x 4096): a video's size comes from its
/// file, and ffmpeg's output is read a frame at a time into memory.
pub(super) const MAX_FRAME_BYTES: usize = 128 << 20;
/// Frames kept from a WebM seek, among which the last at or before the time is picked, and the
/// most bytes they may hold together (large frames keep fewer).
const WEBM_WINDOW: usize = 8;
const MAX_HELD_BYTES: usize = 256 << 20;
/// The most frames looked back over for one that isn't black: a second or two of a fold, as a scene's glass does.
const MAX_LOOKS: usize = 120;
/// The most reads for them, each of which may start ffmpeg: those frames at eight a read, and eight single ones
/// from the cache.
const MAX_READS: usize = 24;
/// A screen black for longer than this when the other took over was off, not folding, ns.
const FOLD_BLACK_NS: u64 = 3_000_000_000;
/// One pixel in this many, each way, is read to tell whether a frame is black ([`sim_core::duo::lit`]).
const BLACK_STEP: usize = 8;

/// The bytes of an RGBA frame, `None` where that overflows `usize`.
fn frame_bytes(width: u32, height: u32) -> Option<usize> {
    (width as usize).checked_mul(height as usize)?.checked_mul(4)
}

/// The refusal for a frame over [`MAX_FRAME_BYTES`], or for one with no pixels.
pub(super) fn check_frame_size(width: u32, height: u32) -> Result<usize, String> {
    match frame_bytes(width, height) {
        Some(0) => Err("the video's size is unknown".into()),
        Some(size) if size <= MAX_FRAME_BYTES => Ok(size),
        _ => Err(format!("the video's frames ({width}x{height}) are larger than the {} MiB a frame may take", MAX_FRAME_BYTES >> 20)),
    }
}

/// How many frames of this size may be held at once, at most `most` and at least one: the
/// refusal when a single frame is over [`MAX_FRAME_BYTES`].
fn held_frames(width: u32, height: u32, most: usize) -> Result<usize, String> {
    Ok((MAX_HELD_BYTES / check_frame_size(width, height)?).clamp(1, most))
}

/// A WebM's own clock, in nanoseconds: its timestamps are whole milliseconds, so a frame the
/// muxer rounded up to the millisecond after its true time is still the one asked for by that time.
pub(super) fn webm_clock(ns: u64) -> u64 {
    ns.saturating_add(500_000) / 1_000_000 * 1_000_000
}

/// What decodes a GOP: its access units (Annex B, the first an IDR) and how many frames, counted
/// from the last, to give back.
pub(super) type DecodeGop = fn(&Init, &[Vec<u8>], usize) -> Result<Vec<Frame>, String>;

/// The decoder this build has: OpenH264 where it is compiled in, else the host's ffmpeg.
pub(super) fn decoder() -> DecodeGop {
    #[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
    return decode_openh264;
    #[cfg(not(all(any(target_os = "linux", target_os = "windows"), feature = "openh264")))]
    return |init, aus, keep| decode_with_ffmpeg(&ffmpeg::status(), init, aus, keep);
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
fn decode_openh264(init: &Init, aus: &[Vec<u8>], keep: usize) -> Result<Vec<Frame>, String> {
    let mut decoder = sim_encode::Decoder::new().map_err(|e| format!("unsupported: the H.264 decoder: {e}"))?;
    let first_kept = aus.len().saturating_sub(keep);
    let mut out = Vec::with_capacity(keep);
    for (n, au) in aus.iter().enumerate() {
        let planes = decoder.decode_planes(au).map_err(|e| format!("decoding sample {n} of the GOP: {e}"))?;
        if n >= first_kept {
            check_frame_size(planes.width, planes.height)?;
            let frame = sim_core::frame::from_i420(init.color.matrix, planes.width, planes.height, &planes.y, &planes.u, &planes.v)
                .ok_or("the decoder's planes are shorter than its picture")?;
            out.push(frame);
        }
    }
    Ok(out)
}

/// The arguments that keep ffmpeg from repeating or dropping frames to fill a constant rate.
pub(super) fn passthrough(version: &str) -> [&'static str; 2] {
    let major = version.trim_start_matches(['n', 'N']).split(['.', '-']).next().and_then(|m| m.parse::<u32>().ok());
    // `-fps_mode` is 5.1's, and `-vsync` is deprecated from 7 on: a build of unknown version is a recent one.
    if major.is_none_or(|m| m >= 6) { ["-fps_mode", "passthrough"] } else { ["-vsync", "0"] }
}

/// The ffmpeg binary to use, or the `unsupported` answer saying what to provision. Decoding needs
/// no encoder, so a build without libvpx is fine here.
pub(super) fn ffmpeg_path(status: &ffmpeg::Status) -> Result<(&Path, &str), String> {
    match status {
        ffmpeg::Status::Found(r) => Ok((r.path.as_path(), r.version.as_str())),
        ffmpeg::Status::Missing { why } | ffmpeg::Status::Unanswered { why } => {
            Err(format!("unsupported: this build has no H.264 decoder and {why}; {}", ffmpeg::install_hint_for(std::env::consts::OS)))
        }
    }
}

/// Frames of `size` bytes read to the end of `from`, the last `keep` of them.
fn last_frames(mut from: impl Read, size: usize, keep: usize) -> std::io::Result<(VecDeque<Vec<u8>>, usize)> {
    let mut ring: VecDeque<Vec<u8>> = VecDeque::with_capacity(keep + 1);
    let mut total = 0;
    loop {
        let mut buf = vec![0u8; size];
        let mut got = 0;
        while got < size {
            match from.read(&mut buf[got..])? {
                0 => break,
                n => got += n,
            }
        }
        if got < size {
            return Ok((ring, total));
        }
        total += 1;
        ring.push_back(buf);
        if ring.len() > keep {
            ring.pop_front();
        }
    }
}

/// Runs `command` (ffmpeg writing raw RGBA frames of `width` x `height` to stdout, its log on
/// stderr), feeding it `input` when given, and returns the last `keep` frames, how many there
/// were, and what ffmpeg logged.
fn run_ffmpeg(
    mut command: Command,
    input: Option<Vec<u8>>,
    (width, height): (u32, u32),
    keep: usize,
) -> Result<(Vec<Frame>, usize, String), String> {
    let size = check_frame_size(width, height)?;
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let feeder = input.and_then(|bytes| {
        let mut stdin = child.stdin.take()?;
        Some(std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        }))
    });
    let stderr = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = s.read_to_string(&mut text);
            text
        })
    });
    let stdout = child.stdout.take().ok_or("ffmpeg has no stdout")?;
    let read = last_frames(BufReader::with_capacity(1 << 20, stdout), size, keep);
    let status = child.wait().map_err(|e| format!("ffmpeg: {e}"))?;
    if let Some(f) = feeder {
        let _ = f.join();
    }
    let log = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    let (ring, total) = read.map_err(|e| format!("ffmpeg's output: {e}"))?;
    if !status.success() && total == 0 {
        let why = log.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it gave no reason");
        return Err(format!("ffmpeg failed ({status}): {why}"));
    }
    let frames = ring.into_iter().map(|rgba| Frame { width, height, rgba }).collect();
    Ok((frames, total, log))
}

/// H.264 access units through ffmpeg: the last `keep` frames. (With OpenH264 compiled in nothing
/// but the tests asks for it.)
#[cfg_attr(all(any(target_os = "linux", target_os = "windows"), feature = "openh264", not(test)), allow(dead_code))]
pub(super) fn decode_with_ffmpeg(status: &ffmpeg::Status, init: &Init, aus: &[Vec<u8>], keep: usize) -> Result<Vec<Frame>, String> {
    let (path, version) = ffmpeg_path(status)?;
    if init.width == 0 || init.height == 0 {
        return Err("the init segment's SPS gives no picture size".into());
    }
    let mut command = Command::new(path);
    command.args(["-hide_banner", "-loglevel", "error", "-f", "h264", "-i", "pipe:0"]).args(passthrough(version)).args([
        "-vf",
        &init.color.ffmpeg_to_rgba(),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "pipe:1",
    ]);
    let (frames, total, _) = run_ffmpeg(command, Some(aus.concat()), (init.width, init.height), keep)?;
    if total < aus.len() {
        return Err(format!("ffmpeg decoded {total} of the GOP's {} samples", aus.len()));
    }
    Ok(frames)
}

/// The presentation times (in nanoseconds, relative to the seek) `showinfo` logged, in frame
/// order: each frame line's `pts_time`, which has six significant digits (a microsecond, within
/// the second or so a seek decodes).
pub(super) fn showinfo_times(log: &str) -> Vec<u64> {
    log.lines()
        .filter(|l| l.contains("Parsed_showinfo") && l.contains(" n:"))
        .filter_map(|line| {
            let seconds: f64 = line.split_whitespace().find_map(|t| t.strip_prefix("pts_time:"))?.parse().ok()?;
            (seconds.is_finite() && seconds >= 0.0).then(|| (seconds * 1e9).round() as u64)
        })
        .collect()
}

/// Which of the frames shown at `times_ns` (in order, relative to the seek) is the last at or before
/// `at_ns`; the first when none is.
pub(super) fn last_at_or_before(times_ns: &[u64], at_ns: u64) -> usize {
    times_ns.partition_point(|&t| t <= at_ns).saturating_sub(1)
}

/// Frames that follow one another, each with its time; the last is the one asked for.
type Window = Vec<(Arc<Frame>, u64)>;

/// The last frame of `window` that isn't black, else of the ones before it back to `from_ns`, which `before`
/// reads up to a time. The last frame itself where all of them are black, the screen was black since before
/// `dark_ns`, the look back gets too long ([`MAX_LOOKS`], [`MAX_READS`]) or what is before can't be read.
fn last_lit(
    window: Window,
    from_ns: u64,
    dark_ns: u64,
    step_ns: u64,
    mut before: impl FnMut(u64) -> Result<Window, String>,
) -> Result<(Arc<Frame>, u64), String> {
    let last = window.last().cloned().ok_or("the decoder gave no frame")?;
    let (mut window, mut looks) = (window, 0);
    for reads in 1.. {
        for (frame, t_ns) in window.iter().rev().filter(|(_, t)| *t >= from_ns) {
            if sim_core::duo::lit(&frame.rgba, frame.width as usize, frame.height as usize, frame.width as usize * 4, BLACK_STEP) {
                return Ok((frame.clone(), *t_ns));
            }
            looks += 1;
            if looks == MAX_LOOKS || *t_ns < dark_ns {
                return Ok(last);
            }
        }
        let Some(earliest) = window.first().map(|(_, t)| *t).filter(|t| *t > from_ns && reads < MAX_READS) else { break };
        let Ok(earlier) = before(earliest.saturating_sub(step_ns)) else { break };
        window = earlier;
        // A video that begins later answers with its first frame again.
        if window.last().is_none_or(|(_, t)| *t >= earliest) {
            break;
        }
    }
    Ok(last)
}

/// The last frames of `video.webm` up to the one at or before `pts_ns` (its presentation time), and their times:
/// ffmpeg seeks to the Cue's Cluster and decodes a millisecond past `pts_ns` (so a frame the
/// rounded `pts_time` puts there isn't lost), and the frame picked is the last one shown at or
/// before `pts_ns`.
fn webm_frames(status: &ffmpeg::Status, file: &Path, info: &webm::Info, pts_ns: u64) -> Result<Vec<(Frame, u64)>, String> {
    let (path, version) =
        ffmpeg_path(status).map_err(|e| e.replace("this build has no H.264 decoder and ", "the WebM needs ffmpeg and "))?;
    let video = info.video.as_ref().ok_or("the WebM has no video track")?;
    let start = info.seek_cue(pts_ns, None).map_or(0, |c| c.time_ns);
    let span = pts_ns.saturating_sub(start) + 1_000_000;
    let mut command = Command::new(path);
    command
        .args(["-hide_banner", "-nostats", "-loglevel", "info", "-ss", &format!("{}.{:09}", start / 1_000_000_000, start % 1_000_000_000)])
        .arg("-i")
        .arg(file)
        .args([
            "-t",
            &format!("{}.{:09}", span / 1_000_000_000, span % 1_000_000_000),
            "-an",
            "-vf",
            &format!("showinfo,{}", video.color.ffmpeg_to_rgba()),
        ])
        .args(passthrough(version))
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]);
    let keep = held_frames(video.width, video.height, WEBM_WINDOW)?;
    let (frames, total, log) = run_ffmpeg(command, None, (video.width, video.height), keep)?;
    if frames.is_empty() {
        return Err("ffmpeg decoded no frame at that time".into());
    }
    // showinfo also sees the frames `-t` cut off; times are relative to the seek. The kept frames
    // are the last ones out.
    let times = showinfo_times(&log);
    let kept = times.get(total - frames.len()..total).ok_or("ffmpeg didn't say when the frames are")?;
    let at = last_at_or_before(kept, webm_clock(pts_ns.saturating_sub(start)));
    Ok(frames.into_iter().zip(kept.iter().map(|t| start + t)).take(at + 1).collect())
}

/// The `display` parameter: `outer` or `inner`.
fn glass(p: &Value) -> Result<Option<&str>, String> {
    match p.get("display") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(d)) if d == "outer" || d == "inner" => Ok(Some(d)),
        Some(other) => Err(format!("`display` is `outer` or `inner`, not {other}")),
    }
}

/// The time to ask the video for to get the last frame `display` showed at or before `t_ns`, frames being
/// at least `step_ns` apart; or why there is none.
fn glass_time(pictures: &[Picture], display: &str, t_ns: u64, step_ns: u64) -> Result<u64, String> {
    // What a stretch without a name shows may be this screen.
    let started = &pictures[..pictures.partition_point(|p| p.t_ns <= t_ns)];
    if started.iter().rev().take_while(|p| p.display.as_deref() != Some(display)).any(|p| p.display.is_none()) {
        return Err(format!("the recording doesn't say which screen its video shows at {t_ns} ns: leave out `display`"));
    }
    if let Some(other_from) = glass_at(pictures, display, t_ns) {
        // A time that rounds to the next picture's first frame still means the picture it lies in.
        let next = other_from.or_else(|| pictures.get(started.len()).map(|p| p.t_ns));
        return Ok(next.map_or(t_ns, |next| t_ns.min(next.saturating_sub(step_ns))));
    }
    let its = |p: &&Picture| p.display.as_deref() == Some(display);
    Err(match pictures.iter().find(its) {
        Some(first) => format!("the {display} screen showed nothing yet at {t_ns} ns: its first picture is at {} ns", first.t_ns),
        None if !pictures.is_empty() && pictures.iter().all(|p| p.display.is_some()) => {
            format!("the {display} screen never shows in this recording")
        }
        None => "the recording doesn't say which screen its video shows at every time: leave out `display`".to_owned(),
    })
}

/// The frame at `at_ns`, which is [`glass_time`]'s for `display`: of a screen that isn't the one in use at
/// `t_ns`, its last that isn't black. A black frame of the screen in use is what it showed.
fn shown_frame(
    pictures: &[Picture],
    display: Option<&str>,
    t_ns: u64,
    at_ns: u64,
    step_ns: u64,
    mut read: impl FnMut(u64) -> Result<Window, String>,
) -> Result<(Arc<Frame>, u64), String> {
    let mut window = read(at_ns)?;
    match display.filter(|d| matches!(glass_at(pictures, d, t_ns), Some(Some(_)))) {
        Some(display) => {
            // Its last time in use may be several pictures, when it was turned.
            let until = pictures.partition_point(|p| p.t_ns <= at_ns);
            let its = pictures[..until].iter().rev().take_while(|p| p.display.as_deref() == Some(display));
            last_lit(window, its.last().map_or(at_ns, |p| p.t_ns), at_ns.saturating_sub(FOLD_BLACK_NS), step_ns, read)
        }
        None => window.pop().ok_or_else(|| "the decoder gave no frame".into()),
    }
}

/// The part of `frame` inside `rect`; `None` when that is all of it, or isn't in it.
pub fn cut_out(frame: &Frame, rect: &Rect) -> Option<Frame> {
    let whole = (rect.width, rect.height) == (frame.width, frame.height);
    let inside = rect.x.checked_add(rect.width)? <= frame.width && rect.y.checked_add(rect.height)? <= frame.height;
    if whole || !inside || rect.width == 0 || rect.height == 0 {
        return None;
    }
    let (stride, from, len) = (frame.width as usize * 4, rect.x as usize * 4, rect.width as usize * 4);
    let rows = frame.rgba.chunks_exact(stride).skip(rect.y as usize).take(rect.height as usize);
    let rgba: Vec<u8> = rows.flat_map(|row| &row[from..from + len]).copied().collect();
    Some(Frame { width: rect.width, height: rect.height, rgba })
}

#[derive(Deserialize)]
struct IndexEntry {
    seq: u32,
    t_ns: u64,
    #[serde(default)]
    init: Option<String>,
}

/// `video/index.jsonl`: the sealed segments, a torn last line skipped.
fn read_index(dir: &Path) -> Result<Vec<IndexEntry>, String> {
    let text = std::fs::read_to_string(inside(dir, "video/index.jsonl")?).map_err(|e| format!("video/index.jsonl: {e}"))?;
    let mut current = String::new();
    // Each entry names its init: the one it brings, else the one in force.
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<IndexEntry>(l).ok())
        .map(|mut e| {
            e.init = Some(sim_recording::playback::carry_init(&mut current, e.init.as_deref()).to_owned());
            e
        })
        .collect())
}

/// Recently decoded frames, newest last.
#[derive(Default)]
pub(super) struct Cache {
    frames: VecDeque<((String, u64), Arc<Frame>)>,
}

impl Cache {
    pub(super) fn get(&mut self, id: &str, t_ns: u64) -> Option<Arc<Frame>> {
        let at = self.frames.iter().position(|(k, _)| k.0 == id && k.1 == t_ns)?;
        let entry = self.frames.remove(at)?;
        let frame = entry.1.clone();
        self.frames.push_back(entry);
        Some(frame)
    }

    pub(super) fn put(&mut self, id: &str, t_ns: u64, frame: Arc<Frame>) {
        self.frames.retain(|(k, _)| !(k.0 == id && k.1 == t_ns));
        self.frames.push_back(((id.to_owned(), t_ns), frame));
        // The newest frame stays however large it is; older ones go while the cache is over its bytes.
        while self.frames.len() > CACHE_FRAMES || (self.frames.len() > 1 && self.bytes() > MAX_HELD_BYTES) {
            self.frames.pop_front();
        }
    }

    fn bytes(&self) -> usize {
        self.frames.iter().map(|(_, f)| f.rgba.len()).sum()
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.frames.len()
    }
}

impl Recorders {
    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.frames.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Recorders {
    /// `recording_frame`.
    pub(super) fn frame(&self, p: &Value) -> Result<Value, String> {
        let t_ns = opt_int(p, "t_ns")?.ok_or("missing `t_ns`: a time on the recording clock, in nanoseconds")?;
        let shape = shot_shape(p)?;
        let id = need_id(p)?;
        let (device, manifest) = self.read(id)?;
        let dir = self.store.dir(&device, id).map_err(|e| e.to_string())?;
        let video = manifest.video.as_ref().ok_or("the recording has no video")?;
        let webm = video.file.as_deref().and_then(|f| inside(&dir, f).ok()).filter(|f| f.is_file());
        let display = glass(p)?;
        let (frame, shown, source, picture) = if dir.join("video/index.jsonl").is_file() {
            // Not the manifest's: a take that still runs has none there, and a transcode's are the WebM's.
            let pictures = match segment_pictures(&dir, &manifest) {
                Err(e) if display.is_some() => return Err(e),
                pictures => pictures.unwrap_or_default(),
            };
            let at = display.map_or(Ok(t_ns), |d| glass_time(&pictures, d, t_ns, 1))?;
            let read = |at| self.segment_frames(id, &dir, video, at);
            let (frame, shown) = shown_frame(&pictures, display, t_ns, at, 1, read)?;
            (frame, shown, "segments", picture_at(&pictures, shown).cloned())
        } else if let Some(file) = webm {
            // Its times are whole milliseconds, and so are the steps between its frames.
            let at = display.map_or(Ok(t_ns), |d| glass_time(&video.pictures, d, t_ns, 1_000_000))?;
            let read = |at| self.webm_frames(id, &file, video, at);
            let (frame, shown) = shown_frame(&video.pictures, display, t_ns, at, 1_000_000, read)?;
            let picture = picture_at(&video.pictures, shown);
            let frame = picture.and_then(|p| p.rect.as_ref()).and_then(|r| cut_out(&frame, r)).map_or(frame, Arc::new);
            (frame, shown, "webm", picture.cloned())
        } else {
            return Err("the recording's video isn't there yet (no sealed segment and no WebM)".into());
        };
        let mut result = if shape.is_default() {
            png_result(frame.width, frame.height, encode_png(&frame)?, p)?
        } else {
            shaped_result(&frame, &shape, p)?
        };
        result["t_ns"] = json!(shown);
        result["requested_t_ns"] = json!(t_ns);
        result["source"] = json!(source);
        if let Some(display) = picture.and_then(|p| p.display) {
            result["display"] = json!(display);
        }
        Ok(result)
    }

    /// The frame the segments show at `t_ns` and those decoded with it.
    fn segment_frames(&self, id: &str, dir: &Path, video: &Video, t_ns: u64) -> Result<Window, String> {
        let index = read_index(dir)?;
        // A take's index has its times in whole nanoseconds, up to a tick later than the samples' own. A ring save's
        // are the samples', so which segment it is only the samples say.
        let tick = ticks_to_ns(1, TIMESCALE) + 1;
        let mut at = index.partition_point(|e| e.t_ns <= t_ns.saturating_add(tick)).saturating_sub(1);
        let video_dir = dir.join("video");
        let read = |name: &str| {
            let path = inside(&video_dir, name)?;
            std::fs::read(path).map_err(|e| format!("video/{name}: {e}"))
        };
        let read_init = |e: &IndexEntry| fmp4_read::read_init(&read(e.init.as_deref().unwrap_or("init.mp4"))?).map_err(|e| e.to_string());
        let mut base_ns = video.tfdt_base_ns;
        let (init, media, segment) = loop {
            let entry = index.get(at).ok_or("the recording has no sealed segment yet")?;
            let init = read_init(entry)?;
            let media = read(&format!("seg-{:06}.m4s", entry.seq))?;
            let segment = fmp4_read::read_segment(&media).map_err(|e| e.to_string())?;
            // Off by more than a tick: a rebuilt manifest, which doesn't say what to take off.
            if base_ns == 0 && segment.time_ns(0, init.timescale, entry.t_ns).is_some_and(|off| off > 12_000) {
                let first = &index[0];
                let media = read(&format!("seg-{:06}.m4s", first.seq))?;
                let segment = fmp4_read::read_segment(&media).map_err(|e| e.to_string())?;
                base_ns = segments_base(0, &segment, read_init(first)?.timescale, Some(first.t_ns));
            }
            if at == 0 || segment.time_ns(0, init.timescale, base_ns).is_some_and(|first| first <= t_ns) {
                break (init, media, segment);
            }
            at -= 1;
        };
        let time = |i: usize| segment.time_ns(i, init.timescale, base_ns).unwrap_or(0);
        // The last sample at or before the time; an earlier time shows the first.
        let target = (0..segment.samples.len()).rev().find(|&i| time(i) <= t_ns).unwrap_or(0);
        let shown = time(target);
        if let Some(frame) = self.cache().get(id, shown) {
            return Ok(vec![(frame, shown)]);
        }
        let key = (0..=target).rev().find(|&i| segment.samples[i].keyframe).unwrap_or(0);
        let aus = (key..=target)
            .map(|i| fmp4_read::access_unit(&init, &media, &segment.samples[i]).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        // Large frames keep fewer, as a WebM seek's do: a size from the file is checked before a decode.
        let keep = aus.len().min(held_frames(init.width, init.height, CACHE_FRAMES)?);
        let decode = *self.decode.lock().unwrap_or_else(|p| p.into_inner());
        let frames = decode(&init, &aus, keep)?;
        if frames.len() != keep {
            return Err(format!("the decoder gave {} frames for {keep} asked", frames.len()));
        }
        let window: Window = frames.into_iter().enumerate().map(|(n, f)| (Arc::new(f), time(target + 1 - keep + n))).collect();
        let mut cache = self.cache();
        for (frame, t) in &window {
            cache.put(id, *t, frame.clone());
        }
        Ok(window)
    }

    /// The frame the WebM shows at `t_ns` and those decoded with it.
    fn webm_frames(&self, id: &str, file: &Path, video: &Video, t_ns: u64) -> Result<Window, String> {
        let info = webm::parse(File::open(file).map_err(|e| format!("{}: {e}", file.display()))?)
            .map_err(|e| format!("{}: {e}", file.display()))?;
        let pts = webm::time_of(t_ns, video.offset_ns);
        let frames = webm_frames(&(self.ffmpeg)(), file, &info, pts)?;
        let window: Window =
            frames.into_iter().map(|(frame, shown)| (Arc::new(frame), webm::recording_time(shown, video.offset_ns))).collect();
        if let Some((frame, shown)) = window.last() {
            self.cache().put(id, *shown, frame.clone());
        }
        Ok(window)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn an_entry_after_an_init_change_reads_with_that_init() {
        let dir = sim_core::scratch::Scratch::new("simee-frame-index");
        std::fs::create_dir_all(dir.join("video")).unwrap();
        let lines = "{\"seq\":0,\"t_ns\":0,\"init\":\"init-0.mp4\"}\n{\"seq\":1,\"t_ns\":1}\n{\"seq\":2,\"t_ns\":2,\"init\":\"init-2.mp4\"}\n{\"seq\":3,\"t_ns\":3}\n";
        std::fs::write(dir.join("video/index.jsonl"), lines).unwrap();
        let inits: Vec<_> = read_index(&dir).unwrap().into_iter().map(|e| e.init.unwrap()).collect();
        assert_eq!(inits, ["init-0.mp4", "init-0.mp4", "init-2.mp4", "init-2.mp4"]);
    }

    #[test]
    fn showinfo_times_read_each_frames_pts_time() {
        let log = "[Parsed_showinfo_0 @ 0x1] config in time_base: 1/1000, frame_rate: 30/1\n\
                   [Parsed_showinfo_0 @ 0x1] n:   0 pts:      0 pts_time:0       pos:     9063 fmt:gbrp\n\
                   noise pts_time:9\n\
                   [Parsed_showinfo_0 @ 0x1] n:   1 pts:     33 pts_time:0.033   pos: 2 fmt:gbrp\n\
                   [Parsed_showinfo_0 @ 0x1] n:   2 pts:     67 pts_time:0.0666667 pos: 3 fmt:gbrp\n";
        assert_eq!(showinfo_times(log), [0, 33_000_000, 66_666_700]);
    }

    #[test]
    fn the_frame_picked_is_the_last_shown_at_or_before_the_time() {
        let shown = [0, 100_000_000, 200_000_000];
        assert_eq!(last_at_or_before(&shown, 100_000_000), 1, "exactly at a frame");
        assert_eq!(last_at_or_before(&shown, 199_999_999), 1, "a nanosecond before the next one");
        assert_eq!(last_at_or_before(&shown, 999_000_000_000), 2, "after the last");
        assert_eq!(last_at_or_before(&[50, 60], 10), 0, "before the first: the first");
        assert_eq!(last_at_or_before(&[], 10), 0);
    }

    /// A frame's time in the WebM is its true time rounded to a millisecond, up to half a one late:
    /// asking for the true time must still show that frame (30 fps is 33.33 ms, 60 fps 16.67 ms).
    #[test]
    fn a_frame_rounded_late_by_the_webm_is_still_shown_at_its_true_time() {
        for fps in [24u64, 30, 60, 120] {
            let truth: Vec<u64> = (0..600).map(|n| n * 1_000_000_000 / fps).collect();
            let stored: Vec<u64> = truth.iter().map(|&t| webm_clock(t)).collect();
            assert!(stored.iter().zip(&truth).any(|(s, t)| s > t), "{fps} fps has frames stored late");
            for (n, &t) in truth.iter().enumerate() {
                assert_eq!(last_at_or_before(&stored, webm_clock(t)), n, "{fps} fps, frame {n} at its true time {t}");
                // A millisecond and a half early is the frame before (the first for the first).
                if n > 0 {
                    assert_eq!(last_at_or_before(&stored, webm_clock(t - 1_500_000)), n - 1, "{fps} fps, frame {n} 1.5 ms early");
                }
            }
        }
    }

    #[test]
    fn a_video_size_past_the_cap_is_refused_before_anything_runs() {
        let err = run_ffmpeg(Command::new("false"), None, (u32::MAX, u32::MAX), 1).unwrap_err();
        assert!(err.contains("larger than"), "{err}");
        let err = run_ffmpeg(Command::new("false"), None, (8192, 4097), 1).unwrap_err();
        assert!(err.contains("larger than"), "{err}");
        assert!(run_ffmpeg(Command::new("false"), None, (0, 4), 1).unwrap_err().contains("unknown"));
    }

    #[test]
    fn the_passthrough_flag_follows_the_ffmpeg_version() {
        assert_eq!(passthrough("4.4.2-0ubuntu0.22.04.1"), ["-vsync", "0"]);
        assert_eq!(passthrough("5.1.4"), ["-vsync", "0"]);
        assert_eq!(passthrough("n7.1.1"), ["-fps_mode", "passthrough"]);
        assert_eq!(passthrough("N-117600-g1234"), ["-fps_mode", "passthrough"]);
    }

    #[test]
    fn the_cache_keeps_the_last_eight_frames_and_the_one_just_used() {
        let frame = || Arc::new(Frame { width: 1, height: 1, rgba: vec![0; 4] });
        let mut c = Cache::default();
        for t in 0..8 {
            c.put("a", t, frame());
        }
        assert!(c.get("a", 0).is_some(), "using the oldest keeps it");
        c.put("a", 8, frame());
        assert_eq!(c.len(), 8);
        assert!(c.get("a", 1).is_none(), "the least recently used went");
        assert!(c.get("a", 0).is_some() && c.get("a", 8).is_some());
        assert!(c.get("b", 0).is_none(), "another recording's time is another frame");
    }

    #[test]
    fn large_frames_keep_the_cache_and_a_gop_under_the_byte_cap() {
        // 1080 x 2400 RGBA is 9.9 MB: 25 fit in 256 MiB, so a GOP keeps all 8; 4096 x 4096 is 64 MiB: 4.
        assert_eq!(held_frames(1080, 2400, CACHE_FRAMES).unwrap(), 8);
        assert_eq!(held_frames(4096, 4096, CACHE_FRAMES).unwrap(), 4);
        assert_eq!(held_frames(8192, 4096, CACHE_FRAMES).unwrap(), 2);
        assert!(held_frames(8192, 4097, CACHE_FRAMES).unwrap_err().contains("larger than"));
        assert!(held_frames(0, 4, CACHE_FRAMES).unwrap_err().contains("unknown"));
        let big = || Arc::new(Frame { width: 4096, height: 4096, rgba: vec![0; 4096 * 4096 * 4] });
        let mut c = Cache::default();
        for t in 0..8 {
            c.put("a", t, big());
        }
        assert_eq!(c.len(), 4, "the cache holds at most {} MiB of pixels", MAX_HELD_BYTES >> 20);
        assert!(c.get("a", 7).is_some() && c.get("a", 3).is_none());
    }

    #[test]
    fn a_picture_is_cut_out_of_its_bars_and_a_rect_that_isnt_in_the_frame_is_ignored() {
        let rgba = (0u8..12).flat_map(|n| [n, 0, 0, 255]).collect();
        let frame = Frame { width: 4, height: 3, rgba };
        let rect = |x, y, width, height| Rect { x, y, width, height, ..Rect::default() };
        let cut = cut_out(&frame, &rect(1, 1, 2, 2)).unwrap();
        assert_eq!((cut.width, cut.height), (2, 2));
        assert_eq!(cut.rgba.iter().step_by(4).copied().collect::<Vec<_>>(), [5, 6, 9, 10]);
        for none in [rect(0, 0, 4, 3), rect(3, 0, 2, 3), rect(0, 2, 4, 2), rect(1, 1, 0, 1), rect(u32::MAX, 0, 2, 1)] {
            assert_eq!(cut_out(&frame, &none), None, "{none:?}");
        }
    }

    #[test]
    fn a_screen_that_shows_nothing_says_why() {
        let picture =
            |t_ns, display: Option<&str>| Picture { t_ns, display: display.map(Into::into), width: 2, height: 2, ..Default::default() };
        let named = [picture(5, Some("outer")), picture(90, Some("inner"))];
        assert_eq!(glass_time(&named, "outer", 200, 10), Ok(80), "the last before the other's first");
        assert_eq!(glass_time(&named, "inner", 200, 10), Ok(200));
        assert_eq!((glass_time(&named, "outer", 89, 10), glass_time(&named, "outer", 60, 10)), (Ok(80), Ok(60)), "just before a change");
        assert!(glass_time(&named, "inner", 50, 10).unwrap_err().contains("its first picture is at 90 ns"));
        assert!(glass_time(&named[..1], "inner", 50, 10).unwrap_err().contains("never shows in this recording"));
        let later = glass_time(&[picture(5, Some("outer")), picture(90, None)], "inner", 50, 10).unwrap_err();
        assert!(later.contains("doesn't say which screen"), "the picture without a name may be it: {later}");
        let gap = [picture(5, Some("outer")), picture(40, None), picture(90, Some("inner")), picture(95, Some("outer"))];
        assert!(glass_time(&gap, "outer", 50, 10).unwrap_err().contains("which screen its video shows at 50 ns"));
        assert!(glass_time(&gap, "outer", 92, 10).unwrap_err().contains("at 92 ns"), "the gap may be its last picture");
        assert_eq!((glass_time(&gap, "inner", 92, 1), glass_time(&gap, "outer", 99, 1)), (Ok(92), Ok(99)));
        assert!(glass_time(&[picture(0, None)], "inner", 50, 10).unwrap_err().contains("doesn't say which screen"));
        assert!(glass_time(&[], "inner", 50, 10).unwrap_err().contains("doesn't say which screen"));
    }

    /// Frames 10 ns apart from 100 on, eight read at a time, those in `lit` not black.
    fn window(lit: &'static [u64]) -> impl Fn(u64) -> Result<Window, String> {
        move |at| {
            let last = (at.max(100) - 100) / 10;
            let frame = |t: u64| Arc::new(Frame { width: 1, height: 1, rgba: vec![if lit.contains(&t) { 200 } else { 0 }, 0, 0, 255] });
            Ok((last.saturating_sub(7)..=last).map(|n| (frame(100 + n * 10), 100 + n * 10)).collect())
        }
    }

    #[test]
    fn a_screen_no_longer_in_use_shows_its_last_frame_that_isnt_black() {
        let picture = |t_ns, display: &str| Picture { t_ns, display: Some(display.into()), ..Default::default() };
        // The inner screen from 200 on, turned at 250, and the outer one from 300 on.
        let pictures = [picture(100, "outer"), picture(200, "inner"), picture(250, "inner"), picture(300, "outer")];
        let at = |lit: &'static [u64], display: Option<&str>, t| {
            let time = display.map_or(Ok(t), |d| glass_time(&pictures, d, t, 1)).unwrap();
            shown_frame(&pictures, display, t, time, 1, window(lit)).unwrap().1
        };
        assert_eq!(at(&[100, 280, 290], Some("inner"), 350), 290);
        assert_eq!(at(&[100, 210], Some("inner"), 350), 210, "from before the turn, windows earlier");
        assert_eq!(at(&[100, 190], Some("inner"), 350), 290, "all black: the last, not the other screen's");
        assert_eq!(at(&[100], Some("inner"), 270), 270, "the screen in use is black");
        assert_eq!(at(&[100], None, 290), 290);
        assert_eq!(at(&[], Some("outer"), 220), 190, "back to the video's first frame");
    }

    #[test]
    fn the_look_back_for_a_frame_that_isnt_black_ends() {
        let mut read = 0;
        let mut before = |at| {
            read += 1;
            window(&[100])(at)
        };
        let last = before(100_000).unwrap();
        assert_eq!(last_lit(last, 100, 0, 1, before).unwrap().1, 100_000);
        assert_eq!(read, MAX_LOOKS / 8);
    }

    /// Black frames at `times`, after a lit one at 1 s, read one at a time.
    fn after_a_lit_one(times: &[u64]) -> (u64, usize) {
        const S: u64 = 1_000_000_000;
        let mut read = 0;
        let mut before = |at: u64| {
            read += 1;
            let t = times.iter().copied().filter(|t| *t <= at).max().unwrap_or(S);
            Ok(vec![(Arc::new(Frame { width: 1, height: 1, rgba: vec![if t == S { 200 } else { 0 }, 0, 0, 255] }), t)])
        };
        let picture = |t_ns, display: &str| Picture { t_ns, display: Some(display.into()), ..Default::default() };
        let pictures = [picture(S, "inner"), picture(90 * S, "outer")];
        let shown = shown_frame(&pictures, Some("inner"), 95 * S, 90 * S - 1, 1, &mut before).unwrap().1;
        (shown, read)
    }

    #[test]
    fn a_screen_that_was_off_before_the_fold_stays_black() {
        const S: u64 = 1_000_000_000;
        let locked: Vec<u64> = (2..90).map(|s| s * S).collect();
        assert_eq!(after_a_lit_one(&locked), (89 * S, 4), "black for 88 s, and looked at for three");
        assert_eq!(after_a_lit_one(&[20 * S]), (20 * S, 1), "its one black frame is 70 s old");
        assert_eq!(after_a_lit_one(&[89 * S]).0, S, "a still picture until the fold, however old");
        let single: Vec<u64> = (0..100).map(|n| 89 * S + n * 1_000_000).collect();
        assert_eq!(after_a_lit_one(&single), (89 * S + 99_000_000, MAX_READS), "each read may start ffmpeg");
    }

    #[test]
    fn a_black_frame_is_given_when_what_is_before_it_cannot_be_read() {
        let last = window(&[])(300).unwrap();
        assert_eq!(last_lit(last, 100, 0, 1, |_| Err("video/seg-000001.m4s: gone".into())).unwrap().1, 300);
    }

    #[test]
    fn a_missing_ffmpeg_is_unsupported_and_says_what_to_install() {
        let missing = ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() };
        let init = Init { sps: vec![], pps: vec![], color: Default::default(), width: 96, height: 160, timescale: 90_000, length_size: 4 };
        let err = decode_with_ffmpeg(&missing, &init, &[vec![0]], 1).unwrap_err();
        assert!(err.starts_with("unsupported: ") && err.contains("ffmpeg isn't installed") && err.contains("install ffmpeg"), "{err}");
    }
}
