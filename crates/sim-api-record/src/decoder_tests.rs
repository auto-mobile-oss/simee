//! The player's persistent decoder: what it feeds a codec and when (a fake codec), and the host's
//! ffmpeg kept running through a ring-saved H.264 recording and a WebM (a real one, or SKIP).

#![allow(clippy::unwrap_used)]

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sim_core::frame::Frame;
use sim_core::ivf::Fourcc;
use sim_recording::fmp4::{Fmp4Muxer, Sample, TIMESCALE};
use sim_recording::playback::{self, FrameIndex, FrameRef, GopCache, Loc, Plan};
use sim_recording::recording::{Video, VideoState};

use super::decoder::{Codec, FfmpegPipe, RecordingDecoder, VideoStream, pipe_args};
use super::read_tests::{FRAME_NS, OFFSET_NS, Rig, tag, video_fixture};

/// What the fake codec saw: each unit's sample number, and each stream it was started on anew.
#[derive(Default)]
struct Seen {
    fed: Vec<u8>,
    starts: Vec<VideoStream>,
}

/// Decodes a fixture access unit to a 1x1 frame whose red is its sample number; fails on sample
/// `fail_at`.
struct Fake {
    seen: Arc<Mutex<Seen>>,
    fail_at: Arc<Mutex<Option<u8>>>,
    started: Option<VideoStream>,
    shown: std::collections::VecDeque<Frame>,
}

impl Codec for Fake {
    fn start(&mut self, stream: VideoStream) -> Result<(), String> {
        if self.started != Some(stream) {
            self.seen.lock().unwrap().starts.push(stream);
            self.started = Some(stream);
        }
        Ok(())
    }

