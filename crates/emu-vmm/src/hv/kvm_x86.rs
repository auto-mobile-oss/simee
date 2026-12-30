//! The KVM backend for the x86 machine (x86_64 Linux, #4795). What the kernel does and what is
//! left to emu:
//!
//! - **Local APICs:** the kernel's, with their timers, IPIs, INIT/SIPI and `hlt`. The IOAPIC, PIC
//!   and PIT are emu's (KVM's split irqchip), the same models WHPX runs with. The IOAPIC and MSIs
//!   deliver with `KVM_SIGNAL_MSI` from whatever thread raises them, and the kernel wakes the
//!   target. The end of a level-triggered interrupt comes back as an exit for the IOAPIC, for the
//!   vectors [`Inject::route`] announced.
//! - **Port I/O and MMIO** arrive decoded, a string instruction as several accesses at once.
//! - **Doorbells:** a disk's, a network's or the GPU's is an ioeventfd ([`Hypervisor::serve_notifies`]) that wakes
//!   its thread straight from the kernel. The other devices' exit.
//! - **CPUID** is set per vCPU up front and MSRs stay in the kernel, so neither exits.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::thread::JoinHandle;

use anyhow::Context;
use emu_hvf::GuestRam;
pub use emu_kvm::Error;
use emu_kvm::{CpuidLeaf, Exit, Kicks, Kvm, LongMode, Msi, SPARE_VCPU, Table, Vcpu, Vm};

use super::kvm_notify::Doorbells;
use super::{ApicInfo, Eoi, QueueNotify};
use crate::clock::{ClockBackend, Gate, GuestClock, PairedClock, Seen};
use crate::profile::hub::{Bound, Hub};
use crate::profile::x86::{self as sampled, Regs};
use crate::vcpu::{Cpus, ForceExit, StopReason};
use crate::x86::boot::{LongModeState, Segment};
use crate::x86::inject::{Inject, Interrupt};
use crate::x86::layout::{KVM_RESERVED_BASE, LAPIC_BASE};
use crate::x86::msi;

/// Failed injections logged before the log goes quiet.
const LOGGED_FAILURES: u64 = 8;

pub struct Hypervisor {
    kvm: Kvm,
    vm: Arc<Vm>,
    kicks: Arc<Kicks>,
    doorbells: Doorbells,
    /// The profiler's marks and the RAM its walks read ([`Hypervisor::use_profiler`]). After `vm`:
    /// the RAM stays mapped until the VM is gone.
    profiler: OnceLock<(Arc<Bound>, Arc<GuestRam>)>,
    /// The guest's clock ([`Hypervisor::use_clock`]), and the gate its vCPUs pass once they exist.
    clock: OnceLock<Arc<GuestClock>>,
    gate: OnceLock<Arc<Gate>>,
}

/// What the guest clock drives the vCPUs through ([`crate::clock`]). Each vCPU moves its own TSC and
/// deadline ([`pass`]); what they share is kvm-clock, which has to move with them.
struct TscClock {
    kicks: Arc<Kicks>,
    /// Weak: the clock outlives each boot's machine.
    vm: Weak<Vm>,
    freq_hz: u64,
    paravirtual: Mutex<PairedClock>,
}

impl ClockBackend for TscClock {
    fn host_ticks(&self) -> u64 {
        emu_kvm::host_tsc()
    }

    fn freq_hz(&self) -> u64 {
        self.freq_hz
    }

    fn kick_all(&self) {
        self.kicks.kick_running();
    }

    fn apply_offset(&self, offset: u64) -> Result<(), String> {
        let guest = emu_kvm::host_tsc().wrapping_sub(offset);
        let ns = self.paravirtual.lock().unwrap_or_else(PoisonError::into_inner).at(guest, self.freq_hz);
        let vm = self.vm.upgrade().ok_or("the machine has ended")?;
        vm.set_clock_ns(ns).map_err(|e| e.to_string())
    }

    fn held(&self, guest: u64) {
        let Some(vm) = self.vm.upgrade() else { return };
        match vm.clock_ns() {
            Ok(ns) => self.paravirtual.lock().unwrap_or_else(PoisonError::into_inner).held(guest, ns),
            Err(e) => eprintln!("emu: guest clock: {e}"),
        }
    }

