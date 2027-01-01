#![allow(clippy::unwrap_used)]

use super::*;
use crate::corpus_tests::{Entry, corpus};
use crate::decoder_tests::ffmpeg_with;
use crate::read_tests::Rig;

/// A copy of recording `e` under another id, its manifest changed by `edit`.
fn copy(rig: &Rig, e: &Entry, id: &str, edit: impl Fn(&mut Value)) -> String {
    fn all(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for f in std::fs::read_dir(from).unwrap().flatten() {
            let to = to.join(f.file_name());
            if f.path().is_dir() { all(&f.path(), &to) } else { std::fs::copy(f.path(), to).map(|_| ()).unwrap() }
        }
    }
    let to = e.dir.with_file_name(id);
    all(&e.dir, &to);
    let mut m: Value = serde_json::from_slice(&std::fs::read(to.join("manifest.json")).unwrap()).unwrap();
    m["id"] = json!(id);
    edit(&mut m);
    std::fs::write(to.join("manifest.json"), serde_json::to_vec(&m).unwrap()).unwrap();
    assert!(rig.rec.read(id).is_ok());
    id.to_owned()
}

fn motion(rig: &Rig, before: &str, after: &str, more: Value) -> Result<Value, String> {
    let mut p = json!({"before": before, "after": after});
    p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    rig.call("recording_motion", p)
}

#[test]
fn a_recording_moves_like_its_copy() {
    if ffmpeg_with("libx264").is_none() {
        return;
    }
    let (rig, all) = corpus();
    let e = all.iter().find(|e| e.name == "segments").unwrap();
    let id = copy(&rig, e, "rec-copy", |_| ());
    let r = motion(&rig, &e.m.id, &id, json!({"tolerance_pt": 1, "tolerance_ms": 0})).unwrap();
    assert_eq!((&r["same"], &r["tolerance"]), (&json!(true), &json!({"points": 1.0, "ms": 0})), "{r}");
    assert!(!r["steps"].as_array().unwrap().is_empty() && r.get("diverged_step").is_none() && r.get("frames").is_none());
}

#[test]
fn what_cannot_be_compared_says_why() {
    let (rig, all) = corpus();
    let e = all.iter().find(|e| e.name == "segments").unwrap();
    let id = copy(&rig, e, "rec-bare", |m| drop(m["device"].as_object_mut().unwrap().remove("screen")));
    for (more, why) in [(json!({"tolerance_pt": 0}), "tolerance_pt"), (json!({"tolerance_ms": 9000}), "tolerance_ms")] {
        assert!(motion(&rig, &e.m.id, &id, more).unwrap_err().contains(why));
    }
    assert!(motion(&rig, &id, &id, json!({})).unwrap_err().contains("same recording"));
    assert!(motion(&rig, &id, &id, json!({"after": "none"})).is_err());
    let err = motion(&rig, &id, &e.m.id, json!({})).unwrap_err();
    assert!(err.starts_with("rec-bare: ") && err.contains("how large its screen is"), "{err}");
    let fold = all.iter().find(|e| e.name == "fold-duo-segments").unwrap();
    let err = motion(&rig, &e.m.id, &fold.m.id, json!({})).unwrap_err();
    assert!(err.contains("unsupported"), "{err}");
}
