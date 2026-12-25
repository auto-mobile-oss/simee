//! What the cache's lock guards: the blocks of each region, their exits, and the lists through them.
//!
//! A region's blocks and exits are arrays, filled in order and emptied whole. Three kinds of doubly linked lists run
//! through them, by index: the exits that go to a block, and the blocks translated from a page of RAM.
//! So linking, and taking a block or an exit out, takes the same time however many there are.
//!
//! A block that is removed stays in its region, dead, until the region is emptied: some vCPU may be in it, its
//! exits may still be linked, and those links are taken away like any other when their targets go.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;

use emu_x86cpu::CodeMode;
use emu_x86gen::{ExitKind, Key, Spot, move_to};
use emu_x86math::{REGIONS, Regions, line_mask};

use crate::siblings::Siblings;
use crate::table::{Packed, Table, Writer};
use crate::{BlockId, Host, PageId, Patch};

/// A block or an exit: its region in the top 4 bits, its index there below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At(u32);

/// The end of a list, or no target.
pub const NONE: At = At(!0);
/// Indices stay below this.
const MOST: usize = (1 << 28) - 1;

impl At {
    fn new(region: usize, index: usize) -> At {
        At((region as u32) << 28 | index as u32)
    }

    fn region(self) -> usize {
        self.0 as usize >> 28
    }

    fn index(self) -> usize {
        self.0 as usize & MOST
    }

    fn get(self) -> Option<At> {
        (self != NONE).then_some(self)
    }
}

/// A block, dead or alive.
#[derive(Clone, Copy, Debug)]
pub struct Record {
    pub key: Packed,
    pub entry: u32,
    pub len: u32,
    /// Where links from another page arrive.
    pub outer: Option<u32>,
    /// Its first exit, and its first byte of points, in the region's arrays.
    exits_at: u32,
    points_at: u32,
    /// Its first field that depends on its address, and whether those are all: then it can be copied to another.
    spots_at: u32,
    movable: bool,
    /// The first exit that goes to it.
    incoming: At,
    /// Its neighbors in the list of its page of RAM.
    next: At,
    prev: At,
    exits: u16,
    source_len: u16,
    alive: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Exit {
    /// The displacement, and where it went before it was linked: offsets in the cache.
    pub at: u32,
    pub stub: u32,
    pub target: u64,
    pub kind: ExitKind,
    to: At,
    /// Its neighbors in the list of `to`'s incoming exits.
    next: At,
    prev: At,
}

impl Exit {
    pub fn new(at: u32, stub: u32, kind: ExitKind, target: u64) -> Exit {
        Exit { at, stub, target, kind, to: NONE, next: NONE, prev: NONE }
    }
}

/// A block to add at `entry`, where [`Regions::place`] put it.
pub struct New<'a> {
    pub key: Packed,
    pub entry: u32,
    pub len: u32,
    /// These are offsets in the cache too.
    pub outer: Option<u32>,
    pub exits: &'a [Exit],
    pub source_len: u16,
    /// As [`emu_x86math::encode_point`] writes them.
    pub points: &'a [u8],
    /// The fields that depend on its address, as [`emu_x86gen::Spot::pack`] writes them, if it can be copied to another.
    pub spots: Option<&'a [u32]>,
}

/// A block's code and what goes with it, for a copy.
#[derive(Debug, Default)]
pub struct Copy {
    pub code: Vec<u8>,
    /// Offsets are from the block's start, as in a [`emu_x86gen::Unit`].
    pub outer: u32,
    pub exits: Vec<Exit>,
    pub source_len: u16,
    pub points: Vec<u8>,
    pub spots: Vec<u32>,
}

#[derive(Debug, Default)]
struct Region {
    /// The number of its first block. The others' follow, since blocks go in one region at a time.
    first: u32,
    blocks: Vec<Record>,
    exits: Vec<Exit>,
    /// Every block's points, one after the other.
    points: Vec<u8>,
    /// Every block's fields that depend on its address.
    spots: Vec<u32>,
    /// For each [`PIECE`] of the region, up to the last block's entry, the first block that begins in it or after it.
    starts: Vec<u32>,
    /// It held other code before.
    reused: bool,
}

/// How many bytes of code share a number in [`Region::starts`]: about a block, and 1/64 of the code's size for the numbers.
const PIECE: u32 = 256;

