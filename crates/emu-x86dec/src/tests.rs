use super::*;
use iced_x86::Register as R;

fn insn(mode: Mode, bytes: &[u8]) -> Insn {
    decode(&Model::ANDROID, mode, bytes, 0x1000).unwrap_or_else(|e| panic!("{bytes:02x?}: {e:?}"))
}

fn long(bytes: &[u8]) -> Insn {
    insn(Mode::Bits64, bytes)
}

fn fault(bytes: &[u8]) -> Fault {
    decode(&Model::ANDROID, Mode::Bits64, bytes, 0x1000).expect_err("a fault")
}

#[test]
fn operands_come_destination_first() {
    // mov rax, [rbx + rcx*8 + 0x10]
    let i = long(&[0x48, 0x8b, 0x44, 0xcb, 0x10]);
    assert_eq!((i.form(), i.op(), i.len(), i.pc(), i.next_pc()), (Form::Mov_r64_rm64, Op::Mov, 5, 0x1000, 0x1005));
    let m = i.mem().expect("memory");
    let all: Vec<_> = i.operands().collect();
    assert_eq!(all, [Operand::Reg(R::RAX), Operand::Mem(m)]);
    assert_eq!((m.seg, m.base, m.index, m.scale, m.disp, m.addr_size, m.size), (R::DS, Some(R::RBX), Some(R::RCX), 8, 0x10, 8, 8));
    assert_eq!(m.offset(|r| if r == R::RBX { 0x100 } else { 2 }), 0x120);
    assert_eq!(i.operand(2), None);
}

#[test]
fn addresses_wrap_at_the_address_size() {
    // mov al, [ecx - 1], with 67
    let m = long(&[0x67, 0x8a, 0x41, 0xff]).mem().expect("memory");
    assert_eq!((m.addr_size, m.offset(|_| 0)), (4, 0xffff_ffff));
    // The same bytes without a base: disp32 is sign-extended to 64 bits.
    let m = long(&[0x8a, 0x04, 0x25, 0, 0, 0, 0x80]).mem().expect("memory");
    assert_eq!((m.base, m.addr_size, m.offset(|_| 1)), (None, 8, 0xffff_ffff_8000_0000));
    let m = insn(Mode::Bits16, &[0x8a, 0x40, 0xff]).mem().expect("memory");
    assert_eq!((m.base, m.index, m.addr_size, m.offset(|_| 0)), (Some(R::BX), Some(R::SI), 2, 0xffff));
    let m = insn(Mode::Bits32, &[0xa1, 4, 0, 0, 0x80]).mem().expect("memory");
    assert_eq!((m.addr_size, m.offset(|_| 0)), (4, 0x8000_0004));
    // An index alone still has its own width.
    let m = long(&[0x67, 0x8b, 0x04, 0x8d, 0, 0, 0, 0]).mem().expect("memory");
    assert_eq!((m.base, m.index, m.addr_size, m.offset(|_| 0xffff_ffff_4000_0001)), (None, Some(R::ECX), 4, 4));
}

#[test]
fn a_rip_relative_address_is_resolved() {
    // lea rax, [rip + 0x10], 7 bytes at 0x1000
    let m = long(&[0x48, 0x8d, 0x05, 0x10, 0, 0, 0]).mem().expect("memory");
    assert_eq!((m.rip_relative, m.base, m.disp, m.size), (true, None, 0x1017, 0));
    assert_eq!(m.offset(|_| panic!("no register to read")), 0x1017);
}

#[test]
fn string_instructions_name_both_sides() {
    // rep movsq, with an FS override: only the source takes it
    let i = long(&[0x64, 0xf3, 0x48, 0xa5]);
    assert!(i.rep() && !i.repne() && !i.lock());
    let Some((Operand::Mem(to), Operand::Mem(from))) = i.operand(0).zip(i.operand(1)) else { panic!("{i:?}") };
    assert_eq!((to.seg, to.base, to.size), (R::ES, Some(R::RDI), 8));
    assert_eq!((from.seg, from.base, from.size), (R::FS, Some(R::RSI), 8));
    // rep ret: the prefix means nothing
    assert!(!long(&[0xf3, 0xc3]).rep());
}

