//! One vCPU's area and its views. Written by piece 4.

use std::time::Instant;

use emu_x86cache::{Block, PageId};
use emu_x86cpu::CpuState;
use emu_x86walk::tlb::{Entry, Flush};

use crate::{Error, HostPage, NotBuilt, not_built};

/// One vCPU's area and its views. Belongs to one thread, except through [`Area::remote`].
///
/// `emu_x86gen::area` has its layout.
#[derive(Debug)]
pub struct Area {
    pub(crate) never: NotBuilt,
}

/// What other threads may do to a vCPU.
#[derive(Clone, Debug)]
pub struct Remote {
    never: NotBuilt,
}

impl Remote {
    /// Sets bits in the request word and wakes the vCPU if it waits.
    pub fn request(&self, _bits: u32) {
        match self.never {}
    }

    pub fn clear_write_tags(&self, _frame: u64) {
        match self.never {}
    }
}

impl Area {
    /// Not built yet: [`Error::Unavailable`].
    pub fn new() -> Result<Area, Error> {
        not_built()
    }

    pub fn remote(&self) -> Remote {
        match self.never {}
    }

    pub fn state(&mut self) -> &mut CpuState {
        match self.never {}
    }

    /// Makes `pcid`'s view current.
    pub fn select(&mut self, _pcid: u16) {
        match self.never {}
    }

    /// Caches a page. It gets a write tag only when `writable`.
    pub fn insert(&mut self, _entry: Entry, _host: HostPage, _writable: bool) {
        match self.never {}
    }

    pub fn flush(&mut self, _what: Flush) {
        match self.never {}
    }

    pub fn set_page(&mut self, _va: u64, _id: PageId) {
        match self.never {}
    }

    pub fn set_jump(&mut self, _va: u64, _block: Block) {
        match self.never {}
    }

    pub fn reset_returns(&mut self) {
        match self.never {}
    }

    /// Waits until a request bit is set or `until`.
    pub fn wait(&mut self, _until: Option<Instant>) {
        match self.never {}
    }
}
