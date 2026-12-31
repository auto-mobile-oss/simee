//! A64 instruction decoding for simee's own CPU translator (#6227): one 32-bit word in, what an
//! interpreter and a code generator need to know about it out.
//!
//! The decoder is written here, from the Arm Architecture Reference Manual's encoding index;
//! docs/research/arm64-coverage.md has why, what an Android system image contains and how this was
//! compared with other decoders.
//!
//! - [`Insn`] is an operation ([`Op`], one per mnemonic without aliases) and its operands ([`Args`]),
//!   with one shape for every address ([`Addr`]).
//! - Register 31 is resolved: [`Reg::ZR`] and [`Reg::SP`] are different values.
//! - Immediates are expanded (bitmasks, shifted and replicated vector immediates, branch offsets).
//! - A word that is no instruction, or one of an extension a guest isn't offered (SVE, SME, MTE, MOPS
//!   and what came after), is `None`: the CPU takes it as undefined.
//!
//! ```ignore
//! let insn = decode(0x9100_43ff).unwrap(); // add sp, sp, #16
//! assert_eq!(insn.op, Op::Add);
//! assert_eq!(insn.args, Args::Imm2 { sf: true, rd: Reg::SP, rn: Reg::SP, imm: 16 });
//! ```

#![no_std]

mod branch;
mod feature;
mod fp;
mod int;
mod mem;
mod op;
mod simd;
#[cfg(test)]
mod tests;

pub use feature::Feature;
pub use op::Op;

/// A general register: 0 to 30, the zero register or the stack pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Reg(u8);

impl Reg {
    pub const ZR: Reg = Reg(31);
    pub const SP: Reg = Reg(32);

    /// Register field `n`, where 31 is the zero register.
    #[inline]
    pub const fn zr(n: u32) -> Reg {
        Reg((n & 31) as u8)
    }

    /// Register field `n`, where 31 is the stack pointer.
    #[inline]
    pub const fn sp(n: u32) -> Reg {
        if n & 31 == 31 { Reg::SP } else { Reg::zr(n) }
    }

    /// 0 to 30, 31 for the zero register, 32 for the stack pointer.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// The size of an element or an access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Size {
    B,
    H,
    S,
    D,
    Q,
}

impl Size {
    /// The size of `1 << n` bytes; 4 and above are [`Size::Q`].
    pub const fn from_log2(n: u32) -> Size {
        match n {
            0 => Size::B,
            1 => Size::H,
            2 => Size::S,
            3 => Size::D,
            _ => Size::Q,
        }
    }

