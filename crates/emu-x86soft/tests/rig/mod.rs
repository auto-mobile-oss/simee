//! A machine for small guests written here: 4 MiB of RAM or more, long mode with its tables made, and ports to say things through.
//! With several vCPUs all of them run the same code ([`Guest::with`], [`bring_up`]).
#![allow(dead_code)]

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use emu_hvf::GuestRam;
use emu_x86cpu::{CpuModel, CpuState, Segment, Table, cr0, cr4, efer, seg};
use iced_x86::code_asm::*;
use simee_emu_x86soft::{Board, Clock, Config, Counters, End, Engine, Machine, Message, host_model};

/// Where a guest's code starts, which is also its address; the stack goes down from there.
pub const CODE: u64 = 0x10_0000;
/// The stack that interrupts from user mode start on.
pub const KERNEL_STACK: u64 = 0xf_0000;
pub const GDT: u64 = 0x500;
pub const TSS: u64 = 0x600;
pub const IDT: u64 = 0x1000;
/// The top page table. Four more follow it: the 512 GiB one, one of 2 MiB pages, and the page table of the first 2 MiB.
pub const ROOT: u64 = 0x2000;
pub const LARGE: u64 = ROOT + 0x2000;
pub const TABLE: u64 = ROOT + 0x3000;
/// 3 GiB to 4 GiB, where the devices are.
pub const DEVICES: u64 = ROOT + 0x4000;
pub const RAM: u64 = 4 << 20;

pub const KCODE: u16 = 8;
pub const KDATA: u16 = 0x10;
/// What SYSRET makes of a STAR that has 18H: 32-bit code there, then data, then 64-bit code.
pub const UDATA: u16 = 0x23;
pub const UCODE: u16 = 0x2b;
const TASK: u16 = 0x30;
/// 32-bit code at CPL 0, for the way up from a startup IPI.
const KCODE_32: u16 = 0x38;

/// Where [`Guest::with`] has the code that a startup IPI is to start: at this page of the first MiB.
pub const START_PAGE: u8 = 8;
const START: u64 = (START_PAGE as u64) << 12;
/// What it loads its descriptor tables from.
const POINTERS: u64 = 0x7000;
/// Stacks of the vCPUs after the first: this less 4 KiB for each number.
const STACKS: u64 = 0xe_0000;
/// How many vCPUs are up, for [`bring_up`].
const UP: u64 = 0x7100;
/// A page or more that nothing here uses, for what vCPUs share.
pub const SHARED: u64 = 0x1c_0000;
pub const APIC: u64 = 0xfee0_0000;

/// Four bytes written there are a value for the test.
pub const SAY: u32 = 0x3f8;
/// Any write stops the machine.
pub const EXIT: u32 = 0xf4;
/// A read sends the message the test left in [`Ports::answer`].
pub const ASK: u32 = 0x60;
/// Reading a byte here gives [`Ports::told`].
pub const TOLD: u32 = 0x61;
/// Four bytes written there are the number of one of [`Ports::writes`], which a device then makes.
pub const DEVICE: u32 = 0x70;

pub struct Hosts;

impl Clock for Hosts {
    fn now(&self) -> Option<u64> {
        None
    }
}

/// What a device writes, and where.
pub type Write = (u64, Vec<u8>);

/// The devices.
#[derive(Default)]
pub struct Ports {
    pub said: Mutex<Vec<u32>>,
    pub eois: Mutex<Vec<u8>>,
    pub answer: Mutex<Option<Message>>,
    pub mmio: Mutex<Vec<(u64, Vec<u8>)>>,
    /// How many reads came to a device.
    pub reads: AtomicU64,
    /// What the machine said of each message: whether somebody took it.
    pub taken: Mutex<Vec<bool>>,
    /// What the test has to say to the guest. Not in memory: a run that is checked must find that as it was.
    pub told: AtomicU8,
    /// What a device writes, and the memory it does that to.
    pub writes: OnceLock<(Arc<GuestRam>, Vec<Write>)>,
    /// What the test does itself at every other port: the port and the value.
    pub hook: OnceLock<Hook>,
    machine: OnceLock<Weak<Machine>>,
    asked: AtomicU64,
}

