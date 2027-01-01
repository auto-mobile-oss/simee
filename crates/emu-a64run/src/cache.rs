//! The code cache all of a machine's vCPUs share (#6235): the memory, which blocks are in it and
//! what they link to, and when a region of it may be written again.
//!
//! **Where blocks go.** The cache is `REGIONS` regions, handed out in a ring. A vCPU takes a chunk
//! of the region being filled and puts blocks in it one after another, with no lock; it takes the
//! books' lock to add a block to the index. When every region but the last has been handed out
//! the oldest is evicted whole: its blocks leave the index, the branches that lead into it from
//! other regions are put back as they were made (they leave for Rust again), and the region waits
//! until no vCPU that could be running its code is left.
//!
//! **Who could be.** A vCPU that holds something of the cache (an entry it found, a chunk) pins the
//! eviction count it saw, and lets go before the interpreter runs. An eviction raises the count,
//! and the region is free when every pin is gone or newer. A vCPU looks at the count when it pins,
//! and empties its jump cache and lookups if it has changed.
//!
//! **New code.** A block is complete (stored, its data cache cleaned, its instruction cache
//! invalidated) before the index has it. A thread that runs code another thread wrote must then
//! execute `ISB` (Arm ARM B2.2.5), so a vCPU does before it enters translated code if a block was
//! published since its last `ISB`, and a link to a block is made only when every vCPU that is in
//! translated code has done that since the block was published.
//!
//! **Old code.** A guest that changes code runs `IC` for it. The call that hears of that for a page
//! takes the page's blocks out of the index and counts `drops`; a block that was made from bytes read
//! before a drop is refused when it is added. So what is in the index after a vCPU has heard is
//! from the new bytes, and what it still holds from before is only what the guest's own rules allow
//! it to run until it is told.

use std::collections::HashMap;
use std::hash::{BuildHasher, BuildHasherDefault, Hasher};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use emu_a64gen::{Gate, Mode};

use crate::Error;
use crate::code::Code;
use crate::table::{Packed, Table, Value};

/// How the cache is divided, in words. A branch reaches 128 MiB either way, which is how large
/// the cache may be.
#[derive(Clone, Copy)]
pub(crate) struct Geometry {
    /// What is evicted at once.
    pub region: usize,
    /// What a vCPU fills without asking.
    pub chunk: usize,
    /// A chunk smaller than this is not worth handing out: a block takes a thousand words at most.
    pub least: usize,
}

impl Geometry {
    pub(crate) const DEFAULT: Geometry = Geometry { region: 1 << 20, chunk: 1 << 16, least: 1 << 12 };
}
/// The cache's size in MiB: what `EMU_ARM_CACHE_MB` may say, and the default.
pub(crate) const MEGABYTES: std::ops::RangeInclusive<usize> = 16..=120;
pub(crate) const DEFAULT_MEGABYTES: usize = 64;
/// Pages that have blocks, at most: a page's number in `Books::infos` has this many bits, and a
/// generation above them, so that an entry read before its page's number was given to another page
/// is told from one after.
const PAGE_BITS: u32 = 18;
const PAGE_MASK: u32 = (1 << PAGE_BITS) - 1;
/// The bits of a `checked` word that say the `IC IALLU` count; above them, the page number's generation.
const ALL_BITS: u32 = 48;
/// A block is about this many bytes, for sizing what is kept by block.
const BLOCK_BYTES: usize = 256;

/// A cheap hash for keys made of addresses, which the guest doesn't choose a way to collide
/// (`std`'s is built to resist that, and was the largest cost of finding a block).
#[derive(Default)]
pub(crate) struct Quick(u64);

impl Hasher for Quick {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn finish(&self) -> u64 {
        // The multiplication leaves its entropy high, and the table indexes by the low bits.
        self.0 ^ (self.0 >> 32)
    }
}

pub(crate) type Quickly = BuildHasherDefault<Quick>;

/// What a mode adds to a key: its view, and whether accesses are translated and SP is checked. Not
/// the host's features: they are the same for every translator of a process.
pub(crate) fn mode_bits(mode: &Mode) -> u64 {
    u64::from(mode.view & 3) | u64::from(mode.memory) << 2 | u64::from(mode.check_sp) << 3
}

