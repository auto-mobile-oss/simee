//! Segment loads, descriptor tables, and far jumps, calls and returns.

use emu_x86cpu::Table;

use super::system::*;
use super::*;

fn gp(selector: u16) -> Exception {
    Exception::protection((selector & !3).into())
}

/// `mov` of AX to a segment register, by the number it is encoded with.
fn move_to(s: &mut CpuState, ram: &mut Ram, n: usize, selector: u16) -> Result<(), Exception> {
    s.gpr[0] = selector.into();
    run(s, ram, &[0x8e, 0xc0 | (n as u8) << 3]).map(|_| ())
}

#[test]
fn a_data_segment_is_checked_and_loaded() {
    let np = |selector: u16| Exception::not_present(selector.into());
    // At CPL 0 and at 3: the selector, and what is wrong with it.
    let at_0 = [
        (KDATA, None),
        (KDATA | 3, Some(gp(KDATA))),
        (UDATA, None),
        (KCODE, None),
        (EXECUTE_ONLY, Some(gp(EXECUTE_ONLY))),
        (READ_ONLY, None),
        (ABSENT, Some(np(ABSENT))),
        (TASK, Some(gp(TASK))),
        (GDT_LIMIT + 1, Some(gp(GDT_LIMIT + 1))),
        (4, None),
        (0xc, None),
        (0x14, Some(gp(0x14))),
    ];
    let at_3 = [(KDATA, Some(gp(KDATA))), (UDATA, None), (UDATA & !3, None), (CONFORMING | 3, None), (UCODE, None), (0, None), (3, None)];
    for (cpl, list) in [(0, &at_0[..]), (3, &at_3[..])] {
        for n in [seg::ES, seg::DS, seg::FS, seg::GS] {
            for &(selector, wrong) in list {
                let (mut s, mut ram) = if cpl == 0 { kernel() } else { user_mode() };
                // A second entry in the LDT.
                ram.poke(LDT + 8, &descriptor(0, 0xf_ffff, 0xf3, 0xc).to_le_bytes());
                s.seg[n].base = 0x77;
                let before = s.seg;
                assert_eq!(move_to(&mut s, &mut ram, n, selector).err(), wrong, "{selector:x} in {n} at CPL {cpl}");
                if wrong.is_some() {
                    assert_eq!(s.seg, before);
                } else {
                    assert_eq!((s.seg[n].selector, s.seg[n].base), (selector, 0));
                    assert_eq!(s.seg[n].present(), selector & !3 != 0);
                }
                assert!(ram.by.iter().all(|(_, by)| *by == By::Implicit));
            }
        }
    }
}

#[test]
fn a_stack_segment_has_rules_of_its_own() {
    for (selector, wrong) in [
        (KDATA, None),
        (KDATA | 3, Some(gp(KDATA))),
        (UDATA, Some(gp(UDATA))),
        (KCODE, Some(gp(KCODE))),
        (READ_ONLY, Some(gp(READ_ONLY))),
        (ABSENT, Some(Exception::stack(ABSENT.into()))),
        // Null is for 64-bit code below CPL 3, with its own RPL.
        (0, None),
        (1, Some(GP0)),
    ] {
        let (mut s, mut ram) = kernel();
        assert_eq!(move_to(&mut s, &mut ram, seg::SS, selector).err(), wrong, "{selector:x}");
        assert_eq!((s.cpl(), s.blocked.after_mov_ss), (0, wrong.is_none()));
    }
    let (mut s, mut ram) = user_mode();
    assert_eq!(move_to(&mut s, &mut ram, seg::SS, 3), Err(GP0));
    let (mut s, mut ram) = protected();
    assert_eq!(move_to(&mut s, &mut ram, seg::SS, 0), Err(GP0));
    // CS can't be moved to.
    if let Ok(insn) = decode(&Model::ANDROID, Mode::Bits64, &[0x8e, 0xc8], CODE) {
        assert_eq!(step(&mut kernel().0, &mut ram, &insn), Err(UD));
    }
}

