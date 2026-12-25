//! The backend that needs no hypervisor: simee's own x86-64 CPU (`emu-x86soft`, #4830). What that machine does and
//! what is left here:
//!
//! - **The CPUs, their TLBs, translated code, local APICs, timers, IPIs and `hlt`** are the machine's. The IOAPIC and
//!   MSIs hand their messages over from whatever thread raises them ([`Hypervisor::injector`]). The end of every
//!   level-triggered interrupt comes back to the IOAPIC, routed or not.
//! - **Port I/O and MMIO** are calls on the vCPU's thread ([`Board`]), onto the shared dispatch in [`crate::vcpu`].
//! - **Doorbells** are looked up before the bus and rung on that thread ([`Hypervisor::serve_notifies`]).
//! - **What devices write to RAM** reaches the machine through [`GuestRam::on_write`], for it to forget code made from
//!   those bytes. RAM that another process writes (a vhost-user or vfio-user peer) can't be watched, and is refused.
//! - **Time** is the host's TSC. The guest clock and the profiler stay unbound.
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::thread::JoinHandle;

use anyhow::Context;
use emu_hvf::{GuestRam, RamRange};
use emu_x86cpu::{CpuState, Segment, Table, seg};
pub use emu_x86soft::Engine;
use emu_x86soft::{Clock, Config, End, Error, Machine, Message, host_model};

use super::{ApicInfo, Eoi, QueueNotify};
use crate::vcpu::{Cpus, ForceExit, StopReason};
use crate::x86::boot::{self, LongModeState};
use crate::x86::inject::{Inject, Interrupt};
use crate::x86::layout::LAPIC_BASE;

/// The guest's MAXPHYADDR, with room for the graphics window above any RAM a guest gets.
const PHYSICAL_BITS: u8 = 40;
/// Bytes of translated code to keep. Committed as used.
const CODE_CACHE: u32 = 256 << 20;

/// The running machine, for host memory mapped from any thread ([`current`]).
static CURRENT: Mutex<Weak<Machine>> = Mutex::new(Weak::new());

/// The machine that runs a guest in this process, if one does.
#[cfg_attr(not(hv_kvm_x86), allow(dead_code))]
pub(super) fn current() -> Option<Arc<Machine>> {
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner).upgrade()
}

pub struct Hypervisor {
    cpus: u32,
    engine: Engine,
    /// Built around the first RAM that is mapped.
    machine: OnceLock<Arc<Machine>>,
    doorbells: Mutex<Vec<QueueNotify>>,
}

/// The guest's time is the host's.
struct HostTime;

impl Clock for HostTime {
    fn now(&self) -> Option<u64> {
        None
    }
}

impl Hypervisor {
    pub fn new(cpus: u32, engine: Engine) -> Hypervisor {
        Hypervisor { cpus, engine, machine: OnceLock::new(), doorbells: Mutex::default() }
    }

    fn machine(&self) -> anyhow::Result<&Arc<Machine>> {
        self.machine.get().context("no RAM is mapped yet")
    }

