//! Random programs that branch: the translator's blocks end, link and start again where a
//! straight line of words never tests them.
//!
//! A program is a few hundred words at [`CODE`]. Its filler is arithmetic that leaves a trace of
//! where it ran (each word adds its own number), flag setting, and loads and stores from X1; among
//! it are branches of every kind (`B`, `BL`, `B.cond`, `CBZ`, `CBNZ`, `TBZ`, `TBNZ`, and `BR`,
//! `BLR` and `RET` to an address made by `ADR`), each to a word of the program, forward or back.
//! The last words are `B .`, so no program leaves its page. A run is a number of steps, which
//! ends in the middle of a loop as often as not: what the translator does at the edge of its
//! budget is compared too.
//!
//! X0 and X2 to X4 are written, X1 is the base of the memory, X5 holds a target, X6 counts the
//! loop and X7 adds up the link register: a branch that lands wrong shows in a register.

use crate::exec::{Allowed, Flow, Image, State, differences};
use crate::guest::{BASE, DATA};
use crate::rng::Random;

const NOP: u32 = 0xd503_201f;
/// The words a program ends in, each `B .`.
const TAIL: usize = 4;

fn imm19(words: i64) -> u32 {
    ((words as u32) & 0x7_ffff) << 5
}

/// One word of a program of `len` words, for slot `at`.
fn word(random: &mut Random, at: usize, len: usize) -> Vec<u32> {
    let target = |random: &mut Random| random.below((len - TAIL) as u64) as i64;
    let to = target(random);
    let rel = to - at as i64;
    let reg = |random: &mut Random| [0u32, 2, 3, 4][random.below(4) as usize];
    let (rd, rn) = (reg(random), reg(random));
    let imm12 = random.below(4096) as u32;
    match random.below(24) {
        0 => vec![0x1400_0000 | (rel as u32 & 0x03ff_ffff)],
        1 => vec![0x9400_0000 | (rel as u32 & 0x03ff_ffff)],
        2 | 3 => vec![0x5400_0000 | imm19(rel) | random.below(15) as u32],
        4 => vec![0xb400_0000 | imm19(rel) | rn],
        5 => vec![0xb500_0000 | imm19(rel) | rn],
        6 => vec![0x3400_0000 | imm19(rel) | rn],
        7 => vec![0x3500_0000 | imm19(rel) | rn],
        8 | 9 => {
            let bit = random.below(64) as u32;
            let (b5, b40) = (bit >> 5, bit & 31);
            let op = if random.below(2) == 0 { 0x3600_0000 } else { 0x3700_0000 };
            vec![op | (b5 << 31) | (b40 << 19) | (((rel as u32) & 0x3fff) << 5) | rn]
        }
        // ADR X5, target; then BR, BLR or RET through it.
        10 | 11 => {
            let bytes = rel * 4;
            let adr = 0x1000_0000 | (((bytes as u32) & 3) << 29) | ((((bytes >> 2) as u32) & 0x7_ffff) << 5) | 5;
            let to_it = [0xd61f_00a0u32, 0xd63f_00a0, 0xd65f_00a0][random.below(3) as usize];
            vec![adr, to_it]
        }
        12 | 13 => vec![0x8b1e_00e7],
        // A counter, so a loop isn't the same trace each time round.
        14 => vec![0x9100_04c6],
        15 => vec![0x9100_0000 | (imm12 << 10) | (rn << 5) | rd],
        16 => vec![0xd100_0000 | ((imm12 & 0x3ff) << 10) | (rn << 5) | rd],
        17 => vec![0xf100_001f | (imm12 << 10) | (rn << 5)],
        18 => vec![0xb100_0000 | (imm12 << 10) | (rn << 5) | rd],
        19 => vec![0x9b00_7c00 | (reg(random) << 16) | (rn << 5) | rd],
        // A load and a store of a doubleword from X1, within the memory's window.
        20 => vec![0xf940_0000 | (random.below(512) as u32) << 10 | (1 << 5) | rd],
        21 => vec![0xf900_0000 | (random.below(512) as u32) << 10 | (1 << 5) | rd],
        22 => vec![0xeb00_001f | (rn << 16) | (rd << 5)],
        // The trace: this slot's number.
        _ => vec![0x9100_0000 | (((at as u32) & 0xfff) << 10) | (rd << 5) | rd],
    }
}

