//! Measures how host memory mapped into a Hypervisor.framework VM can be given back to the host
//! (`phys_footprint`) and what the guest reads afterwards. Needs Apple silicon and the hypervisor
//! entitlement (cargo's runner signs test binaries). One VM per process, so run each test on its
//! own: `cargo test -p simee-emu-hvf --test discard_probe -- --ignored --nocapture --exact <name>` (or
//! `cargo nextest run --run-ignored only`, a process per test).
//!
//! 64 MiB, half written by the host and half by the guest, M-series, macOS 26 (2026-11-24):
//!
//! | discard                                   | footprint after  | guest reads | host reads | shared after |
//! |-------------------------------------------|------------------|-------------|------------|--------------|
//! | `madvise(MADV_DONTNEED)`                  | 66.1 -> 66.1 MiB | old data    | old data   | yes          |
//! | `madvise(MADV_FREE)`                      | 66.1 -> 66.1 MiB | old data    | old data   | yes          |
//! | `madvise(MADV_FREE_REUSABLE)`             | 66.1 -> 34.1 MiB | old data    | old data   | yes          |
//! | `mmap(MAP_FIXED)` alone                   | 66.1 -> 34.1 MiB | old data    | zeroes     | **no**       |
//! | `hv_vm_unmap` + `mmap(MAP_FIXED)` + `hv_vm_map` | 66.1 -> 2.0 MiB | zeroes | zeroes     | yes          |
//!
//! The last is `GuestRam::discard`: about 30-45 us per MiB, 0.6-0.8 ms for 32 MiB. Caveat: a
//! page both sides touched counts twice in `phys_footprint` (66 -> 98 MiB when the host reads the
//! guest-written half, with no discard at all).
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
#![allow(clippy::undocumented_unsafe_blocks, clippy::unwrap_used)]

use simee_emu_hvf::{Exit, GuestRam, HostRange, Reg, SysReg, Vcpu, Vm};

const DATA: u64 = 0x4000_0000;
const LEN: u64 = 64 << 20;
const CODE: u64 = 0x8000_0000;

fn footprint() -> u64 {
    simee_emu_hvf::phys_footprint().unwrap()
}

fn mib(b: u64) -> f64 {
    b as f64 / (1 << 20) as f64
}

struct Guest {
    vcpu: Vcpu,
    /// Keeps the code page mapped while the vCPU runs it.
    _code: GuestRam,
}

const HVC: u32 = 0xd400_0002;

