//! `recording_frame` (#1050, design: docs/design/record-playback.md section 6, "Frame at time"):
//! the screen as the recording showed it at a time, the last frame at or before it.
//!
//! - **Segments** (`video/`, until the transcode commits the WebM): the segment whose first sample
//!   is the last at or before `t_ns` (the first segment for an earlier time, the last for a later
//!   one), then the samples from the keyframe before the wanted one decoded in order. A sample's
//!   time is `tfdt - video.tfdt_base_ns` ([`sim_core::fmp4_read`]).
//! - **WebM** (`video.webm`): the Cues pick the Cluster at or before the time
//!   ([`sim_core::webm`], which owns the `t - video.offset_ns` arithmetic), and the host's ffmpeg
//!   decodes from it up to the time and gives the last frame.
//!
//! H.264 decodes in process with OpenH264 in a Linux build with `--features openh264`; anywhere
//! else through the host's ffmpeg (VideoToolbox's decoder here reports a picture's size, not its
//! pixels). With neither, the answer is `unsupported: ...` saying what to provision.
//!
//! The last [`CACHE_FRAMES`] decoded frames are kept in the process, so stepping through a GOP
//! decodes it once.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use sim_core::ffmpeg;
use sim_core::fmp4_read::{self, Init};
use sim_core::frame::{Frame, encode_png};
use sim_core::recording::Video;
use sim_core::webm;

use super::{Recorders, need_id};
use crate::params::{png_result, shaped_result, shot_shape};
use crate::stream::opt_int;

/// Decoded frames kept for the next call.
const CACHE_FRAMES: usize = 8;

/// What decodes a GOP: its access units (Annex B, the first an IDR) and how many frames, counted
/// from the last, to give back.
pub(super) type DecodeGop = fn(&Init, &[Vec<u8>], usize) -> Result<Vec<Frame>, String>;

/// The decoder this build has: OpenH264 where it is compiled in, else the host's ffmpeg.
pub(super) fn decoder() -> DecodeGop {
    #[cfg(all(target_os = "linux", feature = "openh264"))]
    return decode_openh264;
    #[cfg(not(all(target_os = "linux", feature = "openh264")))]
    return |init, aus, keep| decode_with_ffmpeg(&ffmpeg::status(), init, aus, keep);
}

