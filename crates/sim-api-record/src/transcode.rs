//! The background VP9 + Opus WebM transcode of a saved recording (#1048, epic #1031, design:
//! docs/design/record-playback.md section 5).
//!
//! The queue is the directories: a recording whose `video.state` is `segments` or `transcoding`
//! (and that is not `transcode_off`) is pending. `drain` takes the host lock, runs the host's
//! ffmpeg over each one at low priority, and rescans until nothing is pending. A job writes
//! `video.webm.part`, checks it ([`sim_recording::webm::check`]), renames it to `video.webm`, sets
//! `video.state: "webm"` through [`RecordingStore::update`] and only then removes `video/`. A
//! failure keeps the segments, sets `video.state: "failed"` and adds `transcode_failed:<reason>`.
//! An ffmpeg that simee itself stopped because the process is shutting down (SIGINT or SIGTERM:
//! the group is killed) isn't the recording's failure: it goes back to `segments` with a
//! `transcode_interrupted` warning and the next worker retries it, up to `MAX_INTERRUPTS` times.
//! An ffmpeg that a signal ended on its own (a segfault, an abort, the out-of-memory killer) is a
//! crash: `failed`, with the signal named. A worker that finds the process-group id of an ffmpeg
//! its predecessor left behind (killed without a shutdown) stops that group first. A host with no
//! usable ffmpeg marks what is queued `transcode_off` with `transcode_off:<install hint>`, so it
//! doesn't wait forever and doesn't count against the backlog. The WebM and its directory entry
//! are fsynced before the manifest says `webm`, and `video/` goes only after that: at once, or once no
//! client holds the recording ([`sim_recording::recording::hold`]). Each worker begins with a sweep of what
//! an ended hold or a crash left.
//!
//! Audio a job kept after an I/O failure (`audio_kept:`: the WebM committed, `audio/` left) is
//! retried by `retry_audio` on a worker's next pass (#1904): the video is copied, not
//! re-encoded, `audio/` goes only after a successful mux (which clears the warning), and each
//! failed attempt adds `audio_retry_failed:<reason>`, up to `MAX_AUDIO_RETRIES`.
//!
//! The host lock is `host_lock` (`recordings/transcode.lock`, [`sim_recording::recording::queue`]);
//! who starts a worker (the startup scan, the detached child of the foreground `simee record
//! start`) is `record/worker.rs`.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use sim_core::color::Color;
use sim_core::ffmpeg::{self, Report};
use sim_recording::fmp4_read;
use sim_recording::playback::{same_shape, segment_pictures};
use sim_recording::recording::audio as pcm;
use sim_recording::recording::files::withdraw;
use sim_recording::recording::queue::{self, TranscodeLock};
use sim_recording::recording::{Audio, Manifest, Picture, RecordingStore, Rect, Transcode, Video, VideoState, host_text};
use sim_recording::webm;

/// The host-wide lock's file name, in `recordings/`.
pub(crate) const LOCK: &str = "transcode.lock";
/// The WebM a job commits, in the recording's directory.
pub(crate) const WEBM: &str = "video.webm";
const PART: &str = "video.webm.part";
/// Where a job puts its concatenated inputs, pass log and ffmpeg's stderr; removed when it ends.
const WORK: &str = "video.tmp";
/// How long a job waits between looks at a busy host.
const BUSY_POLL: Duration = Duration::from_secs(2);
/// The process-group id of the running ffmpeg, in [`WORK`]: how a worker finds one its
/// predecessor left behind.
const PGID_FILE: &str = "ffmpeg.pgid";
/// How many shutdowns a recording's transcode survives before it is `failed`.
const MAX_INTERRUPTS: usize = 5;
/// The warning an interrupted transcode leaves; its count is the retry count.
const INTERRUPTED: &str = "transcode_interrupted:";
/// The warning of audio kept after an I/O failure; the audio retry's marker.
const AUDIO_KEPT: &str = "audio_kept:";
/// The warning of one failed audio retry (`audio_retry_failed:<reason>`); their count is the attempts made.
const AUDIO_RETRY_FAILED: &str = "audio_retry_failed:";
/// How many times a worker re-muxes a kept take's audio before it leaves it, with the reasons recorded.
const MAX_AUDIO_RETRIES: usize = 3;
/// How often the watcher looks for a shutdown while ffmpeg runs.
const STOP_POLL: Duration = Duration::from_millis(50);

/// What the transcode asks of ffmpeg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preset {
    /// Two-pass constant quality: the smallest file.
    Size,
    /// One pass, a faster encoder setting: a larger file.
    Fast,
    /// No transcode: the H.264 segments are the recording.
    Off,
}

impl Preset {
    pub(crate) fn parse(s: &str) -> Result<Preset, String> {
        match s {
            "size" => Ok(Preset::Size),
            "fast" => Ok(Preset::Fast),
            "off" => Ok(Preset::Off),
            other => Err(format!("`transcode` is size, fast or off, not `{other}`")),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Preset::Size => "size",
            Preset::Fast => "fast",
            Preset::Off => "off",
        }
    }

    fn passes(self) -> u32 {
        if self == Preset::Size { 2 } else { 1 }
    }
}

/// Takes the host's transcode lock, or `None` when another process holds it (it runs the queue).
/// Released when it is dropped, or by the kernel if the process dies.
pub(crate) fn host_lock(root: &Path) -> io::Result<Option<TranscodeLock>> {
    queue::try_transcode_lock(&RecordingStore::new(root))
}

static HOST_LOAD: AtomicUsize = AtomicUsize::new(0);

/// Marks a boot or a settle running in this process while it lives; the worker waits for none.
pub struct HostLoad(());

impl Drop for HostLoad {
    fn drop(&mut self) {
        HOST_LOAD.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The load `method` puts on the host, when it is a boot or a settle.
pub fn host_load(method: &str) -> Option<HostLoad> {
    matches!(method, "boot" | "boot_many" | "settle").then(|| {
        HOST_LOAD.fetch_add(1, Ordering::AcqRel);
        HostLoad(())
    })
}

/// Whether a boot or a settle is running in this process.
pub(crate) fn host_busy() -> bool {
    HOST_LOAD.load(Ordering::Acquire) > 0
}

/// Flushes a file's bytes or a directory's entries to disk.
pub(crate) fn sync_path(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        sim_core::perf::sync_dir(path);
        return Ok(());
    }
    fs::OpenOptions::new().write(true).open(path)?.sync_all()
}

/// What a job needs from the host.
pub(crate) struct Env {
    pub ffmpeg: Report,
    /// The programs that lower ffmpeg's priority, outermost first, each with its arguments.
    pub wrappers: Vec<Vec<String>>,
    /// Whether the host is booting or settling devices: the worker waits.
    pub busy: fn() -> bool,
    /// How long the worker sleeps between checks of `busy`.
    pub busy_poll: Duration,
    /// Makes a file's bytes, or a directory's entries, durable.
    pub sync: fn(&Path) -> io::Result<()>,
    /// Whether a finished file is the recording's WebM: `(file, span_ns, offset_ns, frame_interval_ns)`.
    pub verify: fn(&Path, u64, u64, u64) -> Result<(), String>,
    /// Whether simee is shutting down: the running ffmpeg's group is killed and the job retried.
    pub stop: fn() -> bool,
}

/// Why the host can't transcode now.
#[derive(Clone, Debug)]
pub(crate) struct NoEnv {
    pub why: String,
    /// There is an ffmpeg and it didn't answer: it may soon, so what waits goes on waiting.
    pub unanswered: bool,
}

impl Env {
    /// The host's ffmpeg (an error with the install hint when it is missing or lacks an encoder).
    pub(crate) fn host() -> Result<Env, NoEnv> {
        Env::of(&ffmpeg::status())
    }

