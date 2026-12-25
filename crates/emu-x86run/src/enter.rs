//! Into translated code and out again. Written by piece 4.

use emu_x86cache::{Block, BlockId};
use emu_x86cpu::Exception;
use emu_x86walk::Access;

use crate::{Area, CodeMemory, Memory};

/// Why generated code stopped. RIP is the instruction to go on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// No TLB entry allows this access, by the instruction at RIP.
    Miss { va: u64, access: Access },
    /// RIP has no block yet, or this exit isn't linked to it.
    NoBlock { from: Option<(BlockId, u16)> },
    /// A poll found the request word set.
    Request,
    /// The instruction at RIP is for the interpreter.
    Interpret,
    /// A host fault that is the guest's.
    Exception(Exception),
}

impl Area {
    /// Runs from `at` until generated code needs something. `state` is exact when it returns.
    pub fn run(&mut self, _code: &CodeMemory, _memory: &Memory, _at: Block) -> Left {
        match self.never {}
    }
}
