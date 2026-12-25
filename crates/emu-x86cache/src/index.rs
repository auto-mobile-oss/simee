//! Which block's code is where, and what it was made from: read without a lock, whenever a vCPU leaves a block for the
//! interpreter or through an exit.
//!
//! A region's records are only added to, until the region is emptied, and then nobody is in translated code ([`crate::Exclusive`]). So who
//! has been inside ([`crate::Inside`]) since before it got into a block reads that block's record, and no other's. A record stays as it
//! was made but for `alive`, which goes from true to false once.
//!
//! # Orderings
//!
//! Everything is an atomic, and nothing moves, so there are two questions: whether a reader sees a record at all, and whether it
//! sees that the block is gone.
//!
//! - `count` is stored with release after all of a record, its points and its `starts`, and loaded with acquire before any of them. Who
//!   sees it counted sees it whole. Who doesn't, though it is in that block, came by a link, whose store is no release: it asks again with
//!   the cache's lock held;
//! - `alive` is stored, with the lock held, before [`crate::Cache::removals`] goes up and before a page loses its marks, both of them releases.
//!   Who loaded either of those with acquire, and learned something new from it, finds `alive` false afterwards;
//! - `count` goes back to 0 in an exclusive step. Who enters after it loads `stop` with acquire, and sees that.

use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

use emu_x86gen::{Key, Point};
use emu_x86math::{BLOCK_ALIGN, REGIONS, Regions, find_point};

use crate::books::unpack;
use crate::table::Packed;
use crate::{Block, BlockId, PageId};

/// How many bytes of code share a number in [`Region::starts`]: about a block, and 1/64 of the code's size for the numbers.
const PIECE: u32 = 256;
/// Records, and words of points, that are made at once.
const SEGMENT: usize = 1024;
/// In [`Region::starts`]: no block begins there or after it.
const NONE: u32 = !0;
/// Most blocks' points take less, and are looked through without an allocation.
const FEW: usize = 32;

/// Some that are made when the first of [`SEGMENT`] is stored, and stay where they are.
#[derive(Debug)]
struct Store<T>(Box<[OnceLock<Box<[T]>>]>);

impl<T: Default> Store<T> {
    fn new(len: usize) -> Store<T> {
        Store((0..len.div_ceil(SEGMENT)).map(|_| OnceLock::new()).collect())
    }

    fn capacity(&self) -> usize {
        self.0.len() * SEGMENT
    }

    fn make(&self, i: usize) -> &T {
        &self.0[i / SEGMENT].get_or_init(|| (0..SEGMENT).map(|_| T::default()).collect())[i % SEGMENT]
    }

    fn get(&self, i: usize) -> Option<&T> {
        self.0.get(i / SEGMENT)?.get().map(|s| &s[i % SEGMENT])
    }
}

#[derive(Debug, Default)]
struct Record {
    pc: AtomicU64,
    place: AtomicU64,
    entry: AtomicU32,
    len: AtomicU32,
    /// Its first word in [`Region::points`], and how many bytes there are.
    points_at: AtomicU32,
    points: AtomicU32,
    alive: AtomicBool,
}

#[derive(Debug)]
struct Region {
    /// How many blocks it has.
    count: AtomicU32,
    /// The number of its first block. The others' follow, since blocks go in one region at a time.
    first: AtomicU32,
    /// For each [`PIECE`] of the region the first block that begins in it or after it.
    starts: Box<[AtomicU32]>,
    records: Store<Record>,
    /// By block, the number of its page that it compares at its outer entry, 0 without one. Apart from the records, since it is asked for
    /// at nearly every lookup, and they aren't: 16 blocks a cache line.
    pages: Store<AtomicU32>,
    /// Every block's points, as [`emu_x86math::encode_point`] writes them, eight bytes a word. A block's begin with a word.
    points: Store<AtomicU64>,
}

/// The records of every region. Whatever changes them is called with the cache's lock held.
#[derive(Debug)]
pub struct Index {
    /// A region's length.
    size: u32,
    regions: Box<[Region]>,
    /// The blocks whose [`Index::bury`] is put off, for a bug that a Tear model plants.
    #[cfg(feature = "tear")]
    late: std::sync::Mutex<Option<Vec<(usize, usize)>>>,
    /// The next [`Index::at_host`] is by somebody who doesn't see the newest blocks yet.
    #[cfg(test)]
    pub behind: AtomicBool,
}

