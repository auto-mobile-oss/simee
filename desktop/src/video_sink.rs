//! `--video FILE.mp4` encoded in process (#2164): Rune's headless [`rune::FrameSink`] hands every
//! read-back frame, with its virtual time, to simee's own H.264 encoder (`sim-encode`:
//! VideoToolbox on macOS, OpenH264 on Windows and on Linux with the `openh264` feature), and
//! `sim_recording::fmp4` writes the MP4. No ffmpeg, no PNG files in between.
//!
//! `--video-encoder simee|ffmpeg|auto` picks it. `auto`, the default, keeps Rune's ffmpeg path
//! when ffmpeg is on `PATH` and encodes in process when it isn't (for a `.mp4`, on a build that
//! has an encoder). The in-process path takes `--video` (and `--seekable`) out of Rune's flags and
//! gives Rune a frame range instead (`--duration auto` when the run names no length), so Rune
//! renders the same frames and spawns nothing; `--out`, `--strip` and `--snap` still work beside it.
//!
//! The file is a fragmented MP4 (one `moov`, one `moof`/`mdat`): each sample's time is its
//! frame's virtual time on the 90 kHz clock, frame `k` of a `--fps 30` run at `k / 30` s
//! (`--start` included: a run from `--start 2` begins at 2 s).

use std::path::{Path, PathBuf};
use std::time::Duration;

use rune::{CapturedFrame, FrameSink};
use sim_recording::fmp4::{Fmp4Muxer, Sample, TIMESCALE};

/// The desktop's own flag: which encoder `--video` uses. Taken out before Rune sees the flags.
pub const FLAG: &str = "--video-encoder";

/// Which encoder a `--video` run uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Rune's: raw frames piped into the host's ffmpeg.
    Ffmpeg,
    /// simee's own, in process.
    Simee,
    /// ffmpeg when it's on `PATH`, else simee's.
    Auto,
}

impl Choice {
    fn parse(v: &str) -> Result<Choice, String> {
        match v {
            "ffmpeg" => Ok(Choice::Ffmpeg),
            "simee" => Ok(Choice::Simee),
            "auto" => Ok(Choice::Auto),
            _ => Err(format!("{FLAG} {v}: use simee, ffmpeg or auto")),
        }
    }
}

/// What an in-process `--video` writes.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub path: PathBuf,
    /// `--seekable`: every frame a keyframe, as Rune's ffmpeg path does (`-g 1`).
    pub seekable: bool,
}

/// What the host offers the choice.
#[derive(Clone, Copy, Debug)]
pub struct Host {
    pub ffmpeg_on_path: bool,
    /// This build has an H.264 encoder ([`H264::AVAILABLE`]).
    pub can_encode: bool,
}

impl Host {
    /// This process's host: ffmpeg looked up on `PATH`.
    pub fn current() -> Host {
        Host { ffmpeg_on_path: on_path("ffmpeg", std::env::var_os("PATH").as_deref()), can_encode: H264::AVAILABLE }
    }
}

/// Whether `program` (with `.exe` on Windows) is a file in one of `path`'s directories.
pub fn on_path(program: &str, path: Option<&std::ffi::OsStr>) -> bool {
    let name = if cfg!(windows) { format!("{program}.exe") } else { program.to_owned() };
    path.is_some_and(|p| std::env::split_paths(p).any(|dir| !dir.as_os_str().is_empty() && dir.join(&name).is_file()))
}

/// Rune's frame range flags: any one of them gives the run its length.
const LENGTHS: [&str; 4] = ["--frames", "--duration", "--until-idle", "--max-duration"];

/// Rune's frame rate when the run names none.
const RUNE_FPS: f64 = 60.0;

/// `flag`'s value in `argv` (`--flag v` or `--flag=v`) and the indexes it spans.
fn find(argv: &[String], flag: &str) -> Option<(usize, usize, Option<String>)> {
    argv.iter().enumerate().find_map(|(i, a)| {
        if a == flag {
            Some((i, i + 2, argv.get(i + 1).cloned()))
        } else {
            a.strip_prefix(flag).and_then(|r| r.strip_prefix('=')).map(|v| (i, i + 1, Some(v.to_owned())))
        }
    })
}

