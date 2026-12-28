//! The real CPU, through `emu-kvm`.
//!
//! Cases go in batches: a slot of guest memory each, one VM entry for all, and the monitor
//! (`monitor.rs`) runs them one after another. A case with an instruction that would change what the
//! next one starts from ([`crate::forms::runs_alone`]) gets an entry of its own, with every register of the vCPU
//! set before it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;
use emu_kvm::{CounterFile, Counters, CpuidLeaf, Error, Exit, Kicks, Registers, Result, Running, Vm};
use emu_x86cpu::{CpuModel, Fpu, rflags};
use emu_x86dec::Mode;
use vmm_sys_util::signal::{SIGRTMIN, block_signal, unblock_signal};

use crate::case::{Case, NAMES, msrs};
use crate::engine::Engine;
use crate::forms::{cpu_model, runs_alone};
use crate::layout::{self, HIGH, MONITOR, Ram};
use crate::monitor::{CURRENT, DONE, DONE_PORT, LEFT, Share};
use crate::outcome::{End, Outcome, Slot, System, port_value, visible};

/// Cases for each VM entry.
const SLOTS: u64 = 64;
/// How long a case may run. Nothing a case does takes a hundredth of this, but for one that never ends. The host may
/// not have run the vCPU at all in that time: a campaign asks again before it believes a hang.
const LIMIT: Duration = Duration::from_millis(100);
/// The same for a batch. One that only waited for the host's CPU loses nothing: its cases run again alone.
const BATCH_LIMIT: Duration = Duration::from_millis(50);

struct Memory(Arc<GuestRam>);

impl Ram for Memory {
    fn read(&self, at: u64, into: &mut [u8]) {
        self.0.read(at, into).unwrap_or_else(|e| panic!("the image is inside guest memory: {e:?}"));
    }

    fn write(&mut self, at: u64, from: &[u8]) {
        self.0.write(at, from).unwrap_or_else(|e| panic!("the image is inside guest memory: {e:?}"));
    }
}

/// How long an entry may take in all. One that takes longer ends the run, which would wait for it for the rest of the job.
const PATIENCE: Duration = Duration::from_secs(10);

/// The cases of the entry under way.
#[derive(Default)]
struct Numbered {
    /// The seed and the form's number in the plan.
    place: String,
    /// Of the cases that a campaign is about to run, and then of those in the slots.
    given: Vec<u64>,
    numbers: Vec<Option<u64>>,
}

/// Interrupts a vCPU that runs too long, and ends the process, with the case's number and the thread's state, when it stays in.
struct Watch {
    kicks: Kicks,
    /// When the entry under way began, in ms since `since`, plus 1; 0 when there is none.
    began: AtomicU64,
    /// How long it may take, in ms.
    limit: AtomicU64,
    since: Instant,
    over: AtomicBool,
    /// [`PATIENCE`] in ms.
    patience: AtomicU64,
    running: Mutex<Numbered>,
    /// The vCPU's thread, in `/proc`.
    thread: PathBuf,
    ram: Arc<GuestRam>,
}

