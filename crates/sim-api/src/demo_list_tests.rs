#![allow(clippy::unwrap_used)]

use super::*;

const CLIP: &str = "feature: scene/spin\ntitle: A phone turns\nbenchmark: Boot\ncaption: Boots in 9.5 s.\nduration_s: 8\nsteps:\n  - {at_s: 1, target: scene, action: spin}\n";

fn tree() -> sim_core::scratch::Scratch {
    let t = sim_core::scratch::Scratch::new("demo-list");
    std::fs::create_dir_all(t.path().join("demos/scene")).unwrap();
    std::fs::create_dir_all(t.path().join("docs")).unwrap();
    std::fs::write(t.path().join("docs/benchmarks.md"), "| [Boot](#b) | 9.5 s | 2026-11-24 | `x` |\n").unwrap();
    std::fs::write(t.path().join("demos/scene/spin.yaml"), CLIP).unwrap();
    t
}

#[test]
fn lists_each_clip_with_feature_duration_and_needs() {
    let t = tree();
    let out = list(&t.path().join("demos"), &t.path().join("docs/benchmarks.md")).unwrap();
    assert_eq!(out["invalid"], 0);
    let c = &out["clips"][0];
    assert_eq!(
        (c["path"].as_str(), c["feature"].as_str(), c["duration_s"].as_f64()),
        (Some("demos/scene/spin.yaml"), Some("scene/spin"), Some(8.0))
    );
    assert_eq!(c["needs"], json!(["synthetic"]));
    assert_eq!(c["synthetic"], true);
}

#[test]
fn a_bad_clip_is_listed_with_its_error_not_dropped() {
    let t = tree();
    std::fs::write(t.path().join("demos/scene/bad.yaml"), CLIP.replace("9.5", "77").replace("scene/spin", "scene/bad")).unwrap();
    let out = list(&t.path().join("demos"), &t.path().join("docs/benchmarks.md")).unwrap();
    assert_eq!(out["invalid"], 1);
    assert_eq!(out["clips"][0]["path"], "demos/scene/bad.yaml");
    assert!(out["clips"][0]["error"].as_str().unwrap().contains("77"));
}

#[test]
fn a_missing_directory_or_benchmarks_file_is_an_error() {
    let t = tree();
    assert!(list(&t.path().join("none"), &t.path().join("docs/benchmarks.md")).is_err());
    assert!(list(&t.path().join("demos"), &t.path().join("none.md")).is_err());
}

#[test]
fn the_default_benchmarks_file_sits_beside_demos() {
    let t = tree();
    let mut s = crate::methods::Session::default();
    let out = call(&mut s, "demo_list", &json!({"dir": t.path().join("demos").to_str().unwrap()})).unwrap();
    assert_eq!(out["clips"].as_array().unwrap().len(), 1);
}

/// The clips this repository ships pass every check, so a caption can't quote a number no benchmark row holds.
#[test]
fn the_shipped_clips_are_valid() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = list(&root.join("demos"), &root.join("docs/benchmarks.md")).unwrap();
    let clips = out["clips"].as_array().unwrap();
    assert_eq!(out["invalid"], 0, "{out:#}");
    let needs = |n: &str| clips.iter().any(|c| c["needs"].as_array().unwrap().iter().any(|v| v == n));
    assert!(needs("synthetic") && needs("ios-simulator") && needs("android-emulator"), "one clip of each kind: {out:#}");
}

#[test]
fn an_unreadable_clip_is_listed_with_its_error_and_links_are_skipped() {
    let t = tree();
    std::fs::write(t.path().join("demos/scene/binary.yaml"), [0xff, 0xfe, 0x00]).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(t.path().join("demos/scene/spin.yaml"), t.path().join("demos/scene/link.yaml")).unwrap();
        std::os::unix::fs::symlink(t.path().join("demos/scene"), t.path().join("demos/linked")).unwrap();
    }
    let out = list(&t.path().join("demos"), &t.path().join("docs/benchmarks.md")).unwrap();
    let clips = out["clips"].as_array().unwrap();
    assert_eq!(clips.len(), 2, "{out:#}");
    assert_eq!(clips[0]["path"], "demos/scene/binary.yaml");
    assert!(clips[0]["error"].as_str().unwrap().contains("UTF-8"));
    assert_eq!(out["invalid"], 1);
}

