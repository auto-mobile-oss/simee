//! The code cache's memory: written through one mapping, run through another.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use emu_x86cache::{BlockId, Cache, CacheId, NewCode, Patch};
use emu_x86math::{REGIONS, Regions};

use crate::area::Pages;
use crate::sys::{self, LARGE_PAGE, Mapping, PAGE, membarrier, memfd};
use crate::{Error, Serialized};

/// The code cache's memory: written through one mapping, run through another. No page is ever both.
#[derive(Debug)]
pub struct CodeMemory {
    writable: Mapping,
    runnable: Mapping,
    regions: Regions,
    /// The large pages that were asked for: a guest runs code from all over the cache, and the CPU's TLBs hold too few small ones.
    large: Box<[AtomicBool]>,
    /// How often each region was begun: code that was in it before is gone.
    begun: [AtomicU32; REGIONS as usize],
    barrier: Barrier,
    stored: Stored,
    /// How often [`CodeMemory::serialize`] was called. Raised before it does anything.
    serialized: AtomicU32,
    /// The cache whose code this holds. Another for each code memory, which an address wouldn't be: a dropped one's comes again.
    id: CacheId,
}

/// The code of the blocks before this one is stored. Written for each block, so it has cache lines of its own: every vCPU reads the
/// fields beside it on each way in. Two, as a CPU may fetch them in pairs.
#[derive(Debug)]
#[repr(align(128))]
struct Stored(AtomicU32);

/// What a vCPU's last serializing instruction was good for. Its own thread's.
#[derive(Debug)]
pub(crate) struct Mark {
    /// The code of the blocks before this one.
    stored: BlockId,
    /// `CodeMemory::serialized` by then.
    serialized: u32,
    /// The CPU that has done it, if that can be told.
    cpu: Option<u32>,
    /// There is another reason to do it again.
    pub wanted: bool,
    /// How often it was done for each reason.
    pub done: Serialized,
}

impl Mark {
    /// Good for nothing yet.
    pub fn new() -> Mark {
        Mark { stored: BlockId(0), serialized: 0, cpu: None, wanted: true, done: Serialized::default() }
    }

    /// The vCPU may run `block` next, or later on.
    pub fn found(&mut self, block: BlockId) {
        self.wanted |= !self.stored.is_after(block);
    }
}

/// Throwaway: nanoseconds a vCPU spent on large pages, and a helper.
pub static COLLAPSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static AHEAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How [`CodeMemory::serialize`] reaches the threads that run code.
#[derive(Debug)]
enum Barrier {
    /// `membarrier(2)`, `MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE`.
    SyncCore,
    /// Without it (Linux before 4.16, or a sandbox that refuses the call) the vCPUs are asked.
    Ask(Asked),
}

#[derive(Debug, Default)]
struct Asked {
    vcpus: Mutex<Vec<Weak<Pages>>>,
}

fn sync_core() -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| membarrier(libc::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE))
}

impl CodeMemory {
    /// Room for the code of `cache`, committed as it is written. A cache has one: the second is refused.
    pub fn for_cache(cache: &Cache) -> Result<CodeMemory, Error> {
        let (id, bytes) = cache.claim().ok_or_else(|| Error::Unavailable("the code cache has a code memory already".into()))?;
        Self::with(id, bytes, sync_core())
    }

    /// Room for `bytes` of code, 64 KiB at least, of no cache: nothing that a [`Cache`] makes goes in here.
    pub fn new(bytes: u32) -> Result<CodeMemory, Error> {
        Self::with(CacheId::new(), bytes, sync_core())
    }

    /// [`CodeMemory::new`] as it is on a host without `membarrier`, for the tests.
    #[doc(hidden)]
    pub fn new_without_membarrier(bytes: u32) -> Result<CodeMemory, Error> {
        Self::with(CacheId::new(), bytes, false)
    }

