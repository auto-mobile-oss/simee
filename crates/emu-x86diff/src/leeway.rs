//! What the manuals leave to each CPU beyond an instruction's own undefined results ([`crate::undefined`]):
//! differences here are neither engine's mistake. Each rule names its case narrowly, so that nothing else
//! hides behind it, and the report counts how often each was used.

use emu_x86cpu::vector::{AC, BR, DB, GP, NP, PF, SS, TS};
use emu_x86dec::{Form, Insn, Mode, Op, Operand, Reg};

use crate::case::{Case, NAMES};
use crate::compare::Difference;
use crate::forms::{Group, group};
use crate::outcome::{End, Outcome};

/// Why these differences between two correct CPUs are possible, if they are.
pub fn leeway(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    if let Some(why) = system(case, first, second, differences) {
        return Some(why.into());
    }
    let (End::Vector { vector: a, address: at_a, .. }, End::Vector { vector: b, address: at_b, .. }) = (&first.end, &second.end) else {
        return None;
    };
    if first.rip != second.rip {
        return None;
    }
    let insns = case.instructions();
    let only = |names: &[&str]| differences.iter().all(|d| names.contains(&d.what.as_str()));
    // The manual's ENTER copies ESP after a push that moved only SP. A Xeon 8573C borrows from the upper half when SP
    // wraps; EPYCs don't.
    let enters = insns.iter().any(|i| i.form() == Form::Enterd_imm16_imm8);
    if case.mode == Mode::Bits16 && enters && only(&["rbp"]) && (first.gpr[5] ^ second.gpr[5]) & 0xffff == 0 {
        return Some("EBP's upper half after an enter on a 16-bit stack that wrapped".into());
    }
    let op = insns.iter().find(|i| i.pc() == first.rip)?.op();
    if !only(&["end"]) {
        // Neither manual says what is left behind by a fault halfway: the instruction starts over from the
        // registers it doesn't change until the end, RSP and RBP for ENTER and RSP for POPA.
        return match op {
            // A call to a bad target has pushed its return address on Intel's CPUs.
            Op::Enter | Op::Pusha | Op::Pushad | Op::Call if a == b && *a != 3 && only(&["memory"]) => {
                Some("what a push left below the stack before a fault".into())
            }
            Op::Popa | Op::Popad
                if a == b && *a != 3 && differences.iter().all(|d| d.what != "rsp" && NAMES.contains(&d.what.as_str())) =>
            {
                Some("the registers a popa loaded before it faulted".into())
            }
            _ => None,
        };
    }
    // "When the effective limit is FFFFFFFFH (4 GBytes), these accesses may or may not cause the indicated
    // exceptions. Behavior is implementation-specific" (SDM 3A 6.3).
    let wraps = |at: &Option<u64>| at.is_some_and(|at| !(0x10..0xffff_fff0).contains(&at));
    let limit = |v: &u8| [SS, GP].contains(v);
    if case.mode != Mode::Bits64 && (*a == PF && wraps(at_a) && limit(b) || *b == PF && wraps(at_b) && limit(a)) {
        return Some("an access that wraps around a 4 GiB segment".into());
    }
    // "Exceptions within each class are implementation-dependent and may vary from processor to processor"
    // (SDM 3A table 7-2, the faults on executing an instruction).
    let one_class = [BR, TS, NP, SS, GP, PF, AC];
    if !one_class.contains(a) || !one_class.contains(b) {
        return None;
    }
    if (*a == AC) != (*b == AC) {
        return Some("whether the alignment check or another fault of the same access comes first".into());
    }
    let two_reads = matches!(op, Op::Cmpsb | Op::Cmpsw | Op::Cmpsd | Op::Cmpsq | Op::Bound);
    two_reads.then(|| "which of an instruction's two reads faults first".into())
}

