//! simee's interpreter as an engine: `emu_x86interp::step` on the same image of memory the real CPU gets,
//! through the same page tables, on every host.

use std::panic::{AssertUnwindSafe, catch_unwind};

use emu_x86cpu::{CodeSize, CpuModel, CpuState, Exception, rflags, seg, vector};
use emu_x86dec::{Fault, Insn, Mode, Op, decode};
use emu_x86interp::{By, Env, Flush, Step, step};
use emu_x86run::Vector;
use emu_x86walk::{Access, Memory, Operation, Outcome as Walk, physical, walk};

use crate::case::Case;
use crate::engine::Engine;
use crate::forms::{cpu_model, offered, runs_alone};
use crate::layout::{self, HIGH, PAGE, Ram, STUBS, control};
use crate::monitor::{STUB_LEN, TSS};
use crate::outcome::{End, Outcome, Slot, System, port_value};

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
                Walk::Mapped(page) => (physical(page, from), part),
                Walk::NotCanonical => return Err(Exception::protection(0)),
                Walk::Fault(code) => return Err(Exception::page_fault(code, from)),
                Walk::NoMemory(_) | Walk::Again => unreachable!("one CPU, and tables inside its memory"),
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
        let by = if s.cpl() == 3 { By::User } else { By::Supervisor };
        let len = ((PAGE - at % PAGE) as usize).min(15);
        self.get(s, at, Access { kind: Operation::Fetch, by }, &mut into[..len])?;
        Ok(len)
    }

    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception> {
        self.get(s, at, Access { kind: Operation::Read, by }, into)
    }

    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception> {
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

    fn tsc(&mut self) -> u64 {
        0
    }
    fn set_tsc_offset(&mut self, _: u64) {}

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
            model: cpu_model(physical_bits),
            ports: Vec::new(),
            cr8: 0,
            vector: Vector::new(),
            unsupported: None,
        };
        Interpreter { machine, slot: Slot::new(0) }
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
        self.machine.unsupported = None;
        let end = catch_unwind(AssertUnwindSafe(|| self.machine.execute(&mut s))).unwrap_or_else(|panic| {
            let text = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()));
            End::Unsupported(text.unwrap_or_else(|| "a panic".into()))
        });
        let ports = std::mem::take(&mut self.machine.ports);
        if matches!(end, End::Shutdown | End::Hang | End::Unsupported(_)) {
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
            system: alone.then(|| Box::new(system(&s))),
            fpu: s.fpu,
        }
    }
}

fn system(s: &CpuState) -> System {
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
    }
}

fn vectored(e: Exception) -> End {
    End::Vector { vector: e.vector, code: e.code, address: e.address }
}

impl Machine {
    /// Runs until something ends the case, and leaves `s` as the handler would find it in its frame.
    fn execute(&mut self, s: &mut CpuState) -> End {
        for _ in 0..LIMIT {
            let trap = s.rflags & rflags::TF != 0;
            let insn = match self.next(s) {
                Ok(insn) => insn,
                Err(e) => return vectored(e),
            };
            if insn.op() == Op::Int3 {
                s.rip = insn.next_pc();
                return End::Vector { vector: vector::BP, code: None, address: None };
            }
            let done = step(s, self, &insn);
            if let Some(why) = self.unsupported.take() {
                return End::Unsupported(why);
            }
            match done {
                Err(e) => return vectored(e),
                Ok(Step::Halt) => return End::Halt,
                Ok(Step::Unsupported) => return End::Unsupported("the interpreter doesn't have it".into()),
                Ok(_) => {}
            }
            // `int n` went through the IDT by itself, to one of the monitor's stubs.
            if let Some(vector) = s.rip.checked_sub(STUBS).filter(|at| at / STUB_LEN < 256 && at % STUB_LEN == 0) {
                return self.unwind(s, (vector / STUB_LEN) as u8);
            }
            // A trap after the instruction that began with TF set (SDM 3A 19.3.1.4).
            if trap {
                return vectored(Exception::debug());
            }
        }
        End::Hang
    }

    /// Fetches and decodes the instruction at RIP.
    fn next(&mut self, s: &CpuState) -> Result<Insn, Exception> {
        let mode = match s.code_size() {
            CodeSize::Bits16 => Mode::Bits16,
            CodeSize::Bits32 => Mode::Bits32,
            CodeSize::Bits64 => Mode::Bits64,
        };
        let base = if mode == Mode::Bits64 { 0 } else { s.seg[seg::CS].base };
        let mut bytes = [0; 15];
        let mut len = self.fetch(s, base.wrapping_add(s.rip), &mut bytes)?;
        loop {
            match decode(&offered(), mode, &bytes[..len], s.rip) {
                Ok(insn) => return Ok(insn),
                Err(Fault::NeedMore) => {
                    let mut more = [0; 15];
                    let got = self.fetch(s, base.wrapping_add(s.rip).wrapping_add(len as u64), &mut more)?.min(15 - len);
                    bytes[len..len + got].copy_from_slice(&more[..got]);
                    len += got;
                }
                Err(Fault::TooLong) => return Err(Exception::protection(0)),
                Err(Fault::Undefined | Fault::NotOffered(..)) => return Err(Exception::undefined()),
            }
        }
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
}
