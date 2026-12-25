//! Mappings that change without end while other vCPUs use them, with the checks a kernel's memory management counts on
//! (docs/design/x86-translator.md, piece 12's `mmstress`).
//!
//! The first vCPU takes one page of [`PAGES`] after another, chosen at random, and either moves it to another frame or
//! write-protects it for a while, with a TLB shootdown as a kernel does it. The others read and write words of their own in all
//! of the pages, and wait in the page fault handler while one is away. What can go wrong shows in one of these:
//!
//! - a vCPU reads back a value that isn't the last it wrote: a store went to a frame that was given up, or was lost;
//! - it reads [`POISON`], which a frame is filled with once nobody can use it any more;
//! - a page changed, and its entry has no dirty bit;
//! - a page changed while it was write-protected.

mod rig;

use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::Counters;
use std::time::Duration;

type Asm = Result<(), IcedError>;

const CPUS: usize = 4;
const PAGES: u64 = 32;
/// The pages' addresses: 1 GiB and on.
const VA: u64 = 0x4000_0000;
/// Their page directory, and the page table after it.
const DIRECTORY: u64 = 0x30_0000;
const PTES: u64 = DIRECTORY + 0x1000;
/// Two frames for each page.
const FRAMES: u64 = 0x32_0000;
const POISON: u32 = 0xdead_beef;
/// For each page what its words summed up to when its dirty bit was cleared last.
const CLEAN: u64 = SHARED + 0x1000;
/// What each vCPU wrote last, by vCPU and page.
const LAST: u64 = SHARED + 0x2000;

const FLUSH: u8 = 0x51;
const READY: u64 = SHARED;
const ANSWERS: u64 = SHARED + 0x40;
const QUIT: u64 = SHARED + 0x80;
/// The address to flush, or 0 for everything that isn't global.
const WHAT: u64 = SHARED + 0xc0;
/// What went wrong first: a number, and three values.
const WRONG: u64 = SHARED + 0x100;
const DONE: u64 = SHARED + 0x140;
const FAULTS: u64 = SHARED + 0x180;

const DIRTY: i32 = 0x40;
const WRITABLE: i32 = 2;

/// Keeps what went wrong, and ends the guest.
fn fail(a: &mut CodeAssembler, what: i32) -> Asm {
    a.mov(dword_ptr(WRONG), what)?;
    a.mov(qword_ptr(WRONG + 8), rax)?;
    a.mov(qword_ptr(WRONG + 16), rcx)?;
    a.mov(qword_ptr(WRONG + 24), rbx)?;
    exit(a)
}

/// The next random number in r9. Changes rax.
fn random(a: &mut CodeAssembler) -> Asm {
    a.mov(rax, r9)?;
    a.shl(rax, 13)?;
    a.xor(r9, rax)?;
    a.mov(rax, r9)?;
    a.shr(rax, 7)?;
    a.xor(r9, rax)?;
    a.mov(rax, r9)?;
    a.shl(rax, 17)?;
    a.xor(r9, rax)
}

/// Has every vCPU drop page rbx's entry, and waits until they have. Changes rax and rdx.
fn shoot_down(a: &mut CodeAssembler) -> Asm {
    let (mut all, mut sent) = (a.create_label(), a.create_label());
    a.mov(dword_ptr(ANSWERS), 0)?;
    a.mov(rax, rbx)?;
    a.shl(rax, 12)?;
    a.add(rax, VA as i32)?;
    // Now and then by the load of CR3.
    a.test(r9d, 0x7000)?;
    a.jz(all)?;
    a.mov(qword_ptr(WHAT), rax)?;
    a.invlpg(byte_ptr(rax))?;
    a.jmp(sent)?;
    a.set_label(&mut all)?;
    a.mov(qword_ptr(WHAT), 0)?;
    a.mov(rax, cr3)?;
    a.mov(cr3, rax)?;
    a.set_label(&mut sent)?;
    icr(a, 0, 0xc_4000 | u32::from(FLUSH))?;
    wait_for(a, ANSWERS, CPUS as i32 - 1)
}

/// Adds the vCPUs' words of page rbx in the frame at rdi, in ecx. Changes rax.
fn sum(a: &mut CodeAssembler) -> Asm {
    a.xor(ecx, ecx)?;
    for cpu in 1..CPUS as i32 {
        a.add(ecx, dword_ptr(rdi + 64 * cpu))?;
        // The one over the end of a page: a part of it is in this one.
        a.add(ecx, dword_ptr(rdi + 0xffc))?;
        a.add(ecx, dword_ptr(rdi))?;
    }
    Ok(())
}

/// Checks that page rbx, whose entry was rdx and which nobody can write now, has its dirty bit if it was changed. Its frame is rdi.
fn check_dirty(a: &mut CodeAssembler) -> Asm {
    let mut good = a.create_label();
    sum(a)?;
    a.test(edx, DIRTY)?;
    a.jnz(good)?;
    a.cmp(ecx, dword_ptr(rbx * 4 + CLEAN as i32))?;
    a.je(good)?;
    fail(a, 3)?;
    a.set_label(&mut good)?;
    a.mov(dword_ptr(rbx * 4 + CLEAN as i32), ecx)
}

