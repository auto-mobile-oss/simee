//! A decoded instruction: what it is, its operands, and what it does to control flow and flags.

use iced_x86::{CodeSize, Instruction, InstructionInfoFactory, OpAccess, OpKind};

use crate::{Feature, Flow, Form, MAX_LEN, Op, Reg};

/// One decoded instruction and the bytes it was, 56 bytes and `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Insn(Instruction, [u8; MAX_LEN]);

/// RFLAGS bits by what an instruction does with them, each a mask in RFLAGS' own layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags {
    /// Read before anything is written.
    pub read: u64,
    /// Written with a value that depends on the operands.
    pub written: u64,
    /// Always 0 afterwards.
    pub cleared: u64,
    /// Always 1 afterwards.
    pub set: u64,
    /// Left with a value the manuals don't define.
    pub undefined: u64,
}

/// What an instruction reads and writes of the registers, those that it doesn't name included. Each is a mask: bit n is general register
/// n, and bit 16 + n vector register n.
///
/// Where the manual leaves a doubt it is in `reads` and `writes`, and not in `replaces`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Uses {
    pub reads: u64,
    pub writes: u64,
    /// Of `writes`, those in which nothing of the old value is left.
    pub replaces: u64,
    /// Of `writes`, those that go on by a step whatever the data is: RSP in `push`, and RSI, RDI and RCX in `rep movs`.
    pub steps: u64,
}

impl Uses {
    /// The arithmetic flags.
    pub const FLAGS: u64 = 1 << 32;
    /// The x87 registers and what belongs to them, MMX included.
    pub const X87: u64 = 1 << 33;
    pub const MXCSR: u64 = 1 << 34;
    /// Segment registers and their bases, and the flags that aren't arithmetic.
    pub const SYSTEM: u64 = 1 << 35;
    pub const VECTORS: u64 = 0xffff << 16;
    pub const ALL: u64 = (1 << 36) - 1;

    pub const fn gpr(n: usize) -> u64 {
        1 << n
    }
    pub const fn vector(n: usize) -> u64 {
        1 << (16 + n)
    }
}

/// An explicit operand. What an instruction uses without naming it in its encoding (`push`'s stack
/// slot, `mul`'s RDX:RAX) isn't listed: that is part of what its form means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operand {
    Reg(Reg),
    Mem(Mem),
    /// Sign-extended where the instruction does so, to its operand size and no further.
    Imm(u64),
    /// A near branch's target, relative ones resolved.
    Near(u64),
    /// A far branch's target.
    Far {
        selector: u16,
        offset: u32,
    },
}

/// A memory operand: `seg:[base + index * scale + disp]`, in arithmetic modulo the address size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mem {
    /// The segment after any override; in 64-bit mode only FS and GS have a base.
    pub seg: Reg,
    pub base: Option<Reg>,
    /// A general register; an XMM or YMM register in AVX2's gathers.
    pub index: Option<Reg>,
    /// 1, 2, 4 or 8.
    pub scale: u8,
    /// Sign-extended to the address size. The whole address when [`Mem::rip_relative`].
    pub disp: u64,
    /// The encoding was RIP-relative: `disp` is the address, `base` and `index` are `None`.
    pub rip_relative: bool,
    /// 2, 4 or 8 bytes: the width the address wraps at.
    pub addr_size: u8,
    /// Bytes read or written; 0 where the instruction accesses none (`lea`, `invlpg`, `prefetch`, a NOP) or
    /// a size only the CPU's state gives (`xsave`).
    pub size: u16,
}

impl Mem {
    /// The offset in [`Mem::seg`], given the registers' values (whole registers or not: they are cut to
    /// the address size). The caller adds the segment's base.
    pub fn offset(&self, mut value: impl FnMut(Reg) -> u64) -> u64 {
        let mask = match self.addr_size {
            2 => 0xffff,
            4 => 0xffff_ffff,
            _ => u64::MAX,
        };
        let base = self.base.map_or(0, &mut value);
        let index = self.index.map_or(0, |r| {
            let v = value(r);
            // `xlat` indexes with AL alone.
            if r == Reg::AL { v & 0xff } else { v }
        });
        base.wrapping_add(index.wrapping_mul(u64::from(self.scale))).wrapping_add(self.disp) & mask
    }
}

/// The explicit operands of an instruction, in Intel's order (the destination first).
#[derive(Debug, Clone)]
pub struct Operands<'a> {
    insn: &'a Insn,
    next: u32,
}

impl Iterator for Operands<'_> {
    type Item = Operand;

    fn next(&mut self) -> Option<Operand> {
        let operand = self.insn.operand(self.next)?;
        self.next += 1;
        Some(operand)
    }
}

