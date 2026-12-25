//! What a block counts of its own runs when [`crate::HostCpu::count`] asks for it: how it was left, and what it looked up. For
//! measuring: each count costs a load and a store. The words are at [`area::TALLY`].

use crate::alu::{Effect, Kind};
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
    /// What is done with the flags where one came back, up to the end of that block.
    BehindOver = "came back to where the flags are overwritten before anything can see them",
    BehindSaved = "came back to where they are overwritten too, but saved for an access before",
    BehindRead = "came back to where they are read",
    BehindOut = "came back to where they leave with the block",
    ReturnedFar = "came back to an address of 64 bits",
    ReturnHost = "returns that save the flags for their own checks",
    ReturnSaved = "returns that find them saved",
    ReturnKnown = "returns that find them in registers",
    CallHost = "calls that save the flags for their own checks",
    CallSaved = "calls that find them saved",
    CallKnown = "calls that find them in registers",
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

    /// Where a `ret` or `call` finds the flags, one of `kinds`: in the host's only, saved, or in registers.
    pub fn tally_flags(&mut self, kinds: [Tally; 3]) {
        let f = self.flags;
        self.tally(kinds[if f.only_host() { 0 } else { 1 + usize::from(!f.saved) }], 1);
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

/// What `block` does with the flags it begins with.
pub(crate) fn fate(block: &[Decoded]) -> Tally {
    let mut shown = false;
    for d in block {
        if d.shape.reads_flags {
            return Tally::BehindRead;
        }
        if matches!(d.shape.kind, Kind::Flow(_)) {
            break;
        }
        shown |= d.shape.shows_flags();
        match d.shape.flags {
            Effect::Full => return if shown { Tally::BehindSaved } else { Tally::BehindOver },
            // Some of them stay.
            Effect::Part => return Tally::BehindRead,
            Effect::None | Effect::Read => {}
        }
    }
    Tally::BehindOut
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
