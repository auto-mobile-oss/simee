//! A recording's device audio (#1057; design: docs/design/record-playback.md, "The files" and
//! section 5): host-timestamped PCM buffers cut into `audio/seg-<n>.pcm` (s16le, interleaved
//! stereo) with `audio/index.jsonl`, one line per closed segment, `{"seq","t_ns","samples","rate"}`.
//! Each line carries its segment's rate, so the files say how to read them without the manifest
//! (a recovered manifest has none), and a tap whose rate changes mid-take starts a new segment.
//!
//! Every buffer comes with the host time of its first sample (the tap's `AudioTimeStamp`,
//! converted to `CLOCK_UPTIME_RAW` nanoseconds). A buffer that starts where the open segment's
//! samples end (its stamp less than one and a half buffers after the last one's) continues it: the sample count is the truth, the
//! stamp only checks it. One that doesn't (a missing buffer, the tap helper rebuilding its tap
//! when a device's audio clients change, its sample time restarting) starts a new segment at its
//! own time, so **a gap is a missing `t`, never silence made up**: [`gaps`] reads them back.
//!
//! Segments are also cut on the recording clock's [`SEGMENT_NS`] grid, so a segment holds at most
//! one grid step of audio and a reader seeks by `t_ns`. (The video's segments are cut at the first
//! IDR past two seconds; the audio is cut on the grid rather than at those IDRs because its thread
//! runs ahead of the video's seal.)
//!
//! [`Cutter`] is the cutting in memory, [`Writer`] the files. [`assemble`] is the transcode's
//! input: the segments laid out by `t_ns` from the video's first frame, gaps as silence there and
//! only there.

use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::SEGMENT_NS;
use super::files::{Sealed, hex};
use sim_core::perf::{private_dir, private_file};

/// The directory of a recording's live audio.
pub const DIR: &str = "audio";
/// Its index, relative to the recording.
pub const INDEX: &str = "audio/index.jsonl";
/// Channels in every segment: the tap's stereo mixdown.
pub const CHANNELS: usize = 2;
/// Bytes of one frame (a sample per channel, s16le).
pub const FRAME_BYTES: usize = CHANNELS * 2;
/// The rate the design names and the tap delivers on Apple silicon (the manifest says the one used).
pub const DEFAULT_RATE: u32 = 48_000;

const NS: u128 = 1_000_000_000;

/// A segment's file name in [`DIR`].
pub fn segment_file(seq: u64) -> String {
    format!("seg-{seq:06}.pcm")
}

/// One line of `audio/index.jsonl`: a closed segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexLine {
    pub seq: u64,
    /// Its first sample's time on the recording clock.
    pub t_ns: u64,
    /// Frames (a sample per channel) in it.
    pub samples: u64,
    /// Its frames a second (a line written before the rate was recorded is [`DEFAULT_RATE`]).
    #[serde(default = "default_rate")]
    pub rate: u32,
}

fn default_rate() -> u32 {
    DEFAULT_RATE
}

impl IndexLine {
    /// Where its last sample ends.
    pub fn end_ns(&self) -> u64 {
        self.t_ns + frames_to_ns(self.samples, self.rate)
    }
}

/// The span of `frames` at `rate`.
pub fn frames_to_ns(frames: u64, rate: u32) -> u64 {
    u64::try_from(u128::from(frames) * NS / u128::from(rate.max(1))).unwrap_or(u64::MAX)
}

/// How many frames start before `ns` has passed (the frames at 0, 1/rate, ... below `ns`).
fn frames_before(ns: u64, rate: u32) -> u64 {
    let r = u128::from(rate.max(1));
    u64::try_from((u128::from(ns) * r).div_ceil(NS)).unwrap_or(u64::MAX)
}

/// The nearest frame to `ns`.
fn frames_at(ns: u64, rate: u32) -> u64 {
    let r = u128::from(rate.max(1));
    u64::try_from((u128::from(ns) * r + NS / 2) / NS).unwrap_or(u64::MAX)
}

/// What a pushed buffer does to the files, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Append the buffer's frames `range` to segment `seq` (opening it when new).
    Append { seq: u64, range: Range<usize> },
    /// The segment is closed: its index line.
    Close(IndexLine),
}

#[derive(Clone, Copy, Debug)]
struct Open {
    seq: u64,
    t_ns: u64,
    frames: u64,
}

/// Cuts timestamped buffers into segments.
#[derive(Debug)]
pub struct Cutter {
    origin_mono_ns: u64,
    rate: u32,
    open: Option<Open>,
    next_seq: u64,
    gaps: u64,
}

