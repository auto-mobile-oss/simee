//! Which block's code is where, and what it was made from: read without a lock, whenever a vCPU leaves a block for the
//! interpreter or through an exit.
//!
//! Each chunk of the code cache ([`emu_x86math::Chunk`]) has its records. The vCPU whose chunk it is writes one before it takes the
//! cache's lock ([`Index::prepare`]), and counts it with the lock held, when the block is published ([`Index::count_in`]). Records are only
//! added to a chunk, until its region is emptied, and then nobody is in the region's code or can get there ([`crate::Cache::evict`]). So who
//! has been inside ([`crate::Inside`]) since before it got into a block reads that block's record, and no other's. A record stays as it
//! was made but for `alive`, which goes from true to false once.
//!
//! # Orderings
//!
//! Everything is an atomic, and nothing moves, so there are two questions: whether a reader sees a record at all, and whether it
//! sees that the block is gone.
//!
//! - `count` is stored with release after all of a record, its points and its `starts`, and loaded with acquire before any of them. Who
//!   sees it counted sees it whole. Who found the block in the table does. So does who came by a link: no link leads to a block before every
//!   vCPU has executed a serializing instruction ([`crate::Host::serialize`]), or will before it goes in, and so none looks at what was there
//!   before;
//! - `alive` is stored, with the lock held, before [`crate::Cache::removals`] goes up and before a page loses its marks, both of them releases.
//!   Who loaded either of those with acquire, and learned something new from it, finds `alive` false afterwards;
//! - `count` goes back to 0 when every vCPU has been outside, or polled, since the last way to the chunk's blocks was gone. The next vCPU that
//!   writes there sees that by the lock, and the others with the next block's count.

use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

use emu_x86gen::{Key, Point};
use emu_x86math::{BLOCK_ALIGN, CHUNK, REGIONS, Regions, find_point};

use crate::books::unpack;
use crate::table::Packed;
use crate::{Block, BlockId, PageId};

/// How many bytes of code share a number in [`Chunk::starts`]: about a block, and 1/64 of the code's size for the numbers.
const PIECE: u32 = 256;
/// Records, and words of points, that are made at once. A chunk that is full of an Android guest's blocks has about 250 records and
/// 1,700 words.
const SEGMENT: usize = 256;
/// In [`Chunk::starts`]: no block begins there or after it.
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
    id: AtomicU32,
    entry: AtomicU32,
    len: AtomicU32,
    /// Its first word in [`Chunk::points`], and how many bytes there are.
    points_at: AtomicU32,
    points: AtomicU32,
    /// The number of its page that it compares at its outer entry, 0 without one.
    page: AtomicU32,
    alive: AtomicBool,
}

#[derive(Debug)]
struct Chunk {
    /// Where it begins.
    at: u32,
    /// How many blocks it has.
    count: AtomicU32,
    /// For each [`PIECE`] of the chunk the first block that begins in it or after it.
    starts: Box<[AtomicU32]>,
    records: Store<Record>,
    /// Every block's points, as [`emu_x86math::encode_point`] writes them, eight bytes a word. A block's begin with a word.
    points: Store<AtomicU64>,
}

/// The records of every chunk.
#[derive(Debug)]
pub struct Index {
    layout: Regions,
    /// Made when the first block goes there.
    chunks: Box<[OnceLock<Chunk>]>,
    /// How often each region was closed: [`Index::closings`].
    closings: [AtomicU32; REGIONS as usize],
    /// [`Index::take_emptied`].
    emptied: AtomicU32,
    /// The blocks whose [`Index::bury`] is put off, for a bug that a Tear model plants.
    #[cfg(feature = "tear")]
    late: std::sync::Mutex<Option<Vec<(usize, usize)>>>,
    /// The next [`Index::at_host`] is by somebody who doesn't see the newest blocks yet.
    #[cfg(test)]
    pub behind: AtomicBool,
}

/// What a record is made of. The number comes with [`Index::count_in`].
pub struct New<'a> {
    pub key: Packed,
    pub entry: u32,
    pub len: u32,
    pub page: Option<PageId>,
    pub points: &'a [u8],
}