#[test]
fn the_accessed_bit_is_set_once_and_locked() {
    let (mut s, mut ram) = user_mode();
    let at = GDT + u64::from(FRESH);
    move_to(&mut s, &mut ram, seg::DS, FRESH).expect("a good segment");
    assert_eq!((ram.peek(at + 5, 1), &ram.locked[..]), (0xf3, &[8][..]));
    assert_eq!(s.seg[seg::DS].kind(), 3);
    assert!(ram.by.iter().all(|&(place, by)| place == at && by == By::Implicit));
    move_to(&mut s, &mut ram, seg::ES, FRESH).expect("a good segment");
    assert_eq!(ram.locked, [8]);
    // A GDT that can't be written is no matter for a segment that has the bit.
    let (mut s, mut ram) = user_mode();
    ram.no_write.extend(GDT..GDT + 0x100);
    move_to(&mut s, &mut ram, seg::DS, UDATA).expect("no write");
    assert_eq!(move_to(&mut s, &mut ram, seg::DS, FRESH), Err(Exception::page_fault(2, at)));
}

#[test]
fn real_mode_only_makes_a_base() {
    let mut s = state(Mode::Bits16);
    // What protected mode left: a 4 GiB limit.
    s.seg[seg::FS].limit = u32::MAX;
    let mut ram = Ram::default();
    move_to(&mut s, &mut ram, seg::FS, 0x1234).expect("no checks");
    assert_eq!(s.seg[seg::FS], Segment { selector: 0x1234, attrs: 0x93, limit: u32::MAX, base: 0x12340 });
    // pop ds; les bx, [bx]
    ram.poke(STACK, &0x2000u16.to_le_bytes());
    ok(&mut s, &mut ram, &[0x1f]);
    assert_eq!((s.seg[seg::DS].base, s.gpr[4]), (0x20000, STACK + 2));
    s.gpr[3] = 0x10;
    ram.poke(0x20010, &[0x34, 0x12, 0x78, 0x56]);
    ok(&mut s, &mut ram, &[0xc4, 0x1f]);
    assert_eq!((s.gpr[3], s.seg[seg::ES].base), (0x1234, 0x56780));
}

#[test]
fn far_pointers_and_pops() {
    let (mut s, mut ram) = kernel();
    s.gpr[3] = DATA;
    ram.poke(DATA, &0x1122_3344_5566_7788u64.to_le_bytes());
    ram.poke(DATA + 8, &UDATA.to_le_bytes());
    // lfs rax, [rbx]
    ok(&mut s, &mut ram, &[0x48, 0x0f, 0xb4, 0x03]);
    assert_eq!((s.gpr[0], s.seg[seg::FS].selector), (0x1122_3344_5566_7788, UDATA));
    // lss rsp, [rbx] with a stack that is another level's, then one that isn't. It holds no interrupts.
    assert_eq!(fault(&s, &ram, &[0x48, 0x0f, 0xb2, 0x23]), gp(UDATA));
    ram.poke(DATA + 8, &KDATA.to_le_bytes());
    ok(&mut s, &mut ram, &[0x48, 0x0f, 0xb2, 0x23]);
    assert_eq!((s.gpr[4], s.blocked.after_mov_ss), (0x1122_3344_5566_7788, false));
    // pop gs, which leaves the stack where it was when it fails.
    s.gpr[4] = STACK;
    ram.poke(STACK, &u64::from(UDATA).to_le_bytes());
    ok(&mut s, &mut ram, &[0x0f, 0xa9]);
    assert_eq!((s.gpr[4], s.seg[seg::GS].selector), (STACK + 8, UDATA));
    ram.poke(STACK + 8, &u64::from(TASK).to_le_bytes());
    assert_eq!(fault(&s, &ram, &[0x0f, 0xa9]), gp(TASK));
}

