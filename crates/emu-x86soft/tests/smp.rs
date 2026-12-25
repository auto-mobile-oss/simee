//! Guests with several vCPUs: starting them, interrupts between them, TLB shootdown, code that another vCPU changes, clocks, and
//! stopping them wherever they are. Each runs with every engine of this host, and with both at once ([`Mode`]).

mod rig;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Board, Config, End, Engine, Machine, host_model, tsc_hz};

type Asm = Result<(), IcedError>;

const FIXED: u8 = 0x41;
const FLUSH: u8 = 0x51;

/// With real mode's own registers, and the state a startup IPI leaves (SDM 10.4.4.1, table 11-1).
#[test]
fn a_startup_ipi_starts_real_mode_code_at_its_page() {
    const CPUS: usize = 4;
    const PAGE: u64 = 0x9;
    const SEEN: u64 = 0x7800;
    // Says CS and IP, that it is there, and halts.
    let real = assemble(16, 0, |a| {
        let mut here = a.create_label();
        a.call(here)?;
        a.set_label(&mut here)?;
        a.pop(bx)?;
        a.xor(eax, eax)?;
        a.mov(ds, eax)?;
        // Its number. They share a stack, at the end of the first 64 KiB, and each pushes the same, to the same two bytes.
        a.mov(eax, 1)?;
        a.push(bx)?;
        a.cpuid()?;
        a.shr(ebx, 24)?;
        a.mov(di, bx)?;
        a.shl(di, 4)?;
        a.pop(bx)?;
        a.mov(word_ptr(di + SEEN as i32), cs)?;
        a.mov(word_ptr(di + SEEN as i32 + 2), bx)?;
        a.lock().inc(dword_ptr(SEEN as i32))?;
        let mut halt = a.create_label();
        a.set_label(&mut halt)?;
        a.hlt()?;
        a.jmp(halt)
    });
    let long = assemble(64, CODE, |a| {
        // Before that: nobody runs, whatever else it is sent.
        a.mov(esp, 0x9_0000)?;
        apic_on(a)?;
        icr(a, 0, 0xc_4000 | u32::from(FIXED))?;
        icr(a, 0, 0xc_4400)?;
        delay(a, 1_000_000)?;
        a.mov(eax, dword_ptr(SEEN))?;
        say(a, eax)?;
        icr(a, 0, 0xc_c500)?;
        icr(a, 0, 0xc_8500)?;
        delay(a, 1_000_000)?;
        a.mov(eax, dword_ptr(SEEN))?;
        say(a, eax)?;
        icr(a, 0, 0xc_4600 | PAGE as u32)?;
        delay(a, 100_000)?;
        icr(a, 0, 0xc_4600 | PAGE as u32)?;
        wait_for(a, SEEN, CPUS as i32 - 1)?;
        delay(a, 1_000_000)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::with(engine, Size::cpus(CPUS), &long);
        g.ram.write(PAGE << 12, &real).expect("in RAM");
        let ran = g.run();
        assert_eq!(ran.said, [0, 0], "{engine:?}: nobody runs before the startup IPI");
        assert_eq!(ran.ends, vec![End::Stopped; CPUS]);
        assert_eq!(g.peek(SEEN) as u32, CPUS as u32 - 1, "{engine:?}: once each");
        for cpu in 1..CPUS as u64 {
            assert_eq!(g.peek(SEEN + 16 * cpu) as u32, (PAGE as u32) << 8 | 3 << 16, "{engine:?}: CS and IP");
        }
    }
}

/// What an INIT finds a vCPU doing, and a stop.
const STATES: u32 = 6;

/// Goes to one of [`STATES`], by ebx, for good.
fn be_busy(a: &mut CodeAssembler) -> Asm {
    let mut next = a.create_label();
    for state in 0..STATES as i32 {
        a.set_label(&mut next)?;
        next = a.create_label();
        a.cmp(ebx, state)?;
        a.jne(next)?;
        let mut again = a.create_label();
        match state {
            0 => a.sti()?,
            _ => a.cli()?,
        }
        a.set_label(&mut again)?;
        match state {
            0 | 1 => a.hlt()?,
            2 => a.nop()?,
            3 => {
                a.mov(edx, ASK)?;
                a.in_(al, dx)?;
            }
            // Everybody else has to stop for each.
            4 => a.lock().inc(qword_ptr(word(8) + 60))?,
            _ => a.cpuid()?,
        }
        a.jmp(again)?;
    }
    a.set_label(&mut next)?;
    a.ud2()
}

#[test]
fn an_init_takes_a_vcpu_out_of_anything() {
    const CPUS: usize = 3;
    const ROUNDS: u32 = 5 * STATES;
    let (state, starts) = (word(0), word(1));
    let code = assemble(64, CODE, |a| {
        let (mut other, mut again, mut wait, mut plain) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
        a.test(r15, r15)?;
        a.jnz(other)?;
        apic_on(a)?;
        a.xor(r14d, r14d)?;
        a.set_label(&mut again)?;
        a.mov(eax, r14d)?;
        a.xor(edx, edx)?;
        a.mov(ecx, STATES)?;
        a.div(ecx)?;
        a.mov(dword_ptr(state), edx)?;
        // Every other time an INIT finds the CPU waiting for a startup IPI.
        a.test(r14d, 1)?;
        a.jz(plain)?;
        icr(a, 0, 0xc_c500)?;
        delay(a, 50_000)?;
        a.set_label(&mut plain)?;
        start_others(a)?;
        a.inc(r14d)?;
        a.set_label(&mut wait)?;
        a.pause()?;
        a.cmp(dword_ptr(starts + 4), r14d)?;
        a.jb(wait)?;
        a.cmp(dword_ptr(starts + 8), r14d)?;
        a.jb(wait)?;
        delay(a, 300_000)?;
        a.cmp(r14d, ROUNDS)?;
        a.jb(again)?;
        exit(a)?;
        a.set_label(&mut other)?;
        a.lock().inc(dword_ptr(r15 * 4 + starts as i32))?;
        a.mov(ebx, dword_ptr(state))?;
        be_busy(a)
    });
    for engine in engines() {
        let g = Guest::with(engine, Size::cpus(CPUS), &code);
        let ran = g.run();
        assert_eq!(ran.ends, vec![End::Stopped; CPUS]);
        let started = [4, 8].map(|n| g.peek(starts + n) as u32);
        assert_eq!(started, [ROUNDS; 2], "{engine:?}: once for each INIT, though two startup IPIs followed it");
    }
}

#[test]
fn a_stop_ends_every_vcpu_wherever_it_is() {
    // One is never started.
    const CPUS: usize = STATES as usize + 2;
    let code = assemble(64, CODE, |a| {
        let (mut other, mut here) = (a.create_label(), a.create_label());
        a.test(r15, r15)?;
        a.jnz(other)?;
        apic_on(a)?;
        for cpu in 1..CPUS as u32 - 1 {
            icr(a, cpu << 24, 0xc500)?;
            icr(a, cpu << 24, 0x4600 | u32::from(START_PAGE))?;
        }
        wait_for(a, word(0), CPUS as i32 - 2)?;
        say(a, r15d)?;
        a.set_label(&mut here)?;
        a.pause()?;
        a.jmp(here)?;
        a.set_label(&mut other)?;
        a.lock().inc(dword_ptr(word(0)))?;
        a.lea(ebx, dword_ptr(r15 - 1))?;
        be_busy(a)
    });
    for engine in engines() {
        for round in 0..20 {
            let g = Guest::with(engine, Size::cpus(CPUS), &code);
            let ran = g.run_beside(|| {
                while g.ports.said.lock().expect("no panic").is_empty() {
                    std::thread::sleep(Duration::from_micros(50));
                }
                std::thread::sleep(Duration::from_micros(37 * round));
                g.machine.stop();
            });
            assert_eq!(ran.ends, vec![End::Stopped; CPUS], "{engine:?}");
        }
        // Before anybody runs.
        let g = Guest::with(engine, Size::cpus(CPUS), &code);
        g.machine.stop();
        assert_eq!(g.run().ends, vec![End::Stopped; CPUS], "{engine:?}");
    }
}

/// A board resets everything when one CPU shuts down.
#[test]
fn one_vcpus_triple_fault_ends_the_others() {
    const CPUS: usize = 3;
    for mode in modes() {
        let ran = smp(mode, Size::cpus(CPUS), |a| {
            let mut other = a.create_label();
            a.cmp(r15d, 1)?;
            a.jne(other)?;
            a.mov(qword_ptr(word(0)), 0)?;
            a.lidt(tbyte_ptr(word(0)))?;
            a.ud2()?;
            a.set_label(&mut other)?;
            a.mov(ebx, r15d)?;
            be_busy(a)
        })
        .run();
        assert!(matches!(ran.ends[1], End::Shutdown(_)), "{mode:?}");
        assert_eq!((&ran.ends[0], &ran.ends[2]), (&End::Stopped, &End::Stopped), "{mode:?}");
    }
}

/// A port of [`Breaks`].
const BREAK: u32 = 0x70;

/// The devices, with one more: writing to it panics.
struct Breaks<'a>(&'a Ports);

