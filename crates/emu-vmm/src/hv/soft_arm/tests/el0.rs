//! A guest of a few pages: a kernel that sets up translation and a GIC, and a user program that is
//! mapped, remapped, unmapped, refused, preempted and makes system calls. What it says is the same
//! interpreted and, on arm64 Linux, run natively (#6234).
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// The guest's kernel: pieces at offsets from its entry.
const KERNEL: &[(u64, &[u32])] = &[
    (
        0x0,
        &[
            0xd2a10001, 0x52800262, 0xb9000022, 0x12800002, 0xb9008422, 0x52802002, 0xb9010422, 0xd2a10141, 0xb900143f, 0x91404021,
            0x12800002, 0xb9008022, 0x52a10002, 0xb9010022, 0xd28000e2, 0xd518cca2, 0xd2801e02, 0xd5184602, 0xd2800022, 0xd518cce2,
            0xd2801fe1, 0xd518a201, 0xd2800321, 0xf2a01001, 0xf2c00041, 0xd5182041, 0xd2a80201, 0xf2e00021, 0xd5182001, 0x10003c61,
            0xd518c001, 0xd2800041, 0xd518e101, 0xd2a00601, 0xd5181041, 0xd5033fdf, 0xd5381001, 0xb2400021, 0xd5181001, 0xd5033fdf,
            0xd518401f, 0xd2a00201, 0xd5184021, 0xd53be040, 0xd69f03e0,
        ],
    ),
    (0xc00, &[0xd5385209, 0xd35afd2a, 0xf100555f, 0x54001fa0, 0xf100915f, 0x540023a0, 0xd2800b00, 0x14000130]),
    (0xc80, &[0xd538cc09, 0xd51be33f, 0xd2800920, 0x14000114]),
    (
        0x1000,
        &[
            0xf100051f, 0x54000100, 0xf100091f, 0x54000120, 0xf1000d1f, 0x54000280, 0xf100111f, 0x540004e0, 0xd69f03e0, 0xd2a1200b,
            0x39000160, 0xd69f03e0, 0xd2a8020b, 0xf285010b, 0xd2a8044c, 0xf281e86c, 0xf2e00c0c, 0xf900016c, 0xd5033a9f, 0xd280202d,
            0xf2e0002d, 0xd508832d, 0xd5033b9f, 0xd5033fdf, 0xd69f03e0, 0xd2a8020b, 0xf285010b, 0xf900017f, 0xd5033a9f, 0xd2e0002d,
            0xd508834d, 0xd5033b9f, 0xd5033fdf, 0xd69f03e0, 0x927e0d2b, 0xd2800a00, 0xf100317f, 0x540000a0, 0xd28008c0, 0xf100117f,
            0x54000040, 0xd28007e0, 0xd538402c, 0x9100118c, 0xd518402c, 0x17ffffdc, 0xd2a8060b, 0xf940016b, 0xb50000cb, 0xd53be00b,
            0xd347fd6b, 0xd51be30b, 0xd280002b, 0xd51be32b, 0xd69f03e0, 0xd2a1200b, 0x39000160, 0xd2b08000, 0xf2800100, 0xd4000002,
        ],
    ),
];
/// The guest's user program.
const USER: &[u32] = &[
    0xd53be041, 0xeb00003f, 0x54000523, 0xd2800a82, 0xd51bd042, 0xd2820013, 0xf2a00213, 0xd2800c22, 0xf9000262, 0xf9400260, 0xd2800028,
    0xd4000001, 0x1e601008, 0xd2800048, 0xd4000001, 0xf9400260, 0xd2800028, 0xd4000001, 0xd2800068, 0xd4000001, 0xf9400260, 0xd2840014,
    0xf2a00214, 0xf9400280, 0xd2800028, 0xd4000001, 0xf9000282, 0xd2800c95, 0xd2800008, 0xd4000001, 0xf10006b5, 0x54ffffa1, 0x1e682908,
    0x9e780100, 0x9100c000, 0xd2800028, 0xd4000001, 0xd53bd040, 0xd2800028, 0xd4000001, 0xd2800088, 0xd4000001, 0x14000000, 0xd2800ae0,
    0xd2800028, 0xd4000001, 0x17fffffc,
];

/// Table and page descriptor bits: valid, AF, inner shareable, not global, EL0, read only, and
/// never executed by EL0 or EL1.
const TABLE: u64 = 3;
const PAGE: u64 = 3 | 1 << 10 | 3 << 8 | 1 << 11;
const BLOCK: u64 = 1 | 1 << 10 | 3 << 8;
const EL0: u64 = 1 << 6;
const READ_ONLY: u64 = 1 << 7;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;

/// The user program's pages, and the flag that says who ends its last loop.
const L1: u64 = RAM + 0x10_0000;
const L2: u64 = RAM + 0x10_1000;
const L3: u64 = RAM + 0x10_2000;
const CODE: u64 = RAM + 0x20_0000;
const DATA: u64 = RAM + 0x21_0000;
const OTHER: u64 = RAM + 0x22_0000;
const FIXED: u64 = RAM + 0x23_0000;
const DEVICE_LINE: u64 = RAM + 0x30_0000;