    fn ask_timers(&self) {
        self.kicks.kick_running();
    }

    fn times_the_host(&self) -> bool {
        false
    }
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
        // The renderer's buffers come and go all the time.
        if let Err(e) = vm.keep_mappings_of_other_slots() {
            eprintln!("emu: each graphics buffer that goes costs the guest its memory mappings: {e}");
        }
        let kicks = Arc::new(Kicks::new(cpus as usize).context("installing the vCPU kick signal")?);
        super::kvm_raw::set_current(&vm);
        Ok(Hypervisor {
            kvm,
            vm,
            kicks,
            doorbells: Doorbells::default(),
            profiler: OnceLock::new(),
            clock: OnceLock::new(),
            gate: OnceLock::new(),
        })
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

    /// Lets `clock` drive this VM's guest time (#4824): [`Hypervisor::start_vcpus`] binds it, where
    /// KVM can move a TSC.
    pub fn use_clock(&self, clock: &Arc<GuestClock>) {
        let _ = self.clock.set(clock.clone());
    }

    /// Binds the guest clock to the VM's vCPUs, `first` among them.
    fn bind_clock(&self, first: &Vcpu, cpus: usize) -> anyhow::Result<()> {
        let Some(clock) = self.clock.get() else { return Ok(()) };
        if !first.has_tsc_offset() {
            eprintln!("emu: `clock` changes nothing here: moving a guest's TSC needs Linux 5.16 or newer");
            return Ok(());
        }
        let backend = TscClock {
            kicks: self.kicks.clone(),
            vm: Arc::downgrade(&self.vm),
            freq_hz: u64::from(first.tsc_khz()?) * 1000,
            paravirtual: Mutex::default(),
        };
        let _ = self.gate.set(clock.bind(Arc::new(backend), cpus));
        clock.spawn_driver().context("starting the guest clock's driver")
    }

    /// Lets `hub` sample this boot's vCPUs (#4825): a round kicks them all out of the guest and each
    /// samples itself, walking its stack through `mem`. Call before [`Hypervisor::start_vcpus`].
    pub fn use_profiler(self: &Arc<Self>, hub: &Hub, cpus: u32, mem: &Arc<GuestRam>) {
        // Weak: the hub can hold the kick for longer than the machine lives.
        let hv = Arc::downgrade(self);
        let kick = move |_| {
            if let Some(hv) = hv.upgrade() {
                hv.kicks.kick_running();
            }
        };
        let _ = self.profiler.set((hub.bind(cpus, Box::new(kick)), mem.clone()));
    }

