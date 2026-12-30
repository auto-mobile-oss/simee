//! The gate (simee#6234): a static arm64 program runs natively in a stub, its system calls and faults answered by the
//! supervisor. arm64 Linux only.
#![cfg(all(target_os = "linux", target_arch = "aarch64"))]

use simee_emu_arm64stub::demo::{self, PID};
use simee_emu_arm64stub::layout::{BASE_39, BASE_HIGH};
use simee_emu_arm64stub::stub::Config;

/// The program's bytes: built here with `cc`, or the file `SIMEE_STUB_GUEST` names where there is no compiler.
fn program() -> Vec<u8> {
    let path = std::env::var_os("SIMEE_STUB_GUEST").map_or_else(
        || {
            let out = std::env::temp_dir().join(format!("simee-stub-static-{}", std::process::id()));
            let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/guest/static.c");
            let status =
                std::process::Command::new("cc").args(["-static", "-no-pie", "-O2", "-o"]).arg(&out).arg(source).status().expect("cc");
            assert!(status.success());
            out
        },
        std::path::PathBuf::from,
    );
    std::fs::read(path).expect("the program")
}

#[test]
fn a_static_program_runs_in_a_stub() {
    let file = program();
    for (base, spin) in [(BASE_HIGH, 20_000), (BASE_HIGH, 0), (BASE_39, 20_000)] {
        let config = Config { base, spin, ..Config::default() };
        let out = demo::run(&file, &["static", "hello"], config).expect("the program runs");
        let text = String::from_utf8_lossy(&out.output);
        assert_eq!(text, format!("argc=2 arg=hello sum=14336 pid={PID}\n"));
        assert_eq!(out.status, 42);
        assert!(out.faults > 8, "{} faults", out.faults);
        eprintln!("calls {:?}, faults {}", out.calls, out.faults);
    }
}
