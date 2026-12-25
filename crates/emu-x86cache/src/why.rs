//! For a measurement only: what was waited for, by name, of all threads.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

const NONE: OnceLock<&'static str> = OnceLock::new();
const ZERO: AtomicU64 = AtomicU64::new(0);
static NAMES: [OnceLock<&'static str>; 32] = [NONE; 32];
static NS: [AtomicU64; 32] = [ZERO; 32];
static TIMES: [AtomicU64; 32] = [ZERO; 32];

pub fn now() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
}

pub fn add(what: &'static str, ns: u64) {
    if let Some(i) = NAMES.iter().position(|n| *n.get_or_init(|| what) == what) {
        NS[i].fetch_add(ns, Relaxed);
        TIMES[i].fetch_add(1, Relaxed);
    }
}

pub fn report() -> String {
    let line = |(i, n): (usize, &OnceLock<&str>)| {
        Some(format!("why: {}: {:.3} ms, {} times\n", n.get()?, NS[i].load(Relaxed) as f64 / 1e6, TIMES[i].load(Relaxed)))
    };
    NAMES.iter().enumerate().filter_map(line).collect()
}
