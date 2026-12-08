//! The VM-wide software breakpoint table.
//!
//! A breakpoint is `brk #0` written over the instruction. It is in guest memory only while the
//! guest runs: [`Breakpoints::plant`] on resume, [`Breakpoints::unplant`] on every stop, so gdb's
//! memory reads see the original bytes and a vCPU stopped on one steps off it before the others
//! run past it. The table is shared by every vCPU (QEMU's review found a per-vCPU list a bug).

/// `brk #0`, little-endian.
pub const BRK0: [u8; 4] = 0xd420_0000u32.to_le_bytes();

/// Guest physical memory a breakpoint is written through.
pub trait GuestMem {
    /// Fills `buf` from IPA `ipa`; false if any byte is outside RAM.
    fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool;
    /// Writes `data` at IPA `ipa`; false if any byte is outside RAM.
    fn write_phys(&mut self, ipa: u64, data: &[u8]) -> bool;
}

struct Entry {
    va: u64,
    ipa: u64,
    /// The instruction that `brk` replaced, once planted.
    saved: Option<[u8; 4]>,
}

/// The breakpoints gdb asked for.
#[derive(Default)]
pub struct Breakpoints {
    entries: Vec<Entry>,
}

impl Breakpoints {
    /// Adds a breakpoint at virtual address `va`, which translated to `ipa`. False if it was
    /// already there (gdb may send `Z0` twice for one address; one `z0` removes it).
    pub fn add(&mut self, va: u64, ipa: u64) -> bool {
        if self.entries.iter().any(|e| e.va == va) {
            return false;
        }
        self.entries.push(Entry { va, ipa, saved: None });
        true
    }

    /// Removes the breakpoint at `va`; false if there was none. Call it with the table unplanted.
    pub fn remove(&mut self, va: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.va != va);
        self.entries.len() != before
    }

    pub fn contains(&self, va: u64) -> bool {
        self.entries.iter().any(|e| e.va == va)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Writes every breakpoint into guest memory. Returns the virtual addresses that couldn't be
    /// written (their page left RAM); those stay in the table, unplanted.
    pub fn plant(&mut self, mem: &mut impl GuestMem) -> Vec<u64> {
        let mut failed = Vec::new();
        for e in self.entries.iter_mut().filter(|e| e.saved.is_none()) {
            let mut orig = [0u8; 4];
            if mem.read_phys(e.ipa, &mut orig) && mem.write_phys(e.ipa, &BRK0) {
                e.saved = Some(orig);
            } else {
                failed.push(e.va);
            }
        }
        failed
    }

    /// Puts every planted instruction back, where the `brk` is still the word there. If the guest
    /// rewrote the site (a module loaded over it, a page reused), what it wrote stays and the
    /// record is dropped.
    pub fn unplant(&mut self, mem: &mut impl GuestMem) {
        for e in &mut self.entries {
            if let Some(orig) = e.saved.take() {
                let mut now = [0u8; 4];
                if mem.read_phys(e.ipa, &mut now) && now == BRK0 {
                    mem.write_phys(e.ipa, &orig);
                }
            }
        }
    }

    /// Forgets every breakpoint (a dropped connection), putting instructions back first.
    pub fn clear(&mut self, mem: &mut impl GuestMem) {
        self.unplant(mem);
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram(Vec<u8>);
    impl GuestMem for Ram {
        fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool {
            let a = ipa as usize;
            self.0.get(a..a + buf.len()).map(|s| buf.copy_from_slice(s)).is_some()
        }
        fn write_phys(&mut self, ipa: u64, data: &[u8]) -> bool {
            let a = ipa as usize;
            self.0.get_mut(a..a + data.len()).map(|s| s.copy_from_slice(data)).is_some()
        }
    }

    #[test]
    fn plant_writes_brk_and_unplant_restores() {
        let mut ram = Ram((0..64).collect());
        let mut t = Breakpoints::default();
        assert!(t.add(0xffff_0000_0000_0010, 0x10));
        assert!(t.plant(&mut ram).is_empty());
        assert_eq!(ram.0[0x10..0x14], BRK0);
        t.unplant(&mut ram);
        assert_eq!(ram.0[0x10..0x14], [0x10, 0x11, 0x12, 0x13]);
    }

    #[test]
    fn planting_twice_does_not_save_the_brk() {
        let mut ram = Ram((0..64).collect());
        let mut t = Breakpoints::default();
        t.add(0x10, 0x10);
        t.plant(&mut ram);
        t.plant(&mut ram);
        t.unplant(&mut ram);
        assert_eq!(ram.0[0x10..0x14], [0x10, 0x11, 0x12, 0x13]);
    }

    #[test]
    fn a_site_the_guest_rewrote_is_left_alone() {
        let mut ram = Ram((0..64).collect());
        let mut t = Breakpoints::default();
        t.add(0x10, 0x10);
        t.plant(&mut ram);
        ram.0[0x10..0x14].copy_from_slice(&[0xaa; 4]);
        t.unplant(&mut ram);
        assert_eq!(ram.0[0x10..0x14], [0xaa; 4]);
        // The record is gone: a second unplant doesn't restore stale bytes either.
        t.unplant(&mut ram);
        assert_eq!(ram.0[0x10..0x14], [0xaa; 4]);
    }

    #[test]
    fn duplicates_and_removal() {
        let mut t = Breakpoints::default();
        assert!(t.add(8, 8));
        assert!(!t.add(8, 8));
        assert!(t.contains(8));
        assert!(t.remove(8));
        assert!(!t.remove(8));
        assert!(t.is_empty());
    }

    #[test]
    fn an_unwritable_page_is_reported_and_kept() {
        let mut ram = Ram(vec![0; 16]);
        let mut t = Breakpoints::default();
        t.add(0x1000, 0x1000);
        assert_eq!(t.plant(&mut ram), vec![0x1000]);
        assert_eq!(t.len(), 1);
    }

    #[test]
    fn clear_restores_memory() {
        let mut ram = Ram(vec![7; 16]);
        let mut t = Breakpoints::default();
        t.add(4, 4);
        t.plant(&mut ram);
        t.clear(&mut ram);
        assert_eq!(ram.0, vec![7; 16]);
        assert!(t.is_empty());
    }
}
