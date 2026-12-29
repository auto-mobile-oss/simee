//! The host's random numbers, for a guest's RDRAND and RDSEED.
//!
//! What the host's instruction says is the answer: a number, or that there is none now. Nothing here tries again or takes a number
//! from elsewhere. The guest's 16 and 32-bit forms get the low bits of a 64-bit one too, since those two of RDSEED return 0 as if it were
//! a random number on some Zen 5 CPUs, and the 64-bit form doesn't (AMD-SB-7055).

use std::arch::x86_64::{_rdrand64_step, _rdseed64_step};

use emu_x86dec::Feature;

use crate::sys;

/// Whether this CPU has RDRAND. Only then may a guest be offered it: `CpuModel::with_rdrand`, and `Feature::RDRAND` for the decoder.
pub fn has_rdrand() -> bool {
    sys::has(Feature::RDRAND)
}

/// Whether this CPU has RDSEED: `CpuModel::with_rdseed`, and `Feature::RDSEED` for the decoder.
pub fn has_rdseed() -> bool {
    sys::has(Feature::RDSEED)
}

/// One RDRAND of 64 bits: `None` when it left CF clear, and on a CPU without it.
pub fn rdrand() -> Option<u64> {
    let mut number = 0;
    // SAFETY: the CPU has the instruction. It writes `number` and the flags.
    (has_rdrand() && unsafe { _rdrand64_step(&mut number) } == 1).then_some(number)
}

/// One RDSEED of 64 bits, as [`rdrand`].
pub fn rdseed() -> Option<u64> {
    let mut number = 0;
    // SAFETY: the CPU has the instruction. It writes `number` and the flags.
    (has_rdseed() && unsafe { _rdseed64_step(&mut number) } == 1).then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Different numbers, where the CPU has the instruction, and all of their bits. RDSEED runs dry when every CPU of the host asks, so it
    /// gets many tries.
    #[test]
    fn the_numbers_are_the_hosts() {
        for (has, next) in [(has_rdrand(), rdrand as fn() -> Option<u64>), (has_rdseed(), rdseed)] {
            let some: Vec<u64> = (0..1_000_000).filter_map(|_| next()).take(64).collect();
            assert_eq!(some.len(), if has { 64 } else { 0 });
            let different: std::collections::HashSet<_> = some.iter().collect();
            assert_eq!(different.len(), some.len(), "{some:x?}");
            if has {
                // Each bit is the same in all 64 once in 2^63.
                let (any, all) = some.iter().fold((0, u64::MAX), |(any, all), n| (any | n, all & n));
                assert_eq!((any, all), (u64::MAX, 0));
            }
        }
    }
}
