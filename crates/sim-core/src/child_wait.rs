//! How long to rest between two looks at something that ends by itself, such as a child process: a
//! short while at first and longer as it goes on, so a tool that takes 5 ms isn't waited for 20.

use std::time::{Duration, Instant};

/// The first rests: a look costs about a microsecond.
const LEAST: Duration = Duration::from_micros(200);

/// The rests of one wait. Each is an eighth of the time waited so far, between 0.2 ms and `most`: an
/// end is seen at most an eighth late, and `most` late at worst.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    started: Instant,
    most: Duration,
}

impl Pace {
    /// Starts a wait that looks at least every `most`.
    pub fn new(most: Duration) -> Self {
        Self { started: Instant::now(), most }
    }

    /// Sleeps until it is time for the next look.
    pub fn rest(&self) {
        std::thread::sleep(step(self.started.elapsed(), self.most));
    }
}

fn step(waited: Duration, most: Duration) -> Duration {
    (waited / 8).max(LEAST).min(most)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rests_grow_with_the_wait_up_to_the_most() {
        let most = Duration::from_millis(20);
        assert_eq!(step(Duration::ZERO, most), LEAST);
        assert_eq!(step(Duration::from_millis(8), most), Duration::from_millis(1));
        assert_eq!(step(Duration::from_secs(5), most), most);
        // A limit below the first rest wins.
        assert_eq!(step(Duration::ZERO, Duration::from_micros(50)), Duration::from_micros(50));
    }

    #[test]
    fn a_long_wait_takes_few_looks() {
        let (most, mut waited, mut looks) = (Duration::from_millis(20), Duration::ZERO, 0);
        while waited < Duration::from_millis(160) {
            waited += step(waited, most);
            looks += 1;
        }
        assert!(looks < 50, "{looks}");
    }
}
