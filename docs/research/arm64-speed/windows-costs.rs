//! What the host's own MMU as the translator's TLB would cost ("windows", docs/research/arm64-speed/windows.md, #6227).
//! A guest load or store becomes an AND with a mask plus the same instruction on a window's base; a page not mapped yet
//! raises SIGSEGV in the thread, whose handler maps that page of the guest's RAM file; a TLBI is an munmap.
//!
//!   rustc -O --edition 2024 windows-costs.rs && ./windows-costs > windows-costs.tsv
//!
//! One file with no dependencies, Linux only (the load rows need arm64, the others run on x86-64 too).
//!
//! Rows 1: dependent loads over 16, 256 and 4,096 pages, native, masked, and with today's in-line check (256 entries).
//! Rows 2: 1, 2 and 4 threads, each in its own 512 GiB window over one memory file: fault and map a random page, and
//! unmap one for every two faults, with 1,000 pages alive in all.
//! Rows 3: the same with 500,000 single-page mappings alive.
//! Rows 4, what could save row 2: one process for each vCPU, runs of 16 pages mapped by one call, and 16 neighbouring
//! pages mapped by 16 calls, at each fault.
//!
//! Every arm runs `ROUNDS` times after one round that isn't counted; the output is the median, least and greatest.
#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_int, c_long, c_void};
use std::hint::black_box;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn memfd_create(name: *const c_char, flags: u32) -> c_int;
    fn ftruncate(fd: c_int, len: i64) -> c_int;
    fn sigaction(sig: c_int, act: *const SigAction, old: *mut SigAction) -> c_int;
    fn sysconf(name: c_int) -> c_long;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(code: c_int) -> !;
}

/// glibc's `struct sigaction`.
#[repr(C)]
struct SigAction {
    handler: usize,
    mask: [u64; 16],
    flags: c_int,
    restorer: usize,
}

const NONE: c_int = 0;
const RW: c_int = 3;
const SHARED: c_int = 0x01;
const PRIVATE: c_int = 0x02;
const FIXED: c_int = 0x10;
const ANON: c_int = 0x20;
const NORESERVE: c_int = 0x4000;
const SIGSEGV: c_int = 11;
const SA_SIGINFO: c_int = 4;
const SA_NODEFER: c_int = 0x4000_0000;
const SC_PAGESIZE: c_int = 30;
const ROUNDS: usize = 5;
/// A window: the half of a 39-bit guest address space.
const WINDOW: usize = 512 << 30;
/// The mask of a guest address in a window.
const MASK: u64 = (1 << 39) - 1;

static PAGE: AtomicUsize = AtomicUsize::new(4096);
static FILE: AtomicUsize = AtomicUsize::new(0);
/// Pages in the memory file.
static FILE_PAGES: AtomicUsize = AtomicUsize::new(0);
/// Pages a fault maps: 1, or 16 for the arms that map runs.
static UNIT: AtomicUsize = AtomicUsize::new(1);
/// Whether a unit of many pages is mapped by one call (contiguous in the file) or by one call for each page.
static RUNS: AtomicBool = AtomicBool::new(true);

fn page() -> usize {
    PAGE.load(Relaxed)
}

fn map(at: *mut u8, pages: usize, prot: c_int, flags: c_int, fd: c_int, first: usize) -> *mut u8 {
    // SAFETY: a new mapping, or one with FIXED over pages this program mapped itself.
    let p = unsafe { mmap(at.cast(), pages * page(), prot, flags, fd, (first * page()) as i64) };
    assert!(p as isize != -1, "mmap: {}", std::io::Error::last_os_error());
    p.cast()
}

fn unmap(at: *mut u8, pages: usize) {
    // SAFETY: the caller's own mapping, no longer used.
    assert_eq!(unsafe { munmap(at.cast(), pages * page()) }, 0);
}

fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Maps the unit that holds the faulting address onto pages of the memory file, which the guest's tables would choose.
extern "C" fn on_segv(_: c_int, info: *const u8, _: *mut u8) {
    // SAFETY: the kernel's siginfo; si_addr is at offset 16.
    let at = unsafe { info.add(16).cast::<usize>().read() };
    let unit = UNIT.load(Relaxed);
    let index = at / page() / unit;
    let file = FILE.load(Relaxed) as c_int;
    let units = FILE_PAGES.load(Relaxed) / unit;
    let first = (mix(index as u64) as usize % units) * unit;
    let base = (index * unit * page()) as *mut u8;
    if unit == 1 || RUNS.load(Relaxed) {
        map(base, unit, RW, SHARED | FIXED, file, first);
    } else {
        for i in 0..unit {
            // Neighbours in the guest, far apart in the file: one mapping each.
            let f = mix((index * unit + i) as u64) as usize % FILE_PAGES.load(Relaxed);
            map(base.wrapping_add(i * page()), 1, RW, SHARED | FIXED, file, f);
        }
    }
}

