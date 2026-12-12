//! #2163: a headless `--frames` capture shows for frame N the content for time N, every time,
//! however late that content arrives. The `playback-late` scene plays a recording at 10 fps whose
//! frames decode on the session's own thread, each 25 to 85 ms late; the binary adds `--settle`
//! to a capture, and Rune holds each frame at its virtual time until the desktop's `settle_ready`
//! says the recording's frame for that time is on screen. Two runs give the same PNGs. Needs a
//! Vulkan or Metal adapter, as `sheet_snaps.rs` does: a host without one says SKIP, unless
//! `SIMEE_REQUIRE_GPU` is set.

use std::path::{Path, PathBuf};
use std::process::Command;

/// `player.rs`' `LATE_COLORS`: frame `n` of the scene's recording is filled with `n % 6`'s.
const LATE_COLORS: [[u8; 3]; 6] = [[230, 30, 30], [30, 200, 60], [40, 70, 230], [240, 220, 30], [220, 40, 220], [30, 210, 220]];

/// Frames captured: 0.0 s to 0.6 s at 10 fps, one recording frame each.
const FRAMES: usize = 7;

/// A pixel within this of a color, in every channel, is that color.
const NEAR: i32 = 24;

/// Renders `playback-late` into `dir`: `--out` frames, `frame_0000.png` on. False with no GPU.
fn capture(dir: &Path, extra: &[&str]) -> bool {
    std::fs::create_dir_all(dir).expect("temp dir");
    let run = Command::new(env!("CARGO_BIN_EXE_simee-desktop"))
        .args(["--scene", "playback-late", "--out"])
        .arg(dir)
        .args(["--frames", &FRAMES.to_string(), "--fps", "10", "--scale", "1"])
        .args(extra)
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

/// A PNG's RGBA bytes.
fn rgba(path: &Path) -> Vec<u8> {
    let mut r = png::Decoder::new(std::fs::File::open(path).expect("png")).read_info().expect("header");
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).expect("frame");
    match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => panic!("unexpected color type {other:?}"),
    }
}

/// Which recording frame a capture shows: the [`LATE_COLORS`] entry most of its pixels are,
/// when it covers a real share of the picture (the recording's frame fills most of the stage);
/// none while the stage says the recording is opening.
fn shown(rgba: &[u8]) -> Option<usize> {
    let mut counts = [0usize; LATE_COLORS.len()];
    for p in rgba.as_chunks::<4>().0 {
        if let Some(i) = LATE_COLORS.iter().position(|c| (0..3).all(|k| (i32::from(p[k]) - i32::from(c[k])).abs() <= NEAR)) {
            counts[i] += 1;
        }
    }
    let (best, n) = counts.iter().copied().enumerate().max_by_key(|&(_, n)| n)?;
    (n * 20 > rgba.len() / 4).then_some(best)
}

fn frames(dir: &Path) -> Vec<Vec<u8>> {
    (0..FRAMES).map(|k| rgba(&dir.join(format!("frame_{k:04}.png")))).collect()
}

fn temp(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("simee-settle-frames-{}-{tag}", std::process::id()))
}

#[test]
fn every_frame_shows_the_recording_at_its_own_time_and_runs_match() {
    let (a, b) = (temp("a"), temp("b"));
    if !capture(&a, &[]) {
        return;
    }
    assert!(capture(&b, &[]), "the second run renders as the first did");
    let (fa, fb) = (frames(&a), frames(&b));
    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
    let want: Vec<Option<usize>> = (0..FRAMES).map(|k| Some(k % LATE_COLORS.len())).collect();
    assert_eq!(fa.iter().map(|f| shown(f)).collect::<Vec<_>>(), want, "frame N shows the recording's frame N");
    for (k, (x, y)) in fa.iter().zip(&fb).enumerate() {
        assert!(x == y, "frame {k} differs between two runs of the same capture");
    }
}
