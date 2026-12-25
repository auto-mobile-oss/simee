//! Which living block has the same guest code as one that is wanted at another virtual address: the same place in the same page of RAM,
//! in the same mode.
//!
//! A table of hints of a fixed size, so nobody has to take a block out when it goes. Who asks looks at the block a hint names, and sees
//! whether it is alive and from that place. A hint that was pushed out only costs a translation.

use crate::books::{At, NONE};
use crate::table::Packed;

/// Hints that share a hash: a cache line of two such sets.
const WAYS: usize = 4;

/// Which block, and some bits of its place's hash.
type Set = [(At, u32); WAYS];

#[derive(Debug)]
pub struct Siblings(Box<[Set]>);

fn hash(key: Packed) -> u64 {
    let h = (key.place ^ (key.pc % 4096).rotate_right(12)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (h ^ h >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93)
}

impl Siblings {
    /// Room for about `blocks`.
    pub fn new(blocks: usize) -> Siblings {
        Siblings(vec![[(NONE, 0); WAYS]; (blocks / WAYS).next_power_of_two()].into())
    }

    fn set(&self, h: u64) -> usize {
        // The other half than the bits that are kept.
        (h >> 32) as usize & (self.0.len() - 1)
    }

    /// The blocks that may be from the key's place, the newest first.
    pub fn of(&self, key: Packed) -> impl Iterator<Item = At> {
        let h = hash(key);
        self.0[self.set(h)].into_iter().filter(move |&(at, bits)| at != NONE && bits == h as u32).map(|(at, _)| at)
    }

    /// `at` is the newest block of the key's place. It takes the place of the one before, or of the set's oldest.
    pub fn add(&mut self, key: Packed, at: At) {
        let h = hash(key);
        let i = self.set(h);
        let set = &mut self.0[i];
        let out = set.iter().position(|&(_, bits)| bits == h as u32).unwrap_or(WAYS - 1);
        set[..=out].rotate_right(1);
        set[0] = (at, h as u32);
    }
}