fn handle(sig: c_int, f: extern "C" fn(c_int, *const u8, *mut u8)) {
    let act = SigAction { handler: f as usize, mask: [0; 16], flags: SA_SIGINFO | SA_NODEFER, restorer: 0 };
    // SAFETY: a valid action for this signal.
    assert_eq!(unsafe { sigaction(sig, &act, ptr::null_mut()) }, 0);
}

fn timed(ops: usize, f: impl FnOnce()) -> f64 {
    let start = Instant::now();
    f();
    start.elapsed().as_nanos() as f64 / ops as f64
}

fn report(name: &str, unit: &str, mut arm: impl FnMut() -> f64) {
    arm();
    let mut v: Vec<f64> = (0..ROUNDS).map(|_| arm()).collect();
    v.sort_by(f64::total_cmp);
    println!("{name}\t{unit}\t{:.2}\t{:.2}\t{:.2}", v[ROUNDS / 2], v[0], v[ROUNDS - 1]);
}

// ---------------------------------------------------------------- loads

const LOADS: usize = 1 << 22;
/// Entries of the software TLB for reads, as `emu-a64gen`'s `PAGES`.
const ENTRIES: usize = 256;
/// Where the guest's RAM begins in the guest's address space.
const GUEST_RAM: u64 = 1 << 30;

#[cfg(target_arch = "aarch64")]
mod loads {
    use super::*;
    use std::arch::asm;

    /// The offset of the `i`th link: one cache line in each page, at an offset that avoids set conflicts.
    fn link(i: usize, pages: usize) -> usize {
        (i % pages) * page() + (i % pages % 64) * 64
    }

    /// A cycle through `pages` pages of `ram`, each link holding `to(offset)`.
    fn chain(ram: *mut u8, pages: usize, to: impl Fn(usize) -> u64) -> u64 {
        for i in 0..pages {
            // SAFETY: inside the mapping, 8-byte aligned.
            unsafe { ram.add(link(i, pages)).cast::<u64>().write(to(link(i + 1, pages))) };
        }
        to(link(0, pages))
    }

    fn native(start: u64) -> f64 {
        let mut p = start;
        let ns = timed(LOADS, || {
            for _ in 0..LOADS {
                // SAFETY: the chain holds only addresses inside the mapping.
                unsafe { asm!("ldr {p}, [{p}]", p = inout(reg) p, options(nostack, readonly)) };
            }
        });
        black_box(p);
        ns
    }

    /// A load as a window would have it: the guest's address ANDed with the mask, on the window's base.
    fn masked(start: u64, base: *mut u8) -> f64 {
        let mut p = start;
        let ns = timed(LOADS, || {
            for _ in 0..LOADS {
                // SAFETY: the chain holds guest addresses inside the window's mapping.
                unsafe {
                    asm!(
                        "and {t}, {p}, {mask}",
                        "ldr {p}, [{base}, {t}]",
                        p = inout(reg) p,
                        t = out(reg) _,
                        base = in(reg) base,
                        mask = in(reg) MASK,
                        options(nostack, readonly),
                    )
                };
            }
        });
        black_box(p);
        ns
    }

    /// The same where the mask is an immediate, as generated code would have it.
    fn masked_imm(start: u64, base: *mut u8) -> f64 {
        let mut p = start;
        let ns = timed(LOADS, || {
            for _ in 0..LOADS {
                // SAFETY: as `masked`.
                unsafe {
                    asm!(
                        "and {t}, {p}, #0x7fffffffff",
                        "ldr {p}, [{base}, {t}]",
                        p = inout(reg) p,
                        t = out(reg) _,
                        base = in(reg) base,
                        options(nostack, readonly),
                    )
                };
            }
        });
        black_box(p);
        ns
    }

