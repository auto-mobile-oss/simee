//! What the ID registers say: the features `emu-a64interp` has, and no others (Arm ARM D24.2). A
//! feature is added here by the change that implements it.

use crate::reg;

/// Physical address bits, `ID_AA64MMFR0_EL1.PARange`.
pub const PHYSICAL_BITS: u8 = 40;

/// Implementer 0 is reserved for software; architecture 0xf says to read the ID registers.
pub const MIDR: u64 = 0x000f_0000;

/// 64-byte lines, PIPT. `IDC` and `DIC` are 0, so a guest that writes code does the cache
/// maintenance a translator will need to see.
pub const CTR: u64 = (1 << 31) | (4 << 24) | (4 << 20) | (4 << 16) | (3 << 14) | 4;

/// `DC ZVA` zeroes `4 << BS` bytes.
pub const DCZID: u64 = 4;

/// The bytes `DC ZVA` zeroes.
pub const ZVA_BYTES: u64 = 64;

/// EL0 and EL1 in AArch64 only, the GIC's system registers, and no floating point or Advanced SIMD
/// (0xf), which a later change adds.
pub const PFR0: u64 = 0x1 | (0x1 << 4) | (0xf << 16) | (0xf << 20) | (1 << 24);

/// Armv8 debug with two breakpoints and two watchpoints, the least there is; no PMU. The registers
/// hold what is written and never fire.
pub const DFR0: u64 = 0x6 | (1 << 12) | (1 << 20);

/// `Atomic` (LSE) and `CRC32`.
pub const ISAR0: u64 = (1 << 16) | (2 << 20);

/// `LRCPC` 2 (LDAPR, LDAPUR, STLUR) and `SB`. No pointer authentication.
pub const ISAR1: u64 = (2 << 20) | (1 << 36);

/// 40-bit physical addresses, 16-bit ASIDs, 4 KiB and 16 KiB pages, no 64 KiB ones.
pub const MMFR0: u64 = 0x2 | (0x2 << 4) | (0x1 << 20) | (0xf << 24);

/// `PAN`.
pub const MMFR1: u64 = 1 << 20;

/// What a register of the ID space reads (op0 3, op1 0, CRn 0, CRm 1 to 7): one that isn't here is
/// zero, as the architecture asks of those it hasn't allocated.
pub fn read(n: u16) -> Option<u64> {
    let (op0, op1, crn, crm, _) = reg::fields(n);
    if op0 != 3 || op1 != 0 || crn != 0 || crm == 0 || crm > 7 {
        return None;
    }
    Some(match n {
        reg::ID_AA64PFR0_EL1 => PFR0,
        reg::ID_AA64DFR0_EL1 => DFR0,
        reg::ID_AA64ISAR0_EL1 => ISAR0,
        reg::ID_AA64ISAR1_EL1 => ISAR1,
        reg::ID_AA64MMFR0_EL1 => MMFR0,
        reg::ID_AA64MMFR1_EL1 => MMFR1,
        _ => 0,
    })
}