/// The first vCPU's part.
fn mapper(a: &mut CodeAssembler, rounds: u32) -> Asm {
    let (mut again, mut protect, mut next) = (a.create_label(), a.create_label(), a.create_label());
    a.mov(r9, 0x9e37_79b9_7f4a_7c15u64)?;
    a.mov(r14d, rounds)?;
    a.set_label(&mut again)?;
    random(a)?;
    a.mov(rbx, r9)?;
    a.shr(rbx, 20)?;
    a.and(ebx, PAGES as i32 - 1)?;
    a.test(r9d, 0x300)?;
    a.jz(protect)?;

    // To its other frame.
    a.xor(edx, edx)?;
    a.xchg(qword_ptr(rbx * 8 + PTES as i32), rdx)?;
    a.push(rdx)?;
    shoot_down(a)?;
    a.pop(rdx)?;
    a.mov(edi, edx)?;
    a.and(edi, -0x1000)?;
    check_dirty(a)?;
    a.mov(r12d, edi)?;
    a.push(rsi)?;
    a.mov(esi, edi)?;
    a.xor(edi, 0x1000)?;
    a.mov(r11d, edi)?;
    a.mov(ecx, 512)?;
    a.rep().movsq()?;
    a.pop(rsi)?;
    a.mov(edi, r12d)?;
    a.mov(eax, POISON)?;
    a.mov(ecx, 1024)?;
    a.rep().stosd()?;
    a.or(r11, 7)?;
    a.mov(qword_ptr(rbx * 8 + PTES as i32), r11)?;
    a.jmp(next)?;

    // Read-only for a while. The others may set the accessed bit in the entry at any time.
    a.set_label(&mut protect)?;
    a.lock().and(qword_ptr(rbx * 8 + PTES as i32), !WRITABLE)?;
    shoot_down(a)?;
    a.mov(rdx, qword_ptr(rbx * 8 + PTES as i32))?;
    a.mov(edi, edx)?;
    a.and(edi, -0x1000)?;
    check_dirty(a)?;
    a.mov(r12d, ecx)?;
    a.lock().and(qword_ptr(rbx * 8 + PTES as i32), !DIRTY)?;
    delay(a, 2_000)?;
    sum(a)?;
    let mut same = a.create_label();
    a.cmp(ecx, r12d)?;
    a.je(same)?;
    fail(a, 4)?;
    a.set_label(&mut same)?;
    a.lock().or(qword_ptr(rbx * 8 + PTES as i32), WRITABLE)?;

    a.set_label(&mut next)?;
    a.dec(r14d)?;
    a.jnz(again)?;
    a.mov(dword_ptr(QUIT), 1)
}

/// The others': reads a word of its own, checks it, and writes the next number there, in one of a few ways.
fn user(a: &mut CodeAssembler) -> Asm {
    let mut again = a.create_label();
    // r12: its last values. r13: its word in each page.
    a.mov(r12d, r15d)?;
    a.shl(r12d, 8)?;
    a.add(r12, LAST as i32)?;
    a.mov(r13d, r15d)?;
    a.shl(r13d, 6)?;
    a.add(r13, VA as i32)?;
    a.lea(r9, qword_ptr(r15 * 8 + 0x1234_5678))?;
    a.xor(r14d, r14d)?;
    a.sti()?;
    a.set_label(&mut again)?;
    random(a)?;
    a.mov(rbx, r9)?;
    a.shr(rbx, 20)?;
    a.and(ebx, PAGES as i32 - 1)?;
    a.mov(rdi, rbx)?;
    a.shl(rdi, 12)?;
    a.add(rdi, r13)?;
    a.mov(ecx, dword_ptr(r12 + rbx * 4))?;
    a.mov(eax, dword_ptr(rdi))?;
    let mut good = a.create_label();
    a.cmp(eax, ecx)?;
    a.je(good)?;
    fail(a, 1)?;
    a.set_label(&mut good)?;
    // The upper bits say who.
    a.inc(ecx)?;
    let (mut locked, mut exchanged, mut pushed, mut done) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
    a.mov(edx, r9d)?;
    a.shr(edx, 9)?;
    a.and(edx, 7)?;
    a.jz(locked)?;
    a.cmp(edx, 1)?;
    a.je(exchanged)?;
    a.cmp(edx, 2)?;
    a.je(pushed)?;
    a.mov(dword_ptr(rdi), ecx)?;
    a.jmp(done)?;
    a.set_label(&mut locked)?;
    a.lock().inc(dword_ptr(rdi))?;
    a.jmp(done)?;
    a.set_label(&mut exchanged)?;
    a.mov(eax, ecx)?;
    a.xchg(dword_ptr(rdi), eax)?;
    a.jmp(done)?;
    a.set_label(&mut pushed)?;
    a.movnti(dword_ptr(rdi), ecx)?;
    a.sfence()?;
    a.set_label(&mut done)?;
    a.mov(dword_ptr(r12 + rbx * 4), ecx)?;

    // The second vCPU has the words over the ends of the pages for itself: here an 8-byte one, half in each.
    let mut over = a.create_label();
    a.cmp(r15d, 1)?;
    a.jne(over)?;
    a.cmp(ebx, PAGES as i32 - 1)?;
    a.je(over)?;
    a.and(rdi, -0x1000)?;
    a.mov(rax, qword_ptr(rdi + 0xffc))?;
    a.mov(rcx, qword_ptr(r12 + rbx * 8 + 0x1000))?;
    let mut whole = a.create_label();
    a.cmp(rax, rcx)?;
    a.je(whole)?;
    fail(a, 2)?;
    a.set_label(&mut whole)?;
    a.mov(rdx, 0x1_0000_0001u64)?;
    a.add(rcx, rdx)?;
    let (mut plain, mut stored) = (a.create_label(), a.create_label());
    a.test(r9d, 0x10_0000)?;
    a.jz(plain)?;
    a.lock().add(qword_ptr(rdi + 0xffc), rdx)?;
    a.jmp(stored)?;
    a.set_label(&mut plain)?;
    a.mov(qword_ptr(rdi + 0xffc), rcx)?;
    a.set_label(&mut stored)?;
    a.mov(qword_ptr(r12 + rbx * 8 + 0x1000), rcx)?;
    a.set_label(&mut over)?;
    a.lock().inc(dword_ptr(DONE))?;
    a.cmp(dword_ptr(QUIT), 0)?;
    a.je(again)
}

