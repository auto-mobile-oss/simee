//! Integer instructions: the guest's own opcode, emitted again with operands where this translator keeps
//! them. What an instruction does is then the host CPU's business; what has to be known here is which
//! operands it reads and writes ([`Shape`]), and what becomes of the flags.

use std::mem::offset_of;

use emu_x86cpu::{Blocked, CodeMode, Msrs, Segment, offset, rflags, seg};
use emu_x86dec::{Insn, Op, Operand as Of, Reg};
use emu_x86math::Term;

use crate::emit::{Address, Alu, Asm, Bytes, E, NE, Opcode, Rm};
use crate::flags::{ARITHMETIC, Flags, Source, given, needed, save};
use crate::flow::{Cold, Flow};
use crate::mem::{Access, Place};
use crate::regs::{Home, RAX, RBP, RCX, RDI, RDX, RSI, RSP, SCRATCH, SCRATCH2, STACK, bit, home};
use crate::{APART, Gen, Tally, area};

pub(crate) const READ: Access = Access { write: false, size: 8, locked: false };
pub(crate) const WRITE: Access = Access { write: true, size: 8, locked: false };
/// Where a push goes in 64-bit code.
pub(crate) const TOP: Place = Place::Stack(-8);
/// Where the guest's state says that an `sti` holds interrupts back.
const AFTER_STI: usize = area::STATE + offset::BLOCKED + offset_of!(Blocked, after_sti);
/// The generator's own word in the area, for a value across a second check.
pub(crate) const SPILL: Rm = Rm::area(area::SPILL);

/// An instruction's bytes, taken apart (SDM 2A chapter 2). The decoder has said that they are one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Raw {
    pub opcode: Opcode,
    pub rex: u8,
    /// ModRM, or 0 where there is none.
    pub modrm: u8,
    /// The last 8 bytes, a constant's place.
    tail: u64,
    /// 32-bit code (SDM 3A 2.2): 40 to 4F are `inc` and `dec`, not REX prefixes, and the stack's slots are 4 bytes.
    pub compat: bool,
}

impl Raw {
    #[cfg(test)]
    pub fn new(insn: &Insn) -> Raw {
        Raw::of(insn, false)
    }

    pub fn of(insn: &Insn, compat: bool) -> Raw {
        let word = insn.word();
        let mut bytes = word;
        let mut opcode = Opcode { lock: false, osize: false, rep: 0, w: false, map: 0, byte: 0 };
        loop {
            match bytes as u8 {
                0x66 => opcode.osize = true,
                b @ (0xf2 | 0xf3) => opcode.rep = b,
                0xf0 => opcode.lock = true,
                0x26 | 0x2e | 0x36 | 0x3e | 0x64 | 0x65 | 0x67 => {}
                _ => break,
            }
            bytes >>= 8;
        }
        let mut rex = 0;
        if !compat && bytes as u8 & 0xf0 == 0x40 {
            rex = bytes as u8;
            bytes >>= 8;
        }
        opcode.w = rex & 8 != 0;
        // REX.W wins over 66 where that is the operand size, and it is in every map used here.
        opcode.osize &= !opcode.w;
        // An opcode and its ModRM byte.
        let mut rest = bytes as u32;
        if rest as u8 == 0x0f {
            (opcode.map, rest) = match (rest >> 8) as u8 {
                0x38 => (2, rest >> 16),
                0x3a => (3, rest >> 16),
                _ => (1, rest >> 8),
            };
        }
        opcode.byte = rest as u8;
        Raw { opcode, rex, modrm: (rest >> 8) as u8, tail: (word << (128 - 8 * insn.len()) >> 64) as u64, compat }
    }

    /// The operand size without a byte-sized opcode: 2, 4 or 8.
    fn size(&self) -> u8 {
        if self.opcode.w {
            8
        } else if self.opcode.osize {
            2
        } else {
            4
        }
    }

    pub fn reg(&self) -> u8 {
        self.modrm >> 3 & 7 | (self.rex & 4) << 1
    }

    /// ModRM's low bits, or the opcode's, as a register.
    pub fn low(&self, bits: u8) -> u8 {
        bits & 7 | (self.rex & 1) << 3
    }

    /// What a push or a pop moves, without a 66 prefix.
    pub fn slot(&self) -> u8 {
        if self.compat { 4 } else { 8 }
    }

    pub fn is_memory(&self) -> bool {
        self.modrm < 0xc0
    }

    /// The same, sign-extended.
    pub fn value(&self, len: u8) -> i64 {
        if len == 0 {
            return 0;
        }
        self.tail as i64 >> (64 - 8 * u32::from(len))
    }
}

/// What an instruction does with an operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Use {
    None,
    Read,
    Write,
    /// Reads and writes, or writes only sometimes.
    Update,
}

impl Use {
    fn writes(self) -> bool {
        matches!(self, Use::Write | Use::Update)
    }
}

/// A register operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Operand {
    pub how: Use,
    /// Bytes: 1, 2, 4 or 8 (16 in memory).
    pub size: u8,
}

pub(crate) const NONE: Operand = Operand { how: Use::None, size: 0 };

pub(crate) fn read(size: u8) -> Operand {
    Operand { how: Use::Read, size }
}

pub(crate) fn write(size: u8) -> Operand {
    Operand { how: Use::Write, size }
}

fn update(size: u8) -> Operand {
    Operand { how: Use::Update, size }
}

/// How an instruction is translated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Its own opcode, with a ModRM byte.
    Modrm,
    /// Its own opcode and constant, on registers that are where the guest has them.
    Fixed,
    /// Nothing to do.
    Nop,
    /// A constant to a register.
    Constant(u64),
    Lea,
    /// The value is a register, a constant, or the memory operand.
    Push(Option<i32>),
    Pop,
    Leave,
    /// `ldmxcsr`.
    LoadMxcsr,
    /// `pop` to memory.
    PopTo,
    PushFlags,
    /// `cli`.
    Hold,
    /// `sti`.
    Release,
    PopFlags,
    /// `stac`, or `clac`.
    Access(bool),
    /// `mov` from a segment register, by number.
    Selector(u8),
    /// `rdtsc`, or `rdtscp`.
    Counter {
        aux: bool,
    },
    /// `rep movs`, or `rep stos`.
    String {
        moves: bool,
        size: u8,
    },
    /// `repe cmps`, or `repne scas`.
    Compare {
        moves: bool,
        size: u8,
    },
    /// `swapgs`.
    SwapGs,
    Flow(Flow),
}

/// What the generator has to know about an instruction to emit it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape {
    pub kind: Kind,
    pub opcode: Opcode,
    /// ModRM's register: a guest register, or the opcode's digit when its use is `None`.
    pub reg: u8,
    pub reg_is: Operand,
    /// ModRM's other operand when it is a register; memory is [`Shape::memory`].
    pub rm: u8,
    pub rm_is: Operand,
    pub memory: Option<(Place, Access)>,
    /// Bytes of constant at the end.
    pub imm: u8,
    /// Registers it writes without naming them.
    pub implicit: u16,
    /// It can raise a host fault that is the guest's, with its operands checked.
    pub traps: bool,
    /// It uses the x87 or MMX registers.
    pub x87: bool,
    pub flags: Effect,
    /// It reads some of the arithmetic flags.
    pub reads_flags: bool,
}

/// What an instruction does to the guest's arithmetic flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Neither reads nor writes them.
    None,
    /// Reads some, or writes only some: the others have to be in place before.
    Part,
    /// Reads some, writes none.
    Read,
    /// Writes all of them, whatever they were.
    Full,
}

/// An instruction on its way through the generator.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Decoded {
    pub insn: Insn,
    pub raw: Raw,
    pub shape: Shape,
    /// Whether somebody may look at the flags it leaves before they are all overwritten.
    pub flags_wanted: bool,
}

