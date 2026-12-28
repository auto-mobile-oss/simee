//! A finished block at another virtual address. Each process has its own ASLR, so the same code of a library is translated
//! again for each: the same page of RAM, offset in the page, mode and bytes, some number of pages away.
//!
//! A block's length, its exits' and points' places and nearly all its bytes don't depend on its address. [`Moves`] lists the
//! fields that do, as the generator emits them, and [`moved`] changes them in a copy. The exits' [`target`](crate::Exit::target)s
//! are the caller's: they move by the same distance. The points and [`Unit::outer`](crate::Unit::outer) stay as they are.
//!
//! The code has to be **as it was generated**: an exit that was linked since leads to a block of the old address.

use emu_x86dec::{Insn, Mode, Model, decode};
use emu_x86math::{INDEX_SHIFT, PAGE};

use crate::alu::Decoded;
use crate::mem::MASK;
use crate::{Key, area, made_here};

/// A field that depends on the block's address, little-endian, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum What {
    /// 8 bytes: an address that moves with the block's.
    Address,
    /// 8 bytes: 0 minus such an address.
    Opposite,
    /// 4 bytes: the low half of such an address.
    Low,
    /// 4 bytes: where the TLB entry of such an address is in the vCPU's area.
    Entry,
    /// 4 bytes: where the number of the block's own page is in the area ([`area::page_offset`]).
    PageSlot,
    /// 4 bytes: 0 minus the number of the block's own page.
    Number,
    /// 1 byte: the same, for a number up to 128.
    ShortNumber,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
    /// The field's offset in the code.
    pub at: u32,
    pub what: What,
}

impl Spot {
    const WHAT: [What; 7] = [What::Address, What::Opposite, What::Low, What::Entry, What::PageSlot, What::Number, What::ShortNumber];

    /// In 32 bits, for who keeps many. `None` in a block of 512 MiB.
    pub fn pack(self) -> Option<u32> {
        (self.at < 1 << 29).then_some(self.at << 3 | self.what as u32)
    }

    /// What [`Spot::pack`] made. `None` for anything else.
    pub fn unpack(packed: u32) -> Option<Spot> {
        Some(Spot { at: packed >> 3, what: *Spot::WHAT.get(packed as usize & 7)? })
    }
}

made_here! {
/// What [`moved`] has to know of a block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moves {
    /// In the order they were emitted.
    spots: Vec<Spot>,
    /// The block can't be moved: its form depends on its address in more than these fields.
    pinned: bool,
}
}

impl Moves {
    /// In the order they were emitted.
    pub fn spots(&self) -> &[Spot] {
        &self.spots
    }

    /// The block can't be moved: its form depends on its address in more than these fields.
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }
}

/// How far a displacement from an instruction of a page reaches from the page's start.
const REACH: u64 = (1 << 31) + PAGE;

/// Whether every address that a block at `pc` can name relative to its own is above 4 GiB, where a constant takes 8 bytes, and
/// canonical in the lower half. The generator then does the same whatever `pc` is.
fn movable(pc: u64) -> bool {
    ((1 << 32) + REACH..(1 << 47) - REACH).contains(&pc)
}

/// Whether there is a 67 prefix, which cuts an address to 32 bits.
fn narrow(bytes: &[u8]) -> bool {
    let prefix = |b: &&u8| matches!(**b, 0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3);
    bytes.iter().take_while(prefix).any(|b| *b == 0x67)
}

/// Whether it has an address relative to EIP. That is anywhere in the low 4 GiB, and where decides the code's form, or whether there
/// is any.
fn is_eip_relative(i: &Insn) -> bool {
    narrow(i.bytes()) && i.mem().is_some_and(|m| m.rip_relative)
}

impl Moves {
    /// The block can't be moved.
    pub(crate) fn pin(&mut self) {
        self.spots.clear();
        self.pinned = true;
    }