/// What a record is made of.
pub struct New<'a> {
    pub id: BlockId,
    pub key: Packed,
    pub entry: u32,
    pub len: u32,
    pub page: Option<PageId>,
    pub points: &'a [u8],
}

/// A block, dead or alive.
#[derive(Clone, Copy)]
pub struct Found<'a> {
    region: &'a Region,
    record: &'a Record,
    i: usize,
}

impl Found<'_> {
    pub fn id(&self) -> BlockId {
        BlockId(self.region.first.load(Relaxed).wrapping_add(self.i as u32))
    }

    pub fn packed(&self) -> Packed {
        Packed { pc: self.record.pc.load(Relaxed), place: self.record.place.load(Relaxed) }
    }

    pub fn key(&self) -> Key {
        unpack(self.packed())
    }

    pub fn entry(&self) -> u32 {
        self.record.entry.load(Relaxed)
    }

    pub fn len(&self) -> u32 {
        self.record.len.load(Relaxed)
    }

    /// The page number it compares, which its page keeps as long as the block lives.
    #[cfg(test)]
    pub fn page(&self) -> Option<PageId> {
        self.region.page(self.i)
    }

    /// Whether lookups still find it, as of the last thing the caller loaded with acquire.
    pub fn is_alive(&self) -> bool {
        self.record.alive.load(Relaxed)
    }

    /// The guest instruction and flags at a host offset in it.
    pub fn point(&self, host: u32) -> Option<Point> {
        let (at, bytes) = (self.record.points_at.load(Relaxed) as usize, self.record.points.load(Relaxed) as usize);
        let words = bytes.div_ceil(8);
        let (mut few, mut many);
        let copy: &mut [[u8; 8]] = if words <= FEW {
            few = [[0; 8]; FEW];
            &mut few[..words]
        } else {
            many = vec![[0; 8]; words];
            &mut many
        };
        for (i, word) in copy.iter_mut().enumerate() {
            *word = self.region.points.get(at + i)?.load(Relaxed).to_le_bytes();
        }
        find_point(&copy.as_flattened()[..bytes], host - self.entry()).ok()?
    }
}

impl Region {
    fn new(size: u32) -> Region {
        Region {
            count: AtomicU32::new(0),
            first: AtomicU32::new(0),
            starts: (0..size.div_ceil(PIECE)).map(|_| AtomicU32::new(NONE)).collect(),
            records: Store::new((size / BLOCK_ALIGN) as usize),
            pages: Store::new((size / BLOCK_ALIGN) as usize),
            // As many bytes as there are of code. Android's blocks need a fifth of that.
            points: Store::new(size as usize / 8),
        }
    }

    fn page(&self, i: usize) -> Option<PageId> {
        Some(PageId(self.pages.get(i)?.load(Relaxed))).filter(|p| p.0 != 0)
    }

    /// The last record, for who has the lock.
    fn last(&self) -> Option<&Record> {
        self.records.get((self.count.load(Relaxed) as usize).checked_sub(1)?)
    }

    /// How many words of points it has.
    fn words(&self) -> usize {
        self.last().map_or(0, |r| r.points_at.load(Relaxed) as usize + (r.points.load(Relaxed) as usize).div_ceil(8))
    }
}

impl Index {
    pub fn new(regions: &Regions) -> Index {
        let size = regions.region_size();
        Index {
            size,
            regions: (0..REGIONS).map(|_| Region::new(size)).collect(),
            #[cfg(feature = "tear")]
            late: Default::default(),
            #[cfg(test)]
            behind: AtomicBool::new(false),
        }
    }

    /// Whether the region that holds `entry` has room for so many bytes of points.
    pub fn has_room(&self, entry: u32, points: usize) -> bool {
        let region = &self.regions[(entry / self.size) as usize];
        region.words() + points.div_ceil(8) <= region.points.capacity()
    }

