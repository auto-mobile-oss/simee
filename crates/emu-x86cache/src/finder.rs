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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    const REGION: u32 = 1 << 24;

    /// Address `offset` in page `page`.
    fn key(page: u64, offset: u64) -> Packed {
        Packed { pc: 0x7f00_0000_0000 + page * 4096 + offset, place: page % 700 << 24 | 0x46 }
    }

    fn block(n: u32) -> Block {
        Block { id: BlockId(n), entry: n * 16 }
    }

    fn array(f: &Finder, key: Packed) -> Array {
        Array::unpack(f.pages.find(page_of(key)).expect("a page").entry).expect("blocks")
    }

    /// Each line that was ever made is in one array, or free, once.
    fn check_lines(f: &Finder, w: &Writer, pages: impl Iterator<Item = Packed>) {
        let mut all = HashSet::new();
        let mut add = |i: u32| assert!(all.insert(i), "line {i} twice");
        for a in pages.map(|k| array(f, k)) {
            for i in a.lines() {
                add(i);
                let mut next = f.at(i).next();
                while let Some(spill) = next {
                    add(spill);
                    next = f.at(spill).next();
                }
            }
        }
        for (log, free) in (0..).zip(&w.free) {
            free.iter().for_each(|&first| Array { first, log }.lines().for_each(&mut add));
        }
        assert_eq!(all.len(), w.made as usize, "lines were lost");
    }

    #[test]
    fn an_array_comes_out_of_its_word_as_it_went_in() {
        for log in 0..=LARGEST {
            for first in [0, 1 << log, 5 << log, (1 << 29) - (1 << log)] {
                let a = Array { first, log };
                assert_eq!((Array::unpack(a.pack()), a.pack() % 2), (Some(a), 0));
                let mut lines = vec![0; 1 << log];
                (0..4096).for_each(|o| lines[(a.line(o) - first) as usize] += 1);
                assert!(lines.iter().all(|&n| n == 4096 >> log), "addresses are spread evenly");
            }
        }
        assert_eq!(Array::unpack(0), None);
    }

    /// Pages with one block, with many, and one with a block at every address, which grow and shrink.
    #[test]
    fn it_holds_what_a_map_holds() {
        let (f, mut w, mut map) = (Finder::new(100_000, REGION), Writer::default(), HashMap::new());
        let mut x = 1u64;
        for step in 1..400_000u32 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            // Page 0 fills up while others stay small; every 100,000 steps most go.
            let page = (x >> 33) % 300 * ((x >> 50) % 3);
            let k = key(page, offset_of(page, x >> 20));
            let fills = step % 100_000 < 70_000;
            match map.get(&k.pc) {
                Some(&b) if !fills || step % 4 == 0 => {
                    f.remove(&mut w, k, BlockId(b));
                    map.remove(&k.pc);
                }
                None if fills => {
                    f.insert(&mut w, k, block(step));
                    map.insert(k.pc, step);
                }
                _ => {}
            }
            assert_eq!(f.find(k), map.get(&k.pc).map(|&b| block(b)));
            if matches!(step % 100_000, 69_999 | 99_999) {
                for page in 0..600 {
                    for offset in 0..if page == 0 { 4096 } else { 128 } {
                        let k = key(page, offset);
                        assert_eq!(f.find(k), map.get(&k.pc).map(|&b| block(b)), "page {page} at {offset:#x}");
                    }
                }
                let pages: HashSet<u64> = map.keys().map(|pc| (pc - 0x7f00_0000_0000) >> 12).collect();
                assert_eq!(w.pages.len(), pages.len(), "a page without a number goes with its last block");
                check_lines(&f, &w, pages.into_iter().map(|p| key(p, 0)));
            }
        }
    }

    fn offset_of(page: u64, x: u64) -> u64 {
        x % if page == 0 { 4096 } else { 1 + page * 7 % 97 }
    }

    #[test]
    fn a_page_can_have_a_block_at_every_address() {
        let (f, mut w) = (Finder::new(10_000, REGION), Writer::default());
        for o in 0..4096 {
            f.insert(&mut w, key(1, o), block(o as u32));
        }
        assert_eq!(array(&f, key(1, 0)).log, LARGEST);
        assert!((0..4096).all(|o| f.find(key(1, o)) == Some(block(o as u32)) && f.find(key(2, o)).is_none()));
        check_lines(&f, &w, [key(1, 0)].into_iter());
        for o in 1..4096 {
            f.remove(&mut w, key(1, o), BlockId(o as u32));
        }
        assert_eq!((f.find(key(1, 0)), array(&f, key(1, 0)).log), (Some(block(0)), 1));
        check_lines(&f, &w, [key(1, 0)].into_iter());
    }

    #[test]
    fn a_block_is_removed_only_by_its_number() {
        let (f, mut w) = (Finder::new(1000, REGION), Writer::default());
        f.insert(&mut w, key(1, 0), block(7));
        f.remove(&mut w, key(1, 0), BlockId(8));
        f.remove(&mut w, key(1, 1), BlockId(7));
        f.remove(&mut w, key(2, 0), BlockId(7));
        assert_eq!(f.find(key(1, 0)), Some(block(7)));
        f.remove(&mut w, key(1, 0), BlockId(7));
        assert_eq!(f.find(key(1, 0)), None);
    }

    /// Only 24 bits of a number are in a slot: the rest is the region's, whose blocks begin anywhere.
    #[test]
    fn a_number_is_whole_wherever_its_region_begins() {
        let (f, mut w) = (Finder::new(1 << 16, 1 << 16), Writer::default());
        let firsts = [0, 0xff_fff0, 0x100_0000, 0x7fff_ffff, 0xffff_fff8, 0xffff_ffff, 5];
        for (r, first) in (0..).zip(firsts) {
            f.begin(r << 16, BlockId(first));
            // The last can't be had in a region of 64 KiB, but in one of 256 MiB.
            for n in [0, 1, 7, 8, 100, 0xff_ffff] {
                let b = Block { id: BlockId(first.wrapping_add(n)), entry: r << 16 | n * 16 & 0xffff };
                f.insert(&mut w, key(r.into(), n as u64 & 0xfff), b);
                assert_eq!(f.find(key(r.into(), n as u64 & 0xfff)), Some(b), "{n} after {first:#x}");
            }
        }
        // The entry with the highest number that a cache can have.
        let f = Finder::new(1, 0xf_fff0 << 8);
        let last = Block { id: BlockId(1), entry: 0xffff_ffe0 };
        f.insert(&mut Writer::default(), key(1, 0xfff), last);
        assert_eq!(f.find(key(1, 0xfff)), Some(last));
    }

    #[test]
    fn a_page_keeps_its_number_while_it_has_blocks() {
        let (f, mut w) = (Finder::new(1000, REGION), Writer::default());
        assert_eq!(f.page(key(1, 0)), None);
        f.insert(&mut w, key(1, 0), block(1));
        assert_eq!(f.page(key(1, 0)), None, "a block without one");
        f.set_page(&mut w, key(1, 5), PageId(9));
        assert_eq!((f.page(key(1, 0)), f.find(key(1, 0))), (Some(PageId(9)), Some(block(1))));
        f.sweep(&mut w);
        assert_eq!(f.page(key(1, 0)), Some(PageId(9)));
        f.remove(&mut w, key(1, 0), BlockId(1));
        assert_eq!(f.page(key(1, 0)), Some(PageId(9)), "until the next sweep");
        f.sweep(&mut w);
        assert_eq!((f.page(key(1, 0)), w.pages.len()), (None, 0));
    }

    /// The guest maps pages, jumps there, and nothing is ever translated.
    #[test]
    fn pages_without_blocks_cost_a_bounded_amount() {
        let (f, mut w) = (Finder::new(4 * PAGES, REGION), Writer::default());
        for n in 0..100 {
            f.set_page(&mut w, key(n, 0), PageId(n as u32 + 1));
            f.insert(&mut w, key(n, 0), block(n as u32));
        }
        for n in 100..5 * PAGES as u64 {
            f.set_page(&mut w, key(n, 0), PageId(n as u32 + 1));
            assert!(w.pages.len() <= PAGES, "{}", w.pages.len());
        }
        assert!((0..100).all(|n| f.page(key(n, 0)) == Some(PageId(n as u32 + 1))), "a page with a block keeps its number");
        // More pages with blocks than that keep theirs too, and a sweep doesn't come with every new one then.
        for n in 0..PAGES as u64 {
            f.insert(&mut w, key(1 << 20 | n, 0), block(n as u32));
            f.set_page(&mut w, key(1 << 20 | n, 0), PageId(n as u32 + 1));
        }
        f.sweep(&mut w);
        let left = w.left;
        for n in 0..100 {
            f.set_page(&mut w, key(1 << 30 | n, 0), PageId(1));
        }
        assert!(left > PAGES && w.pages.len() == left + 100, "{} of {left}", w.pages.len());
    }

    /// Runs `change` once, at `step` of a lookup of `key`.
    fn find_while(f: &Finder, key: Packed, step: u8, change: impl FnOnce()) -> Option<Block> {
        let mut change = Some(change);
        let found = f.find_with(key, |s| {
            if s == step
                && let Some(change) = change.take()
            {
                change();
            }
        });
        assert!(change.is_none(), "step {step} never came");
        found
    }

    #[test]
    fn a_block_whose_array_is_copied_and_used_again_during_a_lookup_is_found() {
        for step in [0, 1, 2] {
            let (f, mut w) = (Finder::new(1000, REGION), Writer::default());
            f.insert(&mut w, key(1, 0), block(1));
            let old = array(&f, key(1, 0));
            let found = find_while(&f, key(1, 0), step, || {
                (1..5).for_each(|o| f.insert(&mut w, key(1, o), block(1 + o as u32)));
                // Another page gets its line, with a block at the same address.
                f.insert(&mut w, key(2, 0), block(99));
                assert_eq!(array(&f, key(2, 0)), old);
            });
            assert_eq!(found, Some(block(1)), "step {step}");
        }
    }

    #[test]
    fn a_lookup_finds_nothing_of_a_page_that_got_the_array() {
        for step in [0, 1] {
            let (f, mut w) = (Finder::new(1000, REGION), Writer::default());
            f.insert(&mut w, key(1, 0), block(1));
            let old = array(&f, key(1, 0));
            let found = find_while(&f, key(1, 0), step, || {
                f.remove(&mut w, key(1, 0), BlockId(1));
                f.insert(&mut w, key(2, 0), block(99));
                assert_eq!(array(&f, key(2, 0)), old);
            });
            assert_eq!(found, None, "step {step}");
        }
    }

    /// Addresses that share the line of an array of `1 << log`.
    fn together(log: u32) -> impl Iterator<Item = u64> {
        let a = Array { first: 0, log };
        (0..4096).filter(move |&o| a.line(o) == a.line(0))
    }

    #[test]
    fn a_block_whose_spill_line_is_used_again_during_a_lookup_is_found() {
        let (f, mut w) = (Finder::new(1000, REGION), Writer::default());
        // Eight in one line of four.
        let all: Vec<u64> = together(2).take(SLOTS + 1).collect();
        let others = (0..4096).filter(|o| !all.contains(o)).take(1);
        for o in others.chain(all.iter().copied()) {
            f.insert(&mut w, key(1, o), block(o as u32));
        }
        let old = array(&f, key(1, 0));
        assert_eq!(old.log, 2);
        let spill = f.at(old.line(all[0])).next().expect("a spill line");
        let last = all[SLOTS];
        assert!(f.at(spill).find(last) != 0);
        let found = find_while(&f, key(1, last), 2, || {
            // Eight more double it, and its lines go to others, with blocks at the same address.
            let more = (0..4096).filter(|&o| f.find(key(1, o)).is_none()).take(8).collect::<Vec<_>>();
            more.into_iter().for_each(|o| f.insert(&mut w, key(1, o), block(o as u32)));
            (2..12).for_each(|p| f.insert(&mut w, key(p, last), block(5000 + p as u32)));
            assert!(!w.free[0].contains(&spill) && f.at(spill).find(last) >> NUMBER != u64::from(last as u32 + 1));
        });
        assert_eq!(found, Some(block(last as u32)));
    }

    /// Readers never miss a block that stays, or get one of another key, while arrays grow, shrink and change hands.
    #[test]
    fn readers_and_a_writer_at_once() {
        let (f, mut w) = (Finder::new(400_000, REGION), Writer::default());
        const PAGES: u64 = 200;
        // One block of each page stays, at an address of its own.
        let stays = |n: u64| n / PAGES == n % PAGES % 40;
        let at = |n: u64| key(n % PAGES, n / PAGES);
        const ALL: u64 = PAGES * 60;
        for n in (0..ALL).filter(|&n| stays(n)) {
            f.insert(&mut w, at(n), block(n as u32));
        }
        let over = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            for r in 0..3 {
                let (f, over) = (&f, &over);
                s.spawn(move || {
                    let mut n = r;
                    while !over.load(Relaxed) {
                        n = (n + 7919) % ALL;
                        let got = f.find(at(n));
                        assert!(got == Some(block(n as u32)) || !stays(n) && got.is_none(), "{n}: {got:?}");
                    }
                });
            }
            for round in 0..40 {
                // Page after page in some rounds, all together in others.
                let order = |n: u64| if round % 2 == 0 { n } else { n % 60 * PAGES + n / 60 };
                for n in (0..ALL).map(order).filter(|&n| !stays(n)) {
                    f.insert(&mut w, at(n), block(n as u32));
                }
                for n in (0..ALL).map(order).filter(|&n| !stays(n)) {
                    f.remove(&mut w, at(n), BlockId(n as u32));
                }
            }
            over.store(true, Relaxed);
        });
        check_lines(&f, &w, (0..PAGES).map(|p| key(p, 0)));
    }
}
