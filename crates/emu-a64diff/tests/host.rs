//! Each instruction runs on the host's CPU and on the interpreter with the same random X0 to X3 and
//! NZCV, and both have to leave the same. The word the interpreter gets is read from the code the
//! host runs, so there is no encoding written by hand.
#![cfg(target_arch = "aarch64")]
#![allow(unsafe_code)]

use emu_a64interp::{CpuState, Env, Mmu, Step, step};

/// X0 to X3 and NZCV in its register position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Registers {
    x: [u64; 4],
    nzcv: u64,
}

/// Runs one instruction on the host and returns its word.
type Host = fn(&mut Registers) -> u32;

macro_rules! cases {
    ($($text:literal)*) => {{
        let all: &[(&str, Host)] = &[$({
            fn run(r: &mut Registers) -> u32 {
                let word: u64;
                // SAFETY: the instruction works on the registers named here and the flags, which the
                // operands declare or `asm!` assumes clobbered. The load reads the instruction itself,
                // from code that is mapped readable.
                unsafe {
                    core::arch::asm!(
                        ".arch_extension crc",
                        "msr nzcv, {flags}",
                        "2:",
                        $text,
                        "mrs {flags}, nzcv",
                        "adr {word}, 2b",
                        "ldr {word:w}, [{word}]",
                        flags = inout(reg) r.nzcv,
                        word = out(reg) word,
                        inout("x0") r.x[0],
                        inout("x1") r.x[1],
                        inout("x2") r.x[2],
                        inout("x3") r.x[3],
                        options(nostack),
                    );
                }
                word as u32
            }
            ($text, run as Host)
        }),*];
        all
    }};
}

/// The word at address 0 and nothing else.
struct One(u32);

impl Env for One {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        let word = self.0.to_le_bytes();
        let ok = address == 0 && into.len() == 4;
        if ok {
            into.copy_from_slice(&word);
        }
        ok
    }
    fn write(&mut self, _: u64, _: &[u8]) -> bool {
        false
    }
    fn compare_exchange(&mut self, _: u64, _: u8, _: u128, _: u128) -> Option<bool> {
        None
    }
    fn read_register(&mut self, _: u16) -> Option<u64> {
        None
    }
    fn write_register(&mut self, _: u16, _: u64) -> bool {
        false
    }
}

fn interpret(word: u32, registers: Registers) -> Registers {
    let mut cpu = CpuState::new(0);
    cpu.x[..4].copy_from_slice(&registers.x);
    cpu.pstate.nzcv = (registers.nzcv >> 28) as u8;
    let ran = step(&mut cpu, &mut Mmu::new(), &mut One(word));
    assert_eq!(ran, Step::Next, "{word:08x}");
    Registers { x: [cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3]], nzcv: u64::from(cpu.pstate.nzcv) << 28 }
}

/// SplitMix64, with the values at the edges often.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn value(&mut self) -> u64 {
        const EDGES: [u64; 8] = [0, 1, u64::MAX, 1 << 63, i64::MAX as u64, 0x8000_0000, 0xffff_ffff, 63];
        let pick = self.next();
        match pick % 4 {
            0 => EDGES[(pick >> 8) as usize % EDGES.len()],
            _ => self.next(),
        }
    }
}

#[test]
fn integer_instructions_match_the_host() {
    let cases = cases![
        "add x0, x1, x2" "add w0, w1, w2, lsr #7" "add x0, x1, w2, sxtb #3" "add w0, w1, #4095, lsl #12"
        "adds x0, x1, x2" "adds w0, w1, w2" "adds x0, x1, w2, uxth #2" "adds w0, w1, #1"
        "subs x0, x1, x2" "subs w0, w1, w2, asr #31" "subs x0, x1, #1" "sub x0, x1, x2, lsl #63"
        "adc x0, x1, x2" "adcs x0, x1, x2" "adcs w0, w1, w2" "sbc w0, w1, w2" "sbcs x0, x1, x2" "sbcs w0, w1, w2"
        "and x0, x1, #0xff00ff00ff00ff00" "orr w0, w1, #0x3ffc" "eor x0, x1, #0x5555555555555555"
        "ands w0, w1, w2, ror #5" "ands x0, x1, #0x8000000000000001" "bics x0, x1, x2" "orn w0, w1, w2, lsl #9"
        "eon x0, x1, x2, ror #63" "bic w0, w1, w2, lsr #1"
        "movn w0, #0x1234, lsl #16" "movz x0, #0xffff, lsl #48" "movk x0, #0xabcd, lsl #32" "movk w0, #1"
        "ubfm x0, x1, #7, #3" "ubfm w0, w1, #3, #7" "sbfm x0, x1, #60, #10" "sbfm w0, w1, #4, #11"
        "bfm x0, x1, #50, #20" "bfm w0, w1, #2, #30" "extr x0, x1, x2, #13" "extr w0, w1, w2, #31" "extr x0, x1, x2, #0"
        "csel x0, x1, x2, eq" "csinc w0, w1, w2, hi" "csinv x0, x1, x2, ge" "csneg w0, w1, w2, gt" "csel w0, w1, w2, al"
        "ccmp x1, x2, #11, ne" "ccmp w1, #31, #6, lo" "ccmn x1, x2, #3, vs" "ccmn w1, #5, #15, le"
        "udiv x0, x1, x2" "udiv w0, w1, w2" "sdiv x0, x1, x2" "sdiv w0, w1, w2"
        "lsl x0, x1, x2" "lsl w0, w1, w2" "lsr x0, x1, x2" "lsr w0, w1, w2" "asr x0, x1, x2" "asr w0, w1, w2"
        "ror x0, x1, x2" "ror w0, w1, w2"
        "rbit x0, x1" "rbit w0, w1" "rev16 x0, x1" "rev16 w0, w1" "rev w0, w1" "rev x0, x1" "rev32 x0, x1"
        "clz x0, x1" "clz w0, w1" "cls x0, x1" "cls w0, w1"
        "madd x0, x1, x2, x3" "madd w0, w1, w2, w3" "msub x0, x1, x2, x3" "smaddl x0, w1, w2, x3"
        "smsubl x0, w1, w2, x3" "umaddl x0, w1, w2, x3" "umsubl x0, w1, w2, x3" "smulh x0, x1, x2" "umulh x0, x1, x2"
        "crc32b w0, w1, w2" "crc32h w0, w1, w2" "crc32w w0, w1, w2" "crc32x w0, w1, x2"
        "crc32cb w0, w1, w2" "crc32ch w0, w1, w2" "crc32cw w0, w1, w2" "crc32cx w0, w1, x2"
    ];
    let mut random = Random(0x6230);
    for (text, host) in cases {
        for _ in 0..2000 {
            let before = Registers { x: core::array::from_fn(|_| random.value()), nzcv: (random.next() & 15) << 28 };
            let mut after = before;
            let word = host(&mut after);
            assert_eq!(interpret(word, before), after, "{text} from {before:x?}");
        }
    }
}
