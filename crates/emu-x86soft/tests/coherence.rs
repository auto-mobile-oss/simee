//! Does a guest ever run or read what a page or a mapping used to hold? (docs/design/x86-translator.md, piece 13.)
//!
//! What `scripts/qemu/tcg-coherence.c` asks as a Linux program, on the bare machine: page tables, shootdowns and address spaces are the
//! guest's own here. A page has a number in its first word, and at [`FUNCTION`] a function that returns the same one:
//! `mov eax, number; ret`. A check runs the function and reads the word, from the kernel and from user mode, and counts in [`BAD`]
//! what isn't as it was written last.
//!
//! One vCPU, the *lead*, changes pages and mappings. The others either check when they are asked, which is after the interrupt or
//! handshake that software has to send, or (`-running`) run the page without pause. The numbers only grow then, so what they find has
//! to be the lead's last finished one or a later one.
//!
//! Every test prints a line for each way it ran: `<test> <mode> <cpus> vCPUs rounds <n> bad <n>`.
//!
//! By itself it runs a hundredth of the rounds with 1 and 2 vCPUs, for a busy host: whoever waits for another vCPU there may wait for
//! milliseconds each time. All of it, which is what a change to code that changes needs, takes minutes and a host of its own:
//!
//!   SIMEE_X86_FULL=1 cargo test --release -p simee-emu-x86soft --test coherence -- --nocapture --test-threads=1
//!
//! `SIMEE_X86_CPUS=<n>` runs one number of vCPUs alone, up to 8. The `long_` tests take ten times as many rounds again.

mod rig;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{End, Engine};

type Asm = Result<(), IcedError>;

const PAGE: u64 = 0x1000;
/// Where a page's function is.
const FUNCTION: u64 = 64;

// ---- memory

const MEMORY: u64 = 32 << 20;
/// 1 GiB and on: what the tests map. The first 2 MiB of it by 4 KiB pages, the next by whatever the directory says.
const VA: u64 = 0x4000_0000;
const LARGE_VA: u64 = VA + 0x20_0000;
const DIRECTORY: u64 = 0x20_0000;
const PTES: u64 = DIRECTORY + PAGE;
/// With [`How::guard`]: user mode's own addresses for the first 2 MiB, where the code and the stacks are. The kernel's are not for it.
const ALIAS: u64 = 0x1000_0000;
const ALIAS_TABLE: u64 = DIRECTORY + 2 * PAGE;
/// More page tables for [`LARGE_VA`].
const PIECES: u64 = 0x20_4000;
/// Two directories and three page tables for [`GIB_VA`].
const GIB_TABLES: u64 = 0x20_6000;
const GIB_VA: u64 = 0x8000_0000;
/// Four pages for each address space of [`space`].
const SPACES: u64 = 0x21_0000;
/// Tables of the tests' own.
const LIST: u64 = 0x30_0000;
/// 4 KiB frames, 2 MiB of them.
const FRAMES: u64 = 0x40_0000;
const SLED: u64 = 0x60_0000;
const EDGES: u64 = 0x68_0000;
const LOOP: u64 = 0x74_0000;
/// 32-bit code, at each of [`compat`].
const COMPAT: u64 = 0x78_0000;
/// 2 MiB frames, four.
const CHUNKS: u64 = 0x80_0000;
const CHUNK: u64 = 0x20_0000;
const SNIPPETS: u64 = 0x100_0000;

// Words that the vCPUs share.
const ROUNDS: u64 = word(0);
const CHECKS: u64 = word(1);
/// How often something was wrong; then of the first time which check it was, what it found, what it wanted, where, and on which vCPU.
const BAD: u64 = word(2);
/// Goes up with each question of the lead's, which is in [`WHAT`]: rdi, rbp, rcx, rdx and r8 for [`Calls::act`].
const ASKED: u64 = word(3);
const WHAT: u64 = word(5);
const ANSWERS: u64 = word(4);
/// An address and a [`Flush`].
const FLUSH: u64 = word(6);
const FLUSHED: u64 = word(7);
/// The last number that the lead was done with, and the one it is at.
const DONE: u64 = word(8);
const NEXT: u64 = word(9);
const QUIT: u64 = word(10);
const READY: u64 = word(11);
/// Whether user mode may use the page that is checked.
const USER: u64 = word(12);
const GO: u64 = word(13);
/// The PCID for a [`Flush`] by INVPCID.
const FLUSH_PCID: u64 = word(14);
/// By vCPU: where to go on after a page fault and with which rsp, or 0 when none may come; then CR2, the error code, and how many there were.
const FAULT: u64 = word(16);
/// 16 bytes of code that [`By`] brings to their place.
const TEMPLATE: u64 = word(24);
const SOURCE: u64 = word(25);
/// Rounds until the next store of [`untold`].
const WAIT: u64 = word(26);

// Each vCPU has a TSS, for interrupts and faults in user mode.
const TASKS: u64 = SHARED + PAGE;
const TABLE_OF_SEGMENTS: u64 = SHARED + 2 * PAGE;
const SEGMENTS: u64 = TABLE_OF_SEGMENTS + 0x100;
const TASK_STACKS: u64 = SHARED + 0x1_0000;

const SHOOT: u8 = 0x51;
const PCIDE: i32 = 1 << 17;
const SMEP: i32 = 1 << 20;
const SMAP: i32 = 1 << 21;
/// 32-bit code for user mode, and the vector it comes back with.
const UCODE_32: i32 = 0x1b;
const BACK_32: u8 = 0x80;
const NO_FLUSH: u64 = 1 << 63;
const NO_EXECUTE: u64 = 1 << 63;

// ---- how a test runs

#[derive(Clone, Copy, Debug)]
struct How {
    mode: Mode,
    cpus: usize,
    /// Which vCPU changes things. In mixed mode the even ones are translated and the odd ones interpreted.
    lead: usize,
    running: bool,
    code_cache: u32,
    pcid: bool,
    /// CR4.SMEP and CR4.SMAP. The kernel then neither runs what user mode may use, nor touches it without `stac`.
    guard: bool,
    /// User mode runs pages from 32-bit code too.
    compat: bool,
}

impl How {
    fn name(&self) -> &'static str {
        match (self.mode.engine, self.mode.mixed, self.lead) {
            (Engine::Interpret, ..) => "interpreted",
            (_, false, _) => "translated",
            (_, true, 0) => "mixed",
            _ => "mixed-interpreted-lead",
        }
    }
}

/// Every mode with so many vCPUs, but more than 2 only in a full run.
fn ways(cpus: &[usize]) -> Vec<How> {
    ways_up_to(if full() { 4 } else { 2 }, cpus)
}

fn ways_up_to(most: usize, cpus: &[usize]) -> Vec<How> {
    // To try one number of vCPUs alone. A test for 4 can have up to 8.
    let only = std::env::var("SIMEE_X86_CPUS").ok().and_then(|n| n.parse::<usize>().ok());
    let mut all = Vec::new();
    for cpus in match only {
        Some(n @ 5..=8) if cpus.contains(&4) => vec![n],
        _ => cpus.iter().copied().filter(|n| only.map_or(*n <= most, |o| *n == o)).collect(),
    } {
        for mode in modes().into_iter().filter(|m| cpus > 1 || !m.mixed) {
            for lead in 0..if mode.mixed { 2 } else { 1 } {
                all.push(How { mode, cpus, lead, running: false, code_cache: 8 << 20, pcid: false, guard: false, compat: false });
            }
        }
    }
    all
}

/// The same and, with peers, those where they run without pause.
fn both(cpus: &[usize]) -> Vec<How> {
    let asked = ways(cpus);
    let running = asked.iter().filter(|h| h.cpus > 1).map(|h| How { running: true, ..*h });
    asked.iter().copied().chain(running).collect()
}

/// Whether blocks are compared with the interpreter. That allows for other vCPUs' stores, but not for a device's, nor for a page table
/// that changes under the block: the two engines' TLBs may then hold the old and the new entry, which is no mistake.
fn checked() -> bool {
    std::env::var("EMU_X86_CHECK").is_ok_and(|n| n != "0")
}

/// Runs the guest, prints its line, and fails when it found something wrong.
fn drive(test: &str, how: &How, mut g: Guest, floor: u32, beside: impl FnOnce(&Guest) + Send) -> Guest {
    let test = format!("{test}{}{}", if how.pcid { "-pcid" } else { "" }, if how.running { "-running" } else { "" });
    let patience = std::env::var("SIMEE_X86_PATIENCE").ok().and_then(|n| n.parse().ok());
    g.patience = Duration::from_secs(patience.unwrap_or(240));
    let ran = g.run_beside(|| beside(&g));
    let (rounds, bad) = (g.peek(ROUNDS), g.peek(BAD) as u32);
    println!("{test} {} {} vCPUs rounds {rounds} bad {bad}", how.name(), how.cpus);
    let first = || {
        let [which, found_wanted, at, cpu] = [0, 8, 16, 24].map(|n| g.peek(BAD + n));
        let (found, wanted) = (found_wanted as u32, found_wanted >> 32);
        format!("check {}: found {found:x}, not {wanted:x}, at {at:x} on vCPU {cpu}", which >> 32)
    };
    assert_eq!(bad, 0, "{test} {how:?}: {}", first());
    assert!(ran.ends.iter().all(|e| *e == End::Stopped), "{test} {how:?}: {:?}", ran.ends);
    assert!(rounds >= u64::from(floor) && g.peek(CHECKS) > 0, "{test} {how:?}: {rounds} rounds, {} checks", g.peek(CHECKS));
    g
}

/// Blocks were let make stores beside code themselves, where the lead runs any. When they are is up to the vCPUs' timing, so only a full
/// run has enough rounds to ask.
fn was_let_through(g: &Guest, how: &How) {
    if !full() {
        return;
    }
    let stores: u64 = (0..how.cpus).map(|cpu| g.machine.counters(cpu).let_through).sum();
    assert!(matches!(how.name(), "interpreted" | "mixed-interpreted-lead") || stores > 0, "{how:?}");
}

fn alone(_: &Guest) {}

/// For the long variants: ten times as many as the short one's, or as `SIMEE_X86_ROUNDS` has it for a test of 1,000.
fn many(rounds: u32) -> u32 {
    let of_1000 = std::env::var("SIMEE_X86_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(10_000u64);
    (u64::from(rounds) * of_1000 / 1000).clamp(1, 1 << 30) as u32
}

/// A test, and the same for longer.
macro_rules! coherence {
    ($($name:ident, $long:ident, $rounds:expr, $run:expr;)*) => {$(
        #[test]
        fn $name() {
            $run(if full() { times($rounds) } else { u32::max($rounds / 100, 1) });
        }

        #[test]
        #[ignore = "takes a while: run it in release"]
        fn $long() {
            $run(many($rounds));
        }
    )*};
}

coherence! {
    remap, long_remap, 2_000, remaps;
    smc_rewritten, long_smc_rewritten, 10_000, rewrites;
    smc_in_the_running_block, long_smc_in_the_running_block, 60, in_the_running_block;
    smc_over_the_edge_of_a_line, long_smc_over_the_edge_of_a_line, 600, over_the_edge;
    smc_over_two_pages, long_smc_over_two_pages, 1_000, over_two_pages;
    smc_in_both_pages, long_smc_in_both_pages, 1_000, in_both_pages;
    protect_the_second_page, long_protect_the_second_page, 500, protects_the_second;
    smc_beside, long_smc_beside, 3_000, stores_beside;
    smc_in_a_loop, long_smc_in_a_loop, 20_000, in_a_loop;
    smc_of_forgotten_blocks, long_smc_of_forgotten_blocks, 20_000, forgotten;
    smc_of_retired_blocks, long_smc_of_retired_blocks, 20_000, retired;
    smc_of_untold_blocks, long_smc_of_untold_blocks, 20_000, untold;
    smc_page_reused, long_smc_page_reused, 5_000, reuses;
    first_translation, long_first_translation, 20_000, first_translations;
    device, long_device, 2_000, devices;
    alias, long_alias, 1_000, aliases;
    shared, long_shared, 500, shared_blocks;
    protect, long_protect, 500, protects;
    cow, long_cow, 300, cows;
    huge, long_huge, 100, huges;
    switch, long_switch, 60, switches;
    guard, long_guard, 20, guards;
    invpcid, long_invpcid, 200, invpcids;
    compat, long_compat, 5_000, compats;
    gib, long_gib, 100, gibs;
}

// ---- the guest around a test

/// Routines of the guest's. All but the flags, and rax, rbx, rcx, rdx, r8, r10 and r11, stay as they were.
#[derive(Clone, Copy)]
struct Calls {
    /// The page at rdi has the number ebp.
    exact: CodeLabel,
    /// It has ebp or a later one, up to what is at r9.
    least: CodeLabel,
    /// By r8d, one of [`act`].
    act: CodeLabel,
    /// The same by every vCPU.
    ask: CodeLabel,
    /// Every vCPU drops what [`FLUSH`] says.
    shoot: CodeLabel,
    /// Counts what is in eax as wrong, where ebp was wanted. r8d says which check it was.
    wrong: CodeLabel,
}

mod act {
    /// [`super::Calls::exact`].
    pub const EXACT: i32 = 0;
    /// The access ecx (`STORE` of ebp, `FETCH` or `READ`, and `USER`) at rdi ends with the error code edx, or -1 for none.
    pub const MUST: i32 = 1;
    /// Loads CR3 from rdi.
    pub const SPACE: i32 = 2;
    /// The function at rdi returns ebp.
    pub const CALL: i32 = 3;
    /// Has CR4.SMEP and CR4.SMAP as in rdi.
    pub const GUARD: i32 = 4;
    /// [`CALL`] in user mode.
    pub const USER_CALL: i32 = 5;
}

const STORE: i32 = 0;
const FETCH: i32 = 1;
const READ: i32 = 2;
const BY_USER: i32 = 4;
/// Between `stac` and `clac`.
const WITH_AC: i32 = 8;

/// How entries of the TLB are dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flush {
    /// That address's.
    Invlpg,
    /// All that aren't global.
    Cr3,
    /// None: a serializing instruction.
    Nothing,
    /// INVPCID, by its types: an address's under [`FLUSH_PCID`], all under that, all, and all that aren't global.
    One,
    Context,
    Every,
    NotGlobal,
}

/// A label, and an instruction of its own: two at one place are more than the assembler takes.
fn at(a: &mut CodeAssembler, label: &mut CodeLabel) -> Asm {
    a.set_label(label)?;
    a.nop()
}

fn cpuid(a: &mut CodeAssembler) -> Asm {
    a.xor(eax, eax)?;
    a.cpuid()
}

/// `mov eax, value; ret` and the word, to the page at `page`.
fn fill(a: &mut CodeAssembler, page: AsmMemoryOperand, value: AsmRegister32) -> Asm {
    a.mov(dword_ptr(page), value)?;
    a.mov(byte_ptr(page + FUNCTION as i32), 0xb8)?;
    a.mov(dword_ptr(page + FUNCTION as i32 + 1), value)?;
    a.mov(byte_ptr(page + FUNCTION as i32 + 5), 0xc3)
}

/// The next number for a page that others run: each store leaves a whole function.
fn renumber(a: &mut CodeAssembler, page: AsmMemoryOperand, value: AsmRegister32) -> Asm {
    a.mov(dword_ptr(page + FUNCTION as i32 + 1), value)?;
    a.mov(dword_ptr(page), value)
}

fn place(at: u64) -> AsmMemoryOperand {
    ptr(at)
}

fn code_for(number: u32) -> [u8; 6] {
    let [a, b, c, d] = number.to_le_bytes();
    [0xb8, a, b, c, d, 0xc3]
}