    pub const fn log2(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn bytes(self) -> u32 {
        1 << self.log2()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shift {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

/// How an index register is extended, in the encoding's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Extend {
    Uxtb,
    Uxth,
    Uxtw,
    Uxtx,
    Sxtb,
    Sxth,
    Sxtw,
    Sxtx,
}

/// A condition, as encoded: 0 is EQ, 14 and 15 are always.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cond(pub u8);

impl Cond {
    /// Whether it holds for NZCV in bits 3 to 0.
    #[inline]
    pub const fn holds(self, nzcv: u8) -> bool {
        let (n, z, c, v) = (nzcv & 8 != 0, nzcv & 4 != 0, nzcv & 2 != 0, nzcv & 1 != 0);
        let base = match self.0 >> 1 {
            0 => z,
            1 => c,
            2 => n,
            3 => v,
            4 => c && !z,
            5 => n == v,
            6 => n == v && !z,
            _ => return true,
        };
        base != (self.0 & 1 == 1)
    }
}

/// Where a load or store goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Addr {
    /// `rn + imm`; the base is left alone.
    Offset { rn: Reg, imm: i64 },
    /// `rn + imm`, written back to `rn`.
    Pre { rn: Reg, imm: i64 },
    /// `rn`; `rn + imm` is written back.
    Post { rn: Reg, imm: i64 },
    /// `rn`; `rn + rm` is written back (the SIMD structure loads and stores).
    PostReg { rn: Reg, rm: Reg },
    /// `rn + (extend(rm) << amount)`. `scaled` is the S bit, which shows in assembly when `amount` is 0.
    Index { rn: Reg, rm: Reg, extend: Extend, amount: u8, scaled: bool },
    /// The instruction's address plus `offset`.
    Literal { offset: i64 },
}

/// The operands. `rd`, `rn`, `rm` and `ra` of the vector shapes are SIMD&FP register numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Args {
    /// No operands.
    None,
    /// An exception's or a barrier's immediate, or a hint's number.
    Imm {
        imm: u32,
    },
    /// ADR and ADRP: `offset` from the instruction, or from its 4 KiB page.
    Adr {
        rd: Reg,
        offset: i64,
    },
    /// An operation with an immediate: the value, shifted or expanded.
    Imm2 {
        sf: bool,
        rd: Reg,
        rn: Reg,
        imm: u64,
    },
    /// MOVN, MOVZ, MOVK.
    MovWide {
        sf: bool,
        rd: Reg,
        imm: u16,
        shift: u8,
    },
    /// SBFM, BFM, UBFM.
    Bitfield {
        sf: bool,
        rd: Reg,
        rn: Reg,
        immr: u8,
        imms: u8,
    },
    /// EXTR.
    Extr {
        sf: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        lsb: u8,
    },
    /// A shifted second source.
    Shifted {
        sf: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        shift: Shift,
        amount: u8,
    },
    /// An extended second source.
    Extended {
        sf: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        extend: Extend,
        amount: u8,
    },
    /// One, two or three source registers; the unused ones are [`Reg::ZR`].
    Regs {
        sf: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        ra: Reg,
    },
    CondSelect {
        sf: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        cond: Cond,
    },
    CondCompare {
        sf: bool,
        rn: Reg,
        rm: Reg,
        nzcv: u8,
        cond: Cond,
    },
    /// CCMP and CCMN with a 5-bit immediate.
    CondCompareImm {
        sf: bool,
        rn: Reg,
        imm: u8,
        nzcv: u8,
        cond: Cond,
    },
    /// RMIF.
    FlagInsert {
        rn: Reg,
        rotate: u8,
        mask: u8,
    },
    /// B and BL.
    Branch {
        offset: i64,
    },
    CondBranch {
        cond: Cond,
        offset: i64,
    },
    CompareBranch {
        sf: bool,
        rt: Reg,
        offset: i64,
    },
    TestBranch {
        rt: Reg,
        bit: u8,
        offset: i64,
    },
    /// BR, BLR, RET and their authenticated forms, whose modifier is `rm`.
    BranchReg {
        rn: Reg,
        rm: Reg,
    },
    /// MRS and MSR: `reg` is op0:op1:CRn:CRm:op2, 16 bits.
    SysReg {
        reg: u16,
        rt: Reg,
    },
    /// SYS and SYSL (cache, TLB and address translation instructions).
    Sys {
        op1: u8,
        crn: u8,
        crm: u8,
        op2: u8,
        rt: Reg,
    },
    /// MSR to a field of PSTATE.
    PState {
        op1: u8,
        crm: u8,
        op2: u8,
    },
    /// One register loaded or stored; `vector` says which file `rt` is in. `size` is what memory holds,
    /// `sf` that a general destination is 64 bits wide.
    Mem {
        size: Size,
        sf: bool,
        vector: bool,
        rt: u8,
        addr: Addr,
    },
    /// Two registers of `size` each.
    Pair {
        size: Size,
        sf: bool,
        vector: bool,
        rt: u8,
        rt2: u8,
        addr: Addr,
    },
    /// PRFM: the operation is `prfop`.
    Prefetch {
        prfop: u8,
        addr: Addr,
    },
    /// Exclusive and ordered accesses. `rs` is the status register, `rt2` the second of a pair.
    Exclusive {
        size: Size,
        rs: Reg,
        rt: Reg,
        rt2: Reg,
        rn: Reg,
    },
    /// Atomic operations and compare-and-swap.
    Atomic {
        size: Size,
        acquire: bool,
        release: bool,
        rs: Reg,
        rt: Reg,
        rn: Reg,
    },
    /// LD1 to LD4 and ST1 to ST4 of `count` registers from `rt`, wrapping at 31. `lane` picks one
    /// element of each; `q` the register width.
    Structure {
        size: Size,
        q: bool,
        rt: u8,
        count: u8,
        lane: Option<u8>,
        addr: Addr,
    },
    /// Scalar floating point of precision `size`.
    Fp {
        size: Size,
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    /// FCMP and FCMPE; `zero` compares with 0.0, not with `rm`.
    FpCompare {
        size: Size,
        rn: u8,
        rm: u8,
        zero: bool,
    },
    FpCondCompare {
        size: Size,
        rn: u8,
        rm: u8,
        nzcv: u8,
        cond: Cond,
    },
    FpSelect {
        size: Size,
        rd: u8,
        rn: u8,
        rm: u8,
        cond: Cond,
    },
    /// FCVT between precisions.
    FpConvert {
        from: Size,
        to: Size,
        rd: u8,
        rn: u8,
    },
    /// FMOV with an immediate: the value's bits in precision `size`.
    FpImm {
        size: Size,
        rd: u8,
        bits: u64,
    },
    /// Between a general register and a floating point one: `fbits` is the fixed point position,
    /// 0 for integers. `top` moves the upper half of a 128-bit register.
    FpInt {
        sf: bool,
        size: Size,
        rd: u8,
        rn: u8,
        fbits: u8,
        top: bool,
    },
    /// DUP, INS, SMOV and UMOV. `rd` and `rn` are of the file the operation gives them; `index` is
    /// the element written or read, `index2` the source element of INS from an element.
    Lane {
        size: Size,
        q: bool,
        sf: bool,
        rd: u8,
        rn: u8,
        index: u8,
        index2: u8,
    },
    /// A vector (`q`: 128 bits) or SIMD scalar operation on elements of `size`, with up to four
    /// registers. Widening and narrowing operations take `size` from the narrow side, and `q` then
    /// picks which half of the narrow register.
    Vec {
        size: Size,
        q: bool,
        scalar: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        ra: u8,
    },
    /// The same with an immediate: a shift amount, a fixed point position, a byte index, a rotation
    /// in degrees, or the expanded value of MOVI and FMOV.
    VecImm {
        size: Size,
        q: bool,
        scalar: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        imm: u64,
    },
    /// A vector with one element of `rm` (by element), and a rotation in degrees for FCMLA.
    VecElem {
        size: Size,
        q: bool,
        scalar: bool,
        rd: u8,
        rn: u8,
        rm: u8,
        index: u8,
        rotate: u16,
    },
}

/// One decoded instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Insn {
    pub op: Op,
    pub args: Args,
}

/// What an instruction does to the program counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Next,
    Branch,
    CondBranch,
    Call,
    IndirectBranch,
    IndirectCall,
    Return,
    Exception,
    /// ERET: from an exception.
    ExceptionReturn,
}