impl Insn {
    /// `bytes` starts with the instruction.
    #[inline]
    pub(crate) fn new(insn: Instruction, bytes: &[u8]) -> Self {
        let mut all = [0; MAX_LEN + 1];
        // A copy of a fixed length is a move or two, and one of the instruction's length a call.
        match bytes.first_chunk::<MAX_LEN>() {
            Some(most) => all[..MAX_LEN].copy_from_slice(most),
            None => all[..bytes.len()].copy_from_slice(bytes),
        }
        let [own @ .., _] = (u128::from_le_bytes(all) & !(u128::MAX << (8 * insn.len()))).to_le_bytes();
        Self(insn, own)
    }

    /// The instruction form, `Mov_r64_rm64`: the encoding and its operand sizes.
    pub const fn form(&self) -> Form {
        self.0.code()
    }

    /// The operation, `Mov`, whatever its operands.
    pub fn op(&self) -> Op {
        self.0.mnemonic()
    }

    /// The bytes it takes, 1 to 15.
    #[allow(clippy::len_without_is_empty)]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    /// The bytes it was decoded from as a number, the first in the low bits, and zeros after the last.
    #[inline]
    pub fn word(&self) -> u128 {
        let mut all = [0; MAX_LEN + 1];
        all[..MAX_LEN].copy_from_slice(&self.1);
        u128::from_le_bytes(all)
    }

    /// The bytes it was decoded from.
    pub fn bytes(&self) -> &[u8] {
        &self.1[..self.len()]
    }

    /// Its bytes from the opcode on (0F and all), and the REX prefix before them, or 0.
    pub fn opcode(&self) -> (u8, &[u8]) {
        let bytes = self.bytes();
        let is_prefix = |b: &&u8| matches!(**b, 0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3);
        let long = self.0.code_size() == CodeSize::Code64;
        let is_rex = |b: u8| long && b & 0xf0 == 0x40;
        // A REX prefix that another prefix follows means nothing (SDM 2A 2.2.1).
        let at = bytes.iter().take_while(|b| is_prefix(b) || is_rex(**b)).count();
        let rex = if at > 0 && is_rex(bytes[at - 1]) { bytes[at - 1] } else { 0 };
        (rex, &bytes[at..])
    }

    /// Where it is.
    pub const fn pc(&self) -> u64 {
        self.0.ip()
    }

    /// Where the next one is.
    pub const fn next_pc(&self) -> u64 {
        self.0.next_ip()
    }

    /// Operand `n`, or `None` past the last.
    pub fn operand(&self, n: u32) -> Option<Operand> {
        let i = &self.0;
        if n >= i.op_count() {
            return None;
        }
        Some(match i.op_kind(n) {
            OpKind::Register => Operand::Reg(i.op_register(n)),
            OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64 => Operand::Near(i.near_branch_target()),
            OpKind::FarBranch16 => Operand::Far { selector: i.far_branch_selector(), offset: i.far_branch16().into() },
            OpKind::FarBranch32 => Operand::Far { selector: i.far_branch_selector(), offset: i.far_branch32() },
            OpKind::Memory => Operand::Mem(self.modrm_mem()),
            OpKind::MemorySegSI => Operand::Mem(self.string_mem(i.memory_segment(), Reg::SI)),
            OpKind::MemorySegESI => Operand::Mem(self.string_mem(i.memory_segment(), Reg::ESI)),
            OpKind::MemorySegRSI => Operand::Mem(self.string_mem(i.memory_segment(), Reg::RSI)),
            OpKind::MemorySegDI => Operand::Mem(self.string_mem(i.memory_segment(), Reg::DI)),
            OpKind::MemorySegEDI => Operand::Mem(self.string_mem(i.memory_segment(), Reg::EDI)),
            OpKind::MemorySegRDI => Operand::Mem(self.string_mem(i.memory_segment(), Reg::RDI)),
            // A string instruction's destination: always ES, whatever the prefixes.
            OpKind::MemoryESDI => Operand::Mem(self.string_mem(Reg::ES, Reg::DI)),
            OpKind::MemoryESEDI => Operand::Mem(self.string_mem(Reg::ES, Reg::EDI)),
            OpKind::MemoryESRDI => Operand::Mem(self.string_mem(Reg::ES, Reg::RDI)),
            OpKind::Immediate8to16 => Operand::Imm((i.immediate8to16() as u16).into()),
            OpKind::Immediate8to32 => Operand::Imm((i.immediate8to32() as u32).into()),
            _ => Operand::Imm(i.immediate(n)),
        })
    }

