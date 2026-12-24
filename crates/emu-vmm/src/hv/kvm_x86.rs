//! The KVM backend for the x86 machine (x86_64 Linux, #4795). What the kernel does and what is
//! left to emu:
//!
//! - **Local APICs:** the kernel's, with their timers, IPIs, INIT/SIPI and `hlt`. The IOAPIC, PIC
//!   and PIT are emu's (KVM's split irqchip), the same models WHPX runs with. The IOAPIC and MSIs
//!   deliver with `KVM_SIGNAL_MSI` from whatever thread raises them, and the kernel wakes the
//!   target. The end of a level-triggered interrupt comes back as an exit for the IOAPIC, for the
//!   vectors [`Inject::route`] announced.
//! - **Port I/O and MMIO** arrive decoded, a string instruction as several accesses at once.
//! - **Doorbells:** a virtio-pci queue's is an ioeventfd ([`Hypervisor::serve_notifies`]), so telling
//!   a device about new buffers never leaves the kernel. Only a log port's output exits, since the
//!   guest waits for it (`virtio::console`).
//! - **CPUID** is set per vCPU up front and MSRs stay in the kernel, so neither exits.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use emu_hvf::GuestRam;
pub use emu_kvm::Error;
use emu_kvm::{Exit, Kicks, Kvm, LongMode, Msi, Table, Vcpu, Vm};

use super::kvm_notify::Doorbells;
use super::{ApicInfo, Eoi, QueueNotify};
use crate::vcpu::{Cpus, ForceExit, StopReason};
use crate::x86::boot::{LongModeState, Segment};
use crate::x86::inject::{Inject, Interrupt};
use crate::x86::layout::{KVM_RESERVED_BASE, LAPIC_BASE};
use crate::x86::msi;

/// How often a stop kicks vCPU threads again: a kick that lands just before a thread enters
/// `KVM_RUN` is lost, the next one isn't.
const KICK_RETRY: Duration = Duration::from_millis(1);
/// Failed injections logged before the log goes quiet.
const LOGGED_FAILURES: u64 = 8;

pub struct Hypervisor {
    kvm: Kvm,
    vm: Arc<Vm>,
    kicks: Arc<Kicks>,
    kicking: AtomicBool,
    doorbells: Doorbells,
}

impl Hypervisor {
    /// Opens `/dev/kvm` (an inaccessible one fails here, saying how to fix it) and creates the VM
    /// with the local APICs in the kernel.
    pub fn new(cpus: u32) -> anyhow::Result<Hypervisor> {
        let kvm = emu_kvm::open()?;
        if cpus as usize > kvm.max_vcpus() {
            anyhow::bail!("this host's KVM allows {} vCPUs per VM; the machine asks for {cpus}", kvm.max_vcpus());
        }
        let vm = Arc::new(kvm.create_vm(0).context("creating the KVM VM")?);
        vm.reserve_real_mode_pages(KVM_RESERVED_BASE)?;
        vm.split_irqchip()?;
        let kicks = Arc::new(Kicks::new(cpus as usize).context("installing the vCPU kick signal")?);
        super::kvm_raw::set_current(&vm);
        Ok(Hypervisor { kvm, vm, kicks, kicking: AtomicBool::new(false), doorbells: Doorbells::default() })
    }

    /// Maps `ram` at its base. The caller keeps it alive as long as the machine.
    pub fn map_ram(&self, ram: &Arc<GuestRam>) -> Result<(), Error> {
        self.vm.map_ram(ram)
    }

    /// How many bits a guest-physical address has here; 36, the least there is, if KVM won't say.
    pub fn guest_phys_bits(&self) -> u8 {
        emu_kvm::guest_phys_bits(&self.kvm.supported_cpuid().unwrap_or_default())
    }

    pub fn interrupt_controller(&self) -> ApicInfo {
        ApicInfo { lapic_base: LAPIC_BASE, in_hypervisor: true }
    }

    /// What the IOAPIC and MSIs deliver through: the kernel's local APICs.
    pub fn injector(&self) -> Arc<dyn Inject> {
        Arc::new(KvmInject { vm: self.vm.clone(), failed: AtomicU64::new(0) })
    }

    /// Completes each store in the kernel (ioeventfd), then runs its `on` on a dispatcher thread
    /// instead of the vCPU's.
    pub fn serve_notifies(&self, notifies: Vec<QueueNotify>) -> anyhow::Result<()> {
        self.doorbells.serve(&self.vm, notifies)
    }

    /// Doorbell stores completed in the kernel so far.
    pub fn kernel_notifies(&self) -> u64 {
        self.doorbells.delivered()
    }

