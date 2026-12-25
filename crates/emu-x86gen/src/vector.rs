//! SSE, MMX and x87 instructions: the guest's own, on the same XMM, MM and ST registers, which are the host's
//! while a block runs. A memory operand goes through the check; whether it is aligned, and what else the CPU
//! has against the operation, is left to the host's fault, at a [`Point`](crate::Point). The first of a block that uses the x87 or MMX
//! registers has the runtime load them, unless they are there ([`stub::X87`](crate::area::stub::X87)).
//!
//! Left to the interpreter: `fxsave`, `fxrstor`, `fnsave`, `frstor`, `fnstenv` and `fldenv`, because the CPU's
//! pointers to its last x87 instruction and operand are host addresses, which a guest must not see; the masked
//! stores, whose operand depends on the mask; `fwait` and `emms`; and all of them when CR0 or CR4 has them fault.

use emu_x86cpu::CodeMode;
use emu_x86dec::{Insn, Op, Operand as Of};

use crate::Gen;
use crate::alu::{Decoded, Effect, Kind, NONE, Raw, SPILL, Shape, effect_by_tables, read, write};
use crate::emit::{Bytes, NE, Opcode, Rm};
use crate::flow::Cold;
use crate::mem::{Access, Place};
use crate::regs::{RAX, RCX, SCRATCH2, bit};

/// Whether `insn` belongs here, from its opcode where that says it.
pub(crate) fn is_one(insn: &Insn, raw: &Raw) -> bool {
    match (raw.opcode.map, raw.opcode.byte) {
        (0, byte) => matches!(byte, 0xd8..=0xdf),
        (1, 0xae) => matches!(insn.op(), Op::Ldmxcsr | Op::Stmxcsr),
        // What is left among these are the extensions with 0F B6 and its kind, and `movnti`.
        (1, byte) => matches!(byte, 0x10..=0x17 | 0x28..=0x2f | 0x50..=0x7f | 0xc2 | 0xc4..=0xc6 | 0xd0..=0xfe),
        // SSSE3 to SSE4.2, SHA and AES. `invept`, `invvpid` and `invpcid` are between them, and `movbe` and `crc32` behind.
        (2, byte) => matches!(byte, 0..=0x41 | 0xc8..=0xcd | 0xdb..=0xdf),
        (_, byte) => matches!(byte, 0..=0x63 | 0xcc | 0xdf),
    }
}

/// How to emit it. `None` leaves it to the interpreter.
pub(crate) fn shape(mode: CodeMode, insn: &Insn, raw: &Raw) -> Option<Shape> {
    if mode.has(CodeMode::TS) || mode.has(CodeMode::EM) {
        return None;
    }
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
    let stores = if raw.opcode.map == 0 { s.x87(insn, raw)? } else { s.simd(mode, insn, raw)? };
    if raw.is_memory() {
        let m = insn.mem()?;
        // The tables know no size for what isn't here.
        let access = Access { write: stores, size: m.size, locked: false };
        s.memory = Some((Place::new(&m).filter(|p| m.size > 0 && p.fits(access))?, access));
    }
    if sets_or_reads_flags(raw) {
        (s.flags, s.reads_flags) = effect_by_tables(insn, raw, &s);
    }
    Some(s)
}

/// `comiss` and its kind, `ptest`, the string compares, and x87's `fcomi` and `fcmovcc`.
fn sets_or_reads_flags(raw: &Raw) -> bool {
    match (raw.opcode.map, raw.opcode.byte) {
        (0, 0xda | 0xdb | 0xdf) => !raw.is_memory(),
        (1, byte) => matches!(byte, 0x2e | 0x2f),
        (2, byte) => byte == 0x17,
        (3, byte) => matches!(byte, 0x60..=0x63),
        _ => false,
    }
}

impl Shape {
    /// Says whether the memory operand, if it has one, is written.
    fn x87(&mut self, insn: &Insn, raw: &Raw) -> Option<bool> {
        // No REX bit means anything to the ones without memory, and no other prefix to any.
        self.opcode = Opcode::sized(raw.opcode.byte, 4);
        (self.reg, self.rm) = (raw.modrm >> 3 & 7, raw.modrm & 7);
        // All others raise what an earlier one left pending (SDM 1, 8.6).
        self.x87 = true;
        self.traps = !matches!(insn.op(), Op::Fninit | Op::Fnclex | Op::Fnstcw | Op::Fnstsw);
        match insn.op() {
            Op::Fnstenv | Op::Fldenv | Op::Fnsave | Op::Frstor => return None,
            Op::Fnstsw if !raw.is_memory() => self.implicit = bit(RAX),
            _ => {}
        }
        Some(matches!(insn.op(), Op::Fst | Op::Fstp | Op::Fist | Op::Fistp | Op::Fisttp | Op::Fbstp | Op::Fnstcw | Op::Fnstsw))
    }

