//! Control and debug registers, privileges, ports, system calls and MSRs, and the machine the system tests share:
//! a GDT, an IDT, a TSS and an LDT.

use emu_x86cpu::{Activity, Table, msr};

use super::*;

pub const GDT: u64 = 0x10000;
pub const IDT: u64 = 0x11000;
pub const TSS: u64 = 0x12000;
/// The 8-byte gates and the TSS of 32-bit protected mode.
pub const IDT32: u64 = 0x13000;
pub const TSS32: u64 = 0x14000;
pub const LDT: u64 = 0x15000;
/// Handler `v` is at `HANDLERS + 16 * v`.
pub const HANDLERS: u64 = 0x2_0000;
/// The TSS's stacks: RSP0, IST1, and IST2, which isn't aligned.
pub const RSP0: u64 = 0x3_0000;
pub const IST1: u64 = 0x3_1000;
pub const IST2: u64 = 0x3_2008;

// Selectors. Null apart, those for CPL 3 have it as their RPL. STAR and `IA32_SYSENTER_CS` fit the order.
pub const KCODE: u16 = 0x08;
pub const KDATA: u16 = 0x10;
pub const UCODE32: u16 = 0x1b;
pub const UDATA: u16 = 0x23;
pub const UCODE: u16 = 0x2b;
pub const KCODE32: u16 = 0x30;
/// A 16-bit stack segment for CPL 3.
pub const USTACK16: u16 = 0x3b;
pub const TASK: u16 = 0x40;
pub const LOCAL: u16 = 0x50;
/// A 64-bit call gate for CPL 3, to KCODE.
pub const GATE: u16 = 0x60;
pub const CONFORMING: u16 = 0x70;
pub const ABSENT: u16 = 0x78;
pub const EXECUTE_ONLY: u16 = 0x80;
pub const READ_ONLY: u16 = 0x88;
/// Code with both L and D.
pub const BOTH: u16 = 0x90;
pub const KCODE16: u16 = 0x98;
pub const ABSENT_CODE: u16 = 0xa0;
/// Data nobody has touched: its accessed bit is off.
pub const FRESH: u16 = 0xa8;
/// A 32-bit call gate to KCODE32 with two parameters, for protected mode.
pub const GATE32: u16 = 0xb0;
/// A 32-bit TSS and a busy one.
pub const TASK32: u16 = 0xb8;
pub const BUSY: u16 = 0xc0;
pub const GDT_LIMIT: u16 = 0xcf;

/// A segment descriptor. `access` is P, DPL, S and the type; `flags` G, D, L and AVL.
pub fn descriptor(base: u32, limit: u32, access: u8, flags: u8) -> u64 {
    let (base, limit) = (u64::from(base), u64::from(limit));
    limit & 0xffff | (base & 0xff_ffff) << 16 | u64::from(access) << 40 | (limit >> 16) << 48 | u64::from(flags) << 52 | (base >> 24) << 56
}

pub fn gate(kind: u8, dpl: u8, selector: u16, offset: u64, ist: u8) -> [u8; 16] {
    let access = u64::from(0x80 | dpl << 5 | kind);
    let low = offset & 0xffff | u64::from(selector) << 16 | u64::from(ist) << 32 | access << 40 | (offset >> 16 & 0xffff) << 48;
    (u128::from(low) | u128::from(offset >> 32) << 64).to_le_bytes()
}

pub fn set_gate(ram: &mut Ram, vector: u8, gate: [u8; 16]) {
    ram.poke(IDT + 16 * u64::from(vector), &gate);
}

pub fn set_descriptor(ram: &mut Ram, selector: u16, value: u64) {
    ram.poke(GDT + u64::from(selector & !7), &value.to_le_bytes());
}

