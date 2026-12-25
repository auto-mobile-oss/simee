//! What the runtime costs, in cycles: `cargo test --release -- --ignored --nocapture --test-threads=1 speed`.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::arch::asm;
use std::hint::black_box;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use emu_x86cache::{BlockId, PageId};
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

/// The CPU's own count of this thread's cycles outside the kernel, where the host lets a program have it.
struct Counted(Option<std::fs::File>);

impl Counted {
    fn new() -> Counted {
        // perf_event_open(2): struct perf_event_attr up to PERF_ATTR_SIZE_VER0. PERF_TYPE_HARDWARE and PERF_COUNT_HW_CPU_CYCLES are
        // both 0; bits 5 and 6 of the flags at 40 are exclude_kernel and exclude_hv.
        let mut attr = [0u64; 8];
        attr[0] = 64 << 32;
        attr[5] = 3 << 5;
        // SAFETY: a system call that reads `attr`, for this thread on any CPU, in no group.
        let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, 0 as libc::c_ulong) };
        // SAFETY: a file that was just opened and that nothing else has.
        let file = (fd >= 0).then(|| unsafe { std::fs::File::from_raw_fd(fd as i32) });
        let counts = Counted(file);
        // A virtual machine may have the counter and never count.
        let before = counts.now();
        cycle();
        Counted(if counts.now() > before { counts.0 } else { None })
    }

    fn now(&self) -> Option<u64> {
        let mut count = [0; 8];
        self.0.as_ref()?.read_exact(&mut count).ok()?;
        Some(u64::from_le_bytes(count))
    }

    /// The cycles and nanoseconds `f` takes. Without the counter a cycle is what an `add` takes right before and after.
    fn time(&self, f: &mut dyn FnMut()) -> (f64, f64) {
        let one = if self.0.is_none() { cycle() } else { 0.0 };
        let (count, start) = (self.now(), Instant::now());
        f();
        let ns = start.elapsed().as_nanos() as f64;
        match (count, self.now()) {
            (Some(from), Some(to)) => ((to - from) as f64, ns),
            _ => (ns / ((one + cycle()) / 2.0), ns),
        }
    }
}

/// The latency of `imul`, 3 cycles on every CPU this is for, by the clock that [`cycle`] makes: how far to trust it.
fn multiply() -> f64 {
    let start = Instant::now();
    // SAFETY: registers only.
    unsafe {
        asm!("2:", ".rept 100", "imul rax, rdx", ".endr", "dec rcx", "jnz 2b",
             inout("rcx") 30_000u64 => _, inout("rax") 3u64 => _, in("rdx") 5u64);
    }
    start.elapsed().as_nanos() as f64 / 3_000_000.0
}

fn median(mut all: Vec<f64>) -> f64 {
    all.sort_by(f64::total_cmp);
    all[all.len() / 2]
}

/// Something to time.
struct Arm {
    what: String,
    /// How many of what the numbers are for are in one call of `run`.
    per: f64,
    run: Box<dyn FnMut()>,
}

/// Times all of them in turn, three rounds of 9 each, and prints the medians: cycles of each round, of all three, and nanoseconds.
fn three_rounds(arms: &mut [Arm]) -> Vec<f64> {
    let counted = Counted::new();
    let how = if counted.0.is_some() { "counted by the CPU" } else { "of a chain of adds" };
    println!("CPU\t{}\t{:.3} ns a cycle, {how}; imul {:.2} cycles", cpu_name(), cycle(), multiply() / cycle());
    let mut rounds: Vec<Vec<(f64, f64)>> = arms.iter().map(|_| Vec::new()).collect();
    for _ in 0..3 {
        for (arm, rounds) in arms.iter_mut().zip(&mut rounds) {
            // Translates and links what isn't yet, and fills the CPU's caches.
            (arm.run)();
            let all: Vec<(f64, f64)> = (0..9).map(|_| counted.time(&mut *arm.run)).collect();
            let of = |f: fn(&(f64, f64)) -> f64| median(all.iter().map(f).collect()) / arm.per;
            rounds.push((of(|a| a.0), of(|a| a.1)));
        }
    }
    let print = |(arm, rounds): (&Arm, &Vec<(f64, f64)>)| {
        let cycles = median(rounds.iter().map(|r| r.0).collect());
        let each: Vec<String> = rounds.iter().map(|r| format!("{:.2}", r.0)).collect();
        println!("{}\t{cycles:.2} cycles\t({})\t{:.2} ns", arm.what, each.join(" "), median(rounds.iter().map(|r| r.1).collect()));
        cycles
    };
    arms.iter().zip(&rounds).map(print).collect()
}

/// The guest's code as it is, for the CPU to run: what the same instructions cost without a translator.
struct Native(*mut u8);

impl Native {
    fn new(image: &Image) -> Native {
        let mut bytes = image.bytes.clone();
        // `hlt` is where the guest's ends, and `ret` where this does.
        bytes[(image.stop - CODE) as usize] = 0xc3;
        // SAFETY: a new mapping, written before it is made executable, and never unmapped.
        unsafe {
            let (rw, private) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS);
            let at = libc::mmap(std::ptr::null_mut(), bytes.len(), rw, private, -1, 0);
            assert_ne!(at, libc::MAP_FAILED);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast(), bytes.len());
            assert_eq!(libc::mprotect(at, bytes.len(), libc::PROT_READ | libc::PROT_EXEC), 0);
            Native(at.cast())
        }
    }

    /// Runs it with these registers but rsp, by number.
    fn run(&self, gpr: &[u64; 16]) {
        // SAFETY: the test's own code. It balances the stack, touches no other memory, and changes no registers but these.
        unsafe {
            asm!(
                "push rbx", "push rbp", "push rcx",
                "mov rcx, [rax + 8]", "mov rdx, [rax + 16]", "mov rbx, [rax + 24]", "mov rbp, [rax + 40]",
                "mov rsi, [rax + 48]", "mov rdi, [rax + 56]", "mov r8, [rax + 64]", "mov r9, [rax + 72]",
                "mov rax, [rax]",
                "call qword ptr [rsp]",
                "lea rsp, [rsp + 8]", "pop rbp", "pop rbx",
                inout("rax") gpr.as_ptr() => _, inout("rcx") self.0 => _, out("rdx") _, out("rsi") _, out("rdi") _,
                out("r8") _, out("r9") _, out("r10") _, out("r11") _,
            );
        }
    }
}

/// The guest's registers for a run of `turns`: rbx counts them, rsp and rsi point at data.
fn registers(turns: u64) -> [u64; 16] {
    let mut gpr = [0; 16];
    (gpr[2], gpr[3], gpr[4], gpr[6]) = (1, turns, DATA + 0x800, DATA + 0x2000);
    gpr
}

/// Runs a guest's loop from the start to its end.
fn turn(guest: &mut Guest, gpr: &[u64; 16]) {
    let s = guest.area.registers_mut();
    (s.gpr, s.rip) = (*gpr, CODE);
    assert_eq!((guest.run(), guest.area.registers().rip), (Left::Interpret, guest.image.stop));
}

/// The same code translated and as it is.
fn both(what: &str, image: &Image, turns: u64, per_turn: u64) -> [Arm; 2] {
    let (mut guest, native, gpr) = (Guest::new(image), Native::new(image), registers(turns));
    let per = (turns * per_turn) as f64;
    [
        Arm { what: format!("{what}, translated"), per, run: Box::new(move || turn(&mut guest, &gpr)) },
        Arm { what: format!("{what}, natively"), per, run: Box::new(move || native.run(&gpr)) },
    ]
}

/// lea rax, [rax + rdx]: leaves the flags, so that they are in the host's only.
const LEA: &[u8] = &[0x48, 0x8d, 0x04, 0x10];
/// add rax, rdx: they can be worked out again.
const ADD: &[u8] = &[0x48, 0x01, 0xd0];
/// The first with cmp edx, 1 behind it, which is true.
const COMPARE: &[u8] = &[0x48, 0x8d, 0x04, 0x10, 0x83, 0xfa, 1];

