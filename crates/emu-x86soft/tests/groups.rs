//! One check for several accesses (docs/design/x86-translator.md section 2, whose letters the tests name): small pieces of code with
//! groups, on pages that are there, missing, read-only, the kernel's, a device's or the code's own, wherever a page ends among the
//! accesses. Each piece ends in an interrupt or a fault, and what its handler finds has to be the same as with the interpreter: every
//! register, the error code and the address, the bits in the page tables, memory, and what the devices were asked.

mod rig;

use std::sync::atomic::Ordering;

use emu_x86cpu::{CodeMode, cr0, cr4, rflags};
use emu_x86dec::Model;
use emu_x86gen::{Counts, HostCpu, Key, Unit, generate_counting};
use iced_x86::IcedError;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::Engine;

/// The code under test, and for each of the pages after it where the guest has it.
const BODY: u64 = 0x17_0000;
const PAGES: u64 = 0x18_0000;
/// The first two are there, but not beside each other in memory.
const THERE: u64 = PAGES;
const NEXT: u64 = PAGES + 0x1000;
const MISSING: u64 = PAGES + 0x2000;
const READ_ONLY: u64 = PAGES + 0x3000;
const KERNELS: u64 = PAGES + 0x4000;
const DEVICE_PAGE: u64 = PAGES + 0x5000;
/// The page of [`BODY`] by another address.
const ALIAS: u64 = PAGES + 0x6000;
const COUNT: usize = 7;
const DEVICE_FRAME: u64 = 0xd000_0000;
/// Their entries, without the accessed and dirty bits.
const ENTRIES: [u64; COUNT] = [0x19_0000 | 7, 0x19_8000 | 7, 0, 0x19_4000 | 5, 0x19_5000 | 3, DEVICE_FRAME | 7, BODY | 7];
const FRAMES: u64 = 0x19_0000;
const FRAMES_END: u64 = 0x19_a000;

/// The driver's own: how far it is, where the next record goes, the entries as they were, and registers for each turn.
const TURN: u64 = 0x1b_0000;
const LOG_AT: u64 = TURN + 8;
const ORIGINAL: u64 = TURN + 0x100;
const REGISTERS: u64 = 0x20_0000;
const LOG: u64 = 0x24_0000;
const LOG_END: u64 = 0x3c_0000;
const HANDLER_STACK: u64 = 0x1e_0000;

/// What a handler found: rax to r15 but rsp, the vector, the error code or 0, RIP, CS, RFLAGS, RSP, SS, CR2, and the pages' entries.
const WORDS: usize = 15 + 7 + 1 + COUNT;
const VECTOR: usize = 15;
const ERROR: usize = 16;
const RIP: usize = 17;
const CR2: usize = 22;
type Record = [u64; WORDS];

/// Who runs the code, and with what.
#[derive(Clone, Copy, Debug)]
struct How {
    user: bool,
    /// CR4.SMAP; the kernel's own pages are the kernel's then.
    smap: bool,
    /// CR0.WP.
    protect: bool,
}

const KERNEL: How = How { user: false, smap: false, protect: true };
const USER: How = How { user: true, ..KERNEL };
const SMAP: How = How { smap: true, ..KERNEL };
const NO_WP: How = How { protect: false, ..KERNEL };

/// What one engine made of it all: the records, memory, and what the device was asked.
type Outcome = (Vec<Record>, Vec<u8>, Vec<(u64, Vec<u8>)>, u64);

/// What differs from the usual registers, by their numbers.
type Set = Vec<(usize, u64)>;

