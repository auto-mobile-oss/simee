//! Running arm64 guest user code natively without KVM (simee#6234): a stub process per guest address space, whose
//! system calls seccomp turns into signals and whose faults are signals, both reported to the supervisor (the future
//! `emu`) over shared memory. docs/design/arm64-translator.md "Native user code" has the security design: the guest is
//! hostile and can run every instruction in the stub, so no filter here trusts an instruction's address.

pub mod bpf;
pub mod elf;
pub mod filter;
pub mod layout;
pub mod regs;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod asm;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod demo;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod stub;
