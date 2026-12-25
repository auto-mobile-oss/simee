//! What the cache's lock guards: the blocks of each chunk, their exits, and the lists through them.
//!
//! A chunk's blocks and exits are arrays, filled in order and emptied with its region. What vCPUs ask about a block without the lock is in
//! [`Index`], at the same place in an array of its own. Doubly linked lists run through the arrays, by index: the exits that go
//! to a block, and the blocks translated from a page of RAM. So linking, and taking a block or an exit out, takes the same time
//! however many there are.
//!
//! A block that is removed stays in its region, dead, until the region is emptied: some vCPU may be in it, its
//! exits may still be linked, and those links are taken away like any other when their targets go.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::sync::Arc;

use emu_x86cpu::CodeMode;
use emu_x86gen::{ExitKind, Key};
use emu_x86math::{REGIONS, Regions, Taken, line_mask};

use crate::grace::Since;
use crate::index::{self, Index};
use crate::table::{Packed, Table, Writer};
use crate::{BlockId, Host, Link, Linked, PageId, Patch};

/// A block or an exit: its chunk in the top half, its index there below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At(u32);

/// The end of a list, or no target.
pub const NONE: At = At(!0);
/// Indices stay below this.
const MOST: usize = (1 << 16) - 1;

impl At {
    fn new(chunk: usize, index: usize) -> At {
        At((chunk as u32) << 16 | index as u32)
    }

    fn chunk(self) -> usize {
        self.0 as usize >> 16
    }

    fn index(self) -> usize {
        self.0 as usize & MOST
    }

    fn get(self) -> Option<At> {
        (self != NONE).then_some(self)
    }
}

/// What the index doesn't have of a block, dead or alive.
#[derive(Clone, Copy, Debug)]
struct Record {
    /// Where links from another page arrive.
    outer: Option<u32>,
    /// Its first exit in the chunk's array.
    exits_at: u32,
    /// The first exit that goes to it.
    incoming: At,
    /// Its neighbors in the list of its page of RAM.
    next: At,
    prev: At,
    exits: u16,
    source_len: u16,
}

/// A living block, for [`Books::link`].
struct Living {
    key: Packed,
    entry: u32,
    outer: Option<u32>,
    exits_at: u32,
    incoming: At,
    exits: u16,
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

/// A block to add at `entry`, where its code and its record in the index are.
pub struct New<'a> {
    pub key: Packed,
    pub entry: u32,
    /// An offset in the cache too. Its page has the number that is compared there: [`Books::keep_number`].
    pub outer: Option<u32>,
    /// The next page, whose number it compares too: [`Books::keep_number`].
    pub beyond: Option<Packed>,
    pub exits: &'a [Exit],
    pub source_len: u16,
}

#[derive(Debug, Default)]
struct Chunk {
    blocks: Vec<Record>,
    exits: Vec<Exit>,
}

/// A page of RAM that has marked lines.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    first: At,
    /// The value of [`Books::changes`] when a line of it was last written, or unmarked.
    pub changed: u64,
    /// The value of [`Books::orders`] when a block of it was last removed.
    removed: u64,
}

/// A page with a number.
#[derive(Clone, Copy, Debug)]
struct Page {
    id: PageId,
    /// How many living blocks compare that number: their own page's at the outer entry, or the next one's ([`New::beyond`]).
    blocks: u32,
}

/// So many pages may have numbers before those without blocks lose theirs.
const PAGES: usize = 1 << 16;

/// How many pages more than it has to [`Books::clear_out`] looks at.
const IDLE: usize = 32;

