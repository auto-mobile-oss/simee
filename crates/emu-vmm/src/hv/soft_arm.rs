//! simee's own arm64 CPU (`emu-a64interp`) under the arm64 board, for a host without a hypervisor
//! (#6233, docs/design/arm64-translator.md). What Hypervisor.framework and KVM provide is here: the
//! GICv3 and the generic timer (`emu-gicv3`), PSCI and `wfi`. One vCPU, interpreted. Nothing in it is
//! the host's, so it builds and tests on every host, but for guest user code run natively when
//! `EMU_ARM_NATIVE=1` asks for it, which only an arm64 Linux host does (`native_el0.rs`, #6234).
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use emu_a64cpu::{CpuState, Vector, class, reg};
use emu_a64interp::{Env, Mmu, Step, Tlbi, step};
use emu_a64run::Translator;
use emu_gicv3::{Cpu, DIST_SIZE, Distributor, GenericTimers, IccEffect, IccReg, REDIST_STRIDE, SPI_COUNT, TimerReg};
use emu_hvf::{GuestRam, HostMemory, HostView, RamRange};

use super::GicInfo;
use super::psci::{self, CpuSlot, Power};
use crate::irq::IrqLine;
use crate::vcpu::{Cpus, ForceExit, StopReason};

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod mirror;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod native_el0;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
#[path = "soft_arm/native_unavailable.rs"]
mod native_el0;
mod native_options;

use native_el0::{Native, NativeRam, Ran};
pub use native_options::{NATIVE_VAR, Options, SPIN_VAR};

/// What `EMU_ARM_NATIVE` and its companion say: `None` to interpret all of the guest.
#[cfg_attr(not(hv), allow(dead_code))]
pub fn native_options() -> anyhow::Result<Option<Options>> {
    let var = |name| std::env::var_os(name);
    let options = native_options::options(var(NATIVE_VAR).as_deref(), var(SPIN_VAR).as_deref()).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(options.is_none() || native_el0::available(), "{NATIVE_VAR}: native user code needs an arm64 Linux host");
    Ok(options)
}

/// `CNTFRQ_EL0`: 62.5 MHz, so a tick is [`TICK_NS`].
const FREQUENCY: u32 = 62_500_000;
const TICK_NS: u64 = 16;
/// How many instructions pass between looks at the clock and at a stop.
const LOOK_EVERY: u64 = 0x100;
/// The same for translated code, whose instructions are cheap beside coming out of it.
const LOOK_EVERY_TRANSLATED: u64 = 0x1000;
/// `1`: translate the guest's code, what of it can be (#6235).
pub const TRANSLATE_VAR: &str = "EMU_ARM_TRANSLATE";
/// How often a running vCPU says what it has done.
const REPORT_EVERY: Duration = Duration::from_secs(30);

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
    cpu: Cpu,
}

struct Shared {
    gic: Mutex<Gic>,
    /// What a waiting vCPU waits on, with `gic`.
    wake: Condvar,
    /// The vCPU has to ask the GIC again.
    changed: AtomicBool,
    /// Host memory mapped into the guest beside its RAM (the GPU's blobs).
    mapped: HostMap,
    /// The stub's thread that runs guest code now, to be interrupted when `changed` is set.
    running: native_el0::Running,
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

impl Shared {
    fn gic(&self) -> MutexGuard<'_, Gic> {
        self.gic.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn poke(&self, guard: MutexGuard<'_, Gic>) {
        // `SeqCst` with the vCPU's telling of its thread: one of the two sees the other.
        self.changed.store(true, Ordering::SeqCst);
        drop(guard);
        self.wake.notify_all();
        if let Some((pid, tid)) = native_el0::unpacked(self.running.load(Ordering::SeqCst)) {
            native_el0::kick(pid, tid);
        }
    }
}

/// The CPU, its interrupt controller and the RAM it runs in. One per machine.
pub struct Hypervisor {
    shared: Arc<Shared>,
    ram: Mutex<Vec<Arc<GuestRam>>>,
    /// The distributor's and the redistributor's addresses.
    gic_at: OnceLock<(u64, u64)>,
    /// Guest user code runs natively: how, and the RAM its stubs map.
    native: Option<Options>,
    native_ram: OnceLock<(Arc<NativeRam>, Arc<GuestRam>)>,
}

impl Default for Hypervisor {
    fn default() -> Hypervisor {
        Hypervisor::new()
    }
}

impl Hypervisor {
    pub fn new() -> Hypervisor {
        Hypervisor::with(None)
    }