#[test]
fn descriptor_tables_load_and_store() {
    let (mut s, mut ram) = kernel();
    s.gpr[3] = DATA;
    // sgdt [rbx]; lidt [rbx]
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0x03]);
    assert_eq!((ram.peek(DATA, 2), ram.peek(DATA + 2, 8)), (GDT_LIMIT.into(), GDT));
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0x1b]);
    assert_eq!(s.idt, Table { base: GDT, limit: GDT_LIMIT });
    ram.poke(DATA + 2, &(1u64 << 47).to_le_bytes());
    assert_eq!(fault(&s, &ram, &[0x0f, 0x01, 0x13]), GP0);
    // 16-bit operands load 24 bits of the base.
    let mut s = state(Mode::Bits16);
    s.gpr[3] = DATA;
    ram.poke(DATA, &[0xff, 0, 0x44, 0x33, 0x22, 0x11]);
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0x17]);
    assert_eq!(s.gdt, Table { base: 0x22_3344, limit: 0xff });
    ok(&mut s, &mut ram, &[0x66, 0x0f, 0x01, 0x17]);
    assert_eq!(s.gdt.base, 0x1122_3344);
}

#[test]
fn a_store_of_a_table_that_faults_halfway_has_written_the_limit() {
    let (mut s, mut ram) = kernel();
    s.gpr[3] = DATA;
    ram.no_write.insert(DATA + 9);
    let wrong = run(&mut s, &mut ram, &[0x0f, 0x01, 0x03]).expect_err("a fault");
    assert_eq!(wrong.address, Some(DATA + 9));
    assert_eq!((ram.peek(DATA, 2), ram.peek(DATA + 2, 8)), (GDT_LIMIT.into(), 0));
}

#[test]
fn ltr_and_lldt() {
    let (mut s, mut ram) = kernel();
    s.tr = Segment::default();
    s.ldt = Segment::default();
    ram.poke(GDT + u64::from(TASK) + 8, &0xffff_8000u64.to_le_bytes());
    s.gpr[0] = TASK.into();
    ok(&mut s, &mut ram, &[0x0f, 0x00, 0xd8]);
    assert_eq!(s.tr, Segment { selector: TASK, attrs: 0x8b, limit: 0x67, base: 0xffff_8000_0001_2000 });
    assert_eq!((ram.peek(GDT + u64::from(TASK) + 5, 1), &ram.locked[..]), (0x8b, &[8][..]));
    // Busy now.
    assert_eq!(fault(&s, &ram, &[0x0f, 0x00, 0xd8]), gp(TASK));
    for (selector, wrong) in
        [(0, GP0), (TASK | 4, gp(TASK | 4)), (KDATA, gp(KDATA)), (GDT_LIMIT - 7, gp(GDT_LIMIT - 7)), (LOCAL, gp(LOCAL))]
    {
        s.gpr[0] = selector.into();
        assert_eq!(fault(&s, &ram, &[0x0f, 0x00, 0xd8]), wrong, "{selector:x}");
    }
    s.gpr[0] = LOCAL.into();
    ok(&mut s, &mut ram, &[0x0f, 0x00, 0xd0]);
    assert_eq!(s.ldt, Segment { selector: LOCAL, attrs: 0x82, limit: 0xf, base: LDT });
    // Something where the next descriptor's type would be.
    ram.poke(GDT + u64::from(LOCAL) + 13, &[1]);
    assert_eq!(fault(&s, &ram, &[0x0f, 0x00, 0xd0]), gp(LOCAL));
    // sldt eax; str cx
    s.gpr[0] = u64::MAX;
    ok(&mut s, &mut ram, &[0x0f, 0x00, 0xc0]);
    assert_eq!(s.gpr[0], LOCAL.into());
    ok(&mut s, &mut ram, &[0x66, 0x0f, 0x00, 0xc9]);
    assert_eq!(s.gpr[1], TASK.into());
    // No LDT: its selectors are #GP.
    s.gpr[0] = 0;
    ok(&mut s, &mut ram, &[0x0f, 0x00, 0xd0]);
    assert_eq!(move_to(&mut s, &mut ram, seg::DS, 7), Err(gp(4)));
    // Compatibility mode takes 8 bytes of a descriptor too.
    let (mut s, mut ram) = kernel();
    s.seg[seg::CS] = Segment { selector: KCODE32, attrs: 0xc09b, ..s.seg[seg::CS] };
    ram.poke(GDT + u64::from(LOCAL) + 8, &u64::MAX.to_le_bytes());
    s.gpr[0] = LOCAL.into();
    ok(&mut s, &mut ram, &[0x0f, 0x00, 0xd0]);
    assert_eq!(s.ldt.base, LDT);
    // An 8-byte TSS descriptor outside long mode.
    let (mut s, mut ram) = protected();
    s.gpr[0] = TASK32.into();
    ok(&mut s, &mut ram, &[0x0f, 0x00, 0xd8]);
    assert_eq!(s.tr.base, TSS32);
    s.gpr[0] = BUSY.into();
    assert_eq!(fault(&s, &ram, &[0x0f, 0x00, 0xd8]), gp(BUSY));
}