/// [`fill`], before the guest runs.
fn put(g: &Guest, page: u64, number: u32) {
    g.ram.write(page, &number.to_le_bytes()).expect("in RAM");
    g.ram.write(page + FUNCTION, &code_for(number)).expect("in RAM");
}

/// Unless eax is right, counts it as check `which`.
fn judge(a: &mut CodeAssembler, wrong: CodeLabel, which: i32, exact: bool) -> Asm {
    let (mut good, mut bad) = (a.create_label(), a.create_label());
    a.cmp(eax, ebp)?;
    if exact {
        a.je(good)?;
    } else {
        a.jb(bad)?;
        a.cmp(eax, dword_ptr(r9))?;
        a.jbe(good)?;
    }
    at(a, &mut bad)?;
    a.mov(r8d, which)?;
    a.call(wrong)?;
    at(a, &mut good)
}

/// Goes on at `to` in user mode, with r10 for the way back.
fn to_user(a: &mut CodeAssembler, how: &How, to: CodeLabel, back: CodeLabel) -> Asm {
    a.lea(r10, qword_ptr(back))?;
    a.pushfq()?;
    a.pop(r11)?;
    a.lea(rcx, qword_ptr(to))?;
    if how.guard {
        a.add(rcx, ALIAS as i32)?;
        a.add(rsp, ALIAS as i32)?;
    }
    a.sysretq()
}

/// Goes on at `to` in 32-bit user mode, with r10 for the way back.
fn to_compat(a: &mut CodeAssembler, to: u64, back: CodeLabel) -> Asm {
    a.lea(r10, qword_ptr(back))?;
    a.mov(rax, rsp)?;
    a.push(i32::from(UDATA))?;
    a.push(rax)?;
    a.pushfq()?;
    a.push(UCODE_32)?;
    a.push(to as i32)?;
    a.iretq()
}

fn checker(
    a: &mut CodeAssembler,
    how: &How,
    mut label: CodeLabel,
    wrong: CodeLabel,
    user: CodeLabel,
    near: Option<u64>,
    exact: bool,
) -> Asm {
    let first = if exact { 0 } else { 10 };
    let (mut far, mut back, mut done) = (a.create_label(), a.create_label(), a.create_label());
    let (mut by_user, mut compat) = (a.create_label(), a.create_label());
    at(a, &mut label)?;
    if how.guard {
        // The kernel may read what is user mode's, but not run it.
        a.cmp(dword_ptr(USER), 0)?;
        a.je(far)?;
        a.stac()?;
        a.mov(eax, dword_ptr(rdi))?;
        a.clac()?;
        judge(a, wrong, first + 3, exact)?;
        a.jmp(by_user)?;
    }
    if let Some(page) = near {
        // A direct call: its block gets linked to the function's.
        a.cmp(edi, page as u32)?;
        a.jne(far)?;
        a.call(page + FUNCTION)?;
        judge(a, wrong, first + 1, exact)?;
    }
    at(a, &mut far)?;
    a.lea(rax, qword_ptr(rdi + FUNCTION as i32))?;
    a.call(rax)?;
    judge(a, wrong, first + 2, exact)?;
    a.mov(eax, dword_ptr(rdi))?;
    judge(a, wrong, first + 3, exact)?;
    a.cmp(dword_ptr(USER), 0)?;
    a.je(done)?;
    at(a, &mut by_user)?;
    to_user(a, how, user, back)?;
    at(a, &mut back)?;
    a.mov(eax, edx)?;
    judge(a, wrong, first + 4, exact)?;
    a.mov(eax, ebx)?;
    judge(a, wrong, first + 5, exact)?;
    if how.compat {
        to_compat(a, COMPAT + compat::RUN, compat)?;
        at(a, &mut compat)?;
        a.mov(eax, edx)?;
        judge(a, wrong, first + 7, exact)?;
        a.mov(eax, ebx)?;
        judge(a, wrong, first + 8, exact)?;
    }
    at(a, &mut done)?;
    a.lock().inc(dword_ptr(CHECKS))?;
    a.ret()
}

/// The routines, and the handlers of the shootdown and of page faults, which are returned.
fn routines(a: &mut CodeAssembler, how: &How, near: Option<u64>, c: &Calls) -> Result<[CodeLabel; 4], IcedError> {
    let (mut shot, mut fault, mut system, mut back_32) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
    let (mut drop_it, mut user) = (a.create_label(), a.create_label());
    let Calls { exact, least, act: mut do_it, mut ask, mut shoot, mut wrong } = *c;

    at(a, &mut system)?;
    if how.guard {
        a.sub(rsp, ALIAS as i32)?;
    }
    a.push(r11)?;
    a.popfq()?;
    a.jmp(r10)?;

    // Its frame has the flags and the stack from before the way there.
    at(a, &mut back_32)?;
    a.mov(rax, qword_ptr(rsp + 16))?;
    a.mov(rsp, qword_ptr(rsp + 24))?;
    a.push(rax)?;
    a.popfq()?;
    a.jmp(r10)?;

    at(a, &mut user)?;
    a.lea(rax, qword_ptr(rdi + FUNCTION as i32))?;
    a.call(rax)?;
    if how.compat {
        a.call(COMPAT + compat::BOTH)?;
    } else {
        a.mov(edx, eax)?;
    }
    a.mov(ebx, dword_ptr(rdi))?;
    a.syscall()?;
    checker(a, how, exact, wrong, user, near, true)?;
    checker(a, how, least, wrong, user, near, false)?;

    at(a, &mut wrong)?;
    a.push(rax)?;
    a.push(rcx)?;
    a.mov(ecx, eax)?;
    a.lock().inc(dword_ptr(BAD))?;
    a.xor(eax, eax)?;
    a.lock().cmpxchg(dword_ptr(BAD + 4), r8d)?;
    let mut later = a.create_label();
    a.jne(later)?;
    a.mov(dword_ptr(BAD + 8), ecx)?;
    a.mov(dword_ptr(BAD + 12), ebp)?;
    a.mov(qword_ptr(BAD + 16), rdi)?;
    a.mov(qword_ptr(BAD + 24), r15)?;
    at(a, &mut later)?;
    a.pop(rcx)?;
    a.pop(rax)?;
    a.ret()?;

    // What each vCPU does when it is asked.
    let (mut must, mut space, mut guard) = (a.create_label(), a.create_label(), a.create_label());
    let (mut user_call, mut called, mut returned) = (a.create_label(), a.create_label(), a.create_label());
    at(a, &mut do_it)?;
    a.test(r8d, r8d)?;
    a.je(exact)?;
    a.cmp(r8d, act::MUST)?;
    a.je(must)?;
    a.cmp(r8d, act::SPACE)?;
    a.je(space)?;
    a.cmp(r8d, act::GUARD)?;
    a.je(guard)?;
    a.cmp(r8d, act::USER_CALL)?;
    a.je(user_call)?;
    // Some of the functions tell what they were by the carry flag.
    a.clc()?;
    a.call(rdi)?;
    judge(a, wrong, 6, true)?;
    a.lock().inc(dword_ptr(CHECKS))?;
    a.ret()?;
    at(a, &mut user_call)?;
    to_user(a, how, called, returned)?;
    at(a, &mut called)?;
    a.call(rdi)?;
    a.syscall()?;
    at(a, &mut returned)?;
    judge(a, wrong, 9, true)?;
    a.lock().inc(dword_ptr(CHECKS))?;
    a.ret()?;
    at(a, &mut space)?;
    a.mov(cr3, rdi)?;
    a.ret()?;
    at(a, &mut guard)?;
    a.mov(rax, cr4)?;
    a.and(eax, !(SMEP | SMAP))?;
    a.or(rax, rdi)?;
    a.mov(cr4, rax)?;
    a.ret()?;

    let (mut access, mut from_user, mut in_user) = (a.create_label(), a.create_label(), a.create_label());
    let (mut passed, mut caught, mut verdict) = (a.create_label(), a.create_label(), a.create_label());
    at(a, &mut must)?;
    a.push(rdx)?;
    a.push(rcx)?;
    a.mov(ebx, r15d)?;
    a.shl(ebx, 6)?;
    a.add(ebx, FAULT as i32)?;
    a.lea(rax, qword_ptr(caught))?;
    a.mov(qword_ptr(rbx), rax)?;
    a.mov(qword_ptr(rbx + 8), rsp)?;
    a.test(ecx, BY_USER)?;
    a.jnz(from_user)?;
    if how.guard {
        let mut without = a.create_label();
        a.test(ecx, WITH_AC)?;
        a.jz(without)?;
        a.stac()?;
        at(a, &mut without)?;
    }
    a.call(access)?;
    a.jmp(passed)?;
    at(a, &mut from_user)?;
    a.mov(r8d, ecx)?;
    to_user(a, how, in_user, passed)?;
    at(a, &mut in_user)?;
    a.mov(ecx, r8d)?;
    a.call(access)?;
    a.syscall()?;
    at(a, &mut passed)?;
    a.mov(qword_ptr(rbx), 0)?;
    a.mov(eax, -1)?;
    a.jmp(verdict)?;
    at(a, &mut caught)?;
    a.mov(eax, dword_ptr(rbx + 24))?;
    a.cmp(qword_ptr(rbx + 16), rdi)?;
    a.je(verdict)?;
    // The fault was another address's.
    a.mov(eax, dword_ptr(rbx + 16))?;
    at(a, &mut verdict)?;
    if how.guard {
        a.clac()?;
    }
    a.pop(rcx)?;
    a.pop(rdx)?;
    a.push(rbp)?;
    a.mov(ebp, edx)?;
    let mut right = a.create_label();
    a.cmp(eax, ebp)?;
    a.je(right)?;
    a.lea(r8d, dword_ptr(rcx + 20))?;
    a.call(wrong)?;
    at(a, &mut right)?;
    a.pop(rbp)?;
    a.lock().inc(dword_ptr(CHECKS))?;
    a.ret()?;
    let (mut store, mut read) = (a.create_label(), a.create_label());
    at(a, &mut access)?;
    a.and(ecx, 3)?;
    a.jz(store)?;
    a.cmp(ecx, READ)?;
    a.je(read)?;
    a.jmp(rdi)?;
    at(a, &mut store)?;
    a.mov(dword_ptr(rdi), ebp)?;
    a.ret()?;
    at(a, &mut read)?;
    a.mov(eax, dword_ptr(rdi))?;
    a.ret()?;

    let others = how.cpus as i32 - 1;
    at(a, &mut ask)?;
    if others > 0 {
        for (n, r) in [rdi, rbp, rcx, rdx, r8].into_iter().enumerate() {
            a.mov(qword_ptr(WHAT + 8 * n as u64), r)?;
        }
        a.mov(dword_ptr(ANSWERS), 0)?;
        a.lock().inc(dword_ptr(ASKED))?;
    }
    a.call(do_it)?;
    if others > 0 {
        wait_for(a, ANSWERS, others)?;
    }
    a.ret()?;

    at(a, &mut shoot)?;
    a.mov(dword_ptr(FLUSHED), 0)?;
    a.call(drop_it)?;
    if others > 0 {
        icr(a, 0, 0xc_4000 | u32::from(SHOOT))?;
        wait_for(a, FLUSHED, others)?;
    }
    a.ret()?;
    let (mut all, mut more, mut nothing) = (a.create_label(), a.create_label(), a.create_label());
    at(a, &mut drop_it)?;
    a.cmp(dword_ptr(FLUSH + 8), Flush::Cr3 as i32)?;
    a.je(all)?;
    a.ja(more)?;
    a.mov(rax, qword_ptr(FLUSH))?;
    a.invlpg(byte_ptr(rax))?;
    a.ret()?;
    at(a, &mut all)?;
    a.mov(rax, cr3)?;
    a.mov(cr3, rax)?;
    a.ret()?;
    at(a, &mut more)?;
    a.mov(ecx, dword_ptr(FLUSH + 8))?;
    a.sub(ecx, Flush::One as i32)?;
    a.jb(nothing)?;
    a.push(qword_ptr(FLUSH))?;
    a.push(qword_ptr(FLUSH_PCID))?;
    a.invpcid(rcx, xmmword_ptr(rsp))?;
    a.add(rsp, 16)?;
    a.ret()?;
    at(a, &mut nothing)?;
    cpuid(a)?;
    a.ret()?;

    let kept = [rax, rbx, rcx, rdx, rsi];
    at(a, &mut shot)?;
    for r in kept {
        a.push(r)?;
    }
    a.call(drop_it)?;
    // For who has no other way to know what is done.
    a.mov(r14d, dword_ptr(DONE))?;
    a.lock().inc(dword_ptr(FLUSHED))?;
    a.mov(esi, APIC as u32)?;
    eoi(a)?;
    for r in kept.into_iter().rev() {
        a.pop(r)?;
    }
    a.iretq()?;

    let mut unexpected = a.create_label();
    at(a, &mut fault)?;
    a.push(rax)?;
    a.push(rbx)?;
    a.mov(ebx, r15d)?;
    a.shl(ebx, 6)?;
    a.add(ebx, FAULT as i32)?;
    a.mov(rax, qword_ptr(rbx))?;
    a.test(rax, rax)?;
    a.jz(unexpected)?;
    // Over rbx, rax and the error code: RIP, CS, RFLAGS, RSP and SS.
    a.mov(qword_ptr(rsp + 24), rax)?;
    a.mov(qword_ptr(rsp + 32), i32::from(KCODE))?;
    a.mov(rax, qword_ptr(rbx + 8))?;
    a.mov(qword_ptr(rsp + 48), rax)?;
    a.mov(qword_ptr(rsp + 56), i32::from(KDATA))?;
    a.mov(rax, cr2)?;
    a.mov(qword_ptr(rbx + 16), rax)?;
    a.mov(rax, qword_ptr(rsp + 16))?;
    a.mov(qword_ptr(rbx + 24), rax)?;
    a.inc(dword_ptr(rbx + 32))?;
    a.mov(qword_ptr(rbx), 0)?;
    a.pop(rbx)?;
    a.pop(rax)?;
    a.add(rsp, 8)?;
    a.iretq()?;
    at(a, &mut unexpected)?;
    a.mov(ebp, dword_ptr(rsp + 16))?;
    a.mov(rdi, qword_ptr(rsp + 24))?;
    a.mov(rax, cr2)?;
    a.mov(r8d, 99)?;
    a.call(wrong)?;
    exit(a)?;
    Ok([shot, fault, system, back_32])
}

/// What a vCPU that isn't the lead does.
type Peer<'a> = Option<&'a dyn Fn(&mut CodeAssembler, &Calls) -> Asm>;