fn driver(how: How, turns: u32, sets: u32) -> Vec<u8> {
    assemble(64, CODE, |a| {
        let (mut next, mut warm, mut common, mut done) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
        let with_code = [8, 10, 11, 12, 13, 14, 17];
        let vectors = [0, 3, 6, 12, 13, 14, 16, 17, 19, 0x80];
        let mut entries = Vec::new();
        for vector in vectors {
            let label = a.create_label();
            gate(a, vector, label, 3)?;
            // On a stack of its own: the code's may be anywhere.
            a.or(dword_ptr(IDT + 16 * u64::from(vector) + 4), 1)?;
            entries.push((vector, label));
        }
        a.mov(rax, cr0)?;
        a.and(eax, if how.protect { -1 } else { !(cr0::WP as i32) })?;
        a.mov(cr0, rax)?;
        if how.smap {
            a.mov(rax, cr4)?;
            a.or(rax, cr4::SMAP as i32)?;
            a.mov(cr4, rax)?;
        }

        a.set_label(&mut next)?;
        a.mov(rsp, KERNEL_STACK)?;
        a.mov(ecx, dword_ptr(TURN))?;
        a.inc(dword_ptr(TURN))?;
        a.cmp(ecx, turns)?;
        a.jae(done)?;
        a.test(ecx, 1)?;
        a.jnz(warm)?;
        a.mov(rsi, ORIGINAL)?;
        a.mov(rdi, TABLE + 8 * (PAGES >> 12))?;
        a.mov(ecx, COUNT as u32)?;
        a.cld()?;
        a.rep().movsq()?;
        a.mov(rax, cr3)?;
        a.mov(cr3, rax)?;
        a.set_label(&mut warm)?;
        // The registers for this turn, two turns for each of them.
        a.mov(eax, dword_ptr(TURN))?;
        a.dec(eax)?;
        a.shr(eax, 1)?;
        a.xor(edx, edx)?;
        a.mov(ecx, sets)?;
        a.div(ecx)?;
        a.shl(edx, 7)?;
        a.lea(r15, qword_ptr(rdx + REGISTERS as i32))?;
        a.push(i32::from(if how.user { UDATA } else { KDATA }))?;
        a.push(qword_ptr(r15 + 8 * 4))?;
        a.push((rflags::ONE | rflags::CF | rflags::SF) as i32)?;
        a.push(i32::from(if how.user { UCODE } else { KCODE }))?;
        a.push(BODY as i32)?;
        for (n, r) in [rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8, r9, r10, r11, r12, r13, r14, r15].into_iter().enumerate() {
            if n != 4 {
                a.mov(r, qword_ptr(r15 + 8 * n as i32))?;
            }
        }
        a.iretq()?;

        for (vector, mut label) in entries {
            a.set_label(&mut label)?;
            if !with_code.contains(&vector) {
                a.push(0)?;
            }
            a.push(i32::from(vector))?;
            a.jmp(common)?;
        }
        a.set_label(&mut common)?;
        for r in [r15, r14, r13, r12, r11, r10, r9, r8, rdi, rsi, rbp, rbx, rdx, rcx, rax] {
            a.push(r)?;
        }
        a.cld()?;
        a.mov(rsi, rsp)?;
        a.mov(rdi, qword_ptr(LOG_AT))?;
        a.mov(ecx, 22)?;
        a.rep().movsq()?;
        a.mov(rax, cr2)?;
        a.stosq()?;
        a.mov(rsi, TABLE + 8 * (PAGES >> 12))?;
        a.mov(ecx, COUNT as u32)?;
        a.rep().movsq()?;
        a.mov(qword_ptr(LOG_AT), rdi)?;
        a.jmp(next)?;
        a.set_label(&mut done)?;
        exit(a)
    })
}

/// Words that are mostly addresses in the pages, so that a register loaded from there is a base again.
fn word_at(n: u64) -> u64 {
    match n % 4 {
        0 => THERE + 0x800 + n % 0x400 * 8 % 0x700,
        1 => n * 0x0101_0101_0101,
        2 => NEXT - 8 * (n % 9),
        _ => n,
    }
}

/// In a page table's entry.
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;

/// Every block is interpreted too, and compared.
fn checking() -> bool {
    std::env::var("EMU_X86_CHECK").is_ok_and(|n| n != "0")
}

