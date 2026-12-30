//! What the cache's lock guards: the blocks of each region, their exits, and the lists through them.
//!
//! A region's blocks and exits are arrays, filled in order and emptied whole. What vCPUs ask about a block without the lock is in
//! [`Index`], at the same place in an array of its own. Doubly linked lists run through the arrays, by index: the exits that go
//! to a block, and the blocks translated from a page of RAM. So linking, and taking a block or an exit out, takes the same time
//! however many there are.
//!
//! A block that is removed stays in its region, dead, until the region is emptied: some vCPU may be in it, its
//! exits may still be linked, and those links are taken away like any other when their targets go.

use std::sync::Mutex;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::sync::Arc;

use emu_x86cpu::CodeMode;
use emu_x86gen::{ExitKind, Key, Spot, move_to};
use emu_x86math::{REGIONS, Regions, line_mask};

use crate::index::{self, Index};
use crate::siblings::Siblings;
use crate::table::{Packed, Placed, Table, Writer};
use crate::{BlockId, CacheId, Host, Link, Linked, PageId, Patch, Way};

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

    /// The block's record, if it can be seen by now.
    pub fn found(self, index: &Index) -> Option<index::Found<'_>> {
        index.get(self.region(), self.index())
    }

    pub fn from_bits(bits: u32) -> At {
        At(bits)
    }

    pub fn to_bits(self) -> u32 {
        self.0
    }
}

/// What the index doesn't have of a block, dead or alive.
#[derive(Clone, Copy, Debug)]
struct Record {
    /// Where links from another page arrive.
    outer: Option<u32>,
    /// Its first exit in the region's array.
    exits_at: u32,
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

/// A block to add at `entry`, where [`Regions::place`] put it.
pub struct New<'a> {
    pub key: Packed,
    pub entry: u32,
    pub len: u32,
    /// These are offsets in the cache too.
    pub outer: Option<u32>,
    /// What it compares there. Its page's number: [`Books::keep_number`].
    pub page: Option<PageId>,
    /// The next page, whose number it compares too: [`Books::keep_number`].
    pub beyond: Option<Packed>,
    pub exits: &'a [Exit],
    pub source_len: u16,
    /// As [`emu_x86math::encode_point`] writes them.
    pub points: &'a [u8],
    /// The fields that depend on its address, as [`emu_x86gen::Spot::pack`] writes them, if it can be copied to another.
    pub spots: Option<&'a [u32]>,
}

/// A block that a copy is made of, as it was found without the lock.
#[derive(Debug)]
pub struct Sibling {
    pub at: At,
    /// Its exits may lead anywhere: they were linked, or are just now.
    pub code: Vec<u8>,
    pub points: Vec<u8>,
}

/// What else goes with a copy's code.
#[derive(Debug, Default)]
pub struct Copy {
    /// Offsets are from the block's start, as in a [`emu_x86gen::Unit`].
    pub outer: u32,
    pub exits: Vec<Exit>,
    pub source_len: u16,
    pub spots: Vec<u32>,
    /// Where the exits go that the original's links lead through.
    pub ways: Vec<Way>,
}

#[derive(Debug, Default)]
struct Region {
    blocks: Vec<Record>,
    exits: Vec<Exit>,
    /// Every block's fields that depend on its address.
    spots: Vec<u32>,
}

/// How many blocks' places in the table [`Books::clear_out`] has fetched together.
const TOGETHER: usize = 16;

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

#[derive(Debug)]
pub struct Books {
    /// The cache's.
    id: CacheId,
    pub regions: Regions,
    region: Vec<Region>,
    pub index: Arc<Index>,
    writer: Writer,
    pub siblings: Arc<Siblings>,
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
    /// Blocks from before this one may be linked to: [`Books::may_be_linked`].
    linkable: BlockId,
    /// 0 when they ran out.
    next_page: u32,
    pub evictions: u32,
    /// How many blocks of the oldest region [`Books::clear_out`] is through with.
    cleared: usize,
    /// The region the last block went in.
    current: usize,
    /// How often the vCPUs were told to forget what had been removed ([`Books::told`]), plus 1.
    orders: u64,
    /// How many blocks [`Books::clear_out`] is through with since then.
    pub untold: usize,
    /// The pages they came from, and those of earlier ones, whose marks haven't been seen to. A page is there twice at times.
    waiting: Vec<u64>,
    told: Vec<u64>,
    /// The next pages of the living blocks that have a [`New::beyond`], by [`BlockId`].
    beyond: HashMap<u64, Packed, BuildHasherDefault<Mix>>,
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

    /// What a block without groups has beside its state's mode ([`CodeMode::ALONE`]).
    fn is_alone(self) -> bool {
        self.place & u64::from(CodeMode::ALONE) != 0
    }

    /// The state's.
    fn mode(self) -> u64 {
        unpack(self).mode.own().0.into()
    }

