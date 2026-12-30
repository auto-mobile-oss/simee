//! The backend that needs no hypervisor: simee's own x86-64 CPU (`emu-x86soft`, #4830). What that machine does and
//! what is left here:
//!
//! - **The CPUs, their TLBs, translated code, local APICs, timers, IPIs and `hlt`** are the machine's. The IOAPIC and
//!   MSIs hand their messages over from whatever thread raises them ([`Hypervisor::injector`]). The end of every
//!   level-triggered interrupt comes back to the IOAPIC, routed or not.
//! - **Port I/O and MMIO** are calls on the vCPU's thread ([`Board`]), onto the shared dispatch in [`crate::vcpu`].
//! - **Doorbells** are looked up before the bus and rung on that thread ([`Hypervisor::serve_notifies`]).
//! - **What devices write to RAM** reaches the machine through [`GuestRam::on_write`], for it to forget code made from
//!   those bytes. RAM that another process writes ([`GuestRam::map_shared`]) can't be watched, and is refused.
//! - **Time** is the host's TSC, for the guest's and for the board's timers ([`Hypervisor::board_time`]). The guest clock and
//!   the profiler stay unbound.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::thread::JoinHandle;

use anyhow::Context;
use emu_hvf::{GuestRam, RamRange};
use emu_x86cpu::{CpuState, Segment, Table, seg};
use emu_x86run::Counter;
pub use emu_x86soft::Engine;
use emu_x86soft::{Clock, Config, End, Error, Machine, Message, host_model};

use super::{ApicInfo, Eoi, QueueNotify};
use crate::clock::GuestClock;
use crate::vcpu::{Cpus, ForceExit, StopReason};
use crate::x86::boot::{self, LongModeState};
use crate::x86::inject::{Inject, Interrupt};
use crate::x86::layout::LAPIC_BASE;
use crate::x86::pio::GuestNanos;

/// The guest's MAXPHYADDR, with room for the graphics window above any RAM a guest gets.
const PHYSICAL_BITS: u8 = 40;
/// MiB of translated code to keep, unless the caller has another size. Committed as used.
pub const CODE_CACHE_MB: u32 = 512;

/// The running machine, for host memory mapped from any thread ([`current`]).
static CURRENT: Mutex<Weak<Machine>> = Mutex::new(Weak::new());

/// Whether simee's own CPU runs this process's guest.
pub(crate) enum Running {
    #[cfg_attr(not(hv_kvm_x86), allow(dead_code))]
    Yes(Arc<Machine>),
    /// It did, and is gone; what was mapped into it went with it.
    Ended,
    Never,
}

impl Running {
    fn of(machine: &Weak<Machine>) -> Running {
        match machine.upgrade() {
            Some(machine) => Running::Yes(machine),
            None if machine.ptr_eq(&Weak::new()) => Running::Never,
            None => Running::Ended,
        }
    }
}