#[test]
fn branches_say_where_they_go() {
    let i = long(&[0x74, 0xfe]);
    assert_eq!((i.operand(0), i.flow()), (Some(Operand::Near(0x1000)), Flow::ConditionalBranch));
    assert!(i.ends_block() && !long(&[0x90]).ends_block());
    let i = insn(Mode::Bits32, &[0xea, 4, 3, 2, 1, 8, 0]);
    assert_eq!(i.operand(0), Some(Operand::Far { selector: 8, offset: 0x0102_0304 }));
}

#[test]
fn immediates_are_extended_as_the_instruction_extends_them() {
    assert_eq!(long(&[0x48, 0x83, 0xc0, 0xff]).operand(1), Some(Operand::Imm(u64::MAX)));
    assert_eq!(long(&[0x83, 0xc0, 0xff]).operand(1), Some(Operand::Imm(0xffff_ffff)));
    assert_eq!(long(&[0x24, 0xff]).operand(1), Some(Operand::Imm(0xff)));
}

#[test]
fn flags_are_rflags_bits() {
    // adc eax, ebx: reads CF, writes OF SF ZF AF CF PF
    let f = long(&[0x11, 0xd8]).flags();
    assert_eq!((f.read, f.written, f.undefined), (1, 0x8d5, 0));
    // and: CF and OF cleared, AF undefined
    let f = long(&[0x21, 0xd8]).flags();
    assert_eq!((f.written, f.cleared, f.undefined), (0xc4, 0x801, 0x10));
    assert_eq!(long(&[0xf9]).flags(), Flags { set: 1, ..Flags::default() });
    assert_eq!(long(&[0x48, 0x89, 0xd8]).flags(), Flags::default());
}

/// Widths another decoder reads differently (tests/second/), as Intel's manual gives them.
#[test]
fn registers_have_the_width_the_manual_gives() {
    let first = |b: &[u8]| match long(b).operand(0) {
        Some(Operand::Reg(r)) => r,
        other => panic!("{b:02x?}: {other:?}"),
    };
    assert_eq!(first(&[0x63, 0xc1]), R::EAX, "movsxd without REX.W");
    assert_eq!(first(&[0x48, 0x63, 0xc1]), R::RAX, "movsxd");
    assert_eq!(first(&[0x0f, 0xba, 0xe0, 1]), R::EAX, "bt r32");
    assert_eq!(first(&[0x66, 0x48, 0x0f, 0xba, 0xe0, 1]), R::RAX, "REX.W wins over 66");
    assert_eq!(first(&[0xff, 0xf0]), R::RAX, "push is 64 bits wide");
    assert_eq!(first(&[0x66, 0x48, 0x50]), R::RAX, "push with 66 and REX.W");
    assert_eq!(first(&[0x66, 0xf2, 0x0f, 0x2d, 0xc1]), R::EAX, "cvtsd2si has no 16-bit form");
    assert_eq!(first(&[0x66, 0x0f, 0x3a, 0x16, 0xc0, 1]), R::EAX, "pextrd");
    assert_eq!(first(&[0xf3, 0x0f, 0x11, 0xc1]), R::XMM1, "movss between registers");
}

#[test]
fn privileged_instructions_are_marked() {
    assert!(long(&[0x0f, 0x22, 0xd8]).privileged(), "mov cr3, rax");
    assert!(long(&[0x0f, 0x30]).privileged(), "wrmsr");
    assert!(!long(&[0x0f, 0xa2]).privileged(), "cpuid");
    assert!(!long(&[0xec]).privileged() && !long(&[0xfa]).privileged(), "in and cli ask IOPL");
    assert!(!long(&[0x0f, 0x01, 0xcb]).privileged(), "stac is #UD outside ring 0");
    assert!(!long(&[0x0f, 0x05]).privileged(), "syscall");
}

#[test]
fn an_instruction_cut_short_asks_for_more() {
    let whole = [0x48, 0xb8, 1, 2, 3, 4, 5, 6, 7, 8];
    for n in 0..whole.len() {
        assert_eq!(fault(&whole[..n]), Fault::NeedMore, "{n} bytes");
    }
    assert_eq!(long(&whole).len(), 10);
}

