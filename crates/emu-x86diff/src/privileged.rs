//! The rules of [`crate::leeway`] for system and segment instructions: what KVM answers in the CPU's place, what the
//! monitor can't show, and where AMD's CPUs differ from the model. Each names the instruction and the bytes or registers
//! that make the difference; one that holds for any CPU was still seen on one.

use emu_x86cpu::vector::{AC, DB, GP, PF, SS, UD};
use emu_x86cpu::{cr0, rflags};
use emu_x86dec::{Insn, Mode, Op, Operand, Reg, Uses};

use crate::accesses::{self, Access, accesses, prefixes};
use crate::case::{Case, NAMES};
use crate::compare::{Difference, changed, compare};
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

fn strings_a_port(insn: &Insn) -> bool {
    matches!(insn.op(), Op::Insb | Op::Insw | Op::Insd | Op::Outsb | Op::Outsw | Op::Outsd)
}

/// Whether the model has this one of Intel's low MSRs. KVM has more: the P5's, the caches' ranges and types, machine check
/// banks, its own clock, the local APIC's.
fn has_msr(n: u32) -> bool {
    // The time, speculation control, the microcode's revision and what the CPU isn't open to, SYSENTER's, what is enabled,
    // and PAT. The local APIC's it leaves to the machine, and this engine's has none.
    matches!(n, 0x10 | 0x48 | 0x49 | 0x8b | 0x10a | 0x174..=0x176 | 0x1a0 | 0x277)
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
            // On AMD's CPUs, for which this is, no offset is longer than 4 bytes.
            (Op::Lss, Some(Operand::Mem(m))) => self.operand(insn, o, u64::from(m.size - 2).min(4), 2),
            (_, Some(Operand::Reg(r))) => Some(o.gpr[r.full_register().number()]),
            (_, Some(Operand::Mem(_))) => self.operand(insn, o, 0, 2),
            _ => None,
        };
        from.map(|n| n as u16)
    }

    /// Whether nothing would differ if RF didn't. An earlier instruction may have left other flags undefined.
    fn only_rf(&self) -> bool {
        let real = Outcome { rflags: self.real.rflags ^ rflags::RF, ..self.real.clone() };
        (self.real.rflags ^ self.ours.rflags) & rflags::RF != 0 && compare(self.case, &real, self.ours).is_empty()
    }

    /// A far call with REX.W, last of the case: the model has it as the narrow one, whose pointer it reads, but the way back
    /// takes 8 bytes a slot.
    fn pushes_wide(&self) -> bool {
        let (case, real, ours) = (self.case, self.real, self.ours);
        let sp = real.gpr[4];
        let slot = |at: u64| (0..8).rev().try_fold(0, |all, n| Some(all << 8 | u64::from(real.byte(case, at.wrapping_add(n))?)));
        let wide = |i: &&Insn| {
            i.op() == Op::Call && is_far(i) && i.mem().is_some() && prefixes(case.mode, i.bytes()).1.is_some_and(|rex| rex & 8 != 0)
        };
        self.insns.iter().find(wide).is_some_and(|i| slot(sp) == Some(i.next_pc()))
            && slot(sp.wrapping_add(8)) == Some(case.code_selector().into())
            && sp == ours.gpr[4].wrapping_sub(8)
            && self.differences.iter().all(|d| matches!(d.what.as_str(), "rsp" | "memory"))
            && changed(case, real, ours).iter().all(|at| at.wrapping_sub(sp) < 16)
    }

    fn known(&self) -> Option<&'static str> {
        let (real, ours) = (self.real, self.ours);
        self.of_the_monitor()
            .or_else(|| self.of_an_emulated_string())
            .or_else(|| self.without_a_step())
            .or_else(|| self.at(ours).filter(|_| refused(ours)).and_then(|i| self.taken_by_the_cpu(i)))
            .or_else(|| self.of_breakpoints())
            .or_else(|| {
                let insn = self.at(real)?;
                let both = real.rip == ours.rip;
                if both && insn.op() == Op::Wrmsr && refused(real) && self.only("flags") && self.only_rf() {
                    return Some("KVM raises an MSR's #GP itself, sometimes without RF");
                }
                if both && insn.op() == Op::Call && is_far(insn) && matches!(vector(ours), Some(GP | SS)) {
                    // From 64-bit code to other code it pushes as that code does: at ESP, and inside SS's limit.
                    let other = (self.case.mode == Mode::Bits64).then(|| Case { mode: Mode::Bits32, ..self.case.clone() });
                    // Through a gate the operand size is the gate's.
                    let gate = if self.case.mode == Mode::Bits64 { 8 } else { 4 };
                    let sizes = [accesses::stack_slot(self.case, insn), gate];
                    for case in [Some(self.case), other.as_ref()].into_iter().flatten() {
                        for push in sizes.iter().flat_map(|&size| accesses::pushes(case, real, 2, size)) {
                            let faults = push.faults(case, real);
                            if faults.contains(&real.end) && vector(ours) == Some(GP) {
                                return Some("whether a bad stack or a bad target of a far call comes first");
                            }
                            if push.wraps(case, real) && faults.contains(&real.end) && faults.contains(&ours.end) {
                                return Some("an access that wraps around a 4 GiB segment");
                            }
                        }
                    }
                    return None;
                }
                None
            })
            .or_else(|| self.of_a_misaligned_frame())
            .or_else(|| self.of_a_loaded_ac())
            .or_else(|| self.of_the_time())
            .or_else(|| self.of_upper_halves())
    }

    /// What the monitor can't show, with the control registers or the memory that the case leaves it.
    fn of_the_monitor(&self) -> Option<&'static str> {
        let (real, ours) = (self.real, self.ours);
        let given = |i: &Insn| register(i, 1).map_or(PAGING, |r| self.case.gpr[r.full_register().number()]);
        let unpaged = self.insns.iter().any(|i| loads(i, Reg::CR0) && given(i) & PAGING != PAGING);
        if unpaged && real.end != ours.end && [real, ours].iter().any(|o| o.end == End::Shutdown) {
            return Some("without paging or protection there is no monitor at the addresses it has");
        }
        // The CPU leaves CR2 alone for an `int 14`, and it is an earlier case's.
        let int = |o: &Outcome| vector(o) == Some(PF) && self.after(o).is_some_and(|i| i.op() == Op::Int);
        (int(real) && int(ours) && real.rip == ours.rip && self.only("end")).then_some("CR2 after an int 14 is what an earlier case left")
    }

    /// INS and OUTS, which KVM runs in software.
    fn of_an_emulated_string(&self) -> Option<&'static str> {
        let insn = self.at(self.ours).filter(|i| strings_a_port(i) && vector(self.ours) == Some(AC))?;
        let past = (1..=(self.case.code.len() as u64)).contains(&self.real.rip.wrapping_sub(insn.pc()));
        (self.real.emulated && past).then_some("KVM doesn't check the alignment of INS and OUTS")
    }

    /// Instructions KVM runs, or passes over, without the trap that follows them.
    fn without_a_step(&self) -> Option<&'static str> {
        let (real, ours) = (self.real, self.ours);
        let insn = self.after(ours).filter(|_| vector(ours) == Some(DB))?;
        if insn.op() == Op::Hlt && real.end == End::Halt && real.rip == ours.rip {
            return Some("KVM stops at HLT before its single step");
        }
        // It ended one instruction later: by that one's own fault, interrupt or trap, or at the fill.
        let on = real.rip.wrapping_sub(ours.rip);
        let interrupt = self.after(real).is_some_and(|i| matches!(i.op(), Op::Int | Op::Into) && i.pc() == ours.rip);
        // KVM delivers an INT1 on AMD's CPUs with RIP before it, as after a step: DR6 is all that says which it was.
        let int1 = self.at(real).is_some_and(|i| i.op() == Op::Int1) && self.only("system registers");
        // The trap that did come is after the next instruction, a branch: where its operand says, if that is an address.
        let jumped = vector(real) == Some(DB)
            && self.at(ours).is_some_and(|i| if let Some(Operand::Near(to)) = i.operand(0) { to == real.rip } else { i.ends_block() });
        // A repeated one traps after each iteration, before itself still.
        let once = self.at(ours).is_some_and(repeats) && real.gpr[1] as u16 == (ours.gpr[1] as u16).wrapping_sub(1);
        let later = if on == 0 {
            vector(real) != Some(DB) || int1 || once
        } else {
            jumped || on <= 15 && (interrupt || matches!(vector(real), Some(DB | 3)))
        };
        let port = matches!(insn.op(), Op::In | Op::Out) || strings_a_port(insn);
        if later && port && self.met_a_breakpoint(ours) {
            return Some("KVM does ports in software, without their breakpoints");
        }
        let exits = port || loads(insn, Reg::CR0) || matches!(insn.op(), Op::Wbinvd | Op::Rdmsr | Op::Wrmsr);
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
            // LSTAR, CSTAR, the bases of FS, GS and SWAPGS, and SYSENTER's two.
            Op::Wrmsr if matches!(msr, 0xc000_0082 | 0xc000_0083 | 0xc000_0100..=0xc000_0102 | 0x175 | 0x176) && is_wide(value) => {
                Some("an address in an MSR that is canonical with 57 bits")
            }
            Op::Wrmsr if matches!(msr, 0x175 | 0x176) && !emu_x86walk::is_canonical(value, false) => {
                Some("KVM asks nothing of SYSENTER's addresses")
            }
            Op::Rdmsr | Op::Wrmsr if msr < 0x1000 && !has_msr(msr) => Some("KVM has an MSR that the model's CPU doesn't"),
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
        let enters = |i: &Insn| matches!(i.op(), Op::Syscall | Op::Int | Op::Int1 | Op::Int3 | Op::Into);
        let held = |i: &[Insn]| matches!(i[0].op(), Op::Mov | Op::Pop) && register(&i[0], 0) == Some(Reg::SS) && enters(&i[1]);
        let same = {
            let mut s = a.clone();
            s.dr[4] = s.dr[4] & !HITS | b.dr[4] & HITS;
            s == *b
        };
        (self.insns.windows(2).any(held) && self.only("system registers") && same)
            .then_some("which breakpoints DR6 has after mov ss, then an instruction that enters a handler or a system call")
    }

    /// Two faults of the slots that every far return reads, one of them the alignment check. A Xeon 6975P-C looks at a
    /// slot's alignment before the next slot's address.
    fn of_a_misaligned_frame(&self) -> Option<&'static str> {
        let insn = self
            .at(self.real)
            .filter(|i| self.real.rip == self.ours.rip && matches!(i.op(), Op::Retf | Op::Iret | Op::Iretd | Op::Iretq))?;
        let (frame, needed) = self.frame(insn, self.real);
        let ends = [&self.real.end, &self.ours.end];
        let raised = ends.iter().all(|end| frame[..needed].iter().any(|a| a.faults(self.case, self.real).contains(end)));
        let checked = (vector(self.real) == Some(AC)) != (vector(self.ours) == Some(AC));
        (raised && checked).then_some("whether the alignment check or another fault of a far return's frame comes first")
    }

    /// An IRET that loads RFLAGS.AC from a misaligned frame, from CPL 3 to CPL 3. The manual doesn't say whether the new
    /// AC holds for the rest of the frame. On a Xeon 8370C, 8573C and 6973P-C it does, and a 6975P-C never gets past it.
    fn of_a_loaded_ac(&self) -> Option<&'static str> {
        let selectors = self.case.state(0).seg.map(|s| s.selector);
        let begins = Outcome { gpr: self.case.gpr, selectors, ..self.ours.clone() };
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

    /// RDMSR of the time-stamp counter or of the microcode's revision, and what the instructions after it make of RAX and RDX:
    /// the first operand and the flags of one that has a register with some of it. How often a string instruction repeats may
    /// be of the time too: then one CPU may meet a fault there that the other, with a count of 0, doesn't.
    fn of_the_time(&self) -> Option<&'static str> {
        let (real, ours) = (self.real, self.ours);
        let read = self.insns.iter().position(|i| i.op() == Op::Rdmsr)?;
        // What RCX was is known if nothing wrote it before, or if it stayed: a repeated string instruction after it counts it down.
        let known = |ecx: u64| matches!(ecx as u32, 0x10 | 0x8b);
        let kept = self.insns[..read].iter().all(|i| i.uses().writes & Uses::gpr(1) == 0);
        if !(if kept { known(self.case.gpr[1]) } else { known(real.gpr[1]) && known(ours.gpr[1]) }) {
            return None;
        }
        let (mut gpr, mut flags, mut memory) = (1 << 0 | 1 << 2, 0, false);
        for insn in &self.insns[read + 1..] {
            let counted = repeats(insn) && gpr & 1 << 1 != 0;
            if counted && !self.differences.is_empty() && [real, ours].iter().all(|o| o.rip >= insn.pc()) {
                return Some("how often a string instruction repeats, from the time or the microcode's revision");
            }
            let takes = |r: Reg| r.is_gpr() && gpr & 1 << r.full_register().number() != 0;
            if insn.operands().any(|o| matches!(o, Operand::Reg(r) if takes(r))) {
                let f = insn.flags();
                flags |= f.written | f.undefined;
                if repeats(insn) && matches!(insn.op(), Op::Scasb | Op::Scasw | Op::Scasd | Op::Scasq) {
                    gpr |= 1 << 1 | 1 << 7;
                }
                if let (Op::Xchg | Op::Xadd, Some(r)) = (insn.op(), register(insn, 1)) {
                    gpr |= 1 << r.full_register().number();
                }
                match insn.operand(0) {
                    Some(Operand::Reg(r)) if r.is_gpr() => gpr |= 1 << r.full_register().number(),
                    Some(Operand::Mem(_)) => memory = true,
                    _ => {}
                }
            }
        }
        let time = |d: &Difference| match d.what.as_str() {
            "flags" => (real.rflags ^ ours.rflags) & rflags::DEFINED & !flags == 0,
            "memory" => memory,
            name => NAMES.iter().position(|n| *n == name).is_some_and(|n| gpr & 1 << n != 0),
        };
        (!self.differences.is_empty() && self.differences.iter().all(time)).then_some("the time or the microcode's revision, from its MSR")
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
        let adds = |i: &Insn| matches!(i.op(), Op::Retf | Op::Iret | Op::Iretd);
        let small = accesses::segment(case, real, real.selectors[2]).attrs & 1 << 14 == 0;
        let carried = (real.gpr[4] ^ ours.gpr[4]) as u32 == 0x1_0000;
        if small && self.insns.iter().any(adds) && self.only("rsp") && carried {
            return Some("what a far return adds to SP carries into the upper half of ESP");
        }
        if self.pushes_wide() {
            return Some("a far call with REX.W reads 6 bytes and pushes 16");
        }
        if self.met_a_breakpoint(real) && !self.met_a_breakpoint(ours) && self.watches_a_whole_slot() {
            return Some("a segment register's whole slot on the stack meets a breakpoint");
        }
        let held = |i: &[Insn]| register(&i[0], 0) == Some(Reg::SS) && repeats(&i[1]) && i[1].pc() == real.rip;
        if self.met_a_breakpoint(ours) && real.rip == ours.rip && a == Some(PF) && self.insns.windows(2).any(held) {
            return Some("a repeat goes on with a breakpoint that mov ss holds");
        }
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
            let segment = register(insn, 0).is_some_and(Reg::is_segment_register);
            if insn.op() == Op::Push && segment && real.rip == ours.rip && (a == Some(AC)) != (b == Some(AC)) {
                let slot = accesses::pushes(case, real, 1, accesses::stack_slot(case, insn))[0].faults(case, real);
                if slot.contains(&real.end) && slot.contains(&ours.end) {
                    return Some("whether the alignment check or another fault of a segment register's whole slot comes first");
                }
            }
            if insn.op() == Op::Sysenter && a == Some(UD) {
                return Some("no SYSENTER in long mode");
            }
        }
        // Where the first of them stopped, with the registers as they were before it.
        let stops = [ours, real].into_iter().filter_map(|o| Some((self.at(o)?, o)));
        let (insn, before) = stops.min_by_key(|(i, _)| i.pc())?;
        let here = ours.rip == insn.pc();
        let refused = here && refused(ours);
        match insn.op() {
            Op::Syscall | Op::Sysret if case.mode != Mode::Bits64 && here && b == Some(UD) => {
                Some("SYSCALL and SYSRET outside 64-bit mode")
            }
            Op::Sysretq if refused && !emu_x86walk::is_canonical(ours.gpr[1], false) => {
                Some("SYSRET leaves an address that isn't canonical to the next fetch")
            }
            Op::Lar | Op::Lsl => self.reads_a_whole_descriptor(insn).then_some("LAR and LSL read 16 bytes of every system descriptor"),
            Op::Iret | Op::Iretd | Op::Iretq | Op::Retf => self.returns_otherwise(insn, before),
            Op::Lmsw | Op::Smsw if real.rip == insn.pc() && a == Some(PF) => self.kvm_runs_msw(insn),
            Op::Mov | Op::Pop | Op::Lss
                if (insn.op() == Op::Lss || register(insn, 0) == Some(Reg::SS)) && refused && self.differs_at(insn) =>
            {
                (case.kernel && self.selector(insn, ours).is_some_and(is_null_with_rpl)).then_some("a null SS may have any RPL")
            }
            Op::Lds | Op::Les | Op::Lfs | Op::Lgs | Op::Lss | Op::Mov | Op::Pop | Op::Call | Op::Jmp if here && real.rip == ours.rip => {
                let of = |o: &Outcome| {
                    if let End::Vector { vector: PF, code, address: Some(at) } = o.end { Some((code, at & !7, at)) } else { None }
                };
                let same = of(real).zip(of(ours)).is_some_and(|(x, y)| (x.0, x.1) == (y.0, y.1) && x.2 != y.2);
                let named = accesses(case, insn, ours).iter().any(|a| a.faults(case, ours).contains(&ours.end));
                (same && !named).then_some("the accessed bit is set in one byte of a descriptor")
            }
            _ => None,
        }
    }

    /// Whether every breakpoint the CPU met after a push or pop of a segment register is on the bytes of its slot past the
    /// two that Intel's CPUs move.
    fn watches_a_whole_slot(&self) -> bool {
        let Some(insn) = self.after(self.real).filter(|i| register(i, 0).is_some_and(Reg::is_segment_register)) else { return false };
        let slot = accesses::stack_slot(self.case, insn);
        let from = match insn.op() {
            Op::Push => self.real.gpr[4],
            Op::Pop => self.real.gpr[4].wrapping_sub(slot),
            _ => return false,
        };
        let past = |at: u64| (2..slot).contains(&at.wrapping_sub(from));
        self.real.system.as_ref().is_some_and(|s| (0..4).all(|n| s.dr[4] & 1 << n == 0 || past(s.dr[n])))
    }

    /// KVM runs LMSW, and SMSW at times, itself on AMD's CPUs: it fetches 15 bytes, and names a page fault in the second page of the operand
    /// with the first one's offset.
    fn kvm_runs_msw(&self, insn: &Insn) -> Option<&'static str> {
        const LOW: u64 = 0xfff;
        let End::Vector { code: Some(code), address: Some(at), .. } = self.real.end else { return None };
        if code & 0x10 != 0 {
            return (at & LOW == 0 && (1..15).contains(&at.wrapping_sub(insn.pc()))).then_some("KVM fetches 15 bytes for an LMSW or SMSW");
        }
        let from = accesses::linear(self.case, self.ours, accesses(self.case, insn, self.ours).first()?);
        if at == from && !emu_x86walk::is_canonical(from, false) && self.ours.rip == insn.pc() && self.ours.end != self.real.end {
            return Some("KVM doesn't ask whether the address of LMSW's or SMSW's operand is canonical");
        }
        (from & LOW == LOW && at == from.wrapping_add(1) | LOW).then_some("where KVM says the second page of LMSW's or SMSW's operand is")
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
        self.real.rip == insn.pc() && selector.is_some_and(|s| (8..16).contains(&(at as u16).wrapping_sub(s & !7)) && at >> 17 == 0)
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
        // A case may have loaded another stack segment.
        let mask = match self.case.mode {
            Mode::Bits64 => u64::MAX,
            _ if accesses::segment(self.case, o, o.selectors[2]).attrs & 1 << 14 == 0 => 0xffff,
            _ => 0xffff_ffff,
        };
        let slot = |n: usize| {
            let offset = o.gpr[4].wrapping_add(n as u64 * size + if n >= needed { more } else { 0 }) & mask;
            Access { seg: Reg::SS, offset, size, write: false }
        };
        ((0..slots).map(slot).collect(), needed)
    }

    /// AMD's far returns: which slots of the frame are read and when, how much of an offset counts, and a null SS.
    fn returns_otherwise(&self, insn: &Insn, before: &Outcome) -> Option<&'static str> {
        let (case, real, ours) = (self.case, self.real, self.ours);
        let (frame, needed) = self.frame(insn, before);
        let raised = |of: &[Access], end: &End| of.iter().any(|a| a.faults(case, before).contains(end));
        let there = real.rip == insn.pc();
        let value = |n: usize| accesses::value(case, before, &frame[n]);
        if there && real.end != ours.end && matches!(vector(real), Some(PF | SS | AC)) {
            // The other engine met another fault of the frame first, or a selector's before the outer stack was read.
            if ours.rip == insn.pc() && raised(&frame, &real.end) && raised(&frame, &ours.end) {
                return Some("which slot of a far return's frame is read first");
            }
            if raised(&frame[needed..], &real.end) && !raised(&frame[..needed], &real.end) {
                return Some("a far return reads the outer stack's slots whatever the selector says");
            }
        }
        let selector = value(1).map(|cs| cs as u16);
        // The same page fault, but before the descriptor in the LDT, which starts at 0, had its accessed bit. An EPYC 7763 does this.
        if there && real.end == ours.end && ours.rip == insn.pc() && self.only("memory") {
            let outer = matches!(vector(real), Some(PF)) && raised(&frame[needed..], &real.end) && !raised(&frame[..needed], &real.end);
            let typed = selector.filter(|cs| cs & 4 != 0).map(|cs| u64::from(cs & !7) + 5);
            let byte = |o: &Outcome, at: u64| {
                let mut all = o.writes.iter().filter(|(from, run)| at.wrapping_sub(*from) < run.len() as u64);
                all.next().map(|(from, run)| run[(at - from) as usize]).or_else(|| case.byte(at))
            };
            let accessed = typed.is_some_and(|at| {
                changed(case, real, ours) == [at] && byte(real, at).zip(byte(ours, at)).is_some_and(|(theirs, own)| own == theirs | 1)
            });
            return (outer && accessed).then_some("a far return reads the outer stack's slots before it marks a descriptor as used");
        }
        let ldt =
            |cs: u16| cs & 4 != 0 && matches!(ours.end, End::Vector { vector: PF, address: Some(at), .. } if at == u64::from(cs & !7));
        let protection = |cs: u16| End::Vector { vector: GP, code: Some(u32::from(cs & !3)), address: None };
        if there && !case.kernel && selector.is_some_and(|cs| cs & 3 != 3 && real.end == protection(cs) && ldt(cs)) {
            return Some("a far return looks at the RPL of CS before its descriptor");
        }
        let beyond = selector.zip(value(0)).is_some_and(|(cs, to)| {
            let code = accesses::segment(case, before, cs);
            if code.attrs & 1 << 13 != 0 { !emu_x86walk::is_canonical(to, false) } else { to > code.limit.into() }
        });
        let stack = value(frame.len() - 1).map(|ss| ss as u16);
        let later = stack.is_some_and(|ss| match ours.end {
            End::Vector { vector: GP | SS, code: Some(code), .. } => code == u32::from(ss & !3),
            End::Vector { vector: PF, address: Some(at), .. } => ss & 4 != 0 && at == u64::from(ss & !7),
            _ => false,
        });
        if there && ours.rip == insn.pc() && refused(real) && beyond && later {
            return Some("a far return looks at the offset before the outer stack's segment");
        }
        let short = value(1).is_some_and(|cs| accesses::segment(case, before, cs as u16).attrs & 1 << 13 == 0);
        if there && refused(real) && frame[0].size == 8 && short && value(0).is_some_and(|to| to >> 32 != 0) {
            return Some("all 64 bits of an offset count in a far return to 32-bit code");
        }
        let stack = value(frame.len() - 1).map(|n| n as u16);
        let null = case.kernel && ours.rip == insn.pc() && refused(ours) && self.differs_at(insn) && stack.is_some_and(is_null_with_rpl);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use crate::interpreter::Interpreter;

    /// Why the CPU may have ended `case` as `change` makes of the model's own outcome, on Intel's CPUs and on AMD's.
    fn both(case: &str, change: impl Fn(&mut Outcome)) -> (Option<&'static str>, Option<&'static str>) {
        let case: Case = case.parse().expect("a case");
        let ours = Interpreter::new(40).run_one(&case);
        let mut real = ours.clone();
        change(&mut real);
        let differences = compare(&case, &real, &ours);
        assert!(!differences.is_empty(), "{case}: {ours}");
        (leeway(&case, &real, &ours, &differences), on_amd(&case, &real, &ours, &differences))
    }

    fn any(case: &str, change: impl Fn(&mut Outcome)) -> bool {
        both(case, change).0.is_some()
    }

    /// Only on AMD's.
    fn amd(case: &str, change: impl Fn(&mut Outcome)) -> bool {
        let (any, amd) = both(case, change);
        assert_eq!(any, None, "{case}");
        amd.is_some()
    }

    const RAN: End = End::Vector { vector: 3, code: None, address: None };

    fn fault(vector: u8) -> End {
        End::Vector { vector, code: Some(0), address: None }
    }

    fn page(code: u32, address: u64) -> End {
        End::Vector { vector: PF, code: Some(code), address: Some(address) }
    }

    /// It ran on to the fill at `rip`.
    fn ran(rip: u64) -> impl Fn(&mut Outcome) {
        move |o| (o.end, o.rip) = (RAN, rip + 1)
    }

    fn ends(end: End) -> impl Fn(&mut Outcome) {
        move |o| o.end = end.clone()
    }

    #[test]
    fn only_what_57_bits_make_canonical_may_be_taken() {
        // lgdt [rax]; wrmsr to LSTAR; invpcid rcx, [rax]
        let table = |base: &str| format!("64 kernel code=0f0110 rax=4000 mem=4000:c700{base}");
        assert!(any(&table("000000000000ff00"), ran(0x1403)) && !any(&table("000000000000000f"), ran(0x1403)));
        let msr = |ecx: &str, edx: &str| format!("64 kernel code=0f30 rcx={ecx} rdx={edx}");
        assert!(any(&msr("c0000082", "ff0000"), ran(0x1402)) && !any(&msr("c0000082", "f000000"), ran(0x1402)));
        assert!(!any(&msr("277", "ff0000"), ran(0x1402)), "not an address");
        let entry = |at: &str| format!("64 kernel code=660f388208 rax=4000 rcx=0 mem=4000:0000000000000000{at}");
        assert!(any(&entry("000000000000ff00"), ran(0x1405)) && !any(&entry("000000000000000f"), ran(0x1405)));
    }

    #[test]
    fn a_register_kvm_keeps_may_take_more() {
        // wrmsr to FMASK, STAR and CSTAR; rdmsr of 1 and 3
        assert!(any("64 kernel code=0f30 rcx=c0000084 rdx=1", ran(0x1402)));
        assert!(any("64 kernel code=0f30 rcx=c0000081 rax=1", ran(0x1402)));
        // An MTRR; SYSENTER_EIP and what isn't an address, whatever fault comes after it
        assert!(any("64 kernel code=0f32 rcx=200", ran(0x1402)) && !any("64 kernel code=0f32 rcx=12345678", ran(0x1402)));
        assert!(any("64 kernel code=0f32 rcx=400", ran(0x1402)) && !any("64 kernel code=0f32 rcx=1000", ran(0x1402)));
        assert!(any("64 kernel code=0f30 rcx=176 rdx=1f000000", ran(0x1402)));
        assert!(any("64 kernel code=0f300f0b rcx=176 rdx=1f000000", |o| o.rip = 0x1402));
        assert!(any("64 kernel code=0f32 rcx=1", ran(0x1402)) && !any("64 kernel code=0f32 rcx=c0000085", ran(0x1402)));
        // mov cr8, rax; mov cr4, rax with UMIP, and with a bit nothing has
        assert!(any("64 kernel code=440f22c0 rax=10", ran(0x1404)));
        assert!(any("64 kernel code=0f22e0 rax=10e28", ran(0x1403)) && !any("64 kernel code=0f22e0 rax=80010628", ran(0x1403)));
    }

    #[test]
    fn the_monitor_and_kvm_are_excused_where_they_stand_in_the_way() {
        // mov cr0, rax with TS: the monitor ends that case as any other; then with PG off
        assert!(!any("64 kernel code=0f22c0 rax=8005003b", ends(End::Hang)));
        assert!(!any("64 kernel code=0f22c0 rax=80050033", ends(End::Shutdown)));
        // rdmsr and a nop with TF: the trap comes one instruction later, but not after the nop.
        let later = |o: &mut Outcome| o.rip += 1;
        assert!(any("64 kernel code=0f3290 rcx=c0000080 flags=302", later) && !any("64 kernel code=9090 flags=302", later));
        assert!(!any("64 kernel code=0f3290 rcx=c0000080 flags=302", |o| o.rip += 0x100));
        // rdmsr and a jb to itself less 32h, whose trap comes there and nowhere else; a nop and the jb
        let back = |to: u64| move |o: &mut Outcome| o.rip = to;
        assert!(
            any("32 kernel code=0f3272cc rcx=176 flags=303", back(0x13d0))
                && !any("32 kernel code=0f3272cc rcx=176 flags=303", back(0x13c0))
        );
        assert!(!any("32 kernel code=909072cc flags=303", back(0x13d0)));
        // wbinvd and a rep scasb: the trap comes after one iteration, not after two
        let turns = |n: u64| move |o: &mut Outcome| (o.gpr[1], o.gpr[7], o.rflags) = (0x1c - n, 0x4203 + n, o.rflags | rflags::RF);
        let scan = "16 kernel code=0f09f3ae rax=ff rcx=1c rdi=4203 flags=302";
        assert!(any(scan, turns(1)) && !any(scan, turns(2)));
        // mov cr0, eax and a loopne, which counts too
        let loops = |o: &mut Outcome| (o.rip, o.gpr[1]) = (0x13d1, 0xffff);
        assert!(any("16 kernel code=0f22c0e0cc rax=80040033 flags=302", loops));
        // rdmsr and an instruction that faults
        assert!(any("64 kernel code=0f320f0b rcx=c0000080 flags=302", ends(End::Vector { vector: UD, code: None, address: None })));
        // wbinvd and an int 57h; mov cr0, rax with AM off; mov cr3, rax
        let int = |o: &mut Outcome| (o.end, o.rip) = (End::Vector { vector: 0x57, code: None, address: None }, 0x1404);
        assert!(any("64 kernel code=0f09cd57 flags=302", int) && !any("64 kernel code=0f099090 flags=302", int));
        assert!(any("64 kernel code=0f22c0 rax=80010033 flags=302", ran(0x1403)));
        assert!(!any("64 kernel code=0f22d8 rax=11000 flags=302", ran(0x1403)));
        // rdmsr of the time, and of EFER
        assert!(any("64 kernel code=0f32 rcx=8b", |o| o.gpr[0] = 0x100_0065));
        let time = |o: &mut Outcome| (o.gpr[0], o.gpr[2]) = (0x1234, 5);
        assert!(any("64 kernel code=0f32 rcx=10", time) && !any("64 kernel code=0f32 rcx=c0000080", time));
        // rdmsr of the time and scasw, whose flags are of AX; the same of EFER, with IF too, and with a nop
        let scan = |o: &mut Outcome| (o.gpr[0], o.gpr[2], o.rflags) = (0x1234, 5, o.rflags ^ 0x84);
        assert!(any("32 kernel code=0f3266af rcx=10 rdi=4000", scan) && !any("32 kernel code=0f3266af rcx=c0000080 rdi=4000", scan));
        assert!(!any("32 kernel code=0f3266af rcx=10 rdi=4000", |o| o.rflags ^= 0x280));
        assert!(!any("32 kernel code=0f3290 rcx=10 rdi=4000", |o| o.rflags ^= 0x80));
        // and repne scasw, which leaves 0 in ECX; the count of a rep stosd isn't of the time.
        let count = |o: &mut Outcome| (o.gpr[0], o.gpr[1], o.gpr[7]) = (0x1234, 3, 0x401a);
        assert!(any("32 kernel code=0f32f266af rcx=10 rdi=4000", count) && !any("32 kernel code=0f32f266af rcx=1b rdi=4000", count));
        assert!(!any("32 kernel code=0f32f3ab rcx=10 rdi=4000", count));
        // movss [rsp+rsi*8], xmm7, rdmsr and a repne stosd, which stores EAX and leaves 0 in RCX; with EFER; and with a mov ecx, 0 before
        // the rdmsr, or an earlier repne stosd, after which it reads another MSR
        let store = |o: &mut Outcome| {
            (o.gpr[0], o.gpr[2]) = (0xccf_370e, 0x13);
            o.writes = vec![(0x4000, 0xccf_370eu32.to_le_bytes().repeat(16))];
        };
        assert!(any("64 kernel code=f30f113cf40f32f2ab rcx=10 rdi=4000 rsp=4800", store));
        assert!(!any("64 kernel code=f30f113cf40f32f2ab rcx=c0000080 rdi=4000 rsp=4800", store));
        assert!(!any("64 kernel code=b9000000000f32f2ab rcx=10 rdi=4000 rsp=4800", store));
        assert!(!any("64 kernel code=f2ab0f32f2ab rcx=10 rdi=4000 rsp=4800", store));
        // xchg ecx, eax in both encodings, then a repne lodsd from an address without a page: an EPYC 9V45's count wasn't 0
        let load = |o: &mut Outcome| (o.end, o.rip, o.gpr[1], o.gpr[2]) = (page(0, 0), o.rip - 3, 0xf835_4300, 0xc);
        assert!(any("32 kernel code=0f3291f2ad rcx=10 rsp=1", load) && !any("32 kernel code=0f3291f2ad rcx=c0000080 rsp=1", load));
        assert!(any("32 kernel code=0f3287c8f2ad rcx=10 rsp=1", load) && any("32 kernel code=0f3287c1f2ad rcx=10 rsp=1", load));
        // not a fault before the lodsd, nor one at a lodsd that doesn't repeat
        assert!(!any("32 kernel code=0f3291f2ad rcx=10 rsp=1", |o| (o.end, o.rip) = (page(0, 0), 0x1402)));
        assert!(!any("32 kernel code=0f3291ad rcx=10 rsi=4000", |o| (o.end, o.rip) = (page(0, 0), 0x1403)));
        // and mov [rdi], ecx, which has nothing of the time
        assert!(!any("64 kernel code=0f32890f rcx=10 rdi=4000", |o| o.writes = vec![(0x4000, vec![0xee])]));
        // rdmsr and an int1 on AMD's CPUs
        let int1 = |o: &mut Outcome| o.system.as_mut().expect("system registers").dr[4] &= !(1 << 14);
        assert!(any("64 kernel code=0f32f1 rcx=c0000083 flags=302", int1) && !any("64 kernel code=0f3290 rcx=c0000083 flags=302", int1));
        // insd to an odd address with AC, then a clac that user code may not run; KVM must have run something
        let past = |emulated| {
            move |o: &mut Outcome| (o.end, o.rip, o.emulated) = (End::Vector { vector: UD, code: None, address: None }, 0x1401, emulated)
        };
        let insd = "32 user code=6d0f01ca rdi=4ffd flags=43202";
        assert!(any(insd, past(true)) && !any(insd, past(false)));
        // rdmsr and an into, whose handler the CPU is in
        let into = |o: &mut Outcome| (o.end, o.rip) = (End::Vector { vector: 4, code: None, address: None }, 0x1403);
        assert!(any("32 kernel code=0f32ce rcx=c0000084 flags=b02", into));
        assert!(any("64 kernel code=0f32 rcx=12", ran(0x1402)) && any("64 kernel code=0f32 rcx=1b", ran(0x1402)));
        // hlt with TF
        assert!(any("64 kernel code=f490 flags=302", ends(End::Halt)));
        // out 80h, al under a breakpoint on the port, and with TF off and none
        assert!(any("64 kernel code=0f23c00f23f9e68090 rax=80 rcx=20401", ran(0x1409)));
        // wrmsr that is refused, without RF; and a flag more
        let refuse = "64 kernel code=0f30 rcx=277 rax=2";
        assert!(any(refuse, |o| o.rflags &= !rflags::RF) && !any(refuse, |o| o.rflags = o.rflags & !rflags::RF | 1));
        // or ds:[di + 74h], 7fh before it, which leaves AF undefined
        let after = "16 kernel code=838d74007f0f30 rcx=175 rdx=6000000 rdi=4000";
        let less = |bits: u64| move |o: &mut Outcome| o.rflags ^= rflags::RF | bits;
        assert!(any(after, less(rflags::AF)) && !any(after, less(rflags::CF)));
        // int 14
        assert!(any("64 kernel code=cd0e", ends(End::Vector { vector: PF, code: None, address: Some(0x1234) })));
    }

    /// As an EPYC 9V74 ended it.
    #[test]
    fn amds_wide_far_call_pushes_16_bytes() {
        // call [rcx] with REX.W to 33:ffffffff, where nothing is
        let case: Case = "64 user code=48ff19 rcx=4000 rsp=4800 mem=4000:ffffffff3300 mem=47f0:00000000000000000000000000000000"
            .parse()
            .expect("a case");
        let ours = Interpreter::new(40).on_amd(true).run_one(&case);
        assert_eq!((ours.gpr[4], ours.rip), (0x47f8, 0xffff_ffff), "{ours}");
        let ends = |sp: u64, back: u8| {
            let mut frame = vec![0; 16];
            (frame[0], frame[1], frame[8]) = (back, 0x14, 0x33);
            let mut real = Outcome { writes: vec![(0x47f0, frame)], ..ours.clone() };
            real.gpr[4] = sp;
            let differences = compare(&case, &real, &ours);
            (leeway(&case, &real, &ours, &differences), on_amd(&case, &real, &ours, &differences).is_some())
        };
        assert_eq!([ends(0x47f0, 3), ends(0x47f0, 4), ends(0x47e8, 3)], [(None, true), (None, false), (None, false)]);
    }

    #[test]
    fn upper_halves_of_rsp_are_nobodys_after_a_change_of_mode() {
        // retfq to 32-bit code; then to 64-bit code
        let to = |cs: &str| format!("64 user code=48cb rsp=5000 mem=5000:8011000000000000{cs}00000000000000");
        let upper = |o: &mut Outcome| o.gpr[4] |= 1 << 40;
        assert!(any(&to("23"), upper) && !any(&to("33"), upper) && !any(&to("23"), |o| o.gpr[4] ^= 1));
        // call 9b:0, the gate, from 32-bit code: the upper half of the RSP it pushed, and the byte below.
        let gate = "32 user code=9a000000009b00";
        let wrote = |at: u64| {
            move |o: &mut Outcome| {
                let byte = o.byte(&gate.parse().expect("a case"), at).expect("the stack");
                o.writes.push((at, vec![!byte]));
            }
        };
        assert!(any(gate, wrote(RSP0 - 12)) && any(gate, wrote(RSP0 - 9)));
        assert!(!any(gate, wrote(RSP0 - 13)) && !any(gate, wrote(RSP0 - 8)));
    }

    #[test]
    fn a_far_return_may_ask_first_whether_its_frame_is_aligned() {
        let retf = |rsp: &str| format!("64 user code=ca0000 rsp={rsp} flags=40202");
        assert!(any(&retf("7ffffffffffb"), ends(fault(AC))) && !any(&retf("7ffffffffff8"), ends(fault(AC))));
    }

    #[test]
    fn dr6_after_a_breakpoint_that_mov_ss_held_is_each_cpus() {
        let held = |code: &str| format!("64 kernel code=0f23c00f23f98e10{code} rax=4000 rcx=70401 mem=4000:1000");
        let none = |o: &mut Outcome| o.system.as_mut().expect("system registers").dr[4] &= !HITS;
        assert!(any(&held("cd80"), none) && any(&held("cc"), none) && !any(&held("90"), none));
    }

    #[test]
    fn a_far_call_may_push_before_it_looks_at_its_target() {
        // call [59c0] to 53:b3c03e7f, past 64 KiB, from 64-bit code: the slot is below 4 GiB.
        let call = "64 user code=ff1c25c0590000 rsp=0 mem=59c0:7f3ec0b35300";
        assert!(any(call, ends(page(6, 0xffff_fffc))) && !any(call, ends(page(6, 0xffff_fff4))));
        // The same with a slot that is there with all of RSP and not with ESP. Seen on a Xeon 6973P-C.
        let high = "64 user code=4aff18 rax=4580 rsp=7ffffffff900 mem=4580:0000e0ffffffdfc15300";
        assert!(any(high, ends(page(6, 0xffff_f8f8))) && !any(high, ends(page(6, 0x7fff_ffff_f8f8))));
        // To an offset inside the segment, from a stack whose first slot wraps around 4 GiB.
        let wraps = "64 user code=48ff18 rax=4580 rsp=1 mem=4580:45100000000000005300";
        assert!(any(wraps, ends(page(6, 0xffff_fff9))) && !any(wraps, ends(page(6, 0xffff_fff1))));
        // call [rbx] through the gate, whose slots are 8 bytes whatever the prefix says: the first is written, and the byte above.
        let gate = "64 kernel code=66ff1b rsp=4008 rbx=4c2c mem=4c2c:76119800";
        let wrote = |at: u64| {
            move |o: &mut Outcome| {
                assert_eq!(o.end, page(2, 0x3ff8));
                o.writes.push((at, vec![o.byte(&gate.parse().expect("a case"), at).expect("data") ^ 8]));
            }
        };
        let pushed = |at: u64| {
            let case: Case = gate.parse().expect("a case");
            let ours = Interpreter::new(40).run_one(&case);
            let mut real = ours.clone();
            wrote(at)(&mut real);
            crate::leeway::leeway(&case, &real, &ours, &compare(&case, &real, &ours)).is_some()
        };
        assert!(pushed(0x4000) && pushed(0x4007) && !pushed(0x4008));
    }

    #[test]
    fn an_iret_that_loads_ac_from_a_misaligned_frame_may_fault_on_it() {
        let frame = |rsp: &str, flags: &str| {
            format!(
                "64 user code=48cf rsp={rsp} mem={rsp}:80110000000000003300000000000000{flags}00000000000580000000000002b00000000000000"
            )
        };
        let check = |o: &mut Outcome| (o.end, o.rip, o.gpr[4]) = (fault(AC), 0x1400, 0x4227);
        let frame = |rsp: &str, ac: bool| frame(rsp, if ac { "02020400000" } else { "02020000000" });
        assert!(any(&frame("4227", true), check) && !any(&frame("4227", false), check));
        assert!(any(&frame("4227", true), ends(End::Hang)) && !any(&frame("4228", true), ends(End::Hang)));
    }

    #[test]
    fn amds_far_returns_differ_in_named_slots_only() {
        // iretd in 32-bit code to the same level takes three slots; the fourth is on a page that isn't there.
        let short = "32 user code=cf rsp=6ff4 mem=6ff4:801100002300000002020000";
        let stops = |end: End| move |o: &mut Outcome| (o.end, o.rip, o.gpr[4]) = (end.clone(), 0x1400, 0x6ff4);
        assert!(amd(short, stops(page(4, 0x7000))));
        assert!(!amd(short, stops(page(4, 0x7008))) && !amd(short, stops(page(4, 0x6ff4))));
        // retfq to 32-bit code with something in the offset's upper half, and with nothing there
        let offset = |upper: &str| format!("64 user code=48cb rsp=5000 mem=5000:80110000{upper}2300000000000000");
        let refuses = |o: &mut Outcome| (o.end, o.rip, o.gpr[4]) = (fault(GP), 0x1400, 0x5000);
        assert!(amd(&offset("01000000"), refuses) && !amd(&offset("00000000"), refuses));
        // iretq within CPL 0 with a null SS of RPL 3, and with a data segment of RPL 3, which nobody takes
        let stack = |ss: &str| {
            format!(
                "64 kernel code=48cf rsp=5000 mem=5000:80110000000000000800000000000000020200000000000000580000000000{ss}00000000000000"
            )
        };
        assert!(amd(&stack("0003"), ran(0x1180)) && !amd(&stack("0013"), ran(0x1180)));
        // retf to CPL 0 through an LDT that isn't there; the same with RPL 3
        let to = |cs: &str| format!("32 user code=cb rsp=5000 mem=5000:80110000{cs}000000");
        let selector = |o: &mut Outcome| o.end = End::Vector { vector: GP, code: Some(0xc), address: None };
        assert!(amd(&to("0c"), selector) && !amd(&to("0f"), selector) && !amd(&to("0c"), ends(fault(GP))));
        // iretq from a frame in the code itself, after which 4671h is at CS's place
        let own = "64 user at=1569 code=66f348cf0f467100 rsp=1566";
        let names = |cs: u32| move |o: &mut Outcome| o.end = End::Vector { vector: GP, code: Some(cs), address: None };
        assert!(amd(own, names(0x7144)) && !amd(own, names(0x7148)));
        // retfd in 16-bit code to an offset past 64 KiB and a stack that isn't there, and to one below
        let far = |offset: &str| format!("16 kernel code=66cb rsp=5f20 mem=5f20:{offset}0053000000f98f000083000000");
        assert!(amd(&far("030001"), ends(fault(GP))) && !amd(&far("030000"), ends(fault(GP))));
        // iretq to an address that isn't canonical, or is, and a stack from an LDT that isn't there
        let ldt = |upper: &str| {
            format!("64 kernel code=48cf rsp=5000 mem=5000:80110000{upper}0800000000000000020200000000000000580000000000000700000000000000")
        };
        assert!(amd(&ldt("00008000"), ends(fault(GP))) && !amd(&ldt("00000000"), ends(fault(GP))));
        // lss edi, [bp+si-0bfh] with a 32-bit stack, then retf 0ffffh in 16-bit code: the outer stack is above 64 KiB.
        let above = "16 user code=660fb2ba41ffcaffff rbp=50d2 rsi=15 mem=5028:000000802b00";
        let outer = |at: u64| move |o: &mut Outcome| o.end = page(4, at);
        assert!(amd(above, outer(0x14805)) && !amd(above, outer(0x4805)));
        // retf 0c000h through an LDT: the descriptor's accessed bit, another bit of it, and the bit when the stack is there
        let marks = "32 kernel code=ca00c0 rsp=4380 mem=4380:ca1000001ffa0000";
        let other = |o: &mut Outcome| o.writes[0].1[0] ^= 2;
        assert!(amd(marks, |o| o.writes.clear()) && !amd(marks, other));
        let there = "32 kernel code=ca0000 rsp=4380 mem=4380:ca1000001ffa0000";
        assert!(!amd(there, |o| o.writes.clear()));
        // retf 0ffffh in 16-bit code: a carry, and any other difference
        let carry = "16 kernel code=66caffff rsp=54c8 mem=54c8:4f10000008000000";
        assert!(amd(carry, |o| o.gpr[4] ^= 0x1_0000) && !amd(carry, |o| o.gpr[4] ^= 0x2_0000));
        assert!(amd("16 user code=cf rsp=fffa mem=fffa:83113300560a", |o| o.gpr[4] ^= 0x1_0000));
        // lss ebx, [rdi-51h] and retf 0e000h to 16-bit code, from 64-bit code
        let small = "64 kernel code=0fb25fafca00e0 rsp=4050 rdi=40b5 mem=4050:c711000048000000 mem=4064:000000005800";
        assert!(amd(small, |o| o.gpr[4] ^= 0x1_0000));
        assert!(!amd("16 user code=5a rsp=fffe", |o| o.gpr[4] ^= 0x1_0000), "pop dx");
    }

    #[test]
    fn amds_breakpoints_differ_in_named_places_only() {
        // pop fs with a breakpoint on byte `at` of its slot at 4800h
        let pop = |at: &str| format!("64 kernel code=0f23c00f23f90fa19090 rax={at} rcx=30401 mem=4800:0000000000000000");
        let meets = |o: &mut Outcome| {
            (o.end, o.rip) = (End::Vector { vector: DB, code: None, address: None }, 0x1408);
            o.system.as_mut().expect("system registers").dr[4] |= 1;
        };
        assert!(amd(&pop("4802"), meets) && amd(&pop("4807"), meets) && !amd(&pop("4808"), meets));
        // mov ss, [rax] on a breakpoint, then rep stosb up to a page that can't be written
        let held = "64 kernel code=0f23c00f23f98e10f3aa90 rax=4000 rcx=70402 rdi=5000 mem=4000:1000";
        assert!(amd(held, ends(page(3, 0x6000))) && !amd(held, ends(fault(GP))));
    }

    #[test]
    fn kvm_runs_lmsw_itself_on_amds_cpus() {
        let operand = "32 kernel code=0f0133 rbx=6fff";
        let at = |code: u32, address: u64| move |o: &mut Outcome| (o.end, o.rip) = (page(code, address), 0x1400);
        assert!(amd(operand, at(0, 0x7fff)) && !amd(operand, at(0, 0x7ffe)));
        let smsw = "64 kernel code=0f0121 rcx=ff0000000000";
        assert!(amd(smsw, at(2, 0xff00_0000_0000)) && !amd(smsw, at(2, 0x1000)));
        let wide = "64 kernel code=410f0132 r10=ff000000000000";
        assert!(amd(wide, at(0, 0xff_0000_0000_0000)) && !amd(wide, at(0, 0xff_0000_0000_1000)));
        let last = "32 kernel at=2ffb code=0f01f0";
        let fetch = |address: u64| move |o: &mut Outcome| (o.end, o.rip) = (page(0x10, address), 0x2ffb);
        assert!(amd(last, fetch(0x3000)) && !amd(last, fetch(0x4000)));
    }

    #[test]
    fn amds_segment_loads_differ_in_named_ways_only() {
        // push gs with AC on a slot around 4 GiB, and on one that is only misaligned
        let push = |rsp: &str| format!("32 user code=0fa8 rsp={rsp} flags=40202");
        assert!(amd(&push("1"), ends(fault(SS))) && !amd(&push("4801"), ends(fault(SS))));
        // mov ss, eax with a null selector of RPL 3, and with one that isn't null
        assert!(amd("64 kernel code=8ed0 rax=3", ran(0x1402)) && !amd("64 kernel code=8ed0 rax=13", ran(0x1402)));
        // lar eax, ecx of a descriptor whose second half isn't there
        let lar = "64 kernel code=0f02c190 rcx=6ffc mem=6ff8:0f00004800860000";
        let stops = |at: u64| move |o: &mut Outcome| (o.end, o.rip) = (page(0, at), 0x1400);
        assert!(amd(lar, stops(0x7000)) && !amd(lar, stops(0x7008)) && !amd(lar, stops(0x6ff8)));
        // syscall in 32-bit code; sysretq to an address that isn't canonical, and to one that is but isn't there
        assert!(amd("32 user code=0f05", ran(0x5000)) && !amd("32 user code=0f0b", ran(0x5000)));
        assert!(amd("64 kernel code=480f07 rcx=800000000000", ran(0x5000)) && !amd("64 user code=480f07 rcx=1180", ran(0x5000)));
    }
}
