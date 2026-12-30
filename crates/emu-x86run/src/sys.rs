//! Mappings and the few system calls the crate makes.

use std::arch::asm;
use std::arch::x86_64::{__cpuid, __cpuid_count};
use std::ffi::{CStr, c_int, c_uint};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::OnceLock;

use emu_x86dec::{Feature, Model};

use crate::Error;

pub(crate) const PAGE: usize = 4096;
/// What one entry of a page directory maps.
pub(crate) const LARGE_PAGE: usize = 2 << 20;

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

    /// [`Mapping::reserve`] at a multiple of [`LARGE_PAGE`], so that a file placed at its start can have large pages.
    pub fn reserve_for_large_pages(len: usize) -> Result<Mapping, Error> {
        let mut all = std::mem::ManuallyDrop::new(Self::reserve(len + LARGE_PAGE)?);
        let before = all.ptr.addr().next_multiple_of(LARGE_PAGE) - all.ptr.addr();
        let ptr = all.ptr.wrapping_add(before);
        // SAFETY: whole pages of the mapping above, at both ends of what is kept. Nothing uses them, and nobody else unmaps them.
        unsafe {
            if before > 0 {
                libc::munmap(all.ptr.cast(), before);
            }
            libc::munmap(ptr.wrapping_add(len).cast(), LARGE_PAGE - before);
        }
        (all.ptr, all.len) = (ptr, len);
        Ok(std::mem::ManuallyDrop::into_inner(all))
    }

    /// Has the kernel put memory behind the page at `at`, if there is none, and changes nothing that is there (Linux 5.14). False when it
    /// doesn't.
    pub fn populate(&self, at: usize) -> bool {
        assert!(at.is_multiple_of(PAGE) && PAGE <= self.len && at <= self.len - PAGE, "outside the mapping");
        // SAFETY: a page of this mapping, whose content stays what it is.
        unsafe { libc::madvise(self.ptr.add(at).cast(), PAGE, libc::MADV_POPULATE_WRITE) == 0 }
    }

    /// Has the kernel put the large page at `at` in one piece, whatever its settings for large pages say (Linux 6.1). It keeps what
    /// is there, and an access meanwhile waits. False when it doesn't, and then the pages stay as they are.
    pub fn collapse(&self, at: usize) -> bool {
        assert!(at.is_multiple_of(LARGE_PAGE) && LARGE_PAGE <= self.len && at <= self.len - LARGE_PAGE, "outside the mapping");
        // SAFETY: advice on pages of this mapping, which changes neither what is there nor who may use it.
        unsafe { libc::madvise(self.ptr.add(at).cast(), LARGE_PAGE, libc::MADV_COLLAPSE) == 0 }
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
    __cpuid(1).ecx & 1 << 27 != 0 && __cpuid(0).eax >= 0xd && __cpuid_count(0xd, 1).eax & 1 << 2 != 0
}

/// Whether this CPU has an extension that not every x86-64 CPU has. Generated code and the vector stubs use the guest's own
/// SSE, SHA, AES and other instructions, and the interpreter the host's random numbers, so the host needs whatever the guest is
/// offered of these.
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
        Feature::PCLMULQDQ => detected!("pclmulqdq"),
        Feature::RDRAND => detected!("rdrand"),
        Feature::RDSEED => detected!("rdseed"),
        _ => true,
    }
}

/// An error that names all it lacks if a host with the extensions that `has` says can't run what a guest is offered.
pub(crate) fn can_run(offered: &Model, has: impl Fn(Feature) -> bool) -> Result<(), Error> {
    use Feature as F;
    let asked = [F::SSE3, F::SSSE3, F::SSE4_1, F::SSE4_2, F::POPCNT, F::CMPXCHG16B, F::AES, F::SHA, F::PCLMULQDQ, F::RDRAND, F::RDSEED];
    let lacks: Vec<String> = asked.into_iter().filter(|&f| offered.has(f) && !has(f)).map(|f| format!("{f:?}")).collect();
    if lacks.is_empty() { Ok(()) } else { Err(Error::Lacks(lacks.join(", "))) }
}