/// A page of RAM that has marked lines.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    first: At,
    /// The value of [`Books::changes`] when a line of it was last written, or unmarked.
    pub changed: u64,
    /// The value of [`Books::sweeps`] when [`Books::clear_out`] last took a block of it.
    swept: u32,
}

/// A page with a number.
#[derive(Clone, Copy, Debug)]
struct Page {
    id: PageId,
    /// How many living blocks compare that number at their outer entry.
    blocks: u32,
}

/// So many pages may have numbers before those without blocks lose theirs.
const PAGES: usize = 1 << 16;

#[derive(Debug)]
pub struct Books {
    pub regions: Regions,
    region: Vec<Region>,
    writer: Writer,
    siblings: Siblings,
    /// Kept for its memory: each copy is made in it.
    pub copy: Copy,
    pub frames: HashMap<u64, Frame, BuildHasherDefault<Mix>>,
    pages: HashMap<(u64, u64), Page, BuildHasherDefault<Mix>>,
    /// How many there may be before the next sweep: twice as many as the last one left, so that a sweep costs little for each
    /// new page.
    most_pages: usize,
    /// Counts the changes to marked lines, so that a translator can tell whether its bytes may be old.
    pub changes: u64,
    next_block: u32,
    /// 0 when they ran out.
    next_page: u32,
    pub evictions: u32,
    sweeps: u32,
    /// How many blocks of the oldest region [`Books::clear_out`] is through with.
    cleared: usize,
    /// The region the last block went in.
    current: usize,
}

/// A hash for keys made of 64-bit words. A guest that makes them collide slows only itself down.
#[derive(Debug, Default)]
pub struct Mix(u64);

impl Hasher for Mix {
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.write_u64(b.into()));
    }

    fn write_u64(&mut self, v: u64) {
        let h = (self.0.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 = h ^ h >> 32;
    }

    fn finish(&self) -> u64 {
        self.0.wrapping_mul(0xd6e8_feb8_6659_fd93)
    }
}

/// `None` for a key no x86 CPU has: a page that isn't one, over 52 bits of physical address, or a mode of over 24.
pub fn pack(key: &Key) -> Option<Packed> {
    let fits = key.frame.is_multiple_of(4096) && key.frame < 1 << 52 && key.mode.0 < 1 << 24;
    fits.then(|| Packed { pc: key.pc, place: key.frame >> 12 << 24 | u64::from(key.mode.0) })
}

fn unpack(p: Packed) -> Key {
    Key { pc: p.pc, frame: p.place >> 24 << 12, mode: CodeMode(p.place as u32 & 0xff_ffff) }
}

impl Packed {
    fn frame(self) -> u64 {
        self.place >> 24 << 12
    }

    fn mode(self) -> u64 {
        self.place & 0xff_ffff
    }

    /// The virtual page, the physical page and the mode.
    fn page(self) -> (u64, u64) {
        (self.pc >> 12, self.place)
    }
}

impl Record {
    fn lines(&self) -> u64 {
        line_mask(self.key.pc, self.source_len.into())
    }
}

impl Books {
    pub fn new(regions: Regions) -> Books {
        Books {
            siblings: Siblings::new((REGIONS * regions.region_size() / PIECE) as usize),
            copy: Copy::default(),
            regions,
            region: (0..REGIONS).map(|_| Region::default()).collect(),
            writer: Writer::default(),
            frames: HashMap::default(),
            pages: HashMap::default(),
            most_pages: PAGES,
            changes: 0,
            next_block: 0,
            next_page: 1,
            evictions: 0,
            sweeps: 0,
            cleared: 0,
            current: 0,
        }
    }

    fn block(&mut self, at: At) -> &mut Record {
        &mut self.region[at.region()].blocks[at.index()]
    }

    fn exit(&mut self, at: At) -> &mut Exit {
        &mut self.region[at.region()].exits[at.index()]
    }

    /// The living block with this number. (Numbers repeat after 2^32 blocks. One that a thread kept
    /// for that long could be taken for another's.)
    fn living(&self, id: BlockId) -> Option<(At, Record)> {
        self.region.iter().enumerate().find_map(|(r, region)| {
            let i = id.0.wrapping_sub(region.first) as usize;
            region.blocks.get(i).filter(|b| b.alive).map(|b| (At::new(r, i), *b))
        })
    }