    /// Every explicit operand.
    pub const fn operands(&self) -> Operands<'_> {
        Operands { insn: self, next: 0 }
    }

    /// The memory operand, if it has one (`movs` and `cmps` have two: see [`Insn::operands`]).
    pub fn mem(&self) -> Option<Mem> {
        let i = &self.0;
        // Nearly always the one that ModRM names: no need to make operands of the others.
        if (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory) {
            return Some(self.modrm_mem());
        }
        self.operands().find_map(|o| if let Operand::Mem(m) = o { Some(m) } else { None })
    }

    /// The bytes the memory operand takes.
    fn mem_size(&self) -> u16 {
        // The table has a size for these too, but none of them touches memory or faults on it (SDM 2B, NOP and PREFETCHh).
        if matches!(
            self.op(),
            Op::Nop
                | Op::Reservednop
                | Op::Prefetchnta
                | Op::Prefetcht0
                | Op::Prefetcht1
                | Op::Prefetcht2
                | Op::Prefetchw
                | Op::Prefetchwt1
        ) {
            return 0;
        }
        u16::try_from(self.0.memory_size().size()).unwrap_or(0)
    }

    fn string_mem(&self, seg: Reg, base: Reg) -> Mem {
        let addr_size = base.size() as u8;
        Mem { seg, base: Some(base), index: None, scale: 1, disp: 0, rip_relative: false, addr_size, size: self.mem_size() }
    }

    fn modrm_mem(&self) -> Mem {
        let i = &self.0;
        let some = |r: Reg| (r != Reg::None).then_some(r);
        let (base, index) = (some(i.memory_base()), some(i.memory_index()));
        let rip_relative = i.is_ip_rel_memory_operand();
        let addr_size = match base.or(index.filter(|r| r.is_gpr())) {
            Some(r) => r.size() as u8,
            // No register: the displacement's own size is the address size.
            None => i.memory_displ_size() as u8,
        };
        Mem {
            seg: i.memory_segment(),
            base: base.filter(|_| !rip_relative),
            index,
            scale: i.memory_index_scale() as u8,
            disp: i.memory_displacement64(),
            rip_relative,
            addr_size,
            size: self.mem_size(),
        }
    }

    /// LOCK: the read and the write of the memory operand are one atomic step. `xchg` with memory is
    /// atomic without it.
    pub const fn lock(&self) -> bool {
        self.0.has_lock_prefix()
    }

    /// REP on a string instruction, REPE on `cmps` and `scas`. False on others, where the byte is
    /// ignored (`rep ret`).
    pub const fn rep(&self) -> bool {
        self.0.is_string_instruction() && self.0.has_rep_prefix()
    }

    /// REPNE on a string instruction.
    pub const fn repne(&self) -> bool {
        self.0.is_string_instruction() && self.0.has_repne_prefix()
    }

    /// Where control goes next.
    pub fn flow(&self) -> Flow {
        self.0.flow_control()
    }

    /// Whether control may go somewhere else than the next instruction: a branch, a trap, or no
    /// instruction at all. What changes the mode of the code after it (`popf`, `mov cr0`, `stac`) isn't counted.
    pub fn ends_block(&self) -> bool {
        self.flow() != Flow::Next
    }

    /// Whether it raises #GP outside ring 0, always. Those that depend on more than the ring (`in` and `cli`
    /// on IOPL, `rdtsc` on CR4.TSD) are for the caller to judge, as are `stac` and `clac`, which raise #UD.
    pub fn privileged(&self) -> bool {
        let depends = matches!(self.op(), Op::In | Op::Out | Op::Cli | Op::Sti | Op::Stac | Op::Clac)
            || matches!(self.op(), Op::Insb | Op::Insw | Op::Insd | Op::Outsb | Op::Outsw | Op::Outsd);
        self.0.is_privileged() && !depends
    }

    /// Whether every flag may stay as it was, whatever [`Insn::flags`] says is written: a shift or rotate by
    /// CL whose masked count is 0, `rep cmps` or `rep scas` with a count of 0 (SDM 2B), and, by the
    /// manual, `fcomi` and its kind when they raise an x87 exception that isn't masked (SDM 2A), though CPUs were seen to set
    /// them. What was in the flags before is then still wanted after.
    pub fn may_keep_flags(&self) -> bool {
        let by_cl =
            matches!(self.op(), Op::Shl | Op::Sal | Op::Shr | Op::Sar | Op::Rol | Op::Ror | Op::Rcl | Op::Rcr | Op::Shld | Op::Shrd)
                && self.operands().last() == Some(Operand::Reg(Reg::CL));
        by_cl
            || matches!(self.op(), Op::Fcomi | Op::Fcomip | Op::Fucomi | Op::Fucomip)
            || (self.rep() || self.repne()) && self.flags().written != 0
    }

    /// What it does to RFLAGS, when it does anything ([`Insn::may_keep_flags`]). TF, IOPL, NT and ID aren't
    /// listed for `popf` and `iret`.
    pub fn flags(&self) -> Flags {
        Flags {
            read: rflags(self.0.rflags_read()),
            written: rflags(self.0.rflags_written()),
            cleared: rflags(self.0.rflags_cleared()),
            set: rflags(self.0.rflags_set()),
            undefined: rflags(self.0.rflags_undefined()),
        }
    }
}

