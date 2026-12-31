//! Guest RAM addressed by guest physical address: an anonymous host mapping, or a shared one of
//! a memory fd somebody else has too, such as a GPU blob's ([`GuestRam::map_shared`]).
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};

use crate::{Error, Result};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("guest memory access out of range: {len} bytes at {addr:#x}")]
pub struct MemError {
    pub addr: u64,
    pub len: u64,
}

/// Most iovecs one `preadv`/`pwritev` takes (macOS and Linux both define `IOV_MAX` as 1024).
#[cfg(unix)]
const IOV_MAX: usize = 1024;

/// A host address range backing guest-visible memory, handed to native libraries (the GPU
/// renderer) that read and write guest buffers directly. Constructed only from live mappings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostRange {
    pub(crate) ptr: *mut u8,
    pub(crate) len: usize,
}

// SAFETY: plain address + length; whoever dereferences it upholds the mapping's lifetime.
unsafe impl Send for HostRange {}
// SAFETY: as above.
unsafe impl Sync for HostRange {}

impl HostRange {
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Wraps memory returned by a native library (e.g. a renderer's mapped blob).
    ///
    /// # Safety
    /// `ptr..ptr+len` must stay a valid mapping for as long as the range is used.
    pub unsafe fn from_raw(ptr: *mut u8, len: usize) -> HostRange {
        HostRange { ptr, len }
    }
}

/// The owner of host memory that is mapped as long as it lives: what a [`HostRange`] alone can't say.
///
/// # Safety
/// `range` answers the same range each time, and all of it stays mapped, readable and writable, until the value is dropped.
pub unsafe trait HostMemory: Send + Sync {
    fn range(&self) -> HostRange;
}

/// A part of some guest RAM, which it keeps.
pub struct RamRange {
    range: HostRange,
    _ram: std::sync::Arc<GuestRam>,
}

impl RamRange {
    /// The `len` bytes at guest address `addr`, or `None` when they aren't all RAM.
    pub fn new(ram: std::sync::Arc<GuestRam>, addr: u64, len: usize) -> Option<RamRange> {
        Some(RamRange { range: ram.host_range(addr, len)?, _ram: ram })
    }
}

// SAFETY: `GuestRam` maps its bytes until it is dropped, which `_ram` prevents, and `discard` leaves them mapped.
unsafe impl HostMemory for RamRange {
    fn range(&self) -> HostRange {
        self.range
    }
}

/// [`HostMemory`] as a guest reaches it: copies in and out by offset, for a CPU that emu runs
/// itself. Like [`GuestRam`], it hands out no references, and an access of 2, 4 or 8 bytes at an
/// aligned address is one atomic access.
pub struct HostView {
    range: HostRange,
    _owner: std::sync::Arc<dyn HostMemory>,
}

impl HostView {
    pub fn new(owner: std::sync::Arc<dyn HostMemory>) -> HostView {
        HostView { range: owner.range(), _owner: owner }
    }

    pub fn len(&self) -> usize {
        self.range.len
    }

    pub fn is_empty(&self) -> bool {
        self.range.len == 0
    }

    /// The `len` bytes at `offset`, or `None` when they aren't all of it.
    fn at(&self, offset: u64, len: usize) -> Option<*mut u8> {
        let end = offset.checked_add(len as u64)?;
        // SAFETY: `offset + len` is within the owner's range (checked), which stays mapped while
        // `_owner` is held.
        (end <= self.range.len as u64).then(|| unsafe { self.range.ptr.add(offset as usize) })
    }

    pub fn read(&self, offset: u64, into: &mut [u8]) -> bool {
        let Some(p) = self.at(offset, into.len()) else { return false };
        macro_rules! load {
            ($atomic:ty) => {{
                // SAFETY: in the range and aligned (checked); the other accesses are the
                // renderer's, the GPU's or these.
                let value = unsafe { &*p.cast::<$atomic>() }.load(Ordering::Relaxed);
                into.copy_from_slice(&value.to_ne_bytes());
            }};
        }
        match into.len() {
            2 if p.cast::<AtomicU16>().is_aligned() => load!(AtomicU16),
            4 if p.cast::<AtomicU32>().is_aligned() => load!(AtomicU32),
            8 if p.cast::<AtomicU64>().is_aligned() => load!(AtomicU64),
            // SAFETY: in the range (checked), and `into` is a host allocation of its own.
            n => unsafe { std::ptr::copy_nonoverlapping(p, into.as_mut_ptr(), n) },
        }
        true
    }

    pub fn write(&self, offset: u64, from: &[u8]) -> bool {
        let Some(p) = self.at(offset, from.len()) else { return false };
        macro_rules! store {
            ($atomic:ty, $int:ty, $bytes:expr) => {{
                // SAFETY: as in `read`.
                unsafe { &*p.cast::<$atomic>() }.store(<$int>::from_ne_bytes($bytes), Ordering::Relaxed)
            }};
        }
        match *from {
            [a, b] if p.cast::<AtomicU16>().is_aligned() => store!(AtomicU16, u16, [a, b]),
            [a, b, c, d] if p.cast::<AtomicU32>().is_aligned() => store!(AtomicU32, u32, [a, b, c, d]),
            [a, b, c, d, e, f, g, h] if p.cast::<AtomicU64>().is_aligned() => store!(AtomicU64, u64, [a, b, c, d, e, f, g, h]),
            // SAFETY: as in `read`, with the direction reversed.
            _ => unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), p, from.len()) },
        }
        true
    }

    /// [`GuestRam::compare_exchange`] by offset.
    pub fn compare_exchange(&self, offset: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        use std::sync::atomic::AtomicU8;
        const O: Ordering = Ordering::SeqCst;
        let p = self.at(offset, usize::from(size))?;
        macro_rules! exchange {
            ($atomic:ty, $int:ty) => {{
                let p = p.cast::<$atomic>();
                if !p.is_aligned() {
                    return None;
                }
                // SAFETY: as in `read`.
                unsafe { &*p }.compare_exchange((current as $int).to_le(), (new as $int).to_le(), O, O).is_ok()
            }};
        }
        Some(match size {
            1 => exchange!(AtomicU8, u8),
            2 => exchange!(AtomicU16, u16),
            4 => exchange!(AtomicU32, u32),
            8 => exchange!(AtomicU64, u64),
            // SAFETY: 16 bytes of the range (checked), aligned (checked).
            16 if p.cast::<u128>().is_aligned() => unsafe { exchange_16(p, current, new) },
            _ => return None,
        })
    }
}

/// Stores `new` at `p` if its 16 bytes hold `current`, as one step against every other access
/// to them, and says whether it did.
///
/// # Safety
/// `p` is 16-byte aligned, and its 16 bytes are mapped, readable and writable.
#[cfg(target_arch = "aarch64")]
unsafe fn exchange_16(p: *mut u8, current: u128, new: u128) -> bool {
    let failed: u32;
    // SAFETY: the caller's `p`. The exclusive pair and the store-release to the same address are
    // the architecture's 16-byte atomic, with no instruction between them that touches memory.
    unsafe {
        std::arch::asm!(
            "2:",
            "ldaxp {low}, {high}, [{p}]",
            "cmp {low}, {was_low}",
            "ccmp {high}, {was_high}, #0, eq",
            "b.ne 3f",
            "stlxp {failed:w}, {new_low}, {new_high}, [{p}]",
            "cbnz {failed:w}, 2b",
            "b 4f",
            "3:",
            "clrex",
            "mov {failed:w}, #1",
            "4:",
            p = in(reg) p,
            was_low = in(reg) current as u64,
            was_high = in(reg) (current >> 64) as u64,
            new_low = in(reg) new as u64,
            new_high = in(reg) (new >> 64) as u64,
            low = out(reg) _,
            high = out(reg) _,
            failed = out(reg) failed,
            options(nostack),
        );
    }
    failed == 0
}

/// As on arm64.
///
/// # Safety
/// As on arm64.
#[cfg(target_arch = "x86_64")]
unsafe fn exchange_16(p: *mut u8, current: u128, new: u128) -> bool {
    if std::arch::is_x86_feature_detected!("cmpxchg16b") {
        let same: u8;
        // Not the `cmpxchg16b` intrinsic: built unoptimized it is a call to `libatomic`.
        // SAFETY: the caller's `p`, and the CPU has the instruction. `rbx`, which the compiler
        // keeps for itself, holds the new low half for the one instruction and is put back.
        unsafe {
            std::arch::asm!(
                "xchg {low}, rbx",
                "lock cmpxchg16b [{p}]",
                "sete {same}",
                "mov rbx, {low}",
                p = in(reg) p,
                low = inout(reg) new as u64 => _,
                in("rcx") (new >> 64) as u64,
                inout("rax") current as u64 => _,
                inout("rdx") (current >> 64) as u64 => _,
                same = out(reg_byte) same,
                options(nostack),
            );
        }
        return same != 0;
    }
    // SAFETY: the caller's.
    unsafe { exchange_16_locked(p, current, new) }
}

