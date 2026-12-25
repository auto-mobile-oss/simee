//! Control and debug registers, `hlt`, `cli` and `sti`, ports, TLB invalidation, `syscall` and `iret`. Written by piece 8.

use emu_x86cpu::CpuState;
use emu_x86dec::Insn;

use crate::{Env, Ran};

/// Not built yet: no instruction is this group's.
pub(crate) fn step<E: Env>(_: &mut CpuState, _: &mut E, _: &Insn) -> Ran {
    None
}
