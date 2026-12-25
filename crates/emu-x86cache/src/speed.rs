//! What the cache costs: `cargo test --release -- --ignored --nocapture speed`.

use std::hint::black_box;
use std::time::Instant;

use emu_x86cpu::CodeMode;
use emu_x86gen::{Exit, ExitKind, FlagsAt, Key, Point, Unit};

use super::tests::Mixer;
use super::*;

/// Code goes nowhere: what is measured is the bookkeeping.
struct Nowhere;
impl Host for Nowhere {
    fn write(&self, _: u32, _: &[u8]) {}
    fn stored(&self, _: BlockId) {}
    fn close(&self, _: u32) {}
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

/// Block `n` from vCPU `cpu`.
fn publish(cache: &Cache, grace: &Grace, cpu: usize, room: &mut Room, n: u64, unit: &Unit) -> Result<BlockId, Refused> {
    let k = key(n);
    let source = cache.watch(k.frame, !0).clear(cache, grace, None, &Nowhere).wait(cache, &Nowhere);
    let inside = grace.enter(cpu).expect("nobody stops it");
    cache.publish(&inside, room, &source, &Made { key: &k, page: cache.page(&k), unit }, &Nowhere)
}

fn filled(blocks: u64, grace: &Grace) -> (Cache, Vec<BlockId>, Room) {
    let cache = Cache::new(256 << 20, PAGES as usize, 4).expect("room");
    let units: Vec<Unit> = (0..1000).map(|n| unit(n + 1)).collect();
    let (mut room, started) = (Room::default(), Instant::now());
    // The target's address is wrong in most: only the test of links uses it, on the first thousand.
    let ids = (0..blocks).map(|n| publish(&cache, grace, 0, &mut room, n, &units[n as usize % 1000]).expect("room"));
    let ids = ids.collect();
    per(&format!("watch and publish, {blocks} blocks"), blocks, started);
    (cache, ids, room)
}

#[test]
#[ignore = "a measurement"]
fn speed_lookup() {
    for blocks in [20_000, 200_000, 1_000_000] {
        let grace = Grace::new(4);
        let (cache, ..) = filled(blocks, &grace);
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

/// What a vCPU asks when it leaves a block for the interpreter, or through an exit.
#[test]
#[ignore = "a measurement"]
fn speed_host_offsets() {
    const N: u64 = 5_000_000;
    let grace = Grace::new(4);
    let (cache, ..) = filled(1_000_000, &grace);
    let inside = grace.enter(0).expect("nobody stops it");
    let entries: Vec<u32> = (0..1_000_000).map(|n| cache.find(&inside, &key(n)).expect("it is there").entry).collect();
    // A few places come again and again; others only once.
    for blocks in [1_000, 1_000_000] {
        let ask = |what: &str, f: &dyn Fn(u32) -> bool| {
            let (mut x, started) = (Mixer(0), Instant::now());
            for _ in 0..N {
                assert!(f(entries[x.below(blocks) as usize] + 90));
            }
            per(&format!("{what} of one of {blocks} blocks"), N, started);
        };
        ask("nothing", &|host| black_box(host) != 0);
        ask("the guest instruction", &|host| cache.point(&inside, host).is_some());
        ask("the number", &|host| cache.block_at(&inside, host).is_some());
        ask("whether it is there", &|host| cache.still_has(&inside, host));
    }
}

/// Lookups while a fourth thread adds and removes blocks all the time.
#[test]
#[ignore = "a measurement"]
fn speed_lookup_beside_a_writer() {
    let grace = Grace::new(4);
    let (cache, ..) = filled(200_000, &grace);
    let over = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let (u, mut room) = (unit(1), Room::default());
            let mut n = 0;
            while !over.load(std::sync::atomic::Ordering::Relaxed) {
                let k = key(200_000 + n % 1000);
                if let Err(Refused::Full(_)) = publish(&cache, &grace, 3, &mut room, 200_000 + n % 1000, &u) {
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
        over.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}

#[test]
#[ignore = "a measurement"]
fn speed_link_invalidate_evict() {
    let grace = Grace::new(4);
    let (cache, ids, mut room) = filled(1_000_000, &grace);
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
        publish(&cache, &grace, 0, &mut room, n, &u).expect("room");
    }
    per("watch and publish, when the table is large", 270_000, started);
    loop {
        let started = Instant::now();
        match cache.retire(500, &grace, &Nowhere) {
            0 => break,
            n => retired += n,
        }
        most = most.max(started.elapsed().as_secs_f64() * 1e6);
    }
    println!("retiring {retired} blocks, 500 at a time: {most:.0} us at most");
    for _ in 0..4 {
        let started = Instant::now();
        cache.evict(&grace, None, cache.evictions(), &Nowhere).expect("nobody else does");
        // The first was retired.
        println!("evicting a region of 16 MiB (80,000 blocks): {:.2} ms", started.elapsed().as_secs_f64() * 1e3);
    }
}
