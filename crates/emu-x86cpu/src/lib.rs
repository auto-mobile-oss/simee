//! One x86-64 vCPU as data, for simee's own CPU translator (#4827): its registers ([`CpuState`]), the
//! modes they put it in, its exceptions, and the CPU model the guest reads with CPUID ([`CpuModel`]).
//! No instruction runs here: the interpreter and the generated code both work on this state.
//!
//! docs/design/x86-translator.md has the design; its section 8 is the contract for these types.
//!
//! Each rule names its source. "SDM" is Intel's manual volume 3A (325384-093), "SDM 2A" and "SDM 4"
//! volumes 2A and 4, by the name of the instruction or table, and "APM" is AMD's volume 2 (24593
//! revision 3.38). Where the two CPUs differ the model is Intel's: that is the vendor CPUID names.
#![no_std]

#[cfg(test)]
extern crate std;

mod control;
mod exception;
mod mode;
mod model;
pub mod msr;
pub mod offset;
mod state;

pub use control::{cr0, cr4, efer, rflags};
pub use exception::{Event, Exception, vector};
pub use mode::{CodeMode, CodeSize};
pub use model::{CRYSTAL_HZ, CpuModel, Leaf, SIGNATURE};
pub use state::{Activity, Blocked, CpuState, Fpu, Msrs, Segment, Table, seg};

#[cfg(test)]
mod tests;
