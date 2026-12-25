//! Copying more than a few bytes out of guest memory, 16 at a time.
//!
//! The rule of [`Memory`](crate::Memory) holds: a word of 1, 2, 4 or 8 bytes that is aligned is read in one step, also as a part of
//! more, because each 16 bytes that are aligned are. SDM volume 3A, 9.1.1, and APM volume 2, 7.3.2, promise that of MOVDQA for a CPU
//! that has AVX, and of nothing wider. No instruction here is AVX's own.
//!
//! The loads are in assembly, so to Rust another agent makes them, as the guest does, and that others write there meanwhile is no data
//! race. They are ordinary loads, which x86 keeps in order (SDM volume 3A, 9.2.2): what an acquire load promises.
//!
//! On which code may use an xmm register see [`held`](crate::held).

use std::arch::asm;
use std::arch::x86_64::__m128i;

/// The least that [`copy`] copies.
pub(crate) const LEAST: usize = 32;

/// Whether this CPU reads 16 aligned bytes in one step.
#[inline]
pub(crate) fn usable() -> bool {
    std::arch::is_x86_feature_detected!("avx")
}

/// The 16 bytes at `from` in one step, the first in the low bits.
///
/// # Safety
///
/// `from` is a multiple of 16, with memory behind it, and [`usable`] was true.
#[inline]
unsafe fn load(from: *const u8) -> u128 {
    let all: __m128i;
    // SAFETY: the caller's. It reads 16 bytes and changes nothing.
    unsafe {
        asm!("movdqa {}, [{}]", out(xmm_reg) all, in(reg) from, options(nostack, preserves_flags, readonly));
        std::mem::transmute(all)
    }
}

/// The last `16 - skip` bytes of `first` and the first `skip` of `then`. `skip` is at most 16.
#[inline]
fn join(first: u128, then: u128, skip: usize) -> [u8; 16] {
    let bits = 8 * skip as u32;
    let all = first.checked_shr(bits).unwrap_or(0) | then.checked_shl(128 - bits).unwrap_or(0);
    all.to_le_bytes()
}

/// Copies what is at `from` to `into`.
///
/// It reads all of the 16 aligned bytes that the first and the last are in: the same page, so there is memory.
///
/// # Safety
///
/// `from` has `into.len()` bytes, in pages that are mapped, and [`usable`] was true.
///
/// # Panics
///
/// When `into` is shorter than [`LEAST`].
#[inline]
pub(crate) unsafe fn copy(from: *const u8, into: &mut [u8]) {
    let len = into.len();
    assert!(len >= LEAST);
    // SAFETY: a chunk that has one of the bytes, at a multiple of 16, for each call below.
    let chunk = |at: *const u8| unsafe { load(at) };
    let skip = from.addr() % 16;
    let first = chunk(from.wrapping_sub(skip));
    // Which has bytes to copy, as there are 32.
    let mut at = from.wrapping_sub(skip).wrapping_add(16);
    let mut last = chunk(at);
    into[..16].copy_from_slice(&join(first, last, skip));
    let (whole, _) = into[16 - skip..].as_chunks_mut::<16>();
    for (i, to) in whole.iter_mut().enumerate() {
        if i != 0 {
            at = at.wrapping_add(16);
            last = chunk(at);
        }
        *to = last.to_le_bytes();
    }
    // How many bytes of the chunk after those are left.
    let left = (len + skip) % 16;
    if left != 0 {
        into[len - 16..].copy_from_slice(&join(last, chunk(at.wrapping_add(16)), left));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use super::*;

    #[repr(align(4096))]
    struct Page([u8; 4096]);

    #[test]
    fn it_copies_what_is_there_and_nothing_else() {
        if !usable() {
            return;
        }
        let page = Box::new(Page(std::array::from_fn(|i| (i * 7 + i / 256) as u8)));
        for len in (LEAST..200).chain([255, 256, 1000, 1024, 4096]) {
            for at in (0..48).chain(4096 - 48..4096).filter(|at| at + len <= 4096).chain([4096 - len]) {
                let mut to = vec![0xa5; len + 32];
                // SAFETY: inside the page.
                unsafe { copy(page.0.as_ptr().add(at), &mut to[16..16 + len]) };
                assert!(to[16..16 + len] == page.0[at..at + len], "{len} bytes at {at}");
                assert!(to[..16].iter().chain(&to[16 + len..]).all(|b| *b == 0xa5), "{len} bytes at {at}: more were written");
            }
        }
    }

    /// Each aligned word of 8 bytes is all from one store.
    #[test]
    fn no_aligned_word_is_read_in_two_steps() {
        if !usable() {
            return;
        }
        #[repr(align(4096))]
        struct Words([AtomicU64; 16]);
        let words = Words([const { AtomicU64::new(0) }; 16]);
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for i in 0..300_000u64 {
                    let all = if i % 2 == 0 { 0 } else { u64::MAX };
                    words.0.iter().for_each(|w| w.store(all, Ordering::Relaxed));
                }
                done.store(true, Ordering::Relaxed);
            });
            let mut skip = 0;
            while !done.load(Ordering::Relaxed) {
                skip = (skip + 1) % 16;
                let mut to = [0; 100];
                // SAFETY: inside the words, which everybody else uses atomically.
                unsafe { copy(words.0.as_ptr().cast::<u8>().add(skip), &mut to) };
                for word in to[skip.wrapping_neg() % 8..].as_chunks::<8>().0 {
                    assert!(matches!(u64::from_ne_bytes(*word), 0 | u64::MAX), "{word:x?}, {skip} bytes on");
                }
            }
        });
    }
}