fn tables() -> Ram {
    let mut ram = Ram::default();
    let flat = |access, flags| descriptor(0, 0xf_ffff, access, flags);
    for (selector, value) in [
        (KCODE, flat(0x9b, 0xa)),
        (KDATA, flat(0x93, 0xc)),
        (UCODE32, flat(0xfb, 0xc)),
        (UDATA, flat(0xf3, 0xc)),
        (UCODE, flat(0xfb, 0xa)),
        (KCODE32, flat(0x9b, 0xc)),
        (USTACK16, descriptor(0, 0xffff, 0xf3, 0)),
        (TASK, descriptor(TSS as u32, 0x67, 0x89, 0)),
        (LOCAL, descriptor(LDT as u32, 0xf, 0x82, 0)),
        (CONFORMING, flat(0x9f, 0xa)),
        (ABSENT, flat(0x13, 0xc)),
        (EXECUTE_ONLY, flat(0x99, 0xa)),
        (READ_ONLY, flat(0x91, 0xc)),
        (BOTH, flat(0x9b, 0xe)),
        (KCODE16, descriptor(0, 0xffff, 0x9b, 0)),
        (ABSENT_CODE, flat(0x1b, 0xa)),
        (FRESH, flat(0xf2, 0xc)),
        (TASK32, descriptor(TSS32 as u32, 0x67, 0x89, 0)),
        (BUSY, descriptor(TSS32 as u32, 0x67, 0x8b, 0)),
    ] {
        set_descriptor(&mut ram, selector, value);
    }
    ram.poke(GDT + u64::from(GATE), &gate(0xc, 3, KCODE, 0x5_0000, 0));
    ram.poke(GDT + u64::from(GATE32), &gate(0xc, 3, KCODE32, 0x5_0000, 2)[..8]);
    // The LDT: data for CPL 3 and nothing else.
    ram.poke(LDT, &flat(0xf3, 0xc).to_le_bytes());
    for v in 0..=255u8 {
        let (at, dpl) = (HANDLERS + 16 * u64::from(v), if matches!(v, 3 | 4 | 0x80) { 3 } else { 0 });
        set_gate(&mut ram, v, gate(0xe, dpl, KCODE, at, 0));
        ram.poke(IDT32 + 8 * u64::from(v), &gate(0xe, dpl, KCODE32, at, 0)[..8]);
    }
    for (at, sp) in [(4, RSP0), (0x24, IST1), (0x2c, IST2)] {
        ram.poke(TSS + at, &sp.to_le_bytes());
    }
    // The map of ports would be past the end: no port is allowed.
    ram.poke(TSS + 0x66, &0x68u16.to_le_bytes());
    ram.poke(TSS32 + 4, &(RSP0 as u32).to_le_bytes());
    ram.poke(TSS32 + 8, &KDATA.to_le_bytes());
    ram
}

/// 64-bit code at CPL 0 with all the tables.
pub fn kernel() -> (CpuState, Ram) {
    let mut s = long();
    s.gdt = Table { base: GDT, limit: GDT_LIMIT };
    s.idt = Table { base: IDT, limit: 0xfff };
    s.tr = Segment { selector: TASK, attrs: 0x8b, limit: 0x67, base: TSS };
    s.ldt = Segment { selector: LOCAL, attrs: 0x82, limit: 0xf, base: LDT };
    s.cr4 |= cr4::FSGSBASE;
    s.msr.efer |= efer::SCE;
    s.msr.star = u64::from(UCODE32) << 48 | u64::from(KCODE) << 32;
    s.msr.lstar = 0xffff_8000_0000_1000;
    s.msr.sfmask = rflags::TF | rflags::IF | rflags::DF | rflags::AC;
    s.msr.sysenter_cs = KCODE.into();
    (s, tables())
}

/// The same at CPL 3.
pub fn user_mode() -> (CpuState, Ram) {
    let (mut s, ram) = kernel();
    s.seg = [Segment { selector: UDATA, attrs: 0xc0f3, limit: u32::MAX, base: 0 }; 6];
    s.seg[seg::CS] = Segment { selector: UCODE, attrs: 0xa0fb, ..s.seg[0] };
    s.rflags |= rflags::IF;
    (s, ram)
}

/// 32-bit code at CPL 3 on a 64-bit kernel.
pub fn compatibility() -> (CpuState, Ram) {
    let (mut s, ram) = user_mode();
    s.seg[seg::CS] = Segment { selector: UCODE32, attrs: 0xc0fb, ..s.seg[0] };
    (s, ram)
}