/// What a block is made for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Key {
    pub pc: u64,
    /// The physical page `pc` translates to.
    pub page: u64,
    pub mode: Mode,
}

impl Key {
    pub(crate) fn packed(&self) -> Packed {
        Packed { pc: self.pc, place: self.page | mode_bits(&self.mode) }
    }
}

/// A block that is in the cache: where, and the number it was published with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub at: usize,
    pub seq: u64,
}

/// What the index has of a key. `at` is 0 where the first instruction isn't translated.
#[derive(Clone, Copy)]
struct Entry {
    /// The word the block is at (below `REGION_SHIFT`), 0 for none, and the region it is counted in.
    place: u32,
    /// Which of `Books::infos` is its page's.
    page: u32,
    seq: u64,
}

/// The word of a block is below this: a branch reaches 128 MiB, 2^25 words.
const REGION_SHIFT: u32 = 25;

impl Entry {
    fn value(self) -> Value {
        Value { a: u64::from(self.place) | u64::from(self.page) << 32, b: self.seq }
    }

    fn of(v: Value) -> Entry {
        Entry { place: v.a as u32, page: (v.a >> 32) as u32, seq: v.b }
    }

    fn new(at: Option<usize>, region: usize, page: u32, seq: u64) -> Entry {
        Entry { place: at.unwrap_or(0) as u32 | (region as u32) << REGION_SHIFT, page, seq }
    }

    fn region(self) -> usize {
        (self.place >> REGION_SHIFT) as usize
    }

    /// Its page's number in `Books::infos`.
    fn id(self) -> usize {
        (self.page & PAGE_MASK) as usize
    }

    /// What `checked[id]` says while the entry's page is known to be as it was at `all`.
    fn known(self, all: u64) -> u64 {
        u64::from(self.page >> PAGE_BITS) << ALL_BITS | all
    }

    fn found(self) -> Option<Found> {
        let at = self.place & ((1 << REGION_SHIFT) - 1);
        (at != 0).then_some(Found { at: at as usize, seq: self.seq })
    }
}

/// What the index knows of a page of guest memory that it has blocks of.
struct PageInfo {
    page: u64,
    keys: Vec<Packed>,
    /// What the page held when its first block was made.
    hash: u128,
    /// Counts the times the number was given to a page.
    generation: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Fresh,
    Filling,
    Full,
    /// Its blocks are out of the index; free when no pin is older than this count.
    Draining(u64),
}

struct Region {
    state: State,
    /// Where the first chunk starts, where the next does, and where the region ends, in words.
    start: usize,
    next: usize,
    end: usize,
    /// What was put in the index while it was filling.
    keys: Vec<Packed>,
    /// The branches in other regions that lead to blocks here.
    incoming: Vec<(u32, u32)>,
    /// Counts the times the region was written again.
    generation: u32,
    /// How long `keys` was when it was last cleaned.
    clean: usize,
}

struct Books {
    /// The physical pages `index` has something of, and the number of each's `infos`.
    pages: HashMap<u64, u32, Quickly>,
    infos: Vec<PageInfo>,
    /// Numbers of `infos` that are free.
    spare: Vec<u32>,
    regions: Vec<Region>,
    filling: usize,
    /// The branches that lead into another region: where, and the word they had.
    linked: HashMap<u32, (u32, u32), Quickly>,
    cpus: Vec<Arc<Cpu>>,
}

/// A vCPU, as far as the cache needs to know it.
pub(crate) struct Cpu {
    /// The eviction count the vCPU holds the cache at, or 0.
    pub(crate) pinned: AtomicU64,
    /// While it is in translated code: the number of the last block it is certain to have
    /// synchronized for. `u64::MAX` while it isn't.
    pub(crate) running: AtomicU64,
}

/// What a vCPU fills with blocks, until it is full or the region is evicted.
#[derive(Clone, Copy)]
pub(crate) struct Chunk {
    pub next: usize,
    pub end: usize,
    /// The eviction count when it was handed out: a chunk is good for no longer than the vCPU holds
    /// the cache at it.
    pub epoch: u64,
}

