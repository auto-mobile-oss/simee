//! Joins frame trace files (`SIMEE_FRAME_TRACE`, one per process) by frame number and prints each
//! stage's percentiles, its share of the end-to-end time and the frames that missed 16.7 ms.
//!
//!     cargo run -p simee-core --example frame_trace -- /tmp/ft-emu-123.jsonl /tmp/ft-desktop-456.jsonl

use simee_core::frame_trace::{analyze, check_one_run, parse};

fn main() {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        eprintln!("usage: frame_trace <trace.jsonl>...");
        std::process::exit(2);
    }
    let mut traces = Vec::new();
    for p in &paths {
        match std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| parse(&t)) {
            Ok(t) => traces.push(t),
            Err(e) => {
                eprintln!("frame_trace: {p}: {e}");
                std::process::exit(1);
            }
        }
    }
    if let Err(e) = check_one_run(&traces) {
        eprintln!("frame_trace: {e}");
        std::process::exit(1);
    }
    print!("{}", analyze(&traces).to_text());
}