/// What KVM does in software, and what a change to 32-bit code leaves. `real` is the CPU's outcome.
fn system(case: &Case, real: &Outcome, ours: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    use Op::*;
    let insns = case.instructions();
    let has = |f: &dyn Fn(Op) -> bool| insns.iter().any(|i| f(i.op()));
    let (ran, trap) = (matches!(real.end, End::Vector { vector: 3, .. }), case.rflags & 1 << 8 != 0);
    let refused = |o: &Outcome| matches!(o.end, End::Vector { vector: GP, code: Some(0), .. });
    // Whether it may use the port at all is the CPU's own answer.
    if has(&|op| matches!(op, Insb | Insw | Insd | Outsb | Outsw | Outsd))
        && !(refused(real) && matches!(ours.end, End::Vector { vector: 3, .. }))
        && (insns.iter().any(|i| i.rep() || i.repne()) || !ran || trap || case.rflags & 1 << 18 != 0)
    {
        return Some("KVM does INS and OUTS in software: many at a time, and halfway before a fault");
    }
    if trap && has(&|op| matches!(op, Wbinvd | In | Out | Rdmsr | Wrmsr)) {
        return Some("KVM does it in software, without the single step");
    }
    if real.end == End::Hang && has(&|op| matches!(op, Lmsw | Mov)) && insns.iter().any(|i| i.op() == Lmsw || sets_control(i)) {
        return Some("the monitor can't save the registers with this CR0 or CR4");
    }
    // The CPU model has no LA57. A CPU that does asks 57 bits of a table's base and an MSR, whatever CR4 says (SDM 1 3.3.7.1).
    let wide = |at: u64| !emu_x86walk::is_canonical(at, false) && emu_x86walk::is_canonical(at, true);
    let written = case.gpr[2] << 32 | case.gpr[0] & 0xffff_ffff;
    if refused(ours) && !refused(real) {
        if has(&|op| matches!(op, Lgdt | Lidt)) {
            return Some("a table's base that is canonical with 57 bits");
        }
        if has(&|op| op == Wrmsr) && wide(written) {
            return Some("an address in an MSR that is canonical with 57 bits");
        }
        if has(&|op| matches!(op, Rdmsr | Wrmsr)) && matches!(case.gpr[1] as u32, 0 | 1 | 0xc000_0084) {
            return Some("KVM answers for the P5's MSRs 0 and 1, and takes any FMASK");
        }
    }
    let first = insns.first()?;
    let given = |i: &Insn| if let Some(Operand::Reg(r)) = i.operand(1) { case.gpr[r.full_register().number()] } else { 0 };
    if refused(ours) && matches!(first.operand(0), Some(Operand::Reg(Reg::CR8))) && given(first) >> 4 != 0 {
        return Some("KVM's shadow of CR8 has no reserved bits");
    }
    let loads_cr0 = insns.iter().any(|i| matches!(i.operand(0), Some(Operand::Reg(Reg::CR0))));
    if loads_cr0 && real.end != ours.end && (ours.end == End::Shutdown || real.end == End::Shutdown) {
        return Some("without paging or protection there is no monitor at the addresses it has");
    }
    // VME and PVI, MCE, UMIP, LA57, SMXE, PKE, CET, PKS, UINTR and LASS.
    const MORE: u64 = 0b11 | 1 << 6 | 1 << 11 | 1 << 12 | 1 << 14 | 1 << 22 | 1 << 23 | 1 << 24 | 1 << 25 | 1 << 27;
    if refused(ours) && matches!(first.operand(0), Some(Operand::Reg(Reg::CR4))) && given(first) & MORE != 0 {
        return Some("a bit of CR4 for something the CPU has and the model doesn't");
    }
    if has(&|op| op == Invpcid) && refused(ours) && ran {
        return Some("an address for INVPCID that is canonical with 57 bits");
    }
    if has(&|op| op == Wrmsr) && case.gpr[1] as u32 == 0xc000_0081 && case.gpr[0] as u32 != 0 && refused(ours) {
        return Some("the low half of STAR, which is reserved: a Xeon 6975P-C takes it, 8370C and 8573C don't");
    }
    let stack = matches!(real.end, End::Vector { vector: PF | SS, .. });
    if has(&|op| op == Call) && stack && refused(ours) && real.rip == ours.rip {
        return Some("whether a bad stack or a bad target of a call comes first");
    }
    let rf = differences.iter().all(|d| d.what == "flags") && (real.rflags ^ ours.rflags) == 1 << 16;
    if has(&|op| op == Wrmsr) && refused(real) && rf {
        return Some("KVM raises an MSR's #GP itself, sometimes without RF");
    }
    if case.mode == Mode::Bits16 && case.gpr[4] >> 16 != 0 {
        return Some("the monitor can't give 16-bit code the upper bits of ESP");
    }
    if only_a_stale_address(&insns, real, ours, differences) {
        return Some("CR2 after an int 14 is what an earlier case left");
    }
    let debug = insns.iter().any(|i| i.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_dr())));
    if debug && has(&|op| matches!(op, In | Out)) {
        return Some("KVM does ports in software, without their breakpoints");
    }
    if debug && insns.iter().any(|i| i.rep() || i.repne()) {
        return Some("a data breakpoint in a repeat comes after a group of iterations");
    }
    if debug && has(&|op| op == Syscall) && differences.iter().all(|d| d.what == "system registers") {
        return Some("DR6 after mov ss, syscall");
    }
    if has(&|op| op == Hlt) && case.rflags & 1 << 8 != 0 {
        return Some("KVM stops at HLT before its single step");
    }
    // Bits 63:32 are undefined after a change of mode (SDM 1 3.4.1.1).
    let long = |cs: u16| matches!(cs & !3, 0 | 0x08 | 0x30 | 0x90 | 0x0c);
    let only = |what: &str| !differences.is_empty() && differences.iter().all(|d| d.what == what);
    if case.mode == Mode::Bits64 && !long(real.selectors[1]) && only("rsp") && real.gpr[4] as u32 == ours.gpr[4] as u32 {
        return Some("RSP's upper half after a change to 32-bit code");
    }
    if case.mode != Mode::Bits64 && only("memory") && insns.iter().any(crate::forms::is_far) {
        return Some("RSP's upper half in a frame pushed from 32-bit code");
    }
    None
}

