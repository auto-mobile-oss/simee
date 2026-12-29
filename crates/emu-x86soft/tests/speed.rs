//! What the engines cost. Run in release: `cargo test --release -p simee-emu-x86soft --test speed -- --ignored --nocapture`.
//! Each guest times itself with its TSC and says the ticks by 256.

mod rig;

use iced_x86::IcedError;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Counters, Engine, tsc_hz};

const STAR: u32 = 0xc000_0081;
const LSTAR: u32 = 0xc000_0082;
const FMASK: u32 = 0xc000_0084;

fn rounds(engine: Engine, interpret: u32, translate: u32) -> u32 {
    if engine == Engine::Interpret { interpret } else { translate }
}

/// Runs `body` in a loop over r15, and answers the nanoseconds a round took: the best of three.
fn time(
    engine: Engine,
    rounds: u32,
    prepare: impl Fn(&Guest),
    before: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>,
    body: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>,
) -> (f64, Counters) {
    time_in(rig::Size::default(), engine, rounds, prepare, before, body)
}

/// The same in a guest of another size.
fn time_in(
    size: rig::Size,
    engine: Engine,
    rounds: u32,
    prepare: impl Fn(&Guest),
    before: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>,
    body: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>,
) -> (f64, Counters) {
    let code = assemble(64, CODE, |a| {
        before(a)?;
        // Once to have it translated.
        for count in [rounds / 50 + 1, rounds] {
            a.rdtsc()?;
            a.shl(rdx, 32)?;
            a.or(rax, rdx)?;
            a.mov(r14, rax)?;
            a.mov(r15d, count)?;
            let mut again = a.create_label();
            a.set_label(&mut again)?;
            body(a)?;
            a.dec(r15)?;
            a.jnz(again)?;
        }
        a.rdtsc()?;
        a.shl(rdx, 32)?;
        a.or(rax, rdx)?;
        a.sub(rax, r14)?;
        a.shr(rax, 8)?;
        rig::say(a, eax)?;
        exit(a)
    });
    let runs = (0..3).map(|_| {
        let guest = Guest::with(engine, size, &code);
        prepare(&guest);
        let ran = guest.run();
        (f64::from(ran.said[0]) * 256.0 / tsc_hz() as f64 * 1e9 / f64::from(rounds), ran.counters)
    });
    runs.min_by(|a, b| a.0.total_cmp(&b.0)).expect("three")
}

/// Arithmetic, memory, branches and a call: 24 instructions a round.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_plain_code() {
    for engine in engines() {
        let (ns, _) = time(
            engine,
            rounds(engine, 300_000, 20_000_000),
            |_| (),
            |a| a.mov(r12, 0x20_0000u64),
            |a| {
                let (mut over, mut f) = (a.create_label(), a.create_label());
                for i in 0..4 {
                    a.mov(rax, qword_ptr(r12 + 64 * i))?;
                    a.add(rax, r15)?;
                    a.lea(rcx, qword_ptr(rax + rax * 2 + 7))?;
                    a.mov(qword_ptr(r12 + 64 * i + 8), rcx)?;
                }
                a.cmp(rax, rcx)?;
                a.je(f)?;
                a.call(f)?;
                a.jmp(over)?;
                a.set_label(&mut f)?;
                a.ret()?;
                a.set_label(&mut over)?;
                a.nop()
            },
        );
        println!("{engine:?}: {:.0} M instructions/s ({ns:.2} ns for 24)", 24e3 / ns);
    }
}

