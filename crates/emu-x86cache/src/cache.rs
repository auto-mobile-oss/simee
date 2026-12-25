//! The blocks: where each is, what it was translated from, and its links.
//!
//! [`Cache::find`] and the lines of RAM are read without a lock ([`crate::table`], [`crate::lines`]). Everything that changes
//! holds one lock, never while it waits for a vCPU. What has to be done to the code and the vCPUs' jump caches is done
//! by [`Host`] under the same lock, so it happens in the order the cache decided it.

use std::ops::Range;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::{Acquire, Release};
use std::sync::{Mutex, MutexGuard, PoisonError};

use emu_x86gen::{Key, Moves, Point, Unit};
use emu_x86math::{BLOCK_ALIGN, Placement, Previous, Regions, START, encode_point, find_point, line_mask, page_piece};

use crate::books::{At, Books, Copy, Exit, New, pack};
use crate::lines::Lines;
use crate::table::{Packed, Table};
use crate::{Exclusive, Grace, Host, Inside, Waiting};

/// The number of a (virtual page, physical page, mode) that holds code. Never 0, never reused.
///
/// A page without blocks can lose its number, and gets another one the next time. The old one may still be in a vCPU's table
/// of current numbers. That does no harm: it is no other page's, so it equals nothing that a block compares it with. The
/// vCPU fails the check, looks the block up, and asks [`Cache::page`] for the number it has now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// A published block. `entry` is its offset in the cache.
///
/// It may be run until the vCPU that found it polls or leaves translated code, no longer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub id: BlockId,
    pub entry: u32,
}

/// How many evictions there had been: whether somebody else has made room since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evictions(u32);

/// Why a block wasn't published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The guest may have written the bytes since they were watched, or the page has another number by now: translate again, from
    /// [`Cache::page`] and [`Cache::watch`] on. Interpreting one instruction first makes sure that the vCPU gets on.
    Changed,
    /// No room: [`Cache::evict`] with this, then publish again.
    Full(Evictions),
    /// Not a block the cache can hold: interpret.
    Broken,
}

/// What [`Cache::copy`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copied {
    /// The block, a copy or one that was there already.
    Block(Block),
    /// There is no living block of the same code, or no room: translate it.
    Nothing,
    /// There is one, but at this address its code has another form: translate it.
    Unfit,
}

/// The first step of a translation is done: the lines are marked.
#[derive(Debug)]
#[must_use = "the bytes can't be read before `clear` and `Settling::wait`"]
pub struct Watched {
    source: Source,
    /// Somebody may have a write tag for the page, or a store on its way that used one. It doesn't matter
    /// whether the page was marked before: whoever did that may still be waiting.
    tagged: bool,
}

/// The second: no vCPU has a write tag for the page. A store that used one may still be on its way.
#[derive(Debug)]
#[must_use = "the bytes can't be read before `wait`"]
pub struct Settling<'a> {
    source: Source,
    waiting: Option<Waiting<'a>>,
}

/// The third: every later store to the lines will be seen. Read the bytes now, not before.
#[derive(Debug)]
pub struct Source {
    frame: u64,
    lines: u64,
    /// The cache's count of changes when the lines were marked.
    changes: u64,
}

/// Blocks that are gone from the cache. Another vCPU may be in one until it polls.
#[derive(Debug)]
#[must_use = "another vCPU may still be in these blocks: `start`"]
pub struct Removed {
    gone: Vec<Range<u32>>,
}

/// Which blocks exist, where, and what links to what. Holds no code and touches none: [`Host`] does. Every
/// method may be called from any thread.
///
/// `lines` has a bit for each 64-byte line of a page, the first line's lowest. `frame` is a physical
/// page's address.
#[derive(Debug)]
pub struct Cache {
    table: Table,
    lines: Lines,
    books: Mutex<Books>,
    /// See [`Cache::removals`].
    removals: AtomicU64,
    cpus: usize,
}

/// The pages and their lines that the `len` bytes at `at` touch.
fn pieces(mut at: u64, mut len: u64) -> impl Iterator<Item = (u64, u64)> {
    std::iter::from_fn(move || {
        let n = page_piece(at, len);
        let piece = (at & !0xfff, line_mask(at, n));
        at = at.wrapping_add(n);
        len -= n;
        (n > 0).then_some(piece)
    })
}

