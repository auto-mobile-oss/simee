//! What the cache costs: `cargo test --release -- --ignored --nocapture speed`.

use std::hint::black_box;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

use emu_x86cpu::CodeMode;
use emu_x86gen::{Exit, ExitKind, FlagsAt, Key, Moves, Point, Spot, Unit, What};

use super::tests::Mixer;
use super::*;
use crate::books::pack;

/// Code goes nowhere: what is measured is the bookkeeping.
struct Nowhere;
impl Host for Nowhere {
    fn write(&self, _: NewCode<'_>) {}
    fn read(&self, _: u32, _: &mut [u8]) {}
    fn patch(&self, p: Patch) {
        black_box(p);
    }
    fn serialize(&self) {}
    fn forget(&self, _: usize) {}
    fn clear_write_tags(&self, _: usize, _: u64) {}
    fn poke(&self, _: usize) {}
}

const PAGES: u64 = 1 << 16;

/// Block `n` of many: 20 a page of 48 bytes each, as an Android guest's pages of code are.
fn key(n: u64) -> Key {
    let page = n / 20 % PAGES;
    Key { pc: 0x7f12_0000_0000 + ((n / 20) << 12) + n % 20 * 48, frame: page << 12, mode: CodeMode(0x4e) }
}

fn unit(next: u64) -> Unit {
    let mut code = vec![0; 200];
    code[8] = 100;
    code[16] = 100;
    let kind = if next.is_multiple_of(20) { ExitKind::OtherPage } else { ExitKind::SamePage };
    let exits = vec![Exit { at: 8, kind, target: key(next).pc }, Exit { at: 16, kind: ExitKind::Indirect, target: 0 }];
    let points = (0..10).map(|i| Point { host: i * 12, guest: i as u16 * 4, flags: FlagsAt::Host }).collect();
    Unit { code, source_len: 40, exits, points, outer: Some(0) }
}

fn per(what: &str, n: u64, started: Instant) {
    println!("{what}: {:.1} ns", started.elapsed().as_nanos() as f64 / n as f64);
}

fn filled(blocks: u64, grace: &Grace) -> (Cache, Vec<BlockId>) {
    let cache = Cache::new(256 << 20, PAGES as usize, 4).expect("room");
    let units: Vec<Unit> = (0..1000).map(|n| unit(n + 1)).collect();
    let started = Instant::now();
    let ids = (0..blocks).map(|n| {
        let k = key(n);
        let source = cache.watch(k.frame, !0).clear(&cache, grace, None, &Nowhere).wait(&cache, &Nowhere);
        // The target's address is wrong in most: only the test of links uses it, on the first thousand.
        cache.publish(&source, &k, cache.page(&k), &units[n as usize % 1000], None, &Nowhere).expect("room")
    });
    let ids = ids.collect();
    per(&format!("watch and publish, {blocks} blocks"), blocks, started);
    (cache, ids)
}

#[test]
#[ignore = "a measurement"]
fn speed_lookup() {
    for blocks in [20_000, 200_000, 1_000_000] {
        let grace = Grace::new(4);
        let (cache, _) = filled(blocks, &grace);
        const N: u64 = 5_000_000;
        let (mut x, started) = (Mixer(0), Instant::now());
        for _ in 0..N {
            black_box(key(x.below(blocks)));
        }
        per("making a key, in each lookup below", N, started);
        for threads in [1, 4] {
            let started = Instant::now();
            std::thread::scope(|s| {
                for t in 0..threads {
                    let (cache, grace) = (&cache, &grace);
                    s.spawn(move || {
                        let inside = grace.enter(t).expect("nobody stops it");
                        let mut x = Mixer(t as u64);
                        for _ in 0..N {
                            assert!(cache.find(&inside, &key(x.below(blocks))).is_some());
                        }
                    });
                }
            });
            per(&format!("lookup at random among {blocks}, {threads} threads, each"), N, started);
        }
    }
}

/// How long [`Cache::copy`]'s two steps take: the second is what it holds the lock for. In order, as code is found again in another
/// process, and at random, where nothing is in the CPU's caches.
#[test]
#[ignore = "a measurement"]
fn speed_copies() {
    const N: u64 = 200_000;
    // 272 bytes, with five fields that depend on the address: about a mean block.
    let made = |k: &Key, n: u64| {
        let mut u = unit(n + 1);
        u.code.resize(272, 0);
        u.code[40..48].copy_from_slice(&k.pc.to_le_bytes());
        let spots = [(40, What::Address), (56, What::Low), (72, What::Entry), (88, What::Low), (104, What::Number)];
        (u, Moves { spots: spots.map(|(at, what)| Spot { at, what }).to_vec(), pinned: false })
    };
    let grace = Grace::new(1);
    let memory = Memory { code: (0..SIZE / 8).map(|_| AtomicU64::new(1)).collect(), asked: Default::default() };
    let cache = Cache::new(SIZE, PAGES as usize, 1).expect("room");
    let show = |what: &str, each: &mut Vec<Duration>| {
        let mean = each.iter().sum::<Duration>().as_nanos() as f64 / each.len() as f64;
        each.sort_unstable();
        let at = |part: f64| each[(each.len() as f64 * part) as usize].as_nanos();
        println!("{what}: {mean:.0} ns; half in {} ns, 99% in {} ns, 99.99% in {} ns", at(0.5), at(0.99), at(0.9999));
    };
    let (mut looks, mut watches, mut publishes) = (Vec::new(), Vec::new(), Vec::new());
    for n in 0..N {
        let (k, (u, moves)) = (key(n), made(&key(n), n));
        let began = Instant::now();
        let page = cache.page(&k);
        let asked = Instant::now();
        let watched = cache.watch(k.frame, !0);
        watches.push(asked.elapsed());
        let source = watched.clear(&cache, &grace, None, &memory).wait(&cache, &memory);
        let ready = Instant::now();
        cache.publish(&source, &k, page, &u, Some(&moves), &memory).expect("room");
        publishes.push(ready.elapsed());
        looks.push(asked - began);
    }
    // What a translation holds the lock for, beside the generator, which doesn't. A look at the clock is in each.
    show("the page's number", &mut looks);
    show("watching", &mut watches);
    show("publishing", &mut publishes);
    let inside = grace.enter(0).expect("nobody stops it");
    let mut x = Mixer(0);
    for (round, (what, random)) in [("in order", false), ("at random", true)].into_iter().enumerate() {
        let mut keys: Vec<Key> = (0..N).map(key).map(|k| Key { pc: k.pc + ((round as u64 + 1) << 36), ..k }).collect();
        if random {
            keys.sort_by_cached_key(|_| x.below(u64::MAX));
        }
        let (mut finds, mut holds, mut copied) = (Vec::new(), Vec::new(), 0);
        for k in &keys {
            let k = pack(k).expect("a key");
            let began = Instant::now();
            let sibling = cache.find_sibling(&inside, k, &memory);
            finds.push(began.elapsed());
            let Some(sibling) = sibling else { continue };
            let began = Instant::now();
            copied += u64::from(matches!(cache.copy_sibling(&inside, sibling, k, &memory, true, &mut Vec::new()), Copied::Block(_)));
            holds.push(began.elapsed());
        }
        show(&format!("finding and reading {what}"), &mut finds);
        show(&format!("a copy {what} under the lock, {copied} of {N} done"), &mut holds);
        // The hints have no room for all of them.
        assert!(copied > N * 99 / 100, "{copied}");
    }
}

/// What a vCPU asks when it leaves a block for the interpreter, or through an exit.
#[test]
#[ignore = "a measurement"]
fn speed_host_offsets() {
    const N: u64 = 5_000_000;
    let grace = Grace::new(4);
    let (cache, _) = filled(1_000_000, &grace);
    let inside = grace.enter(0).expect("nobody stops it");
    let entries: Vec<u32> = (0..1_000_000).map(|n| cache.find(&inside, &key(n)).expect("it is there").entry).collect();
    // A few places come again and again; others only once.
    for blocks in [1_000, 1_000_000] {
        for threads in [1, 4] {
            let ask = |what: &str, f: &(dyn Fn(u32) -> bool + Sync)| {
                let started = Instant::now();
                std::thread::scope(|s| {
                    for t in 0..threads {
                        let entries = &entries;
                        s.spawn(move || {
                            let mut x = Mixer(t);
                            (0..N).for_each(|_| assert!(f(entries[x.below(blocks) as usize])));
                        });
                    }
                });
                per(&format!("{what} of one of {blocks} blocks, {threads} threads, each"), N, started);
            };
            ask("nothing", &|entry| black_box(entry) != 1);
            ask("the guest instruction", &|entry| cache.point(&inside, entry + 90).is_some());
            ask("the number", &|entry| cache.block_at(&inside, entry + 90).is_some());
            ask("whether it is there", &|entry| cache.still_has(&inside, entry + 90));
        }
        // The number of a block's page, for who just found the block.
        for threads in [1, 4] {
            let started = Instant::now();
            std::thread::scope(|s| {
                for t in 0..threads {
                    let (cache, inside) = (&cache, &inside);
                    s.spawn(move || {
                        let mut x = Mixer(t);
                        for _ in 0..N {
                            let k = key(x.below(blocks));
                            let block = cache.find(inside, &k).expect("it is there");
                            assert!(cache.page_of(inside, block).is_some());
                        }
                    });
                }
            });
            per(&format!("finding one of {blocks} blocks and its page's number, {threads} threads, each"), N, started);
        }
    }
}

/// Lookups while a fourth thread adds and removes blocks all the time.
#[test]
#[ignore = "a measurement"]
fn speed_lookup_beside_a_writer() {
    let grace = Grace::new(4);
    let (cache, _) = filled(200_000, &grace);
    let over = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let u = unit(1);
            let mut n = 0;
            while !over.load(Relaxed) {
                let k = key(200_000 + n % 1000);
                let source = cache.watch(k.frame, !0).clear(&cache, &grace, None, &Nowhere).wait(&cache, &Nowhere);
                if let Err(Refused::Full(_)) = cache.publish(&source, &k, cache.page(&k), &u, None, &Nowhere) {
                    break;
                }
                let _ = cache.store(k.frame, 4096, &Nowhere, || ());
                n += 1;
            }
            println!("the writer went round {n} times");
        });
        let readers: Vec<_> = (0..3)
            .map(|t| {
                let (cache, grace) = (&cache, &grace);
                s.spawn(move || {
                    let inside = grace.enter(t).expect("nobody stops it");
                    let (mut x, started) = (Mixer(t as u64), Instant::now());
                    for _ in 0..3_000_000 {
                        assert!(cache.find(&inside, &key(x.below(200_000))).is_some());
                    }
                    per("lookup beside a writer", 3_000_000, started);
                })
            })
            .collect();
        for r in readers {
            r.join().expect("a reader");
        }
        over.store(true, Relaxed);
    });
}

