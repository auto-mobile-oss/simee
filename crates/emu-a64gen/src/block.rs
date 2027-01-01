//! One block: guest instructions from an address to the first branch, the first that isn't
//! translated, or the end of their page.
//!
//! A block is entered at its first word, which charges its instructions to the run's budget. It
//! leaves by the way out with the guest's state exact: every check that can fail comes before the
//! instruction has changed anything, and its way out is a stub behind the block that gives back
//! what wasn't run.

use alloc::vec::Vec;

use emu_a64cpu::reg;
use emu_a64dec::{Addr, Args, Feature, Insn, Op, Reg, Size, decode};

use crate::map::{self, SP, T0, T1, T2, ZR};
use crate::{Gate, Mode, Reason, area, asm};

/// The most instructions a block holds.
pub const LIMIT: usize = 32;

/// The most words a block may have: its branches (at most a 14-bit offset, `TBZ`'s) reach all of
/// it.
pub const MAX_WORDS: usize = 0x1000;

/// The words of a block's head: it takes its instructions from the budget.
const HEAD: usize = 4;

/// What [`Reason::Next`] leaves in the area's detail word: which kind of branch missed the jump
/// cache. Only a profile reads it.
pub const NEXT_RETURN: u16 = 0;
pub const NEXT_INDIRECT: u16 = 1;
pub const NEXT_CALL: u16 = 2;
pub const NEXT_DIRECT: u16 = 3;

/// `DC ZVA`'s block, as `DCZID_EL0` tells the guest.
const ZVA_BYTES: u32 = emu_a64cpu::id::ZVA_BYTES as u32;

/// A translated block.
#[derive(Debug)]
pub struct Block {
    pub code: Vec<u32>,
    /// The guest instructions it runs when nothing leaves it early.
    pub instructions: u32,
}

/// Where a forward branch of the block leads, filled in at its end.
struct Stub {
    /// The branch's place in the code.
    at: usize,
    /// The branch with no offset.
    branch: Branch,
    /// The guest instruction it leaves at, and how.
    index: usize,
    way: Way,
    /// For a miss: the word where that instruction's code begins, when the runtime may go on
    /// there after filling the TLB.
    resume: Option<usize>,
}

/// How a stub goes on.
#[derive(Clone, Copy)]
enum Way {
    /// Out of translated code, for this reason, at the instruction (or after it, for
    /// [`Reason::Next`]).
    Leave(Reason),
    /// To the guest address, by a link or the jump cache, after the branch at the instruction
    /// that was taken.
    Go(u64),
}

#[derive(Clone, Copy)]
enum Branch {
    Cbnz(u32),
    Tbnz(u32, u32),
    Cbz(u32),
    /// A guest conditional branch, as it is.
    Cond(u8),
    Compare {
        sf: bool,
        nonzero: bool,
        rt: u32,
    },
    Test {
        set: bool,
        rt: u32,
        bit: u32,
    },
}

struct Generator {
    code: Vec<u32>,
    stubs: Vec<Stub>,
    pc: u64,
    mode: Mode,
    /// The block's place in the cache and the way out's, in words.
    start: u32,
    exit: u32,
    /// The place of the code that loads V0 to V31.
    load: u32,
    /// An instruction before this one in the block has seen to it that they are loaded.
    loaded: bool,
    /// Where the instruction being made begins, and whether V0 to V31 were loaded before it.
    begins: usize,
    loaded_before: bool,
}

/// What an instruction did to the block.
enum Emitted {
    Next,
    /// It ended the block, having written the ways out.
    Ended,
}

/// A register operand of an instruction that is copied: where its field is in the word.
#[derive(Clone, Copy)]
struct Operand {
    field: u32,
    reg: Reg,
    read: bool,
    write: bool,
}

const fn reads(field: u32, reg: Reg) -> Operand {
    Operand { field, reg, read: true, write: false }
}

const fn writes(field: u32, reg: Reg) -> Operand {
    Operand { field, reg, read: false, write: true }
}

const RD: u32 = 0;
const RN: u32 = 5;
const RA: u32 = 10;
const RM: u32 = 16;

/// Translates the block at `pc`, whose words are `words` (no further than the page's end). The
/// block will be at word `start` of the code cache, which begins with `gate`. `None`: the first
/// instruction isn't translated.
pub fn block(pc: u64, words: &[u32], mode: Mode, start: u32, gate: &Gate) -> Option<Block> {
    let (exit, load) = (gate.exit, gate.load);
    let mut g =
        Generator { code: Vec::new(), stubs: Vec::new(), pc, mode, start, exit, load, loaded: false, begins: 0, loaded_before: false };
    g.code.resize(HEAD, 0);
    let mut count = 0;
    let mut ended = false;
    let mut refused = false;
    for &word in words.iter().take(LIMIT) {
        let (code, stubs, loaded) = (g.code.len(), g.stubs.len(), g.loaded);
        match decode(word).and_then(|insn| g.instruction(&insn, word, count)) {
            Some(Emitted::Next) => count += 1,
            Some(Emitted::Ended) => {
                count += 1;
                ended = true;
                break;
            }
            None => {
                g.code.truncate(code);
                g.stubs.truncate(stubs);
                g.loaded = loaded;
                refused = true;
                break;
            }
        }
    }
    if count == 0 {
        return None;
    }
    let next = pc.wrapping_add(4 * count as u64);
    if refused {
        g.set_pc(next);
        g.leave(Reason::Interpret);
    } else if !ended {
        g.go(next);
    }
    g.finish(count);
    (g.code.len() <= MAX_WORDS).then_some(())?;
    Some(Block { code: g.code, instructions: count as u32 })
}

