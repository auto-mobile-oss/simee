//! An Arm GICv3 and generic timer for a CPU whose hypervisor provides neither: the software arm64
//! CPU's. No I/O, no clock, no threads and no dependencies.
//!
//! "IHI 0069" in this crate is the Arm Generic Interrupt Controller Architecture Specification, GIC
//! architecture version 3 and version 4, and "Arm ARM" the Arm Architecture Reference Manual for
//! A-profile (its generic timer chapter).
//!
//! The caller owns one [`Distributor`], and per vCPU one [`Cpu`] (its redistributor and CPU
//! interface) and one [`GenericTimers`]:
//!
//! - MMIO in the distributor's 64 KiB goes to [`Distributor::read`] and [`Distributor::write`], and in
//!   vCPU `n`'s redistributor, [`REDIST_STRIDE`] bytes at `n` times that, to [`Cpu::gicr_read`] and
//!   [`Cpu::gicr_write`];
//! - a trapped `ICC_*` access is decoded by [`IccReg::decode`] and goes to [`Cpu::icc_read`] or
//!   [`Cpu::icc_write`]; a `CNT*` access by [`TimerReg::decode`] to [`GenericTimers::read`] or
//!   [`GenericTimers::write`];
//! - a write of an SGI register returns an [`Sgi`], which goes to [`Cpu::receive_sgi`] of every vCPU
//!   that [`Sgi::targets`] names;
//! - a device's interrupt line is [`Distributor::set_line`] (an SPI) or [`Cpu::set_ppi`], and the
//!   timers' are [`Cpu::update_timers`], at [`GenericTimers::ticks_until_interrupt`] and after every
//!   access to them;
//! - [`Cpu::signal`] is the IRQ (group 1) or FIQ (group 0) to raise at the vCPU. It depends on the
//!   distributor and on the vCPU, so ask after anything above.
//!
//! The model is a GICv3 with one Security state (`GICD_CTLR.DS` reads 1), affinity routing always on,
//! no LPIs, ITS, message-signaled SPIs, extended ranges or virtualization, 5 bits of priority and
//! [`SPI_COUNT`] SPIs, and the timers of EL0 and EL1 without the EL2 and secure ones.
//!
//! Where the specifications leave a choice, this crate:
//!
//! - ignores an access of a size or alignment a register doesn't have (reads return 0);
//! - with `ICC_CTLR_EL1.CBPR` set, reads `ICC_BPR0_EL1` for `ICC_BPR1_EL1` and ignores its writes;
//! - ignores `ICC_DIR_EL1` while `ICC_CTLR_EL1.EOImode` is 0;
//! - ignores an end of interrupt for a group other than the one holding the highest active priority.
//!
//! The guest writes every register, so every value here may be anything. Charon and Aeneas translate
//! this crate to Lean, and `verify/` proves what docs/verification.md says of it.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"): `Debug` is derived for the tests only, and no parameter is named like a module.
//! `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `contains` on a range.
#![allow(clippy::manual_range_contains, reason = "Aeneas translates two comparisons; RangeInclusive::contains is an axiom there")]
// Nor of `is_multiple_of` and `Option::filter`, which takes a closure.
#![allow(clippy::manual_is_multiple_of, clippy::manual_filter, reason = "Aeneas has no model of these")]

pub mod bank;
pub mod cpuif;
pub mod distributor;
pub mod redistributor;
pub mod sgi;
pub mod timer;

pub use bank::{Bank, BankField, Candidate};
pub use cpuif::{Cpu, IccEffect, IccReg};
pub use distributor::Distributor;
pub use sgi::Sgi;
pub use timer::{GenericTimers, Timer, TimerReg};

/// How many SPIs there are, INTIDs 32 and up: `GICD_TYPER.ITLinesNumber` 8.
pub const SPI_COUNT: u32 = 256;
/// The first INTID past the SPIs.
pub const INTID_LIMIT: u32 = 32 + SPI_COUNT;
/// What an acknowledge reads when there is nothing to take.
pub const SPURIOUS: u32 = 1023;
/// The distributor's frame.
pub const DIST_SIZE: u32 = 0x1_0000;
/// One redistributor: its `RD_base` frame and its `SGI_base` frame.
pub const REDIST_STRIDE: u32 = 0x2_0000;

/// The PPI of the virtual timer, as `arm,armv8-timer`'s third interrupt (PPI 11).
pub const VIRTUAL_TIMER_INTID: u32 = 27;
/// The PPI of the non-secure physical timer, its second (PPI 14).
pub const PHYSICAL_TIMER_INTID: u32 = 30;

/// `GICD_PIDR2` and `GICR_PIDR2`: architecture revision 3, which drivers check.
const PIDR2: u32 = 0x3b;
/// The implementer: Arm's JEP106 code, with no product a driver has a workaround for.
const IIDR: u32 = 0x43b;

#[cfg(test)]
mod tests;
