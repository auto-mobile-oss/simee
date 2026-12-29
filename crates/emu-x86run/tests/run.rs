//! Translated code written by hand, run by the runtime on the CPU it is for.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod rig;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emu_x86cache::{Block, BlockId, Cache, NewCode, PageId, Patch};
use emu_x86cpu::{CodeMode, CpuState, Exception, cr0, cr4, efer, offset, rflags, seg};
use emu_x86dec::Model;
use emu_x86gen::{FlagsAt, Key, Point, Term, area};
use emu_x86walk::tlb::{Entry, Flush, answers, drops};
use emu_x86walk::{Access, By, Operation, Size};
use rig::*;
use simee_emu_x86run::{Area, Blocks, CodeMemory, Error, Filled, HostPage, Left};

const VA: u64 = 0x7f12_3456_7000;

/// Another value in every register, and a guest MXCSR and x87 state that aren't the host's.
fn fill(area: &mut Area, flags: u64) -> CpuState {
    let s = area.state();
    for (i, r) in s.gpr.iter_mut().enumerate() {
        *r = 0x0123_4567_89ab_cdef_u64.rotate_left(i as u32 * 4) ^ i as u64;
    }
    // IF and IOPL stand for what isn't the host's business.
    s.rflags = rflags::ONE | rflags::IF | rflags::IOPL | flags;
    s.rip = 0xdead_beef;
    for (i, b) in s.fpu.0[160..416].iter_mut().enumerate() {
        *b = (i * 7 + 3) as u8;
    }
    // FCW: 64-bit precision's rounding is up. Tags: registers 0 to 2 in use.
    s.fpu.0[..5].copy_from_slice(&[0x7f, 0x0b, 0, 0, 0x07]);
    for (n, st) in s.fpu.0[32..160].chunks_mut(16).enumerate() {
        // 80-bit numbers, normalized.
        st[..10].copy_from_slice(&[n as u8, 1, 2, 3, 4, 5, 6, 0x87, 0x10 + n as u8, 0x40]);
    }
    // Round toward zero, flush to zero, all masked, "inexact" seen.
    s.fpu.0[24..28].copy_from_slice(&0xffa0u32.to_le_bytes());
    s.clone()
}

fn assert_state(got: &CpuState, expect: &CpuState, what: &str) {
    assert_eq!((got.gpr, got.rip, got.rflags), (expect.gpr, expect.rip, expect.rflags), "{what}");
    assert_eq!(got.fpu.0, expect.fpu.0, "{what}");
    assert!(got == expect, "{what}: something no block touches");
}

fn all_flags() -> impl Iterator<Item = u64> {
    let bits = [rflags::CF, rflags::PF, rflags::AF, rflags::ZF, rflags::SF, rflags::OF];
    (0..64u32).map(move |n| bits.iter().enumerate().filter(|(i, _)| (n >> i) & 1 != 0).map(|(_, b)| b).sum())
}

#[test]
fn every_way_out_leaves_the_state_exact() {
    let mut rig = Rig::new();
    let interpret = code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET);
    let exit = code!("movabs r11, 0x123456789abcd", "mov r10d, 5", "call qword ptr gs:[{S}]"; S = area::stub::EXIT);
    let indirect = code!("movabs r11, 0x123456789abcd", "mov r10d, 78", "jmp qword ptr gs:[{S}]"; S = area::stub::INDIRECT);
    let poll = code!("call qword ptr gs:[{S}]"; S = area::stub::POLL);
    let miss =
        code!("mov r10, rcx", "mov r11d, {W}", "call qword ptr gs:[{S}]"; S = area::stub::MISS, W = area::access(USER, 8, true, false));
    let interpret = rig.simple(KERNEL, interpret);
    let exit = rig.simple(KERNEL, exit);
    let indirect = rig.simple(KERNEL, indirect);
    let poll = rig.simple(KERNEL, poll);
    let miss = rig.simple(USER, miss);
    let remote = rig.area.remote();
    for flags in all_flags() {
        let mut expect = fill(&mut rig.area, flags);
        for (block, requested, left, rip) in [
            (interpret, false, Left::Interpret, PC),
            (exit, false, Left::NoBlock { from: Some((exit.id, 5)) }, 0x1_2345_6789_abcd),
            (indirect, false, Left::NoBlock { from: None }, 0x1_2345_6789_abcd),
            (indirect, true, Left::Request, 0x1_2345_6789_abcd),
            (poll, true, Left::Request, PC),
            (miss, false, Left::Miss { va: expect.gpr[1], access: Access { kind: Operation::Write, by: By::User } }, PC),
        ] {
            if requested {
                remote.request(4);
            }
            assert_eq!(rig.run(block), left);
            assert_eq!(rig.area.take_requests(), if requested { 4 } else { 0 });
            expect.rip = rip;
            assert_state(rig.area.registers_mut(), &expect, &format!("{left:?}, without x87"));
            assert_state(rig.area.state(), &expect, &format!("{left:?}"));
        }
    }
}

#[test]
fn guest_registers_are_where_the_contract_says() {
    let mut rig = Rig::new();
    // Adds its own number to each register. r10, r11 and r13 are in memory; r13 is guest rsp.
    let code = code!(
        "lea rcx, [rcx + 1]", "lea rdx, [rdx + 2]", "lea rbx, [rbx + 3]", "lea r13, [r13 + 4]", "lea rbp, [rbp + 5]",
        "lea rsi, [rsi + 6]", "lea rdi, [rdi + 7]", "lea r8, [r8 + 8]", "lea r9, [r9 + 9]", "lea r12, [r12 + 12]",
        "lea r14, [r14 + 14]", "lea r15, [r15 + 15]",
        ".irp n,10,11,13", "mov r10, gs:[{GPR} + 8 * \\n]", "lea r10, [r10 + \\n]", "mov gs:[{GPR} + 8 * \\n], r10", ".endr",
        "paddq xmm15, xmm0", "call qword ptr gs:[{X87}]", "fld1",
        "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET, GPR = area::STATE + offset::GPR, X87 = area::stub::X87);
    let block = rig.simple(KERNEL, code);
    let mut expect = fill(&mut rig.area, rflags::CF | rflags::OF);
    assert_eq!(rig.run(block), Left::Interpret);
    for (i, r) in expect.gpr.iter_mut().enumerate() {
        *r += i as u64;
    }
    expect.rip = PC;
    let word = |s: &CpuState, r: usize, half: usize| {
        let at = 160 + 16 * r + 8 * half;
        u64::from_le_bytes(s.fpu.0[at..at + 8].try_into().expect("8 bytes"))
    };
    for half in 0..2 {
        let sum = word(&expect, 15, half).wrapping_add(word(&expect, 0, half));
        let at = 160 + 16 * 15 + 8 * half;
        expect.fpu.0[at..at + 8].copy_from_slice(&sum.to_le_bytes());
    }
    let got = rig.area.state().clone();
    assert_eq!(got.gpr, expect.gpr);
    assert_eq!(got.fpu.0[160..], expect.fpu.0[160..]);
    // TOP went from 0 to 7, whose register now holds 1.0. The image has the registers from the top.
    assert_eq!((got.fpu.0[3] >> 3) & 7, 7);
    assert_eq!(got.fpu.0[4], 0x87);
    assert_eq!(got.fpu.0[32..42], [0, 0, 0, 0, 0, 0, 0, 0x80, 0xff, 0x3f]);
    assert_eq!(got.fpu.0[48..58], expect.fpu.0[32..42]);
}

#[test]
fn the_hosts_own_state_comes_back() {
    let mut rig = Rig::new();
    let block = rig.simple(KERNEL, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    fill(&mut rig.area, 0);
    let mxcsr = || {
        let mut v = 0u32;
        // SAFETY: stores MXCSR in a local.
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &mut v) };
        v
    };
    let before = mxcsr();
    let locals: Vec<u64> = (0..32).map(|i| std::hint::black_box(i * 3)).collect();
    for _ in 0..100 {
        assert_eq!(rig.run(block), Left::Interpret);
        assert_eq!(mxcsr() & !0x3f, before & !0x3f);
    }
    assert_eq!(1.0f64 / std::hint::black_box(3.0), 0.333_333_333_333_333_3, "rounding is the host's");
    assert!(locals.iter().enumerate().all(|(i, v)| *v == i as u64 * 3));
}

/// The rig's blocks, with somebody who fills misses.
struct Filling<'a> {
    rig: &'a Table,
    /// What to insert for a miss, if anything, and what to answer.
    with: Option<(u64, HostPage)>,
    answer: bool,
    asked: Mutex<Vec<(u64, Access)>>,
}

impl Blocks for Filling<'_> {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        self.rig.point(host)
    }
    fn block(&self, host: u32) -> Option<BlockId> {
        self.rig.block(host)
    }
    fn fill(&self, area: &mut Area, host: u32, va: u64, access: Access, _len: Option<u16>) -> Filled {
        assert!(self.rig.block(host).is_some() && self.rig.point(host).is_some(), "{host:#x} is where the block missed");
        self.asked.lock().expect("no panic").push((va, access));
        if let Some((frame, host)) = self.with {
            area.insert(va, USER_PAGE.entry(va, frame, 0).0, host, true);
        }
        if self.answer { Filled::Entry } else { Filled::No }
    }
}

#[test]
fn a_miss_is_filled_on_the_spot() {
    let mut rig = Rig::new();
    let block = load(&mut rig, USER);
    let access = Access { kind: Operation::Read, by: By::User };
    let page = Some((77, rig.memory.page(77 << 12).expect("RAM")));
    // (the address, what is inserted, the answer, how often it asks, how it ends)
    let miss = |va| Left::Miss { va, access };
    for (va, with, answer, asks, end) in [
        (VA + 0x18, None, false, 1, miss(VA + 0x18)),
        // It said yes and inserted nothing: once is enough.
        (VA + 0x18, None, true, 1, miss(VA + 0x18)),
        // Over the end of the page: the interpreter's at once.
        (VA + 0xffc, page, true, 0, Left::Interpret),
        (VA + 0x18, page, true, 1, Left::Interpret),
        // It is there now.
        (VA + 0x18, None, false, 0, Left::Interpret),
    ] {
        let mut expect = fill(&mut rig.area, rflags::ZF);
        rig.area.state().gpr[1] = va;
        expect.gpr[1] = va;
        let blocks = Filling { rig: &rig.blocks, with, answer, asked: Mutex::default() };
        assert_eq!(rig.area.run(&rig.code, &rig.memory, &blocks, block), end, "{va:#x}");
        assert_eq!(blocks.asked.into_inner().expect("no panic"), vec![(va, access); asks]);
        if end == Left::Interpret && va == VA + 0x18 {
            (expect.gpr[0], expect.rip) = ((77 << 16) | 3, PC + 3);
            // Behind the load the block has the flags of its own check, which nobody saved.
            expect.rflags = expect.rflags & !rflags::ARITHMETIC | rig.area.registers().rflags & rflags::ARITHMETIC;
        } else {
            expect.rip = PC;
            expect.rflags &= !rflags::ARITHMETIC;
        }
        assert_state(rig.area.registers(), &expect, "exact again");
    }
}

/// Lets each access go to one page, and inserts nothing.
struct OneByOne<'a> {
    rig: &'a Table,
    page: HostPage,
    asked: Mutex<Vec<(u64, Option<u16>)>>,
}

impl Blocks for OneByOne<'_> {
    fn point(&self, host: u32) -> Option<(Key, Point)> {
        self.rig.point(host)
    }
    fn block(&self, host: u32) -> Option<BlockId> {
        self.rig.block(host)
    }
    fn fill(&self, _area: &mut Area, _host: u32, va: u64, _access: Access, len: Option<u16>) -> Filled {
        self.asked.lock().expect("no panic").push((va, len));
        if len.is_some() { Filled::Once(self.page) } else { Filled::No }
    }
}

#[test]
fn an_access_is_let_through_once() {
    let mut rig = Rig::new();
    // Twice the same address, which is no reason to give up.
    let code = code!(
        check!("TABLE", "8", "4088", "WORD", "mov [r10 + r11], rax"),
        check!("TABLE", "8", "4088", "WORD", "add [r10 + r11], rdx"),
        "call qword ptr gs:[{INTERPRET}]";
        TABLE = area::USER_TLB, WORD = area::access(USER, 8, true, false), MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET);
    let store = rig.simple(USER, code);
    let page = rig.memory.page(77 << 12).expect("RAM");
    for round in 0..3u64 {
        let mut expect = fill(&mut rig.area, rflags::ZF);
        rig.area.state().gpr[1] = VA + 0x20;
        rig.area.state().gpr[0] = round;
        (expect.gpr[1], expect.gpr[0], expect.rip) = (VA + 0x20, round, PC);
        let blocks = OneByOne { rig: &rig.blocks, page, asked: Mutex::default() };
        assert_eq!(rig.area.run(&rig.code, &rig.memory, &blocks, store), Left::Interpret);
        assert_eq!(blocks.asked.into_inner().expect("no panic"), vec![(VA + 0x20, Some(8)); 2], "nothing is kept");
        expect.rflags = expect.rflags & !rflags::ARITHMETIC | rig.area.registers().rflags & rflags::ARITHMETIC;
        assert_state(rig.area.registers(), &expect, "the stores change no register");
        let mut now = [0; 8];
        rig.ram.read((77 << 12) + 0x20, &mut now).expect("in RAM");
        assert_eq!(u64::from_le_bytes(now), round.wrapping_add(expect.gpr[2]));
    }
}

