//! Branches, calls and the ends of blocks (docs/design/x86-translator.md section 3), and what a block
//! keeps out of line.

use emu_x86dec::{Insn, Op, Operand};
use emu_x86math::{align_padding, page_tag};

use crate::alu::{Decoded, READ, Raw, SPILL, TOP, WRITE};
use crate::emit::{Alu, Asm, Bytes, NE, Opcode, Rm};
use crate::flags::Flags;
use crate::mem::{Miss, Place};
use crate::regs::{Home, RCX, RSP, SCRATCH, SCRATCH2, bit, home};
use crate::{Exit, ExitKind, Gen, area};

/// Where a block goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flow {
    Jump(u64),
    /// With its condition code.
    Branch(u8, u64),
    /// `jrcxz`.
    CountZero(u64),
    Call(u64),
    /// With the bytes dropped above the return address.
    Return(u16),
    /// To the address in a register or memory.
    Indirect {
        call: bool,
    },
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
        Some(match (raw.opcode.map, raw.opcode.byte, raw.modrm >> 3 & 7) {
            (0, 0xe9 | 0xeb, _) => (Flow::Jump(target), 0),
            (0, 0x70..=0x7f, _) | (1, 0x80..=0x8f, _) => (Flow::Branch(raw.opcode.byte & 15, target), 0),
            (0, 0xe3, _) if insn.op() == Op::Jrcxz => (Flow::CountZero(target), 0),
            (0, 0xe8, _) => (Flow::Call(target), bit(RSP)),
            (0, 0xc2, _) => (Flow::Return(raw.value(2) as u16), bit(RSP)),
            (0, 0xc3, _) => (Flow::Return(0), bit(RSP)),
            // `call rsp` goes where rsp was before the push.
            (0, 0xff, 2) if raw.modrm != 0xc0 | 2 << 3 | RSP || raw.rex & 1 != 0 => (Flow::Indirect { call: true }, bit(RSP)),
            (0, 0xff, 4) => (Flow::Indirect { call: false }, 0),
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
    /// Asks for the exit's link.
    Landing(u16),
    /// To a known address in another page.
    Away {
        at: u32,
        target: u64,
    },
}

/// A [`Cold`] path with what holds where it leaves the block's own code.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OutOfLine {
    path: Cold,
    guest: u16,
    flags: Flags,
}

