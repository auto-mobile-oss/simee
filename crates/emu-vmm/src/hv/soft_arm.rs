//! simee's own arm64 CPU (`emu-a64interp`) under the arm64 board, for a host without a hypervisor
//! (#6233, docs/design/arm64-translator.md). What Hypervisor.framework and KVM provide is here: the
//! GICv3 and the generic timer (`emu-gicv3`), PSCI and `wfi`. Each vCPU is interpreted on a host
//! thread of its own. Nothing in it is the host's, so it builds and tests on every host, but for
//! guest user code run natively when `EMU_ARM_NATIVE=1` asks for it, which only an arm64 Linux
//! host does (`native_el0.rs`, #6234).
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use emu_a64cpu::{CpuState, class};
use emu_a64interp::{Mmu, Step, step};
use emu_a64run::Translator;
use emu_gicv3::{Cpu, DIST_SIZE, Distributor, GenericTimers, REDIST_STRIDE, SPI_COUNT};
use emu_hvf::{GuestRam, HostMemory, HostView, RamRange};
use emu_shootdown::Shootdown;

use super::GicInfo;
use super::psci::{self, CpuSlot};
use crate::irq::IrqLine;
use crate::vcpu::{Cpus, ForceExit, StopReason};

mod board;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod mirror;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod native_el0;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[path = "soft_arm/native_unavailable.rs"]
mod native_el0;
mod native_options;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod native_stints;
mod sample;
mod smp;

use board::{Board, TAKEN};
use native_el0::{Control, Native, NativeRam, Ran};
pub use native_options::{NATIVE_VAR, Options};
use smp::{Caches, Inbox};

/// What `EMU_ARM_NATIVE` and its companion say: `None` to interpret all of the guest.
#[cfg_attr(not(hv), allow(dead_code))]
pub fn native_options() -> anyhow::Result<Option<Options>> {
    let options = native_options::options(|name| std::env::var_os(name)).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(options.is_none() || native_el0::available(), "{NATIVE_VAR}: native user code needs an arm64 Linux host");
    Ok(options)
}

/// `CNTFRQ_EL0`: 62.5 MHz, so a tick is [`TICK_NS`].
const FREQUENCY: u32 = 62_500_000;
const TICK_NS: u64 = 16;
/// As many as one SGI's list names, and each is the low byte of its `MPIDR_EL1`.
const MAX_CPUS: u32 = 16;
/// How many instructions pass between looks at the clock and at a stop.
const LOOK_EVERY: u64 = 0x100;
/// The same for translated code, whose instructions are cheap beside coming out of it.
const LOOK_EVERY_TRANSLATED: u64 = 0x1000;
/// `1`: translate the guest's code, what of it can be (#6235).
pub const TRANSLATE_VAR: &str = "EMU_ARM_TRANSLATE";
/// How often a running vCPU says what it has done.
const REPORT_EVERY: Duration = Duration::from_secs(30);

/// Whether [`TRANSLATE_VAR`] asks for translation.
fn translation_asked() -> anyhow::Result<bool> {
    match std::env::var(TRANSLATE_VAR).as_deref().map(str::trim) {
        Err(_) | Ok("" | "0") => Ok(false),
        Ok("1") => Ok(true),
        Ok(other) => anyhow::bail!("{TRANSLATE_VAR}={other}: use 1 or 0"),
    }
}

/// The guest's counter. With native user code it is the host's own, which that code reads with no
/// trap; else it starts at 0 with the machine.
#[derive(Clone, Copy)]
struct Clock {
    /// The host's monotonic time when the counter was 0.
    since: u64,
    frequency: u32,
    host: bool,
}

impl Clock {
    fn new(host: bool) -> Clock {
        let frequency = if host { u32::try_from(native_el0::counter_frequency()).unwrap_or(FREQUENCY) } else { FREQUENCY };
        Clock { since: sim_hostclock::mono_ns(), frequency, host }
    }

    fn count(&self) -> u64 {
        if self.host { native_el0::counter() } else { (sim_hostclock::mono_ns() - self.since) / TICK_NS }
    }

    fn duration(&self, ticks: u64) -> Duration {
        let ns = u128::from(ticks) * 1_000_000_000 / u128::from(self.frequency.max(1));
        Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX))
    }
}

/// The GIC: what device threads reach too.
struct Gic {
    dist: Distributor,
    /// Each vCPU's redistributor and CPU interface.
    cpus: Box<[Cpu]>,
}

