//! Guest EL0 run natively, one confined stub process for each guest address space
//! (`emu-arm64stub`, #6234, docs/design/arm64-translator.md "Native user code"). The guest's kernel
//! stays interpreted.
//!
//! Whatever a stopped thread says is the guest's own and hostile: it becomes EL0 registers of the
//! guest's and nothing else. A stop that isn't a fault of memory the stub lacks or an interrupt is
//! not decoded here: the interpreter runs the instruction, and takes the exception the
//! architecture has for it.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use emu_a64cpu::{CpuState, Exception, id, sctlr};
use emu_a64interp::Tlbi;
use emu_a64walk::stale::{Stale, concerns};
use emu_a64walk::tlb::COMPARED;
use emu_a64walk::{Access, Memory, Reach, Translation, Walked};
use emu_arm64stub::layout;
use emu_arm64stub::regs::{Regs, el0_pstate};
pub(super) use emu_arm64stub::stub::Wake;
use emu_arm64stub::stub::{self, Config, Error, Event, Ram, Stub};
use emu_hvf::GuestRam;
use emu_rammap::Windows;

use super::mirror::{self, Fault, Host, Mapping, Pages, Translated};
use super::native_options::{Options, default_spin};
use super::native_stints::{BOUNDS, bucket};

/// Address spaces that keep a stub, over all vCPUs, and the fewest one vCPU keeps. The least
/// lately run is ended for another.
const SPACES: usize = 256;
const FEWEST_SPACES: usize = 64;
/// Instructions the interpreter runs after a fault on memory no stub can have, before guest code
/// goes native again: whatever reached it likely reaches it again.
const BURST: u64 = 20_000;
/// How long a stub that is to be ended has to end.
const ENDED: Duration = Duration::from_secs(1);
/// How long a stub may take to answer an interrupt before it is ended.
const ANSWER: Duration = Duration::from_millis(500);

pub(super) const fn available() -> bool {
    true
}

/// The counter native code reads, which the guest's has to be.
pub(super) fn counter() -> u64 {
    stub::counter()
}

pub(super) fn counter_frequency() -> u64 {
    stub::counter_frequency()
}

pub(super) fn kick(pid: u32, tid: i32) {
    // The thread is gone when this fails, and its supervisor hears of that.
    let _ = stub::kick(pid, tid);
}

/// Guest RAM that stubs can map: the memory the emulator's own `GuestRam` is another mapping of.
pub(super) struct NativeRam(Ram);

impl NativeRam {
    pub(super) fn new(base: u64, len: u64) -> anyhow::Result<(NativeRam, GuestRam)> {
        let ram = Ram::new(len)?;
        let mem = GuestRam::map_shared(base, len, ram.fd(), 0)?;
        Ok((NativeRam(ram), mem))
    }
}

/// How [`Native::run`] ended.
pub(super) enum Ran {
    /// The interpreter runs the instruction at the PC, and this many more before the next one goes
    /// native.
    Interpret(u64),
    /// There is something for the board to look at: a device, a timer or a stop.
    Look,
}

/// Where the running stub's thread is, for whoever has to interrupt it.
pub(super) type Running = AtomicU64;

/// What others tell a vCPU that runs native code.
pub(super) struct Control<'a> {
    pub(super) running: &'a Running,
    /// The board has something the running thread must stop for: it is interrupted.
    pub(super) changed: &'a AtomicBool,
    /// Another vCPU broadcast invalidations: this one serves them, the thread running on.
    pub(super) shot: &'a AtomicBool,
    /// Ends the wait for the thread, for `shot`.
    pub(super) wake: &'a Wake,
}

/// What a vCPU does when it is asked to drop what the others invalidated, given its native code and its registers.
pub(super) type Serve<'a> = dyn FnMut(&mut Native, &CpuState) + 'a;

pub(super) fn packed(pid: u32, tid: i32) -> u64 {
    u64::from(pid) << 32 | u64::from(tid as u32)
}

pub(super) fn unpacked(word: u64) -> Option<(u32, i32)> {
    (word != 0).then_some(((word >> 32) as u32, word as u32 as i32))
}

