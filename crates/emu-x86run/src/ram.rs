//! Guest physical memory: where a page of it is in this process, and the accesses the interpreter and the
//! page walk make.

use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use emu_hvf::{GuestRam, HostRange};

use crate::Error;

const PAGE: u64 = 4096;

/// Guest physical memory as the TLB sees it: RAM, and host memory mapped since.
///
/// Guest CPUs and devices write it at any time, so everything here copies, and an aligned access of 1, 2,
/// 4 or 8 bytes is a single one.
pub struct Memory {
    ram: Arc<GuestRam>,
    mapped: RwLock<Vec<Mapped>>,
    /// Another number for each memory, and after each unmapping. TLB entries are good for one of them.
    stamp: AtomicU64,
}

#[derive(Clone, Copy)]
struct Mapped {
    at: u64,
    range: HostRange,
}

/// A page of guest memory's place in the host; only [`Memory`] makes one.
#[derive(Clone, Copy, Debug)]
pub struct HostPage {
    #[cfg_attr(not(all(target_os = "linux", target_arch = "x86_64")), allow(dead_code))]
    pub(crate) address: usize,
    #[cfg_attr(not(all(target_os = "linux", target_arch = "x86_64")), allow(dead_code))]
    pub(crate) stamp: u64,
}

fn new_stamp() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn invalid(what: &'static str) -> Error {
    Error::Os(what, std::io::ErrorKind::InvalidInput.into())
}

impl std::fmt::Debug for Memory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memory").field("ram", &self.ram.len()).field("stamp", &self.stamp).finish_non_exhaustive()
    }
}

impl Memory {
    pub fn new(ram: Arc<GuestRam>) -> Memory {
        Memory { ram, mapped: RwLock::default(), stamp: AtomicU64::new(new_stamp()) }
    }

    /// Makes `range` guest memory at `at`. Whole pages, where there is no memory yet.
    pub fn map(&self, range: HostRange, at: u64) -> Result<(), Error> {
        let len = range.len() as u64;
        if len == 0 || !len.is_multiple_of(PAGE) || !at.is_multiple_of(PAGE) || !(range.as_ptr() as u64).is_multiple_of(PAGE) {
            return Err(invalid("mapping host memory that isn't whole pages"));
        }
        let end = at.checked_add(len).ok_or_else(|| invalid("mapping host memory past the end of guest memory"))?;
        let mut mapped = self.mapped.write().unwrap_or_else(PoisonError::into_inner);
        let taken = self.ram.regions().chain(mapped.iter().map(|m| (m.at, m.range.len() as u64)));
        if taken.into_iter().any(|(start, n)| start < end && at < start + n) {
            return Err(invalid("mapping host memory over other guest memory"));
        }
        mapped.push(Mapped { at, range });
        Ok(())
    }

    /// Takes away the mapping that is exactly `len` bytes at `at`.
    ///
    /// No area enters translated code with an entry for it from now on. One that is in translated code
    /// may still use it: the caller frees the memory only once every vCPU has been outside, or has
    /// polled and gone in again through [`Area::run`](crate::Area::run).
    pub fn unmap(&self, at: u64, len: u64) -> Result<(), Error> {
        let mut mapped = self.mapped.write().unwrap_or_else(PoisonError::into_inner);
        let i = mapped
            .iter()
            .position(|m| m.at == at && m.range.len() as u64 == len)
            .ok_or_else(|| invalid("unmapping host memory that isn't mapped"))?;
        mapped.swap_remove(i);
        // After the mapping is gone from the list, so that no page made from it has the new stamp.
        self.stamp.store(new_stamp(), Ordering::SeqCst);
        Ok(())
    }

    /// The host's page behind the guest's at `frame`, or `None` where there is no memory.
    pub fn page(&self, frame: u64) -> Option<HostPage> {
        // Before the lookup: a page found in a mapping that goes away meanwhile has the old stamp.
        let stamp = self.stamp();
        let address = self.host(frame & !(PAGE - 1), PAGE as usize)? as usize;
        // GuestRam and `map` place whole pages on whole pages, or the TLB's sums would be wrong.
        address.is_multiple_of(PAGE as usize).then_some(HostPage { address, stamp })
    }

    pub(crate) fn stamp(&self) -> u64 {
        self.stamp.load(Ordering::SeqCst)
    }