fn guest(mode: Mode, rounds: u32) -> Guest {
    let g = smp(mode, Size::cpus(CPUS), |a| {
        let (mut flush, mut fault, mut over) = (a.create_label(), a.create_label(), a.create_label());
        a.jmp(over)?;
        a.set_label(&mut flush)?;
        a.push(rax)?;
        a.mov(rax, qword_ptr(WHAT))?;
        let (mut all, mut flushed) = (a.create_label(), a.create_label());
        a.test(rax, rax)?;
        a.jz(all)?;
        a.invlpg(byte_ptr(rax))?;
        a.jmp(flushed)?;
        a.set_label(&mut all)?;
        a.mov(rax, cr3)?;
        a.mov(cr3, rax)?;
        a.set_label(&mut flushed)?;
        a.lock().inc(dword_ptr(ANSWERS))?;
        eoi(a)?;
        a.pop(rax)?;
        a.iretq()?;
        // The page is away or read-only: the instruction tries again until it isn't.
        a.set_label(&mut fault)?;
        a.lock().inc(dword_ptr(FAULTS))?;
        a.add(rsp, 8)?;
        a.iretq()?;
        a.set_label(&mut over)?;
        let (mut other, mut last) = (a.create_label(), a.create_label());
        a.test(r15, r15)?;
        a.jnz(other)?;
        gate(a, FLUSH, flush, 0)?;
        gate(a, 14, fault, 0)?;
        meet(a, READY, CPUS)?;
        mapper(a, rounds)?;
        a.jmp(last)?;
        a.set_label(&mut other)?;
        meet(a, READY, CPUS)?;
        user(a)?;
        a.set_label(&mut last)?;
        finish(a, CPUS)
    });
    g.word(ROOT + 0x1000 + 8, DIRECTORY | 7);
    g.word(DIRECTORY, PTES | 7);
    for page in 0..PAGES {
        g.word(PTES + 8 * page, (FRAMES + 0x2000 * page) | 7);
    }
    g
}

fn run(mode: Mode, rounds: u32) -> (Guest, Counters) {
    let mut g = guest(mode, rounds);
    g.patience = Duration::from_secs(600);
    let ran = g.run();
    let what =
        ["", "a word isn't what was written last", "the same over the end of a page", "a page without its dirty bit", "a read-only page"];
    let wrong = g.peek(WRONG) as usize;
    assert_eq!(wrong, 0, "{mode:?}: {}: {:x?}, {:?}", what[wrong], [8, 16, 24].map(|n| g.peek(WRONG + n)), ran.counters);
    println!("{mode:?}: {rounds} changes, {} accesses, {} faults, {:?}", g.peek(DONE), g.peek(FAULTS), ran.counters);
    assert!(g.peek(DONE) > 0);
    (g, ran.counters)
}

#[test]
fn mappings_change_while_others_use_them() {
    for mode in modes() {
        run(mode, meetings(50_000));
    }
}

/// The same for longer: `SIMEE_X86_ROUNDS` changes.
#[test]
#[ignore = "takes a while: run it in release"]
fn mmstress() {
    let rounds = std::env::var("SIMEE_X86_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(1_000_000);
    for mode in modes() {
        run(mode, rounds);
    }
}
