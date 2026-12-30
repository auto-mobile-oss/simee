//! SSE, MMX and x87 instructions through the interpreter and [`Vector`], against the CPU this runs on.
//! `emu-x86diff` compares the same with a guest on that CPU, in every mode.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::arch::asm;
use std::collections::BTreeSet;
use std::hint::black_box;
use std::time::Instant;

use emu_x86cpu::{CpuState, Exception, Segment, cr0, cr4, efer, rflags, seg};
use emu_x86dec::{Insn, Mode, Model, Op, Operand, decode};
use emu_x86interp::{By, Env, Flush, step};
use simee_emu_x86run::{Vector, sha_aes};

/// Flat memory from address 0, and the CPU.
struct Guest {
    memory: Vec<u8>,
    vector: Vector,
}

impl Guest {
    fn new() -> Guest {
        Guest { memory: vec![0; 0x4000], vector: Vector::new(&offered()).expect("stub memory") }
    }

    fn run(&mut self, s: &mut CpuState, bytes: &[u8]) -> Result<(), Exception> {
        let insn = decode(&offered(), Mode::Bits64, bytes, s.rip).unwrap_or_else(|e| panic!("{bytes:02x?}: {e:?}"));
        step(s, self, &insn).map(|_| ())
    }

    fn ok(&mut self, s: &mut CpuState, bytes: &[u8]) {
        assert_eq!(self.run(s, bytes), Ok(()), "{bytes:02x?}");
    }
}

impl Env for Guest {
    fn fetch(&mut self, _: &CpuState, _: u64, _: &mut [u8; 15]) -> Result<usize, Exception> {
        unreachable!()
    }
    fn read(&mut self, _: &CpuState, at: u64, _: By, into: &mut [u8]) -> Result<(), Exception> {
        into.copy_from_slice(&self.memory[at as usize..][..into.len()]);
        Ok(())
    }
    fn write(&mut self, _: &CpuState, at: u64, _: By, from: &[u8]) -> Result<(), Exception> {
        self.memory[at as usize..][..from.len()].copy_from_slice(from);
        Ok(())
    }
    fn update(
        &mut self,
        _: &CpuState,
        at: u64,
        _: By,
        size: usize,
        _: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception> {
        let mut old = [0; 16];
        old[..size].copy_from_slice(&self.memory[at as usize..][..size]);
        if let Some(new) = f(u128::from_le_bytes(old)) {
            self.memory[at as usize..][..size].copy_from_slice(&new.to_le_bytes()[..size]);
        }
        Ok(())
    }
    fn port_read(&mut self, _: u16, _: &mut [u8]) {
        unreachable!()
    }
    fn port_write(&mut self, _: u16, _: &[u8]) {
        unreachable!()
    }
    fn msr_read(&mut self, _: u32) -> Result<u64, Exception> {
        unreachable!()
    }
    fn msr_write(&mut self, _: u32, _: u64) -> Result<(), Exception> {
        unreachable!()
    }
    fn cr8(&mut self) -> u8 {
        unreachable!()
    }
    fn set_cr8(&mut self, _: u8) {
        unreachable!()
    }
    fn flush(&mut self, _: &CpuState, _: Flush) {
        unreachable!()
    }
    fn tsc(&mut self) -> u64 {
        unreachable!()
    }
    fn set_tsc_offset(&mut self, _: u64) {
        unreachable!()
    }
    fn random(&mut self, _: emu_x86interp::Random) -> Option<u64> {
        unreachable!()
    }
    fn cpuid(&mut self, _: u32, _: u32) -> [u32; 4] {
        unreachable!()
    }
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        self.vector.run(s, insn, memory)
    }
}

const DATA: u64 = 0x2000;

