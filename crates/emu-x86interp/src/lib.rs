//! The interpreter of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 7 and
//! 8): [`step`] runs one decoded instruction on a [`CpuState`], and [`deliver()`] takes an exception or an
//! interrupt through the IDT. Plain Rust on every host; what an instruction reaches outside the
//! registers goes through [`Env`].
//!
//! It shares the decoder with the code generator and nothing else: no description of what an
//! instruction does. `emu-x86diff` compares the two with a real CPU.
//!
//! [`turn()`] puts them together: it fetches, decodes and runs the instruction at RIP and delivers what comes of it.
//!
//! Not built: task switches, which long mode doesn't have. One ends in [`Step::Unsupported`] or
//! [`Stop::Unsupported`]: no instruction of the guest's may panic.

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
#[cfg(test)]
mod tests;
mod turn;
mod undefined;
mod vector;

pub use deliver::deliver;
pub use emu_x86walk::{By, tlb::Flush};
pub use turn::{takes_interrupt, takes_nmi, turn};
pub use undefined::{undefined_flags, undefined_flags_in, undefined_result};

use std::sync::atomic::{Ordering, fence};

use emu_x86cpu::{CpuState, Exception, rflags};
use emu_x86dec::{Insn, Op};

/// What an instruction reaches outside the registers. Addresses are linear. An error leaves memory as it was.
///
/// No other CPU may see part of an aligned access of 1, 2, 4 or 8 bytes (SDM 11.1.1). A longer one is many elements
/// of a string instruction: every aligned 8 bytes in it are copied whole, and at its ends the largest aligned pieces.
///
/// `by` says who makes the access, whatever `s`'s CPL is: a delivery to the kernel pushes as it while the
/// state is still the user's. `s`'s control registers and RFLAGS.AC decide the rest of what is allowed.
pub trait Env {
    /// How many bytes at `at` could be fetched, up to 15 and at least 1.
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception>;
    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception>;
    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception>;
    /// Reads `size` bytes, stores what `f` returns if anything, as one atomic step when `locked`. Faults as a write
    /// before `f` runs. `f` runs again if another CPU got in between. When `locked` it is a full barrier, also when
    /// `f` returns `None`: a `lock cmpxchg` that doesn't match orders memory like any other (SDM 11.2.2).
    ///
    /// **A locked one that crosses a 64-byte cache line must not become a locked instruction of the host.** That would be a
    /// split lock, which stops every CPU, and for which Linux slows the thread down or ends the process
    /// (split_lock_detect). Stop the other vCPUs instead (`emu_x86cache::Grace::exclusive`), then read and write as if
    /// it weren't locked. Generated code leaves all of these to the interpreter.
    fn update(
        &mut self,
        s: &CpuState,
        at: u64,
        by: By,
        size: usize,
        locked: bool,
        f: &mut dyn FnMut(u128) -> Option<u128>,
    ) -> Result<(), Exception>;
    /// Whether the page at `at` is plain memory that such an access may touch. A string instruction then
    /// reads or writes many elements at once in it, up to the page's end. Where the answer is no, which is always safe,
    /// it makes one access for each element: a device sees them as the guest made them, and a fault is that element's.
    fn plain(&mut self, _s: &CpuState, _at: u64, _write: bool) -> bool {
        false
    }
    fn port_read(&mut self, port: u16, into: &mut [u8]);
    fn port_write(&mut self, port: u16, from: &[u8]);
    /// The MSRs that aren't in `CpuState::msr`: the local APIC's and the TSC deadline.
    fn msr_read(&mut self, msr: u32) -> Result<u64, Exception>;
    fn msr_write(&mut self, msr: u32, value: u64) -> Result<(), Exception>;
    fn cr8(&mut self) -> u8;
    fn set_cr8(&mut self, value: u8);
    /// Drops `what` from the TLB. `s` has the new control registers.
    ///
    /// Every load of CR0, CR3 and CR4 calls it, [`Flush::Nothing`] included: a change of CR0.WP or CR4.SMAP comes as
    /// that, since no translation is stale and whoever checks an entry with the CR0 and CR4 of the moment has no more
    /// to do. A caller that has the answer built in does. After a change of WP it drops the write tags of an inline
    /// TLB, or the kernel goes on writing to read-only pages; after one of SMAP, or of anything else in
    /// `CpuState::code_mode`, it works the code mode out again.
    fn flush(&mut self, s: &CpuState, what: Flush);
    /// The counter that `Msrs::tsc_offset` is added to.
    fn tsc(&mut self) -> u64;
    /// The guest has written its counter, and `Msrs::tsc_offset` is now `offset`. An armed TSC deadline is a value of
    /// the guest's counter (SDM 11.5.4.1), so when it comes has changed.
    fn set_tsc_offset(&mut self, offset: u64);
    /// 64 bits from the host's own instruction, or `None` when that says there are none now. Never a value from anywhere else: the
    /// guest makes keys of it. Asked only where the guest is offered the instruction, which is where the host has it.
    fn random(&mut self, from: Random) -> Option<u64>;
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4];
    /// Runs one SSE, MMX or x87 instruction on `s.fpu`, `s.gpr` and the flags. `memory` is its operand, read
    /// before and written after by the caller. After an error `s` is as before it, but for the flags that MXCSR
    /// keeps of the exception. An x87 exception is no error: the status word has it for the next instruction.
    ///
    /// The x87's pointers to its last instruction and operand stay as they are: [`step`] sets them.
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception>;
}

