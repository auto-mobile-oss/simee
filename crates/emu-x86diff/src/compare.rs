//! Whether two engines ended a case the same way.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use emu_x86cpu::{Segment, rflags};
use emu_x86dec::Mode;

use crate::accesses::{self, Access};
use crate::case::{Case, FCW, FSW, FTW, MXCSR, NAMES, ST, XMM, hex};
use crate::layout::home;
use crate::outcome::{End, Outcome, System};
use crate::undefined::{self, Undefined};

/// One thing that differs, in the two engines' own values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    pub what: String,
    pub first: String,
    pub second: String,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} and {}", self.what, self.first, self.second)
    }
}

/// What differs where an engine failed. Nothing excuses it, not even that both did.
pub const PANIC: &str = "panic";

/// Everything that differs between two outcomes of `case`, but for what the manual leaves undefined.
pub fn compare(case: &Case, first: &Outcome, second: &Outcome) -> Vec<Difference> {
    let panicked = |o: &Outcome| matches!(o.end, End::Panic(_));
    if panicked(first) || panicked(second) {
        return vec![Difference { what: PANIC.into(), first: describe(&first.end), second: describe(&second.end) }];
    }
    // Nearly every case ends here.
    if first == second {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut add = |what: &str, a: String, b: String| {
        if a != b {
            out.push(Difference { what: what.into(), first: a, second: b });
        }
    };
    add("end", describe(&first.end), describe(&second.end));
    if matches!(first.end, End::Shutdown | End::Hang | End::Unsupported(_)) || first.end != second.end {
        return out;
    }
    let ignore = if first.rip == second.rip { undefined::after(case, first) } else { Undefined::default() };
    let number = |n: u64| format!("{n:x}");
    // Which mode it ended in: a case may change it.
    let wide = case.mode == Mode::Bits64;
    let address = if wide { u64::MAX } else { 0xffff_ffff };
    add("rip", number(first.rip & address), number(second.rip & address));
    // RF too: a CPU sets it in the image a fault pushes and clears it in a trap's (SDM 3A 19.3.1.1).
    let flags = |o: &Outcome| o.rflags & rflags::DEFINED & !ignore.flags;
    add("flags", number(flags(first)), number(flags(second)));
    for (n, name) in NAMES.iter().enumerate().take(if wide { 16 } else { 8 }) {
        let value = |o: &Outcome| o.gpr[n] & address & !ignore.gpr[n];
        add(name, number(value(first)), number(value(second)));
    }
    for (n, name) in ["es", "cs", "ss", "ds", "fs", "gs"].iter().enumerate() {
        add(name, number(first.selectors[n].into()), number(second.selectors[n].into()));
    }
    add("fsbase", number(first.fs_base), number(second.fs_base));
    add("gsbase", number(first.gs_base), number(second.gs_base));
    // KVM's own copy of the registers, which is all there is after `hlt`, has no MXCSR.
    if first.end != End::Halt {
        fpu(first, second, wide, &mut add);
    }
    let writes = |o: &Outcome| o.writes.iter().map(|(at, b)| format!("{at:x}:{}", hex(b))).collect::<Vec<_>>().join(" ");
    // The operand is where the registers still say: nothing runs after an instruction that leaves one undefined.
    let undefined = |at: u64| {
        ignore.memory.is_some_and(|m| {
            let a = Access { seg: m.seg, offset: accesses::offset(&m, &first.gpr), size: m.size.into(), write: true };
            let from = accesses::linear(case, first, &a);
            (0..a.size).any(|n| home(from.wrapping_add(n) & address) == at)
        })
    };
    if !changed(case, first, second).into_iter().all(undefined) {
        add("memory", writes(first), writes(second));
    }
    add("ports", format!("{:x?}", first.ports), format!("{:x?}", second.ports));
    if let (Some(a), Some(b)) = (&first.system, &second.system) {
        add("system registers", format!("{:x?}", known(a)), format!("{:x?}", known(b)));
    }
    out
}

/// The addresses of the bytes two outcomes of `case` leave different, as [`crate::layout::PAGES`] has them.
pub fn changed(case: &Case, first: &Outcome, second: &Outcome) -> Vec<u64> {
    if first.writes == second.writes {
        return Vec::new();
    }
    let bytes = |o: &Outcome| -> BTreeMap<u64, u8> {
        o.writes.iter().flat_map(|(at, run)| run.iter().enumerate().map(move |(n, &b)| (at.wrapping_add(n as u64), b))).collect()
    };
    let (a, b) = (bytes(first), bytes(second));
    let left = |m: &BTreeMap<u64, u8>, at| m.get(&at).copied().or_else(|| case.byte(at));
    let all: BTreeSet<u64> = a.keys().chain(b.keys()).copied().collect();
    all.into_iter().filter(|&at| left(&a, at) != left(&b, at)).collect()
}

/// Without what the CPU model doesn't have, or nothing can read: the bits of TSX and of bus lock detection
/// in DR6 and DR7, and the rest of an LDT that isn't there.
fn known(system: &System) -> System {
    let mut s = system.clone();
    s.dr[4] |= 1 << 16 | 1 << 11;
    s.dr[5] &= !(1 << 11);
    if !s.ldt.present() {
        s.ldt = Segment { selector: s.ldt.selector, ..Segment::default() };
    }
    s
}

/// The x87 and SSE registers. FOP, FIP and FDP aren't compared: AMD's CPUs store them only while an
/// exception is pending (APM 5, FXSAVE), and what a guest would see is the host's own address.
fn fpu(first: &Outcome, second: &Outcome, wide: bool, add: &mut impl FnMut(&str, String, String)) {
    if first.fpu == second.fpu {
        return;
    }
    let mut field = |name: &str, at: usize, len: usize| add(name, hex(&first.fpu.0[at..at + len]), hex(&second.fpu.0[at..at + len]));
    field("fcw", FCW, 2);
    field("fsw", FSW, 2);
    field("ftw", FTW, 1);
    field("mxcsr", MXCSR, 4);
    (0..8).for_each(|n| field(&format!("st{n}"), ST + 16 * n, 10));
    (0..if wide { 16 } else { 8 }).for_each(|n| field(&format!("xmm{n}"), XMM + 16 * n, 16));
}

fn describe(end: &End) -> String {
    match end {
        End::Vector { vector, code, address } => {
            let mut s = format!("vector {vector}");
            if let Some(code) = code {
                s += &format!(" code {code:x}");
            }
            if let Some(address) = address {
                s += &format!(" address {address:x}");
            }
            s
        }
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(rip: u64) -> Outcome {
        let mut o = Outcome::only(End::Vector { vector: 3, code: None, address: None });
        o.rip = rip;
        o
    }

    fn names(case: &Case, a: &Outcome, b: &Outcome) -> Vec<String> {
        compare(case, a, b).into_iter().map(|d| d.what).collect()
    }

    #[test]
    fn a_difference_is_named_and_an_undefined_flag_is_none() {
        // and eax, ecx
        let case = Case { code: vec![0x21, 0xc8], ..Case::new(Mode::Bits64, false) };
        let a = ended(case.end() + 1);
        let mut b = a.clone();
        assert!(compare(&case, &a, &b).is_empty());
        b.rflags = rflags::AF;
        assert!(compare(&case, &a, &b).is_empty(), "AF is undefined");
        b.rflags = rflags::RF;
        assert_eq!(names(&case, &a, &b), ["flags"], "RF says how it ended");
        b.rflags = rflags::CF;
        b.gpr[9] = 1;
        b.writes = vec![(0x4000, vec![1])];
        assert_eq!(names(&case, &a, &b), ["flags", "r9", "memory"]);
        b.end = End::Vector { vector: 14, code: Some(2), address: Some(0) };
        assert_eq!(names(&case, &a, &b), ["end"]);
    }

    #[test]
    fn a_wrong_index_of_a_bit_scan_is_a_difference() {
        // bsf eax, ecx: with ZF clear there was a bit to find.
        let case = Case { code: vec![0x0f, 0xbc, 0xc1], ..Case::new(Mode::Bits64, false) };
        let a = ended(case.end() + 1);
        let mut b = a.clone();
        b.gpr[0] = 1;
        assert_eq!(names(&case, &a, &b), ["rax"]);
        let empty = |o: &Outcome| Outcome { rflags: rflags::ZF, ..o.clone() };
        assert!(compare(&case, &empty(&a), &empty(&b)).is_empty());
    }

    #[test]
    fn an_engine_that_panicked_differs_from_any() {
        let case = Case::new(Mode::Bits64, false);
        let panicked = Outcome::only(End::Panic("oh".into()));
        assert_eq!(names(&case, &panicked, &panicked), [PANIC]);
        assert_eq!(names(&case, &ended(0x1401), &panicked), [PANIC]);
    }

    #[test]
    fn a_double_shift_too_far_loses_its_operand_and_no_other_byte() {
        // shld [rax], cx, 17
        let case: Case = "64 user code=660fa40811 rax=4000 mem=4000:0000".parse().expect("a case");
        let a = Outcome { gpr: case.gpr, ..ended(case.end() + 1) };
        let wrote = |at| Outcome { writes: vec![(at, vec![!case.byte(at).unwrap_or(0)])], ..a.clone() };
        assert!(compare(&case, &a, &wrote(0x4001)).is_empty());
        assert_eq!(names(&case, &a, &wrote(0x4002)), ["memory"]);
        assert_eq!(names(&case, &a, &wrote(0x3fff)), ["memory"]);
        // The last page, by an address below 4 GiB.
        let low = Outcome { gpr: [0x1f_f000; 16], ..a.clone() };
        let wrote = |at| Outcome { writes: vec![(at, vec![!case.byte(at).unwrap_or(0)])], ..low.clone() };
        assert!(compare(&case, &low, &wrote(0x7fff_ffff_f001)).is_empty());
        assert_eq!(names(&case, &low, &wrote(0x7fff_ffff_f002)), ["memory"]);
    }

    #[test]
    fn compatibility_mode_has_half_of_each_register_and_half_of_the_registers() {
        let case = Case { code: vec![0x90], ..Case::new(Mode::Bits32, false) };
        let a = ended(case.end() + 1);
        let mut b = a.clone();
        (b.gpr[0], b.gpr[8]) = (1 << 32, 1);
        b.fpu.0[XMM + 16 * 8] = 1;
        assert!(compare(&case, &a, &b).is_empty());
        b.gpr[0] = 1 << 31;
        assert_eq!(names(&case, &a, &b), ["rax"]);
    }
}
