//! The interpreter of simee's own arm64 CPU (#6227, docs/design/arm64-translator.md) for EL0 and
//! EL1: [`step`] runs the instruction at the PC on a [`CpuState`] and takes the exception that comes
//! of it. Memory and what is outside the CPU (the GIC's and the timers' registers, other vCPUs, the
//! firmware) are behind [`Env`]; translation is this crate's, over `emu-a64walk`, with a software
//! TLB ([`Mmu`]).
//!
//! The caller owns the loop: it asks its interrupt controller and offers an interrupt with
//! [`CpuState::interrupt`] between steps, and answers what [`Step`] hands out, PSCI among it.
//!
//! Written from the Arm Architecture Reference Manual for A-profile (DDI 0487). Where it leaves a
//! choice (CONSTRAINED UNPREDICTABLE), the simplest is taken. The guest controls every input, so
//! nothing here may panic.
#![no_std]

#[cfg(test)]
extern crate std;

mod atomic;
mod crypto;
mod float;
mod fp;
mod integer;
mod memory;
mod mmu;
mod probe;
mod system;
mod vector;
mod vector_float;
mod vector_memory;

use emu_a64dec::{Args, Feature, Insn, Op, Reg};

pub use emu_a64cpu::{CpuState, Exception, Vector};
pub use emu_a64walk::tlb::Tlbi;
pub use mmu::Mmu;
pub use probe::{class_of, peek};

/// What the CPU reaches outside its registers. Addresses are physical.
///
/// No other vCPU may see part of an access of 1, 2, 4 or 8 bytes that is aligned to its size. The
/// interpreter orders accesses with fences of the host; these need only be the accesses.
pub trait Env {
    /// `false`: nothing answers there, a synchronous external abort.
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool;
    fn write(&mut self, address: u64, from: &[u8]) -> bool;
    /// Writes `new` if the `size` bytes (1, 2, 4, 8 or 16) at `address`, aligned to their size,
    /// hold `current`, as one atomic step, and says whether it did. `None`: nothing answers there,
    /// or what does isn't memory. An atomic retries while this says `false`, so `read` and this
    /// have to see the same bytes.
    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool>;
    /// `MRS` at EL1, or a timer register EL0 may read, of a register the CPU doesn't hold: the
    /// GIC's `ICC_*` and the generic timer's `CNT*`, by their number (`emu_a64cpu::reg`). `None`:
    /// there is no such register, and the instruction is undefined.
    fn read_register(&mut self, number: u16) -> Option<u64>;
    /// `MSR` of such a register. `false`: undefined.
    fn write_register(&mut self, number: u16, value: u64) -> bool;
    /// A `TLBI` this vCPU ran; it has already flushed its own [`Mmu`]. With `broadcast` it was an
    /// Inner Shareable form, which every other vCPU must make too before this one's next `DSB`
    /// completes. For a caller with translations of its own, too.
    fn tlbi(&mut self, _what: Tlbi, _broadcast: bool) {}
    /// A `DSB`. A caller with other vCPUs makes what this one broadcast to them happen before
    /// this vCPU's next instruction: it may do so here or when [`step`] returns.
    fn dsb(&mut self) {}
    /// `IC`: code at this physical address, or all of it, may have changed. For a translator.
    fn invalidate_code(&mut self, _address: Option<u64>) {}
}

/// What one [`step`] came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The instruction ran; the PC is at the next one.
    Next,
    /// An exception was taken: the PC is at its vector.
    Exception(Exception),
    /// `WFI`: the caller may wait for an interrupt. The PC is past it.
    WaitForInterrupt,
    /// `WFE`: the caller may let another thread run. The PC is past it.
    WaitForEvent,
    /// `HVC` at EL1, the call to firmware a PSCI guest makes: the caller reads X0 to X3, and writes
    /// X0. The PC is past it.
    Hypercall(u16),
    /// `SMC` at EL1, the same by the other conduit.
    SecureCall(u16),
}

/// What an instruction did, before the PC moves.
pub(crate) enum Done {
    Next,
    /// The PC is set already.
    Moved,
    /// The PC moves on, and the step says this.
    Then(Step),
}

pub(crate) type Ran = Result<Done, Exception>;