/// Why a block was not added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Code changed since its bytes were read.
    Dropped,
    /// The chunk's region was evicted.
    Evicted,
    /// The index has no room.
    Full,
    /// The page has no blocks known to be of what it holds: the bytes must be read with the page, and hashed.
    NeedsHash,
}

/// What [`Cache::publish`] did.
pub(crate) enum Published {
    /// The block is in the index now.
    Added(Option<Found>),
    /// Another vCPU's was there first.
    Had(Option<Found>),
}

/// What [`Cache::lookup`] found.
pub(crate) enum Lookup {
    Miss,
    /// The block, or the first instruction's not being translated.
    Hit(Option<Found>),
    /// A block, but `IC IALLU` has been run since its page was last known to be as it was: see
    /// [`Cache::verify`]. The number is what to say there.
    Stale(u64),
}

/// What [`Cache::verify`] found.
pub(crate) enum Verified {
    Yes(Option<Found>),
    /// The page is not what it was: its blocks are gone.
    Changed,
    /// Code changed since the page was read: look again.
    Again,
}

/// What [`Cache::link`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Linked {
    Made,
    /// A vCPU in translated code hasn't synchronized for the target yet.
    Later,
    /// The target or the branch isn't what it was: evicted, dropped or linked by another.
    Not,
}

pub(crate) struct Cache {
    pub(crate) geometry: Geometry,
    pub(crate) code: Code,
    pub(crate) gate: Gate,
    books: RwLock<Books>,
    /// The index, which is read without the lock and changed with it.
    table: Table,
    /// For each of `Books::infos`, the `IC IALLU` count when its page was last known to hold what it did.
    checked: Box<[AtomicU64]>,
    /// More than one vCPU has registered: the protocols between vCPUs are needed. They cost a store and a
    /// load ordered after it at each way into translated code, which one vCPU alone doesn't pay.
    shared: std::sync::atomic::AtomicBool,
    /// Counts evictions.
    epoch: AtomicU64,
    /// Counts what makes a block made from bytes read earlier wrong.
    drops: AtomicU64,
    /// Counts `IC IALLU`s.
    all: AtomicU64,
    /// The number of the last block added.
    published: AtomicU64,
    evictions: AtomicU64,
    /// What it cost and did, for the report: nanoseconds the write lock was held by evictions and
    /// by links, branches put back, and links by where the target is (as old as the branch, a
    /// region that goes after the branch's, or one that goes before it).
    held_evicting: AtomicU64,
    held_linking: AtomicU64,
    restored: AtomicU64,
    linked_same: AtomicU64,
    linked_newer: AtomicU64,
    linked_older: AtomicU64,
}

impl Cache {
    pub(crate) fn new() -> Result<Arc<Cache>, Error> {
        let asked = std::env::var("EMU_ARM_CACHE_MB").ok();
        let megabytes = match asked.as_deref().map(str::parse::<usize>) {
            None => DEFAULT_MEGABYTES,
            Some(Ok(n)) if MEGABYTES.contains(&n) => n,
            Some(other) => {
                let n = other.map_or(DEFAULT_MEGABYTES, |n| n.clamp(*MEGABYTES.start(), *MEGABYTES.end()));
                eprintln!(
                    "emu: EMU_ARM_CACHE_MB={:?} is not from {} to {}: using {n}",
                    asked.unwrap_or_default(),
                    MEGABYTES.start(),
                    MEGABYTES.end()
                );
                n
            }
        };
        Cache::of((megabytes << 18) / Geometry::DEFAULT.region, Geometry::DEFAULT)
    }

    /// A cache of `regions` regions.
    pub(crate) fn of(regions: usize, geometry: Geometry) -> Result<Arc<Cache>, Error> {
        // Slots for the blocks it can hold, a third again.
        let entries = regions * geometry.region * 4 / BLOCK_BYTES;
        Cache::with_table(regions, geometry, (entries * 4 / 3).next_power_of_two().trailing_zeros().max(10))
    }