/// `count` blocks of `body`, block `n` at `place(n)`, that end in what `leave` puts there, to go to the next. Then the loop's end, at
/// `place(count)`.
fn chain(count: u64, body: &[u8], place: impl Fn(u64) -> u64, leave: impl Fn(&mut Image, u64, u64)) -> Image {
    let mut image = Image::default();
    for n in 0..count {
        let at = image.put(place(n), body);
        leave(&mut image, at, place(n + 1));
    }
    image.again(place(count), CODE);
    image
}

/// What it costs to get from one block to the next, by every way the generator and the runtime have. Each block is an instruction
/// or two, so "a block" is that and an exit; the same instructions in one block come first.
#[test]
#[ignore = "a measurement"]
fn speed_of_links() {
    const TURNS: u64 = 20_000;
    let by = |opcode: &'static [u8]| {
        move |image: &mut Image, at, to| {
            image.near(at, opcode, to);
        }
    };
    let jump = by(&[0xe9]);
    // To the page after, at another place in it, and at last back to the first.
    let pages = |n: u64| if n == 8 { CODE + 0x800 } else { CODE + n * 0x1040 };
    let mut arms = Vec::new();
    for (name, body) in [("lea", LEA), ("add", ADD), ("lea and cmp", COMPARE)] {
        let mut image = Image::default();
        let at = image.put(CODE, &body.repeat(8));
        image.again(at, CODE);
        arms.extend(both(&format!("{name}: no exit"), &image, TURNS, 8));
        if body == COMPARE {
            // jne, which leads to a `hlt`, and je
            let (not_taken, taken) = (by(&[0x0f, 0x85]), by(&[0x0f, 0x84]));
            let len = body.len() as u64 + 6;
            let mut image = chain(8, body, |n| CODE + n * len, |image, at, to| not_taken(image, at, to + 0x400));
            image.put(CODE + 0x400, &[0xf4].repeat(0x100));
            arms.extend(both("a branch not taken", &image, TURNS, 8));
            arms.extend(both("a branch taken, forward in the page", &chain(8, body, |n| CODE + n * 64, taken), TURNS, 8));
            arms.extend(both("a branch taken, to another page", &chain(8, body, pages, taken), TURNS, 8));
            continue;
        }
        arms.extend(both(&format!("{name}: a jump forward in the page"), &chain(8, body, |n| CODE + n * 64, jump), TURNS, 8));
        // From the first to the highest, down to the lowest, and from there forward to the loop's end: 8 of 10 blocks poll.
        let down = |n: u64| CODE + [0, 8, 7, 6, 5, 4, 3, 2, 9][n as usize] * 64;
        arms.extend(both(&format!("{name}: a jump back in the page, 6 of 8"), &chain(8, body, down, jump), TURNS, 8));
        arms.extend(both(&format!("{name}: a jump to another page"), &chain(8, body, pages, jump), TURNS, 8));
    }
    // lea rsi, [rip + ...]; jmp rsi
    let indirect = |image: &mut Image, at, to| {
        let at = image.near(at, &[0x48, 0x8d, 0x35], to);
        image.put(at, &[0xff, 0xe6]);
    };
    arms.extend(both("an indirect jump, 8 targets", &chain(8, LEA, |n| CODE + n * 64, indirect), TURNS, 8));
    arms.extend(both("add and an indirect jump, 8 targets", &chain(8, ADD, |n| CODE + n * 64, indirect), TURNS, 8));
    let many = |n: u64| CODE + n * 7 % 512 / 64 * 4096 + n * 7 % 64 * 64 + if n == 512 { 0x8000 } else { 0 };
    arms.extend(both("an indirect jump, 512 targets", &chain(512, LEA, many, indirect), TURNS / 50, 512));
    // Nine addresses, the loop's end among them, that have one entry between them.
    let slot = area::jump_offset(CODE + 0x800);
    let same = |n: u64| {
        // An entry's number has the address's bits 15 to 4 in it.
        let page = CODE + 0x1_0000 * n;
        let at = (page..page + 0xf00).find(|a| area::jump_offset(*a) == slot);
        if n == 0 { CODE } else { at.expect("a place in each page") }
    };
    let image = chain(9, LEA, same, indirect);
    let (mut guest, gpr) = (Guest::new(&image), registers(500));
    let what = "an indirect jump the jump cache doesn't have, out and in".into();
    arms.push(Arm { what, per: 500.0 * 9.0, run: Box::new(move || turn(&mut guest, &gpr)) });
    three_rounds(&mut arms);
}

/// A loop that calls a function that calls the next, `depth` of them, `place(n)` being where function `n` is. Each does `before`,
/// calls, does `after` and returns.
fn nest(depth: u64, place: impl Fn(u64) -> u64, before: &[u8], after: &[u8]) -> Image {
    let mut image = Image::default();
    let at = image.near(CODE, &[0xe8], place(1));
    image.again(at, CODE);
    for n in 1..=depth {
        let mut at = image.put(place(n), before);
        if n < depth {
            at = image.near(at, &[0xe8], place(n + 1));
        }
        let at = image.put(at, after);
        image.put(at, &[0xc3]);
    }
    image
}

/// Pairs of a guest's call and return, against the same bytes run by the CPU itself.
#[test]
#[ignore = "a measurement"]
fn speed_of_returns() {
    let near = |n: u64| CODE + 0x20 * n;
    let far = |n: u64| CODE + 0x1040 * n;
    // push rbp; mov rbp, rsp and six instructions on three registers; three more and pop rbp
    let before =
        [&[0x55, 0x48, 0x89, 0xe5][..], ADD, &[0x48, 0x01, 0xd6], &[0x48, 0x01, 0xd7], ADD, &[0x48, 0x01, 0xd6], &[0x48, 0x01, 0xd7]]
            .concat();
    let after = [ADD, &[0x48, 0x01, 0xd6], &[0x48, 0x01, 0xd7], &[0x5d]].concat();
    let mut arms = Vec::new();
    for depth in [1, 8, 16, 24, 32, 64] {
        let turns = 40_000 / depth;
        arms.extend(both(&format!("call and ret, {depth} deep, in a page"), &nest(depth, near, &[], &[]), turns, depth));
        arms.extend(both(&format!("call and ret, {depth} deep, a page each"), &nest(depth, far, &[], &[]), turns, depth));
        arms.extend(both(&format!("the same behind an add, {depth} deep, in a page"), &nest(depth, near, ADD, &[]), turns, depth));
        arms.extend(both(
            &format!("the same around 12 instructions, {depth} deep, a page each"),
            &nest(depth, far, &before, &after),
            turns,
            depth,
        ));
    }
    // One that goes elsewhere than its call: add qword ptr [rsp], 16; ret
    let mut image = Image::default();
    image.near(CODE, &[0xe8], far(1));
    image.put(far(1), &[0x48, 0x83, 0x04, 0x24, 16, 0xc3]);
    image.again(CODE + 5 + 16, CODE);
    arms.extend(both("call and a ret to elsewhere", &image, 20_000, 1));
    three_rounds(&mut arms);
}

/// Eight blocks in a circle, written by hand as the generator has them and in other forms. Block `here` is entered at 5`here` from another
/// page and at 6`here` from its own; `$arrive` comes before its one instruction, `$leave` and `$rest` behind it. 7 is the next
/// label of a jump over something, and 8 what never runs.
macro_rules! circle {
    ($arrive:expr, $leave:expr, $rest:expr) => {
        code!(
            ".macro simee_block here, next", $arrive, "6\\here\\():", "lea rax, [rax + rdx]", $leave, $rest, ".p2align 4", ".endm",
            "jmp 612f", ".p2align 4",
            "simee_block 12, 13", "simee_block 13, 14", "simee_block 14, 15", "simee_block 15, 16",
            "simee_block 16, 17", "simee_block 17, 18", "simee_block 18, 19", "simee_block 19, 20",
            ".purgem simee_block",
            "520:", "620:", "dec rbx", "jnz 512b", "call qword ptr gs:[{INTERPRET}]",
            "/* {PAGE} {REQUEST} */";
            PAGE = area::USER_PAGES + area::page_offset(PC), REQUEST = area::REQUEST, INTERPRET = area::stub::INTERPRET
        )
    };
}

