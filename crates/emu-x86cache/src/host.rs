//! What the cache asks of the runtime.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use emu_x86gen::Key;

use crate::BlockId;

/// Declares a struct whose fields only this crate can set, so that a value of it is one that this crate made: the runtime runs what it says
/// without a look. With the feature `forge`, which only tests turn on, the fields are public.
macro_rules! made_here {
    ($(#[$about:meta])* pub struct $name:ident $(<$life:lifetime>)? { $($(#[$field_about:meta])* $field:ident: $type:ty,)* }) => {
        #[cfg(not(feature = "forge"))]
        $(#[$about])*
        pub struct $name $(<$life>)? { $($(#[$field_about])* pub(crate) $field: $type,)* }

        #[cfg(feature = "forge")]
        $(#[$about])*
        pub struct $name $(<$life>)? { $($(#[$field_about])* pub $field: $type,)* }
    };
}
pub(crate) use made_here;

/// Which cache something is of: an offset says nothing in the code memory of another. No two in the process are equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheId(NonZeroU64);

impl CacheId {
    /// Another one than all before.
    #[allow(clippy::new_without_default)]
    pub fn new() -> CacheId {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        CacheId(NonZeroU64::new(NEXT.fetch_add(1, Ordering::Relaxed)).expect("fewer than 2^64 caches"))
    }

    /// Not 0.
    pub fn number(self) -> u64 {
        self.0.get()
    }
}

made_here! {
/// Point the displacement at offset `at` to offset `to`: one store of [`emu_x86math::patch`]. Only a [`Cache`](crate::Cache) makes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch {
    of: CacheId,
    at: u32,
    to: u32,
}
}

impl Patch {
    pub fn of(self) -> CacheId {
        self.of
    }

    pub fn at(self) -> u32 {
        self.at
    }

    pub fn to(self) -> u32 {
        self.to
    }
}

made_here! {
/// A block's code, which goes at offset `at`, where no thread can be. Only a [`Cache`](crate::Cache) makes one: the bytes are the generator's.
#[derive(Clone, Copy, Debug)]
pub struct NewCode<'a> {
    of: CacheId,
    id: BlockId,
    at: u32,
    code: &'a [u8],
}
}

impl<'a> NewCode<'a> {
    pub fn of(&self) -> CacheId {
        self.of
    }

    pub fn id(&self) -> BlockId {
        self.id
    }

    pub fn at(&self) -> u32 {
        self.at
    }

    pub fn code(&self) -> &'a [u8] {
        self.code
    }
}

/// The memory that holds the code, and the vCPUs' tables. The cache only says what to do to them.
///
/// `write`, `patch` and `forget` are called with the cache's lock held, which is what keeps them in
/// order: a link stored after the cache forgot its target would lead into freed code. They don't call the
/// cache or wait for a vCPU.
///
/// **A CPU may have old bytes of the code**, fetched ahead, until it serializes: after new code is stored, and before a CPU runs it, that CPU
/// has to execute a serializing instruction (SDM volume 3A, 11.1.3, "Handling Self- and Cross-Modifying Code"). So a vCPU does that on its way
/// into translated code when
/// - it found a block ([`Cache::find`](crate::Cache::find)) that was written after it last did,
/// - it took the order to [`Host::forget`], or
/// - there was a [`Host::serialize`] since, or it is on another CPU: that call may have passed it by while it slept.
pub trait Host {
    /// Stores a new block's code, and then takes note that the code of every block up to this one is stored: a vCPU looks at that before
    /// it serializes, to know what it has done so for.
    fn write(&self, new: NewCode<'_>);
    /// The code at offset `at`, of a block that is there. Called without the lock: a field that is patched meanwhile is as before or after.
    ///
    /// These bytes come back in a [`NewCode`], for a copy of the block, and nothing can tell whether they are the ones that were stored.
    fn read(&self, at: u32, into: &mut [u8]);
    /// Block `id` is a copy of the living block of `from`: for a report of what went wrong. Called with the lock held.
    fn copied(&self, _id: BlockId, _from: Key) {}
    fn patch(&self, patch: Patch);
    /// Returns when no thread can run what was there before the last `write` or `patch`: each that is in translated code has executed a
    /// serializing instruction since, and any other will before it goes in. Not called with the lock held: it takes a while.
    fn serialize(&self);
    /// Asks vCPU `cpu` to drop its jump cache and its stack of return addresses, before it next runs translated
    /// code and at its next poll: a bit in its request word.
    fn forget(&self, cpu: usize);
    /// Clears vCPU `cpu`'s write tags for the page at `frame`, in both tables and the stack entry.
    fn clear_write_tags(&self, cpu: usize, frame: u64);
    /// Makes vCPU `cpu` take its next poll: another bit in its request word. It comes once for each wait, so the vCPU takes the bit only
    /// with an [`Inside::point`](crate::Inside::point) after it, and does what that says.
    fn poke(&self, cpu: usize);
}