/// A guest whose lead runs `main` and then ends it. `near` is a page that is called directly too.
fn guest(how: &How, near: Option<u64>, peer: Peer<'_>, main: impl Fn(&mut CodeAssembler, &Calls) -> Asm) -> Guest {
    let size = Size { cpus: how.cpus, ram: MEMORY, code_cache: how.code_cache };
    let g = smp(how.mode, size, |a| {
        let mut l = || a.create_label();
        let calls = Calls { exact: l(), least: l(), act: l(), ask: l(), shoot: l(), wrong: l() };
        let (mut over, mut set, mut others) = (l(), l(), l());
        a.jmp(over)?;
        let [shot, fault, system, back_32] = routines(a, how, near, &calls)?;
        at(a, &mut over)?;
        a.lgdt(tbyte_ptr(SEGMENTS))?;
        a.mov(eax, r15d)?;
        a.shl(eax, 4)?;
        a.add(eax, 0x40)?;
        a.ltr(ax)?;
        wrmsr(a, 0xc000_0081, 0x18 << 48 | u64::from(KCODE) << 32)?;
        a.lea(rax, qword_ptr(system))?;
        a.xor(edx, edx)?;
        a.mov(ecx, 0xc000_0082u32)?;
        a.wrmsr()?;
        wrmsr(a, 0xc000_0084, 0x4_0200)?;
        if how.pcid || how.guard {
            a.mov(rax, cr4)?;
            a.or(eax, if how.pcid { PCIDE } else { 0 } | if how.guard { SMEP | SMAP } else { 0 })?;
            a.mov(cr4, rax)?;
        }
        if how.compat {
            // `iretq` takes away what user mode may not have.
            a.mov(eax, i32::from(UDATA))?;
            a.mov(ds, eax)?;
            a.mov(es, eax)?;
        }
        a.mov(r9d, NEXT as u32)?;
        a.test(r15, r15)?;
        a.jnz(set)?;
        gate(a, SHOOT, shot, 0)?;
        gate(a, 14, fault, 0)?;
        gate(a, BACK_32, back_32, 3)?;
        at(a, &mut set)?;
        meet(a, READY, how.cpus)?;
        a.cmp(r15d, how.lead as i32)?;
        a.jne(others)?;
        main(a, &calls)?;
        a.mov(dword_ptr(QUIT), 1)?;
        finish(a, how.cpus)?;

        at(a, &mut others)?;
        a.sti()?;
        match peer {
            Some(peer) => peer(a, &calls)?,
            None if how.running => run_on(a, &calls)?,
            None => answer(a, &calls)?,
        }
        finish(a, how.cpus)
    });
    g.word(ROOT + PAGE + 8, DIRECTORY | 7);
    g.word(DIRECTORY, PTES | 7);
    g.word(USER, 1);
    if how.guard {
        for i in 0..512 {
            g.word(TABLE + 8 * i, i << 12 | 3);
            g.word(ALIAS_TABLE + 8 * i, i << 12 | 7);
            if i > 0 {
                g.word(LARGE + 8 * i, i << 21 | 0x83);
            }
        }
        g.word(LARGE + 8 * (ALIAS >> 21), ALIAS_TABLE | 7);
    }
    if how.compat {
        compat::put(&g);
    }
    for i in 0..8 {
        g.word(TABLE_OF_SEGMENTS + 8 * i, g.peek(GDT + 8 * i));
    }
    g.ram.write(SEGMENTS, &0xffu16.to_le_bytes()).expect("in RAM");
    g.word(SEGMENTS + 2, TABLE_OF_SEGMENTS);
    for cpu in 0..how.cpus as u64 {
        let task = TASKS + 0x80 * cpu;
        g.word(TABLE_OF_SEGMENTS + 0x40 + 16 * cpu, 0x0000_8900_0000_0067 | task << 16);
        g.word(task + 4, TASK_STACKS + PAGE * (cpu + 1));
    }
    g
}

/// The peers' part when they are asked.
fn answer(a: &mut CodeAssembler, c: &Calls) -> Asm {
    let (mut wait, mut end) = (a.create_label(), a.create_label());
    a.xor(r13d, r13d)?;
    at(a, &mut wait)?;
    a.pause()?;
    a.cmp(dword_ptr(QUIT), 0)?;
    a.jne(end)?;
    a.mov(eax, dword_ptr(ASKED))?;
    a.cmp(eax, r13d)?;
    a.je(wait)?;
    a.mov(r13d, eax)?;
    // What another CPU changed is run after a serializing instruction (SDM 10.1.3).
    cpuid(a)?;
    for (n, r) in [rdi, rbp, rcx, rdx, r8].into_iter().enumerate() {
        a.mov(r, qword_ptr(WHAT + 8 * n as u64))?;
    }
    a.call(c.act)?;
    a.lock().inc(dword_ptr(ANSWERS))?;
    a.jmp(wait)?;
    at(a, &mut end)
}

/// The peers' part when they run the page at [`WHAT`] without pause.
fn run_on(a: &mut CodeAssembler, c: &Calls) -> Asm {
    let mut again = a.create_label();
    at(a, &mut again)?;
    a.mov(ebp, dword_ptr(DONE))?;
    cpuid(a)?;
    a.mov(rdi, qword_ptr(WHAT))?;
    a.call(c.least)?;
    a.cmp(dword_ptr(QUIT), 0)?;
    a.je(again)
}

/// Runs `body` `rounds` times. r14 counts down. The body counts in [`ROUNDS`], by [`round`].
fn repeat(a: &mut CodeAssembler, rounds: u32, body: impl FnOnce(&mut CodeAssembler) -> Asm) -> Asm {
    let mut again = a.create_label();
    a.mov(r14d, rounds.max(1))?;
    at(a, &mut again)?;
    body(a)?;
    a.dec(r14d)?;
    a.jnz(again)
}

fn round(a: &mut CodeAssembler) -> Asm {
    a.inc(dword_ptr(ROUNDS))
}

fn ask(a: &mut CodeAssembler, c: &Calls, what: i32) -> Asm {
    a.mov(r8d, what)?;
    a.call(c.ask)
}

/// Everybody finds the number ebp in `page`.
fn ask_page(a: &mut CodeAssembler, c: &Calls, page: u64) -> Asm {
    a.mov(edi, page as u32)?;
    ask(a, c, act::EXACT)
}

/// Everybody's access ends so.
fn ask_must(a: &mut CodeAssembler, c: &Calls, access: i32, to: u64, error: i32) -> Asm {
    a.mov(edi, to as u32)?;
    a.mov(ecx, access)?;
    a.mov(edx, error)?;
    ask(a, c, act::MUST)
}

/// The lead's own.
fn must(a: &mut CodeAssembler, c: &Calls, access: i32, to: u64, error: i32) -> Asm {
    a.mov(edi, to as u32)?;
    a.mov(ecx, access)?;
    a.mov(edx, error)?;
    a.mov(r8d, act::MUST)?;
    a.call(c.act)
}

fn shoot(a: &mut CodeAssembler, c: &Calls, va: u64, how: Flush) -> Asm {
    set_word(a, FLUSH, va)?;
    a.mov(dword_ptr(FLUSH + 8), how as i32)?;
    a.call(c.shoot)
}

fn set_word(a: &mut CodeAssembler, to: u64, value: u64) -> Asm {
    a.mov(rax, value)?;
    a.mov(qword_ptr(to), rax)
}

/// The next number, in r12d and ebp, which others may find from now on.
fn next(a: &mut CodeAssembler) -> Asm {
    a.inc(r12d)?;
    a.mov(ebp, r12d)?;
    a.mov(dword_ptr(NEXT), r12d)
}

/// From now on nobody finds an earlier number. The lead looks itself, too.
fn done(a: &mut CodeAssembler, c: &Calls, page: u64) -> Asm {
    a.mov(dword_ptr(DONE), r12d)?;
    a.mov(edi, page as u32)?;
    a.call(c.exact)
}

/// Copies a page. Keeps all but rax and rcx.
fn copy_page(a: &mut CodeAssembler, from: u64, to: u64) -> Asm {
    a.push(rsi)?;
    a.push(rdi)?;
    a.mov(esi, from as u32)?;
    a.mov(edi, to as u32)?;
    a.mov(ecx, 512)?;
    a.rep().movsq()?;
    a.pop(rdi)?;
    a.pop(rsi)
}

fn frame(n: u64) -> u64 {
    FRAMES + PAGE * n
}

// ---- 1. another frame behind an address

fn remaps(rounds: u32) {
    const N: u64 = 16;
    for how in both(&[1, 2, 4]) {
        if how.running && checked() {
            continue;
        }
        // User or supervisor, global or not. Who runs the page all the time does so from user mode too.
        let flags = |step: u64| if how.running { [7, 0x107][step as usize % 2] } else { [7, 0x107, 3, 0x103][step as usize % 4] };
        let entry = |step: u64| frame(step * 5 % N) | flags(step);
        let g = guest(&how, Some(VA), None, |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                for step in 0..N {
                    if how.running {
                        next(a)?;
                        fill(a, place(frame(step * 5 % N)), r12d)?;
                    } else {
                        // Nobody ever writes the frames: only the mapping says what is right.
                        a.mov(ebp, 1000 + (step * 5 % N) as i32)?;
                        a.mov(dword_ptr(USER), (flags(step) >> 2 & 1) as i32)?;
                    }
                    a.mov(qword_ptr(PTES), entry(step) as i32)?;
                    let was_global = flags((step + N - 1) % N) & 0x100 != 0;
                    shoot(a, c, VA, if !was_global && step % 3 == 0 { Flush::Cr3 } else { Flush::Invlpg })?;
                    if how.running {
                        done(a, c, VA)?
                    } else {
                        ask_page(a, c, VA)?
                    }
                    round(a)?;
                }
                Ok(())
            })
        });
        for n in 0..N {
            put(&g, frame(n), if how.running { 0 } else { 1000 + n as u32 });
        }
        g.word(PTES, entry(N - 1));
        g.word(WHAT, VA);
        drive("remap", &how, g, rounds * N as u32, alone);
    }
}

// ---- 2. code that is rewritten where it is

fn rewrites(rounds: u32) {
    let all = both(&[1, 2, 4]);
    // One that is full all the time.
    let small = all.iter().filter(|h| h.mode.engine == Engine::Translate).map(|h| How { code_cache: 1 << 17, ..*h });
    for how in all.iter().copied().chain(small) {
        let g = guest(&how, Some(VA), None, |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                next(a)?;
                if how.running {
                    renumber(a, place(VA), r12d)?;
                    done(a, c, VA)?;
                } else {
                    // A CPU sees its own stores to code at once, without a serializing instruction (SDM 10.1.3).
                    fill(a, place(VA), r12d)?;
                    ask_page(a, c, VA)?;
                }
                round(a)
            })
        });
        put(&g, frame(0), 0);
        g.word(PTES, frame(0) | 7);
        g.word(WHAT, VA);
        drive(if how.code_cache < 1 << 20 { "smc-small-cache" } else { "smc" }, &how, g, rounds, alone);
    }
}

/// How 16 bytes come from [`TEMPLATE`] to their place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    Plain(u64),
    Sse,
    Aligned,
    Push,
    Exchange,
    CompareExchange,
    Movsb,
    Movsq,
}

const COPIES: [By; 11] = [
    By::Plain(1),
    By::Plain(2),
    By::Plain(4),
    By::Plain(8),
    By::Sse,
    By::Aligned,
    By::Push,
    By::Exchange,
    By::CompareExchange,
    By::Movsb,
    By::Movsq,
];

impl By {
    /// Changes r8, r10, r11 and xmm0.
    fn write(self, a: &mut CodeAssembler, to: u64) -> Asm {
        match self {
            By::Plain(size) => {
                for i in (0..16).step_by(size as usize) {
                    let (from, to) = (TEMPLATE + i, to + i);
                    match size {
                        1 => (a.mov(r8b, byte_ptr(from))?, a.mov(byte_ptr(to), r8b)?),
                        2 => (a.mov(r8w, word_ptr(from))?, a.mov(word_ptr(to), r8w)?),
                        4 => (a.mov(r8d, dword_ptr(from))?, a.mov(dword_ptr(to), r8d)?),
                        _ => (a.mov(r8, qword_ptr(from))?, a.mov(qword_ptr(to), r8)?),
                    };
                }
                Ok(())
            }
            By::Sse | By::Aligned => {
                a.movups(xmm0, xmmword_ptr(TEMPLATE))?;
                if self == By::Aligned && to.is_multiple_of(16) { a.movaps(xmmword_ptr(to), xmm0) } else { a.movdqu(xmmword_ptr(to), xmm0) }
            }
            By::Push => {
                a.mov(r10, rsp)?;
                a.mov(esp, to as u32 + 16)?;
                a.push(qword_ptr(TEMPLATE + 8))?;
                a.push(qword_ptr(TEMPLATE))?;
                a.mov(rsp, r10)
            }
            By::Exchange => {
                for i in (0..16).step_by(4) {
                    a.mov(r8d, dword_ptr(TEMPLATE + i))?;
                    a.xchg(dword_ptr(to + i), r8d)?;
                }
                Ok(())
            }
            By::CompareExchange => {
                a.mov(r10, rax)?;
                for i in [0, 8] {
                    a.mov(rax, qword_ptr(to + i))?;
                    a.mov(r8, qword_ptr(TEMPLATE + i))?;
                    a.lock().cmpxchg(qword_ptr(to + i), r8)?;
                }
                a.mov(rax, r10)
            }
            By::Movsb | By::Movsq => {
                a.mov(r8, rsi)?;
                a.mov(r10, rdi)?;
                a.mov(r11, rcx)?;
                a.mov(esi, TEMPLATE as u32)?;
                a.mov(edi, to as u32)?;
                if self == By::Movsb {
                    a.mov(ecx, 16)?;
                    a.rep().movsb()?;
                } else {
                    a.mov(ecx, 2)?;
                    a.rep().movsq()?;
                }
                a.mov(rsi, r8)?;
                a.mov(rdi, r10)?;
                a.mov(rcx, r11)
            }
        }
    }
}

/// Which instructions a snippet rewrites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    /// The very next.
    Next,
    /// Later ones of the same block.
    Later,
    /// Earlier ones, which it goes back to.
    Back,
}

/// Where the rewritten bytes begin, in two pages: at a multiple of 16, over the end of a line, with one byte before that, and over the end of
/// a page.
const PATCHES: [u64; 4] = [0x300, 0x37a, 0x3bf, 0xff8];

/// A block that rewrites three `mov`s of its own, each time with another number, by every kind of store.
fn in_the_running_block(rounds: u32) {
    let all = COPIES.iter().flat_map(|&copy| [Which::Next, Which::Later, Which::Back].map(|which| (copy, which)));
    let all: Vec<_> = all.flat_map(|(copy, which)| PATCHES.map(|patch| (copy, which, patch))).collect();
    for how in ways(&[1, 2, 4]) {
        let g = guest(&how, None, None, |a, c| {
            let (mut each, mut alone) = (a.create_label(), a.create_label());
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                // mov eax, n; mov ebx, n; mov ecx, n; nop, with the same byte four times for n.
                a.inc(r12d)?;
                a.movzx(ebp, r12b)?;
                a.imul_3(ebp, ebp, 0x0101_0101)?;
                for (i, op) in [0xb8, 0xbb, 0xb9].into_iter().enumerate() {
                    a.mov(byte_ptr(TEMPLATE + 5 * i as u64), op)?;
                    a.mov(dword_ptr(TEMPLATE + 5 * i as u64 + 1), ebp)?;
                }
                a.mov(byte_ptr(TEMPLATE + 15), 0x90)?;
                a.xor(r13d, r13d)?;
                at(a, &mut each)?;
                a.mov(rdi, qword_ptr(r13 * 8 + LIST as i32))?;
                a.call(rdi)?;
                judge(a, c.wrong, 7, true)?;
                a.mov(eax, ebx)?;
                judge(a, c.wrong, 8, true)?;
                a.mov(eax, ecx)?;
                judge(a, c.wrong, 9, true)?;
                a.lock().inc(dword_ptr(CHECKS))?;
                // The others run just what was rewritten.
                a.mov(rdi, qword_ptr(r13 * 8 + LIST as i32 + 8))?;
                a.test(rdi, rdi)?;
                a.jz(alone)?;
                ask(a, c, act::CALL)?;
                at(a, &mut alone)?;
                round(a)?;
                a.add(r13d, 2)?;
                a.cmp(r13d, 2 * all.len() as i32)?;
                a.jb(each)
            })
        });
        for (i, &(copy, which, patch)) in all.iter().enumerate() {
            let patch = SNIPPETS + 2 * PAGE * i as u64 + patch;
            let before = |a: &mut CodeAssembler| {
                if which == Which::Back {
                    return a.mov(edx, 2);
                }
                copy.write(a, patch)?;
                if which == Which::Later {
                    for _ in 0..6 {
                        a.lea(r8, qword_ptr(r8 + 1))?;
                    }
                }
                Ok(())
            };
            let entry = patch - assemble(64, 0, before).len() as u64;
            g.ram.write(entry, &assemble(64, entry, before)).expect("in RAM");
            let mut first = [0x90; 16];
            for (i, op) in [0xb8, 0xbb, 0xb9].into_iter().enumerate() {
                first[5 * i..5 * i + 5].copy_from_slice(&[op, 0, 0, 0, 0]);
            }
            g.ram.write(patch, &first).expect("in RAM");
            let after = assemble(64, patch + 16, |a| {
                if which == Which::Back {
                    copy.write(a, patch)?;
                    a.dec(edx)?;
                    a.jnz(patch)?;
                }
                a.ret()
            });
            g.ram.write(patch + 16, &after).expect("in RAM");
            g.word(LIST + 16 * i as u64, entry);
            g.word(LIST + 16 * i as u64 + 8, if which == Which::Back { 0 } else { patch });
        }
        drive("smc-block", &how, g, rounds * all.len() as u32, alone);
    }
}

