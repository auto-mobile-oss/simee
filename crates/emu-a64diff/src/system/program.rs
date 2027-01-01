//! The programs EL0 runs: the branching programs of [`crate::flow`], with words that reach what
//! only a machine has: loads and stores that cross pages, calls of the kernel, masking of
//! interrupts, and code that writes the code that runs after it.
//!
//! X8 and X9 are bases that leave a doubleword half in one page and half in the next (`X8` above
//! `BASE`'s page start, `X9` below it), X10 and X11 (and X12 for the address of the code itself)
//! are what a rewrite of an instruction uses.

use super::asm;
use super::layout::{ALIAS, BASE};
use crate::flow::{NOP, TAIL, word};
use crate::rng::Random;

/// What the extra words of a program may be.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shape {
    /// The kernel's services a program may call with `SVC #n`, n below this.
    pub services: u32,
    /// Words that rewrite a word of the program, and whether they write it through [`ALIAS`].
    pub rewrites: Option<bool>,
    /// The program runs at `HIGH`: what `ADR` reaches has no alias.
    pub high: bool,
    /// Loads and stores across a page's end, through X8 and X9.
    pub crossing: bool,
    /// `MSR DAIFSet` and `DAIFClr`.
    pub masks: bool,
}

/// The base X8 holds: a doubleword at it is half in one page and half in the next.
pub const CROSS_UP: u64 = BASE + 0xff9;
/// The base X9 holds: the same, below BASE.
pub const CROSS_DOWN: u64 = BASE - 7;

/// The service that runs `IC IALLU` and the one that runs `IC IALLUIS`.
pub const IC_IALLU_SERVICE: u32 = 30;
pub const IC_IALLUIS_SERVICE: u32 = 31;

fn crossing(random: &mut Random) -> u32 {
    let rn = if random.below(2) == 0 { 8 } else { 9 };
    let rt = [0u32, 2, 3, 4][random.below(4) as usize];
    let vt = random.below(32) as u32;
    let small = random.below(4) as u32;
    let unscaled = ((random.below(33) as u32).wrapping_sub(16) & 0x1ff) << 12;
    let second = [0u32, 2, 3, 4].into_iter().filter(|&r| r != rt).nth(random.below(3) as usize).unwrap_or(2);
    match random.below(13) {
        0 => 0xf940_0000 | (small << 10) | (rn << 5) | rt,
        1 => 0xf900_0000 | (small << 10) | (rn << 5) | rt,
        2 => 0xa940_0000 | ((small & 3) << 15) | (second << 10) | (rn << 5) | rt,
        3 => 0xa900_0000 | ((small & 3) << 15) | (second << 10) | (rn << 5) | rt,
        4 => 0xf840_0000 | unscaled | (rn << 5) | rt,
        5 => 0xf800_0000 | unscaled | (rn << 5) | rt,
        6 => 0x3dc0_0000 | (small << 10) | (rn << 5) | vt,
        7 => 0x3d80_0000 | (small << 10) | (rn << 5) | vt,
        8 => 0x3cc0_0000 | unscaled | (rn << 5) | vt,
        9 => 0x3c80_0000 | unscaled | (rn << 5) | vt,
        10 => 0x3940_0000 | (small << 10) | (rn << 5) | rt,
        11 => 0x7940_0000 | (small << 10) | (rn << 5) | rt,
        _ => 0xb940_0000 | (small << 10) | (rn << 5) | rt,
    }
}

