//! `recording_export` format `mp4` against segments simee's own muxer wrote (the video of a real
//! device, a WebM and sound are checked with ffmpeg on a device; docs/development.md).
#![allow(clippy::unwrap_used)]

use std::path::Path;

use serde_json::{Value, json};
use sim_core::ffmpeg;
use sim_recording::fmp4::{Fmp4Muxer, Sample};
use sim_recording::recording::{Video, VideoState};

use super::export_webm::TEST_FFMPEG;
use super::read_tests::Rig;

const SPS: [u8; 8] = [0x67, 0x42, 0xc0, 0x1f, 0xda, 0x02, 0x80, 0xf6];
const PPS: [u8; 4] = [0x68, 0xce, 0x3c, 0x80];
const MS: u64 = 1_000_000;

/// A frame whose picture is `n` repeated, so its bytes can be found in the file.
fn unit(n: u8, key: bool) -> Vec<u8> {
    let mut u = Vec::new();
    if key {
        for set in [&SPS[..], &PPS[..]] {
            u.extend_from_slice(&[0, 0, 0, 1]);
            u.extend_from_slice(set);
        }
    }
    u.extend_from_slice(&[0, 0, 0, 1, if key { 0x65 } else { 0x41 }]);
    u.extend_from_slice(&[n; 9]);
    u
}

/// The frame's bytes in an MP4: its picture behind a 4-byte length.
fn stored(n: u8, key: bool) -> Vec<u8> {
    [&[0, 0, 0, 10, if key { 0x65 } else { 0x41 }][..], &[n; 9]].concat()
}

/// A recording of 3 segments of 2 s, 4 frames each 500 ms apart, a keyframe every second, the first
/// frame 100 ms in and the last held until the span's end at 7 s. The ring's clock is `base` ahead.
fn recording(rig: &Rig, base: u64) -> String {
    let (id, dir) = rig.make();
    let video = dir.join("video");
    std::fs::create_dir_all(&video).unwrap();
    let mut mux = Fmp4Muxer::new(1280, 720, 90_000);
    std::fs::write(video.join("init.mp4"), mux.init(&SPS, &PPS).unwrap()).unwrap();
    let mut index = String::new();
    for seq in 0..3u8 {
        let units: Vec<Vec<u8>> = (0..4).map(|i| unit(seq * 4 + i + 1, i % 2 == 0)).collect();
        let at = |i: usize| base + (100 + u64::from(seq) * 2_000 + i as u64 * 500) * MS;
        let samples: Vec<Sample<'_>> =
            units.iter().enumerate().map(|(i, u)| Sample { pts_ns: at(i), annexb: u, keyframe: i % 2 == 0 }).collect();
        std::fs::write(video.join(format!("seg-{seq:06}.m4s")), mux.segment(&samples, u32::from(seq) + 1).unwrap().media).unwrap();
        index.push_str(&format!("{{\"seq\":{seq}}}\n"));
    }
    std::fs::write(video.join("index.jsonl"), index).unwrap();
    rig.rec
        .store
        .update("pixel", &id, |m| {
            m.span.t1_ns = 7_000 * MS;
            m.video = Some(Video {
                state: VideoState::Segments,
                codec: "h264".into(),
                offset_ns: 100 * MS,
                tfdt_base_ns: base,
                ..Default::default()
            });
        })
        .unwrap();
    id
}

fn export(rig: &Rig, id: &str, out: &Path, extra: Value) -> Result<Value, String> {
    // Copying needs no ffmpeg.
    TEST_FFMPEG.with(|f| *f.borrow_mut() = Some(ffmpeg::Status::Missing { why: "none here".into() }));
    let mut p = json!({"id": id, "format": "mp4", "path": out.to_str().unwrap()});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    rig.call("recording_export", p)
}

/// The sample data of the file: what follows `mdat`'s header, which is the last box.
fn media(file: &[u8]) -> Vec<u8> {
    let at = file.windows(4).rposition(|w| w == b"mdat").unwrap();
    file[at + 4..].to_vec()
}