/// What others reach of one vCPU's thread.
struct Vcpu {
    /// What it waits on for an interrupt, with `gic`.
    wake: Condvar,
    /// It has to look at its mailbox and ask the GIC again.
    changed: AtomicBool,
    /// The stub's thread that runs guest code for it now, to be interrupted when `changed` is set.
    running: native_el0::Running,
    /// Other vCPUs broadcast invalidations for it to serve, which it does as it is, even where a stub runs guest code
    /// for it (`native_el0::Native::settle`), and `nudge` ends that wait.
    shot: AtomicBool,
    nudge: native_el0::Wake,
}

struct Shared {
    gic: Mutex<Gic>,
    vcpus: Box<[Vcpu]>,
    /// Whether each is on, as PSCI has it.
    slots: Box<[CpuSlot]>,
    /// What vCPUs ask of each other's TLBs.
    shootdown: Shootdown<Inbox>,
    /// Host memory mapped into the guest beside its RAM (the GPU's blobs).
    mapped: HostMap,
    /// Whether a shootdown leaves a stub's thread running when it can (`EMU_ARM_NATIVE_LIVE`).
    live: bool,
    /// A test's stream of wakes: each time a vCPU serves, it is asked to serve again and its wait is woken, after the
    /// mark that wait was given.
    #[cfg(test)]
    storm: AtomicBool,
}

/// Host memory at guest addresses: what a hypervisor's stage 2 holds for it.
#[derive(Default)]
pub(crate) struct HostMap {
    /// Address and memory. No two overlap.
    ranges: RwLock<Vec<(u64, HostView)>>,
}

impl HostMap {
    pub(crate) fn map(&self, host: Arc<dyn HostMemory>, at: u64) -> anyhow::Result<()> {
        let view = HostView::new(host);
        let end = at.checked_add(view.len() as u64).ok_or_else(|| anyhow::anyhow!("past the end of the address space"))?;
        let mut ranges = self.ranges.write().unwrap_or_else(PoisonError::into_inner);
        anyhow::ensure!(!ranges.iter().any(|(a, v)| *a < end && at < a + v.len() as u64), "something is mapped at {at:#x}");
        ranges.push((at, view));
        Ok(())
    }

    /// Removes the mapping of exactly `len` bytes at `at`. No vCPU reaches it once this returns.
    pub(crate) fn unmap(&self, at: u64, len: usize) -> anyhow::Result<()> {
        let mut ranges = self.ranges.write().unwrap_or_else(PoisonError::into_inner);
        let found = ranges.iter().position(|(a, v)| *a == at && v.len() == len);
        let found = found.ok_or_else(|| anyhow::anyhow!("no mapping of {len:#x} bytes at {at:#x}"))?;
        ranges.swap_remove(found);
        Ok(())
    }

    /// `f` on the mapping that `address` is in, with the offset in it.
    fn with<T>(&self, address: u64, f: impl FnOnce(&HostView, u64) -> T) -> Option<T> {
        let ranges = self.ranges.read().unwrap_or_else(PoisonError::into_inner);
        let (at, view) = ranges.iter().find(|(a, v)| address >= *a && address - *a < v.len() as u64)?;
        Some(f(view, address - at))
    }
}

/// The running machine, for host memory mapped from any thread.
static CURRENT: Mutex<Weak<Shared>> = Mutex::new(Weak::new());

/// Whether simee's own CPU runs this process's arm64 guest.
#[cfg_attr(not(hv), allow(dead_code))]
pub(super) enum Running {
    Yes(Mapper),
    /// It did, and is gone.
    Ended,
    Never,
}

#[cfg_attr(not(hv), allow(dead_code))]
pub(super) fn running() -> Running {
    let current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
    match current.upgrade() {
        Some(shared) => Running::Yes(Mapper(shared)),
        None if current.ptr_eq(&Weak::new()) => Running::Never,
        None => Running::Ended,
    }
}

/// Before another guest of this process.
#[cfg_attr(not(hv), allow(dead_code))]
pub(super) fn forget() {
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Weak::new();
}

/// The running machine's [`HostMap`].
pub(super) struct Mapper(Arc<Shared>);

#[cfg_attr(not(hv), allow(dead_code))]
impl Mapper {
    pub(super) fn map(&self, host: Arc<dyn HostMemory>, at: u64) -> anyhow::Result<()> {
        self.0.mapped.map(host, at)
    }

