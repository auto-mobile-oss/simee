//! Whole turns of a vCPU's loop: a processor's start as real bytes, traps and breakpoints.

use emu_x86cpu::{Activity, Event, Table};

use super::system::*;
use super::*;
use crate::{Stop, deliver, takes_interrupt, takes_nmi, turn};

fn go(s: &mut CpuState, ram: &mut Ram) -> Step {
    turn(s, ram, &Model::ANDROID).expect("no shutdown")
}

/// Puts code at RIP and runs `n` turns.
fn turns(s: &mut CpuState, ram: &mut Ram, code: &[u8], n: usize) {
    ram.poke(s.seg[seg::CS].base + s.rip, code);
    for _ in 0..n {
        go(s, ram);
    }
}

const fn handler(vector: u8) -> u64 {
    HANDLERS + 16 * vector as u64
}

/// Where a startup IPI sends an application processor, and its way to 64-bit code.
///
/// ```asm
/// .code16                       # at 9000:0
///   cli
///   mov ax, cs
///   mov ds, ax
///   lgdt [0x100]
///   mov eax, cr0
///   or al, 1
///   mov cr0, eax
///   ljmpl $0x30, $0x9001a
/// .code32
///   mov ax, 0x10
///   mov ds, ax
///   mov es, ax
///   mov ss, ax
///   mov esp, 0x8000
///   mov eax, 0x20               # PAE
///   mov cr4, eax
///   mov eax, 0x15000
///   mov cr3, eax
///   mov ecx, 0xc0000080         # EFER.LME
///   rdmsr
///   or eax, 0x100
///   wrmsr
///   mov eax, cr0
///   or eax, 0x80000000
///   mov cr0, eax
///   ljmpl $0x08, $0x9005c
/// .code64
///   xor eax, eax
///   mov ss, ax
///   lidt [rip + 0x14]
///   mov ax, 0x40
///   ltr ax
///   mov rsp, 0x7000
///   push 0x55
///   pop r15
///   sti
///   hlt
///   .word 0xfff
///   .quad 0x11000
/// ```
#[rustfmt::skip]
const START: [u8; 134] = [
    0xfa, 0x8c, 0xc8, 0x8e, 0xd8, 0x0f, 0x01, 0x16, 0x00, 0x01, 0x0f, 0x20, 0xc0, 0x0c, 0x01, 0x0f, 0x22, 0xc0, 0x66, 0xea, 0x1a, 0x00,
    0x09, 0x00, 0x30, 0x00, 0x66, 0xb8, 0x10, 0x00, 0x66, 0x8e, 0xd8, 0x66, 0x8e, 0xc0, 0x66, 0x8e, 0xd0, 0xbc, 0x00, 0x80, 0x00, 0x00,
    0xb8, 0x20, 0x00, 0x00, 0x00, 0x0f, 0x22, 0xe0, 0xb8, 0x00, 0x50, 0x01, 0x00, 0x0f, 0x22, 0xd8, 0xb9, 0x80, 0x00, 0x00, 0xc0, 0x0f,
    0x32, 0x0d, 0x00, 0x01, 0x00, 0x00, 0x0f, 0x30, 0x0f, 0x20, 0xc0, 0x0d, 0x00, 0x00, 0x00, 0x80, 0x0f, 0x22, 0xc0, 0xea, 0x5c, 0x00,
    0x09, 0x00, 0x08, 0x00, 0x31, 0xc0, 0x66, 0x8e, 0xd0, 0x0f, 0x01, 0x1d, 0x14, 0x00, 0x00, 0x00, 0x66, 0xb8, 0x40, 0x00, 0x0f, 0x00,
    0xd8, 0x48, 0xc7, 0xc4, 0x00, 0x70, 0x00, 0x00, 0x6a, 0x55, 0x41, 0x5f, 0xfb, 0xf4, 0xff, 0x0f, 0x00, 0x10, 0x01, 0x00, 0x00, 0x00,
    0x00, 0x00,
];

