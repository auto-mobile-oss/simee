//! simee's interpreter as an engine: `emu_x86interp::step` on the same image of memory the real CPU gets,
//! through the same page tables, on every host.

use std::panic::{AssertUnwindSafe, catch_unwind};

use emu_x86cpu::{Activity, CodeSize, CpuModel, CpuState, Exception, rflags, seg, vector};
use emu_x86dec::{Insn, Mode, Model, Op, Operand, decode};
use emu_x86interp::{By, Env, Flush, Step, Stop, turn};
use emu_x86walk::{Access, Memory, Operation, Outcome as Walk, physical, walk};

use crate::accesses::prefixes;
use crate::case::Case;
use crate::engine::Engine;
use crate::forms::{NEEDS_A_HOST, NO_TABLES, runs_alone};
use crate::layout::{self, HIGH, PAGE, Ram, STUBS, control};
use crate::monitor::{STUB_LEN, TSS};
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
            && let Some(slot) = self.whole_slot(Op::Pop, s, into.len())
        {
            self.pieces(s, at, slot, Access { kind: Operation::Read, by })?;
        }
        self.get(s, at, Access { kind: Operation::Read, by }, into)
    }

    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
        let mut whole = [0; 8];
        let mut from = from;
        if by == current(s)
            && let Some(slot) = self.whole_slot(Op::Push, s, from.len())
        {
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

    fn tsc(&mut self) -> u64 {
        0
    }

    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4] {
        self.model.cpuid(leaf, subleaf, 0, 1)
    }

    /// Runs on the host's own CPU, in a crate that may use `unsafe`: not here.
    fn vector(&mut self, _: &mut CpuState, insn: &Insn, _: Option<&mut [u8]>) -> Result<(), Exception> {
        self.unsupported = Some(format!("{:?}{NEEDS_A_HOST}", insn.form()));
        Ok(())
    }
}

/// Who the code running now accesses memory as.
fn current(s: &CpuState) -> By {
    if s.cpl() == 3 { By::User } else { By::Supervisor }
}

/// The memory with one slot, and the TSS as the monitor leaves it for that slot.
fn image() -> Vec<u8> {
    let mut memory = vec![0; layout::ram_len(1) as usize];
    layout::build(&mut memory, 1);
    memory.set_word(TSS - HIGH + 0x24, HIGH + layout::slot(0) + control::TOP);
    memory
}

impl Interpreter {
    /// A CPU with this many physical address bits, which `cpuid` tells.
    pub fn new(physical_bits: u8) -> Interpreter {
        let machine = Machine {
            memory: Physical(image()),
            model: CpuModel::android(physical_bits, None),
            ports: Vec::new(),
            cr8: 0,
            amd: false,
            insn: None,
            unsupported: None,
        };
        Interpreter { machine, slot: Slot::new(0) }
    }

    /// The same model on AMD's CPUs, which do otherwise what [`as_amd`] and [`Machine::advance`] say. The guest's CPU is
    /// one of Intel's: this is only for the comparison, so that it needs no excuse there.
    pub fn on_amd(mut self, amd: bool) -> Interpreter {
        self.machine.amd = amd;
        self
    }

    fn one(&mut self, case: &Case) -> Outcome {
        let outcome = self.try_one(case);
        if outcome.left_its_slot(self.slot.at) {
            (self.machine.memory.0, self.slot) = (image(), Slot::new(0));
        }
        outcome
    }

    fn try_one(&mut self, case: &Case) -> Outcome {
        self.slot.fill(&mut self.machine.memory.0, case);
        let mut s = case.state(self.slot.at);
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
fn as_amd(mode: Mode, bytes: &mut [u8]) {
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

/// Takes REX.W off.
fn narrow(bytes: &mut [u8], at: usize, rex: Option<u8>) {
    if let Some(rex) = rex {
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
            return turn(s, self, &Model::ANDROID);
        }
        const REGISTERS: [usize; 3] = [1, 6, 7];
        let (before, wide) = (REGISTERS.map(|n| s.gpr[n]), s.code_size() == CodeSize::Bits64);
        self.insn = None;
        let done = turn(s, self, &Model::ANDROID);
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
        let have = (done + len).min(15);
        as_amd(mode, &mut whole[..have]);
        into[..len].copy_from_slice(&whole[done..done + len]);
        self.insn = decode(&Model::ANDROID, mode, &whole[..have], s.rip).ok();
    }

    /// How many bytes an AMD CPU moves where one of Intel's moves the 2 of a segment register that `op` has on the stack:
    /// all that RSP moves by.
    fn whole_slot(&self, op: Op, s: &CpuState, size: usize) -> Option<usize> {
        let insn = self.insn.as_ref().filter(|i| self.amd && size == 2 && i.op() == op)?;
        let segment = matches!(insn.operand(0), Some(Operand::Reg(r)) if r.is_segment_register());
        let (mode, sizes) = match s.code_size() {
            CodeSize::Bits64 => (Mode::Bits64, [8, 2]),
            CodeSize::Bits32 => (Mode::Bits32, [4, 2]),
            CodeSize::Bits16 => (Mode::Bits16, [2, 4]),
        };
        let slot = sizes[usize::from(prefixes(mode, insn.bytes()).0.contains(&0x66))];
        segment.then_some(slot)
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

    #[test]
    fn a_register_of_the_machine_is_as_new_for_the_next_case() {
        let mut engine = Interpreter::new(40);
        engine.machine.cr8 = 5;
        engine.run_one(&"64 kernel code=90".parse().expect("a case"));
        assert_eq!(engine.machine.cr8, 0);
    }
}