    /// With guest user code run natively, as `native` says.
    pub fn with(native: Option<Options>) -> Hypervisor {
        let gic = Gic { dist: Distributor::new(), cpu: Cpu::new(0, 0, true) };
        Hypervisor {
            shared: Arc::new(Shared {
                gic: Mutex::new(gic),
                wake: Condvar::new(),
                changed: AtomicBool::new(true),
                mapped: HostMap::default(),
                running: native_el0::Running::new(0),
            }),
            ram: Mutex::new(Vec::new()),
            gic_at: OnceLock::new(),
            native,
            native_ram: OnceLock::new(),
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
            redist_region_size: u64::from(REDIST_STRIDE),
            spi_base: 32,
            spi_count: SPI_COUNT,
        }
    }

    pub fn spi(&self, intid: u32) -> Arc<dyn IrqLine> {
        Arc::new(SoftSpi { shared: self.shared.clone(), intid })
    }

    /// Runs the boot CPU, on a thread of its own, from `entry` with x0 = `dtb`.
    pub fn start_vcpus(self: &Arc<Self>, cpus: &Arc<Cpus>, entry: u64, dtb: u64) -> anyhow::Result<Vec<JoinHandle<()>>> {
        anyhow::ensure!(cpus.count() == 1, "simee's own arm64 CPU runs one vCPU, not {}", cpus.count());
        // Made here, so that a host with other pages or addresses is told before the machine starts.
        let native = match self.native {
            Some(options) => {
                let (stubs, mem) = self.native_ram.get().ok_or_else(|| anyhow::anyhow!("native user code has no RAM"))?;
                eprintln!("emu: guest user code runs natively (spin {})", options.spin);
                Some((stubs.clone(), mem.clone(), options))
            }
            None => None,
        };
        let native = native.map(|(stubs, mem, options)| Native::new(stubs, mem, options)).transpose()?;
        let mut translator = Some(self.translator(native.is_some())?);
        let mut native = Some(native);
        crate::vcpu::spawn_vcpus(cpus, |idx| {
            let (hv, cpus) = (self.clone(), cpus.clone());
            let native = native.take().flatten();
            let translator = translator.take().flatten();
            std::thread::Builder::new().name(format!("vcpu{idx}")).spawn(move || hv.run(&cpus, entry, dtb, native, translator))
        })
    }

    /// The translator [`TRANSLATE_VAR`] asks for, over the machine's RAM.
    fn translator(&self, native: bool) -> anyhow::Result<Option<Translator>> {
        match std::env::var(TRANSLATE_VAR).as_deref().map(str::trim) {
            Err(_) | Ok("" | "0") => return Ok(None),
            Ok("1") => {}
            Ok(other) => anyhow::bail!("{TRANSLATE_VAR}={other}: use 1 or 0"),
        }
        let mut translator = Translator::new()?;
        for ram in self.ram.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            let len = usize::try_from(ram.len())?;
            let range = RamRange::new(ram.clone(), ram.base(), len).ok_or_else(|| anyhow::anyhow!("guest RAM in pieces"))?;
            translator.map(ram.base(), Arc::new(range));
        }
        if native {
            translator.leave_at_el0();
        }
        eprintln!("emu: the guest's code is translated");
        Ok(Some(translator))
    }

    fn board<'a>(&'a self, cpus: &'a Cpus, native: bool) -> Board<'a> {
        Board {
            ram: self.ram.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            cpus,
            shared: &self.shared,
            gic_at: self.gic_at.get().copied(),
            timers: GenericTimers::new(0),
            clock: Clock::new(native),
            touched: true,
            native,
            invalidations: Vec::new(),
            code: Vec::new(),
            taken: [0; TAKEN],
        }
    }

