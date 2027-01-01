//! Looks at what a CPU is running, for a sampling profiler (`EMU_ARM_SAMPLE`): the guest's memory
//! by virtual address with no exception taken, and what kind an instruction word is.

use emu_a64cpu::CpuState;
use emu_a64dec::{Args, Feature, Op};
use emu_a64walk::{Access, Reach};

use crate::{Cx, Env, Mmu};

/// Reads at `va` as the CPU's exception level would, if the bytes are in one page of memory that
/// isn't Device memory, so that no device sees the read. No register changes.
pub fn peek<E: Env>(cpu: &mut CpuState, mmu: &mut Mmu, env: &mut E, va: u64, into: &mut [u8]) -> bool {
    if into.is_empty() || (va & 0xfff) + into.len() as u64 > 0x1000 {
        return false;
    }
    let access = Access { reach: Reach::Read, unprivileged: cpu.pstate.el == 0 };
    let mut cx = Cx { cpu, mmu: mmu.parts().1, env };
    // Not `translate`: between instructions the translation registers have not been compared yet.
    match cx.translate_page(va, access) {
        Ok(mapped) if !mapped.device => cx.env.read(mapped.address, into),
        _ => false,
    }
}

/// The kind of instruction `word` is, by what a translator would have to do for it.
pub fn class_of(word: u32) -> &'static str {
    let Some(insn) = emu_a64dec::decode(word) else { return "undefined" };
    if !matches!(insn.feature(), Feature::Base | Feature::Crc32 | Feature::Lse | Feature::Lrcpc | Feature::Lrcpc2 | Feature::Sb) {
        return "fp-simd-crypto";
    }
    match insn.args {
        Args::Branch { .. } | Args::CondBranch { .. } | Args::CompareBranch { .. } | Args::TestBranch { .. } => "branch",
        Args::BranchReg { .. } if insn.op == Op::Eret => "eret",
        Args::BranchReg { .. } => "branch-indirect",
        Args::Mem { .. } if matches!(insn.op, Op::Str | Op::Stur | Op::Sttr | Op::Stlur) => "store",
        Args::Mem { .. } => "load",
        Args::Pair { .. } if matches!(insn.op, Op::Stp | Op::Stnp) => "store-pair",
        Args::Pair { .. } => "load-pair",
        Args::Prefetch { .. } => "prefetch",
        Args::Exclusive { .. } | Args::Atomic { .. } => "atomic-ordered",
        Args::SysReg { .. } => "system-register",
        Args::Sys { .. } => "cache-tlb-at",
        Args::PState { .. } => "pstate",
        Args::None | Args::Imm { .. } => match insn.op {
            Op::Svc | Op::Hvc | Op::Smc | Op::Brk => "exception-call",
            Op::Dmb | Op::Dsb | Op::Isb => "barrier",
            _ => "hint",
        },
        _ => "integer",
    }
}
