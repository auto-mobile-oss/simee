//! Guest physical memory: where a page of it is in this process, and the accesses the interpreter and the
//! page walk make.

use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use emu_hvf::{GuestRam, HostMemory, HostRange};

use crate::Error;

const PAGE: u64 = 4096;

/// Guest physical memory as the TLB sees it: RAM, and host memory mapped since.
///
/// Guest CPUs and devices write it at any time, so everything here copies, and an aligned access of 1, 2,
/// 4 or 8 bytes is a single one. On x86-64 so is any of them inside a cache line, which a guest counts on (SDM 9.1.1).
pub struct Memory {
    ram: Arc<GuestRam>,
    mapped: RwLock<Vec<Mapped>>,
    /// Another number for each memory, and after each unmapping. TLB entries are good for one of them.
    stamp: AtomicU64,
}

struct Mapped {
    at: u64,
    range: HostRange,
    owner: Arc<dyn HostMemory>,
}

/// A page of guest memory's place in the host; only [`Memory`] makes one.
#[derive(Clone, Copy, Debug)]
pub struct HostPage {
    #[cfg_attr(not(all(target_os = "linux", target_arch = "x86_64")), allow(dead_code))]
    pub(crate) address: usize,
    #[cfg_attr(not(all(target_os = "linux", target_arch = "x86_64")), allow(dead_code))]
    pub(crate) stamp: u64,
}