#[test]
fn segments_are_copied_into_one_file_without_ffmpeg() {
    for base in [0, 90_000 * MS] {
        let rig = Rig::new();
        let id = recording(&rig, base);
        let path = rig.root.join("all.mp4");
        let r = export(&rig, &id, &path, json!({})).unwrap();
        let frames: Vec<u8> = (1..=12).flat_map(|n| stored(n, n % 2 == 1)).collect();
        let file = std::fs::read(&path).unwrap();
        assert_eq!(media(&file), frames);
        assert_eq!(&file[4..8], b"ftyp");
        assert_eq!(r["bytes"].as_u64(), Some(file.len() as u64));
        assert_eq!((r["copied"].as_bool(), r["audio"].as_bool(), r["redacted"].as_bool()), (Some(true), Some(false), Some(false)));
        // From the first frame to the end of the recording: the last frame is held.
        assert_eq!((r["start_ns"].as_u64(), r["duration_ns"].as_u64()), (Some(100 * MS), Some(6_900 * MS)), "{r}");
        assert!(r["warnings"][0].as_str().unwrap().starts_with("video_unredacted"), "{r}");
        let left: Vec<String> = std::fs::read_dir(&*rig.root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert!(left.iter().all(|n| n == "recordings" || n == "all.mp4"), "nothing left behind: {left:?}");
    }
}

#[test]
fn a_ring_save_with_a_rebuilt_manifest_has_its_frames() {
    let rig = Rig::new();
    let id = recording(&rig, 650_000 * MS);
    let dir = rig.rec.store.dir("pixel", &id).unwrap();
    let list: String = (0..3u64).map(|seq| format!("{{\"seq\":{seq},\"t_ns\":{}}}\n", (100 + seq * 2_000) * MS)).collect();
    std::fs::write(dir.join("video/index.jsonl"), list).unwrap();
    // What the rebuilt manifest doesn't know.
    rig.rec.store.update("pixel", &id, |m| m.video.as_mut().unwrap().tfdt_base_ns = 0).unwrap();
    let path = rig.root.join("save.mp4");
    let r = export(&rig, &id, &path, json!({})).unwrap();
    assert_eq!((r["start_ns"].as_u64(), r["duration_ns"].as_u64()), (Some(100 * MS), Some(6_900 * MS)), "{r}");
    let frames: Vec<u8> = (1..=12).flat_map(|n| stored(n, n % 2 == 1)).collect();
    assert_eq!(media(&std::fs::read(&path).unwrap()), frames);
}

#[test]
fn a_range_starts_at_the_keyframe_before_it_and_ends_where_asked() {
    let rig = Rig::new();
    let id = recording(&rig, 0);
    let path = rig.root.join("part.mp4");
    // 2.7 s is inside the second segment, after its first keyframe (2.1 s); 4.2 s is after the third's.
    let r = export(&rig, &id, &path, json!({"range": {"from_ns": 2_700 * MS, "to_ns": 4_200 * MS}})).unwrap();
    assert_eq!((r["start_ns"].as_u64(), r["duration_ns"].as_u64()), (Some(2_100 * MS), Some(2_100 * MS)), "{r}");
    let frames: Vec<u8> = (5..=9).flat_map(|n| stored(n, n % 2 == 1)).collect();
    assert_eq!(media(&std::fs::read(&path).unwrap()), frames);

    let late = export(&rig, &id, &path, json!({"range": {"from_ns": 8_000 * MS}})).unwrap_err();
    assert!(late.contains("after the video's end"), "{late}");
    let early = export(&rig, &id, &path, json!({"range": {"from_ns": 0, "to_ns": 50 * MS}})).unwrap_err();
    assert!(early.contains("no frame"), "{early}");
}

#[test]
fn what_needs_ffmpeg_says_so_and_leaves_nothing() {
    let rig = Rig::new();
    let id = recording(&rig, 0);
    let path = rig.root.join("out.mp4");
    let index = rig.rec.store.dir("pixel", &id).unwrap().join("video/index.jsonl");
    std::fs::write(&index, "{\"seq\":0}\n{\"seq\":1,\"init\":\"init-1.mp4\"}\n").unwrap();
    let sizes = export(&rig, &id, &path, json!({})).unwrap_err();
    assert!(sizes.starts_with("unsupported") && sizes.contains("changed size") && sizes.contains("none here"), "{sizes}");
    std::fs::remove_file(&index).unwrap();
    let none = export(&rig, &id, &path, json!({})).unwrap_err();
    assert!(none.contains("no video file (video state: segments)"), "{none}");
    let left: Vec<String> = std::fs::read_dir(&*rig.root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(left, ["recordings"]);
}
