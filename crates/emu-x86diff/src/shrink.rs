//! Makes a case that shows a difference as small as it gets.

use crate::case::{Case, FTW, MXCSR, ST, XMM};
use crate::layout::PAGES;

/// The smallest case found that `differs` still says yes to. Each step tries one thing less or plainer and
/// keeps what still differs, until a whole round finds nothing.
///
/// `differs` should ask for the same kind of difference as the first, or this may walk to another bug.
pub fn shrink(case: &Case, mut differs: impl FnMut(&Case) -> bool) -> Case {
    let mut best = case.clone();
    // Each round removes something, so a few are enough; the bound only ends a `differs` that wavers.
    for _ in 0..20 {
        let before = best.clone();
        instructions(&mut best, &mut differs);
        prefixes(&mut best, &mut differs);
        for smaller in plainer(&best) {
            // Each was made from the best at the start of the round: apply it to what is best now.
            let next = smaller(&best);
            if next != best && differs(&next) {
                best = next;
            }
        }
        if best == before {
            break;
        }
    }
    best
}

/// Leaves out instructions, from the last to the first.
fn instructions(best: &mut Case, differs: &mut impl FnMut(&Case) -> bool) {
    let mut n = best.instructions().len();
    while n > 0 {
        n -= 1;
        let insns = best.instructions();
        let Some(insn) = insns.get(n) else { continue };
        if insns.len() == 1 {
            return;
        }
        let start = (insn.pc() - best.at) as usize;
        let mut next = best.clone();
        // The last may end in the `int3`s that follow.
        next.code.drain(start..(start + insn.len()).min(best.code.len()));
        if differs(&next) {
            *best = next;
        }
    }
}

/// Leaves out prefixes that make no difference.
fn prefixes(best: &mut Case, differs: &mut impl FnMut(&Case) -> bool) {
    let mut n = 0;
    while n < best.code.len() {
        if best.code.len() > 1 && matches!(best.code[n], 0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3 | 0x40..=0x4f) {
            let mut next = best.clone();
            next.code.remove(n);
            // Only a prefix: the rest is the same operation.
            let same = next.instructions().iter().map(|i| i.op()).eq(best.instructions().iter().map(|i| i.op()));
            if same && differs(&next) {
                *best = next;
                continue;
            }
        }
        n += 1;
    }
}

type Step = Box<dyn Fn(&Case) -> Case>;

fn step(change: impl Fn(&mut Case) + 'static) -> Step {
    Box::new(move |case| {
        let mut next = case.clone();
        change(&mut next);
        next
    })
}

/// Changes to the state, each to something plainer.
fn plainer(case: &Case) -> Vec<Step> {
    let plain = Case::new(case.mode, case.kernel);
    let mut out: Vec<Step> = Vec::new();
    let p = plain.clone();
    out.push(step(move |c| c.fpu = p.fpu.clone()));
    let p = plain.clone();
    out.push(step(move |c| c.at = p.at));
    out.push(step(|c| c.memory.clear()));
    out.extend((0..case.memory.len()).rev().map(|n| {
        step(move |c| {
            if n < c.memory.len() {
                c.memory.remove(n);
            }
        })
    }));
    out.push(step(|c| c.memory.iter_mut().for_each(|(_, bytes)| bytes.fill(0))));
    let p = plain.clone();
    out.push(step(move |c| c.rflags = p.rflags));
    for bit in (0..22).filter(|b| (case.rflags ^ plain.rflags) >> b & 1 != 0) {
        let to = plain.rflags & 1 << bit;
        out.push(step(move |c| c.rflags = c.rflags & !(1 << bit) | to));
    }
    let p = plain.clone();
    out.push(step(move |c| (c.data, c.fs_base, c.gs_base) = (p.data, 0, 0)));
    for n in 0..16 {
        let value = case.gpr[n];
        let p = plain.gpr[n];
        if value == p {
            continue;
        }
        let mut simpler = vec![0, 1];
        // An address: its page's start, or the first data page's.
        if PAGES.iter().any(|page| page.linear == value & !0xfff) {
            simpler.extend([value & !0xfff, 0x4000, 0x4000 | value & 0xfff]);
        }
        simpler.extend([value & 0xff, value & 0xffff, value & 0xffff_ffff]);
        simpler.extend((0..8).map(|b| value & !(0xff << (8 * b))));
        out.extend(
            std::iter::once(p)
                .chain(simpler)
                .filter(|&v| v != value && v <= value.max(p))
                .map(|v| step(move |c| c.gpr[n] = v.min(c.gpr[n].max(p)))),
        );
    }
    for (at, len) in
        (0..8).map(|n| (ST + 16 * n, 10)).chain((0..16).map(|n| (XMM + 16 * n, 16))).chain([(0, 2), (2, 2), (FTW, 1), (MXCSR, 4)])
    {
        let to = plain.fpu.0[at..at + len].to_vec();
        out.push(step(move |c| c.fpu.0[at..at + len].copy_from_slice(&to)));
        if len > 8 {
            out.push(step(move |c| c.fpu.0[at..at + 8].fill(0)));
            out.push(step(move |c| c.fpu.0[at + 8..at + len].fill(0)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use emu_x86dec::{Form, Mode};

    use super::*;
    use crate::forms::Group;
    use crate::generate::Generator;

    /// A bug that needs one form, a bit in one register and one flag: nothing else is left in the case.
    #[test]
    fn only_what_the_difference_needs_is_left() {
        let generator = Generator::new(Mode::Bits64, &[Group::Integer]);
        let wrong = |c: &Case| {
            let there = c.instructions().iter().any(|i| i.form() == Form::Adc_r64_rm64);
            there && c.gpr[9] >> 13 & 1 != 0 && c.rflags & 1 != 0
        };
        let mut found = 0;
        for seed in 0..400 {
            let case = generator.case(Form::Adc_r64_rm64, seed).expect("a case");
            if !wrong(&case) {
                continue;
            }
            found += 1;
            let small = shrink(&case, wrong);
            assert!(wrong(&small));
            assert_eq!(small.instructions().len(), 1, "{small}");
            assert_eq!(small.rflags, Case::new(Mode::Bits64, small.kernel).rflags | 1, "{small}");
            assert!((0..16).all(|n| n == 9 || n == 4 || small.gpr[n] == 0), "{small}");
            assert!(small.memory.is_empty() && small.gpr[9] & !0xff00 == 0, "{small}");
        }
        assert!(found > 40, "{found}");
    }
}
