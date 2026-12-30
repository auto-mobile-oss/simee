//! The blocks: where each is, what it was translated from, and its links.
//!
//! [`Cache::find`], what is asked about a host offset, and the lines of RAM are read without a lock ([`crate::table`], [`crate::index`],
//! [`crate::lines`]). Everything that changes
//! holds one lock, never while it waits for a vCPU. What has to be done to the code and the vCPUs' jump caches is done
//! by [`Host`] under the same lock, so it happens in the order the cache decided it.

use std::ops::Range;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

use emu_x86gen::{Key, Moves, Point, Unit};
use emu_x86math::{BLOCK_ALIGN, Placement, Previous, Regions, START, encode_point, line_mask, page_piece};

use crate::books::{Books, Copy, Exit, New, Sibling, pack};
use crate::host::made_here;
use crate::index::{Found, Index};
use crate::lines::Lines;
use crate::once::Once;
use crate::siblings::Siblings;
use crate::table::{Packed, Placed, Table};
use crate::{CacheId, Exclusive, Grace, Host, Inside, NewCode, Timed, Wait, Waiting};

/// The number of a (virtual page, physical page, mode) that holds code. Never 0, never reused.
///
/// A page without blocks can lose its number, and gets another one the next time. The old one may still be in a vCPU's table
/// of current numbers. That does no harm: it is no other page's, so it equals nothing that a block compares it with. The
/// vCPU fails the check, looks the block up, and asks [`Cache::page`] for the number it has now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

impl BlockId {
    /// Whether this block was published after `other`. (Not when 2^31 others came between.)
    pub fn is_after(self, other: BlockId) -> bool {
        self.0.wrapping_sub(other.0) as i32 > 0
    }
}

made_here! {
/// A published block. `entry` is its offset in the cache. Only a [`Cache`] makes one.
///
/// It may be run until the vCPU that found it polls or leaves translated code, no longer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    of: CacheId,
    id: BlockId,
    entry: u32,
}
}

impl Block {
    pub fn of(self) -> CacheId {
        self.of
    }

    pub fn id(self) -> BlockId {
        self.id
    }

    /// Its offset in the cache.
    pub fn entry(self) -> u32 {
        self.entry
    }
}

/// How many evictions there had been: whether somebody else has made room since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evictions(u32);

/// Exit `exit` of `from`, to go straight to `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub from: BlockId,
    pub exit: u16,
    pub to: BlockId,
}

/// What [`Cache::link`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Linked {
    /// The exit goes there now.
    Done,
    /// It stays as it is: a block is gone, the exit goes elsewhere already, or it isn't one that can go there.
    Never,
    /// It stays as it is until a [`Cache::link_all`]: `to` is too new.
    Later,
}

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

/// Where the exit of a copy goes, whose original's is linked: somebody took that way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Way {
    pub exit: u16,
    /// The original's goes to a block of the same code. In another page it is a guess: this address space may have something else there.
    pub key: Key,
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
    /// Somebody may have a write tag for the page, or a store on its way that used one or [`Cache::allow_store`]. It doesn't matter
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
#[derive(Debug, Default)]
#[must_use = "another vCPU may still be in these blocks: `start`"]
pub struct Removed {
    gone: Vec<Range<u32>>,
    told: bool,
}

/// How many blocks [`Cache::retire`] takes out before the vCPUs are told, who then forget all of their jump caches.
const TELL: usize = 500;

