//! How long a native stint took, counted by length for measuring (#6502). Data only, so it builds and is tested on
//! every host.
//!
//! A stint is the time from resuming a stub's thread to the stop that ends it: the hand-over both ways and the guest
//! code between. A first try at running a thread that keeps trapping at once in the translator for a while was slower
//! in every measurement (docs/research/arm64-speed/native-stub.md), and the counts below are what it was tried with.
use std::time::Duration;

/// The upper bounds, in microseconds, of the lengths a stint is counted under: the last count is for every longer one.
pub(super) const BOUNDS: [u64; 5] = [10, 30, 100, 300, 1000];

/// Which of [`BOUNDS`]' lengths `took` falls under, the last being longer than all.
pub(super) fn bucket(took: Duration) -> usize {
    let micros = took.as_micros();
    BOUNDS.iter().position(|&b| micros < u128::from(b)).unwrap_or(BOUNDS.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stints_are_counted_by_length() {
        let us = Duration::from_micros;
        assert_eq!([0, 9, 10, 29, 99, 299, 999, 1000, 90_000].map(|n| bucket(us(n))), [0, 0, 1, 1, 2, 3, 4, 5, 5]);
    }
}
