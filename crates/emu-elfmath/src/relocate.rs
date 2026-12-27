//! Relocations, and the symbols and functions they lead to. The tables themselves have to pass
//! [`table`] first: one that a relocation could rewrite would change after it was checked.

use crate::image::{MAX_IMAGE, Segment, SegmentKind, code, kind_at, table};

/// Whether a relocation may write its 8 bytes at `offset`: all in one writable segment.
pub fn writes(segments: &[Segment], offset: u64) -> bool {
    matches!(kind_at(segments, offset, 8), Some(SegmentKind::Variable))
}

/// Where symbol `n` of the table at `symtab` is, 24 bytes each, or `None` when it isn't in a
/// table that stays as it is.
pub fn symbol(segments: &[Segment], symtab: u64, n: u32) -> Option<u64> {
    if symtab > MAX_IMAGE {
        return None;
    }
    let at = symtab + n as u64 * 24;
    if table(segments, at, 24) { Some(at) } else { None }
}

/// Where the string at index `n` of the `strsz` bytes at `strtab` starts, or `None` when it is
/// not among them. The caller checks once that the last of them is 0, so that every string ends.
pub fn name(segments: &[Segment], strtab: u64, strsz: u64, n: u32) -> Option<u64> {
    if n as u64 >= strsz || strtab > MAX_IMAGE || !table(segments, strtab, strsz) {
        return None;
    }
    Some(strtab + n as u64)
}

/// The place in the image of the function at address `value`, for an image mapped at `base`, or
/// `None` when it isn't the image's own code.
pub fn entry(segments: &[Segment], base: u64, value: u64) -> Option<u64> {
    if value < base {
        return None;
    }
    let at = value - base;
    if code(segments, at) { Some(at) } else { None }
}

/// A walk over a RELR table (DT_RELR): even words are an address to relocate, odd ones a bitmap of
/// the 63 words after the last. Hand it a word with [`RelrWalk::word`], then take its addresses
/// with [`RelrWalk::address`] until there are none, and ask [`writes`] about each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelrWalk {
    /// The address after the last word's: 0 before the first.
    next: u64,
    /// The address `bits`' lowest bit stands for.
    at: u64,
    bits: u64,
}

impl RelrWalk {
    /// A walk before its first word.
    pub fn start() -> RelrWalk {
        RelrWalk { next: 0, at: 0, bits: 0 }
    }

    /// Takes the table's next word. False when it can't be right: a bitmap with no address before
    /// it, or one past [`MAX_IMAGE`].
    pub fn word(&mut self, word: u64) -> bool {
        if word % 2 == 0 {
            if word > MAX_IMAGE {
                return false;
            }
            self.at = word;
            self.bits = 1;
            self.next = word + 8;
            true
        } else {
            if self.next == 0 || self.next > MAX_IMAGE {
                return false;
            }
            self.at = self.next;
            self.bits = word / 2;
            self.next += 63 * 8;
            true
        }
    }

    /// The next address of the last word to relocate, or `None` when it has no more.
    pub fn address(&mut self) -> Option<u64> {
        while self.bits != 0 {
            let (at, set) = (self.at, self.bits % 2 == 1);
            self.bits /= 2;
            self.at += 8;
            if set {
                return Some(at);
            }
        }
        None
    }
}