/// A unit's exits, with offsets from its start, or `None` when one can't be patched. Until it is linked, an exit
/// goes where the unit's own displacement points: to its stub in the same unit.
fn exits(unit: &Unit) -> Option<Vec<Exit>> {
    let len = unit.code.len() as u32;
    let one = |e: &emu_x86gen::Exit| {
        let bytes = unit.code.get(e.at as usize..)?.first_chunk()?;
        let stub = u32::try_from(i64::from(e.at) + 4 + i64::from(i32::from_le_bytes(*bytes))).ok()?;
        (e.at.is_multiple_of(4) && stub < len).then(|| Exit::new(e.at, stub, e.kind, e.target))
    };
    unit.exits.iter().map(one).collect()
}

fn points(unit: &Unit) -> Option<Vec<u8>> {
    let (mut bytes, mut prev) = (Vec::with_capacity(unit.points.len() * 3), START);
    for &p in &unit.points {
        bytes.extend_from_slice(encode_point(prev, p).ok()?.as_slice());
        prev = Previous::of(p);
    }
    Some(bytes)
}

impl Cache {
    /// Room for `bytes` of code, for guest RAM that ends below page `ram_pages` and `cpus` vCPUs. `None` below
    /// 64 KiB.
    pub fn new(bytes: u32, ram_pages: usize, cpus: usize) -> Option<Cache> {
        let books = Books::new(Regions::new(bytes)?);
        let table = Table::new((bytes / BLOCK_ALIGN) as usize);
        Some(Cache { table, lines: Lines::new(ram_pages), books: Mutex::new(books), removals: AtomicU64::new(0), cpus })
    }

    fn books(&self) -> MutexGuard<'_, Books> {
        self.books.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The number of `key`'s page, a new one the first time, and when it lost its old one ([`PageId`]). `None` once 2^32 - 1
    /// have been given out: such a page's blocks have no [`Unit::outer`], and no other page links to them.
    pub fn page(&self, key: &Key) -> Option<PageId> {
        self.books().page(pack(key)?)
    }

    /// Takes no lock.
    pub fn find(&self, _inside: &Inside<'_>, key: &Key) -> Option<Block> {
        self.table.find(pack(key)?)
    }

    /// The first step of a translation: marks the lines it will read as code. More than it ends up using
    /// do little harm: the first store to one of those unmarks it.
    ///
    /// # Panics
    /// When `lines` is empty or `frame` isn't a page's address. Without a mark nothing keeps vCPUs from setting new write tags,
    /// so the page would be taken for settled when it isn't.
    pub fn watch(&self, frame: u64, lines: u64) -> Watched {
        assert!(lines != 0 && frame.is_multiple_of(4096), "watching lines {lines:#x} of {frame:#x}");
        let mut books = self.books();
        books.frame(frame);
        self.lines.mark(frame, lines);
        Watched { source: Source { frame, lines, changes: books.changes }, tagged: self.lines.tagged(frame) }
    }

    /// The lines of the page that hold code, and maybe some that did or that a translator reads. All, past the end of RAM.
    pub fn watched(&self, frame: u64) -> u64 {
        self.lines.get(frame)
    }

    /// Runs `insert`, which gives a TLB entry a write tag for the page. False when the page holds code: then the
    /// caller takes the tag away again before it runs translated code.
    ///
    /// A vCPU may use a tag only between [`Grace::enter`] and its next [`Inside::point`] or the end of [`Inside`]: the check and the
    /// store that relies on it are both in there. That is all [`Settling::wait`] waits for. After a `point` the tag has to be checked again.
    /// Every other store goes through [`Cache::store`], those that the vCPU's own thread makes outside included.
    ///
    /// After it got a tag, a vCPU may go on in the block it is in only if [`Cache::find`] still has that block: see [`Cache::store`].
    #[must_use = "false: take the tag away again"]
    pub fn allow_writes(&self, frame: u64, insert: impl FnOnce()) -> bool {
        self.lines.allow_writes(frame, insert)
    }