/// 32-bit protected mode at CPL 0, without paging.
pub fn protected() -> (CpuState, Ram) {
    let mut s = state(Mode::Bits32);
    s.seg = [Segment { selector: KDATA, ..s.seg[0] }; 6];
    s.seg[seg::CS] = Segment { selector: KCODE32, attrs: 0xc09b, ..s.seg[0] };
    s.gdt = Table { base: GDT, limit: GDT_LIMIT };
    s.idt = Table { base: IDT32, limit: 0x7ff };
    s.tr = Segment { selector: TASK32, attrs: 0x8b, limit: 0x67, base: TSS32 };
    (s, tables())
}

/// The same at CPL 3.
pub fn protected_user() -> (CpuState, Ram) {
    let (mut s, ram) = protected();
    s.seg = [Segment { selector: UDATA, attrs: 0xc0f3, limit: u32::MAX, base: 0 }; 6];
    s.seg[seg::CS] = Segment { selector: UCODE32, attrs: 0xc0fb, ..s.seg[0] };
    (s, ram)
}

/// Virtual-8086 mode at IOPL `iopl`.
pub fn virtual_8086(iopl: u64) -> (CpuState, Ram) {
    let (mut s, ram) = protected();
    s.seg = [Segment { selector: 0, attrs: 0xf3, limit: 0xffff, base: 0 }; 6];
    s.rflags |= rflags::VM | iopl << 12;
    (s, ram)
}

pub const GP0: Exception = Exception::protection(0);
pub const UD: Exception = Exception::undefined();

/// Runs one instruction that has to work, wherever it goes.
pub fn goes(s: &mut CpuState, ram: &mut Ram, bytes: &[u8]) {
    assert_eq!(run(s, ram, bytes), Ok(Step::Next), "{bytes:02x?}");
}

/// Everything that needs CPL 0 has it checked before anything else happens.
#[test]
fn privileged_instructions_are_refused_outside_cpl_0() {
    let all: &[&[u8]] = &[
        &[0x0f, 0x20, 0xc0],             // mov rax, cr0
        &[0x0f, 0x22, 0xd8],             // mov cr3, rax
        &[0x0f, 0x22, 0xe0],             // mov cr4, rax
        &[0x44, 0x0f, 0x20, 0xc0],       // mov rax, cr8
        &[0x0f, 0x21, 0xf8],             // mov rax, dr7
        &[0x0f, 0x23, 0xc0],             // mov dr0, rax
        &[0x0f, 0x01, 0xf0],             // lmsw ax
        &[0x0f, 0x06],                   // clts
        &[0xf4],                         // hlt
        &[0xfa],                         // cli
        &[0xfb],                         // sti
        &[0x0f, 0x08],                   // invd
        &[0x0f, 0x09],                   // wbinvd
        &[0x0f, 0x01, 0x3b],             // invlpg [rbx]
        &[0x66, 0x0f, 0x38, 0x82, 0x03], // invpcid rax, [rbx]
        &[0x0f, 0x32],                   // rdmsr
        &[0x0f, 0x30],                   // wrmsr
        &[0x0f, 0x33],                   // rdpmc
        &[0x0f, 0x01, 0x13],             // lgdt [rbx]
        &[0x0f, 0x01, 0x1b],             // lidt [rbx]
        &[0x0f, 0x00, 0xd0],             // lldt ax
        &[0x0f, 0x00, 0xd8],             // ltr ax
        &[0x0f, 0x01, 0xf8],             // swapgs
        &[0x48, 0x0f, 0x07],             // sysretq
        &[0x48, 0x0f, 0x35],             // sysexitq
    ];
    let (s, ram) = user_mode();
    for bytes in all {
        assert_eq!(fault(&s, &ram, bytes), GP0, "{bytes:02x?}");
    }
    // stac and clac.
    for bytes in [[0x0f, 0x01, 0xcb], [0x0f, 0x01, 0xca]] {
        assert_eq!(fault(&s, &ram, &bytes), UD);
    }
}