/// 64-bit ring 0 with SSE on and every exception masked. RBX is DATA.
fn state() -> CpuState {
    let mut s = CpuState::reset(true);
    s.gpr = [0; 16];
    s.gpr[3] = DATA;
    s.rip = 0x1000;
    s.cr0 = cr0::PE | cr0::PG | cr0::NE | cr0::MP;
    s.cr4 = cr4::PAE | cr4::OSFXSR | cr4::OSXMMEXCPT;
    s.msr.efer = efer::LME | efer::LMA;
    s.seg = [Segment { selector: 0x10, attrs: 0xc093, limit: u32::MAX, base: 0 }; 6];
    s.seg[seg::CS] = Segment { selector: 8, attrs: 0xa09b, ..s.seg[0] };
    s.fpu.0[0..5].copy_from_slice(&[0x7f, 3, 0, 0, 0]);
    s
}

fn xmm(s: &CpuState, n: usize) -> u128 {
    u128::from_le_bytes(s.fpu.0[160 + 16 * n..176 + 16 * n].try_into().expect("16 bytes"))
}

fn set_xmm(s: &mut CpuState, n: usize, value: u128) {
    s.fpu.0[160 + 16 * n..176 + 16 * n].copy_from_slice(&value.to_le_bytes());
}

fn set_mxcsr(s: &mut CpuState, value: u32) {
    s.fpu.0[24..28].copy_from_slice(&value.to_le_bytes());
}

fn word(s: &CpuState, at: usize) -> u16 {
    u16::from_le_bytes([s.fpu.0[at], s.fpu.0[at + 1]])
}

fn st0(s: &CpuState) -> [u8; 10] {
    s.fpu.0[32..42].try_into().expect("10 bytes")
}

/// The thread's MXCSR and x87 control, status and tag words.
fn host() -> (u32, [u16; 3]) {
    let (mut mxcsr, mut env) = (0u32, [0u32; 7]);
    // SAFETY: stores to locals, and loads back what FNSTENV changes.
    unsafe { asm!("stmxcsr [{}]", "fnstenv [{e}]", "fldenv [{e}]", in(reg) &mut mxcsr, e = in(reg) &mut env) };
    (mxcsr & !0x3f, [env[0] as u16, env[1] as u16, env[2] as u16])
}

/// What a guest is offered on this CPU.
fn offered() -> Model {
    if sha_aes() { Model::ANDROID_SHA_AES } else { Model::ANDROID }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A single: often zero, infinite, denormal, a NaN of either kind, or close to another.
    fn single(&mut self) -> u32 {
        let r = self.next();
        let sign = (r >> 32) as u32 & 1 << 31;
        let any = r as u32;
        sign | match r >> 60 {
            0 => 0,
            1 => 0x7f80_0000,
            2 => any & 0x7f_ffff,
            3 => 0x7f80_0000 | any & 0x3f_ffff | 1,
            4 => 0x7fc0_0000 | any & 0x3f_ffff,
            5 => 0x0080_0000 | any & 0xff,
            6 => 0x7f7f_ff00 | any & 0xff,
            7..12 => 0x3f80_0000 + (any & 0x03ff_ffff),
            _ => any & 0x7fff_ffff,
        }
    }

    fn singles(&mut self) -> u128 {
        (0..4).fold(0, |all, _| all << 32 | u128::from(self.single()))
    }
}

/// Every instruction that isn't system's, a branch or a prefix, by its bytes: legacy SSE and MMX with each mandatory
/// prefix, and x87.
fn every_form(mut each: impl FnMut(&[u8], Insn)) {
    let mut one = |bytes: &[u8]| {
        let mut padded = [0; 15];
        padded[..bytes.len()].copy_from_slice(bytes);
        let Ok(insn) = decode(&offered(), Mode::Bits64, &padded, 0x1000) else { return };
        let vector = insn.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_xmm() || r.is_mm()));
        if vector || matches!(insn.opcode().1[0], 0xd8..=0xdf) {
            each(insn.bytes(), insn);
        }
    };
    // Registers 1 and 2, and 9 and 10 with REX.RB; and [rbx].
    for prefix in [&[][..], &[0x66], &[0xf2], &[0xf3]] {
        for rex in [&[][..], &[0x48], &[0x4d]] {
            for map in [&[0x0f][..], &[0x0f, 0x38], &[0x0f, 0x3a]] {
                for op in 0..=255 {
                    for modrm in [0xca, 0x0b] {
                        one(&[prefix, rex, map, &[op, modrm]].concat());
                    }
                }
            }
        }
    }
    // The shifts by an immediate, whose reg field is part of the opcode.
    for prefix in [&[][..], &[0x66]] {
        for op in 0x71..=0x73 {
            for reg in 0..8 {
                one(&[prefix, &[0x0f, op, 0xc1 | reg << 3, 5]].concat());
            }
        }
    }
    for op in 0xd8..=0xdf {
        for modrm in 0..=255 {
            if modrm >= 0xc0 || modrm & 7 == 3 {
                one(&[op, modrm]);
            }
        }
    }
}

