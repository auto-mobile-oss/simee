//! An Android system image's own kernel on this CPU, on `emu-vmm`'s x86 board: its serial port, timers, I/O APIC and ACPI
//! tables. `SIMEE_X86_KERNEL` is the path of a `kernel-ranchu`; `scripts/ci/fetch-sysimg-file.py` fetches one.
//!
//! `SIMEE_X86_ENGINE=interpret` runs it with the interpreter alone. The console goes to stderr.
#![cfg(target_os = "linux")]

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;
use emu_vmm::bus::Bus;
use emu_vmm::vcpu::StopReason;
use emu_vmm::x86::acpi::AcpiConfig;
use emu_vmm::x86::boot::{LongModeState, ram_regions};
use emu_vmm::x86::inject::{Inject, Interrupt};
use emu_vmm::x86::ioapic::Ioapic;
use emu_vmm::x86::machine::{Board as Devices, load};
use emu_vmm::x86::pio::{ClockNanos, GuestNanos, PioBus};
use emu_vmm::x86::probe::{PROBE_LINE, initramfs};
use emu_x86cpu::{CpuState, Segment, Table, seg};
use simee_emu_x86soft::{Board, Clock, Config, End, Engine, Machine, Message, host_model};

const RAM: u64 = 512 << 20;

struct Hosts;

impl Clock for Hosts {
    fn now(&self) -> Option<u64> {
        None
    }
}

/// The board's messages go to the machine, which exists only once the board does.
#[derive(Default)]
struct Wire(OnceLock<Weak<Machine>>);

impl Wire {
    fn machine(&self) -> Option<Arc<Machine>> {
        self.0.get().and_then(Weak::upgrade)
    }
}

impl Inject for Wire {
    fn inject(&self, irq: Interrupt) -> bool {
        let Interrupt { vector, dest, logical, delivery, level } = irq;
        let message = Message { vector, dest, logical, delivery: delivery.bits(), level };
        self.machine().is_some_and(|machine| machine.interrupt(message))
    }
}

struct Buses {
    mmio: Bus,
    pio: PioBus,
    ioapic: Arc<Ioapic>,
}

/// What nobody answers reads as ones.
impl Board for Buses {
    fn mmio_read(&self, _: usize, at: u64, into: &mut [u8]) {
        if !self.mmio.read(at, into) {
            into.fill(0xff);
        }
    }
    fn mmio_write(&self, _: usize, at: u64, from: &[u8]) {
        self.mmio.write(at, from);
    }
    fn port_read(&self, _: usize, port: u16, into: &mut [u8]) {
        if !self.pio.read(port, into) {
            into.fill(0xff);
        }
    }
    fn port_write(&self, _: usize, port: u16, from: &[u8]) {
        self.pio.write(port, from);
    }
    fn eoi(&self, vector: u8) {
        self.ioapic.eoi(vector);
    }
}

/// Lines with the time they were finished at.
struct Console(Vec<u8>, mpsc::Sender<(Instant, String)>);