    pub(crate) fn of(status: &ffmpeg::Status) -> Result<Env, NoEnv> {
        let unanswered = matches!(status, ffmpeg::Status::Unanswered { .. });
        let report = status.require().map_err(|why| NoEnv { why, unanswered })?.clone();
        Ok(Env {
            ffmpeg: report,
            wrappers: priority_wrappers(std::env::consts::OS, |n| sim_core::exe::find(n).is_some()),
            busy: host_busy,
            busy_poll: BUSY_POLL,
            sync: sync_path,
            verify,
            stop: crate::shutdown::shutting_down,
        })
    }
}

/// `taskpolicy -b` (macOS background QoS), `ionice -c3` (Linux, when present) and `nice -n 19`.
pub(crate) fn priority_wrappers(os: &str, has: impl Fn(&str) -> bool) -> Vec<Vec<String>> {
    let words = |w: &[&str]| w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let mut out = Vec::new();
    match os {
        "macos" if has("taskpolicy") => out.push(words(&["taskpolicy", "-b"])),
        "linux" if has("ionice") => out.push(words(&["ionice", "-c3"])),
        _ => {}
    }
    if os != "windows" && has("nice") {
        out.push(words(&["nice", "-n", "19"]));
    }
    out
}

/// The transcode of one recording, as arguments to ffmpeg.
pub(crate) struct Plan<'a> {
    pub preset: Preset,
    pub input: Input<'a>,
    pub out: &'a Path,
    pub pass_log: &'a Path,
    pub audio: Option<AudioIn<'a>>,
    /// The option that keeps each frame's own time, the one the probed ffmpeg knows: `-fps_mode`,
    /// or `-vsync` on an ffmpeg older than 5.1 (#1617).
    pub sync: &'a str,
    /// The last frame held to the span's end ([`hold_for`]).
    pub hold: Option<Hold>,
    /// The size every picture is placed in, for a recording whose picture changed size ([`Layout::fit`]).
    pub fit: Option<(u32, u32)>,
    /// The colors of the recording's pictures, said to ffmpeg and written into the WebM.
    pub color: Color,
}

/// The recording's audio (#1057): its PCM segments laid out from the video's first frame
/// ([`pcm::assemble`]) as one s16le stereo file, and the Opus encoder's arguments.
#[derive(Clone, Copy)]
pub(crate) struct AudioIn<'a> {
    pub pcm: &'a Path,
    pub rate: u32,
    pub encoder: &'a [&'a str],
}

/// A still tail (#1792): an Android display sends nothing while the screen doesn't change, so a
/// take's last sample can be seconds before its span ends. The transcode clones that frame once
/// and shows the clone at `end_ns`, so the WebM's last frame is at the end, as [`webm::check`]
/// wants. Both times are since the first frame, which is where ffmpeg starts the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Hold {
    pub last_ns: u64,
    pub end_ns: u64,
}

impl Hold {
    /// The filter: `tpad` clones the last frame once, `setpts` moves frames after the last (only
    /// the clone; a millisecond of margin for rounding) to the end.
    fn filter(self) -> String {
        let secs = |ns: u64| format!("{}.{:09}", ns / 1_000_000_000, ns % 1_000_000_000);
        format!("tpad=stop_mode=clone:stop=1,setpts=if(gt(PTS*TB\\,{})\\,{}/TB\\,PTS)", secs(self.last_ns + 1_000_000), secs(self.end_ns))
    }
}

/// Where the pictures of a recording lie in a video of one size (#6295).
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Layout {
    /// As the segments have them ([`segment_pictures`]).
    pictures: Vec<Picture>,
    /// The video's size when its picture changes size on the way (the device turned, or was folded);
    /// `None` when it never does.
    pub fit: Option<(u32, u32)>,
}

impl Layout {
    /// The layout for the segments of the recording in `dir`; the empty one when they can't be read.
    ///
    /// A foldable's video is as wide and as high as its widest and highest picture, so neither screen is
    /// shrunk. A phone that turned keeps its first picture's size, as ever: a player that knows nothing of
    /// [`Picture::rect`] then shows most recordings without bars.
    pub fn of(dir: &Path, m: &Manifest) -> Layout {
        let pictures = segment_pictures(dir, m).unwrap_or_default();
        let size = |p: &Picture| (p.width, p.height);
        let Some(first) = pictures.first().map(size) else { return Layout::default() };
        if pictures.iter().all(|p| size(p) == first) {
            return Layout { pictures, fit: None };
        }
        let two_screens = m.device.displays.len() > 1 || pictures.iter().any(|p| p.display.is_some() || !same_shape(size(p), first));
        let largest = pictures.iter().map(size).fold(first, |(w, h), s| (w.max(s.0), h.max(s.1)));
        Layout { fit: Some(if two_screens { largest } else { first }), pictures }
    }

    /// The pictures as [`fit_filter`] places them, at the segments' times.
    pub(crate) fn placed(&self) -> Vec<Picture> {
        let place = |p: &Picture| Picture { rect: Some(rect_in((p.width, p.height), self.fit)), ..p.clone() };
        self.pictures.iter().map(place).collect()
    }

    /// The pictures in the finished `webm` of a recording whose first frame is at `offset_ns`: each with its
    /// place, from the time of its first frame there. A WebM's times are whole milliseconds, so that time is
    /// up to half a one from the segments'.
    fn in_webm(self, webm: &Path, offset_ns: u64) -> Layout {
        let from = self.pictures.first().map_or(0, |p| p.t_ns);
        let frames = match self.pictures.len() {
            0 | 1 => Vec::new(),
            _ => File::open(webm).ok().and_then(|f| webm::video_frames(BufReader::new(f)).ok()).unwrap_or_default(),
        };
        let mut pictures: Vec<Picture> = Vec::new();
        for mut p in self.pictures {
            let pts = p.t_ns.saturating_sub(from);
            let shown = frames.iter().map(|(t, _)| *t).min_by_key(|t| t.abs_diff(pts)).unwrap_or(pts);
            p.t_ns = webm::recording_time(shown, offset_ns);
            p.rect = Some(rect_in((p.width, p.height), self.fit));
            // Of two that start at one frame, only the later is seen.
            pictures.pop_if(|last| last.t_ns >= p.t_ns);
            pictures.push(p);
        }
        Layout { pictures, fit: self.fit }
    }

    /// Puts it in the manifest of a recording whose WebM is in place.
    fn write(self, video: &mut Video) {
        // Without a known picture the manifest keeps what it says.
        if let Some(first) = self.pictures.first() {
            (video.width, video.height) = self.fit.unwrap_or((first.width, first.height));
            video.pictures = self.pictures;
        }
    }
}

/// Where [`fit_filter`] puts a picture of this size: the same arithmetic. With no `fit` the picture is the video.
fn rect_in((width, height): (u32, u32), fit: Option<(u32, u32)>) -> Rect {
    let Some((w, h)) = fit else { return Rect { width, height, ..Rect::default() } };
    let scaled = |side: u32, other: u32, most: u32, other_most: u32| {
        let kept = u64::from(side) * u64::from(other_most) / u64::from(other.max(1));
        (u64::from(side.min(most)).min(kept).max(2) & !1) as u32
    };
    let (rw, rh) = (scaled(width, height, w, h), scaled(height, width, h, w));
    let middle = |room: u32, side: u32| room.saturating_sub(side) / 4 * 2;
    Rect { x: middle(w, rw), y: middle(h, rh), width: rw, height: rh, ..Rect::default() }
}

/// The filter that shows each picture whole and in its own shape, centered on black: a video has one
/// size, and ffmpeg stretches a later picture of another shape to it. A picture that fits keeps its
/// pixels; a larger one is scaled down. Sides and margins are even, as the chroma's half resolution
/// needs, by [`rect_in`]'s sums and not by options whose rounding ffmpeg could change.
pub(crate) fn fit_filter((w, h): (u32, u32)) -> String {
    let side = |a: &str, b: &str, most: u32, other_most: u32| format!("2*floor(max(2\\,min(min({a}\\,{most})\\,{a}*{other_most}/{b}))/2)");
    let (width, height) = (side("iw", "ih", w, h), side("ih", "iw", h, w));
    format!("scale=w={width}:h={height},pad={w}:{h}:2*floor((ow-iw)/4):2*floor((oh-ih)/4),setsar=1")
}