#[derive(Debug)]
pub struct Books {
    pub regions: Regions,
    chunks: Vec<Chunk>,
    pub index: Arc<Index>,
    writer: Writer,
    pub frames: HashMap<u64, Frame, BuildHasherDefault<Mix>>,
    pages: HashMap<(u64, u64), Page, BuildHasherDefault<Mix>>,
    /// How many there may be before the next sweep: twice as many as the last one left, so that a sweep costs little for each
    /// new page.
    most_pages: usize,
    /// Counts the changes to marked lines, so that a translator can tell whether its bytes may be old.
    pub changes: u64,
    /// The number of the next block. They are given out in the order in which blocks are published, whichever chunk they are in, and when
    /// their code is stored.
    next_block: u32,
    /// Where the blocks are whose numbers come just before that, or [`NONE`] for one that [`Books::clear_out`] took. The first isn't.
    ids: VecDeque<At>,
    /// Blocks from before this one may be linked to: [`Books::may_be_linked`].
    linkable: BlockId,
    /// 0 when they ran out.
    next_page: u32,
    pub evictions: u32,
    /// Whether the oldest region is closed: no block is published there any more.
    closed: bool,
    /// Its blocks are all cleared out, and the vCPUs were told to forget them. Those were inside by then, and may still be in one.
    pub going: Option<Since>,
    /// Which of its chunks [`Books::clear_out`] is at, and how many blocks of that it is through with.
    cleared: (usize, usize),
    /// The region the last chunk was taken in.
    current: u32,
    /// How often the vCPUs were told to forget what had been removed ([`Books::told`]), plus 1.
    orders: u64,
    /// How many blocks [`Books::clear_out`] is through with since then.
    pub untold: usize,
    /// The pages they came from, and those of earlier ones, whose marks haven't been seen to. A page is there twice at times.
    waiting: Vec<u64>,
    told: Vec<u64>,
    /// The next pages of the living blocks that have a [`New::beyond`], by [`BlockId`].
    beyond: HashMap<u64, Packed, BuildHasherDefault<Mix>>,
    /// Pages that had no block left for their number when one was removed. [`Books::clear_out`] takes it away if that is still so.
    idle: Vec<(u64, u64)>,
    /// The next block's number, if it got one before its code was written: a bug that a Tear model plants.
    #[cfg(feature = "tear")]
    early: Option<BlockId>,
    /// Another.
    #[cfg(feature = "tear")]
    pub noted: Option<Since>,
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

pub fn unpack(p: Packed) -> Key {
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

impl Books {
    pub fn new(regions: Regions) -> Books {
        Books {
            index: Arc::new(Index::new(&regions)),
            regions,
            chunks: (0..REGIONS * regions.chunks_each()).map(|_| Chunk::default()).collect(),
            writer: Writer::default(),
            frames: HashMap::default(),
            pages: HashMap::default(),
            most_pages: PAGES,
            changes: 0,
            next_block: 0,
            // About as many as an Android guest's blocks fill the cache with.
            ids: VecDeque::with_capacity((REGIONS * (regions.region_size() / 256)) as usize),
            linkable: BlockId(0),
            next_page: 1,
            evictions: 0,
            closed: false,
            going: None,
            cleared: (0, 0),
            current: 0,
            orders: 1,
            untold: 0,
            waiting: Vec::new(),
            told: Vec::new(),
            beyond: HashMap::default(),
            idle: Vec::new(),
            #[cfg(feature = "tear")]
            early: None,
            #[cfg(feature = "tear")]
            noted: None,
        }
    }

    fn block(&mut self, at: At) -> &mut Record {
        &mut self.chunks[at.chunk()].blocks[at.index()]
    }

    fn exit(&mut self, at: At) -> &mut Exit {
        &mut self.chunks[at.chunk()].exits[at.index()]
    }

    /// The living block with this number. (Numbers repeat after 2^32 blocks. One that a thread kept
    /// for that long could be taken for another's.)
    fn living(&mut self, id: BlockId) -> Option<(At, Living)> {
        let at = self.slot(id)?.get()?;
        let b = Some(self.indexed(at)).filter(|b| b.is_alive())?;
        let Record { outer, exits_at, incoming, exits, .. } = self.chunks[at.chunk()].blocks[at.index()];
        Some((at, Living { key: b.packed(), entry: b.entry(), outer, exits_at, incoming, exits }))
    }

    fn indexed(&self, at: At) -> index::Found<'_> {
        self.index.get(at.chunk(), at.index()).expect("every block is in the index")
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
        self.frames.entry(frame).or_insert(Frame { first: NONE, changed, removed: 0 })
    }

    /// A chunk for a vCPU whose next block has `len` bytes, and [`Index::closings`] of its region.
    pub fn take_chunk(&mut self, len: u32) -> (Taken, u32) {
        // The region that goes is also the newest, when there is no other: nothing can go there before it is emptied.
        if self.closed && self.regions.oldest() == self.current {
            return (Taken::Full, 0);
        }
        let taken = self.regions.chunk(len);
        if let Taken::Chunk(chunk) = taken
            && let Some(at) = chunk.place(len)
        {
            self.current = self.regions.region_of(at);
        }
        (taken, self.index.closings(self.current))
    }

    /// Whether the arrays of the chunk that holds `entry` can take another block with `exits` exits. They always can, unless exits
    /// overlap.
    pub fn has_numbers(&self, entry: u32, exits: usize) -> bool {
        let chunk = &self.chunks[self.regions.chunk_of(entry) as usize];
        chunk.blocks.len() < MOST && chunk.exits.len() + exits < MOST
    }

    /// Adds the block that was prepared at `entry` in the index and returns its number. Nobody finds it before [`Books::publish`].
    pub fn add(&mut self, new: &New<'_>) -> BlockId {
        let &New { key, entry, outer, beyond, exits, source_len } = new;
        let c = self.regions.chunk_of(entry) as usize;
        let at = At::new(c, self.chunks[c].blocks.len());
        let id = self.number(at);
        self.index.count_in(entry, id);
        let next = std::mem::replace(&mut self.frame(key.frame()).first, at);
        let chunk = &mut self.chunks[c];
        let exits_at = chunk.exits.len() as u32;
        chunk.blocks.push(Record { outer, exits_at, incoming: NONE, next, prev: NONE, exits: exits.len() as u16, source_len });
        chunk.exits.extend_from_slice(exits);
        if let Some(n) = next.get() {
            self.block(n).prev = at;
        }
        if outer.is_some() {
            self.numbered(key).blocks += 1;
        }
        if let Some(next) = beyond {
            self.numbered(next).blocks += 1;
            self.beyond.insert(id.0.into(), next);
        }
        id
    }

    /// The next number, for the block at `at`.
    fn number(&mut self, at: At) -> BlockId {
        #[cfg(feature = "tear")]
        if let Some(id) = self.early.take() {
            if let Some(slot) = self.slot(id) {
                *slot = at;
            }
            return id;
        }
        let id = BlockId(self.next_block);
        self.next_block = self.next_block.wrapping_add(1);
        self.ids.push_back(at);
        id
    }

    /// Where it says where block `id` is, if that is a number not long given out.
    fn slot(&mut self, id: BlockId) -> Option<&mut At> {
        let first = self.next_block.wrapping_sub(self.ids.len() as u32);
        self.ids.get_mut(id.0.wrapping_sub(first) as usize)
    }

    #[cfg(feature = "tear")]
    pub fn reserve(&mut self) -> BlockId {
        // Any place that isn't none, so that it isn't given back.
        self.number(At::new(0, 0))
    }

    #[cfg(feature = "tear")]
    pub fn use_early(&mut self, id: Option<BlockId>) {
        self.early = id;
    }

    /// The page of a block with an outer entry.
    fn numbered(&mut self, key: Packed) -> &mut Page {
        self.pages.get_mut(&key.page()).expect("a page keeps its number as long as it has such a block")
    }

    /// The number that the next block gets. The code of all before it is stored: each got its number after that, from who stored it.
    pub fn newest(&self) -> BlockId {
        BlockId(self.next_block)
    }

    /// Every CPU has serialized since the code of the blocks before `stored` was.
    pub fn may_be_linked(&mut self, stored: BlockId) {
        if stored.is_after(self.linkable) {
            self.linkable = stored;
        }
    }

    pub fn publish(&mut self, table: &Table, key: Packed, id: BlockId, entry: u32) {
        table.insert(&mut self.writer, key, crate::Block { id, entry });
    }

    /// Links an exit, if it can go to `to`.
    pub fn link(&mut self, Link { from, exit, to: target }: Link, host: &dyn Host) -> Linked {
        let (Some((f, from)), Some((t, to))) = (self.living(from), self.living(target)) else { return Linked::Never };
        if exit >= from.exits {
            return Linked::Never;
        }
        let e = At::new(f.chunk(), from.exits_at as usize + usize::from(exit));
        let was = *self.exit(e);
        if was.to != NONE {
            return if was.to == t { Linked::Done } else { Linked::Never };
        }
        let arrives = match was.kind {
            // The vCPU has this page, so it needs no check.
            ExitKind::SamePage if from.key.page() == to.key.page() => Some(to.entry),
            // No exit changes the mode: the interpreter does that.
            ExitKind::OtherPage if from.key.mode() == to.key.mode() => to.outer,
            _ => None,
        };
        let Some(arrives) = arrives.filter(|&a| was.target == to.key.pc && emu_x86math::patch(was.at.into(), a.into()).is_some()) else {
            return Linked::Never;
        };
        if !self.linkable.is_after(target) {
            return Linked::Later;
        }
        if let Some(n) = to.incoming.get() {
            self.exit(n).prev = e;
        }
        let exit = self.exit(e);
        (exit.to, exit.next, exit.prev) = (t, to.incoming, NONE);
        self.block(t).incoming = e;
        host.patch(Patch { at: was.at, to: arrives });
        Linked::Done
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

    /// Nobody finds the block or gets to it through a link any more.
    fn remove(&mut self, table: &Table, b: At, host: &dyn Host) -> Range<u32> {
        let r = *self.block(b);
        let (key, id, gone) = {
            let b = self.indexed(b);
            (b.packed(), b.id(), b.entry()..b.entry() + b.len())
        };
        table.remove(&mut self.writer, key, id);
        let mut e = r.incoming;
        while let Some(at) = e.get() {
            let exit = self.exit(at);
            exit.to = NONE;
            e = exit.next;
            let patch = Patch { at: exit.at, to: exit.stub };
            host.patch(patch);
        }
        match r.prev.get() {
            Some(p) => self.block(p).next = r.next,
            None => self.frame(key.frame()).first = r.next,
        }
        self.frame(key.frame()).removed = self.orders;
        if let Some(n) = r.next.get() {
            self.block(n).prev = r.prev;
        }
        if r.outer.is_some() {
            self.numbered(key).blocks -= 1;
        }
        let next = self.beyond.remove(&id.0.into());
        if let Some(next) = next {
            self.numbered(next).blocks -= 1;
        }
        for page in [Some(key), next].into_iter().flatten().map(Packed::page) {
            if self.pages.get(&page).is_some_and(|p| p.blocks == 0) {
                self.idle.push(page);
            }
        }
        self.block(b).incoming = NONE;
        self.index.bury(b.chunk(), b.index());
        gone
    }

    /// Removes the blocks translated from `lines`. Where they are.
    pub fn remove_lines(&mut self, table: &Table, frame: u64, lines: u64, host: &dyn Host) -> Vec<Range<u32>> {
        let mut gone = Vec::new();
        let mut b = self.frames.get(&frame).map_or(NONE, |f| f.first);
        while let Some(at) = b.get() {
            let r = *self.block(at);
            b = r.next;
            if line_mask(self.indexed(at).packed().pc, r.source_len.into()) & lines != 0 {
                gone.push(self.remove(table, at, host));
            }
        }
        gone
    }

    /// Notes that marks of the page go, or that its bytes changed: who watches it has to start over.
    pub fn change(&mut self, frame: u64) {
        self.changes += 1;
        self.frame(frame).changed = self.changes;
    }

    /// Whether a block of the page was removed, and the vCPUs haven't been told to forget it: a jump cache may still lead to it. The page
    /// keeps its marks meanwhile, so that a store to the block's bytes comes to the cache.
    pub fn owes(&self, frame: u64) -> bool {
        self.frames.get(&frame).is_some_and(|f| f.removed == self.orders)
    }

    /// The vCPUs have been told to forget all that was removed.
    pub fn told(&mut self) {
        self.orders += 1;
        self.untold = 0;
        self.told.append(&mut self.waiting);
    }

    /// The bug `store-without-order`: no page owes an order for what was removed until now, though none was given.
    #[cfg(feature = "tear")]
    pub fn forgo_orders(&mut self) {
        self.orders += 1;
    }

    /// The bug `marks-before-order`: takes the pages of removed blocks whose marks were to stay until the order.
    #[cfg(feature = "tear")]
    pub fn take_waiting(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.waiting)
    }

    /// Up to `most` pages that lost blocks to [`Books::clear_out`], all of which the vCPUs were told of.
    pub fn take_told(&mut self, most: usize) -> Vec<u64> {
        self.told.split_off(self.told.len().saturating_sub(most))
    }

    /// Whether [`Books::take_told`] has more.
    pub fn has_told(&self) -> bool {
        !self.told.is_empty()
    }

    /// Whether a living block was translated from the page.
    pub fn has_blocks(&self, frame: u64) -> bool {
        self.frames.get(&frame).is_some_and(|f| f.first != NONE)
    }

    /// Whether the oldest region is the next to go: all hold code, and the last half of the newest is left.
    pub fn is_crowded(&self) -> bool {
        self.regions.is_full() && self.regions.used() >= self.regions.region_size() / 2
    }

    /// Takes the next `most` blocks of the oldest region out of every list, and first of all closes it. How many. The region's own links are
    /// taken away too: who is still there would get to blocks that go later.
    pub fn clear_out(&mut self, table: &Table, most: usize, host: &dyn Host) -> usize {
        let r = self.regions.oldest();
        if !std::mem::replace(&mut self.closed, true) {
            // From here on nothing is added to its chunks, so that none of its blocks is missed below.
            self.index.close(r);
            host.close(r * self.regions.region_size());
        }
        let each = self.regions.chunks_each() as usize;
        let mut taken = 0;
        while self.cleared.0 < each {
            let b = At::new(r as usize * each + self.cleared.0, self.cleared.1);
            if self.cleared.1 == self.chunks[b.chunk()].blocks.len() {
                self.cleared = (self.cleared.0 + 1, 0);
                continue;
            }
            if taken == most {
                break;
            }
            // One that made the host panic comes again.
            self.clear_block(table, b, host);
            taken += 1;
            self.cleared.1 += 1;
        }
        while self.ids.front() == Some(&NONE) {
            self.ids.pop_front();
        }
        // So that a guest that goes on to other pages doesn't leave the numbers of all those behind.
        // More than were added above, so that those that stores left behind go too, but not all in one hold.
        let left = self.idle.len().saturating_sub(most.saturating_mul(2).saturating_add(IDLE));
        for page in self.idle.drain(left..) {
            if self.pages.get(&page).is_some_and(|p| p.blocks == 0) {
                self.pages.remove(&page);
            }
        }
        self.untold += taken;
        taken
    }

    fn clear_block(&mut self, table: &Table, b: At, host: &dyn Host) {
        let Record { exits_at, exits, .. } = *self.block(b);
        let (key, id, alive) = {
            let b = self.indexed(b);
            (b.packed(), b.id(), b.is_alive())
        };
        if alive {
            if !self.owes(key.frame()) {
                self.waiting.push(key.frame());
            }
            self.remove(table, b, host);
        }
        for e in 0..usize::from(exits) {
            let e = At::new(b.chunk(), exits_at as usize + e);
            let Exit { at, stub, to, .. } = *self.exit(e);
            if to != NONE {
                self.unlink(e);
                host.patch(Patch { at, to: stub });
            }
        }
        *self.slot(id).expect("numbers stay until their blocks are cleared out") = NONE;
    }

    /// Whether [`Books::clear_out`] is through with the oldest region.
    pub fn is_cleared(&self) -> bool {
        self.closed && self.cleared.0 == self.regions.chunks_each() as usize
    }

    /// Empties the oldest region. Its blocks are all cleared out, and nobody is in one, or can get to one or write there: every vCPU has polled
    /// or been outside since [`Books::going`]. Which one it was.
    pub fn empty_oldest(&mut self) -> u32 {
        let each = self.regions.chunks_each() as usize;
        debug_assert!(self.is_cleared());
        let oldest = self.regions.evict();
        for c in oldest as usize * each..(oldest as usize + 1) * each {
            self.chunks[c].blocks.clear();
            self.chunks[c].exits.clear();
            self.index.clear(c);
        }
        (self.closed, self.cleared, self.going) = (false, (0, 0), None);
        self.evictions = self.evictions.wrapping_add(1);
        self.index.emptied();
        oldest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guest maps pages, jumps there, and nothing is ever translated.
    #[test]
    fn pages_without_blocks_cost_a_bounded_amount() {
        let mut b = Books::new(Regions::new(1 << 16).expect("room"));
        let key = |n: u64| Packed { pc: n << 12, place: (n % 7) << 24 | 0x4e };
        let new = |n| New { key: key(n), entry: n as u32 * 16, outer: Some(0), beyond: None, exits: &[], source_len: 1 };
        let kept: Vec<_> = (0..100).map(|n| b.page(key(n)).expect("numbers left")).collect();
        for n in 0..100 {
            let new = new(n);
            b.index.prepare(&index::New { key: new.key, entry: new.entry, len: 16, page: Some(PageId(1)), points: &[] });
            b.add(&new);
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
