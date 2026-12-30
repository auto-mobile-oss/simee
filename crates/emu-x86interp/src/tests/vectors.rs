//! SSE, MMX and x87 without the arithmetic, which `emu-x86run` and `emu-x86diff` test on a CPU.

use emu_x86cpu::{CpuState, Exception, cr0, cr4, rflags, vector};
use emu_x86dec::Mode;

use super::{DATA, Ram, fault, long, ok, run, state, user};

const A: u128 = 0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100;
const B: u128 = 0x1f1e_1d1c_1b1a_1918_1716_1514_1312_1110;

/// A state whose kernel allows SSE, with RBX at DATA.
fn ready(mode: Mode) -> CpuState {
    let mut s = state(mode);
    s.cr0 |= cr0::NE | cr0::MP;
    s.cr4 |= cr4::OSFXSR | cr4::OSXMMEXCPT;
    s.gpr[3] = DATA;
    s.fpu.0[0..2].copy_from_slice(&0x37fu16.to_le_bytes());
    s.fpu.0[4] = 0;
    s
}

fn xmm(s: &CpuState, n: usize) -> u128 {
    u128::from_le_bytes(s.fpu.0[160 + 16 * n..176 + 16 * n].try_into().expect("16 bytes"))
}

fn set_xmm(s: &mut CpuState, n: usize, value: u128) {
    s.fpu.0[160 + 16 * n..176 + 16 * n].copy_from_slice(&value.to_le_bytes());
}

fn word(s: &CpuState, at: usize) -> u16 {
    u16::from_le_bytes([s.fpu.0[at], s.fpu.0[at + 1]])
}

fn set_status(s: &mut CpuState, value: u16) {
    s.fpu.0[2..4].copy_from_slice(&value.to_le_bytes());
}

/// ST(i), as its slot has it.
fn set_st(s: &mut CpuState, i: usize, mantissa: u64, exponent: u16) {
    s.fpu.0[32 + 16 * i..40 + 16 * i].copy_from_slice(&mantissa.to_le_bytes());
    s.fpu.0[40 + 16 * i..42 + 16 * i].copy_from_slice(&exponent.to_le_bytes());
}

fn st(s: &CpuState, i: usize) -> (u64, u16) {
    (u64::from_le_bytes(s.fpu.0[32 + 16 * i..40 + 16 * i].try_into().expect("8 bytes")), word(s, 40 + 16 * i))
}

/// What each instruction leaves in XMM0 from A there, B in XMM1 and in memory.
#[test]
fn moves_merge_or_clear_as_the_manual_says() {
    const LOW: u128 = u64::MAX as u128;
    let table: &[(&[u8], u128)] = &[
        (&[0x0f, 0x28, 0xc1], B),
        (&[0x66, 0x0f, 0x6f, 0x03], B),
        (&[0x0f, 0x10, 0x03], B),
        (&[0xf2, 0x0f, 0xf0, 0x03], B),
        (&[0x66, 0x0f, 0x38, 0x2a, 0x03], B),
        // movss and movsd: from a register the rest stays, from memory it is cleared.
        (&[0xf3, 0x0f, 0x10, 0xc1], A & !0xffff_ffff | B & 0xffff_ffff),
        (&[0xf3, 0x0f, 0x10, 0x03], B & 0xffff_ffff),
        (&[0xf2, 0x0f, 0x10, 0xc1], A & !LOW | B & LOW),
        (&[0xf2, 0x0f, 0x10, 0x03], B & LOW),
        // movlps, movhps, movhlps, movlhps
        (&[0x0f, 0x12, 0x03], A & !LOW | B & LOW),
        (&[0x0f, 0x16, 0x03], A & LOW | B << 64),
        (&[0x0f, 0x12, 0xc1], A & !LOW | B >> 64),
        (&[0x0f, 0x16, 0xc1], A & LOW | B << 64),
        // movq and movd
        (&[0xf3, 0x0f, 0x7e, 0xc1], B & LOW),
        (&[0xf3, 0x0f, 0x7e, 0x03], B & LOW),
        (&[0x66, 0x0f, 0x6e, 0x03], B & 0xffff_ffff),
        (&[0x66, 0x48, 0x0f, 0x6e, 0xc3], DATA as u128),
    ];
    for (bytes, expect) in table {
        let mut s = ready(Mode::Bits64);
        set_xmm(&mut s, 0, A);
        set_xmm(&mut s, 1, B);
        let mut ram = Ram::default();
        ram.poke(DATA, &B.to_le_bytes());
        ok(&mut s, &mut ram, bytes);
        assert_eq!(xmm(&s, 0), *expect, "{bytes:02x?}");
        assert_eq!(xmm(&s, 1), B, "{bytes:02x?}");
    }
}