/// Accesses near each other off one register, for which one look at the TLB is enough, and what a function does with the stack.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_accesses_near_each_other() {
    type Body = fn(&mut CodeAssembler) -> Result<(), IcedError>;
    let all: [(&str, Body); 5] = [
        ("8 loads off one register", |a| (0..8).try_for_each(|i| a.mov(rax, qword_ptr(r12 + 8 * i)))),
        ("2 loads off one register", |a| (0..2).try_for_each(|i| a.mov(rax, qword_ptr(r12 + 8 * i)))),
        ("4 loads and 4 stores off one register", |a| {
            (0..4).try_for_each(|i| {
                a.mov(rax, qword_ptr(r12 + 16 * i))?;
                a.mov(qword_ptr(r12 + 16 * i + 8), rax)
            })
        }),
        ("4 loads, each address from the one before, and the field beside it", |a| {
            a.mov(rbx, r12)?;
            (0..4).try_for_each(|_| {
                a.mov(rax, qword_ptr(rbx + 8))?;
                a.mov(rbx, qword_ptr(rbx))
            })
        }),
        ("a call that saves 5 registers and has 4 locals", |a| {
            let (mut over, mut f) = (a.create_label(), a.create_label());
            a.call(f)?;
            a.jmp(over)?;
            a.set_label(&mut f)?;
            let saved = [rbx, rbp, r13, r14, r8];
            saved.into_iter().try_for_each(|r| a.push(r))?;
            a.sub(rsp, 40)?;
            (0..4).try_for_each(|i| a.mov(qword_ptr(rsp + 8 * i), rax))?;
            (0..4).try_for_each(|i| a.add(rax, qword_ptr(rsp + 8 * i)))?;
            a.add(rsp, 40)?;
            saved.into_iter().rev().try_for_each(|r| a.pop(r))?;
            a.ret()?;
            a.set_label(&mut over)?;
            a.nop()
        }),
    ];
    for engine in engines() {
        for (what, body) in all {
            // [r12] has its own address, for the loads that follow one another.
            let start: Body = |a| {
                a.mov(r12, 0x20_0000u64)?;
                a.mov(qword_ptr(r12), r12)
            };
            // The stack is the kernel's alone, as a kernel has it: one that a user could reach isn't kept.
            let own = |g: &Guest| g.word(TABLE + 8 * ((CODE >> 12) - 1), (CODE - 0x1000) | 3);
            let (ns, _) = time(engine, rounds(engine, 100_000, 10_000_000), own, start, body);
            println!("{engine:?}: {ns:.2} ns for {what}");
        }
    }
}

/// Calls through a register of functions in the same 64 bytes, which are one line of the jump cache: in order, at random, and after others
/// have filled the line.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_calls_into_one_line() {
    const ORDER: u64 = 0x20_0000;
    const FUNCTIONS: u64 = 0x21_0000;
    let near = |apart: u64, n: u64| (0..n).map(|i| i * apart).collect::<Vec<u64>>();
    for (what, starts) in [
        ("1", near(1, 1)),
        ("2 in 16 bytes", near(5, 2)),
        ("4 in 16 bytes", near(4, 4)),
        ("2 of 16 bytes each", near(16, 2)),
        ("4 of 16 bytes each", near(16, 4)),
        ("5", vec![0, 5, 16, 32, 48]),
        ("6", vec![0, 5, 16, 21, 32, 48]),
        ("8", near(8, 8)),
    ] {
        for (order, random, others) in [("in order", false, false), ("at random", true, false), ("in order, behind others", false, true)] {
            let prepare = |g: &Guest| {
                g.ram.write(FUNCTIONS, &[0xc3; 4096]).expect("in RAM");
                let mut x = 0x1234_5677u32;
                for i in 0..4096 {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    let which = if random { x as usize } else { i };
                    g.word(ORDER + 8 * i as u64, FUNCTIONS + starts[which % starts.len()]);
                }
            };
            let before = |a: &mut CodeAssembler| {
                if others {
                    for i in [1, 17, 33, 49] {
                        a.mov(rax, FUNCTIONS + i)?;
                        a.call(rax)?;
                    }
                }
                a.mov(r12, ORDER)?;
                a.xor(ebx, ebx)
            };
            let body = |a: &mut CodeAssembler| {
                a.mov(rax, qword_ptr(r12 + rbx))?;
                a.add(ebx, 8)?;
                a.and(ebx, 0x7ff8)?;
                a.call(rax)
            };
            let (ns, counters) = time(Engine::Translate, 4_000_000, prepare, before, body);
            println!("{what}, {order}: {ns:.1} ns a call, {} lookups", counters.lookups);
        }
    }
}