#[test]
fn questions_about_a_selector_answer_in_zf() {
    // At CPL 3: verr, verw, and what `lar` and `lsl` find.
    let (start, ram) = user_mode();
    let rights = |selector: u16| ram.peek(GDT + u64::from(selector & !7) + 4, 4) & 0xff_ff00;
    for (selector, reads, writes, seen, limit) in [
        (UDATA, true, true, true, 0xffff_ffff),
        (UCODE, true, false, true, 0xffff_ffff),
        (USTACK16, true, true, true, 0xffff),
        (KDATA, false, false, false, 0),
        (UDATA & !3, true, true, true, 0xffff_ffff),
        (CONFORMING | 3, true, false, true, 0xffff_ffff),
        (0, false, false, false, 0),
        (TASK, false, false, false, 0),
        (0xfff8, false, false, false, 0),
    ] {
        let ask = |bytes: &[u8]| {
            let (mut s, mut ram) = (start.clone(), ram.clone());
            (s.gpr[0], s.gpr[1], s.rflags) =
                (selector.into(), u64::MAX, s.rflags | rflags::CF | if selector & 8 == 0 { rflags::ZF } else { 0 });
            ok(&mut s, &mut ram, bytes);
            assert_eq!(s.rflags & rflags::CF, rflags::CF);
            (s.rflags & rflags::ZF != 0, s.gpr[1])
        };
        assert_eq!(ask(&[0x0f, 0x00, 0xe0]).0, reads, "verr {selector:x}");
        assert_eq!(ask(&[0x0f, 0x00, 0xe8]).0, writes, "verw {selector:x}");
        assert_eq!(ask(&[0x0f, 0x02, 0xc8]), (seen, if seen { rights(selector) } else { u64::MAX }), "lar {selector:x}");
        assert_eq!(ask(&[0x0f, 0x03, 0xc8]), (seen, if seen { limit } else { u64::MAX }), "lsl {selector:x}");
    }
    // A call gate has rights but no limit, and a TSS both, at CPL 0.
    let (s, ram) = kernel();
    for (selector, lar, lsl) in [(GATE, true, false), (TASK, true, true), (LOCAL, true, true)] {
        for (op, seen) in [(2, lar), (3, lsl)] {
            let (mut s, mut ram) = (s.clone(), ram.clone());
            s.gpr[0] = selector.into();
            ok(&mut s, &mut ram, &[0x0f, op, 0xc8]);
            assert_eq!(s.rflags & rflags::ZF != 0, seen, "{op} {selector:x}");
            // Not with something where the next descriptor's type would be.
            ram.poke(GDT + u64::from(selector) + 13, &[1]);
            ok(&mut s, &mut ram, &[0x0f, op, 0xc8]);
            assert_eq!(s.rflags & rflags::ZF, 0, "{op} {selector:x}");
            // Compatibility mode only looks there for a gate.
            s.seg[seg::CS] = Segment { selector: KCODE32, attrs: 0xc09b, ..s.seg[seg::CS] };
            ok(&mut s, &mut ram, &[0x0f, op, 0xc8]);
            assert_eq!(s.rflags & rflags::ZF != 0, selector != GATE, "{op} {selector:x}");
        }
    }
    // Real mode has none of them.
    let s = state(Mode::Bits16);
    for bytes in [&[0x0f, 0x00, 0xe0][..], &[0x0f, 0x02, 0xc8], &[0x0f, 0x00, 0xc0], &[0x0f, 0x00, 0xd8], &[0x63, 0xc8]] {
        assert_eq!(fault(&s, &Ram::default(), bytes), UD);
    }
}

