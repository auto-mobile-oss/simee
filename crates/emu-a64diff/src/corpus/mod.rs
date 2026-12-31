//! The words a comparison runs: grouped by operation and shape so that each group gets its own
//! share of the cases, the same groups every time.

pub mod faults;
pub mod fp;
pub mod general;
pub mod stack;

use emu_a64dec::{Feature, decode};

use crate::exec::{Allowed, Executor, Image, compare};
use crate::guest::{BASE, DATA, MEMORY};
use crate::rng::Random;

/// What [`compare_all`] found.
#[derive(Debug, Default)]
pub struct Report {
    pub groups: usize,
    pub compared: u64,
    /// One entry for each group that differed, with its first difference.
    pub failures: Vec<String>,
}

impl Report {
    /// Panics with the failures, if any, saying how to run them again.
    pub fn assert_clean(&self, seed: u64, rounds: u64) {
        assert!(
            self.failures.is_empty(),
            "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {} groups differ:\n{}",
            self.failures.len(),
            self.failures.iter().cloned().collect::<String>()
        );
    }
}

/// Runs every group of the general and floating point corpus, `rounds` cases each, on both
/// executors from the same state and memory, and reports where they differ. `reference` is the
/// one that is right: the CPU, or the interpreter when a translator is `other`. `offered` says
/// which features to run: what both have.
///
/// A translator's test is this call:
///
/// ```ignore
/// let (seed, rounds) = run_of("translator", 200);
/// let report = compare_all(&mut Interpreter::new(), &mut translator, seed, rounds, &|_| true);
/// report.assert_clean(seed, rounds);
/// ```
pub fn compare_all(
    reference: &mut dyn Executor,
    other: &mut dyn Executor,
    seed: u64,
    rounds: u64,
    offered: &dyn Fn(Feature) -> bool,
) -> Report {
    let mut report = Report::default();
    let mut random = Random(seed);
    let mut bytes = vec![0u8; MEMORY];
    bytes.fill_with(|| random.next() as u8);
    let image = Image::new(bytes);
    let general = general::groups();
    let fp = fp::groups(&mut Random(0x6230));
    report.groups = general.len() + fp.len();
    let failure = |report: &mut Report, name: &str, text: String| report.failures.push(format!("{name}: {text}\n"));
    for (name, &word) in &general {
        let insn = decode(word).expect("grouped words decode");
        if !offered(insn.feature()) {
            continue;
        }
        let mut random = Random::of(seed, name);
        for _ in 0..rounds {
            let word = general::vary(&mut random, word, name);
            let insn = decode(word).expect("varied words decode");
            let state = general::operands(&mut random, &insn, &image.bytes);
            report.compared += 1;
            if let Some(difference) = compare(reference, other, &[word], &state, &image, &Allowed::default()) {
                failure(&mut report, name, difference);
                break;
            }
        }
    }
    for (name, &word) in &fp {
        let insn = decode(word).expect("grouped words decode");
        if !offered(insn.feature()) {
            continue;
        }
        let memory = fp::memory(&insn);
        let mut random = Random::of(seed, name);
        let rounds = if memory { rounds.div_ceil(4) } else { rounds };
        for _ in 0..rounds {
            let word = fp::vary(&mut random, word, name);
            let insn = decode(word).expect("varied words decode");
            let mut state = fp::Values::registers(&mut random, fp::element_bits(&insn));
            if memory {
                state.x[1] = DATA + BASE as u64 + random.below(64);
                state.x[2] = random.below(256);
            }
            let allowed = Allowed { nzcv: fp::either(&insn, &state), ..Allowed::default() };
            report.compared += 1;
            if let Some(difference) = compare(reference, other, &[word], &state, &image, &allowed) {
                failure(&mut report, name, difference);
                break;
            }
        }
    }
    report
}
