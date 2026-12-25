//! Delivery through each kind of IDT with a fault planted at each step, and IRET back.

use emu_x86cpu::{Activity, Event};

use super::system::*;
use super::*;
use crate::deliver::{Entry, enter_handler};
use crate::{Refusal, Stop, deliver};

const fn handler(vector: u8) -> u64 {
    HANDLERS + 16 * vector as u64
}

/// `n` values of `size` bytes from `at` up.
fn values(ram: &Ram, at: u64, size: usize, n: u64) -> Vec<u64> {
    (0..n).map(|i| ram.peek(at + i * size as u64, size)).collect()
}

/// A gate's name in an error code, for a delivery the program didn't ask for.
const fn named(vector: u8) -> u32 {
    vector as u32 * 8 + 3
}

const PF: Exception = Exception::page_fault(6, 0x1234);

#[test]
fn an_interrupt_from_user_mode() {
    let (mut s, mut ram) = user_mode();
    s.rflags |= rflags::CF | rflags::TF | rflags::NT | rflags::AC | rflags::DF;
    (s.blocked.after_sti, s.blocked.after_mov_ss, s.activity) = (true, true, Activity::Halted);
    let before = s.clone();
    deliver(&mut s, &mut ram, Event::Interrupt(0x31)).expect("a good table");
    assert_eq!((s.rip, s.cpl(), s.gpr[4]), (handler(0x31), 0, RSP0 - 40));
    assert_eq!(values(&ram, RSP0 - 40, 8, 5), [CODE, UCODE.into(), before.rflags, STACK, UDATA.into()]);
    assert_eq!(s.rflags, before.rflags & !(rflags::IF | rflags::TF | rflags::NT));
    assert_eq!((s.seg[seg::CS].selector, s.seg[seg::CS].attrs, s.seg[seg::SS].selector), (KCODE, 0xa09b, 0));
    assert_eq!((s.blocked, s.activity), (Default::default(), Activity::Running));
    // Nothing is the user's access, though the state was the user's.
    assert!(ram.by.iter().all(|&(at, by)| by == if at > HANDLERS { By::Supervisor } else { By::Implicit }), "{:x?}", ram.by);
    // The way back.
    goes(&mut s, &mut ram, &[0x48, 0xcf]);
    assert_eq!(s, CpuState { blocked: Default::default(), activity: Activity::Running, ..before });
}

#[test]
fn an_exception_in_the_kernel_stays_on_its_stack_aligned() {
    for sp in [STACK, STACK + 8, STACK + 15] {
        let (mut s, mut ram) = kernel();
        s.gpr[4] = sp;
        s.rflags |= rflags::IF;
        deliver(&mut s, &mut ram, Event::Exception(PF)).expect("a good table");
        assert_eq!((s.rip, s.gpr[4], s.cr2), (handler(14), (sp & !15) - 48, 0x1234));
        // RF, so that a breakpoint on the instruction doesn't hit again.
        assert_eq!(values(&ram, s.gpr[4], 8, 6), [6, CODE, 8, rflags::ONE | rflags::IF | rflags::RF, sp, 0x10]);
        assert_eq!(s.seg[seg::SS].selector, 0x10, "SS only changes with the CPL");
        assert_eq!(ram.flushes, [Flush::Page { va: 0x1234, pcid: 0 }]);
    }
}

#[test]
fn a_gate_picks_its_stack_and_whether_interrupts_stay_on() {
    for (ist, top) in [(1, IST1), (2, IST2 & !15)] {
        for (mut s, mut ram) in [kernel(), user_mode()] {
            s.rflags |= rflags::IF;
            let level = s.cpl();
            set_gate(&mut ram, 2, gate(0xf, 0, KCODE, 0xffff_8000_1234_5678, ist));
            deliver(&mut s, &mut ram, Event::Nmi).expect("a good table");
            assert_eq!((s.rip, s.gpr[4]), (0xffff_8000_1234_5678, top - 40));
            assert!(s.blocked.nmi && s.rflags & rflags::IF != 0);
            assert_eq!(s.seg[seg::SS].selector, if level == 0 { 0x10 } else { 0 });
        }
    }
}