    /// Adds a block behind the others of its region: its number, and where it begins, come after theirs. There is room for its points.
    pub fn add(&self, new: &New<'_>) {
        let r = new.entry / self.size;
        let region = &self.regions[r as usize];
        let count = region.count.load(Relaxed);
        if count == 0 {
            region.first.store(new.id.0, Relaxed);
        }
        debug_assert_eq!(region.first.load(Relaxed).wrapping_add(count), new.id.0);
        let piece = |entry: u32| (entry - r * self.size) / PIECE;
        let from = region.last().map_or(0, |last| piece(last.entry.load(Relaxed)) + 1);
        for start in region.starts.iter().take(piece(new.entry) as usize + 1).skip(from as usize) {
            start.store(count, Relaxed);
        }
        let words = region.words();
        for (i, bytes) in new.points.chunks(8).enumerate() {
            let mut word = [0; 8];
            word[..bytes.len()].copy_from_slice(bytes);
            region.points.make(words + i).store(u64::from_le_bytes(word), Relaxed);
        }
        let record = region.records.make(count as usize);
        record.pc.store(new.key.pc, Relaxed);
        record.place.store(new.key.place, Relaxed);
        record.entry.store(new.entry, Relaxed);
        record.len.store(new.len, Relaxed);
        record.points_at.store(words as u32, Relaxed);
        record.points.store(new.points.len() as u32, Relaxed);
        region.pages.make(count as usize).store(new.page.map_or(0, |p| p.0), Relaxed);
        record.alive.store(true, Relaxed);
        region.count.store(count + 1, Release);
    }

    /// The block is found no more. Before anybody is told so, and before its page loses a mark.
    pub fn bury(&self, region: usize, i: usize) {
        #[cfg(feature = "tear")]
        if let Some(late) = &mut *self.late.lock().expect("one thread") {
            late.push((region, i));
            return;
        }
        if let Some(record) = self.regions[region].records.get(i) {
            record.alive.store(false, Relaxed);
        }
    }

    #[cfg(feature = "tear")]
    pub fn bury_late(&self, late: bool) {
        let kept = std::mem::replace(&mut *self.late.lock().expect("one thread"), late.then(Vec::new));
        kept.into_iter().flatten().for_each(|(region, i)| self.bury(region, i));
    }

    /// Empties a region, while everyone is stopped.
    pub fn clear(&self, region: usize) {
        let region = &self.regions[region];
        region.count.store(0, Relaxed);
        for start in &region.starts {
            // The first that isn't used, and so none after it.
            if start.swap(NONE, Relaxed) == NONE {
                break;
            }
        }
    }

    #[cfg(test)]
    fn count(&self, region: usize) -> usize {
        self.regions[region].count.load(Relaxed) as usize
    }

    /// Block `i` of a region.
    pub fn get(&self, region: usize, i: usize) -> Option<Found<'_>> {
        let region = &self.regions[region];
        let i = Some(i).filter(|&i| i < region.count.load(Acquire) as usize)?;
        Some(Found { region, record: region.records.get(i)?, i })
    }

    /// The record of a block, as long as its region isn't emptied.
    pub fn of(&self, block: Block) -> Option<Found<'_>> {
        let r = (block.entry / self.size) as usize;
        let first = self.regions.get(r)?.first.load(Relaxed);
        self.get(r, block.id.0.wrapping_sub(first) as usize).filter(|b| b.entry() == block.entry)
    }

    /// The page number that a block compares, which its page keeps as long as the block lives. For a block whose region wasn't emptied since
    /// the caller learned of it. Doesn't touch the record.
    pub fn page_of(&self, block: Block) -> Option<PageId> {
        let region = self.regions.get((block.entry / self.size) as usize)?;
        let i = block.id.0.wrapping_sub(region.first.load(Relaxed));
        debug_assert!(self.of(block).is_some() || i >= region.count.load(Acquire), "{block:?} is another block by now");
        if i < region.count.load(Acquire) { region.page(i as usize) } else { None }
    }

    /// The block with this number, dead or alive, and where it is. For who has the lock.
    pub fn numbered(&self, id: BlockId) -> Option<(usize, usize, Found<'_>)> {
        self.regions.iter().enumerate().find_map(|(r, region)| {
            let i = id.0.wrapping_sub(region.first.load(Relaxed)) as usize;
            Some((r, i, self.get(r, i)?))
        })
    }

    /// The block whose code holds the host offset. `None` also for one that the caller doesn't see yet.
    pub fn at_host(&self, host: u32) -> Option<Found<'_>> {
        #[cfg(test)]
        if self.behind.swap(false, Relaxed) {
            return None;
        }
        let r = host / self.size;
        let region = self.regions.get(r as usize)?;
        let count = region.count.load(Acquire) as usize;
        // What was stored after `count` is about blocks after the last one that is counted.
        let start = |piece: usize| region.starts.get(piece).map_or(count, |s| count.min(s.load(Relaxed) as usize));
        let piece = ((host - r * self.size) / PIECE) as usize;
        // One that begins in this piece, or the last one before it.
        let (mut from, mut to) = (start(piece), start(piece + 1));
        while from < to {
            let middle = usize::midpoint(from, to);
            if region.records.get(middle)?.entry.load(Relaxed) <= host { from = middle + 1 } else { to = middle }
        }
        let i = from.checked_sub(1)?;
        let found = Found { region, record: region.records.get(i)?, i };
        (host - found.entry() < found.len()).then_some(found)
    }
}