#[derive(Default)]
struct Counts {
    entries: u64,
    calls: u64,
    faults: u64,
    guest_faults: u64,
    elsewhere: u64,
    /// Invalidations made under a running thread, and ones that stopped it.
    live: u64,
    stopped_for_invalidation: u64,
    /// Stints by how they ended (system call, fault, interrupt) and [`bucket`].
    stints: [[u64; BOUNDS.len() + 1]; 3],
    interrupts: u64,
    others: u64,
    stubs: u64,
    forked: u64,
    ended: u64,
    invalidations: u64,
    wholes: u64,
    /// In [`Native::run`], in mapping pages, in looking pages up again and in making stubs.
    ran: Duration,
    mapping: Duration,
    checking: Duration,
    spawning: Duration,
    checks: Checks,
    /// The mapping requests made for faults.
    faulting: Requests,
}

/// What invalidations cost, by what asked and by what was done.
#[derive(Default)]
struct Checks {
    /// Of everything, for this vCPU alone or broadcast, of one ASID, and by a user or kernel address.
    local_all: u64,
    all: u64,
    asid: u64,
    address: u64,
    kernel: u64,
    /// Times a stub was brought up to date before it ran, and times with all it has, pages of
    /// theirs looked up again, and what became of them.
    spaces: u64,
    wholes: u64,
    looked: u64,
    requests: Requests,
}

/// The mapping requests made of stubs when pages were looked up again.
#[derive(Default)]
struct Requests {
    mapped: u64,
    unmapped: u64,
    protected: u64,
    made: u64,
    took: Duration,
}

struct Space {
    /// The table's address in `TTBR0_EL1`, and the ASID.
    ttbr: u64,
    asid: u16,
    stub: Stub,
    pages: Pages,
    /// What the guest invalidated since the stub last ran, and whether all of its instruction
    /// cache: looked up again before it runs.
    stale: Stale,
    code: bool,
    used: u64,
    /// A mapping that should have gone is still there: the stub must not run again.
    dead: bool,
}

struct Stubbed<'a> {
    stub: &'a mut Stub,
    ram: &'a Ram,
    requests: Option<&'a mut Requests>,
}

impl Stubbed<'_> {
    /// Makes what was written to a page about to run what is fetched.
    fn coherent(&self, len: u64, mapping: Mapping) {
        if mapping.prot & mirror::EXEC != 0 {
            self.ram.sync_code(mapping.offset, len);
        }
    }
}

impl Host for Stubbed<'_> {
    fn map(&mut self, address: u64, len: u64, mapping: Mapping) -> bool {
        self.coherent(len, mapping);
        let began = Instant::now();
        let done = self.stub.map(address, len, u64::from(mapping.prot), mapping.offset).is_ok();
        if let Some(requests) = &mut self.requests {
            requests.made += 1;
            requests.mapped += len / mirror::PAGE;
            requests.took += began.elapsed();
        }
        done
    }

    fn protect(&mut self, address: u64, len: u64, mapping: Mapping) -> bool {
        self.coherent(len, mapping);
        let began = Instant::now();
        let done = self.stub.protect(address, len, u64::from(mapping.prot)).is_ok();
        if let Some(requests) = &mut self.requests {
            requests.made += 1;
            requests.protected += len / mirror::PAGE;
            requests.took += began.elapsed();
        }
        done
    }

    fn unmap(&mut self, address: u64, len: u64) -> bool {
        let began = Instant::now();
        let done = self.stub.unmap(address, len).is_ok();
        if let Some(requests) = &mut self.requests {
            requests.made += 1;
            requests.unmapped += len / mirror::PAGE;
            requests.took += began.elapsed();
        }
        done
    }
}

/// The registers, besides `TTBR0_EL1`, that a user address's translation comes from.
#[derive(Clone, Copy)]
struct Tables<'a> {
    mem: &'a GuestRam,
    translation: Translation,
    windows: Windows,
}

impl Memory for Tables<'_> {
    fn read(&mut self, address: u64) -> Option<u64> {
        self.mem.read_u64(address).ok()
    }
}