/// A store of one byte again and again: r8 has it eight times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Store {
    Plain(u64),
    Push,
    Exchange(u64),
    CompareExchange,
    Stos,
    Movs,
}

const STORES: [Store; 11] = [
    Store::Plain(1),
    Store::Plain(2),
    Store::Plain(4),
    Store::Plain(8),
    Store::Plain(16),
    Store::Push,
    Store::Exchange(4),
    Store::Exchange(8),
    Store::CompareExchange,
    Store::Stos,
    Store::Movs,
];

/// The most bytes that one of them stores.
const LONGEST: u64 = 20;

impl Store {
    fn len(self) -> u64 {
        match self {
            Store::Plain(n) | Store::Exchange(n) => n,
            Store::Push | Store::CompareExchange => 8,
            Store::Stos | Store::Movs => LONGEST,
        }
    }

    /// To `at`, relative to r13 if that says so. Changes rax, rcx, r10, r11 and xmm0. Uses the stack, but never while rsp is elsewhere.
    fn write(self, a: &mut CodeAssembler, at: AsmMemoryOperand) -> Asm {
        match self {
            Store::Plain(1) => a.mov(byte_ptr(at), r8b),
            Store::Plain(2) => a.mov(word_ptr(at), r8w),
            Store::Plain(4) => a.mov(dword_ptr(at), r8d),
            Store::Plain(8) => a.mov(qword_ptr(at), r8),
            Store::Plain(_) => {
                // By moves alone, which the interpreter does itself: other SSE instructions need an x86-64 Linux host.
                a.push(r8)?;
                a.push(r8)?;
                a.movups(xmm0, xmmword_ptr(rsp))?;
                a.lea(rsp, qword_ptr(rsp + 16))?;
                a.movups(xmmword_ptr(at), xmm0)
            }
            Store::Push => {
                // An interrupt here would push where rsp is.
                a.pushfq()?;
                a.cli()?;
                a.mov(r10, rsp)?;
                a.lea(rsp, qword_ptr(at + 8))?;
                a.push(r8)?;
                a.mov(rsp, r10)?;
                a.popfq()
            }
            Store::Exchange(4) => {
                a.mov(r10d, r8d)?;
                a.xchg(dword_ptr(at), r10d)
            }
            Store::Exchange(_) => {
                a.mov(r10, r8)?;
                a.xchg(qword_ptr(at), r10)
            }
            Store::CompareExchange => {
                a.mov(rax, qword_ptr(at))?;
                a.lock().cmpxchg(qword_ptr(at), r8)
            }
            Store::Stos | Store::Movs => {
                a.mov(r10, rdi)?;
                a.mov(r11, rsi)?;
                a.lea(rdi, qword_ptr(at))?;
                a.mov(ecx, LONGEST as i32)?;
                if self == Store::Stos {
                    a.mov(rax, r8)?;
                    a.rep().stosb()?;
                } else {
                    // A line for each vCPU.
                    a.mov(esi, r15d)?;
                    a.shl(esi, 6)?;
                    a.add(esi, SOURCE as i32)?;
                    for i in 0..3 {
                        a.mov(qword_ptr(rsi + 8 * i), r8)?;
                    }
                    a.rep().movsb()?;
                }
                a.mov(rdi, r10)?;
                a.mov(rsi, r11)
            }
        }
    }
}

/// A store that touches a function with one byte alone, on the other side of the end of a line or a page from the rest of it: from data
/// into the function's first byte, and to a function whose last byte is over the end.
fn over_the_edge(rounds: u32) {
    let all: Vec<_> = STORES.iter().flat_map(|&s| [(s, false, 0), (s, true, 0), (s, false, 0x400), (s, true, 0x400)]).collect();
    // The first byte of a line, or of a page.
    let line = |i: usize, offset: u64| EDGES + 3 * PAGE * i as u64 + PAGE + offset;
    for how in ways(&[1, 2, 4]) {
        let g = guest(&how, None, None, |a, c| {
            repeat(a, rounds, |a| {
                for is_nop in [false, true] {
                    for (i, &(store, tail, offset)) in all.iter().enumerate() {
                        let line = line(i, offset);
                        // The first byte: `stc` or `nop`. The last: `ret`, or `nop`s that lead to a function that returns 0.
                        let byte = if is_nop { 0x90 } else { [0xf9, 0xc3][usize::from(tail)] };
                        let (entry, at) = if tail { (line - 5, line) } else { (line, line + 1 - store.len()) };
                        a.mov(r8, byte * 0x0101_0101_0101_0101u64)?;
                        store.write(a, place(at))?;
                        a.mov(ebp, i32::from(!is_nop))?;
                        a.mov(edi, entry as u32)?;
                        a.clc()?;
                        a.call(entry)?;
                        judge(a, c.wrong, 40 + i as i32, true)?;
                        ask(a, c, act::CALL)?;
                        round(a)?;
                    }
                }
                Ok(())
            })
        });
        for (i, &(_, tail, offset)) in all.iter().enumerate() {
            let line = line(i, offset);
            if tail {
                // mov eax, 1; then what is stored; xor eax, eax; ret
                g.ram.write(line - 5, &[0xb8, 1, 0, 0, 0]).expect("in RAM");
                g.ram.write(line, &[0x90; LONGEST as usize]).expect("in RAM");
                g.ram.write(line + LONGEST, &[0x31, 0xc0, 0xc3]).expect("in RAM");
            } else {
                // stc or nop; setc al; movzx eax, al; ret
                g.ram.write(line, &[0x90, 0x0f, 0x92, 0xc0, 0x0f, 0xb6, 0xc0, 0xc3]).expect("in RAM");
            }
        }
        drive("smc-edges", &how, g, rounds * 2 * all.len() as u32, alone);
    }
}

/// An instruction whose last two bytes are in the next page: they are rewritten there, or another frame with others comes behind that
/// address. It is the first of its block, or behind a `nop`.
fn over_two_pages(rounds: u32) {
    const SECOND: u64 = VA + PAGE;
    for how in ways(&[1, 2, 4]) {
        let g = guest(&how, None, None, |a, c| {
            let check = |a: &mut CodeAssembler| {
                for entry in [SECOND - 3, SECOND - 4] {
                    a.mov(edi, entry as u32)?;
                    ask(a, c, act::CALL)?;
                }
                round(a)
            };
            // The number goes into the upper half of the constant.
            let number = |a: &mut CodeAssembler, to: u64| {
                next(a)?;
                a.shl(ebp, 16)?;
                a.mov(word_ptr(to), r12w)
            };
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                for n in [2, 1] {
                    number(a, frame(n))?;
                    a.mov(qword_ptr(PTES + 8), (frame(n) | 7) as i32)?;
                    shoot(a, c, SECOND, Flush::Invlpg)?;
                    check(a)?;
                    number(a, SECOND)?;
                    check(a)?;
                }
                Ok(())
            })
        });
        // nop; mov eax, n << 16; ret
        g.ram.write(frame(1) - 4, &[0x90, 0xb8, 0, 0]).expect("in RAM");
        for n in [1, 2] {
            g.ram.write(frame(n), &[0, 0, 0xc3]).expect("in RAM");
        }
        g.word(PTES, frame(0) | 7);
        g.word(PTES + 8, frame(1) | 7);
        drive("smc-two-pages", &how, g, rounds * 4, alone);
    }
}

/// An instruction over the end of a page changes by a store to its bytes in the first page, to those in the second, and to all of them at
/// once. Between those are stores beside it in both pages, which change nothing, and another frame behind the second.
///
/// A store to the first page has the instruction translated anew, from the bytes that are there then: what follows finds a block that would
/// still be right but for the change.
fn in_both_pages(rounds: u32) {
    const SECOND: u64 = VA + PAGE;
    for how in ways(&[1, 2, 4]) {
        let g = guest(&how, None, None, |a, c| {
            let check = |a: &mut CodeAssembler| {
                for entry in [SECOND - 3, SECOND - 4] {
                    a.mov(edi, entry as u32)?;
                    ask(a, c, act::CALL)?;
                }
                round(a)
            };
            // What the constant is now, in r13d, which only the peers use otherwise.
            a.xor(r12d, r12d)?;
            a.xor(r13d, r13d)?;
            repeat(a, rounds, |a| {
                next(a)?;
                a.mov(word_ptr(SECOND - 2), r12w)?;
                a.mov(r13w, r12w)?;
                a.mov(ebp, r13d)?;
                check(a)?;
                a.mov(qword_ptr(VA + 0x800), r12)?;
                a.mov(qword_ptr(SECOND + 0x800), r12)?;
                check(a)?;
                next(a)?;
                a.mov(word_ptr(SECOND), r12w)?;
                a.rol(r13d, 16)?;
                a.mov(r13w, r12w)?;
                a.rol(r13d, 16)?;
                a.mov(ebp, r13d)?;
                check(a)?;
                next(a)?;
                a.imul_3(r13d, r12d, 0x1_0003)?;
                a.mov(dword_ptr(SECOND - 2), r13d)?;
                a.mov(ebp, r13d)?;
                check(a)?;
                // The first frame keeps its bytes, so whoever still looks there finds nothing changed.
                a.not(r12d)?;
                a.mov(word_ptr(frame(2)), r12w)?;
                a.rol(ebp, 16)?;
                a.mov(bp, r12w)?;
                a.rol(ebp, 16)?;
                a.not(r12d)?;
                a.push(rbp)?;
                a.mov(qword_ptr(PTES + 8), (frame(2) | 7) as i32)?;
                shoot(a, c, SECOND, Flush::Invlpg)?;
                a.pop(rbp)?;
                check(a)?;
                a.mov(qword_ptr(PTES + 8), (frame(1) | 7) as i32)?;
                shoot(a, c, SECOND, Flush::Invlpg)?;
                a.mov(ebp, r13d)?;
                check(a)
            })
        });
        // nop; mov eax, n; ret
        g.ram.write(frame(1) - 4, &[0x90, 0xb8, 0, 0, 0, 0, 0xc3]).expect("in RAM");
        g.ram.write(frame(2) + 2, &[0xc3]).expect("in RAM");
        g.word(PTES, frame(0) | 7);
        g.word(PTES + 8, frame(1) | 7);
        drive("smc-both-pages", &how, g, rounds * 6, alone);
    }
}

/// Stores to the other lines of a page with code that everybody runs, and that the lead rewrites. Each vCPU has lines of its own there.
fn stores_beside(rounds: u32) {
    const LINES: u64 = 0x200;
    // Eight of them end where the page does.
    const EACH: u64 = 0x1c0;
    for how in ways(&[1, 2, 4]) {
        let work = |a: &mut CodeAssembler, c: &Calls| {
            // r8: another byte each time, eight times. ebx counts.
            a.imul_3(r8, r15, 0x35)?;
            a.add(r8, qword_ptr(r13 + EACH as i32 - 8))?;
            a.inc(qword_ptr(r13 + EACH as i32 - 8))?;
            a.movzx(r8d, r8b)?;
            a.mov(rax, 0x0101_0101_0101_0101u64)?;
            a.imul_2(r8, rax)?;
            for (i, store) in STORES.into_iter().enumerate() {
                // Inside a line, over its end, and right up to it.
                let len = store.len();
                for (n, offset) in [8, 64 - len / 2, 64 - len.min(64)].into_iter().enumerate() {
                    let to = r13 + (0x80 * (i as u64 % 3) + offset) as i32;
                    store.write(a, to)?;
                    let mut good = a.create_label();
                    let last = to + (len as i32 - 1);
                    match len {
                        1 => a.cmp(byte_ptr(to), r8b)?,
                        2 => a.cmp(word_ptr(to), r8w)?,
                        4 => a.cmp(dword_ptr(to), r8d)?,
                        _ => a.cmp(qword_ptr(to), r8)?,
                    }
                    let mut bad = a.create_label();
                    a.jne(bad)?;
                    a.cmp(byte_ptr(last), r8b)?;
                    a.je(good)?;
                    at(a, &mut bad)?;
                    a.push(r8)?;
                    a.mov(eax, dword_ptr(to))?;
                    a.mov(ebp, r8d)?;
                    a.mov(r8d, (100 + 3 * i + n) as i32)?;
                    a.call(c.wrong)?;
                    a.pop(r8)?;
                    at(a, &mut good)?;
                }
            }
            Ok(())
        };
        let lines = |a: &mut CodeAssembler| {
            a.imul_3(r13d, r15d, EACH as i32)?;
            a.add(r13d, (VA + LINES) as i32)
        };
        let peer = |a: &mut CodeAssembler, c: &Calls| {
            let mut again = a.create_label();
            lines(a)?;
            at(a, &mut again)?;
            a.mov(ebp, dword_ptr(DONE))?;
            cpuid(a)?;
            a.mov(edi, VA as u32)?;
            a.call(c.least)?;
            work(a, c)?;
            a.cmp(dword_ptr(QUIT), 0)?;
            a.je(again)
        };
        let g = guest(&how, Some(VA), Some(&peer), |a, c| {
            lines(a)?;
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                next(a)?;
                renumber(a, place(VA), r12d)?;
                done(a, c, VA)?;
                work(a, c)?;
                a.mov(ebp, r12d)?;
                a.call(c.exact)?;
                round(a)
            })
        });
        put(&g, frame(0), 0);
        g.word(PTES, frame(0) | 7);
        let g = drive("smc-beside", &how, g, rounds, alone);
        was_let_through(&g, &how);
    }
}

/// How one vCPU gets to see code that another has changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// After a serializing instruction of its own, which it runs all the time (SDM 10.1.3).
    Serialized,
    /// After the interrupt that it is sent.
    Interrupted,
    /// After it saw a word that the other wrote later. The SDM promises nothing without a serializing instruction, but CPUs notice
    /// such a store, and here it returns only when nobody is in the old block any more.
    Told,
}

