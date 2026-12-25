//! `EMU_X86_COUNT=1`: how a vCPU's blocks end, what is left to the interpreter and why. For measuring: blocks that count are slower.

use std::collections::HashMap;
use std::fmt::Write;

use emu_x86dec::{Insn, Op};
use emu_x86gen::Tally;

use crate::Registers;
use crate::spent::Paused;

/// Why the interpreter has an instruction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Why {
    /// A single step, a breakpoint, or one that holds interrupts back; or there is no translated code.
    #[default]
    State,
    /// No block begins with it.
    Alone,
    /// A block ended before it.
    Asked,
    /// Its access found no entry, and none could be made.
    Miss,
    /// There is no block for its place.
    NoPlace,
}

/// An instruction, with the first two bytes from the opcode on: `mov` is several.
type What = (Op, [u8; 2]);

#[derive(Default)]
pub(crate) struct Count {
    pub why: Why,
    interpreted: HashMap<(Option<What>, Why), u64>,
    left: HashMap<&'static str, u64>,
    /// Repeated string instructions: which, whether in user mode, and the bits of how many elements they did.
    repeats: HashMap<(Op, bool, u32), (u64, u64)>,
    pub paused: Paused,
}

impl Count {
    pub fn new() -> Option<Box<Count>> {
        wanted().then(Box::default)
    }

    pub fn interprets(&mut self, insn: Option<&Insn>) {
        let what = insn.map(|i| {
            let bytes = i.opcode().1;
            (i.op(), [bytes[0], bytes.get(1).copied().unwrap_or(0)])
        });
        *self.interpreted.entry((what, self.why)).or_default() += 1;
    }

    pub fn repeats(&mut self, op: Op, user: bool, elements: u64) {
        let of = self.repeats.entry((op, user, 64 - elements.leading_zeros())).or_default();
        *of = (of.0 + 1, of.1.wrapping_add(elements));
    }

    pub fn leaves(&mut self, how: &'static str) {
        *self.left.entry(how).or_default() += 1;
    }

    /// All of it as text, the most first.
    pub fn report(&self, registers: &Registers) -> String {
        let mut text = String::new();
        if let Registers::Area(area) = registers {
            for &what in Tally::ALL {
                let _ = writeln!(text, "{:>14} {}", area.tally(what), what.name());
            }
            let _ = writeln!(text, "{:>14} first TLB's misses", area.misses());
            let s = area.serialized();
            for (n, why) in [(s.wanted, "a new block or a forgotten one"), (s.all, "links"), (s.moved, "a move to another CPU")] {
                let _ = writeln!(text, "{n:>14} serialized on the way in: {why}");
            }
        }
        let mut left: Vec<_> = self.left.iter().collect();
        left.sort_by_key(|(how, n)| (std::cmp::Reverse(**n), **how));
        for (how, n) in left {
            let _ = writeln!(text, "{n:>14} left: {how}");
        }
        let mut repeats: Vec<_> = self.repeats.iter().map(|(k, v)| (*v, format!("{k:?}"))).collect();
        repeats.sort_by(|a, b| b.cmp(a));
        for ((n, elements), what) in repeats.iter().take(40) {
            let _ = writeln!(text, "{n:>14} repeated, {elements} elements: {what} (operation, user mode, bits of the length)");
        }
        let mut ops: Vec<_> = self.interpreted.iter().map(|((op, why), n)| (*n, format!("{op:x?}, {why:?}"))).collect();
        ops.sort_by(|a, b| b.cmp(a));
        for (n, what) in ops.iter().take(60) {
            let _ = writeln!(text, "{n:>14} interpreted: {what}");
        }
        text
    }
}

pub(crate) fn wanted() -> bool {
    std::env::var("EMU_X86_COUNT").is_ok_and(|v| v != "0")
}