/// Every form finds its stub, which `Vector` checks with the decoder, and leaves the thread as it was.
#[test]
fn every_form_runs() {
    let mut guest = Guest::new();
    let mut forms = BTreeSet::new();
    let before = host();
    let mut random = Random(7);
    every_form(|bytes, insn| {
        let mut s = state();
        (0..16).for_each(|n| set_xmm(&mut s, n, random.singles()));
        // The x87 has two registers in use.
        s.fpu.0[2..5].copy_from_slice(&[0, 6 << 3, 0xc0]);
        (0..2).for_each(|n| s.fpu.0[32 + 16 * n..42 + 16 * n].copy_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0x40]));
        let mut expect = s.clone();
        guest.memory[DATA as usize..][..16].copy_from_slice(&random.singles().to_le_bytes());
        // An environment that loads.
        guest.memory[DATA as usize..][..2].copy_from_slice(&[0x7f, 3]);
        assert_eq!(guest.run(&mut s, bytes), Ok(()), "{bytes:02x?} {:?}", insn.form());
        assert_eq!(host(), before, "{bytes:02x?} {:?}", insn.form());
        assert_eq!(s.rip, insn.next_pc());
        // Only the registers it names, but for the ones that aren't named.
        let named = |o: Operand, n: usize| matches!(o, Operand::Reg(r) if r.is_gpr() && r.number() == n);
        for n in 0..16 {
            let implicit =
                n == 0 && insn.op() == Op::Fnstsw || n == 1 && matches!(insn.op(), Op::Pcmpestri | Op::Pcmpestri64 | Op::Pcmpistri);
            if !implicit && !insn.operand(0).is_some_and(|o| named(o, n)) {
                assert_eq!(s.gpr[n], expect.gpr[n], "{bytes:02x?} register {n}");
            }
            let implicit = n == 0 && matches!(insn.op(), Op::Pcmpestrm | Op::Pcmpestrm64 | Op::Pcmpistrm);
            if !implicit && !matches!(insn.operand(0), Some(Operand::Reg(r)) if r.is_xmm() && r.number() == n) {
                assert_eq!(xmm(&s, n), xmm(&expect, n), "{bytes:02x?} xmm{n}");
            }
        }
        expect.rflags = s.rflags & rflags::ARITHMETIC | expect.rflags & !rflags::ARITHMETIC;
        assert_eq!(s.rflags, expect.rflags);
        forms.insert(format!("{:?}", insn.form()));
    });
    assert!(forms.len() > 400, "{} forms", forms.len());
    println!("{} forms", forms.len());
}