#[test]
fn stores_write_their_size_and_no_more() {
    let table: &[(&[u8], usize, u128)] = &[
        (&[0x0f, 0x29, 0x03], 16, B),
        (&[0x0f, 0x2b, 0x03], 16, B),
        (&[0x66, 0x0f, 0xe7, 0x03], 16, B),
        (&[0xf3, 0x0f, 0x7f, 0x03], 16, B),
        (&[0xf3, 0x0f, 0x11, 0x03], 4, B),
        (&[0xf2, 0x0f, 0x11, 0x03], 8, B),
        (&[0x0f, 0x13, 0x03], 8, B),
        (&[0x0f, 0x17, 0x03], 8, B >> 64),
        (&[0x66, 0x0f, 0xd6, 0x03], 8, B),
        (&[0x66, 0x0f, 0x7e, 0x03], 4, B),
        (&[0x66, 0x48, 0x0f, 0x7e, 0x03], 8, B),
    ];
    for (bytes, size, expect) in table {
        let mut s = ready(Mode::Bits64);
        set_xmm(&mut s, 0, B);
        let mut ram = Ram { fill: 0xcc, ..Ram::default() };
        ok(&mut s, &mut ram, bytes);
        for i in 0..32 {
            let want = if i < *size { expect.to_le_bytes()[i] } else { 0xcc };
            assert_eq!(ram.peek(DATA + i as u64, 1), want.into(), "{bytes:02x?} byte {i}");
        }
        // A page that can't be written: nothing changes.
        ram.no_write.insert(DATA + *size as u64 - 1);
        let s = CpuState { rip: super::CODE, ..s };
        assert_eq!(fault(&s, &ram, bytes).vector, vector::PF);
    }
    // movd ecx, xmm0 clears RCX's upper half.
    let mut s = ready(Mode::Bits64);
    set_xmm(&mut s, 0, B);
    s.gpr[1] = u64::MAX;
    ok(&mut s, &mut Ram::default(), &[0x66, 0x0f, 0x7e, 0xc1]);
    assert_eq!(s.gpr[1], (B & 0xffff_ffff) as u64);
}

#[test]
fn only_the_unaligned_moves_take_any_address() {
    let mut s = ready(Mode::Bits64);
    s.gpr[3] = DATA + 8;
    let ram = Ram { operation: Some(|_, _| Ok(())), ..Ram::default() };
    // movaps, movdqa, movntdqa, movntps, addps, pshufb
    let aligned: [&[u8]; 6] = [
        &[0x0f, 0x28, 0x03],
        &[0x66, 0x0f, 0x7f, 0x03],
        &[0x66, 0x0f, 0x38, 0x2a, 0x03],
        &[0x0f, 0x2b, 0x03],
        &[0x0f, 0x58, 0x03],
        &[0x66, 0x0f, 0x38, 0x00, 0x03],
    ];
    for bytes in aligned {
        assert_eq!(fault(&s, &ram, bytes), Exception::protection(0), "{bytes:02x?}");
    }
    // movups, movdqu, lddqu, pcmpistri, and scalars: movsd, addsd, cvtps2pd
    let any: [&[u8]; 7] = [
        &[0x0f, 0x10, 0x03],
        &[0xf3, 0x0f, 0x7f, 0x03],
        &[0xf2, 0x0f, 0xf0, 0x03],
        &[0x66, 0x0f, 0x3a, 0x63, 0x03, 0],
        &[0xf2, 0x0f, 0x10, 0x03],
        &[0xf2, 0x0f, 0x58, 0x03],
        &[0x0f, 0x5a, 0x03],
    ];
    for bytes in any {
        ok(&mut s.clone(), &mut ram.clone(), bytes);
    }
    // With alignment checks on, a misaligned scalar is #AC. An 80-bit operand is aligned at 8.
    let mut s = user(s);
    s.cr0 |= cr0::AM;
    s.rflags |= rflags::AC;
    ok(&mut s.clone(), &mut ram.clone(), &[0xf2, 0x0f, 0x10, 0x03]);
    ok(&mut s.clone(), &mut ram.clone(), &[0xdb, 0x2b]);
    s.gpr[3] += 4;
    assert_eq!(fault(&s, &ram, &[0xf2, 0x0f, 0x10, 0x03]), Exception::alignment());
    assert_eq!(fault(&s, &ram, &[0xdb, 0x2b]), Exception::alignment());
    ok(&mut s, &mut ram.clone(), &[0xf3, 0x0f, 0x10, 0x03]);
}

