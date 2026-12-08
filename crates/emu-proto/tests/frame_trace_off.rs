//! The trace's off path: `mark` with no trace enabled is one load and a branch. This file never
//! enables the process's trace (`tests/frame_trace_on.rs` does, in its own process).

use simee_emu_proto::frame_trace::{self, Stage};
use std::hint::black_box;
use std::time::Instant;

#[test]
fn a_mark_with_the_trace_off_records_nothing() {
    assert!(!frame_trace::enabled());
    for f in 0..10_000 {
        frame_trace::mark(black_box(f), black_box(Stage::Post));
    }
    assert!(frame_trace::get().is_none());
}

/// A timing bound, so it runs only when asked (`cargo test --release -p simee-core --test
/// frame_trace_off -- --ignored`): under coverage instrumentation or on a busy runner an
/// unoptimized build's per-call cost says nothing about the code.
#[test]
#[ignore = "timing: run with --ignored, ideally --release"]
fn a_mark_with_the_trace_off_costs_nanoseconds() {
    assert!(!frame_trace::enabled());
    const N: u64 = 20_000_000;
    let start = Instant::now();
    for f in 0..N {
        frame_trace::mark(black_box(f), black_box(Stage::Post));
    }
    let per = start.elapsed().as_nanos() as f64 / N as f64;
    println!("frame_trace::mark, off: {per:.2} ns per call");
    assert!(frame_trace::get().is_none());
    // Generous for an unoptimized build; a release build is about a nanosecond.
    assert!(per < 50.0, "the off path cost {per:.1} ns");
}
