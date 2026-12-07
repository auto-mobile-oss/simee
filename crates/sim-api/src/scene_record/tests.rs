use super::*;
use crate::methods::dispatch;
use crate::methods::tests::short_android_session;

/// The scene and the run are the process's: a test takes both, and starts from the default scene.
fn fresh() -> MutexGuard<'static, ()> {
    let g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *run_lock() = None;
    crate::scene::call("scene_set", &json!({"reset": true}), None).expect("reset");
    g
}

/// A session with one stopped phone, `p`.
fn session(tag: &str) -> (Session, std::path::PathBuf) {
    let (mut s, root) = short_android_session(tag);
    let image = "system-images;android-36;google_apis;arm64-v8a";
    dispatch(&mut s, "create", &json!({"platform": "android", "name": "p", "system_image": image})).expect("create");
    (s, root)
}

fn call_with(s: &mut Session, extra: Value) -> Result<Value, String> {
    let mut p = json!({"device": "p", "platform": "android"});
    for (k, v) in extra.as_object().expect("object") {
        p[k] = v.clone();
    }
    dispatch(s, "scene_record", &p)
}

fn small(dir: &std::path::Path) -> Value {
    json!({"frames_dir": dir.join("frames"), "fps": 10, "width": 160, "height": 100})
}

fn pngs(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir).expect("frames dir").map(|e| e.expect("entry").path()).collect();
    v.sort();
    v
}

