//! Cutting a picture into strips, and running a job per strip on a few threads. Public so
//! that simee's other picture code can cut its work the same way.

use std::num::NonZero;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;

/// Pixels under which a strip isn't worth cutting: about half a millisecond of compressing, against
/// the 20 to 100 µs a thread costs to start.
const MIN_PIXELS: usize = 1 << 17;

/// More strips than threads, so a strip that compresses slowly (a photo beside flat color) doesn't
/// hold up the rest. Each strip costs about 60 bytes and one row filtered less well.
const MAX_STRIPS: usize = 8;

/// The most threads one picture takes: the devices and the emulators' vCPUs need the others. Eight
/// save about another millisecond for one device, but with eight devices taking a screenshot at the
/// same moment they are no faster than four, and slower for some (`examples/strips.rs`).
const MAX_THREADS: usize = 4;

/// Rows in each strip but perhaps the last. It depends on the picture's size alone, never on the
/// host or its load, so one screen always makes the same file.
pub fn rows_per_strip(width: usize, height: usize) -> usize {
    let strips = (width.saturating_mul(height) / MIN_PIXELS).clamp(1, MAX_STRIPS);
    height.div_ceil(strips).max(1)
}

/// Threads to use for one picture on this host.
pub fn threads() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    (*CORES.get_or_init(|| thread::available_parallelism().map_or(1, NonZero::get))).clamp(1, MAX_THREADS)
}

/// `job` on each of `items`, on up to `threads` threads counting this one, the results in the items'
/// order. Where a thread can't start (none on wasm, a full process), the others do its share.
pub fn each<I: Send, T: Send>(items: Vec<I>, threads: usize, job: impl Fn(I) -> T + Sync) -> Vec<T> {
    let extra = threads.min(items.len()).saturating_sub(1);
    if extra == 0 {
        return items.into_iter().map(job).collect();
    }
    let queue = Mutex::new(items.into_iter().enumerate());
    let work = || {
        let mut done = Vec::new();
        loop {
            // Bound apart from the `while let`, so the lock isn't held while the job runs.
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((i, item)) = next else { return done };
            done.push((i, job(item)));
        }
    };
    let mut done = thread::scope(|s| {
        let helpers: Vec<_> =
            (0..extra).map_while(|_| thread::Builder::new().name("simee-strip".into()).spawn_scoped(s, work).ok()).collect();
        let mut done = work();
        for helper in helpers {
            match helper.join() {
                Ok(more) => done.extend(more),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        done
    });
    done.sort_unstable_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, t)| t).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strip_count_follows_the_picture_and_covers_every_row() {
        // Small pictures stay whole; a phone's screen is cut in eight.
        assert_eq!(rows_per_strip(320, 240), 240);
        assert_eq!(1200usize.div_ceil(rows_per_strip(540, 1200)), 4);
        assert_eq!(2622usize.div_ceil(rows_per_strip(1206, 2622)), 8);
        for (w, h) in [(1, 1), (1, 5_000_000), (5_000_000, 1), (100_000, 3), (1206, 2622), (1668, 2420)] {
            let rows = rows_per_strip(w, h);
            assert!(rows >= 1 && h.div_ceil(rows) <= MAX_STRIPS, "{w}x{h}: {rows}");
        }
    }

    #[test]
    fn results_keep_their_order_on_any_number_of_threads() {
        for threads in [0, 1, 2, 4, 50] {
            let got = each((0..23).collect(), threads, |i: u32| i * 3);
            assert_eq!(got, (0..23).map(|i| i * 3).collect::<Vec<_>>(), "{threads} threads");
        }
        assert!(each(Vec::<u8>::new(), 4, |b| b).is_empty());
    }

    #[test]
    fn a_panic_in_a_job_reaches_the_caller() {
        let ran = std::panic::catch_unwind(|| each((0..8).collect(), 4, |i: u32| assert!(i != 5, "five")));
        assert!(ran.is_err());
    }
}