    /// The first is the guest's RAM. Any other is memory the guest reaches but can't run code from quickly.
    pub fn map_ram(&self, ram: &Arc<GuestRam>) -> anyhow::Result<()> {
        if let Some(machine) = self.machine.get() {
            for (at, len) in ram.regions() {
                let part = RamRange::new(ram.clone(), at, len as usize).context("RAM without its own region")?;
                machine.map_host(Arc::new(part), at)?;
            }
            return Ok(());
        }
        let machine = Machine::new(Config {
            cpus: self.cpus as usize,
            ram: ram.clone(),
            model: host_model(PHYSICAL_BITS),
            engine: self.engine,
            code_cache: std::env::var("SEAM_CODE_MB").ok().and_then(|n| n.parse::<u32>().ok()).map_or(CODE_CACHE, |mb| mb << 20),
            clock: Arc::new(HostTime),
        })?;
        // Weak: the machine has the RAM.
        let told = Arc::downgrade(&machine);
        ram.on_write(Box::new(move |at, len| {
            if let Some(machine) = told.upgrade() {
                machine.ram_written(at, len);
            }
        }))?;
        *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&machine);
        let _ = self.machine.set(machine);
        Ok(())
    }

    pub fn guest_phys_bits(&self) -> u8 {
        PHYSICAL_BITS
    }

    pub fn interrupt_controller(&self) -> ApicInfo {
        ApicInfo { lapic_base: LAPIC_BASE, in_hypervisor: true }
    }

    /// What the IOAPIC and MSIs deliver through, once RAM is mapped.
    pub fn injector(&self) -> Arc<dyn Inject> {
        Arc::new(Messages(self.machine.get().map(Arc::downgrade).unwrap_or_default()))
    }

    /// Before [`Hypervisor::start_vcpus`]: a store to one of these addresses doesn't go to the bus.
    #[cfg_attr(not(hv_kvm_x86), allow(dead_code))]
    pub fn serve_notifies(&self, notifies: Vec<QueueNotify>) {
        *self.doorbells.lock().unwrap_or_else(PoisonError::into_inner) = notifies;
    }

    pub fn start_vcpus(&self, cpus: &Arc<Cpus>, state: &LongModeState, eoi: Eoi) -> anyhow::Result<Vec<JoinHandle<()>>> {
        let machine = self.machine()?;
        machine.set_boot_state(entry(state));
        let mut doorbells = std::mem::take(&mut *self.doorbells.lock().unwrap_or_else(PoisonError::into_inner));
        doorbells.sort_by_key(|d| d.addr);
        let board = Arc::new(Board { cpus: cpus.clone(), doorbells, eoi });
        crate::vcpu::spawn_vcpus(cpus, |idx| {
            let (machine, board) = (machine.clone(), board.clone());
            std::thread::Builder::new().name(format!("vcpu{idx}")).spawn(move || {
                let cpus = &board.cpus;
                let _told = TellPanic { cpus, idx };
                cpus.finish(idx, run(&machine, idx, &board));
            })
        })
    }

    /// What the vCPUs did, in a line, as of their last halt or their end.
    #[cfg_attr(not(hv_kvm_x86), allow(dead_code))]
    pub fn summary(&self) -> Option<String> {
        let machine = self.machine.get()?;
        let each: Vec<String> = (0..self.cpus).map(|cpu| format!("vcpu{cpu} {:?}", machine.counters(cpu as usize))).collect();
        Some(format!("simee's own x86-64 CPU: {}", each.join("; ")))
    }
}

fn run(machine: &Machine, idx: usize, board: &Board) -> Result<(), Error> {
    // `Machine::stop` came too early for a stop that was asked for before the machine ran.
    if board.cpus.is_stopping() {
        return Ok(());
    }
    if let End::Shutdown(why) = machine.run(idx, board)? {
        board.cpus.request_stop(StopReason::Fault(format!("vcpu{idx}: triple fault ({why})")));
    }
    Ok(())
}

/// Stops the machine when a vCPU's thread panics, which nobody would hear of otherwise.
struct TellPanic<'a> {
    cpus: &'a Cpus,
    idx: usize,
}

impl Drop for TellPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.cpus.request_stop(StopReason::Fault(format!("vcpu{}: its thread panicked", self.idx)));
        }
    }
}

impl ForceExit for Hypervisor {
    fn force_exit_all(&self) {
        if let Some(machine) = self.machine.get() {
            machine.stop();
        }
    }
}

/// `x86::boot`'s entry state as the CPU's registers.
fn entry(state: &LongModeState) -> CpuState {
    let segment = |s: &boot::Segment| Segment { selector: s.selector, attrs: s.attrs, limit: s.limit, base: s.base };
    let mut s = CpuState::reset(true);
    s.gpr = [0; 16];
    // RSP and RSI, in the order instructions number them.
    (s.gpr[4], s.gpr[6]) = (state.rsp, state.rsi);
    (s.rip, s.rflags) = (state.rip, state.rflags);
    (s.cr0, s.cr3, s.cr4, s.msr.efer) = (state.cr0, state.cr3, state.cr4, state.efer);
    s.seg = [segment(&state.ds); 6];
    s.seg[seg::CS] = segment(&state.cs);
    s.gdt = Table { base: state.gdt_base, limit: state.gdt_limit };
    s.idt = Table::default();
    s
}

/// The buses, as the machine's vCPUs reach them.
struct Board {
    cpus: Arc<Cpus>,
    /// By address.
    doorbells: Vec<QueueNotify>,
    eoi: Eoi,
}

impl Board {
    /// Rings the doorbell that a store of `from` to `at` is for, if it is one.
    fn ring(&self, cpu: usize, at: u64, from: &[u8]) -> bool {
        let first = self.doorbells.partition_point(|d| d.addr < at);
        let wanted = |d: &&QueueNotify| d.value.is_none_or(|v| from == v.to_le_bytes());
        let Some(bell) = self.doorbells[first..].iter().take_while(|d| d.addr == at).find(wanted) else { return false };
        self.cpus.stats[cpu].mmio_write.fetch_add(1, Ordering::Relaxed);
        match &bell.bell {
            Some(bell) => bell.ring(),
            None => (bell.on)(),
        }
        true
    }
}

