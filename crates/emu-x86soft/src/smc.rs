//! Guest code that changes: what each kind of store to a page of code does (docs/design/x86-translator.md section 4).
//!
//! - One that hits no block's lines, from a block: [`Code::allow_once`]. The block makes it itself, and goes on.
//! - One that does, or any from the interpreter: [`Code::store`], which removes the blocks from those lines, and then [`Code::settle`],
//!   which waits until no vCPU is in one.
//! - A device's: [`Code::ram_written`], after the fact.

use std::sync::atomic::Ordering::{Acquire, Release};

use emu_x86cache::{Host, Inside, Removed};

use crate::translate::Code;

impl Code<'_> {
    /// Runs `write`, which stores to the `len` bytes at `at` of guest RAM, and takes away the blocks made from them.
    pub fn store(&self, at: u64, len: u64, write: impl FnOnce()) -> Removed {
        self.translator.cache.store(at, len, self, write).1
    }

    /// Returns once no vCPU can still be in one of the blocks. `cpu` as for `emu_x86cache::Grace::start`.
    pub fn settle(&self, removed: &Removed, cpu: Option<usize>) {
        let before = self.translator.cache.removals();
        removed.start(&self.inner.grace, cpu).wait(&|c| self.poke(c));
        if removed.has_told() {
            // Release: whoever sees it sees what those vCPUs did in the blocks.
            self.translator.settled.fetch_max(before, Release);
        }
    }

    /// Whether the vCPU may go back to its block and make one store of `len` bytes at `at`, in RAM, itself. See
    /// `emu_x86cache::Cache::allow_store`: once the vCPU is out of translated code it says that the store is over.
    pub fn allow_once(&self, inside: &Inside<'_>, at: u64, len: u16) -> bool {
        self.translator.cache.allow_store(inside, at, len.into())
    }

    /// A device stored there, and nobody has told the guest yet. The length may be the guest's.
    pub fn ram_written(&self, at: u64, len: u64) {
        let stored = |at, len| {
            self.store(at, len, || ());
            // Also when this one found no block: another store may have taken it away just now, and still wait for a vCPU that is in it.
            let removals = self.translator.cache.removals();
            if self.translator.settled.load(Acquire) < removals {
                self.inner.grace.wait(None, &|c| self.poke(c));
                self.translator.settled.fetch_max(removals, Release);
            }
        };
        // Nearly every one is a few bytes of RAM without code: two looks at the page's marks, and no lock or list.
        if self.inner.memory.all_ram(at, len) {
            return stored(at, len);
        }
        self.inner.memory.overlap(at, len).into_iter().for_each(|(at, len)| stored(at, len));
    }
}
