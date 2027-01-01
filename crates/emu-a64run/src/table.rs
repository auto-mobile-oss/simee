//! The hash table behind [`crate::cache::Cache::lookup`]: readers take no lock and write nothing, so
//! that vCPUs looking blocks up don't pass a cache line around. Writers hold the cache's lock (the methods that write
//! take `&self`: what keeps two writers apart is that lock, not the type).
//!
//! Open addressing with linear probing, one slot a cache line, fixed in size (its memory is
//! given by the system as it is touched). Each slot has a version that a writer makes odd while it
//! changes the slot and even again after, and a reader takes what it read only if the version was even
//! and the same after (a seqlock), so a torn read is never taken. A removal shifts later slots of
//! the probe run back, which a reader in the run may see as an entry that is not there: a miss, never a
//! wrong answer, and a miss makes the caller look under the lock.

use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU64, fence};

/// What a slot's `pc` word is while the slot holds nothing: a key's is its address with bit 0 set, and
/// addresses are multiples of 4. The memory of a new table is zeroed, so is empty.
const EMPTY: u64 = 0;
/// Probes past which a lookup gives up; a writer never places a key further.
const PROBES: usize = 64;

/// A key as the table compares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Packed {
    pub pc: u64,
    pub place: u64,
}

impl Packed {
    fn home(self) -> u64 {
        let h = (self.pc ^ self.place.rotate_left(29)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let h = (h ^ h >> 32 ^ self.place).wrapping_mul(0xd6e8_feb8_6659_fd93);
        h ^ h >> 32
    }
}

/// What a key has: two words the cache makes of its entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Value {
    pub a: u64,
    pub b: u64,
}

#[repr(align(64))]
struct Slot {
    version: AtomicU64,
    pc: AtomicU64,
    place: AtomicU64,
    a: AtomicU64,
    b: AtomicU64,
}

pub(crate) struct Table {
    slots: Box<[Slot]>,
    mask: usize,
    /// Writers' count.
    len: std::sync::atomic::AtomicUsize,
}

impl Table {
    /// A table of `1 << bits` slots.
    pub(crate) fn new(bits: u32) -> Table {
        let n = 1usize << bits;
        // SAFETY: a slot is atomics, for which all bits zero is a value, and the system gives zeroed
        // memory a page at a time as it is touched.
        let slots = unsafe { Box::<[Slot]>::new_zeroed_slice(n).assume_init() };
        Table { slots, mask: n - 1, len: std::sync::atomic::AtomicUsize::new(0) }
    }

    pub(crate) fn len(&self) -> usize {
        self.len.load(Relaxed)
    }

    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// What the table has for `key`, without a lock. A miss may be one that a writer caused while
    /// the table was being changed.
    pub(crate) fn get(&self, key: Packed) -> Option<Value> {
        let mut i = key.home() as usize & self.mask;
        for _ in 0..PROBES {
            let slot = &self.slots[i];
            let mut tries = 0;
            let (pc, place, value) = loop {
                let v1 = slot.version.load(Acquire);
                let read = (slot.pc.load(Relaxed), slot.place.load(Relaxed), Value { a: slot.a.load(Relaxed), b: slot.b.load(Relaxed) });
                fence(Acquire);
                if v1 & 1 == 0 && slot.version.load(Relaxed) == v1 {
                    break read;
                }
                tries += 1;
                if tries > 1000 {
                    return None;
                }
                std::hint::spin_loop();
            };
            if pc == EMPTY {
                return None;
            }
            if pc == key.pc | 1 && place == key.place {
                return Some(value);
            }
            i = (i + 1) & self.mask;
        }
        None
    }

    fn store(&self, i: usize, pc: u64, place: u64, value: Value) {
        let slot = &self.slots[i];
        let v = slot.version.load(Relaxed);
        slot.version.store(v + 1, Relaxed);
        fence(Release);
        slot.pc.store(pc, Relaxed);
        slot.place.store(place, Relaxed);
        slot.a.store(value.a, Relaxed);
        slot.b.store(value.b, Relaxed);
        slot.version.store(v + 2, Release);
    }

