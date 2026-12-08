//! A headless `--scene-script` run with `--video FILE.mp4` and no ffmpeg on `PATH` encodes in
//! process (#2164): the MP4 holds one sample per frame of the script, each at its virtual time.

use std::process::Command;

use sim_recording::fmp4::TIMESCALE;

#[test]
fn a_scene_script_renders_to_an_mp4_with_no_ffmpeg_on_path() {
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        // Linux encodes in process only in a build with `--features openh264`.
        eprintln!("SKIP: no H.264 encoder in this build's default features");
        return;
    }
    let dir = std::env::temp_dir().join(format!("simee-video-sink-run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let script = dir.join("tour.json");
    // 600 ms of script at 30 fps: frames 0..=18, the end frame included.
    std::fs::write(&script, r#"[{"yaw": 40, "duration_ms": 500}, {"wait_ms": 100}]"#).expect("script");
    let out = dir.join("tour.mp4");
    let empty = dir.join("empty-path");
    std::fs::create_dir_all(&empty).expect("empty PATH dir");
    let run = Command::new(env!("CARGO_BIN_EXE_simee-desktop"))
        .args(["--scene", "demo", "--scene-script"])
        .arg(&script)
        .args(["--fps", "30", "--video"])
        .arg(&out)
        .env("PATH", &empty)
        .env("SIMEE_VIEW", "3d")
        .output()
        .expect("the binary starts");
    let err = String::from_utf8_lossy(&run.stderr);
    if !run.status.success() {
        assert!(
            err.contains("no GPU adapter") && std::env::var_os("SIMEE_REQUIRE_GPU").is_none(),
            "--video failed ({}): {err}",
            run.status
        );
        eprintln!("SKIP: no GPU adapter");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    assert!(err.contains("in process"), "auto picks the in-process encoder with no ffmpeg: {err}");
    let mp4 = std::fs::read(&out).expect("the MP4 is written");
    let init = sim_recording::fmp4_read::read_init(&mp4).expect("init");
    assert_eq!(init.timescale, TIMESCALE);
    assert!(init.width > 0 && init.height > 0);
    let seg = sim_recording::fmp4_read::read_segment(&mp4).expect("segment");
    let ticks: Vec<u64> = seg.samples.iter().map(|s| s.ticks).collect();
    let want: Vec<u64> = (0..19).map(|k| k * u64::from(TIMESCALE) / 30).collect();
    assert_eq!(ticks, want, "one sample per frame, frame k at k/30 s");
    assert!(seg.samples[0].keyframe);
    let _ = std::fs::remove_dir_all(&dir);
}
