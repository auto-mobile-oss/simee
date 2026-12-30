//! What the manuals leave to each CPU beyond an instruction's own undefined results ([`crate::undefined`]):
//! differences here are neither engine's mistake. Each rule names its case narrowly, so that nothing else
//! hides behind it, and the report counts how often each was used.

use emu_x86cpu::rflags;
use emu_x86cpu::vector::{AC, BR, DB, GP, PF, SS};
use emu_x86dec::{Form, Insn, Mode, Op, Operand, Reg};

use crate::accesses::{self, Access, accesses, is_pushed, prefixes};
use crate::case::{Case, NAMES};
use crate::compare::{Difference, changed, compare};
use crate::forms::{Group, group};
use crate::outcome::{End, Outcome};
use crate::privileged;
use crate::undefined::leaves_alone;
use crate::vectors;

/// Why these differences between two correct CPUs are possible, if they are.
pub fn leeway(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    if let Some(why) = privileged::leeway(case, first, second, differences) {
        return Some(why.into());
    }
    let (End::Vector { vector: a, .. }, End::Vector { vector: b, .. }) = (&first.end, &second.end) else {
        return None;
    };
    let insns = case.instructions();
    if let Some(why) = vectors::leeway(case, &insns, first, second) {
        return Some(why.into());
    }
    if first.rip != second.rip {
        return None;
    }
    // The manual's ENTER copies ESP after a push that moved only SP (SDM 2A, ENTER). Where SP wraps, Intel's CPUs borrow
    // from the upper half (seen on a Xeon 8573C, 6973P-C and 6975P-C); EPYCs (7763, 9V74, 9V45) do as the manual says.
    let enters = insns.iter().any(|i| i.form() == Form::Enterd_imm16_imm8);
    let halves = |o: &Outcome| (o.gpr[5] as u16, (o.gpr[5] >> 16) as u16);
    let ((low_a, up_a), (low_b, up_b)) = (halves(first), halves(second));
    let borrowed = differences.iter().all(|d| match d.what.as_str() {
        "rbp" => low_a == low_b && matches!(up_a.wrapping_sub(up_b), 1 | 0xffff),
        "memory" => is_borrowed_pointer(case, &insns, first, second),
        _ => false,
    });
    if case.mode == Mode::Bits16 && enters && borrowed {
        return Some("EBP's upper half after an enter on a 16-bit stack that wrapped".into());
    }
    let insn = insns.iter().find(|i| i.pc() == first.rip)?;
    // What differs beyond the way they ended.
    let rest = compare(case, first, &Outcome { end: first.end.clone(), ..second.clone() });
    let faulted = *a != 3 && *b != 3;
    // Neither manual says what is left behind by a fault halfway: the instruction starts over from the registers it doesn't
    // change until the end, RSP and RBP for ENTER and RSP for POPA.
    let behind = match insn.op() {
        _ if rest.is_empty() => None,
        // A call to a bad target has pushed its return address on Intel's CPUs.
        Op::Enter | Op::Pusha | Op::Pushad | Op::Call
            if faulted
                && rest.iter().all(|d| d.what == "memory")
                && changed(case, first, second).into_iter().all(|at| is_pushed(case, insn, first, at)) =>
        {
            Some("what a push left below the stack before a fault".into())
        }
        Op::Popa | Op::Popad if faulted && rest.iter().all(|d| d.what != "rsp" && NAMES.contains(&d.what.as_str())) => {
            Some("the registers a popa loaded before it faulted".into())
        }
        _ => return None,
    };
    if first.end == second.end { behind } else { ends_may_differ(case, insn, first, second).map(String::from) }
}

/// Whether all that differs in memory is the upper half of the frame pointer that an ENTER with a nesting level pushes,
/// 1 apart like EBP's. It is as far below what it says as the level's pointers take.
fn is_borrowed_pointer(case: &Case, insns: &[Insn], first: &Outcome, second: &Outcome) -> bool {
    // One byte or both: 1 more or less always changes the low one.
    let all = changed(case, first, second);
    let Some(&low) = all.first() else { return false };
    let half = |o: &Outcome, at: u64| Some(u16::from_le_bytes([o.byte(case, at)?, o.byte(case, at.wrapping_add(1))?]));
    let stack = Access { seg: Reg::SS, offset: 0, size: 1, write: true };
    let at = low.wrapping_sub(2);
    let offset = at.wrapping_sub(accesses::linear(case, first, &stack)) as u16;
    let (Some(says), Some(a), Some(b)) = (half(first, at), half(first, low), half(second, low)) else { return false };
    let level = |i: &Insn| match i.operand(1) {
        Some(Operand::Imm(n)) if i.form() == Form::Enterd_imm16_imm8 => n as u16 & 31,
        _ => 0,
    };
    all.iter().all(|at| at - low < 2)
        && matches!(a.wrapping_sub(b), 1 | 0xffff)
        && insns.iter().map(level).any(|n| n != 0 && says.wrapping_sub(4 * n) == offset)
}

