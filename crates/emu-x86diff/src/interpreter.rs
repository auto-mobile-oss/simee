//! simee's interpreter as an engine: `emu_x86interp::step` on the same image of memory the real CPU gets,
//! through the same page tables, on every host.

use std::panic::{AssertUnwindSafe, catch_unwind};

use emu_x86cpu::{Activity, CodeSize, CpuModel, CpuState, Exception, cr0, rflags, seg, vector};
use emu_x86dec::{Insn, Mode, Op, Operand, decode};
use emu_x86interp::{By, Env, Flush, Random, Step, Stop, turn};
use emu_x86run::Vector;
use emu_x86walk::{Access, Memory, Operation, Outcome as Walk, is_canonical, physical, walk};

use crate::accesses::prefixes;
use crate::case::Case;
use crate::engine::Engine;
use crate::forms::{NO_TABLES, OTHER_SLOTS, cpu_model, offered, runs_alone};
use crate::layout::{self, HIGH, PAGE, Ram, STUBS, control};
use crate::monitor::{CURRENT, LEFT, STUB_LEN, TSS};
use crate::outcome::{End, Outcome, Slot, System, port_value, visible};

/// Steps a case may take, iterations of a repeated instruction included.
const LIMIT: usize = 100_000;

pub struct Interpreter {
    machine: Machine,
    slot: Slot,
}

struct Machine {
    memory: Physical,
    model: CpuModel,
    ports: Vec<(u16, Vec<u8>)>,
    cr8: u8,
    /// It answers as AMD's CPUs do where they read an instruction in their own way.
    amd: bool,
    /// The instruction fetched last, as an AMD CPU reads it. Only with `amd`.
    insn: Option<Insn>,
    /// `Err` where the host isn't x86-64 Linux.
    vector: Result<Vector, emu_x86run::Error>,
    /// Why the case can't go on, when that isn't the guest's doing.
    unsupported: Option<String>,
}

struct Physical(Vec<u8>);

impl Memory for Physical {
    fn read(&mut self, at: u64) -> Option<u64> {
        (at.checked_add(8)? <= self.0.len() as u64).then(|| self.0.word(at))
    }

    fn compare_exchange(&mut self, at: u64, old: u64, new: u64) -> bool {
        let same = self.0.word(at) == old;
        if same {
            self.0.set_word(at, new);
        }
        same
    }
}

impl Machine {
    /// The physical pieces of a linear range: every page is checked before any is touched.
    fn pieces(&mut self, s: &CpuState, at: u64, len: usize, access: Access) -> Result<[(u64, usize); 2], Exception> {
        let first = len.min((PAGE - at % PAGE) as usize);
        let mut out = [(0, 0); 2];
        for (n, (from, part)) in [(at, first), (at.wrapping_add(first as u64), len - first)].into_iter().enumerate() {
            if part == 0 {
                continue;
            }
            assert!(part <= PAGE as usize, "an access longer than a page");
            out[n] = match walk(&mut self.memory, &s.paging(&self.model), from, access) {
                // The monitor's view goes on past what this engine has, where the real one has more slots.
                Walk::Mapped(page) if physical(page, from) + part as u64 > self.memory.0.len() as u64 => {
                    // With other tables the same address may be anything.
                    let view = from >= HIGH && physical(page, from) == from - HIGH;
                    self.unsupported = Some(if view { OTHER_SLOTS } else { NO_TABLES }.into());
                    return Err(Exception::protection(0));
                }
                Walk::Mapped(page) => (physical(page, from), part),
                Walk::NotCanonical => return Err(Exception::protection(0)),
                Walk::Fault(code) => return Err(Exception::page_fault(code, from)),
                Walk::NoMemory(_) => {
                    // The case took other tables. It ends here: what is raised is never looked at.
                    self.unsupported = Some(NO_TABLES.into());
                    return Err(Exception::protection(0));
                }
                Walk::Again => unreachable!("there is one CPU"),
            };
        }
        Ok(out)
    }

    fn get(&mut self, s: &CpuState, at: u64, access: Access, into: &mut [u8]) -> Result<(), Exception> {
        let mut done = 0;
        for (from, len) in self.pieces(s, at, into.len(), access)? {
            self.memory.0.read(from, &mut into[done..done + len]);
            done += len;
        }
        Ok(())
    }

