//! A GDB stub's backend-free half (#2569, design in `docs/research/gdb-stub.md`).
//!
//! `gdbstub` speaks the remote protocol; [`Stub`] is its `Target`, written over [`Debuggee`], the
//! one trait a hypervisor backend implements: read and write a vCPU's registers, read and write
//! guest physical memory, run a chosen set of vCPUs until one stops. Everything else is here and
//! builds and tests on every host: vCPU *n* is gdb thread *n + 1*, `m`/`M` on virtual addresses
//! walk the stage-1 tables page by page ([`crate::profile::mmu`]), software breakpoints
//! ([`swbp`]) are written into guest memory only while the guest runs, and a `BRK` that is not
//! one of ours goes back to the guest ([`esr`]).
//!
//! Not here, waiting on #2568 (`emu-hvf`'s debug traps, debug registers and SIMD registers):
//! the HVF `Debuggee` (the per-vCPU mailbox serviced at the guest clock's gate, and the
//! `hv_vcpu_set_trap_debug_exceptions` call behind [`Debuggee::trap_debug_exceptions`]),
//! re-injecting a guest exception, V0-V31, hardware breakpoints and watchpoints, the `-gdb`
//! flags and the listener. A `Debuggee` that doesn't implement a method answers
//! [`DebugError::Unavailable`].

pub mod esr;
#[cfg(test)]
mod fake;
pub mod hwbp;
pub mod stub;
pub mod swbp;
#[cfg(test)]
mod tests;

pub use stub::{DebugError, Debuggee, Event, Run, Stop, Stub};