#[cfg_attr(not(hv_kvm_x86), allow(dead_code))]
pub(super) fn current() -> Running {
    Running::of(&CURRENT.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Before another guest of this process.
#[cfg_attr(not(hv_kvm_x86), allow(dead_code))]
pub(super) fn forget() {
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Weak::new();
}

pub struct Hypervisor {
    cpus: u32,
    engine: Engine,
    /// In bytes.
    code_cache: u32,
    clock: Arc<dyn Clock>,
    /// Built around the first RAM that is mapped.
    machine: OnceLock<Arc<Machine>>,
    /// Where a vCPU waits out the guest's sleep.
    sleeper: OnceLock<Arc<GuestClock>>,
    doorbells: Mutex<Vec<QueueNotify>>,
}

/// The guest's time is the host's.
struct HostTime;

impl Clock for HostTime {
    fn now(&self) -> Option<u64> {
        None
    }
}

/// The counter behind the guest's TSC, as nanoseconds since the board was built.
///
/// Not the host's monotonic clock: its time daemon speeds that up and slows it down to correct it, and the TSC doesn't
/// follow. A guest that compares its HPET with its TSC then takes the TSC for broken and reads the HPET instead, with an exit
/// for each look at the time (#4830).
struct BoardTime {
    clock: Arc<dyn Clock>,
    counter: Counter,
    start: u64,
    /// Two threads may see the counter a little apart.
    last: AtomicU64,
}

impl BoardTime {
    fn new(clock: Arc<dyn Clock>) -> BoardTime {
        let mut time = BoardTime { clock, counter: Counter::new(), start: 0, last: AtomicU64::new(0) };
        time.start = time.count();
        time
    }

    /// What the machine's vCPUs count from.
    fn count(&self) -> u64 {
        self.clock.now().unwrap_or_else(|| self.counter.now())
    }
}

impl GuestNanos for BoardTime {
    fn now_ns(&self) -> u64 {
        let counted = u128::from(self.count().saturating_sub(self.start));
        let now = (counted * 1_000_000_000 / u128::from(self.counter.hz())) as u64;
        now.max(self.last.fetch_max(now, Ordering::Relaxed))
    }
}

impl Hypervisor {
    pub fn new(cpus: u32, engine: Engine) -> Hypervisor {
        Hypervisor::with_clock(cpus, engine, Arc::new(HostTime))
    }

    /// With room for `mb` MiB of translated code.
    pub fn code_cache_mb(self, mb: u32) -> Hypervisor {
        Hypervisor { code_cache: mb << 20, ..self }
    }

    /// On another counter than the host's TSC.
    pub(crate) fn with_clock(cpus: u32, engine: Engine, clock: Arc<dyn Clock>) -> Hypervisor {
        let code_cache = CODE_CACHE_MB << 20;
        Hypervisor { cpus, engine, code_cache, clock, machine: OnceLock::new(), sleeper: OnceLock::new(), doorbells: Mutex::default() }
    }

    /// The clock a guest that suspends sleeps in. It doesn't drive the guest's time here.
    pub fn use_clock(&self, clock: &Arc<GuestClock>) {
        let _ = self.sleeper.set(clock.clone());
    }

    /// What the board's timers count: the guest's TSC and its HPET, PIT and PM timer have to agree.
    pub fn board_time(&self) -> Arc<dyn GuestNanos> {
        Arc::new(BoardTime::new(self.clock.clone()))
    }

    fn machine(&self) -> anyhow::Result<&Arc<Machine>> {
        self.machine.get().context("no RAM is mapped yet")
    }

    /// [`current`], for this one: a test's machines run beside each other.
    #[cfg(test)]
    pub(crate) fn running(&self) -> Running {
        Running::of(&self.machine.get().map(Arc::downgrade).unwrap_or_default())
    }

    /// The first is the guest's RAM, which has to say when it is written. Any other is memory the guest reaches. Code from
    /// there is translated too, and the machine isn't told when somebody else changes it: no guest keeps code there.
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
            code_cache: self.code_cache,
            clock: self.clock.clone(),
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
        machine.set_boot_state(entry(state))?;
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
        // A triple fault, or something this CPU doesn't have: it says which.
        board.cpus.request_stop(StopReason::Fault(format!("vcpu{idx}: {why}")));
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
        // One that waits out the guest's sleep isn't in the machine.
        if let Some(clock) = self.sleeper.get() {
            clock.tell_sleeper();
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

impl emu_x86soft::Board for Board {
    fn mmio_read(&self, cpu: usize, at: u64, into: &mut [u8]) {
        self.cpus.mmio_read(cpu, at, into);
    }

    fn mmio_write(&self, cpu: usize, at: u64, from: &[u8]) {
        if !self.ring(cpu, at, from) {
            self.cpus.mmio_write(cpu, at, from);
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
    fn inject(&self, irq: Interrupt) -> bool {
        let Interrupt { vector, dest, logical, delivery, level } = irq;
        let message = Message { vector, dest, logical, delivery: delivery.bits(), level };
        self.0.upgrade().is_some_and(|machine| machine.interrupt(message))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use super::*;
    use crate::bus::{Bus, MmioDevice};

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
    fn a_machine_that_ended_is_not_one_that_never_was() {
        let ram = Arc::new(GuestRam::new(0, 1 << 20).expect("ram"));
        let hv = Hypervisor::new(1, Engine::Interpret);
        hv.map_ram(&ram).expect("a machine");
        let weak = Arc::downgrade(hv.machine().expect("it is there"));
        assert!(matches!(Running::of(&weak), Running::Yes(_)));
        drop(hv);
        assert!(matches!(Running::of(&weak), Running::Ended));
        assert!(matches!(Running::of(&Weak::new()), Running::Never));
    }

    /// Unmapping is done when the machine has ended, so by then no vCPU may run and nothing be mapped.
    #[test]
    fn a_machine_has_not_ended_while_a_vcpu_runs_and_lets_go_of_what_was_mapped() {
        let ram = Arc::new(GuestRam::new(0, 1 << 20).expect("ram"));
        // jmp to itself
        ram.write(0x100, &[0xeb, 0xfe]).expect("in RAM");
        let hv = Hypervisor::new(1, Engine::Interpret);
        hv.map_ram(&ram).expect("a machine");
        let machine = hv.machine().expect("it is there").clone();
        let mut state = CpuState::reset(true);
        (state.rip, state.seg[seg::CS].base) = (0x100, 0);
        machine.set_boot_state(state).expect("it hasn't run");
        let blob = Arc::new(GuestRam::new(0, 0x4000).expect("ram"));
        let owner = Arc::new(RamRange::new(blob, 0, 0x4000).expect("in RAM"));
        let owner_left = Arc::downgrade(&owner);
        machine.map_host(owner, 0x1000_0000).expect("nothing is there");

        let left = Arc::downgrade(&machine);
        let board = Board { cpus: Arc::new(Cpus::new(Bus::new(), 1, Arc::new(Nothing))), doorbells: Vec::new(), eoi: Arc::new(|_| ()) };
        let vcpu = std::thread::spawn(move || machine.run(0, &board).expect("it runs once"));
        drop(hv);
        let Running::Yes(machine) = Running::of(&left) else { panic!("a vCPU runs") };
        assert_eq!(owner_left.strong_count(), 1);
        while !vcpu.is_finished() {
            machine.stop();
            std::thread::yield_now();
        }
        assert_eq!(vcpu.join().expect("no panic"), End::Stopped);
        drop(machine);
        assert!(matches!(Running::of(&left), Running::Ended));
        assert_eq!(owner_left.strong_count(), 0);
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
        write(0x1058, &[0; 8]);
        assert_eq!(*device.0.lock().expect("log"), [(0x50, 4), (0x58, 8)]);
        assert_eq!(rung.load(Ordering::Relaxed), 110);
        assert_eq!(board.cpus.stats[0].mmio_write.load(Ordering::Relaxed), 4);
    }
}