    /// The number of the key's page, a new one if it has none. `None` when there are none left.
    pub fn page(&mut self, key: Packed) -> Option<PageId> {
        if let Some(p) = self.pages.get(&key.page()) {
            return Some(p.id);
        }
        let id = PageId(self.next_page);
        if id.0 == 0 {
            return None;
        }
        self.next_page = self.next_page.wrapping_add(1);
        self.keep_number(key, id);
        Some(id)
    }

    /// Whether `id`, which [`Books::page`] once said for this key, is the page's number: still, or again. The page may have lost it
    /// meanwhile, but nobody else got it.
    pub fn keep_number(&mut self, key: Packed, id: PageId) -> bool {
        if let Some(p) = self.pages.get(&key.page()) {
            return p.id == id;
        }
        // The guest names the pages, as many as it likes, and needn't fill the cache for that.
        if self.pages.len() >= self.most_pages {
            self.sweep_pages();
        }
        self.pages.insert(key.page(), Page { id, blocks: 0 });
        true
    }

    /// Takes the numbers of pages without blocks away.
    fn sweep_pages(&mut self) {
        self.pages.retain(|_, p| p.blocks > 0);
        self.most_pages = PAGES.max(2 * self.pages.len());
    }

    /// Marks a page of RAM as one with marked lines.
    pub fn frame(&mut self, frame: u64) -> &mut Frame {
        let changed = self.changes;
        self.frames.entry(frame).or_insert(Frame { first: NONE, changed, swept: 0 })
    }

    /// Whether every region's arrays can take another block with `exits` exits. They always can, unless exits overlap.
    pub fn has_numbers(&self, exits: usize) -> bool {
        self.region.iter().all(|r| r.blocks.len() < MOST && r.exits.len() + exits < MOST && r.points.len() < MOST && r.spots.len() < MOST)
    }

    /// Adds a block and returns its number. Nobody finds it before [`Books::publish`]. If it has an outer entry, its page has the
    /// number that is compared there ([`Books::keep_number`]).
    pub fn add(&mut self, new: &New<'_>) -> BlockId {
        let &New { key, entry, len, outer, exits, source_len, points, spots } = new;
        let id = BlockId(self.next_block);
        self.next_block = self.next_block.wrapping_add(1);
        let r = self.regions.region_of(entry) as usize;
        self.current = r;
        let at = At::new(r, self.region[r].blocks.len());
        let pieces = ((entry - r as u32 * self.regions.region_size()) / PIECE) as usize + 1;
        // Blocks go in one after the other, so no later one begins in a piece before this.
        let starts = &mut self.region[r].starts;
        starts.resize(pieces.max(starts.len()), at.index() as u32);
        let next = std::mem::replace(&mut self.frame(key.frame()).first, at);
        let region = &mut self.region[r];
        if region.blocks.is_empty() {
            region.first = id.0;
        }
        region.blocks.push(Record {
            key,
            entry,
            len,
            outer,
            exits_at: region.exits.len() as u32,
            points_at: region.points.len() as u32,
            spots_at: region.spots.len() as u32,
            movable: spots.is_some(),
            incoming: NONE,
            next,
            prev: NONE,
            exits: exits.len() as u16,
            source_len,
            alive: true,
        });
        region.exits.extend_from_slice(exits);
        region.points.extend_from_slice(points);
        region.spots.extend_from_slice(spots.unwrap_or_default());
        if spots.is_some() {
            self.siblings.add(key, at);
        }
        if let Some(n) = next.get() {
            self.block(n).prev = at;
        }
        if outer.is_some() {
            self.numbered(key).blocks += 1;
        }
        id
    }

    /// The living block of the same guest code as `key`'s, at another address. It is up to date: the lines it was made from are marked as long
    /// as it lives, so every store to them goes through [`Books::remove_lines`] first.
    pub fn sibling(&self, key: Packed) -> Option<At> {
        self.siblings.of(key).find(|at| {
            let b = self.region[at.region()].blocks.get(at.index());
            b.is_some_and(|b| b.alive && b.movable && b.key.place == key.place && b.key.pc % 4096 == key.pc % 4096)
        })
    }

