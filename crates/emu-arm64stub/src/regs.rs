//! A stopped thread's registers. All of them come from a mailbox the guest can write, so they are data.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Regs {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
    pub tpidr: u64,
}

/// The bits of `pstate` a guest's user code owns: N, Z, C and V, and `DIT`, `SSBS`, `BTYPE` and `TCO`.
pub const PSTATE_USER: u64 = 0xf000_0000 | (1 << 24) | (1 << 12) | (3 << 10) | (1 << 25);

/// `pstate` as the guest's kernel may see it as the saved state of EL0. Without this a guest process could claim
/// to have trapped from EL1 and be returned there.
pub const fn el0_pstate(pstate: u64) -> u64 {
    pstate & PSTATE_USER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_exception_level_or_interrupt_mask_survives() {
        assert_eq!(el0_pstate(0x6000_03c5), 0x6000_0000);
        assert_eq!(el0_pstate(u64::MAX) & 0x3ff, 0);
        assert_eq!(el0_pstate(0x8000_0000), 0x8000_0000);
    }
}