/// Why the two faults may both be right, at one instruction that both engines stopped at.
fn ends_may_differ(case: &Case, insn: &Insn, first: &Outcome, second: &Outcome) -> Option<&'static str> {
    let is = |end: &End, v: u8| matches!(end, End::Vector { vector, .. } if *vector == v);
    let all = accesses(case, insn, first);
    // Whether one of the accesses can raise both.
    let of_one = |a: &Access| {
        let faults = a.faults(case, first);
        faults.contains(&first.end) && faults.contains(&second.end)
    };
    if all.iter().any(|a| a.wraps(case, first) && of_one(a)) {
        return Some("an access that wraps around a 4 GiB segment");
    }
    // "Exceptions within each class are implementation-dependent and may vary from processor to processor"
    // (SDM 3A table 7-2, the faults on executing an instruction).
    if is(&first.end, AC) != is(&second.end, AC) && all.iter().any(of_one) {
        return Some("whether the alignment check or another fault of the same access comes first");
    }
    if insn.op() == Op::Bound {
        let out = |br: &End, other: &End| is(br, BR) && accesses::is_out_of_one_bound(case, insn, first, other);
        if out(&first.end, &second.end) || out(&second.end, &first.end) {
            return Some("a bound that the index is outside of, before the other one is read");
        }
    }
    let two_reads = matches!(insn.op(), Op::Cmpsb | Op::Cmpsw | Op::Cmpsd | Op::Cmpsq | Op::Bound);
    (two_reads && can_raise_both(case, first, second, &all, &[])).then_some("which of an instruction's two reads faults first")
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
        let why = why.or_else(|| privileged::on_amd(case, first, second, differences));
        let why = why.or_else(|| vectors::on_amd(case, &insns, first, second, differences));
        let why = why.or_else(|| {
            let last = insns.iter().find(|i| i.pc() == first.rip)?;
            amd_checks_the_offset(case, last, first)
                .or_else(|| amd_reads_32_bits(case, last, first))
                .or_else(|| amd_faults_differently(case, last, first, second))
        });
        why.map(|why| format!("AMD: {why}"))
    })
}

/// Why an AMD CPU may differ from itself. Its FXSAVE and XSAVE store the x87's pointers only while an exception is pending
/// (APM 5), and the host saves a guest's state with one: switched to another thread and back, the guest finds them 0. An
/// EPYC 9V45 stored them in one of two runs. For cases cut by [`pointers_cut`].
pub fn amd_itself(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    let why = vectors::saved_pointers(case, &case.instructions(), first, second, differences);
    why.map(|why| format!("AMD: {why}"))
}

/// Cuts a case after an instruction that stores the x87's pointers, which itself is compared.
pub fn pointers_cut(case: &Case) -> Option<(usize, &'static str)> {
    let insns = case.instructions();
    let saved = insns.iter().position(vectors::saves_pointers).map(|n| n + 1).filter(|n| *n < insns.len());
    saved.map(|n| (n, "AMD: what could read the pointers that fnstenv, fnsave or fxsave stored"))
}

/// Where a case is cut short on an Intel CPU, as [`amd_cut`] says: after an ENTER that may leave EBP another upper half
/// than the manual's ([`leeway`] knows that), which the next instruction could use.
pub fn intel_cut(case: &Case) -> Option<(usize, &'static str)> {
    let insns = case.instructions();
    let enter = insns.iter().position(|i| case.mode == Mode::Bits16 && i.form() == Form::Enterd_imm16_imm8);
    let enter = enter.map(|n| n + 1).filter(|n| *n < insns.len()).map(|n| (n, "what follows a 32-bit enter on a 16-bit stack"));
    enter.into_iter().chain(of_the_host(case, &insns)).min_by_key(|(n, _)| *n)
}