impl Guest {
    /// A vCPU with the MMU on: an identity map of 1 GiB write-back blocks (with the MMU off the
    /// guest's data accesses are Device memory and bypass the cache the host wrote through).
    fn new(code: GuestRam) -> Guest {
        let vcpu = Vcpu::new().unwrap();
        let table = CODE + 0x1000;
        for gb in [DATA >> 30, CODE >> 30] {
            // Block descriptor: AF, inner shareable, AttrIndx 0, valid block.
            code.write(table + gb * 8, &((gb << 30) | 1 << 10 | 3 << 8 | 0b01).to_le_bytes()).unwrap();
        }
        vcpu.set_sys_reg(SysReg(0xc510), 0xff).unwrap(); // MAIR_EL1: attr0 normal WBWA
        vcpu.set_sys_reg(SysReg(0xc102), 25 | 1 << 8 | 1 << 10 | 3 << 12 | 1 << 23 | 2 << 32).unwrap(); // TCR_EL1
        vcpu.set_sys_reg(SysReg(0xc100), table).unwrap(); // TTBR0_EL1
        vcpu.set_sys_reg(SysReg::SCTLR_EL1, 0x30d0_0800 | 1 | 1 << 2 | 1 << 12).unwrap(); // M, C, I
        // Every program is written before the guest first runs: code written later can meet
        // stale lines the instruction cache (or its prefetcher) fetched already, and the guest
        // then executes zeroes and loops in its own exception vector.
        for (at, prog) in [(LOAD, &LOAD_PROG[..]), (STORE, &STORE_PROG[..]), (TOUCH, &TOUCH_PROG[..])] {
            let bytes: Vec<u8> = prog.iter().flat_map(|i| i.to_le_bytes()).collect();
            code.write(CODE + at, &bytes).unwrap();
        }
        Guest { vcpu, _code: code }
    }
    /// Runs the program at `CODE + at` until its `hvc`.
    fn run(&self, at: u64, x: &[(u32, u64)]) -> u64 {
        self.try_run(at, x).unwrap_or_else(|(syndrome, ipa)| panic!("expected hvc, got esr {syndrome:#x} ipa {ipa:#x}"))
    }
    /// [`Guest::run`], or the syndrome and address of the exit that came instead.
    fn try_run(&self, at: u64, x: &[(u32, u64)]) -> Result<u64, (u64, u64)> {
        self.vcpu.set_reg(Reg::PC, CODE + at).unwrap();
        self.vcpu.set_reg(Reg::CPSR, 0x3c5).unwrap();
        for &(r, v) in x {
            self.vcpu.set_reg(Reg::x(r), v).unwrap();
        }
        let t = std::time::Instant::now();
        loop {
            match self.vcpu.run().unwrap() {
                // The watchdog kicks every 250 ms; a short program that hasn't reached its hvc
                // after 2 s never will.
                Exit::Canceled if t.elapsed() > std::time::Duration::from_secs(2) => {
                    println!("  guest program at {:#x} (x0 {:#x}) HUNG: never reached hvc", CODE + at, x[0].1);
                    std::process::exit(2);
                }
                Exit::Canceled => {}
                Exit::Exception { syndrome, ipa, .. } => {
                    if syndrome >> 26 != 0x16 {
                        return Err((syndrome, ipa));
                    }
                    return Ok(self.vcpu.reg(Reg::x(1)).unwrap());
                }
                Exit::VtimerActivated => self.vcpu.set_vtimer_mask(false).unwrap(),
                e => panic!("{e:?}"),
            }
        }
    }
    fn load(&self, ipa: u64) -> u64 {
        self.run(LOAD, &[(0, ipa)])
    }
    fn store(&self, ipa: u64, v: u64) {
        self.run(STORE, &[(0, ipa), (2, v)]);
    }
    /// Stores `v + i` at the start of the `i`th 4 KiB page of `[start, end)`.
    fn touch(&self, start: u64, end: u64, v: u64) {
        self.run(TOUCH, &[(0, start), (2, v), (3, end), (4, PAGE)]);
    }
}

/// ldr x1, [x0]; hvc #0
const LOAD: u64 = 0;
const LOAD_PROG: [u32; 2] = [0xf940_0001, HVC];
/// str x2, [x0]; hvc #0
const STORE: u64 = 0x100;
const STORE_PROG: [u32; 2] = [0xf900_0002, HVC];
/// loop: str x2,[x0]; add x0,x0,x4; add x2,x2,#1; cmp x0,x3; b.ne loop; hvc #0
const TOUCH: u64 = 0x200;
const TOUCH_PROG: [u32; 6] = [0xf900_0002, 0x8b04_0000, 0x9100_0442, 0xeb03_001f, 0x54ff_ff81, HVC];

const PAGE: u64 = 4096;
const HOST_TAG: u64 = 0xab00_0000_0000;
const GUEST_TAG: u64 = 0xcd00_0000_0000;

fn host_word(ram: &GuestRam, ipa: u64) -> u64 {
    ram.read_u64(ipa).unwrap()
}

fn remap(ptr: *mut u8, len: usize) {
    let p = unsafe {
        libc::mmap(ptr.cast(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0)
    };
    assert_eq!(p.cast::<u8>(), ptr);
}

/// What a page reads after the discard: its own tag, zero, or something else.
#[derive(Default, Debug)]
struct Tally {
    own: usize,
    zero: usize,
    other: usize,
}

impl Tally {
    fn add(&mut self, got: u64, want: u64) {
        match got {
            g if g == want => self.own += 1,
            0 => self.zero += 1,
            _ => self.other += 1,
        }
    }
}

/// A VM with `LEN` bytes of data RAM at `DATA` and a vCPU to read and write it, kicked every
/// 250 ms so a guest access that never completes is reported instead of hanging the test.
fn setup() -> (Vm, GuestRam, Guest) {
    let vm = Vm::new().unwrap();
    let ram = GuestRam::new(DATA, LEN).unwrap();
    vm.map_ram(&ram).unwrap();
    let code = GuestRam::new(CODE, 0x4000).unwrap();
    vm.map_ram(&code).unwrap();
    let g = Guest::new(code);
    let kick = g.vcpu.handle();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            kick.kick();
        }
    });
    (vm, ram, g)
}

