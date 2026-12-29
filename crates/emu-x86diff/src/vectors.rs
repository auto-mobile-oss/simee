//! What [`crate::leeway`] is for SSE, MMX and x87: operands of up to 512 bytes that wrap or fault halfway, and what
//! AMD's CPUs do in their own way.

use emu_x86cpu::vector::{AC, GP, PF, SS};
use emu_x86dec::{Feature, Insn, Op, Operand};

use crate::accesses::{Access, accesses, linear};
use crate::case::{Case, FCW, FSW, MXCSR, NAMES};
use crate::compare::{Difference, changed, compare};
use crate::forms::{Group, group};
use crate::layout::home;
use crate::outcome::{End, Outcome};

const WRAPS: &str = "an access that wraps around a 4 GiB segment";

/// The instructions that save or load the x87's whole state or environment, alone or with SSE's.
fn is_state(op: Op) -> bool {
    use Op::{Fldenv, Fnsave, Fnstenv, Frstor, Fxrstor, Fxrstor64, Fxsave, Fxsave64};
    matches!(op, Fldenv | Fnsave | Fnstenv | Frstor | Fxrstor | Fxrstor64 | Fxsave | Fxsave64)
}

/// Whether `insn` stores where the last x87 instruction and its operand were.
pub fn saves_pointers(insn: &Insn) -> bool {
    matches!(insn.op(), Op::Fnstenv | Op::Fnsave | Op::Fxsave | Op::Fxsave64)
}

/// Whether `insn` moves its operand in pieces, in an order of the CPU's.
fn in_pieces(insn: &Insn) -> bool {
    is_state(insn.op()) || insn.op() == Op::Maskmovdqu || insn.mem().is_some_and(|m| m.size == 10)
}

/// The bytes of the access, one by one. Where 16-bit addresses leave no room for its end, that is past 64 KiB and at 0;
/// where 32-bit ones don't, at 0.
fn bytes(insn: &Insn, a: &Access) -> impl Iterator<Item = (u64, Access)> {
    let (a, width) = (*a, insn.mem().map_or(8, |m| m.addr_size));
    (0..a.size).flat_map(move |n| {
        let offset = a.offset.wrapping_add(n);
        let (one, other) = match width {
            2 => (offset, (offset > 0xffff).then_some(offset & 0xffff)),
            4 => (offset & 0xffff_ffff, None),
            _ => (offset, None),
        };
        [Some(one), other].into_iter().flatten().map(move |offset| (n, Access { offset, size: 1, ..a }))
    })
}

/// Whether a piece of the instruction's operand can raise `end`, or the operand's address.
fn raises(case: &Case, insn: &Insn, now: &Outcome, end: &End) -> bool {
    accesses(case, insn, now).iter().any(|a| {
        let aligned = matches!(insn.op(), Op::Fxsave | Op::Fxsave64 | Op::Fxrstor | Op::Fxrstor64);
        aligned && *end == fault(GP) && !linear(case, now, a).is_multiple_of(16)
            || a.faults(case, now).contains(end)
            || bytes(insn, a).any(|(_, b)| b.faults(case, now).contains(end))
    })
}

fn fault(vector: u8) -> End {
    End::Vector { vector, code: Some(0), address: None }
}

fn is(end: &End, vectors: &[u8]) -> bool {
    matches!(end, End::Vector { vector, .. } if vectors.contains(vector))
}

fn at<'a>(insns: &'a [Insn], o: &Outcome) -> Option<&'a Insn> {
    insns.iter().find(|i| i.pc() == o.rip)
}

