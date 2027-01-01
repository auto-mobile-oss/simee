//! The jump cache of a view: entries of a guest address and the host's, looked up by the address's
//! word number.

/// Entries of a jump cache.
pub const JUMPS: u32 = 512;

/// The entry of a jump cache for the guest address `pc`.
pub fn jump_index(pc: u64) -> u32 {
    ((pc >> 2) as u32) % JUMPS
}

/// What an empty entry of a jump cache holds: an address that belongs to another entry, so no
/// branch matches it.
pub fn empty_jump(entry: u32) -> u64 {
    (((entry % JUMPS) + 1) % JUMPS) as u64 * 4
}
