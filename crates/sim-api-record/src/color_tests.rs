//! Known colors from a screen to every reader (#6476): a card of flat and lined squares through this host's
//! encoder, the segments, both decoders, the MP4, the transcode and its WebM, and what ffmpeg makes of each file
//! with no help, as any other tool would read it. The same for a recording made on a Mac before its stream said
//! its colors (`testdata/unlabeled-mac`).
//!
//! The lines are one pixel wide. 4:2:0 keeps their brightness and gives both colors of a square one chroma
//! ([`lined`]), so what should come out is known for them too.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use sim_core::ffmpeg::{self, Report};
use sim_core::frame::Frame;
use sim_encode::offline::{Rate, RgbaEncoder};
use sim_recording::recording::{Video, VideoState};

use super::decoder::{FfmpegPipe, RecordingDecoder, host_codec};
use super::read_tests::Rig;
use super::segments::Segmenter;
use super::transcode::tests::{ffmpeg_or_skip, host_env};
use super::transcode::{Outcome, run_job};

type Rgb = [u8; 3];

const BLACK: Rgb = [0, 0, 0];
const WHITE: Rgb = [255, 255, 255];
const GREY: Rgb = [128, 128, 128];
const RED: Rgb = [255, 0, 0];
const GREEN: Rgb = [0, 255, 0];
const BLUE: Rgb = [0, 0, 255];
const CYAN: Rgb = [0, 255, 255];
const MAGENTA: Rgb = [255, 0, 255];
const YELLOW: Rgb = [255, 255, 0];

/// The card's squares, four to a row: a color, and for a lined one the color of every other column (`true`) or
/// row.
const CARD: [(Rgb, Option<(Rgb, bool)>); 16] = [
    (BLACK, None),
    (WHITE, None),
    (GREY, None),
    (RED, None),
    (GREEN, None),
    (BLUE, None),
    (CYAN, None),
    (MAGENTA, None),
    (YELLOW, None),
    (RED, Some((BLACK, true))),
    (GREEN, Some((BLACK, false))),
    (BLUE, Some((WHITE, true))),
    (RED, Some((WHITE, false))),
    (WHITE, Some((BLACK, true))),
    (MAGENTA, Some((GREY, false))),
    (GREY, Some((BLACK, true))),
];

/// How far a channel may be off: 8-bit limited range and the chroma's rounding take 2 or 3, and the encoders' own
/// loss the rest (most after three of them, in the MP4 made of a WebM). Reading BT.709 as BT.601 is off by 20 and more.
const TOLERANCE: u8 = 8;
/// The same for the lined squares: re-encoding loses some of a color that changes with every line (12 in the MP4 made
/// of a WebM, with Linux's ffmpeg). A wrong matrix shows in the flat squares, by 20 and more.
const LINED_TOLERANCE: u8 = 16;

/// Squares of this many pixels make a card below HD, and these one above it: a reader that guesses the matrix
/// does so by the size.
const SIDES: [usize; 2] = [64, 192];

fn color_at(n: usize, x: usize, y: usize) -> Rgb {
    match CARD[n] {
        (_, Some((other, true))) if x % 2 == 1 => other,
        (_, Some((other, false))) if y % 2 == 1 => other,
        (c, _) => c,
    }
}

fn card(side: usize) -> Vec<u8> {
    let w = side * 4;
    (0..w * w)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            let [r, g, b] = color_at(y / side * 4 + x / side, x, y);
            [r, g, b, 255]
        })
        .collect()
}

/// `c` as 4:2:0 gives it back in a square of `a` and `b`: its own brightness, and a chroma that is `share` of `b`'s
/// and the rest `a`'s (BT.709).
fn lined(c: Rgb, a: Rgb, b: Rgb, share: f64) -> Rgb {
    let yuv = |c: Rgb| {
        let [r, g, b] = c.map(f64::from);
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        (y, (b - y) / 1.8556, (r - y) / 1.5748)
    };
    let ((y, _, _), (_, u, v), (_, u2, v2)) = (yuv(c), yuv(a), yuv(b));
    let (u, v) = (u + (u2 - u) * share, v + (v2 - v) * share);
    let (r, b) = (y + 1.5748 * v, y + 1.8556 * u);
    [r, (y - 0.2126 * r - 0.0722 * b) / 0.7152, b].map(|c| c.round().clamp(0.0, 255.0) as u8)
}