fn probe(name: &str, discard: impl FnOnce(&Vm, &GuestRam)) {
    let (vm, ram, g) = setup();
    let half = DATA + LEN / 2;
    let pages = LEN / PAGE;
    let tag = |i: u64| if i < pages / 2 { HOST_TAG + i } else { GUEST_TAG + (i - pages / 2) };

    let empty = footprint();
    // First half written by the host (every byte), second half by the guest (a word per page).
    let host = ram.host_range(DATA, LEN as usize).unwrap();
    unsafe { std::ptr::write_bytes(host.as_ptr(), 0xab, (LEN / 2) as usize) };
    for i in 0..pages / 2 {
        ram.write(DATA + i * PAGE, &tag(i).to_le_bytes()).unwrap();
    }
    g.touch(half, DATA + LEN, GUEST_TAG);
    for i in [0, pages / 2 - 1, pages / 2, pages - 1] {
        assert_eq!(g.load(DATA + i * PAGE), tag(i), "guest page {i} before");
        assert_eq!(host_word(&ram, DATA + i * PAGE), tag(i), "host page {i} before");
    }
    let before = footprint();
    let t = std::time::Instant::now();
    discard(&vm, &ram);
    let took = t.elapsed();
    let after = footprint();
    let (mut hv, mut gv) = (Tally::default(), Tally::default());
    for i in 0..pages {
        if i % 64 == 0 {
            gv.add(g.load(DATA + i * PAGE), tag(i));
        }
    }
    let after_guest_reads = footprint();
    for i in 0..pages {
        hv.add(host_word(&ram, DATA + i * PAGE), tag(i));
    }
    let after_host_reads = footprint();
    println!(
        "{name}: footprint empty {:.1}, touched {:.1}, after discard {:.1} MiB ({took:?}), after guest reads {:.1}, after host reads {:.1}; \
         guest view {gv:?}; host view {hv:?}",
        mib(empty),
        mib(before),
        mib(after),
        mib(after_guest_reads),
        mib(after_host_reads),
    );
    // Afterwards: a guest store must reach the host and a host store the guest.
    g.store(DATA + 0x10000, 0x1111);
    let guest_to_host = host_word(&ram, DATA + 0x10000) == 0x1111;
    ram.write(half + 0x10000, &0x2222u64.to_le_bytes()).unwrap();
    let host_to_guest = g.load(half + 0x10000) == 0x2222;
    // And the guest can write every page again.
    g.touch(DATA, DATA + LEN, 7);
    println!(
        "  guest store seen by host {guest_to_host}, host store seen by guest {host_to_guest}, guest rewrote all pages, footprint {:.1} MiB",
        mib(footprint())
    );
}

fn madvise(ram: &GuestRam, advice: libc::c_int) {
    let host = ram.host_range(ram.base(), ram.len() as usize).unwrap();
    assert_eq!(unsafe { libc::madvise(host.as_ptr().cast(), host.len(), advice) }, 0);
}

fn remap_all(ram: &GuestRam) {
    let host = ram.host_range(ram.base(), ram.len() as usize).unwrap();
    remap(host.as_ptr(), host.len());
}

#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_madv_dontneed() {
    probe("madvise(MADV_DONTNEED)", |_, ram| madvise(ram, libc::MADV_DONTNEED));
}

#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_madv_free_reusable() {
    probe("madvise(MADV_FREE_REUSABLE)", |_, ram| madvise(ram, libc::MADV_FREE_REUSABLE));
}

#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_madv_free() {
    probe("madvise(MADV_FREE)", |_, ram| madvise(ram, libc::MADV_FREE));
}

#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_mmap_fixed_only() {
    probe("mmap(MAP_FIXED) while hv-mapped", |_, ram| remap_all(ram));
}

#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_unmap_remap() {
    probe("hv_vm_unmap + mmap(MAP_FIXED) + hv_vm_map", |vm, ram| {
        Vm::unmap_raw(ram.base(), ram.len() as usize).unwrap();
        remap_all(ram);
        vm.map_ram(ram).unwrap();
    });
}