#[test]
fn bytes_that_are_no_instruction_are_told_apart() {
    assert_eq!(fault(&[0x06]), Fault::Undefined, "push es, gone in 64-bit mode");
    assert_eq!(fault(&[0xf0, 0x89, 0xc8]), Fault::Undefined, "lock on a register");
    assert_eq!(long(&[0x0f, 0x0b]).flow(), Flow::Exception, "ud2 is an instruction, and raises #UD when it runs");
    // 15 bytes is the limit, whatever comes after
    let mut b = [0x66; 20];
    b[14] = 0x90;
    assert_eq!(long(&b).len(), 15);
    b[14] = 0x66;
    b[15] = 0x90;
    assert_eq!(fault(&b), Fault::TooLong);
}

/// However far past 15 bytes it goes, and however short the page: #GP, or the next page first.
#[test]
fn an_instruction_over_15_bytes_is_too_long_at_any_length() {
    let mov = [0x48, 0xc7, 0xc0, 1, 2, 3, 4];
    for prefixes in 9..=14 {
        let mut b = vec![0x2e; prefixes];
        b.extend(mov);
        assert_eq!(fault(&b), Fault::TooLong, "{} bytes", b.len());
        for end in 1..MAX_LEN {
            assert_eq!(fault(&b[..end]), Fault::NeedMore, "{end} of {} bytes", b.len());
        }
    }
    // In 16-bit code 66 makes the immediate longer, so it can't be left out.
    let mut b = vec![0x66];
    b.extend([0x2e; 9]);
    b.extend([0x81, 0xc0, 1, 2, 3, 4]);
    assert_eq!(decode(&Model::ANDROID, Mode::Bits16, &b, 0), Err(Fault::TooLong));
    // 15 bytes of an undefined opcode are still #UD.
    let mut b = [0x2e; 15];
    b[14] = 0x06;
    assert_eq!(fault(&b), Fault::Undefined);
}

#[test]
fn a_nop_or_a_prefetch_accesses_nothing() {
    for b in [&[0x0f, 0x1f, 0x44, 0, 0][..], &[0x0f, 0x18, 0x07], &[0x0f, 0x18, 0x0f], &[0x0f, 0x0d, 0x0f], &[0x0f, 0x1c, 0x07]] {
        assert_eq!(long(b).mem().map(|m| m.size), Some(0), "{b:02x?}");
    }
    assert_eq!(long(&[0x0f, 0xae, 0x3f]).op(), Op::Clflush);
}

#[test]
fn xlat_indexes_with_al() {
    let m = long(&[0xd7]).mem().expect("memory");
    assert_eq!(m.offset(|r| if r == R::RBX { 0x100 } else { 0x1234 }), 0x134);
}

#[test]
fn a_count_of_0_and_an_x87_compare_may_keep_the_flags() {
    for (b, keeps) in [
        (&[0xd3, 0xe0][..], true),
        (&[0x0f, 0xa5, 0xd8], true),
        (&[0xf3, 0xa6], true),
        (&[0xdb, 0xf1], true),
        (&[0xdf, 0xe9], true),
        (&[0xc1, 0xe0, 3], false),
        (&[0x66, 0x0f, 0x2f, 0xc1], false),
        (&[0xa6], false),
        (&[0xf3, 0xa4], false),
        (&[0x01, 0xc8], false),
    ] {
        assert_eq!(long(b).may_keep_flags(), keeps, "{b:02x?}");
    }
}