/// The CPU's own answers in four rounding modes, with and without FTZ and DAZ, from ordinary values, denormals, infinities
/// and NaNs of both kinds.
#[test]
fn singles_are_what_the_cpu_makes_of_them() {
    macro_rules! check {
        ($guest:ident, $random:ident, $($name:literal => $register:expr, $memory:expr;)*) => {$({
            for n in 0..4_000u32 {
                let (a, b) = ($random.singles(), $random.singles());
                let mxcsr = 0x1f80 | (n & 3) << 13 | (n >> 2 & 1) << 15 | (n >> 3 & 1) << 6;
                let (mut a_, b_, mut after, old) = (a.to_le_bytes(), b.to_le_bytes(), 0u32, 0x1f80u32);
                // SAFETY: loads and stores 16 and 4 bytes of locals, and leaves MXCSR as Rust has it.
                unsafe {
                    asm!("movups xmm0, [{a}]", "movups xmm1, [{b}]", "ldmxcsr [{m}]", concat!($name, " xmm0, xmm1"),
                         "stmxcsr [{after}]", "ldmxcsr [{old}]", "movups [{a}], xmm0",
                         a = in(reg) &mut a_, b = in(reg) &b_, m = in(reg) &mxcsr, after = in(reg) &mut after, old = in(reg) &old,
                         out("xmm0") _, out("xmm1") _);
                }
                $guest.memory[DATA as usize..][..16].copy_from_slice(&b_);
                for bytes in [&$register[..], &$memory[..]] {
                    let mut s = state();
                    set_xmm(&mut s, 0, a);
                    set_xmm(&mut s, 1, b);
                    set_mxcsr(&mut s, mxcsr);
                    $guest.ok(&mut s, bytes);
                    let got = (xmm(&s, 0), s.fpu.mxcsr());
                    assert_eq!(got, (u128::from_le_bytes(a_), after), "{} {a:x} {b:x} mxcsr {mxcsr:x} {bytes:02x?}", $name);
                }
            }
        })*};
    }
    let (mut guest, mut random) = (Guest::new(), Random(1));
    check!(guest, random,
        "addps" => [0x0f, 0x58, 0xc1], [0x0f, 0x58, 0x03];
        "mulps" => [0x0f, 0x59, 0xc1], [0x0f, 0x59, 0x03];
        "divss" => [0xf3, 0x0f, 0x5e, 0xc1], [0xf3, 0x0f, 0x5e, 0x03];
        "sqrtps" => [0x0f, 0x51, 0xc1], [0x0f, 0x51, 0x03];
        "minps" => [0x0f, 0x5d, 0xc1], [0x0f, 0x5d, 0x03];
        "subpd" => [0x66, 0x0f, 0x5c, 0xc1], [0x66, 0x0f, 0x5c, 0x03];
        "cvtps2dq" => [0x66, 0x0f, 0x5b, 0xc1], [0x66, 0x0f, 0x5b, 0x03];
        "cvtsd2ss" => [0xf2, 0x0f, 0x5a, 0xc1], [0xf2, 0x0f, 0x5a, 0x03];
        "roundps xmm0, xmm1, 4 #" => [0x66, 0x0f, 0x3a, 0x08, 0xc1, 4], [0x66, 0x0f, 0x3a, 0x08, 0x03, 4];
        "pmaddwd" => [0x66, 0x0f, 0xf5, 0xc1], [0x66, 0x0f, 0xf5, 0x03];
        "pshufb" => [0x66, 0x0f, 0x38, 0x00, 0xc1], [0x66, 0x0f, 0x38, 0x00, 0x03];
    );
}

