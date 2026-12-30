//! Single stores that need no write tag: to a page that holds code, but to lines that don't.
//!
//! A page of code has no write tags, so each store to it leaves translated code. For one beside the code that is all there is to do, if
//! no translator starts on those very lines before the store has landed. So the vCPU says here which they are, and makes it then.
//!
//! It is the protocol of a write tag ([`crate::Cache::allow_writes`]) for some lines and one store. A vCPU names the lines, then reads
//! their marks. A translator marks the lines, then reads what the vCPUs have named. One of them sees the other, or both do: the store is
//! refused, or the translator waits for the vCPU's next [`crate::Inside::point`] before it reads the bytes.

use std::sync::atomic::Ordering::{Acquire, Release, SeqCst};
use std::sync::atomic::{AtomicU64, fence};

/// In a word that names lines. The first is in bits 11:6, the last in bits 5:0, and the page above.
const NAMED: u64 = 1 << 63;

/// Each vCPU writes its own often.
#[derive(Debug, Default)]
#[repr(align(128))]
struct Named(AtomicU64);

/// What each vCPU may be storing to.
#[derive(Debug)]
pub struct Once {
    cpus: Box<[Named]>,
}

impl Once {
    pub fn new(cpus: usize) -> Once {
        Once { cpus: (0..cpus).map(|_| Named::default()).collect() }
    }

    /// vCPU `cpu` is about to store to these lines, which `marks` then says hold code or not. False when some do.
    ///
    /// Release, for the vCPU's last such store: who sees that it names other lines sees what it stored. The fence pairs with the one in
    /// `Lines::mark`.
    pub fn allow(&self, cpu: usize, frame: u64, lines: u64, marks: impl FnOnce() -> u64) -> bool {
        let named = &self.cpus[cpu].0;
        named.store(NAMED | frame | u64::from(lines.trailing_zeros()) << 6 | u64::from(lines.ilog2()), Release);
        fence(SeqCst);
        let allowed = marks() & lines == 0;
        if !allowed {
            named.store(0, Release);
        }
        allowed
    }

    /// The vCPU's store has landed.
    pub fn over(&self, cpu: usize) {
        self.cpus[cpu].0.store(0, Release);
    }

    /// After `Lines::mark`: whether a vCPU may be storing to one of these lines.
    pub fn is_allowed(&self, frame: u64, lines: u64) -> bool {
        self.cpus.iter().any(|n| {
            let word = n.0.load(Acquire);
            let (first, last) = (word >> 6 & 63, word & 63);
            word & !0xfff == NAMED | frame && lines & (u64::MAX >> (63 - (last - first)) << first) != 0
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering::Relaxed;

    use super::*;
    use crate::lines::Lines;
    use crate::tests::{ROUNDS, both_missed};

    #[test]
    fn lines_are_named_one_store_at_a_time() {
        let once = Once::new(2);
        assert!(once.allow(0, 0x5000, 0b110, || !0b110));
        for (frame, lines, expect) in [(0x5000, 0b10, true), (0x5000, 0b1100, true), (0x5000, 0b1001, false), (0x6000, !0, false)] {
            assert_eq!(once.is_allowed(frame, lines), expect, "{frame:#x} {lines:#b}");
        }
        // The first and last lines, and page 0.
        assert!(once.allow(0, 0, 1 << 63, || 1) && once.is_allowed(0, 1 << 63) && !once.is_allowed(0, !0 >> 1));
        assert!(once.allow(1, 0, 1, || 0) && once.is_allowed(0, 1) && once.is_allowed(0, 1 << 63));
        assert!(!once.is_allowed(0x5000, !0), "that store is over");
        // A page of code.
        assert!(!once.allow(1, 0, 0b11, || 0b10) && !once.is_allowed(0, 1));
        once.over(0);
        assert!(!once.is_allowed(0, !0));
    }

    #[test]
    fn a_named_line_or_a_mark_is_seen_by_the_other_side() {
        let (lines, once) = (Lines::new(ROUNDS), Once::new(1));
        let frame = |i: usize| i as u64 * 4096;
        lines.get(frame(ROUNDS - 1));
        let translator = |i| {
            lines.mark(frame(i), 1);
            (once.is_allowed(frame(i), 1), ())
        };
        let vcpu = |i| (!once.allow(0, frame(i), 1, || lines.get(frame(i))), ());
        assert_eq!(both_missed(translator, vcpu), 0, "stores that no translator waits for");
    }

    /// A translator that finds the vCPU at its next store has what the last one stored.
    #[test]
    fn who_sees_the_next_line_sees_the_last_store() {
        let (lines, once) = (Lines::new(ROUNDS), Once::new(1));
        let frame = |i: usize| i as u64 * 4096;
        let ram: Vec<AtomicBool> = (0..ROUNDS).map(|_| AtomicBool::new(false)).collect();
        lines.get(frame(ROUNDS - 1));
        let translator = |i: usize| {
            lines.mark(frame(i), 1);
            (once.is_allowed(frame(i), 1) || ram[i].load(Relaxed), ())
        };
        let vcpu = |i: usize| {
            let allowed = once.allow(0, frame(i), 1, || lines.get(frame(i)));
            if allowed {
                ram[i].store(true, Relaxed);
                once.allow(0, frame(i), 2, || 0);
            }
            (!allowed, ())
        };
        assert_eq!(both_missed(translator, vcpu), 0, "bytes from before a store that nobody waits for");
    }
}
