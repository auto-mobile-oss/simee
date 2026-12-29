//! A guest whose exception handler raises the same exception again, for ever. That is the guest's own affair, but its vCPU still has
//! to hear what others want of it: a stop, an INIT, an interrupt where those are let in, and the end of code that somebody else changed
//! or that the code cache gives up.

mod rig;

use std::sync::Arc;
use std::time::{Duration, Instant};

use emu_hvf::{GuestRam, RamRange};
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{End, Engine, Message};

/// The vCPU's own descriptor table, with a TSS that names a stack for the handler: each exception starts on it anew, where
/// it would otherwise go down through all of memory.
const TABLES: u64 = 0x9000;
const POINTER: u64 = 0x9100;
const TASK: u64 = 0x9200;
const HANDLER_STACK: u64 = 0xb000;
const HANDLER: u64 = 0x12_0000;
const INTERRUPTS: u64 = 0x12_1000;
/// `mov eax, n; ret`, which the guest changes, and one that the host says it changed.
const CHANGED: u64 = 0x1a_0000;
const TOUCHED: u64 = 0x1a_1000;
/// Nothing is mapped there.
const NOWHERE: u64 = 0x2_0000_0000;
/// Where the host's memory comes and goes.
const WINDOW: u64 = 0x1000_0000;
/// More code than the cache holds.
const FUNCTIONS: u64 = 0x40_0000;
const COUNT: u64 = 1 << 13;
const SPACING: u64 = 256;

/// The interrupts of the host and of the other vCPU, and how many of each were answered.
const HOSTS: u8 = 0x41;
const OTHERS: u8 = 0x42;
const ANSWERS: [(u8, u64); 2] = [(HOSTS, word(1)), (OTHERS, word(2))];
/// How often the vCPU went into its loop, how often the handler ran where it counts, and what the other vCPU found wrong.
const STARTS: u64 = word(3);
const TURNS: u64 = word(4);
const WRONG: u64 = word(5);
const ROUNDS: u32 = 64;

/// What the handler does.
#[derive(Clone, Copy, Debug)]
enum Handler {
    /// UD2 is its first instruction.
    Undefined,
    /// It counts before that.
    Counts,
    /// It counts, and reads where nothing is.
    Reads,
    /// It isn't there itself, so the page fault is that of its own first byte.
    Missing,
}

impl Handler {
    fn vector(self) -> u64 {
        match self {
            Handler::Undefined | Handler::Counts => 6,
            Handler::Reads | Handler::Missing => 14,
        }
    }

    fn counts(self) -> bool {
        matches!(self, Handler::Counts | Handler::Reads)
    }

    fn fault(self, a: &mut CodeAssembler) -> Result<(), IcedError> {
        if self.vector() == 6 {
            return a.ud2();
        }
        a.mov(rcx, NOWHERE)?;
        a.mov(al, byte_ptr(rcx))
    }
}

/// An IDT entry: a trap gate leaves interrupts as they were, and `stack` is the TSS's or 0.
fn entry(g: &Guest, vector: u64, to: u64, trap: bool, stack: u64) {
    let kind = if trap { 0x8f } else { 0x8e };
    g.word(IDT + 16 * vector, to & 0xffff | u64::from(KCODE) << 16 | stack << 32 | kind << 40 | (to >> 16 & 0xffff) << 48);
    g.word(IDT + 16 * vector + 8, to >> 32);
}

