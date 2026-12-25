//! The rules of [`crate::leeway`] for system and segment instructions: what KVM answers in the CPU's place, what the
//! monitor can't show, and where AMD's CPUs differ from the model. Each names the instruction and the bytes or registers
//! that make the difference; one that holds for any CPU was still seen on one.

use emu_x86cpu::vector::{AC, DB, GP, PF, SS, UD};
use emu_x86cpu::{cr0, cr4, rflags};
use emu_x86dec::{Insn, Mode, Op, Operand, Reg};

use crate::accesses::{self, Access, accesses, prefixes};
use crate::case::Case;
use crate::compare::{Difference, changed};
use crate::forms::is_far;
use crate::layout::RSP0;
use crate::outcome::{End, Outcome};

/// CR0 needs both for the monitor's addresses to mean what they did.
const PAGING: u64 = cr0::PG | cr0::PE;
/// The bits of DR6 that say which breakpoint was met.
const HITS: u64 = 0xf;

/// Two outcomes of a case that differ. `real` is the CPU's.
struct Seen<'a> {
    case: &'a Case,
    insns: Vec<Insn>,
    real: &'a Outcome,
    ours: &'a Outcome,
    differences: &'a [Difference],
}

fn vector(o: &Outcome) -> Option<u8> {
    if let End::Vector { vector, .. } = o.end { Some(vector) } else { None }
}

/// #GP(0), as for a value that a register can't have.
fn refused(o: &Outcome) -> bool {
    matches!(o.end, End::Vector { vector: GP, code: Some(0), .. })
}

/// An address that only a CPU with 5-level paging takes for canonical. The CPU model isn't one. A CPU that is asks 57 bits of
/// a table's base and of an MSR whatever CR4 says (SDM 1 3.3.7.1).
fn is_wide(at: u64) -> bool {
    !emu_x86walk::is_canonical(at, false) && emu_x86walk::is_canonical(at, true)
}

fn register(insn: &Insn, n: u32) -> Option<Reg> {
    if let Some(Operand::Reg(r)) = insn.operand(n) { Some(r) } else { None }
}

fn loads(insn: &Insn, to: Reg) -> bool {
    insn.op() == Op::Mov && register(insn, 0) == Some(to)
}

fn repeats(insn: &Insn) -> bool {
    insn.rep() || insn.repne()
}

/// EDX:EAX.
fn written(o: &Outcome) -> u64 {
    o.gpr[2] << 32 | o.gpr[0] & 0xffff_ffff
}

