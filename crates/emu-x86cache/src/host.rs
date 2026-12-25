//! What the cache asks of the runtime.

use crate::BlockId;

/// Point the displacement at offset `at` to offset `to`: one store of [`emu_x86math::patch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch {
    pub at: u32,
    pub to: u32,
}

/// The memory that holds the code, and the vCPUs' tables. The cache only says what to do to them.
///
/// `stored`, `patch`, `forget` and `close` are called with the cache's lock held, which is what keeps them in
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
    /// Stores a new block's code at offset `at`, where no thread can be, and in a chunk that no other vCPU writes in. Without the lock: others
    /// store theirs at the same time.
    fn write(&self, at: u32, code: &[u8]);
    /// The code of every block up to `id` is stored by now: the calling thread's own, and the others' as far as it knows by the lock. A vCPU
    /// looks at that before it serializes, to know what it has done so for.
    fn stored(&self, id: BlockId);
    /// The region that begins at offset `at` is about to go. A vCPU that went out of translated code from there may not go back to where it was.
    fn close(&self, at: u32);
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