#[test]
fn arpl_raises_an_rpl() {
    let (mut s, mut ram) = protected();
    (s.gpr[0], s.gpr[1]) = (0xabcd_0010, 3);
    // arpl ax, cx: twice
    ok(&mut s, &mut ram, &[0x63, 0xc8]);
    assert_eq!((s.gpr[0], s.rflags & rflags::ZF), (0xabcd_0013, rflags::ZF));
    ok(&mut s, &mut ram, &[0x63, 0xc8]);
    assert_eq!((s.gpr[0], s.rflags & rflags::ZF), (0xabcd_0013, 0));
    // arpl [ebx], cx in memory that can't be written, which only matters when there is something to write.
    s.gpr[3] = DATA;
    ram.no_write.extend(DATA..DATA + 2);
    assert_eq!(fault(&s, &ram, &[0x63, 0x0b]), Exception::page_fault(2, DATA));
    s.gpr[1] = 0;
    ok(&mut s, &mut ram, &[0x63, 0x0b]);
}

#[test]
fn the_gs_bases_change_places() {
    let (mut s, mut ram) = kernel();
    (s.seg[seg::GS].base, s.msr.kernel_gs_base) = (1, 2);
    ok(&mut s, &mut ram, &[0x0f, 0x01, 0xf8]);
    assert_eq!((s.seg[seg::GS].base, s.msr.kernel_gs_base), (2, 1));
    let (mut s, mut ram) = user_mode();
    s.gpr[0] = 0xffff_8765_4321;
    // wrgsbase rax isn't canonical; wrfsbase eax is; rdfsbase rcx
    assert_eq!(fault(&s, &ram, &[0xf3, 0x48, 0x0f, 0xae, 0xd8]), GP0);
    ok(&mut s, &mut ram, &[0xf3, 0x0f, 0xae, 0xd0]);
    ok(&mut s, &mut ram, &[0xf3, 0x48, 0x0f, 0xae, 0xc1]);
    assert_eq!((s.seg[seg::FS].base, s.gpr[1]), (0x8765_4321, 0x8765_4321));
    s.cr4 &= !cr4::FSGSBASE;
    assert_eq!(fault(&s, &ram, &[0xf3, 0x48, 0x0f, 0xae, 0xc1]), UD);
}

/// `jmp` or `call` far through memory, with 64-bit operands.
fn far(op: u8) -> [u8; 3] {
    [0x48, 0xff, op << 3 | 3]
}

const JMP: u8 = 5;
const CALL: u8 = 3;

fn point(s: &mut CpuState, ram: &mut Ram, selector: u16, offset: u64) {
    s.gpr[3] = DATA;
    ram.poke(DATA, &offset.to_le_bytes());
    ram.poke(DATA + 8, &selector.to_le_bytes());
}

