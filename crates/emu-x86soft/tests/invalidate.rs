//! Random invalidations against all that leads from one translated block to another without a lookup, together: links in a page and
//! across pages, the jump cache, the host's return stack, page numbers, TLBs, and the views for processes.
//!
//! A guest walks through small functions on many pages, which call, jump to and return to each other, and between their steps the
//! world changes: pages are remapped, processes switched, code written. Each function mixes its own number and its address into a
//! register, so running a stale block shows in the result. The program is made from a seed by [`Maker`], which runs it itself in a
//! model of the architecture ([`World`]). So there are three answers to compare: the model's, the interpreter's and translated code's.
//!
//! **What may be stale isn't run.** The architecture lets a CPU use a translation until it is invalidated, cached or not, and whether
//! it was ever used or not (SDM 3A 5.10.2, 5.10.4). [`World`] keeps every translation and every upper table entry that *some* CPU could
//! still have, and a walk that comes to an address where they don't all say the same is thrown away and made anew. The number of
//! those is small enough that most changes are followed by just the invalidation that the manual asks for (5.10.4.2), or by none
//! where it asks for none (5.10.4.3).
//!
//! `SIMEE_X86_INVALIDATE_SEEDS` is how many seeds to run, `SIMEE_X86_INVALIDATE_SEED` the first. It ends after three that were wrong.

mod rig;

use std::fmt::Write;
use std::time::Duration;

use emu_x86cpu::{cr4, rflags};
use iced_x86::IcedError;
use iced_x86::code_asm::*;
use rig::{CODE, DEVICE, Guest, KCODE, KERNEL_STACK, Size, UCODE, UDATA, assemble, engines, exit, full, gate, shares, wrmsr};
use simee_emu_x86soft::{End, Engine};

const PAGE: u64 = 4096;

// ---- where things are. All of it is mapped to itself for the kernel, in every process.

/// The driver's handlers, by [`Op`].
const HANDLERS: u64 = 0x8000;
/// The bits that are changed in CR4 at the start.
const FEATURES: u64 = HANDLERS + 0x800;
/// What each walk came to, 8 bytes each.
const LOG: u64 = 0x9000;
const MOST_WALKS: usize = 4096;
/// `syscall`, where a walk in user mode returns to.
const USER_DONE: u64 = 0x9_f000;
/// The stacks for walks go down from there, 128 KiB each. The first is the user's.
const USER_STACK: u64 = 0xc_0000;
const WALK_STACK: u64 = 0xe_0000;
const STACK_LEN: u64 = 0x2_0000;
/// Page tables: [`table_page`].
const TABLES: u64 = 0x11_0000;
const SCRIPT: u64 = 0x16_8000;
const SCRIPT_END: u64 = 0x20_0000;
/// The physical pages with functions, and after them some with data alone. A 2 MiB page may map them all.
const FRAMES: u64 = 0x20_0000;
const CODE_FRAMES: usize = 24;
const ALL_FRAMES: usize = 32;

/// Where return addresses run out, and how many there are of that: a function may drop a few.
const DONE: u64 = u64::MAX;
const DONES: u64 = 8;
/// Below those are as many copies of the address of one more function: when all calls have returned, or were dropped, it goes on there,
/// so a walk goes the same way several times while the world changes.
const AGAIN: u64 = 4;

// ---- the addresses that change. A region is 2 MiB, so one entry of a page directory, with some pages at its start.

/// Four with code, one with data, and one in the upper half that all processes share. The first two are 16 MiB apart, which is the
/// same place in the table of page numbers, and the third is 256 MiB from the first: the same in the jump cache too. All use the same
/// places in the first TLBs.
const REGIONS: [u64; 6] = [0x4040_0000, 0x4140_0000, 0x5040_0000, 0x4500_0000, 0x4840_0000, 0xffff_8000_4040_0000];
const LARGE: usize = 3;
const DATA: usize = 4;
const SHARED: usize = 5;
const WITH_CODE: [usize; 5] = [0, 1, 2, LARGE, SHARED];
const PAGES: usize = 12;

/// Processes, and more PCIDs than there are views (8).
const SPACES: usize = 6;
const PCIDS: [u64; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 0x100, 0x7ff, 0x800, 0xfff];

/// Two page tables for each region, so that the entry above them has something to change to.
const PAGE_TABLES: usize = 2 * (SPACES * SHARED + 1);

fn page_table(space: usize, region: usize, other: bool) -> usize {
    let first = if region == SHARED { SPACES * SHARED } else { space * SHARED + region };
    2 * first + usize::from(other)
}

/// The pages at [`TABLES`]: the kernel's directory and table for its own memory, the shared region's two upper tables, three for each
/// process, and the page tables.
fn table_page(n: usize) -> u64 {
    TABLES + n as u64 * PAGE
}
const KERNEL_DIRECTORY: usize = 0;
const KERNEL_TABLE: usize = 1;
const SHARED_POINTERS: usize = 2;
const SHARED_DIRECTORY: usize = 3;
const PROCESSES: usize = 4;
const LEAVES: usize = PROCESSES + 3 * SPACES;
const _: () = assert!(TABLES + ((LEAVES + PAGE_TABLES) as u64) * PAGE <= SCRIPT);

fn root(space: usize) -> u64 {
    table_page(PROCESSES + 3 * space)
}

/// Which entry of its table, at a level: 1 is a page's.
fn index(va: u64, level: u32) -> u64 {
    va >> (3 + 9 * level) & 511
}

fn directory_entry(space: usize, region: usize) -> u64 {
    let directory = if region == SHARED { SHARED_DIRECTORY } else { PROCESSES + 3 * space + 2 };
    table_page(directory) + 8 * index(REGIONS[region], 2)
}

// Bits of a table entry (SDM 3A, table 5-20).
const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;
const LARGE_PAGE: u64 = 1 << 7;
const GLOBAL: u64 = 1 << 8;
const NO_EXECUTE: u64 = 1 << 63;
const FRAME: u64 = 0xf_ffff_f000;

// ---- the functions. Those at one place in every page do the same kind of thing and have the same instructions, but for their constants:
// a function that is remapped, or written anew, while it calls another is returned to at an instruction.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Call,
    CallTwice,
    Jump,
    /// On a bit of the result so far.
    Branch,
    CallIndirect,
    JumpIndirect,
    /// `push` and `ret`: a return without a call.
    ReturnTo,
    /// To where it was called from.
    Return,
    /// Drops return addresses, as `longjmp` does.
    Drop,
    /// Has the world changed: `int 80h`.
    Hook,
    Load,
    Store,
    /// Writes the number in another function.
    Patch,
    /// Writes a constant of its own that comes next. The manual wants a jump in between, as for [`Kind::Patch`]. Some have none: both
    /// engines promise more, that the next instruction sees it.
    PatchAhead,
    /// `stac` or `clac`, some on a bit of the result so far. So a call comes back in one mode or the other.
    Access,
    /// At the page's end, and goes on in the next one: behind its last instruction, or in the middle of that ([`Setup::over`]).
    Fall,
}

/// Every page has these, or others in place of some, in an order that the seed gives, and [`Kind::Fall`].
const KINDS: [Kind; 19] = [
    Kind::Call,
    Kind::Call,
    Kind::CallTwice,
    Kind::Jump,
    Kind::Branch,
    Kind::CallIndirect,
    Kind::JumpIndirect,
    Kind::ReturnTo,
    Kind::Return,
    Kind::Drop,
    Kind::Hook,
    Kind::Hook,
    Kind::Load,
    Kind::Store,
    Kind::Store,
    Kind::Patch,
    Kind::PatchAhead,
    Kind::Access,
    Kind::Access,
];
const SLOTS: usize = KINDS.len() + 1;

/// Eight words of data in each page, in a line of their own.
const WORDS: usize = 0xe00;

/// A place for functions.
#[derive(Clone, Copy, Debug)]
struct Slot {
    kind: Kind,
    /// Its first instruction's offset in the page.
    entry: usize,
    /// After its calls it reads a word of its own page. [`Kind::PatchAhead`] has a jump behind its write.
    loads: bool,
    /// And then it goes somewhere else, or it returns.
    goes_on: bool,
    /// Where its calls return to, or 0.
    stops: [usize; 2],
}

/// A function's constants. Not all kinds use all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Function {
    number: u32,
    constant: u32,
    /// Where it goes, from the start of its own page.
    near: [i32; 2],
    /// Where it goes, or the word it changes.
    far: u64,
    /// The word it reads or the number it writes, from the start of its own page.
    word: i32,
    /// From the word at `far` to the one it reads.
    shift: i32,
    count: u8,
}

/// `xor rbx, constant`, the last instruction of [`Kind::Fall`].
fn last_of_fall(constant: u32) -> [u8; 7] {
    let [a, b, c, d] = constant.to_le_bytes();
    [0x48, 0x81, 0xf3, a, b, c, d]
}