impl Write for Console {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        for &b in bytes {
            if b == b'\n' {
                let line = String::from_utf8_lossy(&self.0).trim_end().to_owned();
                self.0.clear();
                let _ = self.1.send((Instant::now(), line));
            } else {
                self.0.push(b);
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn state(entry: &LongModeState) -> CpuState {
    let segment = |s: &emu_vmm::x86::boot::Segment| Segment { selector: s.selector, attrs: s.attrs, limit: s.limit, base: s.base };
    let mut s = CpuState::reset(true);
    s.gpr = [0; 16];
    (s.gpr[4], s.gpr[6], s.rip, s.rflags) = (entry.rsp, entry.rsi, entry.rip, entry.rflags);
    (s.cr0, s.cr3, s.cr4, s.msr.efer) = (entry.cr0, entry.cr3, entry.cr4, entry.efer);
    s.seg = [segment(&entry.ds); 6];
    s.seg[seg::CS] = segment(&entry.cs);
    s.gdt = Table { base: entry.gdt_base, limit: entry.gdt_limit };
    s.idt = Table::default();
    s
}

/// Boots until every one of `expect` has been in a line, and answers when each was. Fails after `patience`.
fn boot(engine: Engine, expect: &[&str], patience: Duration) -> Vec<Duration> {
    let path = std::env::var("SIMEE_X86_KERNEL").expect("SIMEE_X86_KERNEL names a kernel");
    let kernel = std::fs::read(&path).expect("the kernel");
    let initrd = initramfs(PROBE_LINE);
    let cmdline = std::env::var("SIMEE_X86_CMDLINE")
        .unwrap_or_else(|_| "8250.nr_uarts=1 console=ttyS0 earlycon=uart8250,io,0x3f8,115200 no_timer_check panic=-1 rdinit=/init".into());
    let regions = ram_regions(RAM).expect("a size the board takes");
    assert_eq!(regions.len(), 1, "all below the hole");
    let ram = Arc::new(GuestRam::new(0, RAM).expect("RAM"));
    let loaded = load(&kernel, Some(&initrd), &cmdline, RAM, &AcpiConfig { cpus: 1, high: None, extra: vec![] }).expect("a kernel");
    for c in &loaded.chunks {
        ram.write(c.gpa, &c.bytes).expect("in RAM");
    }

    let wire = Arc::new(Wire::default());
    let time: Arc<dyn GuestNanos> = Arc::new(ClockNanos::host());
    let (lines, console) = mpsc::channel();
    let ended = Arc::new(Mutex::new(None));
    let power = {
        let (wire, ended) = (wire.clone(), ended.clone());
        Arc::new(move |why: StopReason| {
            *ended.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
            if let Some(machine) = wire.machine() {
                machine.stop();
            }
        })
    };
    let devices = Devices::new(wire.clone(), time.clone(), Box::new(Console(Vec::new(), lines)), power);
    let timers = devices.timers(time);
    let Devices { mmio, pio, ioapic, .. } = devices;
    let buses = Buses { mmio, pio, ioapic };

    let model = host_model(40);
    let machine = Machine::new(Config { cpus: 1, ram, model, engine, code_cache: 128 << 20, clock: Arc::new(Hosts) }).expect("a machine");
    wire.0.set(Arc::downgrade(&machine)).expect("set once");
    machine.set_boot_state(state(&loaded.entry)).expect("before it runs");

    let begin = Instant::now();
    let mut found = vec![None; expect.len()];
    let (end, counters) = std::thread::scope(|scope| {
        scope.spawn(|| timers.run());
        let vcpu = scope.spawn(|| machine.run(0, &buses).expect("it runs"));
        while found.contains(&None) && begin.elapsed() < patience && !vcpu.is_finished() {
            let Ok((at, line)) = console.recv_timeout(Duration::from_millis(50)) else { continue };
            eprintln!("{:9.3} | {line}", (at - begin).as_secs_f64());
            for (seen, wanted) in found.iter_mut().zip(expect) {
                if seen.is_none() && line.contains(wanted) {
                    *seen = Some(at - begin);
                }
            }
        }
        machine.stop();
        let end = vcpu.join();
        // First: the scope waits for its thread too when this one panics.
        timers.stop();
        (end.expect("the vCPU's thread"), machine.counters(0))
    });
    let took = begin.elapsed();
    for (_, line) in console.try_iter() {
        eprintln!("          | {line}");
    }
    let instructions = counters.interpreted as f64;
    eprintln!("{engine:?}: {:.2} s, {counters:?}, {:.1} M interpreted/s", took.as_secs_f64(), instructions / took.as_secs_f64() / 1e6);
    eprint!("{}", machine.profile(0));
    if let End::Shutdown(why) = &end {
        eprintln!("{why}");
    }
    let missing: Vec<_> = expect.iter().zip(&found).filter(|(_, at)| at.is_none()).map(|(e, _)| e).collect();
    assert!(missing.is_empty(), "never said {missing:?}: {:?}, {end:?}", ended.lock().unwrap_or_else(PoisonError::into_inner));
    found.into_iter().flatten().collect()
}

fn engine() -> Engine {
    if std::env::var("SIMEE_X86_ENGINE").is_ok_and(|e| e == "interpret") { Engine::Interpret } else { Engine::default() }
}

/// Its version, and a clock worked out from CPUID and checked against the board's timers.
#[test]
#[ignore = "needs SIMEE_X86_KERNEL; run it in release"]
fn kernel_says_its_version_and_calibrates_its_clocks() {
    boot(engine(), &["Linux version 6", "tsc: Detected"], Duration::from_secs(300));
}

#[test]
#[ignore = "needs SIMEE_X86_KERNEL; run it in release"]
fn kernel_runs_its_first_program() {
    boot(engine(), &["Linux version 6", "tsc: Detected", PROBE_LINE], Duration::from_secs(600));
}