/// What the encoders make of two lines' chroma: simee's I420 is the mean, VideoToolbox takes the even line's.
const SHARES: [f64; 2] = [0.5, 0.0];

/// What is wrong with `frame` as a card: each square's worst pixel in its middle half, if over the tolerance. A lined
/// square may be as either encoder leaves it, but all of it the same way.
fn off(frame: &Frame, side: usize) -> Vec<String> {
    assert_eq!((frame.width as usize, frame.height as usize), (side * 4, side * 4));
    let mut out = Vec::new();
    for (n, &(first, lines)) in CARD.iter().enumerate() {
        let (left, top) = (n % 4 * side, n / 4 * side);
        let worst = |share: f64| {
            (side / 4..side * 3 / 4)
                .flat_map(|dy| (side / 4..side * 3 / 4).map(move |dx| (left + dx, top + dy)))
                .map(|(x, y)| {
                    let sent = color_at(n, x, y);
                    let want = lines.map_or(sent, |(second, _)| lined(sent, first, second, share));
                    let at = (y * side * 4 + x) * 4;
                    let got = [frame.rgba[at], frame.rgba[at + 1], frame.rgba[at + 2]];
                    ((0..3).map(|i| got[i].abs_diff(want[i])).max().unwrap(), sent, want, got)
                })
                .max()
                .unwrap()
        };
        let worst = SHARES.map(worst).into_iter().min_by_key(|w| w.0).unwrap();
        if worst.0 > if lines.is_some() { LINED_TOLERANCE } else { TOLERANCE } {
            out.push(format!("square {n}, {:?}: wanted {:?}, got {:?}", worst.1, worst.2, worst.3));
        }
    }
    out
}

/// Every reading that is wrong, by what read it.
#[derive(Default)]
struct Wrong(Vec<String>);

impl Wrong {
    fn card(&mut self, what: &str, frame: &Frame, side: usize) {
        let off = off(frame, side);
        if !off.is_empty() {
            self.0.push(format!("{what}, {} px:\n    {}", side * 4, off.join("\n    ")));
        }
    }

    fn check(self) {
        assert!(self.0.is_empty(), "wrong colors:\n  {}", self.0.join("\n  "));
    }
}

const FRAMES: u32 = 6;
const FRAME_NS: u64 = 100_000_000;

/// A recording of the card on this host's encoder, as a take writes it: its id and directory. `None` in a build
/// with no encoder.
fn recorded(rig: &Rig, side: usize) -> Option<(String, PathBuf)> {
    if !sim_encode::offline::available() {
        eprintln!("SKIP: this build has no H.264 encoder");
        return None;
    }
    let (id, dir) = rig.make();
    let (size, pixels) = ((side as u32 * 4, side as u32 * 4), card(side));
    let mut encoder = RgbaEncoder::with_rate(size, 10, 3, Rate::Bitrate(40_000_000)).unwrap();
    let mut segmenter: Option<Segmenter> = None;
    for n in 0..FRAMES {
        let pts = Duration::from_nanos(u64::from(n) * FRAME_NS);
        for unit in encoder.encode(&pixels, size, pts, n % 3 == 0).unwrap() {
            let (t, unit) = (unit.pts.as_nanos() as u64, Arc::new(unit));
            let s = match &mut segmenter {
                Some(s) => s,
                None => segmenter.insert(Segmenter::create(&dir, &unit).unwrap().0),
            };
            s.push(unit, t).unwrap();
        }
    }
    segmenter.unwrap().seal(u64::from(FRAMES) * FRAME_NS).unwrap();
    finish(rig, &id, size);
    Some((id, dir))
}

