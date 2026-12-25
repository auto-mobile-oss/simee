//! What the cache costs when many vCPUs translate at once: `cargo test --release -- --ignored --nocapture stress`. `STRESS_THREADS` ("1 2 4")
//! and `STRESS_MS` change how many and how long. Nothing runs the code; each block is found, translated, published and linked as a vCPU does it.

use std::hint::black_box;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

use emu_x86cpu::CodeMode;
use emu_x86dec::Model;
use emu_x86gen::{Exit, ExitKind, FlagsAt, HostCpu, Key, Point, Unit, generate};

use super::tests::Mixer;
use super::*;

const SIZE: u32 = 256 << 20;
const REGION: u32 = SIZE / 16;
const FRAMES: u64 = 1 << 16;
/// Blocks a page.
const EACH: u64 = 20;

/// What is at each block's address: seven instructions, the last a jump to the next block.
const GUEST: [u8; 48] = {
    let code = [
        0x48, 0x8b, 0x47, 0x08, // mov rax, [rdi + 8]
        0x48, 0x01, 0xf0, // add rax, rsi
        0x48, 0x39, 0xd0, // cmp rax, rdx
        0x48, 0x89, 0x46, 0x10, // mov [rsi + 16], rax
        0x48, 0x8d, 0x0c, 0x40, // lea rcx, [rax + rax * 2]
        0x48, 0x85, 0xc9, // test rcx, rcx
        0x75, 0x19, // jne to the next
    ];
    let (mut all, mut i) = ([0x90; 48], 0);
    while i < code.len() {
        all[i] = code[i];
        i += 1;
    }
    all
};

fn key(n: u64) -> Key {
    let page = n / EACH;
    Key { pc: 0x7f12_0000_0000 + (page << 12) + n % EACH * 48, frame: (page % FRAMES) << 12, mode: CodeMode(0x4e) }
}

/// Code goes to memory, and a vCPU hears what it is asked.
struct Memory {
    code: Vec<AtomicU64>,
    asked: Vec<AtomicBool>,
    /// The bytes of the blocks published in each region since it was last closed, and those that regions had left when they were closed.
    filled: [AtomicU64; 16],
    wasted: AtomicU64,
    closed: AtomicU64,
}

impl Host for Memory {
    fn write(&self, at: u32, code: &[u8]) {
        for (word, bytes) in self.code[at as usize / 8..].iter().zip(code.as_chunks().0) {
            word.store(u64::from_le_bytes(*bytes), Relaxed);
        }
    }
    fn stored(&self, _: BlockId) {}
    fn close(&self, at: u32) {
        let filled = self.filled[(at / REGION) as usize].swap(0, Relaxed);
        self.wasted.fetch_add(u64::from(REGION).saturating_sub(filled), Relaxed);
        self.closed.fetch_add(1, Relaxed);
    }
    fn patch(&self, p: Patch) {
        self.code[p.at as usize / 8].fetch_xor(p.to.into(), Relaxed);
    }
    fn serialize(&self) {}
    fn forget(&self, cpu: usize) {
        self.asked[cpu].store(true, Relaxed);
    }
    fn clear_write_tags(&self, _: usize, _: u64) {}
    fn poke(&self, cpu: usize) {
        self.asked[cpu].store(true, Relaxed);
    }
}

/// Some times of the same kind.
#[derive(Clone, Copy, Default)]
struct Times {
    n: u64,
    ns: u64,
    longest: u64,
}

impl Times {
    fn add(&mut self, other: Times) {
        *self = Times { n: self.n + other.n, ns: self.ns + other.ns, longest: self.longest.max(other.longest) };
    }

    fn since(&mut self, from: Instant) {
        let ns = from.elapsed().as_nanos() as u64;
        self.add(Times { n: 1, ns, longest: ns });
    }

    fn print(&self, what: &str, blocks: u64) {
        let (mean, longest) = (self.ns as f64 / self.n.max(1) as f64 / 1e3, self.longest as f64 / 1e3);
        println!("  {what}: {}, {mean:.2} us each, {longest:.0} us the longest, {:.1} ns a block", self.n, self.ns as f64 / blocks as f64);
    }
}

#[derive(Clone, Copy, Default)]
struct Did {
    blocks: u64,
    /// Waits for the lock.
    lock: Times,
    /// From wanting into translated code to being there: another's eviction, when that stops everyone.
    entering: Times,
    /// Making room itself.
    evicting: Times,
    retiring: Times,
}

