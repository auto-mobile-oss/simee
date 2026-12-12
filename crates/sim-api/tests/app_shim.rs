#![cfg(unix)]
//! The in-app shim's portable core (`native/app_shim.c`, #2948), built with the host C compiler and
//! run by `native/app_shim_test.c`: source parsing, the tone, a file source's looping, the sample
//! formats. Also checks that the shim reads every source file `sim_audio::mic` writes as meant.
//! Unix only: the C test is built with `cc`.

use std::path::{Path, PathBuf};
use std::process::Command;

use sim_audio::mic::{Source, config};

/// Builds the C test as `name` (one per test: they run at once).
fn build(name: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("native/app_shim_test.c");
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let built = Command::new(&cc).args(["-std=gnu11", "-O2", "-Wall", "-Wextra", "-o"]).arg(&out).arg(&src).arg("-lm").output();
    let built = built.unwrap_or_else(|e| panic!("{cc}: {e}"));
    assert!(built.status.success(), "{cc} {}: {}", src.display(), String::from_utf8_lossy(&built.stderr));
    out
}

#[test]
fn the_shims_core_passes_its_tests() {
    let out = Command::new(build("app_shim_core")).output().expect("run app_shim_test");
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

#[test]
fn the_shim_reads_every_source_simee_writes() {
    let bin = build("app_shim_parse");
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("app_shim_source.mic");
    let parse = |text: &str| {
        std::fs::write(&file, text).expect("write");
        let out = Command::new(&bin).arg("parse").arg(&file).output().expect("parse");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let cases = [
        (Source::Silence, None, "mode=1 hz=440 gain=0.5 rate=48000 pcm="),
        (Source::Tone { hz: 660.0, gain: 0.25 }, None, "mode=2 hz=660 gain=0.25 rate=48000 pcm="),
        (Source::Tone { hz: 997.5, gain: 1.0 }, None, "mode=2 hz=997.5 gain=1 rate=48000 pcm="),
        (
            Source::File { path: "/in.wav".into(), gain: 0.75 },
            Some(Path::new("/data/simee/mic/device-00ff.f32")),
            "mode=3 hz=440 gain=0.75 rate=48000 pcm=/data/simee/mic/device-00ff.f32",
        ),
    ];
    for (source, pcm, want) in cases {
        assert_eq!(parse(&config(&source, pcm)), want, "{source:?}");
    }
    // A newer format is refused as a whole: the app keeps its real input.
    assert_eq!(parse("simee-mic 2\nsource tone\n"), "invalid");
}
