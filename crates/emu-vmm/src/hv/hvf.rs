//! The Hypervisor.framework backend (Apple silicon): the in-kernel GICv3 without guest-wait
//! wakeups (hence [`crate::wake`]'s kicks and host-side WFI), PSCI in the VMM, and MMIO decoded
//! from the data abort's syndrome.
use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use emu_hvf::{Exit, Reg, SysReg, Vcpu, VcpuHandle, Vm};

use super::GicInfo;
use crate::clock::{ClockBackend, Gate, GuestClock, Seen, TimerWait};
use crate::irq::IrqLine;
use crate::profile::hub::{Bound, Hub};
use crate::profile::mmu::Translation;
use crate::profile::sampler::{self, Regs, VcpuState};
use crate::profile::unwind::MAX_DEPTH;
use crate::vcpu::{Cpus, DataAbort, ForceExit};
use crate::wake::{self, VcpuControl};

pub use emu_hvf::Error;
use emu_hvf::GuestRam;
pub use emu_hvf::HostRange;

const EC_WFX: u64 = 0x01;
const EC_HVC64: u64 = 0x16;
const EC_SMC64: u64 = 0x17;
const EC_SYSREG: u64 = 0x18;
const EC_IABT_LOWER: u64 = 0x20;
const EC_DABT_LOWER: u64 = 0x24;

/// EL1h with D, A, I and F masked: the state the arm64 boot protocol requires.
const CPSR_EL1H_DAIF: u64 = 0x3c5;
const VTIMER_PPI: u32 = 27;
/// The board's shared peripheral interrupts, with room for more.
const SPIS: std::ops::Range<u32> = 32..256;

mod psci {
    pub const VERSION: u32 = 0x8400_0000;
    pub const CPU_SUSPEND_32: u32 = 0x8400_0001;
    pub const CPU_SUSPEND_64: u32 = 0xc400_0001;
    pub const CPU_OFF: u32 = 0x8400_0002;
    pub const CPU_ON_32: u32 = 0x8400_0003;
    pub const CPU_ON_64: u32 = 0xc400_0003;
    pub const AFFINITY_INFO_32: u32 = 0x8400_0004;
    pub const AFFINITY_INFO_64: u32 = 0xc400_0004;
    pub const MIGRATE_INFO_TYPE: u32 = 0x8400_0006;
    pub const SYSTEM_OFF: u32 = 0x8400_0008;
    pub const SYSTEM_RESET: u32 = 0x8400_0009;
    /// From PSCI 1.0 on, as [`SYSTEM_SUSPEND_32`].
    pub const FEATURES: u32 = 0x8400_000a;
    pub const SYSTEM_SUSPEND_32: u32 = 0x8400_000e;
    pub const SYSTEM_SUSPEND_64: u32 = 0xc400_000e;

    pub const V0_2: i64 = 0x2;
    pub const V1_0: i64 = 0x1_0000;

    pub const SUCCESS: i64 = 0;
    pub const NOT_SUPPORTED: i64 = -1;
    pub const INVALID_PARAMS: i64 = -2;
    pub const DENIED: i64 = -3;
    pub const ALREADY_ON: i64 = -4;
    pub const ON_PENDING: i64 = -5;
}

/// Whether an exit could have found the vCPU idle, for the profiler's sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleHint {
    /// A kick: an idle vCPU is halted in the framework's own WFI, PC past it
    /// ([`sampler::halted_in_wfi`] reads the instruction to tell).
    Kick,
    /// A trapped WFI (`EC_WFX`, not WFE): PC is on the `wfi` and the vCPU is about to park in
    /// [`VcpuThread::wfi`], so it is idle, not busy in the kernel's `cpu_do_idle` (#2141).
    WfiTrap,
    /// Any other exit: the vCPU was running.
    Busy,
}

impl IdleHint {
    fn of(exit: &Result<Exit, Error>) -> Self {
        match exit {
            Ok(Exit::Canceled) => Self::Kick,
            Ok(Exit::Exception { syndrome, .. }) if (syndrome >> 26) & 0x3f == EC_WFX && syndrome & 1 == 0 => Self::WfiTrap,
            _ => Self::Busy,
        }
    }
}

/// What device threads use to rouse vCPUs after raising an interrupt (see [`wake`]).
type Wakers = wake::Wakers<HvVcpus>;