/// SHA, AES and PCLMULQDQ are the CPU's own, with XMM0 as the operand that `sha256rnds2` doesn't name.
#[test]
fn sha_aes_and_pclmulqdq_are_what_the_cpu_makes_of_them() {
    if !sha_aes() {
        eprintln!("skipped: this CPU has no SHA, no AES or no PCLMULQDQ");
        return;
    }
    macro_rules! check {
        ($guest:ident, $random:ident, $($insn:literal => $bytes:expr;)*) => {$({
            for _ in 0..1000 {
                let mut values: [u128; 3] = std::array::from_fn(|_| u128::from($random.next()) << 64 | u128::from($random.next()));
                let before = values;
                // SAFETY: loads and stores a local.
                unsafe {
                    asm!("movups xmm0, [{v}]", "movups xmm1, [{v} + 16]", "movups xmm2, [{v} + 32]", $insn, "movups [{v} + 16], xmm1",
                         v = in(reg) &mut values, out("xmm0") _, out("xmm1") _, out("xmm2") _);
                }
                $guest.memory[DATA as usize..][..16].copy_from_slice(&before[2].to_le_bytes());
                // xmm1, xmm2 and xmm1, [rbx]
                for modrm in [0xca, 0x0b] {
                    let mut bytes = $bytes.to_vec();
                    let at = bytes.iter().rposition(|b| *b == 0xca).expect("a ModRM byte");
                    bytes[at] = modrm;
                    let mut s = state();
                    (0..3).for_each(|n| set_xmm(&mut s, n, before[n]));
                    $guest.ok(&mut s, &bytes);
                    assert_eq!([0, 1, 2].map(|n| xmm(&s, n)), [before[0], values[1], before[2]], "{} {before:x?} {bytes:02x?}", $insn);
                }
            }
        })*};
    }
    let (mut guest, mut random) = (Guest::new(), Random(3));
    check!(guest, random,
        "sha1nexte xmm1, xmm2" => [0x0f, 0x38, 0xc8, 0xca];
        "sha1msg1 xmm1, xmm2" => [0x0f, 0x38, 0xc9, 0xca];
        "sha1msg2 xmm1, xmm2" => [0x0f, 0x38, 0xca, 0xca];
        "sha256rnds2 xmm1, xmm2, xmm0" => [0x0f, 0x38, 0xcb, 0xca];
        "sha256msg1 xmm1, xmm2" => [0x0f, 0x38, 0xcc, 0xca];
        "sha256msg2 xmm1, xmm2" => [0x0f, 0x38, 0xcd, 0xca];
        "sha1rnds4 xmm1, xmm2, 0" => [0x0f, 0x3a, 0xcc, 0xca, 0];
        "sha1rnds4 xmm1, xmm2, 1" => [0x0f, 0x3a, 0xcc, 0xca, 1];
        "sha1rnds4 xmm1, xmm2, 2" => [0x0f, 0x3a, 0xcc, 0xca, 2];
        "sha1rnds4 xmm1, xmm2, 3" => [0x0f, 0x3a, 0xcc, 0xca, 3];
        "aesimc xmm1, xmm2" => [0x66, 0x0f, 0x38, 0xdb, 0xca];
        "aesenc xmm1, xmm2" => [0x66, 0x0f, 0x38, 0xdc, 0xca];
        "aesenclast xmm1, xmm2" => [0x66, 0x0f, 0x38, 0xdd, 0xca];
        "aesdec xmm1, xmm2" => [0x66, 0x0f, 0x38, 0xde, 0xca];
        "aesdeclast xmm1, xmm2" => [0x66, 0x0f, 0x38, 0xdf, 0xca];
        "aeskeygenassist xmm1, xmm2, 0x1b" => [0x66, 0x0f, 0x3a, 0xdf, 0xca, 0x1b];
        "pclmulqdq xmm1, xmm2, 0x00" => [0x66, 0x0f, 0x3a, 0x44, 0xca, 0x00];
        "pclmulqdq xmm1, xmm2, 0x01" => [0x66, 0x0f, 0x3a, 0x44, 0xca, 0x01];
        "pclmulqdq xmm1, xmm2, 0x10" => [0x66, 0x0f, 0x3a, 0x44, 0xca, 0x10];
        "pclmulqdq xmm1, xmm2, 0x11" => [0x66, 0x0f, 0x3a, 0x44, 0xca, 0x11];
        // The bits of the constant that mean nothing.
        "pclmulqdq xmm1, xmm2, 0xfe" => [0x66, 0x0f, 0x3a, 0x44, 0xca, 0xfe];
    );
}

/// The product of two polynomials over GF(2): SDM volume 2B, PCLMULQDQ. Bit 0 of the constant picks the first
/// operand's half and bit 4 the second's.
#[test]
fn pclmulqdq_is_a_carryless_product_of_the_halves_its_constant_picks() {
    if !sha_aes() {
        eprintln!("skipped: this CPU has no SHA, no AES or no PCLMULQDQ");
        return;
    }
    let (mut guest, mut random) = (Guest::new(), Random(4));
    let draw = |random: &mut Random| u128::from(random.next()) << 64 | u128::from(random.next());
    for n in 0..4000 {
        let (a, b, constant) = (draw(&mut random), draw(&mut random), n as u8);
        let half = |v: u128, high: bool| if high { (v >> 64) as u64 } else { v as u64 };
        let (x, y) = (half(a, constant & 1 != 0), half(b, constant & 0x10 != 0));
        let product = (0..64).filter(|i| y >> i & 1 != 0).fold(0, |all, i| all ^ u128::from(x) << i);
        guest.memory[DATA as usize..][..16].copy_from_slice(&b.to_le_bytes());
        // pclmulqdq xmm1, xmm2 and xmm1, [rbx]
        for modrm in [0xca, 0x0b] {
            let mut s = state();
            set_xmm(&mut s, 1, a);
            set_xmm(&mut s, 2, b);
            guest.ok(&mut s, &[0x66, 0x0f, 0x3a, 0x44, modrm, constant]);
            assert_eq!((xmm(&s, 1), xmm(&s, 2)), (product, b), "{a:x} {b:x} {constant:x}");
        }
    }
}