#[test]
fn rf_in_the_pushed_flags() {
    let gp = Event::Exception(GP0);
    let debug = Event::Exception(Exception::debug());
    for (event, before, pushed) in [
        (gp, false, true),
        (Event::Exception(UD), false, true),
        (Event::Exception(Exception::double_fault()), false, true),
        (debug, false, false),
        (debug, true, true),
        (Event::Interrupt(0x20), false, false),
        // In the middle of a repeated string instruction.
        (Event::Interrupt(0x20), true, true),
        (Event::Software(0x80, 2), true, false),
    ] {
        let (mut s, mut ram) = kernel();
        s.rflags |= if before { rflags::RF } else { 0 };
        deliver(&mut s, &mut ram, event).expect("a good table");
        let code = if matches!(event, Event::Exception(e) if e.code.is_some()) { 8 } else { 0 };
        assert_eq!(ram.peek(s.gpr[4] + code + 16, 8) & rflags::RF != 0, pushed, "{event:?} {before}");
        assert_eq!(s.rflags & rflags::RF, 0);
    }
}

/// Delivers vector 0x20, which has to fail and change nothing.
fn refused(s: &CpuState, ram: &Ram) -> Exception {
    let (mut after, mut ram_after) = (s.clone(), ram.clone());
    let entry = Entry { ext: 1, software: false, rip: s.rip, flags: s.rflags, vector: 0x20, code: Some(9) };
    let Err(Refusal::Fault(error)) = enter_handler(&mut after, &mut ram_after, &entry) else { panic!("no fault") };
    assert_eq!((&after, &ram_after), (s, ram), "changed before {error:?}");
    error
}

#[test]
fn a_fault_at_each_push_leaves_everything() {
    for (s, ram) in [kernel(), user_mode(), protected(), protected_user(), virtual_8086(0)] {
        let long = s.in_long_mode();
        // A code of 9, and the pushes there are.
        let (size, n) = if long {
            (8, 6)
        } else {
            (
                4,
                if s.is_virtual_8086() {
                    10
                } else if s.cpl() == 3 {
                    6
                } else {
                    4
                },
            )
        };
        let top = if s.cpl() == 3 { RSP0 } else { STACK };
        for push in 1..=n {
            let mut ram = ram.clone();
            // This one and all below it: the first tried is named.
            ram.no_write.extend(top - n * size..top - push * size + size);
            assert_eq!(refused(&s, &ram), Exception::page_fault(2, top - push * size), "push {push}");
        }
    }
}

#[test]
fn a_bad_gate_or_what_it_names_is_refused() {
    let named = named(0x20);
    let code = |selector: u16| u32::from(selector) | 1;
    let at = handler(0x20);
    let cases = [
        // A 32-bit gate, a call gate, one that isn't present.
        (gate(6, 0, KCODE, at, 0), Exception::protection(named)),
        (gate(0xc, 0, KCODE, at, 0), Exception::protection(named)),
        ([0; 16], Exception::protection(named)),
        (gate(0xe, 0, 0, at, 0), Exception::protection(1)),
        (gate(0xe, 0, 0xfff8, at, 0), Exception::protection(0xfff9)),
        (gate(0xe, 0, KDATA, at, 0), Exception::protection(code(KDATA))),
        (gate(0xe, 0, KCODE32, at, 0), Exception::protection(code(KCODE32))),
        (gate(0xe, 0, BOTH, at, 0), Exception::protection(code(BOTH))),
        (gate(0xe, 0, ABSENT_CODE, at, 0), Exception::not_present(code(ABSENT_CODE))),
        (gate(0xe, 0, KCODE, 1 << 47, 0), Exception::protection(1)),
        // IST7, past the TSS's end here.
        (gate(0xe, 0, KCODE, at, 7), Exception::invalid_tss(code(TASK))),
    ];
    for (mut s, ram) in [kernel(), user_mode()] {
        s.tr.limit = 0x53;
        for (gate, wrong) in cases {
            let mut ram = ram.clone();
            set_gate(&mut ram, 0x20, gate);
            assert_eq!(refused(&s, &ram), wrong, "{gate:x?}");
        }
        let mut absent = gate(0xe, 0, KCODE, at, 0);
        absent[5] &= 0x7f;
        let mut ram = ram.clone();
        set_gate(&mut ram, 0x20, absent);
        assert_eq!(refused(&s, &ram), Exception::not_present(named));
        s.idt.limit = 0x20e;
        assert_eq!(refused(&s, &ram), Exception::protection(named));
    }
    // Less privileged code than the CPL.
    let (s, mut ram) = kernel();
    set_gate(&mut ram, 0x20, gate(0xe, 0, UCODE, at, 0));
    assert_eq!(refused(&s, &ram), Exception::protection(code(UCODE & !3)));
    // A stack that isn't canonical.
    let (mut s, mut ram) = user_mode();
    ram.poke(TSS + 4, &(1u64 << 47 | 0x100).to_le_bytes());
    assert_eq!(refused(&s, &ram), Exception::stack(1));
    // Conforming code runs at CPL 3, on the user's stack.
    set_gate(&mut ram, 0x20, gate(0xe, 0, CONFORMING, at, 0));
    deliver(&mut s, &mut ram, Event::Interrupt(0x20)).expect("a good gate");
    assert_eq!((s.cpl(), s.gpr[4], s.seg[seg::CS].selector), (3, STACK - 40, CONFORMING | 3));
}