impl Shape {
    /// `None` for an instruction that is left to the interpreter.
    pub fn new(insn: &Insn, raw: &Raw) -> Option<Shape> {
        let mut s = Shape::of_opcode(insn, raw)?;
        (s.flags, s.reads_flags) = effect(insn, raw, &s);
        // What isn't a string or a branch has no use for F2 and F3 but as part of the opcode, where they
        // are kept.
        if s.reg_is.how == Use::None && s.opcode.byte == raw.opcode.byte {
            s.reg = raw.modrm >> 3 & 7;
        }
        let registers = s.kind == Kind::Modrm && raw.opcode.byte == s.opcode.byte && insn.op() != Op::Bswap && !raw.is_memory();
        if s.rm_is != NONE
            && !registers
            && let Some(m) = insn.mem()
        {
            // `xchg` with memory is locked, prefix or not (SDM 3A 11.1.2.1).
            let locked = s.opcode.lock || insn.op() == Op::Xchg;
            let access = Access { write: s.rm_is.how.writes(), size: s.rm_is.size.into(), locked };
            s.memory = Some((Place::new(&m).filter(|p| p.fits(access))?, access));
        }
        if raw.compat {
            s.memory = s.memory.map(|(place, access)| (place.compat(), access));
        }
        s.encodes(raw).then_some(s)
    }

    fn of_opcode(insn: &Insn, raw: &Raw) -> Option<Shape> {
        let size = raw.size();
        let mut s = Shape {
            kind: Kind::Modrm,
            opcode: raw.opcode,
            reg: raw.reg(),
            reg_is: NONE,
            rm: raw.low(raw.modrm),
            rm_is: NONE,
            memory: None,
            imm: 0,
            implicit: 0,
            traps: false,
            x87: false,
            flags: Effect::None,
            reads_flags: false,
        };
        // An F2 or F3 that means nothing: only the opcodes below that need one get it back.
        s.opcode.rep = 0;
        // Constants of the operand's size, but at most 4 bytes.
        let word = size.min(4);
        match raw.opcode.map {
            0 => s.one_byte(insn, raw, size, word)?,
            1 => s.two_bytes(insn, raw, size)?,
            2 => {
                // crc32: F2 0F 38 F0 and F1.
                if insn.op() != Op::Crc32 {
                    return None;
                }
                s.opcode.rep = 0xf2;
                s.reg_is = update(if raw.opcode.w { 8 } else { 4 });
                s.rm_is = read(if raw.opcode.byte == 0xf0 { 1 } else { size });
            }
            _ => return None,
        }
        Some(s)
    }

    /// Volume 2D, table A-2.
    fn one_byte(&mut self, insn: &Insn, raw: &Raw, size: u8, word: u8) -> Option<()> {
        let byte = raw.opcode.byte;
        // Most opcodes come in pairs, the even one for bytes.
        let sized = if byte & 1 == 0 { 1 } else { size };
        let slot = raw.slot();
        if raw.compat {
            match byte {
                // `inc` and `dec` of a register: REX prefixes to the host, so as FF /0 and /1.
                0x40..=0x4f => {
                    self.opcode.byte = 0xff;
                    (self.reg, self.rm, self.rm_is) = (byte >> 3 & 1, byte & 7, update(size));
                    return Some(());
                }
                // `mov` between the accumulator and an address: thread-local storage is read this way. As 88 to 8B.
                0xa0..=0xa3 => {
                    self.opcode.byte = [0x8a, 0x8b, 0x88, 0x89][usize::from(byte & 3)];
                    self.reg = RAX;
                    (self.reg_is, self.rm_is) = if byte < 0xa2 { (write(sized), read(sized)) } else { (read(sized), write(sized)) };
                    return Some(());
                }
                // `arpl`, which is `movsxd` to the host; `pushf`, `popf`, `pop` to memory and selectors are rare.
                0x63 | 0x8c | 0x9c | 0x9d => return None,
                0x8f if raw.is_memory() => return None,
                _ => {}
            }
        }
        match byte {
            0..=0x3f if byte & 7 < 6 => {
                let to = if byte >> 3 == 7 { read } else { update };
                match byte & 7 {
                    0 | 1 => (self.reg_is, self.rm_is) = (read(sized), to(sized)),
                    2 | 3 => (self.reg_is, self.rm_is) = (to(sized), read(sized)),
                    // The accumulator and a constant: the same as 80 and 81, a byte longer.
                    _ => self.accumulator(0x80 | byte & 1, byte >> 3, to(sized), sized.min(word)),
                }
            }
            0x50..=0x57 if size != 2 => {
                (self.kind, self.rm, self.rm_is) = (Kind::Push(None), raw.low(byte), read(slot));
                self.implicit = bit(RSP);
            }
            0x58..=0x5f if size != 2 => {
                (self.kind, self.rm, self.rm_is) = (Kind::Pop, raw.low(byte), write(slot));
                self.implicit = bit(RSP);
            }
            0x63 if size != 2 => (self.reg_is, self.rm_is) = (write(size), read(4)),
            0x68 | 0x6a if size != 2 => {
                self.kind = Kind::Push(Some(raw.value(if byte == 0x68 { 4 } else { 1 }) as i32));
                self.implicit = bit(RSP);
            }
            0x69 => (self.reg_is, self.rm_is, self.imm) = (write(size), read(size), word),
            0x6b => (self.reg_is, self.rm_is, self.imm) = (write(size), read(size), 1),
            0x80 | 0x81 | 0x83 => {
                self.rm_is = if raw.modrm >> 3 & 7 == 7 { read(sized) } else { update(sized) };
                self.imm = if byte == 0x81 { word } else { 1 };
            }
            0x84 | 0x85 => (self.reg_is, self.rm_is) = (read(sized), read(sized)),
            // xchg is atomic with memory, lock prefix or not.
            0x86 | 0x87 => (self.reg_is, self.rm_is) = (update(sized), update(sized)),
            0x88 | 0x89 => (self.reg_is, self.rm_is) = (read(sized), write(sized)),
            0x8a | 0x8b => (self.reg_is, self.rm_is) = (write(sized), read(sized)),
            0x8d => {
                self.kind = Kind::Lea;
                self.reg_is = write(size);
                self.memory = Some((Place::new(&insn.mem()?)?, Access { write: false, size: 0, locked: false }));
            }
            // pop to a register, in its long form.
            0x8f if size != 2 && !raw.is_memory() => {
                (self.kind, self.rm_is, self.implicit) = (Kind::Pop, write(slot), bit(RSP));
            }
            // An address with rsp in it is the one after the pop (SDM 2B, POP).
            0x8f if size != 2 => {
                let mut m = insn.mem()?;
                if m.base.is_some_and(|r| r.is_gpr() && r.number() == usize::from(RSP)) {
                    m.disp = m.disp.wrapping_add(8);
                    // A 32-bit address is cut after the sum. In a 64-bit one that displacement has to be one still.
                    if m.addr_size == 8 && i32::try_from(m.disp as i64).is_err() {
                        return None;
                    }
                }
                let access = Access { write: true, size: 8, locked: false };
                (self.kind, self.implicit) = (Kind::PopTo, bit(RSP));
                self.memory = Some((Place::new(&m).filter(|p| p.fits(access))?, access));
            }
            0x9c if size != 2 => (self.kind, self.implicit) = (Kind::PushFlags, bit(RSP)),
            0x9d if size != 2 => (self.kind, self.implicit) = (Kind::PopFlags, bit(RSP)),
            // The register takes the selector and zeros (SDM 2B, MOV), memory 16 bits.
            0x8c if raw.reg() < 8 && raw.modrm >> 3 & 7 < 6 => {
                (self.kind, self.rm_is) = (Kind::Selector(raw.modrm >> 3 & 7), write(if raw.is_memory() { 2 } else { size }));
            }
            0xa4 | 0xa5 | 0xaa | 0xab if raw.opcode.rep != 0 => {
                let moves = byte < 0xa8;
                // With 64-bit addresses, and not from FS or GS.
                let plain = |m: emu_x86dec::Mem| m.addr_size == 8 && ![Reg::FS, Reg::GS].contains(&m.seg);
                if !insn.operands().all(|o| if let Of::Mem(m) = o { plain(m) } else { true }) {
                    return None;
                }
                (self.kind, self.implicit) = (Kind::String { moves, size: sized }, bit(RCX) | bit(RSI) | bit(RDI));
            }
            // `repe cmps` and `repne scas`. The other two prefixes are rare.
            0xa6 | 0xa7 | 0xae | 0xaf if raw.opcode.rep == if byte < 0xa8 { 0xf3 } else { 0xf2 } => {
                let moves = byte < 0xa8;
                let plain = |m: emu_x86dec::Mem| m.addr_size == 8 && ![Reg::FS, Reg::GS].contains(&m.seg);
                if !insn.operands().all(|o| if let Of::Mem(m) = o { plain(m) } else { true }) {
                    return None;
                }
                let writes = bit(RCX) | bit(RDI) | if moves { bit(RSI) } else { 0 };
                (self.kind, self.implicit) = (Kind::Compare { moves, size: sized }, writes);
            }
            0xfa => self.kind = Kind::Hold,
            0xfb => self.kind = Kind::Release,
            // `pause` ends the block: the machine counts them, for a vCPU that waits for one that has no CPU to run on.
            0x90 if insn.op() == Op::Pause => return None,
            0x90 if raw.rex & 1 == 0 => self.kind = Kind::Nop,
            // xchg with the accumulator, as 87.
            0x90..=0x97 => {
                self.opcode.byte = 0x87;
                (self.reg, self.reg_is) = (RAX, update(size));
                (self.rm, self.rm_is) = (raw.low(byte), update(size));
            }
            0x98 => (self.kind, self.implicit) = (Kind::Fixed, bit(RAX)),
            0x99 => (self.kind, self.implicit) = (Kind::Fixed, bit(RDX)),
            // sahf; lahf; cmc, clc and stc.
            0x9e | 0xf5 | 0xf8 | 0xf9 => self.kind = Kind::Fixed,
            0x9f => (self.kind, self.implicit) = (Kind::Fixed, bit(RAX)),
            0xa8 | 0xa9 => self.accumulator(0xf6 | byte & 1, 0, read(sized), sized.min(word)),
            0xb0..=0xb7 => {
                (self.kind, self.rm, self.rm_is) = (Kind::Constant(raw.value(1) as u64), raw.low(byte), write(1));
            }
            0xb8..=0xbf => {
                (self.kind, self.rm, self.rm_is) = (Kind::Constant(raw.value(size) as u64), raw.low(byte), write(size));
            }
            0xc0 | 0xc1 | 0xd0..=0xd3 => {
                self.rm_is = update(sized);
                self.imm = u8::from(byte < 0xd0);
            }
            0xc6 | 0xc7 if raw.modrm >> 3 & 7 == 0 => {
                self.imm = sized.min(word);
                self.rm_is = write(sized);
                if !raw.is_memory() {
                    (self.kind, self.imm) = (Kind::Constant(raw.value(self.imm) as u64), 0);
                }
            }
            0xc9 if size != 2 => (self.kind, self.implicit) = (Kind::Leave, bit(RSP) | bit(RBP)),
            0xf6 | 0xf7 => match raw.modrm >> 3 & 7 {
                0 | 1 => (self.rm_is, self.imm) = (read(sized), sized.min(word)),
                2 | 3 => self.rm_is = update(sized),
                n => {
                    self.rm_is = read(sized);
                    self.implicit = if sized == 1 { bit(RAX) } else { bit(RAX) | bit(RDX) };
                    self.traps = n >= 6;
                }
            },
            0xfe | 0xff if raw.modrm >> 3 & 7 < 2 => self.rm_is = update(sized),
            0xff if raw.modrm >> 3 & 7 == 6 && size != 2 => {
                (self.kind, self.rm_is, self.implicit) = (Kind::Push(None), read(slot), bit(RSP));
            }
            _ => return self.flow(insn, raw),
        }
        Some(())
    }