impl Watch {
    /// The vCPU borrows it for as long as it lives, so it is never freed: a few bytes for each VM, of which a run has
    /// one a thread.
    fn start(ram: Arc<GuestRam>) -> Result<(&'static Watch, JoinHandle<()>)> {
        let kicks = Kicks::new(1).map_err(|err| Error::Kvm { call: "installing the kick signal", err })?;
        let watch: &'static Watch = Box::leak(Box::new(Watch {
            kicks,
            began: AtomicU64::new(0),
            limit: AtomicU64::new(0),
            since: Instant::now(),
            over: AtomicBool::new(false),
            patience: AtomicU64::new(PATIENCE.as_millis() as u64),
            running: Mutex::default(),
            thread: Path::new("/proc").join(std::fs::read_link("/proc/thread-self").unwrap_or_default()),
            ram,
        }));
        ALL.lock().unwrap_or_else(PoisonError::into_inner).push(watch);
        let thread = std::thread::spawn(move || {
            while !watch.over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
                if watch.late() {
                    watch.kicks.kick_running();
                }
                if watch.stays_in() {
                    // Not through `eprintln!`, which a test would keep to itself. There is nobody to tell if this fails.
                    let _ = std::io::stderr().write_all(report().as_bytes());
                    std::process::exit(2);
                }
            }
        });
        Ok((watch, thread))
    }

    fn now(&self) -> u64 {
        self.since.elapsed().as_millis() as u64 + 1
    }

    /// How long the entry under way takes already, in ms.
    fn taken(&self) -> u64 {
        let began = self.began.load(Ordering::Relaxed);
        if began == 0 { 0 } else { self.now().saturating_sub(began) }
    }

    fn late(&self) -> bool {
        self.taken() > self.limit.load(Ordering::Relaxed)
    }

    fn stays_in(&self) -> bool {
        self.taken() > self.patience.load(Ordering::Relaxed)
    }

    /// Which case the vCPU runs, by its number alone, and for how long already.
    fn entry(&self) -> String {
        let slot = Memory(self.ram.clone()).word(CURRENT - HIGH).wrapping_sub(HIGH + layout::slot(0)) / layout::SLOT;
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let number = running.numbers.get(slot as usize).copied().flatten();
        let case = number.map_or("a case without a number".into(), |n| format!("{}, case {n}", running.place));
        format!("{case}, for {} ms", self.taken())
    }

    /// What the kernel says of the vCPU's thread.
    fn thread(&self) -> Thread {
        let read = |name: &str| std::fs::read_to_string(self.thread.join(name)).unwrap_or_default();
        let told = |l: &&str| ["State:", "SigPnd:", "ShdPnd:", "SigBlk:"].iter().any(|name| l.starts_with(name));
        let signals = read("status").lines().filter(told).map(|l| l.replace('\t', " ")).collect::<Vec<_>>().join(", ");
        // After the name, which may have spaces, comes the third field. The 14th is the time outside the kernel, where a guest's
        // counts, the 15th that in it, and the 39th the CPU (proc_pid_stat(5)).
        let stat = read("stat");
        let fields: Vec<&str> = stat.rsplit(')').next().unwrap_or_default().split_whitespace().collect();
        let field = |n: usize| fields.get(n - 3).and_then(|f| f.parse().ok()).unwrap_or(0);
        let cpu = field(39);
        let interrupts = rescheduled(&std::fs::read_to_string("/proc/interrupts").unwrap_or_default(), cpu as usize).unwrap_or(0);
        Thread { signals, cpu, ticks: [field(14), field(15)], interrupts }
    }
}

struct Thread {
    signals: String,
    cpu: u64,
    /// The CPU time it has had outside the kernel and in it.
    ticks: [u64; 2],
    /// The rescheduling interrupts of its CPU.
    interrupts: u64,
}

/// Every vCPU's of this process: one that stays in may keep another's thread from its CPU, which is late then too.
static ALL: Mutex<Vec<&Watch>> = Mutex::new(Vec::new());

