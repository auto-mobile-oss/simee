//! The WHPX backend (x86_64 Windows, #247): the x86 machine's vCPUs on the Windows Hypervisor
//! Platform through `emu-whpx`. What the platform does and what is left to emu:
//!
//! - **Local APIC:** the platform's (xAPIC), with its timer and IPIs; `hlt` waits in the
//!   platform for an interrupt. The IOAPIC is emu's and delivers through
//!   `WHvRequestInterrupt` ([`Hypervisor::injector`]); the EOI of a level-triggered vector comes
//!   back as an exit, handed to the IOAPIC.
//! - **Port I/O and MMIO** exit to the vCPU thread: a plain `in`/`out` is served from the exit
//!   context, a string port instruction and every MMIO access through the platform's instruction
//!   emulator, onto the shared dispatch in [`crate::vcpu`].
//! - **CPUID and MSRs:** leaf 1 and unimplemented MSRs exit and get `emu-whpx`'s policy.
//! - **Stopping:** `WHvCancelRunVirtualProcessor`, repeated until the vCPU threads are gone (a
//!   cancel that lands just before a run starts is lost, the next one isn't).
//!
//! One vCPU so far: application processors start through INIT/SIPI, which the platform's APIC
//! delivers but which isn't wired up and tested yet.
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use emu_hvf::GuestRam;
pub use emu_whpx::Error;
use emu_whpx::{ApicMode, Canceler, Exit, LongMode, Partition, Register, Table, Vcpu};

use super::{ApicInfo, Eoi};
use crate::vcpu::{Cpus, ForceExit, StopReason};
use crate::x86::boot::{LongModeState, Segment};
use crate::x86::inject::{self, Inject};
use crate::x86::layout::LAPIC_BASE;

/// How often a stop cancels the vCPUs again while any is still running.
const CANCEL_RETRY: Duration = Duration::from_millis(5);
/// IA32_APIC_BASE: the BSP flag and the global enable, at the architectural base.
const APIC_BASE_BSP: u64 = 1 << 8;
const APIC_BASE_ENABLE: u64 = 1 << 11;

pub struct Hypervisor {
    partition: Arc<Partition>,
    cancelers: Mutex<Vec<Canceler>>,
    /// vCPU threads that haven't returned.
    running: Arc<AtomicUsize>,
    canceling: AtomicBool,
}

impl Hypervisor {
    /// A partition for `cpus` vCPUs with the platform's xAPIC; a host without the platform fails
    /// here, saying how to turn it on.
    pub fn new(cpus: u32) -> anyhow::Result<Hypervisor> {
        emu_whpx::available()?;
        let partition = Partition::new(cpus, ApicMode::XApic).context("creating the WHPX partition")?;
        Ok(Hypervisor { partition, cancelers: Mutex::new(Vec::new()), running: Arc::default(), canceling: AtomicBool::new(false) })
    }

    /// Maps `ram` at its base; the partition keeps it alive.
    pub fn map_ram(&self, ram: &Arc<GuestRam>) -> Result<(), Error> {
        self.partition.map_ram(ram)
    }

    /// How many bits a guest-physical address has here: the least an x86_64 CPU has, until the
    /// platform is asked.
    pub fn guest_phys_bits(&self) -> u8 {
        36
    }

    pub fn interrupt_controller(&self) -> ApicInfo {
        ApicInfo { lapic_base: LAPIC_BASE, in_hypervisor: true }
    }

    /// What the IOAPIC (and MSIs, later) deliver through: the platform's local APICs.
    pub fn injector(&self) -> Arc<dyn Inject> {
        Arc::new(WhpxInject { partition: self.partition.clone(), dropped: AtomicU64::new(0) })
    }

