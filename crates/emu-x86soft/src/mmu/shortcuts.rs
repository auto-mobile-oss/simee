//! The last tables that a vCPU has at hand, and the large pages, as CPUs keep them too (SDM 5.10.3): the walk's upper levels are read
//! again only after a flush, or another CR3.

use std::sync::atomic::{AtomicU64, Ordering};

use emu_x86run::Memory;
use emu_x86walk::{ACCESSED, ADDRESS, Access, PAGE_SIZE, PRESENT, Page, Paging, Size, is_canonical, offset_mask};

use super::leaf::{Leaf, Needs, Way, reserved};

/// How many pieces of 2 MiB a vCPU has at hand: one way, by the low bits of their number.
pub(super) const PIECES: usize = 256;
/// How many of 1 GiB, whose directories they are in.
pub(super) const DIRECTORIES: usize = 16;

type Words<'a> = &'a [AtomicU64; 512];

/// What is behind 2 MiB of addresses.
#[derive(Clone, Copy)]
enum Behind<'a> {
    /// A table of the last level, and the way there.
    Table(Words<'a>, Way),
    /// A part of a large page, with the rights of the way there.
    Page(Leaf, Size),
}

#[derive(Clone, Copy)]
#[repr(align(32))]
struct Piece<'a> {
    /// The first linear address, with [`Shortcuts::epoch`] in the low bits. 0 is nobody's.
    tag: u64,
    behind: Behind<'a>,
}

const NONE: Piece<'_> = Piece { tag: 0, behind: Behind::Page(Leaf(0), Size::Small) };

/// A page directory, by the 1 GiB that it is for.
#[derive(Clone, Copy)]
struct Directory<'a> {
    tag: u64,
    words: Option<Words<'a>>,
    way: Way,
}

const NO_DIRECTORY: Directory<'_> = Directory { tag: 0, words: None, way: Way::ROOT };

/// The epoch's bits in a tag: those of an address inside 2 MiB.
const EPOCH: u64 = 0x1f_ffff;
const GIB: u64 = 0x3fff_ffff;

pub(super) struct Shortcuts<'a, const N: usize = PIECES, const LARGE: bool = true, const D: usize = DIRECTORIES> {
    pieces: Box<[Piece<'a>; N]>,
    directories: [Directory<'a>; D],
    /// Another number after each flush. Any flush drops all: `invlpg` too has to drop those of the whole PCID (SDM 5.10.4.1).
    epoch: u64,
    /// CR3, and what else decides which entries are good ones.
    registers: (u64, bool, bool),
}

impl<'a, const N: usize, const LARGE: bool, const D: usize> Shortcuts<'a, N, LARGE, D> {
    pub fn new() -> Self {
        let pieces = vec![NONE; N].into_boxed_slice().try_into().ok().expect("as many");
        Shortcuts { pieces, directories: [NO_DIRECTORY; D], epoch: 1, registers: (0, false, false) }
    }

    pub fn forget(&mut self) {
        self.epoch += 1;
        if self.epoch > EPOCH {
            *self = Shortcuts { registers: self.registers, ..Self::new() };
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
        let at = (va >> 21) as usize % N;
        let behind = if self.pieces[at].tag == tag {
            self.pieces[at].behind
        } else {
            let behind = self.descend(memory, paging, va)?;
            self.pieces[at] = Piece { tag, behind };
            behind
        };
        let needs = Needs::of_an_entry(paging, access);
        let page = match behind {
            Behind::Table(words, way) => {
                let leaf = way.to(words[(va >> 12) as usize % 512].load(Ordering::Acquire));
                needs.met(leaf).then(|| leaf.page_in(paging, Size::Small))
            }
            Behind::Page(leaf, size) => needs.met(leaf).then(|| leaf.page_in(paging, size)),
        };
        if page.is_none() {
            // A fault may only come from what is in memory now (SDM 5.10.4.1, page faults), so the walk begins at the root.
            self.pieces[at].tag = 0;
        }
        page
    }

    /// What is behind `va`, when every entry on the way has its accessed bit.
    fn descend(&mut self, memory: &'a Memory, paging: &Paging, va: u64) -> Option<Behind<'a>> {
        let looked = PRESENT | ACCESSED | reserved(paging);
        let tag = va & !GIB | self.epoch;
        let (mut words, mut way, mut level) = (None, Way::ROOT, 0);
        if D != 0 {
            let known = &self.directories[(va >> 30) as usize % D.max(1)];
            if known.tag == tag {
                (words, way, level) = (known.words, known.way, 2);
            }
        }
        if level == 0 {
            if !is_canonical(va, paging.la57) {
                return None;
            }
            (words, level) = (Some(memory.words(paging.cr3 & ADDRESS)?), if paging.la57 { 5 } else { 4 });
        }
        while level > 1 {
            let entry = words?[(va >> (3 + 9 * level)) as usize % 512].load(Ordering::Acquire);
            if entry & looked != PRESENT | ACCESSED {
                return None;
            }
            if entry & PAGE_SIZE != 0 {
                let size = if level == 2 { Size::Large } else { Size::Huge };
                // Bit 12 is PAT there, and those above it are reserved.
                let inside = offset_mask(size) & !0xfff;
                if !LARGE || level > 3 || level == 3 && !paging.cpu.huge_pages || entry & inside & !(1 << 12) != 0 {
                    return None;
                }
                return Some(Behind::Page(way.to(entry & !inside), size));
            }
            (words, way) = (Some(memory.words(entry & ADDRESS)?), way.through(entry));
            level -= 1;
            if D != 0 && level == 2 {
                self.directories[(va >> 30) as usize % D.max(1)] = Directory { tag, words, way };
            }
        }
        Some(Behind::Table(words?, way))
    }
}

#[cfg(test)]
mod tests;