    /// Volume 2D, table A-3.
    fn two_bytes(&mut self, insn: &Insn, raw: &Raw, size: u8) -> Option<()> {
        let byte = raw.opcode.byte;
        let sized = if byte & 1 == 0 { 1 } else { size };
        // A mandatory prefix, or a feature the model lacks, makes these other instructions: go by the name.
        match insn.op() {
            // endbr64 without CET, the long nops and the prefetches.
            Op::Nop | Op::Reservednop | Op::Prefetchnta | Op::Prefetcht0 | Op::Prefetcht1 | Op::Prefetcht2 | Op::Prefetchw => {
                self.kind = Kind::Nop
            }
            Op::Lfence | Op::Mfence | Op::Sfence => {}
            Op::Swapgs => self.kind = Kind::SwapGs,
            Op::Rdtsc | Op::Rdtscp => {
                let aux = insn.op() == Op::Rdtscp;
                (self.kind, self.implicit) = (Kind::Counter { aux }, bit(RAX) | bit(RDX) | if aux { bit(RCX) } else { 0 });
            }
            Op::Stac | Op::Clac => self.kind = Kind::Access(insn.op() == Op::Stac),
            Op::Syscall | Op::Sysretq => self.flow(insn, raw)?,
            Op::Bsf | Op::Bsr => (self.reg_is, self.rm_is) = (update(size), read(size)),
            Op::Popcnt => {
                self.opcode.rep = 0xf3;
                (self.reg_is, self.rm_is) = (write(size), read(size));
            }
            Op::Movnti => (self.reg_is, self.rm_is) = (read(size), write(size)),
            Op::Bswap if size != 2 => {
                (self.kind, self.rm, self.rm_is) = (Kind::Modrm, raw.low(byte), update(size));
            }
            Op::Bt | Op::Bts | Op::Btr | Op::Btc => {
                self.rm_is = if insn.op() == Op::Bt { read(size) } else { update(size) };
                if byte == 0xba {
                    self.imm = 1;
                } else if raw.is_memory() {
                    // The register is a distance from the operand, which it may be far away from.
                    let mem = insn.mem()?;
                    // A 32-bit address wraps with the distance in it.
                    if size == 2 || mem.addr_size == 4 {
                        return None;
                    }
                    let access = Access { write: insn.op() != Op::Bt, size: size.into(), locked: self.opcode.lock };
                    self.memory = Some((Place::new(&mem)?.bit(raw.reg(), size)?, access));
                    self.reg_is = read(size);
                    self.rm_is = NONE;
                } else {
                    self.reg_is = read(size);
                }
            }
            Op::Shld | Op::Shrd => {
                (self.reg_is, self.rm_is) = (read(size), update(size));
                self.imm = u8::from(byte & 1 == 0);
            }
            Op::Imul => (self.reg_is, self.rm_is) = (update(size), read(size)),
            Op::Cmpxchg => {
                (self.reg_is, self.rm_is, self.implicit) = (read(sized), update(sized), bit(RAX));
            }
            Op::Xadd => (self.reg_is, self.rm_is) = (update(sized), update(sized)),
            Op::Cmpxchg8b | Op::Cmpxchg16b => {
                (self.rm_is, self.implicit) = (update(if raw.opcode.w { 16 } else { 8 }), bit(RAX) | bit(RDX));
                // A misaligned 16-byte operand.
                self.traps = raw.opcode.w;
            }
            Op::Movzx | Op::Movsx => {
                (self.reg_is, self.rm_is) = (write(size), read(if byte & 1 == 0 { 1 } else { 2 }));
            }
            _ => match byte {
                0x40..=0x4f => (self.reg_is, self.rm_is) = (update(size), read(size)),
                0x90..=0x9f => self.rm_is = write(1),
                _ => return self.flow(insn, raw),
            },
        }
        Some(())
    }