/// Runs `body` with each of `sets`, cold and at once again, all of it twice, with each engine. `covered` is how many of its accesses an
/// earlier one checks for. What each turn ended with.
fn same(name: &str, how: How, covered: u64, sets: &[Set], body: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Vec<Record> {
    let code = assemble(64, BODY, |a| {
        body(a)?;
        a.int(0x80)
    });
    assert!(code.len() < 0x400, "it has a part of its page");
    let mode =
        CodeMode(2 | if how.user { 3 << 2 } else { 0 } | CodeMode::SSE | if how.smap || how.user { 0 } else { CodeMode::USER_PAGES });
    let mut counts = Counts::default();
    let key = Key { pc: BODY, frame: BODY, mode };
    generate_counting(HostCpu::default(), &Model::ANDROID, &key, Some(1), &code, &mut Unit::default(), &mut counts).expect("a block");

    let turns = 4 * sets.len();
    assert!(REGISTERS + 128 * sets.len() as u64 <= LOG && LOG + (turns * WORDS * 8) as u64 <= LOG_END, "{name}: too many");
    let driver = driver(how, turns as u32, sets.len() as u32);
    let mut first: Option<(Engine, Outcome)> = None;
    for engine in engines() {
        let g = Guest::new(engine, &driver);
        g.ram.write(BODY, &code).expect("in RAM");
        for n in 0..(FRAMES_END - FRAMES) / 8 {
            g.word(FRAMES + 8 * n, word_at(n));
        }
        if how.smap {
            (0..512).for_each(|n| g.word(TABLE + 8 * n, n << 12 | 3));
            (1..512).for_each(|n| g.word(LARGE + 8 * n, n << 21 | 0x83));
        }
        ENTRIES.iter().zip(0..).for_each(|(entry, n)| g.word(ORIGINAL + 8 * n, *entry));
        g.word(LOG_AT, LOG);
        g.word(TSS + 0x24, HANDLER_STACK);
        for (n, set) in sets.iter().enumerate() {
            let mut registers: [u64; 16] = std::array::from_fn(|r| 0x0101_0101 * (r as u64 + 1));
            // Where strings go, and a stack.
            (registers[4], registers[6], registers[7]) = (THERE + 0x900, THERE + 0x400, NEXT + 0x400);
            set.iter().for_each(|(r, value)| registers[*r] = *value);
            registers.iter().zip(0..).for_each(|(value, r)| g.word(REGISTERS + 128 * n as u64 + 8 * r, *value));
        }
        g.run();
        let mut records: Vec<Record> = (0..turns).map(|t| std::array::from_fn(|w| g.peek(LOG + ((t * WORDS + w) * 8) as u64))).collect();
        if checking() {
            // The interpreter goes ahead of a block, past where that may have to stop, and marks the pages it finds.
            records.iter_mut().for_each(|r| r[VECTOR + 8..].iter_mut().for_each(|entry| *entry &= !(ACCESSED | DIRTY)));
        }
        assert_eq!(g.peek(LOG_AT), LOG + (turns * WORDS * 8) as u64, "{name}, {engine:?}: every turn ends once");
        let mut memory = vec![0; (FRAMES_END - FRAMES) as usize + 4096];
        g.ram.read(FRAMES, &mut memory[4096..]).expect("in RAM");
        g.ram.read(BODY, &mut memory[..4096]).expect("in RAM");
        let written = g.ports.mmio.lock().expect("no panic").clone();
        let reads = g.ports.reads.load(Ordering::SeqCst);
        let Some((other, (expect, expect_memory, expect_written, expect_reads))) = &first else {
            first = Some((engine, (records, memory, written, reads)));
            continue;
        };
        for (t, (got, expect)) in records.iter().zip(expect).enumerate() {
            let set = &sets[t / 2 % sets.len()];
            assert_eq!(got, expect, "{name}, turn {t}, {}, {set:x?}: {engine:?}, and {other:?}: {how:?}", ["cold", "warm"][t % 2]);
        }
        let wrong: Vec<usize> = (0..memory.len()).filter(|&i| memory[i] != expect_memory[i]).collect();
        assert!(wrong.is_empty(), "{name}: memory at {wrong:x?}");
        assert_eq!((&written, reads), (expect_written, *expect_reads), "{name}: what the device was asked");
    }
    assert_eq!(counts.covered, covered, "{name}: how many are covered");
    first.expect("an engine").1.0
}

/// A base for a group in every page, where the page's end comes among its accesses or not at all.
fn bases(register: usize) -> Vec<Set> {
    let pages = (0..COUNT as u64 + 1).map(|n| PAGES + (n << 12));
    let near = pages.flat_map(|page| [-64, -40, -33, -32, -25, -24, -16, -9, -8, -4, -1, 0, 8].map(|d| page.wrapping_add_signed(d)));
    let far = [
        THERE + 0x800,
        NEXT + 0x808,
        READ_ONLY + 0x800,
        ALIAS + 0x800,
        DEVICE_PAGE + 0x800,
        BODY + 0x800,
        0,
        0x7fff_ffff_fff0,
        0x7fff_ffff_f800,
        0x8000_0000_0000,
        0xffff_7fff_ffff_fff0,
        u64::MAX - 7,
        u64::MAX - 39,
        1 << 62 | (THERE + 0x100),
        1 << 63,
        (1 << 63) + 0x100,
    ];
    near.chain(far).map(|at| vec![(register, at)]).collect()
}

// (a), (e), (f): whichever access it is that faults, and at the page's end.

fn loads_have_their_own_faults(how: How) {
    let loads = same("loads", how, 4, &bases(3), |a| {
        a.mov(rax, qword_ptr(rbx))?;
        a.mov(ecx, dword_ptr(rbx + 28))?;
        a.movzx(edx, byte_ptr(rbx + 9))?;
        a.add(rsi, qword_ptr(rbx - 8))?;
        a.movups(xmm0, xmmword_ptr(rbx + 8))?;
        a.movq(rdi, xmm0)
    });
    if !how.smap {
        // The first is there and the second isn't, and the other way round.
        let of = |at: u64| loads[2 * bases(3).iter().position(|s| s[0].1 == at).expect("a base")];
        let missing = if how.user { 4 } else { 0 };
        let r = of(MISSING - 16);
        assert_eq!((r[VECTOR], r[ERROR], r[CR2], r[RIP]), (14, missing, MISSING + 12, BODY + 3));
        let r = of(MISSING);
        assert_eq!((r[VECTOR], r[ERROR], r[CR2], r[RIP]), (14, missing, MISSING, BODY));
    }
}

fn stores_have_their_own_faults(how: How) {
    same("stores", how, 4, &bases(3), |a| {
        a.mov(qword_ptr(rbx), rax)?;
        a.mov(dword_ptr(rbx + 28), ecx)?;
        a.mov(byte_ptr(rbx + 9), dl)?;
        a.add(qword_ptr(rbx - 8), rsi)?;
        a.movq(xmm0, rdi)?;
        a.movups(xmmword_ptr(rbx + 8), xmm0)
    });
}

fn loads_and_stores_have_their_own_faults(how: How) {
    same("both", how, 5, &bases(3), |a| {
        a.mov(rax, qword_ptr(rbx + 8))?;
        a.mov(qword_ptr(rbx + 16), rax)?;
        a.cmp(rsi, qword_ptr(rbx))?;
        a.adc(dword_ptr(rbx + 28), ecx)?;
        a.sbb(rdi, qword_ptr(rbx - 8))?;
        a.setb(byte_ptr(rbx + 33))
    });
}

/// A test for each case: as one they took 64 s on a hosted runner, and more than the 120 s a test may on a slower CPU.
macro_rules! own_faults {
    ($($name:ident: $check:ident($how:expr);)*) => {
        $(#[test]
        fn $name() {
            $check($how);
        })*
    };
}

own_faults! {
    each_load_has_its_own_fault: loads_have_their_own_faults(KERNEL);
    each_load_has_its_own_fault_in_a_program: loads_have_their_own_faults(USER);
    each_load_has_its_own_fault_with_smap: loads_have_their_own_faults(SMAP);
    each_load_has_its_own_fault_without_wp: loads_have_their_own_faults(NO_WP);
    each_store_has_its_own_fault: stores_have_their_own_faults(KERNEL);
    each_store_has_its_own_fault_in_a_program: stores_have_their_own_faults(USER);
    each_store_has_its_own_fault_with_smap: stores_have_their_own_faults(SMAP);
    each_store_has_its_own_fault_without_wp: stores_have_their_own_faults(NO_WP);
    each_access_has_its_own_fault: loads_and_stores_have_their_own_faults(KERNEL);
    each_access_has_its_own_fault_in_a_program: loads_and_stores_have_their_own_faults(USER);
    each_access_has_its_own_fault_with_smap: loads_and_stores_have_their_own_faults(SMAP);
    each_access_has_its_own_fault_without_wp: loads_and_stores_have_their_own_faults(NO_WP);
}

/// (b): a page is dirty when it was written, not when it is about to be. And one that may only be read is read.
#[test]
fn a_page_isnt_dirty_before_its_store() {
    let sets: Vec<Set> =
        [THERE, NEXT, READ_ONLY].into_iter().flat_map(|p| [0, 5].map(|by| vec![(3, p + 0x80), (1, by), (0, 9), (2, 0)])).collect();
    let records = same("a division in between", KERNEL, 1, &sets, |a| {
        a.mov(rsi, qword_ptr(rbx))?;
        a.div(rcx)?;
        // It leaves the flags open.
        a.cmp(rcx, rcx)?;
        a.mov(qword_ptr(rbx + 8), rax)
    });
    let (divided, stored) = (&records[0], &records[2]);
    let dirty = if checking() { 0 } else { DIRTY };
    assert_eq!((divided[VECTOR], divided[VECTOR + 8] & DIRTY), (0, 0), "nothing was stored");
    assert_eq!((stored[VECTOR], stored[VECTOR + 8] & DIRTY), (0x80, dirty));
    let read_only = &records[10];
    assert_eq!((read_only[VECTOR], read_only[ERROR], read_only[CR2]), (14, 3, READ_ONLY + 0x88), "the store's fault, not the load's");
}

/// (d): a group's store that changes the block it is in, beside other code, and by another address of the page.
#[test]
fn a_store_to_code_in_a_group() {
    let write = |a: &mut CodeAssembler| {
        a.mov(rax, qword_ptr(rbx))?;
        a.mov(dword_ptr(rbx + 8), ecx)?;
        a.mov(edx, 0x1122_3344)?;
        a.add(rsi, qword_ptr(rbx + 0x1f0))?;
        a.mov(edi, 0x5566_7788)
    };
    let code = assemble(64, BODY, write);
    let find = |b: [u8; 4]| code.windows(4).position(|w| w == b).expect("the constant") as u64;
    let places = [find([0x44, 0x33, 0x22, 0x11]), find([0x88, 0x77, 0x66, 0x55])];
    let sets: Vec<Set> = (1..=4u64)
        .flat_map(|n| places.into_iter().flat_map(move |at| [BODY, ALIAS].map(|page| vec![(3, page + at - 8), (1, 0x1000 * n + at)])))
        .collect();
    let records = same("its own constants", KERNEL, 2, &sets, write);
    // By the code's own address the next instruction has it.
    assert_eq!(records[0][2], sets[0][1].1);
}

/// (g): what is and isn't the same base.
#[test]
fn a_register_that_changes_ends_its_group() {
    for how in [KERNEL, USER] {
        same("loaded from itself", how, 2, &bases(3), |a| {
            a.mov(rax, qword_ptr(rbx + 8))?;
            a.mov(rbx, qword_ptr(rbx))?;
            a.mov(rcx, qword_ptr(rbx + 8))?;
            a.mov(rdx, qword_ptr(rbx + 16))
        });
        same("xadd and xchg", how, 1, &bases(3), |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.xadd(qword_ptr(rbx + 8), rbx)?;
            a.mov(rcx, qword_ptr(rbx))?;
            a.xchg(qword_ptr(rbx + 16), rbx)?;
            a.mov(rdx, qword_ptr(rbx))
        });
        same("a part of it", how, 0, &bases(3), |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(bl, 0x40)?;
            a.mov(rcx, qword_ptr(rbx + 8))?;
            a.mov(bh, 1)?;
            a.mov(rdx, qword_ptr(rbx + 8))?;
            a.lea(rbx, qword_ptr(rbx + 0x1000))?;
            a.mov(rsi, qword_ptr(rbx + 8))
        });
        same("cut to 32 bits", how, 0, &bases(3), |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(ebx, ebx)?;
            a.mov(rcx, qword_ptr(rbx + 8))
        });
        // The registers that the host keeps in memory.
        same("r12", how, 3, &bases(12), |a| {
            a.mov(rax, qword_ptr(r12))?;
            a.mov(qword_ptr(r12 + 8), r11)?;
            a.mov(r10, qword_ptr(r12 + 16))?;
            a.add(qword_ptr(r12 + 24), r10)
        });
        same("rbp", how, 3, &bases(5), |a| {
            a.mov(rax, qword_ptr(rbp))?;
            a.mov(rcx, qword_ptr(rbp + 8))?;
            a.mov(qword_ptr(rbp + 16), rcx)?;
            a.mov(rdx, qword_ptr(rbp + 24))
        });
        same("ah to bh", how, 2, &bases(3), |a| {
            a.mov(ah, byte_ptr(rbx))?;
            a.mov(rcx, qword_ptr(rbx + 8))?;
            a.mov(byte_ptr(rbx + 1), ch)?;
            a.mov(byte_ptr(rbx + 2), cl)?;
            a.mov(rdx, qword_ptr(rbx + 16))
        });
    }
}