    fn with(id: CacheId, bytes: u32, sync_core: bool) -> Result<CodeMemory, Error> {
        // The first call looks up where the number is, which can sleep. `entering` can't have that after its instruction.
        let _ = sys::cpu_number();
        let too_small = || Error::Os("a code cache under 64 KiB", io::ErrorKind::InvalidInput.into());
        let regions = Regions::new(bytes).ok_or_else(too_small)?;
        let len = (bytes as usize).next_multiple_of(PAGE);
        // MFD_EXEC says that the file is for code, which `vm.memfd_noexec=1` asks for. Kernels before 6.3
        // don't know the flag and refuse it.
        let file = match memfd(c"simee-code", libc::MFD_EXEC, len) {
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => memfd(c"simee-code", 0, len),
            r => r,
        }
        .map_err(refused)?;
        let mut writable = Mapping::reserve_for_large_pages(len)?;
        writable
            .place(0, &file, 0, len, libc::PROT_READ | libc::PROT_WRITE)
            .map_err(|e| Error::Os("mapping the code cache to write it", e))?;
        let mut runnable = Mapping::reserve_for_large_pages(len)?;
        runnable.place(0, &file, 0, len, libc::PROT_READ | libc::PROT_EXEC).map_err(refused)?;
        let barrier = if sync_core { Barrier::SyncCore } else { Barrier::Ask(Asked::default()) };
        Ok(CodeMemory {
            writable,
            runnable,
            regions,
            large: (0..len / LARGE_PAGE).map(|_| AtomicBool::new(false)).collect(),
            begun: Default::default(),
            barrier,
            stored: Stored(AtomicU32::new(0)),
            serialized: AtomicU32::new(0),
            id,
        })
    }

    /// Stores a block's code at `at`, where no thread can be.
    ///
    /// Nothing checks what the bytes do, and [`Area::run`](crate::Area::run) runs them: from outside this crate only a [`NewCode`] gets here.
    pub(crate) fn write(&self, at: u32, code: &[u8]) {
        let start = at as usize;
        assert!(code.len() <= self.writable.len() && start <= self.writable.len() - code.len(), "code outside the cache");
        if at.is_multiple_of(self.regions.region_size()) {
            // The first block of a region: whatever was there is gone.
            self.begun[self.region(at)].fetch_add(1, Ordering::SeqCst);
        }
        // SAFETY: inside the mapping, which nothing reads while the caller, who placed the block, writes it.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), self.writable.ptr().add(start), code.len()) };
        if let Some(last) = code.len().checked_sub(1) {
            (start / LARGE_PAGE..=(start + last) / LARGE_PAGE).for_each(|page| self.make_large(page));
        }
    }

    /// Has the kernel make one large page of number `page`, the first time something is stored there: it takes one with something in
    /// it. A kernel that can't leaves small ones, which work as well and slower.
    fn make_large(&self, page: usize) {
        if let Some(asked) = self.large.get(page)
            && !asked.load(Ordering::Relaxed)
            && !asked.swap(true, Ordering::Relaxed)
        {
            let how = std::env::var("COLLAPSE").unwrap_or_default();
            let at = page * LARGE_PAGE;
            if how == "off" {
                return;
            }
            let begun = std::time::Instant::now();
            if how == "ahead" {
                if page == 0 {
                    let _ = self.writable.collapse(at) && self.runnable.collapse(at);
                }
                if at + 2 * LARGE_PAGE <= self.writable.len() {
                    let next = at + LARGE_PAGE;
                    let (w, r) = (self.writable.ptr() as usize + next, self.runnable.ptr() as usize + next);
                    std::thread::spawn(move || {
                        // SAFETY: throwaway: a byte of the cache that nothing has used yet, and advice on the pages around it.
                        unsafe {
                            std::ptr::write_volatile(w as *mut u8, 0);
                            let _ = libc::madvise(w as *mut _, LARGE_PAGE, libc::MADV_COLLAPSE) == 0
                                && libc::madvise(r as *mut _, LARGE_PAGE, libc::MADV_COLLAPSE) == 0;
                        }
                        AHEAD.fetch_add(begun.elapsed().as_nanos() as u64, Ordering::SeqCst);
                    });
                }
            } else {
                let _ = self.writable.collapse(at) && self.runnable.collapse(at);
            }
            COLLAPSED.fetch_add(begun.elapsed().as_nanos() as u64, Ordering::SeqCst);
        }
    }

    /// Stores a block that others will find. The code of every block before it is stored by now, too.
    ///
    /// Panics when it is another cache's.
    pub fn write_block(&self, new: NewCode<'_>) {
        assert!(new.of() == self.id, "code of another cache");
        self.write(new.at(), new.code());
        // Release, and after the bytes: a vCPU that reads this and then serializes gets them.
        self.stored.0.store(new.id().0.wrapping_add(1), Ordering::Release);
    }

