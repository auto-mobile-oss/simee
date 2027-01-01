//! The few A64 words the kernel and the programs of [`super`] are made of, encoded by hand so that
//! a test doesn't depend on the decoder it compares.

pub const NOP: u32 = 0xd503_201f;
pub const ERET: u32 = 0xd69f_03e0;
pub const ISB: u32 = 0xd503_3fdf;
pub const DSB_ISH: u32 = 0xd503_3b9f;
pub const DSB_ISHST: u32 = 0xd503_3a9f;
pub const WFI: u32 = 0xd503_207f;

/// `B` by a number of words.
pub fn b(words: i64) -> u32 {
    0x1400_0000 | (words as u32 & 0x03ff_ffff)
}

/// `B.cond` by a number of words.
pub fn b_cond(cond: u32, words: i64) -> u32 {
    0x5400_0000 | ((words as u32 & 0x7_ffff) << 5) | cond
}

pub fn br(rn: u32) -> u32 {
    0xd61f_0000 | (rn << 5)
}

pub fn svc(imm: u32) -> u32 {
    0xd400_0001 | ((imm & 0xffff) << 5)
}

pub fn msr_daifclr(imm: u32) -> u32 {
    0xd503_40ff | ((imm & 15) << 8)
}

pub fn msr_daifset(imm: u32) -> u32 {
    0xd503_40df | ((imm & 15) << 8)
}

/// `MRS Xt, <register>`: op0, op1, CRn, CRm, op2.
pub fn mrs(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32, rt: u32) -> u32 {
    0xd500_0000 | (1 << 21) | (op0 << 19) | (op1 << 16) | (crn << 12) | (crm << 8) | (op2 << 5) | rt
}

pub fn msr(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32, rt: u32) -> u32 {
    0xd500_0000 | (op0 << 19) | (op1 << 16) | (crn << 12) | (crm << 8) | (op2 << 5) | rt
}

pub const ESR_EL1: (u32, u32, u32, u32, u32) = (3, 0, 5, 2, 0);
pub const FAR_EL1: (u32, u32, u32, u32, u32) = (3, 0, 6, 0, 0);
pub const ELR_EL1: (u32, u32, u32, u32, u32) = (3, 0, 4, 0, 1);
pub const SPSR_EL1: (u32, u32, u32, u32, u32) = (3, 0, 4, 0, 0);
pub const TPIDR_EL1: (u32, u32, u32, u32, u32) = (3, 0, 13, 0, 4);
pub const TTBR0_EL1: (u32, u32, u32, u32, u32) = (3, 0, 2, 0, 0);
pub const TTBR1_EL1: (u32, u32, u32, u32, u32) = (3, 0, 2, 0, 1);
pub const TCR_EL1: (u32, u32, u32, u32, u32) = (3, 0, 2, 0, 2);

pub fn read(register: (u32, u32, u32, u32, u32), rt: u32) -> u32 {
    let (a, b, c, d, e) = register;
    mrs(a, b, c, d, e, rt)
}

pub fn write(register: (u32, u32, u32, u32, u32), rt: u32) -> u32 {
    let (a, b, c, d, e) = register;
    msr(a, b, c, d, e, rt)
}

/// `SYS #op1, Cn, Cm, #op2, Xt`: cache and TLB maintenance.
pub fn sys(op1: u32, crn: u32, crm: u32, op2: u32, rt: u32) -> u32 {
    0xd508_0000 | (op1 << 16) | (crn << 12) | (crm << 8) | (op2 << 5) | rt
}

pub fn dc_cvau(rt: u32) -> u32 {
    sys(3, 7, 11, 1, rt)
}

pub fn ic_ivau(rt: u32) -> u32 {
    sys(3, 7, 5, 1, rt)
}

pub const IC_IALLU: u32 = 0xd508_751f;
pub const IC_IALLUIS: u32 = 0xd508_711f;

/// The `TLBI` forms the tests use, by what they drop and whether they reach other vCPUs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tlbi {
    /// `VMALLE1`.
    All,
    /// `ASIDE1`: the register holds the ASID in bits 63:48.
    Asid,
    /// `VAE1`: the page and the ASID.
    Address,
    /// `VAAE1`: the page, every ASID.
    AddressAllAsids,
    /// `VALE1`: the last level's entry for the page and the ASID.
    LastLevel,
    /// `VAALE1`.
    LastLevelAllAsids,
}