/// Why two correct CPUs may differ so, if they may. Both ended with a vector.
pub fn leeway(case: &Case, insns: &[Insn], first: &Outcome, second: &Outcome) -> Option<&'static str> {
    // "When the effective limit is FFFFFFFFH (4 GBytes), these accesses may or may not cause the indicated exceptions"
    // (SDM 3A 6.3).
    let wraps = |i: &Insn, o: &Outcome| accesses(case, i, o).iter().any(|a| a.wraps(case, o));
    let refused =
        |o: &Outcome| at(insns, o).is_some_and(|i| in_pieces(i) && is(&o.end, &[SS, GP]) && wraps(i, o) && raises(case, i, o, &o.end));
    if first.rip != second.rip {
        return (refused(first) || refused(second)).then_some(WRAPS);
    }
    let insn = at(insns, first).filter(|i| in_pieces(i))?;
    let rest = compare(case, first, &Outcome { end: first.end.clone(), ..second.clone() });
    if !rest.is_empty() {
        // How far it was when the operand turned out to wrap.
        if first.end == second.end && is_state(insn.op()) && refused(first) && rest.iter().all(|d| !NAMES.contains(&d.what.as_str())) {
            return Some("what moved of the x87's state before the fault of an operand that wraps around a 4 GiB segment");
        }
        // The mantissa and the rest are two stores.
        let stores = matches!(insn.op(), Op::Fstp | Op::Fbstp) && is(&first.end, &[SS, GP, PF]);
        let own = || {
            let all: Vec<u64> = accesses(case, insn, first)
                .iter()
                .flat_map(|a| bytes(insn, a).map(|(_, b)| home(linear(case, first, &b))).collect::<Vec<_>>())
                .collect();
            changed(case, first, second).iter().all(|at| all.contains(at))
        };
        if !stores || rest.iter().any(|d| d.what != "memory") || !own() {
            return None;
        }
        if first.end == second.end {
            return Some("what an 80-bit store left before a fault");
        }
    }
    if first.end == second.end || !raises(case, insn, first, &first.end) || !raises(case, insn, first, &second.end) {
        return None;
    }
    if wraps(insn, first) {
        return Some(WRAPS);
    }
    // The first piece's page or the last one's segment. An EPYC 9V45 said the page for an fbld where the interpreter says the segment.
    if accesses(case, insn, first).iter().any(|a| a.leaves_the_top(case, first)) {
        return Some("an operand in pieces that goes past the top of a segment that grows down");
    }
    // Neither manual says where the end of an operand is that 16-bit addresses leave no room for: past 64 KiB, or at 0.
    let past = insn.mem().is_some_and(|m| m.addr_size == 2)
        && accesses(case, insn, first).iter().any(|a| a.offset <= 0xffff && a.offset + a.size > 0x1_0000);
    if past {
        return Some("an x87 or maskmovdqu operand that wraps around 64 KiB");
    }
    // "signaling of #AC is not guaranteed and may vary with implementation", and where it isn't there is #GP (SDM 2A, FXSAVE).
    // Nor is there an order between that #GP and the #SS of an operand that also leaves the stack's segment: "exceptions within each
    // class are implementation-dependent" (SDM 3A 6.9). A Xeon 6975P-C has the #SS first where its limit cuts the operand.
    let checked = [&first.end, &second.end].into_iter().any(|end| is(end, &[AC, SS]));
    (checked && is_state(insn.op())).then_some("which fault of a misaligned operand of fxsave or fxrstor comes first")
}

/// What an AMD CPU stores of the last x87 instruction, where nothing else differs.
pub fn saved_pointers(case: &Case, insns: &[Insn], first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    // Nothing runs after an instruction that saves them (`crate::leeway::pointers_cut`), and it ran if RIP is past it.
    let last = insns.last().filter(|i| saves_pointers(i) && i.pc() != first.rip)?;
    if differences.iter().any(|d| d.what != "memory") {
        return None;
    }
    let mut free = Vec::new();
    for a in accesses(case, last, first) {
        free.extend(bytes(last, &a).filter(|(n, _)| is_free(last, *n)).map(|(_, b)| home(linear(case, first, &b))));
    }
    // They are stored only while an exception is pending, and MXCSR's mask has a bit 17 (APM 5, FXSAVE).
    let found = changed(case, first, second).iter().all(|at| free.contains(at));
    found.then_some("the pointers and opcode that fnstenv, fnsave and fxsave store, and MXCSR's mask")
}

