//! What a block counts of its own runs when [`crate::HostCpu::count`] asks for it: how it was left, and what it looked up. For
//! measuring: each count costs a load and a store. The words are at [`area::TALLY`].

use crate::emit::{Address, Rm};
use crate::mem::Place;
use crate::regs::SCRATCH2;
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

/// Where the words are that blocks count their own runs in, [`RUNS`] of 4 bytes.
pub const RUNS_AT: u32 = 0x2000_0000;
pub const RUNS: u32 = 1 << 27;
std::thread_local! {
    /// The word of the block that this thread makes next, or 0 for none.
    pub static RUNS_OF: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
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
            let n = RUNS_OF.with(std::cell::Cell::get);
            if n != 0 {
                // An address of its own in the low 2 GiB, without GS.
                let word = Rm::Mem(Address { base: None, index: None, disp: (RUNS_AT + 4 * n) as i32 });
                self.asm.load(SCRATCH2, word, 4);
                self.asm.lea(SCRATCH2, Address { base: Some(SCRATCH2), index: None, disp: 1 }, 4);
                self.asm.modrm(crate::emit::Opcode::sized(0x89, 4), SCRATCH2, word, crate::emit::Bytes::None, &[]);
            }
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