impl Cutter {
    /// A cutter for a take whose clock starts at `origin_mono_ns`, at `rate` frames a second.
    pub fn new(origin_mono_ns: u64, rate: u32) -> Cutter {
        Cutter { origin_mono_ns, rate: rate.max(1), open: None, next_seq: 0, gaps: 0 }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// The source's rate is now `rate`: a change closes the open segment (its frames are at the
    /// old rate), and the next buffer starts one at its own time.
    pub fn set_rate(&mut self, rate: u32) -> Option<IndexLine> {
        let rate = rate.max(1);
        if rate == self.rate {
            return None;
        }
        let closed = self.close();
        self.rate = rate;
        closed
    }

    /// Breaks in the audio so far: a buffer that didn't continue the segment before it.
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    /// A buffer of `frames` whose first sample was at `t_mono_ns` (host monotonic). With
    /// `discontinuity` (the source says its own count restarted) it never continues the open
    /// segment. Frames before the take's origin are dropped.
    pub fn push(&mut self, t_mono_ns: u64, frames: usize, discontinuity: bool) -> Vec<Step> {
        let mut steps = Vec::new();
        if frames == 0 {
            return steps;
        }
        let rate = self.rate;
        // The first frame at or after the origin, and its time on the recording clock.
        let first = if t_mono_ns >= self.origin_mono_ns {
            0
        } else {
            usize::try_from(frames_before(self.origin_mono_ns - t_mono_ns, rate)).unwrap_or(usize::MAX)
        };
        if first >= frames {
            return steps;
        }
        let t_ns = (t_mono_ns + frames_to_ns(first as u64, rate)).saturating_sub(self.origin_mono_ns);
        // Stamp to stamp more than a buffer and a half apart (half a buffer off where the samples
        // say it goes) is a gap.
        let tolerance = frames_to_ns(frames as u64, rate) / 2;
        let continues = !discontinuity
            && self.open.is_some_and(|o| {
                let expected = o.t_ns + frames_to_ns(o.frames, rate);
                t_ns.abs_diff(expected) <= tolerance
            });
        if !continues && let Some(line) = self.close() {
            self.gaps += 1;
            steps.push(Step::Close(line));
        }
        // Where the next frame goes when no segment is open.
        let mut start = t_ns;
        let mut k = first;
        while k < frames {
            let o = *self.open.get_or_insert_with(|| {
                let seq = self.next_seq;
                self.next_seq += 1;
                Open { seq, t_ns: start, frames: 0 }
            });
            let boundary = (o.t_ns / SEGMENT_NS + 1) * SEGMENT_NS;
            let fit = frames_before(boundary - o.t_ns, rate).saturating_sub(o.frames);
            let take = usize::try_from(fit).unwrap_or(usize::MAX).min(frames - k);
            if take > 0 {
                steps.push(Step::Append { seq: o.seq, range: k..k + take });
                k += take;
                if let Some(open) = self.open.as_mut() {
                    open.frames += take as u64;
                }
            }
            if k < frames {
                // The grid step is full: the rest starts the next segment where this one ends.
                start = o.t_ns + frames_to_ns(o.frames + take as u64, rate);
                if let Some(line) = self.close() {
                    steps.push(Step::Close(line));
                }
            }
        }
        steps
    }

    /// Closes the open segment (at the end of the take): its index line.
    pub fn finish(&mut self) -> Option<IndexLine> {
        self.close()
    }

    fn close(&mut self) -> Option<IndexLine> {
        let o = self.open.take()?;
        (o.frames > 0).then_some(IndexLine { seq: o.seq, t_ns: o.t_ns, samples: o.frames, rate: self.rate })
    }
}

/// What a finished audio track holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub segments: u64,
    pub frames: u64,
    pub gaps: u64,
    pub bytes: u64,
}

/// Writes a take's `audio/`.
#[derive(Debug)]
pub struct Writer {
    dir: PathBuf,
    cutter: Cutter,
    file: Option<(u64, File)>,
    /// The open segment's bytes so far and their checksum.
    hash: (u64, Sha256),
    closed: Vec<Sealed>,
    index: File,
    summary: Summary,
}

impl Writer {
    /// Creates `<take>/audio/` (0700) and its index.
    pub fn create(take_dir: &Path, origin_mono_ns: u64, rate: u32) -> io::Result<Writer> {
        let dir = take_dir.join(DIR);
        private_dir(&dir)?;
        let index = private_file().create(true).append(true).open(take_dir.join(INDEX))?;
        Ok(Writer {
            dir,
            cutter: Cutter::new(origin_mono_ns, rate),
            file: None,
            hash: Default::default(),
            closed: Vec::new(),
            index,
            summary: Summary::default(),
        })
    }