    pub(super) fn unmap(&self, at: u64, len: usize) -> anyhow::Result<()> {
        self.0.mapped.unmap(at, len)
    }
}

/// The CPUs, their interrupt controller and the RAM they run in. One per machine.
pub struct Hypervisor {
    shared: Arc<Shared>,
    ram: Mutex<Vec<Arc<GuestRam>>>,
    /// The distributor's and the redistributor's addresses.
    gic_at: OnceLock<(u64, u64)>,
    /// Guest user code runs natively: how, and the RAM its stubs map.
    native: Option<Options>,
    native_ram: OnceLock<(Arc<NativeRam>, Arc<GuestRam>)>,
    /// Whether the guest's code is translated: what [`TRANSLATE_VAR`] says, unless set before.
    translate: OnceLock<bool>,
}

impl Hypervisor {
    /// A machine of `cpus` vCPUs, at most [`MAX_CPUS`], with guest user code run natively as
    /// `native` says.
    pub fn with(native: Option<Options>, cpus: u32) -> Hypervisor {
        Hypervisor {
            shared: Arc::new(Shared::new(cpus.clamp(1, MAX_CPUS) as usize, native.is_some_and(|o| o.live))),
            ram: Mutex::new(Vec::new()),
            gic_at: OnceLock::new(),
            native,
            native_ram: OnceLock::new(),
            translate: OnceLock::new(),
        }
    }

    /// The guest's main RAM, as this CPU needs it: a memory file where stubs map it too.
    pub fn guest_ram(&self, base: u64, len: u64) -> anyhow::Result<Arc<GuestRam>> {
        if self.native.is_none() {
            return Ok(Arc::new(GuestRam::new(base, len)?));
        }
        let (stubs, mem) = NativeRam::new(base, len)?;
        let mem = Arc::new(mem);
        anyhow::ensure!(self.native_ram.set((Arc::new(stubs), mem.clone())).is_ok(), "the machine has its RAM already");
        Ok(mem)
    }

