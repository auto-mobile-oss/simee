//! #1362: a pop-out window, opened at run time with `rune::open_window`, captured headless through
//! the binary's own `--window`, `--snap` and `--tree` (anomalyco/rune#3094): the `popped` scene
//! pops the demo's iPhone out, and `--window popout-1-1` (`popout::native_key`) captures that
//! window rather than the main one. Needs a Vulkan or Metal adapter like `environment_snaps.rs`:
//! a host without one says SKIP, unless `SIMEE_REQUIRE_GPU` is set.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// Every element key in a `--tree` file.
fn keys(path: &Path) -> BTreeSet<String> {
    fn walk(v: &Value, out: &mut BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                if let Some(Value::String(k)) = m.get("key") {
                    out.insert(k.clone());
                }
                m.values().for_each(|v| walk(v, out));
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let tree: Value = serde_json::from_slice(&std::fs::read(path).expect("tree")).expect("tree JSON");
    let mut out = BTreeSet::new();
    walk(&tree, &mut out);
    out
}

/// The `popped` scene's snapshot and tree keys, of `window` (the main one without), or `None`
/// with SKIP where there is no GPU adapter.
fn capture(window: Option<&str>) -> Option<(Vec<u8>, BTreeSet<String>)> {
    let dir = std::env::temp_dir().join(format!("simee-popoutsnap-{}-{}", std::process::id(), window.unwrap_or("main")));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let (png, tree) = (dir.join("shot.png"), dir.join("tree.json"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_simee-desktop"));
    cmd.args(["--scene", "popped", "--snap"]).arg(&png).arg("--tree").arg(&tree);
    if let Some(w) = window {
        cmd.args(["--window", w]);
    }
    let run = cmd.output().expect("the binary starts");
    let out = (run.status.success() && png.exists() && tree.exists()).then(|| (std::fs::read(&png).expect("png"), keys(&tree)));
    if out.is_none() {
        let err = String::from_utf8_lossy(&run.stderr);
        assert!(
            err.contains("no GPU adapter") && std::env::var_os("SIMEE_REQUIRE_GPU").is_none(),
            "{window:?}: capture failed ({}): {err}",
            run.status
        );
        eprintln!("SKIP {window:?}: no GPU adapter");
    }
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// The PNG's width and height, from its header.
fn png_size(png: &[u8]) -> (u32, u32) {
    assert_eq!(&png[1..4], b"PNG", "a PNG");
    let be = |i: usize| u32::from_be_bytes([png[i], png[i + 1], png[i + 2], png[i + 3]]);
    (be(16), be(20))
}

#[test]
fn a_pop_out_is_captured_headless_through_its_window_key() {
    let Some((popped, popped_keys)) = capture(Some("popout-1-1")) else { return };
    let Some((main, main_keys)) = capture(None) else { return };
    // The pop-out's own view: its window, screen and Pop Back In, none of the main window's list.
    for key in ["popout-window", "popout-screen", "popin-button"] {
        assert!(popped_keys.contains(key), "the pop-out's {key}: {popped_keys:?}");
        assert!(!main_keys.contains(key), "not the main window's {key}");
    }
    assert!(main_keys.contains("device-list") && !popped_keys.contains("device-list"), "the list is the main window's");
    // At its own size, a phone's shape: taller than wide, unlike the main window.
    let (pw, ph) = png_size(&popped);
    let (mw, mh) = png_size(&main);
    assert!(ph > pw, "the pop-out is phone-shaped: {pw}x{ph}");
    assert!(mw > mh, "the main window is wide: {mw}x{mh}");
}

/// A key no window opens under is an error, not the main window's capture.
#[test]
fn a_window_key_never_opened_fails() {
    let dir = std::env::temp_dir().join(format!("simee-popoutsnap-missing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let png = dir.join("shot.png");
    let run = Command::new(env!("CARGO_BIN_EXE_simee-desktop"))
        .args(["--scene", "demo", "--window", "popout-9-9", "--snap"])
        .arg(&png)
        .output()
        .expect("the binary starts");
    let err = String::from_utf8_lossy(&run.stderr);
    let _ = std::fs::remove_dir_all(&dir);
    if err.contains("no GPU adapter") && std::env::var_os("SIMEE_REQUIRE_GPU").is_none() {
        eprintln!("SKIP: no GPU adapter");
        return;
    }
    assert!(!run.status.success(), "no pop-out opened: {err}");
}
