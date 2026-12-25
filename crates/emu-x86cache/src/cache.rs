//! The blocks: where each is, what it was translated from, and its links. Written by piece 6.

use std::marker::PhantomData;
use std::ops::Range;

use emu_x86gen::{Key, Point, Unit};

use crate::{Exclusive, Grace, Host, Inside, Waiting};

/// The number of a (virtual page, physical page, mode) that holds code. Never 0, never reused.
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

/// Why a block wasn't published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The guest may have written the bytes since they were watched: translate again, from [`Cache::watch`]
    /// on. Interpreting one instruction first makes sure that the vCPU gets on.
    Changed,
    /// No room: [`Cache::evict`], then publish again.
    Full,
    /// Not a block the cache can hold: interpret.
    Broken,
}

/// The first step of a translation is done: the lines are marked.
#[derive(Debug)]
#[must_use = "the bytes can't be read before `clear` and `Settling::wait`"]
pub struct Watched {
    _private: (),
}

/// The second: no vCPU has a write tag for the page. A store that used one may still be on its way.
#[derive(Debug)]
#[must_use = "the bytes can't be read before `wait`"]
pub struct Settling<'a> {
    _grace: PhantomData<&'a Grace>,
}

/// The third: every later store to the lines will be seen. Read the bytes now, not before.
#[derive(Debug)]
pub struct Source {
    _private: (),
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
    _private: (),
}

impl Cache {
    /// Room for `bytes` of code, for guest RAM that ends below page `ram_pages` and `cpus` vCPUs. `None` below
    /// 64 KiB.
    pub fn new(_bytes: u32, _ram_pages: usize, _cpus: usize) -> Option<Cache> {
        Some(Cache { _private: () })
    }

    /// The number of `key`'s page, a new one the first time. `None` once 2^32 - 1 have been given out. Not
    /// built yet: panics.
    pub fn page(&self, _key: &Key) -> Option<PageId> {
        unimplemented!("page numbers")
    }

    /// Not built yet: finds nothing.
    pub fn find(&self, _inside: &Inside<'_>, _key: &Key) -> Option<Block> {
        None
    }

    /// The first step of a translation: marks the lines it will read as code. Not built yet: panics.
    pub fn watch(&self, _frame: u64, _lines: u64) -> Watched {
        unimplemented!("watched pages")
    }

    /// The lines of the page that hold code.
    ///
    /// Not built yet: 0, which is true while [`Cache::watch`] can't mark any.
    pub fn watched(&self, _frame: u64) -> u64 {
        0
    }

    /// Runs `insert`, which gives a TLB entry a write tag for the page. False when the page holds code: then the
    /// caller takes the tag away again before it runs translated code.
    ///
    /// Not built yet: true, as no page holds code.
    #[must_use = "false: take the tag away again"]
    pub fn allow_writes(&self, _frame: u64, insert: impl FnOnce()) -> bool {
        insert();
        true
    }

    /// Finds room for `unit`, has `host` write it there and adds the block. The block that got there first
    /// if two threads raced. Not built yet: panics.
    pub fn publish(&self, _source: &Source, _key: &Key, _unit: &Unit, _host: &dyn Host) -> Result<BlockId, Refused> {
        unimplemented!("publishing a block")
    }

    /// Sends exit `exit` of `from` straight to `to`. False when it stays as it is: a block is gone, or the
    /// exit isn't one that can go there. Not built yet: false, as no block was published.
    pub fn link(&self, _from: BlockId, _exit: u16, _to: BlockId, _host: &dyn Host) -> bool {
        false
    }

    /// The guest or a device wrote these lines. Forgets their blocks. Not built yet: nothing to forget.
    pub fn written(&self, _frame: u64, _lines: u64, _host: &dyn Host) -> Removed {
        Removed { gone: Vec::new() }
    }

    /// Runs `write`, which stores to the `len` bytes at `at` of guest RAM, and forgets the blocks that were
    /// translated from them. For every store that isn't made through a write tag. Not built yet: nothing to forget.
    pub fn store<T>(&self, _at: u64, _len: u64, _host: &dyn Host, write: impl FnOnce() -> T) -> (T, Removed) {
        (write(), Removed { gone: Vec::new() })
    }

    /// Empties the oldest region. Not built yet: panics.
    pub fn evict(&self, _stopped: &Exclusive<'_>, _host: &dyn Host) -> Removed {
        unimplemented!("eviction")
    }

    /// The guest instruction and flags at a host offset. Not built yet: `None`.
    pub fn point(&self, _inside: &Inside<'_>, _host: u32) -> Option<(Key, Point)> {
        None
    }
}

impl Watched {
    /// The second step: takes every vCPU's write tags for the page away, unless there are none.
    pub fn clear<'a>(self, _cache: &Cache, _grace: &'a Grace, _cpu: Option<usize>, _host: &dyn Host) -> Settling<'a> {
        unimplemented!("watched pages")
    }
}

impl<'a> Settling<'a> {
    /// The third step, if it is over. Doesn't wait.
    pub fn done(self, _cache: &Cache) -> Result<Source, Settling<'a>> {
        unimplemented!("watched pages")
    }

    /// The third step: waits until no store can be on its way that used an old tag.
    pub fn wait(self, _cache: &Cache, _host: &dyn Host) -> Source {
        unimplemented!("watched pages")
    }
}

impl Removed {
    /// Where the blocks' code is.
    pub fn gone(&self) -> &[Range<u32>] {
        &self.gone
    }

    /// Once this has waited, no vCPU is in one of the blocks, or gets into one.
    pub fn start<'a>(&self, grace: &'a Grace, cpu: Option<usize>) -> Waiting<'a> {
        grace.start(cpu)
    }
}