#[test]
fn a_relative_dir_and_no_dir_resolve_from_the_working_directory() {
    // `cargo test` runs from the crate's directory: the repository's clips are two levels up.
    let mut s = crate::methods::Session::default();
    let out = call(&mut s, "demo_list", &json!({"dir": "../../demos"})).unwrap();
    assert_eq!(out["invalid"], 0, "{out:#}");
    assert!(out["dir"].as_str().unwrap().starts_with('/') || cfg!(windows));
    // No `dir` is `demos` here, which this crate has none of: a clear error, not a refused relative path.
    let e = call(&mut s, "demo_list", &json!({})).unwrap_err();
    assert!(e.contains("demos"), "{e}");
    assert!(!e.contains("absolute"), "{e}");
}

#[cfg(unix)]
#[test]
fn an_area_that_cannot_be_read_is_listed_with_its_error() {
    use std::os::unix::fs::PermissionsExt;
    let t = tree();
    let area = t.path().join("demos/locked");
    std::fs::create_dir(&area).unwrap();
    std::fs::write(area.join("a.yaml"), CLIP).unwrap();
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&area).is_ok();
    let out = list(&t.path().join("demos"), &t.path().join("docs/benchmarks.md")).unwrap();
    std::fs::set_permissions(&area, std::fs::Permissions::from_mode(0o755)).unwrap();
    if readable {
        return; // running as root: the mode holds nothing back
    }
    assert_eq!(out["invalid"], 1, "{out:#}");
    let c = out["clips"].as_array().unwrap().iter().find(|c| c["path"] == "demos/locked").expect("the area's entry");
    assert!(c["error"].as_str().unwrap().contains("locked"));
}

#[test]
fn a_dir_ending_in_dotdot_is_the_directory_it_reaches() {
    let t = tree();
    let mut s = crate::methods::Session::default();
    let dir = t.path().join("demos/scene/..");
    let out = call(&mut s, "demo_list", &json!({"dir": dir.to_str().unwrap()})).unwrap();
    assert_eq!(out["clips"][0]["path"], "demos/scene/spin.yaml");
    assert_eq!(out["invalid"], 0, "{out:#}");
}

#[test]
fn an_action_that_is_no_method_is_listed_as_invalid() {
    let t = tree();
    let bad = CLIP.replace("scene/spin", "scene/bad").replace("target: scene, action: spin", "target: device, action: no_such_method");
    // A device step needs a device in the setup.
    let bad = bad.replace(
        "steps:",
        "setup:\n  devices:\n    - {id: p, platform: android, fixture: \"scene:fixtures\"}\nneeds: [android-emulator]\nsteps:",
    );
    std::fs::write(t.path().join("demos/scene/bad.yaml"), bad).unwrap();
    let out = list(&t.path().join("demos"), &t.path().join("docs/benchmarks.md")).unwrap();
    assert_eq!(out["invalid"], 1);
    assert!(out["clips"][0]["error"].as_str().unwrap().contains("`no_such_method` is not an API method"), "{out}");
    assert!(out["clips"][1]["error"].is_null(), "the real `spin` scene step passes: {out}");
    // The same clip with a real method is fine.
    let ok = std::fs::read_to_string(t.path().join("demos/scene/bad.yaml")).unwrap().replace("no_such_method", "tap");
    std::fs::write(t.path().join("demos/scene/bad.yaml"), ok).unwrap();
    assert_eq!(list(&t.path().join("demos"), &t.path().join("docs/benchmarks.md")).unwrap()["invalid"], 0);
}
