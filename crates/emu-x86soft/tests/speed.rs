//! What the engines cost. Run in release: `cargo test --release -p simee-emu-x86soft --test speed -- --ignored --nocapture`.
//! Each guest times itself with its TSC and says the ticks by 256.

mod rig;

use iced_x86::IcedError;
use iced_x86::code_asm::*;
use rig::{CODE, Guest, KCODE, KDATA, LARGE, RAM, UCODE, UDATA, assemble, engines, exit, wrmsr};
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
        let guest = Guest::new(engine, &code);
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
    let all: [(&str, Body); 9] = [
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
        ("std and cld", |a| {
            a.std()?;
            a.cld()
        }),
        // Nothing has the page. The load keeps a piece of a 2 MiB page in the TLBs, as a kernel's own data does.
        ("invlpg and a load from a large page", |a| {
            a.mov(rbx, qword_ptr(0x20_0000))?;
            a.invlpg(byte_ptr(0x5000))
        }),
        // 128 MiB further: a filter by the low bits of a large page's number takes the two for one.
        ("invlpg 64 large pages from one that is loaded from", |a| {
            a.mov(rbx, qword_ptr(0x20_0000))?;
            a.invlpg(byte_ptr(0x820_0000))
        }),
        // The interpreter's here, as in every kernel without SMAP. `speed_of_generated_code` in emu-x86run has the other way.
        ("an interpreted iretq to where it is, with its frame", |a| {
            let mut next = a.create_label();
            a.lea(rbx, qword_ptr(next))?;
            a.mov(rax, rsp)?;
            a.push(i32::from(KDATA))?;
            a.push(rax)?;
            a.pushfq()?;
            a.push(i32::from(KCODE))?;
            a.push(rbx)?;
            a.iretq()?;
            a.set_label(&mut next)?;
            a.nop()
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