/// A block, dead or alive.
#[derive(Clone, Copy)]
pub struct Found<'a> {
    chunk: &'a Chunk,
    record: &'a Record,
}

impl Found<'_> {
    pub fn id(&self) -> BlockId {
        BlockId(self.record.id.load(Relaxed))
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
    pub fn page(&self) -> Option<PageId> {
        Some(PageId(self.record.page.load(Relaxed))).filter(|p| p.0 != 0)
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
            *word = self.chunk.points.get(at + i)?.load(Relaxed).to_le_bytes();
        }
        find_point(&copy.as_flattened()[..bytes], host - self.entry()).ok()?
    }
}

impl Chunk {
    fn new(at: u32, size: u32) -> Chunk {
        Chunk {
            at,
            count: AtomicU32::new(0),
            starts: (0..size.div_ceil(PIECE)).map(|_| AtomicU32::new(NONE)).collect(),
            records: Store::new((size / BLOCK_ALIGN) as usize),
            // As many bytes as there are of code. Android's blocks need a fifth of that.
            points: Store::new(size as usize / 8),
        }
    }

    /// The last record that is counted, for the vCPU whose chunk it is.
    fn last(&self) -> Option<&Record> {
        self.records.get((self.count.load(Relaxed) as usize).checked_sub(1)?)
    }

    /// How many words of points it has.
    fn words(&self) -> usize {
        self.last().map_or(0, |r| r.points_at.load(Relaxed) as usize + (r.points.load(Relaxed) as usize).div_ceil(8))
    }

    /// The block whose code holds the host offset.
    fn at_host(&self, host: u32) -> Option<Found<'_>> {
        let count = self.count.load(Acquire) as usize;
        // What was stored after `count` is about blocks after the last one that is counted.
        let start = |piece: usize| self.starts.get(piece).map_or(count, |s| count.min(s.load(Relaxed) as usize));
        let piece = ((host - self.at) / PIECE) as usize;
        // One that begins in this piece, or the last one before it.
        let (mut from, mut to) = (start(piece), start(piece + 1));
        while from < to {
            let middle = usize::midpoint(from, to);
            if self.records.get(middle)?.entry.load(Relaxed) <= host { from = middle + 1 } else { to = middle }
        }
        let found = Found { chunk: self, record: self.records.get(from.checked_sub(1)?)? };
        (host - found.entry() < found.len()).then_some(found)
    }
}

impl Index {
    pub fn new(regions: &Regions) -> Index {
        Index {
            layout: *regions,
            chunks: (0..REGIONS * regions.chunks_each()).map(|_| OnceLock::new()).collect(),
            closings: Default::default(),
            emptied: AtomicU32::new(0),
            #[cfg(feature = "tear")]
            late: Default::default(),
            #[cfg(test)]
            behind: AtomicBool::new(false),
        }
    }

    /// The chunk that holds the host offset, if a block ever was there.
    fn chunk(&self, host: u32) -> Option<&Chunk> {
        self.chunks.get(self.layout.chunk_of(host) as usize)?.get()
    }

    /// The one that will hold `entry`.
    fn made(&self, entry: u32) -> &Chunk {
        let slot = self.layout.chunk_of(entry);
        self.chunks[slot as usize].get_or_init(|| {
            let (size, each) = (self.layout.region_size(), self.layout.chunks_each());
            let at = slot % each * CHUNK;
            Chunk::new(slot / each * size + at, (size - at).min(CHUNK))
        })
    }

    /// Whether the chunk that holds `entry` has room for so many bytes of points. For the vCPU whose chunk it is.
    pub fn has_room(&self, entry: u32, points: usize) -> bool {
        let chunk = self.made(entry);
        chunk.words() + points.div_ceil(8) <= chunk.points.capacity()
    }