/// The framework side of [`Wakers`]: each vCPU's handle (registered by its thread) and the
/// GIC's SPI routing.
struct HvVcpus {
    handles: Vec<OnceLock<VcpuHandle>>,
}

impl VcpuControl for HvVcpus {
    fn kick(&self, cpus: u64) {
        let handles = self.handles.iter().enumerate().filter(|(i, _)| cpus & (1 << i) != 0);
        emu_hvf::kick_vcpus(handles.filter_map(|(_, h)| h.get().copied()));
    }

    fn spi_router(&self, intid: u32) -> Option<u64> {
        Vm::spi_router(intid).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Power {
    Off,
    Pending { entry: u64, ctx: u64 },
    On,
}

struct CpuSlot {
    power: Mutex<Power>,
    cv: Condvar,
}

/// The VM, its vCPUs' wake state and their PSCI power states. One per process.
pub struct Hypervisor {
    vm: Vm,
    wakers: Arc<Wakers>,
    slots: Vec<CpuSlot>,
    /// The guest's clock and the gate its vCPUs pass ([`Hypervisor::use_clock`]).
    clock: OnceLock<(Arc<GuestClock>, Arc<Gate>)>,
    /// The profiler's marks and the RAM its walks read ([`Hypervisor::use_profiler`]). After
    /// `vm`, so the VM goes before this hold on guest RAM does.
    profiler: OnceLock<(Arc<Bound>, Arc<GuestRam>)>,
    /// The image's API level ([`Hypervisor::use_api_level`]): what the guest's `ID_AA64PFR1_EL1` shows.
    api_level: OnceLock<Option<u32>>,
    /// RAM whose pages are replaced while the guest runs ([`Hypervisor::use_area`]). After `vm`, as
    /// guest RAM has to be.
    area: OnceLock<Arc<GuestRam>>,
}

/// What the guest clock drives the vCPUs through ([`crate::clock`]): `mach_absolute_time`'s
/// counter, which the vtimer offset is subtracted from, and the wakers' kick. Each vCPU programs
/// the gate's offset on its own thread (`hv_vcpu_set_vtimer_offset` works on no other), so the
/// VM-wide step has nothing to do.
struct HvfClock {
    wakers: Arc<Wakers>,
}

impl ClockBackend for HvfClock {
    fn host_ticks(&self) -> u64 {
        emu_hvf::host_ticks()
    }

    fn freq_hz(&self) -> u64 {
        const TICKS: u64 = 1_000_000_000;
        (u128::from(TICKS) * 1_000_000_000 / u128::from(emu_hvf::ticks_to_nanos(TICKS).max(1))) as u64
    }

    fn kick_all(&self) {
        self.wakers.wake_all();
    }

    fn apply_offset(&self, _offset: u64) -> Result<(), String> {
        Ok(())
    }
}

impl Hypervisor {
    /// Creates the VM for `cpus` vCPUs.
    pub fn new(cpus: u32) -> anyhow::Result<Hypervisor> {
        let vm = Vm::new().context("creating the VM (is the binary signed with com.apple.security.hypervisor?)")?;
        let n = cpus as usize;
        let control = HvVcpus { handles: (0..n).map(|_| OnceLock::new()).collect() };
        Ok(Hypervisor {
            vm,
            wakers: Arc::new(Wakers::new(n, control, wake::Mode::from_env())),
            slots: (0..n).map(|_| CpuSlot { power: Mutex::new(Power::Off), cv: Condvar::new() }).collect(),
            clock: OnceLock::new(),
            profiler: OnceLock::new(),
            api_level: OnceLock::new(),
            area: OnceLock::new(),
        })
    }

    /// Tells the vCPUs the image's API level, which decides whether the guest sees BTI
    /// ([`crate::vcpu::guest_id_aa64pfr1`]). Call before [`Hypervisor::start_vcpus`]; unset reads
    /// as unknown.
    pub fn use_api_level(&self, api: Option<u32>) {
        let _ = self.api_level.set(api);
    }

    /// Lets `clock` drive this VM's guest time: binds it (the counter starts at zero now) and
    /// starts its rate driver. Call before [`Hypervisor::start_vcpus`].
    pub fn use_clock(&self, clock: &Arc<GuestClock>) -> anyhow::Result<()> {
        let gate = clock.bind(Arc::new(HvfClock { wakers: self.wakers.clone() }), self.slots.len());
        if self.clock.set((clock.clone(), gate)).is_err() {
            anyhow::bail!("the guest clock is already bound to this VM");
        }
        clock.spawn_driver().context("starting the guest clock's driver")?;
        Ok(())
    }

    /// Lets `hub` sample this boot's vCPUs (#186): a round kicks them out of the guest together
    /// and each samples itself at the exit, walking its stack through `mem`. Call before
    /// [`Hypervisor::start_vcpus`].
    pub fn use_profiler(&self, hub: &Hub, mem: &Arc<GuestRam>) {
        let wakers = self.wakers.clone();
        let bound = hub.bind(self.slots.len() as u32, Box::new(move |mask| wakers.control().kick(mask)));
        let _ = self.profiler.set((bound, mem.clone()));
    }

    /// The guest's stage-2 translation granule in KiB: 4, or 16 before macOS 26.
    pub fn granule_kib(&self) -> u32 {
        self.vm.granule_kib()
    }

    /// Maps `ram` into the guest at its base address (the caller keeps it alive past the VM).
    pub fn map_ram(&self, ram: &GuestRam) -> Result<(), Error> {
        self.vm.map_ram(ram)
    }

    /// Has a vCPU that finds nothing in `area`, which is all mapped, try again: it came while a part
    /// was being replaced ([`GuestRam::cover`], [`GuestRam::discard`]). Call before
    /// [`Hypervisor::start_vcpus`].
    pub fn use_area(&self, area: &Arc<GuestRam>) {
        let _ = self.area.set(area.clone());
    }

    /// Creates the in-kernel GICv3. Must run before any vCPU is created.
    pub fn create_gic(&self, dist_base: u64, redist_base: u64) -> Result<GicInfo, Error> {
        let g = self.vm.create_gic(dist_base, redist_base)?;
        Ok(GicInfo {
            dist_base: g.dist_base,
            dist_size: g.dist_size,
            redist_base: g.redist_base,
            v2_cpu_iface: None,
            redist_region_size: g.redist_region_size,
            spi_base: g.spi_base,
            spi_count: g.spi_count,
        })
    }

    /// The line for SPI `intid`: raising it rouses the vCPU the SPI is routed to.
    pub fn spi(&self, intid: u32) -> Arc<dyn IrqLine> {
        Arc::new(GicSpi { intid, wakers: self.wakers.clone() })
    }

    /// Nothing to do: Hypervisor.framework has no ioeventfd, so QueueNotify stores exit as MMIO
    /// and reach the transport that way.
    pub fn serve_notifies(&self, notifies: Vec<super::QueueNotify>) -> anyhow::Result<()> {
        drop(notifies);
        Ok(())
    }

    /// QueueNotify stores completed in the kernel: none here.
    pub fn kernel_notifies(&self) -> u64 {
        0
    }

    /// Starts one thread per vCPU: the boot CPU at `entry` with x0 = `dtb`, the rest waiting for
    /// PSCI CPU_ON. The guest counter starts near zero, identical on every vCPU.
    pub fn start_vcpus(self: &Arc<Self>, cpus: &Arc<Cpus>, entry: u64, dtb: u64) -> anyhow::Result<Vec<JoinHandle<()>>> {
        let vtimer_offset = self.clock.get().map_or_else(emu_hvf::host_ticks, |(_, gate)| gate.offset());
        crate::vcpu::spawn_vcpus(cpus, |idx| {
            let (hv, cpus) = (self.clone(), cpus.clone());
            let boot = (idx == 0).then_some((entry, dtb));
            std::thread::Builder::new().name(format!("vcpu{idx}")).spawn(move || {
                let t = VcpuThread { hv: &hv, cpus: &cpus, idx, vtimer_offset: Cell::new(vtimer_offset) };
                cpus.finish(idx, t.main(boot));
            })
        })
    }
}

impl ForceExit for Hypervisor {
    fn force_exit_all(&self) {
        if let Some((_, gate)) = self.clock.get() {
            gate.stop();
        }
        self.wakers.wake_all();
        for slot in &self.slots {
            let _g = slot.power.lock().unwrap_or_else(|e| e.into_inner());
            slot.cv.notify_all();
        }
    }
}

/// Maps host memory the VMM doesn't own (a GPU renderer's host-visible allocation) at `ipa`;
/// see [`Vm::map_raw`]. Callable from any thread while the VM exists.
pub fn map_raw(host: HostRange, ipa: u64) -> Result<(), Error> {
    Vm::map_raw(host, ipa)
}

pub fn unmap_raw(ipa: u64, len: usize) -> Result<(), Error> {
    Vm::unmap_raw(ipa, len)
}

/// An SPI on the in-kernel GIC.
struct GicSpi {
    intid: u32,
    wakers: Arc<Wakers>,
}

impl IrqLine for GicSpi {
    fn set(&self, level: bool) {
        if let Err(e) = Vm::set_spi(self.intid, level) {
            eprintln!("emu: SPI {} -> {level}: {e}", self.intid);
        }
        if level {
            self.wakers.wake_spi(self.intid);
        }
    }
}

enum Flow {
    CpuOff,
    /// Suspend to RAM: this vCPU, the last one on, starts again at `entry` once something wakes the guest.
    Suspend {
        entry: u64,
        ctx: u64,
    },
    Stop,
}

struct VcpuThread<'a> {
    hv: &'a Hypervisor,
    cpus: &'a Cpus,
    idx: usize,
    /// The counter offset this vCPU runs with: the guest's counter is the host's less this.
    vtimer_offset: Cell<u64>,
}

impl VcpuThread<'_> {
    fn main(&self, boot: Option<(u64, u64)>) -> Result<(), Error> {
        let (idx, cpus) = (self.idx, self.cpus);
        // The guest waits on this thread: keep it eligible for performance cores even when emu's
        // parent runs at a low QoS. Not inherited by threads it spawns (see `set_qos`).
        // `UserInteractive`, not `UserInitiated`: on a Mac under 16 busy default-class loops it cut
        // the guest's missed frames from 13-20 to 8 per run (docs/research/frame-path-qos.md,
        // section 6; a noisy host, two runs, so unverified as a size). The framework also waits
        // out an idle guest's timer on this thread: fire it on time (#1619), which the class's own
        // latency tier 0 does (`set_frame_thread`; a separate tier policy would unclass it).
        emu_hvf::host::set_frame_thread();
        let vcpu = Vcpu::new()?;
        vcpu.set_sys_reg(SysReg::MPIDR_EL1, idx as u64)?;
        let pfr1 = vcpu.sys_reg(SysReg::ID_AA64PFR1_EL1)?;
        vcpu.set_sys_reg(SysReg::ID_AA64PFR1_EL1, crate::vcpu::guest_id_aa64pfr1(pfr1, self.hv.api_level.get().copied().flatten()))?;
        vcpu.set_vtimer_offset(self.vtimer_offset.get())?;
        let sctlr_reset = vcpu.sys_reg(SysReg::SCTLR_EL1)?;
        let slot = &self.hv.slots[idx];
        let _ = self.hv.wakers.control().handles[idx].set(vcpu.handle());
        if let Some((entry, x0)) = boot {
            *slot.power.lock().unwrap_or_else(|e| e.into_inner()) = Power::Pending { entry, ctx: x0 };
        }
        // Powered off, a vCPU is idle to the profiler; it says when it runs.
        let profiler = self.hv.profiler.get().map(|(b, _)| b.as_ref());
        loop {
            let (entry, ctx) = {
                let mut p = slot.power.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if cpus.is_stopping() {
                        return Ok(());
                    }
                    if let Power::Pending { entry, ctx } = *p {
                        *p = Power::On;
                        self.hv.wakers.online(idx);
                        break (entry, ctx);
                    }
                    p = slot.cv.wait(p).unwrap_or_else(|e| e.into_inner());
                }
            };
            // Architectural reset state, then the PSCI/boot entry contract: x0 = context.
            for r in 0..=30 {
                vcpu.set_reg(Reg::x(r), 0)?;
            }
            vcpu.set_sys_reg(SysReg::SCTLR_EL1, sctlr_reset)?;
            vcpu.set_reg(Reg::x(0), ctx)?;
            vcpu.set_reg(Reg::PC, entry)?;
            vcpu.set_reg(Reg::CPSR, CPSR_EL1H_DAIF)?;
            if let Some(p) = profiler {
                p.away(idx, false);
            }
            let mut flow = self.run(&vcpu);
            if let Some(p) = profiler {
                p.away(idx, true);
            }
            if let Ok(Flow::Suspend { .. }) = flow
                && let Err(e) = self.asleep(&vcpu)
            {
                flow = Err(e);
            }
            match flow? {
                Flow::Suspend { entry, ctx } => {
                    *slot.power.lock().unwrap_or_else(|e| e.into_inner()) = Power::Pending { entry, ctx };
                }
                Flow::CpuOff => {
                    self.hv.wakers.offline(idx);
                    *slot.power.lock().unwrap_or_else(|e| e.into_inner()) = Power::Off;
                }
                Flow::Stop => return Ok(()),
            }
        }
    }

    fn run(&self, vcpu: &Vcpu) -> Result<Flow, Error> {
        let (idx, cpus) = (self.idx, self.cpus);
        let stats = &cpus.stats[idx];
        let mut vtimer_masked = false;
        let gate = self.hv.clock.get().map(|(_, gate)| gate.as_ref());
        let _leave = gate.map(|g| g.leave_on_drop(idx));
        let mut seen = Seen::default();
        loop {
            if cpus.is_stopping() {
                return Ok(Flow::Stop);
            }
            // The guest clock may hold this vCPU here, and hands it a new counter offset.
            if let Some(gate) = gate {
                if let Some(offset) = gate.pass(idx, &mut seen, || Self::armed(vcpu)) {
                    vcpu.set_vtimer_offset(offset)?;
                    self.vtimer_offset.set(offset);
                }
                if cpus.is_stopping() {
                    return Ok(Flow::Stop);
                }
            }
            if vtimer_masked {
                // Unmask once the guest has handled the tick (timer no longer asserting).
                let ctl = vcpu.sys_reg(SysReg::CNTV_CTL_EL0)?;
                if ctl & 0b111 != 0b101 {
                    vcpu.set_vtimer_mask(false)?;
                    vtimer_masked = false;
                }
            }
            let t = cpus.entering_guest();
            self.hv.wakers.enter(idx);
            let exit = vcpu.run();
            self.hv.wakers.leave(idx);
            cpus.left_guest(idx, t);
            if let Some((bound, mem)) = self.hv.profiler.get()
                && let Some(round) = bound.wanted(idx)
            {
                self.sample(vcpu, bound, mem, round, IdleHint::of(&exit));
            }
            match exit? {
                Exit::Canceled => {
                    stats.canceled.fetch_add(1, Ordering::Relaxed);
                }
                Exit::VtimerActivated => {
                    // Only seen without an in-kernel GIC; raise the PPI ourselves.
                    stats.vtimer.fetch_add(1, Ordering::Relaxed);
                    vcpu.set_ppi_pending(VTIMER_PPI)?;
                    vtimer_masked = true;
                }
                Exit::Exception { syndrome, ipa, .. } => {
                    if let Some(flow) = self.exception(vcpu, syndrome, ipa)? {
                        return Ok(flow);
                    }
                }
                Exit::Unknown(r) => {
                    cpus.request_stop(crate::vcpu::StopReason::Fault(format!("vcpu{idx}: unknown exit reason {r}")));
                    return Ok(Flow::Stop);
                }
            }
        }
    }

    /// The guest sleeps: waits until an interrupt it left enabled comes, or someone rouses it ([`GuestClock::rouse`]), or the machine
    /// stops. The guest clock moves meanwhile as it does for a running guest.
    fn asleep(&self, vcpu: &Vcpu) -> Result<(), Error> {
        /// Wakes come as kicks; this only bounds what a lost one costs.
        const LOOK: Duration = Duration::from_secs(1);
        let Some((clock, gate)) = self.hv.clock.get() else { return Ok(()) };
        let _leave = gate.leave_on_drop(self.idx);
        let mut seen = Seen::default();
        clock.fell_asleep();
        let woken = loop {
            if let Some(offset) = gate.pass(self.idx, &mut seen, || None) {
                vcpu.set_vtimer_offset(offset)?;
                self.vtimer_offset.set(offset);
            }
            if self.cpus.is_stopping() || clock.take_rouse() {
                break Ok(());
            }
            match Vm::spi_waits(SPIS) {
                Ok(false) => {}
                Ok(true) => break Ok(()),
                Err(e) => break Err(e),
            }
            gate.publish(self.idx, None);
            self.cpus.parked(self.idx, || self.hv.wakers.park(self.idx, Some(LOOK)));
        };
        clock.woke();
        woken
    }

    /// Answers the profiler's `round`: this vCPU's registers, read here (the framework reads them
    /// on no other thread), and its stack walked while it is out of the guest. `hint` says whether
    /// the exit could have found the vCPU idle ([`IdleHint`]).
    fn sample(&self, vcpu: &Vcpu, bound: &Bound, mem: &GuestRam, round: u64, hint: IdleHint) {
        let t0 = bound.now_ns();
        if hint == IdleHint::WfiTrap {
            let sample = sampler::sample(mem, self.idx as u32, t0, VcpuState::Idle, MAX_DEPTH);
            bound.answer(self.idx, round, Some(sample), bound.now_ns().saturating_sub(t0));
            return;
        }
        let regs = || -> Result<Regs, Error> {
            Ok(Regs {
                pc: vcpu.reg(Reg::PC)?,
                fp: vcpu.reg(Reg::x(29))?,
                pstate: vcpu.reg(Reg::CPSR)?,
                translation: Translation {
                    sctlr: vcpu.sys_reg(SysReg::SCTLR_EL1)?,
                    tcr: vcpu.sys_reg(SysReg::TCR_EL1)?,
                    ttbr0: vcpu.sys_reg(SysReg::TTBR0_EL1)?,
                    ttbr1: vcpu.sys_reg(SysReg::TTBR1_EL1)?,
                },
            })
        };
        let state =
            |r: Regs| if hint == IdleHint::Kick && sampler::halted_in_wfi(mem, &r) { VcpuState::Idle } else { VcpuState::Running(r) };
        let sample = regs().ok().map(|r| sampler::sample(mem, self.idx as u32, t0, state(r), MAX_DEPTH));
        bound.answer(self.idx, round, sample, bound.now_ns().saturating_sub(t0));
    }

    /// The vtimer's armed deadline in guest ticks, read on this vCPU's thread.
    fn armed(vcpu: &Vcpu) -> Option<u64> {
        let ctl = vcpu.sys_reg(SysReg::CNTV_CTL_EL0).ok()?;
        emu_proto::guest_time::vtimer_deadline(ctl, vcpu.sys_reg(SysReg::CNTV_CVAL_EL0).ok()?)
    }

    fn advance_pc(vcpu: &Vcpu) -> Result<(), Error> {
        let pc = vcpu.reg(Reg::PC)?;
        vcpu.set_reg(Reg::PC, pc + 4)
    }

    fn fault(&self, msg: String) -> Option<Flow> {
        self.cpus.request_stop(crate::vcpu::StopReason::Fault(format!("vcpu{}: {msg}", self.idx)));
        Some(Flow::Stop)
    }

    fn exception(&self, vcpu: &Vcpu, syndrome: u64, ipa: u64) -> Result<Option<Flow>, Error> {
        let (idx, cpus) = (self.idx, self.cpus);
        let stats = &cpus.stats[idx];
        let ec = (syndrome >> 26) & 0x3f;
        let iss = syndrome & 0x01ff_ffff;
        match ec {
            // A load, store or fetch that came while a part of the area was being replaced.
            EC_DABT_LOWER | EC_IABT_LOWER
                if DataAbort::is_translation_fault(iss) && self.hv.area.get().is_some_and(|a| a.guest_reaches(ipa)) => {}
            EC_DABT_LOWER => {
                let Some(abort) = DataAbort::decode(iss) else {
                    let pc = vcpu.reg(Reg::PC)?;
                    return Ok(self.fault(format!("data abort without syndrome at ipa {ipa:#x} (pc {pc:#x}, esr {syndrome:#x})")));
                };
                if abort.write {
                    let v = if abort.rt == 31 { 0 } else { vcpu.reg(Reg::x(abort.rt))? };
                    cpus.mmio_write(idx, ipa, &v.to_le_bytes()[..abort.size]);
                } else {
                    let mut buf = [0u8; 8];
                    cpus.mmio_read(idx, ipa, &mut buf[..abort.size]);
                    if abort.rt != 31 {
                        vcpu.set_reg(Reg::x(abort.rt), abort.load_value(&buf))?;
                    }
                }
                Self::advance_pc(vcpu)?;
            }
            EC_HVC64 | EC_SMC64 => {
                stats.hvc.fetch_add(1, Ordering::Relaxed);
                // HVC leaves PC past the instruction already; SMC traps with PC on it.
                if ec == EC_SMC64 {
                    Self::advance_pc(vcpu)?;
                }
                return self.psci(vcpu);
            }
            EC_WFX => {
                stats.wfi.fetch_add(1, Ordering::Relaxed);
                let is_wfe = iss & 1 == 1;
                Self::advance_pc(vcpu)?;
                if !is_wfe {
                    self.wfi(vcpu)?;
                }
            }
            EC_SYSREG => {
                stats.sysreg.fetch_add(1, Ordering::Relaxed);
                // Registers the framework doesn't handle (debug, PMU, ...): RAZ/WI.
                let is_read = iss & 1 == 1;
                let rt = ((iss >> 5) & 0x1f) as u32;
                let enc = iss & !(0x1f << 5) & !1;
                cpus.log_sysreg(enc, is_read);
                if is_read && rt != 31 {
                    vcpu.set_reg(Reg::x(rt), 0)?;
                }
                Self::advance_pc(vcpu)?;
            }
            EC_IABT_LOWER => {
                let pc = vcpu.reg(Reg::PC)?;
                return Ok(self.fault(format!("instruction fetch from unmapped ipa {ipa:#x} (pc {pc:#x}, esr {syndrome:#x})")));
            }
            _ => {
                let pc = vcpu.reg(Reg::PC)?;
                return Ok(self.fault(format!("unhandled exception class {ec:#x} (pc {pc:#x}, esr {syndrome:#x})")));
            }
        }
        Ok(None)
    }

    /// Host-side WFI: waits for the timer deadline, an interrupt for this vCPU, or (while
    /// another vCPU could send an SGI, which never reaches the VMM) at most [`wake::SGI_POLL`].
    /// Under the guest clock ([`GuestClock::timer_wait`]), a frozen guest's timer waits for the
    /// resume, and a rate other than 1 scales the wait; the vCPU says its deadline for a step.
    fn wfi(&self, vcpu: &Vcpu) -> Result<(), Error> {
        let ctl = vcpu.sys_reg(SysReg::CNTV_CTL_EL0)?;
        let mut timer = None;
        let deadline = match ctl & 0b11 {
            0b01 => Some(vcpu.sys_reg(SysReg::CNTV_CVAL_EL0)?),
            _ => None,
        };
        let clock = self.hv.clock.get();
        if let Some((_, gate)) = clock {
            gate.publish(self.idx, deadline);
        }
        if let Some(cval) = deadline {
            let (host, offset) = (emu_hvf::host_ticks(), self.vtimer_offset.get());
            match clock {
                Some((clock, _)) => match clock.timer_wait(cval, host, offset) {
                    TimerWait::Due => return Ok(()),
                    TimerWait::After(d) => timer = Some(d),
                    TimerWait::Deferred => {}
                },
                None => {
                    let now = host.wrapping_sub(offset);
                    if cval <= now {
                        return Ok(());
                    }
                    timer = Some(Duration::from_nanos(emu_hvf::ticks_to_nanos(cval - now)));
                }
            }
        }
        let profiler = self.hv.profiler.get().map(|(b, _)| b.as_ref());
        if let Some(p) = profiler {
            p.away(self.idx, true);
        }
        self.cpus.parked(self.idx, || self.hv.wakers.park(self.idx, timer));
        if let Some(p) = profiler {
            p.away(self.idx, false);
        }
        Ok(())
    }

    /// Whether the guest may suspend to RAM ([`GuestClock::allow_sleep`]).
    fn may_sleep(&self) -> bool {
        self.hv.clock.get().is_some_and(|(clock, _)| clock.may_sleep())
    }

    fn psci(&self, vcpu: &Vcpu) -> Result<Option<Flow>, Error> {
        let func = vcpu.reg(Reg::x(0))? as u32;
        let arg = |n| vcpu.reg(Reg::x(n));
        let slots = &self.hv.slots;
        let ret: i64 = match func {
            // PSCI 0.2, matching the device tree. Linux looks for the calls of 1.0, suspend among them, only when it reads 1.0.
            psci::VERSION if !self.may_sleep() => psci::V0_2,
            psci::VERSION => psci::V1_0,
            psci::FEATURES if self.may_sleep() => match arg(1)? as u32 {
                psci::CPU_SUSPEND_32
                | psci::CPU_SUSPEND_64
                | psci::CPU_OFF
                | psci::CPU_ON_32
                | psci::CPU_ON_64
                | psci::AFFINITY_INFO_32
                | psci::AFFINITY_INFO_64
                | psci::MIGRATE_INFO_TYPE
                | psci::SYSTEM_OFF
                | psci::SYSTEM_RESET
                | psci::FEATURES
                | psci::SYSTEM_SUSPEND_32
                | psci::SYSTEM_SUSPEND_64 => psci::SUCCESS,
                _ => psci::NOT_SUPPORTED,
            },
            psci::SYSTEM_SUSPEND_32 | psci::SYSTEM_SUSPEND_64 if self.may_sleep() => {
                let off = |s: &CpuSlot| *s.power.lock().unwrap_or_else(|e| e.into_inner()) == Power::Off;
                if slots.iter().enumerate().all(|(i, s)| i == self.idx || off(s)) {
                    return Ok(Some(Flow::Suspend { entry: arg(1)?, ctx: arg(2)? }));
                }
                psci::DENIED
            }
            psci::CPU_SUSPEND_32 | psci::CPU_SUSPEND_64 => {
                self.wfi(vcpu)?;
                psci::SUCCESS
            }
            psci::CPU_OFF => return Ok(Some(Flow::CpuOff)),
            psci::CPU_ON_32 | psci::CPU_ON_64 => {
                let target = (arg(1)? & 0xff) as usize;
                let (entry, ctx) = (arg(2)?, arg(3)?);
                match slots.get(target) {
                    None => psci::INVALID_PARAMS,
                    Some(slot) => {
                        let mut p = slot.power.lock().unwrap_or_else(|e| e.into_inner());
                        match *p {
                            Power::On => psci::ALREADY_ON,
                            Power::Pending { .. } => psci::ON_PENDING,
                            Power::Off => {
                                // Online before it runs: from now on it can send SGIs.
                                self.hv.wakers.online(target);
                                *p = Power::Pending { entry, ctx };
                                slot.cv.notify_all();
                                psci::SUCCESS
                            }
                        }
                    }
                }
            }
            psci::AFFINITY_INFO_32 | psci::AFFINITY_INFO_64 => {
                let target = (arg(1)? & 0xff) as usize;
                match slots.get(target) {
                    None => psci::INVALID_PARAMS,
                    Some(slot) => match *slot.power.lock().unwrap_or_else(|e| e.into_inner()) {
                        Power::On => 0,
                        Power::Off => 1,
                        Power::Pending { .. } => 2,
                    },
                }
            }
            psci::MIGRATE_INFO_TYPE => 2, // no trusted OS
            psci::SYSTEM_OFF => {
                self.cpus.request_stop(crate::vcpu::StopReason::PowerOff);
                return Ok(Some(Flow::Stop));
            }
            psci::SYSTEM_RESET => {
                self.cpus.request_stop(crate::vcpu::StopReason::Reset);
                return Ok(Some(Flow::Stop));
            }
            _ => psci::NOT_SUPPORTED,
        };
        vcpu.set_reg(Reg::x(0), ret as u64)?;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trap(syndrome: u64) -> Result<Exit, Error> {
        Ok(Exit::Exception { syndrome, virtual_address: 0, ipa: 0 })
    }

    #[test]
    fn a_trapped_wfi_is_idle_a_kick_is_checked_and_other_exits_are_busy() {
        // ESR_EL2 for WFI (EC 0x01, IL set, ISS TI=0) and for WFE (TI=1).
        let wfi = EC_WFX << 26 | 1 << 25;
        assert_eq!(IdleHint::of(&trap(wfi)), IdleHint::WfiTrap);
        assert_eq!(IdleHint::of(&trap(wfi | 1)), IdleHint::Busy, "WFE spins, it doesn't idle");
        assert_eq!(IdleHint::of(&Ok(Exit::Canceled)), IdleHint::Kick);
        assert_eq!(IdleHint::of(&trap(EC_HVC64 << 26 | 1 << 25)), IdleHint::Busy);
        assert_eq!(IdleHint::of(&trap(EC_DABT_LOWER << 26 | 1 << 25)), IdleHint::Busy);
        assert_eq!(IdleHint::of(&Ok(Exit::VtimerActivated)), IdleHint::Busy);
        assert_eq!(IdleHint::of(&Ok(Exit::Unknown(7))), IdleHint::Busy);
    }
}
