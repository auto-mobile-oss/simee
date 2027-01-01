#![allow(clippy::unwrap_used)]

use super::*;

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
            {"at_ms": 500, "spin": 1, "duration_ms": 3000, "ease": "in_out_cubic"},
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

/// The quarter turns and yaw degrees the plan's actions set, in order.
fn turns(script: &Value) -> (Vec<i64>, Vec<f64>) {
    let plan = timeline::plan(&timeline::parse(script).unwrap(), Some(DEVICE)).unwrap();
    let get = |k: &str| plan.actions.iter().filter_map(|a| a.params.get(k)).collect::<Vec<_>>();
    (get("spin").iter().map(|v| v.as_i64().unwrap()).collect(), get("yaw").iter().map(|v| v.as_f64().unwrap()).collect())
}

#[test]
fn a_spin_in_degrees_turns_that_many_degrees_not_that_many_quarters() {
    for (deg, quarters) in [(90, 1), (180, 2), (360, 4), (-90, -1), (0, 0)] {
        let y = SPIN.replace("degrees: 90", &format!("degrees: {deg}"));
        let (spins, _) = turns(&script_of(&clip(&y)).unwrap());
        assert_eq!(spins, [quarters], "{deg} degrees");
        assert_eq!(spins[0] * 90, deg, "the total rotation is the clip's degrees");
    }
    for bad in ["45", "100", "90.5"] {
        let e = script_of(&clip(&SPIN.replace("degrees: 90", &format!("degrees: {bad}")))).unwrap_err();
        assert!(e.contains("step 1") && e.contains("turns in quarters") && e.contains("multiple of 90"), "{bad}: {e}");
    }
}

#[test]
fn a_yaw_in_degrees_is_passed_through() {
    let (spins, yaws) = turns(&script_of(&clip(&SPIN.replace("action: spin", "action: yaw"))).unwrap());
    assert!(spins.is_empty());
    assert_eq!(yaws, [90.0]);
}