/// What an instruction works on.
pub(crate) struct Cx<'a, E> {
    pub(crate) cpu: &'a mut CpuState,
    pub(crate) mmu: &'a mut Mmu,
    pub(crate) env: &'a mut E,
}

/// Runs the instruction at the PC. After an exception the registers are as before the instruction,
/// but for those exception entry writes; a store of several registers may have made some of its
/// writes.
pub fn step<E: Env>(cpu: &mut CpuState, mmu: &mut Mmu, env: &mut E) -> Step {
    let mut cx = Cx { cpu, mmu, env };
    let word = match cx.fetch() {
        Ok(word) => word,
        Err(e) => return take(cx.cpu, e),
    };
    let ran = match cx.mmu.decode(word) {
        Some((insn, feature)) => execute(&mut cx, &insn, feature),
        None => Err(Exception::undefined()),
    };
    match ran {
        Ok(Done::Next) => {
            cx.cpu.pc = cx.cpu.pc.wrapping_add(4);
            Step::Next
        }
        Ok(Done::Moved) => Step::Next,
        Ok(Done::Then(step)) => {
            cx.cpu.pc = cx.cpu.pc.wrapping_add(4);
            step
        }
        Err(e) => take(cx.cpu, e),
    }
}

fn take(cpu: &mut CpuState, e: Exception) -> Step {
    cpu.take(e);
    Step::Exception(e)
}

fn execute<E: Env>(cx: &mut Cx<'_, E>, insn: &Insn, feature: Feature) -> Ran {
    match feature {
        Feature::Base | Feature::Crc32 | Feature::Lse | Feature::Lrcpc | Feature::Lrcpc2 | Feature::Sb => {}
        // Extensions of the general instructions that the ID registers don't offer.
        Feature::PAuth | Feature::Lor | Feature::FlagM | Feature::FlagM2 => return Err(Exception::undefined()),
        _ => return fp::execute(cx, insn),
    }
    match insn.args {
        Args::Branch { .. } | Args::CondBranch { .. } | Args::CompareBranch { .. } | Args::TestBranch { .. } | Args::BranchReg { .. } => {
            branch(cx.cpu, insn)
        }
        Args::Mem { .. } | Args::Pair { .. } | Args::Prefetch { .. } => memory::execute(cx, insn),
        Args::Exclusive { .. } | Args::Atomic { .. } => atomic::execute(cx, insn),
        Args::None | Args::Imm { .. } | Args::SysReg { .. } | Args::Sys { .. } | Args::PState { .. } => system::execute(cx, insn),
        _ => integer::execute(cx.cpu, insn),
    }
}

fn branch(cpu: &mut CpuState, insn: &Insn) -> Ran {
    let link = cpu.pc.wrapping_add(4);
    let (taken, target) = match insn.args {
        Args::Branch { offset } => (true, cpu.pc.wrapping_add_signed(offset)),
        Args::CondBranch { cond, offset } => (cond.holds(cpu.pstate.nzcv), cpu.pc.wrapping_add_signed(offset)),
        Args::CompareBranch { sf, rt, offset } => {
            let value = integer::read(cpu, sf, rt);
            ((value == 0) == (insn.op == Op::Cbz), cpu.pc.wrapping_add_signed(offset))
        }
        Args::TestBranch { rt, bit, offset } => {
            let set = integer::read(cpu, true, rt) & (1 << (bit & 63)) != 0;
            (set == (insn.op == Op::Tbnz), cpu.pc.wrapping_add_signed(offset))
        }
        Args::BranchReg { rn, .. } => match insn.op {
            Op::Br | Op::Blr | Op::Ret => (true, integer::read(cpu, true, rn)),
            Op::Eret if cpu.pstate.el == 1 => {
                cpu.exception_return();
                return Ok(Done::Moved);
            }
            // ERET at EL0, and DRPS outside Debug state.
            _ => return Err(Exception::undefined()),
        },
        _ => return Err(Exception::undefined()),
    };
    if matches!(insn.op, Op::Bl | Op::Blr) {
        integer::write(cpu, true, Reg::zr(30), link);
    }
    if !taken {
        return Ok(Done::Next);
    }
    cpu.branch_to(target);
    Ok(Done::Moved)
}

#[cfg(test)]
mod tests;