#[test]
fn the_stacks_known_moves() {
    for how in [KERNEL, USER] {
        same("push and pop", how, 4, &bases(4), |a| {
            a.push(rax)?;
            a.push(rcx)?;
            a.mov(rdx, qword_ptr(rsp + 8))?;
            a.pop(rsi)?;
            a.pop(rdi)
        });
        same("a frame", how, 5, &bases(4), |a| {
            a.push(rbx)?;
            a.sub(rsp, 24)?;
            a.mov(qword_ptr(rsp + 8), rax)?;
            a.mov(qword_ptr(rsp + 16), rcx)?;
            a.mov(rdx, qword_ptr(rsp + 8))?;
            a.lea(rsp, qword_ptr(rsp + 8))?;
            a.movups(xmm0, xmmword_ptr(rsp))?;
            a.movq(rsi, xmm0)?;
            a.add(rsp, 16)?;
            a.pop(rbx)
        });
        same("pop rsp", how, 1, &bases(4), |a| {
            a.mov(rax, qword_ptr(rsp + 8))?;
            a.pop(rsp)?;
            a.mov(rcx, qword_ptr(rsp))
        });
        // Two pages of the stack: the kept entry has one at a time.
        same("two stacks", how, 1, &bases(4), |a| {
            a.push(rax)?;
            a.mov(rcx, qword_ptr(rsp + 0xff0))?;
            a.mov(rdx, qword_ptr(rsp))?;
            a.mov(rsi, qword_ptr(rsp + 8))
        });
        // 4 KiB and more from rsp goes through the table, so the group of the stack goes on: ART's look for the stack's end is such a one.
        same("far off the stack", how, 2, &bases(4), |a| {
            a.push(rax)?;
            a.test(qword_ptr(rsp - 0x2000), rax)?;
            a.mov(rdx, qword_ptr(rsp))?;
            a.mov(rsi, qword_ptr(rsp + 8))
        });
        // A locked one is in no group, and puts its page there too. It changes nothing: some of these are in this code.
        same("a locked access to the other page", how, 1, &bases(4), |a| {
            a.push(rax)?;
            a.lock().or(qword_ptr(rsp + 0xff0), 0)?;
            a.mov(rdx, qword_ptr(rsp))?;
            a.mov(rsi, qword_ptr(rsp + 8))
        });
        same("leave", how, 1, &bases(4), |a| {
            a.push(rbp)?;
            a.mov(rbp, rsp)?;
            a.mov(rax, qword_ptr(rbp))?;
            a.leave()?;
            a.mov(rcx, qword_ptr(rsp))
        });
        same("from memory to memory", how, 5, &bases(3), |a| {
            a.push(qword_ptr(rbx))?;
            a.push(qword_ptr(rbx + 8))?;
            a.pop(qword_ptr(rbx + 16))?;
            a.pop(rax)
        });
    }
}