impl Board for Breaks<'_> {
    fn mmio_read(&self, cpu: usize, at: u64, into: &mut [u8]) {
        self.0.mmio_read(cpu, at, into);
    }
    fn mmio_write(&self, cpu: usize, at: u64, from: &[u8]) {
        self.0.mmio_write(cpu, at, from);
    }
    fn port_read(&self, cpu: usize, port: u16, into: &mut [u8]) {
        self.0.port_read(cpu, port, into);
    }
    fn port_write(&self, cpu: usize, port: u16, from: &[u8]) {
        assert_ne!(u32::from(port), BREAK, "this device breaks when it is written, as the test wants");
        self.0.port_write(cpu, port, from);
    }
    fn eoi(&self, vector: u8) {
        self.0.eoi(vector);
    }
}

/// Whoever runs a machine joins its vCPUs' threads, and can't learn of the panic of one before the others are over.
#[test]
fn one_vcpus_panic_ends_the_others() {
    // The second breaks, the last waits for a startup IPI by then, and the others do something each.
    const CPUS: usize = STATES as usize + 2;
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            let mut other = a.create_label();
            a.cmp(r15d, 1)?;
            a.jne(other)?;
            wait_for(a, word(0), CPUS as i32 - 1)?;
            icr(a, (CPUS as u32 - 1) << 24, 0xc500)?;
            delay(a, 300_000)?;
            a.mov(edx, BREAK)?;
            a.out(dx, al)?;
            a.set_label(&mut other)?;
            a.lock().inc(dword_ptr(word(0)))?;
            // By its number. The last one's is taken from it, and is another's too.
            a.lea(ebx, dword_ptr(r15 - 2))?;
            a.test(r15, r15)?;
            let mut busy = a.create_label();
            a.jnz(busy)?;
            a.xor(ebx, ebx)?;
            a.set_label(&mut busy)?;
            a.nop()?;
            be_busy(a)
        });
        let _alone = alone();
        let (say, hear) = mpsc::channel();
        let mut ends = vec![None; CPUS];
        std::thread::scope(|scope| {
            for cpu in 0..CPUS {
                let (say, g) = (say.clone(), &g);
                scope.spawn(move || {
                    let end = catch_unwind(AssertUnwindSafe(|| g.machine.run(cpu, &Breaks(&g.ports)).expect("it runs once")));
                    say.send((cpu, end.ok()))
                });
            }
            let until = Instant::now() + Duration::from_secs(20);
            for _ in 0..CPUS {
                let Ok((cpu, end)) = hear.recv_timeout(until.saturating_duration_since(Instant::now())) else { break };
                ends[cpu] = Some(end);
            }
            // The threads of those that hang have to end, for the test to fail.
            g.machine.stop();
        });
        let right = |cpu| Some((cpu != 1).then_some(End::Stopped));
        assert_eq!(ends, (0..CPUS).map(right).collect::<Vec<_>>(), "{mode:?}: `None` for one that didn't end");
    }
}

/// An APIC ID has eight bits, and 255 is everybody's (SDM 13.6.2.1).
#[test]
fn a_machine_has_1_to_255_vcpus() {
    for engine in engines() {
        for (cpus, right) in [(0, false), (1, true), (255, true), (256, false)] {
            let ram = Arc::new(GuestRam::new(0, RAM).expect("RAM"));
            let config = Config { cpus, ram, model: host_model(40), engine, code_cache: 1 << 20, clock: Arc::new(Hosts) };
            assert_eq!(Machine::new(config).is_ok(), right, "{engine:?}, {cpus} vCPUs");
        }
    }
}

/// Of 255 vCPUs the first starts two whose numbers differ from others' only above bit 3. It sends to each by its number, and in x2APIC mode
/// by its logical ID: the cluster in bits 31:16, and a bit in it (SDM 13.12.10.2). The rest never start.
#[test]
fn vcpus_with_numbers_above_15_are_started_and_reached() {
    const X2APIC_MSRS: u32 = 0x800;
    const OTHERS: [u32; 2] = [16, 254];
    const LOGICAL: [u32; 2] = [0x1_0001, 0xf_4000];
    let (up, got, wrong) = (word(0), word(1), word(2));
    // To each by its number, and then to each by its logical ID.
    let sent: Vec<(u32, u32)> = OTHERS.map(|id| (id, 0x4000)).into_iter().chain(LOGICAL.map(|id| (id, 0x4800))).collect();
    for engine in engines() {
        let code = assemble(64, CODE, |a| {
            let (mut handler, mut over, mut sender, mut halt) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
            // The rig's stacks are for fewer.
            a.lea(ebx, dword_ptr(r15))?;
            a.shl(ebx, 10)?;
            a.lea(esp, dword_ptr(rbx + 0x14_0000))?;
            a.jmp(over)?;
            a.set_label(&mut handler)?;
            // Its number, and that it was there.
            a.mov(dword_ptr(got + 4), r15d)?;
            wrmsr(a, X2APIC_MSRS + 0xb, 0)?;
            a.lock().inc(dword_ptr(got))?;
            a.iretq()?;
            a.set_label(&mut over)?;
            apic_on(a)?;
            a.test(r15, r15)?;
            a.jz(sender)?;
            // CPUID, which r15 is from, and the APIC say the number that was sent for, in either mode.
            a.mov(edi, dword_ptr(up + 4))?;
            let same = |a: &mut CodeAssembler, value: AsmRegister32| -> Asm {
                let mut right = a.create_label();
                a.cmp(value, edi)?;
                a.je(right)?;
                a.inc(dword_ptr(wrong))?;
                a.set_label(&mut right)?;
                a.nop()
            };
            same(a, r15d)?;
            a.mov(eax, dword_ptr(rsi + 0x20))?;
            a.shr(eax, 24)?;
            same(a, eax)?;
            a.mov(ecx, 0x1b)?;
            a.rdmsr()?;
            a.or(eax, 0xc00)?;
            a.wrmsr()?;
            a.mov(ecx, X2APIC_MSRS + 2)?;
            a.rdmsr()?;
            same(a, eax)?;
            a.lock().inc(dword_ptr(up))?;
            a.sti()?;
            a.set_label(&mut halt)?;
            a.hlt()?;
            a.jmp(halt)?;

            a.set_label(&mut sender)?;
            gate(a, FIXED, handler, 0)?;
            for (n, id) in OTHERS.into_iter().enumerate() {
                a.mov(dword_ptr(up + 4), id as i32)?;
                icr(a, id << 24, 0xc500)?;
                icr(a, id << 24, 0x4600 | u32::from(START_PAGE))?;
                wait_for(a, up, n as i32 + 1)?;
            }
            a.mov(ecx, 0x1b)?;
            a.rdmsr()?;
            a.or(eax, 0xc00)?;
            a.wrmsr()?;
            for (n, &(dest, how)) in sent.iter().enumerate() {
                wrmsr(a, X2APIC_MSRS + 0x30, u64::from(dest) << 32 | u64::from(how | u32::from(FIXED)))?;
                wait_for(a, got, n as i32 + 1)?;
                a.mov(eax, dword_ptr(got + 4))?;
                say(a, eax)?;
            }
            // And a little for one too many.
            delay(a, 300_000)?;
            a.mov(eax, dword_ptr(got))?;
            say(a, eax)?;
            exit(a)
        });
        let mut g = Guest::with(engine, Size::cpus(255), &code);
        g.runs = [0].into_iter().chain(OTHERS.map(|id| id as usize)).collect();
        g.patience = Duration::from_secs(20);
        let ran = g.run();
        assert_eq!(ran.said, [16, 254, 16, 254, 4], "{engine:?}");
        assert_eq!((ran.ends, g.peek(wrong)), (vec![End::Stopped; 3], 0), "{engine:?}");
    }
}

