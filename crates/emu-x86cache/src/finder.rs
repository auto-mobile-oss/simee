//! What [`crate::Cache::find`] and [`crate::Cache::page`] read without a lock: the pages of code with their numbers, and the
//! blocks of each. Writers hold the cache's lock.
//!
//! Blocks are looked up a page at a time. The pages are a [`Table`], by virtual page, physical page and mode. A page's blocks are in
//! an array of its own, 1 to 1024 cache lines, where 12 bits of address are all that is left of the key. So a block takes 8
//! bytes, a lookup reads one line of the array, and code that runs together lies together, also in the host's pages.
//!
//! A line is seven blocks and the number of a spill line with more. An array doubles when it has more than [`LOAD`] blocks a line,
//! and halves when it is nearly empty, by being copied to another. With 1024 lines no more than four addresses share one.
//!
//! # Orderings
//!
//! A block is one word, so it is found whole or not at all. It stays in its place as long as its page keeps the array. The writer
//! makes a new array complete, then changes the page's entry in the table, and only then gives the old one back. A reader in the old
//! one still finds what was there when it looked the page up. That is an answer from the time of the lookup, unless the
//! lines got other contents meanwhile, and so there is one rule: **[`Finder::moved`] changes before lines are used again.**
//!
//! - The writer stores the new count, then a release fence, then the lines. A reader that sees any of the new contents has, after its
//!   acquire fence, another count than at first, and tries again.
//! - The count is stored with release after the table no longer leads to the lines, and the reader loads it with acquire before it asks
//!   the table. So a reader that starts with the new count can't be led there by the old entry.
//! - What leads to lines (the table's entry, a line's `more`) is stored with release after their contents, and loaded with acquire.
//!
//! The upper bits of a block's number come from [`Finder::first`], which changes only when a region is filled again: after an
//! eviction, when nobody is inside.

#![allow(dead_code)]
use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64, fence};

use emu_x86math::REGIONS;

use crate::table::{self, Packed, Table};
use crate::{Block, BlockId, PageId};

const SLOTS: usize = 7;
/// Blocks a line, on average, before an array grows.
const LOAD: usize = 4;
/// Arrays have a power of 2 of lines, up to `1 << LARGEST`.
const LARGEST: u32 = 10;
/// Lines a segment, 2 MiB.
const SEGMENT: usize = 1 << 15;
/// So many pages may have numbers before those without blocks lose theirs.
const PAGES: usize = 1 << 16;

/// The bits of a slot below the address in its page: the entry's 28, counted from 1, above the number's low 24.
const BELOW: u32 = 52;
const NUMBER: u32 = 24;

#[derive(Debug, Default)]
#[repr(align(64))]
struct Line {
    /// 0: empty.
    slots: [AtomicU64; SLOTS],
    /// The spill line's index plus 1, 0 for none. In an array's first line, how many blocks the array has is above it.
    more: AtomicU64,
}

/// Where an array is: `1 << log` lines from `first` on, which is a multiple of that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Array {
    first: u32,
    log: u32,
}

impl Array {
    /// As the table keeps it: the lowest bit that is set says the size, and bit 0 isn't. Never 0, which is for no array.
    fn pack(self) -> u32 {
        (2 * self.first + (1 << self.log)) << 1
    }

    fn unpack(v: u32) -> Option<Array> {
        let v = v >> 1;
        (v != 0).then(|| Array { first: (v & (v - 1)) >> 1, log: v.trailing_zeros() })
    }

    fn lines(self) -> std::ops::Range<u32> {
        self.first..self.first + (1 << self.log)
    }

    /// The line for an address in the page. No two addresses have the same product, so 1024 lines have four each.
    fn line(self, offset: u64) -> u32 {
        self.first + ((offset.wrapping_mul(0x9e5) & 0xfff) >> (12 - self.log)) as u32
    }
}

/// The lookups. `Writer` is what only writers need.
#[derive(Debug)]
pub struct Finder {
    /// By [`page_of`]. Its "block" is a page's number, 0 for none, and its array.
    pages: Table,
    lines: Box<[OnceLock<Box<[Line]>>]>,
    /// Changes before lines are used again.
    moved: AtomicU32,
    region_size: u32,
    /// Each region's first block's number.
    first: [AtomicU32; REGIONS as usize],
}

#[derive(Debug, Default)]
pub struct Writer {
    pages: table::Writer,
    /// How many lines were ever used, and arrays given back, by the logarithm of their size.
    made: u32,
    free: [Vec<u32>; LARGEST as usize + 1],
    /// How many pages the last sweep left.
    left: usize,
}

fn page_of(key: Packed) -> Packed {
    Packed { pc: key.pc >> 12, place: key.place }
}

fn slot(key: Packed, block: Block) -> u64 {
    // An entry is a multiple of 16 below 4 GiB less a block's length.
    (key.pc & 0xfff) << BELOW | u64::from(block.entry / 16 + 1) << NUMBER | u64::from(block.id.0) & ((1 << NUMBER) - 1)
}