    /// An accumulator form as the one with a ModRM byte.
    fn accumulator(&mut self, byte: u8, digit: u8, how: Operand, imm: u8) {
        self.opcode.byte = byte;
        (self.reg, self.rm, self.rm_is, self.imm) = (digit, RAX, how, imm);
    }

    fn flow(&mut self, insn: &Insn, raw: &Raw) -> Option<()> {
        let (flow, implicit) = Flow::new(insn, raw)?;
        self.kind = Kind::Flow(flow);
        self.implicit = implicit;
        if let Flow::Indirect { .. } = flow {
            self.rm_is = read(raw.slot());
        }
        Some(())
    }

    /// Whether the operands' places on the host can go together in one instruction.
    fn encodes(&self, raw: &Raw) -> bool {
        let high = |o: Operand, r: u8| o.how != Use::None && o.size == 1 && raw.rex == 0 && (4..8).contains(&r);
        let reg_high = high(self.reg_is, self.reg);
        let rm_high = self.memory.is_none() && high(self.rm_is, self.rm);
        // A REX prefix, which ah to bh don't allow, for the one register below 8 that lives above it.
        let rsp = |o: Operand, r: u8| o.how != Use::None && o.size != 1 && r == RSP;
        // Memory is addressed through r10, and the way around that changes al or its like for a moment.
        let accumulator = self.implicit != 0;
        // An access through the kept entry can fault, and finds every register where it belongs.
        let stack = matches!(self.memory, Some((Place::Stack(_), _)));
        !(rm_high && rsp(self.reg_is, self.reg) || reg_high && self.memory.is_some() && (accumulator || stack))
    }

    /// Whether it may fault or leave the block, and show the flags it found.
    pub fn shows_flags(&self) -> bool {
        match self.kind {
            Kind::Push(_) | Kind::Pop | Kind::PopTo | Kind::PushFlags | Kind::PopFlags | Kind::Leave | Kind::LoadMxcsr => true,
            Kind::Release | Kind::String { .. } | Kind::Compare { .. } | Kind::Flow(_) => true,
            Kind::Selector(_) => self.memory.is_some(),
            Kind::Modrm => self.memory.is_some() || self.traps,
            Kind::Fixed
            | Kind::Nop
            | Kind::Constant(_)
            | Kind::Lea
            | Kind::SwapGs
            | Kind::Hold
            | Kind::Access(_)
            | Kind::Counter { .. } => false,
        }
    }

    /// Only for CPL 0.
    pub fn privileged(&self) -> bool {
        matches!(self.kind, Kind::SwapGs | Kind::Hold | Kind::Release | Kind::Access(_) | Kind::Flow(Flow::Sysret))
    }

    /// Nothing can come between it and the instruction before it: it neither faults nor leaves.
    pub fn stays(&self) -> bool {
        match self.kind {
            Kind::Modrm => self.memory.is_none() && !self.traps && !self.x87,
            Kind::Fixed | Kind::Nop | Kind::Constant(_) | Kind::Lea => true,
            _ => false,
        }
    }

    /// The guest registers it writes.
    pub fn writes(&self, raw: &Raw) -> u16 {
        let of = |o: Operand, r: u8| {
            if !o.how.writes() {
                0
            } else if o.size == 1 && raw.rex == 0 && (4..8).contains(&r) {
                bit(r - 4)
            } else {
                bit(r)
            }
        };
        self.implicit | of(self.reg_is, self.reg) | if self.memory.is_none() { of(self.rm_is, self.rm) } else { 0 }
    }
}

/// Also whether it reads some.
fn effect(insn: &Insn, raw: &Raw, s: &Shape) -> (Effect, bool) {
    known_effect(insn, raw, s).unwrap_or_else(|| effect_by_tables(insn, raw, s))
}

/// The answer of [`effect_by_tables`] for most of what runs: asking the tables takes as long as decoding. A
/// test compares the two.
pub(crate) fn known_effect(insn: &Insn, raw: &Raw, s: &Shape) -> Option<(Effect, bool)> {
    // add, or, adc, sbb, and, sub, xor, cmp
    let alu = |digit: u8| if matches!(digit, 2 | 3) { (Effect::Part, true) } else { (Effect::Full, false) };
    Some(match (raw.opcode.map, raw.opcode.byte) {
        _ if insn.op() == Op::Mov => (Effect::None, false),
        _ if s.kind == Kind::PushFlags => (Effect::Read, true),
        _ if s.kind == Kind::PopFlags => (Effect::Full, false),
        _ if matches!(
            s.kind,
            Kind::Nop
                | Kind::Constant(_)
                | Kind::Lea
                | Kind::Push(_)
                | Kind::Pop
                | Kind::PopTo
                | Kind::Leave
                | Kind::Hold
                | Kind::Release
                | Kind::Access(_)
                | Kind::Selector(_)
                | Kind::Counter { .. }
                | Kind::String { .. }
        ) =>
        {
            (Effect::None, false)
        }
        (0, b @ 0..=0x3f) => alu(b >> 3),
        (0, 0x80 | 0x81 | 0x83) => alu(raw.modrm >> 3 & 7),
        (0, 0x84 | 0x85 | 0xa8 | 0xa9) => (Effect::Full, false),
        (0, 0x70..=0x7f) | (1, 0x40..=0x4f | 0x80..=0x9f) => (Effect::Read, true),
        (0, 0x63 | 0xc2 | 0xc3 | 0xe8 | 0xe9 | 0xeb) | (1, 0xb6 | 0xb7 | 0xbe | 0xbf) => (Effect::None, false),
        _ => return None,
    })
}

/// From what the decoder's tables say, which is about the encoding. A shift by nothing leaves the flags,
/// so one whose count is in CL, or masked to 0, may write none (SDM 2B, SAL/SAR/SHL/SHR). The manual
/// says the same of an x87 compare whose exception isn't masked (SDM 2A, FCOMI). A Xeon 8573C and an EPYC 9V74 set them all
/// the same, and this is right for either.
pub(crate) fn effect_by_tables(insn: &Insn, raw: &Raw, s: &Shape) -> (Effect, bool) {
    let shift = |mask: u8| if s.imm == 1 { (raw.tail >> 56) as u8 & mask != 0 } else { matches!(raw.opcode.byte, 0xd0 | 0xd1) };
    let maybe_none = match insn.op() {
        Op::Shl | Op::Sal | Op::Shr | Op::Sar | Op::Rol | Op::Ror | Op::Rcl | Op::Rcr | Op::Shld | Op::Shrd => {
            !shift(if raw.opcode.w { 63 } else { 31 })
        }
        Op::Fcomi | Op::Fcomip | Op::Fucomi | Op::Fucomip => true,
        // Nothing is compared when the count is 0 (SDM 2B, REP).
        _ if matches!(s.kind, Kind::Compare { .. }) => true,
        _ => false,
    };
    let f = insn.flags();
    let writes = (f.written | f.cleared | f.set | f.undefined) & ARITHMETIC;
    let reads = f.read & ARITHMETIC != 0;
    let effect = match writes {
        _ if maybe_none => Effect::Part,
        0 if reads => Effect::Read,
        0 => Effect::None,
        ARITHMETIC if !reads => Effect::Full,
        _ => Effect::Part,
    };
    (effect, reads)
}