/// The accesses of 1, 2, 4 or 8 bytes that one of `len` bytes is to a device: where each begins, and its size.
fn accesses(len: usize) -> impl Iterator<Item = (usize, usize)> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let size = 1 << (len - at).checked_ilog2()?.min(3);
        at += size;
        Some((at - size, size))
    })
}

impl emu_x86soft::Board for Board {
    fn mmio_read(&self, cpu: usize, at: u64, into: &mut [u8]) {
        for (n, size) in accesses(into.len()) {
            self.cpus.mmio_read(cpu, at + n as u64, &mut into[n..n + size]);
        }
    }

    fn mmio_write(&self, cpu: usize, at: u64, from: &[u8]) {
        if self.ring(cpu, at, from) {
            return;
        }
        for (n, size) in accesses(from.len()) {
            self.cpus.mmio_write(cpu, at + n as u64, &from[n..n + size]);
        }
    }

    fn port_read(&self, cpu: usize, port: u16, into: &mut [u8]) {
        self.cpus.pio_read(cpu, port, into);
    }

    fn port_write(&self, cpu: usize, port: u16, from: &[u8]) {
        self.cpus.pio_write(cpu, port, from);
    }

    fn eoi(&self, vector: u8) {
        (self.eoi)(vector);
    }
}

/// The IOAPIC's and PCI functions' messages. Weak: the devices outlive the machine.
struct Messages(Weak<Machine>);

impl Inject for Messages {
    fn inject(&self, irq: Interrupt) {
        if let Some(machine) = self.0.upgrade() {
            let Interrupt { vector, dest, logical, delivery, level } = irq;
            machine.interrupt(Message { vector, dest, logical, delivery: delivery.bits(), level });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use super::*;
    use crate::bus::{Bus, MmioDevice};

    #[test]
    fn a_device_sees_accesses_of_the_sizes_it_knows() {
        let of = |len| accesses(len).collect::<Vec<_>>();
        for size in [1, 2, 4, 8] {
            assert_eq!(of(size), [(0, size)]);
        }
        assert_eq!(of(16), [(0, 8), (8, 8)]);
        assert_eq!(of(7), [(0, 4), (4, 2), (6, 1)]);
        assert!(of(0).is_empty());
    }

    struct Nothing;

    impl ForceExit for Nothing {
        fn force_exit_all(&self) {}
    }

    #[derive(Default)]
    struct Device(Mutex<Vec<(u64, usize)>>);

    impl MmioDevice for Device {
        fn read(&self, _: u64, data: &mut [u8]) {
            data.fill(0);
        }
        fn write(&self, offset: u64, data: &[u8]) {
            self.0.lock().expect("log").push((offset, data.len()));
        }
    }

    #[test]
    fn a_doorbell_is_rung_and_other_stores_reach_the_device() {
        let device = Arc::new(Device::default());
        let mut bus = Bus::new();
        bus.insert(0x1000, 0x1000, device.clone());
        let rung = Arc::new(AtomicU32::new(0));
        let bell = |addr, value, weight| {
            let rung = rung.clone();
            QueueNotify {
                addr,
                value,
                on: Arc::new(move || {
                    rung.fetch_add(weight, Ordering::Relaxed);
                }),
                bell: None,
            }
        };
        let doorbells = vec![bell(0x1050, Some(0), 1), bell(0x1050, Some(1), 10), bell(0x1054, None, 100)];
        let board = Board { cpus: Arc::new(Cpus::new(bus, 1, Arc::new(Nothing))), doorbells, eoi: Arc::new(|_| ()) };
        let write = |at, from: &[u8]| emu_x86soft::Board::mmio_write(&board, 0, at, from);
        write(0x1050, &1u32.to_le_bytes());
        assert_eq!(rung.load(Ordering::Relaxed), 10);
        write(0x1054, &7u16.to_le_bytes());
        assert_eq!(rung.load(Ordering::Relaxed), 110);
        assert!(device.0.lock().expect("log").is_empty(), "those didn't reach it");
        write(0x1050, &2u32.to_le_bytes());
        write(0x1058, &[0; 16]);
        assert_eq!(*device.0.lock().expect("log"), [(0x50, 4), (0x58, 8), (0x60, 8)]);
        assert_eq!(rung.load(Ordering::Relaxed), 110);
        assert_eq!(board.cpus.stats[0].mmio_write.load(Ordering::Relaxed), 5);
    }
}
