//! Which instructions a guest executes, and which an image's files contain: the measurement behind
//! docs/research/x86-coverage.md. scripts/bench/x86-coverage.sh runs it.
//!
//! ```text
//! x86_coverage record < qemu.log > run.tsv    one run's executed counts, from QEMU's own log
//! x86_coverage merge NAME=run.tsv ... > all   the runs side by side, one row per instruction form
//! x86_coverage head all.tsv                   how many forms make up 90 to 99.99% of each run
//! x86_coverage static FILE...                 STATIC counts in ELF files (not executions), and which files hold AVX code
//! ```
//!
//! `record` reads what an unmodified QEMU writes for `-d in_asm,plugin` with its own `hotblocks`
//! plugin loaded with `limit=0`: every block it translates, then how often each ran. It keeps no
//! bytes of the guest's: the output is counts by instruction form.

mod elf;
mod qemu_log;
#[path = "../../tests/second/mod.rs"]
mod second;
mod table;

use std::io::Write;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["record"] => qemu_log::record(std::io::stdin().lock()).map(|run| run.to_string()),
        ["merge", runs @ ..] if !runs.is_empty() => table::merge(runs),
        ["head", file] => std::fs::read_to_string(file).map(|t| table::head(&t)),
        ["static", files @ ..] if !files.is_empty() => elf::count(files),
        _ => {
            eprintln!("usage: x86_coverage record < log | merge NAME=FILE... | head FILE | static FILE...");
            return std::process::ExitCode::from(2);
        }
    };
    match done.and_then(|text| std::io::stdout().write_all(text.as_bytes())) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("x86_coverage: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