/// Takes `flag` and its value out of `argv`, returning the value.
fn take(argv: &mut Vec<String>, flag: &str) -> Result<Option<String>, String> {
    let Some((from, to, value)) = find(argv, flag) else { return Ok(None) };
    let value = value.filter(|v| !v.is_empty()).ok_or_else(|| format!("{flag} needs a value"))?;
    argv.drain(from..to.min(argv.len()));
    Ok(Some(value))
}

/// Rune's flags for this run and, when `--video` is encoded in process, what to write. Takes
/// [`FLAG`] out either way; leaves `argv` as it is for Rune's ffmpeg path. An error is a run that
/// can't be made (an unknown encoder, simee's asked for on a build with none, a container or flag
/// only ffmpeg writes): `main` ends the run on it before Rune starts.
pub fn plan(mut argv: Vec<String>, host: Host) -> Result<(Vec<String>, Option<Plan>), String> {
    let choice = take(&mut argv, FLAG)?.map(|v| Choice::parse(&v)).transpose()?.unwrap_or(Choice::Auto);
    let Some((_, _, Some(path))) = find(&argv, "--video") else {
        return if choice == Choice::Simee { Err(format!("{FLAG} simee needs --video FILE.mp4")) } else { Ok((argv, None)) };
    };
    let mp4 = Path::new(&path).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
    let simee = match choice {
        Choice::Ffmpeg => false,
        Choice::Auto => !host.ffmpeg_on_path && host.can_encode && mp4,
        Choice::Simee if !host.can_encode => {
            return Err(format!("{FLAG} simee: this build has no H.264 encoder (on Linux, build the desktop with --features openh264)"));
        }
        Choice::Simee if !mp4 => return Err(format!("{FLAG} simee writes .mp4 only; {path} needs {FLAG} ffmpeg")),
        Choice::Simee => true,
    };
    if !simee {
        return Ok((argv, None));
    }
    if find(&argv, "--video-fps").is_some() {
        return Err(format!("--video-fps needs ffmpeg ({FLAG} ffmpeg): in process each frame keeps its own time"));
    }
    take(&mut argv, "--video")?;
    let seekable = argv.iter().any(|a| a == "--seekable");
    argv.retain(|a| a != "--seekable");
    let named = |argv: &[String], f: &str| find(argv, f).is_some();
    if !LENGTHS.iter().any(|f| named(&argv, f)) {
        argv.extend(["--duration".into(), "auto".into()]);
    }
    // Rune settles only a run with pixels or `--frames`: a numeric length becomes frames.
    if argv.iter().any(|a| a == "--settle") && !named(&argv, "--frames") {
        let secs = find(&argv, "--duration").and_then(|(_, _, v)| v).and_then(|v| v.parse::<f64>().ok());
        let Some(secs) = secs else {
            return Err(format!("--settle with {FLAG} simee needs --frames or --duration SECONDS"));
        };
        let fps = find(&argv, "--fps").and_then(|(_, _, v)| v).and_then(|v| v.parse::<f64>().ok()).unwrap_or(RUNE_FPS);
        if let Some((from, to, _)) = find(&argv, "--duration") {
            argv.drain(from..to.min(argv.len()));
        }
        argv.extend(["--frames".into(), ((secs * fps).round().max(1.0) as usize).to_string()]);
    }
    Ok((argv, Some(Plan { path: path.into(), seekable })))
}

/// A frame's virtual time in nanoseconds, on the nearest tick of the MP4's 90 kHz clock and
/// rounded up, so the muxer (which floors nanoseconds to ticks) writes that tick: Rune's clock adds
/// `1/fps` a frame (frame 6 at 30 fps is 0.19999999999999998 s), and 1/30 s is 33,333,333.3 ns, so
/// rounding to the nanosecond alone would put frames 1, 4, 7 ... a tick early.
pub fn time_ns(time_s: f64) -> u64 {
    let ticks = (time_s.max(0.0) * f64::from(TIMESCALE)).round() as u128;
    (ticks * 1_000_000_000).div_ceil(u128::from(TIMESCALE)) as u64
}

/// The average bitrate for a render: about 0.2 bit a pixel a frame, 4 to 80 Mbit/s. A render is
/// read back frame by frame and kept, so it errs high.
pub fn bitrate((w, h): (u32, u32), fps: f64) -> u32 {
    let bps = f64::from(w) * f64::from(h) * fps.max(1.0) * 0.2;
    bps.clamp(4e6, 80e6) as u32
}

