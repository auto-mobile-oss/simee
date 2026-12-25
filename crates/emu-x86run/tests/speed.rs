//! What the runtime costs, in cycles: `cargo test --release -- --ignored --nocapture --test-threads=1 speed`.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::arch::asm;
use std::hint::black_box;
use std::time::Instant;

use emu_x86cache::BlockId;
use emu_x86cpu::CodeMode;
use emu_x86gen::{FlagsAt, Key, Point, area};
use emu_x86walk::Size;
use emu_x86walk::tlb::Flush;
use rig::*;
use simee_emu_x86run::{Blocks, Left};

/// Nanoseconds of one cycle: a chain of dependent adds.
fn cycle() -> f64 {
    let start = Instant::now();
    // SAFETY: registers only.
    unsafe {
        asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b",
             inout("rcx") 100_000u64 => _, inout("rax") 0u64 => _, in("rdx") 1u64);
    }
    start.elapsed().as_nanos() as f64 / 10_000_000.0
}

/// The median of 15 rounds of `n` times `f`, printed in cycles.
fn measure(what: &str, n: u32, mut f: impl FnMut()) -> f64 {
    let mut rounds: Vec<f64> = (0..16)
        .map(|_| {
            let cycle = cycle();
            let start = Instant::now();
            for _ in 0..n {
                f();
            }
            start.elapsed().as_nanos() as f64 / f64::from(n) / cycle
        })
        .skip(1)
        .collect();
    rounds.sort_by(f64::total_cmp);
    println!("{what}\t{:.1} cycles\t({:.1} to {:.1})", rounds[7], rounds[0], rounds[14]);
    rounds[7]
}

/// As FNINIT leaves the registers, which is how a kernel starts a program's. A reset leaves others.
fn initial_x87(rig: &mut Rig) {
    let fpu = &mut rig.area.state().fpu.0;
    fpu[..24].fill(0);
    fpu[..2].copy_from_slice(&[0x7f, 3]);
    fpu[32..160].fill(0);
}

