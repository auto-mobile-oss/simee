//! What the cache asks of the runtime.

/// Point the displacement at offset `at` to offset `to`: one store of [`emu_x86math::patch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch {
    pub at: u32,
    pub to: u32,
}

/// The memory that holds the code, and the vCPUs' tables. The cache only says what to do to them.
///
/// `write`, `read`, `patch`, `serialize` and `forget` are called with the cache's lock held, which is what keeps them in
/// order: a link stored after the cache forgot its target would lead into freed code. They don't call the
/// cache or wait for a vCPU.
pub trait Host {
    /// Stores a new block's code at offset `at`, where no thread can be.
    fn write(&self, at: u32, code: &[u8]);
    /// The code at offset `at`, of a block that is there, with the patches made to it.
    fn read(&self, at: u32, into: &mut [u8]);
    fn patch(&self, patch: Patch);
    /// Returns when no thread can still run what was there before the last `write` or `patch`: each has executed a
    /// serializing instruction since.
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