impl Insn {
    /// Takes about as long as decoding.
    pub fn uses(&self) -> Uses {
        use OpAccess::{CondRead, CondWrite, Read, ReadCondWrite, ReadWrite, Write};
        const ARITHMETIC: u64 = 0x8d5;
        let mut u = Uses::default();
        let mut factory = InstructionInfoFactory::new();
        for used in factory.info(&self.0).used_registers() {
            let full = used.register().full_register();
            let bit = match used.register() {
                Reg::RIP | Reg::EIP => continue,
                r if r.is_gpr() => Uses::gpr(full.number()),
                r if r.is_vector_register() => Uses::vector(full.number() % 16),
                r if r.is_st() || r.is_mm() => Uses::X87,
                _ => Uses::SYSTEM,
            };
            let access = used.access();
            if matches!(access, Read | CondRead | ReadWrite | ReadCondWrite) {
                u.reads |= bit;
            }
            if matches!(access, Write | CondWrite | ReadWrite | ReadCondWrite) {
                u.writes |= bit;
            }
            // One of 32 bits has its upper half zeroed (SDM volume 1, 3.4.1.1). A vector register's may stay.
            if matches!(access, Write | ReadWrite) && used.register().is_gpr() && used.register().size() >= 4 {
                u.replaces |= bit;
            }
        }
        let flags = self.flags();
        let modified = flags.written | flags.cleared | flags.set | flags.undefined;
        if flags.read & ARITHMETIC != 0 {
            u.reads |= Uses::FLAGS;
        }
        if modified & ARITHMETIC != 0 {
            u.writes |= Uses::FLAGS;
        }
        if modified & ARITHMETIC == ARITHMETIC && !self.may_keep_flags() {
            u.replaces |= Uses::FLAGS;
        }
        if modified & !ARITHMETIC != 0 {
            u.writes |= Uses::SYSTEM;
        }
        if self.0.cpuid_features().iter().any(|f| matches!(f, Feature::FPU | Feature::FPU287 | Feature::FPU387)) {
            u.reads |= Uses::X87;
            u.writes |= Uses::X87;
        }
        if (u.reads | u.writes) & Uses::VECTORS != 0 {
            // Exceptions leave their flags there. That it also has the rounding is `ldmxcsr`'s matter below.
            u.writes |= Uses::MXCSR;
        }
        match self.op() {
            // What comes after works by another rounding.
            Op::Ldmxcsr | Op::Vldmxcsr => u.writes |= Uses::MXCSR | Uses::VECTORS,
            Op::Stmxcsr | Op::Vstmxcsr => u.reads |= Uses::MXCSR,
            Op::Fxsave | Op::Fxsave64 | Op::Xsave | Op::Xsave64 | Op::Xsaveopt | Op::Xsaveopt64 | Op::Xsavec | Op::Xsavec64 => {
                u.reads |= Uses::MXCSR | Uses::VECTORS | Uses::X87;
            }
            Op::Fxrstor | Op::Fxrstor64 | Op::Xrstor | Op::Xrstor64 => u.writes |= Uses::MXCSR | Uses::VECTORS | Uses::X87,
            Op::Wrfsbase | Op::Wrgsbase | Op::Popfq | Op::Iretq => u.writes |= Uses::SYSTEM,
            _ => {}
        }
        let string = Uses::gpr(1) | Uses::gpr(6) | Uses::gpr(7);
        // How far a repeated compare gets is up to the data.
        if self.0.is_string_instruction() && !((self.rep() || self.repne()) && flags.written != 0) {
            u.steps = u.writes & string;
        }
        let rsp = self.0.op_kind(0) == OpKind::Register && self.0.op0_register().full_register() == Reg::RSP;
        if matches!(self.op(), Op::Push | Op::Pushfq | Op::Pop | Op::Popfq | Op::Call | Op::Ret) && !rsp {
            u.steps = u.writes & Uses::gpr(4);
        }
        u
    }
}

/// iced's flag bits as RFLAGS' own.
fn rflags(bits: u32) -> u64 {
    use iced_x86::RflagsBits as B;
    const MAP: [(u32, u64); 9] = [
        (B::CF, 1),
        (B::PF, 1 << 2),
        (B::AF, 1 << 4),
        (B::ZF, 1 << 6),
        (B::SF, 1 << 7),
        (B::IF, 1 << 9),
        (B::DF, 1 << 10),
        (B::OF, 1 << 11),
        (B::AC, 1 << 18),
    ];
    MAP.iter().filter(|(b, _)| bits & b != 0).fold(0, |all, (_, f)| all | f)
}