    /// Writes a range that a check just allowed.
    fn put(&mut self, pieces: [(u64, usize); 2], from: &[u8]) {
        let mut done = 0;
        for (to, len) in pieces {
            self.memory.0.write(to, &from[done..done + len]);
            done += len;
        }
    }
}

impl Env for Machine {
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception> {
        let by = current(s);
        let len = ((PAGE - at % PAGE) as usize).min(15);
        self.get(s, at, Access { kind: Operation::Fetch, by }, &mut into[..len])?;
        if self.amd {
            self.read_as_amd(s, at, into, len);
        }
        Ok(len)
    }

    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        if by != By::Implicit
            && let Some(slot) = self.whole_slot(false, s, into.len())
        {
            check_slot(s, at, slot)?;
            self.pieces(s, at, slot, Access { kind: Operation::Read, by })?;
        }
        self.get(s, at, Access { kind: Operation::Read, by }, into)
    }

    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        let mut whole = [0; 8];
        let mut from = from;
        if by == current(s)
            && let Some(slot) = self.whole_slot(true, s, from.len())
        {
            check_slot(s, at, slot)?;
            whole[..2].copy_from_slice(from);
            from = &whole[..slot];
        }
        let pieces = self.pieces(s, at, from.len(), Access { kind: Operation::Write, by })?;
        self.put(pieces, from);
        Ok(())
    }

    fn update(
        &mut self,
        s: &CpuState,
        at: u64,
        by: By,
        size: usize,
        _: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception> {
        let pieces = self.pieces(s, at, size, Access { kind: Operation::Write, by })?;
        let mut bytes = [0; 16];
        let mut done = 0;
        for (from, len) in pieces {
            self.memory.0.read(from, &mut bytes[done..done + len]);
            done += len;
        }
        if let Some(new) = f(u128::from_le_bytes(bytes)) {
            self.put(pieces, &new.to_le_bytes()[..size]);
        }
        Ok(())
    }

    fn port_read(&mut self, port: u16, into: &mut [u8]) {
        port_value(port, into);
    }

    fn port_write(&mut self, port: u16, from: &[u8]) {
        self.ports.push((port, from.to_vec()));
    }

    /// There is no local APIC here.
    fn msr_read(&mut self, _: u32) -> Result<u64, Exception> {
        Err(Exception::protection(0))
    }

    fn msr_write(&mut self, _: u32, _: u64) -> Result<(), Exception> {
        Err(Exception::protection(0))
    }

    fn cr8(&mut self) -> u8 {
        self.cr8
    }

    fn set_cr8(&mut self, value: u8) {
        self.cr8 = value;
    }

    /// Nothing is cached.
    fn flush(&mut self, _: &CpuState, _: Flush) {}

    fn set_tsc_offset(&mut self, _: u64) {}

    /// The host's, as in the guest it is compared with.
    fn random(&mut self, from: Random) -> Option<u64> {
        match from {
            Random::Rdrand => emu_x86run::rdrand(),
            Random::Rdseed => emu_x86run::rdseed(),
        }
    }

    fn tsc(&mut self) -> u64 {
        0
    }

    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        self.model.cpuid(leaf, subleaf, 0, 1)
    }

    /// Runs on the host's own CPU, in a crate that may use `unsafe`.
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        match &mut self.vector {
            Ok(vector) => vector.run(s, insn, memory),
            Err(why) => {
                self.unsupported = Some(why.to_string());
                Ok(())
            }
        }
    }
}

/// Who the code running now accesses memory as.
fn current(s: &CpuState) -> By {
    if s.cpl() == 3 { By::User } else { By::Supervisor }
}

/// What the segment, the canonical addresses and the alignment say of a whole slot, of which the interpreter saw 2 bytes.
fn check_slot(s: &CpuState, at: u64, size: usize) -> Result<(), Exception> {
    let more = size as u64 - 1;
    let stack = &s.seg[seg::SS];
    let inside = if s.code_size() == CodeSize::Bits64 {
        [at, at.wrapping_add(more)].iter().all(|&a| is_canonical(a, false))
    } else {
        let from = at.wrapping_sub(stack.base) & 0xffff_ffff;
        let bit = |n: u32| stack.attrs & 1 << n != 0;
        // An expand-down segment is what its limit leaves out.
        if bit(2) {
            from > stack.limit.into() && from + more <= if bit(14) { 0xffff_ffff } else { 0xffff }
        } else {
            from + more <= stack.limit.into()
        }
    };
    if !inside {
        return Err(Exception::stack(0));
    }
    let checked = s.cpl() == 3 && s.cr0 & cr0::AM != 0 && s.rflags & rflags::AC != 0;
    if checked && !at.is_multiple_of(size as u64) { Err(Exception::alignment()) } else { Ok(()) }
}

