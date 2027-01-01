//! `recording_export` format `webm` (#1067, design: docs/design/record-playback.md, section 6): the
//! recording's video (and audio) as the WebM the transcode kept (#1048), trimmed to `range`.
//!
//! No range copies the file byte for byte, but that a WebM from before #6476 is told its matrix
//! ([`label_matrix`]). A range is a stream copy by the host's ffmpeg at low
//! priority, never a re-encode: it starts at the Cue at or before `range.from_ns`, so the cut is
//! keyframe-aligned and the answer's `start_ns` says where it really begins on the recording
//! clock. The recording's `video.offset_ns` is applied once, by [`sim_recording::webm::time_of`]. A
//! recording whose video is still H.264 segments (or whose transcode failed) is refused with its
//! state: nothing is muxed on the fly. Video is never redacted, so every export says
//! `video_unredacted`.

use std::fs::File;
use std::io::{BufReader, Read as _, Seek as _, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use sim_core::color::Color;
use sim_core::ffmpeg;
use sim_core::hostfs::OpenOptionsExt as _;
use sim_recording::recording::VideoState;
use sim_recording::webm;

use super::export::{Job, Report};
use super::export_touches::{self, Over, Touches};
use super::read::inside;

/// The warning every `webm` and `mp4` export carries.
pub(super) const UNREDACTED: &str = "video_unredacted: the video is exported as recorded; `reveal` and `redact` don't apply to it";

#[cfg(test)]
thread_local! {
    /// A test's own ffmpeg, in place of the host's.
    pub(super) static TEST_FFMPEG: std::cell::RefCell<Option<ffmpeg::Status>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// A test's own copy timeout.
    static TEST_TIMEOUT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

pub(super) fn ffmpeg_status() -> ffmpeg::Status {
    #[cfg(test)]
    if let Some(s) = TEST_FFMPEG.with(|s| s.borrow().clone()) {
        return s;
    }
    ffmpeg::status()
}

/// Nanoseconds as ffmpeg's options take them.
pub(super) fn secs(ns: u64) -> String {
    format!("{}.{:09}", ns / 1_000_000_000, ns % 1_000_000_000)
}

/// The arguments of the stream copy of `input` from `from_pts_ns` (a Cue's time) to `to_pts_ns`.
fn args(input: &Path, out: &Path, from_pts_ns: u64, to_pts_ns: Option<u64>) -> Vec<String> {
    let mut a: Vec<String> = ["-y", "-hide_banner", "-nostdin", "-loglevel", "error", "-ss"].map(String::from).into();
    a.push(secs(from_pts_ns));
    if let Some(to) = to_pts_ns {
        a.extend(["-to".to_owned(), secs(to)]);
    }
    a.extend(["-i".to_owned(), input.display().to_string()]);
    a.extend(["-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero", "-f", "webm"].map(String::from));
    a.push(out.display().to_string());
    a
}

/// How long a copy may run: a minute, and a second more for each 10 MB of video.
fn copy_timeout(size: u64) -> Duration {
    #[cfg(test)]
    if let Some(t) = TEST_TIMEOUT.with(std::cell::Cell::get) {
        return t;
    }
    Duration::from_secs(60 + size / 10_000_000)
}

/// Runs `argv` (ffmpeg and its priority wrappers) in its own process group, which is killed when
/// `limit` passes or simee is shutting down, the way the transcode stops its ffmpeg.
pub(super) fn run_copy(argv: &[String], limit: Duration, ffmpeg: &Path) -> Result<(), String> {
    run_fed(argv, limit, ffmpeg, None)
}

/// What a run of ffmpeg reads on its standard input.
pub(super) type Feed<'a> = &'a (dyn Fn(&mut dyn Write) -> std::io::Result<()> + Sync);

/// [`run_copy`], with `feed` writing ffmpeg's standard input on a thread of its own.
pub(super) fn run_fed(argv: &[String], limit: Duration, ffmpeg: &Path, feed: Option<Feed<'_>>) -> Result<(), String> {
    let (program, rest) = argv.split_first().ok_or("empty command")?;
    let stdin = if feed.is_some() { Stdio::piped() } else { Stdio::null() };
    let (mut child, group) =
        crate::procgroup::spawn(Command::new(program).args(rest).stdin(stdin).stdout(Stdio::null()).stderr(Stdio::piped()))
            .map_err(|e| format!("can't run {}: {e}", ffmpeg.display()))?;
    let stdin = child.stdin.take();
    std::thread::scope(|s| {
        // It ends with the child: a pipe nobody reads any more refuses the next write. ffmpeg stops reading
        // once it has all it was asked for, so only the child's own status says how the run went.
        let fed = feed.zip(stdin).map(|(feed, mut stdin)| s.spawn(move || feed(&mut stdin)));
        let done = wait_copy(child, &group, limit);
        match (done, fed.map(|f| f.join())) {
            (Ok(()), Some(Ok(Err(e)))) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(format!("writing to ffmpeg: {e}")),
            (Ok(()), Some(Err(_))) => Err("writing to ffmpeg failed".into()),
            (done, _) => done,
        }
    })
}

/// Waits for ffmpeg, and stops it when `limit` passes or simee is shutting down.
fn wait_copy(mut child: std::process::Child, group: &crate::procgroup::Group, limit: Duration) -> Result<(), String> {
    // Drained on its own thread, so a chatty child can't fill the pipe and stall.
    let mut stderr = child.stderr.take().ok_or("can't read ffmpeg's output")?;
    let log = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stderr.read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = group.kill();
                return Err(format!("ffmpeg: {e}"));
            }
        }
        let stopped = if Instant::now() >= deadline {
            Some(format!("ffmpeg ran longer than {} s and was stopped", limit.as_secs()))
        } else if crate::shutdown::shutting_down() {
            Some("ffmpeg was stopped: simee is shutting down".to_owned())
        } else {
            None
        };
        if let Some(why) = stopped {
            // The group, so the priority wrappers' ffmpeg dies too; the child itself if that fails.
            if !group.kill() {
                let _ = child.kill();
            }
            let _ = child.wait();
            let _ = log.join();
            return Err(why);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let log = log.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let why = log.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no message");
    Err(format!("ffmpeg failed ({status}): {why}"))
}

/// A new file next to `out`, readable by its owner only, to be renamed over `out` when whole.
pub(super) fn private_tmp(out: &Path) -> Result<(PathBuf, File), String> {
    if out.is_dir() {
        return Err(format!("{} is a directory: name the file to write", out.display()));
    }
    let tmp = sim_api_core::owner_files::temp_beside(out)?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("writing {}: {e}", out.display()))?;
    Ok((tmp, file))
}