/// The same where the first is an AMD CPU, for what isn't so on Intel's.
pub fn on_amd(case: &Case, insns: &[Insn], first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<&'static str> {
    let only = |what: &str| differences.iter().all(|d| d.what == what);
    if let Some(why) = saved_pointers(case, insns, first, second, differences) {
        return Some(why);
    }
    let insn = at(insns, first);
    if let Some(insn) = insn.filter(|i| is(&first.end, &[SS, GP, PF, AC]) && raises(case, i, first, &first.end)) {
        let ends_only = first.rip == second.rip && only("end") && {
            let rest = compare(case, first, &Outcome { end: first.end.clone(), ..second.clone() });
            rest.is_empty() && raises(case, insn, first, &second.end)
        };
        if ends_only && is_state(insn.op()) {
            return Some("which fault of an operand of the x87's whole state comes first");
        }
        // "Exceptions associated with addressing memory" for bytes that aren't stored are "implementation dependent"
        // (SDM 2B, MASKMOVDQU).
        if ends_only && insn.op() == Op::Maskmovdqu {
            return Some("a maskmovdqu looks at its two halves in another order");
        }
        let of_mmx = insn.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_mm()));
        if of_mmx && first.end == second.end && only_the_top(first, second, differences) {
            return Some("an MMX store that faults leaves the x87 as it was");
        }
        let stores = matches!(insn.op(), Op::Fst | Op::Fstp | Op::Fist | Op::Fistp | Op::Fisttp | Op::Fbstp);
        // One that ran may have come back to the byte before.
        if stores && (first.rip != second.rip || is(&second.end, &[3])) && held_back(insns, first, second) {
            return Some("an x87 store that an exception holds back checks its operand");
        }
        // Intel's have no check for the first kind, and #GP for the second. Seen on an EPYC 9V74 and a 9V45.
        if is(&first.end, &[AC])
            && !is_state(insn.op())
            && insn.mem().is_some_and(|m| m.size >= 8)
            && matches!(group(insn), Group::Sse | Group::Mmx)
        {
            return Some("the alignment check of an SSE or MMX operand that needn't be aligned, or before #GP for one that must be");
        }
    }
    let refuser = at(insns, second).filter(|_| second.end == fault(GP))?;
    // Intel's are "Type 4", like other SSE instructions (SDM 2B, SHA1MSG1): #GP for a misaligned operand, whatever else is
    // wrong with it. AES's are that on both.
    let misaligned = || accesses(case, refuser, second).iter().any(|a| !linear(case, second, a).is_multiple_of(16));
    if refuser.form().cpuid_features().contains(&Feature::SHA) && misaligned() {
        return Some("an operand of SHA needn't be aligned");
    }
    let mxcsr = u32::from_le_bytes(std::array::from_fn(|i| first.fpu.0[MXCSR + i]));
    let loads = matches!(refuser.op(), Op::Ldmxcsr | Op::Fxrstor | Op::Fxrstor64);
    (loads && mxcsr & 1 << 17 != 0).then_some("MXCSR has a bit 17, for misaligned operands")
}

/// Whether byte `n` of what `insn` saves is of a pointer, a selector or the opcode, or of MXCSR's mask (SDM 1, figures 8-9 to
/// 8-12, and SDM 2A, table 3-43).
fn is_free(insn: &Insn, n: u64) -> bool {
    match insn.mem().map(|m| m.size) {
        Some(14 | 94) => (6..14).contains(&n),
        Some(28 | 108) => (12..28).contains(&n),
        _ => (6..24).contains(&n) || (28..32).contains(&n),
    }
}

/// Whether only TOP and the tags differ, and the registers by their names, not by where they are.
fn only_the_top(first: &Outcome, second: &Outcome, differences: &[Difference]) -> bool {
    let mm = |o: &Outcome, n: usize| -> [u8; 10] {
        let top = usize::from(o.fpu.0[3] >> 3 & 7);
        std::array::from_fn(|i| o.fpu.0[32 + 16 * ((n + 8 - top) % 8) + i])
    };
    differences.iter().all(|d| d.what == "fsw" || d.what == "ftw" || d.what.starts_with("st"))
        && (0..8).all(|n| mm(first, n) == mm(second, n))
}