/// The hold a take needs: none while its last sample is within a frame of the end (what the check
/// accepts as it is), or when the segments' times can't be read (the check then decides).
/// `times` is [`source_times`]; `end_ns` is `span - offset`.
pub(crate) fn hold_for(times: Option<(u64, u64)>, end_ns: u64, frame_interval_ns: u64) -> Option<Hold> {
    let (first, last) = times?;
    let last_ns = last.checked_sub(first)?;
    (end_ns > last_ns.saturating_add(frame_interval_ns)).then_some(Hold { last_ns, end_ns })
}

/// The colors of a recording's segments, by the first one's init.
pub(crate) fn color_of(video: &Path) -> Color {
    let first = || index_runs(video).ok()?.into_iter().next().map(|(init, _)| init);
    first().and_then(|init| fmp4_read::read_init(&fs::read(video.join(init)).ok()?).ok()).map_or(Color::SCREEN, |init| init.color)
}

/// The first and last samples' times, on the segments' own clock, from the first and last
/// segments the index names.
pub(crate) fn source_times(video: &Path) -> Option<(u64, u64)> {
    let runs = index_runs(video).ok()?;
    let time = |init: &str, seg: &str, last: bool| sample_time(video, init, seg, last);
    let (first_init, first_segs) = runs.first()?;
    let (last_init, last_segs) = runs.last()?;
    Some((time(first_init, first_segs.first()?, false)?, time(last_init, last_segs.last()?, true)?))
}

/// The time, on the segments' clock, of the first or last sample of `seg` (read with `init`).
fn sample_time(video: &Path, init: &str, seg: &str, last: bool) -> Option<u64> {
    let timescale = fmp4_read::read_init(&fs::read(video.join(init)).ok()?).ok()?.timescale;
    let s = fmp4_read::read_segment(&fs::read(video.join(seg)).ok()?).ok()?;
    let i = if last { s.samples.len().checked_sub(1)? } else { 0 };
    s.time_ns(i, timescale, 0)
}

/// Each run's first sample's time, in [`concat_runs`]'s order; `None` where it can't be read.
fn run_starts(video: &Path) -> Vec<Option<u64>> {
    let Ok(runs) = index_runs(video) else { return Vec::new() };
    runs.iter().map(|(init, segs)| sample_time(video, init, segs.first()?, false)).collect()
}

/// What ffmpeg reads.
#[derive(Clone, Copy)]
pub(crate) enum Input<'a> {
    /// One concatenated fragmented MP4.
    File(&'a Path),
    /// An `.ffconcat` list of them (the SPS or PPS changed mid-recording).
    Concat(&'a Path),
}

/// The arguments of pass `pass` (1-based) of `plan`; a one-pass preset has only pass 1.
pub(crate) fn args(plan: &Plan<'_>, pass: u32) -> Vec<String> {
    // No `-copyts`: ffmpeg starts the output at the input's first frame, which is how a ring save
    // (its segments' `tfdt` still on the ring's clock, `video.tfdt_base_ns` past 0) comes out at 0.
    let mut a: Vec<String> =
        ["-y", "-hide_banner", "-nostdin", "-loglevel", "error", "-nostats", "-progress", "pipe:1"].map(String::from).into();
    match plan.input {
        Input::File(p) => a.extend(["-i".into(), p.display().to_string()]),
        Input::Concat(p) => a.extend(["-f", "concat", "-safe", "0", "-i"].map(String::from).into_iter().chain([p.display().to_string()])),
    }
    let last = pass >= plan.preset.passes();
    // Only the pass that writes the WebM reads the audio. It starts at the video's first frame
    // (the assembly placed every segment by its `t_ns` less `offset_ns`), as ffmpeg starts the
    // output there.
    let audio = plan.audio.filter(|_| last);
    if let Some(audio) = audio {
        a.extend(["-f", "s16le", "-ar"].map(String::from));
        a.extend([audio.rate.to_string(), "-ac".into(), pcm::CHANNELS.to_string(), "-i".into(), audio.pcm.display().to_string()]);
    }
    let (crf, cpu) = if plan.preset == Preset::Fast { ("38", "5") } else { ("36", "2") };
    a.extend(["-map", "0:v:0"].map(String::from));
    a.extend(vp9(crf, cpu, plan.sync));
    // In every pass: a second pass reads the first's statistics frame by frame.
    let filters = std::iter::once(plan.color.ffmpeg_label()).chain(plan.fit.map(fit_filter)).chain(plan.hold.map(Hold::filter));
    a.extend(["-vf".into(), filters.collect::<Vec<String>>().join(",")]);
    a.extend(plan.color.ffmpeg_output().map(String::from));
    if plan.preset.passes() > 1 {
        a.extend(["-pass".into(), pass.to_string(), "-passlogfile".into(), plan.pass_log.display().to_string()]);
    }
    if !last {
        a.extend(["-an", "-f", "null", "-"].map(String::from));
        return a;
    }
    match audio {
        Some(audio) => {
            a.extend(["-map".into(), "1:a:0".into()]);
            a.extend(audio.encoder.iter().map(|s| (*s).to_owned()));
            a.extend(["-b:a", "48k", "-vbr", "on", "-application", "audio"].map(String::from));
        }
        None => a.push("-an".into()),
    }
    a.extend(["-f".into(), "webm".into(), plan.out.display().to_string()]);
    a
}

/// The video encoder's options.
pub(crate) fn vp9(crf: &str, cpu: &str, sync: &str) -> Vec<String> {
    let mut a: Vec<String> = ["-c:v", ffmpeg::VIDEO_ENCODER, "-b:v", "0", "-crf", crf].map(String::from).into();
    a.extend(["-deadline", "good", "-cpu-used", cpu, "-row-mt", "1", "-tune-content", "screen"].map(String::from));
    a.extend(["-g", "60", "-auto-alt-ref", "0", sync, "vfr"].map(String::from));
    // The encoder's time base is otherwise one over the input's average frame rate, a few frames a
    // second for a mostly still iOS take (#1875): every frame, the hold's clone too, moved onto a
    // grid that coarse. A WebM keeps milliseconds, so the encoder does too.
    a.extend(["-enc_time_base:v", "1/1000"].map(String::from));
    a
}

/// `argv` for one ffmpeg run: the priority wrappers, then ffmpeg.
pub(crate) fn command_line(env: &Env, ffmpeg_args: Vec<String>) -> Vec<String> {
    let mut argv: Vec<String> = env.wrappers.iter().flatten().cloned().collect();
    argv.push(env.ffmpeg.path.display().to_string());
    argv.extend(ffmpeg_args);
    argv
}

fn progress_map() -> MutexGuard<'static, HashMap<String, f64>> {
    static MAP: OnceLock<Mutex<HashMap<String, f64>>> = OnceLock::new();
    MAP.get_or_init(Mutex::default).lock().unwrap_or_else(|p| p.into_inner())
}

/// How far the running transcode of `id` has got, 0 to 1, when this process is running it.
pub(crate) fn progress_of(id: &str) -> Option<f64> {
    progress_map().get(id).copied()
}

/// Bytes of video waiting for a transcode. The backlog ceiling counts whole directories
/// (`queue::backlog`), so this is for the tests that say what is queued.
#[allow(dead_code, reason = "read by this module's tests")]
pub(crate) fn pending_bytes(store: &RecordingStore) -> io::Result<u64> {
    Ok(store.list(None)?.iter().filter(|m| is_pending(m)).filter_map(|m| m.video.as_ref()).map(|v| v.bytes).sum())
}

/// Whether the manifest is in the queue.
pub(crate) fn is_pending(m: &Manifest) -> bool {
    queue::is_pending(m)
}