pub type Hook = Box<dyn Fn(u32, u32) + Send + Sync>;

impl Ports {
    pub fn machine(&self) -> Arc<Machine> {
        self.machine.get().and_then(Weak::upgrade).expect("the machine is there while it runs")
    }
}

impl Board for Ports {
    fn mmio_read(&self, _: usize, at: u64, into: &mut [u8]) {
        into.copy_from_slice(&at.to_le_bytes()[..into.len()]);
        self.reads.fetch_add(1, Ordering::SeqCst);
    }
    fn mmio_write(&self, _: usize, at: u64, from: &[u8]) {
        self.mmio.lock().expect("no panic").push((at, from.to_vec()));
    }
    fn port_read(&self, _: usize, port: u16, into: &mut [u8]) {
        into.fill(0);
        if u32::from(port) == TOLD {
            into[0] = self.told.load(Ordering::SeqCst);
        }
        if u32::from(port) == ASK {
            into[0] = self.asked.fetch_add(1, Ordering::Relaxed) as u8;
            if let Some(message) = *self.answer.lock().expect("no panic") {
                let taken = self.machine().interrupt(message);
                self.taken.lock().expect("no panic").push(taken);
            }
        }
    }
    fn port_write(&self, _: usize, port: u16, from: &[u8]) {
        match u32::from(port) {
            SAY => self.said.lock().expect("no panic").push(from.iter().rev().fold(0, |all, b| all << 8 | u32::from(*b))),
            EXIT => self.machine().stop(),
            DEVICE => {
                let number = from.iter().rev().fold(0, |all, b| all << 8 | usize::from(*b));
                // A guest that went astray may ask for anything.
                if let Some((ram, writes)) = self.writes.get()
                    && let Some((at, bytes)) = writes.get(number)
                {
                    ram.write(*at, bytes).expect("in RAM");
                    self.machine().ram_written(*at, bytes.len() as u64);
                }
            }
            port => {
                if let Some(hook) = self.hook.get() {
                    hook(port, from.iter().rev().fold(0, |all, b| all << 8 | u32::from(*b)));
                }
            }
        }
    }
    fn eoi(&self, vector: u8) {
        self.eois.lock().expect("no panic").push(vector);
    }
}

pub struct Guest {
    pub ram: Arc<GuestRam>,
    pub ports: Arc<Ports>,
    pub machine: Arc<Machine>,
    /// The vCPUs that get a thread, the first of which comes first: all, unless the test says otherwise.
    pub runs: Vec<usize>,
    /// How long it may take; with [`Guest::rounds`], how long one round may.
    pub patience: Duration,
    /// Where the guest counts its rounds. A slow host then doesn't look like a guest that hangs.
    pub rounds: Option<u64>,
}

/// Where the boot CPU begins: 64-bit code at [`CODE`], in ring 0.
pub fn boot_state() -> CpuState {
    let mut s = CpuState::reset(true);
    s.rip = CODE;
    s.gpr = [0; 16];
    s.gpr[4] = CODE;
    s.seg = [segment(KDATA, 0xc093); 6];
    s.seg[seg::CS] = segment(KCODE, 0xa09b);
    s.tr = Segment { selector: TASK, attrs: 0x8b, limit: 0x67, base: TSS };
    s.gdt = Table { base: GDT, limit: 0x3f };
    s.idt = Table { base: IDT, limit: 0xfff };
    s.cr0 = cr0::PE | cr0::PG | cr0::WP | cr0::ET | cr0::NE | cr0::MP;
    s.cr3 = ROOT;
    s.cr4 = cr4::PAE | cr4::PGE | cr4::OSFXSR | cr4::OSXMMEXCPT;
    s.msr.efer = efer::LME | efer::LMA | efer::NXE | efer::SCE;
    s
}