/// What never runs, on either maker's CPUs, by the registers the case starts with: its answer is the host's.
fn of_the_host(case: &Case, insns: &[Insn]) -> Option<(usize, &'static str)> {
    // KVM's guests turn its clocks on through MSRs 11H and 12H, which no CPU has, and KVM offers them unasked. It writes
    // the time to the physical address it is given, over the monitor's code or another case's page.
    let clock = |i: &Insn| i.op() == Op::Wrmsr && matches!(case.gpr[1] as u32, 0x11 | 0x12);
    // KVM's tables may reach fewer addresses than the CPU, whose guests are told so (`emu_kvm::guest_phys_bits`). The CPU
    // still takes its own number of bits in CR3, up to 52, and then finds no memory there or can't enter the guest again.
    let far = |i: &Insn| match (i.op(), i.operand(0), i.operand(1)) {
        (Op::Mov, Some(Operand::Reg(Reg::CR3)), Some(Operand::Reg(from))) => {
            let value = case.gpr[from.full_register().number()];
            value >> 36 != 0 && value >> 52 == 0
        }
        _ => false,
    };
    insns.iter().enumerate().find_map(|(n, i)| {
        let why = if clock(i) {
            "a WRMSR that has KVM write its clock to memory"
        } else if far(i) {
            "an address in CR3 that the CPU may have and its guests don't"
        } else {
            return None;
        };
        Some((n, why))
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
    let insns = case.instructions();
    let branch = insns.iter().position(|i| case.mode == Mode::Bits64 && short(i));
    let branch = branch.map(|n| (n, "AMD: a near branch with a 66 prefix in 64-bit mode"));
    let copied = insns.iter().position(|i| case.mode != Mode::Bits64 && copies_short(i)).map(|n| n + 1).filter(|n| *n < insns.len());
    let copied = copied.map(|n| (n, "AMD: what could read the bytes that a REP MOVS with 16-bit addresses copied wrong"));
    branch.into_iter().chain(pointers_cut(case)).chain(copied).chain(of_the_host(case, &insns)).min_by_key(|(n, _)| *n)
}

/// MOVSXD with a 16-bit operand size still reads 32 bits: only where the two bytes more are what made the CPU stop.
fn amd_reads_32_bits(case: &Case, insn: &Insn, first: &Outcome) -> Option<&'static str> {
    let short = accesses(case, insn, first).into_iter().find(|a| insn.op() == Op::Movsxd && a.size == 2)?;
    let faults = |a: Access| a.faults(case, first).contains(&first.end);
    (faults(Access { size: 4, ..short }) && !faults(short)).then_some("MOVSXD to 16 bits reads 32")
}

/// Whether it is a repeated MOVS with 16-bit addresses.
fn copies_short(insn: &Insn) -> bool {
    let copies = matches!(insn.op(), Op::Movsb | Op::Movsw | Op::Movsd) && (insn.rep() || insn.repne());
    copies && insn.mem().is_some_and(|m| m.addr_size == 2)
}

/// An EPYC 9V45 (family 1AH) copies bytes the copy itself should have replaced, in a forward REP MOVS with 16-bit
/// addresses onto its own source, when the upper half of EDI isn't 0, which the address doesn't use. The manuals'
/// one element at a time gives the model's answer, as an EPYC 9V74 does: here it is the CPU that is wrong.
fn zen5_copies_old_bytes(case: &Case, insns: &[Insn], first: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    // How far one is ahead of the other stays the same while it copies: the registers the case ended with tell, or those it
    // began with where nothing before the copy changed them.
    let overlaps = |gpr: &[u64; 16]| {
        let ahead = (gpr[7] as u16).wrapping_sub(gpr[6] as u16);
        (1..0x1000).contains(&ahead) && gpr[7] as u32 >> 16 != 0
    };
    let both = std::array::from_fn(|n| u64::from(n == 6 || n == 7));
    let is_first = |n: usize| insns[..n].iter().all(|i| leaves_alone(i, &both));
    let found = case.mode != Mode::Bits64
        && first.rflags & emu_x86cpu::rflags::DF == 0
        && differences.iter().all(|d| d.what == "memory")
        && insns.iter().enumerate().any(|(n, i)| copies_short(i) && (overlaps(&first.gpr) || is_first(n) && overlaps(&case.gpr)));
    found.then_some("a 16-bit rep movs onto its own source with EDI's upper half set")
}

/// Faults of the instruction that both engines stopped at.
fn amd_faults_differently(case: &Case, insn: &Insn, first: &Outcome, second: &Outcome) -> Option<&'static str> {
    let End::Vector { vector: a, .. } = &first.end else { return None };
    if first.rip != second.rip {
        return None;
    }
    let is_compare = matches!(insn.op(), Op::Cmpsb | Op::Cmpsw | Op::Cmpsd | Op::Cmpsq | Op::Scasb | Op::Scasw | Op::Scasd | Op::Scasq);
    let rest = compare(case, first, &Outcome { end: first.end.clone(), ..second.clone() });
    if is_compare && (insn.rep() || insn.repne()) && !rest.is_empty() && rest.iter().all(|d| d.what == "flags") {
        // Intel restores EFLAGS (SDM 2B, REP); AMD leaves those of the last iteration done. A trap between two iterations
        // (TF) shows them as a fault does.
        let others = rflags::DEFINED & !rflags::RF & !rflags::ARITHMETIC;
        let found = [DB, SS, GP, PF].contains(a) && (first.rflags ^ second.rflags) & others == 0;
        let found = found && (first.end == second.end || ends_may_differ(case, insn, first, second).is_some());
        return found.then_some("the flags halfway through a repeated compare");
    }
    if !rest.is_empty() {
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
            let from = accesses(case, insn, now).into_iter().find(|a| !a.write);
            // As an earlier instruction of the case left it.
            let Some(to) = from.and_then(|a| accesses::value(case, now, &a)) else { return false };
            to
        }
        _ => return false,
    };
    match case.mode {
        Mode::Bits64 => !emu_x86walk::is_canonical(target, false),
        Mode::Bits32 => false,
        Mode::Bits16 => target > 0xffff,
    }
}

