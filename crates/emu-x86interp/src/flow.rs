//! Jumps, calls, returns, `setcc`, `cmovcc` and `loop`. Written by piece 2.

use emu_x86cpu::CpuState;
use emu_x86dec::Insn;

use crate::{Env, Ran};

/// Not built yet: no instruction is this group's.
pub(crate) fn step<E: Env>(_: &mut CpuState, _: &mut E, _: &Insn) -> Ran {
    None
}