#[test]
fn software_interrupts_ask_the_gates_dpl() {
    let (start, ram) = user_mode();
    // int 0x80, int3 and int1 return behind themselves.
    for (bytes, vector) in [(&[0xcd, 0x80][..], 0x80), (&[0xcc], 3), (&[0xf1], 1)] {
        let (mut s, mut ram) = (start.clone(), ram.clone());
        goes(&mut s, &mut ram, bytes);
        assert_eq!((s.rip, s.cpl()), (handler(vector), 0));
        assert_eq!(ram.peek(RSP0 - 40, 8), CODE + bytes.len() as u64);
    }
    // Of the program's own doing: no EXT bit.
    assert_eq!(fault(&start, &ram, &[0xcd, 0x21]), Exception::protection(0x21 * 8 + 2));
    let mut short = start.clone();
    short.idt.limit = 0x7ff;
    assert_eq!(fault(&short, &ram, &[0xcd, 0x80]), Exception::protection(0x80 * 8 + 2));
    // That fault goes to its own handler, with RIP on the instruction.
    let (mut s, mut ram) = (start.clone(), ram);
    deliver(&mut s, &mut ram, Event::Software(0x21, 2)).expect("#GP's handler");
    assert_eq!((s.rip, values(&ram, RSP0 - 48, 8, 2)), (handler(13), vec![0x21 * 8 + 2, CODE]));
    // into, with and without OF.
    let (mut s, mut ram) = compatibility();
    ok(&mut s, &mut ram, &[0xce]);
    s.rflags |= rflags::OF;
    goes(&mut s, &mut ram, &[0xce]);
    assert_eq!((s.rip, s.is_64bit()), (handler(4), true));
}

/// Table 7-5: what a fault does while another is delivered.
#[test]
fn two_faults_at_once() {
    use vector::{DE, DF, GP, NP};
    // The first event, the vectors whose gates are missing, and the handler that runs, if any.
    let interrupt = Event::Interrupt(0x20);
    let exception = Event::Exception;
    for (event, missing, runs) in [
        (interrupt, &[0x20][..], Some(NP)),
        (interrupt, &[0x20, NP], Some(DF)),
        (interrupt, &[0x20, NP, DF], None),
        (exception(UD), &[vector::UD], Some(NP)),
        (exception(GP0), &[GP], Some(DF)),
        (exception(Exception::divide()), &[DE], Some(DF)),
        (exception(PF), &[vector::PF], Some(DF)),
        (exception(PF), &[vector::PF, DF], None),
        (exception(Exception::double_fault()), &[DF], None),
    ] {
        let (mut s, mut ram) = user_mode();
        for &v in missing {
            let mut gate = gate(0xe, 0, KCODE, handler(v), 0);
            gate[5] &= 0x7f;
            set_gate(&mut ram, v, gate);
        }
        let ran = deliver(&mut s, &mut ram, event);
        if let Some(vector) = runs {
            assert_eq!((ran, s.rip), (Ok(()), handler(vector)), "{event:?} {missing:?}");
            assert_eq!(ram.peek(RSP0 - 48, 8), if vector == DF { 0 } else { (missing[0] as u64) * 8 + 3 });
        } else {
            assert_eq!((ran, s.activity, s.rip), (Err(Stop::Shutdown), Activity::Shutdown, CODE), "{event:?} {missing:?}");
        }
    }
}