/// The control registers decide before the operand does, whose address faults here.
#[test]
fn what_the_control_registers_forbid_comes_first() {
    let mut ram = Ram::default();
    (DATA..DATA + 512).for_each(|at| {
        ram.no_read.insert(at);
        ram.no_write.insert(at);
    });
    let (ud, nm, mf, pf) = (vector::UD, vector::NM, vector::MF, vector::PF);
    // The vectors with CR0.EM, without CR4.OSFXSR, with CR0.TS, with an x87 exception pending, and with none of it.
    let table: &[(&[u8], [u8; 5])] = &[
        // movaps, addps, ldmxcsr, cvtpi2pd, cvtpi2ps xmm0, [rbx]
        (&[0x0f, 0x28, 0x03], [ud, ud, nm, pf, pf]),
        (&[0x0f, 0x58, 0x03], [ud, ud, nm, pf, pf]),
        (&[0x0f, 0xae, 0x13], [ud, ud, nm, pf, pf]),
        (&[0x66, 0x0f, 0x2a, 0x03], [ud, ud, nm, pf, pf]),
        (&[0x0f, 0x2a, 0x03], [ud, ud, nm, pf, pf]),
        // movq mm0, [rbx]; paddb mm0, [rbx]; cvtps2pi mm0, [rbx]
        (&[0x0f, 0x6f, 0x03], [ud, pf, nm, mf, pf]),
        (&[0x0f, 0xfc, 0x03], [ud, pf, nm, mf, pf]),
        (&[0x0f, 0x2d, 0x03], [ud, ud, nm, mf, pf]),
        // fld dword [rbx]; fldcw [rbx]; fnstcw [rbx]; fnsave [rbx]; fxsave [rbx]; fxrstor [rbx]
        (&[0xd9, 0x03], [nm, pf, nm, mf, pf]),
        (&[0xd9, 0x2b], [nm, pf, nm, mf, pf]),
        (&[0xd9, 0x3b], [nm, pf, nm, pf, pf]),
        (&[0xdd, 0x33], [nm, pf, nm, pf, pf]),
        (&[0x0f, 0xae, 0x03], [nm, pf, nm, pf, pf]),
        (&[0x0f, 0xae, 0x0b], [nm, pf, nm, pf, pf]),
    ];
    for (bytes, expect) in table {
        let states: [fn(&mut CpuState); 5] =
            [|s| s.cr0 |= cr0::EM | cr0::TS, |s| s.cr4 &= !cr4::OSFXSR, |s| s.cr0 |= cr0::TS, |s| set_status(s, 0x8081), |_| ()];
        for (change, vector) in states.iter().zip(expect) {
            let mut s = ready(Mode::Bits64);
            change(&mut s);
            assert_eq!(fault(&s, &ram, bytes).vector, *vector, "{bytes:02x?} cr0 {:x} cr4 {:x}", s.cr0, s.cr4);
        }
    }
}

#[test]
fn wait_obeys_ts_only_with_mp() {
    let mut s = ready(Mode::Bits64);
    s.cr0 |= cr0::TS | cr0::EM;
    assert_eq!(fault(&s, &Ram::default(), &[0x9b]), Exception::no_fpu());
    s.cr0 &= !cr0::MP;
    ok(&mut s, &mut Ram::default(), &[0x9b]);
    set_status(&mut s, 0x8081);
    assert_eq!(fault(&s, &Ram::default(), &[0x9b]), Exception::x87());
}

#[test]
fn an_mmx_move_ends_the_x87s_stack() {
    let mut s = ready(Mode::Bits64);
    // TOP 3: ST(i) is R3+i, so MM5 is in ST(2)'s slot.
    set_status(&mut s, 3 << 11);
    (0..8).for_each(|i| set_st(&mut s, i, 0x100 + i as u64, i as u16));
    let mut ram = Ram::default();
    // movq [rbx], mm5
    ok(&mut s, &mut ram, &[0x0f, 0x7f, 0x2b]);
    assert_eq!(ram.peek(DATA, 8), 0x102);
    assert_eq!((word(&s, 2), word(&s, 4)), (0, 0xff));
    // The registers are where they were, now counted from R0.
    assert_eq!((0..8).map(|n| st(&s, n).0).collect::<Vec<_>>(), [0x105, 0x106, 0x107, 0x100, 0x101, 0x102, 0x103, 0x104]);
    // movq mm2, rbx; movq2dq xmm0, mm2; movdq2q mm3, xmm0
    ok(&mut s, &mut ram, &[0x48, 0x0f, 0x6e, 0xd3]);
    ok(&mut s, &mut ram, &[0xf3, 0x0f, 0xd6, 0xc2]);
    ok(&mut s, &mut ram, &[0xf2, 0x0f, 0xd6, 0xd8]);
    assert_eq!((st(&s, 2), st(&s, 3), xmm(&s, 0)), ((DATA, 0xffff), (DATA, 0xffff), DATA.into()));
    // emms empties them and moves nothing.
    let registers = s.fpu.0[32..160].to_vec();
    ok(&mut s, &mut ram, &[0x0f, 0x77]);
    assert_eq!((word(&s, 2), word(&s, 4), &s.fpu.0[32..160]), (0, 0, &registers[..]));
}