impl Generator {
    fn push(&mut self, word: u32) {
        self.code.push(word);
    }

    /// The head, and the stubs behind the block.
    fn finish(&mut self, count: usize) {
        let out_of_budget = self.code.len();
        self.set_pc(self.pc);
        self.leave(Reason::Budget);
        let head = [
            asm::ldr(T0, SP, area::BUDGET),
            asm::sub_imm(T0, T0, count as u32, false),
            asm::test_branch(true, T0, 63, (out_of_budget - 2) as i32),
            asm::str(T0, SP, area::BUDGET),
        ];
        self.code[..HEAD].copy_from_slice(&head);
        let mut tails: Vec<(Reason, usize)> = Vec::new();
        for stub in core::mem::take(&mut self.stubs) {
            let words = (self.code.len() - stub.at) as i32;
            self.code[stub.at] = match stub.branch {
                Branch::Cbnz(rt) => asm::compare_branch(true, true, rt, words),
                Branch::Tbnz(rt, bit) => asm::test_branch(true, rt, bit, words),
                Branch::Cbz(rt) => asm::compare_branch(true, false, rt, words),
                Branch::Cond(cond) => asm::b_cond(cond, words),
                Branch::Compare { sf, nonzero, rt } => asm::compare_branch(sf, nonzero, rt, words),
                Branch::Test { set, rt, bit } => asm::test_branch(set, rt, bit, words),
            };
            if matches!(stub.way, Way::Leave(Reason::Miss { .. })) {
                self.push(asm::str(T0, SP, area::DETAIL));
            }
            // The head charged the whole block; a way that is `Reason::Next` or a taken branch has
            // run its instruction.
            let ran = stub.index + usize::from(matches!(stub.way, Way::Leave(Reason::Next) | Way::Go(_)));
            match stub.way {
                // What the stubs of a reason share is after them, once: each says how many
                // instructions ran and goes there.
                Way::Leave(reason) => {
                    self.push(asm::movz(T1, ran as u16, 0));
                    if matches!(reason, Reason::Miss { .. }) {
                        self.push(match stub.resume {
                            Some(begins) => asm::adr(T2, begins as i32 - self.code.len() as i32),
                            None => asm::movz(T2, 0, 0),
                        });
                    }
                    tails.push((reason, self.code.len()));
                    self.push(0);
                }
                Way::Go(target) => {
                    if count > ran {
                        self.push(asm::ldr(T1, SP, area::BUDGET));
                        self.push(asm::add_imm(T1, T1, (count - ran) as u32, false));
                        self.push(asm::str(T1, SP, area::BUDGET));
                    }
                    self.go(target);
                }
            }
        }
        let mut done: Vec<(Reason, usize)> = Vec::new();
        for (reason, at) in tails {
            let here = match done.iter().find(|&&(r, _)| r == reason) {
                Some(&(_, here)) => here,
                None => {
                    let here = self.code.len();
                    // `x16` holds the instructions that ran: give back the budget of the rest, and
                    // the PC is after them. A miss leaves the budget, which the runtime gives back
                    // only when it doesn't go on in the block, and says where to go on.
                    if matches!(reason, Reason::Miss { .. }) {
                        self.push(asm::str(T2, SP, area::RESUME));
                        self.push(asm::movz(T2, count as u16, 0));
                        self.push(asm::sub(T2, T2, T1));
                        self.push(asm::str(T2, SP, area::REFUND));
                    } else {
                        self.push(asm::ldr(T2, SP, area::BUDGET));
                        self.push(asm::add_imm(T2, T2, count as u32, false));
                        self.push(asm::sub(T2, T2, T1));
                        self.push(asm::str(T2, SP, area::BUDGET));
                    }
                    self.immediate(T2, self.pc);
                    self.push(asm::add_shifted(T2, T2, T1, 2));
                    self.push(asm::str(T2, SP, area::PC));
                    self.leave(reason);
                    done.push((reason, here));
                    here
                }
            };
            self.code[at] = asm::b(here as i32 - at as i32);
        }
    }

    /// A branch to a stub that leaves at instruction `index`.
    fn check(&mut self, branch: Branch, index: usize, reason: Reason) {
        // The code from the instruction's start can be run again by a fresh way in, unless it
        // counts on V0 to V31 that an earlier instruction of the block loaded.
        let resume = (matches!(reason, Reason::Miss { .. }) && !self.loaded_before).then_some(self.begins);
        self.stubs.push(Stub { at: self.code.len(), branch, index, way: Way::Leave(reason), resume });
        self.push(0);
    }

    /// A branch, taken when the guest's is, to a stub that goes on at `target`. The block goes on
    /// with what follows the guest's branch.
    fn branches(&mut self, branch: Branch, index: usize, target: u64) {
        self.stubs.push(Stub { at: self.code.len(), branch, index, way: Way::Go(target), resume: None });
        self.push(0);
    }

    fn immediate(&mut self, rd: u32, value: u64) {
        let halves = [value as u16, (value >> 16) as u16, (value >> 32) as u16, (value >> 48) as u16];
        let ones = halves.iter().filter(|&&h| h == 0xffff).count();
        let zeros = halves.iter().filter(|&&h| h == 0).count();
        let skip = if ones > zeros { 0xffff } else { 0 };
        let mut first = true;
        for (i, half) in halves.into_iter().enumerate() {
            if half == skip {
                continue;
            }
            let shift = 16 * i as u32;
            self.push(match (first, skip) {
                (true, 0) => asm::movz(rd, half, shift),
                (true, _) => asm::movn(rd, !half, shift),
                (false, _) => asm::movk(rd, half, shift),
            });
            first = false;
        }
        if first {
            self.push(if skip == 0 { asm::movz(rd, 0, 0) } else { asm::movn(rd, 0, 0) });
        }
    }

