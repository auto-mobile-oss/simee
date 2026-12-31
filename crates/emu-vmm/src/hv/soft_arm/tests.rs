use std::sync::Mutex;

use emu_a64cpu::Vector;
use emu_a64interp::{Env, Tlbi};

use super::smp::{Caches, Inbox};
use super::*;
use crate::bus::{Bus, MmioDevice};

mod el0;

const RAM: u64 = 0x4000_0000;
const DIST: u64 = 0x0800_0000;
const REDIST: u64 = 0x080a_0000;
const DEVICE: u64 = 0x0900_0000;

#[derive(Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl MmioDevice for Written {
    fn read(&self, _offset: u64, _data: &mut [u8]) {}

    fn write(&self, _offset: u64, data: &[u8]) {
        self.0.lock().expect("written").extend_from_slice(data);
    }
}

type Bytes = Arc<Mutex<Vec<u8>>>;

fn machine() -> (Arc<Hypervisor>, Arc<Cpus>, Arc<GuestRam>, Bytes) {
    machine_of(1)
}

fn machine_of(count: u32) -> (Arc<Hypervisor>, Arc<Cpus>, Arc<GuestRam>, Bytes) {
    let hv = Arc::new(Hypervisor::with(None, count));
    let ram = Arc::new(GuestRam::new(RAM, 1 << 20).expect("ram"));
    hv.map_ram(&ram);
    hv.create_gic(DIST, REDIST);
    let device = Written::default();
    let written = device.0.clone();
    let mut bus = Bus::new();
    bus.insert(DEVICE, 0x1000, Arc::new(device));
    let cpus = Arc::new(Cpus::new(bus, count as usize, hv.clone()));
    (hv, cpus, ram, written)
}

#[test]
fn a_program_writes_a_device_and_powers_off() {
    let (hv, cpus, ram, written) = machine();
    let program: [u32; 6] = [
        0xd2a1_2001, // movz x1, #0x900, lsl #16
        0x5280_0822, // movz w2, #'A'
        0x3900_0022, // strb w2, [x1]
        0xd2b0_8000, // movz x0, #0x8400, lsl #16
        0xf280_0100, // movk x0, #8: PSCI SYSTEM_OFF
        0xd400_0002, // hvc #0
    ];
    for (i, word) in program.iter().enumerate() {
        ram.write_u32(RAM + 4 * i as u64, *word).expect("in RAM");
    }
    for thread in hv.start_vcpus(&cpus, RAM, 0).expect("started") {
        thread.join().expect("the vCPU");
    }
    assert_eq!(cpus.wait_stop(Duration::ZERO), Some(StopReason::PowerOff));
    assert_eq!(*written.lock().expect("written"), b"A");
}

fn number(crm: u8, op2: u8) -> u16 {
    emu_a64cpu::reg::number(3, 0, 12, crm, op2)
}

/// Group 1 on, every priority admitted, and INTIDs 27 and 33 enabled.
fn enable(board: &mut Board<'_>) {
    let word = |board: &mut Board<'_>, at: u64, value: u32| assert!(board.write(at, &value.to_le_bytes()));
    word(board, DIST, 2);
    word(board, DIST + 0x84, !0);
    word(board, DIST + 0x104, 2);
    board.write(DIST + 0x6000 + 33 * 8, &0u64.to_le_bytes());
    word(board, REDIST + 0x14, 0);
    word(board, REDIST + 0x1_0080, !0);
    word(board, REDIST + 0x1_0100, 1 << 27);
    assert!(board.write_register(emu_a64cpu::reg::number(3, 0, 4, 6, 0), 0xf0));
    assert!(board.write_register(number(12, 7), 1));
}

#[test]
fn a_device_line_is_signaled_taken_and_ended() {
    let (hv, cpus, ..) = machine();
    let mut board = hv.board(0, &cpus, Clock::new(false), false);
    enable(&mut board);
    assert_eq!(board.sample().0, None);
    let line = hv.spi(33);
    line.set(true);
    assert_eq!(board.sample().0, Some(Vector::Irq));
    assert_eq!(board.read_register(number(12, 0)), Some(33), "ICC_IAR1_EL1");
    assert_eq!(board.sample().0, None, "active");
    line.set(false);
    assert!(board.write_register(number(12, 1), 33), "ICC_EOIR1_EL1");
    assert_eq!(board.sample().0, None);
}