/// Whether the recording's audio waits for a retry: its WebM is committed, `audio/` was kept after
/// an I/O failure (`audio_kept:`), and fewer than [`MAX_AUDIO_RETRIES`] retries have failed.
pub(crate) fn is_audio_pending(m: &Manifest) -> bool {
    !m.state.is_live()
        && m.video.as_ref().is_some_and(|v| v.state == VideoState::Webm)
        && m.audio.as_ref().is_some_and(|a| a.state == VideoState::Segments)
        && m.warnings.iter().any(|w| w.starts_with(AUDIO_KEPT))
        && m.warnings.iter().filter(|w| w.starts_with(AUDIO_RETRY_FAILED)).count() < MAX_AUDIO_RETRIES
}

/// Whether the host has any recording to transcode or any kept audio to retry.
pub(crate) fn has_work(store: &RecordingStore) -> io::Result<bool> {
    Ok(store.list(None)?.iter().any(|m| is_pending(m) || is_audio_pending(m)))
}

/// How a job ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Committed,
    /// Kept as segments; the manifest says why.
    Failed(String),
    /// A signal ended ffmpeg: back to `segments`, retried by the next worker.
    Interrupted(String),
}

/// Why a job stopped.
enum Stop {
    Failed(String),
    Interrupted(String),
}

impl From<String> for Stop {
    fn from(reason: String) -> Stop {
        Stop::Failed(reason)
    }
}

/// Runs every pending job, one at a time, until none is left; `Ok(0)` when another process holds
/// the host lock. Stops with the error when the host can't transcode at all (no ffmpeg).
pub(crate) fn drain(store: &RecordingStore, env: &Env) -> Result<usize, String> {
    let _ = store.sweep();
    drain_with(store, env, &|| {})
}

/// The next recording waiting for a worker that no running take owns and `tried` doesn't hold.
fn next_pending(store: &RecordingStore, tried: &[(String, String)]) -> Result<Option<Manifest>, String> {
    let next = store.list(None).map_err(|e| e.to_string())?.into_iter().find(|m| {
        is_pending(m) && !tried.contains(&(m.device.id.clone(), m.id.clone())) && !crate::has_live_owner(store, &m.device.id, &m.id)
    });
    Ok(next)
}

/// The next recording whose kept audio waits for a retry and `tried` doesn't hold.
fn next_audio_pending(store: &RecordingStore, tried: &[(String, String)]) -> Result<Option<Manifest>, String> {
    let next = store.list(None).map_err(|e| e.to_string())?.into_iter().find(|m| {
        is_audio_pending(m) && !tried.contains(&(m.device.id.clone(), m.id.clone())) && !crate::has_live_owner(store, &m.device.id, &m.id)
    });
    Ok(next)
}

/// How long [`retake_lock`] waits for a lock this process just released.
const RETAKE_WAIT: Duration = Duration::from_secs(10);

