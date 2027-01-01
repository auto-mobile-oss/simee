//! The host instructions the generator writes itself, one word each. None of them sets the flags:
//! the guest's NZCV is in the host's while its code runs.
//!
//! A register is its number; 31 is the zero register or the stack pointer, as the instruction has
//! it. Offsets of branches are in words from the instruction.

/// `ldr xt, [xn, #offset]`; `offset` a multiple of 8 below 32 KiB.
pub const fn ldr(rt: u32, rn: u32, offset: u32) -> u32 {
    0xf940_0000 | (((offset / 8) & 0xfff) << 10) | (rn << 5) | rt
}

/// `str xt, [xn, #offset]`.
pub const fn str(rt: u32, rn: u32, offset: u32) -> u32 {
    0xf900_0000 | (((offset / 8) & 0xfff) << 10) | (rn << 5) | rt
}

/// `ldp xt, xt2, [xn, #offset]`; `offset` a multiple of 8 from -512 to 504.
pub const fn ldp(rt: u32, rt2: u32, rn: u32, offset: i32) -> u32 {
    0xa940_0000 | ((((offset / 8) as u32) & 0x7f) << 15) | (rt2 << 10) | (rn << 5) | rt
}

/// `stp xt, xt2, [xn, #offset]`.
pub const fn stp(rt: u32, rt2: u32, rn: u32, offset: i32) -> u32 {
    0xa900_0000 | ((((offset / 8) as u32) & 0x7f) << 15) | (rt2 << 10) | (rn << 5) | rt
}

/// `stp xt, xt2, [sp, #offset]!`.
pub const fn push(rt: u32, rt2: u32, offset: i32) -> u32 {
    0xa980_0000 | ((((offset / 8) as u32) & 0x7f) << 15) | (rt2 << 10) | (31 << 5) | rt
}

/// `ldp xt, xt2, [sp], #offset`.
pub const fn pop(rt: u32, rt2: u32, offset: i32) -> u32 {
    0xa8c0_0000 | ((((offset / 8) as u32) & 0x7f) << 15) | (rt2 << 10) | (31 << 5) | rt
}

/// `add xd|sp, xn|sp, #imm{, lsl #12}`; `imm` below 4096.
pub const fn add_imm(rd: u32, rn: u32, imm: u32, shifted: bool) -> u32 {
    0x9100_0000 | ((shifted as u32) << 22) | ((imm & 0xfff) << 10) | (rn << 5) | rd
}

/// `sub xd|sp, xn|sp, #imm{, lsl #12}`.
pub const fn sub_imm(rd: u32, rn: u32, imm: u32, shifted: bool) -> u32 {
    0xd100_0000 | ((shifted as u32) << 22) | ((imm & 0xfff) << 10) | (rn << 5) | rd
}

/// `add xd, xn, xm`.
pub const fn add(rd: u32, rn: u32, rm: u32) -> u32 {
    0x8b00_0000 | (rm << 16) | (rn << 5) | rd
}

/// `sub xd, xn, xm`.
pub const fn sub(rd: u32, rn: u32, rm: u32) -> u32 {
    0xcb00_0000 | (rm << 16) | (rn << 5) | rd
}

/// `add xd, xn, xm, lsl #amount`.
pub const fn add_shifted(rd: u32, rn: u32, rm: u32, amount: u32) -> u32 {
    0x8b00_0000 | (rm << 16) | ((amount & 63) << 10) | (rn << 5) | rd
}

/// `add xd|sp, xn|sp, xm, <extend> #amount`; `option` as encoded, 3 is `lsl`.
pub const fn add_extended(rd: u32, rn: u32, rm: u32, option: u32, amount: u32) -> u32 {
    0x8b20_0000 | (rm << 16) | ((option & 7) << 13) | ((amount & 7) << 10) | (rn << 5) | rd
}

/// `mov xd, xm`, neither of them SP.
pub const fn mov(rd: u32, rm: u32) -> u32 {
    0xaa00_03e0 | (rm << 16) | rd
}