/// A number that nothing else in the process has, and not 0.
pub(crate) fn new_stamp() -> u64 {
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

    /// Makes `owner`'s range guest memory at `at`. Whole pages, where there is no memory yet. The owner is kept until
    /// [`Memory::unmap`].
    pub fn map(&self, owner: Arc<dyn HostMemory>, at: u64) -> Result<(), Error> {
        let range = owner.range();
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
        mapped.push(Mapped { at, range, owner });
        Ok(())
    }

    /// Takes away the mapping that is exactly `len` bytes at `at`, and answers its owner.
    ///
    /// No access of [`Memory`]'s own is under way when this returns, and no area enters translated code with an
    /// entry for it from now on. One that is in translated code
    /// may still use it: the caller keeps the owner until every vCPU has been outside, or has
    /// polled and gone in again through [`Area::run`](crate::Area::run).
    pub fn unmap(&self, at: u64, len: u64) -> Result<Arc<dyn HostMemory>, Error> {
        let mut mapped = self.mapped.write().unwrap_or_else(PoisonError::into_inner);
        let i = mapped
            .iter()
            .position(|m| m.at == at && m.range.len() as u64 == len)
            .ok_or_else(|| invalid("unmapping host memory that isn't mapped"))?;
        let gone = mapped.swap_remove(i);
        // After the mapping is gone from the list, so that no page made from it has the new stamp.
        self.stamp.store(new_stamp(), Ordering::SeqCst);
        Ok(gone.owner)
    }

    /// Whether all of the `len` bytes at `at` are in the RAM it was made with. It takes no lock.
    pub fn is_ram(&self, at: u64, len: u64) -> bool {
        usize::try_from(len).is_ok_and(|len| self.ram.host_range(at, len).is_some())
    }

    /// The parts of the `len` bytes at `at` that are memory, as addresses and lengths.
    pub fn overlap(&self, at: u64, len: u64) -> Vec<(u64, u64)> {
        let end = at.saturating_add(len);
        let mapped = self.mapped.read().unwrap_or_else(PoisonError::into_inner);
        let all = self.ram.regions().chain(mapped.iter().map(|m| (m.at, m.range.len() as u64)));
        all.map(|(start, n)| (start.max(at), (start + n).min(end)))
            .filter(|(from, to)| from < to)
            .map(|(from, to)| (from, to - from))
            .collect()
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

    /// Where the `len` bytes at `at` are, when they are all in one piece of memory. Only an address: a mapping may
    /// go away at any time ([`Memory::with`]).
    fn host(&self, at: u64, len: usize) -> Option<*mut u8> {
        self.with(at, len, |p| p)
    }

    /// Calls `f` with where the `len` bytes at `at` are. They stay there until it returns: [`Memory::unmap`] waits.
    fn with<R>(&self, at: u64, len: usize, f: impl FnOnce(*mut u8) -> R) -> Option<R> {
        // RAM is there as long as `self`, and takes no lock.
        if let Some(range) = self.ram.host_range(at, len) {
            return Some(f(range.as_ptr()));
        }
        let mapped = self.mapped.read().unwrap_or_else(PoisonError::into_inner);
        let to = mapped.iter().find_map(|m| {
            let offset = usize::try_from(at.checked_sub(m.at)?).ok()?;
            (offset.checked_add(len)? <= m.range.len()).then(|| m.range.as_ptr().wrapping_add(offset))
        })?;
        let done = f(to);
        drop(mapped);
        Some(done)
    }

    /// Whether the page at `frame` is RAM: not a device, and not host memory that was mapped.
    pub fn is_ram_page(&self, frame: u64) -> bool {
        self.ram.host_range(frame & !(PAGE - 1), PAGE as usize).is_some()
    }

    /// The page of RAM at `frame`, by its words, for tables that are read often. `None` for mapped host memory too, which may go away.
    pub fn words(&self, frame: u64) -> Option<&[AtomicU64; 512]> {
        let at = self.ram.host_range(frame & !(PAGE - 1), PAGE as usize)?.as_ptr();
        // SAFETY: a page of guest RAM, which stays where it is as long as `self`. `GuestRam` begins on a host page, so it is aligned. Everybody
        // else uses it atomically or through a guest, as in `read`.
        Some(unsafe { &*at.cast::<[AtomicU64; 512]>() })
    }

    /// The 16 bytes at `at`, for a fetch, the first in the low bits. `None` over the end of a page, where `read` is for it.
    pub fn read_16(&self, at: u64) -> Option<u128> {
        if at % PAGE > PAGE - 16 {
            return None;
        }
        self.with(at, 16, |from| {
            let (words, shift) = (from.wrapping_sub(from.addr() % 8), 8 * (from.addr() % 8));
            // SAFETY: as in `read`: the words that hold these bytes, which are in the same page.
            let word = |i: usize| u128::from(unsafe { AtomicU64::from_ptr(words.add(8 * i).cast()).load(Ordering::Acquire) });
            let low = word(0) | word(1) << 64;
            if shift == 0 { low } else { low >> shift | word(2) << (128 - shift) }
        })
    }

    /// Copies the bytes at `at` to `into`. False when they aren't all memory, and then `into` is as it was.
    pub fn read(&self, at: u64, into: &mut [u8]) -> bool {
        // SAFETY: `with` found all of the range in guest RAM or a mapping, and keeps it there. Whoever
        // writes it meanwhile is a guest, a device or another caller here: the accesses are
        // atomic where they are aligned, and torn bytes are what the guest would see.
        self.with(at, into.len(), |from| unsafe { copy_out(from, into) }).is_some()
    }

    /// Stores `from` at `at`. False when that isn't all memory, and then nothing is stored.
    pub fn write(&self, at: u64, from: &[u8]) -> bool {
        // SAFETY: as in `read`.
        self.with(at, from.len(), |to| unsafe { copy_in(to, from) }).is_some()
    }

    /// Stores the low `size` bytes of `new` at `at` if they hold `old`, in one step that no CPU or device can
    /// get between, and otherwise answers what they hold. `size` is 1, 2, 4, 8 or 16. `None` where there isn't
    /// memory, and where no instruction of the host's may do it: over the end of a cache line, and off x86-64 for 16 bytes
    /// or an address that isn't a multiple of `size`. The caller then has to keep everybody else away.
    pub fn compare_exchange(&self, at: u64, size: usize, old: u128, new: u128) -> Option<Result<(), u128>> {
        self.with(at, size, |to| exchange(to, size, old, new))?
    }
}

/// Cuts `len` bytes at address `at` into accesses that a CPU makes in one step each (SDM 11.1.1): where each begins, from there, and
/// its size, the largest up to 8 bytes that is aligned.
pub fn aligned_pieces(at: usize, len: usize) -> impl Iterator<Item = (usize, usize)> {
    let mut from = 0;
    std::iter::from_fn(move || {
        let size = 1 << (len - from).checked_ilog2()?.min((at.wrapping_add(from) | 8).trailing_zeros());
        from += size;
        Some((from - size, size))
    })
}

/// The `size` bytes at `from` in one `mov`, as the guest's own would be: a single access unless it crosses a cache line.
///
/// # Safety
///
/// As for [`copy_out`]; `size` is 2, 4 or 8.
#[cfg(target_arch = "x86_64")]
unsafe fn load_once(from: *const u8, size: usize) -> u64 {
    use std::arch::asm;
    let value: u64;
    // SAFETY: the caller's. A `mov` needs no alignment, and `asm!` takes one that races with other CPUs' stores.
    unsafe {
        match size {
            2 => {
                asm!("movzx {v:e}, word ptr [{from}]", v = out(reg) value, from = in(reg) from, options(nostack, preserves_flags, readonly))
            }
            4 => {
                asm!("mov {v:e}, dword ptr [{from}]", v = out(reg) value, from = in(reg) from, options(nostack, preserves_flags, readonly))
            }
            _ => asm!("mov {v}, qword ptr [{from}]", v = out(reg) value, from = in(reg) from, options(nostack, preserves_flags, readonly)),
        }
    }
    value
}

/// Stores the low `size` bytes of `value` at `to`, as [`load_once`].
///
/// # Safety
///
/// As for [`load_once`].
#[cfg(target_arch = "x86_64")]
unsafe fn store_once(to: *mut u8, size: usize, value: u64) {
    use std::arch::asm;
    // SAFETY: as in `load_once`.
    unsafe {
        match size {
            2 => asm!("mov word ptr [{to}], {v:x}", v = in(reg) value, to = in(reg) to, options(nostack, preserves_flags)),
            4 => asm!("mov dword ptr [{to}], {v:e}", v = in(reg) value, to = in(reg) to, options(nostack, preserves_flags)),
            _ => asm!("mov qword ptr [{to}], {v}", v = in(reg) value, to = in(reg) to, options(nostack, preserves_flags)),
        }
    }
}

/// Whether an access is one of [`aligned_pieces`] by itself, as nearly all are.
#[inline]
fn is_whole(at: usize, len: usize) -> bool {
    matches!(len, 1 | 2 | 4 | 8) && at.is_multiple_of(len)
}

/// Copies what is at `from` to `into`: 2, 4 or 8 bytes on x86-64 as one access, anything else in [`aligned_pieces`].
///
/// # Safety
///
/// `from` has as many bytes, mapped, which everybody else uses atomically or through a guest.
#[inline]
unsafe fn copy_out(from: *mut u8, into: &mut [u8]) {
    if is_whole(from.addr(), into.len()) {
        // SAFETY: the caller's, and it is aligned.
        return unsafe { load(from, into) };
    }
    #[cfg(target_arch = "x86_64")]
    if let size @ (2 | 4 | 8) = into.len() {
        // SAFETY: the caller's.
        let value = unsafe { load_once(from, size) };
        return into.copy_from_slice(&value.to_ne_bytes()[..size]);
    }
    let (head, words) = middle(from.addr(), into.len());
    let (first, rest) = into.split_at_mut(head);
    let (words, last) = rest.split_at_mut(words);
    for (i, size) in aligned_pieces(from.addr(), first.len()) {
        // SAFETY: as above.
        unsafe { load(from.add(i), &mut first[i..i + size]) };
    }
    let end = head + words.len();
    for (i, word) in words.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        // SAFETY: as above.
        *word = unsafe { AtomicU64::from_ptr(from.add(head + 8 * i).cast()) }.load(Ordering::Acquire).to_ne_bytes();
    }
    for (i, size) in aligned_pieces(0, last.len()) {
        // SAFETY: as above, and `from + end` is a multiple of 8 when there is any left.
        unsafe { load(from.add(end + i), &mut last[i..i + size]) };
    }
}