/// `rgba` (`from`'s size) cropped or padded with transparent black to `to`: Rune keeps a video
/// at its first frame's size when the window changes size mid-run, and so does this.
pub fn fit(rgba: Vec<u8>, from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    if from == to {
        return rgba;
    }
    let (fw, tw) = (from.0 as usize * 4, to.0 as usize * 4);
    let mut out = vec![0; tw * to.1 as usize];
    for (dst, src) in out.chunks_exact_mut(tw).zip(rgba.chunks_exact(fw)) {
        let n = fw.min(tw);
        dst[..n].copy_from_slice(&src[..n]);
    }
    out
}

/// One encoded frame, kept until [`FrameSink::finish`] muxes them.
struct Unit {
    data: Vec<u8>,
    pts_ns: u64,
    keyframe: bool,
}

/// The in-process `--video` sink: encodes on Rune's writer thread, writes the MP4 at `finish`.
pub struct VideoSink {
    plan: Plan,
    fps: f64,
    encoder: Option<H264>,
    size: Option<(u32, u32)>,
    units: Vec<Unit>,
    frames: usize,
    keyframe_every: usize,
}

impl VideoSink {
    /// A sink for `plan` at the run's `--fps` (the encoder's expected rate and keyframe spacing).
    pub fn new(plan: Plan, fps: f64) -> VideoSink {
        let fps = if fps.is_finite() && fps > 0.0 { fps } else { RUNE_FPS };
        let keyframe_every = if plan.seekable { 1 } else { (fps * 2.0).round().max(1.0) as usize };
        VideoSink { plan, fps, encoder: None, size: None, units: Vec::new(), frames: 0, keyframe_every }
    }

    /// The `--fps` in `argv` (Rune's 60 without one).
    pub fn fps_in(argv: &[String]) -> f64 {
        find(argv, "--fps").and_then(|(_, _, v)| v).and_then(|v| v.parse().ok()).unwrap_or(RUNE_FPS)
    }

    fn output_size(&self) -> (u32, u32) {
        sim_encode::output_size(self.size.unwrap_or((16, 16)), None)
    }
}

impl FrameSink for VideoSink {
    fn frame(&mut self, frame: CapturedFrame) -> Result<(), String> {
        let from = frame.size();
        let size = *self.size.get_or_insert(from);
        let rgba = fit(frame.rgba, from, size);
        let fps = self.fps;
        if self.encoder.is_none() {
            self.encoder = Some(H264::new(fps, bitrate(size, fps)).map_err(|e| format!("--video: {e}"))?);
        }
        let Some(encoder) = self.encoder.as_mut() else { return Err("--video: no encoder".into()) };
        let keyframe = self.frames.is_multiple_of(self.keyframe_every);
        let pts_ns = time_ns(frame.time_s);
        let out = encoder.encode(rgba, size, Duration::from_nanos(pts_ns), keyframe).map_err(|e| format!("--video: {e}"))?;
        self.frames += 1;
        self.units.extend(out.into_iter().map(|u| Unit { data: u.data, pts_ns, keyframe: u.keyframe }));
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        let path = &self.plan.path;
        if self.units.is_empty() {
            return Err(format!("--video {}: no frames came out of the encoder", path.display()));
        }
        let (w, h) = self.output_size();
        let samples: Vec<Sample<'_>> =
            self.units.iter().map(|u| Sample { annexb: &u.data, pts_ns: u.pts_ns, keyframe: u.keyframe }).collect();
        let mut mux = Fmp4Muxer::new(w as u16, h as u16, TIMESCALE);
        let seg = mux.segment(&samples, 1).map_err(|e| format!("--video {}: {e}", path.display()))?;
        let init = seg.new_init.ok_or_else(|| format!("--video {}: the stream has no SPS and PPS", path.display()))?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(path, [init, seg.media].concat()).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!(
            "simee-desktop: wrote {} ({} frames, {}x{}, H.264 from {}, in process)",
            path.display(),
            self.units.len(),
            w,
            h,
            H264::NAME
        );
        Ok(())
    }
}

