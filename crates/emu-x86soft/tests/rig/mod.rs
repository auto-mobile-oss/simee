//! A machine for small guests written here: 4 MiB of RAM, long mode with its tables made, and ports to say things through.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use emu_hvf::GuestRam;
use emu_x86cpu::{CpuState, Segment, Table, cr0, cr4, efer, seg};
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

/// Four bytes written there are a value for the test.
pub const SAY: u32 = 0x3f8;
/// Any write stops the machine.
pub const EXIT: u32 = 0xf4;
/// A read sends the message the test left in [`Port::answer`].
pub const ASK: u32 = 0x60;
/// Reading a byte here gives [`Ports::told`].
pub const TOLD: u32 = 0x61;
/// Four bytes written there are the number of one of [`Ports::writes`], which a device then makes.
pub const DEVICE: u32 = 0x70;

struct Hosts;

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
    /// What the machine said of each message: whether somebody took it.
    pub taken: Mutex<Vec<bool>>,
    /// What the test has to say to the guest. Not in memory: a run that is checked must find that as it was.
    pub told: AtomicU8,
    /// Where a device writes what, and the memory it does that to.
    pub writes: OnceLock<(Arc<GuestRam>, Vec<Write>)>,
    machine: OnceLock<Weak<Machine>>,
    asked: AtomicU64,
}

impl Ports {
    pub fn machine(&self) -> Arc<Machine> {
        self.machine.get().and_then(Weak::upgrade).expect("the machine is there while it runs")
    }
}

impl Board for Ports {
    fn mmio_read(&self, _: usize, at: u64, into: &mut [u8]) {
        into.copy_from_slice(&at.to_le_bytes()[..into.len()]);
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
            _ => {}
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
}

/// How a guest ended, and what it said.
#[derive(Debug)]
pub struct Ran {
    pub end: End,
    pub said: Vec<u32>,
    pub counters: Counters,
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
        Guest::with_clock(engine, code, Arc::new(Hosts))
    }

    /// The same with a counter of the test's.
    pub fn with_clock(engine: Engine, code: &[u8], clock: Arc<dyn Clock>) -> Guest {
        Guest::with(engine, code, clock, 8 << 20, |_| ())
    }

    /// The same with `code_cache` bytes for translated code, and with what `change` does to the registers it starts with.
    pub fn with(engine: Engine, code: &[u8], clock: Arc<dyn Clock>, code_cache: u32, change: impl FnOnce(&mut CpuState)) -> Guest {
        let ram = Arc::new(GuestRam::new(0, RAM).expect("RAM"));
        let model = host_model(40);
        let config = Config { cpus: 1, ram: ram.clone(), model, engine, code_cache, clock };
        let machine = Machine::new(config).expect("a machine");
        let ports = Arc::new(Ports::default());
        ports.machine.set(Arc::downgrade(&machine)).expect("set once");
        let g = Guest { ram, ports, machine };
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
        for (i, entry) in
            [0, 0x00af_9b00_0000_ffff, 0x00cf_9300_0000_ffff, 0x00cf_fb00_0000_ffff, 0x00cf_f300_0000_ffff, 0x00af_fb00_0000_ffff, tss, 0]
                .iter()
                .enumerate()
        {
            g.word(GDT + 8 * i as u64, *entry);
        }
        g.word(TSS + 4, KERNEL_STACK);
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
        change(&mut s);
        g.machine.set_boot_state(s).expect("before it runs");
        g
    }

    /// The same with the host's counter.
    pub fn with_cache(engine: Engine, code: &[u8], code_cache: u32, change: impl FnOnce(&mut CpuState)) -> Guest {
        Guest::with(engine, code, Arc::new(Hosts), code_cache, change)
    }

    pub fn word(&self, at: u64, value: u64) {
        self.ram.write(at, &value.to_le_bytes()).expect("in RAM");
    }

    pub fn peek(&self, at: u64) -> u64 {
        let mut word = [0; 8];
        self.ram.read(at, &mut word).expect("in RAM");
        u64::from_le_bytes(word)
    }

    /// Runs it to its end. One that takes over a minute is stopped, and fails the test.
    pub fn run(&self) -> Ran {
        self.run_beside(|| ())
    }

    /// The same, with something else going on.
    pub fn run_beside(&self, other: impl FnOnce() + Send) -> Ran {
        let (ran, late) = self.run_for(Duration::from_secs(60), other);
        assert!(!late, "the guest hangs: {ran:x?}");
        ran
    }

    /// The same for a test that says itself what a guest did that had to be stopped after `limit`: whether this one had.
    pub fn run_for(&self, limit: Duration, other: impl FnOnce() + Send) -> (Ran, bool) {
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let (end, late) = std::thread::scope(|scope| {
            let watchdog = scope.spawn(move || {
                let late = wait.recv_timeout(limit) == Err(std::sync::mpsc::RecvTimeoutError::Timeout);
                if late {
                    self.machine.stop();
                }
                late
            });
            scope.spawn(other);
            let end = self.machine.run(0, &*self.ports).expect("it runs once");
            drop(done);
            (end, watchdog.join().expect("the watchdog"))
        });
        let ran = Ran { end, said: self.ports.said.lock().expect("no panic").clone(), counters: self.machine.counters(0) };
        (ran, late)
    }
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
