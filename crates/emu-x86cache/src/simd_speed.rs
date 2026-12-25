//! What a boot asked of the tables, asked again (`SIMEE_X86_RECORD_FILE`), of several forms of them.

use std::collections::HashMap;
use std::fs::File;
use std::hash::BuildHasherDefault;
use std::hint::black_box;
use std::io::{BufReader, Read};
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use emu_x86math::Regions;

use crate::books::{Books, Mix, New};
use crate::table::{Packed, Table};
use crate::{Block, BlockId, Host, Patch};

/// A find, a find and then the page's number, an insertion, a removal, an eviction.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Find,
    Both,
    Insert,
    Remove,
    Evict,
}

struct Op {
    pc: u64,
    place: u64,
    block: u64,
}

struct Record {
    kinds: Vec<Kind>,
    ops: Vec<Op>,
    /// Lengths of the insertions' blocks, and host offsets with how many insertions and evictions went before.
    lens: Vec<u32>,
    offsets: Vec<(u32, u32)>,
}

fn record() -> Option<&'static Record> {
    static RECORD: OnceLock<Option<Record>> = OnceLock::new();
    RECORD.get_or_init(read).as_ref()
}

fn read() -> Option<Record> {
    let Ok(path) = std::env::var("SIMEE_X86_RECORD_FILE") else {
        println!("skipped: SIMEE_X86_RECORD_FILE names no record");
        return None;
    };
    let mut from = BufReader::with_capacity(1 << 20, File::open(path).expect("the record"));
    let mut r = Record { kinds: Vec::new(), ops: Vec::new(), lens: Vec::new(), offsets: Vec::new() };
    let mut changes = 0;
    let mut op = [0];
    while from.read_exact(&mut op).is_ok() {
        let mut word = || {
            let mut b = [0; 8];
            from.read_exact(&mut b).map(|()| u64::from_le_bytes(b))
        };
        let mut words = |n: usize| -> std::io::Result<[u64; 3]> {
            let mut all = [0; 3];
            for w in &mut all[..n] {
                *w = word()?;
            }
            Ok(all)
        };
        let (n, kind) = match op[0] {
            b'f' => (2, Kind::Find),
            b'p' => (2, Kind::Both),
            b'i' => (3, Kind::Insert),
            b'r' => (3, Kind::Remove),
            b'e' => (0, Kind::Evict),
            b'a' | b'x' => (1, Kind::Find),
            other => panic!("no operation {other}"),
        };
        // It ends where the boot was cut off.
        let Ok([pc, place, block]) = words(n) else { break };
        match op[0] {
            b'a' => r.lens.push(pc as u32),
            b'x' => r.offsets.push((pc as u32, changes)),
            // Always of the key that was just looked for.
            b'p' => *r.kinds.last_mut().expect("a find") = Kind::Both,
            _ => {
                r.kinds.push(kind);
                r.ops.push(Op { pc, place, block });
                changes += u32::from(matches!(kind, Kind::Insert | Kind::Evict));
            }
        }
    }
    let cpu = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    println!("{}", cpu.lines().find(|l| l.starts_with("model name")).unwrap_or("an unknown CPU"));
    Some(r)
}

fn unpack(v: u64) -> Block {
    Block { id: BlockId((v >> 32) as u32), entry: v as u32 & !1 }
}

fn packed(b: Option<Block>) -> u64 {
    b.map_or(0, |b| u64::from(b.id.0) << 32 | u64::from(b.entry) | 1)
}

fn page_of(key: Packed) -> (u64, u64) {
    (key.pc >> 12, key.place)
}

trait Arm {
    fn new() -> Self;
    fn find(&self, key: Packed) -> u64;
    fn page(&mut self, key: Packed) -> u32;
    fn insert(&mut self, key: Packed, block: Block);
    fn remove(&mut self, key: Packed, id: BlockId);
    fn evict(&mut self);
}

const BLOCKS: usize = 1 << 24;
const PAGES: usize = 1 << 16;

/// The numbers of pages as `Books` has them.
#[derive(Default)]
struct Numbers {
    pages: Mutex<HashMap<(u64, u64), (u32, u32), BuildHasherDefault<Mix>>>,
    next: u32,
    left: usize,
}

impl Numbers {
    fn page(&mut self, key: Packed) -> u32 {
        let mut pages = self.pages.lock().expect("one thread");
        if let Some(p) = pages.get(&page_of(key)) {
            return p.0;
        }
        if pages.len() >= PAGES.max(2 * self.left) {
            pages.retain(|_, p| p.1 > 0);
            self.left = pages.len();
        }
        self.next += 1;
        pages.insert(page_of(key), (self.next, 0));
        self.next
    }

