//! The walk over a library's packed relocations.

use crate::image::MAX_IMAGE;

/// A walk over a RELR table (DT_RELR): even words are an address to relocate, odd ones a bitmap of
/// the 63 words after the last. Hand it a word with [`RelrWalk::word`], then take its addresses
/// with [`RelrWalk::address`] until there are none, and ask [`Layout::slot`](crate::Layout::slot) about each.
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
