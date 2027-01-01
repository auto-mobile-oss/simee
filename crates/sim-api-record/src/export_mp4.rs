//! `recording_export` format `mp4` (#4771): the recording's video (and audio) as one progressive
//! MP4 with H.264 (and AAC), which QuickTime, a browser and a pull request comment play.
//!
//! While the recording still holds its H.264 segments the samples are copied as they are
//! ([`sim_recording::mp4`]), with no ffmpeg; its audio is PCM, which an MP4 can't hold, so the
//! host's ffmpeg encodes that beside the copied video (without one the file has no sound, and a
//! warning says so). Once the transcode has replaced the segments by a WebM, and when the picture's
//! size changed mid-recording, the video is encoded again by the host's ffmpeg.
//!
//! With `touches` ([`super::export_touches`]) the video is always encoded again, the marks over it.
//!
//! A range starts at the keyframe at or before it, as the `webm` export's does.

use std::fs::File;
use std::io::{BufWriter, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use sim_core::ffmpeg;
use sim_recording::fmp4_read::{self, Init};
use sim_recording::playback::{segment_lines, segment_pictures, segments_base};
use sim_recording::recording::audio as pcm;
use sim_recording::{fmp4, mp4};

use super::export::{Job, Report};
use super::export_touches::{self, Over, Touches};
use super::export_webm::{Feed, UNREDACTED, cut, ffmpeg_status, private_tmp, run_fed, secs};
use super::read::inside;

/// The H.264 encoders an ffmpeg may have, best first, with what keeps text on a screen sharp.
const ENCODERS: [&[&str]; 3] =
    [&["libx264", "-preset", "veryfast", "-crf", "20"], &["h264_videotoolbox", "-b:v", "6M"], &["libopenh264", "-b:v", "6M"]];

/// More than the header of any recording's MP4 (about 16 bytes a frame).
const MOOV_MAX: u64 = 64 << 20;

/// What a path wrote.
struct Done {
    start_ns: u64,
    duration_ns: u64,
    /// The video is the recording's own, not encoded again.
    copied: bool,
    audio: bool,
    warnings: Vec<String>,
}

/// `recording_export`'s `mp4` writer.
pub(super) fn write_mp4(job: &Job<'_>) -> Result<Report, String> {
    let video = job.manifest.video.as_ref().ok_or("the recording has no video")?;
    let touches = Touches::of(job)?;
    let (tmp, sink) = private_tmp(job.out)?;
    let work = tmp.with_extension("work");
    let done = make_private_dir(&work).and_then(|()| {
        let source = Source { job, work: &work, out: &tmp, offset_ns: video.offset_ns, base_ns: video.tfdt_base_ns, touches };
        if source.has_segments() {
            match source.copy_segments(sink) {
                // The transcode finished meanwhile and took the segments away.
                Err(_) if !source.has_segments() && job.dir.join(crate::transcode::WEBM).is_file() => {
                    source.encode_webm(crate::transcode::WEBM)
                }
                done => done,
            }
        } else {
            let state = format!("{:?}", video.state).to_lowercase();
            let file = video.file.as_deref().ok_or_else(|| format!("the recording has no video file (video state: {state})"))?;
            source.encode_webm(file)
        }
    });
    let _ = std::fs::remove_dir_all(&work);
    let report = done.and_then(|done| {
        let written = |e: std::io::Error| format!("writing {}: {e}", job.out.display());
        // Opened to write: Windows refuses to flush a file that was opened to be read.
        File::options().write(true).open(&tmp).and_then(|f| f.sync_all()).map_err(written)?;
        let bytes = std::fs::metadata(&tmp).map_err(written)?.len();
        sim_api_core::owner_files::publish(&tmp, job.out, job.replace).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists if !job.replace => {
                format!("{} already exists: pick another name, or pass `replace: true`", job.out.display())
            }
            _ => written(e),
        })?;
        let mut warnings = vec![UNREDACTED.to_owned()];
        warnings.extend(done.warnings);
        Ok(Report {
            bytes,
            warnings,
            extra: json!({
                "start_ns": done.start_ns,
                "duration_ns": done.duration_ns,
                "copied": done.copied,
                "audio": done.audio,
                "redacted": false,
            }),
        })
    });
    if report.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    report
}

