//! An Android system image's own kernel on this CPU, on `emu-vmm`'s x86 board: its serial port, timers, I/O APIC and ACPI
//! tables. `SIMEE_X86_KERNEL` is the path of a `kernel-ranchu`; `scripts/ci/fetch-sysimg-file.py` fetches one.
//!
//! `SIMEE_X86_ENGINE=interpret` runs it with the interpreter alone, and `SIMEE_X86_CPUS` says with how many vCPUs. The console goes to
//! stderr.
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
    fn inject(&self, irq: Interrupt) {
        let Interrupt { vector, dest, logical, delivery, level } = irq;
        let message = Message { vector, dest, logical, delivery: delivery.bits(), level };
        if let Some(machine) = self.machine() {
            machine.interrupt(message);
        }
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

/// The CPU time this process has used, to a hundredth of a second.
fn used() -> Duration {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("procfs");
    // After the name, which may have spaces: the state is the third field, and the ticks the 14th and 15th.
    let ticks = stat.rsplit(')').next().expect("a name").split_whitespace().skip(11).take(2);
    Duration::from_millis(10 * ticks.map(|t| t.parse::<u64>().expect("ticks")).sum::<u64>())
}

/// Boots until every one of `expect` has been in a line, and answers when each was, and the cores it used after that, idle. Fails after
/// `patience`.
fn boot(engine: Engine, cpus: usize, expect: &[&str], patience: Duration) -> (Vec<Duration>, f64) {
    let path = std::env::var("SIMEE_X86_KERNEL").expect("SIMEE_X86_KERNEL names a kernel");
    let kernel = std::fs::read(&path).expect("the kernel");
    let initrd = initramfs(PROBE_LINE);
    let cmdline = std::env::var("SIMEE_X86_CMDLINE")
        .unwrap_or_else(|_| "8250.nr_uarts=1 console=ttyS0 earlycon=uart8250,io,0x3f8,115200 no_timer_check panic=-1 rdinit=/init".into());
    let regions = ram_regions(RAM).expect("a size the board takes");
    assert_eq!(regions.len(), 1, "all below the hole");
    let ram = Arc::new(GuestRam::new(0, RAM).expect("RAM"));
    let loaded =
        load(&kernel, Some(&initrd), &cmdline, RAM, &AcpiConfig { cpus: cpus as u32, high: None, extra: vec![] }).expect("a kernel");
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
    let machine = Machine::new(Config { cpus, ram, model, engine, code_cache: 128 << 20, clock: Arc::new(Hosts) }).expect("a machine");
    wire.0.set(Arc::downgrade(&machine)).expect("set once");
    machine.set_boot_state(state(&loaded.entry)).expect("before it runs");

    let begin = Instant::now();
    let mut found = vec![None; expect.len()];
    let mut idle = f64::NAN;
    let (ends, counters) = std::thread::scope(|scope| {
        scope.spawn(|| timers.run());
        let (machine, buses) = (&machine, &buses);
        let vcpus: Vec<_> = (0..cpus).map(|cpu| scope.spawn(move || machine.run(cpu, buses).expect("it runs"))).collect();
        let over = || vcpus.iter().any(|v| v.is_finished());
        while found.contains(&None) && begin.elapsed() < patience && !over() {
            let Ok((at, line)) = console.recv_timeout(Duration::from_millis(50)) else { continue };
            eprintln!("{:9.3} | {line}", (at - begin).as_secs_f64());
            for (seen, wanted) in found.iter_mut().zip(expect) {
                if seen.is_none() && line.contains(wanted) {
                    *seen = Some(at - begin);
                }
            }
        }
        if !found.contains(&None) {
            // What it still had to do.
            std::thread::sleep(Duration::from_secs(1));
            let (from, before) = (Instant::now(), used());
            std::thread::sleep(Duration::from_secs(3));
            idle = (used() - before).as_secs_f64() / from.elapsed().as_secs_f64();
        }
        machine.stop();
        let ends: Vec<_> = vcpus.into_iter().map(|v| v.join()).collect();
        // First: the scope waits for its thread too when this one panics.
        timers.stop();
        let ends: Vec<_> = ends.into_iter().map(|end| end.expect("a vCPU's thread")).collect();
        (ends, (0..cpus).map(|cpu| machine.counters(cpu)).collect::<Vec<_>>())
    });
    let took = found.iter().flatten().max().copied().unwrap_or(begin.elapsed());
    for (_, line) in console.try_iter() {
        eprintln!("          | {line}");
    }
    for counters in &counters {
        let instructions = counters.interpreted as f64;
        eprintln!("{engine:?}: {:.2} s, {counters:?}, {:.1} M interpreted/s", took.as_secs_f64(), instructions / took.as_secs_f64() / 1e6);
    }
    for cpu in 0..cpus {
        eprint!("{}", machine.profile(cpu));
    }
    eprintln!("{engine:?}, {cpus} vCPUs: {:.2} s, then {idle:.3} cores idle", took.as_secs_f64());
    for end in &ends {
        if let End::Shutdown(why) = end {
            eprintln!("{why}");
        }
    }
    let missing: Vec<_> = expect.iter().zip(&found).filter(|(_, at)| at.is_none()).map(|(e, _)| e).collect();
    assert!(missing.is_empty(), "never said {missing:?}: {:?}, {ends:?}", ended.lock().unwrap_or_else(PoisonError::into_inner));
    assert!(counters.iter().all(|c| c.interpreted > 0), "a vCPU never ran: {counters:?}");
    (found.into_iter().flatten().collect(), idle)
}

fn engine() -> Engine {
    if std::env::var("SIMEE_X86_ENGINE").is_ok_and(|e| e == "interpret") { Engine::Interpret } else { Engine::default() }
}

/// How many vCPUs, and what the kernel says when all are online.
fn cpus() -> (usize, Option<String>) {
    let cpus = std::env::var("SIMEE_X86_CPUS").map_or(1, |n| n.parse().expect("a number"));
    (cpus, (cpus > 1).then(|| format!("Brought up 1 node, {cpus} CPUs")))
}

/// Its version, and a clock worked out from CPUID and checked against the board's timers.
#[test]
#[ignore = "needs SIMEE_X86_KERNEL; run it in release"]
fn kernel_says_its_version_and_calibrates_its_clocks() {
    boot(engine(), cpus().0, &["Linux version 6", "tsc: Detected"], Duration::from_secs(300));
}

#[test]
#[ignore = "needs SIMEE_X86_KERNEL; run it in release"]
fn kernel_runs_its_first_program() {
    let (cpus, online) = cpus();
    let mut expect = vec!["Linux version 6", "tsc: Detected"];
    expect.extend(online.as_deref());
    expect.push(PROBE_LINE);
    let times = std::env::var("SIMEE_X86_TIMES").map_or(1, |n| n.parse().expect("a number"));
    for _ in 0..times {
        boot(engine(), cpus, &expect, Duration::from_secs(600));
    }
}

/// With RDRAND its random number generator is ready before the first timer interrupt, when it calibrates its delay loop. Without, it
/// takes the timing of interrupts to get there, and programs that ask for a random number wait for that.
#[test]
#[ignore = "needs SIMEE_X86_KERNEL; run it in release"]
fn kernel_has_random_numbers_early() {
    if !host_model(40).rdrand {
        eprintln!("skipped: this host has no RDRAND");
        return;
    }
    let (found, _) = boot(engine(), cpus().0, &["random: crng init done", "Calibrating delay loop"], Duration::from_secs(300));
    assert!(found[0] <= found[1], "the generator was ready after {:?}, and the delay loop calibrated after {:?}", found[0], found[1]);
}