/// Calls of two or three functions in turns, each in a page of its own: pages whose numbers have places of their own, and ones that share a
/// place, as busy pages of a program and a library do in about one of 20 processes of Android's shell (#4840).
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_calls_between_pages_that_share_a_place() {
    const ORDER: u64 = 0x20_0000;
    const FUNCTIONS: u64 = 0x21_0000;
    // The tables for the 2 MiB from `ALSO` + 2 MiB on.
    const TABLES: u64 = 0x22_0000;
    // 4,096 pages are 16 MiB, so an address and the same one behind these have the same place.
    const ALSO: u64 = 0x4000_0000;
    const THIRD: u64 = ALSO + (16 << 20);
    for (what, starts) in [
        ("2 places", vec![FUNCTIONS, ALSO + FUNCTIONS + 0x1000]),
        ("1 place, 2 pages", vec![FUNCTIONS, ALSO + FUNCTIONS]),
        ("3 places", vec![FUNCTIONS, ALSO + FUNCTIONS + 0x1000, THIRD + FUNCTIONS + 0x2000]),
        ("1 place, 3 pages", vec![FUNCTIONS, ALSO + FUNCTIONS, THIRD + FUNCTIONS]),
    ] {
        let prepare = |g: &Guest| {
            g.ram.write(FUNCTIONS, &[0xc3; 3 * 4096]).expect("in RAM");
            g.word(LARGE - 0x1000 + 8, TABLES | 3);
            for from in [ALSO, THIRD] {
                g.word(TABLES + 8 * ((from + FUNCTIONS) >> 21 & 511), (TABLES + 0x1000) | 3);
            }
            for i in 0..3 {
                g.word(TABLES + 0x1000 + 8 * ((FUNCTIONS >> 12 & 511) + i), (FUNCTIONS + 0x1000 * i) | 0x63);
            }
            for i in 0..4095 {
                g.word(ORDER + 8 * i, starts[i as usize % starts.len()]);
            }
        };
        let before = |a: &mut CodeAssembler| {
            a.mov(r12, ORDER)?;
            a.xor(ebx, ebx)
        };
        let body = |a: &mut CodeAssembler| {
            a.mov(rax, qword_ptr(r12 + rbx))?;
            a.add(ebx, 8)?;
            a.and(ebx, 0x3ff8)?;
            a.call(rax)
        };
        let (ns, counters) = time(Engine::Translate, 4_000_000, prepare, before, body);
        println!("{what}: {ns:.1} ns a call, {} lookups", counters.lookups);
    }
}

/// One access to each of more pages than either TLB holds, less the same loop over few of them.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_a_miss_with_a_walk() {
    // 64 MiB of addresses at 1 GiB, 16384 pages, over the RAM from 3 MiB on; the tables are at 2 MiB.
    const TABLES: u64 = 0x20_0000;
    const PAGES: u32 = 32 * 512;
    let prepare = |g: &Guest| {
        g.word(LARGE - 0x1000 + 8, TABLES | 7);
        for n in 0..32 {
            let table = TABLES + 0x1000 * (n + 1);
            g.word(TABLES + 8 * n, table | 7);
            for i in 0..512 {
                g.word(table + 8 * i, (0x30_0000 + ((n * 512 + i) << 12) % (RAM - 0x30_0000)) | 0x67);
            }
        }
    };
    for engine in engines() {
        let of = |mask: i32| {
            let rounds = rounds(engine, 400_000, 4_000_000);
            time(
                engine,
                rounds,
                prepare,
                |a| {
                    a.mov(r12, 0x4000_0000u64)?;
                    a.xor(ebx, ebx)
                },
                |a| {
                    a.mov(rax, qword_ptr(r12 + rbx))?;
                    a.add(ebx, 0x1000)?;
                    a.and(ebx, mask)
                },
            )
        };
        let ((all, counters), (few, _)) = (of((PAGES as i32 - 1) << 12), of(15 << 12));
        println!("{engine:?}: {:.1} ns for a miss with a walk ({all:.1} less {few:.1}), {counters:?}", all - few);
    }
}