#[test]
fn a_far_jump_checks_its_code_segment() {
    for (selector, offset, wrong) in [
        (KCODE, 0xffff_8000_0000_0000, None),
        (KCODE, 1 << 47, Some(GP0)),
        (KCODE32, 0xffff_ffff, None),
        (KCODE16, 0x1_0000, Some(GP0)),
        (KCODE | 3, 0, Some(gp(KCODE))),
        (UCODE, 0, Some(gp(UCODE))),
        (CONFORMING, 0, None),
        (KDATA, 0, Some(gp(KDATA))),
        (BOTH, 0, Some(gp(BOTH))),
        (ABSENT_CODE, 0, Some(Exception::not_present(ABSENT_CODE.into()))),
        (TASK, 0, Some(gp(TASK))),
        (0, 0, Some(GP0)),
        (0xfff8, 0, Some(gp(0xfff8))),
    ] {
        let (mut s, mut ram) = kernel();
        point(&mut s, &mut ram, selector, offset);
        if let Some(wrong) = wrong {
            assert_eq!(fault(&s, &ram, &far(JMP)), wrong, "{selector:x}:{offset:x}");
        } else {
            goes(&mut s, &mut ram, &far(JMP));
            assert_eq!((s.seg[seg::CS].selector, s.rip, s.gpr[4]), (selector, offset, STACK));
        }
    }
    // Bits 63:32 of an offset into 32-bit code are ignored.
    let (mut s, mut ram) = kernel();
    point(&mut s, &mut ram, KCODE32, 0x1234_0000_5000);
    goes(&mut s, &mut ram, &far(JMP));
    assert_eq!(s.rip, 0x5000);
    // Conforming code runs at its caller's CPL, which its RPL then says.
    let (mut s, mut ram) = user_mode();
    point(&mut s, &mut ram, CONFORMING, 0x5000);
    goes(&mut s, &mut ram, &far(JMP));
    assert_eq!((s.seg[seg::CS].selector, s.cpl()), (CONFORMING | 3, 3));
}

#[test]
fn a_far_call_and_its_return() {
    let (start, mut ram) = kernel();
    let mut s = start.clone();
    point(&mut s, &mut ram, KCODE, 0x5000);
    let before = s.clone();
    goes(&mut s, &mut ram, &far(CALL));
    assert_eq!((s.rip, s.gpr[4]), (0x5000, STACK - 16));
    assert_eq!((ram.peek(STACK - 16, 8), ram.peek(STACK - 8, 8)), (CODE + 3, KCODE.into()));
    // retfq
    goes(&mut s, &mut ram, &[0x48, 0xcb]);
    assert_eq!(s, CpuState { rip: CODE + 3, ..before });

    // To 32-bit code, from a stack above 4 GiB: the frame is at ESP.
    let mut s = CpuState { rip: CODE, ..start };
    s.gpr[4] = 0x7_0000_0000 | STACK;
    point(&mut s, &mut ram, KCODE32, 0x5000);
    goes(&mut s, &mut ram, &far(CALL));
    assert_eq!((s.rip, s.gpr[4], ram.peek(STACK - 8, 8)), (0x5000, STACK - 16, KCODE.into()));

    // Neither half of the frame is written if one can't be.
    for at in [STACK - 16, STACK - 8] {
        let (mut s, mut ram) = kernel();
        point(&mut s, &mut ram, KCODE, 0x5000);
        ram.no_write.insert(at);
        assert_eq!(fault(&s, &ram, &far(CALL)).address, Some(at));
    }
}

