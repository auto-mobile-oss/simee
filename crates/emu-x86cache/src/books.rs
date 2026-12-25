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
use emu_x86gen::{ExitKind, Key};
use emu_x86math::{REGIONS, Regions, line_mask};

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
}

#[derive(Debug, Default)]
struct Region {
    /// The number of its first block. The others' follow, since blocks go in one region at a time.
    first: u32,
    blocks: Vec<Record>,
    exits: Vec<Exit>,
    /// Every block's points, one after the other.
    points: Vec<u8>,
}

/// A page of RAM that has marked lines.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    first: At,
    /// The value of [`Books::changes`] when a line of it was last written, or unmarked.
    pub changed: u64,
    /// The eviction that last looked at it.
    swept: u32,
}

/// A page with a number.
#[derive(Clone, Copy, Debug)]
struct Page {
    id: PageId,
    blocks: u32,
    /// How many evictions there had been when its number was last asked for.
    asked: u32,
}

#[derive(Debug)]
pub struct Books {
    pub regions: Regions,
    region: Vec<Region>,
    writer: Writer,
    pub frames: HashMap<u64, Frame, BuildHasherDefault<Mix>>,
    pages: HashMap<(u64, u64), Page, BuildHasherDefault<Mix>>,
    /// Counts the changes to marked lines, so that a translator can tell whether its bytes may be old.
    pub changes: u64,
    next_block: u32,
    /// 0 when they ran out.
    next_page: u32,
    evictions: u32,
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
            regions,
            region: (0..REGIONS).map(|_| Region::default()).collect(),
            writer: Writer::default(),
            frames: HashMap::default(),
            pages: HashMap::default(),
            changes: 0,
            next_block: 0,
            next_page: 1,
            evictions: 0,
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

    pub fn page(&mut self, key: Packed) -> Option<PageId> {
        let evictions = self.evictions;
        if let Some(p) = self.pages.get_mut(&key.page()) {
            p.asked = evictions;
            return Some(p.id);
        }
        if self.next_page == 0 {
            return None;
        }
        let id = PageId(self.next_page);
        self.next_page = self.next_page.wrapping_add(1);
        self.pages.insert(key.page(), Page { id, blocks: 0, asked: evictions });
        Some(id)
    }

    /// Marks a page of RAM as one with marked lines.
    pub fn frame(&mut self, frame: u64) -> &mut Frame {
        let changed = self.changes;
        self.frames.entry(frame).or_insert(Frame { first: NONE, changed, swept: 0 })
    }

    /// Whether every region's arrays can take another block with `exits` exits. They always can, unless exits overlap.
    pub fn has_numbers(&self, exits: usize) -> bool {
        self.region.iter().all(|r| r.blocks.len() < MOST && r.exits.len() + exits < MOST && r.points.len() < MOST)
    }

    /// Adds a block and returns its number. Nobody finds it before [`Books::publish`].
    pub fn add(&mut self, new: &New<'_>) -> BlockId {
        let &New { key, entry, len, outer, exits, source_len, points } = new;
        let id = BlockId(self.next_block);
        self.next_block = self.next_block.wrapping_add(1);
        let r = self.regions.region_of(entry) as usize;
        let frame = self.frame(key.frame());
        let next = frame.first;
        let region = &mut self.region[r];
        let at = At::new(r, region.blocks.len());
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
            incoming: NONE,
            next,
            prev: NONE,
            exits: exits.len() as u16,
            source_len,
            alive: true,
        });
        region.exits.extend_from_slice(exits);
        region.points.extend_from_slice(points);
        self.frame(key.frame()).first = at;
        if let Some(n) = next.get() {
            self.block(n).prev = at;
        }
        if self.page(key).is_some()
            && let Some(p) = self.pages.get_mut(&key.page())
        {
            p.blocks += 1;
        }
        id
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
        if let Some(p) = self.pages.get_mut(&r.key.page()) {
            p.blocks -= 1;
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

    /// The lines of the page that a block was translated from.
    pub fn used_lines(&mut self, frame: u64) -> u64 {
        let mut lines = 0;
        let mut b = self.frames.get(&frame).map_or(NONE, |f| f.first);
        while let Some(at) = b.get() {
            let r = self.block(at);
            lines |= r.lines();
            b = r.next;
        }
        lines
    }

    /// Removes the oldest region's blocks. Which region, and the pages of RAM they came from.
    pub fn remove_oldest(&mut self, table: &Table, host: &dyn Host) -> (u32, Vec<u64>) {
        let oldest = self.regions.oldest();
        let r = oldest as usize;
        self.evictions = self.evictions.wrapping_add(1);
        let mut frames = Vec::new();
        for i in 0..self.region[r].blocks.len() {
            let Record { alive, key, .. } = self.region[r].blocks[i];
            if !alive {
                continue;
            }
            self.remove(table, At::new(r, i), Some(r), host);
            let evictions = self.evictions;
            let frame = self.frame(key.frame());
            if frame.swept != evictions {
                frame.swept = evictions;
                frames.push(key.frame());
            }
        }
        // What is still linked goes to blocks in other regions, whose lists it has to leave.
        for i in 0..self.region[r].exits.len() {
            if self.region[r].exits[i].to != NONE {
                self.unlink(At::new(r, i));
            }
        }
        let region = &mut self.region[r];
        region.blocks.clear();
        region.exits.clear();
        region.points.clear();
        // A number asked for since the last eviction may be in a block that is about to be published.
        let last = self.evictions.wrapping_sub(1);
        self.pages.retain(|_, p| p.blocks > 0 || p.asked == last);
        self.regions.evict();
        (oldest, frames)
    }

    /// The block, dead or alive, whose code has offset `host`, and its points.
    pub fn at_host(&self, host: u32) -> Option<(Key, u32, &[u8])> {
        let region = self.region.get(self.regions.region_of(host) as usize)?;
        let i = region.blocks.partition_point(|b| b.entry <= host).checked_sub(1)?;
        let b = &region.blocks[i];
        if host - b.entry >= b.len {
            return None;
        }
        let end = region.blocks.get(i + 1).map_or(region.points.len(), |n| n.points_at as usize);
        Some((unpack(b.key), b.entry, &region.points[b.points_at as usize..end]))
    }
}
