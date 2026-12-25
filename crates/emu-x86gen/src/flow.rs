//! Branches, calls and the ends of blocks (docs/design/x86-translator.md section 3), and what a block
//! keeps out of line.

use emu_x86cpu::{CodeMode, offset};
use emu_x86dec::{Insn, Op, Operand};

use crate::alu::{Decoded, READ, Raw, SPILL, TOP, WRITE};
use crate::emit::{A, Alu, Bytes, E, NE, Opcode, Rm};
use crate::flags::{Flags, needed};
use crate::link::Go;
use crate::mem::{Miss, Place};
use crate::regs::{Home, RCX, RSP, SCRATCH, SCRATCH2, bit, home};
use crate::{Gen, Tally, area};

/// Where a block goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flow {
    Jump(u64),
    /// With its condition code.
    Branch(u8, u64),
    /// `jrcxz`, or `jecxz`, which looks at the lower half.
    CountZero {
        target: u64,
        half: bool,
    },
    Call(u64),
    /// With the bytes dropped above the return address.
    Return(u16),
    /// To the address in a register or memory.
    Indirect {
        call: bool,
    },
    Syscall,
    /// With 64-bit operands.
    Sysret,
    /// The same.
    Iret,
}

impl Flow {
    /// With the guest registers it writes. `None` for one that is left to the interpreter: far ones,
    /// traps, `loop`, and what isn't a branch at all.
    pub fn new(insn: &Insn, raw: &Raw) -> Option<(Flow, u16)> {
        // A 66 prefix cuts RIP to 16 bits on AMD's CPUs and is ignored on Intel's.
        if raw.opcode.osize {
            return None;
        }
        let target = if let Some(Operand::Near(to)) = insn.operand(0) { to } else { 0 };
        // Going there is #GP (SDM 2A, JMP).
        if (target as i64) << 16 >> 16 != target as i64 {
            return None;
        }
        Some(match (raw.opcode.map, raw.opcode.byte, raw.modrm >> 3 & 7) {
            (0, 0xe9 | 0xeb, _) => (Flow::Jump(target), 0),
            (0, 0x70..=0x7f, _) | (1, 0x80..=0x8f, _) => (Flow::Branch(raw.opcode.byte & 15, target), 0),
            (0, 0xe3, _) if matches!(insn.op(), Op::Jrcxz | Op::Jecxz) => (Flow::CountZero { target, half: insn.op() == Op::Jecxz }, 0),
            (0, 0xe8, _) => (Flow::Call(target), bit(RSP)),
            (0, 0xc2, _) => (Flow::Return(raw.value(2) as u16), bit(RSP)),
            (0, 0xc3, _) => (Flow::Return(0), bit(RSP)),
            // `call rsp` goes where rsp was before the push.
            (0, 0xff, 2) if raw.modrm != 0xc0 | 2 << 3 | RSP || raw.rex & 1 != 0 => (Flow::Indirect { call: true }, bit(RSP)),
            (0, 0xff, 4) => (Flow::Indirect { call: false }, 0),
            (1, 0x05, _) => (Flow::Syscall, bit(RCX) | bit(11)),
            (1, 0x07, _) if raw.opcode.w => (Flow::Sysret, 0),
            (0, 0xcf, _) if raw.opcode.w => (Flow::Iret, bit(RSP)),
            _ => return None,
        })
    }
}

