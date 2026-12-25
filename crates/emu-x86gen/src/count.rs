//! What a block counts of its own runs when [`crate::HostCpu::count`] asks for it: how it was left, and what it looked up. For
//! measuring: each count costs a load and a store. The words are at [`area::TALLY`].

use emu_x86dec::Op;

use crate::alu::{Effect, Kind, Shape, Use};
use crate::emit::{Address, Bytes, Opcode, Rm};
use crate::flags::{ARITHMETIC, Source};
use crate::flow::Flow;
use crate::mem::Place;
use crate::regs::{SCRATCH, SCRATCH2, STACK, bit};
use crate::{Decoded, Gen, area};

macro_rules! tallies {
    ($($(#[$doc:meta])* $name:ident = $text:literal,)*) => {
        /// Something that is counted; its number is its word's.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Tally {
            $($(#[$doc])* $name,)*
        }

        impl Tally {
            pub const ALL: &[Tally] = &[$(Tally::$name,)*];

            pub const fn name(self) -> &'static str {
                match self {
                    $(Tally::$name => $text,)*
                }
            }
        }
    };
}

tallies! {
    Blocks = "blocks begun",
    /// All of a block's, whether or not it was left in the middle.
    Instructions = "instructions in them",
    JumpSame = "jumps in the page",
    JumpOther = "jumps to another page",
    BranchSame = "conditional branches, both ways in the page",
    BranchOther = "conditional branches that may leave the page",
    NotTaken = "of either, not taken",
    CallSame = "calls in the page",
    CallOther = "calls to another page",
    CallIndirect = "indirect calls",
    JumpIndirect = "indirect jumps",
    Return = "returns",
    Returned = "returns that came back behind their call",
    ReturnedElsewhere = "returns that came back behind another",
    Syscall = "syscall",
    Sysret = "sysretq",
    Through = "blocks that end in the next one",
    Interpret = "blocks that end before the interpreter's",
    Outer = "arrivals from another page",
    OuterWrong = "of those, at another page than linked",
    Poll = "polls",
    Table = "checks in the table",
    Fixed = "checks of a constant address",
    Stack = "checks of the kept entry",
    Shared = "checks in the table that an earlier one of the block covers",
}

impl Gen<'_> {
    /// Adds `by`, with the flags as they were. Changes [`SCRATCH2`].
    pub fn tally(&mut self, what: Tally, by: i32) {
        self.tally_with(SCRATCH2, what, by);
    }

    pub fn tally_with(&mut self, temp: u8, what: Tally, by: i32) {
        if !self.host.count || by == 0 {
            return;
        }
        let word = Rm::area(area::TALLY + 8 * what as usize);
        self.asm.load(temp, word, 8);
        self.asm.lea(temp, Address { base: Some(temp), index: None, disp: by }, 8);
        self.asm.store(word, temp);
    }

    /// At the start of a block.
    pub fn tally_block(&mut self, block: &[Decoded]) {
        if self.host.count {
            self.tally(Tally::Blocks, 1);
            self.tally(Tally::Instructions, block.len() as i32);
            self.tally(Tally::Shared, shared(block));
        }
    }
}

/// How many of the block's accesses have the base register and the direction of an earlier one within 512 bytes, with the register as it was.
fn shared(block: &[Decoded]) -> i32 {
    let mut seen: Vec<(u8, i32, bool)> = Vec::new();
    let mut count = 0;
    for d in block {
        if let Some((Place::Other(sum), access)) = d.shape.memory
            && let Some((base, disp)) = sum.simple()
        {
            // A page that may be written may be read, but not the other way round.
            let covers = |&(b, at, write): &(u8, i32, bool)| b == base && at.abs_diff(disp) < 512 && (write || !access.write);
            if seen.iter().any(covers) {
                count += 1;
            } else {
                seen.push((base, disp, access.write));
            }
        }
        let writes = d.shape.writes(&d.raw);
        seen.retain(|(b, ..)| writes & 1 << b == 0);
    }
    count
}

/// What needed the host's flags for itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Site {
    Table,
    Fixed,
    Stack,
    Poll,
    /// `canonical` of a register, `sysretq`, `cli`, `sti`, `stac`, `rdtsc`, strings, `popfq`.
    Other,
}