/// Where there is no such instruction: one step only against other calls of this.
///
/// # Safety
/// As [`exchange_16`].
#[cfg(not(target_arch = "aarch64"))]
unsafe fn exchange_16_locked(p: *mut u8, current: u128, new: u128) -> bool {
    static HELD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = HELD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut now = [0; 16];
    // SAFETY: the caller's `p`; `now` is a local of 16 bytes.
    unsafe { std::ptr::copy_nonoverlapping(p, now.as_mut_ptr(), 16) };
    let same = u128::from_le_bytes(now) == current;
    if same {
        // SAFETY: as above, the other way.
        unsafe { std::ptr::copy_nonoverlapping(new.to_le_bytes().as_ptr(), p, 16) };
    }
    same
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
use exchange_16_locked as exchange_16;

/// A contiguous block of guest RAM.
///
/// The guest reads and writes this memory while device threads do the same through the
/// accessors here, exactly like DMA on real hardware. Accessors copy bytes in and out and never
/// hand out references into the mapping, so a racing guest can only produce stale or torn
/// *values* — which virtio devices must already tolerate — never undefined behavior in safe
/// callers. The integer accessors ([`GuestRam::read_u16`] and friends) are never torn at an
/// aligned address: each is one atomic access there.
///
/// Nothing can access the 4 GiB of the process's address space after the last byte: a native library
/// that was given a pointer into the RAM and copies past its end faults there, and reaches none of
/// this process's own memory. A copy from any byte of the RAM whose length fits 32 bits ends in the
/// RAM, in its hole or there. It is no part of the RAM ([`GuestRam::len`], [`GuestRam::end`] and
/// [`GuestRam::regions`] don't count it) and takes no memory.
pub struct GuestRam {
    ptr: *mut u8,
    len: u64,
    base: u64,
    /// The `hv_vm_map` permission flags this RAM is mapped into the VM with, or 0 when it
    /// isn't: [`GuestRam::discard`] has to replace the guest's view of the pages too.
    #[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
    hv_flags: AtomicU64,
    /// The pages the VM maps this RAM in ([`GuestRam::granule`]).
    granule: AtomicU64,
    /// Held while part of the guest's view is taken away and replaced; in it, what couldn't be put
    /// back and the guest no longer reaches ([`GuestRam::guest_reaches`]).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    holes: std::sync::Mutex<Vec<Range<u64>>>,
    /// A shared mapping of a memory fd ([`GuestRam::map_shared`]): pages are
    /// freed in the file, not replaced in this mapping.
    shared: bool,
    /// Mapped with nothing reserved for it ([`GuestRam::sparse`]), as pages that replace some of it
    /// have to be: on Linux the kernel keeps neighbors that differ in that as separate mappings, so
    /// each discarded run would split the area for good.
    sparse: bool,
    /// Bytes from the base that are not RAM ([`GuestRam::split`]): no host memory is behind them and
    /// every access that touches one is refused.
    hole: Range<u64>,
    /// Told of every write by the host ([`GuestRam::on_write`]).
    listener: OnceLock<WriteListener>,
}

/// Called with the guest address and the length of what the host wrote ([`GuestRam::on_write`]).
pub type WriteListener = Box<dyn Fn(u64, u64) + Send + Sync>;

/// Address space nobody can access after the last byte ([`GuestRam`]): as much as a 32-bit length spans.
const GUARD: u64 = 4 << 30;

/// No byte of the RAM is in this range, and no access touches it.
const NO_HOLE: Range<u64> = u64::MAX..u64::MAX;

/// The larger page of an x86-64 or 4 KiB arm64 host.
#[cfg(unix)]
const LARGE_PAGE: u64 = 2 << 20;

/// [`GuestRam::discard`] works in host pages; 16 KiB is the host page size on Apple silicon and a
/// multiple of it elsewhere, and the alignment [`GuestRam::new`] requires.
pub const DISCARD_GRANULE: u64 = 0x4000;

// SAFETY: the mapping is plain bytes with no interior references; all access goes through
// copying accessors or, for aligned integers, atomic ones (see the type docs).
unsafe impl Send for GuestRam {}
// SAFETY: as above.
unsafe impl Sync for GuestRam {}

impl GuestRam {
    /// Allocates `len` bytes of zeroed RAM that will appear at guest physical address `base`.
    /// Pages are committed lazily by the host as the guest touches them.
    pub fn new(base: u64, len: u64) -> Result<GuestRam> {
        Self::alloc(base, len, false)
    }

    /// [`GuestRam::new`] for an area far larger than the guest will ever touch: Linux refuses one
    /// private mapping larger than the host's RAM and swap unless it is asked not to reserve for it
    /// (`vm.overcommit_memory=2` refuses it even so).
    pub fn sparse(base: u64, len: u64) -> Result<GuestRam> {
        Self::alloc(base, len, true)
    }

    /// RAM in two pieces around the hole a board leaves for its devices: `low` bytes at `base` and
    /// `high` bytes at `high_base`. One `GuestRam` for both, so a device reaches a buffer in
    /// either; the hole has no memory, and an access that touches it is refused like one past the
    /// end. [`GuestRam::len`] and [`GuestRam::end`] span it, [`GuestRam::regions`] doesn't.
    pub fn split(base: u64, low: u64, high_base: u64, high: u64) -> Result<GuestRam> {
        const { assert!(emu_rammap::GRANULE == DISCARD_GRANULE) };
        let emu_rammap::Ram { len, hole_start, hole_end, .. } = emu_rammap::split(base, low, high_base, high)
            .ok_or(Error::Invalid("split guest RAM needs two non-empty pieces in order, all multiples of 16 KiB"))?;
        let ram = Self::reserve(base, len, hole_start..hole_end)?;
        ram.commit()?;
        Ok(ram)
    }

    fn alloc(base: u64, len: u64, sparse: bool) -> Result<GuestRam> {
        if len == 0 || !len.is_multiple_of(0x4000) || !base.is_multiple_of(0x4000) {
            return Err(Error::Invalid("guest RAM base and size must be non-zero multiples of 16 KiB"));
        }
        let mut ram = Self::reserve(base, len, NO_HOLE)?;
        ram.sparse = sparse;
        ram.commit()?;
        Ok(ram)
    }

    /// Address space for `len` bytes and the guard after them, with no memory yet. Dropping it frees all
    /// of it.
    fn reserve(base: u64, len: u64, hole: Range<u64>) -> Result<GuestRam> {
        let total = len.checked_add(GUARD).and_then(|n| usize::try_from(n).ok());
        let total = total.ok_or(Error::Invalid("guest RAM doesn't fit the address space"))?;
        Ok(GuestRam {
            ptr: sys::reserve(total).ok_or(Error::Mmap(total))?,
            len,
            base,
            hv_flags: AtomicU64::new(0),
            granule: AtomicU64::new(0x1000),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            holes: Default::default(),
            shared: false,
            sparse: false,
            hole,
            listener: OnceLock::new(),
        })
    }

    /// [`GuestRam::reserve`] at a host address as far into a [`LARGE_PAGE`] as `base`, which a host needs to
    /// put one behind both.
    #[cfg(unix)]
    fn reserve_in_step(base: u64, len: u64) -> Result<GuestRam> {
        let mut ram = Self::reserve(base, len.checked_add(LARGE_PAGE).ok_or(Error::Mmap(usize::MAX))?, NO_HOLE)?;
        let before = (base % LARGE_PAGE + LARGE_PAGE - ram.ptr as u64 % LARGE_PAGE) % LARGE_PAGE;
        let (before, after) = (before as usize, (LARGE_PAGE - before) as usize);
        let start = ram.ptr;
        // SAFETY: `before + after` is what was reserved beyond `len` and its guard, so both ends are inside the
        // reservation, and nothing uses it yet. `ram` is left with exactly what stays.
        unsafe {
            ram.ptr = start.add(before);
            ram.len = len;
            if before > 0 {
                sys::free(start, before);
            }
            sys::free(ram.ptr.add((len + GUARD) as usize), after);
        }
        Ok(ram)
    }

    /// Puts zeroed memory in all of a [`GuestRam::reserve`]d one but its hole.
    fn commit(&self) -> Result<()> {
        for (gpa, n) in self.regions() {
            // SAFETY: a piece is inside the reservation `self` owns, and nothing uses it yet.
            if !unsafe { sys::commit(self.ptr.add((gpa - self.base) as usize), n as usize, self.sparse) } {
                return Err(Error::Mmap(n as usize));
            }
        }
        Ok(())
    }

    /// Maps `len` bytes of `fd` from `offset` as guest RAM at `base`, shared: memory that somebody
    /// else has too, such as a blob the renderer made, so that both see what either writes. The mapping
    /// stays valid after `fd` is closed.
    #[cfg(unix)]
    pub fn map_shared(base: u64, len: u64, fd: std::os::fd::BorrowedFd<'_>, offset: u64) -> Result<GuestRam> {
        use std::os::fd::AsRawFd;
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        if len == 0 || !len.is_multiple_of(page) || !offset.is_multiple_of(page) {
            return Err(Error::Invalid("shared guest RAM must be a non-zero whole number of pages at a page offset"));
        }
        let off = libc::off_t::try_from(offset).map_err(|_| Error::Invalid("shared guest RAM offset out of range"))?;
        let mut ram = if len >= LARGE_PAGE && base.is_multiple_of(page) {
            Self::reserve_in_step(base, len)
        } else {
            Self::reserve(base, len, NO_HOLE)
        }?;
        // SAFETY: MAP_FIXED over the first `len` bytes of the reservation just made, which nothing else
        // uses; the result is checked. The descriptor is borrowed only for the call.
        let ptr = unsafe {
            libc::mmap(
                ram.ptr.cast(),
                len as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                fd.as_raw_fd(),
                off,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(Error::Mmap(len as usize));
        }
        ram.shared = true;
        Ok(ram)
    }

    /// Puts 2 MiB pages behind a [`GuestRam::map_shared`] mapping, as far as it has whole ones: how many bytes. All of its
    /// memory is there afterwards. None where the kernel can't (before Linux 6.1, or memory of another kind than a memfd's);
    /// the mapping works as before then.
    #[cfg(target_os = "linux")]
    pub fn use_large_pages(&self) -> u64 {
        let whole = self.len / LARGE_PAGE * LARGE_PAGE;
        if !self.shared || whole == 0 || !self.base.is_multiple_of(LARGE_PAGE) {
            return 0;
        }
        // SAFETY: our own live mapping; the first brings in its pages, the second moves them together, and
        // neither changes what is in them.
        let done = unsafe {
            libc::madvise(self.ptr.cast(), self.len as usize, libc::MADV_POPULATE_WRITE) == 0
                && libc::madvise(self.ptr.cast(), whole as usize, libc::MADV_COLLAPSE) == 0
        };
        if done { whole } else { 0 }
    }

    /// Applies the host `madvise` hints `advice` selects to the whole mapping (Linux only: other
    /// hosts have no such advice, and shared mappings are left alone). A hint the kernel refuses
    /// (no THP or KSM support built in) comes back as `(name, error)` for the caller to log; it
    /// never fails the guest.
    pub fn advise(&self, advice: RamAdvice) -> Vec<(&'static str, std::io::Error)> {
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut failed = Vec::new();
        #[cfg(target_os = "linux")]
        if !self.shared {
            for (name, flag) in advice.flags() {
                let refused = self.regions().find_map(|(gpa, n)| {
                    // SAFETY: a region is part of our own live anonymous mapping; these hints only
                    // change how the kernel backs and merges its pages, never their contents.
                    let rc = unsafe { libc::madvise(self.ptr.add((gpa - self.base) as usize).cast(), n as usize, flag) };
                    (rc != 0).then(std::io::Error::last_os_error)
                });
                failed.extend(refused.map(|e| (name, e)));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = advice;
        failed
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    /// Bytes from the base to the end, a hole between them ([`GuestRam::split`]) included.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// The pieces that are RAM, as `(guest address, bytes)`: all of it, or the two around the hole.
    pub fn regions(&self) -> impl Iterator<Item = (u64, u64)> + use<> {
        let high = self.hole.end.min(self.len);
        let (base, low, rest) = (self.base, self.hole.start.min(self.len), self.len - high);
        std::iter::once((base, low)).chain((rest > 0).then_some((base + high, rest)))
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Guest physical address one past the end.
    pub fn end(&self) -> u64 {
        self.base + self.len
    }

    /// Whether this is memory that others map and may write ([`GuestRam::map_shared`]). Nothing here learns
    /// of their writes.
    pub fn is_shared(&self) -> bool {
        self.shared
    }

    /// Has `listener` called with the guest address and the length of whatever this process writes
    /// to the RAM from now on: what a CPU translator needs to drop code made from those bytes. The
    /// guest's own writes aren't reported. Set it once, before the devices start; everyone who
    /// shares this `GuestRam` reports to it.
    ///
    /// It is called on the thread that wrote, after the bytes are there and before the device tells
    /// the guest, from several threads at once and with the devices' locks held. So:
    /// - Its first step has to be a cheap test whether the pages hold code. Every used ring entry
    ///   and index comes through here, and nearly none is near code.
    /// - The stores before the call are not ordered with its loads. If somebody marks a page as code
    ///   and then reads it, the listener needs a `SeqCst` fence before it looks at the mark.
    /// - A report may cover more than was written, never less.
    /// - It must not write to this RAM, and should hold only a weak reference to what owns the RAM,
    ///   which otherwise is never freed.
    ///
    /// An error if there is a listener already, or if other processes write the RAM too
    /// ([`GuestRam::is_shared`]), whose writes it would miss.
    pub fn on_write(&self, listener: WriteListener) -> Result<()> {
        if self.shared {
            return Err(Error::Invalid("guest RAM shared with other processes can't report their writes"));
        }
        self.listener.set(listener).map_err(|_| Error::Invalid("guest RAM has a write listener already"))
    }

    /// Whether anyone listens ([`GuestRam::on_write`]): for a writer that must do work to say what it wrote.
    #[inline]
    pub fn reports_writes(&self) -> bool {
        self.listener.get().is_some()
    }

    /// Reports `len` bytes at `addr` as written. The accessors here do it themselves; whoever writes
    /// through a [`GuestRam::host_range`] calls this when the transfer has ended, also when it
    /// failed halfway, and before the guest can learn that it has.
    #[inline]
    pub fn wrote(&self, addr: u64, len: u64) {
        if let Some(listener) = self.listener.get()
            && len > 0
        {
            listener(addr, len);
        }
    }

    /// [`GuestRam::wrote`] for a range [`GuestRam::host_range`] gave. Ignores one that isn't in this RAM.
    pub fn wrote_host(&self, range: HostRange) {
        let off = (range.ptr.addr() as u64).wrapping_sub(self.ptr.addr() as u64);
        if off < self.len {
            self.wrote(self.base + off, range.len as u64);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn host_ptr(&self) -> *mut u8 {
        self.ptr
    }

    /// The smallest page part of this RAM can be replaced in ([`GuestRam::cover`]): the granule of the
    /// VM it is mapped into, 16 KiB before macOS 26, and 4 KiB for RAM in none.
    pub fn granule(&self) -> u64 {
        self.granule.load(Ordering::Acquire)
    }

    /// Records that `Vm::map_ram` mapped this RAM into the guest with `flags`, in pages of `granule`.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn set_hv_mapped(&self, flags: u64, granule: u64) {
        self.granule.store(granule, Ordering::Release);
        self.hv_flags.store(flags, std::sync::atomic::Ordering::Release);
    }

    /// Gives the host pages behind guest `[addr, addr + len)` back to the host, rounded inward to
    /// whole [`DISCARD_GRANULE`]s, and returns how many bytes that covered. Afterwards the range
    /// reads as zeroes from both the host and the guest, and its pages commit again lazily when
    /// either side touches them.
    ///
    /// The host mapping is replaced with fresh anonymous memory (`mmap(MAP_FIXED)`). For RAM the
    /// VM maps, the guest's view is replaced with it: `hv_vm_unmap`, the new mapping, `hv_vm_map`.
    /// Measured on Apple silicon (`tests/discard_probe.rs`), the alternatives don't work:
    /// `madvise(MADV_DONTNEED | MADV_FREE)` neither lowers `phys_footprint` nor zeroes;
    /// `MADV_FREE_REUSABLE` lowers it only for host-touched pages and keeps the old data (no
    /// zero on read, so the guest could see a freed buffer's contents);
    /// `mmap(MAP_FIXED)` alone leaves the guest on the old pages, no longer shared with the host.
    ///
    /// The guest must not use the range while it is discarded (it has freed it): for the
    /// microseconds the range is unmapped from the VM, a vCPU access exits as an access to an
    /// unmapped address. Host threads may keep copying in and out; they see old data or zeroes.
    pub fn discard(&self, addr: u64, len: u64) -> Result<u64> {
        let off = self.offset(addr, len as usize).map_err(|_| Error::Invalid("discard range outside guest RAM"))? as u64;
        let start = off.next_multiple_of(DISCARD_GRANULE);
        let end = (off + len) / DISCARD_GRANULE * DISCARD_GRANULE;
        if end <= start {
            return Ok(0);
        }
        let n = (end - start) as usize;
        let done = self.discard_pages(start, n);
        // Zeroes where there was something else; also after an error, which may have come later.
        self.wrote(self.base + start, n as u64);
        done
    }

    /// [`GuestRam::discard`] of the `n` bytes at `start` in the mapping, whole granules inside it.
    fn discard_pages(&self, start: u64, n: usize) -> Result<u64> {
        // SAFETY: `start + n` is inside the mapping (checked and rounded inward by the caller).
        let host = unsafe { self.ptr.add(start as usize) };
        if self.shared {
            return remove_shared(host, n).map(|()| n as u64);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.hv_flags.load(std::sync::atomic::Ordering::Acquire) != 0 {
            let mut replaced = Ok(());
            self.swap_guest_view(start, n, || {
                replaced = replace_pages(host, n, self.sparse);
                host
            })?;
            return replaced.map(|()| n as u64);
        }
        replace_pages(host, n, self.sparse).map(|()| n as u64)
    }

    /// Replaces the guest's view of the `n` bytes at `start` in the mapping with the host memory
    /// `with` answers, called while the guest has nothing there: Hypervisor.framework refuses to map
    /// over a mapping. A vCPU that touches the range meanwhile exits; [`GuestRam::guest_reaches`]
    /// tells it to try again. When the memory can't be mapped, the guest gets this RAM back.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn swap_guest_view(&self, start: u64, n: usize, with: impl FnOnce() -> *mut u8) -> Result<()> {
        let (ipa, flags) = (self.base + start, self.hv_flags.load(std::sync::atomic::Ordering::Acquire));
        let mut holes = self.holes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: plain FFI call; unmapping only affects the guest's view of the range.
        let rc = unsafe { crate::ffi::hv_vm_unmap(ipa, n) };
        if rc != 0 {
            return Err(Error::Hv { call: "hv_vm_unmap", code: rc });
        }
        // SAFETY: `host..host + n` is live host memory: part of this RAM's own mapping, which outlives
        // the VM mapping as `Vm::map_ram` requires, or what `cover`'s caller answers for.
        let map = |host: *mut u8| unsafe { crate::ffi::hv_vm_map(host.cast(), ipa, n, flags) };
        let host = with();
        let rc = map(host);
        if rc == 0 {
            holes.retain(|h| h.end <= ipa || h.start >= ipa + n as u64);
            return Ok(());
        }
        // A range left unmapped is a hole in guest memory: this RAM goes back there, which is a second
        // try where it is what was refused.
        // SAFETY: `start + n` is inside the mapping (the callers check).
        let own = unsafe { self.ptr.add(start as usize) };
        match map(own) {
            0 if own == host => Ok(()),
            0 => Err(Error::Hv { call: "hv_vm_map", code: rc }),
            code => {
                holes.push(ipa..ipa + n as u64);
                Err(Error::GuestHole { ipa, len: n, code })
            }
        }
    }

    /// Has the guest see `host` in place of this RAM at `addr`, reading and writing it directly, until
    /// [`GuestRam::uncover`]. The host's accessors here keep reaching the RAM itself. A range that is
    /// covered already gets the new memory. `addr` and the address of `host` are at multiples of
    /// [`GuestRam::granule`]. Answers how much of the guest's view it replaced: the length of `host`
    /// up to the next granule, so the guest gets the rest of the last host page too. On an error the
    /// guest sees this RAM there, but for [`Error::GuestHole`].
    ///
    /// The guest keeps the pages, whatever their owner does with them, until [`GuestRam::uncover`]. So
    /// `host` has to be memory whose pages nobody else gets before that: this RAM, or Metal's, which
    /// the framework keeps when the buffer or heap is released. Memory from `malloc` isn't: the process
    /// uses the same pages again (both in `tests/discard_probe.rs`). Only this hypervisor can cover RAM.
    pub fn cover(&self, addr: u64, host: HostRange) -> Result<u64> {
        let granule = self.granule();
        let outside = Error::Invalid("covered range outside guest RAM");
        let Some(len) = (host.len as u64).checked_next_multiple_of(granule).filter(|&n| n > 0) else { return Err(outside) };
        let start = self.offset(addr, len as usize).map_err(|_| outside)? as u64;
        if !addr.is_multiple_of(granule) || !(host.ptr as u64).is_multiple_of(granule) {
            return Err(Error::Invalid("covered range or its memory not at a multiple of the VM's pages"));
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.hv_flags.load(std::sync::atomic::Ordering::Acquire) != 0 {
            return self.swap_guest_view(start, len as usize, || host.ptr).map(|()| len);
        }
        let _ = start;
        Err(Error::Invalid("only RAM that Hypervisor.framework has mapped can be covered"))
    }

    /// Has the guest see this RAM again at `[addr, addr + len)`, which [`GuestRam::cover`] covered.
    pub fn uncover(&self, addr: u64, len: usize) -> Result<u64> {
        let start = self.offset(addr, len).map_err(|_| Error::Invalid("covered range outside guest RAM"))?;
        // SAFETY: `start + len` is inside the mapping (checked above).
        self.cover(addr, HostRange { ptr: unsafe { self.ptr.add(start) }, len })
    }

    /// Whether the guest reaches this RAM, or what covers it, at `addr`, once a replacement under way
    /// there is done. A vCPU that found nothing at `addr` then only has to try again.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn guest_reaches(&self, addr: u64) -> bool {
        self.offset(addr, 1).is_ok()
            && !self.holes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().any(|h| h.contains(&addr))
    }

    /// The host address range behind guest `[addr, addr + len)`, for native code that DMAs
    /// into guest buffers. Valid while this `GuestRam` lives. Whoever writes there reports it
    /// ([`GuestRam::wrote`]).
    pub fn host_range(&self, addr: u64, len: usize) -> Option<HostRange> {
        let off = self.offset(addr, len).ok()?;
        // SAFETY: `off + len` is inside the mapping (checked above).
        Some(HostRange { ptr: unsafe { self.ptr.add(off) }, len })
    }

    /// Where guest `[addr, addr + len)` is in the mapping. Every access goes through here;
    /// `verify/` proves what [`emu_rammap::ram_offset`] accepts is all RAM.
    #[inline]
    fn offset(&self, addr: u64, len: usize) -> std::result::Result<usize, MemError> {
        let ram = emu_rammap::Ram { base: self.base, len: self.len, hole_start: self.hole.start, hole_end: self.hole.end };
        match emu_rammap::ram_offset(ram, addr, len as u64) {
            Some(off) => Ok(off as usize),
            None => Err(MemError { addr, len: len as u64 }),
        }
    }

    /// Copies guest memory at `addr` into `buf`.
    pub fn read(&self, addr: u64, buf: &mut [u8]) -> std::result::Result<(), MemError> {
        let off = self.offset(addr, buf.len())?;
        // SAFETY: `off + buf.len()` is within the mapping (checked above) and `buf` is a
        // distinct host allocation, so the ranges cannot overlap.
        unsafe { std::ptr::copy_nonoverlapping(self.ptr.add(off), buf.as_mut_ptr(), buf.len()) };
        Ok(())
    }

    /// Appends guest `[addr, addr + len)` to `out` without zero-filling it first (device paths
    /// copy whole packets and commands out of the guest this way).
    pub fn read_append(&self, addr: u64, len: usize, out: &mut Vec<u8>) -> std::result::Result<(), MemError> {
        let off = self.offset(addr, len)?;
        out.reserve(len);
        let start = out.len();
        // SAFETY: `off + len` is within the mapping (checked above); `reserve` made room for `len`
        // bytes after `start` in `out`'s own allocation, which cannot overlap guest memory, and
        // every one of them is initialized by the copy before `set_len` exposes them.
        unsafe {
            std::ptr::copy_nonoverlapping(self.ptr.add(off), out.as_mut_ptr().add(start), len);
            out.set_len(start + len);
        }
        Ok(())
    }

    /// Copies `buf` into guest memory at `addr`.
    pub fn write(&self, addr: u64, buf: &[u8]) -> std::result::Result<(), MemError> {
        let off = self.offset(addr, buf.len())?;
        // SAFETY: as in `read`, with the direction reversed.
        unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), self.ptr.add(off), buf.len()) };
        self.wrote(addr, buf.len() as u64);
        Ok(())
    }

    /// Reads `len` bytes from `file` at `offset` straight into guest memory at `addr` (no
    /// intermediate buffer). Short reads at end of file zero-fill the rest.
    pub fn read_from_file(&self, addr: u64, len: usize, file: &std::fs::File, offset: u64) -> std::io::Result<()> {
        let off = self.offset(addr, len).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        let read = self.fill_from_file(off, len, file, offset);
        // All of it, also after an error: how far the read came isn't known.
        self.wrote(addr, len as u64);
        read
    }

    /// [`GuestRam::read_from_file`] to `off` in the mapping, where the caller found `len` bytes.
    fn fill_from_file(&self, off: usize, len: usize, file: &std::fs::File, offset: u64) -> std::io::Result<()> {
        let mut done = 0usize;
        while done < len {
            // SAFETY: the destination range lies inside the mapping (checked by the caller); the read
            // writes at most `len - done` bytes there.
            let n = match unsafe { sys::pread(file, self.ptr.add(off + done), len - done, offset + done as u64) } {
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            if n == 0 {
                // Past end of file: the rest reads as zeroes, like a sparse disk.
                // SAFETY: same range as above.
                unsafe { std::ptr::write_bytes(self.ptr.add(off + done), 0, len - done) };
                break;
            }
            done += n;
        }
        Ok(())
    }

    /// Writes `len` bytes of guest memory at `addr` to `file` at `offset` (no intermediate buffer).
    pub fn write_to_file(&self, addr: u64, len: usize, file: &std::fs::File, offset: u64) -> std::io::Result<()> {
        let off = self.offset(addr, len).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        let mut done = 0usize;
        while done < len {
            // SAFETY: the source range lies inside the mapping (checked above).
            let n = match unsafe { sys::pwrite(file, self.ptr.add(off + done), len - done, offset + done as u64) } {
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            if n == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "pwrite wrote nothing"));
            }
            done += n;
        }
        Ok(())
    }

    /// Reads `file` from `offset` into the guest ranges `segs` (`(addr, len)`, in order) with
    /// as few `preadv` calls as possible: guest-adjacent ranges merge into one iovec and at
    /// most `IOV_MAX` (1024) go in one call. Short reads continue where they stopped; past end of
    /// file the rest reads as zeroes, as in [`GuestRam::read_from_file`]. Every range is
    /// checked before anything is read.
    pub fn read_vectored_from_file(&self, segs: &[(u64, usize)], file: &std::fs::File, offset: u64) -> std::io::Result<()> {
        let read = self.vectored(segs, file, offset, false);
        if self.reports_writes() {
            // All of them, also after an error: how far the read came isn't known. One that isn't RAM wasn't written.
            for &(addr, len) in segs.iter().filter(|&&(addr, len)| self.offset(addr, len).is_ok()) {
                self.wrote(addr, len as u64);
            }
        }
        read
    }

    /// Writes the guest ranges `segs` (`(addr, len)`, in order) to `file` from `offset` with
    /// as few `pwritev` calls as possible (see [`GuestRam::read_vectored_from_file`]).
    pub fn write_vectored_to_file(&self, segs: &[(u64, usize)], file: &std::fs::File, offset: u64) -> std::io::Result<()> {
        self.vectored(segs, file, offset, true)
    }

    /// Windows has no `preadv`: every range is checked first, then each goes through the
    /// positional read or write one after the other.
    #[cfg(windows)]
    fn vectored(&self, segs: &[(u64, usize)], file: &std::fs::File, offset: u64, write: bool) -> std::io::Result<()> {
        let invalid = |e: MemError| std::io::Error::new(std::io::ErrorKind::InvalidInput, e);
        for &(addr, len) in segs {
            self.offset(addr, len).map_err(invalid)?;
        }
        let mut pos = offset;
        for &(addr, len) in segs {
            if write {
                self.write_to_file(addr, len, file, pos)?;
            } else {
                self.read_from_file(addr, len, file, pos)?;
            }
            pos += len as u64;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn vectored(&self, segs: &[(u64, usize)], file: &std::fs::File, offset: u64, write: bool) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let invalid = |e: MemError| std::io::Error::new(std::io::ErrorKind::InvalidInput, e);
        let mut iov: Vec<libc::iovec> = Vec::with_capacity(segs.len().min(IOV_MAX));
        for &(addr, len) in segs {
            let off = self.offset(addr, len).map_err(invalid)?;
            if len == 0 {
                continue;
            }
            // SAFETY: `off + len` is inside the mapping (checked above).
            let base = unsafe { self.ptr.add(off) };
            match iov.last_mut() {
                // SAFETY: `last.iov_base + iov_len` is the end of a range checked to lie inside the mapping.
                Some(last) if unsafe { last.iov_base.cast::<u8>().add(last.iov_len) } == base => last.iov_len += len,
                _ => iov.push(libc::iovec { iov_base: base.cast(), iov_len: len }),
            }
        }
        let fd = file.as_raw_fd();
        let (mut first, mut pos) = (0usize, offset);
        while first < iov.len() {
            let batch = &iov[first..iov.len().min(first + IOV_MAX)];
            // SAFETY: every iovec covers a range inside the mapping (checked above); preadv
            // writes and pwritev reads only within them, and `batch.len() <= IOV_MAX` fits a c_int.
            let n = unsafe {
                if write {
                    libc::pwritev(fd, batch.as_ptr(), batch.len() as libc::c_int, pos as libc::off_t)
                } else {
                    libc::preadv(fd, batch.as_ptr(), batch.len() as libc::c_int, pos as libc::off_t)
                }
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                if write {
                    return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "pwritev wrote nothing"));
                }
                // Past end of file: the rest reads as zeroes, like a sparse disk.
                for v in &iov[first..] {
                    // SAFETY: each iovec lies inside the mapping (checked above).
                    unsafe { std::ptr::write_bytes(v.iov_base.cast::<u8>(), 0, v.iov_len) };
                }
                return Ok(());
            }
            // Skip what was transferred; a partly done iovec continues where it stopped.
            let mut n = n as usize;
            pos += n as u64;
            while n > 0 && first < iov.len() {
                let v = &mut iov[first];
                if n >= v.iov_len {
                    n -= v.iov_len;
                    first += 1;
                } else {
                    // SAFETY: `n < iov_len`, so the advanced base stays inside the same range.
                    v.iov_base = unsafe { v.iov_base.cast::<u8>().add(n) }.cast();
                    v.iov_len -= n;
                    n = 0;
                }
            }
        }
        Ok(())
    }

    /// Fills `len` bytes at `addr` with zeroes.
    pub fn zero(&self, addr: u64, len: usize) -> std::result::Result<(), MemError> {
        let off = self.offset(addr, len)?;
        // SAFETY: range checked above.
        unsafe { std::ptr::write_bytes(self.ptr.add(off), 0, len) };
        self.wrote(addr, len as u64);
        Ok(())
    }

    /// The host address of the atomic `A` at guest `addr`, or `None` when the host address isn't
    /// aligned for `A` (the caller copies bytes instead). Checked against the atomic's alignment,
    /// which can exceed the integer's (`AtomicU64` on 32-bit x86).
    fn aligned<A>(&self, addr: u64) -> std::result::Result<Option<*mut A>, MemError> {
        let off = self.offset(addr, size_of::<A>())?;
        // SAFETY: `off + size_of::<A>()` is within the mapping (checked above).
        let p = unsafe { self.ptr.add(off) }.cast::<A>();
        Ok(p.is_aligned().then_some(p))
    }

    // The integer accessors are single accesses where the address is aligned: virtqueue
    // indices, flags and event words are published by one side while the other polls them, and
    // a byte-wise copy (what `read`/`write` do for a length known only at run time) lets a
    // reader see half of each value: `used.idx` going 0x01ff -> 0x0200 read as 0x0100. Relaxed
    // atomics are single-copy atomic, and they're what the queues' fences order. Unaligned
    // addresses keep the byte copy.

    pub fn read_u16(&self, addr: u64) -> std::result::Result<u16, MemError> {
        if let Some(p) = self.aligned::<AtomicU16>(addr)? {
            // SAFETY: `p` is aligned and in the mapping, which lives as long as `self`; other
            // accesses to it are the guest's or these accessors' (see the type docs).
            return Ok(u16::from_le(unsafe { &*p }.load(Ordering::Relaxed)));
        }
        let mut b = [0; 2];
        self.read(addr, &mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    pub fn read_u32(&self, addr: u64) -> std::result::Result<u32, MemError> {
        if let Some(p) = self.aligned::<AtomicU32>(addr)? {
            // SAFETY: as in `read_u16`.
            return Ok(u32::from_le(unsafe { &*p }.load(Ordering::Relaxed)));
        }
        let mut b = [0; 4];
        self.read(addr, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    pub fn read_u64(&self, addr: u64) -> std::result::Result<u64, MemError> {
        if let Some(p) = self.aligned::<AtomicU64>(addr)? {
            // SAFETY: as in `read_u16`.
            return Ok(u64::from_le(unsafe { &*p }.load(Ordering::Relaxed)));
        }
        let mut b = [0; 8];
        self.read(addr, &mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    pub fn write_u16(&self, addr: u64, v: u16) -> std::result::Result<(), MemError> {
        if let Some(p) = self.aligned::<AtomicU16>(addr)? {
            // SAFETY: as in `read_u16`.
            unsafe { &*p }.store(v.to_le(), Ordering::Relaxed);
            self.wrote(addr, 2);
            return Ok(());
        }
        self.write(addr, &v.to_le_bytes())
    }

    pub fn write_u32(&self, addr: u64, v: u32) -> std::result::Result<(), MemError> {
        if let Some(p) = self.aligned::<AtomicU32>(addr)? {
            // SAFETY: as in `read_u16`.
            unsafe { &*p }.store(v.to_le(), Ordering::Relaxed);
            self.wrote(addr, 4);
            return Ok(());
        }
        self.write(addr, &v.to_le_bytes())
    }

    pub fn write_u64(&self, addr: u64, v: u64) -> std::result::Result<(), MemError> {
        if let Some(p) = self.aligned::<AtomicU64>(addr)? {
            // SAFETY: as in `read_u16`.
            unsafe { &*p }.store(v.to_le(), Ordering::Relaxed);
            self.wrote(addr, 8);
            return Ok(());
        }
        self.write(addr, &v.to_le_bytes())
    }
}

impl GuestRam {
    /// Stores `new` if the `size` bytes (1, 2, 4, 8 or 16) at `addr`, aligned to their size, hold
    /// `current`, and says whether it did: the atomics of a CPU that emu runs itself. 16 bytes are
    /// one step where the host has a compare-and-exchange of that size (arm64, and x86-64 with
    /// `cmpxchg16b`, which every one this runs on has). `None` outside the RAM, misaligned or of
    /// another size.
    pub fn compare_exchange(&self, addr: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        use std::sync::atomic::AtomicU8;
        const O: Ordering = Ordering::SeqCst;
        macro_rules! exchange {
            ($atomic:ty, $int:ty) => {{
                let p = self.aligned::<$atomic>(addr).ok()??;
                // SAFETY: as in `read_u16`.
                unsafe { &*p }.compare_exchange((current as $int).to_le(), (new as $int).to_le(), O, O).is_ok()
            }};
        }
        let stored = match size {
            1 => exchange!(AtomicU8, u8),
            2 => exchange!(AtomicU16, u16),
            4 => exchange!(AtomicU32, u32),
            8 => exchange!(AtomicU64, u64),
            16 if addr.is_multiple_of(16) => {
                let p = self.host_range(addr, 16)?.as_ptr();
                // SAFETY: 16 bytes of the RAM, at a guest address that is a multiple of 16, which
                // the host address is too: the RAM begins at a page in both.
                unsafe { exchange_16(p, current, new) }
            }
            _ => return None,
        };
        if stored {
            self.wrote(addr, u64::from(size));
        }
        Some(stored)
    }

    /// How many bytes of the host pages behind guest `[addr, addr + len)` are resident
    /// (`mincore`), counting whole host pages; `None` when the range is outside the RAM or the
    /// call fails. Tells whether freed memory really went back to the host. Always `None` on
    /// Windows, which has no equivalent this crate reads yet.
    #[cfg(windows)]
    pub fn resident(&self, addr: u64, len: u64) -> Option<u64> {
        let _ = self.offset(addr, len as usize).ok()?;
        None
    }

    /// How many bytes of the host pages behind guest `[addr, addr + len)` are resident
    /// (`mincore`), counting whole host pages; `None` when the range is outside the RAM (or touches
    /// its hole) or the call fails. Tells whether freed memory really went back to the host.
    #[cfg(unix)]
    pub fn resident(&self, addr: u64, len: u64) -> Option<u64> {
        let off = self.offset(addr, len as usize).ok()?;
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = usize::try_from(page).ok().filter(|&p| p > 0)?;
        let start = off / page * page;
        let n = (off + len as usize).next_multiple_of(page).min(self.len as usize) - start;
        let mut vec = vec![0u8; n.div_ceil(page)];
        // SAFETY: `start..start + n` lies inside the mapping (page-aligned start, end clamped to
        // the mapping, whose length is a page multiple) and `vec` holds one byte per page.
        let rc = unsafe { libc::mincore(self.ptr.add(start).cast(), n, vec.as_mut_ptr().cast()) };
        (rc == 0).then(|| vec.iter().filter(|&&v| v & 1 != 0).count() as u64 * page as u64)
    }

    /// How many bytes of guest `[addr, addr + len)` have host memory of their own, counting whole host
    /// pages. [`GuestRam::resident`] also counts a page that was only read: on Linux that is the kernel's
    /// one shared page of zeroes, which costs nothing, and any process that reads this one's memory puts
    /// it there (GitHub's hosted runners have one, #5685). So ask this whether freed memory went back.
    /// Private memory that KSM hasn't merged; the same as `resident` on hosts other than Linux.
    #[cfg(unix)]
    pub fn held(&self, addr: u64, len: u64) -> Option<u64> {
        #[cfg(not(target_os = "linux"))]
        return self.resident(addr, len);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::FileExt;
            let off = self.offset(addr, len as usize).ok()?;
            // SAFETY: sysconf has no preconditions.
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            let page = usize::try_from(page).ok().filter(|&p| p > 0)?;
            let first = (self.ptr.addr() + off) / page;
            let n = (self.ptr.addr() + off + len as usize).div_ceil(page) - first;
            let mut entries = vec![0u8; n * 8];
            std::fs::File::open("/proc/self/pagemap").ok()?.read_exact_at(&mut entries, first as u64 * 8).ok()?;
            let (entries, _) = entries.as_chunks::<8>();
            Some(entries.iter().filter(|e| own_page(u64::from_ne_bytes(**e))).count() as u64 * page as u64)
        }
    }
}

/// Whether a `/proc/<pid>/pagemap` entry is a page only this process maps, in memory (bits 63 and 56)
/// or swapped out (bit 62). The shared page of zeroes has bit 63 alone.
#[cfg(target_os = "linux")]
fn own_page(entry: u64) -> bool {
    entry & (1 << 62) != 0 || entry & (1 << 63) != 0 && entry & (1 << 56) != 0
}

/// Replaces `n` bytes of anonymous memory at `host` with fresh zero-fill-on-demand pages, which
/// releases the old ones. On failure the old pages stay mapped. `sparse`: as the memory was mapped.
#[cfg(windows)]
fn replace_pages(host: *mut u8, n: usize, _sparse: bool) -> Result<()> {
    // SAFETY: `host..host + n` is page aligned and inside the pages `GuestRam::commit` committed.
    if unsafe { crate::win::recommit(host, n) } { Ok(()) } else { Err(Error::Mmap(n)) }
}

#[cfg(unix)]
fn replace_pages(host: *mut u8, n: usize, sparse: bool) -> Result<()> {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED | if sparse { libc::MAP_NORESERVE } else { 0 };
    // SAFETY: `host..host + n` is page aligned and lies inside a private anonymous mapping this
    // module owns; MAP_FIXED replaces exactly that range in place, so no other mapping is touched
    // and the accessors keep pointing at mapped memory.
    let p = unsafe { libc::mmap(host.cast(), n, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0) };
    if p == libc::MAP_FAILED {
        return Err(Error::Mmap(n));
    }
    Ok(())
}

/// Frees the pages behind `n` bytes of a shared file mapping at `host`, in the file itself, so
/// every process mapping it reads zeroes there afterwards (`MADV_REMOVE`, Linux's hole punch
/// through a mapping; elsewhere there's no equivalent and nothing is freed).
fn remove_shared(host: *mut u8, n: usize) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `host..host + n` is page aligned and inside a shared mapping this module owns.
        if unsafe { libc::madvise(host.cast(), n, libc::MADV_REMOVE) } != 0 {
            return Err(Error::Invalid("MADV_REMOVE failed on shared guest RAM"));
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (host, n);
        Err(Error::Invalid("discarding shared guest RAM needs Linux's MADV_REMOVE"))
    }
}

/// The calling process's `phys_footprint` in bytes (Activity Monitor's Memory column, what jetsam
/// limits), for measuring what [`GuestRam::discard`] gives back. Measured caveat
/// (`tests/discard_probe.rs`): a page of VM-mapped RAM that both the host and the guest touched
/// counts twice.
#[cfg(target_os = "macos")]
pub fn phys_footprint() -> Option<u64> {
    // SAFETY: rusage_info_v2 is plain integers, for which all-zeroes is valid.
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: the buffer is a live rusage_info_v2, the size RUSAGE_INFO_V2 writes.
    let rc = unsafe { libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, (&mut info as *mut libc::rusage_info_v2).cast()) };
    (rc == 0).then_some(info.ri_phys_footprint)
}

/// Not read on Windows yet.
#[cfg(windows)]
pub fn phys_footprint() -> Option<u64> {
    None
}

/// Resident set size of the calling process in bytes, from `/proc/self/statm`.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn phys_footprint() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(pages * page.max(0) as u64)
}

/// Which host `madvise` hints guest RAM gets (Linux; `GuestRam::advise`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RamAdvice {
    /// `MADV_HUGEPAGE`: transparent huge pages, for fewer stage-2 faults and TLB misses.
    pub hugepage: bool,
    /// `MADV_MERGEABLE`: KSM merges identical pages across guests (a farm option).
    pub mergeable: bool,
}

impl RamAdvice {
    /// The `(name, madvise value)` pairs to apply.
    #[cfg(target_os = "linux")]
    fn flags(self) -> Vec<(&'static str, libc::c_int)> {
        let mut v = Vec::new();
        if self.hugepage {
            v.push(("MADV_HUGEPAGE", libc::MADV_HUGEPAGE));
        }
        if self.mergeable {
            v.push(("MADV_MERGEABLE", libc::MADV_MERGEABLE));
        }
        v
    }
}

impl Drop for GuestRam {
    fn drop(&mut self) {
        // SAFETY: exactly what `GuestRam::reserve` got, with everything mapped into it since.
        unsafe { sys::free(self.ptr, (self.len + GUARD) as usize) };
    }
}

#[cfg(unix)]
mod sys {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    /// Address space with no memory behind it and no access to it, which doesn't count toward the
    /// host's commit limit.
    pub(super) fn reserve(len: usize) -> Option<*mut u8> {
        let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
        // SAFETY: a new anonymous mapping with no address hint; the result is checked.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_NONE, flags, -1, 0) };
        (ptr != libc::MAP_FAILED).then_some(ptr.cast())
    }

    /// Puts zeroed read-write memory at part of a [`reserve`]d range. `unreserved`: without counting it
    /// toward that limit either.
    ///
    /// # Safety
    /// `ptr..ptr + len` is page aligned, inside one reservation, and not in use.
    pub(super) unsafe fn commit(ptr: *mut u8, len: usize, unreserved: bool) -> bool {
        let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED | if unreserved { libc::MAP_NORESERVE } else { 0 };
        // SAFETY: MAP_FIXED replaces only that part of the caller's own reservation.
        let at = unsafe { libc::mmap(ptr.cast(), len, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0) };
        at != libc::MAP_FAILED
    }

    /// # Safety
    /// `ptr`/`len` are exactly what a mapping call returned, and nothing uses it afterwards.
    pub(super) unsafe fn free(ptr: *mut u8, len: usize) {
        // SAFETY: the caller's contract.
        unsafe { libc::munmap(ptr.cast(), len) };
    }

    /// # Safety
    /// `ptr..ptr + len` is writable memory.
    pub(super) unsafe fn pread(file: &File, ptr: *mut u8, len: usize, offset: u64) -> io::Result<usize> {
        // SAFETY: the caller's contract; the descriptor is owned by `file`, which outlives the call.
        let n = unsafe { libc::pread(file.as_raw_fd(), ptr.cast(), len, offset as libc::off_t) };
        usize::try_from(n).map_err(|_| io::Error::last_os_error())
    }

    /// # Safety
    /// `ptr..ptr + len` is readable memory.
    pub(super) unsafe fn pwrite(file: &File, ptr: *const u8, len: usize, offset: u64) -> io::Result<usize> {
        // SAFETY: the caller's contract; the descriptor is owned by `file`, which outlives the call.
        let n = unsafe { libc::pwrite(file.as_raw_fd(), ptr.cast(), len, offset as libc::off_t) };
        usize::try_from(n).map_err(|_| io::Error::last_os_error())
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::File;
    use std::io;
    use std::os::windows::fs::FileExt;

    pub(super) fn reserve(len: usize) -> Option<*mut u8> {
        crate::win::reserve(len)
    }

    /// # Safety
    /// `ptr..ptr + len` is page aligned, inside one reservation, and not in use.
    pub(super) unsafe fn commit(ptr: *mut u8, len: usize, _unreserved: bool) -> bool {
        // SAFETY: the caller's contract.
        unsafe { crate::win::commit(ptr, len) }
    }

    /// # Safety
    /// `ptr` is exactly what `reserve` returned, and nothing uses it afterwards.
    pub(super) unsafe fn free(ptr: *mut u8, _len: usize) {
        // SAFETY: the caller's contract.
        unsafe { crate::win::release(ptr) };
    }

    /// # Safety
    /// `ptr..ptr + len` is writable memory.
    pub(super) unsafe fn pread(file: &File, ptr: *mut u8, len: usize, offset: u64) -> io::Result<usize> {
        // SAFETY: the caller's contract.
        file.seek_read(unsafe { std::slice::from_raw_parts_mut(ptr, len) }, offset)
    }

    /// # Safety
    /// `ptr..ptr + len` is readable memory.
    pub(super) unsafe fn pwrite(file: &File, ptr: *const u8, len: usize, offset: u64) -> io::Result<usize> {
        // SAFETY: the caller's contract.
        file.seek_write(unsafe { std::slice::from_raw_parts(ptr, len) }, offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by the tests that fill tens of MiB: one of them measures the whole process, and
    /// `cargo test` runs them all in one.
    #[cfg(unix)]
    static FILLS_RAM: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const LOW: u64 = 0x8000;
    const HIGH_BASE: u64 = 0x1_0000_0000;
    const HIGH: u64 = 0x1_0000;

    #[test]
    fn a_compare_exchange_stores_only_over_what_was_expected() {
        let ram = GuestRam::new(0x4000_0000, 0x4000).expect("ram");
        for size in [1u8, 2, 4, 8, 16] {
            let addr = 0x4000_0000 + 32 * u64::from(size);
            assert_eq!(ram.compare_exchange(addr, size, 1, 2), Some(false), "{size}");
            assert_eq!(ram.compare_exchange(addr, size, 0, 7), Some(true), "{size}");
            assert_eq!(ram.compare_exchange(addr, size, 7, 9), Some(true), "{size}");
            let mut b = [0; 16];
            ram.read(addr, &mut b[..usize::from(size)]).expect("in RAM");
            assert_eq!(u128::from_le_bytes(b), 9, "{size}");
        }
        assert_eq!(ram.compare_exchange(0x4000_0001, 2, 0, 1), None, "misaligned");
        assert_eq!(ram.compare_exchange(0x4000_0000, 3, 0, 1), None);
        assert_eq!(ram.compare_exchange(0x1000, 4, 0, 1), None, "outside");
    }

    #[test]
    fn split_ram_is_one_memory_around_a_hole_nothing_reaches() {
        let ram = GuestRam::split(0, LOW, HIGH_BASE, HIGH).expect("split");
        assert_eq!(ram.regions().collect::<Vec<_>>(), [(0, LOW), (HIGH_BASE, HIGH)]);
        assert_eq!((ram.base(), ram.end()), (0, HIGH_BASE + HIGH));
        // Each edge of both pieces.
        for at in [0, LOW - 4, HIGH_BASE, HIGH_BASE + HIGH - 4] {
            ram.write(at, &(at as u32 ^ 0xa5a5_a5a5).to_le_bytes()).expect("write");
            assert_eq!(ram.read_u32(at).expect("read"), at as u32 ^ 0xa5a5_a5a5);
            assert!(ram.host_range(at, 4).is_some());
        }
        // Into the hole, inside it, out of it, across all of it, and past the end.
        let span = (HIGH_BASE - LOW + 8) as usize;
        for (at, len) in [
            (LOW - 3, 4),
            (LOW, 1),
            (LOW, 0x1000),
            (0x8000_0000, 8),
            (HIGH_BASE - 1, 1),
            (HIGH_BASE - 1, 2),
            (LOW - 4, span),
            (HIGH_BASE + HIGH - 3, 4),
        ] {
            assert!(ram.host_range(at, len).is_none(), "{at:#x}+{len:#x}");
            assert!(ram.zero(at, len.min(0x1000)).is_err(), "{at:#x}+{len:#x}");
            assert!(ram.discard(at, len as u64).is_err(), "{at:#x}+{len:#x}");
        }
        assert!(ram.read_u16(LOW - 1).is_err() && ram.write_u32(HIGH_BASE - 2, 0).is_err());
        assert!(ram.advise(RamAdvice::default()).is_empty());
    }

    /// Whether the byte `at` bytes into the mapping can be read, as the kernel says it where a copy would
    /// fault.
    #[cfg(unix)]
    fn readable(ram: &GuestRam, at: u64) -> bool {
        use std::os::fd::AsRawFd;
        let (_rx, tx) = std::io::pipe().expect("pipe");
        // SAFETY: the callers' addresses are inside what `ram` reserved; the kernel reads the byte and
        // answers EFAULT where it can't.
        let n = unsafe { libc::write(tx.as_raw_fd(), ram.ptr.add(at as usize).cast(), 1) };
        assert!(n == 1 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EFAULT));
        n == 1
    }

    /// The end of all kinds of RAM. Everything within a 32-bit length of a byte of it is RAM, hole or guard.
    #[cfg(unix)]
    #[test]
    fn nothing_can_access_what_follows_the_ram() {
        use std::os::fd::AsFd;
        const LEN: u64 = 0x1_0000;
        let path = std::env::temp_dir().join(format!("emu-hvf-guard-{}", std::process::id()));
        let file = std::fs::File::options().read(true).write(true).create(true).truncate(true).open(&path).expect("file");
        std::fs::remove_file(&path).expect("unlink");
        file.set_len(LEN).expect("size");
        let fd = file.as_fd();
        let kinds = [
            ("new", GuestRam::new(LEN, LEN)),
            ("sparse", GuestRam::sparse(LEN, LEN)),
            ("shared", GuestRam::map_shared(LEN, LEN, fd, 0)),
            ("split", GuestRam::split(0, LOW, HIGH_BASE, HIGH)),
        ];
        for (kind, ram) in kinds {
            let ram = ram.expect(kind);
            ram.write(ram.end() - 4, b"last").expect(kind);
            assert!(readable(&ram, ram.len() - 1), "{kind}");
            for at in [0, 1, GUARD / 2, GUARD - 1] {
                assert!(!readable(&ram, ram.len() + at), "{kind}: {at:#x} past the end");
            }
            assert!(ram.host_range(ram.end() - 4, 5).is_none(), "{kind}");
            assert_eq!(ram.regions().map(|(_, n)| n).sum::<u64>(), if kind == "split" { LOW + HIGH } else { ram.len() });
        }
        let split = GuestRam::split(0, LOW, HIGH_BASE, HIGH).expect("split");
        assert!([LOW, HIGH_BASE / 2, HIGH_BASE - 1].iter().all(|&at| !readable(&split, at)), "the hole");
        assert!(GuestRam::new(0, !0x3fff).is_err(), "no room for the guard");
    }

    /// Discarding, which maps pages anew, keeps to the RAM.
    #[cfg(unix)]
    #[test]
    fn the_guard_stays_when_the_last_pages_are_discarded() {
        for ram in [GuestRam::new(0, 0x1_0000), GuestRam::sparse(0, 0x1_0000)] {
            let ram = ram.expect("alloc");
            ram.write(0xfffc, b"gone").expect("write");
            assert_eq!(ram.discard(0x8000, 0x8000).expect("discard"), 0x8000);
            assert!(readable(&ram, 0xffff) && !readable(&ram, 0x1_0000));
        }
    }

    /// The guard isn't counted as memory the process may use (`vm.overcommit_memory`), and the RAM is
    /// counted as it would be without one.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_guard_takes_no_memory_and_none_is_reserved_for_it() {
        let smaps = |at: usize| -> (String, Vec<String>) {
            let all = std::fs::read_to_string("/proc/self/smaps").expect("smaps");
            let mut inside = None;
            for line in all.lines() {
                let hex = |s: &str| usize::from_str_radix(s, 16).ok();
                if let Some((a, b)) = line.split(' ').next().and_then(|r| r.split_once('-'))
                    && let (Some(a), Some(b)) = (hex(a), hex(b))
                {
                    inside = (a..b).contains(&at).then(|| line.split(' ').nth(1).expect("access").to_string());
                } else if let (Some(access), Some(flags)) = (&inside, line.strip_prefix("VmFlags:")) {
                    return (access.clone(), flags.split_whitespace().map(String::from).collect());
                }
            }
            panic!("{at:#x} isn't mapped");
        };
        for (ram, counted) in [(GuestRam::new(0, 64 << 20), true), (GuestRam::sparse(0, 64 << 20), false)] {
            let ram = ram.expect("alloc");
            let has = |flags: &[String], f: &str| flags.iter().any(|x| x == f);
            let (access, flags) = smaps(ram.ptr.addr());
            assert_eq!((access.as_str(), has(&flags, "ac")), ("rw-p", counted), "{flags:?}");
            let (access, flags) = smaps(ram.ptr.addr() + ram.len as usize);
            assert_eq!((access.as_str(), has(&flags, "ac")), ("---p", false), "{flags:?}");
        }
    }

    /// Where the kernel puts large mappings at a huge page's multiple, it does so for RAM too.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn ram_is_aligned_for_huge_pages_as_a_mapping_without_a_guard_is() {
        const LEN: usize = 64 << 20;
        let plain: Vec<usize> = (0..4)
            .map(|_| {
                let flags = libc::MAP_PRIVATE | libc::MAP_ANON;
                // SAFETY: a new anonymous mapping with no address hint, left mapped and never used.
                unsafe { libc::mmap(std::ptr::null_mut(), LEN, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0) }.addr()
            })
            .collect();
        let huge = |at: &usize| at.is_multiple_of(2 << 20);
        let rams: Vec<_> = (0..4).map(|_| GuestRam::new(0, LEN as u64).expect("alloc")).collect();
        eprintln!("aligned without a guard: {}, RAM: {}", plain.iter().all(huge), rams.iter().all(|r| huge(&r.ptr.addr())));
        assert!(!plain.iter().all(huge) || rams.iter().all(|r| huge(&r.ptr.addr())));
    }

    #[test]
    fn split_ram_is_discarded_in_either_piece() {
        let ram = GuestRam::split(0, LOW, HIGH_BASE, HIGH).expect("split");
        for at in [0, HIGH_BASE + DISCARD_GRANULE] {
            ram.write(at, b"gone").expect("write");
            assert_eq!(ram.discard(at, DISCARD_GRANULE).expect("discard"), DISCARD_GRANULE);
            assert_eq!(ram.read_u32(at).expect("read"), 0);
        }
    }

    #[test]
    fn split_ram_wants_two_pieces_in_order() {
        for (base, low, high_base, high) in [
            (0, 0, HIGH_BASE, HIGH),
            (0, LOW, HIGH_BASE, 0),
            (0, LOW, LOW, HIGH),
            (0, LOW, 0x4000, HIGH),
            (0x1_0000, LOW, 0, HIGH),
            (0, LOW + 1, HIGH_BASE, HIGH),
            (0, LOW, HIGH_BASE + 0x1000, HIGH),
            (0x4000, LOW, !0x3fff, 0x4000),
        ] {
            assert!(GuestRam::split(base, low, high_base, high).is_err(), "{base:#x} {low:#x} {high_base:#x} {high:#x}");
        }
        let whole = GuestRam::new(0x4000, LOW).expect("ram");
        assert_eq!(whole.regions().collect::<Vec<_>>(), [(0x4000, LOW)], "RAM without a hole is one region");
    }

    /// Larger than this host's RAM and swap, which a plain mapping is refused for on Linux.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sparse_area_may_be_larger_than_the_hosts_memory() {
        if std::fs::read_to_string("/proc/sys/vm/overcommit_memory").is_ok_and(|m| m.trim() == "2") {
            eprintln!("skipped: this host refuses overcommit");
            return;
        }
        let info = std::fs::read_to_string("/proc/meminfo").expect("meminfo");
        let kib = |key: &str| -> u64 {
            let line = info.lines().find(|l| l.starts_with(key)).expect("a total");
            line.split_whitespace().nth(1).expect("a value").parse().expect("KiB")
        };
        let len = ((kib("MemTotal:") + kib("SwapTotal:")) * 1024 + (1 << 30)).next_multiple_of(0x8000);
        let ram = GuestRam::sparse(0, len).expect("more than RAM and swap");
        ram.write(len - 4, b"last").expect("write");
        let mut b = [0u8; 4];
        ram.read(len - 4, &mut b).expect("read");
        assert_eq!(&b, b"last");
        ram.read(len / 2, &mut b).expect("read");
        assert_eq!(b, [0; 4], "zeroed");
    }

    /// The mappings of this process that cover `ram`.
    #[cfg(target_os = "linux")]
    fn mappings(ram: &GuestRam) -> usize {
        let (start, end) = (ram.ptr.addr(), ram.ptr.addr() + ram.len as usize);
        let maps = std::fs::read_to_string("/proc/self/maps").expect("maps");
        let hex = |s: &str| usize::from_str_radix(s, 16).expect("an address");
        maps.lines().filter_map(|l| l.split(' ').next()?.split_once('-')).filter(|(a, b)| hex(a) < end && hex(b) > start).count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn discarding_runs_leaves_the_memory_one_mapping() {
        let _alone = FILLS_RAM.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for ram in [GuestRam::new(0, 64 << 20), GuestRam::sparse(0, 64 << 20)] {
            let ram = ram.expect("alloc");
            ram.write(0, &vec![0x5a; 64 << 20]).expect("fill");
            for at in (0..64 << 20).step_by(6 << 20) {
                ram.discard(at, 2 << 20).expect("discard");
            }
            assert_eq!(mappings(&ram), 1, "sparse: {}", ram.sparse);
        }
    }

    #[test]
    fn read_append_extends_without_touching_what_is_there() {
        let ram = GuestRam::new(0x4000_0000, 0x8000).expect("alloc");
        ram.write(0x4000_0100, b"guest").expect("write");
        let mut out = b"host:".to_vec();
        ram.read_append(0x4000_0100, 5, &mut out).expect("append");
        assert_eq!(out, b"host:guest");
        assert!(ram.read_append(0x4000_7ffe, 4, &mut out).is_err(), "past the end");
        assert_eq!(out, b"host:guest", "unchanged on error");
        ram.read_append(0x4000_0000, 0, &mut out).expect("empty");
    }

    fn tmp_file(name: &str, data: &[u8]) -> (std::path::PathBuf, std::fs::File) {
        let path = std::env::temp_dir().join(format!("emu-hvf-ram-{}-{name}", std::process::id()));
        std::fs::write(&path, data).expect("write");
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).expect("open");
        (path, file)
    }

    #[test]
    fn vectored_reads_scatter_merge_and_zero_fill_past_eof() {
        const B: u64 = 0x4000_0000;
        let ram = GuestRam::new(B, 0x10_0000).expect("alloc");
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let (path, file) = tmp_file("readv", &data);
        ram.write(B, &vec![0xee; 0x10_0000]).expect("fill");
        // Adjacent pair (merged), a gap, an empty range, then a range running past EOF.
        let segs = [(B + 0x100, 1000), (B + 0x100 + 1000, 24), (B + 0x8000, 0), (B + 0x9000, 3000), (B + 0x20000, 8000)];
        ram.read_vectored_from_file(&segs, &file, 100).expect("readv");
        let mut off = 100usize;
        for &(addr, len) in &segs {
            let mut got = vec![0u8; len];
            ram.read(addr, &mut got).expect("r");
            let want: Vec<u8> = (off..off + len).map(|i| data.get(i).copied().unwrap_or(0)).collect();
            assert_eq!(got, want, "segment at {addr:#x}");
            off += len;
        }
        let mut gap = [0u8; 4];
        ram.read(B + 0x100 + 1024, &mut gap).expect("r");
        assert_eq!(gap, [0xee; 4], "bytes between segments untouched");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn vectored_io_spans_more_than_iov_max_ranges() {
        const B: u64 = 0x4000_0000;
        let ram = GuestRam::new(B, 0x40_0000).expect("alloc");
        // 2500 non-adjacent 16-byte ranges: three preadv/pwritev batches.
        let segs: Vec<(u64, usize)> = (0..2500u64).map(|i| (B + i * 32, 16)).collect();
        let data: Vec<u8> = (0..40_000u32).map(|i| (i % 253) as u8).collect();
        let (path, file) = tmp_file("iovmax", &data);
        ram.read_vectored_from_file(&segs, &file, 0).expect("readv");
        for (i, &(addr, _)) in segs.iter().enumerate() {
            let mut got = [0u8; 16];
            ram.read(addr, &mut got).expect("r");
            assert_eq!(&got[..], &data[i * 16..i * 16 + 16], "segment {i}");
        }
        // Write them back shifted by one byte of file offset.
        ram.write_vectored_to_file(&segs, &file, 1).expect("writev");
        let back = std::fs::read(&path).expect("read");
        assert_eq!(&back[1..40_001], &data[..]);
        assert_eq!(back[0], data[0]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn vectored_io_checks_every_range_first() {
        const B: u64 = 0x4000_0000;
        let ram = GuestRam::new(B, 0x8000).expect("alloc");
        let (path, file) = tmp_file("bounds", &[9u8; 64]);
        let segs = [(B, 16), (B + 0x7ff8, 16)];
        assert!(ram.read_vectored_from_file(&segs, &file, 0).is_err());
        assert_eq!(ram.read_u32(B), Ok(0), "nothing read when a later range is bad");
        ram.write(B, &[1u8; 16]).expect("w");
        assert!(ram.write_vectored_to_file(&segs, &file, 0).is_err());
        assert_eq!(std::fs::read(&path).expect("read"), [9u8; 64], "nothing written");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn discard_zeroes_whole_granules_inside_the_range_only() {
        const B: u64 = 0x4000_0000;
        let ram = GuestRam::new(B, 0x10_0000).expect("alloc");
        ram.write(B, &vec![0x5a; 0x10_0000]).expect("fill");
        // 0x2000..0x1_2000 rounds inward to 0x4000..0x1_0000.
        assert_eq!(ram.discard(B + 0x2000, 0x1_0000).expect("discard"), 0xc000);
        let mut back = vec![0u8; 0x10_0000];
        ram.read(B, &mut back).expect("read");
        assert!(back[..0x4000].iter().all(|&b| b == 0x5a), "partial head granule kept");
        assert!(back[0x4000..0x1_0000].iter().all(|&b| b == 0), "whole granules read zero");
        assert!(back[0x1_0000..].iter().all(|&b| b == 0x5a), "tail kept");
        // The discarded range is ordinary memory again.
        ram.write(B + 0x8000, b"again").expect("write");
        assert_eq!(ram.read_u32(B + 0x8000), Ok(u32::from_le_bytes(*b"agai")));
        assert_eq!(ram.discard(B + 0x100, 0x3000).expect("small"), 0, "no whole granule");
        assert!(ram.discard(B + 0xf_c000, 0x8000).is_err(), "past the end");
    }

    // Residency is read with `mincore` and `/proc`, which Windows lacks here.
    #[cfg(unix)]
    #[test]
    fn discard_returns_pages_to_the_host() {
        const B: u64 = 0x4000_0000;
        const LEN: u64 = 64 << 20;
        let _alone = FILLS_RAM.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let ram = GuestRam::new(B, LEN).expect("alloc");
        let before = phys_footprint().expect("footprint");
        ram.write(B, &vec![1u8; LEN as usize]).expect("touch");
        let touched = phys_footprint().expect("footprint");
        assert_eq!(ram.discard(B, LEN).expect("discard"), LEN);
        let after = phys_footprint().expect("footprint");
        assert!(touched >= before + LEN * 3 / 4, "touching commits: {before} -> {touched}");
        assert!(after + LEN * 3 / 4 <= touched, "discard releases: {touched} -> {after}");
        assert_eq!(ram.held(B, LEN), Some(0), "no page of the range is held");
        assert_eq!(ram.read_u64(B + LEN / 2), Ok(0));
        assert!(ram.resident(B, LEN).is_some_and(|r| r > 0 && r <= 0x4000), "one page back after a read");
    }

    #[cfg(unix)]
    #[test]
    fn resident_counts_touched_pages() {
        const B: u64 = 0x4000_0000;
        let ram = GuestRam::new(B, 0x10_0000).expect("alloc");
        assert_eq!(ram.resident(B, 0x10_0000), Some(0), "untouched");
        ram.write(B + 0x8000, &[1u8; 0x8000]).expect("touch");
        let r = ram.resident(B, 0x10_0000).expect("resident");
        assert!((0x8000..=0x10000).contains(&r), "{r:#x}");
        assert_eq!(ram.resident(B, 0x20_0000), None, "outside the RAM");
    }

    /// Another process may read a freed range at any time (#5685): that costs no memory, and a write does.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_page_that_was_only_read_is_not_held() {
        const B: u64 = 0x4000_0000;
        const LEN: u64 = 1 << 20;
        let ram = GuestRam::new(B, LEN).expect("alloc");
        ram.write(B, &vec![1u8; LEN as usize]).expect("fill");
        assert_eq!(ram.held(B, LEN), Some(LEN), "written");
        assert_eq!(ram.discard(B, LEN).expect("discard"), LEN);
        ram.read(B, &mut vec![0u8; LEN as usize]).expect("read");
        assert_eq!((ram.resident(B, LEN), ram.held(B, LEN)), (Some(LEN), Some(0)), "read after it was freed");
        ram.write(B + 0x8000, &[1]).expect("write");
        assert!(ram.held(B, LEN).is_some_and(|h| h > 0 && h <= 0x1_0000), "one page written");
        assert_eq!(ram.held(B, LEN + 1), None, "outside the RAM");
    }

    /// Two shared mappings of one memfd, as the renderer's view of a blob and the guest's: writes show
    /// through both ways, and a discard frees the pages for both.
    #[cfg(target_os = "linux")]
    #[test]
    fn shared_ram_is_one_memory_for_both_sides() {
        use std::os::fd::AsFd;
        const B: u64 = 0;
        let fd = rustix::fs::memfd_create("guest-ram", rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
        rustix::fs::ftruncate(&fd, 0x40_0000).expect("size");
        let frontend = GuestRam::map_shared(B, 0x40_0000, fd.as_fd(), 0).expect("frontend map");
        let backend = GuestRam::map_shared(0x10_0000, 0x20_0000, fd.as_fd(), 0x10_0000).expect("backend map at an offset");
        drop(fd);
        frontend.write(0x10_0010, b"from the guest").expect("w");
        let mut got = [0u8; 14];
        backend.read(0x10_0010, &mut got).expect("r");
        assert_eq!(&got, b"from the guest", "same guest address, same bytes, fd already closed");
        backend.write(0x20_0000, &[7u8; 0x10_0000]).expect("w");
        assert_eq!(frontend.read_u32(0x20_0000), Ok(0x0707_0707));
        assert_eq!(backend.discard(0x20_0000, 0x10_0000).expect("discard"), 0x10_0000);
        assert_eq!(frontend.resident(0x20_0000, 0x10_0000), Some(0), "freed in the file, so for the other side too");
        assert_eq!(frontend.read_u64(0x28_0000), Ok(0));
        let fd = rustix::fs::memfd_create("x", rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
        assert!(GuestRam::map_shared(0, 0x1001, fd.as_fd(), 0).is_err(), "not whole pages");
        assert!(GuestRam::map_shared(0, 0x1000, fd.as_fd(), 0x10).is_err(), "unaligned offset");
    }

    /// A shared mapping lies in the host as it does in the guest, to the 2 MiB, and large pages change nothing in it.
    #[cfg(unix)]
    #[test]
    fn shared_ram_can_have_large_pages() {
        use std::os::fd::AsFd;
        const LEN: u64 = 2 * LARGE_PAGE + 0x4000;
        let path = std::env::temp_dir().join(format!("emu-large-{}", std::process::id()));
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).expect("file");
        std::fs::remove_file(&path).expect("unlinked");
        file.set_len(LEN).expect("size");
        for base in [0, 0x4000, 7 * LARGE_PAGE, 7 * LARGE_PAGE + 0x1c_0000] {
            let ram = GuestRam::map_shared(base, LEN, file.as_fd(), 0).expect("map");
            let at = ram.host_range(base, 4).expect("host").as_ptr() as u64;
            assert_eq!(at % LARGE_PAGE, base % LARGE_PAGE, "{base:#x}");
            ram.write(base + LEN - 4, b"last").expect("write");
            #[cfg(target_os = "linux")]
            {
                let large = ram.use_large_pages();
                assert!(large == 0 || large == 2 * LARGE_PAGE && base.is_multiple_of(LARGE_PAGE), "{base:#x}: {large:#x}");
            }
            let mut last = [0; 4];
            ram.read(base + LEN - 4, &mut last).expect("read");
            assert_eq!(&last, b"last");
        }
    }

    const WATCHED: u64 = 0x4000_0000;

    type Reports = std::sync::Arc<std::sync::Mutex<Vec<(u64, u64)>>>;

    /// RAM of `len` bytes at [`WATCHED`] full of 0xee, and the reports of what is written to it from here.
    fn watched(len: u64) -> (GuestRam, Reports) {
        let ram = GuestRam::new(WATCHED, len).expect("alloc");
        ram.write(WATCHED, &vec![0xee; len as usize]).expect("fill");
        let reports = Reports::default();
        let to = reports.clone();
        ram.on_write(Box::new(move |at, len| to.lock().expect("reports").push((at, len)))).expect("the first listener");
        (ram, reports)
    }

    #[test]
    fn every_byte_written_is_reported() {
        const B: u64 = WATCHED;
        const LEN: u64 = 0x2_0000;
        let (path, file) = tmp_file("reports", &[0x5a; 5000]);
        let unreadable = std::fs::OpenOptions::new().write(true).open(&path).expect("write-only");
        // What is written, whether that succeeds, what must be reported.
        type Writer<'a> = (&'a str, bool, Vec<(u64, u64)>, Box<dyn Fn(&GuestRam) -> bool + 'a>);
        let writers: Vec<Writer<'_>> = vec![
            ("write", true, vec![(B + 5, 3)], Box::new(|m| m.write(B + 5, &[1, 2, 3]).is_ok())),
            ("an empty write", true, vec![], Box::new(|m| m.write(B + 5, &[]).is_ok())),
            ("a write outside", false, vec![], Box::new(|m| m.write(B + LEN - 1, &[1, 2]).is_ok())),
            ("write_u16", true, vec![(B + 8, 2)], Box::new(|m| m.write_u16(B + 8, 7).is_ok())),
            ("unaligned write_u16", true, vec![(B + 9, 2)], Box::new(|m| m.write_u16(B + 9, 7).is_ok())),
            ("write_u32", true, vec![(B + 8, 4)], Box::new(|m| m.write_u32(B + 8, 7).is_ok())),
            ("unaligned write_u32", true, vec![(B + 9, 4)], Box::new(|m| m.write_u32(B + 9, 7).is_ok())),
            ("zero", true, vec![(B + 100, 4000)], Box::new(|m| m.zero(B + 100, 4000).is_ok())),
            // Rounded to whole granules.
            ("discard", true, vec![(B + 0x4000, 0x8000)], Box::new(|m| m.discard(B + 0x3000, 0x9800).is_ok())),
            ("discard of nothing", true, vec![], Box::new(|m| m.discard(B + 1, 0x4000).is_ok())),
            // Past the end of the file too, which reads as zeroes.
            ("read_from_file", true, vec![(B + 1, 6000)], Box::new(|m| m.read_from_file(B + 1, 6000, &file, 10).is_ok())),
            ("a refused read_from_file", false, vec![(B, 64)], Box::new(|m| m.read_from_file(B, 64, &unreadable, 0).is_ok())),
            ("write_to_file", true, vec![], Box::new(|m| m.write_to_file(B, 0x1000, &file, 0x2000).is_ok())),
        ];
        for (name, ok, want, write) in writers {
            let (ram, reports) = watched(LEN);
            assert_eq!(write(&ram), ok, "{name}");
            assert_eq!(*reports.lock().expect("reports"), want, "{name}");
            let mut now = vec![0; LEN as usize];
            ram.read(B, &mut now).expect("read");
            let covered = |at: u64| want.iter().any(|&(start, len)| (start..start + len).contains(&at));
            assert!((0..LEN).all(|i| now[i as usize] == 0xee || covered(B + i)), "{name}: a byte changed that no report covers");
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_vectored_read_reports_every_range_it_may_have_filled() {
        const B: u64 = WATCHED;
        let (path, file) = tmp_file("reports-vectored", &[0x5a; 5000]);
        let segs = [(B, 1000), (B + 1000, 24), (B + 0x4000, 0), (B + 0x8000, 8000)];
        let covers = |reports: &[(u64, u64)]| {
            segs.iter().all(|&(at, len)| (at..at + len as u64).all(|b| reports.iter().any(|&(s, n)| (s..s + n).contains(&b))))
        };
        let (ram, reports) = watched(0x1_0000);
        ram.read_vectored_from_file(&segs, &file, 0).expect("read");
        assert!(covers(&reports.lock().expect("reports")));
        let unreadable = std::fs::OpenOptions::new().write(true).open(&path).expect("write-only");
        let (ram, reports) = watched(0x1_0000);
        ram.read_vectored_from_file(&segs, &unreadable, 0).expect_err("write-only");
        assert!(covers(&reports.lock().expect("reports")), "after an error, whatever it may have written");
        let (ram, reports) = watched(0x1_0000);
        ram.write_vectored_to_file(&segs, &file, 0).expect("write");
        assert!(reports.lock().expect("reports").is_empty(), "nothing in the RAM changed");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_native_writer_reports_the_range_it_was_given() {
        let (ram, reports) = watched(0x8000);
        let range = ram.host_range(WATCHED + 0x123, 0x456).expect("range");
        // SAFETY: the range is in the mapping, which nothing else uses.
        unsafe { std::ptr::write_bytes(range.as_ptr(), 1, range.len()) };
        assert!(reports.lock().expect("reports").is_empty(), "nothing can see such a write");
        ram.wrote_host(range);
        let other = GuestRam::new(WATCHED, 0x8000).expect("alloc");
        ram.wrote_host(other.host_range(WATCHED, 8).expect("range"));
        assert_eq!(*reports.lock().expect("reports"), [(WATCHED + 0x123, 0x456)], "and nothing for a range of other RAM");
    }

    #[test]
    fn a_listener_is_set_once_and_hears_every_thread() {
        let (ram, reports) = watched(0x8000);
        assert!(ram.on_write(Box::new(|_, _| ())).is_err(), "one already");
        let ram = std::sync::Arc::new(ram);
        std::thread::scope(|s| {
            for t in 0..4u64 {
                let ram = ram.clone();
                s.spawn(move || (0..100).for_each(|i| ram.write_u16(WATCHED + t * 0x1000 + i * 2, 1).expect("write")));
            }
        });
        let mut got = reports.lock().expect("reports").clone();
        got.sort_unstable();
        let want: Vec<_> = (0..4u64).flat_map(|t| (0..100).map(move |i| (WATCHED + t * 0x1000 + i * 2, 2))).collect();
        assert_eq!(got, want);
    }

    /// Whoever else has such RAM writes it without a word.
    #[cfg(unix)]
    #[test]
    fn ram_that_others_write_takes_no_listener() {
        use std::os::fd::AsFd;
        let (path, file) = tmp_file("shared", &[0; 0x8000]);
        let ram = GuestRam::map_shared(0, 0x8000, file.as_fd(), 0).expect("map");
        assert!(ram.is_shared());
        assert!(ram.on_write(Box::new(|_, _| ())).is_err());
        assert!(!GuestRam::new(0, 0x8000).expect("alloc").is_shared());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn round_trips_and_bounds_checks() {
        let ram = GuestRam::new(0x4000_0000, 0x8000).expect("alloc");
        ram.write(0x4000_0010, &[1, 2, 3, 4]).expect("write");
        assert_eq!(ram.read_u32(0x4000_0010), Ok(0x0403_0201));
        assert!(ram.read_u32(0x3fff_fffe).is_err(), "below base");
        assert!(ram.read_u32(0x4000_7ffe).is_err(), "straddles the end");
        assert!(ram.write(u64::MAX, &[0]).is_err(), "overflow");
    }

    #[test]
    fn unaligned_integers_round_trip_little_endian() {
        let ram = GuestRam::new(0x4000_0000, 0x8000).expect("alloc");
        ram.write_u16(0x4000_0101, 0xbeef).expect("u16");
        ram.write_u32(0x4000_0203, 0xdead_beef).expect("u32");
        ram.write(0x4000_0305, &0x0102_0304_0506_0708u64.to_le_bytes()).expect("u64");
        let mut b = [0u8; 2];
        ram.read(0x4000_0101, &mut b).expect("bytes");
        assert_eq!(b, [0xef, 0xbe], "little-endian in guest memory");
        assert_eq!(ram.read_u16(0x4000_0101), Ok(0xbeef));
        assert_eq!(ram.read_u32(0x4000_0203), Ok(0xdead_beef));
        assert_eq!(ram.read_u64(0x4000_0305), Ok(0x0102_0304_0506_0708));
        ram.write_u32(0x4000_0400, 0x0403_0201).expect("aligned u32");
        assert_eq!(ram.read_u16(0x4000_0402), Ok(0x0403), "aligned writes are little-endian too");
        assert!(ram.write_u16(0x4000_7fff, 0).is_err(), "straddles the end");
        assert!(ram.read_u64(0x4000_7ffc).is_err(), "straddles the end");
    }

    /// A writer thread flips an aligned integer between two values that differ in every byte
    /// lane a carry crosses (as a virtqueue index does going 0x01ff -> 0x0200) while this thread
    /// reads it: every read is one of the two, never half of each.
    fn never_torn<T: Copy + PartialEq + std::fmt::Debug + Send + 'static>(
        a: T,
        b: T,
        write: fn(&GuestRam, u64, T),
        read: fn(&GuestRam, u64) -> T,
    ) {
        const AT: u64 = 0x4000_0008;
        let ram = std::sync::Arc::new(GuestRam::new(0x4000_0000, 0x8000).expect("alloc"));
        write(&ram, AT, a);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (ram, stop) = (ram.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    write(&ram, AT, b);
                    write(&ram, AT, a);
                }
            })
        };
        let start = std::time::Instant::now();
        let mut torn = None;
        for _ in 0..2_000_000 {
            let v = read(&ram, AT);
            if v != a && v != b {
                torn = Some(v);
                break;
            }
            if start.elapsed() > std::time::Duration::from_secs(2) {
                break;
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        writer.join().expect("writer");
        assert_eq!(torn, None, "read half of {a:x?} and half of {b:x?}");
    }

    #[test]
    fn aligned_u16_reads_and_writes_are_never_torn() {
        never_torn(0x01ffu16, 0x0200, |r, at, v| r.write_u16(at, v).expect("w"), |r, at| r.read_u16(at).expect("r"));
    }

    #[test]
    fn aligned_u32_reads_and_writes_are_never_torn() {
        never_torn(0x00ff_ffffu32, 0x0100_0000, |r, at, v| r.write_u32(at, v).expect("w"), |r, at| r.read_u32(at).expect("r"));
    }

    #[test]
    fn aligned_u64_reads_are_never_torn() {
        // No `write_u64`: the writer stores whole words as an atomic would (a guest vCPU's `str`).
        never_torn(
            0x0000_0000_ffff_ffffu64,
            0x0000_0001_0000_0000,
            |r, at, v| {
                let p = r.host_range(at, 8).expect("range").as_ptr().cast::<u64>();
                // SAFETY: `p` is 8-byte aligned (`AT`, a page-aligned mapping) and in the mapping.
                unsafe { std::sync::atomic::AtomicU64::from_ptr(p) }.store(v.to_le(), std::sync::atomic::Ordering::Relaxed);
            },
            |r, at| r.read_u64(at).expect("r"),
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn advice_flags_and_advise_never_panics() {
        let both = RamAdvice { hugepage: true, mergeable: true };
        let names: Vec<_> = both.flags().into_iter().map(|f| f.0).collect();
        assert_eq!(names, ["MADV_HUGEPAGE", "MADV_MERGEABLE"]);
        assert!(RamAdvice::default().flags().is_empty());
        let ram = GuestRam::new(0x4000_0000, 4 << 20).expect("alloc");
        // A kernel without THP or KSM reports errors; either way the RAM stays usable.
        let _ = ram.advise(both);
        ram.write(0x4000_0000, &[7]).expect("write");
    }
}