#[test]
fn an_application_processor_starts() {
    let (_, mut ram) = kernel();
    // A startup IPI with vector 90H, on a CPU that waited for one (SDM 11.4).
    let mut s = CpuState::reset(false);
    s.activity = Activity::Running;
    s.seg[seg::CS] = Segment { selector: 0x9000, base: 0x9_0000, ..s.seg[seg::CS] };
    s.rip = 0;
    ram.poke(0x9_0000, &START);
    ram.poke(0x9_0100, &[&GDT_LIMIT.to_le_bytes()[..], &(GDT as u32).to_le_bytes()].concat());
    let mut modes = vec![mode_of(&s)];
    let mut count = 0;
    while go(&mut s, &mut ram) != Step::Halt {
        if modes.last() != Some(&mode_of(&s)) {
            modes.push(mode_of(&s));
        }
        count += 1;
        assert!(count < 100, "lost at {:x}", s.rip);
    }
    assert_eq!(modes, [Mode::Bits16, Mode::Bits32, Mode::Bits64]);
    assert_eq!((count, s.rip, s.gpr[15], s.activity), (34, 0x9_007c, 0x55, Activity::Halted));
    assert_eq!(s.seg[seg::CS], Segment { selector: KCODE, attrs: 0xa09b, limit: u32::MAX, base: 0 });
    assert_eq!((s.idt, s.tr.base, s.cr3), (Table { base: IDT, limit: 0xfff }, TSS, 0x15000));
    // An interrupt wakes it.
    assert!(takes_interrupt(&s) && takes_nmi(&s));
    deliver(&mut s, &mut ram, Event::Interrupt(0x40)).expect("a good table");
    assert_eq!((s.rip, s.activity, ram.peek(s.gpr[4], 8)), (handler(0x40), Activity::Running, 0x9_007c));
}

#[test]
fn a_fault_goes_to_its_handler_with_rip_where_it_was() {
    let (mut s, mut ram) = user_mode();
    s.blocked.after_sti = true;
    // mov rax, cr0
    turns(&mut s, &mut ram, &[0x0f, 0x20, 0xc0], 1);
    assert_eq!((s.rip, ram.peek(RSP0 - 40, 8)), (handler(13), CODE));
    assert!(!s.blocked.after_sti);
    // No table: a shutdown.
    let (mut s, mut ram) = user_mode();
    s.idt.limit = 0;
    ram.poke(CODE, &[0x0f, 0x0b]);
    assert_eq!(turn(&mut s, &mut ram, &Model::ANDROID), Err(Stop::Shutdown));
}

#[test]
fn code_ends_at_its_limit_and_where_addresses_do() {
    let mut s = state(Mode::Bits32);
    s.seg[seg::CS].limit = CODE as u32 + 1;
    s.idt = Table { base: IDT32, limit: 0x7ff };
    s.gdt = protected().0.gdt;
    let mut ram = protected().1;
    // Two bytes fit, and then the third of `add eax, 1` doesn't.
    turns(&mut s, &mut ram, &[0x01, 0xc0], 1);
    assert_eq!(s.rip, CODE + 2);
    s.rip = CODE;
    turns(&mut s, &mut ram, &[0x83, 0xc0, 0x01], 1);
    assert_eq!(s.rip, handler(13));
    let (mut s, mut ram) = kernel();
    s.rip = (1 << 47) - 1;
    turns(&mut s, &mut ram, &[0x90], 1);
    assert_eq!(s.rip, 1 << 47);
    go(&mut s, &mut ram);
    assert_eq!((s.rip, ram.peek(s.gpr[4] + 8, 8)), (handler(13), 1 << 47));
}

/// The return address and the flags the #DB handler finds, and DR6.
fn trapped(s: &CpuState, ram: &Ram) -> Option<(u64, u64)> {
    (s.rip == handler(1)).then(|| (ram.peek(s.gpr[4], 8), s.dr[6] & 0xf00f))
}

const BS: u64 = 1 << 14;

#[test]
fn a_single_step_traps_after_an_instruction_that_began_with_tf() {
    let traps = |code: &[u8], prepare: &dyn Fn(&mut CpuState, &mut Ram)| {
        let (mut s, mut ram) = kernel();
        s.rflags |= rflags::TF;
        prepare(&mut s, &mut ram);
        turns(&mut s, &mut ram, code, 1);
        trapped(&s, &ram)
    };
    let nothing: &dyn Fn(&mut CpuState, &mut Ram) = &|_, _| {};
    assert_eq!(traps(&[0x90], nothing), Some((CODE + 1, BS)));
    // hlt: the trap wakes it at once.
    assert_eq!(traps(&[0xf4], nothing), Some((CODE + 1, BS)));
    // popfq that clears TF still traps, and one that sets it doesn't yet.
    assert_eq!(traps(&[0x9d], &|_, ram| ram.poke(STACK, &[2])), Some((CODE + 1, BS)));
    let sets = |s: &mut CpuState, ram: &mut Ram| {
        s.rflags &= !rflags::TF;
        ram.poke(STACK, &rflags::TF.to_le_bytes());
    };
    assert_eq!(traps(&[0x9d], &sets), None);
    // int3 went to its handler with TF off, and nothing is owed.
    assert_eq!(traps(&[0xcc], nothing), None);
    // A fault isn't followed by a trap.
    assert_eq!(traps(&[0x0f, 0x0b], nothing), None);
    // syscall goes by what FMASK left.
    assert_eq!(traps(&[0x0f, 0x05], nothing), None);
    assert_eq!(traps(&[0x0f, 0x05], &|s, _| s.msr.sfmask = 0), Some((0xffff_8000_0000_1000, BS)));
    // sysretq by what R11 has: the trap comes before the user's first instruction, unlike popfq's.
    for before in [0, rflags::TF] {
        for (loaded, trap) in [(0, None), (rflags::TF, Some((CODE + 0x100, BS)))] {
            let prepare = |s: &mut CpuState, _: &mut Ram| {
                s.rflags = s.rflags & !rflags::TF | before;
                (s.gpr[1], s.gpr[11]) = (CODE + 0x100, loaded);
            };
            assert_eq!(traps(&[0x48, 0x0f, 0x07], &prepare), trap, "{before:x} {loaded:x}");
        }
    }
}

