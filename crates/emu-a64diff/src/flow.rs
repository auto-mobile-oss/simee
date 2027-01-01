//! Random programs that branch: the translator's blocks end, link and start again where a
//! straight line of words never tests them.
//!
//! A program is a few hundred words at `CODE`. Among its branches of every kind (`B`, `BL`,
//! `B.cond`, `CBZ`, `CBNZ`, `TBZ`, `TBNZ`, and `BR`, `BLR` and `RET` to an address made by `ADR`),
//! each to a word of the program, forward or back, is filler of many kinds: arithmetic of every
//! operand form, flag setting, conditional select, shifts, small constants and zeroes (so that
//! `CBZ` and `CBNZ` go both ways), loads and stores of each size, pairs, each address form,
//! exclusives and atomics (which the translator leaves to the interpreter), the system
//! instructions EL0 may run, and barriers. Some words add their own slot number to a register,
//! which leaves a trace of where the program ran. The last words branch back to the first, so a
//! program that reaches its end goes round again and a run ends wherever its budget does: in the
//! middle of a block or a loop as often as not, which is compared too.
//!
//! X0 and X2 to X4 are written, X1 is the base of the memory, X5 holds a target, X6 counts the
//! loop and X7 adds up the link register: a branch that lands wrong shows in a register. The PC
//! and X30 the run ended on are compared as well.

use crate::exec::{Allowed, Flow, Image, Outcome, State, differences};
use crate::guest::{BASE, DATA};
use crate::rng::Random;

pub(crate) const NOP: u32 = 0xd503_201f;
/// The words a program ends in, each a branch to its first word.
pub(crate) const TAIL: usize = 4;

fn imm19(words: i64) -> u32 {
    ((words as u32) & 0x7_ffff) << 5
}