    fn set_pc(&mut self, pc: u64) {
        self.immediate(T1, pc);
        self.push(asm::str(T1, SP, area::PC));
    }

    fn leave(&mut self, reason: Reason) {
        self.push(asm::movz(T1, reason.code(), 0));
        self.push(asm::str(T1, SP, area::REASON));
        let here = self.start + self.code.len() as u32;
        self.push(asm::b(self.exit.wrapping_sub(here) as i32));
    }

    /// The way to the constant address `target`: in this page a branch the runtime patches to
    /// the block there, and elsewhere the jump cache, which is emptied when a mapping may have
    /// changed.
    fn go(&mut self, target: u64) {
        if target >> 12 == self.pc >> 12 {
            let link = self.start + self.code.len() as u32;
            self.push(asm::b(1));
            self.set_pc(target);
            self.immediate(T1, u64::from(link));
            self.push(asm::str(T1, SP, area::DETAIL));
            self.leave(Reason::Link);
        } else {
            self.immediate(T0, target);
            self.jump(NEXT_DIRECT);
        }
    }

    /// Goes to the guest address in `T0` by the jump cache; a miss says by `kind` which way it
    /// came.
    fn jump(&mut self, kind: u16) {
        self.push(asm::ubfx(T1, T0, 2, area::JUMPS.trailing_zeros()));
        self.push(asm::add_imm(T1, T1, area::jump_cache(self.mode.view) >> 4, false));
        self.push(asm::add_extended(T1, SP, T1, 3, 4));
        self.push(asm::ldp(T1, T2, T1, 0));
        self.push(asm::eor(T1, T1, T0));
        self.push(asm::compare_branch(true, true, T1, 2));
        self.push(asm::br(T2));
        self.push(asm::str(T0, SP, area::PC));
        self.push(asm::movz(T1, kind, 0));
        self.push(asm::str(T1, SP, area::DETAIL));
        self.leave(Reason::Next);
    }

    /// The host register that holds guest register `r`, loaded into `scratch` when it has no home.
    fn value(&mut self, r: Reg, scratch: u32) -> u32 {
        let Some(guest) = map::guest(r) else { return ZR };
        match map::home(guest) {
            Some(host) => host,
            None => {
                self.push(asm::ldr(scratch, SP, area::X + 8 * guest as u32));
                scratch
            }
        }
    }

    /// The host register to leave guest register `r`'s new value in; [`Generator::keep`] puts it
    /// away.
    fn destination(r: Reg, scratch: u32) -> u32 {
        match map::guest(r) {
            None => ZR,
            Some(guest) => map::home(guest).unwrap_or(scratch),
        }
    }

    fn keep(&mut self, r: Reg, from: u32) {
        if let Some(guest) = map::guest(r)
            && map::home(guest).is_none()
        {
            self.push(asm::str(from, SP, area::X + 8 * guest as u32));
        }
    }

    /// The instruction `word`, with its register fields changed to the guest registers' homes.
    fn copy(&mut self, mut word: u32, operands: &[Operand]) {
        let mut scratch = [T0, T1, T2].into_iter();
        let mut store = None;
        for operand in operands {
            let guest = map::guest(operand.reg);
            let host = match guest.map(map::home) {
                None => ZR,
                Some(Some(host)) => host,
                Some(None) => {
                    // A register only written takes the first: the instruction reads its sources
                    // before it writes.
                    let host = if operand.read { scratch.next().unwrap_or(T2) } else { T0 };
                    if operand.read {
                        self.value(operand.reg, host);
                    }
                    if operand.write {
                        store = Some((operand.reg, host));
                    }
                    host
                }
            };
            word = (word & !(31 << operand.field)) | (host << operand.field);
        }
        self.push(word);
        if let Some((reg, host)) = store {
            self.keep(reg, host);
        }
    }

