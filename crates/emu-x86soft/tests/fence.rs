//! A search, not a test: which programs show a load that passed an older store in the interpreter.
mod rig;

use std::hint::{black_box, spin_loop};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicU64};

use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Board, Engine};

type Asm = Result<(), IcedError>;

const AT: u64 = 0x40_0000;
const PAGES: u64 = 1 << 14;
const PROGRESS: u64 = 0x1c_4000;
/// Lines that others keep taking away.
const HOT: u64 = 0x1d_0000;
/// Where a round's page has each one's variable. Not at the same place in a page's worth, or a CPU takes one for the other.
const VAR: [i32; 2] = [1024, 3072];
const RESULT: i32 = 2048;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Before {
    /// Nothing: the store alone.
    None,
    /// As many words before the variable, up to it, in lines that nobody has.
    Cold(i32),
    /// Lines that the others write all the time: one `rep stosq` over this many words.
    Hot(i32),
}

#[derive(Clone, Copy, Debug)]
enum Gap {
    None,
    Nop,
    Mfence,
    Wbinvd,
    Invlpg,
    Cr3,
    Cpuid,
}

const GAPS: [Gap; 7] = [Gap::None, Gap::Nop, Gap::Mfence, Gap::Wbinvd, Gap::Invlpg, Gap::Cr3, Gap::Cpuid];

fn sync(a: &mut CodeAssembler) -> Asm {
    a.inc(r14d)?;
    a.mov(dword_ptr(r13), r14d)?;
    let mut wait = a.create_label();
    a.set_label(&mut wait)?;
    // The other one's.
    a.cmp(dword_ptr(r12), r14d)?;
    a.jb(wait)
}

fn put(a: &mut CodeAssembler, gap: Gap) -> Asm {
    match gap {
        Gap::None => Ok(()),
        Gap::Nop => a.nop(),
        Gap::Mfence => a.mfence(),
        Gap::Wbinvd => a.wbinvd(),
        Gap::Invlpg => a.invlpg(byte_ptr(0x10_0000)),
        Gap::Cr3 => {
            a.mov(rdx, cr3)?;
            a.mov(cr3, rdx)
        }
        Gap::Cpuid => {
            a.push(rbx)?;
            a.xor(eax, eax)?;
            a.cpuid()?;
            a.pop(rbx)
        }
    }
}

