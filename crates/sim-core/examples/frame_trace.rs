//! Joins frame trace files (`SIMEE_FRAME_TRACE`, one per process) by frame number and prints each
//! stage's percentiles, its share of the end-to-end time and the frames that missed 16.7 ms.
//! A desktop file names the device of each client lane; `--lane N` keeps one of them.
//!
//!     cargo run -p simee-core --example frame_trace -- [--lane N] /tmp/ft-emu-123.jsonl /tmp/ft-desktop-456.jsonl

use simee_core::frame_trace::{analyze, check_one_run, parse, select_lane};

const USAGE: &str = "usage: frame_trace [--lane N] <trace.jsonl>...\n  --lane N  keep one client lane of the desktop's file (the report names each lane's device)";

fn main() {
    let mut paths = Vec::new();
    let mut lane: Option<u16> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            "--lane" => match args.next().and_then(|n| n.parse::<u16>().ok()).filter(|&n| n != 0) {
                Some(n) => lane = Some(n),
                None => {
                    eprintln!("frame_trace: --lane takes a lane number, 1 or more\n{USAGE}");
                    std::process::exit(2);
                }
            },
            _ => paths.push(a),
        }
    }
    if paths.is_empty() {
        eprintln!("{USAGE}");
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
    if let Some(lane) = lane {
        let present = traces.iter().any(|t| t.process != "emu" && t.records.iter().any(|r| r.lane == lane));
        if !present {
            eprintln!("frame_trace: no records on lane {lane} in the client files");
            std::process::exit(1);
        }
        traces = select_lane(traces, lane);
    }
    print!("{}", analyze(&traces).to_text());
}