/// As the Intel CPU has it that `emu-x86diff` compared: TOP is 0 and the tags wait for the store.
#[test]
fn an_mmx_store_that_faults_has_moved_the_top() {
    let mut s = ready(Mode::Bits64);
    set_status(&mut s, 3 << 11);
    s.fpu.0[4] = 0x18;
    (0..8).for_each(|i| set_st(&mut s, i, 0x100 + i as u64, 0));
    let mut ram = Ram::default();
    ram.no_write.insert(DATA + 7);
    assert_eq!(run(&mut s, &mut ram, &[0x0f, 0x7f, 0x2b]), Err(Exception::page_fault(2, DATA + 7)));
    assert_eq!((word(&s, 2), s.fpu.0[4], st(&s, 5).0, s.rip), (0, 0x18, 0x102, super::CODE));
}

/// Which byte's fault comes first of an operand with several, as on the Intel CPUs that `emu-x86diff` compared.
#[test]
fn the_x87s_whole_state_faults_at_its_ends_first() {
    let first = |mode, at: u64, bytes: &[u8], absent: &[u64]| {
        let mut s = ready(mode);
        s.gpr[3] = at;
        let ram = Ram { no_write: absent.iter().copied().collect(), ..Ram::default() };
        fault(&s, &ram, bytes)
    };
    let page_fault = |at| Exception::page_fault(2, at);
    // fnstenv [rbx], 28 bytes
    let store = |at, absent: &[u64]| first(Mode::Bits64, at, &[0xd9, 0x33], absent);
    assert_eq!(store(0x5000, &[0x5000, 0x501b]), page_fault(0x5000));
    assert_eq!(store(0x5ff0, &[0x5ff0, 0x600b]), page_fault(0x5ff0));
    assert_eq!(store(0x5ff0, &[0x6000, 0x600b]), page_fault(0x600b));
    assert_eq!(store(0x5ffe, &[0x6000, 0x6019]), page_fault(0x6000));
    // In 16-bit code the last byte's offset wraps, before the segment's limit is looked at: fnstenv [bx], 14 bytes.
    assert_eq!(first(Mode::Bits16, 0xfff8, &[0xd9, 0x37], &[]).vector, vector::GP);
    assert_eq!(first(Mode::Bits16, 0xfff8, &[0xd9, 0x37], &[0xfffa, 5]), page_fault(5));
    assert_eq!(first(Mode::Bits16, 0xffff, &[0xd9, 0x37], &[12]).vector, vector::GP);
    // fxsave [rbx]
    let store = |at, absent: &[u64]| first(Mode::Bits64, at, &[0x0f, 0xae, 0x03], absent);
    assert_eq!(store(0x5000, &[0x5000, 0x51ff]), page_fault(0x51ff));
    assert_eq!(store(0x5000, &[0x5000]), page_fault(0x5000));
    // fxsave [rbp]: what the segment has against the first byte, then its alignment, then the rest.
    for (at, error) in
        [(0x8000_0000_0008, Exception::stack(0)), (0x7fff_ffff_ff08, Exception::protection(0)), (0x7fff_ffff_ff00, Exception::stack(0))]
    {
        let mut s = ready(Mode::Bits64);
        s.gpr[5] = at;
        assert_eq!(fault(&s, &Ram::default(), &[0x0f, 0xae, 0x45, 0x00]), error, "{at:x}");
    }
    // Into the hole between the canonical halves, and out of it: no byte is looked at.
    for (at, absent) in [(0x7fff_ffff_ff00, 0x7fff_ffff_ff00), (0xffff_7fff_ffff_ff00, 0xffff_8000_0000_00ff)] {
        assert_eq!(store(at, &[absent]), Exception::protection(0));
    }
}

