//! Which KVM memory slots are in use, and for what: the numbers, the ranges and what a failed call
//! leaves behind. Pure (the call itself is the caller's), so it is tested on every host, and the Tear
//! model `kvm-slots` drives it.

/// Why [`Slots::map`] or [`Slots::unmap`] didn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotError<E> {
    /// Refused before the kernel was asked.
    Refused(&'static str),
    /// The kernel's own error. The table is as it was.
    Kernel(E),
}

/// Memory slots in use: `(slot, guest address, length)`.
pub struct Slots {
    used: Vec<(u32, u64, u64)>,
    limit: u32,
    peak: usize,
}

impl Slots {
    /// None in use, of `limit`.
    pub fn new(limit: u32) -> Slots {
        Slots { used: Vec::new(), limit, peak: 0 }
    }

    /// Has `set` map `[gpa, gpa + len)`, which must not overlap a used slot, at the lowest free slot
    /// number. The slot is in use once `set` succeeded.
    pub fn map<E>(&mut self, gpa: u64, len: u64, set: impl FnOnce(u32) -> Result<(), E>) -> Result<(), SlotError<E>> {
        if len == 0 || gpa.checked_add(len).is_none() {
            return Err(SlotError::Refused("a memory slot needs a non-empty range inside the address space"));
        }
        if self.used.iter().any(|&(_, g, l)| gpa < g + l && g < gpa + len) {
            return Err(SlotError::Refused("guest memory ranges overlap"));
        }
        let free = (0..self.limit).find(|s| self.used.iter().all(|&(u, _, _)| u != *s));
        let slot = free.ok_or(SlotError::Refused("out of KVM memory slots"))?;
        set(slot).map_err(SlotError::Kernel)?;
        self.used.push((slot, gpa, len));
        self.peak = self.peak.max(self.used.len());
        Ok(())
    }

    /// Has `delete` remove the slot mapped at exactly `[gpa, gpa + len)`. The slot stays in use when it
    /// fails: the kernel still has it, so neither its number nor its range is free.
    pub fn unmap<E>(&mut self, gpa: u64, len: u64, delete: impl FnOnce(u32) -> Result<(), E>) -> Result<(), SlotError<E>> {
        let i = self.used.iter().position(|&(_, g, l)| g == gpa && l == len);
        let i = i.ok_or(SlotError::Refused("no guest memory mapped there"))?;
        delete(self.used[i].0).map_err(SlotError::Kernel)?;
        self.used.swap_remove(i);
        Ok(())
    }

    /// The most in use at once so far.
    pub fn peak(&self) -> usize {
        self.peak
    }

    pub fn limit(&self) -> u32 {
        self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(s: &mut Slots, gpa: u64, len: u64) -> Option<u32> {
        let mut got = None;
        s.map(gpa, len, |slot| {
            got = Some(slot);
            Ok::<(), ()>(())
        })
        .ok()
        .and(got)
    }

    fn unmap(s: &mut Slots, gpa: u64, len: u64) -> Option<u32> {
        let mut got = None;
        s.unmap(gpa, len, |slot| {
            got = Some(slot);
            Ok::<(), ()>(())
        })
        .ok()
        .and(got)
    }

    #[test]
    fn slots_take_the_lowest_free_number_and_refuse_overlaps() {
        let mut s = Slots::new(3);
        assert_eq!(map(&mut s, 0x4000_0000, 0x1000), Some(0));
        assert_eq!(map(&mut s, 0x8000_0000, 0x1000), Some(1));
        assert_eq!(map(&mut s, 0x4000_0800, 0x1000), None, "overlaps slot 0");
        assert_eq!(map(&mut s, 0x3fff_f800, 0x1000), None, "overlaps slot 0 from below");
        assert_eq!(map(&mut s, 0, 0), None, "empty");
        assert_eq!(map(&mut s, u64::MAX - 1, 4), None, "wraps");
        assert_eq!(map(&mut s, 0x4000_1000, 0x1000), Some(2), "adjacent is fine");
        assert_eq!(map(&mut s, 0x9000_0000, 0x1000), None, "all slots used");
        assert_eq!(unmap(&mut s, 0x8000_0000, 0x1000), Some(1));
        assert_eq!(unmap(&mut s, 0x8000_0000, 0x1000), None, "already free");
        assert_eq!(unmap(&mut s, 0x4000_0000, 0x800), None, "only exact ranges");
        assert_eq!(map(&mut s, 0x9000_0000, 0x1000), Some(1), "a freed number is reused");
        assert_eq!(s.peak(), 3, "the most in use at once, not the most ever mapped");
    }

    /// The kernel still has a slot it failed to delete: its number names that range until it is gone.
    #[test]
    fn a_call_the_kernel_fails_changes_nothing() {
        let mut s = Slots::new(8);
        assert_eq!(s.map(0x1000, 0x1000, |_| Err("no memory")), Err(SlotError::Kernel("no memory")));
        assert_eq!(s.peak(), 0);
        assert_eq!(map(&mut s, 0x1000, 0x1000), Some(0), "neither the number nor the range was taken");
        assert_eq!(s.unmap(0x1000, 0x1000, |_| Err("no memory")), Err(SlotError::Kernel("no memory")));
        assert_eq!(map(&mut s, 0x1000, 0x1000), None, "still mapped");
        assert_eq!(map(&mut s, 0x2000, 0x1000), Some(1), "slot 0 is still in use");
        assert_eq!(unmap(&mut s, 0x1000, 0x1000), Some(0), "a second try frees it");
    }
}