/// The bytes from its entry on, and where they return to. [`Kind::Fall`] has a `ret` before that, too.
fn encode(slot: &Slot, f: &Function) -> (Vec<u8>, [usize; 2]) {
    let &Slot { kind, entry, loads, goes_on, .. } = slot;
    let mut b: Vec<u8> = Vec::with_capacity(72);
    let mut stops = [0; 2];
    // An instruction whose last four bytes count from its end.
    let near = |b: &mut Vec<u8>, op: &[u8], to: i32| {
        b.extend_from_slice(op);
        let end = (entry + b.len() + 4) as i32;
        b.extend_from_slice(&(to - end).to_le_bytes());
    };
    let constant = |b: &mut Vec<u8>, op: &[u8], value: &[u8]| {
        b.extend_from_slice(op);
        b.extend_from_slice(value);
    };
    // mov eax, number; rol rbx, 7; xor rbx, rax
    constant(&mut b, &[0xb8], &f.number.to_le_bytes());
    b.extend_from_slice(&[0x48, 0xc1, 0xc3, 7, 0x48, 0x31, 0xc3]);
    // lea rax, [rip]; add rbx, rax
    b.extend_from_slice(&[0x48, 0x8d, 0x05, 0, 0, 0, 0, 0x48, 0x01, 0xc3]);
    // dec ebp; js out
    b.extend_from_slice(&[0xff, 0xcd, 0x78, 0]);
    let out = b.len();
    let value = f.constant.to_le_bytes();
    let mix = |b: &mut Vec<u8>| constant(b, &[0x48, 0x81, 0xf3], &value);
    let far = |b: &mut Vec<u8>| constant(b, &[0x48, 0xb8], &f.far.to_le_bytes());
    // mov rdx, [rip + word]; add rbx, rdx
    let load = |b: &mut Vec<u8>| {
        near(b, &[0x48, 0x8b, 0x15], f.word);
        b.extend_from_slice(&[0x48, 0x01, 0xd3]);
    };
    match kind {
        Kind::Call | Kind::CallIndirect | Kind::Hook | Kind::CallTwice => {
            match kind {
                Kind::CallIndirect => {
                    far(&mut b);
                    b.extend_from_slice(&[0xff, 0xd0]);
                }
                Kind::Hook => b.extend_from_slice(&[0xcd, 0x80]),
                _ => near(&mut b, &[0xe8], f.near[0]),
            }
            stops[0] = entry + b.len();
            mix(&mut b);
            if kind == Kind::CallTwice {
                near(&mut b, &[0xe8], f.near[1]);
                stops[1] = entry + b.len();
                // add rbx, constant
                constant(&mut b, &[0x48, 0x81, 0xc3], &value);
            }
            if loads {
                load(&mut b);
            }
            if goes_on {
                near(&mut b, &[0xe9], f.near[1]);
            }
        }
        Kind::Jump => near(&mut b, &[0xe9], f.near[0]),
        Kind::Branch => {
            // test bl, 10h; jnz
            b.extend_from_slice(&[0xf6, 0xc3, 0x10]);
            near(&mut b, &[0x0f, 0x85], f.near[0]);
            near(&mut b, &[0xe9], f.near[1]);
        }
        Kind::JumpIndirect => {
            far(&mut b);
            b.extend_from_slice(&[0xff, 0xe0]);
        }
        Kind::ReturnTo => {
            far(&mut b);
            b.push(0x50);
        }
        Kind::Return => mix(&mut b),
        // add rsp, 8 * count
        Kind::Drop => b.extend_from_slice(&[0x48, 0x83, 0xc4, 8 * f.count]),
        Kind::Load => {
            load(&mut b);
            near(&mut b, &[0xe9], f.near[0]);
        }
        Kind::Store => {
            far(&mut b);
            // add [rax + 0], rbx with four bytes for the 0; mov rdx, [rax + shift]; add rbx, rdx
            b.extend_from_slice(&[0x48, 0x01, 0x98, 0, 0, 0, 0]);
            constant(&mut b, &[0x48, 0x8b, 0x90], &f.shift.to_le_bytes());
            b.extend_from_slice(&[0x48, 0x01, 0xd3]);
            near(&mut b, &[0xe9], f.near[0]);
        }
        // mov [rip + word], ebx, with a prefix that makes it 7 bytes like every other access. Then a jump, as the manual wants between a
        // write to code and that code (SDM 3A, "Handling Self- and Cross-Modifying Code").
        Kind::Patch => {
            near(&mut b, &[0x40, 0x89, 0x1d], f.word);
            b.extend_from_slice(&[0xeb, 0]);
            near(&mut b, &[0xe9], f.near[0]);
        }
        Kind::PatchAhead => {
            let behind = entry + b.len() + 7 + 2;
            near(&mut b, &[0x40, 0x89, 0x1d], behind as i32 + 3);
            // jmp to the next one, or a nop
            b.extend_from_slice(if loads { &[0xeb, 0] } else { &[0x66, 0x90] });
            mix(&mut b);
            near(&mut b, &[0xe9], f.near[0]);
        }
        Kind::Access => {
            if !loads {
                // test bl, 10h; jz
                b.extend_from_slice(&[0xf6, 0xc3, 0x10, 0x74, 3]);
            }
            b.extend_from_slice(&[0x0f, 0x01, if f.count == 1 { 0xcb } else { 0xca }]);
            mix(&mut b);
            load(&mut b);
            if goes_on {
                near(&mut b, &[0xe9], f.near[0]);
            }
        }
        Kind::Fall => {
            mix(&mut b);
            // To the `ret` before the entry.
            b[out - 1] = (-1 - out as i32) as i8 as u8;
            return (b, stops);
        }
    }
    b[out - 1] = (b.len() - out) as u8;
    b.push(0xc3);
    (b, stops)
}

// ---- what the guest's driver does, one record of four words after the other.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    /// Back to the walk that had the world changed.
    End,
    /// Of 4 and of 8 bytes: the address and the value.
    Store4,
    Store8,
    Invlpg,
    /// The type, and the descriptor's two words.
    Invpcid,
    /// The value, and how often.
    Cr3,
    /// The bits to change.
    Cr4,
    /// Which of the device's writes.
    Device,
    /// Changes RFLAGS.AC of the walk.
    FlipAc,
    /// Walks: the first function, the fuel, and the function for [`AGAIN`]. In the kernel without and with RFLAGS.AC, in user mode by
    /// `iretq` and by `sysretq`.
    Kernel,
    KernelAc,
    UserByIret,
    UserBySysret,
    Stop,
}

fn driver() -> Vec<u8> {
    let start = |a: &mut CodeAssembler| -> Result<(), IcedError> {
        let mut l: Vec<CodeLabel> = (0..=Op::Stop as usize).map(|_| a.create_label()).collect();
        let [mut next, mut hook, mut fault, mut undefined, mut system, mut kernel_done, mut done, mut bad] =
            std::array::from_fn(|_| a.create_label());
        for vector in (0..20).filter(|v| ![2, 6, 9, 14, 15].contains(v)) {
            gate(a, vector, bad, 0)?;
        }
        a.mov(eax, root(0) as u32)?;
        a.mov(cr3, rax)?;
        a.mov(rax, cr4)?;
        a.or(rax, qword_ptr(FEATURES))?;
        a.mov(cr4, rax)?;
        gate(a, 6, undefined, 0)?;
        gate(a, 14, fault, 0)?;
        gate(a, 0x80, hook, 3)?;
        wrmsr(a, 0xc000_0081, 0x18 << 48 | u64::from(KCODE) << 32)?;
        wrmsr(a, 0xc000_0084, rflags::AC | rflags::IF)?;
        a.lea(rax, qword_ptr(system))?;
        a.mov(rdx, rax)?;
        a.shr(rdx, 32)?;
        a.mov(ecx, 0xc000_0082u32)?;
        a.wrmsr()?;
        for (i, label) in l.iter().enumerate() {
            a.lea(rax, qword_ptr(*label))?;
            a.mov(qword_ptr(HANDLERS + 8 * i as u64), rax)?;
        }
        // r15: the next record. r12: where the next result goes. r13: how many faults there were.
        a.mov(r15, SCRIPT)?;
        a.mov(r12, LOG)?;
        a.xor(r13d, r13d)?;
        a.xor(ebx, ebx)?;

        a.set_label(&mut next)?;
        a.mov(rsi, r15)?;
        a.add(r15, 32)?;
        a.mov(eax, dword_ptr(rsi))?;
        a.jmp(qword_ptr(rax * 8 + HANDLERS))?;

        a.set_label(&mut hook)?;
        for r in [rax, rcx, rdx, rsi] {
            a.push(r)?;
        }
        a.jmp(next)?;
        a.set_label(&mut l[Op::End as usize])?;
        for r in [rsi, rdx, rcx, rax] {
            a.pop(r)?;
        }
        a.iretq()?;
        a.set_label(&mut l[Op::FlipAc as usize])?;
        a.xor(qword_ptr(rsp + 48), rflags::AC as i32)?;
        a.jmp(next)?;

        // The stores may be to code by another address than it runs at, so a serializing instruction follows: a write to CR2 is one
        // (SDM 3A, "Serializing Instructions"), and nobody reads that here.
        a.set_label(&mut l[Op::Store4 as usize])?;
        a.mov(rax, qword_ptr(rsi + 8))?;
        a.mov(edx, dword_ptr(rsi + 16))?;
        a.stac()?;
        a.mov(dword_ptr(rax), edx)?;
        a.clac()?;
        a.mov(cr2, rax)?;
        a.jmp(next)?;
        a.set_label(&mut l[Op::Store8 as usize])?;
        a.mov(rax, qword_ptr(rsi + 8))?;
        a.mov(rdx, qword_ptr(rsi + 16))?;
        a.stac()?;
        a.mov(qword_ptr(rax), rdx)?;
        a.clac()?;
        a.mov(cr2, rax)?;
        a.jmp(next)?;
        a.set_label(&mut l[Op::Device as usize])?;
        a.mov(eax, dword_ptr(rsi + 8))?;
        a.mov(edx, DEVICE)?;
        a.out(dx, eax)?;
        a.mov(cr2, rax)?;
        a.jmp(next)?;

        a.set_label(&mut l[Op::Invlpg as usize])?;
        a.mov(rax, qword_ptr(rsi + 8))?;
        a.invlpg(byte_ptr(rax))?;
        a.jmp(next)?;
        a.set_label(&mut l[Op::Invpcid as usize])?;
        a.mov(rax, qword_ptr(rsi + 8))?;
        a.invpcid(rax, xmmword_ptr(rsi + 16))?;
        a.jmp(next)?;
        a.set_label(&mut l[Op::Cr3 as usize])?;
        a.mov(rax, qword_ptr(rsi + 8))?;
        a.mov(ecx, dword_ptr(rsi + 16))?;
        let mut again = a.create_label();
        a.set_label(&mut again)?;
        a.mov(cr3, rax)?;
        a.dec(ecx)?;
        a.jnz(again)?;
        a.jmp(next)?;
        a.set_label(&mut l[Op::Cr4 as usize])?;
        a.mov(rax, cr4)?;
        a.xor(rax, qword_ptr(rsi + 8))?;
        a.mov(cr4, rax)?;
        a.jmp(next)?;

        // Walks. The kernel's stack for them isn't the one that interrupts from user mode start on.
        for (op, ac) in [(Op::Kernel, false), (Op::KernelAc, true)] {
            a.set_label(&mut l[op as usize])?;
            a.mov(rsp, WALK_STACK)?;
            a.lea(rax, qword_ptr(kernel_done))?;
            for _ in 0..DONES {
                a.push(rax)?;
            }
            for _ in 0..AGAIN {
                a.push(qword_ptr(rsi + 24))?;
            }
            a.mov(ebp, dword_ptr(rsi + 16))?;
            if ac {
                a.stac()?;
            }
            a.jmp(qword_ptr(rsi + 8))?;
        }
        a.set_label(&mut kernel_done)?;
        a.clac()?;
        a.set_label(&mut done)?;
        a.add(rbx, rsp)?;
        a.mov(rsp, KERNEL_STACK)?;
        a.mov(qword_ptr(r12), rbx)?;
        a.add(r12, 8)?;
        a.jmp(next)?;
        for op in [Op::UserByIret, Op::UserBySysret] {
            a.set_label(&mut l[op as usize])?;
            a.mov(eax, USER_DONE as u32)?;
            a.stac()?;
            for i in 1..=DONES {
                a.mov(qword_ptr(USER_STACK - 8 * i), rax)?;
            }
            a.mov(rax, qword_ptr(rsi + 24))?;
            for i in DONES + 1..=DONES + AGAIN {
                a.mov(qword_ptr(USER_STACK - 8 * i), rax)?;
            }
            a.clac()?;
            a.mov(ebp, dword_ptr(rsi + 16))?;
            if op == Op::UserByIret {
                a.mov(rsp, KERNEL_STACK)?;
                a.push(i32::from(UDATA))?;
                a.push((USER_STACK - 8 * (DONES + AGAIN)) as i32)?;
                a.push(2)?;
                a.push(i32::from(UCODE))?;
                a.push(qword_ptr(rsi + 8))?;
                a.iretq()?;
            } else {
                a.mov(rcx, qword_ptr(rsi + 8))?;
                a.mov(r11d, 2)?;
                a.mov(rsp, USER_STACK - 8 * (DONES + AGAIN))?;
                a.sysretq()?;
            }
        }
        a.set_label(&mut system)?;
        a.jmp(done)?;

        // A page fault is mixed into the result. An access is skipped, and all of them have 7 bytes. A function that can't be fetched is
        // left for where its caller goes on.
        a.set_label(&mut fault)?;
        a.push(rax)?;
        a.push(rcx)?;
        a.cmp(qword_ptr(rsp + 24), FRAMES as i32)?;
        a.jb(bad)?;
        a.inc(r13d)?;
        a.cmp(r13d, 1 << 20)?;
        a.ja(bad)?;
        a.mov(rax, cr2)?;
        a.rol(rbx, 9)?;
        a.xor(rbx, rax)?;
        a.add(rbx, qword_ptr(rsp + 16))?;
        let (mut fetch, mut back) = (a.create_label(), a.create_label());
        a.test(byte_ptr(rsp + 16), 0x10)?;
        a.jnz(fetch)?;
        a.mov(edx, FAULTED as u32)?;
        a.add(qword_ptr(rsp + 24), 7)?;
        a.jmp(back)?;
        a.set_label(&mut fetch)?;
        a.stac()?;
        a.mov(rcx, qword_ptr(rsp + 48))?;
        a.mov(rax, qword_ptr(rcx))?;
        a.add(rcx, 8)?;
        a.mov(qword_ptr(rsp + 24), rax)?;
        a.mov(qword_ptr(rsp + 48), rcx)?;
        a.set_label(&mut back)?;
        a.pop(rcx)?;
        a.pop(rax)?;
        a.add(rsp, 8)?;
        a.iretq()?;

        // stac and clac in user mode.
        a.set_label(&mut undefined)?;
        a.push(rax)?;
        a.mov(rax, qword_ptr(rsp + 8))?;
        a.cmp(rax, FRAMES as i32)?;
        a.jb(bad)?;
        a.inc(r13d)?;
        a.cmp(r13d, 1 << 20)?;
        a.ja(bad)?;
        a.rol(rbx, 9)?;
        a.xor(rbx, rax)?;
        a.add(qword_ptr(rsp + 8), 3)?;
        a.pop(rax)?;
        a.iretq()?;

        a.set_label(&mut bad)?;
        a.mov(ebx, 0xbad)?;
        rig::say(a, ebx)?;
        a.set_label(&mut l[Op::Stop as usize])?;
        exit(a)
    };
    let code = assemble(64, CODE, start);
    assert!(CODE + code.len() as u64 <= TABLES);
    code
}