/// The words that put `word` in the program's slot `target` and make it run: write, clean the data
/// cache, invalidate the instruction cache (by address, or all of it through the kernel), and
/// synchronize. `at` is the slot the sequence starts at.
fn rewrite(random: &mut Random, at: usize, len: usize, shape: &Shape, through_alias: bool, units: &Units) -> Vec<u32> {
    let target = units.target(random, len);
    let new = match word(random, target, len, &|s| units.interior(s)).as_slice() {
        [one] => *one,
        _ => NOP,
    };
    let mut words = asm::mov32(10, new);
    if words.len() == 1 {
        words.push(NOP);
    }
    // ADR reaches 1 MiB: the alias is 256 KiB from the code.
    let alias = through_alias && !shape.high;
    let delta = if alias { ALIAS as i64 - super::layout::CODE as i64 } else { 0 };
    let to = |index: usize| 4 * (target as i64 - (at + index) as i64);
    words.push(asm::adr(11, to(2) + delta));
    words.push(asm::str_w(10, 11));
    words.push(asm::dc_cvau(11));
    words.push(asm::DSB_ISH);
    if random.below(4) == 0 {
        // The whole instruction cache, which EL0 can't invalidate: the kernel does.
        let service = if random.below(2) == 0 { IC_IALLU_SERVICE } else { IC_IALLUIS_SERVICE };
        words.extend([asm::svc(service), asm::ISB, NOP]);
    } else if alias && random.below(2) == 0 {
        // By the name the write used.
        words.extend([asm::ic_ivau(11), asm::DSB_ISH, asm::ISB]);
    } else {
        // By the code's own name.
        words.extend([asm::adr(12, to(6)), asm::ic_ivau(12), asm::DSB_ISH, asm::ISB]);
    }
    // A sequence is ten words whatever it is made of, so that where it is doesn't depend on which.
    words.resize(UNIT, NOP);
    words
}

/// How long a sequence that rewrites a word is: it starts at the first slot of a group of 16, and no
/// branch goes to its other words, or it could skip the cache maintenance the architecture asks
/// for, and a stale instruction would be allowed.
pub const UNIT: usize = 10;

/// Which groups of 16 slots of a program are a sequence that rewrites a word.
#[derive(Clone, Debug, Default)]
pub struct Units(pub Vec<bool>);

impl Units {
    /// Whether `slot` is inside a sequence but not its first word.
    pub fn interior(&self, slot: usize) -> bool {
        self.0.get(slot / 16).is_some_and(|&group| group) && (1..UNIT).contains(&(slot % 16))
    }

    /// The first slots and lengths of the sequences.
    pub fn all(&self) -> Vec<(usize, usize)> {
        self.0.iter().enumerate().filter(|(_, group)| **group).map(|(g, _)| (16 * g, UNIT)).collect()
    }

    /// A slot of a program of `len` words that isn't inside a sequence.
    pub fn target(&self, random: &mut Random, len: usize) -> usize {
        loop {
            let slot = random.below((len - TAIL) as u64) as usize;
            if !self.interior(slot) {
                return slot;
            }
        }
    }
}

/// One slot of a program with `shape`.
fn slot(random: &mut Random, at: usize, len: usize, shape: &Shape, units: &Units) -> Vec<u32> {
    let roll = random.below(100);
    let avoid = |s: usize| units.interior(s);
    match roll {
        0..=2 if shape.services > 0 => vec![asm::svc(random.below(u64::from(shape.services)) as u32)],
        3 if shape.masks => {
            vec![[asm::msr_daifclr(random.below(16) as u32), asm::msr_daifset(random.below(16) as u32)][random.below(2) as usize]]
        }
        4..=10 if shape.crossing => vec![crossing(random)],
        _ => word(random, at, len, &avoid),
    }
}

/// A program of `len` words: what [`crate::flow::program`] is, with the words `shape` allows, and
/// where its sequences that rewrite a word are.
pub fn program(random: &mut Random, len: usize, shape: &Shape) -> (Vec<u32>, Units) {
    assert!(len >= TAIL + 16);
    let groups = (len - TAIL) / 16;
    let units = Units((0..groups).map(|_| shape.rewrites.is_some() && random.below(8) == 0).collect());
    let mut words = Vec::with_capacity(len);
    while words.len() < len - TAIL {
        let at = words.len();
        let mut room = len - TAIL - at;
        // What is made here may not run into the next sequence.
        if let Some(next) = (at / 16 + 1..groups).find(|&g| units.0[g]) {
            room = room.min(16 * next - at);
        }
        let emitted = if at % 16 == 0 && units.0.get(at / 16).copied().unwrap_or(false) {
            rewrite(random, at, len, shape, shape.rewrites.unwrap_or(false), &units)
        } else {
            slot(random, at, len, shape, &units)
        };
        if emitted.len() > room {
            words.push(NOP);
        } else {
            words.extend(emitted);
        }
    }
    for at in len - TAIL..len {
        words.push(asm::b(-(at as i64)));
    }
    (words, units)
}
