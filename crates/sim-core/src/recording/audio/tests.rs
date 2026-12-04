#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

const RATE: u32 = 48_000;
/// The tap's buffer on Apple silicon: 512 frames, 10.667 ms.
const BUF: usize = 512;
const ORIGIN: u64 = 5_000_000_000;

fn buf_ns() -> u64 {
    frames_to_ns(BUF as u64, RATE)
}

struct Tmp(PathBuf);

impl Tmp {
    fn new() -> Tmp {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("simee-audio-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Tmp(dir)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every step of `n` back-to-back buffers from `t0` (host time), and the cutter's end.
fn run(cutter: &mut Cutter, t0: u64, n: usize) -> (Vec<Step>, Vec<IndexLine>) {
    let mut steps = Vec::new();
    for i in 0..n {
        steps.extend(cutter.push(t0 + frames_to_ns((i * BUF) as u64, RATE), BUF, false));
    }
    let mut lines: Vec<IndexLine> = steps.iter().filter_map(|s| if let Step::Close(l) = s { Some(*l) } else { None }).collect();
    lines.extend(cutter.finish());
    (steps, lines)
}

#[test]
fn contiguous_buffers_fill_one_segment_per_grid_step_and_lose_no_frame() {
    let mut cutter = Cutter::new(ORIGIN, RATE);
    // 5 s of buffers from 0.25 s on the recording clock.
    let n = 5 * RATE as usize / BUF;
    let (steps, lines) = run(&mut cutter, ORIGIN + 250_000_000, n);
    let appended: usize = steps.iter().map(|s| if let Step::Append { range, .. } = s { range.len() } else { 0 }).sum();
    assert_eq!(appended, n * BUF, "every frame lands in a segment");
    assert_eq!(lines.iter().map(|l| l.samples).sum::<u64>(), (n * BUF) as u64);
    assert_eq!(lines.iter().map(|l| l.seq).collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(lines[0].t_ns, 250_000_000, "the first segment starts at the first buffer's time");
    // Cut on the 2 s grid: the second segment starts at 2 s (to a frame), the third at 4 s.
    let frame = frames_to_ns(1, RATE);
    assert!(lines[1].t_ns >= SEGMENT_NS && lines[1].t_ns < SEGMENT_NS + frame, "{lines:?}");
    assert!(lines[2].t_ns >= 2 * SEGMENT_NS && lines[2].t_ns < 2 * SEGMENT_NS + frame, "{lines:?}");
    for w in lines.windows(2) {
        assert!(w[1].t_ns.abs_diff(w[0].end_ns()) <= 1, "segments split at the grid are contiguous: {w:?}");
    }
    assert!(gaps(&lines).is_empty());
    assert_eq!(cutter.gaps(), 0);
}

#[test]
fn a_buffer_split_at_the_grid_keeps_its_order() {
    let mut cutter = Cutter::new(0, RATE);
    // A buffer that starts 5 frames before 2 s.
    let t = SEGMENT_NS - frames_to_ns(5, RATE);
    let mut steps = cutter.push(t, BUF, false);
    steps.extend(cutter.finish().map(Step::Close));
    assert_eq!(
        steps,
        vec![
            Step::Append { seq: 0, range: 0..5 },
            Step::Close(IndexLine { seq: 0, t_ns: t, samples: 5, rate: RATE }),
            Step::Append { seq: 1, range: 5..BUF },
            Step::Close(IndexLine { seq: 1, t_ns: SEGMENT_NS, samples: (BUF - 5) as u64, rate: RATE }),
        ]
    );
}

#[test]
fn jitter_in_the_stamps_continues_the_segment_at_its_sample_count() {
    let mut cutter = Cutter::new(0, RATE);
    let mut steps = cutter.push(100_000_000, BUF, false);
    // The next stamp is 3 ms late, within a buffer and a half: the samples continue.
    steps.extend(cutter.push(100_000_000 + buf_ns() + 3_000_000, BUF, false));
    assert!(!steps.iter().any(|s| matches!(s, Step::Close(_))), "{steps:?}");
    let line = cutter.finish().unwrap();
    assert_eq!((line.t_ns, line.samples), (100_000_000, 2 * BUF as u64));
}

#[test]
fn a_missing_buffer_is_a_gap_by_host_time_never_filled() {
    let mut cutter = Cutter::new(0, RATE);
    let t0 = 1_000_000_000;
    let mut lines = Vec::new();
    for i in [0u64, 1, 2, 4, 5] {
        for s in cutter.push(t0 + i * buf_ns(), BUF, false) {
            if let Step::Close(l) = s {
                lines.push(l);
            }
        }
    }
    lines.extend(cutter.finish());
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!((lines[0].t_ns, lines[0].samples), (t0, 3 * BUF as u64));
    assert_eq!((lines[1].t_ns, lines[1].samples), (t0 + 4 * buf_ns(), 2 * BUF as u64), "the new segment starts at its own stamp");
    assert_eq!(gaps(&lines), vec![(t0 + frames_to_ns(3 * BUF as u64, RATE), t0 + 4 * buf_ns())]);
    assert_eq!(cutter.gaps(), 1);
}

/// What the research on the host saw (#1057): the helper rebuilt its tap when a client appeared,
/// a 62.9 ms hole between buffers, and the new aggregate's sample time restarted. Host time alone
/// finds the hole; a source that says it restarted starts a segment even when the stamps line up.
#[test]
fn a_tap_rebuild_starts_a_new_segment() {
    let mut cutter = Cutter::new(0, RATE);
    let t0 = 1_000_000_000;
    cutter.push(t0, BUF, false);
    let hole = cutter.push(t0 + buf_ns() + 62_900_000, BUF, false);
    assert!(matches!(hole[0], Step::Close(IndexLine { seq: 0, .. })), "{hole:?}");
    assert_eq!(hole[1], Step::Append { seq: 1, range: 0..BUF });
    // Stamps that line up, but the source restarted its count.
    let restarted = cutter.push(t0 + 2 * buf_ns() + 62_900_000, BUF, true);
    assert!(matches!(restarted[0], Step::Close(IndexLine { seq: 1, .. })), "{restarted:?}");
    assert_eq!(cutter.gaps(), 2);
}

#[test]
fn frames_before_the_origin_are_dropped() {
    let mut cutter = Cutter::new(ORIGIN, RATE);
    // Before the take: nothing.
    assert!(cutter.push(ORIGIN - 2 * buf_ns(), BUF, false).is_empty());
    // Straddling the origin: the frames from it on, at 0 (to within a frame).
    let steps = cutter.push(ORIGIN - frames_to_ns(100, RATE), BUF, false);
    assert_eq!(steps, vec![Step::Append { seq: 0, range: 100..BUF }]);
    let line = cutter.finish().unwrap();
    assert!(line.t_ns < frames_to_ns(1, RATE), "{line:?}");
    assert_eq!(line.samples, (BUF - 100) as u64);
}

fn tone(frames: usize, value: i16) -> Vec<i16> {
    (0..frames).flat_map(|i| [value, (i % 7) as i16]).collect()
}

/// The track written and read back: segment files hold exactly the samples the index counts,
/// the index lines parse, and the assembly puts each segment at its time with silence in the gap.
#[test]
fn the_writer_leaves_segments_and_an_index_that_read_back() {
    let tmp = Tmp::new();
    let mut w = Writer::create(&tmp.0, ORIGIN, RATE).unwrap();
    let t0 = ORIGIN + 500_000_000;
    for i in 0..3u64 {
        w.push(t0 + i * buf_ns(), RATE, &tone(BUF, 1000), false).unwrap();
    }
    // A 100 ms hole, then two more buffers.
    let t1 = t0 + 3 * buf_ns() + 100_000_000;
    for i in 0..2u64 {
        w.push(t1 + i * buf_ns(), RATE, &tone(BUF, -2000), false).unwrap();
    }
    let summary = w.finish().unwrap();
    assert_eq!(summary, Summary { segments: 2, frames: 5 * BUF as u64, gaps: 1, bytes: (5 * BUF * FRAME_BYTES) as u64 });
    let lines = read_index(&tmp.0).unwrap();
    assert_eq!(
        lines,
        vec![
            IndexLine { seq: 0, t_ns: 500_000_000, samples: 3 * BUF as u64, rate: RATE },
            IndexLine { seq: 1, t_ns: t1 - ORIGIN, samples: 2 * BUF as u64, rate: RATE },
        ]
    );
    let raw = std::fs::read_to_string(tmp.0.join(INDEX)).unwrap();
    assert!(raw.starts_with("{\"seq\":0,\"t_ns\":500000000,\"samples\":1536,\"rate\":48000}\n"), "{raw}");
    for l in &lines {
        let bytes = std::fs::read(tmp.0.join(DIR).join(segment_file(l.seq))).unwrap();
        assert_eq!(bytes.len() as u64, l.samples * FRAME_BYTES as u64, "segment {} holds what the index counts", l.seq);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&tmp.0.join(DIR)), 0o700);
        assert_eq!(mode(&tmp.0.join(INDEX)), 0o600);
        assert_eq!(mode(&tmp.0.join(DIR).join(segment_file(0))), 0o600);
    }

    // Laid out from 0.25 s (the video's first frame) to the end of the take.
    let from = 250_000_000;
    let mut out = Vec::new();
    let frames = assemble(&tmp.0, &lines, RATE, from, 10_000_000_000, &mut out).unwrap().frames;
    assert_eq!(out.len() as u64, frames * FRAME_BYTES as u64);
    let left = |frame: u64| i16::from_le_bytes([out[frame as usize * 4], out[frame as usize * 4 + 1]]);
    let lead = frames_at(250_000_000, RATE);
    assert_eq!(left(0), 0, "silence before the first segment");
    assert_eq!(left(lead - 1), 0);
    assert_eq!(left(lead), 1000, "the first segment starts at its t less from");
    let second = frames_at(t1 - ORIGIN - from, RATE);
    assert_eq!(left(lead + 3 * BUF as u64), 0, "the gap is silence");
    assert_eq!(left(second - 1), 0);
    assert_eq!(left(second), -2000, "the second segment starts at its own t");
    assert_eq!(frames, second + 2 * BUF as u64, "nothing past the last segment");

    // From after the first segment's start: its head is skipped; and an end at the second
    // segment's start leaves it out, with no silence made up after the first.
    let mut out = Vec::new();
    let frames = assemble(&tmp.0, &lines, RATE, 500_000_000 + buf_ns(), t1 - ORIGIN, &mut out).unwrap().frames;
    assert_eq!(frames, 2 * BUF as u64);
    assert_eq!(i16::from_le_bytes([out[0], out[1]]), 1000);
}

#[test]
fn no_index_reads_as_no_audio() {
    let tmp = Tmp::new();
    assert!(read_index(&tmp.0).unwrap().is_empty());
    let mut out = Vec::new();
    assert_eq!(assemble(&tmp.0, &[], RATE, 0, SEGMENT_NS, &mut out).unwrap(), Assembled::default());
    assert!(out.is_empty());
}

/// Review of #1057: a tap rebuilt at 44.1 kHz mid-take. Its buffers start a new segment whose line
/// says 44,100, so nothing is read at the wrong rate; the assembly resamples it to the take's
/// rate, at its own time.
#[test]
fn a_rate_change_starts_a_segment_that_carries_its_rate() {
    let tmp = Tmp::new();
    let mut w = Writer::create(&tmp.0, 0, RATE).unwrap();
    w.push(100_000_000, RATE, &tone(480, 1000), false).unwrap();
    w.push(110_000_000, RATE, &tone(480, 1000), false).unwrap();
    // The stamps line up, but the rate changed: a new segment at 44.1 kHz.
    w.push(120_000_000, 44_100, &tone(441, 3000), false).unwrap();
    w.push(130_000_000, 44_100, &tone(441, 3000), false).unwrap();
    let summary = w.finish().unwrap();
    assert_eq!(summary.segments, 2);
    let lines = read_index(&tmp.0).unwrap();
    assert_eq!(
        lines,
        vec![
            IndexLine { seq: 0, t_ns: 100_000_000, samples: 960, rate: RATE },
            IndexLine { seq: 1, t_ns: 120_000_000, samples: 882, rate: 44_100 },
        ]
    );
    assert_eq!(lines[1].end_ns(), 140_000_000, "882 frames at 44.1 kHz are 20 ms");
    assert!(gaps(&lines).is_empty());
    assert_eq!(output_rate(&lines), RATE, "most of it is at 48 kHz");
    let mut out = Vec::new();
    let done = assemble(&tmp.0, &lines, RATE, 100_000_000, 1_000_000_000, &mut out).unwrap();
    assert_eq!(done.frames, 960 + 960, "the 44.1 kHz segment is 20 ms of 48 kHz frames");
    let left = |f: usize| i16::from_le_bytes([out[f * 4], out[f * 4 + 1]]);
    assert_eq!((left(959), left(960), left(1919)), (1000, 3000, 3000));
}

#[test]
fn resampling_keeps_the_duration_and_interpolates() {
    let ramp: Vec<i16> = (0..441).flat_map(|i| [i as i16 * 10, 0]).collect();
    let up = resample(&ramp, 44_100, RATE);
    assert_eq!(up.len() / 2, 480);
    assert_eq!(up[0], 0);
    // Output frame 240 is at source position 220.5: halfway between 2200 and 2210.
    assert_eq!(up[240 * 2], 2205);
    assert_eq!(resample(&ramp, RATE, RATE), ramp);
}

/// Review of #1057: a lost segment file is a gap in the assembly, never a failed transcode.
#[test]
fn a_missing_segment_is_a_gap() {
    let tmp = Tmp::new();
    let mut w = Writer::create(&tmp.0, 0, RATE).unwrap();
    w.push(0, RATE, &tone(480, 1000), false).unwrap();
    w.push(SEGMENT_NS, RATE, &tone(480, 2000), false).unwrap();
    w.finish().unwrap();
    let lines = read_index(&tmp.0).unwrap();
    assert_eq!(lines.len(), 2);
    std::fs::remove_file(tmp.0.join(DIR).join(segment_file(0))).unwrap();
    let mut out = Vec::new();
    let done = assemble(&tmp.0, &lines, RATE, 0, 3 * SEGMENT_NS, &mut out).unwrap();
    assert_eq!(done.missing, vec![0]);
    let at = frames_at(SEGMENT_NS, RATE) as usize;
    assert_eq!(done.frames as usize, at + 480);
    assert!(out[..at * 4].iter().all(|&b| b == 0), "the lost segment is silence");
    assert_eq!(i16::from_le_bytes([out[at * 4], out[at * 4 + 1]]), 2000);
}

#[test]
fn an_index_line_without_a_rate_reads_as_the_default() {
    let line: IndexLine = serde_json::from_str("{\"seq\":3,\"t_ns\":7,\"samples\":9}").unwrap();
    assert_eq!(line, IndexLine { seq: 3, t_ns: 7, samples: 9, rate: DEFAULT_RATE });
}

/// Re-review of #1057: a segment wholly before the window or after it is never read, so it is
/// never reported missing.
#[test]
fn segments_outside_the_window_are_not_read() {
    let tmp = Tmp::new();
    let mut w = Writer::create(&tmp.0, 0, RATE).unwrap();
    for (i, v) in [(0u64, 1), (1, 2), (2, 3)] {
        w.push(i * SEGMENT_NS, RATE, &tone(480, v), false).unwrap();
    }
    w.finish().unwrap();
    let lines = read_index(&tmp.0).unwrap();
    std::fs::remove_file(tmp.0.join(DIR).join(segment_file(0))).unwrap();
    std::fs::remove_file(tmp.0.join(DIR).join(segment_file(2))).unwrap();
    let mut out = Vec::new();
    // From after the first segment ends to before the third starts.
    let done = assemble(&tmp.0, &lines, RATE, SEGMENT_NS / 2, 2 * SEGMENT_NS - 1_000_000, &mut out).unwrap();
    assert!(done.missing.is_empty(), "{done:?}");
    let at = frames_at(SEGMENT_NS / 2, RATE);
    assert_eq!(done.frames, at + 480, "silence to the second segment, then it; nothing for the third");
}

/// Re-review of #1057: only a segment that is gone is a gap; one that can't be read (here a
/// directory where its file should be) is an error, so the caller keeps the audio for a retry.
#[test]
fn a_segment_that_cannot_be_read_is_an_error_not_a_gap() {
    let tmp = Tmp::new();
    let mut w = Writer::create(&tmp.0, 0, RATE).unwrap();
    w.push(0, RATE, &tone(480, 1), false).unwrap();
    w.finish().unwrap();
    let lines = read_index(&tmp.0).unwrap();
    let seg = tmp.0.join(DIR).join(segment_file(0));
    std::fs::remove_file(&seg).unwrap();
    std::fs::create_dir(&seg).unwrap();
    let err = assemble(&tmp.0, &lines, RATE, 0, SEGMENT_NS, &mut Vec::new()).unwrap_err();
    assert!(err.to_string().starts_with("seg-000000.pcm: "), "{err}");
}