impl Tables<'_> {
    /// The tables of the address space whose table is at `ttbr`.
    fn of<'a>(mem: &'a GuestRam, cpu: &CpuState, ttbr: u64, windows: Windows) -> Tables<'a> {
        let s = &cpu.sys;
        let translation = Translation::new(id::PHYSICAL_BITS, s.tcr, ttbr, s.ttbr1, s.sctlr, false);
        Tables { mem, translation, windows }
    }

    /// What EL0 may do with the page at `va`, and where it is.
    fn translate(mut self, va: u64) -> Translated {
        // The kernel's half has nothing of EL0's.
        if va & (1 << 55) != 0 {
            return Translated::Nothing;
        }
        let translation = self.translation;
        let access = |reach| Access { reach, unprivileged: true };
        // A page guest code may write is walked for a write first: the walk refuses a clean one.
        let found = [Reach::Write, Reach::Read, Reach::Fetch].into_iter().find_map(|reach| {
            match emu_a64walk::walk(&mut self, &translation, va, access(reach)) {
                Walked::Mapped(page) => Some(page),
                _ => None,
            }
        });
        let Some(page) = found else { return Translated::Nothing };
        let mut prot = 0;
        for (reach, bit) in [(Reach::Read, mirror::READ), (Reach::Write, mirror::WRITE), (Reach::Fetch, mirror::EXEC)] {
            if emu_a64walk::allows(&translation, page, access(reach)) {
                prot |= bit;
            }
        }
        // The top byte is ignored by the CPU that runs native code too.
        let address = va & !(0xff << 56);
        let ram = emu_rammap::Ram { base: self.mem.base(), len: self.mem.len(), hole_start: u64::MAX, hole_end: u64::MAX };
        match emu_rammap::stub_page(ram, self.windows, address, emu_a64walk::physical(page, va)) {
            Some(offset) => Translated::Page(Mapping { offset, prot, shift: page.shift.min(63) as u8, global: page.global }),
            None => Translated::Elsewhere,
        }
    }
}

/// Guest user code's host side for one vCPU: the stubs and what they have. A stub is a TLB of the
/// guest's, so each vCPU has its own, made and run on its thread, which `ptrace` requires; the
/// threads of one guest process that run on two vCPUs run in two stubs over the same guest RAM.
pub(super) struct Native {
    ram: Arc<NativeRam>,
    mem: Arc<GuestRam>,
    config: Config,
    windows: Windows,
    spaces: Vec<Space>,
    /// The most of them.
    keep: usize,
    turn: u64,
    counts: Counts,
    /// The space whose thread runs now, in [`Native::stopped`]: invalidations that concern it are made while it runs.
    live: Option<usize>,
    /// A stub with no mappings that never runs guest code, for the others to be forked from (`EMU_ARM_NATIVE_SEED`).
    seed: Option<Stub>,
    seeding: bool,
    /// What stopping the running thread for an invalidation it could not have run on gave.
    halted: Option<Result<Event, Error>>,
}

impl Native {
    pub(super) fn new(ram: Arc<NativeRam>, mem: Arc<GuestRam>, options: Options, vcpus: usize) -> anyhow::Result<Native> {
        anyhow::ensure!(stub::page_size() == mirror::PAGE, "native user code needs a host with 4 KiB pages");
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let spin = options.spin.unwrap_or_else(|| default_spin(vcpus, cpus));
        let config = Config { vcpus: 1, base: layout::BASE_HIGH, spin, no_pac: true };
        let task_top = stub::task_top();
        anyhow::ensure!(layout::high_bottom(config.base) < task_top, "native user code needs a host with 48-bit addresses");
        let windows = Windows {
            low_top: layout::low_top(config.base),
            high_bottom: layout::high_bottom(config.base),
            high_top: task_top - layout::MAP_MAX,
        };
        let keep = (SPACES / vcpus.max(1)).max(FEWEST_SPACES);
        Ok(Native {
            ram,
            mem,
            config,
            windows,
            spaces: Vec::new(),
            keep,
            turn: 0,
            counts: Counts::default(),
            live: None,
            halted: None,
            seed: None,
            seeding: options.seed,
        })
    }