/// The others are in a loop without a call, and the lead changes an instruction of it.
fn in_a_loop(rounds: u32) {
    /// Of the instruction, whose operand is in one line.
    const PATCH: u64 = LOOP + 0x100;
    for (how, seen) in ways(&[2, 4]).into_iter().flat_map(|h| [(h, Seen::Serialized), (h, Seen::Interrupted), (h, Seen::Told)]) {
        let peer = |a: &mut CodeAssembler, c: &Calls| {
            a.xor(r14d, r14d)?;
            a.mov(eax, LOOP as u32)?;
            a.call(rax)?;
            // What it was when the loop saw that something is wrong.
            let mut good = a.create_label();
            a.test(ebx, ebx)?;
            a.jz(good)?;
            a.mov(r8d, 1)?;
            a.call(c.wrong)?;
            at(a, &mut good)
        };
        let g = guest(&how, None, Some(&peer), |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                next(a)?;
                a.mov(dword_ptr(PATCH + 1), r12d)?;
                a.mov(dword_ptr(DONE), r12d)?;
                if seen == Seen::Interrupted {
                    shoot(a, c, 0, Flush::Nothing)?;
                } else {
                    // Time for some of them to get there.
                    a.mov(ecx, r12d)?;
                    a.and(ecx, 0x3f)?;
                    let mut wait = a.create_label();
                    at(a, &mut wait)?;
                    a.dec(ecx)?;
                    a.jns(wait)?;
                }
                a.mov(eax, dword_ptr(PATCH + 1))?;
                judge(a, c.wrong, 2, true)?;
                round(a)
            })
        });
        let before = |a: &mut CodeAssembler| {
            if seen == Seen::Interrupted {
                // The handler's.
                return a.mov(ebp, r14d);
            }
            a.mov(ebp, dword_ptr(DONE))?;
            if seen == Seen::Serialized { cpuid(a) } else { Ok(()) }
        };
        let len = assemble(64, 0, before).len() as u64;
        let top = PATCH - len;
        g.ram.write(LOOP, &assemble(64, LOOP, |a| a.jmp(top))).expect("in RAM");
        g.ram.write(top, &assemble(64, top, before)).expect("in RAM");
        let after = assemble(64, PATCH, |a| {
            let mut bad = a.create_label();
            a.mov(eax, 0)?;
            a.cmp(eax, ebp)?;
            a.jb(bad)?;
            a.lock().inc(dword_ptr(CHECKS))?;
            a.cmp(dword_ptr(QUIT), 0)?;
            a.je(top)?;
            a.xor(ebx, ebx)?;
            a.ret()?;
            a.set_label(&mut bad)?;
            a.mov(ebx, 1)?;
            a.ret()
        });
        g.ram.write(PATCH, &after).expect("in RAM");
        let name = match seen {
            Seen::Serialized => "smc-loop",
            Seen::Interrupted => "smc-loop-interrupts",
            Seen::Told => "smc-loop-told",
        };
        drive(name, &how, g, rounds, alone);
    }
}

/// A block writes its next instruction while others write a byte of it that says nothing. Theirs may have it forgotten just before its own
/// store, which then finds a page that nobody watches. `-beside`: or, with another function in the page, only a line.
fn forgotten(rounds: u32) {
    const ENTRY: u64 = LOOP;
    const CONSTANT: i32 = 0x1357;
    const OTHER: u64 = ENTRY + 0xc00;
    // Enough of them to be in there for a while. Then `mov r10d, CONSTANT`: two bytes and the operand.
    let slow = |a: &mut CodeAssembler| (0..40).try_for_each(|_| a.imul_2(r11, r11));
    let constant = ENTRY + assemble(64, 0, slow).len() as u64 + 2;
    // `mov [patch + 1], ebp` is seven bytes.
    let patch = constant + 4 + 7;
    let ways = ways(&[2, 4]).into_iter().filter(|h| h.lead == 0);
    for (how, beside) in ways.flat_map(|h| [(h, false), (h, true)]) {
        // With more vCPUs than the host has CPUs the lead waits for the others at nearly each instruction, some milliseconds each time:
        // they have written its block again before it is translated.
        let rounds = if how.cpus > 4 { rounds / 4 } else { rounds };
        let peer = |a: &mut CodeAssembler, _: &Calls| {
            let (mut again, mut wait) = (a.create_label(), a.create_label());
            a.xor(r13d, r13d)?;
            at(a, &mut again)?;
            a.mov(dword_ptr(constant), CONSTANT)?;
            // Another time after each.
            a.imul_3(r13d, r13d, 0x41c6_4e6d)?;
            a.add(r13d, 0x3039)?;
            a.mov(ecx, r13d)?;
            a.shr(ecx, 24)?;
            at(a, &mut wait)?;
            a.dec(ecx)?;
            a.jns(wait)?;
            a.cmp(dword_ptr(QUIT), 0)?;
            a.je(again)
        };
        let g = guest(&how, None, Some(&peer), |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                next(a)?;
                if beside {
                    a.call(OTHER)?;
                }
                a.call(ENTRY)?;
                judge(a, c.wrong, 1, true)?;
                a.mov(eax, r10d)?;
                a.mov(ebp, CONSTANT)?;
                judge(a, c.wrong, 2, true)?;
                a.lock().inc(dword_ptr(CHECKS))?;
                round(a)
            })
        });
        let code = assemble(64, ENTRY, |a| {
            slow(a)?;
            a.db(&[0x41, 0xba])?;
            a.db(&CONSTANT.to_le_bytes())?;
            a.mov(dword_ptr(patch + 1), ebp)?;
            a.mov(eax, 0)?;
            a.ret()
        });
        assert_eq!(code[(patch - ENTRY) as usize], 0xb8);
        g.ram.write(ENTRY, &code).expect("in RAM");
        g.ram.write(OTHER, &[0xc3]).expect("in RAM");
        let g = drive(if beside { "smc-forgotten-beside" } else { "smc-forgotten" }, &how, g, rounds, alone);
        if beside {
            was_let_through(&g, &how);
        }
    }
}

/// Eight functions that nobody writes, of `count` in turn, `apart` bytes from each other: a new block each, when there are more than fit.
fn eight_others(a: &mut CodeAssembler, c: &Calls, count: u32, apart: u32) -> Asm {
    for _ in 0..8 {
        a.mov(edi, r13d)?;
        a.shl(edi, apart.ilog2())?;
        a.add(edi, FRAMES as i32)?;
        a.call(rdi)?;
        a.mov(ebp, r13d)?;
        judge(a, c.wrong, 1, true)?;
        a.inc(r13d)?;
        a.and(r13d, count as i32 - 1)?;
    }
    Ok(())
}

fn put_others(g: &Guest, count: u32, apart: u32) {
    for i in 0..count {
        g.ram.write(FRAMES + u64::from(apart * i), &code_for(i)).expect("in RAM");
    }
}

/// The function of each page has to return what the page's first word is.
fn call_pages(a: &mut CodeAssembler, c: &Calls, pages: u64, apart: u64) -> Asm {
    let mut each = a.create_label();
    a.mov(edi, VA as u32)?;
    at(a, &mut each)?;
    a.lea(rax, qword_ptr(rdi + FUNCTION as i32))?;
    a.call(rax)?;
    a.mov(ebp, dword_ptr(rdi))?;
    judge(a, c.wrong, 2, true)?;
    a.add(edi, apart as i32)?;
    a.cmp(edi, (VA + apart * pages) as u32)?;
    a.jb(each)
}

/// Pages whose blocks go to make room for others, while the way to them is in every table of jumps. Nobody watches such a page then,
/// and it is written.
fn retired(rounds: u32) {
    // Fewer don't fill the cache. The others are asked in every eighth alone.
    let rounds = rounds.max(2_000);
    const PAGES: u64 = 64;
    /// Functions that nobody writes, in turn: more than there is room for.
    const OTHERS: u32 = 8192;
    for how in ways(&[1, 2]).into_iter().map(|h| How { code_cache: 1 << 19, ..h }) {
        let g = guest(&how, None, None, |a, c| {
            a.xor(r12d, r12d)?;
            a.xor(r13d, r13d)?;
            repeat(a, rounds, |a| {
                eight_others(a, c, OTHERS, 64)?;
                call_pages(a, c, PAGES, PAGE)?;
                let mut quiet = a.create_label();
                // Not each time: a store to a page that is watched has all the ways forgotten.
                a.test(r14d, 7)?;
                a.jnz(quiet)?;
                next(a)?;
                // One of the pages in no order: in turn, each would always be written at the same age.
                a.imul_3(edi, r12d, 0x9e37_79b1u32 as i32)?;
                a.shr(edi, 32 - PAGES.ilog2())?;
                a.shl(edi, 12)?;
                a.add(edi, VA as i32)?;
                renumber(a, rdi.into(), r12d)?;
                ask(a, c, act::EXACT)?;
                at(a, &mut quiet)?;
                round(a)
            })
        });
        put_others(&g, OTHERS, 64);
        for n in 0..PAGES {
            put(&g, frame(200 + n), 0);
            g.word(PTES + 8 * n, frame(200 + n) | 7);
        }
        drive("smc-retired", &how, g, rounds, alone);
    }
}

/// A page is written when its block was retired, and the vCPUs were told of many retired blocks at once, but before the block's place is
/// used again. A vCPU that wasn't told, or didn't listen, still has the way to it, and nothing watches the page. [`retired`] doesn't come
/// there: each store to a page with blocks tells the vCPUs too, so that there are never enough untold ones, and pages next to each other
/// share an entry of the table of jumps.
fn untold(rounds: u32) {
    // Fewer don't fill the cache twice.
    let rounds = rounds.max(8_000);
    /// Each has an entry of its own in the table of jumps.
    const PAGES: u64 = 16;
    const APART: u64 = 16 * PAGE;
    const OTHERS: u32 = 1 << 16;
    const CODE_CACHE: u32 = 1 << 23;
    const REGIONS: u64 = 16;
    for how in ways(&[1, 2]) {
        // How many blocks a region has: from a smaller cache, which is full sooner.
        let small = How { code_cache: CODE_CACHE / 16, ..how };
        let g = guest(&small, None, None, |a, c| {
            a.xor(r13d, r13d)?;
            repeat(a, 1_000, |a| eight_others(a, c, OTHERS, 16))
        });
        put_others(&g, OTHERS, 16);
        assert!(g.run().ends.iter().all(|e| *e == End::Stopped), "{small:?}");
        let ran = g.machine.counters(how.lead);
        if ran.evictions == 0 {
            // The interpreter's.
            continue;
        }
        let region = 16 * ran.blocks / (REGIONS + ran.evictions);
        assert!(
            region > 1_200,
            "{how:?}: a region has {region} blocks, and the vCPUs are told once for 500 in half of the time it takes to fill one"
        );

        // The pages in turn, so that each is written when its block is 15.6 regions old. Its region is cleared out while the newest one, 15
        // regions on, goes from half full to full. A few rounds more or less, so that it isn't always the same place in a region.
        let wait = (region * 156 / 10 / PAGES / 8) as i32;
        let g = guest(&How { code_cache: CODE_CACHE, ..how }, None, None, |a, c| {
            a.xor(r12d, r12d)?;
            a.xor(r13d, r13d)?;
            repeat(a, rounds, |a| {
                eight_others(a, c, OTHERS, 16)?;
                call_pages(a, c, PAGES, APART)?;
                let mut quiet = a.create_label();
                a.dec(dword_ptr(WAIT))?;
                a.jnz(quiet)?;
                next(a)?;
                a.imul_3(eax, r12d, 0x9e37_79b1u32 as i32)?;
                a.shr(eax, 28)?;
                a.add(eax, wait - 8)?;
                a.mov(dword_ptr(WAIT), eax)?;
                a.mov(edi, r12d)?;
                a.and(edi, PAGES as i32 - 1)?;
                a.shl(edi, APART.ilog2())?;
                a.add(edi, VA as i32)?;
                renumber(a, rdi.into(), r12d)?;
                ask(a, c, act::EXACT)?;
                at(a, &mut quiet)?;
                round(a)
            })
        });
        g.word(WAIT, wait as u64);
        put_others(&g, OTHERS, 16);
        for n in 0..PAGES {
            put(&g, frame(300 + n), 0);
            g.word(PTES + 8 * n * (APART / PAGE), frame(300 + n) | 7);
        }
        drive("smc-untold", &how, g, rounds, alone);
    }
}

/// A page of code becomes data, by `rep stos` and by single stores, and holds code again somewhere else.
fn reuses(rounds: u32) {
    for how in ways(&[1, 2, 4]) {
        let g = guest(&how, None, None, |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                next(a)?;
                a.mov(rbx, 0x0101_0101_0000_0001u64)?;
                a.imul_2(rbx, r12)?;
                a.mov(edi, VA as u32)?;
                a.mov(ecx, 512)?;
                a.mov(rax, rbx)?;
                a.rep().stosq()?;
                a.mov(edi, VA as u32)?;
                a.mov(ecx, 512)?;
                a.repe().scasq()?;
                a.mov(eax, 0)?;
                a.setne(al)?;
                a.xor(ebp, ebp)?;
                judge(a, c.wrong, 1, true)?;
                // Data in every line. The page has write tags by now.
                let mut line = a.create_label();
                a.mov(ecx, 63)?;
                at(a, &mut line)?;
                a.mov(eax, ecx)?;
                a.shl(eax, 6)?;
                a.mov(qword_ptr(rax + VA as i32 + 24), r12)?;
                a.dec(ecx)?;
                a.jns(line)?;
                a.mov(ebp, r12d)?;
                // The function is in another line than the last few times.
                a.imul_3(edi, r12d, 7 * 64)?;
                a.and(edi, 0xfc0)?;
                a.add(edi, VA as i32)?;
                a.mov(byte_ptr(rdi), 0xb8)?;
                a.mov(dword_ptr(rdi + 1), ebp)?;
                a.mov(byte_ptr(rdi + 5), 0xc3)?;
                ask(a, c, act::CALL)?;
                // Once more, with a tag if the page had one.
                next(a)?;
                a.mov(dword_ptr(rdi + 1), ebp)?;
                ask(a, c, act::CALL)?;
                round(a)
            })
        });
        g.word(PTES, frame(0) | 7);
        drive("smc-reused", &how, g, rounds, alone);
    }
}

/// The next random number, in r13. Its high bits are good. Changes rax.
fn random(a: &mut CodeAssembler) -> Asm {
    a.mov(rax, 0x5851_f42d_4c95_7f2du64)?;
    a.imul_2(r13, rax)?;
    a.add(r13, 0x1405_7b7f)
}

