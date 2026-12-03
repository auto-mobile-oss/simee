//! The whole-system profiler's guest-memory half (#186): emu owns the vCPUs, so it samples them
//! from outside the guest, with nothing running inside it.
//!
//! - [`mmu`]: the guest's stage-1 translation (TTBR0/TTBR1, TCR_EL1), a guest virtual address to
//!   the IPA [`GuestRam`](emu_hvf::GuestRam) holds.
//! - [`unwind`]: a frame-pointer walk (the x29/x30 chain) through it, bounded and robust to bad
//!   pointers.
//! - [`sampler`]: the schedule (rate, rounds, missed rounds), the overhead each round costs the
//!   guest, and the [`sampler::VcpuRegs`] trait a hypervisor backend implements to read a vCPU.
//!
//! Symbolizing and the output formats need no guest memory and live in `sim_core::profile`. No
//! hypervisor here: everything builds and tests on any host. Design:
//! docs/research/vm-profiler.md.

pub mod mmu;
pub mod sampler;
pub mod unwind;
