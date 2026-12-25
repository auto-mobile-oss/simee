//! The code cache's memory. Written by piece 4.

use emu_x86cache::Patch;

use crate::{Error, NotBuilt, not_built};

/// The code cache's memory: written through one mapping, run through another.
#[derive(Debug)]
pub struct CodeMemory {
    never: NotBuilt,
}

impl CodeMemory {
    /// Not built yet: [`Error::Unavailable`].
    pub fn new(_bytes: u32) -> Result<CodeMemory, Error> {
        not_built()
    }

    pub fn write(&self, _at: u32, _code: &[u8]) {
        match self.never {}
    }

    pub fn patch(&self, _p: Patch) {
        match self.never {}
    }

    /// Returns when no thread can still run what was patched before.
    pub fn serialize(&self) {
        match self.never {}
    }
}
