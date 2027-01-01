//! The memory that the recordings of a page may have together. The module's memory is at most 4 GiB, every player of the
//! page shares it, and it stops for good when there is none left: so what would be too much is refused before.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use sim_recording::untrusted::Error;

/// What all recordings may take, counted as their files' bytes and [`ROW_BYTES`] for each row. A third of what there
/// is: a file has a quarter more room than bytes, is in memory twice while it moves, and its texts are in its rows too.
pub const MAX_BYTES: usize = 1280 << 20;

/// About what one row takes beside its text in the file.
pub const ROW_BYTES: usize = 256;

/// The module's.
pub static ALL: Pool = Pool::new(MAX_BYTES);

/// See the module's comment.
#[derive(Debug)]
pub struct Pool {
    held: AtomicUsize,
    max: usize,
}

impl Pool {
    pub const fn new(max: usize) -> Pool {
        Pool { held: AtomicUsize::new(0), max }
    }

    /// Whether there is room for `more` bytes.
    pub fn room(&self, more: usize) -> Result<(), Error> {
        if self.held.load(Relaxed).saturating_add(more) <= self.max {
            return Ok(());
        }
        Err(Error::Limit(format!("the recordings that are open take more than {} MiB together", self.max >> 20)))
    }
}

/// What one recording has of a [`Pool`], given back when it is dropped.
#[derive(Debug)]
pub struct Share {
    pool: &'static Pool,
    bytes: usize,
}

impl Share {
    pub fn new(pool: &'static Pool) -> Share {
        Share { pool, bytes: 0 }
    }

    pub fn pool(&self) -> &'static Pool {
        self.pool
    }

    /// It has `bytes` now, whether there is room or not: ask [`Pool::room`] before.
    pub fn set(&mut self, bytes: usize) {
        self.pool.held.fetch_add(bytes, Relaxed);
        self.pool.held.fetch_sub(std::mem::replace(&mut self.bytes, bytes), Relaxed);
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.set(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_is_given_back() {
        static POOL: Pool = Pool::new(100);
        let (mut a, mut b) = (Share::new(&POOL), Share::new(&POOL));
        a.set(60);
        b.set(30);
        assert_eq!((POOL.room(10), POOL.room(11).map_err(|e| e.kind())), (Ok(()), Err("limit")));
        assert!(POOL.room(usize::MAX).is_err());
        a.set(20);
        assert_eq!(POOL.room(50), Ok(()));
        drop(b);
        assert_eq!((POOL.room(80), POOL.room(81).is_err()), (Ok(()), true));
        // More than there is: nothing else goes in until it is less.
        a.set(300);
        assert!(POOL.room(0).is_err());
        drop(a);
        assert_eq!(POOL.room(100), Ok(()));
    }
}