/// Whether the x87 store that `first` faulted at may have been held back in `second`: what a store raises before it stores isn't
/// all masked (SDM 1, 8.5.1, 8.5.4, 8.5.5), and the exception waits, or something after it can have dropped it.
fn held_back(insns: &[Insn], first: &Outcome, second: &Outcome) -> bool {
    // IM, OM and UM.
    let unmasked = first.fpu.0[FCW] & 0x19 != 0x19;
    // FNSTENV masks them all (SDM 2A).
    let drops = |i: &Insn| {
        matches!(i.op(), Op::Fnclex | Op::Fninit | Op::Fldenv | Op::Fnstenv | Op::Fnsave | Op::Frstor | Op::Fxrstor | Op::Fxrstor64)
            && i.pc() != first.rip
    };
    unmasked && (second.fpu.0[FSW] & 0x80 != 0 || insns.iter().any(drops))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{forms::offered, leeway};

    const RAN: End = End::Vector { vector: 3, code: None, address: None };

    fn page(code: u32, address: u64) -> End {
        End::Vector { vector: PF, code: Some(code), address: Some(address) }
    }

    /// Whether the rules let through `case` that the CPU ended with `a` and the other with `b`, which `change` changes too:
    /// on every CPU, and on AMD's.
    fn why(case: &str, a: End, b: End, change: impl Fn(&mut Outcome)) -> (bool, bool) {
        let case: Case = case.parse().expect("a case");
        let s = case.state(0);
        let mut first = Outcome {
            gpr: s.gpr,
            rip: s.rip,
            rflags: s.rflags,
            selectors: s.seg.map(|s| s.selector),
            fs_base: case.fs_base,
            gs_base: case.gs_base,
            fpu: s.fpu,
            ..Outcome::only(a)
        };
        if first.end == RAN {
            first.rip = case.end() + 1;
        }
        first.fpu.0[3] = 2 << 3;
        first.fpu.0[32] = 1;
        let mut second = Outcome { end: b, ..first.clone() };
        change(&mut second);
        let differences = compare(&case, &first, &second);
        assert!(!differences.is_empty());
        let all = leeway::leeway(&case, &first, &second, &differences).is_some();
        (all, leeway::on_amd(&case, &first, &second, &differences).is_some())
    }

    const NOBODY: (bool, bool) = (false, false);
    const AMD: (bool, bool) = (false, true);
    const ALL: (bool, bool) = (true, true);

    fn same(_: &mut Outcome) {}

    #[test]
    fn operands_that_wrap_are_let_through() {
        // fstp tbyte [di], whose last two bytes are past 64 KiB or at 0; the same where it fits; fstp qword [di]
        let past = "16 user code=db3d rdi=fff8 ds=2b";
        assert_eq!(why(past, page(6, 0), page(6, 0x1_0000), same), ALL);
        assert_eq!(why(past, page(6, 0), page(6, 0x8000), same), NOBODY);
        assert_eq!(why("16 user code=dd1d rdi=fffc ds=2b", page(6, 0), page(6, 0x1_0000), same), NOBODY);
        // The first 8 bytes stored, and another byte.
        let wrote = |at: u64| move |o: &mut Outcome| o.writes = vec![(at, vec![0xee])];
        assert_eq!(why(past, page(6, 0), page(6, 0x1_0000), wrote(0xfff8)), ALL);
        assert_eq!(why(past, page(6, 0), page(6, 0x1_0000), wrote(0xfff7)), NOBODY);
        // fnsave [edi] around 4 GiB: one that faults and one that doesn't, and one that doesn't wrap.
        let on = |o: &mut Outcome| o.rip = 0x1403;
        assert_eq!(why("32 user code=dd37 rdi=ffffffc0", fault(GP), RAN, on), ALL);
        assert_eq!(why("32 user code=dd37 rdi=7000", fault(GP), RAN, on), NOBODY);
        // fbld [edi] over the end, and below it; fld qword [edi]
        let back = |o: &mut Outcome| o.rip = 0x1400;
        assert_eq!(why("32 user code=df27 rdi=fffffff8", RAN, fault(GP), back), ALL);
        assert_eq!(why("32 user code=df27 rdi=fffffff0", RAN, fault(GP), back), NOBODY);
        assert_eq!(why("32 user code=dd07 rdi=fffffffc", RAN, fault(GP), back), NOBODY);
    }

    #[test]
    fn an_operand_may_fault_at_either_end_where_a_segment_that_grows_down_ends() {
        // fbld [edx+edx*8] at fffffff7, as an EPYC 9V45 and the interpreter ended it; and which page or fault else
        let past = "16 user code=67df24d2 rdx=ffffffff ds=73";
        assert_eq!(why(past, page(4, 0xffff_fff7), fault(GP), same), ALL);
        assert_eq!(why(past, page(4, 0xffff_f000), fault(GP), same), NOBODY);
        assert_eq!(why(past, page(6, 0xffff_fff7), fault(GP), same), NOBODY, "it doesn't write");
        assert_eq!(why(past, page(4, 0xffff_fff7), fault(SS), same), NOBODY);
        assert_eq!(why(past, page(4, 0xffff_fff7), fault(GP), |o| o.gpr[0] = 1), NOBODY, "and a register");
        // fbld [edi] up to the last byte, and below the segment; fld qword [edi], which is one piece
        assert_eq!(why("32 user code=df27 rdi=fffffff6 ds=73", page(4, 0xffff_fff6), fault(GP), same), NOBODY);
        assert_eq!(why("32 user code=df27 rdi=4ffc ds=73", page(4, 0x4ffc), fault(GP), same), NOBODY);
        assert_eq!(why("32 user code=dd07 rdi=fffffffc ds=73", page(4, 0xffff_fffc), fault(GP), same), NOBODY);
        // The same operand in a segment of 8 KiB at 4000, which ends long before.
        assert_eq!(why("16 user code=67df24d2 rdx=ffffffff ds=6b", page(4, 0x3ff7), fault(GP), same), NOBODY);
    }

    #[test]
    fn an_alignment_check_of_fxsave_may_be_a_protection_fault() {
        // fxsave [rax], fxrstor [rax]: with the check on and without, and aligned
        for code in ["0fae00", "0fae08"] {
            let run = |rax: u64, flags: u64| why(&format!("64 user code={code} rax={rax:x} flags={flags:x}"), fault(AC), fault(GP), same);
            assert_eq!((run(0x4001, 0x40202), run(0x4001, 0x202), run(0x4010, 0x40202)), (ALL, NOBODY, NOBODY), "{code}");
        }
        // fxrstor ss:[esp] in 16-bit code, over the segment's end: misaligned, and aligned
        let stack = |rsp: u64| why(&format!("16 user code=670fae0ce4 rsp={rsp:x}"), fault(SS), fault(GP), same);
        assert_eq!((stack(0xffff), stack(0xfff0)), (ALL, NOBODY));
        // movaps [rax], xmm0
        assert_eq!(why("64 user code=0f2900 rax=4001 flags=40202", fault(AC), fault(GP), same), AMD);
        assert_eq!(why("64 user code=0f2900 rax=4001", fault(AC), fault(GP), same), NOBODY);
    }

    #[test]
    fn half_an_80_bit_store_is_let_through() {
        let wrote = |at: u64| move |o: &mut Outcome| o.writes = vec![(at, vec![0xee])];
        // fstp tbyte [rax] into the last 8 bytes before a page that isn't writable; fstp qword [rax]
        let half = "64 user code=db38 rax=5ff8";
        assert_eq!(why(half, page(7, 0x6000), page(7, 0x6000), wrote(0x5ff8)), ALL);
        assert_eq!(why(half, page(7, 0x6000), page(7, 0x6000), wrote(0x5ff7)), NOBODY);
        assert_eq!(why("64 user code=dd18 rax=5ffc", page(7, 0x6000), page(7, 0x6000), wrote(0x5ffc)), NOBODY);
    }

    #[test]
    fn what_an_amd_cpu_saves_of_the_x87s_pointers_is_let_through() {
        let wrote = |at: u64| move |o: &mut Outcome| o.writes = vec![(at, vec![0xee])];
        // fnstenv [rax], fnsave [rax]: the instruction's address up to the operand's selector
        for code in ["d930", "dd30"] {
            let case = format!("64 user code={code} rax=4000");
            assert_eq!((why(&case, RAN, RAN, wrote(0x400c)), why(&case, RAN, RAN, wrote(0x401b))), (AMD, AMD));
            assert_eq!((why(&case, RAN, RAN, wrote(0x4008)), why(&case, RAN, RAN, wrote(0x401c))), (NOBODY, NOBODY));
        }
        // The 16-bit format, and fxsave's: MXCSR is between the pointers and its mask.
        let short = "64 user code=66d930 rax=4000";
        assert_eq!((why(short, RAN, RAN, wrote(0x4006)), why(short, RAN, RAN, wrote(0x400e))), (AMD, NOBODY));
        let whole = "64 user code=0fae00 rax=4000";
        assert_eq!((why(whole, RAN, RAN, wrote(0x4006)), why(whole, RAN, RAN, wrote(0x401c))), (AMD, AMD));
        assert_eq!((why(whole, RAN, RAN, wrote(0x4018)), why(whole, RAN, RAN, wrote(0x4004))), (NOBODY, NOBODY));
        // A register as well, a store that saves none of it, and one that faulted.
        let both = |o: &mut Outcome| (o.writes, o.gpr[1]) = (vec![(0x400c, vec![0xee])], 9);
        assert_eq!(why("64 user code=d930 rax=4000", RAN, RAN, both), NOBODY);
        assert_eq!(why("64 user code=d938 rax=400c", RAN, RAN, wrote(0x400c)), NOBODY);
        assert_eq!(why("64 user code=d930 rax=5ff0", page(7, 0x6000), page(7, 0x6000), wrote(0x5ffc)), NOBODY);
    }

    #[test]
    fn amds_faults_are_let_through() {
        let on: fn(&mut Outcome) = |o| o.rip += 4;
        // fnstenv [rax] over the end of a page and on the next, and an address that isn't its.
        let two = "64 user code=d930 rax=7000";
        assert_eq!((why(two, page(6, 0x7000), page(6, 0x701b), same), why(two, page(6, 0x7000), page(6, 0x701c), same)), (AMD, NOBODY));
        // fxsave [rax], misaligned too
        assert_eq!(why("64 user code=0fae00 rax=7008", page(6, 0x7008), fault(GP), same), AMD);
        assert_eq!(why("64 user code=0fae00 rax=7000", page(6, 0x7000), fault(GP), same), NOBODY);
        // maskmovdqu xmm0, xmm1: one half and the other, and movdqu [rdi], xmm0
        assert_eq!(why("64 user code=660ff7c1 rdi=7000", page(6, 0x7000), page(6, 0x7008), same), AMD);
        // maskmovdqu [edi] with its second half at 0, and an address that isn't its
        let wraps = "64 user code=66670ff7c1 rdi=fffffff8";
        assert_eq!(why(wraps, page(6, 0xffff_fff8), page(6, 0), same), AMD);
        assert_eq!(why(wraps, page(6, 0xffff_fff8), page(6, 0x10), same), NOBODY);
        assert_eq!(why("64 user code=f30f7f07 rdi=7000", page(6, 0x7000), page(6, 0x7008), same), NOBODY);
        // movntq [rax], mm0 and movntps [rax], xmm0: TOP from 2 to 0, and ST0 with it.
        let entered: fn(&mut Outcome) = |o| (o.fpu.0[3], o.fpu.0[32], o.fpu.0[32 + 16 * 2]) = (0, 0, 1);
        assert_eq!(why("64 user code=0fe700 rax=7000", page(6, 0x7000), page(6, 0x7000), entered), AMD);
        assert_eq!(why("64 user code=0f2b00 rax=7000", page(6, 0x7000), page(6, 0x7000), entered), NOBODY);
        // fst qword [rax] with #I unmasked, which waits then; masked, with nothing that waits, and with an fnclex after it.
        let held: fn(&mut Outcome) = |o| (o.rip, o.fpu.0[2]) = (o.rip + 4, 0x81);
        assert_eq!(why("64 user code=dd10 rax=7000 fcw=7e03", page(6, 0x7000), RAN, held), AMD);
        assert_eq!(why("64 user code=dd10 rax=7000", page(6, 0x7000), RAN, held), NOBODY);
        assert_eq!(why("64 user code=dd10 rax=7000 fcw=7e03", page(6, 0x7000), RAN, on), NOBODY);
        assert_eq!(why("64 user code=dd10dbe2 rax=7000 fcw=7e03", page(6, 0x7000), RAN, on), AMD);
        assert_eq!(why("64 user code=dd10 rax=4000 fcw=7e03", page(6, 0x4000), RAN, held), NOBODY, "the page is there");
        // The same with fnstenv [rcx], and with nop
        assert_eq!(why("64 user code=dd10d931 rax=7000 rcx=4000 fcw=7e03", page(6, 0x7000), RAN, on), AMD);
        assert_eq!(why("64 user code=dd1090 rax=7000 rcx=4000 fcw=7e03", page(6, 0x7000), RAN, on), NOBODY);
        // fisttp [esi - 5eh]; jns to the byte before it. Seen on an EPYC 9V74.
        assert_eq!(why("32 user code=df4ea279fb fcw=5c00", page(6, 0xffff_ffa2), RAN, |o| o.fpu.0[2] = 0x81), AMD);
        // fld qword [rax]
        assert_eq!(why("64 user code=dd00 rax=7000 fcw=7e03", page(4, 0x7000), RAN, held), NOBODY);
        // movups xmm0, [rax]; fld qword [rax]; and without the check
        assert_eq!(why("64 user code=0f1000 rax=4001 flags=40202", fault(AC), RAN, on), AMD);
        assert_eq!(why("64 user code=dd00 rax=4001 flags=40202", fault(AC), RAN, on), NOBODY);
        assert_eq!(why("64 user code=0f1000 rax=4001", fault(AC), RAN, on), NOBODY);
    }

    #[test]
    fn what_an_amd_cpu_takes_is_let_through() {
        let back: fn(&mut Outcome) = |o| o.rip = 0x1400;
        // ldmxcsr [rax], with bit 17 and without
        assert_eq!(why("64 user code=0fae10 rax=4000", RAN, fault(GP), back), NOBODY);
        // Without the SHA instructions, as on a cloud Xeon of 2.20 GHz, no case is offered one: it is #UD there, and nothing is let through.
        if !offered().has(Feature::SHA) {
            return;
        }
        // sha256rnds2 xmm0, [rax]; aesenc xmm0, [rax]: misaligned or not, and with FS's base
        assert_eq!(why("64 user code=0f38cb00 rax=4001", RAN, fault(GP), back), AMD);
        assert_eq!(why("64 user code=0f38cb00 rax=7001", page(4, 0x7001), fault(GP), same), AMD);
        assert_eq!(why("64 user code=640f38cb00 rax=4000 fsbase=8", RAN, fault(GP), back), AMD);
        assert_eq!(why("64 user code=0f38cb00 rax=4000", RAN, fault(GP), back), NOBODY);
        // In 32-bit code, through DS from the LDT, whose descriptor at 6340h has another base. Seen on an EPYC 7763.
        let through = "32 user code=0f3acca1dc00000009 rcx=a4 ds=6345";
        assert_eq!(why(through, page(4, 0x17f), fault(GP), same), AMD);
        assert_eq!(why("32 user code=0f3acca1dc00000009 rcx=a4 ds=2b", page(4, 0x180), fault(GP), same), NOBODY);
        assert_eq!(why("64 user code=660f38dc00 rax=4001", RAN, fault(GP), back), NOBODY);
    }
}