    fn load(&self, i: usize) -> (u64, u64, Value) {
        let s = &self.slots[i];
        (s.pc.load(Relaxed), s.place.load(Relaxed), Value { a: s.a.load(Relaxed), b: s.b.load(Relaxed) })
    }

    /// Writers only. Whether the key is in the table now, or could be put in: `false` if its
    /// probe run is too long.
    pub(crate) fn insert(&self, key: Packed, value: Value) -> bool {
        let mut i = key.home() as usize & self.mask;
        for _ in 0..PROBES {
            let (pc, place, _) = self.load(i);
            if pc == EMPTY {
                self.store(i, key.pc | 1, key.place, value);
                self.len.fetch_add(1, Relaxed);
                return true;
            }
            if pc == key.pc | 1 && place == key.place {
                self.store(i, key.pc | 1, key.place, value);
                return true;
            }
            i = (i + 1) & self.mask;
        }
        false
    }

    /// Writers only: what the table has for `key`.
    pub(crate) fn peek(&self, key: Packed) -> Option<Value> {
        let mut i = key.home() as usize & self.mask;
        for _ in 0..PROBES {
            let (pc, place, value) = self.load(i);
            if pc == EMPTY {
                return None;
            }
            if pc == key.pc | 1 && place == key.place {
                return Some(value);
            }
            i = (i + 1) & self.mask;
        }
        None
    }

    /// Writers only: takes `key` out, and moves the later slots of its run back over the gap.
    pub(crate) fn remove(&self, key: Packed) -> Option<Value> {
        let mut i = key.home() as usize & self.mask;
        let mut found = None;
        for _ in 0..PROBES {
            let (pc, place, value) = self.load(i);
            if pc == EMPTY {
                return None;
            }
            if pc == key.pc | 1 && place == key.place {
                found = Some(value);
                break;
            }
            i = (i + 1) & self.mask;
        }
        let found = found?;
        self.len.fetch_sub(1, Relaxed);
        // The standard deletion: a later entry moves into the gap if its home is not between
        // the gap (exclusive) and it (inclusive).
        let mut gap = i;
        let mut j = i;
        loop {
            j = (j + 1) & self.mask;
            let (pc, place, value) = self.load(j);
            if pc == EMPTY {
                break;
            }
            let home = Packed { pc: pc & !1, place }.home() as usize & self.mask;
            let between = if gap <= j { gap < home && home <= j } else { gap < home || home <= j };
            if !between {
                self.store(gap, pc, place, value);
                gap = j;
            }
        }
        self.store(gap, EMPTY, 0, Value { a: 0, b: 0 });
        Some(found)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn key(n: u64) -> Packed {
        Packed { pc: 0x1000 + 4 * (n % 4096), place: (n / 4096) << 12 | (n & 3) }
    }

    #[test]
    fn it_agrees_with_a_map_through_inserts_and_removals() {
        let table = Table::new(10);
        let mut map = HashMap::new();
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for step in 0..200_000u64 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let k = key(x % 600);
            if x >> 40 & 3 == 0 {
                assert_eq!(table.remove(k), map.remove(&k).map(|(a, b)| Value { a, b }), "remove at {step}");
            } else {
                let v = (step, x);
                if table.insert(k, Value { a: v.0, b: v.1 }) {
                    map.insert(k, v);
                }
            }
            if step % 97 == 0 {
                for n in 0..600 {
                    let k = key(n);
                    assert_eq!(table.get(k), map.get(&k).map(|&(a, b)| Value { a, b }), "key {n} at {step}");
                }
                assert_eq!(table.len(), map.len());
            }
        }
    }

    #[test]
    fn readers_never_see_a_torn_entry_while_a_writer_changes_and_removes() {
        let table = Table::new(8);
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    let t = &table;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        for n in 0..100 {
                            if let Some(v) = t.get(key(n)) {
                                assert_eq!(v.b, v.a ^ 0xffff, "torn");
                            }
                        }
                    }
                });
            }
            for round in 0..20_000u64 {
                let k = key(round % 100);
                if round % 3 == 0 {
                    table.remove(k);
                } else {
                    table.insert(k, Value { a: round, b: round ^ 0xffff });
                }
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }
}