/// Baseline, no discard at all: the guest reads never-touched pages, then stores to them.
#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_guest_read_then_store_fresh_pages() {
    let (_vm, ram, g) = setup();
    for i in 0..64u64 {
        let a = DATA + i * (1 << 20);
        assert_eq!(g.load(a), 0);
        g.store(a, i + 1);
        assert_eq!(host_word(&ram, a), i + 1);
    }
    println!("fresh pages: 64 read-then-store pairs completed");
}

#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_madv_free_reusable_then_guest_store() {
    // Host-written pages the guest has only read, MADV_FREE_REUSABLE, then a guest store.
    let (_vm, ram, g) = setup();
    ram.write(DATA, &vec![0xab; LEN as usize]).unwrap();
    assert_eq!(g.load(DATA), 0xabab_abab_abab_abab); // the guest reads, never writes, before
    madvise(&ram, libc::MADV_FREE_REUSABLE);
    g.store(DATA + 0x10000, 0x1111);
    println!("MADV_FREE_REUSABLE then guest store: completed, host sees {:#x}", host_word(&ram, DATA + 0x10000));
}

/// The shipped primitive: `GuestRam::discard` on part of VM-mapped RAM releases the pages, both
/// views read zeroes, the rest is untouched and host and guest still share the memory.
#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn guest_ram_discard_in_a_vm() {
    let (_vm, ram, g) = setup();
    let pages = LEN / PAGE;
    let tag = |i: u64| HOST_TAG + i;
    for i in 0..pages {
        ram.write(DATA + i * PAGE, &tag(i).to_le_bytes()).unwrap();
    }
    g.touch(DATA, DATA + LEN, GUEST_TAG); // the guest has every page mapped at stage 2 too
    for i in 0..pages {
        ram.write(DATA + i * PAGE, &tag(i).to_le_bytes()).unwrap();
    }
    let touched = footprint();

    // A 1 MiB run starting 8 KiB into a granule: the partial granule at each end is kept.
    let t = std::time::Instant::now();
    let n = ram.discard(DATA + (16 << 20) + 0x2000, 1 << 20).unwrap();
    let one_mib = t.elapsed();
    assert_eq!(n, (1 << 20) - 0x4000);
    let (lo, hi) = (DATA + (16 << 20) + 0x4000, DATA + (17 << 20));
    for i in 0..pages {
        let a = DATA + i * PAGE;
        let want = if (lo..hi).contains(&a) { 0 } else { tag(i) };
        assert_eq!(g.load(a), want, "guest page {i}");
        assert_eq!(host_word(&ram, a), want, "host page {i}");
    }
    // Then 32 MiB in one call.
    let t = std::time::Instant::now();
    assert_eq!(ram.discard(DATA + (32 << 20), 32 << 20).unwrap(), 32 << 20);
    let big = t.elapsed();
    let after = footprint();
    assert_eq!(g.load(DATA + (40 << 20)), 0);
    assert_eq!(g.load(DATA + (31 << 20)), tag((31 << 20) / PAGE));

    // Shared again: each side sees the other's stores to discarded pages.
    g.store(DATA + (48 << 20), 0x1111);
    assert_eq!(host_word(&ram, DATA + (48 << 20)), 0x1111);
    ram.write(DATA + (50 << 20), &0x2222u64.to_le_bytes()).unwrap();
    assert_eq!(g.load(DATA + (50 << 20)), 0x2222);
    let released = touched.saturating_sub(after);
    println!(
        "GuestRam::discard: 1 MiB in {one_mib:?}, 32 MiB in {big:?}; footprint {:.1} -> {:.1} MiB ({:.1} MiB released)",
        mib(touched),
        mib(after),
        mib(released)
    );
    assert!(released >= 32 << 20, "released only {released} bytes");
}

