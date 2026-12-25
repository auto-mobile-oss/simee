//! TEMPORARY, a benchmark's: who holds the lock of the [`Cache`](crate::Cache), for how long, and who waits behind whom.

use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use crate::books::Books;

pub const NAMES: [&str; 14] = [
    "page number", "page number of a found block", "watch", "translate: watch and number", "translate: publish", "link", "link later: newest",
    "link later: link", "store to code", "retire", "evictions", "evict", "block at a host offset", "tags are gone",
];
const N: usize = NAMES.len();
/// One hold in so many is timed.
const EVERY: u64 = 16;
const LONG: [&str; 4] = ["under 1 us", "1 to 5 us", "5 to 50 us", "over 50 us"];

#[derive(Clone, Copy)]
struct Tally {
    taken: [u64; N],
    held: [u64; N],
    timed: [u64; N],
    behind: [[u64; 2]; N],
    waiter: [[u64; 2]; N],
    long: [[u64; 2]; 4],
    n: u64,
}

const NONE: Tally =
    Tally { taken: [0; N], held: [0; N], timed: [0; N], behind: [[0; 2]; N], waiter: [[0; 2]; N], long: [[0; 2]; 4], n: 0 };

thread_local! {
    static MINE: Cell<Tally> = const { Cell::new(NONE) };
}

static TAKEN: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static HELD: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static TIMED: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static BEHIND: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];
static WAITER: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];
static LENGTHS: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];

fn with(f: impl FnOnce(&mut Tally)) {
    MINE.with(|m| {
        let mut t = m.replace(NONE);
        f(&mut t);
        t.n += 1;
        if t.n.is_multiple_of(4096) {
            flush(&mut t);
        }
        m.set(t);
    });
}

fn flush(t: &mut Tally) {
    for i in 0..N {
        TAKEN[i].fetch_add(t.taken[i], Relaxed);
        HELD[i].fetch_add(t.held[i], Relaxed);
        TIMED[i].fetch_add(t.timed[i], Relaxed);
        for k in 0..2 {
            BEHIND[i][k].fetch_add(t.behind[i][k], Relaxed);
            WAITER[i][k].fetch_add(t.waiter[i][k], Relaxed);
        }
    }
    for (all, mine) in LENGTHS.iter().zip(t.long) {
        all[0].fetch_add(mine[0], Relaxed);
        all[1].fetch_add(mine[1], Relaxed);
    }
    *t = Tally { n: t.n, ..NONE };
}

pub fn waited(holder: &AtomicU8, me: u8, wait: impl FnOnce()) {
    // Who has it as the wait begins. Others may have it before this one does.
    let ahead = usize::from(holder.load(Relaxed)).min(N - 1);
    let since = Instant::now();
    wait();
    let ns = since.elapsed().as_nanos() as u64;
    with(|t| {
        for each in [&mut t.behind[ahead], &mut t.waiter[usize::from(me)], &mut t.long[[1_000, 5_000, 50_000].iter().filter(|&&l| ns >= l).count()]] {
            each[0] += ns;
            each[1] += 1;
        }
    });
}

pub struct Held<'a> {
    books: MutexGuard<'a, Books>,
    who: u8,
    since: Option<Instant>,
}

impl<'a> Held<'a> {
    pub fn new(books: MutexGuard<'a, Books>, holder: &AtomicU8, who: u8) -> Self {
        holder.store(who, Relaxed);
        let mut timed = false;
        with(|t| {
            t.taken[usize::from(who)] += 1;
            timed = t.taken[usize::from(who)].is_multiple_of(EVERY);
        });
        Held { books, who, since: timed.then(Instant::now) }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if let Some(since) = self.since {
            let ns = since.elapsed().as_nanos() as u64;
            with(|t| {
                t.held[usize::from(self.who)] += ns;
                t.timed[usize::from(self.who)] += 1;
            });
        }
    }
}

impl Deref for Held<'_> {
    type Target = Books;
    fn deref(&self) -> &Books {
        &self.books
    }
}

impl DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut Books {
        &mut self.books
    }
}

/// Of all threads until now, as `.github/x86-bench.py` reads them. The last one to say it counts.
pub fn say() {
    with(flush);
    let ms = |ns: u64| ns as f64 / 1e6;
    for (i, name) in NAMES.iter().enumerate() {
        let [taken, held, timed] = [&TAKEN[i], &HELD[i], &TIMED[i]].map(|a| a.load(Relaxed));
        let all = if timed == 0 { 0.0 } else { ms(held) * taken as f64 / timed as f64 };
        eprintln!("why: lock held by {name}: {all:.1} ms, {taken} times");
        let [ns, times] = [0, 1].map(|k| BEHIND[i][k].load(Relaxed));
        eprintln!("why: lock waited for behind {name}: {:.1} ms, {times} times", ms(ns));
        let [ns, times] = [0, 1].map(|k| WAITER[i][k].load(Relaxed));
        eprintln!("why: lock waited for by {name}: {:.1} ms, {times} times", ms(ns));
    }
    for (name, all) in LONG.iter().zip(&LENGTHS) {
        let [ns, times] = [0, 1].map(|k| all[k].load(Relaxed));
        eprintln!("why: lock waits {name}: {:.1} ms, {times} times", ms(ns));
    }
}