    /// Whether the CPU is where native code can take over.
    pub(super) fn takes(cpu: &CpuState) -> bool {
        cpu.pstate.el == 0 && !cpu.pstate.il && cpu.sys.sctlr & sctlr::M != 0 && (cpu.sys.cpacr >> 20) & 3 == 3
    }

    /// The stub of the address space the CPU is in.
    fn space(&mut self, cpu: &CpuState) -> Result<usize, Error> {
        let (ttbr, asid) = (cpu.sys.ttbr0 & 0x0000_ffff_ffff_fffe, cpu.translation().asid);
        self.turn += 1;
        let at = match self.spaces.iter().position(|s| s.ttbr == ttbr && s.asid == asid) {
            Some(at) => at,
            None => {
                self.sweep(cpu);
                if self.spaces.len() >= self.keep
                    && let Some((oldest, _)) = self.spaces.iter().enumerate().min_by_key(|(_, s)| s.used)
                {
                    self.spaces.swap_remove(oldest);
                }
                let start = Instant::now();
                let stub = self.new_stub()?;
                self.counts.spawning += start.elapsed();
                self.counts.stubs += 1;
                self.spaces.push(Space {
                    ttbr,
                    asid,
                    stub,
                    pages: Pages::default(),
                    stale: Stale::new(),
                    code: false,
                    used: 0,
                    dead: false,
                });
                self.spaces.len() - 1
            }
        };
        self.spaces[at].used = self.turn;
        Ok(at)
    }

    /// A stub for a new address space. The first of a vCPU's makes the seed, which has no mappings and never runs guest
    /// code: a stub is forked from it in the time of a small process's fork, not the emulator's.
    fn new_stub(&mut self) -> Result<Stub, Error> {
        if self.seeding {
            if self.seed.is_none() {
                self.seed = Some(Stub::spawn(&self.ram.0, self.config)?);
            }
            if let Some(seed) = &mut self.seed {
                #[cfg(test)]
                if tests::BREAK_SEED.load(Ordering::SeqCst) {
                    seed.kill(Duration::from_secs(1));
                }
                match seed.fork() {
                    Ok(stub) => {
                        self.counts.forked += 1;
                        return Ok(stub);
                    }
                    Err(e) => {
                        eprintln!("emu: native user code: no stub from the seed: {e}");
                        #[cfg(test)]
                        tests::FALLBACKS.fetch_add(1, Ordering::SeqCst);
                        self.seed = None;
                        self.seeding = false;
                    }
                }
            }
        }
        Stub::spawn(&self.ram.0, self.config)
    }

    /// Ends the stubs whose whole ASID was invalidated and that have nothing left when looked up:
    /// those of processes that exited or ran another program, which never run again to find that
    /// out. Done when a stub is made, which is seldom.
    fn sweep(&mut self, cpu: &CpuState) {
        let mut at = 0;
        while at < self.spaces.len() {
            let stale = &self.spaces[at].stale;
            let whole = stale.spans.iter().take(stale.len).any(|span| span.first == 0 && span.last == COMPARED);
            if whole && (!self.bring_up_to_date(at, cpu) || self.spaces[at].pages.is_empty()) {
                self.spaces.swap_remove(at);
            } else {
                at += 1;
            }
        }
    }

    /// Runs the guest's user code from the CPU's registers until something needs the interpreter or
    /// the board, and leaves the registers as the code left them. `due` says that the board has
    /// something to look at; `running` is where the thread to interrupt is told.
    pub(super) fn run(&mut self, cpu: &mut CpuState, ctl: &Control<'_>, due: impl Fn() -> Option<Duration>, serve: &mut Serve<'_>) -> Ran {
        let start = Instant::now();
        let ran = self.enter(cpu, ctl, due, serve);
        ctl.running.store(0, Ordering::SeqCst);
        self.counts.ran += start.elapsed();
        ran
    }

