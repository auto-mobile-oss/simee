//! The hash table behind [`crate::Cache::find`]: readers take no lock and write nothing, so that vCPUs looking blocks up
//! don't pass cache lines around. Writers hold the cache's lock.
//!
//! A bucket is two cache lines: five blocks and a head, which has a version and the number of a spill
//! bucket with more. A writer makes the version odd, changes the bucket and its spill buckets, and makes it
//! even again. A reader takes what it read only if the version was even and is still the same (a
//! seqlock). It never waits for a writer that waits for anything.
//!
//! The table grows by one bucket at a time (linear hashing): bucket `n` takes its share of the bucket
//! whose number is `n` without the top bit. So no insertion ever stops the readers for long, or copies
//! the table. Storage comes in segments that never move.
//!
//! # Orderings
//!
//! The data are atomics, so a torn read is a wrong answer and never undefined behavior. The version's order against
//! them is the usual seqlock's:
//!
//! - the writer stores the odd version, then a release fence, then the data. A reader that sees any of the new
//!   data has, after its acquire fence, an odd or later version, and tries again;
//! - the writer's last store of the version is a release, and the reader's first load an acquire: an even
//!   version comes with all the data stored before it.
//!
//! A spill bucket that is given back may be filled for another bucket while a reader is still in it. That reader's
//! own bucket got a new version before the spill bucket was given back, so the first rule covers it.

#![allow(dead_code)]

use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64, fence};

use crate::table::Packed;
use crate::{Block, BlockId};

const SLOTS: usize = 5;
/// Blocks a bucket, on average, before the table grows.
const LOAD: usize = 3;

#[derive(Debug, Default)]
struct Slot {
    pc: AtomicU64,
    place: AtomicU64,
    /// The block's number above its entry; bit 0 says that there is one. Entries are multiples of 16.
    block: AtomicU64,
}

#[derive(Debug, Default)]
#[repr(align(128))]
struct Bucket {
    /// The version in the upper half, the first spill bucket's number plus 1 below it, 0 for none. A
    /// spill bucket has no version.
    head: AtomicU64,
    slots: [Slot; SLOTS],
}

/// Buckets that are made when they are first asked for, and stay where they are.
#[derive(Debug)]
struct Store(Box<[OnceLock<Box<[Bucket; LARGE]>>]>);
const LARGE: usize = 8192;

impl Store {
    fn new(buckets: usize) -> Store {
        Store((0..buckets.div_ceil(LARGE)).map(|_| OnceLock::new()).collect())
    }

    fn capacity(&self) -> usize {
        self.0.len() * LARGE
    }

    fn make(&self, i: usize) -> &Bucket {
        let all = || (0..LARGE).map(|_| Bucket::default()).collect::<Box<[Bucket]>>().try_into().expect("a segment");
        &self.0[i / LARGE].get_or_init(all)[i % LARGE]
    }

    fn get(&self, i: usize) -> Option<&Bucket> {
        self.0.get(i / LARGE)?.get().map(|s| &s[i % LARGE])
    }
}

#[derive(Debug)]
pub struct Table {
    home: Store,
    spill: Store,
    /// How many home buckets there are.
    buckets: AtomicU32,
}

/// What only writers need, kept under the cache's lock.
#[derive(Debug, Default)]
pub struct Writer {
    blocks: usize,
    /// Spill buckets given back, and how many were ever made.
    free: Vec<u32>,
    spilled: u32,
    /// Empty; kept for their storage.
    all: Vec<Entry>,
    spill: Vec<u32>,
}

impl Writer {
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.blocks
    }
}

type Entry = (Packed, Block);

fn pack(b: Block) -> u64 {
    u64::from(b.id.0) << 32 | u64::from(b.entry) | 1
}

fn unpack(v: u64) -> Block {
    Block { id: BlockId((v >> 32) as u32), entry: v as u32 & !1 }
}

impl Slot {
    fn fill(&self, key: Packed, block: Block) {
        self.pc.store(key.pc, Relaxed);
        self.place.store(key.place, Relaxed);
        self.block.store(pack(block), Relaxed);
    }

    /// For writers.
    fn get(&self) -> Option<Entry> {
        let v = self.block.load(Relaxed);
        (v & 1 == 1).then(|| (Packed { pc: self.pc.load(Relaxed), place: self.place.load(Relaxed) }, unpack(v)))
    }
}

