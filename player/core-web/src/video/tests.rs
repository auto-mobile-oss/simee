#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;

fn recording(video: Value) -> Recording {
    let m = json!({
        "schema_version": 1, "id": "rec-1", "simee_version": "0.7.1", "device": {"id": "d"}, "state": "complete",
        "origin": {"kind": "manual"}, "span": {"t0_ns": 0, "t1_ns": 5},
        "clock": {"base": "host-monotonic", "source": "x", "origin_mono_ns": 0, "origin_unix_ns": 0},
        "video": video,
    });
    Recording::new(&serde_json::to_vec(&m).unwrap()).unwrap()
}

#[test]
fn a_question_is_answered_or_says_what_it_needs() {
    let r = recording(json!({"state": "segments", "codec": "h264", "width": 10, "height": 10}));
    let mut v = Video::new(&r, None).unwrap();
    assert_eq!((v.form(), v.open()), ("segments", Ok(false)));
    assert_eq!(v.need(), r#"[{"file":"video/index.jsonl","start":0,"end":null}]"#);
    let list = b"{\"seq\":0,\"t_ns\":0}\n";
    v.feed("video/index.jsonl", 0, list, list.len() as u64).unwrap();
    assert_eq!((v.open(), v.need().as_str()), (Ok(true), "[]"));
    assert!(v.frame_at(0).is_empty() && v.need().contains("init.mp4") && v.need().contains("seg-000000.m4s"));
    let fault = v.feed("video/init.mp4", 0, b"no", 2).unwrap_err();
    assert_eq!((fault.kind, fault.file.as_deref()), ("format", Some("video/init.mp4")));
    assert_eq!((v.config(0), v.config(9), v.description(0), v.file(0)), (None, None, None, None));
    assert!(v.next(usize::MAX, usize::MAX).is_empty() && v.need() == "[]", "there is none");
    assert!(v.need_more().contains("index.jsonl"));
}

#[test]
fn the_sound_is_asked_for_like_the_video() {
    let r = recording(json!({"state": "segments", "codec": "h264", "width": 10, "height": 10}));
    assert!(Video::sound(&r).unwrap().is_none());
    let mut m = serde_json::to_value(r.manifest()).unwrap();
    m["audio"] = json!({"state": "segments", "codec": "pcm", "offset_ms": 55});
    let r = Recording::new(&serde_json::to_vec(&m).unwrap()).unwrap();
    let mut v = Video::sound(&r).unwrap().unwrap();
    assert_eq!((v.form(), v.open()), ("segments", Ok(false)));
    let list = b"{\"seq\":3,\"t_ns\":7,\"samples\":10,\"rate\":8000}\n";
    v.feed("audio/index.jsonl", 0, list, list.len() as u64).unwrap();
    assert_eq!((v.open(), v.frame_at(7)), (Ok(true), vec![0.0, 0.0, 7.0, 1.0, 0.0, 40.0, 0.0]));
    assert_eq!(v.file(0).as_deref(), Some("audio/seg-000003.pcm"));
    assert_eq!(v.config(0).unwrap(), r#"{"codec":"pcm-s16","sampleRate":8000,"channels":2,"delayNs":55000000}"#);
    assert!(v.next(0, 0).is_empty() && v.need() == "[]");
}

#[test]
fn a_recording_without_the_video_that_is_asked_for_says_so() {
    let kind = |r: &Recording, form| Video::new(r, form).map(|v| v.form()).map_err(|f| f.kind);
    let webm = recording(json!({"state": "webm", "codec": "vp9", "width": 10, "height": 10}));
    assert_eq!((kind(&webm, None), kind(&webm, Some("segments")), kind(&webm, Some("avi"))), (Ok("webm"), Ok("segments"), Err("missing")));
    assert_eq!(kind(&recording(Value::Null), None), Err("missing"));
}
