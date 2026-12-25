//! How long an interpreted instruction takes. Run with `--release -- --ignored --nocapture speed`.

use std::time::Instant;

use emu_x86cpu::{CpuState, Exception, Segment, cr0, cr4, efer, seg};
use emu_x86dec::{Insn, Mode, Model, decode};
use simee_emu_x86interp::{By, Env, Flush, Step, step};

/// 64 KiB of memory, checked and nothing else: what is left is the interpreter's own time.
struct Flat(Vec<u8>);

impl Flat {
    fn at(&mut self, at: u64, len: usize) -> Result<&mut [u8], Exception> {
        self.0.get_mut(at as usize..at as usize + len).ok_or(Exception::page_fault(0, at))
    }
}

impl Env for Flat {
    fn fetch(&mut self, _: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception> {
        into.copy_from_slice(self.at(at, 15)?);
        Ok(15)
    }
    fn read(&mut self, _: &CpuState, at: u64, _: By, into: &mut [u8]) -> Result<(), Exception> {
        into.copy_from_slice(self.at(at, into.len())?);
        Ok(())
    }
    fn write(&mut self, _: &CpuState, at: u64, _: By, from: &[u8]) -> Result<(), Exception> {
        self.at(at, from.len())?.copy_from_slice(from);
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
        let place = self.at(at, size)?;
        let mut bytes = [0; 16];
        bytes[..size].copy_from_slice(place);
        if let Some(new) = f(u128::from_le_bytes(bytes)) {
            place.copy_from_slice(&new.to_le_bytes()[..size]);
        }
        Ok(())
    }
    fn plain(&mut self, _: &CpuState, _: u64, _: bool) -> bool {
        true
    }
    fn port_read(&mut self, _: u16, _: &mut [u8]) {}
    fn port_write(&mut self, _: u16, _: &[u8]) {}
    fn msr_read(&mut self, _: u32) -> Result<u64, Exception> {
        Ok(0)
    }
    fn msr_write(&mut self, _: u32, _: u64) -> Result<(), Exception> {
        Ok(())
    }
    fn cr8(&mut self) -> u8 {
        0
    }
    fn set_cr8(&mut self, _: u8) {}
    fn flush(&mut self, _: &CpuState, _: Flush) {}
    fn tsc(&mut self) -> u64 {
        0
    }
    fn cpuid(&mut self, _: u32, _: u32) -> [u32; 4] {
        [0; 4]
    }
    fn vector(&mut self, _: &mut CpuState, _: &Insn, _: Option<&mut [u8]>) -> Result<(), Exception> {
        Ok(())
    }
}

/// ```asm
/// 1: mov rax, [rbx + rcx*8]
///   add rax, rdx
///   xor edx, eax
///   shr rdx, 3
///   mov [rbx + rcx*8], rax
///   lea rsi, [rsi + rcx*2 + 7]
///   cmp rsi, rax
///   cmovb rsi, rax
///   push rsi
///   pop rdi
///   dec ecx
///   jne 1b
/// ```
const MIX: [u8; 35] = [
    0x48, 0x8b, 0x04, 0xcb, 0x48, 0x01, 0xd0, 0x31, 0xc2, 0x48, 0xc1, 0xea, 0x03, 0x48, 0x89, 0x04, 0xcb, 0x48, 0x8d, 0x74, 0x4e, 0x07,
    0x48, 0x39, 0xc6, 0x48, 0x0f, 0x42, 0xf0, 0x56, 0x5f, 0xff, 0xc9, 0x75, 0xdd,
];
const CODE: u64 = 0x1000;

fn state() -> CpuState {
    let mut s = CpuState::reset(true);
    let flat = Segment { selector: 0x10, attrs: 0xc093, limit: u32::MAX, base: 0 };
    s.cr0 |= cr0::PE | cr0::PG;
    s.cr4 |= cr4::PAE;
    s.msr.efer |= efer::LME | efer::LMA;
    s.seg = [flat; 6];
    s.seg[seg::CS].attrs = 0xa09b;
    s.gpr = [0; 16];
    s.gpr[4] = 0x8000;
    s.gpr[3] = 0x4000;
    s.rip = CODE;
    s
}

fn read(s: &CpuState, env: &mut Flat) -> Insn {
    let mut bytes = [0; 15];
    let len = env.fetch(s, s.rip, &mut bytes).expect("code");
    decode(&Model::ANDROID, Mode::Bits64, &bytes[..len], s.rip).expect("an instruction")
}

#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_an_instruction() {
    const ROUNDS: u64 = 20_000;
    const TURNS: u64 = 100;
    let mut env = Flat(vec![1; 0x1_0000]);
    env.0[CODE as usize..][..MIX.len()].copy_from_slice(&MIX);
    // Each instruction decoded once, as a runner that keeps them would, and then every time.
    let mut known: Vec<Option<Insn>> = vec![None; MIX.len()];
    for keep in [true, false] {
        let mut s = state();
        let mut count = 0u64;
        let begin = Instant::now();
        for _ in 0..ROUNDS {
            s.rip = CODE;
            s.gpr[1] = TURNS;
            while s.rip != CODE + MIX.len() as u64 {
                let insn =
                    if keep { *known[(s.rip - CODE) as usize].get_or_insert_with(|| read(&s, &mut env)) } else { read(&s, &mut env) };
                assert_eq!(step(&mut s, &mut env, &insn), Ok(Step::Next));
                count += 1;
            }
        }
        let each = begin.elapsed().as_secs_f64() * 1e9 / count as f64;
        assert_eq!(count, ROUNDS * TURNS * 12);
        println!("{each:.1} ns an instruction{} (last RDI {:x})", if keep { "" } else { ", decoding it every time" }, s.gpr[7]);
    }
}

#[test]
#[ignore = "a measurement: run it in release"]
fn speed_of_a_copy() {
    let mut env = Flat(vec![1; 0x1_0000]);
    let s = state();
    let insn = decode(&Model::ANDROID, Mode::Bits64, &[0xf3, 0xa4], CODE).expect("rep movsb");
    let begin = Instant::now();
    const ROUNDS: u32 = 100_000;
    for _ in 0..ROUNDS {
        let mut s = s.clone();
        (s.gpr[6], s.gpr[7], s.gpr[1]) = (0x4000, 0x6000, 4096);
        assert_eq!(step(&mut s, &mut env, &insn), Ok(Step::Next));
    }
    println!("{:.0} ns for rep movsb of a page", begin.elapsed().as_secs_f64() * 1e9 / f64::from(ROUNDS));
}