    /// Starts the boot vCPU in the 64-bit entry `state` on its own thread; `eoi` gets the vector
    /// of each level-triggered interrupt the guest ends.
    pub fn start_vcpus(self: &Arc<Self>, cpus: &Arc<Cpus>, state: &LongModeState, eoi: Eoi) -> anyhow::Result<Vec<JoinHandle<()>>> {
        if cpus.count() != 1 {
            anyhow::bail!(
                "the x86 machine runs one vCPU so far ({} asked): application processors start through INIT/SIPI, not wired up yet",
                cpus.count()
            );
        }
        let mut vcpu = Vcpu::new(&self.partition, 0).context("creating vCPU 0")?;
        vcpu.set_long_mode(&long_mode(state)).context("setting the 64-bit entry state")?;
        vcpu.set(Register::ApicBase, LAPIC_BASE | APIC_BASE_BSP | APIC_BASE_ENABLE).context("enabling the local APIC")?;
        self.cancelers.lock().unwrap_or_else(PoisonError::into_inner).push(vcpu.canceler());
        let mut once = Some((vcpu, eoi));
        crate::vcpu::spawn_vcpus(cpus, |idx| {
            let (mut vcpu, eoi) = once.take().expect("the one vCPU is spawned once");
            self.running.fetch_add(1, Ordering::SeqCst);
            let (hv, cpus) = (self.clone(), cpus.clone());
            let thread = std::thread::Builder::new().name(format!("vcpu{idx}")).spawn(move || {
                let r = run(&cpus, idx, &mut vcpu, &eoi);
                hv.running.fetch_sub(1, Ordering::SeqCst);
                cpus.finish(idx, r);
            });
            if thread.is_err() {
                self.running.fetch_sub(1, Ordering::SeqCst);
            }
            thread
        })
    }

    fn cancel_all(&self) {
        for c in self.cancelers.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            let _ = c.cancel();
        }
    }
}

impl ForceExit for Hypervisor {
    /// Cancels every vCPU's run, and keeps canceling from a helper thread until no vCPU thread is
    /// left: the caller may be a vCPU thread (a guest power-off), which mustn't wait for itself.
    fn force_exit_all(&self) {
        self.cancel_all();
        if self.running.load(Ordering::SeqCst) == 0 || self.canceling.swap(true, Ordering::SeqCst) {
            return;
        }
        let cancelers = self.cancelers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let running = self.running.clone();
        let _ = std::thread::Builder::new().name("vcpu-cancel".into()).spawn(move || {
            while running.load(Ordering::SeqCst) > 0 {
                for c in &cancelers {
                    let _ = c.cancel();
                }
                std::thread::sleep(CANCEL_RETRY);
            }
        });
    }
}

fn segment(s: Segment) -> emu_whpx::Segment {
    emu_whpx::Segment { selector: s.selector, base: s.base, limit: s.limit, attrs: s.attrs }
}

/// `x86::boot`'s entry state in `emu-whpx`'s terms, field for field.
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

/// The IOAPIC's messages as `WHvRequestInterrupt`s. SMI and ExtINT have no platform delivery and
/// are dropped (counted, the first logged).
struct WhpxInject {
    partition: Arc<Partition>,
    dropped: AtomicU64,
}

impl Inject for WhpxInject {
    /// Always yes: WHPX doesn't say whether a CPU took it.
    fn inject(&self, irq: inject::Interrupt) -> bool {
        let delivery = match irq.delivery {
            inject::Delivery::Fixed => emu_whpx::Delivery::Fixed,
            inject::Delivery::LowestPriority => emu_whpx::Delivery::LowestPriority,
            inject::Delivery::Nmi => emu_whpx::Delivery::Nmi,
            inject::Delivery::Init => emu_whpx::Delivery::Init,
            other => {
                if self.dropped.fetch_add(1, Ordering::Relaxed) == 0 {
                    eprintln!("emu: an interrupt with delivery mode {other:?} has no WHPX delivery; dropped");
                }
                return true;
            }
        };
        let i =
            emu_whpx::Interrupt { delivery, vector: irq.vector, destination: u32::from(irq.dest), logical: irq.logical, level: irq.level };
        if let Err(e) = self.partition.request_interrupt(&i)
            && self.dropped.fetch_add(1, Ordering::Relaxed) < 8
        {
            eprintln!("emu: vector {:#x}: {e}", irq.vector);
        }
        true
    }
}