/// One word of a program of `len` words, for slot `at`. No branch goes to a slot `avoid` names: a
/// program whose words must run in one piece says which those are.
pub(crate) fn word(random: &mut Random, at: usize, len: usize, avoid: &dyn Fn(usize) -> bool) -> Vec<u32> {
    let mut to = random.below((len - TAIL) as u64) as i64;
    for _ in 0..16 {
        if !avoid(to as usize) {
            break;
        }
        to = random.below((len - TAIL) as u64) as i64;
    }
    if avoid(to as usize) {
        return vec![NOP];
    }
    let rel = to - at as i64;
    let regs = [0u32, 2, 3, 4];
    let reg = |random: &mut Random| regs[random.below(4) as usize];
    let (rd, rn, rm) = (reg(random), reg(random), reg(random));
    let imm12 = random.below(4096) as u32;
    let wide = if random.below(4) == 0 { 0 } else { 1 << 31 };
    let cond = random.below(15) as u32;
    match random.below(64) {
        0 => vec![0x1400_0000 | (rel as u32 & 0x03ff_ffff)],
        1 => vec![0x9400_0000 | (rel as u32 & 0x03ff_ffff)],
        2 | 3 => vec![0x5400_0000 | imm19(rel) | cond],
        4 | 5 => vec![0xb400_0000 | imm19(rel) | rn],
        6 | 7 => vec![0xb500_0000 | imm19(rel) | rn],
        8 => vec![0x3400_0000 | imm19(rel) | rn],
        9 => vec![0x3500_0000 | imm19(rel) | rn],
        10..=13 => {
            let bit = random.below(64) as u32;
            let (b5, b40) = (bit >> 5, bit & 31);
            let op = if random.below(2) == 0 { 0x3600_0000 } else { 0x3700_0000 };
            vec![op | (b5 << 31) | (b40 << 19) | (((rel as u32) & 0x3fff) << 5) | rn]
        }
        // ADR X5, target; then BR, BLR or RET through it.
        14..=16 => {
            let bytes = rel * 4;
            let adr = 0x1000_0000 | (((bytes as u32) & 3) << 29) | ((((bytes >> 2) as u32) & 0x7_ffff) << 5) | 5;
            let to_it = [0xd61f_00a0u32, 0xd63f_00a0, 0xd65f_00a0][random.below(3) as usize];
            vec![adr, to_it]
        }
        17 | 18 => vec![0x8b1e_00e7],
        // A counter, so a loop isn't the same trace each time round.
        19 => vec![0x9100_04c6],
        // Arithmetic and logic, register and immediate, 32 and 64 bits.
        20 => vec![wide | 0x1100_0000 | (imm12 << 10) | (rn << 5) | rd],
        21 => vec![wide | 0x5100_0000 | ((imm12 & 0x3ff) << 10) | (rn << 5) | rd],
        22 => vec![wide | 0x7100_001f | (imm12 << 10) | (rn << 5)],
        23 => vec![wide | 0x3100_0000 | (imm12 << 10) | (rn << 5) | rd],
        24 | 25 => {
            let which = random.below(8) as usize;
            let op = [0x0b00_0000u32, 0x4b00_0000, 0x2b00_0000, 0x6b00_0000, 0x0a00_0000, 0x2a00_0000, 0x4a00_0000, 0x6a00_0000][which];
            // Rotation is for the logical forms alone.
            let shift = random.below(if which < 4 { 3 } else { 4 }) as u32;
            vec![wide | op | (shift << 22) | (rm << 16) | ((random.below(32) as u32) << 10) | (rn << 5) | rd]
        }
        26 => vec![0x9b00_7c00 | (rm << 16) | (rn << 5) | rd],
        27 => vec![0x9ac0_0800 | (rm << 16) | (rn << 5) | rd],
        28 => vec![0x9ac0_2000 | ((random.below(4) as u32) << 10) | (rm << 16) | (rn << 5) | rd],
        29 => vec![0xd340_0000 | ((random.below(64) as u32) << 16) | ((random.below(64) as u32) << 10) | (rn << 5) | rd],
        30 => vec![0x9a80_0000 | ((random.below(2) as u32) << 10) | (rm << 16) | (cond << 12) | (rn << 5) | rd],
        31 => vec![0xfa40_0800 | ((random.below(32) as u32) << 16) | (cond << 12) | (rn << 5) | random.below(16) as u32],
        32 => vec![0xdac0_0c00 | (rn << 5) | rd],
        // Small constants and zero, so that the compare and branch forms go both ways.
        33..=35 => vec![0xd280_0000 | ((random.below(3) as u32) << 5) | rd],
        36 => vec![0x9240_0000 | (0x7 << 10) | (rn << 5) | rd],
        // Loads and stores from X1, of each size and address form.
        37 | 38 => vec![0xf940_0000 | (random.below(512) as u32) << 10 | (1 << 5) | rd],
        39 | 40 => vec![0xf900_0000 | (random.below(512) as u32) << 10 | (1 << 5) | rd],
        41 => {
            let (op, scale) =
                [(0x3940_0000u32, 1u64), (0x3900_0000, 1), (0x7940_0000, 2), (0x7900_0000, 2), (0xb940_0000, 4), (0xb900_0000, 4)]
                    [random.below(6) as usize];
            vec![op | ((random.below(4096 / scale) as u32) << 10) | (1 << 5) | rd]
        }
        42 => vec![0xb980_0000 | ((random.below(1024) as u32) << 10) | (1 << 5) | rd],
        // Unscaled, so that an access needn't be aligned.
        43 | 44 => {
            let op = [0xf840_0000u32, 0xf800_0000, 0xb840_0000, 0x3840_0000][random.below(4) as usize];
            vec![op | ((random.below(512) as u32) << 12) | (1 << 5) | rd]
        }
        // Pairs, and the forms that write the base back by a few bytes.
        45 | 46 => {
            let op = [0xa940_0000u32, 0xa900_0000][random.below(2) as usize];
            // A load of a pair into one register is unpredictable.
            let second = regs.into_iter().filter(|&r| r != rd).nth(random.below(3) as usize).unwrap_or(2);
            vec![op | ((random.below(64) as u32) << 15) | (second << 10) | (1 << 5) | rd]
        }
        47 => {
            let (form, op) = [(0x0400u32, 0xf840_0000u32), (0x0c00, 0xf840_0000), (0x0400, 0xf800_0000), (0x0c00, 0xf800_0000)]
                [random.below(4) as usize];
            // By whole doublewords: the exclusives and atomics need X1 aligned.
            let step = ((random.below(9) as u32).wrapping_sub(4).wrapping_mul(8)) & 0x1ff;
            vec![op | form | (step << 12) | (1 << 5) | rd]
        }
        // Exclusives (a store-exclusive's status register is never the one it stores), a compare
        // and swap and two atomics: what the translator leaves to the interpreter.
        48 => vec![0xc85f_7c00 | (1 << 5) | rd],
        49 => {
            let others: Vec<u32> = regs.into_iter().filter(|&r| r != rd).collect();
            vec![0xc800_7c00 | (others[random.below(3) as usize] << 16) | (1 << 5) | rd]
        }
        50 => vec![0xc8a0_7c00 | (rm << 16) | (1 << 5) | rd],
        51 => vec![0xf820_0000 | (rm << 16) | (1 << 5) | rd],
        52 => vec![0xf820_8000 | (rm << 16) | (1 << 5) | rd],
        // System instructions EL0 runs: flags, TPIDR_EL0, barriers, and cache maintenance by
        // address on the memory's page.
        53 => vec![0xd53b_4200 | rd],
        54 => vec![0xd51b_4200 | rd],
        55 => vec![0xd53b_d040 | rd],
        56 => vec![0xd51b_d040 | rd],
        57 => vec![[0xd503_3bbfu32, 0xd503_3b9f, 0xd503_3fdf, 0xd503_339f][random.below(4) as usize]],
        58 => vec![[0xd50b_7421u32, 0xd50b_7b21, 0xd50b_7521][random.below(3) as usize]],
        59..=61 => vec![0x9b00_7c00 | (rm << 16) | (rn << 5) | rd],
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
        let emitted = word(random, at, len, &|_| false);
        // A pair (`ADR`, then the branch) that doesn't fit before the tail becomes a `NOP`.
        if emitted.len() > room {
            words.push(NOP);
        } else {
            words.extend(emitted);
        }
    }
    for at in len - TAIL..len {
        words.push(0x1400_0000 | ((-(at as i64)) as u32 & 0x03ff_ffff));
    }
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
    let found = differences((&a, &first, &one), (&b, &second, &two), &Allowed::default());
    // Both ending alike in a fault would pass: a program runs on memory that is all there and
    // ends only by its budget.
    found.or_else(|| {
        (first.outcome != Outcome::Done || second.outcome != Outcome::Done)
            .then(|| format!("  ended {a}: {:?}, {b}: {:?}\n", first.outcome, second.outcome))
    })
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
            let (small, small_steps) = shrink(reference, other, &words, steps, &state, &image);
            let still = differs(reference, other, &small, small_steps, &state, &image)
                .unwrap_or_else(|| "  (the shrunk program doesn't differ)\n".into());
            let shown: Vec<String> =
                small.iter().enumerate().filter(|(_, w)| **w != NOP).map(|(i, w)| format!("{:#06x}: {w:08x}", 4 * i)).collect();
            found.failures.push(format!(
                "round {round} ({len} words, {steps} steps) from {state:x?}:\n{first}shrunk to {small_steps} steps, the other words NOP:\n{}\n{still}",
                shown.join("\n")
            ));
            if found.failures.len() >= 3 {
                break;
            }
        }
    }
    found
}