    /// Writes the record of a block behind the others of its chunk: where it begins comes after theirs. There is room for its points.
    /// Nobody sees it, and the next call writes over it, unless [`Index::count_in`] comes first. For the vCPU whose chunk it is, without
    /// a lock.
    pub fn prepare(&self, new: &New<'_>) {
        let chunk = self.made(new.entry);
        let count = chunk.count.load(Relaxed);
        let piece = |entry: u32| (entry - chunk.at) / PIECE;
        let from = match chunk.last() {
            Some(last) => piece(last.entry.load(Relaxed)) + 1,
            None => {
                // From before the region was emptied.
                chunk.starts.iter().for_each(|s| s.store(NONE, Relaxed));
                0
            }
        };
        for start in chunk.starts.iter().take(piece(new.entry) as usize + 1).skip(from as usize) {
            start.store(count, Relaxed);
        }
        let words = chunk.words();
        debug_assert!(words + new.points.len().div_ceil(8) <= chunk.points.capacity());
        for (i, bytes) in new.points.chunks(8).enumerate() {
            let mut word = [0; 8];
            word[..bytes.len()].copy_from_slice(bytes);
            chunk.points.make(words + i).store(u64::from_le_bytes(word), Relaxed);
        }
        let record = chunk.records.make(count as usize);
        record.pc.store(new.key.pc, Relaxed);
        record.place.store(new.key.place, Relaxed);
        record.entry.store(new.entry, Relaxed);
        record.len.store(new.len, Relaxed);
        record.points_at.store(words as u32, Relaxed);
        record.points.store(new.points.len() as u32, Relaxed);
        record.page.store(new.page.map_or(0, |p| p.0), Relaxed);
        record.alive.store(true, Relaxed);
    }

    /// The block that was prepared last in the chunk that holds `entry` is `id` from now on. With the cache's lock held, like whatever else
    /// changes what others see.
    pub fn count_in(&self, entry: u32, id: BlockId) {
        let chunk = self.chunk(entry).expect("a block was prepared there");
        let count = chunk.count.load(Relaxed);
        chunk.records.make(count as usize).id.store(id.0, Relaxed);
        chunk.count.store(count + 1, Release);
    }

    /// The block is found no more. Before anybody is told so, and before its page loses a mark.
    pub fn bury(&self, chunk: usize, i: usize) {
        #[cfg(feature = "tear")]
        if let Some(late) = &mut *self.late.lock().expect("one thread") {
            late.push((chunk, i));
            return;
        }
        if let Some(record) = self.chunks[chunk].get().and_then(|c| c.records.get(i)) {
            record.alive.store(false, Relaxed);
        }
    }

    #[cfg(feature = "tear")]
    pub fn bury_late(&self, late: bool) {
        let kept = std::mem::replace(&mut *self.late.lock().expect("one thread"), late.then(Vec::new));
        kept.into_iter().flatten().for_each(|(chunk, i)| self.bury(chunk, i));
    }

    pub fn emptied(&self) {
        self.emptied.fetch_add(1, Relaxed);
    }

    /// How many regions were emptied since the last call.
    pub fn take_emptied(&self) -> u32 {
        if self.emptied.load(Relaxed) == 0 { 0 } else { self.emptied.swap(0, Relaxed) }
    }

    /// Empties a chunk that no vCPU is in or gets to.
    pub fn clear(&self, chunk: usize) {
        if let Some(chunk) = self.chunks[chunk].get() {
            chunk.count.store(0, Relaxed);
        }
    }

    /// Another number once a region is closed: no block is published there any more, until it is emptied. A vCPU that is inside and finds the
    /// number from when it got a chunk may write there. Whoever closes a region and then waits for the vCPUs to have been outside has
    /// waited for that too.
    pub fn closings(&self, region: u32) -> u32 {
        // After the fence in `Grace::enter`, as `stop` is.
        self.closings[region as usize].load(Relaxed)
    }

    /// With the cache's lock held.
    pub fn close(&self, region: u32) {
        self.closings[region as usize].fetch_add(1, Relaxed);
    }

