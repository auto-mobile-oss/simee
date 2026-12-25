"""TEMPORARY: times each hold of the block cache's lock, and each wait for it, by the function that takes it.

  holds.py <tree> [old]    puts that into a source tree; `old`: its cache has no `page_of`, and `speed.rs` is this branch's
"""
import re
import sys
from pathlib import Path

tree = Path(sys.argv[1])
src = tree / "crates/emu-x86cache/src"
HOLDS = r'''//! TEMPORARY, a measurement's: how long each function holds the cache's lock, and who waits for whom. Each thread has numbers
//! of its own, so that counting is no contention itself.
use std::ops::{Deref, DerefMut};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Instant;

use crate::books::Books;

const NAMES: &[&str] = &[NAMES_HERE];
const SITES: usize = NAMES.len();

#[derive(Debug)]
struct Sum {
    n: AtomicU64,
    ns: AtomicU64,
    longest: AtomicU64,
    /// By the time's logarithm.
    by: [AtomicU64; 40],
}

impl Sum {
    const fn new() -> Sum {
        Sum { n: AtomicU64::new(0), ns: AtomicU64::new(0), longest: AtomicU64::new(0), by: [const { AtomicU64::new(0) }; 40] }
    }
    fn add(&self, ns: u64) {
        let plus = |a: &AtomicU64, v| a.store(a.load(Relaxed) + v, Relaxed);
        plus(&self.n, 1);
        plus(&self.ns, ns);
        plus(&self.by[(64 - ns.leading_zeros() as usize).min(39)], 1);
        if ns > self.longest.load(Relaxed) {
            self.longest.store(ns, Relaxed);
        }
    }
}

/// Holds by site, waits by who waits, and waits by who had it.
type All = [[Sum; SITES]; 3];
static THREADS: Mutex<Vec<&'static All>> = Mutex::new(Vec::new());
static HOLDER: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static MINE: &'static All = {
        let mine: &'static All = Box::leak(Box::new([const { [const { Sum::new() }; SITES] }; 3]));
        THREADS.lock().expect("no panic").push(mine);
        mine
    };
}

pub struct Held<'a> {
    books: Option<MutexGuard<'a, Books>>,
    site: usize,
    since: Instant,
}

pub fn take<'a>(books: &'a Mutex<Books>, site: usize, wait: impl FnOnce() -> MutexGuard<'a, Books>) -> Held<'a> {
    let books = match books.try_lock() {
        Ok(b) => b,
        Err(TryLockError::Poisoned(e)) => PoisonError::into_inner(e),
        Err(TryLockError::WouldBlock) => {
            let (from, holder) = (Instant::now(), HOLDER.load(Relaxed));
            let b = wait();
            let ns = from.elapsed().as_nanos() as u64;
            MINE.with(|m| {
                m[1][site].add(ns);
                m[2][holder].add(ns);
            });
            b
        }
    };
    HOLDER.store(site, Relaxed);
    Held { books: Some(books), site, since: Instant::now() }
}

impl Deref for Held<'_> {
    type Target = Books;
    fn deref(&self) -> &Books {
        self.books.as_ref().expect("held")
    }
}
impl DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut Books {
        self.books.as_mut().expect("held")
    }
}
impl Drop for Held<'_> {
    fn drop(&mut self) {
        let ns = self.since.elapsed().as_nanos() as u64;
        drop(self.books.take());
        MINE.with(|m| m[0][self.site].add(ns));
    }
}

/// All of it since the last time.
pub fn table() {
    let from = Instant::now();
    (0..1_000_000).for_each(|_| _ = std::hint::black_box(Instant::now()));
    eprintln!("holds: a look at the clock takes {:.1} ns; each hold has about one in it", from.elapsed().as_nanos() as f64 / 1e6);
    let threads = THREADS.lock().expect("no panic");
    for (k, what) in ["held by", "waited in", "waited for"].into_iter().enumerate() {
        for (s, name) in NAMES.iter().enumerate() {
            let (mut n, mut ns, mut longest, mut by) = (0, 0, 0, [0; 40]);
            for t in threads.iter() {
                let sum = &t[k][s];
                n += sum.n.swap(0, Relaxed);
                ns += sum.ns.swap(0, Relaxed);
                longest = longest.max(sum.longest.swap(0, Relaxed));
                by.iter_mut().zip(&sum.by).for_each(|(a, b)| *a += b.swap(0, Relaxed));
            }
            if n > 0 {
                let mean = ns as f64 / n as f64;
                let by: Vec<String> = by.iter().enumerate().filter(|b| *b.1 > 0).map(|(i, b)| format!("<{}:{b}", 1u64 << i)).collect();
                eprintln!("holds: {what} {name}: n {n} sum_ms {:.1} mean_ns {mean:.0} longest_us {:.1} ns {}", ns as f64 / 1e6, longest as f64 / 1e3, by.join(" "));
            }
        }
    }
}
'''


def once(text, old, new):
    if text.count(old) != 1:
        sys.exit(f"{text.count(old)} places for {old!r}")
    return text.replace(old, new)


path = src / "cache.rs"
names, name, out, in_books = [], "?", [], False
for line in path.read_text().splitlines():
    if m := re.search(r"\bfn (\w+)", line):
        name = m[1]
    # at_host serves three; the fallback is its own.
    if re.search(r"\b(self|cache)\.books\(\)", line):
        if name not in names:
            names.append(name)
        line = re.sub(r"\b(self|cache)\.books\(\)", rf"\1.books({names.index(name)})", line)
    out.append(line)
text = "\n".join(out) + "\n"
text = once(text, "fn books(&self) -> MutexGuard<'_, Books> {\n", "fn books(&self, site: usize) -> crate::holds::Held<'_> {\n        crate::holds::take(&self.books, site, || self.wait_for_books())\n    }\n\n    fn wait_for_books(&self) -> MutexGuard<'_, Books> {\n")
path.write_text(text)
(src / "holds.rs").write_text(HOLDS.replace("NAMES_HERE", ", ".join(f'"{n}"' for n in names)))
lib = src / "lib.rs"
lib.write_text(once(lib.read_text(), "mod host;\n", "mod holds;\nmod host;\npub use holds::table as holds_table;\n"))
speed = src / "speed.rs"
if "speed_four_vcpus" in speed.read_text():
    text = speed.read_text()
    if "old" in sys.argv[2:]:
        text = once(text, "cache.page_of(&inside, block)", "cache.page(&k)")
        text = once(text, "cache.page_of(inside, block)", "cache.page(&k)")
    text = once(text, '    for (what, every, lasts) in [("15,000', '    holds::table();\n    for (what, every, lasts) in [("15,000')
    text = once(text, '        println!("  {} retirements: {each:.1}', '        holds::table();\n        println!("  {} retirements: {each:.1}')
    speed.write_text(text)
print("sites:", names)
if "emu" in sys.argv[2:]:
    path = tree / "crates/emu-x86soft/src/lib.rs"
    where = "    pub fn counters(&self, cpu: usize) -> Counters {\n"
    path.write_text(once(path.read_text(), where, where + "        if cpu == 0 {\n            emu_x86cache::holds_table();\n        }\n"))