/// The generator's poll and its check of the page's number, 7 here, which leave the flags alone.
macro_rules! kept {
    (poll) => {
        "mov r11, rcx\n mov ecx, gs:[{REQUEST}]\n jrcxz 7f\n jmp 8f\n 7: mov rcx, r11\n"
    };
    (page) => {
        "mov r11, rcx\n mov ecx, gs:[{PAGE}]\n lea ecx, [rcx - 7]\n jrcxz 7f\n"
    };
}

/// A call of a function in another page and its return, by hand like [`circle`]. The caller is block 60, entered from the loop, the
/// function 62 and what follows the call 61; `$arrive` and `$rest` are around the last two as there. `$save` and `$back` are
/// around the checks, `$look` is at the address returned to, and `$land` where the return arrives. The function and the loop set all
/// flags, so that no turn waits for those of the one before.
macro_rules! pair {
    ($arrive:expr, $rest:expr, $save:expr, $back:expr, $look:expr, $land:expr) => {
        code!(
            ".macro simee_arrive here\n", $arrive, ".endm", ".macro simee_rest here\n", $rest, ".endm",
            ".p2align 4", "60:", $save, "cmp dword ptr gs:[{REQUEST}], 0", "jne 8f",
            "lea r10, [r13 - 8]", "xor r10, gs:[{STACK}]", "cmp r10, 0xff8", "ja 9f", "add r10, gs:[{STACK} + 16]", "97:",
            $back, "mov qword ptr [r10], {NEXT}", "lea r13, [r13 - 8]", "call 562f",
            $land,
            "9: lea r10, [r13 - 8]", "mov r11d, {WORD}", "call qword ptr gs:[{MISS}]", "lea r10, [r10 + r11]", "jmp 97b",
            ".p2align 4", "simee_arrive 61", "661:", "sub rbx, 1", "jnz 60b", "call qword ptr gs:[{INTERPRET}]", "simee_rest 61",
            ".p2align 4", "simee_arrive 62", "662:", "add rsi, rdx", $save, "cmp dword ptr gs:[{REQUEST}], 0", "jne 8f",
            "mov r10, r13", "xor r10, gs:[{STACK}]", "cmp r10, 0xff8", "ja 8f", "add r10, gs:[{STACK} + 16]", "mov r11, [r10]",
            $look, $back, "lea r13, [r13 + 8]", "mov r10d, {MODE}", "ret", "simee_rest 62",
            ".purgem simee_arrive", ".purgem simee_rest", "8: ud2", "/* {PAGE} {SPILL} {SAVED} */";
            PAGE = area::USER_PAGES + area::page_offset(PC), REQUEST = area::REQUEST, INTERPRET = area::stub::INTERPRET,
            MISS = area::stub::MISS, WORD = area::access(USER, 8, true, true), STACK = area::STACK_ENTRY[1], SPILL = area::SPILL,
            SAVED = area::SAVED_FLAGS, MODE = USER.0, NEXT = 0x40_1005
        )
    };
}

/// What other code for the same would cost, to see what a change of the generator could gain. Written by hand, each beside a
/// copy of what the generator emits now, which should cost what it does in [`speed_of_links`] and [`speed_of_returns`].
#[test]
#[ignore = "a measurement"]
fn speed_of_other_ways_to_the_next_block() {
    const TURNS: u64 = 20_000;
    /// The page's check behind the block, which ends in a jump to its start, and in front of it.
    macro_rules! behind {
        () => {
            concat!("5\\here\\():\n", kept!(page), "ud2\n 7: mov rcx, r11\n jmp 6\\here\\()b\n 8: ud2")
        };
    }
    macro_rules! in_front {
        () => {
            concat!("5\\here\\():\n", kept!(page), "jmp 8f\n 7: mov rcx, r11")
        };
    }
    let circles = [
        ("jumps alone", circle!("5\\here\\():", "jmp 5\\next\\()f", "8: ud2")),
        ("as generated", circle!("", concat!(kept!(poll), "jmp 5\\next\\()f"), behind!())),
        ("the page's check in front of the block", circle!(in_front!(), concat!(kept!(poll), "jmp 5\\next\\()f"), "8: ud2")),
        (
            "the poll in that check",
            circle!(
                "5\\here\\(): mov r11, rcx\n mov ecx, gs:[{PAGE}]\n mov r10d, gs:[{REQUEST}]\n lea ecx, [rcx - 7]\n lea rcx, [rcx + r10]\n jrcxz 7f\n jmp 8f\n 7: mov rcx, r11",
                "jmp 5\\next\\()f",
                "8: ud2"
            ),
        ),
        (
            "both with cmp, for a block that needs no flags",
            circle!(
                "5\\here\\(): cmp dword ptr gs:[{REQUEST}], 0\n jne 8f\n cmp dword ptr gs:[{PAGE}], 7\n jne 8f",
                "jmp 5\\next\\()f",
                "8: ud2"
            ),
        ),
    ];

    /// `lahf` and `sahf` around the checks.
    macro_rules! save {
        () => {
            "mov r11, rax\n lahf\n seto al\n mov gs:[{SAVED}], ax\n mov rax, r11"
        };
    }
    // The generator uses r11 here in the call.
    macro_rules! back {
        () => {
            "mov r15, rax\n movzx eax, word ptr gs:[{SAVED}]\n add al, 0x7f\n sahf\n mov rax, r15"
        };
    }
    macro_rules! canonical {
        () => {
            "mov r10, r11\n sar r10, 47\n inc r10\n cmp r10, 1\n ja 8f"
        };
    }
    macro_rules! landing {
        () => {
            "mov gs:[{SPILL}], rcx\n lea ecx, [r10 - {MODE}]\n jrcxz 7f\n jmp 8f\n 7: lea rcx, [r11 - {NEXT}]\n jrcxz 7f\n jmp 8f\n 7: mov rcx, gs:[{SPILL}]\n jmp 561f"
        };
    }
    // The address, then the mode and the page in one, whose differences have 32 bits each and are 0 together only if both are.
    macro_rules! short_landing {
        () => {
            "lea r11, [r11 - {NEXT}]\n lea r10d, [r10 - {MODE}]\n xchg rcx, r11\n jrcxz 7f\n jmp 8f\n 7: mov ecx, gs:[{PAGE}]\n lea ecx, [rcx - 7]\n lea rcx, [rcx + r10]\n jrcxz 7f\n jmp 8f\n 7: mov rcx, r11\n jmp 661f"
        };
    }
    // For BMI2 and a user's return: no instruction but the guest's writes flags. The stack's offset in its page, rotated by 3 and
    // shifted by 9, is 0 only for a multiple of 8 below 4096, and a user's address shifted by 47 is. SPILL + 8 has the stack's page
    // negated, and + 16 what leads from there to the host's; a kept entry could have them in this form.
    let flagless = code!(
        ".p2align 4", "lea r10, [r13 - 8]", "mov r11d, {WORD}", "call qword ptr gs:[{MISS}]",
        "mov r10, gs:[{STACK}]", "mov r11, gs:[{STACK} + 16]", "sub r11, r10", "neg r10",
        "mov gs:[{SPILL} + 8], r10", "mov gs:[{SPILL} + 16], r11",
        ".p2align 4", "60:", "mov r11, rcx", "mov rcx, gs:[{SPILL} + 8]", "mov r10d, 9", "lea rcx, [r13 + rcx - 8]", "rorx rcx, rcx, 3",
        "shrx rcx, rcx, r10", "mov r10d, gs:[{REQUEST}]", "lea rcx, [rcx + r10]", "jrcxz 7f", "jmp 8f",
        "7: mov rcx, r11", "mov r10, gs:[{SPILL} + 16]", "mov qword ptr [r13 + r10 - 8], {NEXT}", "lea r13, [r13 - 8]", "call 562f",
        "lea r10, [r10 - {NEXT}]", "lea ecx, [rcx - {MODE}]", "xchg rcx, r10", "jrcxz 7f", "jmp 8f",
        "7: mov ecx, gs:[{PAGE}]", "lea ecx, [rcx - 7]", "lea rcx, [rcx + r10]", "jrcxz 7f", "jmp 8f",
        "7: mov rcx, r11", "sub rbx, 1", "jnz 60b", "call qword ptr gs:[{INTERPRET}]",
        ".p2align 4", "562: mov r11, rcx", "mov ecx, gs:[{PAGE}]", "lea ecx, [rcx - 7]", "jrcxz 7f", "jmp 8f",
        "7: mov rcx, r11", "add rsi, rdx",
        "mov r11, rcx", "mov rcx, gs:[{SPILL} + 8]", "mov r10d, 9", "lea rcx, [r13 + rcx]", "rorx rcx, rcx, 3", "shrx rcx, rcx, r10",
        "mov r10d, gs:[{REQUEST}]", "lea rcx, [rcx + r10]", "jrcxz 7f", "jmp 8f",
        "7: mov r10, gs:[{SPILL} + 16]", "mov r10, [r13 + r10]", "mov ecx, 47", "shrx rcx, r10, rcx", "jrcxz 7f", "jmp 8f",
        "7: lea r13, [r13 + 8]", "mov ecx, {MODE}", "ret", "8: ud2";
        PAGE = area::USER_PAGES + area::page_offset(PC), REQUEST = area::REQUEST, INTERPRET = area::stub::INTERPRET,
        MISS = area::stub::MISS, WORD = area::access(USER, 8, true, true), STACK = area::STACK_ENTRY[1], SPILL = area::SPILL,
        MODE = USER.0, NEXT = 0x40_1005
    );
    let pairs = [
        ("as generated", pair!("", behind!(), save!(), back!(), canonical!(), landing!())),
        ("the page's check in front of the block", pair!(in_front!(), "", save!(), back!(), canonical!(), landing!())),
        ("and one check where it lands", pair!(in_front!(), "", save!(), back!(), canonical!(), short_landing!())),
        ("and no flags kept", pair!(in_front!(), "", "", "", canonical!(), short_landing!())),
        ("and any address taken", pair!(in_front!(), "", "", "", "", short_landing!())),
        ("and nothing that writes flags", flagless),
    ];

    let mut arms = Vec::new();
    let circles = circles.map(|(what, code)| (format!("to another page and back, {what}"), code, 8));
    for (what, code, per_turn) in circles.into_iter().chain(pairs.map(|(what, code)| (format!("call and ret, {what}"), code, 1))) {
        let mut rig = Rig::new();
        initial_x87(&mut rig);
        let block = rig.simple(USER, code);
        // The first run forgets the pages of other code.
        let first = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
        assert_eq!(rig.run(first), Left::Interpret);
        rig.area.set_page(&key(PC, USER), USER_PAGE.entry(PC, 6, 0).0, PageId(7));
        let run = move || {
            let s = rig.area.registers_mut();
            (s.gpr[2], s.gpr[3], s.gpr[4]) = (1, TURNS, DATA + 0x800);
            let mut left = rig.run(block);
            while let Left::Miss { va, .. } = left {
                rig.insert(va, 5, 0, USER_PAGE);
                left = rig.resume().expect("where the miss was");
            }
            assert_eq!(left, Left::Interpret);
        };
        arms.push(Arm { what, per: (TURNS * per_turn) as f64, run: Box::new(run) });
    }
    three_rounds(&mut arms);
}