    /// Today's check, as `docs/design/arm64-translator.md` shows it. A miss refills the entry in line here, which is less
    /// than the miss costs in the translator (it leaves to Rust); the misses are counted.
    fn tlb(start: u64, table: &mut [[u64; 2]], base: *mut u8) -> (f64, u64) {
        let mut p = start;
        let mut missed = 0u64;
        let t = table.as_mut_ptr();
        let ns = timed(LOADS, || {
            for _ in 0..LOADS {
                // SAFETY: the table has `ENTRIES` entries; the chain's addresses are inside the window.
                unsafe {
                    asm!(
                        "ubfx {i}, {p}, #12, #8",
                        "add {i}, {t}, {i}, lsl #4",
                        "ldp {tag}, {add}, [{i}]",
                        "eor {tag}, {tag}, {p}",
                        "add {tag}, {tag}, #7",
                        "lsr {tag}, {tag}, #12",
                        "cbnz {tag}, 2f",
                        "add {add}, {p}, {add}",
                        "ldr {p}, [{add}]",
                        "b 3f",
                        "2:",
                        "and {add}, {p}, {pagemask}",
                        "stp {add}, {base}, [{i}]",
                        "add {missed}, {missed}, #1",
                        "and {add}, {p}, {mask}",
                        "ldr {p}, [{base}, {add}]",
                        "3:",
                        p = inout(reg) p,
                        t = in(reg) t,
                        i = out(reg) _,
                        tag = out(reg) _,
                        add = out(reg) _,
                        missed = inout(reg) missed,
                        base = in(reg) base,
                        mask = in(reg) MASK,
                        pagemask = in(reg) !(page() as u64 - 1),
                        options(nostack),
                    );
                }
            }
        });
        black_box(p);
        (ns, missed)
    }

    pub fn run(file: c_int) {
        if page() != 4096 {
            println!("# loads: need 4 KiB pages");
            return;
        }
        // SAFETY: a reservation nobody else maps.
        let window = map(ptr::null_mut(), WINDOW / page(), NONE, PRIVATE | ANON | NORESERVE, -1, 0);
        for pages in [16, 256, 4096] {
            // The same RAM twice: once at a host address of its own for the native arm, once in the window.
            let native_ram = map(ptr::null_mut(), pages, RW, SHARED, file, 0);
            let at = window.wrapping_add(GUEST_RAM as usize);
            let ram = map(at, pages, RW, SHARED | FIXED, file, 0);
            let host = chain(native_ram, pages, |o| native_ram.wrapping_add(o) as u64);
            report(&format!("dependent load, native, {pages} pages"), "ns", || native(host));
            // The guest's addresses are what the chain holds; the file's pages are the same ones.
            let start = chain(native_ram, pages, |o| GUEST_RAM + o as u64);
            report(&format!("dependent load, AND with a register mask and load on the base, {pages} pages"), "ns", || {
                masked(start, window)
            });
            report(&format!("dependent load, AND with an immediate mask and load on the base, {pages} pages"), "ns", || {
                masked_imm(start, window)
            });
            let mut table = vec![[u64::MAX, 0]; ENTRIES];
            for i in 0..pages {
                let a = GUEST_RAM + (i * page()) as u64;
                table[(a >> 12) as usize % ENTRIES] = [a, (window as u64).wrapping_sub(0)];
            }
            // Entries hold what to add to the guest's address: the window's base.
            let mut missed = 0;
            report(&format!("dependent load, today's software TLB, {pages} pages"), "ns", || {
                let (ns, m) = tlb(start, &mut table, window);
                missed = m;
                ns
            });
            println!("# software TLB, {pages} pages: {missed} of {LOADS} loads missed (refilled in line)");
            unmap(native_ram, pages);
            let _ = ram;
            // Leave the window's pages for the next size to replace.
        }
        unmap(window, WINDOW / page());
    }
}

#[cfg(not(target_arch = "aarch64"))]
mod loads {
    use super::*;
    pub fn run(_: c_int) {
        println!("# loads: arm64 only");
    }
}

// ---------------------------------------------------------------- mapping

/// Shared by every thread or process of an arm: the counters, a start line and the results.
#[repr(C)]
struct Shared {
    ready: AtomicUsize,
    go: AtomicBool,
    /// Faults and unmaps of each worker, and its seconds in nanoseconds.
    faults: [AtomicU64; 8],
    unmaps: [AtomicU64; 8],
    nanos: [AtomicU64; 8],
}

#[derive(Clone, Copy)]
struct Arm {
    workers: usize,
    /// Pages alive in all.
    live: usize,
    unit: usize,
    runs: bool,
    processes: bool,
    /// Evict with a mapping of nothing over the range, not `munmap`.
    replace: bool,
}