fn guest(mode: Mode, cpus: usize, handler: Handler, interrupts: bool) -> Guest {
    let size = Size { cpus, ram: 16 << 20, code_cache: 1 << 20 };
    let g = smp(mode, size, |a| {
        let mut other = a.create_label();
        a.cmp(r15d, cpus as i32 - 1)?;
        a.jne(other)?;
        // An INIT starts it again, and LTR wants a TSS that isn't busy.
        a.mov(dword_ptr(TABLES + 0x34), 0x8900)?;
        a.lgdt(tbyte_ptr(POINTER))?;
        a.mov(eax, 0x30)?;
        a.ltr(ax)?;
        a.mov(rcx, TOUCHED)?;
        a.call(rcx)?;
        a.lock().inc(dword_ptr(STARTS))?;
        if interrupts {
            a.sti()?;
        }
        handler.fault(a)?;

        a.set_label(&mut other)?;
        let (mut round, mut call, mut good) = (a.create_label(), a.create_label(), a.create_label());
        a.mov(r12, FUNCTIONS)?;
        wait_for(a, STARTS, 1)?;
        a.mov(r14d, 1)?;
        a.set_label(&mut round)?;
        a.mov(dword_ptr(CHANGED + 1), r14d)?;
        a.mov(rcx, CHANGED)?;
        a.call(rcx)?;
        a.cmp(eax, r14d)?;
        a.je(good)?;
        a.inc(dword_ptr(WRONG))?;
        a.set_label(&mut good)?;
        a.mov(rcx, TOUCHED)?;
        a.call(rcx)?;
        // Over the end of a line: every other vCPU has to stop for it.
        a.lock().inc(qword_ptr(word(8) + 60))?;
        a.mov(r13d, (COUNT / u64::from(ROUNDS)) as u32)?;
        a.set_label(&mut call)?;
        a.call(r12)?;
        a.add(r12, SPACING as i32)?;
        a.dec(r13d)?;
        a.jnz(call)?;
        if interrupts {
            icr(a, 1 << 24, 0x4000 | u32::from(OTHERS))?;
            let mut wait = a.create_label();
            a.set_label(&mut wait)?;
            a.pause()?;
            a.cmp(dword_ptr(ANSWERS[1].1), r14d)?;
            a.jb(wait)?;
        }
        a.inc(r14d)?;
        a.cmp(r14d, ROUNDS)?;
        a.jbe(round)?;
        icr(a, 1 << 24, 0xc500)?;
        icr(a, 1 << 24, 0x4600 | u32::from(START_PAGE))?;
        wait_for(a, STARTS, 2)?;
        say(a, r15d)?;
        let mut here = a.create_label();
        a.set_label(&mut here)?;
        a.pause()?;
        a.jmp(here)
    });

    for i in 0..6 {
        g.word(TABLES + 8 * i, g.peek(GDT + 8 * i));
    }
    g.word(TABLES + 0x30, 0x0000_8900_0000_0067 | TASK << 16);
    g.word(POINTER, 0x3f | TABLES << 16);
    g.word(TASK + 0x24, HANDLER_STACK);

    let code = assemble(64, HANDLER, |a| {
        if handler.counts() {
            a.inc(dword_ptr(TURNS))?;
        }
        handler.fault(a)
    });
    g.ram.write(HANDLER, &code).expect("in RAM");
    entry(&g, handler.vector(), if matches!(handler, Handler::Missing) { NOWHERE } else { HANDLER }, true, 1);
    for (n, (vector, answers)) in ANSWERS.into_iter().enumerate() {
        let at = INTERRUPTS + 0x100 * n as u64;
        let code = assemble(64, at, |a| {
            a.push(rax)?;
            a.inc(dword_ptr(answers))?;
            a.mov(eax, APIC as u32)?;
            a.mov(dword_ptr(rax + 0xb0), 0)?;
            a.pop(rax)?;
            a.iretq()
        });
        g.ram.write(at, &code).expect("in RAM");
        entry(&g, vector.into(), at, false, 0);
    }
    for at in [CHANGED, TOUCHED] {
        g.ram.write(at, &[0xb8, 0, 0, 0, 0, 0xc3]).expect("in RAM");
    }
    for n in 0..COUNT {
        let at = FUNCTIONS + SPACING * n;
        let code = assemble(64, at, |a| {
            let mut end = a.create_label();
            a.imul_3(eax, eax, n as i32 * 2 + 0x1_0001)?;
            a.test(eax, 0x100)?;
            a.jnz(end)?;
            a.xor(eax, n as i32)?;
            a.set_label(&mut end)?;
            a.ret()
        });
        g.ram.write(at, &code).expect("in RAM");
    }
    g
}

/// Waits for the guest, but not for one that never answers: the vCPUs are stopped then, and the test fails.
fn until(what: &str, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_micros(20));
    }
}

fn everybody_gets_through(cpus: usize, interrupts: bool) {
    let looping = cpus - 1;
    for mode in modes().into_iter().filter(|m| cpus > 1 || !m.mixed) {
        for handler in [Handler::Undefined, Handler::Counts, Handler::Reads, Handler::Missing] {
            let what = format!("{mode:?}, {cpus} vCPUs, {handler:?}, interrupts {interrupts}");
            let g = guest(mode, cpus, handler, interrupts);
            let began = Instant::now();
            let ran = g.run_beside(|| {
                until("it starts", || g.peek(STARTS) != 0);
                for n in 1..=20 {
                    // Both wait until the vCPU was outside.
                    let ram = Arc::new(GuestRam::new(0, 1 << 16).expect("RAM"));
                    g.machine.map_host(Arc::new(RamRange::new(ram, 0, 1 << 16).expect("in RAM")), WINDOW).expect("nothing is there");
                    g.machine.unmap_host(WINDOW, 1 << 16).expect("mapped");
                    g.machine.ram_written(TOUCHED, 6);
                    if interrupts {
                        let message = Message { vector: HOSTS, dest: looping as u8, logical: false, delivery: 0, level: false };
                        // While it waits for a startup IPI nobody takes one.
                        until("somebody takes an interrupt", || g.machine.interrupt(message));
                        if cpus == 1 {
                            until("an interrupt is answered", || g.peek(ANSWERS[0].1) >= n);
                        }
                    }
                    if handler.counts() {
                        let turns = g.peek(TURNS) as u32;
                        until("it goes on", || g.peek(TURNS) as u32 != turns);
                    }
                }
                if cpus > 1 {
                    until("the other vCPU gets its work done", || !g.ports.said.lock().expect("no panic").is_empty());
                }
                g.machine.stop();
            });
            println!("{what}: {:?}", began.elapsed());
            assert_eq!(ran.ends, vec![End::Stopped; cpus], "{what}");
            assert_eq!(g.peek(WRONG), 0, "{what}: it ran code from before the change");
            if cpus > 1 {
                assert_eq!(g.peek(STARTS), 2, "{what}: once, and once after the INIT");
                if mode.engine == Engine::Translate {
                    let evictions = g.machine.counters(0).evictions;
                    assert!(evictions > 0, "{what}: {evictions} evictions");
                }
            }
        }
    }
}

#[test]
fn a_vcpu_that_only_faults_is_stopped() {
    everybody_gets_through(1, false);
}

#[test]
fn a_vcpu_that_only_faults_is_interrupted() {
    everybody_gets_through(1, true);
}

#[test]
fn another_vcpu_changes_code_beside_one_that_only_faults() {
    everybody_gets_through(2, false);
}

#[test]
fn another_vcpu_interrupts_one_that_only_faults() {
    everybody_gets_through(2, true);
}