#[test]
#[ignore = "a measurement"]
fn speed_of_the_runtime() {
    /// Blocks found without a search: the search is the cache's, not the runtime's.
    #[derive(Debug)]
    struct One(Key, Point);
    impl Blocks for One {
        fn point(&self, _: u32) -> Option<(Key, Point)> {
            Some((self.0, self.1))
        }
        fn block(&self, _: u32) -> Option<BlockId> {
            Some(BlockId(0))
        }
    }
    let one = One(key(PC, USER), point(0, 0, FlagsAt::Host));
    println!("CPU\t{}\t{:.3} ns a cycle", cpu_name(), cycle());
    let mut rig = Rig::new();
    initial_x87(&mut rig);

    let mut indirect = code!("mov r11d, 0x1000", "mov r10d, 0x77777777", "jmp qword ptr gs:[{S}]"; S = area::stub::INDIRECT).to_vec();
    put_word(&mut indirect, USER.0);
    let indirect = rig.simple(USER, &indirect);
    assert_eq!(rig.run(indirect), Left::NoBlock { from: None });
    measure("in and out, by a jump that finds no block", 100_000, || {
        black_box(rig.area.run(&rig.code, &rig.memory, &one, indirect));
    });
    let exit = rig.simple(USER, code!("mov r11d, 0x1000", "mov r10d, 0", "call qword ptr gs:[{S}]"; S = area::stub::EXIT));
    measure("in and out, by an exit that isn't linked", 100_000, || {
        black_box(rig.area.run(&rig.code, &rig.memory, &one, exit));
    });
    let interpret = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    measure("in and out, for the interpreter", 100_000, || {
        black_box(rig.area.run(&rig.code, &rig.memory, &one, interpret));
    });

    // The least a view switch and an entry can cost.
    measure("wrgsbase alone", 100_000, || {
        // SAFETY: writes the value GS has; the runner's kernel allows both, as the runtime's own check found.
        unsafe { asm!("rdgsbase {0}", "wrgsbase {0}", out(reg) _) };
    });
    let mut mxcsr = 0u32;
    measure("stmxcsr and ldmxcsr", 100_000, || {
        // SAFETY: loads what was stored.
        unsafe { asm!("stmxcsr [{0}]", "ldmxcsr [{0}]", in(reg) &mut mxcsr) };
    });
    for pcid in 0..4 {
        rig.area.select(pcid);
    }
    let mut pcid = 0;
    measure("view switch", 100_000, || {
        pcid = (pcid + 1) % 4;
        rig.area.select(pcid);
    });
    measure("view switch, then in and out", 100_000, || {
        pcid = (pcid + 1) % 4;
        rig.area.select(pcid);
        black_box(rig.area.run(&rig.code, &rig.memory, &one, interpret));
    });

    // The stub: the loop asks for one address again and again without the check in line.
    let mut stub = code!("980:", "mov r10, rcx", "mov r11d, 0x77777777", "call qword ptr gs:[{MISS}]", "mov r11, [r10 + r11]",
        "add rcx, r11", "dec rbx", "jnz 980b", "call qword ptr gs:[{INTERPRET}]";
        MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
    .to_vec();
    put_word(&mut stub, area::access(USER, 8, false, false));
    let stub = rig.simple(USER, &stub);
    rig.area.select(0);
    let va = 0x7f00_1234_5000;
    rig.insert(va, 0, 0, USER_PAGE);
    let per_run = 1000u64;
    let through = measure("1,000 dependent loads through the miss stub", 200, || {
        let s = rig.area.registers_mut();
        (s.gpr[1], s.gpr[3]) = (va, per_run);
        assert_eq!(rig.run(stub), Left::Interpret);
    });
    println!("miss found in the second table, with a dependent load\t{:.1} cycles", through / per_run as f64);

    // Out to Rust for an entry, and back to where the load was.
    let load = load(&mut rig, USER);
    rig.area.registers_mut().gpr[1] = va;
    measure("a miss that goes out, an entry and back", 50_000, || {
        rig.area.flush(Flush::Page { va, pcid: 0 });
        assert!(matches!(rig.run(load), Left::Miss { .. }));
        rig.insert(va, 0, 0, USER_PAGE);
        assert_eq!(rig.resume(), Some(Left::Interpret));
    });
    measure("invlpg of a 4 KiB page", 100_000, || rig.area.flush(Flush::Page { va: black_box(va), pcid: 0 }));
    measure("flush of the current PCID", 2_000, || rig.area.flush(Flush::Pcid(0)));
    let remote = rig.area.remote();
    measure("taking a page's write tags, one page", 2_000, || {
        remote.clear_write_tags(black_box(0x5000));
        black_box(rig.area.run(&rig.code, &rig.memory, &one, interpret));
    });
    // The x87 registers, untouched in all of the above. As a reset leaves them, which isn't their initial state (SDM volume 3A,
    // table 10-1): a control word of 40h.
    rig.area.state().fpu.0[..2].copy_from_slice(&[0x40, 0]);
    measure("in and out, with the x87 registers as after a reset, unused", 20_000, || {
        black_box(rig.area.run(&rig.code, &rig.memory, &one, interpret));
    });
    initial_x87(&mut rig);
    // Used by the guest, and by the host between two runs.
    let uses = rig.simple(USER, code!("call qword ptr gs:[{X87}]", "fldz", "fstp st(0)", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET, X87 = area::stub::X87));
    measure("in and out, when the guest uses the x87 registers", 20_000, || {
        black_box(rig.area.run(&rig.code, &rig.memory, &one, uses));
    });
    assert_eq!(rig.run(uses), Left::Interpret);
    initial_x87(&mut rig);
    measure("in and out, when the host used the x87 registers", 20_000, || {
        // SAFETY: leaves the x87 stack empty.
        unsafe {
            std::arch::asm!("fldz", "fstp st(0)", out("st(0)") _, out("st(1)") _, out("st(2)") _, out("st(3)") _, out("st(4)") _, out("st(5)") _, out("st(6)") _, out("st(7)") _)
        };
        black_box(rig.area.run(&rig.code, &rig.memory, &one, interpret));
    });
    let mut jump = code!("mov r11, rcx", "mov r10d, 0x77777777", "jmp qword ptr gs:[{S}]"; S = area::stub::INDIRECT).to_vec();
    put_word(&mut jump, USER.0);
    let jump = rig.simple(USER, &jump);
    let hop = rig.block(key(0x6000, USER), code!("dec rbx", "jz 981f", "mov r11, rcx", "mov r10d, {MODE}", "jmp qword ptr gs:[{S}]",
        "981:", "call qword ptr gs:[{INTERPRET}]"; MODE = 2 | (3 << 2) | CodeMode::FLAT, S = area::stub::INDIRECT, INTERPRET = area::stub::INTERPRET),
        vec![point(0, 0, emu_x86gen::FlagsAt::Host)]);
    let (entry, _) = USER_PAGE.entry(0x6000, 6, 0);
    assert_eq!(rig.run(interpret), Left::Interpret);
    rig.area.set_page(&key(0x6000, USER), entry, emu_x86cache::PageId(1));
    rig.area.set_jump(&key(0x6000, USER), hop);
    let hops = measure("1,000 jumps through the jump cache", 200, || {
        let s = rig.area.registers_mut();
        (s.gpr[1], s.gpr[3]) = (0x6000, 1000);
        assert_eq!(rig.run(jump), Left::Interpret);
    });
    println!("an indirect jump through the stub\t{:.1} cycles", hops / 1000.0);

    let faulting = rig.simple(USER, code!("xor ecx, ecx", "div rcx"));
    measure("a division that faults", 5_000, || {
        assert!(matches!(rig.run(faulting), Left::Exception(_)));
    });
    measure("every CPU serializes", 5_000, || rig.code.serialize());
}

/// The jump cache: a hit in either way, an address it doesn't have, and what takes a jump away.
#[test]
#[ignore = "a measurement"]
fn speed_of_the_jump_cache() {
    println!("CPU\t{}\t{:.3} ns a cycle", cpu_name(), cycle());
    let mut rig = Rig::new();
    let jump_to = |rig: &mut Rig, code: &[u8]| {
        let mut code = code.to_vec();
        put_word(&mut code, USER.0);
        rig.simple(USER, &code)
    };
    let start = jump_to(&mut rig, code!("mov r11, rcx", "mov r10d, 0x77777777", "jmp qword ptr gs:[{S}]"; S = area::stub::INDIRECT));
    // Jumps to rcx again and again, or to rcx and rdx by turns.
    let one = jump_to(
        &mut rig,
        code!("dec rbx", "jz 981f", "mov r11, rcx", "mov r10d, 0x77777777", "jmp qword ptr gs:[{S}]",
        "981:", "call qword ptr gs:[{INTERPRET}]"; S = area::stub::INDIRECT, INTERPRET = area::stub::INTERPRET),
    );
    let turns = jump_to(
        &mut rig,
        code!("dec rbx", "jz 981f", "xchg rcx, rdx", "mov r11, rcx", "mov r10d, 0x77777777", "jmp qword ptr gs:[{S}]",
        "981:", "call qword ptr gs:[{INTERPRET}]"; S = area::stub::INDIRECT, INTERPRET = area::stub::INTERPRET),
    );
    // In one set, however many there are.
    let (a, b) = (0x6000u64, 0x1000_6000u64);
    assert_eq!(area::jump_offset(a), area::jump_offset(b));
    rig.area.registers_mut().gpr[1] = a;
    assert_eq!(rig.run(start), Left::NoBlock { from: None });
    let learn = |rig: &mut Rig, pc: u64, number: u32, block| {
        let (entry, _) = USER_PAGE.entry(pc, 6, 0);
        rig.area.set_page(&key(pc, USER), entry, emu_x86cache::PageId(number));
        rig.area.set_jump(&key(pc, USER), block);
    };
    let hops = |rig: &mut Rig, what: &str| {
        let mut go = || {
            let s = rig.area.registers_mut();
            (s.gpr[1], s.gpr[2], s.gpr[3]) = (a, b, 1000);
            rig.run(start)
        };
        if go() == Left::Interpret {
            measure(what, 200, || assert_eq!(go(), Left::Interpret));
        } else {
            println!("{what}\tnot in the cache");
        }
    };
    learn(&mut rig, a, 1, one);
    hops(&mut rig, "1,000 jumps, the first way");
    learn(&mut rig, b, 2, one);
    hops(&mut rig, "1,000 jumps, the second way");
    learn(&mut rig, a, 1, turns);
    learn(&mut rig, b, 2, turns);
    hops(&mut rig, "1,000 jumps, each way by turns");
    let mut turn = false;
    measure("a jump that finds no block, and the block put in", 50_000, || {
        turn = !turn;
        rig.area.registers_mut().gpr[1] = 0x7000;
        black_box(rig.run(start));
        rig.area.set_jump(&key(if turn { a } else { b }, USER), one);
    });
    measure("a page's number and a jump into it", 50_000, || learn(&mut rig, a, 1, one));
    let mut number = 1;
    measure("a page's number changes, and a jump into it", 20_000, || {
        number ^= 3;
        learn(&mut rig, a, number, one);
    });
    measure("a page's number, a jump and invlpg", 20_000, || {
        learn(&mut rig, a, 1, one);
        rig.area.flush(Flush::Page { va: a, pcid: 0 });
    });
    measure("a page's number, a jump and a CR3 load that flushes", 2_000, || {
        learn(&mut rig, a, 1, one);
        rig.area.flush(Flush::Pcid(0));
        rig.area.select(0);
    });
    for pcid in [1, 0] {
        rig.area.select(pcid);
        learn(&mut rig, a, 1, one);
    }
    let mut pcid = 0;
    measure("a CR3 load that doesn't flush", 100_000, || {
        pcid ^= 1;
        rig.area.select(pcid);
    });
    let remote = rig.area.remote();
    measure("a page's number, a jump, and an order to forget", 2_000, || {
        learn(&mut rig, a, 1, one);
        remote.forget();
        rig.area.registers_mut().gpr[1] = 0x7000;
        black_box(rig.run(start));
    });
}

/// What a vCPU could serialize its own CPU with, and ways to tell which CPU it is on.
#[test]
#[ignore = "a measurement"]
fn speed_of_serializing() {
    // SAFETY: returns to the next instruction with everything as it is, but for the stack below its pointer.
    measure("iretq to itself", 100_000, || unsafe {
        asm!("mov {sp}, rsp", "mov {t:e}, ss", "push {t}", "push {sp}", "pushfq", "mov {t:e}, cs", "push {t}",
             "lea {t}, [rip + 2f]", "push {t}", "iretq", "2:", sp = out(reg) _, t = out(reg) _);
    });
    // SAFETY: changes nothing.
    measure("mfence", 100_000, || unsafe { asm!("mfence", options(nostack, preserves_flags)) });
    let (seven, extended) = (std::arch::x86_64::__cpuid_count(7, 0), std::arch::x86_64::__cpuid(0x8000_0001));
    if seven.edx & 1 << 14 != 0 {
        // SAFETY: SERIALIZE, which the CPU has.
        measure("serialize", 100_000, || unsafe { asm!(".byte 0x0f, 0x01, 0xe8", options(nostack, preserves_flags)) });
    }
    if seven.ecx & 1 << 22 != 0 {
        // SAFETY: RDPID, which the CPU has.
        measure("rdpid", 100_000, || unsafe { asm!("rdpid {}", out(reg) _, options(nomem, nostack, preserves_flags)) });
    }
    if extended.edx & 1 << 27 != 0 {
        // SAFETY: RDTSCP, which the CPU has.
        measure("rdtscp", 100_000, || unsafe {
            asm!("rdtscp", out("rax") _, out("rcx") _, out("rdx") _, options(nomem, nostack, preserves_flags))
        });
    }
    // SAFETY: takes nothing.
    measure("sched_getcpu", 100_000, || _ = black_box(unsafe { libc::sched_getcpu() }));
}

/// The second table: a hit in each way, hits all over it, and what looks at more than one set.
#[test]
#[ignore = "a measurement"]
fn speed_of_the_second_table() {
    println!("CPU\t{}\t{:.3} ns a cycle", cpu_name(), cycle());
    let mut rig = Rig::new();
    // Follows the addresses in the pages, each by the miss stub.
    let mut chase = code!("980:", "mov r10, rcx", "mov r11d, 0x77777777", "call qword ptr gs:[{MISS}]", "mov rcx, [r10 + r11]",
        "dec rbx", "jnz 980b", "call qword ptr gs:[{INTERPRET}]";
        MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
    .to_vec();
    put_word(&mut chase, area::access(USER, 8, false, false));
    let chase = rig.simple(USER, &chase);
    let base = 0x7f00_1000_0000u64;
    let go = |rig: &mut Rig, what: &str, from: u64| {
        let all = measure(what, 100, || {
            let s = rig.area.registers_mut();
            (s.gpr[1], s.gpr[3]) = (from, 1000);
            assert_eq!(rig.run(chase), Left::Interpret);
        });
        println!("{what}, each\t{:.1} cycles", all / 1000.0);
    };
    // 32 MiB apart: one set of any table of up to 8,192.
    for way in 0..4u64 {
        let va = base + (way << 25);
        rig.insert(va, way, 0, USER_PAGE);
        put(&rig.ram, way << 12, va);
        go(&mut rig, &format!("1,000 loads that find their page in way {way}"), va);
    }
    // In an order that nothing guesses.
    for pages in [512u64, 1024, 2048, 4096] {
        rig.area.flush(Flush::All);
        let mut order: Vec<u64> = (0..pages).collect();
        let mut state = 0x1234_5678_9abc_def1u64;
        for i in (1..order.len()).rev() {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
            order.swap(i, (state >> 33) as usize % (i + 1));
        }
        for (i, page) in order.iter().enumerate() {
            let next = order[(i + 1) % order.len()];
            put(&rig.ram, page << 12, base + (next << 12));
            rig.insert(base + (page << 12), *page, 0, USER_PAGE);
        }
        let mut at = base;
        let what = format!("1,000 loads all over {pages} pages");
        let all = measure(&what, 100, || {
            let s = rig.area.registers_mut();
            (s.gpr[1], s.gpr[3]) = (at, 1000);
            assert_eq!(rig.run(chase), Left::Interpret);
            at = rig.area.registers().gpr[1];
        });
        println!("{what}, each\t{:.1} cycles", all / 1000.0);
    }
    let va = base;
    measure("a page's entry, another in its place", 50_000, || rig.insert(va, 0, 0, USER_PAGE));
    measure("an entry and invlpg of its page", 50_000, || {
        rig.insert(va, 0, 0, USER_PAGE);
        rig.area.flush(Flush::Page { va, pcid: 0 });
    });
    let mut large = |what: &str, at: u64, kind: Kind| {
        measure(what, 5_000, || {
            rig.insert(at, 0, 0, kind);
            rig.area.flush(Flush::Page { va: black_box(at), pcid: 0 });
        });
    };
    large("an entry of a 2 MiB page and invlpg", 0x7f00_0000_0000, Kind { size: Size::Large, ..USER_PAGE });
    large("an entry of a kernel's 2 MiB page and invlpg", 0xffff_8880_0000_0000, Kind { size: Size::Large, ..KERNEL_PAGE });
    large("an entry of a 1 GiB page and invlpg", 0x7f00_0000_0000, Kind { size: Size::Huge, ..USER_PAGE });
    let remote = rig.area.remote();
    measure("an order to take a page's write tags", 5_000, || {
        remote.clear_write_tags(black_box(0x5000));
        rig.area.registers_mut().gpr[3] = 1;
        rig.area.registers_mut().gpr[1] = 1 << 46 | 0xfff;
        black_box(rig.run(chase));
    });
    // A kernel with a page that isn't global.
    let local = Kind { global: false, ..KERNEL_PAGE };
    for (what, with) in [("", false), (", with a kernel's page that isn't global", true)] {
        let kernel = |rig: &mut Rig| {
            if with {
                rig.insert(0xffff_8880_0000_0000, 0, 0, local);
            }
        };
        measure(&format!("a CR3 load that flushes{what}"), 2_000, || {
            kernel(&mut rig);
            rig.area.flush(Flush::Pcid(0));
            rig.area.select(0);
        });
        measure(&format!("a CR3 load without PCIDs{what}"), 2_000, || {
            kernel(&mut rig);
            rig.area.flush(Flush::NotGlobal);
            rig.area.select(0);
        });
        let mut pcid = 0;
        measure(&format!("a CR3 load that doesn't flush{what}"), 20_000, || {
            kernel(&mut rig);
            pcid ^= 1;
            rig.area.select(pcid);
        });
        rig.area.select(0);
    }
    measure("everything flushed", 1_000, || rig.area.flush(Flush::All));
}
