//! Mappings and the few system calls the crate makes.

use std::ffi::{CStr, c_int, c_uint};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use emu_x86dec::{Feature, Model};

use crate::Error;

pub(crate) const PAGE: usize = 4096;

/// A range of this process's addresses, unmapped when dropped.
#[derive(Debug)]
pub(crate) struct Mapping {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: an address and a length. Whoever reads or writes behind it answers for the access.
unsafe impl Send for Mapping {}
// SAFETY: as above.
unsafe impl Sync for Mapping {}

impl Mapping {
    /// Addresses with nothing behind them: an access faults.
    pub fn reserve(len: usize) -> Result<Mapping, Error> {
        Self::new(len, libc::PROT_NONE, libc::MAP_NORESERVE)
    }

    /// Zeroes, committed as they are touched.
    pub fn zeroed(len: usize) -> Result<Mapping, Error> {
        Self::new(len, libc::PROT_READ | libc::PROT_WRITE, 0)
    }

    fn new(len: usize, prot: c_int, flags: c_int) -> Result<Mapping, Error> {
        // SAFETY: a new mapping at an address the kernel picks; the result is checked.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | flags, -1, 0) };
        if ptr == libc::MAP_FAILED {
            return Err(Error::Os("mapping memory for translated code", io::Error::last_os_error()));
        }
        Ok(Mapping { ptr: ptr.cast(), len })
    }

    /// Maps `len` bytes of `file` from `offset` over this mapping, from `at` on.
    pub fn place(&mut self, at: usize, file: &OwnedFd, offset: usize, len: usize, prot: c_int) -> Result<(), io::Error> {
        assert!(at.is_multiple_of(PAGE) && len <= self.len && at <= self.len - len, "outside the mapping");
        // SAFETY: MAP_FIXED replaces only pages of this mapping, which `&mut self` says nobody uses.
        let ptr = unsafe {
            libc::mmap(self.ptr.add(at).cast(), len, prot, libc::MAP_SHARED | libc::MAP_FIXED, file.as_raw_fd(), offset as libc::off_t)
        };
        if ptr == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Makes `len` bytes from `at` on inaccessible.
    pub fn guard(&mut self, at: usize, len: usize) -> Result<(), Error> {
        assert!(at.is_multiple_of(PAGE) && len <= self.len && at <= self.len - len, "outside the mapping");
        // SAFETY: pages of this mapping, which `&mut self` says nobody uses.
        if unsafe { libc::mprotect(self.ptr.add(at).cast(), len, libc::PROT_NONE) } != 0 {
            return Err(Error::Os("protecting a guard page", io::Error::last_os_error()));
        }
        Ok(())
    }

    /// Leaves it out of a `fork`ed child's memory: the child would share or copy a running vCPU's. An old kernel that
    /// refuses changes nothing for this process.
    pub fn not_for_children(&self) {
        // SAFETY: advice on this mapping, which changes nothing here.
        unsafe { libc::madvise(self.ptr.cast(), self.len, libc::MADV_DONTFORK) };
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn ptr(&self) -> *mut u8 {
        self.ptr
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this mapping, which nothing uses any more: its users borrow or own it.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// A file in memory of `len` bytes.
pub(crate) fn memfd(name: &CStr, flags: c_uint, len: usize) -> Result<OwnedFd, io::Error> {
    // SAFETY: the name is NUL-terminated; the result is checked.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), flags | libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor this call just made, owned by nobody else.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: a system call on a descriptor that is open.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// Whether programs may use `wrgsbase`: bit 1 of AT_HWCAP2, HWCAP2_FSGSBASE (Linux's
/// Documentation/arch/x86/elf_hwcaps.rst).
pub(crate) fn has_fsgsbase() -> bool {
    // SAFETY: reads this process's auxiliary vector.
    unsafe { libc::getauxval(libc::AT_HWCAP2) & 2 != 0 }
}

/// Whether the CPU says which registers are in their initial state (XGETBV with ECX = 1), and XRSTOR may put them there (CPUID leaf 1,
/// ECX bit 27, and leaf 0Dh, subleaf 1, EAX bit 2: SDM volume 1, 13.2).
pub(crate) fn tracks_x87() -> bool {
    use std::arch::x86_64::{__cpuid, __cpuid_count};
    __cpuid(1).ecx & 1 << 27 != 0 && __cpuid(0).eax >= 0xd && __cpuid_count(0xd, 1).eax & 1 << 2 != 0
}

pub(crate) fn tracks_x87_cached() -> bool {
    static IT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IT.get_or_init(tracks_x87)
}

/// Whether this CPU has an extension that not every x86-64 CPU has. Generated code and the vector stubs use the guest's own
/// SSE, SHA, AES and other instructions, so the host needs whatever the guest is offered of these.
pub(crate) fn has(feature: Feature) -> bool {
    use std::arch::is_x86_feature_detected as detected;
    match feature {
        Feature::SSE3 => detected!("sse3"),
        Feature::SSSE3 => detected!("ssse3"),
        Feature::SSE4_1 => detected!("sse4.1"),
        Feature::SSE4_2 => detected!("sse4.2"),
        Feature::POPCNT => detected!("popcnt"),
        Feature::CMPXCHG16B => detected!("cmpxchg16b"),
        Feature::AES => detected!("aes"),
        Feature::SHA => detected!("sha"),
        _ => true,
    }
}

/// An error if a host with the extensions that `has` says can't run what a guest is offered.
pub(crate) fn can_run(offered: &Model, has: impl Fn(Feature) -> bool) -> Result<(), Error> {
    use Feature as F;
    let asked = [F::SSE3, F::SSSE3, F::SSE4_1, F::SSE4_2, F::POPCNT, F::CMPXCHG16B, F::AES, F::SHA];
    match asked.into_iter().find(|&f| offered.has(f) && !has(f)) {
        Some(f) => Err(Error::Unavailable(format!("simee's own x86-64 CPU offers the guest {f:?}, which this host's CPU lacks"))),
        None => Ok(()),
    }
}

/// `membarrier(2)` with one of its commands.
pub(crate) fn membarrier(command: c_int) -> bool {
    // SAFETY: a system call that takes three integers and no memory.
    unsafe { libc::syscall(libc::SYS_membarrier, command as libc::c_long, 0 as libc::c_long, 0 as libc::c_long) == 0 }
}