#[test]
fn the_virtual_timer_ends_a_wait() {
    let (hv, cpus, ..) = machine();
    let mut board = hv.board(0, &cpus, Clock::new(false), false);
    enable(&mut board);
    let timer = |op2| emu_a64cpu::reg::number(3, 3, 14, 3, op2);
    // 1 ms, then enable.
    assert!(board.write_register(timer(0), u64::from(FREQUENCY / 1000)));
    assert!(board.write_register(timer(1), 1));
    assert!(board.wait() > 0);
    assert_eq!(board.sample().0, Some(Vector::Irq));
    assert_eq!(board.read_register(number(12, 0)), Some(27));
}

#[test]
fn host_memory_is_reached_while_it_is_mapped() {
    const AT: u64 = 0x10_0000_0000;
    const LEN: usize = 0x4000;
    let (hv, cpus, ..) = machine();
    let blob = Arc::new(GuestRam::new(0, LEN as u64).expect("ram"));
    let owner = || Arc::new(emu_hvf::RamRange::new(blob.clone(), 0, LEN).expect("all of it"));
    hv.shared.mapped.map(owner(), AT).expect("mapped");
    assert!(hv.shared.mapped.map(owner(), AT + 8).is_err(), "something is there");
    let mut board = hv.board(0, &cpus, Clock::new(false), false);
    assert!(board.write(AT + 8, &7u64.to_le_bytes()));
    assert_eq!(blob.read_u64(8).expect("in it"), 7);
    assert_eq!(board.compare_exchange(AT + 8, 8, 7, 9), Some(true));
    let mut four = [0; 4];
    assert!(board.read(AT + 8, &mut four));
    assert_eq!(u32::from_le_bytes(four), 9);
    assert!(!board.write(AT + LEN as u64 - 4, &[0; 8]), "past its end");
    assert!(hv.shared.mapped.unmap(AT, LEN / 2).is_err(), "not the whole mapping");
    hv.shared.mapped.unmap(AT, LEN).expect("unmapped");
    assert_eq!(Arc::strong_count(&blob), 1);
    assert_eq!(board.compare_exchange(AT + 8, 8, 9, 7), None);
}

/// Where the second vCPU starts.
const SECONDARY: u64 = RAM + 0x200;

/// `CPU_ON` of vCPU 1 with x3 in its X0, after x3 has been set.
const CPU_ON: [u32; 6] = [
    0xd2b8_8000, // movz x0, #0xc400, lsl #16
    0xf280_0060, // movk x0, #3
    0xd280_0021, // mov x1, #1
    0xd2a8_0002, // movz x2, #0x4000, lsl #16
    0xf280_4002, // movk x2, #0x200
    0xd400_0002, // hvc #0
];
/// Until the word at `RAM + 0x1000`, which x5 is left with, is w3.
const AWAIT: [u32; 5] = [
    0xd2a8_0005, // movz x5, #0x4000, lsl #16
    0xf282_0005, // movk x5, #0x1000
    0xb940_00a4, // ldr w4, [x5]
    0x6b03_009f, // cmp w4, w3
    0x54ff_ffc1, // b.ne .-8
];
/// `A` to the device, and PSCI `SYSTEM_OFF`.
const END: [u32; 6] = [
    0xd2a1_2001, // movz x1, #0x900, lsl #16
    0x5280_0822, // mov w2, #'A'
    0x3900_0022, // strb w2, [x1]
    0xd2b0_8000, // movz x0, #0x8400, lsl #16
    0xf280_0100, // movk x0, #8
    0xd400_0002, // hvc #0
];
/// The second vCPU: its X0 to the device, then to the word the first waits for.
const SAY: [u32; 5] = [
    0xd2a1_2001, // movz x1, #0x900, lsl #16
    0x3900_0020, // strb w0, [x1]
    0xd2a8_0005, // movz x5, #0x4000, lsl #16
    0xf282_0005, // movk x5, #0x1000
    0xb900_00a0, // str w0, [x5]
];

