//! #3006: a reel take renders UI text in Selawik (sans) and Cascadia Mono (mono) on any host. The
//! spec side (which families a take names under each look) is unit-tested in `type_ramp`; this is
//! the renderer: a headless `--scene-script` run of the `demo` scene, whose sidebar is text on a
//! flat panel, must draw the same bytes every time and on every host, and differ from the same
//! frame outside a take (which draws the host look's own fonts). The hash pins the bytes: CI's
//! x86_64 Linux job (lavapipe) checks the exact value. Needs a Vulkan or Metal adapter: a host
//! without one says SKIP, unless `SIMEE_REQUIRE_GPU` is set.

use std::path::Path;
use std::process::Command;

/// The sidebar's box in pixels at scale 1 on the `demo` scene's 1340 x 870 frame: the device list
/// and its footer, all text and small icons on the sidebar's flat fill.
const SIDEBAR: [usize; 4] = [0, 0, 240, 640];

/// The frame's width, which `--scale 1` fixes.
const WIDTH: usize = 1340;

/// FNV-1a over the sidebar's RGBA bytes, row by row, as measured on x86_64 Linux with Mesa's
/// lavapipe (the bottom group gained the Health entry in #2382 and the Failures page in #3743, which folded it under "Host pages", and #3613's Rune pin draws text with Rune's own renderer, so the value moved). Another GPU or CPU architecture may round differently, so only that target asserts
/// it; the take-equals-take and take-differs-from-window checks run everywhere.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const TAKE_SIDEBAR_HASH: u64 = 0xc7b9_0a95_0b7d_d466;

/// A PNG's RGBA bytes and size.
fn rgba(path: &Path) -> (Vec<u8>, usize) {
    let mut r = png::Decoder::new(std::fs::File::open(path).expect("png")).read_info().expect("header");
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).expect("frame");
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => panic!("unexpected color type {other:?}"),
    };
    (rgba, info.width as usize)
}

/// The hash of the sidebar's bytes in a frame.
fn sidebar_hash(path: &Path) -> u64 {
    let (px, w) = rgba(path);
    assert_eq!(w, WIDTH, "--scale 1 gives the window's own width");
    let [x0, y0, x1, y1] = SIDEBAR;
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for y in y0..y1 {
        for b in &px[(y * w + x0) * 4..(y * w + x1) * 4] {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// Renders one frame of `demo` into `dir`, as a take when `script` is set. False with no GPU.
fn render(dir: &Path, script: Option<&Path>) -> bool {
    std::fs::create_dir_all(dir).expect("temp dir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_simee-desktop"));
    cmd.args(["--scene", "demo"]);
    if let Some(script) = script {
        cmd.arg("--scene-script").arg(script);
    }
    let run = cmd
        .arg("--out")
        .arg(dir)
        .args(["--frames", "1", "--fps", "10", "--scale", "1"])
        .env("SIMEE_VIEW", "3d")
        .output()
        .expect("the binary starts");
    let wrote = run.status.success() && dir.join("frame_0000.png").exists();
    if !wrote {
        let err = String::from_utf8_lossy(&run.stderr);
        assert!(err.contains("no GPU adapter") && std::env::var_os("SIMEE_REQUIRE_GPU").is_none(), "--out failed ({}): {err}", run.status);
        eprintln!("SKIP: no GPU adapter");
    }
    wrote
}

#[test]
fn a_takes_text_is_the_same_bytes_every_time_and_not_the_windows() {
    let dir = std::env::temp_dir().join(format!("simee-take-fonts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let script = dir.join("take.json");
    std::fs::write(&script, r#"[{"wait_ms": 100}]"#).expect("script");
    let (a, b, window) = (dir.join("a"), dir.join("b"), dir.join("window"));
    if !(render(&a, Some(&script)) && render(&b, Some(&script)) && render(&window, None)) {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let first = sidebar_hash(&a.join("frame_0000.png"));
    assert_eq!(first, sidebar_hash(&b.join("frame_0000.png")), "two takes draw the same text");
    assert_ne!(first, sidebar_hash(&window.join("frame_0000.png")), "a take draws Selawik, the window its own fonts");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    assert_eq!(first, TAKE_SIDEBAR_HASH, "the take's text bytes changed: {first:#018x}");
    let _ = std::fs::remove_dir_all(&dir);
}