    fn run(&self, cpus: &Cpus, entry: u64, dtb: u64, mut native: Option<Native>, mut translator: Option<Translator>) {
        let mut board = self.board(cpus, native.is_some());
        let clock = board.clock;
        let every = u64::try_from(u128::from(clock.frequency) * REPORT_EVERY.as_nanos() / 1_000_000_000).unwrap_or(u64::MAX);
        let start = board.count();
        // Instructions left before guest code goes native again.
        let mut interpret = 0u64;
        let slots = [CpuSlot::new(Power::On)];
        let mut cpu = CpuState::new(0);
        cpu.pc = entry;
        cpu.x[0] = dtb;
        let mut mmu = Box::new(Mmu::new());
        let mut pending = None;
        let mut due = 0;
        let mut done = Done::default();
        let mut report = start.saturating_add(every);
        // The count of instructions at which the clock is read next.
        let mut look = LOOK_EVERY;
        while !cpus.is_stopping() {
            if board.touched || self.shared.changed.load(Ordering::Relaxed) {
                board.touched = false;
                self.shared.changed.store(false, Ordering::Release);
                (pending, due) = board.sample();
            }
            if let Some(native) = &mut native
                && pending.is_none()
                && interpret == 0
                && Native::takes(&cpu)
            {
                let now = board.count();
                if now >= report {
                    report = now + every;
                    eprintln!("emu: {}, at pc {:#x} (EL0)", done.line(&clock, now - start), cpu.pc);
                    eprintln!("emu: {}", native.line());
                }
                // A timer that has come due is the board's to raise first.
                if now >= due {
                    board.touched = true;
                    continue;
                }
                let left = || (due != u64::MAX).then(|| clock.duration(due.saturating_sub(clock.count())));
                match native.run(&mut cpu, &self.shared.running, &self.shared.changed, left) {
                    Ran::Look => {
                        board.touched |= board.count() >= due;
                        continue;
                    }
                    // This instruction and the ones after it.
                    Ran::Interpret(more) => interpret = more,
                }
            }
            let (came, ran) = match &mut translator {
                Some(translator) => {
                    let ran = translator.run(&mut cpu, &mut mmu, &mut board, pending, LOOK_EVERY_TRANSLATED);
                    done.interrupts += u64::from(ran.interrupted);
                    (ran.step, ran.instructions)
                }
                None => {
                    if let Some(vector) = pending
                        && cpu.interrupt(vector)
                    {
                        done.interrupts += 1;
                    }
                    (step(&mut cpu, &mut mmu, &mut board), 1)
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
                    eprintln!("emu: {}, at pc {:#x} (EL{})", done.line(&clock, now - start), cpu.pc, cpu.pstate.el);
                    eprintln!("emu: software CPU: interrupts taken by INTID: {}", board.taken_line());
                    if let Some(native) = &native {
                        eprintln!("emu: {}", native.line());
                    }
                    if let Some(translator) = &translator {
                        eprintln!("emu: software CPU: {:?}", translator.stats());
                    }
                }
            }
            if let Some(native) = &mut native {
                for (what, broadcast) in board.invalidations.drain(..) {
                    native.invalidate(&cpu, what, broadcast);
                }
                for address in board.code.drain(..) {
                    native.code_changed(address);
                }
            }
            match came {
                Step::Next => {}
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
                Step::WaitForInterrupt => done.idle += board.wait(),
                Step::Hypercall(_) | Step::SecureCall(_) => {
                    let x = [cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3]];
                    match psci::call(x, 0, &slots, false, |_| {}) {
                        psci::Answer::Return(value) => cpu.x[0] = value as u64,
                        psci::Answer::Wait => {
                            done.idle += board.wait();
                            cpu.x[0] = 0;
                        }
                        psci::Answer::PowerOff => cpus.request_stop(StopReason::PowerOff),
                        psci::Answer::Reset => cpus.request_stop(StopReason::Reset),
                        psci::Answer::CpuOff | psci::Answer::Suspend { .. } => {
                            cpus.request_stop(StopReason::Fault("vcpu0: the guest turned its only CPU off".into()));
                        }
                    }
                }
            }
        }
        eprintln!("emu: {}, stopped at pc {:#x} (EL{})", done.line(&clock, board.count() - start), cpu.pc, cpu.pstate.el);
        if let Some(translator) = &translator {
            eprintln!("emu: software CPU: {:?}", translator.stats());
        }
        if let Some(native) = &native {
            eprintln!("emu: {}", native.line());
        }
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
}

impl Done {
    fn line(&self, clock: &Clock, ticks: u64) -> String {
        let seconds = |t: u64| clock.duration(t).as_secs_f64();
        let busy = seconds(ticks.saturating_sub(self.idle)).max(1e-9);
        format!(
            "software CPU: {} instructions in {:.1} s ({:.1} s idle), {:.1} million a second, {} interrupts",
            self.instructions,
            seconds(ticks),
            seconds(self.idle),
            self.instructions as f64 / busy / 1e6,
            self.interrupts,
        )
    }
}