pub fn tlbi(what: Tlbi, broadcast: bool, rt: u32) -> u32 {
    let crm = if broadcast { 3 } else { 7 };
    let op2 = match what {
        Tlbi::All => 0,
        Tlbi::Address => 1,
        Tlbi::Asid => 2,
        Tlbi::AddressAllAsids => 3,
        Tlbi::LastLevel => 5,
        Tlbi::LastLevelAllAsids => 7,
    };
    // `VMALLE1` has no register.
    sys(0, 8, crm, op2, if what == Tlbi::All { 31 } else { rt })
}

/// `MOVZ`/`MOVK` words that put a 64-bit `value` in `rd`, as few as the value needs.
pub fn mov(rd: u32, value: u64) -> Vec<u32> {
    let mut words = vec![0xd280_0000 | (((value & 0xffff) as u32) << 5) | rd];
    for hw in 1..4u32 {
        let part = ((value >> (16 * hw)) & 0xffff) as u32;
        if part != 0 {
            words.push(0xf280_0000 | (hw << 21) | (part << 5) | rd);
        }
    }
    words
}

/// `MOVZ`/`MOVK` of a 32-bit value into `wd`.
pub fn mov32(rd: u32, value: u32) -> Vec<u32> {
    let mut words = vec![0x5280_0000 | ((value & 0xffff) << 5) | rd];
    if value >> 16 != 0 {
        words.push(0x72a0_0000 | ((value >> 16) << 5) | rd);
    }
    words
}

/// `STP Xt, Xt2, [Xn], #16` (post-index).
pub fn stp_post16(rt: u32, rt2: u32, rn: u32) -> u32 {
    0xa881_0000 | (rt2 << 10) | (rn << 5) | rt
}

pub fn str_x(rt: u32, rn: u32, offset_words: u32) -> u32 {
    0xf900_0000 | (offset_words << 10) | (rn << 5) | rt
}

pub fn str_w(rt: u32, rn: u32) -> u32 {
    0xb900_0000 | (rn << 5) | rt
}

pub fn add_imm(rd: u32, rn: u32, imm: u32) -> u32 {
    0x9100_0000 | (imm << 10) | (rn << 5) | rd
}

pub fn and_reg(rd: u32, rn: u32, rm: u32) -> u32 {
    0x8a00_0000 | (rm << 16) | (rn << 5) | rd
}

pub fn orr_reg(rd: u32, rn: u32, rm: u32) -> u32 {
    0xaa00_0000 | (rm << 16) | (rn << 5) | rd
}

/// `CMP Xn, Xm`.
pub fn cmp_reg(rn: u32, rm: u32) -> u32 {
    0xeb00_001f | (rm << 16) | (rn << 5)
}

/// `CMP Xn, #imm12`.
pub fn cmp_imm(rn: u32, imm: u32) -> u32 {
    0xf100_001f | (imm << 10) | (rn << 5)
}

/// `ADR Xd, .+bytes`.
pub fn adr(rd: u32, bytes: i64) -> u32 {
    0x1000_0000 | (((bytes as u32) & 3) << 29) | ((((bytes >> 2) as u32) & 0x7_ffff) << 5) | rd
}

/// `LSR Xd, Xn, #shift`.
pub fn lsr(rd: u32, rn: u32, shift: u32) -> u32 {
    0xd340_fc00 | (shift << 16) | (rn << 5) | rd
}

/// `AND Xd, Xn, #0xffff`.
pub fn and_ffff(rd: u32, rn: u32) -> u32 {
    0x9240_3c00 | (rn << 5) | rd
}

/// `ADD Xd, Xn, Xm, LSL #shift`.
pub fn add_shifted(rd: u32, rn: u32, rm: u32, shift: u32) -> u32 {
    0x8b00_0000 | (rm << 16) | (shift << 10) | (rn << 5) | rd
}

/// `BIC Xd, Xn, Xm`.
pub fn bic_reg(rd: u32, rn: u32, rm: u32) -> u32 {
    0x8a20_0000 | (rm << 16) | (rn << 5) | rd
}
