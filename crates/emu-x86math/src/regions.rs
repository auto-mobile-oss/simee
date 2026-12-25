//! Where blocks go in the code cache. It is cut into 16 regions, filled one after the other and
//! round again. When all of them hold code, the oldest is emptied whole.

/// How many regions the cache has.
pub const REGIONS: u32 = 16;
/// Every block starts at a multiple of this, so an offset in a block that is a multiple of 4 is one
/// in the cache too, which [`crate::patch`] needs.
pub const BLOCK_ALIGN: u32 = 16;

/// The regions that hold code: `live` of them, ending with `current`, which is being filled. Offsets
/// are in the cache.
#[derive(Clone, Copy, Debug)]
pub struct Regions {
    /// A region's length.
    size: u32,
    current: u32,
    /// The bytes of `current` that are taken.
    used: u32,
    live: u32,
}

/// What [`Regions::place`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// The block goes at this offset.
    At(u32),
    /// Every region holds code: [`Regions::evict`] first.
    Full,
    /// No region will ever hold it: it is empty, or longer than a region.
    Never,
}

impl Regions {
    /// An empty cache of `bytes` bytes. Regions are whole pages, so up to 64 KiB less one byte at the
    /// end stay unused; `None` below 64 KiB.
    pub fn new(bytes: u32) -> Option<Regions> {
        let size = bytes / 65536 * 4096;
        if size == 0 { None } else { Some(Regions { size, current: 0, used: 0, live: 1 }) }
    }

    /// Takes `len` bytes for a block.
    pub fn place(&mut self, len: u32) -> Placement {
        if len == 0 || len > self.size {
            return Placement::Never;
        }
        let whole = (len + (BLOCK_ALIGN - 1)) / BLOCK_ALIGN * BLOCK_ALIGN;
        if whole <= self.size - self.used {
            let at = self.current * self.size + self.used;
            self.used += whole;
            return Placement::At(at);
        }
        if self.live == REGIONS {
            return Placement::Full;
        }
        self.current = (self.current + 1) % REGIONS;
        self.live += 1;
        self.used = whole;
        Placement::At(self.current * self.size)
    }

    /// The region whose blocks were placed first.
    pub fn oldest(&self) -> u32 {
        (self.current + REGIONS + 1 - self.live) % REGIONS
    }

    /// Empties the oldest region and returns its number. The caller has forgotten its blocks, and
    /// the links into them, before the next [`Regions::place`].
    pub fn evict(&mut self) -> u32 {
        let oldest = self.oldest();
        if self.live == 1 {
            self.used = 0;
        } else {
            self.live -= 1;
        }
        oldest
    }

    /// The region that holds offset `at`.
    pub fn region_of(&self, at: u32) -> u32 {
        at / self.size
    }

    /// The bytes of the newest region that are taken.
    pub fn used(&self) -> u32 {
        self.used
    }

    /// Whether every region holds code, so that the oldest is the next to go.
    pub fn is_full(&self) -> bool {
        self.live == REGIONS
    }

    /// The length of a region: region `r` starts at `r` times this.
    pub fn region_size(&self) -> u32 {
        self.size
    }
}