const SECONDS: f64 = 1.0;
/// Pages of a window a worker picks from: 4 GiB.
const POOL: usize = 1 << 20;

fn worker(shared: &Shared, id: usize, arm: Arm) {
    let unit = arm.unit;
    // Two adjacent units are one slot: two faults are followed by one unmap of both.
    let slot_pages = 2 * unit;
    let slots = POOL / slot_pages;
    let window = map(ptr::null_mut(), WINDOW / page(), NONE, PRIVATE | ANON | NORESERVE, -1, 0);
    let mut live = std::collections::VecDeque::<u32>::new();
    let mut mapped = vec![false; slots];
    let target_slots = (arm.live / arm.workers / slot_pages).max(1);
    let mut rng = mix(id as u64 + 1);
    let mut faults = 0u64;
    let mut unmaps = 0u64;
    let touch = |s: usize| {
        let at = window.wrapping_add(s * slot_pages * page());
        // SAFETY: the window's address, mapped by the handler before the load is retried.
        unsafe {
            black_box(at.read_volatile());
            black_box(at.add(unit * page()).read_volatile());
        }
    };
    let cycle = |live: &mut std::collections::VecDeque<u32>, mapped: &mut Vec<bool>, rng: &mut u64, evict: bool| -> (u64, u64) {
        let s = loop {
            *rng = mix(*rng);
            let s = *rng as usize % slots;
            if !mapped[s] {
                break s;
            }
        };
        touch(s);
        mapped[s] = true;
        live.push_back(s as u32);
        if evict && live.len() > target_slots {
            let old = live.pop_front().unwrap() as usize;
            let at = window.wrapping_add(old * slot_pages * page());
            if arm.replace {
                map(at, slot_pages, NONE, PRIVATE | ANON | FIXED | NORESERVE, -1, 0);
            } else {
                unmap(at, slot_pages);
            }
            mapped[old] = false;
            return (2, 1);
        }
        (2, 0)
    };
    while live.len() < target_slots {
        cycle(&mut live, &mut mapped, &mut rng, false);
    }
    shared.ready.fetch_add(1, AcqRel);
    while !shared.go.load(Acquire) {
        std::hint::spin_loop();
    }
    let start = Instant::now();
    let deadline = Duration::from_secs_f64(SECONDS);
    'run: loop {
        for _ in 0..64 {
            let (f, u) = cycle(&mut live, &mut mapped, &mut rng, true);
            faults += f;
            unmaps += u;
        }
        if start.elapsed() >= deadline {
            break 'run;
        }
    }
    let nanos = start.elapsed().as_nanos() as u64;
    shared.faults[id].store(faults, Relaxed);
    shared.unmaps[id].store(unmaps, Relaxed);
    shared.nanos[id].store(nanos, Relaxed);
    unmap(window, WINDOW / page());
}

/// Operations a second in all, faults and unmaps together; and the faults' share.
fn mapping(arm: Arm) -> f64 {
    UNIT.store(arm.unit, Relaxed);
    RUNS.store(arm.runs, Relaxed);
    let shared = map(ptr::null_mut(), 1, RW, SHARED | ANON, -1, 0).cast::<Shared>();
    // SAFETY: zeroed memory is a valid `Shared`; every field is an atomic.
    let shared: &Shared = unsafe { &*shared };
    let mut children = vec![];
    let mut threads = vec![];
    for id in 0..arm.workers {
        if arm.processes {
            // SAFETY: the child runs its worker and exits; the parent has no other threads.
            let pid = unsafe { fork() };
            if pid == 0 {
                worker(shared, id, arm);
                // SAFETY: the child is done.
                unsafe { _exit(0) };
            }
            children.push(pid);
        } else {
            threads.push(std::thread::spawn(move || {
                // SAFETY: the shared page outlives the threads, joined below.
                let shared: &Shared = unsafe { &*(shared as *const Shared) };
                worker(shared, id, arm);
            }));
        }
    }
    while shared.ready.load(Acquire) < arm.workers {
        std::thread::sleep(Duration::from_millis(1));
    }
    shared.go.store(true, Release);
    for t in threads {
        t.join().unwrap();
    }
    for c in children {
        let mut status = 0;
        // SAFETY: a child of this process.
        assert_eq!(unsafe { waitpid(c, &mut status, 0) }, c);
        assert_eq!(status, 0, "a worker failed");
    }
    let mut per_second = 0.0;
    for id in 0..arm.workers {
        let ops = shared.faults[id].load(Relaxed) + shared.unmaps[id].load(Relaxed);
        per_second += ops as f64 / (shared.nanos[id].load(Relaxed) as f64 / 1e9);
    }
    // SAFETY: the last user of the shared page.
    unsafe { munmap((shared as *const Shared).cast_mut().cast(), page()) };
    per_second
}