fn sets_control(insn: &Insn) -> bool {
    insn.op() == Op::Mov && matches!(insn.operand(0), Some(Operand::Reg(r)) if r.is_cr())
}

fn only_a_stale_address(insns: &[Insn], real: &Outcome, ours: &Outcome, differences: &[Difference]) -> bool {
    let vector = |o: &Outcome| if let End::Vector { vector, .. } = o.end { Some(vector) } else { None };
    let int = insns.iter().any(|i| i.op() == Op::Int && i.pc().wrapping_add(i.len() as u64) == real.rip);
    int && real.rip == ours.rip && vector(real) == Some(PF) && vector(ours) == Some(PF) && differences.iter().all(|d| d.what == "end")
}

/// System and segment instructions on AMD's CPUs, by what an EPYC 9V74 did.
fn amd_system(case: &Case, insn: &Insn, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    if format!("{:?}", insn.form()).starts_with("Pushd_") && differences.iter().all(|d| d.what == "memory") {
        return Some("a 32-bit PUSH of a segment writes all four bytes");
    }
    let far = matches!(insn.op(), Op::Lfs | Op::Lgs | Op::Lss | Op::Call | Op::Jmp);
    if far && format!("{:?}", insn.form()).ends_with("m1664") {
        return Some("REX.W doesn't widen a far pointer");
    }
    let (End::Vector { vector: a, .. }, End::Vector { vector: b, .. }) = (&first.end, &second.end) else { return None };
    let form = format!("{:?}", insn.form());
    let rf = |o: &Outcome| o.rflags & !(1 << 16);
    if a == b && *a == DB && differences.iter().all(|d| d.what == "flags") && rf(first) == rf(second) {
        return Some("RF in the frame of a trap halfway through a string instruction");
    }
    if case.mode == Mode::Bits16 && first.gpr[4] >> 32 != 0 {
        return Some("16-bit code keeps what the monitor had in RSP's upper bits");
    }
    if case.mode != Mode::Bits64 && matches!(insn.op(), Op::Syscall | Op::Sysret) && *b == 6 {
        return Some("SYSCALL and SYSRET outside 64-bit mode");
    }
    if insn.op() == Op::Wrmsr && *b == GP {
        return Some("STAR has a low half, and KVM asks nothing of SYSENTER's addresses");
    }
    if matches!(insn.op(), Op::Iret | Op::Iretd | Op::Iretq | Op::Retf) {
        return Some("far returns: more is read, in another order, all of an offset counts, and a null SS may have any RPL");
    }
    if matches!(insn.op(), Op::Lar | Op::Lsl) && *a == PF {
        return Some("LAR and LSL read 16 bytes of every system descriptor");
    }
    let to_segment = matches!(insn.operand(0), Some(Operand::Reg(Reg::ES | Reg::CS | Reg::SS | Reg::DS | Reg::FS | Reg::GS)));
    if form.starts_with("Pushd_") && to_segment {
        return Some("a 32-bit PUSH of a segment writes all four bytes");
    }
    if *a == PF && *b == PF && first.rip == second.rip && matches!(insn.op(), Op::Lds | Op::Les | Op::Lfs | Op::Lgs | Op::Lss | Op::Mov) {
        return Some("the accessed bit is set in one byte of a descriptor");
    }
    if insn.op() == Op::Sysenter && *a == 6 {
        return Some("no SYSENTER in long mode");
    }
    if insn.op() == Op::Sysretq && *b == GP {
        return Some("SYSRET leaves an address that isn't canonical to the next fetch");
    }
    if insn.op() == Op::Lmsw {
        return Some("KVM does LMSW in software");
    }
    if to_segment && insn.op() == Op::Pop {
        return Some("POP of a segment reads as many bytes as it moves the stack by");
    }
    if *a == DB && *b == DB && matches!(insn.operand(0), Some(Operand::Reg(Reg::SS))) {
        return Some("a second load of SS holds a trap too");
    }
    if insn.op() == Op::Int1 && first.rip.wrapping_add(insn.len() as u64) == second.rip {
        return Some("KVM delivers INT1 as a fault");
    }
    let null_stack = matches!(insn.operand(0), Some(Operand::Reg(Reg::SS))) || insn.op() == Op::Lss;
    if case.kernel
        && null_stack
        && *b == GP
        && matches!(second.end, End::Vector { code: Some(0), .. })
        && (*a != GP || first.rip != second.rip)
    {
        return Some("a null SS may have any RPL");
    }
    if matches!(insn.op(), Op::Iret | Op::Iretd | Op::Iretq) && *a == PF && *b == PF {
        return Some("the order IRET reads its frame in");
    }
    None
}