/// The memory with one slot, and the TSS and the monitor's own words as it leaves them for that slot: a case that loads
/// the monitor's tables runs the monitor.
fn image() -> Vec<u8> {
    let mut memory = vec![0; layout::ram_len(1) as usize];
    layout::build(&mut memory, 1);
    memory.set_word(TSS - HIGH + 0x24, HIGH + layout::slot(0) + control::TOP);
    memory.set_word(CURRENT - HIGH, HIGH + layout::slot(0));
    memory.set_word(LEFT - HIGH, 0);
    memory
}

impl Interpreter {
    /// A CPU with this many physical address bits, which `cpuid` tells.
    pub fn new(physical_bits: u8) -> Interpreter {
        let machine = Machine {
            memory: Physical(image()),
            model: cpu_model(physical_bits),
            ports: Vec::new(),
            cr8: 0,
            amd: false,
            insn: None,
            vector: Vector::new(&offered()),
            unsupported: None,
        };
        Interpreter { machine, slot: Slot::new(0) }
    }

    /// The same model on AMD's CPUs, which do otherwise what `as_amd` and `Machine::advance` say. The guest's CPU is
    /// one of Intel's: this is only for the comparison, so that it needs no excuse there.
    pub fn on_amd(mut self, amd: bool) -> Interpreter {
        self.machine.amd = amd;
        self
    }

    fn one(&mut self, case: &Case) -> Outcome {
        self.run_from(case, |_| {})
    }

    /// Runs the case with something changed that a case doesn't say.
    pub fn run_from(&mut self, case: &Case, change: impl FnOnce(&mut CpuState)) -> Outcome {
        let mut start = case.state(self.slot.at);
        change(&mut start);
        let outcome = self.try_one(case, start);
        if outcome.left_its_slot(self.slot.at) {
            (self.machine.memory.0, self.slot) = (image(), Slot::new(0));
        }
        outcome
    }

    fn try_one(&mut self, case: &Case, mut s: CpuState) -> Outcome {
        self.slot.fill(&mut self.machine.memory.0, case);
        if case.mode == Mode::Bits16 {
            // The monitor's IRET loads only SP, and on AMD's CPUs all the rest stays as the monitor has it.
            s.gpr[4] = s.gpr[4] & 0xffff | if self.machine.amd { layout::FRAME & !0xffff } else { 0 };
        }
        (self.machine.unsupported, self.machine.cr8) = (None, 0);
        let end = catch_unwind(AssertUnwindSafe(|| self.machine.execute(&mut s))).unwrap_or_else(|panic| {
            let text = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()));
            End::Panic(text.unwrap_or_else(|| "with no message".into()))
        });
        let ports = std::mem::take(&mut self.machine.ports);
        if matches!(end, End::Shutdown | End::Hang | End::Unsupported(_) | End::Panic(_)) {
            return Outcome::only(end);
        }
        let alone = matches!(end, End::Halt) || case.instructions().iter().any(runs_alone);
        Outcome {
            end,
            gpr: s.gpr,
            rip: s.rip,
            rflags: s.rflags & rflags::DEFINED,
            selectors: s.seg.map(|s| s.selector),
            fs_base: s.seg[seg::FS].base,
            gs_base: s.seg[seg::GS].base,
            writes: self.slot.writes(&self.machine.memory.0, case),
            ports,
            system: alone.then(|| Box::new(system(&s, self.machine.cr8))),
            fpu: s.fpu,
            emulated: false,
        }
    }
}