    pub fn rate(&self) -> u32 {
        self.cutter.rate()
    }

    /// Appends a buffer of interleaved stereo samples at `rate` whose first sample was at
    /// `t_mono_ns`. A new rate starts a new segment.
    pub fn push(&mut self, t_mono_ns: u64, rate: u32, pcm: &[i16], discontinuity: bool) -> io::Result<()> {
        if let Some(line) = self.cutter.set_rate(rate) {
            self.close(line)?;
        }
        let frames = pcm.len() / CHANNELS;
        for step in self.cutter.push(t_mono_ns, frames, discontinuity) {
            match step {
                Step::Append { seq, range } => {
                    if self.file.as_ref().is_none_or(|(open, _)| *open != seq) {
                        let file = private_file().create_new(true).write(true).open(self.dir.join(segment_file(seq)))?;
                        self.file = Some((seq, file));
                        self.hash = Default::default();
                    }
                    let bytes: Vec<u8> = pcm[range.start * CHANNELS..range.end * CHANNELS].iter().flat_map(|s| s.to_le_bytes()).collect();
                    if let Some((_, file)) = self.file.as_mut() {
                        file.write_all(&bytes)?;
                        self.hash.0 += bytes.len() as u64;
                        self.hash.1.update(&bytes);
                    }
                    self.summary.bytes += bytes.len() as u64;
                    self.summary.frames += range.len() as u64;
                }
                Step::Close(line) => self.close(line)?,
            }
        }
        Ok(())
    }

    /// The segment's file is complete before its index line is written: a reader that trusts
    /// the index never reads a short segment.
    fn close(&mut self, line: IndexLine) -> io::Result<()> {
        if let Some((_, file)) = self.file.take() {
            file.sync_data()?;
        }
        let mut text = serde_json::to_vec(&line).map_err(io::Error::other)?;
        text.push(b'\n');
        self.index.write_all(&text)?;
        let (bytes, hash) = std::mem::take(&mut self.hash);
        let sha256 = hex(&hash.finalize());
        self.closed.push(Sealed { path: format!("{DIR}/{}", segment_file(line.seq)), bytes, sha256 });
        self.summary.segments += 1;
        Ok(())
    }

    /// The segments closed since the last call, for the files journal ([`super::files`]).
    pub fn take_closed(&mut self) -> Vec<Sealed> {
        std::mem::take(&mut self.closed)
    }

    /// Closes the open segment and the index.
    pub fn finish(mut self) -> io::Result<Summary> {
        if let Some(line) = self.cutter.finish() {
            self.close(line)?;
        }
        self.index.sync_data()?;
        self.summary.gaps = self.cutter.gaps();
        Ok(self.summary)
    }
}