/// The same where the real CPU is AMD's: the model is an Intel CPU, and these are not like one. Each was seen on an
/// EPYC 9V74 or 9V45 and not on a Xeon 6975P-C.
pub fn on_amd(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    leeway(case, first, second, differences).or_else(|| {
        let insns = case.instructions();
        let why = insns.iter().find_map(|insn| amd_differs(case, insn));
        let system = |insn| amd_system(case, insn, first, second, differences);
        let why = why.or_else(|| insns.iter().find_map(system));
        let why = why.or_else(|| amd_keeps_upper_halves(case, &insns, first, second, differences));
        let why = why.or_else(|| {
            let last = insns.iter().find(|i| i.pc() == first.rip)?;
            if amd_checks_the_offset(case, last, first) {
                return Some("an offset in FS or GS that isn't canonical itself");
            }
            amd_faults_differently(case, last, first, second, differences)
        });
        why.map(|why| format!("AMD: {why}"))
    })
}

/// Instructions that do something else on an AMD CPU.
fn amd_differs(case: &Case, insn: &Insn) -> Option<&'static str> {
    let bytes = case.code.get((insn.pc() - case.at) as usize..).unwrap_or_default();
    let is_prefix = |b: &&u8| matches!(**b, 0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3);
    let prefixes = bytes.iter().take_while(is_prefix).count();
    let (prefixes, rest) = bytes.split_at(prefixes);
    let rex = rest.first().copied().filter(|b| case.mode == Mode::Bits64 && b & 0xf0 == 0x40);
    let opcode = &rest[usize::from(rex.is_some())..];
    match insn.op() {
        // Intel forces near branches to 64 bits; AMD honors 66H and truncates RIP to 16.
        _ if case.mode == Mode::Bits64 && prefixes.contains(&0x66) && insn.ends_block() && group(insn) == Group::Integer => {
            Some("a near branch with a 66 prefix in 64-bit mode")
        }
        // PREFETCH and PREFETCHW take memory only; a reserved NOP to Intel.
        Op::Reservednop if opcode.starts_with(&[0x0f, 0x0d]) => Some("0F 0D with a register is #UD"),
        // NOP is XCHG with rAX, which REX.B makes another register's.
        Op::Pause if rex.is_some_and(|b| b & 1 != 0) => Some("F3 90 with REX.B exchanges"),
        Op::Loope | Op::Loopne if prefixes.iter().any(|p| matches!(p, 0xf2 | 0xf3)) => Some("LOOPE and LOOPNE with a repeat prefix"),
        // With a 16-bit operand size it still reads 32 bits.
        Op::Movsxd if matches!(insn.operand(0), Some(Operand::Reg(r)) if r.size() == 2) => Some("MOVSXD to 16 bits reads 32"),
        // They decode no ModRM byte or don't look at it: #UD before any fault of the operand.
        Op::Ud0 | Op::Ud1 => Some("UD0 and UD1 before their operand's faults"),
        _ => None,
    }
}