/// An offset in FS or GS that isn't canonical is #GP before the base is added, which may make it so. So is an access that
/// passes 2^64 twice, by the base and by its size; once, by either, isn't (measured on an EPYC 7763). Whatever the other
/// engine did with the access, it went on from there.
fn amd_checks_the_offset(case: &Case, insn: &Insn, first: &Outcome) -> Option<&'static str> {
    if case.mode != Mode::Bits64 || !matches!(first.end, End::Vector { vector: GP, .. }) {
        return None;
    }
    let all = accesses(case, insn, first);
    let mut based = all.iter().filter(|a| matches!(a.seg, Reg::FS | Reg::GS));
    based.find_map(|a| {
        let last = a.offset.wrapping_add(a.size - 1);
        let sum = u128::from(a.offset) + u128::from(accesses::base(case, first, a.seg)) + u128::from(a.size - 1);
        if [a.offset, last].iter().any(|&at| !emu_x86walk::is_canonical(at, false)) {
            Some("an offset in FS or GS that isn't canonical itself")
        } else {
            (sum >> 65 != 0).then_some("an access in FS or GS that passes the end of all addresses twice")
        }
    })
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
        // bound ax, [ebx], whose lower bound is 16 and the upper not mapped: only 5 is outside by the lower one alone.
        let br = || End::Vector { vector: BR, code: None, address: None };
        let lower = |ax: &str, other| why(&format!("32 user code=666203 rbx=6ffe rax={ax} mem=6ffe:1000"), br(), other, same);
        assert!(lower("5", page(4, 0x7000)).is_some() && lower("fff0", page(4, 0x7000)).is_some());
        assert!(lower("10", page(4, 0x7000)).is_none(), "inside");
        assert!(lower("5", page(4, 0x6ffe)).is_none() && lower("5", page(5, 0x7000)).is_none(), "not the upper bound's fault");
        // The same with the upper bound, 16, and the lower not mapped, and with the ends the other way round.
        let upper = |ax: &str| why(&format!("32 kernel code=666203 rbx=7ffe rax={ax} mem=8000:1000"), page(0, 0x7ffe), br(), same);
        assert!(upper("11").is_some() && upper("10").is_none());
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
        // enter 0, 31 in 32-bit code, whose first copied pointer wraps around the stack segment: one CPU pushed EBP before it.
        let wraps = "32 user code=c800001f rbp=1";
        assert!(why(wraps, page(4, 0xffff_fffd), fault(SS), wrote(0x47fc)).is_some());
        assert!(why(wraps, page(4, 0xffff_fffd), fault(SS), wrote(0x4800)).is_none());
        assert!(why(wraps, page(4, 0xffff_fffd), fault(GP), wrote(0x47fc)).is_none());
        // enter 0xff80, 31, which ends with ESP at FFFFFFFDH: only what is written there wraps.
        assert!(why("32 user code=c880ff1f rsp=fffd rbp=4f00", page(6, 0xffff_fffd), fault(SS), wrote(0xff80)).is_some());
        assert!(why("32 user code=c890ff1f rsp=fffd rbp=4f00", page(6, 0xffff_fffd), fault(SS), wrote(0xff80)).is_none());
        // enter on a 16-bit stack: a borrow from the upper half of EBP and nothing else.
        assert!(why("16 user code=66c8000100", RAN, RAN, |o| o.gpr[5] = 0xffff_0000).is_some());
        assert!(why("16 user code=66c8000100", RAN, RAN, |o| o.gpr[5] = 0xfffe_0000).is_none());
        assert!(why("16 user code=66c8000100", RAN, RAN, |o| o.gpr[5] = 1).is_none());
        // enter 0xffc2, 31 from SP 0: the frame pointer FFFCH is pushed at FF80H, and its upper half has the borrow too.
        let frame = |at: u64, high: [u8; 2]| {
            let (case, mut first, mut second) = ends("16 user code=66c8c2ffff rsp=0", RAN, RAN, same);
            first.gpr[5] = 0xffff_fffc;
            second.gpr[5] = 0xfffc;
            first.writes = vec![(at, vec![0xfc, 0xff, 0xff, 0xff])];
            second.writes = vec![(at, [vec![0xfc, 0xff], high.to_vec()].concat())];
            leeway(&case, &first, &second, &compare(&case, &first, &second))
        };
        assert!(frame(0xff80, [0, 0]).is_some());
        // 1 more in the low byte alone.
        assert!(frame(0xff80, [0xfe, 0xff]).is_some());
        assert!(frame(0xff84, [0, 0]).is_none() && frame(0xff80, [1, 1]).is_none());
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
        // repne cmpsb after which both reads fault, each engine naming one, and one that isn't its.
        let two = "64 user code=f2a6 rcx=5 rsi=7000 rdi=8000";
        assert!(why(two, page(4, 0x7000), page(5, 0x8000), flags) && !why(two, page(4, 0x7000), page(4, 0x8000), flags));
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
        // mov rax, gs:[-2], whose last byte is past 2^64 twice, and once
        let twice = |base: &str| format!("64 user code=654ea1feffffffffffffff gsbase={base}");
        assert!(why(&twice("fffffffffffffffb"), fault(GP), page(4, 0xffff_ffff_ffff_fff9), same));
        assert!(!why(&twice("fffffffffffffffa"), fault(GP), page(4, 0xffff_ffff_ffff_fff8), same));
        assert!(!why(&twice("1"), fault(GP), page(4, 0xffff_ffff_ffff_ffff), same));
        // The same where the other engine's access was a good one, and where it was the CPU's that was.
        assert!(why("64 user code=648a00 rax=7ffffffffffffff", fault(GP), RAN, |o| o.rip += 3));
        assert!(!why("64 user code=648a00 rax=7ffffffffffffff", RAN, fault(GP), same));
        // rep movsd es:[di], ds:[si]: with the upper half of EDI and without, onto what it has read, a register, and 32-bit addresses
        let wrote: fn(&mut Outcome) = |o| o.writes = vec![(0x4e98, vec![1])];
        assert!(why("16 user code=f366a5 rsi=4e08 rdi=14e40", RAN, RAN, wrote));
        assert!(!why("16 user code=f366a5 rsi=4e08 rdi=4e40", RAN, RAN, wrote));
        // The same with mov si, 0 after it, and before it, where nothing says how far apart they were.
        let clears = |case: &str| {
            let (case, mut first, mut second) = ends(case, RAN, RAN, wrote);
            (first.gpr[6], second.gpr[6]) = (0, 0);
            on_amd(&case, &first, &second, &compare(&case, &first, &second)).is_some()
        };
        assert!(clears("16 user code=f366a5be0000 rsi=4e08 rdi=14e40") && !clears("16 user code=be0000f366a5 rsi=4e08 rdi=14e40"));
        assert!(!why("16 user code=f366a5 rsi=14e40 rdi=14e08", RAN, RAN, wrote));
        assert!(!why("16 user code=f366a5 rsi=4e08 rdi=14e40", RAN, RAN, rsp));
        assert!(!why("32 user code=f3a5 rsi=4e08 rdi=14e40", RAN, RAN, wrote));
        // btc fs:[rdi+0x1c], rdi, whose bit offset reaches below the upper half
        assert!(why("64 kernel code=64480fbb7f1c rdi=ffff800000000000", fault(GP), page(2, 0), same));
        assert!(!why("64 kernel code=64480fbb7f1c rdi=4000", fault(GP), page(2, 0), same));
    }

    #[test]
    fn an_amd_cpu_may_lose_the_x87s_pointers_between_two_runs_and_nothing_else() {
        let why = |case: &str, changed: &[u64]| {
            let (case, first, second) = ends(case, RAN, RAN, |o| o.writes = changed.iter().map(|&at| (at, vec![0x5a])).collect());
            amd_itself(&case, &first, &second, &compare(&case, &first, &second)).is_some()
        };
        // fucomp st0, st0; fnstenv [esi], as `x86 diff` came to it: FIP and its selector, then the tag word before them
        let case = "32 user code=dde8d936 rsi=4620";
        assert!(why(case, &[0x462c, 0x4630]));
        assert!(!why(case, &[0x4628]) && !why(case, &[0x462c, 0x4628]));
        // With something after it, whose own store that could be, and without it
        assert!(!why("32 user code=dde8d93690 rsi=4620", &[0x462c]) && !why("32 user code=dde88906 rsi=462c", &[0x462c]));
        let cut = |case: &str| pointers_cut(&case.parse().expect("a case")).map(|(n, _)| n);
        assert_eq!((cut("32 user code=dde8d93690"), cut(case), cut("64 user code=9066c3")), (Some(2), None, None));
    }

    #[test]
    fn a_case_is_cut_before_a_branch_amd_reads_otherwise() {
        let cut = |case: &str| amd_cut(&case.parse().expect("a case")).map(|(n, _)| n);
        // nop, then ret with 66 and without; the same in 32-bit code; a mov with 66
        assert_eq!((cut("64 user code=9066c3"), cut("64 user code=90c3")), (Some(1), None));
        assert_eq!((cut("32 user code=9066c3"), cut("64 user code=6689c8")), (None, None));
        // fnstenv [rax] before a nop, a ret with 66 and nothing, and after such a ret
        assert_eq!((cut("64 user code=d93090"), cut("64 user code=d93066c3")), (Some(1), Some(1)));
        assert_eq!((cut("64 user code=d930"), cut("64 user code=66c3d930")), (None, Some(0)));
        // rep movsb, then nop: with 16-bit addresses and 32-bit ones
        assert_eq!((cut("16 user code=f3a490"), cut("16 user code=67f3a490"), cut("16 user code=f3a4")), (Some(1), None, None));
        // On Intel's, enter 0, 0 with 66 in 16-bit code, then nop: after the enter, if anything is there.
        let cut = |case: &str| intel_cut(&case.parse().expect("a case")).map(|(n, _)| n);
        // nop; wrmsr of KVM's wall clock and system time, and of the time-stamp counter and SYSENTER's CS; and a rdmsr
        for (case, at) in [("900f30 rcx=11", Some(1)), ("900f30 rcx=12", Some(1)), ("900f30 rcx=10", None), ("900f30 rcx=174", None)] {
            let case = format!("64 kernel code={case}");
            assert_eq!((cut(&case), amd_cut(&case.parse().expect("a case")).map(|(n, _)| n)), (at, at), "{case}");
        }
        assert_eq!(cut("64 kernel code=900f32 rcx=11"), None);
        // nop; mov cr3, rax: with bit 48, with one that is reserved on every CPU, and with an address that all have
        for (value, at) in [("1000100000000", Some(1)), ("10000000000000", None), ("100005000", None)] {
            let case = format!("64 kernel code=900f22d8 rax={value}");
            assert_eq!((cut(&case), amd_cut(&case.parse().expect("a case")).map(|(n, _)| n)), (at, at), "{case}");
        }
        assert_eq!((cut("16 user code=9066c800000090"), cut("16 user code=9066c8000000")), (Some(2), None));
        assert_eq!((cut("16 user code=90c800000090"), cut("32 user code=90c800000090")), (None, None));
    }
}