pub(super) fn write_webm(job: &Job<'_>) -> Result<Report, String> {
    let video = job.manifest.video.as_ref().ok_or("the recording has no video")?;
    let file = match (video.state, video.file.as_deref()) {
        (VideoState::Webm, Some(file)) => file,
        (state, _) => {
            let state = format!("{state:?}").to_lowercase();
            return Err(format!("unsupported: transcode pending (video state: {state}); export the WebM once the transcode has finished"));
        }
    };
    let source = inside(job.dir, file)?;
    let touches = Touches::of(job)?;
    let mut warnings = vec![UNREDACTED.to_owned()];
    let marked = match &touches {
        Some(touches) => {
            let cut = cut(job, &source, video.offset_ns)?;
            let over = cut.over(job, video.offset_ns);
            touches.drawn_in(&over, &mut warnings).then_some((touches, cut, over))
        }
        None => None,
    };
    let (tmp, mut sink) = private_tmp(job.out)?;
    let done = match &marked {
        Some((touches, cut, over)) => draw(&source, &tmp, cut, touches, over),
        None => trim(job, &source, &tmp, &mut sink, video.offset_ns),
    };
    drop(sink);
    let report = done.and_then(|extra| {
        label_matrix(&tmp).map_err(|e| format!("writing {}: {e}", job.out.display()))?;
        let bytes = std::fs::metadata(&tmp).map_err(|e| format!("writing {}: {e}", job.out.display()))?.len();
        sim_api_core::owner_files::publish(&tmp, job.out, job.replace).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists if !job.replace => {
                format!("{} already exists: pick another name, or pass `replace: true`", job.out.display())
            }
            _ => format!("writing {}: {e}", job.out.display()),
        })?;
        Ok(Report { bytes, warnings, extra })
    });
    if report.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    report
}

