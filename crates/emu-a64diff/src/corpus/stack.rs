//! The general instructions with SP as an operand: `ADD` and `SUB` of an immediate or an extended
//! register with SP as the destination or the first source, and the logical immediates with SP as
//! the destination. Everything else reads register 31 as the zero register.
//!
//! SP is a random value, 16 aligned and never one of the memory's addresses (an executor that
//! runs on a CPU makes those its own).

use emu_a64dec::{Reg, decode};

use super::{Report, general};
use crate::exec::{Allowed, Executor, Image, compare};
use crate::guest::{DATA, MEMORY};
use crate::rng::Random;

/// Whether the instruction names SP in any operand.
fn uses_sp(word: u32) -> bool {
    decode(word).is_some_and(|insn| format!("{:?}", insn.args).contains(&format!("{:?}", Reg::SP)))
}

/// The word with its destination, its first source or both made register 31, if it still reads as
/// the same operation with SP in it.
fn on_stack(random: &mut Random, word: u32, name: &str) -> Option<u32> {
    let first = random.below(3) as usize;
    [0, 1, 2].iter().cycle().skip(first).take(3).find_map(|&which| {
        let out = match which {
            0 => word | 31,
            1 => word | (31 << 5),
            _ => word | 31 | (31 << 5),
        };
        let same = decode(out).and_then(|insn| general::group(&insn)).as_deref() == Some(name);
        (same && uses_sp(out)).then_some(out)
    })
}

/// Runs the groups that have a form with SP, `rounds` cases each, on both executors.
pub fn compare_all(
    reference: &mut dyn Executor,
    other: &mut dyn Executor,
    seed: u64,
    rounds: u64,
    offered: &dyn Fn(emu_a64dec::Feature) -> bool,
) -> Report {
    let mut report = Report::default();
    let mut random = Random(seed);
    let mut bytes = vec![0u8; MEMORY];
    bytes.fill_with(|| random.next() as u8);
    let image = Image::new(bytes);
    let mut groups = general::groups();
    groups.retain(|_, &mut word| decode(word).is_some_and(|insn| !general::is_memory(&insn)));
    for (name, &word) in &groups {
        let insn = decode(word).expect("grouped words decode");
        if !offered(insn.feature()) {
            continue;
        }
        let mut random = Random::of(seed, &format!("stack {name}"));
        let mut counted = false;
        for _ in 0..rounds {
            let varied = general::vary(&mut random, word, name);
            let Some(word) = on_stack(&mut random, varied, name) else { continue };
            if !counted {
                report.groups += 1;
                counted = true;
            }
            let insn = decode(varied).expect("varied words decode");
            let mut state = general::operands(&mut random, &insn, &image.bytes);
            let mut sp = random.value() & !0xf;
            if (DATA..DATA + MEMORY as u64).contains(&sp) {
                sp += 1 << 40;
            }
            state.sp = sp;
            report.compared += 1;
            if let Some(difference) = compare(reference, other, &[word], &state, &image, &Allowed::default()) {
                report.failures.push(format!("{name}: {difference}\n"));
                break;
            }
        }
    }
    report
}