#[test]
fn a_repeated_string_instruction_traps_at_each_iteration() {
    let (mut s, mut ram) = kernel();
    s.rflags |= rflags::TF;
    (s.gpr[1], s.gpr[7]) = (2, DATA);
    // rep stosb: RF is on in the middle of it, and off at the end.
    turns(&mut s, &mut ram, &[0xf3, 0xaa], 1);
    assert_eq!((trapped(&s, &ram), s.gpr[1]), (Some((CODE, BS)), 1));
    assert_eq!(ram.peek(s.gpr[4] + 16, 8) & rflags::RF, rflags::RF);
    goes(&mut s, &mut ram, &[0x48, 0xcf]);
    go(&mut s, &mut ram);
    assert_eq!((trapped(&s, &ram), s.gpr[1]), (Some((CODE + 2, BS)), 0));
    assert_eq!(ram.peek(s.gpr[4] + 16, 8) & rflags::RF, 0);
}

#[test]
fn a_load_of_ss_holds_traps_and_interrupts_for_one_instruction() {
    let (mut s, mut ram) = kernel();
    s.rflags |= rflags::TF | rflags::IF;
    s.gpr[0] = KDATA.into();
    // mov ss, ax; mov rsp, rbx
    turns(&mut s, &mut ram, &[0x8e, 0xd0, 0x48, 0x89, 0xdc], 1);
    assert_eq!((s.rip, takes_interrupt(&s), takes_nmi(&s)), (CODE + 2, false, false));
    s.gpr[3] = STACK;
    go(&mut s, &mut ram);
    assert_eq!(trapped(&s, &ram), Some((CODE + 5, BS)));
    // One iteration of a string instruction ends it.
    let (mut s, mut ram) = kernel();
    s.rflags |= rflags::TF;
    (s.gpr[0], s.gpr[1], s.gpr[7]) = (KDATA.into(), 3, DATA);
    turns(&mut s, &mut ram, &[0x8e, 0xd0, 0xf3, 0xaa], 2);
    assert_eq!((trapped(&s, &ram), s.gpr[1]), (Some((CODE + 2, BS)), 2));
    // mov ss, [rbx] on a breakpoint: it comes after the nop.
    let (mut s, mut ram) = kernel();
    (s.dr[0], s.dr[7], s.gpr[3]) = (DATA, enable(0, 3, 1), DATA);
    ram.poke(DATA, &KDATA.to_le_bytes());
    let start = (s.clone(), ram.clone());
    turns(&mut s, &mut ram, &[0x8e, 0x13, 0x90, 0x90], 1);
    assert_eq!(trapped(&s, &ram), Some((CODE + 3, 1)));
    // After an int3 it comes in the handler, whose own frame is where RSP was.
    let (mut s, mut ram) = start.clone();
    turns(&mut s, &mut ram, &[0x8e, 0x13, 0xcc], 1);
    assert_eq!(trapped(&s, &ram), Some((handler(3), 1)));
    assert_eq!(ram.peek(ram.peek(s.gpr[4] + 24, 8), 8), CODE + 3);
    // Not after a ud2 or an int1.
    let (mut s, mut ram) = start.clone();
    turns(&mut s, &mut ram, &[0x8e, 0x13, 0x0f, 0x0b], 1);
    assert_eq!((s.rip, s.dr[6] & 0xf), (handler(6), 0));
    let (mut s, mut ram) = start;
    turns(&mut s, &mut ram, &[0x8e, 0x13, 0xf1], 1);
    assert_eq!(trapped(&s, &ram), Some((CODE + 3, 0)));
}

#[test]
fn an_int1_is_no_breakpoint() {
    let (mut s, mut ram) = kernel();
    s.dr[6] |= 5;
    turns(&mut s, &mut ram, &[0xf1], 1);
    assert_eq!(trapped(&s, &ram), Some((CODE + 1, 0)));
}

