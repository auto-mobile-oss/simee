//! The x86_64 machine: the board's devices wired to their buses and interrupt lines, the kernel
//! and initrd laid out in guest memory with the boot structures, the thread that drives the
//! legacy timers, and (behind a hypervisor backend, WHPX or KVM) a run that puts it all on
//! vCPU threads.
//!
//! Everything but `start` is backend-neutral and builds and tests on every host: [`load`] says
//! what bytes go where (pure, from `boot.rs` and `acpi.rs`), [`Board`] builds the devices
//! (`pit.rs`, `pic.rs`, `rtc.rs`, `pm.rs`, `uart.rs`, `ioapic.rs`, `hpet.rs`, the PCI host
//! bridge) over an [`Inject`] a backend provides, and [`Timers`] polls the timers each device
//! schedules. ISA interrupts are wired as on the PC: each line goes to the 8259 and to the IOAPIC
//! input of the same number, except IRQ 0, which reaches GSI 2 (the MADT's override). The 8259's
//! own output (ExtINT through LINT0) isn't delivered: Linux masks the 8259 once the IOAPIC routes
//! the ISA interrupts, before it enables interrupts.
use std::borrow::Cow;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use emu_hvf::GuestRam;

use crate::bus::Bus;
use crate::clock::GuestClock;
use crate::devices::goldfish_as::{self, GoldfishAddressSpace};
use crate::devices::intel_hda::{self, IntelHda};
use crate::devices::pci::{Bar, BarKind, ConfigSpace, PciBus, PciFunction, SUBSYSTEM_QEMU};
use crate::irq::IrqLine;
use crate::vcpu::Cpus;
use crate::virtio::VirtioDevice;
use crate::virtio::pci::{VirtioPci, VirtioPciBars};
use crate::x86::acpi::{AcpiConfig, AcpiError, build_for_board};
use crate::x86::boot::{
    BootError, BootInfo, IDENTITY_GIB, LongModeState, cmdline_bytes, e820, entry_state, gdt_bytes, identity_page_tables, initrd_addr,
    kernel_end, kernel_load_addr, parse_bzimage, ram_regions, zero_page,
};
use crate::x86::hpet::{HPET_SIZE, Hpet};
use crate::x86::inject::Inject;
use crate::x86::ioapic::{IOAPIC_SIZE, Ioapic};
use crate::x86::layout::{
    BOOT_PARAMS_ADDR, CMDLINE_ADDR, GDT_ADDR, HPET_BASE, IOAPIC_BASE, IOAPIC_GSIS, PAGE_TABLES_ADDR, PM_TMR, PM1A_CNT, PM1A_EVT,
    RESET_PORT, SCI_IRQ, pci_intx_gsi, pci_slot_bars,
};
use crate::x86::msi::MsiInject;
use crate::x86::pic::{ELCR, MASTER_CMD, Pic, SLAVE_CMD};
use crate::x86::pio::{GuestNanos, PioBus, PioDevice, Waker, Widths};
use crate::x86::pit::{PIT_BASE, PORT_B, Pit};
use crate::x86::pm::{Pm, PowerSignal};
use crate::x86::rtc::{RTC_INDEX, RTC_IRQ, Rtc};
use crate::x86::uart::{COM1, COM1_IRQ, Uart};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    #[error(transparent)]
    Boot(#[from] BootError),
    #[error(transparent)]
    Acpi(#[from] AcpiError),
    #[error("{what} at {gpa:#x}+{len:#x} is outside guest RAM")]
    OutsideRam { what: &'static str, gpa: u64, len: u64 },
    #[error("{a} and {b} overlap")]
    Overlap { a: &'static str, b: &'static str },
}

/// Bytes the loader puts in guest RAM at `gpa`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk<'a> {
    pub what: &'static str,
    pub gpa: u64,
    pub bytes: Cow<'a, [u8]>,
}

/// A kernel laid out for entry: every chunk of guest memory to write and the boot CPU's state.
#[derive(Debug, Clone)]
pub struct Loaded<'a> {
    pub chunks: Vec<Chunk<'a>>,
    pub entry: LongModeState,
}

/// Lays out a bzImage `kernel`, an optional `initrd` and `cmdline` for a machine with `ram` bytes
/// of RAM and the tables `acpi` describes (the 64-bit boot protocol, `docs/design/x86-machine-model.md` "Boot
/// path"): the protected-mode kernel at its load address, the initrd as high as it may go, the
/// command line, the ACPI tables, the zero page, the GDT and the identity page tables. Checks
/// that every chunk is in RAM and none overlaps another.
pub fn load<'a>(kernel: &'a [u8], initrd: Option<&'a [u8]>, cmdline: &str, ram: u64, acpi: &AcpiConfig) -> Result<Loaded<'a>, LoadError> {
    let h = parse_bzimage(kernel)?;
    let load_at = kernel_load_addr(&h)?;
    let end = kernel_end(&h, load_at, ram)?;
    let initrd = match initrd {
        Some(bytes) => Some((initrd_addr(&h, bytes.len() as u64, end, ram)?, bytes)),
        None => None,
    };
    let acpi = build_for_board(acpi)?;
    let map = e820(ram)?;
    let info =
        BootInfo { cmdline_addr: CMDLINE_ADDR, initrd: initrd.map(|(at, bytes)| (at, bytes.len() as u64)), rsdp: acpi.rsdp, e820: &map };
    let zero = zero_page(&h, &info)?;
    let mut chunks = vec![
        Chunk { what: "GDT", gpa: GDT_ADDR, bytes: Cow::Owned(gdt_bytes()) },
        Chunk { what: "zero page", gpa: BOOT_PARAMS_ADDR, bytes: Cow::Owned(zero.to_vec()) },
        Chunk { what: "page tables", gpa: PAGE_TABLES_ADDR, bytes: Cow::Owned(identity_page_tables(PAGE_TABLES_ADDR, IDENTITY_GIB)) },
        Chunk { what: "command line", gpa: CMDLINE_ADDR, bytes: Cow::Owned(cmdline_bytes(&h, cmdline)?) },
        Chunk { what: "ACPI tables", gpa: acpi.base, bytes: Cow::Owned(acpi.bytes) },
        Chunk { what: "kernel", gpa: load_at, bytes: Cow::Borrowed(&kernel[h.kernel_offset..]) },
    ];
    if let Some((at, bytes)) = initrd {
        chunks.push(Chunk { what: "initrd", gpa: at, bytes: Cow::Borrowed(bytes) });
    }
    check_layout(&chunks, ram)?;
    Ok(Loaded { chunks, entry: entry_state(load_at) })
}

fn check_layout(chunks: &[Chunk], ram: u64) -> Result<(), LoadError> {
    let regions = ram_regions(ram)?;
    for c in chunks {
        let len = c.bytes.len() as u64;
        if !regions.iter().any(|r| c.gpa >= r.gpa && c.gpa + len <= r.gpa + r.size) {
            return Err(LoadError::OutsideRam { what: c.what, gpa: c.gpa, len });
        }
    }
    for (i, a) in chunks.iter().enumerate() {
        for b in &chunks[i + 1..] {
            if a.gpa < b.gpa + b.bytes.len() as u64 && b.gpa < a.gpa + a.bytes.len() as u64 {
                return Err(LoadError::Overlap { a: a.what, b: b.what });
            }
        }
    }
    Ok(())
}

/// An ISA interrupt: one wire to the 8259 and to the IOAPIC input it is routed to.
struct IsaLine {
    pic: Arc<dyn IrqLine>,
    gsi: Arc<dyn IrqLine>,
}

impl IrqLine for IsaLine {
    fn set(&self, level: bool) {
        self.pic.set(level);
        self.gsi.set(level);
    }
}

/// The 8259's INTR output: not delivered (see the module docs).
struct PicOutput;

impl IrqLine for PicOutput {
    fn set(&self, _: bool) {}
}

/// Port `0x80`, the POST diagnostic port Linux writes for its I/O delays: accepted, never read.
struct PostPort;

impl PioDevice for PostPort {
    fn read(&self, _: u16, data: &mut [u8]) {
        data.fill(0xff);
    }
    fn write(&self, _: u16, _: &[u8]) {}
}

/// The PCI configuration mechanism on the port bus: `0xcf8` (4-byte accesses only) and
/// `0xcfc`-`0xcff` (any width).
struct PciPorts(Arc<PciBus>);

const PCI_ADDRESS: u16 = 0xcf8;
const PCI_DATA: u16 = 0xcfc;

impl PioDevice for PciPorts {
    fn read(&self, port: u16, data: &mut [u8]) {
        if port == PCI_ADDRESS && data.len() == 4 {
            data.copy_from_slice(&self.0.config_address_read().to_le_bytes());
        } else if (PCI_DATA..PCI_DATA + 4).contains(&port) {
            self.0.config_data_read((port - PCI_DATA) as u8, data);
        } else {
            data.fill(0xff);
        }
    }

    fn write(&self, port: u16, data: &[u8]) {
        if port == PCI_ADDRESS && data.len() == 4 {
            self.0.config_address_write(u32::from_le_bytes([data[0], data[1], data[2], data[3]]));
        } else if (PCI_DATA..PCI_DATA + 4).contains(&port) {
            self.0.config_data_write((port - PCI_DATA) as u8, data);
        }
    }
}

/// The board's devices on their buses. Built once; the buses move into the vCPUs' shared
/// dispatch (`crate::vcpu::Cpus`), the devices stay reachable through their `Arc`s.
pub struct Board {
    pub mmio: Bus,
    pub pio: PioBus,
    pub ioapic: Arc<Ioapic>,
    pub pic: Arc<Pic>,
    pub pit: Arc<Pit>,
    pub rtc: Arc<Rtc>,
    pub hpet: Arc<Hpet>,
    pub pm: Arc<Pm>,
    pub uart: Arc<Uart>,
    pub pci: Arc<PciBus>,
    /// Where PCI functions' MSI-X messages go: the same local APICs the IOAPIC injects into.
    pub msi: Arc<MsiInject>,
}