/// Writes BT.709 into the keyframes of a VP9 WebM that leaves its matrix open: a Mac's transcodes from before #6476,
/// which other players show in BT.601's colors. Three bits of each frame's header, so no size changes.
fn label_matrix(file: &Path) -> std::io::Result<()> {
    let mut out = std::fs::OpenOptions::new().read(true).write(true).open(file)?;
    // What can't be parsed is exported as it is.
    let Ok(blocks) = webm::video_blocks(BufReader::new(File::open(file)?)) else { return Ok(()) };
    let mut written = false;
    for b in blocks.iter().filter(|b| b.keyframe && !b.laced && b.len > 5) {
        let mut head = [0u8; 5];
        out.seek(SeekFrom::Start(b.offset))?;
        out.read_exact(&mut head)?;
        // Profile 0's keyframe: the frame marker, `show_existing_frame` and `frame_type` 0, the sync code, then
        // `color_space`, 0 when unknown and 2 for BT.709.
        if head[0] & 0xfc == 0x80 && head[1..4] == [0x49, 0x83, 0x42] && head[4] >> 5 == 0 {
            out.seek(SeekFrom::Start(b.offset + 4))?;
            out.write_all(&[head[4] | 2 << 5])?;
            written = true;
        }
    }
    if written { out.sync_all() } else { Ok(()) }
}

/// The part of the WebM a range asks for, in its own presentation times.
pub(super) struct Cut {
    /// A Cue's time: where the cut starts.
    pub start_pts: u64,
    /// Where the range ends, when it says.
    pub to_pts: Option<u64>,
    /// Where the cut's video ends.
    pub end_pts: u64,
    pub audio: bool,
    /// The video's colors.
    pub color: Color,
    /// The frames' size.
    size: (u32, u32),
    /// The last frame is in it, which stands for no time of its own.
    whole: bool,
}

impl Cut {
    /// What marks are drawn over.
    pub(super) fn over(&self, job: &Job<'_>, offset_ns: u64) -> Over {
        Over {
            size: self.size,
            pictures: job.manifest.video.as_ref().map_or_else(Vec::new, |v| v.pictures.clone()),
            start_ns: webm::recording_time(self.start_pts, offset_ns),
            // Past the last frame, so it is in the file.
            duration_ns: self.end_pts.saturating_sub(self.start_pts) + if self.whole { 1_000_000 } else { 0 },
            color: self.color,
        }
    }
}

/// Where `job`'s range falls in `source`, from the keyframe at or before its start.
pub(super) fn cut(job: &Job<'_>, source: &Path, offset_ns: u64) -> Result<Cut, String> {
    let info = webm::parse(File::open(source).map_err(|e| format!("{}: {e}", source.display()))?)
        .map_err(|e| format!("{}: {e}", source.display()))?;
    let last = info.last_pts_ns.ok_or("the recording's WebM has no frames")?;
    let (from_ns, to_ns) = job.range.map_or((0, None), |(from, to)| (from, (to != i64::MAX).then_some(to)));
    let from_pts = webm::time_of(u64::try_from(from_ns).unwrap_or(0), offset_ns);
    let to_pts = to_ns.map(|to| webm::time_of(u64::try_from(to).unwrap_or(0), offset_ns));
    if from_pts > last {
        return Err(format!(
            "`range` starts at {from_ns} ns, after the video's last frame (at {} ns on the recording clock)",
            webm::recording_time(last, offset_ns)
        ));
    }
    // The cut starts at a keyframe: the Cue at or before the start, or the file's start.
    let start_pts = info.seek_cue(from_pts, None).map_or(0, |c| c.time_ns);
    if to_pts.is_some_and(|to| to <= start_pts) {
        return Err(format!(
            "`range` ends at {} ns, before the video's first frame (at {} ns on the recording clock)",
            to_ns.unwrap_or(0),
            webm::recording_time(start_pts, offset_ns)
        ));
    }
    Ok(Cut {
        start_pts,
        to_pts,
        end_pts: to_pts.map_or(last, |to| to.min(last)),
        audio: info.audio.is_some(),
        color: info.video.as_ref().map_or(Color::SCREEN, |v| v.color),
        size: info.video.as_ref().map_or((0, 0), |v| (v.width, v.height)),
        whole: to_pts.is_none_or(|to| to > last),
    })
}

