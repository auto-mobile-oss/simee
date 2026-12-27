//! A machine of software x86-64 CPUs (#4827, docs/design/x86-translator.md sections 5 and 8): a thread for
//! each vCPU, their interrupts, clocks and halts, around the interpreter and the translated code. The
//! board plugs in with [`Board`], and `emu-vmm` will use a [`Machine`] where it uses KVM.
//!
//! Up to 255 vCPUs, in the interpreter or in translated code ([`Engine`]). The caller gives each a thread of its own; the first
//! starts from [`Machine::set_boot_state`], and the others wait for a startup IPI.

mod check;
mod count;
mod idle;
mod irq;
mod link;
mod mailbox;
mod mmu;
mod smc;
mod smp;
mod spent;
#[cfg(feature = "tear")]
pub mod tear;
mod time;
mod translate;
mod vcpu;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use emu_hvf::{GuestRam, HostMemory};
use emu_lapic::Lapic;
use emu_x86cache::Grace;
pub use emu_x86cache::Took;
use emu_x86cpu::{Activity, CpuModel, CpuState};
use emu_x86dec::{Feature, Model};
pub use emu_x86run::Error;
use emu_x86run::{Area, CodeMemory, Counter, Memory};

use crate::mailbox::{Mail, request};
pub use crate::spent::{Part, Spent};
use crate::time::{Alarm, Source};
use crate::translate::{Code, Translator};
use crate::vcpu::Vcpu;

/// The machine around the CPUs. Called on a vCPU's thread, which counts as out of the guest meanwhile.
pub trait Board: Send + Sync {
    /// 1, 2, 4 or 8 bytes, as are those of the next.
    fn mmio_read(&self, cpu: usize, at: u64, into: &mut [u8]);
    fn mmio_write(&self, cpu: usize, at: u64, from: &[u8]);
    fn port_read(&self, cpu: usize, port: u16, into: &mut [u8]);
    fn port_write(&self, cpu: usize, port: u16, from: &[u8]);
    /// The guest ended a level-triggered interrupt.
    fn eoi(&self, vector: u8);
}

pub trait Clock: Send + Sync {
    /// The guest's counter, when it isn't the host's plus an offset. Always one or always the other.
    ///
    /// It counts at the rate that the model's CPUID gives, or stands still, and doesn't go back: the guest would see that. Two threads may
    /// see it a little apart. A timer then comes late by as much, and none gets lost.
    ///
    /// Every vCPU asks from inside the guest, for each `rdtsc` of the interpreter's among others, and so does the timers' thread. So it is
    /// quick, waits for nobody, and doesn't call the [`Machine`]: [`Machine::ram_written`] and [`Machine::unmap_host`] wait until each
    /// vCPU has been outside.
    fn now(&self) -> Option<u64>;
}

pub struct Config {
    pub cpus: usize,
    pub ram: Arc<GuestRam>,
    /// Its TSC goes at [`tsc_hz`], unless `clock` answers.
    pub model: CpuModel,
    pub engine: Engine,
    /// Bytes of translated code to keep.
    pub code_cache: u32,
    pub clock: Arc<dyn Clock>,
}

/// What runs the guest's instructions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Engine {
    /// Translated code, and the interpreter for what that leaves to it. x86-64 Linux only.
    #[default]
    Translate,
    /// The interpreter alone, on any host. Slow, and simpler to find a mistake in.
    Interpret,
}

/// The CPU to offer an Android guest on this host. With the SHA and AES instructions where the host has them: a first boot
/// takes half the instructions then. And with RDRAND and RDSEED where it has those: init waits for random numbers otherwise.
pub fn host_model(physical_bits: u8) -> CpuModel {
    with_hosts_instructions(CpuModel::android(physical_bits, Some(tsc_hz())))
}

/// `model` with what this host's CPU has of the instructions that not every guest is offered.
fn with_hosts_instructions(mut model: CpuModel) -> CpuModel {
    if emu_x86run::sha_aes() {
        model = model.with_sha_aes();
    }
    if emu_x86run::has_rdrand() {
        model = model.with_rdrand();
    }
    if emu_x86run::has_rdseed() {
        model = model.with_rdseed();
    }
    model
}