#[test]
fn control_registers_drop_what_they_have_to_from_the_tlb() {
    let (mut s, mut ram) = kernel();
    s.cr0 |= cr0::WP | cr0::NE;
    let mut set = |s: &mut CpuState, reg: u8, value: u64| {
        s.gpr[0] = value;
        ram.flushes.clear();
        ok(s, &mut ram, &[0x0f, 0x22, 0xc0 | reg << 3]);
        std::mem::take(&mut ram.flushes)
    };
    let cr0 = s.cr0;
    assert_eq!(set(&mut s, 0, cr0 ^ cr0::WP), [Flush::Nothing]);
    assert_eq!(s.cr0, cr0 ^ cr0::WP);
    let cr4 = s.cr4 | cr4::PGE;
    assert_eq!(set(&mut s, 4, cr4), [Flush::All]);
    assert_eq!(set(&mut s, 3, 0x5000), [Flush::Pcid(0)]);
    assert_eq!(set(&mut s, 4, cr4 | cr4::PCIDE), [Flush::Nothing]);
    assert_eq!(set(&mut s, 3, 0x6007), [Flush::Pcid(7)]);
    assert_eq!(set(&mut s, 3, 1 << 63 | 0x7008), [Flush::Nothing]);
    assert_eq!(s.cr3, 0x7008);
    assert_eq!(set(&mut s, 4, cr4 | cr4::PCIDE | cr4::SMEP), [Flush::All]);
    assert!(set(&mut s, 2, u64::MAX).is_empty());
    assert_eq!(s.cr2, u64::MAX);

    // What the registers refuse, with nothing dropped.
    for (reg, value) in [(0, 1 << 32), (0, cr0 & !cr0::PG), (3, 1 << 45), (4, 1 << 40), (4, 0)] {
        s.gpr[0] = value;
        assert_eq!(fault(&s, &Ram::default(), &[0x0f, 0x22, 0xc0 | reg << 3]), GP0, "cr{reg} = {value:x}");
    }
    // CR1 and CR5 aren't there, and CR8 has four bits.
    s.gpr[0] = 9;
    let mut ram = Ram::default();
    ok(&mut s, &mut ram, &[0x44, 0x0f, 0x22, 0xc0]);
    ok(&mut s, &mut ram, &[0x44, 0x0f, 0x20, 0xc1]);
    assert_eq!((ram.cr8, s.gpr[1]), (9, 9));
    s.gpr[0] = 16;
    assert_eq!(fault(&s, &ram, &[0x44, 0x0f, 0x22, 0xc0]), GP0);
}

#[test]
fn lmsw_can_set_protection_but_not_clear_it() {
    let mut s = state(Mode::Bits16);
    let mut ram = Ram::default();
    s.gpr[0] = 0xffff;
    // lmsw ax; smsw cx; clts
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0xf0]);
    assert_eq!(s.cr0 & 0xffff, cr0::PE | cr0::MP | cr0::EM | cr0::TS | cr0::ET);
    s.gpr[0] = 0;
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0xf0]);
    assert_eq!(s.cr0 & 0xffff, cr0::PE | cr0::ET);
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0xe1]);
    assert_eq!(s.gpr[1], cr0::PE | cr0::ET);
    s.cr0 |= cr0::TS;
    ok(&mut s, &mut ram, &[0x0f, 0x06]);
    assert_eq!(s.cr0 & cr0::TS, 0);
}

#[test]
fn debug_registers() {
    let (mut s, mut ram) = kernel();
    let write = |n: u8| [0x0f, 0x23, 0xc0 | n << 3];
    let read = |n: u8| [0x0f, 0x21, 0xc1 | n << 3];
    s.gpr[0] = u64::MAX;
    ok(&mut s, &mut ram, &write(3));
    assert_eq!(s.dr[3], u64::MAX);
    assert_eq!(fault(&s, &ram, &write(7)), GP0);
    s.gpr[0] = 0xffff_ffff & !(1 << 13);
    ok(&mut s, &mut ram, &write(6));
    ok(&mut s, &mut ram, &write(7));
    assert_eq!((s.dr[6], s.dr[7]), (0xffff_cfff, 0xffff_07ff));
    s.gpr[0] = 0;
    // 4 and 5 are 6 and 7, until CR4.DE.
    ok(&mut s, &mut ram, &write(5));
    ok(&mut s, &mut ram, &write(4));
    assert_eq!((s.dr[6], s.dr[7]), (0xffff_0ff0, 0x400));
    ok(&mut s, &mut ram, &read(5));
    assert_eq!(s.gpr[1], 0x400);
    s.cr4 |= cr4::DE;
    assert_eq!(fault(&s, &ram, &read(4)), UD);
    // General detect: a #DB that says so, and only then.
    s.dr[7] |= 1 << 13;
    let before = s.clone();
    assert_eq!(run(&mut s, &mut ram, &read(0)), Err(Exception::debug()));
    assert_eq!(s, CpuState { dr: [0, 0, 0, u64::MAX, 0, 0, 0xffff_0ff0 | 1 << 13, 0x2400], ..before });
}