    /// One instruction. `None`: it isn't translated.
    fn instruction(&mut self, insn: &Insn, word: u32, index: usize) -> Option<Emitted> {
        match insn.feature() {
            Feature::Base | Feature::Lrcpc | Feature::Lrcpc2 => {}
            // Not offered to a guest, so undefined whatever the host has.
            Feature::Lor | Feature::FlagM | Feature::FlagM2 | Feature::PAuth => return None,
            feature if self.mode.host.has(feature) => {}
            _ => return None,
        }
        let pc = self.pc.wrapping_add(4 * index as u64);
        (self.begins, self.loaded_before) = (self.code.len(), self.loaded);
        match insn.args {
            Args::Adr { rd, offset } => {
                let base = if insn.op == Op::Adrp { pc & !0xfff } else { pc };
                if rd != Reg::ZR {
                    let host = Self::destination(rd, T0);
                    self.immediate(host, base.wrapping_add_signed(offset));
                    self.keep(rd, host);
                }
            }
            Args::Imm2 { rd, rn, .. } => {
                matches!(insn.op, Op::Add | Op::Adds | Op::Sub | Op::Subs | Op::And | Op::Orr | Op::Eor | Op::Ands).then_some(())?;
                self.copy(word, &[reads(RN, rn), Operand { field: RD, reg: rd, read: false, write: true }]);
            }
            Args::MovWide { rd, .. } => {
                self.copy(word, &[Operand { field: RD, reg: rd, read: insn.op == Op::Movk, write: true }]);
            }
            Args::Bitfield { rd, rn, .. } => {
                let rd = Operand { field: RD, reg: rd, read: insn.op == Op::Bfm, write: true };
                self.copy(word, &[reads(RN, rn), rd]);
            }
            Args::Extr { rd, rn, rm, .. } | Args::Shifted { rd, rn, rm, .. } | Args::Extended { rd, rn, rm, .. } => {
                self.copy(word, &[reads(RN, rn), reads(RM, rm), Operand { field: RD, reg: rd, read: false, write: true }]);
            }
            Args::CondSelect { rd, rn, rm, .. } => {
                self.copy(word, &[reads(RN, rn), reads(RM, rm), Operand { field: RD, reg: rd, read: false, write: true }]);
            }
            Args::CondCompare { rn, rm, .. } => self.copy(word, &[reads(RN, rn), reads(RM, rm)]),
            Args::CondCompareImm { rn, .. } => self.copy(word, &[reads(RN, rn)]),
            Args::Regs { rd, rn, rm, ra, .. } => {
                use Op::*;
                let d = Operand { field: RD, reg: rd, read: false, write: true };
                match insn.op {
                    Madd | Msub | Smaddl | Smsubl | Umaddl | Umsubl => {
                        self.copy(word, &[reads(RN, rn), reads(RM, rm), reads(RA, ra), d]);
                    }
                    // The third source's field should be 31.
                    Smulh | Umulh => self.copy(word | (31 << RA), &[reads(RN, rn), reads(RM, rm), d]),
                    Udiv | Sdiv | Lslv | Lsrv | Asrv | Rorv | Adc | Adcs | Sbc | Sbcs | Crc32b | Crc32h | Crc32w | Crc32x | Crc32cb
                    | Crc32ch | Crc32cw | Crc32cx => self.copy(word, &[reads(RN, rn), reads(RM, rm), d]),
                    Rbit | Rev16 | Rev | Rev32 | Clz | Cls => self.copy(word, &[reads(RN, rn), d]),
                    _ => return None,
                }
            }
            Args::Branch { offset } => {
                if insn.op == Op::Bl {
                    self.link_register(pc);
                }
                self.go(pc.wrapping_add_signed(offset));
                return Some(Emitted::Ended);
            }
            // A branch forward is taken less often than not: the block goes on past it.
            Args::CondBranch { cond, offset } if self.goes_on(offset) => {
                self.branches(Branch::Cond(cond.0), index, pc.wrapping_add_signed(offset));
            }
            Args::CompareBranch { sf, rt, offset } if self.goes_on(offset) => {
                let host = self.value(rt, T0);
                let nonzero = insn.op == Op::Cbnz;
                self.branches(Branch::Compare { sf, nonzero, rt: host }, index, pc.wrapping_add_signed(offset));
            }
            Args::TestBranch { rt, bit, offset } if self.goes_on(offset) => {
                let host = self.value(rt, T0);
                let set = insn.op == Op::Tbnz;
                self.branches(Branch::Test { set, rt: host, bit: u32::from(bit) }, index, pc.wrapping_add_signed(offset));
            }
            Args::CondBranch { cond, offset } => {
                self.either(pc, offset, |words| asm::b_cond(cond.0, words));
                return Some(Emitted::Ended);
            }
            Args::CompareBranch { sf, rt, offset } => {
                let host = self.value(rt, T0);
                let nonzero = insn.op == Op::Cbnz;
                self.either(pc, offset, |words| asm::compare_branch(sf, nonzero, host, words));
                return Some(Emitted::Ended);
            }
            Args::TestBranch { rt, bit, offset } => {
                let host = self.value(rt, T0);
                let set = insn.op == Op::Tbnz;
                self.either(pc, offset, |words| asm::test_branch(set, host, u32::from(bit), words));
                return Some(Emitted::Ended);
            }
            Args::BranchReg { .. } if insn.op == Op::Eret && self.mode.view != 0 => {
                // The runtime takes the return, which changes the level the code runs at.
                self.set_pc(pc);
                self.leave(Reason::Eret);
                return Some(Emitted::Ended);
            }
            Args::BranchReg { rn, .. } => {
                matches!(insn.op, Op::Br | Op::Blr | Op::Ret).then_some(())?;
                let host = self.value(rn, T0);
                if host != T0 {
                    self.push(asm::mov(T0, host));
                }
                if insn.op == Op::Blr {
                    self.link_register(pc);
                }
                self.jump(match insn.op {
                    Op::Ret => NEXT_RETURN,
                    Op::Br => NEXT_INDIRECT,
                    _ => NEXT_CALL,
                });
                return Some(Emitted::Ended);
            }
            Args::Fp { size, .. }
            | Args::FpCompare { size, .. }
            | Args::FpCondCompare { size, .. }
            | Args::FpSelect { size, .. }
            | Args::FpImm { size, .. }
            | Args::Vec { size, .. }
            | Args::VecImm { size, .. }
            | Args::VecElem { size, .. } => {
                // FCMLA and FCADD of half precision are FEAT_FP16's as well.
                (insn.feature() != Feature::Fcma || size != Size::H || self.mode.host.has(Feature::Fp16)).then_some(())?;
                self.floating(index);
                self.push(word);
            }
            Args::FpConvert { .. } => {
                self.floating(index);
                self.push(word);
            }
            Args::FpInt { rd, rn, .. } => {
                // Its Z flag for a flushed denormal differs between CPUs, the interpreter's among
                // them.
                (insn.op != Op::Fjcvtzs).then_some(())?;
                self.floating(index);
                let operand = if matches!(insn.op, Op::Scvtf | Op::Ucvtf | Op::FmovFromGeneral) {
                    reads(RN, Reg::zr(u32::from(rn)))
                } else {
                    writes(RD, Reg::zr(u32::from(rd)))
                };
                self.copy(word, &[operand]);
            }
            Args::Lane { rd, rn, .. } => {
                self.floating(index);
                match insn.op {
                    Op::DupGeneral | Op::InsGeneral => self.copy(word, &[reads(RN, Reg::zr(u32::from(rn)))]),
                    Op::Smov | Op::Umov => self.copy(word, &[writes(RD, Reg::zr(u32::from(rd)))]),
                    Op::Dup | Op::DupScalar | Op::InsElement => self.push(word),
                    _ => return None,
                }
            }
            Args::Mem { size, vector: true, rt, addr, .. } => self.vector_load_or_store(insn.op, size, rt, addr, index)?,
            Args::Pair { size, vector: true, rt, rt2, addr, .. } => self.vector_pair(insn.op, size, rt, rt2, addr, index)?,
            Args::Structure { size, q, count, lane, addr, .. } => {
                use Op::*;
                let store = matches!(insn.op, St1 | St2 | St3 | St4);
                (store || matches!(insn.op, Ld1 | Ld2 | Ld3 | Ld4 | Ld1r | Ld2r | Ld3r | Ld4r)).then_some(())?;
                // One element of each register, or all of each.
                let one = lane.is_some() || matches!(insn.op, Ld1r | Ld2r | Ld3r | Ld4r);
                let each = if one {
                    size.bytes()
                } else if q {
                    16
                } else {
                    8
                };
                self.structure(word, store, u32::from(count) * each, addr, index)?;
            }
            Args::Mem { size, sf, vector: false, rt, addr } => self.load_or_store(insn.op, size, sf, rt, addr, index)?,
            Args::Pair { size, vector: false, rt, rt2, addr, .. } => self.pair(insn.op, size, rt, rt2, addr, index)?,
            Args::Exclusive { size, rt, rn, .. } => {
                matches!(insn.op, Op::Ldar | Op::Stlr).then_some(())?;
                self.ordered(insn.op == Op::Ldar, size, rt, Addr::Offset { rn, imm: 0 }, index)?;
            }
            Args::Atomic { size, rs, rt, rn, .. } => {
                use Op::*;
                match insn.op {
                    // Stronger than it asks for.
                    Ldapr => self.ordered(true, size, rt, Addr::Offset { rn, imm: 0 }, index)?,
                    Swp | Ldadd | Ldclr | Ldeor | Ldset | Ldsmax | Ldsmin | Ldumax | Ldumin => {
                        self.atomic(word, false, size, rs, rt, rn, index)?;
                    }
                    Cas => self.atomic(word, true, size, rs, rt, rn, index)?,
                    _ => return None,
                }
            }
            Args::Prefetch { .. } => {}
            Args::SysReg { reg, rt } => self.system_register(insn.op == Op::Mrs, reg, rt, index)?,
            Args::PState { op1, crm, op2 } => {
                // DAIFSet and DAIFClr; at EL0 SCTLR_EL1.UMA decides.
                (self.mode.view != 0 && op1 == 3 && matches!(op2, 6 | 7)).then_some(())?;
                self.push(asm::ldr(T0, SP, area::DAIF));
                self.push(asm::movz(T1, u16::from(crm & 15) << 6, 0));
                self.push(if op2 == 6 { asm::orr(T0, T0, T1) } else { asm::bic(T0, T0, T1) });
                self.push(asm::str(T0, SP, area::DAIF));
                if op2 == 7 {
                    self.pending(index);
                }
            }
            Args::Sys { op1, crn, crm, op2, rt } => {
                self.mode.memory.then_some(())?;
                match (op1, crn, crm, op2) {
                    // DC ZVA; at EL0 SCTLR_EL1.DZE decides.
                    (3, 7, 4, 1) if self.mode.view != 0 || self.mode.el0_zva => self.zero(rt, index),
                    // DC CVAC, CVAU and CIVAC, by address: a fault if a read would, else nothing
                    // but a fence, PAN not counting; at EL0 SCTLR_EL1.UCI decides.
                    (3, 7, 10 | 11 | 14, 1) if self.mode.view != 0 || self.mode.el0_cache => self.clean(rt, index),
                    _ => return None,
                }
            }
            Args::Imm { imm } if insn.op == Op::Svc && self.mode.view == 0 => {
                // The runtime takes the exception, which needs only its immediate.
                self.set_pc(pc);
                self.immediate(T1, u64::from(imm));
                self.push(asm::str(T1, SP, area::DETAIL));
                self.leave(Reason::Svc);
                return Some(Emitted::Ended);
            }
            Args::Imm { imm } => match insn.op {
                Op::Dmb => self.push(asm::dmb(imm)),
                Op::Isb => self.push(asm::ISB),
                // BTI's and the hints that mean nothing without their features.
                Op::Bti | Op::Hint => {}
                _ => return None,
            },
            Args::None => {
                use Op::*;
                // The host would sign or authenticate where the guest, without the feature, does
                // nothing, so none of these is copied.
                matches!(
                    insn.op,
                    Nop | Yield
                        | Sev
                        | Sevl
                        | Csdb
                        | Esb
                        | Xpaclri
                        | Pacia1716
                        | Pacib1716
                        | Autia1716
                        | Autib1716
                        | Paciaz
                        | Paciasp
                        | Pacibz
                        | Pacibsp
                        | Autiaz
                        | Autiasp
                        | Autibz
                        | Autibsp
                )
                .then_some(())?;
            }
            _ => return None,
        }
        Some(Emitted::Next)
    }