/// Runs `first` on vCPU 0 and `second` on vCPU 1 until the machine stops, and returns what was
/// written to the device.
fn run_two(first: &[u32], second: &[u32]) -> Vec<u8> {
    run_two_over(&[], first, second)
}

/// Translated code runs on this host.
const TRANSLATES: bool = cfg!(all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos")));

/// [`run_two`] with these 8-byte words in RAM besides: interpreted, and again translated where the
/// host runs that, which has to say the same.
fn run_two_over(data: &[(u64, u64)], first: &[u32], second: &[u32]) -> Vec<u8> {
    let said = run_two_as(false, data, first, second);
    if TRANSLATES {
        assert_eq!(run_two_as(true, data, first, second), said, "translated");
    }
    said
}

fn run_two_as(translate: bool, data: &[(u64, u64)], first: &[u32], second: &[u32]) -> Vec<u8> {
    let (hv, cpus, ram, written) = machine_of(2);
    hv.translate.set(translate).expect("not set yet");
    for (at, program) in [(RAM, first), (SECONDARY, second)] {
        for (i, word) in program.iter().enumerate() {
            ram.write_u32(at + 4 * i as u64, *word).expect("in RAM");
        }
    }
    for &(at, value) in data {
        ram.write_u64(at, value).expect("in RAM");
    }
    let threads = hv.start_vcpus(&cpus, RAM, 0).expect("started");
    let stopped = cpus.wait_stop(Duration::from_secs(60));
    if stopped.is_none() {
        cpus.request_stop(StopReason::Fault("the guest didn't end".into()));
    }
    for thread in threads {
        thread.join().expect("the vCPU");
    }
    let said = written.lock().expect("written").clone();
    assert_eq!(stopped, Some(StopReason::PowerOff), "after {said:?}");
    said
}

#[test]
fn a_second_vcpu_is_turned_on_off_and_on_again() {
    let off: [u32; 7] = [
        0xd2b8_8000, // movz x0, #0xc400, lsl #16
        0xf280_0080, // movk x0, #4: AFFINITY_INFO
        0xd280_0021, // mov x1, #1
        0xd400_0002, // hvc #0
        0xf100_041f, // cmp x0, #1: off
        0x54ff_ff61, // b.ne .-20
        0xd280_0863, // mov x3, #'C'
    ];
    let first = [&[0xd280_0843 /* mov x3, #'B' */][..], &CPU_ON, &AWAIT, &off, &CPU_ON, &AWAIT, &END].concat();
    let second = [&SAY[..], &[0xd2b0_8000, 0xf280_0040 /* movk x0, #2: CPU_OFF */, 0xd400_0002]].concat();
    assert_eq!(run_two(&first, &second), b"BCA");
}

#[test]
fn a_barrier_after_a_broadcast_invalidation_ends_while_the_other_vcpu_runs() {
    let invalidate = [
        0xd508_831f, // tlbi vmalle1is
        0xd503_3b9f, // dsb ish
    ];
    let first = [&[0xd280_0843 /* mov x3, #'B' */][..], &CPU_ON, &AWAIT, &invalidate, &END].concat();
    let second = [&SAY[..], &[0x1400_0000 /* b . */]].concat();
    assert_eq!(run_two(&first, &second), b"BA");
}

#[test]
fn an_sgi_reaches_the_vcpu_it_names() {
    let (hv, cpus, ..) = machine_of(2);
    let clock = Clock::new(false);
    let (mut first, mut second) = (hv.board(0, &cpus, clock, false), hv.board(1, &cpus, clock, false));
    enable(&mut first);
    enable(&mut second);
    let redist = REDIST + u64::from(REDIST_STRIDE);
    for (at, value) in [(0x14, 0), (0x1_0080, !0), (0x1_0100, 1 << 5)] {
        assert!(second.write(redist + at, &u32::to_le_bytes(value)));
    }
    hv.shared.vcpus[1].changed.store(false, Ordering::SeqCst);
    // INTID 5, to the vCPU with affinity 1.
    assert!(first.write_register(number(11, 5), 5 << 24 | 0b10), "ICC_SGI1R_EL1");
    assert!(hv.shared.vcpus[1].changed.load(Ordering::SeqCst), "told to look");
    assert_eq!(first.sample().0, None, "not the sender's");
    assert_eq!(second.sample().0, Some(Vector::Irq));
    assert_eq!(second.read_register(number(12, 0)), Some(5), "ICC_IAR1_EL1");
}

#[test]
fn two_vcpus_that_shoot_at_once_both_end() {
    let (hv, cpus, ..) = machine_of(2);
    for idx in 0..2 {
        hv.shared.shootdown.enter(idx);
    }
    let mut asked = Inbox::default();
    asked.tlb.push(Tlbi::All);
    std::thread::scope(|scope| {
        for idx in 0..2 {
            let (hv, cpus, asked) = (&hv, &cpus, &asked);
            scope.spawn(move || {
                let (cpu, mut mmu) = (CpuState::new(idx as u64), Box::new(Mmu::new()));
                for _ in 0..100 {
                    let mut own = Caches { mmu: &mut mmu, native: &mut None, translator: &mut None };
                    hv.shared.shoot_down(idx, asked, cpus, &cpu, &mut own);
                }
                // As a vCPU that waits for an interrupt: no longer waited for.
                hv.shared.shootdown.leave(idx);
            });
        }
    });
}

#[test]
fn what_is_broadcast_waits_for_the_barrier() {
    let (hv, cpus, ..) = machine_of(2);
    let mut board = hv.board(0, &cpus, Clock::new(false), false);
    board.tlbi(Tlbi::All, false);
    assert!(board.outgoing.is_empty(), "this vCPU's alone");
    board.tlbi(Tlbi::Asid(3), true);
    assert!(!board.outgoing.is_empty() && !board.barrier);
    board.dsb();
    assert!(board.barrier);
}

/// Translation on: a 1 GiB block for the devices, one for RAM, and at 0x8000_0000 one page, by the
/// tables at `RAM + 0x5000`.
const TRANSLATE: [u32; 12] = [
    0xd29f_e000, // mov x0, #0xff00
    0xd518_a200, // msr mair_el1, x0
    0xd286_a320, // movz x0, #0x3519
    0xf2a0_1000, // movk x0, #0x80, lsl #16
    0xd518_2040, // msr tcr_el1, x0
    0xd2a8_0000, // movz x0, #0x4000, lsl #16
    0xf28a_0000, // movk x0, #0x5000
    0xd518_2000, // msr ttbr0_el1, x0
    0xd538_1000, // mrs x0, sctlr_el1
    0xb240_0000, // orr x0, x0, #1
    0xd518_1000, // msr sctlr_el1, x0
    0xd503_3fdf, // isb
];

/// The second vCPU reads the page, which reads `x`, and then until it reads `y`. The first moves
/// the page to other memory and says so to the other's TLB, which holds the old translation.
#[test]
fn another_vcpus_tlb_loses_what_a_broadcast_invalidation_takes() {
    let table = |at: u64| (RAM + at) | 3;
    let data = [
        (RAM + 0x3000, u64::from(b'x')),
        (RAM + 0x4000, u64::from(b'y')),
        (RAM + 0x5000, 0x701),
        (RAM + 0x5008, RAM | 0x705),
        (RAM + 0x5010, table(0x6000)),
        (RAM + 0x6000, table(0x7000)),
        (RAM + 0x7000, (RAM + 0x3000) | 0x707),
    ];
    let change = [
        0xd2a8_000a, // movz x10, #0x4000, lsl #16
        0xf28e_000a, // movk x10, #0x7000
        0xd2a8_000b, // movz x11, #0x4000, lsl #16
        0xf288_e0eb, // movk x11, #0x4707
        0xf900_014b, // str x11, [x10]
        0xd503_3a9f, // dsb ishst
        0xd2a0_010c, // movz x12, #8, lsl #16
        0xd508_832c, // tlbi vae1is, x12
        0xd503_3b9f, // dsb ish
        0xd280_0f23, // mov x3, #'y'
    ];
    let on = [0xd280_0843 /* mov x3, #'B' */];
    let first = [&TRANSLATE[..], &on, &CPU_ON, &AWAIT, &change, &AWAIT, &END].concat();
    let read = [
        0xd2b0_0006, // movz x6, #0x8000, lsl #16
        0xd2a1_2001, // movz x1, #0x900, lsl #16
        0x3940_00c7, // ldrb w7, [x6]
        0x3900_0027, // strb w7, [x1]
        0xd2a8_0005, // movz x5, #0x4000, lsl #16
        0xf282_0005, // movk x5, #0x1000
        0xb900_00a9, // str w9, [x5]
        0x3940_00c7, // ldrb w7, [x6]
        0x7101_e4ff, // cmp w7, #'y'
        0x54ff_ffc1, // b.ne .-8
        0x3900_0027, // strb w7, [x1]
        // Again: the interpreter, which runs what translated code has no budget left for, may
        // have been what saw `y` above, and translated code still hold the old.
        0x3940_00c7, // ldrb w7, [x6]
        0x3900_0027, // strb w7, [x1]
        0xb900_00a7, // str w7, [x5]
        0x1400_0000, // b .
    ];
    let second = [&[0xaa00_03e9 /* mov x9, x0 */][..], &TRANSLATE, &read].concat();
    assert_eq!(run_two_over(&data, &first, &second), b"xyyA");
}

/// The second vCPU calls a function that returns `x`. The first writes over it, says so with
/// `IC IVAU`, which translated code hears of from no CPU, and after the `DSB` that completes it
/// says it is done: from then the function has to return `y`. Before then either may run, and on
/// the second vCPU the interpreter may run the new one while translated code still runs the old,
/// so it must not look (#6428).
#[test]
fn another_vcpus_translated_code_loses_what_ic_ivau_takes() {
    let data = [
        (RAM + 0x2000, 0xd65f_03c0_5280_0f07), // mov w7, #'x'; ret
        (RAM + 0x5000, 0x701),
        (RAM + 0x5008, RAM | 0x705),
    ];
    let change = [
        0xd2a8_000a, // movz x10, #0x4000, lsl #16
        0xf284_000a, // movk x10, #0x2000
        0x5281_e4eb, // movz w11, #0x0f27
        0x72aa_500b, // movk w11, #0x5280, lsl #16: mov w7, #'y'
        0xb900_014b, // str w11, [x10]
        0xd50b_7b2a, // dc cvau, x10
        0xd503_3b9f, // dsb ish
        0xd50b_752a, // ic ivau, x10
        0xd503_3b9f, // dsb ish
        0xd280_0f23, // mov x3, #'y'
        0xb900_04a3, // str w3, [x5, #4]: done
    ];
    let on = [0xd280_0843 /* mov x3, #'B' */];
    let first = [&TRANSLATE[..], &on, &CPU_ON, &AWAIT, &change, &AWAIT, &END].concat();
    let call = [
        0xd2a8_0006, // movz x6, #0x4000, lsl #16
        0xf284_0006, // movk x6, #0x2000
        0xd2a1_2001, // movz x1, #0x900, lsl #16
        0xd63f_00c0, // blr x6
        0x3900_0027, // strb w7, [x1]
        0xd2a8_0005, // movz x5, #0x4000, lsl #16
        0xf282_0005, // movk x5, #0x1000
        0xb900_00a9, // str w9, [x5]
        0xb940_04a8, // ldr w8, [x5, #4]
        0x7101_e51f, // cmp w8, #'y'
        0x54ff_ffc1, // b.ne .-8
        0xd503_3fdf, // isb
        0xd63f_00c0, // blr x6
        0x3900_0027, // strb w7, [x1]
        // Again, as above: from the block made of the function's first instruction.
        0xd63f_00c0, // blr x6
        0x3900_0027, // strb w7, [x1]
        0xb900_00a7, // str w7, [x5]
        0x1400_0000, // b .
    ];
    let second = [&[0xaa00_03e9 /* mov x9, x0 */][..], &TRANSLATE, &call].concat();
    assert_eq!(run_two_over(&data, &first, &second), b"xyyA");
}
