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

use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64, fence};

use crate::BlockId;

const SLOTS: usize = 5;
/// Buckets a segment, 128 KiB.
const SEGMENT: usize = 1024;
/// Blocks a bucket, on average, before the table grows.
const LOAD: usize = 3;

/// A key as the table compares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packed {
    pub pc: u64,
    pub place: u64,
}

impl Packed {
    /// Neighboring addresses in few pages have to spread over all buckets, by the low bits.
    pub fn hash(self) -> u64 {
        let h = (self.pc ^ self.place.rotate_left(29)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let h = (h ^ h >> 32 ^ self.place).wrapping_mul(0xd6e8_feb8_6659_fd93);
        h ^ h >> 32
    }
}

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
struct Store(Box<[OnceLock<Box<[Bucket]>>]>);

impl Store {
    fn new(buckets: usize) -> Store {
        Store((0..buckets.div_ceil(SEGMENT)).map(|_| OnceLock::new()).collect())
    }

    fn capacity(&self) -> usize {
        self.0.len() * SEGMENT
    }

    fn make(&self, i: usize) -> &Bucket {
        &self.0[i / SEGMENT].get_or_init(|| (0..SEGMENT).map(|_| Bucket::default()).collect())[i % SEGMENT]
    }

    /// `None` for one nobody made: a reader's stale number at worst.
    fn get(&self, i: usize) -> Option<&Bucket> {
        self.0.get(i / SEGMENT)?.get().map(|s| &s[i % SEGMENT])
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

/// A block, by its offset in this cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub id: BlockId,
    pub entry: u32,
}

type Entry = (Packed, Placed);

fn pack(b: Placed) -> u64 {
    u64::from(b.id.0) << 32 | u64::from(b.entry) | 1
}

fn unpack(v: u64) -> Placed {
    Placed { id: BlockId((v >> 32) as u32), entry: v as u32 & !1 }
}

impl Slot {
    fn fill(&self, key: Packed, block: Placed) {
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
    /// Stops at the block. Which slot it is in can't be predicted, but it is most often one of the first two, and to look at the others
    /// is to wait for the bucket's second line.
    fn find(&self, key: Packed) -> Option<Placed> {
        let holds = |s: &&Slot| s.pc.load(Relaxed) == key.pc && s.place.load(Relaxed) == key.place && s.block.load(Relaxed) & 1 == 1;
        self.slots.iter().find(holds).map(|s| unpack(s.block.load(Relaxed)))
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

    /// Runs `f`, which changes one slot of this home bucket, under a new version. The spill buckets stay.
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
        let table = Table { home: Store::new(blocks / LOAD + 1), spill: Store::new(blocks), buckets: AtomicU32::new(SEGMENT as u32) };
        table.home.make(0);
        table
    }

    /// The bucket for `hash` when there are `buckets`.
    fn index(hash: u64, buckets: u32) -> usize {
        let all = buckets.next_power_of_two();
        let i = hash as u32 & (all - 1);
        (if i < buckets { i } else { i - all / 2 }) as usize
    }

    pub fn find(&self, key: Packed) -> Option<Placed> {
        self.find_with(key, |_| ())
    }

    /// `at` is what a test does in the middle of it: 0 before a bucket is read, 1 between it and its spill buckets.
    #[inline(always)]
    fn find_with(&self, key: Packed, mut at: impl FnMut(u8)) -> Option<Placed> {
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
    pub fn insert(&self, w: &mut Writer, key: Packed, block: Placed) {
        let buckets = self.buckets.load(Relaxed);
        let i = Self::index(key.hash(), buckets);
        let home = self.home.make(i);
        // Only a full bucket has spill buckets.
        match home.slots.iter().find(|s| s.block.load(Relaxed) & 1 == 0) {
            Some(empty) => home.edit(|| empty.fill(key, block)),
            None => self.change(w, i, |all| all.push((key, block))),
        }
        w.blocks += 1;
        if w.blocks > buckets as usize * LOAD && (buckets as usize) < self.home.capacity() {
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

    /// Has the CPU fetch these keys' buckets, which are to be changed next: all at once, where each change would wait for its own.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn key(n: u64) -> Packed {
        // Neighbors in a page, and the same offsets in many.
        Packed { pc: 0x7f00_0000_0000 + (n % 700) * 4096 + n / 700 * 16, place: (n % 700) << 24 | 0x46 }
    }

    fn block(n: u32) -> Placed {
        Placed { id: BlockId(n), entry: n * 16 }
    }

    /// Runs `change` once in a lookup, between its look at the bucket and at the bucket's version.
    fn find_while(t: &Table, key: Packed, change: impl FnOnce()) -> Option<Placed> {
        let mut change = Some(change);
        let found = t.find_with(key, |step| {
            if step == 1
                && let Some(change) = change.take()
            {
                change();
            }
        });
        assert!(change.is_none(), "it never looked");
        found
    }

    /// What it read may be a mix of the old and the new then: another key's block with this key.
    #[test]
    fn a_lookup_starts_over_when_its_bucket_changes() {
        let (t, mut w) = (Table::new(1000), Writer::default());
        let here: Vec<u64> = keys(5, 5).take(SLOTS).collect();
        for (i, &n) in here[1..].iter().enumerate() {
            t.insert(&mut w, key(n), block(i as u32));
        }
        // The last slot is empty, and then it isn't.
        assert_eq!(find_while(&t, key(here[0]), || t.insert(&mut w, key(here[0]), block(50))), Some(block(50)));
        assert_eq!(find_while(&t, key(here[0]), || t.remove(&mut w, key(here[0]), BlockId(50))), None);
        assert_eq!(w.spilled, 0);
        // The same where a spill bucket has a part in it.
        t.insert(&mut w, key(here[0]), block(51));
        let more = keys(5, 5).nth(SLOTS).expect("endless");
        assert_eq!(find_while(&t, key(more), || t.insert(&mut w, key(more), block(52))), Some(block(52)));
        assert_eq!(find_while(&t, key(here[0]), || t.remove(&mut w, key(here[0]), BlockId(51))), None);
        assert_eq!((w.spilled, w.free.len()), (1, 1));
        // The block from the spill bucket has the empty slot now, and nothing was lost.
        assert!(t.home.make(5).next().is_none());
        assert_eq!(t.find(key(more)), Some(block(52)));
        assert!((1..SLOTS).all(|i| t.find(key(here[i])) == Some(block(i as u32 - 1))));
    }

    #[test]
    fn a_touch_changes_nothing_and_takes_any_key() {
        let (t, mut w) = (Table::new(1000), Writer::default());
        t.touch((0..100).map(key));
        t.insert(&mut w, key(1), block(1));
        t.touch((0..100).map(key));
        assert_eq!((t.find(key(1)), t.find(key(2)), w.blocks), (Some(block(1)), None, 1));
    }

    #[test]
    fn it_holds_what_a_map_holds() {
        let (t, mut w, mut map) = (Table::new(100_000), Writer::default(), HashMap::new());
        let mut x = 1u64;
        for step in 0..200_000u32 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            // Grows to about 20,000, and shrinks to about 2,000.
            let n = (x >> 33) % if step % 100_000 < 60_000 { 22_000 } else { 3000 };
            if let Some(b) = map.remove(&n) {
                t.remove(&mut w, key(n), BlockId(b));
            } else {
                t.insert(&mut w, key(n), block(step));
                map.insert(n, step);
            }
            assert_eq!(t.find(key(n)), map.get(&n).map(|&b| block(b)));
        }
        for n in 0..22_000 {
            assert_eq!(t.find(key(n)), map.get(&n).map(|&b| block(b)), "{n}");
        }
        assert_eq!(w.blocks, map.len());
        assert!(t.buckets.load(Relaxed) > 2 * SEGMENT as u32, "it grew");
    }

    #[test]
    fn a_block_is_removed_only_by_its_number() {
        let (t, mut w) = (Table::new(1000), Writer::default());
        t.insert(&mut w, key(1), block(7));
        t.remove(&mut w, key(1), BlockId(8));
        assert_eq!((t.find(key(1)), w.blocks), (Some(block(7)), 1));
    }

    /// One address in several processes, or in several modes.
    #[test]
    fn blocks_at_one_address_in_one_bucket_are_told_apart_by_their_place() {
        let (t, mut w) = (Table::new(1000), Writer::default());
        let of = |place: u64| Packed { pc: 0x7f00_0000_0000, place };
        let same: Vec<_> = (0..).map(of).filter(|k| Table::index(k.hash(), SEGMENT as u32) == 5).take(SLOTS + 2).collect();
        for (i, key) in same[1..].iter().enumerate() {
            t.insert(&mut w, *key, block(i as u32));
        }
        assert_eq!(w.spilled, 1);
        assert_eq!(t.find(same[0]), None);
        for (i, key) in same[1..].iter().enumerate() {
            assert_eq!(t.find(*key), Some(block(i as u32)));
        }
    }

    /// Keys that belong to bucket `now` among 1024, and to `then` among 1025.
    fn keys(now: usize, then: usize) -> impl Iterator<Item = u64> {
        (0..).filter(move |&n| Table::index(key(n).hash(), 1024) == now && Table::index(key(n).hash(), 1025) == then)
    }

    #[test]
    fn a_block_that_moves_to_a_new_bucket_during_a_lookup_is_found() {
        let (t, mut w) = (Table::new(100_000), Writer::default());
        let moves = keys(0, 1024).next().expect("endless");
        t.insert(&mut w, key(moves), block(1));
        let mut others = keys(5, 5);
        for n in others.by_ref().take(SEGMENT * LOAD - 1) {
            t.insert(&mut w, key(n), block(2));
        }
        let mut last = others.next();
        let found = t.find_with(key(moves), |step| {
            if step == 0
                && let Some(n) = last.take()
            {
                t.insert(&mut w, key(n), block(3));
                assert_eq!(t.buckets.load(Relaxed), 1025);
            }
        });
        assert_eq!(found, Some(block(1)));
    }

    #[test]
    fn a_block_whose_spill_bucket_is_taken_during_a_lookup_is_found() {
        let (t, mut w) = (Table::new(100_000), Writer::default());
        let (here, there): (Vec<u64>, Vec<u64>) = (keys(5, 5).take(SLOTS + 1).collect(), keys(6, 6).take(SLOTS + 1).collect());
        for (i, &n) in here.iter().enumerate() {
            t.insert(&mut w, key(n), block(i as u32));
        }
        let mut before = true;
        let found = t.find_with(key(here[SLOTS]), |step| {
            if step == 1 && std::mem::take(&mut before) {
                // The last block takes the place of the first, and its spill bucket goes to another bucket.
                t.remove(&mut w, key(here[0]), BlockId(0));
                there.iter().for_each(|&n| t.insert(&mut w, key(n), block(100)));
                assert_eq!(w.spilled, 1);
            }
        });
        assert_eq!(found, Some(block(SLOTS as u32)));
    }

    /// Readers never miss a block that stays, or get one that belongs to another key, while the table grows and
    /// spill buckets change hands.
    #[test]
    fn readers_and_a_writer_at_once() {
        let (t, mut w) = (Table::new(400_000), Writer::default());
        const STAY: u64 = 3000;
        for n in 0..STAY {
            t.insert(&mut w, key(n), block(n as u32));
        }
        let over = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            for r in 0..3 {
                let (t, over) = (&t, &over);
                s.spawn(move || {
                    let mut n = r;
                    while !over.load(Relaxed) {
                        n = (n + 7) % 60_000;
                        let got = t.find(key(n));
                        assert!(got == Some(block(n as u32)) || n >= STAY && got.is_none(), "{n}: {got:?}");
                    }
                });
            }
            for _ in 0..3 {
                for n in STAY..60_000 {
                    t.insert(&mut w, key(n), block(n as u32));
                }
                for n in STAY..60_000 {
                    t.remove(&mut w, key(n), BlockId(n as u32));
                }
            }
            over.store(true, Relaxed);
        });
    }

