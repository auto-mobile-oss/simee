//! Whether two engines ended a case the same way.

use std::fmt;

use emu_x86cpu::{Segment, rflags};
use emu_x86dec::Mode;

use crate::case::{Case, FCW, FSW, FTW, MXCSR, NAMES, ST, XMM, hex};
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

/// Everything that differs between two outcomes of `case`, but for what the manual leaves undefined.
pub fn compare(case: &Case, first: &Outcome, second: &Outcome) -> Vec<Difference> {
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
    let ran_out = matches!(first.end, End::Vector { vector: 3, .. });
    let ignore = if first.rip == second.rip { undefined::after(case, first.rip, ran_out) } else { Undefined::default() };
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
    if !ignore.memory {
        add("memory", writes(first), writes(second));
    }
    add("ports", format!("{:x?}", first.ports), format!("{:x?}", second.ports));
    if let (Some(a), Some(b)) = (&first.system, &second.system) {
        add("system registers", format!("{:x?}", known(a)), format!("{:x?}", known(b)));
    }
    out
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