    fn enter(&mut self, cpu: &mut CpuState, ctl: &Control<'_>, due: impl Fn() -> Option<Duration>, serve: &mut Serve<'_>) -> Ran {
        let at = match self.space(cpu) {
            Ok(at) => at,
            Err(e) => {
                eprintln!("emu: native user code: no stub: {e}");
                return Ran::Interpret(BURST);
            }
        };
        if !self.bring_up_to_date(at, cpu) {
            self.spaces.swap_remove(at);
            return Ran::Interpret(0);
        }
        let mut regs = registers(cpu);
        self.counts.entries += 1;
        loop {
            let (pid, tid) = self.spaces[at].stub.thread(0);
            // Told before the look at `changed`, so that whoever changes it after sees the thread.
            ctl.running.store(packed(pid, tid), Ordering::SeqCst);
            if ctl.changed.load(Ordering::SeqCst) || due().is_some_and(|left| left.is_zero()) {
                store(cpu, &regs);
                return Ran::Look;
            }
            // The thread is stopped: what the others invalidated is looked up before it runs, as for any entry.
            if ctl.shot.swap(false, Ordering::SeqCst) {
                serve(self, cpu);
                if !self.bring_up_to_date(at, cpu) {
                    self.spaces.swap_remove(at);
                    store(cpu, &regs);
                    return Ran::Interpret(0);
                }
            }
            let began = Instant::now();
            self.spaces[at].stub.resume(0, &regs);
            let event = match self.stopped(at, cpu, ctl, &due, serve) {
                Ok(event) => event,
                Err(e) => return self.end(at, cpu, &e),
            };
            regs = event.regs;
            let took = began.elapsed();
            if self.spaces[at].dead {
                // A mapping that should have gone may be there: the guest's instruction is the interpreter's.
                self.spaces.swap_remove(at);
                store(cpu, &regs);
                return match event.signal {
                    libc::SIGUSR1 => Ran::Look,
                    libc::SIGSYS => {
                        cpu.pc = cpu.pc.wrapping_sub(4);
                        Ran::Interpret(0)
                    }
                    _ => Ran::Interpret(0),
                };
            }
            if let Some(kind) = match event.signal {
                libc::SIGSYS => Some(0),
                libc::SIGSEGV => Some(1),
                libc::SIGUSR1 => Some(2),
                _ => None,
            } {
                self.counts.stints[kind][bucket(took)] += 1;
            }
            if event.sve {
                // It ran an instruction it was told it doesn't have.
                store(cpu, &regs);
                cpu.take(Exception::undefined());
                return Ran::Look;
            }
            match event.signal {
                libc::SIGUSR1 => {
                    self.counts.interrupts += 1;
                    store(cpu, &regs);
                    return Ran::Look;
                }
                // The interpreter runs the `SVC`, which the PC is past.
                libc::SIGSYS => {
                    self.counts.calls += 1;
                    store(cpu, &regs);
                    cpu.pc = cpu.pc.wrapping_sub(4);
                    return Ran::Interpret(0);
                }
                libc::SIGSEGV => {
                    let started = Instant::now();
                    let tables = Tables::of(&self.mem, cpu, self.spaces[at].ttbr, self.windows);
                    let space = &mut self.spaces[at];
                    let mut host = Stubbed { stub: &mut space.stub, ram: &self.ram.0, requests: Some(&mut self.counts.faulting) };
                    let address = event.address & !(0xff << 56);
                    let fault = space.pages.fault(&mut host, address, &mut |va| tables.translate(va));
                    self.counts.mapping += started.elapsed();
                    if space.stub.ended() {
                        // A mapping request went unanswered. The guest did nothing: the interpreter goes on, and the
                        // address space gets a new stub.
                        self.counts.ended += 1;
                        if self.counts.ended <= 16 {
                            eprintln!("emu: native user code: ended a stub that did not answer");
                        }
                        self.spaces.swap_remove(at);
                        store(cpu, &regs);
                        return Ran::Interpret(BURST);
                    }
                    match fault {
                        Fault::Mapped => self.counts.faults += 1,
                        Fault::Guest => {
                            self.counts.guest_faults += 1;
                            store(cpu, &regs);
                            return Ran::Interpret(0);
                        }
                        Fault::Elsewhere => {
                            self.counts.elsewhere += 1;
                            store(cpu, &regs);
                            return Ran::Interpret(BURST);
                        }
                    }
                }
                _ => {
                    self.counts.others += 1;
                    store(cpu, &regs);
                    return Ran::Interpret(0);
                }
            }
        }
    }