/// The same with page faults, on a kernel stack that isn't there.
#[test]
fn a_page_fault_while_delivering() {
    let lost = |event| {
        let (mut s, mut ram) = user_mode();
        ram.no_write.extend(RSP0 - 48..RSP0);
        for v in [vector::PF, vector::DF] {
            set_gate(&mut ram, v, gate(0xe, 0, KCODE, handler(v), if v == vector::PF { 1 } else { 2 }));
        }
        deliver(&mut s, &mut ram, event).expect("a handler with a stack");
        (s.rip, s.cr2)
    };
    // After a contributory exception a page fault is delivered as one; after a page fault it is a double fault.
    assert_eq!(lost(Event::Exception(GP0)), (handler(14), RSP0 - 8));
    assert_eq!(lost(Event::Interrupt(0x20)), (handler(14), RSP0 - 8));
    let (mut s, mut ram) = user_mode();
    ram.no_write.extend(RSP0 - 48..RSP0);
    set_gate(&mut ram, 8, gate(0xe, 0, KCODE, handler(8), 2));
    deliver(&mut s, &mut ram, Event::Exception(PF)).expect("a handler with a stack");
    assert_eq!((s.rip, s.cr2, s.gpr[4]), (handler(8), RSP0 - 8, (IST2 & !15) - 48));
}

#[test]
fn every_iret_lets_nmis_in_again() {
    let (mut s, mut ram) = kernel();
    deliver(&mut s, &mut ram, Event::Nmi).expect("a good table");
    assert!(s.blocked.nmi && !crate::takes_nmi(&s));
    let mut fails = s.clone();
    ram.poke(fails.gpr[4] + 8, &KDATA.to_le_bytes());
    assert_eq!(run(&mut fails, &mut ram, &[0x48, 0xcf]), Err(Exception::protection(KDATA.into())));
    s.blocked.nmi = false;
    assert_eq!(fails, s);
}

/// 32-bit protected mode's frames, by 32- and 16-bit gates.
#[test]
fn protected_mode_delivers_32_and_16_bit_frames() {
    let (mut s, mut ram) = protected();
    deliver(&mut s, &mut ram, Event::Exception(GP0)).expect("a good table");
    assert_eq!((s.rip, s.gpr[4], s.seg[seg::SS].selector), (handler(13), STACK - 16, KDATA));
    assert_eq!(values(&ram, STACK - 16, 4, 4), [0, CODE, KCODE32.into(), rflags::ONE | rflags::RF]);

    let (start, mut ram) = protected_user();
    let mut s = start.clone();
    deliver(&mut s, &mut ram, Event::Interrupt(0x20)).expect("a good table");
    assert_eq!((s.gpr[4], s.cpl(), s.seg[seg::SS].selector), (RSP0 - 20, 0, KDATA));
    assert_eq!(values(&ram, RSP0 - 20, 4, 5), [CODE, UCODE32.into(), rflags::ONE, STACK, UDATA.into()]);
    goes(&mut s, &mut ram, &[0xcf]);
    assert_eq!(s, start);

    ram.poke(IDT32 + 8 * 0x20, &gate(7, 0, KCODE32, 0x1_5000, 0)[..8]);
    deliver(&mut s, &mut ram, Event::Interrupt(0x20)).expect("a good table");
    assert_eq!((s.rip, s.gpr[4]), (0x5000, RSP0 - 10));
    assert_eq!(values(&ram, RSP0 - 10, 2, 5), [CODE, UCODE32.into(), 2, STACK, UDATA.into()]);
    goes(&mut s, &mut ram, &[0x66, 0xcf]);
    assert_eq!(s, start);

    // SS0 has to be a stack for CPL 0: #TS names it, or #SS when it isn't there.
    for (ss0, wrong) in [
        (0, Exception::invalid_tss(1)),
        (UDATA, Exception::invalid_tss(0x21)),
        (KCODE, Exception::invalid_tss(9)),
        (ABSENT, Exception::stack(0x79)),
    ] {
        ram.poke(TSS32 + 8, &ss0.to_le_bytes());
        assert_eq!(refused(&start, &ram), wrong, "{ss0:x}");
    }
    // A new stack too small names its selector.
    set_descriptor(&mut ram, KDATA, descriptor(0, 0x100, 0x93, 4));
    ram.poke(TSS32 + 8, &KDATA.to_le_bytes());
    assert_eq!(refused(&start, &ram), Exception::stack(0x11));
}

