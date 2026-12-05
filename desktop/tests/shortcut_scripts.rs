//! Keyboard shortcuts driven through the binary's own `--script` replay (#1547), as a smoke run
//! drives them: a `key` step names the key and holds ⌘ with `"cmd": true`, which Rune reports as
//! the platform's primary key (Ctrl with it off macOS). A Windows build replays its own chords
//! (#2015, docs/design/desktop-windows.md "Keyboard"): Alt and an arrow where macOS holds ⌘⌥,
//! as Ctrl+Alt is AltGr there. `--tree-at` writes the element tree after
//! each step. Needs a Vulkan or Metal adapter like `environment_snaps.rs`: CI's desktop-linux job
//! installs Mesa's lavapipe; a host without one says SKIP, unless `SIMEE_REQUIRE_GPU` is set.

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

/// Runs `scene` with `script` and returns the keys of the tree at each of `at` (seconds) and at
/// the end, or `None` with SKIP where there is no GPU adapter.
fn replay(scene: &str, script: Value, at: &[f64]) -> Option<Vec<BTreeSet<String>>> {
    // Tests run in parallel in one process: each replay its own folder.
    static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let run = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("simee-shortcuts-{}-{scene}-{run}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let script_path = dir.join("script.json");
    std::fs::write(&script_path, script.to_string()).expect("script");
    let tree = dir.join("tree.json");
    let times = at.iter().map(f64::to_string).collect::<Vec<_>>().join(",");
    let run = Command::new(env!("CARGO_BIN_EXE_simee-desktop"))
        .args(["--scene", scene, "--script"])
        .arg(&script_path)
        .arg("--tree")
        .arg(&tree)
        .args(["--tree-at", &times])
        .output()
        .expect("the binary starts");
    let trees = run.status.success().then(|| {
        let mut trees: Vec<_> = (0..at.len()).map(|i| keys(&dir.join(format!("tree.{i}.json")))).collect();
        trees.push(keys(&tree));
        trees
    });
    if trees.is_none() {
        let err = String::from_utf8_lossy(&run.stderr);
        assert!(
            err.contains("no GPU adapter") && std::env::var_os("SIMEE_REQUIRE_GPU").is_none(),
            "{scene}: --script failed ({}): {err}",
            run.status
        );
        eprintln!("SKIP {scene}: no GPU adapter");
    }
    let _ = std::fs::remove_dir_all(&dir);
    trees
}

/// A key step focusing the split pane toward `arrow`: ⌘⌥ and the arrow, Alt and the arrow on
/// Windows.
fn focus_step(t: f64, arrow: &str) -> Value {
    if cfg!(windows) {
        serde_json::json!({"t": t, "type": "key", "name": arrow, "alt": true})
    } else {
        serde_json::json!({"t": t, "type": "key", "name": arrow, "cmd": true, "alt": true})
    }
}

/// ⌘D (Ctrl+D) splits the stage and focuses the new pane on the right; ⌘⌥← and ⌘⌥→ (Alt+Left and
/// Alt+Right on Windows) move the focus. The focused pane is the stage's `device-screen`; another
/// pane with a running device draws its own `pane-screen-<id>`.
#[test]
fn command_d_splits_the_stage_and_command_option_arrows_move_focus() {
    let script = serde_json::json!([
        {"t": 0.2, "type": "key", "name": "d", "cmd": true},
        focus_step(0.5, "Left"),
        focus_step(0.8, "Right"),
    ]);
    let Some(trees) = replay("demo", script, &[0.1, 0.4, 0.7]) else { return };
    let [before, split, left, right] = trees.as_slice() else { panic!("four trees") };
    // The panes' keys, for a failure's message.
    let panes = |t: &BTreeSet<String>| t.iter().filter(|k| k.starts_with("pane-") || k.starts_with("split")).cloned().collect::<Vec<_>>();
    assert!(!before.contains("split-root"), "one pane before ⌘D");
    assert!(split.contains("split-root") && split.contains("pane-2"), "⌘D splits: {:?}", panes(split));
    assert!(split.contains("pane-screen-1"), "the new pane is focused, so pane 1 draws its own screen");
    assert!(left.contains("pane-screen-2") && !left.contains("pane-screen-1"), "⌘⌥← focuses pane 1: {:?}", panes(left));
    assert!(right.contains("pane-screen-1") && !right.contains("pane-screen-2"), "⌘⌥→ focuses pane 2: {:?}", panes(right));
}

/// The device list's toggle: ⌘⌥S, Ctrl+Shift+S on Windows, where Ctrl+Alt+S is what AltGr+S
/// sends (ś on a Polish layout) and leaves the list where it is.
#[test]
fn the_device_list_toggle_hides_it_with_the_hosts_chord() {
    let script = if cfg!(windows) {
        serde_json::json!([
            {"t": 0.2, "type": "key", "name": "s", "cmd": true, "alt": true},
            {"t": 0.5, "type": "key", "name": "s", "cmd": true, "shift": true},
        ])
    } else {
        serde_json::json!([
            {"t": 0.2, "type": "key", "name": "s", "cmd": true, "shift": true},
            {"t": 0.5, "type": "key", "name": "s", "cmd": true, "alt": true},
        ])
    };
    let Some(trees) = replay("demo", script, &[0.1, 0.4]) else { return };
    let [before, other, after] = trees.as_slice() else { panic!("three trees") };
    assert!(before.contains("device-list"), "the demo shows the device list");
    assert!(other.contains("device-list"), "the other host's chord leaves it");
    assert!(!after.contains("device-list"), "the host's chord hides it");
}
