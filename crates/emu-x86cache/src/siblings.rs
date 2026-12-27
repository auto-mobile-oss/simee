//! Which living block has the same guest code as one that is wanted at another virtual address: the same place in the same page of RAM,
//! in the same mode.
//!
//! A table of hints of a fixed size, so nobody has to take a block out when it goes. Who asks looks at the block a hint names, and sees
//! whether it is alive and from that place. A hint that was pushed out only costs a translation.
//!
//! They are read without the lock, so a set can be seen while it changes, with a hint twice or not at all. A hint says nothing about
//! whether its block can be seen: [`crate::index::Index::get`] does.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

use crate::books::At;
use crate::table::Packed;

/// Hints that share a hash: a cache line of two such sets.
const WAYS: usize = 4;

/// Which block, in the upper half, and some bits of its place's hash.
type Set = [AtomicU64; WAYS];

const EMPTY: u64 = !0;

#[derive(Debug)]
pub struct Siblings(Box<[Set]>);

fn hash(key: Packed) -> u64 {
    let h = (key.place ^ (key.pc % 4096).rotate_right(12)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (h ^ h >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93)
}

impl Siblings {
    /// Room for about `blocks`.
    pub fn new(blocks: usize) -> Siblings {
        Siblings((0..(blocks / WAYS).next_power_of_two()).map(|_| [const { AtomicU64::new(EMPTY) }; WAYS]).collect())
    }

    fn set(&self, h: u64) -> usize {
        // The other half than the bits that are kept.
        (h >> 32) as usize & (self.0.len() - 1)
    }

    /// The blocks that may be from the key's place, the newest first.
    pub fn of(&self, key: Packed) -> impl Iterator<Item = At> {
        let h = hash(key);
        let hints = self.0[self.set(h)].iter().map(|hint| hint.load(Relaxed));
        hints.filter(move |&hint| hint != EMPTY && hint as u32 == h as u32).map(|hint| At::from_bits((hint >> 32) as u32))
    }

    /// `at` is the newest block of the key's place. It takes the place of the one before, or of the set's oldest. For who has the lock.
    pub fn add(&self, key: Packed, at: At) {
        let h = hash(key);
        let mut goes = u64::from(at.to_bits()) << 32 | u64::from(h as u32);
        for hint in &self.0[self.set(h)] {
            let was = hint.load(Relaxed);
            hint.store(goes, Relaxed);
            if was as u32 == h as u32 {
                break;
            }
            goes = was;
        }
    }
}