/// The lead stores to a function at the moment that the others run it for the first time. Until then its page was data, for which it has a
/// write tag. There is no poll between the start and the store: the lead gets there through a slope of up to 1,360 divisions.
///
/// `-beside`: the page has code in another line, which stays. So there is no tag, and the store is let through once.
fn first_translations(rounds: u32) {
    const PAGES: u32 = 8;
    const STEPS: i32 = 85;
    /// Further on than a translator that begins at [`FUNCTION`] marks.
    const OTHER: u64 = 0xc00;
    let page = |a: &mut CodeAssembler, number: AsmRegister32| {
        a.mov(edi, number)?;
        a.and(edi, PAGES as i32 - 1)?;
        a.shl(edi, 12)?;
        a.add(edi, VA as i32)
    };
    // Several others, so that more than one translates it at that moment.
    for (how, beside) in ways_up_to(4, &[2, 4]).into_iter().flat_map(|h| [(h, false), (h, true)]) {
        let peer = |a: &mut CodeAssembler, c: &Calls| {
            let (mut again, mut wait, mut go) = (a.create_label(), a.create_label(), a.create_label());
            let (mut not_yet, mut end) = (a.create_label(), a.create_label());
            a.xor(r13d, r13d)?;
            at(a, &mut again)?;
            a.inc(r13d)?;
            at(a, &mut wait)?;
            a.pause()?;
            a.cmp(dword_ptr(GO), r13d)?;
            a.je(go)?;
            a.cmp(dword_ptr(QUIT), 0)?;
            a.jne(end)?;
            a.jmp(wait)?;
            at(a, &mut go)?;
            // For the other function's bytes, which were there before.
            cpuid(a)?;
            page(a, r13d)?;
            a.lea(rax, qword_ptr(rdi + FUNCTION as i32))?;
            a.call(rax)?;
            // Before the store, or after it.
            a.lea(ebp, dword_ptr(r13 * 2))?;
            judge(a, c.wrong, 11, false)?;
            at(a, &mut not_yet)?;
            a.pause()?;
            a.cmp(dword_ptr(DONE), r13d)?;
            a.jne(not_yet)?;
            cpuid(a)?;
            a.lea(ebp, dword_ptr(r13 * 2 + 1))?;
            a.call(c.exact)?;
            a.lock().inc(dword_ptr(ANSWERS))?;
            a.jmp(again)?;
            at(a, &mut end)
        };
        let g = guest(&how, None, Some(&peer), |a, c| {
            a.xor(r12d, r12d)?;
            a.mov(r13d, 0x1234_5678)?;
            repeat(a, rounds, |a| {
                a.inc(r12d)?;
                a.lea(ebp, dword_ptr(r12 * 2))?;
                a.lea(eax, dword_ptr(rbp + 1))?;
                a.mov(dword_ptr(NEXT), eax)?;
                page(a, r12d)?;
                fill(a, rdi.into(), ebp)?;
                a.mov(dword_ptr(rdi + 0x800), ebp)?;
                if beside {
                    a.lea(rax, qword_ptr(rdi + OTHER as i32))?;
                    a.call(rax)?;
                }
                a.inc(ebp)?;
                random(a)?;
                a.mov(rax, r13)?;
                a.shr(rax, 40)?;
                a.imul_3(rax, rax, STEPS)?;
                a.shr(rax, 24)?;
                a.imul_3(eax, eax, 48)?;
                a.lea(r8d, dword_ptr(rax + SLED as i32))?;
                a.xor(eax, eax)?;
                a.xor(edx, edx)?;
                a.mov(ecx, 1)?;
                a.mov(dword_ptr(ANSWERS), 0)?;
                a.mov(dword_ptr(GO), r12d)?;
                a.call(r8)?;
                a.mov(dword_ptr(rdi), ebp)?;
                a.mov(dword_ptr(DONE), r12d)?;
                a.call(c.exact)?;
                wait_for(a, ANSWERS, how.cpus as i32 - 1)?;
                round(a)
            })
        });
        let sled = assemble(64, SLED, |a| {
            for _ in 0..STEPS * 16 {
                a.div(rcx)?;
            }
            a.mov(dword_ptr(rdi + FUNCTION as i32 + 1), ebp)?;
            a.ret()
        });
        assert!(sled.len() as u64 <= PAGE);
        g.ram.write(SLED, &sled).expect("in RAM");
        for n in 0..u64::from(PAGES) {
            g.word(PTES + 8 * n, frame(n) | 7);
            g.ram.write(frame(n) + OTHER, &[0xc3]).expect("in RAM");
        }
        let g = drive(if beside { "first-translation-beside" } else { "first-translation" }, &how, g, rounds, alone);
        if beside {
            was_let_through(&g, &how);
        }
    }
}

/// A device writes the page twice, the second time while it may be translated anew after the first, and then says so through a port.
fn devices(rounds: u32) {
    // While blocks are compared nobody runs the page as it is written: that would look like a mistake.
    let quiet = checked();
    for how in ways(&[1, 2, 4]) {
        let part = |a: &mut CodeAssembler, c: &Calls, lead: bool| {
            let (mut again, mut wait) = (a.create_label(), a.create_label());
            a.xor(r12d, r12d)?;
            a.mov(edi, VA as u32)?;
            at(a, &mut again)?;
            a.inc(r12d)?;
            if lead {
                a.mov(dword_ptr(ANSWERS), 0)?;
                say(a, r12d)?;
            }
            at(a, &mut wait)?;
            if !quiet {
                a.lea(rax, qword_ptr(rdi + FUNCTION as i32))?;
                a.call(rax)?;
            }
            a.in_(al, TOLD as i32)?;
            a.cmp(al, r12b)?;
            a.jne(wait)?;
            cpuid(a)?;
            a.lea(ebp, dword_ptr(r12 * 2 + 1))?;
            a.call(c.exact)?;
            if lead {
                wait_for(a, ANSWERS, how.cpus as i32 - 1)?;
                round(a)?;
            } else {
                a.lock().inc(dword_ptr(ANSWERS))?;
            }
            a.cmp(r12d, rounds)?;
            a.jb(again)
        };
        let g = guest(&how, Some(VA), Some(&|a, c| part(a, c, false)), |a, c| part(a, c, true));
        put(&g, frame(1), 0);
        g.word(PTES, frame(1) | 7);
        drive("device", &how, g, rounds, |g| {
            let late = Instant::now() + g.patience + Duration::from_secs(10);
            let mut random = 1u32;
            let mut pause = |most: u32| {
                random = random.wrapping_mul(0x41c6_4e6d).wrapping_add(0x3039);
                let until = Instant::now() + Duration::from_nanos((u64::from(random >> 16) * u64::from(most)) >> 16);
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
            };
            let write = |n: u32, number: u32| {
                put(g, frame(1), number);
                // A device may say more than it wrote.
                match n % 3 {
                    0 => g.machine.ram_written(frame(1), PAGE),
                    1 => g.machine.ram_written(frame(1) - 16, 2 * PAGE),
                    _ => {
                        g.machine.ram_written(frame(1), 4);
                        g.machine.ram_written(frame(1) + FUNCTION, 6);
                    }
                }
            };
            for n in 1..=rounds {
                while g.ports.said.lock().expect("no panic").len() < n as usize {
                    if Instant::now() > late {
                        return;
                    }
                    std::thread::yield_now();
                }
                pause(3_000);
                write(n, 2 * n);
                pause(30_000);
                write(n + 1, 2 * n + 1);
                g.ports.told.store(n as u8, Ordering::SeqCst);
            }
        });
    }
}

// ---- 3. one frame at several addresses

fn aliases(rounds: u32) {
    const FRAME: u64 = CHUNKS + 3 * CHUNK + 5 * PAGE;
    // By a small page, the kernel's small page, the identity's large one, another large one, and the kernel's.
    const SMALL: u64 = VA + 0x1_0000;
    let all = [(SMALL, true), (SMALL + PAGE, false), (FRAME, true), (VA + 2 * CHUNK + 5 * PAGE, true), (VA + 3 * CHUNK + 5 * PAGE, false)];
    for how in both(&[1, 2, 4]) {
        let g = guest(&how, Some(SMALL), None, |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                for (to, from_user) in
                    all.iter().flat_map(|&(to, user)| [(to, false), (to, true)].into_iter().filter(move |&(_, u)| user || !u))
                {
                    next(a)?;
                    if from_user {
                        must(a, c, STORE | BY_USER, to + FUNCTION + 1, -1)?;
                        must(a, c, STORE | BY_USER, to, -1)?;
                    } else {
                        renumber(a, place(to), r12d)?;
                    }
                    // The code is at another address than the store, so this has to be (SDM 10.1.3).
                    cpuid(a)?;
                    if how.running {
                        done(a, c, SMALL)?;
                    } else {
                        for (from, user) in all {
                            a.mov(dword_ptr(USER), i32::from(user))?;
                            ask_page(a, c, from)?;
                        }
                    }
                    round(a)?;
                }
                Ok(())
            })
        });
        put(&g, FRAME, 0);
        g.word(PTES + 8 * 16, FRAME | 7);
        g.word(PTES + 8 * 17, FRAME | 3);
        g.word(DIRECTORY + 16, (FRAME & !(CHUNK - 1)) | 0x87);
        g.word(DIRECTORY + 24, (FRAME & !(CHUNK - 1)) | 0x83);
        g.word(WHAT, SMALL);
        drive("alias", &how, g, rounds * 8, alone);
    }
}

/// User code at three addresses, one block for all but the first of them. It is changed by a store to each address, and one address after
/// the other gets another page for a while. Then only that one's code is another. The fourth is over the end of its page, and each address
/// has another next page there.
fn shared_blocks(rounds: u32) {
    const AT: [u64; 3] = [VA + 0x1_0000, VA + 0x3_0000, VA + 0x5_0000];
    const EDGE: u64 = PAGE - 3;
    let entry = |at: u64| PTES + 8 * ((at - VA) / PAGE);
    for how in ways(&[1, 2, 4]) {
        let g = guest(&how, None, None, |a, c| {
            let all = |a: &mut CodeAssembler, first: usize| (0..3).try_for_each(|n| ask_page(a, c, AT[(first + n) % 3]));
            // The code is at another address than the store, so this has to be (SDM 10.1.3).
            let number = |a: &mut CodeAssembler, at: u64| {
                next(a)?;
                renumber(a, place(at), r12d)?;
                cpuid(a)
            };
            let map = |a: &mut CodeAssembler, at: u64, frame: u64| {
                set_word(a, entry(at), frame | 7)?;
                shoot(a, c, at, Flush::Invlpg)
            };
            // What the instruction at the end has from the next page.
            let half = |a: &mut CodeAssembler, n: usize, to: AsmRegister32| a.lea(to, dword_ptr(r12 + 0x1000 * n as i32));
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                for first in 0..3 {
                    number(a, AT[first])?;
                    all(a, first)?;
                    all(a, first + 1)?;
                    // One of them is another page's for a while.
                    let moved = AT[(first + 1) % 3];
                    next(a)?;
                    fill(a, place(frame(2)), r12d)?;
                    map(a, moved, frame(2))?;
                    ask_page(a, c, moved)?;
                    for at in [AT[first], AT[(first + 2) % 3]] {
                        a.lea(ebp, dword_ptr(r12 - 1))?;
                        ask_page(a, c, at)?;
                    }
                    // And the page changes meanwhile, which it finds when it is back.
                    number(a, AT[first])?;
                    for at in [AT[first], AT[(first + 2) % 3]] {
                        ask_page(a, c, at)?;
                    }
                    map(a, moved, frame(1))?;
                    all(a, first + 1)?;
                    for n in 0..3 {
                        half(a, n, eax)?;
                        a.mov(word_ptr(frame(3 + n as u64)), ax)?;
                    }
                    cpuid(a)?;
                    for n in [first, (first + 1) % 3, (first + 2) % 3] {
                        half(a, n, ebp)?;
                        a.shl(ebp, 16)?;
                        a.mov(edi, (AT[n] + EDGE) as u32)?;
                        ask(a, c, act::USER_CALL)?;
                    }
                    round(a)?;
                }
                Ok(())
            })
        });
        put(&g, frame(1), 0);
        // mov eax, n << 16; ret
        g.ram.write(frame(1) + EDGE, &[0xb8, 0, 0]).expect("in RAM");
        for (at, next) in AT.into_iter().zip(3..) {
            g.word(entry(at), frame(1) | 7);
            g.word(entry(at + PAGE), frame(next) | 7);
            g.ram.write(frame(next), &[0, 0, 0xc3]).expect("in RAM");
        }
        let g = drive("shared", &how, g, rounds * 3, alone);
        let (shared, found) = (0..how.cpus).map(|cpu| g.machine.counters(cpu)).fold((0, 0), |s, c| (s.0 + c.shared, s.1 + c.shared_found));
        assert!(!shares(how.mode.engine) || shared.min(found) >= u64::from(rounds), "{how:?}: {shared} made and {found} found");
    }
}

// ---- 4. rights that change

/// What each access ends with: by the kernel a store, a fetch and a read, and then by user mode.
const RIGHTS: [(u64, [i32; 6]); 7] = [
    (7, [-1; 6]),
    (5, [3, -1, -1, 7, -1, -1]),
    (7 | NO_EXECUTE, [-1, 0x11, -1, -1, 0x15, -1]),
    (0, [2, 0x10, 0, 6, 0x14, 4]),
    (3, [-1, -1, -1, 7, 0x15, 5]),
    (5 | NO_EXECUTE, [3, 0x11, -1, 7, 0x15, -1]),
    (1, [3, -1, -1, 7, 0x15, 5]),
];

/// The rights of the second page of an instruction change, and the first page's never. A fault is the second page's.
fn protects_the_second(rounds: u32) {
    const SECOND: u64 = VA + PAGE;
    /// Goes on to the instruction in the same block, and the other one by a jump.
    const ENTRIES: [u64; 2] = [SECOND - 3 - 5, SECOND - 32];
    for how in ways(&[1, 2, 4]) {
        let g = guest(&how, None, None, |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                for (rights, ends) in RIGHTS {
                    set_word(a, PTES + 8, if rights == 0 { 0 } else { frame(1) | rights })?;
                    shoot(a, c, SECOND, Flush::Invlpg)?;
                    for entry in ENTRIES {
                        ask_must(a, c, FETCH, entry, ends[FETCH as usize])?;
                        ask_must(a, c, FETCH | BY_USER, entry, ends[3 + FETCH as usize])?;
                    }
                    // Its bytes change while it may not run, or while it may.
                    next(a)?;
                    a.shl(ebp, 16)?;
                    a.mov(word_ptr(frame(1)), r12w)?;
                    // The same byte, for a new block: only the rights change after that, and not what the block would look at.
                    a.mov(byte_ptr(SECOND - 3), 0xb8)?;
                    set_word(a, PTES + 8, frame(1) | 7)?;
                    shoot(a, c, SECOND, Flush::Invlpg)?;
                    for entry in ENTRIES {
                        a.mov(edi, entry as u32)?;
                        ask(a, c, act::CALL)?;
                    }
                    round(a)?;
                }
                Ok(())
            })
        });
        // mov edi, SECOND, which is where a fault has to be; then, or by a jump, mov eax, n << 16; ret
        let [b0, b1, b2, b3] = (SECOND as u32).to_le_bytes();
        g.ram.write(frame(1) - 8, &[0xbf, b0, b1, b2, b3, 0xb8, 0, 0, 0, 0, 0xc3]).expect("in RAM");
        g.ram.write(frame(1) - 32, &[0xbf, b0, b1, b2, b3, 0xeb, 32 - 7 - 3]).expect("in RAM");
        g.word(PTES, frame(0) | 7);
        g.word(PTES + 8, frame(1) | 7);
        drive("protect-second", &how, g, rounds * 7, alone);
    }
}

fn protects(rounds: u32) {
    const WP: i32 = 1 << 16;
    /// What is stored to, beside the code.
    const DATA: u64 = VA + 128;
    let entry = |rights: u64| if rights == 0 { 0 } else { frame(0) | rights };
    let to = |access: i32| match access {
        STORE => DATA,
        FETCH => VA + FUNCTION,
        _ => VA,
    };
    let data_is = |a: &mut CodeAssembler, c: &Calls, which| {
        a.mov(eax, dword_ptr(DATA))?;
        judge(a, c.wrong, which, true)
    };
    for how in both(&[1, 2, 4]) {
        if how.running && checked() {
            continue;
        }
        let g = guest(&how, Some(VA), None, |a, c| {
            let map = |a: &mut CodeAssembler, rights| {
                set_word(a, PTES, entry(rights))?;
                shoot(a, c, VA, Flush::Invlpg)
            };
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                if how.running {
                    next(a)?;
                    map(a, 5)?;
                    must(a, c, STORE, DATA, 3)?;
                    must(a, c, STORE | BY_USER, DATA, 7)?;
                    map(a, 7)?;
                    renumber(a, place(VA), r12d)?;
                    done(a, c, VA)?;
                    must(a, c, STORE | BY_USER, DATA, -1)?;
                    return round(a);
                }
                for (rights, ends) in RIGHTS {
                    map(a, rights)?;
                    next(a)?;
                    for (n, end) in ends.into_iter().enumerate() {
                        let (access, by) = (n as i32 % 3, if n < 3 { 0 } else { BY_USER });
                        ask_must(a, c, access | by, to(access), end)?;
                    }
                    if rights == 0 {
                        // Behind its back.
                        fill(a, place(frame(0)), r12d)?;
                        a.mov(dword_ptr(frame(0) + 128), r12d)?;
                    }
                    map(a, 7)?;
                    if ends[0] == -1 || rights == 0 {
                        data_is(a, c, 30)?;
                    }
                    fill(a, place(VA), r12d)?;
                    ask_page(a, c, VA)?;
                    round(a)?;
                }
                // Without CR0.WP the kernel may write what is read-only, and only it.
                map(a, 5)?;
                a.mov(rax, cr0)?;
                a.and(eax, !WP)?;
                a.mov(cr0, rax)?;
                next(a)?;
                must(a, c, STORE, DATA, -1)?;
                data_is(a, c, 31)?;
                must(a, c, STORE | BY_USER, DATA, 7)?;
                fill(a, place(VA), r12d)?;
                ask_page(a, c, VA)?;
                a.mov(rax, cr0)?;
                a.or(eax, WP)?;
                a.mov(cr0, rax)?;
                must(a, c, STORE, DATA, 3)?;
                must(a, c, STORE, VA, 3)?;
                ask_page(a, c, VA)?;
                round(a)
            })
        });
        put(&g, frame(0), 0);
        g.word(PTES, entry(7));
        g.word(WHAT, VA);
        drive("protect", &how, g, rounds, alone);
    }
}