    /// Block `i` of a chunk.
    pub fn get(&self, chunk: usize, i: usize) -> Option<Found<'_>> {
        let chunk = self.chunks[chunk].get().filter(|c| i < c.count.load(Acquire) as usize)?;
        Some(Found { chunk, record: chunk.records.get(i)? })
    }

    /// The record of a block, as long as its region isn't emptied.
    pub fn of(&self, block: Block) -> Option<Found<'_>> {
        self.at_host(block.entry).filter(|b| b.id() == block.id && b.entry() == block.entry)
    }

    /// The block whose code holds the host offset. `None` also for one that the caller doesn't see yet.
    pub fn at_host(&self, host: u32) -> Option<Found<'_>> {
        #[cfg(test)]
        if self.behind.swap(false, Relaxed) {
            return None;
        }
        self.chunk(host)?.at_host(host)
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
        New { key: Packed { pc: n.into(), place: 1 << 24 }, entry, len, page: Some(PageId(n + 1)), points: &[] }
    }

    impl Index {
        fn add(&self, n: u32, new: &New<'_>) {
            self.prepare(new);
            self.count_in(new.entry, BlockId(n));
        }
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
                // One that isn't published after all, and leaves nothing.
                index.prepare(&New { points: &[1; 40], ..new(n + 1000, at, len + 700) });
                index.add(n, &new(n, at, len));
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
            index.add(n as u32, &New { points: &bytes, ..new(n as u32, n as u32 * 320, 320) });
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
        // As many bytes as there are of code, in whole segments.
        const ROOM: usize = SIZE as usize;
        assert!(ROOM.is_multiple_of(8 * SEGMENT));
        assert!(index.has_room(0, ROOM) && !index.has_room(0, ROOM + 1));
        index.add(0, &New { points: &[0; 17], ..new(0, 0, 16) });
        assert!(index.has_room(16, ROOM - 24) && !index.has_room(16, ROOM - 23));
        assert!(index.has_room(SIZE, ROOM), "another chunk");
        index.clear(0);
        assert!(index.has_room(0, ROOM));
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
                            let count = index.chunks[0].get().map_or(0, |c| c.count.load(Relaxed));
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
                    index.add(n, &New { points: &bytes(n), ..new(n, i * 16, 16) });
                }
                stop.wait();
                index.clear(0);
            }
        });
    }

    /// Chunks of one region and of the next, the last one of a region a short one, filled in turns.
    #[test]
    fn chunks_have_blocks_of_their_own() {
        // A region of a chunk and a quarter.
        let index = Index::new(&Regions::new(20 << 16).expect("room"));
        let size = index.layout.region_size();
        assert_eq!((size, index.chunks.len()), (CHUNK + CHUNK / 4, 32));
        let chunks = [0, CHUNK, size, size + CHUNK];
        for i in 0..40 {
            for (c, at) in (0..).zip(chunks) {
                index.add(i * 4 + c, &new(i * 4 + c, at + i * 400, 390));
            }
        }
        for i in 0..40 {
            for (c, at) in (0..).zip(chunks) {
                let of = |host: u32| index.at_host(at + i * 400 + host).map(|b| (b.id().0, b.key().pc));
                assert_eq!([0, 389, 390].map(of), [Some((i * 4 + c, u64::from(i * 4 + c))), Some((i * 4 + c, u64::from(i * 4 + c))), None]);
            }
        }
        index.clear(1);
        assert!(index.at_host(CHUNK).is_none() && index.at_host(0).is_some() && index.at_host(size).is_some());
    }

    #[test]
    fn a_key_comes_back_as_it_was() {
        let key = Key { pc: 0xffff_8000_1234_5678, frame: 0xf_ffff_ffff_f000, mode: emu_x86cpu::CodeMode(0xab_cdef) };
        let index = index();
        index.add(5, &New { key: pack(&key).expect("a key"), ..new(5, 0, 16) });
        assert_eq!(index.at_host(3).map(|b| b.key()), Some(key));
    }

    /// Beside [`crate::Cache::removals`]' and the marks' own tests: who hears that something was removed sees that it was this block.
    #[test]
    fn a_buried_block_is_dead_for_who_was_told() {
        let index = index();
        (0..256).for_each(|i| index.add(i, &new(i, i * 16, 16)));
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
                (0..256).for_each(|i| index.add(i, &new(i, i * 16, 16)));
                told.fetch_add(256, Release);
            }
        });
    }
}
