//! What a block counts of its own runs when [`crate::HostCpu::count`] asks for it: how it was left, and what it looked up. For
//! measuring: each count costs a load and a store. The words are at [`area::TALLY`].

use crate::emit::{Address, Alu, Bytes, Opcode, Rm};
use crate::mem::Place;
use crate::regs::{RBP, SCRATCH, SCRATCH2};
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
    SamePage = "checks in the table in the page of the block's last one",
    SamePageBefore = "a block's first check in the table, in the page of the last one before it",
    FirstTable = "a block's first check in the table",
    InStack = "checks in the table that the kept entry covers",
    InStackFrame = "of those, off rbp",
    Frame = "checks in the table off rbp",
    Group = "checks of a whole group",
    Member = "accesses that a group's check did for",
    Copy = "regions gone through with a check for each access",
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

    /// For a check in the table, with its address in r10 and the host's flags free.
    pub fn tally_page(&mut self, place: Place) {
        if !self.host.count {
            return;
        }
        let first = self.table_checks == 0;
        self.table_checks += 1;
        let last = Rm::area(area::SPILL + 8 * (area::SPILL_WORDS - 1));
        self.asm.load(SCRATCH2, last, 8);
        self.asm.store(last, SCRATCH);
        self.asm.modrm(Opcode::sized(0x33, 8), SCRATCH2, Rm::Reg(SCRATCH), Bytes::None, &[]);
        self.asm.alu_imm(Alu::Cmp, Rm::Reg(SCRATCH2), 4096, 8);
        // jae
        self.asm.bytes(&[0x73, 0]);
        let at = self.asm.here() - 1;
        self.tally(if first { Tally::SamePageBefore } else { Tally::SamePage }, 1);
        self.asm.land_short(at);
        if first {
            self.tally(Tally::FirstTable, 1);
        }
        let frame = matches!(place, Place::Other(s) if s.base == Some(RBP) && s.index.is_none() && s.segment.is_none());
        if frame {
            self.tally(Tally::Frame, 1);
        }
        self.asm.mov(SCRATCH2, SCRATCH);
        let entry = area::STACK_ENTRY[usize::from(self.mode.cpl() == 3)];
        self.asm.modrm(Opcode::sized(0x33, 8), SCRATCH2, Rm::area(entry), Bytes::None, &[]);
        self.asm.alu_imm(Alu::Cmp, Rm::Reg(SCRATCH2), 4096, 8);
        self.asm.bytes(&[0x73, 0]);
        let at = self.asm.here() - 1;
        self.tally(Tally::InStack, 1);
        if frame {
            self.tally(Tally::InStackFrame, 1);
        }
        self.asm.land_short(at);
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