/// Whether the blocks are really translated, or all the same made before.
#[derive(Clone, Copy, PartialEq)]
enum Work {
    Generate,
    Nothing,
}

fn same() -> Unit {
    let mut code = vec![0; 368];
    (code[8], code[16]) = (100, 100);
    let exits = vec![Exit { at: 8, kind: ExitKind::SamePage, target: 0 }, Exit { at: 16, kind: ExitKind::Indirect, target: 0 }];
    let points = (0..10).map(|i| Point { host: i * 12, guest: i as u16 * 4, flags: FlagsAt::Host }).collect();
    Unit { code, source_len: 40, exits, points, outer: Some(0) }
}

struct Vcpu<'a> {
    cpu: usize,
    cache: &'a Cache,
    grace: &'a Grace,
    host: &'a Memory,
    next: &'a AtomicU64,
    did: Did,
    before: Took,
    version: Version,
}

impl<'a> Vcpu<'a> {
    fn enter(&mut self) -> Inside<'a> {
        let from = Instant::now();
        loop {
            let Some(inside) = self.grace.enter(self.cpu) else {
                self.grace.park(self.cpu);
                continue;
            };
            let mut stays = true;
            while stays && self.host.asked[self.cpu].swap(false, Relaxed) {
                stays = inside.point() == Polled::GoOn;
            }
            if stays {
                self.did.entering.since(from);
                return inside;
            }
        }
    }

    /// Adds what the thread has waited for the lock since the last call, which is a wait or two.
    fn note(&mut self) {
        let now = waited()[Wait::Lock as usize];
        let ns = now.ns - self.before.ns;
        self.did.lock.add(Times { n: now.times - self.before.times, ns, longest: ns });
        self.before = now;
    }

    fn run(mut self, work: Work, lasts: Duration) -> Did {
        self.before = waited()[Wait::Lock as usize];
        let page: Vec<u8> = GUEST.iter().copied().cycle().take(4096).collect();
        let (mut x, mut u) = (Mixer(self.cpu as u64), same());
        let mut recent = [key(0); 64];
        let (mut later, mut from) = (Vec::new(), None);
        let (mut n, mut left) = (0, 0);
        let started = Instant::now();
        while started.elapsed() < lasts {
            // A page of code at a time.
            if left == 0 {
                (n, left) = (self.next.fetch_add(EACH, Relaxed), EACH);
            }
            (n, left) = (n + 1, left - 1);
            let k = key(n - 1);

            let inside = self.enter();
            for _ in 0..5 {
                black_box(self.cache.find(&inside, &recent[x.below(64) as usize]));
            }
            assert!(self.cache.find(&inside, &k).is_none());
            drop(inside);

            let number = self.cache.page(&k);
            self.note();
            // It stays inside for the lookup, as the runtime does.
            let mut inside = loop {
                let source =
                    self.cache.watch(k.frame, !0).clear(self.cache, self.grace, Some(self.cpu), self.host).wait(self.cache, self.host);
                self.note();
                match work {
                    Work::Generate => {
                        let at = (k.pc % 4096) as usize;
                        generate(HostCpu::default(), &Model::ANDROID, &k, number.map(|p| p.0), &page[at..], &mut u)
                            .expect("plain instructions");
                    }
                    Work::Nothing => u.exits[0].target = key(n).pc,
                }
                let (made, inside) = self.publish(&source, &k, number, &u);
                self.note();
                let Err(e) = made else { break inside };
                drop(inside);
                assert!(e != Refused::Broken);
                if let Refused::Full(seen) = e {
                    let from = Instant::now();
                    self.make_room(seen);
                    self.did.evicting.since(from);
                    self.note();
                }
            };
            self.did.blocks += 1;
            if self.did.blocks.is_multiple_of(8) {
                inside = None;
                let from = Instant::now();
                self.retire();
                self.did.retiring.since(from);
                self.note();
            }

            let inside = inside.unwrap_or_else(|| self.enter());
            let Some(block) = self.cache.find(&inside, &k) else {
                from = None;
                continue;
            };
            self.host.filled[(block.entry / REGION) as usize].fetch_add(u.code.len().next_multiple_of(16) as u64, Relaxed);
            if let Some((from, exit)) = from {
                let link = Link { from, exit, to: block.id };
                if self.cache.link(link, self.host) == Linked::Later {
                    later.push(link);
                }
                if later.len() == 64 {
                    self.cache.link_all(&later, self.host);
                    later.clear();
                }
                self.note();
            }
            drop(inside);
            recent[self.did.blocks as usize % 64] = k;
            from = u.exits.iter().position(|e| e.target == key(n).pc).map(|e| (block.id, e as u16));
        }
        self.did
    }
}