// ---- 5. a page that two processes share until one writes

/// Tables for another address space, with the kernel's part of the first. Answers its CR3 and where its entries for [`VA`] are.
const fn space(n: u64) -> (u64, u64) {
    let at = SPACES + 4 * PAGE * n;
    (at, at + 3 * PAGE)
}

fn make_space(g: &Guest, n: u64) {
    let (root, _) = space(n);
    g.word(root, (root + PAGE) | 7);
    for i in [0, 3] {
        g.word(root + PAGE + 8 * i, g.peek(ROOT + PAGE + 8 * i));
    }
    g.word(root + PAGE + 8, (root + 2 * PAGE) | 7);
    g.word(root + 2 * PAGE, (root + 3 * PAGE) | 7);
}

fn go_to(a: &mut CodeAssembler, c: &Calls, value: u64) -> Asm {
    a.mov(rdi, value)?;
    ask(a, c, act::SPACE)
}

fn cows(rounds: u32) {
    for how in both(&[1, 2, 4]).into_iter().flat_map(|h| [h, How { pcid: true, ..h }]) {
        if how.running && checked() {
            continue;
        }
        let g = if how.running { cow_under_way(&how, rounds * 8) } else { cow_of_many(&how, rounds) };
        make_space(&g, 0);
        g.word(WHAT, VA);
        drive("cow", &how, g, rounds, alone);
    }
}

/// The first space's number and the other's, which keep their entries when `kept`.
fn cr3s(how: &How, kept: bool) -> [u64; 2] {
    let keep = if how.pcid && kept { NO_FLUSH } else { 0 };
    [ROOT | keep, space(0).0 | u64::from(how.pcid) | keep]
}

/// Everybody goes from one space to the other and looks at every page there.
fn cow_of_many(how: &How, rounds: u32) -> Guest {
    const N: u64 = 8;
    const MINE: u64 = 0x50;
    const THEIRS: u64 = 0x70;
    let theirs = space(0).1;
    // The last of each four is the kernel's.
    let rights = |i: u64| if i % 4 == 3 { 3 } else { 7 };
    let g = guest(how, Some(VA), None, |a, c| {
        let see = |a: &mut CodeAssembler, added: &dyn Fn(u64) -> u64| {
            for i in 0..N {
                a.mov(dword_ptr(USER), i32::from(rights(i) == 7))?;
                a.lea(ebp, dword_ptr(r12 + (i + added(i)) as i32))?;
                ask_page(a, c, VA + PAGE * i)?;
            }
            Ok(())
        };
        // The write faults, gets a copy to go to, and is done there.
        let write = |a: &mut CodeAssembler, i: u64, entries: u64, copy: u64, added: u64| {
            let va = VA + PAGE * i;
            a.mov(ebp, 0)?;
            ask_must(a, c, STORE, va + 128, 3)?;
            if rights(i) == 7 {
                ask_must(a, c, STORE | BY_USER, va + FUNCTION + 1, 7)?;
            }
            copy_page(a, frame(i), copy)?;
            set_word(a, entries + 8 * i, copy | rights(i))?;
            shoot(a, c, va, Flush::Invlpg)?;
            a.lea(ebp, dword_ptr(r12 + (i + added) as i32))?;
            fill(a, place(va), ebp)
        };
        a.xor(r12d, r12d)?;
        repeat(a, rounds, |a| {
            a.add(r12d, 0x100)?;
            for i in 0..N {
                set_word(a, PTES + 8 * i, frame(i) | rights(i))?;
            }
            shoot(a, c, 0, Flush::Cr3)?;
            for i in 0..N {
                a.lea(ebp, dword_ptr(r12 + i as i32))?;
                fill(a, place(VA + PAGE * i), ebp)?;
            }
            see(a, &|_| 0)?;
            // The fork.
            for i in 0..N {
                set_word(a, theirs + 8 * i, frame(i) | rights(i) & !2)?;
                set_word(a, PTES + 8 * i, frame(i) | rights(i) & !2)?;
                shoot(a, c, VA + PAGE * i, Flush::Invlpg)?;
            }
            go_to(a, c, cr3s(how, false)[1])?;
            see(a, &|_| 0)?;
            for i in (0..N).step_by(2) {
                write(a, i, theirs, frame(N + i), THEIRS)?;
            }
            let there = |i: u64| if i.is_multiple_of(2) { THEIRS } else { 0 };
            see(a, &there)?;
            go_to(a, c, cr3s(how, true)[0])?;
            see(a, &|_| 0)?;
            for i in (1..N).step_by(2) {
                write(a, i, PTES, frame(2 * N + i), MINE)?;
            }
            let here = |i: u64| if i.is_multiple_of(2) { 0 } else { MINE };
            see(a, &here)?;
            go_to(a, c, cr3s(how, true)[1])?;
            see(a, &there)?;
            go_to(a, c, cr3s(how, true)[0])?;
            see(a, &here)?;
            round(a)
        })
    });
    for i in 0..N {
        g.word(PTES + 8 * i, frame(i) | rights(i));
    }
    g
}

/// The others stay in the first space and run the page while the lead shares it, and writes it.
fn cow_under_way(how: &How, rounds: u32) -> Guest {
    const DATA: u64 = VA + 128;
    let theirs = space(0).1;
    let g = guest(how, Some(VA), None, |a, c| {
        a.xor(r12d, r12d)?;
        repeat(a, rounds, |a| {
            for i in 0..2 {
                let (now, then) = (frame(i), frame(1 - i));
                set_word(a, theirs, now | 5)?;
                set_word(a, PTES, now | 5)?;
                shoot(a, c, VA, Flush::Invlpg)?;
                must(a, c, STORE, DATA, 3)?;
                let look = |a: &mut CodeAssembler, kept: bool| {
                    // The number from before the write, in the other space.
                    a.mov(rax, cr3s(how, kept)[1])?;
                    a.mov(cr3, rax)?;
                    a.mov(edi, VA as u32)?;
                    a.call(c.exact)?;
                    a.mov(rax, cr3s(how, true)[0])?;
                    a.mov(cr3, rax)
                };
                a.mov(ebp, r12d)?;
                look(a, false)?;
                copy_page(a, now, then)?;
                set_word(a, PTES, then | 7)?;
                shoot(a, c, VA, Flush::Invlpg)?;
                next(a)?;
                renumber(a, place(VA), r12d)?;
                done(a, c, VA)?;
                a.lea(ebp, dword_ptr(r12 - 1))?;
                look(a, true)?;
                round(a)?;
            }
            Ok(())
        })
    });
    put(&g, frame(0), 0);
    g.word(PTES, frame(0) | 7);
    g
}

// ---- 6. a large page

fn huges(rounds: u32) {
    for how in both(&[1, 2, 4]) {
        if how.running && checked() {
            continue;
        }
        let g = if how.running { huge_under_way(&how, rounds * 16) } else { huge_pieces(&how, rounds) };
        g.word(WHAT, LARGE_VA + 7 * PAGE);
        drive("huge", &how, g, rounds, alone);
    }
}

/// What a large page is mapped to: a chunk, by an entry with these flags or by the page table at [`PIECES`] + `table` pages.
#[derive(Clone, Copy)]
struct Large {
    chunk: u64,
    flags: u64,
    table: Option<u64>,
}

const LARGE_PAGES: [Large; 7] = [
    Large { chunk: 0, flags: 0x87, table: None },
    Large { chunk: 1, flags: 0x187, table: None },
    Large { chunk: 2, flags: 0x83, table: None },
    Large { chunk: 0, flags: 7, table: Some(0) },
    Large { chunk: 1, flags: 0x87, table: None },
    Large { chunk: 2, flags: 7, table: Some(1) },
    Large { chunk: 1, flags: 0x183, table: None },
];

impl Large {
    fn entry(self) -> u64 {
        self.table.map_or(CHUNKS + CHUNK * self.chunk, |t| PIECES + PAGE * t) | self.flags
    }

    /// Everything of it goes with one `invlpg`, anywhere in the page, unless it was in pieces.
    fn drop(self, a: &mut CodeAssembler, c: &Calls, piece: u64) -> Asm {
        shoot(a, c, LARGE_VA + PAGE * piece + 0x123, if self.table.is_some() { Flush::Cr3 } else { Flush::Invlpg })
    }
}

/// The frames are never written: only the mapping says what is right.
fn huge_pieces(how: &How, rounds: u32) -> Guest {
    // Not so many that they push each other out of the tables that an `invlpg` has to look in.
    let pieces: Vec<u64> = (0..48).chain([100, 255, 256, 511]).collect();
    let number = |chunk: u64, piece: u64| (1000 * (chunk + 1) + piece) as u32;
    let g = guest(how, Some(LARGE_VA), None, |a, c| {
        repeat(a, rounds, |a| {
            for (n, page) in LARGE_PAGES.into_iter().enumerate() {
                a.mov(qword_ptr(DIRECTORY + 8), page.entry() as i32)?;
                LARGE_PAGES[(n + LARGE_PAGES.len() - 1) % LARGE_PAGES.len()].drop(a, c, 73 * n as u64 % 512)?;
                a.mov(dword_ptr(USER), (page.flags >> 2 & 1) as i32)?;
                let mut each = a.create_label();
                a.xor(r13d, r13d)?;
                at(a, &mut each)?;
                a.mov(ebp, dword_ptr(r13 * 4 + LIST as i32))?;
                a.mov(edi, ebp)?;
                a.shl(edi, 12)?;
                a.add(edi, LARGE_VA as i32)?;
                a.add(ebp, number(page.chunk, 0) as i32)?;
                ask(a, c, act::EXACT)?;
                a.inc(r13d)?;
                a.cmp(r13d, pieces.len() as i32)?;
                a.jb(each)?;
                round(a)?;
            }
            Ok(())
        })
    });
    for (n, piece) in pieces.iter().enumerate() {
        g.ram.write(LIST + 4 * n as u64, &(*piece as u32).to_le_bytes()).expect("in RAM");
    }
    for chunk in 0..3 {
        for piece in 0..512 {
            put(&g, CHUNKS + CHUNK * chunk + PAGE * piece, number(chunk, piece));
        }
    }
    for page in LARGE_PAGES {
        for piece in 0..if page.table.is_some() { 512 } else { 0 } {
            g.word(PIECES + PAGE * page.table.unwrap_or(0) + 8 * piece, (CHUNKS + CHUNK * page.chunk + PAGE * piece) | 7);
        }
    }
    g.word(DIRECTORY + 8, LARGE_PAGES[LARGE_PAGES.len() - 1].entry());
    g
}

/// One piece runs all the time. The two chunks take turns, whole or in pieces.
fn huge_under_way(how: &How, rounds: u32) -> Guest {
    const PIECE: u64 = 7;
    let all = [(0, None), (1, None), (0, Some(0)), (1, Some(1)), (0, None), (1, Some(1))].map(|(chunk, table)| Large {
        chunk,
        flags: if table.is_some() { 7 } else { 0x87 },
        table,
    });
    let g = guest(how, Some(LARGE_VA + PIECE * PAGE), None, |a, c| {
        a.xor(r12d, r12d)?;
        repeat(a, rounds / 6, |a| {
            for (n, page) in all.into_iter().enumerate() {
                next(a)?;
                fill(a, place(CHUNKS + CHUNK * page.chunk + PIECE * PAGE), r12d)?;
                a.mov(qword_ptr(DIRECTORY + 8), page.entry() as i32)?;
                all[(n + all.len() - 1) % all.len()].drop(a, c, 100 + n as u64)?;
                done(a, c, LARGE_VA + PIECE * PAGE)?;
                round(a)?;
            }
            Ok(())
        })
    });
    for chunk in 0..2 {
        put(&g, CHUNKS + CHUNK * chunk + PIECE * PAGE, 0);
        for piece in 0..512 {
            g.word(PIECES + PAGE * chunk + 8 * piece, (CHUNKS + CHUNK * chunk + PAGE * piece) | 7);
        }
    }
    g.word(DIRECTORY + 8, all[all.len() - 1].entry());
    g
}

// ---- 7. more processes than views

fn switches(rounds: u32) {
    for how in both(&[1, 2, 4]).into_iter().flat_map(|h| [h, How { pcid: true, ..h }]) {
        let g = if how.running { switch_at_will(&how, rounds * 48) } else { switch_together(&how, rounds) };
        for n in 0..PROCESSES {
            make_space(&g, n);
            for i in 0..EACH_HAS {
                g.word(space(n).1 + 8 * i, process_frame(n, i) | if i < 2 { 7 } else { 3 });
                put(&g, process_frame(n, i), first_number(n));
            }
        }
        drive("switch", &how, g, rounds * 48, alone);
    }
}

const PROCESSES: u64 = 16;
/// Pages, the last two for the kernel alone and not global.
const EACH_HAS: u64 = 4;

fn process_frame(process: u64, page: u64) -> u64 {
    frame(EACH_HAS * process + page)
}

/// The numbers of a process: no other has one of them.
fn first_number(process: u64) -> u32 {
    (process as u32 + 1) << 24
}

/// Everybody goes to the same process at the same time. There are fewer PCIDs than processes, so some take turns with one.
fn switch_together(how: &How, rounds: u32) -> Guest {
    const PCIDS: u64 = 12;
    let number = |process: u64, page: u64| LIST + 4 * (EACH_HAS * process + page);
    let g = guest(how, Some(VA), None, |a, c| {
        a.xor(r12d, r12d)?;
        repeat(a, rounds, |a| {
            let mut last_of = [None; PCIDS as usize];
            for turn in 0..48 {
                let process = turn * 5 % PROCESSES;
                let pcid = process % PCIDS;
                let kept = last_of[pcid as usize].replace(process) == Some(process) && turn % 7 != 0;
                let id = if how.pcid { (pcid + 1) | if kept { NO_FLUSH } else { 0 } } else { 0 };
                go_to(a, c, space(process).0 | id)?;
                let see = |a: &mut CodeAssembler, page: u64| {
                    a.mov(dword_ptr(USER), i32::from(page < 2))?;
                    a.mov(ebp, dword_ptr(number(process, page)))?;
                    ask_page(a, c, VA + PAGE * page)
                };
                (0..EACH_HAS).try_for_each(|page| see(a, page))?;
                // Its own page, and another process's by the kernel's address.
                let page = turn % EACH_HAS;
                a.inc(r12d)?;
                a.lea(ebp, dword_ptr(r12 + first_number(process) as i32))?;
                fill(a, place(VA + PAGE * page), ebp)?;
                a.mov(dword_ptr(number(process, page)), ebp)?;
                see(a, page)?;
                let other = (process + 3) % PROCESSES;
                a.lea(ebp, dword_ptr(r12 + first_number(other) as i32))?;
                fill(a, place(process_frame(other, page)), ebp)?;
                a.mov(dword_ptr(number(other, page)), ebp)?;
                see(a, page)?;
                round(a)?;
            }
            Ok(())
        })
    });
    for process in 0..PROCESSES {
        for page in 0..EACH_HAS {
            g.ram.write(number(process, page), &first_number(process).to_le_bytes()).expect("in RAM");
        }
    }
    g
}