impl Bucket {
    fn find(&self, key: Packed) -> Option<Block> {
        for s in &self.slots {
            if s.pc.load(Relaxed) == key.pc && s.place.load(Relaxed) == key.place {
                let v = s.block.load(Relaxed);
                if v & 1 == 1 {
                    return Some(unpack(v));
                }
            }
        }
        None
    }

    fn fill(&self, entries: &[Entry]) {
        for (i, s) in self.slots.iter().enumerate() {
            let Some((key, block)) = entries.get(i) else {
                s.block.store(0, Relaxed);
                continue;
            };
            s.fill(*key, *block);
        }
    }

    fn entries(&self) -> impl Iterator<Item = Entry> {
        self.slots.iter().filter_map(Slot::get)
    }

    /// Runs `f`, which changes a slot of this home bucket or of its spill buckets, all of which it keeps.
    fn edit(&self, f: impl FnOnce()) {
        let head = self.head.load(Relaxed);
        self.head.store(head.wrapping_add(1 << 32), Relaxed);
        fence(Release);
        f();
        self.head.store(head.wrapping_add(2 << 32), Release);
    }

    fn next(&self) -> Option<usize> {
        (self.head.load(Relaxed) as u32 as usize).checked_sub(1)
    }
}

impl Table {
    /// For up to `blocks` blocks.
    pub fn new(blocks: usize) -> Table {
        let table = Table { home: Store::new(blocks / LOAD + 1), spill: Store::new(blocks), buckets: AtomicU32::new(1024) };
        table.home.make(0);
        table
    }

    /// The bucket for `hash` when there are `buckets`.
    fn index(hash: u64, buckets: u32) -> usize {
        let all = buckets.next_power_of_two();
        let i = hash as u32 & (all - 1);
        (if i < buckets { i } else { i - all / 2 }) as usize
    }

    pub fn find(&self, key: Packed) -> Option<Block> {
        self.find_with(key, |_| ())
    }

    /// `at` is what a test does in the middle of it: 0 before a bucket is read, 1 between it and its spill buckets.
    #[inline(always)]
    fn find_with(&self, key: Packed, mut at: impl FnMut(u8)) -> Option<Block> {
        let hash = key.hash();
        loop {
            let buckets = self.buckets.load(Acquire);
            at(0);
            let home = self.home.get(Self::index(hash, buckets))?;
            let head = home.head.load(Acquire);
            if head >> 32 & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let mut found = home.find(key);
            at(1);
            let mut next = (head as u32 as usize).checked_sub(1);
            while let (None, Some(i)) = (found, next) {
                let Some(b) = self.spill.get(i) else { break };
                found = b.find(key);
                next = b.next();
                // In a spill bucket of someone else by now, the chain could go on for long, but not in a circle:
                // the check below ends it.
                if home.head.load(Relaxed) != head {
                    break;
                }
            }
            fence(Acquire);
            if home.head.load(Relaxed) != head {
                continue;
            }
            // A block that moved to a new bucket left this one after `buckets` was stored, and the version loaded
            // above came with that.
            if found.is_some() || self.buckets.load(Relaxed) == buckets {
                return found;
            }
        }
    }

    /// Adds a block, whose key isn't in the table.
    pub fn insert(&self, w: &mut Writer, key: Packed, block: Block) {
        let buckets = self.buckets.load(Relaxed);
        let i = Self::index(key.hash(), buckets);
        let home = self.home.make(i);
        let empty = home.slots.iter().find(|s| s.block.load(Relaxed) & 1 == 0);
        match empty {
            Some(empty) => home.edit(|| empty.fill(key, block)),
            None => self.change(w, i, |all| all.push((key, block))),
        }
        w.blocks += 1;
        // Until all of a round's buckets are split, the others have twice the blocks, and spill.
        let load = if empty.is_none() && !buckets.is_power_of_two() { LOAD - 1 } else { LOAD };
        if w.blocks > buckets as usize * load && (buckets as usize) < self.home.capacity() {
            self.grow(w, buckets);
        }
    }

    /// Takes the block `id` out, if `key` is its.
    pub fn remove(&self, w: &mut Writer, key: Packed, id: BlockId) {
        let i = Self::index(key.hash(), self.buckets.load(Relaxed));
        let home = self.home.make(i);
        let mut gone = 0;
        if home.next().is_none() {
            if let Some(s) = home.slots.iter().find(|s| s.get().is_some_and(|(k, b)| k == key && b.id == id)) {
                home.edit(|| s.block.store(0, Relaxed));
                gone = 1;
            }
        } else {
            // One from a spill bucket takes its place.
            self.change(w, i, |all| {
                if let Some(at) = all.iter().position(|(k, b)| *k == key && b.id == id) {
                    all.swap_remove(at);
                    gone = 1;
                }
            });
        }
        w.blocks -= gone;
    }