#[derive(Clone, Copy, Debug)]
enum Reaches {
    /// Fixed interrupts in the low half, NMIs in the high one: a bit for each vCPU.
    All(u32),
    OneOf(u32),
}

/// How the vCPUs number themselves, and the interrupt command registers to try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Numbering {
    Flat,
    Cluster,
    X2Apic,
}

fn commands(numbering: Numbering) -> Vec<(u32, u32, Reaches)> {
    use Reaches::{All, OneOf};
    let v = u32::from(FIXED);
    let mut all = vec![
        // Shorthands: self, all, all but self.
        (0, 0x4_4000 | v, All(0b0001)),
        (0, 0x8_4000 | v, All(0b1111)),
        (0, 0xc_4000 | v, All(0b1110)),
        (0, 0xc_4400, All(0b1110 << 16)),
    ];
    let x = |n: u32| if numbering == Numbering::X2Apic { n } else { n << 24 };
    // Physical.
    for cpu in 0..4 {
        all.push((x(cpu), 0x4000 | v, All(1 << cpu)));
        all.push((x(cpu), 0x4400, All(0x1_0000 << cpu)));
    }
    let everybody = if numbering == Numbering::X2Apic { u32::MAX } else { 0xff00_0000 };
    all.push((everybody, 0x4000 | v, All(0b1111)));
    all.push((x(9), 0x4000 | v, All(0)));
    match numbering {
        Numbering::Flat => all.extend([
            (x(0b1010), 0x4800 | v, All(0b1010)),
            (x(0b0101), 0x4c00, All(0b0101 << 16)),
            (x(0xff), 0x4800 | v, All(0b1111)),
            (x(0b0110), 0x4900 | v, OneOf(0b0110)),
            (x(0b1000), 0x4900 | v, OneOf(0b1000)),
        ]),
        // Two in each cluster.
        Numbering::Cluster => all.extend([
            (x(0x03), 0x4800 | v, All(0b0011)),
            (x(0x12), 0x4800 | v, All(0b1000)),
            (x(0x13), 0x4900 | v, OneOf(0b1100)),
            (x(0xff), 0x4800 | v, All(0b1111)),
        ]),
        Numbering::X2Apic => {
            all.extend([(0b1010, 0x4800 | v, All(0b1010)), (0b0101, 0x4c00, All(0b0101 << 16)), (0x1_000f, 0x4800 | v, All(0))])
        }
    }
    all
}

/// One vCPU sends, and the others wait in `hlt` or run.
#[test]
fn an_interrupt_reaches_those_it_names_once() {
    const CPUS: usize = 4;
    const X2APIC_MSRS: u32 = 0x800;
    let (got, count) = (word(0), word(1));
    for (mode, numbering) in modes().into_iter().flat_map(|m| [(m, Numbering::Flat), (m, Numbering::Cluster), (m, Numbering::X2Apic)]) {
        let x2 = numbering == Numbering::X2Apic;
        let end = |a: &mut CodeAssembler| {
            if !x2 {
                return eoi(a);
            }
            a.push(rax)?;
            a.push(rcx)?;
            a.push(rdx)?;
            wrmsr(a, X2APIC_MSRS + 0xb, 0)?;
            a.pop(rdx)?;
            a.pop(rcx)?;
            a.pop(rax)
        };
        let commands = commands(numbering);
        let ran = smp(mode, Size::cpus(CPUS), |a| {
            let (mut fixed, mut nmi, mut over) = (a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            a.set_label(&mut fixed)?;
            a.lock().inc(dword_ptr(count))?;
            a.lock().or(dword_ptr(got), r12d)?;
            end(a)?;
            a.iretq()?;
            a.set_label(&mut nmi)?;
            a.lock().inc(dword_ptr(count))?;
            a.lock().or(word_ptr(got + 2), r12w)?;
            a.iretq()?;
            a.set_label(&mut over)?;
            // r12: its bit.
            a.mov(ecx, r15d)?;
            a.mov(r12d, 1)?;
            a.shl(r12d, cl)?;
            match numbering {
                Numbering::Flat => {
                    a.mov(eax, r12d)?;
                    a.shl(eax, 24)?;
                    a.mov(dword_ptr(rsi + 0xd0), eax)?;
                }
                Numbering::Cluster => {
                    a.mov(dword_ptr(rsi + 0xe0), 0x0fff_ffff)?;
                    a.mov(eax, r15d)?;
                    a.and(eax, 1)?;
                    a.inc(eax)?;
                    a.mov(ecx, r15d)?;
                    a.shr(ecx, 1)?;
                    a.shl(ecx, 4)?;
                    a.or(eax, ecx)?;
                    a.shl(eax, 24)?;
                    a.mov(dword_ptr(rsi + 0xd0), eax)?;
                }
                Numbering::X2Apic => {
                    a.mov(ecx, 0x1b)?;
                    a.rdmsr()?;
                    a.or(eax, 0xc00)?;
                    a.wrmsr()?;
                    wrmsr(a, X2APIC_MSRS + 0xf, 0x1ff)?;
                }
            }
            let (mut sender, mut runs, mut halts) = (a.create_label(), a.create_label(), a.create_label());
            a.test(r15, r15)?;
            a.jz(sender)?;
            // The first sets the gates up.
            wait_for(a, word(2), 1)?;
            a.lock().inc(dword_ptr(word(3)))?;
            a.sti()?;
            a.cmp(r15d, 2)?;
            a.jae(halts)?;
            a.set_label(&mut runs)?;
            a.jmp(runs)?;
            a.set_label(&mut halts)?;
            a.hlt()?;
            a.jmp(halts)?;

            a.set_label(&mut sender)?;
            gate(a, FIXED, fixed, 0)?;
            gate(a, 2, nmi, 0)?;
            a.mov(dword_ptr(word(2)), 1)?;
            wait_for(a, word(3), CPUS as i32 - 1)?;
            a.sti()?;
            for &(high, low, reaches) in &commands {
                a.mov(dword_ptr(got), 0)?;
                a.mov(dword_ptr(count), 0)?;
                if x2 {
                    wrmsr(a, X2APIC_MSRS + 0x30, u64::from(high) << 32 | u64::from(low))?;
                } else {
                    icr(a, high, low)?;
                }
                // Until they are there, and then a little for one too many.
                let mut wait = a.create_label();
                a.set_label(&mut wait)?;
                a.pause()?;
                match reaches {
                    Reaches::All(who) => {
                        a.cmp(dword_ptr(got), who as i32)?;
                        a.jne(wait)?;
                    }
                    Reaches::OneOf(_) => {
                        a.cmp(dword_ptr(got), 0)?;
                        a.je(wait)?;
                    }
                }
                delay(a, 60_000)?;
                a.mov(eax, dword_ptr(got))?;
                say(a, eax)?;
                a.mov(eax, dword_ptr(count))?;
                say(a, eax)?;
            }
            exit(a)
        })
        .run();
        let said: Vec<_> = ran.said.chunks(2).collect();
        assert_eq!(said.len(), commands.len(), "{mode:?} {numbering:?}");
        for (command, said) in commands.iter().zip(said) {
            let right = match command.2 {
                Reaches::All(who) => said == [who, who.count_ones()],
                Reaches::OneOf(who) => said[1] == 1 && said[0].is_power_of_two() && said[0] & who != 0,
            };
            assert!(right, "{mode:?} {numbering:?}: {command:x?} reached {said:x?}");
        }
    }
}

/// Each sends to the next as soon as it was sent to: one interrupt lost, or one wakeup, and all of them wait for ever.
#[test]
fn a_ring_of_interrupts_goes_round() {
    const CPUS: usize = 4;
    let rounds = times(20_000);
    // They wait in `hlt`, or half of them run.
    for (mode, halted) in modes().into_iter().flat_map(|m| [(m, true), (m, false)]) {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            let (mut handler, mut over, mut first) = (a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            a.set_label(&mut handler)?;
            a.inc(r13d)?;
            a.inc(dword_ptr(r15 * 8 + word(1) as i32))?;
            a.mov(dword_ptr(rsi + 0x310), r14d)?;
            a.mov(dword_ptr(rsi + 0x300), 0x4000 | i32::from(FIXED))?;
            eoi(a)?;
            a.iretq()?;
            a.set_label(&mut over)?;
            // r14: the next one's destination.
            a.lea(r14d, dword_ptr(r15 + 1))?;
            a.cmp(r14d, CPUS as i32)?;
            a.jne(first)?;
            a.xor(r14d, r14d)?;
            a.set_label(&mut first)?;
            a.shl(r14d, 24)?;
            a.xor(r13d, r13d)?;
            let (mut ready, mut wait, mut runs) = (a.create_label(), a.create_label(), a.create_label());
            a.test(r15, r15)?;
            a.jnz(ready)?;
            gate(a, FIXED, handler, 0)?;
            a.set_label(&mut ready)?;
            meet(a, word(0), CPUS)?;
            a.test(r15, r15)?;
            a.jnz(wait)?;
            icr(a, 1 << 24, 0x4000 | u32::from(FIXED))?;
            a.set_label(&mut wait)?;
            if !halted {
                a.test(r15d, 2)?;
                a.jnz(runs)?;
            }
            // The interrupt can't come between the look and the `hlt` (SDM 7.8.1).
            a.cli()?;
            a.cmp(r13d, rounds)?;
            let mut done = a.create_label();
            a.jae(done)?;
            a.sti()?;
            a.hlt()?;
            a.jmp(wait)?;
            a.set_label(&mut runs)?;
            a.sti()?;
            a.cmp(r13d, rounds)?;
            a.jb(runs)?;
            a.set_label(&mut done)?;
            // The others may need this one for their last round.
            a.sti()?;
            finish(a, CPUS)
        });
        let ran = g.run();
        assert_eq!(ran.ends, vec![End::Stopped; CPUS], "{mode:?}");
        for cpu in 0..CPUS as u64 {
            assert!(g.peek(word(1) + 8 * cpu) >= rounds.into(), "{mode:?}");
        }
    }
}