/// Why the flags are nowhere but in the host's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The block before left them.
    Entry,
    /// Of registers that still hold what gives them again; saved all the same, it is a source without a record.
    Registers,
    /// A register among those was written since.
    Overwritten,
    IncDec,
    Shift,
    /// `adc` and `sbb`.
    Carry,
    /// `cmp` and `test` with an operand in memory.
    CompareMemory,
    /// A register changed by an operand in memory.
    FromMemory,
    /// Memory changed.
    ToMemory,
    Other,
}

/// What becomes of the flags in the block from an instruction on, that one included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fate {
    /// Read, or kept in part by one that writes the others: which.
    Read(u8),
    /// All overwritten before anything reads them: only a fault shows them.
    Unread,
    /// They leave with the block.
    Out,
}

/// Who gets the flags back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reader {
    /// An instruction that reads them, or keeps some.
    Instruction,
    Branch,
    /// The block's end, with no condition there.
    End,
    /// A point that has no name for where they are.
    Record,
    /// A register of their source is about to change.
    Change,
}

const SITES: [&str; 5] = ["table", "fixed", "stack", "poll", "other"];
const ORIGINS: [&str; 10] = ["entry", "registers", "overwritten", "incdec", "shift", "carry", "cmp-mem", "from-mem", "to-mem", "other"];
const FATES: [&str; 3] = ["read", "unread", "out"];
const MASKS: [&str; 6] = ["zf", "cf", "cf+zf", "sf/of/zf", "all or other", "kept in part"];
const MOVES: [&str; 4] = ["no", "yes", "yes, with a save there", "yes, keeps cf"];
const HOWS: [&str; 3] = ["sahf", "put-off", "again"];
const READERS: [&str; 5] = ["instruction", "branch", "end", "record", "change"];
const ENTRIES: [&str; 4] = ["read", "unread, saved", "unread, never touched", "through"];

const LEAVES: [&str; 4] = ["jump, branch or none", "call", "indirect", "return"];

const FIRST: usize = 0;
const SAVES: usize = FIRST;
const SAVED_READ: usize = SAVES + SITES.len() * ORIGINS.len() * FATES.len();
const FREE: usize = SAVED_READ + MASKS.len();
const MOVED: usize = FREE + 2 * SITES.len();
const BACK: usize = MOVED + SITES.len() * MOVES.len();
const ENTRY: usize = BACK + HOWS.len() * READERS.len();
const NEXT: usize = ENTRY + ENTRIES.len();
const KNOWN: usize = NEXT + 4;
const FLAGLESS: usize = KNOWN + 2;
const OUTER: usize = FLAGLESS + ORIGINS.len();
/// How a block was left behind which its flags had to be brought back for that by `sahf`, by what the next does with them.
const LEFT: usize = OUTER + ENTRIES.len();
const END: usize = LEFT + LEAVES.len() * ENTRIES.len();
/// Not counts: whether the block before left flags that it had brought back for that by `sahf`, or worked out for it, and whether it knew registers
/// that give them.
const PENDING: usize = 504;
const SOURCE: usize = 506;
/// One for each of [`LEAVES`].
const LEAVING: usize = 508;
const _: () = assert!(END <= PENDING);

/// What word `n` of [`area::FLAG_TALLY`] counts.
pub fn flags_tally(n: usize) -> Option<String> {
    let at = |from: usize| n - from;
    Some(match n {
        _ if n >= END => return None,
        _ if n < SAVED_READ => {
            let n = at(SAVES);
            format!("save | {} | {} | {}", SITES[n / 30], ORIGINS[n / 3 % 10], FATES[n % 3])
        }
        _ if n < FREE => format!("saved, then read | {}", MASKS[at(SAVED_READ)]),
        _ if n < MOVED => format!("no save | {} | {}", SITES[at(FREE) / 2], ["saved before", "registers"][at(FREE) % 2]),
        _ if n < BACK => format!("save, check could go up | {} | {}", SITES[at(MOVED) / 4], MOVES[at(MOVED) % 4]),
        _ if n < ENTRY => format!("back | {} | {}", HOWS[at(BACK) / 5], READERS[at(BACK) % 5]),
        _ if n < NEXT => format!("entry flags | {}", ENTRIES[at(ENTRY)]),
        _ if n < KNOWN => format!("back at the end by {} | {} next", ["sahf", "a compare"][at(NEXT) / 2], ["read", "unread"][at(NEXT) % 2]),
        _ if n < FLAGLESS => {
            format!("save of entry flags whose registers the block before knew | {}", ["fate read or out", "unread"][at(KNOWN)])
        }
        _ if n < OUTER => format!("jrcxz poll | {}", ORIGINS[at(FLAGLESS)]),
        _ if n >= LEFT => {
            format!("sahf before | {} | then {}", LEAVES[at(LEFT) / 4], ENTRIES[at(LEFT) % 4])
        }
        _ => format!("arrivals from another page by entry flags | {}", ENTRIES[at(OUTER)]),
    })
}