#[test]
#[ignore = "a measurement"]
fn speed_link_invalidate_evict() {
    let grace = Grace::new(4);
    let (cache, ids) = filled(1_000_000, &grace);
    // Only the first thousand have the right targets; go through them again and again.
    let links: Vec<_> = (0..999).map(|n| Link { from: ids[n], exit: 0, to: ids[n + 1] }).collect();
    let started = Instant::now();
    let linked = cache.link_all(&links, &Nowhere);
    per(&format!("link ({linked} of 999)"), 999, started);

    let started = Instant::now();
    let gone: usize = (0..999).map(|n| cache.store(key(n).frame + key(n).pc % 4096, 1, &Nowhere, || ()).1.gone().len()).sum();
    per(&format!("store to code, {gone} blocks removed, without serializing or waiting"), 999, started);

    // The page keeps blocks, but not in its last line.
    let at = key(500_000).frame + 4000;
    let _ = cache.store(at, 8, &Nowhere, || ());
    let started = Instant::now();
    for i in 0..10_000_000u64 {
        let _ = black_box(cache.store(at, 8, &Nowhere, || black_box(i)));
    }
    per("store beside code", 10_000_000, started);

    let started = Instant::now();
    for _ in 0..1_000_000 {
        drop(black_box(grace.enter(0)));
    }
    per("enter and leave", 1_000_000, started);

    let mut most = 0.0f64;
    let started = Instant::now();
    let mut retired = 0;
    // A million blocks leave three regions empty. The last has to be half full.
    let u = unit(1);
    for n in 1_000_000..1_270_000 {
        let source = cache.watch(key(n).frame, !0).clear(&cache, &grace, None, &Nowhere).wait(&cache, &Nowhere);
        cache.publish(&source, &key(n), cache.page(&key(n)), &u, None, &Nowhere).expect("room");
    }
    per("watch and publish, when the table is large", 270_000, started);
    loop {
        let started = Instant::now();
        match cache.retire(32, &Nowhere) {
            0 => break,
            n => retired += n,
        }
        most = most.max(started.elapsed().as_secs_f64() * 1e6);
    }
    println!("retiring {retired} blocks, 32 at a time: {most:.0} us at most");
    for _ in 0..4 {
        let started = Instant::now();
        let _ = cache.evict(&grace.exclusive(None, &|_| ()), cache.evictions(), &Nowhere);
        // The first was retired.
        println!("evicting a region of 16 MiB (80,000 blocks): {:.2} ms", started.elapsed().as_secs_f64() * 1e3);
    }
}