/// `GuestRam::cover` on part of VM-mapped RAM, while a vCPU reads there: the guest sees the other
/// memory there and nowhere else, both ways, and this RAM again afterwards (#5317).
#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn guest_ram_cover_in_a_vm() {
    const AT: u64 = DATA + (16 << 20);
    const N: usize = 1 << 20;
    let (_vm, ram, g) = setup();
    for a in (DATA..DATA + LEN).step_by(PAGE as usize) {
        ram.write(a, &HOST_TAG.to_le_bytes()).unwrap();
    }
    let theirs = anonymous(None, N);
    tag(theirs, 0xbb);
    assert_eq!(ram.cover(AT, theirs).unwrap(), N as u64);
    assert_eq!([AT - PAGE, AT, AT + N as u64 - PAGE, AT + N as u64].map(|a| g.load(a)), [HOST_TAG, 0xbb, 0xbb, HOST_TAG]);
    g.store(AT + 8, 0x1234);
    // SAFETY: inside the live mapping.
    assert_eq!(unsafe { theirs.as_ptr().add(8).cast::<u64>().read_volatile() }, 0x1234);
    assert_eq!(host_word(&ram, AT), HOST_TAG, "the host still reaches the RAM");
    // Part of a page: the rest of it comes too.
    let other = anonymous(None, N);
    tag(other, 0xcc);
    // SAFETY: the start of a live mapping.
    let short = unsafe { HostRange::from_raw(other.as_ptr(), 10) };
    assert_eq!(ram.cover(AT, short).unwrap(), ram.granule());
    assert_eq!([AT, AT + ram.granule()].map(|a| g.load(a)), [0xcc, 0xbb]);
    // SAFETY: as above.
    let askew = unsafe { HostRange::from_raw(other.as_ptr().add(0x800), 0x1000) };
    assert!(ram.cover(AT, askew).is_err() && ram.cover(AT + 0x800, short).is_err() && ram.cover(DATA + LEN, short).is_err());
    ram.uncover(AT, N).unwrap();
    assert_eq!([AT, AT + ram.granule(), AT + N as u64 - PAGE].map(|a| g.load(a)), [HOST_TAG; 3]);
    // While it changes, a vCPU finds one, the other or nothing, and then it may try again.
    let done = std::sync::atomic::AtomicBool::new(false);
    let mut missed = 0;
    let t = std::time::Instant::now();
    std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..2000 {
                ram.cover(AT, theirs).unwrap();
                ram.uncover(AT, N).unwrap();
            }
            done.store(true, std::sync::atomic::Ordering::Release);
        });
        while !done.load(std::sync::atomic::Ordering::Acquire) {
            match g.try_run(LOAD, &[(0, AT)]) {
                Ok(v) => assert!(v == HOST_TAG || v == 0xbb, "{v:#x}"),
                Err((esr, _)) => {
                    assert_eq!(esr & 0x3c, 0x04, "a translation fault: {esr:#x}");
                    assert!(ram.guest_reaches(AT));
                    missed += 1;
                }
            }
        }
    });
    println!("GuestRam::cover and uncover: {:?} for {} MiB; {missed} loads found nothing", t.elapsed() / 2000, N >> 20);
    // Metal's memory, which the renderer has.
    // SAFETY: no preconditions.
    let device = unsafe { MTLCreateSystemDefaultDevice() };
    let (buffer, host) = metal_buffer(device, N);
    tag(host, 0xdd);
    ram.cover(AT, host).unwrap();
    assert_eq!(g.load(AT), 0xdd);
    metal_release(buffer);
    assert_eq!(g.load(AT), 0xdd, "its pages stay while the guest has them");
    ram.uncover(AT, N).unwrap();
    assert_eq!(g.load(AT), HOST_TAG);
}