    /// The next event of the stub at `at`, interrupting it when the board has something. Invalidations the others
    /// broadcast are served while it runs, and stop it only when they can't be made under it.
    fn stopped(
        &mut self,
        at: usize,
        cpu: &CpuState,
        ctl: &Control<'_>,
        due: &impl Fn() -> Option<Duration>,
        serve: &mut Serve<'_>,
    ) -> Result<Event, Error> {
        self.live = Some(at);
        let event = self.waited(at, cpu, ctl, due, serve);
        self.live = None;
        self.halted = None;
        event
    }

    fn waited(
        &mut self,
        at: usize,
        cpu: &CpuState,
        ctl: &Control<'_>,
        due: &impl Fn() -> Option<Duration>,
        serve: &mut Serve<'_>,
    ) -> Result<Event, Error> {
        /// How often a wait looks at what the board has.
        const LOOK: Duration = Duration::from_millis(100);
        loop {
            // A wake after this mark ends the wait: the look at `shot` is after it.
            let mark = ctl.wake.mark();
            if ctl.shot.swap(false, Ordering::SeqCst) {
                serve(self, cpu);
                if let Some(stopped) = self.halted.take() {
                    return stopped;
                }
            }
            // Device interrupts signal the thread themselves; a timer is waited out here.
            let limit = due().map_or(LOOK, |left| left.min(LOOK));
            match self.spaces[at].stub.wait_woken(0, limit, Some((ctl.wake, mark))) {
                // A wake is no reason to put off what the board asked for, or a timer that is due: a stream of them
                // must not keep the thread from being stopped for either.
                Err(Error::Timeout | Error::Woken) if ctl.changed.load(Ordering::SeqCst) || due().is_some_and(|left| left.is_zero()) => {
                    break;
                }
                Err(Error::Timeout | Error::Woken) => {}
                other => return other,
            }
        }
        let stub = &mut self.spaces[at].stub;
        stub.kick(0)?;
        stub.wait(0, ANSWER)
    }

    /// The running thread's space was told of invalidations, as this vCPU served them: up to date before the
    /// vCPU answers, so no mapping the guest dropped outlives its `DSB`. Ranges are looked up again under the
    /// running thread, whose next touch of a page that went faults as any does. What can't be (all of the space's
    /// pages, its code) or failed stops the thread first, which the wait returns.
    pub(super) fn settle(&mut self, cpu: &CpuState) {
        let Some(at) = self.live else { return };
        let space = &self.spaces[at];
        if space.stale.is_empty() && !space.code {
            return;
        }
        if !(space.stale.all || space.code || space.dead) && self.bring_up_to_date(at, cpu) {
            self.counts.live += 1;
            return;
        }
        self.spaces[at].dead = true;
        self.counts.stopped_for_invalidation += 1;
        self.halt(at);
    }

    /// Stops the running thread of the space at `at`, for the vCPU to answer with nothing of the space's that the guest
    /// dropped left in it: the stop is what the wait returns. A thread that is not stopped is ended here, so that no
    /// answer goes out while it might still use what it has.
    fn halt(&mut self, at: usize) {
        let stub = &mut self.spaces[at].stub;
        let stopped = if stub.ended() {
            // A request it left unanswered ended it, with the thread stopped first where that could be done.
            stub.salvaged(0).ok_or(Error::Ended)
        } else {
            stub.kick(0).map_err(Error::from).and_then(|()| stub.wait(0, ANSWER))
        };
        if stopped.is_err() && !stub.kill(ENDED) {
            eprintln!("emu: native user code: a stub that would not end");
        }
        self.halted = Some(stopped);
        self.live = None;
    }

    /// A stub that died or can't be used, and whose thread's registers are lost: the guest's kernel is told the code did
    /// something it couldn't, the nearest thing to the process it has lost, and the address space gets a new stub. The
    /// guest's own doing only sometimes; a stub that is ended for a request it left unanswered gives up its running
    /// thread's registers first ([`Stub::salvaged`]), and then the guest goes on from them.
    fn end(&mut self, at: usize, cpu: &mut CpuState, why: &Error) -> Ran {
        self.counts.ended += 1;
        if self.counts.ended <= 16 {
            eprintln!("emu: native user code: ended a stub at pc {:#x}: {why}", cpu.pc);
        }
        self.spaces.swap_remove(at);
        cpu.take(Exception::undefined());
        Ran::Look
    }