    /// Finds room for `unit`, has `host` write it there and adds the block. The block that got there first
    /// if two threads raced. `page` is what [`Cache::page`] said, and what `unit` compares at its [`Unit::outer`]; any time may have passed since.
    ///
    /// With `moves`, what the generator said of this very unit, [`Cache::copy`] can use it for other addresses.
    pub fn publish(
        &self,
        source: &Source,
        key: &Key,
        page: Option<PageId>,
        unit: &Unit,
        moves: Option<&Moves>,
        host: &dyn Host,
    ) -> Result<BlockId, Refused> {
        let packed = pack(key).ok_or(Refused::Broken)?;
        let lines = line_mask(key.pc, unit.source_len.into());
        let whole = page_piece(key.pc, unit.source_len.into()) == u64::from(unit.source_len);
        let len = u32::try_from(unit.code.len()).map_err(|_| Refused::Broken)?;
        let mut exits = exits(unit).ok_or(Refused::Broken)?;
        let points = points(unit).ok_or(Refused::Broken)?;
        let spots: Option<Vec<u32>> = moves.filter(|m| !m.pinned).and_then(|m| m.spots.iter().map(|s| s.pack()).collect());
        let fits = lines != 0 && whole && exits.len() <= usize::from(u16::MAX) && unit.outer.is_none_or(|o| o < len);
        if !fits || source.frame != key.frame || lines & !source.lines != 0 || unit.outer.is_some() && page.is_none() {
            return Err(Refused::Broken);
        }

        let mut books = self.books();
        if books.frames.get(&key.frame).is_none_or(|f| f.changed > source.changes) {
            return Err(Refused::Changed);
        }
        // A slow store that found no mark, because it looked before this translator set them, may have changed the bytes after they were
        // read. It will see the marks, but only after others can see what it stored. One that isn't counted here either finds the marks at
        // its first look, and waits for the lock before it stores, or was over before, and `changed` tells.
        if self.lines.is_being_stored_to(key.frame) {
            return Err(Refused::Changed);
        }
        if let Some(b) = self.table.find(packed) {
            return Ok(b.id);
        }
        if !books.has_numbers(exits.len()) {
            return Err(Refused::Broken);
        }
        // Somebody asked after the page had lost this number. With two in use, vCPUs would fail one block's check or the other's.
        if unit.outer.is_some() && !page.is_some_and(|p| books.keep_number(packed, p)) {
            return Err(Refused::Changed);
        }
        let entry = match books.regions.place(len) {
            Placement::At(at) => at,
            Placement::Full => return Err(Refused::Full(Evictions(books.evictions))),
            Placement::Never => return Err(Refused::Broken),
        };
        let outer = unit.outer.map(|o| entry + o);
        let new = New { key: packed, entry, len, outer, source_len: unit.source_len, exits: &[], points: &points, spots: spots.as_deref() };
        Ok(self.add(&mut books, new, &mut exits, &unit.code, host))
    }

    /// Copies a living block of the same guest code, made for another virtual address, to `key`'s. The code of a library is translated once
    /// for each process otherwise: each has it at an address of its own.
    ///
    /// The result is what the generator would have made, byte for byte ([`emu_x86gen::moved`]). The vCPU can stay inside, and no byte of
    /// the guest's is read: this is one step under the lock. A living block's lines are marked, all vCPUs' write tags for the page were gone
    /// before it was published, and a store to the lines takes the lock and removes it before anything lands. So the block is up to date
    /// here, and a store that comes in between waits, and then finds the copy as well.
    pub fn copy(&self, _inside: &Inside<'_>, key: &Key, host: &dyn Host) -> Copied {
        let Some(packed) = pack(key) else { return Copied::Nothing };
        let mut books = self.books();
        if let Some(b) = self.table.find(packed) {
            return Copied::Block(b);
        }
        let Some(sibling) = books.sibling(packed) else { return Copied::Nothing };
        let Some(page) = books.page(packed) else { return Copied::Nothing };
        let mut copy = std::mem::take(&mut books.copy);
        let did = self.copy_from(&mut books, sibling, packed, page, &mut copy, host);
        books.copy = copy;
        did
    }