/// Where a thread's `struct rseq` is, from its thread pointer. `None` if the C library registers none: it isn't glibc 2.35 or later,
/// or was told not to by `glibc.pthread.rseq`.
fn rseq_offset() -> Option<isize> {
    static OFFSET: OnceLock<Option<isize>> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        // SAFETY: looks two names up. Nothing is called.
        let [offset, size] = [c"__rseq_offset", c"__rseq_size"].map(|name| unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) });
        if offset.is_null() || size.is_null() {
            return None;
        }
        // SAFETY: a `const ptrdiff_t` and a `const unsigned int` of the C library's (its manual, "Restartable Sequences"), set before `main`.
        let (offset, size) = unsafe { (offset.cast::<isize>().read(), size.cast::<c_uint>().read()) };
        (size != 0).then_some(offset)
    })
}

/// The CPU this thread runs on. It may be on another by the time the caller looks at the answer. `None` where that takes a system call,
/// which `sched_getcpu` may make: a thread can come back from one on another CPU without having serialized there.
pub(crate) fn cpu_number() -> Option<u32> {
    let offset = rseq_offset()?;
    let cpu: i32;
    // SAFETY: loads `cpu_id`, the second word of this thread's `struct rseq` (rseq(2)), which is there as long as the thread. `fs:[0]` is the
    // thread pointer itself (x86-64's ABI for thread-local storage), and `__rseq_offset` counts from that, in every thread when `__rseq_size`
    // isn't 0. The kernel writes the word before the thread goes on after a move.
    unsafe {
        asm!("mov {t}, fs:[0]", "mov {cpu:e}, [{t} + {offset} + 4]", t = out(reg) _, offset = in(reg) offset, cpu = lateout(reg) cpu, options(nostack, readonly, preserves_flags))
    };
    // Negative: not registered for this thread.
    u32::try_from(cpu).ok()
}

/// Whether the CPU has SERIALIZE: CPUID.(EAX=7,ECX=0):EDX bit 14 (SDM volume 2A, table 3-17).
fn has_serialize() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| __cpuid(0).eax >= 7 && __cpuid_count(7, 0).edx & 1 << 14 != 0)
}

/// Executes a serializing instruction (SDM volume 3A, 11.3; APM volume 2, 7.6.4). Not CPUID, for which a CPU that is itself a guest's
/// goes to its hypervisor.
pub(crate) fn serialize() {
    if has_serialize() {
        // SAFETY: SERIALIZE, which the CPU has. It changes nothing.
        unsafe { asm!(".byte 0x0f, 0x01, 0xe8", options(preserves_flags)) };
        return;
    }
    // SAFETY: returns to the next instruction, with the stack pointer, the flags and the segments it has now. The frame goes on
    // the stack, which this may use: there is no `nostack`. IRETQ faults when NT is set, and nothing here sets the host's: the guest's is only
    // in its state. And with a shadow stack, which has no such frame: this crate can't run with one anyway, as `call` and `ret` of translated
    // code don't pair.
    unsafe {
        asm!(
            "mov {sp}, rsp", "mov {t:e}, ss", "push {t}", "push {sp}", "pushfq", "mov {t:e}, cs", "push {t}",
            "lea {t}, [rip + 2f]", "push {t}", "iretq", "2:",
            sp = out(reg) _, t = out(reg) _
        );
    }
}

/// `membarrier(2)` with one of its commands.
pub(crate) fn membarrier(command: c_int) -> bool {
    // SAFETY: a system call that takes three integers and no memory.
    unsafe { libc::syscall(libc::SYS_membarrier, command as libc::c_long, 0 as libc::c_long, 0 as libc::c_long) == 0 }
}