/// Takes the host lock again right after this process released it, with work waiting. A child
/// forked by another thread between its `fork` and `exec` holds a copy of the lock's descriptor
/// (the lock lives with the open file, so it outlasts our close until that `exec`): the lock then
/// looks taken for a moment by a holder that will never scan. A real holder takes the lock and
/// scans after our release, so it finds the work; waiting out a phantom one is bounded by `RETAKE_WAIT`.
/// A shutdown (`stop`) ends the wait at once: the shutdown waits less than `RETAKE_WAIT`, and a job
/// would not start anyway.
fn retake_lock(root: &Path, stop: fn() -> bool) -> Result<Option<TranscodeLock>, String> {
    let deadline = Instant::now() + RETAKE_WAIT;
    loop {
        if let Some(lock) = host_lock(root).map_err(|e| format!("{LOCK}: {e}"))? {
            return Ok(Some(lock));
        }
        if stop() || Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// [`drain`], calling `settled` once the last scan found nothing and the host lock is still held
/// (the moment a take ending in another process loses its wakeup: its worker finds the lock taken).
fn drain_with(store: &RecordingStore, env: &Env, settled: &dyn Fn()) -> Result<usize, String> {
    drain_jobs(store, env, settled, &|device, id, audio| {
        let done = if audio { retry_audio(store, env, device, id).map(drop) } else { run_job(store, env, device, id).map(drop) };
        // A failure here is made up for by the next listing.
        let _ = store.settle(device, id);
        done
    })
}

/// [`drain_with`] with the work of one recording (`device`, `id`, whether it is the audio retry)
/// given as `job`: the queue's own logic, and what the Tear model replaces the encode in.
fn drain_jobs(
    store: &RecordingStore,
    env: &Env,
    settled: &dyn Fn(),
    job: &dyn Fn(&str, &str, bool) -> Result<(), String>,
) -> Result<usize, String> {
    let mut done = 0;
    let mut tried: Vec<(String, String)> = Vec::new();
    let mut tried_audio: Vec<(String, String)> = Vec::new();
    let mut released = false;
    loop {
        let lock =
            if released { retake_lock(store.root(), env.stop)? } else { host_lock(store.root()).map_err(|e| format!("{LOCK}: {e}"))? };
        let Some(_lock) = lock else {
            return Ok(done);
        };
        while let Some(m) = next_pending(store, &tried)? {
            // A shutdown starts no job: each would be killed at once, spending a retry.
            if (env.stop)() {
                return Ok(done);
            }
            tried.push((m.device.id.clone(), m.id.clone()));
            job(&m.device.id, &m.id, false)?;
            done += 1;
        }
        // Then the audio an earlier transcode kept, once each per worker.
        while let Some(m) = next_audio_pending(store, &tried_audio)? {
            if (env.stop)() {
                return Ok(done);
            }
            tried_audio.push((m.device.id.clone(), m.id.clone()));
            job(&m.device.id, &m.id, true)?;
            done += 1;
        }
        settled();
        drop(_lock);
        released = true;
        // A worker that came while we held the lock went away empty-handed: look once more now it is free.
        if next_pending(store, &tried)?.is_none() && next_audio_pending(store, &tried_audio)?.is_none() {
            return Ok(done);
        }
    }
}

/// What a worker thread of [`Kicker`] does for one recordings root.
fn work(root: &Path) {
    let _ = drain_on(&RecordingStore::new(root.to_owned()), &|_| true, &Env::host, &second_look);
}

/// How long after an ffmpeg wasn't found it is looked for again: an upgrade takes the old one away first.
const SECOND_LOOK: Duration = Duration::from_secs(5);

/// Waits [`SECOND_LOOK`]; `false` at once when simee is shutting down.
pub(crate) fn second_look() -> bool {
    let until = Instant::now() + SECOND_LOOK;
    while Instant::now() < until {
        if crate::shutdown::shutting_down() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// [`drain`] with the ffmpeg that `look` finds. Where there is none that can transcode, and a second look after
/// `pause` says so too, those of the waiting recordings that `ours` names are marked so ([`mark_unavailable`]);
/// one that didn't answer leaves them all waiting. The reason is the error.
pub(crate) fn drain_on(
    store: &RecordingStore,
    ours: &dyn Fn(&Manifest) -> bool,
    look: &dyn Fn() -> Result<Env, NoEnv>,
    pause: &dyn Fn() -> bool,
) -> Result<usize, String> {
    let first = match look() {
        Ok(env) => return drain(store, &env),
        Err(no) => no,
    };
    let _ = store.sweep();
    let waits = |m: &Manifest| (is_pending(m) || is_audio_pending(m)) && ours(m);
    if first.unanswered || !store.list(None).map_err(|e| e.to_string())?.iter().any(waits) || !pause() {
        return Err(first.why);
    }
    match look() {
        Ok(env) => drain(store, &env),
        Err(no) if no.unanswered => Err(no.why),
        Err(NoEnv { why, .. }) => match mark_unavailable(store, ours, &why) {
            Ok(_) => Err(why),
            Err(e) => Err(format!("{why}; the recordings that wait couldn't be marked: {e}")),
        },
    }
}

/// With no usable ffmpeg, what is queued and `ours` names stays H.264: `transcode_off`, with the reason (the
/// install hint) in `warnings`, so it isn't pending forever or counted in the backlog. Returns how many.
/// It takes the host lock (the transcoding process owns what it is encoding); another process
/// holding it runs the queue, so nothing is marked then. A WebM whose sound was kept is final as it is,
/// and its manifest is made to say so when a retry was cut off.
pub(crate) fn mark_unavailable(store: &RecordingStore, ours: &dyn Fn(&Manifest) -> bool, why: &str) -> io::Result<usize> {
    let _ = store.sweep();
    let Some(_lock) = host_lock(store.root())? else { return Ok(0) };
    let mut marked = 0;
    for m in store.list(None)?.into_iter().filter(|m| is_pending(m) && ours(m)) {
        if crate::has_live_owner(store, &m.device.id, &m.id) {
            continue;
        }
        let warning = format!("transcode_off:{}", masked(why, None));
        store.update(&m.device.id, &m.id, |m| {
            if is_pending(m) {
                m.transcode_off = true;
                m.warnings.push(warning);
            }
        })?;
        let _ = store.settle(&m.device.id, &m.id);
        marked += 1;
    }
    for m in store.list(None)?.into_iter().filter(|m| is_audio_pending(m) && ours(m)) {
        let (device, id) = (&m.device.id, &m.id);
        let dir = store.dir(device, id)?;
        let said = m.video.as_ref().map(|v| v.bytes);
        if fs::metadata(dir.join(WEBM)).ok().map(|f| f.len()) == said || crate::has_live_owner(store, device, id) {
            continue;
        }
        store.update(device, id, |m| measure_webm(m, &dir))?;
        let _ = store.settle(device, id);
    }
    Ok(marked)
}

#[derive(Default)]
struct KickState {
    running: bool,
    /// Roots kicked and not yet taken by the worker.
    pending: Vec<PathBuf>,
}

/// Runs a worker thread at a time over the roots kicked. A kick that arrives while the worker runs
/// is queued under the same lock the worker takes it from and decides to stop under, so it is
/// never lost between the worker's last scan and its exit.
#[derive(Default)]
pub(crate) struct Kicker(Arc<Mutex<KickState>>);

impl Kicker {
    pub(crate) fn kick(&self, root: PathBuf, work: impl Fn(&Path) + Send + 'static) {
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if !state.pending.contains(&root) {
            state.pending.push(root);
        }
        if std::mem::replace(&mut state.running, true) {
            return;
        }
        let shared = Arc::clone(&self.0);
        let spawned = std::thread::Builder::new().name("simee-transcode".into()).spawn(move || {
            loop {
                let roots = {
                    let mut state = shared.lock().unwrap_or_else(|p| p.into_inner());
                    if state.pending.is_empty() {
                        state.running = false;
                        return;
                    }
                    std::mem::take(&mut state.pending)
                };
                for root in roots {
                    work(&root);
                }
            }
        });
        if spawned.is_err() {
            state.running = false;
            state.pending.clear();
        }
    }

    /// Waits until no worker thread runs, or `timeout` passes; whether none runs.
    pub(crate) fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if !self.0.lock().unwrap_or_else(|p| p.into_inner()).running {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// What the Tear models (`tear/`) drive: the worker queue with its job replaced by a function,
/// and the host lock, as two processes take it.
#[cfg(feature = "tear")]
pub mod tear {
    use super::*;

    static STOP: AtomicBool = AtomicBool::new(false);

    /// Whether simee is shutting down, as `Env::stop` reads it.
    pub fn set_stop(on: bool) {
        STOP.store(on, Ordering::SeqCst);
    }

    /// What a worker does for one recording: `(device, id, audio_retry)`.
    pub type Job = Arc<dyn Fn(&str, &str, bool) -> Result<(), String> + Send + Sync>;

    /// A [`Kicker`] whose workers run [`drain_jobs`] with a given job.
    #[derive(Default)]
    pub struct Queue(Kicker);

    impl Queue {
        /// [`kick`] for `root`, the worker running `job` for each pending recording and calling
        /// `settled` as [`drain_with`] does.
        pub fn kick(&self, root: PathBuf, job: Job, settled: Arc<dyn Fn() + Send + Sync>) {
            self.0.kick(root, move |root| {
                let env = Env {
                    ffmpeg: Report {
                        path: PathBuf::new(),
                        origin: ffmpeg::Origin::Env,
                        version: String::new(),
                        video: true,
                        audio: None,
                        sync: None,
                        unknown_options: Vec::new(),
                    },
                    wrappers: Vec::new(),
                    busy: || false,
                    busy_poll: Duration::from_millis(10),
                    sync: |_| Ok(()),
                    verify: |_, _, _, _| Ok(()),
                    stop: || STOP.load(Ordering::SeqCst),
                };
                let _ = drain_jobs(&RecordingStore::new(root.to_owned()), &env, &*settled, &*job);
            });
        }

        /// [`Kicker::wait_idle`].
        pub fn wait_idle(&self, timeout: Duration) -> bool {
            self.0.wait_idle(timeout)
        }
    }

    /// [`host_lock`]: another process's hold of the queue is one of these.
    pub fn host_lock(root: &Path) -> io::Result<Option<TranscodeLock>> {
        super::host_lock(root)
    }

    /// How long a shutdown waits for the worker.
    pub const SHUTDOWN_WAIT: Duration = super::SHUTDOWN_WAIT;

    /// Another process's live take: holds the lock that marks the recording's directory as being
    /// written, until the file is dropped or unlocked.
    pub fn hold_live(root: &Path, device: &str, id: &str) -> io::Result<File> {
        crate::hold_live(&RecordingStore::new(root.to_owned()), device, id)
    }

    /// [`crate::has_live_owner`] for the recording `id` of `device`.
    pub fn has_live_owner(root: &Path, device: &str, id: &str) -> bool {
        crate::has_live_owner(&RecordingStore::new(root.to_owned()), device, id)
    }
}

/// This process's worker threads.
static KICKER: OnceLock<Kicker> = OnceLock::new();

/// How long a shutdown waits for the transcode worker: its watcher kills ffmpeg within
/// `STOP_POLL`, then the job writes its `transcode_interrupted` warning.
pub(crate) const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

/// Starts [`drain`] on a low-priority thread of this process unless one is running; a kick while
/// it runs makes it scan again.
pub(crate) fn kick(root: PathBuf) {
    KICKER.get_or_init(Kicker::default).kick(root, work);
}

/// For a shutdown: waits up to `SHUTDOWN_WAIT` for this process's worker to kill its ffmpeg and
/// requeue the job. Without it the process exits first, leaving ffmpeg running and the recording
/// `transcoding` with no warning, for the next startup to treat as a crash.
pub fn wait_for_shutdown() {
    if let Some(kicker) = KICKER.get() {
        kicker.wait_idle(SHUTDOWN_WAIT);
    }
}

/// Transcodes one recording. `Err` is a host problem that leaves it queued; `Ok(Failed)` is this
/// recording's own, recorded in its manifest.
pub(crate) fn run_job(store: &RecordingStore, env: &Env, device: &str, id: &str) -> Result<Outcome, String> {
    let recording = store.open(device, id).map_err(|e| e.to_string())?;
    let m = recording.manifest;
    if !is_pending(&m) {
        return Ok(Outcome::Failed("not pending".into()));
    }
    let dir = recording.dir;
    let preset = m
        .video
        .as_ref()
        .and_then(|v| v.transcode.as_ref())
        .and_then(|t| Preset::parse(&t.preset).ok())
        .filter(|p| *p != Preset::Off)
        .unwrap_or(Preset::Size);
    while (env.busy)() {
        std::thread::sleep(env.busy_poll);
    }
    store.update(device, id, |m| set_state(m, VideoState::Transcoding)).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let layout = Layout::of(&dir, &m);
    let result = encode(env, &dir, &m, preset, id, layout.fit);
    progress_map().remove(id);
    let _ = fs::remove_file(dir.join(PART));
    let _ = fs::remove_dir_all(dir.join(WORK));
    match result {
        Ok((bytes, fate)) => {
            let seconds = started.elapsed().as_secs_f64();
            let tool = format!("ffmpeg {}", env.ffmpeg.version);
            let layout = layout.in_webm(&dir.join(WEBM), m.video.as_ref().map_or(0, |v| v.offset_ns));
            store
                .update(device, id, |m| {
                    if let Some(v) = m.video.as_mut() {
                        layout.write(v);
                        v.state = VideoState::Webm;
                        v.codec = "vp9".into();
                        v.file = Some(WEBM.into());
                        v.bytes = bytes;
                        v.transcode = Some(Transcode { preset: preset.as_str().into(), tool, seconds, extra: Default::default() });
                    }
                    // The WebM replaces `audio/` when it carries it or there was nothing to carry; audio
                    // that couldn't be read for a reason that may pass is kept, entry and all.
                    let warnings = match &fate {
                        AudioFate::Absent => Vec::new(),
                        AudioFate::Kept(why) => vec![why.clone()],
                        AudioFate::Muxed(warnings) => {
                            m.audio = Some(Audio::in_webm(m.audio.as_ref()));
                            warnings.clone()
                        }
                        AudioFate::Dropped(why) => {
                            m.audio = None;
                            why.iter().cloned().collect()
                        }
                    };
                    for w in warnings.iter().map(|w| masked(w, Some(&dir))) {
                        if !m.warnings.contains(&w) {
                            m.warnings.push(w);
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            // The manifest says `webm` (and the WebM is durable, see `encode`) before the segments
            // go: a crash between leaves both, for the next worker's sweep, and so does a client's hold.
            let _ = store.clear_superseded(device, id);
            Ok(Outcome::Committed)
        }
        Err(Stop::Interrupted(reason)) => {
            let tries = store.open(device, id).map_or(0, |r| r.manifest.warnings.iter().filter(|w| w.starts_with(INTERRUPTED)).count());
            if tries + 1 < MAX_INTERRUPTS {
                let warning = format!("{INTERRUPTED}{}", masked(&reason, Some(&dir)));
                store
                    .update(device, id, |m| {
                        set_state(m, VideoState::Segments);
                        m.warnings.push(warning);
                    })
                    .map_err(|e| e.to_string())?;
                return Ok(Outcome::Interrupted(reason));
            }
            fail(store, device, id, &dir, format!("interrupted_{MAX_INTERRUPTS}_times: {reason}"))
        }
        Err(Stop::Failed(reason)) => fail(store, device, id, &dir, reason),
    }
}

/// Re-muxes the audio a transcode kept into the recording's committed WebM, copying its video
/// (no re-encode). The WebM is replaced only by a checked, fsynced result; `audio/` goes only after
/// the manifest says the audio is in it, and the `audio_kept:` warning with it. A failure leaves
/// the WebM and `audio/` as they were and adds `audio_retry_failed:<reason>` (the attempt count,
/// bounded by [`MAX_AUDIO_RETRIES`]). `Err` is a host problem; nothing is recorded then.
pub(crate) fn retry_audio(store: &RecordingStore, env: &Env, device: &str, id: &str) -> Result<Outcome, String> {
    let recording = store.open(device, id).map_err(|e| e.to_string())?;
    let m = recording.manifest;
    if !is_audio_pending(&m) {
        return Ok(Outcome::Failed("not pending".into()));
    }
    let dir = recording.dir;
    while (env.busy)() {
        std::thread::sleep(env.busy_poll);
    }
    let result = remux_audio(store, env, &dir, &m, id);
    progress_map().remove(id);
    let _ = fs::remove_file(dir.join(PART));
    let _ = fs::remove_dir_all(dir.join(WORK));
    let failed = |why: String| -> Result<Outcome, String> {
        let warning = format!("{AUDIO_RETRY_FAILED}{}", masked(&why, Some(&dir)));
        let change = |m: &mut Manifest| {
            m.warnings.push(warning);
            measure_webm(m, &dir);
        };
        store.update(device, id, change).map_err(|e| e.to_string())?;
        Ok(Outcome::Failed(why))
    };
    match result {
        Ok(fate) => {
            let warnings = match &fate {
                AudioFate::Muxed(warnings) => warnings.clone(),
                AudioFate::Dropped(why) => why.iter().cloned().collect(),
                AudioFate::Kept(why) => return failed(why.clone()),
                AudioFate::Absent => Vec::new(),
            };
            store
                .update(device, id, |m| {
                    measure_webm(m, &dir);
                    m.audio = if matches!(fate, AudioFate::Muxed(_)) { Some(Audio::in_webm(m.audio.as_ref())) } else { None };
                    m.warnings.retain(|w| !w.starts_with(AUDIO_KEPT));
                    for w in warnings.iter().map(|w| masked(w, Some(&dir))) {
                        if !m.warnings.contains(&w) {
                            m.warnings.push(w);
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            let _ = store.clear_superseded(device, id);
            Ok(Outcome::Committed)
        }
        Err(Stop::Interrupted(reason)) => Ok(Outcome::Interrupted(reason)),
        Err(Stop::Failed(reason)) => failed(reason),
    }
}

/// Makes the manifest say the size of the WebM that is there: a retry that a crash or an error cut off may
/// have left its own in the old one's place.
fn measure_webm(m: &mut Manifest, dir: &Path) {
    if let (Some(v), Ok(file)) = (m.video.as_mut(), fs::metadata(dir.join(WEBM))) {
        v.bytes = file.len();
    }
}

/// Muxes `audio/` into a copy of the WebM and swaps the copy in: what became of the audio.
fn remux_audio(store: &RecordingStore, env: &Env, dir: &Path, m: &Manifest, id: &str) -> Result<AudioFate, Stop> {
    reap_stale(dir);
    let _ = fs::remove_file(dir.join(PART));
    let _ = fs::remove_dir_all(dir.join(WORK));
    let work = dir.join(WORK);
    fs::create_dir_all(&work).map_err(|e| format!("{WORK}: {e}"))?;
    let offset_ns = m.video.as_ref().map_or(0, |v| v.offset_ns);
    let (audio_pcm, fate) = assemble_audio(dir, m, &work, offset_ns, m.span.t1_ns);
    let encoder = env.ffmpeg.audio_args();
    let Some((pcm_path, rate)) = audio_pcm else {
        return Ok(fate);
    };
    if encoder.is_empty() {
        return Ok(AudioFate::Kept("audio_kept:no Opus encoder".into()));
    }
    let webm_path = dir.join(WEBM);
    let out = dir.join(PART);
    let mut a: Vec<String> =
        ["-y", "-hide_banner", "-nostdin", "-loglevel", "error", "-nostats", "-progress", "pipe:1"].map(String::from).into();
    a.extend(["-i".into(), webm_path.display().to_string()]);
    a.extend(["-f", "s16le", "-ar"].map(String::from));
    a.extend([rate.to_string(), "-ac".into(), pcm::CHANNELS.to_string(), "-i".into(), pcm_path.display().to_string()]);
    a.extend(["-map", "0:v:0", "-c:v", "copy", "-map", "1:a:0"].map(String::from));
    a.extend(encoder.iter().map(|s| (*s).to_owned()));
    a.extend(["-b:a", "48k", "-vbr", "on", "-application", "audio", "-f", "webm"].map(String::from));
    a.push(out.display().to_string());
    let span_ns = m.span.t1_ns.saturating_sub(m.span.t0_ns).max(1);
    run_ffmpeg(
        &command_line(env, a),
        &work,
        env.stop,
        |frac| {
            progress_map().insert(id.to_owned(), frac.clamp(0.0, 1.0));
        },
        span_ns,
    )?;
    let fps = m.video.as_ref().map_or(30, |v| v.fps_max).max(1);
    (env.verify)(&out, m.span.t1_ns, offset_ns, 1_000_000_000 / u64::from(fps))?;
    (env.sync)(&out).map_err(|e| format!("fsync {PART}: {e}"))?;
    // The one without the sound was sealed (`files.jsonl`): this is another file.
    let replace = |_: &mut Manifest| withdraw(dir, WEBM).and_then(|()| fs::rename(&out, &webm_path));
    store.update(&m.device.id, id, replace).and_then(|r| r).map_err(|e| format!("rename: {e}"))?;
    (env.sync)(dir).map_err(|e| format!("fsync {}: {e}", dir.display()))?;
    Ok(fate)
}

/// Keeps the segments and records why the transcode failed.
fn fail(store: &RecordingStore, device: &str, id: &str, dir: &Path, reason: String) -> Result<Outcome, String> {
    let _ = fs::remove_file(dir.join(WEBM).with_extension("webm.part"));
    let warning = format!("transcode_failed:{}", masked(&reason, Some(dir)));
    store
        .update(device, id, |m| {
            set_state(m, VideoState::Failed);
            m.warnings.push(warning);
        })
        .map_err(|e| e.to_string())?;
    Ok(Outcome::Failed(reason))
}

/// `text` as a manifest's warning may hold it: no path of this host, home folder or user name. A
/// file of the recording (`dir`) is named from its directory.
pub(crate) fn masked(text: &str, dir: Option<&Path>) -> String {
    host_text::mask(text, dir, host_text::Owner::host())
}

fn set_state(m: &mut Manifest, state: VideoState) {
    if let Some(v) = m.video.as_mut() {
        v.state = state;
    }
}

/// What the transcode did with a recording's live audio (`audio/`).
#[derive(Debug, PartialEq, Eq)]
enum AudioFate {
    /// It had none.
    Absent,
    /// In the WebM, with the warnings it raised (segments whose files are gone, left silent).
    Muxed(Vec<String>),
    /// Nothing to mux (no index lines, or every segment's file gone), and why when it isn't
    /// simply empty: `audio/` goes with the segments.
    Dropped(Option<String>),
    /// Not in the WebM for a reason that may pass (an I/O error reading it or writing the work
    /// file, no Opus encoder): `audio/` and the manifest's entry stay, for a later transcode.
    /// Audio never fails the video.
    Kept(String),
}

/// Lays the recording's audio segments out in `work/audio.pcm` from `from_ns` to `to_ns` (the
/// video's first frame to the span's end) at the rate most of it is at, each segment's rate read
/// from its index line (a recovered manifest has none). The file and its rate when there is
/// something to mux, and what becomes of the audio.
fn assemble_audio(dir: &Path, m: &Manifest, work: &Path, from_ns: u64, to_ns: u64) -> (Option<(PathBuf, u32)>, AudioFate) {
    let live = m.audio.as_ref().is_some_and(|a| a.state == VideoState::Segments) || dir.join(pcm::DIR).is_dir();
    if !live {
        return (None, AudioFate::Absent);
    }
    let kept = |why: String| (None, AudioFate::Kept(format!("audio_kept:{why}")));
    let lines = match pcm::read_index(dir) {
        Ok(lines) => lines,
        Err(e) => return kept(format!("{}: {e}", pcm::INDEX)),
    };
    if lines.is_empty() {
        return (None, AudioFate::Dropped(None));
    }
    let rate = pcm::output_rate(&lines);
    let path = work.join("audio.pcm");
    let written = File::create(&path).and_then(|file| {
        let mut out = BufWriter::new(file);
        let done = pcm::assemble(dir, &lines, rate, from_ns, to_ns, &mut out)?;
        out.flush()?;
        Ok(done)
    });
    let done = match written {
        Ok(done) => done,
        Err(e) => {
            let _ = fs::remove_file(&path);
            return kept(format!("audio: {e}"));
        }
    };
    let unreadable = (!done.missing.is_empty()).then(|| {
        let seqs: Vec<String> = done.missing.iter().map(u64::to_string).collect();
        format!("segments_missing:{}", seqs.join(","))
    });
    if done.frames == 0 {
        let _ = fs::remove_file(&path);
        return (None, AudioFate::Dropped(unreadable.map(|u| format!("audio_dropped:{u}"))));
    }
    (Some((path, rate)), AudioFate::Muxed(unreadable.map(|u| format!("audio_gaps:{u}")).into_iter().collect()))
}

/// Builds the inputs, runs the passes, checks and renames the output: the committed file's size,
/// and whether it carries the recording's audio.
fn encode(env: &Env, dir: &Path, m: &Manifest, preset: Preset, id: &str, fit: Option<(u32, u32)>) -> Result<(u64, AudioFate), Stop> {
    reap_stale(dir);
    let _ = fs::remove_file(dir.join(PART));
    let _ = fs::remove_dir_all(dir.join(WORK));
    let work = dir.join(WORK);
    fs::create_dir_all(&work).map_err(|e| format!("{WORK}: {e}"))?;
    let video = dir.join("video");
    let runs = concat_runs(&video, &work)?;
    let list;
    let input = match runs.as_slice() {
        [one] => Input::File(one),
        many => {
            list = write_list(&video, many, &work)?;
            Input::Concat(&list)
        }
    };
    let out = dir.join(PART);
    let log = work.join("pass");
    // `require` gave a usable report, which has one; the newer name is the default.
    let sync = env.ffmpeg.sync.unwrap_or(ffmpeg::SYNC_OPTIONS[0]);
    let offset_ns = m.video.as_ref().map_or(0, |v| v.offset_ns);
    let fps = m.video.as_ref().map_or(30, |v| v.fps_max).max(1);
    let frame_interval_ns = 1_000_000_000 / u64::from(fps);
    let hold = hold_for(source_times(&dir.join("video")), webm::time_of(m.span.t1_ns, offset_ns), frame_interval_ns);
    let (audio_pcm, mut fate) = assemble_audio(dir, m, &work, offset_ns, m.span.t1_ns);
    let encoder = env.ffmpeg.audio_args();
    if audio_pcm.is_some() && encoder.is_empty() {
        fate = AudioFate::Kept("audio_kept:no Opus encoder".into());
    }
    let audio = audio_pcm.as_ref().filter(|_| !encoder.is_empty()).map(|(pcm, rate)| AudioIn { pcm, rate: *rate, encoder: &encoder });
    let plan = Plan { preset, input, out: &out, pass_log: &log, audio, sync, hold, fit, color: color_of(&video) };
    let span_ns = m.span.t1_ns.saturating_sub(m.span.t0_ns).max(1);
    for pass in 1..=preset.passes() {
        let argv = command_line(env, args(&plan, pass));
        run_ffmpeg(
            &argv,
            &work,
            env.stop,
            |frac| {
                progress_map().insert(id.to_owned(), ((f64::from(pass) - 1.0 + frac) / f64::from(preset.passes())).clamp(0.0, 1.0));
            },
            span_ns,
        )?;
    }
    (env.verify)(&out, m.span.t1_ns, offset_ns, frame_interval_ns)?;
    let bytes = fs::metadata(&out).map_err(|e| format!("{PART}: {e}"))?.len();
    (env.sync)(&out).map_err(|e| format!("fsync {PART}: {e}"))?;
    fs::rename(&out, dir.join(WEBM)).map_err(|e| format!("rename: {e}"))?;
    (env.sync)(dir).map_err(|e| format!("fsync {}: {e}", dir.display()))?;
    Ok((bytes, fate))
}

/// The `.ffconcat` list of `files`, the runs [`concat_runs`] wrote of `video/`.
fn write_list(video: &Path, files: &[PathBuf], work: &Path) -> Result<PathBuf, String> {
    let files: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
    let list = work.join("list.ffconcat");
    fs::write(&list, sim_recording::playback::ffconcat_list(&files, &run_starts(video))).map_err(|e| format!("list.ffconcat: {e}"))?;
    Ok(list)
}

/// `video/`'s segments as one `.ffconcat` input with its files in `work`, for a reader of a
/// recording whose picture changed size.
pub(crate) fn concat_list(video: &Path, work: &Path) -> Result<PathBuf, String> {
    write_list(video, &concat_runs(video, work)?, work)
}

/// Whether `file` is the recording's WebM ([`webm::check`]).
pub(crate) fn verify(file: &Path, span_ns: u64, offset_ns: u64, frame_interval_ns: u64) -> Result<(), String> {
    let f = File::open(file).map_err(|e| format!("webm_missing: {e}"))?;
    let info = webm::parse(BufReader::new(f)).map_err(|e| format!("webm_unreadable_{e}"))?;
    webm::check(&info, webm::Expect { span_ns, offset_ns, frame_interval_ns }).map_err(|e| e.to_string())
}

/// Writes `video/`'s init segment and the segments that follow it as one file per run (a run ends
/// where the index names another init), in the index's order; the files are in `work`.
fn concat_runs(video: &Path, work: &Path) -> Result<Vec<PathBuf>, String> {
    let runs = index_runs(video)?;
    let mut files = Vec::new();
    for (n, (init, segs)) in runs.iter().enumerate() {
        let path = work.join(format!("run-{n}.mp4"));
        let mut out = File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        for name in std::iter::once(init).chain(segs.iter()) {
            let mut src = File::open(video.join(name)).map_err(|e| format!("{name}: {e}"))?;
            io::copy(&mut src, &mut out).map_err(|e| format!("{name}: {e}"))?;
        }
        files.push(path);
    }
    Ok(files)
}

/// The index's runs in order: each init segment with the media segments that need it.
pub(crate) fn index_runs(video: &Path) -> Result<Vec<(String, Vec<String>)>, String> {
    let index = fs::read_to_string(video.join("index.jsonl")).map_err(|e| format!("index.jsonl: {e}"))?;
    let mut runs: Vec<(String, Vec<String>)> = Vec::new();
    let mut current = String::new();
    for line in index.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| format!("index.jsonl: {e}"))?;
        let seq = v.get("seq").and_then(serde_json::Value::as_u64).ok_or("index.jsonl: a line without seq")?;
        let init = sim_recording::playback::carry_init(&mut current, v.get("init").and_then(serde_json::Value::as_str)).to_owned();
        let seg = format!("seg-{seq:06}.m4s");
        match runs.last_mut() {
            Some((i, segs)) if *i == init => segs.push(seg),
            _ => runs.push((init, vec![seg])),
        }
    }
    if runs.is_empty() {
        return Err("no_segments".into());
    }
    Ok(runs)
}

/// Runs `argv`, feeding `-progress`'s `out_time_us` to `progress` as a fraction of `span_ns`;
/// stderr goes to a file so a full pipe can't stall ffmpeg, and its last line is the reason a
/// failure gives. When `stop` turns true the ffmpeg's whole group is killed and the job is
/// interrupted (retried); a signal that ends ffmpeg any other way is its crash.
fn run_ffmpeg(argv: &[String], work: &Path, stop: fn() -> bool, progress: impl Fn(f64), span_ns: u64) -> Result<(), Stop> {
    let (program, rest) = argv.split_first().ok_or_else(|| Stop::Failed("empty command".into()))?;
    let stderr_log = work.join("stderr.log");
    let stderr = File::create(&stderr_log).map_err(|e| format!("stderr.log: {e}"))?;
    // Its own group: a Ctrl-C at the terminal reaches simee, not this child, and the whole group
    // (the priority wrappers, ffmpeg's helpers) can be stopped at once. On Windows a job, which
    // also ends ffmpeg should this worker die without stopping it.
    let (mut child, group) =
        crate::procgroup::spawn(Command::new(program).args(rest).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(stderr))
            .map_err(|e| format!("ffmpeg_spawn: {e}"))?;
    let _ = fs::write(work.join(PGID_FILE), group.id().to_string());
    // Whether the child has been reaped. The watcher signals the group only under this lock and
    // only while the child is still unreaped, so the id (a zombie holds it) can't have been reused.
    let reaped = Mutex::new(false);
    let killed = AtomicBool::new(false);
    let waited = std::thread::scope(|scope| {
        scope.spawn(|| {
            loop {
                std::thread::sleep(STOP_POLL);
                let reaped = reaped.lock().unwrap_or_else(|p| p.into_inner());
                if *reaped {
                    return;
                }
                // Asked again until the signal is delivered: the group may not exist yet in the
                // instant after the spawn.
                if stop() && group.kill() {
                    killed.store(true, Ordering::Release);
                    return;
                }
            }
        });
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<u64>().ok()) {
                    progress((us as f64 * 1000.0 / span_ns as f64).min(1.0));
                }
            }
        }
        // Reaps under the lock, polling so a child that closed its output but runs on can still be
        // stopped by the watcher meanwhile.
        loop {
            let mut reaped = reaped.lock().unwrap_or_else(|p| p.into_inner());
            match child.try_wait() {
                Ok(None) => {}
                done => {
                    *reaped = true;
                    return done.map(|s| s.unwrap_or_default());
                }
            }
            drop(reaped);
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let _ = fs::remove_file(work.join(PGID_FILE));
    let status = waited.map_err(|e| format!("ffmpeg_wait: {e}"))?;
    if status.success() {
        return Ok(());
    }
    // Masked before it is cut: a path cut short could no longer be told from other text.
    let reason: String = masked(&last_line(&stderr_log), work.parent()).chars().take(200).collect();
    let suffix = if reason.is_empty() { String::new() } else { format!(": {reason}") };
    // Also an ffmpeg a SIGTERM to the whole process tree (a service stop, a host shutdown) ended
    // before the watcher's next look: it's the shutdown's, not the recording's.
    if killed.load(Ordering::Acquire) || stop() {
        return Err(Stop::Interrupted(format!("ffmpeg_stopped_by_shutdown{suffix}")));
    }
    Err(Stop::Failed(match exit_signal(&status) {
        Some(sig) => format!("ffmpeg_signal_{sig}{suffix}"),
        None => format!("ffmpeg_exit_{}{suffix}", status.code().unwrap_or(-1)),
    }))
}

/// The signal that ended a process, on hosts that have them.
#[cfg(unix)]
fn exit_signal(status: &std::process::ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(status)
}

#[cfg(not(unix))]
fn exit_signal(_: &std::process::ExitStatus) -> Option<i32> {
    None
}

/// Stops an ffmpeg a worker that was killed without a shutdown left running in this job's
/// [`WORK`], so it doesn't keep encoding beside this one. The group id is only trusted while the
/// process still has this recording's directory on its command line (an id can be reused); `-ww`,
/// because macOS's `ps` cuts a command at 80 columns without a terminal.
fn reap_stale(dir: &Path) {
    let Some(group) = fs::read_to_string(dir.join(WORK).join(PGID_FILE)).ok().and_then(|t| t.trim().parse::<u32>().ok()) else {
        return;
    };
    let Ok(ps) =
        Command::new("ps").args(["-ww", "-o", "command=", "-p", &group.to_string()]).stdin(Stdio::null()).stderr(Stdio::null()).output()
    else {
        return;
    };
    if String::from_utf8_lossy(&ps.stdout).contains(&dir.display().to_string()) {
        let _ = crate::procgroup::kill_id(group);
    }
}

/// The last non-empty line of the tail of `path`; of one longer than the tail, from its first
/// blank, so it doesn't begin inside a path.
fn last_line(path: &Path) -> String {
    let Ok(mut f) = File::open(path) else { return String::new() };
    let len = f.metadata().map_or(0, |m| m.len());
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(2048)));
    let mut bytes = Vec::new();
    let _ = f.take(2048).read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let text = if len > 2048 { text.split_once(char::is_whitespace).map_or("", |(_, rest)| rest) } else { &text };
    text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned()
}

#[cfg(all(test, unix))]
pub(crate) mod tests;