    fn send(&mut self, unit: &[u8], show: bool) -> Result<(), String> {
        assert!(self.started.is_some(), "decoding before start");
        let n = tag(unit);
        if *self.fail_at.lock().unwrap() == Some(n) {
            return Err(format!("sample {n} is broken"));
        }
        self.seen.lock().unwrap().fed.push(n);
        if show {
            self.shown.push_back(Frame { width: 1, height: 1, rgba: vec![n, 0, 0, 255] });
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Frame, String> {
        self.shown.pop_front().ok_or_else(|| "no picture was asked for".into())
    }

    fn stop(&mut self) {
        self.started = None;
        self.shown.clear();
    }
}

/// The pictures handed out (frame, counter), and the sample numbers the codec was fed.
type Decoded = (Vec<(usize, u8)>, Vec<u8>);

struct Opened {
    index: FrameIndex,
    decoder: RecordingDecoder,
    seen: Arc<Mutex<Seen>>,
    fail_at: Arc<Mutex<Option<u8>>>,
}

fn open_with(rig: &Rig, id: &str, codec: impl FnOnce(Arc<Mutex<Seen>>, Arc<Mutex<Option<u8>>>) -> Box<dyn Codec>) -> Opened {
    let (dir, manifest) = rig.rec.open(id).unwrap();
    let video = manifest.video.unwrap();
    let index = playback::read_index(&dir, &video).unwrap();
    let (seen, fail_at) = (Arc::default(), Arc::default());
    let decoder = RecordingDecoder::open(&dir, &video, codec(Arc::clone(&seen), Arc::clone(&fail_at))).unwrap();
    Opened { index, decoder, seen, fail_at }
}

fn open_fake(rig: &Rig, id: &str) -> Opened {
    open_with(rig, id, |seen, fail_at| Box::new(Fake { seen, fail_at, started: None, shown: Default::default() }))
}

impl Opened {
    /// Decodes `from..=to`, giving the sample numbers handed out and those the codec was fed.
    fn decode(&mut self, from: usize, to: usize, fresh: bool) -> Result<Decoded, String> {
        self.seen.lock().unwrap().fed.clear();
        let mut out = Vec::new();
        self.decoder.decode(&self.index, from, to, fresh, &mut |i, f| out.push((i, f.rgba[0])))?;
        Ok((out, std::mem::take(&mut self.seen.lock().unwrap().fed)))
    }
}

fn samples(range: std::ops::RangeInclusive<u8>) -> Vec<u8> {
    range.collect()
}

/// A ring save (#1049) keeps the GOP before its origin: with `tfdt_base_ns` 1.15 s after the
/// fixture's first sample (0.5 s), samples 0 to 6 predate the origin and sit at 0. The screen at
/// 0 is sample 6, decoded from the IDR before the origin.
#[test]
fn a_ring_save_decodes_the_screen_at_its_origin_from_the_idr_before_it() {
    let rig = Rig::new();
    let id = video_fixture(&rig, 0);
    rig.rec.store.update("pixel", &id, |m| m.video.as_mut().unwrap().tfdt_base_ns = 1_150_000_000).unwrap();
    let mut o = open_fake(&rig, &id);
    assert_eq!(&o.index.times()[..8], [0, 0, 0, 0, 0, 0, 0, 50_000_000], "tfdt - video.tfdt_base_ns, saturating");
    let at = o.index.frame_at(0).unwrap();
    assert_eq!(at, 6);
    let cache: GopCache<()> = GopCache::new(8);
    assert_eq!(cache.plan(&o.index, at), Plan::Decode { from: 0, to: 6, fresh: true });
    let (out, fed) = o.decode(0, 6, true).unwrap();
    assert_eq!(fed, samples(0..=6));
    assert_eq!(out.last(), Some(&(6, 6)), "the frame handed out last is the one asked for, by its counter");
    assert_eq!(o.seen.lock().unwrap().starts, [VideoStream { fourcc: Fourcc::H264, width: 96, height: 160, color: Default::default() }]);
}

#[test]
fn a_step_carries_on_and_a_seek_into_another_gop_starts_at_its_keyframe() {
    let rig = Rig::new();
    let id = video_fixture(&rig, 400_000_000);
    let mut o = open_fake(&rig, &id);
    assert_eq!(o.index.times()[3], OFFSET_NS + 3 * FRAME_NS);
    assert_eq!(o.decode(0, 3, true).unwrap().1, samples(0..=3));
    let (out, fed) = o.decode(4, 4, false).unwrap();
    assert_eq!((out, fed), (vec![(4, 4)], vec![4]), "a step forward decodes one frame");
    // Sample 25 is in the third segment's first GOP (IDR 20): the decoder reads that segment.
    let (out, fed) = o.decode(20, 25, true).unwrap();
    assert_eq!(fed, samples(20..=25));
    assert_eq!(out.last(), Some(&(25, 25)));
    assert_eq!(o.seen.lock().unwrap().starts.len(), 1, "one stream: the codec never started over");
}

#[test]
fn after_a_failure_the_next_call_starts_at_the_keyframe() {
    let rig = Rig::new();
    let id = video_fixture(&rig, 0);
    let mut o = open_fake(&rig, &id);
    *o.fail_at.lock().unwrap() = Some(5);
    assert_eq!(o.decode(0, 7, true).unwrap_err(), "sample 5 is broken");
    *o.fail_at.lock().unwrap() = None;
    // The player asks to carry on (its cache said so); the codec's state is gone, so it starts over.
    let (out, fed) = o.decode(6, 7, false).unwrap();
    assert_eq!(fed, samples(0..=7));
    assert_eq!(out, [(6, 6), (7, 7)], "only the frames asked for come back");
    assert_eq!(o.seen.lock().unwrap().starts.len(), 2, "the stream started over after the failure");
}

/// A seek deep into a long GOP decodes every frame from its keyframe but hands out only the
/// frame asked for and the eight before it: the rest are dropped before they are converted.
#[test]
fn a_long_seek_hands_out_the_frame_and_the_eight_before_it() {
    let rig = Rig::new();
    let id = video_fixture(&rig, 0);
    // One GOP of 20: a keyframe at 40 and none after (the fixture's 50 made a P frame).
    let mut o = open_fake(&rig, &id);
    let mut frames: Vec<FrameRef> = (0..o.index.len()).map(|i| *o.index.get(i).unwrap()).collect();
    frames[50].keyframe = false;
    o.index = FrameIndex::new(frames);
    assert_eq!(o.index.gop(59), 40..60);
    let (out, fed) = o.decode(40, 57, true).unwrap();
    assert_eq!(fed, samples(40..=57), "every unit from the keyframe is decoded");
    assert_eq!(out, (49..=57).map(|i| (i, i as u8)).collect::<Vec<_>>());
    // Carrying on drops nothing.
    assert_eq!(o.decode(58, 59, false).unwrap(), (vec![(58, 58), (59, 59)], vec![58, 59]));
}

/// A take still writing seals segments after the player opened it: one the decoder hasn't seen
/// is looked up in `index.jsonl` again.
#[test]
fn a_segment_sealed_after_opening_is_read() {
    let rig = Rig::new();
    let id = video_fixture(&rig, 0);
    let index_file = rig.dir_of(&id).join("video/index.jsonl");
    let full = std::fs::read_to_string(&index_file).unwrap();
    let first: String = full.lines().take(1).map(|l| format!("{l}\n")).collect();
    std::fs::write(&index_file, &first).unwrap();
    let mut o = open_fake(&rig, &id);
    assert_eq!(o.index.len(), 20);
    std::fs::write(&index_file, &full).unwrap();
    let (dir, manifest) = rig.rec.open(&id).unwrap();
    o.index = playback::read_index(&dir, manifest.video.as_ref().unwrap()).unwrap();
    assert_eq!(o.index.len(), 60);
    assert_eq!(o.decode(50, 52, true).unwrap().1, samples(50..=52));
}

#[test]
fn an_index_that_isnt_this_videos_is_refused() {
    let rig = Rig::new();
    let id = video_fixture(&rig, 0);
    let mut o = open_fake(&rig, &id);
    o.index = FrameIndex::new(vec![FrameRef { t_ns: 0, keyframe: true, loc: Loc::Webm { pts_ns: 0 } }]);
    assert!(o.decode(0, 0, true).unwrap_err().contains("doesn't match"));
    o.index = FrameIndex::new(vec![FrameRef { t_ns: 0, keyframe: true, loc: Loc::Segment { seq: 9, sample: 0 } }]);
    assert!(o.decode(0, 0, true).unwrap_err().contains("segment 9 isn't in video/index.jsonl"));
}

/// An EBML element with a minimal-width size.
fn el(id: u32, payload: &[u8]) -> Vec<u8> {
    let b = id.to_be_bytes();
    let mut out = b[b.iter().take_while(|&&x| x == 0).count()..].to_vec();
    let n = payload.len() as u64;
    let mut width = 1;
    while n >= (1u64 << (7 * width)) - 1 {
        width += 1;
    }
    out.extend_from_slice(&(n | 1 << (7 * width)).to_be_bytes()[8 - width..]);
    out.extend_from_slice(payload);
    out
}

fn uint(id: u32, v: u64) -> Vec<u8> {
    let b = v.to_be_bytes();
    el(id, &b[b.iter().take_while(|&&x| x == 0).count().min(7)..])
}

/// The WebM a transcode makes of `video_fixture`: its 60 frames at `n * 100 ms`, a keyframe every
/// 10, each block's payload a unit whose `tag` is `100 + n` (so a picture says which file it is from).
fn transcoded_webm() -> Vec<u8> {
    let track =
        el(0xAE, &[uint(0xD7, 1), uint(0x83, 1), el(0x86, b"V_VP9"), el(0xE0, &[uint(0xB0, 96), uint(0xBA, 160)].concat())].concat());
    let mut cluster = vec![uint(0xE7, 0)];
    for n in 0..60u8 {
        let mut b = vec![0x81];
        b.extend_from_slice(&(i16::from(n) * 100).to_be_bytes());
        b.push(if n % 10 == 0 { 0x80 } else { 0 });
        b.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9a, 100 + n, 0x80]);
        cluster.push(el(0xA3, &b));
    }
    let seg = [el(0x1549_A966, &uint(0x2A_D7B1, 1_000_000)), el(0x1654_AE6B, &track), el(0x1F43_B675, &cluster.concat())].concat();
    [el(0x1A45_DFA3, &[uint(0x4286, 1), el(0x4282, b"webm")].concat()), el(0x1853_8067, &seg)].concat()
}