#[test]
fn the_shipped_spin_clip_turns_the_body_ninety_degrees() {
    let text = std::fs::read_to_string(format!("{}/../../demos/scene/spin.yaml", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let (spins, yaws) = turns(&script_of(&clip(&text)).unwrap());
    assert!(spins.is_empty(), "the clip turns the body in the 3D view, not the screen in its plane");
    assert_eq!(yaws, [90.0]);
}

#[test]
fn qualities_are_draft_and_final() {
    assert_eq!(quality_of(&json!({})).unwrap().name, "final");
    assert_eq!(quality_of(&json!({"quality": "draft"})).unwrap().size, (320, 180));
    assert!(quality_of(&json!({"quality": "ultra"})).unwrap_err().contains("\"draft\" or \"final\""));
}

// These tests drive sessions built by `methods::tests`, which need Unix sockets.
#[cfg(unix)]
mod session {
    use super::*;
    use crate::methods::dispatch;

    fn repo(p: &str) -> String {
        format!("{}/../../{p}", env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn a_clip_that_needs_a_device_or_macos_is_refused_naming_what_it_needs() {
        crate::table::register_table();
        let (mut s, root) = crate::methods::tests::short_android_session("demo-render-needs");
        for (file, want) in
            [("demos/net/shaping.yaml", "needs macos, ios-simulator"), ("demos/android/frames.yaml", "needs android-emulator")]
        {
            let e =
                dispatch(&mut s, "demo_render", &json!({"clip": repo(file), "out": root.join("o.mp4"), "quality": "draft"})).unwrap_err();
            assert!(e.contains(want) && e.contains("renders only a clip that needs no device"), "{file}: {e}");
        }
        assert!(!root.join("o.mp4").exists());
        let e = dispatch(&mut s, "demo_render", &json!({"out": "o.mp4"})).unwrap_err();
        assert!(e.contains("give `clip`"), "{e}");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn out_must_be_a_new_mp4_unless_overwrite_is_asked() {
        crate::table::register_table();
        let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut s, root) = crate::methods::tests::short_android_session("demo-render-out");
        let clip = repo("demos/scene/spin.yaml");
        let e = dispatch(&mut s, "demo_render", &json!({"clip": clip, "out": root.join("o.webm")})).unwrap_err();
        assert!(e.contains("an .mp4 file"), "{e}");
        // The clip itself is a file that exists.
        let e = dispatch(&mut s, "demo_render", &json!({"clip": clip, "out": clip})).unwrap_err();
        assert!(e.contains("an .mp4 file"), "{e}");
        let taken = root.join("taken.mp4");
        std::fs::write(&taken, b"keep").unwrap();
        let e = dispatch(&mut s, "demo_render", &json!({"clip": clip, "out": taken, "quality": "draft"})).unwrap_err();
        assert!(e.contains("exists") && e.contains("overwrite"), "{e}");
        assert_eq!(std::fs::read(&taken).unwrap(), b"keep");
        let r =
            dispatch(&mut s, "demo_render", &json!({"clip": clip, "out": taken, "quality": "draft", "overwrite": true, "dry_run": true}));
        assert_eq!(r.unwrap()["state"], "planned");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_clip_with_an_unknown_action_is_refused() {
        crate::table::register_table();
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
        crate::table::register_table();
        let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut s, root) = crate::methods::tests::short_android_session("demo-render-dry");
        let out = root.join("o.mp4");
        let r = dispatch(
            &mut s,
            "demo_render",
            &json!({"clip": repo("demos/scene/spin.yaml"), "out": out, "quality": "draft", "dry_run": true}),
        )
        .unwrap();
        assert_eq!(
            (r["state"].as_str(), r["frames"].as_u64(), r["fps"].as_u64(), r["duration_ms"].as_u64()),
            (Some("planned"), Some(8 * 15 + 1), Some(15), Some(8000))
        );
        assert_eq!((r["width"].as_u64(), r["height"].as_u64(), r["renderer"].as_str()), (Some(320), Some(180), Some("software")));
        assert!(!out.exists());
        std::fs::remove_dir_all(root).ok();
    }

    /// Samples and their summed duration in timescale ticks, read from every `moof`'s `trun`.
    #[cfg(all(target_os = "linux", feature = "openh264"))]
    fn samples_of(mp4: &[u8]) -> (u64, u64) {
        let u32_at = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        // The boxes of `b`: (type, payload).
        fn boxes(b: &[u8]) -> Vec<([u8; 4], &[u8])> {
            let (mut out, mut at) = (Vec::new(), 0);
            while at + 8 <= b.len() {
                let size = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
                out.push((b[at + 4..at + 8].try_into().unwrap(), &b[at + 8..at + size]));
                at += size;
            }
            out
        }
        let (mut n, mut ticks) = (0, 0);
        for (_, moof) in boxes(mp4).into_iter().filter(|(t, _)| t == b"moof") {
            for (_, traf) in boxes(moof).into_iter().filter(|(t, _)| t == b"traf") {
                for (_, trun) in boxes(traf).into_iter().filter(|(t, _)| t == b"trun") {
                    assert_eq!(u32_at(trun, 0) & 0xff_ffff, 0x701, "offset, duration, size, flags");
                    let count = u32_at(trun, 4) as usize;
                    for i in 0..count {
                        ticks += u64::from(u32_at(trun, 12 + 12 * i));
                    }
                    n += count as u64;
                }
            }
        }
        (n, ticks)
    }

    #[cfg(all(target_os = "linux", feature = "openh264"))]
    #[test]
    fn the_spin_clip_renders_to_an_mp4_of_its_duration_and_the_same_bytes_again() {
        crate::table::register_table();
        let _g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut s, root) = crate::methods::tests::short_android_session("demo-render-spin");
        let mut bytes = Vec::new();
        for name in ["a.mp4", "b.mp4"] {
            let out = root.join(name);
            let r =
                dispatch(&mut s, "demo_render", &json!({"clip": repo("demos/scene/spin.yaml"), "out": out, "quality": "draft"})).unwrap();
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
        // 121 frames at 15 fps: the clip's 8 s up to the last frame's own duration, which the muxer sets (at most one frame, 1/15 s).
        let (samples, ticks) = samples_of(&bytes[0]);
        assert_eq!(samples, 121);
        let rate = u64::from(sim_recording::fmp4::TIMESCALE);
        assert!((8 * rate..=121 * rate / 15).contains(&ticks), "{ticks} ticks of {rate} a second");
        // The file is a fragmented MP4 whose samples are the clip's frames at its rate.
        let ftyp = &bytes[0][4..8];
        assert_eq!(ftyp, b"ftyp");
        let count = |tag: &[u8; 4]| bytes[0].windows(4).filter(|w| *w == tag).count();
        assert!(count(b"moof") >= 4, "a keyframe every 2 s over 8 s is at least four fragments");
        std::fs::remove_dir_all(root).ok();
    }
}