#[test]
fn sti_holds_interrupts_for_one_instruction() {
    let (mut s, mut ram) = kernel();
    ok(&mut s, &mut ram, &[0xfb]);
    assert!(s.blocked.after_sti && s.rflags & rflags::IF != 0);
    // Not again, when they were on already.
    ok(&mut s, &mut ram, &[0xfb]);
    assert!(!s.blocked.after_sti);
    ok(&mut s, &mut ram, &[0xfa]);
    assert_eq!(s.rflags & rflags::IF, 0);
    // CPL up to IOPL.
    let (mut s, mut ram) = user_mode();
    s.rflags |= rflags::IOPL;
    ok(&mut s, &mut ram, &[0xfa]);
    assert_eq!(s.rflags & rflags::IF, 0);
    for (iopl, allowed) in [(2, false), (3, true)] {
        let (mut s, mut ram) = virtual_8086(iopl);
        assert_eq!(run(&mut s, &mut ram, &[0xfb]).is_ok(), allowed);
    }
}

#[test]
fn hlt_stops_after_itself() {
    let (mut s, mut ram) = kernel();
    assert_eq!(run(&mut s, &mut ram, &[0xf4]), Ok(Step::Halt));
    assert_eq!((s.rip, s.activity), (CODE + 1, Activity::Halted));
}

#[test]
fn ports_by_iopl_or_by_the_tss_map() {
    let (mut s, mut ram) = kernel();
    ram.port = 0x8765_4321;
    s.gpr[0] = u64::MAX;
    s.gpr[2] = 0xffff_0060;
    ok(&mut s, &mut ram, &[0xec]);
    assert_eq!(s.gpr[0], 0xffff_ffff_ffff_ff21);
    ok(&mut s, &mut ram, &[0x66, 0xe5, 0x70]);
    assert_eq!(s.gpr[0], 0xffff_ffff_ffff_4321);
    ok(&mut s, &mut ram, &[0xed]);
    assert_eq!(s.gpr[0], 0x8765_4321);
    ok(&mut s, &mut ram, &[0xe6, 0x80]);
    ok(&mut s, &mut ram, &[0x66, 0xef]);
    ok(&mut s, &mut ram, &[0xef]);
    assert_eq!(ram.ports, [(0x80, vec![0x21]), (0x60, vec![0x21, 0x43]), (0x60, vec![0x21, 0x43, 0x65, 0x87])]);

    // Port 61H allowed and 62H not: a map right behind the TSS.
    let (mut s, mut ram) = user_mode();
    s.gpr[2] = 0x61;
    assert_eq!(fault(&s, &ram, &[0xec]), GP0);
    // rep insb and rep outsb, 0 times
    assert_eq!(fault(&s, &ram, &[0xf3, 0x6c]), GP0);
    assert_eq!(fault(&s, &ram, &[0xf3, 0x6e]), GP0);
    ram.poke(TSS + 0x68, &[0xff; 0x20]);
    ram.poke(TSS + 0x68 + 0x61 / 8, &[0xfd]);
    s.tr.limit = 0x67 + 0x20;
    ok(&mut s, &mut ram, &[0xec]);
    assert_eq!(fault(&s, &ram, &[0x66, 0xed]), GP0);
    assert!(ram.by.iter().all(|(_, by)| *by == By::Implicit));
}