/// The WebM with the touches over its video, encoded again as the transcode does; the sound is copied.
fn draw(source: &Path, tmp: &Path, cut: &Cut, touches: &Touches, over: &Over) -> Result<serde_json::Value, String> {
    let found = match ffmpeg_status() {
        ffmpeg::Status::Found(found) if found.video => found,
        ffmpeg::Status::Found(_) => {
            return Err(format!("unsupported: drawing the touches needs an ffmpeg with {}", ffmpeg::VIDEO_ENCODER));
        }
        ffmpeg::Status::Missing { why } | ffmpeg::Status::Unanswered { why } => {
            return Err(format!(
                "unsupported: drawing the touches needs ffmpeg and {why}; {}",
                ffmpeg::install_hint_for(std::env::consts::OS)
            ));
        }
    };
    let mut argv = vec![found.path.display().to_string()];
    argv.extend(["-y", "-hide_banner", "-nostdin", "-loglevel", "error", "-ss"].map(String::from));
    argv.push(secs(cut.start_pts));
    if let Some(to) = cut.to_pts {
        argv.extend(["-to".to_owned(), secs(to)]);
    }
    argv.extend(["-i".to_owned(), source.display().to_string()]);
    argv.extend(export_touches::INPUT.map(String::from));
    argv.extend(["-filter_complex".to_owned(), export_touches::filter(1, over.color)]);
    argv.extend(["-map", "[v]", "-map", "0:a:0?", "-c:a", "copy"].map(String::from));
    argv.extend(crate::transcode::vp9("38", "5", found.sync.unwrap_or(ffmpeg::SYNC_OPTIONS[0])));
    argv.extend(over.color.ffmpeg_output().map(String::from));
    argv.extend(export_touches::end(over.duration_ns));
    argv.extend(["-t".to_owned(), secs(over.duration_ns), "-f".to_owned(), "webm".to_owned(), tmp.display().to_string()]);
    let limit = Duration::from_secs(120 + 10 * (over.duration_ns / 1_000_000_000));
    run_fed(&argv, limit, &found.path, Some(&|out| touches.write(over, out)))?;
    Ok(json!({
        "start_ns": over.start_ns,
        "duration_ns": over.duration_ns,
        "copied": false,
        "redacted": false,
    }))
}