/// SYSCALL, SWAPGS twice and SYSRET, and nothing else but the loop.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_a_null_system_call() {
    for engine in engines() {
        let before = |a: &mut CodeAssembler| {
            let (mut over, mut handler, mut user) = (a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            a.set_label(&mut handler)?;
            a.swapgs()?;
            a.swapgs()?;
            a.sysretq()?;
            a.set_label(&mut over)?;
            wrmsr(a, STAR, u64::from(UDATA - 0xb) << 48 | u64::from(KCODE) << 32)?;
            a.lea(rbx, qword_ptr(handler))?;
            a.mov(ecx, LSTAR)?;
            a.mov(eax, ebx)?;
            a.xor(edx, edx)?;
            a.wrmsr()?;
            // IF and AC, as every kernel has them that may use SMAP.
            wrmsr(a, FMASK, 0x4_0200)?;
            // To user mode, which may use ports: IOPL is 3.
            a.lea(rax, qword_ptr(user))?;
            a.push(i32::from(UDATA))?;
            a.push(CODE as i32)?;
            a.push(0x3002)?;
            a.push(i32::from(UCODE))?;
            a.push(rax)?;
            a.iretq()?;
            a.set_label(&mut user)?;
            a.nop()
        };
        let (ns, counters) = time(engine, rounds(engine, 200_000, 2_000_000), |_| (), before, |a| a.syscall());
        println!("{engine:?}: {ns:.0} ns for a system call, {counters:?}");
    }
}

/// `spin_lock_irqsave` and its other half, without the lock.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_interrupts_off_and_on() {
    for engine in engines() {
        let body = |a: &mut CodeAssembler| {
            a.pushfq()?;
            a.pop(rbx)?;
            a.cli()?;
            a.sti()?;
            a.nop()
        };
        let (ns, _) = time(engine, rounds(engine, 200_000, 4_000_000), |_| (), |_| Ok(()), body);
        println!("{engine:?}: {ns:.1} ns for pushfq, cli and sti");
    }
}

/// What a kernel and a C library do most of what else isn't arithmetic: a copied page, a few bytes, a clock, a critical section and
/// bits in memory.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_what_a_kernel_does() {
    type Body = fn(&mut CodeAssembler) -> Result<(), IcedError>;
    let all: [(&str, Body); 7] = [
        ("a page copied by rep movsq", |a| {
            a.mov(rsi, 0x20_0000u64)?;
            a.mov(rdi, 0x20_8000u64)?;
            a.mov(ecx, 512)?;
            a.rep().movsq()
        }),
        ("7 bytes copied by rep movsb", |a| {
            a.mov(rsi, 0x20_0000u64)?;
            a.mov(rdi, 0x20_8000u64)?;
            a.mov(ecx, 7)?;
            a.rep().movsb()
        }),
        ("7 bytes compared by repe cmpsb", |a| {
            a.mov(rsi, 0x20_0000u64)?;
            a.mov(rdi, 0x20_8000u64)?;
            a.mov(ecx, 7)?;
            a.repe().cmpsb()
        }),
        ("512 qwords scanned by repne scasq", |a| {
            a.mov(rdi, 0x20_0000u64)?;
            a.mov(rax, -1i64 as u64)?;
            a.mov(ecx, 512)?;
            a.repne().scasq()
        }),
        ("rdtsc", |a| a.rdtsc()),
        ("pushfq, cli and popfq", |a| {
            a.pushfq()?;
            a.cli()?;
            a.popfq()
        }),
        ("bts and btr in memory by a register", |a| {
            a.mov(rsi, 0x20_0000u64)?;
            a.mov(eax, 77)?;
            a.bts(qword_ptr(rsi), rax)?;
            a.btr(qword_ptr(rsi), rax)
        }),
    ];
    for engine in engines() {
        for (what, body) in all {
            let (ns, _) = time(engine, rounds(engine, 50_000, 1_000_000), |_| (), |_| Ok(()), body);
            println!("{engine:?}: {ns:.1} ns for {what}");
        }
    }
}