    /// The code of the block at offset `at`, whose bytes the caller has seen published and which stays where it is. Its links may be
    /// patched meanwhile: each is as it was before or after.
    pub fn read(&self, at: u32, into: &mut [u8]) {
        let start = at as usize;
        assert!(start.is_multiple_of(4) && start <= self.writable.len(), "code outside the cache");
        assert!(into.len().next_multiple_of(4) <= self.writable.len() - start, "code outside the cache");
        for (i, bytes) in into.chunks_mut(4).enumerate() {
            // SAFETY: 4 aligned bytes inside the mapping, which nothing but `patch` writes meanwhile, with stores like this load. After the
            // last ones of a block nothing begins before the next multiple of `BLOCK_ALIGN`.
            let word = unsafe { AtomicU32::from_ptr(self.writable.ptr().add(start + i * 4).cast()).load(Ordering::Relaxed) };
            bytes.copy_from_slice(&word.to_le_bytes()[..bytes.len()]);
        }
    }

    /// Points a jump of a block that was written here to another place, while threads may be running it.
    ///
    /// Panics when `p` is another cache's.
    ///
    /// One store of 4 aligned bytes, which a CPU fetches whole: a thread takes the old way or the new.
    /// Release, so that it finds the target's code, stored before, when it takes the new one.
    pub fn patch(&self, p: Patch) {
        assert!(p.of() == self.id, "a patch of another cache");
        let (at, to) = (p.at(), p.to());
        assert!((to as usize) < self.writable.len() && (at as usize) < self.writable.len() - 3, "a patch outside the cache");
        let displacement = emu_x86math::patch(at.into(), to.into()).expect("a displacement that isn't aligned");
        // SAFETY: 4 bytes inside the mapping, aligned as `emu_x86math::patch` checked. Every other write to
        // them is this store, or `write` before the block was published.
        unsafe { AtomicI32::from_ptr(self.writable.ptr().add(at as usize).cast()).store(displacement, Ordering::Release) };
    }

    /// Returns when no thread can run what was there before the last [`CodeMemory::write_block`] or [`CodeMemory::patch`]: every CPU that is
    /// running translated code has executed a serializing instruction since (SDM volume 3A, 11.1.3, "Handling Self- and Cross-Modifying
    /// Code"), and a vCPU that is outside does so on its way in.
    pub fn serialize(&self) {
        // First: `membarrier(2)` promises something of the threads that are running, and nothing of one that sleeps. If that one, awake
        // again, goes in without seeing this number, it looked before the call below, and was running then or has been interrupted since.
        let wanted = self.serialized.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        match &self.barrier {
            Barrier::SyncCore => {
                assert!(membarrier(libc::MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE), "membarrier: {}", io::Error::last_os_error());
            }
            Barrier::Ask(asked) => asked.serialize(self.id.number(), wanted),
        }
    }

    /// The address of the code at offset `at`.
    pub(crate) fn address(&self, at: u32) -> usize {
        assert!((at as usize) < self.runnable.len(), "a block outside the cache");
        self.runnable.ptr() as usize + at as usize
    }

    /// The offset of a host address that is in translated code.
    pub(crate) fn offset(&self, address: usize) -> Option<u32> {
        let offset = address.checked_sub(self.runnable.ptr() as usize)?;
        (offset < self.runnable.len()).then_some(offset as u32)
    }

    /// The cache whose code this holds.
    pub fn id(&self) -> CacheId {
        self.id
    }

    pub(crate) fn range(&self) -> std::ops::Range<usize> {
        let start = self.runnable.ptr() as usize;
        start..start + self.runnable.len()
    }

    fn region(&self, at: u32) -> usize {
        self.regions.region_of(at).min(REGIONS - 1) as usize
    }

    /// Changes when the region that holds `at` is filled again.
    pub(crate) fn begun(&self, at: u32) -> u32 {
        self.begun[self.region(at)].load(Ordering::SeqCst)
    }

    /// `pages`' vCPU, which is outside, is about to run code from here for the first time since it ran another's.
    pub(crate) fn add_vcpu(&self, pages: &Arc<Pages>) {
        if let Barrier::Ask(asked) = &self.barrier {
            let mut vcpus = asked.vcpus.lock().unwrap_or_else(PoisonError::into_inner);
            vcpus.retain(|v| v.strong_count() > 0 && !std::ptr::eq(v.as_ptr(), Arc::as_ptr(pages)));
            vcpus.push(Arc::downgrade(pages));
            // What it has done for another code memory says nothing here: older than any `wanted` to come, and not the current one.
            pages.serialized.store(self.serialized.load(Ordering::SeqCst).wrapping_sub(1), Ordering::SeqCst);
        }
    }