/// Fills `tmp` (open as `sink`) and answers the extra fields of the report.
fn trim(job: &Job<'_>, source: &Path, tmp: &Path, sink: &mut File, offset_ns: u64) -> Result<serde_json::Value, String> {
    let Cut { start_pts, to_pts, end_pts, .. } = cut(job, source, offset_ns)?;
    let extra = json!({
        "start_ns": webm::recording_time(start_pts, offset_ns),
        "duration_ns": end_pts.saturating_sub(start_pts),
        "copied": start_pts == 0 && to_pts.is_none(),
        "redacted": false,
    });
    if start_pts == 0 && to_pts.is_none() {
        let mut from = File::open(source).map_err(|e| format!("{}: {e}", source.display()))?;
        std::io::copy(&mut from, sink).map_err(|e| format!("writing {}: {e}", job.out.display()))?;
        sink.flush().and_then(|()| sink.sync_all()).map_err(|e| format!("writing {}: {e}", job.out.display()))?;
        return Ok(extra);
    }
    let status = ffmpeg_status();
    let found = match &status {
        ffmpeg::Status::Found(found) => found,
        ffmpeg::Status::Missing { why } | ffmpeg::Status::Unanswered { why } => {
            return Err(format!(
                "unsupported: trimming the WebM needs ffmpeg and {why}; {}. Export without `range` to copy the whole file",
                ffmpeg::install_hint_for(std::env::consts::OS)
            ));
        }
    };
    let mut argv = crate::transcode::priority_wrappers(std::env::consts::OS, |n| sim_core::exe::find(n).is_some()).concat();
    argv.push(found.path.display().to_string());
    argv.extend(args(source, tmp, start_pts, to_pts));
    let size = std::fs::metadata(source).map_or(0, |m| m.len());
    run_copy(&argv, copy_timeout(size), &found.path)?;
    Ok(extra)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::read_tests::Rig;
    use super::*;
    use serde_json::{Value, json};
    use sim_recording::recording::Video;

    #[test]
    fn the_copy_starts_at_the_cue_and_never_re_encodes() {
        let a = args(Path::new("/r/video.webm"), Path::new("/o/out.webm"), 1_500_000_000, Some(4_000_000_005)).join(" ");
        assert_eq!(
            a,
            "-y -hide_banner -nostdin -loglevel error -ss 1.500000000 -to 4.000000005 -i /r/video.webm -map 0 -c copy -avoid_negative_ts make_zero -f webm /o/out.webm"
        );
        assert!(!args(Path::new("a"), Path::new("b"), 0, None).contains(&"-to".to_owned()));
    }

    fn id_bytes(id: u32) -> Vec<u8> {
        let b = id.to_be_bytes();
        b[b.iter().take_while(|&&x| x == 0).count()..].to_vec()
    }

    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        let n = payload.len() as u64;
        let mut width = 1;
        while n >= (1u64 << (7 * width)) - 1 {
            width += 1;
        }
        let mut out = id_bytes(id);
        out.extend_from_slice(&(n | 1 << (7 * width)).to_be_bytes()[8 - width..]);
        out.extend_from_slice(payload);
        out
    }

    fn uint(id: u32, v: u64) -> Vec<u8> {
        let b = v.to_be_bytes();
        el(id, &b[b.iter().take_while(|&&x| x == 0).count().min(7)..])
    }

    /// A WebM of 4 s of video at 4 frames a second, a keyframe and a Cue every 2 s, the first frame at 0.
    fn webm_bytes() -> Vec<u8> {
        let track =
            el(0xAE, &[uint(0xD7, 1), uint(0x83, 1), el(0x86, b"V_VP9"), el(0xE0, &[uint(0xB0, 64), uint(0xBA, 32)].concat())].concat());
        let mut seg =
            [el(0x1549_A966, &[uint(0x2A_D7B1, 1_000_000), el(0x4489, &4000f64.to_be_bytes())].concat()), el(0x1654_AE6B, &track)].concat();
        let mut cues = Vec::new();
        for c in 0..2u64 {
            cues.push((c * 2000, seg.len() as u64));
            let mut kids = vec![uint(0xE7, c * 2000)];
            for f in 0..8i16 {
                let mut b = vec![0x81];
                b.extend_from_slice(&(f * 250).to_be_bytes());
                b.push(if f == 0 { 0x80 } else { 0 });
                b.extend_from_slice(&[7; 10]);
                kids.push(el(0xA3, &b));
            }
            seg.extend(el(0x1F43_B675, &kids.concat()));
        }
        let points = cues
            .iter()
            .map(|&(t, o)| el(0xBB, &[uint(0xB3, t), el(0xB7, &[uint(0xF7, 1), uint(0xF1, o)].concat())].concat()))
            .collect::<Vec<_>>()
            .concat();
        seg.extend(el(0x1C53_BB6B, &points));
        [el(0x1A45_DFA3, &[uint(0x4286, 1), el(0x4282, b"webm")].concat()), el(0x1853_8067, &seg)].concat()
    }

    /// The recording's `video.webm` sits `OFFSET` after its origin.
    const OFFSET: u64 = 500_000_000;

    fn with_video(rig: &Rig, state: VideoState) -> String {
        let (id, dir) = rig.make();
        std::fs::write(dir.join("video.webm"), webm_bytes()).unwrap();
        rig.rec
            .store
            .update("pixel", &id, |m| {
                m.video = Some(Video {
                    state,
                    codec: "vp9".into(),
                    file: (state == VideoState::Webm).then(|| "video.webm".into()),
                    offset_ns: OFFSET,
                    ..Default::default()
                });
            })
            .unwrap();
        id
    }

    fn call(rig: &Rig, id: &str, out: &Path, extra: Value) -> Result<Value, String> {
        let mut p = json!({"id": id, "format": "webm", "path": out.to_str().unwrap()});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        rig.call("recording_export", p)
    }

    fn out(rig: &Rig, name: &str) -> PathBuf {
        rig.root.join(name)
    }

    #[test]
    fn no_range_copies_the_file_byte_for_byte_and_says_the_video_is_not_redacted() {
        let rig = Rig::new();
        let id = with_video(&rig, VideoState::Webm);
        let path = out(&rig, "all.webm");
        // Needs no ffmpeg.
        TEST_FFMPEG.with(|f| *f.borrow_mut() = Some(ffmpeg::Status::Missing { why: "none".into() }));
        let answer = call(&rig, &id, &path, json!({})).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), webm_bytes());
        assert_eq!((answer["copied"].as_bool(), answer["redacted"].as_bool()), (Some(true), Some(false)));
        assert_eq!(answer["bytes"].as_u64(), Some(webm_bytes().len() as u64));
        assert!(answer["warnings"][0].as_str().unwrap().starts_with("video_unredacted"), "{answer}");
        // `reveal` changes nothing, and the answer still says so.
        let again = call(&rig, &id, &out(&rig, "all2.webm"), json!({"reveal": true})).unwrap();
        assert!(again["warnings"][0].as_str().unwrap().starts_with("video_unredacted"));
        assert!(call(&rig, &id, &path, json!({"redact": false})).unwrap_err().contains("reveal"));
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
    }

    #[test]
    fn a_recording_still_on_segments_answers_unsupported_with_its_state() {
        let rig = Rig::new();
        for (state, word) in [(VideoState::Segments, "segments"), (VideoState::Transcoding, "transcoding"), (VideoState::Failed, "failed")]
        {
            let id = with_video(&rig, state);
            let path = out(&rig, "none.webm");
            let e = call(&rig, &id, &path, json!({})).unwrap_err();
            assert!(e.starts_with("unsupported: transcode pending") && e.contains(word), "{e}");
            assert!(!path.exists());
        }
        let (bare, _) = rig.make();
        assert!(call(&rig, &bare, &out(&rig, "x.webm"), json!({})).unwrap_err().contains("no video"));
    }

    #[test]
    fn a_range_with_no_ffmpeg_is_refused_and_says_what_to_install() {
        let rig = Rig::new();
        let id = with_video(&rig, VideoState::Webm);
        TEST_FFMPEG.with(|f| *f.borrow_mut() = Some(ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() }));
        let path = out(&rig, "cut.webm");
        let e = call(&rig, &id, &path, json!({"range": {"from_ns": 3_000_000_000u64}})).unwrap_err();
        assert!(e.starts_with("unsupported: ") && e.contains("install ffmpeg"), "{e}");
        assert!(!path.exists());
    }

    #[test]
    fn ranges_outside_the_video_are_refused() {
        let rig = Rig::new();
        let id = with_video(&rig, VideoState::Webm);
        let path = out(&rig, "late.webm");
        // The video ends at 3.75 s of presentation time, 4.25 s on the recording clock.
        let late = call(&rig, &id, &path, json!({"range": {"from_ns": 5_000_000_000u64}})).unwrap_err();
        assert!(late.contains("after the video's last frame") && late.contains("4250000000"), "{late}");
        // Both ends before the first frame (0.5 s): nothing of the video is in the range.
        let early = call(&rig, &id, &path, json!({"range": {"from_ns": 100_000_000u64, "to_ns": 300_000_000u64}})).unwrap_err();
        assert!(early.contains("before the video's first frame") && early.contains("500000000"), "{early}");
        assert!(!path.exists());
    }

    /// An ffmpeg that records its arguments and copies the input it was given to the output.
    #[cfg(unix)]
    fn fake_ffmpeg(rig: &Rig, exit: i32) -> (PathBuf, PathBuf) {
        let (bin, log) = (rig.root.join("ffmpeg"), rig.root.join("ffmpeg.args"));
        let script = format!(
            "for a in \"$@\"; do last=\"$a\"; done\nprintf '%s\\n' \"$*\" >> '{}'\nif [ {exit} -ne 0 ]; then echo 'Invalid data' >&2; exit {exit}; fi\nprintf trimmed > \"$last\"\n",
            log.display()
        );
        // Written so that no fork can hold it open for writing when it runs (ETXTBSY, #1694).
        sim_android::testing::write_script(&bin, &script);
        (bin, log)
    }

    #[cfg(unix)]
    fn use_ffmpeg(path: &Path) {
        let report = ffmpeg::Report {
            path: path.to_owned(),
            origin: ffmpeg::Origin::Env,
            version: "fake".into(),
            video: true,
            audio: Some("libopus"),
            sync: Some("-fps_mode"),
            unknown_options: Vec::new(),
        };
        TEST_FFMPEG.with(|f| *f.borrow_mut() = Some(ffmpeg::Status::Found(report)));
    }

    #[cfg(unix)]
    #[test]
    fn a_range_is_a_stream_copy_from_the_cue_at_or_before_it_with_the_offset_applied_once() {
        let rig = Rig::new();
        let id = with_video(&rig, VideoState::Webm);
        let (bin, log) = fake_ffmpeg(&rig, 0);
        use_ffmpeg(&bin);
        let path = out(&rig, "cut.webm");
        // 3 s on the recording clock is 2.5 s of presentation time: the Cue at 2 s starts the copy.
        let range = json!({"range": {"from_ns": 3_000_000_000u64, "to_ns": 4_000_000_000u64}});
        let answer = call(&rig, &id, &path, range).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"trimmed");
        let args = std::fs::read_to_string(&log).unwrap();
        assert!(args.contains("-ss 2.000000000 -to 3.500000000 -i "), "{args}");
        assert!(args.contains("-c copy") && !args.contains("libvpx") && !args.contains("-c:v"), "{args}");
        // The cut starts at the Cue, 2.5 s on the recording clock, and runs to the requested end.
        assert_eq!(
            (answer["start_ns"].as_u64(), answer["duration_ns"].as_u64(), answer["copied"].as_bool()),
            (Some(2_500_000_000), Some(1_500_000_000), Some(false))
        );
        // A range starting on the Cue (2.5 s here) keeps the same start; one before the first frame starts at 0.
        let on = call(&rig, &id, &out(&rig, "on.webm"), json!({"range": {"from_ns": 2_500_000_000u64}})).unwrap();
        assert_eq!((on["start_ns"].as_u64(), on["duration_ns"].as_u64()), (Some(2_500_000_000), Some(1_750_000_000)));
        let head = call(&rig, &id, &out(&rig, "head.webm"), json!({"range": {"to_ns": 1_500_000_000u64}})).unwrap();
        assert_eq!((head["start_ns"].as_u64(), head["duration_ns"].as_u64()), (Some(500_000_000), Some(1_000_000_000)));
        assert!(std::fs::read_to_string(&log).unwrap().lines().last().unwrap().contains("-ss 0.000000000 -to 1.000000000"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_ffmpeg_leaves_no_file_and_says_why() {
        let rig = Rig::new();
        let id = with_video(&rig, VideoState::Webm);
        let (bin, _) = fake_ffmpeg(&rig, 3);
        use_ffmpeg(&bin);
        let path = out(&rig, "bad.webm");
        let e = call(&rig, &id, &path, json!({"range": {"from_ns": 3_000_000_000u64}})).unwrap_err();
        assert!(e.contains("ffmpeg failed") && e.contains("Invalid data"), "{e}");
        let leftovers: Vec<_> = std::fs::read_dir(&rig.root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(!path.exists() && leftovers.is_empty(), "{leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn an_ffmpeg_that_hangs_is_killed_at_the_timeout_with_its_children() {
        let rig = Rig::new();
        let id = with_video(&rig, VideoState::Webm);
        let (bin, pid) = (rig.root.join("ffmpeg"), rig.root.join("grandchild.pid"));
        // A child that outlives the script's own shell unless the whole group is killed. The pid
        // is named only once complete (renamed into place), so a file there is the grandchild's.
        sim_android::testing::write_script(
            &bin,
            &format!("sleep 300 &\necho $! > '{p}.tmp'\nmv '{p}.tmp' '{p}'\nwait\n", p = pid.display()),
        );
        use_ffmpeg(&bin);
        let path = out(&rig, "hang.webm");
        // A loaded host may take longer than the timeout to start the script: that run proves nothing
        // about its children, so it is run again until the grandchild had started when ffmpeg was killed.
        let mut attempts = 0;
        while !pid.exists() {
            attempts += 1;
            assert!(attempts <= 12, "the script never started within the timeout");
            // Each run allows twice the last: a host this slow gets the time its script needs.
            TEST_TIMEOUT.with(|t| t.set(Some(Duration::from_millis(300 << attempts.min(5)))));
            let started = Instant::now();
            let e = call(&rig, &id, &path, json!({"range": {"from_ns": 3_000_000_000u64}}));
            TEST_TIMEOUT.with(|t| t.set(None));
            let e = e.unwrap_err();
            assert!(e.contains("ran longer than") && started.elapsed() < Duration::from_secs(20), "{e}");
            assert!(!path.exists());
        }
        // The grandchild was in the group: it is gone (or a zombie awaiting its reaper). Read from
        // /proc, so only Linux checks it; elsewhere the test covers the timeout and the cleanup.
        #[cfg(target_os = "linux")]
        {
            let child: i32 = std::fs::read_to_string(&pid).unwrap().trim().parse().unwrap();
            let until = Instant::now() + Duration::from_secs(20);
            loop {
                let stat = std::fs::read_to_string(format!("/proc/{child}/stat"));
                if stat.is_err() || stat.is_ok_and(|s| s.contains(") Z ")) {
                    break;
                }
                assert!(Instant::now() < until, "the grandchild {child} outlived its group's kill");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = pid;
    }
}