    /// Creates every vCPU and runs each on its own thread: the boot CPU in the 64-bit entry
    /// `state`, the others waiting in the kernel for the guest's INIT and SIPI. `eoi` gets the
    /// vector of each level-triggered interrupt the guest ends.
    pub fn start_vcpus(self: &Arc<Self>, cpus: &Arc<Cpus>, state: &LongModeState, eoi: Eoi) -> anyhow::Result<Vec<JoinHandle<()>>> {
        let count = cpus.count() as u32;
        let host = self.kvm.supported_cpuid()?;
        let mut vcpus = Vec::with_capacity(cpus.count());
        for idx in 0..count {
            let vcpu = self.vm.create_vcpu(u64::from(idx)).with_context(|| format!("creating vCPU {idx}"))?;
            vcpu.set_cpuid(&host, idx, count, self.kvm.tsc_deadline())?;
            vcpu.set_firmware_state()?;
            if idx == 0 {
                vcpu.set_long_mode(&long_mode(state)).context("setting the 64-bit entry state")?;
            }
            vcpus.push(Some(vcpu));
        }
        crate::vcpu::spawn_vcpus(cpus, |idx| {
            let (hv, cpus, eoi) = (self.clone(), cpus.clone(), eoi.clone());
            let vcpu = vcpus[idx].take().expect("each vCPU is spawned once");
            std::thread::Builder::new().name(format!("vcpu{idx}")).spawn(move || {
                let r = hv.run(&cpus, idx, vcpu, &eoi);
                cpus.finish(idx, r);
            })
        })
    }

    /// vCPU `idx`'s loop: runs the guest, serves each exit, until the machine stops.
    fn run(&self, cpus: &Cpus, idx: usize, mut vcpu: Vcpu, eoi: &Eoi) -> Result<(), Error> {
        let _running = self.kicks.register(idx);
        let stats = &cpus.stats[idx];
        while !cpus.is_stopping() {
            let t = cpus.entering_guest();
            let exit = vcpu.run();
            cpus.left_guest(idx, t);
            let fault = match exit? {
                Exit::IoOut { port, size, data } => {
                    data.chunks_exact(size).for_each(|access| cpus.pio_write(idx, port, access));
                    continue;
                }
                Exit::IoIn { port, size, data } => {
                    data.chunks_exact_mut(size).for_each(|access| cpus.pio_read(idx, port, access));
                    continue;
                }
                Exit::MmioRead { addr, data } => {
                    cpus.mmio_read(idx, addr, data);
                    continue;
                }
                Exit::MmioWrite { addr, data } => {
                    cpus.mmio_write(idx, addr, data);
                    continue;
                }
                Exit::IoapicEoi { vector } => {
                    eoi(vector);
                    continue;
                }
                Exit::Interrupted => {
                    stats.canceled.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                Exit::TripleFault => "triple fault".to_string(),
                // The kernel waits out a halt itself, and only paravirtual interfaces this machine
                // doesn't offer raise a system event.
                Exit::Hlt => "a halt left the kernel's local APIC".to_string(),
                Exit::SystemEvent(event) => format!("unexpected system event {event:?}"),
                Exit::Other(what) => what,
            };
            cpus.request_stop(StopReason::Fault(format!("vcpu{idx}: {fault} ({})", vcpu.describe())));
        }
        Ok(())
    }
}

impl Drop for Hypervisor {
    fn drop(&mut self) {
        super::kvm_raw::clear_current(&self.vm);
    }
}

impl ForceExit for Hypervisor {
    /// Kicks every running vCPU, and keeps kicking from a helper thread until none is left: the
    /// caller may be a vCPU thread (a guest power-off), which mustn't wait for itself.
    fn force_exit_all(&self) {
        if self.kicks.kick_running() == 0 || self.kicking.swap(true, Ordering::SeqCst) {
            return;
        }
        let kicks = self.kicks.clone();
        let _ = std::thread::Builder::new().name("vcpu-kick".into()).spawn(move || {
            while kicks.kick_running() > 0 {
                std::thread::sleep(KICK_RETRY);
            }
        });
    }
}

fn segment(s: Segment) -> emu_kvm::Segment {
    emu_kvm::Segment { selector: s.selector, base: s.base, limit: s.limit, attrs: s.attrs }
}

/// `x86::boot`'s entry state in `emu-kvm`'s terms, field for field.
fn long_mode(s: &LongModeState) -> LongMode {
    LongMode {
        rip: s.rip,
        rsp: s.rsp,
        rsi: s.rsi,
        rflags: s.rflags,
        cr0: s.cr0,
        cr3: s.cr3,
        cr4: s.cr4,
        efer: s.efer,
        cs: segment(s.cs),
        ds: segment(s.ds),
        gdt: Table { base: s.gdt_base, limit: s.gdt_limit },
    }
}

/// The IOAPIC's and PCI functions' messages, as KVM takes them.
struct KvmInject {
    vm: Arc<Vm>,
    failed: AtomicU64,
}

impl KvmInject {
    fn check<T>(&self, what: &str, irq: Option<Interrupt>, r: Result<T, Error>) {
        if let Err(e) = r
            && self.failed.fetch_add(1, Ordering::Relaxed) < LOGGED_FAILURES
        {
            eprintln!("emu: {what} {irq:x?}: {e}");
        }
    }
}

impl Inject for KvmInject {
    fn inject(&self, irq: Interrupt) {
        self.check("sending", Some(irq), self.vm.signal_msi(message(irq)));
    }

    fn route(&self, pin: u32, irq: Option<Interrupt>) {
        self.check("routing the IOAPIC's", irq, self.vm.route_ioapic(pin, irq.map(message)));
    }
}

fn message(irq: Interrupt) -> Msi {
    let (addr, data) = msi::encode(irq);
    Msi { addr, data }
}