    /// Puts in `copy` what `at` was published with, at `to`'s address and with `page` for its page's number. False when its code
    /// there would have another form.
    pub fn copy(&self, at: At, to: Packed, page: PageId, host: &dyn Host, copy: &mut Copy) -> bool {
        let region = &self.region[at.region()];
        let b = &region.blocks[at.index()];
        // Without one it was made when the page had no number.
        let Some(outer) = b.outer else { return false };
        let next = region.blocks.get(at.index() + 1);
        let end = |all: usize, first: fn(&Record) -> u32| next.map_or(all, |n| first(n) as usize);
        let by = to.pc.wrapping_sub(b.key.pc);
        copy.code.resize(b.len as usize, 0);
        host.read(b.entry, &mut copy.code);
        copy.exits.clear();
        for e in &region.exits[b.exits_at as usize..][..usize::from(b.exits)] {
            // It may be linked to a block of the other address.
            let (at, stub) = (e.at - b.entry, e.stub - b.entry);
            let Some(field) = copy.code.get_mut(at as usize..).and_then(|f| f.first_chunk_mut()) else { return false };
            *field = stub.wrapping_sub(at + 4).to_le_bytes();
            // The other kinds have none.
            let goes = matches!(e.kind, ExitKind::SamePage | ExitKind::OtherPage);
            let target = if goes { e.target.wrapping_add(by) } else { e.target };
            copy.exits.push(Exit::new(at, stub, e.kind, target));
        }
        copy.spots.clear();
        copy.spots.extend_from_slice(&region.spots[b.spots_at as usize..end(region.spots.len(), |n| n.spots_at)]);
        copy.points.clear();
        copy.points.extend_from_slice(&region.points[b.points_at as usize..end(region.points.len(), |n| n.points_at)]);
        (copy.outer, copy.source_len) = (outer - b.entry, b.source_len);
        move_to(&mut copy.code, copy.spots.iter().map(|&s| Spot::unpack(s)), b.key.pc, to.pc, page.0).is_some()
    }

    /// The page of a block with an outer entry.
    fn numbered(&mut self, key: Packed) -> &mut Page {
        self.pages.get_mut(&key.page()).expect("a page keeps its number as long as it has such a block")
    }

    /// Whether other code was at `entry` before.
    pub fn is_reused(&self, entry: u32) -> bool {
        self.region[self.regions.region_of(entry) as usize].reused
    }

    pub fn publish(&mut self, table: &Table, key: Packed, id: BlockId, entry: u32) {
        table.insert(&mut self.writer, key, crate::Block { id, entry });
    }

    /// Links an exit, if it can go to `to`. True when it goes there now.
    pub fn link(&mut self, from: BlockId, exit: u16, to: BlockId, host: &dyn Host) -> bool {
        let (Some((f, from)), Some((t, to))) = (self.living(from), self.living(to)) else { return false };
        if exit >= from.exits {
            return false;
        }
        let e = At::new(f.region(), from.exits_at as usize + usize::from(exit));
        let was = *self.exit(e);
        if was.to != NONE {
            return was.to == t;
        }
        let arrives = match was.kind {
            // The vCPU has this page, so it needs no check.
            ExitKind::SamePage if from.key.page() == to.key.page() => Some(to.entry),
            // No exit changes the mode: the interpreter does that.
            ExitKind::OtherPage if from.key.mode() == to.key.mode() => to.outer,
            _ => None,
        };
        let Some(arrives) = arrives.filter(|&a| was.target == to.key.pc && emu_x86math::patch(was.at.into(), a.into()).is_some()) else {
            return false;
        };
        if let Some(n) = to.incoming.get() {
            self.exit(n).prev = e;
        }
        let exit = self.exit(e);
        (exit.to, exit.next, exit.prev) = (t, to.incoming, NONE);
        self.block(t).incoming = e;
        host.patch(Patch { at: was.at, to: arrives });
        true
    }

    /// Takes an exit out of its target's list. Its displacement stays as it is.
    fn unlink(&mut self, e: At) {
        let Exit { to, next, prev, .. } = *self.exit(e);
        match prev.get() {
            Some(p) => self.exit(p).next = next,
            None => self.block(to).incoming = next,
        }
        if let Some(n) = next.get() {
            self.exit(n).prev = prev;
        }
        self.exit(e).to = NONE;
    }

    /// Nobody finds the block or gets to it through a link any more. Links from region `going` aren't
    /// patched: nobody runs them again.
    fn remove(&mut self, table: &Table, b: At, going: Option<usize>, host: &dyn Host) -> Range<u32> {
        let r = *self.block(b);
        let region = &self.region[b.region()];
        table.remove(&mut self.writer, r.key, BlockId(region.first.wrapping_add(b.index() as u32)));
        let mut e = r.incoming;
        while let Some(at) = e.get() {
            let exit = self.exit(at);
            exit.to = NONE;
            e = exit.next;
            let patch = Patch { at: exit.at, to: exit.stub };
            if going != Some(at.region()) {
                host.patch(patch);
            }
        }
        match r.prev.get() {
            Some(p) => self.block(p).next = r.next,
            None => self.frame(r.key.frame()).first = r.next,
        }
        if let Some(n) = r.next.get() {
            self.block(n).prev = r.prev;
        }
        if r.outer.is_some() {
            self.numbered(r.key).blocks -= 1;
        }
        let block = self.block(b);
        (block.alive, block.incoming) = (false, NONE);
        r.entry..r.entry + r.len
    }