/// What a load that faults gives.
const FAULTED: u64 = 0x5a5a;

// ---- the model

/// Numbers from a seed: SplitMix64, by Sebastiano Vigna, in the public domain.
#[derive(Clone)]
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ self.0 >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 32) as usize % n
    }
    fn percent(&mut self, p: usize) -> bool {
        self.below(100) < p
    }
    fn of<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

/// Why a walk is thrown away: at some point the architecture allows more than one thing, or it leaves the functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unclear {
    /// Old and new translations are both allowed.
    Stale,
    /// Written through another address, and nothing serialized since.
    Written,
    Astray,
}

/// How a program is set up, for all of its run.
#[derive(Clone, Copy, Debug)]
struct Setup {
    smep: bool,
    smap: bool,
    /// The kernel's own pages are global.
    global: bool,
    /// Of a hundred pages, how many are the user's.
    user: usize,
    code_cache: u32,
    /// How many bytes of [`Kind::Fall`]'s last instruction are in the next page, whichever that is.
    over: usize,
    /// Where functions go by address, and in how many pages of it.
    regions: &'static [usize],
    pages: usize,
    /// How often something happens, by [`Change`].
    often: [usize; CHANGES],
    /// Of a hundred: walks in user mode, changes with only the invalidation that they need, switches back to a process of just now,
    /// and starts with the loads of CR3 that use all numbers up.
    walks_of_user: usize,
    exact: usize,
    back: usize,
    wraps: usize,
}

/// What happens to the world. Each seed has some more often and leaves some out: a mistake about one is hidden by another that has much
/// forgotten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Remap,
    Rewrite,
    Switch,
    RemapRegion,
    Pge,
    Words,
    Ac,
    Flush,
}
const CHANGES: usize = 8;
const OFTEN: [(Change, usize); CHANGES] = [
    (Change::Remap, 34),
    (Change::Rewrite, 14),
    (Change::Switch, 19),
    (Change::RemapRegion, 10),
    (Change::Pge, 3),
    (Change::Words, 3),
    (Change::Ac, 11),
    (Change::Flush, 6),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
    Fetch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    Frame(usize),
    /// With its error code.
    Fault(u64),
}

/// The guest's memory and registers, as far as they matter, and what a CPU may have cached.
#[derive(Clone)]
struct World {
    functions: Vec<[Function; SLOTS]>,
    /// The constant whose last bytes a page begins with: what is there of the instruction that begins in the page before.
    heads: Vec<u32>,
    words: Vec<[u64; 8]>,
    /// By [`page_table`].
    tables: Vec<[u64; PAGES]>,
    /// By process and region, the shared one's under process 0.
    directories: [[u64; REGIONS.len()]; SPACES],
    space: usize,
    /// An index in [`PCIDS`].
    pcid: usize,
    pge: bool,
    ac: bool,
    user: bool,
    rbx: u64,
    /// By PCID, with the global ones last, region and page: every entry that a TLB may have. The last place is for large pages.
    cached: Vec<Vec<u64>>,
    /// The directory entries that may be cached, by PCID and region (SDM 5.10.3).
    upper: Vec<Vec<u64>>,
    /// The processes, a bit each, whose tables above those may be cached for a PCID.
    roots: [u8; PCIDS.len()],
    /// Code that was written, and the page number it was written through, since the last serializing instruction.
    written: Vec<(usize, u64)>,
}

impl World {
    fn region(va: u64) -> Option<(usize, usize)> {
        let region = REGIONS.iter().position(|r| *r == va & !0x1f_ffff)?;
        Some((region, (va >> 12) as usize % 512))
    }

    fn cached_at(pcid: usize, region: usize, page: usize) -> usize {
        (pcid * REGIONS.len() + region) * (PAGES + 1) + page
    }

    fn directory(&self, space: usize, region: usize) -> u64 {
        self.directories[if region == SHARED { 0 } else { space }][region]
    }

    /// The page's entry that a walk through `directory` finds, one of a large page in the form of a small one's.
    fn leaf(&self, directory: u64, page: usize) -> u64 {
        if directory & LARGE_PAGE != 0 {
            return Self::piece(directory, page);
        }
        let table = ((directory & FRAME) - table_page(LEAVES)) / PAGE;
        self.tables[table as usize].get(page).copied().unwrap_or(0)
    }

    fn piece(directory: u64, page: usize) -> u64 {
        (directory & !LARGE_PAGE) + page as u64 * PAGE
    }

    /// The directory entries that a walk may go through now.
    fn directories_for(&self, pcid: usize, region: usize) -> Vec<u64> {
        let mut all = self.upper[pcid * REGIONS.len() + region].clone();
        for space in (0..SPACES).filter(|s| self.roots[pcid] & 1 << s != 0) {
            add(&mut all, self.directory(space, region));
        }
        all
    }

    /// Everything that can be cached now is: a CPU may do so for any address, used or not (SDM 5.10.2.3 and 5.10.3.1).
    fn soak(&mut self) {
        for region in 0..REGIONS.len() {
            for directory in self.directories_for(self.pcid, region) {
                add(&mut self.upper[self.pcid * REGIONS.len() + region], directory);
                let large = directory & LARGE_PAGE != 0;
                for page in if large { PAGES..PAGES + 1 } else { 0..PAGES } {
                    let entry = if large { directory } else { self.leaf(directory, page) } & !(ACCESSED | DIRTY);
                    // No entry is made from one that isn't present (SDM 5.10.2.3).
                    if entry & PRESENT != 0 {
                        let whose = if entry & GLOBAL != 0 && self.pge { PCIDS.len() } else { self.pcid };
                        add(&mut self.cached[Self::cached_at(whose, region, page)], entry);
                    }
                }
            }
        }
    }

