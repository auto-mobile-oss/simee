//! Where a vCPU's blocks go: in a chunk of a region that is its own, so that it places them and copies their code
//! without asking the others.

use crate::regions::{BLOCK_ALIGN, Placement, Regions};

/// The length of a chunk, but for the last one of a region, which can be shorter. No block is longer.
pub const CHUNK: u32 = 65536;

/// A piece of a region that one vCPU fills, block after block. Offsets are in the cache.
#[derive(Clone, Copy, Debug)]
pub struct Chunk {
    /// Where the next block goes.
    next: u32,
    end: u32,
}

/// What [`Regions::chunk`] found.
#[derive(Clone, Copy, Debug)]
pub enum Taken {
    /// It has room for the block.
    Chunk(Chunk),
    /// Every region holds code: [`Regions::evict`] first.
    Full,
    /// No chunk will ever hold the block: it is empty, or longer than a chunk or a region.
    Never,
}

impl Chunk {
    /// One without room.
    pub const EMPTY: Chunk = Chunk { next: 0, end: 0 };

    /// Where a block of `len` bytes goes if it is the next. `None` when it is empty or there is no room for it. Nothing is
    /// taken before [`Chunk::keep`], so a block that isn't published after all costs nothing.
    pub fn place(&self, len: u32) -> Option<u32> {
        if len == 0 || len > self.end - self.next { None } else { Some(self.next) }
    }

    /// Takes the place [`Chunk::place`] gave for `len` bytes. Nothing when it gave none.
    pub fn keep(&mut self, len: u32) {
        if len <= self.end - self.next {
            self.next += (len + (BLOCK_ALIGN - 1)) / BLOCK_ALIGN * BLOCK_ALIGN;
        }
    }

    /// The bytes that are left.
    pub fn left(&self) -> u32 {
        self.end - self.next
    }
}

impl Regions {
    /// Takes a chunk for a vCPU whose next block has `len` bytes. What is left of a region that is too short for the block stays
    /// unused.
    pub fn chunk(&mut self, len: u32) -> Taken {
        if len == 0 || len > CHUNK || len > self.region_size() {
            return Taken::Never;
        }
        let left = self.region_size() - self.used();
        let room = if len <= left { left } else { self.region_size() };
        let take = if room < CHUNK { room } else { CHUNK };
        match self.place(take) {
            Placement::At(at) => Taken::Chunk(Chunk { next: at, end: at + take }),
            Placement::Full => Taken::Full,
            Placement::Never => Taken::Never,
        }
    }

    /// The number of the chunk that holds offset `at`. Chunks are numbered through all regions, [`Regions::chunks_each`] in each.
    pub fn chunk_of(&self, at: u32) -> u32 {
        let size = self.region_size();
        at / size * self.chunks_each() + at % size / CHUNK
    }

    /// How many chunks a region has.
    pub fn chunks_each(&self) -> u32 {
        (self.region_size() + (CHUNK - 1)) / CHUNK
    }
}
