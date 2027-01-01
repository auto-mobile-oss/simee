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

/// EL0 and EL1 in AArch64 only, the GIC's system registers, and floating point and Advanced SIMD
/// with half precision (both fields 1), and `CSV3` 1. The reason is this CPU's, not a claim that
/// nothing here speculates (translated code runs speculatively on the host): EL0 reads memory only
/// through a view of the TLB (the interpreter's and the translator's) that holds the pages the
/// tables give EL0, each filled after the permission check, so a kernel address misses and faults
/// before any data is read, whatever the guest maps. KPTI adds no protection on this CPU. It is no
/// claim against speculation attacks on the host (docs/design/arm64-translator.md).
pub const PFR0: u64 = 0x1 | (0x1 << 4) | (0x1 << 16) | (0x1 << 20) | (1 << 24) | (1 << 60);

/// Armv8 debug with two breakpoints and two watchpoints, the least there is; no PMU. The registers
/// hold what is written and never fire.
pub const DFR0: u64 = 0x6 | (1 << 12) | (1 << 20);

/// `AES` with `PMULL` (2), `SHA1`, `SHA2` with SHA-512 (2), `CRC32`, `Atomic` (LSE, 2), `RDM`,
/// `SHA3`, `SM3`, `SM4`, `DP` and `FHM`.
pub const ISAR0: u64 =
    (2 << 4) | (1 << 8) | (2 << 12) | (1 << 16) | (2 << 20) | (1 << 28) | (1 << 32) | (1 << 36) | (1 << 40) | (1 << 44) | (1 << 48);

/// `JSCVT`, `FCMA`, `LRCPC` 2 (LDAPR, LDAPUR, STLUR), `FRINTTS`, `SB`, `BF16` and `I8MM`. No
/// pointer authentication.
pub const ISAR1: u64 = (1 << 12) | (1 << 16) | (2 << 20) | (1 << 32) | (1 << 36) | (1 << 44) | (1 << 52);

/// 40-bit physical addresses, 16-bit ASIDs, 4 KiB and 16 KiB pages, no 64 KiB ones.
pub const MMFR0: u64 = 0x2 | (0x2 << 4) | (0x1 << 20) | (0xf << 24);

/// `PAN`.
pub const MMFR1: u64 = 1 << 20;

/// `E0PD` 1 (`TCR_EL1.E0PD0` and `E0PD1`, which `emu-a64walk` implements).
pub const MMFR2: u64 = 1 << 60;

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
        reg::ID_AA64MMFR2_EL1 => MMFR2,
        _ => 0,
    })
}
