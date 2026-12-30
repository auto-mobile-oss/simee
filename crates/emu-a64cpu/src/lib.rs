//! One arm64 vCPU at EL0 and EL1 as data, for simee's own arm64 CPU (#6227): its registers
//! ([`CpuState`]), its exceptions with their syndromes, entry and return, and the ID registers that
//! say what it has. No instruction runs here: the interpreter (`emu-a64interp`), and later
//! generated code, work on this state.
//!
//! Written from the Arm Architecture Reference Manual for A-profile (DDI 0487), "Arm ARM" below.
//! There is no EL2, no EL3 and no AArch32.
#![no_std]

mod exception;
pub mod id;
pub mod reg;
mod state;

pub use exception::{Exception, Vector, class};
pub use state::{CpuState, Fp, Monitor, Pstate, SystemRegisters, sctlr};

#[cfg(test)]
mod tests;