#[test]
fn virtual_8086_mode_and_back() {
    let (mut start, mut ram) = virtual_8086(3);
    for (n, selector) in [(seg::CS, 0x100), (seg::SS, 0x200), (seg::DS, 0x300), (seg::ES, 0x400), (seg::FS, 0x500), (seg::GS, 0x600)] {
        start.seg[n] = Segment { selector, base: u64::from(selector) << 4, ..start.seg[n] };
    }
    let mut s = start.clone();
    goes(&mut s, &mut ram, &[0xcd, 0x80]);
    assert_eq!((s.rip, s.cpl(), s.is_virtual_8086(), s.gpr[4]), (handler(0x80), 0, false, RSP0 - 36));
    let flags = start.rflags;
    assert_eq!(values(&ram, RSP0 - 36, 4, 9), [CODE + 2, 0x100, flags, STACK, 0x200, 0x400, 0x300, 0x500, 0x600]);
    assert_eq!(s.seg[seg::DS], Segment::default());
    goes(&mut s, &mut ram, &[0xcf]);
    assert_eq!(s, CpuState { rip: CODE + 2, ..start });
    // Below IOPL 3 `int n` is the monitor's, but not `int3`.
    let (mut s, mut ram) = virtual_8086(0);
    assert_eq!(fault(&s, &ram, &[0xcd, 0x80]), GP0);
    assert_eq!(fault(&s, &ram, &[0xcf]), GP0);
    goes(&mut s, &mut ram, &[0xcc]);
    assert_eq!(s.rip, handler(3));
}

#[test]
fn real_mode_interrupts() {
    let mut s = state(Mode::Bits16);
    let mut ram = Ram::default();
    s.idt.limit = 0x3ff;
    s.rflags |= rflags::IF | rflags::CF;
    ram.poke(0x21 * 4, &[0x34, 0x12, 0, 0x20]);
    let start = s.clone();
    goes(&mut s, &mut ram, &[0xcd, 0x21]);
    assert_eq!((s.seg[seg::CS].base, s.rip, s.gpr[4], s.rflags), (0x20000, 0x1234, STACK - 6, rflags::ONE | rflags::CF));
    assert_eq!(values(&ram, STACK - 6, 2, 3), [CODE + 2, 0, start.rflags]);
    goes(&mut s, &mut ram, &[0xcf]);
    assert_eq!(s, CpuState { rip: CODE + 2, ..start.clone() });
    // An exception pushes no code; no table at all is a shutdown.
    ram.poke(13 * 4, &[0x34, 0x12, 0, 0x20]);
    deliver(&mut s, &mut ram, Event::Exception(GP0)).expect("a good table");
    assert_eq!(s.gpr[4], STACK - 6);
    s.idt.limit = 0;
    assert_eq!(deliver(&mut s, &mut ram, Event::Nmi), Err(Stop::Shutdown));
}

// IRET.

/// A frame for IRETQ at the stack pointer.
fn frame(s: &CpuState, ram: &mut Ram, frame: [u64; 5]) {
    ram.poke(s.gpr[4], &frame.map(u64::to_le_bytes).concat());
}

const IRETQ: [u8; 2] = [0x48, 0xcf];