impl Insn {
    pub(crate) const fn new(op: Op, args: Args) -> Self {
        Insn { op, args }
    }

    pub fn flow(&self) -> Flow {
        use Op::*;
        match self.op {
            B => Flow::Branch,
            Bcond | Cbz | Cbnz | Tbz | Tbnz => Flow::CondBranch,
            Bl => Flow::Call,
            Br | Braa | Brab | Braaz | Brabz => Flow::IndirectBranch,
            Blr | Blraa | Blrab | Blraaz | Blrabz => Flow::IndirectCall,
            Ret | Retaa | Retab => Flow::Return,
            Svc | Hvc | Smc | Brk | Hlt | Udf => Flow::Exception,
            Eret | Eretaa | Eretab | Drps => Flow::ExceptionReturn,
            _ => Flow::Next,
        }
    }

    /// Whether it writes NZCV. MSR to the NZCV system register isn't counted.
    pub fn writes_flags(&self) -> bool {
        use Op::*;
        matches!(
            self.op,
            Adds | Subs
                | Ands
                | Bics
                | Adcs
                | Sbcs
                | Ccmn
                | Ccmp
                | Rmif
                | Setf8
                | Setf16
                | Cfinv
                | Axflag
                | Xaflag
                | Fcmp
                | Fcmpe
                | Fccmp
                | Fccmpe
                | Fjcvtzs
        )
    }

    /// Whether what it does depends on NZCV. MRS of the NZCV system register isn't counted.
    pub fn reads_flags(&self) -> bool {
        use Op::*;
        matches!(self.op, Bcond | Adc | Adcs | Sbc | Sbcs | Csel | Csinc | Csinv | Csneg | Ccmn | Ccmp | Fcsel | Fccmp | Fccmpe)
            || matches!(self.op, Cfinv | Axflag | Xaflag)
    }

    /// The architecture extension it belongs to.
    pub fn feature(&self) -> Feature {
        feature::of(self)
    }
}

/// Decodes one instruction word; `None` is the undefined instruction.
pub fn decode(word: u32) -> Option<Insn> {
    match (word >> 25) & 15 {
        // UDF: the top 16 bits are zero.
        0b0000 => (word >> 16 == 0).then_some(Insn::new(Op::Udf, Args::Imm { imm: word & 0xffff })),
        0b1000 | 0b1001 => int::immediate(word),
        0b1010 | 0b1011 => branch::decode(word),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => mem::decode(word),
        0b0101 | 0b1101 => int::register(word),
        0b0111 | 0b1111 => fp::decode(word),
        // SVE, SME and unallocated.
        _ => None,
    }
}

/// Bits `hi` down to `lo` of `word`.
const fn bits(word: u32, hi: u32, lo: u32) -> u32 {
    (word >> lo) & (u32::MAX >> (31 - (hi - lo)))
}

const fn bit(word: u32, n: u32) -> bool {
    (word >> n) & 1 != 0
}

/// The low `n` bits of `value` as a two's complement number.
const fn signed(value: u32, n: u32) -> i64 {
    ((value as u64) << (64 - n)) as i64 >> (64 - n)
}