    fn copy_from(&self, books: &mut Books, from: At, key: Packed, page: PageId, copy: &mut Copy, host: &dyn Host) -> Copied {
        if !books.copy(from, key, page, host, copy) {
            return Copied::Unfit;
        }
        let len = copy.code.len() as u32;
        if !books.has_numbers(copy.exits.len()) {
            return Copied::Nothing;
        }
        // When it is full, whoever translates the block evicts.
        let Placement::At(entry) = books.regions.place(len) else { return Copied::Nothing };
        let outer = Some(entry + copy.outer);
        let Copy { code, exits, source_len, points, spots, .. } = copy;
        let new = New { key, entry, len, outer, source_len: *source_len, exits: &[], points, spots: Some(spots) };
        let id = self.add(books, new, exits, code, host);
        Copied::Block(Block { id, entry })
    }

    /// Adds a block, whose exits have offsets from its start still, writes its code and lets it be found.
    fn add(&self, books: &mut Books, new: New<'_>, exits: &mut [Exit], code: &[u8], host: &dyn Host) -> BlockId {
        let (key, entry) = (new.key, new.entry);
        for e in &mut *exits {
            e.at += entry;
            e.stub += entry;
        }
        let id = books.add(&New { exits, ..new });
        host.write(entry, code);
        // A CPU that ran the code that was here may still have some of it, fetched ahead. After new code is stored, and before a CPU
        // runs it, that CPU has to serialize (SDM volume 3A, "Handling Self- and Cross-Modifying Code"). `evict` did so too, but
        // before the store. Nobody finds the block until this is done.
        if books.is_reused(entry) {
            host.serialize();
        }
        // Release: who finds the block finds its code.
        books.publish(&self.table, key, id, entry);
        id
    }

    /// Sends exit `exit` of `from` straight to `to`. False when it stays as it is: a block is gone, the exit
    /// goes elsewhere already, or it isn't one that can go there.
    pub fn link(&self, from: BlockId, exit: u16, to: BlockId, host: &dyn Host) -> bool {
        self.books().link(from, exit, to, host)
    }

    /// The guest or a device wrote these lines. Forgets their blocks. `frame` as for [`Cache::watch`].
    ///
    /// When it returns, no link or lookup leads to one, and every vCPU will forget it before it next runs
    /// translated code. [`Removed::start`] waits for those that are running now.
    pub fn written(&self, frame: u64, lines: u64, host: &dyn Host) -> Removed {
        assert!(frame.is_multiple_of(4096), "{frame:#x} isn't a page");
        let mut books = self.books();
        if !books.frames.contains_key(&frame) {
            return Removed { gone: Vec::new() };
        }
        // Refuses every translator that marked the page before now, whose bytes may be the old ones.
        books.change(frame);
        let gone = books.remove_lines(&self.table, frame, lines, host);
        if !gone.is_empty() {
            self.make_forget(host);
        }
        // Only now: a vCPU that stores to these lines and finds no mark goes on at once, and may run them.
        self.unmark(&mut books, frame, !lines);
        Removed { gone }
    }

    /// Removed blocks stay in no vCPU's reach: not through a link it already fetched, nor through its own tables.
    fn make_forget(&self, host: &dyn Host) {
        host.serialize();
        (0..self.cpus).for_each(|c| host.forget(c));
        // Release: who sees it gets to none of them. And before `unmark`: who finds a page without marks sees it.
        self.removals.fetch_add(1, Release);
    }

    /// Another number after each time that blocks were forgotten. While it is the one from before a [`Cache::find`], a vCPU that ran
    /// that block and went on from there is in a block that [`Cache::still_has`], as far as somebody who got a write tag has to know.
    pub fn removals(&self) -> u64 {
        self.removals.load(Acquire)
    }

    /// Leaves only the marks in `lines`, and none when the page has no block: nobody would take them away.
    ///
    /// A mark may stay on a line whose blocks are gone while the page has others. It keeps nothing from the page that they don't,
    /// and the first store to the line takes it away.
    fn unmark(&self, books: &mut Books, frame: u64, lines: u64) {
        let used = books.has_blocks(frame);
        if !used {
            books.changes += 1;
            books.frames.remove(&frame);
        }
        self.lines.keep(frame, if used { lines } else { 0 });
    }