/// `apart`: the variable has a `mov` of its own, after the string.
fn go(before: Before, hammers: usize, apart: bool, host: bool, gap: Gap, rounds: u32) -> (usize, usize) {
    let mode = Mode { engine: Engine::Interpret, mixed: false };
    let g = smp(mode, Size { cpus: 2 + hammers, ram: 128 << 20, ..Size::default() }, |a| {
        let (mut hammer, mut end) = (a.create_label(), a.create_label());
        a.mov(rax, u64::MAX)?;
        a.cmp(r15d, 2)?;
        a.jae(hammer)?;
        a.xor(r14d, r14d)?;
        a.lea(r13d, dword_ptr(r15 * 8))?;
        a.shl(r13d, 5)?;
        a.add(r13d, PROGRESS as i32)?;
        a.mov(r12d, r13d)?;
        a.xor(r12d, 256)?;
        for me in 0..2usize {
            let mut other = a.create_label();
            a.cmp(r15d, me as i32)?;
            a.jne(other)?;
            let (mine, theirs) = (VAR[me], VAR[1 - me]);
            let mut again = a.create_label();
            a.set_label(&mut again)?;
            // The round's page: not one after the other, or the CPU fetches them ahead.
            a.imul_3(ebx, r14d, 0x9e5)?;
            a.and(ebx, PAGES as i32 - 1)?;
            a.shl(ebx, 12)?;
            a.add(ebx, AT as i32)?;
            // Its load will find this line at once.
            a.mov(dword_ptr(rbx + theirs + 8), 1)?;
            a.mov(rax, u64::MAX)?;
            match before {
                Before::None => a.lea(rdi, qword_ptr(rbx + mine))?,
                Before::Cold(words) => a.lea(rdi, qword_ptr(rbx + mine - 8 * words))?,
                Before::Hot(_) => a.mov(edi, (HOT + 0x1000 * me as u64 + 56) as i32)?,
            }
            let words = match before {
                Before::None => 0,
                Before::Cold(words) | Before::Hot(words) => words,
            };
            let own = apart || matches!(before, Before::Hot(_) | Before::None);
            a.mov(ecx, words + i32::from(!own))?;
            sync(a)?;
            // One or the other a little later, by the round.
            let mut turn = a.create_label();
            a.mov(edx, r14d)?;
            a.shr(edx, 1 + 2 * me as i32)?;
            a.and(edx, 3)?;
            a.set_label(&mut turn)?;
            a.dec(edx)?;
            a.jns(turn)?;
            if words > 0 {
                a.rep().stosq()?;
            }
            if own {
                a.mov(qword_ptr(rbx + mine), rax)?;
            }
            put(a, gap)?;
            a.mov(rdx, qword_ptr(rbx + theirs))?;
            a.mov(qword_ptr(rbx + RESULT + 64 * me as i32), rdx)?;
            a.cmp(r14d, rounds as i32)?;
            a.jb(again)?;
            a.jmp(end)?;
            a.set_label(&mut other)?;
            a.nop()?;
        }
        a.set_label(&mut hammer)?;
        a.mov(edi, HOT as i32)?;
        a.mov(ecx, 64)?;
        a.rep().stosq()?;
        a.cmp(dword_ptr(PROGRESS), rounds as i32)?;
        a.jb(hammer)?;
        a.set_label(&mut end)?;
        a.nop()?;
        finish(a, 2 + hammers)
    });
    // There already, and then out of the caches.
    for page in 0..PAGES {
        g.ram.write(AT + page * 4096, &[0; 4096]).expect("in RAM");
    }
    black_box(vec![1u8; 160 << 20]);
    g.run_beside(|| {
        // Each one's own lines are taken away by a thread of the host's, which is faster at it than a guest.
        std::thread::scope(|scope| {
            for me in 0..u64::from(host) * 2 {
                let g = &g;
                scope.spawn(move || {
                    while g.peek(PROGRESS) as u32 != rounds {
                        for i in 0..256 {
                            g.ram.write(HOT + 0x1000 * me + i % 6 * 64 + 16, &i.to_le_bytes()).expect("in RAM");
                        }
                    }
                });
            }
        });
    });
    let mut weak = 0;
    let mut both = 0;
    for r in 0..u64::from(rounds) {
        let at = AT + ((r * 0x9e5) & (PAGES - 1)) * 4096 + RESULT as u64;
        let seen = [0, 64].map(|n| g.peek(at + n) == u64::MAX);
        weak += usize::from(seen == [false; 2]);
        both += usize::from(seen == [true; 2]);
    }
    (weak, both)
}

#[test]
fn search() {
    let rounds = 16_000;
    let hot = [0, 2, 10, 18, 34].map(|words| if words == 0 { Before::None } else { Before::Hot(words) });
    let shapes = [false, true, true, true].into_iter().flat_map(|host| hot.map(|before| (before, 0, true, host)));
    println!("found {:28} {}", "", GAPS.map(|g| format!("{:>13}", format!("{g:?}"))).join(""));
    for (before, hammers, apart, host) in shapes {
        let t = std::time::Instant::now();
        let counts = GAPS.map(|gap| {
            let (weak, both) = go(before, hammers, apart, host, gap, rounds);
            format!("{:>13}", format!("{weak}/{both}"))
        });
        println!("found {:28} {}  {:.1?}", format!("{before:?} {}", if host { "taken" } else { "" }), counts.join(""), t.elapsed());
    }
}

#[repr(align(128))]
#[derive(Default)]
struct Line(AtomicU64);