/// How the flags of an instruction can be had again after it, if from registers.
fn source(insn: &Insn, raw: &Raw, s: &Shape) -> Option<Source> {
    if s.memory.is_some() || s.kind != Kind::Modrm {
        return None;
    }
    let size = s.rm_is.size;
    // ah to bh have no number in a source.
    let named = |o: Operand, r: u8| o.how == Use::None || !(o.size == 1 && raw.rex == 0 && (4..8).contains(&r));
    if !named(s.reg_is, s.reg) || !named(s.rm_is, s.rm) {
        return None;
    }
    // The register written, or the first of a compare, and the other operand.
    let (to, other) = if s.reg_is.how == Use::None {
        (s.rm, Term::Imm(raw.value(s.imm) as i32))
    } else if s.reg_is.how.writes() || matches!(insn.op(), Op::Cmp) && raw.opcode.byte & 2 != 0 {
        (s.reg, Term::Reg(s.rm))
    } else {
        (s.rm, Term::Reg(s.reg))
    };
    let same = other == Term::Reg(to);
    match insn.op() {
        Op::Cmp => Some(Source::Compare { a: to, b: other, size }),
        Op::Test => Some(Source::Test { a: to, b: other, size }),
        Op::And | Op::Or | Op::Xor => Some(Source::Logic { result: to, size }),
        // A register added to itself is gone.
        Op::Add if !same => Some(Source::Add { result: to, b: other, size }),
        Op::Sub if !same => Some(Source::Sub { result: to, b: other, size }),
        _ => None,
    }
}