/// Whether this host can run guests on [`Engine::Translate`]: its CPU has the instructions that a guest is offered, and the
/// system lets a process make code. The error says what is missing. What may pass, such as too little memory just now, is no
/// reason to say no: a boot that meets it says so.
pub fn usable() -> Result<(), Error> {
    // The counter's rate has no part in it, and takes time to measure.
    let model = with_hosts_instructions(CpuModel::android(40, None));
    let tried = CodeMemory::new(1 << 20).and_then(|_| Area::new(decodes(&model)));
    match tried {
        Err(e @ Error::Unavailable(_)) => Err(e),
        Ok(_) | Err(Error::Os(..)) => Ok(()),
    }
}

/// The instructions that `model`'s CPUID says it has.
fn decodes(model: &CpuModel) -> &'static Model {
    const fn with(sha_aes: bool, rdrand: bool, rdseed: bool) -> Model {
        let base = if sha_aes { Model::ANDROID_SHA_AES } else { Model::ANDROID };
        let base = if rdrand { base.with(&[Feature::RDRAND]) } else { base };
        if rdseed { base.with(&[Feature::RDSEED]) } else { base }
    }
    static ALL: [Model; 8] = {
        let mut all = [Model::none(); 8];
        let mut n = 0;
        while n < all.len() {
            all[n] = with(n & 1 != 0, n & 2 != 0, n & 4 != 0);
            n += 1;
        }
        all
    };
    &ALL[usize::from(model.sha_aes) | usize::from(model.rdrand) << 1 | usize::from(model.rdseed) << 2]
}

/// How fast the counter behind the guest's TSC goes on this host, for [`CpuModel::android`].
pub fn tsc_hz() -> u64 {
    Counter::new().hz()
}

/// An interrupt message from an I/O APIC or an MSI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message {
    pub vector: u8,
    pub dest: u8,
    pub logical: bool,
    /// The delivery mode, as the message has it.
    pub delivery: u8,
    pub level: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Stopped,
    /// A triple fault, or something of the guest's that this CPU doesn't have, such as a task switch: which, and the registers.
    Shutdown(String),
}

/// The CPUs of a guest. The caller gives each a thread, with [`Machine::run`].
pub struct Machine {
    inner: Arc<Inner>,
    alarm: Option<JoinHandle<()>>,
}

/// What the vCPUs, the alarm's thread and the callers share.
struct Inner {
    memory: Arc<Memory>,
    model: CpuModel,
    /// The instructions that `model` has.
    decodes: &'static Model,
    source: Source,
    /// By vCPU, as are the next three.
    mail: Box<[Mail]>,
    ran: Box<[AtomicBool]>,
    counters: Box<[Mutex<Counters>]>,
    /// What [`count`] made of each vCPU's run.
    profiles: Box<[Mutex<String>]>,
    alarm: Alarm,
    /// Who is in the guest.
    grace: Grace,
    /// Until the boot CPU runs.
    boot: Mutex<Option<CpuState>>,
    /// With [`Engine::Translate`].
    translator: Option<Translator>,
}

/// Where a vCPU's registers are.
enum Registers {
    /// For the interpreter alone.
    Own(Box<CpuState>),
    /// Where translated code has them.
    Area(Box<Area>),
}

impl Registers {
    fn get(&self) -> &CpuState {
        match self {
            Registers::Own(s) => s,
            Registers::Area(area) => area.registers(),
        }
    }

    fn get_mut(&mut self) -> &mut CpuState {
        match self {
            Registers::Own(s) => s,
            Registers::Area(area) => area.registers_mut(),
        }
    }
}

impl Inner {
    fn new(cpus: usize, ram: Arc<GuestRam>, model: CpuModel, clock: Arc<dyn Clock>) -> Inner {
        let source = Source::new(clock, &model);
        Inner {
            memory: Arc::new(Memory::new(ram)),
            decodes: decodes(&model),
            model,
            source,
            mail: (0..cpus).map(|cpu| Mail::new(&Lapic::new(cpu as u32, cpu == 0))).collect(),
            ran: (0..cpus).map(|_| AtomicBool::new(false)).collect(),
            counters: (0..cpus).map(|_| Mutex::default()).collect(),
            profiles: (0..cpus).map(|_| Mutex::default()).collect(),
            alarm: Alarm::new(cpus),
            grace: Grace::new(cpus),
            boot: Mutex::new(Some(CpuState::reset(true))),
            translator: None,
        }
    }