/// The instruction a random number comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Random {
    Rdrand,
    Rdseed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Next,
    /// A string instruction with more to do; RIP hasn't moved.
    Repeat,
    Halt,
    /// Nothing ran, and RIP is on an instruction this CPU doesn't have: a task switch, or one that
    /// no group knows. The machine ends here and says so, as [`Stop::Unsupported`] does.
    Unsupported,
}

/// Why a CPU can't go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A fault while delivering a double fault: the CPU's own end, after which a PC resets.
    Shutdown,
    /// The guest asked for what this CPU doesn't have, and a real one would have gone on: see [`Step::Unsupported`]. RIP
    /// is on the instruction, or for a delivery on what the handler would have returned to.
    Unsupported,
}

/// What keeps a handler or a far transfer from its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    Fault(Exception),
    /// Nothing: it is a task switch.
    Unsupported,
}

impl From<Exception> for Refusal {
    fn from(e: Exception) -> Refusal {
        Refusal::Fault(e)
    }
}

/// What a group answers: `None` when the instruction isn't one of its.
type Ran = Option<Result<Step, Exception>>;

/// Ends an instruction that set RIP itself.
fn moved(ran: Result<(), impl Into<Refusal>>) -> Ran {
    Some(match ran.map_err(Into::into) {
        Ok(()) => Ok(Step::Next),
        Err(Refusal::Fault(e)) => Err(e),
        Err(Refusal::Unsupported) => Ok(Step::Unsupported),
    })
}

/// Runs `insn`, which is at RIP. After an error `s` is as before it. A repeated string instruction is one
/// exception: its registers are as after its last whole iteration, its flags as before it, and RIP still on it. With 32-bit
/// addresses in 64-bit code the upper half of RCX, and for `movs` and `stos` of RSI and RDI, is gone even if no iteration ended.
/// #XM is another: MXCSR has the flags of what went wrong. And an MMX store that faults has set the x87's TOP to 0,
/// a `maskmovq` its tags too.
/// Two more things stay from an instruction that failed: IRET has let NMIs in again (SDM 7.7.2), and a
/// guarded debug register has set DR6.BD. In memory, a descriptor may have its accessed bit, and SGDT and
/// SIDT may have stored the limit.
///
/// It keeps what every instruction does besides its own work: RF goes off (SDM 20.3.1.1), but for a
/// string instruction with more to do, where it goes on; and the hold on interrupts that an `sti` or a
/// load of SS put on this one instruction ends. `int n` and its kin enter their handler here.
///
/// Left to the caller, and done by [`turn()`]: delivering the error, with RIP where it is; the traps after
/// an instruction, a single step's and data breakpoints'; instruction breakpoints before it.
///
/// [`Step::Halt`] comes with `s.activity` set. Nothing runs until [`deliver()`] brings an interrupt. After
/// [`Step::Unsupported`] `s` is as before, but that IRET has let NMIs in.
///
/// Each group of instructions is a module with a `step` of its own, asked in turn, so that the pieces
/// that write them share no file.
pub fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<Step, Exception> {
    let (sti, mov_ss) = (s.blocked.after_sti, s.blocked.after_mov_ss);
    // Not a chain of `or_else`: each link of one copies the 32 bytes of an answer that is there already.
    let ran = if let Some(ran) = mov::step(s, env, insn) {
        ran
    } else if let Some(ran) = alu::step(s, env, insn) {
        ran
    } else if let Some(ran) = flow::step(s, env, insn) {
        ran
    } else if let Some(ran) = string::step(s, env, insn) {
        ran
    } else if let Some(ran) = atomic::step(s, env, insn) {
        ran
    } else if let Some(ran) = vector::step(s, env, insn) {
        ran
    } else {
        rare(s, env, insn)
    }?;
    if sti || mov_ss || ran != Step::Next || s.rflags & rflags::RF != 0 {
        settle(s, insn, ran, sti, mov_ss);
    }
    Ok(ran)
}

/// The groups that a program hardly uses.
///
/// Every serializing instruction is in one of them: moves to control registers, `invlpg`, `invpcid`, `wrmsr`, `cpuid`, `iret`, the
/// loads of descriptor tables, `wbinvd` (SDM 9.3). Other CPUs see the stores before one before any later load is made. A kernel
/// that loads CR3 and then reads what others change counts on that. The others here don't mind the fence.
#[cold]
#[inline(never)]
fn rare<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<Step, Exception> {
    let ran = system::step(s, env, insn)
        .or_else(|| msr::step(s, env, insn))
        .or_else(|| segment::step(s, env, insn))
        .unwrap_or(Ok(Step::Unsupported));
    fence(Ordering::SeqCst);
    ran
}

/// What an instruction leaves of the hold that was on it, and of RF.
#[cold]
#[inline(never)]
fn settle(s: &mut CpuState, insn: &Insn, ran: Step, sti: bool, mov_ss: bool) {
    if ran == Step::Unsupported {
        return;
    }
    // One iteration ends the hold too.
    s.blocked.after_sti &= !sti;
    s.blocked.after_mov_ss &= !mov_ss;
    if ran == Step::Repeat {
        // What interrupts it here returns to the middle: its breakpoint has had its turn.
        s.rflags |= rflags::RF;
    } else if !matches!(insn.op(), Op::Iret | Op::Iretd | Op::Iretq) {
        // IRET loads RF for the instruction it returns to.
        s.rflags &= !rflags::RF;
    }
}