    fn count(&mut self, key: Packed, by: i32) {
        // A block of a page nobody asked about has no part in the numbers.
        if let Some(p) = self.pages.get_mut().expect("one thread").get_mut(&page_of(key)) {
            p.1 = p.1.wrapping_add_signed(by);
        }
    }

    fn sweep(&mut self) {
        let pages = self.pages.get_mut().expect("one thread");
        pages.retain(|_, p| p.1 > 0);
        self.left = pages.len();
    }
}

/// A form of the table, with the pages' numbers behind the lock.
macro_rules! locked {
    ($name:ident, $module:ident) => {
        struct $name(crate::$module::Table, crate::$module::Writer, Numbers);

        impl Arm for $name {
            fn new() -> $name {
                $name(crate::$module::Table::new(BLOCKS), Default::default(), Numbers::default())
            }
            fn find(&self, key: Packed) -> u64 {
                packed(self.0.find(key))
            }
            fn page(&mut self, key: Packed) -> u32 {
                self.2.page(key)
            }
            fn insert(&mut self, key: Packed, block: Block) {
                self.0.insert(&mut self.1, key, block);
                self.2.count(key, 1);
            }
            fn remove(&mut self, key: Packed, id: BlockId) {
                self.0.remove(&mut self.1, key, id);
                self.2.count(key, -1);
            }
            fn evict(&mut self) {
                self.2.sweep();
            }
        }
    };
}
locked!(Old, old_table);
locked!(InPlace, t_inplace);
locked!(First, t_early);
locked!(Fixed, t_fixed);
locked!(Geometric, t_geo);

/// The numbers in a table too, which takes no lock, with how many blocks each page has in the place of an entry. `MEMO`: a vCPU
/// keeps some to itself until pages lose theirs.
struct Free<const MEMO: usize> {
    blocks: crate::t_geo::Table,
    writer: crate::t_geo::Writer,
    pages: crate::t_geo::Table,
    pages_writer: crate::t_geo::Writer,
    next: u32,
    left: usize,
    losses: u32,
    memo: Vec<(Packed, u32)>,
    seen: u32,
}

impl<const MEMO: usize> Free<MEMO> {
    fn count(&mut self, key: Packed, by: i32) {
        let page = Packed { pc: key.pc >> 12, place: key.place };
        if let Some(p) = self.pages.find(page) {
            self.pages.replace(&mut self.pages_writer, page, Block { entry: p.entry.wrapping_add_signed(by * 2), ..p });
        }
    }

    fn sweep(&mut self) {
        self.pages.retain(&mut self.pages_writer, |p| p.entry != 0);
        self.left = self.pages_writer.len();
        self.losses += 1;
    }

    fn ask(&mut self, page: Packed) -> u32 {
        if let Some(p) = self.pages.find(page) {
            return p.id.0;
        }
        if self.pages_writer.len() >= PAGES.max(2 * self.left) {
            self.sweep();
        }
        self.next += 1;
        self.pages.insert(&mut self.pages_writer, page, Block { id: BlockId(self.next), entry: 0 });
        self.next
    }
}

impl<const MEMO: usize> Arm for Free<MEMO> {
    fn new() -> Self {
        Free {
            blocks: crate::t_geo::Table::new(BLOCKS),
            writer: Default::default(),
            pages: crate::t_geo::Table::new(BLOCKS),
            pages_writer: Default::default(),
            next: 0,
            left: 0,
            losses: 0,
            memo: vec![(Packed { pc: !0, place: 0 }, 0); MEMO],
            seen: 0,
        }
    }
    fn find(&self, key: Packed) -> u64 {
        packed(self.blocks.find(key))
    }
    fn page(&mut self, key: Packed) -> u32 {
        let page = Packed { pc: key.pc >> 12, place: key.place };
        if MEMO == 0 {
            return self.ask(page);
        }
        if self.seen != self.losses {
            self.seen = self.losses;
            self.memo.fill((Packed { pc: !0, place: 0 }, 0));
        }
        let i = page.pc as usize % MEMO;
        if self.memo[i].0 != page {
            self.memo[i] = (page, self.ask(page));
        }
        self.memo[i].1
    }
    fn insert(&mut self, key: Packed, block: Block) {
        self.blocks.insert(&mut self.writer, key, block);
        self.count(key, 1);
    }
    fn remove(&mut self, key: Packed, id: BlockId) {
        self.blocks.remove(&mut self.writer, key, id);
        self.count(key, -1);
    }
    fn evict(&mut self) {
        self.sweep();
    }
}