    /// Runs `write`, which stores to the `len` bytes at `at` of guest RAM, and forgets the blocks that were
    /// translated from them. For every store that isn't made through a write tag; after a device's, `write` can be empty.
    ///
    /// The blocks go before the store, and none is published from the page until this is done, so nobody finds one once the new bytes can
    /// be seen. Then the marks are read again, for a translator that read the bytes in between.
    ///
    /// **A vCPU that made the store from inside a block looks that block up again** ([`Cache::find`]), and goes on in it only
    /// if it is still there: x86 runs the new bytes from the next instruction on. [`Removed::gone`] doesn't answer that. The block may have
    /// been forgotten before, by [`Cache::retire`] or another vCPU's store, and then this store finds nothing to forget.
    pub fn store<T>(&self, at: u64, len: u64, host: &dyn Host, write: impl FnOnce() -> T) -> (T, Removed) {
        let mut removed = Removed { gone: Vec::new() };
        let mut check = |frame, lines, marks| {
            if marks & lines != 0 {
                removed.gone.extend(self.written(frame, lines, host).gone);
            }
        };
        pieces(at, len).for_each(|(f, _)| self.lines.begin_store(f));
        pieces(at, len).for_each(|(f, l)| check(f, l, self.lines.get(f)));
        let value = write();
        pieces(at, len).for_each(|(f, l)| check(f, l, self.lines.get_after_store(f)));
        pieces(at, len).for_each(|(f, _)| self.lines.end_store(f));
        (value, removed)
    }

    /// Forgets up to `most` blocks of the region that goes next, once the newest is half full, and returns how
    /// many. Nobody has to stop for it, and what it did [`Cache::evict`] needn't do while everyone is stopped.
    /// Meant for whoever published a block: say 500 at every 250th.
    ///
    /// Who is in one of the blocks may stay until its next poll: their code isn't wrong, and stays where it is. But nobody
    /// watches the bytes any more, and that is why every vCPU that stores from inside a block, or gets a write tag there, looks
    /// the block up again: [`Cache::store`].
    pub fn retire(&self, most: usize, host: &dyn Host) -> usize {
        let mut books = self.books();
        if books.is_crowded() { self.clear_out(&mut books, most, false, host) } else { 0 }
    }

    fn clear_out(&self, books: &mut Books, most: usize, stopped: bool, host: &dyn Host) -> usize {
        let (blocks, frames) = books.clear_out(&self.table, most, stopped, host);
        if blocks > 0 || stopped {
            self.make_forget(host);
        }
        for frame in frames {
            if !books.has_blocks(frame) {
                self.unmark(books, frame, 0);
            }
        }
        blocks
    }

    /// How many evictions there have been, for an [`Cache::evict`] that no [`Refused::Full`] asks for.
    pub fn evictions(&self) -> Evictions {
        Evictions(self.books().evictions)
    }

    /// Empties the oldest region, unless there was another eviction since `seen`: of the vCPUs that found the cache full at
    /// once, the first makes room for all.
    ///
    /// Nobody is in translated code, nobody has a block (it is found and run inside), and whoever enters next
    /// forgets its tables first. So nobody can get to the region's old code when new code is written there.
    pub fn evict(&self, _stopped: &Exclusive<'_>, seen: Evictions, host: &dyn Host) -> Removed {
        let mut books = self.books();
        if books.evictions != seen.0 {
            return Removed { gone: Vec::new() };
        }
        self.clear_out(&mut books, usize::MAX, true, host);
        let start = books.empty_oldest() * books.regions.region_size();
        Removed { gone: std::iter::once(start..start + books.regions.region_size()).collect() }
    }

    /// The guest instruction and flags at a host offset. `inside` since before the vCPU was there: the offset is
    /// another block's once this one was evicted.
    pub fn point(&self, _inside: &Inside<'_>, host: u32) -> Option<(Key, Point)> {
        let books = self.books();
        let (key, entry, points) = books.at_host(host)?;
        Some((key, find_point(points, host - entry).ok()??))
    }

    /// The block whose code holds a host offset: whose exit it is that a vCPU left through. `inside` as for [`Cache::point`].
    /// It may have been forgotten since; [`Cache::link`] then does nothing.
    pub fn block_at(&self, _inside: &Inside<'_>, host: u32) -> Option<BlockId> {
        self.books().id_at(host)
    }

