//! Floating point and Advanced SIMD, a later change (#6230): the registers are [`emu_a64cpu::Fp`],
//! the instructions come here, and the ID registers offer none of it until they do
//! (`emu_a64cpu::id::PFR0`). `CPACR_EL1.FPEN`'s trap goes here too.

use emu_a64dec::Insn;

use crate::{Cx, Done, Env, Ran};

pub(crate) fn execute<E: Env>(_cx: &mut Cx<'_, E>, _insn: &Insn) -> Ran {
    Ok(Done::Unimplemented)
}