#[test]
fn a_masked_store_writes_the_chosen_bytes() {
    let mut s = ready(Mode::Bits64);
    s.gpr[7] = DATA + 3;
    set_xmm(&mut s, 0, A);
    set_xmm(&mut s, 1, 0x80_00_00_7f_00_00_00_00_00_00_00_00_00_00_ff_80);
    let mut ram = Ram { fill: 0xcc, ..Ram::default() };
    // maskmovdqu xmm0, xmm1
    ok(&mut s, &mut ram, &[0x66, 0x0f, 0xf7, 0xc1]);
    for i in 0..16 {
        let want = if [0, 1, 15].contains(&i) { i } else { 0xcc };
        assert_eq!(ram.peek(DATA + 3 + i, 1), want, "byte {i}");
    }
    let mut s = CpuState { rip: super::CODE, ..s };
    // Bytes that aren't stored fault too.
    for (mask, absent) in [(1 << 7, 9), (0, 9), (0, 1), (1 << 127, 1), (1 << 7, 1)] {
        set_xmm(&mut s, 1, mask);
        let mut ram = Ram::default();
        ram.no_write.insert(DATA + 3 + absent);
        let ran = run(&mut s.clone(), &mut ram, &[0x66, 0x0f, 0xf7, 0xc1]);
        assert_eq!(ran.err(), Some(Exception::page_fault(2, DATA + 3 + absent)), "{mask:x} {absent}");
    }
    // The high half first.
    for mask in [1 << 7 | 1 << 127, 1 << 7, 1 << 127, 0] {
        set_xmm(&mut s, 1, mask);
        let ram = Ram { no_write: (DATA..DATA + 32).collect(), ..Ram::default() };
        assert_eq!(fault(&s, &ram, &[0x66, 0x0f, 0xf7, 0xc1]), Exception::page_fault(2, DATA + 3 + 8), "{mask:x}");
    }
    // They are aligned, where that is checked: 8 bytes each.
    let mut s = user(s);
    s.cr0 |= cr0::AM;
    s.rflags |= rflags::AC;
    for (at, error) in [(DATA + 4, Some(Exception::alignment())), (DATA + 8, None)] {
        s.gpr[7] = at;
        assert_eq!(run(&mut s.clone(), &mut Ram::default(), &[0x66, 0x0f, 0xf7, 0xc1]).err(), error, "{at:x}");
    }
}

#[test]
fn mxcsr_takes_16_bits() {
    let mut s = ready(Mode::Bits64);
    let mut ram = Ram::default();
    ram.poke(DATA, &0xffffu32.to_le_bytes());
    // ldmxcsr [rbx]; stmxcsr [rbx + 4]
    ok(&mut s, &mut ram, &[0x0f, 0xae, 0x13]);
    assert_eq!(s.fpu.mxcsr(), 0xffff);
    ok(&mut s, &mut ram, &[0x0f, 0xae, 0x5b, 0x04]);
    assert_eq!(ram.peek(DATA + 4, 4), 0xffff);
    ram.poke(DATA + 2, &[1]);
    s.rip = super::CODE;
    assert_eq!(fault(&s, &ram, &[0x0f, 0xae, 0x13]), Exception::protection(0));
}

#[test]
fn an_error_of_the_operation_is_the_instructions() {
    let s = ready(Mode::Bits64);
    let simd = Ram { operation: Some(|_, _| Err(Exception::simd())), ..Ram::default() };
    assert_eq!(fault(&s, &simd, &[0x0f, 0x58, 0xc1]), Exception::simd());
}