/// Whether the process may have `n` mappings that can't merge.
fn can_map(n: usize) -> Result<(), String> {
    let file = FILE.load(Relaxed) as c_int;
    // A reservation, then every other page mapped: each one is an area of its own.
    let total = n * 2;
    // SAFETY: a plain call; the result is checked.
    let at = unsafe { mmap(ptr::null_mut(), total * page(), NONE, PRIVATE | ANON | NORESERVE, -1, 0) };
    if at as isize == -1 {
        return Err(format!("reserving {total} pages: {}", std::io::Error::last_os_error()));
    }
    let mut result = Ok(());
    for i in 0..n {
        // SAFETY: inside the reservation.
        let p = unsafe {
            mmap(at.cast::<u8>().add(2 * i * page()).cast(), page(), RW, SHARED | FIXED, file, (((i * 7) % 1024) * page()) as i64)
        };
        if p as isize == -1 {
            result = Err(format!("mapping {} of {n}: {}", i + 1, std::io::Error::last_os_error()));
            break;
        }
    }
    // SAFETY: the reservation made above.
    unsafe { munmap(at, total * page()) };
    result
}

fn max_map_count() -> String {
    std::fs::read_to_string("/proc/sys/vm/max_map_count").unwrap_or_default().trim().to_string()
}

fn main() {
    // SAFETY: a plain query.
    PAGE.store(unsafe { sysconf(SC_PAGESIZE) } as usize, Relaxed);
    let mib: usize = std::env::var("LAB_FILE_MIB").ok().and_then(|v| v.parse().ok()).unwrap_or(4096);
    println!("# page size {}, vm.max_map_count {}, file {mib} MiB", page(), max_map_count());
    println!("arm\tunit\tmedian\tmin\tmax");
    // SAFETY: a new file in memory.
    let file = unsafe { memfd_create(c"ram".as_ptr(), 1) };
    assert!(file >= 0, "memfd_create");
    let bytes = mib << 20;
    // SAFETY: the file just made.
    assert_eq!(unsafe { ftruncate(file, bytes as i64) }, 0);
    FILE.store(file as usize, Relaxed);
    FILE_PAGES.store(bytes / page(), Relaxed);

    loads::run(file);

    handle(SIGSEGV, on_segv);
    let base = Arm { workers: 1, live: 1000, unit: 1, runs: true, processes: false, replace: false };
    for workers in [1, 2, 4] {
        let arm = Arm { workers, ..base };
        report(&format!("{workers} threads, windows of 512 GiB, 1000 pages alive: faults and unmaps a second"), "ops/s", || {
            mapping(arm)
        });
    }
    let arm = Arm { workers: 4, replace: true, ..base };
    report("4 threads, 1000 pages alive, evicting by mapping nothing over the range", "ops/s", || mapping(arm));

    let big = 500_000;
    match can_map(big + 1000) {
        Ok(()) => {
            for workers in [1, 4] {
                let arm = Arm { workers, live: big, ..base };
                report(&format!("{workers} threads, {big} pages alive: faults and unmaps a second"), "ops/s", || mapping(arm));
            }
        }
        Err(e) => println!("500000 single-page mappings\t-\trefused: {e} (vm.max_map_count {})\t-\t-", max_map_count()),
    }

    for live in [1000, big] {
        if live == big && can_map(big + 1000).is_err() {
            continue;
        }
        let arm = Arm { workers: 4, live, processes: true, ..base };
        report(&format!("4 processes, {live} pages alive (what could save row 2)"), "ops/s", || mapping(arm));
    }
    for (name, runs) in [("16 pages mapped by one call", true), ("16 pages mapped by 16 calls", false)] {
        let arm = Arm { workers: 4, unit: 16, runs, ..base };
        report(&format!("4 threads, {name} at each fault, 1000 pages alive; ops are faults and unmaps of 16 pages"), "ops/s", || {
            mapping(arm)
        });
    }
}