/// `and xd, xn, xm`.
pub const fn and(rd: u32, rn: u32, rm: u32) -> u32 {
    0x8a00_0000 | (rm << 16) | (rn << 5) | rd
}

/// `eor xd, xn, xm`.
pub const fn eor(rd: u32, rn: u32, rm: u32) -> u32 {
    0xca00_0000 | (rm << 16) | (rn << 5) | rd
}

/// `orr xd, xn, xm`.
pub const fn orr(rd: u32, rn: u32, rm: u32) -> u32 {
    0xaa00_0000 | (rm << 16) | (rn << 5) | rd
}

/// `bic xd, xn, xm`.
pub const fn bic(rd: u32, rn: u32, rm: u32) -> u32 {
    0x8a20_0000 | (rm << 16) | (rn << 5) | rd
}

/// `and xd, xn, #(1 << bits) - 1`; `bits` from 1 to 63.
pub const fn and_low(rd: u32, rn: u32, bits: u32) -> u32 {
    0x9240_0000 | (((bits - 1) & 63) << 10) | (rn << 5) | rd
}

/// `ubfx xd, xn, #lsb, #width`.
pub const fn ubfx(rd: u32, rn: u32, lsb: u32, width: u32) -> u32 {
    0xd340_0000 | ((lsb & 63) << 16) | (((lsb + width - 1) & 63) << 10) | (rn << 5) | rd
}

/// `lsr xd, xn, #by`.
pub const fn lsr(rd: u32, rn: u32, by: u32) -> u32 {
    ubfx(rd, rn, by, 64 - by)
}

pub const fn movz(rd: u32, imm: u16, shift: u32) -> u32 {
    0xd280_0000 | ((shift / 16) << 21) | ((imm as u32) << 5) | rd
}

pub const fn movn(rd: u32, imm: u16, shift: u32) -> u32 {
    0x9280_0000 | ((shift / 16) << 21) | ((imm as u32) << 5) | rd
}

pub const fn movk(rd: u32, imm: u16, shift: u32) -> u32 {
    0xf280_0000 | ((shift / 16) << 21) | ((imm as u32) << 5) | rd
}

/// `b`, `words` from here: 128 MiB either way. An offset that doesn't fit (a block is refused
/// before it could have one, and the code cache is smaller than that) gives a branch to here.
pub fn b(words: i32) -> u32 {
    0x1400_0000 | emu_a64math::branch26(words).unwrap_or(0)
}

/// `b.cond`.
pub fn b_cond(cond: u8, words: i32) -> u32 {
    0x5400_0000 | (emu_a64math::branch19(words).unwrap_or(0) << 5) | (cond as u32 & 15)
}

/// `cbz` or, with `nonzero`, `cbnz`; `sf` for all 64 bits of the register.
pub fn compare_branch(sf: bool, nonzero: bool, rt: u32, words: i32) -> u32 {
    0x3400_0000 | ((sf as u32) << 31) | ((nonzero as u32) << 24) | (emu_a64math::branch19(words).unwrap_or(0) << 5) | rt
}

/// `tbz` or, with `set`, `tbnz`; `bit` below 64.
pub fn test_branch(set: bool, rt: u32, bit: u32, words: i32) -> u32 {
    0x3600_0000 | ((bit >> 5) << 31) | ((set as u32) << 24) | ((bit & 31) << 19) | (emu_a64math::branch14(words).unwrap_or(0) << 5) | rt
}

pub const fn br(rn: u32) -> u32 {
    0xd61f_0000 | (rn << 5)
}

pub const RET: u32 = 0xd65f_03c0;

/// `mrs xt, nzcv`.
pub const fn mrs_nzcv(rt: u32) -> u32 {
    0xd53b_4200 | rt
}

/// `msr nzcv, xt`.
pub const fn msr_nzcv(rt: u32) -> u32 {
    0xd51b_4200 | rt
}

/// `dmb` with `crm`'s domain and access types.
pub const fn dmb(crm: u32) -> u32 {
    0xd503_30bf | ((crm & 15) << 8)
}

pub const ISB: u32 = 0xd503_3fdf;