fn system(s: &CpuState, cr8: u8) -> System {
    let m = &s.msr;
    System {
        cr0: s.cr0,
        cr3: s.cr3,
        cr4: s.cr4,
        efer: m.efer,
        gdt: s.gdt,
        idt: s.idt,
        ldt: s.ldt,
        tr: s.tr,
        dr: [s.dr[0], s.dr[1], s.dr[2], s.dr[3], s.dr[6], s.dr[7]],
        msrs: [m.star, m.lstar, m.cstar, m.sfmask, m.kernel_gs_base, m.sysenter_cs, m.sysenter_esp, m.sysenter_eip, m.pat],
        cr8: cr8.into(),
        data: [seg::DS, seg::ES, seg::FS, seg::GS].map(|n| visible(s.seg[n])),
    }
}

/// Rewrites an instruction that AMD's CPUs read as another, as an EPYC 9V74 did, to that one for Intel's.
pub fn as_amd(mode: Mode, bytes: &mut [u8]) {
    let (before, rex) = prefixes(mode, bytes);
    let repeat = before.iter().rev().copied().find(|b| matches!(b, 0xf2 | 0xf3));
    let (count, at) = (before.len(), before.len() + usize::from(rex.is_some()));
    match (&bytes[at..], repeat) {
        // PREFETCHW takes memory only, and UD0 and UD1 have no operand: UD2 (0F 0B) ends as they do.
        ([0x0f, 0x0d, 0xc0..=0xff, ..] | [0x0f, 0xff | 0xb9, ..], _) => bytes[at + 1] = 0x0b,
        // The repeat prefix says which value of ZF goes on, not the opcode.
        ([0xe0 | 0xe1, ..], Some(repeat)) => bytes[at] = 0xe0 | repeat & 1,
        // NOP is XCHG with rAX, which REX.B makes another register's, and no PAUSE then.
        ([0x90, ..], Some(_)) if rex.is_some_and(|b| b & 1 != 0) => {
            // DS means nothing in 64-bit mode.
            bytes[..count].iter_mut().filter(|b| matches!(b, 0xf2 | 0xf3)).for_each(|b| *b = 0x3e);
        }
        // REX.W doesn't widen a far pointer: LSS, LFS, LGS, and far calls and jumps through memory.
        ([0x0f, 0xb2 | 0xb4 | 0xb5, ..], _) => narrow(bytes, count, rex),
        ([0xff, modrm, ..], _) if matches!(modrm >> 3 & 7, 3 | 5) && modrm >> 6 != 3 => narrow(bytes, count, rex),
        _ => {}
    }
}

/// Takes REX.W off, and the operand size prefix that it still overrides.
fn narrow(bytes: &mut [u8], at: usize, rex: Option<u8>) {
    if let Some(rex) = rex.filter(|b| b & 8 != 0) {
        bytes[..at].iter_mut().filter(|b| **b == 0x66).for_each(|b| *b = 0x3e);
        bytes[at] = rex & !8;
    }
}

impl Machine {
    /// Runs until something ends the case, and leaves `s` as the handler would find it in its frame. Everything
    /// goes through the image's IDT, as on the real CPU: the frame is part of what is compared.
    fn execute(&mut self, s: &mut CpuState) -> End {
        for _ in 0..LIMIT {
            let done = self.advance(s);
            if let Some(why) = self.unsupported.take() {
                return End::Unsupported(why);
            }
            match done {
                Err(Stop::Shutdown) => return End::Shutdown,
                Err(Stop::Unsupported) => return End::Unsupported("the interpreter doesn't have it".into()),
                Ok(Step::Halt) if s.activity == Activity::Halted => return End::Halt,
                Ok(_) => {}
            }
            // One of the monitor's stubs.
            if let Some(at) = s.rip.checked_sub(STUBS).filter(|at| at / STUB_LEN < 256 && at % STUB_LEN == 0) {
                return self.unwind(s, (at / STUB_LEN) as u8);
            }
        }
        End::Hang
    }

    /// One instruction, or one iteration of it.
    fn advance(&mut self, s: &mut CpuState) -> Result<Step, Stop> {
        if !self.amd {
            return turn(s, self, &offered());
        }
        const REGISTERS: [usize; 3] = [1, 6, 7];
        let (before, wide) = (REGISTERS.map(|n| s.gpr[n]), s.code_size() == CodeSize::Bits64);
        self.insn = None;
        let done = turn(s, self, &offered());
        // A repeated string instruction with 32-bit addresses writes RCX, RSI and RDI as 32-bit registers. On an EPYC
        // 9V74 not when it did nothing: a count of 0, or a fault in its first iteration.
        let repeats = |i: &Insn| (i.rep() || i.repne()) && i.mem().is_some_and(|m| m.addr_size == 4);
        if wide && self.insn.as_ref().is_some_and(repeats) && s.gpr[1] as u32 == before[0] as u32 {
            REGISTERS.iter().zip(before).for_each(|(&n, value)| s.gpr[n] = value);
        }
        done
    }

