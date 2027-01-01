//! Whole machines, not single instructions: the translator against the interpreter on programs that
//! run over page tables, exceptions, interrupts, cache maintenance and a second vCPU (#6235).
//!
//! - [`layout`]: the memory map, the two address spaces and the page table entries.
//! - [`asm`]: the words the kernel is made of, encoded by hand.
//! - [`kernel`]: the EL1 code: vectors, the handler that records each exception and returns, the
//!   services `SVC` calls, and the steps of the second vCPU.
//! - [`program`]: the programs EL0 runs, the branching programs of [`crate::flow`] with the words only
//!   a machine has.
//! - [`scenario`]: the five groups, drawn from a seed, and the shrinking of a scenario that differs.
//! - [`run`]: running a scenario on a [`run::Machine`], comparing two, and the interpreter as one.

pub mod asm;
pub mod kernel;
pub mod layout;
pub mod program;
pub mod run;
pub mod scenario;