/// Where the guest was, for a fault's message.
fn at(vcpu: &Vcpu) -> String {
    match vcpu.gp_registers() {
        Ok(r) => format!("rip {:#x} rsp {:#x} rflags {:#x}", r.rip, r.rsp, r.rflags),
        Err(e) => format!("registers unreadable: {e}"),
    }
}

/// vCPU `idx`'s loop: runs the guest, serves each exit, until the machine stops.
fn run(cpus: &Cpus, idx: usize, vcpu: &mut Vcpu, eoi: &Eoi) -> Result<(), Error> {
    let stats = &cpus.stats[idx];
    while !cpus.is_stopping() {
        let t = cpus.entering_guest();
        let exit = vcpu.run();
        cpus.left_guest(idx, t);
        let exit = exit?;
        match exit {
            Exit::IoPort { port, write, size, rax, string, .. } => {
                let size = usize::from(size).clamp(1, 4);
                if string {
                    vcpu.emulate_io(&mut |a| {
                        let n = usize::from(a.size).clamp(1, 4);
                        if a.write {
                            cpus.pio_write(idx, a.port, &a.data.to_le_bytes()[..n]);
                            0
                        } else {
                            let mut b = [0u8; 4];
                            cpus.pio_read(idx, a.port, &mut b[..n]);
                            u32::from_le_bytes(b)
                        }
                    })?;
                } else if write {
                    cpus.pio_write(idx, port, &rax.to_le_bytes()[..size]);
                    vcpu.complete_io(0)?;
                } else {
                    let mut b = [0u8; 4];
                    cpus.pio_read(idx, port, &mut b[..size]);
                    vcpu.complete_io(u32::from_le_bytes(b))?;
                }
            }
            Exit::Memory { .. } => {
                vcpu.emulate_mmio(&mut |a| {
                    let n = usize::from(a.size).clamp(1, 8);
                    if a.write {
                        cpus.mmio_write(idx, a.gpa, &a.data.to_le_bytes()[..n]);
                        0
                    } else {
                        let mut b = [0u8; 8];
                        cpus.mmio_read(idx, a.gpa, &mut b[..n]);
                        u64::from_le_bytes(b)
                    }
                })?;
            }
            Exit::Cpuid { .. } | Exit::Msr { .. } => {
                stats.sysreg.fetch_add(1, Ordering::Relaxed);
                vcpu.apply_policy(&exit)?;
            }
            Exit::ApicEoi { vector } => eoi(vector as u8),
            // The platform waits out `hlt` itself with its APIC (QEMU's WHPX accelerator notes
            // the exit is no longer sent); if one comes, a short host wait stands in for it.
            Exit::Halt => {
                stats.wfi.fetch_add(1, Ordering::Relaxed);
                cpus.parked(idx, || std::thread::sleep(Duration::from_micros(200)));
            }
            Exit::InterruptWindow => vcpu.request_interrupt_window(false)?,
            Exit::Canceled => {
                stats.canceled.fetch_add(1, Ordering::Relaxed);
            }
            Exit::Unrecoverable => {
                cpus.request_stop(StopReason::Fault(format!("vcpu{idx}: triple fault ({})", at(vcpu))));
                return Ok(());
            }
            Exit::Exception { vector, error_code, parameter } => {
                cpus.request_stop(StopReason::Fault(format!(
                    "vcpu{idx}: exception {vector} (error code {error_code:?}, parameter {parameter:#x}) ({})",
                    at(vcpu)
                )));
                return Ok(());
            }
            Exit::Other(reason) => {
                cpus.request_stop(StopReason::Fault(format!("vcpu{idx}: unhandled exit reason {reason:#x} ({})", at(vcpu))));
                return Ok(());
            }
        }
    }
    Ok(())
}