/// How many bytes of `len` at address `at` come before the first whole word, and how many whole words' bytes follow.
fn middle(at: usize, len: usize) -> (usize, usize) {
    let head = (at.wrapping_neg() % 8).min(len);
    (head, (len - head) & !7)
}

/// Copies `from` to `to`, as [`copy_out`].
///
/// # Safety
///
/// As for [`copy_out`].
#[inline]
unsafe fn copy_in(to: *mut u8, from: &[u8]) {
    if is_whole(to.addr(), from.len()) {
        // SAFETY: the caller's, and it is aligned.
        return unsafe { store(to, from) };
    }
    #[cfg(target_arch = "x86_64")]
    if let size @ (2 | 4 | 8) = from.len() {
        let mut value = [0; 8];
        value[..size].copy_from_slice(from);
        // SAFETY: the caller's.
        return unsafe { store_once(to, size, u64::from_ne_bytes(value)) };
    }
    let (head, words) = middle(to.addr(), from.len());
    let (first, rest) = from.split_at(head);
    let (words, last) = rest.split_at(words);
    for (i, size) in aligned_pieces(to.addr(), first.len()) {
        // SAFETY: as above.
        unsafe { store(to.add(i), &first[i..i + size]) };
    }
    let end = head + words.len();
    for (i, word) in words.as_chunks::<8>().0.iter().enumerate() {
        // SAFETY: as above.
        unsafe { AtomicU64::from_ptr(to.add(head + 8 * i).cast()) }.store(u64::from_ne_bytes(*word), Ordering::Release);
    }
    for (i, size) in aligned_pieces(0, last.len()) {
        // SAFETY: as in `copy_out`.
        unsafe { store(to.add(end + i), &last[i..i + size]) };
    }
}