    /// Blocks that come and go in place, in buckets that readers look in all the time, with the keys changing slots.
    #[test]
    fn changes_in_place_under_readers() {
        let (t, mut w) = (Table::new(1000), Writer::default());
        const EVER: u32 = 1 << 10;
        // One that stays and seven others for each of 16 buckets, of which at most four are there.
        let of: Vec<Vec<u64>> = (0..16).map(|b| keys(b + 1, b + 1).take(8).collect()).collect();
        let ids: Vec<(usize, usize, Packed)> =
            (0..16).flat_map(|b| (0..8).map(move |i| (b, i))).map(|(b, i)| (b, i, key(of[b][i]))).collect();
        let id = |b: usize, i: usize, turn: u32| BlockId((turn % (1 << 20)) * EVER + (b * 8 + i) as u32);
        let new = |b, i, turn| Placed { id: id(b, i, turn), entry: (id(b, i, turn).0 ^ 0x5a5a) << 4 };
        for (b, of) in of.iter().enumerate() {
            t.insert(&mut w, key(of[0]), new(b, 0, 0));
        }
        let over = std::sync::atomic::AtomicBool::new(false);
        let bad = std::sync::Mutex::new(std::collections::BTreeMap::<&str, u64>::new());
        let looks = AtomicU64::new(0);
        std::thread::scope(|s| {
            for r in 0..3usize {
                let (t, over, ids, bad, looks) = (&t, &over, &ids, &bad, &looks);
                s.spawn(move || {
                    let (mut n, mut at) = (0u64, r * 41);
                    while !over.load(Relaxed) {
                        at = (at + 1) % ids.len();
                        n += 1;
                        let (b, i, key) = ids[at];
                        let wrong = match t.find(key) {
                            None if i == 0 => "a block that stays was missed",
                            Some(f) if f.id.0 % EVER != (b * 8 + i) as u32 => "another key's block",
                            Some(f) if f.entry != (f.id.0 ^ 0x5a5a) << 4 => "half a block",
                            _ => continue,
                        };
                        *bad.lock().expect("no panic").entry(wrong).or_default() += 1;
                    }
                    looks.fetch_add(n, Relaxed);
                });
            }
            let mut there = [[None::<u32>; 8]; 16];
            let mut x = 1u64;
            let begin = std::time::Instant::now();
            let mut turn = 0;
            while turn % 1024 != 0 || begin.elapsed().as_millis() < 1500 {
                turn += 1;
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let (b, i) = ((x >> 40) as usize % 16, 1 + (x >> 50) as usize % 7);
                if let Some(was) = there[b][i].take() {
                    t.remove(&mut w, key(of[b][i]), id(b, i, was));
                } else if there[b].iter().flatten().count() < 4 {
                    t.insert(&mut w, key(of[b][i]), new(b, i, turn));
                    there[b][i] = Some(turn);
                }
            }
            over.store(true, Relaxed);
        });
        let bad = bad.into_inner().expect("no panic");
        assert!(looks.load(Relaxed) > 10_000 && w.spilled == 0);
        assert!(bad.is_empty(), "{bad:?}");
    }
}