/// The pieces of a call and its return, as the generator has them and in other forms. Each is some lines of assembly; what they have in
/// common is [`turn`]. A piece that finds something wrong goes to 8, which never runs.
macro_rules! piece {
    // What there is now.
    (save) => {
        "mov r11, rax\n lahf\n seto al\n mov gs:[{SAVED}], ax\n mov rax, r11"
    };
    (back_r11) => {
        "mov r11, rax\n movzx eax, word ptr gs:[{SAVED}]\n add al, 0x7f\n sahf\n mov rax, r11"
    };
    (back_r10) => {
        "mov r10, rax\n movzx eax, word ptr gs:[{SAVED}]\n add al, 0x7f\n sahf\n mov rax, r10"
    };
    (poll) => {
        "cmp dword ptr gs:[{REQUEST}], 0\n jne 8f"
    };
    (down) => {
        "lea r10, [r13 - 8]\n xor r10, gs:[{STACK}]\n cmp r10, 0xff8\n ja 8f\n add r10, gs:[{STACK} + 16]"
    };
    (up) => {
        "mov r10, r13\n xor r10, gs:[{STACK}]\n cmp r10, 0xff8\n ja 8f\n add r10, gs:[{STACK} + 16]"
    };
    (store) => {
        "mov qword ptr [r10], {NEXT}\n lea r13, [r13 - 8]"
    };
    (load) => {
        "mov r11, [r10]"
    };
    (canonical) => {
        "mov r10, r11\n sar r10, 47\n inc r10\n cmp r10, 1\n ja 8f"
    };
    (leave) => {
        "lea r13, [r13 + 8]\n mov r10d, {MODE}\n ret"
    };
    (landing) => {
        "mov gs:[{SPILL}], rcx\n lea ecx, [r10 - {MODE}]\n jrcxz 7f\n jmp 8f\n 7: lea rcx, [r11 - {NEXT}]\n jrcxz 7f\n jmp 8f\n 7: mov rcx, gs:[{SPILL}]"
    };
    (to_outer) => {
        "jmp 561f\n .p2align 4\n 661:"
    };
    (outer_61) => {
        ".p2align 2\n 561: mov r11, rcx\n mov ecx, gs:[{PAGE}]\n lea ecx, [rcx - 7]\n jrcxz 7f\n ud2\n 7: mov rcx, r11\n jmp 661b"
    };
    (outer_62) => {
        ".p2align 2\n 562: mov r11, rcx\n mov ecx, gs:[{PAGE}]\n lea ecx, [rcx - 7]\n jrcxz 7f\n ud2\n 7: mov rcx, r11\n jmp 662b"
    };
    // Without one of them.
    (down_unchecked) => {
        "mov r10, r13\n add r10, gs:[{SPILL} + 24]"
    };
    (up_unchecked) => {
        "mov r10, r13\n add r10, gs:[{SPILL} + 32]"
    };
    (loaded) => {
        "mov r11d, {NEXT}"
    };
    (moved) => {
        "lea r13, [r13 - 8]"
    };
    (landing_address) => {
        "mov gs:[{SPILL}], rcx\n lea rcx, [r11 - {NEXT}]\n jrcxz 7f\n jmp 8f\n 7: mov rcx, gs:[{SPILL}]"
    };
    (landing_mode) => {
        "mov gs:[{SPILL}], rcx\n lea ecx, [r10 - {MODE}]\n jrcxz 7f\n jmp 8f\n 7: mov rcx, gs:[{SPILL}]"
    };
    (to_start) => {
        "jmp 661f\n .p2align 4\n 661:"
    };
    // Where the flags are free.
    (is_next) => {
        "cmp r11, {NEXT}\n jne 8f"
    };
    (is_next_long) => {
        "movabs r10, {LONG}\n cmp r11, r10\n jne 8f"
    };
    (is_mode) => {
        "cmp r10d, {MODE}\n jne 8f"
    };
    (is_page) => {
        "cmp dword ptr gs:[{PAGE}], 7\n jne 8f"
    };
    (enter_free) => {
        "562: cmp dword ptr gs:[{PAGE}], 7\n jne 8f"
    };
    // For user code the bits from 47 on are 0, and for the kernel's all 1.
    (user_address) => {
        "mov r10, r11\n shr r10, 47\n jne 8f"
    };
    (store_long) => {
        "movabs r11, {LONG}\n mov [r10], r11\n lea r13, [r13 - 8]"
    };
    // The compare at the return: the host's return address leads to the constant that the call stored, 20 bytes in front of it, and to
    // the mode in a nop in front of that.
    (store_found) => {
        ".byte 0x0f, 0x1f, 0x80\n .long {MODE}\n movabs r11, {LONG}\n mov [r10], r11\n lea r13, [r13 - 8]"
    };
    (find) => {
        "mov r10, [rsp]\n cmp r11, [r10 - 20]\n jne 8f"
    };
    (find_mode) => {
        "cmp dword ptr [r10 - 26], {MODE}\n jne 8f"
    };
    (leave_bare) => {
        "lea r13, [r13 + 8]\n ret"
    };
    // One landing check, and the flags left alone: the address, then the mode and the page in one, whose differences have 32 bits each.
    (landing_short) => {
        "lea r11, [r11 - {NEXT}]\n lea r10d, [r10 - {MODE}]\n xchg rcx, r11\n jrcxz 7f\n jmp 8f\n 7: mov ecx, gs:[{PAGE}]\n lea ecx, [rcx - 7]\n lea rcx, [rcx + r10]\n jrcxz 7f\n jmp 8f\n 7: mov rcx, r11"
    };
}

