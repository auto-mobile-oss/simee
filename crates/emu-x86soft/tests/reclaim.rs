//! Does a store ever get lost, or go to a page that was given up, when a kernel moves, cleans and reclaims memory under pressure?
//!
//! `mmstress.rs` asks it of single pages of the kernel's own, and `invalidate_smp.rs` of code and reads. Here are stores to user pages, by
//! user mode and by the kernel with RFLAGS.AC and CR4.SMAP set, under two PCIDs, one of which is always away. The first vCPU does to
//! them, chosen at random, what a kernel does:
//!
//! - it moves a whole page table to another 2 MiB of addresses, as mremap(2) does: the pages stay, and the addresses change;
//! - it moves a page to another frame;
//! - it reclaims a page: one whose dirty bit is clear is thrown away and comes back from its copy, one that is dirty is copied first;
//! - it writes a page to its copy and clears the dirty bit, with the page read-only for that time or without.
//!
//! After each change to an entry come an interrupt for everyone, who drop what they may have by INVLPG, INVPCID or a load of CR3, for the
//! PCID that is away now or when it comes back, and their answers.
//!
//! **What is known beforehand.** A word of each page says which one it is, whatever its frame is, and so where it has to be. The other vCPUs
//! each have words of their own in every page and remember what they wrote last. With interrupts off, they look at one address: it is
//! what it was or it faults, since nothing new comes there before they answered. So a word that isn't the last one written is
//! a store that was lost, or a page that was given up. The words are written by plain and locked instructions, and by `rep stos`, and read
//! by `rep movs` and `repe cmps` too.
//!
//! **Over two pages.** The end of each page and the beginning of the next one are a word too, whose halves count together. A store
//! to it happens in both pages or, if one of them is away or read-only, in neither.
//!
//! **Pushed out.** Before some looks the program reads the page in one mode, and in the other one, under the same PCID, addresses that push
//! the page's entry out of the TLB. What was made from the entry has to go too, since no later flush would find it.

mod rig;

use emu_x86cpu::cr4;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Counters, End};
use std::time::Duration;

type Asm = Result<(), IcedError>;

const CPUS: usize = 4;
/// Page tables, each in one of the windows of 2 MiB from [`VA`] on. One window is empty.
const TABLES: u64 = 3;
const WINDOWS: u64 = TABLES + 1;
/// The pages of a table: its first ones.
const PAGES: u64 = 16;
const VA: u64 = 0x4000_0000;
const DIRECTORY: u64 = 0x30_0000;
const ENTRIES: u64 = DIRECTORY + 0x1000;
/// For each page two frames, of which it has one, and its copy.
const FRAMES: u64 = 0x40_0000;
const COPY: i32 = 0x2000;
const POISON: u32 = 0xdead_beef;
/// Where a page says which one it is.
const NAME: i32 = 8;

/// A page's word and its string for each vCPU: from here, times its number.
const OWN: u64 = 0x400;
const STRING: i32 = 0x100;
const STRING_WORDS: i32 = 32;

/// The word at the end of page n and the beginning of the next one is vCPU n % 3 + 1's.
const PAIR: i32 = 0xffc;
/// What it counts by.
const BOTH_HALVES: u64 = 0x1_0000_0001;

/// Addresses that share their set in the TLB with the page as far into the first 4 MiB from [`VA`]: one in each 4 MiB from here on.
const OTHERS: u64 = VA + (OTHERS_AT << 21);
const OTHERS_AT: u64 = 16;
/// The TLB has four ways, so that is enough whichever goes first.
const OTHERS_COUNT: u64 = 8;
/// The page table for all of them, and the frame for all of its pages.
const OTHERS_ENTRIES: u64 = ENTRIES + 0x1000 * TABLES;
const OTHERS_FRAME: u64 = OTHERS_ENTRIES + 0x1000;