fn finish(rig: &Rig, id: &str, (width, height): (u32, u32)) {
    rig.rec
        .store
        .update("pixel", id, |m| {
            m.span.t1_ns = u64::from(FRAMES) * FRAME_NS;
            m.video = Some(Video { state: VideoState::Segments, codec: "h264".into(), width, height, ..Default::default() });
        })
        .unwrap();
}

/// `file`'s third frame as ffmpeg shows it to someone who says nothing of colors.
fn plain_ffmpeg(report: &Report, file: &Path, side: usize) -> Frame {
    let out = Command::new(&report.path)
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-vf", "select=eq(n\\,2)", "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    Frame { width: side as u32 * 4, height: side as u32 * 4, rgba: out.stdout }
}

/// What ffprobe says of the video's colors: range, matrix, transfer, primaries.
fn probe(report: &Report, file: &Path) -> String {
    let probe = report.path.with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
    let out = Command::new(probe)
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=color_range,color_space,color_transfer,color_primaries"])
        .args(["-of", "default=nw=1:nk=1"])
        .arg(file)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What every file simee writes says.
const LABELS: &str = "tv bt709 iec61966-2-1 bt709";

/// The recording through simee's own readers: `recording_frame` and the player's decoders.
fn own_readers(rig: &Rig, id: &str, dir: &Path, side: usize, form: &str, wrong: &mut Wrong) {
    let png = rig.root.join("shot.png");
    rig.call("recording_frame", json!({"id": id, "t_ns": 2 * FRAME_NS, "path": png.to_str()})).unwrap();
    wrong.card(&format!("recording_frame of the {form}"), &sim_core::frame::decode_png(&fs::read(&png).unwrap()).unwrap(), side);
    let video = rig.rec.store.open("pixel", id).unwrap().manifest.video.unwrap();
    let index = sim_recording::playback::read_index(dir, &video).unwrap();
    for (name, codec) in [("the host's codec", host_codec()), ("the ffmpeg pipe", Box::new(FfmpegPipe::default()) as _)] {
        let mut last = None;
        RecordingDecoder::open(dir, &video, codec).unwrap().decode(&index, 0, 2, true, &mut |_, f| last = Some(f)).unwrap();
        wrong.card(&format!("{name} on the {form}"), &last.unwrap(), side);
    }
    #[cfg(target_os = "macos")]
    {
        let mut last = None;
        let codec = Box::new(VideoToolbox(None, Default::default()));
        RecordingDecoder::open(dir, &video, codec).unwrap().decode(&index, 0, 2, true, &mut |_, f| last = Some(f)).unwrap();
        wrong.card(&format!("VideoToolbox on the {form}"), &last.unwrap(), side);
    }
}

/// The desktop player's decoder.
#[cfg(target_os = "macos")]
struct VideoToolbox(Option<sim_encode::Decoder>, std::collections::VecDeque<Frame>);

#[cfg(target_os = "macos")]
impl super::decoder::Codec for VideoToolbox {
    fn start(&mut self, stream: super::decoder::VideoStream) -> Result<(), String> {
        self.0 = Some(match stream.fourcc {
            sim_core::ivf::Fourcc::H264 => sim_encode::Decoder::new(),
            _ => sim_encode::Decoder::vp9(stream.width, stream.height, stream.color).map_err(|e| e.to_string())?,
        });
        Ok(())
    }

    fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
        let picture = self.0.as_mut().unwrap().decode_picture(unit, show).map_err(|e| e.to_string())?;
        if let Some(p) = picture {
            let (width, height) = p.size();
            self.1.push_back(Frame { width, height, rgba: p.rgba().map_err(|e| e.to_string())? });
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Frame, String> {
        self.1.pop_front().ok_or_else(|| "no picture".into())
    }

    fn stop(&mut self) {}
}

/// A file simee wrote, as another tool reads it: its colors and its labels.
fn others(report: &Report, file: &Path, side: usize, what: &str, wrong: &mut Wrong) {
    wrong.card(&format!("plain ffmpeg on the {what}"), &plain_ffmpeg(report, file, side), side);
    let labels = probe(report, file);
    if labels != LABELS {
        wrong.0.push(format!("the {what} says `{labels}`, not `{LABELS}`"));
    }
}

/// The recording in `dir` through its segments, its MP4, the transcode, the WebM and the WebM's MP4.
fn everywhere(rig: &Rig, id: &str, dir: &Path, side: usize, report: &Report, wrong: &mut Wrong) {
    let export = |name: &str| {
        let out = rig.root.join(name);
        rig.call("recording_export", json!({"id": id, "format": "mp4", "path": out.to_str()})).unwrap();
        out
    };
    others(report, &export("segments.mp4"), side, "MP4", wrong);
    own_readers(rig, id, dir, side, "segments", wrong);
    assert_eq!(run_job(&rig.rec.store, &host_env(report), "pixel", id).unwrap(), Outcome::Committed);
    others(report, &dir.join("video.webm"), side, "WebM", wrong);
    others(report, &export("webm.mp4"), side, "MP4 of the WebM", wrong);
    own_readers(rig, id, dir, side, "WebM", wrong);
}

#[test]
fn known_colors_come_out_of_every_reader_as_they_went_in() {
    let Some(report) = ffmpeg_or_skip() else { return };
    let mut wrong = Wrong::default();
    for side in SIDES {
        let rig = Rig::new();
        let Some((id, dir)) = recorded(&rig, side) else { return };
        everywhere(&rig, &id, &dir, side, &report, &mut wrong);
    }
    wrong.check();
}

/// A recording a Mac made before its streams said their colors, as segments and as the WebM of that time.
#[test]
fn a_recording_from_before_the_labels_shows_its_colors() {
    let Some(report) = ffmpeg_or_skip() else { return };
    let mut wrong = Wrong::default();
    for side in SIDES {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/unlabeled-mac").join((side * 4).to_string());
        let size = (side as u32 * 4, side as u32 * 4);
        let rig = Rig::new();
        let (id, dir) = rig.make();
        fs::create_dir_all(dir.join("video")).unwrap();
        for file in ["index.jsonl", "init.mp4", "seg-000000.m4s"] {
            fs::copy(from.join(file), dir.join("video").join(file)).unwrap();
        }
        finish(&rig, &id, size);
        everywhere(&rig, &id, &dir, side, &report, &mut wrong);

        fs::copy(from.join("video.webm"), dir.join("video.webm")).unwrap();
        own_readers(&rig, &id, &dir, side, "old WebM", &mut wrong);
        for range in [serde_json::Value::Null, json!({"from_ns": 0, "to_ns": 4 * FRAME_NS})] {
            let out = rig.root.join("old.webm");
            let call = json!({"id": id, "format": "webm", "path": out.to_str(), "range": range, "replace": true});
            rig.call("recording_export", call).unwrap();
            wrong.card(&format!("plain ffmpeg on the old WebM's export, range {range}"), &plain_ffmpeg(&report, &out, side), side);
        }
    }
    wrong.check();
}

/// Writes the card's recording to `SIMEE_COLOR_FIXTURE`: how `testdata/unlabeled-mac` was made, at bcd7c996f.
#[test]
#[ignore = "writes a fixture"]
fn write_the_fixture() {
    let Some(to) = std::env::var_os("SIMEE_COLOR_FIXTURE").map(PathBuf::from) else { return };
    let Some(report) = ffmpeg::status().require().ok().cloned() else { return };
    for side in SIDES {
        let (rig, to) = (Rig::new(), to.join(format!("{}", side * 4)));
        let (id, dir) = recorded(&rig, side).unwrap();
        fs::create_dir_all(&to).unwrap();
        for f in fs::read_dir(dir.join("video")).unwrap().map(|f| f.unwrap().path()) {
            fs::copy(&f, to.join(f.file_name().unwrap())).unwrap();
        }
        assert_eq!(run_job(&rig.rec.store, &host_env(&report), "pixel", &id).unwrap(), Outcome::Committed);
        fs::copy(dir.join("video.webm"), to.join("video.webm")).unwrap();
    }
}