#[test]
fn general_registers_and_flags_come_and_go() {
    let mut guest = Guest::new();
    let mut s = state();
    // cvtsi2sd xmm9, r15; cvttsd2si r14, xmm9; cvttsd2si r13d, xmm9
    s.gpr[15] = (-1_000_000_007i64) as u64;
    s.gpr[13] = u64::MAX;
    guest.ok(&mut s, &[0xf2, 0x4d, 0x0f, 0x2a, 0xcf]);
    assert_eq!(xmm(&s, 9), u128::from((-1_000_000_007f64).to_bits()));
    guest.ok(&mut s, &[0xf2, 0x4d, 0x0f, 0x2c, 0xf1]);
    guest.ok(&mut s, &[0xf2, 0x45, 0x0f, 0x2c, 0xe9]);
    assert_eq!((s.gpr[14], s.gpr[13]), ((-1_000_000_007i64) as u64, u64::from((-1_000_000_007i32) as u32)));
    // pinsrw xmm2, esp, 3; pextrw ebp, xmm2, 3; pmovmskb edi, xmm9
    s.gpr[4] = 0x1234_abcd;
    guest.ok(&mut s, &[0x66, 0x0f, 0xc4, 0xd4, 3]);
    guest.ok(&mut s, &[0x66, 0x0f, 0xc5, 0xea, 3]);
    assert_eq!((xmm(&s, 2), s.gpr[5]), (0xabcd << 48, 0xabcd));
    set_xmm(&mut s, 9, 0x80ff_0000_0000_0000_0000_0000_0000_0080);
    guest.ok(&mut s, &[0x66, 0x41, 0x0f, 0xd7, 0xf9]);
    assert_eq!(s.gpr[7], 0xc001);
    // comisd xmm3, xmm4: less, then unordered. The other flags of RFLAGS stay.
    set_xmm(&mut s, 3, 1f64.to_bits().into());
    set_xmm(&mut s, 4, 2f64.to_bits().into());
    s.rflags = rflags::ONE | rflags::IF | rflags::OF | rflags::ZF;
    guest.ok(&mut s, &[0x66, 0x0f, 0x2f, 0xdc]);
    assert_eq!(s.rflags, rflags::ONE | rflags::IF | rflags::CF);
    set_xmm(&mut s, 4, f64::NAN.to_bits().into());
    guest.ok(&mut s, &[0x66, 0x0f, 0x2f, 0xdc]);
    assert_eq!(s.rflags, rflags::ONE | rflags::IF | rflags::CF | rflags::ZF | rflags::PF);
    // An instruction that has nothing to do with flags leaves them.
    guest.ok(&mut s, &[0x66, 0x0f, 0xfe, 0xdc]);
    assert_eq!(s.rflags, rflags::ONE | rflags::IF | rflags::CF | rflags::ZF | rflags::PF);
    // pcmpestri xmm3, xmm4, equal each: lengths in EAX and EDX, the index in ECX.
    set_xmm(&mut s, 3, u128::from_le_bytes(*b"simee runs a CPU"));
    set_xmm(&mut s, 4, u128::from_le_bytes(*b"simee runs a GPU"));
    (s.gpr[0], s.gpr[2], s.gpr[1]) = (16, 16, u64::MAX);
    guest.ok(&mut s, &[0x66, 0x0f, 0x3a, 0x61, 0xdc, 0x18]);
    assert_eq!((s.gpr[1], s.rflags & rflags::CF), (13, rflags::CF));
    // fcmovc st, st(1) reads CF.
    s.fpu.0[2..5].copy_from_slice(&[0, 6 << 3, 0xc0]);
    s.fpu.0[48..58].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0x80, 0xff, 0x3f]);
    guest.ok(&mut s, &[0xda, 0xc1]);
    assert_eq!(st0(&s), [1, 0, 0, 0, 0, 0, 0, 0x80, 0xff, 0x3f]);
}