/// VideoToolbox, through `sim-encode`'s `VtEncoder` and an IOSurface-backed pixel buffer pool.
#[cfg(target_os = "macos")]
pub struct H264 {
    encoder: sim_encode::VtEncoder,
    pool: Option<sim_coresim::videotoolbox::PixelBufferPool>,
}

#[cfg(target_os = "macos")]
impl H264 {
    pub const AVAILABLE: bool = true;
    pub const NAME: &str = "VideoToolbox";

    fn new(fps: f64, bitrate_bps: u32) -> Result<H264, String> {
        let encoder = sim_encode::VtEncoder::new(config(fps, bitrate_bps)).map_err(|e| e.to_string())?;
        Ok(H264 { encoder, pool: None })
    }

    fn encode(&mut self, rgba: Vec<u8>, (w, h): (u32, u32), pts: Duration, keyframe: bool) -> Result<Vec<sim_encode::AccessUnit>, String> {
        use sim_coresim::videotoolbox::{PixelBufferPool, PixelFormat};
        use sim_encode::Encoder;
        if self.pool.as_ref().is_none_or(|p| p.size() != (w, h)) {
            self.pool = Some(PixelBufferPool::new(w, h, PixelFormat::Rgba).map_err(|e| e.to_string())?);
        }
        let pool = self.pool.as_ref().ok_or("no pixel buffer pool")?;
        let picture = pool.fill(&rgba, w as usize * 4).map_err(|e| e.to_string())?;
        self.encoder.encode(&picture, pts, keyframe).map_err(|e| e.to_string())
    }
}

/// OpenH264, through `sim-encode`'s `OpenH264Encoder` (RGBA in, converted to I420 there).
#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "openh264")))]
pub struct H264 {
    encoder: sim_encode::OpenH264Encoder,
}

#[cfg(any(target_os = "windows", all(target_os = "linux", feature = "openh264")))]
impl H264 {
    pub const AVAILABLE: bool = true;
    pub const NAME: &str = "OpenH264";

    fn new(fps: f64, bitrate_bps: u32) -> Result<H264, String> {
        Ok(H264 { encoder: sim_encode::OpenH264Encoder::new(config(fps, bitrate_bps)).map_err(|e| e.to_string())? })
    }

    fn encode(&mut self, rgba: Vec<u8>, (w, h): (u32, u32), pts: Duration, keyframe: bool) -> Result<Vec<sim_encode::AccessUnit>, String> {
        use sim_encode::Encoder;
        let picture = sim_encode::Picture::new(w, h, sim_encode::PixelOrder::Rgba, rgba);
        self.encoder.encode(&picture, pts, keyframe).map_err(|e| e.to_string())
    }
}

/// No encoder in this build: `--video-encoder simee` says so and `auto` keeps ffmpeg.
#[cfg(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "openh264"))))]
pub enum H264 {}

#[cfg(not(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "openh264"))))]
impl H264 {
    pub const AVAILABLE: bool = false;
    pub const NAME: &str = "none";

    fn new(_: f64, _: u32) -> Result<H264, String> {
        Err("this build has no H.264 encoder".into())
    }

    fn encode(&mut self, _: Vec<u8>, _: (u32, u32), _: Duration, _: bool) -> Result<Vec<sim_encode::AccessUnit>, String> {
        match *self {}
    }
}