    fn code(&self) -> Option<Code<'_>> {
        self.translator.as_ref().map(|translator| Code { inner: self, translator })
    }

    fn counters(&self, cpu: usize) -> MutexGuard<'_, Counters> {
        self.counters[cpu].lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for Machine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Machine").field("cpus", &self.inner.mail.len()).finish_non_exhaustive()
    }
}

fn unavailable(what: &str) -> Error {
    Error::Unavailable(what.into())
}

/// Stops every vCPU when it is dropped.
struct Ends<'a>(&'a Machine);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl Machine {
    pub fn new(config: Config) -> Result<Arc<Machine>, Error> {
        let Config { cpus, ram, model, engine, code_cache, clock } = config;
        if !(1..=smp::MOST).contains(&cpus) {
            return Err(unavailable("simee's own x86-64 CPU has 1 to 255 vCPUs"));
        }
        if model.sha_aes && !emu_x86run::sha_aes() {
            return Err(unavailable("the CPU model has SHA and AES instructions, and this host's CPU doesn't"));
        }
        if model.rdrand && !emu_x86run::has_rdrand() || model.rdseed && !emu_x86run::has_rdseed() {
            return Err(unavailable("the CPU model has RDRAND or RDSEED, and this host's CPU doesn't"));
        }
        let ram_pages = ram.regions().map(|(at, len)| (at + len).div_ceil(4096)).max().unwrap_or(0) as usize;
        let mut inner = Inner::new(cpus, ram, model, clock);
        if engine == Engine::Translate {
            let mut translator = Translator::new(inner.decodes, code_cache, ram_pages, cpus)?;
            translator.cpu.tsc = inner.source.is_hosts();
            translator.cpu.waits = Counter::new().waits();
            // Before anybody can send a vCPU something: its requests go to the area from the start.
            for (cpu, mail) in inner.mail.iter().enumerate() {
                mail.bell.set_area(translator.area(cpu));
            }
            inner.translator = Some(translator);
        }
        let inner = Arc::new(inner);
        // CPUID would tell the guest a rate that its clock doesn't keep.
        if inner.source.error() > 1000 {
            return Err(unavailable("the CPU model's TSC doesn't go at the host's rate: see tsc_hz()"));
        }
        let on_thread = inner.clone();
        let alarm = std::thread::Builder::new()
            .name("x86 timers".into())
            .spawn(move || on_thread.alarm.run(&on_thread.source, &|cpu| on_thread.mail[cpu].bell.request(request::TIMER)))
            .map_err(|e| Error::Os("starting the timers' thread", e))?;
        Ok(Arc::new(Machine { inner, alarm: Some(alarm) }))
    }

    /// Where the boot CPU starts. The others wait for a startup IPI. An error once it runs.
    pub fn set_boot_state(&self, state: CpuState) -> Result<(), Error> {
        let mut boot = self.inner.boot.lock().unwrap_or_else(PoisonError::into_inner);
        *boot.as_mut().ok_or_else(|| unavailable("the boot CPU has started, so it takes no other state"))? = state;
        Ok(())
    }

    /// Runs one vCPU on the calling thread until `stop` or a triple fault. Once for each.
    ///
    /// A board answers one CPU's shutdown with a reset of them all. So the others end too, as if stopped.
    pub fn run(&self, cpu: usize, board: &dyn Board) -> Result<End, Error> {
        let inner = &*self.inner;
        if inner.ran.get(cpu).is_none_or(|ran| ran.swap(true, Ordering::Relaxed)) {
            return Err(unavailable("there is no such vCPU, or it has run"));
        }
        let state = if cpu == 0 {
            inner.boot.lock().unwrap_or_else(PoisonError::into_inner).take().expect("taken once: `ran` says so")
        } else {
            CpuState { activity: Activity::WaitForSipi, ..CpuState::reset(false) }
        };
        // Also when it panics: whoever joins the others' threads first would wait for ever.
        let ends = Ends(self);
        let end = Vcpu::new(inner, cpu, board, state).run();
        if !matches!(end, End::Shutdown(_)) {
            std::mem::forget(ends);
        }
        Ok(end)
    }