#[test]
fn iret_checks_what_it_returns_to() {
    let gp = |selector: u16| Some(Exception::protection((selector & !3).into()));
    for (cs, ss, rip, wrong) in [
        (UCODE, UDATA, CODE, None),
        (UCODE32, UDATA, CODE, None),
        (KCODE, KDATA, CODE, None),
        // Null is a stack for 64-bit code below CPL 3 only.
        (KCODE, 0, CODE, None),
        (KCODE, 1, CODE, Some(GP0)),
        (UCODE, 3, CODE, Some(GP0)),
        (KCODE32, 0, CODE, Some(GP0)),
        (0, KDATA, CODE, Some(GP0)),
        (KDATA, KDATA, CODE, gp(KDATA)),
        // RPL 3 for code of DPL 0, and the other way round.
        (KCODE | 3, UDATA, CODE, gp(KCODE)),
        (UCODE & !3, KDATA, CODE, gp(UCODE)),
        (CONFORMING | 3, UDATA, CODE, None),
        (BOTH, KDATA, CODE, gp(BOTH)),
        (ABSENT_CODE, KDATA, CODE, Some(Exception::not_present(ABSENT_CODE.into()))),
        (UCODE, KDATA, CODE, gp(KDATA)),
        (UCODE, UDATA & !3, CODE, gp(UDATA)),
        (UCODE, UCODE, CODE, gp(UCODE)),
        (KCODE, ABSENT, CODE, Some(Exception::stack(ABSENT.into()))),
        (UCODE, UDATA, 1 << 47, Some(GP0)),
    ] {
        let (mut s, mut ram) = kernel();
        frame(&s, &mut ram, [rip, cs.into(), 2, 0x7770, ss.into()]);
        if let Some(wrong) = wrong {
            assert_eq!(fault(&s, &ram, &IRETQ), wrong, "{cs:x} {ss:x} {rip:x}");
        } else {
            goes(&mut s, &mut ram, &IRETQ);
            assert_eq!((s.seg[seg::CS].selector, s.seg[seg::SS].selector, s.rip, s.gpr[4]), (cs, ss, rip, 0x7770));
            assert_eq!(s.cpl(), (cs & 3) as u8);
        }
    }
    // Only the low half of the offset counts in 32-bit code.
    let (mut s, mut ram) = kernel();
    frame(&s, &mut ram, [1 << 32 | CODE, UCODE32.into(), 2, 0x7770, UDATA.into()]);
    goes(&mut s, &mut ram, &IRETQ);
    assert_eq!(s.rip, CODE);
    // One that isn't canonical is refused on the way to an outer level, and only there.
    let odd = 0x1234_0000_0000_0000 | CODE;
    let (s, mut ram) = kernel();
    frame(&s, &mut ram, [odd, UCODE32.into(), 2, 0x7770, UDATA.into()]);
    assert_eq!(fault(&s, &ram, &IRETQ), GP0);
    let (mut s, mut ram) = user_mode();
    frame(&s, &mut ram, [odd, UCODE32.into(), 2, 0x7770, UDATA.into()]);
    goes(&mut s, &mut ram, &IRETQ);
    assert_eq!(s.rip, CODE);
    // Not to a more privileged level.
    let (s, mut ram) = user_mode();
    frame(&s, &mut ram, [CODE, KCODE.into(), 2, STACK, KDATA.into()]);
    assert_eq!(fault(&s, &ram, &IRETQ), Exception::protection(KCODE.into()));
}

#[test]
fn a_fault_at_each_pop_of_an_iret_leaves_everything() {
    for n in 0..5 {
        let (s, mut ram) = kernel();
        frame(&s, &mut ram, [CODE, UCODE.into(), 2, STACK, UDATA.into()]);
        ram.no_read.insert(STACK + 8 * n);
        assert_eq!(fault(&s, &ram, &IRETQ), Exception::page_fault(0, STACK + 8 * n));
    }
    // The flags are read first, and by a retfq the selector.
    let (s, mut ram) = kernel();
    ram.no_read.extend(STACK..STACK + 24);
    assert_eq!(fault(&s, &ram, &IRETQ).address, Some(STACK + 16));
    assert_eq!(fault(&s, &ram, &[0x48, 0xcb]).address, Some(STACK + 8));
    let (s, mut ram) = virtual_8086(3);
    ram.no_read.insert(STACK + 4);
    assert_eq!(fault(&s, &ram, &[0x66, 0xcf]).address, Some(STACK + 4));
}