    /// Whether the block goes on after a conditional branch by `offset` bytes: it does for one
    /// forward (an error check, a skipped few instructions, a loop's exit).
    fn goes_on(&self, offset: i64) -> bool {
        offset > 4
    }

    fn link_register(&mut self, pc: u64) {
        let x30 = Reg::zr(30);
        let host = Self::destination(x30, T1);
        self.immediate(host, pc.wrapping_add(4));
        self.keep(x30, host);
    }

    /// A conditional branch: `branch` makes it with an offset in words.
    fn either(&mut self, pc: u64, offset: i64, branch: impl Fn(i32) -> u32) {
        let at = self.code.len();
        self.push(0);
        self.go(pc.wrapping_add(4));
        self.code[at] = branch((self.code.len() - at) as i32);
        self.go(pc.wrapping_add_signed(offset));
    }

    /// Adds `imm`, less than 16 MiB either way, to `from` into `rd`.
    fn add_signed(&mut self, rd: u32, from: u32, imm: i64) {
        let size = imm.unsigned_abs();
        let (low, high) = ((size & 0xfff) as u32, ((size >> 12) & 0xfff) as u32);
        let op = if imm < 0 { asm::sub_imm } else { asm::add_imm };
        let mut from = from;
        if high != 0 {
            self.push(op(rd, from, high, true));
            from = rd;
        }
        if low != 0 || high == 0 {
            self.push(op(rd, from, low, false));
        }
    }