/// How a guest lets interrupts in for the time of an instruction.
#[derive(Clone, Copy, Debug)]
enum Window {
    /// `sti` and an instruction that can't fault, that reads memory, or that leaves the block. The interrupt comes after that one (SDM 2B, STI).
    StiNop,
    StiLoad,
    StiJump,
    StiCall,
    /// It comes right after this one.
    Popfq,
}

/// Interrupts are on for one instruction in each turn of a loop, where one that waits has to come: not before, and not in another turn.
#[test]
fn an_interrupt_comes_where_it_may() {
    let rounds = times(20_000);
    let (count, wrong) = (word(1), word(2));
    let windows = [Window::StiNop, Window::StiLoad, Window::StiJump, Window::StiCall, Window::Popfq];
    for (mode, window) in modes().into_iter().flat_map(|m| windows.map(|w| (m, w))) {
        let g = smp(mode, Size::cpus(2), |a| {
            let (mut handler, mut over, mut only) = (a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            a.set_label(&mut handler)?;
            let mut there = a.create_label();
            a.cmp(qword_ptr(rsp), r12)?;
            a.je(there)?;
            a.inc(dword_ptr(wrong))?;
            a.set_label(&mut there)?;
            a.inc(dword_ptr(count))?;
            eoi(a)?;
            a.iretq()?;
            a.set_label(&mut over)?;
            let (mut again, mut others, mut done) = (a.create_label(), a.create_label(), a.create_label());
            a.test(r15, r15)?;
            a.jnz(others)?;
            gate(a, FIXED, handler, 0)?;
            a.set_label(&mut others)?;
            meet(a, word(0), 2)?;
            a.lea(r12, qword_ptr(only))?;
            a.xor(r14d, r14d)?;
            a.test(r15, r15)?;
            a.jnz(again)?;

            // The first sends the next one at another place in the other's loop each time.
            let (mut send, mut wait, mut turn) = (a.create_label(), a.create_label(), a.create_label());
            a.set_label(&mut send)?;
            a.inc(r14d)?;
            icr(a, 1 << 24, 0x4000 | u32::from(FIXED))?;
            a.set_label(&mut wait)?;
            a.cmp(dword_ptr(count), r14d)?;
            a.jb(wait)?;
            a.mov(ecx, r14d)?;
            a.and(ecx, 31)?;
            a.set_label(&mut turn)?;
            a.dec(ecx)?;
            a.jns(turn)?;
            a.cmp(r14d, rounds)?;
            a.jb(send)?;
            a.jmp(done)?;

            a.set_label(&mut again)?;
            a.inc(rbx)?;
            match window {
                Window::StiNop => {
                    a.sti()?;
                    a.nop()?;
                }
                Window::StiLoad => {
                    a.sti()?;
                    a.mov(rax, qword_ptr(word(3)))?;
                }
                Window::StiJump => {
                    a.sti()?;
                    a.jmp(only)?;
                    a.int3()?;
                }
                Window::StiCall => {
                    a.push(rax)?;
                    a.sti()?;
                    a.call(only)?;
                    a.int3()?;
                }
                Window::Popfq => {
                    a.push(0x202)?;
                    a.popfq()?;
                }
            }
            a.set_label(&mut only)?;
            a.cli()?;
            if matches!(window, Window::StiCall) {
                a.add(rsp, 16)?;
            }
            a.cmp(dword_ptr(count), rounds)?;
            a.jb(again)?;
            a.set_label(&mut done)?;
            finish(a, 2)
        });
        let ran = g.run();
        assert_eq!(ran.ends, vec![End::Stopped; 2], "{mode:?}, {window:?}");
        assert_eq!((g.peek(count), g.peek(wrong)), (rounds.into(), 0), "{mode:?}, {window:?}");
    }
}

/// How a guest drops one entry of another vCPU's TLB.
#[derive(Clone, Copy, Debug)]
enum Forget {
    Invlpg,
    Cr3,
    /// CR4.PGE off and on, for a global entry.
    Global,
    /// INVPCID of everything.
    Invpcid,
}

impl Forget {
    /// Changes rax and rcx.
    fn write(self, a: &mut CodeAssembler, va: AsmMemoryOperand) -> Asm {
        match self {
            Forget::Invlpg => a.invlpg(va),
            Forget::Cr3 => {
                a.mov(rax, cr3)?;
                a.mov(cr3, rax)
            }
            Forget::Global => {
                a.mov(rax, cr4)?;
                a.xor(rax, 0x80)?;
                a.mov(cr4, rax)?;
                a.xor(rax, 0x80)?;
                a.mov(cr4, rax)
            }
            Forget::Invpcid => {
                a.mov(ecx, 2)?;
                a.sub(rsp, 16)?;
                a.mov(qword_ptr(rsp), 0)?;
                a.mov(qword_ptr(rsp + 8), 0)?;
                a.invpcid(rcx, xmmword_ptr(rsp))?;
                a.add(rsp, 16)
            }
        }
    }
}

/// After the others have answered, nobody reads the page that was there. As a kernel frees one.
#[test]
fn after_a_shootdown_nobody_uses_the_old_page() {
    const CPUS: usize = 4;
    const VA: u64 = 0x1e_0000;
    const FRAMES: u64 = 0x20_0000;
    let rounds = times(10_000);
    let (round, answers, quit, wrong) = (word(0), word(1), word(2), word(3));
    for (mode, how) in modes().into_iter().flat_map(|m| [Forget::Invlpg, Forget::Cr3, Forget::Global, Forget::Invpcid].map(|d| (m, d))) {
        let flags = if matches!(how, Forget::Global) { 0x103 } else { 3 };
        let g = smp(mode, Size::cpus(CPUS), |a| {
            let (mut handler, mut over, mut reader, mut ready) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            a.set_label(&mut handler)?;
            a.push(rax)?;
            a.push(rcx)?;
            how.write(a, byte_ptr(VA))?;
            // From now on it reads this round's page, or a later one.
            a.mov(r11, qword_ptr(round))?;
            a.lock().inc(dword_ptr(answers))?;
            eoi(a)?;
            a.pop(rcx)?;
            a.pop(rax)?;
            a.iretq()?;
            a.set_label(&mut over)?;
            a.xor(r11d, r11d)?;
            a.test(r15, r15)?;
            a.jnz(ready)?;
            gate(a, FLUSH, handler, 0)?;
            a.mov(qword_ptr(FRAMES), 0)?;
            a.mov(qword_ptr(TABLE + (VA >> 12) * 8), (FRAMES | flags) as i32)?;
            a.set_label(&mut ready)?;
            meet(a, word(4), CPUS)?;
            how.write(a, byte_ptr(VA))?;
            a.test(r15, r15)?;
            a.jnz(reader)?;

            a.mov(r14d, 1)?;
            let mut again = a.create_label();
            a.set_label(&mut again)?;
            // rbx: this round's frame.
            a.mov(ebx, r14d)?;
            a.and(ebx, 1)?;
            a.shl(ebx, 12)?;
            a.mov(qword_ptr(rbx + FRAMES as i32), r14)?;
            a.mov(qword_ptr(round), r14)?;
            a.mov(dword_ptr(answers), 0)?;
            a.lea(rax, qword_ptr(rbx + (FRAMES | flags) as i32))?;
            a.mov(qword_ptr(TABLE + (VA >> 12) * 8), rax)?;
            icr(a, 0, 0xc_4000 | u32::from(FLUSH))?;
            how.write(a, byte_ptr(VA))?;
            wait_for(a, answers, CPUS as i32 - 1)?;
            a.xor(ebx, 0x1000)?;
            a.mov(qword_ptr(rbx + FRAMES as i32), -1)?;
            a.inc(r14d)?;
            a.cmp(r14d, rounds)?;
            a.jbe(again)?;
            a.mov(dword_ptr(quit), 1)?;
            finish(a, CPUS)?;

            let (mut bad, mut read) = (a.create_label(), a.create_label());
            a.set_label(&mut bad)?;
            a.mov(qword_ptr(wrong + 8), rax)?;
            a.mov(qword_ptr(wrong + 16), r10)?;
            a.lock().inc(dword_ptr(wrong))?;
            a.set_label(&mut reader)?;
            a.sti()?;
            a.set_label(&mut read)?;
            a.mov(r10, r11)?;
            a.mov(rax, qword_ptr(VA))?;
            a.cmp(rax, -1)?;
            a.je(bad)?;
            a.cmp(rax, r10)?;
            a.jb(bad)?;
            a.cmp(dword_ptr(quit), 0)?;
            a.je(read)?;
            finish(a, CPUS)
        });
        g.run();
        assert_eq!(g.peek(wrong), 0, "{mode:?} {how:?}: read {:x} in round {:x}", g.peek(wrong + 8), g.peek(wrong + 16));
        assert_eq!(g.peek(round), rounds.into());
    }
}

/// Four kinds of locked addition by all vCPUs at once: to a word of its own size, over the end of a cache line and of a page, and to
/// a part of those. Nothing is lost, whichever engine each vCPU has.
#[test]
fn locked_additions_all_count() {
    const CPUS: usize = 4;
    let rounds = times(5_000);
    let places = [word(1) + 8, word(2) + 60, SHARED + 0x1ffc];
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            a.mov(r14d, rounds)?;
            a.mov(r12, 0x1_0000_0001u64)?;
            meet(a, word(0), CPUS)?;
            let mut again = a.create_label();
            a.set_label(&mut again)?;
            for at in places {
                a.lock().add(qword_ptr(at), r12)?;
                a.mov(rax, r12)?;
                a.lock().xadd(qword_ptr(at), rax)?;
                // The upper half alone, which is in the next line or page.
                a.lock().inc(dword_ptr(at + 4))?;
                // As a compare and exchange.
                let mut swap = a.create_label();
                a.mov(rax, qword_ptr(at))?;
                a.set_label(&mut swap)?;
                a.lea(rcx, qword_ptr(rax + r12))?;
                a.lock().cmpxchg(qword_ptr(at), rcx)?;
                a.jne(swap)?;
            }
            a.dec(r14d)?;
            a.jnz(again)?;
            finish(a, CPUS)
        });
        let ran = g.run();
        let all = u64::from(rounds) * CPUS as u64;
        for at in places {
            let mut value = [0; 8];
            g.ram.read(at, &mut value).expect("in RAM");
            assert_eq!(u64::from_le_bytes(value), (4 * all) << 32 | (3 * all), "{mode:?}, at {at:x}");
        }
        assert!(ran.counters.split_locks >= u64::from(rounds) * 6, "{mode:?}: {:?}", ran.counters);
    }
}