#[cfg(test)]
mod tests {
    use emu_x86gen::FlagsAt;
    use emu_x86math::{Previous, START, encode_point};

    use super::*;
    use crate::books::pack;
    use crate::tests::ROUNDS;

    const SIZE: u32 = 4096;

    fn index() -> Index {
        Index::new(&Regions::new(1 << 16).expect("room"))
    }

    fn new(n: u32, entry: u32, len: u32) -> New<'static> {
        New { id: BlockId(n), key: Packed { pc: n.into(), place: 1 << 24 }, entry, len, page: Some(PageId(n + 1)), points: &[] }
    }

    /// Every offset, against the ranges themselves: blocks shorter than a piece and longer than several, gaps, and a region that is
    /// filled a second time with others. After each block, so that the pieces past the last one count too.
    #[test]
    fn a_host_offset_finds_its_block_wherever_the_pieces_end() {
        let index = index();
        let mut n = 100;
        for round in 0..3 {
            let mut all: Vec<(u32, u32, u32)> = Vec::new();
            let mut at = 0;
            for len in [1, 16, 17, 239, 256, 257, 1, 1024, 3, 600].into_iter().skip(round) {
                index.add(&new(n, at, len));
                all.push((at, len, n));
                (n, at) = (n + 1, at + len.next_multiple_of(16));
                for host in 0..SIZE {
                    let real = all.iter().find(|&&(at, len, _)| (at..at + len).contains(&host)).map(|&(.., n)| n);
                    let found = index.at_host(host).map(|b| (b.id().0, b.key().pc, b.page()));
                    assert_eq!(found, real.map(|n| (n, n.into(), Some(PageId(n + 1)))), "offset {host} in round {round}");
                }
            }
            assert!(at <= SIZE);
            assert!([SIZE, SIZE * 16, !0].iter().all(|&host| index.at_host(host).is_none()));
            for &(entry, len, n) in &all {
                let b = index.of(Block { id: BlockId(n), entry }).expect("it is there");
                assert_eq!((b.id().0, b.len()), (n, len));
                assert_eq!(index.page_of(Block { id: BlockId(n), entry }), Some(PageId(n + 1)));
                assert!(index.of(Block { id: BlockId(n + 1), entry }).is_none(), "another block's number");
            }
            index.clear(0);
            assert!((0..SIZE).all(|host| index.at_host(host).is_none()));
        }
    }

    /// Few and many, and as many bytes as fill their last word or don't, each next to another block's.
    #[test]
    fn a_block_has_its_own_points() {
        let index = index();
        let guest = |n: u32, i: u32| (n * 7 + i) as u16;
        let sizes = [0, 1, 2, 3, 4, 5, 60, 127, 128, 129, 300];
        for (n, &points) in sizes.iter().enumerate() {
            let (mut bytes, mut prev) = (Vec::new(), START);
            for i in 0..points {
                let p = Point { host: i, guest: guest(n as u32, i), flags: FlagsAt::Host };
                bytes.extend_from_slice(encode_point(prev, p).expect("in order").as_slice());
                prev = Previous::of(p);
            }
            index.add(&New { points: &bytes, ..new(n as u32, n as u32 * 320, 320) });
        }
        for (n, &points) in sizes.iter().enumerate() {
            let at = n as u32 * 320;
            let b = index.at_host(at).expect("it is there");
            for i in 0..320 {
                let last = points.min(i + 1).checked_sub(1);
                assert_eq!(b.point(at + i).map(|p| p.guest), last.map(|i| guest(n as u32, i)), "point {i} of block {n}");
            }
        }
    }

    #[test]
    fn points_that_would_not_fit_are_told_before() {
        let index = index();
        assert!(index.has_room(0, 8 * SEGMENT) && !index.has_room(0, 8 * SEGMENT + 1));
        index.add(&New { points: &[0; 17], ..new(0, 0, 16) });
        assert!(index.has_room(16, 8 * (SEGMENT - 3)) && !index.has_room(16, 8 * (SEGMENT - 3) + 1));
        assert!(index.has_room(SIZE, 8 * SEGMENT), "another region");
        index.clear(0);
        assert!(index.has_room(0, 8 * SEGMENT));
    }

    /// A reader that finds a block finds all of it, while a writer adds them: the last one counted is asked for first.
    #[test]
    fn a_block_that_is_counted_is_whole() {
        let index = index();
        let bytes = |n: u32| {
            let p = Point { host: 0, guest: n as u16, flags: FlagsAt::Host };
            encode_point(START, p).expect("in order").as_slice().to_vec()
        };
        // 16 bytes each, a region a round.
        let rounds = if cfg!(debug_assertions) { 200 } else { 4000 };
        let stop = std::sync::Barrier::new(3);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    for round in 0..rounds {
                        stop.wait();
                        let (first, mut last) = (round * 256, 0);
                        while last < 255 {
                            let count = index.count(0) as u32;
                            let Some(i) = count.checked_sub(1) else { continue };
                            last = i;
                            // The one after it may be there or not, by now.
                            for i in [i, (i + 1).min(255)] {
                                let Some(b) = index.at_host(i * 16 + 7) else {
                                    assert!(i == count, "block {i} of {count} isn't found");
                                    continue;
                                };
                                let n = first + i;
                                assert_eq!((b.id().0, b.key().pc, b.page()), (n, n.into(), Some(PageId(n + 1))));
                                assert_eq!(b.point(i * 16 + 7).map(|p| p.guest), Some(n as u16));
                                assert!(b.is_alive());
                            }
                        }
                        stop.wait();
                    }
                });
            }
            for round in 0..rounds {
                stop.wait();
                for i in 0..256 {
                    let n = round * 256 + i;
                    index.add(&New { points: &bytes(n), ..new(n, i * 16, 16) });
                }
                stop.wait();
                index.clear(0);
            }
        });
    }

    #[test]
    fn a_key_comes_back_as_it_was() {
        let key = Key { pc: 0xffff_8000_1234_5678, frame: 0xf_ffff_ffff_f000, mode: emu_x86cpu::CodeMode(0xab_cdef) };
        let index = index();
        index.add(&New { key: pack(&key).expect("a key"), ..new(5, 0, 16) });
        assert_eq!(index.at_host(3).map(|b| b.key()), Some(key));
    }

    /// Beside [`crate::Cache::removals`]' and the marks' own tests: who hears that something was removed sees that it was this block.
    #[test]
    fn a_buried_block_is_dead_for_who_was_told() {
        let index = index();
        (0..256).for_each(|i| index.add(&new(i, i * 16, 16)));
        let told = AtomicU64::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                for _ in 0..ROUNDS / 256 {
                    for i in 0..256 {
                        index.bury(0, i);
                        told.fetch_add(1, Release);
                    }
                    // Another round is another region's, as far as the reader can tell.
                    while !told.load(Acquire).is_multiple_of(512) {
                        std::hint::spin_loop();
                    }
                }
            });
            for _ in 0..ROUNDS / 256 {
                let mut seen = 0;
                while seen < 256 {
                    seen = (told.load(Acquire) % 512) as u32;
                    if let Some(i) = seen.checked_sub(1) {
                        assert!(!index.at_host(i * 16).expect("it is there").is_alive(), "block {i}");
                    }
                }
                index.clear(0);
                (0..256).for_each(|i| index.add(&new(i, i * 16, 16)));
                told.fetch_add(256, Release);
            }
        });
    }
}