/// (h): `stac` and `clac` between them, and `popfq`.
#[test]
fn rights_that_change_in_a_block() {
    // None begins behind `stac`: the way out would be to a block in another mode.
    let records = same("stac and clac", SMAP, 1, &bases(3), |a| {
        a.stac()?;
        a.mov(rax, qword_ptr(rbx))?;
        a.mov(rcx, qword_ptr(rbx + 8))?;
        a.clac()?;
        a.mov(rdx, qword_ptr(rbx + 16))?;
        a.mov(rsi, qword_ptr(rbx + 24))
    });
    let at = bases(3).iter().position(|s| s[0].1 == THERE + 0x800).expect("a base");
    let r = &records[2 * at];
    assert_eq!((r[VECTOR], r[ERROR], r[CR2]), (14, 1, THERE + 0x810), "a user's page after clac");
    // The block behind the jump begins with AC set, so it may have a group from there on, and `clac` ends that.
    let records = same("clac behind a group", SMAP, 0, &bases(3), |a| {
        let mut next = a.create_label();
        a.stac()?;
        a.jmp(next)?;
        a.set_label(&mut next)?;
        a.mov(rax, qword_ptr(rbx))?;
        a.mov(rcx, qword_ptr(rbx + 8))?;
        a.clac()?;
        a.mov(rdx, qword_ptr(rbx + 16))
    });
    let r = &records[2 * at];
    assert_eq!((r[VECTOR], r[ERROR], r[CR2]), (14, 1, THERE + 0x810), "a user's page after clac");
    let kernels: Vec<Set> = [THERE, KERNELS].map(|p| vec![(3, p + 0x80), (4, KERNELS + 0x800)]).to_vec();
    same("popfq", SMAP, 0, &kernels, |a| {
        a.stac()?;
        a.mov(rax, qword_ptr(rbx))?;
        a.push(2)?;
        a.popfq()?;
        a.mov(rcx, qword_ptr(rbx + 8))
    });
}