/// How large a guest is.
#[derive(Clone, Copy, Debug)]
pub struct Size {
    pub cpus: usize,
    pub ram: u64,
    pub code_cache: u32,
}

impl Default for Size {
    fn default() -> Size {
        Size { cpus: 1, ram: RAM, code_cache: 8 << 20 }
    }
}

impl Size {
    pub fn cpus(cpus: usize) -> Size {
        Size { cpus, ..Size::default() }
    }
}

/// How a guest ended, and what it said.
#[derive(Debug)]
pub struct Ran {
    /// The first vCPU's, as is `counters`.
    pub end: End,
    pub said: Vec<u32>,
    pub counters: Counters,
    /// Every vCPU's that ran.
    pub ends: Vec<End>,
}

/// Those this host has, or the one `SIMEE_X86_ENGINE` names.
pub fn engines() -> Vec<Engine> {
    // Translated code needs the host it was made for.
    let translate = cfg!(all(target_os = "linux", target_arch = "x86_64")).then_some(Engine::Translate);
    match std::env::var("SIMEE_X86_ENGINE").as_deref() {
        Ok("interpret") => vec![Engine::Interpret],
        Ok("translate") => translate.into_iter().collect(),
        _ => [Engine::Interpret].into_iter().chain(translate).collect(),
    }
}

fn segment(selector: u16, attrs: u16) -> Segment {
    Segment { selector, attrs, limit: u32::MAX, base: 0 }
}

impl Guest {
    /// A guest with these bytes at [`CODE`], in long mode at CPL 0 with interrupts off. The first GiB is mapped to itself for
    /// everyone, the first 2 MiB of it by 4 KiB pages, and so is the last one below 4 GiB, for the kernel.
    pub fn new(engine: Engine, code: &[u8]) -> Guest {
        Guest::with(engine, Size::default(), code)
    }

    /// The same with a counter of the test's.
    pub fn with_clock(engine: Engine, code: &[u8], clock: Arc<dyn Clock>) -> Guest {
        Guest::with_all(engine, Size::default(), code, clock)
    }

    /// The same with several vCPUs. Those after the first start at [`START_PAGE`] when they are sent there, and get to [`CODE`] as the
    /// first does: in long mode, with their number in r15 and a stack of 4 KiB.
    pub fn with(engine: Engine, size: Size, code: &[u8]) -> Guest {
        Guest::with_all(engine, size, code, Arc::new(Hosts))
    }

    pub fn with_all(engine: Engine, size: Size, code: &[u8], clock: Arc<dyn Clock>) -> Guest {
        Guest::with_model(engine, size, code, clock, host_model(40))
    }

    pub fn with_model(engine: Engine, size: Size, code: &[u8], clock: Arc<dyn Clock>, model: CpuModel) -> Guest {
        let ram = Arc::new(GuestRam::new(0, size.ram).expect("RAM"));
        let config = Config { cpus: size.cpus, ram: ram.clone(), model, engine, code_cache: size.code_cache, clock };
        let machine = Machine::new(config).expect("a machine");
        let ports = Arc::new(Ports::default());
        ports.machine.set(Arc::downgrade(&machine)).expect("set once");
        // CI's `linux-coverage` gives it more: instrumented, the longest take over a minute.
        let patience = std::env::var("SIMEE_X86_PATIENCE").ok().and_then(|n| n.parse().ok()).unwrap_or(60).max(60);
        let patience = Duration::from_secs(patience);
        let g = Guest { ram, ports, machine, runs: (0..size.cpus).collect(), patience, rounds: None };
        g.ram.write(CODE, code).expect("in RAM");
        for (at, value) in [(ROOT, (ROOT + 0x1000) | 7), (ROOT + 0x1000, LARGE | 7), (ROOT + 0x1018, DEVICES | 7), (LARGE, TABLE | 7)] {
            g.word(at, value);
        }
        for i in 0..512 {
            g.word(TABLE + 8 * i, (i << 12) | 7);
            g.word(DEVICES + 8 * i, (0xc000_0000 + (i << 21)) | 0x83);
            if i > 0 {
                g.word(LARGE + 8 * i, (i << 21) | 0x87);
            }
        }
        let tss = 0x0000_8900_0000_0067 | TSS << 16;
        for (i, entry) in [
            0,
            0x00af_9b00_0000_ffff,
            0x00cf_9300_0000_ffff,
            0x00cf_fb00_0000_ffff,
            0x00cf_f300_0000_ffff,
            0x00af_fb00_0000_ffff,
            tss,
            0x00cf_9b00_0000_ffff,
        ]
        .iter()
        .enumerate()
        {
            g.word(GDT + 8 * i as u64, *entry);
        }
        g.word(TSS + 4, KERNEL_STACK);
        g.machine.set_boot_state(boot_state()).expect("before it runs");
        g.write_start();
        g
    }

