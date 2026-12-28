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

/// A signed LEB128 number in `table` at `at`, as two's complement, and where the next begins. `None` when it doesn't
/// end within ten bytes, or within the table.
fn signed(table: &[u8], at: u64) -> Option<(u64, u64)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    let mut at = at;
    while shift < 64 {
        if at >= table.len() as u64 {
            return None;
        }
        let byte = table[at as usize] as u64;
        at += 1;
        value |= (byte & 127) << shift;
        shift += 7;
        if byte < 128 {
            if byte >= 64 && shift < 64 {
                value |= u64::MAX << shift;
            }
            return Some((value, at));
        }
    }
    None
}

/// A relocation of Android's packed table, as `Elf64_Rela` has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unpacked {
    pub at: u64,
    pub info: u64,
    pub addend: u64,
}

/// A walk over Android's own packed relocations with addends (DT_ANDROID_RELA): `APS2`, how many there are and where
/// the first starts, then groups of them that share what their flags say. Ask for each with [`PackedWalk::next`] while
/// [`PackedWalk::left`] isn't 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackedWalk {
    place: u64,
    left: u64,
    /// Those left in the group.
    group: u64,
    flags: u64,
    step: u64,
    now: Unpacked,
}

impl PackedWalk {
    /// The walk over `table`, or `None` when it isn't such a table or says it has more than `most`: a group may take no
    /// bytes at all for each of its relocations, so the table's size doesn't bound them.
    pub fn start(table: &[u8], most: u64) -> Option<PackedWalk> {
        if table.len() < 4 || table[0] != b'A' || table[1] != b'P' || table[2] != b'S' || table[3] != b'2' {
            return None;
        }
        let (left, place) = match signed(table, 4) {
            Some(n) => n,
            None => return None,
        };
        let (at, place) = match signed(table, place) {
            Some(n) => n,
            None => return None,
        };
        if left > most {
            return None;
        }
        Some(PackedWalk { place, left, group: 0, flags: 0, step: 0, now: Unpacked { at, info: 0, addend: 0 } })
    }

    /// How many relocations are still to come.
    pub fn left(&self) -> u64 {
        self.left
    }

    /// The table's next number.
    fn number(&mut self, table: &[u8]) -> Option<u64> {
        match signed(table, self.place) {
            Some((n, place)) => {
                self.place = place;
                Some(n)
            }
            None => None,
        }
    }

    /// Reads a group's head. False when the table ends in it.
    fn head(&mut self, table: &[u8]) -> bool {
        match self.number(table) {
            Some(n) => self.group = n,
            None => return false,
        }
        match self.number(table) {
            Some(n) => self.flags = n,
            None => return false,
        }
        if self.flags & 2 != 0 {
            match self.number(table) {
                Some(n) => self.step = n,
                None => return false,
            }
        }
        if self.flags & 1 != 0 {
            match self.number(table) {
                Some(n) => self.now.info = n,
                None => return false,
            }
        }
        if self.flags & 8 == 0 {
            self.now.addend = 0;
        } else if self.flags & 4 != 0 {
            match self.number(table) {
                Some(n) => self.now.addend = self.now.addend.wrapping_add(n),
                None => return false,
            }
        }
        true
    }

    /// Reads heads up to that of a group with something in it. False when the table ends first.
    fn filled(&mut self, table: &[u8]) -> bool {
        while self.group == 0 {
            if !self.head(table) {
                return false;
            }
        }
        true
    }

    /// The next relocation, or `None` after the last, or when the table ends too early.
    pub fn next(&mut self, table: &[u8]) -> Option<Unpacked> {
        if self.left == 0 {
            return None;
        }
        if !self.filled(table) {
            return None;
        }
        let step = if self.flags & 2 != 0 {
            self.step
        } else {
            match self.number(table) {
                Some(n) => n,
                None => return None,
            }
        };
        self.now.at = self.now.at.wrapping_add(step);
        if self.flags & 1 == 0 {
            match self.number(table) {
                Some(n) => self.now.info = n,
                None => return None,
            }
        }
        if self.flags & 12 == 8 {
            match self.number(table) {
                Some(n) => self.now.addend = self.now.addend.wrapping_add(n),
                None => return None,
            }
        }
        self.group -= 1;
        self.left -= 1;
        Some(self.now)
    }
}