    /// The vCPU goes into translated code: the last thing it does before that. Its CPU serializes if it may have old bytes of what is there.
    ///
    /// From here to the way out there is no system call, so the thread gets to another CPU only by an interrupt or a fault, and comes back from
    /// that by IRET, which serializes. (A kernel that uses FRED returns by ERETU, which orders no more than SYSRET does, SDM volume 3A,
    /// 8.4.2.4: on such a host it is an assumption that a CPU has nothing of the code from before a switch between threads.)
    pub(crate) fn entering(&self, pages: &Pages, mark: &mut Mark) {
        let asks = matches!(self.barrier, Barrier::Ask(_));
        if asks {
            // Dekker's pattern with `Asked::serialize`, all of it SeqCst: either it sees `running` here, and
            // waits for the vCPU, or this sees its `wanted`.
            pages.running.store(self.id.number(), Ordering::SeqCst);
        }
        let serialized = self.serialized.load(Ordering::SeqCst);
        let done = &mut mark.done;
        let why = if mark.wanted {
            &mut done.wanted
        } else if serialized != mark.serialized {
            &mut done.all
        } else if mark.cpu.is_none() || sys::cpu_number() != mark.cpu {
            &mut done.moved
        } else {
            return;
        };
        *why += 1;
        // Acquire, and before the instruction: it is good for what was stored by then.
        let stored = BlockId(self.stored.0.load(Ordering::Acquire));
        sys::serialize();
        // Only now: a thread that is moved after the instruction comes to the other CPU by IRET, so that one has serialized too. The number
        // from before could be of a CPU that hasn't, and the thread may wake there later. No system call: `with` made the first call.
        *mark = Mark { stored, serialized, cpu: sys::cpu_number(), wanted: false, done: mark.done };
        if asks {
            pages.serialized.store(serialized, Ordering::SeqCst);
        }
    }

    /// The vCPU came out: called right after that, before a lock or a system call.
    ///
    /// On another CPU than it went in on, it serializes on its next way in wherever that is. An interrupt brought it here, and this CPU has
    /// serialized for that; but the first one hasn't for what the vCPU has reached since, and the thread may come back to it by SYSRET.
    pub(crate) fn left(&self, pages: &Pages, mark: &mut Mark) {
        if sys::cpu_number() != mark.cpu {
            mark.cpu = None;
        }
        if let Barrier::Ask(_) = &self.barrier {
            pages.running.store(0, Ordering::SeqCst);
        }
    }
}

impl Asked {
    /// A vCPU outside the translated code of `code` serializes before it goes in again; one inside is made to come out. It
    /// polls at least every 4,096 guest instructions, and needs no lock to get from there to `left`.
    fn serialize(&self, code: u64, wanted: u32) {
        let vcpus: Vec<_> = self.vcpus.lock().unwrap_or_else(PoisonError::into_inner).iter().filter_map(Weak::upgrade).collect();
        for v in vcpus {
            let inside =
                || v.running.load(Ordering::SeqCst) == code && (v.serialized.load(Ordering::SeqCst).wrapping_sub(wanted) as i32) < 0;
            if inside() {
                v.come_out();
                while inside() {
                    std::thread::yield_now();
                }
            }
        }
    }
}