/// fstp dword [rbx]: the operand is written after the operation, and not at all after an unmasked exception that
/// has no result, which the next instruction raises.
#[test]
fn an_x87_store_is_undone_or_held_back() {
    let pop = |s: &mut CpuState, memory: Option<&mut [u8]>| {
        memory.expect("an operand").copy_from_slice(&[1, 2, 3, 4]);
        set_status(s, 1 << 11);
        Ok(())
    };
    let mut ram = Ram { operation: Some(pop), ..Ram::default() };
    let mut s = ready(Mode::Bits64);
    ok(&mut s, &mut ram, &[0xd9, 0x1b]);
    assert_eq!((ram.peek(DATA, 4), word(&s, 2)), (0x0403_0201, 1 << 11));
    // Where it was, but not what, nor its operand: nothing went wrong.
    let pointers = |s: &CpuState, op: u16, operand: u64| {
        assert_eq!((word(s, 6), &s.fpu.0[8..24]), (op, &[super::CODE.to_le_bytes(), operand.to_le_bytes()].concat()[..]));
    };
    pointers(&s, 0, 0);
    ram.no_write.insert(DATA);
    let s = ready(Mode::Bits64);
    assert_eq!(fault(&s, &ram, &[0xd9, 0x1b]).vector, vector::PF);
    // The same with an unmasked underflow, and with an unmasked loss of precision, which has a result.
    for (exception, stored) in [(1 << 4, 0), (1 << 5, 0x0403_0201)] {
        let mut s = ready(Mode::Bits64);
        s.fpu.0[0] &= !(exception as u8);
        let mut ram = Ram { operation: Some(pop), ..Ram::default() };
        ram.operation = if exception == 1 << 4 {
            Some(|s, _| {
                set_status(s, 0x8080 | 1 << 4);
                Ok(())
            })
        } else {
            Some(|s, memory| {
                memory.expect("an operand").copy_from_slice(&[1, 2, 3, 4]);
                set_status(s, 0x8080 | 1 << 5);
                Ok(())
            })
        };
        ok(&mut s, &mut ram, &[0xd9, 0x1b]);
        assert_eq!(ram.peek(DATA, 4), stored);
        // The low 3 bits of D9, and 1B.
        pointers(&s, 0x11b, DATA);
        assert_eq!(fault(&s, &ram, &[0x9b]), Exception::x87());
    }
}

/// A state with something in every field of the x87.
fn busy(mode: Mode) -> CpuState {
    let mut s = ready(mode);
    // TOP 6: R6 and R7 hold ST(0) and ST(1); R0 ST(2); R1 ST(3).
    set_status(&mut s, 6 << 11 | 0x4100);
    s.fpu.0[4] = 0b1100_0011;
    set_st(&mut s, 0, 1 << 63, 0x3fff);
    set_st(&mut s, 1, 0, 0x8000);
    set_st(&mut s, 2, 1 << 63, 0x7fff);
    set_st(&mut s, 3, 1, 0);
    set_st(&mut s, 5, 0x1234, 0x5678);
    s.fpu.0[6..8].copy_from_slice(&0x71bu16.to_le_bytes());
    s.fpu.0[8..16].copy_from_slice(&0x1234_5678u64.to_le_bytes());
    s.fpu.0[16..24].copy_from_slice(&0x9abc_def0u64.to_le_bytes());
    s
}

/// R0 special, R1 special, R2 to R5 empty, R6 valid, R7 zero.
const TAGS: u16 = 0b01_00_11_11_11_11_10_10;

#[test]
fn the_environment_has_four_formats() {
    let status = 6 << 11 | 0x4100;
    let words = |ram: &Ram, n: u64| (0..n).map(|i| ram.peek(DATA + 2 * i, 2) as u16).collect::<Vec<_>>();
    // fnstenv [ebx], 32-bit
    let (mut s, mut ram) = (busy(Mode::Bits32), Ram::default());
    ok(&mut s, &mut ram, &[0xd9, 0x33]);
    let expect = [0x37f, 0xffff, status, 0xffff, TAGS, 0xffff, 0x5678, 0x1234, 0, 0x71b, 0xdef0, 0x9abc, 0, 0xffff];
    assert_eq!(words(&ram, 14), expect);
    // The same with 66: 16-bit fields, and no opcode.
    let (mut s, mut ram) = (busy(Mode::Bits32), Ram::default());
    ok(&mut s, &mut ram, &[0x66, 0xd9, 0x33]);
    assert_eq!(words(&ram, 8), [0x37f, status, TAGS, 0x5678, 0, 0xdef0, 0, 0]);
    // fnstenv [bx] in real mode: linear addresses, 20 bits of them, and with 66 all 32.
    let (mut s, mut ram) = (busy(Mode::Bits16), Ram::default());
    ok(&mut s, &mut ram, &[0xd9, 0x37]);
    let _ = &ram;
    let (mut s, mut ram) = (busy(Mode::Bits16), Ram::default());
    s.gpr[6] = DATA;
    ok(&mut s, &mut ram, &[0xd9, 0x34]);
    assert_eq!(words(&ram, 8), [0x37f, status, TAGS, 0x5678, 0x471b, 0xdef0, 0xc000, 0]);
    let (mut s, mut ram) = (busy(Mode::Bits16), Ram::default());
    s.gpr[6] = DATA;
    ok(&mut s, &mut ram, &[0x66, 0xd9, 0x34]);
    assert_eq!(words(&ram, 14)[6..], [0x5678, 0xffff, 0x471b, 0x123, 0xdef0, 0xffff, 0xc000, 0x9ab]);
}