/// A locked CMPXCHG16B is the one access of 16 bytes that is a single step on every CPU (SDM 2A, CMPXCHG8B/CMPXCHG16B). The upper half of each
/// pair is always the lower one inverted: two vCPUs count in the lower halves, and two only read, as software does it with a compare that
/// fails, and with one that stores what is there already.
#[test]
fn the_halves_of_16_bytes_are_never_seen_apart() {
    const CPUS: usize = 4;
    let rounds = times(20_000);
    // The first and the last of one line, and one in the middle of another.
    let places = [word(1), word(1) + 48, word(3) + 16];
    let wrong = word(2);
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            // Whether what an exchange found belongs together. Changes rcx and r8.
            let check = |a: &mut CodeAssembler| -> Asm {
                let mut good = a.create_label();
                a.mov(rcx, rax)?;
                a.not(rcx)?;
                a.cmp(rcx, rdx)?;
                a.je(good)?;
                a.mov(qword_ptr(wrong + 8), rax)?;
                a.mov(qword_ptr(wrong + 16), rdx)?;
                a.lock().inc(dword_ptr(wrong))?;
                a.set_label(&mut good)?;
                a.nop()
            };
            let (mut write, mut read, mut done) = (a.create_label(), a.create_label(), a.create_label());
            a.mov(r14d, rounds)?;
            meet(a, word(0), CPUS)?;
            // With both engines one vCPU of each kind is in each.
            a.test(r15d, 2)?;
            a.jnz(read)?;
            a.set_label(&mut write)?;
            for at in places {
                // Two loads, which may not belong together. Then the exchange doesn't match, and says what is there.
                a.mov(rax, qword_ptr(at))?;
                a.mov(rdx, qword_ptr(at + 8))?;
                let (mut swap, mut next) = (a.create_label(), a.create_label());
                a.set_label(&mut swap)?;
                a.lea(rbx, qword_ptr(rax + 1))?;
                a.mov(rcx, rbx)?;
                a.not(rcx)?;
                a.lock().cmpxchg16b(xmmword_ptr(at))?;
                a.je(next)?;
                check(a)?;
                a.jmp(swap)?;
                a.set_label(&mut next)?;
                a.nop()?;
            }
            a.dec(r14d)?;
            a.jnz(write)?;
            a.jmp(done)?;
            a.set_label(&mut read)?;
            for at in places {
                // No pair is 0 and 0.
                for r in [eax, edx, ebx, ecx] {
                    a.xor(r, r)?;
                }
                a.lock().cmpxchg16b(xmmword_ptr(at))?;
                check(a)?;
                a.mov(rbx, rax)?;
                a.lock().cmpxchg16b(xmmword_ptr(at))?;
                check(a)?;
            }
            a.dec(r14d)?;
            a.jnz(read)?;
            a.set_label(&mut done)?;
            finish(a, CPUS)
        });
        for at in places {
            g.word(at + 8, u64::MAX);
        }
        g.run();
        assert_eq!(g.peek(wrong), 0, "{mode:?}: {:x} and {:x}", g.peek(wrong + 8), g.peek(wrong + 16));
        let all = 2 * u64::from(rounds);
        for at in places {
            assert_eq!((g.peek(at), g.peek(at + 8)), (all, !all), "{mode:?}, at {at:x}");
        }
    }
}