/// A loop of a call and its return. The caller does `$before`, calls 562 after `$call`, gets back to `$land` and does `$after`; `$behind` is
/// out of line. The function begins with `$arrive`, and `$leave` ends in its `ret`; `$outer` is behind it.
macro_rules! turn {
    ($before:expr, [$($call:expr),*], $go:expr, [$($land:expr),*], $after:expr, [$($behind:expr),*], [$($arrive:expr),*], [$($body:expr),*], [$($leave:expr),*], [$($outer:expr),*]) => {
        code!(
            // The kept entry, and what leads from guest rsp to the host's page: at the call and at the return.
            "lea r10, [r13 - 8]", "mov r11d, {WORD}", "call qword ptr gs:[{MISS}]", "lea r10, [r10 + r11]", "sub r10, r13",
            "mov gs:[{SPILL} + 24], r10", "lea r10, [r10 + 8]", "mov gs:[{SPILL} + 32], r10",
            ".p2align 4", "60:", $before, $($call,)* $go, $($land,)* $after, "sub rbx, 1", "jnz 60b", "call qword ptr gs:[{INTERPRET}]",
            $($behind,)*
            ".p2align 4", $($arrive,)* "662:", $($body,)* $($leave,)* $($outer,)*
            "8: ud2", "/* {PAGE} {REQUEST} {SPILL} {SAVED} {MODE} {NEXT} {LONG} {STACK} */";
            PAGE = area::USER_PAGES + area::page_offset(PC), REQUEST = area::REQUEST, INTERPRET = area::stub::INTERPRET,
            MISS = area::stub::MISS, WORD = area::access(USER, 8, true, true), STACK = area::STACK_ENTRY[1], SPILL = area::SPILL,
            SAVED = area::SAVED_FLAGS, MODE = USER.0, NEXT = 0x40_1005, LONG = 0x7f12_3456_7105u64
        )
    };
}

/// What a function of 14 instructions does around its return: push rbp; push r12; eight sums; cmp edx, 1; jne; pop r12; pop rbp; ret.
macro_rules! function {
    (push) => {
        concat!(piece!(down), "\n mov [r10], rbp\n lea r13, [r13 - 8]\n", piece!(down), "\n mov [r10], r12\n lea r13, [r13 - 8]")
    };
    (work) => {
        "add rax, rdx\n add rsi, rdx\n add rdi, rdx\n add r8, rdx\n add rax, rdx\n add rsi, rdx\n add rdi, rdx\n add r8, rdx\n cmp edx, 1\n jne 8f"
    };
    // mov r8, [rsp + 8]
    (load) => {
        "lea r10, [r13 + 8]\n xor r10, gs:[{STACK}]\n cmp r10, 0xff8\n ja 8f\n add r10, gs:[{STACK} + 16]\n mov r8, [r10]"
    };
    // The two pops and the return's load behind one check.
    (pop_all) => {
        "mov r10, r13\n xor r10, gs:[{STACK}]\n cmp r10, 0xfe8\n ja 8f\n add r10, gs:[{STACK} + 16]\n mov r12, [r10]\n mov rbp, [r10 + 8]\n mov r11, [r10 + 16]\n lea r13, [r13 + 16]"
    };
    (pop) => {
        concat!(piece!(up), "\n mov r12, [r10]\n lea r13, [r13 + 8]\n", piece!(up), "\n mov rbp, [r10]\n lea r13, [r13 + 8]")
    };
}

/// Forty cycles that wait for each other, to see what of a return waits with them.
macro_rules! waits {
    ($what:literal) => {
        concat!(".rept 40\n ", $what, "\n .endr")
    };
}

/// One way to call and return in every surrounding there is a number for. `$again` brings the flags back for what reads them where the call
/// came back, `$landed` saves them there for a load, and `$entered` for the function's first push.
macro_rules! ways {
    ($what:literal, [$($call:expr),*], $go:expr, [$($land:expr),*], $again:expr, $landed:expr, [$($behind:expr),*], [$($arrive:expr),*], $entered:expr, $save:expr, [$($leave:expr),*], [$($outer:expr),*]) => {
        [
            Way::new($what, "alone", turn!("", [$($call),*], $go, [$($land),*], "", [$($behind),*], [$($arrive),*], ["add rsi, rdx"], [$save, $($leave),*], [$($outer),*])),
            Way::new($what, "function", turn!("", [$($call),*], $go, [$($land),*], "", [$($behind),*], [$($arrive),*],
                [$entered, function!(push), function!(work)], [$save, function!(pop), $($leave),*], [$($outer),*])),
            Way::new($what, "function, a load", turn!("", [$($call),*], $go, [$($land,)* $landed], function!(load), [$($behind),*], [$($arrive),*],
                [$entered, function!(push), function!(work)], [$save, function!(pop), $($leave),*], [$($outer),*])),
            Way::new($what, "beside 40", turn!("", [$($call),*], $go, [$($land),*], waits!("lea rdi, [rdi + rdx]"), [$($behind),*], [$($arrive),*], ["add rsi, rdx"], [$save, $($leave),*], [$($outer),*])),
            Way::new($what, "40 and rax", turn!("", [$($call),*], $go, [$($land),*], waits!("lea rax, [rax + rdx]"), [$($behind),*], [$($arrive),*], ["add rsi, rdx"], [$save, $($leave),*], [$($outer),*])),
            Way::new($what, "40 and rcx", turn!("", [$($call),*], $go, [$($land),*], waits!("lea rcx, [rcx + rdx]"), [$($behind),*], [$($arrive),*], ["add rsi, rdx"], [$save, $($leave),*], [$($outer),*])),
            Way::new($what, "40 and rsp", turn!("", [$($call),*], $go, [$($land),*], waits!("lea r13, [r9 + r13]"), [$($behind),*], [$($arrive),*], ["add rsi, rdx"], [$save, $($leave),*], [$($outer),*])),
            Way::new($what, "40 and flags", turn!("add rdi, rdx", [$($call),*], $go, [$($land,)* $again], concat!("adc rdi, 0\n", waits!("lea rdi, [rdi + rdx]")), [$($behind),*],
                [$($arrive),*], ["lea rsi, [rsi + rdx]"], [$save, $($leave),*], [$($outer),*])),
        ]
    };
}

/// A piece of code to time.
struct Way {
    what: &'static str,
    around: &'static str,
    code: &'static [u8],
}

impl Way {
    fn new(what: &'static str, around: &'static str, code: &'static [u8]) -> Way {
        Way { what, around, code }
    }
}

/// The turns of a way's loop, whose code begins `shift` bytes behind a multiple of 64.
fn way(code: &[u8], sums: u64, shift: usize, turns: u64) -> Box<dyn FnMut()> {
    let mut rig = Rig::new();
    initial_x87(&mut rig);
    let first = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    assert_eq!(rig.run(first), Left::Interpret);
    let fill = (64 + shift - rig.code_len() as usize % 64) % 64;
    if fill != 0 {
        rig.simple(USER, &[0xcc].repeat(fill));
    }
    let block = rig.simple(USER, code);
    assert_eq!(rig.code_len() as usize % 64, (shift + code.len().next_multiple_of(16)) % 64);
    rig.area.set_page(&key(PC, USER), USER_PAGE.entry(PC, 6, 0).0, PageId(7));
    Box::new(move || {
        let s = rig.area.registers_mut();
        s.gpr = [0; 16];
        (s.gpr[2], s.gpr[3], s.gpr[4]) = (1, turns, DATA + 0x800);
        let mut left = rig.run(block);
        while let Left::Miss { va, .. } = left {
            rig.insert(va, 5, 0, USER_PAGE);
            left = rig.resume().expect("where the miss was");
        }
        assert_eq!(left, Left::Interpret);
        let s = rig.area.registers();
        assert_eq!((s.gpr[3], s.gpr[4], s.gpr[6]), (0, DATA + 0x800, sums * turns), "it came back each time");
    })
}