    /// The same for SSE and MMX.
    fn simd(&mut self, mode: CodeMode, insn: &Insn, raw: &Raw) -> Option<bool> {
        let Raw { opcode, .. } = *raw;
        // 66 is part of the opcode, and stays beside REX.W. F2 and F3 together are nobody's (SDM 2A, 2.1.1).
        let has = |prefix: u8| insn.bytes()[..insn.len() - insn.opcode().1.len()].contains(&prefix);
        self.opcode.osize = has(0x66);
        if has(0xf2) && has(0xf3) {
            return None;
        }
        // SSE's that may have no XMM register, too: cvtps2pi mm0, [rax].
        use Op::{Cvtpd2pi, Cvtps2pi, Cvtsd2si, Cvtss2si, Cvttpd2pi, Cvttps2pi, Cvttsd2si, Cvttss2si, Ldmxcsr, Stmxcsr};
        let to_mmx = matches!(insn.op(), Cvtps2pi | Cvttps2pi | Cvtpd2pi | Cvttpd2pi);
        let (mut xmm, mut mmx) = (to_mmx || matches!(insn.op(), Cvtss2si | Cvttss2si | Cvtsd2si | Cvttsd2si | Ldmxcsr | Stmxcsr), false);
        for (n, operand) in insn.operands().enumerate() {
            let Of::Reg(r) = operand else { continue };
            xmm |= r.is_xmm();
            mmx |= r.is_mm();
            if r.is_gpr() {
                // A byte or a word that goes to a register clears the rest of it, whatever REX.W says.
                let cut = matches!(insn.op(), Op::Pextrb | Op::Pextrw | Op::Extractps);
                let size = if cut { 4 } else { r.size() as u8 };
                let how = if n == 0 { write(size) } else { read(size) };
                // cvtsi2ss, movd, pinsrw; pextrb to extractps, pinsrb, pinsrd. In the others it is ModRM's reg field.
                let in_rm = matches!((opcode.map, opcode.byte), (1, 0x2a | 0x6e | 0x7e | 0xc4) | (3, 0x14..=0x17 | 0x20 | 0x22));
                *(if in_rm { &mut self.rm_is } else { &mut self.reg_is }) = how;
            }
        }
        if xmm && !mode.has(CodeMode::SSE) {
            return None;
        }
        match insn.op() {
            Op::Maskmovq | Op::Maskmovdqu | Op::Emms => return None,
            Op::Ldmxcsr => self.kind = Kind::LoadMxcsr,
            Op::Pcmpestri | Op::Pcmpestri64 | Op::Pcmpistri => self.implicit = bit(RCX),
            _ => {}
        }
        self.imm = u8::from(opcode.map == 3 || opcode.map == 1 && matches!(opcode.byte, 0x70..=0x73 | 0xc2 | 0xc4..=0xc6));
        self.x87 = mmx;
        // An MMX instruction raises what an x87 one left pending (SDM 1, 9.5).
        self.traps = mmx || calculates(raw) || insn.mem().is_some_and(|m| m.size == 16) && must_align(insn.op());
        Some(insn.op() != Op::Ldmxcsr && matches!(insn.operand(0), Some(Of::Mem(_))))
    }
}

/// The SSE instructions that may raise #XM, by opcode. Some that share one with them can't.
pub(crate) fn calculates(raw: &Raw) -> bool {
    match (raw.opcode.map, raw.opcode.byte) {
        (1, byte) => matches!(byte, 0x2a | 0x2c..=0x2f | 0x51 | 0x58..=0x5f | 0x7c | 0x7d | 0xc2 | 0xd0 | 0xe6),
        (3, byte) => matches!(byte, 0x08..=0x0b | 0x40 | 0x41),
        _ => false,
    }
}

/// Whether it may change MXCSR: the flags of a calculation, or all of it.
pub(crate) fn changes_mxcsr(d: &Decoded) -> bool {
    is_one(&d.insn, &d.raw) && (d.insn.op() == Op::Ldmxcsr || calculates(&d.raw))
}

/// Whether a 16-byte operand has to be aligned (SDM 1, 4.1.1 and 12.10.4).
fn must_align(op: Op) -> bool {
    use Op::*;
    !matches!(op, Movups | Movupd | Movdqu | Lddqu | Pcmpestri | Pcmpestri64 | Pcmpestrm | Pcmpestrm64 | Pcmpistri | Pcmpistrm)
}

impl Gen<'_> {
    /// `ldmxcsr`. A host may have bits that the guest's CPU doesn't: those are looked at first, and the interpreter raises
    /// the fault.
    pub fn load_mxcsr(&mut self, d: &Decoded) {
        let Some((place, access)) = d.shape.memory else { return };
        let from = self.check(place, access);
        self.before(d);
        self.touch();
        self.asm.load(SCRATCH2, from, 4);
        self.flags.lose();
        // test r11d, ffff0000h
        self.asm.modrm(Opcode::sized(0xf7, 4), 0, Rm::Reg(SCRATCH2), Bytes::None, &0xffff_0000u32.to_le_bytes());
        let at = self.asm.jcc(NE);
        self.out_of_line(Cold::Interpret(at));
        self.asm.store(SPILL, SCRATCH2);
        self.asm.modrm(d.shape.opcode, 2, SPILL, Bytes::None, &[]);
        self.after(d, None);
    }
}
