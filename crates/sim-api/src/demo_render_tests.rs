#![allow(clippy::unwrap_used)]

use super::*;
use crate::methods::dispatch;

fn repo(p: &str) -> String {
    format!("{}/../../{p}", env!("CARGO_MANIFEST_DIR"))
}

fn clip(yaml: &str) -> Clip {
    Clip::parse(yaml).unwrap()
}

const SPIN: &str = "feature: scene/spin\ntitle: t\ncaption: c\nduration_s: 6\nsteps:\n  - {at_s: 0.5, target: scene, action: spin, with: {degrees: 90, duration_ms: 3000, ease: in_out_cubic}}\n  - {at_s: 4, target: scene, action: focus, with: {duration_ms: 1000}}\n  - {at_s: 5, target: scene, action: flip}\n";

#[test]
fn scene_steps_become_a_script_that_runs_the_clips_duration() {
    let script = script_of(&clip(SPIN)).unwrap();
    assert_eq!(script["device"], DEVICE);
    assert_eq!(
        script["steps"],
        json!([
            {"at_ms": 500, "spin": 90, "duration_ms": 3000, "ease": "in_out_cubic"},
            {"at_ms": 4000, "focus": "screen", "duration_ms": 1000},
            {"at_ms": 5000, "flip": true},
            {"at_ms": 6000, "wait_ms": 0},
        ])
    );
    let plan = timeline::plan(&timeline::parse(&script).unwrap(), Some(DEVICE)).unwrap();
    assert_eq!(plan.total_ms, 6000, "the pause at the end holds the picture to duration_s");
    let e = script_of(&clip(&SPIN.replace("action: flip", "action: zoom"))).unwrap_err();
    assert!(e.contains("step 3") && e.contains("`zoom` needs a `value`"), "{e}");
}

#[test]
fn qualities_are_draft_and_final() {
    assert_eq!(quality_of(&json!({})).unwrap().name, "final");
    assert_eq!(quality_of(&json!({"quality": "draft"})).unwrap().size, (320, 180));
    assert!(quality_of(&json!({"quality": "ultra"})).unwrap_err().contains("\"draft\" or \"final\""));
}

#[test]
fn a_clip_that_needs_a_device_or_macos_is_refused_naming_what_it_needs() {
    let (mut s, root) = crate::methods::tests::short_android_session("demo-render-needs");
    for (file, want) in [("demos/net/shaping.yaml", "needs macos, ios-simulator"), ("demos/android/frames.yaml", "needs android-emulator")]
    {
        let e = dispatch(&mut s, "demo_render", &json!({"clip": repo(file), "out": root.join("o.mp4"), "quality": "draft"})).unwrap_err();
        assert!(e.contains(want) && e.contains("renders only a clip that needs no device"), "{file}: {e}");
    }
    assert!(!root.join("o.mp4").exists());
    let e = dispatch(&mut s, "demo_render", &json!({"out": "o.mp4"})).unwrap_err();
    assert!(e.contains("give `clip`"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_clip_with_an_unknown_action_is_refused() {
    let (mut s, root) = crate::methods::tests::short_android_session("demo-render-action");
    let dir = root.join("demos/scene");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/benchmarks.md"), "").unwrap();
    std::fs::write(dir.join("bad.yaml"), SPIN.replace("scene/spin", "scene/bad").replace("action: flip", "action: wobble")).unwrap();
    let e = dispatch(&mut s, "demo_render", &json!({"clip": dir.join("bad.yaml"), "out": root.join("o.mp4")})).unwrap_err();
    assert!(e.contains("step 3") && e.contains("`wobble` is not a scene step"), "{e}");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_dry_run_plans_the_spin_clip_and_writes_nothing() {
    let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut s, root) = crate::methods::tests::short_android_session("demo-render-dry");
    let out = root.join("o.mp4");
    let r =
        dispatch(&mut s, "demo_render", &json!({"clip": repo("demos/scene/spin.yaml"), "out": out, "quality": "draft", "dry_run": true}))
            .unwrap();
    assert_eq!(
        (r["state"].as_str(), r["frames"].as_u64(), r["fps"].as_u64(), r["duration_ms"].as_u64()),
        (Some("planned"), Some(8 * 15 + 1), Some(15), Some(8000))
    );
    assert_eq!((r["width"].as_u64(), r["height"].as_u64(), r["renderer"].as_str()), (Some(320), Some(180), Some("software")));
    assert!(!out.exists());
    std::fs::remove_dir_all(root).ok();
}

#[cfg(all(any(target_os = "linux", target_os = "windows"), feature = "openh264"))]
#[test]
fn the_spin_clip_renders_to_an_mp4_of_its_duration_and_the_same_bytes_again() {
    let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut s, root) = crate::methods::tests::short_android_session("demo-render-spin");
    let mut bytes = Vec::new();
    for name in ["a.mp4", "b.mp4"] {
        let out = root.join(name);
        let r = dispatch(&mut s, "demo_render", &json!({"clip": repo("demos/scene/spin.yaml"), "out": out, "quality": "draft"})).unwrap();
        assert_eq!(
            (r["state"].as_str(), r["rendered"].as_u64(), r["clip"].as_str()),
            (Some("finished"), Some(121), Some("scene/spin")),
            "{r}"
        );
        assert_eq!(r["duration_ms"].as_u64(), Some(8000), "{r}");
        bytes.push(std::fs::read(&out).unwrap());
    }
    assert_eq!(
        bytes[0].len() as u64,
        dispatch(&mut s, "demo_render", &json!({"clip": repo("demos/scene/spin.yaml"), "out": root.join("c.mp4"), "quality": "draft"}))
            .unwrap()["bytes"]
            .as_u64()
            .unwrap()
    );
    assert_eq!(bytes[0], bytes[1], "the same clip renders the same file");
    // The file is a fragmented MP4 whose samples are the clip's frames at its rate.
    let ftyp = &bytes[0][4..8];
    assert_eq!(ftyp, b"ftyp");
    let count = |tag: &[u8; 4]| bytes[0].windows(4).filter(|w| *w == tag).count();
    assert!(count(b"moof") >= 4, "a keyframe every 2 s over 8 s is at least four fragments");
    std::fs::remove_dir_all(root).ok();
}