/// Its stub looks the page up again after the miss, so it needs an entry.
#[test]
fn a_repeated_string_instruction_is_not_let_through_once() {
    let mut rig = Rig::new();
    let code = code!(
        "mov r10d, {TABLE}", "mov r11d, {WORD}", "call qword ptr gs:[{STRING}]",
        "test r11d, r11d", "jz 805f", "call qword ptr gs:[{MISS}]",
        "805: call qword ptr gs:[{INTERPRET}]";
        TABLE = area::USER_TLB, WORD = area::access(USER, 8, false, false), STRING = area::stub::STRING, MISS = area::stub::MISS,
        INTERPRET = area::stub::INTERPRET);
    let string = rig.simple(USER, code);
    fill(&mut rig.area, 0);
    let s = rig.area.state();
    (s.gpr[1], s.gpr[7]) = (4, VA);
    let blocks = OneByOne { rig: &rig.blocks, page: rig.memory.page(77 << 12).expect("RAM"), asked: Mutex::default() };
    let access = Access { kind: Operation::Write, by: By::User };
    assert_eq!(rig.area.run(&rig.code, &rig.memory, &blocks, string), Left::Miss { va: VA, access });
    assert_eq!(blocks.asked.into_inner().expect("no panic"), [(VA, None)]);
}

#[test]
fn a_miss_is_filled_and_then_hits_without_rust() {
    let mut rig = Rig::new();
    let load = load(&mut rig, USER);
    let mut expect = fill(&mut rig.area, rflags::ZF);
    rig.area.state().gpr[1] = VA + 0x18;
    expect.gpr[1] = VA + 0x18;
    // The check has compared, so the block says the flags are in the area.
    let access = Access { kind: Operation::Read, by: By::User };
    assert_eq!(rig.run(load), Left::Miss { va: VA + 0x18, access });
    expect.rip = PC;
    expect.rflags &= !rflags::ARITHMETIC;
    assert_state(rig.area.registers(), &expect, "as it was before the load");
    assert_eq!(rig.resume(), Some(Left::Miss { va: VA + 0x18, access }), "still not there");
    rig.insert(VA, 77, 0, USER_PAGE);
    assert_eq!(rig.resume(), Some(Left::Interpret));
    assert_eq!(rig.area.registers().gpr[0], (77 << 16) | 3);
    assert_eq!(rig.area.registers().rip, PC + 3);
    assert_eq!(rig.resume(), None, "only after a miss");

    let misses = rig.area.misses();
    rig.area.state().gpr[0] = 0;
    assert_eq!(rig.run(load), Left::Interpret);
    assert_eq!(rig.area.registers().gpr[0], (77 << 16) | 3);
    assert_eq!(rig.area.misses(), misses, "the check in line passed");

    // 512 pages on is the same slot of the first table: the stub finds each in the second.
    rig.insert(VA + (512 << 12), 78, 0, USER_PAGE);
    for (va, frame) in [(VA + (512 << 12), 78), (VA, 77), (VA + (512 << 12), 78)] {
        rig.area.state().gpr[1] = va;
        assert_eq!(rig.run(load), Left::Interpret);
        assert_eq!(rig.area.registers().gpr[0], first_word(frame));
    }
    assert_eq!(rig.area.misses(), misses + 3);
}

#[test]
fn a_changed_state_or_new_code_has_no_place_to_resume() {
    let mut rig = Rig::new();
    let load = load(&mut rig, USER);
    let miss = |rig: &mut Rig| {
        rig.area.state().gpr[1] = VA;
        assert!(matches!(rig.run(load), Left::Miss { .. }));
    };
    miss(&mut rig);
    rig.area.registers_mut();
    assert_eq!(rig.resume(), None);
    miss(&mut rig);
    rig.area.select(5);
    assert_eq!(rig.resume(), None);
    miss(&mut rig);
    // The first region is filled again.
    rig.code.write_block(NewCode { of: rig.code.id(), id: BlockId(0), at: 0, code: &[0xcc; 16] });
    assert_eq!(rig.resume(), None);
}

#[test]
fn a_page_is_for_the_code_that_may_use_it() {
    let mut rig = Rig::new();
    let (user, kernel, both) = (load(&mut rig, USER), load(&mut rig, KERNEL), load(&mut rig, KERNEL_BOTH));
    let (user_page, kernel_page) = (VA, 0xffff_8880_0000_0000);
    rig.insert(user_page, 10, 0, USER_PAGE);
    rig.insert(kernel_page, 11, 0, KERNEL_PAGE);
    // Twice: the first fills the first table, and must not leave a page there that the other kind of code finds.
    for _ in 0..2 {
        for (block, va, frame) in [
            (both, user_page, Some(10)),
            (both, kernel_page, Some(11)),
            (user, user_page, Some(10)),
            (user, kernel_page, None),
            (kernel, kernel_page, Some(11)),
            (kernel, user_page, None),
        ] {
            rig.area.state().gpr[1] = va;
            match (rig.run(block), frame) {
                (Left::Interpret, Some(frame)) => assert_eq!(rig.area.registers().gpr[0], first_word(frame)),
                (Left::Miss { access, .. }, None) => assert_eq!(access.by, if block == user { By::User } else { By::Supervisor }),
                (left, _) => panic!("{left:?} for {va:#x}, expected {frame:?}"),
            }
        }
    }
}

/// Kernel code that may touch both kinds of pages has a table for them, so that neither misses more than once.
#[test]
fn both_kinds_of_pages_hit_after_the_first_miss() {
    let mut rig = Rig::new();
    let both = load(&mut rig, KERNEL_BOTH);
    // A program for the kernel has supervisor pages in the lower half too.
    let pages = [(VA, 10, USER_PAGE), (0xffff_8880_0000_1000, 11, KERNEL_PAGE), (0x20_2000, 12, Kind { global: false, ..KERNEL_PAGE })];
    let round = |rig: &mut Rig, misses: u64| {
        let before = rig.area.misses();
        for (va, frame, _) in pages {
            rig.area.state().gpr[1] = va;
            assert_eq!(rig.run(both), Left::Interpret);
            assert_eq!(rig.area.registers().gpr[0], first_word(frame));
        }
        assert_eq!(rig.area.misses() - before, misses);
    };
    for pcid in [0, 1] {
        rig.area.select(pcid);
        for (va, frame, kind) in pages {
            // The global one is everybody's.
            if pcid == 0 || !kind.global {
                rig.insert(va, frame, pcid, kind);
            }
        }
        round(&mut rig, 3);
        round(&mut rig, 0);
    }
    // Each process has its own.
    rig.area.select(0);
    round(&mut rig, 0);
    // The write tags of all go, and what was copied with them.
    for frame in 0..100 {
        rig.area.remote().clear_write_tags(frame << 12);
    }
    round(&mut rig, 3);
}

#[test]
fn a_write_needs_a_write_tag() {
    let mut rig = Rig::new();
    let (load, store) = (load(&mut rig, USER), store(&mut rig, USER));
    let write = Access { kind: Operation::Write, by: By::User };
    // Slot 0 of the first table and set 0 of the second have their own empty tags.
    for va in [VA, 0x7f00_0000_0000] {
        rig.insert(va, 20, 0, Kind { writable: false, ..USER_PAGE });
        rig.area.state().gpr[1] = va;
        rig.area.state().gpr[0] = 0x5555;
        for _ in 0..2 {
            assert_eq!(rig.run(store), Left::Miss { va, access: write });
            assert_eq!(rig.run(load), Left::Interpret);
            assert_eq!(rig.area.registers().gpr[0], first_word(20));
        }
        rig.insert(va, 20, 0, USER_PAGE);
        rig.area.state().gpr[0] = 0x5555;
        for _ in 0..2 {
            assert_eq!(rig.run(store), Left::Interpret);
        }
        assert_eq!(rig.ram.read_u64(20 << 12), Ok(0x5555));
        put(&rig.ram, 20 << 12, first_word(20));
    }
}

#[test]
fn empty_tables_hold_no_address() {
    let mut rig = Rig::new();
    let blocks = [load(&mut rig, USER), load(&mut rig, KERNEL), load(&mut rig, KERNEL_BOTH), store(&mut rig, USER)];
    let edges =
        [0, 8, 0xff8, 0x1000, 0x1f_f000, 0x7fff_ffff_f000, 0xffff_8000_0000_0000, u64::MAX - 0xfff, u64::MAX - 7, 1 << 63, (1 << 63) + 8];
    for block in blocks {
        for va in edges {
            rig.area.state().gpr[1] = va;
            assert!(matches!(rig.run(block), Left::Miss { va: v, .. } if v == va), "{va:#x}");
        }
    }
}

#[test]
fn an_access_across_a_page_is_interpreted() {
    let mut rig = Rig::new();
    let load = load(&mut rig, USER);
    rig.insert(VA, 5, 0, USER_PAGE);
    rig.insert(VA + 0x1000, 6, 0, USER_PAGE);
    for (offset, whole) in [(0xff8, true), (0xff9, false), (0xfff, false)] {
        let before = 0x99;
        rig.area.state().gpr[0] = before;
        rig.area.state().gpr[1] = VA + offset;
        assert_eq!(rig.run(load), Left::Interpret);
        let s = rig.area.registers();
        assert_eq!((s.rip, s.gpr[0]), if whole { (PC + 3, (5 << 16) | 511) } else { (PC, before) }, "{offset:#x}");
    }
}