impl Line {
    /// The slot for an address, without that address. 0: there is none. Looks at all: which one it is can't be predicted.
    fn find(&self, offset: u64) -> u64 {
        self.slots.iter().fold(0, |found, s| {
            let v = s.load(Relaxed) ^ offset << BELOW;
            // An empty slot isn't one for address 0 either.
            found | if v.wrapping_sub(1) < (1 << BELOW) - 1 { v } else { 0 }
        })
    }

    fn next(&self) -> Option<u32> {
        (self.more.load(Acquire) as u32).checked_sub(1)
    }

    fn clear(&self) {
        self.slots.iter().chain([&self.more]).for_each(|w| w.store(0, Relaxed));
    }
}

impl Finder {
    /// For up to `blocks` blocks, in regions of `region_size` bytes.
    pub fn new(blocks: usize, region_size: u32) -> Finder {
        Finder {
            pages: Table::new(2 * blocks + PAGES),
            // An array has at most two lines a block, and there may be a spill line for each. An `Array` counts to 2^29.
            lines: (0..(4 * blocks).min(1 << 29).div_ceil(SEGMENT)).map(|_| OnceLock::new()).collect(),
            moved: AtomicU32::new(0),
            region_size,
            first: Default::default(),
        }
    }

    fn line(&self, i: u32) -> Option<&Line> {
        self.lines.get(i as usize / SEGMENT)?.get().map(|s| &s[i as usize % SEGMENT])
    }

    /// For writers: a line that was given out.
    fn at(&self, i: u32) -> &Line {
        self.line(i).expect("a line in use")
    }

    fn block(&self, v: u64) -> Block {
        let entry = ((v >> NUMBER) as u32 - 1) * 16;
        let first = self.first[(entry / self.region_size) as usize % REGIONS as usize].load(Relaxed);
        Block { id: BlockId(first.wrapping_add((v as u32).wrapping_sub(first) & ((1 << NUMBER) - 1))), entry }
    }

    pub fn find(&self, key: Packed) -> Option<Block> {
        self.find_with(key, |_| ())
    }

    /// `at` is what a test does in the middle of it: 0 before the page is looked up, 1 before its array is read, 2 before a spill line is.
    #[inline(always)]
    fn find_with(&self, key: Packed, mut at: impl FnMut(u8)) -> Option<Block> {
        let offset = key.pc & 0xfff;
        loop {
            let moved = self.moved.load(Acquire);
            at(0);
            let array = Array::unpack(self.pages.find(page_of(key))?.entry)?;
            at(1);
            let (mut found, mut next) = (0, Some(array.line(offset)));
            while let (0, Some(line)) = (found, next.and_then(|i| self.line(i))) {
                found = line.find(offset);
                next = line.next();
                at(2);
                // Among someone else's lines by now, the way could be long.
                if self.moved.load(Relaxed) != moved {
                    break;
                }
            }
            fence(Acquire);
            if self.moved.load(Relaxed) == moved {
                return (found != 0).then(|| self.block(found));
            }
        }
    }

    /// The number of the key's page.
    pub fn page(&self, key: Packed) -> Option<PageId> {
        self.pages.find(page_of(key)).map(|p| PageId(p.id.0)).filter(|p| p.0 != 0)
    }

    /// Gives the key's page, which has none, a number.
    pub fn set_page(&self, w: &mut Writer, key: Packed, id: PageId) {
        let page = page_of(key);
        if let Some(p) = self.pages.find(page) {
            return self.pages.replace(&mut w.pages, page, Block { id: BlockId(id.0), ..p });
        }
        // The guest names the pages, as many as it likes, and needn't fill the cache for that.
        if w.pages.len() >= PAGES.max(2 * w.left) {
            self.sweep(w);
        }
        self.pages.insert(&mut w.pages, page, Block { id: BlockId(id.0), entry: 0 });
    }

    /// Takes the numbers of pages without blocks away. Twice as many as it leaves may have some before the next, so that it costs
    /// little for each new page.
    pub fn sweep(&self, w: &mut Writer) {
        self.pages.retain(&mut w.pages, |p| p.entry != 0);
        w.left = w.pages.len();
    }

    /// `id` is the first block of a region that is empty otherwise.
    pub fn begin(&self, entry: u32, id: BlockId) {
        self.first[(entry / self.region_size) as usize].store(id.0, Relaxed);
    }

    /// Adds a block, whose key has none.
    pub fn insert(&self, w: &mut Writer, key: Packed, block: Block) {
        let page = page_of(key);
        let p = self.pages.find(page).unwrap_or_else(|| {
            let p = Block { id: BlockId(0), entry: 0 };
            self.pages.insert(&mut w.pages, page, p);
            p
        });
        let v = slot(key, block);
        let Some(array) = Array::unpack(p.entry) else {
            let array = self.allocate(w, 0).expect("a line for each block");
            self.put(w, array, v);
            self.count(array, 1);
            return self.pages.replace(&mut w.pages, page, Block { entry: array.pack(), ..p });
        };
        let blocks = self.blocks(array) + 1;
        if blocks > LOAD << array.log
            && array.log < LARGEST
            && let Some(array) = self.copy(w, page, p, array, array.log + 1)
        {
            self.put(w, array, v);
            return self.count(array, blocks);
        }
        self.put(w, array, v);
        self.count(array, blocks);
    }