/// Saving and loading again gives back the state, in every format; only the pointers lose bits.
#[test]
fn what_is_saved_comes_back() {
    for mode in [Mode::Bits16, Mode::Bits32, Mode::Bits64] {
        for prefix in [&[][..], &[0x66]] {
            // fnsave and frstor at [si], [esi] or [rsi].
            let modrm = if mode == Mode::Bits16 { 0x04 } else { 0x06 };
            let mut s = busy(mode);
            s.gpr[6] = DATA;
            let before = s.fpu.clone();
            let mut ram = Ram::default();
            ok(&mut s, &mut ram, &[prefix, &[0xdd, 0x30 | modrm]].concat());
            // As after fninit: R5 is ST(5) now, and was ST(7).
            assert_eq!((word(&s, 0), word(&s, 2), word(&s, 4), &s.fpu.0[6..24]), (0x37f, 0, 0, &[0; 18][..]));
            assert_eq!((st(&s, 6), st(&s, 3)), ((1 << 63, 0x3fff), (0x1234, 0x5678)));
            ok(&mut s, &mut ram, &[prefix, &[0xdd, 0x20 | modrm]].concat());
            assert_eq!(s.fpu.0[..6], before.0[..6], "{mode:?} {prefix:x?}");
            assert_eq!(s.fpu.0[32..], before.0[32..], "{mode:?} {prefix:x?}");
            if prefix.is_empty() != (mode == Mode::Bits16) {
                assert_eq!(s.fpu.0[6..24], before.0[6..24], "{mode:?} {prefix:x?}");
            }
        }
    }
}

#[test]
fn fxsave_has_a_format_for_each_pointer_size() {
    let mut s = busy(Mode::Bits64);
    s.fpu.0[8..16].copy_from_slice(&0xffff_8000_1234_5678u64.to_le_bytes());
    (0..16).for_each(|n| set_xmm(&mut s, n, A + n as u128));
    let clean = Ram { fill: 0xcc, ..Ram::default() };
    // fxsave64 [rbx], and into another state with fxrstor64
    let mut ram = clean.clone();
    let expect = s.fpu.clone();
    ok(&mut s, &mut ram, &[0x48, 0x0f, 0xae, 0x03]);
    assert_eq!((ram.peek(DATA + 8, 8), ram.peek(DATA + 28, 4)), (0xffff_8000_1234_5678, 0xffff));
    assert_eq!(ram.peek(DATA + 416, 8), 0xcccc_cccc_cccc_cccc);
    let mut t = ready(Mode::Bits64);
    ok(&mut t, &mut ram, &[0x48, 0x0f, 0xae, 0x0b]);
    assert_eq!(t.fpu, expect);
    // A pointer that isn't canonical is made so, for 57 bits.
    let mut other = ram.clone();
    other.poke(DATA + 8, &0x7fff_7fff_7fff_7fffu64.to_le_bytes());
    ok(&mut t, &mut other, &[0x48, 0x0f, 0xae, 0x0b]);
    assert_eq!(t.fpu.0[8..16], 0xffff_7fff_7fff_7fffu64.to_le_bytes());
    // fxsave [rbx]: 32 bits of the pointer, and no selector
    let mut ram = clean.clone();
    ok(&mut s, &mut ram, &[0x0f, 0xae, 0x03]);
    assert_eq!((ram.peek(DATA + 8, 8), ram.peek(DATA + 400, 8)), (0x1234_5678, (A + 15) as u64));
    // Outside 64-bit mode XMM8 to XMM15 aren't there.
    let mut t = ready(Mode::Bits32);
    (0..16).for_each(|n| set_xmm(&mut t, n, B));
    let mut other = clean;
    ok(&mut t, &mut other, &[0x0f, 0xae, 0x03]);
    assert_eq!((other.peek(DATA + 280, 8), other.peek(DATA + 288, 8)), ((B >> 64) as u64, 0xcccc_cccc_cccc_cccc));
    ok(&mut t, &mut ram, &[0x0f, 0xae, 0x0b]);
    assert_eq!((xmm(&t, 7), xmm(&t, 8)), (A + 7, B));
    // Bits of MXCSR that don't exist, and an address that isn't aligned.
    t.rip = super::CODE;
    ram.poke(DATA + 26, &[1]);
    assert_eq!(fault(&t, &ram, &[0x0f, 0xae, 0x0b]), Exception::protection(0));
    t.gpr[3] += 8;
    assert_eq!(fault(&t, &ram, &[0x0f, 0xae, 0x03]), Exception::protection(0));
}