/// Which blocks exist, where, and what links to what. Holds no code and touches none: [`Host`] does. Every
/// method may be called from any thread.
///
/// `lines` has a bit for each 64-byte line of a page, the first line's lowest. `frame` is a physical
/// page's address.
#[derive(Debug)]
pub struct Cache {
    id: CacheId,
    bytes: u32,
    claimed: AtomicBool,
    table: Table,
    lines: Lines,
    books: Mutex<Books>,
    /// The one that `books` adds to.
    index: Arc<Index>,
    /// And the hints it adds to.
    siblings: Arc<Siblings>,
    /// See [`Cache::removals`].
    removals: AtomicU64,
    /// What `removals` was before somebody waited for every vCPU: nobody is in a block that was removed by then.
    settled: AtomicU64,
    /// What `books` has for [`Books::may_be_linked`], or had: [`Cache::link`].
    linkable: AtomicU32,
    cpus: usize,
    once: Once,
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
    let len = unit.code().len() as u32;
    let one = |e: &emu_x86gen::Exit| {
        let bytes = unit.code().get(e.at as usize..)?.first_chunk()?;
        let stub = u32::try_from(i64::from(e.at) + 4 + i64::from(i32::from_le_bytes(*bytes))).ok()?;
        (e.at.is_multiple_of(4) && stub < len).then(|| Exit::new(e.at, stub, e.kind, e.target))
    };
    unit.exits().iter().map(one).collect()
}

fn points(unit: &Unit) -> Option<Vec<u8>> {
    let (mut bytes, mut prev) = (Vec::with_capacity(unit.points().len() * 3), START);
    for &p in unit.points() {
        bytes.extend_from_slice(encode_point(prev, p).ok()?.as_slice());
        prev = Previous::of(p);
    }
    Some(bytes)
}

impl Cache {
    /// Room for `bytes` of code, for guest RAM that ends below page `ram_pages` and `cpus` vCPUs. `None` below
    /// 64 KiB.
    pub fn new(bytes: u32, ram_pages: usize, cpus: usize) -> Option<Cache> {
        let id = CacheId::new();
        let books = Books::new(id, Regions::new(bytes)?);
        let table = Table::new((bytes / BLOCK_ALIGN) as usize);
        let (index, siblings) = (books.index.clone(), books.siblings.clone());
        Some(Cache {
            id,
            bytes,
            claimed: AtomicBool::new(false),
            table,
            lines: Lines::new(ram_pages),
            books: Mutex::new(books),
            index,
            siblings,
            removals: AtomicU64::new(0),
            settled: AtomicU64::new(0),
            linkable: AtomicU32::new(0),
            cpus,
            once: Once::new(cpus),
        })
    }

    pub fn id(&self) -> CacheId {
        self.id
    }

    /// For the memory that is to hold this cache's code, and for one only: which cache it is and its size. `None` when it was asked before.
    /// With two, a block would name a place in both.
    pub fn claim(&self) -> Option<(CacheId, u32)> {
        (!self.claimed.swap(true, Relaxed)).then_some((self.id, self.bytes))
    }

    fn block(&self, Placed { id, entry }: Placed) -> Block {
        Block { of: self.id, id, entry }
    }

