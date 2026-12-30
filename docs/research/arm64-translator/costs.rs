//! What the two ways to run an arm64 guest without KVM pay on an arm64 Linux host
//! (docs/design/arm64-translator.md). Direct execution runs the guest's EL0 code natively, so it pays for each way into
//! the guest's kernel: a system call trapped by seccomp, a page fault filled by `mmap`, a changed mapping, a hand-over
//! to another thread, a `fork`. Translating everything pays for each load instead: the software TLB arms.
//!
//!   rustc -O --edition 2024 costs.rs && ./costs > costs.tsv
//!
//! One file with no dependencies. It runs every arm once a round, in turn, after one round that isn't counted, and
//! prints the median, least and greatest of the rounds in nanoseconds for one operation. It stops where an arm's answer
//! is wrong. `.github/workflows/arm64-translator-lab.yml` runs it.
#![cfg_attr(not(all(target_arch = "aarch64", target_os = "linux")), allow(dead_code, unused_imports))]

#[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
fn main() {
    eprintln!("costs: arm64 Linux only");
    std::process::exit(2);
}

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
fn main() {
    lab::main();
}

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
mod lab {
    use std::arch::asm;
    use std::ffi::{c_char, c_int, c_long, c_void};
    use std::hint::{black_box, spin_loop};
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};
    use std::time::Instant;

    unsafe extern "C" {
        fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> c_int;
        fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
        fn memfd_create(name: *const c_char, flags: u32) -> c_int;
        fn ftruncate(fd: c_int, len: i64) -> c_int;
        fn sigaction(sig: c_int, act: *const SigAction, old: *mut SigAction) -> c_int;
        fn prctl(op: c_int, ...) -> c_int;
        fn syscall(n: c_long, ...) -> c_long;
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

    #[repr(C)]
    struct Filter {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }

    #[repr(C)]
    struct Program {
        len: u16,
        filter: *const Filter,
    }

    const NONE: c_int = 0;
    const RO: c_int = 1;
    const RW: c_int = 3;
    const SHARED: c_int = 0x01;
    const PRIVATE: c_int = 0x02;
    const FIXED: c_int = 0x10;
    const ANON: c_int = 0x20;
    const SIGSEGV: c_int = 11;
    const SIGSYS: c_int = 31;
    const SA_SIGINFO: c_int = 4;
    const SC_PAGESIZE: c_int = 30;
    const SYS_FUTEX: c_long = 98;
    const SYS_GETPID: c_long = 172;
    /// `getppid`: the call the filter traps, so that `getpid` still measures a call that isn't trapped.
    const SYS_GETPPID: c_long = 173;
    const PR_SET_NO_NEW_PRIVS: c_int = 38;
    const PR_SET_SECCOMP: c_int = 22;
    /// Offset of x0 in arm64's `ucontext_t`.
    const X0: usize = 184;
    const ANSWER: u64 = 0x5eed;
    const ROUNDS: usize = 9;

    static PAGE: AtomicUsize = AtomicUsize::new(4096);
    static FILE: AtomicUsize = AtomicUsize::new(0);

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

    fn protect(at: *mut u8, pages: usize, prot: c_int) {
        // SAFETY: the caller's own mapping.
        assert_eq!(unsafe { mprotect(at.cast(), pages * page(), prot) }, 0);
    }

    fn read(at: *const u8) -> u8 {
        // SAFETY: mapped, or filled by the SIGSEGV handler before the load is retried.
        unsafe { at.read_volatile() }
    }

    fn write(at: *mut u8, v: u8) {
        // SAFETY: mapped for writing.
        unsafe { at.write_volatile(v) }
    }

    /// Fills the faulting page from the guest's RAM file, as a fault on a guest page would be.
    extern "C" fn on_segv(_: c_int, info: *const u8, _: *mut u8) {
        // SAFETY: the kernel's siginfo; si_addr is at offset 16.
        let at = unsafe { info.add(16).cast::<usize>().read() } & !(page() - 1);
        map(at as *mut u8, 1, RW, SHARED | FIXED, FILE.load(Relaxed) as c_int, 0);
    }

    extern "C" fn on_sys(_: c_int, _: *const u8, context: *mut u8) {
        // SAFETY: the kernel's ucontext; X0 is the offset of the first register.
        unsafe { context.add(X0).cast::<u64>().write(ANSWER) }
    }

    fn handle(sig: c_int, f: extern "C" fn(c_int, *const u8, *mut u8)) {
        let act = SigAction { handler: f as usize, mask: [0; 16], flags: SA_SIGINFO, restorer: 0 };
        // SAFETY: a valid action for this signal.
        assert_eq!(unsafe { sigaction(sig, &act, ptr::null_mut()) }, 0);
    }

    fn call(nr: c_long) -> u64 {
        let out: u64;
        // SAFETY: a system call with no arguments.
        unsafe { asm!("svc #0", in("x8") nr, lateout("x0") out, options(nostack)) };
        out
    }

    /// Traps `getppid` of this thread and its children with SIGSYS. It can't be undone, so it runs last.
    fn trap_getppid() -> bool {
        let filter = [
            Filter { code: 0x20, jt: 0, jf: 0, k: 0 }, // load the call's number
            Filter { code: 0x15, jt: 0, jf: 1, k: SYS_GETPPID as u32 },
            Filter { code: 0x06, jt: 0, jf: 0, k: 0x0003_0000 }, // SECCOMP_RET_TRAP
            Filter { code: 0x06, jt: 0, jf: 0, k: 0x7fff_0000 }, // SECCOMP_RET_ALLOW
        ];
        let program = Program { len: filter.len() as u16, filter: filter.as_ptr() };
        // SAFETY: a filter the kernel copies.
        unsafe {
            prctl(PR_SET_NO_NEW_PRIVS, 1u64, 0u64, 0u64, 0u64) == 0
                && prctl(PR_SET_SECCOMP, 2u64, &program as *const Program, 0u64, 0u64) == 0
        }
    }

    fn timed(ops: usize, f: impl FnOnce()) -> f64 {
        let start = Instant::now();
        f();
        start.elapsed().as_nanos() as f64 / ops as f64
    }

    fn report(name: &str, mut arm: impl FnMut() -> f64) {
        arm();
        let mut v: Vec<f64> = (0..ROUNDS).map(|_| arm()).collect();
        v.sort_by(f64::total_cmp);
        println!("{name}\t{:.2}\t{:.2}\t{:.2}", v[ROUNDS / 2], v[0], v[ROUNDS - 1]);
    }

    fn futex(word: &AtomicU32, op: c_int, value: u32) {
        // SAFETY: the word lives as long as the call; no timeout.
        unsafe { syscall(SYS_FUTEX, word.as_ptr(), op, value, ptr::null::<u8>()) };
    }

    /// Hands a turn to another thread and waits for it back, `n` times: by spinning, or asleep in the kernel.
    fn hand_over(n: u32, sleep: bool) -> f64 {
        const WAIT: c_int = 128; // FUTEX_WAIT_PRIVATE
        const WAKE: c_int = 129;
        let turn = Arc::new(AtomicU32::new(0));
        let pass = move |turn: &AtomicU32, mine: u32| {
            let mut now = turn.load(Acquire);
            while now != mine {
                if sleep {
                    futex(turn, WAIT, now)
                } else {
                    spin_loop()
                }
                now = turn.load(Acquire);
            }
            turn.store(mine + 1, Release);
            if sleep {
                futex(turn, WAKE, 1);
            }
        };
        let other = turn.clone();
        let thread = std::thread::spawn(move || (0..n).for_each(|i| pass(&other, 2 * i + 1)));
        let ns = timed(n as usize, || {
            (0..n).for_each(|i| pass(&turn, 2 * i));
            while turn.load(Acquire) != 2 * n {
                spin_loop();
            }
        });
        thread.join().unwrap();
        ns
    }

    /// A process with `areas` separate mappings, each touched, forks and waits for its child to exit.
    fn forks(areas: usize) -> f64 {
        let base = map(ptr::null_mut(), areas * 2, NONE, PRIVATE | ANON, -1, 0);
        for i in 0..areas {
            let at = base.wrapping_add(2 * i * page());
            map(at, 1, RW, PRIVATE | ANON | FIXED, -1, 0);
            write(at, 1);
        }
        let ns = timed(20, || {
            for _ in 0..20 {
                // SAFETY: the child only exits.
                unsafe {
                    let child = fork();
                    if child == 0 {
                        _exit(0);
                    }
                    let mut status = 0;
                    assert_eq!(waitpid(child, &mut status, 0), child);
                }
            }
        });
        unmap(base, areas * 2);
        ns
    }

    const LOADS: usize = 1 << 20;
    /// Entries of the software TLB: a tag (the guest's page) and what to add to the guest's address.
    const ENTRIES: usize = 512;

    /// A cycle through `pages` pages, one cache line in each, at an offset that avoids set conflicts.
    fn chain(ram: *mut u8, pages: usize) -> u64 {
        let at = |i: usize| ram.wrapping_add((i % pages) * page() + (i % pages % 64) * 64);
        for i in 0..pages {
            // SAFETY: inside the mapping, 8-byte aligned.
            unsafe { at(i).cast::<u64>().write(at(i + 1) as u64) };
        }
        at(0) as u64
    }

    fn native_chase(start: u64, pages: usize) -> f64 {
        let mut p = start;
        let ns = timed(LOADS, || {
            for _ in 0..LOADS {
                // SAFETY: the chain holds only addresses inside the mapping.
                unsafe { asm!("ldr {p}, [{p}]", p = inout(reg) p, options(nostack, readonly)) };
            }
        });
        let _ = pages;
        black_box(p);
        ns
    }

    /// Each load as a translator would emit it, with no flags to save: index, compare, add.
    fn tlb_chase(start: u64, tlb: &[[u64; 2]]) -> f64 {
        let mut p = start;
        let mut missed = 0u64;
        let ns = timed(LOADS, || {
            for _ in 0..LOADS {
                // SAFETY: every page of the chain has an entry whose addend is zero.
                unsafe {
                    asm!(
                        "ubfx {i}, {p}, #{shift}, #9",
                        "add {i}, {t}, {i}, lsl #4",
                        "ldp {tag}, {add}, [{i}]",
                        "and {i}, {p}, {mask}",
                        "eor {i}, {i}, {tag}",
                        "cbnz {i}, 2f",
                        "ldr {p}, [{p}, {add}]",
                        "b 3f",
                        "2:",
                        "add {missed}, {missed}, #1",
                        "3:",
                        p = inout(reg) p,
                        t = in(reg) tlb.as_ptr(),
                        i = out(reg) _,
                        tag = out(reg) _,
                        add = out(reg) _,
                        missed = inout(reg) missed,
                        mask = in(reg) !(page() as u64 - 1),
                        shift = const 12,
                        options(nostack, readonly),
                    );
                }
            }
        });
        assert_eq!(missed, 0, "the TLB missed");
        black_box(p);
        ns
    }

    pub fn main() {
        // SAFETY: a plain query.
        PAGE.store(unsafe { sysconf(SC_PAGESIZE) } as usize, Relaxed);
        println!("# page size {}", page());
        println!("arm\tmedian_ns\tmin_ns\tmax_ns");

        const RAM: usize = 4096;
        // SAFETY: a new file in memory.
        let file = unsafe { memfd_create(c"ram".as_ptr(), 1) };
        assert!(file >= 0, "memfd_create");
        // SAFETY: the file just made.
        assert_eq!(unsafe { ftruncate(file, (RAM * page()) as i64) }, 0);
        FILE.store(file as usize, Relaxed);

        const N: usize = 100_000;
        report("syscall, not trapped", || {
            timed(N, || {
                (0..N).for_each(|_| {
                    black_box(call(SYS_GETPID));
                })
            })
        });
        report("hand-over to a spinning thread and back", || hand_over(100_000, false));
        report("hand-over to a sleeping thread and back", || hand_over(10_000, true));

        handle(SIGSEGV, on_segv);
        report("page fault: SIGSEGV, map one page, retry", || {
            let at = map(ptr::null_mut(), 1000, NONE, PRIVATE | ANON, -1, 0);
            let ns = timed(1000, || {
                (0..1000).for_each(|i| {
                    black_box(read(at.wrapping_add(i * page())));
                })
            });
            unmap(at, 1000);
            ns
        });
        report("first touch of a page of a mapped file (no signal)", || {
            let at = map(ptr::null_mut(), 1000, RW, SHARED, file, 0);
            let ns = timed(1000, || {
                (0..1000).for_each(|i| {
                    black_box(read(at.wrapping_add(i * page())));
                })
            });
            unmap(at, 1000);
            ns
        });
        report("replace one mapped page and touch it", || {
            let at = map(ptr::null_mut(), 1, RW, SHARED, file, 0);
            let ns = timed(1000, || {
                (0..1000).for_each(|i| {
                    map(at, 1, RW, SHARED | FIXED, file, i % 2);
                    black_box(read(at));
                })
            });
            unmap(at, 1);
            ns
        });
        report("make a page read-only and writable again", || {
            let at = map(ptr::null_mut(), 1, RW, SHARED, file, 0);
            write(at, 1);
            let ns = timed(1000, || {
                (0..1000).for_each(|_| {
                    protect(at, 1, RO);
                    protect(at, 1, RW);
                })
            });
            unmap(at, 1);
            ns
        });
        report("another address space's worth: unmap 1024 pages and map them again", || {
            let at = map(ptr::null_mut(), 1024, NONE, PRIVATE | ANON, -1, 0);
            let ns = timed(20, || {
                (0..20).for_each(|_| {
                    for i in 0..1024 {
                        // Every other page, so the kernel can't merge them into one area.
                        map(at.wrapping_add(i * page()), 1, RW, SHARED | FIXED, file, (i * 2) % RAM);
                    }
                })
            });
            unmap(at, 1024);
            ns
        });
        report("fork, exit and wait, 16 areas", || forks(16));
        report("fork, exit and wait, 3000 areas", || forks(3000));

        for pages in [16, 256] {
            let ram = map(ptr::null_mut(), pages, RW, PRIVATE | ANON, -1, 0);
            let start = chain(ram, pages);
            let mut tlb = vec![[u64::MAX, 0]; ENTRIES];
            for i in 0..pages {
                let a = ram.wrapping_add(i * page()) as u64;
                // The index is bits 12 to 20 whatever the host's page size, as for a 4 KiB guest.
                tlb[(a >> 12) as usize % ENTRIES] = [a, 0];
            }
            if page() == 4096 {
                report(&format!("dependent load, native, {pages} pages"), || native_chase(start, pages));
                report(&format!("dependent load, software TLB, {pages} pages"), || tlb_chase(start, &tlb));
            }
            unmap(ram, pages);
        }

        handle(SIGSYS, on_sys);
        assert!(trap_getppid(), "seccomp: {}", std::io::Error::last_os_error());
        report("syscall trapped by seccomp, answered in the SIGSYS handler", || {
            timed(N, || (0..N).for_each(|_| assert_eq!(call(SYS_GETPPID), ANSWER)))
        });
        report("syscall, not trapped, with the filter installed", || {
            timed(N, || {
                (0..N).for_each(|_| {
                    black_box(call(SYS_GETPID));
                })
            })
        });
    }
}