#[cfg(all(target_os = "linux", feature = "openh264"))]
fn decode_openh264(_: &Init, aus: &[Vec<u8>], keep: usize) -> Result<Vec<Frame>, String> {
    let mut decoder = sim_encode::Decoder::new().map_err(|e| format!("unsupported: the H.264 decoder: {e}"))?;
    let first_kept = aus.len().saturating_sub(keep);
    let mut out = Vec::with_capacity(keep);
    for (n, au) in aus.iter().enumerate() {
        let planes = decoder.decode_planes(au).map_err(|e| format!("decoding sample {n} of the GOP: {e}"))?;
        if n >= first_kept {
            let frame = sim_core::frame::from_i420_bt709(planes.width, planes.height, &planes.y, &planes.u, &planes.v)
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
fn ffmpeg_path(status: &ffmpeg::Status) -> Result<(&Path, &str), String> {
    match status {
        ffmpeg::Status::Found(r) => Ok((r.path.as_path(), r.version.as_str())),
        ffmpeg::Status::Missing { why } => {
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
    let size = width as usize * height as usize * 4;
    if size == 0 {
        return Err("the video's size is unknown".into());
    }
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
#[cfg_attr(all(target_os = "linux", feature = "openh264", not(test)), allow(dead_code))]
pub(super) fn decode_with_ffmpeg(status: &ffmpeg::Status, init: &Init, aus: &[Vec<u8>], keep: usize) -> Result<Vec<Frame>, String> {
    let (path, version) = ffmpeg_path(status)?;
    if init.width == 0 || init.height == 0 {
        return Err("the init segment's SPS gives no picture size".into());
    }
    let mut command = Command::new(path);
    command
        .args(["-hide_banner", "-loglevel", "error", "-f", "h264", "-i", "pipe:0"])
        .args(passthrough(version))
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]);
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

/// The last frame of `video.webm` at or before `pts_ns` (its presentation time), and its time:
/// ffmpeg seeks to the Cue's Cluster, decodes up to a millisecond past `pts_ns` and the last
/// frame out is the one wanted.
fn webm_frame(status: &ffmpeg::Status, file: &Path, info: &webm::Info, pts_ns: u64) -> Result<(Frame, u64), String> {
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
        .args(["-t", &format!("{}.{:09}", span / 1_000_000_000, span % 1_000_000_000), "-an", "-vf", "showinfo"])
        .args(passthrough(version))
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]);
    let (mut frames, total, log) = run_ffmpeg(command, None, (video.width, video.height), 1)?;
    let frame = frames.pop().ok_or("ffmpeg decoded no frame at that time")?;
    // showinfo also sees the frames `-t` cut off; times are relative to the seek.
    let shown = showinfo_times(&log).get(total - 1).copied().ok_or("ffmpeg didn't say when the frame is")?;
    Ok((frame, start + shown))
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
    let text = std::fs::read_to_string(dir.join("video/index.jsonl")).map_err(|e| format!("video/index.jsonl: {e}"))?;
    Ok(text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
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
        while self.frames.len() > CACHE_FRAMES {
            self.frames.pop_front();
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.frames.len()
    }
}

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    static CACHE: Mutex<Cache> = Mutex::new(Cache { frames: VecDeque::new() });
    CACHE.lock().unwrap_or_else(|p| p.into_inner())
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
        let (frame, shown, source) = if dir.join("video/index.jsonl").is_file() {
            let (frame, shown) = self.segment_frame(id, &dir, video, t_ns)?;
            (frame, shown, "segments")
        } else if let Some(file) = video.file.as_deref().filter(|f| dir.join(f).is_file()) {
            let (frame, shown) = self.webm_frame(id, &dir.join(file), video, t_ns)?;
            (frame, shown, "webm")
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
        Ok(result)
    }

    fn segment_frame(&self, id: &str, dir: &Path, video: &Video, t_ns: u64) -> Result<(Arc<Frame>, u64), String> {
        let index = read_index(dir)?;
        let at = index.partition_point(|e| e.t_ns <= t_ns).saturating_sub(1);
        let entry = index.get(at).ok_or("the recording has no sealed segment yet")?;
        let read = |name: &str| std::fs::read(dir.join("video").join(name)).map_err(|e| format!("video/{name}: {e}"));
        let init = fmp4_read::read_init(&read(entry.init.as_deref().unwrap_or("init.mp4"))?).map_err(|e| e.to_string())?;
        let media = read(&format!("seg-{:06}.m4s", entry.seq))?;
        let segment = fmp4_read::read_segment(&media).map_err(|e| e.to_string())?;
        let time = |i: usize| segment.time_ns(i, init.timescale, video.tfdt_base_ns).unwrap_or(0);
        // The last sample at or before the time; an earlier time shows the first.
        let target = (0..segment.samples.len()).rev().find(|&i| time(i) <= t_ns).unwrap_or(0);
        let shown = time(target);
        if let Some(frame) = cache().get(id, shown) {
            return Ok((frame, shown));
        }
        let key = (0..=target).rev().find(|&i| segment.samples[i].keyframe).unwrap_or(0);
        let aus = (key..=target)
            .map(|i| fmp4_read::access_unit(&init, &media, &segment.samples[i]).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let keep = aus.len().min(CACHE_FRAMES);
        let mut frames = (self.decode)(&init, &aus, keep)?;
        if frames.len() != keep {
            return Err(format!("the decoder gave {} frames for {keep} asked", frames.len()));
        }
        let mut shared = Vec::with_capacity(keep);
        while let Some(f) = frames.pop() {
            shared.push(Arc::new(f));
        }
        shared.reverse();
        let mut cache = cache();
        for (n, frame) in shared.iter().enumerate() {
            cache.put(id, time(target + 1 - keep + n), frame.clone());
        }
        let last = shared.pop().ok_or("the decoder gave no frame")?;
        Ok((last, shown))
    }

    fn webm_frame(&self, id: &str, file: &Path, video: &Video, t_ns: u64) -> Result<(Arc<Frame>, u64), String> {
        let info = webm::parse(File::open(file).map_err(|e| format!("{}: {e}", file.display()))?)
            .map_err(|e| format!("{}: {e}", file.display()))?;
        let pts = webm::time_of(t_ns, video.offset_ns);
        let (frame, shown_pts) = webm_frame(&(self.ffmpeg)(), file, &info, pts)?;
        let shown = webm::recording_time(shown_pts, video.offset_ns);
        let frame = Arc::new(frame);
        cache().put(id, shown, frame.clone());
        Ok((frame, shown))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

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
    fn a_missing_ffmpeg_is_unsupported_and_says_what_to_install() {
        let missing = ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() };
        let init = Init { sps: vec![], pps: vec![], width: 96, height: 160, timescale: 90_000, length_size: 4 };
        let err = decode_with_ffmpeg(&missing, &init, &[vec![0]], 1).unwrap_err();
        assert!(err.starts_with("unsupported: ") && err.contains("ffmpeg isn't installed") && err.contains("install ffmpeg"), "{err}");
    }
}
