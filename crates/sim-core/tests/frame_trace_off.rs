//! The trace's off path: `mark` with no trace enabled is one load and a branch. This file never
//! enables the process's trace (`tests/frame_trace_on.rs` does, in its own process).

use simee_core::frame_trace::{self, Stage};
use std::hint::black_box;
use std::time::Instant;

#[test]
fn a_mark_with_the_trace_off_costs_nanoseconds_and_records_nothing() {
    assert!(!frame_trace::enabled());
    const N: u64 = 20_000_000;
    let start = Instant::now();
    for f in 0..N {
        frame_trace::mark(black_box(f), black_box(Stage::Post));
    }
    let per = start.elapsed().as_nanos() as f64 / N as f64;
    println!("frame_trace::mark, off: {per:.2} ns per call");
    assert!(frame_trace::get().is_none());
    // Generous for an unoptimized build on a busy runner; a release build is about a nanosecond.
    assert!(per < 50.0, "the off path cost {per:.1} ns");
}