    #[cfg(test)]
    /// Puts `block` in the place of the key's. A lookup finds one or the other.
    pub fn replace(&self, _: &mut Writer, key: Packed, block: Block) {
        let home = self.home.make(Self::index(key.hash(), self.buckets.load(Relaxed)));
        let mut next = Some(home);
        while let Some(b) = next {
            if let Some(s) = b.slots.iter().find(|s| s.get().is_some_and(|(k, _)| k == key)) {
                return home.edit(|| s.fill(key, block));
            }
            next = b.next().map(|i| self.spill.make(i));
        }
    }

    #[cfg(test)]
    /// Takes out all that `keep` is false for.
    pub fn retain(&self, w: &mut Writer, keep: impl Fn(Block) -> bool) {
        for i in 0..self.buckets.load(Relaxed) as usize {
            let home = self.home.make(i);
            if home.next().is_some() || !home.entries().all(|(_, b)| keep(b)) {
                let mut gone = 0;
                self.change(w, i, |all| {
                    gone = all.len();
                    all.retain(|&(_, b)| keep(b));
                    gone -= all.len();
                });
                w.blocks -= gone;
            }
        }
    }

    /// Has the CPU fetch what it needs to change these keys' buckets, all at once: each load goes on while others wait.
    pub fn touch(&self, keys: impl Iterator<Item = Packed>) {
        let buckets = self.buckets.load(Relaxed);
        let heads = keys.filter_map(|k| self.home.get(Self::index(k.hash(), buckets))).fold(0, |all, b| all ^ b.head.load(Relaxed));
        std::hint::black_box(heads);
    }

    /// Bucket `n` takes the blocks from its parent that belong to it.
    fn grow(&self, w: &mut Writer, n: u32) {
        let parent = n as usize - (1 << n.ilog2());
        let belongs = |to: usize| move |(k, _): &Entry| Self::index(k.hash(), n + 1) == to;
        let (mut moved, mut spill) = (Vec::new(), Vec::new());
        self.collect(parent, &mut moved, &mut spill);
        moved.retain(belongs(n as usize));
        self.change(w, n as usize, |all| all.clone_from(&moved));
        // From here on readers look for them in the new bucket, where they are. Then they leave the old one.
        self.buckets.store(n + 1, Release);
        if !moved.is_empty() {
            self.change(w, parent, |all| all.retain(belongs(parent)));
        }
    }

    /// The blocks in bucket `i`, and its spill buckets.
    fn collect(&self, i: usize, all: &mut Vec<Entry>, spill: &mut Vec<u32>) {
        let mut b = self.home.make(i);
        all.extend(b.entries());
        while let Some(s) = b.next() {
            b = self.spill.make(s);
            all.extend(b.entries());
            spill.push(s as u32);
        }
    }

    /// Rewrites bucket `i` with what `f` makes of its blocks.
    fn change(&self, w: &mut Writer, i: usize, f: impl FnOnce(&mut Vec<Entry>)) {
        let (mut all, mut spill) = (std::mem::take(&mut w.all), std::mem::take(&mut w.spill));
        self.collect(i, &mut all, &mut spill);
        f(&mut all);

        let home = self.home.make(i);
        let version = home.head.load(Relaxed) >> 32;
        home.head.store((version + 1) << 32, Relaxed);
        fence(Release);
        let (first, rest) = all.split_at(all.len().min(SLOTS));
        home.fill(first);
        while spill.len() * SLOTS < rest.len() {
            spill.push(w.free.pop().unwrap_or_else(|| {
                w.spilled += 1;
                w.spilled - 1
            }));
        }
        w.free.extend(spill.drain(rest.len().div_ceil(SLOTS)..));
        let number = |k: usize| spill.get(k).map_or(0, |s| u64::from(s + 1));
        for (k, part) in rest.chunks(SLOTS).enumerate() {
            let b = self.spill.make(spill[k] as usize);
            b.fill(part);
            b.head.store(number(k + 1), Relaxed);
        }
        home.head.store(((version + 2) & 0xffff_ffff) << 32 | number(0), Release);
        all.clear();
        spill.clear();
        (w.all, w.spill) = (all, spill);
    }
}