    /// Where the `len` bytes at `at` are, when they are all in one piece of memory.
    fn host(&self, at: u64, len: usize) -> Option<*mut u8> {
        if let Some(range) = self.ram.host_range(at, len) {
            return Some(range.as_ptr());
        }
        let mapped = self.mapped.read().unwrap_or_else(PoisonError::into_inner);
        mapped.iter().find_map(|m| {
            let offset = usize::try_from(at.checked_sub(m.at)?).ok()?;
            (offset.checked_add(len)? <= m.range.len()).then(|| m.range.as_ptr().wrapping_add(offset))
        })
    }

    /// The 16 bytes at `at`, for a fetch, the first in the low bits. `None` over the end of a page, where `read` is for it.
    pub fn read_16(&self, at: u64) -> Option<u128> {
        let from = (at % PAGE <= PAGE - 16).then(|| self.host(at, 16)).flatten()?;
        let (words, shift) = (from.wrapping_sub(from.addr() % 8), 8 * (from.addr() % 8));
        // SAFETY: as in `read`: the words that hold these bytes, which are in the same page.
        let word = |i: usize| u128::from(unsafe { AtomicU64::from_ptr(words.add(8 * i).cast()).load(Ordering::Acquire) });
        let low = word(0) | word(1) << 64;
        Some(if shift == 0 { low } else { low >> shift | word(2) << (128 - shift) })
    }

    /// Copies the bytes at `at` to `into`. False when they aren't all memory, and then `into` is as it was.
    pub fn read(&self, at: u64, into: &mut [u8]) -> bool {
        let Some(from) = self.host(at, into.len()) else { return false };
        // SAFETY: `host` found all of the range in guest RAM or a mapping its owner keeps valid. Whoever
        // writes it meanwhile is a guest, a device or another caller here: the accesses are
        // atomic where they are aligned, and torn bytes are what the guest would see.
        unsafe {
            match (into.len(), from.addr() % into.len().max(1)) {
                (2, 0) => into.copy_from_slice(&AtomicU16::from_ptr(from.cast()).load(Ordering::Acquire).to_ne_bytes()),
                (4, 0) => into.copy_from_slice(&AtomicU32::from_ptr(from.cast()).load(Ordering::Acquire).to_ne_bytes()),
                (8, 0) => into.copy_from_slice(&AtomicU64::from_ptr(from.cast()).load(Ordering::Acquire).to_ne_bytes()),
                _ => {
                    // Bytes up to a multiple of 8, words, and bytes.
                    let (head, rest) = into.split_at_mut(from.align_offset(8).min(into.len()));
                    let after = from.add(head.len());
                    let (words, tail) = rest.as_chunks_mut::<8>();
                    let bytes = |to: &mut [u8], from: *mut u8| {
                        for (i, b) in to.iter_mut().enumerate() {
                            *b = AtomicU8::from_ptr(from.add(i)).load(Ordering::Acquire);
                        }
                    };
                    bytes(head, from);
                    bytes(tail, after.add(8 * words.len()));
                    for (i, w) in words.iter_mut().enumerate() {
                        *w = AtomicU64::from_ptr(after.add(8 * i).cast()).load(Ordering::Acquire).to_ne_bytes();
                    }
                }
            }
        }
        true
    }

    /// Stores `from` at `at`. False when that isn't all memory, and then nothing is stored.
    pub fn write(&self, at: u64, from: &[u8]) -> bool {
        let Some(to) = self.host(at, from.len()) else { return false };
        // SAFETY: as in `read`.
        unsafe {
            match (from, to.addr() % from.len().max(1)) {
                (&[a, b], 0) => AtomicU16::from_ptr(to.cast()).store(u16::from_ne_bytes([a, b]), Ordering::Release),
                (&[a, b, c, d], 0) => AtomicU32::from_ptr(to.cast()).store(u32::from_ne_bytes([a, b, c, d]), Ordering::Release),
                (&[a, b, c, d, e, f, g, h], 0) => {
                    AtomicU64::from_ptr(to.cast()).store(u64::from_ne_bytes([a, b, c, d, e, f, g, h]), Ordering::Release);
                }
                _ => {
                    for (i, b) in from.iter().enumerate() {
                        AtomicU8::from_ptr(to.add(i)).store(*b, Ordering::Release);
                    }
                }
            }
        }
        true
    }

