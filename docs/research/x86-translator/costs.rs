//! What the choices in docs/design/x86-translator.md cost on an x86-64 Linux host: a guest load through an inline software
//! TLB and through pages mapped into the host's address space, a mapping change, a SIGSEGV round
//! trip, a process switch, and the ways from one translated block to the next. Each arm is the
//! machine code a translator would emit, written by hand.
//!
//!   rustc -O --edition 2024 costs.rs && ./costs > costs.tsv
//!
//! One file with no dependencies. It runs every arm once a round, in turn, and prints the median,
//! least and greatest of the rounds in nanoseconds, and the median in cycles of a dependent add
//! (`cyc`). It stops where an arm's answer is wrong.
//! `.github/workflows/x86-translator-lab.yml` runs it; docs/research/x86-translator.md has results.
#![cfg_attr(not(all(target_arch = "x86_64", target_os = "linux")), allow(dead_code, unused_imports))]

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn main() {
    eprintln!("costs: x86-64 Linux only");
    std::process::exit(2);
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn main() {
    lab::main();
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
mod lab {
    use std::arch::asm;
    use std::ffi::{c_int, c_long, c_void};
    use std::hint::black_box;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
    use std::time::{Duration, Instant};

    unsafe extern "C" {
        fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> c_int;
        fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
        fn memfd_create(name: *const i8, flags: u32) -> c_int;
        fn ftruncate(fd: c_int, len: i64) -> c_int;
        fn sigaction(sig: c_int, act: *const SigAction, old: *mut SigAction) -> c_int;
        fn syscall(n: c_long, ...) -> c_long;
        fn getauxval(kind: u64) -> u64;
    }

    /// glibc's `struct sigaction` on x86-64.
    #[repr(C)]
    struct SigAction {
        handler: usize,
        mask: [u64; 16],
        flags: c_int,
        restorer: usize,
    }

    const RW: c_int = 3;
    const RO: c_int = 1;
    const NONE: c_int = 0;
    const SHARED: c_int = 0x01;
    const PRIVATE: c_int = 0x02;
    const FIXED: c_int = 0x10;
    const ANON: c_int = 0x20;
    const NORESERVE: c_int = 0x4000;
    const POPULATE: c_int = 0x8000;
    const SIGSEGV: c_int = 11;
    const SIGUSR1: c_int = 10;
    const SA_SIGINFO: c_int = 4;
    /// Offset of the general registers in `ucontext_t`, and RIP's index in them.
    const GREGS: usize = 40;
    const RIP: usize = 16;
    const SYS_GETPID: c_long = 39;
    const SYS_ARCH_PRCTL: c_long = 158;
    const SYS_GETTID: c_long = 186;
    const SYS_FUTEX: c_long = 202;
    const SYS_TGKILL: c_long = 234;
    const SYS_MEMBARRIER: c_long = 324;
    const ARCH_SET_GS: c_long = 0x1001;

    const PAGE: usize = 4096;
    /// Guest RAM, in pages.
    const RAM_PAGES: usize = 16384;
    /// Where the test's guest addresses start: like an Android library, far above the window.
    const GVA: u64 = 0x7100_0000_0000;

    /// Offsets in the per-vCPU area GS points at (and `r11`, for the arm that spends a register).
    const SAVE_RAX: usize = 0x40;
    const SAVE_FLAGS: usize = 0x48;
    const SITE_TAG: usize = 0x80;
    const SITE_HOST: usize = 0x88;
    const REQUEST: usize = 0xc0;
    const LINK_ID: usize = 0x100;
    const RANGE_LOW: usize = 0x180;
    const RANGE_LEN: usize = 0x188;
    const RANGE_HOST: usize = 0x190;
    /// Eight pointers to code, for the jumps that go through one.
    const SLOTS: usize = 0x1c0;
    const TLB: usize = 0x1000;
    /// Of an entry: the read tag is at 0, the write tag at 8.
    const HOST_OF: usize = 16;
    const AREA: usize = TLB + 2048 * 32;

    fn check(ok: bool, what: &str) {
        if !ok {
            eprintln!("costs: {what}: {}", std::io::Error::last_os_error());
            std::process::exit(1);
        }
    }

    fn map(addr: *mut u8, len: usize, prot: c_int, flags: c_int, fd: c_int, off: usize) -> *mut u8 {
        // SAFETY: MAP_FIXED callers pass ranges inside a reservation this program made.
        let p = unsafe { mmap(addr.cast(), len, prot, flags, fd, off as i64) };
        check(p as isize != -1, "mmap");
        p.cast()
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn permutation(&mut self, n: usize) -> Vec<usize> {
            let mut v: Vec<usize> = (0..n).collect();
            for i in (1..n).rev() {
                v.swap(i, self.next() as usize % (i + 1));
            }
            v
        }
    }

    pub struct Lab {
        fd: c_int,
        /// All of guest RAM, mapped in one piece.
        ram: *mut u8,
        /// Guest page `GVA + i` mapped at `window + i`, each its own mapping.
        window: *mut u8,
        /// Guest page number to RAM page number.
        frame: Vec<usize>,
        /// The per-vCPU area: state, then the TLB.
        area: *mut u8,
        fsgsbase: bool,
    }

    impl Lab {
        fn new() -> Lab {
            // SAFETY: plain system calls; the name is NUL-terminated.
            let fd = unsafe { memfd_create(c"guest-ram".as_ptr().cast(), 0) };
            check(fd >= 0, "memfd_create");
            // SAFETY: as above.
            check(unsafe { ftruncate(fd, (RAM_PAGES * PAGE) as i64) } == 0, "ftruncate");
            let ram = map(ptr::null_mut(), RAM_PAGES * PAGE, RW, SHARED | POPULATE, fd, 0);
            let frame = Rng(0x9e37_79b9_7f4a_7c15).permutation(RAM_PAGES);
            let window = map(ptr::null_mut(), RAM_PAGES * PAGE, NONE, PRIVATE | ANON | NORESERVE, -1, 0);
            for (i, f) in frame.iter().enumerate().take(4096) {
                map(window.wrapping_add(i * PAGE), PAGE, RW, SHARED | FIXED | POPULATE, fd, f * PAGE);
            }
            let area = map(ptr::null_mut(), AREA, RW, PRIVATE | ANON | POPULATE, -1, 0);
            // SAFETY: nothing else in this process uses GS on x86-64 Linux.
            check(unsafe { syscall(SYS_ARCH_PRCTL, ARCH_SET_GS, area) } == 0, "ARCH_SET_GS");
            // SAFETY: reads the auxiliary vector (AT_HWCAP2).
            let fsgsbase = unsafe { getauxval(26) } & 2 != 0;
            Lab { fd, ram, window, frame, area, fsgsbase }
        }

        fn page(&self, guest: usize) -> *mut u8 {
            self.ram.wrapping_add(self.frame[guest] * PAGE)
        }

        fn put(&self, at: usize, v: u64) {
            // SAFETY: `at` is an aligned offset inside the area.
            unsafe { self.area.add(at).cast::<u64>().write_volatile(v) }
        }

        /// Fills the TLB of `entries` with guest pages `0..n`.
        fn fill_tlb(&self, entries: usize, n: usize) {
            for i in 0..entries {
                self.put(TLB + i * 32, u64::MAX);
            }
            for i in 0..n {
                let at = TLB + (i % entries) * 32;
                self.put(at, GVA + (i * PAGE) as u64);
                self.put(at + HOST_OF, self.page(i) as u64);
            }
        }

        /// A cycle through `n` guest pages, `per_page` nodes each, in random order. `addr` turns
        /// a guest page and offset into what the nodes hold. Returns the first node.
        fn cycle(&self, n: usize, per_page: usize, addr: impl Fn(usize, usize) -> u64) -> u64 {
            let order = Rng(42).permutation(n * per_page);
            let node = |k: usize| {
                let (page, slot) = (k / per_page, k % per_page);
                (page, ((page * 7 + slot * 5) % 64) * 64)
            };
            for (i, &k) in order.iter().enumerate() {
                let (page, off) = node(k);
                let (next, next_off) = node(order[(i + 1) % order.len()]);
                // SAFETY: `off` is in the page, which is guest RAM.
                unsafe { self.page(page).add(off).cast::<u64>().write_volatile(addr(next, next_off)) }
            }
            let (page, off) = node(order[0]);
            addr(page, off)
        }
    }

    fn guest(page: usize, off: usize) -> u64 {
        GVA + (page * PAGE + off) as u64
    }

    const CHASE: u64 = 400_000;

    /// A loop of dependent loads, four copies of `$body` an iteration. `rdx` is the guest address,
    /// `rax` a guest register the arm has to keep, `r8` and `r9` the translator's scratch.
    macro_rules! chase {
        ($start:expr, $base:expr, $area:expr, $body:expr $(, $name:ident = const $v:expr)*) => {{
            let mut p: u64 = $start;
            let t = Instant::now();
            // SAFETY: the loads follow a cycle of nodes in guest RAM; a TLB miss leaves through 9,
            // with address 0.
            unsafe {
                asm!(
                    "2:", $body, $body, $body, $body,
                    "dec rcx", "jnz 2b", "jmp 8f",
                    "9:", "xor edx, edx",
                    "8:",
                    $($name = const $v,)*
                    inout("rcx") CHASE / 4 => _, inout("rdx") p, inout("rax") 5u64 => _,
                    out("r8") _, out("r9") _, in("r10") $base, in("r11") $area,
                );
            }
            let ns = t.elapsed().as_nanos() as f64 / CHASE as f64;
            assert!(p != 0, "a TLB miss in an arm that only hits");
            black_box(p);
            ns
        }};
    }

    /// Eight independent loads from each cache line of `$pages` pages; `$body` holds all eight.
    /// `rsi` is the guest pointer, the sum goes to `rax`.
    macro_rules! stream {
        ($pages:expr, $start:expr, $base:expr, $body:expr $(, $name:ident = const $v:expr)*) => {{
            const PASSES: usize = 12;
            let (mut sum, mut missed) = (0u64, 0u64);
            let t = Instant::now();
            for _ in 0..PASSES {
                for page in 0..$pages {
                    // SAFETY: 64 cache lines of one page of guest RAM.
                    unsafe {
                        asm!(
                            "2:", $body, "add rsi, 64", "dec rcx", "jnz 2b", "jmp 8f",
                            "9:", "mov edx, 1",
                            "8:",
                            $($name = const $v,)*
                            inout("rcx") 64u64 => _, inout("rsi") $start(page) => _, inout("rax") sum, inout("rdx") missed,
                            out("r8") _, out("r9") _, in("r10") $base,
                        );
                    }
                }
            }
            let ns = t.elapsed().as_nanos() as f64 / (PASSES * $pages * 512) as f64;
            assert!(missed == 0, "a TLB miss in an arm that only hits");
            (ns, sum)
        }};
    }

    /// One cycle: a chain of dependent adds.
    fn cycle_ns() -> f64 {
        let t = Instant::now();
        // SAFETY: registers only.
        unsafe {
            asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b",
                 inout("rcx") 20_000u64 => _, inout("rax") 0u64 => _, in("rdx") 1u64);
        }
        t.elapsed().as_nanos() as f64 / 2_000_000.0
    }

    #[derive(Default)]
    struct Table(Vec<(&'static str, String, Vec<f64>)>);
    impl Table {
        fn add(&mut self, group: &'static str, arm: impl Into<String>, ns: f64) {
            let arm = arm.into();
            match self.0.iter_mut().find(|r| r.0 == group && r.1 == arm) {
                Some(r) => r.2.push(ns),
                None => self.0.push((group, arm, vec![ns])),
            }
        }
    }

    macro_rules! tlb_chase {
        ($lab:expr, $start:expr, $mask:literal) => {
            chase!($start, 0u64, 0u64, concat!(
                "mov r8, rdx\n mov r9, rdx\n shr r9, 7\n and r9d, ", $mask, "\n",
                "xor r8, gs:[r9 + {tlb}]\n cmp r8, 4088\n ja 9f\n",
                "mov r9, gs:[r9 + {host}]\n mov rdx, [r8 + r9]\n"),
                tlb = const TLB, host = const TLB + HOST_OF)
        };
    }

    fn loads(lab: &Lab, t: &mut Table) {
        let native = |p: usize, o: usize| lab.page(p) as u64 + o as u64;
        let shift = (lab.window as u64).wrapping_sub(GVA);
        for (pages, per_page) in [(1usize, 64usize), (16, 8), (200, 4), (1500, 2)] {
            let on = |what: &str| format!("{what}, {pages} pages");
            let p = lab.cycle(pages, per_page, native);
            t.add("load latency", on("native"), chase!(p, 0u64, 0u64, "mov rdx, [rdx]\n"));
            let p = lab.cycle(pages, per_page, guest);
            t.add("load latency", on("mapped, base register"), chase!(p, shift, 0u64, "mov rdx, [r10 + rdx]\n"));
            t.add(
                "load latency",
                on("mapped, base register and range check"),
                chase!(p, lab.window, 0u64,
                    "mov r8, rdx\n sub r8, gs:[{lo}]\n cmp r8, gs:[{len}]\n ja 9f\n mov rdx, [r10 + r8]\n",
                    lo = const RANGE_LOW, len = const RANGE_LEN),
            );
            t.add(
                "load latency",
                on("one range for the kernel's direct map, in GS"),
                chase!(p, 0u64, 0u64,
                    "mov r8, rdx\n sub r8, gs:[{lo}]\n cmp r8, gs:[{len}]\n ja 9f\n add r8, gs:[{host}]\n mov rdx, [r8]\n",
                    lo = const RANGE_LOW, len = const RANGE_LEN, host = const RANGE_HOST),
            );
            if pages <= 256 {
                lab.fill_tlb(256, pages);
                t.add("load latency", on("TLB of 256, in GS"), tlb_chase!(lab, p, "0x1fe0"));
                t.add(
                    "load latency",
                    on("TLB of 256, in a register"),
                    chase!(p, 0u64, lab.area, concat!(
                        "mov r8, rdx\n mov r9, rdx\n shr r9, 7\n and r9d, 0x1fe0\n",
                        "xor r8, [r11 + r9 + {tlb}]\n cmp r8, 4088\n ja 9f\n",
                        "mov r9, [r11 + r9 + {host}]\n mov rdx, [r8 + r9]\n"),
                        tlb = const TLB, host = const TLB + HOST_OF),
                );
                t.add(
                    "load latency",
                    on("TLB of 256, flags saved"),
                    chase!(p, 0u64, 0u64, concat!(
                        "mov gs:[{rax}], rax\n lahf\n seto al\n mov gs:[{flags}], rax\n",
                        "mov r8, rdx\n mov r9, rdx\n shr r9, 7\n and r9d, 0x1fe0\n",
                        "xor r8, gs:[r9 + {tlb}]\n cmp r8, 4088\n ja 9f\n",
                        "mov r9, gs:[r9 + {host}]\n",
                        "mov rax, gs:[{flags}]\n add al, 0x7f\n sahf\n mov rax, gs:[{rax}]\n mov rdx, [r8 + r9]\n"),
                        tlb = const TLB, host = const TLB + HOST_OF, rax = const SAVE_RAX, flags = const SAVE_FLAGS),
                );
            }
            lab.fill_tlb(2048, pages);
            t.add("load latency", on("TLB of 2048, in GS"), tlb_chase!(lab, p, "0xffe0"));
            if pages == 1 {
                lab.put(SITE_TAG, GVA);
                lab.put(SITE_HOST, lab.page(0) as u64);
                t.add(
                    "load latency",
                    on("one entry kept for the instruction"),
                    chase!(p, 0u64, 0u64, concat!(
                        "mov r8, rdx\n xor r8, gs:[{tag}]\n cmp r8, 4088\n ja 9f\n",
                        "add r8, gs:[{host}]\n mov rdx, [r8]\n"),
                        tag = const SITE_TAG, host = const SITE_HOST),
                );
            }
        }
    }

    fn streams(lab: &Lab, t: &mut Table) {
        // The chases left pointers in RAM; the sums must agree between arms, whatever they are.
        let shift = (lab.window as u64).wrapping_sub(GVA);
        for pages in [16usize, 200] {
            let on = |what: &str| format!("{what}, {pages} pages");
            let at = |p: usize| guest(p, 0);
            lab.fill_tlb(256, pages);
            let native = stream!(pages, |p| lab.page(p), 0u64, ".irp d,0,8,16,24,32,40,48,56\n add rax, [rsi + \\d]\n .endr");
            let mapped = stream!(pages, at, shift, ".irp d,0,8,16,24,32,40,48,56\n add rax, [r10 + rsi + \\d]\n .endr");
            let each = stream!(pages, at, 0u64, concat!(
                ".irp d,0,8,16,24,32,40,48,56\n",
                "lea r8, [rsi + \\d]\n mov r9, r8\n shr r9, 7\n and r9d, 0x1fe0\n",
                "xor r8, gs:[r9 + {tlb}]\n cmp r8, 4088\n ja 9f\n",
                "mov r9, gs:[r9 + {host}]\n add rax, [r8 + r9]\n .endr"),
                tlb = const TLB, host = const TLB + HOST_OF);
            let saved = stream!(pages, at, 0u64, concat!(
                ".irp d,0,8,16,24,32,40,48,56\n",
                "mov gs:[{rax}], rax\n lahf\n seto al\n mov gs:[{flags}], rax\n",
                "lea r8, [rsi + \\d]\n mov r9, r8\n shr r9, 7\n and r9d, 0x1fe0\n",
                "xor r8, gs:[r9 + {tlb}]\n cmp r8, 4088\n ja 9f\n",
                "mov r9, gs:[r9 + {host}]\n",
                "mov rax, gs:[{flags}]\n add al, 0x7f\n sahf\n mov rax, gs:[{rax}]\n add rax, [r8 + r9]\n .endr"),
                tlb = const TLB, host = const TLB + HOST_OF, rax = const SAVE_RAX, flags = const SAVE_FLAGS);
            // One check for the eight: `r9` becomes host minus guest for the page `rsi` points into.
            let once = stream!(pages, at, 0u64, concat!(
                "mov r8, rsi\n mov r9, rsi\n shr r9, 7\n and r9d, 0x1fe0\n",
                "xor r8, gs:[r9 + {tlb}]\n cmp r8, 4032\n ja 9f\n",
                "mov r9, gs:[r9 + {host}]\n add r9, r8\n sub r9, rsi\n",
                ".irp d,0,8,16,24,32,40,48,56\n add rax, [rsi + r9 + \\d]\n .endr"),
                tlb = const TLB, host = const TLB + HOST_OF);
            assert!(
                native.1 == mapped.1 && native.1 == each.1 && native.1 == saved.1 && native.1 == once.1,
                "the arms read different bytes"
            );
            t.add("8 loads from a line, per load", on("native"), native.0);
            t.add("8 loads from a line, per load", on("mapped, base register"), mapped.0);
            t.add("8 loads from a line, per load", on("TLB, a check each"), each.0);
            t.add("8 loads from a line, per load", on("TLB, a check each, flags saved"), saved.0);
            t.add("8 loads from a line, per load", on("TLB, one check for the line"), once.0);
        }
    }

    /// Runs `f` while `n` other threads keep reading a page of the window, so a mapping change has
    /// to interrupt their CPUs.
    fn beside(lab: &Lab, n: usize, f: impl FnOnce()) {
        let stop = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicUsize::new(0));
        let quiet = lab.window.wrapping_add(4000 * PAGE) as usize;
        let threads: Vec<_> = (0..n)
            .map(|_| {
                let (stop, ready) = (stop.clone(), ready.clone());
                std::thread::spawn(move || {
                    ready.fetch_add(1, SeqCst);
                    while !stop.load(Relaxed) {
                        // SAFETY: a page of the window the tests leave mapped.
                        black_box(unsafe { (quiet as *const u64).read_volatile() });
                    }
                })
            })
            .collect();
        while ready.load(SeqCst) < n {
            std::hint::spin_loop();
        }
        f();
        stop.store(true, SeqCst);
        for th in threads {
            let _ = th.join();
        }
    }

    fn per(n: usize, mut f: impl FnMut(usize)) -> f64 {
        let t = Instant::now();
        for i in 0..n {
            f(i);
        }
        t.elapsed().as_nanos() as f64 / n as f64
    }

    /// The window's pages from here on are free for mapping tests.
    const SPARE: usize = 4100;
    const SPARES: usize = 512;

    fn unmap_spares(lab: &Lab) {
        map(lab.window.wrapping_add(SPARE * PAGE), SPARES * PAGE, NONE, PRIVATE | ANON | NORESERVE | FIXED, -1, 0);
    }

    fn mapping(lab: &Lab, t: &mut Table) {
        let at = |i: usize| lab.window.wrapping_add((SPARE + i) * PAGE);
        let touch = |i: usize| {
            // SAFETY: `at(i)` is mapped to guest RAM when this is called.
            black_box(unsafe { at(i).read_volatile() });
        };
        let remap = |i: usize, extra: c_int| {
            map(at(i), PAGE, RW, SHARED | FIXED | extra, lab.fd, lab.frame[SPARE + i] * PAGE);
        };
        let protect = |i: usize, prot: c_int| {
            // SAFETY: a page of the window.
            check(unsafe { mprotect(at(i).cast(), PAGE, prot) } == 0, "mprotect");
        };
        for others in [0usize, 3] {
            let on = |what: &str| if others == 0 { what.to_string() } else { format!("{what}, {others} threads running") };
            beside(lab, others, || {
                let map_touch = |i: usize| {
                    remap(i, 0);
                    touch(i);
                };
                t.add("mapping change", on("map a page and touch it"), per(SPARES, map_touch));
                t.add("mapping change", on("replace a mapped page and touch it"), per(SPARES, map_touch));
                t.add("mapping change", on("replace a mapped page, populated"), per(SPARES, |i| remap(i, POPULATE)));
                t.add("mapping change", on("make a page read-only"), per(SPARES, |i| protect(i, RO)));
                t.add("mapping change", on("make it writable again"), per(SPARES, |i| protect(i, RW)));
                t.add(
                    "mapping change",
                    on("unmap a page"),
                    per(SPARES, |i| {
                        map(at(i), PAGE, NONE, PRIVATE | ANON | NORESERVE | FIXED, -1, 0);
                    }),
                );
                t.add(
                    "process switch",
                    on("unmap a window and map 128 pages again"),
                    per(8, |_| {
                        unmap_spares(lab);
                        for i in 0..128 {
                            remap(i, POPULATE);
                        }
                    }),
                );
                unmap_spares(lab);
            });
        }
    }

    /// How many single-page mappings a process may have, and what the last ones cost.
    fn mappings_limit(lab: &Lab) -> (usize, f64) {
        let pages = 140_000usize;
        let space = map(ptr::null_mut(), pages * PAGE, NONE, PRIVATE | ANON | NORESERVE, -1, 0);
        let (mut n, mut last) = (0, 0.0);
        let mut t = Instant::now();
        while n < pages {
            // Every second frame, so no two neighbors merge.
            let frame = (n * 2 + n / (RAM_PAGES / 2)) % RAM_PAGES;
            // SAFETY: inside the reservation above.
            let p = unsafe { mmap(space.wrapping_add(n * PAGE).cast(), PAGE, RW, SHARED | FIXED, lab.fd, (frame * PAGE) as i64) };
            if p as isize == -1 {
                break;
            }
            n += 1;
            if n % 5000 == 0 {
                last = t.elapsed().as_nanos() as f64 / 5000.0;
                t = Instant::now();
            }
        }
        // SAFETY: the reservation, with everything mapped over it.
        check(unsafe { munmap(space.cast(), pages * PAGE) } == 0, "munmap");
        (n, last)
    }

    /// What the SIGSEGV handler does: 0 skips the load (3 bytes), 1 makes the page readable and
    /// retries, 2 maps the page and retries.
    static ON_FAULT: AtomicUsize = AtomicUsize::new(0);
    static FAULT_FD: AtomicI32 = AtomicI32::new(-1);
    static FAULTS: AtomicU64 = AtomicU64::new(0);
    static SIGNALED: AtomicU64 = AtomicU64::new(0);

    extern "C" fn on_segv(_: c_int, info: *mut u8, context: *mut u8) {
        FAULTS.fetch_add(1, Relaxed);
        // SAFETY: the kernel passes a valid siginfo_t (address at 16) and ucontext_t. The system
        // calls change the page this program faulted on by design.
        unsafe {
            let page = (info.add(16).cast::<u64>().read() & !0xfff) as *mut c_void;
            match ON_FAULT.load(Relaxed) {
                0 => *context.add(GREGS).cast::<u64>().add(RIP) += 3,
                1 => {
                    mprotect(page, PAGE, RO);
                }
                _ => {
                    mmap(page, PAGE, RW, SHARED | FIXED | POPULATE, FAULT_FD.load(Relaxed), 0);
                }
            }
        }
    }

    extern "C" fn on_usr1(_: c_int, _: *mut u8, _: *mut u8) {
        SIGNALED.store(rdtsc(), SeqCst);
    }

    fn rdtsc() -> u64 {
        // SAFETY: reads a counter.
        unsafe { std::arch::x86_64::_rdtsc() }
    }

    fn handle(sig: c_int, f: extern "C" fn(c_int, *mut u8, *mut u8)) {
        let act = SigAction { handler: f as usize, mask: [0; 16], flags: SA_SIGINFO, restorer: 0 };
        // SAFETY: a handler of the three-argument form, as SA_SIGINFO says.
        check(unsafe { sigaction(sig, &act, ptr::null_mut()) } == 0, "sigaction");
    }

    fn faults(lab: &Lab, t: &mut Table) {
        let at = |i: usize| lab.window.wrapping_add((SPARE + i) * PAGE);
        FAULT_FD.store(lab.fd, SeqCst);
        let load = |i: usize| {
            // SAFETY: a load the handler either skips (it is 3 bytes long) or makes succeed.
            unsafe { asm!("mov rax, [rcx]", in("rcx") at(i), out("rax") _) };
        };
        for (mode, what) in
            [(0, "SIGSEGV, resume after the load"), (1, "SIGSEGV, mprotect the page, retry"), (2, "SIGSEGV, map the page, retry")]
        {
            unmap_spares(lab);
            if mode == 1 {
                for i in 0..SPARES {
                    map(at(i), PAGE, NONE, SHARED | FIXED, lab.fd, lab.frame[SPARE + i] * PAGE);
                }
            }
            ON_FAULT.store(mode, SeqCst);
            let before = FAULTS.load(SeqCst);
            t.add("fault", what, per(SPARES, load));
            assert_eq!(FAULTS.load(SeqCst) - before, SPARES as u64, "{what}: faults");
        }
        unmap_spares(lab);
    }

    /// Four levels of guest page tables in a flat array, as in guest RAM.
    struct Tables {
        mem: Vec<u64>,
        next: usize,
    }
    impl Tables {
        fn new() -> Tables {
            Tables { mem: vec![0; 512 * 4096], next: 1 }
        }
        fn map(&mut self, va: u64, pa: u64) {
            let mut table = 0usize;
            for level in (1..4).rev() {
                let at = table * 512 + (va >> (12 + 9 * level)) as usize % 512;
                if self.mem[at] == 0 {
                    self.mem[at] = (self.next as u64) << 12 | 0x67;
                    self.next += 1;
                }
                table = (self.mem[at] >> 12) as usize;
            }
            self.mem[table * 512 + (va >> 12) as usize % 512] = pa | 0x67;
        }
        /// A walk for a user read, with the permission, large page and accessed bit checks.
        #[inline(never)]
        fn walk(&self, va: u64) -> Option<u64> {
            let (mut table, mut perms) = (0usize, 0x7u64);
            for level in (0..4).rev() {
                let e = *self.mem.get(table * 512 + (va >> (12 + 9 * level)) as usize % 512)?;
                perms &= e;
                if e & 1 == 0 || e & 0x20 == 0 || (level > 0 && e & 0x80 != 0) {
                    return None;
                }
                table = (e >> 12 & 0xf_ffff_ffff) as usize;
            }
            (perms & 0x4 != 0).then_some((table as u64) << 12)
        }
    }

    #[inline(never)]
    extern "C" fn helper(x: u64) -> u64 {
        black_box(x)
    }

    fn software(lab: &Lab, tables: &Tables, addresses: &[u64], t: &mut Table) {
        t.add(
            "TLB miss",
            "walk 4 levels and fill the entry, 1000 pages",
            per(addresses.len() * 20, |i| {
                let va = addresses[i % addresses.len()];
                let pa = tables.walk(va).expect("mapped");
                let at = TLB + ((va >> 7) as usize & 0x1fe0);
                lab.put(at, va);
                lab.put(at + 8, u64::MAX);
                lab.put(at + HOST_OF, lab.ram as u64 + pa);
            }),
        );
        let n = 100_000u64;
        let start = Instant::now();
        // SAFETY: saves what the C ABI lets the callee change to the area, calls, and restores it.
        unsafe {
            asm!(
                "2:",
                "mov gs:[0x200], rax\n mov gs:[0x208], rcx\n mov gs:[0x210], rdx\n mov gs:[0x218], rsi\n mov gs:[0x220], rdi",
                "mov gs:[0x228], r8\n mov gs:[0x230], r9\n mov gs:[0x238], r10\n mov gs:[0x240], r11",
                ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15\n movups gs:[0x300 + 16 * \\n], xmm\\n\n .endr",
                "stmxcsr gs:[0x280]",
                "mov edi, 1",
                "call {f}",
                "ldmxcsr gs:[0x280]",
                ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15\n movups xmm\\n, gs:[0x300 + 16 * \\n]\n .endr",
                "mov rax, gs:[0x200]\n mov rcx, gs:[0x208]\n mov rdx, gs:[0x210]\n mov rsi, gs:[0x218]\n mov rdi, gs:[0x220]",
                "mov r8, gs:[0x228]\n mov r9, gs:[0x230]\n mov r10, gs:[0x238]\n mov r11, gs:[0x240]",
                "dec r12",
                "jnz 2b",
                f = sym helper,
                inout("r12") n => _,
                clobber_abi("C"),
            );
        }
        t.add("call into Rust", "registers, 16 XMM and MXCSR saved and restored", start.elapsed().as_nanos() as f64 / n as f64);

        t.add(
            "process switch",
            "clear a TLB of 256 (8 KiB)",
            per(2000, |_| {
                // SAFETY: the TLB is inside the area.
                unsafe { ptr::write_bytes(lab.area.add(TLB), 0xff, 8192) };
                black_box(lab.area);
            }),
        );
        if lab.fsgsbase {
            let n = 400_000u64;
            let start = Instant::now();
            // SAFETY: rewrites GS with the value it has.
            unsafe {
                asm!("2:", "wrgsbase {a}", "mov {b}, gs:[0]", "dec rcx", "jnz 2b",
                     a = in(reg) lab.area, b = out(reg) _, inout("rcx") n => _);
            }
            t.add("process switch", "point GS at another TLB (wrgsbase)", start.elapsed().as_nanos() as f64 / n as f64);
        }
    }

    const BLOCKS: u64 = 400_000;

    /// A loop of eight blocks, each an add, a mask and `$exit` to the next; per block. In block n,
    /// `rdx` is n: the target an indirect jump there compares.
    macro_rules! blocks {
        ($exit:expr $(; before $before:expr;)? $(, $name:ident = const $v:expr)*) => {{
            let mut last = u64::MAX;
            let t = Instant::now();
            // SAFETY: registers, the area, and jumps between the labels below.
            unsafe {
                asm!(
                    $($before,)?
                    "2:",
                    ".irp n,0,1,2,3,4,5,6,7",
                    "add rax, 1", "mov edx, eax", "and edx, 7",
                    $exit,
                    ".endr",
                    "dec rcx", "jnz 2b", "jmp 8f",
                    "9:", "mov rax, 0",
                    "8:",
                    $($name = const $v,)*
                    inout("rcx") BLOCKS / 8 => _, inout("rax") last, out("rdx") _, out("r8") _,
                );
            }
            let ns = t.elapsed().as_nanos() as f64 / BLOCKS as f64;
            assert!(last == BLOCKS - 1, "a check failed in an arm that only passes");
            ns
        }};
    }

    fn dispatch(lab: &Lab, t: &mut Table) {
        lab.put(LINK_ID, 77);
        lab.put(REQUEST, 0);
        const NEXT: &str = "next block, per block";
        t.add(NEXT, "no jump (fall through)", blocks!(""));
        t.add(NEXT, "direct jump", blocks!("jmp 7f\n .byte 0x0f, 0x0b\n 7:"));
        t.add(
            NEXT,
            "jump through a pointer in memory",
            blocks!(
            "jmp gs:[{slots} + 8 * \\n]\n .byte 0x0f, 0x0b\n 60\\n\\():"; before ".irp n,0,1,2,3,4,5,6,7\n lea r8, [rip + 60\\n\\()f]\n mov gs:[{slots} + 8 * \\n], r8\n .endr";, slots = const SLOTS),
        );
        t.add(
            NEXT,
            "direct jump, page checked",
            blocks!(
            "cmp dword ptr gs:[{id}], 77\n jne 9f\n jmp 7f\n .byte 0x0f, 0x0b\n 7:", id = const LINK_ID),
        );
        t.add(
            NEXT,
            "direct jump, request polled",
            blocks!(
            "cmp dword ptr gs:[{req}], 0\n jne 9f\n jmp 7f\n .byte 0x0f, 0x0b\n 7:", req = const REQUEST),
        );
        // `jrcxz` tests without writing flags; `rcx`, a guest register, goes through `r8`.
        t.add(
            NEXT,
            "direct jump, request polled, flags kept",
            blocks!(
            "mov r8, rcx\n mov ecx, gs:[{req}]\n jrcxz 6f\n jmp 9f\n 6: mov rcx, r8\n jmp 7f\n .byte 0x0f, 0x0b\n 7:", req = const REQUEST),
        );
        t.add(NEXT, "direct jump, page checked, flags kept", blocks!(
            "mov r8, rcx\n mov ecx, gs:[{id}]\n lea rcx, [rcx - 77]\n jrcxz 6f\n jmp 9f\n 6: mov rcx, r8\n jmp 7f\n .byte 0x0f, 0x0b\n 7:", id = const LINK_ID));
        t.add(
            NEXT,
            "indirect jump, target and page compared in line",
            blocks!(
            "cmp rdx, \\n\n jne 9f\n cmp dword ptr gs:[{id}], 77\n jne 9f\n jmp 7f\n .byte 0x0f, 0x0b\n 7:", id = const LINK_ID),
        );
    }

    /// Calls to one function from eight places picked at random; per call and return. The callee
    /// runs `$inner` branches, so that with many the caller has left the branch history when it
    /// returns.
    macro_rules! returns {
        ($table:expr, $seq:expr, $inner:expr, $call:expr, $land:expr, $ret:expr) => {{
            let seq: &[u8] = $seq;
            let mut bad = 0u64;
            let t = Instant::now();
            // SAFETY: jumps between the labels below, through a table this fills with them. Calls
            // and returns pair up on the machine stack.
            unsafe {
                asm!(
                    ".irp n,0,1,2,3,4,5,6,7",
                    "lea r8, [rip + 50\\n\\()f]", "mov [r10 + 16 * \\n + 8], r8", "mov qword ptr [r10 + 16 * \\n], \\n",
                    "lea r8, [rip + 40\\n\\()f]", "mov [r10 + 8 * \\n + 128], r8",
                    ".endr",
                    "jmp 3f",
                    ".irp n,0,1,2,3,4,5,6,7",
                    "40\\n\\():", "mov r8d, \\n",
                    $call,
                    "50\\n\\():",
                    $land,
                    "jmp 3f",
                    ".endr",
                    "3:",
                    "dec rcx", "js 8f",
                    "movzx r9d, byte ptr [rsi + rcx]",
                    "jmp [r10 + 8 * r9 + 128]",
                    "4:",
                    "mov r11d, edi",
                    "5:", "dec r11d", "jnz 5b",
                    $ret,
                    "9:", "mov edx, 1",
                    "8:",
                    inout("rcx") seq.len() as u64 => _, in("rsi") seq.as_ptr(), in("rdi") $inner, inout("rdx") bad,
                    out("r8") _, out("r9") _, in("r10") $table, out("r11") _,
                );
            }
            let ns = t.elapsed().as_nanos() as f64 / seq.len() as f64;
            assert!(bad == 0, "a return went to the wrong place");
            ns
        }};
    }

    fn calls(lab: &Lab, seq: &[u8], t: &mut Table) {
        let table = lab.area.wrapping_add(0x800);
        for inner in [2u64, 200] {
            let on = |what: &str| format!("{what}, {inner} branches in the callee");
            t.add(
                "call and return",
                on("lookup and indirect jump"),
                returns!(
                    table,
                    seq,
                    inner,
                    "jmp 4f",
                    "",
                    "mov r9d, r8d\n and r9d, 7\n shl r9d, 4\n cmp r8, [r10 + r9]\n jne 9f\n jmp [r10 + r9 + 8]"
                ),
            );
            t.add(
                "call and return",
                on("host call and ret, address checked"),
                returns!(table, seq, inner, "call 4f", "cmp r8d, \\n\n jne 9f", "ret"),
            );
        }
    }

    fn futex(word: &AtomicU32, op: c_int, val: u32) {
        // SAFETY: a private futex on a live word (FUTEX_WAIT 0, FUTEX_WAKE 1), no timeout.
        unsafe { syscall(SYS_FUTEX, word.as_ptr(), op | 128, val, ptr::null::<u8>(), ptr::null::<u8>(), 0) };
    }

    const ASK: u32 = 1 << 30;

    /// Reaching a thread on another CPU; `tsc_ns` is a time stamp counter tick in ns.
    fn wakes(t: &mut Table, tsc_ns: f64) {
        let n = 200u32;
        let word = Arc::new(AtomicU32::new(0));
        let seen = Arc::new(AtomicU64::new(0));
        let tid = Arc::new(AtomicI32::new(0));
        let sleeper = {
            let (word, seen, tid) = (word.clone(), seen.clone(), tid.clone());
            std::thread::spawn(move || {
                // SAFETY: a system call with no arguments.
                tid.store(unsafe { syscall(SYS_GETTID) } as i32, SeqCst);
                for i in 0..n {
                    while word.load(SeqCst) == i {
                        futex(&word, 0, i);
                    }
                    seen.store(rdtsc(), SeqCst);
                }
                // Then it spins, for the arms that interrupt a running thread.
                loop {
                    match word.load(SeqCst) {
                        u32::MAX => break,
                        ASK => {
                            word.store(0, SeqCst);
                            seen.store(rdtsc(), SeqCst);
                        }
                        _ => {}
                    }
                }
            })
        };
        let wait = |cell: &AtomicU64, from: u64| {
            while cell.load(SeqCst) == 0 {
                std::hint::spin_loop();
            }
            cell.swap(0, SeqCst).saturating_sub(from)
        };
        let mut asleep = 0u64;
        for _ in 0..n {
            std::thread::sleep(Duration::from_micros(100));
            let from = rdtsc();
            word.fetch_add(1, SeqCst);
            futex(&word, 1, 1);
            asleep += wait(&seen, from);
        }
        let (mut polled, mut signaled) = (0u64, 0u64);
        for _ in 0..n {
            let from = rdtsc();
            word.store(ASK, SeqCst);
            polled += wait(&seen, from);
        }
        for _ in 0..n {
            let from = rdtsc();
            // SAFETY: signals this process's own thread, which has a handler for it.
            let r = unsafe { syscall(SYS_TGKILL, syscall(SYS_GETPID), c_long::from(tid.load(SeqCst)), c_long::from(SIGUSR1)) };
            check(r == 0, "tgkill");
            signaled += wait(&SIGNALED, from);
        }
        const REACH: &str = "reach another vCPU";
        for (what, ticks) in [("asleep, futex wake", asleep), ("running, polls a word", polled), ("running, signal", signaled)] {
            t.add(REACH, what, ticks as f64 / f64::from(n) * tsc_ns);
        }
        // SAFETY: registers this process for private expedited sync-core barriers.
        if unsafe { syscall(SYS_MEMBARRIER, 64 as c_long, 0 as c_long, 0 as c_long) } == 0 {
            t.add(
                REACH,
                "membarrier, serialize every running thread",
                per(200, |_| {
                    // SAFETY: issues one.
                    check(unsafe { syscall(SYS_MEMBARRIER, 32 as c_long, 0 as c_long, 0 as c_long) } == 0, "membarrier");
                }),
            );
        }
        word.store(u32::MAX, SeqCst);
        let _ = sleeper.join();
    }

    fn clock(t: &mut Table) {
        t.add(
            "clock",
            "rdtsc and add the offset",
            per(100_000, |i| {
                black_box(rdtsc().wrapping_add(i as u64));
            }),
        );
        t.add(
            "clock",
            "clock_gettime",
            per(100_000, |_| {
                black_box(Instant::now());
            }),
        );
    }

    pub fn main() {
        let rounds: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(9);
        let lab = Lab::new();
        lab.put(RANGE_LOW, GVA);
        lab.put(RANGE_LEN, (RAM_PAGES * PAGE) as u64);
        lab.put(RANGE_HOST, lab.window as u64);
        handle(SIGSEGV, on_segv);
        handle(SIGUSR1, on_usr1);
        let mut tables = Tables::new();
        let mut rng = Rng(7);
        let addresses: Vec<u64> = (0..1000u64)
            .map(|i| {
                // Sixteen areas of an address space, as libraries, heaps and stacks are.
                let va = 0x5000_0000_0000 + ((i % 16) << 34) + ((rng.next() % 600) << 12);
                tables.map(va, i << 12);
                va
            })
            .collect();
        let seq: Vec<u8> = (0..20_000).map(|_| (rng.next() >> 20) as u8 % 8).collect();
        let (ticks, wall) = (rdtsc(), Instant::now());
        std::thread::sleep(Duration::from_millis(50));
        let tsc_ns = wall.elapsed().as_nanos() as f64 / (rdtsc() - ticks) as f64;

        let mut t = Table::default();
        for round in 0..=rounds {
            // The first round warms up and doesn't count.
            let mut this = Table::default();
            this.add("one cycle", "a dependent add", cycle_ns());
            loads(&lab, &mut this);
            streams(&lab, &mut this);
            software(&lab, &tables, &addresses, &mut this);
            dispatch(&lab, &mut this);
            calls(&lab, &seq, &mut this);
            clock(&mut this);
            faults(&lab, &mut this);
            wakes(&mut this, tsc_ns);
            mapping(&lab, &mut this);
            if round > 0 {
                for (g, a, v) in this.0 {
                    t.add(g, a, v[0]);
                }
            }
        }
        let of = |v: &[f64]| {
            let mut v = v.to_vec();
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[0], v[v.len() - 1])
        };
        let cycle = of(&t.0[0].2).0;
        println!("group\tarm\tns\tcyc\tmin_ns\tmax_ns");
        for (g, a, v) in &t.0 {
            let (m, lo, hi) = of(v);
            println!("{g}\t{a}\t{m:.2}\t{:.1}\t{lo:.2}\t{hi:.2}", m / cycle);
        }
        let (n, last) = mappings_limit(&lab);
        println!("mapping limit\tsingle-page mappings before mmap fails\t{n}\t\t\t");
        println!("mapping limit\tns to add one near the limit\t{last:.0}\t\t\t");
        println!("host\tFSGSBASE usable\t{}\t\t\t", lab.fsgsbase);
        println!("host\tTSC ticks a ns\t{:.3}\t\t\t", 1.0 / tsc_ns);
    }
}