/// How many words there are.
pub const WORDS: usize = END;

fn word(n: usize) -> Rm {
    Rm::area(area::FLAG_TALLY + 8 * n)
}

fn origin(d: &Decoded) -> Origin {
    let memory = d.shape.memory.is_some();
    let writes = memory && d.shape.memory.is_some_and(|(_, a)| a.write);
    match d.insn.op() {
        Op::Inc | Op::Dec if !memory => Origin::IncDec,
        Op::Shl | Op::Sal | Op::Shr | Op::Sar | Op::Rol | Op::Ror | Op::Rcl | Op::Rcr | Op::Shld | Op::Shrd if !memory => Origin::Shift,
        Op::Adc | Op::Sbb if !memory => Origin::Carry,
        Op::Cmp | Op::Test if memory => Origin::CompareMemory,
        _ if writes => Origin::ToMemory,
        _ if memory => Origin::FromMemory,
        _ => Origin::Other,
    }
}

/// From each instruction on, and for a block that is left in the middle too.
pub(crate) fn fates(block: &[Decoded]) -> Vec<Fate> {
    let mut fate = Fate::Out;
    let mut all: Vec<Fate> = block
        .iter()
        .rev()
        .map(|d| {
            let read = d.insn.flags().read & ARITHMETIC;
            fate = match d.shape.flags {
                _ if d.shape.reads_flags => Fate::Read(match read {
                    0x40 => 0,
                    1 => 1,
                    0x41 => 2,
                    r if r & !0x8c0 == 0 => 3,
                    _ => 4,
                }),
                Effect::Full => Fate::Unread,
                Effect::Part if d.flags_wanted => Fate::Read(5),
                Effect::Part => Fate::Unread,
                Effect::None | Effect::Read => fate,
            };
            fate
        })
        .collect();
    all.reverse();
    all
}

/// Whether its translation uses no scratch register, for one without memory.
fn scratchless(s: &Shape) -> bool {
    let ours = bit(SCRATCH) | bit(SCRATCH2) | bit(STACK);
    let free = |how: Use, r: u8| how == Use::None || ours & bit(r) == 0;
    free(s.reg_is.how, s.reg) && free(s.rm_is.how, s.rm) && (s.kind != Kind::Lea || s.memory.is_some_and(|(p, _)| p.uses() & ours == 0))
}