/// The goldfish address space's config space, with the class and subsystem that the stock emulator's has (`other`, not a memory controller).
fn address_space_config(regs: u64, area: (u64, u64)) -> ConfigSpace {
    let (vendor, device) = SUBSYSTEM_QEMU;
    ConfigSpace::new(PciFunction {
        vendor: goldfish_as::VENDOR,
        device: goldfish_as::DEVICE,
        class: 0x00_ff_00,
        bars: vec![
            (0, Bar { kind: BarKind::Mem32, addr: regs, size: goldfish_as::REGS_SIZE }),
            (1, Bar { kind: BarKind::Mem64Prefetch, addr: area.0, size: area.1 }),
        ],
    })
    .with_subsystem(vendor, device)
}

impl Board {
    /// The board's devices: interrupts go out through `inject` (the hypervisor's local APICs),
    /// timers count `time`, the UART writes the guest console to `console`, and power-off and
    /// reset go to `power`.
    pub fn new(inject: Arc<dyn Inject>, time: Arc<dyn GuestNanos>, console: Box<dyn Write + Send>, power: PowerSignal) -> Board {
        let ioapic = Arc::new(Ioapic::new(inject.clone()));
        let pic = Arc::new(Pic::new(Arc::new(PicOutput)));
        let isa = |irq: u8| -> Arc<dyn IrqLine> {
            let gsi = if irq == 0 { 2 } else { u32::from(irq) };
            Arc::new(IsaLine { pic: pic.line(irq), gsi: ioapic.gsi(gsi) })
        };
        let pit = Arc::new(Pit::new(time.clone(), isa(0)));
        let rtc = Arc::new(Rtc::new(time.clone(), isa(RTC_IRQ)));
        let pm = Arc::new(Pm::new(time.clone(), isa(SCI_IRQ), power));
        let uart = Arc::new(Uart::new(isa(COM1_IRQ), console));
        let hpet = Arc::new(Hpet::new(time, (0..IOAPIC_GSIS).map(|n| ioapic.gsi(n)).collect()));
        let pci = Arc::new(PciBus::pc());
        let msi = Arc::new(MsiInject(inject.clone()));

        let mut pio = PioBus::new();
        pio.insert(MASTER_CMD, 2, pic.clone());
        pio.insert(SLAVE_CMD, 2, pic.clone());
        pio.insert(ELCR, 2, pic.clone());
        pio.insert(PIT_BASE, 4, pit.clone());
        pio.insert(PORT_B, 1, pit.clone());
        pio.insert(RTC_INDEX, 2, rtc.clone());
        pio.insert(0x80, 1, Arc::new(PostPort));
        pio.insert(PM1A_EVT, 4, pm.clone());
        pio.insert(PM1A_CNT, 2, pm.clone());
        pio.insert(PM_TMR, 4, pm.clone());
        pio.insert_sized(RESET_PORT, 1, Widths::BYTE, pm.clone());
        let ports = Arc::new(PciPorts(pci.clone()));
        pio.insert_sized(PCI_ADDRESS, 4, Widths::DWORD, ports.clone());
        pio.insert(PCI_DATA, 4, ports);
        pio.insert(COM1, 8, uart.clone());

        let mut mmio = Bus::new();
        mmio.insert(IOAPIC_BASE, IOAPIC_SIZE, ioapic.clone());
        mmio.insert(HPET_BASE, HPET_SIZE, hpet.clone());
        Board { mmio, pio, ioapic, pic, pit, rtc, hpet, pm, uart, pci, msi }
    }

    /// Puts `dev` behind a virtio-pci function at 00:`slot`.0: BARs in the slot's window of the PCI
    /// hole ([`pci_slot_bars`]), INTx on the GSI the DSDT's `_PRT` routes INTA of `slot` to,
    /// MSI-X to the local APICs. Before the guest runs: the buses move into the vCPUs' dispatch
    /// after this.
    pub fn add_virtio_pci(&mut self, slot: u8, dev: Box<dyn VirtioDevice>, mem: Arc<GuestRam>) -> Arc<VirtioPci> {
        let (msix, cfg) = pci_slot_bars(slot);
        let intx = self.ioapic.gsi(pci_intx_gsi(slot, 0));
        let f = VirtioPci::new(dev, mem, intx, self.msi.clone(), VirtioPciBars { msix, cfg });
        self.pci.add(slot, 0, f.clone());
        for (base, len, region) in f.regions() {
            self.mmio.insert(base, len, region);
        }
        f
    }

    /// Puts the goldfish address space at 00:`slot`.0: `dev`'s registers in the slot's window of the
    /// PCI hole, its `area` at (base, size) in the window above RAM, where the caller maps it.
    pub fn add_address_space(&mut self, slot: u8, dev: Arc<GoldfishAddressSpace>, area: (u64, u64)) {
        let (regs, _) = pci_slot_bars(slot);
        let config = address_space_config(regs, area);
        self.pci.add(slot, 0, Arc::new(Mutex::new(config)));
        self.mmio.insert(regs, goldfish_as::REGS_SIZE, dev);
    }

    /// Puts an Intel HDA at 00:`slot`.0, its registers in the slot's window of the PCI hole and its INTA on
    /// the slot's GSI: `card` makes the device on that line.
    pub fn add_hda(&mut self, slot: u8, card: impl FnOnce(Arc<dyn IrqLine>) -> std::io::Result<IntelHda>) -> std::io::Result<()> {
        let (regs, _) = pci_slot_bars(slot);
        let function = PciFunction {
            vendor: intel_hda::VENDOR,
            device: intel_hda::DEVICE,
            class: intel_hda::CLASS,
            bars: vec![(0, Bar { kind: BarKind::Mem32, addr: regs, size: intel_hda::BAR_SIZE })],
        };
        let (vendor, device) = intel_hda::SUBSYSTEM;
        let config = ConfigSpace::with_interrupt_pin(function, 1).with_subsystem(vendor, device);
        let card = card(self.ioapic.gsi(pci_intx_gsi(slot, 0)))?;
        self.pci.add(slot, 0, Arc::new(Mutex::new(config)));
        self.mmio.insert(regs, intel_hda::BAR_SIZE, Arc::new(card));
        Ok(())
    }

    /// Lets the guest suspend to RAM (S3): its write to the PM block returns when the CMOS alarm goes off, someone rouses the guest
    /// ([`GuestClock::rouse`]) or `machine` stops.
    pub fn sleeps(&self, clock: &Arc<GuestClock>, machine: Arc<OnceLock<Weak<Cpus>>>) {
        let rtc = Arc::downgrade(&self.rtc);
        clock.set_alarm(Box::new(move || rtc.upgrade()?.next_alarm_ns()));
        let clock = clock.clone();
        self.pm.on_sleep(Box::new(move || {
            // Without a machine there is nobody to wake.
            clock.sleep(BOOT_CPU, || machine.get().and_then(Weak::upgrade).is_none_or(|cpus| cpus.is_stopping()));
        }));
    }

    /// The thread state that drives the PIT, the RTC and the HPET over `time` (the same clock the
    /// board was built with), with each device's waker set to it.
    pub fn timers(&self, time: Arc<dyn GuestNanos>) -> Arc<Timers> {
        let (pit, rtc, hpet) = (self.pit.clone(), self.rtc.clone(), self.hpet.clone());
        let polls: Vec<Poll> = vec![Arc::new(move || pit.poll()), Arc::new(move || rtc.poll()), Arc::new(move || hpet.poll())];
        let timers = Arc::new(Timers::new(time, polls));
        self.pit.set_waker(timers.waker());
        self.rtc.set_waker(timers.waker());
        self.hpet.set_waker(timers.waker());
        timers
    }
}

/// The vCPU that suspends the guest: Linux takes the others offline first.
const BOOT_CPU: usize = 0;

/// A timer's poll: fires what is due and answers the guest time to be called again at, or `None`
/// while nothing is armed.
pub type Poll = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// The longest the timer thread sleeps to a deadline: the guest's clock may run at another pace
/// than the host's by then. With nothing armed it sleeps until a guest write arms something.
const LONGEST: Duration = Duration::from_millis(100);

/// Drives the board's timers: polls each, sleeps until the earliest time one asked for or until a
/// guest write moved a schedule ([`Timers::waker`]), and polls again, until [`Timers::stop`].
pub struct Timers {
    time: Arc<dyn GuestNanos>,
    polls: Vec<Poll>,
    /// Set by the waker; the condvar wakes the thread.
    woken: Mutex<bool>,
    cv: Condvar,
    stopped: AtomicBool,
}

impl Timers {
    pub fn new(time: Arc<dyn GuestNanos>, polls: Vec<Poll>) -> Timers {
        Timers { time, polls, woken: Mutex::new(false), cv: Condvar::new(), stopped: AtomicBool::new(false) }
    }

    /// What a device calls after a guest write changed when it wants to be polled.
    pub fn waker(self: &Arc<Self>) -> Waker {
        let weak = Arc::downgrade(self);
        Arc::new(move || {
            if let Some(t) = weak.upgrade() {
                t.wake();
            }
        })
    }

    fn wake(&self) {
        *self.woken.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.cv.notify_all();
    }