/// A function is written, and then the number that says which: who sees the number runs the new code. Its page is translated, linked and
/// run by all of them meanwhile.
#[test]
fn code_that_another_vcpu_changed_is_seen_in_order() {
    const CPUS: usize = 4;
    const FUNCTION: u64 = 0x1a_0040;
    let rounds = times(20_000);
    let (number, wrong, quit) = (word(1), word(2), word(3));
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            let mut reader = a.create_label();
            a.test(r15, r15)?;
            a.mov(r12, FUNCTION)?;
            a.jnz(reader)?;
            // mov eax, 0; ret
            a.mov(rax, 0xc300_0000_00b8u64)?;
            a.mov(qword_ptr(FUNCTION), rax)?;
            meet(a, word(0), CPUS)?;
            let mut again = a.create_label();
            a.mov(r14d, 1)?;
            a.set_label(&mut again)?;
            a.mov(dword_ptr(FUNCTION + 1), r14d)?;
            a.mov(dword_ptr(number), r14d)?;
            a.mov(ecx, r14d)?;
            a.and(ecx, 0x7f)?;
            let mut wait = a.create_label();
            a.set_label(&mut wait)?;
            a.dec(ecx)?;
            a.jns(wait)?;
            a.inc(r14d)?;
            a.cmp(r14d, rounds)?;
            a.jbe(again)?;
            a.mov(dword_ptr(quit), 1)?;
            finish(a, CPUS)?;

            a.set_label(&mut reader)?;
            meet(a, word(0), CPUS)?;
            let (mut call, mut good) = (a.create_label(), a.create_label());
            a.set_label(&mut call)?;
            a.mov(r13d, dword_ptr(number))?;
            // What another CPU changed is run after a serializing instruction (SDM 10.1.3).
            a.xor(eax, eax)?;
            a.cpuid()?;
            a.call(r12)?;
            a.cmp(eax, r13d)?;
            a.jae(good)?;
            a.lock().inc(dword_ptr(wrong))?;
            a.set_label(&mut good)?;
            a.lock().inc(dword_ptr(wrong + 8))?;
            a.cmp(dword_ptr(quit), 0)?;
            a.je(call)?;
            finish(a, CPUS)
        });
        g.run();
        assert_eq!(g.peek(wrong), 0, "{mode:?}, of {}", g.peek(wrong + 8));
    }
}

/// The way a kernel patches an instruction that others are running: a breakpoint over its first byte, the rest, the first byte, and an
/// interrupt to everybody after each.
#[test]
fn an_instruction_is_patched_behind_a_breakpoint() {
    const CPUS: usize = 4;
    const FUNCTION: u64 = 0x1a_0040;
    let rounds = times(5_000);
    let (answers, wrong, quit) = (word(1), word(2), word(3));
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            let (mut sync, mut breakpoint, mut over) = (a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            a.set_label(&mut sync)?;
            for r in [rax, rbx, rcx, rdx] {
                a.push(r)?;
            }
            a.xor(eax, eax)?;
            a.cpuid()?;
            a.lock().inc(dword_ptr(answers))?;
            eoi(a)?;
            for r in [rdx, rcx, rbx, rax] {
                a.pop(r)?;
            }
            a.iretq()?;
            // In place of the instruction, and after it.
            a.set_label(&mut breakpoint)?;
            a.xor(eax, eax)?;
            a.add(qword_ptr(rsp), 4)?;
            a.iretq()?;
            a.set_label(&mut over)?;
            a.mov(r12, FUNCTION)?;
            let mut reader = a.create_label();
            a.test(r15, r15)?;
            a.jnz(reader)?;
            gate(a, FLUSH, sync, 0)?;
            gate(a, 3, breakpoint, 0)?;
            a.mov(rax, 0xc300_0000_00b8u64)?;
            a.mov(qword_ptr(FUNCTION), rax)?;
            meet(a, word(0), CPUS)?;
            a.mov(r14d, 1)?;
            let mut again = a.create_label();
            a.set_label(&mut again)?;
            // Every byte the same, so that half of one shows.
            a.movzx(ebx, r14b)?;
            a.imul_3(ebx, ebx, 0x0101_0101)?;
            for step in 0..3 {
                a.mov(dword_ptr(answers), 0)?;
                match step {
                    0 => a.mov(byte_ptr(FUNCTION), 0xcc)?,
                    1 => a.mov(dword_ptr(FUNCTION + 1), ebx)?,
                    _ => a.mov(byte_ptr(FUNCTION), 0xb8)?,
                }
                icr(a, 0, 0xc_4000 | u32::from(FLUSH))?;
                wait_for(a, answers, CPUS as i32 - 1)?;
            }
            a.inc(r14d)?;
            a.cmp(r14d, rounds)?;
            a.jbe(again)?;
            a.mov(dword_ptr(quit), 1)?;
            finish(a, CPUS)?;

            a.set_label(&mut reader)?;
            meet(a, word(0), CPUS)?;
            a.sti()?;
            let (mut call, mut good) = (a.create_label(), a.create_label());
            a.set_label(&mut call)?;
            a.call(r12)?;
            a.mov(ecx, eax)?;
            a.rol(ecx, 8)?;
            a.cmp(eax, ecx)?;
            a.je(good)?;
            a.mov(dword_ptr(wrong + 8), eax)?;
            a.lock().inc(dword_ptr(wrong))?;
            a.set_label(&mut good)?;
            a.cmp(dword_ptr(quit), 0)?;
            a.je(call)?;
            finish(a, CPUS)
        });
        g.run();
        assert_eq!(g.peek(wrong), 0, "{mode:?}: {:x}", g.peek(wrong + 8));
        assert_eq!(g.peek(FUNCTION + 1) as u32, u32::from_ne_bytes([rounds as u8; 4]), "{mode:?}");
    }
}

