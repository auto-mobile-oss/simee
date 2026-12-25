//! Timing for the lab of the assembly between guest code and emu. A bench beside it says `#[path = "rig.rs"] mod rig;`.
//!
//! Every arm runs once a round, forward and backward in alternation. Three blocks of rounds, one after the other: a difference
//! that doesn't hold in each of them isn't one. Numbers are cycles of a dependent add, measured right before each run.
#![allow(dead_code)]

use std::arch::asm;
use std::time::Instant;

const BLOCKS: usize = 3;
const ROUNDS: usize = 11;

/// Nanoseconds of one cycle: a chain of dependent adds.
pub fn cycle() -> f64 {
    let start = Instant::now();
    // SAFETY: registers only.
    unsafe {
        asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b",
             inout("rcx") 20_000u64 => _, inout("rax") 0u64 => _, in("rdx") 1u64);
    }
    start.elapsed().as_nanos() as f64 / 2_000_000.0
}

pub struct Arm<'a> {
    name: String,
    times: u64,
    run: Box<dyn FnMut() + 'a>,
}

/// `run` does the thing `times` times.
pub fn arm<'a>(name: impl Into<String>, times: u64, run: impl FnMut() + 'a) -> Arm<'a> {
    Arm { name: name.into(), times, run: Box::new(run) }
}

fn median(values: &[f64]) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Prints a line an arm: the median of each block, and of all with the least and greatest. Returns the medians of all.
pub fn compare(what: &str, arms: &mut [Arm]) -> Vec<f64> {
    let mut seen = vec![vec![Vec::new(); BLOCKS]; arms.len()];
    for a in arms.iter_mut() {
        (a.run)();
    }
    for block in 0..BLOCKS {
        for round in 0..ROUNDS {
            for i in 0..arms.len() {
                let i = if round % 2 == 0 { i } else { arms.len() - 1 - i };
                let cycle = cycle();
                let start = Instant::now();
                (arms[i].run)();
                seen[i][block].push(start.elapsed().as_nanos() as f64 / arms[i].times as f64 / cycle);
            }
        }
    }
    println!("\n## {what}");
    let mut medians = Vec::new();
    for (a, blocks) in arms.iter().zip(&seen) {
        let all = blocks.concat();
        let (least, most) = all.iter().fold((f64::MAX, 0f64), |(l, m), v| (l.min(*v), m.max(*v)));
        let each: Vec<String> = blocks.iter().map(|b| format!("{:.2}", median(b))).collect();
        println!("{:<64} {:>8.2} cycles   blocks {}   ({least:.2} to {most:.2})", a.name, median(&all), each.join(" "));
        medians.push(median(&all));
    }
    medians
}

/// The CPU, and which of the instructions a variant may need it and the kernel offer.
pub fn host() {
    let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let line = |name: &str| info.lines().find(|l| l.starts_with(name)).and_then(|l| l.split_once(": ")).map_or("", |l| l.1);
    let flags: Vec<&str> = line("flags").split(' ').collect();
    let of = ["bmi1", "bmi2", "adx", "avx", "avx2", "avx512f", "avx512vl", "avx512dq", "avx512bw", "xsaveopt", "xsavec", "xgetbv1", "fsgsbase", "fsrm"];
    let has: Vec<&str> = of.into_iter().filter(|f| flags.contains(f)).collect();
    println!("CPU: {} (family {}, model {}); {:.4} ns a cycle; has {}", line("model name"), line("cpu family"), line("model\t"), cycle(), has.join(" "));
}