/// What the program says on the device: `a` written and read back, `b` from the page its address
/// is moved to, `F` for the fault once it is unmapped, `r` read from a read only page and `P` for
/// the fault of writing it, `4` from a vector register kept across every stop, `T` from
/// `TPIDR_EL0`, and `I` for the interrupt that ends its loop.
const SAYS: &str = "abFrP4TI";

/// The user program's translation: the tables, its code and data pages, and the words they hold.
fn tables(ram: &GuestRam) {
    let put = |at: u64, value: u64| ram.write_u64(at, value).expect("in RAM");
    put(L1, L2 | TABLE);
    put(L1 + 8, RAM | BLOCK | UXN);
    put(L2, L3 | TABLE);
    for device_at in [DIST, DEVICE] {
        put(L2 + 8 * (device_at >> 21), device_at | BLOCK | UXN | PXN);
    }
    put(L3 + 8 * 0x100, CODE | PAGE | EL0 | READ_ONLY | PXN);
    put(L3 + 8 * 0x101, DATA | PAGE | EL0 | UXN | PXN);
    put(L3 + 8 * 0x102, FIXED | PAGE | EL0 | READ_ONLY | UXN | PXN);
    put(OTHER, u64::from(b'b'));
    put(FIXED, u64::from(b'r'));
}

fn run(native: Option<Options>, device_line: bool) -> String {
    run_as(native, device_line, false)
}

/// [`run`], and with `storm` a thread that, all the while, tells vCPU 0 that others have broadcast invalidations
/// (`Vcpu::shot`) and wakes its wait, as a stream of them would.
fn run_as(native: Option<Options>, device_line: bool, storm: bool) -> String {
    let hv = Arc::new(Hypervisor::with(native, 1));
    let ram = hv.guest_ram(RAM, 8 << 20).expect("ram");
    hv.map_ram(&ram);
    hv.create_gic(DIST, REDIST);
    let device = Written::default();
    let written = device.0.clone();
    let mut bus = Bus::new();
    bus.insert(DEVICE, 0x1000, Arc::new(device));
    let cpus = Arc::new(Cpus::new(bus, 1, hv.clone()));
    let words = |at: u64, words: &[u32]| {
        for (i, word) in words.iter().enumerate() {
            ram.write_u32(at + 4 * i as u64, *word).expect("in RAM");
        }
    };
    for (at, piece) in KERNEL {
        words(RAM + at, piece);
    }
    words(CODE, USER);
    tables(&ram);
    let put = |at: u64, value: u64| ram.write_u64(at, value).expect("in RAM");
    put(DEVICE_LINE, u64::from(device_line));
    let line = device_line.then(|| hv.spi(40));
    let said = written.clone();
    let raise = line.map(|line| {
        std::thread::spawn(move || {
            // Once the program is in its loop, or soon is.
            while !said.lock().expect("written").ends_with(b"T") {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(20));
            line.set(true);
        })
    });
    let stop = Arc::new(AtomicBool::new(false));
    let stormy = storm.then(|| {
        let (hv, stop) = (hv.clone(), stop.clone());
        std::thread::spawn(move || {
            let vcpu = &hv.shared.vcpus[0];
            while !stop.load(Ordering::SeqCst) {
                vcpu.shot.store(true, Ordering::SeqCst);
                vcpu.nudge.post();
                std::hint::spin_loop();
            }
        })
    });
    let threads = hv.start_vcpus(&cpus, RAM, 0).expect("started");
    let stopped = cpus.wait_stop(Duration::from_secs(60));
    if stopped.is_none() {
        cpus.request_stop(StopReason::Fault("the guest didn't end".into()));
    }
    for thread in threads {
        thread.join().expect("the vCPU");
    }
    stop.store(true, Ordering::SeqCst);
    if let Some(stormy) = stormy {
        stormy.join().expect("the storm");
    }
    let said = String::from_utf8_lossy(&written.lock().expect("written")).into_owned();
    assert_eq!(stopped, Some(StopReason::PowerOff), "after {said:?}");
    if let Some(raise) = raise {
        raise.join().expect("the device");
    }
    said
}

#[test]
fn a_user_program_runs_interpreted() {
    assert_eq!(run(None, false), SAYS);
    assert_eq!(run(None, true), SAYS);
}

/// The same natively, spinning and sleeping: a timer and a device's line each interrupt the
/// running stub.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[test]
fn a_user_program_runs_natively_as_it_does_interpreted() {
    for spin in [0, 20_000] {
        for device_line in [false, true] {
            assert_eq!(run(Some(Options { spin, ..Options::default() }), device_line), SAYS, "spin {spin}, device line {device_line}");
        }
    }
}

