use super::*;
use crate::methods::dispatch;
use crate::methods::tests::short_android_session;
use crate::scene_fold::recording_of;
use crate::scene_fold::tests::{Copy, decodes};
use sim_body::scene::record::Pose;

/// The scene and the run are the process's: a test takes both, and starts from the default scene.
/// The state and performance stores are the tests' private ones, never the user's (#1580).
fn fresh() -> MutexGuard<'static, ()> {
    crate::table::register_table();
    crate::isolate_for_tests();
    let g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *run_lock() = None;
    crate::scene::call("scene_set", &json!({"reset": true}), None).expect("reset");
    g
}

/// A session with one stopped phone, `p`.
fn session(tag: &str) -> (Session, sim_core::scratch::Scratch) {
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
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-params");
    let script = json!([{"yaw": 40}]);
    for (extra, want) in [
        (json!({"script": script}), "give `output`"),
        (json!({"script": script, "output": {}}), "needs a `path`"),
        (json!({"script": script, "output": {"path": "a.mp4", "fps": 0}}), "`output.fps` is 1 to 120"),
        (json!({"script": script, "output": {"path": "a.mp4", "fps": 121}}), "`output.fps` is 1 to 120"),
        (json!({"script": script, "output": {"path": "a.mp4", "width": 2}}), "`output.width`"),
        (json!({"script": script, "output": {"path": "a.mp4", "renderer": "gpu"}}), "needs the simee desktop's GPU"),
        (json!({"script": script, "output": {"path": "a.mp4", "renderer": "x"}}), "unknown `output.renderer`"),
        (json!({"script": script, "output": {"path": "a.mp4", "codec": "av1"}}), "`output.codec`: invalid input: unknown codec \"av1\""),
        (
            json!({"script": script, "output": {"frames_dir": "x", "codec": "h264"}}),
            "`output.codec` is the video's codec: give `output.path`",
        ),
        (
            json!({"script": script, "output": {"path": "a.mp4", "bitrate": 99_999}}),
            "`output.bitrate` is bits per second, 100000 to 240000000",
        ),
        (json!({"script": script, "output": {"path": "a.mp4", "bitrate": 240_000_001}}), "`output.bitrate` is bits per second"),
        (json!({"script": script, "output": {"path": "a.mp4", "bitrate": "fast"}}), "`output.bitrate` must be a whole number"),
        (json!({"script": script, "output": {"path": "a.mp4", "crf": 52}}), "`output.crf` is 0 (best) to 51, not 52"),
        (json!({"script": script, "output": {"path": "a.mp4", "crf": 20, "bitrate": 5_000_000}}), "give one"),
        (json!({"script": script, "output": {"frames_dir": "x", "crf": 20}}), "give `output.path` too"),
        (json!({"script": script, "output": {"path": "a.mp4", "codec": "prores_4444"}}), "goes in a .mov file"),
        (json!({"script": script, "output": {"path": "a.mov", "codec": "hevc_main10"}}), "goes in a .mp4 file"),
        (json!({"script": script, "output": {"path": "a.mp4", "supersample": 0}}), "`output.supersample` is 1 to 4, not 0"),
        (json!({"script": script, "output": {"path": "a.mp4", "supersample": 5}}), "`output.supersample` is 1 to 4, not 5"),
        (json!({"script": script, "output": {"frames_dir": "x", "png_depth": 12}}), "`output.png_depth` is 8 or 16"),
        (json!({"script": script, "output": {"path": "a.mp4", "png_depth": 16}}), "give `output.frames_dir`"),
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
    let e = call_with(&mut s, json!({"script": [{"studio": {"key": 0.2}}], "output": {"path": "a.mp4"}})).expect_err("no studio light");
    assert!(e.contains("step 1") && e.contains("`studio`"), "{e}");
    assert_eq!(*run_lock(), None, "nothing started");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn hevc_main10_is_unsupported_and_says_what_is_missing() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-master");
    // A dry run refuses too: it would otherwise promise a file that can't be made.
    for dry in [true, false] {
        let output = json!({"path": root.join("a.mp4"), "codec": "hevc_main10"});
        let e = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": output, "dry_run": dry})).expect_err("unsupported");
        assert!(
            e.contains("`output.codec`: unsupported") && e.contains("HEVC Main 10 needs a 10-bit HEVC encoder") && e.contains("png_depth"),
            "(dry {dry}): {e}"
        );
    }
    assert!(!root.join("a.mp4").exists() && !root.join("a.mp4.part").exists());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_prores_take_refuses_a_bitrate_and_a_crf_and_plans_on_every_host() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-prores-plan");
    let path = root.join("a.mov");
    for rate in [json!({"bitrate": 50_000_000}), json!({"crf": 18})] {
        let mut output = json!({"path": path, "codec": "prores_4444"});
        output.as_object_mut().expect("object").extend(rate.as_object().expect("object").clone());
        let e = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": output, "dry_run": true})).expect_err("no rate");
        assert!(e.contains("don't apply to prores_4444"), "{e}");
    }
    let out = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": {"path": path, "codec": "prores_4444_xq"}, "dry_run": true}))
        .expect("planned");
    assert_eq!((out["state"].as_str(), out["codec"].as_str()), (Some("planned"), Some("prores_4444_xq")), "{out}");
    assert!(!path.exists());
    std::fs::remove_dir_all(root).ok();
}

fn ffprobe_available() -> bool {
    std::process::Command::new("ffprobe").arg("-version").output().is_ok_and(|o| o.status.success())
}

#[test]
fn a_prores_take_writes_a_mov_ffprobe_reads_as_prores_4444() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-prores");
    let path = root.join("take.mov");
    let output = json!({"path": path, "codec": "prores_4444", "fps": 10, "width": 160, "height": 100, "supersample": 2});
    let out = call_with(&mut s, json!({"script": [{"view": "front"}, {"yaw": 60, "duration_ms": 300}], "output": output})).expect("record");
    assert_eq!(
        (out["state"].as_str(), out["codec"].as_str(), out["frames"].as_u64()),
        (Some("finished"), Some("prores_4444"), Some(14)),
        "{out}"
    );
    assert_eq!(out["bytes"].as_u64(), Some(std::fs::metadata(&path).expect("the file").len()), "{out}");
    assert!(!root.join("take.mov.part").exists(), "the partial file is moved into place");
    if !ffprobe_available() {
        eprintln!("ffprobe is not installed; the container check is for hosts that have it (CI does)");
    } else {
        let probe = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0", "-count_frames"])
            .args(["-show_entries", "stream=codec_name,profile,width,height,pix_fmt,r_frame_rate,nb_read_frames", "-of", "csv=p=0"])
            .arg(&path)
            .output()
            .expect("ffprobe");
        assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "prores,4444,160,100,yuv444p12le,10/1,14");
    }
    // The same take with a PNG sequence writes both: a second step of 1 s is 11 frames.
    let mut both = output.clone();
    both["frames_dir"] = json!(root.join("frames"));
    both["png_depth"] = json!(16);
    call_with(&mut s, json!({"script": [{"yaw": 10}], "output": both})).expect("a mov and 16-bit PNGs");
    assert_eq!(pngs(&root.join("frames")).len(), 11);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dry_run_answers_the_master_settings_it_would_use() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-dry-master");
    let dir = root.join("t");
    let mut plan = |output: Value| call_with(&mut s, json!({"script": [{"yaw": 5}], "output": output, "dry_run": true})).expect("planned");
    let out = plan(small(&dir));
    assert_eq!((out["supersample"].as_u64(), out["png_depth"].as_u64()), (Some(2), Some(8)), "{out}");
    assert!(out.get("codec").is_none() && out.get("crf").is_none(), "nothing about a video that isn't asked for");
    let mut deep = small(&dir);
    deep["supersample"] = json!(4);
    deep["png_depth"] = json!(16);
    let out = plan(deep);
    assert_eq!((out["supersample"].as_u64(), out["png_depth"].as_u64()), (Some(4), Some(16)), "{out}");
    if offline::available() {
        if !cfg!(target_os = "macos") {
            // VideoToolbox has no crf: the dry run refuses it there (a_dry_run_refuses_a_crf_where_the_real_encode_would).
            let out = plan(json!({"path": root.join("a.mp4"), "crf": 18}));
            assert_eq!((out["codec"].as_str(), out["crf"].as_u64()), (Some("h264"), Some(18)), "{out}");
        }
        let out = plan(json!({"path": root.join("a.mp4"), "bitrate": 50_000_000}));
        assert_eq!(out["bitrate"].as_u64(), Some(50_000_000), "{out}");
    }
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_16_bit_take_writes_16_bit_pngs_that_round_to_the_8_bit_ones() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-deep");
    let script = json!([{"view": "front"}, {"yaw": 60, "duration_ms": 200}]);
    let (flat, deep) = (root.join("flat"), root.join("deep"));
    call_with(&mut s, json!({"script": script, "output": small(&flat)})).expect("8-bit take");
    let mut output = small(&deep);
    output["png_depth"] = json!(16);
    let out = call_with(&mut s, json!({"script": script, "output": output})).expect("16-bit take");
    assert_eq!(out["png_depth"].as_u64(), Some(16), "{out}");
    let (flat, deep) = (pngs(&flat.join("frames")), pngs(&deep.join("frames")));
    assert_eq!(flat.len(), deep.len());
    let mut between = false;
    for (a, b) in flat.iter().zip(&deep) {
        let wide = sim_core::frame::decode_png16(&std::fs::read(b).expect("png")).expect("a 16-bit PNG");
        let narrow = sim_core::frame::decode_png(&std::fs::read(a).expect("png")).expect("an 8-bit PNG");
        assert_eq!(wide.to_8bit(), narrow, "{}", b.display());
        between |= wide.rgba.iter().any(|v| v % 257 != 0);
    }
    assert!(between, "a shaded body has levels an 8-bit PNG can't hold");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn supersampling_is_the_calls_to_choose_and_changes_the_edges() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-ss");
    let mut pictures = Vec::new();
    for ss in [1, 4] {
        let mut output = small(&root.join(format!("ss{ss}")));
        output["supersample"] = json!(ss);
        let out = call_with(&mut s, json!({"script": [{"yaw": 30}], "output": output})).expect("record");
        assert_eq!(out["supersample"].as_u64(), Some(ss), "{out}");
        pictures.push(std::fs::read(pngs(&root.join(format!("ss{ss}/frames")))[0].clone()).expect("png"));
    }
    assert_ne!(pictures[0], pictures[1], "one sample a pixel and sixteen draw an edge differently");
    std::fs::remove_dir_all(root).ok();
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
#[test]
fn a_crf_or_bitrate_sets_how_much_of_the_take_the_mp4_keeps() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-rate");
    let script = json!([{"view": "front"}, {"yaw": 120, "duration_ms": 1000}]);
    let mut size = |rate: Value| {
        let path = root.join(format!("{}.mp4", rate.to_string().replace(['{', '}', '"', ':', ','], "")));
        let mut output = json!({"path": path, "fps": 10, "width": 320, "height": 200});
        output.as_object_mut().expect("object").extend(rate.as_object().expect("object").clone());
        let out = call_with(&mut s, json!({"script": script, "output": output})).expect("record");
        assert_eq!(out["state"].as_str(), Some("finished"), "{out}");
        out["bytes"].as_u64().expect("bytes")
    };
    assert!(size(json!({"crf": 8})) > size(json!({"crf": 45})), "a lower crf keeps more");
    assert!(size(json!({"bitrate": 30_000_000})) > size(json!({"bitrate": 150_000})), "a higher bitrate keeps more");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dry_run_plans_the_take_and_writes_nothing() {
    crate::table::register_table();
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
    crate::table::register_table();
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
fn a_take_pulls_focus_while_the_camera_holds_still_and_ends_on_the_scenes_render() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-focus");
    let script = json!([
        {"view": "front", "lens_mm": 135, "f_number": 1.4, "focus": "screen", "duration_ms": 0},
        {"focus_mm": 100, "duration_ms": 500, "ease": "linear"},
    ]);
    let dir = root.join("take");
    let out = call_with(&mut s, json!({"script": script, "output": small(&dir)})).expect("record");
    assert_eq!((out["state"].as_str(), out["frames"].as_u64()), (Some("finished"), Some(6)), "{out}");
    let frames: Vec<_> = pngs(&dir.join("frames")).iter().map(|f| std::fs::read(f).expect("png")).collect();
    assert_ne!(frames[0], frames[5], "the focus moves off the screen: it blurs");
    assert_ne!(frames[2], frames[5], "and is still moving halfway");
    // The last frame is what `scene_render` draws of the scene the pull ended on.
    dispatch(&mut s, "scene_set", &json!({"view": "front", "lens_mm": 135, "f_number": 1.4, "focus_mm": 100})).expect("set");
    let render =
        dispatch(&mut s, "scene_render", &json!({"device": "p", "platform": "android", "width": 160, "height": 100, "frame": false}))
            .expect("render");
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD.decode(render["png"].as_str().expect("png")).expect("base64");
    assert_eq!(sim_core::frame::decode_png(&frames[5]), sim_core::frame::decode_png(&png), "the take ends where the scene would");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_take_starts_from_the_scene_that_is_set_and_other_devices_are_warned_about() {
    crate::table::register_table();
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
    crate::table::register_table();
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
    // A take that was told to stop is still drawing its batch: a new one waits for it to end, so
    // two takes never render at once (nor write over each other's frames).
    let e = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": small(&dir)})).expect_err("still stopping");
    assert!(e.contains("is stopping") && e.contains("status"), "{e}");
    assert!(!dir.exists(), "a refused call writes nothing");
    // Once it has ended, the next take runs.
    *run_lock() = None;
    let out = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": small(&dir)})).expect("after it ended");
    assert_eq!(out["state"], "finished");
    assert_eq!(*run_lock(), None, "a finished take clears its slot");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn an_output_that_cannot_be_written_is_refused_before_a_frame_is_drawn() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-where");
    let script = json!([{"yaw": 90, "duration_ms": 1000}]);
    let file = root.join("a-file");
    std::fs::write(&file, b"x").expect("file");
    let frames = root.join("frames");
    for dry in [true, false] {
        for (output, want) in [
            (json!({"path": root.join("no/such/dir/take.mp4"), "frames_dir": frames}), "`output.path`"),
            (json!({"path": root.path(), "frames_dir": frames}), "it is a directory"),
            (json!({"path": file.join("take.mp4")}), "`output.path`"),
            (json!({"frames_dir": file}), "`output.frames_dir`"),
            (json!({"frames_dir": file.join("deeper/frames")}), "`output.frames_dir`"),
        ] {
            let e = call_with(&mut s, json!({"script": script, "output": output, "dry_run": dry})).expect_err("refused");
            assert!(e.contains(want), "{output} (dry run {dry}): {e}");
            assert!(!frames.exists(), "nothing is drawn: {output}");
            assert_eq!(*run_lock(), None, "nothing started");
        }
    }
    // A missing `frames_dir` (and its parents) under a directory is made.
    let made = root.join("new/deep/frames");
    let out =
        call_with(&mut s, json!({"script": [{"wait_ms": 100}], "output": {"frames_dir": made, "fps": 10, "width": 160, "height": 100}}))
            .expect("made");
    assert_eq!((out["state"].as_str(), pngs(&made).len()), (Some("finished"), 2));
    std::fs::remove_dir_all(root).ok();
}

/// A long take's output: PNGs, and an .mp4 where this build can encode one.
fn long(dir: &std::path::Path) -> Value {
    std::fs::create_dir_all(dir).expect("out dir");
    let mut o = small(dir);
    if offline::available() {
        o["path"] = json!(dir.join("take.mp4"));
    }
    o
}

/// What a take that ended early left: its answer says `stopped` with the frames drawn, its PNGs
/// are those frames, and there is no .mp4 (nor its partial file).
fn check_ended_early(out: &Value, dir: &std::path::Path) {
    assert_eq!(out["state"], "stopped", "{out}");
    let (rendered, frames) = (out["rendered"].as_u64().expect("rendered"), out["frames"].as_u64().expect("frames"));
    assert!(rendered > 0 && rendered < frames, "{rendered} of {frames}");
    assert_eq!(pngs(&dir.join("frames")).len() as u64, rendered, "a PNG per frame drawn");
    assert!(out.get("path").is_none() && out.get("bytes").is_none(), "{out}");
    assert!(!dir.join("take.mp4").exists() && !dir.join("take.mp4.part").exists(), "no .mp4 for a stopped take");
    assert_eq!(*run_lock(), None, "the slot is free again");
}

#[test]
fn stop_mid_take_keeps_the_frames_drawn_and_writes_no_mp4() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-stop");
    let dir = root.join("out");
    // 600 frames; `scene_record {stop: true}` comes in once the first batch is drawn, as another
    // caller's would (the take reports each batch on its own thread).
    let script = json!([{"yaw": 360, "duration_ms": 10000}, {"wait_ms": 50000}]);
    let hooks = crate::progress::CallHooks {
        canceled: Box::new(|| false),
        progress: Box::new(|p| {
            if p.done > 0 {
                let answer = call(&mut Session::default(), &json!({"stop": true})).expect("stop");
                assert_eq!(answer["running"], true, "{answer}");
            }
        }),
    };
    let out =
        crate::progress::with_call_hooks(hooks, || call_with(&mut s, json!({"script": script, "output": long(&dir)}))).expect("stopped");
    check_ended_early(&out, &dir);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn canceling_the_task_mid_take_keeps_the_frames_drawn_and_writes_no_mp4() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-cancel");
    let dir = root.join("out");
    let script = json!([{"yaw": 360, "duration_ms": 10000}, {"wait_ms": 50000}]);
    // The take asks before each batch: the third time, the caller has given up.
    let asked = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = asked.clone();
    let hooks = crate::progress::CallHooks {
        canceled: Box::new(move || {
            count.set(count.get() + 1);
            count.get() > 2
        }),
        progress: Box::new(|_| {}),
    };
    let out =
        crate::progress::with_call_hooks(hooks, || call_with(&mut s, json!({"script": script, "output": long(&dir)}))).expect("canceled");
    check_ended_early(&out, &dir);
    assert!(asked.get() >= 3);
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
    crate::table::register_table();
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
    let init = sim_recording::fmp4_read::read_init(&file[..parts[0].1.len() + parts[1].1.len()]).expect("init");
    assert_eq!((init.width, init.height), (160, 100));
    let (mut frames, mut fragments) = (0, 0);
    let mut at = parts[0].1.len() + parts[1].1.len();
    for pair in parts[2..].chunks(2) {
        assert_eq!((&pair[0].0, &pair[1].0), (b"moof", b"mdat"), "a fragment is a moof and its mdat");
        let len = pair[0].1.len() + pair[1].1.len();
        let seg = sim_recording::fmp4_read::read_segment(&file[at..at + len]).expect("segment");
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
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-src");
    let e =
        call_with(&mut s, json!({"script": [{"yaw": 1}], "output": {"frames_dir": root.join("f")}, "source": {"recording": "missing"}}))
            .expect_err("none");
    assert!(e.contains("missing"), "{e}");
    assert!(!root.join("f").exists());
    // A recording of another device is refused, naming both; one of this device (or a manifest
    // that names none) is taken. (A fixture recording would be shared with every other test in
    // the process, so the check is tested on the manifest `recording` answers.)
    let of = |d: Value| json!({"id": "rec-1", "device": d});
    let e = recording_of(&of(json!({"id": "another-device", "name": "another"})), "rec-1", "p-udid").expect_err("another device's");
    assert_eq!(e, "recording rec-1 is of another-device, not p-udid: a take shows its own device's frames");
    assert_eq!(recording_of(&of(json!({"id": "p-udid"})), "rec-1", "p-udid"), Ok(()));
    assert_eq!(recording_of(&json!({"id": "rec-1"}), "rec-1", "p-udid"), Ok(()));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_recorded_frame_of_another_shape_than_the_glass_keeps_its_own_with_bars_around_it() {
    let frame = |width: u32, height: u32| Frame { width, height, rgba: [9, 9, 9, 255].repeat((width * height) as usize) };
    let turned = on_glass(frame(40, 20), (100, 200));
    assert_eq!((turned.width, turned.height), (40, 80));
    let lit = |f: &Frame, x: u32, y: u32| f.rgba[((y * f.width + x) * 4) as usize] == 9;
    assert_eq!((0..80).filter(|&y| lit(&turned, 0, y) && lit(&turned, 39, y)).collect::<Vec<_>>(), (30..50).collect::<Vec<_>>());
    let open = on_glass(frame(20, 20), (400, 100));
    assert_eq!(
        (open.width, open.height, lit(&open, 29, 0), lit(&open, 30, 0), lit(&open, 49, 19), lit(&open, 50, 19)),
        (80, 20, false, true, true, false)
    );
    for same in [(100, 200), (50, 100), (101, 200)] {
        assert_eq!(on_glass(frame(100, 200), same), frame(100, 200), "{same:?}");
    }
}

/// A take's MP4 is written as it is encoded: one keyframe's run at a time, on disk before the
/// take ends, never the whole stream in memory.
#[cfg(any(target_os = "macos", all(any(target_os = "linux", target_os = "windows"), feature = "openh264")))]
#[test]
fn an_mp4_streams_to_its_file_one_keyframe_run_at_a_time() {
    let dir = sim_core::scratch::Scratch::new("sim-api-rec-sink");
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("take.mp4");
    let (size, fps, every) = ((64, 48), 10, 5);
    let mut enc = RgbaEncoder::new(size, fps, every).expect("encoder");
    let mut sink = Mp4Sink::create(&path, size).expect("sink");
    let frames = 40u64;
    let mut on_disk = Vec::new();
    for i in 0..frames {
        let shade = (i * 6) as u8;
        let rgba: Vec<u8> = (0..size.0 * size.1).flat_map(|_| [shade, 255 - shade, 128, 255]).collect();
        let keyframe = i.is_multiple_of(u64::from(every));
        let units = enc.encode(&rgba, size, Duration::from_millis(i * 100), keyframe).expect("encode");
        for unit in units {
            sink.push(unit, || enc.parameter_sets()).expect("push");
        }
        assert!(sink.run.len() <= every as usize, "frame {i}: {} frames held", sink.run.len());
        on_disk.push(std::fs::metadata(dir.join("take.mp4.part")).expect("part").len());
    }
    assert!(sink.peak <= every as usize, "at most one run held: {}", sink.peak);
    assert!(!path.exists(), "the file is moved into place only at the end");
    assert!(on_disk[frames as usize / 2] > 0, "fragments are on disk mid-take: {on_disk:?}");
    assert!(on_disk.windows(2).all(|w| w[0] <= w[1]), "the file only grows: {on_disk:?}");
    let bytes = sink.finish(|| enc.parameter_sets()).expect("finish");
    let file = std::fs::read(&path).expect("mp4");
    assert_eq!(bytes, file.len() as u64);
    assert!(!dir.join("take.mp4.part").exists());
    let kinds: Vec<[u8; 4]> = boxes(&file).iter().map(|b| b.0).collect();
    assert_eq!(&kinds[..2], [*b"ftyp", *b"moov"]);
    assert_eq!(kinds.iter().filter(|k| *k == b"moof").count(), (frames / u64::from(every)) as usize, "a fragment per run");
    // A sink dropped unfinished takes its partial file with it and leaves `path` alone.
    let mut sink = Mp4Sink::create(&path, size).expect("again");
    let units = enc.encode(&[0; 64 * 48 * 4], size, Duration::ZERO, true).expect("encode");
    for unit in units {
        sink.push(unit, || enc.parameter_sets()).expect("push");
    }
    drop(sink);
    assert!(!dir.join("take.mp4.part").exists(), "no partial file");
    assert_eq!(std::fs::read(&path).expect("kept"), file, "the finished take is untouched");
}

#[test]
fn a_panicking_take_clears_its_slot() {
    let _g = fresh();
    *run_lock() = Some(Run { id: 7, name: "t".into(), frames: 1, done: 0, stop: false });
    let r = std::panic::catch_unwind(|| {
        let _slot = Slot(7);
        panic!("mid-take");
    });
    assert!(r.is_err());
    assert_eq!(*run_lock(), None, "the guard cleared the slot while unwinding");
    // A guard never clears another take's slot.
    *run_lock() = Some(Run { id: 8, name: "other".into(), frames: 1, done: 0, stop: false });
    drop(Slot(7));
    assert!(run_lock().is_some());
    *run_lock() = None;
}

// OpenH264 only: VideoToolbox's bytes are its own.
#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
#[test]
fn a_take_encodes_to_the_same_mp4_bytes_every_time() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-same");
    let script = json!([{"view": "front"}, {"yaw": 90, "pitch": 20, "duration_ms": 1500}]);
    let mut files = Vec::new();
    for n in 0..2 {
        let path = root.join(format!("take{n}.mp4"));
        let out =
            call_with(&mut s, json!({"script": script, "output": {"path": path, "fps": 30, "width": 640, "height": 400}})).expect("record");
        assert_eq!(out["state"].as_str(), Some("finished"), "{out}");
        files.push(std::fs::read(&path).expect("mp4"));
    }
    assert!(files[0] == files[1], "two takes of one call are the same file ({} and {} bytes)", files[0].len(), files[1].len());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dry_run_refuses_a_crf_where_the_real_encode_would() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-dry-crf");
    let output = json!({"path": root.join("a.mp4"), "crf": 20, "width": 160, "height": 100});
    let dry = call_with(&mut s, json!({"script": [{"yaw": 5}], "output": output, "dry_run": true}));
    if cfg!(target_os = "macos") {
        let e = dry.expect_err("VideoToolbox has no crf");
        assert!(e.contains("`output.crf`") && e.contains("output.bitrate"), "{e}");
    } else {
        assert_eq!(dry.expect("planned")["crf"], json!(20));
    }
    // A bitrate plans everywhere.
    let output = json!({"path": root.join("a.mp4"), "bitrate": 2_000_000, "width": 160, "height": 100});
    call_with(&mut s, json!({"script": [{"yaw": 5}], "output": output, "dry_run": true})).expect("planned");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_render_the_host_cannot_hold_is_refused_before_it_starts() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-memory");
    let output = json!({"frames_dir": root.join("f"), "width": 4096, "height": 4096, "supersample": 4, "png_depth": 16});
    // 1 MiB free: nothing at 4096 x 4096 fits.
    let e = super::admit_memory_on(&output_for_test(&output), Some(1 << 20), false).expect_err("too big");
    assert!(e.contains("needs about") && e.contains("lower `output.width`") && !e.contains("output.supersample` and"), "{e}");
    // Under one band of samples, supersampling is a lever too.
    let small = json!({"frames_dir": root.join("f"), "width": 1000, "height": 1000, "supersample": 2});
    let e = super::admit_memory_on(&output_for_test(&small), Some(1 << 20), false).expect_err("too big");
    assert!(e.contains("lower `output.supersample`, `output.width`"), "{e}");
    super::admit_memory_on(&output_for_test(&output), Some(1 << 40), false).expect("fits");
    super::admit_memory_on(&output_for_test(&output), None, false).expect("an unreadable host admits");
    // The call itself is admitted on a host that can hold a small take.
    call_with(
        &mut s,
        json!({"script": [{"yaw": 5}], "output": {"frames_dir": root.join("g"), "width": 160, "height": 100}, "dry_run": true}),
    )
    .expect("small");
    std::fs::remove_dir_all(root).ok();
}

fn output_for_test(output: &Value) -> super::Output {
    super::output_of(&json!({"output": output})).expect("output")
}

/// A GPU renderer that draws a flat color per frame and records what it was asked.
struct Fake {
    ready: Result<(), String>,
    /// The frame (0-based) whose draw finds the device lost.
    lose_at: Option<u64>,
    log: Arc<Mutex<Vec<String>>>,
}

struct FakeTake {
    size: (u32, u32),
    lose_at: Option<u64>,
    drawn: u64,
    log: Arc<Mutex<Vec<String>>>,
}

impl crate::SceneRenderer for Fake {
    fn ready(&self) -> Result<(), String> {
        self.ready.clone()
    }

    fn open(&self, spec: &TakeSpec) -> Result<Box<dyn GpuTake>, String> {
        self.log
            .lock()
            .expect("log")
            .push(format!("open {} {}x{} env={}", spec.device, spec.ask.size.0, spec.ask.size.1, spec.environment));
        Ok(Box::new(FakeTake { size: spec.ask.size, lose_at: self.lose_at, drawn: 0, log: self.log.clone() }))
    }
}

impl GpuTake for FakeTake {
    fn change(&mut self, method: &str, params: &Value) -> Result<(), String> {
        self.log.lock().expect("log").push(format!("change@{} {method} {params}", self.drawn));
        Ok(())
    }

    fn frame(&mut self, pose: &Pose, secs: f64, shown: &Shown) -> Result<Frame16, RenderError> {
        if Some(self.drawn) == self.lose_at {
            return Err(RenderError::DeviceLost("adapter removed".into()));
        }
        self.log.lock().expect("log").push(format!(
            "frame {} t={secs:.3} yaw={:.1} screen={}",
            self.drawn,
            pose.camera.yaw,
            shown.live.is_some()
        ));
        if let Some(g) = &shown.glasses {
            let line = format!("fold {} {:?} {:.0} other={}", self.drawn, g.live.display, g.hinge, shown.other.is_some());
            self.log.lock().expect("log").push(line);
        }
        let c = pose.camera;
        let camera = [c.yaw.to_degrees(), c.pitch.to_degrees(), c.zoom, c.pan[0], c.pan[1]];
        self.log.lock().expect("log").push(format!("camera {}", json!(camera)));
        let level = 1000u16.wrapping_add((self.drawn as u16).wrapping_mul(3000));
        self.drawn += 1;
        Ok(Frame16 { width: self.size.0, height: self.size.1, rgba: vec![level; (self.size.0 * self.size.1 * 4) as usize] })
    }
}

/// Registers a [`Fake`] for the test; the guard unregisters it.
struct Registered;

impl Registered {
    fn new(ready: Result<(), String>, lose_at: Option<u64>) -> (Registered, Arc<Mutex<Vec<String>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        *crate::scene_renderer::TEST_RENDERER.lock().expect("slot") = Some(Arc::new(Fake { ready, lose_at, log: log.clone() }));
        (Registered, log)
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        *crate::scene_renderer::TEST_RENDERER.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

fn take_pngs(dir: &std::path::Path) -> Vec<Vec<u8>> {
    pngs(&dir.join("frames")).iter().map(|f| std::fs::read(f).expect("png")).collect()
}

#[test]
fn gpu_runs_the_registered_renderer_frame_by_frame_and_draws_the_steps_software_refuses() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-gpu");
    let (registered, log) = Registered::new(Ok(()), None);
    let dir = root.join("gpu");
    let script =
        json!([{"studio": {"key": 0.2}, "yaw": 90, "duration_ms": 200}, {"environment": {"name": "night-city"}}, {"wait_ms": 100}]);
    for renderer in ["gpu", "auto"] {
        log.lock().expect("log").clear();
        let dir = dir.join(renderer);
        let mut output = small(&dir);
        output["renderer"] = json!(renderer);
        let out = call_with(&mut s, json!({"script": script, "output": output})).expect("record");
        assert_eq!((out["renderer"].as_str(), out["state"].as_str()), (Some("gpu"), Some("finished")), "{renderer}: {out}");
        assert!(out.get("renderer_note").is_none(), "{out}");
        assert_eq!(out["warnings"], json!([]));
        assert_eq!(out["supersample"], 1, "the GPU renderer doesn't supersample: {out}");
        let log = log.lock().expect("log").clone();
        assert!(log[0].starts_with("open p 160x100 env="), "{log:?}");
        let frames: Vec<_> = log.iter().filter(|l| l.starts_with("frame")).collect();
        assert_eq!(frames.len() as u64, out["frames"].as_u64().expect("frames"), "{log:?}");
        assert!(frames[0].contains("t=0.000") && frames[1].contains("t=0.100"), "the take's own seconds: {frames:?}");
        assert!(frames[0].contains("screen=false"), "synthetic screens: {frames:?}");
        let change = log.iter().position(|l| l.starts_with("change@")).expect("the environment step reached the renderer");
        assert!(log[change].starts_with("change@2 "), "applied from the frame at its time: {log:?}");
        let files = take_pngs(&dir);
        assert_eq!(files.len(), frames.len());
        assert_ne!(files[0], files[1], "each frame is the renderer's own");
    }
    // The same steps are refused in software, whichever way it is reached.
    drop(registered);
    for renderer in ["software", "auto"] {
        let mut output = small(&dir.join("sw"));
        output["renderer"] = json!(renderer);
        let e = call_with(&mut s, json!({"script": script, "output": output})).expect_err("refused");
        assert!(e.contains("step 1") && e.contains("`studio`"), "{renderer}: {e}");
    }
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn software_stays_byte_for_byte_and_auto_falls_back_to_it_saying_why() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-fallback");
    let script = json!([{"view": "front"}, {"yaw": 90, "pitch": 20, "duration_ms": 300}]);
    let take = |s: &mut Session, name: &str, renderer: Option<&str>| {
        let dir = root.join(name);
        let mut output = small(&dir);
        if let Some(r) = renderer {
            output["renderer"] = json!(r);
        }
        let out = call_with(s, json!({"script": script, "output": output})).expect("record");
        (out, take_pngs(&dir))
    };
    let (plain, plain_pngs) = take(&mut s, "plain", None);
    let (soft, soft_pngs) = take(&mut s, "soft", Some("software"));
    assert_eq!(plain["renderer"], "software");
    assert!(plain["renderer_note"].as_str().expect("note").contains("no GPU renderer"), "{plain}");
    assert_eq!(plain["warnings"], json!([]), "a process with no renderer notes it, no more");
    assert!(soft.get("renderer_note").is_none(), "{soft}");
    assert_eq!(plain_pngs, soft_pngs, "auto without a renderer is software, byte for byte");
    // A renderer that isn't ready.
    let (_r, log) = Registered::new(Err("no adapter".into()), None);
    let (out, pngs) = take(&mut s, "not-ready", Some("auto"));
    assert_eq!(out["renderer"], "software");
    assert!(out["renderer_note"].as_str().expect("note").contains("no adapter"), "{out}");
    assert_eq!(out["warnings"], json!([out["renderer_note"]]), "a registered renderer that can't draw is a warning");
    assert_eq!(pngs, soft_pngs);
    assert!(log.lock().expect("log").is_empty(), "never opened");
    let dir = root.join("refused");
    let e = call_with(&mut s, json!({"script": script, "output": {"frames_dir": dir.join("frames"), "renderer": "gpu"}}))
        .expect_err("gpu isn't ready");
    assert!(e.contains("isn't ready") && e.contains("no adapter"), "{e}");
    assert!(!dir.exists(), "refused before a frame");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn depth_of_field_renders_in_software_under_auto_and_is_refused_under_gpu() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-fnumber");
    let (_r, log) = Registered::new(Ok(()), None);
    let script = json!([{"f_number": 2.8, "lens_mm": 85, "duration_ms": 100}]);
    let mut output = small(&root.join("dof"));
    let out = call_with(&mut s, json!({"script": script, "output": output.clone()})).expect("auto");
    assert_eq!(out["renderer"], "software");
    assert!(out["renderer_note"].as_str().expect("note").contains("f_number"), "{out}");
    assert_eq!(out["warnings"], json!([out["renderer_note"]]));
    output["renderer"] = json!("gpu");
    let e = call_with(&mut s, json!({"script": script, "output": output})).expect_err("gpu");
    assert!(e.contains("f_number") && e.contains("#3003"), "{e}");
    assert!(log.lock().expect("log").is_empty(), "the GPU renderer never opened a take");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_device_lost_mid_take_fails_it_under_gpu_and_auto_without_switching_renderers() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-lost");
    let (_r, log) = Registered::new(Ok(()), Some(3));
    for renderer in ["gpu", "auto"] {
        log.lock().expect("log").clear();
        let dir = root.join(renderer);
        let mut output = small(&dir);
        output["renderer"] = json!(renderer);
        let e = call_with(&mut s, json!({"script": [{"yaw": 90, "duration_ms": 1000}], "output": output})).expect_err("lost");
        assert!(e.contains("frame 3") && e.contains("device was lost") && e.contains("adapter removed"), "{renderer}: {e}");
        assert_eq!(take_pngs(&dir).len(), 3, "the frames before it stay, and software drew none after");
        assert_eq!(*run_lock(), None, "the take's slot is free again");
    }
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn stop_partway_ends_a_gpu_take_at_its_next_frame() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-gpu-stop");
    let (_r, _log) = Registered::new(Ok(()), None);
    let dir = root.join("out");
    let hooks = crate::progress::CallHooks {
        canceled: Box::new(|| false),
        progress: Box::new(|p| {
            if p.done == 2 {
                call(&mut Session::default(), &json!({"stop": true})).expect("stop");
            }
        }),
    };
    let mut output = small(&dir);
    output["renderer"] = json!("gpu");
    let out = crate::progress::with_call_hooks(hooks, || {
        call_with(&mut s, json!({"script": [{"yaw": 90, "duration_ms": 2000}], "output": output}))
    })
    .expect("stopped");
    assert_eq!(out["state"], "stopped");
    assert_eq!(out["rendered"], 2, "{out}");
    assert_eq!(take_pngs(&dir).len(), 2);
    assert!(out.get("path").is_none());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dry_run_names_the_renderer_that_would_draw() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-dry");
    let output = json!({"frames_dir": root.join("f"), "fps": 10, "width": 160, "height": 100});
    let out = call_with(&mut s, json!({"script": [{"yaw": 10}], "output": output, "dry_run": true})).expect("dry");
    assert_eq!(out["renderer"], "software");
    let (_r, log) = Registered::new(Ok(()), None);
    let out = call_with(&mut s, json!({"script": [{"yaw": 10}], "output": output, "dry_run": true})).expect("dry");
    assert_eq!((out["renderer"].as_str(), out["state"].as_str()), (Some("gpu"), Some("planned")), "{out}");
    assert!(log.lock().expect("log").is_empty(), "a dry run opens nothing");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn scene_render_defaults_to_software_and_takes_the_same_renderer_choice() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("render-gpu");
    let ask = |extra: Value| {
        let mut p = json!({"device": "p", "platform": "android", "width": 160, "height": 100, "frame": false});
        for (k, v) in extra.as_object().expect("object") {
            p[k] = v.clone();
        }
        p
    };
    let (_r, log) = Registered::new(Ok(()), None);
    let soft = dispatch(&mut s, "scene_render", &ask(json!({}))).expect("default");
    assert_eq!(soft["renderer"], "software", "{soft}");
    assert!(log.lock().expect("log").is_empty(), "a registered renderer doesn't change the default");
    let gpu = dispatch(&mut s, "scene_render", &ask(json!({"renderer": "gpu"}))).expect("gpu");
    assert_eq!(gpu["renderer"], "gpu");
    assert_ne!(gpu["png"], soft["png"]);
    assert_eq!(log.lock().expect("log").iter().filter(|l| l.starts_with("frame 0 t=0.000")).count(), 1);
    let auto = dispatch(&mut s, "scene_render", &ask(json!({"renderer": "auto"}))).expect("auto");
    assert_eq!(auto["png"], gpu["png"]);
    let e = dispatch(&mut s, "scene_render", &ask(json!({"renderer": "gpu", "transparent": true}))).expect_err("transparent");
    assert!(e.contains("`transparent`"), "{e}");
    let auto = dispatch(&mut s, "scene_render", &ask(json!({"renderer": "auto", "transparent": true}))).expect("auto");
    assert_eq!(auto["renderer"], "software");
    assert!(auto["renderer_note"].as_str().expect("note").contains("`transparent`"), "{auto}");
    let e = dispatch(&mut s, "scene_render", &ask(json!({"renderer": "metal"}))).expect_err("unknown");
    assert!(e.contains("auto, gpu or software"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

/// FNV-1a over every frame's length and bytes.
fn fnv(frames: &[Vec<u8>]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for f in frames {
        for b in (f.len() as u64).to_le_bytes().iter().chain(f) {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// The hash of this take's pixels as the software renderer drew them before the renderer seam
/// (#3888). Pixels, not PNG bytes, so a change to the encoder leaves it alone (#5151).
const SOFTWARE_TAKE_BEFORE_THE_SEAM: u64 = 0x7b48_57bd_05a7_5902;

#[test]
fn a_software_take_has_the_same_pixels_as_the_one_before_the_renderer_seam() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-pinned");
    let script = json!([{"view": "front"}, {"yaw": 90, "pitch": 20, "duration_ms": 300}]);
    let dir = root.join("pinned");
    call_with(&mut s, json!({"script": script, "output": small(&dir)})).expect("record");
    let frames: Vec<_> = take_pngs(&dir).iter().map(|p| sim_core::frame::decode_png(p).expect("decode")).collect();
    let pixels: Vec<_> = frames.iter().map(|f| [&f.width.to_le_bytes()[..], &f.height.to_le_bytes(), &f.rgba].concat()).collect();
    let got = fnv(&pixels);
    assert_eq!(got, SOFTWARE_TAKE_BEFORE_THE_SEAM, "{got:#x}");
    std::fs::remove_dir_all(root).ok();
}

/// A session with a foldable, `p`, and the corpus's Pixel Fold recording as one of it.
fn folding(tag: &str) -> (Session, sim_core::scratch::Scratch, Copy) {
    let (mut s, root) = short_android_session(tag);
    let image = "system-images;android-36;google_apis;arm64-v8a";
    let new = json!({"platform": "android", "name": "p", "system_image": image, "form_factor": "foldable"});
    dispatch(&mut s, "create", &new).expect("create");
    let mut c = Copy::new("fold-pixel");
    c.change(|m| m.device.id = "p".into());
    (s, root, c)
}

/// A take of the recording from its first second on, ten frames a second.
fn folded_take(s: &mut Session, c: &Copy, dir: &std::path::Path, script: Value, renderer: &str) -> (Value, Vec<Vec<u8>>) {
    let mut output = small(dir);
    output["renderer"] = json!(renderer);
    let source = json!({"recording": c.m.id, "from_ms": 1000});
    let out = call_with(s, json!({"script": script, "output": output, "source": source})).expect("record");
    (out, take_pngs(dir))
}

/// `got` is the committed picture `name`, up to what two video decoders differ by. A changed picture is
/// left in the temporary folder: look at it, then copy it over the committed one.
fn assert_pinned(got: &sim_core::frame::Frame, name: &str) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scene").join(name);
    let want = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|png| sim_core::frame::decode_png(&png).map_err(|e| e.to_string()));
    let near = want.as_ref().is_ok_and(|want| {
        let off = |(a, b): (&u8, &u8)| u64::from(a.abs_diff(*b));
        let total: u64 = want.rgba.iter().zip(&got.rgba).map(off).sum();
        (want.width, want.height) == (got.width, got.height) && total <= got.rgba.len() as u64
    });
    if !near {
        let left = std::env::temp_dir().join(name);
        std::fs::write(&left, sim_core::frame::encode_png(got).expect("png")).expect("left");
        panic!("{} differs ({:?}); the new picture is {}", path.display(), want.err(), left.display());
    }
}

/// One take of a recorded fold: the pictures are the ones `scene_render` draws at the recording's
/// times, closed, half open and open.
#[test]
fn a_take_of_a_recorded_fold_folds_as_the_device_did() {
    crate::table::register_table();
    let _g = fresh();
    if !decodes() {
        return;
    }
    let (mut s, root, c) = folding("rec-fold");
    let _served = c.serve();
    let (out, frames) = folded_take(&mut s, &c, &root.join("a"), json!([{"wait_ms": 2000}]), "software");
    assert_eq!(out["warnings"], json!([]), "{out}");
    let render = |s: &mut Session, extra: Value| {
        let mut p = json!({"device": "p", "platform": "android", "width": 160, "height": 100});
        p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        let out = dispatch(s, "scene_render", &p).expect("render");
        assert_eq!((out["frame"].as_bool(), out["source"].as_str(), &out["warnings"]), (Some(true), Some("recording"), &json!([])));
        crate::scene_view::decode(&out).expect("png")
    };
    let at = |ms: u64| json!({"source": {"recording": c.m.id, "at_ms": ms}});
    let still = |i: usize| sim_core::frame::decode_png(&frames[i]).expect("png");
    for (i, ms) in [(0, 1000), (10, 2000), (20, 3000)] {
        assert_eq!(still(i), render(&mut s, at(ms)), "frame {i}");
    }
    assert!(still(0) != still(10) && still(10) != still(20));
    assert_pinned(&still(10), "fold-half-open.png");
    // The angle the scene keeps isn't the recording's; the call's own wins over it.
    crate::scene::call("scene_set", &json!({"device": "p", "hinge": 30}), Some("p".into())).expect("kept");
    assert_eq!(render(&mut s, at(2000)), still(10));
    let mut asked = at(2000);
    asked["hinge"] = json!(180);
    assert_ne!(render(&mut s, asked), still(10));
    std::fs::remove_dir_all(root).ok();
}

/// The committed recording with the camera script beside it (#6297): an intro that starts on the shut device from the
/// front, swings aside while it opens and ends in front of the inner screen. The camera at each moment of
/// `fold-pixel.intro.camera.json` is what the web player's browser test finds there too.
#[test]
fn a_recorded_fold_with_its_camera_script_is_the_scripted_intro() {
    crate::table::register_table();
    let _g = fresh();
    if !decodes() {
        return;
    }
    let (mut s, root, c) = folding("rec-intro");
    let _served = c.serve();
    let beside = |name: &str| -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-recording/testdata/recordings").join(name);
        serde_json::from_slice(&std::fs::read(path).expect("fixture")).expect("json")
    };
    let (script, moments) = (beside("fold-pixel.intro.json"), beside("fold-pixel.intro.camera.json"));
    // Wherever the scene was left, the script's first step sets the whole camera.
    crate::scene::call("scene_set", &json!({"yaw": -70, "zoom": 1, "pan_x": 0.3, "lens_mm": 24}), None).expect("moved");
    let mut take = |renderer: &str| {
        let dir = root.join(renderer);
        let output = json!({"frames_dir": dir.join("frames"), "fps": 10, "width": 320, "height": 200, "renderer": renderer});
        let source = json!({"recording": c.m.id});
        let out = call_with(&mut s, json!({"script": script, "output": output, "source": source})).expect("record");
        assert_eq!((out["frames"].as_u64(), &out["warnings"]), (Some(36), &json!([])), "{out}");
        take_pngs(&dir)
    };
    {
        let (_r, log) = Registered::new(Ok(()), None);
        take("gpu");
        let log = log.lock().expect("log");
        let cameras: Vec<Vec<f64>> =
            log.iter().filter_map(|l| l.strip_prefix("camera ")).map(|l| serde_json::from_str(l).expect("camera")).collect();
        for m in moments["moments"].as_array().expect("moments") {
            let i = m["t_ms"].as_u64().expect("t_ms") as usize / 100;
            let want = ["yaw", "pitch", "zoom", "pan_x", "pan_y"].map(|k| m[k].as_f64().expect(k));
            let near = cameras[i].iter().zip(want).all(|(is, want)| (is - want).abs() < 1e-3);
            assert!(near, "at {}: {:?}, not {want:?}", m["t_ms"], cameras[i]);
            let fold = format!("fold {i} {} {} ", m["screen"].as_str().expect("screen"), m["hinge"]);
            assert!(log.iter().any(|l| l.starts_with(&fold)), "no `{fold}` in {log:?}");
        }
    }
    let frames = take("software");
    if let Ok(d) = std::env::var("INTRO_DUMP") { for (i, f) in frames.iter().enumerate() { std::fs::write(format!("{d}/{i:02}.png"), f).unwrap(); } }
    // 1.8 s: two thirds into the swing, the hinge at 72 degrees and the inner screen just on.
    let still = sim_core::frame::decode_png(&frames[18]).expect("png");
    assert_pinned(&still, "fold-intro-1800ms.png");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_hinge_step_takes_a_recorded_fold_over_and_a_reset_gives_it_back() {
    crate::table::register_table();
    let _g = fresh();
    if !decodes() {
        return;
    }
    let (mut s, root, c) = folding("rec-fold-step");
    let _served = c.serve();
    let (_r, log) = Registered::new(Ok(()), None);
    let mut folds = |script: Value, dir: &str| {
        log.lock().expect("log").clear();
        folded_take(&mut s, &c, &root.join(dir), script, "gpu");
        let log = log.lock().expect("log");
        log.iter().filter_map(|l| l.strip_prefix("fold ")).map(str::to_owned).collect::<Vec<_>>()
    };
    let plain = folds(json!([{"wait_ms": 1000}]), "plain");
    assert_eq!(plain[..2], ["0 Outer 0 other=false", "1 Outer 9 other=false"], "{plain:?}");
    assert_eq!((plain[5].as_str(), plain[10].as_str()), ("5 Inner 45 other=true", "10 Inner 90 other=true"), "{plain:?}");
    let step = folds(
        json!([{"wait_ms": 500}, {"hinge": 120, "duration_ms": 0}, {"wait_ms": 500}, {"reset": true, "duration_ms": 0}, {"wait_ms": 200}]),
        "step",
    );
    assert_eq!(step[..5], plain[..5]);
    assert_eq!((step[5].as_str(), step[9].as_str()), ("5 Inner 120 other=true", "9 Inner 120 other=true"), "{step:?}");
    assert_eq!((step[10].as_str(), step[12].as_str()), ("10 Inner 90 other=true", "12 Inner 108 other=true"), "{step:?}");
    std::fs::remove_dir_all(root).ok();
}

/// Without the track, without the pictures, or with pictures that don't say their screen: one
/// picture on the glass of the first one's shape, to the byte, with a warning only for the last.
#[test]
fn a_recording_without_its_fold_is_drawn_as_one_picture() {
    crate::table::register_table();
    let _g = fresh();
    if !decodes() {
        return;
    }
    let (mut s, root, mut c) = folding("rec-fold-none");
    let _served = c.serve();
    let mut take = |c: &Copy, dir: &str| folded_take(&mut s, c, &root.join(dir), json!([{"wait_ms": 600}]), "software");
    let (_, fold) = take(&c, "fold");
    let track = c.m.tracks.device_state.clone();
    c.change(|m| m.tracks.device_state = None);
    let (out, no_track) = take(&c, "no-track");
    assert_eq!(out["warnings"], json!([]), "{out}");
    c.change(|m| {
        m.tracks.device_state = track;
        m.video.as_mut().expect("video").pictures.iter_mut().for_each(|p| p.display = None);
    });
    let (out, no_names) = take(&c, "no-names");
    let warning = out["warnings"][0].as_str().expect("a warning");
    assert!(warning.contains("without its fold") && warning.contains("which of the two screens"), "{warning}");
    assert!(no_track == no_names, "drawn the same way");
    assert!(no_track != fold);
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_render_of_a_recording_says_what_is_wrong_with_its_source() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("render-src");
    for (extra, want) in [
        (json!({"source": "live"}), "`source` is {"),
        (json!({"source": {"at_ms": 5}}), "`source.recording` is a recording's id"),
        (json!({"source": {"recording": "rec-1", "from_ms": 5}}), "`source` has no `from_ms`"),
        (json!({"source": {"recording": "rec-1", "at_ms": -1}}), "`source.at_ms` must be a whole number"),
        (json!({"source": {"recording": "rec-none"}, "frame": false}), "leave out `frame` false"),
        (json!({"source": {"recording": "rec-none"}}), "rec-none"),
    ] {
        let mut p = json!({"device": "p", "platform": "android", "width": 160, "height": 100});
        p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        let e = dispatch(&mut s, "scene_render", &p).expect_err("refused");
        assert!(e.contains(want), "{extra}: {e}");
    }
    let body = json!({"body": "pixel_fold", "source": {"recording": "rec-1"}});
    let e = dispatch(&mut s, "scene_render", &body).expect_err("no device");
    assert!(e.contains("`source` is a device's"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

/// A call this process hands to the desktop reads nothing of the recording: the desktop does.
#[test]
fn a_render_handed_to_the_desktop_reads_no_picture_first() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("render-hand-off");
    let p = json!({"device": "p", "platform": "android", "renderer": "gpu", "source": {"recording": "rec-none"}});
    let e = dispatch(&mut s, "scene_render", &p).expect_err("no desktop here");
    assert!(!e.contains("rec-none") && e.contains("desktop"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

/// A take ended while it looks for a picture keeps the frames before it, as one ended between batches.
#[test]
fn a_take_of_a_recorded_fold_ended_mid_batch_keeps_its_frames() {
    crate::table::register_table();
    let _g = fresh();
    if !decodes() {
        return;
    }
    let (mut s, root, c) = folding("rec-fold-cancel");
    let _served = c.serve();
    let (_r, _log) = Registered::new(Ok(()), None);
    // One frame a batch on the GPU: asked before each, and before each decode. Wherever the caller gives up
    // it is a take that stopped, with the frames drawn by then.
    for after in 1..=8 {
        let asked = std::cell::Cell::new(0);
        let hooks = crate::progress::CallHooks {
            canceled: Box::new(move || {
                asked.set(asked.get() + 1);
                asked.get() > after
            }),
            progress: Box::new(|_| {}),
        };
        let dir = root.join(format!("after-{after}"));
        let (out, frames) = crate::progress::with_call_hooks(hooks, || folded_take(&mut s, &c, &dir, json!([{"wait_ms": 3000}]), "gpu"));
        assert_eq!(out["state"], "stopped", "{after}: {out}");
        assert_eq!(Some(frames.len() as u64), out["rendered"].as_u64(), "{after}: {out}");
    }
    std::fs::remove_dir_all(root).ok();
}

/// A take the renderer can't draw reads nothing of the recording first, like `scene_render`.
#[test]
fn a_take_refused_by_its_renderer_reads_no_picture_first() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, root) = session("rec-choose");
    let (_r, _log) = Registered::new(Ok(()), None);
    let output = json!({"frames_dir": root.join("f"), "fps": 10, "width": 160, "height": 100, "renderer": "gpu"});
    let p = json!({"script": [{"f_number": 1.4}], "output": output, "source": {"recording": "rec-none"}});
    let e = call_with(&mut s, p).expect_err("refused");
    assert!(e.contains("depth of field") && !e.contains("rec-none"), "{e}");
    std::fs::remove_dir_all(root).ok();
}
