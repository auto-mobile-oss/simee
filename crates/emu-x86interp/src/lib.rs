//! The interpreter of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 7 and
//! 8): [`step`] runs one decoded instruction on a [`CpuState`], and [`deliver`] takes an exception or an
//! interrupt through the IDT. Plain Rust on every host; what an instruction reaches outside the
//! registers goes through [`Env`].
//!
//! It shares the decoder with the code generator and nothing else: no description of what an
//! instruction does. `emu-x86diff` compares the two with a real CPU.
//!
//! Not built yet: these are the signatures the pieces of the design's section 9 fill in, so that they
//! can be written at once. No group has an instruction, so [`step`] panics on every one, and [`deliver`] on every
//! event.

#[allow(dead_code)] // The groups that use it come next.
mod access;
mod alu;
mod atomic;
mod deliver;
mod flow;
mod mov;
mod msr;
mod segment;
mod string;
mod system;
mod vector;

pub use deliver::deliver;
pub use emu_x86walk::{By, tlb::Flush};

use emu_x86cpu::{CpuState, Exception};
use emu_x86dec::Insn;

/// What an instruction reaches outside the registers. Addresses are linear. An error leaves memory as it was.
///
/// `s` is the state the access is made in: its CPL, control registers and RFLAGS.AC decide what is
/// allowed, with `by`.
pub trait Env {
    /// How many bytes at `at` could be fetched, up to 15 and at least 1.
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception>;
    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception>;
    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception>;
    /// Reads `size` bytes, stores what `f` returns if anything, as one atomic step when `locked`. Faults as a write
    /// before `f` runs. `f` runs again if another CPU got in between.
    fn update(
        &mut self,
        s: &CpuState,
        at: u64,
        size: usize,
        locked: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception>;
    fn port_read(&mut self, port: u16, into: &mut [u8]);
    fn port_write(&mut self, port: u16, from: &[u8]);
    /// The MSRs that aren't in `CpuState::msr`: the local APIC's and the TSC deadline.
    fn msr_read(&mut self, msr: u32) -> Result<u64, Exception>;
    fn msr_write(&mut self, msr: u32, value: u64) -> Result<(), Exception>;
    fn cr8(&mut self) -> u8;
    fn set_cr8(&mut self, value: u8);
    fn flush(&mut self, s: &CpuState, what: Flush);
    fn tsc(&mut self) -> u64;
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4];
    /// Runs one SSE, MMX or x87 instruction on `s.fpu` and `s.gpr`. `memory` is its operand, read
    /// before and written after by the caller.
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Next,
    /// A string instruction with more to do; RIP hasn't moved.
    Repeat,
    Halt,
}

/// A fault while delivering a double fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shutdown;

/// What a group answers: `None` when the instruction isn't one of its.
type Ran = Option<Result<Step, Exception>>;

/// Runs `insn`, which is at RIP. After an error `s` is as before it.
///
/// Each group of instructions is a module with a `step` of its own, asked in turn, so that the pieces
/// that write them share no file.
pub fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<Step, Exception> {
    mov::step(s, env, insn)
        .or_else(|| alu::step(s, env, insn))
        .or_else(|| flow::step(s, env, insn))
        .or_else(|| string::step(s, env, insn))
        .or_else(|| atomic::step(s, env, insn))
        .or_else(|| vector::step(s, env, insn))
        .or_else(|| system::step(s, env, insn))
        .or_else(|| msr::step(s, env, insn))
        .or_else(|| segment::step(s, env, insn))
        .unwrap_or_else(|| unimplemented!("no interpreter for {:?}", insn.form()))
}