    /// Removes the blocks translated from `lines`. Where they are.
    pub fn remove_lines(&mut self, table: &Table, frame: u64, lines: u64, host: &dyn Host) -> Vec<Range<u32>> {
        let mut gone = Vec::new();
        let mut b = self.frames.get(&frame).map_or(NONE, |f| f.first);
        while let Some(at) = b.get() {
            let r = *self.block(at);
            b = r.next;
            if r.lines() & lines != 0 {
                gone.push(self.remove(table, at, None, host));
            }
        }
        gone
    }

    /// Notes that marks of the page go, or that its bytes changed: who watches it has to start over.
    pub fn change(&mut self, frame: u64) {
        self.changes += 1;
        self.frame(frame).changed = self.changes;
    }

    /// Whether a living block was translated from the page.
    pub fn has_blocks(&self, frame: u64) -> bool {
        self.frames.get(&frame).is_some_and(|f| f.first != NONE)
    }

    /// Whether the oldest region is the next to go: all hold code, and the last half of the newest is left.
    pub fn is_crowded(&self) -> bool {
        let used = |r: &Region| r.blocks.last().map_or(0, |b| b.entry + b.len);
        let size = self.regions.region_size();
        self.region.iter().all(|r| !r.blocks.is_empty()) && used(&self.region[self.current]) - self.current as u32 * size >= size / 2
    }

    /// Takes the next `most` blocks of the oldest region out of every list. How many, and the pages of RAM they
    /// came from. When everyone is `stopped`, the region's own code isn't patched: nobody runs it again.
    pub fn clear_out(&mut self, table: &Table, most: usize, stopped: bool, host: &dyn Host) -> (usize, Vec<u64>) {
        let r = self.regions.oldest() as usize;
        let going = stopped.then_some(r);
        self.sweeps = self.sweeps.wrapping_add(1);
        let mut frames = Vec::new();
        let from = self.cleared;
        self.cleared = self.region[r].blocks.len().min(from.saturating_add(most));
        for i in from..self.cleared {
            let Record { alive, key, exits_at, exits, .. } = self.region[r].blocks[i];
            if alive {
                self.remove(table, At::new(r, i), going, host);
                let sweeps = self.sweeps;
                let frame = self.frame(key.frame());
                if frame.swept != sweeps {
                    frame.swept = sweeps;
                    frames.push(key.frame());
                }
            }
            for e in 0..usize::from(exits) {
                let e = At::new(r, exits_at as usize + e);
                let Exit { at, stub, to, .. } = *self.exit(e);
                if to != NONE {
                    self.unlink(e);
                    if !stopped {
                        host.patch(Patch { at, to: stub });
                    }
                }
            }
        }
        (self.cleared - from, frames)
    }

    /// Empties the oldest region, whose blocks are all cleared out. Which one it was.
    pub fn empty_oldest(&mut self) -> u32 {
        let oldest = self.regions.evict();
        let region = &mut self.region[oldest as usize];
        debug_assert_eq!(self.cleared, region.blocks.len());
        region.blocks.clear();
        region.exits.clear();
        region.points.clear();
        region.spots.clear();
        region.starts.clear();
        region.reused = true;
        self.cleared = 0;
        self.sweep_pages();
        self.evictions = self.evictions.wrapping_add(1);
        oldest
    }

    /// The block, dead or alive, whose code has offset `host`, and its points.
    pub fn at_host(&self, host: u32) -> Option<(Key, u32, &[u8])> {
        let (region, i) = self.index_at(host)?;
        let b = &region.blocks[i];
        let end = region.blocks.get(i + 1).map_or(region.points.len(), |n| n.points_at as usize);
        Some((unpack(b.key), b.entry, &region.points[b.points_at as usize..end]))
    }

    /// The block whose code holds the host offset, dead or alive.
    pub fn id_at(&self, host: u32) -> Option<BlockId> {
        let (region, i) = self.index_at(host)?;
        Some(BlockId(region.first.wrapping_add(i as u32)))
    }