    /// Whether a vCPU takes it. An I/O APIC sets an entry's Remote IRR only then (SDM 13.5.1 and the 82093AA's data sheet, 3.2.4): for a
    /// level-triggered interrupt that nobody took, no [`Board::eoi`] comes.
    pub fn interrupt(&self, message: Message) -> bool {
        irq::send_message(&self.inner.mail, message)
    }

    pub fn stop(&self) {
        self.inner.mail.iter().for_each(|m| m.bell.request(request::STOP));
    }

    /// A device wrote guest RAM. Before the guest can learn that it did.
    pub fn ram_written(&self, at: u64, len: u64) {
        // The interpreter needs no word of it: it compares an instruction's bytes each time.
        let Some(code) = self.inner.code() else { return };
        code.ram_written(at, len);
    }

    /// Keeps `owner`, which keeps the memory mapped, until [`Machine::unmap_host`].
    ///
    /// Translated code reads and writes it as it does RAM. Code in it is interpreted: `owner` may write there without a word.
    pub fn map_host(&self, owner: Arc<dyn HostMemory>, at: u64) -> Result<(), Error> {
        self.inner.memory.map(owner, at)
    }

    /// No vCPU reaches the range once this returns.
    pub fn unmap_host(&self, at: u64, len: u64) -> Result<(), Error> {
        // A vCPU in translated code may use it until then.
        let _owner = self.inner.memory.unmap(at, len)?;
        // No block was made from it.
        self.inner.grace.wait(None, &|cpu| self.inner.mail[cpu].bell.request(request::POKE));
        Ok(())
    }

    /// As of the vCPU's last halt or request, or its end. [`Counters::spent`] goes on to now: with what it did then, for a vCPU that still runs.
    pub fn counters(&self, cpu: usize) -> Counters {
        let mut counters = *self.inner.counters(cpu);
        counters.spent = counters.spent.until(Instant::now());
        counters
    }

    /// What the block cache counted.
    pub fn cache_counts(&self) -> String {
        self.inner.code().map(|c| c.translator.cache.counts()).unwrap_or_default()
    }

    /// With `EMU_X86_COUNT=1` in the environment, once the vCPU has ended: how its blocks ended and what was interpreted.
    pub fn profile(&self, cpu: usize) -> String {
        self.inner.profiles[cpu].lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.inner.alarm.stop();
        if let Some(thread) = self.alarm.take() {
            let _ = thread.join();
        }
    }
}

/// Counted always: each is one add on a slow path.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counters {
    pub tlb_misses: u64,
    pub walks: u64,
    /// Made, those in `copied` included.
    pub blocks: u64,
    /// From a living block of the same code at another address, and how often there was one that couldn't be copied.
    pub copied: u64,
    pub unfit: u64,
    /// How often it asked for a block at an instruction that none begins with. Each such place should be asked about once.
    pub refused: u64,
    pub lookups: u64,
    /// How often it went into translated code, from the loop or after a miss.
    pub entries: u64,
    pub interpreted: u64,
    pub polls_taken: u64,
    pub invalidated: u64,
    pub watched_writes: u64,
    /// Of these, stores to pages whose blocks there the cache had retired, before the vCPUs knew.
    pub after_retired: u64,
    /// Stores to a page that holds code, but not to a line that does.
    pub beside_code: u64,
    /// How often translated code was let make one itself. Then it did, unless its own block was gone meanwhile.
    pub let_through: u64,
    pub return_misses: u64,
    pub evictions: u64,
    /// Locked accesses over the end of a cache line or a page, for which every other vCPU stopped.
    pub split_locks: u64,
    /// How often a loop of `pause`s gave up the CPU.
    pub yields: u64,
    /// With `EMU_X86_CHECK`: the runs of blocks that were compared with the interpreter.
    pub checked: u64,
    /// Of these, the ones whose end wasn't compared, for a reason `check::Short` names.
    pub checked_in_part: u64,
    /// `checked_in_part` by reason: a repeated instruction stopped elsewhere, past what only the machine can do, another result from
    /// memory that others have too, past the last instruction followed.
    pub in_part: [u64; check::Short::COUNT],
    /// With `EMU_X86_CHECK` and several vCPUs: blocks that differed from the interpreter, which another vCPU's store explains. Their next
    /// runs had the memory to themselves, and agreed.
    pub rechecked: u64,
    /// Where its time went. With `EMU_X86_COUNT=1` also what is too frequent to read a clock for each time.
    pub spent: Spent,
}