/// Buckets as they are, but as many as they come to be from the start, and a search that stops at the block.
struct Early {
    home: Vec<[AtomicU64; 16]>,
    spill: Vec<[AtomicU64; 16]>,
    numbers: Numbers,
}

const HOME: u64 = 1 << 18;

impl Early {
    fn walk(&self, key: Packed) -> impl Iterator<Item = &[AtomicU64; 16]> {
        let mut next = Some(&self.home[(key.hash() % HOME) as usize]);
        std::iter::from_fn(move || {
            let b = next?;
            next = b[0].load(Relaxed).checked_sub(1).map(|i| &self.spill[i as usize]);
            Some(b)
        })
    }
}

impl Arm for Early {
    fn new() -> Early {
        Early { home: (0..HOME).map(|_| Default::default()).collect(), spill: Vec::new(), numbers: Numbers::default() }
    }
    fn find(&self, key: Packed) -> u64 {
        for b in self.walk(key) {
            for s in b[1..].chunks_exact(3) {
                if s[0].load(Relaxed) == key.pc && s[1].load(Relaxed) == key.place && s[2].load(Relaxed) != 0 {
                    return s[2].load(Relaxed);
                }
            }
        }
        0
    }
    fn page(&mut self, key: Packed) -> u32 {
        self.numbers.page(key)
    }
    fn insert(&mut self, key: Packed, block: Block) {
        self.numbers.count(key, 1);
        let store = |b: &[AtomicU64; 16]| {
            let empty = b[1..].chunks_exact(3).find(|s| s[2].load(Relaxed) == 0);
            empty
                .inspect(|s| (0..).zip([key.pc, key.place, packed(Some(block))]).for_each(|(i, v): (usize, u64)| s[i].store(v, Release)))
                .is_some()
        };
        if self.walk(key).any(store) {
            return;
        }
        self.spill.push(Default::default());
        store(self.spill.last().expect("just made"));
        let n = self.spill.len() as u64;
        self.walk(key).last().expect("the home bucket")[0].store(n, Release);
    }
    fn remove(&mut self, key: Packed, _: BlockId) {
        self.numbers.count(key, -1);
        for b in self.walk(key) {
            for s in b[1..].chunks_exact(3) {
                if s[0].load(Relaxed) == key.pc && s[1].load(Relaxed) == key.place && s[2].load(Relaxed) != 0 {
                    return s[2].store(0, Release);
                }
            }
        }
    }
    fn evict(&mut self) {
        self.numbers.sweep();
    }
}

/// Other work between two operations: some lines of a large array, page after page. That pushes the tables out of the caches and the
/// host's TLB as fast as its size and the number of lines say.
struct Ring {
    words: Vec<u64>,
    at: usize,
    lines: usize,
}

impl Ring {
    fn new(mib: usize, lines: usize) -> Ring {
        Ring { words: vec![1; mib << 17], at: 0, lines }
    }

    fn walk(&mut self) -> u64 {
        // The next page, and in it other lines each time around.
        self.at += 512 + 8;
        if self.at + 512 > self.words.len() {
            self.at %= 512;
        }
        self.words[self.at..self.at + 8 * self.lines].iter().step_by(8).fold(0, |s, v| s ^ v)
    }
}

/// Which operations are asked: nothing, the changes, the finds too, the numbers too.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum What {
    Nothing,
    Changes,
    Finds,
    All,
}

/// Seconds and answers of the operations from the 60th percent on. Before that all are done, without the ring.
fn pass<A: Arm>(r: &Record, what: What, ring: &mut Ring) -> (f64, [u64; 2]) {
    let mut arm = A::new();
    // The next question depends on the last answer, as a guest's does. The CPU doesn't know that this is 0.
    let nothing = black_box(0u64);
    let mut last = 0;
    let mut run = |range: std::ops::Range<usize>, what: What, ring: Option<&mut Ring>| {
        let mut ring = ring;
        let mut sums = [0u64; 2];
        let started = Instant::now();
        for (&kind, op) in r.kinds[range.clone()].iter().zip(&r.ops[range]) {
            if let Some(ring) = &mut ring {
                last ^= ring.walk();
            }
            let key = Packed { pc: op.pc ^ last & nothing, place: op.place };
            match kind {
                Kind::Find | Kind::Both => {
                    if what >= What::Finds {
                        last = arm.find(key);
                        sums[0] = sums[0].wrapping_mul(31).wrapping_add(last);
                    }
                    if what >= What::All && kind == Kind::Both {
                        let key = Packed { pc: op.pc ^ last & nothing, place: op.place };
                        last = arm.page(key).into();
                        sums[1] = sums[1].wrapping_mul(31).wrapping_add(last);
                    }
                }
                _ if what == What::Nothing => {}
                Kind::Insert => arm.insert(key, unpack(op.block)),
                Kind::Remove => arm.remove(key, BlockId(op.block as u32)),
                Kind::Evict => arm.evict(),
            }
        }
        (started.elapsed().as_secs_f64(), sums)
    };
    let (from, all) = (r.ops.len() / 10 * 6, r.ops.len());
    if what != What::Nothing {
        run(0..from, What::All, None);
    }
    run(from..all, what, Some(ring))
}

