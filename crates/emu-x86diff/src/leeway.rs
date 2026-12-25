//! What the manuals leave to each CPU beyond an instruction's own undefined results ([`crate::undefined`]):
//! differences here are neither engine's mistake. Each rule names its case narrowly, so that nothing else
//! hides behind it, and the report counts how often each was used.

use emu_x86cpu::rflags;
use emu_x86cpu::vector::{AC, DB, GP, PF, SS};
use emu_x86dec::{Form, Insn, Mode, Op, Operand, Reg};

use crate::accesses::{self, Access, accesses, is_pushed, prefixes};
use crate::case::{Case, NAMES};
use crate::compare::{Difference, changed, compare};
use crate::forms::{Group, group};
use crate::outcome::{End, Outcome};

/// Why these differences between two correct CPUs are possible, if they are.
pub fn leeway(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    let (End::Vector { vector: a, .. }, End::Vector { vector: b, .. }) = (&first.end, &second.end) else {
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
    let halves = |o: &Outcome| (o.gpr[5] as u16, (o.gpr[5] >> 16) as u16);
    let ((low_a, up_a), (low_b, up_b)) = (halves(first), halves(second));
    if case.mode == Mode::Bits16 && enters && only(&["rbp"]) && low_a == low_b && matches!(up_a.wrapping_sub(up_b), 1 | 0xffff) {
        return Some("EBP's upper half after an enter on a 16-bit stack that wrapped".into());
    }
    let insn = insns.iter().find(|i| i.pc() == first.rip)?;
    if !only(&["end"]) {
        // Neither manual says what is left behind by a fault halfway: the instruction starts over from the
        // registers it doesn't change until the end, RSP and RBP for ENTER and RSP for POPA.
        return match insn.op() {
            // A call to a bad target has pushed its return address on Intel's CPUs.
            Op::Enter | Op::Pusha | Op::Pushad | Op::Call
                if a == b
                    && *a != 3
                    && only(&["memory"])
                    && changed(case, first, second).into_iter().all(|at| is_pushed(case, insn, first, at)) =>
            {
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
    if !only_ends_differ(case, first, second) {
        return None;
    }
    let all = accesses(case, insn, first);
    // Whether one of the accesses can raise both.
    let of_one = |a: &Access| {
        let faults = a.faults(case, first);
        faults.contains(&first.end) && faults.contains(&second.end)
    };
    if all.iter().any(|a| a.wraps(case, first) && of_one(a)) {
        return Some("an access that wraps around a 4 GiB segment".into());
    }
    // "Exceptions within each class are implementation-dependent and may vary from processor to processor"
    // (SDM 3A table 7-2, the faults on executing an instruction).
    if (*a == AC) != (*b == AC) && all.iter().any(of_one) {
        return Some("whether the alignment check or another fault of the same access comes first".into());
    }
    let two_reads = matches!(insn.op(), Op::Cmpsb | Op::Cmpsw | Op::Cmpsd | Op::Cmpsq | Op::Bound);
    (two_reads && can_raise_both(case, first, second, &all, &[])).then(|| "which of an instruction's two reads faults first".into())
}

/// Whether nothing but the way they ended differs. [`compare`] stops at that, so it is asked again without.
fn only_ends_differ(case: &Case, first: &Outcome, second: &Outcome) -> bool {
    compare(case, first, &Outcome { end: first.end.clone(), ..second.clone() }).is_empty()
}

/// Whether each engine's fault is one that some access can raise, or among `more`.
fn can_raise_both(case: &Case, first: &Outcome, second: &Outcome, all: &[Access], more: &[End]) -> bool {
    [&first.end, &second.end].into_iter().all(|end| more.contains(end) || all.iter().any(|a| a.faults(case, first).contains(end)))
}

/// The same where the real CPU is AMD's: the model is an Intel CPU, and these are not like one. Each was seen on an
/// EPYC 9V74 or 9V45 and not on a Xeon 6975P-C. `first` is the CPU.
pub fn on_amd(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    leeway(case, first, second, differences).or_else(|| {
        let insns = case.instructions();
        let why = zen5_copies_old_bytes(case, &insns, first, differences);
        let why = why.or_else(|| {
            let last = insns.iter().find(|i| i.pc() == first.rip)?;
            if amd_checks_the_offset(case, last, first) {
                return Some("an offset in FS or GS that isn't canonical itself");
            }
            amd_reads_32_bits(case, last, first).or_else(|| amd_faults_differently(case, last, first, second, differences))
        });
        why.map(|why| format!("AMD: {why}"))
    })
}

/// Where a case is cut short on an AMD CPU: how many instructions are left, and why. The next one does something else
/// there, so that nothing after it can be compared; what comes before is. Other instructions that AMD's CPUs read in
/// their own way [`crate::interpreter::Interpreter::on_amd`] knows.
pub fn amd_cut(case: &Case) -> Option<(usize, &'static str)> {
    // Intel forces near branches to 64 bits; AMD honors 66H and truncates RIP to 16.
    let short = |insn: &Insn| {
        let bytes = case.code.get((insn.pc() - case.at) as usize..).unwrap_or_default();
        prefixes(case.mode, bytes).0.contains(&0x66) && insn.ends_block() && group(insn) == Group::Integer
    };
    let n = case.instructions().iter().position(|i| case.mode == Mode::Bits64 && short(i))?;
    Some((n, "AMD: a near branch with a 66 prefix in 64-bit mode"))
}

/// MOVSXD with a 16-bit operand size still reads 32 bits: only where the two bytes more are what made the CPU stop.
fn amd_reads_32_bits(case: &Case, insn: &Insn, first: &Outcome) -> Option<&'static str> {
    let short = accesses(case, insn, first).into_iter().find(|a| insn.op() == Op::Movsxd && a.size == 2)?;
    let faults = |a: Access| a.faults(case, first).contains(&first.end);
    (faults(Access { size: 4, ..short }) && !faults(short)).then_some("MOVSXD to 16 bits reads 32")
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
fn amd_faults_differently(case: &Case, insn: &Insn, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    let End::Vector { vector: a, .. } = &first.end else { return None };
    if first.rip != second.rip {
        return None;
    }
    let is_compare = matches!(insn.op(), Op::Cmpsb | Op::Cmpsw | Op::Cmpsd | Op::Cmpsq | Op::Scasb | Op::Scasw | Op::Scasd | Op::Scasq);
    if is_compare && (insn.rep() || insn.repne()) && differences.iter().all(|d| d.what == "flags") {
        // Intel restores EFLAGS (SDM 2B, REP); AMD leaves those of the last iteration done. A trap between two iterations
        // (TF) shows them as a fault does.
        let others = rflags::DEFINED & !rflags::RF & !rflags::ARITHMETIC;
        let found = [DB, SS, GP, PF].contains(a) && (first.rflags ^ second.rflags) & others == 0;
        return found.then_some("the flags halfway through a repeated compare");
    }
    if !only_ends_differ(case, first, second) {
        return None;
    }
    match insn.op() {
        Op::Call => {
            let target = End::Vector { vector: GP, code: Some(0), address: None };
            let more = if calls_out_of_bounds(case, insn, first) { std::slice::from_ref(&target) } else { &[] };
            can_raise_both(case, first, second, &accesses(case, insn, first), more).then_some("which of a call's faults comes first")
        }
        Op::Cmpxchg16b => {
            let all = accesses(case, insn, first);
            // "If memory operand [...] is not aligned to a 16-byte boundary" (SDM 2A, CMPXCHG16B).
            let unaligned = all.iter().any(|a| !accesses::linear(case, first, a).is_multiple_of(16));
            let end = End::Vector { vector: GP, code: Some(0), address: None };
            let more = if unaligned { std::slice::from_ref(&end) } else { &[] };
            can_raise_both(case, first, second, &all, more).then_some("which of cmpxchg16b's faults comes first")
        }
        _ => None,
    }
}

/// Whether a near call's target is one that no RIP can have: not canonical, or past the end of 16-bit code.
fn calls_out_of_bounds(case: &Case, insn: &Insn, now: &Outcome) -> bool {
    let target = match insn.operand(0) {
        Some(Operand::Near(to)) => to,
        Some(Operand::Reg(r)) => now.gpr[r.full_register().number()] & (u64::MAX >> (64 - 8 * r.size() as u32)),
        Some(Operand::Mem(_)) => {
            let Some(from) = accesses(case, insn, now).into_iter().find(|a| !a.write) else { return false };
            let at = accesses::linear(case, now, &from);
            // As an earlier instruction of the case left it.
            let byte = |at: u64| {
                let run = now.writes.iter().find(|(from, b)| at.wrapping_sub(*from) < b.len() as u64);
                run.map(|(from, b)| b[(at - from) as usize]).or_else(|| case.byte(at))
            };
            let bytes: Option<Vec<u8>> = (0..from.size).map(|n| byte(at.wrapping_add(n))).collect();
            let Some(bytes) = bytes else { return false };
            bytes.iter().rev().fold(0, |all, &b| all << 8 | u64::from(b))
        }
        _ => return false,
    };
    match case.mode {
        Mode::Bits64 => !emu_x86walk::is_canonical(target, false),
        Mode::Bits32 => false,
        Mode::Bits16 => target > 0xffff,
    }
}

/// An offset in FS or GS that isn't canonical is #GP before the base is added, which may make it so. Whatever the
/// other engine did with the access, it went on from there.
fn amd_checks_the_offset(case: &Case, insn: &Insn, first: &Outcome) -> bool {
    if case.mode != Mode::Bits64 || !matches!(first.end, End::Vector { vector: GP, .. }) {
        return false;
    }
    accesses(case, insn, first)
        .iter()
        .filter(|a| matches!(a.seg, Reg::FS | Reg::GS))
        .any(|a| [a.offset, a.offset.wrapping_add(a.size - 1)].iter().any(|&at| !emu_x86walk::is_canonical(at, false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `case` as it is before it runs, with `a` as the CPU's end and `b` as the other's, which `change` also changes.
    fn ends(case: &str, a: End, b: End, change: impl Fn(&mut Outcome)) -> (Case, Outcome, Outcome) {
        let case: Case = case.parse().expect("a case");
        let s = case.state(0);
        let first = Outcome {
            gpr: s.gpr,
            rip: s.rip,
            rflags: s.rflags,
            selectors: s.seg.map(|s| s.selector),
            fs_base: case.fs_base,
            gs_base: case.gs_base,
            ..Outcome::only(a)
        };
        let mut second = Outcome { end: b, ..first.clone() };
        change(&mut second);
        (case, first, second)
    }

    fn why(case: &str, a: End, b: End, change: impl Fn(&mut Outcome)) -> Option<String> {
        let (case, first, second) = ends(case, a, b, change);
        let differences = compare(&case, &first, &second);
        assert!(!differences.is_empty());
        leeway(&case, &first, &second, &differences)
    }

    fn page(code: u32, address: u64) -> End {
        End::Vector { vector: PF, code: Some(code), address: Some(address) }
    }

    fn fault(vector: u8) -> End {
        End::Vector { vector, code: Some(0), address: None }
    }

    const RAN: End = End::Vector { vector: 3, code: None, address: None };

    fn same(_: &mut Outcome) {}

    #[test]
    fn a_wrapping_access_faults_in_either_way_and_no_other() {
        // mov eax, [ffffffff]
        let wraps = "32 user code=a1ffffffff";
        assert!(why(wraps, page(4, 0xffff_ffff), fault(GP), same).is_some());
        assert!(why(wraps, fault(GP), page(4, 0), same).is_some());
        assert!(why(wraps, page(6, 0xffff_ffff), fault(GP), same).is_none(), "it doesn't write");
        assert!(why(wraps, page(4, 0xffff_ffff), fault(SS), same).is_none(), "not the stack");
        // One byte, whose end is the segment's; one elsewhere; and 64-bit mode.
        assert!(why("32 user code=a0ffffffff", page(4, 0xffff_ffff), fault(GP), same).is_none());
        assert!(why("32 user code=a100000100", page(4, 0x10000), fault(GP), same).is_none());
        assert!(why("64 user code=8b00 rax=ffffffff", page(4, 0xffff_ffff), fault(GP), same).is_none());
        // push eax
        assert!(why("32 user code=50 rsp=2", page(6, 0xffff_fffe), fault(SS), same).is_some());
    }

    #[test]
    fn either_of_two_reads_may_fault_first_but_only_as_it_can() {
        // cmpsd [rsi], es:[rdi]: neither is mapped, the one is the supervisor's
        let two = "64 user code=a7 rsi=7000 rdi=8000";
        assert!(why(two, page(4, 0x7000), page(5, 0x8000), same).is_some());
        assert!(why(two, page(5, 0x7000), page(4, 0x7000), same).is_none(), "one address, two codes");
        assert!(why(two, page(4, 0x7000), page(4, 0x8000), same).is_none(), "a code the page doesn't give");
        assert!(why(two, page(4, 0x7000), page(4, 0x9000), same).is_none());
        assert!(why("64 user code=a7 rsi=4000 rdi=8000", page(5, 0x8000), page(4, 0x4000), same).is_none(), "a good read");
        assert!(why(two, page(4, 0x7000), page(5, 0x8000), |o| o.gpr[0] = 1).is_none(), "and a register");
        assert!(why(two, RAN, page(5, 0x8000), same).is_none(), "no fault against one");
        // bound eax, [ebx] at the end of a page: one bound on each side.
        let bound = "32 user code=6203 rbx=7ffc";
        assert!(why(bound, page(4, 0x7ffc), page(5, 0x8000), same).is_some());
        // mov eax, [rax] has one access.
        assert!(why("64 user code=8b00 rax=7ffe", page(4, 0x7ffe), page(5, 0x8000), same).is_none());
    }

    #[test]
    fn an_alignment_check_comes_before_or_after_the_other_faults_of_its_access() {
        let checked = "64 user code=8b00 rax=7001 flags=40202";
        assert!(why(checked, fault(AC), page(4, 0x7001), same).is_some());
        assert!(why(checked, fault(AC), page(6, 0x7001), same).is_none());
        assert!(why("64 user code=8b00 rax=7001", fault(AC), page(4, 0x7001), same).is_none(), "AC is clear");
        assert!(why("64 user code=8b00 rax=7004 flags=40202", fault(AC), page(4, 0x7004), same).is_none(), "aligned");
    }

    #[test]
    fn a_fault_halfway_leaves_only_what_the_instruction_had_pushed() {
        let wrote = |at: u64| move |o: &mut Outcome| o.writes = vec![(at, vec![!initial(at)])];
        fn initial(at: u64) -> u8 {
            Case::new(Mode::Bits64, false).byte(at).unwrap_or(0)
        }
        // enter 0, 1 pushes 16 bytes; mov [rcx], eax none; call [rax] 8
        assert!(why("64 user code=c8000001", page(6, 0), page(6, 0), wrote(0x47f0)).is_some());
        assert!(why("64 user code=c8000001", page(6, 0), page(6, 0), wrote(0x47ef)).is_none());
        assert!(why("64 user code=8901", page(6, 0), page(6, 0), wrote(0x47f0)).is_none());
        assert!(why("64 user code=ff10", fault(GP), fault(GP), wrote(0x47f8)).is_some());
        assert!(why("64 user code=ff10", fault(GP), fault(GP), wrote(0x47f7)).is_none());
        assert!(why("64 user code=ff10", RAN, RAN, wrote(0x47f8)).is_none(), "it ran");
        // enter on a 16-bit stack: a borrow from the upper half of EBP and nothing else.
        assert!(why("16 user code=66c8000100", RAN, RAN, |o| o.gpr[5] = 0xffff_0000).is_some());
        assert!(why("16 user code=66c8000100", RAN, RAN, |o| o.gpr[5] = 0xfffe_0000).is_none());
        assert!(why("16 user code=66c8000100", RAN, RAN, |o| o.gpr[5] = 1).is_none());
        // popa
        assert!(why("32 user code=61", page(4, 0), page(4, 0), |o| o.gpr[7] = 1).is_some());
        assert!(why("32 user code=61", page(4, 0), page(4, 0), |o| o.gpr[4] = 1).is_none());
        assert!(why("32 user code=61", RAN, RAN, |o| o.gpr[7] = 1).is_none());
    }

    #[test]
    fn amds_own_ways_are_let_through_only_on_amd() {
        let why = |case: &str, a: End, b: End, change: fn(&mut Outcome)| {
            let (case, first, second) = ends(case, a, b, change);
            let differences = compare(&case, &first, &second);
            assert!(!differences.is_empty() && leeway(&case, &first, &second, &differences).is_none());
            on_amd(&case, &first, &second, &differences).is_some()
        };
        let rsp: fn(&mut Outcome) = |o| o.gpr[4] += 1;
        let flags: fn(&mut Outcome) = |o| o.rflags |= 1;
        // repne scasb that faulted, one that ran, one that doesn't repeat, and a flag it doesn't compute.
        assert!(why("64 user code=f2ae", page(4, 0), page(4, 0), flags) && !why("64 user code=f2ae", RAN, RAN, flags));
        assert!(!why("64 user code=ae", page(4, 0), page(4, 0), flags));
        assert!(!why("64 user code=f2ae", page(4, 0), page(4, 0), |o| o.rflags |= rflags::DF));
        assert!(!why("64 user code=f2ae", page(4, 0), page(4, 0), rsp));
        // movsxd ax, [rbx] at the end of a page, and not at its end
        assert!(why("64 user code=666303 rbx=6ffe", page(4, 0x7000), RAN, |o| o.rip += 3));
        assert!(!why("64 user code=666303 rbx=6ffe", page(4, 0x7001), RAN, |o| o.rip += 3));
        assert!(!why("64 user code=666303 rbx=6ffc", page(4, 0x7000), RAN, |o| o.rip += 3));
        assert!(!why("64 user code=6303 rbx=6ffe", page(4, 0x7000), RAN, |o| o.rip += 2));
        // call [rax] through a page that isn't there, with a stack that isn't; and to an address no RIP can have
        assert!(why("64 user code=ff10 rax=7000 rsp=8000", page(4, 0x7000), page(6, 0x7ff8), same));
        assert!(!why("64 user code=ff10 rax=4000 rsp=8000", page(4, 0x4000), page(6, 0x7ff8), same));
        assert!(why("64 user code=ffd0 rax=800000000000 rsp=8000", fault(GP), page(6, 0x7ff8), same));
        assert!(!why("64 user code=ffd0 rax=1100 rsp=8000", fault(GP), page(6, 0x7ff8), same));
        // cmpxchg16b [rsi], aligned and not
        assert!(why("64 user code=480fc70e rsi=7001", fault(GP), page(6, 0x7001), same));
        assert!(!why("64 user code=480fc70e rsi=7000", fault(GP), page(6, 0x7000), same));
        // mov al, fs:[rax] and ds:[rax]
        assert!(why("64 user code=648a00 rax=7ffffffffffffff", fault(GP), page(4, 0), same));
        assert!(!why("64 user code=8a00 rax=7ffffffffffffff", fault(GP), page(4, 0), same));
        assert!(!why("64 user code=648a00 rax=7fff", fault(GP), page(4, 0), same));
        // The same where the other engine's access was a good one, and where it was the CPU's that was.
        assert!(why("64 user code=648a00 rax=7ffffffffffffff", fault(GP), RAN, |o| o.rip += 3));
        assert!(!why("64 user code=648a00 rax=7ffffffffffffff", RAN, fault(GP), same));
        // rep movsd es:[di], ds:[si]: with the upper half of EDI and without, onto what it has read, a register, and 32-bit addresses
        let wrote: fn(&mut Outcome) = |o| o.writes = vec![(0x4e98, vec![1])];
        assert!(why("16 user code=f366a5 rsi=4e08 rdi=14e40", RAN, RAN, wrote));
        assert!(!why("16 user code=f366a5 rsi=4e08 rdi=4e40", RAN, RAN, wrote));
        assert!(!why("16 user code=f366a5 rsi=14e40 rdi=14e08", RAN, RAN, wrote));
        assert!(!why("16 user code=f366a5 rsi=4e08 rdi=14e40", RAN, RAN, rsp));
        assert!(!why("32 user code=f3a5 rsi=4e08 rdi=14e40", RAN, RAN, wrote));
        // btc fs:[rdi+0x1c], rdi, whose bit offset reaches below the upper half
        assert!(why("64 kernel code=64480fbb7f1c rdi=ffff800000000000", fault(GP), page(2, 0), same));
        assert!(!why("64 kernel code=64480fbb7f1c rdi=4000", fault(GP), page(2, 0), same));
    }

    #[test]
    fn a_case_is_cut_before_a_branch_amd_reads_otherwise() {
        let cut = |case: &str| amd_cut(&case.parse().expect("a case")).map(|(n, _)| n);
        // nop, then ret with 66 and without; the same in 32-bit code; a mov with 66
        assert_eq!((cut("64 user code=9066c3"), cut("64 user code=90c3")), (Some(1), None));
        assert_eq!((cut("32 user code=9066c3"), cut("64 user code=6689c8")), (None, None));
    }
}
