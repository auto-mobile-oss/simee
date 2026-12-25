//! What the runtime costs, in cycles: `cargo test --release -- --ignored --nocapture --test-threads=1 speed`.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::arch::asm;
use std::hint::black_box;
use std::time::Instant;

use emu_x86cache::BlockId;
use emu_x86cpu::CodeMode;
use emu_x86gen::{FlagsAt, Key, Point, area};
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
    measure("serialize", 5_000, || rig.code.serialize());
}

/// Loads that miss both tables, each filled in Rust with an entry that is at hand.
#[test]
#[ignore = "a measurement"]
fn speed_of_a_filled_miss() {
    #[derive(Debug)]
    struct Fills<'a>(&'a simee_emu_x86run::Memory, u64);
    impl Blocks for Fills<'_> {
        fn point(&self, _: u32) -> Option<(Key, Point)> {
            Some((key(PC, USER), point(0, 0, FlagsAt::Host)))
        }
        fn block(&self, _: u32) -> Option<BlockId> {
            None
        }
        fn fill(&self, area: &mut simee_emu_x86run::Area, _: u32, va: u64, _: emu_x86walk::Access) -> bool {
            let (entry, physical) = USER_PAGE.entry(va, self.1, 0);
            area.insert(va, entry, self.0.page(physical).expect("RAM"), false);
            true
        }
    }
    let mut rig = Rig::new();
    let mut block = code!("980:", "mov r10, rcx", "mov r11d, 0x77777777", "call qword ptr gs:[{MISS}]", "mov r11, [r10 + r11]", "add rdx, r11",
        "add rcx, 0x1000", "dec rbx", "jnz 980b", "call qword ptr gs:[{INTERPRET}]"; MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
    .to_vec();
    put_word(&mut block, area::access(USER, 8, false, false));
    let block = rig.simple(USER, &block);
    let memory = rig.memory.clone();
    let fills = Fills(&memory, 3);
    // Four times what the second table holds.
    const PAGES: u64 = 16384;
    let all = measure("16,384 misses filled in Rust", 4, || {
        let s = rig.area.registers_mut();
        (s.gpr[1], s.gpr[2], s.gpr[3]) = (0x10_0000_0000, 0, PAGES);
        assert_eq!(rig.area.run(&rig.code, &rig.memory, &fills, block), Left::Interpret);
        assert_eq!(rig.area.registers().gpr[2], PAGES * (3 << 16));
    });
    let mut va = 0x10_0000_0000;
    let insert = measure("the insert of these alone", 100_000, || {
        va = 0x10_0000_0000 | (va + 0x1000) & 0x3ff_ffff;
        assert!(fills.fill(&mut rig.area, 0, va, emu_x86walk::Access { kind: emu_x86walk::Operation::Read, by: emu_x86walk::By::User }));
    });
    println!("a miss filled in Rust, without the insert\t{:.1} cycles", all / PAGES as f64 - insert);
}