#[test]
fn what_the_model_lacks_is_undefined_or_the_older_instruction() {
    assert!(matches!(fault(&[0xc5, 0xfd, 0x6f, 0x07]), Fault::NotOffered(_, Feature::AVX)), "vmovdqa ymm0, [rdi]");
    assert!(matches!(fault(&[0x0f, 0xae, 0x27]), Fault::NotOffered(_, Feature::XSAVE)), "xsave [rdi]");
    assert!(matches!(fault(&[0x66, 0x0f, 0xae, 0x3f]), Fault::NotOffered(_, Feature::CLFLUSHOPT)));
    // tzcnt and lzcnt are bsf and bsr to a CPU without BMI1 and LZCNT
    assert_eq!(long(&[0xf3, 0x0f, 0xbc, 0xc1]).op(), Op::Bsf);
    assert_eq!(long(&[0xf3, 0x0f, 0xbd, 0xc1]).op(), Op::Bsr);
    let newer = Model::ANDROID.with(&[Feature::BMI1, Feature::LZCNT, Feature::CET_IBT]);
    let at = |b: &[u8]| decode(&newer, Mode::Bits64, b, 0).expect("offered").op();
    assert_eq!((at(&[0xf3, 0x0f, 0xbc, 0xc1]), at(&[0xf3, 0x0f, 0xbd, 0xc1])), (Op::Tzcnt, Op::Lzcnt));
    // endbr64 and prefetchw sit in the NOP space
    assert_eq!(at(&[0xf3, 0x0f, 0x1e, 0xfa]), Op::Endbr64);
    for nop in [&[0xf3, 0x0f, 0x1e, 0xfa][..], &[0x0f, 0x0d, 0x0f], &[0x0f, 0x1c, 0x07]] {
        let i = long(nop);
        assert_eq!((i.op(), i.len()), (Op::Reservednop, nop.len()));
    }
    assert_eq!(long(&[0x0f, 0x1f, 0x44, 0, 0]).op(), Op::Nop);
}

#[test]
fn the_android_model_is_the_abi_and_the_kernels_extras_and_no_avx() {
    let m = Model::ANDROID;
    for f in [Feature::SSE4_2, Feature::POPCNT, Feature::SSSE3, Feature::CMPXCHG16B] {
        assert!(m.has(f), "{f:?}");
    }
    for f in [Feature::AVX, Feature::AVX2, Feature::FMA, Feature::BMI1, Feature::XSAVE] {
        assert!(!m.has(f), "{f:?}");
    }
    for (bytes, op) in [
        (&[0x66, 0x0f, 0x38, 0x82, 0x07][..], Op::Invpcid),
        (&[0xf3, 0x48, 0x0f, 0xae, 0xc0], Op::Rdfsbase),
        (&[0xf3, 0x48, 0x0f, 0xae, 0xd8], Op::Wrgsbase),
        (&[0x0f, 0x01, 0xca], Op::Clac),
        (&[0x0f, 0x01, 0xcb], Op::Stac),
        (&[0x0f, 0x01, 0xf9], Op::Rdtscp),
    ] {
        assert_eq!(long(bytes).op(), op);
    }
    assert!(Model::EVERY.has(Feature::AVX) && !Model::none().has(Feature::INTEL8086));
}

/// SDM volume 2B, RDRAND and RDSEED: 0F C7 /6 and /7 with a register, of 16, 32 and 64 bits. "NFx" there: with F2 or F3 it is
/// another instruction or none. LOCK is #UD.
#[test]
fn random_numbers_are_decoded_where_the_model_has_them() {
    for (modrm, feature, op) in [(0xf0, Feature::RDRAND, Op::Rdrand), (0xf8, Feature::RDSEED, Op::Rdseed)] {
        let alone = Model::ANDROID.with(&[feature]);
        let other = if feature == Feature::RDRAND { Feature::RDSEED } else { Feature::RDRAND };
        assert!(alone.has(feature) && !alone.has(other) && !Model::ANDROID_SHA_AES.has(feature) && Model::ANDROID_ALL.has(feature));
        // With 66, 67 and segment prefixes, REX.W over 66, and REX.B's registers.
        for (before, reg) in [
            (&[][..], Reg::EBX),
            (&[0x66], Reg::BX),
            (&[0x48], Reg::RBX),
            (&[0x66, 0x48], Reg::RBX),
            (&[0x41], Reg::R11D),
            (&[0x66, 0x41], Reg::R11W),
            (&[0x49], Reg::R11),
            (&[0x67], Reg::EBX),
            (&[0x64], Reg::EBX),
        ] {
            let bytes = [before, &[0x0f, 0xc7, modrm | 3]].concat();
            let i = decode(&alone, Mode::Bits64, &bytes, 0).expect("offered");
            assert_eq!((i.op(), i.len(), i.operand(0), i.operand(1)), (op, bytes.len(), Some(Operand::Reg(reg)), None), "{bytes:02x?}");
            for without in [Model::ANDROID_SHA_AES, Model::ANDROID.with(&[other])] {
                let fault = decode(&without, Mode::Bits64, &bytes, 0).expect_err("not offered");
                assert!(matches!(fault, Fault::NotOffered(_, f) if f == feature), "{bytes:02x?}: {fault:?}");
            }
            let f = i.flags();
            assert_eq!((f.read, f.written, f.cleared, f.set, f.undefined), (0, 1, 1 << 2 | 1 << 4 | 1 << 6 | 1 << 7 | 1 << 11, 0, 0));
            assert!(!i.ends_block() && !i.privileged());
        }
        for (mode, word, long) in [(Mode::Bits16, &[][..], &[0x66][..]), (Mode::Bits32, &[0x66], &[])] {
            for (before, reg) in [(word, Reg::BX), (long, Reg::EBX)] {
                let bytes = [before, &[0x0f, 0xc7, modrm | 3]].concat();
                assert_eq!(decode(&alone, mode, &bytes, 0).expect("offered").operand(0), Some(Operand::Reg(reg)), "{mode:?} {bytes:02x?}");
            }
        }
        for before in [&[0xf0][..], &[0xf2], &[0xf3], &[0x66, 0xf0], &[0x66, 0xf2], &[0x66, 0xf3], &[0xf3, 0x48]] {
            let bytes = [before, &[0x0f, 0xc7, modrm | 3]].concat();
            let fault = decode(&Model::ANDROID_ALL, Mode::Bits64, &bytes, 0).expect_err("no such instruction");
            assert!(matches!(fault, Fault::Undefined | Fault::NotOffered(..)), "{bytes:02x?}: {fault:?}");
        }
        // With memory it is VMX's: vmptrld and vmptrst.
        assert!(decode(&Model::ANDROID_ALL, Mode::Bits64, &[0x0f, 0xc7, modrm & 0x3f | 3], 0).is_err());
    }
}