/// What the vCPU reaches outside its registers ([`Env`]), on its thread.
struct Board<'a> {
    ram: Vec<Arc<GuestRam>>,
    cpus: &'a Cpus,
    shared: &'a Shared,
    gic_at: Option<(u64, u64)>,
    timers: GenericTimers,
    clock: Clock,
    /// An access of this vCPU's may have changed what is signaled.
    touched: bool,
    /// There are stubs, which have to hear of the guest's invalidations: these, since the last
    /// instruction.
    native: bool,
    invalidations: Vec<(Tlbi, bool)>,
    code: Vec<Option<u64>>,
    /// How many times each INTID was acknowledged, since the last [`Board::taken_line`].
    taken: [u64; TAKEN],
}

/// SGIs, PPIs and SPIs.
const TAKEN: usize = 32 + SPI_COUNT as usize;

/// Which of the GIC's frames `address` is in, and where.
enum Frame {
    Distributor(u32),
    Redistributor(u32),
}

impl Board<'_> {
    fn count(&self) -> u64 {
        self.clock.count()
    }

    fn frame(&self, address: u64) -> Option<Frame> {
        let (dist, redist) = self.gic_at?;
        let within = |base: u64, size: u32| address.checked_sub(base).filter(|&at| at < u64::from(size)).map(|at| at as u32);
        within(dist, DIST_SIZE).map(Frame::Distributor).or_else(|| within(redist, REDIST_STRIDE).map(Frame::Redistributor))
    }

    /// The INTIDs acknowledged since this was last asked, most often first.
    fn taken_line(&mut self) -> String {
        let mut seen: Vec<(u64, usize)> = self.taken.iter().enumerate().filter(|(_, n)| **n != 0).map(|(id, n)| (*n, id)).collect();
        seen.sort_unstable_by(|a, b| b.cmp(a));
        self.taken = [0; TAKEN];
        seen.iter().take(8).map(|(n, id)| format!("{id}: {n}")).collect::<Vec<_>>().join(", ")
    }

    /// The interrupt to signal now, and the count at which a timer's line rises.
    fn sample(&mut self) -> (Option<Vector>, u64) {
        let count = self.count();
        let mut guard = self.shared.gic();
        let gic = &mut *guard;
        gic.cpu.update_timers(&self.timers, count);
        let vector = gic.cpu.signal(&gic.dist).map(|c| if c.group1 { Vector::Irq } else { Vector::Fiq });
        (vector, self.timers.ticks_until_interrupt(count).map_or(u64::MAX, |t| count.saturating_add(t)))
    }

    /// `wfi`: until there is an interrupt to signal, masked or not, or the machine stops. Returns
    /// the ticks it took.
    fn wait(&mut self) -> u64 {
        /// A wake is a notification; this only bounds what a lost one costs.
        const LOOK: Duration = Duration::from_secs(1);
        let from = self.count();
        let mut guard = self.shared.gic();
        loop {
            let count = self.count();
            let gic = &mut *guard;
            gic.cpu.update_timers(&self.timers, count);
            if gic.cpu.signal(&gic.dist).is_some() || self.cpus.is_stopping() {
                break;
            }
            let timer = self.timers.ticks_until_interrupt(count).map(|t| self.clock.duration(t));
            let timeout = timer.map_or(LOOK, |t| t.min(LOOK));
            guard = self.shared.wake.wait_timeout(guard, timeout).unwrap_or_else(PoisonError::into_inner).0;
        }
        drop(guard);
        self.touched = true;
        self.count() - from
    }
}