    /// The code a startup IPI starts.
    fn write_start(&self) {
        self.ram.write(POINTERS, &0x3fu16.to_le_bytes()).expect("in RAM");
        self.ram.write(POINTERS + 2, &(GDT as u32).to_le_bytes()).expect("in RAM");
        self.ram.write(POINTERS + 0x10, &0xfffu16.to_le_bytes()).expect("in RAM");
        self.word(POINTERS + 0x12, IDT);
        // CS is the page's, so nothing in it may name its own address.
        let real = assemble(16, 0, |a| {
            a.cli()?;
            a.xor(eax, eax)?;
            a.mov(ds, eax)?;
            a.lgdt(fword_ptr(POINTERS as i32))?;
            a.mov(eax, cr0)?;
            a.or(eax, 1)?;
            a.mov(cr0, eax)?;
            far_jump(a, KCODE_32, START as u32 + 0x100, true)
        });
        let protected = assemble(32, START + 0x100, |a| {
            a.mov(eax, i32::from(KDATA))?;
            a.mov(ds, eax)?;
            a.mov(es, eax)?;
            a.mov(ss, eax)?;
            a.mov(eax, (cr4::PAE | cr4::PGE | cr4::OSFXSR | cr4::OSXMMEXCPT) as i32)?;
            a.mov(cr4, eax)?;
            a.mov(eax, ROOT as i32)?;
            a.mov(cr3, eax)?;
            a.mov(ecx, 0xc000_0080u32)?;
            a.rdmsr()?;
            a.or(eax, (efer::LME | efer::NXE | efer::SCE) as i32)?;
            a.wrmsr()?;
            a.mov(eax, (cr0::PE | cr0::PG | cr0::WP | cr0::ET | cr0::NE | cr0::MP) as u32)?;
            a.mov(cr0, eax)?;
            far_jump(a, KCODE, START as u32 + 0x200, false)
        });
        let long = assemble(64, START + 0x200, |a| {
            a.lidt(tbyte_ptr(POINTERS + 0x10))?;
            // The number, as CPUID has it: the initial APIC ID.
            a.mov(eax, 1)?;
            a.cpuid()?;
            a.shr(ebx, 24)?;
            a.mov(r15d, ebx)?;
            a.shl(ebx, 12)?;
            a.mov(esp, STACKS as u32)?;
            a.sub(rsp, rbx)?;
            a.mov(eax, CODE as u32)?;
            a.jmp(rax)
        });
        for (at, code) in [(START, real), (START + 0x100, protected), (START + 0x200, long)] {
            assert!(code.len() <= 0x100);
            self.ram.write(at, &code).expect("in RAM");
        }
    }

    pub fn word(&self, at: u64, value: u64) {
        self.ram.write(at, &value.to_le_bytes()).expect("in RAM");
    }