/// Code goes to memory, as much as there is of it, and a vCPU hears what it is asked.
struct Memory {
    code: Vec<AtomicU64>,
    asked: [AtomicBool; VCPUS],
}

impl Host for Memory {
    fn write(&self, NewCode { at, code, .. }: NewCode<'_>) {
        for (word, bytes) in self.code[at as usize / 8..].iter().zip(code.as_chunks().0) {
            word.store(u64::from_le_bytes(*bytes), Relaxed);
        }
    }
    fn read(&self, at: u32, into: &mut [u8]) {
        for (word, bytes) in self.code[at as usize / 8..].iter().zip(into.as_chunks_mut().0) {
            *bytes = word.load(Relaxed).to_le_bytes();
        }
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

const VCPUS: usize = 4;
const SIZE: u32 = 256 << 20;

/// What the vCPUs waited for the cache's lock, in ns.
#[derive(Clone, Copy, Default)]
struct Locked {
    sum: u64,
    times: u64,
    longest: u64,
}

impl Locked {
    /// Adds what the thread has waited since `before`, which was a wait or two.
    fn note(&mut self, before: &mut Took) {
        let now = waited()[Wait::Lock as usize];
        let ns = now.ns - before.ns;
        (self.sum, self.times, self.longest) = (self.sum + ns, self.times + now.times - before.times, self.longest.max(ns));
        *before = now;
    }

    fn add(&mut self, other: &Locked) {
        (self.sum, self.times, self.longest) = (self.sum + other.sum, self.times + other.times, self.longest.max(other.longest));
    }

    fn print(&self, what: &str, blocks: u64) {
        let mean = self.sum as f64 / self.times.max(1) as f64 / 1e3;
        let (each, longest) = (self.sum as f64 / blocks as f64, self.longest as f64 / 1e3);
        println!("{what}: {} waits for the lock, {mean:.2} us each, {longest:.0} us the longest; {each:.0} ns a block", self.times);
    }
}

/// What one vCPU of [`speed_four_vcpus`] did.
#[derive(Clone, Copy, Default)]
struct Did {
    blocks: u64,
    /// In `retire`, and in everything else.
    retiring: Locked,
    others: Locked,
    retires: u64,
    retire_ns: u64,
    longest_retire: u64,
}

/// A vCPU's work beside running code: for each block that it makes a few lookups, what the block before it asked for, a link, and now and then
/// a retirement and a store to code. `every` is the time from one block to the next, none for no pause.
fn vcpu(cpu: usize, cache: &Cache, grace: &Grace, host: &Memory, next: &AtomicU64, every: Option<Duration>, lasts: Duration) -> Did {
    let enter = || loop {
        let Some(inside) = grace.enter(cpu) else {
            grace.park(cpu);
            continue;
        };
        let mut stays = true;
        while stays && host.asked[cpu].swap(false, Relaxed) {
            stays = inside.point() == Polled::GoOn;
        }
        if stays {
            return inside;
        }
    };
    let (mut did, mut x, mut before) = (Did::default(), Mixer(cpu as u64), waited()[Wait::Lock as usize]);
    let mut u = Unit { code: vec![0; 368], ..unit(1) };
    (u.code[8], u.code[16]) = (100, 100);
    let mut recent = [(key(0), 0); 64];
    let mut later = Vec::new();
    let (mut n, mut left) = (0, 0);
    let mut from = None;
    let started = Instant::now();
    while started.elapsed() < lasts {
        // A page of code at a time.
        if left == 0 {
            (n, left) = (next.fetch_add(20, Relaxed), 20);
        }
        (n, left) = (n + 1, left - 1);
        let k = key(n - 1);
        u.exits[0] = Exit { at: 8, kind: if n.is_multiple_of(20) { ExitKind::OtherPage } else { ExitKind::SamePage }, target: key(n).pc };

        let inside = enter();
        for _ in 0..5 {
            black_box(cache.find(&inside, &recent[x.below(64) as usize].0));
        }
        assert!(cache.find(&inside, &k).is_none());
        // Accesses that miss, in the blocks it is in, and the exit it leaves through at last.
        for _ in 0..3 {
            let (_, entry) = recent[x.below(did.blocks.clamp(1, 64)) as usize];
            black_box(cache.point(&inside, entry + 60));
            did.others.note(&mut before);
        }
        if let Some(entry) = from.take() {
            from = cache.block_at(&inside, entry + 12).map(|b| b.0);
            did.others.note(&mut before);
        }
        drop(inside);

        did.others.note(&mut before);
        loop {
            let (watched, page) = cache.watch_for(&k, !0);
            let source = watched.clear(cache, grace, Some(cpu), host).wait(cache, host);
            did.others.note(&mut before);
            let made = cache.publish(&source, &k, page, &u, None, host);
            did.others.note(&mut before);
            match made {
                Err(Refused::Full(seen)) => {
                    let stopped = grace.exclusive(Some(cpu), &|c| host.poke(c));
                    let _ = cache.evict(&stopped, seen, host);
                    drop(stopped);
                    did.others.note(&mut before);
                }
                made => {
                    // Another vCPU's store may have been in the way.
                    assert!(made != Err(Refused::Broken));
                    break;
                }
            }
        }
        did.blocks += 1;
        if did.blocks.is_multiple_of(16) {
            let started = Instant::now();
            cache.retire(32, host);
            let ns = started.elapsed().as_nanos() as u64;
            did.retiring.note(&mut before);
            (did.retires, did.retire_ns, did.longest_retire) = (did.retires + 1, did.retire_ns + ns, did.longest_retire.max(ns));
        }

        let inside = enter();
        let Some(block) = cache.find(&inside, &k) else {
            from = None;
            continue;
        };
        black_box(cache.page_of(&inside, block));
        did.others.note(&mut before);
        if let Some(from) = from {
            let link = Link { from: BlockId(from), exit: 0, to: block.id };
            if cache.link(link, host) == Linked::Later {
                later.push(link);
            }
            did.others.note(&mut before);
            if later.len() == 64 {
                cache.link_all(&later, host);
                later.clear();
                did.others.note(&mut before);
            }
        }
        drop(inside);
        recent[did.blocks as usize % 64] = (k, block.entry);
        from = Some(block.entry);
        if did.blocks.is_multiple_of(500) {
            let (k, _) = recent[x.below(64) as usize];
            let _ = cache.store(k.frame + k.pc % 4096, 8, host, || ());
            did.others.note(&mut before);
        }
        if let Some(every) = every {
            while started.elapsed() < every * did.blocks as u32 {
                std::hint::spin_loop();
            }
        }
    }
    did
}

/// The lock under what four vCPUs do to it, once every region has been filled: as many blocks as Android's boot makes, and as many as can be.
#[test]
#[ignore = "a measurement"]
fn speed_four_vcpus() {
    let grace = Grace::new(VCPUS);
    let cache = Cache::new(SIZE, PAGES as usize, VCPUS).expect("room");
    let code = (0..SIZE / 8).map(|_| AtomicU64::new(0)).collect();
    let host = Memory { code, asked: [const { AtomicBool::new(false) }; VCPUS] };
    let next = AtomicU64::new(0);
    let round = |every, lasts| {
        let all: Vec<Did> = std::thread::scope(|s| {
            let (cache, grace, host, next) = (&cache, &grace, &host, &next);
            let all: Vec<_> = (0..VCPUS).map(|c| s.spawn(move || vcpu(c, cache, grace, host, next, every, lasts))).collect();
            all.into_iter().map(|t| t.join().expect("a vCPU")).collect()
        });
        let mut sum = Did::default();
        for d in &all {
            sum.retiring.add(&d.retiring);
            sum.others.add(&d.others);
            (sum.blocks, sum.retires, sum.retire_ns) = (sum.blocks + d.blocks, sum.retires + d.retires, sum.retire_ns + d.retire_ns);
            sum.longest_retire = sum.longest_retire.max(d.longest_retire);
        }
        sum
    };
    // Until it is full.
    while next.load(Relaxed) < u64::from(SIZE / 368) {
        round(None, Duration::from_millis(200));
    }
    let paced = Some(Duration::from_secs(1) / 15_000);
    for (what, every, lasts) in [("15,000 blocks a second each", paced, 8), ("flat out", None, 4)] {
        let did = round(every, Duration::from_secs(lasts));
        println!("{what}: {:.0} blocks a second", did.blocks as f64 / lasts as f64);
        did.others.print("  all but retiring", did.blocks);
        did.retiring.print("  retiring", did.blocks);
        let (each, longest) = (did.retire_ns as f64 / did.retires as f64 / 1e3, did.longest_retire as f64 / 1e3);
        println!("  {} retirements: {each:.1} us each, {longest:.0} us the longest", did.retires);
    }
}
