//! What the manuals leave to each CPU beyond an instruction's own undefined results ([`crate::undefined`]):
//! differences here are neither engine's mistake. Each rule names its case narrowly, so that nothing else
//! hides behind it, and the report counts how often each was used.

use std::collections::BTreeMap;

use emu_x86cpu::vector::{AC, BR, DB, GP, NP, PF, SS, TS};
use emu_x86dec::{Feature, Form, Insn, Mode, Op, Operand, Reg};

use crate::case::{Case, MXCSR, NAMES};
use crate::compare::Difference;
use crate::forms::{Group, group};
use crate::outcome::{End, Outcome};

/// Why these differences between two correct CPUs are possible, if they are.
pub fn leeway(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    let (End::Vector { vector: a, address: at_a, .. }, End::Vector { vector: b, address: at_b, .. }) = (&first.end, &second.end) else {
        return None;
    };
    let insns = case.instructions();
    // "When the effective limit is FFFFFFFFH (4 GBytes), these accesses may or may not cause the indicated
    // exceptions. Behavior is implementation-specific" (SDM 3A 6.3).
    let around = |o: &Outcome, v: u8| {
        let insn =
            insns.iter().find(|i| i.pc() == o.rip).filter(|i| case.mode != Mode::Bits64 && [SS, GP].contains(&v) && is_state(i.op()));
        insn.and_then(|i| Some(offset(i, o)? + u64::from(i.mem()?.size) > 1 << 32)) == Some(true)
    };
    if first.rip != second.rip {
        return (around(first, *a) || around(second, *b)).then(|| "an access that wraps around a 4 GiB segment".into());
    }
    let only = |names: &[&str]| differences.iter().all(|d| names.contains(&d.what.as_str()));
    // The manual's ENTER copies ESP after a push that moved only SP. A Xeon 8573C borrows from the upper half when SP
    // wraps; EPYCs don't.
    let enters = insns.iter().any(|i| i.form() == Form::Enterd_imm16_imm8);
    if case.mode == Mode::Bits16 && enters && only(&["rbp"]) && (first.gpr[5] ^ second.gpr[5]) & 0xffff == 0 {
        return Some("EBP's upper half after an enter on a 16-bit stack that wrapped".into());
    }
    let insn = insns.iter().find(|i| i.pc() == first.rip)?;
    let op = insn.op();
    let is_80_bits = insn.mem().is_some_and(|m| m.size == 10);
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
            // How far it was when the operand turned out to wrap around its 4 GiB segment.
            _ if a == b && around(first, *a) && differences.iter().all(|d| !NAMES.contains(&d.what.as_str())) => {
                Some("what moved of the x87's state before the fault of an operand that wraps around a 4 GiB segment".into())
            }
            // The mantissa and the rest are two stores.
            Op::Fstp | Op::Fbstp if is_80_bits && a == b && [SS, GP, PF].contains(a) && only(&["memory"]) => {
                Some("what an 80-bit store left before a fault".into())
            }
            _ => None,
        };
    }
    let most = if is_state(op) { 512 } else { 16 };
    let wraps = |at: &Option<u64>| at.is_some_and(|at| !(16..(1 << 32) - 16).contains(&at)) || around(first, *a) || around(second, *b);
    let limit = |v: &u8| [SS, GP].contains(v);
    if case.mode != Mode::Bits64 && (*a == PF && wraps(at_a) && limit(b) || *b == PF && wraps(at_b) && limit(a)) {
        return Some("an access that wraps around a 4 GiB segment".into());
    }
    // Neither manual says where the end of an operand is that 16-bit addresses leave no room for: past 64 KiB, or at 0.
    let several = most == 512 || is_80_bits || op == Op::Maskmovdqu;
    let past = insn.mem().filter(|m| m.addr_size == 2).zip(offset(insn, first)).is_some_and(|(m, at)| at + u64::from(m.size) > 1 << 16);
    if several && past && a != b && [SS, GP, PF].contains(a) && [SS, GP, PF].contains(b) {
        return Some("an x87 or maskmovdqu operand that wraps around 64 KiB".into());
    }
    if let (PF, PF, Some(at_a), Some(at_b)) = (*a, *b, at_a, at_b)
        && several
        && (0x1_0000 - most..=0x1_0000).contains(&at_a.abs_diff(*at_b))
    {
        return Some("an x87 or maskmovdqu operand that wraps around 64 KiB".into());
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

/// The same where the real CPU is AMD's: the model is an Intel CPU, and these are not like one. Each was seen on an
/// EPYC 9V74 or 9V45 and not on a Xeon 6975P-C.
pub fn on_amd(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    leeway(case, first, second, differences).or_else(|| {
        let insns = case.instructions();
        let why = insns.iter().find_map(|insn| amd_differs(case, insn));
        let why = why.or_else(|| amd_keeps_upper_halves(case, &insns, first, second, differences));
        let why = why.or_else(|| zen5_copies_old_bytes(case, &insns, first, differences));
        let why = why.or_else(|| amd_vectors(case, &insns, first, second, differences));
        let why = why.or_else(|| {
            let last = insns.iter().find(|i| i.pc() == first.rip)?;
            if amd_checks_the_offset(case, last, first) {
                return Some("an offset in FS or GS that isn't canonical itself");
            }
            amd_faults_differently(last, first, second, differences)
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

/// An EPYC 9V45 (family 1AH) copies bytes the copy itself should have replaced, in a forward REP MOVS with 16-bit
/// addresses onto its own source, when the upper half of EDI isn't 0, which the address doesn't use. The manuals'
/// one element at a time gives the model's answer, as an EPYC 9V74 does: here it is the CPU that is wrong.
fn zen5_copies_old_bytes(case: &Case, insns: &[Insn], first: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    let copies = |i: &Insn| matches!(i.op(), Op::Movsb | Op::Movsw | Op::Movsd) && (i.rep() || i.repne());
    let short = |i: &Insn| i.mem().is_some_and(|m| m.addr_size == 2);
    let ahead = (first.gpr[7] as u16).wrapping_sub(first.gpr[6] as u16);
    let overlaps = (1..0x1000).contains(&ahead) && first.gpr[7] as u32 >> 16 != 0;
    let found = case.mode != Mode::Bits64
        && overlaps
        && first.rflags & emu_x86cpu::rflags::DF == 0
        && differences.iter().all(|d| d.what == "memory")
        && insns.iter().any(|i| copies(i) && short(i));
    found.then_some("a 16-bit rep movs onto its own source with EDI's upper half set")
}

/// Faults of the instruction that both engines stopped at.
fn amd_faults_differently(insn: &Insn, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<&'static str> {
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

/// The instructions that save or load the x87's whole state or environment, alone or with SSE's.
fn is_state(op: Op) -> bool {
    use Op::{Fldenv, Fnsave, Fnstenv, Frstor, Fxrstor, Fxrstor64, Fxsave, Fxsave64};
    matches!(op, Fldenv | Fnsave | Fnstenv | Frstor | Fxrstor | Fxrstor64 | Fxsave | Fxsave64)
}

/// The offset of the memory operand of the instruction that `end` stopped at.
fn offset(insn: &Insn, end: &Outcome) -> Option<u64> {
    let value = |r: Reg| if r.is_gpr() { end.gpr[r.full_register().number()] } else { 0 };
    Some(insn.mem()?.offset(|r| if r.size() == 8 { value(r) } else { value(r) & ((1 << (8 * r.size())) - 1) }))
}

/// SSE, MMX and x87.
fn amd_vectors(case: &Case, insns: &[Insn], first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    let saves = |i: &Insn| matches!(i.op(), Op::Fnstenv | Op::Fnsave | Op::Fxsave | Op::Fxsave64);
    let saved = insns.iter().filter(|i| saves(i)).count();
    // Of two that ended differently, the memory isn't compared.
    if saved > 0 && differences.iter().any(|d| d.what == "memory" || d.what == "end") {
        // Which bytes differ: a run no longer than from the opcode to the MXCSR mask for each instruction that saves them.
        let bytes = |o: &Outcome| -> BTreeMap<u64, u8> { o.writes.iter().flat_map(|(at, b)| (*at..).zip(b.iter().copied())).collect() };
        let (a, b) = (bytes(first), bytes(second));
        let mut differ: Vec<u64> = a.keys().chain(b.keys()).copied().filter(|at| a.get(at) != b.get(at)).collect();
        differ.sort_unstable();
        let (mut runs, mut start) = (0, None);
        for at in differ {
            if start.is_none_or(|start| at - start >= 25) {
                (runs, start) = (runs + 1, Some(at));
            }
        }
        // Something else only if a later instruction could have read those bytes.
        let read = insns.iter().skip_while(|i| !saves(i)).skip(1).any(|i| i.mem().is_some_and(|m| m.size > 0));
        let short = (1..=saved).contains(&runs) && (read || differences.iter().all(|d| d.what == "memory"));
        if short {
            return Some("the pointers that fnstenv saves after any instruction, selectors too, or fxsave's MXCSR mask");
        }
    }
    let (End::Vector { vector: a, .. }, End::Vector { vector: b, .. }) = (&first.end, &second.end) else { return None };
    // What follows is about the instruction that the CPU stopped at.
    let insn = insns.iter().find(|i| i.pc() == first.rip);
    let faulted = [SS, GP, PF, AC].contains(a);
    if let Some(insn) = insn.filter(|_| faulted) {
        let of_mmx = insn.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_mm()));
        let x87 = matches!(insn.op(), Op::Fst | Op::Fstp | Op::Fist | Op::Fistp | Op::Fisttp | Op::Fbstp);
        let (size, bits) = insn.mem().map_or((0, 64), |m| (m.size, 8 * u32::from(m.addr_size)));
        // In the arithmetic of addresses.
        let less = |x: u64, y: u64| x.wrapping_sub(y) & u64::MAX >> (64 - bits) < size.into();
        let near = |x: Option<u64>, y: Option<u64>| x.zip(y).is_some_and(|(x, y)| less(x, y) || less(y, x));
        // The registers themselves, whichever is on top.
        let mm = |o: &Outcome, n: usize| {
            let top = usize::from(o.fpu.0[3] >> 3 & 7);
            <[u8; 10]>::try_from(&o.fpu.0[32 + 16 * ((n + 8 - top) % 8)..][..10]).expect("10 bytes")
        };
        let only_the_top = differences.iter().all(|d| d.what == "fsw" || d.what == "ftw" || d.what.starts_with("st"))
            && (0..8).all(|n| mm(first, n) == mm(second, n));
        if let (End::Vector { address: x, .. }, End::Vector { address: y, .. }) = (&first.end, &second.end)
            && is_state(insn.op())
            && first.rip == second.rip
            && differences.iter().all(|d| d.what == "end")
            && (*a == PF && *b == PF && near(*x, *y) || a != b && [SS, GP, PF].contains(b))
        {
            return Some("which fault of an operand of the x87's whole state comes first");
        }
        if of_mmx && first.end == second.end && only_the_top {
            return Some("an MMX store that faults leaves the x87 as it was");
        }
        if x87 && first.rip != second.rip {
            return Some("an x87 store that an exception holds back checks its operand");
        }
        // "Exceptions associated with addressing memory" for bytes that aren't stored are "implementation dependent"
        // (SDM 2B, MASKMOVDQU).
        if insn.op() == Op::Maskmovdqu && differences.iter().all(|d| d.what == "end") {
            return Some("a maskmovdqu looks at its two halves in another order");
        }
        if *a == AC && size >= 8 && group(insn) != Group::X87 {
            return Some("the alignment check of an operand that needn't be aligned");
        }
    }
    let mxcsr = |o: &Outcome| u32::from_le_bytes(std::array::from_fn(|i| o.fpu.0[MXCSR + i]));
    let refuser = insns.iter().find(|i| i.pc() == second.rip);
    // Intel's are "Type 4", like other SSE instructions (SDM 2B, SHA1MSG1): #GP for a misaligned operand, whatever else is
    // wrong with it. AES's are that on both.
    let misaligned = |i: &Insn| {
        let base = i.mem().map_or(0, |m| {
            if m.seg == Reg::FS {
                case.fs_base
            } else if m.seg == Reg::GS {
                case.gs_base
            } else {
                0
            }
        });
        offset(i, second).is_some_and(|at| base.wrapping_add(at) & 15 != 0)
    };
    if *b == GP && refuser.is_some_and(|i| i.form().cpuid_features().contains(&Feature::SHA) && misaligned(i)) {
        return Some("an operand of SHA needn't be aligned");
    }
    let refused = refuser.is_some_and(|i| matches!(i.op(), Op::Ldmxcsr | Op::Fxrstor | Op::Fxrstor64));
    (*b == GP && refused && mxcsr(first) & 1 << 17 != 0).then_some("MXCSR has a bit 17, for misaligned operands")
}

/// An offset in FS or GS that isn't canonical is #GP before the base is added, which may make it so. Whatever the
/// other engine did with the access, it went on from there.
fn amd_checks_the_offset(case: &Case, insn: &Insn, first: &Outcome) -> bool {
    if case.mode != Mode::Bits64 || !matches!(first.end, End::Vector { vector: GP, .. }) {
        return false;
    }
    let Some(based) = insn.mem().filter(|m| matches!(m.seg, Reg::FS | Reg::GS)) else { return false };
    let Some(offset) = offset(insn, first) else { return false };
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
    fn operands_of_the_x87_that_wrap_are_let_through() {
        let same = |_: &mut Outcome| {};
        // fstp tbyte [di]; fstp qword [di]
        assert!(why("16 user code=db3d rdi=fff8", fault(PF, 0), fault(PF, 0x10000), same).is_some());
        assert!(why("16 user code=db3d rdi=fff8", fault(PF, 0), fault(PF, 0x8000), same).is_none());
        assert!(why("16 user code=dd1d rdi=fff8", fault(PF, 0), fault(PF, 0x10000), same).is_none());
        // Half of an 80-bit store, and of a 64-bit one.
        let wrote = |o: &mut Outcome| o.writes = vec![(0x47f0, vec![1])];
        assert!(why("64 user code=db38", fault(PF, 0), fault(PF, 0), wrote).is_some());
        assert!(why("64 user code=dd1b", fault(PF, 0), fault(PF, 0), wrote).is_none());
    }

    #[test]
    fn amds_vectors_are_let_through_only_on_amd() {
        let why = |case: &str, ends: (End, End), change: fn(&mut Outcome)| {
            let case: Case = case.parse().expect("a case");
            let mut first = Outcome { rip: case.at, gpr: case.gpr, ..Outcome::only(ends.0) };
            first.fpu.0[3] = 2 << 3;
            first.fpu.0[32] = 1;
            let mut second = Outcome { end: ends.1, ..first.clone() };
            change(&mut second);
            let differences = compare(&case, &first, &second);
            assert!(!differences.is_empty() && leeway(&case, &first, &second, &differences).is_none());
            on_amd(&case, &first, &second, &differences).is_some()
        };
        let ran = || End::Vector { vector: 3, code: None, address: None };
        let same: fn(&mut Outcome) = |_| {};
        let on: fn(&mut Outcome) = |o| o.rip += 4;
        // fnstenv [rax]: 25 bytes that differ, and more.
        assert!(why("64 user code=d930", (ran(), ran()), |o| o.writes = vec![(0x4000, vec![1]), (0x4018, vec![1])]));
        assert!(!why("64 user code=d930", (ran(), ran()), |o| o.writes = vec![(0x4000, vec![1]), (0x4019, vec![1])]));
        // Two of them, and a fld tbyte [rax] that may have read what one saved.
        assert!(why("64 user code=d930d930", (ran(), ran()), |o| o.writes = vec![(0x4000, vec![1]), (0x4019, vec![1])]));
        let loaded: fn(&mut Outcome) = |o| (o.writes, o.fpu.0[32]) = (vec![(0x4000, vec![1])], 7);
        assert!(why("64 user code=d930db28", (ran(), ran()), loaded) && !why("64 user code=db28d930", (ran(), ran()), loaded));
        assert!(!why("64 user code=d938", (ran(), ran()), |o| o.writes = vec![(0x4000, vec![1])]));
        // fnsave [rdi]; frstor [rcx]; fadd dword [rax]: what was saved, read back as a status word, is an exception that waits.
        let saved: fn(&mut Outcome) = |o| o.writes = vec![(0x4000, vec![1])];
        assert!(why("64 user code=dd37dd21d800", (fault(16, 0), fault(PF, 0)), saved));
        assert!(!why("64 user code=dd37dd21d800", (fault(16, 0), fault(PF, 0)), same));
        assert!(!why("64 user code=dd21d800dd37", (fault(16, 0), fault(PF, 0)), saved));
        // Its first byte's fault or its last's, and another's.
        assert!(
            why("64 user code=d930", (fault(PF, 0), fault(PF, 27)), same) && !why("64 user code=d930", (fault(PF, 0), fault(PF, 28)), same)
        );
        // movntq [rax], mm0 and movntps [rax], xmm0: TOP from 2 to 0, and ST0 with it.
        let entered: fn(&mut Outcome) = |o| {
            o.fpu.0[3] = 0;
            o.fpu.0[32] = 0;
            o.fpu.0[32 + 16 * 2] = 1;
        };
        assert!(why("64 user code=0fe700", (fault(PF, 0), fault(PF, 0)), entered));
        assert!(!why("64 user code=0f2b00", (fault(PF, 0), fault(PF, 0)), entered));
        // fst qword [rax] and fld qword [rax]
        assert!(why("64 user code=dd10", (fault(PF, 0), ran()), on) && !why("64 user code=dd00", (fault(PF, 0), ran()), on));
        // movups xmm0, [rax]; fld qword [rax]
        assert!(why("64 user code=0f1000", (fault(AC, 0), ran()), on) && !why("64 user code=dd00", (fault(AC, 0), ran()), on));
        // sha256rnds2 xmm0, [rax]; aesenc xmm0, [rax]: misaligned or not, and with FS's base
        assert!(why("64 user code=0f38cb00 rax=4001", (ran(), fault(GP, 0)), same));
        assert!(why("64 user code=0f38cb00 rax=4001", (fault(PF, 0x4001), fault(GP, 0)), same));
        assert!(why("64 user code=640f38cb00 rax=4000 fsbase=8", (ran(), fault(GP, 0)), same));
        assert!(!why("64 user code=0f38cb00 rax=4000", (ran(), fault(GP, 0)), same));
        assert!(!why("64 user code=660f38dc00 rax=4001", (ran(), fault(GP, 0)), same));
        // ldmxcsr [rax], with bit 17 and without
        assert!(!why("64 user code=0fae10", (ran(), fault(GP, 0)), same));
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
        // rep movsd es:[di], ds:[si]: with the upper half of EDI and without, onto what it has read, a register, and 32-bit addresses
        let wrote: fn(&mut Outcome) = |o| o.writes = vec![(0x4e98, vec![1])];
        assert!(why("16 user code=f366a5 rsi=4e08 rdi=14e40", (3, 3), wrote));
        assert!(!why("16 user code=f366a5 rsi=4e08 rdi=4e40", (3, 3), wrote));
        assert!(!why("16 user code=f366a5 rsi=14e40 rdi=14e08", (3, 3), wrote));
        assert!(!why("16 user code=f366a5 rsi=4e08 rdi=14e40", (3, 3), rsp));
        assert!(!why("32 user code=f3a5 rsi=4e08 rdi=14e40", (3, 3), wrote));
        // btc fs:[rdi+0x1c], rdi, whose bit offset reaches below the upper half
        assert!(why("64 kernel code=64480fbb7f1c rdi=ffff800000000000", (13, 14), same));
        assert!(!why("64 kernel code=64480fbb7f1c rdi=4000", (13, 14), same));
    }
}