/// The transcode commits mid-session: the manifest says `webm`, then `video/` goes. A seek into a
/// segment the decoder hasn't read finds it gone, reads the manifest again and decodes the WebM's
/// frame at each time asked for; a step after carries on in the WebM.
#[test]
fn a_transcode_committed_mid_session_plays_on_from_the_webm() {
    let rig = Rig::new();
    let id = video_fixture(&rig, 0);
    let mut o = open_fake(&rig, &id);
    assert_eq!(o.decode(0, 3, true).unwrap().1, samples(0..=3));
    let dir = rig.dir_of(&id);
    std::fs::write(dir.join("video.webm"), transcoded_webm()).unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            let v = m.video.as_mut().unwrap();
            (v.state, v.codec, v.file) = (VideoState::Webm, "vp9".into(), Some("video.webm".into()));
        })
        .unwrap();
    std::fs::remove_dir_all(dir.join("video")).unwrap();
    // The player's index is still the segments': frame 25 is in the second segment.
    assert!(matches!(o.index.get(25).unwrap().loc, Loc::Segment { seq: 1, .. }));
    let (out, fed) = o.decode(20, 25, true).unwrap();
    assert_eq!(fed, samples(120..=125), "decoded from the WebM's keyframe at that time");
    assert_eq!(out, (20..=25).map(|i| (i, 100 + i as u8)).collect::<Vec<_>>(), "each frame is the WebM's at its time");
    assert_eq!(
        o.seen.lock().unwrap().starts.last(),
        Some(&VideoStream { fourcc: Fourcc::Vp9, width: 96, height: 160, color: Default::default() })
    );
    assert_eq!(o.decode(26, 26, false).unwrap(), (vec![(26, 126)], vec![126]), "a step forward carries on");
    // The first segment, read before the switch, comes from the WebM now too.
    assert_eq!(o.decode(0, 2, true).unwrap(), ((0..=2).map(|i| (i, 100 + i as u8)).collect(), samples(100..=102)));
}

