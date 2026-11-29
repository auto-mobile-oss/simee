//! Measures the performance store (`simee_core::perf`, docs/research/perf-store.md): the write cost
//! per sample, the bytes per device-day in each tier, a 24 h query at 10 s, and opening a writer
//! on a segment with a torn tail. One device, five always-on metrics at 1 Hz for a simulated day.
//!
//!     cargo run --release -p simee-core --example perf_bench [rounds]
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

use simee_core::perf::store::{Store, Window};
use simee_core::perf::tier::Tier;

const DAY_S: i64 = 86_400;
const METRICS: [&str; 5] = ["frames.fps", "frames.long", "cpu.pct", "mem.footprint", "energy.w"];

/// A deterministic xorshift.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % 1_000_000) as f64 / 1_000_000.0
    }
}

/// What a sampler reports: fps mostly 60 with dips, a few long frames, CPU to 0.1 %, footprint in
/// 16 KiB pages drifting, energy to 0.01 W.
fn sample(rng: &mut Rng, i: i64, footprint: &mut f64) -> [f64; 5] {
    let busy = (i / 30) % 10 == 0;
    let fps = if busy { (45.0 + 15.0 * rng.next()).round() } else { 60.0 };
    let long = if busy { (3.0 * rng.next()).floor() } else { 0.0 };
    let cpu = ((if busy { 80.0 } else { 12.0 }) * (0.8 + 0.4 * rng.next()) * 10.0).round() / 10.0;
    *footprint += ((rng.next() - 0.5) * 8.0).round() * 16_384.0;
    let energy = ((if busy { 2.5 } else { 0.6 }) * (0.9 + 0.2 * rng.next()) * 100.0).round() / 100.0;
    [fps, long, cpu, *footprint, energy]
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries
        .filter_map(|e| e.ok())
        .map(|e| if e.file_type().is_ok_and(|t| t.is_dir()) { dir_bytes(&e.path()) } else { e.metadata().map_or(0, |m| m.len()) })
        .sum()
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn main() {
    let rounds: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(3);
    let t0: i64 = 1_764_000_000_000 - 1_764_000_000_000 % (7 * 86_400_000);
    let (mut write_ns, mut query_ms, mut query5_ms, mut recover_ms) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut sizes = (0, 0, 0);
    for round in 0..rounds {
        let root = std::env::temp_dir().join(format!("simee-perf-bench-{}-{round}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // The simulated day's clock: the writer prunes by it and refuses samples past it.
        let clock = Arc::new(AtomicI64::new(t0));
        let reads = Arc::clone(&clock);
        let store = Store::with_clock(&root, Arc::new(move || reads.load(Ordering::Relaxed)));
        let mut w = store.writer("bench").expect("writer");
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut footprint = 800e6;
        // A day and one sample more, so the day's last hour closes and rolls up.
        let started = Instant::now();
        for i in 0..=DAY_S {
            let t = t0 + i * 1000;
            clock.store(t, Ordering::Relaxed);
            for (m, v) in METRICS.iter().zip(sample(&mut rng, i, &mut footprint)) {
                w.push(m, t, v).expect("push");
            }
        }
        w.flush().expect("flush");
        write_ns.push(started.elapsed().as_nanos() as f64 / ((DAY_S + 1) * METRICS.len() as i64) as f64);
        let dev = root.join("series").join("bench");
        sizes = (dir_bytes(&dev.join(Tier::Raw.dir())), dir_bytes(&dev.join(Tier::Mid.dir())), dir_bytes(&dev.join(Tier::Long.dir())));
        let now = t0 + (DAY_S + 1) * 1000;
        let from = t0;
        let started = Instant::now();
        let s = store.query("bench", "cpu.pct", Window { from, to: now, step_ms: 10_000 }, now, &[]).expect("query");
        query_ms.push(started.elapsed().as_secs_f64() * 1e3);
        assert!(s.tier == Tier::Mid && s.points.len() >= 8640, "{:?} {}", s.tier, s.points.len());
        let started = Instant::now();
        for m in METRICS {
            store.query("bench", m, Window { from, to: now, step_ms: 10_000 }, now, &[]).expect("query");
        }
        query5_ms.push(started.elapsed().as_secs_f64() * 1e3);
        drop(w);
        // A full hour's open segment with half a frame on its end.
        let hour = t0 + DAY_S * 1000;
        let mut w = store.writer("bench").expect("writer");
        let mut rng = Rng(7);
        for i in 0..3599 {
            for (m, v) in METRICS.iter().zip(sample(&mut rng, i, &mut footprint)) {
                clock.store(hour + 1000 + i * 1000, Ordering::Relaxed);
                w.push(m, hour + 1000 + i * 1000, v).expect("push");
            }
        }
        drop(w);
        let open = dev.join(Tier::Raw.dir()).join(format!("{hour}.open"));
        let mut f = fs::OpenOptions::new().append(true).open(&open).expect("open segment");
        f.write_all(&simee_core::perf::codec::MAGIC).expect("torn");
        f.write_all(&[255, 1, 0, 0, 9, 9, 9]).expect("torn");
        drop(f);
        let started = Instant::now();
        let w = store.writer("bench").expect("recover");
        recover_ms.push(started.elapsed().as_secs_f64() * 1e3);
        drop(w);
        let _ = fs::remove_dir_all(&root);
    }
    let (raw, mid, long) = sizes;
    let mib = |b: f64| b / (1024.0 * 1024.0);
    println!("rounds: {rounds}; one device, {} metrics at 1 Hz for 24 h", METRICS.len());
    println!("write: {:.0} ns per sample (median; rollups included)", median(write_ns));
    println!("bytes per device-day: raw {raw}, 10s {mid}, 1m {long}");
    // Pruning deletes whole files (1 h raw, 1-day 10 s, 7-day 1 min segments), so at steady state
    // a file waits up to its span past its tier's retention: 25 h, 8 days and 97 days.
    println!(
        "kept at the default retention (raw 24 h, 10 s 7 d, 1 min 90 d): {:.2} MiB nominal, {:.2} MiB at most (whole files); \
         written in 30 days: {:.2} MiB",
        mib(raw as f64 + 7.0 * mid as f64 + 90.0 * long as f64),
        mib(raw as f64 * 25.0 / 24.0 + 8.0 * mid as f64 + 97.0 * long as f64),
        mib(30.0 * (raw + mid + long) as f64)
    );
    println!("query 24 h at 10 s (8640 points): {:.2} ms one metric, {:.2} ms all five (median)", median(query_ms), median(query5_ms));
    println!("open a writer on a full hour's torn segment: {:.2} ms (median)", median(recover_ms));
}
