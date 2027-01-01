//! The code cache's memory and the vCPU's area: what needs `unsafe`.
//!
//! On macOS the cache is one `MAP_JIT` mapping, which a thread either writes or runs
//! (`pthread_jit_write_protect_np`). On Linux it is one memory file mapped twice, to write and to
//! run, so that no mapping is ever both.

use crate::Error;

/// The stack under the area, which a signal may be delivered on while guest code runs.
const STACK: usize = 64 << 10;

/// The area's bytes, its stack below them.
pub(crate) struct Area {
    base: *mut u8,
}

impl Area {
    const BYTES: usize = STACK + (emu_a64gen::area::SIZE as usize).next_multiple_of(16 << 10);

    pub(crate) fn new() -> Result<Area, Error> {
        // SAFETY: an anonymous mapping at an address the host picks.
        let base = unsafe {
            libc::mmap(core::ptr::null_mut(), Self::BYTES, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0)
        };
        if base == libc::MAP_FAILED {
            return Err(Error::Map("the vCPU's area"));
        }
        Ok(Area { base: base.cast() })
    }

    fn at(&self, offset: u32) -> *mut u64 {
        assert!(offset.is_multiple_of(8) && offset < emu_a64gen::area::SIZE, "{offset:#x} is outside the area");
        // SAFETY: the mapping has `STACK + SIZE` bytes, and `offset` is below `SIZE`.
        unsafe { self.base.add(STACK + offset as usize).cast() }
    }

    pub(crate) fn get(&self, offset: u32) -> u64 {
        // SAFETY: `at` gives an aligned word of the mapping, which only this thread and the code it
        // runs touch.
        unsafe { self.at(offset).read() }
    }

