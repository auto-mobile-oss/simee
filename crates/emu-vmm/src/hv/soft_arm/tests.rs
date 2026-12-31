use std::sync::Mutex;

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
    let hv = Arc::new(Hypervisor::new());
    let ram = Arc::new(GuestRam::new(RAM, 1 << 20).expect("ram"));
    hv.map_ram(&ram);
    hv.create_gic(DIST, REDIST);
    let device = Written::default();
    let written = device.0.clone();
    let mut bus = Bus::new();
    bus.insert(DEVICE, 0x1000, Arc::new(device));
    let cpus = Arc::new(Cpus::new(bus, 1, hv.clone()));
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
    let mut board = hv.board(&cpus, false);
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
    let mut board = hv.board(&cpus, false);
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
    let mut board = hv.board(&cpus, false);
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