/// What the interpreter's part of a call into it costs from translated code: CPUID, which no block has.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_one_interpreted_instruction() {
    for engine in engines() {
        let (ns, _) = time(engine, rounds(engine, 200_000, 2_000_000), |_| (), |_| Ok(()), |a| a.cpuid());
        println!("{engine:?}: {ns:.0} ns for a cpuid");
    }
}

/// The TSC's counts that a guest left in a word, as nanoseconds.
fn ns(guest: &Guest, at: u64) -> f64 {
    guest.peek(at) as f64 / tsc_hz() as f64 * 1e9
}

/// An IPI from the write of the ICR, through the APIC's page or an MSR, to the first instruction of the handler of a vCPU that runs a loop,
/// and of one in `hlt`; the TSC is one for both. Then what is each vCPU's own part: the instruction that sends, and the time between the
/// last instruction of the program and the first of the handler. The answer comes back through memory.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_an_ipi() {
    const VECTOR: u8 = 0x51;
    let (sent, sum, count, least, sends, takes) = (word(1), word(2), word(3), word(4), word(5), word(6));
    for (engine, halted, x2) in engines().into_iter().flat_map(|e| [(e, false, false), (e, false, true), (e, true, true)]) {
        let rounds = 100_000;
        let g = smp(Mode { engine, mixed: false }, Size::cpus(2), |a| {
            let (mut handler, mut over, mut other, mut again) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            a.set_label(&mut handler)?;
            // rbx has the program's last look at the time.
            a.push(rax)?;
            a.push(rcx)?;
            a.push(rdx)?;
            now(a)?;
            a.mov(rcx, rax)?;
            a.sub(rcx, rbx)?;
            a.add(qword_ptr(takes), rcx)?;
            a.sub(rax, qword_ptr(sent))?;
            a.add(qword_ptr(sum), rax)?;
            a.cmp(rax, qword_ptr(least))?;
            let mut more = a.create_label();
            a.jae(more)?;
            a.mov(qword_ptr(least), rax)?;
            a.set_label(&mut more)?;
            if x2 {
                wrmsr(a, 0x80b, 0)?
            } else {
                eoi(a)?
            }
            a.inc(dword_ptr(count))?;
            a.pop(rdx)?;
            a.pop(rcx)?;
            a.pop(rax)?;
            a.iretq()?;
            a.set_label(&mut over)?;
            if x2 {
                a.mov(ecx, 0x1b)?;
                a.rdmsr()?;
                a.or(eax, 0x400)?;
                a.wrmsr()?;
            } else {
                a.mov(dword_ptr(rsi + 0x310), 1 << 24)?;
            }
            a.test(r15, r15)?;
            a.jnz(other)?;
            gate(a, VECTOR, handler, 0)?;
            a.mov(qword_ptr(least), -1)?;
            a.xor(r14d, r14d)?;
            meet(a, word(0), 2)?;
            a.set_label(&mut again)?;
            // It is back in its loop, or asleep, by then.
            let mut turn = a.create_label();
            now(a)?;
            a.lea(rcx, qword_ptr(rax + if halted { 200_000 } else { 5_000 }))?;
            a.set_label(&mut turn)?;
            now(a)?;
            a.cmp(rax, rcx)?;
            a.jb(turn)?;
            if x2 {
                now(a)?;
                a.mov(qword_ptr(sent), rax)?;
                wrmsr(a, 0x830, 1 << 32 | 0x4000 | u64::from(VECTOR))?;
            } else {
                now(a)?;
                a.mov(qword_ptr(sent), rax)?;
                a.mov(dword_ptr(rsi + 0x300), 0x4000 | i32::from(VECTOR))?;
            }
            now(a)?;
            a.sub(rax, qword_ptr(sent))?;
            a.add(qword_ptr(sends), rax)?;
            a.inc(r14d)?;
            wait_for_register(a, count)?;
            a.cmp(r14d, if halted { rounds / 10 } else { rounds })?;
            a.jb(again)?;
            exit(a)?;
            a.set_label(&mut other)?;
            meet(a, word(0), 2)?;
            now(a)?;
            a.mov(rbx, rax)?;
            a.sti()?;
            let mut here = a.create_label();
            a.set_label(&mut here)?;
            if halted {
                a.hlt()?;
            } else {
                now(a)?;
                a.mov(rbx, rax)?;
            }
            a.jmp(here)
        });
        g.run();
        let all = f64::from(g.peek(count) as u32);
        let what = if halted { "in hlt" } else { "that runs" };
        let how = if x2 { "x2APIC" } else { "xAPIC" };
        println!("{engine:?}, {how}: an IPI to a vCPU {what} takes {:.0} ns, {:.0} at least", ns(&g, sum) / all, ns(&g, least));
        if !halted {
            println!("  the sender's instruction {:.0} ns, and the program stops for {:.0}", ns(&g, sends) / all, ns(&g, takes) / all);
        }
    }
}