/// A repeated string instruction with 32-bit addresses writes RCX, RSI and RDI as 32-bit registers on Intel's CPUs,
/// even when it repeats 0 times. AMD's leave a register it had nothing to do to as it was.
fn amd_keeps_upper_halves(
    case: &Case,
    insns: &[Insn],
    first: &Outcome,
    second: &Outcome,
    differences: &[Difference],
) -> Option<&'static str> {
    use Op::*;
    let string = |op| {
        matches!(op, Movsb | Movsw | Movsd | Movsq | Stosb | Stosw | Stosd | Stosq | Lodsb | Lodsw | Lodsd | Lodsq)
            || matches!(op, Cmpsb | Cmpsw | Cmpsd | Cmpsq | Scasb | Scasw | Scasd | Scasq)
    };
    let short = |i: &Insn| string(i.op()) && (i.rep() || i.repne()) && i.mem().is_some_and(|m| m.addr_size == 4);
    let registers = differences.iter().all(|d| matches!(d.what.as_str(), "rcx" | "rsi" | "rdi"));
    let low = [1, 6, 7].iter().all(|&n| first.gpr[n] as u32 == second.gpr[n] as u32);
    let found = case.mode == Mode::Bits64 && registers && low && insns.iter().any(short);
    found.then_some("the upper halves of a repeated string instruction's 32-bit registers")
}

/// Faults of the instruction that both engines stopped at.
fn amd_faults_differently(
    _case: &Case,
    insn: &Insn,
    first: &Outcome,
    second: &Outcome,
    differences: &[Difference],
) -> Option<&'static str> {
    let (End::Vector { vector: a, .. }, End::Vector { vector: b, .. }) = (&first.end, &second.end) else { return None };
    if first.rip != second.rip {
        return None;
    }
    // A trap between two iterations (TF) shows them as a fault does.
    let between = |v: &u8| [DB, SS, GP, PF].contains(v);
    let only = |what: &str| differences.iter().all(|d| d.what == what);
    match insn.op() {
        // Intel restores EFLAGS (SDM 2B, REP); AMD leaves those of the last iteration done.
        Op::Cmpsb | Op::Cmpsw | Op::Cmpsd | Op::Cmpsq | Op::Scasb | Op::Scasw | Op::Scasd | Op::Scasq if between(a) && only("flags") => {
            Some("the flags halfway through a repeated compare")
        }
        _ if [a, b].iter().any(|v| ![SS, GP, PF].contains(v)) => None,
        Op::Call if only("end") => Some("which of a call's faults comes first"),
        Op::Cmpxchg16b if only("end") => Some("which of cmpxchg16b's faults comes first"),
        _ => None,
    }
}