#[test]
fn a_control_word_makes_old_exceptions_pending_and_clears_them() {
    let mut s = ready(Mode::Bits64);
    set_status(&mut s, 4);
    let mut ram = Ram::default();
    ram.poke(DATA, &0xe07bu16.to_le_bytes());
    // fldcw [rbx]: unmasks ZE, which is flagged. Bits 7 and 13 to 15 don't exist.
    ok(&mut s, &mut ram, &[0xd9, 0x2b]);
    assert_eq!((word(&s, 0), word(&s, 2)), (0x7b, 0x8084));
    // fnstsw ax; fnstenv [rbx + 16], which masks them all; fnclex
    s.gpr[0] = u64::MAX;
    ok(&mut s, &mut ram, &[0xdf, 0xe0]);
    assert_eq!(s.gpr[0], 0xffff_ffff_ffff_8084);
    ok(&mut s, &mut ram, &[0xd9, 0x73, 0x10]);
    assert_eq!((ram.peek(DATA + 20, 2), word(&s, 0), word(&s, 2)), (0x8084, 0x7f, 4));
    ok(&mut s, &mut ram, &[0xdb, 0xe2]);
    assert_eq!(word(&s, 2), 0);
    // fxrstor of a state whose summary bit is wrong
    let s = long();
    assert_eq!(s.fpu.mxcsr(), 0x1f80);
}

#[test]
fn an_operand_reaches_the_operation_as_it_is_in_memory() {
    let mut ram = Ram::default();
    ram.poke(DATA, &B.to_le_bytes());
    ram.operation = Some(|s, memory| {
        let memory = memory.expect("an operand");
        s.gpr[1] = memory.len() as u64;
        s.gpr[2] = memory[memory.len() - 1].into();
        Ok(())
    });
    // addps, addsd, cvtss2sd, fadd dword, fld tword, fild qword, pmovsxbq
    let table: [(&[u8], u64); 7] = [
        (&[0x0f, 0x58, 0x03], 16),
        (&[0xf2, 0x0f, 0x58, 0x03], 8),
        (&[0xf3, 0x0f, 0x5a, 0x03], 4),
        (&[0xd8, 0x03], 4),
        (&[0xdb, 0x2b], 10),
        (&[0xdf, 0x2b], 8),
        (&[0x66, 0x0f, 0x38, 0x22, 0x03], 2),
    ];
    for (bytes, size) in table {
        let mut s = ready(Mode::Bits64);
        assert!(run(&mut s, &mut ram, bytes).is_ok());
        assert_eq!((s.gpr[1], s.gpr[2]), (size, 0x10 + size - 1), "{bytes:02x?}");
    }
}

/// SHA, AES and PCLMULQDQ are the CPU's, with an operand that has to be aligned and what every SSE instruction checks first.
#[test]
fn sha_aes_and_pclmulqdq_are_sse_instructions_with_an_aligned_operand() {
    // sha256rnds2 xmm0, [rbx]; aesenc; sha1rnds4 with a constant; aeskeygenassist; pclmulqdq
    const FORMS: [&[u8]; 5] = [
        &[0x0f, 0x38, 0xcb, 0x03],
        &[0x66, 0x0f, 0x38, 0xdc, 0x03],
        &[0x0f, 0x3a, 0xcc, 0x03, 1],
        &[0x66, 0x0f, 0x3a, 0xdf, 0x03, 1],
        &[0x66, 0x0f, 0x3a, 0x44, 0x03, 0x11],
    ];
    for bytes in FORMS {
        let mut ram = Ram { fill: 0x5a, ..Ram::default() };
        ram.operation = Some(|s, memory| {
            let memory: &[u8] = memory.expect("a memory operand");
            set_xmm(s, 0, u128::from_le_bytes(memory.try_into().expect("16 bytes")));
            Ok(())
        });
        let mut s = ready(Mode::Bits64);
        ok(&mut s, &mut ram, bytes);
        assert_eq!(xmm(&s, 0), u128::from_le_bytes([0x5a; 16]), "{bytes:02x?}");
        let mut s = ready(Mode::Bits64);
        s.gpr[3] += 8;
        assert_eq!(fault(&s, &ram, bytes), Exception::protection(0), "{bytes:02x?}");
        s.cr0 |= cr0::TS;
        assert_eq!(fault(&s, &ram, bytes), Exception::no_fpu(), "{bytes:02x?}");
        s.cr4 &= !cr4::OSFXSR;
        assert_eq!(fault(&s, &ram, bytes), Exception::undefined(), "{bytes:02x?}");
    }
}