    /// Whether [`Cache::find`] still has the block whose code holds a host offset: whether a vCPU that is in it may go on after a
    /// store of its own or a new write tag ([`Cache::store`]). `inside` as for [`Cache::point`].
    pub fn still_has(&self, _inside: &Inside<'_>, host: u32) -> bool {
        self.books().is_alive_at(host)
    }
}

/// A block that [`Cache::copy`] would have copied when it was looked up.
#[cfg(feature = "tear")]
#[derive(Clone, Copy, Debug)]
pub struct Sibling(At);

/// The bug the `x86-copies` model plants: a copy in two steps, with the lock released between them. The block may be dead by the second.
/// The vCPU stays inside from one to the other, so the block's region isn't emptied.
#[cfg(feature = "tear")]
impl Cache {
    pub fn sibling(&self, _inside: &Inside<'_>, key: &Key) -> Option<Sibling> {
        self.books().sibling(pack(key)?).map(Sibling)
    }

    pub fn copy_of(&self, _inside: &Inside<'_>, sibling: Sibling, key: &Key, host: &dyn Host) -> Copied {
        let Some(packed) = pack(key) else { return Copied::Nothing };
        let mut books = self.books();
        if let Some(b) = self.table.find(packed) {
            return Copied::Block(b);
        }
        let Some(page) = books.page(packed) else { return Copied::Nothing };
        self.copy_from(&mut books, sibling.0, packed, page, &mut Copy::default(), host)
    }
}

impl Watched {
    /// The second step: takes every vCPU's write tags for the page away, unless there are none. `cpu` as for
    /// [`Grace::start`].
    pub fn clear<'a>(self, cache: &Cache, grace: &'a Grace, cpu: Option<usize>, host: &dyn Host) -> Settling<'a> {
        let waiting = self.tagged.then(|| {
            (0..cache.cpus).for_each(|c| host.clear_write_tags(c, self.source.frame));
            grace.start(cpu)
        });
        Settling { source: self.source, waiting }
    }

    /// The bug the `x86-first-translation` model plants: the page was watched already, so nobody waits.
    #[cfg(feature = "tear")]
    pub fn trust(self) -> Source {
        self.source
    }
}

impl<'a> Settling<'a> {
    /// The third step, if it is over. Doesn't wait, and pokes nobody: the caller has poked each vCPU in [`Settling::left`] once,
    /// or a vCPU that has no reason to poll holds it up for long.
    pub fn done(mut self, cache: &Cache) -> Result<Source, Settling<'a>> {
        if self.waiting.as_mut().is_some_and(|w| !w.done()) {
            return Err(self);
        }
        Ok(if self.waiting.is_some() { self.settled(cache) } else { self.source })
    }

    /// The third step: waits until no store can be on its way that used an old tag.
    pub fn wait(mut self, cache: &Cache, host: &dyn Host) -> Source {
        match self.waiting.take() {
            None => self.source,
            Some(w) => {
                w.wait(&|c| host.poke(c));
                self.settled(cache)
            }
        }
    }

    /// The vCPUs it still waits for: for who calls [`Settling::done`], those to poke.
    pub fn left(&self) -> impl Iterator<Item = usize> {
        self.waiting.iter().flat_map(Waiting::left)
    }

    fn settled(self, cache: &Cache) -> Source {
        let books = cache.books();
        // Unless marks were taken away meanwhile, and with them what kept vCPUs from setting new tags.
        if books.frames.get(&self.source.frame).is_some_and(|f| f.changed <= self.source.changes) {
            cache.lines.untagged(self.source.frame);
        }
        self.source
    }
}

impl Removed {
    /// Where the blocks' code is.
    pub fn gone(&self) -> &[Range<u32>] {
        &self.gone
    }

    /// Once this has waited, no vCPU is in one of the blocks, or gets into one.
    pub fn start<'a>(&self, grace: &'a Grace, cpu: Option<usize>) -> Waiting<'a> {
        if self.gone.is_empty() { grace.nobody() } else { grace.start(cpu) }
    }
}
