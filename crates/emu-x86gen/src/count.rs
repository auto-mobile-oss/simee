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
    Vector = "blocks with SSE instructions",
    VectorFlags = "of those, the guest's flags are in use at the first",
    VectorWrites = "of those blocks, some XMM register is written",
    VectorComputes = "of those blocks, some instruction may change MXCSR",
    VectorInstructions = "SSE instructions in them",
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
            self.tally_vector(block);
        }
    }

    /// Marks what the block does with XMM registers, one store a register, which leaves the flags alone.
    fn tally_vector(&mut self, block: &[Decoded]) {
        let mut first = None;
        let (mut written, mut count, mut computes) = (0u16, 0, false);
        for (i, d) in block.iter().enumerate() {
            if let Some(w) = vector(d) {
                first.get_or_insert(i);
                written |= w;
                count += 1;
                computes |= d.insn.op() == emu_x86dec::Op::Ldmxcsr || crate::vector::calculates(&d.raw);
            }
        }
        let Some(first) = first else { return };
        self.tally(Tally::Vector, 1);
        self.tally(Tally::VectorInstructions, count);
        // As they are before it: wanted after the one before, or by the block's start.
        self.tally(Tally::VectorFlags, i32::from(first == 0 || block[first - 1].flags_wanted));
        self.tally(Tally::VectorWrites, i32::from(written != 0));
        self.tally(Tally::VectorComputes, i32::from(computes));
        // mov byte ptr gs:[at], 1
        let mut mark = |at: usize| {
            let mut bytes = [0x65, 0xc6, 0x04, 0x25, 0, 0, 0, 0, 1];
            bytes[4..8].copy_from_slice(&(at as u32).to_le_bytes());
            self.asm.bytes(&bytes);
        };
        mark(area::VECTOR_USED);
        if computes {
            mark(area::VECTOR_USED + 4);
        }
        for n in (0..16).filter(|n| written & 1 << n != 0) {
            mark(area::VECTOR_WRITTEN + n);
        }
    }
}

/// The XMM registers it writes, if it is an instruction that needs the guest's XMM registers or MXCSR in the CPU.
fn vector(d: &Decoded) -> Option<u16> {
    use emu_x86dec::{Op, Operand};
    let number = |r: emu_x86dec::Reg| r as usize - emu_x86dec::Reg::XMM0 as usize;
    let mut any = matches!(d.insn.op(), Op::Ldmxcsr | Op::Stmxcsr);
    let mut written = 0;
    for (n, operand) in d.insn.operands().enumerate() {
        if let Operand::Reg(r) = operand
            && r.is_xmm()
        {
            any = true;
            let reads = matches!(d.insn.op(), Op::Comiss | Op::Comisd | Op::Ucomiss | Op::Ucomisd | Op::Ptest | Op::Pcmpistri | Op::Pcmpestri);
            if n == 0 && !reads {
                written |= 1 << number(r);
            }
        }
    }
    if matches!(d.insn.op(), Op::Pcmpistrm | Op::Pcmpestrm) {
        written |= 1;
    }
    any.then_some(written)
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