    /// Whether a device woke the thread since the last call: what [`Timers::run`]'s sleep looks at,
    /// for the Tear model `x86-timers`.
    #[cfg(feature = "tear")]
    pub fn take_wake(&self) -> bool {
        std::mem::take(&mut *self.woken.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Ends [`Timers::run`].
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.wake();
    }

    /// Polls every timer once and answers how long to sleep before the next round: `None` until
    /// woken, when nothing is armed.
    pub fn poll_once(&self) -> Option<Duration> {
        let next = self.polls.iter().filter_map(|p| p()).min()?;
        Some(Duration::from_nanos(next.saturating_sub(self.time.now_ns())).min(LONGEST))
    }

    /// Runs on the calling thread until [`Timers::stop`].
    pub fn run(&self) {
        while !self.stopped.load(Ordering::SeqCst) {
            match self.poll_once() {
                Some(wait) => self.sleep(wait),
                None => {
                    let woken = self.woken.lock().unwrap_or_else(PoisonError::into_inner);
                    *self.cv.wait_while(woken, |w| !*w).unwrap_or_else(PoisonError::into_inner) = false;
                }
            }
        }
    }

    /// Sleeps until `wait` has passed or a device wakes the thread.
    #[cfg(not(windows))]
    fn sleep(&self, wait: Duration) {
        let woken = self.woken.lock().unwrap_or_else(PoisonError::into_inner);
        let mut woken = self.cv.wait_timeout_while(woken, wait, |w| !*w).unwrap_or_else(PoisonError::into_inner).0;
        *woken = false;
    }

    /// Windows: a condition variable's timeout rounds to the system tick (about 15.6 ms), which
    /// would deliver a 4 ms PIT or HPET tick at 15.6 ms. A short wait sleeps in steps of at most
    /// 1 ms instead (`thread::sleep` uses a high-resolution timer there), checking for a wake
    /// between steps; a long one (nothing due soon) keeps the condition variable.
    #[cfg(windows)]
    fn sleep(&self, wait: Duration) {
        const SHORT: Duration = Duration::from_millis(20);
        const STEP: Duration = Duration::from_millis(1);
        let take = |w: &mut bool| std::mem::replace(w, false);
        if wait >= SHORT {
            let woken = self.woken.lock().unwrap_or_else(PoisonError::into_inner);
            let mut woken = self.cv.wait_timeout_while(woken, wait, |w| !*w).unwrap_or_else(PoisonError::into_inner).0;
            *woken = false;
            return;
        }
        let deadline = std::time::Instant::now() + wait;
        loop {
            if take(&mut self.woken.lock().unwrap_or_else(PoisonError::into_inner)) || self.stopped.load(Ordering::SeqCst) {
                return;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return;
            }
            std::thread::sleep(left.min(STEP));
        }
    }

    /// Runs on a thread of its own.
    pub fn spawn(self: &Arc<Self>) -> std::io::Result<std::thread::JoinHandle<()>> {
        let t = self.clone();
        std::thread::Builder::new().name("x86-timers".into()).spawn(move || {
            crate::device_thread();
            t.run();
        })
    }
}

#[cfg(hv_kvm_x86)]
pub use run::start_with;
#[cfg(hv_kvm_x86)]
pub(crate) use run::{Host, start_on};
#[cfg(hv_x86)]
pub use run::{Running, X86Config, start};

/// The machine on a hypervisor backend.
#[cfg(any(hv_x86, test))]
#[cfg_attr(not(hv_x86), allow(dead_code))]
mod run {
    use std::sync::{Arc, OnceLock, Weak};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use anyhow::Context;
    use emu_hvf::GuestRam;

    use super::{Board, Timers, load};
    use crate::clock::GuestClock;
    use crate::hv::x86::Hypervisor;
    use crate::vcpu::{Cpus, StopReason};
    use crate::x86::acpi::AcpiConfig;
    use crate::x86::boot::ram_regions;
    use crate::x86::layout::HighWindow;
    use crate::x86::pio::PioBus;

    /// What to boot.
    pub struct X86Config {
        /// A bzImage.
        pub kernel: Vec<u8>,
        pub initrd: Option<Vec<u8>>,
        pub cmdline: String,
        /// Bytes of guest RAM.
        pub ram: u64,
        pub cpus: u32,
        /// A PCI window above RAM ([`HighWindow`]) for graphics memory; a host whose CPU has no
        /// room for it is refused.
        pub high_window: bool,
        /// Further ACPI tables ([`AcpiConfig::extra`]).
        pub acpi: Vec<Vec<u8>>,
        /// Where the guest's serial console (COM1) goes.
        pub console: Box<dyn std::io::Write + Send>,
        /// The guest's clock, which drives the vCPUs (on KVM) and the board's timers.
        pub clock: Arc<GuestClock>,
    }

    /// A machine whose vCPUs are running.
    pub struct Running {
        cpus: Arc<Cpus>,
        timers: Arc<Timers>,
        threads: Vec<JoinHandle<()>>,
        hv: Arc<Hypervisor>,
        ram: Arc<GuestRam>,
        /// COM1, for host input to the guest console.
        pub uart: Arc<crate::x86::uart::Uart>,
    }

    impl Running {
        /// Blocks until the machine stops on its own (power-off, reset, a fault) or `timeout`
        /// passes.
        pub fn wait_stop(&self, timeout: Duration) -> Option<StopReason> {
            self.cpus.wait_stop(timeout)
        }

        /// Each vCPU's exit counters, by name.
        pub fn exits(&self) -> Vec<Vec<(&'static str, u64)>> {
            self.cpus.stats.iter().map(|s| s.snapshot().to_vec()).collect()
        }

        /// What the backend did for this guest, in a line for `-verbose`.
        #[cfg(hv_kvm_x86)]
        pub fn summary(&self) -> Option<String> {
            self.hv.summary()
        }

        /// Doorbell stores completed in the kernel.
        #[cfg(hv_kvm_x86)]
        pub(crate) fn kernel_notifies(&self) -> u64 {
            self.hv.kernel_notifies()
        }

        #[cfg_attr(hv_whpx, allow(dead_code))]
        pub(crate) fn cpus(&self) -> &Arc<Cpus> {
            &self.cpus
        }

        /// Stops the machine (if it hasn't stopped) and waits for its threads; the first stop
        /// reason wins.
        pub fn stop(mut self, reason: StopReason) -> StopReason {
            self.stop_threads(reason, |threads| {
                for t in threads {
                    let _ = t.join();
                }
            });
            self.release(&|_| {})
        }

        /// Stops the machine (if it hasn't stopped) and has `join` wait for its threads.
        pub(crate) fn stop_threads(&mut self, reason: StopReason, join: impl FnOnce(Vec<JoinHandle<()>>)) {
            self.cpus.request_stop(reason);
            self.timers.stop();
            join(std::mem::take(&mut self.threads));
        }

        /// Releases a machine whose threads have ended ([`stop_threads`](Self::stop_threads)): the devices
        /// (and their worker threads) one at a time, then the VM, then guest RAM. `step` is told what comes
        /// next. Answers the first stop reason.
        pub(crate) fn release(self, step: &dyn Fn(&str)) -> StopReason {
            let Running { cpus, timers, threads, hv, ram, uart } = self;
            debug_assert!(threads.is_empty(), "the machine's threads still run");
            let reason = cpus.wait_stop(Duration::ZERO).unwrap_or(StopReason::Requested);
            drop((timers, uart));
            // Not `get_mut`: the power button's `Weak` lives in the devices this releases.
            if let Some(mut c) = Arc::into_inner(cpus) {
                // The configuration ports hold the PCI functions too.
                drop(std::mem::replace(&mut c.pio, PioBus::new()));
                std::mem::take(&mut c.bus).release_each(|name| step(&format!("releasing {name}")));
                step("releasing the vCPUs");
            }
            step("destroying the VM");
            drop(hv);
            step("releasing guest RAM");
            drop(ram);
            reason
        }
    }

    /// `len` bytes of RAM in one block, around the device hole when they don't fit below it.
    fn guest_ram(len: u64) -> anyhow::Result<GuestRam> {
        match ram_regions(len)?[..] {
            [low] => GuestRam::new(low.gpa, low.size),
            [low, high] => GuestRam::split(low.gpa, low.size, high.gpa, high.size),
            _ => anyhow::bail!("the board has at most two regions of RAM"),
        }
        .with_context(|| format!("allocating {len:#x} bytes of guest RAM"))
    }

    /// Builds the machine `cfg` describes and starts its vCPUs.
    #[cfg(hv_x86)]
    pub fn start(cfg: X86Config) -> anyhow::Result<Running> {
        start_on(Hypervisor::new(cfg.cpus)?, cfg, |_, _| Ok(()))
    }

    /// [`start`], with the guest's CPU chosen by the caller.
    #[cfg(hv_kvm_x86)]
    pub fn start_with(cpu: crate::hv::x86::Cpu, cfg: X86Config) -> anyhow::Result<Running> {
        start_on(Hypervisor::on(cpu, cfg.cpus)?, cfg, |_, _| Ok(()))
    }

    /// What a device needs of the machine it joins. On Windows nothing joins one yet.
    #[cfg_attr(hv_whpx, allow(dead_code))]
    pub(crate) struct Host<'a> {
        pub(crate) hv: &'a Arc<Hypervisor>,
        pub(crate) ram: &'a Arc<GuestRam>,
        /// The PCI window above RAM ([`X86Config::high_window`]).
        pub(crate) high: Option<HighWindow>,
    }