/// Each vCPU's descriptor table, and the TSS after it, whose descriptor takes two places after the common ones.
const DESCRIPTORS: u64 = 0x9000;
const TASK: u16 = 0x40;
/// Each vCPU's memory, from here on at r12.
const PRIVATE: u64 = 0x18_0000;
/// Which of the two PCIDs is current, 0 or 1.
const CURRENT: i32 = 0;
/// A byte for each: whether everything it has is to go when it comes back.
const OWED: i32 = 8;
const DESCRIPTOR: i32 = 0x40;
const BUFFER: i32 = 0x100;
/// By page: its word as it was written last, and as it may be if a store faulted.
const LAST: i32 = 0x400;
const MAY: i32 = 0x600;
/// The same of its string.
const LAST_STRING: i32 = 0x800;
const MAY_STRING: i32 = 0xa00;
/// The same of the word that begins at its end.
const LAST_PAIR: i32 = 0xc00;
const MAY_PAIR: i32 = 0xe00;

const READY: u64 = SHARED;
const ANSWERS: u64 = SHARED + 0x40;
const QUIT: u64 = SHARED + 0x80;
/// The address whose entries go, or 0 for everything.
const WHAT: u64 = SHARED + 0xc0;
/// Whether the PCID that is away is dealt with at once.
const AT_ONCE: u64 = SHARED + 0x100;
/// What went wrong first: a number, and four values.
const WRONG: u64 = SHARED + 0x140;
const DONE: u64 = SHARED + 0x180;
const FAULTS: u64 = SHARED + 0x1c0;
/// By table: its window. Then the empty one.
const WHERE: u64 = SHARED + 0x200;
const EMPTY: u64 = WHERE + 8 * TABLES;
const PAIRS: u64 = SHARED + 0x240;
const PUSHED: u64 = SHARED + 0x280;

const FLUSH: u8 = 0x51;
const TURN: u8 = 0x60;
const PAGE_FAULT: u8 = 14;

const DIRTY: i32 = 0x40;
const WRITABLE: i32 = 2;
const AC: i32 = 1 << 18;
const IOPL: i32 = 3 << 12;