/// Random bytes, and random bytes behind an instruction's real beginning, never panic, never read
/// past 15 bytes, and give a length within what was offered.
#[test]
fn random_bytes_never_panic() {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let starts: [&[u8]; 8] = [&[], &[0x0f], &[0x66, 0x0f, 0x38], &[0x66, 0x0f, 0x3a], &[0x48, 0x0f], &[0xc5], &[0xc4], &[0x62]];
    for n in 0..400_000u32 {
        let mut bytes = [0u8; 24];
        for part in bytes.chunks_mut(8) {
            part.copy_from_slice(&random().to_le_bytes());
        }
        let start = starts[n as usize % starts.len()];
        bytes[..start.len()].copy_from_slice(start);
        let given = &bytes[..random() as usize % (bytes.len() + 1)];
        for mode in [Mode::Bits16, Mode::Bits32, Mode::Bits64] {
            for model in [Model::ANDROID, Model::EVERY, Model::none()] {
                let one = decode(&model, mode, given, random());
                let Ok(i) = one else {
                    if given.len() >= MAX_LEN {
                        assert_ne!(one, Err(Fault::NeedMore), "{given:02x?}");
                    }
                    continue;
                };
                assert!((1..=MAX_LEN.min(given.len())).contains(&i.len()), "{given:02x?}");
                let mut regs = 0u32;
                for o in i.operands() {
                    if let Operand::Mem(m) = o {
                        assert!(matches!(m.addr_size, 2 | 4 | 8), "{given:02x?} {m:?}");
                        m.offset(|_| {
                            regs += 1;
                            u64::MAX
                        });
                    }
                }
                assert!(regs <= 4);
                let _ = (i.flags(), i.flow(), i.ends_block(), i.privileged(), i.op(), i.rep(), i.lock(), i.next_pc());
                // What follows an instruction doesn't change it.
                assert_eq!(decode(&model, mode, &given[..i.len()], i.pc()), Ok(i));
            }
        }
    }
}

#[test]
fn the_bytes_and_the_opcode_are_the_instructions_own() {
    // addps xmm8, [r9], with FS and a REX prefix that the next one takes over from
    let bytes = [0x64, 0x48, 0x45, 0x0f, 0x58, 0x01, 0x90];
    let i = long(&bytes);
    assert_eq!((i.bytes(), i.opcode()), (&bytes[..6], (0x45, &bytes[3..6])));
    // paddb xmm0, xmm1; REX before 66 is no REX.
    let bytes = [0x4f, 0x66, 0x0f, 0xfc, 0xc1];
    assert_eq!(long(&bytes).opcode(), (0, &bytes[2..]));
    // inc eax, and wait
    assert_eq!(insn(Mode::Bits32, &[0x40]).opcode(), (0, &[0x40][..]));
    assert_eq!(long(&[0x9b]).opcode(), (0, &[0x9b][..]));
}