    /// Has [`super::map_memory`] map into this machine.
    #[cfg_attr(not(hv), allow(dead_code))]
    pub(super) fn host_memory_goes_here(&self) {
        *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&self.shared);
    }

    pub fn map_ram(&self, ram: &Arc<GuestRam>) {
        self.ram.lock().unwrap_or_else(PoisonError::into_inner).push(ram.clone());
    }

    pub fn create_gic(&self, dist_base: u64, redist_base: u64) -> GicInfo {
        let _ = self.gic_at.set((dist_base, redist_base));
        GicInfo {
            dist_base,
            dist_size: u64::from(DIST_SIZE),
            redist_base,
            v2_cpu_iface: None,
            redist_region_size: u64::from(REDIST_STRIDE) * self.shared.vcpus.len() as u64,
            spi_base: 32,
            spi_count: SPI_COUNT,
        }
    }

    pub fn spi(&self, intid: u32) -> Arc<dyn IrqLine> {
        Arc::new(SoftSpi { shared: self.shared.clone(), intid })
    }

    /// Starts one thread per vCPU: the boot CPU at `entry` with x0 = `dtb`, the rest waiting for
    /// PSCI `CPU_ON`.
    pub fn start_vcpus(self: &Arc<Self>, cpus: &Arc<Cpus>, entry: u64, dtb: u64) -> anyhow::Result<Vec<JoinHandle<()>>> {
        let count = self.shared.vcpus.len();
        anyhow::ensure!(cpus.count() == count, "the machine was made for {count} vCPUs, not {}", cpus.count());
        // Made here, so that a host with other pages or addresses is told before the machine starts.
        let mut natives = Vec::with_capacity(count);
        for _ in 0..count {
            natives.push(match self.native {
                Some(options) => {
                    let (stubs, mem) = self.native_ram.get().ok_or_else(|| anyhow::anyhow!("native user code has no RAM"))?;
                    Some(Native::new(stubs.clone(), mem.clone(), options, count)?)
                }
                None => None,
            });
        }
        if let Some(options) = self.native {
            eprintln!(
                "emu: guest user code runs natively (spin {})",
                options.spin.map_or_else(|| "by the host's CPUs".to_owned(), |n| n.to_string())
            );
        }
        let translate = match self.translate.get() {
            Some(&translate) => translate,
            None => {
                let asked = translation_asked()?;
                *self.translate.get_or_init(|| asked)
            }
        };
        let mut translators = Vec::with_capacity(count);
        for _ in 0..count {
            translators.push(if translate { Some(self.translator(self.native.is_some())?) } else { None });
        }
        if translate {
            eprintln!("emu: the guest's code is translated");
        }
        // One counter for all of them.
        let clock = Clock::new(self.native.is_some());
        let mut natives = natives.into_iter();
        let mut translators = translators.into_iter();
        crate::vcpu::spawn_vcpus(cpus, |idx| {
            let (hv, cpus) = (self.clone(), cpus.clone());
            let native = natives.next().flatten();
            let translator = translators.next().flatten();
            let boot = (idx == 0).then_some((entry, dtb));
            std::thread::Builder::new().name(format!("vcpu{idx}")).spawn(move || hv.thread(idx, &cpus, clock, boot, native, translator))
        })
    }

    /// One vCPU's translator, over the machine's RAM.
    fn translator(&self, native: bool) -> anyhow::Result<Translator> {
        let mut translator = Translator::new()?;
        for ram in self.ram.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            let len = usize::try_from(ram.len())?;
            let range = RamRange::new(ram.clone(), ram.base(), len).ok_or_else(|| anyhow::anyhow!("guest RAM in pieces"))?;
            translator.map(ram.base(), Arc::new(range));
        }
        if native {
            translator.leave_at_el0();
        }
        Ok(translator)
    }

    fn board<'a>(&'a self, idx: usize, cpus: &'a Cpus, clock: Clock, native: bool) -> Board<'a> {
        Board {
            idx,
            ram: self.ram.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            cpus,
            shared: &self.shared,
            gic_at: self.gic_at.get().copied(),
            timers: GenericTimers::new(0),
            clock,
            touched: true,
            native,
            translates: self.translate.get() == Some(&true),
            invalidations: Vec::new(),
            code: Vec::new(),
            outgoing: Inbox::default(),
            barrier: false,
            taken: [0; TAKEN],
        }
    }

    /// vCPU `idx`'s thread: it runs while the vCPU is on, and waits to be turned on while it is off.
    fn thread(
        &self,
        idx: usize,
        cpus: &Cpus,
        clock: Clock,
        mut boot: Option<(u64, u64)>,
        mut native: Option<Native>,
        mut translator: Option<Translator>,
    ) {
        let mut done = Done::default();
        let mut at = (0, 1);
        let start = clock.count();
        // Off unless `EMU_ARM_SAMPLE` names a file (`sample.rs`), and with translation, whose
        // instructions aren't stepped one by one.
        done.sampler = translator.is_none().then(|| sample::Sampler::from_env(idx)).flatten();
        while let Some((entry, x0)) = boot.take().or_else(|| self.shared.turned_on(idx, cpus)) {
            let mut board = self.board(idx, cpus, clock, native.is_some());
            let mut cpu = CpuState::new(idx as u64);
            cpu.pc = entry;
            cpu.x[0] = x0;
            let off = self.run(&mut board, &mut cpu, &mut native, &mut translator, &mut done, start);
            self.shared.shootdown.leave(idx);
            at = (cpu.pc, cpu.pstate.el);
            if !off {
                break;
            }
            // What the stubs have is the old life's.
            if let Some(native) = &mut native {
                native.forget();
            }
            self.shared.turn_off(idx, cpus);
        }
        if let Some(sampler) = &mut done.sampler {
            sampler.flush(done.instructions);
        }
        eprintln!("emu: {}, stopped at pc {:#x} (EL{})", done.line(idx, &clock, clock.count() - start), at.0, at.1);
        if let Some(native) = &native {
            eprintln!("emu: {}", native.line(idx));
            eprintln!("emu: {}", native.invalidation_line(idx));
        }
        if let Some(translator) = &translator {
            eprintln!("emu: software CPU: vcpu{idx}: {:?}", translator.stats());
            eprintln!("emu: translator: vcpu{idx}: {}", translator.report());
        }
    }

    /// Runs `cpu` until the machine stops, or the guest turns it off: then `true`.
    fn run(
        &self,
        board: &mut Board<'_>,
        cpu: &mut CpuState,
        native: &mut Option<Native>,
        translator: &mut Option<Translator>,
        done: &mut Done,
        start: u64,
    ) -> bool {
        let (idx, cpus, clock) = (board.idx, board.cpus, board.clock);
        let shared = &*self.shared;
        let this = &shared.vcpus[idx];
        let every = u64::try_from(u128::from(clock.frequency) * REPORT_EVERY.as_nanos() / 1_000_000_000).unwrap_or(u64::MAX);
        // Instructions left before guest code goes native again.
        let mut interpret = 0u64;
        let mut mmu = Box::new(Mmu::new());
        let mut pending = None;
        let mut due = 0;
        let mut report = board.count().saturating_add(every);
        shared.shootdown.enter(idx);
        // The instruction count of the next sample; never, without a sampler.
        let at = done.instructions;
        let mut sample_at = done.sampler.as_mut().map_or(u64::MAX, |s| at + s.interval());
        // The count of instructions at which the clock is read next.
        let mut look = done.instructions.saturating_add(LOOK_EVERY);
        while !cpus.is_stopping() {
            if board.touched || this.changed.load(Ordering::Relaxed) || this.shot.load(Ordering::Relaxed) {
                board.touched = false;
                // A read and a write at once: what set it since is seen, or sets it again.
                this.changed.swap(false, Ordering::AcqRel);
                this.shot.swap(false, Ordering::AcqRel);
                let began = board.count();
                shared.serve(idx, &mut Caches { mmu: &mut mmu, native: native.as_mut(), translator: &mut *translator, cpu: None });
                done.serving += board.count() - began;
                (pending, due) = board.sample();
            }
            if let Some(native) = native
                && pending.is_none()
                && interpret == 0
                && Native::takes(cpu)
            {
                let now = board.count();
                if now >= report {
                    report = now + every;
                    eprintln!("emu: {}, at pc {:#x} (EL0)", done.line(idx, &clock, now - start), cpu.pc);
                    eprintln!("emu: {}", native.line(idx));
                    eprintln!("emu: {}", native.invalidation_line(idx));
                    if let Some(translator) = translator {
                        eprintln!("emu: translator: vcpu{idx}: {}", translator.report());
                    }
                }
                // A timer that has come due is the board's to raise first.
                if now >= due {
                    board.touched = true;
                    continue;
                }
                let left = || (due != u64::MAX).then(|| clock.duration(due.saturating_sub(clock.count())));
                let control = Control { running: &this.running, changed: &this.changed, shot: &this.shot, wake: &this.nudge };
                let mut serve = |native: &mut Native, cpu: &CpuState| {
                    shared.serve(idx, &mut Caches { mmu: &mut mmu, native: Some(native), translator: &mut *translator, cpu: Some(cpu) });
                };
                match native.run(cpu, &control, left, &mut serve) {
                    Ran::Look => {
                        board.touched |= board.count() >= due;
                        continue;
                    }
                    // This instruction and the ones after it.
                    Ran::Interpret(more) => interpret = more,
                }
            }
            // The time of the step being sampled, to be closed once what it asked of others is done.
            let mut sampled = None;
            let (came, ran) = match translator {
                Some(translator) => {
                    let ran = translator.run(cpu, &mut mmu, board, pending, LOOK_EVERY_TRANSLATED);
                    done.interrupts += u64::from(ran.interrupted);
                    (ran.step, ran.instructions)
                }
                None => {
                    if let Some(vector) = pending
                        && cpu.interrupt(vector)
                    {
                        done.interrupts += 1;
                    }
                    if done.instructions >= sample_at
                        && let Some(sampler) = &mut done.sampler
                    {
                        sample_at = done.instructions + sampler.interval();
                        sampled = Some(sampler.before(cpu, &mut mmu, board, interpret > 0));
                    }
                    (step(cpu, &mut mmu, board), 1)
                }
            };
            done.instructions += ran;
            interpret = interpret.saturating_sub(ran);
            if done.instructions >= look {
                look = done.instructions + LOOK_EVERY;
                let now = board.count();
                board.touched |= now >= due;
                if now >= report {
                    report = now + every;
                    eprintln!("emu: {}, at pc {:#x} (EL{})", done.line(idx, &clock, now - start), cpu.pc, cpu.pstate.el);
                    eprintln!("emu: software CPU: vcpu{idx}: interrupts taken by INTID: {}", board.taken_line());
                    if let Some(native) = native {
                        eprintln!("emu: {}", native.line(idx));
                        eprintln!("emu: {}", native.invalidation_line(idx));
                    }
                    if let Some(translator) = translator {
                        eprintln!("emu: software CPU: vcpu{idx}: {:?}", translator.stats());
                        eprintln!("emu: translator: vcpu{idx}: {}", translator.report());
                    }
                }
            }
            if let Some(native) = native {
                for (what, broadcast) in board.invalidations.drain(..) {
                    native.invalidate(what, broadcast);
                }
                for address in board.code.drain(..) {
                    native.code_changed(address);
                }
            }
            if std::mem::take(&mut board.barrier) && !board.outgoing.is_empty() {
                let asked = std::mem::take(&mut board.outgoing);
                let began = board.count();
                shared.shoot_down(
                    idx,
                    &asked,
                    cpus,
                    &mut Caches { mmu: &mut mmu, native: native.as_mut(), translator: &mut *translator, cpu: None },
                );
                done.shootdowns += 1;
                done.shooting += board.count() - began;
            }
            if let Some(before) = sampled
                && let Some(sampler) = &mut done.sampler
            {
                sampler.after(before, done.instructions);
            }
            match came {
                Step::Next => {}
                // Another vCPU may hold what this one spins for, and be waiting for a host CPU.
                Step::WaitForEvent if shared.vcpus.len() > 1 => std::thread::yield_now(),
                Step::WaitForEvent => std::hint::spin_loop(),
                Step::Exception(e) => {
                    // Undefined at EL1 is a guest bug or, more likely, something this CPU lacks.
                    if e.syndrome >> 26 == class::UNKNOWN && cpu.sys.spsr & 0xc != 0 {
                        done.undefined += 1;
                        if done.undefined <= 16 {
                            eprintln!("emu: software CPU: undefined instruction at EL1, pc {:#x}", cpu.sys.elr);
                        }
                    }
                }
                Step::WaitForInterrupt => done.idle += shared.asleep(idx, || board.wait()),
                Step::Hypercall(_) | Step::SecureCall(_) => {
                    let x = [cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3]];
                    match psci::call(x, idx, &shared.slots, false, |_| {}) {
                        psci::Answer::Return(value) => cpu.x[0] = value as u64,
                        psci::Answer::Wait => {
                            done.idle += shared.asleep(idx, || board.wait());
                            cpu.x[0] = 0;
                        }
                        psci::Answer::PowerOff => cpus.request_stop(StopReason::PowerOff),
                        psci::Answer::Reset => cpus.request_stop(StopReason::Reset),
                        psci::Answer::CpuOff => return true,
                        // The guest isn't told of suspend.
                        psci::Answer::Suspend { .. } => cpus.request_stop(StopReason::Fault(format!("vcpu{idx}: suspended"))),
                    }
                }
            }
        }
        false
    }
}