    pub(crate) fn set(&mut self, offset: u32, value: u64) {
        // SAFETY: as in `get`.
        unsafe { self.at(offset).write(value) }
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`, which nothing uses any more.
        unsafe { libc::munmap(self.base.cast(), Self::BYTES) };
    }
}

// SAFETY: the mapping belongs to this value alone.
unsafe impl Send for Area {}

/// Executable memory, filled in words.
pub(crate) struct Code {
    write: *mut u32,
    run: *const u32,
    words: usize,
}

// SAFETY: the mappings belong to this value alone. Threads share it by writing disjoint ranges
// (`put`) and single words that code may be running (`patch`), which the cache's books allow.
unsafe impl Send for Code {}
// SAFETY: as above; nothing else of it changes.
unsafe impl Sync for Code {}

impl Code {
    #[cfg(target_os = "macos")]
    pub(crate) fn new(bytes: usize) -> Result<Code, Error> {
        let protection = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
        let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT;
        // SAFETY: an anonymous mapping at an address the host picks.
        let at = unsafe { libc::mmap(core::ptr::null_mut(), bytes, protection, flags, -1, 0) };
        if at == libc::MAP_FAILED {
            return Err(Error::Map("the code cache (MAP_JIT)"));
        }
        Ok(Code { write: at.cast(), run: at.cast::<u32>().cast_const(), words: bytes / 4 })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn new(bytes: usize) -> Result<Code, Error> {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let failed = Error::Map("the code cache");
        // SAFETY: the name is a C string.
        let fd = unsafe { libc::memfd_create(c"simee-a64".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(failed);
        }
        // SAFETY: a descriptor the call just gave, owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: a descriptor this function owns.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), bytes as libc::off_t) } != 0 {
            return Err(failed);
        }
        // A test run under an emulator that doesn't see a write through one mapping of a file as
        // a change of code in the other asks for one mapping, as writable as it is executable.
        #[cfg(test)]
        if std::env::var_os("SIMEE_TEST_ONE_MAPPING").is_some() {
            // SAFETY: a shared mapping of the whole file at an address the host picks.
            let at = unsafe {
                libc::mmap(
                    core::ptr::null_mut(),
                    bytes,
                    libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                    libc::MAP_SHARED,
                    fd.as_raw_fd(),
                    0,
                )
            };
            return if at == libc::MAP_FAILED {
                Err(failed)
            } else {
                Ok(Code { write: at.cast(), run: at.cast::<u32>().cast_const(), words: bytes / 4 })
            };
        }
        let map = |protection| {
            // SAFETY: a shared mapping of the whole file at an address the host picks.
            let at = unsafe { libc::mmap(core::ptr::null_mut(), bytes, protection, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
            (at != libc::MAP_FAILED).then_some(at.cast::<u32>())
        };
        let write = map(libc::PROT_READ | libc::PROT_WRITE);
        let run = map(libc::PROT_READ | libc::PROT_EXEC);
        match (write, run) {
            (Some(write), Some(run)) => Ok(Code { write, run: run.cast_const(), words: bytes / 4 }),
            _ => Err(failed),
        }
    }

    /// Puts `code` at word `at`, ready for this thread to run.
    ///
    /// # Safety
    /// No other thread writes the range, or runs code in it, meanwhile.
    pub(crate) unsafe fn put(&self, at: usize, code: &[u32]) {
        assert!(at <= self.words && code.len() <= self.words - at, "past the end of the code cache");
        self.writable(true);
        // SAFETY: the range is inside the writing mapping (checked above), which nothing else
        // writes (the caller's), and `code` is not part of it.
        unsafe { core::ptr::copy_nonoverlapping(code.as_ptr(), self.write.add(at), code.len()) };
        self.writable(false);
        self.published(at, code.len());
    }

    /// What the word at `at` is.
    pub(crate) fn word(&self, at: usize) -> u32 {
        assert!(at < self.words);
        // SAFETY: a word of the mapping, which is written whole (`patch`) or not while it is read.
        unsafe { (*self.write.add(at).cast::<core::sync::atomic::AtomicU32>()).load(core::sync::atomic::Ordering::Relaxed) }
    }

    /// Replaces the words at `sites` (word index, new word), each a branch: an instruction that
    /// another thread may be running is changed by one store when it is one of those the Arm
    /// ARM allows (B2.2.5), and a `B` is.
    ///
    /// # Safety
    /// Each site holds a `B`, and so does its new word.
    pub(crate) unsafe fn patch(&self, sites: &[(usize, u32)]) {
        self.writable(true);
        for &(at, word) in sites {
            assert!(at < self.words);
            // SAFETY: a word of the writing mapping, stored whole.
            unsafe { (*self.write.add(at).cast::<core::sync::atomic::AtomicU32>()).store(word, core::sync::atomic::Ordering::Relaxed) };
        }
        self.writable(false);
        self.published_words(sites.iter().map(|&(at, _)| at));
    }

    /// The generic counter's value and its frequency, for timing short things.
    pub(crate) fn ticks() -> u64 {
        let t: u64;
        // SAFETY: reads a register EL0 may read.
        unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) t, options(nomem, nostack)) };
        t
    }

    pub(crate) fn tick_hz() -> u64 {
        let f: u64;
        // SAFETY: reads a register EL0 may read.
        unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack)) };
        f
    }

    /// Context synchronization: what this thread fetches from now on is what other threads
    /// published before (Arm ARM B2.2.5: each thread that runs code another wrote does it).
    pub(crate) fn synchronize() {
        // SAFETY: a barrier.
        unsafe { core::arch::asm!("isb", options(nostack)) };
    }

    #[cfg(target_os = "macos")]
    fn writable(&self, on: bool) {
        // SAFETY: changes what this thread may do with `MAP_JIT` memory, nothing else.
        unsafe { libc::pthread_jit_write_protect_np(i32::from(!on)) };
    }

    #[cfg(target_os = "linux")]
    fn writable(&self, _on: bool) {}

    /// Makes the words at these places what the CPU fetches, with one barrier for all.
    #[cfg(target_os = "macos")]
    fn published_words(&self, at: impl Iterator<Item = usize> + Clone) {
        for at in at {
            self.published(at, 1);
        }
    }

    /// As `published` for single words: the data cache cleaned for all, a barrier, the instruction
    /// cache invalidated for all, barriers.
    #[cfg(target_os = "linux")]
    fn published_words(&self, at: impl Iterator<Item = usize> + Clone) {
        let ctr: u64;
        // SAFETY: reads a register EL0 may read on Linux.
        unsafe { core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
        let line = |field: u64| 4usize << (field & 15);
        let (data, code) = (line(ctr >> 16), line(ctr));
        for at in at.clone() {
            // SAFETY: a word of the writing mapping: cache maintenance on a mapped address.
            unsafe { core::arch::asm!("dc cvau, {}", in(reg) (self.write.add(at).addr() & !(data - 1)), options(nostack)) };
        }
        // SAFETY: a barrier.
        unsafe { core::arch::asm!("dsb ish", options(nostack)) };
        for at in at {
            // SAFETY: as above, for the running mapping.
            unsafe { core::arch::asm!("ic ivau, {}", in(reg) (self.run.add(at).addr() & !(code - 1)), options(nostack)) };
        }
        // SAFETY: barriers.
        unsafe { core::arch::asm!("dsb ish", "isb", options(nostack)) };
    }

    /// Makes what was written at `words` words from `at` what the CPU fetches.
    #[cfg(target_os = "macos")]
    fn published(&self, at: usize, words: usize) {
        unsafe extern "C" {
            fn sys_icache_invalidate(start: *mut core::ffi::c_void, length: usize);
        }
        // SAFETY: a range inside the mapping.
        unsafe { sys_icache_invalidate(self.run.add(at).cast_mut().cast(), words * 4) };
    }

    /// The architecture's sequence for new code (Arm ARM B2.2.5): clean the data cache, invalidate
    /// the instruction cache, and synchronize this thread.
    #[cfg(target_os = "linux")]
    fn published(&self, at: usize, words: usize) {
        let ctr: u64;
        // SAFETY: reads a register EL0 may read on Linux.
        unsafe { core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
        // The smallest lines: of the data cache in bits 19:16, of the instruction cache in 3:0,
        // each the logarithm of a count of words.
        let line = |field: u64| 4usize << (field & 15);
        let each = |start: *const u32, line: usize, data: bool| {
            let mut address = start.addr() & !(line - 1);
            while address < start.addr() + words * 4 {
                if data {
                    // SAFETY: cache maintenance on a mapped address of this process.
                    unsafe { core::arch::asm!("dc cvau, {}", in(reg) address, options(nostack)) };
                } else {
                    // SAFETY: as above.
                    unsafe { core::arch::asm!("ic ivau, {}", in(reg) address, options(nostack)) };
                }
                address += line;
            }
        };
        // SAFETY: both ranges are inside their mappings.
        let (write, run) = unsafe { (self.write.add(at).cast_const(), self.run.add(at)) };
        each(write, line(ctr >> 16), true);
        // SAFETY: a barrier.
        unsafe { core::arch::asm!("dsb ish", options(nostack)) };
        each(run, line(ctr), false);
        // SAFETY: barriers.
        unsafe { core::arch::asm!("dsb ish", "isb", options(nostack)) };
    }

    /// The address word `entry` runs at.
    pub(crate) fn address(&self, entry: usize) -> u64 {
        assert!(entry < self.words);
        self.run.addr() as u64 + 4 * entry as u64
    }

    /// Runs the code at word `entry` on `area`, through the gate at the cache's start.
    ///
    /// # Safety
    /// The words at 0 must be `emu_a64gen::gate`'s and `entry` the first word of a block it made
    /// for this cache, and `area`'s TLB must name only memory that may be read and, in the write
    /// tables, written for as long as this runs. Its `V` must be the address of 512 bytes that
    /// nothing else reads or writes meanwhile.
    pub(crate) unsafe fn run(&self, entry: usize, area: &mut Area) {
        assert!(entry < self.words);
        // SAFETY: the caller's: the gate is an `extern "C"` function of the area and the code.
        let gate: unsafe extern "C" fn(*mut u64, *const u32) = unsafe { core::mem::transmute(self.run) };
        // SAFETY: the caller's; `entry` is inside the mapping.
        unsafe { gate(area.at(0), self.run.add(entry)) };
    }
}

impl Drop for Code {
    fn drop(&mut self) {
        // SAFETY: the mappings made in `new`, which nothing runs or writes any more.
        unsafe {
            libc::munmap(self.write.cast(), self.words * 4);
            if !core::ptr::eq(self.write, self.run) {
                libc::munmap(self.run.cast_mut().cast(), self.words * 4);
            }
        }
    }
}