#[test]
fn single_pages_and_pcids_leave_the_tlb() {
    let (mut s, mut ram) = kernel();
    (s.gpr[3], s.cr3, s.seg[seg::GS].base) = (1 << 60, 0x5003, 0x100);
    // invlpg [rbx], and through GS.
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0x3b]);
    s.cr4 |= cr4::PCIDE;
    ok(&mut s, &mut ram, &[0x65, 0x0f, 0x01, 0x3b]);
    assert_eq!(ram.flushes, [Flush::Page { va: 1 << 60, pcid: 0 }, Flush::Page { va: (1 << 60) + 0x100, pcid: 3 }]);
    ram.flushes.clear();
    s.gpr[3] = DATA;
    ram.poke(DATA, &5u64.to_le_bytes());
    ram.poke(DATA + 8, &0x1234u64.to_le_bytes());
    for (kind, what) in [(0, Flush::PageNotGlobal { va: 0x1234, pcid: 5 }), (1, Flush::Pcid(5)), (2, Flush::All), (3, Flush::NotGlobal)] {
        s.gpr[0] = kind;
        ok(&mut s, &mut ram, &[0x66, 0x0f, 0x38, 0x82, 0x03]);
        assert_eq!(ram.flushes.pop(), Some(what));
    }
    s.gpr[0] = 4;
    assert_eq!(fault(&s, &ram, &[0x66, 0x0f, 0x38, 0x82, 0x03]), GP0);
    ram.no_read.insert(DATA);
    assert_eq!(fault(&s, &ram, &[0x66, 0x0f, 0x38, 0x82, 0x03]), GP0);
}

#[test]
fn stac_and_clac() {
    let (mut s, mut ram) = kernel();
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0xcb]);
    assert_eq!(s.rflags & rflags::AC, rflags::AC);
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0xca]);
    assert_eq!(s.rflags & rflags::AC, 0);
}

#[test]
fn a_system_call_and_back() {
    let (start, mut ram) = user_mode();
    let mut s = start.clone();
    s.rflags |= rflags::AC | rflags::DF | rflags::CF | rflags::RF;
    let flags = s.rflags & !rflags::RF;
    goes(&mut s, &mut ram, &[0x0f, 0x05]);
    assert_eq!((s.rip, s.cpl(), s.is_64bit()), (0xffff_8000_0000_1000, 0, true));
    assert_eq!((s.gpr[1], s.gpr[11], s.gpr[4]), (CODE + 2, flags, STACK));
    assert_eq!(s.rflags, rflags::ONE | rflags::CF);
    assert_eq!((s.seg[seg::CS].selector, s.seg[seg::SS].selector), (KCODE, KDATA));
    assert_eq!((s.seg[seg::CS].attrs, s.seg[seg::SS].attrs), (0xa09b, 0xc093));
    // VM and RF don't come back.
    s.gpr[11] |= rflags::VM | rflags::RF | 1 << 40;
    goes(&mut s, &mut ram, &[0x48, 0x0f, 0x07]);
    assert_eq!((s.rip, s.cpl(), s.rflags), (CODE + 2, 3, flags));
    assert_eq!((s.seg[seg::CS], s.seg[seg::SS]), (start.seg[seg::CS], start.seg[seg::SS]));

    // Of STAR's RPLs only SYSCALL's SS keeps its own, and the CPL is CS's.
    for rpl in 0..4 {
        let (mut s, mut ram) = user_mode();
        s.msr.star = u64::from(UCODE32 & !3 | rpl) << 48 | u64::from(KCODE | rpl) << 32;
        goes(&mut s, &mut ram, &[0x0f, 0x05]);
        assert_eq!((s.seg[seg::CS].selector, s.seg[seg::SS].selector, s.cpl()), (KCODE, KDATA | rpl, 0));
        assert_eq!((s.seg[seg::CS].attrs, s.seg[seg::SS].attrs), (0xa09b, 0xc093));
        goes(&mut s, &mut ram, &[0x48, 0x0f, 0x07]);
        assert_eq!((s.seg[seg::CS], s.seg[seg::SS]), (start.seg[seg::CS], start.seg[seg::SS]));
    }

    // To 32-bit code.
    let (mut s, mut ram) = kernel();
    (s.gpr[1], s.gpr[11]) = (0xffff_ffff_0000_1000, 0);
    goes(&mut s, &mut ram, &[0x0f, 0x07]);
    assert_eq!((s.rip, s.rflags), (0x1000, rflags::ONE));
    assert_eq!(s.seg[seg::CS], Segment { selector: UCODE32, attrs: 0xc0fb, limit: u32::MAX, base: 0 });

    // An address no user may be sent to, and a CPU without them.
    let (mut s, ram) = kernel();
    s.gpr[1] = 1 << 47;
    assert_eq!(fault(&s, &ram, &[0x48, 0x0f, 0x07]), GP0);
    s.msr.efer &= !efer::SCE;
    assert_eq!(fault(&s, &ram, &[0x48, 0x0f, 0x07]), UD);
    assert_eq!(fault(&s, &ram, &[0x0f, 0x05]), UD);
    // Intel's CPUs have no `syscall` in 32-bit code.
    let (s, ram) = compatibility();
    assert_eq!(fault(&s, &ram, &[0x0f, 0x05]), UD);
}