fn bench<A: Arm>(name: &str, r: &Record, ring: &mut Ring, nothing: f64) -> [u64; 2] {
    let of = |f: &dyn Fn(Kind) -> bool| r.kinds[r.ops.len() / 10 * 6..].iter().filter(|&&k| f(k)).count() as f64;
    let changes = of(&|k| matches!(k, Kind::Insert | Kind::Remove));
    let finds = of(&|k| matches!(k, Kind::Find | Kind::Both));
    let pages = of(&|k| k == Kind::Both);
    let mut run = |what| pass::<A>(r, what, ring);
    let ((c, _), (f, _), (all, sums)) = (run(What::Changes), run(What::Finds), run(What::All));
    println!(
        "{name:>9} change {:6.1} ns, find {:6.1} ns, page {:6.1} ns, all {:6.1} ns a find",
        (c - nothing) * 1e9 / changes,
        (f - c) * 1e9 / finds,
        (all - f) * 1e9 / pages,
        (all - nothing) * 1e9 / finds,
    );
    sums
}

fn chase() {
    // Bucket after bucket of a table's size in a circle, and in 4 KiB pages.
    for bytes in [256usize << 10, 1 << 20, 4 << 20, 12 << 20, 32 << 20, 64 << 20] {
        let n = bytes / 64;
        let mut lines: Vec<[u64; 8]> = vec![[0; 8]; n];
        let (mut x, mut order): (u64, Vec<u32>) = (1, (0..n as u32).collect());
        for i in (1..n).rev() {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            order.swap(i, (x >> 33) as usize % (i + 1));
        }
        for i in 0..n {
            lines[order[i] as usize][0] = order[(i + 1) % n].into();
        }
        let started = Instant::now();
        let mut at = 0;
        for _ in 0..4_000_000 {
            at = lines[at as usize][0];
        }
        black_box(at);
        println!("chase through {:3} MiB / 16: {:.1} ns", bytes >> 16, started.elapsed().as_secs_f64() * 1e9 / 4e6);
    }
}

fn arms(rings: &[(usize, usize)]) {
    let Some(r) = record() else { return };
    println!("huge pages: {}", std::env::var("GLIBC_TUNABLES").is_ok());
    chase();
    for &(mib, lines) in rings {
        let mut ring = Ring::new(mib, lines);
        let (nothing, _) = pass::<Early>(r, What::Nothing, &mut ring);
        println!("{lines} lines of {mib} MiB before each, {:.1} ns", nothing * 1e9 / (r.ops.len() / 10 * 4) as f64);
        let old = bench::<Old>("as it is", r, &mut ring, nothing);
        if let Some(l) = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default().lines().find(|l| l.starts_with("AnonHuge"))
        {
            println!("{l}");
        }
        let check = |name: &str, new: [u64; 2]| assert_eq!(new, old, "{name} answers otherwise");
        check("in place", bench::<InPlace>("in place", r, &mut ring, nothing));
        check("first hit", bench::<First>("first hit", r, &mut ring, nothing));
        check("8192", bench::<Fixed>("8192", r, &mut ring, nothing));
        check("doubling", bench::<Geometric>("doubling", r, &mut ring, nothing));
        check("no lock", bench::<Free<0>>("no lock", r, &mut ring, nothing));
        check("memo", bench::<Free<256>>("memo", r, &mut ring, nothing));
        check("fixed", bench::<Early>("fixed", r, &mut ring, nothing));
    }
}

#[test]
#[ignore = "a measurement"]
fn small_pages() {
    let huge = std::env::var("GLIBC_TUNABLES").is_ok();
    arms(if huge { &[(64, 32)] } else { &[(1, 1), (64, 32)] });
}