impl Env for Board<'_> {
    fn tlbi(&mut self, what: Tlbi, broadcast: bool) {
        if self.native {
            self.invalidations.push((what, broadcast));
        }
    }

    fn invalidate_code(&mut self, address: Option<u64>) {
        if self.native {
            self.code.push(address);
        }
    }

    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        for ram in &self.ram {
            // Aligned accesses of an integer's size are single copies.
            let got = match into.len() {
                4 => ram.read_u32(address).map(|v| into.copy_from_slice(&v.to_le_bytes())),
                8 => ram.read_u64(address).map(|v| into.copy_from_slice(&v.to_le_bytes())),
                2 => ram.read_u16(address).map(|v| into.copy_from_slice(&v.to_le_bytes())),
                _ => ram.read(address, into),
            };
            if got.is_ok() {
                return true;
            }
        }
        if let Some(ok) = self.shared.mapped.with(address, |view, at| view.read(at, into)) {
            return ok;
        }
        let size = into.len().min(8) as u8;
        let value = match self.frame(address) {
            Some(Frame::Distributor(at)) => self.shared.gic().dist.read(at, size),
            Some(Frame::Redistributor(at)) => self.shared.gic().cpu.gicr_read(at, size),
            None => {
                self.cpus.mmio_read(0, address, &mut into[..usize::from(size)]);
                return true;
            }
        };
        into[..usize::from(size)].copy_from_slice(&value.to_le_bytes()[..usize::from(size)]);
        true
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        for ram in &self.ram {
            let put = match *from {
                [a, b, c, d] => ram.write_u32(address, u32::from_le_bytes([a, b, c, d])),
                [a, b, c, d, e, f, g, h] => ram.write_u64(address, u64::from_le_bytes([a, b, c, d, e, f, g, h])),
                [a, b] => ram.write_u16(address, u16::from_le_bytes([a, b])),
                _ => ram.write(address, from),
            };
            if put.is_ok() {
                return true;
            }
        }
        if let Some(ok) = self.shared.mapped.with(address, |view, at| view.write(at, from)) {
            return ok;
        }
        let size = from.len().min(8);
        let mut bytes = [0; 8];
        bytes[..size].copy_from_slice(&from[..size]);
        let value = u64::from_le_bytes(bytes);
        match self.frame(address) {
            Some(Frame::Distributor(at)) => self.shared.gic().dist.write(at, size as u8, value),
            Some(Frame::Redistributor(at)) => self.shared.gic().cpu.gicr_write(at, size as u8, value),
            None => {
                self.cpus.mmio_write(0, address, &from[..size]);
                return true;
            }
        }
        self.touched = true;
        true
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        self.ram
            .iter()
            .find_map(|ram| ram.compare_exchange(address, size, current, new))
            .or_else(|| self.shared.mapped.with(address, |view, at| view.compare_exchange(at, size, current, new)).flatten())
    }

    fn read_register(&mut self, number: u16) -> Option<u64> {
        let (op0, op1, crn, crm, op2) = reg::fields(number);
        if let Some(timer) = TimerReg::decode(op0, op1, crn, crm, op2) {
            return Some(self.timers.read(timer, self.count(), self.clock.frequency));
        }
        if let Some(icc) = IccReg::decode(op0, op1, crn, crm, op2) {
            let mut guard = self.shared.gic();
            let gic = &mut *guard;
            let value = gic.cpu.icc_read(&mut gic.dist, icc);
            if matches!(icc, IccReg::Iar0 | IccReg::Iar1)
                && let Some(count) = value.and_then(|id| self.taken.get_mut(id as usize))
            {
                *count += 1;
            }
            // Reading an IAR takes the interrupt.
            self.touched = true;
            return value;
        }
        if number == reg::ISR_EL1 {
            let mut guard = self.shared.gic();
            let gic = &mut *guard;
            return Some(gic.cpu.signal(&gic.dist).map_or(0, |c| if c.group1 { 1 << 7 } else { 1 << 6 }));
        }
        eprintln!("emu: software CPU: no register S{op0}_{op1}_C{crn}_C{crm}_{op2} to read");
        None
    }

    fn write_register(&mut self, number: u16, value: u64) -> bool {
        let (op0, op1, crn, crm, op2) = reg::fields(number);
        if let Some(timer) = TimerReg::decode(op0, op1, crn, crm, op2) {
            let count = self.count();
            self.touched = true;
            return self.timers.write(timer, count, value);
        }
        if let Some(icc) = IccReg::decode(op0, op1, crn, crm, op2) {
            let mut guard = self.shared.gic();
            let gic = &mut *guard;
            let Some(effect) = gic.cpu.icc_write(&mut gic.dist, icc, value) else { return false };
            if let IccEffect::Send(sgi) = effect
                && sgi.targets(gic.cpu.affinity, true)
            {
                gic.cpu.receive_sgi(sgi);
            }
            self.touched = true;
            return true;
        }
        eprintln!("emu: software CPU: no register S{op0}_{op1}_C{crn}_C{crm}_{op2} to write {value:#x} to");
        false
    }
}

impl ForceExit for Hypervisor {
    fn force_exit_all(&self) {
        // Taking the lock first: a vCPU between its look and its wait hears the notification.
        let guard = self.shared.gic();
        self.shared.poke(guard);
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
        self.shared.poke(guard);
    }
}

#[cfg(test)]
mod tests;