/// What [`Reader`] makes of `bytes`, against a call of [`decode`] for each instruction.
fn reads_as_decode(model: &Model, bytes: &[u8], pc: u64) {
    let all = |i: &Insn| (*i, format!("{i:?}"), i.pc(), i.len());
    let mut reader = Reader::new(model, bytes, pc);
    let mut at = 0;
    loop {
        let one = decode(model, Mode::Bits64, &bytes[at..], pc.wrapping_add(at as u64)).ok();
        assert_eq!(reader.next().as_ref().map(all), one.as_ref().map(all), "{:02x?}", &bytes[at..]);
        let Some(one) = one else { break };
        at += one.len();
    }
    assert_eq!(reader.next(), None, "it doesn't go on behind bytes that are none");
}

#[test]
fn what_an_instruction_uses() {
    const FLAGS: u64 = Uses::FLAGS;
    let r = Uses::gpr;
    let x = Uses::vector;
    let (rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi) = (r(0), r(1), r(2), r(3), r(4), r(5), r(6), r(7));
    // Bytes, then `reads`, `writes` and `replaces`.
    type Case = (&'static [u8], [u64; 3]);
    let cases: [Case; 27] = [
        // mov eax, [rbx]; mov al, [rbx]; mov ah, bl; mov [rbx + r9 * 4], ecx
        (&[0x8b, 0x03], [rbx, rax, rax]),
        (&[0x8a, 0x03], [rbx, rax, 0]),
        (&[0x88, 0xdc], [rbx, rax, 0]),
        (&[0x42, 0x89, 0x0c, 0x8b], [rbx | rcx | r(9), 0, 0]),
        // lea rax, [rip]; xor eax, eax, which needs no EAX; add rax, r15; inc edx, which leaves CF
        (&[0x48, 0x8d, 0x05, 0, 0, 0, 0], [0, rax, rax]),
        (&[0x31, 0xc0], [0, rax | FLAGS, rax | FLAGS]),
        (&[0x4c, 0x01, 0xf8], [rax | r(15), rax | FLAGS, rax | FLAGS]),
        (&[0xff, 0xc2], [rdx, rdx | FLAGS, rdx]),
        // shl edx, cl: a count of 0 keeps the flags; cmovz rax, rbx; adc eax, edx; jz
        (&[0xd3, 0xe2], [rdx | rcx, rdx | FLAGS, rdx]),
        (&[0x48, 0x0f, 0x44, 0xc3], [FLAGS | rbx, rax, 0]),
        (&[0x11, 0xd0], [rax | rdx | FLAGS, rax | FLAGS, rax | FLAGS]),
        (&[0x74, 0], [FLAGS, 0, 0]),
        // mul ebx; cmpxchg [rsi], edx
        (&[0xf7, 0xe3], [rax | rbx, rax | rdx | FLAGS, rax | rdx | FLAGS]),
        (&[0x0f, 0xb1, 0x16], [rax | rdx | rsi, rax | FLAGS, FLAGS]),
        // push rbx; pop rbx; pop rsp; leave; call; ret
        (&[0x53], [rbx | rsp, rsp, rsp]),
        (&[0x5b], [rsp, rbx | rsp, rbx | rsp]),
        (&[0x5c], [rsp, rsp, rsp]),
        (&[0xc9], [rbp, rbp | rsp, rbp | rsp]),
        (&[0xe8, 0, 0, 0, 0], [rsp, rsp, rsp]),
        (&[0xc3], [rsp, rsp, rsp]),
        // movsb; rep movsb; repe cmpsb
        (&[0xa4], [rsi | rdi, rsi | rdi, rsi | rdi]),
        (&[0xf3, 0xa4], [rcx | rsi | rdi, rcx | rsi | rdi, 0]),
        (&[0xf3, 0xa6], [rcx | rsi | rdi, rcx | rsi | rdi | FLAGS, 0]),
        // addps xmm3, xmm12; movd eax, xmm3
        (&[0x41, 0x0f, 0x58, 0xdc], [x(3) | x(12), x(3) | Uses::MXCSR, 0]),
        (&[0x66, 0x0f, 0x7e, 0xd8], [x(3), rax | Uses::MXCSR, rax]),
        // fadd st, st(1); ldmxcsr [rbx], of which iced says no more
        (&[0xd8, 0xc1], [Uses::X87, Uses::X87, 0]),
        (&[0x0f, 0xae, 0x13], [rbx, 0, 0]),
    ];
    for (bytes, [reads, writes, replaces]) in cases {
        assert_eq!(insn(Mode::Bits64, bytes).uses(), Uses { reads, writes, replaces }, "{bytes:02x?}");
    }
}

/// Every opcode, and every place that a page can end at.
#[test]
fn a_reader_gives_what_decode_gives() {
    let models = [Model::ANDROID, Model::ANDROID_SHA_AES, Model::none().with(&[Feature::INTEL386, Feature::X64])];
    let prefixes: [&[u8]; 8] = [&[], &[0x66], &[0xf3], &[0xf2, 0x48], &[0xf0], &[0x4f], &[0x65, 0x67], &[0x48, 0x66, 0x41]];
    let maps: [&[u8]; 4] = [&[], &[0x0f], &[0x0f, 0x38], &[0x0f, 0x3a]];
    let mut n = 0;
    for (prefix, map, op) in prefixes.iter().flat_map(|p| maps.iter().flat_map(move |m| (0..=255u8).map(move |op| (p, m, op)))) {
        for modrm in [0x05, 0x84, 0xfa] {
            // The next one is `endbr64`, which is a NOP to these models, and `add eax, imm32`.
            let bytes = [prefix, *map, &[op, modrm, 0x25, 1, 2, 3, 4, 5, 6, 7, 8], &[0xf3, 0x0f, 0x1e, 0xfa, 5, 1, 2, 3, 4]].concat();
            n += 1;
            reads_as_decode(&models[n % 3], &bytes, 0xffff_ffff_8000_0ff0);
            // `decode` takes long to say why there is none: each ends somewhere, and between them everywhere.
            reads_as_decode(&models[n % 3], &bytes[..1 + n % 12], 0x1000);
        }
    }
}

#[test]
fn a_reader_gives_what_decode_gives_for_random_bytes() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    for n in 0..20_000 {
        let mut bytes = [0u8; 64];
        for part in bytes.chunks_mut(8) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            part.copy_from_slice(&state.to_le_bytes());
        }
        // No shorter than one instruction and its next, most of them.
        reads_as_decode(&Model::ANDROID_SHA_AES, &bytes[..n % 65], state);
    }
}