    /// [`start`] on `hv`, with `attach` adding devices to the board before the vCPUs run.
    pub(crate) fn start_on(
        hv: Hypervisor,
        cfg: X86Config,
        attach: impl FnOnce(&mut Board, &Host) -> anyhow::Result<()>,
    ) -> anyhow::Result<Running> {
        let hv = Arc::new(hv);
        let high = cfg.high_window.then(|| HighWindow::above(cfg.ram, hv.guest_phys_bits())).transpose()?;
        let ram = Arc::new(guest_ram(cfg.ram)?);
        hv.map_ram(&ram).context("mapping guest RAM")?;
        let loaded = load(
            &cfg.kernel,
            cfg.initrd.as_deref(),
            &cfg.cmdline,
            cfg.ram,
            &AcpiConfig { cpus: cfg.cpus, high, sleep: cfg.clock.may_sleep(), extra: cfg.acpi },
        )?;
        for c in &loaded.chunks {
            ram.write(c.gpa, &c.bytes).map_err(|e| anyhow::anyhow!("writing the {} at {:#x}: {e:?}", c.what, c.gpa))?;
        }

        // Left behind by the machine before, after a reset: this one's timers start from real time.
        cfg.clock.unbind();
        #[cfg(hv_kvm_x86)]
        hv.use_clock(&cfg.clock);
        let time = hv.board_time(cfg.clock.clone());
        // Power-off and reset reach the vCPUs, which exist only once the buses are built.
        let stop_to: Arc<OnceLock<Weak<Cpus>>> = Arc::default();
        let power = {
            let stop_to = stop_to.clone();
            Arc::new(move |reason: StopReason| {
                if let Some(cpus) = stop_to.get().and_then(Weak::upgrade) {
                    cpus.request_stop(reason);
                }
            })
        };
        let mut board = Board::new(hv.injector(), time.clone(), cfg.console, power);
        attach(&mut board, &Host { hv: &hv, ram: &ram, high })?;
        if cfg.clock.may_sleep() {
            board.sleeps(&cfg.clock, stop_to.clone());
        }
        let timers = board.timers(time);
        let Board { mmio, pio, ioapic, uart, .. } = board;
        let cpus = Arc::new(Cpus::new(mmio, cfg.cpus as usize, hv.clone()).with_pio(pio));
        let _ = stop_to.set(Arc::downgrade(&cpus));
        let mut threads = vec![timers.spawn()?];
        let eoi = Arc::new(move |vector: u8| ioapic.eoi(vector));
        match hv.start_vcpus(&cpus, &loaded.entry, eoi) {
            Ok(vcpus) => threads.extend(vcpus),
            Err(e) => {
                // Don't leave the timer thread running behind a failed start.
                timers.stop();
                for t in threads {
                    let _ = t.join();
                }
                return Err(e);
            }
        }
        Ok(Running { cpus, timers, threads, hv, ram, uart })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;
    use std::time::Instant;

    use super::*;
    use crate::x86::boot::{BOOT_CS, E820Type, ZERO_PAGE_LEN};
    use crate::x86::inject::Recorder;
    use crate::x86::layout::{ACPI_ADDR, KERNEL_MIN_ADDR, LOW_RAM_END};
    use crate::x86::pio::ManualNanos;
    use crate::x86::probe::{PROBE_LINE, initramfs};
    use emu_hvf::GuestRam;

    /// What a guest on stock reads (emulator 37.3.10, x86 guest compare of 2026-12-30): class 0x00ff00, revision 1, subsystem 1af4:1100.
    #[test]
    fn the_goldfish_address_space_has_stocks_class_and_subsystem() {
        let config = address_space_config(0xfe00_0000, (0x8_0000_0000, 16 << 30));
        let read = |at| {
            let mut b = [0u8; 4];
            config.read(at, &mut b);
            u32::from_le_bytes(b)
        };
        assert_eq!((read(0), read(8), read(0x2c)), (0xf153_607d, 0x00ff_0001, 0x1100_1af4));
        assert_eq!((config.bar_addr(0), config.bar_addr(1)), (0xfe00_0000, 0x8_0000_0000));
    }

    /// A bzImage of `payload` bytes after a 2.15 setup header: 64-bit, relocatable at 16 MiB.
    fn bzimage(payload: usize) -> Vec<u8> {
        let mut b = vec![0u8; 512 * 32 + payload];
        b[0x1f1] = 31; // setup_sects: the payload starts at 32 * 512
        b[0x1fe..0x200].copy_from_slice(&0xaa55u16.to_le_bytes());
        b[0x200] = 0xeb;
        b[0x201] = 0x6a;
        b[0x202..0x206].copy_from_slice(b"HdrS");
        b[0x206..0x208].copy_from_slice(&0x020fu16.to_le_bytes());
        b[0x211] = 0x01;
        b[0x22c..0x230].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
        b[0x230..0x234].copy_from_slice(&0x20_0000u32.to_le_bytes());
        b[0x234] = 1;
        b[0x236..0x238].copy_from_slice(&0x0fu16.to_le_bytes());
        b[0x238..0x23c].copy_from_slice(&2048u32.to_le_bytes());
        b[0x258..0x260].copy_from_slice(&0x100_0000u64.to_le_bytes());
        b[0x260..0x264].copy_from_slice(&0x200_0000u32.to_le_bytes());
        for (i, x) in b[512 * 32..].iter_mut().enumerate() {
            *x = i as u8;
        }
        b
    }

    /// The tables of a machine with `cpus` CPUs and no graphics.
    fn acpi(cpus: u32) -> AcpiConfig {
        AcpiConfig { cpus, high: None, sleep: false, extra: vec![] }
    }

    /// The machine on real KVM with a guest that isn't Linux: it never starts its other CPUs, so
    /// they wait in the kernel for an INIT and SIPI that don't come.
    #[cfg(hv_kvm_x86)]
    mod kvm {
        use std::sync::mpsc::{Receiver, Sender, channel};
        use std::sync::{Mutex, MutexGuard, PoisonError};
        use std::time::{Duration, Instant};

        use super::super::{Running, X86Config, start};
        use super::bzimage;
        use crate::lifecycle::{join_threads, watch_teardown};
        use crate::vcpu::StopReason;
        use crate::x86::layout::{PM1A_CNT, RESET_PORT, SLP_TYP_S5};
        use crate::x86::pm::{SLP_EN, SLP_TYP_SHIFT};

        /// One test at a time: `cargo test` runs them as threads of one process, and [`held`] reads
        /// what the whole process has.
        fn alone() -> MutexGuard<'static, ()> {
            static ONE: Mutex<()> = Mutex::new(());
            ONE.lock().unwrap_or_else(PoisonError::into_inner)
        }

        struct Console(Sender<u8>);

        impl std::io::Write for Console {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                for &b in b {
                    let _ = self.0.send(b);
                }
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        /// A console whose write, on the vCPU's thread, waits until told to go on.
        struct Stuck(Console, Receiver<()>);

        impl std::io::Write for Stuck {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                let n = self.0.write(b);
                let _ = self.1.recv();
                n
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        /// Boots `cpus` CPUs into `code` at the 64-bit entry point and waits for the byte it prints on
        /// COM1.
        fn boot(cpus: u32, code: &[u8]) -> Running {
            let (tx, rx) = channel();
            boot_on(cpus, code, Box::new(Console(tx)), &rx)
        }

        /// [`boot`], with COM1 on `console`, which passes what it gets on to `rx`.
        fn boot_on(cpus: u32, code: &[u8], console: Box<dyn std::io::Write + Send>, rx: &Receiver<u8>) -> Running {
            let mut kernel = bzimage(0x1000);
            let entry = 512 * 32 + 0x200;
            kernel[entry..entry + code.len()].copy_from_slice(code);
            let cfg = X86Config {
                kernel,
                initrd: None,
                cmdline: String::new(),
                ram: 64 << 20,
                cpus,
                high_window: false,
                acpi: Vec::new(),
                console,
                clock: Default::default(),
            };
            let running = start(cfg).expect("start");
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(b'\n'), "the guest's byte on COM1");
            running
        }

        /// Stops `running` and answers why it stopped, checking that every thread is gone at once.
        fn stop(running: Running) -> StopReason {
            let asked = Instant::now();
            let reason = running.stop(StopReason::Requested);
            assert!(asked.elapsed() < Duration::from_secs(1), "took {:?} to stop", asked.elapsed());
            reason
        }

        /// mov dx, 0x3f8; mov al, '\n'; out dx, al (COM1 passes output on at the end of a line)
        const PRINT: [u8; 7] = [0x66, 0xba, 0xf8, 0x03, 0xb0, b'\n', 0xee];

        #[test]
        #[ignore = "needs /dev/kvm (x86_64)"]
        fn it_stops_at_once_with_cpus_the_guest_never_started() {
            let _alone = alone();
            // A CPU halted for good and one that never leaves the guest, each with idle siblings.
            for (cpus, park) in [(1, [0xf4, 0xeb, 0xfd]), (8, [0xf4, 0xeb, 0xfd]), (8, [0x90, 0xeb, 0xfe])] {
                assert_eq!(stop(boot(cpus, &[&PRINT[..], &park].concat())), StopReason::Requested, "{cpus} CPUs");
            }
        }

        /// A vCPU thread that doesn't return, held in a device, is named at the limit, and the machine
        /// is released only once the thread ended (#5170).
        #[test]
        #[ignore = "needs /dev/kvm (x86_64)"]
        fn a_vcpu_thread_that_does_not_return_is_named_at_the_limit() {
            let _alone = alone();
            let ((tx, rx), (go_on, held)) = (channel(), channel());
            let console = Box::new(Stuck(Console(tx), held));
            let mut running = boot_on(2, &[&PRINT[..], &[0xf4, 0xeb, 0xfd]].concat(), console, &rx);
            let (named, stuck) = channel();
            // 2 s: the timers' thread, joined first, ends well within it.
            let _watch = watch_teardown(20, move |step| {
                named.send(step.to_owned()).expect("the test listens");
                go_on.send(()).expect("the console waits");
            });
            running.stop_threads(StopReason::Reset, |threads| join_threads(threads, false));
            assert_eq!(stuck.try_recv().as_deref(), Ok("joining vcpu0"));
            assert_eq!(running.release(&|_| {}), StopReason::Reset);
        }

        /// What this process holds of a machine: its threads but this one, by name, and its KVM file
        /// descriptors (the VM, whose end frees its memory slots, and the vCPUs).
        fn held() -> Vec<String> {
            let mut held = Vec::new();
            for task in std::fs::read_dir("/proc/self/task").expect("tasks").flatten() {
                let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
                if ["vcpu", "x86-timers", "virtio", "kvm"].iter().any(|p| name.starts_with(p)) {
                    held.push(name.trim().to_owned());
                }
            }
            let fds = std::fs::read_dir("/proc/self/fd").expect("fds").flatten().filter_map(|f| std::fs::read_link(f.path()).ok());
            held.extend(fds.map(|l| l.display().to_string()).filter(|l| l.contains("kvm")));
            held
        }

        /// mov dx, `port`; mov ax, `value`; out dx, ax (or al, for a byte)
        fn store(port: u16, value: u16, byte: bool) -> Vec<u8> {
            let (p, v) = (port.to_le_bytes(), value.to_le_bytes());
            let mut code = vec![0x66, 0xba, p[0], p[1], 0x66, 0xb8, v[0], v[1]];
            code.extend(if byte { &[0xee][..] } else { &[0x66, 0xef] });
            code
        }

        /// Each way a guest ends: the reason the machine reports, and nothing of it left after.
        #[test]
        #[ignore = "needs /dev/kvm (x86_64)"]
        fn each_way_a_guest_ends_is_told_and_leaves_nothing() {
            let _alone = alone();
            const PARK: [u8; 3] = [0xf4, 0xeb, 0xfd];
            let s5 = SLP_EN | u16::from(SLP_TYP_S5) << SLP_TYP_SHIFT;
            let ways: [(&str, Vec<u8>, Option<StopReason>); 4] = [
                ("ACPI S5", store(PM1A_CNT, s5, false), Some(StopReason::PowerOff)),
                ("the reset port", store(RESET_PORT, 6, true), Some(StopReason::Reset)),
                // ud2: the entry state has no interrupt table, so the fault's fault faults too.
                ("a triple fault", vec![0x0f, 0x0b], None),
                ("a stop from the host", Vec::new(), Some(StopReason::Requested)),
            ];
            for (way, code, want) in ways {
                let running = boot(4, &[&PRINT[..], &code, &PARK].concat());
                if want == Some(StopReason::Requested) {
                    // Only a guest that waits for the host surely runs still: the others may be gone by now.
                    assert!(held().len() > 4, "{way}: the machine's threads and descriptors are seen");
                } else {
                    assert!(running.wait_stop(Duration::from_secs(5)).is_some(), "{way}: still running");
                }
                let reason = stop(running);
                match want {
                    Some(want) => assert_eq!(reason, want, "{way}"),
                    // Told with where it was, not taken for a reboot, which would hide it in a boot loop.
                    None => assert!(matches!(&reason, StopReason::Fault(why) if why.contains("vcpu0: triple fault")), "{way}: {reason:?}"),
                }
                // A joined thread can stay listed for a moment.
                let since = Instant::now();
                while !held().is_empty() {
                    assert!(since.elapsed() < Duration::from_secs(1), "{way}: left {:?}", held());
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// The machine from start to stop with a guest of a few instructions, on a backend that needs nothing of the host.
    mod on_any_host {
        use std::sync::mpsc::{Receiver, channel};

        use super::super::run::{Host, Running, X86Config, start_on};
        use super::*;
        use crate::hv::x86::Hypervisor;
        use crate::vcpu::StopReason;
        use crate::x86::layout::SLP_TYP_S5;
        use crate::x86::pm::{SLP_EN, SLP_TYP_SHIFT};

        struct Bytes(std::sync::mpsc::Sender<u8>);

        impl Write for Bytes {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                for byte in b {
                    let _ = self.0.send(*byte);
                }
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        fn boot(hv: Hypervisor, code: &[u8]) -> (Running, Receiver<u8>) {
            boot_with(hv, &[(ENTRY, code)], |_, _| ())
        }

        /// A port of the tests' own: each byte the guest writes there is told at once, while COM1's wait for the end of the line.
        const SAY: u16 = 0xe9;

        struct Say(Mutex<std::sync::mpsc::Sender<u8>>);

        impl crate::x86::pio::PioDevice for Say {
            fn read(&self, _: u16, data: &mut [u8]) {
                data.fill(0);
            }
            fn write(&self, _: u16, data: &[u8]) {
                let _ = self.0.lock().expect("no panic").send(data[0]);
            }
        }

        /// [`boot_with`], and what the guest writes to [`SAY`].
        fn boot_to_say(hv: Hypervisor, parts: &[(usize, &[u8])], attach: impl FnOnce(&mut Board, &Host)) -> (Running, Receiver<u8>) {
            let (tx, said) = channel();
            let (running, _) = boot_with(hv, parts, |board, host| {
                board.pio.insert(SAY, 1, Arc::new(Say(Mutex::new(tx))));
                attach(board, host);
            });
            (running, said)
        }

        /// Where the kernel's payload is, and where its first instruction is in that.
        const PAYLOAD: u64 = 0x100_0000;
        const ENTRY: usize = 0x200;

        /// Boots a kernel with each of `parts` at its offset in the payload.
        fn boot_with(hv: Hypervisor, parts: &[(usize, &[u8])], attach: impl FnOnce(&mut Board, &Host)) -> (Running, Receiver<u8>) {
            boot_cpus(hv, 1, parts, attach)
        }

        /// [`boot_with`] on a backend with `cpus` CPUs. Only the first runs until the guest starts the others.
        fn boot_cpus(
            hv: Hypervisor,
            cpus: u32,
            parts: &[(usize, &[u8])],
            attach: impl FnOnce(&mut Board, &Host),
        ) -> (Running, Receiver<u8>) {
            let mut kernel = bzimage(0x1000);
            for (at, bytes) in parts {
                kernel[512 * 32 + at..][..bytes.len()].copy_from_slice(bytes);
            }
            let (tx, rx) = channel();
            let cfg = X86Config {
                kernel,
                initrd: None,
                cmdline: String::new(),
                ram: 64 << 20,
                cpus,
                high_window: false,
                acpi: Vec::new(),
                console: Box::new(Bytes(tx)),
                clock: Default::default(),
            };
            let attach = |board: &mut Board, host: &Host| {
                attach(board, host);
                Ok(())
            };
            (start_on(hv, cfg, attach).expect("start"), rx)
        }

        /// simee's own CPU, each way it runs code here.
        fn soft() -> Vec<Hypervisor> {
            use crate::hv::soft_x86::Engine;
            // Translated code needs the host it was made for.
            let translate = cfg!(all(target_os = "linux", target_arch = "x86_64")).then_some(Engine::Translate);
            let on = |engine| Hypervisor::Soft(Arc::new(crate::hv::soft_x86::Hypervisor::new(1, engine)));
            [Engine::Interpret].into_iter().chain(translate).map(on).collect()
        }

        const PATIENCE: Duration = Duration::from_secs(20);

        /// The guest calls a function over and over, and says when it answers something else. A device writes the function anew:
        /// what was translated from it has to go.
        #[test]
        fn code_that_a_device_writes_is_what_runs_next() {
            let code = [
                0x31, 0xc9, // xor ecx, ecx
                0x66, 0xba, 0xe9, 0, // mov dx, SAY
                0xe8, 0x09, 0, 0, 0, // again: call function
                0x38, 0xc8, // cmp al, cl
                0x74, 0xf7, // je again
                0x88, 0xc1, // mov cl, al
                0xee, // out dx, al
                0xeb, 0xf2, // jmp again
                0xb0, b'a', // function: mov al, 'a'
                0xc3, // ret
            ];
            for hv in soft() {
                let mut ram = None;
                let (running, said) = boot_to_say(hv, &[(ENTRY, &code)], |_, host| ram = Some(host.ram.clone()));
                let ram = ram.expect("attached");
                assert_eq!(said.recv_timeout(PATIENCE), Ok(b'a'));
                for letter in b'b'..=b'z' {
                    ram.write(PAYLOAD + ENTRY as u64 + 21, &[letter]).expect("in RAM");
                    assert_eq!(said.recv_timeout(PATIENCE), Ok(letter), "{}", char::from(letter));
                }
                running.stop(StopReason::Requested);
            }
        }

        /// A line that stays up interrupts again after each EOI, which has to come back from the CPU to the IOAPIC, and no more
        /// once it is down.
        #[test]
        fn a_level_interrupt_comes_again_after_its_eoi_while_the_line_is_up() {
            const HANDLER: usize = ENTRY + 0x43;
            const IDT: usize = 0x800;
            const VECTOR: usize = 0x31;
            let code = [
                0xbb, 0, 0, 0xe0, 0xfe, // mov ebx, 0xfee00000
                0xc7, 0x83, 0xf0, 0, 0, 0, 0xff, 1, 0, 0, // mov dword [rbx + 0xf0], 0x1ff: the APIC is on
                0x0f, 0x01, 0x1d, 0x23, 0, 0, 0, // lidt [table]
                0xb9, 0, 0, 0xc0, 0xfe, // mov ecx, 0xfec00000
                0xc7, 0x01, 0x27, 0, 0, 0, // mov dword [rcx], 0x27: input 11, to APIC 0
                0xc7, 0x41, 0x10, 0, 0, 0, 0, // mov dword [rcx + 0x10], 0
                0xc7, 0x01, 0x26, 0, 0, 0, // mov dword [rcx], 0x26
                0xc7, 0x41, 0x10, 0x31, 0x80, 0, 0,    // mov dword [rcx + 0x10], 0x8031: level, vector 0x31
                0xfb, // sti
                0xf4, // again: hlt
                0xeb, 0xfd, // jmp again
                0x1f, 0x03, 0, 0x08, 0, 0x01, 0, 0, 0, 0, // table: the limit and address of the IDT
                0x50, 0x52, // push rax; push rdx
                0x66, 0xba, 0xe9, 0, // mov dx, SAY
                0xb0, b'i', // mov al, 'i'
                0xee, // out dx, al
                0xc7, 0x83, 0xb0, 0, 0, 0, 0, 0, 0, 0, // mov dword [rbx + 0xb0], 0: EOI
                0x5a, 0x58, // pop rdx; pop rax
                0x48, 0xcf, // iretq
            ];
            let handler = PAYLOAD + HANDLER as u64;
            let mut gate = [0; 16];
            gate[..2].copy_from_slice(&(handler as u16).to_le_bytes());
            gate[2..4].copy_from_slice(&BOOT_CS.to_le_bytes());
            gate[5] = 0x8e; // present, an interrupt gate
            gate[6..8].copy_from_slice(&((handler >> 16) as u16).to_le_bytes());
            for hv in soft() {
                let mut ioapic = None;
                let parts: [(usize, &[u8]); 2] = [(ENTRY, &code), (IDT + VECTOR * 16, &gate)];
                let (running, said) = boot_to_say(hv, &parts, |board, _| ioapic = Some(board.ioapic.clone()));
                let line = ioapic.expect("attached").gsi(11);
                for _ in 0..3 {
                    line.set(true);
                    for n in 0..5 {
                        assert_eq!(said.recv_timeout(PATIENCE), Ok(b'i'), "{n}");
                    }
                    line.set(false);
                    // What was sent before that, and then silence.
                    while said.recv_timeout(Duration::from_millis(200)).is_ok() {}
                }
                assert!(running.wait_stop(Duration::ZERO).is_none(), "it still runs");
                running.stop(StopReason::Requested);
            }
        }

        /// Blobs come and go at one place of the GPU's window. The guest reads each, writes to it, and finds nothing in between.
        #[cfg(unix)]
        #[test]
        fn the_guest_reaches_a_blob_while_it_is_mapped() {
            use std::io::Write as _;
            use std::os::unix::fs::FileExt;

            use crate::hv::x86::{map_on, map_pages_on, unmap_on};
            use crate::virtio::blob_window::{BlobWindow, HvWindow, Slots};
            use crate::virtio::gpu::ShmWindow;

            const WINDOW: u64 = 0xd000_0000;
            const LEN: usize = 0x4000;
            let code = [
                0xbb, 0, 0, 0, 0xd0, // mov ebx, 0xd0000000
                0x31, 0xc9, // xor ecx, ecx
                0x66, 0xba, 0xe9, 0, // mov dx, SAY
                0x8a, 0x03, // again: mov al, [rbx]
                0x38, 0xc8, // cmp al, cl
                0x74, 0xfa, // je again
                0x88, 0xc1, // mov cl, al
                0x88, 0x43, 0x01, // mov [rbx + 1], al
                0xee, // out dx, al
                0xeb, 0xf2, // jmp again
            ];
            for (i, hv) in soft().into_iter().enumerate() {
                let Hypervisor::Soft(cpu) = &hv else { panic!("ours") };
                let (cpu, on_pages, on_unmap) = (cpu.clone(), cpu.clone(), cpu.clone());
                let (running, said) = boot_to_say(hv, &[(ENTRY, &code)], |_, _| ());
                let path = std::env::temp_dir().join(format!("emu-window-{}-{i}", std::process::id()));
                let mut blob = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).expect("file");
                std::fs::remove_file(&path).expect("unlinked");
                blob.write_all(&[b'x'; LEN]).expect("fill");
                let exported = blob.try_clone().expect("a descriptor");
                let kvm = |_, _| -> Result<(), String> { panic!("KVM was asked") };
                let slots = Slots {
                    map: Box::new(move |host, at| map_on(cpu.running(), host, at, kvm).map_err(|e| e.to_string())),
                    pages: Box::new(move |host, at| map_pages_on(on_pages.running(), host, at, kvm).map_err(|e| e.to_string())),
                    unmap: Box::new(move |at, len| {
                        unmap_on(on_unmap.running(), at, len, |_, _| -> Result<(), String> { panic!("KVM was asked") })
                            .map_err(|e| e.to_string())
                    }),
                };
                // Blob 8 has no descriptor, and the renderer's pages of it are some RAM.
                let ram = emu_hvf::GuestRam::new(0, LEN as u64).expect("ram");
                let renderers = ram.host_range(0, LEN).expect("all of it");
                let window = BlobWindow::new(
                    HvWindow::new(WINDOW, 4096, slots),
                    Box::new(move |id| match id {
                        7 => exported.try_clone().map(Into::into).map_err(|e| e.to_string()),
                        _ => Err("no blob to export".into()),
                    }),
                    Box::new(move |_| Ok(renderers)),
                );
                let said_no = window.map(8, None, 0, LEN).expect_err("nobody keeps the renderer's pages");
                assert!(said_no.contains("simee's own CPU"), "{said_no}");
                for letter in *b"xyz" {
                    blob.write_all_at(&[letter, 0], 0).expect("fill");
                    window.map(7, None, 0, LEN).expect("mapped");
                    assert_eq!(said.recv_timeout(PATIENCE), Ok(letter));
                    // The guest says it after the store.
                    let mut stored = [0];
                    blob.read_exact_at(&mut stored, 1).expect("read");
                    assert_eq!(stored, [letter]);
                    window.unmap(0, LEN).expect("unmapped");
                    // Nothing is there, which reads as 0 on the bus.
                    assert_eq!(said.recv_timeout(PATIENCE), Ok(0));
                    let mut stored = [0];
                    blob.read_exact_at(&mut stored, 1).expect("read");
                    assert_eq!(stored, [letter], "the store after the unmapping isn't the blob's");
                }
                running.stop(StopReason::Requested);
            }
        }

        /// mov dx, `port`; mov al, `value`; out dx, al
        fn out8(port: u16, value: u8) -> Vec<u8> {
            let [low, high] = port.to_le_bytes();
            vec![0x66, 0xba, low, high, 0xb0, value, 0xee]
        }

        /// mov dx, `port`; in al, dx
        fn in8(port: u16) -> Vec<u8> {
            let [low, high] = port.to_le_bytes();
            vec![0x66, 0xba, low, high, 0xec]
        }

        /// Says "k" on COM1, which it has from the UART's scratch register, and stops by `end`.
        fn guest(end: &[u8]) -> Vec<u8> {
            // The scratch register reads as it was written, with AL changed in between.
            let echo = [out8(COM1 + 7, b'k'), vec![0xb0, 0], in8(COM1 + 7), vec![0x66, 0xba, 0xf8, 0x03, 0xee]].concat();
            // hlt; jmp to the hlt
            [&echo[..], &out8(COM1, b'\n'), end, &[0xf4, 0xeb, 0xfd]].concat()
        }

        #[test]
        fn a_guest_uses_the_port_bus_and_each_way_it_ends_is_told() {
            let s5 = (SLP_EN | u16::from(SLP_TYP_S5) << SLP_TYP_SHIFT).to_le_bytes();
            let [low, high] = PM1A_CNT.to_le_bytes();
            let ways: [(&str, Vec<u8>, Option<StopReason>); 4] = [
                // mov dx, PM1A_CNT; mov ax, s5; out dx, ax
                ("ACPI S5", vec![0x66, 0xba, low, high, 0x66, 0xb8, s5[0], s5[1], 0x66, 0xef], Some(StopReason::PowerOff)),
                ("the reset port", out8(RESET_PORT, 6), Some(StopReason::Reset)),
                ("a triple fault", vec![0x0f, 0x0b], None),
                ("a stop from the host", Vec::new(), Some(StopReason::Requested)),
            ];
            let backends: [fn() -> Hypervisor; 2] = [
                || Hypervisor::Stub(Default::default()),
                || Hypervisor::Soft(Arc::new(crate::hv::soft_x86::Hypervisor::new(1, crate::hv::soft_x86::Engine::Interpret))),
            ];
            for ((way, end, want), backend) in ways.iter().flat_map(|way| backends.map(|b| (way.clone(), b))) {
                let (running, said) = boot(backend(), &guest(&end));
                let said: Vec<u8> = (0..2).map(|_| said.recv_timeout(Duration::from_secs(10)).expect(way)).collect();
                assert_eq!(said, b"k\n", "{way}");
                if want != Some(StopReason::Requested) {
                    assert!(running.wait_stop(Duration::from_secs(10)).is_some(), "{way}: still running");
                }
                let exits = running.exits();
                let count = |name: &str| exits[0].iter().find(|(n, _)| *n == name).map(|(_, count)| *count);
                assert!(count("pio_write") >= Some(3) && count("pio_read") == Some(1), "{way}: {exits:?}");
                let asked = Instant::now();
                let reason = running.stop(StopReason::Requested);
                assert!(asked.elapsed() < Duration::from_secs(5), "{way}: took {:?} to stop", asked.elapsed());
                match want {
                    Some(want) => assert_eq!(reason, want, "{way}"),
                    None => assert!(matches!(&reason, StopReason::Fault(why) if why.contains("vcpu0: triple fault")), "{way}: {reason:?}"),
                }
            }
        }

        /// The second CPU's first instructions are 16-bit ones in the page its startup IPI names (SDM 3A, 11.4.4).
        #[test]
        fn a_guest_starts_its_second_cpu() {
            use crate::hv::soft_x86::{Engine, Hypervisor as Soft};
            const PAGE: u32 = 0x8000;
            // mov dx, 0x3f8; mov al, "2"; out dx, al; mov al, "\n"; out dx, al; hlt; jmp to the hlt
            let second = [0xba, 0xf8, 0x03, 0xb0, b'2', 0xee, 0xb0, b'\n', 0xee, 0xf4, 0xeb, 0xfd];
            // mov dword [at], value
            let store = |at: u32, value: [u8; 4]| [&[0xc7, 0x04, 0x25][..], &at.to_le_bytes(), &value].concat();
            // mov eax, the local APIC; mov dword [rax + register], value
            let apic = |register: u32, value: u32| {
                [&[0xb8, 0, 0, 0xe0, 0xfe, 0xc7, 0x80][..], &register.to_le_bytes(), &value.to_le_bytes()].concat()
            };
            let mut code: Vec<u8> = Vec::new();
            for (at, word) in (PAGE..).step_by(4).zip(second.as_chunks().0) {
                code.extend(store(at, *word));
            }
            // To the APIC with number 1: an INIT, then a startup IPI.
            for (register, value) in [(0xf0, 0x1ff), (0x310, 1 << 24), (0x300, 0x4500), (0x300, 0x4600 | PAGE >> 12)] {
                code.extend(apic(register, value));
            }
            code.extend([0xf4, 0xeb, 0xfd]);

            let mut engines = vec![Engine::Interpret];
            if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                engines.push(Engine::Translate);
            }
            for engine in engines {
                let (running, console) = boot_cpus(Hypervisor::Soft(Arc::new(Soft::new(2, engine))), 2, &[(ENTRY, &code)], |_, _| ());
                assert_eq!(console.recv_timeout(Duration::from_secs(10)), Ok(b'2'), "{engine:?}");
                assert_eq!(running.exits().len(), 2, "{engine:?}");
                assert_eq!(running.stop(StopReason::Requested), StopReason::Requested, "{engine:?}");
            }
        }

        /// The counter behind the guest's TSC, moved by hand.
        #[derive(Default)]
        struct Counter(std::sync::atomic::AtomicU64);

        impl emu_x86soft::Clock for Counter {
            fn now(&self) -> Option<u64> {
                Some(self.0.load(Ordering::SeqCst))
            }
        }

        /// Linux compares the two about twice a second, and does without the TSC once they disagree by a fraction of a
        /// millisecond (#4830).
        #[test]
        fn a_guest_sees_its_hpet_and_its_tsc_go_at_one_rate() {
            // mov eax, 0xfed00000; mov dword [rax + 0x10], 1: the HPET counts.
            let enable = [0xb8, 0, 0, 0xd0, 0xfe, 0xc7, 0x40, 0x10, 1, 0, 0, 0];
            // mov ebx, [rax + 0xf0]; rdtsc; mov ecx, eax. Then for EBX and for ECX, its four bytes to COM1's console:
            // mov dx, 0x3f8; mov eax, reg; (out dx, al; shr eax, 8) x 4
            let read = [0xb8, 0, 0, 0xd0, 0xfe, 0x8b, 0x98, 0xf0, 0, 0, 0, 0x0f, 0x31, 0x89, 0xc1, 0x66, 0xba, 0xf8, 0x03];
            let say = |mov: [u8; 2]| [&mov[..], &[0xee, 0xc1, 0xe8, 8].repeat(4)].concat();
            // Waits for a 1 in COM1's scratch register: in al, dx; cmp al, 1; jne to the in
            let wait = [&in8(COM1 + 7)[..], &[0x3c, 1, 0x75, 0xfb]].concat();
            let look = [&read[..], &say([0x89, 0xd8]), &say([0x89, 0xc8]), &out8(COM1, b'\n')].concat();
            let code = [&enable[..], &look, &wait, &look, &[0xf4, 0xeb, 0xfd]].concat();

            use crate::hv::soft_x86::{Engine, Hypervisor as Soft};
            // Translated code needs the host it was made for.
            let translate = cfg!(all(target_os = "linux", target_arch = "x86_64")).then_some(Engine::Translate);
            for (engine, cpus) in [Engine::Interpret].into_iter().chain(translate).flat_map(|e| [(e, 1), (e, 4)]) {
                let counter = Arc::new(Counter::default());
                let soft = Soft::with_clock(cpus, engine, counter.clone());
                let (running, console) = boot_cpus(Hypervisor::Soft(Arc::new(soft)), cpus, &[(ENTRY, &code)], |_, _| ());
                let word = || {
                    let bytes = [(); 4].map(|()| console.recv_timeout(Duration::from_secs(10)).expect("a byte"));
                    u64::from(u32::from_le_bytes(bytes))
                };
                let look = || {
                    let read = (word(), word());
                    assert_eq!(console.recv_timeout(Duration::from_secs(10)), Ok(b'\n'));
                    read
                };
                let before = look();
                let hz = emu_x86soft::tsc_hz();
                counter.0.fetch_add(hz / 2, Ordering::SeqCst);
                running.uart.write(COM1 + 7, &[1]);
                let after = look();
                assert_eq!(after.1 - before.1, hz / 2, "{engine:?}, {cpus}: the TSC counted half a second");
                let off = (after.0 - before.0).abs_diff(50_000_000);
                assert!(off <= 1, "{engine:?}, {cpus}: and the HPET {off} ticks of 10 ns more or less");
                running.stop(StopReason::Requested);
            }
        }
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
    }

    #[test]
    fn the_kernel_initrd_and_boot_structures_are_laid_out_for_entry() {
        let kernel = bzimage(0x1_0000);
        let initrd = initramfs(PROBE_LINE);
        let ram = 512 << 20;
        let l = load(&kernel, Some(&initrd), "console=ttyS0", ram, &acpi(1)).expect("load");
        let chunk = |what: &str| l.chunks.iter().find(|c| c.what == what).unwrap_or_else(|| panic!("no {what}"));
        let k = chunk("kernel");
        assert_eq!(k.gpa, 0x100_0000);
        assert_eq!(&*k.bytes, &kernel[512 * 32..], "the protected-mode kernel, setup sectors left out");
        assert!(matches!(k.bytes, Cow::Borrowed(_)), "the kernel isn't copied");
        let i = chunk("initrd");
        assert_eq!(&*i.bytes, &initrd[..]);
        assert_eq!(i.gpa % 0x1000, 0);
        assert!(i.gpa >= 0x100_0000 + 0x200_0000 && i.gpa + initrd.len() as u64 <= ram, "after the kernel's init_size, in RAM");
        assert_eq!(&*chunk("command line").bytes, b"console=ttyS0\0");
        assert_eq!(chunk("ACPI tables").gpa, ACPI_ADDR);
        assert_eq!(&chunk("ACPI tables").bytes[..8], b"RSD PTR ");
        // The zero page points at the others.
        let z = chunk("zero page");
        assert_eq!(z.bytes.len(), ZERO_PAGE_LEN);
        assert_eq!(u32_at(&z.bytes, 0x228) as u64, CMDLINE_ADDR);
        assert_eq!((u32_at(&z.bytes, 0x218) as u64, u32_at(&z.bytes, 0x21c) as usize), (i.gpa, initrd.len()));
        assert_eq!(u64::from_le_bytes(z.bytes[0x70..0x78].try_into().expect("rsdp")), ACPI_ADDR);
        let entries = usize::from(z.bytes[0x1e8]);
        let last = 0x2d0 + 20 * (entries - 1);
        assert_eq!(u32_at(&z.bytes, last + 16), E820Type::Ram as u32);
        // The CPU starts at startup_64 with the zero page in rsi.
        assert_eq!((l.entry.rip, l.entry.rsi, l.entry.cs.selector), (0x100_0200, BOOT_PARAMS_ADDR, BOOT_CS));
    }

    #[test]
    fn a_layout_that_cannot_fit_is_refused() {
        let kernel = bzimage(0x1000);
        // 16 MiB: the kernel's init_size (32 MiB from 16 MiB) doesn't fit.
        assert!(matches!(load(&kernel, None, "", 16 << 20, &acpi(1)), Err(LoadError::Boot(BootError::KernelDoesNotFit { .. }))));
        assert!(matches!(load(&kernel[..100], None, "", 512 << 20, &acpi(1)), Err(LoadError::Boot(BootError::NotBzImage(_)))));
        assert!(matches!(load(&kernel, None, &"x".repeat(4096), 512 << 20, &acpi(1)), Err(LoadError::Boot(BootError::Cmdline { .. }))));
        assert!(matches!(load(&kernel, None, "", 512 << 20, &acpi(0)), Err(LoadError::Acpi(_))));
        // No initrd: nothing points at one.
        let l = load(&kernel, None, "", 512 << 20, &acpi(1)).expect("load");
        assert!(l.chunks.iter().all(|c| c.what != "initrd"));
    }

    #[test]
    fn overlapping_or_outside_chunks_are_caught() {
        let c = |what, gpa, len| Chunk { what, gpa, bytes: Cow::Owned(vec![0u8; len]) };
        assert_eq!(check_layout(&[c("a", 0x1000, 0x1000), c("b", 0x2000, 0x10)], 64 << 20), Ok(()));
        assert_eq!(check_layout(&[c("a", 0x1000, 0x1001), c("b", 0x2000, 0x10)], 64 << 20), Err(LoadError::Overlap { a: "a", b: "b" }));
        assert_eq!(
            check_layout(&[c("a", (64 << 20) - 8, 16)], 64 << 20),
            Err(LoadError::OutsideRam { what: "a", gpa: (64 << 20) - 8, len: 16 })
        );
        assert!(check_layout(&[c("hole", LOW_RAM_END, 16)], 6 << 30).is_err(), "the device hole isn't RAM");
        assert_eq!(check_layout(&[c("low", KERNEL_MIN_ADDR, 16)], 6 << 30), Ok(()));
    }

    struct Console(Arc<Mutex<Vec<u8>>>);

    impl Write for Console {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("console").extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct TestBoard {
        board: Board,
        time: Arc<ManualNanos>,
        inject: Arc<Recorder>,
        console: Arc<Mutex<Vec<u8>>>,
        stops: Arc<Mutex<Vec<crate::vcpu::StopReason>>>,
    }

    fn board() -> TestBoard {
        let inject = Arc::new(Recorder::default());
        let console = Arc::new(Mutex::new(Vec::new()));
        let stops = Arc::new(Mutex::new(Vec::new()));
        let sink = stops.clone();
        let time = Arc::new(ManualNanos::default());
        let board = Board::new(
            inject.clone(),
            time.clone(),
            Box::new(Console(console.clone())),
            Arc::new(move |r| sink.lock().expect("stops").push(r)),
        );
        TestBoard { board, time, inject, console, stops }
    }

    fn out(b: &Board, port: u16, v: u8) {
        assert!(b.pio.write(port, &[v]), "nothing at {port:#x}");
    }

    fn mmio_write32(b: &Board, addr: u64, v: u32) {
        assert!(b.mmio.write_at(addr, &v.to_le_bytes()).is_some(), "nothing at {addr:#x}");
    }

    /// The IOAPIC's redirection entry for `pin`: `vector`, edge, physical, to APIC 0, unmasked.
    fn route(b: &Board, pin: u32, vector: u8) {
        mmio_write32(b, IOAPIC_BASE, 0x10 + 2 * pin);
        mmio_write32(b, IOAPIC_BASE + 0x10, u32::from(vector));
        mmio_write32(b, IOAPIC_BASE, 0x11 + 2 * pin);
        mmio_write32(b, IOAPIC_BASE + 0x10, 0);
    }

    /// What the kernel's 8250 driver does to print a line: the bytes reach the console, and with
    /// THRE interrupts on, COM1's IRQ 4 arrives through the IOAPIC.
    #[test]
    fn the_serial_console_prints_and_interrupts_through_the_ioapic() {
        let t = board();
        route(&t.board, 4, 0x24);
        for &c in b"ok\n" {
            out(&t.board, COM1, c);
        }
        assert_eq!(&*t.console.lock().expect("console"), b"ok\n");
        out(&t.board, COM1 + 1, 0x02); // IER: THRE interrupt
        assert_eq!(t.inject.take(), [0x24]);
    }

    /// The PIT's IRQ 0 reaches IOAPIC input 2 (the MADT's override), not input 0, once the
    /// timer thread's poll finds a period done.
    #[test]
    fn isa_irq_0_is_gsi_2() {
        let t = board();
        route(&t.board, 0, 0x30);
        route(&t.board, 2, 0x32);
        // Channel 0, mode 2 (rate generator), lobyte/hibyte, a count of 1193: 1 ms.
        out(&t.board, 0x43, 0x34);
        out(&t.board, 0x40, 0xa9);
        out(&t.board, 0x40, 0x04);
        let timers = t.board.timers(t.time.clone());
        assert!(timers.poll_once().is_some_and(|d| d <= Duration::from_millis(1)), "the PIT asks to be polled within its period");
        assert_eq!(t.inject.take(), Vec::<u8>::new(), "no period done yet");
        t.time.advance(1_500_000);
        let _ = timers.poll_once();
        assert_eq!(t.inject.take(), [0x32]);
    }

    /// Port 0xcf8/0xcfc: the host bridge answers as an i440FX, and 0xcf9 is still the reset
    /// register for a byte.
    #[test]
    fn pci_config_and_reset_share_their_ports_by_width() {
        let t = board();
        assert!(t.board.pio.write(0xcf8, &0x8000_0000u32.to_le_bytes()));
        let mut id = [0u8; 4];
        assert!(t.board.pio.read(0xcfc, &mut id));
        assert_eq!(u32::from_le_bytes(id), 0x1237_8086, "i440FX");
        let mut addr = [0u8; 4];
        assert!(t.board.pio.read(0xcf8, &mut addr));
        assert_eq!(u32::from_le_bytes(addr), 0x8000_0000);
        out(&t.board, 0xcf9, 0x06);
        assert_eq!(*t.stops.lock().expect("stops"), [crate::vcpu::StopReason::Reset]);
    }

    /// Every port the kernel touches before it has a console answers (the I/O delay port too).
    #[test]
    fn the_legacy_ports_are_decoded() {
        let t = board();
        for port in [0x20, 0x21, 0xa0, 0xa1, 0x4d0, 0x40, 0x43, 0x61, 0x70, 0x71, 0x80, 0x600, 0x604, 0x608, 0x3f8, 0x3fd] {
            let mut b = [0u8; 1];
            assert!(t.board.pio.read(port, &mut b), "{port:#x}");
        }
        let mut hpet_id = [0u8; 4];
        assert!(t.board.mmio.read_at(HPET_BASE, &mut hpet_id).is_some());
        assert_eq!(u32::from_le_bytes(hpet_id) & 0xffff_0000, 0x8086_0000, "the HPET's vendor");
    }

    /// The timer thread polls at the time a timer asked for, wakes early on a waker, and stops.
    #[test]
    fn timers_poll_when_asked_and_stop() {
        let time: Arc<dyn GuestNanos> = Arc::new(crate::x86::pio::ClockNanos::host());
        let calls = Arc::new(AtomicU32::new(0));
        let armed = Arc::new(AtomicBool::new(true));
        let poll: Poll = {
            let (calls, armed, time) = (calls.clone(), armed.clone(), time.clone());
            Arc::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                armed.load(Ordering::SeqCst).then(|| time.now_ns() + 2_000_000)
            })
        };
        let timers = Arc::new(Timers::new(time, vec![poll]));
        let thread = timers.spawn().expect("spawn");
        std::thread::sleep(Duration::from_millis(60));
        let periodic = calls.load(Ordering::SeqCst);
        assert!(periodic >= 5, "every 2 ms for 60 ms: {periodic}");
        // Nothing armed: the thread sleeps until woken.
        armed.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        let idle = calls.load(Ordering::SeqCst);
        std::thread::sleep(2 * LONGEST);
        assert_eq!(calls.load(Ordering::SeqCst), idle, "no poll while nothing is armed");
        timers.waker()();
        let woken = Instant::now();
        while calls.load(Ordering::SeqCst) == idle {
            assert!(woken.elapsed() < Duration::from_secs(5), "the waker didn't wake the thread");
            std::thread::yield_now();
        }
        let stopping = Instant::now();
        timers.stop();
        thread.join().expect("join");
        assert!(stopping.elapsed() < Duration::from_secs(5), "stop waits for no sleep");
    }

    /// A virtio-pci function added to the board answers the guest's config cycles on the port bus
    /// with the BARs the VMM assigned, and its BARs answer on the MMIO bus at those addresses.
    #[test]
    fn a_virtio_pci_function_is_reachable_through_the_buses() {
        let mut t = board();
        let mem = Arc::new(GuestRam::new(0, 0x10_0000).expect("ram"));
        t.board.add_virtio_pci(8, Box::new(crate::virtio::rng::Rng::new()), mem);
        let cfg32 = |reg: u32| {
            let b = &t.board;
            assert!(b.pio.write(PCI_ADDRESS, &(0x8000_0000 | (8 << 11) | reg).to_le_bytes()));
            let mut d = [0u8; 4];
            assert!(b.pio.read(PCI_DATA, &mut d));
            u32::from_le_bytes(d)
        };
        assert_eq!(cfg32(0), 0x1044_1af4, "virtio-rng's modern ID");
        let (msix, cfg) = pci_slot_bars(8);
        assert_eq!(cfg32(0x14), msix as u32, "BAR1 where the VMM put it");
        assert_eq!(cfg32(0x20) & !0xf, cfg as u32, "BAR4 where the VMM put it");
        let mut feature = [0u8; 4];
        assert!(t.board.mmio.read_at(cfg + 4, &mut feature).is_some(), "the common config answers");
        assert!(t.board.mmio.read_at(msix, &mut feature).is_some(), "the MSI-X table answers");
    }

    /// The Intel HDA of API 29 to 31 (#6080): the driver finds it by class, asks for its INTA and reads its
    /// registers, and the line it raises is the one the DSDT names for the slot.
    #[test]
    fn an_hda_card_is_reachable_and_interrupts_on_its_slots_line() {
        use crate::x86::layout::HDA_SLOT;
        let mut t = board();
        let mem = Arc::new(GuestRam::new(0, 0x10_0000).expect("ram"));
        let mut line = None;
        let opts = crate::audio::Options { output: false, input: false, verbose: false };
        t.board
            .add_hda(HDA_SLOT, |irq| {
                line = Some(irq.clone());
                IntelHda::new(mem, irq, opts, Arc::default(), Arc::default())
            })
            .expect("card");
        let cfg32 = |reg: u32| {
            assert!(t.board.pio.write(PCI_ADDRESS, &(0x8000_0000 | (u32::from(HDA_SLOT) << 11) | reg).to_le_bytes()));
            let mut d = [0u8; 4];
            assert!(t.board.pio.read(PCI_DATA, &mut d));
            u32::from_le_bytes(d)
        };
        assert_eq!((cfg32(0), cfg32(8) >> 8, cfg32(0x2c)), (0x2668_8086, 0x04_03_00, 0x1100_1af4), "an ICH6 in QEMU");
        assert_eq!(cfg32(0x3c) >> 8 & 0xff, 1, "INTA");
        let (regs, _) = pci_slot_bars(HDA_SLOT);
        assert_eq!(cfg32(0x10), regs as u32, "BAR0 where the VMM put it");
        let mut version = [0u8; 4];
        assert!(t.board.mmio.read_at(regs, &mut version).is_some());
        assert_eq!(version[3], 1, "VMAJ: HD Audio 1.0");
        let gsi = pci_intx_gsi(HDA_SLOT, 0);
        route(&t.board, gsi, 0x41);
        line.expect("line").set(true);
        assert_eq!(t.inject.take(), [0x41]);
    }

    /// Adds virtio-rng at slot 8, brings it up through the buses as a driver would (its queue's MSI-X
    /// vector `queue_vector`) and has it complete one request.
    fn rng_request(b: &mut Board, queue_vector: u16, before_request: impl FnOnce(&Board)) {
        use crate::virtio::queue::tests::Driver;
        let ram = 0x4000_0000;
        let mem = Arc::new(GuestRam::new(ram, 0x10_0000).expect("ram"));
        let f = b.add_virtio_pci(8, Box::new(crate::virtio::rng::Rng::new()), mem.clone());
        let (_, cfg) = pci_slot_bars(8);
        let w = |b: &Board, off: u64, len: usize, v: u64| assert!(b.mmio.write_at(cfg + off, &v.to_le_bytes()[..len]).is_some());
        w(b, 0x14, 1, 0);
        w(b, 0x14, 1, 3);
        w(b, 0x08, 4, 1);
        w(b, 0x0c, 4, 1);
        w(b, 0x14, 1, 0xb);
        let mut drv = Driver::at(ram + 0x1000, 8);
        w(b, 0x16, 2, 0);
        w(b, 0x18, 2, 8);
        w(b, 0x1a, 2, u64::from(queue_vector));
        w(b, 0x20, 8, drv.cfg.desc);
        w(b, 0x28, 8, drv.cfg.avail);
        w(b, 0x30, 8, drv.cfg.used);
        w(b, 0x1c, 2, 1);
        w(b, 0x14, 1, 0xf);
        before_request(b);
        drv.push(&mem, &[(ram + 0x8000, 16, true)]);
        assert!(b.mmio.write_at(f.notify_address(0), &0u16.to_le_bytes()).is_some());
    }

    /// Without MSI-X the device's INTA goes through the IOAPIC input the `_PRT` names.
    #[test]
    fn a_virtio_pci_interrupt_reaches_the_apic_through_intx() {
        let mut t = board();
        route(&t.board, pci_intx_gsi(8, 0), 0x33);
        rng_request(&mut t.board, 0xffff, |_| {});
        assert_eq!(t.inject.take(), [0x33]);
    }

    /// With MSI-X enabled the queue's table entry is the message, delivered as an APIC interrupt.
    #[test]
    fn a_virtio_pci_interrupt_reaches_the_apic_through_msi_x() {
        let mut t = board();
        rng_request(&mut t.board, 1, |b| {
            let cfg32 = |reg: u32| {
                assert!(b.pio.write(PCI_ADDRESS, &(0x8000_0000 | (8 << 11) | reg).to_le_bytes()));
                let mut d = [0u8; 4];
                assert!(b.pio.read(PCI_DATA, &mut d));
                u32::from_le_bytes(d)
            };
            // Walk the capability list to MSI-X (ID 0x11) and enable it.
            let mut at = cfg32(0x34) & 0xfc;
            while cfg32(at) & 0xff != 0x11 {
                at = (cfg32(at) >> 8) & 0xfc;
            }
            assert!(b.pio.write(PCI_ADDRESS, &(0x8000_0000 | (8 << 11) | at).to_le_bytes()));
            assert!(b.pio.write(PCI_DATA + 2, &0x8000u16.to_le_bytes()));
            // Entry 1: the local APIC's window, vector 0x42, unmasked.
            let (msix, _) = pci_slot_bars(8);
            for (off, v) in [(0u64, 0xfee0_0000u32), (4, 0), (8, 0x42), (12, 0)] {
                assert!(b.mmio.write_at(msix + 16 + off, &v.to_le_bytes()).is_some());
            }
        });
        assert_eq!(t.inject.take(), [0x42]);
    }
}
