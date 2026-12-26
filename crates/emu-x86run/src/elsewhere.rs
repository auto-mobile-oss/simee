//! The crate on a host that can't run translated code: the constructors say so, and no value of these
//! types can exist, so nothing else here can be called.

use std::convert::Infallible;
use std::time::Instant;

use emu_x86cache::{Block, BlockId, PageId, Patch};
use emu_x86cpu::{CodeMode, CpuState, Exception};
use emu_x86dec::{Insn, Model};
use emu_x86gen::{Key, Tally};
use emu_x86walk::tlb::{Entry, Flush};

use crate::{Blocks, Error, HostPage, Left, Memory, Serialized};

fn unavailable<T>() -> Result<T, Error> {
    Err(Error::Unavailable("simee's own x86-64 CPU runs on x86-64 Linux only".into()))
}

#[derive(Debug)]
pub struct CodeMemory {
    never: Infallible,
}

impl CodeMemory {
    pub fn new(_bytes: u32) -> Result<CodeMemory, Error> {
        unavailable()
    }

    pub fn write(&self, _at: u32, _code: &[u8]) {
        match self.never {}
    }

    pub fn write_block(&self, _id: BlockId, _at: u32, _code: &[u8]) {
        match self.never {}
    }

    pub fn patch(&self, _p: Patch) {
        match self.never {}
    }

    pub fn serialize(&self) {
        match self.never {}
    }
}

#[derive(Clone, Debug)]
pub struct Remote {
    never: Infallible,
}

impl Remote {
    pub fn request(&self, _bits: u32) {
        match self.never {}
    }

    pub fn clear_write_tags(&self, _frame: u64) {
        match self.never {}
    }

    pub fn forget(&self) {
        match self.never {}
    }
}

#[derive(Debug)]
pub struct Area {
    never: Infallible,
}

impl Area {
    pub fn new(_offered: &Model) -> Result<Area, Error> {
        unavailable()
    }

    pub fn remote(&self) -> Remote {
        match self.never {}
    }

    pub fn registers(&self) -> &CpuState {
        match self.never {}
    }

    pub fn registers_mut(&mut self) -> &mut CpuState {
        match self.never {}
    }

    pub fn state(&mut self) -> &mut CpuState {
        match self.never {}
    }

    pub fn select(&mut self, _pcid: u16) {
        match self.never {}
    }

    pub fn insert(&mut self, _va: u64, _entry: Entry, _host: HostPage, _writable: bool) {
        match self.never {}
    }

    pub fn flush(&mut self, _what: Flush) {
        match self.never {}
    }

    pub fn set_page(&mut self, _key: &Key, _entry: Entry, _id: PageId) {
        match self.never {}
    }

    pub fn has_page(&self, _key: &Key, _entry: Entry) -> bool {
        match self.never {}
    }

    pub fn left_shared(&self) -> bool {
        match self.never {}
    }

    pub fn count_shared(&mut self, _runs: u32) {
        match self.never {}
    }

    pub fn why_no_jump(&self, _va: u64, _mode: CodeMode) -> &'static str {
        match self.never {}
    }

    pub fn set_jump(&mut self, _key: &Key, _block: Block) {
        match self.never {}
    }

    pub fn reset_returns(&mut self) {
        match self.never {}
    }

    pub fn has_requests(&self) -> bool {
        match self.never {}
    }

    pub fn take_requests(&mut self) -> u32 {
        match self.never {}
    }

    pub fn wait(&mut self, _until: Option<Instant>) {
        match self.never {}
    }

    pub fn misses(&self) -> u64 {
        match self.never {}
    }

    pub fn serialized(&self) -> Serialized {
        match self.never {}
    }

    pub fn shown(&self, _va: u64) -> String {
        match self.never {}
    }

    pub fn hold_interrupt(&mut self, _waits: bool) {
        match self.never {}
    }

    pub fn tally(&self, _what: Tally) -> u64 {
        match self.never {}
    }

    pub fn run(&mut self, _code: &CodeMemory, _memory: &Memory, _blocks: &dyn Blocks, _at: Block) -> Left {
        match self.never {}
    }

    pub fn run_known(&mut self, _code: &CodeMemory, _memory: &Memory, _blocks: &dyn Blocks) -> Option<Left> {
        match self.never {}
    }

    pub fn resume(&mut self, _code: &CodeMemory, _memory: &Memory, _blocks: &dyn Blocks) -> Option<Left> {
        match self.never {}
    }
}

/// Whether translated code may use the SHA and AES instructions: none runs here.
pub fn sha_aes() -> bool {
    false
}

/// Whether a guest may be offered RDRAND: none that runs here may.
pub fn has_rdrand() -> bool {
    false
}

/// The same for RDSEED.
pub fn has_rdseed() -> bool {
    false
}

/// No number, ever.
pub fn rdrand() -> Option<u64> {
    None
}

/// No number, ever.
pub fn rdseed() -> Option<u64> {
    None
}

#[derive(Debug)]
pub struct Vector {
    never: Infallible,
}

impl Vector {
    pub fn new(_offered: &Model) -> Result<Vector, Error> {
        unavailable()
    }

    pub fn run(&mut self, _s: &mut CpuState, _insn: &Insn, _memory: Option<&mut [u8]>) -> Result<(), Exception> {
        match self.never {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_starts_and_it_says_so() {
        assert!(matches!(CodeMemory::new(1 << 20), Err(Error::Unavailable(_))));
        assert!(matches!(Area::new(&Model::ANDROID), Err(Error::Unavailable(_))));
        assert!(matches!(Vector::new(&Model::ANDROID), Err(Error::Unavailable(_))));
    }
}
