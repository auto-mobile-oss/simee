//! What a library gives to others: its symbols, by name and by address.

use std::ffi::CStr;
use std::sync::OnceLock;

use crate::memory::Entry;
use crate::plan::{Symbol, Tables};

/// The block each thread has of a library's thread-local variables.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    /// Its number among the process's.
    pub slot: usize,
    pub size: u64,
}

#[derive(Debug)]
pub struct Exports {
    /// Where the library is.
    pub base: u64,
    pub block: Option<Block>,
    /// The library's own copy of its strings, all of which end.
    strings: Box<[u8]>,
    symbols: Box<[Symbol]>,
    /// The last symbol with each hash, and for each symbol the one before it with the same: numbers from 1, 0 for none.
    last: Box<[u32]>,
    before: Box<[u32]>,
    /// The resolver of each exported STT_GNU_IFUNC symbol, by the symbol's value, once the library's code can run. Until
    /// then nothing of it may be called.
    resolvers: OnceLock<Box<[(u64, Entry)]>>,
}

fn hash(name: &[u8]) -> usize {
    name.iter().fold(5381u32, |h, &b| h.wrapping_mul(33).wrapping_add(b.into())) as usize
}

impl Exports {
    /// For a library mapped at `base`, whose image has `span` bytes.
    pub fn new(tables: &Tables<'_>, base: u64, span: u64, block: Option<Block>) -> Exports {
        // STT_TLS values are places in the block, and are checked where they are used.
        let good = |s: &Symbol| s.shared && (s.value <= span || s.kind == 6) && (s.name as usize) < tables.strings.len();
        let symbols: Box<[Symbol]> = tables.symbols.each().filter(good).collect();
        let mut last = vec![0; symbols.len().max(1)];
        let before = (1..)
            .zip(&symbols)
            .map(|(n, s)| {
                let h = hash(tables.name(s.name).unwrap_or_default().to_bytes()) % last.len();
                std::mem::replace(&mut last[h], n)
            })
            .collect();
        Exports { base, block, strings: tables.strings.into(), symbols, last: last.into(), before, resolvers: OnceLock::new() }
    }

    /// Says the library's code can run: `place` gives the entry at a place of its image, if that is in its code. A symbol
    /// whose resolver is not there has none.
    pub fn runs(&self, place: impl Fn(u64) -> Option<Entry>) {
        let found = self.symbols.iter().filter(|s| s.kind == 10).filter_map(|s| Some((s.value, place(s.value)?)));
        let _ = self.resolvers.set(found.collect());
    }

    /// The resolver of an exported STT_GNU_IFUNC symbol, or why there is none.
    pub fn resolver(&self, s: Symbol) -> Result<Entry, &'static str> {
        let all = self.resolvers.get().ok_or("its library is not linked yet")?;
        all.iter().find(|r| r.0 == s.value).map(|r| r.1).ok_or("it is not in the library's code")
    }

    /// The address that a symbol stands for: the function that a resolver chooses, called now, for STT_GNU_IFUNC, as
    /// bionic's `resolve_symbol_address` does.
    pub fn address(&self, s: Symbol) -> Result<u64, &'static str> {
        if s.kind == 10 { self.resolver(s).map(Entry::choose) } else { Ok(self.base + s.value) }
    }

    /// The string at `n`.
    pub fn text(&self, n: u32) -> &CStr {
        self.strings.get(n as usize..).and_then(|s| CStr::from_bytes_until_nul(s).ok()).unwrap_or_default()
    }

    /// The symbol of that name.
    pub fn find(&self, name: &CStr) -> Option<Symbol> {
        let mut n = self.last[hash(name.to_bytes()) % self.last.len()];
        while n != 0 {
            let at = n as usize - 1;
            if self.text(self.symbols[at].name) == name {
                return Some(self.symbols[at]);
            }
            n = self.before[at];
        }
        None
    }

    /// The function or variable that has this address, and where it starts.
    pub fn at(&self, address: u64) -> Option<(&CStr, u64)> {
        let at = address.checked_sub(self.base)?;
        let s = self.symbols.iter().find(|s| s.kind != 6 && at.checked_sub(s.value).is_some_and(|n| n < s.size))?;
        Some((self.text(s.name), self.base + s.value))
    }
}