    /// `unknown`: the block ends before an instruction of `source` that has no translation, at this address.
    pub(crate) fn begin(&mut self, model: &Model, key: &Key, page: Option<u32>, block: &[Decoded], unknown: bool, source: &[u8]) {
        self.spots.clear();
        let len: usize = block.iter().map(|d| d.insn.len()).sum();
        let rest = &source[len..];
        let last = || decode(model, Mode::Bits64, rest, key.pc.wrapping_add(len as u64)).is_ok_and(|i| is_eip_relative(&i));
        // 0 is no page's number, and has no field.
        self.pinned =
            !movable(key.pc) || page == Some(0) || block.iter().any(|d| is_eip_relative(&d.insn)) || unknown && narrow(rest) && last();
    }
}

/// Where the tables of the area start that `offset` is in one of: the current process's, or those all processes share. Each of them is a
/// multiple of its size further on.
const fn start(offset: usize) -> usize {
    if offset < area::SHARED { area::USER_TLB } else { area::KERNEL_TLB }
}

const _: () = {
    let mut tables: &[usize] = &[area::KERNEL_TLB, area::USER_TLB, area::BOTH_TLB, area::KERNEL_PAGES, area::USER_PAGES];
    while let [first, rest @ ..] = tables {
        assert!((*first - start(*first)).is_multiple_of(0x4000));
        tables = rest;
    }
    assert!(MASK < 0x4000 && area::PAGES * 4 == 0x4000);
};

/// The offset of another entry in the same table: `by` further, around its end.
fn in_table(offset: u32, by: u32, mask: u32) -> u32 {
    let start = start(offset as usize) as u32;
    let at = offset.wrapping_sub(start);
    (at & !mask | at.wrapping_add(by) & mask).wrapping_add(start)
}

/// Puts in `out` the code that [`generate`](crate::generate) makes of the same source at `to`, given what it made at `from`, whose
/// page has the number `page` there. `None` when that has another form, or may have: generate it.
pub fn moved(code: &[u8], moves: &Moves, from: u64, to: u64, page: u32, out: &mut Vec<u8>) -> Option<()> {
    if moves.pinned {
        return None;
    }
    out.clear();
    out.extend_from_slice(code);
    move_to(out, moves.spots.iter().map(|&s| Some(s)), from, to, page)
}

/// [`moved`] in place, for a block that isn't [`pinned`](Moves::is_pinned). After a `None`, or with a spot that is `None`, `code` is of no use.
pub fn move_to(code: &mut [u8], spots: impl IntoIterator<Item = Option<Spot>>, from: u64, to: u64, page: u32) -> Option<()> {
    let by = to.wrapping_sub(from);
    if !by.is_multiple_of(PAGE) || !movable(from) || !movable(to) {
        return None;
    }
    let number = page.wrapping_neg();
    let short = i8::try_from(number as i32);
    for spot in spots {
        let spot = spot?;
        let field = code.get_mut(spot.at as usize..)?;
        match spot.what {
            What::Address => change(field, |v| u64::from_le_bytes(v).wrapping_add(by).to_le_bytes())?,
            What::Opposite => change(field, |v| u64::from_le_bytes(v).wrapping_sub(by).to_le_bytes())?,
            What::Low => change(field, |v| u32::from_le_bytes(v).wrapping_add(by as u32).to_le_bytes())?,
            What::Entry => change(field, |v| in_table(u32::from_le_bytes(v), (by >> INDEX_SHIFT) as u32, MASK).to_le_bytes())?,
            What::PageSlot => {
                // 4 bytes for each 4096.
                let mask = (area::PAGES as u32 - 1) * 4;
                change(field, |v| in_table(u32::from_le_bytes(v), (by >> 10) as u32, mask).to_le_bytes())?;
            }
            What::Number if short.is_err() => change(field, |_| number.to_le_bytes())?,
            What::ShortNumber if page != 0 => {
                let short = short.ok()?;
                change(field, |_| short.to_le_bytes())?;
            }
            What::Number | What::ShortNumber => return None,
        }
    }
    Some(())
}

/// Changes the first bytes. `None` when there aren't as many.
fn change<const N: usize>(field: &mut [u8], to: impl FnOnce([u8; N]) -> [u8; N]) -> Option<()> {
    let first = field.first_chunk_mut()?;
    *first = to(*first);
    Some(())
}