/// What isn't made in line between a group's accesses: strings, which may miss themselves and write what the group reads, and x87.
#[test]
fn instructions_with_a_stub_between_them() {
    let mut sets = bases(3);
    // Strings onto the group's own bytes, off a page's end, and from pages that aren't there.
    for (from, to) in
        [(THERE + 0x400, THERE + 0x810), (THERE + 0xff8, NEXT + 0xff8), (MISSING, NEXT), (NEXT, MISSING - 8), (THERE, READ_ONLY)]
    {
        sets.push(vec![(3, THERE + 0x800), (6, from), (7, to)]);
    }
    for how in [KERNEL, USER] {
        same("rep movsb", how, 2, &sets, |a| {
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(ecx, 24)?;
            a.rep().movsb()?;
            a.mov(rdx, qword_ptr(rbx + 16))?;
            a.mov(qword_ptr(rbx + 24), rax)
        });
        same("repe cmpsb", how, 1, &sets, |a| {
            // Which of its two pages is looked at first when the other one faults is nobody's business.
            a.movzx(r8d, byte_ptr(rdi))?;
            a.mov(rax, qword_ptr(rbx))?;
            a.mov(ecx, 24)?;
            a.repe().cmpsb()?;
            a.mov(rdx, qword_ptr(rbx + 16))
        });
        // The interpreter has x87 done by the host's own CPU, which other hosts can't do.
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            same("x87", how, 3, &sets, |a| {
                a.fninit()?;
                a.fild(qword_ptr(rbx))?;
                a.fistp(qword_ptr(rbx + 8))?;
                a.mov(rax, qword_ptr(rbx + 8))?;
                a.mov(rdx, qword_ptr(rbx + 16))
            });
        }
        // What the interpreter does ends the block, and the group with it.
        same("cpuid", how, 0, &sets, |a| {
            a.mov(rsi, qword_ptr(rbx))?;
            a.mov(r12, rbx)?;
            a.xor(eax, eax)?;
            a.cpuid()?;
            a.mov(rdx, qword_ptr(r12 + 8))
        });
    }
}