/// Keeps what went wrong, and ends the guest. User mode may too, with its IOPL.
fn fail(a: &mut CodeAssembler, what: i32) -> Asm {
    a.mov(dword_ptr(WRONG), what)?;
    for (i, value) in [rax, rcx, rbx, rdi].into_iter().enumerate() {
        a.mov(qword_ptr(WRONG + 8 + 8 * i as u64), value)?;
    }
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

/// Has everyone drop the entries for the address in rdx, or all if it is 0, and waits until they have. Changes rax.
fn shoot_down(a: &mut CodeAssembler) -> Asm {
    a.mov(qword_ptr(WHAT), rdx)?;
    a.mov(eax, r9d)?;
    a.shr(eax, 27)?;
    a.and(eax, 1)?;
    a.mov(dword_ptr(AT_ONCE), eax)?;
    a.mov(dword_ptr(ANSWERS), 0)?;
    icr(a, 0, 0xc_4000 | u32::from(FLUSH))?;
    wait_for(a, ANSWERS, CPUS as i32 - 1)
}

/// Copies the frame at `from` to the one at `to`. Changes rcx.
fn copy(a: &mut CodeAssembler, to: AsmRegister64, from: AsmRegister64) -> Asm {
    a.push(rsi)?;
    a.push(rdi)?;
    a.push(to)?;
    a.push(from)?;
    a.pop(rsi)?;
    a.pop(rdi)?;
    a.mov(ecx, 512)?;
    a.rep().movsq()?;
    a.pop(rdi)?;
    a.pop(rsi)
}

/// Fills the frame at r11 with [`POISON`]: nobody can use it any more. Changes rax and rcx.
fn poison(a: &mut CodeAssembler) -> Asm {
    a.push(rdi)?;
    a.mov(rdi, r11)?;
    a.mov(eax, POISON)?;
    a.mov(ecx, 1024)?;
    a.rep().stosd()?;
    a.pop(rdi)
}

/// The first vCPU's part.
fn kernel(a: &mut CodeAssembler, rounds: u32) -> Asm {
    let [mut again, mut one_page, mut next, mut reclaim, mut clean, mut is_dirty, mut back, mut writable, mut store] =
        std::array::from_fn(|_| a.create_label());
    a.mov(r9, 0x9e37_79b9_7f4a_7c15u64)?;
    a.mov(r14d, rounds)?;
    a.set_label(&mut again)?;
    random(a)?;
    // rbx: a table. r8: its window.
    a.mov(eax, r9d)?;
    a.shr(eax, 8)?;
    a.xor(edx, edx)?;
    a.mov(ecx, TABLES as i32)?;
    a.div(ecx)?;
    a.mov(ebx, edx)?;
    a.mov(r8, qword_ptr(rbx * 8 + WHERE as i32))?;
    a.test(r9d, 0x6000_0000)?;
    a.jnz(one_page)?;

    // The whole table to the empty window.
    a.xor(ebp, ebp)?;
    a.xchg(qword_ptr(r8 * 8 + DIRECTORY as i32), rbp)?;
    a.xor(edx, edx)?;
    shoot_down(a)?;
    a.mov(rcx, qword_ptr(EMPTY))?;
    // Before anyone can find it there.
    a.mov(qword_ptr(rbx * 8 + WHERE as i32), rcx)?;
    a.mov(qword_ptr(rcx * 8 + DIRECTORY as i32), rbp)?;
    a.mov(qword_ptr(EMPTY), r8)?;
    a.jmp(next)?;

    // rbx: the page's number. r10: where its entry is. rdx: its address.
    a.set_label(&mut one_page)?;
    a.mov(ecx, r9d)?;
    a.shr(ecx, 16)?;
    a.and(ecx, PAGES as i32 - 1)?;
    a.mov(r10d, ebx)?;
    a.shl(r10d, 12)?;
    a.lea(r10, qword_ptr(r10 + rcx * 8 + ENTRIES as i32))?;
    a.mov(edx, r8d)?;
    a.shl(edx, 21)?;
    a.mov(eax, ecx)?;
    a.shl(eax, 12)?;
    a.lea(rdx, qword_ptr(rdx + rax + VA as i32))?;
    a.shl(ebx, 4)?;
    a.add(ebx, ecx)?;
    // rdi: its first frame.
    a.mov(edi, ebx)?;
    a.shl(edi, 14)?;
    a.add(edi, FRAMES as i32)?;
    a.mov(eax, r9d)?;
    a.shr(eax, 20)?;
    a.and(eax, 7)?;
    a.cmp(eax, 3)?;
    a.jb(reclaim)?;
    a.cmp(eax, 6)?;
    a.jae(clean)?;

    // To its other frame. rbp: the entry as it was. r11: the frame it had, and rdi the one it gets.
    a.xor(ebp, ebp)?;
    a.xchg(qword_ptr(r10), rbp)?;
    shoot_down(a)?;
    a.mov(r11d, ebp)?;
    a.and(r11d, -0x1000)?;
    a.mov(rdi, r11)?;
    a.xor(rdi, 0x1000)?;
    copy(a, rdi, r11)?;
    poison(a)?;
    a.and(ebp, 0xfff)?;
    a.or(rbp, rdi)?;
    a.mov(qword_ptr(r10), rbp)?;
    a.jmp(next)?;

    // Out, and in again from its copy. What a clean page has now goes: the copy has the same, if nothing is wrong.
    a.set_label(&mut reclaim)?;
    a.xor(ebp, ebp)?;
    a.xchg(qword_ptr(r10), rbp)?;
    shoot_down(a)?;
    a.mov(r11d, ebp)?;
    a.and(r11d, -0x1000)?;
    a.lea(r8, qword_ptr(rdi + COPY))?;
    a.test(ebp, DIRTY)?;
    a.jnz(is_dirty)?;
    a.jmp(back)?;
    a.set_label(&mut is_dirty)?;
    copy(a, r8, r11)?;
    a.set_label(&mut back)?;
    poison(a)?;
    a.mov(rdi, r11)?;
    a.xor(rdi, 0x1000)?;
    copy(a, rdi, r8)?;
    a.or(rdi, 7)?;
    a.mov(qword_ptr(r10), rdi)?;
    a.jmp(next)?;

    // To its copy. What is written while it may be written comes after the copy with a dirty bit of its own, or before it.
    a.set_label(&mut clean)?;
    a.lea(r8, qword_ptr(rdi + COPY))?;
    a.je(writable)?;
    a.lock().and(qword_ptr(r10), !(DIRTY | WRITABLE))?;
    a.jmp(store)?;
    a.set_label(&mut writable)?;
    a.lock().and(qword_ptr(r10), !DIRTY)?;
    a.set_label(&mut store)?;
    shoot_down(a)?;
    a.mov(r11, qword_ptr(r10))?;
    a.and(r11d, -0x1000)?;
    copy(a, r8, r11)?;
    a.lock().or(qword_ptr(r10), WRITABLE)?;

    a.set_label(&mut next)?;
    a.dec(r14d)?;
    a.jnz(again)?;
    a.mov(dword_ptr(QUIT), 1)
}

/// Checks that `value`, of page rbx, is what `last` or `may` has, and that both have it from now on.
fn expect(a: &mut CodeAssembler, value: AsmRegister64, last: i32, may: i32, what: i32) -> Asm {
    let mut good = a.create_label();
    a.mov(rcx, qword_ptr(r12 + rbx * 8 + last))?;
    a.cmp(value, rcx)?;
    a.je(good)?;
    a.cmp(value, qword_ptr(r12 + rbx * 8 + may))?;
    a.je(good)?;
    fail(a, what)?;
    a.set_label(&mut good)?;
    a.mov(qword_ptr(r12 + rbx * 8 + last), value)?;
    a.mov(qword_ptr(r12 + rbx * 8 + may), value)
}

/// Checks page rbx's word at `at`, and adds rsi to it, in one of three ways.
fn count(a: &mut CodeAssembler, at: AsmRegister64, last: i32, may: i32, what: i32) -> Asm {
    a.mov(rax, qword_ptr(at))?;
    expect(a, rax, last, may, what)?;
    a.lea(rcx, qword_ptr(rax + rsi))?;
    a.mov(qword_ptr(r12 + rbx * 8 + may), rcx)?;
    let [mut locked, mut exchanged, mut plain, mut written] = std::array::from_fn(|_| a.create_label());
    a.mov(edx, r9d)?;
    a.shr(edx, 30)?;
    a.jz(locked)?;
    a.cmp(edx, 1)?;
    a.je(exchanged)?;
    a.jmp(plain)?;
    a.set_label(&mut locked)?;
    a.lock().add(qword_ptr(at), rsi)?;
    a.jmp(written)?;
    a.set_label(&mut exchanged)?;
    a.mov(rax, rcx)?;
    a.xchg(qword_ptr(at), rax)?;
    a.jmp(written)?;
    a.set_label(&mut plain)?;
    a.mov(qword_ptr(at), rcx)?;
    a.set_label(&mut written)?;
    a.mov(qword_ptr(r12 + rbx * 8 + last), rcx)
}

/// Reads the page at rdi, and in the other mode as many others as push its entry out. There an order may come. Changes rax, rdx and rsi.
fn push_out(a: &mut CodeAssembler) -> Asm {
    a.mov(rax, qword_ptr(rdi))?;
    a.xor(eax, eax)?;
    a.int(i32::from(TURN))?;
    a.mov(edx, edi)?;
    a.and(edx, 0x3f_f000)?;
    a.add(edx, OTHERS as i32)?;
    a.mov(esi, OTHERS_COUNT as i32)?;
    let mut next = a.create_label();
    a.set_label(&mut next)?;
    a.mov(rax, qword_ptr(rdx))?;
    a.add(edx, 1 << 22)?;
    a.dec(esi)?;
    a.jnz(next)?;
    a.lock().inc(dword_ptr(PUSHED))?;
    a.sti()?;
    a.pause()?;
    a.cli()?;
    a.xor(eax, eax)?;
    a.int(i32::from(TURN))
}

/// The others': r12 is its memory. A page fault goes on at `again`, whatever it was doing.
fn program(a: &mut CodeAssembler, again: &mut CodeLabel) -> Asm {
    a.lea(r9, qword_ptr(r15 * 8 + 0x1234_5678))?;
    a.set_label(again)?;
    // Between these an order may come, and nowhere else.
    a.sti()?;
    a.pause()?;
    a.cli()?;
    let (mut stays, mut quit) = (a.create_label(), a.create_label());
    a.cmp(dword_ptr(QUIT), 0)?;
    a.jne(quit)?;
    random(a)?;
    a.test(r9d, 0x1f00_0000)?;
    a.jnz(stays)?;
    // To the other mode, and maybe the other PCID.
    a.mov(eax, r9d)?;
    a.shr(eax, 29)?;
    a.and(eax, 1)?;
    a.int(i32::from(TURN))?;
    a.set_label(&mut stays)?;

    // rdi: a page. rbx: its number.
    a.mov(edi, r9d)?;
    a.shr(edi, 8)?;
    a.and(edi, (WINDOWS * 512 - 1) as i32 & !(511 - (PAGES as i32 - 1)))?;
    a.mov(ecx, edi)?;
    a.and(ecx, PAGES as i32 - 1)?;
    a.shl(edi, 12)?;
    a.add(edi, VA as i32)?;
    let mut look = a.create_label();
    a.test(r9d, 0xe000)?;
    a.jnz(look)?;
    push_out(a)?;
    a.set_label(&mut look)?;
    a.mov(rax, qword_ptr(rdi + NAME))?;
    a.lea(rbx, qword_ptr(rax - 1))?;
    let (mut wrong, mut known) = (a.create_label(), a.create_label());
    a.cmp(rbx, (TABLES * PAGES) as i32)?;
    a.jae(wrong)?;
    a.mov(edx, ebx)?;
    a.and(edx, PAGES as i32 - 1)?;
    a.cmp(edx, ecx)?;
    a.jne(wrong)?;
    // Its table is still in this window.
    a.mov(edx, ebx)?;
    a.shr(edx, PAGES.trailing_zeros())?;
    a.mov(rdx, qword_ptr(rdx * 8 + WHERE as i32))?;
    a.mov(ecx, edi)?;
    a.sub(ecx, VA as i32)?;
    a.shr(ecx, 21)?;
    a.cmp(edx, ecx)?;
    a.je(known)?;
    a.set_label(&mut wrong)?;
    fail(a, 1)?;
    a.set_label(&mut known)?;

    // rbp: its part of the page.
    a.mov(ebp, r15d)?;
    a.shl(ebp, OWN.trailing_zeros())?;
    a.add(rbp, rdi)?;
    // One of its words or its string, never two of them: the second store would find the page dirty.
    let [mut string, mut whole, mut same, mut rewrite, mut pair] = std::array::from_fn(|_| a.create_label());
    a.mov(eax, r9d)?;
    a.shr(eax, 20)?;
    a.and(eax, 3)?;
    a.jz(string)?;
    a.cmp(eax, 1)?;
    a.je(pair)?;
    a.mov(esi, 1)?;
    count(a, rbp, LAST, MAY, 2)?;
    a.jmp(*again)?;

    // Over the end of the page, if there is a next one in the table and the word is this vCPU's.
    a.set_label(&mut pair)?;
    a.mov(eax, ebx)?;
    a.and(eax, PAGES as i32 - 1)?;
    a.cmp(eax, PAGES as i32 - 1)?;
    a.je(*again)?;
    a.mov(eax, ebx)?;
    a.xor(edx, edx)?;
    a.mov(ecx, CPUS as i32 - 1)?;
    a.div(ecx)?;
    a.inc(edx)?;
    a.cmp(edx, r15d)?;
    a.jne(*again)?;
    a.lea(rbp, qword_ptr(rdi + PAIR))?;
    a.mov(rsi, BOTH_HALVES)?;
    count(a, rbp, LAST_PAIR, MAY_PAIR, 7)?;
    a.lock().inc(dword_ptr(PAIRS))?;
    a.jmp(*again)?;

    // Read by `rep movs`, compared with that by `repe cmps`, and written anew by `rep stos`.
    a.set_label(&mut string)?;
    a.lea(rsi, qword_ptr(rbp + STRING))?;
    a.lea(rdi, qword_ptr(r12 + BUFFER))?;
    a.mov(ecx, STRING_WORDS)?;
    a.rep().movsq()?;
    a.mov(rax, qword_ptr(r12 + BUFFER))?;
    // After a store that faulted half way the string may be of two halves.
    a.mov(rdx, qword_ptr(r12 + rbx * 8 + LAST_STRING))?;
    a.cmp(rdx, qword_ptr(r12 + rbx * 8 + MAY_STRING))?;
    a.jne(rewrite)?;
    a.lea(rdi, qword_ptr(r12 + BUFFER))?;
    a.mov(ecx, STRING_WORDS)?;
    a.mov(rax, rdx)?;
    a.repe().scasq()?;
    a.je(whole)?;
    a.mov(rax, qword_ptr(rdi - 8))?;
    fail(a, 3)?;
    a.set_label(&mut whole)?;
    a.lea(rsi, qword_ptr(rbp + STRING))?;
    a.lea(rdi, qword_ptr(r12 + BUFFER))?;
    a.mov(ecx, STRING_WORDS)?;
    a.repe().cmpsq()?;
    a.je(same)?;
    fail(a, 4)?;
    a.set_label(&mut rewrite)?;
    expect(a, rax, LAST_STRING, MAY_STRING, 5)?;
    a.mov(rdx, qword_ptr(r12 + rbx * 8 + MAY_STRING))?;
    a.set_label(&mut same)?;
    a.lea(rax, qword_ptr(rdx + 1))?;
    a.mov(qword_ptr(r12 + rbx * 8 + MAY_STRING), rax)?;
    a.lea(rdi, qword_ptr(rbp + STRING))?;
    a.mov(ecx, STRING_WORDS)?;
    a.rep().stosq()?;
    a.mov(qword_ptr(r12 + rbx * 8 + LAST_STRING), rax)?;
    a.lock().inc(dword_ptr(DONE))?;
    a.jmp(*again)?;

    // Back to the kernel, if it isn't there.
    a.set_label(&mut quit)?;
    let mut inside = a.create_label();
    a.mov(eax, cs)?;
    a.test(eax, 3)?;
    a.jz(inside)?;
    a.xor(eax, eax)?;
    a.int(i32::from(TURN))?;
    a.set_label(&mut inside)?;
    // The caller has a label for what comes next.
    a.nop()
}

/// Loads CR3 for the PCID whose number, 0 or 1, is in rax: with all it has, unless that is to go. Changes rcx.
fn load(a: &mut CodeAssembler) -> Asm {
    let (mut keeps, mut go) = (a.create_label(), a.create_label());
    a.lea(rcx, qword_ptr(rax + (ROOT + 1) as i32))?;
    a.cmp(byte_ptr(r12 + rax + OWED), 0)?;
    a.je(keeps)?;
    a.mov(byte_ptr(r12 + rax + OWED), 0)?;
    a.jmp(go)?;
    a.set_label(&mut keeps)?;
    a.bts(rcx, 63)?;
    a.set_label(&mut go)?;
    a.mov(cr3, rcx)?;
    a.mov(qword_ptr(r12 + CURRENT), rax)
}

/// The order to drop entries.
fn on_flush(a: &mut CodeAssembler) -> Asm {
    let [mut all, mut later, mut done] = std::array::from_fn(|_| a.create_label());
    for r in [rax, rcx, rdx, rsi] {
        a.push(r)?;
    }
    a.stac()?;
    // rdx: the PCID that is away.
    a.mov(rdx, qword_ptr(r12 + CURRENT))?;
    a.xor(edx, 1)?;
    a.lea(rcx, qword_ptr(rdx + 1))?;
    a.mov(qword_ptr(r12 + DESCRIPTOR), rcx)?;
    a.mov(rax, qword_ptr(WHAT))?;
    a.mov(qword_ptr(r12 + DESCRIPTOR + 8), rax)?;
    a.test(rax, rax)?;
    a.jz(all)?;
    a.invlpg(byte_ptr(rax))?;
    a.cmp(dword_ptr(AT_ONCE), 0)?;
    a.je(later)?;
    a.xor(ecx, ecx)?;
    a.invpcid(rcx, xmmword_ptr(r12 + DESCRIPTOR))?;
    a.jmp(done)?;
    a.set_label(&mut all)?;
    a.mov(rax, cr3)?;
    a.mov(cr3, rax)?;
    a.cmp(dword_ptr(AT_ONCE), 0)?;
    a.je(later)?;
    a.mov(ecx, 1)?;
    a.invpcid(rcx, xmmword_ptr(r12 + DESCRIPTOR))?;
    a.jmp(done)?;
    a.set_label(&mut later)?;
    a.mov(byte_ptr(r12 + rdx + OWED), 1)?;
    a.set_label(&mut done)?;
    a.lock().inc(dword_ptr(ANSWERS))?;
    a.mov(esi, APIC as u32)?;
    eoi(a)?;
    for r in [rsi, rdx, rcx, rax] {
        a.pop(r)?;
    }
    a.iretq()
}

/// The page is away or read-only: the program looks elsewhere.
fn on_page_fault(a: &mut CodeAssembler, again: CodeLabel) -> Asm {
    let mut good = a.create_label();
    a.stac()?;
    a.mov(rax, cr2)?;
    a.mov(rcx, rax)?;
    a.sub(rcx, VA as i32)?;
    a.cmp(rcx, (WINDOWS << 21) as i32)?;
    a.jb(good)?;
    a.mov(rcx, qword_ptr(rsp + 8))?;
    fail(a, 6)?;
    a.set_label(&mut good)?;
    a.lock().inc(dword_ptr(FAULTS))?;
    a.add(rsp, 8)?;
    a.lea(rax, qword_ptr(again))?;
    a.mov(qword_ptr(rsp), rax)?;
    a.iretq()
}

/// `int TURN`: goes back in the other mode, under the other PCID if eax is 1, or the same if it is 0.
fn on_turn(a: &mut CodeAssembler) -> Asm {
    let mut same = a.create_label();
    a.push(rax)?;
    a.push(rcx)?;
    a.stac()?;
    a.test(eax, eax)?;
    a.jz(same)?;
    a.mov(rax, qword_ptr(r12 + CURRENT))?;
    a.xor(eax, 1)?;
    load(a)?;
    a.set_label(&mut same)?;
    a.xor(qword_ptr(rsp + 24), i32::from(KCODE ^ UCODE))?;
    a.xor(qword_ptr(rsp + 32), AC)?;
    a.xor(qword_ptr(rsp + 48), i32::from(KDATA ^ UDATA))?;
    a.pop(rcx)?;
    a.pop(rax)?;
    a.iretq()
}

fn guest(mode: Mode, rounds: u32) -> Guest {
    let size = Size { ram: 8 << 20, ..Size::cpus(CPUS) };
    let g = smp(mode, size, |a| {
        let [mut flush, mut fault, mut turn, mut again, mut over, mut other, mut last] = std::array::from_fn(|_| a.create_label());
        a.jmp(over)?;
        a.set_label(&mut flush)?;
        on_flush(a)?;
        a.set_label(&mut fault)?;
        on_page_fault(a, again)?;
        a.set_label(&mut turn)?;
        on_turn(a)?;

        a.set_label(&mut over)?;
        a.pushfq()?;
        a.or(dword_ptr(rsp), AC | IOPL)?;
        a.popfq()?;
        a.mov(rax, cr4)?;
        a.or(eax, (cr4::PCIDE | cr4::SMAP) as i32)?;
        a.mov(cr4, rax)?;
        a.mov(r12d, r15d)?;
        a.shl(r12d, 14)?;
        a.add(r12d, PRIVATE as i32)?;
        a.test(r15, r15)?;
        a.jnz(other)?;
        gate(a, FLUSH, flush, 0)?;
        gate(a, PAGE_FAULT, fault, 0)?;
        gate(a, TURN, turn, 3)?;
        meet(a, READY, CPUS)?;
        kernel(a, rounds)?;
        a.jmp(last)?;

        a.set_label(&mut other)?;
        a.lgdt(tbyte_ptr(r12 + DESCRIPTOR))?;
        a.mov(eax, i32::from(TASK))?;
        a.ltr(ax)?;
        a.mov(rax, qword_ptr(r12 + CURRENT))?;
        load(a)?;
        meet(a, READY, CPUS)?;
        program(a, &mut again)?;
        a.set_label(&mut last)?;
        finish(a, CPUS)
    });
    prepare(&g);
    g
}

/// The tables, the pages and what each vCPU knows of them.
fn prepare(g: &Guest) {
    // Under SMAP the kernel's tables and stacks have to be its own.
    for page in 0..CODE >> 12 {
        g.word(TABLE + 8 * page, (page << 12) | 3);
    }
    for page in 1..512 {
        g.word(LARGE + 8 * page, (page << 21) | 0x83);
    }
    g.word(ROOT + 0x1000 + 8, DIRECTORY | 7);
    g.word(EMPTY, TABLES);
    for table in 0..TABLES {
        g.word(DIRECTORY + 8 * table, (ENTRIES + 0x1000 * table) | 7);
        g.word(WHERE + 8 * table, table);
    }
    for i in 0..2 * OTHERS_COUNT {
        g.word(DIRECTORY + 8 * (OTHERS_AT + i), OTHERS_ENTRIES | 7);
    }
    for page in 0..PAGES {
        g.word(OTHERS_ENTRIES + 8 * page, OTHERS_FRAME | 5);
    }
    let string = 1 << 63;
    for page in 0..TABLES * PAGES {
        let frame = FRAMES + (page << 14);
        g.word(ENTRIES + 0x1000 * (page / PAGES) + 8 * (page % PAGES), frame | 7);
        for at in [frame, frame + COPY as u64] {
            g.word(at + NAME as u64, page + 1);
            // The first half of the word at its end, and the second one of that at the end of the page before.
            g.word(at + PAIR as u64 - 4, (page + 1) << 56);
            g.word(at, page << 24);
            for cpu in 1..CPUS as u64 {
                let first = (page + 1) << 40 | cpu << 32;
                g.word(at + OWN * cpu, first);
                for i in 0..STRING_WORDS as u64 {
                    g.word(at + OWN * cpu + STRING as u64 + 8 * i, string | first);
                }
            }
        }
        let pair = ((page + 1) << 24) * BOTH_HALVES;
        for cpu in 1..CPUS as u64 {
            let (own, first) = (PRIVATE + (cpu << 14) + 8 * page, (page + 1) << 40 | cpu << 32);
            for (at, value) in [
                (LAST, first),
                (MAY, first),
                (LAST_STRING, string | first),
                (MAY_STRING, string | first),
                (LAST_PAIR, pair),
                (MAY_PAIR, pair),
            ] {
                g.word(own + at as u64, value);
            }
        }
    }
    for cpu in 1..CPUS as u64 {
        let table = DESCRIPTORS + 0x200 * cpu;
        for i in 0..8 {
            g.word(table + 8 * i, g.peek(GDT + 8 * i));
        }
        let tss = table + 0x80;
        g.word(table + u64::from(TASK), 0x0000_8900_0000_0067 | tss << 16);
        // Below the stack that the kernel's part is on.
        g.word(tss + 4, 0xe_0000 - 0x1000 * cpu - 0x800);
        let own = PRIVATE + (cpu << 14) + DESCRIPTOR as u64;
        g.word(own, 0x4f | table << 16);
        // PCID 1 or 2 first.
        g.word(PRIVATE + (cpu << 14) + CURRENT as u64, cpu & 1);
    }
}

fn run(mode: Mode, rounds: u32) -> Counters {
    let mut g = guest(mode, rounds);
    // With an interpreter beside translated code a change takes about 50 µs.
    g.patience = Duration::from_secs(u64::from(rounds / 5_000).max(600));
    let ran = g.run();
    let what = [
        "",
        "an address leads to a page that isn't there any more",
        "a word isn't what was written last",
        "a string isn't what was written last",
        "a string isn't what was read just before",
        "a string is neither the last nor the next one",
        "a fault at another address",
        "a word over two pages isn't what was written last",
    ];
    let wrong = g.peek(WRONG) as u32 as usize;
    let values = [8, 16, 24, 32].map(|n| g.peek(WRONG + n));
    assert_eq!(wrong, 0, "{mode:?}: {}: {values:x?}, {:?}", what[wrong.min(7)], ran.counters);
    let [strings, pairs, pushed, faults] = [DONE, PAIRS, PUSHED, FAULTS].map(|at| g.peek(at));
    println!(
        "{mode:?}: {rounds} changes, {strings} strings, {pairs} over two pages, {pushed} pushed out, {faults} faults, {:?}",
        ran.counters
    );
    assert_eq!(ran.ends, vec![End::Stopped; CPUS], "{mode:?}");
    assert!(strings > 0 && pairs > 0 && pushed > 0 && faults > 0);
    ran.counters
}

#[test]
fn no_store_is_lost_when_memory_is_reclaimed() {
    for mode in modes() {
        run(mode, meetings(100_000));
    }
}

/// The same for longer: `SIMEE_X86_ROUNDS` changes.
#[test]
#[ignore = "takes a while: run it in release"]
fn reclaim() {
    let rounds = std::env::var("SIMEE_X86_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(2_000_000);
    for mode in modes() {
        run(mode, rounds);
    }
}