/// One load of 1, 2, 4 or 8 bytes.
///
/// # Safety
///
/// As for [`copy_out`], and `from` is a multiple of the length.
#[inline]
unsafe fn load(from: *mut u8, to: &mut [u8]) {
    const O: Ordering = Ordering::Acquire;
    // SAFETY: the caller's.
    unsafe {
        match to.len() {
            1 => to[0] = AtomicU8::from_ptr(from).load(O),
            2 => to.copy_from_slice(&AtomicU16::from_ptr(from.cast()).load(O).to_ne_bytes()),
            4 => to.copy_from_slice(&AtomicU32::from_ptr(from.cast()).load(O).to_ne_bytes()),
            _ => to.copy_from_slice(&AtomicU64::from_ptr(from.cast()).load(O).to_ne_bytes()),
        }
    }
}

/// One store, as [`load`].
///
/// # Safety
///
/// As for [`load`].
#[inline]
unsafe fn store(to: *mut u8, from: &[u8]) {
    const O: Ordering = Ordering::Release;
    fn word<const N: usize>(from: &[u8]) -> [u8; N] {
        from.try_into().expect("as many bytes")
    }
    // SAFETY: the caller's.
    unsafe {
        match from.len() {
            1 => AtomicU8::from_ptr(to).store(from[0], O),
            2 => AtomicU16::from_ptr(to.cast()).store(u16::from_ne_bytes(word(from)), O),
            4 => AtomicU32::from_ptr(to.cast()).store(u32::from_ne_bytes(word(from)), O),
            _ => AtomicU64::from_ptr(to.cast()).store(u64::from_ne_bytes(word(from)), O),
        }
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

/// `lock cmpxchg`, which needs no alignment inside a cache line. Over the end of one it stops every CPU of the host, and a
/// kernel with `split_lock_detect=fatal` kills the process for it.
#[cfg(target_arch = "x86_64")]
fn exchange(to: *mut u8, size: usize, old: u128, new: u128) -> Option<Result<(), u128>> {
    use std::arch::asm;
    if to.addr() % 64 + size > 64 {
        return None;
    }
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

    /// Memory that is never freed.
    struct Leaked(HostRange);

    // SAFETY: as it says; only `host` makes one.
    unsafe impl HostMemory for Leaked {
        fn range(&self) -> HostRange {
            self.0
        }
    }

    /// Host pages for a mapping, aligned and never freed.
    fn host(pages: usize) -> Arc<Leaked> {
        #[repr(align(16384))]
        struct Aligned(#[allow(dead_code)] [u8; 16384]);
        let memory: &'static mut [Aligned] = Box::leak((0..pages.div_ceil(4)).map(|_| Aligned([0; 16384])).collect());
        // SAFETY: leaked, so it stays valid.
        Arc::new(Leaked(unsafe { HostRange::from_raw(memory.as_mut_ptr().cast(), pages * 4096) }))
    }

    fn memory() -> Memory {
        Memory::new(Arc::new(GuestRam::split(0, 0x10000, 0x10_0000, 0x10000).expect("RAM")))
    }

    #[test]
    fn the_pieces_of_an_access_are_the_largest_aligned_ones() {
        let pieces = |at, len| aligned_pieces(at, len).map(|(_, size)| size).collect::<Vec<_>>();
        for (at, len, sizes) in [
            (0, 0, &[][..]),
            (3, 1, &[1]),
            (6, 2, &[2]),
            (4, 12, &[4, 8]),
            (0, 12, &[8, 4]),
            (0, 15, &[8, 4, 2, 1]),
            (7, 9, &[1, 8]),
            (2, 8, &[2, 4, 2]),
        ] {
            assert_eq!(pieces(at, len), sizes, "{len} bytes at {at}");
        }
        for (at, len) in (0..16).flat_map(|at| (0..40).map(move |len| (at, len))) {
            let mut next = 0;
            for (from, size) in aligned_pieces(at, len) {
                assert!(from == next && (at + from).is_multiple_of(size), "{len} bytes at {at}");
                next += size;
            }
            assert_eq!(next, len);
        }
    }

    /// An aligned word is written and read in one step, also when it is the start or the end of more (SDM 11.1.1).
    #[test]
    fn no_word_of_a_longer_access_is_seen_half_written() {
        let m = memory();
        // Twelve bytes: a double word and a quad word, or the other way round.
        for at in [0x1004u64, 0x1008] {
            let done = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    for i in 0..400_000 {
                        assert!(m.write(at, &[if i % 2 == 0 { 0 } else { 0xff }; 12]));
                    }
                    done.store(true, Ordering::Relaxed);
                });
                let (long, short) = if at % 8 == 0 { (0, 8) } else { (4, 0) };
                while !done.load(Ordering::Relaxed) {
                    let (mut all, mut word) = ([0; 12], [0; 8]);
                    assert!(m.read(at, &mut all) && m.read(at + long as u64, &mut word));
                    for piece in [&all[long..long + 8], &all[short..short + 4], &word] {
                        assert!(piece.iter().all(|b| *b == piece[0]), "{piece:x?} at {at:#x}");
                    }
                }
            });
        }
    }

    #[test]
    fn what_is_memory_of_a_range() {
        let m = memory();
        m.map(host(4), 0x8000_0000).expect("mapped");
        assert_eq!(m.overlap(0xf000, 0x2000), [(0xf000, 0x1000)]);
        assert_eq!(m.overlap(0x100, 1), [(0x100, 1)]);
        assert_eq!(m.overlap(0x10000, 0xf_0000), []);
        assert_eq!(m.overlap(0x8000, u64::MAX), [(0x8000, 0x8000), (0x10_0000, 0x10000), (0x8000_0000, 0x4000)]);
        assert_eq!(m.overlap(u64::MAX, u64::MAX), []);
        assert!(m.is_ram(0x100, 1) && m.is_ram(0xf000, 0x1000) && m.is_ram(0x10_0000, 0x10000));
        assert!(!m.is_ram(0xf000, 0x1001), "into the hole");
        assert!(!m.is_ram(0x8000_0000, 1), "mapped later");
        assert!(!m.is_ram(0x100, u64::MAX) && !m.is_ram(u64::MAX, 1));
    }

    #[test]
    fn ram_is_neither_a_hole_nor_what_is_mapped_there() {
        let m = memory();
        // One in the hole, right behind the RAM below it, and one above all RAM.
        m.map(host(4), 0x10000).expect("mapped");
        m.map(host(4), 0x8000_0000).expect("mapped");
        for frame in [0, 0xf000, 0xffff, 0x10_0000, 0x10_f000] {
            assert!(m.is_ram_page(frame), "{frame:#x}");
        }
        for frame in [0x10000, 0x13fff, 0x14000, 0xf_f000, 0x11_0000, 0x8000_0000, u64::MAX] {
            assert!(!m.is_ram_page(frame), "{frame:#x}");
        }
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

    #[test]
    fn a_mapping_keeps_its_owner() {
        let m = memory();
        let ram = Arc::new(GuestRam::new(0, 0x10000).expect("RAM"));
        let gone = Arc::downgrade(&ram);
        assert!(emu_hvf::RamRange::new(ram.clone(), 0xf000, 0x2000).is_none(), "not all RAM");
        let part = emu_hvf::RamRange::new(ram.clone(), 0x4000, 0x4000).expect("in it");
        ram.write(0x4010, &[7; 8]).expect("in it");
        m.map(Arc::new(part), 0x8000_0000).expect("mapped");
        drop(ram);
        let mut read = [0; 8];
        assert!(m.read(0x8000_0010, &mut read));
        assert_eq!(read, [7; 8]);
        let owner = m.unmap(0x8000_0000, 0x4000).expect("unmapped");
        assert!(gone.upgrade().is_some(), "for the vCPUs that may still use it");
        drop(owner);
        assert!(gone.upgrade().is_none());
    }

    /// Whoever owns a mapping may free it once `unmap` returns.
    #[test]
    fn unmapping_waits_for_a_copy_that_is_under_way() {
        const LEN: usize = 4 << 20;
        const AT: u64 = 0x8000_0000;
        let m = Arc::new(memory());
        let owner = host(LEN / 4096);
        let range = owner.0;
        let fill = |byte: u8| {
            // SAFETY: LEN leaked bytes, which nobody else uses unless `unmap` returned too early.
            unsafe { std::ptr::write_bytes(range.as_ptr(), byte, LEN) }
        };
        let bytes = |expect: u8| {
            // SAFETY: as above.
            unsafe { std::slice::from_raw_parts(range.as_ptr(), LEN) }.iter().all(|b| *b == expect)
        };
        let copy = |write: bool| {
            m.map(owner.clone(), AT).expect("mapped");
            let started = Arc::new(std::sync::Barrier::new(2));
            let other = std::thread::spawn({
                let (m, started) = (m.clone(), started.clone());
                move || {
                    let mut buffer = vec![if write { 2 } else { 0 }; LEN];
                    started.wait();
                    let done = if write { m.write(AT, &buffer) } else { m.read(AT, &mut buffer) };
                    (done, buffer)
                }
            });
            started.wait();
            std::thread::sleep(std::time::Duration::from_micros(200));
            m.unmap(AT, LEN as u64).expect("unmapped");
            other
        };
        let mut under_way = 0;
        for _ in 0..20 {
            fill(1);
            let other = copy(false);
            fill(3);
            let (done, read) = other.join().expect("the reader");
            assert!(read.iter().all(|b| *b == u8::from(done)), "it read what came after");
            under_way += u32::from(done);

            fill(1);
            let other = copy(true);
            fill(3);
            let (done, _) = other.join().expect("the writer");
            assert!(bytes(3), "it wrote after");
            under_way += u32::from(done);
        }
        assert!(under_way > 0, "no copy began before the memory went");
    }

    /// A guest's own accesses inside a cache line are (SDM 9.1.1), so the interpreter's have to be.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn an_access_inside_a_cache_line_is_never_seen_in_halves() {
        let m = memory();
        let done = std::sync::atomic::AtomicBool::new(false);
        // Each in a line of its own, and none a multiple of its size.
        let places = [(0x1000 + 9, 2usize), (0x1040 + 27, 4), (0x1080 + 3, 8), (0x10c0 + 53, 8)];
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for n in 0..400_000u32 {
                    for (at, size) in places {
                        assert!(m.write(at, &[if n % 2 == 0 { 0xff } else { 0 }; 8][..size]));
                    }
                }
                done.store(true, Ordering::Relaxed);
            });
            while !done.load(Ordering::Relaxed) {
                for (at, size) in places {
                    let mut seen = [0; 8];
                    assert!(m.read(at, &mut seen[..size]));
                    assert!(seen[..size].iter().all(|b| *b == seen[0]), "{size} bytes at {at:#x}: {seen:x?}");
                }
            }
        });
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn swaps_without_alignment_and_of_16_bytes() {
        let m = memory();
        assert!(m.write(0x201, &[1; 8]));
        assert_eq!(m.compare_exchange(0x201, 8, 0x0101_0101_0101_0101, 5), Some(Ok(())));
        assert_eq!(m.compare_exchange(0x201, 8, 0, 6), Some(Err(5)));
        // The last 4 bytes of a cache line, and one more.
        assert_eq!(m.compare_exchange(0x23c, 4, 0, 7), Some(Ok(())));
        assert_eq!(m.compare_exchange(0x23d, 4, 0, 8), None);
        assert!(m.write(0x210, &(3u128 << 64 | 4).to_le_bytes()));
        assert_eq!(m.compare_exchange(0x210, 16, 3 << 64 | 4, 5 << 64 | 6), Some(Ok(())));
        assert_eq!(m.compare_exchange(0x210, 16, 0, 0), Some(Err(5 << 64 | 6)));
        assert_eq!(m.compare_exchange(0x218, 16, 0, 0), None);
    }
}
