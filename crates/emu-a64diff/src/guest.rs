//! The guest the interpreter runs in: a page of code, the data memory, and a translation table the
//! guest's tables are read from, at the addresses the host's memory is mapped to in the comparison.

use emu_a64interp::Env;

pub const MEMORY: usize = 0x4_0000;
/// Where X1, the base of the loads and stores, points into the memory.
pub const BASE: usize = 0x2_0000;
/// The translation table and the memory, at guest addresses.
pub const TABLE: u64 = 0x20_0000;
pub const DATA: u64 = 0x10_0000;
/// Where the code is, for the interpreter.
pub const CODE: u64 = 0x1000;
/// The size of a page of the memory.
pub const PAGE_BYTES: usize = 0x1000;
/// Pages of the memory.
pub const PAGES: usize = MEMORY / PAGE_BYTES;

/// What EL0 may do with a page of the memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    ReadWrite,
    ReadOnly,
    /// Not mapped: an access is a translation fault.
    Nothing,
}

/// The guest: `words` at [`CODE`] or what [`Guest::code`] covers, the memory at [`DATA`], and a
/// translation table that maps the first gigabyte to itself as Normal memory that EL0 may use, or,
/// with [`Guest::pages`], the pages of the code and the memory one by one.
pub struct Guest {
    /// The guest address of `words[0]`.
    pub code: u64,
    pub words: Vec<u32>,
    pub memory: Vec<u8>,
    /// What EL0 may do with each page of `memory`; `None`: one block, all of it read and write.
    pub pages: Option<Vec<Access>>,
}

impl Guest {
    pub fn new(memory: Vec<u8>) -> Guest {
        Guest { code: CODE, words: Vec::new(), memory, pages: None }
    }

    /// The guest with each page of its memory as `access` says, and the code page read and write.
    pub fn paged(memory: Vec<u8>, access: Vec<Access>) -> Guest {
        Guest { pages: Some(access), ..Guest::new(memory) }
    }

    fn range(&self, address: u64, len: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(address.checked_sub(DATA)?).ok()?;
        (start + len <= self.memory.len()).then(|| start..start + len)
    }

    /// The table entry at `address`, if it is in the tables: level 1 and 2 each have one entry that
    /// leads on, level 3 has one for each 4 KiB of the first 2 MiB, mapped to itself.
    fn entry(&self, address: u64) -> Option<u64> {
        let Some(pages) = &self.pages else {
            // A block: valid, attribute 0, read and write at EL0, the access flag.
            return (address == TABLE).then_some(0x441);
        };
        match address.checked_sub(TABLE)? {
            0 => Some((TABLE + 0x1000) | 3),
            0x1000 => Some((TABLE + 0x2000) | 3),
            offset @ 0x2000..0x3000 => {
                let page = (offset as usize - 0x2000) / 8;
                // A page: valid, attribute 0, the access flag, AP[2:1] as EL0 may read and write or
                // only read.
                let page_entry = |bits: u64| (page as u64 * 0x1000) | 0x403 | bits;
                let data = page.checked_sub((DATA / 0x1000) as usize).filter(|&i| i < pages.len());
                match data.map(|i| pages[i]) {
                    None if page == (CODE / 0x1000) as usize => Some(page_entry(0x40)),
                    None => Some(0),
                    Some(Access::ReadWrite) => Some(page_entry(0x40)),
                    Some(Access::ReadOnly) => Some(page_entry(0xc0)),
                    Some(Access::Nothing) => Some(0),
                }
            }
            _ => None,
        }
    }
}

impl Env for Guest {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        if into.len() == 8
            && let Some(entry) = self.entry(address)
        {
            into.copy_from_slice(&entry.to_le_bytes());
        } else if let Some(range) = self.range(address, into.len()) {
            into.copy_from_slice(&self.memory[range]);
        } else {
            for (i, byte) in into.iter_mut().enumerate() {
                let Some(offset) = (address + i as u64).checked_sub(self.code) else { return false };
                let Some(word) = self.words.get(offset as usize / 4) else { return false };
                *byte = word.to_le_bytes()[offset as usize % 4];
            }
        }
        true
    }
    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        let Some(range) = self.range(address, from.len()) else { return false };
        self.memory[range].copy_from_slice(from);
        true
    }
    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        let range = self.range(address, usize::from(size))?;
        let held = &mut self.memory[range];
        let same = held[..] == current.to_le_bytes()[..held.len()];
        if same {
            held.copy_from_slice(&new.to_le_bytes()[..held.len()]);
        }
        Some(same)
    }
    fn read_register(&mut self, _: u16) -> Option<u64> {
        None
    }
    fn write_register(&mut self, _: u16, _: u64) -> bool {
        false
    }
}