/// Waits until the 32 bits at `at` are r14d.
fn wait_for_register(a: &mut CodeAssembler, at: u64) -> Result<(), IcedError> {
    let mut wait = a.create_label();
    a.set_label(&mut wait)?;
    a.cmp(dword_ptr(at), r14d)?;
    a.jne(wait)
}

/// What the machine uses while every vCPU is in `hlt`: with no timer, and with one at 100 Hz each.
#[test]
#[ignore = "a measurement: run it in release"]
#[cfg(target_os = "linux")]
fn speed_idle() {
    use std::time::{Duration, Instant};

    const FOR: Duration = Duration::from_secs(5);
    for (engine, ticks) in engines().into_iter().flat_map(|e| [(e, false), (e, true)]) {
        let g = smp(Mode { engine, mixed: false }, Size::cpus(4), |a| {
            let (mut handler, mut over, mut ready, mut here) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
            a.jmp(over)?;
            a.set_label(&mut handler)?;
            a.lock().inc(dword_ptr(word(1)))?;
            eoi(a)?;
            a.iretq()?;
            a.set_label(&mut over)?;
            a.test(r15, r15)?;
            a.jnz(ready)?;
            gate(a, 0x40, handler, 0)?;
            a.set_label(&mut ready)?;
            meet(a, word(0), 4)?;
            if ticks {
                // By 1, periodic, at the crystal's rate of 1 MHz.
                a.mov(dword_ptr(rsi + 0x3e0), 0xb)?;
                a.mov(dword_ptr(rsi + 0x320), 1 << 17 | 0x40)?;
                a.mov(dword_ptr(rsi + 0x380), 10_000)?;
            }
            a.sti()?;
            a.set_label(&mut here)?;
            a.hlt()?;
            a.jmp(here)
        });
        let mut used = Duration::ZERO;
        g.run_beside(|| {
            std::thread::sleep(Duration::from_secs(1));
            let (from, before) = (Instant::now(), cpu_time());
            std::thread::sleep(FOR);
            used = (cpu_time() - before).div_f64(from.elapsed().as_secs_f64());
            g.machine.stop();
        });
        println!("{engine:?}: four vCPUs in hlt use {:.4} cores, with {} ticks", used.as_secs_f64(), g.peek(word(1)));
    }
}

