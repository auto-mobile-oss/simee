//! A stopped thread's registers. All of them come from a mailbox the guest can write, so they are data.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Regs {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
    pub tpidr: u64,
    /// `V0` to `V31`, low half first, with `FPSR` and `FPCR`. All of the vector state a guest is offered: a
    /// supervisor that moves guest threads between stub threads carries these with the rest.
    pub v: [[u64; 2]; 32],
    pub fpsr: u32,
    pub fpcr: u32,
}

const HWCAP_CPUID: u64 = 1 << 11;
const HWCAP_SVE: u64 = 1 << 22;
/// The `AT_HWCAP2` bits that need no register beyond [`Regs`]: DCPODP, FLAGM2, FRINT, I8MM, BF16, DGH, RNG, BTI, ECV,
/// AFP, RPRES, CSSC, RPRFM, MOPS and HBC. SVE, SME, MTE and whatever a later kernel adds are left out.
const HWCAP2_KEPT: u64 = 1 | 1 << 7 | 1 << 8 | 0b111 << 13 | 1 << 16 | 1 << 17 | 0b111 << 19 | 0b11 << 34 | 0b11 << 43;

/// The host's `AT_HWCAP` and `AT_HWCAP2` as a guest is told them. A guest's user code runs on the host's CPU, so
/// telling it less hides nothing it goes looking for; the stub is what keeps the hidden registers from passing between
/// threads. `CPUID` goes too: the ID registers a program would read are the host's.
pub const fn guest_hwcaps(hwcap: u64, hwcap2: u64) -> (u64, u64) {
    (hwcap & !(HWCAP_SVE | HWCAP_CPUID), hwcap2 & HWCAP2_KEPT)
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
    fn a_guest_is_told_of_no_scalable_vectors() {
        let (hwcap, hwcap2) = guest_hwcaps(u64::MAX, u64::MAX);
        assert_eq!(hwcap & (HWCAP_SVE | HWCAP_CPUID), 0);
        assert_eq!(hwcap & 3, 3, "FP and SIMD stay");
        // SVE2 and its companions, SME, FPMR, POE.
        for bit in [1, 2, 6, 9, 12, 18, 22, 23, 30, 33, 36, 37, 48, 63] {
            assert_eq!(hwcap2 & (1 << bit), 0, "{bit}");
        }
        assert_eq!(hwcap2 & (1 << 17), 1 << 17, "BTI stays");
    }

    #[test]
    fn no_exception_level_or_interrupt_mask_survives() {
        assert_eq!(el0_pstate(0x6000_03c5), 0x6000_0000);
        assert_eq!(el0_pstate(u64::MAX) & 0x3ff, 0);
        assert_eq!(el0_pstate(0x8000_0000), 0x8000_0000);
    }
}