/// A misaligned operand and an access whose page went are the same signal on the host.
#[test]
fn a_covered_operand_that_isnt_aligned() {
    let sets: Vec<Set> = [0x800, 0x801, 0x808, 0xfc0, 0xff0].map(|at| vec![(3, THERE + at)]).to_vec();
    let records = same("movaps", KERNEL, 2, &sets, |a| {
        a.mov(rax, qword_ptr(rbx))?;
        a.movaps(xmm0, xmmword_ptr(rbx + 16))?;
        a.movq(rcx, xmm0)?;
        a.movaps(xmmword_ptr(rbx + 32), xmm0)
    });
    assert_eq!([0, 2, 4].map(|t| records[t][VECTOR]), [0x80, 13, 13]);
}

/// More registers than there are slots, and groups that begin where others have ended.
#[test]
fn many_groups_at_a_time() {
    let mut sets = Vec::new();
    for at in [THERE + 0x10, NEXT + 0x10, NEXT - 8, READ_ONLY + 0x10, MISSING - 0x20] {
        for one in [1, 2, 3, 6, 7, 8] {
            let mut set: Set = [1, 2, 3, 6, 7, 8].iter().zip(1..).map(|(r, n)| (*r, THERE + 0x100 * n)).collect();
            set.push((one, at));
            sets.push(set);
        }
    }
    let bases = [rcx, rdx, rbx, rsi, rdi, r8];
    // The last two find no slot: each of their accesses has its check.
    same("six registers", USER, 4, &sets, |a| {
        bases.iter().try_for_each(|r| a.add(rax, qword_ptr(*r)))?;
        bases.iter().try_for_each(|r| a.mov(qword_ptr(*r + 8), rax))
    });
    same("one after the other", USER, 6, &sets, |a| {
        bases.iter().try_for_each(|r| {
            a.add(rax, qword_ptr(*r))?;
            a.mov(qword_ptr(*r + 8), rax)
        })
    });
}