/// A load or store of `1 << size` bytes at `[xn]`. `opc` as encoded: 0 stores, 1 loads and
/// zero-extends, 2 loads and sign-extends to 64 bits, 3 to 32 bits.
pub const fn access(size: u32, opc: u32, rt: u32, rn: u32) -> u32 {
    0x3900_0000 | (size << 30) | (opc << 22) | (rn << 5) | rt
}

/// `ldar` of `1 << size` bytes, or `stlr`.
pub const fn ordered(size: u32, load: bool, rt: u32, rn: u32) -> u32 {
    0x089f_fc00 | (size << 30) | ((load as u32) << 22) | (rn << 5) | rt
}

/// `ldp` or `stp` of two W or (`wide`) X registers, or `ldpsw`, at `[xn]`.
pub const fn pair(wide: bool, signed: bool, load: bool, rt: u32, rt2: u32, rn: u32) -> u32 {
    let opc = if wide { 2 } else { signed as u32 };
    0x2900_0000 | (opc << 30) | ((load as u32) << 22) | (rt2 << 10) | (rn << 5) | rt
}

/// `mrs xt, fpcr`.
pub const fn mrs_fpcr(rt: u32) -> u32 {
    0xd53b_4400 | rt
}

/// `msr fpcr, xt`.
pub const fn msr_fpcr(rt: u32) -> u32 {
    0xd51b_4400 | rt
}

/// `mrs xt, fpsr`.
pub const fn mrs_fpsr(rt: u32) -> u32 {
    0xd53b_4420 | rt
}

/// `msr fpsr, xt`.
pub const fn msr_fpsr(rt: u32) -> u32 {
    0xd51b_4420 | rt
}

/// `adr xd, .`, `words` from here: below 256 KiB either way.
pub fn adr(rd: u32, words: i32) -> u32 {
    0x1000_0000 | (emu_a64math::branch19(words).unwrap_or(0) << 5) | rd
}

/// `ldp qt, qt2, [xn, #offset]`; `offset` a multiple of 16 from -1024 to 1008.
pub const fn ldp_q(rt: u32, rt2: u32, rn: u32, offset: i32) -> u32 {
    0xad40_0000 | ((((offset / 16) as u32) & 0x7f) << 15) | (rt2 << 10) | (rn << 5) | rt
}

/// `stp qt, qt2, [xn, #offset]`.
pub const fn stp_q(rt: u32, rt2: u32, rn: u32, offset: i32) -> u32 {
    0xad00_0000 | ((((offset / 16) as u32) & 0x7f) << 15) | (rt2 << 10) | (rn << 5) | rt
}

/// `ldp dt, dt2, [xn, #offset]`; `offset` a multiple of 8 from -512 to 504.
pub const fn ldp_d(rt: u32, rt2: u32, rn: u32, offset: i32) -> u32 {
    0x6d40_0000 | ((((offset / 8) as u32) & 0x7f) << 15) | (rt2 << 10) | (rn << 5) | rt
}

/// `stp dt, dt2, [xn, #offset]`.
pub const fn stp_d(rt: u32, rt2: u32, rn: u32, offset: i32) -> u32 {
    0x6d00_0000 | ((((offset / 8) as u32) & 0x7f) << 15) | (rt2 << 10) | (rn << 5) | rt
}

/// A load or store of a SIMD&FP register of `1 << size` bytes (up to 16) at `[xn]`.
pub const fn access_v(size: u32, load: bool, rt: u32, rn: u32) -> u32 {
    let (size, opc) = if size == 4 { (0, 2 | load as u32) } else { (size, load as u32) };
    0x3d00_0000 | (size << 30) | (opc << 22) | (rn << 5) | rt
}

/// `ldp` or `stp` of two S, D or Q registers at `[xn]`; `size` is 2, 3 or 4.
pub const fn pair_v(size: u32, load: bool, rt: u32, rt2: u32, rn: u32) -> u32 {
    0x2d00_0000 | ((size - 2) << 30) | ((load as u32) << 22) | (rt2 << 10) | (rn << 5) | rt
}