/// A render's encoder settings: Main profile, the given bitrate with no ceiling, keyframes only
/// when asked (every two seconds, or every frame with `--seekable`), and one encoder thread, so
/// the file's bytes don't depend on the host's cores.
#[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "openh264")))]
fn config(fps: f64, bitrate_bps: u32) -> sim_encode::EncoderConfig {
    sim_encode::EncoderConfig {
        profile: sim_encode::Profile::Main,
        hardware: sim_encode::Hardware::Prefer,
        fps: (fps.round() as u32).clamp(1, 240),
        bitrate_bps,
        max_bitrate_bps: None,
        keyframe_interval: Duration::from_secs(3600),
        max_size: None,
        deterministic: true,
        crf: None,
        // A file made frame by frame keeps every frame, whatever the rate: a skipped one is a hole in the take.
        skip_frames: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    const NO_FFMPEG: Host = Host { ffmpeg_on_path: false, can_encode: true };
    const FFMPEG: Host = Host { ffmpeg_on_path: true, can_encode: true };

    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows", all(target_os = "linux", feature = "openh264")))]
    fn the_encoder_keeps_every_frame_of_a_deterministic_run() {
        let c = config(30.0, 4_000_000);
        assert!(c.deterministic && !c.skip_frames);
    }

    #[test]
    fn auto_keeps_ffmpeg_where_it_is_installed_and_encodes_in_process_where_it_isnt() {
        let argv = args("--scene demo --frames 10 --video out.mp4");
        let (rune, planned) = plan(argv.clone(), FFMPEG).expect("plans");
        assert_eq!((rune, planned), (argv.clone(), None));
        let (rune, planned) = plan(argv, NO_FFMPEG).expect("plans");
        assert_eq!(rune, args("--scene demo --frames 10"));
        assert_eq!(planned, Some(Plan { path: "out.mp4".into(), seekable: false }));
    }

    #[test]
    fn the_flag_is_taken_out_for_either_encoder() {
        let (rune, planned) = plan(args("--video-encoder ffmpeg --video a.webm --frames 3"), NO_FFMPEG).expect("plans");
        assert_eq!((rune, planned), (args("--video a.webm --frames 3"), None));
        let (rune, planned) = plan(args("--video-encoder=simee --video=a.mp4 --seekable --frames 3"), FFMPEG).expect("plans");
        assert_eq!(rune, args("--frames 3"));
        assert_eq!(planned, Some(Plan { path: "a.mp4".into(), seekable: true }));
    }

    #[test]
    fn a_run_with_no_length_lasts_as_rune_would_have_made_it() {
        let (rune, _) = plan(args("--video-encoder simee --video a.mp4 --script s.json"), FFMPEG).expect("plans");
        assert_eq!(rune, args("--script s.json --duration auto"));
        let (rune, _) = plan(args("--video-encoder simee --video a.mp4 --duration 2"), FFMPEG).expect("plans");
        assert_eq!(rune, args("--duration 2"));
    }

    #[test]
    fn settle_gets_frames_rune_accepts() {
        let (rune, _) = plan(args("--video-encoder simee --video a.mp4 --settle --fps 30 --duration 2"), FFMPEG).expect("plans");
        assert_eq!(rune, args("--settle --fps 30 --frames 60"));
        let (rune, _) = plan(args("--video-encoder simee --video a.mp4 --settle --frames 5"), FFMPEG).expect("plans");
        assert_eq!(rune, args("--settle --frames 5"));
        assert!(plan(args("--video-encoder simee --video a.mp4 --settle"), FFMPEG).expect_err("no length").contains("--settle"));
    }

    #[test]
    fn what_only_ffmpeg_writes_is_an_error_or_stays_with_ffmpeg() {
        assert!(plan(args("--video-encoder simee --video a.webm"), FFMPEG).expect_err("webm").contains(".mp4 only"));
        assert!(plan(args("--video-encoder simee --video a.mp4 --video-fps 24"), FFMPEG).expect_err("fps").contains("--video-fps"));
        assert!(plan(args("--video-encoder vp9 --video a.mp4"), FFMPEG).expect_err("unknown").contains("simee, ffmpeg or auto"));
        assert!(plan(args("--video-encoder simee --frames 3"), FFMPEG).expect_err("no video").contains("needs --video"));
        assert!(plan(args("--video-encoder"), FFMPEG).expect_err("no value").contains("needs a value"));
        let none = Host { ffmpeg_on_path: false, can_encode: false };
        assert!(plan(args("--video-encoder simee --video a.mp4"), none).expect_err("no encoder").contains("no H.264 encoder"));
        // auto with neither: Rune's ffmpeg path, which says ffmpeg is missing.
        assert_eq!(plan(args("--video a.mp4"), none).expect("plans").1, None);
        assert_eq!(plan(args("--video a.mov"), NO_FFMPEG).expect("plans").1, None);
    }

    #[test]
    fn ffmpeg_is_found_only_as_a_file_on_path() {
        let dir = std::env::temp_dir().join(format!("simee-video-sink-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = std::env::join_paths([dir.clone()]).expect("path");
        assert!(!on_path("ffmpeg", Some(&path)));
        std::fs::write(dir.join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" }), b"").expect("file");
        assert!(on_path("ffmpeg", Some(&path)));
        assert!(!on_path("ffmpeg", None));
        assert!(!on_path("ffmpeg", Some(std::ffi::OsStr::new(""))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_times_land_on_their_ticks() {
        assert_eq!(time_ns(0.199_999_999_999_999_98), 200_000_000);
        assert_eq!(time_ns(1.0 / 30.0), 33_333_334);
        assert_eq!(sim_recording::fmp4::tick_floor_ns(time_ns(1.0 / 30.0), TIMESCALE), 33_333_333);
        assert_eq!(time_ns(-1.0), 0);
        assert_eq!(VideoSink::fps_in(&args("--fps 30")), 30.0);
        assert_eq!(VideoSink::fps_in(&args("--fps=24")), 24.0);
        assert_eq!(VideoSink::fps_in(&[]), 60.0);
    }

    #[test]
    fn a_frame_of_another_size_is_cropped_or_padded_to_the_first() {
        let px = |n: u8| [n, n, n, 255];
        let two_by_two: Vec<u8> = [px(1), px(2), px(3), px(4)].concat();
        assert_eq!(fit(two_by_two.clone(), (2, 2), (1, 1)), px(1).to_vec());
        let padded = fit(two_by_two, (2, 2), (3, 1));
        assert_eq!(padded, [px(1), px(2), [0; 4]].concat());
        assert_eq!(bitrate((10, 10), 30.0), 4_000_000);
        assert_eq!(bitrate((4000, 4000), 60.0), 80_000_000);
    }

    /// A frame of Rune's shape: a gradient that moves with `k`, so every frame differs.
    fn frame(k: usize, fps: f64, (w, h): (u32, u32)) -> CapturedFrame {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[(x as usize + k * 7) as u8, (y as usize + k * 3) as u8, (k * 20) as u8, 255]);
            }
        }
        CapturedFrame { width: w, height: h, scale: 1.0, index: k, time_s: (0..k).map(|_| 1.0 / fps).sum(), rgba }
    }

    #[test]
    fn frames_go_in_and_an_mp4_with_their_times_comes_out() {
        if !H264::AVAILABLE {
            eprintln!("SKIP: no H.264 encoder in this build");
            return;
        }
        let dir = std::env::temp_dir().join(format!("simee-video-sink-{}", std::process::id()));
        let path = dir.join("nested/out.mp4");
        let fps = 30.0;
        let mut sink = VideoSink::new(Plan { path: path.clone(), seekable: false }, fps);
        for k in 0..12 {
            sink.frame(frame(k, fps, (64, 48))).expect("frame");
        }
        sink.finish().expect("finish");
        let mp4 = std::fs::read(&path).expect("written");
        let init = sim_recording::fmp4_read::read_init(&mp4).expect("init");
        assert_eq!((init.width, init.height, init.timescale), (64, 48, TIMESCALE));
        let seg = sim_recording::fmp4_read::read_segment(&mp4).expect("segment");
        let ticks: Vec<u64> = seg.samples.iter().map(|s| s.ticks).collect();
        assert_eq!(ticks, (0..12).map(|k| k * 3000).collect::<Vec<_>>(), "frame k at k/30 s");
        assert!(seg.samples[0].keyframe);
        assert!(seg.samples.iter().all(|s| s.duration == 3000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn seekable_makes_every_frame_a_keyframe() {
        if !H264::AVAILABLE {
            return;
        }
        let dir = std::env::temp_dir().join(format!("simee-video-sink-seek-{}", std::process::id()));
        let path = dir.join("out.mp4");
        let mut sink = VideoSink::new(Plan { path: path.clone(), seekable: true }, 60.0);
        for k in 0..4 {
            sink.frame(frame(k, 60.0, (32, 32))).expect("frame");
        }
        sink.finish().expect("finish");
        let seg = sim_recording::fmp4_read::read_segment(&std::fs::read(&path).expect("written")).expect("segment");
        assert_eq!(seg.samples.len(), 4);
        assert!(seg.samples.iter().all(|s| s.keyframe));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_with_no_frames_says_so() {
        let mut sink = VideoSink::new(Plan { path: "never.mp4".into(), seekable: false }, 30.0);
        assert!(sink.finish().expect_err("empty").contains("no frames"));
    }
}