/// One vCPU in a loop of arithmetic and memory, two, and four, each on its own data.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_several_vcpus() {
    for engine in engines() {
        let count = rounds(engine, 1_000_000, 200_000_000);
        let mut one = 0.0;
        for cpus in [1, 2, 4] {
            let best = (0..3).map(|_| {
                let g = smp(Mode { engine, mixed: false }, Size::cpus(cpus), |a| {
                    a.mov(r12d, r15d)?;
                    a.shl(r12d, 12)?;
                    a.add(r12d, 0x20_0000)?;
                    a.mov(r14d, count)?;
                    meet(a, word(0), cpus)?;
                    now(a)?;
                    a.mov(r13, rax)?;
                    let mut again = a.create_label();
                    a.set_label(&mut again)?;
                    a.mov(rax, qword_ptr(r12))?;
                    a.lea(rax, qword_ptr(rax + rax * 2 + 7))?;
                    a.mov(qword_ptr(r12), rax)?;
                    a.dec(r14d)?;
                    a.jnz(again)?;
                    now(a)?;
                    a.sub(rax, r13)?;
                    a.mov(qword_ptr(r15 * 8 + word(1) as i32), rax)?;
                    finish(a, cpus)
                });
                g.run();
                // The slowest: the work is done then.
                (0..cpus as u64).map(|cpu| ns(&g, word(1) + 8 * cpu)).fold(0.0, f64::max)
            });
            let took = best.fold(f64::MAX, f64::min) / f64::from(count);
            if cpus == 1 {
                one = took;
            }
            println!("{engine:?}: {cpus} vCPUs at {took:.2} ns a round, {:.2} times the work of one", one / took * cpus as f64);
        }
    }
}

/// `mov eax, imm32` over the end of a page, and the same in the middle of one: one after another in as many pages, with a jump from each to the
/// next. It is the first instruction of its block, or behind a `nop`.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_an_instruction_over_two_pages() {
    const PLACES: u64 = 0x12_0000;
    for engine in engines() {
        for pages in [1, 64] {
            for (offset, first) in [(0xffd, true), (0xffc, false), (0x7fd, true), (0x7fc, false)] {
                let prepare = |g: &Guest| {
                    for n in 0..pages {
                        let mut code = if first { vec![] } else { vec![0x90] };
                        code.extend([0xb8, 0x44, 0x33, 0x22, 0x11]);
                        if n + 1 < pages {
                            code.push(0xe9);
                            code.extend((0x1000 - code.len() as i32 - 4).to_le_bytes());
                        } else {
                            code.push(0xc3);
                        }
                        g.ram.write(PLACES + 0x1000 * n + offset, &code).expect("in RAM");
                    }
                };
                let rounds = rounds(engine, 200_000, 2_000_000) / pages as u32;
                let (ns, _) = time(engine, rounds, prepare, |a| a.mov(r12, PLACES + offset), |a| a.call(r12));
                let ns = ns / pages as f64;
                let place = if offset > 0x800 { "over two pages" } else { "in one page" };
                let behind = if first { "first in its block" } else { "behind a nop" };
                println!("{engine:?}: {ns:.1} ns for a mov {place}, {behind}, {pages} of them");
            }
        }
    }
}