    pub fn peek(&self, at: u64) -> u64 {
        let mut word = [0; 8];
        self.ram.read(at, &mut word).expect("in RAM");
        u64::from_le_bytes(word)
    }

    /// Runs it to its end. One that takes over [`Guest::patience`], or up to twice that for a round, is stopped, and fails the test.
    pub fn run(&self) -> Ran {
        self.run_beside(|| ())
    }

    /// The same, with something else going on.
    pub fn run_beside(&self, other: impl FnOnce() + Send) -> Ran {
        let (ran, late) = self.run_or_stop(other);
        let others: Vec<_> = self.runs[1..].iter().map(|&cpu| self.machine.counters(cpu)).collect();
        assert!(!late, "the guest hangs: {ran:x?}, the others' {others:x?}");
        ran
    }

    /// The same for a test that says itself what a guest did that had to be stopped: whether this one had.
    pub fn run_or_stop(&self, other: impl FnOnce() + Send) -> (Ran, bool) {
        let _alone = (self.runs.len() > 1).then(alone);
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let (ends, late) = std::thread::scope(|scope| {
            let watchdog = scope.spawn(move || {
                let rounds = || self.rounds.map(|at| self.peek(at));
                let mut before = rounds();
                while wait.recv_timeout(self.patience) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    let now = rounds();
                    if now == before {
                        self.machine.stop();
                        return true;
                    }
                    before = now;
                }
                false
            });
            scope.spawn(other);
            let run = |cpu| self.machine.run(cpu, &*self.ports).expect("it runs once");
            let others: Vec<_> = self.runs[1..].iter().map(|&cpu| scope.spawn(move || run(cpu))).collect();
            let mut ends = vec![run(self.runs[0])];
            ends.extend(others.into_iter().map(|t| t.join().expect("a vCPU's thread")));
            drop(done);
            (ends, watchdog.join().expect("the watchdog"))
        });
        let said = self.ports.said.lock().expect("no panic").clone();
        let ran = Ran { end: ends[0].clone(), said, counters: self.machine.counters(self.runs[0]), ends };
        (ran, late)
    }
}

