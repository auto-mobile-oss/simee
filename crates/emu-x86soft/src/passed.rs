//! `EMU_X86_CHECK=N`: which blocks are through with their checked runs, and on which vCPUs.
//!
//! A vCPU counts the runs of each block for itself. The jump cache is its own too, and has just the blocks that are through on this vCPU. A
//! link is everybody's: whoever comes to the exit goes on in the other block, and nobody looks what it is. So both of its blocks have to
//! be through on every vCPU, the one that it leads to because it runs unchecked from then on, and the one that it leads from because a run
//! that is compared has to end where the block does.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use emu_x86cache::BlockId;

/// Each with a block's number above, and below a bit for each vCPU.
const WORDS: usize = 1 << 20;
/// The most vCPUs that a word has bits for. With more nothing is ever linked.
const CPUS: usize = 32;

#[derive(Default)]
pub(crate) struct Passed {
    cpus: usize,
    /// By the low bits of a block's number. Made when the first block is through.
    words: OnceLock<Box<[AtomicU64]>>,
}

impl Passed {
    pub fn new(cpus: usize) -> Passed {
        Passed { cpus, words: OnceLock::new() }
    }

    /// `block` is through on `cpu`. It takes the place of another one that has the same: that one isn't linked any more until it is added
    /// again, by every vCPU.
    pub fn add(&self, block: BlockId, cpu: usize) {
        if cpu >= CPUS {
            return;
        }
        let words = self.words.get_or_init(|| std::iter::repeat_with(AtomicU64::default).take(WORDS).collect());
        let word = &words[block.0 as usize % WORDS];
        let own = u64::from(block.0) << 32;
        // Relaxed, as in `everywhere`: the bits say all there is to know, and none of a block's is ever taken back.
        let mut now = word.load(Relaxed);
        loop {
            let others = if now >> 32 == u64::from(block.0) { now } else { own };
            let new = others | 1 << cpu;
            if new == now {
                return;
            }
            match word.compare_exchange_weak(now, new, Relaxed, Relaxed) {
                Ok(_) => return,
                Err(is) => now = is,
            }
        }
    }

    /// Whether `block` is through on every vCPU. `false` as well when another one has taken its place.
    pub fn everywhere(&self, block: BlockId) -> bool {
        let Some(words) = self.words.get().filter(|_| (1..=CPUS).contains(&self.cpus)) else { return false };
        let all = u64::from(u32::MAX >> (CPUS - self.cpus));
        words[block.0 as usize % WORDS].load(Relaxed) == u64::from(block.0) << 32 | all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_is_through_when_it_is_on_every_vcpu() {
        for cpus in [1, 2, 4, 31, 32] {
            let passed = Passed::new(cpus);
            for id in [0, 1, 7, u32::MAX] {
                for cpu in 0..cpus {
                    assert!(!passed.everywhere(BlockId(id)), "block {id} without vCPU {cpu} of {cpus}");
                    passed.add(BlockId(id), cpu);
                    passed.add(BlockId(id), cpu);
                }
                assert!(passed.everywhere(BlockId(id)), "block {id} on {cpus}");
            }
        }
    }

    /// A block that is translated again has a new number, and so has a copy. What the old one had doesn't count for it.
    #[test]
    fn a_place_says_nothing_of_another_block() {
        let passed = Passed::new(2);
        let (old, new) = (BlockId(5), BlockId(5 + WORDS as u32));
        for cpu in 0..2 {
            passed.add(old, cpu);
        }
        assert!(passed.everywhere(old) && !passed.everywhere(new));
        passed.add(new, 0);
        assert!(!passed.everywhere(old) && !passed.everywhere(new), "the old one's bit of vCPU 1 isn't the new one's");
        passed.add(old, 1);
        assert!(!passed.everywhere(old), "it starts again");
        passed.add(old, 0);
        assert!(passed.everywhere(old));
    }

    #[test]
    fn more_vcpus_than_bits_are_never_all_through() {
        for cpus in [0, CPUS + 1, 255] {
            let passed = Passed::new(cpus);
            (0..cpus).for_each(|cpu| passed.add(BlockId(3), cpu));
            assert!(!passed.everywhere(BlockId(3)), "{cpus}");
        }
    }

    #[test]
    fn vcpus_that_get_through_at_once_all_count() {
        let passed = Passed::new(4);
        std::thread::scope(|s| {
            for cpu in 0..4 {
                let passed = &passed;
                s.spawn(move || (0..20_000).for_each(|id| passed.add(BlockId(id), cpu)));
            }
        });
        assert!((0..20_000).all(|id| passed.everywhere(BlockId(id))));
    }
}