/// The host's own code: `n` stores to lines that a thread has, between its store and its load. Then what is weak depends on how many a CPU
/// keeps, and not on time alone. `hammer`: a third thread takes the variables' lines away all the time.
fn raw(n: usize, work: usize, hammer: bool, hot: usize) -> usize {
    const ROUNDS: u64 = 100_000;
    let vars: [Line; 2] = Default::default();
    let turn: [Line; 2] = Default::default();
    let got: [Vec<AtomicU64>; 2] = std::array::from_fn(|_| (0..=ROUNDS).map(|_| AtomicU64::new(0)).collect());
    let done = AtomicBool::new(false);
    let taken: [[Line; 6]; 2] = Default::default();
    std::thread::scope(|s| {
        for lines in taken.iter().take(if hot > 0 { 2 } else { 0 }) {
            let done = &done;
            s.spawn(move || {
                while !done.load(Relaxed) {
                    lines.iter().for_each(|l| l.0.store(1, Relaxed));
                }
            });
        }
        if hammer {
            s.spawn(|| {
                while !done.load(Relaxed) {
                    vars.iter().for_each(|v| _ = v.0.fetch_add(0, Relaxed));
                }
            });
        }
        let runs = [0, 1].map(|me| {
            let (vars, turn, got, taken) = (&vars, &turn, &got, &taken);
            s.spawn(move || {
                let scratch: [AtomicU64; 64] = std::array::from_fn(|_| AtomicU64::new(0));
                let scratch = black_box(&scratch);
                for r in 1..=ROUNDS {
                    turn[me].0.store(r, SeqCst);
                    while turn[1 - me].0.load(Acquire) < r {
                        spin_loop();
                    }
                    taken[me][..hot].iter().for_each(|l| l.0.store(r, Relaxed));
                    vars[me].0.store(r, Release);
                    for i in 0..n {
                        scratch[i % 64].store(r, Relaxed);
                    }
                    let mut x = r;
                    for _ in 0..work {
                        x = black_box(x.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                    }
                    got[me][r as usize].store(vars[1 - me].0.load(Acquire), Relaxed);
                }
            })
        });
        runs.into_iter().for_each(|r| r.join().expect("no panic"));
        done.store(true, Relaxed);
    });
    (1..=ROUNDS).filter(|&r| got.iter().all(|g| g[r as usize].load(Relaxed) < r)).count()
}

#[test]
fn window() {
    for hammer in [false, true] {
        let by = |all: &[usize], f: &dyn Fn(usize) -> usize| all.iter().map(|&n| format!("{n}: {}", f(n))).collect::<Vec<_>>().join(", ");
        println!(
            "found raw of 100000, hammer {hammer}, by stores between: {}",
            by(&[0, 8, 16, 24, 32, 40, 48, 56, 64, 72, 80, 96, 112, 128, 160, 256], &|n| raw(n, 0, hammer, 0))
        );
        // A multiplication takes three or four cycles, and what `black_box` does a store and a load.
        println!(
            "found raw of 100000, hammer {hammer}, by multiplications between: {}",
            by(&[0, 4, 8, 16, 24, 32, 48, 64, 96, 128], &|n| raw(0, n, hammer, 0))
        );
    }
    for hot in [0, 1, 2, 4] {
        for work in [0, 16, 32, 64, 128] {
            let counts = [0, 16, 32, 48, 64, 96, 128].map(|n| format!("{n}: {}", raw(n, work, false, hot)));
            println!(
                "found raw of 100000 behind {hot} lines that others take, {work} multiplications, by stores between: {}",
                counts.join(", ")
            );
        }
    }
}

/// For a debugger to stop at.
#[inline(never)]
fn stop_here(x: usize) {
    black_box(x);
}

struct Marks<'a>(&'a Ports, usize);

impl Board for Marks<'_> {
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
        if port == 0x70 {
            return stop_here(self.1);
        }
        self.0.port_write(cpu, port, from);
    }
    fn eoi(&self, vector: u8) {
        self.0.eoi(vector);
    }
}

/// One vCPU's store and load, with nobody else, for scripts/fence-trace.py to step through: what the interpreter does between them.
#[test]
#[ignore = "for a debugger"]
fn steps() {
    let gap = std::env::var("GAP").expect("which");
    let gap = GAPS.into_iter().find(|g| format!("{g:?}") == gap).expect("one of them");
    let code = assemble(64, CODE, |a| {
        a.mov(ebx, AT as i32)?;
        a.mov(rax, 0x1234_5678_90ab_cdefu64)?;
        a.mov(qword_ptr(rbx + 3072), rax)?;
        a.mov(rax, u64::MAX)?;
        a.mov(r14d, 100)?;
        let mut again = a.create_label();
        a.set_label(&mut again)?;
        a.mov(qword_ptr(rbx + 1024), 0)?;
        a.xor(ecx, ecx)?;
        a.mov(edx, 0x70)?;
        a.out(dx, al)?;
        a.nop()?;
        a.mov(qword_ptr(rbx + 1024), rax)?;
        put(a, gap)?;
        a.mov(rcx, qword_ptr(rbx + 3072))?;
        a.mov(rax, u64::MAX)?;
        a.dec(r14d)?;
        a.jnz(again)?;
        exit(a)
    });
    let g = Guest::with(Engine::Interpret, Size { ram: 16 << 20, ..Size::cpus(1) }, &code);
    let x = g.ram.host_range(AT + 1024, 8).expect("in RAM").as_ptr().addr();
    g.machine.run(0, &Marks(&g.ports, x)).expect("it runs once");
}