/// A store to a page that holds code: to another line than the code's, and to the code, which then runs again. Each less the same loop
/// with a page of data.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_a_write_beside_code() {
    // Two pages with a function at 0x100, and one without.
    const PAGES: u64 = 0x20_0000;
    const FUNCTION: u64 = 0x100;
    // mov eax, 1; ret
    let prepare = |g: &Guest| (0..2).for_each(|n| g.ram.write(PAGES + n * 0x1000 + FUNCTION, &[0xb8, 1, 0, 0, 0, 0xc3]).expect("in RAM"));
    for engine in engines() {
        let of = |interpret, translate, body: &dyn Fn(&mut CodeAssembler) -> Result<(), IcedError>| {
            let before = |a: &mut CodeAssembler| {
                a.mov(r12, PAGES)?;
                a.lea(r13, qword_ptr(r12 + FUNCTION as i32))?;
                // Often enough that both are translated.
                for _ in 0..4 {
                    a.call(r13)?;
                    a.lea(rax, qword_ptr(r13 + 0x1000))?;
                    a.call(rax)?;
                }
                a.nop()
            };
            time(engine, rounds(engine, interpret, translate), prepare, before, body)
        };
        let (data, _) = of(300_000, 20_000_000, &|a| a.mov(qword_ptr(r12 + 0x2800), r15));
        let (one, counters) = of(300_000, 3_000_000, &|a| a.mov(qword_ptr(r12 + 0x800), r15));
        println!("{engine:?}: {:.1} ns for a store beside code, {counters:?}", one - data);
        let (two, _) = of(300_000, 3_000_000, &|a| {
            a.mov(qword_ptr(r12 + 0x800), r15)?;
            a.mov(qword_ptr(r12 + 0x1800), r15)
        });
        println!("{engine:?}: {:.1} ns each for stores beside code in two pages in turn", (two - data) / 2.0);
        let (call, _) = of(300_000, 20_000_000, &|a| a.call(r13));
        let (on, counters) = of(100_000, 100_000, &|a| {
            a.mov(dword_ptr(r13 + 1), r15d)?;
            a.call(r13)
        });
        println!("{engine:?}: {:.0} ns to store to code, translate it again and run it, {counters:?}", on - call);
    }
}

/// Loads that each say where the next is, over all cache lines of more and more memory in 4 KiB pages, and the same on the host.
#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_random_loads() {
    const AT: u64 = 0x4000_0000;
    const FROM: u64 = 0x80_0000;
    const TABLES: u64 = 0x20_0000;
    let size = rig::Size { cpus: 1, ram: 0x500_0000, code_cache: 8 << 20 };
    // A cycle through all of them (Sattolo).
    let cycle = |lines: usize| {
        let mut next: Vec<u32> = (0..lines as u32).collect();
        let mut x = 0x1234_5677_89ab_cdefu64;
        for i in (1..lines).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            next.swap(i, (x % i as u64) as usize);
        }
        next
    };
    for kib in [256usize, 4 << 10, 8 << 10, 16 << 10, 32 << 10, 64 << 10] {
        let next = cycle(kib * 16);
        let prepare = |g: &Guest| {
            g.word(ROOT + 0x1008, TABLES | 7);
            for n in 0..32 {
                let table = TABLES + 0x1000 * (n + 1);
                g.word(TABLES + 8 * n, table | 7);
                for i in 0..512 {
                    g.word(table + 8 * i, (FROM + ((n * 512 + i) << 12)) | 0x67);
                }
            }
            for (i, to) in next.iter().enumerate() {
                g.word(FROM + 64 * i as u64, AT + 64 * u64::from(*to));
            }
        };
        let (ns, c) = time_in(
            size,
            *engines().last().expect("one"),
            if cfg!(target_os = "linux") { 4_000_000 } else { 40_000 },
            prepare,
            |a| a.mov(rbx, AT),
            |a| a.mov(rbx, qword_ptr(rbx)),
        );
        let mut own = vec![0usize; kib * 128];
        next.iter().enumerate().for_each(|(i, to)| own[i * 8] = *to as usize * 8);
        let mut at = 0;
        (0..1_000_000).for_each(|_| at = own[at]);
        let begun = std::time::Instant::now();
        (0..4_000_000).for_each(|_| at = own[at]);
        let host = begun.elapsed().as_nanos() as f64 / 4e6;
        println!("LOADS {kib} KiB: {ns:.1} ns, on the host {host:.1} ({}), {} walks", at % 2, c.walks);
    }
}