    fn books(&self) -> MutexGuard<'_, Books> {
        match self.books.try_lock() {
            Ok(books) => books,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let _waits = Timed::begun(Wait::Lock);
                self.books.lock().unwrap_or_else(PoisonError::into_inner)
            }
        }
    }

    /// The number of `key`'s page, a new one the first time, and when it lost its old one ([`PageId`]). `None` once 2^32 - 1
    /// have been given out: such a page's blocks have no [`Unit::outer`], and no other page links to them.
    pub fn page(&self, key: &Key) -> Option<PageId> {
        self.books().page(pack(key)?)
    }

    /// [`Cache::page`] for the page of a block that was just found, without the lock if the block compares the number. If it is gone by now,
    /// that may be the page's last one ([`PageId`]).
    pub fn page_of(&self, _inside: &Inside<'_>, block: Block) -> Option<PageId> {
        let found = self.index.of(Placed { id: block.id, entry: block.entry })?;
        found.page().or_else(|| self.books().page(found.packed()))
    }

    /// Takes no lock.
    pub fn find(&self, _inside: &Inside<'_>, key: &Key) -> Option<Block> {
        self.table.find(pack(key)?).map(|b| self.block(b))
    }

    /// The first step of a translation: marks the lines it will read as code. More than it ends up using
    /// do little harm: the first store to one of those unmarks it.
    ///
    /// # Panics
    /// When `lines` is empty or `frame` isn't a page's address. Without a mark nothing keeps vCPUs from setting new write tags,
    /// so the page would be taken for settled when it isn't.
    pub fn watch(&self, frame: u64, lines: u64) -> Watched {
        self.watch_in(&mut self.books(), frame, lines)
    }

    /// [`Cache::watch`] for the page of a block that is to be translated, and [`Cache::page`], in one hold of the lock.
    pub fn watch_for(&self, key: &Key, lines: u64) -> (Watched, Option<PageId>) {
        let mut books = self.books();
        let page = pack(key).and_then(|k| books.page(k));
        (self.watch_in(&mut books, key.frame, lines), page)
    }

    fn watch_in(&self, books: &mut Books, frame: u64, lines: u64) -> Watched {
        assert!(lines != 0 && frame.is_multiple_of(4096), "watching lines {lines:#x} of {frame:#x}");
        books.frame(frame);
        self.lines.mark(frame, lines);
        let tagged = self.lines.tagged(frame) || self.once.is_allowed(frame, lines);
        Watched { source: Source { frame, lines, changes: books.changes }, tagged }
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
    /// Every other store goes through [`Cache::store`], those that the vCPU's own thread makes outside included, or [`Cache::allow_store`].
    ///
    /// After it got a tag, a vCPU may go on in the block it is in only if [`Cache::find`] still has that block: see [`Cache::store`].
    #[must_use = "false: take the tag away again"]
    pub fn allow_writes(&self, frame: u64, insert: impl FnOnce()) -> bool {
        self.lines.allow_writes(frame, insert)
    }

    /// Whether the vCPU that is inside may store to the `len` bytes at `at` as if it had a write tag, once: none of their lines
    /// holds code, though others of the page may. False too for a store to two pages.
    ///
    /// The store is made before the vCPU's next [`Inside::point`], its next `allow_store` and [`Cache::store_is_over`]. As after a new
    /// tag, it may go on in its block only if [`Cache::still_has`] that.
    #[must_use = "false: the store is for `store`"]
    pub fn allow_store(&self, inside: &Inside<'_>, at: u64, len: u64) -> bool {
        let frame = at & !0xfff;
        len != 0 && page_piece(at, len) == len && self.once.allow(inside.cpu(), frame, line_mask(at, len), || self.lines.get(frame))
    }

    /// Before the vCPU's next `point`, or its leaving. A translator would wait for it without need.
    pub fn store_is_over(&self, inside: &Inside<'_>) {
        self.once.over(inside.cpu());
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
        self.publish_any(source, key, page, None, unit, moves, host)
    }

    /// [`Cache::publish`] for a block that compares the next page's number each time it runs. The page keeps the number as long as the
    /// block is there: with another one the block would never do its work again.
    ///
    /// It is never copied: at another address another page may come next, and nobody watches the next page's bytes for it.
    pub fn publish_across(
        &self,
        source: &Source,
        key: &Key,
        page: Option<PageId>,
        (next, id): (&Key, PageId),
        unit: &Unit,
        host: &dyn Host,
    ) -> Result<BlockId, Refused> {
        self.publish_any(source, key, page, Some((pack(next).ok_or(Refused::Broken)?, id)), unit, None, host)
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_any(
        &self,
        source: &Source,
        key: &Key,
        page: Option<PageId>,
        beyond: Option<(Packed, PageId)>,
        unit: &Unit,
        moves: Option<&Moves>,
        host: &dyn Host,
    ) -> Result<BlockId, Refused> {
        let packed = pack(key).ok_or(Refused::Broken)?;
        let lines = line_mask(key.pc, unit.source_len().into());
        let whole = page_piece(key.pc, unit.source_len().into()) == u64::from(unit.source_len());
        let len = u32::try_from(unit.code().len()).map_err(|_| Refused::Broken)?;
        let mut exits = exits(unit).ok_or(Refused::Broken)?;
        let points = points(unit).ok_or(Refused::Broken)?;
        let spots: Option<Vec<u32>> = moves.filter(|m| !m.is_pinned()).and_then(|m| m.spots().iter().map(|s| s.pack()).collect());
        let fits = lines != 0 && whole && exits.len() <= usize::from(u16::MAX) && unit.outer().is_none_or(|o| o < len);
        if !fits || source.frame != key.frame || lines & !source.lines != 0 || unit.outer().is_some() && page.is_none() {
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
        if unit.outer().is_some() && !page.is_some_and(|p| books.keep_number(packed, p)) {
            return Err(Refused::Changed);
        }
        if let Some((next, number)) = beyond {
            // One can take the other's away, if both pages are without blocks. There is room for both then.
            let own = unit.outer().and(page).is_none_or(|p| books.keep_number(next, number) && books.keep_number(packed, p));
            if !own || !books.keep_number(next, number) {
                return Err(Refused::Changed);
            }
        }
        let entry = match books.regions.place(len) {
            Placement::At(at) => at,
            Placement::Full => return Err(Refused::Full(Evictions(books.evictions))),
            Placement::Never => return Err(Refused::Broken),
        };
        // The place stays empty then, so that this ends with the region.
        if !books.index.has_room(entry, points.len()) {
            return Err(Refused::Broken);
        }
        let outer = unit.outer().map(|o| entry + o);
        let source_len = unit.source_len();
        let (beyond, spots) = (beyond.map(|(next, _)| next), spots.as_deref());
        let new = New { key: packed, entry, len, outer, page, beyond, source_len, exits: &[], points: &points, spots };
        Ok(self.add(&mut books, new, &mut exits, unit.code(), host))
    }

    /// Copies a living block of the same guest code, made for another virtual address, to `key`'s. The code of a library is translated once
    /// for each process otherwise: each has it at an address of its own.
    ///
    /// The result is what the generator would have made, byte for byte ([`emu_x86gen::moved`]). The vCPU can stay inside, and no byte of
    /// the guest's is read. Two steps: the block is found and its code read without the lock, and under it, if it still lives, moved and
    /// published. A living block's lines are marked, all vCPUs' write tags for the page were gone before it was published, and a store to
    /// the lines takes the lock and removes it before anything lands. So the block is up to date in the second step, and with it what the
    /// first one read, since only its links change. A store that comes later finds the copy as well.
    pub fn copy(&self, inside: &Inside<'_>, key: &Key, host: &dyn Host) -> Copied {
        self.copy_ways(inside, key, host, &mut Vec::new())
    }

    /// [`Cache::copy`], and adds to `ways` where the original's links lead, if it made a copy.
    pub fn copy_ways(&self, inside: &Inside<'_>, key: &Key, host: &dyn Host, ways: &mut Vec<Way>) -> Copied {
        let Some(packed) = pack(key) else { return Copied::Nothing };
        if let Some(b) = self.table.find(packed) {
            return Copied::Block(self.block(b));
        }
        self.find_sibling(inside, packed, host).map_or(Copied::Nothing, |s| self.copy_sibling(inside, s, packed, host, true, ways))
    }

    /// The first step: a block of the same guest code as `key`'s, at another address. Its region isn't emptied while the vCPU is inside.
    pub(crate) fn find_sibling(&self, _inside: &Inside<'_>, key: Packed, host: &dyn Host) -> Option<Sibling> {
        let same = |k: Packed| k.place == key.place && k.pc % 4096 == key.pc % 4096;
        let (at, from) =
            self.siblings.of(key).find_map(|at| Some((at, at.found(&self.index).filter(|b| b.is_alive() && same(b.packed()))?)))?;
        let mut code = vec![0; from.len() as usize];
        // It is stored: that comes before the record.
        host.read(from.entry(), &mut code);
        let mut points = Vec::new();
        from.points(&mut points)?;
        Some(Sibling { at, code, points })
    }

    /// The second. `check` is false for a bug that a Tear model plants.
    pub(crate) fn copy_sibling(
        &self,
        _inside: &Inside<'_>,
        mut from: Sibling,
        key: Packed,
        host: &dyn Host,
        check: bool,
        ways: &mut Vec<Way>,
    ) -> Copied {
        let mut books = self.books();
        if let Some(b) = self.table.find(key) {
            return Copied::Block(self.block(b));
        }
        if check && !books.lives(&from) {
            return Copied::Nothing;
        }
        let Some(page) = books.page(key) else { return Copied::Nothing };
        let mut copy = std::mem::take(&mut books.copy);
        let did = match books.copy(&mut from, key, page, &mut copy) {
            None => Copied::Nothing,
            Some(false) => Copied::Unfit,
            Some(true) => self.add_copy(&mut books, &from, key, page, &mut copy, host),
        };
        if matches!(did, Copied::Block(_)) {
            ways.extend_from_slice(&copy.ways);
        }
        books.copy = copy;
        did
    }

    fn add_copy(&self, books: &mut Books, from: &Sibling, key: Packed, page: PageId, copy: &mut Copy, host: &dyn Host) -> Copied {
        let (code, points) = (&from.code, &from.points);
        let len = code.len() as u32;
        if !books.has_numbers(copy.exits.len()) {
            return Copied::Nothing;
        }
        // When it is full, whoever translates the block evicts.
        let Placement::At(entry) = books.regions.place(len) else { return Copied::Nothing };
        if !books.index.has_room(entry, points.len()) {
            return Copied::Nothing;
        }
        let outer = Some(entry + copy.outer);
        let Copy { exits, source_len, spots, .. } = copy;
        let (page, source_len) = (Some(page), *source_len);
        let new = New { key, entry, len, outer, page, beyond: None, source_len, exits: &[], points, spots: Some(spots) };
        let id = self.add(books, new, exits, code, host);
        if let Some(from) = from.at.found(&self.index) {
            host.copied(id, from.key());
        }
        Copied::Block(self.block(Placed { id, entry }))
    }

    /// Adds a block, whose exits have offsets from its start still, writes its code and lets it be found.
    fn add(&self, books: &mut Books, new: New<'_>, exits: &mut [Exit], code: &[u8], host: &dyn Host) -> BlockId {
        let (key, entry) = (new.key, new.entry);
        for e in &mut *exits {
            e.at += entry;
            e.stub += entry;
        }
        // Before the block's record, whose count is stored with release: a copy reads the code of any block it sees one of, and an old hint
        // may name this one already. And before the table, below, with release too: who finds the block finds its code, and that `Host::write`
        // said so. Whether its CPU has old bytes of it, fetched ahead, is what the vCPU sees to then.
        host.write(NewCode { of: self.id, id: books.newest(), at: entry, code });
        let id = books.add(&New { exits, ..new });
        books.publish(&self.table, key, id, entry);
        id
    }

    /// Sends an exit straight to another block, if every CPU may run that one.
    ///
    /// Who goes through a link hasn't looked its target up, and so has had no reason to serialize since that code was stored
    /// ([`Host::write`]). So all have to, between the store and the link. One [`Host::serialize`] does for every block from before it, and
    /// that is why links to newer ones wait until there are some.
    ///
    /// Most ask for a block that was just made, and are told [`Linked::Later`] without the lock. So is one that can never be made: that
    /// comes out when it is asked for again, or in [`Cache::link_all`].
    pub fn link(&self, link: Link, host: &dyn Host) -> Linked {
        // Relaxed is enough, as nothing is read or done because of this number but to wait. A link that is made too early leads a CPU into
        // old bytes, and no value here can bring that about: `Books::link` looks again, under the lock, at the number that is only
        // raised under it, after every CPU has serialized. An old value here has a link wait that needn't any more.
        if !BlockId(self.linkable.load(Relaxed)).is_after(link.to) {
            return Linked::Later;
        }
        self.books().link(link, host)
    }

    /// The links that had to wait: has every CPU serialize, and then makes those that still can be. How many it made.
    pub fn link_all(&self, links: &[Link], host: &dyn Host) -> usize {
        let stored = self.books().newest();
        // Without the lock. It takes the time of a few translations.
        host.serialize();
        let mut books = self.books();
        self.linkable.store(books.may_be_linked(stored).0, Relaxed);
        links.iter().filter(|&&link| books.link(link, host) == Linked::Done).count()
    }

    /// The guest or a device wrote these lines. Forgets their blocks. `frame` as for [`Cache::watch`].
    ///
    /// When it returns, no link or lookup leads to one, and every vCPU will forget it before it next runs
    /// translated code. [`Removed::start`] waits for those that are running now.
    pub fn written(&self, frame: u64, lines: u64, host: &dyn Host) -> Removed {
        assert!(frame.is_multiple_of(4096), "{frame:#x} isn't a page");
        let mut books = self.books();
        if !books.frames.contains_key(&frame) {
            return Removed::default();
        }
        // Refuses every translator that marked the page before now, whose bytes may be the old ones.
        books.change(frame);
        let gone = books.remove_lines(&self.table, frame, lines, host);
        // Also when `retire` took this page's blocks out before, and there is nothing left for this store to find.
        let told = books.owes(frame);
        if told {
            self.tell(&mut books, host);
        }
        // Only now: a vCPU that stores to these lines and finds no mark goes on at once, and may run them.
        self.unmark(&mut books, frame, !lines);
        Removed { gone, told }
    }

    /// Removed blocks stay in no vCPU's reach, through its own tables or a link that its CPU fetched before that was taken away: it
    /// serializes when it forgets.
    fn make_forget(&self, host: &dyn Host) {
        (0..self.cpus).for_each(|c| host.forget(c));
        // Release: who sees it gets to none of them. And before `unmark`: who finds a page without marks sees it.
        self.removals.fetch_add(1, Release);
    }

    /// Has the vCPUs forget every block that was removed until now.
    fn tell(&self, books: &mut Books, host: &dyn Host) {
        self.make_forget(host);
        books.told();
    }

    /// The next question about a host offset is by a vCPU that doesn't see the newest blocks yet.
    #[cfg(test)]
    pub(crate) fn fall_behind(&self) {
        self.index.behind.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// [`Cache::link`]'s look without the lock lets every link pass.
    #[cfg(test)]
    pub(crate) fn hurry_links(&self) {
        self.linkable.store(i32::MAX as u32, Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn tell_now(&self, host: &dyn Host) {
        self.tell(&mut self.books(), host);
    }

    /// Another number after each time that blocks were forgotten. While it is the one from before a [`Cache::find`], a vCPU that ran
    /// that block and went on from there is in a block that [`Cache::still_has`], as far as somebody who got a write tag has to know.
    pub fn removals(&self) -> u64 {
        self.removals.load(Acquire)
    }

    /// Returns once no vCPU can be in a block that was removed until now, whoever removed it: a store that found nothing to remove may come
    /// right after one that did, and that still waits. `cpu` and `poke` as for [`Grace::wait`].
    pub fn settle(&self, grace: &Grace, cpu: Option<usize>, poke: &dyn Fn(usize)) {
        let removals = self.removals();
        if self.settled.load(Acquire) < removals {
            grace.wait(cpu, poke);
            // Release: whoever sees it, and doesn't wait, sees what those vCPUs did in the blocks.
            self.settled.fetch_max(removals, Release);
        }
    }

    /// Leaves only the marks in `lines`, and none when the page has no block: nobody would take them away. Who then
    /// finds the page without marks has been told to forget its blocks.
    ///
    /// A mark may stay on a line whose blocks are gone while the page has others. It keeps nothing from the page that they don't,
    /// and the first store to the line takes it away.
    fn unmark(&self, books: &mut Books, frame: u64, lines: u64) {
        debug_assert!(!books.owes(frame), "a vCPU may go on to a block of {frame:#x} that nobody watches any more");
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
        let mut removed = Removed::default();
        let mut check = |frame, lines, marks| {
            if marks & lines != 0 {
                let more = self.written(frame, lines, host);
                removed.gone.extend(more.gone);
                removed.told |= more.told;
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
    /// Meant for whoever published a block: say 8 at every 4th. That is one short hold of the lock at a time. Many in a row would keep the
    /// others out as one long one does: who unlocks and locks again gets there before who has to wake up first.
    ///
    /// Who is in one of the blocks may stay until its next poll: their code isn't wrong, and stays where it is. But nobody
    /// watches the bytes any more, and that is why every vCPU that stores from inside a block, or gets a write tag there, looks
    /// the block up again: [`Cache::store`].
    ///
    /// The vCPUs are told once for `TELL` blocks. Until then the blocks' pages keep their marks, and a store to one of them tells the vCPUs
    /// itself.
    pub fn retire(&self, most: usize, host: &dyn Host) -> usize {
        // An experiment's (#4837).
        static HOW: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let tell = *HOW.get_or_init(|| std::env::var("EMU_X86_TELL").ok().and_then(|n| n.parse().ok()).unwrap_or(TELL));
        self.retire_and_tell(most, tell, host)
    }

    fn retire_and_tell(&self, most: usize, tell: usize, host: &dyn Host) -> usize {
        let mut books = self.books();
        // Those from before, so that this hold does only so much of each.
        self.unwatch(&mut books, most);
        if !books.is_crowded() {
            return 0;
        }
        let blocks = books.clear_out(&self.table, most, false, host);
        if books.untold >= tell || books.untold > 0 && books.is_cleared() {
            self.tell(&mut books, host);
        }
        blocks
    }

    /// Sees to up to `most` pages whose blocks were retired: takes the marks of those that have none left.
    fn unwatch(&self, books: &mut Books, most: usize) {
        for frame in books.take_told(most) {
            // Another block of it may have been retired since, and then it comes again.
            if books.frames.contains_key(&frame) && !books.has_blocks(frame) && !books.owes(frame) {
                self.unmark(books, frame, 0);
            }
        }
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
            return Removed::default();
        }
        books.clear_out(&self.table, usize::MAX, true, host);
        // Whoever enters next forgets its tables, though none of these blocks may have been found any more.
        self.tell(&mut books, host);
        self.unwatch(&mut books, usize::MAX);
        let start = books.empty_oldest() * books.regions.region_size();
        Removed { gone: std::iter::once(start..start + books.regions.region_size()).collect(), told: true }
    }

    /// The block whose code holds a host offset that a vCPU is at, or left from.
    fn at_host(&self, host: u32) -> Option<Found<'_>> {
        // It may have come by a link and see nothing yet of what was stored before that. Who had the lock last saw to it.
        self.index.at_host(host).or_else(|| {
            let _books = self.books();
            self.index.at_host(host)
        })
    }

    /// The guest instruction and flags at a host offset. `inside` since before the vCPU was there: the offset is
    /// another block's once this one was evicted.
    pub fn point(&self, _inside: &Inside<'_>, host: u32) -> Option<(Key, Point)> {
        let found = self.at_host(host)?;
        Some((found.key(), found.point(host)?))
    }

    /// What the block is of whose code holds a host offset, forgotten or not: for a report. [`Cache::point`] has nothing to say of a block
    /// without points. `inside` as for that.
    pub fn key_at(&self, _inside: &Inside<'_>, host: u32) -> Option<Key> {
        self.at_host(host).map(|b| b.key())
    }

    /// The block whose code holds a host offset: whose exit it is that a vCPU left through. `inside` as for [`Cache::point`].
    /// It may have been forgotten since; [`Cache::link`] then does nothing.
    pub fn block_at(&self, _inside: &Inside<'_>, host: u32) -> Option<BlockId> {
        self.at_host(host).map(|b| b.id())
    }

    /// Whether [`Cache::find`] still has the block whose code holds a host offset: whether a vCPU that is in it may go on after a
    /// store of its own or a new write tag ([`Cache::store`]). `inside` as for [`Cache::point`].
    ///
    /// It answers for the moment when the caller last read [`Cache::removals`], or a later one.
    pub fn still_has(&self, _inside: &Inside<'_>, host: u32) -> bool {
        self.at_host(host).is_some_and(|b| b.is_alive())
    }
}

/// What the Tear models take apart, and the bugs they plant.
#[cfg(feature = "tear")]
impl Cache {
    /// [`Cache::retire`], but the vCPUs are told once for `tell` blocks.
    pub fn retire_some(&self, most: usize, tell: usize, host: &dyn Host) -> usize {
        self.retire_and_tell(most, tell, host)
    }

    /// The bug `store-without-order`, after a retirement: a store to a page of its blocks gives no order.
    pub fn forgo_orders(&self) {
        self.books().forgo_orders();
    }

    /// The bug `marks-before-order`, after a retirement: the pages that have no block left lose their marks before the vCPUs are told.
    pub fn unmark_early(&self) {
        let mut books = self.books();
        for frame in books.take_waiting() {
            if books.frames.contains_key(&frame) && !books.has_blocks(frame) {
                books.changes += 1;
                books.frames.remove(&frame);
                self.lines.keep(frame, 0);
            }
        }
    }

    /// The bug `alive-after-unmark`: blocks that are removed from here on stay alive for [`Cache::still_has`], until this is called again
    /// with false.
    pub fn bury_late(&self, late: bool) {
        self.index.bury_late(late);
    }
}

/// [`Cache::copy`]'s two steps, for the `x86-copies` model, which lets others get between them. The vCPU stays inside from one to the other.
#[cfg(feature = "tear")]
impl Cache {
    pub fn sibling(&self, inside: &Inside<'_>, key: &Key, host: &dyn Host) -> Option<Sibling> {
        self.find_sibling(inside, pack(key)?, host)
    }

    /// The bug that the model plants: without `check` nobody looks whether the block still lives.
    pub fn copy_of(&self, inside: &Inside<'_>, sibling: Sibling, key: &Key, host: &dyn Host, check: bool) -> Copied {
        pack(key).map_or(Copied::Nothing, |key| self.copy_sibling(inside, sibling, key, host, check, &mut Vec::new()))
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
    /// Whether the vCPUs were told to forget blocks, so that one may still be in there until its next poll: [`Removed::start`] is to be
    /// waited for. Also without anything in [`Removed::gone`], when [`Cache::retire`] took the blocks and left it to this store to tell.
    pub fn has_told(&self) -> bool {
        self.told
    }

    /// Where the blocks' code is. Empty doesn't mean that nobody has to be waited for: [`Removed::has_told`].
    pub fn gone(&self) -> &[Range<u32>] {
        &self.gone
    }

    /// Once this has waited, no vCPU is in one of the blocks, or gets into one, but for where a call in one comes back: a vCPU may have
    /// put that address on its return stack just before it polled. The code there only compares the guest's address, and goes on through
    /// an exit or the jump cache. Neither leads to a block that is gone. [`Cache::evict`] has the stack emptied before other code is there.
    pub fn start<'a>(&self, grace: &'a Grace, cpu: Option<usize>) -> Waiting<'a> {
        if self.has_told() { grace.start(cpu) } else { grace.nobody() }
    }
}
