#![cfg(target_os = "macos")]
//! The tap helper's decisions (`native/policy.swift`, #4103), compiled with `native/policy_test.swift`
//! and run a case at a time: the rebuild backoff, the silence in a gap, the bounded queue and when
//! silence is suspect. No audio device and no simulator: every time and buffer is made up.

use std::path::Path;
use std::process::Command;

/// `policy_test.swift`'s cases: named here too, so that one lost there fails.
const CASES: &[&str] = &[
    "a_buffer_at_another_rate_keeps_its_length",
    "a_failed_rebuild_recovers",
    "a_gap_is_filled_with_silence",
    "a_silent_new_tap_does_not_replace_one_that_hears",
    "a_stalled_reader_drops_and_counts",
    "backoff_is_bounded_and_reported",
    "gaps_say_what_was_not_heard",
    "other_clients_are_a_reason_to_try_again",
    "overlapping_taps_and_jitter",
    "silence_is_suspect_only_while_playing",
];

/// One test for every case: they share one compile, which takes far longer than they do.
#[test]
fn the_helpers_decisions() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(dir).expect("tmp");
    let src = dir.join(format!("policy-{}.swift", std::process::id()));
    let bin = src.with_extension("bin");
    let code = concat!(include_str!("../native/policy.swift"), include_str!("../native/policy_test.swift"));
    std::fs::write(&src, code).expect("source");
    let built = sim_apple_tooling::xcode_host::xcrun().args(["swiftc", "-o"]).arg(&bin).arg(&src).output().expect("swiftc");
    std::fs::remove_file(&src).ok();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));

    let run = |arg: &str| Command::new(&bin).arg(arg).output().expect("run");
    let list = String::from_utf8(run("list").stdout).expect("utf8");
    let failed: Vec<String> = CASES
        .iter()
        .filter_map(|case| {
            let out = run(case);
            (!out.status.success()).then(|| format!("{case}: {}", String::from_utf8_lossy(&out.stdout)))
        })
        .collect();
    std::fs::remove_file(&bin).ok();
    assert_eq!(list.lines().collect::<Vec<_>>(), CASES, "policy_test.swift's cases");
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