    /// Stores the low `size` bytes of `new` at `at` if they hold `old`, in one step that no CPU or device can
    /// get between, and otherwise answers what they hold. `size` is 1, 2, 4, 8 or 16. `None` where there isn't
    /// memory, and off x86-64 for 16 bytes or an address that isn't a multiple of `size`.
    pub fn compare_exchange(&self, at: u64, size: usize, old: u128, new: u128) -> Option<Result<(), u128>> {
        let to = self.host(at, size)?;
        exchange(to, size, old, new)
    }
}

/// The page walk's memory: one vCPU's handle.
impl emu_x86walk::Memory for &Memory {
    fn read(&mut self, address: u64) -> Option<u64> {
        let mut word = [0; 8];
        Memory::read(self, address, &mut word).then_some(u64::from_le_bytes(word))
    }

    fn compare_exchange(&mut self, address: u64, old: u64, new: u64) -> bool {
        // A table that isn't memory ignores the write, as the bus would.
        Memory::compare_exchange(self, address, 8, old.into(), new.into()).is_none_or(|r| r.is_ok())
    }
}

/// `lock cmpxchg`, which needs no alignment: that is what the guest's own does.
#[cfg(target_arch = "x86_64")]
fn exchange(to: *mut u8, size: usize, old: u128, new: u128) -> Option<Result<(), u128>> {
    use std::arch::asm;
    let mut found = old as u64;
    // SAFETY: the caller found `size` bytes of guest memory at `to`. `cmpxchg` writes rax and the flags,
    // which asm! assumes changed. The 16 byte form is called only where the CPU has it, on an aligned address.
    unsafe {
        match size {
            1 => asm!("lock cmpxchg byte ptr [{to}], {new}", to = in(reg) to, new = in(reg_byte) new as u8, inout("rax") found),
            2 => asm!("lock cmpxchg word ptr [{to}], {new:x}", to = in(reg) to, new = in(reg) new as u64, inout("rax") found),
            4 => asm!("lock cmpxchg dword ptr [{to}], {new:e}", to = in(reg) to, new = in(reg) new as u64, inout("rax") found),
            8 => asm!("lock cmpxchg qword ptr [{to}], {new}", to = in(reg) to, new = in(reg) new as u64, inout("rax") found),
            16 => {
                // #GP for an address that isn't a multiple of 16: the interpreter raises the guest's first.
                if !to.addr().is_multiple_of(16) {
                    return None;
                }
                if !std::arch::is_x86_feature_detected!("cmpxchg16b") {
                    return None;
                }
                // RBX is LLVM's own at times, so the low half of `new` is swapped in and out of it. Every other
                // operand has a register named, none of them RBX.
                let (mut low, mut high) = (old as u64, (old >> 64) as u64);
                asm!("xchg rbx, rsi", "lock cmpxchg16b [rdi]", "mov rbx, rsi", in("rdi") to, inout("rsi") new as u64 => _,
                     in("rcx") (new >> 64) as u64, inout("rax") low, inout("rdx") high);
                let found = u128::from(high) << 64 | u128::from(low);
                return Some(if found == old { Ok(()) } else { Err(found) });
            }
            _ => return None,
        }
    }
    let mask = u64::MAX >> (64 - 8 * size as u32);
    Some(if found & mask == old as u64 & mask { Ok(()) } else { Err(u128::from(found & mask)) })
}