#[test]
fn sti_and_hlt_leave_no_gap() {
    let (mut s, mut ram) = kernel();
    turns(&mut s, &mut ram, &[0xfb, 0xf4], 1);
    assert!(!takes_interrupt(&s));
    go(&mut s, &mut ram);
    assert!(takes_interrupt(&s) && s.activity == Activity::Halted);
}

/// DR7 for breakpoint `n`: what it watches and its length field.
const fn enable(n: u32, kind: u64, len: u64) -> u64 {
    0x400 | 1 << (2 * n) | (kind | len << 2) << (16 + 4 * n)
}

#[test]
fn an_instruction_breakpoint_is_a_fault_and_rf_passes_it() {
    let (mut s, mut ram) = kernel();
    (s.dr[2], s.dr[7]) = (CODE + 1, enable(2, 0, 0));
    s.dr[6] |= 3;
    turns(&mut s, &mut ram, &[0x90, 0x90, 0x90], 2);
    assert_eq!(trapped(&s, &ram), Some((CODE + 1, 4)));
    // The handler has to set RF itself.
    assert_eq!(ram.peek(s.gpr[4] + 16, 8) & rflags::RF, 0);
    let image = ram.peek(s.gpr[4] + 16, 8) | rflags::RF;
    ram.poke(s.gpr[4] + 16, &image.to_le_bytes());
    goes(&mut s, &mut ram, &[0x48, 0xcf]);
    go(&mut s, &mut ram);
    assert_eq!((s.rip, s.rflags & rflags::RF), (CODE + 2, 0));
}

#[test]
fn a_data_breakpoint_traps_after_the_access() {
    // mov [rbx], eax; mov eax, [rbx]; push rax; cmpxchg [rbx], ecx that fails, and lock cmpxchg.
    let (write, read) = (&[0x89, 0x03][..], &[0x8b, 0x03][..]);
    for (kind, len, at, code, hits) in [
        (1, 3, DATA, write, true),
        (1, 0, DATA + 3, write, true),
        (1, 0, DATA + 4, write, false),
        // The address loses its low bits to the length.
        (1, 3, DATA + 3, write, true),
        (1, 2, DATA - 8, write, false),
        (1, 3, DATA, read, false),
        (3, 3, DATA, read, true),
        (3, 3, DATA, write, true),
        (0, 0, DATA, write, false),
        (2, 3, DATA, write, false),
        (1, 2, STACK - 8, &[0x50], true),
        (1, 3, DATA, &[0x0f, 0xb1, 0x0b], true),
        (1, 3, DATA, &[0xf0, 0x0f, 0xb1, 0x0b], true),
        // enter 32, 0, which pushes RBP and checks the new top; and by that push.
        (1, 2, STACK - 40, &[0xc8, 0x20, 0, 0], false),
        (1, 2, STACK - 8, &[0xc8, 0x20, 0, 0], true),
    ] {
        let (mut s, mut ram) = kernel();
        (s.dr[1], s.dr[7], s.gpr[3], s.gpr[0]) = (at, enable(1, kind, len), DATA, 1);
        turns(&mut s, &mut ram, code, 1);
        let expected = hits.then_some((CODE + code.len() as u64, 2));
        assert_eq!(trapped(&s, &ram), expected, "{kind} {len} at {at:x}: {code:x?}");
    }
    // `rep stosb` stops where it met it.
    let (mut s, mut ram) = kernel();
    ram.plain = true;
    (s.dr[0], s.dr[7], s.gpr[1], s.gpr[7]) = (DATA + 5, enable(0, 1, 0), 100, DATA);
    turns(&mut s, &mut ram, &[0xf3, 0xaa], 6);
    assert_eq!((trapped(&s, &ram), s.gpr[1]), (Some((CODE, 1)), 94));
    // A port, with CR4.DE.
    for (extensions, hits) in [(0, None), (cr4::DE, Some((CODE + 2, 8)))] {
        let (mut s, mut ram) = kernel();
        s.cr4 |= extensions;
        (s.dr[3], s.dr[7]) = (0x80, enable(3, 2, 0));
        turns(&mut s, &mut ram, &[0xe6, 0x80], 1);
        assert_eq!(trapped(&s, &ram), hits);
    }
}

/// The #DB handler can use the debug registers that DR7.GD guards.
#[test]
fn general_detect_is_off_in_its_handler() {
    let (mut s, mut ram) = kernel();
    s.dr[7] |= 1 << 13;
    turns(&mut s, &mut ram, &[0x0f, 0x21, 0xc0], 1);
    assert_eq!(trapped(&s, &ram), Some((CODE, 1 << 13)));
    assert_eq!(s.dr[7], 0x400);
    // No RF in the frame, though it is a fault: as four CPUs do, and not as the manual says.
    assert_eq!(ram.peek(s.gpr[4] + 16, 8) & rflags::RF, 0);
}