/// Code after the block's own, in the order it was asked for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Cold {
    Miss(Miss),
    /// A poll whose word wasn't 0. `at` is the displacement of the jump that comes here, `on` where the
    /// block goes on, and `spared` says that guest rcx is in [`SCRATCH2`].
    Poll {
        at: u32,
        on: u32,
        spared: bool,
    },
    /// A locked access of `size` bytes whose address isn't a multiple of it. `at` and `on` are as for a poll.
    Line {
        at: u32,
        on: u32,
        size: u8,
    },
    /// [`area::stub::STRING`] came back before the end. `at` and `on` are as for a poll.
    String {
        at: u32,
        on: u32,
        moves: bool,
        size: u8,
    },
    /// [`area::stub::COMPARE`] came back before the end. `at` and `on` are as for a poll, and guest rcx is in [`area::SPILL`].
    /// `tries`: how often it had done so before.
    Compare {
        at: u32,
        on: u32,
        moves: bool,
        size: u8,
        tries: u8,
    },
    /// Asks for the exit's link.
    Landing(u16),
    /// The instruction is the interpreter's after all. `at` is as for a poll.
    Interpret(u32),
    /// A jump or call at this displacement goes to this address in another mode than the block's.
    Away(u32, u64),
    /// Where the `call` whose displacement is at this offset goes, for an address in [`SCRATCH2`].
    Indirect(u32),
}

/// A [`Cold`] path with what holds where it leaves the block's own code.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OutOfLine {
    path: Cold,
    guest: u16,
    flags: Flags,
    mode: CodeMode,
}