#[cfg(not(target_arch = "x86_64"))]
fn exchange(to: *mut u8, size: usize, old: u128, new: u128) -> Option<Result<(), u128>> {
    const O: Ordering = Ordering::SeqCst;
    if !matches!(size, 1 | 2 | 4 | 8) || to.align_offset(size) != 0 {
        return None;
    }
    // SAFETY: the caller found `size` bytes of guest memory at `to`, which is aligned.
    let r = unsafe {
        match size {
            1 => AtomicU8::from_ptr(to).compare_exchange(old as u8, new as u8, O, O).map(|_| ()).map_err(u128::from),
            2 => AtomicU16::from_ptr(to.cast()).compare_exchange(old as u16, new as u16, O, O).map(|_| ()).map_err(u128::from),
            4 => AtomicU32::from_ptr(to.cast()).compare_exchange(old as u32, new as u32, O, O).map(|_| ()).map_err(u128::from),
            _ => AtomicU64::from_ptr(to.cast()).compare_exchange(old as u64, new as u64, O, O).map(|_| ()).map_err(u128::from),
        }
    };
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Host pages for a mapping, aligned and never freed.
    fn host(pages: usize) -> HostRange {
        #[repr(align(16384))]
        struct Aligned(#[allow(dead_code)] [u8; 16384]);
        let memory: &'static mut [Aligned] = Box::leak((0..pages.div_ceil(4)).map(|_| Aligned([0; 16384])).collect());
        // SAFETY: leaked, so it stays valid.
        unsafe { HostRange::from_raw(memory.as_mut_ptr().cast(), pages * 4096) }
    }

    fn memory() -> Memory {
        Memory::new(Arc::new(GuestRam::split(0, 0x10000, 0x10_0000, 0x10000).expect("RAM")))
    }

    #[test]
    fn a_page_names_guest_memory_or_nothing() {
        let m = memory();
        let first = m.page(0x3000).expect("RAM");
        assert_eq!(m.page(0x3fff).expect("RAM").address, first.address);
        assert_eq!(first.address % 4096, 0);
        for hole in [0x10000, 0xf_f000, 0x11_0000, u64::MAX] {
            assert!(m.page(hole).is_none(), "{hole:#x}");
        }
        m.map(host(4), 0x8000_0000).expect("mapped");
        assert!(m.page(0x8000_3000).is_some());
        assert!(m.page(0x8000_4000).is_none());
        assert!(m.map(host(4), 0x8000_3000).is_err(), "over another mapping");
        assert!(m.map(host(4), 0xf000).is_err(), "over RAM");
        assert!(m.map(host(1), 0x9000_0001).is_err());
        let old = m.page(0x8000_0000).expect("mapped");
        assert!(m.unmap(0x8000_0000, 4096).is_err(), "a part of it");
        m.unmap(0x8000_0000, 4 * 4096).expect("unmapped");
        assert!(m.page(0x8000_0000).is_none());
        assert_ne!(old.stamp, m.stamp(), "an area can tell that the page is gone");
    }

    #[test]
    fn copies_stay_inside_and_swaps_are_exact() {
        let m = memory();
        let bytes: Vec<u8> = (0..32).collect();
        for at in 0..9u64 {
            for len in 0..33usize {
                assert!(m.write(0x100 + at, &bytes[..len]));
                let mut back = vec![0xff; len];
                assert!(m.read(0x100 + at, &mut back));
                assert_eq!(back, bytes[..len], "{len} bytes at {at}");
            }
        }
        assert!(m.write(0xfe0, &bytes));
        for at in 0..32 {
            let expect = bytes[at..].first_chunk().filter(|_| at <= 16).map(|b| u128::from_le_bytes(*b));
            assert_eq!(m.read_16(0xfe0 + at as u64), expect, "16 bytes at {at}");
        }
        assert_eq!(m.read_16(0x1_0000), None, "a hole");
        assert!(!m.write(0xfffc, &bytes[..8]), "runs into the hole");
        let mut same = [7; 8];
        assert!(!m.read(0xfffc, &mut same));
        assert_eq!(same, [7; 8]);

        for size in [1usize, 2, 4, 8] {
            assert!(m.write(0x200, &[0x11; 24]));
            let (old, new) = (0x1111_1111_1111_1111u128, 0x2222_2222_2222_2222u128);
            assert_eq!(m.compare_exchange(0x208, size, old, new), Some(Ok(())));
            let found = m.compare_exchange(0x208, size, old, 0).expect("memory").expect_err("changed");
            assert_eq!(found, new & ((1 << (8 * size)) - 1));
            let mut around = [0; 24];
            assert!(m.read(0x200, &mut around));
            assert_eq!(around.iter().filter(|b| **b == 0x22).count(), size);
        }
        assert_eq!(m.compare_exchange(0xfffc, 8, 0, 0), None);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn swaps_without_alignment_and_of_16_bytes() {
        let m = memory();
        assert!(m.write(0x201, &[1; 8]));
        assert_eq!(m.compare_exchange(0x201, 8, 0x0101_0101_0101_0101, 5), Some(Ok(())));
        assert_eq!(m.compare_exchange(0x201, 8, 0, 6), Some(Err(5)));
        assert!(m.write(0x210, &(3u128 << 64 | 4).to_le_bytes()));
        assert_eq!(m.compare_exchange(0x210, 16, 3 << 64 | 4, 5 << 64 | 6), Some(Ok(())));
        assert_eq!(m.compare_exchange(0x210, 16, 0, 0), Some(Err(5 << 64 | 6)));
        assert_eq!(m.compare_exchange(0x218, 16, 0, 0), None);
    }
}
