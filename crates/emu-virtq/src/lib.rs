//! The split virtqueue's guest-controlled arithmetic (virtio 1.x, section 2.7), with no guest
//! memory and no dependencies.
//!
//! Every value here comes from the guest: ring addresses, the queue size, the indices the driver
//! publishes and each descriptor's `flags` and `next`. `emu-vmm`'s `virtio::queue` reads guest
//! memory and calls these for every ring address it computes and every descriptor it follows.
//! Charon and Aeneas translate this crate to Lean, and `verify/` proves, for every input:
//!
//! - no function panics or overflows (a `size` of 0 included);
//! - every ring address lies inside its ring: `avail_slot` and `used_elem` index entry
//!   `idx % size`, and with a power-of-two `size` the 16-bit indices wrap onto the same slot;
//! - a [`Walk`] only names descriptors below its table's size, and it fails after `size` of them,
//!   so a looping or overlong chain from the guest ends with [`WalkError::LoopOrTooLong`];
//! - [`need_event`] is true exactly when the index moved past `event`: `event` lies in the
//!   window `[old, new)`, modulo 2^16.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "What Aeneas accepts"):
//! no traits of our own, no closures, no iterators. `scripts/verify.sh` fails when a change here
//! leaves the Lean model stale or a proof broken.
#![no_std]

/// The descriptor continues in `next`.
pub const DESC_F_NEXT: u16 = 1;
/// The buffer is device-writable.
pub const DESC_F_WRITE: u16 = 2;
/// The buffer holds an indirect descriptor table.
pub const DESC_F_INDIRECT: u16 = 4;

/// Bytes per descriptor in a descriptor table.
pub const DESC_SIZE: u64 = 16;

/// Address of descriptor `idx` in the table at `table`; `None` past the end of the address space.
pub fn desc_addr(table: u64, idx: u16) -> Option<u64> {
    table.checked_add(idx as u64 * DESC_SIZE)
}

/// Address of `avail.ring[idx % size]` for the avail ring at `avail`; `None` for a `size` of 0 or
/// past the end of the address space.
pub fn avail_slot(avail: u64, idx: u16, size: u16) -> Option<u64> {
    if size == 0 {
        return None;
    }
    avail.checked_add(4 + (idx % size) as u64 * 2)
}

/// Address of `used.ring[idx % size]` for the used ring at `used`; `None` for a `size` of 0 or
/// past the end of the address space.
pub fn used_elem(used: u64, idx: u16, size: u16) -> Option<u64> {
    if size == 0 {
        return None;
    }
    used.checked_add(4 + (idx % size) as u64 * 8)
}

/// Address of `used_event`, after the avail ring's `size` entries.
pub fn used_event_addr(avail: u64, size: u16) -> Option<u64> {
    avail.checked_add(4 + size as u64 * 2)
}

/// Address of `avail_event`, after the used ring's `size` entries.
pub fn avail_event_addr(used: u64, size: u16) -> Option<u64> {
    used.checked_add(4 + size as u64 * 8)
}

/// `vring_need_event()`: whether a side that moved its index from `old` to `new` must notify a
/// peer that asked to hear once the index passes `event`, that is whether `event` lies in
/// `[old, new)` modulo 2^16.
pub fn need_event(event: u16, new: u16, old: u16) -> bool {
    new.wrapping_sub(event).wrapping_sub(1) < new.wrapping_sub(old)
}

/// Why a descriptor chain was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkError {
    /// A head or `next` at or past the table's size.
    BadIndex(u16),
    /// More descriptors than the table holds: the chain loops or is too long.
    LoopOrTooLong,
}

/// A walk along one descriptor chain in a table of `size` descriptors (the queue's descriptor
/// table, or an indirect table with `size` entries).
///
/// The caller asks [`Walk::next_index`] for the descriptor to read, reads it, and hands its
/// `flags` and `next` to [`Walk::follow`] until that says the chain ended. The walk keeps
/// `idx < size` and spends one unit of a budget of `size` per descriptor, so a guest that links
/// descriptors in a loop gets [`WalkError::LoopOrTooLong`] after `size` reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Walk {
    idx: u16,
    size: u16,
    budget: u16,
}

impl Walk {
    /// A walk from `head` in a table of `size` descriptors.
    pub fn new(head: u16, size: u16) -> Result<Walk, WalkError> {
        if head >= size {
            return Err(WalkError::BadIndex(head));
        }
        Ok(Walk { idx: head, size, budget: size })
    }

    /// The index of the next descriptor to read, below the table's size. Spends one unit of
    /// budget; fails once `size` descriptors have been read.
    pub fn next_index(&mut self) -> Result<u16, WalkError> {
        if self.budget == 0 {
            return Err(WalkError::LoopOrTooLong);
        }
        self.budget -= 1;
        Ok(self.idx)
    }

    /// Follows the descriptor just read: `Ok(false)` when its `flags` end the chain, `Ok(true)`
    /// when the walk moved on to `next`, an error when `next` is outside the table.
    pub fn follow(&mut self, flags: u16, next: u16) -> Result<bool, WalkError> {
        if flags & DESC_F_NEXT == 0 {
            return Ok(false);
        }
        if next >= self.size {
            return Err(WalkError::BadIndex(next));
        }
        self.idx = next;
        Ok(true)
    }

    /// Descriptors this walk may still read.
    pub fn budget(&self) -> u16 {
        self.budget
    }
}

#[cfg(test)]
mod tests;