/// `push rax` by kernel code (or user code) through the kept entry.
fn push(rig: &mut Rig, mode: CodeMode) -> Block {
    macro_rules! push {
        ($entry:expr) => {
            code!(
                "lea r10, [r13 - 8]", "xor r10, gs:[{E}]", "cmp r10, 4088", "ja 801f", "add r10, gs:[{E} + 16]",
                "802:", "mov [r10], rax", "lea r13, [r13 - 8]",
                mark!(1), "call qword ptr gs:[{INTERPRET}]",
                "801:", mark!(2), "lea r10, [r13 - 8]", "mov r11d, {W}", "call qword ptr gs:[{MISS}]", "add r10, r11", "jmp 802b";
                E = $entry, W = 0x7777_7777, MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
            .to_vec()
        };
    }
    let mut code = if mode.cpl() == 3 { push!(area::STACK_ENTRY[1]) } else { push!(area::STACK_ENTRY[0]) };
    put_word(&mut code, area::access(mode, 8, true, true));
    // rdx and rbx hold their values still, so the flags are those of comparing them.
    let flags = FlagsAt::Compare { a: 2, b: Term::Reg(3), size: 4 };
    let points = vec![point(0, 0, flags), point(at_mark(&code, 1), 1, FlagsAt::Saved), point(at_mark(&code, 2), 0, flags)];
    rig.block(key(PC, mode), &code, points)
}

#[test]
fn the_kept_stack_entry() {
    let mut rig = Rig::new();
    let (user, kernel, both) = (push(&mut rig, USER), push(&mut rig, KERNEL), push(&mut rig, KERNEL_BOTH));
    let kernel_stack = 0xffff_c900_0000_0000u64;
    rig.insert(VA, 30, 0, USER_PAGE);
    rig.insert(kernel_stack, 31, 0, KERNEL_PAGE);
    let push_at = |rig: &mut Rig, block, top: u64, value: u64| {
        let s = rig.area.state();
        (s.gpr[4], s.gpr[0]) = (top, value);
        rig.run(block)
    };
    for (block, top, frame) in [(user, VA + 0x1000, 30u64), (kernel, kernel_stack + 0x1000, 31)] {
        let before = rig.area.misses();
        for i in 1..=3u64 {
            assert_eq!(push_at(&mut rig, block, top - 8 * (i - 1), i), Left::Interpret);
            assert_eq!(rig.area.registers().gpr[4], top - 8 * i);
            assert_eq!(rig.ram.read_u64((frame << 12) + 0x1000 - 8 * i), Ok(i));
        }
        assert_eq!(rig.area.misses(), before + 1, "kept after the first");
    }
    // A user page reached with AC set isn't kept for the kernel: after `clac` it is out of reach.
    assert_eq!(push_at(&mut rig, both, VA + 0x1000, 9), Left::Interpret);
    assert!(matches!(push_at(&mut rig, kernel, VA + 0x1000, 9), Left::Miss { .. }));

    // Losing the write tag, another process, and an invalidation each empty it.
    let (entry, _) = USER_PAGE.entry(VA, 30, 0);
    rig.area.remote().clear_write_tags(30 << 12);
    assert!(matches!(push_at(&mut rig, user, VA + 0x1000, 9), Left::Miss { .. }));
    rig.insert(VA, 30, 0, USER_PAGE);
    assert_eq!(push_at(&mut rig, user, VA + 0x1000, 9), Left::Interpret);
    rig.area.select(3);
    assert!(matches!(push_at(&mut rig, user, VA + 0x1000, 9), Left::Miss { .. }));
    rig.area.select(0);
    assert_eq!(push_at(&mut rig, user, VA + 0x1000, 9), Left::Interpret);
    rig.area.flush(Flush::Page { va: entry.base, pcid: 0 });
    assert!(matches!(push_at(&mut rig, user, VA + 0x1000, 9), Left::Miss { .. }));
}

#[test]
fn a_page_that_is_never_canonical_is_for_the_interpreter_even_through_an_empty_kept_entry() {
    let mut rig = Rig::new();
    let push = push(&mut rig, USER);
    let mut expect = fill(&mut rig.area, 0);
    // The kept entry's empty tag is this very page: the check passes, and the store hits the guard.
    expect.gpr[4] = area::KEPT_EMPTY + 0x100;
    (expect.gpr[2], expect.gpr[3]) = (5, 7);
    *rig.area.state() = expect.clone();
    assert_eq!(rig.run(push), Left::Interpret);
    expect.rip = PC;
    expect.rflags |= rflags::CF | rflags::SF | rflags::AF; // 5 - 7
    assert_state(rig.area.state(), &expect, "");
}

#[test]
fn a_division_that_faults_is_the_guests() {
    let mut rig = Rig::new();
    let code = code!("lea rbx, [rbx + 1]", mark!(1), "div rcx", mark!(2), "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET);
    let points = vec![
        point(0, 0, FlagsAt::Host),
        point(at_mark(code, 1), 4, FlagsAt::Test { a: 6, b: Term::Reg(6), size: 8 }),
        point(at_mark(code, 2), 7, FlagsAt::Host),
    ];
    let block = rig.block(key(PC, USER), code, points);
    for (high, by) in [(0, 0), (5, 5), (u64::MAX, 1)] {
        let mut expect = fill(&mut rig.area, rflags::CF);
        expect.gpr[2] = high;
        expect.gpr[1] = by;
        expect.gpr[6] = 0;
        *rig.area.state() = expect.clone();
        assert_eq!(rig.run(block), Left::Exception(Exception::divide()));
        expect.gpr[3] += 1;
        expect.rip = PC + 4;
        expect.rflags = (expect.rflags & !rflags::ARITHMETIC) | rflags::ZF | rflags::PF;
        assert_state(rig.area.state(), &expect, &format!("{high} by {by}"));
    }
    let s = rig.area.state();
    (s.gpr[0], s.gpr[2], s.gpr[1]) = (100, 0, 7);
    assert_eq!(rig.run(block), Left::Interpret);
    assert_eq!((rig.area.registers().gpr[0], rig.area.registers().gpr[2]), (14, 2), "and the next one runs");
}

#[test]
fn a_misaligned_operand_is_the_interpreters() {
    let mut rig = Rig::new();
    let mut code = code!(check!("TABLE", "0", "4080", "WORD", "movaps xmm3, [r10 + r11]"), mark!(1), "call qword ptr gs:[{INTERPRET}]";
        TABLE = area::USER_TLB, WORD = 0x7777_7777, MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
    .to_vec();
    put_word(&mut code, area::access(USER, 16, false, false));
    let end = at_mark(&code, 1);
    let block = rig.block(key(PC, USER), &code, vec![point(0, 0, FlagsAt::Saved), point(end, 4, FlagsAt::Host)]);
    rig.insert(VA, 40, 0, USER_PAGE);
    for offset in 0..32 {
        let mut expect = fill(&mut rig.area, rflags::CF);
        expect.gpr[1] = VA + offset;
        expect.rflags &= !rflags::ARITHMETIC;
        *rig.area.state() = expect.clone();
        let left = rig.run(block);
        if offset % 16 == 0 {
            assert_eq!(left, Left::Interpret);
            expect.fpu.0[208..216].copy_from_slice(&((40 << 16) | (offset / 8)).to_le_bytes());
            expect.fpu.0[216..224].copy_from_slice(&((40 << 16) | (offset / 8 + 1)).to_le_bytes());
            assert_eq!(rig.area.state().fpu, expect.fpu);
        } else {
            // On the host it is the same signal as a covered access whose page was taken away. The interpreter raises the #GP.
            assert_eq!(left, Left::Interpret);
            expect.rip = PC;
            assert_state(rig.area.state(), &expect, &format!("{offset}"));
        }
    }
}

#[test]
fn unmasked_sse_and_x87_exceptions_are_the_guests() {
    for rig in [Rig::new(), Rig::without_xrstor()] {
        unmasked_exceptions(rig);
    }
}

fn unmasked_exceptions(mut rig: Rig) {
    let sse = rig.simple(USER, code!("divss xmm1, xmm2", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    let x87 = rig.simple(USER, code!("call qword ptr gs:[{X87}]", "fld1", "fldz", "fdivp st(1), st", "fwait", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET, X87 = area::stub::X87));
    let set = |rig: &mut Rig, mxcsr: u32, fcw: u16, cr4: u64| {
        fill(&mut rig.area, 0);
        let s = rig.area.state();
        s.fpu.0[..5].copy_from_slice(&[fcw as u8, (fcw >> 8) as u8, 0, 0, 0]);
        s.fpu.0[24..28].copy_from_slice(&mxcsr.to_le_bytes());
        s.fpu.0[176..180].copy_from_slice(&1.0f32.to_le_bytes());
        s.fpu.0[192..196].copy_from_slice(&0.0f32.to_le_bytes());
        s.cr4 = cr4;
    };
    const DIVIDE: u32 = 1 << 2;
    set(&mut rig, 0x1f80, 0x37f, cr4::OSXMMEXCPT);
    assert_eq!(rig.run(sse), Left::Interpret, "masked");
    assert_eq!(rig.area.state().fpu.mxcsr(), 0x1f80 | DIVIDE);
    assert_eq!(rig.run(x87), Left::Interpret, "masked");
    set(&mut rig, 0x1f80 & !(DIVIDE << 7), 0x37f, cr4::OSXMMEXCPT);
    assert_eq!(rig.run(sse), Left::Exception(Exception::simd()));
    let s = rig.area.state();
    assert_eq!((s.rip, s.fpu.mxcsr()), (PC, (0x1f80 & !(DIVIDE << 7)) | DIVIDE), "the exception is noted in MXCSR");
    assert_eq!(s.fpu.0[176..180], 1.0f32.to_le_bytes(), "and changed nothing");
    set(&mut rig, 0x1f80 & !(DIVIDE << 7), 0x37f, 0);
    assert_eq!(rig.run(sse), Left::Exception(Exception::undefined()));
    set(&mut rig, 0x1f80, 0x37f & !4, 0);
    assert_eq!(rig.run(x87), Left::Exception(Exception::x87()));
    assert_eq!(rig.area.state().fpu.0[2] & 4, 4, "FSW says why");
}

/// A block that counts in rbx until somebody asks for the vCPU.
fn spin(rig: &mut Rig) -> Block {
    let code = code!("980:", "lea rbx, [rbx + 1]", "cmp dword ptr gs:[{R}], 0", "je 980b", "call qword ptr gs:[{POLL}]", "jmp 980b";
        R = area::REQUEST, POLL = area::stub::POLL);
    rig.block(key(PC, USER), code, vec![point(0, 0, FlagsAt::Logic { result: 6, size: 8 })])
}

#[test]
fn another_thread_reaches_running_code() {
    let mut rig = Rig::new();
    let spin = spin(&mut rig);
    let remote = rig.area.remote();
    let told = Arc::new(AtomicU64::new(0));
    let asker = std::thread::spawn({
        let told = told.clone();
        move || {
            for round in 1..=500u64 {
                while told.load(Ordering::Acquire) != round - 1 {
                    std::thread::yield_now();
                }
                // The runtime's own business must not end the loop.
                remote.clear_write_tags(0x5000);
                remote.forget();
                remote.request(1 << (round % 8));
            }
        }
    });
    for round in 1..=500u64 {
        let before = rig.area.registers().gpr[3];
        rig.area.registers_mut().gpr[6] = 0;
        assert_eq!(rig.run(spin), Left::Request);
        let s = rig.area.registers();
        assert!(s.gpr[3] > before);
        assert_eq!((s.rip, s.rflags & rflags::ARITHMETIC), (PC, rflags::ZF | rflags::PF));
        assert_eq!(rig.area.take_requests(), 1 << (round % 8));
        told.store(round, Ordering::Release);
    }
    asker.join().expect("the asker");
}

#[test]
fn write_tags_go_from_a_running_vcpu() {
    let mut rig = Rig::new();
    // Stores rbx to [rcx], counting, for as long as the check passes.
    let mut code = code!("980:", "lea rbx, [rbx + 1]", check!("TABLE", "8", "4088", "WORD", "mov [r10 + r11], rbx"),
        "cmp dword ptr gs:[{R}], 0", "je 980b", "call qword ptr gs:[{POLL}]", "jmp 980b";
        TABLE = area::USER_TLB, WORD = 0x7777_7777, MISS = area::stub::MISS, R = area::REQUEST, POLL = area::stub::POLL)
    .to_vec();
    put_word(&mut code, area::access(USER, 8, true, false));
    let block = rig.block(key(PC, USER), &code, vec![point(0, 0, FlagsAt::Saved)]);
    let remote = rig.area.remote();
    let ram = rig.ram.clone();
    let rounds = 200;
    let clearer = std::thread::spawn(move || {
        for _ in 0..rounds {
            // Once it stores, the tag is there.
            put(&ram, 50 << 12, 0);
            while ram.read_u64(50 << 12) == Ok(0) {
                std::hint::spin_loop();
            }
            remote.clear_write_tags(50 << 12);
            while ram.read_u64(51 << 12) != Ok(1) {
                std::hint::spin_loop();
            }
            // It has left with a miss: nothing stores any more.
            let last = ram.read_u64(50 << 12);
            std::thread::sleep(Duration::from_micros(20));
            assert_eq!(ram.read_u64(50 << 12), last);
            put(&ram, 51 << 12, 0);
        }
    });
    put(&rig.ram, 51 << 12, 0);
    rig.area.state().gpr[1] = VA;
    for _ in 0..rounds {
        rig.insert(VA, 50, 0, USER_PAGE);
        assert!(matches!(rig.run(block), Left::Miss { va: VA, access: Access { kind: Operation::Write, .. } }));
        put(&rig.ram, 51 << 12, 1);
        while rig.ram.read_u64(51 << 12) != Ok(0) {
            std::hint::spin_loop();
        }
    }
    clearer.join().expect("the clearer");
}

#[test]
fn an_order_that_came_before_the_entry_is_carried_out() {
    let mut rig = Rig::new();
    let store = store(&mut rig, USER);
    // The page was looked at before it was watched, and entered after: the order is older than the entry.
    rig.area.remote().clear_write_tags(50 << 12);
    rig.insert(VA, 50, 0, USER_PAGE);
    rig.area.state().gpr[1] = VA;
    assert!(matches!(rig.run(store), Left::Miss { .. }));
    rig.insert(VA, 50, 0, USER_PAGE);
    assert_eq!(rig.resume(), Some(Left::Interpret));
}

#[test]
fn processes_keep_their_translations_apart() {
    let mut rig = Rig::new();
    let (user, kernel) = (load(&mut rig, USER), load(&mut rig, KERNEL));
    let (shared, own) = (0xffff_8880_0000_0000u64, 0xffff_fe00_0000_0000u64);
    rig.insert(shared, 1, 0, KERNEL_PAGE);
    let read = |rig: &mut Rig, block, va| {
        rig.area.state().gpr[1] = va;
        match rig.run(block) {
            Left::Interpret => Some(rig.area.registers().gpr[0] >> 16),
            Left::Miss { .. } => None,
            left => panic!("{left:?}"),
        }
    };
    for pcid in 1..=6u16 {
        rig.area.select(pcid);
        assert_eq!(read(&mut rig, user, VA), None, "another process's page");
        assert_eq!(read(&mut rig, kernel, own), None, "a kernel page that isn't global");
        rig.insert(VA, 100 + u64::from(pcid), pcid, USER_PAGE);
        rig.insert(own, 200 + u64::from(pcid), pcid, Kind { global: false, ..KERNEL_PAGE });
        for _ in 0..2 {
            assert_eq!(read(&mut rig, user, VA), Some(100 + u64::from(pcid)));
            assert_eq!(read(&mut rig, kernel, own), Some(200 + u64::from(pcid)));
            assert_eq!(read(&mut rig, kernel, shared), Some(1));
        }
    }
    let misses = rig.area.misses();
    for pcid in [3u16, 1, 6, 2, 3, 5, 4] {
        rig.area.select(pcid);
        assert_eq!(read(&mut rig, user, VA), Some(100 + u64::from(pcid)));
    }
    assert_eq!(rig.area.misses(), misses, "each view kept its first table");
    // More processes than views: the second table still has them all.
    for round in 0..3 {
        for pcid in 0..40u16 {
            rig.area.select(pcid);
            if round == 0 {
                rig.insert(VA + 0x5000, 300 + u64::from(pcid), pcid, USER_PAGE);
                rig.insert(VA + 0x6000 + (u64::from(pcid) << 12), 400 + u64::from(pcid), pcid, USER_PAGE);
            }
            assert_eq!(read(&mut rig, user, VA + 0x6000 + (u64::from(pcid) << 12)), Some(400 + u64::from(pcid)));
            if pcid > 0 {
                assert_eq!(read(&mut rig, user, VA + 0x5000 + (u64::from(pcid) << 12)), None, "its neighbor's");
            }
        }
    }
    // Eight that use one address, as forked processes do, all still have it.
    rig.area.flush(Flush::All);
    rig.insert(shared, 1, 0, KERNEL_PAGE);
    for pcid in 0..8 {
        rig.area.select(pcid);
        rig.insert(VA, 100 + u64::from(pcid), pcid, USER_PAGE);
        rig.insert(own + (u64::from(pcid) << 12), 200 + u64::from(pcid), pcid, Kind { global: false, ..KERNEL_PAGE });
    }
    for pcid in 0..8 {
        rig.area.select(pcid);
        assert_eq!(read(&mut rig, user, VA), Some(100 + u64::from(pcid)));
    }
    // Without a flush a PCID keeps its entries; with one it loses them, and only it.
    rig.area.select(3);
    rig.area.flush(Flush::Pcid(3));
    assert_eq!(read(&mut rig, user, VA), None);
    assert_eq!(read(&mut rig, kernel, own + (u64::from(3u16) << 12)), None);
    assert_eq!(read(&mut rig, kernel, shared), Some(1));
    rig.area.select(4);
    assert_eq!(read(&mut rig, user, VA), Some(104));
    assert_eq!(read(&mut rig, kernel, own + (u64::from(4u16) << 12)), Some(204));
    rig.area.flush(Flush::Pcid(5));
    rig.area.select(5);
    assert_eq!(read(&mut rig, user, VA), None, "flushed while another ran");
}

#[test]
fn invalidating_a_large_page_drops_all_its_pieces() {
    let mut rig = Rig::new();
    let load = load(&mut rig, KERNEL);
    let large = Kind { size: Size::Large, ..KERNEL_PAGE };
    let base = 0xffff_8880_0060_0000u64;
    let pieces = [0u64, 1, 2, 77, 300, 511];
    let read = |rig: &mut Rig, va| {
        rig.area.state().gpr[1] = va;
        rig.run(load) == Left::Interpret
    };
    for pcid in [0, 9] {
        for p in pieces {
            rig.insert(base + p * 4096, 0x600 + p, 0, large);
        }
        rig.insert(base + 0x20_0000, 0x800, 0, large);
        rig.insert(base - 0x1000, 0x5ff, 0, KERNEL_PAGE);
        for p in pieces {
            assert!(read(&mut rig, base + p * 4096), "piece {p}");
        }
        assert!(read(&mut rig, base + 0x20_0000) && read(&mut rig, base - 0x1000));
        // Any address in it, under any PCID: it is global.
        rig.area.flush(Flush::Page { va: base + 123 * 4096 + 5, pcid });
        for p in pieces {
            assert!(!read(&mut rig, base + p * 4096), "piece {p} stayed");
        }
        assert!(read(&mut rig, base + 0x20_0000) && read(&mut rig, base - 0x1000), "its neighbors stay");
        rig.area.flush(Flush::PageNotGlobal { va: base + 0x20_0000, pcid });
        assert!(read(&mut rig, base + 0x20_0000));
    }
}

/// Random entries and invalidations against a list that follows `emu_x86walk::tlb` to the letter: what hits must be
/// something the list still has.
#[test]
fn nothing_an_invalidation_drops_is_found_again() {
    let mut rig = Rig::new();
    let (user, kernel, both) = (load(&mut rig, USER), load(&mut rig, KERNEL), load(&mut rig, KERNEL_BOTH));
    let mut random = 0x1234_5678_9abc_def1u64;
    let mut next = |n: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random >> 11) % n
    };
    let mut live: Vec<(Entry, u64, u64)> = Vec::new();
    let mut pcid = 0u16;
    let (mut hits, mut misses, mut dropped) = (0, 0, 0);
    for _ in 0..60_000 {
        let supervisor = next(2) == 0;
        // Few pages, some that share a slot, in a 2 MiB area or two.
        let va = if supervisor { 0xffff_8880_0000_0000u64 } else { 0x5500_0000_0000 } + (next(2) << 21) + ((next(6) * 73 % 512) << 12);
        match next(12) {
            0..5 => {
                // Global pages of the user's too: a kernel may well mark one so.
                let size = if next(4) == 0 { Size::Large } else { Size::Small };
                let kind = Kind { user: !supervisor, writable: next(2) == 0, global: next(3) == 0, size };
                let frame = ((va >> 12) & 511) + 512 * next(7);
                let (entry, _) = kind.entry(va, frame, pcid);
                rig.insert(va, frame, pcid, kind);
                live.push((entry, va, frame));
            }
            5..11 => {
                rig.area.state().gpr[1] = va;
                let block = if next(2) == 0 {
                    both
                } else if supervisor {
                    kernel
                } else {
                    user
                };
                match rig.run(block) {
                    Left::Interpret => {
                        let frame = rig.area.registers().gpr[0] >> 16;
                        let found = live.iter().any(|(e, v, f)| *v == va && *f == frame && answers(*e, va, pcid));
                        assert!(found, "{va:#x} under PCID {pcid} reached frame {frame:#x}, which was dropped");
                        hits += 1;
                    }
                    Left::Miss { .. } => misses += 1,
                    left => panic!("{left:?}"),
                }
            }
            _ => {
                let other = next(12) as u16;
                let what = match next(24) {
                    0 => Flush::All,
                    1 => Flush::NotGlobal,
                    2..6 => Flush::Pcid(other),
                    6..11 => Flush::Page { va, pcid: other },
                    11..14 => Flush::PageNotGlobal { va, pcid: other },
                    _ => {
                        pcid = other;
                        rig.area.select(pcid);
                        Flush::Nothing
                    }
                };
                rig.area.flush(what);
                let before = live.len();
                live.retain(|(e, ..)| !drops(what, *e));
                dropped += before - live.len();
            }
        }
    }
    assert!(hits > 5_000 && misses > 5_000 && dropped > 5_000, "{hits} hits, {misses} misses, {dropped} dropped");
}

#[test]
fn a_page_that_was_unmapped_is_not_reached() {
    let mut rig = Rig::new();
    let load = load(&mut rig, USER);
    let other = Arc::new(emu_hvf::GuestRam::new(0, 1 << 20).expect("RAM"));
    put(&other, 0, 0xabcd);
    let all = emu_hvf::RamRange::new(other, 0, 1 << 20).expect("all of it");
    rig.memory.map(Arc::new(all), 0x1_0000_0000).expect("mapped");
    let (entry, _) = USER_PAGE.entry(VA, 0x10_0000, 0);
    let host = rig.memory.page(0x1_0000_0000).expect("mapped");
    rig.area.insert(VA, entry, host, true);
    rig.area.state().gpr[1] = VA;
    assert_eq!(rig.run(load), Left::Interpret);
    assert_eq!(rig.area.registers().gpr[0], 0xabcd);
    let _all = rig.memory.unmap(0x1_0000_0000, 1 << 20).expect("unmapped");
    assert!(matches!(rig.run(load), Left::Miss { .. }));
    // Nor when the page was looked up before and is entered after.
    rig.area.insert(VA, entry, host, true);
    assert!(matches!(rig.run(load), Left::Miss { .. }));
}

/// A block that jumps to the address in rcx, for `mode`.
fn jump_to_rcx(rig: &mut Rig, mode: CodeMode) -> Block {
    let mut code = code!("mov r11, rcx", "mov r10d, 0x77777777", "jmp qword ptr gs:[{S}]"; S = area::stub::INDIRECT).to_vec();
    put_word(&mut code, mode.0);
    rig.simple(mode, &code)
}

#[test]
fn the_jump_cache_knows_the_address_the_mode_and_the_page() {
    let mut rig = Rig::new();
    let jumps = [USER, KERNEL, KERNEL_BOTH].map(|m| (m, jump_to_rcx(&mut rig, m)));
    let target = |rig: &mut Rig, pc: u64, mode: CodeMode, n: u32| {
        let mut code = code!("mov eax, 0x77777777", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET).to_vec();
        put_word(&mut code, n);
        rig.block(key(pc, mode), &code, vec![point(0, 0, FlagsAt::Host)])
    };
    // In one page, with one first place in the cache (64 KiB and its hash apart), and at addresses an empty entry could match.
    let pcs = [0x40_2000u64, 0x40_2010, 0x41_2011, 0, 0x10, 0xffff_ffff_8100_0000];
    assert_eq!(area::jump_offset(pcs[0]), area::jump_offset(pcs[2]));
    let small = |mode: CodeMode| Kind { user: mode.cpl() == 3, ..KERNEL_PAGE };
    let go = |rig: &mut Rig, jump, pc: u64| {
        rig.area.state().gpr[1] = pc;
        match rig.run(jump) {
            Left::Interpret => Some(rig.area.registers().gpr[0]),
            Left::NoBlock { from: None } => {
                assert_eq!(rig.area.registers().rip, pc);
                None
            }
            left => panic!("{left:?}"),
        }
    };
    for (_, jump) in jumps {
        for pc in pcs {
            assert_eq!(go(&mut rig, jump, pc), None);
        }
    }
    let mut n = 0;
    for (mode, jump) in jumps {
        for pc in pcs {
            n += 1;
            let block = target(&mut rig, pc, mode, n);
            let (entry, _) = small(mode).entry(pc, (pc >> 12) & 0xfff, 0);
            rig.area.set_jump(&key(pc, mode), block);
            if n == 1 {
                assert_eq!(go(&mut rig, jump, pc), None, "its page has no number yet");
            }
            rig.area.set_page(&key(pc, mode), entry, PageId(n));
            rig.area.set_jump(&key(pc, mode), block);
            for flags in [0, rflags::ARITHMETIC, rflags::OF, rflags::CF | rflags::ZF] {
                rig.area.state().rflags = rflags::ONE | flags;
                assert_eq!(go(&mut rig, jump, pc), Some(n.into()));
                assert_eq!(rig.area.registers().rflags, rflags::ONE | flags, "the flags go with the jump");
            }
        }
    }
    // The last mode's are there, and another's aren't taken for them.
    let pc = pcs[1];
    assert_eq!(go(&mut rig, jumps[2].1, pc), Some(14));
    assert_eq!(go(&mut rig, jumps[1].1, pc), None);
    assert_eq!(go(&mut rig, jumps[0].1, pc), Some(2));
    // The page of the first got another number for the second. The third is in the same line as both.
    assert_eq!(go(&mut rig, jumps[2].1, pcs[0]), None);
    assert_eq!(go(&mut rig, jumps[2].1, pcs[2]), Some(15));

    // Another process has its own user part, and shares the kernel's.
    rig.area.select(7);
    assert_eq!(go(&mut rig, jumps[0].1, pc), None);
    assert_eq!(go(&mut rig, jumps[2].1, pc), Some(14));
    rig.area.select(0);
    assert_eq!(go(&mut rig, jumps[0].1, pc), Some(2));

    // An invalidation takes the page's jumps, both kinds of code's, and no other page's.
    rig.area.flush(Flush::Page { va: pc + 0x20, pcid: 0 });
    assert_eq!(go(&mut rig, jumps[0].1, pc), None);
    assert_eq!(go(&mut rig, jumps[2].1, pc), None);
    assert_eq!(go(&mut rig, jumps[2].1, pcs[2]), Some(15));
    assert_eq!(go(&mut rig, jumps[2].1, pcs[5]), Some(18));
    rig.area.remote().forget();
    assert_eq!(go(&mut rig, jumps[2].1, pcs[5]), None);
}

/// A guest whose jumps to an address go to blocks that say a number.
struct Numbers {
    rig: Rig,
    jump: Block,
}

impl Numbers {
    fn new() -> Numbers {
        let mut rig = Rig::new();
        let jump = jump_to_rcx(&mut rig, USER);
        let mut guest = Numbers { rig, jump };
        // The jump cache is for the code memory that ran last.
        assert_eq!(guest.go(0), None);
        guest
    }

    /// From now on a jump to `pc` is to say `n`.
    fn set(&mut self, pc: u64, n: u32) {
        let mut code = code!("mov eax, 0x77777777", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET).to_vec();
        put_word(&mut code, n);
        let block = self.rig.block(key(pc, USER), &code, vec![point(0, 0, FlagsAt::Host)]);
        let (entry, _) = Kind { user: true, ..KERNEL_PAGE }.entry(pc, (pc >> 12) & 0xfff, 0);
        self.rig.area.set_page(&key(pc, USER), entry, PageId((pc >> 12) as u32 + 1));
        self.rig.area.set_jump(&key(pc, USER), block);
    }

    /// What a jump to `pc` says, if the jump cache has it.
    fn go(&mut self, pc: u64) -> Option<u64> {
        self.rig.area.state().gpr[1] = pc;
        match self.rig.run(self.jump) {
            Left::Interpret => Some(self.rig.area.registers().gpr[0]),
            Left::NoBlock { from: None } => None,
            left => panic!("{left:?}"),
        }
    }
}

/// Of the addresses below, those of the second page have their entries in the line of the first's.
const LINE: [u64; 5] = [0x40_2000, 0x41_2010, 0x40_2001, 0x40_2030, 0x41_2011];

#[test]
fn a_line_of_the_jump_cache_has_any_four_addresses() {
    assert!(LINE.iter().all(|&pc| area::jump_offset(pc) / 64 == area::jump_offset(LINE[0]) / 64));
    // Those with the same first place too, in each order.
    let same = [0x40_2000u64, 0x40_2001, 0x40_2002, 0x40_2003];
    for turn in 0..4 {
        let mut guest = Numbers::new();
        for i in 0..4 {
            guest.set(same[(i + turn) % 4], i as u32);
        }
        for i in 0..4 {
            assert_eq!(guest.go(same[(i + turn) % 4]), Some(i as u64), "{turn}");
        }
    }
    // And in a line full of others, soon: each time round those that aren't there are put there again.
    for run in [same, [0x40_2000, 0x40_2010, 0x40_2020, 0x40_2030]] {
        let mut guest = Numbers::new();
        (0..4).for_each(|i| guest.set(0x40_2004 + 16 * i, 9));
        let mut missed = 0;
        for i in 0..400 {
            let pc = run[i % 4];
            if guest.go(pc).is_none() {
                guest.set(pc, 1);
                missed = i;
            }
        }
        assert!(missed < 200, "still missing at {missed}");
    }
}

#[test]
fn more_addresses_than_a_line_has_room_for_have_their_other_lines() {
    // What a bytecode interpreter's operations look like, in user and kernel addresses.
    for page in [0x40_2000u64, 0, 0xffff_8000_0040_2000] {
        let run: [u64; 8] = std::array::from_fn(|i| page + 7 * i as u64);
        // All of them at once, in empty lines.
        let mut guest = Numbers::new();
        run.iter().enumerate().for_each(|(i, &pc)| guest.set(pc, i as u32));
        for (i, &pc) in run.iter().enumerate() {
            assert_eq!(guest.go(pc), Some(i as u64), "{pc:#x}");
        }
        // None is left of a page that goes, though only these addresses say where its entries are.
        guest.rig.area.flush(Flush::Page { va: page, pcid: 0 });
        assert_eq!(run.map(|pc| guest.go(pc)), [None; 8]);
        // And soon, where every line of the page is full of others that nobody asks for.
        let mut guest = Numbers::new();
        (0..1024).for_each(|i| guest.set(page + 4 * i + 3, 9));
        let mut missed = 0;
        for i in 0..4000 {
            let pc = run[i % 8];
            if guest.go(pc).is_none() {
                guest.set(pc, 1);
                missed = i;
            }
        }
        assert!(missed < 2000, "still missing at {missed}");
        guest.rig.area.flush(Flush::Page { va: page, pcid: 0 });
        assert_eq!(run.map(|pc| guest.go(pc)), [None; 8]);
    }
}

/// Each address keeps its own block while others put it from one of its lines into the other and back.
#[test]
fn an_address_that_moves_keeps_its_block() {
    let page = 0x40_2000u64;
    let first = area::jump_offset(page);
    // Those of one line, and of four more some that have it for their other line, among others that crowd them out of their first one.
    let mut run: Vec<u64> = (0..8).map(|i| page + 7 * i).collect();
    for line in [1u64, 3, 5, 7] {
        let guests = [line, line - 1].map(|low| page + 64 * line + low);
        assert!(guests.iter().all(|&pc| (area::jump_offset(pc) ^ area::jump_other(pc)) / 64 == first / 64));
        run.extend(guests);
        run.extend((0..6).map(|i| page + 64 * line + 16 + 7 * i));
    }
    let mut guest = Numbers::new();
    let mut last = vec![None; run.len()];
    let mut chance = 1u32;
    for n in 1..4000 {
        // From the start now and then: once all have a place, none moves any more.
        if n % 100 == 0 {
            guest.rig.area.flush(Flush::Page { va: page, pcid: 0 });
        }
        chance = chance.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let i = (chance >> 16) as usize % run.len();
        guest.set(run[i], n);
        last[i] = Some(u64::from(n));
        for (&pc, &last) in run.iter().zip(&last) {
            let says = guest.go(pc);
            assert!(says.is_none() || says == last, "{pc:#x} says {says:?} and not {last:?}, after {n}");
        }
    }
}

/// An address in two places would keep the older entry after the newer one is gone.
#[test]
fn an_address_is_in_the_jump_cache_once() {
    let [first, second, ..] = LINE;
    // More than its two lines have room for, in other orders, as chance says which goes.
    let others: Vec<u64> = (first + 1..first + 64).collect();
    assert!(others.iter().all(|&pc| area::jump_offset(pc) / 64 == area::jump_offset(second) / 64));
    for turn in 0..16 {
        let mut guest = Numbers::new();
        guest.set(first, 1);
        guest.set(second, 2);
        // The first place in the line is empty again, and the second address stays where it is.
        guest.rig.area.flush(Flush::Page { va: first, pcid: 0 });
        guest.set(second, 3);
        assert_eq!(guest.go(second), Some(3));
        for i in 0..others.len() {
            guest.set(others[(i + 4 * turn) % others.len()], 10 + i as u32);
            assert!([None, Some(3)].contains(&guest.go(second)), "an older block of its address, in turn {turn} after {i}");
        }
    }
}

#[test]
fn an_address_goes_from_whichever_place_it_has() {
    let drops: [fn(&mut Area); 4] = [
        |area| area.flush(Flush::Page { va: 0x40_2000, pcid: 0 }),
        // Another page of RAM is there now, and has another number.
        |area| {
            let to = Key { frame: 0x5000, ..key(0x40_2000, USER) };
            let (entry, _) = Kind { user: true, ..KERNEL_PAGE }.entry(to.pc, 0x5000, 0);
            area.set_page(&to, entry, PageId(0x999));
        },
        |area| area.flush(Flush::All),
        // As after a block was retired or evicted.
        |area| area.remote().forget(),
    ];
    for (i, drop) in drops.into_iter().enumerate() {
        let mut guest = Numbers::new();
        let there = [0x40_2000u64, 0x40_2001, 0x40_2002, 0x40_2003];
        there.iter().for_each(|&pc| guest.set(pc, 7));
        drop(&mut guest.rig.area);
        assert_eq!(there.map(|pc| guest.go(pc)), [None; 4], "drop {i}");
    }
}

#[test]
fn a_known_block_is_run_in_its_mode_until_it_is_forgotten() {
    let mut rig = Rig::new();
    let pc = 0xffff_ffff_8100_0010u64;
    let block = rig.block(key(pc, KERNEL), code!("mov r11d, 0x1234", "jmp qword ptr gs:[{S}]"; S = area::stub::LEAVE), Vec::new());
    let s = rig.area.state();
    s.msr.efer = efer::LMA | efer::LME;
    s.cr0 = cr0::PE | cr0::PG;
    s.cr4 = cr4::SMAP;
    s.seg[seg::CS].attrs = 0xa09b;
    assert_eq!(s.code_mode(), KERNEL);
    s.rflags = rflags::ONE | rflags::ZF | rflags::OF;
    let go = |rig: &mut Rig| {
        rig.area.state().rip = pc;
        rig.area.run_known(&rig.code, &rig.memory, &*rig.blocks)
    };
    assert_eq!(go(&mut rig), None, "nothing is known");
    let learn = |rig: &mut Rig| {
        rig.area.set_page(&key(pc, KERNEL), KERNEL_PAGE.entry(pc, 7, 0).0, PageId(1));
        rig.area.set_jump(&key(pc, KERNEL), block);
    };
    learn(&mut rig);
    assert_eq!(go(&mut rig), Some(Left::Interpret));
    let s = rig.area.registers();
    assert_eq!((s.rip, s.rflags), (0x1234, rflags::ONE | rflags::ZF | rflags::OF));
    rig.area.state().rflags |= rflags::AC;
    assert_eq!(rig.area.registers().code_mode(), KERNEL_BOTH);
    assert_eq!(go(&mut rig), None, "it is another mode's");
    rig.area.state().rflags &= !rflags::AC;
    assert_eq!(go(&mut rig), Some(Left::Interpret));
    rig.area.remote().request(1);
    assert_eq!(go(&mut rig), None, "somebody wants the vCPU");
    assert_eq!(rig.area.take_requests(), 1);
    // An order that comes before it goes in counts.
    rig.area.remote().forget();
    assert_eq!(go(&mut rig), None);
    learn(&mut rig);
    rig.area.flush(Flush::Page { va: pc, pcid: 0 });
    assert_eq!(go(&mut rig), None);
}

#[test]
fn invalidating_a_large_page_drops_the_jumps_into_it() {
    let mut rig = Rig::new();
    let jump = jump_to_rcx(&mut rig, KERNEL);
    let end = rig.simple(KERNEL, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    let text = 0xffff_ffff_8100_0000u64;
    let pcs = [text + 0x10, text + 0x5020, text + 0x1f_f030];
    // Entries are for the code memory it runs from.
    rig.area.state().gpr[1] = text;
    assert_eq!(rig.run(jump), Left::NoBlock { from: None });
    for (i, pc) in pcs.into_iter().enumerate() {
        let (entry, _) = Kind { size: Size::Large, ..KERNEL_PAGE }.entry(pc, 0x200 + ((pc >> 12) & 511), 0);
        rig.area.set_page(&key(pc, KERNEL), entry, PageId(i as u32 + 1));
        rig.area.set_jump(&key(pc, KERNEL), end);
    }
    let goes = |rig: &mut Rig, pc| {
        rig.area.state().gpr[1] = pc;
        rig.run(jump) == Left::Interpret
    };
    for pc in pcs {
        assert!(goes(&mut rig, pc));
    }
    rig.area.flush(Flush::Page { va: text + 0x20_0000, pcid: 0 });
    for pc in pcs {
        assert!(goes(&mut rig, pc), "its neighbor went");
    }
    rig.area.flush(Flush::Page { va: text + 0x7000, pcid: 0 });
    for pc in pcs {
        assert!(!goes(&mut rig, pc), "{pc:#x}");
    }
}

/// `link`s `from`'s displacement at `at` to `to`.
fn link(rig: &Rig, from: Block, at: u32, to: u32) {
    rig.code.patch(Patch { of: from.of, at: from.entry + at, to });
}

#[test]
fn calls_and_returns_use_the_hosts_and_survive_a_full_stack() {
    let mut rig = Rig::new();
    // Calls itself until rcx is 0, then asks for the interpreter. Behind the call: counts the return in rbx, and
    // returns itself.
    let mut code = code!(
        "jrcxz 981f", "lea rcx, [rcx - 1]",
        ".p2align 2, 0x90", ".byte 0x0f, 0x1f, 0x00", mark!(1), "call 982f",
        "lea rbx, [rbx + 1]", "mov r10d, 0x77777777", "ret",
        "981:", "call qword ptr gs:[{INTERPRET}]",
        "982:", "mov r11d, 0x4000", "mov r10d, 0", "call qword ptr gs:[{EXIT}]";
        INTERPRET = area::stub::INTERPRET, EXIT = area::stub::EXIT)
    .to_vec();
    put_word(&mut code, USER.0);
    let at = displacement_after(&code, 1);
    assert_eq!(at % 4, 0);
    let block = rig.simple(USER, &code);
    let ret = {
        let mut code = code!("mov r11d, 0x5000", "mov r10d, 0x77777777", "ret").to_vec();
        put_word(&mut code, USER.0);
        rig.simple(USER, &code)
    };
    // Unlinked: the exit says which one it is, and the return address stays for the callee.
    rig.area.state().gpr[1] = 5;
    assert_eq!(rig.run(block), Left::NoBlock { from: Some((block.id, 0)) });
    assert_eq!((rig.area.registers().rip, rig.area.returns_left()), (0x4000, 1));
    link(&rig, block, at, block.entry);
    assert_eq!(rig.run(block), Left::Interpret);
    assert_eq!(rig.area.returns_left(), 5);
    // Each return finds its call. The one too many goes to the stub, which looks for a block.
    rig.area.state().gpr[3] = 0;
    for _ in 0..2 {
        assert_eq!(rig.run(ret), Left::NoBlock { from: None });
        assert_eq!((rig.area.registers().rip, rig.area.returns_left()), (0x5000, 0));
        assert_eq!(rig.area.registers().gpr[3], 5, "none is left the second time");
    }
    // 64 KiB hold 8,190 of them.
    for depth in [8_000u64, 8_190, 8_191, 30_000] {
        rig.area.reset_returns();
        let s = rig.area.state();
        (s.gpr[1], s.gpr[3]) = (depth, 0);
        // Starting over leaves through a stub: everything else is as it was.
        for n in [0, 2, 5, 6, 7, 8, 9, 12, 14, 15] {
            s.gpr[n] = depth << 32 | n as u64;
        }
        assert_eq!(rig.run(block), Left::Interpret);
        for n in [0, 2, 5, 6, 7, 8, 9, 12, 14, 15] {
            assert_eq!(rig.area.registers().gpr[n], depth << 32 | n as u64, "register {n}");
        }
        let left = rig.area.returns_left() as u64;
        // The stub's own call may be the one that starts the stack over.
        assert!(left <= 8_191 && (depth > 8_180 || left == depth), "{left} of {depth}");
        assert_eq!(rig.run(ret), Left::NoBlock { from: None });
        assert_eq!(rig.area.registers().gpr[3], left);
        assert_eq!(rig.area.registers().rip, 0x5000);
    }
    rig.area.state().gpr[1] = 9;
    assert_eq!(rig.run(block), Left::Interpret);
    rig.area.remote().forget();
    rig.area.state().gpr[3] = 0;
    assert_eq!(rig.run(ret), Left::NoBlock { from: None });
    assert_eq!(rig.area.registers().gpr[3], 0, "forgotten");
}

/// Blocks linked and unlinked by one thread while another runs them.
fn relink(code: CodeMemory) {
    let mut rig = Rig::with(code);
    let counters: &'static [AtomicU64; 2] = Box::leak(Box::new([AtomicU64::new(0), AtomicU64::new(0)]));
    let hub = code!(
        "980:", "cmp dword ptr gs:[{R}], 0", "jne 981f",
        ".p2align 2, 0x90", ".byte 0x0f, 0x1f, 0x00", mark!(1), ".byte 0xe9", ".long 982f - 970f", "970:",
        "981:", "call qword ptr gs:[{POLL}]", "jmp 980b",
        "982:", "mov r11d, 0x4000", "mov r10d, 0", "call qword ptr gs:[{EXIT}]";
        R = area::REQUEST, POLL = area::stub::POLL, EXIT = area::stub::EXIT);
    let at = displacement_after(hub, 1);
    let landing = at + 4 + u32::from_le_bytes(hub[at as usize..at as usize + 4].try_into().expect("4 bytes"));
    let hub = rig.simple(USER, hub);
    let spokes = [0, 1].map(|i| {
        let mut code = code!(
            "movabs r10, 0x8877665544332211",
            "lock inc qword ptr [r10]",
            ".p2align 2, 0x90",
            ".byte 0x0f, 0x1f, 0x00",
            mark!(1),
            ".byte 0xe9",
            ".long 0",
            "ud2"
        )
        .to_vec();
        put_long(&mut code, counters[i].as_ptr() as u64);
        let back = displacement_after(&code, 1);
        let spoke = rig.simple(USER, &code);
        link(&rig, spoke, back, hub.entry);
        spoke
    });
    let (code, remote) = (rig.code.clone(), rig.area.remote());
    let stop = Arc::new(AtomicBool::new(false));
    let linker = std::thread::spawn({
        let stop = stop.clone();
        move || {
            let at = hub.entry + at;
            let mut moved = 0;
            for round in 0..3_000usize {
                let (to, other) = (round % 2, 1 - round % 2);
                code.patch(Patch { of: hub.of, at, to: spokes[to].entry });
                code.serialize();
                // The other may have been under way when its link went, once.
                let before = counters[other].load(Ordering::SeqCst);
                let this = counters[to].load(Ordering::SeqCst);
                let since = Instant::now();
                while counters[to].load(Ordering::SeqCst) == this && since.elapsed() < Duration::from_millis(200) {
                    std::hint::spin_loop();
                }
                moved += usize::from(counters[to].load(Ordering::SeqCst) != this);
                assert!(counters[other].load(Ordering::SeqCst) - before <= 1, "ran on through a link that is gone");
                if round % 3 == 0 {
                    // Unlinked: the vCPU comes out and is sent in again.
                    code.patch(Patch { of: hub.of, at, to: hub.entry + landing });
                    code.serialize();
                    let all = || counters.iter().map(|c| c.load(Ordering::SeqCst)).sum::<u64>();
                    let before = all();
                    std::thread::yield_now();
                    assert!(all() - before <= 1, "ran on without a link");
                }
            }
            stop.store(true, Ordering::SeqCst);
            remote.request(1);
            moved
        }
    });
    let mut unlinked = 0u64;
    while !stop.load(Ordering::SeqCst) {
        match rig.run(hub) {
            Left::NoBlock { from: Some((BlockId(0), 0)) } => unlinked += 1,
            Left::Request => break,
            left => panic!("{left:?}"),
        }
    }
    let moved = linker.join().expect("the linker");
    assert!(moved > 2_900 && unlinked > 0, "{moved} rounds reached the new link, {unlinked} exits unlinked");
}

/// How often the CPU serialized on the way in, for a block or an order and for links. The third count is the host's doing: it moves the
/// thread, or can't say where it is.
fn serialized(rig: &Rig) -> (u64, u64) {
    let s = rig.area.serialized();
    (s.wanted, s.all)
}

/// The design's section 4.1: a vCPU's CPU may have old bytes of a block that was stored after it last serialized, and of links that were
/// taken away or made since. It does so again for each of those, and for nothing else.
#[test]
fn a_vcpu_serializes_for_a_new_block_an_order_to_forget_and_links() {
    for code in [CodeMemory::new(1 << 20), CodeMemory::new_without_membarrier(1 << 20)] {
        let mut rig = Rig::with(code.expect("code memory"));
        let s = rig.area.state();
        s.msr.efer = efer::LMA | efer::LME;
        (s.cr0, s.cr4) = (cr0::PE | cr0::PG, cr4::SMAP);
        s.seg[seg::CS].attrs = 0xa09b;
        assert_eq!(s.code_mode(), KERNEL);
        let pc = |n: u64| PC + n * 16;
        let block = |rig: &mut Rig, n: u64| {
            let code = code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET);
            rig.block(key(pc(n), KERNEL), code, vec![point(0, 0, FlagsAt::Host)])
        };
        // What a run adds to the counts.
        let run = |rig: &mut Rig, at| {
            let before = serialized(rig);
            assert_eq!(rig.run(at), Left::Interpret);
            let now = serialized(rig);
            (now.0 - before.0, now.1 - before.1)
        };
        const NOT: (u64, u64) = (0, 0);
        const WANTED: (u64, u64) = (1, 0);
        const ALL: (u64, u64) = (0, 1);

        let a = block(&mut rig, 0);
        assert_eq!([run(&mut rig, a), run(&mut rig, a)], [WANTED, NOT], "the first block, and again");
        // The very next one: it isn't from before the last time.
        let b = block(&mut rig, 1);
        assert_eq!(run(&mut rig, a), NOT, "it hasn't found the new one");
        assert_eq!([run(&mut rig, b), run(&mut rig, b), run(&mut rig, a)], [WANTED, NOT, NOT]);
        // Once is enough for all that were stored by then.
        let [c, d] = [2, 3].map(|n| block(&mut rig, n));
        assert_eq!([run(&mut rig, c), run(&mut rig, d)], [WANTED, NOT]);

        let remote = rig.area.remote();
        remote.forget();
        assert_eq!([run(&mut rig, a), run(&mut rig, a)], [WANTED, NOT], "links were taken away");
        remote.clear_write_tags(0);
        assert_eq!(run(&mut rig, a), NOT, "an order that isn't about code");

        rig.code.serialize();
        assert_eq!([run(&mut rig, a), run(&mut rig, a)], [ALL, NOT], "links were made while it was outside");
        remote.forget();
        rig.code.serialize();
        assert_eq!([run(&mut rig, a), run(&mut rig, a)], [WANTED, NOT], "once for both");

        // A block in the jump cache can be reached from any other, without a look at its number.
        let known = |rig: &mut Rig, n: u64, block| {
            rig.area.set_page(&key(pc(n), KERNEL), KERNEL_PAGE.entry(pc(n), 7, 0).0, PageId(1));
            rig.area.set_jump(&key(pc(n), KERNEL), block);
        };
        let e = block(&mut rig, 4);
        known(&mut rig, 4, e);
        assert_eq!([run(&mut rig, a), run(&mut rig, e)], [WANTED, NOT]);
        let f = block(&mut rig, 5);
        known(&mut rig, 5, f);
        let before = serialized(&rig);
        for _ in 0..2 {
            rig.area.state().rip = pc(5);
            assert_eq!(rig.area.run_known(&rig.code, &rig.memory, &*rig.blocks), Some(Left::Interpret));
        }
        assert_eq!(serialized(&rig), (before.0 + 1, before.1));

        // Another code memory, whose blocks have the same numbers.
        let other = CodeMemory::new(1 << 20).expect("code memory");
        let a = Rig::in_other(&other, a);
        other.write_block(NewCode { of: a.of, id: a.id, at: a.entry, code: &rig.code_at(a.entry) });
        rig.code = Arc::new(other);
        assert_eq!([run(&mut rig, a), run(&mut rig, a)], [WANTED, NOT], "nothing is known of this one");
    }
}

#[test]
fn links_change_under_a_running_vcpu() {
    relink(CodeMemory::new(1 << 20).expect("code memory"));
}

#[test]
fn links_change_under_a_running_vcpu_without_membarrier() {
    relink(CodeMemory::new_without_membarrier(1 << 20).expect("code memory"));
}

#[test]
fn a_wait_ends_at_its_deadline_or_a_request() {
    let mut area = Area::new(&Model::ANDROID).expect("an area");
    let start = Instant::now();
    area.wait(Some(start + Duration::from_millis(30)));
    assert!(start.elapsed() >= Duration::from_millis(30));
    area.wait(Some(start));
    let remote = area.remote();
    // The runtime's own business isn't a reason to wake.
    remote.forget();
    remote.clear_write_tags(0);
    let start = Instant::now();
    area.wait(Some(start + Duration::from_millis(10)));
    assert!(start.elapsed() >= Duration::from_millis(10));
    assert_eq!(area.take_requests(), 0);
    remote.request(2);
    area.wait(None);
    assert_eq!(area.take_requests(), 2);
}

#[test]
fn no_wake_is_lost() {
    let mut area = Area::new(&Model::ANDROID).expect("an area");
    let remote = area.remote();
    let turn = Arc::new(AtomicU64::new(0));
    let rounds = 20_000u64;
    let asker = std::thread::spawn({
        let turn = turn.clone();
        move || {
            for i in 0..rounds {
                while turn.load(Ordering::Acquire) != i {
                    std::hint::spin_loop();
                }
                // Now, a little later, or once it sleeps.
                for _ in 0..(i * 37 % 400) {
                    std::hint::spin_loop();
                }
                remote.request(1);
            }
        }
    });
    for i in 1..=rounds {
        let since = Instant::now();
        area.wait(Some(since + Duration::from_secs(20)));
        assert_eq!(area.take_requests(), 1, "round {i}, after {:?}", since.elapsed());
        turn.store(i, Ordering::Release);
    }
    asker.join().expect("the asker");
}

#[test]
fn two_vcpus_on_one_thread_and_one_on_two() {
    two_vcpus(Rig::new(), Rig::new());
    two_vcpus(Rig::without_xrstor(), Rig::without_xrstor());
    two_vcpus(Rig::new(), Rig::without_xrstor());
}

fn two_vcpus(mut a: Rig, mut b: Rig) {
    // ST0 += 1.
    let step = |rig: &mut Rig| {
        rig.simple(USER, code!("call qword ptr gs:[{X87}]", "fld1", "faddp st(1), st", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET, X87 = area::stub::X87))
    };
    let blocks = [step(&mut a), step(&mut b)];
    // One register in use, with 0 in one and 2^32 in the other, so that each sum is exact and shows where it began.
    let start = |rig: &mut Rig, high: u16| {
        let fpu = &mut rig.area.state().fpu.0;
        fpu[..5].copy_from_slice(&[0x7f, 3, 0, 0x38, 0x80]);
        fpu[32..42].fill(0);
        if high != 0 {
            fpu[39] = 0x80;
            fpu[40..42].copy_from_slice(&high.to_le_bytes());
        }
    };
    let top = |rig: &Rig| -> f64 {
        let st = &rig.area.registers().fpu.0[32..42];
        let mantissa = u64::from_le_bytes(st[..8].try_into().expect("8 bytes"));
        mantissa as f64 * 2f64.powi(i32::from(u16::from_le_bytes([st[8], st[9]])) - 16383 - 63)
    };
    start(&mut a, 0);
    start(&mut b, 16383 + 32);
    for i in 1..=5 {
        assert_eq!(a.run(blocks[0]), Left::Interpret);
        assert_eq!(b.run(blocks[1]), Left::Interpret);
        assert_eq!((top(&a), top(&b)), (f64::from(i), 4_294_967_296.0 + f64::from(i)));
    }
    let mut a = std::thread::spawn(move || {
        assert_eq!(a.run(blocks[0]), Left::Interpret);
        a
    })
    .join()
    .expect("another thread");
    assert_eq!(a.run(blocks[0]), Left::Interpret);
    assert_eq!(top(&a), 7.0);
}

/// This thread's x87 control word, status word and tags.
fn x87() -> (u16, u16, u16) {
    let mut env = [0u16; 14];
    // SAFETY: stores 28 bytes in a local, and loads them again since storing masks the exceptions.
    unsafe { std::arch::asm!("fnstenv [{0}]", "fldenv [{0}]", in(reg) &mut env) };
    (env[0], env[2], env[4])
}

#[test]
fn the_x87_registers_are_the_hosts_between_runs() {
    for rig in [Rig::new(), Rig::without_xrstor()] {
        x87_between_runs(rig);
    }
}

fn x87_between_runs(mut rig: Rig) {
    let interpret = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    // 1 / 0, noticed by the next x87 instruction that waits.
    let divide = rig.simple(USER, code!("call qword ptr gs:[{X87}]", "fld1", "fldz", "fdivp st(1), st", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET, X87 = area::stub::X87));
    let wait = rig.simple(
        USER,
        code!("call qword ptr gs:[{X87}]", "fwait", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET, X87 = area::stub::X87),
    );
    // Zero-divide unmasked, and rounded to 53 bits.
    rig.area.state().fpu.0[..5].copy_from_slice(&[0x7b, 2, 0, 0, 0]);
    let mine = x87();
    assert_eq!((mine.0, mine.2), (0x37f, 0xffff));
    let sound = |what: &str| {
        assert_eq!((x87().0, x87().2), (mine.0, mine.2), "{what}: the control word, and nothing in use");
        let mut third = [0u8; 10];
        // What a C library's `long double` does. A pending exception would end the program here.
        // SAFETY: uses two registers of the empty stack and leaves it empty.
        unsafe {
            std::arch::asm!("fld1", "fld1", "fadd st, st(0)", "fld1", "faddp st(1), st", "fdivp st(1), st", "fstp tbyte ptr [{}]", in(reg) &mut third,
                out("st(0)") _, out("st(1)") _, out("st(2)") _, out("st(3)") _, out("st(4)") _, out("st(5)") _, out("st(6)") _, out("st(7)") _);
        }
        assert_eq!(third, [0xab, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfd, 0x3f], "{what}: 1/3 to 64 bits");
    };
    assert_eq!(rig.run(divide), Left::Interpret);
    sound("an exception pending");
    let pending = rig.area.registers().fpu.clone();
    assert_eq!((pending.0[0], pending.0[2] & 0x84), (0x7b, 0x84), "the guest's says ES and ZE");
    assert_eq!(rig.run(wait), Left::Exception(Exception::x87()), "and it comes when the guest waits");
    sound("an exception taken");
    assert_eq!(rig.area.registers().fpu.0[..5], pending.0[..5]);
    assert_eq!(rig.area.registers().fpu.0[32..160], pending.0[32..160]);

    // A guest that never used them finds none of what the host did with them.
    rig.area.state().fpu.0[..32]
        .copy_from_slice(&[0x7f, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x80, 0x1f, 0, 0, 0, 0, 0, 0]);
    rig.area.state().fpu.0[32..160].fill(0);
    let expect = rig.area.registers().fpu.clone();
    for _ in 0..3 {
        sound("before a run");
        assert_eq!(rig.run(interpret), Left::Interpret);
        assert_eq!(rig.area.registers().fpu.0, expect.0);
        let push = rig.simple(USER, code!("call qword ptr gs:[{X87}]", "fldz", "fstp st(0)", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET, X87 = area::stub::X87));
        sound("before a run that uses them");
        assert_eq!(rig.run(push), Left::Interpret);
        assert_eq!(rig.area.registers().fpu.0[32..160], expect.0[32..160]);
        rig.area.state().fpu = expect.clone();
    }
    // One that gets there by itself.
    let init = rig.simple(
        USER,
        code!("call qword ptr gs:[{X87}]", "fninit", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET, X87 = area::stub::X87),
    );
    rig.area.state().fpu.0[..5].copy_from_slice(&[0x7f, 2, 0, 0, 0]);
    assert_eq!(rig.run(init), Left::Interpret);
    assert_eq!(rig.area.registers().fpu.0[..5], [0x7f, 3, 0, 0, 0]);

    // The host's own precision is kept, as a callee has to.
    let double = 0x27fu16;
    // SAFETY: a control word with every exception masked.
    unsafe { std::arch::asm!("fldcw [{}]", in(reg) &double) };
    for block in [interpret, divide] {
        assert_eq!(rig.run(block), Left::Interpret);
        assert_eq!(x87().0, double);
    }
    // SAFETY: the one it was.
    unsafe { std::arch::asm!("fldcw [{}]", in(reg) &mine.0) };
}

/// A block asks for its x87 registers once, so they have to be there again after a miss in the middle of it.
#[test]
fn a_block_finds_its_x87_registers_again_after_a_miss() {
    let mut rig = Rig::new();
    // fld1; mov rax, [rcx]; fadd st, st(0)
    let mut code = code!("call qword ptr gs:[{X87}]", "fld1", check!("TABLE", "0", "4088", "WORD", "mov rax, [r10 + r11]"), mark!(1),
        "fadd st, st(0)", "call qword ptr gs:[{INTERPRET}]"; X87 = area::stub::X87, TABLE = area::USER_TLB, WORD = 0x7777_7777,
        MISS = area::stub::MISS, INTERPRET = area::stub::INTERPRET)
    .to_vec();
    put_word(&mut code, area::access(USER, 8, false, false));
    let end = at_mark(&code, 1);
    let block = rig.block(key(PC, USER), &code, vec![point(0, 0, FlagsAt::Saved), point(end, 5, FlagsAt::Host)]);
    fill(&mut rig.area, 0);
    let s = rig.area.state();
    s.gpr[1] = VA;
    s.fpu.0[..5].copy_from_slice(&[0x7f, 3, 0, 0, 0]);
    let xmm = s.fpu.0[160..416].to_vec();
    let st0 = |rig: &Rig| <[u8; 10]>::try_from(&rig.area.registers().fpu.0[32..42]).expect("10 bytes");
    let mine = x87();
    assert!(matches!(rig.run(block), Left::Miss { .. }));
    assert_eq!(st0(&rig), [0, 0, 0, 0, 0, 0, 0, 0x80, 0xff, 0x3f], "1.0, while Rust looks for the page");
    assert_eq!((x87().0, x87().2), (mine.0, mine.2));
    assert!(matches!(rig.resume(), Some(Left::Miss { .. })));
    rig.insert(VA, 77, 0, USER_PAGE);
    assert_eq!(rig.resume(), Some(Left::Interpret));
    assert_eq!(st0(&rig), [0, 0, 0, 0, 0, 0, 0, 0x80, 0, 0x40], "2.0");
    assert_eq!(rig.area.registers().fpu.0[160..416], xmm[..]);
    assert_eq!(rig.area.registers().fpu.0[4], 0x80, "one register in use");
    assert_eq!((x87().0, x87().2), (mine.0, mine.2));

    // The same when the miss is filled on the spot.
    let s = rig.area.state();
    s.gpr[1] = VA + 0x1000;
    s.fpu.0[..5].copy_from_slice(&[0x7f, 3, 0, 0, 0]);
    let with = Some((78, rig.memory.page(78 << 12).expect("RAM")));
    let blocks = Filling { rig: &rig.blocks, with, answer: true, asked: Mutex::default() };
    assert_eq!(rig.area.run(&rig.code, &rig.memory, &blocks, block), Left::Interpret);
    assert_eq!(blocks.asked.into_inner().expect("no panic").len(), 1);
    assert_eq!(st0(&rig), [0, 0, 0, 0, 0, 0, 0, 0x80, 0, 0x40], "2.0");
    assert_eq!((rig.area.registers().fpu.0[4], &rig.area.registers().fpu.0[160..416]), (0x80, &xmm[..]));
    assert_eq!((x87().0, x87().2), (mine.0, mine.2));
}

#[test]
fn a_write_to_the_first_page_is_not_taken_for_a_read_only_page() {
    let mut rig = Rig::new();
    let (load, store) = (load(&mut rig, USER), store(&mut rig, USER));
    let write = Left::Miss { va: 8, access: Access { kind: Operation::Write, by: By::User } };
    // In the first page's set of the second table.
    let text = Kind { writable: false, global: true, ..USER_PAGE };
    for (pcid, take) in [(0, false), (1, false), (2, true)] {
        rig.area.select(pcid);
        // One that was read-only from the start, and one that became so.
        rig.insert(0x7f00_0000_0000, 20, pcid, Kind { writable: take, ..text });
        if take {
            rig.area.remote().clear_write_tags(20 << 12);
        }
        rig.area.state().gpr[1] = 8;
        rig.area.state().gpr[0] = 0x5555;
        assert_eq!(rig.run(store), write);
        assert!(matches!(rig.run(load), Left::Miss { .. }), "nor is it readable now");
        assert_eq!(rig.ram.read_u64((20 << 12) + 8), Ok(first_word(20) + 1));
    }
    // And doesn't hide the first page's own entry.
    rig.insert(0, 21, 2, USER_PAGE);
    rig.area.state().gpr[0] = 0x5555;
    assert_eq!(rig.run(store), Left::Interpret);
    assert_eq!(rig.ram.read_u64((21 << 12) + 8), Ok(0x5555));
}

#[test]
fn nothing_leads_from_one_code_memory_into_another() {
    let mut rig = Rig::new();
    let jump = jump_to_rcx(&mut rig, USER);
    let load = load(&mut rig, USER);
    let mut code = code!("mov eax, 0x77777777", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET).to_vec();
    put_word(&mut code, 1);
    let target = rig.block(key(0x5000, USER), &code, vec![point(0, 0, FlagsAt::Host)]);
    let mut ret = code!("mov r11d, 0x5000", "mov r10d, 0x77777777", "ret").to_vec();
    put_word(&mut ret, USER.0);
    let ret = rig.simple(USER, &ret);
    let call = rig.simple(USER, code!("call 984f", "ud2", "984:", "call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));

    // The same blocks at the same places, but for the target, which says 2, and what is behind the call.
    let other = CodeMemory::new(1 << 20).expect("code memory");
    for at in (0..rig.code_len()).step_by(16) {
        other.write_block(NewCode { of: other.id(), id: BlockId(0), at, code: &rig.code_at(at) });
    }
    code[1..5].copy_from_slice(&2u32.to_le_bytes());
    other.write_block(NewCode { of: other.id(), id: target.id, at: target.entry, code: &code });

    let (entry, _) = USER_PAGE.entry(0x5000, 5, 0);
    let fill = |rig: &mut Rig, target| {
        rig.area.set_page(&key(0x5000, USER), entry, PageId(1));
        rig.area.set_jump(&key(0x5000, USER), target);
    };
    rig.area.state().gpr[1] = 0x5000;
    fill(&mut rig, target);
    assert_eq!(rig.run(jump), Left::NoBlock { from: None }, "of no code memory yet");
    fill(&mut rig, target);
    assert_eq!(rig.run(jump), Left::Interpret);
    assert_eq!(rig.area.registers().gpr[0], 1);
    // Jump caches.
    rig.area.registers_mut().gpr[0] = 0;
    assert_eq!(rig.area.run(&other, &rig.memory, &*rig.blocks, Rig::in_other(&other, jump)), Left::NoBlock { from: None });
    // Return addresses.
    assert_eq!(rig.run(call), Left::Interpret);
    assert_eq!(rig.area.returns_left(), 1);
    assert_eq!(rig.area.run(&other, &rig.memory, &*rig.blocks, Rig::in_other(&other, ret)), Left::NoBlock { from: None });
    // Where a miss was.
    rig.area.state().gpr[1] = VA;
    assert!(matches!(rig.run(load), Left::Miss { .. }));
    assert_eq!(rig.area.resume(&other, &rig.memory, &*rig.blocks), None);

    // A new one where a dropped one was, as far as an address can tell, with the same code.
    let all = rig.code_at_len(0, rig.code_len() as usize);
    for n in 0..20 {
        let code = CodeMemory::new(1 << 20).expect("code memory");
        code.write_block(NewCode { of: code.id(), id: BlockId(0), at: 0, code: &all });
        let [jump, load, target] = [jump, load, target].map(|b| Rig::in_other(&code, b));
        assert_eq!(rig.area.resume(&code, &rig.memory, &*rig.blocks), None, "round {n}");
        rig.area.state().gpr[1] = 0x5000;
        assert_eq!(rig.area.run(&code, &rig.memory, &*rig.blocks, jump), Left::NoBlock { from: None }, "round {n}");
        fill(&mut rig, target);
        rig.area.state().gpr[1] = VA;
        assert!(matches!(rig.area.run(&code, &rig.memory, &*rig.blocks, load), Left::Miss { .. }));
    }
}

#[test]
#[should_panic(expected = "outside the cache")]
fn a_jump_out_of_the_code_memory_is_refused() {
    let mut rig = Rig::new();
    let jump = jump_to_rcx(&mut rig, USER);
    let _ = rig.run(jump);
    let (entry, _) = USER_PAGE.entry(0x5000, 5, 0);
    rig.area.set_page(&key(0x5000, USER), entry, PageId(1));
    rig.area.set_jump(&key(0x5000, USER), Block { of: jump.of, id: BlockId(9), entry: 1 << 20 });
}

/// An offset says nothing in another code memory, so a value names its own.
#[test]
fn what_another_cache_made_is_refused() {
    let refused = |what: &str, does: &mut dyn FnMut()| {
        let why = std::panic::catch_unwind(std::panic::AssertUnwindSafe(does)).expect_err(what);
        let why = why.downcast_ref::<&str>().expect("a message");
        assert!(why.ends_with("of another cache"), "{what}: {why}");
    };
    let mut rig = Rig::new();
    let block = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    let theirs = Rig::in_other(&CodeMemory::new(1 << 20).expect("code memory"), block);
    refused("before the first run", &mut || assert_eq!(rig.run(theirs), Left::Interpret));
    assert_eq!(rig.run(block), Left::Interpret);
    refused("a block to run", &mut || assert_eq!(rig.run(theirs), Left::Interpret));
    refused("a block to jump to", &mut || rig.area.set_jump(&key(PC, USER), theirs));
    refused("a patch", &mut || rig.code.patch(Patch { of: theirs.of, at: 4, to: 0 }));
    refused("code", &mut || rig.code.write_block(NewCode { of: theirs.of, id: BlockId(1), at: 64, code: &[0xcc; 16] }));
    assert_eq!(rig.run(block), Left::Interpret, "nothing changed");
}

#[test]
fn a_cache_has_one_code_memory() {
    let cache = Cache::new(1 << 20, 8, 1).expect("room");
    let code = CodeMemory::for_cache(&cache).expect("code memory");
    assert_eq!(code.id(), cache.id());
    assert!(matches!(CodeMemory::for_cache(&cache), Err(Error::Unavailable(_))));
}

/// Without `membarrier`, `serialize` waits for the vCPUs that run its code, and for no other's.
#[test]
fn a_vcpu_that_went_to_another_code_memory_holds_nobody_up() {
    let mut rig = Rig::with(CodeMemory::new_without_membarrier(1 << 20).expect("code memory"));
    let spin = spin(&mut rig);
    let first = rig.code.clone();
    // More rounds than the second will see, so that its count alone would never do.
    for _ in 0..5 {
        first.serialize();
    }
    let remote = rig.area.remote();
    remote.request(1);
    assert_eq!(rig.run(spin), Left::Request);
    rig.area.take_requests();
    let second = CodeMemory::new_without_membarrier(1 << 20).expect("code memory");
    let there = Block { of: second.id(), entry: 0, ..spin };
    second.write_block(NewCode { of: there.of, id: there.id, at: 0, code: &rig.code_at_len(spin.entry, 64) });
    let done = Arc::new(AtomicBool::new(false));
    let other = std::thread::spawn({
        let done = done.clone();
        move || {
            std::thread::sleep(Duration::from_millis(20));
            let since = Instant::now();
            for _ in 0..1000 {
                first.serialize();
            }
            let took = since.elapsed();
            done.store(true, Ordering::SeqCst);
            remote.request(1);
            took
        }
    });
    assert_eq!(rig.area.run(&second, &rig.memory, &*rig.blocks, there), Left::Request);
    assert!(done.load(Ordering::SeqCst), "nobody asked it to come out for good");
    assert!(other.join().expect("the other") < Duration::from_secs(5));
}

#[test]
fn a_changed_gs_base_is_put_right() {
    // SAFETY: reads the auxiliary vector.
    if unsafe { libc::getauxval(libc::AT_HWCAP2) } & 2 == 0 {
        return;
    }
    let mut rig = Rig::new();
    let interpret = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    for _ in 0..3 {
        assert_eq!(rig.run(interpret), Left::Interpret);
        // SAFETY: what a library that uses GS might do.
        unsafe { std::arch::asm!("wrgsbase {}", in(reg) 0u64) };
    }
}

#[test]
fn a_child_does_not_get_the_area() {
    let rig = Rig::new();
    let at = std::ptr::from_ref(rig.area.registers()).addr();
    let maps = std::fs::read_to_string("/proc/self/smaps").expect("smaps");
    let mut inside = false;
    let flags = maps.lines().find(|l| {
        if let Some((range, _)) = l.split_once(' ')
            && let Some((from, to)) = range.split_once('-')
            && let (Ok(from), Ok(to)) = (usize::from_str_radix(from, 16), usize::from_str_radix(to, 16))
        {
            inside = (from..to).contains(&at);
        }
        inside && l.starts_with("VmFlags:")
    });
    // proc(5): "dc", do not copy area on fork.
    assert!(flags.expect("the area's mapping").split(' ').any(|f| f == "dc"), "{flags:?}");
}

#[test]
fn a_page_that_changed_number_or_kind_keeps_no_jumps() {
    let mut rig = Rig::new();
    let jump = jump_to_rcx(&mut rig, USER);
    let end = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    let at = key(0x5000, USER);
    rig.area.state().gpr[1] = at.pc;
    assert_eq!(rig.run(jump), Left::NoBlock { from: None });
    let entry = |global| Kind { global, ..USER_PAGE }.entry(at.pc, 5, 0).0;
    let (local, global) = (entry(false), entry(true));
    let large = Kind { size: Size::Large, ..USER_PAGE }.entry(at.pc, 5, 0).0;
    let was = (local, PageId(1));
    for (now, stays) in [(was, true), ((local, PageId(2)), false), ((global, PageId(1)), false), ((large, PageId(1)), false)] {
        rig.area.set_page(&at, was.0, was.1);
        rig.area.set_jump(&at, end);
        assert_eq!(rig.run(jump), Left::Interpret);
        rig.area.set_page(&at, now.0, now.1);
        assert_eq!(rig.run(jump) == Left::Interpret, stays, "{now:?}");
    }
    // As a guest would meet it: the jump into the local page outlived the flush of its process's.
    rig.area.set_page(&at, local, PageId(1));
    rig.area.set_jump(&at, end);
    rig.area.set_page(&at, global, PageId(1));
    rig.area.flush(Flush::PageNotGlobal { va: at.pc, pcid: 0 });
    assert_eq!(rig.run(jump), Left::NoBlock { from: None });
}

/// Another page in its place takes a page's number, but not yet the jumps into it: a third page does, those into every part of it and no
/// other page's.
#[test]
fn a_page_that_loses_its_place_keeps_its_jumps_until_the_next() {
    let mut rig = Rig::new();
    let jump = jump_to_rcx(&mut rig, USER);
    let end = rig.simple(USER, code!("call qword ptr gs:[{S}]"; S = area::stub::INTERPRET));
    let page = 0x40_2000u64;
    let (next, same) = (page + 4096, page + ((area::PAGES as u64) << 12));
    let third = same + ((area::PAGES as u64) << 12);
    assert!([same, third].iter().all(|other| area::page_offset(page) == area::page_offset(*other)));
    let goes = |rig: &mut Rig, pc: u64| {
        rig.area.state().gpr[1] = pc;
        rig.run(jump) == Left::Interpret
    };
    // Entries are for the code memory it runs from.
    assert!(!goes(&mut rig, page));
    let has = |rig: &mut Rig, pc: u64, id: u32| {
        rig.area.set_page(&key(pc, USER), USER_PAGE.entry(pc, id.into(), 0).0, PageId(id));
        rig.area.set_jump(&key(pc, USER), end);
    };
    let lines = [0, 0x10, 0x7f3, 0xff0];
    for at in lines {
        has(&mut rig, page + at, 1);
        has(&mut rig, next + at, 2);
    }
    for at in lines {
        assert!(goes(&mut rig, page + at) && goes(&mut rig, next + at), "{at:#x}");
    }
    // In turns, as a program and a library that call each other: nothing is lost.
    for _ in 0..3 {
        has(&mut rig, same + 0x800, 3);
        for at in lines {
            assert!(goes(&mut rig, page + at) && goes(&mut rig, next + at), "{at:#x}");
        }
        has(&mut rig, page, 1);
        assert!(goes(&mut rig, same + 0x800));
    }
    has(&mut rig, third + 0x7f3, 4);
    for at in lines {
        assert!(goes(&mut rig, page + at) && goes(&mut rig, next + at), "{at:#x}");
    }
    assert!(!goes(&mut rig, same + 0x800) && goes(&mut rig, third + 0x7f3));
    // An invalidation finds both, and what was aside is numbered again when the other goes.
    rig.area.flush(Flush::Page { va: third, pcid: 0 });
    assert!(goes(&mut rig, page) && !goes(&mut rig, third + 0x7f3));
    has(&mut rig, same + 0x800, 3);
    rig.area.flush(Flush::Page { va: page, pcid: 0 });
    for at in lines {
        assert!(!goes(&mut rig, page + at) && goes(&mut rig, next + at), "{at:#x}");
    }
    assert!(goes(&mut rig, same + 0x800));
    // Another number is other code, for a page that is aside too.
    has(&mut rig, page, 1);
    rig.area.set_page(&key(same, USER), USER_PAGE.entry(same, 5, 0).0, PageId(5));
    assert!(!goes(&mut rig, same + 0x800) && goes(&mut rig, page));
}

/// The kernel ends a program whose thread faults with the fault's signal blocked.
#[test]
fn a_thread_that_blocked_the_faults_signals_runs_all_the_same() {
    std::thread::spawn(|| {
        // SAFETY: changes this thread's own signal mask, through a pointer to a local.
        unsafe {
            let mut all: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all);
            assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &all, std::ptr::null_mut()), 0);
        }
        let mut rig = Rig::new();
        let divide = rig.simple(USER, code!("xor ecx, ecx", "div rcx"));
        assert_eq!(rig.run(divide), Left::Exception(Exception::divide()));
        // SAFETY: only asks for the mask.
        let blocked = unsafe {
            let mut now: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut now);
            [libc::SIGSEGV, libc::SIGFPE, libc::SIGUSR1].map(|s| libc::sigismember(&now, s))
        };
        assert_eq!(blocked, [0, 0, 1], "and the others stay blocked");
    })
    .join()
    .expect("the thread");
}

#[test]
fn a_vcpu_far_behind_loses_every_write_tag() {
    let mut rig = Rig::new();
    let (load, store) = (load(&mut rig, USER), store(&mut rig, USER));
    let pages = 100u64;
    // Two processes, so that views other than the current one have entries to lose.
    for pcid in [1, 2] {
        rig.area.select(pcid);
        for i in 0..pages {
            rig.insert(VA + (i << 12), 100 + i, pcid, USER_PAGE);
            rig.area.state().gpr[1] = VA + (i << 12);
            assert_eq!(rig.run(store), Left::Interpret);
        }
    }
    let remote = rig.area.remote();
    for i in 0..pages {
        remote.clear_write_tags((100 + i) << 12);
    }
    for pcid in [2, 1] {
        rig.area.select(pcid);
        for i in 0..pages {
            rig.area.state().gpr[1] = VA + (i << 12);
            assert!(matches!(rig.run(store), Left::Miss { access: Access { kind: Operation::Write, .. }, .. }), "page {i} of {pcid}");
            assert_eq!(rig.run(load), Left::Interpret, "it can still be read");
        }
    }
}