/// What a run has come to.
#[derive(Default)]
struct Done {
    instructions: u64,
    interrupts: u64,
    undefined: u64,
    /// Ticks spent waiting.
    idle: u64,
    /// Barriers that waited for other vCPUs to drop translations, and the ticks they took.
    shootdowns: u64,
    shooting: u64,
    /// Ticks spent dropping what others asked, outside such a wait.
    serving: u64,
    /// `EMU_ARM_SAMPLE`'s, while this vCPU is interpreted.
    sampler: Option<sample::Sampler>,
}

impl Done {
    fn line(&self, idx: usize, clock: &Clock, ticks: u64) -> String {
        let seconds = |t: u64| clock.duration(t).as_secs_f64();
        let busy = seconds(ticks.saturating_sub(self.idle)).max(1e-9);
        format!(
            "software CPU: vcpu{idx}: {} instructions in {:.1} s ({:.1} s idle), {:.1} million a second, {} interrupts, \
             {} shootdowns ({:.2} s), {:.2} s serving others'",
            self.instructions,
            seconds(ticks),
            seconds(self.idle),
            self.instructions as f64 / busy / 1e6,
            self.interrupts,
            self.shootdowns,
            seconds(self.shooting),
            seconds(self.serving),
        )
    }
}

impl ForceExit for Hypervisor {
    fn force_exit_all(&self) {
        self.shared.force_exit_all();
    }
}

/// An SPI of the distributor's.
struct SoftSpi {
    shared: Arc<Shared>,
    intid: u32,
}

impl IrqLine for SoftSpi {
    fn set(&self, level: bool) {
        let mut guard = self.shared.gic();
        guard.dist.set_line(self.intid, level);
        let told = guard.routed_to(self.intid);
        self.shared.poke(guard, told);
    }
}

#[cfg(test)]
mod tests;
