//! Reading the file's numbers and the tables that say how many symbols there are. The bytes are
//! those of a [`Part`](crate::Part), or the whole file.

use crate::image::fits;

/// The little-endian number in the 4 bytes at `at`, or `None` when they aren't all there.
pub fn u32_at(data: &[u8], at: u64) -> Option<u32> {
    if !fits(at, 4, data.len() as u64) {
        return None;
    }
    let i = at as usize;
    let low = data[i] as u32 + data[i + 1] as u32 * 0x100;
    Some(low + data[i + 2] as u32 * 0x1_0000 + data[i + 3] as u32 * 0x100_0000)
}

/// The little-endian number in the 8 bytes at `at`, or `None` when they aren't all there.
pub fn u64_at(data: &[u8], at: u64) -> Option<u64> {
    if !fits(at, 8, data.len() as u64) {
        return None;
    }
    match (u32_at(data, at), u32_at(data, at + 4)) {
        (Some(low), Some(high)) => Some(low as u64 + high as u64 * 0x1_0000_0000),
        _ => None,
    }
}

/// How many symbols there are, from the DT_HASH table that `table` begins with.
pub fn hash_symbols(table: &[u8]) -> Option<u32> {
    u32_at(table, 4)
}

/// How many symbols there are, from the DT_GNU_HASH table that `table` begins with: one more than
/// the last its buckets lead to. The buckets hold where each chain of symbols starts, and a chain
/// ends at the first odd word.
pub fn gnu_symbols(table: &[u8]) -> Option<u32> {
    let (buckets, first, bloom) = match (u32_at(table, 0), u32_at(table, 4), u32_at(table, 8)) {
        (Some(a), Some(b), Some(c)) => (a as u64, b as u64, c as u64),
        _ => return None,
    };
    let start = 16 + 8 * bloom;
    match largest(table, start, buckets) {
        Some(last) => {
            if last < first {
                Some(first as u32)
            } else {
                chain_end(table, start + 4 * buckets, first, last)
            }
        }
        None => None,
    }
}

/// The largest of the `count` words at `start`, 0 for none.
fn largest(table: &[u8], start: u64, count: u64) -> Option<u64> {
    let mut last = 0;
    let mut i = 0;
    while i < count {
        match u32_at(table, start + 4 * i) {
            Some(b) => {
                if b as u64 > last {
                    last = b as u64;
                }
            }
            None => return None,
        }
        i += 1;
    }
    Some(last)
}

/// One more than the last symbol of the chain that symbol `last` is in. Symbol `first` has the word at `chains`.
fn chain_end(table: &[u8], chains: u64, first: u64, last: u64) -> Option<u32> {
    let mut last = last;
    while last < 0xffff_ffff {
        match u32_at(table, chains + 4 * (last - first)) {
            Some(word) => {
                if word % 2 == 1 {
                    return Some(last as u32 + 1);
                }
            }
            None => return None,
        }
        last += 1;
    }
    None
}

/// Whether every string that begins in `names` ends in it: its last byte is 0.
pub fn strings_end(names: &[u8]) -> bool {
    let n = names.len();
    if n == 0 { false } else { names[n - 1] == 0 }
}