/// An offset in FS or GS that isn't canonical is #GP before the base is added, which may make it so. Whatever the
/// other engine did with the access, it went on from there.
fn amd_checks_the_offset(case: &Case, insn: &Insn, first: &Outcome) -> bool {
    if case.mode != Mode::Bits64 || !matches!(first.end, End::Vector { vector: GP, .. }) {
        return false;
    }
    let Some(based) = insn.mem().filter(|m| matches!(m.seg, Reg::FS | Reg::GS)) else { return false };
    let offset = based.offset(|r| {
        let whole = if r.is_gpr() { first.gpr[r.full_register().number()] } else { 0 };
        if r.size() == 4 { whole & 0xffff_ffff } else { whole }
    });
    // A bit test's register operand moves it by whole operands, up or down.
    let offset = match (insn.op(), insn.operand(1)) {
        (Op::Bt | Op::Bts | Op::Btr | Op::Btc, Some(Operand::Reg(r))) => {
            let unused = 64 - 8 * r.size() as u32;
            let bit = (first.gpr[r.full_register().number()] << unused) as i64 >> unused;
            offset.wrapping_add((bit.div_euclid(8 * r.size() as i64) * r.size() as i64) as u64)
        }
        _ => offset,
    };
    let last = offset.wrapping_add(u64::from(based.size.max(1)) - 1);
    [offset, last].iter().any(|&at| !emu_x86walk::is_canonical(at, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::compare;

    fn why(case: &str, a: End, b: End, change: impl Fn(&mut Outcome)) -> Option<String> {
        let case: Case = case.parse().expect("a case");
        let first = Outcome { rip: case.at, ..Outcome::only(a) };
        let mut second = Outcome { rip: case.at, ..Outcome::only(b) };
        change(&mut second);
        leeway(&case, &first, &second, &compare(&case, &first, &second))
    }

    fn fault(vector: u8, address: u64) -> End {
        End::Vector { vector, code: Some(0), address: (vector == PF).then_some(address) }
    }

    #[test]
    fn only_what_the_manual_names_is_let_through() {
        let same = |_: &mut Outcome| {};
        // mov eax, [ffffffff]: only outside 64-bit mode, and only at the end of the 4 GiB.
        assert!(why("32 user code=a1ffffffff", fault(PF, 0xffff_ffff), fault(GP, 0), same).is_some());
        assert!(why("32 user code=a100000100", fault(PF, 0x10000), fault(GP, 0), same).is_none());
        assert!(why("64 user code=8b00", fault(PF, 0), fault(GP, 0), same).is_none());
        // cmpsd reads two operands; mov eax, [rax] one, whose fault has one address.
        assert!(why("64 user code=a7", fault(PF, 0), fault(PF, 1), same).is_some());
        assert!(why("64 user code=8b00", fault(PF, 0), fault(PF, 1), same).is_none());
        assert!(why("64 user code=8b00", fault(AC, 0), fault(PF, 1), same).is_some());
        // Not a fault against none.
        let ran = End::Vector { vector: 3, code: None, address: None };
        assert!(why("64 user code=a7", ran.clone(), fault(PF, 1), same).is_none());
        // enter; popa
        let wrote = |o: &mut Outcome| o.writes = vec![(0x47f0, vec![1])];
        assert!(why("64 user code=c8000001", fault(PF, 0), fault(PF, 0), wrote).is_some());
        assert!(why("64 user code=8900", fault(PF, 0), fault(PF, 0), wrote).is_none());
        assert!(why("64 user code=ff10", fault(GP, 0), fault(GP, 0), wrote).is_some());
        assert!(why("16 user code=66c8000100", ran.clone(), ran.clone(), |o| o.gpr[5] = 0xffff_0000).is_some());
        assert!(why("16 user code=66c8000100", ran.clone(), ran.clone(), |o| o.gpr[5] = 1).is_none());
        assert!(why("32 user code=61", fault(PF, 0), fault(PF, 0), |o| o.gpr[7] = 1).is_some());
        assert!(why("32 user code=61", fault(PF, 0), fault(PF, 0), |o| o.gpr[4] = 1).is_none());
        assert!(why("32 user code=61", ran.clone(), ran, |o| o.gpr[7] = 1).is_none());
    }

    #[test]
    fn amds_own_ways_are_let_through_only_on_amd() {
        let why = |case: &str, vectors: (u8, u8), change: fn(&mut Outcome)| {
            let case: Case = case.parse().expect("a case");
            let end = |vector| End::Vector { vector, code: None, address: None };
            let first = Outcome { rip: case.at, gpr: case.gpr, ..Outcome::only(end(vectors.0)) };
            let mut second = Outcome { end: end(vectors.1), ..first.clone() };
            change(&mut second);
            let differences = compare(&case, &first, &second);
            assert!(!differences.is_empty());
            assert!(leeway(&case, &first, &second, &differences).is_none());
            on_amd(&case, &first, &second, &differences).is_some()
        };
        let rsp: fn(&mut Outcome) = |o| o.gpr[4] += 1;
        let flags: fn(&mut Outcome) = |o| o.rflags |= 1;
        let same: fn(&mut Outcome) = |_| {};
        // ret, with 66 and without, and in 32-bit code
        assert!(why("64 user code=66c3", (14, 14), rsp) && !why("64 user code=c3", (14, 14), rsp));
        assert!(!why("32 user code=66c3", (14, 14), rsp));
        assert!(why("64 user code=480f0dc1", (6, 3), same));
        assert!(why("64 user code=0f0dc1", (6, 3), same) && !why("64 user code=0f1ec1", (6, 3), same));
        assert!(why("64 user code=f34190", (3, 3), rsp) && !why("64 user code=f390", (3, 3), rsp));
        assert!(why("64 user code=f3e010", (3, 3), rsp) && !why("64 user code=e010", (3, 3), rsp));
        // repne scasb that faulted, and one that ran
        assert!(why("64 user code=f2ae", (14, 14), flags) && !why("64 user code=f2ae", (3, 3), flags));
        assert!(why("64 user code=f2ae", (1, 1), flags) && !why("64 user code=f2ae", (14, 14), rsp));
        // mov al, fs:[rax] and ds:[rax]
        assert!(why("64 user code=648a00 rax=7ffffffffffffff", (13, 14), same));
        assert!(!why("64 user code=8a00 rax=7ffffffffffffff", (13, 14), same));
        assert!(!why("64 user code=648a00 rax=7fff", (13, 14), same));
        // The same where the other engine's access was a good one, and where it was the CPU's that was.
        assert!(why("64 user code=648a00 rax=7ffffffffffffff", (13, 3), |o| o.rip += 3));
        assert!(!why("64 user code=648a00 rax=7ffffffffffffff", (3, 13), same));
        // repne stosq [edi], and [rdi]
        let upper: fn(&mut Outcome) = |o| o.gpr[7] ^= 1 << 32;
        assert!(why("64 user code=67f24fab", (3, 3), upper) && !why("64 user code=f24fab", (3, 3), upper));
        assert!(!why("64 user code=67f24fab", (3, 3), |o| o.gpr[7] ^= 1));
        // btc fs:[rdi+0x1c], rdi, whose bit offset reaches below the upper half
        assert!(why("64 kernel code=64480fbb7f1c rdi=ffff800000000000", (13, 14), same));
        assert!(!why("64 kernel code=64480fbb7f1c rdi=4000", (13, 14), same));
    }
}