/// A directory for the intermediate files, its owner's only: they are the screen and the sound.
fn make_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir(dir).map_err(|e| format!("writing {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("writing {}: {e}", dir.display()))?;
    }
    Ok(())
}

/// The frames of the range, read from the segments: `(segment file, frames in it)` and their places.
struct Picked {
    init: Init,
    frames: Vec<mp4::Frame>,
    /// Where each of `frames` is in its segment.
    offsets: Vec<usize>,
    segments: Vec<(PathBuf, usize)>,
    start_ns: u64,
    end_ns: u64,
}

struct Source<'a> {
    job: &'a Job<'a>,
    work: &'a Path,
    out: &'a Path,
    offset_ns: u64,
    /// Taken off the segments' times to get the recording clock (a ring save's).
    base_ns: u64,
    touches: Option<Touches>,
}

/// What goes with the video into an encode: its own inputs, and the stream to take.
#[derive(Default)]
struct With {
    inputs: Vec<String>,
    map: Option<&'static str>,
}

impl Source<'_> {
    fn has_segments(&self) -> bool {
        self.job.dir.join("video/index.jsonl").is_file()
    }

    /// `[from, to)` on the recording clock, inside the recording's span.
    fn wanted(&self) -> (u64, u64) {
        let end = self.job.manifest.span.t1_ns;
        let at = |t: i64| u64::try_from(t).unwrap_or(0);
        self.job.range.map_or((0, end), |(from, to)| (at(from), at(to).min(end)))
    }

    fn copy_segments(&self, sink: File) -> Result<Done, String> {
        let video = self.job.dir.join("video");
        let runs = crate::transcode::index_runs(&video)?;
        let [(init, segments)] = runs.as_slice() else { return self.encode_runs(&video) };
        let picked = self.pick(&video, init, segments)?;
        let over = Over {
            size: (picked.init.width, picked.init.height),
            pictures: segment_pictures(self.job.dir, self.job.manifest).unwrap_or_default(),
            start_ns: picked.start_ns,
            duration_ns: picked.end_ns - picked.start_ns,
            color: picked.init.color,
        };
        let mut said = Vec::new();
        if let Some(touches) = self.drawn(&over, &mut said) {
            let ffmpeg = self.need_ffmpeg("the touches are drawn into its video")?;
            drop(sink);
            let silent = self.work.join("video.mp4");
            write_frames(&picked, File::create(&silent).map_err(|e| format!("{}: {e}", silent.display()))?)?;
            let (sound, warnings) = self.pcm_input(over.start_ns, picked.end_ns)?;
            return self.encode_marked(&ffmpeg, &file_input(&silent), sound, touches, &over, [said, warnings].concat());
        }
        // With no sound to add, what is written here is the file; else it is ffmpeg's input.
        let sound = self.sound(picked.start_ns, picked.end_ns)?;
        let (start_ns, duration_ns) = (picked.start_ns, picked.end_ns - picked.start_ns);
        let done = |audio, warnings: Vec<String>| {
            let warnings = [said.clone(), warnings].concat();
            Done { start_ns, duration_ns, copied: true, audio, warnings }
        };
        let (pcm, rate, mut warnings) = match sound {
            Sound::None => {
                write_frames(&picked, sink)?;
                return Ok(done(false, Vec::new()));
            }
            Sound::Pcm { file, rate, warnings } => (file, rate, warnings),
        };
        let ffmpeg = match ffmpeg_status() {
            ffmpeg::Status::Found(found) => found.path,
            ffmpeg::Status::Missing { why } | ffmpeg::Status::Unanswered { why } => {
                write_frames(&picked, sink)?;
                warnings.push(format!(
                    "audio_dropped: the recording's sound needs ffmpeg to go into an MP4 and {why}; {}",
                    ffmpeg::install_hint_for(std::env::consts::OS)
                ));
                return Ok(done(false, warnings));
            }
        };
        drop(sink);
        let silent = self.work.join("video.mp4");
        write_frames(&picked, File::create(&silent).map_err(|e| format!("{}: {e}", silent.display()))?)?;
        let mut args = vec!["-i".to_owned(), silent.display().to_string()];
        args.extend(["-f", "s16le", "-ar", &rate.to_string(), "-ac", &pcm::CHANNELS.to_string(), "-i"].map(String::from));
        args.push(pcm.display().to_string());
        args.extend(["-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy"].map(String::from));
        self.run(&ffmpeg, args, duration_ns, self.out, None)?;
        Ok(Done { duration_ns: self.written_ns()?, ..done(true, warnings) })
    }

    /// The frames of the range, from the keyframe at or before its start.
    fn pick(&self, video: &Path, init: &str, segments: &[String]) -> Result<Picked, String> {
        let read = |name: &str| std::fs::read(inside(video, name)?).map_err(|e| format!("{name}: {e}"));
        let init = fmp4_read::read_init(&read(init)?).map_err(|e| format!("{init}: {e}"))?;
        let (from, to) = self.wanted();
        let mut base_ns = self.base_ns;
        // 0 is also what a rebuilt manifest says of a ring save; the list has the first segment's time.
        if base_ns == 0
            && let Some(name) = segments.first()
        {
            let list = std::fs::read_to_string(video.join("index.jsonl")).unwrap_or_default();
            let segment = fmp4_read::read_segment(&read(name)?).map_err(|e| format!("{name}: {e}"))?;
            base_ns = segments_base(0, &segment, init.timescale, segment_lines(&list).next().and_then(|l| l.t_ns));
        }
        let time = |ticks: u64| fmp4::ticks_to_ns(ticks, init.timescale).saturating_sub(base_ns);
        let (mut frames, mut offsets, mut picked) = (Vec::new(), Vec::new(), Vec::<(PathBuf, usize)>::new());
        for name in segments {
            let media = read(name)?;
            let segment = fmp4_read::read_segment(&media).map_err(|e| format!("{name}: {e}"))?;
            picked.push((video.join(name), 0));
            for s in &segment.samples {
                let t = time(s.ticks);
                // Later keyframes no later than the start replace what was picked before them.
                if s.keyframe && t <= from {
                    frames.clear();
                    offsets.clear();
                    let last = picked.len() - 1;
                    picked.drain(..last);
                    picked[0].1 = 0;
                }
                if frames.is_empty() && !s.keyframe || t >= to {
                    continue;
                }
                let size = u32::try_from(s.size).map_err(|_| format!("{name}: a frame too large"))?;
                frames.push(mp4::Frame { ticks: s.ticks, size, keyframe: s.keyframe });
                offsets.push(s.offset);
                if let Some(last) = picked.last_mut() {
                    last.1 += 1;
                }
            }
        }
        picked.retain(|(_, n)| *n > 0);
        let (Some(first), Some(last)) = (frames.first(), frames.last()) else {
            return Err(format!("`range` ({from} to {to} ns) has no frame of the video, which starts at {} ns", self.offset_ns));
        };
        let start_ns = time(first.ticks);
        let end_ns = to.max(time(last.ticks) + 1);
        if from >= self.job.manifest.span.t1_ns.max(1) {
            return Err(format!(
                "`range` starts at {from} ns, after the video's end (at {} ns on the recording clock)",
                self.job.manifest.span.t1_ns
            ));
        }
        Ok(Picked { init, frames, offsets, segments: picked, start_ns, end_ns })
    }

    /// The recording's sound over `[start, end)` as one PCM file, if it has any there.
    fn sound(&self, start_ns: u64, end_ns: u64) -> Result<Sound, String> {
        let lines = match pcm::read_index(self.job.dir) {
            Ok(lines) if !lines.is_empty() => lines,
            Ok(_) => return Ok(Sound::None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Sound::None),
            Err(e) => return Err(format!("{}: {e}", pcm::INDEX)),
        };
        let rate = pcm::output_rate(&lines);
        let file = self.work.join("audio.pcm");
        let written = File::create(&file).and_then(|f| {
            let mut out = BufWriter::new(f);
            let done = pcm::assemble(self.job.dir, &lines, rate, start_ns, end_ns, &mut out)?;
            out.flush()?;
            Ok(done)
        });
        let done = written.map_err(|e| format!("audio: {e}"))?;
        if done.frames == 0 {
            return Ok(Sound::None);
        }
        let gaps = (!done.missing.is_empty()).then(|| format!("audio_gaps: {} segments of the sound are gone", done.missing.len()));
        Ok(Sound::Pcm { file, rate, warnings: gaps.into_iter().collect() })
    }

    /// A recording whose picture changed size: an MP4 for one player needs one size, so it is encoded again.
    fn encode_runs(&self, video: &Path) -> Result<Done, String> {
        if self.job.range.is_some() {
            return Err("unsupported: a range of a recording whose picture changed size, as an MP4; export it without `range`".into());
        }
        let ffmpeg = self.need_ffmpeg("the picture changed size during the recording")?;
        let list = crate::transcode::concat_list(video, self.work)?;
        let (start_ns, end_ns) = (self.offset_ns, self.job.manifest.span.t1_ns.max(self.offset_ns + 1));
        let mut args = ["-f", "concat", "-safe", "0", "-i"].map(String::from).to_vec();
        args.push(list.display().to_string());
        let layout = crate::transcode::Layout::of(self.job.dir, self.job.manifest);
        let color = crate::transcode::color_of(video);
        let filters: Vec<String> = std::iter::once(color.ffmpeg_label()).chain(layout.fit.map(crate::transcode::fit_filter)).collect();
        let fit = ["-vf".to_owned(), filters.join(",")].into_iter().chain(color.ffmpeg_output().map(String::from));
        let (sound, warnings) = self.pcm_input(start_ns, end_ns)?;
        let over =
            Over { size: layout.fit.unwrap_or_default(), pictures: layout.placed(), start_ns, duration_ns: end_ns - start_ns, color };
        let mut said = warnings;
        if let Some(touches) = self.drawn(&over, &mut said) {
            // First into one size: ffmpeg starts a filter with two inputs over when a picture's size changes,
            // and the marks it has read would be gone.
            args.extend(["-map", "0:v:0"].map(String::from));
            args.extend(fit);
            let one_size = self.work.join("one-size.mp4");
            self.encode(&ffmpeg, &args, over.duration_ns, &one_size, None)?;
            return self.encode_marked(&ffmpeg, &file_input(&one_size), sound, touches, &over, said);
        }
        let audio = sound.map.is_some();
        args.extend(sound.inputs);
        args.extend(["-map", "0:v:0"].map(String::from));
        args.extend(sound.map.into_iter().flat_map(|m| ["-map".to_owned(), m.to_owned()]));
        args.extend(fit);
        self.encode(&ffmpeg, &args, over.duration_ns, self.out, None)?;
        Ok(Done { start_ns, duration_ns: self.written_ns()?, copied: false, audio, warnings: said })
    }

    /// The touches, when there are any to draw in `over`; `warnings` gets what there is to say of them.
    fn drawn(&self, over: &Over, warnings: &mut Vec<String>) -> Option<&Touches> {
        self.touches.as_ref().filter(|t| t.drawn_in(over, warnings))
    }

    /// The recording's sound over `[start, end)` as an encode's second input.
    fn pcm_input(&self, start_ns: u64, end_ns: u64) -> Result<(With, Vec<String>), String> {
        Ok(match self.sound(start_ns, end_ns)? {
            Sound::None => (With::default(), Vec::new()),
            Sound::Pcm { file, rate, warnings } => {
                let mut inputs =
                    ["-f", "s16le", "-ar", &rate.to_string(), "-ac", &pcm::CHANNELS.to_string(), "-i"].map(String::from).to_vec();
                inputs.push(file.display().to_string());
                (With { inputs, map: Some("1:a:0") }, warnings)
            }
        })
    }

    /// Encodes the video of `input` with the marks over it, and its sound.
    fn encode_marked(
        &self,
        ffmpeg: &ffmpeg::Report,
        input: &[String],
        sound: With,
        touches: &Touches,
        over: &Over,
        warnings: Vec<String>,
    ) -> Result<Done, String> {
        let marks = if sound.inputs.is_empty() { 1 } else { 2 };
        let mut args = [input, &sound.inputs].concat();
        args.extend(export_touches::INPUT.map(String::from));
        args.extend(["-filter_complex".to_owned(), export_touches::filter(marks, over.color), "-map".to_owned(), "[v]".to_owned()]);
        args.extend(sound.map.into_iter().flat_map(|m| ["-map".to_owned(), m.to_owned()]));
        args.extend(over.color.ffmpeg_output().map(String::from));
        args.extend(export_touches::end(over.duration_ns));
        self.encode(ffmpeg, &args, over.duration_ns, self.out, Some(&|out| touches.write(over, out)))?;
        let (start_ns, audio) = (over.start_ns, sound.map.is_some());
        Ok(Done { start_ns, duration_ns: self.written_ns()?, copied: false, audio, warnings })
    }

    fn encode_webm(&self, file: &str) -> Result<Done, String> {
        let source = inside(self.job.dir, file)?;
        let cut = cut(self.job, &source, self.offset_ns)?;
        let ffmpeg = self.need_ffmpeg("its video is a WebM by now")?;
        let mut args = vec!["-ss".to_owned(), secs(cut.start_pts)];
        if let Some(to) = cut.to_pts {
            args.extend(["-to".to_owned(), secs(to)]);
        }
        args.extend(file_input(&source));
        let over = cut.over(self.job, self.offset_ns);
        let mut warnings = Vec::new();
        if let Some(touches) = self.drawn(&over, &mut warnings) {
            let sound = With { inputs: Vec::new(), map: cut.audio.then_some("0:a:0") };
            return self.encode_marked(&ffmpeg, &args, sound, touches, &over, warnings);
        }
        args.extend(["-map", "0:v:0", "-map", "0:a:0?", "-vf"].map(String::from));
        args.push(cut.color.ffmpeg_label());
        args.extend(cut.color.ffmpeg_output().map(String::from));
        self.encode(&ffmpeg, &args, cut.end_pts.saturating_sub(cut.start_pts), self.out, None)?;
        Ok(Done { start_ns: over.start_ns, duration_ns: self.written_ns()?, copied: false, audio: cut.audio, warnings })
    }

    fn need_ffmpeg(&self, because: &str) -> Result<ffmpeg::Report, String> {
        match ffmpeg_status() {
            ffmpeg::Status::Found(found) => Ok(found),
            ffmpeg::Status::Missing { why } | ffmpeg::Status::Unanswered { why } => Err(format!(
                "unsupported: this recording needs ffmpeg to become an MP4 ({because}) and {why}; {}",
                ffmpeg::install_hint_for(std::env::consts::OS)
            )),
        }
    }

    /// Encodes the video again with the first H.264 encoder this ffmpeg has.
    fn encode(
        &self,
        ffmpeg: &ffmpeg::Report,
        input: &[String],
        duration_ns: u64,
        out: &Path,
        feed: Option<Feed<'_>>,
    ) -> Result<(), String> {
        let sync = ffmpeg.sync.unwrap_or(ffmpeg::SYNC_OPTIONS[0]);
        let mut missing = String::new();
        for encoder in ENCODERS {
            let mut args = input.to_vec();
            args.push("-c:v".into());
            args.extend(encoder.iter().map(|s| (*s).to_owned()));
            // Every frame at its own time, as the transcode keeps them.
            args.extend(["-pix_fmt", "yuv420p", sync, "vfr", "-enc_time_base:v", "1/1000"].map(String::from));
            // No B-frames: with them ffmpeg ends the file early when the last frame stands for long.
            args.extend(["-bf".to_owned(), "0".to_owned(), "-t".to_owned(), secs(duration_ns)]);
            match self.run(&ffmpeg.path, args, duration_ns, out, feed) {
                Err(e) if e.contains("Unknown encoder") || e.contains("Encoder not found") => missing = e,
                done => return done,
            }
        }
        Err(format!("unsupported: this ffmpeg has no H.264 encoder (libx264, h264_videotoolbox or libopenh264): {missing}"))
    }

    /// Runs ffmpeg on `args` (its inputs, maps and video codec) into the MP4. Not at the transcode's
    /// low priority: someone is waiting for this file.
    fn run(&self, ffmpeg: &Path, args: Vec<String>, duration_ns: u64, out: &Path, feed: Option<Feed<'_>>) -> Result<(), String> {
        let mut argv = vec![ffmpeg.display().to_string()];
        argv.extend(["-y", "-hide_banner", "-nostdin", "-loglevel", "error"].map(String::from));
        argv.extend(args);
        argv.extend(["-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart", "-f", "mp4"].map(String::from));
        argv.push(out.display().to_string());
        run_fed(&argv, Duration::from_secs(120 + 5 * (duration_ns / 1_000_000_000)), ffmpeg, feed)
    }

    /// How long the file ffmpeg wrote runs: a frame at the end of a cut can stand past it.
    fn written_ns(&self) -> Result<u64, String> {
        let mut head = Vec::new();
        let read = File::open(self.out).and_then(|f| f.take(MOOV_MAX).read_to_end(&mut head));
        read.map_err(|e| format!("{}: {e}", self.out.display()))?;
        fmp4_read::movie_duration_ns(&head).map_err(|e| format!("the MP4 ffmpeg wrote can't be read: {e}"))
    }
}