/// Why `GuestRam::cover` isn't for memory from `malloc`: after the free, the guest sees what the next
/// owner of the same address writes.
#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn guest_ram_cover_with_malloc_memory_in_a_vm() {
    const AT: u64 = DATA + (16 << 20);
    const N: usize = 256 << 10;
    let (_vm, ram, g) = setup();
    ram.write(AT, &HOST_TAG.to_le_bytes()).unwrap();
    let take = || {
        let mut p = std::ptr::null_mut();
        // SAFETY: a valid out pointer, a power of two and a size that is a multiple of it.
        assert_eq!(unsafe { libc::posix_memalign(&mut p, 0x4000, N) }, 0);
        p
    };
    let first = take();
    // SAFETY: the allocation just made, of N bytes.
    let host = unsafe { HostRange::from_raw(first.cast(), N) };
    tag(host, 0xaa);
    ram.cover(AT, host).unwrap();
    assert_eq!(g.load(AT), 0xaa);
    // SAFETY: allocated above and freed once.
    unsafe { libc::free(first) };
    let mut others = Vec::new();
    let again = (0..256).any(|_| {
        others.push(take());
        others.last() == Some(&first)
    });
    assert!(again, "malloc gave out another address each time, so this run shows nothing");
    // SAFETY: a live allocation of N bytes.
    tag(unsafe { HostRange::from_raw(first.cast(), N) }, 0xee);
    assert_eq!(g.load(AT), 0xee, "the guest has the next owner's memory");
    ram.uncover(AT, N).unwrap();
    assert_eq!(g.load(AT), HOST_TAG);
    for p in others {
        // SAFETY: each allocated above and freed once.
        unsafe { libc::free(p) };
    }
}

/// Where the `probe_host_pages` tests map memory that isn't the VM's own: past `DATA`'s, in the
/// guest's identity map.
const BLOB: u64 = DATA + (128 << 20);

/// Fresh anonymous host memory, at `near` if given and nothing has taken that address since.
fn anonymous(near: Option<*mut u8>, len: usize) -> HostRange {
    let addr = near.unwrap_or(std::ptr::null_mut());
    // SAFETY: a new mapping; without MAP_FIXED the address is a hint, and nothing is replaced.
    let p = unsafe { libc::mmap(addr.cast(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
    assert_ne!(p, libc::MAP_FAILED);
    // SAFETY: just mapped; each test says when it goes.
    unsafe { HostRange::from_raw(p.cast(), len) }
}

/// Writes `v` at the start of each 4 KiB page of `host`.
fn tag(host: HostRange, v: u64) {
    for i in (0..host.len()).step_by(PAGE as usize) {
        // SAFETY: inside a live mapping of the caller's, and aligned.
        unsafe { host.as_ptr().add(i).cast::<u64>().write_volatile(v) };
    }
}

/// What the guest reads at each 4 KiB page of `len` bytes at `BLOB`, each answer once.
fn guest_reads(g: &Guest, len: usize) -> std::collections::BTreeSet<String> {
    let read = |at| g.try_run(LOAD, &[(0, at)]).map_or_else(|(esr, _)| format!("exit, class {:#x}", esr >> 26), |v| format!("{v:#x}"));
    (BLOB..BLOB + len as u64).step_by(PAGE as usize).map(read).collect()
}

/// #5056: the host unmaps memory the guest still has, then maps other memory at its address.
#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_host_pages_unmapped() {
    const N: usize = 1 << 20;
    let (_vm, _ram, g) = setup();
    let host = anonymous(None, N);
    tag(host, 0xaa);
    Vm::map_raw(host, BLOB).unwrap();
    println!("mapped: guest reads {:?}", guest_reads(&g, N));
    // SAFETY: the test's own mapping, which only the VM still has.
    assert_eq!(unsafe { libc::munmap(host.as_ptr().cast(), N) }, 0);
    println!("after munmap: guest reads {:?}", guest_reads(&g, N));
    let other = anonymous(Some(host.as_ptr()), N);
    tag(other, 0xbb);
    let same = other.as_ptr() == host.as_ptr();
    println!("after other memory was made (at the same address: {same}): guest reads {:?}", guest_reads(&g, N));
    println!("unmap: {:?}, again: {:?}", Vm::unmap_raw(BLOB, N), Vm::unmap_raw(BLOB, N));
    println!("after the unmap: guest reads {:?}", guest_reads(&g, N));
}

/// #5056: what a refused `hv_vm_map` leaves, and what a second map over the first does.
#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_host_pages_half_there() {
    const N: usize = 1 << 20;
    let (_vm, _ram, g) = setup();
    let host = anonymous(None, N);
    tag(host, 0xaa);
    // SAFETY: the second half of the test's own mapping, which nothing uses.
    assert_eq!(unsafe { libc::munmap(host.as_ptr().add(N / 2).cast(), N / 2) }, 0);
    println!("map with half the host range gone: {:?}", Vm::map_raw(host, BLOB));
    println!("guest reads {:?}", guest_reads(&g, N));
    println!("unmap: {:?}", Vm::unmap_raw(BLOB, N));
    let (one, two) = (anonymous(None, N), anonymous(None, N));
    tag(one, 1);
    tag(two, 2);
    println!("map: {:?}, over it: {:?}", Vm::map_raw(one, BLOB), Vm::map_raw(two, BLOB));
    println!("guest reads {:?}", guest_reads(&g, N));
}

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> *mut libc::c_void;
}