/// What each vCPU of this process does that is in an entry, and what becomes of its thread in a second of interrupting it.
fn report() -> String {
    let all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
    let running: Vec<_> = all.iter().filter(|w| w.taken() != 0).map(|w| (w, w.entry(), w.thread())).collect();
    for _ in 0..50 {
        running.iter().for_each(|(watch, ..)| _ = watch.kicks.kick_running());
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut text = format!("x86-diff: a vCPU on {} isn't back in time. In the guest:\n", host_cpu());
    for (watch, entry, before) in running {
        let Thread { cpu, ticks, interrupts, signals } = watch.thread();
        text += &format!("{entry}\n  {}\n  a second later {signals}\n", before.signals);
        text += &format!("  {} ticks outside the kernel and {} in it, ", ticks[0] - before.ticks[0], ticks[1] - before.ticks[1]);
        text += &format!("CPU {} and {cpu}, rescheduling interrupts {} and {interrupts}\n", before.cpu, before.interrupts);
    }
    text
}

/// How many rescheduling interrupts `cpu` has had, from `/proc/interrupts`.
fn rescheduled(interrupts: &str, cpu: usize) -> Option<u64> {
    let mut lines = interrupts.lines();
    let column = lines.next()?.split_whitespace().position(|name| name == format!("CPU{cpu}"))?;
    lines.find_map(|l| l.trim_start().strip_prefix("RES:"))?.split_whitespace().nth(column)?.parse().ok()
}

pub struct Kvm {
    vcpu: Running<'static>,
    ram: Memory,
    slots: Vec<Slot>,
    /// The vCPU about to run the monitor.
    ready: Registers,
    counters: Option<CounterFile>,
    /// What KVM emulates of the monitor itself, on some hosts.
    own: Share,
    /// Why the vCPU can't be used any more.
    broken: Option<String>,
    watch: &'static Watch,
    watcher: Option<JoinHandle<()>>,
    /// Dropped last: the vCPU uses its memory.
    _vm: Vm,
    pub physical_bits: u8,
    /// Batches whose cases ran again one by one, because the batch didn't come back or KVM emulated an instruction of one.
    pub batches_repeated: u64,
}

impl Drop for Kvm {
    fn drop(&mut self) {
        self.watch.over.store(true, Ordering::Relaxed);
        if let Some(thread) = self.watcher.take() {
            let _ = thread.join();
        }
    }
}

/// How an entry ended.
enum Left {
    Done,
    Halt,
    Shutdown,
    Hang,
    Other(String),
}

/// The CPU model's answers as KVM takes them, so that `cpuid` says the same on every engine.
fn cpuid(model: &CpuModel) -> Vec<CpuidLeaf> {
    let mut all: Vec<(u32, u32, bool)> = model.leaves.iter().map(|l| (l.leaf, l.subleaf.unwrap_or(0), l.subleaf.is_some())).collect();
    all.extend([(0xb, 0, true), (0xb, 1, true), (0x15, 0, false), (0x16, 0, false), (0x8000_0007, 0, false), (0x8000_0008, 0, false)]);
    all.sort_unstable();
    let leaf = |(leaf, subleaf, indexed)| {
        let [eax, ebx, ecx, edx] = model.cpuid(leaf, subleaf, 0, 1);
        CpuidLeaf { leaf, subleaf, indexed, eax, ebx, ecx, edx }
    };
    all.into_iter().map(leaf).collect()
}

fn to_kvm(s: emu_x86cpu::Segment) -> emu_kvm::Segment {
    emu_kvm::Segment { selector: s.selector, base: s.base, limit: s.limit, attrs: s.attrs }
}

fn from_kvm(s: emu_kvm::Segment) -> emu_x86cpu::Segment {
    emu_x86cpu::Segment { selector: s.selector, base: s.base, limit: s.limit, attrs: s.attrs }
}

/// The monitor's own state: 64-bit ring 0 at its first instruction, in slot 0's address space.
fn ready() -> Registers {
    let s = Case::new(Mode::Bits64, true).state(layout::slot(0));
    let table = |t: emu_x86cpu::Table| emu_kvm::Table { base: t.base, limit: t.limit };
    let m = msrs();
    Registers {
        gpr: [0; 16],
        rip: MONITOR,
        rflags: rflags::ONE,
        seg: s.seg.map(to_kvm),
        ldt: to_kvm(s.ldt),
        tr: to_kvm(s.tr),
        gdt: table(s.gdt),
        idt: table(s.idt),
        cr0: s.cr0,
        cr2: 0,
        cr3: s.cr3,
        cr4: s.cr4,
        cr8: 0,
        efer: m.efer,
        dr: [0, 0, 0, 0, s.dr[6], s.dr[7]],
        fpu: s.fpu.0,
        msrs: [m.star, m.lstar, m.cstar, m.sfmask, m.kernel_gs_base, m.sysenter_cs, m.sysenter_esp, m.sysenter_eip, m.pat],
    }
}

impl Kvm {
    pub fn new() -> Result<Kvm> {
        let kvm = emu_kvm::open()?;
        let physical_bits = emu_kvm::guest_phys_bits(&kvm.supported_cpuid()?);
        let vm = kvm.create_vm(0)?;
        let ram = Arc::new(GuestRam::new(0, layout::ram_len(SLOTS)).map_err(|_| Error::Invalid("no memory for the guest"))?);
        vm.map_ram(&ram)?;
        let mut ram = Memory(ram);
        layout::build(&mut ram, SLOTS);
        let mut vcpu = vm.create_vcpu(0)?;
        vcpu.set_exact_cpuid(&cpuid(&cpu_model(physical_bits)))?;
        // Memory types and fast strings as firmware leaves them.
        vcpu.set_firmware_state()?;
        let ready = ready();
        vcpu.set_registers(&ready)?;
        let counters = vcpu.counters()?;
        let (watch, watcher) = Watch::start(ram.0.clone())?;
        let vcpu = watch.kicks.register(0, vcpu);
        let slots = (0..SLOTS).map(Slot::new).collect();
        let watcher = Some(watcher);
        let (own, broken) = (Share::default(), None);
        let mut kvm = Kvm { vcpu, ram, slots, ready, counters, own, broken, watch, watcher, _vm: vm, physical_bits, batches_repeated: 0 };
        kvm.own = Share::measured(kvm.nops(1)?, kvm.nops(SLOTS)?, SLOTS);
        Ok(kvm)
    }

    /// How many instructions KVM emulates in an entry of `cases` that do nothing. The least of a few: the first entry is also the
    /// one that finds nothing mapped yet.
    fn nops(&mut self, cases: u64) -> Result<u64> {
        let nop = Case { code: vec![0x90], ..Case::new(Mode::Bits64, false) };
        let mut least = None;
        for _ in 0..3 {
            self.recover()?;
            self.load(&vec![&nop; cases as usize]);
            let before = self.count()?;
            if matches!(self.enter(LIMIT, &mut Vec::new()), Left::Done) {
                let n = before.zip(self.count()?).map_or(0, |(a, b)| b.emulated - a.emulated);
                least = Some(least.map_or(n, |least: u64| least.min(n)));
            }
        }
        self.recover()?;
        Ok(least.unwrap_or(0))
    }

    /// Whether the kernel says how many instructions KVM emulated. Without that none is marked.
    pub fn counts(&self) -> bool {
        self.counters.is_some()
    }

    fn count(&self) -> Result<Option<Counters>> {
        self.counters.as_ref().map(CounterFile::read).transpose()
    }

    /// How long the vCPU may take to come out, for a test of what happens then.
    pub fn set_patience(&mut self, patience: Duration) {
        self.watch.patience.store(patience.as_millis() as u64, Ordering::Relaxed);
    }

    fn running(&self) -> MutexGuard<'static, Numbered> {
        self.watch.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next entry runs these of the cases that `run` was given.
    fn number(&self, cases: &[usize]) {
        let mut running = self.running();
        running.numbers = cases.iter().map(|&n| running.given.get(n).copied()).collect();
    }

    /// Runs the vCPU until the monitor is done or the guest left in another way.
    fn enter(&mut self, limit: Duration, ports: &mut Vec<(u16, Vec<u8>)>) -> Left {
        self.watch.limit.store(limit.as_millis() as u64, Ordering::Relaxed);
        self.watch.began.store(self.watch.now(), Ordering::Relaxed);
        // The interpreter runs on this thread too, and `emu-x86run` blocks a kick's signal there, for its own code's sake: the
        // handler doesn't ask for a signal stack. So it is let in only here. Neither call fails for a signal there is.
        let _ = unblock_signal(SIGRTMIN());
        let left = loop {
            match self.vcpu.run() {
                Ok(Exit::IoOut { port: DONE_PORT, data, .. }) if data == DONE.to_le_bytes() => break Left::Done,
                Ok(Exit::IoOut { port, size, data }) => ports.extend(data.chunks_exact(size).map(|d| (port, d.to_vec()))),
                Ok(Exit::IoIn { port, size, data }) => data.chunks_exact_mut(size).for_each(|d| port_value(port, d)),
                Ok(Exit::Interrupted) if self.watch.late() => break Left::Hang,
                Ok(Exit::Interrupted) => {}
                Ok(Exit::Hlt) => break Left::Halt,
                Ok(Exit::TripleFault) => break Left::Shutdown,
                Ok(other) => break Left::Other(format!("{other:?}")),
                Err(e) => break Left::Other(e.to_string()),
            }
        };
        self.watch.began.store(0, Ordering::Relaxed);
        let _ = block_signal(SIGRTMIN());
        left
    }

    /// Puts the vCPU back at the start of the monitor.
    fn recover(&mut self) -> Result<()> {
        // What it was in the middle of may end in one more exit, a shutdown's say, before there is nothing left. None of it
        // matters: every register is set next.
        let _ = (0..4).any(|_| self.vcpu.complete().is_ok());
        self.vcpu.set_registers(&self.ready)
    }

    /// Writes the whole image again.
    fn rebuild(&mut self) {
        self.ram.write(0, &vec![0; layout::ram_len(SLOTS) as usize]);
        layout::build(&mut self.ram, SLOTS);
        self.slots = (0..SLOTS).map(Slot::new).collect();
    }

    /// Which slots the next entry runs: `count` from the first.
    fn aim(&mut self, count: u64) {
        self.ram.set_word(CURRENT - HIGH, HIGH + layout::slot(0));
        self.ram.set_word(LEFT - HIGH, count);
    }

    /// Puts `cases` in the first slots, which the next entry runs.
    fn load(&mut self, cases: &[&Case]) {
        for (slot, case) in self.slots.iter_mut().zip(cases) {
            slot.fill(&mut self.ram, case);
            slot.load(&mut self.ram, case);
        }
        self.aim(cases.len() as u64);
    }

    fn batch(&mut self, cases: &[&Case]) -> Vec<Outcome> {
        self.try_batch(cases).unwrap_or_else(|e| cases.iter().map(|_| self.lost(&e)).collect())
    }

    /// The answer when the vCPU itself failed: there will be no other.
    fn lost(&mut self, e: &Error) -> Outcome {
        self.broken = Some(e.to_string());
        Outcome::only(End::Unsupported(e.to_string()))
    }

    fn try_batch(&mut self, cases: &[&Case]) -> Result<Vec<Outcome>> {
        self.load(cases);
        let mut ports = Vec::new();
        let before = self.count()?;
        if matches!(self.enter(BATCH_LIMIT, &mut ports), Left::Done) && ports.is_empty() {
            let emulated = before.zip(self.count()?).map_or(0, |(a, b)| b.emulated - a.emulated);
            if emulated <= self.own.of(cases.len() as u64) {
                let done = |(slot, case): (&Slot, &&Case)| Outcome { writes: slot.writes(&self.ram, case), ..slot.record(&self.ram) };
                return Ok(self.slots.iter().zip(cases).map(done).collect());
            }
            // KVM ran an instruction of some case in software: alone each says whether it was its.
        }
        // Or one of them did what this module thinks it can't. Alone each has its answer.
        self.batches_repeated += 1;
        self.recover()?;
        let numbers = std::mem::take(&mut self.running().numbers);
        let alone = |(n, case): (usize, &&Case)| {
            self.running().numbers = numbers.get(n).copied().into_iter().collect();
            Ok(self.try_alone(case)?.0)
        };
        cases.iter().enumerate().map(alone).collect()
    }

    /// Runs `case` in an entry of its own, and says how often the vCPU left the guest for it and how many
    /// instructions of it KVM emulated, where the kernel counts them.
    pub fn alone(&mut self, case: &Case) -> (Outcome, Option<Counters>) {
        self.try_alone(case).unwrap_or_else(|e| (self.lost(&e), None))
    }

    fn try_alone(&mut self, case: &Case) -> Result<(Outcome, Option<Counters>)> {
        let (mut outcome, counters) = self.settled(case)?;
        let Some(emulated) = counters.map(|c| c.emulated).filter(|&n| n > 0) else { return Ok((outcome, counters)) };
        // KVM looks at an instruction the CPU found invalid, and gives the guest its fault: that is the CPU's answer still,
        // unless what came before was emulated too.
        let before = usize::try_from(outcome.rip.wrapping_sub(case.at)).ok().and_then(|n| case.code.get(..n));
        let looked = match before {
            Some(code) if outcome.is_undefined() && emulated == 1 => {
                code.is_empty() || self.settled(&Case { code: code.to_vec(), ..case.clone() })?.1.is_some_and(|c| c.emulated == 0)
            }
            _ => false,
        };
        outcome.emulated = !looked;
        Ok((outcome, counters))
    }

    /// One case in an entry of its own, and again if KVM emulated anything. On EPYCs an entry now and then counts one that
    /// isn't the case's: what KVM does for an instruction of the case, it does each time.
    fn settled(&mut self, case: &Case) -> Result<(Outcome, Option<Counters>)> {
        let once = self.entry(case)?;
        if once.1.as_ref().is_some_and(|c| c.emulated > 0) { self.entry(case) } else { Ok(once) }
    }

    /// One case in an entry of its own, and what KVM counted for it.
    fn entry(&mut self, case: &Case) -> Result<(Outcome, Option<Counters>)> {
        self.recover()?;
        self.load(&[case]);
        let before = self.count()?;
        let mut ports = Vec::new();
        let left = self.enter(LIMIT, &mut ports);
        let after = self.count()?;
        // The monitor's exit isn't the case's, nor is what KVM emulated of it. After a case that ended the entry it didn't run.
        let own = if matches!(left, Left::Done) { Counters { exits: 1, emulated: self.own.of(1) } } else { Counters::default() };
        let counters = before.zip(after).map(|(a, b)| Counters {
            exits: (b.exits - a.exits).saturating_sub(own.exits),
            emulated: (b.emulated - a.emulated).saturating_sub(own.emulated),
        });
        let mut outcome = match left {
            Left::Done => {
                // The monitor has changed them since.
                let now = *self.system()?;
                let (cr0, cr4) = self.slots[0].controls(&self.ram, (now.cr0, now.cr4));
                Outcome { system: Some(Box::new(System { cr0, cr4, ..now })), ..self.slots[0].record(&self.ram) }
            }
            Left::Halt => self.halted()?,
            Left::Shutdown => Outcome::only(End::Shutdown),
            Left::Hang => Outcome::only(End::Hang),
            Left::Other(why) => Outcome::only(End::Unsupported(why)),
        };
        if !matches!(outcome.end, End::Shutdown | End::Hang | End::Unsupported(_)) {
            outcome.writes = self.slots[0].writes(&self.ram, case);
            outcome.ports = ports;
        }
        self.recover()?;
        if outcome.left_its_slot(self.slots[0].at) {
            self.rebuild();
        }
        Ok((outcome, counters))
    }

    fn system(&self) -> Result<Box<System>> {
        let r = self.vcpu.all_registers()?;
        let table = |t: emu_kvm::Table| emu_x86cpu::Table { base: t.base, limit: t.limit };
        Ok(Box::new(System {
            cr0: r.cr0,
            cr3: r.cr3,
            cr4: r.cr4,
            efer: r.efer,
            gdt: table(r.gdt),
            idt: table(r.idt),
            ldt: from_kvm(r.ldt),
            tr: from_kvm(r.tr),
            dr: r.dr,
            msrs: r.msrs,
            cr8: r.cr8,
            // `Registers` has them as es, cs, ss, ds, fs and gs.
            data: [3, 0, 4, 5].map(|n| visible(from_kvm(r.seg[n]))),
        }))
    }

    /// The state after `hlt`, which the monitor never saw.
    fn halted(&self) -> Result<Outcome> {
        let r = self.vcpu.all_registers()?;
        Ok(Outcome {
            gpr: r.gpr,
            rip: r.rip,
            rflags: r.rflags & rflags::DEFINED,
            selectors: r.seg.map(|s| s.selector),
            fs_base: r.seg[4].base,
            gs_base: r.seg[5].base,
            fpu: Fpu(r.fpu),
            system: Some(self.system()?),
            ..Outcome::only(End::Halt)
        })
    }

    /// The registers, for a message.
    pub fn describe(&self) -> String {
        match self.vcpu.all_registers() {
            Ok(r) => {
                let gpr: Vec<String> = NAMES.iter().zip(r.gpr).map(|(n, v)| format!("{n}={v:x}")).collect();
                format!("rip={:x} cs={:x} cr2={:x} {}", r.rip, r.seg[1].selector, r.cr2, gpr.join(" "))
            }
            Err(e) => e.to_string(),
        }
    }
}

/// The host CPU, as `/proc/cpuinfo` names it.
pub fn host_cpu() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let name = info.lines().find_map(|l| l.strip_prefix("model name")).and_then(|l| l.split_once(':'));
        name.map_or_else(|| "unknown".into(), |(_, n)| n.trim().into())
    })
}

/// Whether the host CPU is AMD's.
pub fn is_amd() -> bool {
    host_cpu().contains("AMD")
}

impl Engine for Kvm {
    fn name(&self) -> String {
        format!("KVM on {}", host_cpu())
    }

    fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
        let mut out = vec![None; cases.len()];
        let (alone, together): (Vec<usize>, Vec<usize>) = (0..cases.len()).partition(|&n| cases[n].instructions().iter().any(runs_alone));
        for part in together.chunks(SLOTS as usize) {
            let batch: Vec<&Case> = part.iter().map(|&n| &cases[n]).collect();
            self.number(part);
            for (&n, outcome) in part.iter().zip(self.batch(&batch)) {
                out[n] = Some(outcome);
            }
        }
        for n in alone {
            self.number(&[n]);
            out[n] = Some(self.alone(&cases[n]).0);
        }
        out.into_iter().map(|o| o.unwrap_or_else(|| Outcome::only(End::Unsupported("not run".into())))).collect()
    }

    fn broken(&self) -> Option<String> {
        self.broken.clone()
    }

    fn begins(&mut self, place: &str, numbers: &[u64]) {
        let mut running = self.running();
        (running.place, running.given) = (place.into(), numbers.into());
    }
}