    /// Where `va` leads, if every CPU agrees about that.
    fn translate(&self, setup: &Setup, va: u64, access: Access, user: bool, ac: bool) -> Result<Found, Unclear> {
        let Some((region, page)) = Self::region(va) else {
            return Ok(Found::Fault(Self::code(access, user, false)));
        };
        let mut found = None;
        let mut agree = |entry: u64| {
            let one = Self::outcome(setup, entry, access, user, ac);
            *found.get_or_insert(one) == one
        };
        for whose in [self.pcid, PCIDS.len()] {
            let small = if page < PAGES { &self.cached[Self::cached_at(whose, region, page)][..] } else { &[] };
            let large = &self.cached[Self::cached_at(whose, region, PAGES)];
            if !small.iter().copied().chain(large.iter().map(|e| Self::piece(*e, page))).all(&mut agree) {
                return Err(Unclear::Stale);
            }
        }
        if !self.directories_for(self.pcid, region).into_iter().all(|d| agree(self.leaf(d, page))) {
            return Err(Unclear::Stale);
        }
        match found {
            Some(Found::Frame(n)) if n >= ALL_FRAMES => Err(Unclear::Astray),
            Some(found) => Ok(found),
            None => unreachable!("its own process's directory is always there"),
        }
    }

    /// SDM 3A 5.6.1, and 5.7 for the error code.
    fn outcome(setup: &Setup, entry: u64, access: Access, user: bool, ac: bool) -> Found {
        let of_user = entry & USER != 0;
        let allowed = match access {
            _ if user && !of_user => false,
            Access::Fetch => entry & NO_EXECUTE == 0 && (user || !(of_user && setup.smep)),
            _ if !user && of_user && setup.smap && !ac => false,
            Access::Read => true,
            // CR0.WP is on.
            Access::Write => entry & WRITABLE != 0,
        };
        if entry & PRESENT != 0 && allowed {
            // One beyond the functions' pages is refused where it is used.
            return Found::Frame(((entry & FRAME) - FRAMES) as usize / 4096);
        }
        Found::Fault(Self::code(access, user, entry & PRESENT != 0))
    }

    fn code(access: Access, user: bool, present: bool) -> u64 {
        u64::from(present) | u64::from(access == Access::Write) << 1 | u64::from(user) << 2 | u64::from(access == Access::Fetch) << 4
    }

    // ---- SDM 3A 5.10.4.1, each with no more than it says must go.

    fn forget_local(&mut self, pcid: usize) {
        for region in 0..REGIONS.len() {
            for page in 0..=PAGES {
                self.cached[Self::cached_at(pcid, region, page)].clear();
            }
        }
        self.forget_upper(pcid);
    }

    fn forget_upper(&mut self, pcid: usize) {
        for region in 0..REGIONS.len() {
            self.upper[pcid * REGIONS.len() + region].clear();
        }
        self.roots[pcid] = if pcid == self.pcid { 1 << self.space } else { 0 };
    }

    /// The current PCID's entries for the page, global ones, and everything that this PCID has of upper tables.
    fn invlpg(&mut self, va: u64) {
        if let Some((region, page)) = Self::region(va) {
            for whose in [self.pcid, PCIDS.len()] {
                self.cached[Self::cached_at(whose, region, page.min(PAGES))].clear();
                self.cached[Self::cached_at(whose, region, PAGES)].clear();
            }
        }
        self.forget_upper(self.pcid);
        self.soak();
    }

    fn invpcid(&mut self, kind: u64, pcid: usize, va: u64) {
        match kind {
            // Not global ones. That it drops anything of upper tables isn't relied on.
            0 => {
                if let Some((region, page)) = Self::region(va) {
                    self.cached[Self::cached_at(pcid, region, page.min(PAGES))].clear();
                    self.cached[Self::cached_at(pcid, region, PAGES)].clear();
                }
            }
            1 => self.forget_local(pcid),
            _ => {
                (0..PCIDS.len()).for_each(|p| self.forget_local(p));
                if kind == 2 {
                    self.forget_global();
                }
            }
        }
        self.soak();
    }

    fn forget_global(&mut self) {
        let first = Self::cached_at(PCIDS.len(), 0, 0);
        self.cached[first..].iter_mut().for_each(Vec::clear);
    }

    fn load_cr3(&mut self, pcid: usize, space: usize, keep: bool) {
        (self.pcid, self.space) = (pcid, space);
        if keep {
            self.roots[pcid] |= 1 << space;
        } else {
            self.forget_local(pcid);
        }
        self.soak();
    }

    fn change_pge(&mut self) {
        self.pge = !self.pge;
        self.invpcid(2, 0, 0);
    }
}

fn add(to: &mut Vec<u64>, entry: u64) {
    if !to.contains(&entry) {
        to.push(entry);
    }
}

// ---- the program

/// A walk's start.
#[derive(Clone, Copy, Debug)]
struct Start {
    entry: u64,
    again: u64,
    fuel: u32,
    op: Op,
}

#[derive(Default)]
struct Program {
    script: Vec<[u64; 4]>,
    writes: Vec<(u64, Vec<u8>)>,
    /// What each walk should come to.
    results: Vec<u64>,
    /// What happened, when somebody asked for it, and with how many results.
    trace: Vec<(usize, String)>,
    /// How many functions were run, and how many page faults there were.
    visits: u64,
    faults: u64,
    /// How many instructions went on in the next page.
    across: u64,
    /// Walks through ten functions or more.
    long: u64,
    /// Walks thrown away.
    thrown: u64,
}

struct Maker {
    random: Random,
    setup: Setup,
    slots: [Slot; SLOTS],
    world: World,
    program: Program,
    traced: bool,
    /// The walk that is made: the return addresses, the fuel, and pages it was in lately.
    returns: Vec<u64>,
    /// How many of the last return addresses are gone.
    dropped: u64,
    fuel: i32,
    lately: Vec<u64>,
    /// The PCIDs before this one.
    pcids: Vec<usize>,
    /// The frame that was written last.
    wrote: Option<usize>,
}

macro_rules! trace {
    ($maker:expr, $($what:tt)*) => {
        if $maker.traced {
            let line = format!($($what)*);
            $maker.program.trace.push(($maker.program.results.len(), line));
        }
    };
}

/// The world it starts with, the program, and the world at its end.
struct Made {
    setup: Setup,
    slots: [Slot; SLOTS],
    before: World,
    program: Program,
    after: World,
}