    /// The bytes at RIP as an AMD CPU reads them, from `at` on, of which there are `len`; and what instruction they are.
    fn read_as_amd(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15], len: usize) {
        let mode = match s.code_size() {
            CodeSize::Bits16 => Mode::Bits16,
            CodeSize::Bits32 => Mode::Bits32,
            CodeSize::Bits64 => Mode::Bits64,
        };
        let start = if mode == Mode::Bits64 { s.rip } else { s.seg[seg::CS].base.wrapping_add(s.rip) & 0xffff_ffff };
        let done = at.wrapping_sub(start) as usize;
        let mut whole = [0; 30];
        let access = Access { kind: Operation::Fetch, by: current(s) };
        // The part of an earlier page was read before.
        if done >= 15 || done != 0 && self.get(s, start, access, &mut whole[..done]).is_err() {
            return;
        }
        whole[done..done + len].copy_from_slice(&into[..len]);
        let mut have = (done + len).min(15);
        // What this part means may depend on the next page, if there is one.
        if have < 15 && self.get(s, at.wrapping_add(len as u64), access, &mut whole[have..15]).is_ok() {
            have = 15;
        }
        as_amd(mode, &mut whole[..have]);
        into[..len].copy_from_slice(&whole[done..done + len]);
        self.insn = decode(&offered(), mode, &whole[..have], s.rip).ok();
    }

    /// How many bytes an AMD CPU moves where one of Intel's moves the 2 of a segment register on the stack, in a push, a
    /// pop or a far return: all that RSP moves by.
    fn whole_slot(&self, push: bool, s: &CpuState, size: usize) -> Option<usize> {
        let insn = self.insn.as_ref().filter(|_| self.amd && size == 2)?;
        let segment = matches!(insn.operand(0), Some(Operand::Reg(r)) if r.is_segment_register());
        let far = matches!(insn.op(), Op::Retf | Op::Iret | Op::Iretd | Op::Iretq);
        let (mode, sizes) = match s.code_size() {
            CodeSize::Bits64 => (Mode::Bits64, [if far { 4 } else { 8 }, 2]),
            CodeSize::Bits32 => (Mode::Bits32, [4, 2]),
            CodeSize::Bits16 => (Mode::Bits16, [2, 4]),
        };
        let (legacy, rex) = prefixes(mode, insn.bytes());
        let slot = if rex.is_some_and(|b| b & 8 != 0) { 8 } else { sizes[usize::from(legacy.contains(&0x66))] };
        let op = if push { Op::Push } else { Op::Pop };
        (segment && insn.op() == op || far && !push).then_some(slot)
    }

    /// Takes the frame of a delivery off IST1's stack, back into `s`.
    fn unwind(&mut self, s: &mut CpuState, vector: u8) -> End {
        let top = layout::slot(0) + control::TOP;
        let word = |n: u64| self.memory.0.word(top - 8 * n);
        let has_code = s.gpr[4] == HIGH + top - 48;
        let (rip, flags, rsp) = (word(5), word(3), word(2));
        (s.seg[seg::CS].selector, s.seg[seg::SS].selector) = (word(4) as u16, word(1) as u16);
        (s.rip, s.rflags, s.gpr[4]) = (rip, flags, rsp);
        End::Vector { vector, code: has_code.then(|| word(6) as u32), address: (vector == vector::PF).then_some(s.cr2) }
    }
}

impl Engine for Interpreter {
    fn name(&self) -> String {
        "the interpreter".into()
    }

    fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
        cases.iter().map(|case| self.one(case)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What needs no instruction: the fill, a fetch that faults, and bytes that are no instruction.
    #[test]
    fn cases_end_where_there_is_nothing_to_run() {
        let mut engine = Interpreter::new(40);
        let mut end = |case: &str| {
            let o = engine.run_one(&case.parse().expect("a case"));
            (o.end, o.rip)
        };
        let vector = |vector, code, address| End::Vector { vector, code, address };
        assert_eq!(end("64 user code="), (vector(3, None, None), 0x1401));
        assert_eq!(end("64 user at=3000 code="), (vector(14, Some(0x14), Some(0x3000)), 0x3000));
        assert_eq!(end("64 kernel at=4000 code="), (vector(14, Some(0x11), Some(0x4000)), 0x4000));
        assert_eq!(end("64 user code=06"), (vector(6, None, None), 0x1400));
        // `add eax, imm32` with its last byte on a page that isn't there.
        assert_eq!(end("64 user at=2ffc code=05010203"), (vector(14, Some(0x14), Some(0x3000)), 0x2ffc));
        assert_eq!(end("64 user at=8000000000000000 code="), (vector(13, Some(0), None), 1 << 63));
        // mov cr3, rcx: the table of the monitor's pages as the root, by which it runs the monitor from address 1FFAH.
        // That stops at the first use of the slot's linear address, on a Xeon 6975P-C too.
        assert_eq!(end("64 kernel at=1ff6 code=f20f22d9 rcx=5000").0, End::Shutdown);
    }

    /// The monitor's view maps a gigabyte, of which this engine has one slot.
    #[test]
    fn a_later_slots_memory_has_no_answer() {
        let mut engine = Interpreter::new(40);
        let mut end = |case: &str| engine.run_one(&case.parse().expect("a case")).end;
        let other = End::Unsupported(OTHER_SLOTS.into());
        // str [rax+rdi*8], as `x86 diff` 299 came to it through an imul: slot 1's second data page
        assert_eq!(end("64 kernel code=0f000cf8 rax=ffff8ffffffffff2 rdi=507f"), other);
        // mov eax, [rax]: the first byte after slot 0, the last ones in it, and a user's
        assert_eq!(end("64 kernel code=8b00 rax=ffff900000020000"), other);
        assert_eq!(end("64 kernel code=8b00 rax=ffff90000001fffc"), End::Vector { vector: 3, code: None, address: None });
        let refused = End::Vector { vector: 14, code: Some(5), address: Some(0xffff_9000_0002_0000) };
        assert_eq!(end("64 user code=8b00 rax=ffff900000020000"), refused);
    }

    /// Each as an EPYC 9V74 and a Xeon 6975P-C ended it.
    #[test]
    fn amds_reading_of_an_instruction_is_its_own() {
        let mut intel = Interpreter::new(40);
        let mut amd = Interpreter::new(40).on_amd(true);
        let mut both = |case: &str| {
            let case = case.parse().expect("a case");
            (amd.run_one(&case), intel.run_one(&case))
        };
        // xchg r8, rax with F3; nop with REX.B and another opcode
        let (a, i) = both("64 user code=f34190 rax=1 r8=2");
        assert_eq!(((a.gpr[0], a.gpr[8]), (i.gpr[0], i.gpr[8])), ((2, 1), (1, 2)));
        // loope and loopne with each prefix, ZF clear, then set; the last prefix counts.
        for (code, taken) in [("f2e1", (true, false)), ("f3e0", (false, true)), ("f2e0", (true, true)), ("f3f2e1", (true, false))] {
            let (a, i) = both(&format!("64 user code={code}10 rcx=2 flags=202"));
            assert_eq!((a.rip > 0x1410, i.rip > 0x1410), taken, "{code}");
            let (a, i) = both(&format!("64 user code={code}10 rcx=2 flags=242"));
            assert_eq!((a.rip < 0x1410, i.rip < 0x1410), taken, "{code}");
        }
        // prefetchw with a register; ud0 and ud1 whose ModRM byte is on a page that isn't there
        let ud = End::Vector { vector: vector::UD, code: None, address: None };
        let fetch = End::Vector { vector: vector::PF, code: Some(0x14), address: Some(0x3000) };
        assert_eq!(both("64 user code=0f0dc1").0.end, ud);
        for code in ["0fff", "0fb9"] {
            let (a, i) = both(&format!("64 user at=2ffe code={code}"));
            assert_eq!((a.end, i.end), (ud.clone(), fetch.clone()), "{code}");
        }
        // rep stosb with a 32-bit address: 0 times, twice, and with a fault in the first iteration.
        let registers = |(a, i): (Outcome, Outcome)| ((a.gpr[1], a.gpr[7]), (i.gpr[1], i.gpr[7]));
        let upper = 0xff << 32;
        let run = |rcx: u64, rdi: u64| format!("64 user code=67f3aa rcx={:x} rdi={:x}", upper | rcx, upper | rdi);
        assert_eq!(registers(both(&run(0, 0x4000))), ((upper, upper | 0x4000), (0, 0x4000)));
        assert_eq!(registers(both(&run(2, 0x4000))), ((0, 0x4002), (0, 0x4002)));
        assert_eq!(registers(both(&run(2, 0x3000))), ((upper | 2, upper | 0x3000), (2, 0x3000)));
        assert_eq!(registers(both(&run(2, 0x5fff))), ((1, 0x6000), (1, 0x6000)));
    }

    /// Each as EPYC 9V74 and 9V45 ended it.
    #[test]
    fn amds_segment_registers_take_whole_slots_of_the_stack() {
        let mut intel = Interpreter::new(40);
        let mut amd = Interpreter::new(40).on_amd(true);
        let mut both = |case: &str| {
            let case = case.parse().expect("a case");
            (amd.run_one(&case).end, intel.run_one(&case).end)
        };
        let fault = |vector| End::Vector { vector, code: Some(0), address: None };
        let page = |code, address| End::Vector { vector: 14, code: Some(code), address: Some(address) };
        let ran = End::Vector { vector: 3, code: None, address: None };
        // push es on a slot around 4 GiB, and with SP around 64 KiB; pop fs at the end of the canonical addresses
        assert_eq!(both("32 user code=06 rsp=1").0, fault(vector::SS));
        assert_eq!(both("16 user code=6606 rsp=1").0, fault(vector::SS));
        // pop ss with an expand-down segment, then push es in it
        assert_eq!(both("32 user code=1706 rsp=50e0 mem=50e0:7300000000000000").0, ran);
        assert_eq!(both("64 user code=0fa1 rsp=7ffffffffffa").0, fault(vector::SS));
        // pop es, pop gs and retf, misaligned for 4 or 8 bytes and not for 2, with AC
        assert_eq!(both("32 user code=07 rsp=4716 flags=40202"), (fault(vector::AC), ran.clone()));
        assert_eq!(both("64 user code=0fa9 rsp=41c2 flags=40202"), (fault(vector::AC), ran.clone()));
        // pop gs with 66 and REX.W, whose slot goes on to a page that isn't there; the same with the CS of a retf
        assert_eq!(both("64 kernel code=66480fa9 rsp=fffe").0, page(0, 0x10000));
        assert_eq!(both("32 kernel code=cb rsp=fffa").0, page(0, 0x10000));
    }

    #[test]
    fn amds_far_pointers_are_never_wide() {
        let mut intel = Interpreter::new(40);
        let mut amd = Interpreter::new(40).on_amd(true);
        let mut both = |case: &str| {
            let case = case.parse().expect("a case");
            (amd.run_one(&case).gpr[1], intel.run_one(&case).gpr[1])
        };
        // lfs rcx, [r9] with 66 and REX.W; the same over two pages, and with no REX.W
        let pointer = "rcx=ff0000 r9=5000 mem=5000:31000000000001000000";
        assert_eq!(both(&format!("64 user code=66490fb409 {pointer}")), (0x31, 1 << 48 | 0x31));
        assert_eq!(both(&format!("64 user at=1ffd code=66490fb409 {pointer}")), (0x31, 1 << 48 | 0x31));
        assert_eq!(both(&format!("64 user code=66410fb409 {pointer}")), (0xff_0031, 0xff_0031));
    }

    #[test]
    fn a_16_bit_stack_leaves_the_monitors_upper_half() {
        let rsp = |amd: bool| Interpreter::new(40).on_amd(amd).run_one(&"16 user code=90 rsp=54800".parse().expect("a case")).gpr[4];
        assert_eq!((rsp(false), rsp(true)), (0x4800, 0xffff_8080_0000_4800));
    }

    #[test]
    fn a_register_of_the_machine_is_as_new_for_the_next_case() {
        let mut engine = Interpreter::new(40);
        engine.machine.cr8 = 5;
        engine.run_one(&"64 kernel code=90".parse().expect("a case"));
        assert_eq!(engine.machine.cr8, 0);
    }
}