#[test]
fn a_call_gate_switches_stacks_and_retf_comes_back() {
    let (start, mut ram) = user_mode();
    let mut s = start.clone();
    // The gate has the offset; the pointer's is ignored.
    point(&mut s, &mut ram, GATE | 3, 0x1234);
    let before = s.clone();
    goes(&mut s, &mut ram, &far(CALL));
    assert_eq!((s.rip, s.cpl(), s.gpr[4]), (0x5_0000, 0, RSP0 - 32));
    assert_eq!((s.seg[seg::CS].selector, s.seg[seg::SS].selector), (KCODE, 0));
    let frame: Vec<u64> = (0..4).map(|n| ram.peek(RSP0 - 32 + 8 * n, 8)).collect();
    assert_eq!(frame, [CODE + 3, UCODE.into(), STACK, UDATA.into()]);
    // retfq 8: frees on both stacks.
    let mut inner = s.clone();
    inner.gpr[4] -= 8;
    ram.poke(RSP0 - 40, &(CODE + 3).to_le_bytes());
    ram.poke(RSP0 - 32, &u64::from(UCODE).to_le_bytes());
    goes(&mut inner, &mut ram, &[0x48, 0xca, 8, 0]);
    assert_eq!((inner.rip, inner.cpl(), inner.gpr[4]), (CODE + 3, 3, STACK + 8));
    assert_eq!(inner.seg, before.seg);

    // Each push may fault, and then nothing has happened.
    for n in 1..=4 {
        let (mut s, mut ram) = user_mode();
        point(&mut s, &mut ram, GATE | 3, 0);
        ram.no_write.insert(RSP0 - 8 * n);
        assert_eq!(fault(&s, &ram, &far(CALL)).address, Some(RSP0 - 8 * n));
    }
    // A jump can't change the CPL; a gate for CPL 0 isn't CPL 3's; one that isn't there.
    let (mut s, mut ram) = user_mode();
    point(&mut s, &mut ram, GATE | 3, 0);
    assert_eq!(fault(&s, &ram, &far(JMP)), gp(KCODE));
    ram.poke(GDT + u64::from(GATE), &gate(0xc, 0, KCODE, 0x5_0000, 0));
    assert_eq!(fault(&s, &ram, &far(CALL)), gp(GATE));
    ram.poke(GDT + u64::from(GATE) + 5, &[0x6c]);
    assert_eq!(fault(&s, &ram, &far(CALL)), Exception::not_present(GATE.into()));
    // A gate to 32-bit code, and a TSS without room for RSP0.
    ram.poke(GDT + u64::from(GATE), &gate(0xc, 3, KCODE32, 0x5_0000, 0));
    assert_eq!(fault(&s, &ram, &far(CALL)), gp(KCODE32));
    ram.poke(GDT + u64::from(GATE), &gate(0xc, 3, KCODE, 0x5_0000, 0));
    s.tr.limit = 10;
    assert_eq!(fault(&s, &ram, &far(CALL)), Exception::invalid_tss(TASK.into()));
}

/// Protected mode's gate copies its parameters to the new stack.
#[test]
fn a_32_bit_call_gate_copies_parameters() {
    let (mut s, mut ram) = protected_user();
    ram.poke(STACK, &[1, 0, 0, 0, 2, 0, 0, 0]);
    // call b3:0
    let before = s.clone();
    goes(&mut s, &mut ram, &[0x9a, 0, 0, 0, 0, 0xb3, 0]);
    let frame: Vec<u64> = (0..6).map(|n| ram.peek(RSP0 - 24 + 4 * n, 4)).collect();
    assert_eq!(frame, [CODE + 7, UCODE32.into(), 1, 2, STACK, UDATA.into()]);
    assert_eq!((s.gpr[4], s.cpl(), s.rip, s.seg[seg::SS].selector), (RSP0 - 24, 0, 0x5_0000, KDATA));
    // retf 8
    goes(&mut s, &mut ram, &[0xca, 8, 0]);
    assert_eq!((s.rip, s.gpr[4], s.seg), (CODE + 7, STACK + 8, before.seg));
}

#[test]
fn a_return_to_an_outer_level_takes_the_inner_levels_segments() {
    let (mut s, mut ram) = kernel();
    s.seg[seg::DS].selector = KDATA;
    s.seg[seg::GS] = Segment { selector: 0, attrs: 0, limit: 0, base: 0x9999 };
    s.seg[seg::ES] = Segment { selector: UDATA, attrs: 0xc0f3, limit: u32::MAX, base: 0 };
    s.seg[seg::FS] = Segment { selector: CONFORMING, attrs: 0xa09f, limit: u32::MAX, base: 0 };
    let frame = [CODE, UCODE.into(), STACK, UDATA.into()];
    ram.poke(STACK, &frame.map(u64::to_le_bytes).concat());
    goes(&mut s, &mut ram, &[0x48, 0xcb]);
    assert_eq!(s.cpl(), 3);
    assert_eq!(s.seg[seg::DS], Segment::default());
    assert_eq!([seg::GS, seg::ES, seg::FS].map(|n| s.seg[n].selector), [0, UDATA, CONFORMING]);
    assert_eq!(s.seg[seg::GS].base, 0x9999);
}