#[test]
#[ignore = "a measurement"]
fn stress_translators() {
    let var = |name: &str, or: &str| std::env::var(name).unwrap_or_else(|_| or.to_string());
    let lasts = Duration::from_millis(var("STRESS_MS", "1500").parse().expect("a number"));
    let threads: Vec<usize> = var("STRESS_THREADS", "1 2 4 8 16").split_whitespace().map(|n| n.parse().expect("a number")).collect();
    println!("{} CPUs", std::thread::available_parallelism().expect("a number"));
    for work in [Work::Generate, Work::Nothing] {
        for &threads in &threads {
            let grace = Grace::new(threads);
            let cache = Cache::new(SIZE, FRAMES as usize, threads).expect("room");
            let zeros = |n: u32| (0..n).map(|_| AtomicU64::new(0)).collect();
            let asked = (0..threads).map(|_| AtomicBool::new(false)).collect();
            let host =
                Memory { code: zeros(SIZE / 8), asked, filled: Default::default(), wasted: AtomicU64::new(0), closed: AtomicU64::new(0) };
            let next = AtomicU64::new(0);
            let mut versions: Vec<Version> = (0..threads).map(|_| Version::default()).collect();
            let mut round = |lasts| {
                let all: Vec<_> = std::thread::scope(|s| {
                    let (cache, grace, host, next) = (&cache, &grace, &host, &next);
                    let vcpu =
                        |(cpu, version)| Vcpu { cpu, cache, grace, host, next, did: Did::default(), before: Took::default(), version };
                    let all: Vec<_> = std::mem::take(&mut versions)
                        .into_iter()
                        .enumerate()
                        .map(vcpu)
                        .map(|v| s.spawn(move || v.run(work, lasts)))
                        .collect();
                    all.into_iter().map(|t| t.join().expect("a vCPU")).collect()
                });
                versions = (0..threads).map(|_| Version::default()).collect();
                let mut sum = Did::default();
                for d in all {
                    sum.blocks += d.blocks;
                    sum.lock.add(d.lock);
                    sum.entering.add(d.entering);
                    sum.evicting.add(d.evicting);
                    sum.retiring.add(d.retiring);
                }
                sum
            };
            let count = || cache.evictions();
            let empty = count();
            while count() == empty {
                round(Duration::from_millis(100));
            }
            host.closed.store(0, Relaxed);
            host.wasted.store(0, Relaxed);
            let started = Instant::now();
            let did = round(lasts);
            let what = if work == Work::Generate { "translating" } else { "publishing only" };
            println!("{what}, {threads} vCPUs: {:.0} blocks a second", did.blocks as f64 / started.elapsed().as_secs_f64());
            did.lock.print("waits for the lock", did.blocks);
            did.entering.print("ways in", did.blocks);
            did.evicting.print("evictions waited for", did.blocks);
            did.retiring.print("retirements", did.blocks);
            let closed = host.closed.load(Relaxed);
            let wasted = host.wasted.load(Relaxed) as f64 / closed.max(1) as f64 / f64::from(REGION) * 100.0;
            println!("  {closed} regions closed, {wasted:.2}% of them wasted");
        }
    }
}

// What differs between versions of the cache that this has measured.

#[derive(Default)]
struct Version {
    room: Room,
}

type Published<'a> = (Result<BlockId, Refused>, Option<Inside<'a>>);

impl<'a> Vcpu<'a> {
    fn publish(&mut self, source: &Source, key: &Key, page: Option<PageId>, unit: &Unit) -> Published<'a> {
        let inside = self.enter();
        let made = self.cache.publish(&inside, &mut self.version.room, source, &Made { key, page, beyond: None, unit }, self.host);
        (made, Some(inside))
    }

    fn make_room(&self, seen: Evictions) {
        self.cache.evict(self.grace, Some(self.cpu), seen, self.host);
    }

    fn retire(&self) {
        self.cache.retire(20, self.grace, self.host);
    }
}