#[test]
fn an_unmasked_sse_exception_is_the_guests() {
    let mut guest = Guest::new();
    let before = host();
    let mut s = state();
    set_xmm(&mut s, 0, 1f32.to_bits().into());
    set_mxcsr(&mut s, 0x1f80 & !(1 << 9));
    // divss xmm0, xmm1, which is 0
    let mut expect = s.clone();
    set_mxcsr(&mut expect, 0x1f80 & !(1 << 9) | 4);
    assert_eq!(guest.run(&mut s, &[0xf3, 0x0f, 0x5e, 0xc1]), Err(Exception::simd()));
    assert_eq!((&s, host()), (&expect, before));
    // Without the OS's consent it is #UD (SDM volume 3A, table 7-1's vector 19).
    s.cr4 &= !cr4::OSXMMEXCPT;
    assert_eq!(guest.run(&mut s, &[0xf3, 0x0f, 0x5e, 0xc1]), Err(Exception::undefined()));
    // Masked it goes on.
    set_mxcsr(&mut s, 0x1f80);
    guest.ok(&mut s, &[0xf3, 0x0f, 0x5e, 0xc1]);
    assert_eq!((xmm(&s, 0), s.fpu.mxcsr()), (f32::INFINITY.to_bits().into(), 0x1f84));
}

#[test]
fn the_x87_works_and_its_exceptions_wait() {
    let mut guest = Guest::new();
    let before = host();
    let mut s = state();
    // fldpi; fld1; faddp: pi + 1 in 80 bits, a tie that rounds to even.
    for bytes in [[0xd9, 0xeb], [0xd9, 0xe8], [0xde, 0xc1]] {
        guest.ok(&mut s, &bytes);
    }
    let pi_1 = [0x1a, 0x61, 0xb4, 0x10, 0x51, 0xed, 0x87, 0x84, 0x01, 0x40];
    assert_eq!(st0(&s), pi_1);
    assert_eq!((word(&s, 2) >> 11 & 7, s.fpu.0[4]), (7, 0x80));
    // The pointer is the guest's: the last instruction, whose opcode isn't kept without an exception.
    assert_eq!((word(&s, 6), u64::from_le_bytes(s.fpu.0[8..16].try_into().expect("8 bytes"))), (0, 0x1004));
    // fstp tword [rbx]; fld tword [rbx] again; fistp qword [rbx]
    let value = st0(&s);
    guest.ok(&mut s, &[0xdb, 0x3b]);
    assert_eq!((&guest.memory[DATA as usize..][..10], s.fpu.0[4]), (&value[..], 0));
    guest.ok(&mut s, &[0xdb, 0x2b]);
    guest.ok(&mut s, &[0xdf, 0x3b]);
    assert_eq!(guest.memory[DATA as usize], 4);
    // Unmasked: 1 / 0 leaves both operands, and the next instruction faults. Not here.
    s.fpu.0[0] &= !4;
    guest.ok(&mut s, &[0xd9, 0xe8]);
    guest.ok(&mut s, &[0xd9, 0xee]);
    guest.ok(&mut s, &[0xde, 0xf9]);
    assert_eq!((word(&s, 2) & 0x8084, s.fpu.0[4]), (0x8084, 0xc0));
    assert_eq!(guest.run(&mut s, &[0xd9, 0xe8]), Err(Exception::x87()));
    assert_eq!(host(), before);
    // An empty stack with invalid unmasked: nothing is stored.
    let mut s = state();
    s.fpu.0[0] &= !1;
    guest.memory[DATA as usize..][..8].fill(0xcc);
    guest.ok(&mut s, &[0xdd, 0x1b]);
    assert_eq!((&guest.memory[DATA as usize..][..8], word(&s, 2) & 0x80c1), (&[0xcc; 8][..], 0x80c1));
}

