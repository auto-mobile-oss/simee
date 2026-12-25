//! An Android system image's own kernel on this CPU, on `emu-vmm`'s x86 board: its serial port, timers, I/O APIC and ACPI
//! tables. `SIMEE_X86_KERNEL` is the path of a `kernel-ranchu`; `scripts/ci/fetch-sysimg-file.py` fetches one.
//!
//! `SIMEE_X86_ENGINE=interpret` runs it with the interpreter alone, and `SIMEE_X86_CPUS` says with how many vCPUs. The console goes to
//! stderr.
//!
//! `SIMEE_X86_LAB` names an initramfs of `scripts/x86-scaling/lab.py`, for the test that runs it.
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
use simee_emu_x86soft::{Board, Clock, Config, Counters, End, Engine, Machine, Message, Part, host_model};

const RAM: u64 = 1 << 30;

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
    boot_with(engine, cpus, initramfs(PROBE_LINE), expect, patience, true, &mut |_, _| ())
}

/// The same with another initramfs, and `said` for each line of the console, with every vCPU's counters.
fn boot_with(
    engine: Engine,
    cpus: usize,
    initrd: Vec<u8>,
    expect: &[&str],
    patience: Duration,
    rests: bool,
    said: &mut dyn FnMut(&str, &dyn Fn() -> Vec<Counters>),
) -> (Vec<Duration>, f64) {
    let path = std::env::var("SIMEE_X86_KERNEL").expect("SIMEE_X86_KERNEL names a kernel");
    let kernel = std::fs::read(&path).expect("the kernel");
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
            said(&line, &|| (0..cpus).map(|cpu| machine.counters(cpu)).collect());
            for (seen, wanted) in found.iter_mut().zip(expect) {
                if seen.is_none() && line.contains(wanted) {
                    *seen = Some(at - begin);
                }
            }
        }
        if rests && !found.contains(&None) {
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

/// What each of the lab's loads cost, from its `begin` to its `end`, of all vCPUs: `LAB count <load> <workers> <name>=<number> ...`, times in
/// nanoseconds.
#[test]
#[ignore = "needs SIMEE_X86_KERNEL and SIMEE_X86_LAB; run it in release"]
fn kernel_runs_the_scaling_lab() {
    let initrd = std::fs::read(std::env::var("SIMEE_X86_LAB").expect("SIMEE_X86_LAB names an initramfs")).expect("the initramfs");
    let sums = |all: Vec<Counters>| -> Vec<(String, u64)> {
        type Of = fn(&Counters) -> u64;
        let plain: [(&str, Of); 13] = [
            ("tlb_misses", |c| c.tlb_misses),
            ("walks", |c| c.walks),
            ("blocks", |c| c.blocks),
            ("lookups", |c| c.lookups),
            ("entries", |c| c.entries),
            ("interpreted", |c| c.interpreted),
            ("polls_taken", |c| c.polls_taken),
            ("invalidated", |c| c.invalidated),
            ("watched_writes", |c| c.watched_writes),
            ("return_misses", |c| c.return_misses),
            ("evictions", |c| c.evictions),
            ("split_locks", |c| c.split_locks),
            ("yields", |c| c.yields),
        ];
        let plain = plain.into_iter().map(|(name, of)| (name.to_owned(), all.iter().map(of).sum()));
        let times = Part::ALL.into_iter().flat_map(|part| {
            let name = format!("{part:?}").to_lowercase();
            let took = |of: fn(&Counters, Part) -> u64| all.iter().map(|c| of(c, part)).sum::<u64>();
            [(format!("{name}_ns"), took(|c, p| c.spent.on(p).time().as_nanos() as u64)), (name, took(|c, p| c.spent.on(p).times))]
        });
        plain.chain(times).collect()
    };
    let mut before = Vec::new();
    let cpus = cpus().0;
    boot_with(engine(), cpus, initrd, &["LAB done"], Duration::from_secs(900), false, &mut |line, counters| {
        if line.starts_with("LAB begin ") {
            before = sums(counters());
        } else if let Some(what) = line.strip_prefix("LAB end ") {
            let load = what.rsplit_once(' ').map_or(what, |(load, _)| load);
            let all = sums(counters()).into_iter().zip(&before).map(|((name, now), (_, was))| format!(" {name}={}", now - was));
            println!("LAB count {load}{}", all.collect::<String>());
        }
    });
}