#[link(name = "objc")]
unsafe extern "C" {
    fn sel_registerName(name: *const libc::c_char) -> *const libc::c_void;
    fn objc_msgSend();
}

/// A shared `MTLBuffer` and its contents: what a host-visible allocation is under MoltenVK.
fn metal_buffer(device: *mut libc::c_void, len: usize) -> (*mut libc::c_void, HostRange) {
    type New = unsafe extern "C" fn(*mut libc::c_void, *const libc::c_void, usize, usize) -> *mut libc::c_void;
    type Contents = unsafe extern "C" fn(*mut libc::c_void, *const libc::c_void) -> *mut u8;
    // SAFETY: `newBufferWithLength:options:` (MTLStorageModeShared is 0) and `contents`, called with
    // their own signatures on a live device and the buffer it made.
    unsafe {
        let new: New = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let contents: Contents = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let buffer = new(device, sel_registerName(c"newBufferWithLength:options:".as_ptr()), len, 0);
        assert!(!buffer.is_null(), "no Metal buffer");
        let at = contents(buffer, sel_registerName(c"contents".as_ptr()));
        (buffer, HostRange::from_raw(at, len))
    }
}

fn metal_release(object: *mut libc::c_void) {
    // SAFETY: `release` on an object the test owns and doesn't use again.
    unsafe {
        let release: unsafe extern "C" fn(*mut libc::c_void, *const libc::c_void) =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        release(object, sel_registerName(c"release".as_ptr()));
    }
}

/// #5056: a Metal buffer goes while the guest has it, and new ones of its size are made and written:
/// whether the guest's pages are the old buffer's still, or a new one's.
#[test]
#[ignore = "needs Apple silicon, its GPU and the hypervisor entitlement"]
fn probe_host_pages_of_a_metal_buffer() {
    let (_vm, _ram, g) = setup();
    // SAFETY: no preconditions.
    let device = unsafe { MTLCreateSystemDefaultDevice() };
    assert!(!device.is_null(), "no Metal device");
    for len in [16 << 10, 64 << 10, 1 << 20, 16 << 20] {
        let (buffer, host) = metal_buffer(device, len);
        tag(host, 0xaa);
        if let Err(e) = Vm::map_raw(host, BLOB) {
            println!("{} KiB: not mappable at {:p}: {e}", len >> 10, host.as_ptr());
            metal_release(buffer);
            continue;
        }
        let before = guest_reads(&g, len);
        metal_release(buffer);
        let gone = guest_reads(&g, len);
        let others: Vec<_> = (0..32).map(|_| metal_buffer(device, len)).collect();
        others.iter().for_each(|&(_, h)| tag(h, 0xbb));
        let same = others.iter().any(|&(_, h)| h.as_ptr() == host.as_ptr());
        let after = guest_reads(&g, len);
        println!(
            "{} KiB: guest reads {before:?}; released {gone:?}; 32 new ones written {after:?} (one at its address: {same})",
            len >> 10
        );
        Vm::unmap_raw(BLOB, len).unwrap();
        others.into_iter().for_each(|(b, _)| metal_release(b));
    }
}

