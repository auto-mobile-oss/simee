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
use crate::finder::{self, Finder};
use crate::table::{self, Packed, Table};
use crate::{Block, BlockId, Host, PageId, Patch};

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
    const TOUCHES: bool = false;
    fn touch(&self, _: &[Op]) {}
}

const BLOCKS: usize = 1 << 24;
const PAGES: usize = 1 << 16;

/// The numbers of pages as `Books` has them.
#[derive(Default)]
struct Numbers {
    pages: Mutex<HashMap<(u64, u64), (u32, u32), BuildHasherDefault<Mix>>>,
    next: u32,
    left: usize,
    sweeps: usize,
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
            self.sweeps += 1;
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
        self.sweeps += 1;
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
locked!(Now, table);

/// What a vCPU can keep to itself: the pages' numbers, and with `BLOCKS` the last blocks it found until any is removed.
struct Keeps<const BLOCKS: usize> {
    new: Now,
    pages: Vec<((u64, u64), u32)>,
    sweeps: usize,
    blocks: std::cell::RefCell<Vec<(Packed, u64)>>,
    removed: std::cell::Cell<bool>,
}

impl<const BLOCKS: usize> Arm for Keeps<BLOCKS> {
    const TOUCHES: bool = true;
    fn new() -> Self {
        let blocks = vec![(Packed { pc: !0, place: 0 }, 0); BLOCKS].into();
        Keeps { new: Now::new(), pages: vec![((!0, 0), 0); 256], sweeps: 0, blocks, removed: false.into() }
    }
    fn find(&self, key: Packed) -> u64 {
        if BLOCKS == 0 {
            return self.new.find(key);
        }
        let mut blocks = self.blocks.borrow_mut();
        if self.removed.take() {
            blocks.fill((Packed { pc: !0, place: 0 }, 0));
        }
        let kept = &mut blocks[(key.hash() >> 40) as usize & (BLOCKS - 1)];
        if kept.0 != key || kept.1 == 0 {
            *kept = (key, self.new.find(key));
        }
        kept.1
    }
    fn page(&mut self, key: Packed) -> u32 {
        if self.sweeps != self.new.2.sweeps {
            self.sweeps = self.new.2.sweeps;
            self.pages.fill(((!0, 0), 0));
        }
        let known = &mut self.pages[(key.pc >> 12) as usize % 256];
        if known.0 != page_of(key) {
            *known = (page_of(key), self.new.page(key));
        }
        known.1
    }
    fn insert(&mut self, key: Packed, block: Block) {
        self.new.insert(key, block);
    }
    fn remove(&mut self, key: Packed, id: BlockId) {
        self.new.remove(key, id);
        self.removed.set(true);
    }
    fn evict(&mut self) {
        self.new.evict();
    }
    fn touch(&self, ops: &[Op]) {
        self.new.0.touch(ops.iter().map(|op| Packed { pc: op.pc, place: op.place }));
    }
}

/// An array of lines for each page.
struct Paged(Finder, finder::Writer, u32, u32);

impl Arm for Paged {
    fn new() -> Paged {
        Paged(Finder::new(BLOCKS, 1 << 24), finder::Writer::default(), 0, !0)
    }
    fn find(&self, key: Packed) -> u64 {
        packed(self.0.find(key))
    }
    fn page(&mut self, key: Packed) -> u32 {
        if let Some(p) = self.0.page(key) {
            return p.0;
        }
        self.2 += 1;
        self.0.set_page(&mut self.1, key, PageId(self.2));
        self.2
    }
    fn insert(&mut self, key: Packed, block: Block) {
        if block.entry >> 24 != self.3 {
            self.3 = block.entry >> 24;
            self.0.begin(block.entry, block.id);
        }
        self.0.insert(&mut self.1, key, block);
    }
    fn remove(&mut self, key: Packed, id: BlockId) {
        self.0.remove(&mut self.1, key, id);
    }
    fn evict(&mut self) {
        self.0.sweep(&mut self.1);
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

/// Groups of 16 tags, and the keys and blocks in an array beside them. `SIMD` says how the tags are compared.
struct Tags<const SIMD: bool> {
    tags: Vec<[AtomicU64; 2]>,
    slots: Vec<[AtomicU64; 3]>,
    numbers: Numbers,
}

const GROUPS: usize = 1 << 16;
const EMPTY: u8 = 0;
const GONE: u8 = 1;

/// A bit for each tag that is `tag`, 8 at a time. Exact.
fn equal_words(words: [u64; 2], tag: u8) -> u32 {
    const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let one = |w: u64| {
        let x = w ^ u64::from(tag) * 0x0101_0101_0101_0101;
        let zero = !(((x & LOW) + LOW) | x | LOW);
        ((zero >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) as u32
    };
    one(words[0]) | one(words[1]) << 8
}

impl<const SIMD: bool> Tags<SIMD> {
    fn equal(words: [u64; 2], tag: u8) -> u32 {
        equal_words(words, tag)
    }

    fn words(&self, g: usize) -> [u64; 2] {
        [self.tags[g][0].load(Relaxed), self.tags[g][1].load(Relaxed)]
    }

    fn slot(&self, key: Packed) -> Option<usize> {
        let hash = key.hash();
        let tag = (hash >> 56) as u8 | 2;
        let mut g = hash as usize % GROUPS;
        loop {
            let words = self.words(g);
            let mut hits = Self::equal(words, tag);
            while hits != 0 {
                let i = g * 16 + hits.trailing_zeros() as usize;
                let s = &self.slots[i];
                if s[0].load(Relaxed) == key.pc && s[1].load(Relaxed) == key.place {
                    return Some(i);
                }
                hits &= hits - 1;
            }
            if Self::equal(words, EMPTY) != 0 {
                return None;
            }
            g = (g + 1) % GROUPS;
        }
    }

    fn set(&self, i: usize, tag: u8) {
        let (word, shift) = (&self.tags[i / 16][i % 16 / 8], i % 8 * 8);
        word.store(word.load(Relaxed) & !(0xff << shift) | u64::from(tag) << shift, Release);
    }
}

impl<const SIMD: bool> Arm for Tags<SIMD> {
    fn new() -> Self {
        Tags {
            tags: (0..GROUPS).map(|_| Default::default()).collect(),
            slots: (0..GROUPS * 16).map(|_| Default::default()).collect(),
            numbers: Numbers::default(),
        }
    }
    fn find(&self, key: Packed) -> u64 {
        self.slot(key).map_or(0, |i| self.slots[i][2].load(Relaxed))
    }
    fn page(&mut self, key: Packed) -> u32 {
        self.numbers.page(key)
    }
    fn insert(&mut self, key: Packed, block: Block) {
        self.numbers.count(key, 1);
        let hash = key.hash();
        let mut g = hash as usize % GROUPS;
        let free = loop {
            let words = self.words(g);
            let free = Self::equal(words, EMPTY) | Self::equal(words, GONE);
            if free != 0 {
                break g * 16 + free.trailing_zeros() as usize;
            }
            g = (g + 1) % GROUPS;
        };
        (0..).zip([key.pc, key.place, packed(Some(block))]).for_each(|(i, v): (usize, u64)| self.slots[free][i].store(v, Release));
        self.set(free, (hash >> 56) as u8 | 2);
    }
    fn remove(&mut self, key: Packed, _: BlockId) {
        self.numbers.count(key, -1);
        if let Some(i) = self.slot(key) {
            // A lookup that went on past a full group still has to.
            self.set(i, if Self::equal(self.words(i / 16), EMPTY) != 0 { EMPTY } else { GONE });
        }
    }
    fn evict(&mut self) {
        self.numbers.sweep();
    }
}

/// One cache line a bucket for all pages together: five blocks by page number and address, numbers beside them.
struct Compact {
    pages: Table,
    writer: table::Writer,
    counts: Vec<u32>,
    left: usize,
    lines: Vec<[AtomicU64; 8]>,
    spill: Vec<[AtomicU64; 8]>,
}

impl Compact {
    fn mix(page: u32, key: Packed) -> (usize, u64) {
        const BITS: u64 = (1 << 44) - 1;
        let x = (u64::from(page) << 12 | key.pc & 0xfff).wrapping_mul(0x9e37_79b9_7f4a_7c15) & BITS;
        let x = (x ^ x >> 22).wrapping_mul(0xd6e8_feb8_6659_fd93) & BITS;
        let x = x ^ x >> 22;
        ((x % HOME) as usize, x >> 10)
    }

    fn walk(&self, home: usize) -> impl Iterator<Item = &[AtomicU64; 8]> {
        let mut next = Some(&self.lines[home]);
        std::iter::from_fn(move || {
            let b = next?;
            next = ((b[7].load(Relaxed) >> 32) as usize).checked_sub(1).map(|i| &self.spill[i]);
            Some(b)
        })
    }

    fn number(b: &[AtomicU64; 8], i: usize) -> u32 {
        (b[5 + i / 2].load(Relaxed) >> (i % 2 * 32)) as u32
    }

    fn put(b: &[AtomicU64; 8], rem: u64, block: Block) -> bool {
        let Some(i) = (0..5).find(|&i| b[i].load(Relaxed) == 0) else { return false };
        let (word, shift) = (&b[5 + i / 2], i % 2 * 32);
        word.store(word.load(Relaxed) & !(0xffff_ffff << shift) | u64::from(block.id.0) << shift, Relaxed);
        b[i].store(rem << 29 | u64::from(block.entry) >> 3 | 1, Release);
        true
    }
}

impl Arm for Compact {
    fn new() -> Compact {
        Compact {
            pages: Table::new(BLOCKS),
            writer: table::Writer::default(),
            counts: vec![0],
            left: 0,
            lines: (0..HOME).map(|_| Default::default()).collect(),
            spill: Vec::new(),
        }
    }
    fn find(&self, key: Packed) -> u64 {
        let Some(page) = self.pages.find(Packed { pc: key.pc >> 12, place: key.place }) else { return 0 };
        let (home, rem) = Self::mix(page.id.0, key);
        for b in self.walk(home) {
            for i in 0..5 {
                let v = b[i].load(Relaxed);
                if v >> 29 == rem && v & 1 == 1 {
                    return u64::from(Self::number(b, i)) << 32 | (v & 0x1fff_fffe) << 3 | 1;
                }
            }
        }
        0
    }
    fn page(&mut self, key: Packed) -> u32 {
        let page = Packed { pc: key.pc >> 12, place: key.place };
        if let Some(p) = self.pages.find(page) {
            return p.id.0;
        }
        if self.writer.len() >= PAGES.max(2 * self.left) {
            self.evict();
        }
        let id = self.counts.len() as u32;
        self.counts.push(0);
        self.pages.insert(&mut self.writer, page, Block { id: BlockId(id), entry: 0 });
        id
    }
    fn insert(&mut self, key: Packed, block: Block) {
        let page = self.page(key);
        self.counts[page as usize] += 1;
        let (home, rem) = Self::mix(page, key);
        if self.walk(home).any(|b| Self::put(b, rem, block)) {
            return;
        }
        self.spill.push(Default::default());
        Self::put(self.spill.last().expect("just made"), rem, block);
        let last = &self.walk(home).last().expect("the home line")[7];
        last.store(last.load(Relaxed) | (self.spill.len() as u64) << 32, Release);
    }
    fn remove(&mut self, key: Packed, _: BlockId) {
        let page = self.page(key);
        self.counts[page as usize] -= 1;
        let (home, rem) = Self::mix(page, key);
        for b in self.walk(home) {
            if let Some(s) = b[..5].iter().find(|s| s.load(Relaxed) >> 29 == rem && s.load(Relaxed) & 1 == 1) {
                return s.store(0, Release);
            }
        }
    }
    fn evict(&mut self) {
        let counts = &self.counts;
        self.pages.retain(&mut self.writer, |b| counts[b.id.0 as usize] != 0);
        self.left = self.writer.len();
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
        let mut touched = 0;
        let started = Instant::now();
        for i in range {
            let (kind, op) = (r.kinds[i], &r.ops[i]);
            if A::TOUCHES && kind == Kind::Remove && what != What::Nothing && i >= touched {
                touched = i + r.kinds[i..].iter().take(16).take_while(|&&k| k == Kind::Remove).count();
                arm.touch(&r.ops[i..touched]);
            }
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
        check("new", bench::<Now>("new", r, &mut ring, nothing));
        check("+ kept", bench::<Keeps<0>>("+ kept", r, &mut ring, nothing));
        check("+ blocks", bench::<Keeps<1024>>("+ blocks", r, &mut ring, nothing));
        check("words", bench::<Tags<false>>("words", r, &mut ring, nothing));
        check("compact", bench::<Compact>("compact", r, &mut ring, nothing));
        check("paged", bench::<Paged>("paged", r, &mut ring, nothing));
    }
}

#[test]
#[ignore = "a measurement"]
fn small_pages() {
    let huge = std::env::var("GLIBC_TUNABLES").is_ok();
    arms(if huge { &[(64, 32)] } else { &[(1, 1), (64, 8), (64, 32)] });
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
