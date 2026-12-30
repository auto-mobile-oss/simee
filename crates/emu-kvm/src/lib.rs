//! Safe wrappers over Linux KVM, on the rust-vmm `kvm-ioctls` crate. The KVM backend's FFI
//! boundary: every `unsafe` block for KVM lives here. It exposes:
//!
//! - `open`: `/dev/kvm`, checked up front, with an error that says how to get access;
//! - `Vm`: guest memory slots (`Vm::map_ram`, `Vm::map_raw`), interrupt lines
//!   (`Vm::set_irq_line`, `Vm::irqfd`), MMIO notifications that never leave the kernel
//!   (`Vm::ioeventfd`), and on arm64 the in-kernel vGICv3 (`Vm::create_vgic_v3`);
//! - `Vcpu`: one vCPU and its exits, already decoded by the kernel (`Exit`);
//! - on x86_64, a vCPU's state before it runs: CPUID (`Vcpu::set_cpuid`), what firmware sets and
//!   64-bit mode at the kernel's entry (`Vcpu::set_long_mode`), and the split interrupt controller
//!   (`Vm::split_irqchip`): local APICs in the kernel, messages to them and the GSI routes;
//! - `Kicks`: forcing vCPU threads out of `KVM_RUN` with its exit flag and a signal.
//!
//! Linux only, but for the slot table ([`slots`]) and the table of kicks ([`kick_table`]), which are
//! pure.

pub mod kick_table;
pub mod slots;

#[cfg(target_os = "linux")]
mod access;
// Pure: tested on every Linux host, used on x86_64.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", test)))]
mod cpuid;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod irqchip;
#[cfg(target_os = "linux")]
mod kick;
#[cfg(target_os = "linux")]
mod kvm;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod ready;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod state;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod tsc;
#[cfg(target_os = "linux")]
mod vcpu;
#[cfg(target_os = "linux")]
mod vm;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod x86;

#[cfg(target_os = "linux")]
pub use access::{AccessProblem, KVM_PATH, diagnose};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use cpuid::{CpuidLeaf, guest_phys_bits};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use irqchip::{IOAPIC_PINS, Msi, MsiLine};
#[cfg(target_os = "linux")]
pub use kick::{Kicks, Running};
#[cfg(target_os = "linux")]
pub(crate) use kvm::kvm_err;
#[cfg(target_os = "linux")]
pub use kvm::{Error, Kvm, Result, open};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use ready::{SPARE_VCPU, large_pages_help};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use state::{CounterFile, Counters, MSRS, Registers};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use tsc::host_tsc;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use vcpu::{CoreReg, KVM_PSCI_0_2};
#[cfg(target_os = "linux")]
pub use vcpu::{Exit, SystemEvent, Vcpu};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use vm::Vgic;
#[cfg(target_os = "linux")]
pub use vm::{Notifier, SlotStats, Times, Vm};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use x86::{LongMode, Segment, Table};

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod x86_tests;