#[test]
fn a_far_return_reads_two_bytes_of_a_selector_and_frees_on_the_new_codes_stack() {
    // retf from 32-bit code, with nothing behind the selector's two bytes.
    let (mut s, mut ram) = compatibility();
    ram.poke(STACK, &0x5000u32.to_le_bytes());
    ram.poke(STACK + 4, &UCODE.to_le_bytes());
    ram.no_read.extend(STACK + 6..STACK + 16);
    let from = s.clone();
    goes(&mut s, &mut ram, &[0xcb]);
    assert_eq!((s.rip, s.gpr[4], s.is_64bit()), (0x5000, STACK + 8, true));
    // From a 16-bit stack to 64-bit code the pointer passes 64 KiB, but what is freed doesn't.
    for (room, sp) in [(0xffe0, STACK + 0xffe8), (0xffff, STACK + 7)] {
        let mut s = from.clone();
        s.seg[seg::SS] = Segment { selector: USTACK16, attrs: 0xf3, limit: 0xffff, base: 0 };
        let [low, high] = u16::to_le_bytes(room);
        goes(&mut s, &mut ram, &[0xca, low, high]);
        assert_eq!(s.gpr[4], sp);
    }
    // The same for iret, whose frame ends at 64 KiB; to 32-bit code the pointer wraps.
    for (code, sp) in [(UCODE, 0x1_0000), (UCODE32, 0)] {
        let mut s = from.clone();
        s.seg[seg::SS] = Segment { selector: USTACK16, attrs: 0xf3, limit: 0xffff, base: 0 };
        s.gpr[4] = 0xfff4;
        ram.poke(0xfff4, &[0x5000, u32::from(code), 0x202].map(u32::to_le_bytes).concat());
        goes(&mut s, &mut ram, &[0xcf]);
        assert_eq!((s.rip, s.gpr[4]), (0x5000, sp));
    }
}

#[test]
fn real_mode_far_transfers() {
    let mut s = state(Mode::Bits16);
    let mut ram = Ram::default();
    // call 2000:0030, and retf.
    goes(&mut s, &mut ram, &[0x9a, 0x30, 0, 0, 0x20]);
    assert_eq!((s.seg[seg::CS].base, s.rip, s.gpr[4]), (0x20000, 0x30, STACK - 4));
    assert_eq!((ram.peek(STACK - 4, 2), ram.peek(STACK - 2, 2)), (CODE + 5, 0));
    goes(&mut s, &mut ram, &[0xcb]);
    assert_eq!((s.seg[seg::CS].base, s.rip, s.gpr[4]), (0, CODE + 5, STACK));
}

/// Outside long mode a GDT near 4 GiB goes on at 0: also where the accessed bit is set.
#[test]
fn a_table_across_4_gib_goes_on_at_0() {
    for (base, at) in [(0xffff_fff0u64, 0u64), (0xffff_ffec, 0xffff_fffc)] {
        let (mut s, mut ram) = protected();
        s.gdt = Table { base, limit: 0xff };
        let fresh = descriptor(0, 0xf_ffff, 0x92, 0xc).to_le_bytes();
        for (n, byte) in fresh.iter().enumerate() {
            ram.poke((at + n as u64) & 0xffff_ffff, &[*byte]);
        }
        assert_eq!(move_to(&mut s, &mut ram, seg::DS, 0x10), Ok(()));
        assert_eq!(s.seg[seg::DS].attrs, 0xc093);
        assert_eq!(ram.peek((at + 5) & 0xffff_ffff, 1), 0x93, "{base:x}");
        assert!(ram.accesses.iter().all(|&(at, len)| at + len as u64 <= 1 << 32), "{:x?}", ram.accesses);
    }
}