#[test]
fn mmx_works_on_the_x87s_registers() {
    let mut guest = Guest::new();
    let mut s = state();
    // Two values on the x87's stack; then movq mm1, [rbx]; paddb mm1, mm1; pmovmskb eax, mm1
    guest.ok(&mut s, &[0xd9, 0xe8]);
    guest.ok(&mut s, &[0xd9, 0xe8]);
    guest.memory[DATA as usize..][..8].copy_from_slice(&[1, 0x41, 0x80, 0xff, 5, 6, 7, 8]);
    guest.ok(&mut s, &[0x0f, 0x6f, 0x0b]);
    guest.ok(&mut s, &[0x0f, 0xfc, 0xc9]);
    guest.ok(&mut s, &[0x0f, 0xd7, 0xc1]);
    assert_eq!(s.fpu.0[48..58], [2, 0x82, 0, 0xfe, 10, 12, 14, 16, 0xff, 0xff]);
    assert_eq!((s.gpr[0], word(&s, 2) >> 11 & 7, s.fpu.0[4]), (0b1010, 0, 0xff));
    // cvtpi2ps xmm0, mm1
    guest.ok(&mut s, &[0x0f, 0x2a, 0xc1]);
    assert_eq!(xmm(&s, 0) as u32, (0xfe00_8202u32 as i32 as f32).to_bits());
}

/// More stubs than there is room for, twice over: they start again.
#[test]
fn the_stubs_start_over_when_they_are_full() {
    let mut guest = Guest::new();
    let mut s = state();
    // pshufd xmm0..7, xmm1, imm for every immediate, and pshuflw and pshufhw
    for _ in 0..2 {
        for prefix in [0x66, 0xf2, 0xf3] {
            for imm in 0..=255u8 {
                for to in 0..8u8 {
                    set_xmm(&mut s, 1, 0x0003_0002_0001_0000_0003_0002_0001_0000);
                    guest.ok(&mut s, &[prefix, 0x0f, 0x70, 0xc1 | to << 3, imm]);
                    if prefix == 0xf2 {
                        let word = |n: u32| u64::from(imm >> (2 * n) & 3) << (16 * n);
                        assert_eq!(xmm(&s, to.into()) as u64, (0..4).map(word).sum::<u64>(), "{imm:x}");
                    }
                }
            }
        }
    }
}

/// What the interpreter costs with a stub, and without one.
#[test]
#[ignore = "a measurement"]
fn speed_of_a_stub() {
    let mut guest = Guest::new();
    let start = Instant::now();
    // SAFETY: registers only.
    unsafe {
        asm!("2:", ".rept 100", "add rax, rdx", ".endr", "dec rcx", "jnz 2b", inout("rcx") 100_000u64 => _, inout("rax") 0u64 => _, in("rdx") 1u64);
    }
    let cycle = start.elapsed().as_nanos() as f64 / 1e7;
    for (name, bytes) in [
        ("movaps xmm0, xmm1", &[0x0f, 0x28, 0xc1][..]),
        ("movaps xmm0, [rbx]", &[0x0f, 0x28, 0x03]),
        ("addps xmm0, xmm1", &[0x0f, 0x58, 0xc1]),
        ("addps xmm0, [rbx]", &[0x0f, 0x58, 0x03]),
        ("fmul st, st(1)", &[0xd8, 0xc9]),
    ] {
        let mut s = state();
        s.fpu.0[4] = 0xff;
        let insn = decode(&offered(), Mode::Bits64, bytes, s.rip).expect("an instruction");
        let mut rounds: Vec<f64> = (0..15)
            .map(|_| {
                let start = Instant::now();
                for _ in 0..20_000 {
                    s.rip = insn.pc();
                    step(black_box(&mut s), &mut guest, &insn).expect("no fault");
                }
                start.elapsed().as_nanos() as f64 / 20_000.0 / cycle
            })
            .collect();
        rounds.sort_by(f64::total_cmp);
        println!("interpreted {name}: {:.0} cycles", rounds[rounds.len() / 2]);
    }
}