/// A recording's audio index, in order; empty when it has none. A torn last line is skipped.
pub fn read_index(recording_dir: &Path) -> io::Result<Vec<IndexLine>> {
    let text = match std::fs::read_to_string(recording_dir.join(INDEX)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

/// The breaks between segments, `(from_ns, to_ns)`: where one segment's samples end and the next
/// one's start, when that is more than a frame later.
pub fn gaps(lines: &[IndexLine]) -> Vec<(u64, u64)> {
    lines
        .windows(2)
        .filter_map(|w| {
            let end = w[0].end_ns();
            (w[1].t_ns > end + frames_to_ns(1, w[0].rate)).then_some((end, w[1].t_ns))
        })
        .collect()
}

/// The rate most of the audio is at: what [`assemble`] writes.
pub fn output_rate(lines: &[IndexLine]) -> u32 {
    let mut by_rate: Vec<(u32, u64)> = Vec::new();
    for l in lines {
        match by_rate.iter_mut().find(|(r, _)| *r == l.rate) {
            Some((_, n)) => *n += l.samples,
            None => by_rate.push((l.rate, l.samples)),
        }
    }
    by_rate.iter().max_by_key(|(r, n)| (*n, *r)).map_or(DEFAULT_RATE, |(r, _)| (*r).max(1))
}

/// What [`assemble`] wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Assembled {
    pub frames: u64,
    /// Segments the index names whose files are gone: left as gaps.
    pub missing: Vec<u64>,
}

/// Writes the recording's audio as one s16le stereo stream at `rate` covering `[from_ns, to_ns)`
/// of the recording clock (the WebM's presentation 0 is `from_ns`, the video's first frame):
/// each segment where its `t_ns` puts it (resampled when its own rate differs), silence before it
/// when it starts later than what was written (a gap), and its head skipped when an earlier one
/// ran past its start. A segment whose file is gone (not found) is a gap too; any other read or
/// write failure is an error. Nothing past the last segment.
pub fn assemble(
    recording_dir: &Path,
    lines: &[IndexLine],
    rate: u32,
    from_ns: u64,
    to_ns: u64,
    out: &mut impl Write,
) -> io::Result<Assembled> {
    let rate = rate.max(1);
    let limit = frames_at(to_ns.saturating_sub(from_ns), rate);
    let mut done = Assembled::default();
    let mut ordered = lines.to_vec();
    ordered.sort_by_key(|l| (l.t_ns, l.seq));
    let mut silence = vec![0u8; 64 * 1024 / FRAME_BYTES * FRAME_BYTES];
    for line in ordered {
        if done.frames >= limit {
            break;
        }
        // The segment's first frame in the output, and the frames of it to skip: decided from its
        // index line, so a segment wholly outside the window is never read (nor reported missing).
        let (at, mut skip) =
            if line.t_ns >= from_ns { (frames_at(line.t_ns - from_ns, rate), 0) } else { (0, frames_at(from_ns - line.t_ns, rate)) };
        if at >= limit {
            break;
        }
        skip += done.frames.saturating_sub(at);
        if skip >= output_frames(line.samples, line.rate, rate) {
            continue;
        }
        let pcm = match read_segment(recording_dir, &line) {
            Ok(Some(pcm)) => pcm,
            // Gone: a gap, which the next segment's silence covers.
            Ok(None) => {
                done.missing.push(line.seq);
                continue;
            }
            Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", segment_file(line.seq)))),
        };
        let pcm = if line.rate == rate { pcm } else { resample(&pcm, line.rate, rate) };
        let frames = (pcm.len() / CHANNELS) as u64;
        if at > done.frames {
            write_silence(out, at - done.frames, &mut silence)?;
            done.frames = at;
        }
        if skip >= frames {
            continue;
        }
        let take = (frames - skip).min(limit - done.frames);
        let (a, b) =
            (usize::try_from(skip).unwrap_or(usize::MAX) * CHANNELS, usize::try_from(skip + take).unwrap_or(usize::MAX) * CHANNELS);
        let bytes: Vec<u8> = pcm[a..b].iter().flat_map(|s| s.to_le_bytes()).collect();
        out.write_all(&bytes)?;
        done.frames += take;
    }
    Ok(done)
}

/// How many output frames `samples` at `from` become at `to` (as [`resample`] makes them).
fn output_frames(samples: u64, from: u32, to: u32) -> u64 {
    if from == to {
        return samples;
    }
    u64::try_from(u128::from(samples) * u128::from(to) / u128::from(from.max(1))).unwrap_or(u64::MAX)
}

/// A segment's whole frames; `None` when its file is gone (not found). Any other failure is an
/// I/O error the caller keeps the audio for. A short file is what it has.
fn read_segment(recording_dir: &Path, line: &IndexLine) -> io::Result<Option<Vec<i16>>> {
    let file = match File::open(recording_dir.join(DIR).join(segment_file(line.seq))) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    BufReader::new(file).take(line.samples.saturating_mul(FRAME_BYTES as u64)).read_to_end(&mut bytes)?;
    bytes.truncate(bytes.len() / FRAME_BYTES * FRAME_BYTES);
    Ok(Some(bytes.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect()))
}

/// Interleaved stereo from `from` to `to` frames a second, linearly interpolated (a tap that
/// changed rate mid-take; the bulk of a recording is at the output rate and copied as it is).
pub fn resample(pcm: &[i16], from: u32, to: u32) -> Vec<i16> {
    let n = pcm.len() / CHANNELS;
    if n == 0 || from == to {
        return pcm[..n * CHANNELS].to_vec();
    }
    let out_n = usize::try_from(u128::from(n as u64) * u128::from(to) / u128::from(from.max(1))).unwrap_or(0);
    let mut out = Vec::with_capacity(out_n * CHANNELS);
    for i in 0..out_n {
        // The source position of output frame i, in 1/to steps of a source frame.
        let pos = i as u128 * u128::from(from);
        let k = usize::try_from(pos / u128::from(to)).unwrap_or(n - 1).min(n - 1);
        let frac = (pos % u128::from(to)) as f64 / f64::from(to);
        for c in 0..CHANNELS {
            let a = f64::from(pcm[k * CHANNELS + c]);
            let b = f64::from(pcm[(k + 1).min(n - 1) * CHANNELS + c]);
            out.push((a + (b - a) * frac).round() as i16);
        }
    }
    out
}

fn write_silence(out: &mut impl Write, frames: u64, buf: &mut [u8]) -> io::Result<()> {
    buf.fill(0);
    let mut left = frames * FRAME_BYTES as u64;
    while left > 0 {
        let n = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        out.write_all(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