/// Each vCPU has page tables, an FS base and a number of its own, at the same addresses as the others'. What it finds there is its own,
/// also right after the others changed theirs.
#[test]
fn a_vcpus_mappings_and_registers_are_its_own() {
    const CPUS: usize = 4;
    const VA: u64 = 0x4000_0000;
    // For each: a top table, one of 512 GiB, a directory, and a page table for 1 GiB on; then its 64 pages.
    const TABLES: u64 = 0x20_0000;
    const PAGES: u64 = 0x30_0000;
    let rounds = times(3_000);
    let wrong = word(1);
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            a.mov(ebx, r15d)?;
            a.shl(ebx, 14)?;
            a.add(ebx, TABLES as i32)?;
            a.mov(cr3, rbx)?;
            wrmsr(a, 0xc000_0100, 0)?;
            a.lea(eax, dword_ptr(r15 * 8 + VA as i32))?;
            a.mov(ecx, 0xc000_0100u32)?;
            a.xor(edx, edx)?;
            a.wrmsr()?;
            a.lea(r13, qword_ptr(r15 + 1))?;
            a.imul_3(r13, r13, 0x0101_0101)?;
            meet(a, word(0), CPUS)?;
            a.mov(r14d, rounds)?;
            let (mut again, mut page, mut good) = (a.create_label(), a.create_label(), a.create_label());
            a.set_label(&mut again)?;
            a.mov(edi, VA as u32)?;
            a.mov(ecx, 64)?;
            a.set_label(&mut page)?;
            // This page's number is in its second word, and the vCPU's in the third.
            a.add(qword_ptr(rdi + 0x100), r13)?;
            a.mov(rax, qword_ptr(rdi + 0x108))?;
            a.cmp(rax, r13)?;
            let mut bad = a.create_label();
            a.jne(bad)?;
            a.mov(rax, qword_ptr(0x110).fs())?;
            a.cmp(rax, r15)?;
            a.je(good)?;
            a.set_label(&mut bad)?;
            a.lock().inc(dword_ptr(wrong))?;
            a.set_label(&mut good)?;
            good = a.create_label();
            a.add(edi, 0x1000)?;
            a.dec(ecx)?;
            a.jnz(page)?;
            // Now and then it loads its tables again.
            a.test(r14d, 7)?;
            a.jnz(good)?;
            a.mov(cr3, rbx)?;
            a.set_label(&mut good)?;
            a.dec(r14d)?;
            a.jnz(again)?;
            finish(a, CPUS)
        });
        for cpu in 0..CPUS as u64 {
            let table = TABLES + 0x4000 * cpu;
            g.word(table, (table + 0x1000) | 7);
            g.word(table + 0x1000, LARGE | 7);
            g.word(table + 0x1000 + 8, (table + 0x2000) | 7);
            g.word(table + 0x1000 + 0x18, DEVICES | 7);
            g.word(table + 0x2000, (table + 0x3000) | 7);
            for page in 0..64 {
                let frame = PAGES + ((page * 4 + cpu) << 12);
                g.word(table + 0x3000 + 8 * page, frame | 7);
                g.word(frame + 0x108, (cpu + 1) * 0x0101_0101);
                // FS is 8 bytes on for each.
                g.word(frame + 0x110 + 8 * cpu, cpu);
            }
        }
        g.run();
        assert_eq!(g.peek(wrong), 0, "{mode:?}");
        for (page, cpu) in (0..64).flat_map(|p| [0, 1, 2, 3].map(|c| (p, c))) {
            let sum = g.peek(PAGES + ((page * 4 + cpu) << 12) + 0x100);
            assert_eq!(sum, (cpu + 1) * 0x0101_0101 * u64::from(rounds), "{mode:?}: page {page} of {cpu}");
        }
    }
}

/// All run the same call, whose block leads straight to another page's: to the one that some vCPU found there first. Each goes from one
/// set of page tables to the next, with code of its own in each, and has to arrive at what is there for it.
#[test]
fn a_jump_to_another_page_arrives_at_the_vcpus_own() {
    const CPUS: usize = 4;
    const VA: u64 = 0x4000_0000;
    const TABLES: u64 = 0x20_0000;
    const PAGES: u64 = 0x30_0000;
    let wrong = word(1);
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            meet(a, word(0), CPUS)?;
            a.mov(r14d, times(20_000))?;
            let (mut again, mut good) = (a.create_label(), a.create_label());
            a.set_label(&mut again)?;
            a.lea(ebx, dword_ptr(r14 + r15))?;
            a.and(ebx, CPUS as i32 - 1)?;
            a.mov(ecx, ebx)?;
            a.shl(ecx, 14)?;
            a.add(ecx, TABLES as i32)?;
            a.mov(cr3, rcx)?;
            a.call(VA)?;
            a.inc(ebx)?;
            a.imul_3(ebx, ebx, 0x11)?;
            a.cmp(eax, ebx)?;
            a.je(good)?;
            a.lock().inc(dword_ptr(wrong))?;
            a.set_label(&mut good)?;
            a.dec(r14d)?;
            a.jnz(again)?;
            finish(a, CPUS)
        });
        for space in 0..CPUS as u64 {
            let (table, code) = (TABLES + 0x4000 * space, PAGES + 0x2000 * space);
            g.word(table, (table + 0x1000) | 7);
            g.word(table + 0x1000, LARGE | 7);
            g.word(table + 0x1000 + 8, (table + 0x2000) | 7);
            g.word(table + 0x1000 + 0x18, DEVICES | 7);
            g.word(table + 0x2000, (table + 0x3000) | 7);
            let number = space as u32 + 1;
            let first = assemble(64, VA, |a| {
                a.mov(eax, number << 4)?;
                a.jmp(VA + 0x1000)
            });
            let second = assemble(64, VA + 0x1000, |a| {
                a.or(eax, number as i32)?;
                a.ret()
            });
            for (page, bytes) in [first, second].iter().enumerate() {
                let frame = code + 0x1000 * page as u64;
                g.word(table + 0x3000 + 8 * page as u64, frame | 7);
                g.ram.write(frame, bytes).expect("in RAM");
            }
        }
        g.run();
        assert_eq!(g.peek(wrong), 0, "{mode:?}");
    }
}

/// More code than the cache holds, run by all in different orders: blocks are made, linked, forgotten and evicted under each other.
#[test]
fn a_small_code_cache_is_shared() {
    const CPUS: usize = 4;
    const FUNCTIONS: u64 = 0x40_0000;
    const COUNT: u32 = 1 << 13;
    const SPACING: u64 = 256;
    let rounds = times(60_000);
    // Each changes the number it is given in its own way, and has a few blocks.
    let function = |n: u32| {
        assemble(64, FUNCTIONS + SPACING * u64::from(n), |a| {
            let (mut odd, mut end) = (a.create_label(), a.create_label());
            a.imul_3(eax, eax, (n * 2 + 0x9e37_0001) as i32)?;
            a.add(eax, n as i32)?;
            a.test(eax, 0x100)?;
            a.jnz(odd)?;
            a.xor(eax, (n ^ 0x55aa) as i32)?;
            a.jmp(end)?;
            a.set_label(&mut odd)?;
            a.rol(eax, n & 15 | 1)?;
            a.set_label(&mut end)?;
            a.ret()
        })
    };
    let model = |n: u32, mut x: u32| {
        x = x.wrapping_mul(n * 2 + 0x9e37_0001).wrapping_add(n);
        if x & 0x100 != 0 { x.rotate_left(n & 15 | 1) } else { x ^ n ^ 0x55aa }
    };
    let size = Size { cpus: CPUS, ram: 16 << 20, code_cache: 1 << 20 };
    for mode in modes() {
        let g = smp(mode, size, |a| {
            a.lea(ebx, dword_ptr(r15 + 1))?;
            a.mov(eax, ebx)?;
            a.mov(r14d, rounds)?;
            let mut again = a.create_label();
            a.set_label(&mut again)?;
            // Which function: from what the last one made.
            a.mov(ecx, eax)?;
            a.shr(ecx, 7)?;
            a.and(ecx, COUNT as i32 - 1)?;
            a.shl(ecx, SPACING.trailing_zeros())?;
            a.add(ecx, FUNCTIONS as i32)?;
            a.call(rcx)?;
            a.add(eax, ebx)?;
            a.dec(r14d)?;
            a.jnz(again)?;
            a.mov(dword_ptr(r15 * 4 + word(1) as i32), eax)?;
            finish(a, CPUS)
        });
        for n in 0..COUNT {
            let code = function(n);
            assert!(code.len() <= SPACING as usize);
            g.ram.write(FUNCTIONS + SPACING * u64::from(n), &code).expect("in RAM");
        }
        let ran = g.run();
        for cpu in 0..CPUS as u32 {
            let mut x = cpu + 1;
            for _ in 0..rounds {
                x = model(x >> 7 & (COUNT - 1), x).wrapping_add(cpu + 1);
            }
            assert_eq!(g.peek(word(1) + 4 * u64::from(cpu)) as u32, x, "{mode:?}, vCPU {cpu}");
        }
        if mode.engine == Engine::Translate {
            let evictions: u64 = (0..CPUS).map(|cpu| g.machine.counters(cpu).evictions).sum();
            assert!(evictions > 0, "{mode:?}: {:?}", ran.counters);
        }
    }
}