impl Gen<'_> {
    pub fn out_of_line(&mut self, path: Cold) {
        self.cold.push(OutOfLine { path, guest: self.guest, flags: self.flags, mode: self.mode });
    }

    /// Emits what was put off to the block's end.
    pub fn finish(&mut self) {
        // Some have one of their own.
        let mut done = 0;
        while let Some(&OutOfLine { path, guest, flags, mode }) = self.cold.get(done) {
            done += 1;
            (self.guest, self.flags, self.mode) = (guest, flags, mode);
            match path {
                Cold::Miss(m) => {
                    self.land_miss(&m);
                    self.recorded_point();
                    self.missed(&m);
                }
                Cold::Poll { at, on, spared } => {
                    self.asm.land(at);
                    if spared {
                        self.asm.mov(RCX, SCRATCH2);
                    }
                    self.recorded_point();
                    self.call(area::stub::POLL);
                    self.asm.jmp_back(on);
                }
                Cold::Line { at, on, size } => {
                    self.asm.land(at);
                    self.misaligned(on, size);
                }
                Cold::Landing(number) => {
                    let exit = self.exits[usize::from(number)];
                    self.asm.land(exit.at);
                    self.asm.constant(SCRATCH2, exit.target);
                    self.asm.constant(SCRATCH, number.into());
                    self.call(area::stub::EXIT);
                }
                Cold::Interpret(at) => {
                    self.asm.land(at);
                    self.interpret();
                }
                Cold::Away(at, target) => {
                    self.asm.land(at);
                    self.asm.constant(SCRATCH2, target);
                    self.indirect();
                }
                Cold::String { at, on, moves, size } => {
                    self.asm.land(at);
                    self.string_again(on, moves, size);
                }
                Cold::Compare { at, on, moves, size, tries } => {
                    self.asm.land(at);
                    self.compare_again(on, moves, size, tries);
                }
                Cold::Indirect(at) => {
                    self.asm.land(at);
                    self.indirect();
                }
            }
        }
    }

    /// A point here, whose flags are brought to the host's when there is no name for where they are.
    fn recorded_point(&mut self) {
        // In line this would be one of the ways that are counted.
        let mut uncounted = crate::Counts::default();
        self.flags.recorded(&mut self.asm, &mut uncounted);
        self.point();
    }

    /// `call gs:[stub]`.
    pub fn call(&mut self, stub: usize) {
        self.asm.template([0x65, 0xff, 0x14, 0x25, 0, 0, 0, 0], [(4, stub as u32)]);
    }

    /// The instruction being translated is the interpreter's.
    pub fn interpret(&mut self) {
        let mut uncounted = crate::Counts::default();
        self.flags.bring_back(&mut self.asm, &mut uncounted);
        self.asm.constant(SCRATCH2, self.key.pc.wrapping_add(self.guest.into()));
        self.jump(area::stub::LEAVE);
    }

    pub fn bring_back(&mut self) {
        self.flags.bring_back(&mut self.asm, self.counts);
    }

    /// Emits the branch that ends the block.
    pub fn branch(&mut self, d: &Decoded, flow: Flow) {
        self.kept = false;
        if self.held && matches!(flow, Flow::Syscall | Flow::Sysret | Flow::Iret) {
            self.interpret();
            return;
        }
        let next = d.insn.next_pc();
        match flow {
            Flow::Jump(target) => {
                self.tally(if self.leaves(target) { Tally::JumpOther } else { Tally::JumpSame }, 1);
                if self.polls(target) {
                    self.poll(false);
                }
                self.let_go();
                self.bring_back();
                self.exit(Go::Jump, target);
            }
            Flow::Branch(condition, target) => {
                self.tally(if self.leaves(target) || self.leaves(next) { Tally::BranchOther } else { Tally::BranchSame }, 1);
                if self.polls(target) || self.polls(next) {
                    self.poll(false);
                }
                self.let_go();
                self.bring_back();
                self.exit(Go::If(condition), target);
                self.tally(Tally::NotTaken, 1);
                self.exit(Go::Jump, next);
            }
            Flow::CountZero { target, half } => {
                self.tally(if self.leaves(target) || self.leaves(next) { Tally::BranchOther } else { Tally::BranchSame }, 1);
                if self.polls(target) || self.polls(next) {
                    self.poll(false);
                }
                self.let_go();
                self.bring_back();
                if half {
                    self.asm.bytes(&[0x67]);
                }
                self.asm.bytes(&[0xe3, 0]);
                let taken = self.asm.here() - 1;
                self.tally(Tally::NotTaken, 1);
                self.exit(Go::Jump, next);
                self.asm.land_short(taken);
                self.exit(Go::Jump, target);
            }
            Flow::Call(target) => {
                self.tally(if self.leaves(target) { Tally::CallOther } else { Tally::CallSame }, 1);
                if self.polls(target) {
                    self.poll(true);
                }
                self.push_return(next);
                self.let_go();
                self.exit(Go::Call, target);
                self.returned(next);
            }
            Flow::Return(drop) => {
                self.tally(Tally::Return, 1);
                self.poll(true);
                let from = self.check(Place::Stack(0), READ);
                self.touch();
                self.asm.load(SCRATCH2, from, 8);
                self.canonical();
                self.let_go();
                self.flags.bring_back_with(SCRATCH, &mut self.asm, self.counts);
                self.move_stack(8 + i32::from(drop));
                self.constant_mode();
                needed(&self.asm);
                self.asm.bytes(&[0xc3]);
            }
            Flow::Indirect { call } => {
                self.tally(if call { Tally::CallIndirect } else { Tally::JumpIndirect }, 1);
                let memory = d.shape.memory;
                if let Some((place, access)) = memory {
                    let from = self.check(place, access);
                    self.touch();
                    self.asm.load(SCRATCH2, from, 8);
                } else {
                    self.flags.clobber(false, &mut self.asm, self.counts);
                    self.register_target(d);
                }
                self.canonical();
                if !call {
                    self.let_go();
                    self.flags.bring_back_with(SCRATCH, &mut self.asm, self.counts);
                    self.indirect();
                    return;
                }
                if memory.is_some() {
                    self.asm.store(SPILL, SCRATCH2);
                    self.push_return(next);
                    self.asm.load(SCRATCH2, SPILL, 8);
                } else {
                    self.push_return(next);
                    self.register_target(d);
                }
                self.let_go();
                // A `call` for the host's stack, whatever the guest calls.
                self.asm.bytes(&[0xe8, 0, 0, 0, 0]);
                self.out_of_line(Cold::Indirect(self.asm.here() - 4));
                self.returned(next);
            }
            Flow::Syscall => {
                self.tally(Tally::Syscall, 1);
                self.bring_back();
                self.asm.mov(SCRATCH2, RCX);
                self.asm.load(RCX, Rm::area(area::SYSCALL_MODE), 8);
                // jrcxz
                self.asm.bytes(&[0xe3, 0]);
                let refused = self.asm.here() - 1;
                self.asm.constant(RCX, next);
                self.jump(area::stub::SYSCALL);
                self.asm.land_short(refused);
                self.asm.mov(RCX, SCRATCH2);
                self.interpret();
            }
            Flow::Sysret => {
                self.tally(Tally::Sysret, 1);
                self.flags.clobber(false, &mut self.asm, self.counts);
                self.asm.alu_imm(Alu::Cmp, Rm::area(area::SYSRET_MODE), 0, 8);
                let refused = self.asm.jcc(E);
                self.out_of_line(Cold::Interpret(refused));
                self.asm.load(SCRATCH, Rm::area(area::STATE + offset::GPR + 8 * 11), 8);
                // test r10, gs:[HELD_FLAGS]
                self.asm.modrm(Opcode::sized(0x85, 8), SCRATCH, Rm::area(area::HELD_FLAGS), Bytes::None, &[]);
                let stopped = self.asm.jcc(NE);
                self.out_of_line(Cold::Interpret(stopped));
                self.asm.mov(SCRATCH2, RCX);
                self.canonical();
                self.jump(area::stub::SYSRET);
            }
            // The stub has the kernel's own TLB built in.
            Flow::Iret if self.mode.has(CodeMode::USER_PAGES) => self.interpret(),
            Flow::Iret => {
                self.flags.put_away(0, &mut self.asm, self.counts);
                let mut refused = Vec::new();
                // The frame's page and the table's.
                for _ in 0..2 {
                    self.point();
                    self.call(area::stub::IRET);
                    // test r11d, r11d
                    self.asm.modrm(Opcode::sized(0x85, 4), SCRATCH2, Rm::Reg(SCRATCH2), Bytes::None, &[]);
                    refused.push(self.asm.jcc(E));
                    self.point();
                    self.call(area::stub::MISS);
                }
                self.point();
                self.call(area::stub::IRET);
                for at in refused {
                    self.asm.land(at);
                }
                self.interpret();
            }
        }
    }

    /// The register an indirect branch names, to [`SCRATCH2`].
    fn register_target(&mut self, d: &Decoded) {
        match home(d.shape.rm) {
            Home::Host(r) => self.asm.mov(SCRATCH2, r),
            Home::Area(m) => self.asm.load(SCRATCH2, m, 8),
        }
    }

    /// Goes on if the address in [`SCRATCH2`] is canonical. Going to another is #GP at the branch, before it
    /// changes anything (SDM 2B, RET; APM 3, RET). The host's flags are lost, and [`SCRATCH`].
    fn canonical(&mut self) {
        // Nothing is saved here, which would change the address.
        self.flags.lose();
        self.asm.mov(SCRATCH, SCRATCH2);
        // sar r10, 47; inc r10: 0 or 1 for a canonical one.
        self.asm.modrm(Opcode::sized(0xc1, 8), 7, Rm::Reg(SCRATCH), Bytes::None, &[47]);
        self.asm.modrm(Opcode::sized(0xff, 8), 0, Rm::Reg(SCRATCH), Bytes::None, &[]);
        self.asm.alu_imm(Alu::Cmp, Rm::Reg(SCRATCH), 1, 8);
        let at = self.asm.jcc(A);
        self.out_of_line(Cold::Interpret(at));
    }

    /// A call's push, with the flags in the host's after it.
    fn push_return(&mut self, next: u64) {
        let to = self.check(TOP, WRITE);
        self.bring_back();
        if let Ok(short) = i32::try_from(next as i64) {
            self.touch();
            self.asm.modrm(Opcode::sized(0xc7, 8), 0, to, Bytes::None, &short.to_le_bytes());
        } else {
            self.asm.constant(SCRATCH2, next);
            self.touch();
            self.asm.store(to, SCRATCH2);
        }
        self.move_stack(-8);
    }

    /// Goes on at `next`, where nothing branched. That is ahead of the block's start, so without a poll it can only
    /// go on like this to the page's end.
    pub fn fall_through(&mut self, next: u64) {
        self.tally(Tally::Through, 1);
        if self.leaves(next) {
            self.poll(false);
        }
        self.bring_back();
        self.exit(Go::Jump, next);
    }
}