/// vCPUs that wait for each other take many times as long beside another guest's, where there is a CPU for each of them alone.
pub fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Assembles a guest and runs it with each engine. They have to end the same way and say the same, which is returned.
pub fn run(write: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Ran {
    let code = assemble(64, CODE, write);
    let mut runs = engines().into_iter().map(|e| Guest::new(e, &code).run());
    let first = runs.next().expect("an engine");
    for other in runs {
        assert_eq!((&other.said, &other.end), (&first.said, &first.end));
    }
    first
}

pub fn assemble(bits: u32, at: u64, write: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Vec<u8> {
    let mut a = CodeAssembler::new(bits).expect("a size");
    write(&mut a).expect("instructions");
    a.assemble(at).expect("they fit")
}

/// `jmp selector:to`, for 32-bit code. The assembler has none.
fn far_jump(a: &mut CodeAssembler, selector: u16, to: u32, from_16_bits: bool) -> Result<(), IcedError> {
    let [t0, t1, t2, t3] = to.to_le_bytes();
    let [s0, s1] = selector.to_le_bytes();
    let bytes = [0x66, 0xea, t0, t1, t2, t3, s0, s1];
    a.db(&bytes[usize::from(!from_16_bits)..])
}

/// Turns the local APIC on, in xAPIC mode. Changes rsi, to its address.
pub fn apic_on(a: &mut CodeAssembler) -> Result<(), IcedError> {
    a.mov(esi, APIC as u32)?;
    a.mov(dword_ptr(rsi + 0xf0), 0x1ff)
}

/// Writes the interrupt command register: `high` is the destination's 32 bits, `low` the rest. rsi has the APIC's address.
pub fn icr(a: &mut CodeAssembler, high: u32, low: u32) -> Result<(), IcedError> {
    a.mov(dword_ptr(rsi + 0x310), high as i32)?;
    a.mov(dword_ptr(rsi + 0x300), low as i32)
}

/// INIT and two startup IPIs for everybody else, as a kernel sends them, one straight after the other.
pub fn start_others(a: &mut CodeAssembler) -> Result<(), IcedError> {
    icr(a, 0, 0xc_c500)?;
    icr(a, 0, 0xc_8500)?;
    for _ in 0..2 {
        icr(a, 0, 0xc_4600 | u32::from(START_PAGE))?;
    }
    Ok(())
}

/// The beginning of a guest's code with `cpus` vCPUs: the first starts the others, every APIC is on, and nobody goes on before all
/// are there. rsi has the APIC's address, and r15 the vCPU's number. Changes rax.
pub fn bring_up(a: &mut CodeAssembler, cpus: usize) -> Result<(), IcedError> {
    let mut other = a.create_label();
    apic_on(a)?;
    a.test(r15, r15)?;
    a.jnz(other)?;
    start_others(a)?;
    a.set_label(&mut other)?;
    a.lock().inc(dword_ptr(UP))?;
    let mut wait = a.create_label();
    a.set_label(&mut wait)?;
    a.pause()?;
    a.cmp(dword_ptr(UP), cpus as i32)?;
    a.jb(wait)
}

/// Points `vector` at `handler`, for software of `dpl` too. Changes rax and rbx.
pub fn gate(a: &mut CodeAssembler, vector: u8, handler: CodeLabel, dpl: u64) -> Result<(), IcedError> {
    let entry = IDT + 16 * u64::from(vector);
    a.lea(rax, qword_ptr(handler))?;
    // The offset is in bits 15:0 and 63:48 of the first word; the handlers are below 4 GiB.
    a.mov(rbx, rax)?;
    a.shl(rbx, 32)?;
    a.mov(bx, ax)?;
    a.mov(rax, 0xffff_0000_0000_ffffu64)?;
    a.and(rbx, rax)?;
    a.mov(rax, 0x8e00_0000_0000 | dpl << 45 | u64::from(KCODE) << 16)?;
    a.or(rbx, rax)?;
    a.mov(qword_ptr(entry), rbx)
}

/// Says a 32-bit register. Changes eax and dx.
pub fn say(a: &mut CodeAssembler, value: AsmRegister32) -> Result<(), IcedError> {
    if value != eax {
        a.mov(eax, value)?;
    }
    a.mov(dx, SAY)?;
    a.out(dx, eax)
}

/// Stops the machine.
pub fn exit(a: &mut CodeAssembler) -> Result<(), IcedError> {
    a.mov(dx, EXIT)?;
    a.out(dx, al)?;
    let mut here = a.create_label();
    a.set_label(&mut here)?;
    a.jmp(here)
}

pub fn wrmsr(a: &mut CodeAssembler, msr: u32, value: u64) -> Result<(), IcedError> {
    a.mov(ecx, msr)?;
    a.mov(eax, value as u32)?;
    a.mov(edx, (value >> 32) as u32)?;
    a.wrmsr()
}

/// How a guest with several vCPUs is run: with one engine, or in translated code but for every other vCPU, which the interpreter runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub engine: Engine,
    pub mixed: bool,
}

pub fn modes() -> Vec<Mode> {
    let all: Vec<_> = engines().into_iter().map(|engine| Mode { engine, mixed: false }).collect();
    let mixed = all.iter().any(|m| m.engine == Engine::Translate).then_some(Mode { engine: Engine::Translate, mixed: true });
    all.into_iter().chain(mixed).collect()
}

/// A guest whose vCPUs are all up when `write`'s part begins, with interrupts off.
pub fn smp(mode: Mode, size: Size, write: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Guest {
    let code = assemble(64, CODE, |a| {
        bring_up(a, size.cpus)?;
        if mode.mixed {
            // A breakpoint where nobody goes: blocks know nothing of those, so the interpreter does everything.
            let mut even = a.create_label();
            a.test(r15d, 1)?;
            a.jz(even)?;
            a.mov(eax, 0x123_4567)?;
            a.mov(dr0, rax)?;
            a.mov(eax, 0x401)?;
            a.mov(dr7, rax)?;
            a.set_label(&mut even)?;
        }
        write(a)
    });
    assert!(code.len() < 0x4_0000);
    Guest::with(mode.engine, size, &code)
}

/// Waits until all of `cpus` are here. Each `at` is for one time.
pub fn meet(a: &mut CodeAssembler, at: u64, cpus: usize) -> Result<(), IcedError> {
    a.lock().inc(dword_ptr(at))?;
    wait_for(a, at, cpus as i32)
}

/// Waits until the 32 bits at `at` are `value` or more.
pub fn wait_for(a: &mut CodeAssembler, at: u64, value: i32) -> Result<(), IcedError> {
    let mut wait = a.create_label();
    a.set_label(&mut wait)?;
    a.pause()?;
    a.cmp(dword_ptr(at), value)?;
    a.jb(wait)
}

/// The end of a guest's code: when all are here, the machine stops.
pub fn finish(a: &mut CodeAssembler, cpus: usize) -> Result<(), IcedError> {
    let (mut other, mut here) = (a.create_label(), a.create_label());
    meet(a, UP + 0x40, cpus)?;
    a.test(r15, r15)?;
    a.jnz(other)?;
    exit(a)?;
    a.set_label(&mut other)?;
    a.sti()?;
    a.set_label(&mut here)?;
    a.hlt()?;
    a.jmp(here)
}

/// Ends the interrupt in service. rsi has the APIC's address.
pub fn eoi(a: &mut CodeAssembler) -> Result<(), IcedError> {
    a.mov(dword_ptr(rsi + 0xb0), 0)
}

/// Waits that many counts of the TSC. Changes rax, rcx and rdx.
pub fn delay(a: &mut CodeAssembler, counts: u32) -> Result<(), IcedError> {
    let mut wait = a.create_label();
    now(a)?;
    a.lea(rcx, qword_ptr(rax + counts))?;
    a.set_label(&mut wait)?;
    a.pause()?;
    now(a)?;
    a.cmp(rax, rcx)?;
    a.jb(wait)
}

/// The TSC, in rax. Changes rdx.
pub fn now(a: &mut CodeAssembler) -> Result<(), IcedError> {
    a.rdtsc()?;
    a.shl(rdx, 32)?;
    a.or(rax, rdx)
}

/// Whether the tests with several vCPUs run all of their rounds: `SIMEE_X86_FULL=1`, on a host that does nothing else. By itself they run
/// a part of them, for a busy one: whoever waits for another vCPU there may wait for milliseconds each time.
pub fn full() -> bool {
    std::env::var("SIMEE_X86_FULL").is_ok_and(|n| n != "0")
}

/// [`times`], and a tenth of that unless it is a [`full`] run.
pub fn meetings(rounds: u32) -> u32 {
    if full() { times(rounds) } else { times(rounds) / 10 }
}

/// Fewer rounds without optimization, so that a test takes seconds.
pub fn times(rounds: u32) -> u32 {
    if cfg!(debug_assertions) { rounds / 10 } else { rounds }
}

/// The CPU time this process has used, to a hundredth of a second.
#[cfg(target_os = "linux")]
pub fn cpu_time() -> Duration {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("procfs");
    // After the name, which may have spaces: the state is the third field, and the ticks the 14th and 15th.
    let ticks = stat.rsplit(')').next().expect("a name").split_whitespace().skip(11).take(2);
    Duration::from_millis(10 * ticks.map(|t| t.parse::<u64>().expect("ticks")).sum::<u64>())
}

/// Words that the vCPUs share, each in a line of its own.
pub const fn word(n: u64) -> u64 {
    SHARED + 64 * n
}