fn make(seed: u64, walks: usize, traced: bool) -> Made {
    let mut random = Random(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
    let smep = random.percent(20);
    let setup = Setup {
        smep,
        // With SMEP the kernel runs none of those.
        user: random.of(if smep { &[50, 50, 80] } else { &[60, 80, 95, 95] }),
        smap: random.percent(80),
        global: random.percent(50),
        // 64 KiB is the smallest there is: 16 regions of 4 KiB.
        code_cache: random.of(&[64 << 10, 64 << 10, 128 << 10, 256 << 10, 8 << 20, 8 << 20]),
        over: random.of(&[0, 0, 1, 2, 3, 4, 5, 6]),
        regions: random.of(&[&WITH_CODE[..], &[0, 1], &[0, 1], &[0, 1, LARGE], &[0, 2, SHARED]]),
        pages: random.of(&[PAGES, PAGES, 4]),
        often: OFTEN.map(|(_, often)| often * random.of(&[0, 1, 1, 1, 4])),
        walks_of_user: random.of(&[20, 50, 85]),
        exact: random.of(&[30, 62, 95]),
        back: random.of(&[10, 50, 80]),
        wraps: random.of(&[0, 0, 1, 8]),
    };
    let mut kinds = KINDS;
    // Those that write code have a lot forgotten, and those that lose return addresses hide what a return does: not every seed has them.
    for kind in &mut kinds {
        if matches!(kind, Kind::Patch | Kind::PatchAhead | Kind::Drop | Kind::ReturnTo) && random.percent(40) {
            *kind = random.of(&[Kind::Call, Kind::CallIndirect, Kind::JumpIndirect, Kind::Return, Kind::Load]);
        }
    }
    for i in (1..kinds.len()).rev() {
        kinds.swap(i, random.below(i + 1));
    }
    let slots = std::array::from_fn(|i| {
        let mut slot = Slot { kind: Kind::Fall, entry: 0, loads: random.percent(60), goes_on: random.percent(60), stops: [0; 2] };
        if let Some(kind) = kinds.get(i) {
            (slot.kind, slot.entry) = (*kind, if i == 0 { setup.over } else { i * 0xb8 + i % 5 * 3 });
            // A call comes back from most of those at once, in another mode.
            slot.goes_on &= *kind != Kind::Access || random.percent(50);
        } else {
            slot.entry = 4096 + setup.over - encode(&slot, &Function::default()).0.len();
        }
        slot.stops = encode(&slot, &Function::default()).1;
        slot
    });
    let world = World {
        functions: vec![[Function::default(); SLOTS]; CODE_FRAMES],
        heads: (0..CODE_FRAMES).map(|_| random.next() as u32).collect(),
        words: (0..ALL_FRAMES).map(|_| std::array::from_fn(|_| random.next())).collect(),
        tables: vec![[0; PAGES]; PAGE_TABLES],
        directories: [[0; REGIONS.len()]; SPACES],
        space: 0,
        pcid: 0,
        pge: true,
        ac: false,
        user: false,
        rbx: 0,
        cached: vec![Vec::new(); (PCIDS.len() + 1) * REGIONS.len() * (PAGES + 1)],
        upper: vec![Vec::new(); PCIDS.len() * REGIONS.len()],
        roots: [0; PCIDS.len()],
        written: Vec::new(),
    };
    let program = Program::default();
    let mut m = Maker {
        random,
        setup,
        slots,
        world,
        program,
        traced,
        returns: Vec::new(),
        dropped: 0,
        fuel: 0,
        lately: Vec::new(),
        pcids: Vec::new(),
        wrote: None,
    };
    for frame in 0..CODE_FRAMES {
        for slot in 0..SLOTS {
            m.world.functions[frame][slot] = m.function(slot);
        }
    }
    for space in 0..SPACES {
        for region in 0..REGIONS.len() {
            for other in [false, true] {
                for page in 0..PAGES {
                    // Processes have most pages in common, as forked ones do: they run the same blocks, which go on to others.
                    let first = m.world.tables[page_table(0, region, other)][page];
                    let same = space != 0 && m.random.percent(75);
                    m.world.tables[page_table(space, region, other)][page] = if same { first } else { m.page_entry(region) };
                }
            }
            m.world.directories[space][region] = m.directory_entry(space, region);
        }
    }
    m.world.load_cr3(0, 0, false);
    let before = m.world.clone();
    m.run(walks);
    Made { setup, slots, before, program: m.program, after: m.world }
}

impl Maker {
    // ---- parts at random

    /// Where a function starts, from its page's start.
    fn entry(&mut self) -> i32 {
        // The one that goes on in the middle of an instruction more often than the others.
        let last = self.setup.over > 0 && self.random.percent(10);
        let slot = if last { SLOTS - 1 } else { self.random.below(SLOTS) };
        self.slots[slot].entry as i32
    }

    fn page_nearby(&mut self) -> i32 {
        self.random.of(&[0, 0, 0, 1, 1, 1, -1, -1, -1, 2, -2]) * 4096
    }

    fn address(&mut self) -> u64 {
        let region = self.random.of(self.setup.regions);
        (REGIONS[region] + self.random.below(self.setup.pages) as u64 * PAGE).wrapping_add(self.entry() as u64)
    }

    fn word(&mut self) -> i32 {
        (WORDS + 8 * self.random.below(8)) as i32
    }

    fn function(&mut self, slot: usize) -> Function {
        let near = std::array::from_fn(|_| {
            let elsewhere = if self.random.percent(6) { self.random.of(&[16 << 20, -(16 << 20), 256 << 20]) } else { 0 };
            self.page_nearby() + self.entry() + elsewhere
        });
        let kind = self.slots[slot].kind;
        let word = match kind {
            // The number is behind the first byte.
            Kind::Patch => self.page_nearby() + self.entry() + 1,
            Kind::Load => self.page_nearby() + self.word(),
            _ => self.word(),
        };
        let far = if kind == Kind::Store {
            REGIONS[DATA] + (self.random.below(self.setup.pages) * 4096) as u64 + self.word() as u64
        } else {
            self.address()
        };
        Function {
            number: self.random.next() as u32,
            constant: self.random.next() as u32,
            near,
            far,
            word,
            shift: self.random.of(&[0, 0, 0, 4096, -4096, 8192]),
            count: 1 + self.random.below(2) as u8,
        }
    }

    /// A page table's entry.
    fn page_entry(&mut self, region: usize) -> u64 {
        let r = &mut self.random;
        let frame = if region == DATA { CODE_FRAMES + r.below(ALL_FRAMES - CODE_FRAMES) } else { r.below(CODE_FRAMES) };
        let entry = FRAMES + frame as u64 * PAGE;
        entry | Self::flags(r, self.setup.user, region) | if r.percent(96) { PRESENT } else { 0 }
    }

    fn flags(r: &mut Random, user: usize, region: usize) -> u64 {
        let shared = region == SHARED;
        let mut flags = 0;
        for (flag, percent) in [
            (WRITABLE, 85),
            (USER, if shared { user / 3 } else { user }),
            (GLOBAL, if shared { 70 } else { 20 }),
            (NO_EXECUTE, 2),
            (ACCESSED, 80),
            (DIRTY, 70),
        ] {
            flags |= if r.percent(percent) { flag } else { 0 };
        }
        flags
    }

    /// A page directory's: one of the region's two tables, or a large page.
    fn directory_entry(&mut self, space: usize, region: usize) -> u64 {
        if matches!(region, LARGE | DATA) && self.random.percent(50) {
            return FRAMES | LARGE_PAGE | PRESENT | Self::flags(&mut self.random, self.setup.user, region);
        }
        let table = page_table(space, region, self.random.percent(50));
        // Accessed or not: a walk may write here too.
        table_page(LEAVES + table) | PRESENT | WRITABLE | USER | if self.random.percent(80) { ACCESSED } else { 0 }
    }

    // ---- what the driver does

    fn emit(&mut self, op: Op, words: [u64; 3]) {
        self.program.script.push([op as u64, words[0], words[1], words[2]]);
    }

    fn invlpg(&mut self, va: u64) {
        trace!(self, "invlpg {va:x}");
        self.emit(Op::Invlpg, [va, 0, 0]);
        self.world.invlpg(va);
    }

    fn invpcid(&mut self, kind: u64, pcid: usize, va: u64) {
        trace!(self, "invpcid type {kind}, pcid {:x}, {va:x}", PCIDS[pcid]);
        self.emit(Op::Invpcid, [kind, PCIDS[pcid], va]);
        self.world.invpcid(kind, pcid, va);
    }

    fn load_cr3(&mut self, pcid: usize, space: usize, keep: bool, times: u64) {
        trace!(self, "cr3: process {space}, pcid {:x}{}, {times} times", PCIDS[pcid], if keep { ", keeping its entries" } else { "" });
        self.emit(Op::Cr3, [root(space) | PCIDS[pcid] | u64::from(keep) << 63, times, 0]);
        self.world.load_cr3(pcid, space, keep);
    }

    fn change_pge(&mut self) {
        trace!(self, "cr4.pge: {}", !self.world.pge);
        self.emit(Op::Cr4, [cr4::PGE, 0, 0]);
        self.world.change_pge();
    }

    fn flush_all(&mut self) {
        self.change_pge();
        self.change_pge();
    }

    /// Drops what may be stale of some pages of a region, or something else, or nothing.
    fn invalidate(&mut self, region: usize, pages: std::ops::Range<usize>) {
        let va = |page: usize| REGIONS[region] + page as u64 * PAGE;
        match self.random.below(100) {
            n if n < self.setup.exact => {
                for page in pages.clone() {
                    self.invlpg(va(page));
                }
                // The other PCIDs that may have been used with it. Global entries went above.
                let others = self.random.percent(60);
                let current = self.world.pcid;
                for pcid in (0..PCIDS.len()).filter(|p| others && *p != current) {
                    if pages.len() > 1 {
                        if self.world.roots[pcid] != 0 {
                            self.invpcid(1, pcid, 0);
                        }
                    } else if !self.world.cached[World::cached_at(pcid, region, pages.start.min(PAGES))].is_empty() {
                        self.invpcid(0, pcid, va(pages.start));
                    }
                }
            }
            99 => {}
            _ => self.flush_something(),
        }
    }

    fn flush_something(&mut self) {
        let any = self.random.below(PCIDS.len());
        match self.random.below(10) {
            0 => self.load_cr3(self.world.pcid, self.world.space, false, 1),
            1 | 2 => self.invpcid(1, self.world.pcid, 0),
            3 => self.invpcid(1, any, 0),
            4 => self.invpcid(2, 0, 0),
            5..8 => self.invpcid(3, 0, 0),
            8 => self.flush_all(),
            _ => {
                let va = self.address();
                self.invpcid(0, any, va);
            }
        }
    }

    /// Another process, often one whose PCID still has entries.
    fn switch(&mut self) {
        // Often back to one of the last ones, whose entries are still there.
        let back = self.random.percent(self.setup.back) && !self.pcids.is_empty();
        let pcid = if back { self.random.of(&self.pcids.clone()) } else { self.random.below(PCIDS.len()) };
        self.pcids.retain(|p| *p != self.world.pcid);
        self.pcids.push(self.world.pcid);
        if self.pcids.len() > 3 {
            self.pcids.remove(0);
        }
        let home = pcid % SPACES;
        let space = if self.random.percent(90) { home } else { self.random.below(SPACES) };
        // Tables of another process under this PCID: it has to be emptied for that (SDM 5.10.4.2), most often.
        let same = self.world.roots[pcid] & !(1 << space) == 0;
        let keep = self.random.percent(if same { 65 } else { 5 });
        let (left, its) = (self.world.pcid, self.world.space);
        self.load_cr3(pcid, space, keep, 1);
        // There and back: the one that was left has a page changed meanwhile, and finds the rest of its entries again.
        if pcid != left && self.random.percent(25) {
            self.remap(Some(its));
            self.load_cr3(left, its, true, 1);
        }
    }

    /// Maps a page to another frame, or not at all, or gives it other rights.
    fn remap(&mut self, space: Option<usize>) {
        let near = self.random.percent(75) && !self.lately.is_empty();
        let place = if near { World::region(self.random.of(&self.lately.clone())) } else { None };
        let place = place.filter(|(_, page)| *page < PAGES);
        let any = (self.random.below(REGIONS.len()), self.random.below(PAGES));
        let (region, page) = place.unwrap_or(any);
        let any = match self.random.below(100) {
            // One that was here just now and may come back.
            0..25 if !self.pcids.is_empty() => self.random.of(&self.pcids.clone()) % SPACES,
            25..35 => self.random.below(SPACES),
            _ => self.world.space,
        };
        let space = space.unwrap_or(any);
        let directory = self.world.directory(space, region);
        let table = if directory & LARGE_PAGE != 0 || self.random.percent(5) {
            page_table(space, region, self.random.percent(50))
        } else {
            ((directory & FRAME) - table_page(LEAVES)) as usize / 4096
        };
        let old = self.world.tables[table][page];
        let mut entry = self.page_entry(region);
        match self.random.below(100) {
            // The same frame, with other rights.
            0..10 => entry = entry & !FRAME | old & FRAME,
            // What another process has there.
            10..40 => {
                let other = self.random.below(SPACES);
                entry = self.world.tables[page_table(other, region, table % 2 == 1)][page];
            }
            _ => {}
        }
        trace!(self, "process {space}: {:x} from {old:x} to {entry:x}, table {table}", REGIONS[region] + page as u64 * PAGE);
        self.emit(Op::Store8, [table_page(LEAVES + table) + 8 * page as u64, entry, 0]);
        self.world.tables[table][page] = entry;
        self.world.soak();
        // Nothing has to be invalidated when it wasn't present (SDM 5.10.4.3).
        if old & PRESENT != 0 || self.random.percent(20) {
            self.invalidate(region, page..page + 1);
        }
    }

    /// Another page table for a whole region, or a large page in its place.
    fn remap_region(&mut self) {
        let region = if self.random.percent(70) { self.random.of(&[LARGE, DATA]) } else { self.random.below(REGIONS.len()) };
        let space = if region == SHARED { 0 } else { self.world.space };
        let old = self.world.directory(space, region);
        let entry = self.directory_entry(space, region);
        trace!(self, "process {space}: directory entry for {:x} from {old:x} to {entry:x}", REGIONS[region]);
        self.emit(Op::Store8, [directory_entry(space, region), entry, 0]);
        self.world.directories[space][region] = entry;
        self.world.soak();
        // A large page's entries all go with one INVLPG, and those that a table's pages had one by one (SDM 5.10.4.2).
        let pages = if old & LARGE_PAGE != 0 { self.random.below(PAGES) } else { 0 };
        self.invalidate(region, if old & LARGE_PAGE != 0 { pages..pages + 1 } else { 0..PAGES });
    }

    /// Writes other constants into a function, or two that lie on both sides of a page's end.
    fn rewrite(&mut self) {
        let near = self.random.percent(75) && !self.lately.is_empty();
        let place = if near { Some(self.random.of(&self.lately.clone())) } else { None };
        let place = place.and_then(|va| self.world.translate(&self.setup, va, Access::Read, false, true).ok());
        // The one that was written last, often: it had no code then, perhaps, and by now it has.
        let again = if self.random.percent(35) { self.wrote } else { None };
        let frame = match (again, place) {
            (Some(n), _) => n,
            (_, Some(Found::Frame(n))) if n < CODE_FRAMES => n,
            _ => self.random.below(CODE_FRAMES),
        };
        self.wrote = Some(frame);
        if self.random.percent(15) && frame + 1 < CODE_FRAMES {
            return self.rewrite_over_the_end(frame);
        }
        let old = self.image(frame);
        // One function, or all, or what is here of the one in the page before.
        let head = self.setup.over > 0 && self.random.percent(30);
        if head {
            self.world.heads[frame] = self.random.next() as u32;
            trace!(self, "frame {frame} begins with the end of {:x}", self.world.heads[frame]);
        }
        let one = self.random.below(SLOTS);
        let slots = match self.random.percent(30) {
            _ if head => 0..0,
            true => 0..SLOTS,
            false => one..one + 1,
        };
        for slot in slots {
            let mut new = self.function(slot);
            if self.random.percent(50) {
                new = Function { number: new.number, constant: new.constant, ..self.world.functions[frame][slot] };
            }
            trace!(self, "frame {frame}, function {slot}: {new:x?}");
            self.world.functions[frame][slot] = new;
        }
        let image = self.image(frame);
        let differs = |i: &usize| old[*i] != image[*i];
        let (Some(first), Some(last)) = ((0..4096).find(differs), (0..4096).rev().find(differs)) else { return };
        if self.random.percent(35) {
            return self.device(frame as u64 * PAGE + first as u64, image[first..=last].to_vec());
        }
        let base = self.alias(frame);
        for at in (first..=last).step_by(4) {
            let at = at.min(4092);
            if old[at..at + 4] == image[at..at + 4] {
                continue;
            }
            trace!(self, "stores 4 bytes to {:x}", base + at as u64);
            let bytes = image[at..at + 4].try_into().expect("four bytes");
            self.emit(Op::Store4, [base + at as u64, u32::from_le_bytes(bytes).into(), 0]);
        }
    }

    /// The last function of a page ends with a constant, some of it perhaps in the next, whose first function begins `mov eax, number`. One
    /// write changes the last three bytes of the one page and the first five of the other.
    fn rewrite_over_the_end(&mut self, frame: usize) {
        let (last, first) = (SLOTS - 1, 0);
        let over = self.setup.over;
        // Two pages side by side in memory, or by their addresses.
        let mut second = frame + 1;
        let mut at = FRAMES + frame as u64 * PAGE;
        let device = self.random.percent(40);
        if !device && self.random.percent(70) {
            let found = (0..WITH_CODE.len() * PAGES).find_map(|i| {
                let va = REGIONS[WITH_CODE[i % WITH_CODE.len()]] + (i / WITH_CODE.len()) as u64 * PAGE;
                let to = |va| match self.world.translate(&self.setup, va, Access::Write, false, true) {
                    Ok(Found::Frame(n)) if n < CODE_FRAMES => Some(n),
                    _ => None,
                };
                (to(va) == Some(frame)).then(|| to(va + PAGE)).flatten().map(|second| (va, second))
            });
            (at, second) = found.unwrap_or((at, second));
        }
        // Other values for the bytes that it reaches.
        let mut other = |old: &mut u32, reached: u32| *old = *old & !reached | self.random.next() as u32 & reached;
        let lowest = |bytes: usize| ((1u64 << (8 * bytes.min(4))) - 1) as u32;
        other(&mut self.world.functions[frame][last].constant, if over == 0 { !0xff } else { !0 });
        other(&mut self.world.heads[second], lowest(9 - over));
        other(&mut self.world.functions[second][first].number, lowest(4usize.saturating_sub(over)));
        let mut bytes = [0; 8];
        bytes[..3].copy_from_slice(&self.image(frame)[4093..]);
        bytes[3..].copy_from_slice(&self.image(second)[..5]);
        trace!(self, "frame {frame}'s end and frame {second}'s start, through {at:x}: {bytes:x?}");
        if device {
            self.device(at - FRAMES + 4093, bytes.to_vec());
        } else {
            self.emit(Op::Store8, [at + 4093, u64::from_le_bytes(bytes), 0]);
        }
    }

    /// An address to write a frame at: one of the changing ones when there is a clear one, or the kernel's own.
    fn alias(&mut self, frame: usize) -> u64 {
        for _ in 0..if self.random.percent(60) { 20 } else { 0 } {
            let va = self.address() & !(PAGE - 1);
            if self.world.translate(&self.setup, va, Access::Write, false, true) == Ok(Found::Frame(frame)) {
                return va;
            }
        }
        FRAMES + frame as u64 * PAGE
    }

    /// From the first frame on.
    fn device(&mut self, at: u64, bytes: Vec<u8>) {
        trace!(self, "a device writes {} bytes to frame {} at {:x}", bytes.len(), at / PAGE, at % PAGE);
        self.emit(Op::Device, [self.program.writes.len() as u64, 0, 0]);
        self.program.writes.push((FRAMES + at, bytes));
    }

    fn write_words(&mut self) {
        let frame = self.random.below(ALL_FRAMES);
        let words = std::array::from_fn(|_| self.random.next());
        self.world.words[frame] = words;
        self.device(frame as u64 * PAGE + WORDS as u64, words.iter().flat_map(|w| w.to_le_bytes()).collect());
    }

    /// One thing that happens. `walking`: in the middle of a walk.
    fn change(&mut self, walking: bool) {
        let mut n = self.random.below(self.setup.often.iter().sum::<usize>().max(1));
        let found = OFTEN.iter().zip(&self.setup.often).find(|(_, often)| {
            let this = n < **often;
            n = n.saturating_sub(**often);
            this
        });
        match found.map_or(Change::Remap, |((change, _), _)| *change) {
            Change::Remap => self.remap(None),
            Change::Rewrite => self.rewrite(),
            Change::Switch => self.switch(),
            Change::RemapRegion => self.remap_region(),
            Change::Pge => self.change_pge(),
            Change::Words => self.write_words(),
            Change::Ac if walking && !self.world.user => {
                trace!(self, "rflags.ac: {}", !self.world.ac);
                self.emit(Op::FlipAc, [0; 3]);
                self.world.ac = !self.world.ac;
            }
            Change::Ac => {}
            Change::Flush => self.flush_something(),
        }
    }

    // ---- walks

    fn run(&mut self, walks: usize) {
        let mut starts: Vec<Start> = (0..6).map(|_| self.start()).collect();
        while self.program.results.len() < walks && self.program.script.len() < ((SCRIPT_END - SCRIPT) / 32) as usize - 2000 {
            for _ in 0..self.random.of(&[0, 1, 1, 2, 3]) {
                self.change(false);
            }
            let n = self.random.below(starts.len());
            if self.random.percent(15) {
                starts[n] = self.start();
            }
            let mut start = starts[n];
            if self.random.percent(self.setup.wraps) {
                // Every number that a PCID's entries can go under is used up (there are 2,047), and they start over: a few less than all,
                // to come back to one that had entries. A flush of everything starts them over too, so there were not many.
                let times = 2047 - self.random.of(&[0, 1, 2, 4, 8, 16, 32]);
                self.load_cr3(self.world.pcid, self.world.space, false, times);
            }
            if self.random.below(200) == 0 {
                start = self.deep(start);
            }
            // More than once, for links.
            for _ in 0..self.random.of(&[1, 1, 2, 3, 5]) {
                if !self.attempt(start) {
                    break;
                }
            }
        }
        self.emit(Op::Stop, [0; 3]);
    }

    fn start(&mut self) -> Start {
        let user = self.random.percent(self.setup.walks_of_user);
        let op = self.random.of(if user { &[Op::UserByIret, Op::UserBySysret] } else { &[Op::Kernel, Op::KernelAc] });
        let mut places = [0; 2];
        // Where the page is that was written last, if it is anywhere.
        let written = self.wrote.filter(|_| self.random.percent(50)).and_then(|frame| {
            let pages = self.setup.regions.iter().flat_map(|r| (0..PAGES as u64).map(|p| REGIONS[*r] + p * PAGE));
            let to = |va: &u64| self.world.translate(&self.setup, *va, Access::Fetch, user, false) == Ok(Found::Frame(frame));
            pages.into_iter().find(to)
        });
        for place in &mut places {
            // One that can be fetched, if that is soon found.
            for _ in 0..20 {
                *place = self.address();
                if let Some(page) = written {
                    *place = page + *place % PAGE;
                }
                if matches!(self.world.translate(&self.setup, *place, Access::Fetch, user, false), Ok(Found::Frame(_))) {
                    break;
                }
            }
        }
        // `sysretq` to an address that isn't the user's isn't what this is about.
        if user && places[0] >> 63 != 0 {
            places[0] = REGIONS[0] + places[0] % (PAGES as u64 * PAGE);
        }
        Start { entry: places[0], again: places[1], fuel: self.random.of(&[10, 20, 30, 45, 60]), op }
    }

    /// A function that calls itself more often than the host's stack holds return addresses (8,192).
    fn deep(&mut self, start: Start) -> Start {
        let user = matches!(start.op, Op::UserByIret | Op::UserBySysret);
        let slot = self.slots.iter().position(|s| s.kind == Kind::Call).expect("there is one");
        let entry = start.entry & !(PAGE - 1) | self.slots[slot].entry as u64;
        if let Ok(Found::Frame(frame)) = self.world.translate(&self.setup, entry, Access::Fetch, user, false)
            && frame < CODE_FRAMES
        {
            self.world.functions[frame][slot].near[0] = self.slots[slot].entry as i32;
            trace!(self, "frame {frame}, function {slot} calls itself");
            let image = self.image(frame);
            self.device(frame as u64 * PAGE, image[..WORDS].to_vec());
        }
        Start { entry, fuel: 9000, ..start }
    }

    /// Makes a walk, with what happens on its way. False when it had to be left out.
    fn attempt(&mut self, start: Start) -> bool {
        for round in 0..12 {
            if round == 8 {
                // Whatever is stale by now goes.
                self.flush_all();
            }
            let world = self.world.clone();
            let p = &self.program;
            let (script, writes, trace) = (p.script.len(), p.writes.len(), p.trace.len());
            let (visits, faults, across) = (p.visits, p.faults, p.across);
            let went = self.walk(start);
            if went.is_ok() {
                return true;
            }
            self.world = world;
            let p = &mut self.program;
            p.script.truncate(script);
            p.writes.truncate(writes);
            p.trace.truncate(trace);
            (p.visits, p.faults, p.across) = (visits, faults, across);
            p.thrown += 1;
        }
        false
    }

    fn walk(&mut self, start: Start) -> Result<(), Unclear> {
        trace!(self, "walk {start:x?}");
        self.emit(start.op, [start.entry, start.fuel.into(), start.again]);
        self.world.user = matches!(start.op, Op::UserByIret | Op::UserBySysret);
        self.world.ac = start.op == Op::KernelAc;
        self.fuel = start.fuel as i32;
        self.returns.clear();
        self.returns.extend([start.again; AGAIN as usize]);
        self.dropped = 0;
        self.world.written.clear();
        let visits = self.program.visits;
        let mut pc = start.entry;
        while pc != DONE {
            pc = match self.fetch(pc)? {
                Some(frame) => self.step(pc, frame)?,
                None => self.pop()?,
            };
        }
        let top = if self.world.user { USER_STACK } else { WALK_STACK };
        self.world.rbx = self.world.rbx.wrapping_add(top - 8 * (DONES - self.dropped));
        (self.world.user, self.world.ac) = (false, false);
        trace!(self, "gives {:x}", self.world.rbx);
        self.program.results.push(self.world.rbx);
        self.program.long += u64::from(self.program.visits - visits >= 10);
        Ok(())
    }

    /// The frame that the code at `pc` is in, or `None` after a page fault.
    fn fetch(&mut self, pc: u64) -> Result<Option<usize>, Unclear> {
        match self.world.translate(&self.setup, pc, Access::Fetch, self.world.user, self.world.ac)? {
            Found::Fault(code) => {
                trace!(self, "  {pc:x}: can't be fetched: {code:x}");
                self.fault(pc, code);
                Ok(None)
            }
            Found::Frame(frame) if frame < CODE_FRAMES => {
                // The manual promises the new bytes without a serializing instruction only at the address they were written
                // through (SDM 3A, "Self-Modifying Code").
                if self.world.written.iter().any(|(f, page)| *f == frame && *page != pc / PAGE) {
                    return Err(Unclear::Written);
                }
                Ok(Some(frame))
            }
            Found::Frame(_) => Err(Unclear::Astray),
        }
    }

    fn pop(&mut self) -> Result<u64, Unclear> {
        if let Some(to) = self.returns.pop() {
            return Ok(to);
        }
        self.dropped += 1;
        if self.dropped > DONES { Err(Unclear::Astray) } else { Ok(DONE) }
    }

    fn fault(&mut self, va: u64, code: u64) {
        let w = &mut self.world;
        w.rbx = (w.rbx.rotate_left(9) ^ va).wrapping_add(code);
        // It comes back with an IRET, which serializes.
        w.written.clear();
        self.program.faults += 1;
    }

    /// The frame of an access that goes ahead.
    fn access(&mut self, va: u64, access: Access) -> Result<Option<usize>, Unclear> {
        match self.world.translate(&self.setup, va, access, self.world.user, self.world.ac)? {
            Found::Frame(frame) => Ok(Some(frame)),
            Found::Fault(code) => {
                trace!(self, "    {va:x}: page fault {code:x}");
                self.fault(va, code);
                Ok(None)
            }
        }
    }

    fn load(&mut self, va: u64) -> Result<(), Unclear> {
        let word = self.access(va, Access::Read)?.map_or(FAULTED, |f| self.world.words[f][word_at(va)]);
        self.world.rbx = self.world.rbx.wrapping_add(word);
        Ok(())
    }

    /// Runs a function from its start, or from where a call returns to, until it goes somewhere else.
    fn step(&mut self, pc: u64, frame: usize) -> Result<u64, Unclear> {
        let (base, offset) = (pc & !(PAGE - 1), (pc % PAGE) as usize);
        let place = self.slots.iter().position(|s| s.entry == offset || s.stops.contains(&offset)).ok_or(Unclear::Astray)?;
        let slot = self.slots[place];
        let f = self.world.functions[frame][place];
        let from = |to: i32| base.wrapping_add_signed(to.into());
        let extended = f.constant as i32 as i64 as u64;
        trace!(self, "  {pc:x}: frame {frame}, function {place}, {:?}, number {:x}", slot.kind, f.number);
        self.program.visits += 1;
        if self.lately.len() == 24 {
            self.lately.remove(0);
        }
        self.lately.push(pc);
        if offset == slot.entry {
            let w = &mut self.world;
            w.rbx = (w.rbx.rotate_left(7) ^ u64::from(f.number)).wrapping_add(pc + 19);
            self.fuel -= 1;
            if self.fuel < 0 {
                return self.pop();
            }
        } else {
            let w = &mut self.world;
            if offset == slot.stops[0] {
                w.rbx ^= extended;
                if slot.kind == Kind::CallTwice {
                    self.returns.push(base + slot.stops[1] as u64);
                    return Ok(from(f.near[1]));
                }
            } else {
                w.rbx = w.rbx.wrapping_add(extended);
            }
            if slot.loads {
                self.load(from(f.word))?;
            }
            return if slot.goes_on { Ok(from(f.near[1])) } else { self.pop() };
        }
        let back = base + slot.stops[0] as u64;
        match slot.kind {
            Kind::Call | Kind::CallTwice => {
                self.returns.push(back);
                Ok(from(f.near[0]))
            }
            Kind::CallIndirect => {
                self.returns.push(back);
                Ok(f.far)
            }
            Kind::Jump => Ok(from(f.near[0])),
            Kind::Branch => Ok(from(f.near[usize::from(self.world.rbx & 0x10 == 0)])),
            Kind::JumpIndirect | Kind::ReturnTo => Ok(f.far),
            Kind::Return => {
                self.world.rbx ^= extended;
                self.pop()
            }
            Kind::Drop => {
                for _ in 0..f.count {
                    self.pop()?;
                }
                self.pop()
            }
            Kind::Hook => {
                for _ in 0..self.random.of(&[0, 0, 1, 1, 2]) {
                    self.change(true);
                }
                self.emit(Op::End, [0; 3]);
                self.world.written.clear();
                Ok(back)
            }
            Kind::Load => {
                self.load(from(f.word))?;
                Ok(from(f.near[0]))
            }
            Kind::Store => {
                if let Some(to) = self.access(f.far, Access::Write)? {
                    let word = &mut self.world.words[to][word_at(f.far)];
                    *word = word.wrapping_add(self.world.rbx);
                }
                self.load(f.far.wrapping_add_signed(f.shift.into()))?;
                Ok(from(f.near[0]))
            }
            Kind::Patch => {
                let to = from(f.word);
                if let Some(written) = self.access(to, Access::Write)? {
                    let number = self.slots.iter().position(|s| s.entry + 1 == (to % PAGE) as usize).expect("a function's");
                    let functions = self.world.functions.get_mut(written).ok_or(Unclear::Astray)?;
                    functions[number].number = self.world.rbx as u32;
                    self.world.written.push((written, to / PAGE));
                }
                Ok(from(f.near[0]))
            }
            Kind::PatchAhead => {
                // What it writes is in its own page, 12 bytes on.
                let at = pc + 26 + 9 + 3;
                let mut constant = f.constant;
                if let Some(written) = self.access(at, Access::Write)? {
                    constant = self.world.rbx as u32;
                    self.world.functions[written][place].constant = constant;
                    self.world.written.push((written, at / PAGE));
                }
                self.world.rbx ^= constant as i32 as i64 as u64;
                Ok(from(f.near[0]))
            }
            Kind::Access => {
                let on_a_bit = !slot.loads;
                if on_a_bit && self.world.rbx & 0x10 == 0 {
                    // Not this time.
                } else if self.world.user {
                    self.world.rbx = self.world.rbx.rotate_left(9) ^ (pc + if on_a_bit { 31 } else { 26 });
                    self.world.written.clear();
                } else {
                    self.world.ac = f.count == 1;
                }
                self.world.rbx ^= extended;
                self.load(from(f.word))?;
                if slot.goes_on { Ok(from(f.near[0])) } else { self.pop() }
            }
            Kind::Fall => {
                let (next, over) = (base + PAGE, self.setup.over);
                let mut constant = f.constant;
                if over > 0 {
                    // Its fault is the next page's, and nothing of it has happened (SDM 3A, 5.7).
                    let Some(second) = self.fetch(next)? else { return self.pop() };
                    let mut insn = last_of_fall(constant);
                    insn[7 - over..].copy_from_slice(&last_of_fall(self.world.heads[second])[7 - over..]);
                    constant = u32::from_le_bytes([insn[3], insn[4], insn[5], insn[6]]);
                    trace!(self, "    goes on in frame {second}: {constant:x}");
                    self.program.across += 1;
                }
                self.world.rbx ^= constant as i32 as i64 as u64;
                Ok(next + over as u64)
            }
        }
    }

    fn image(&self, frame: usize) -> Vec<u8> {
        self.world.image(&self.slots, self.setup.over, frame)
    }
}

fn word_at(va: u64) -> usize {
    (va as usize % 4096 - WORDS) / 8
}

impl World {
    /// The bytes of a frame, which begins with `over` of an instruction in the page before.
    fn image(&self, slots: &[Slot], over: usize, frame: usize) -> Vec<u8> {
        let mut page = vec![0xcc; 4096];
        if let Some(functions) = self.functions.get(frame) {
            page[..over].copy_from_slice(&last_of_fall(self.heads[frame])[7 - over..]);
            for (slot, f) in slots.iter().zip(functions) {
                let (bytes, _) = encode(slot, f);
                let here = bytes.len().min(4096 - slot.entry);
                page[slot.entry..slot.entry + here].copy_from_slice(&bytes[..here]);
                if slot.kind == Kind::Fall {
                    page[slot.entry - 1] = 0xc3;
                }
            }
        }
        for (i, word) in self.words[frame].iter().enumerate() {
            page[WORDS + 8 * i..][..8].copy_from_slice(&word.to_le_bytes());
        }
        page
    }

    /// The table entries that change, and where they are.
    fn entries(&self) -> Vec<(u64, u64)> {
        let mut all = Vec::new();
        for (table, pages) in self.tables.iter().enumerate() {
            all.extend(pages.iter().enumerate().map(|(i, e)| (table_page(LEAVES + table) + 8 * i as u64, *e)));
        }
        for space in 0..SPACES {
            all.extend((0..SHARED).map(|region| (directory_entry(space, region), self.directories[space][region])));
        }
        all.push((directory_entry(0, SHARED), self.directories[0][SHARED]));
        all
    }
}

// ---- running it

fn guest(engine: Engine, driver: &[u8], made: &Made) -> Guest {
    let setup = &made.setup;
    let mut g = Guest::with(engine, Size { code_cache: setup.code_cache, ..Size::default() }, driver);
    g.patience = Duration::from_secs(20);
    g.word(FEATURES, cr4::PCIDE | if setup.smep { cr4::SMEP } else { 0 } | if setup.smap { cr4::SMAP } else { 0 });
    let write = |at, bytes: &[u8]| g.ram.write(at, bytes).expect("in RAM");
    let upper = PRESENT | WRITABLE | USER | ACCESSED;
    let own = PRESENT | WRITABLE | ACCESSED | DIRTY | if setup.global { GLOBAL } else { 0 };
    for i in 0..512 {
        let at = i * PAGE;
        let of_user = at == USER_DONE || (USER_STACK - STACK_LEN..USER_STACK).contains(&at);
        g.word(table_page(KERNEL_TABLE) + 8 * i, at | own | if of_user { USER } else { 0 });
    }
    g.word(table_page(KERNEL_DIRECTORY), table_page(KERNEL_TABLE) | upper);
    g.word(table_page(KERNEL_DIRECTORY) + 8, FRAMES | own | LARGE_PAGE);
    g.word(table_page(SHARED_POINTERS) + 8 * index(REGIONS[SHARED], 3), table_page(SHARED_DIRECTORY) | upper);
    for space in 0..SPACES {
        let [top, pointers, directory] = std::array::from_fn(|i| table_page(PROCESSES + 3 * space + i));
        g.word(top, pointers | upper);
        g.word(top + 8 * index(REGIONS[SHARED], 4), table_page(SHARED_POINTERS) | upper);
        g.word(pointers, table_page(KERNEL_DIRECTORY) | upper);
        g.word(pointers + 8 * index(REGIONS[0], 3), directory | upper);
    }
    for (at, entry) in made.before.entries() {
        g.word(at, entry);
    }
    for frame in 0..ALL_FRAMES {
        write(FRAMES + frame as u64 * PAGE, &made.before.image(&made.slots, made.setup.over, frame));
    }
    write(USER_DONE, &[0x0f, 0x05]);
    assert!(made.program.script.len() as u64 * 32 <= SCRIPT_END - SCRIPT, "the script is too long");
    write(SCRIPT, &made.program.script.iter().flatten().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>());
    assert!(g.ports.writes.set((g.ram.clone(), made.program.writes.clone())).is_ok());
    g
}

/// What was wrong with a run: how many results were right, and what came then.
fn compare(g: &Guest, made: &Made, end: &End, late: bool) -> Option<(usize, String)> {
    let results = &made.program.results;
    let right = (0..results.len()).take_while(|i| g.peek(LOG + 8 * *i as u64) == results[*i]).count();
    if right < results.len() {
        let got = g.peek(LOG + 8 * right as u64);
        return Some((right, format!("result {right} is {got:x} and not {:x}", results[right])));
    }
    if late || *end != End::Stopped || !g.ports.said.lock().expect("no panic").is_empty() {
        return Some((right, "it doesn't end as it should".into()));
    }
    for frame in 0..ALL_FRAMES {
        let mut page = vec![0; 4096];
        g.ram.read(FRAMES + frame as u64 * PAGE, &mut page).expect("in RAM");
        let should = made.after.image(&made.slots, made.setup.over, frame);
        if let Some(i) = (0..4096).find(|i| page[*i] != should[*i]) {
            return Some((right, format!("frame {frame} has {:x} at {i:x} and not {:x}", page[i], should[i])));
        }
    }
    // Which entries were used may differ: what a CPU has cached it doesn't look up.
    let wrong = made.after.entries().into_iter().find(|(at, entry)| (g.peek(*at) ^ entry) & !(ACCESSED | DIRTY) != 0)?;
    Some((right, format!("the table entry at {:x} is {:x} and not {:x}", wrong.0, g.peek(wrong.0), wrong.1)))
}

fn number(name: &str) -> Option<u64> {
    std::env::var(name).ok().map(|n| n.parse().unwrap_or_else(|_| panic!("{name} isn't a number")))
}

const SEEDS: u64 = 16;
/// In a [`full`] run.
const MANY_SEEDS: u64 = 1000;
/// So many wrong ones are enough.
const MOST_WRONG: u64 = 3;
const WALKS: usize = 200;
const _: () = assert!(WALKS <= MOST_WALKS);

#[test]
fn whatever_is_invalidated_no_stale_block_runs() {
    let first = number("SIMEE_X86_INVALIDATE_SEED").unwrap_or(1);
    let seeds = number("SIMEE_X86_INVALIDATE_SEEDS").unwrap_or(if full() { MANY_SEEDS } else { SEEDS });
    let driver = driver();
    let mut wrong = String::new();
    let (mut failed, mut ran_seeds, mut across, mut shared) = (0, 0, 0, 0);
    let (mut walks, mut long, mut visits, mut faults, mut thrown, mut evictions, mut invalidated) = (0, 0, 0, 0, 0, 0, 0);
    for seed in first..first + seeds {
        if failed >= MOST_WRONG {
            break;
        }
        ran_seeds += 1;
        let made = make(seed, WALKS, false);
        walks += made.program.results.len() as u64;
        long += made.program.long;
        across += made.program.across;
        (visits, faults, thrown) = (visits + made.program.visits, faults + made.program.faults, thrown + made.program.thrown);
        for engine in engines() {
            let g = guest(engine, &driver, &made);
            let (ran, late) = g.run_or_stop(|| ());
            evictions += ran.counters.evictions;
            invalidated += ran.counters.invalidated;
            shared += ran.counters.shared_found;
            let Some((right, what)) = compare(&g, &made, &ran.end, late) else { continue };
            failed += 1;
            let _ = writeln!(
                wrong,
                "seed {seed}, {engine:?}: {what}\n{:x?}\n{:?} {:?}{}",
                made.setup,
                ran.end,
                ran.counters,
                if late { " (it was stopped)" } else { "" }
            );
            // The same program again, now with what it does.
            let trace = make(seed, WALKS, true).program.trace;
            let end = trace.iter().rposition(|(n, _)| *n <= right).map_or(0, |i| i + 1);
            for (n, line) in &trace[end.saturating_sub(TRACE)..end] {
                let _ = writeln!(wrong, "  {n}: {line}");
            }
        }
    }
    println!(
        "{walks} walks, {long} of them long, through {visits} functions, {across} into the next page in the middle of an instruction, with \
         {faults} page faults; {thrown} thrown away; {evictions} evictions, {invalidated} blocks taken away, {shared} \
         times a shared one was found"
    );
    assert!(failed == 0, "{failed} runs of {ran_seeds} seeds were wrong\n{wrong}");
    // In the usual run the programs are about functions that run, not about faults, and some have a small cache. Other seeds may have
    // another mix.
    if (first, seeds) == (1, SEEDS) {
        assert!(walks >= seeds * WALKS as u64 && long * 4 > walks && faults * 4 < visits && across * 100 > visits);
        assert!(!engines().contains(&Engine::Translate) || evictions > 40);
    }
    assert!(!engines().into_iter().any(shares) || seeds < SEEDS || shared > 0, "no block was shared");
}

/// Lines of what happened before a wrong result.
const TRACE: usize = 100;
