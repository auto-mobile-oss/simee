//! The frame ring's seqlock, one slot at a time. The display server writes a slot (`begin_write`,
//! the bytes, `end_write`); a client in another process reads it (the header, `fence_before_data`,
//! the bytes, `fence_after_data`, the sequence number again) and keeps the bytes only if the
//! sequence number is even and unchanged.
//!
//! The steps live here, not inline in the two sides, so a loom model (`tests/ring.rs`, built with
//! `RUSTFLAGS="--cfg loom"`) runs the code that ships rather than a copy that can drift. A normal
//! build uses std's atomics and fences; loom's replace them only under that cfg. `scripts/check-loom.sh`
//! also builds the model without the writer's or the reader's fences (`simee_no_writer_fence`,
//! `simee_no_reader_fences`, which nothing else sets) and expects it to fail.

#[cfg(loom)]
use loom::sync::atomic::fence;
use std::sync::atomic::Ordering;
#[cfg(not(loom))]
use std::sync::atomic::fence;

/// A slot's sequence number: the writer's side of the word the reader polls.
pub trait SeqWord {
    /// Loads the word with at least acquire ordering.
    fn load_acquire(&mut self) -> u64;
    /// Stores the word with at least release ordering.
    fn store_release(&mut self, value: u64);
}

/// The writer's first step: the sequence number goes odd, and that is visible before the first
/// byte of the new frame. Returns the odd value to hand to [`end_write`].
pub fn begin_write(word: &mut impl SeqWord) -> u64 {
    let seq = word.load_acquire() | 1;
    word.store_release(seq);
    if !cfg!(simee_no_writer_fence) {
        fence(Ordering::SeqCst);
    }
    seq
}

/// The writer's last step, after the bytes and the header: the sequence number goes even. The
/// release store puts them before it.
pub fn end_write(word: &mut impl SeqWord, odd: u64) {
    word.store_release(odd + 1);
}

/// The reader's barrier between the header (and its sequence number) and the data bytes.
pub fn fence_before_data() {
    if !cfg!(simee_no_reader_fences) {
        fence(Ordering::Acquire);
    }
}

/// The reader's barrier between the data bytes and the second read of the sequence number.
pub fn fence_after_data() {
    if !cfg!(simee_no_reader_fences) {
        fence(Ordering::Acquire);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct Plain(AtomicU64);
    impl SeqWord for Plain {
        fn load_acquire(&mut self) -> u64 {
            self.0.load(Ordering::Acquire)
        }
        fn store_release(&mut self, value: u64) {
            self.0.store(value, Ordering::Release);
        }
    }

    #[test]
    fn a_write_goes_odd_then_even_and_advances_by_two() {
        let mut w = Plain(AtomicU64::new(2));
        let odd = begin_write(&mut w);
        assert_eq!((odd, w.0.load(Ordering::Relaxed)), (3, 3));
        end_write(&mut w, odd);
        assert_eq!(w.0.load(Ordering::Relaxed), 4);
        let odd = begin_write(&mut w);
        end_write(&mut w, odd);
        assert_eq!(w.0.load(Ordering::Relaxed), 6);
    }
}