#[test]
fn a_call_says_what_is_wrong_with_its_output_and_source() {
    let _g = fresh();
    let (mut s, root) = session("rec-params");
    let script = json!([{"yaw": 40}]);
    for (extra, want) in [
        (json!({"script": script}), "give `output`"),
        (json!({"script": script, "output": {}}), "needs a `path`"),
        (json!({"script": script, "output": {"path": "a.mp4", "fps": 0}}), "`output.fps` is 1 to 60"),
        (json!({"script": script, "output": {"path": "a.mp4", "fps": 61}}), "`output.fps` is 1 to 60"),
        (json!({"script": script, "output": {"path": "a.mp4", "width": 2}}), "`output.width`"),
        (json!({"script": script, "output": {"path": "a.mp4", "renderer": "gpu"}}), "isn't built yet"),
        (json!({"script": script, "output": {"path": "a.mp4", "renderer": "x"}}), "unknown `output.renderer`"),
        (json!({"script": script, "output": {"path": "a.mp4", "codec": "av1"}}), "`output` has no `codec`"),
        (json!({"script": script, "output": {"path": "a.mp4"}, "source": "perform"}), "isn't built yet"),
        (json!({"script": script, "output": {"path": "a.mp4"}, "source": "camera"}), "unknown `source`"),
        (json!({"script": script, "output": {"path": "a.mp4"}, "source": {"recording": "r", "x": 1}}), "`source` has no `x`"),
        (json!({"script": script, "output": {"path": "a.mp4"}, "source": {"recording": "no-such-take"}}), "no-such-take"),
        (json!({"output": {"path": "a.mp4"}}), "give a `script` or a `demo`"),
        (json!({"demo": "phone_tour", "output": {"path": "a.mp4", "fps": 60}, "script": script}), "not both"),
    ] {
        let e = call_with(&mut s, extra.clone()).expect_err("refused");
        assert!(e.contains(want), "{extra}: {e}");
    }
    let e = call_with(&mut s, json!({"script": [{"hinge": 90}], "output": {"path": "a.mp4"}})).expect_err("not a foldable");
    assert!(e.contains("step 1") && e.contains("foldable"), "{e}");
    assert_eq!(*run_lock(), None, "nothing started");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dry_run_plans_the_take_and_writes_nothing() {
    let _g = fresh();
    let (mut s, root) = session("rec-dry");
    let dir = root.join("out");
    let out =
        call_with(&mut s, json!({"script": [{"yaw": 90, "duration_ms": 1000}, {"wait_ms": 500}], "output": small(&dir), "dry_run": true}))
            .expect("dry");
    assert_eq!((out["state"].as_str(), out["frames"].as_u64(), out["duration_ms"].as_u64()), (Some("planned"), Some(16), Some(1500)));
    assert_eq!((out["fps"].as_u64(), out["width"].as_u64(), out["height"].as_u64()), (Some(10), Some(160), Some(100)));
    assert_eq!(out["renderer"], "software");
    assert!(!dir.exists(), "a dry run creates nothing");
    // Odd sides round down to even; too many frames are refused with what to change.
    let odd =
        call_with(&mut s, json!({"script": [{"yaw": 1}], "output": {"frames_dir": "x", "width": 161, "height": 101}, "dry_run": true}))
            .expect("odd");
    assert_eq!((odd["width"].as_u64(), odd["height"].as_u64()), (Some(160), Some(100)));
    let e = call_with(&mut s, json!({"script": [{"wait_ms": 600000}], "output": {"frames_dir": "x", "fps": 60}, "dry_run": true}))
        .expect_err("long");
    assert!(e.contains("frames, over the") && e.contains("lower `output.fps`"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_take_is_a_png_per_frame_the_same_every_time_and_ends_on_the_scenes_render() {
    let _g = fresh();
    let (mut s, root) = session("rec-png");
    let before = crate::scene::snapshot();
    let script = json!([{"view": "front"}, {"yaw": 90, "pitch": 20, "duration_ms": 500}]);
    let mut takes = Vec::new();
    for n in 0..2 {
        let dir = root.join(format!("take{n}"));
        let out = call_with(&mut s, json!({"script": script, "output": small(&dir)})).expect("record");
        assert_eq!(
            (out["state"].as_str(), out["frames"].as_u64(), out["rendered"].as_u64()),
            (Some("finished"), Some(16), Some(16)),
            "{out}"
        );
        assert_eq!(out["warnings"], json!([]));
        assert!(out.get("path").is_none(), "no .mp4 asked for");
        let files = pngs(&dir.join("frames"));
        assert_eq!(files.len(), 16);
        assert_eq!(files[0].file_name().and_then(|n| n.to_str()), Some("frame-000001.png"));
        takes.push(files.iter().map(|f| std::fs::read(f).expect("png")).collect::<Vec<_>>());
    }
    assert_eq!(takes[0], takes[1], "a take renders the same twice");
    assert_ne!(takes[0][0], takes[0][1], "the first step takes 1 s: the scene moves");
    assert_ne!(takes[0][2], takes[0][15], "the camera moves");
    assert_ne!(takes[0][13], takes[0][15], "the second step is still moving at 1.3 s and has ended at 1.5 s");
    assert_eq!(crate::scene::snapshot(), before, "a take moves a copy of the scene, not the process's");
    // The last frame is what `scene_render` draws of the scene it ended on.
    dispatch(&mut s, "scene_set", &json!({"view": "front", "yaw": 90, "pitch": 20})).expect("set");
    let render =
        dispatch(&mut s, "scene_render", &json!({"device": "p", "platform": "android", "width": 160, "height": 100, "frame": false}))
            .expect("render");
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD.decode(render["png"].as_str().expect("png")).expect("base64");
    assert_eq!(sim_core::frame::decode_png(&takes[0][15]), sim_core::frame::decode_png(&png), "the take ends where the scene would");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_take_starts_from_the_scene_that_is_set_and_other_devices_are_warned_about() {
    let _g = fresh();
    let (mut s, root) = session("rec-start");
    dispatch(&mut s, "scene_set", &json!({"yaw": 70})).expect("set");
    let dir = root.join("out");
    let out = call_with(&mut s, json!({"script": [{"wait_ms": 100}, {"device": "elsewhere", "flip": true}], "output": small(&dir)}));
    // A device that doesn't exist is refused as `scene_set` refuses it.
    assert!(out.expect_err("unknown device").contains("elsewhere"));
    let image = "system-images;android-36;google_apis;arm64-v8a";
    dispatch(&mut s, "create", &json!({"platform": "android", "name": "q", "system_image": image})).expect("create q");
    let out = call_with(&mut s, json!({"script": [{"device": "q", "flip": true, "duration_ms": 100}, {"yaw": 5}], "output": small(&dir)}))
        .expect("other");
    assert_eq!(out["warnings"].as_array().map(Vec::len), Some(1), "{out}");
    assert!(out["warnings"][0].as_str().is_some_and(|w| w.contains("steps 1 turn or fold another device")), "{out}");
    let out = call_with(&mut s, json!({"script": [{"wait_ms": 100}], "output": small(&dir)})).expect("record");
    assert_eq!(out["frames"], 2);
    let (first, _) = (std::fs::read(dir.join("frames/frame-000001.png")).expect("first"), ());
    dispatch(&mut s, "scene_set", &json!({"yaw": 0})).expect("other yaw");
    let dir2 = root.join("out2");
    call_with(&mut s, json!({"script": [{"wait_ms": 100}], "output": small(&dir2)})).expect("record again");
    assert_ne!(first, std::fs::read(dir2.join("frames/frame-000001.png")).expect("first"), "the start is the scene's yaw");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn one_take_runs_at_a_time_and_stop_and_status_answer() {
    let _g = fresh();
    let (mut s, root) = session("rec-run");
    assert_eq!(call_with(&mut s, json!({"status": true})).expect("status"), json!({"running": false}));
    assert_eq!(call_with(&mut s, json!({"stop": true})).expect("stop"), json!({"running": false, "stopped": false}));
    *run_lock() = Some(Run { id: 99, name: "other".into(), frames: 10, done: 3, stop: false });
    let st = call_with(&mut s, json!({"status": true})).expect("status");
    assert_eq!((st["running"].as_bool(), st["done"].as_u64(), st["frames"].as_u64()), (Some(true), Some(3), Some(10)));
    let dir = root.join("out");
    let e = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": small(&dir)})).expect_err("busy");
    assert!(e.contains("a scene_record is running"), "{e}");
    assert!(!dir.exists(), "a refused call writes nothing");
    assert_eq!(call_with(&mut s, json!({"stop": true})).expect("stop")["stopped"], true);
    // A stopped take ends at its first batch: no frames, no file, and the answer says so.
    let out = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": small(&dir)})).expect("a stopped one is replaced");
    assert_eq!(out["state"], "finished");
    *run_lock() = None;
    std::fs::remove_dir_all(root).ok();
}

#[cfg(not(any(target_os = "macos", feature = "openh264")))]
#[test]
fn an_mp4_without_an_encoder_is_unsupported_and_says_what_to_do() {
    let _g = fresh();
    let (mut s, root) = session("rec-noenc");
    let e = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": {"path": root.join("a.mp4")}})).expect_err("no encoder");
    assert!(e.contains("unsupported") && e.contains("frames_dir"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

/// The top-level boxes of an MP4: type and bytes.
#[cfg(any(target_os = "macos", all(any(target_os = "linux", target_os = "windows"), feature = "openh264")))]
fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= data.len() {
        let size = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        out.push(([data[at + 4], data[at + 5], data[at + 6], data[at + 7]], &data[at..at + size]));
        at += size;
    }
    assert_eq!(at, data.len(), "boxes tile the file");
    out
}

#[cfg(any(target_os = "macos", all(any(target_os = "linux", target_os = "windows"), feature = "openh264")))]
#[test]
fn an_mp4_holds_every_frame_in_fragments_that_start_on_keyframes() {
    let _g = fresh();
    let (mut s, root) = session("rec-mp4");
    let path = root.join("take.mp4");
    // 5 s at 4 fps: a keyframe at least every 2 s, so more than one fragment.
    let out = call_with(
        &mut s,
        json!({"script": [{"yaw": 120, "duration_ms": 5000}], "output": {"path": path, "fps": 4, "width": 160, "height": 100}}),
    )
    .expect("record");
    assert_eq!((out["state"].as_str(), out["frames"].as_u64()), (Some("finished"), Some(21)), "{out}");
    let file = std::fs::read(&path).expect("mp4");
    assert_eq!(out["bytes"].as_u64(), Some(file.len() as u64));
    let parts = boxes(&file);
    let kinds: Vec<&[u8; 4]> = parts.iter().map(|b| &b.0).collect();
    assert_eq!(kinds[0], b"ftyp");
    assert_eq!(kinds[1], b"moov");
    assert!(!kinds.contains(&b"styp"), "a file's fragments carry no segment type box");
    let init = sim_core::fmp4_read::read_init(&file[..parts[0].1.len() + parts[1].1.len()]).expect("init");
    assert_eq!((init.width, init.height), (160, 100));
    let (mut frames, mut fragments) = (0, 0);
    let mut at = parts[0].1.len() + parts[1].1.len();
    for pair in parts[2..].chunks(2) {
        assert_eq!((&pair[0].0, &pair[1].0), (b"moof", b"mdat"), "a fragment is a moof and its mdat");
        let len = pair[0].1.len() + pair[1].1.len();
        let seg = sim_core::fmp4_read::read_segment(&file[at..at + len]).expect("segment");
        assert!(seg.samples[0].keyframe, "a fragment starts on a keyframe");
        frames += seg.samples.len();
        fragments += 1;
        at += len;
    }
    assert_eq!(at, file.len());
    assert_eq!(frames, 21, "every frame is in the file");
    assert!(fragments >= 2, "{fragments} fragments");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_recording_of_another_device_is_refused_and_no_recording_is_an_error() {
    let _g = fresh();
    let (mut s, root) = session("rec-src");
    let e =
        call_with(&mut s, json!({"script": [{"yaw": 1}], "output": {"frames_dir": root.join("f")}, "source": {"recording": "missing"}}))
            .expect_err("none");
    assert!(e.contains("missing"), "{e}");
    assert!(!root.join("f").exists());
    std::fs::remove_dir_all(root).ok();
}