    /// Puts the address of an access in `T0`, and returns what is added to the base register
    /// afterwards.
    fn address(&mut self, addr: Addr, index: usize) -> Option<Option<(Reg, i64)>> {
        let pc = self.pc.wrapping_add(4 * index as u64);
        let rn = match addr {
            Addr::Offset { rn, .. } | Addr::Pre { rn, .. } | Addr::Post { rn, .. } | Addr::Index { rn, .. } => Some(rn),
            Addr::Literal { .. } => None,
            Addr::PostReg { .. } => return None,
        };
        if rn == Some(Reg::SP) && self.mode.check_sp {
            let sp = self.value(Reg::SP, T1);
            self.push(asm::and_low(T1, sp, 4));
            self.check(Branch::Cbnz(T1), index, Reason::Interpret);
        }
        Some(match addr {
            Addr::Offset { rn, imm } => {
                let base = self.value(rn, T0);
                self.add_signed(T0, base, imm);
                None
            }
            Addr::Pre { rn, imm } => {
                let base = self.value(rn, T0);
                self.add_signed(T0, base, imm);
                Some((rn, imm))
            }
            Addr::Post { rn, imm } => {
                let base = self.value(rn, T0);
                self.add_signed(T0, base, 0);
                Some((rn, imm))
            }
            Addr::Index { rn, rm, extend, amount, .. } => {
                let base = self.value(rn, T0);
                let offset = self.value(rm, T1);
                self.push(asm::add_extended(T0, base, offset, extend as u32, u32::from(amount)));
                None
            }
            Addr::Literal { offset } => {
                self.immediate(T0, pc.wrapping_add_signed(offset));
                None
            }
            Addr::PostReg { .. } => return None,
        })
    }

    /// Turns the guest address in `T0` into the host's, or leaves: `size` bytes of `view`, in one
    /// page, aligned to `align`.
    fn translate(&mut self, view: u32, write: bool, size: u32, align: u32, index: usize) {
        if align > 1 {
            self.push(asm::and_low(T1, T0, align.trailing_zeros()));
            self.check(Branch::Cbnz(T1), index, Reason::Interpret);
        }
        self.push(asm::ubfx(T1, T0, 12, area::PAGES.trailing_zeros()));
        self.push(asm::add_imm(T1, T1, area::tlb(view, write) >> 4, false));
        self.push(asm::add_extended(T1, SP, T1, 3, 4));
        self.push(asm::ldp(T1, T2, T1, 0));
        // The offset in the page where the entry is the address's page, and more than a page
        // where it isn't; no access that crosses a page's end passes.
        self.push(asm::eor(T1, T1, T0));
        if size > 1 {
            self.push(asm::add_imm(T1, T1, size - 1, false));
        }
        self.push(asm::lsr(T1, T1, 12));
        self.check(Branch::Cbnz(T1), index, Reason::Miss { view, write });
        self.push(asm::add(T0, T0, T2));
    }

    fn write_back(&mut self, writeback: Option<(Reg, i64)>) {
        if let Some((rn, imm)) = writeback {
            let base = self.value(rn, T1);
            let host = Self::destination(rn, T1);
            self.add_signed(host, base, imm);
            self.keep(rn, host);
        }
    }

    fn load_or_store(&mut self, op: Op, size: Size, sf: bool, rt: u8, addr: Addr, index: usize) -> Option<()> {
        use Op::*;
        self.mode.memory.then_some(())?;
        let rt = Reg::zr(u32::from(rt));
        let store = matches!(op, Str | Stur | Sttr | Stlur);
        match op {
            Ldapur => return self.ordered(true, size, rt, addr, index),
            Stlur => return self.ordered(false, size, rt, addr, index),
            Str | Stur | Sttr | Ldr | Ldur | Ldtr | Ldrs | Ldurs | Ldtrs | Ldrsw => {}
            _ => return None,
        }
        let view = if matches!(op, Ldtr | Ldtrs | Sttr) { 0 } else { self.mode.view };
        let opc = match op {
            _ if store => 0,
            Ldrs | Ldurs | Ldtrs | Ldrsw => {
                if sf {
                    2
                } else {
                    3
                }
            }
            _ => 1,
        };
        // Writing back over the loaded register is CONSTRAINED UNPREDICTABLE.
        if let Addr::Pre { rn, .. } | Addr::Post { rn, .. } = addr
            && rn == rt
        {
            return None;
        }
        let writeback = self.address(addr, index)?;
        self.translate(view, store, size.bytes(), 1, index);
        if store {
            let host = self.value(rt, T1);
            self.push(asm::access(size.log2(), opc, host, T0));
        } else {
            let host = Self::destination(rt, T1);
            self.push(asm::access(size.log2(), opc, host, T0));
            self.keep(rt, host);
        }
        self.write_back(writeback);
        Some(())
    }