fn file_input(file: &Path) -> [String; 2] {
    ["-i".to_owned(), file.display().to_string()]
}

enum Sound {
    None,
    Pcm { file: PathBuf, rate: u32, warnings: Vec<String> },
}

/// Writes the MP4 of `picked`: its header, then each frame's bytes from its segment.
fn write_frames(picked: &Picked, sink: File) -> Result<(), String> {
    let chunks: Vec<usize> = picked.segments.iter().map(|(_, n)| *n).collect();
    let first = picked.frames.first().map_or(0, |f| f.ticks);
    let shown = u128::from(picked.end_ns - picked.start_ns) * u128::from(picked.init.timescale);
    let end = first + u64::try_from(shown.div_ceil(1_000_000_000)).unwrap_or(u64::MAX - first);
    let header = mp4::header(&picked.init, &picked.frames, &chunks, end).map_err(|e| e.to_string())?;
    let failed = |e: std::io::Error| format!("writing the MP4: {e}");
    let mut out = BufWriter::new(sink);
    out.write_all(&header).map_err(failed)?;
    let mut places = picked.offsets.iter().zip(&picked.frames);
    for (path, n) in &picked.segments {
        let media = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        for (&at, frame) in places.by_ref().take(*n) {
            let bytes = media.get(at..at + frame.size as usize).ok_or("a segment changed while it was exported")?;
            out.write_all(bytes).map_err(failed)?;
        }
    }
    out.flush().map_err(failed)
}