impl Seen<'_> {
    /// The instruction `o` stopped at, whose registers are as before it.
    fn at(&self, o: &Outcome) -> Option<&Insn> {
        self.insns.iter().find(|i| i.pc() == o.rip)
    }

    /// The one it stopped after.
    fn after(&self, o: &Outcome) -> Option<&Insn> {
        self.insns.iter().find(|i| i.next_pc() == o.rip)
    }

    fn only(&self, what: &str) -> bool {
        !self.differences.is_empty() && self.differences.iter().all(|d| d.what == what)
    }

    /// Whether a debug register was loaded before `o`'s end with a breakpoint that DR6 says was met.
    fn met_a_breakpoint(&self, o: &Outcome) -> bool {
        vector(o) == Some(DB) && o.system.as_ref().is_some_and(|s| s.dr[4] & HITS != 0)
    }

    /// `size` bytes at `offset` in the memory operand of `insn`, as `o` left the registers.
    fn operand(&self, insn: &Insn, o: &Outcome, offset: u64, size: u64) -> Option<u64> {
        let first = accesses(self.case, insn, o).into_iter().find(|a| a.seg != Reg::SS || insn.mem().is_some())?;
        accesses::value(self.case, o, &Access { offset: first.offset.wrapping_add(offset), size, ..first })
    }

    /// The selector `insn` would load into a segment register, with the registers as `o` has them.
    fn selector(&self, insn: &Insn, o: &Outcome) -> Option<u16> {
        let from = match (insn.op(), insn.operand(1)) {
            (Op::Pop, _) => accesses::value(self.case, o, accesses(self.case, insn, o).first()?),
            (Op::Lss, Some(Operand::Mem(m))) => self.operand(insn, o, u64::from(m.size) - 2, 2),
            (_, Some(Operand::Reg(r))) => Some(o.gpr[r.full_register().number()]),
            (_, Some(Operand::Mem(_))) => self.operand(insn, o, 0, 2),
            _ => None,
        };
        from.map(|n| n as u16)
    }

    fn known(&self) -> Option<&'static str> {
        let (real, ours) = (self.real, self.ours);
        self.of_the_monitor()
            .or_else(|| self.without_a_step())
            .or_else(|| self.at(ours).filter(|_| refused(ours) && real.end != ours.end).and_then(|i| self.taken_by_the_cpu(i)))
            .or_else(|| self.of_breakpoints())
            .or_else(|| {
                let insn = self.at(real)?;
                let both = real.rip == ours.rip;
                if both && insn.op() == Op::Wrmsr && refused(real) && self.only("flags") && real.rflags ^ ours.rflags == rflags::RF {
                    return Some("KVM raises an MSR's #GP itself, sometimes without RF");
                }
                let pushes = || accesses(self.case, insn, real).into_iter().filter(|a| a.write);
                if both && insn.op() == Op::Call && is_far(insn) && vector(ours) == Some(GP) {
                    let stack = pushes().any(|a| a.faults(self.case, real).contains(&real.end));
                    return stack.then_some("whether a bad stack or a bad target of a far call comes first");
                }
                None
            })
            .or_else(|| self.of_a_loaded_ac())
            .or_else(|| self.of_upper_halves())
    }

    /// What the monitor can't show, with the control registers or the memory that the case leaves it.
    fn of_the_monitor(&self) -> Option<&'static str> {
        let (real, ours) = (self.real, self.ours);
        // FXSAVE and RDFSBASE in the handler fault for ever.
        let stuck =
            |cr0: u64, cr4: u64| cr0 & (cr0::EM | cr0::TS) != 0 || cr4 & (cr4::FSGSBASE | cr4::OSFXSR) != cr4::FSGSBASE | cr4::OSFXSR;
        if real.end == End::Hang && ours.system.as_ref().is_some_and(|s| stuck(s.cr0, s.cr4)) {
            return Some("the monitor can't save the registers with this CR0 or CR4");
        }
        let given = |i: &Insn| register(i, 1).map_or(PAGING, |r| self.case.gpr[r.full_register().number()]);
        let unpaged = self.insns.iter().any(|i| loads(i, Reg::CR0) && given(i) & PAGING != PAGING);
        if unpaged && real.end != ours.end && [real, ours].iter().any(|o| o.end == End::Shutdown) {
            return Some("without paging or protection there is no monitor at the addresses it has");
        }
        // The CPU leaves CR2 alone for an `int 14`, and it is an earlier case's.
        let int = |o: &Outcome| vector(o) == Some(PF) && self.after(o).is_some_and(|i| i.op() == Op::Int);
        (int(real) && int(ours) && real.rip == ours.rip && self.only("end")).then_some("CR2 after an int 14 is what an earlier case left")
    }

    /// Instructions KVM runs, or passes over, without the trap that follows them.
    fn without_a_step(&self) -> Option<&'static str> {
        let (real, ours) = (self.real, self.ours);
        let insn = self.after(ours).filter(|_| vector(ours) == Some(DB))?;
        if insn.op() == Op::Hlt && real.end == End::Halt && real.rip == ours.rip {
            return Some("KVM stops at HLT before its single step");
        }
        // It ended one instruction later: by that one's own trap, or at the fill.
        let later = (1..=15).contains(&real.rip.wrapping_sub(ours.rip)) && matches!(vector(real), Some(DB | 3));
        let port = matches!(insn.op(), Op::In | Op::Out);
        if later && port && self.met_a_breakpoint(ours) {
            return Some("KVM does ports in software, without their breakpoints");
        }
        let exits = port || matches!(insn.op(), Op::Wbinvd | Op::Rdmsr | Op::Wrmsr);
        (later && exits && self.case.rflags & rflags::TF != 0).then_some("KVM does it in software, without the single step")
    }

    /// Values that `insn` refuses here and the CPU, or KVM for it, takes.
    fn taken_by_the_cpu(&self, insn: &Insn) -> Option<&'static str> {
        let ours = self.ours;
        if refused(self.real) && self.real.rip == ours.rip {
            return None;
        }
        let msr = ours.gpr[1] as u32;
        let value = written(ours);
        let given = register(insn, 1).map_or(0, |r| ours.gpr[r.full_register().number()]);
        match insn.op() {
            Op::Lgdt | Op::Lidt if self.operand(insn, ours, 2, 8).is_some_and(is_wide) => {
                Some("a table's base that is canonical with 57 bits")
            }
            Op::Invpcid if self.operand(insn, ours, 8, 8).is_some_and(is_wide) => {
                Some("an address for INVPCID that is canonical with 57 bits")
            }
            Op::Rdmsr | Op::Wrmsr if msr < 2 => Some("KVM answers for the P5's MSRs 0 and 1"),
            // LSTAR, CSTAR, the bases of FS, GS and SWAPGS, and SYSENTER's two.
            Op::Wrmsr if matches!(msr, 0xc000_0082 | 0xc000_0083 | 0xc000_0100..=0xc000_0102 | 0x175 | 0x176) && is_wide(value) => {
                Some("an address in an MSR that is canonical with 57 bits")
            }
            Op::Wrmsr if msr == 0xc000_0084 && value >> 32 != 0 => Some("KVM takes any FMASK"),
            Op::Wrmsr if msr == 0xc000_0081 && value as u32 != 0 => {
                Some("the low half of STAR, which is reserved: a Xeon 6975P-C takes it, 8370C and 8573C don't")
            }
            Op::Mov if loads(insn, Reg::CR8) && given >> 4 != 0 => Some("KVM's shadow of CR8 has no reserved bits"),
            Op::Mov if loads(insn, Reg::CR4) => {
                // VME and PVI, MCE, UMIP, LA57, SMXE, PKE, CET, PKS, UINTR and LASS.
                const MORE: u64 = 0b11 | 1 << 6 | 1 << 11 | 1 << 12 | 1 << 14 | 1 << 22 | 1 << 23 | 1 << 24 | 1 << 25 | 1 << 27;
                (given & MORE != 0).then_some("a bit of CR4 for something the CPU has and the model doesn't")
            }
            _ => None,
        }
    }

    fn of_breakpoints(&self) -> Option<&'static str> {
        let (real, ours) = (self.real, self.ours);
        let there = self.at(ours).or_else(|| self.after(ours));
        let string = there.is_some_and(repeats);
        if string && self.met_a_breakpoint(real) && self.met_a_breakpoint(ours) {
            return Some("a data breakpoint in a repeat comes after a group of iterations");
        }
        let (Some(a), Some(b)) = (&real.system, &ours.system) else { return None };
        let held = |i: &[Insn]| matches!(i[0].op(), Op::Mov | Op::Pop) && register(&i[0], 0) == Some(Reg::SS) && i[1].op() == Op::Syscall;
        let same = {
            let mut s = a.clone();
            s.dr[4] = s.dr[4] & !HITS | b.dr[4] & HITS;
            s == *b
        };
        (self.insns.windows(2).any(held) && self.only("system registers") && same)
            .then_some("which breakpoints DR6 has after mov ss, syscall")
    }

    /// An IRET that loads RFLAGS.AC from a misaligned frame, from CPL 3 to CPL 3. The manual doesn't say whether the new
    /// AC holds for the rest of the frame. On a Xeon 8370C, 8573C and 6973P-C it does, and a 6975P-C never gets past it.
    fn of_a_loaded_ac(&self) -> Option<&'static str> {
        let begins = Outcome { gpr: self.case.gpr, ..self.ours.clone() };
        let (insn, at) = match self.real.end {
            End::Hang => (self.insns.first()?, &begins),
            End::Vector { vector: AC, .. } => (self.at(self.real)?, self.real),
            _ => return None,
        };
        if self.case.kernel || !matches!(insn.op(), Op::Iret | Op::Iretd | Op::Iretq) {
            return None;
        }
        let (frame, _) = self.frame(insn, at);
        let flags = accesses::value(self.case, at, &frame[2])?;
        let misaligned = !accesses::linear(self.case, at, &frame[2]).is_multiple_of(frame[2].size);
        (misaligned && frame[2].size > 2 && flags & rflags::AC != 0).then_some("whether the AC that an IRET loads holds for its own frame")
    }

    /// Bits 63:32 of a register are undefined after a change of mode (SDM 1 3.4.1.1).
    fn of_upper_halves(&self) -> Option<&'static str> {
        let (case, real, ours) = (self.case, self.real, self.ours);
        let long = |cs: u16| matches!(cs & !3, 0 | 0x08 | 0x30 | 0x90 | 0x0c);
        if case.mode == Mode::Bits64 && !long(real.selectors[1]) && self.only("rsp") && real.gpr[4] as u32 == ours.gpr[4] as u32 {
            return Some("RSP's upper half after a change to 32-bit code");
        }
        // A call gate to CPL 0 pushes SS, then RSP.
        let upper = RSP0 - 12..RSP0 - 8;
        let far = self.insns.iter().any(|i| i.op() == Op::Call && is_far(i));
        let frame =
            case.mode != Mode::Bits64 && far && self.only("memory") && changed(case, real, ours).iter().all(|at| upper.contains(at));
        frame.then_some("RSP's upper half in a call gate's frame from 32-bit code")
    }

    /// What an AMD CPU does that the model, an Intel one, doesn't. What it reads of an instruction, a push or a pop
    /// [`crate::interpreter::Interpreter::on_amd`] knows.
    fn on_amd(&self) -> Option<&'static str> {
        let (case, real, ours) = (self.case, self.real, self.ours);
        let (a, b) = (vector(real), vector(ours));
        if (a, b) == (Some(DB), Some(DB)) {
            let string = self.at(real).is_some_and(repeats) && real.rip == ours.rip;
            if string && self.only("flags") && real.rflags ^ ours.rflags == rflags::RF {
                return Some("RF in the frame of a trap halfway through a string instruction");
            }
            let stack = |i: &Insn| matches!(i.op(), Op::Mov | Op::Pop | Op::Lss) && register(i, 0) == Some(Reg::SS);
            let twice = self.insns.windows(2).any(|i| stack(&i[0]) && stack(&i[1]) && [real.rip, ours.rip].contains(&i[1].next_pc()));
            if twice && real.rip != ours.rip {
                return Some("a second load of SS holds a trap too");
            }
        }
        if let Some(insn) = self.at(real) {
            if insn.op() == Op::Int1 && a == Some(DB) && insn.next_pc() == ours.rip {
                return Some("KVM delivers INT1 as a fault");
            }
            if insn.op() == Op::Sysenter && a == Some(UD) {
                return Some("no SYSENTER in long mode");
            }
        }
        let insn = self.at(ours)?;
        let first = accesses(case, insn, ours);
        match insn.op() {
            Op::Syscall | Op::Sysret if case.mode != Mode::Bits64 && b == Some(UD) => Some("SYSCALL and SYSRET outside 64-bit mode"),
            Op::Sysretq if refused(ours) && !emu_x86walk::is_canonical(ours.gpr[1], false) => {
                Some("SYSRET leaves an address that isn't canonical to the next fetch")
            }
            Op::Wrmsr
                if refused(ours) && matches!(ours.gpr[1] as u32, 0x175 | 0x176) && !emu_x86walk::is_canonical(written(ours), false) =>
            {
                Some("KVM asks nothing of SYSENTER's addresses")
            }
            Op::Lar | Op::Lsl => self.reads_a_whole_descriptor(insn).then_some("LAR and LSL read 16 bytes of every system descriptor"),
            Op::Iret | Op::Iretd | Op::Iretq | Op::Retf => self.returns_otherwise(insn),
            Op::Mov | Op::Pop | Op::Lss if register(insn, 0) == Some(Reg::SS) && refused(ours) && self.differs_at(insn) => {
                (case.kernel && self.selector(insn, ours).is_some_and(is_null_with_rpl)).then_some("a null SS may have any RPL")
            }
            Op::Lds | Op::Les | Op::Lfs | Op::Lgs | Op::Lss | Op::Mov if real.rip == ours.rip => {
                let of = |o: &Outcome| {
                    if let End::Vector { vector: PF, code, address: Some(at) } = o.end { Some((code, at & !7, at)) } else { None }
                };
                let same = of(real).zip(of(ours)).is_some_and(|(x, y)| (x.0, x.1) == (y.0, y.1) && x.2 != y.2);
                let named = first.iter().any(|a| a.faults(case, ours).contains(&ours.end));
                (same && !named).then_some("the accessed bit is set in one byte of a descriptor")
            }
            _ => None,
        }
    }

    /// Whether the CPU went on from `insn`, or found something else wrong with it.
    fn differs_at(&self, insn: &Insn) -> bool {
        self.real.rip != insn.pc() || self.real.end != self.ours.end
    }

    /// Whether the CPU's page fault is in the second half of the descriptor that `insn` names. Only the LDT, which starts
    /// at 0, has any in pages that aren't there.
    fn reads_a_whole_descriptor(&self, insn: &Insn) -> bool {
        let End::Vector { vector: PF, address: Some(at), .. } = self.real.end else { return false };
        let selector = self.selector(insn, self.real).filter(|s| s & 4 != 0);
        self.real.rip == insn.pc() && selector.is_some_and(|s| (8..16).contains(&at.wrapping_sub(u64::from(s & !7))))
    }

    /// The slots of the frame that a far return takes, how many of them every one needs, and where SS is.
    fn frame(&self, insn: &Insn, o: &Outcome) -> (Vec<Access>, usize) {
        let (legacy, rex) = prefixes(self.case.mode, insn.bytes());
        // The operand size of a far return is 32 bits in 64-bit mode too.
        let size = match (rex.is_some_and(|b| b & 8 != 0), legacy.contains(&0x66) != (self.case.mode == Mode::Bits16)) {
            (true, _) => 8,
            (_, true) => 2,
            _ => 4,
        };
        let (slots, needed) = if insn.op() == Op::Retf { (4, 2) } else { (5, 3) };
        // What `retf n` leaves out is between the two halves.
        let more = if let Some(Operand::Imm(n)) = insn.operand(0) { n & 0xffff } else { 0 };
        let mask = match (self.case.mode, self.case.stack_selector() & !3) {
            (Mode::Bits64, _) => u64::MAX,
            (_, 0x58 | 0x60) => 0xffff,
            _ => 0xffff_ffff,
        };
        let slot = |n: usize| {
            let offset = o.gpr[4].wrapping_add(n as u64 * size + if n >= needed { more } else { 0 }) & mask;
            Access { seg: Reg::SS, offset, size, write: false }
        };
        ((0..slots).map(slot).collect(), needed)
    }

    /// AMD's far returns: which slots of the frame are read and when, how much of an offset counts, and a null SS.
    fn returns_otherwise(&self, insn: &Insn) -> Option<&'static str> {
        let (case, real, ours) = (self.case, self.real, self.ours);
        let (frame, needed) = self.frame(insn, ours);
        let raised = |of: &[Access], end: &End| of.iter().any(|a| a.faults(case, ours).contains(end));
        let there = real.rip == insn.pc();
        let value = |n: usize| accesses::value(case, ours, &frame[n]);
        if there && real.end != ours.end && matches!(vector(real), Some(PF | SS)) {
            // The other engine met another fault of the frame first, or a selector's before the outer stack was read.
            if raised(&frame, &real.end) && raised(&frame, &ours.end) {
                return Some("which slot of a far return's frame is read first");
            }
            if raised(&frame[needed..], &real.end) && !raised(&frame[..needed], &real.end) {
                return Some("a far return reads the outer stack's slots whatever the selector says");
            }
        }
        let short = value(1).is_some_and(|cs| crate::layout::segment(cs as u16).attrs & 1 << 13 == 0);
        if there && refused(real) && frame[0].size == 8 && short && value(0).is_some_and(|to| to >> 32 != 0) {
            return Some("all 64 bits of an offset count in a far return to 32-bit code");
        }
        let stack = value(frame.len() - 1).map(|n| n as u16);
        let null = case.kernel && refused(ours) && self.differs_at(insn) && stack.is_some_and(is_null_with_rpl);
        null.then_some("a null SS may have any RPL")
    }
}

fn is_null_with_rpl(selector: u16) -> bool {
    matches!(selector, 1..=3)
}

fn seen<'a>(case: &'a Case, real: &'a Outcome, ours: &'a Outcome, differences: &'a [Difference]) -> Seen<'a> {
    Seen { case, insns: case.instructions(), real, ours, differences }
}

/// Why these differences are no mistake of the model's, on any CPU.
pub fn leeway(case: &Case, real: &Outcome, ours: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    seen(case, real, ours, differences).known()
}

/// The same for what only AMD's CPUs do.
pub fn on_amd(case: &Case, real: &Outcome, ours: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    seen(case, real, ours, differences).on_amd()
}