#[test]
fn sysenter_and_sysexit() {
    let (mut s, mut ram) = compatibility();
    (s.msr.sysenter_esp, s.msr.sysenter_eip) = (0xffff_8000_0000_2000, 0xffff_8000_0000_3000);
    goes(&mut s, &mut ram, &[0x0f, 0x34]);
    assert_eq!((s.rip, s.gpr[4], s.cpl(), s.is_64bit()), (0xffff_8000_0000_3000, 0xffff_8000_0000_2000, 0, true));
    assert_eq!(s.rflags & rflags::IF, 0);
    (s.gpr[1], s.gpr[2]) = (0xf_0000_7000, 0xf_0000_1234);
    let mut wide = s.clone();
    // sysexit goes back to 32-bit code 16 past the kernel's, sysexitq to 64-bit code 32 past it.
    goes(&mut s, &mut ram, &[0x0f, 0x35]);
    assert_eq!((s.rip, s.gpr[4], s.seg[seg::CS].selector, s.seg[seg::SS].selector), (0x1234, 0x7000, UCODE32, UDATA));
    assert_eq!((s.cpl(), s.is_64bit()), (3, false));
    goes(&mut wide, &mut ram, &[0x48, 0x0f, 0x35]);
    assert_eq!((wide.rip, wide.gpr[4], wide.seg[seg::CS].selector), (0xf_0000_1234, 0xf_0000_7000, UCODE));
    s.msr.sysenter_cs = 3;
    assert_eq!(fault(&s, &ram, &[0x0f, 0x34]), GP0);
}

/// Runs `wrmsr` and then `rdmsr`, and answers what that read.
fn msr_round(s: &mut CpuState, ram: &mut Ram, number: u32, value: u64) -> Result<u64, Exception> {
    (s.gpr[0], s.gpr[1], s.gpr[2]) = (value | 0xf << 32, number.into(), value >> 32 | 0xf << 32);
    run(s, ram, &[0x0f, 0x30])?;
    run(s, ram, &[0x0f, 0x32])?;
    assert_eq!((s.gpr[0] | s.gpr[2]) >> 32, 0);
    Ok(s.gpr[2] << 32 | s.gpr[0])
}