    /// A cache of `regions` regions, its index of `1 << table_bits` slots.
    pub(crate) fn with_table(regions: usize, geometry: Geometry, table_bits: u32) -> Result<Arc<Cache>, Error> {
        assert!(regions >= 4 && geometry.chunk <= geometry.region && geometry.least <= geometry.chunk);
        let region_words = geometry.region;
        let code = Code::new(regions * region_words * 4)?;
        let gate = emu_a64gen::gate();
        // SAFETY: nothing else has the cache yet.
        unsafe { code.put(0, &gate.code) };
        let first = gate.code.len().next_multiple_of(16);
        let regions = (0..regions)
            .map(|r| Region {
                state: if r == 0 { State::Filling } else { State::Fresh },
                start: if r == 0 { first } else { r * region_words },
                next: if r == 0 { first } else { r * region_words },
                end: (r + 1) * region_words,
                keys: Vec::new(),
                incoming: Vec::new(),
                generation: 0,
                clean: 0,
            })
            .collect();
        let books = Books {
            pages: HashMap::default(),
            infos: Vec::new(),
            spare: Vec::new(),
            regions,
            filling: 0,
            linked: HashMap::default(),
            cpus: Vec::new(),
        };
        Ok(Arc::new(Cache {
            geometry,
            code,
            gate,
            books: RwLock::new(books),
            table: Table::new(table_bits),
            // SAFETY: atomics, for which zero is a value; the system gives the memory as it is touched.
            checked: unsafe { Box::<[AtomicU64]>::new_zeroed_slice(1 << PAGE_BITS).assume_init() },
            shared: std::sync::atomic::AtomicBool::new(false),
            epoch: AtomicU64::new(1),
            drops: AtomicU64::new(1),
            all: AtomicU64::new(1),
            published: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
            held_evicting: AtomicU64::new(0),
            held_linking: AtomicU64::new(0),
            restored: AtomicU64::new(0),
            linked_same: AtomicU64::new(0),
            linked_newer: AtomicU64::new(0),
            linked_older: AtomicU64::new(0),
        }))
    }

    fn region_of(&self, word: usize) -> usize {
        word / self.geometry.region
    }