    /// This vCPU invalidated translations. `local` is the whole TLB of this CPU alone, which
    /// Linux uses when it starts its ASIDs over: every stub is ended, as each is known by an ASID.
    pub(super) fn invalidate(&mut self, what: Tlbi, broadcast: bool) {
        self.counts.invalidations += 1;
        let checks = &mut self.counts.checks;
        *match what {
            Tlbi::All if broadcast => &mut checks.all,
            Tlbi::All => &mut checks.local_all,
            Tlbi::Asid(_) => &mut checks.asid,
            Tlbi::Address { va, .. } | Tlbi::EveryAsid { va } if va & (1 << 55) != 0 => &mut checks.kernel,
            Tlbi::Address { .. } | Tlbi::EveryAsid { .. } => &mut checks.address,
        } += 1;
        if what == Tlbi::All {
            self.counts.wholes += 1;
            if !broadcast {
                self.spaces.clear();
                return;
            }
        }
        let mut new = Stale::new();
        new.push(what);
        self.note(&new);
    }

    /// Translations were invalidated, by this vCPU or another: each stub that has any of them
    /// looks them up again before it next runs. A stub that never does again costs nothing more.
    pub(super) fn note(&mut self, new: &Stale) {
        if new.is_empty() {
            return;
        }
        for space in &mut self.spaces {
            if new.all {
                space.stale.push(Tlbi::All);
                continue;
            }
            // Pages are only added after the stub was brought up to date, so what it holds now is
            // all that these ranges can be about.
            let global = space.pages.holds_global();
            for &span in new.spans.iter().take(new.len) {
                if concerns(span, space.asid, global) {
                    space.stale.add(span);
                }
            }
        }
    }

    /// Looks up again what the stub at `at` was told is stale. `false`: it must not run again.
    fn bring_up_to_date(&mut self, at: usize, cpu: &CpuState) -> bool {
        let space = &mut self.spaces[at];
        if space.dead {
            return false;
        }
        if space.stale.is_empty() && !space.code {
            return true;
        }
        let start = Instant::now();
        let stale = std::mem::take(&mut space.stale);
        let checks = &mut self.counts.checks;
        checks.spaces += 1;
        checks.wholes += u64::from(stale.all);
        let tables = Tables::of(&self.mem, cpu, space.ttbr, self.windows);
        let looked = &mut checks.looked;
        let mut translate = |va| {
            *looked += 1;
            tables.translate(va)
        };
        let mut host = Stubbed { stub: &mut space.stub, ram: &self.ram.0, requests: Some(&mut checks.requests) };
        let mut done = !std::mem::take(&mut space.code) || space.pages.forget_code(&mut host).is_ok();
        if stale.all {
            done = done && space.pages.invalidated(&mut host, &mut translate).is_ok();
        } else {
            for &span in stale.spans.iter().take(stale.len) {
                done = done && space.pages.invalidated_in(&mut host, span.first, span.last, &mut translate).is_ok();
            }
        }
        self.counts.checking += start.elapsed();
        done
    }

    /// The guest's `IC`: the code at a physical address, or all code, may have changed.
    pub(super) fn code_changed(&mut self, address: Option<u64>) {
        match address {
            Some(address) => {
                let offset = address.wrapping_sub(self.mem.base()) & !63;
                if offset < self.mem.len() {
                    self.ram.0.sync_code(offset, 64);
                }
            }
            None => self.spaces.iter_mut().for_each(|space| space.code = true),
        }
    }

    /// Ends every stub: the vCPU was turned off.
    pub(super) fn forget(&mut self) {
        self.spaces.clear();
    }