/// #5219: how a software Vulkan driver's memory reaches the guest. The renderer makes shared memory, the
/// VM gets another mapping of it, and the renderer's own goes: the guest has the old contents still, whatever
/// is made next, up to the page its blob ends in and nothing past the unmap.
#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn shared_memory_stays_the_guests_until_the_unmap() {
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
    let (vm, _ram, g) = setup();
    let make = |len: usize, v: u64| {
        let name = c"/simee-test-5219";
        // SAFETY: a NUL-terminated name, gone again at once; the descriptor is this test's.
        let fd = unsafe {
            let fd = libc::shm_open(name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600 as libc::c_uint);
            assert!(fd >= 0, "{}", std::io::Error::last_os_error());
            libc::shm_unlink(name.as_ptr());
            OwnedFd::from_raw_fd(fd)
        };
        // SAFETY: a size for the test's own descriptor.
        assert_eq!(unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) }, 0);
        let theirs = GuestRam::map_shared(0, len as u64, fd.as_fd(), 0).unwrap();
        tag(theirs.host_range(0, len).unwrap(), v);
        (fd, theirs)
    };
    let granule = (vm.granule_kib() as usize) << 10;
    for len in [16 << 10, 1 << 20, 16 << 20] {
        let (fd, theirs) = make(len, 0xaa);
        let ours = GuestRam::map_shared(0, len as u64, fd.as_fd(), 0).unwrap();
        // The blob ends a granule before its memory does.
        let blob = if len > granule { len - granule } else { len };
        Vm::map_raw(ours.host_range(0, blob).unwrap(), BLOB).unwrap();
        drop((fd, theirs));
        let others: Vec<_> = (0..32).map(|_| make(len, 0xbb)).collect();
        assert_eq!(guest_reads(&g, blob), ["0xaa".to_string()].into(), "{len:#x}");
        let end = BLOB + blob as u64;
        assert!(g.try_run(LOAD, &[(0, end)]).is_err(), "{len:#x}: past its end");
        drop(others);
        Vm::unmap_raw(BLOB, blob).unwrap();
        drop(ours);
        assert!(g.try_run(LOAD, &[(0, BLOB)]).is_err(), "{len:#x}: after the unmap");
    }
}

/// System-wide anonymous pages in bytes (`vm_stat`'s "Anonymous pages"): what the host's RAM
/// really holds for every process, against which one process's counters can be checked.
fn host_anonymous() -> u64 {
    let out = std::process::Command::new("vm_stat").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let page: u64 = text.split("page size of ").nth(1).and_then(|s| s.split(' ').next()).unwrap().parse().unwrap();
    let line = text.lines().find(|l| l.starts_with("Anonymous pages:")).unwrap();
    line.trim_start_matches("Anonymous pages:").trim().trim_end_matches('.').parse::<u64>().unwrap() * page
}

/// This process's resident size as `ps` reports it (what #997 measured).
fn rss() -> u64 {
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse::<u64>().unwrap() * 1024
}

/// #997: is the double count of a page both sides touched only in the process's counters, or
/// does the host hold the page twice? 1 GiB the host writes, then the guest writes a word in each
/// 4 KiB page; each process counter and the host's anonymous pages are read after each step.
#[test]
#[ignore = "needs Apple silicon and the hypervisor entitlement"]
fn probe_double_count_host_and_guest_touched() {
    const BIG: u64 = 1 << 30;
    let vm = Vm::new().unwrap();
    let ram = GuestRam::new(DATA, BIG).unwrap();
    vm.map_ram(&ram).unwrap();
    let code = GuestRam::new(CODE, 0x4000).unwrap();
    vm.map_ram(&code).unwrap();
    let g = Guest::new(code);
    let kick = g.vcpu.handle();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            kick.kick();
        }
    });
    let read = |step: &str| {
        let (f, r, h) = (footprint(), rss(), host_anonymous());
        println!("{step}: footprint {:.0} MiB, rss {:.0} MiB, host anonymous {:.0} MiB", mib(f), mib(r), mib(h));
        (f, r, h)
    };
    let a = read("empty");
    let host = ram.host_range(DATA, BIG as usize).unwrap();
    unsafe { std::ptr::write_bytes(host.as_ptr(), 0xab, BIG as usize) };
    let b = read("host wrote 1 GiB");
    g.touch(DATA, DATA + BIG, GUEST_TAG);
    let c = read("guest wrote a word per page");
    let d = |x: u64, y: u64| mib(y) - mib(x);
    println!(
        "deltas, host write: footprint {:+.0}, rss {:+.0}, host {:+.0}; guest write after it: footprint {:+.0}, rss {:+.0}, host {:+.0} MiB",
        d(a.0, b.0),
        d(a.1, b.1),
        d(a.2, b.2),
        d(b.0, c.0),
        d(b.1, c.1),
        d(b.2, c.2)
    );
    drop(vm);
}