    /// `LDAR` and `STLR`, which take an aligned address.
    fn ordered(&mut self, load: bool, size: Size, rt: Reg, addr: Addr, index: usize) -> Option<()> {
        self.mode.memory.then_some(())?;
        self.address(addr, index)?;
        self.translate(self.mode.view, !load, size.bytes(), size.bytes(), index);
        if load {
            // A 64-bit load of less clears the rest, as a 32-bit one does.
            let host = Self::destination(rt, T1);
            self.push(asm::ordered(size.log2(), true, host, T0));
            self.keep(rt, host);
        } else {
            let host = self.value(rt, T1);
            self.push(asm::ordered(size.log2(), false, host, T0));
        }
        Some(())
    }

    fn pair(&mut self, op: Op, size: Size, rt: u8, rt2: u8, addr: Addr, index: usize) -> Option<()> {
        use Op::*;
        self.mode.memory.then_some(())?;
        let load = matches!(op, Ldp | Ldnp | Ldpsw);
        (load || matches!(op, Stp | Stnp)).then_some(())?;
        let (rt, rt2) = (Reg::zr(u32::from(rt)), Reg::zr(u32::from(rt2)));
        // Both CONSTRAINED UNPREDICTABLE.
        if load && rt == rt2 {
            return None;
        }
        if let Addr::Pre { rn, .. } | Addr::Post { rn, .. } = addr
            && (rn == rt || rn == rt2)
        {
            return None;
        }
        let (wide, signed) = (size == Size::D, op == Ldpsw);
        let writeback = self.address(addr, index)?;
        self.translate(self.mode.view, !load, 2 * size.bytes(), 1, index);
        if load {
            let (a, b) = (Self::destination(rt, T1), Self::destination(rt2, T2));
            self.push(asm::pair(wide, signed, true, a, b, T0));
            self.keep(rt, a);
            self.keep(rt2, b);
        } else {
            let (a, b) = (self.value(rt, T1), self.value(rt2, T2));
            self.push(asm::pair(wide, false, false, a, b, T0));
        }
        self.write_back(writeback);
        Some(())
    }

    /// An LSE atomic, on the host's own.
    #[allow(clippy::too_many_arguments)]
    fn atomic(&mut self, word: u32, swap: bool, size: Size, rs: Reg, rt: Reg, rn: Reg, index: usize) -> Option<()> {
        self.mode.memory.then_some(())?;
        self.address(Addr::Offset { rn, imm: 0 }, index)?;
        self.translate(self.mode.view, true, size.bytes(), size.bytes(), index);
        // Compare-and-swap reads both and writes `rs`; the others read `rs` and write `rt`.
        let source = self.value(rs, T1);
        let other = if swap { self.value(rt, T2) } else { Self::destination(rt, T2) };
        let word = (word & !((31 << RM) | (31 << RN) | 31)) | (source << RM) | (T0 << RN) | other;
        self.push(word);
        if swap {
            self.keep(rs, source);
        } else {
            self.keep(rt, other);
        }
        Some(())
    }

    fn zero(&mut self, rt: Reg, index: usize) {
        let value = self.value(rt, T0);
        self.push(asm::movz(T1, (ZVA_BYTES - 1) as u16, 0));
        self.push(asm::bic(T0, value, T1));
        self.translate(self.mode.view, true, ZVA_BYTES, 1, index);
        for at in (0..ZVA_BYTES).step_by(16) {
            self.push(asm::stp(ZR, ZR, T0, at as i32));
        }
    }

    /// A cache maintenance instruction by address, which only has to fault as a read of the
    /// address would.
    fn clean(&mut self, rt: Reg, index: usize) {
        let value = self.value(rt, T0);
        if value != T0 {
            self.push(asm::mov(T0, value));
        }
        // PAN doesn't apply to it: at EL1 the view without it.
        let view = if self.mode.view == 0 { 0 } else { 1 };
        self.translate(view, false, 1, 1, index);
        self.push(asm::dmb(0xb));
    }

    /// Leaves after the instruction when an interrupt waits, which it may have unmasked.
    fn pending(&mut self, index: usize) {
        self.push(asm::ldr(T1, SP, area::PENDING));
        self.check(Branch::Tbnz(T1, 0), index, Reason::Next);
    }

    /// Before an instruction that uses the V registers, `FPCR` or `FPSR`: leaves for the
    /// interpreter when `CPACR_EL1.FPEN` traps it, and loads the guest's when the host's registers
    /// don't hold them yet.
    fn floating(&mut self, index: usize) {
        if core::mem::replace(&mut self.loaded, true) {
            return;
        }
        self.push(asm::ldr(T1, SP, area::FP));
        // `FP_LOADED` is the one value with bit 1: over the three instructions after the check.
        self.push(asm::test_branch(true, T1, 1, 4));
        self.check(Branch::Cbz(T1), index, Reason::Interpret);
        self.push(asm::adr(T2, 2));
        let here = self.start + self.code.len() as u32;
        self.push(asm::b(self.load.wrapping_sub(here) as i32));
    }