    /// The virtual page, the physical page and the mode.
    fn page(self) -> (u64, u64) {
        (self.pc >> 12, self.place & !u64::from(CodeMode::ALONE))
    }
}

thread_local! {
    static CLEARING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub static COPYING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// An experiment's (#4837), never for main: why blocks are made. By key, what took the last one away: 1 its bytes changed, 2 its region was the
/// oldest. The counts are by that (0: never there before), by copied or translated, and by the kernel's or a program's.
static GONE: std::sync::LazyLock<Mutex<HashMap<(u64, u64, u64), u8>>> = std::sync::LazyLock::new(Mutex::default);
static WHY: [[[std::sync::atomic::AtomicU64; 2]; 2]; 3] = [const { [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 2] }; 3];

/// The counts, as text.
pub fn why_made() -> String {
    let mut text = String::new();
    for (w, a) in ["new", "bytes changed", "evicted"].iter().zip(&WHY) {
        for (c, a) in ["translated", "copied"].iter().zip(a) {
            for (u, n) in ["program", "kernel"].iter().zip(a) {
                text += &format!(";{w} {c} {u}={}", n.load(std::sync::atomic::Ordering::Relaxed));
            }
        }
    }
    text
}

fn whole(p: Packed) -> (u64, u64, u64) {
    (p.pc, p.frame(), p.mode())
}

impl Books {
    pub fn new(id: CacheId, regions: Regions) -> Books {
        Books {
            id,
            index: Arc::new(Index::new(&regions)),
            // About a block for each.
            siblings: Arc::new(Siblings::new((REGIONS * regions.region_size() / 256) as usize)),
            copy: Copy::default(),
            regions,
            region: (0..REGIONS).map(|_| Region::default()).collect(),
            writer: Writer::default(),
            frames: HashMap::default(),
            pages: HashMap::default(),
            most_pages: PAGES,
            changes: 0,
            next_block: 0,
            linkable: BlockId(0),
            next_page: 1,
            evictions: 0,
            cleared: 0,
            current: 0,
            orders: 1,
            untold: 0,
            waiting: Vec::new(),
            told: Vec::new(),
            beyond: HashMap::default(),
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
    fn living(&self, id: BlockId) -> Option<(At, Living)> {
        let (r, i, b) = self.index.numbered(id).filter(|(.., b)| b.is_alive())?;
        let Record { outer, exits_at, incoming, exits, .. } = self.region[r].blocks[i];
        Some((At::new(r, i), Living { key: b.packed(), entry: b.entry(), outer, exits_at, incoming, exits }))
    }

    fn indexed(&self, at: At) -> index::Found<'_> {
        at.found(&self.index).expect("every block is in the index")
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

    /// Whether every region's arrays can take another block with `exits` exits. They always can, unless exits overlap.
    pub fn has_numbers(&self, exits: usize) -> bool {
        self.region.iter().all(|r| r.blocks.len() < MOST && r.exits.len() + exits < MOST && r.spots.len() < MOST)
    }

    /// Adds a block and returns its number. Nobody finds it before [`Books::publish`]. If it has an outer entry, its page has the
    /// number that is compared there ([`Books::keep_number`]).
    pub fn add(&mut self, new: &New<'_>) -> BlockId {
        let &New { key, entry, len, outer, page, beyond, exits, source_len, points, spots } = new;
        let id = BlockId(self.next_block);
        self.next_block = self.next_block.wrapping_add(1);
        let r = self.regions.region_of(entry) as usize;
        self.current = r;
        let at = At::new(r, self.region[r].blocks.len());
        let why = GONE.lock().unwrap_or_else(|e| e.into_inner()).get(&whole(key)).copied().unwrap_or(0);
        let copied = usize::from(spots.is_some() && beyond.is_none() && COPYING.get());
        WHY[usize::from(why)][copied][(key.pc >> 63) as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.index.add(&index::New { id, key, entry, len, page: outer.and(page), points });
        let next = std::mem::replace(&mut self.frame(key.frame()).first, at);
        let region = &mut self.region[r];
        region.blocks.push(Record {
            outer,
            exits_at: region.exits.len() as u32,
            spots_at: region.spots.len() as u32,
            movable: spots.is_some(),
            incoming: NONE,
            next,
            prev: NONE,
            exits: exits.len() as u16,
            source_len,
        });
        region.exits.extend_from_slice(exits);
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
        if let Some(next) = beyond {
            self.numbered(next).blocks += 1;
            self.beyond.insert(id.0.into(), next);
        }
        id
    }

    /// Whether the block is still up to date: the lines it was made from are marked as long as it lives, so every store to them goes
    /// through [`Books::remove_lines`] first.
    pub fn lives(&self, from: &Sibling) -> bool {
        self.indexed(from.at).is_alive()
    }

    /// Puts in `copy` what `from` was published with, and makes its code that of `to`'s address, with `page` for its page's number.
    ///
    /// `None` when it can't be copied, false when its code there would have another form. It is to be alive: [`Books::lives`].
    pub fn copy(&self, from: &mut Sibling, to: Packed, page: PageId, copy: &mut Copy) -> Option<bool> {
        let Sibling { at, code, .. } = from;
        let region = &self.region[at.region()];
        let b = region.blocks.get(at.index()).filter(|b| b.movable)?;
        let from = self.indexed(*at);
        // Without one it was made when the page had no number, or is a block without groups, which are few.
        let Some(outer) = b.outer else { return Some(false) };
        let (entry, pc) = (from.entry(), from.packed().pc);
        let by = to.pc.wrapping_sub(pc);
        copy.exits.clear();
        copy.ways.clear();
        for (exit, e) in (0..).zip(&region.exits[b.exits_at as usize..][..usize::from(b.exits)]) {
            let (at, stub) = (e.at - entry, e.stub - entry);
            let Some(field) = code.get_mut(at as usize..).and_then(|f| f.first_chunk_mut()) else { return Some(false) };
            *field = stub.wrapping_sub(at + 4).to_le_bytes();
            // The other kinds have none.
            let goes = matches!(e.kind, ExitKind::SamePage | ExitKind::OtherPage | ExitKind::Alone);
            let target = if goes { e.target.wrapping_add(by) } else { e.target };
            copy.exits.push(Exit::new(at, stub, e.kind, target));
            // A block without groups isn't copied.
            if let Some(next) = e.to.get().filter(|_| goes && e.kind != ExitKind::Alone) {
                copy.ways.push(Way { exit, key: unpack(Packed { pc: target, ..self.indexed(next).packed() }) });
            }
        }
        let end = region.blocks.get(at.index() + 1).map_or(region.spots.len(), |n| n.spots_at as usize);
        copy.spots.clear();
        copy.spots.extend_from_slice(&region.spots[b.spots_at as usize..end]);
        (copy.outer, copy.source_len) = (outer - entry, b.source_len);
        Some(move_to(code, copy.spots.iter().map(|&s| Spot::unpack(s)), pc, to.pc, page.0).is_some())
    }

    /// The page of a block with an outer entry.
    fn numbered(&mut self, key: Packed) -> &mut Page {
        self.pages.get_mut(&key.page()).expect("a page keeps its number as long as it has such a block")
    }

    /// The number that the next block gets: the code of all before it is stored.
    pub fn newest(&self) -> BlockId {
        BlockId(self.next_block)
    }

    /// Every CPU has serialized since the code of the blocks before `stored` was. Before which one that holds now: another may have
    /// got further.
    pub fn may_be_linked(&mut self, stored: BlockId) -> BlockId {
        if stored.is_after(self.linkable) {
            self.linkable = stored;
        }
        self.linkable
    }

    pub fn publish(&mut self, table: &Table, key: Packed, id: BlockId, entry: u32) {
        table.insert(&mut self.writer, key, Placed { id, entry });
    }

    /// Links an exit, if it can go to `to`.
    pub fn link(&mut self, Link { from, exit, to: target }: Link, host: &dyn Host) -> Linked {
        let (Some((f, from)), Some((t, to))) = (self.living(from), self.living(target)) else { return Linked::Never };
        if exit >= from.exits {
            return Linked::Never;
        }
        let e = At::new(f.region(), from.exits_at as usize + usize::from(exit));
        let was = *self.exit(e);
        if was.to != NONE {
            return if was.to == t { Linked::Done } else { Linked::Never };
        }
        let arrives = match was.kind {
            // The vCPU has this page, so it needs no check.
            ExitKind::SamePage | ExitKind::Alone
                if from.key.page() == to.key.page() && to.key.is_alone() == (was.kind == ExitKind::Alone) =>
            {
                Some(to.entry)
            }
            // No exit changes the mode: the interpreter does that.
            ExitKind::OtherPage if from.key.mode() == to.key.mode() => to.outer,
            _ => None,
        };
        let Some(arrives) = arrives.filter(|&a| was.target == to.key.pc && emu_x86math::patch(was.at.into(), a.into()).is_some()) else {
            return Linked::Never;
        };
        // The look that counts: `Cache::link`'s, without the lock, only spares most links this one.
        if !self.linkable.is_after(target) {
            return Linked::Later;
        }
        if let Some(n) = to.incoming.get() {
            self.exit(n).prev = e;
        }
        let exit = self.exit(e);
        (exit.to, exit.next, exit.prev) = (t, to.incoming, NONE);
        self.block(t).incoming = e;
        host.patch(Patch { of: self.id, at: was.at, to: arrives });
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

    /// Nobody finds the block or gets to it through a link any more, and its own links are taken back too. Else a block that is made again
    /// and again would leave one each time in the list of the block it goes on to, and removing that one would patch them all.
    /// Links from region `going` aren't patched: nobody runs them again.
    fn remove(&mut self, table: &Table, b: At, going: Option<usize>, host: &dyn Host) -> Range<u32> {
        let r = *self.block(b);
        let (key, id, gone) = {
            let b = self.indexed(b);
            (b.packed(), b.id(), b.entry()..b.entry() + b.len())
        };
        table.remove(&mut self.writer, key, id);
        GONE.lock().unwrap_or_else(|e| e.into_inner()).insert(whole(key), if CLEARING.get() { 2 } else { 1 });
        let mut e = r.incoming;
        while let Some(at) = e.get() {
            let of = self.id;
            let exit = self.exit(at);
            exit.to = NONE;
            e = exit.next;
            let patch = Patch { of, at: exit.at, to: exit.stub };
            if going != Some(at.region()) {
                host.patch(patch);
            }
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
        if let Some(next) = self.beyond.remove(&id.0.into()) {
            self.numbered(next).blocks -= 1;
        }
        self.block(b).incoming = NONE;
        for i in 0..usize::from(r.exits) {
            let e = At::new(b.region(), r.exits_at as usize + i);
            let Exit { at, stub, to, .. } = *self.exit(e);
            if to != NONE {
                self.unlink(e);
                if going != Some(b.region()) {
                    host.patch(Patch { of: self.id, at, to: stub });
                }
            }
        }
        self.index.bury(b.region(), b.index());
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

    /// Whether a living block was translated from the page.
    pub fn has_blocks(&self, frame: u64) -> bool {
        self.frames.get(&frame).is_some_and(|f| f.first != NONE)
    }

    /// Whether the oldest region has no block left that lookups find, by [`Books::clear_out`].
    pub fn is_cleared(&self) -> bool {
        self.cleared == self.region[self.regions.oldest() as usize].blocks.len()
    }

    /// Whether the oldest region is the next to go: all hold code, and the last half of the newest is left.
    pub fn is_crowded(&self) -> bool {
        let size = self.regions.region_size();
        let last = |r: usize| self.index.get(r, self.region[r].blocks.len().checked_sub(1)?);
        self.region.iter().all(|r| !r.blocks.is_empty())
            && last(self.current).is_some_and(|b| b.entry() + b.len() - self.current as u32 * size >= size / 2)
    }

    /// Takes the next `most` blocks of the oldest region out of every list. How many. When everyone is `stopped`, the region's own
    /// code isn't patched: nobody runs it again.
    pub fn clear_out(&mut self, table: &Table, most: usize, stopped: bool, host: &dyn Host) -> usize {
        let r = self.regions.oldest() as usize;
        CLEARING.set(true);
        let going = stopped.then_some(r);
        let from = self.cleared;
        let to = self.region[r].blocks.len().min(from.saturating_add(most));
        for i in from..to {
            if (i - from).is_multiple_of(TOGETHER) {
                let next = (i..to.min(i + TOGETHER)).map(|i| self.indexed(At::new(r, i)));
                table.touch(next.filter(|b| b.is_alive()).map(|b| b.packed()));
            }
            let b = self.indexed(At::new(r, i));
            let (key, alive) = (b.packed(), b.is_alive());
            if alive {
                if !self.owes(key.frame()) {
                    self.waiting.push(key.frame());
                }
                self.remove(table, At::new(r, i), going, host);
            }
            // One that made the host panic comes again.
            self.cleared = i + 1;
        }
        CLEARING.set(false);
        self.untold += self.cleared - from;
        self.cleared - from
    }

    /// Empties the oldest region, whose blocks are all cleared out. Which one it was.
    pub fn empty_oldest(&mut self) -> u32 {
        let oldest = self.regions.evict();
        let region = &mut self.region[oldest as usize];
        debug_assert_eq!(self.cleared, region.blocks.len());
        region.blocks.clear();
        region.exits.clear();
        region.spots.clear();
        self.index.clear(oldest as usize);
        self.cleared = 0;
        self.sweep_pages();
        self.evictions = self.evictions.wrapping_add(1);
        oldest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guest maps pages, jumps there, and nothing is ever translated.
    #[test]
    fn pages_without_blocks_cost_a_bounded_amount() {
        let mut b = Books::new(CacheId::new(), Regions::new(1 << 16).expect("room"));
        let key = |n: u64| Packed { pc: n << 12, place: (n % 7) << 24 | 0x4e };
        let new = |n| New {
            key: key(n),
            entry: n as u32 * 16,
            len: 16,
            outer: Some(0),
            page: Some(PageId(1)),
            beyond: None,
            exits: &[],
            source_len: 1,
            points: &[],
            spots: None,
        };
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