/// A program of `len` words (at least `TAIL` + 16).
pub fn program(random: &mut Random, len: usize) -> Vec<u32> {
    assert!(len >= TAIL + 16);
    let mut words = Vec::with_capacity(len);
    while words.len() < len - TAIL {
        let at = words.len();
        let room = len - TAIL - at;
        let emitted = word(random, at, len);
        // A pair (`ADR`, then the branch) that doesn't fit before the tail becomes a `NOP`.
        if emitted.len() > room {
            words.push(NOP);
        } else {
            words.extend(emitted);
        }
    }
    words.extend([0x1400_0000; TAIL]);
    words
}

/// The registers and flags a program starts from: random, with X1 at the memory's base.
pub fn start(random: &mut Random) -> State {
    let mut state = State::new();
    for n in 0..8 {
        state.x[n] = random.value();
    }
    state.x[1] = DATA + BASE as u64;
    // A branch may land on the second word of a pair, with the `ADR` not run: X5 is always a word of the program.
    state.x[5] = crate::guest::CODE;
    state.x[6] = 0;
    state.x[7] = 0;
    state.nzcv = (random.next() & 0xf) << 28;
    state
}

/// Whether the two executors run `words` for `steps` steps to the same end.
fn differs(reference: &mut dyn Flow, other: &mut dyn Flow, words: &[u32], steps: usize, state: &State, image: &Image) -> Option<String> {
    let (mut one, mut two) = (image.clone(), image.clone());
    let first = reference.run_flow(words, steps, state, &mut one);
    let second = other.run_flow(words, steps, state, &mut two);
    let (a, b) = (reference.name(), other.name());
    differences((&a, &first, &one), (&b, &second, &two), &Allowed::default())
}

/// What [`compare_flows`] found.
#[derive(Debug, Default)]
pub struct Found {
    pub programs: u64,
    pub failures: Vec<String>,
}

impl Found {
    pub fn assert_clean(&self, seed: u64, rounds: u64) {
        assert!(
            self.failures.is_empty(),
            "A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}: {} programs differ:\n{}",
            self.failures.len(),
            self.failures.join("\n")
        );
    }
}

/// Replaces each word with a `NOP` while the two still differ, and then shortens the run: what is
/// left is what a person reads. The program's length doesn't change, so its branches still land.
pub fn shrink(
    reference: &mut dyn Flow,
    other: &mut dyn Flow,
    words: &[u32],
    steps: usize,
    state: &State,
    image: &Image,
) -> (Vec<u32>, usize) {
    let mut words = words.to_vec();
    let mut steps = steps;
    loop {
        let mut changed = false;
        let mut cut = steps / 2;
        while cut >= 1 {
            if steps > cut && differs(reference, other, &words, steps - cut, state, image).is_some() {
                steps -= cut;
                changed = true;
            } else {
                cut /= 2;
            }
        }
        for i in 0..words.len() {
            if words[i] == NOP {
                continue;
            }
            let held = words[i];
            words[i] = NOP;
            if differs(reference, other, &words, steps, state, image).is_some() {
                changed = true;
            } else {
                words[i] = held;
            }
        }
        if !changed {
            return (words, steps);
        }
    }
}

/// Runs `rounds` random programs of the lengths a block is made of and more on both, from the same
/// registers and memory, and reports each that differs with its shrunk form and the seed.
pub fn compare_flows(reference: &mut dyn Flow, other: &mut dyn Flow, seed: u64, rounds: u64) -> Found {
    let mut found = Found::default();
    let mut random = Random::of(seed, "flow");
    let mut bytes = vec![0u8; crate::guest::MEMORY];
    bytes.fill_with(|| random.next() as u8);
    let image = Image::new(bytes);
    for round in 0..rounds {
        let len = [24, 64, 200, 600][random.below(4) as usize];
        let words = program(&mut random, len);
        let state = start(&mut random);
        let steps = 1 + random.below(3 * len as u64) as usize;
        found.programs += 1;
        if let Some(first) = differs(reference, other, &words, steps, &state, &image) {
            let (small, steps) = shrink(reference, other, &words, steps, &state, &image);
            let shown: Vec<String> =
                small.iter().enumerate().filter(|(_, w)| **w != NOP).map(|(i, w)| format!("{:#06x}: {w:08x}", 4 * i)).collect();
            found.failures.push(format!(
                "round {round} ({len} words, {steps} steps) from {state:x?}:\n{first}shrunk, the other words NOP:\n{}\n",
                shown.join("\n")
            ));
            if found.failures.len() >= 3 {
                break;
            }
        }
    }
    found
}