impl Gen<'_> {
    /// Emits an instruction that isn't a branch, before `next`.
    pub fn instruction(&mut self, d: &Decoded, next: Option<&Decoded>) {
        self.kept = false;
        if d.shape.x87 && !self.x87 {
            self.call(area::stub::X87);
            self.x87 = true;
        }
        match d.shape.kind {
            Kind::Nop | Kind::Flow(_) => {}
            Kind::Constant(value) => {
                self.before(d);
                self.constant(d, value);
                self.after(d, None);
            }
            Kind::Lea => {
                self.before(d);
                self.lea(d);
                self.after(d, None);
            }
            Kind::Push(value) => self.push(d, value),
            Kind::Pop => self.pop(d),
            Kind::PopTo => self.pop_to(d),
            Kind::PushFlags => self.push_flags(d),
            Kind::Hold => {
                self.flags.clobber(true, &mut self.asm, self.counts);
                self.asm.alu_imm(Alu::And, Rm::area(area::STATE + offset::RFLAGS), !(rflags::IF as i32), 4);
            }
            Kind::Release => self.release(next.is_some_and(|n| n.shape.stays())),
            Kind::PopFlags => self.pop_flags(d),
            Kind::Access(on) => {
                self.flags.clobber(true, &mut self.asm, self.counts);
                let flags = Rm::area(area::STATE + offset::RFLAGS);
                let (op, value) = if on { (Alu::Or, rflags::AC as i32) } else { (Alu::And, !(rflags::AC as i32)) };
                self.asm.alu_imm(op, flags, value, 4);
                // Where SMAP is off they may be touched after `clac` too. The block then does without, and the interpreter does those.
                self.mode.0 = if on { self.mode.0 | CodeMode::USER_PAGES } else { self.mode.0 & !CodeMode::USER_PAGES };
            }
            Kind::Selector(n) => self.selector(d, n),
            Kind::Counter { aux } => self.counter(d, aux),
            Kind::String { moves, size } => self.string(d, moves, size),
            Kind::Compare { moves, size } => self.compare(d, moves, size),
            Kind::Leave => {
                // The frame's end is where rbp points, and rsp goes above what is popped there.
                let word = self.word();
                let from = self.check(Place::FRAME, self.sized(READ));
                self.before(d);
                if self.kept {
                    // It may fault, and then rsp is the one before.
                    self.touch();
                    self.asm.load(SCRATCH2, from, word);
                    self.asm.lea(STACK, Address { base: Some(RBP), index: None, disp: word.into() }, word);
                    self.asm.mov(RBP, SCRATCH2);
                } else {
                    self.asm.lea(STACK, Address { base: Some(RBP), index: None, disp: word.into() }, word);
                    self.asm.load(RBP, from, word);
                }
                self.after(d, None);
            }
            Kind::Fixed => {
                self.before(d);
                let o = d.shape.opcode;
                let prefixes = [(o.osize, 0x66), (o.rep != 0, o.rep), (o.w, 0x48), (true, o.byte)];
                for (_, b) in prefixes.into_iter().filter(|(on, _)| *on) {
                    self.asm.bytes(&[b]);
                }
                self.after(d, None);
            }
            Kind::LoadMxcsr => self.load_mxcsr(d),
            Kind::SwapGs => {
                let base = Rm::area(area::STATE + offset::SEG + seg::GS * offset::SEGMENT_SIZE + offset::SEGMENT_BASE);
                let other = Rm::area(area::STATE + offset::MSR + offset_of!(Msrs, kernel_gs_base));
                self.asm.load(SCRATCH, base, 8);
                self.asm.load(SCRATCH2, other, 8);
                self.asm.store(base, SCRATCH2);
                self.asm.store(other, SCRATCH);
            }
            Kind::Modrm => self.modrm(d),
        }
    }

    /// After an instruction's checks, before anything else of it: the flags it needs go to the host's, and
    /// so do the ones whose operands it overwrites. Changes [`SCRATCH2`].
    pub fn before(&mut self, d: &Decoded) {
        let s = &d.shape;
        let reads = s.reads_flags;
        if reads || s.flags == Effect::Part && d.flags_wanted {
            self.flags.bring_back(&mut self.asm, self.counts);
        }
        // One that overwrites all the flags ends any interest in the ones before it.
        let wanted = s.flags != Effect::Full && d.flags_wanted;
        self.flags.before_change(s.writes(&d.raw), wanted, &mut self.asm, self.counts);
        if s.traps {
            self.flags.recorded(&mut self.asm, self.counts);
        }
        if reads || s.flags == Effect::Part && d.flags_wanted {
            needed(&self.asm);
        }
    }

    /// Between a check and an access after which the translator's own code changes the host's flags: a check that an earlier one stands in for
    /// has left them alone. May change [`SCRATCH2`].
    pub fn free_flags(&mut self) {
        if self.flags.only_host() {
            self.flags.clobber(true, &mut self.asm, self.counts);
        }
    }

    /// The instruction is done.
    pub fn after(&mut self, d: &Decoded, source: Option<Source>) {
        if matches!(d.shape.flags, Effect::Full | Effect::Part) {
            given(&self.asm);
            self.flags = Flags { host: true, saved: false, source };
        } else {
            self.flags.after_change(d.shape.writes(&d.raw));
        }
    }

    /// An instruction with a ModRM byte.
    fn modrm(&mut self, d: &Decoded) {
        let s = &d.shape;
        if let Some((place @ Place::Bit(..), access)) = s.memory {
            self.bit(d, place, access);
            return;
        }
        let source = source(&d.insn, &d.raw, s);
        // A compare of registers does nothing but set the flags: it can wait until they are read.
        if let Some(put_off @ (Source::Compare { .. } | Source::Test { .. })) = source {
            self.counts.deferred += 1;
            self.flags = Flags { host: false, saved: false, source: Some(put_off) };
            return;
        }
        let memory = s.memory.map(|(place, access)| self.check(place, access));
        self.before(d);

        let opcode = s.opcode;
        let no_rex = d.raw.rex == 0;
        let is_high = |o: Operand, r: u8| o.how != Use::None && o.size == 1 && no_rex && (4..8).contains(&r);
        let mut store = [None; 2];

        // The other operand first: with memory it takes r10, and otherwise one of the scratch registers.
        let (rm, rm_high) = match memory {
            Some(m) => (m, false),
            None if s.rm_is.how == Use::None => (Rm::Reg(s.rm), false),
            None if is_high(s.rm_is, s.rm) => (Rm::Reg(s.rm), true),
            None => match home(s.rm) {
                Home::Host(r) => (Rm::Reg(r), false),
                // As memory where that is the same: a 32-bit result has to clear the other half, and `bswap`
                // has no such form. `xchg` with memory is atomic, which costs, and a bit's number isn't
                // masked there.
                Home::Area(m) if self.works_in_the_area(d) => (m, false),
                Home::Area(m) => {
                    if s.rm_is.how != Use::Write || s.rm_is.size < 4 {
                        self.asm.load(SCRATCH, m, 8);
                    }
                    if s.rm_is.how.writes() {
                        store[0] = Some((m, SCRATCH));
                    }
                    (Rm::Reg(SCRATCH), false)
                }
            },
        };
        let mut swapped = None;
        let (reg, reg_high) = if s.reg_is.how == Use::None {
            (s.reg, false)
        } else if is_high(s.reg_is, s.reg) {
            if memory.is_some() {
                // ah to bh don't go with r10: `xchg al, ah` around the instruction, which has no flags.
                swapped = Some(s.reg - 4);
                (s.reg - 4, false)
            } else {
                (s.reg, true)
            }
        } else {
            match home(s.reg) {
                Home::Host(r) => (r, false),
                Home::Area(m) => {
                    if s.reg_is.how != Use::Write || s.reg_is.size < 4 {
                        self.asm.load(SCRATCH2, m, 8);
                    }
                    if s.reg_is.how.writes() {
                        store[1] = Some((m, SCRATCH2));
                    }
                    (SCRATCH2, false)
                }
            }
        };
        let low = |o: Operand, r: u8, high: bool| o.how != Use::None && o.size == 1 && !high && (4..8).contains(&r);
        let rm_low = if let Rm::Reg(r) = rm { low(s.rm_is, r, rm_high) } else { false };
        let bytes = if rm_high || reg_high {
            Bytes::High
        } else if rm_low || low(s.reg_is, reg, reg_high) {
            Bytes::Low
        } else {
            Bytes::None
        };
        // The register is in the opcode.
        if opcode.map == 1 && matches!(opcode.byte, 0xc8..=0xcf) {
            let Rm::Reg(r) = rm else { unreachable!("bswap has a register") };
            self.asm.bytes(&[0x40 | u8::from(opcode.w) << 3 | r >> 3, 0x0f, 0xc8 | r & 7]);
        } else {
            if let Some(r) = swapped {
                self.asm.bytes(&[0x86, 0xe0 | r << 3 | r]);
            }
            if s.traps {
                self.point();
            } else {
                self.touch();
            }
            self.asm.modrm(opcode, reg, rm, bytes, &d.raw.value(s.imm).to_le_bytes()[..usize::from(s.imm)]);
            if let Some(r) = swapped {
                self.asm.bytes(&[0x86, 0xe0 | r << 3 | r]);
            }
        }
        // `xadd` of a register to itself leaves the sum, which goes to the other operand.
        for (to, from) in store.into_iter().rev().flatten() {
            self.asm.store(to, from);
        }
        self.after(d, source);
    }

    /// Whether the register operand can be used in the area, where the guest register lives.
    fn works_in_the_area(&self, d: &Decoded) -> bool {
        let s = &d.shape;
        let narrow = s.rm_is.how.writes() && s.rm_is.size == 4;
        !narrow && !matches!(d.insn.op(), Op::Bswap | Op::Xchg | Op::Cmpxchg | Op::Xadd | Op::Bt | Op::Bts | Op::Btr | Op::Btc)
    }

    fn constant(&mut self, d: &Decoded, value: u64) {
        let s = &d.shape;
        let bytes = value.to_le_bytes();
        let high = s.rm_is.size == 1 && d.raw.rex == 0 && (4..8).contains(&s.rm);
        let place = if high { Home::Host(s.rm) } else { home(s.rm) };
        match (s.rm_is.size, place) {
            (4 | 8, place) => {
                let value = if s.rm_is.size == 4 { value & 0xffff_ffff } else { value };
                match (place, i32::try_from(value as i64)) {
                    (Home::Host(r), _) => self.asm.constant(r, value),
                    (Home::Area(m), Ok(v)) => {
                        self.asm.modrm(Opcode::sized(0xc7, 8), 0, m, Bytes::None, &v.to_le_bytes());
                    }
                    (Home::Area(m), Err(_)) => {
                        self.asm.constant(SCRATCH2, value);
                        self.asm.store(m, SCRATCH2);
                    }
                }
            }
            (size, place) => {
                let (rm, kind) = match place {
                    Home::Host(r) if high => (Rm::Reg(r), Bytes::High),
                    Home::Host(r) if size == 1 && (4..8).contains(&r) => (Rm::Reg(r), Bytes::Low),
                    Home::Host(r) => (Rm::Reg(r), Bytes::None),
                    Home::Area(m) => (m, Bytes::None),
                };
                self.asm.modrm(Opcode::sized(0xc5 + size, size), 0, rm, kind, &bytes[..usize::from(size)]);
            }
        }
    }

    fn lea(&mut self, d: &Decoded) {
        let s = &d.shape;
        let Some((place, _)) = s.memory else { return };
        match (home(s.reg), s.reg_is.size) {
            // The rest of the register stays.
            (to, 2) => {
                place.offset(&mut self.asm, SCRATCH, 8);
                let rm = match to {
                    Home::Host(r) => Rm::Reg(r),
                    Home::Area(m) => m,
                };
                self.asm.modrm(Opcode::sized(0x89, 2), SCRATCH, rm, Bytes::None, &[]);
            }
            (Home::Host(r), size) => place.offset(&mut self.asm, r, size),
            (Home::Area(m), size) => {
                place.offset(&mut self.asm, SCRATCH, size);
                self.asm.store(m, SCRATCH);
            }
        }
    }

    /// The value is stored first and rsp moves after: nothing after the store can fail.
    fn push(&mut self, d: &Decoded, value: Option<i32>) {
        let s = &d.shape;
        if let Some((place, access)) = s.memory {
            // The second check may go out to Rust, which keeps nothing in the scratch registers.
            let from = self.check(place, access);
            self.touch();
            self.asm.load(SCRATCH2, from, self.word());
            self.asm.store(SPILL, SCRATCH2);
        }
        let to = self.check(self.top(), self.sized(WRITE));
        self.before(d);
        match value {
            Some(v) => {
                self.touch();
                self.asm.modrm(Opcode::sized(0xc7, self.word()), 0, to, Bytes::None, &v.to_le_bytes());
            }
            None => {
                let from = match home(s.rm) {
                    _ if s.memory.is_some() => {
                        self.asm.load(SCRATCH2, SPILL, 8);
                        SCRATCH2
                    }
                    Home::Host(r) => r,
                    Home::Area(m) => {
                        self.asm.load(SCRATCH2, m, 8);
                        SCRATCH2
                    }
                };
                self.touch();
                self.store_word(to, from);
            }
        }
        self.move_stack(-i32::from(self.word()));
        self.after(d, None);
    }

    pub fn move_stack(&mut self, by: i32) {
        self.asm.lea(STACK, Address { base: Some(STACK), index: None, disp: by }, self.word());
    }

    /// The bytes of a stack slot, and of a near pointer: 32-bit code's addresses and registers are cut to 4.
    pub fn word(&self) -> u8 {
        if self.asm.compat { 4 } else { 8 }
    }

    /// An access of one stack slot.
    pub fn sized(&self, access: Access) -> Access {
        Access { size: self.word().into(), ..access }
    }

    /// Where a push goes.
    pub fn top(&self) -> Place {
        Place::Stack(-i32::from(self.word()))
    }

    /// `mov rm, from`, of a slot's size.
    pub fn store_word(&mut self, to: Rm, from: u8) {
        self.asm.modrm(Opcode::sized(0x89, self.word()), from, to, Bytes::None, &[]);
    }

    fn pop_to(&mut self, d: &Decoded) {
        let from = self.check(Place::Stack(0), READ);
        self.touch();
        self.asm.load(SCRATCH2, from, 8);
        self.asm.store(SPILL, SCRATCH2);
        let (place, access) = d.shape.memory.expect("a memory operand");
        let to = self.check(place, access);
        self.before(d);
        self.asm.load(SCRATCH2, SPILL, 8);
        self.touch();
        self.asm.store(to, SCRATCH2);
        self.move_stack(8);
        self.after(d, None);
    }

    /// The flags as they are, but for RF and VM, which are pushed as 0 (SDM 2B, PUSHF). Generated code runs with TF off.
    fn push_flags(&mut self, d: &Decoded) {
        if !self.flags.saved {
            self.flags.bring_back(&mut self.asm, self.counts);
            save(&mut self.asm);
            self.flags.saved = true;
        }
        self.flags.host = false;
        let byte = |asm: &mut Asm, to, at| asm.modrm(Opcode { map: 1, ..Opcode::sized(0xb6, 4) }, to, Rm::area(at), Bytes::None, &[]);
        // OF is bit 11. LAHF's byte is RFLAGS' low one, bit 1 too.
        byte(&mut self.asm, SCRATCH, area::SAVED_FLAGS);
        self.asm.modrm(Opcode::sized(0xc1, 4), 4, Rm::Reg(SCRATCH), Bytes::None, &[11]);
        byte(&mut self.asm, SCRATCH2, area::SAVED_FLAGS + 1);
        self.asm.lea(SCRATCH, Address { base: Some(SCRATCH), index: Some((SCRATCH2, 0)), disp: 0 }, 8);
        self.asm.load(SCRATCH2, Rm::area(area::STATE + offset::RFLAGS), 8);
        let others = !(ARITHMETIC | rflags::RF | rflags::VM | rflags::ONE) as i32;
        self.asm.alu_imm(Alu::And, Rm::Reg(SCRATCH2), others, 8);
        self.asm.lea(SCRATCH, Address { base: Some(SCRATCH), index: Some((SCRATCH2, 0)), disp: 0 }, 8);
        self.asm.store(SPILL, SCRATCH);
        let to = self.check(TOP, WRITE);
        self.asm.load(SCRATCH2, SPILL, 8);
        self.touch();
        self.asm.store(to, SCRATCH2);
        self.move_stack(-8);
        self.after(d, None);
    }

    /// `bt` and its kind on a bit that a register numbers. Its word is at the address already, so the host's instruction gets only what
    /// is left of the number.
    fn bit(&mut self, d: &Decoded, place: Place, access: Access) {
        let on = self.check(place, access);
        self.copy(SCRATCH2, d.shape.reg);
        self.asm.alu_imm(Alu::And, Rm::Reg(SCRATCH2), i32::from(access.size) * 8 - 1, 4);
        self.asm.store(SPILL, SCRATCH2);
        self.before(d);
        self.asm.load(SCRATCH2, SPILL, 8);
        self.asm.modrm(d.shape.opcode, SCRATCH2, on, Bytes::None, &[]);
        self.after(d, None);
    }

    /// `to` takes a guest register's value.
    fn copy(&mut self, to: u8, guest: u8) {
        match home(guest) {
            Home::Host(r) => self.asm.mov(to, r),
            Home::Area(m) => self.asm.load(to, m, 8),
        }
    }

    /// `simple`: the instruction after it can neither fault nor leave.
    fn release(&mut self, simple: bool) {
        self.flags.clobber(true, &mut self.asm, self.counts);
        // test dword ptr gs:[HELD_FLAGS], IF
        self.asm.modrm(Opcode::sized(0xf7, 4), 0, Rm::area(area::HELD_FLAGS), Bytes::None, &(rflags::IF as u32).to_le_bytes());
        let refused = self.asm.jcc(NE);
        self.out_of_line(Cold::Interpret(refused));
        if simple {
            self.asm.alu_imm(Alu::Or, Rm::area(area::STATE + offset::RFLAGS), rflags::IF as i32, 4);
            return;
        }
        // bts dword ptr gs:[RFLAGS], 9; setnc gs:[after_sti]. It holds nothing back when they were on (SDM 2B, STI).
        const { assert!(rflags::IF == 1 << 9) };
        self.asm.modrm(Opcode { map: 1, ..Opcode::sized(0xba, 4) }, 5, Rm::area(area::STATE + offset::RFLAGS), Bytes::None, &[9]);
        self.asm.modrm(Opcode { map: 1, ..Opcode::sized(0x93, 4) }, 0, Rm::area(AFTER_STI), Bytes::None, &[]);
        self.held = true;
    }

    /// The instruction after an `sti` is done, or can't fail or leave any more. Leaves the flags.
    pub fn let_go(&mut self) {
        if std::mem::take(&mut self.held) {
            self.asm.modrm(Opcode::sized(0xc6, 4), 0, Rm::area(AFTER_STI), Bytes::None, &[0]);
        }
    }

    /// The interpreter gets the ones that change more than this knows: TF, AC, IOPL, and IF outside ring 0 or when an interrupt waits.
    fn pop_flags(&mut self, d: &Decoded) {
        let kernel = self.mode.cpl() == 0;
        let from = self.check(Place::Stack(0), READ);
        // The interpreter may still find that the read faults, and then they are the ones before it. This may change r11.
        self.flags.put_away(0, &mut self.asm, self.counts);
        self.touch();
        self.asm.load(SCRATCH2, from, 8);
        let flags = Rm::area(area::STATE + offset::RFLAGS);
        self.asm.mov(SCRATCH, SCRATCH2);
        // xor r10d, gs:[RFLAGS]; test r10d, the others
        self.asm.modrm(Opcode::sized(0x33, 4), SCRATCH, flags, Bytes::None, &[]);
        let free = ARITHMETIC | rflags::DF | rflags::NT | rflags::ID | if kernel { rflags::IF } else { 0 };
        self.asm.modrm(Opcode::sized(0xf7, 4), 0, Rm::Reg(SCRATCH), Bytes::None, &(!free as u32).to_le_bytes());
        let more = self.asm.jcc(NE);
        self.out_of_line(Cold::Interpret(more));
        if kernel {
            // test r11d, gs:[HELD_FLAGS]
            self.asm.modrm(Opcode::sized(0x85, 4), SCRATCH2, Rm::area(area::HELD_FLAGS), Bytes::None, &[]);
            let waits = self.asm.jcc(NE);
            self.out_of_line(Cold::Interpret(waits));
        }
        // The upper half means nothing. The six are kept as `lahf` and `seto` give them: AH is the low byte, OF bit 11.
        self.asm.modrm(Opcode::sized(0x8b, 4), SCRATCH2, Rm::Reg(SCRATCH2), Bytes::None, &[]);
        self.asm.store(flags, SCRATCH2);
        self.asm.modrm(Opcode::sized(0x88, 4), SCRATCH2, Rm::area(area::SAVED_FLAGS + 1), Bytes::None, &[]);
        self.asm.modrm(Opcode::sized(0xc1, 4), 5, Rm::Reg(SCRATCH2), Bytes::None, &[11]);
        self.asm.alu_imm(Alu::And, Rm::Reg(SCRATCH2), 1, 4);
        self.asm.modrm(Opcode::sized(0x88, 4), SCRATCH2, Rm::area(area::SAVED_FLAGS), Bytes::None, &[]);
        self.move_stack(8);
        self.after(d, None);
        self.flags = Flags { host: false, saved: true, source: None };
    }

    fn selector(&mut self, d: &Decoded, n: u8) {
        let to = d.shape.memory.map(|(place, access)| self.check(place, access));
        self.before(d);
        // movzx r11d, word ptr gs:[selector]
        let from = Rm::area(area::STATE + offset::SEG + usize::from(n) * offset::SEGMENT_SIZE + offset_of!(Segment, selector));
        self.asm.modrm(Opcode { map: 1, ..Opcode::sized(0xb7, 4) }, SCRATCH2, from, Bytes::None, &[]);
        let to = to.unwrap_or(match home(d.shape.rm) {
            Home::Host(r) => Rm::Reg(r),
            Home::Area(m) => m,
        });
        self.touch();
        self.asm.modrm(Opcode::sized(0x89, if d.shape.rm_is.size == 2 { 2 } else { 8 }), SCRATCH2, to, Bytes::None, &[]);
        self.after(d, None);
    }

    /// The host's counter and the guest's offset, in EDX and EAX with zeros above (SDM 2B, RDTSC).
    fn counter(&mut self, d: &Decoded, aux: bool) {
        if d.flags_wanted {
            self.flags.put_away(d.shape.implicit, &mut self.asm, self.counts);
        } else {
            // The ones before it may be nowhere by now.
            self.flags = Flags { host: false, saved: false, source: None };
        }
        // shl rdx, 32; or rax, rdx
        const JOIN: [u8; 7] = [0x48, 0xc1, 0xe2, 32, 0x48, 0x09, 0xd0];
        const ORDERED: [u8; 5] = [0x0f, 0xae, 0xe8, 0x0f, 0x31];
        // `rdtsc` is ordered by a fence before it (SDM 2B, "RDTSC"), or by an instruction that serializes, which ends a block.
        let ordered = aux || self.fenced || self.guest == 0;
        self.tally(Tally::Time, 1);
        self.tally(Tally::TimeInOrder, ordered.into());
        if self.host.waits && ordered {
            // mov r10, rax; and until APART counts later: lfence; rdtsc; .. mov rdx, rax; sub rdx, r10; cmp rdx, APART; jb
            // On a CPU that is behind the difference is huge: moving there took longer.
            const { assert!(APART < 128) };
            self.asm.bytes(&ORDERED);
            self.asm.bytes(&JOIN);
            self.asm.bytes(&[0x49, 0x89, 0xc2]);
            let again = self.asm.here();
            self.asm.bytes(&ORDERED);
            self.asm.bytes(&JOIN);
            self.asm.bytes(&[0x48, 0x89, 0xc2, 0x4c, 0x29, 0xd2, 0x48, 0x83, 0xfa, APART, 0x72]);
            let back = again.wrapping_sub(self.asm.here() + 1) as u8;
            self.asm.bytes(&[back]);
        } else {
            // `rdtscp` waits for the loads before it (SDM 2B, "RDTSCP"). lfence; rdtsc does that on hosts without it too.
            self.asm.bytes(if aux { &ORDERED } else { &ORDERED[3..] });
            self.asm.bytes(&JOIN);
        }
        // add rax, gs:[TSC_OFFSET]; mov rdx, rax; shr rdx, 32; mov eax, eax
        self.asm.alu(Alu::Add, RAX, Rm::area(area::STATE + offset::TSC_OFFSET), 8);
        self.asm.bytes(&[0x48, 0x89, 0xc2, 0x48, 0xc1, 0xea, 32, 0x89, 0xc0]);
        if aux {
            self.asm.load(RCX, Rm::area(area::STATE + offset::TSC_AUX), 4);
        }
    }

    fn string(&mut self, d: &Decoded, moves: bool, size: u8) {
        self.flags.put_away(d.shape.implicit, &mut self.asm, self.counts);
        self.piece(moves, size);
        let at = self.asm.jcc(NE);
        self.out_of_line(Cold::String { at, on: self.asm.here(), moves, size });
    }

    /// Calls [`area::stub::STRING`].
    fn piece(&mut self, moves: bool, size: u8) {
        self.asm.constant(SCRATCH, self.table() as u64);
        let word = area::access(self.mode, size.into(), false, false) | if moves { area::ACCESS_MOVES } else { 0 };
        self.asm.constant(SCRATCH2, word.into());
        self.point();
        self.call(area::stub::STRING);
    }

    /// It came back early. The second page's miss may have driven out the first, so there is a third try, and no more.
    pub fn string_again(&mut self, on: u32, moves: bool, size: u8) {
        for _ in 0..2 {
            // test r11d, r11d
            self.asm.modrm(Opcode::sized(0x85, 4), SCRATCH2, Rm::Reg(SCRATCH2), Bytes::None, &[]);
            let refused = self.asm.jcc(E);
            self.point();
            self.call(area::stub::MISS);
            self.piece(moves, size);
            let early = self.asm.jcc(NE);
            self.asm.jmp_back(on);
            self.asm.land(refused);
            let flags = self.flags;
            self.interpret();
            self.flags = flags;
            self.asm.land(early);
        }
        self.interpret();
    }

    /// `repe cmps` or `repne scas`, whose flags are the last comparison's.
    fn compare(&mut self, d: &Decoded, moves: bool, size: u8) {
        self.flags.bring_back(&mut self.asm, self.counts);
        // Any other way to them is by registers that change.
        self.flags = Flags { host: true, saved: false, source: None };
        self.compared(moves, size, 0);
        self.after(d, None);
    }

    /// Calls [`area::stub::COMPARE`] with the guest's flags in the host's, where they are afterwards too.
    fn compared(&mut self, moves: bool, size: u8, tries: u8) {
        self.asm.constant(SCRATCH, self.table() as u64);
        let word = area::access(self.mode, size.into(), false, false) | if moves { area::ACCESS_MOVES } else { 0 };
        self.asm.constant(SCRATCH2, word.into());
        self.point();
        self.call(area::stub::COMPARE);
        given(&self.asm);
        let rcx = Rm::area(area::SPILL);
        self.asm.store(rcx, RCX);
        self.asm.mov(RCX, SCRATCH2);
        // jrcxz past the jump
        self.asm.bytes(&[0xe3, 5, 0xe9, 0, 0, 0, 0]);
        let at = self.asm.here() - 4;
        let on = self.asm.here();
        self.out_of_line(Cold::Compare { at, on, moves, size, tries });
        self.asm.load(RCX, rcx, 8);
    }

    /// It came back early, `tries` times before this one.
    pub fn compare_again(&mut self, on: u32, moves: bool, size: u8, tries: u8) {
        given(&self.asm);
        let rcx = Rm::area(area::SPILL);
        // Each page has been missed once, and one may have driven out the other.
        if tries == 2 {
            self.asm.load(RCX, rcx, 8);
            self.interpret();
            return;
        }
        // In line this would be one of the ways that are counted.
        let mut uncounted = crate::Counts::default();
        self.flags.clobber(true, &mut self.asm, &mut uncounted);
        // rcx still has what r11 said.
        self.asm.alu_imm(Alu::Cmp, Rm::Reg(RCX), 1, 4);
        self.asm.mov(SCRATCH2, RCX);
        self.asm.load(RCX, rcx, 8);
        let refused = self.asm.jcc(E);
        let flags = self.flags;
        self.point();
        self.call(area::stub::MISS);
        self.flags.bring_back(&mut self.asm, &mut uncounted);
        self.compared(moves, size, tries + 1);
        self.asm.jmp_back(on);
        self.asm.land(refused);
        self.flags = flags;
        self.interpret();
    }

    fn pop(&mut self, d: &Decoded) {
        let word = self.word();
        let from = self.check(Place::Stack(0), self.sized(READ));
        self.before(d);
        self.touch();
        match home(d.shape.rm) {
            // The popped value is what stays in rsp.
            Home::Host(STACK) => self.asm.load(STACK, from, word),
            Home::Host(r) => {
                self.asm.load(r, from, word);
                self.move_stack(word.into());
            }
            Home::Area(m) => {
                self.asm.load(SCRATCH2, from, word);
                self.asm.store(m, SCRATCH2);
                self.move_stack(word.into());
            }
        }
        self.after(d, None);
    }
}

/// Registers that an instruction names nowhere and that are the host's own of the same number.
const _: () = {
    assert!(matches!(home(RAX), Home::Host(RAX)));
    assert!(matches!(home(RCX), Home::Host(RCX)));
    assert!(matches!(home(RDX), Home::Host(RDX)));
    // rbx, for cmpxchg16b.
    assert!(matches!(home(3), Home::Host(3)));
};