#[test]
fn next_with_gives_the_same_lengths_and_the_instructions_that_have_the_byte() {
    // mov eax, 0x64; mov rax, fs:[0x10]; nop; 06 (no instruction in 64-bit mode); add rax, 0x64
    let bytes = [0xb8, 0x64, 0, 0, 0, 0x64, 0x48, 0x8b, 0x04, 0x25, 0x10, 0, 0, 0, 0x90, 0x06, 0x48, 0x83, 0xc0, 0x64];
    for model in [Model::ANDROID, Model::EVERY, Model::none()] {
        let plain = Reader::new(&model, &bytes, 0x40);
        let mut lean = Reader::new(&model, &bytes, 0x40);
        for insn in plain {
            let (len, with) = lean.next_with(0x64).expect("as many instructions");
            assert_eq!(len, insn.len());
            assert_eq!(with, insn.bytes().contains(&0x64).then_some(insn), "{:02x?}", insn.bytes());
        }
        assert_eq!(lean.next_with(0x64), None);
    }
}

#[test]
fn a_model_with_every_feature_misses_none_and_one_without_misses_the_first() {
    let all = Model::EVERY;
    let form = Form::VEX_Vpaddb_xmm_xmm_xmmm128;
    assert_eq!(all.missing(form), None);
    assert_eq!(Model::none().missing(form), form.cpuid_features().first().copied());
}