#[test]
fn ffmpeg_reads_ivf_without_probing_frames_and_writes_every_picture() {
    let args = pipe_args("6.1.1", Default::default()).join(" ");
    assert!(args.contains("-probesize 32 -analyzeduration 0 -fpsprobesize 0 -flags low_delay"), "{args}");
    assert!(
        args.contains("-copyts -f ivf -i pipe:0 -an -vf select='mod(pts,2)',scale=in_color_matrix=bt709:in_range=tv:"),
        "a unit's time says whether its picture is kept: {args}"
    );
    assert!(args.contains("-fps_mode passthrough") && args.ends_with("-threads 1 -f rawvideo -pix_fmt rgba pipe:1"), "{args}");
    assert!(pipe_args("4.4.2", Default::default()).join(" ").contains("-vsync 0"));
}

#[test]
fn a_missing_ffmpeg_says_what_to_install() {
    let missing = || sim_core::ffmpeg::Status::Missing { why: "ffmpeg isn't installed".into() };
    let mut pipe = FfmpegPipe::with(missing, Duration::from_secs(1), Duration::from_secs(1));
    let err = pipe.start(VideoStream { fourcc: Fourcc::Vp9, width: 8, height: 8, color: Default::default() }).unwrap_err();
    assert!(err.starts_with("unsupported: playback needs ffmpeg and ffmpeg isn't installed") && err.contains("install ffmpeg"), "{err}");
}

// ---------------------------------------------------------------------------------------------
// The host's ffmpeg, kept running.

/// Frames of the clips, ten to a second: frame `n` is a flat gray of `n * 8`, its own counter.
const W: u32 = 64;
const H: u32 = 48;
const N: u32 = 30;