/// Who sees a time that another vCPU read doesn't read an earlier one: `rdtsc` and `rdtscp`, in either engine.
#[test]
fn the_tsc_is_one_clock() {
    const CPUS: usize = 4;
    let rounds = times(200_000);
    let (latest, wrong) = (word(1), word(2));
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            meet(a, word(0), CPUS)?;
            a.mov(r14d, rounds)?;
            let (mut again, mut good, mut retry, mut older) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
            a.set_label(&mut again)?;
            a.mov(rbx, qword_ptr(latest))?;
            a.lfence()?;
            now(a)?;
            a.cmp(rax, rbx)?;
            a.jae(good)?;
            a.lock().inc(dword_ptr(wrong))?;
            a.set_label(&mut good)?;
            // RDTSCP waits for the load before it, with no fence.
            let mut waited = a.create_label();
            a.mov(rbx, qword_ptr(latest))?;
            a.rdtscp()?;
            a.shl(rdx, 32)?;
            a.or(rax, rdx)?;
            a.cmp(rax, rbx)?;
            a.jae(waited)?;
            a.lock().inc(dword_ptr(wrong))?;
            a.set_label(&mut waited)?;
            a.rdtscp()?;
            a.shl(rdx, 32)?;
            a.or(rax, rdx)?;
            a.mov(rcx, rax)?;
            // The latest of all of them.
            a.mov(rax, qword_ptr(latest))?;
            a.set_label(&mut retry)?;
            a.cmp(rcx, rax)?;
            a.jbe(older)?;
            a.lock().cmpxchg(qword_ptr(latest), rcx)?;
            a.jne(retry)?;
            a.set_label(&mut older)?;
            a.dec(r14d)?;
            a.jnz(again)?;
            finish(a, CPUS)
        });
        g.run();
        assert_eq!(g.peek(wrong), 0, "{mode:?}");
    }
}

/// Each vCPU has a timer of its own, at its own pace, whether it runs or sleeps: the first two by the crystal's ticks, the others by the TSC.
#[test]
fn every_vcpu_has_its_own_timer() {
    const CPUS: usize = 4;
    const TICKS: i32 = 20;
    // By the deadline, about a millisecond, and more for each vCPU; by the crystal of 1 MHz, 20 ms and more.
    let step = tsc_hz() / 1000;
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            let (mut handler, mut over, mut deadline) = (a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            // Each has its own vector's number in r12; another's would show.
            a.set_label(&mut handler)?;
            a.push(rax)?;
            a.push(rdx)?;
            a.push(rcx)?;
            now(a)?;
            // Not before its time.
            a.mov(rcx, rax)?;
            a.sub(rcx, rbx)?;
            a.cmp(rcx, r12)?;
            let mut late = a.create_label();
            a.jae(late)?;
            a.lock().inc(dword_ptr(word(2)))?;
            a.set_label(&mut late)?;
            a.mov(rbx, rax)?;
            a.inc(r13d)?;
            // The next, for those that say when.
            a.test(r15d, 2)?;
            let mut end = a.create_label();
            a.jz(end)?;
            a.add(rax, r12)?;
            a.mov(rdx, rax)?;
            a.shr(rdx, 32)?;
            a.mov(ecx, 0x6e0)?;
            a.wrmsr()?;
            a.set_label(&mut end)?;
            eoi(a)?;
            a.pop(rcx)?;
            a.pop(rdx)?;
            a.pop(rax)?;
            a.iretq()?;
            a.set_label(&mut over)?;
            a.xor(r13d, r13d)?;
            a.test(r15, r15)?;
            let mut ready = a.create_label();
            a.jnz(ready)?;
            gate(a, 0x40, handler, 0)?;
            a.set_label(&mut ready)?;
            meet(a, word(0), CPUS)?;
            // r12: how many counts of the TSC at least lie between two.
            a.lea(eax, dword_ptr(r15 + 2))?;
            a.mov(r12, step)?;
            a.imul_2(r12, rax)?;
            now(a)?;
            a.mov(rbx, rax)?;
            a.test(r15d, 2)?;
            a.jnz(deadline)?;
            // Periodic: the interval may be measured shorter when the one before was late, so nothing is asked of it.
            a.mov(dword_ptr(rsi + 0x3e0), 0xb)?;
            a.mov(dword_ptr(rsi + 0x320), 1 << 17 | 0x40)?;
            a.lea(eax, dword_ptr(r15 + 2))?;
            a.imul_3(eax, eax, 10_000)?;
            a.xor(r12d, r12d)?;
            a.mov(dword_ptr(rsi + 0x380), eax)?;
            let mut run = a.create_label();
            a.jmp(run)?;
            a.set_label(&mut deadline)?;
            a.mov(dword_ptr(rsi + 0x320), 2 << 17 | 0x40)?;
            a.add(rax, r12)?;
            a.mov(rdx, rax)?;
            a.shr(rdx, 32)?;
            a.mov(ecx, 0x6e0)?;
            a.wrmsr()?;
            a.set_label(&mut run)?;
            a.nop()?;
            let (mut wait, mut halt, mut done) = (a.create_label(), a.create_label(), a.create_label());
            a.set_label(&mut wait)?;
            a.cli()?;
            a.cmp(r13d, TICKS)?;
            a.jae(done)?;
            a.test(r15d, 1)?;
            a.jnz(halt)?;
            a.sti()?;
            a.nop()?;
            a.jmp(wait)?;
            a.set_label(&mut halt)?;
            a.sti()?;
            a.hlt()?;
            a.jmp(wait)?;
            a.set_label(&mut done)?;
            // Off, and nobody else's timer disturbs it.
            a.mov(dword_ptr(rsi + 0x320), 1 << 16)?;
            a.mov(dword_ptr(r15 * 4 + word(1) as i32), r13d)?;
            finish(a, CPUS)
        });
        g.run();
        assert_eq!(g.peek(word(2)), 0, "{mode:?}: early");
        for cpu in 0..CPUS as u64 {
            // One more, if two were due when it last let them in.
            let ticks = g.peek(word(1) + 4 * cpu) as i32;
            assert!((TICKS..=TICKS + 1).contains(&ticks), "{ticks} for vCPU {cpu}, {mode:?}");
        }
    }
}

/// A lock handed round by its tickets, with four times as many vCPUs as there may be CPUs: whoever waits says `pause`, and the one whose turn it is has to
/// get a CPU.
#[test]
fn a_ticket_lock_with_more_vcpus_than_cpus() {
    const CPUS: usize = 16;
    let rounds = times(500);
    let (next, serving, value) = (word(1), word(2), word(3));
    for mode in modes() {
        let g = smp(mode, Size::cpus(CPUS), |a| {
            meet(a, word(0), CPUS)?;
            a.mov(r14d, rounds)?;
            let (mut again, mut wait, mut mine) = (a.create_label(), a.create_label(), a.create_label());
            a.set_label(&mut again)?;
            a.mov(eax, 1)?;
            a.lock().xadd(dword_ptr(next), eax)?;
            a.set_label(&mut wait)?;
            a.cmp(dword_ptr(serving), eax)?;
            a.je(mine)?;
            a.pause()?;
            a.jmp(wait)?;
            a.set_label(&mut mine)?;
            a.inc(qword_ptr(value))?;
            a.inc(dword_ptr(serving))?;
            a.dec(r14d)?;
            a.jnz(again)?;
            finish(a, CPUS)
        });
        g.run();
        assert_eq!(g.peek(value), u64::from(rounds) * CPUS as u64, "{mode:?}");
        let yields: u64 = (0..CPUS).map(|cpu| g.machine.counters(cpu).yields).sum();
        assert!(yields > 0, "{mode:?}");
    }
}