#[test]
fn msrs_hold_what_they_take_and_refuse_the_rest() {
    let (mut s, mut ram) = kernel();
    const KERNEL: u64 = 0xffff_8000_1234_5678;
    for (number, good, bad) in [
        (msr::IA32_STAR, u64::MAX << 32, Some(1)),
        (msr::IA32_LSTAR, KERNEL, Some(1 << 47)),
        (msr::IA32_CSTAR, KERNEL, Some(1 << 47)),
        (msr::IA32_FMASK, 0x4_7700, Some(1 << 32)),
        (msr::IA32_FS_BASE, KERNEL, Some(1 << 47)),
        (msr::IA32_GS_BASE, KERNEL, Some(1 << 63)),
        (msr::IA32_KERNEL_GS_BASE, KERNEL, Some(1 << 47)),
        (msr::IA32_TSC_AUX, 0xffff_ffff, Some(1 << 32)),
        (msr::IA32_SYSENTER_CS, 0x10, None),
        (msr::IA32_SYSENTER_ESP, KERNEL, Some(1 << 47)),
        (msr::IA32_SYSENTER_EIP, KERNEL, Some(1 << 47)),
        (msr::IA32_PAT, 0x0007_0406_0005_0100, Some(0x0200)),
        (msr::IA32_EFER, efer::SCE | efer::LME | efer::LMA | efer::NXE, Some(efer::SCE | 1 << 14)),
        (msr::IA32_SPEC_CTRL, 1, Some(4)),
        (0x10, 0x1234_5678_9abc_def0, None),
        // The machine's: the APIC base, the deadline and an x2APIC register.
        (0x1b, 0xfee0_0900, None),
        (0x6e0, 77, None),
        (0x830, 0xfd, None),
    ] {
        assert_eq!(msr_round(&mut s, &mut ram, number, good), Ok(good), "{number:x}");
        if let Some(bad) = bad {
            assert_eq!(msr_round(&mut s, &mut ram, number, bad), Err(GP0), "{number:x}");
        }
    }
    assert_eq!((s.seg[seg::FS].base, s.seg[seg::GS].base), (KERNEL, KERNEL));
    assert_eq!(ram.flushes, [Flush::All], "for NXE");
    assert_eq!(ram.msrs, [(0x1b, 0xfee0_0900), (0x6e0, 77), (0x830, 0xfd)]);

    let read = |number: u32| {
        let (mut s, mut ram) = kernel();
        s.gpr[1] = number.into();
        run(&mut s, &mut ram, &[0x0f, 0x32]).map(|_| s.gpr[2] << 32 | s.gpr[0])
    };
    assert_eq!(read(msr::IA32_ARCH_CAPABILITIES), Ok(msr::ARCH_CAPABILITIES));
    assert_eq!(read(msr::IA32_MISC_ENABLE), Ok(msr::MISC_ENABLE));
    for unknown in [msr::IA32_PRED_CMD, 0x1234_5678, 0x3b, 0x7ff, 0x900] {
        assert_eq!(read(unknown), Err(GP0), "{unknown:x}");
    }
    // STIBP, which this CPU doesn't have, is ignored.
    for (value, kept) in [(3, 1), (2, 0)] {
        assert_eq!(msr_round(&mut s, &mut ram, msr::IA32_SPEC_CTRL, value), Ok(kept));
    }
    // A barrier for indirect branches: accepted, and only bit 0.
    (s.gpr[0], s.gpr[1], s.gpr[2]) = (1, msr::IA32_PRED_CMD.into(), 0);
    ok(&mut s, &mut ram, &[0x0f, 0x30]);
    s.gpr[0] = 2;
    assert_eq!(fault(&s, &ram, &[0x0f, 0x30]), GP0);
    s.gpr[1] = msr::IA32_ARCH_CAPABILITIES.into();
    assert_eq!(fault(&s, &ram, &[0x0f, 0x30]), GP0);
}

#[test]
fn the_time_stamp_counter() {
    let (mut s, mut ram) = user_mode();
    ram.tsc = 0x1_0000_0000;
    s.msr.tsc_offset = 5;
    s.msr.tsc_aux = 3;
    s.gpr[..3].fill(u64::MAX);
    ok(&mut s, &mut ram, &[0x0f, 0x31]);
    assert_eq!(s.gpr[..3], [5, u64::MAX, 1]);
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0xf9]);
    assert_eq!(s.gpr[..3], [5, 3, 1]);
    s.cr4 |= cr4::TSD;
    assert_eq!(fault(&s, &ram, &[0x0f, 0x31]), GP0);
    assert_eq!(fault(&s, &ram, &[0x0f, 0x01, 0xf9]), GP0);
    let (mut s, mut ram) = kernel();
    s.cr4 |= cr4::TSD;
    ok(&mut s, &mut ram, &[0x0f, 0x31]);
}

#[test]
fn a_write_of_the_counter_reaches_the_machines_deadline() {
    let (mut s, mut ram) = kernel();
    ram.tsc = 1000;
    assert_eq!(msr_round(&mut s, &mut ram, 0x10, 400), Ok(400));
    assert_eq!((s.msr.tsc_offset, &ram.offsets[..]), (600u64.wrapping_neg(), &[600u64.wrapping_neg()][..]));
}

#[test]
fn cpuid_answers_in_whole_registers() {
    let (mut s, mut ram) = user_mode();
    s.gpr[..4].copy_from_slice(&[0xf_0000_0000, 0, 0, u64::MAX]);
    ok(&mut s, &mut ram, &[0x0f, 0xa2]);
    assert_eq!(s.gpr[3], 0x756e_6547);
}
