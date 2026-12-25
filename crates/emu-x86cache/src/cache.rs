//! The blocks: where each is, what it was translated from, and its links. Written by piece 6.

use emu_x86gen::{Key, Point, Unit};

use crate::Exclusive;

/// The number of a (virtual page, physical page, mode) that holds code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// A published block. `entry` is its offset in the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub id: BlockId,
    pub entry: u32,
}

/// Point the displacement at offset `at` to offset `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch {
    pub at: u32,
    pub to: u32,
}

/// Which blocks exist, where, and what links to what. Holds no code and touches none. Every method may be called
/// from any thread.
///
/// `lines` has a bit for each 64-byte line of a page, the first line's lowest. `frame` is a physical
/// page's address.
#[derive(Debug)]
pub struct Cache {
    _private: (),
}

impl Cache {
    /// Room for `bytes` of code, for `ram_pages` pages of guest RAM and `cpus` vCPUs.
    pub fn new(_bytes: u32, _ram_pages: usize, _cpus: usize) -> Cache {
        Cache { _private: () }
    }

    /// The number of `key`'s page, a new one the first time. Not built yet: panics.
    pub fn page(&self, _key: &Key) -> PageId {
        unimplemented!("page numbers")
    }

    /// Not built yet: finds nothing.
    pub fn find(&self, _key: &Key) -> Option<Block> {
        None
    }

    /// Marks the lines as code. True when the page had none: then clear write tags and wait for grace before reading it.
    ///
    /// Not built yet: panics.
    pub fn watch(&self, _frame: u64, _lines: u64) -> bool {
        unimplemented!("watched pages")
    }

    /// The lines of the page that hold code; 0 lets a TLB entry have a write tag.
    ///
    /// Not built yet: 0, which is true while [`Cache::watch`] can't mark any.
    pub fn watched(&self, _frame: u64) -> u64 {
        0
    }

    /// Space for `len` bytes, or `None` when a region has to be evicted first. Not built yet: `None`.
    pub fn place(&self, _cpu: usize, _len: u32) -> Option<u32> {
        None
    }

    /// Adds the block whose code is now at `at`. The block that got there first if two raced.
    ///
    /// Not built yet: panics.
    pub fn publish(&self, _key: &Key, _at: u32, _unit: &Unit) -> Block {
        unimplemented!("publishing a block")
    }

    /// `None` when either block is gone. Not built yet: `None`, as no block was published.
    pub fn link(&self, _from: BlockId, _exit: u16, _to: BlockId) -> Option<Patch> {
        None
    }

    /// The guest or a device wrote these lines. Forgets their blocks; apply the patches, then serialize.
    ///
    /// Not built yet: nothing to forget.
    pub fn written(&self, _frame: u64, _lines: u64) -> Vec<Patch> {
        Vec::new()
    }

    /// Empties the oldest region. Only while every vCPU is out of translated code.
    ///
    /// Not built yet: panics.
    pub fn evict(&self, _stopped: &Exclusive<'_>) -> Vec<Patch> {
        unimplemented!("eviction")
    }

    /// The guest instruction and flags at a host offset. Not built yet: `None`.
    pub fn point(&self, _host: u32) -> Option<(Key, Point)> {
        None
    }
}