    fn read(&self) -> RwLockReadGuard<'_, Books> {
        self.books.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Books> {
        self.books.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn register(&self) -> Arc<Cpu> {
        let cpu = Arc::new(Cpu { pinned: AtomicU64::new(0), running: AtomicU64::new(u64::MAX) });
        let mut b = self.write();
        b.cpus.push(cpu.clone());
        // Set before the second translator runs: `Translator::sibling` makes them all first.
        self.shared.store(b.cpus.len() > 1, SeqCst);
        cpu
    }

    pub(crate) fn unregister(&self, cpu: &Arc<Cpu>) {
        cpu.pinned.store(0, SeqCst);
        cpu.running.store(u64::MAX, SeqCst);
        self.write().cpus.retain(|c| !Arc::ptr_eq(c, cpu));
    }

    /// How many times a region has been evicted.
    pub(crate) fn evictions(&self) -> u64 {
        self.evictions.load(SeqCst)
    }

    /// What evictions and links cost, in a line.
    pub(crate) fn report(&self) -> String {
        let get = |a: &AtomicU64| a.load(SeqCst);
        format!(
            "cache: evictions={} held evicting {:.2} s, linking {:.2} s; branches put back={}; links into the same region={} an older={} a newer={}",
            get(&self.evictions),
            get(&self.held_evicting) as f64 / 1e9,
            get(&self.held_linking) as f64 / 1e9,
            get(&self.restored),
            get(&self.linked_same),
            get(&self.linked_older),
            get(&self.linked_newer),
        )
    }

    /// Holds the cache at its eviction count until [`Cache::unpin`], and says which.
    pub(crate) fn pin(&self, cpu: &Cpu) -> u64 {
        if !self.shared.load(Relaxed) {
            // Nobody else to wait for this: what an eviction of this vCPU's own does is done by it.
            let epoch = self.epoch.load(Relaxed);
            cpu.pinned.store(epoch, Relaxed);
            return epoch;
        }
        loop {
            let epoch = self.epoch.load(SeqCst);
            cpu.pinned.store(epoch, SeqCst);
            if self.epoch.load(SeqCst) == epoch {
                return epoch;
            }
        }
    }

    pub(crate) fn unpin(&self, cpu: &Cpu) {
        cpu.pinned.store(0, if self.shared.load(Relaxed) { SeqCst } else { Relaxed });
    }

    /// The count that says what makes a block from bytes read now wrong.
    pub(crate) fn drops(&self) -> u64 {
        self.drops.load(SeqCst)
    }

    /// The vCPU is about to run translated code: synchronizes it for every block published so
    /// far, when it hasn't, and says so. `synced` is the last number it did it for.
    pub(crate) fn enter(&self, cpu: &Cpu, synced: &mut u64) {
        if !self.shared.load(Relaxed) {
            // A vCPU synchronizes for what it wrote when it wrote it.
            return;
        }
        loop {
            let published = self.published.load(SeqCst);
            cpu.running.store(published, SeqCst);
            if self.published.load(SeqCst) == published {
                if published != *synced {
                    Code::synchronize();
                    *synced = published;
                }
                return;
            }
        }
    }

    pub(crate) fn leave(&self, cpu: &Cpu) {
        if self.shared.load(Relaxed) {
            cpu.running.store(u64::MAX, SeqCst);
        }
    }

    /// What the index has for `key`.
    pub(crate) fn lookup(&self, key: &Key) -> Lookup {
        let all = self.all.load(SeqCst);
        match self.table.get(key.packed()) {
            None => Lookup::Miss,
            Some(v) => {
                let e = Entry::of(v);
                if self.checked[e.id()].load(SeqCst) == e.known(all) { Lookup::Hit(e.found()) } else { Lookup::Stale(all) }
            }
        }
    }

    /// The page of a stale block holds what it held when its blocks were made, if `hash` is its
    /// hash: its blocks are good. `all` is what [`Lookup::Stale`] said, and `drops` what [`Cache::drops`]
    /// did, before the page was read.
    pub(crate) fn verify(&self, key: &Key, hash: u128, all: u64, drops: u64) -> Verified {
        let mut b = self.write();
        if self.drops.load(SeqCst) != drops {
            return Verified::Again;
        }
        let Some(e) = self.table.peek(key.packed()).map(Entry::of) else { return Verified::Changed };
        if b.infos[e.id()].hash == hash {
            self.checked[e.id()].fetch_max(e.known(all), SeqCst);
            return Verified::Yes(e.found());
        }
        self.remove_page(&mut b, e.id() as u32);
        Verified::Changed
    }

    /// Takes a page's blocks out of the index.
    fn remove_page(&self, b: &mut Books, id: u32) {
        let info = &mut b.infos[id as usize];
        let (page, keys) = (info.page, std::mem::take(&mut info.keys));
        for key in keys {
            self.table.remove(key);
        }
        b.pages.remove(&page);
        b.spare.push(id);
    }

    /// A chunk to put blocks in, or `None` if there is none yet: the oldest region is waiting
    /// for the vCPUs that might run its code.
    pub(crate) fn chunk(&self) -> Option<Chunk> {
        let mut b = self.write();
        loop {
            let r = b.filling;
            let region = &mut b.regions[r];
            if region.end - region.next >= self.geometry.least {
                let start = region.next;
                region.next = (start + self.geometry.chunk).min(region.end);
                return Some(Chunk { next: start, end: region.next, epoch: self.epoch.load(SeqCst) });
            }
            region.state = State::Full;
            let n = (r + 1) % b.regions.len();
            let state = b.regions[n].state;
            match state {
                State::Fresh => {}
                State::Draining(pin) if self.drained(&b, pin) => self.reset(&mut b, n),
                State::Draining(_) => return None,
                State::Full => {
                    self.evict(&mut b, n);
                    return None;
                }
                State::Filling => return None,
            }
            b.filling = n;
            b.regions[n].state = State::Filling;
            // The region after it is the oldest: it goes while this one fills.
            let m = (n + 1) % b.regions.len();
            if m != n && b.regions[m].state == State::Full {
                self.evict(&mut b, m);
            }
        }
    }

    fn drained(&self, b: &Books, epoch: u64) -> bool {
        b.cpus.iter().all(|c| {
            let pinned = c.pinned.load(SeqCst);
            pinned == 0 || pinned >= epoch
        })
    }

    fn reset(&self, b: &mut Books, r: usize) {
        let region = &mut b.regions[r];
        region.state = State::Fresh;
        region.next = region.start;
        region.generation += 1;
    }

    /// Takes region `r`'s blocks out and the links into it, and starts waiting for the vCPUs that
    /// could be in it.
    fn evict(&self, b: &mut Books, r: usize) {
        let began = std::time::Instant::now();
        self.evictions.fetch_add(1, SeqCst);
        let keys = std::mem::take(&mut b.regions[r].keys);
        let mut pages = Vec::new();
        for key in keys {
            if let Some(e) = self.table.peek(key).map(Entry::of)
                && e.region() == r
            {
                self.table.remove(key);
                pages.push(e.id() as u32);
            }
        }
        pages.sort_unstable();
        pages.dedup();
        for id in pages {
            let table = &self.table;
            let info = &mut b.infos[id as usize];
            info.keys.retain(|k| table.peek(*k).is_some());
            if info.keys.is_empty() {
                let page = info.page;
                b.pages.remove(&page);
                b.spare.push(id);
            }
        }
        // Those into it are put back as they were made, unless the region they are in has been written again
        // since (their record says which of its times it was): the branches in a region go with it, and
        // nothing looks at what is left of them.
        let sites = std::mem::take(&mut b.regions[r].incoming);
        let mut restore = Vec::new();
        for (site, generation) in sites {
            if b.linked.get(&site).is_some_and(|&(_, g)| g == generation)
                && b.regions[self.region_of(site as usize)].generation == generation
                && let Some((word, _)) = b.linked.remove(&site)
            {
                restore.push((site as usize, word));
            }
        }
        // SAFETY: each site is a `B` that `link` replaced with a `B`, and is put back.
        unsafe { self.code.patch(&restore) };
        self.restored.fetch_add(restore.len() as u64, SeqCst);
        let epoch = self.epoch.fetch_add(1, SeqCst) + 1;
        b.regions[r].state = State::Draining(epoch);
        self.held_evicting.fetch_add(began.elapsed().as_nanos() as u64, SeqCst);
    }

    /// Whether a block for a page should be made from a read of the whole page, for its hash: the
    /// page has no blocks, or `IC` has been run for it since they were known to be from what it holds.
    /// Otherwise the bytes of the block are enough: nothing has told of a change.
    pub(crate) fn page_needs_hash(&self, page: u64) -> bool {
        let all = self.all.load(SeqCst);
        let b = self.read();
        let Some(&id) = b.pages.get(&page) else { return true };
        let known = u64::from(b.infos[id as usize].generation) << ALL_BITS | all;
        self.checked[id as usize].load(SeqCst) != known
    }

    /// Adds the block made at `at` (a chunk's), or the first instruction's not being translated
    /// (`None`), for `key`. `drops` and `all` are what [`Cache::drops`] and [`Cache::all`] said
    /// before its bytes were read, and `hash` the hash of the page that they were read with, when it
    /// was asked for ([`Cache::page_needs_hash`]).
    ///
    /// A page whose blocks were made from bytes with another hash loses them: the blocks of a page
    /// are all from one content.
    pub(crate) fn publish(&self, key: Key, at: Option<usize>, drops: u64, all: u64, hash: Option<u128>) -> Result<Published, Refused> {
        let mut b = self.write();
        let packed = key.packed();
        if self.drops.load(SeqCst) != drops {
            return Err(Refused::Dropped);
        }
        // What the page has now: its number, and whether a hash is wanted of it.
        let now = self.all.load(SeqCst);
        let page = b.pages.get(&key.page).copied();
        let stale =
            page.is_none_or(|id| self.checked[id as usize].load(SeqCst) != u64::from(b.infos[id as usize].generation) << ALL_BITS | now);
        if stale && hash.is_none() {
            return Err(Refused::NeedsHash);
        }
        if let Some(e) = self.table.peek(packed).map(Entry::of) {
            if hash.is_some_and(|h| b.infos[e.id()].hash != h) {
                // The page is not what that block was made from.
                self.remove_page(&mut b, e.id() as u32);
            } else {
                // Its page holds what these bytes are: known so at `all`, which is as late as the
                // bytes were read.
                if hash.is_some() {
                    self.checked[e.id()].fetch_max(e.known(all), SeqCst);
                }
                return Ok(Published::Had(e.found()));
            }
        }
        // An index nearly full is one that evicting empties.
        if self.table.len() >= self.table.capacity() / 4 * 3 {
            match (1..=b.regions.len()).map(|i| (b.filling + i) % b.regions.len()).find(|&r| b.regions[r].state == State::Full) {
                Some(oldest) => self.evict(&mut b, oldest),
                None => self.reset_index(&mut b),
            }
            return Err(Refused::Full);
        }
        let region = at.map_or(b.filling, |at| self.region_of(at));
        if matches!(b.regions[region].state, State::Draining(_)) {
            return Err(Refused::Evicted);
        }
        let (id, known) = match b.pages.get(&key.page).copied() {
            Some(id) if hash.is_none_or(|h| b.infos[id as usize].hash == h) => (id, None),
            found => {
                let Some(hash) = hash else { return Err(Refused::NeedsHash) };
                if let Some(id) = found {
                    self.remove_page(&mut b, id);
                }
                let (id, generation) = match b.spare.pop() {
                    Some(id) => (id, (b.infos[id as usize].generation + 1) & (u32::MAX >> PAGE_BITS)),
                    None if b.infos.len() < self.checked.len() => {
                        b.infos.push(PageInfo { page: 0, keys: Vec::new(), hash: 0, generation: 0 });
                        (b.infos.len() as u32 - 1, 0)
                    }
                    None => return Err(Refused::Full),
                };
                b.infos[id as usize] = PageInfo { page: key.page, keys: Vec::new(), hash, generation };
                b.pages.insert(key.page, id);
                self.checked[id as usize].store(u64::from(generation) << ALL_BITS | all, SeqCst);
                (id, Some(generation))
            }
        };
        // A page that was stale and whose hash is the one its blocks have is known again.
        if let (Some(hash), None, true) = (hash, known, stale)
            && b.infos[id as usize].hash == hash
        {
            let generation = b.infos[id as usize].generation;
            self.checked[id as usize].fetch_max(u64::from(generation) << ALL_BITS | all, SeqCst);
        }
        let generation = known.unwrap_or(b.infos[id as usize].generation);
        let seq = self.published.load(SeqCst) + 1;
        // Before the block is in the index, so that no vCPU finds it with a count that leaves it
        // unsynchronized.
        self.published.store(seq, SeqCst);
        if !self.table.insert(packed, Entry::new(at, region, id | generation << PAGE_BITS, seq).value()) {
            return Err(Refused::Full);
        }
        let keys = &mut b.regions[region];
        keys.keys.push(packed);
        b.infos[id as usize].keys.push(packed);
        self.compact(&mut b, region);
        Ok(Published::Added(at.map(|at| Found { at, seq })))
    }

    /// A region's list of keys holds those of blocks that are gone too (a page's, dropped): it is
    /// cleaned when it has doubled since it was last, so that it is never more than twice what
    /// the index has of the region, or 4,096.
    fn compact(&self, b: &mut Books, r: usize) {
        let region = &mut b.regions[r];
        if region.keys.len() < 4096.max(2 * region.clean) {
            return;
        }
        // A key that was added, dropped and added again is in it more than once.
        region.keys.sort_unstable();
        region.keys.dedup();
        region.keys.retain(|k| self.table.peek(*k).is_some_and(|e| Entry::of(e).region() == r));
        region.clean = region.keys.len();
    }

    /// Takes everything out of the index: all of its slots were in use and no region is full to evict.
    fn reset_index(&self, b: &mut Books) {
        let ids: Vec<u32> = b.pages.values().copied().collect();
        for id in ids {
            self.remove_page(b, id);
        }
        for region in &mut b.regions {
            region.keys.clear();
            region.clean = 0;
        }
    }

    #[cfg(all(test, target_arch = "aarch64"))]
    pub(crate) fn listed(&self) -> usize {
        self.read().regions.iter().map(|r| r.keys.len()).sum()
    }

    /// The count of `IC IALLU`s: a page's blocks are good as it was at this count.
    pub(crate) fn all(&self) -> u64 {
        self.all.load(SeqCst)
    }

    /// Makes the branch at `site` go to the block `target` that the index has for `key`.
    pub(crate) fn link(&self, site: usize, key: &Key, target: Found) -> Linked {
        let mut b = self.write();
        let alive = self.table.peek(key.packed()).is_some_and(|e| Entry::of(e).found() == Some(target));
        let (from, to) = (self.region_of(site), self.region_of(target.at));
        let source = b.regions[from].generation;
        let linked = b.linked.get(&(site as u32)).is_some_and(|&(_, g)| g == source);
        if !alive || matches!(b.regions[from].state, State::Draining(_)) || linked {
            return Linked::Not;
        }
        if !b.cpus.iter().all(|c| c.running.load(SeqCst) >= target.seq) {
            return Linked::Later;
        }
        let began = std::time::Instant::now();
        // The ring's order: the region after the one being filled goes first.
        let n = b.regions.len();
        let rank = |r: usize| (r + n - b.filling - 1) % n;
        if from == to {
            self.linked_same.fetch_add(1, SeqCst);
        } else if rank(to) >= rank(from) {
            self.linked_newer.fetch_add(1, SeqCst);
        } else {
            self.linked_older.fetch_add(1, SeqCst);
        }
        if from != to {
            b.linked.insert(site as u32, (self.code.word(site), source));
            b.regions[to].incoming.push((site as u32, source));
        }
        // SAFETY: the site is the `B` that a block leaves by, made for a link.
        unsafe { self.code.patch(&[(site, emu_a64gen::asm::b(target.at as i32 - site as i32))]) };
        self.held_linking.fetch_add(began.elapsed().as_nanos() as u64, SeqCst);
        Linked::Made
    }

    /// The guest says code in the physical page may have changed: its blocks are found again only
    /// when a lookup finds the page as it was (see [`Cache::verify`]). Whether it had any.
    pub(crate) fn drop_page(&self, page: u64) -> bool {
        self.drops.fetch_add(1, SeqCst);
        let b = self.read();
        let Some(&id) = b.pages.get(&page) else { return false };
        // Its generation stays: what is not `known` is stale.
        self.checked[id as usize].store(u64::from(b.infos[id as usize].generation) << ALL_BITS, SeqCst);
        true
    }

    /// Any code may have changed. What is in the index stays until a lookup finds that its page is
    /// not what it was.
    pub(crate) fn drop_all(&self) {
        self.drops.fetch_add(1, SeqCst);
        self.all.fetch_add(1, SeqCst);
    }
}

/// What a page holds, as a keyed hash of its words (NH, the first layer of UMAC: the sum over word
/// pairs of the product of each word plus a key word), with a key drawn for each run. Two pages that
/// differ have equal hashes with probability of about 2^-64 for any pages chosen without the key,
/// whatever wrote them.
pub(crate) fn hash_page(bytes: &[u8; 4096]) -> u128 {
    let key = KEY.get_or_init(|| {
        let random = std::hash::RandomState::new();
        Box::new(std::array::from_fn(|i| random.hash_one((i, 0x5bd1_e995u32))))
    });
    let mut sum = 0u128;
    for (pair, k) in bytes.as_chunks::<16>().0.iter().zip(key.as_chunks::<2>().0) {
        let a = u64::from_le_bytes(pair[..8].try_into().unwrap_or_default()).wrapping_add(k[0]);
        let b = u64::from_le_bytes(pair[8..].try_into().unwrap_or_default()).wrapping_add(k[1]);
        sum = sum.wrapping_add(u128::from(a) * u128::from(b));
    }
    sum
}

static KEY: std::sync::OnceLock<Box<[u64; 512]>> = std::sync::OnceLock::new();