/// Each of the others goes from process to process in an order of its own, while the lead gives them new numbers.
fn switch_at_will(how: &How, rounds: u32) -> Guest {
    // By process: its CR3, the last number that is done, and the one it is at, in a line each.
    const CR3S: u64 = LIST;
    const DONES: u64 = LIST + PAGE;
    const NEXTS: u64 = LIST + 2 * PAGE;
    let peer = |a: &mut CodeAssembler, c: &Calls| {
        let mut again = a.create_label();
        a.xor(r13d, r13d)?;
        at(a, &mut again)?;
        a.lea(r13d, dword_ptr(r13 + r15 * 2 + 1))?;
        a.and(r13d, PROCESSES as i32 - 1)?;
        a.mov(rax, qword_ptr(r13 * 8 + CR3S as i32))?;
        a.mov(cr3, rax)?;
        a.mov(ebx, r13d)?;
        a.shl(ebx, 6)?;
        a.lea(r9, qword_ptr(rbx + NEXTS as i32))?;
        a.mov(ebp, dword_ptr(rbx + DONES as i32))?;
        cpuid(a)?;
        a.mov(edi, VA as u32)?;
        a.call(c.least)?;
        a.cmp(dword_ptr(QUIT), 0)?;
        a.je(again)
    };
    let g = guest(how, Some(VA), Some(&peer), |a, c| {
        a.xor(r12d, r12d)?;
        repeat(a, rounds / PROCESSES as u32, |a| {
            a.inc(r12d)?;
            for turn in 0..PROCESSES {
                let process = turn * 7 % PROCESSES;
                a.lea(ebp, dword_ptr(r12 + first_number(process) as i32))?;
                a.mov(dword_ptr(NEXTS + 64 * process), ebp)?;
                renumber(a, place(process_frame(process, 0)), ebp)?;
                a.mov(dword_ptr(DONES + 64 * process), ebp)?;
                a.mov(rax, qword_ptr(CR3S + 8 * process))?;
                a.mov(cr3, rax)?;
                a.mov(edi, VA as u32)?;
                a.call(c.exact)?;
                round(a)?;
            }
            Ok(())
        })
    });
    for process in 0..PROCESSES {
        g.word(CR3S + 8 * process, space(process).0 | if how.pcid { (process + 1) | NO_FLUSH } else { 0 });
        g.word(DONES + 64 * process, first_number(process).into());
        g.word(NEXTS + 64 * process, first_number(process).into());
    }
    g
}

// ---- what the kernel must not touch: CR4.SMEP and CR4.SMAP

/// How an access ends (SDM 5.6.1): with this error code, or -1.
fn end_of(rights: u64, guard: i32, access: i32) -> i32 {
    let (what, by_user, ac) = (access & 3, access & BY_USER != 0, access & WITH_AC != 0);
    let allowed = match what {
        STORE => rights & 2 != 0,
        FETCH => rights & NO_EXECUTE == 0,
        _ => true,
    };
    let its = match (by_user, rights & 4 != 0) {
        (true, user) => user,
        (false, false) => true,
        (false, true) if what == FETCH => guard & SMEP == 0,
        (false, true) => ac || guard & SMAP == 0,
    };
    if rights & 1 != 0 && allowed && its {
        return -1;
    }
    rights as i32 & 1 | if what == STORE { 2 } else { 0 } | if by_user { 4 } else { 0 } | if what == FETCH { 0x10 } else { 0 }
}

/// CR4 changes while the page's entry stays in the TLB, then the page's rights while CR4 stays.
fn guards(rounds: u32) {
    const RIGHTS: [u64; 8] = [7, 5, 3, 1, 7 | NO_EXECUTE, 3 | NO_EXECUTE, 0, 7];
    const GUARDS: [i32; 6] = [SMEP | SMAP, SMAP, 0, SMEP, SMEP | SMAP, 0];
    for how in ways(&[1, 2, 4]).into_iter().map(|h| How { guard: true, ..h }) {
        let g = guest(&how, Some(VA), None, |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                for (n, rights) in RIGHTS.into_iter().enumerate() {
                    next(a)?;
                    // By the kernel's own address for it.
                    fill(a, place(frame(n as u64 % 2)), r12d)?;
                    set_word(a, PTES, if rights == 0 { 0 } else { frame(n as u64 % 2) | rights })?;
                    shoot(a, c, VA, Flush::Invlpg)?;
                    a.mov(dword_ptr(USER), (rights >> 2 & 1) as i32)?;
                    for (m, bits) in GUARDS.into_iter().enumerate() {
                        a.mov(edi, bits)?;
                        ask(a, c, act::GUARD)?;
                        for by in [0, WITH_AC, BY_USER] {
                            for what in [STORE, FETCH, READ] {
                                // Each comes first somewhere.
                                let what = (what + m as i32 + n as i32) % 3;
                                let to = VA + [128, FUNCTION, 0][what as usize];
                                ask_must(a, c, what | by, to, end_of(rights, bits, what | by))?;
                            }
                        }
                        if rights & (1 | NO_EXECUTE) == 1 {
                            a.mov(ebp, r12d)?;
                            ask_page(a, c, VA)?;
                        }
                    }
                    round(a)?;
                }
                Ok(())
            })
        });
        drive("guard", &how, g, rounds, alone);
    }
}

// ---- entries of another address space: INVPCID

/// What changed in one address space is dropped from the other, or from its own, by each type of INVPCID. Every space keeps its
/// entries when CR3 changes. Nobody writes the frames.
fn invpcids(rounds: u32) {
    /// The last is global, and the same in both.
    const N: u64 = 4;
    const MANY: u64 = 16;
    let tables = [PTES, space(0).1];
    let entry = |i: u64, at: u64| frame(at) | if i == N - 1 { 0x107 } else { 7 };
    for how in ways(&[1, 2, 4]).into_iter().map(|h| How { pcid: true, ..h }) {
        let g = guest(&how, Some(VA), None, |a, c| {
            let see = |a: &mut CodeAssembler, which: usize, maps: &[[u64; N as usize]; 2]| {
                go_to(a, c, cr3s(&how, true)[which])?;
                (0..N).try_for_each(|i| {
                    a.mov(ebp, 1000 + maps[which][i as usize] as i32)?;
                    ask_page(a, c, VA + PAGE * i)
                })
            };
            repeat(a, rounds, |a| {
                let mut maps = [[0, 1, 2, 3], [4, 5, 6, 3]];
                for (table, map) in tables.into_iter().zip(maps) {
                    for (i, at) in (0..N).zip(map) {
                        a.mov(qword_ptr(table + 8 * i), entry(i, at) as i32)?;
                    }
                }
                shoot(a, c, 0, Flush::Every)?;
                let mut step = 0;
                for from in [0, 1] {
                    for changed in [0, 1] {
                        for kind in [Flush::One, Flush::Context, Flush::NotGlobal, Flush::Every] {
                            step += 1;
                            see(a, changed, &maps)?;
                            see(a, from, &maps)?;
                            // The last two types don't look at it.
                            let named = if matches!(kind, Flush::One | Flush::Context) { changed } else { 1 - changed };
                            a.mov(qword_ptr(FLUSH_PCID), named as i32)?;
                            for i in 0..N {
                                // A global entry stays unless it is type 2.
                                let both = i == N - 1;
                                if both && kind != Flush::Every {
                                    continue;
                                }
                                let to = (step * 5 + i * 3) % MANY;
                                for which in if both { 0..2 } else { changed..changed + 1 } {
                                    maps[which][i as usize] = to;
                                    a.mov(qword_ptr(tables[which] + 8 * i), entry(i, to) as i32)?;
                                }
                                if kind == Flush::One {
                                    shoot(a, c, VA + PAGE * i, kind)?;
                                }
                            }
                            if kind != Flush::One {
                                shoot(a, c, 0, kind)?;
                            }
                            see(a, changed, &maps)?;
                            see(a, 1 - changed, &maps)?;
                            round(a)?;
                        }
                    }
                }
                go_to(a, c, cr3s(&how, true)[0])
            })
        });
        make_space(&g, 0);
        for n in 0..MANY {
            put(&g, frame(n), 1000 + n as u32);
        }
        drive("invpcid", &how, g, rounds, alone);
    }
}

// ---- 32-bit code

/// At [`COMPAT`], for user mode with edi and ebp as in [`Calls`]. Each ends with `int BACK_32`.
mod compat {
    use super::*;

    /// Runs the page's function and reads its word, to edx and ebx.
    pub const RUN: u64 = 0;
    /// [`renumber`].
    pub const RENUMBER: u64 = 0x100;
    /// Rewrites its own next instruction, and answers with that in edx and ebx.
    pub const OWN: u64 = 0x200;
    /// Copies eax to edx. In 32-bit code the first byte is a `dec eax`, and both kinds of user code call it, so whose block runs shows.
    pub const BOTH: u64 = 0x300;

    pub fn put(g: &Guest) {
        let run = assemble(32, COMPAT + RUN, |a| {
            a.lea(eax, dword_ptr(edi + FUNCTION as i32))?;
            a.call(eax)?;
            a.call(COMPAT + BOTH)?;
            a.inc(edx)?;
            a.mov(ebx, dword_ptr(edi))?;
            a.int(i32::from(BACK_32))
        });
        let renumber = assemble(32, COMPAT + RENUMBER, |a| {
            a.mov(dword_ptr(edi + FUNCTION as i32 + 1), ebp)?;
            a.mov(dword_ptr(edi), ebp)?;
            a.int(i32::from(BACK_32))
        });
        let own = assemble(32, COMPAT + OWN, |a| {
            // The store has six bytes, and the operand follows one.
            a.mov(dword_ptr(COMPAT + OWN + 6 + 1), ebp)?;
            a.mov(edx, 0)?;
            a.mov(ebx, edx)?;
            a.int(i32::from(BACK_32))
        });
        for (at, code) in [(RUN, run), (RENUMBER, renumber), (OWN, own), (BOTH, vec![0x48, 0x89, 0xc2, 0xc3])] {
            g.ram.write(COMPAT + at, &code).expect("in RAM");
        }
    }
}

/// The same bytes are 64-bit code for some and 32-bit code for others, and both kinds rewrite them.
fn compats(rounds: u32) {
    for how in both(&[1, 2, 4]).into_iter().map(|h| How { compat: true, ..h }) {
        let g = guest(&how, Some(VA), None, |a, c| {
            let by_32 = |a: &mut CodeAssembler, what| {
                let mut back = a.create_label();
                a.mov(edi, VA as u32)?;
                to_compat(a, COMPAT + what, back)?;
                at(a, &mut back)
            };
            a.xor(r12d, r12d)?;
            repeat(a, rounds, |a| {
                for step in 0..3 {
                    next(a)?;
                    if step == 1 {
                        renumber(a, place(VA), r12d)?;
                    } else {
                        by_32(a, compat::RENUMBER)?;
                    }
                    if how.running {
                        done(a, c, VA)?;
                    } else {
                        ask_page(a, c, VA)?;
                    }
                    if step == 2 {
                        by_32(a, compat::OWN)?;
                        a.mov(eax, edx)?;
                        judge(a, c.wrong, 32, true)?;
                        a.mov(eax, ebx)?;
                        judge(a, c.wrong, 33, true)?;
                    }
                    round(a)?;
                }
                Ok(())
            })
        });
        put(&g, frame(0), 0);
        g.word(PTES, frame(0) | 7);
        g.word(WHAT, VA);
        drive("compat", &how, g, rounds, alone);
    }
}

// ---- a page of 1 GiB

/// What the entry for [`GIB_VA`] is: one page over all of the RAM, or a directory with the chunks in another order, whole or in pieces.
#[derive(Clone, Copy)]
enum Gib {
    Page(u64),
    Large,
    Small,
}

const GIB_PAGES: [Gib; 6] = [Gib::Page(0x87), Gib::Large, Gib::Page(0x187), Gib::Small, Gib::Page(0x83), Gib::Page(0x187)];

impl Gib {
    fn entry(self) -> u64 {
        match self {
            Gib::Page(flags) => flags,
            Gib::Large => GIB_TABLES | 7,
            Gib::Small => (GIB_TABLES + PAGE) | 7,
        }
    }

    /// The chunk that is behind this one's address.
    fn chunk(self, chunk: u64) -> u64 {
        if matches!(self, Gib::Page(_)) { chunk } else { (chunk + 1) % 3 }
    }

    /// One `invlpg` drops all of a page of 1 GiB, wherever in it, though most of it isn't RAM.
    fn drop(self, a: &mut CodeAssembler, c: &Calls) -> Asm {
        match self {
            Gib::Page(_) => shoot(a, c, GIB_VA + 0x2345_6123, Flush::Invlpg),
            _ => shoot(a, c, 0, Flush::Cr3),
        }
    }
}

fn gibs(rounds: u32) {
    const HERE: u64 = CHUNKS + 7 * PAGE;
    let pieces = [0, 1, 7, 63, 64, 255, 256, 511];
    let number = |chunk: u64, piece: u64| (1000 * (chunk + 1) + piece) as u32;
    for how in both(&[1, 2, 4]) {
        if how.running && checked() {
            continue;
        }
        let g = guest(&how, None, None, |a, c| {
            a.xor(r12d, r12d)?;
            repeat(a, if how.running { rounds * 16 } else { rounds }, |a| {
                for (n, page) in GIB_PAGES.into_iter().enumerate() {
                    if how.running && matches!(page, Gib::Page(0x83)) {
                        // Those who run it do so from user mode too. The next one drops this one's entry by an `invlpg`.
                        continue;
                    }
                    if how.running {
                        next(a)?;
                        fill(a, place(HERE + CHUNK * page.chunk(0)), r12d)?;
                    }
                    a.mov(qword_ptr(ROOT + PAGE + 16), page.entry() as i32)?;
                    let before = (n + GIB_PAGES.len() - 1) % GIB_PAGES.len();
                    GIB_PAGES[if how.running && before == 4 { 3 } else { before }].drop(a, c)?;
                    if how.running {
                        done(a, c, GIB_VA + HERE)?;
                    } else {
                        a.mov(dword_ptr(USER), (page.entry() >> 2 & 1) as i32)?;
                        for chunk in 0..3 {
                            for piece in pieces {
                                a.mov(ebp, number(page.chunk(chunk), piece))?;
                                ask_page(a, c, GIB_VA + CHUNKS + CHUNK * chunk + PAGE * piece)?;
                            }
                        }
                    }
                    round(a)?;
                }
                Ok(())
            })
        });
        for chunk in 0..3 {
            for piece in 0..512 {
                put(&g, CHUNKS + CHUNK * chunk + PAGE * piece, if how.running { 0 } else { number(chunk, piece) });
                let to = CHUNKS + CHUNK * Gib::Small.chunk(chunk) + PAGE * piece;
                g.word(GIB_TABLES + PAGE * (2 + chunk) + 8 * piece, to | 7);
            }
            let slot = 8 * (CHUNKS / CHUNK + chunk);
            g.word(GIB_TABLES + slot, (CHUNKS + CHUNK * Gib::Large.chunk(chunk)) | 0x87);
            g.word(GIB_TABLES + PAGE + slot, (GIB_TABLES + PAGE * (2 + chunk)) | 7);
        }
        g.word(ROOT + PAGE + 16, GIB_PAGES[GIB_PAGES.len() - 1].entry());
        g.word(WHAT, GIB_VA + HERE);
        drive("gib", &how, g, rounds, alone);
    }
}