#[test]
fn iret_loads_the_flags_its_privilege_may() {
    use rflags::*;
    let all = DEFINED | ONE;
    // At CPL 0, at CPL 3, and there with IOPL 3. VM never, in long mode.
    for (cpl, iopl, loaded) in
        [(0, 0, DEFINED & !VM), (3, 0, DEFINED & !(VM | IOPL | IF | VIF | VIP)), (3, IOPL, DEFINED & !(VM | IOPL | VIF | VIP))]
    {
        for (before, image) in [(0, all), (IF | ARITHMETIC | AC | ID | DF, ONE)] {
            let (mut s, mut ram) = if cpl == 0 { kernel() } else { user_mode() };
            s.rflags = ONE | before | iopl;
            let (cs, ss) = if cpl == 0 { (KCODE, KDATA) } else { (UCODE, UDATA) };
            frame(&s, &mut ram, [CODE, cs.into(), image, STACK, ss.into()]);
            let expected = s.rflags & !loaded | image & loaded;
            goes(&mut s, &mut ram, &IRETQ);
            assert_eq!(s.rflags, expected, "CPL {cpl} from {before:x} to {image:x}");
        }
    }
    // 16 bits leave the rest.
    let (mut s, mut ram) = kernel();
    s.rflags |= AC | ID;
    ram.poke(STACK, &[CODE as u16, KCODE, 0xffff, STACK as u16, KDATA].map(u16::to_le_bytes).concat());
    goes(&mut s, &mut ram, &[0x66, 0xcf]);
    assert_eq!(s.rflags, DEFINED & 0xffff | ONE | AC | ID);
}

#[test]
fn iret_with_nt_is_refused_in_long_mode() {
    for (mut s, mut ram) in [kernel(), user_mode()] {
        s.rflags |= rflags::NT;
        frame(&s, &mut ram, [CODE, UCODE.into(), 2, STACK, UDATA.into()]);
        assert_eq!(fault(&s, &ram, &IRETQ), GP0);
    }
}

/// The upper half of ESP stays the kernel's on the way to a 16-bit stack: what Linux calls espfix.
#[test]
fn a_16_bit_stack_keeps_the_rest_of_rsp() {
    let (mut s, mut ram) = kernel();
    s.gpr[4] = 0xffff_8000_1234_0000;
    frame(&s, &mut ram, [CODE, UCODE32.into(), 2, 0x9999_7770, USTACK16.into()]);
    goes(&mut s, &mut ram, &IRETQ);
    assert_eq!(s.gpr[4], 0xffff_8000_1234_7770);
    let (mut s, mut ram) = kernel();
    frame(&s, &mut ram, [CODE, UCODE32.into(), 2, 0x1_9999_7770, UDATA.into()]);
    goes(&mut s, &mut ram, &IRETQ);
    assert_eq!(s.gpr[4], 0x9999_7770);
}

#[test]
fn iret_inside_compatibility_mode_leaves_the_stack_segment() {
    let (mut s, mut ram) = compatibility();
    ram.poke(STACK, &[0x2000u32, UCODE32.into(), 2].map(u32::to_le_bytes).concat());
    goes(&mut s, &mut ram, &[0xcf]);
    assert_eq!((s.rip, s.gpr[4], s.cpl()), (0x2000, STACK + 12, 3));
}

/// `Ram` refuses one access that goes on at 0.
#[test]
fn a_frame_or_a_gate_across_the_top_of_memory_is_two_accesses() {
    let (mut s, mut ram) = kernel();
    s.gpr[4] = 0x10;
    let event = Event::Exception(GP0);
    let mut before = ram.clone();
    deliver(&mut s, &mut ram, event).expect("a good table");
    assert_eq!((s.rip, s.gpr[4]), (handler(13), 0x20u64.wrapping_neg()));
    assert_eq!(values(&ram, 0x20u64.wrapping_neg(), 8, 4), [0, CODE, KCODE.into(), rflags::ONE | rflags::RF]);
    assert_eq!(values(&ram, 0, 8, 2), [0x10, KDATA.into()]);
    // The push at 0 fails, and nothing has been written.
    let (mut s, _) = kernel();
    s.gpr[4] = 0x10;
    before.no_write.insert(3);
    let untouched = before.clone();
    let entry = Entry { ext: 1, software: false, rip: s.rip, flags: s.rflags, vector: 0x20, code: None };
    assert_eq!(enter_handler(&mut s, &mut before, &entry), Err(Refusal::Fault(Exception::page_fault(2, 3))));
    assert_eq!(before, untouched);

    // Gate 0's second half is at 0.
    let (mut s, mut ram) = kernel();
    let gate = gate(0xe, 0, KCODE, 0xffff_8000_0000_0040, 0);
    s.idt.base = 8u64.wrapping_neg();
    ram.poke(s.idt.base, &gate);
    deliver(&mut s, &mut ram, Event::Interrupt(0)).expect("a good gate");
    assert_eq!(s.rip, 0xffff_8000_0000_0040);
}