    pub(super) fn invalidation_line(&self, idx: usize) -> String {
        let c = &self.counts.checks;
        format!(
            "native invalidations: vcpu{idx}: {} of everything broadcast, {} local, {} of an ASID, {} by a user address, {} by a \
             kernel address; {} times a stub was brought up to date ({} whole), {} pages looked up; {} requests ({} pages \
             unmapped, {} protected) in {:.2} s",
            c.all,
            c.local_all,
            c.asid,
            c.address,
            c.kernel,
            c.spaces,
            c.wholes,
            c.looked,
            c.requests.made,
            c.requests.unmapped,
            c.requests.protected,
            c.requests.took.as_secs_f64(),
        )
    }

    pub(super) fn line(&self, idx: usize) -> String {
        let c = &self.counts;
        format!(
            "native user code: vcpu{idx}: {} entries, {} system calls, {} faults mapped, {} the guest's, {} elsewhere, {} interrupts, \
             {} other stops; {} stubs made ({} forked), {} alive, {} ended for failing; {} requests to map ({} pages) for faults in {:.2} s; {} invalidations ({} of everything, {} made under a running thread, {} stopped it); \
             {:.2} s in all, {:.2} s mapping, {:.2} s looking again, {:.2} s making stubs; stints under {:?} us and longer, \
             by system call / fault / interrupt: {}; making stubs (all vCPUs, s): {:.2} preparing, {:.2} in fork and exec, {:.2} until the stub answered, {:.2} tracing its threads",
            c.entries,
            c.calls,
            c.faults,
            c.guest_faults,
            c.elsewhere,
            c.interrupts,
            c.others,
            c.stubs,
            c.forked,
            self.spaces.len(),
            c.ended,
            c.faulting.made,
            c.faulting.mapped,
            c.faulting.took.as_secs_f64(),
            c.invalidations,
            c.wholes,
            c.live,
            c.stopped_for_invalidation,
            c.ran.as_secs_f64(),
            c.mapping.as_secs_f64(),
            c.checking.as_secs_f64(),
            c.spawning.as_secs_f64(),
            BOUNDS,
            c.stints.map(|row| row.map(|n| n.to_string()).join("/")).join(" | "),
            secs(&stub::SPAWN.made),
            secs(&stub::SPAWN.forked),
            secs(&stub::SPAWN.ran),
            secs(&stub::SPAWN.started),
        )
    }
}

fn secs(nanos: &AtomicU64) -> f64 {
    nanos.load(Ordering::Relaxed) as f64 / 1e9
}

fn registers(cpu: &CpuState) -> Regs {
    let mut regs = Regs {
        x: cpu.x,
        sp: cpu.sp_el0,
        pc: cpu.pc,
        pstate: u64::from(cpu.pstate.nzcv & 15) << 28,
        tpidr: cpu.sys.tpidr_el0,
        fpsr: cpu.fp.fpsr as u32,
        fpcr: cpu.fp.fpcr as u32,
        ..Regs::default()
    };
    for (to, v) in regs.v.iter_mut().zip(cpu.fp.v) {
        *to = [v as u64, (v >> 64) as u64];
    }
    regs
}

/// The registers of a stopped thread as the guest's at EL0. Every one is what guest code could have
/// put there itself.
fn store(cpu: &mut CpuState, regs: &Regs) {
    cpu.x = regs.x;
    cpu.sp_el0 = regs.sp;
    cpu.pc = regs.pc;
    cpu.pstate.nzcv = (el0_pstate(regs.pstate) >> 28) as u8 & 15;
    cpu.sys.tpidr_el0 = regs.tpidr;
    cpu.fp.fpsr = u64::from(regs.fpsr);
    cpu.fp.fpcr = u64::from(regs.fpcr);
    for (to, v) in cpu.fp.v.iter_mut().zip(regs.v) {
        *to = u128::from(v[0]) | u128::from(v[1]) << 64;
    }
    // An exception return and a signal both clear the host's monitor.
    cpu.monitor = None;
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    /// A test's way to make every seed die before the fork asked of it, and the forks that then fell back to `spawn`.
    pub(in crate::hv::soft_arm) static BREAK_SEED: AtomicBool = AtomicBool::new(false);
    pub(in crate::hv::soft_arm) static FALLBACKS: AtomicUsize = AtomicUsize::new(0);
}