    /// Whether the block whose code holds the host offset is still one that is found.
    pub fn is_alive_at(&self, host: u32) -> bool {
        self.index_at(host).is_some_and(|(region, i)| region.blocks[i].alive)
    }

    fn index_at(&self, host: u32) -> Option<(&Region, usize)> {
        let r = self.regions.region_of(host);
        let region = self.region.get(r as usize)?;
        let piece = ((host - r * self.regions.region_size()) / PIECE) as usize;
        let start = |p: usize| region.starts.get(p).map_or(region.blocks.len(), |&i| i as usize);
        // One that begins in this piece, or the last one before it.
        let (first, end) = (start(piece), start(piece + 1));
        let i = (first + region.blocks[first..end].partition_point(|b| b.entry <= host)).checked_sub(1)?;
        let b = &region.blocks[i];
        (host - b.entry < b.len).then_some((region, i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every offset, against the ranges themselves: blocks shorter than a piece and longer than several, gaps, and a region that is
    /// filled a second time with others.
    #[test]
    fn a_host_offset_finds_its_block_wherever_the_pieces_end() {
        let mut b = Books::new(Regions::new(1 << 16).expect("room"));
        let table = Table::new(1 << 12);
        let mut n = 0;
        for round in 0..2 {
            let mut all: Vec<(u32, u32, BlockId)> = Vec::new();
            let mut at = 0;
            for len in [1, 16, 17, 239, 256, 257, 1, 1024, 3, 600].into_iter().skip(round) {
                let key = Packed { pc: n, place: 1 << 24 };
                n += 64;
                let id = b.add(&New { key, entry: at, len, outer: None, exits: &[], source_len: 1, points: &[], spots: None });
                all.push((at, len, id));
                at += len.next_multiple_of(16);
            }
            assert!(at <= b.regions.region_size());
            for host in 0..b.regions.region_size() {
                let real = all.iter().find(|&&(at, len, _)| (at..at + len).contains(&host)).map(|&(.., id)| id);
                assert_eq!(b.id_at(host), real, "offset {host} in round {round}");
            }
            assert_eq!([b.id_at(b.regions.region_size()), b.id_at(!0)], [None; 2]);
            b.clear_out(&table, usize::MAX, true, &Nobody);
            b.empty_oldest();
        }
    }

    struct Nobody;
    impl Host for Nobody {
        fn write(&self, _: u32, _: &[u8]) {}
        fn read(&self, _: u32, _: &mut [u8]) {}
        fn patch(&self, _: Patch) {}
        fn serialize(&self) {}
        fn forget(&self, _: usize) {}
        fn clear_write_tags(&self, _: usize, _: u64) {}
        fn poke(&self, _: usize) {}
    }

    /// The guest maps pages, jumps there, and nothing is ever translated.
    #[test]
    fn pages_without_blocks_cost_a_bounded_amount() {
        let mut b = Books::new(Regions::new(1 << 16).expect("room"));
        let key = |n: u64| Packed { pc: n << 12, place: (n % 7) << 24 | 0x4e };
        let new =
            |n| New { key: key(n), entry: n as u32 * 16, len: 16, outer: Some(0), exits: &[], source_len: 1, points: &[], spots: None };
        let kept: Vec<_> = (0..100).map(|n| b.page(key(n)).expect("numbers left")).collect();
        for n in 0..100 {
            b.add(&new(n));
        }
        let mut last = kept[99];
        for n in 100..5 * PAGES as u64 {
            let id = b.page(key(n)).expect("numbers left");
            assert!(id.0 > last.0, "a number was given out twice");
            last = id;
            assert!(b.pages.len() <= PAGES, "{}", b.pages.len());
        }
        assert!((0..100).all(|n| b.page(key(n)) == Some(kept[n as usize])), "a page with a block keeps its number");
        // More pages with blocks than that keep theirs too, and a sweep doesn't come with every new one then.
        for p in b.pages.values_mut() {
            p.blocks = 1;
        }
        for n in 0..PAGES as u64 {
            let k = key(1 << 30 | n);
            assert!(b.page(k).is_some());
            b.numbered(k).blocks = 1;
        }
        b.page(key(1 << 31));
        assert!(b.pages.len() > PAGES && b.most_pages > b.pages.len(), "{} of {}", b.pages.len(), b.most_pages);
    }
}
