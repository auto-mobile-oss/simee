//! What depends on the CPU: arm64 and x86-64. A module here is written for its CPU's instructions and registers, and
//! nothing else in the crate names one. The pure parts (the code written at run time, as data) build on every host, so
//! their tests run everywhere; the assembly builds where the loader runs.

pub mod arm64;
// Where it isn't the CPU, its code written at run time is built to be tested, and nothing calls it.
#[cfg_attr(not(all(target_os = "linux", target_arch = "x86_64")), allow(dead_code))]
pub mod x86_64;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use arm64::{caller_address, calls, keeping_registers, native_entry, variadic};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use x86_64::{caller_address, calls, native_entry, variadic};

/// The machine whose libraries the host runs.
#[cfg(target_arch = "aarch64")]
pub const MACHINE: emu_elfmath::Machine = emu_elfmath::Machine::Arm64;
#[cfg(target_arch = "x86_64")]
pub const MACHINE: emu_elfmath::Machine = emu_elfmath::Machine::X86_64;
