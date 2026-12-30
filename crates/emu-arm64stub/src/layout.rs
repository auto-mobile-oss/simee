//! Where everything is in the stub's region, which is the only memory of the stub process besides the guest's.
//!
//! ```text
//! base + 0x00_0000  code, read and execute (the stub's ELF file)
//! base + 0x01_0000  the request page, read only in the stub, written by the supervisor
//! base + 0x02_0000  one 4 KiB mailbox for each vCPU, read and write on both sides
//! base + 0x10_0000  one 128 KiB slot for each vCPU: 64 KiB unmapped, 64 KiB signal stack
//! ```
//!
//! The assembly in `asm.rs` takes these as constants. Every address in a mailbox is hostile.

/// The region's size. The guest can have nothing in it, nor in the [`MAP_MAX`] bytes below it.
pub const REGION: u64 = 0x100_0000;
pub const CODE_MAX: u64 = 0x1_0000;
pub const REQUEST: u64 = 0x1_0000;
pub const MAILBOXES: u64 = 0x2_0000;
pub const SHARED_LEN: u64 = 0x1_0000;
pub const MAILBOX_SHIFT: u32 = 12;
pub const STACKS: u64 = 0x10_0000;
pub const SLOT_SHIFT: u32 = 17;
pub const STACK_GAP: u64 = 0x1_0000;
pub const STACK_LEN: u64 = 0x1_0000;
pub const VCPUS_MAX: u64 = 8;
/// The most one mapping request covers.
pub const MAP_MAX: u64 = 0x20_0000;

/// The base on a host with more than 39 bits of addresses: above everything a guest with 39-bit addresses can map.
pub const BASE_HIGH: u64 = 1 << 40;
/// A base a 39-bit host has too. A 39-bit guest may want it: then this address space can't run natively.
pub const BASE_39: u64 = 0x20_0000_0000;

/// Offsets in the request page.
pub mod request {
    pub const VCPUS: u64 = 0x000;
    pub const TASK_TOP: u64 = 0x008;
    /// Loads of a word before sleeping in `futex`. `u64::MAX` never sleeps.
    pub const SPIN: u64 = 0x010;
    pub const RAM_FD: u64 = 0x018;
    pub const MAPPER_SEQ: u64 = 0x020;
    pub const OP: u64 = 0x028;
    pub const ADDR: u64 = 0x030;
    pub const LEN: u64 = 0x038;
    pub const PROT: u64 = 0x040;
    pub const OFFSET: u64 = 0x048;
    /// What the mapper writes to the ack `eventfd` after a request that worked, and after one that didn't.
    pub const ACK_OK: u64 = 0x050;
    pub const ACK_FAIL: u64 = 0x058;
    pub const ACK_FD: u64 = 0x068;
    pub const ALL_SIGNALS: u64 = 0x070;
    /// The kernel's `struct sigaction`: handler, flags, restorer, mask.
    pub const SIGACTION: u64 = 0x100;
    /// `struct sock_fprog` of each filter.
    pub const GUEST_PROG: u64 = 0x140;
    pub const MAPPER_PROG: u64 = 0x150;
    /// `stack_t` of each vCPU, 24 bytes each.
    pub const SIGSTACKS: u64 = 0x180;
    pub const GUEST_FILTER: u64 = 0x1000;
    pub const MAPPER_FILTER: u64 = 0x2000;
    pub const FILTER_MAX: u64 = 0x1000;
}

/// Offsets in a vCPU's mailbox.
pub mod mailbox {
    /// The stub adds one for each event; the supervisor sleeps on it.
    pub const EVENT: u64 = 0x00;
    /// The supervisor copies `EVENT` here to resume the thread; the stub sleeps on it.
    pub const REPLY: u64 = 0x04;
    pub const TID: u64 = 0x08;
    /// Not zero while the supervisor sleeps on `EVENT`.
    pub const SLEEPING: u64 = 0x0c;
    pub const SIGNAL: u64 = 0x10;
    pub const CODE: u64 = 0x14;
    pub const ADDRESS: u64 = 0x18;
    pub const SYSCALL: u64 = 0x20;
    /// x0..x30, sp, pc, pstate and tpidr_el0: 35 words.
    pub const REGS: u64 = 0x28;
    pub const FPSR: u64 = 0x140;
    pub const VREGS: u64 = 0x150;
}

/// The lowest address above the guest's addresses below the region.
pub const fn low_top(base: u64) -> u64 {
    base - MAP_MAX
}

/// The first address above the region a guest can have. The region's base is 4 GiB aligned, and the filter compares
/// halves of addresses.
pub const fn high_bottom(base: u64) -> u64 {
    base + (1 << 32)
}

/// Whether a guest mapping of `len` bytes at `addr` is one the mapper does: whole pages, at most [`MAP_MAX`], outside
/// the region.
pub fn mappable(base: u64, task_top: u64, page: u64, addr: u64, len: u64) -> bool {
    let aligned = addr.is_multiple_of(page) && len.is_multiple_of(page);
    let low = addr <= low_top(base);
    let high = addr >= high_bottom(base) && addr <= task_top.saturating_sub(MAP_MAX);
    aligned && len > 0 && len <= MAP_MAX && (low || high)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mapping_never_reaches_the_region() {
        for base in [BASE_39, BASE_HIGH] {
            let top = 1 << 48;
            assert!(mappable(base, top, 4096, base - MAP_MAX, MAP_MAX));
            assert!(!mappable(base, top, 4096, base - MAP_MAX + 4096, 4096));
            assert!(!mappable(base, top, 4096, base, 4096));
            assert!(!mappable(base, top, 4096, base + REGION, 4096));
            assert!(mappable(base, top, 4096, base + (1 << 32), 4096));
            assert!(!mappable(base, top, 4096, top - 4096, 4096));
            assert!(!mappable(base, top, 4096, 4096, MAP_MAX + 4096));
            assert!(!mappable(base, top, 4096, 4095, 4096));
        }
    }
}
