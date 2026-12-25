//! `EMU_X86_COUNT=1`: how a vCPU's blocks end, what is left to the interpreter and why. For measuring: blocks that count are slower.

use std::collections::{HashMap, HashSet};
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
    pub paused: Paused,
}

/// Of every vCPU: which offsets in a page of RAM have had a block, and which of them each address of the page has had one at.
#[derive(Default)]
struct PagesOfCode {
    frames: HashMap<(u64, bool), HashSet<u16>>,
    /// How many of the frame's were known when the page got its first block, and which it had, with whether each was known then.
    pages: HashMap<(u64, u64, bool), (HashSet<u16>, HashSet<u16>)>,
    blocks: [u64; 2],
    /// Of each block, by the number of its word: whether it is a program's, and whether its RAM had one there before.
    made: Vec<(bool, bool)>,
}

static SAID: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
static PAGES: std::sync::LazyLock<std::sync::Mutex<PagesOfCode>> = std::sync::LazyLock::new(std::sync::Mutex::default);

/// A block is made or copied: its address, page of RAM, and whether it is a program's.
pub(crate) fn new_block(pc: u64, frame: u64, user: bool) -> u32 {
    emu_x86run::runs_begin();
    let mut all = PAGES.lock().expect("a count");
    let all = &mut *all;
    let offset = (pc & 0xfff) as u16;
    let known = all.frames.entry((frame, user)).or_default();
    let page = all.pages.entry((frame, pc & !0xfff, user)).or_insert_with(|| (known.clone(), HashSet::new()));
    page.1.insert(offset);
    let had = !known.insert(offset);
    all.blocks[usize::from(user)] += 1;
    if all.made.len() + 1 >= emu_x86gen::RUNS as usize {
        return 0;
    }
    all.made.push((user, had));
    all.made.len() as u32
}

/// What [`new_block`] was told: pages, blocks there were for their RAM at the first one, blocks they had, and those in both.
fn pages_of_code() -> String {
    let all = PAGES.lock().expect("a count");
    let mut text = String::new();
    for user in [false, true] {
        let of = || all.pages.iter().filter(move |(k, _)| k.2 == user).map(|(_, v)| v);
        let who = if user { "user" } else { "kernel" };
        let _ = writeln!(text, "{:>14} {who} blocks made or copied", all.blocks[usize::from(user)]);
        let _ = writeln!(text, "{:>14} {who} pages of code, by address and RAM", of().count());
        let _ = writeln!(text, "{:>14} {who} pages whose RAM had blocks before", of().filter(|v| !v.0.is_empty()).count());
        let _ = writeln!(text, "{:>14} {who} blocks that their RAM had before", of().map(|v| v.0.len()).sum::<usize>());
        let _ = writeln!(text, "{:>14} {who} different blocks that they had", of().map(|v| v.1.len()).sum::<usize>());
        let _ = writeln!(text, "{:>14} {who} blocks in both", of().map(|v| v.0.intersection(&v.1).count()).sum::<usize>());
        for had in [false, true] {
            // By the bits of how often each ran.
            let mut by = [(0u64, 0u64); 33];
            for (n, _) in all.made.iter().enumerate().filter(|(_, m)| **m == (user, had)) {
                let runs = emu_x86run::runs(n as u32 + 1);
                let of = &mut by[32 - runs.leading_zeros() as usize];
                *of = (of.0 + 1, of.1 + u64::from(runs));
            }
            let what = if had { "had before" } else { "new to its RAM" };
            for (bits, (blocks, runs)) in by.iter().enumerate().filter(|(_, b)| b.0 != 0) {
                let _ = writeln!(text, "{blocks:>14} blocks, {who}, {what}, that ran below 2^{bits:02}");
                let _ = writeln!(text, "{runs:>14} runs, {who}, {what}, of those below 2^{bits:02}");
            }
        }
    }
    text
}

impl Count {
    /// An instruction that goes on in the next page.
    pub fn crosses(&mut self, insn: &Insn, pc: u64, user: bool) {
        if (pc & 0xfff) + insn.bytes().len() as u64 > 0x1000 {
            self.leaves(if user {
                "(of the interpreter's) over two pages, a program's"
            } else {
                "(of the interpreter's) over two pages, the kernel's"
            });
        }
    }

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
        // Of all vCPUs, by whoever is first.
        if !std::mem::replace(&mut *SAID.lock().expect("a count"), true) {
            text += &pages_of_code();
        }
        let mut left: Vec<_> = self.left.iter().collect();
        left.sort_by_key(|(how, n)| (std::cmp::Reverse(**n), **how));
        for (how, n) in left {
            let _ = writeln!(text, "{n:>14} left: {how}");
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