fn refused(e: io::Error) -> Error {
    match e.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => Error::NoCode(e),
        _ => Error::Os("making memory for translated code", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_error_names_the_setting() {
        for errno in [libc::EACCES, libc::EPERM] {
            let e = refused(io::Error::from_raw_os_error(errno));
            assert!(matches!(e, Error::NoCode(_)) && e.to_string().contains("vm.memfd_noexec"), "{e}");
        }
        assert!(matches!(refused(io::Error::from_raw_os_error(libc::ENOMEM)), Error::Os(..)));
    }

    #[test]
    fn no_page_is_both_writable_and_executable() {
        let code = CodeMemory::new(1 << 20).expect("code memory");
        let maps = std::fs::read_to_string("/proc/self/maps").expect("maps");
        let of = |ptr: *mut u8| maps.lines().find(|l| l.starts_with(&format!("{:x}-", ptr as usize))).expect("mapped").to_string();
        assert!(of(code.writable.ptr()).contains(" rw-s "));
        assert!(of(code.runnable.ptr()).contains(" r-xs "));
        assert!(!maps.lines().any(|l| l.contains("simee-code") && l.contains("rwx")));
    }

    #[test]
    fn code_is_in_large_pages_and_stays_what_it_was() {
        let code = CodeMemory::new(8 << 20).expect("code memory");
        assert!(code.runnable.ptr().addr().is_multiple_of(LARGE_PAGE) && code.writable.ptr().addr().is_multiple_of(LARGE_PAGE));
        let across = LARGE_PAGE - 8;
        code.write(0x40, &[0xaa; 16]);
        code.write(across as u32, &[0xbb; 16]);
        code.write(across as u32 + 16, &[0xcc; 16]);
        // SAFETY: reads the runnable mapping, which nothing writes any more.
        let seen = |at: usize| unsafe { std::slice::from_raw_parts(code.address(at as u32) as *const u8, 16) };
        assert_eq!((seen(0x40), seen(across), seen(across + 16)), (&[0xaa; 16][..], &[0xbb; 16][..], &[0xcc; 16][..]));
        let asked: Vec<bool> = code.large.iter().map(|l| l.load(Ordering::Relaxed)).collect();
        assert_eq!(asked, [true, true, false, false]);
        // Whether this host has large pages for shared memory at all: then both mappings use them.
        if code.writable.collapse(0) {
            let smaps = std::fs::read_to_string("/proc/self/smaps").expect("smaps");
            let large = |ptr: *mut u8| {
                let of = smaps.split_once(&format!("{:x}-", ptr.addr())).expect("mapped").1;
                of.lines().find_map(|l| l.strip_prefix("ShmemPmdMapped:")).expect("a count").trim().to_string()
            };
            assert_eq!((large(code.writable.ptr()), large(code.runnable.ptr())), ("4096 kB".into(), "4096 kB".into()));
        } else {
            eprintln!("not tested: this host makes no large pages of shared memory");
        }
    }

    #[test]
    fn a_patch_is_one_displacement_seen_through_the_other_mapping() {
        let code = CodeMemory::new(1 << 20).expect("code memory");
        code.write(0x100, &[0xcc; 16]);
        code.patch(Patch { of: code.id(), at: 0x104, to: 0x40 });
        // SAFETY: reads 16 bytes of the runnable mapping, which nothing writes any more.
        let seen = unsafe { std::slice::from_raw_parts(code.address(0x100) as *const u8, 16) };
        let expect = (0x40i32 - 0x108).to_le_bytes();
        assert_eq!(seen[..4], [0xcc; 4]);
        assert_eq!(seen[4..8], expect);
        assert_eq!(seen[8..], [0xcc; 8]);
    }

    /// See `CodeMemory::left`. The thread is moved between the way in and the way out, as an interrupt can.
    #[test]
    fn a_vcpu_that_was_moved_serializes_inside_or_outside() {
        // SAFETY: a zeroed cpu_set_t is an empty one, and the calls get pointers to locals of its size.
        let (allowed, go_to) = unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            assert_eq!(libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set), 0);
            let allowed: Vec<usize> = (0..libc::CPU_SETSIZE as usize).filter(|&n| libc::CPU_ISSET(n, &set)).collect();
            let go_to = |n: usize| {
                let mut one: libc::cpu_set_t = std::mem::zeroed();
                libc::CPU_SET(n, &mut one);
                assert_eq!(libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &one), 0);
            };
            (allowed, go_to)
        };
        let [a, b, ..] = allowed[..] else { return };
        if sys::cpu_number().is_none() {
            // Each way in serializes then.
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "the hosted runners' C library has an rseq area");
            eprintln!("not tested: this thread has no rseq area");
            return;
        }
        let (code, pages, mut mark) = (CodeMemory::new(1 << 16).expect("code memory"), Pages::new().expect("pages"), Mark::new());
        go_to(a);
        code.entering(&pages, &mut mark);
        assert_eq!((mark.cpu, mark.done.moved), (Some(a as u32), 0));
        code.left(&pages, &mut mark);
        code.entering(&pages, &mut mark);
        assert_eq!(mark.done.moved, 0, "it stayed where it was");
        go_to(b);
        code.left(&pages, &mut mark);
        go_to(a);
        code.entering(&pages, &mut mark);
        assert_eq!((mark.cpu, mark.done.moved), (Some(a as u32), 1));
        // And when it is moved while it is outside.
        code.left(&pages, &mut mark);
        go_to(b);
        code.entering(&pages, &mut mark);
        assert_eq!((mark.cpu, mark.done.moved), (Some(b as u32), 2));
    }

    #[test]
    #[should_panic(expected = "outside the cache")]
    fn code_past_the_end_is_refused() {
        CodeMemory::new(1 << 16).expect("code memory").write((1 << 16) - 4, &[0; 8]);
    }
}