/// The same with the allocator asking for huge pages, which it does only when it is told so before the process starts.
#[test]
#[ignore = "a measurement"]
fn large_pages() {
    if std::env::var("GLIBC_TUNABLES").is_ok() || std::env::var("SIMEE_X86_RECORD_FILE").is_err() {
        return;
    }
    let me = std::env::current_exe().expect("this test");
    let mut child = std::process::Command::new(me);
    child.args(["--ignored", "--nocapture", "--test-threads=1", "--exact", "simd_speed::small_pages"]);
    assert!(child.env("GLIBC_TUNABLES", "glibc.malloc.hugetlb=1").status().expect("it runs").success());
}

struct Nobody;
impl Host for Nobody {
    fn write(&self, _: u32, _: &[u8]) {}
    fn patch(&self, _: Patch) {}
    fn serialize(&self) {}
    fn forget(&self, _: usize) {}
    fn clear_write_tags(&self, _: usize, _: u64) {}
    fn poke(&self, _: usize) {}
}

/// Block by host offset: as it is, and with a bit for each place where a block can begin.
#[derive(Default)]
struct Bits {
    /// For each KiB of code, how many blocks of the region begin before it, and in which 16 bytes of it blocks do.
    pieces: Vec<(u64, u32)>,
    ends: Vec<u32>,
    first: u32,
}

impl Bits {
    fn add(&mut self, at: u32, len: u32, id: u32) {
        if self.ends.is_empty() {
            self.first = id;
        }
        let piece = (at >> 10) as usize;
        self.pieces.resize(self.pieces.len().max(piece + 1), (0, self.ends.len() as u32));
        self.pieces[piece].0 |= 1 << (at >> 4 & 63);
        self.ends.push(at + len);
    }

    fn find(&self, at: u32) -> Option<u32> {
        let piece = (at >> 10) as usize;
        let i = match self.pieces.get(piece) {
            Some(&(bits, before)) => before + (bits & (!0 >> (63 - (at >> 4 & 63)))).count_ones(),
            None => self.ends.len() as u32,
        };
        let i = i.checked_sub(1)?;
        (at < self.ends[i as usize]).then(|| self.first.wrapping_add(i))
    }
}

#[test]
#[ignore = "a measurement"]
fn host_offsets() {
    let Some(r) = record() else { return };
    for disturbed in [false, true] {
        let mut ring = Ring::new(64, 32);
        let mut sums = Vec::new();
        for (name, how) in [("nothing", 0), ("as it is", 1), ("bits", 2)] {
            let nothing = black_box(0u64);
            let mut books = Books::new(Regions::new(256 << 20).expect("room"));
            let table = Table::new(1 << 10);
            let mut bits: Vec<Bits> = (0..16).map(|_| Bits::default()).collect();
            let (mut took, mut sum, mut last, mut oldest) = (0.0, 0u64, 0u64, 0);
            let mut lens = r.lens.iter();
            let mut asked = r.offsets.iter().peekable();
            let mut changes = 0;
            let changing = r.kinds.iter().zip(&r.ops).filter(|(k, _)| matches!(k, Kind::Insert | Kind::Evict));
            for (kind, op) in changing.map(|(k, op)| (*k, op)) {
                let started = Instant::now();
                while let Some(&(host, _)) = asked.next_if(|a| a.1 == changes) {
                    if disturbed {
                        last ^= ring.walk();
                    }
                    let host = host ^ (last & nothing) as u32;
                    last = match how {
                        0 => host.into(),
                        1 => books.id_at(host).map_or(!0, |b| b.0.into()),
                        _ => bits[(host >> 24) as usize].find(host & 0xff_ffff).map_or(!0, u64::from),
                    };
                    sum = sum.wrapping_mul(31).wrapping_add(last);
                }
                took += started.elapsed().as_secs_f64();
                changes += 1;
                if kind == Kind::Evict {
                    books.clear_out(&table, usize::MAX, true, &Nobody);
                    assert_eq!(books.empty_oldest(), oldest);
                    bits[oldest as usize] = Bits::default();
                    oldest = (oldest + 1) % 16;
                    continue;
                }
                let (b, len) = (unpack(op.block), *lens.next().expect("each block's length"));
                let key = Packed { pc: op.pc, place: op.place };
                assert_eq!(books.regions.place(len), emu_x86math::Placement::At(b.entry));
                let id = books.add(&New { key, entry: b.entry, len, outer: None, exits: &[], source_len: 1, points: &[] });
                bits[(b.entry >> 24) as usize].add(b.entry & 0xff_ffff, len, id.0);
            }
            println!(
                "host offset {name:>9}{} {:.1} ns, {took:.2} s",
                if disturbed { " disturbed" } else { "       hot" },
                took * 1e9 / r.offsets.len() as f64
            );
            sums.push(sum);
        }
        println!("host offsets the same: {}", sums[1] == sums[2]);
    }
}