    /// Completes each store in the kernel (ioeventfd), which rings its bell, or runs its `on` on a
    /// dispatcher thread instead of the vCPU's.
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
        if let Err(e) = self.add_spare(&host, count) {
            eprintln!("emu: graphics buffers come to the guest page by page: {e}");
        }
        if let Some(Some(first)) = vcpus.first() {
            self.bind_clock(first, cpus.count())?;
        }
        crate::vcpu::spawn_vcpus(cpus, |idx| {
            let (hv, cpus, eoi) = (self.clone(), cpus.clone(), eoi.clone());
            let vcpu = vcpus[idx].take().expect("each vCPU is spawned once");
            std::thread::Builder::new().name(format!("vcpu{idx}")).spawn(move || {
                let r = hv.run(&cpus, idx, vcpu, &eoi);
                if let Some((bound, _)) = hv.profiler.get() {
                    bound.away(idx, true);
                }
                cpus.finish(idx, r);
            })
        })
    }

    /// The vCPU that fills new graphics buffers ([`Vm::make_ready`]), where this kernel can.
    fn add_spare(&self, host: &[CpuidLeaf], cpus: u32) -> Result<(), Error> {
        if self.vm.can_make_ready() {
            let spare = self.vm.create_vcpu(SPARE_VCPU)?;
            spare.set_cpuid(host, 0, cpus, self.kvm.tsc_deadline())?;
            self.vm.set_spare_vcpu(spare);
        }
        Ok(())
    }

    /// vCPU `idx`'s loop: runs the guest, serves each exit, until the machine stops.
    fn run(&self, cpus: &Cpus, idx: usize, vcpu: Vcpu, eoi: &Eoi) -> Result<(), Error> {
        let mut vcpu = self.kicks.register(idx, vcpu);
        let stats = &cpus.stats[idx];
        let profiler = self.profiler.get();
        if let Some((bound, _)) = profiler {
            bound.away(idx, false);
        }
        let gate = self.gate.get();
        let _leave = gate.map(|g| g.leave_on_drop(idx));
        let mut seen = Seen::default();
        while !cpus.is_stopping() {
            if let Some(gate) = gate {
                pass(gate, idx, &mut seen, &vcpu, &self.vm)?;
            }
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
                    // Only here: a kick makes the next run end this way whatever the vCPU was doing.
                    if let Some((bound, mem)) = profiler
                        && let Some(round) = bound.wanted(idx)
                    {
                        sample(&vcpu, idx, bound, mem, round);
                    }
                    if let Some(gate) = gate
                        && gate.is_collecting()
                        && vcpu.is_idle()?
                    {
                        gate.publish(idx, vcpu.tsc_deadline()?);
                    }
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

/// vCPU `idx` before it enters the guest: waits while the guest clock holds it, then moves its TSC
/// where the clock says. Its timer is put away meanwhile: it runs on the host's time, so it would fire
/// in a frozen guest, and KVM works out when it fires only as it is armed.
fn pass(gate: &Gate, idx: usize, seen: &mut Seen, vcpu: &Vcpu, vm: &Vm) -> Result<(), Error> {
    let mut armed = Ok(None);
    let offset = gate.pass(idx, seen, || {
        armed = vcpu.tsc_deadline().and_then(|at| vcpu.set_tsc_deadline(None).map(|()| at));
        armed.as_ref().ok().copied().flatten()
    });
    if let Some(offset) = offset {
        // The gate's offset is the host's counter less the guest's, KVM's the other way round.
        vcpu.set_tsc_offset(offset.wrapping_neg())?;
        if idx == 0 {
            vm.set_spare_tsc_offset(offset.wrapping_neg())?;
        }
        vcpu.notify_paused();
    }
    if let Some(at) = armed? {
        vcpu.set_tsc_deadline(Some(at))?;
    }
    Ok(())
}

/// Answers the profiler's `round` for vCPU `idx`, which is out of the guest until this returns.
fn sample(vcpu: &Vcpu, idx: usize, bound: &Bound, mem: &GuestRam, round: u64) {
    let start = bound.now_ns();
    let sample = vcpu.registers().ok().map(|r| {
        let regs = r.map(|r| Regs { rip: r.rip, rbp: r.rbp, user: r.cpl == 3, cr0: r.cr0, cr3: r.cr3, cr4: r.cr4, efer: r.efer });
        sampled::sample(mem, idx as u32, start, regs)
    });
    bound.answer(idx, round, sample, bound.now_ns().saturating_sub(start));
}

impl Drop for Hypervisor {
    fn drop(&mut self) {
        super::kvm_raw::clear_current(&self.vm);
    }
}

impl ForceExit for Hypervisor {
    /// Kicks every running vCPU once, which none can miss, and waits for none: the caller may be a
    /// vCPU thread (a guest power-off).
    fn force_exit_all(&self) {
        if let Some(gate) = self.gate.get() {
            gate.stop();
        }
        // One that waits out the guest's sleep isn't in the guest.
        if let Some(clock) = self.clock.get() {
            clock.tell_sleeper();
        }
        self.kicks.kick_running();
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
    fn inject(&self, irq: Interrupt) -> bool {
        self.check("sending", Some(irq), self.vm.signal_msi(message(irq)));
        // KVM knows, and says it here, but an input has always waited for the EOI whatever it says.
        true
    }

    fn route(&self, pin: u32, irq: Option<Interrupt>) {
        self.check("routing the IOAPIC's", irq, self.vm.route_ioapic(pin, irq.map(message)));
    }
}

fn message(irq: Interrupt) -> Msi {
    let (addr, data) = msi::encode(irq);
    Msi { addr, data }
}