/// A vCPU with no seed makes each stub as it did before, and a seed that can't fork makes the vCPU fall back to that.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[test]
fn a_user_program_runs_natively_with_no_seed_and_with_a_seed_that_fails() {
    use std::sync::atomic::Ordering;

    assert_eq!(run(Some(Options { seed: false, ..Options::default() }), false), SAYS, "no seed");
    let before = super::native_el0::tests::FALLBACKS.load(Ordering::SeqCst);
    super::native_el0::tests::BREAK_SEED.store(true, Ordering::SeqCst);
    let said = run(Some(Options::default()), false);
    super::native_el0::tests::BREAK_SEED.store(false, Ordering::SeqCst);
    assert_eq!(said, SAYS, "a seed that is dead when it is asked to fork");
    assert!(super::native_el0::tests::FALLBACKS.load(Ordering::SeqCst) > before, "the fork failed and the stub was spawned");
}

/// vCPU 0, with its MMU off: turns vCPU 1 on, waits until the user program there has counted to 1000, takes away the
/// page it counts in and broadcasts the `TLBI`, and after its `DSB` says `O` if the count stands still for a while and
/// `X` if it does not. (Assembled from the `.s` in the comment below `UNMAP_CPU1`.)
const UNMAP_CPU0: &[u32] = &[
    0xd2b88000, 0xf2800060, 0xd2800021, 0xd2a80002, 0xf2804002, 0xd2800003, 0xd4000002, 0xd2a80425, 0xf94000a6, 0xf10fa0df, 0x54ffffc3,
    0xd2a80207, 0xf2850107, 0xf90000ff, 0xd5033a9f, 0xd2802028, 0xd5088368, 0xd5033b9f, 0xf94000a9, 0xd281a80a, 0xf2a0006a, 0xf100054a,
    0x54ffffe1, 0xf94000ab, 0xeb0b013f, 0x528009ec, 0x52800b0d, 0x1a8d018c, 0xd2a12001, 0x3900002c, 0xd2b08000, 0xf2800100, 0xd4000002,
];
/// vCPU 1: the translation of the other guest, and EL0 at `CODE`'s address; its exceptions go to `b .`.
const UNMAP_CPU1: &[u32] = &[
    0xd2801fe1, 0xd518a201, 0xd2800321, 0xf2a01001, 0xf2c00041, 0xd5182041, 0xd2a80201, 0xf2e00021, 0xd5182001, 0xd2a80001, 0xf2810001,
    0xd518c001, 0xd2a00601, 0xd5181041, 0xd5033fdf, 0xd5381001, 0xb2400021, 0xd5181001, 0xd5033fdf, 0xd518401f, 0xd2a00201, 0xd5184021,
    0xd69f03e0,
];
/// The user program of vCPU 1: count in the word at `0x101000`, for ever.
const COUNTING: &[u32] = &[0xd2820013, 0xf2a00213, 0xd2800002, 0x91000442, 0xf9000262, 0x17fffffe];

/// Two vCPUs: one takes away the page the other's user program writes to, then checks that no write lands.
fn run_unmap(native: Option<Options>) -> String {
    let hv = Arc::new(Hypervisor::with(native, 2));
    let ram = hv.guest_ram(RAM, 8 << 20).expect("ram");
    hv.map_ram(&ram);
    hv.create_gic(DIST, REDIST);
    let device = Written::default();
    let written = device.0.clone();
    let mut bus = Bus::new();
    bus.insert(DEVICE, 0x1000, Arc::new(device));
    let cpus = Arc::new(Cpus::new(bus, 2, hv.clone()));
    let words = |at: u64, words: &[u32]| {
        for (i, word) in words.iter().enumerate() {
            ram.write_u32(at + 4 * i as u64, *word).expect("in RAM");
        }
    };
    words(RAM, UNMAP_CPU0);
    words(RAM + 0x200, UNMAP_CPU1);
    // The vectors of vCPU 1, at the address `VBAR_EL1` is given: each entry loops.
    words(RAM + 0x800, &[0x1400_0000; 512]);
    words(CODE, COUNTING);
    tables(&ram);
    let threads = hv.start_vcpus(&cpus, RAM, 0).expect("started");
    let stopped = cpus.wait_stop(Duration::from_secs(60));
    if stopped.is_none() {
        cpus.request_stop(StopReason::Fault("the guest didn't end".into()));
    }
    for thread in threads {
        thread.join().expect("the vCPU");
    }
    let said = String::from_utf8_lossy(&written.lock().expect("written")).into_owned();
    assert_eq!(stopped, Some(StopReason::PowerOff), "after {said:?}");
    said
}

#[test]
fn no_write_lands_after_the_barrier_that_follows_an_unmap_interpreted() {
    assert_eq!(run_unmap(None), "O");
}

/// The same natively, as it is served under the running thread and as it is served by stopping it.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[test]
fn no_write_lands_after_the_barrier_that_follows_an_unmap() {
    for live in [true, false] {
        assert_eq!(run_unmap(Some(Options { live, ..Options::default() })), "O", "serving under the running thread: {live}");
    }
}

/// A stream of invalidations' wakes must not keep a timer from interrupting the running user program. With no spinning
/// each wait looks at its wake after a system call or two, by when the stream has posted again: every wait ends as woken.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[test]
fn a_stream_of_wakes_does_not_keep_the_timer_from_firing() {
    assert_eq!(run_as(Some(Options { spin: 0, ..Options::default() }), false, true), SAYS);
}