/// The host's ffmpeg, and whether it has `encoder`. Without them the test prints SKIP and passes,
/// unless `SIMEE_REQUIRE_FFMPEG` is set (CI's `linux` job installs ffmpeg and sets it).
pub(super) fn ffmpeg_with(encoder: &str) -> Option<std::path::PathBuf> {
    let found = sim_core::ffmpeg::status().require().map(|r| r.path.clone()).and_then(|path| {
        let list = Command::new(&path).args(["-hide_banner", "-encoders"]).output().map_err(|e| e.to_string())?;
        let has = String::from_utf8_lossy(&list.stdout).split_whitespace().any(|w| w == encoder);
        if has { Ok(path) } else { Err(format!("ffmpeg has no {encoder} encoder")) }
    });
    match found {
        Ok(path) => Some(path),
        Err(why) => {
            assert!(std::env::var_os("SIMEE_REQUIRE_FFMPEG").is_none(), "SIMEE_REQUIRE_FFMPEG is set but ffmpeg isn't usable: {why}");
            eprintln!("SKIP: {why}");
            None
        }
    }
}

/// `N` frames of gray counters encoded by `ffmpeg` with `args`, written to `out`.
fn encode(ffmpeg: &Path, args: &[&str], out: &Path) {
    let mut child = Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{W}x{H}"), "-r", "10", "-i", "pipe:0"])
        .args(args)
        .arg(out)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for n in 0..N {
        stdin.write_all(&[(n * 8) as u8, (n * 8) as u8, (n * 8) as u8, 255].repeat((W * H) as usize)).unwrap();
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

/// The counter a decoded picture shows, from its center pixel.
fn counter(f: &Frame) -> usize {
    assert_eq!((f.width, f.height, f.rgba.len()), (W, H, (W * H * 4) as usize));
    let at = ((H / 2 * W + W / 2) * 4) as usize;
    (usize::from(f.rgba[at]) + 4) / 8
}

/// Plays a scripted run of seeks and steps the way the player does (its GOP cache's plan, then
/// the decoder) and checks that each frame handed out shows its own counter.
fn play(index: &FrameIndex, decoder: &mut RecordingDecoder, script: &[usize], counter_of: impl Fn(usize) -> usize) {
    let mut cache: GopCache<usize> = GopCache::new(64);
    for &target in script {
        let shown = match cache.plan(index, target) {
            Plan::Copy(i) => *cache.get(i).unwrap(),
            Plan::Decode { from, to, fresh } => {
                let mut last = None;
                decoder
                    .decode(index, from, to, fresh, &mut |i, f| {
                        let n = counter(&f);
                        assert_eq!(n, counter_of(i), "frame {i}");
                        cache.put(index, i, n);
                        last = Some(n);
                    })
                    .unwrap();
                last.unwrap()
            }
        };
        assert_eq!(shown, counter_of(target), "frame {target}");
    }
}

/// A ring-saved H.264 recording (its first three frames predate the origin) through ffmpeg kept
/// running: the screen at each time is that time's frame, by its counter.
#[test]
fn the_ffmpeg_pipe_plays_a_ring_saved_h264_recording() {
    let Some(ffmpeg) = ffmpeg_with("libx264") else { return };
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let stream_file = rig.root.join("clip.h264");
    encode(
        &ffmpeg,
        &["-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "10", "-bf", "0", "-crf", "10", "-x264-params", "aud=1", "-f", "h264"],
        &stream_file,
    );
    let stream = std::fs::read(&stream_file).unwrap();
    // Access units start at an access unit delimiter (NAL type 9).
    let starts: Vec<usize> = (0..stream.len() - 4).filter(|&i| stream[i..i + 4] == [0, 0, 0, 1] && stream[i + 4] & 0x1f == 9).collect();
    let aus: Vec<&[u8]> = starts.iter().zip(starts.iter().skip(1).chain([&stream.len()])).map(|(&a, &b)| &stream[a..b]).collect();
    assert_eq!(aus.len(), N as usize);
    let nal_types = |au: &[u8]| -> Vec<(u8, usize)> {
        (0..au.len() - 3).filter(|&i| au[i..i + 3] == [0, 0, 1]).map(|i| (au[i + 3] & 0x1f, i + 3)).collect()
    };
    let nal = |au: &[u8], t: u8| -> Vec<u8> {
        let all = nal_types(au);
        let at = all.iter().position(|(k, _)| *k == t).unwrap();
        let end = all.get(at + 1).map_or(au.len(), |(_, s)| s - 3);
        au[all[at].1..end].strip_suffix(&[0]).unwrap_or(&au[all[at].1..end]).to_vec()
    };
    let (sps, pps) = (nal(aus[0], 7), nal(aus[0], 8));
    let video = dir.join("video");
    std::fs::create_dir_all(&video).unwrap();
    let mut mux = Fmp4Muxer::new(W as u16, H as u16, TIMESCALE);
    std::fs::write(video.join("init.mp4"), mux.init(&sps, &pps).unwrap()).unwrap();
    // The ring's epoch: frame `n` is at `n * 100 ms` on it, and the origin is 250 ms in.
    let base_ns = 250_000_000;
    let samples: Vec<Sample<'_>> =
        aus.iter().enumerate().map(|(n, au)| Sample { annexb: au, pts_ns: n as u64 * FRAME_NS, keyframe: n % 10 == 0 }).collect();
    std::fs::write(video.join("seg-000001.m4s"), mux.segment(&samples, 1).unwrap().media).unwrap();
    std::fs::write(video.join("index.jsonl"), "{\"seq\":1,\"t_ns\":0}\n").unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.video = Some(Video {
                state: VideoState::Segments,
                codec: "h264".into(),
                width: W,
                height: H,
                tfdt_base_ns: base_ns,
                ..Default::default()
            });
        })
        .unwrap();
    let mut o = open_with(&rig, &id, |_, _| Box::new(FfmpegPipe::default()));
    assert_eq!(&o.index.times()[..4], [0, 0, 0, 50_000_000]);
    assert_eq!(o.index.frame_at(0), Some(2), "the screen at the origin is the last frame before it");
    let at = |t_ns: u64| o.index.frame_at(t_ns).unwrap();
    let script = [at(0), at(1), at(50_000_000), 4, 5, 6, 3, at(2_000_000_000), 22, 23, 11, 12, 29, 0, 28];
    play(&o.index, &mut o.decoder, &script, |i| i);
}

/// A WebM (VP9) through ffmpeg kept running: its frames are at `pts + video.offset_ns` on the
/// recording clock, and each time shows its own frame.
#[test]
fn the_ffmpeg_pipe_plays_a_webm_moved_by_its_offset() {
    let Some(ffmpeg) = ffmpeg_with("libvpx-vp9") else { return };
    let rig = Rig::new();
    let (id, dir) = rig.make();
    encode(&ffmpeg, &["-c:v", "libvpx-vp9", "-g", "10", "-crf", "12", "-b:v", "0", "-pix_fmt", "yuv420p"], &dir.join("video.webm"));
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.video = Some(Video {
                state: VideoState::Webm,
                codec: "vp9".into(),
                file: Some("video.webm".into()),
                width: W,
                height: H,
                offset_ns: OFFSET_NS,
                ..Default::default()
            });
        })
        .unwrap();
    let mut o = open_with(&rig, &id, |_, _| Box::new(FfmpegPipe::default()));
    assert_eq!(o.index.len(), N as usize);
    assert_eq!(o.index.times()[0], OFFSET_NS, "the first frame is at the offset");
    assert_eq!(o.index.times()[7], OFFSET_NS + 700_000_000);
    let at = |t_ns: u64| o.index.frame_at(t_ns).unwrap();
    assert_eq!(at(OFFSET_NS + 1_250_000_000), 12);
    let script = [0, 1, 2, at(OFFSET_NS + 1_250_000_000), 13, 9, 25, 26, 27, 4, 29];
    play(&o.index, &mut o.decoder, &script, |i| i);
}