impl Gen<'_> {
    pub fn out_of_line(&mut self, path: Cold) {
        self.cold.push(OutOfLine { path, guest: self.guest, flags: self.flags });
    }

    /// Emits what was put off to the block's end.
    pub fn finish(&mut self) {
        for i in 0..self.cold.len() {
            let OutOfLine { path, guest, flags } = self.cold[i];
            (self.guest, self.flags) = (guest, flags);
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
                Cold::Landing(number) => {
                    let exit = self.exits[usize::from(number)];
                    self.asm.land(exit.at);
                    self.asm.constant(SCRATCH2, exit.target);
                    self.asm.constant(SCRATCH, number.into());
                    self.call(area::stub::EXIT);
                }
                Cold::Away { at, target } => {
                    self.asm.land(at);
                    self.asm.constant(SCRATCH2, target);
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
        self.asm.modrm(Opcode::sized(0xff, 4), 2, Rm::area(stub), Bytes::None, &[]);
    }

    /// Leaves for the address in [`SCRATCH2`], with the guest's flags in the host's.
    fn indirect(&mut self) {
        self.asm.constant(SCRATCH, self.key.mode.0.into());
        self.asm.modrm(Opcode::sized(0xff, 4), 4, Rm::area(area::stub::INDIRECT), Bytes::None, &[]);
    }

    /// The instruction at the point is the interpreter's.
    pub fn interpret(&mut self) {
        self.recorded_point();
        self.call(area::stub::INTERPRET);
    }

    fn bring_back(&mut self) {
        self.flags.bring_back(&mut self.asm, self.counts);
    }

    /// Leaves for `target` when `condition` holds, or always. The guest's flags are in the host's.
    pub fn exit(&mut self, condition: Option<u8>, target: u64) {
        if page_tag(target) == page_tag(self.key.pc) {
            let opcode: &[u8] = match condition {
                Some(c) => &[0x0f, 0x80 | c],
                None => &[0xe9],
            };
            pad(&mut self.asm, opcode.len() as u32);
            self.asm.bytes(opcode);
            let number = self.exits.len() as u16;
            self.exits.push(Exit { at: self.asm.here(), kind: ExitKind::SamePage, target });
            self.asm.bytes(&[0; 4]);
            self.out_of_line(Cold::Landing(number));
        } else if let Some(c) = condition {
            let at = self.asm.jcc(c);
            self.out_of_line(Cold::Away { at, target });
        } else {
            self.asm.constant(SCRATCH2, target);
            self.indirect();
        }
    }

    /// A jump back into the page asks whether somebody wants the vCPU. One that leaves it goes through a
    /// stub that does.
    fn poll_before(&mut self, target: u64) {
        if page_tag(target) == page_tag(self.key.pc) && target <= self.key.pc.wrapping_add(self.guest.into()) {
            self.poll();
        }
    }

    fn poll(&mut self) {
        let request = Rm::area(area::REQUEST);
        if self.flags.host && !self.flags.saved && self.flags.source.is_none() {
            // Without the flags, which are nowhere else: `jrcxz` looks at rcx only.
            self.counts.flagless += 1;
            self.asm.mov(SCRATCH2, RCX);
            self.asm.load(RCX, request, 4);
            self.asm.bytes(&[0xe3, 5, 0xe9, 0, 0, 0, 0]);
            let at = self.asm.here() - 4;
            self.asm.mov(RCX, SCRATCH2);
            let on = self.asm.here();
            self.out_of_line(Cold::Poll { at, on, spared: true });
        } else {
            self.flags.clobber(false, &mut self.asm, self.counts);
            self.asm.alu_imm(Alu::Cmp, request, 0, 4);
            let at = self.asm.jcc(NE);
            let on = self.asm.here();
            self.out_of_line(Cold::Poll { at, on, spared: false });
        }
    }

    /// Emits the branch that ends the block.
    pub fn branch(&mut self, d: &Decoded, flow: Flow) {
        self.kept = false;
        let next = d.insn.next_pc();
        match flow {
            Flow::Jump(target) => {
                self.poll_before(target);
                self.bring_back();
                self.exit(None, target);
            }
            Flow::Branch(condition, target) => {
                self.poll_before(target);
                self.bring_back();
                self.exit(Some(condition), target);
                self.exit(None, next);
            }
            Flow::CountZero(target) => {
                self.poll_before(target);
                self.bring_back();
                self.asm.bytes(&[0xe3, 0]);
                let taken = self.asm.here() - 1;
                self.exit(None, next);
                self.asm.land_short(taken);
                self.exit(None, target);
            }
            Flow::Call(target) => {
                self.poll_before(target);
                self.push_return(next);
                self.exit(None, target);
            }
            Flow::Return(drop) => {
                let from = self.check(Place::Stack(0), READ);
                self.bring_back();
                self.touch();
                self.asm.load(SCRATCH2, from, 8);
                self.move_stack(8 + i32::from(drop));
                self.indirect();
            }
            Flow::Indirect { call } => {
                if let Some((place, access)) = d.shape.memory {
                    let from = self.check(place, access);
                    if !call {
                        self.bring_back();
                    }
                    self.touch();
                    self.asm.load(SCRATCH2, from, 8);
                    if call {
                        self.asm.store(SPILL, SCRATCH2);
                        self.push_return(next);
                        self.asm.load(SCRATCH2, SPILL, 8);
                    }
                } else {
                    if call {
                        self.push_return(next);
                    } else {
                        self.bring_back();
                    }
                    match home(d.shape.rm) {
                        Home::Host(r) => self.asm.mov(SCRATCH2, r),
                        Home::Area(m) => self.asm.load(SCRATCH2, m, 8),
                    }
                }
                self.indirect();
            }
        }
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

    /// Goes on at `next`, where nothing branched.
    pub fn fall_through(&mut self, next: u64) {
        self.bring_back();
        self.exit(None, next);
    }
}

/// Makes the displacement of a jump with `opcode` bytes of opcode a multiple of 4.
fn pad(asm: &mut Asm, opcode: u32) {
    let nops: &[u8] = match align_padding(asm.here(), opcode) {
        0 => &[],
        1 => &[0x90],
        2 => &[0x66, 0x90],
        _ => &[0x0f, 0x1f, 0x00],
    };
    asm.bytes(nops);
}