/// What a guest's return costs, taken apart, and what it would in other forms: written by hand from the generator's pieces, in several
/// surroundings. "alone" is a loop of an empty function, bound by how much there is of it; "beside 40" has forty cycles of other work a
/// turn, which hide what only takes room; "40 and rax" has them wait for rax and it for them, and so on, so that what is left over the
/// native loop is what rax, rcx, rsp or the flags wait for a call and its return.
#[test]
#[ignore = "a measurement"]
fn speed_of_ways_to_return() {
    const TURNS: u64 = 10_000;
    macro_rules! now {
        ($what:literal, [$($call:expr),*], $go:expr, [$($land:expr),*], [$($leave:expr),*]) => {
            ways!($what, [$($call),*], $go, [$($land),*], "", piece!(save), [piece!(outer_61)], [], piece!(save), piece!(save), [$($leave),*], [piece!(outer_62)])
        };
    }
    /// The call as it is now, and the flags in the area where the return lands.
    macro_rules! saved {
        ($what:literal, [$($land:expr),*], [$($leave:expr),*]) => {
            ways!($what, [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)], "call 562f", [$($land),*], piece!(back_r11), "", [], [],
                piece!(save), piece!(save), [$($leave),*], [piece!(outer_62)])
        };
    }
    /// The flags in the area at the function's entry too.
    macro_rules! both_saved {
        ($what:literal, [$($call:expr),*], [$($land:expr),*], [$($arrive:expr),*], [$($leave:expr),*]) => {
            ways!($what, [$($call),*], "call 562f", [$($land),*], piece!(back_r11), "", [], [$($arrive),*], "", piece!(save), [$($leave),*], [])
        };
    }
    /// With one check for the function's pops and the return's load.
    macro_rules! grouped {
        ($what:literal, [$($call:expr),*], [$($land:expr),*], $landed:expr, [$($behind:expr),*], [$($arrive:expr),*], $entered:expr, [$($leave:expr),*], [$($outer:expr),*]) => {
            [
                Way::new($what, "function", turn!("", [$($call),*], "call 562f", [$($land),*], "", [$($behind),*], [$($arrive),*],
                    [$entered, function!(push), function!(work)], [piece!(save), $($leave),*], [$($outer),*])),
                Way::new($what, "function, a load", turn!("", [$($call),*], "call 562f", [$($land,)* $landed], function!(load), [$($behind),*], [$($arrive),*],
                    [$entered, function!(push), function!(work)], [piece!(save), $($leave),*], [$($outer),*])),
            ]
        };
    }
    let mut ways: Vec<Way> = [
        now!(
            "as generated",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        // One part less.
        now!(
            "less: the call's poll",
            [piece!(save), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        now!(
            "less: the call's stack check",
            [piece!(save), piece!(poll), piece!(down_unchecked), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        now!(
            "less: flags kept over the call's checks",
            [piece!(poll), piece!(down), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        now!(
            "less: the guest's push",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(moved)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(loaded), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        now!(
            "less: the return's poll",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            [piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        now!(
            "less: the return's stack check",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            [piece!(poll), piece!(up_unchecked), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        now!(
            "less: the return's canonical check",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(load), piece!(back_r10), piece!(leave)]
        ),
        ways!(
            "less: flags kept over the return's checks",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_outer)],
            "",
            piece!(save),
            [piece!(outer_61)],
            [],
            piece!(save),
            "",
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(leave)],
            [piece!(outer_62)]
        ),
        now!(
            "less: the mode at the landing",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing_address), piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave_bare)]
        ),
        now!(
            "less: the address at the landing",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing_mode), piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        now!(
            "less: both at the landing",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(to_outer)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave_bare)]
        ),
        now!(
            "less: the page behind the landing",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing), piece!(to_start)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        now!(
            "less: mode, address and page",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(to_start)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave_bare)]
        ),
        ways!(
            "less: the function's page",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 662f",
            [piece!(landing), piece!(to_outer)],
            "",
            piece!(save),
            [piece!(outer_61)],
            [],
            piece!(save),
            piece!(save),
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)],
            []
        ),
        now!(
            "less: the host's call and ret",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "jmp 562f\n 563:",
            [piece!(landing), piece!(to_outer)],
            [
                piece!(poll),
                piece!(up),
                piece!(load),
                piece!(canonical),
                piece!(back_r10),
                "lea r13, [r13 + 8]\n mov r10d, {MODE}\n jmp 563b"
            ]
        ),
        ways!(
            "only the guest's own",
            [piece!(down_unchecked), piece!(store)],
            "call 662f",
            [],
            "",
            "",
            [],
            [],
            "",
            "",
            [piece!(up_unchecked), piece!(load), piece!(leave_bare)],
            []
        ),
        // Other forms. The flags stay in the host's over the return.
        now!(
            "one check at the landing, by jrcxz",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
            "call 562f",
            [piece!(landing_short), piece!(to_start)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(back_r10), piece!(leave)]
        ),
        ways!(
            "compared at the return, page by order",
            [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store_found)],
            "call 562f",
            [],
            "",
            piece!(save),
            [],
            [],
            piece!(save),
            piece!(save),
            [piece!(poll), piece!(up), piece!(load), piece!(find), piece!(find_mode), piece!(back_r10), piece!(leave_bare)],
            [piece!(outer_62)]
        ),
        // They stay in the area.
        saved!(
            "saved: compares, then a jump",
            [piece!(is_next), piece!(is_mode), piece!(is_page), piece!(to_start)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(leave)]
        ),
        saved!(
            "saved: compares, flags back, a jump",
            [piece!(is_next), piece!(is_mode), piece!(is_page), piece!(back_r11), piece!(to_start)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(leave)]
        ),
        saved!(
            "saved: compares, and on",
            [piece!(is_next), piece!(is_mode), piece!(is_page)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(leave)]
        ),
        saved!(
            "the same, canonical by one shift",
            [piece!(is_next), piece!(is_mode), piece!(is_page)],
            [piece!(poll), piece!(up), piece!(load), piece!(user_address), piece!(leave)]
        ),
        saved!(
            "the same, canonical by the compare",
            [piece!(is_next), piece!(is_mode), piece!(is_page)],
            [piece!(poll), piece!(up), piece!(load), piece!(leave)]
        ),
        saved!(
            "the same, and the page by order",
            [piece!(is_next), piece!(is_mode)],
            [piece!(poll), piece!(up), piece!(load), piece!(leave)]
        ),
        saved!("the same, and the poll in the stack's tag", [piece!(is_next), piece!(is_mode)], [piece!(up), piece!(load), piece!(leave)]),
        // And at the call.
        both_saved!(
            "saved both ways",
            [piece!(save), piece!(poll), piece!(down), piece!(store)],
            [piece!(is_next), piece!(is_mode), piece!(is_page)],
            [piece!(enter_free)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(leave)]
        ),
        both_saved!(
            "saved both ways, then a jump",
            [piece!(save), piece!(poll), piece!(down), piece!(store)],
            [piece!(is_next), piece!(is_mode), piece!(is_page), piece!(to_start)],
            [piece!(enter_free)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(leave)]
        ),
        // Where the function and what is behind the call both want them in the host's: the function brings them back, and saves them
        // for its own first push.
        ways!(
            "saved both ways, wanted at both ends",
            [piece!(save), piece!(poll), piece!(down), piece!(store)],
            "call 562f",
            [piece!(is_next), piece!(is_mode), piece!(is_page), piece!(back_r11), piece!(to_start)],
            "",
            piece!(save),
            [],
            [piece!(enter_free), piece!(back_r11)],
            piece!(save),
            piece!(save),
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(leave)],
            []
        ),
        both_saved!(
            "saved both ways, addresses of 64 bits",
            [piece!(save), piece!(poll), piece!(down), piece!(store_long)],
            [piece!(is_mode), piece!(is_next_long), piece!(is_page)],
            [piece!(enter_free)],
            [piece!(poll), piece!(up), piece!(load), piece!(canonical), piece!(leave)]
        ),
        both_saved!(
            "saved both ways, canonical by the compare",
            [piece!(save), piece!(poll), piece!(down), piece!(store)],
            [piece!(is_next), piece!(is_mode), piece!(is_page)],
            [piece!(enter_free)],
            [piece!(poll), piece!(up), piece!(load), piece!(leave)]
        ),
        both_saved!(
            "and the page by order, polls in the tag",
            [piece!(save), piece!(down), piece!(store)],
            [piece!(is_next), piece!(is_mode)],
            [piece!(enter_free)],
            [piece!(up), piece!(load), piece!(leave)]
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    ways.extend(grouped!(
        "as generated, one check for pops and return",
        [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
        [piece!(landing), piece!(to_outer)],
        piece!(save),
        [piece!(outer_61)],
        [],
        piece!(save),
        [piece!(poll), function!(pop_all), piece!(canonical), piece!(back_r10), piece!(leave)],
        [piece!(outer_62)]
    ));
    ways.extend(grouped!(
        "saved: compares, and on, one check for pops and return",
        [piece!(save), piece!(poll), piece!(down), piece!(back_r11), piece!(store)],
        [piece!(is_next), piece!(is_mode), piece!(is_page)],
        "",
        [],
        [],
        piece!(save),
        [piece!(poll), function!(pop_all), piece!(canonical), piece!(leave)],
        [piece!(outer_62)]
    ));
    ways.extend(grouped!(
        "saved both ways, one check for pops and return",
        [piece!(save), piece!(poll), piece!(down), piece!(store)],
        [piece!(is_next), piece!(is_mode), piece!(is_page)],
        "",
        [],
        [piece!(enter_free)],
        "",
        [piece!(poll), function!(pop_all), piece!(canonical), piece!(leave)],
        []
    ));

    // The same loops as guest code, for the CPU and for the generator.
    // lea r, [r + rdx], which no CPU does ahead of time as it may a sum with a constant.
    let lea = |modrm: u8, sib: u8| [0x48, 0x8d, modrm, sib].repeat(40);
    // lea rsp, [rsp + r9]
    let same_rsp = [0x4a, 0x8d, 0x24, 0x0c].repeat(40);
    let sum = &[0x48, 0x01, 0xd6][..];
    let sums = [ADD, sum, &[0x48, 0x01, 0xd7], &[0x49, 0x01, 0xd0]].concat();
    let function = [&[0x55, 0x41, 0x54], &*sums, &sums, &[0x83, 0xfa, 1, 0x0f, 0x85, 0x40, 0, 0, 0, 0x41, 0x5c, 0x5d]].concat();
    let guests = [
        ("alone", 1u64, &[][..], vec![], sum),
        ("function", 2, &[][..], vec![], &function[..]),
        // mov r8, [rsp + 8]
        ("function, a load", 2, &[][..], vec![0x4c, 0x8b, 0x44, 0x24, 8], &function[..]),
        ("beside 40", 1, &[][..], lea(0x3c, 0x17), sum),
        ("40 and rax", 1, &[][..], lea(0x04, 0x10), sum),
        ("40 and rcx", 1, &[][..], lea(0x0c, 0x11), sum),
        ("40 and rsp", 1, &[][..], same_rsp, sum),
        (
            "40 and flags",
            1,
            &[0x48, 0x01, 0xd7][..],
            [&[0x48, 0x83, 0xd7, 0][..], &lea(0x3c, 0x17)].concat(),
            &[0x48, 0x8d, 0x34, 0x16][..],
        ),
    ];
    let mut arms = Vec::new();
    let mut native = Vec::new();
    for (around, _, before, after, body) in &guests {
        let mut image = Image::default();
        let at = image.put(CODE, before);
        let at = image.near(at, &[0xe8], CODE + 0x1040);
        let at = image.put(at, after);
        image.again(at, CODE);
        let at = image.put(CODE + 0x1040, body);
        image.put(at, &[0xc3]);
        native.push((*around, arms.len() + 1));
        arms.extend(both(&format!("{around}\tthe generator's"), &image, TURNS, 1));
    }
    const SHIFTS: [usize; 4] = [0, 16, 32, 48];
    let first = arms.len();
    for w in &ways {
        let sums = guests.iter().find(|g| g.0 == w.around).expect("its surroundings").1;
        for shift in SHIFTS {
            arms.push(Arm { what: format!("{}\t{}\t+{shift}", w.around, w.what), per: TURNS as f64, run: way(w.code, sums, shift, TURNS) });
        }
    }
    let took = three_rounds(&mut arms);
    println!("TABLE\tcycles a turn, the median of four places in the code (least to most); over the native loop; bytes of the whole loop");
    for (around, at) in &native {
        println!("TABLE\t{around}\tnatively\t{:.2}", took[*at]);
        println!("TABLE\t{around}\tby the generator\t{:.2}\t{:+.2}", took[at - 1], took[at - 1] - took[*at]);
    }
    for (i, w) in ways.iter().enumerate() {
        let mut each = took[first + i * SHIFTS.len()..][..SHIFTS.len()].to_vec();
        each.sort_by(f64::total_cmp);
        let (middle, own) = ((each[1] + each[2]) / 2.0, native.iter().find(|n| n.0 == w.around).expect("natively").1);
        println!(
            "TABLE\t{}\t{}\t{middle:.2}\t({:.2} to {:.2})\t{:+.2}\t{}",
            w.around,
            w.what,
            each[0],
            each[3],
            middle - took[own],
            w.code.len()
        );
    }
}

/// A guest that polls once in a while: the last instruction of its first page goes back to the first, and nothing between them leads
/// back or out. So a pass is as long as it goes without a look at the request word.
struct Page {
    what: String,
    image: Image,
    gpr: [u64; 16],
    /// How many instructions a pass has.
    instructions: usize,
    /// How many times it looks in a pass, at even distances.
    looks: f64,
}

/// `first`, then `unit` of `count` instructions as often as a page has room for.
fn page(what: &str, first: &[u8], unit: &[u8], count: usize) -> Page {
    // What `Image::again` takes.
    let times = (4096 - 10 - first.len()) / unit.len();
    let mut image = Image::default();
    let at = image.put(CODE, &[first, &unit.repeat(times)].concat());
    image.again(at, CODE);
    let mut gpr = registers(0);
    (gpr[1], gpr[8], gpr[9]) = (u64::MAX, DATA, DATA + 1);
    Page { what: what.into(), image, gpr, instructions: times * count, looks: 1.0 }
}

/// Fills data with a chain of `pages` addresses, in an order that no prefetcher knows, each on a page of its own and a line of its
/// own. The first is at `DATA`.
fn chain_of_pages(guest: &Guest, pages: u64) {
    let at = |n: u64| DATA + n * 4096 + n % 60 * 64;
    // A walk through all of them: `pages` is a power of 2, the multiplier 1 modulo 4 and the other odd (Knuth, 3.2.1.2).
    let next = |n: u64| (n * 0x5_4a35 + 0x3_c6ef) % pages;
    let mut n = 0;
    for _ in 0..pages {
        guest.put(at(n), at(next(n)));
        n = next(n);
    }
    assert_eq!(n, 0, "it comes around");
}

/// Runs the page until it was asked to leave `samples` times by another thread, at random moments. Microseconds from right
/// before the request to right after [`Guest::run`] came back, sorted.
fn ask(guest: &mut Guest, pass: Duration, samples: u64) -> Vec<f64> {
    let (turn, asked, clock) = (AtomicU64::new(0), AtomicU64::new(0), Instant::now());
    let now = || clock.elapsed().as_nanos() as u64;
    let remote = guest.area.remote();
    let mut took = Vec::new();
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut x = 0x9e37_79b9_7f4a_7c15u64;
            for n in 1..=samples {
                while turn.load(Ordering::SeqCst) != n {
                    assert!(now() < 120_000_000_000, "the vCPU is gone");
                    std::hint::spin_loop();
                }
                // xorshift64. One to three passes after it went in, and a microsecond for the way there.
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let until =
                    now() + 1000 + pass.as_nanos() as u64 + (2.0 * pass.as_nanos() as f64 * (x >> 32) as f64 / (1u64 << 32) as f64) as u64;
                while now() < until {
                    std::hint::spin_loop();
                }
                asked.store(now(), Ordering::SeqCst);
                remote.request(1);
            }
        });
        for n in 1..=samples {
            turn.store(n, Ordering::SeqCst);
            // A string instruction that sees it leaves for the interpreter, before which a vCPU looks at the word.
            loop {
                let (left, out) = (guest.run(), now());
                if guest.area.take_requests() == 1 {
                    took.push(out.saturating_sub(asked.load(Ordering::SeqCst)) as f64 / 1000.0);
                    break;
                }
                assert!(left == Left::Interpret && guest.area.registers().rip != guest.image.stop, "{left:?} without a request");
            }
        }
    });
    took.sort_by(f64::total_cmp);
    took
}

