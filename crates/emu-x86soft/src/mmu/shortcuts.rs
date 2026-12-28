//! What a vCPU has at hand of the way to its pages, as CPUs keep it too (SDM 5.10.3): the walk's upper levels are read again only after a
//! flush, or another CR3.

use std::sync::atomic::{AtomicU64, Ordering};

use emu_x86run::Memory;
use emu_x86walk::{ACCESSED, ADDRESS, Access, PAGE_SIZE, PRESENT, Page, Paging, Size, is_canonical, offset_mask};

use super::leaf::{Leaf, Needs, Way, reserved};

/// How many pieces of 2 MiB it has at hand: one way, by the low bits of their number.
const PIECES: usize = 64;
/// The bits of a tag that are the epoch's: those of an address inside 2 MiB.
const EPOCH: u64 = 0x1f_ffff;

type Words<'a> = &'a [AtomicU64; 512];

/// What is behind 2 MiB of addresses.
#[derive(Clone, Copy)]
enum Behind<'a> {
    /// A table of the last level, which is read again each time, and the rights of the way there.
    Table(Words<'a>, Way),
    /// A large page or a part of one: its entry, with no more rights than the way there has.
    Page(Leaf, Size),
}

/// Two of them are a cache line.
#[derive(Clone, Copy)]
#[repr(align(32))]
struct Piece<'a> {
    /// The first linear address, and [`Shortcuts::epoch`] when it was found. 0 is no piece.
    tag: u64,
    behind: Behind<'a>,
}

const NONE: Piece<'_> = Piece { tag: 0, behind: Behind::Page(Leaf(0), Size::Large) };

pub(super) struct Shortcuts<'a> {
    pieces: Box<[Piece<'a>; PIECES]>,
    /// Another number after each flush, from 1. Any flush drops all: `invlpg` too has to drop those of the whole PCID (SDM 5.10.4.1).
    epoch: u64,
    /// CR3, and what else decides which entries are good ones.
    registers: (u64, bool, bool),
}

impl<'a> Shortcuts<'a> {
    pub fn new() -> Shortcuts<'a> {
        Shortcuts { pieces: Box::new([NONE; PIECES]), epoch: 1, registers: (0, false, false) }
    }

    pub fn forget(&mut self) {
        self.epoch += 1;
        if self.epoch > EPOCH {
            *self.pieces = [NONE; PIECES];
            self.epoch = 1;
        }
    }

    /// What `walk` would find, without a write to any table. `None` when it is for that to say: a fault, a bit to set, or tables that
    /// aren't in RAM.
    #[inline]
    pub fn find(&mut self, memory: &'a Memory, paging: &Paging, va: u64, access: Access) -> Option<Page> {
        let registers = (paging.cr3, paging.la57, paging.no_execute);
        if self.registers != registers {
            self.registers = registers;
            self.forget();
        }
        let tag = va & !EPOCH | self.epoch;
        let piece = &mut self.pieces[(va >> 21) as usize % PIECES];
        if piece.tag != tag {
            *piece = Piece { tag, behind: descend(memory, paging, va)? };
        }
        let (leaf, size) = match piece.behind {
            Behind::Table(words, way) => (way.to(words[(va >> 12) as usize % 512].load(Ordering::Acquire)), Size::Small),
            Behind::Page(leaf, size) => (leaf, size),
        };
        if Needs::of_an_entry(paging, access).met(leaf) {
            return Some(leaf.page_in(paging, size));
        }
        // A fault may only come from what is in memory now (SDM 5.10.4.1, page faults), so the walk begins at the root.
        piece.tag = 0;
        None
    }
}

/// What is behind the 2 MiB that `va` is in, when every entry on the way has its accessed bit. This is `emu_x86walk::step` for all levels
/// but the last, without what it says of entries that are the walk's.
fn descend<'a>(memory: &'a Memory, paging: &Paging, va: u64) -> Option<Behind<'a>> {
    if !is_canonical(va, paging.la57) {
        return None;
    }
    let looked = PRESENT | ACCESSED | reserved(paging);
    let (mut table, mut way) = (paging.cr3 & ADDRESS, Way::ROOT);
    for level in (2..=if paging.la57 { 5 } else { 4 }).rev() {
        let entry = memory.words(table)?[(va >> (3 + 9 * level)) as usize % 512].load(Ordering::Acquire);
        if entry & looked != PRESENT | ACCESSED {
            return None;
        }
        if entry & PAGE_SIZE != 0 {
            let size = match level {
                2 => Size::Large,
                3 if paging.cpu.huge_pages => Size::Huge,
                _ => return None,
            };
            // Of the address bits below the page's, bit 12 is PAT and the others are reserved.
            let below = offset_mask(size) & ADDRESS;
            let is_good = entry & below & !(1 << 12) == 0;
            return is_good.then(|| Behind::Page(way.to(entry & !below), size));
        }
        (table, way) = (entry & ADDRESS, way.through(entry));
    }
    Some(Behind::Table(memory.words(table)?, way))
}

#[cfg(test)]
mod tests;