    /// Takes the block `id` out, if `key` is its.
    pub fn remove(&self, w: &mut Writer, key: Packed, id: BlockId) {
        let (page, offset) = (page_of(key), key.pc & 0xfff);
        let Some(p) = self.pages.find(page) else { return };
        let Some(array) = Array::unpack(p.entry) else { return };
        let mut next = Some(array.line(offset));
        let place = std::iter::from_fn(|| {
            let line = self.at(next?);
            next = line.next();
            Some(line)
        })
        .flat_map(|line| &line.slots)
        .find(|s| {
            let v = s.load(Relaxed);
            v != 0 && v >> BELOW == offset && self.block(v & ((1 << BELOW) - 1)).id == id
        });
        let Some(place) = place else { return };
        place.store(0, Release);
        let blocks = self.blocks(array) - 1;
        self.count(array, blocks);
        if blocks == 0 {
            if p.id.0 == 0 {
                self.pages.remove(&mut w.pages, page, p.id);
            } else {
                self.pages.replace(&mut w.pages, page, Block { entry: 0, ..p });
            }
            self.give_back(w, array);
        } else if blocks * 2 < 1 << array.log {
            self.copy(w, page, p, array, array.log - 1);
        }
    }

    /// How many blocks an array has.
    fn blocks(&self, array: Array) -> usize {
        (self.at(array.first).more.load(Relaxed) >> 32) as usize
    }

    fn count(&self, array: Array, blocks: usize) {
        let more = &self.at(array.first).more;
        // Release: it stores where the spill line is again.
        more.store((blocks as u64) << 32 | more.load(Relaxed) & 0xffff_ffff, Release);
    }

    /// Stores a slot in the first empty place.
    fn put(&self, w: &mut Writer, array: Array, v: u64) {
        let mut line = self.at(array.line(v >> BELOW));
        loop {
            if let Some(empty) = line.slots.iter().find(|s| s.load(Relaxed) == 0) {
                // Release: who finds the block finds its code.
                return empty.store(v, Release);
            }
            let Some(next) = line.next() else { break };
            line = self.at(next);
        }
        let spill = self.allocate(w, 0).expect("a line for each block").first;
        self.at(spill).slots[0].store(v, Relaxed);
        line.more.store(line.more.load(Relaxed) | u64::from(spill + 1), Release);
    }

    /// Moves a page's blocks to an array of another size. `None` when there is no room for it, and then nothing changed.
    fn copy(&self, w: &mut Writer, page: Packed, p: Block, from: Array, log: u32) -> Option<Array> {
        let to = self.allocate(w, log)?;
        for mut i in from.lines() {
            loop {
                let line = self.at(i);
                for s in &line.slots {
                    let v = s.load(Relaxed);
                    if v != 0 {
                        self.put(w, to, v);
                    }
                }
                let Some(next) = line.next() else { break };
                i = next;
            }
        }
        self.count(to, self.blocks(from));
        self.pages.replace(&mut w.pages, page, Block { entry: to.pack(), ..p });
        self.give_back(w, from);
        Some(to)
    }

    /// Nothing leads to the array any more, but someone may still be reading it.
    fn give_back(&self, w: &mut Writer, array: Array) {
        for i in array.lines() {
            let mut next = self.at(i).next();
            while let Some(spill) = next {
                next = self.at(spill).next();
                w.free[0].push(spill);
            }
        }
        w.free[array.log as usize].push(array.first);
    }

    /// Empty lines that nobody reads, or whose readers will try again.
    fn allocate(&self, w: &mut Writer, log: u32) -> Option<Array> {
        let Some(from) = (log..=LARGEST).find(|&l| !w.free[l as usize].is_empty()) else { return self.make(w, log) };
        let first = w.free[from as usize].pop()?;
        // A larger one is split, and the rest of it is free.
        (log..from).for_each(|l| w.free[l as usize].push(first + (1 << l)));
        let array = Array { first, log };
        self.moved.store(self.moved.load(Relaxed).wrapping_add(1), Release);
        fence(Release);
        array.lines().for_each(|i| self.at(i).clear());
        Some(array)
    }

    /// Lines that were never used.
    fn make(&self, w: &mut Writer, log: u32) -> Option<Array> {
        let first = w.made.next_multiple_of(1 << log);
        let segment = self.lines.get(first as usize / SEGMENT)?;
        segment.get_or_init(|| (0..SEGMENT).map(|_| Line::default()).collect());
        // Those before it are for smaller arrays.
        while w.made < first {
            let l = w.made.trailing_zeros();
            w.free[l as usize].push(w.made);
            w.made += 1 << l;
        }
        w.made += 1 << log;
        Some(Array { first, log })
    }
}