/// How long translated code goes without a look at the request word. A poll comes before a way back in the page or out of it, so the
/// longest is a page of short and slow instructions, 4,086 at most and a loop's end. What they need here is there but for guest
/// page tables, whose walk a machine adds to each access that misses both TLBs.
#[test]
#[ignore = "a measurement"]
fn speed_of_an_answer_to_a_request() {
    let mut pages = vec![
        page("nop", &[], &[0x90], 1),
        // mov rdx, [rsi+8]; add rax, rdx; cmp rax, rdx; jne to the next: ends of blocks that don't poll
        page("loads, adds and branches", &[], &[0x48, 0x8b, 0x56, 8, 0x48, 0x01, 0xd0, 0x48, 0x39, 0xd0, 0x75, 0], 4),
        page("pop rax", &[0x48, 0x89, 0xf4], &[0x58], 1),
        page("pushfq, popfq", &[], &[0x9c, 0x9d], 2),
        page("div ecx", &[], &[0xf7, 0xf1], 1),
        page("div rcx", &[], &[0x48, 0xf7, 0xf1], 1),
        page("pause", &[], &[0xf3, 0x90], 1),
        page("rdtsc", &[], &[0x0f, 0x31], 1),
        page("mfence", &[], &[0x0f, 0xae, 0xf0], 1),
        page("xchg [rsi], al", &[], &[0x86, 0x06], 1),
        page("cmpxchg16b [rsi]", &[], &[0x48, 0x0f, 0xc7, 0x0e], 1),
        page("fsin", &[], &[0xd9, 0xfe], 1),
        page("fptan, fstp st", &[], &[0xd9, 0xf2, 0xdd, 0xd8], 2),
        page("fld1, fpatan", &[], &[0xd9, 0xe8, 0xd9, 0xf3], 2),
        // Its result gets smaller until it is denormal, and stays that.
        page("fldln2, fyl2x", &[], &[0xd9, 0xed, 0xd9, 0xf1], 2),
        page("fbld, fbstp", &[], &[0xdf, 0x26, 0xdf, 0x36], 2),
        page("fbstp with nothing to store", &[], &[0xdf, 0x36], 1),
        page("fld and fstp of 80 bits", &[], &[0xdb, 0x2e, 0xdb, 0x3e], 2),
        // movups xmm1, [rsi+64], which is denormal
        page("sqrtps, denormal", &[0x0f, 0x10, 0x4e, 0x40], &[0x0f, 0x51, 0xc1], 1),
        page("cvtps2pd, denormal", &[0x0f, 0x10, 0x4e, 0x40], &[0x0f, 0x5a, 0xc1], 1),
        // It loads rsp from where rsp points.
        page("pop rsp, each to a page that the second table has", &[], &[0x5c], 1),
        page("pop rsp, each to a page that neither table has", &[], &[0x5c], 1),
    ];
    // mov rsi, r8; mov rdi, r9; mov ecx, r14d; rep movsb, a byte up: no faster than bytes go. It looks before each page's piece.
    let mut image = Image::default();
    let at = image.put(CODE, &[0x4c, 0x89, 0xc6, 0x4c, 0x89, 0xcf, 0x44, 0x89, 0xf1, 0xf3, 0xa4]);
    image.again(at, CODE);
    let mut gpr = pages[0].gpr;
    gpr[14] = 16 * 4096;
    pages.push(Page { what: "rep movsb onto itself, 16 pages".into(), image, gpr, instructions: 5, looks: 16.0 });

    println!("CPU\t{}\t{:.3} ns a cycle", cpu_name(), cycle());
    println!(
        "instructions, of one pass, and how long it takes without a look; then microseconds from a request to the way out: median, 99th of 100, most"
    );
    for p in &mut pages {
        let mut guest = Guest::new(&p.image);
        for n in 0..4 {
            guest.put(DATA + 0x2040 + 4 * n, 0x0001_2345_0001_2345);
        }
        guest.put(DATA + 0x2000, 0x12_3456_7890);
        if p.what.starts_with("pop rsp") {
            chain_of_pages(&guest, if p.what.contains("neither") { 16384 } else { 2048 });
            p.gpr[4] = DATA;
        }
        // Until everything is translated and linked, the tables are as full as they get, and the operands what they stay.
        let run = |guest: &mut Guest, passes: u64| {
            let mut gpr = p.gpr;
            gpr[3] = passes;
            let started = Instant::now();
            // A string instruction that finds many pages for the first time is the interpreter's, and can go on from there.
            let s = guest.area.registers_mut();
            (s.gpr, s.rip) = (gpr, CODE);
            for _ in 0..100 {
                assert_eq!(guest.run(), Left::Interpret);
                if guest.area.registers().rip == guest.image.stop {
                    return started.elapsed().as_nanos() as f64 / passes as f64;
                }
            }
            panic!("it stays at {:#x}", guest.area.registers().rip)
        };
        let rough = run(&mut guest, 20);
        let passes = ((3e6 / rough) as u64).clamp(4, 10_000);
        let mut rounds = Vec::new();
        for _ in 0..3 {
            let all: Vec<(f64, f64)> = (0..5).map(|_| (cycle(), run(&mut guest, passes))).collect();
            rounds.push((median(all.iter().map(|a| a.1 / a.0).collect()), median(all.iter().map(|a| a.1).collect())));
        }
        let of = |f: fn(&(f64, f64)) -> f64| median(rounds.iter().map(f).collect()) / p.looks;
        let (cycles, ns) = (of(|r| r.0), of(|r| r.1));
        let each: Vec<String> = rounds.iter().map(|r| format!("{:.1}", r.1 / p.looks / 1000.0)).collect();
        let misses = guest.area.misses();

        let s = guest.area.registers_mut();
        (s.gpr, s.rip) = (p.gpr, CODE);
        s.gpr[3] = u64::MAX;
        let took = ask(&mut guest, Duration::from_nanos(ns as u64), 1000);
        println!(
            "{}\t{}\t{:.1} us\t({})\t{cycles:.0} cycles\t{:.1} each\tasked\t{:.2}\t{:.2}\t{:.2}\t{misses} misses before",
            p.what,
            p.instructions,
            ns / 1000.0,
            each.join(" "),
            cycles * p.looks / p.instructions as f64,
            took[500],
            took[990],
            took[999]
        );
    }

    // mov esi, r8d; mov [rsi], al; add esi, edx: the host finds memory for each page, and neither table has any.
    let mut p = page("mov [rsi], al, each to a page the host has no memory for yet", &[0x44, 0x89, 0xc6], &[0x88, 0x06, 0x01, 0xd6], 2);
    (p.gpr[2], p.gpr[3]) = (4096, 1);
    let mut guest = Guest::new(&p.image);
    turn(&mut guest, &p.gpr);
    let mut all = Vec::new();
    for _ in 0..30 {
        guest.discard();
        guest.area.flush(Flush::All);
        let started = Instant::now();
        turn(&mut guest, &p.gpr);
        all.push(started.elapsed().as_nanos() as f64 / 1000.0);
    }
    all.sort_by(f64::total_cmp);
    println!("{}\t{}\t{:.1} us, the median of 30, {:.1} at most", p.what, p.instructions, all[15], all[29]);
}
