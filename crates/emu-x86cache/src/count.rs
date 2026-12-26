//! TEMPORARY, a count's: what links were told.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const NAMES: [&str; 7] = [
    "link told Later without the lock",
    "link told Later under the lock",
    "link made at once",
    "link that can never be made, under the lock",
    "link_all calls",
    "links made by link_all",
    "links link_all could not make",
];
static ALL: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub fn add(i: usize) {
    many(i, 1);
}

pub fn many(i: usize, n: u64) {
    ALL[i].fetch_add(n, Relaxed);
}

/// Of all vCPUs until now: the last one to say it counts.
pub fn say() {
    for (name, n) in NAMES.iter().zip(&ALL) {
        eprintln!("why: {name}: 0.0 ms, {} times", n.load(Relaxed));
    }
}