impl Gen<'_> {
    fn tally_word(&mut self, temp: u8, n: usize) {
        self.asm.load(temp, word(n), 8);
        self.asm.lea(temp, Address { base: Some(temp), index: None, disp: 1 }, 8);
        self.asm.store(word(n), temp);
    }

    /// Adds the word `from` to the word `n`, and makes it 0. Changes r10 and r11.
    fn tally_moved(&mut self, n: usize, from: usize, clear: bool) {
        self.asm.load(SCRATCH, word(from), 8);
        self.asm.load(SCRATCH2, word(n), 8);
        self.asm.lea(SCRATCH2, Address { base: Some(SCRATCH2), index: Some((SCRATCH, 0)), disp: 0 }, 8);
        self.asm.store(word(n), SCRATCH2);
        if clear {
            self.set(from, 0);
        }
    }

    fn set(&mut self, n: usize, value: i32) {
        self.asm.modrm(Opcode::sized(0xc7, 8), 0, word(n), Bytes::None, &value.to_le_bytes());
    }

    fn fate(&self) -> Fate {
        self.fates.get(self.at).copied().unwrap_or(Fate::Out)
    }

    /// What the block does with the flags it finds, a number in [`ENTRIES`].
    fn entry_class(&self) -> usize {
        let fate = self.fates.first().copied().unwrap_or(Fate::Out);
        // Whether a check or poll comes before they are overwritten.
        let end = self.block.iter().position(|d| d.shape.flags == Effect::Full && !d.shape.reads_flags).unwrap_or(self.block.len());
        let until = &self.block[..end];
        let shown = until.iter().any(|d| d.shape.shows_flags()) || self.block.get(end).is_some_and(|d| d.shape.shows_flags());
        match fate {
            Fate::Read(_) => 0,
            Fate::Unread if shown => 1,
            Fate::Unread => 2,
            Fate::Out => 3,
        }
    }

    pub fn tally_outer(&mut self) {
        if self.host.count {
            self.tally_word(SCRATCH2, OUTER + self.entry_class());
        }
    }

    /// At a block's start.
    pub fn tally_entry(&mut self) {
        if !self.host.count {
            return;
        }
        let class = self.entry_class();
        self.tally_word(SCRATCH2, ENTRY + class);
        for n in 0..LEAVES.len() {
            self.tally_moved(LEFT + 4 * n + class, LEAVING + n, true);
        }
        if class != 3 {
            for n in 0..2 {
                self.tally_moved(NEXT + 2 * n + usize::from(class != 0), PENDING + n, true);
            }
        }
    }

    /// Before [`crate::flags::Flags::clobber`] with the same `record`. Changes r11, and r10 for flags of the block before.
    pub fn tally_clobber(&mut self, site: Site, record: bool, place: Option<Place>) {
        if !self.host.count {
            return;
        }
        let f = self.flags;
        let known = f.source.is_some_and(|s: Source| !record || s.record().is_some());
        if f.saved || known || !f.host {
            self.tally_word(SCRATCH2, FREE + 2 * site as usize + usize::from(!f.saved));
            return;
        }
        let origin = self.origin_now();
        let fate = self.fate();
        let n = match fate {
            Fate::Read(_) => 0,
            Fate::Unread => 1,
            Fate::Out => 2,
        };
        self.tally_word(SCRATCH2, SAVES + 30 * site as usize + 3 * origin as usize + n);
        if let Fate::Read(mask) = fate {
            self.tally_word(SCRATCH2, SAVED_READ + usize::from(mask));
        }
        let up = self.goes_up(origin, site, place);
        self.tally_word(SCRATCH2, MOVED + 4 * site as usize + up);
        if origin == Origin::Entry {
            self.tally_moved(KNOWN + usize::from(fate == Fate::Unread), SOURCE, false);
        }
    }

    pub fn tally_flagless(&mut self) {
        if self.host.count {
            let origin = self.origin_now();
            self.tally_word(SCRATCH2, FLAGLESS + origin as usize);
        }
    }

    fn origin_now(&self) -> Origin {
        if self.flags.source.is_some() { Origin::Registers } else { self.origin }
    }

    /// Whether the check could stand before the instruction that made the flags ([`MOVES`]).
    fn goes_up(&self, origin: Origin, site: Site, place: Option<Place>) -> usize {
        if origin == Origin::Entry || site == Site::Other || self.made >= self.at {
            return 0;
        }
        let uses = place.map_or(0, Place::uses);
        let between = &self.block[self.made..self.at];
        if !between.iter().all(|d| d.shape.stays() && scratchless(&d.shape) && d.shape.writes(&d.raw) & uses == 0) {
            return 0;
        }
        let by = &between[0].shape;
        if by.reads_flags || by.flags == Effect::Part {
            3
        } else if self.found_only_host {
            2
        } else {
            1
        }
    }

    /// An instruction has made new flags. `source`: registers give them again.
    pub fn made_flags(&mut self, d: &Decoded, source: bool) {
        self.origin = if source { Origin::Overwritten } else { origin(d) };
        self.made = self.at;
        self.found_only_host = self.found.only_host();
    }

    /// Before the flags are brought back for `who`. Changes `temp`.
    pub fn tally_back(&mut self, temp: u8, who: Reader) {
        if !self.host.count || self.flags.host {
            return;
        }
        let how = match self.flags.source {
            None => 0,
            Some(Source::Compare { .. } | Source::Test { .. }) if !self.worked_out => 1,
            Some(_) => 2,
        };
        self.worked_out = true;
        self.tally_word(temp, BACK + 5 * how + who as usize);
        if who == Reader::End {
            self.set(PENDING + usize::from(how != 0), 1);
            if how == 0 {
                let leave = match self.block.last().map(|d| d.shape.kind) {
                    Some(Kind::Flow(Flow::Call(_) | Flow::Indirect { call: true })) => 1,
                    Some(Kind::Flow(Flow::Indirect { call: false })) => 2,
                    Some(Kind::Flow(Flow::Return(_))) => 3,
                    _ => 0,
                };
                self.set(LEAVING + leave, 1);
            }
        }
    }

    /// The block is about to be left.
    pub fn tally_leave(&mut self) {
        if self.host.count {
            let known = self.flags.source.is_some_and(|s| s.record().is_some());
            self.set(SOURCE, known.into());
        }
    }
}
