//! The seed and the random numbers every comparison draws its cases from.
//!
//! `A64DIFF_SEED` sets the cases and `A64DIFF_ROUNDS` how many; every test prints both, and a
//! failure comes back with the same two on a CPU with the same features.

pub fn setting(name: &str, default: u64) -> u64 {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => v.parse().unwrap_or_else(|_| panic!("{name}={v} is not a number")),
        _ => default,
    }
}

/// The seed and the rounds, printed so that a failure can be run again.
pub fn run_of(test: &str, rounds: u64) -> (u64, u64) {
    let (seed, rounds) = (setting("A64DIFF_SEED", 0x6230), setting("A64DIFF_ROUNDS", rounds));
    println!("{test}: A64DIFF_SEED={seed} A64DIFF_ROUNDS={rounds}");
    (seed, rounds)
}

/// SplitMix64.
pub struct Random(pub u64);

impl Random {
    /// A stream of its own for `name`, so that one group's cases don't depend on the others.
    pub fn of(seed: u64, name: &str) -> Random {
        // FNV-1a.
        let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        Random(Random(seed).next() ^ hash)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// An integer, the values at the edges often.
    pub fn value(&mut self) -> u64 {
        const EDGES: [u64; 8] = [0, 1, u64::MAX, 1 << 63, i64::MAX as u64, 0x8000_0000, 0xffff_ffff, 63];
        match self.below(4) {
            0 => EDGES[self.below(8) as usize],
            _ => self.next(),
        }
    }
}