/// A loop over a page's end. Once the way out of its group leads to the block without groups, no turn leaves translated code.
#[test]
fn a_group_that_keeps_failing_stays_in_translated_code() {
    const TURNS: u32 = 100_000;
    let code = assemble(64, CODE, |a| {
        let mut again = a.create_label();
        a.mov(ebx, (0x1a_1000 - 8) as u32)?;
        a.mov(ecx, TURNS)?;
        a.xor(eax, eax)?;
        a.set_label(&mut again)?;
        a.add(rax, qword_ptr(rbx))?;
        a.add(rax, qword_ptr(rbx + 8))?;
        a.dec(ecx)?;
        a.jnz(again)?;
        say(a, eax)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        g.word(0x1a_0ff8, 3);
        g.word(0x1a_1000, 4);
        let ran = g.run();
        assert_eq!(ran.said, [7 * TURNS]);
        // A checked block leaves at its end.
        if engine == Engine::Translate && !checking() {
            assert!(ran.counters.entries < 1000, "{:?}", ran.counters);
        }
    }
}

/// The group's page loses its place in the vCPU's tables to others, in the middle of the block: sixteen pages share four ways. Then the rest
/// of the group is the interpreter's, and what it finds is right.
#[test]
fn a_group_that_loses_its_page_again_and_again() {
    const TURNS: u32 = 50_000;
    const AT: u64 = 0x1b_1000;
    const STEP: u64 = 4 << 20;
    let code = assemble(64, CODE, |a| {
        let (mut again, mut on) = (a.create_label(), a.create_label());
        a.mov(ebx, AT as u32)?;
        a.mov(rsi, AT + 2 * STEP)?;
        a.mov(ecx, TURNS)?;
        a.xor(eax, eax)?;
        a.set_label(&mut again)?;
        a.add(qword_ptr(rbx), rcx)?;
        a.add(rax, qword_ptr(rsi + 8))?;
        a.add(qword_ptr(rbx + 8), rax)?;
        a.xor(rax, qword_ptr(rbx + 16))?;
        a.add(rsi, STEP as i32)?;
        a.cmp(rsi, (AT + 18 * STEP) as i32)?;
        a.jb(on)?;
        a.sub(rsi, (16 * STEP) as i32)?;
        a.set_label(&mut on)?;
        a.dec(ecx)?;
        a.jnz(again)?;
        say(a, eax)?;
        a.shr(rax, 32)?;
        say(a, eax)?;
        exit(a)
    });
    let mut first = None;
    for engine in engines() {
        let g = Guest::new(engine, &code);
        // The first 2 MiB again, in large pages.
        (4..36).step_by(2).for_each(|n| g.word(LARGE + 8 * n, 0x87));
        g.word(AT + 16, 0x1234_5678_9abc_def0);
        let ran = g.run();
        let expect = first.get_or_insert_with(|| ran.said.clone());
        assert_eq!((&ran.said, g.peek(AT)), (&*expect, u64::from(TURNS) * u64::from(TURNS + 1) / 2));
        if engine == Engine::Translate {
            assert!(ran.counters.entries > u64::from(TURNS) / 16, "it was never lost: {:?}", ran.counters);
        }
    }
}