    /// `LDR` and `STR` of a SIMD&FP register.
    fn vector_load_or_store(&mut self, op: Op, size: Size, rt: u8, addr: Addr, index: usize) -> Option<()> {
        use Op::*;
        self.mode.memory.then_some(())?;
        let store = matches!(op, Str | Stur);
        (store || matches!(op, Ldr | Ldur)).then_some(())?;
        self.floating(index);
        let writeback = self.address(addr, index)?;
        self.translate(self.mode.view, store, size.bytes(), 1, index);
        self.push(asm::access_v(size.log2(), !store, u32::from(rt), T0));
        self.write_back(writeback);
        Some(())
    }

    fn vector_pair(&mut self, op: Op, size: Size, rt: u8, rt2: u8, addr: Addr, index: usize) -> Option<()> {
        use Op::*;
        self.mode.memory.then_some(())?;
        let load = matches!(op, Ldp | Ldnp);
        (load || matches!(op, Stp | Stnp)).then_some(())?;
        // CONSTRAINED UNPREDICTABLE.
        if load && rt == rt2 {
            return None;
        }
        self.floating(index);
        let writeback = self.address(addr, index)?;
        self.translate(self.mode.view, !load, 2 * size.bytes(), 1, index);
        self.push(asm::pair_v(size.log2(), load, u32::from(rt), u32::from(rt2), T0));
        self.write_back(writeback);
        Some(())
    }

    /// `LD1` to `LD4` and `ST1` to `ST4`, of `bytes` in all: the instruction itself from the
    /// address in `T0`, without its post-index, which is made after it.
    fn structure(&mut self, word: u32, store: bool, bytes: u32, addr: Addr, index: usize) -> Option<()> {
        self.mode.memory.then_some(())?;
        let rn = match addr {
            Addr::Offset { rn, .. } | Addr::Post { rn, .. } | Addr::PostReg { rn, .. } => rn,
            _ => return None,
        };
        self.floating(index);
        self.address(Addr::Offset { rn, imm: 0 }, index)?;
        self.translate(self.mode.view, store, bytes, 1, index);
        // Bit 23 says post-index and bits 20 to 16 by what; the base is bits 9 to 5.
        self.push((word & !((1 << 23) | (31 << RM) | (31 << RN))) | (T0 << RN));
        match addr {
            Addr::Post { imm, .. } => self.write_back(Some((rn, imm))),
            Addr::PostReg { rm, .. } => {
                let base = self.value(rn, T1);
                let by = self.value(rm, T2);
                let host = Self::destination(rn, T1);
                self.push(asm::add(host, base, by));
                self.keep(rn, host);
            }
            _ => {}
        }
        Some(())
    }

    /// The system registers kept in the area, and `FPCR` and `FPSR`.
    fn system_register(&mut self, read: bool, number: u16, rt: Reg, index: usize) -> Option<()> {
        let kernel = self.mode.view != 0;
        if number == reg::FPCR || number == reg::FPSR {
            self.floating(index);
            let control = number == reg::FPCR;
            if read {
                let host = Self::destination(rt, T0);
                if host != ZR {
                    // The host may lack a bit of `FPCR` the guest has, so the area's is read.
                    self.push(if control { asm::ldr(host, SP, area::FPCR) } else { asm::mrs_fpsr(host) });
                    self.keep(rt, host);
                }
            } else {
                let value = self.value(rt, T0);
                self.immediate(T1, if control { area::FPCR_WRITABLE } else { area::FPSR_WRITABLE });
                // `and x15, value, x16`.
                self.push(asm::and(T0, value, T1));
                if control {
                    self.push(asm::str(T0, SP, area::FPCR));
                    self.push(asm::msr_fpcr(T0));
                } else {
                    self.push(asm::msr_fpsr(T0));
                }
            }
            return Some(());
        }
        if number == reg::NZCV {
            if read {
                let host = Self::destination(rt, T0);
                self.push(asm::mrs_nzcv(host));
                self.keep(rt, host);
            } else {
                let host = self.value(rt, T0);
                self.push(asm::msr_nzcv(host));
            }
            return Some(());
        }
        if number == reg::CURRENTEL && read && kernel {
            let host = Self::destination(rt, T0);
            self.immediate(host, 1 << 2);
            self.keep(rt, host);
            return Some(());
        }
        let slot = match number {
            reg::TPIDR_EL0 => area::TPIDR_EL0,
            reg::TPIDRRO_EL0 if read || kernel => area::TPIDRRO_EL0,
            reg::TPIDR_EL1 if kernel => area::TPIDR_EL1,
            // Translated EL1 code runs on SP_EL1.
            reg::SP_EL0 if kernel => area::SP_EL0,
            reg::DAIF if kernel => area::DAIF,
            _ => return None,
        };
        if read {
            let host = Self::destination(rt, T0);
            if host != ZR {
                self.push(asm::ldr(host, SP, slot));
                self.keep(rt, host);
            }
        } else {
            let value = self.value(rt, T0);
            if number == reg::DAIF {
                self.push(asm::and_low(T0, value, 10));
                self.push(asm::movz(T1, 0x3f, 0));
                self.push(asm::bic(T0, T0, T1));
                self.push(asm::str(T0, SP, slot));
                self.pending(index);
            } else {
                self.push(asm::str(value, SP, slot));
            }
        }
        Some(())
    }
}
