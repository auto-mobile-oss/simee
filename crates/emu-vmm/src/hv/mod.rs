//! The hypervisor seam: everything the machine needs from the host's hypervisor, one backend
//! per host, selected at build time. Each backend module exports the same items:
//!
//! - `Hypervisor`: `new(cpus)`, `granule_kib()` (the guest's stage-2 granule),
//!   `map_ram(&GuestRam)`, `create_gic(dist, redist) -> GicInfo`, `spi(intid) -> Arc<dyn IrqLine>`
//!   (a device's interrupt line), `serve_notifies` (virtio QueueNotify stores the hypervisor can
//!   complete without a userspace exit), and
//!   `use_clock(&Arc<GuestClock>)` (lets the guest clock drive the vCPUs' counter offset, or
//!   leaves it unbound where the backend doesn't yet; [`crate::clock::ClockBackend`]),
//!   `use_api_level(Option<u32>)` (the image's API level, which sets whether the guest sees BTI),
//!   `use_profiler(&Hub, &Arc<GuestRam>)` (lets the whole-system profiler sample the vCPUs,
//!   [`crate::profile::hub`], or leaves it unbound), and
//!   `start_vcpus(&Arc<Self>, &Arc<Cpus>, entry, dtb)`, which runs the vCPU threads until the
//!   machine stops. It implements [`crate::vcpu::ForceExit`], which [`crate::vcpu::Cpus`] uses to
//!   stop them.
//! - `map_raw(HostRange, ipa)` / `unmap_raw(ipa, len)`: host memory that isn't the guest's RAM (the
//!   GPU's host-visible blobs) mapped into the guest from any thread. Every target that boots Android
//!   has `map_memory` (memory with an owner), `map_pages` (without one) and `unmap_memory` over them.
//! - `Error` and `HostRange`.
//!
//! The x86 backends (`hv_whpx`, the Windows Hypervisor Platform; `hv_kvm_x86`, KVM on x86_64
//! Linux) export the x86 shape of the same contract (`docs/design/x86-machine-model.md` "The hypervisor seam"): `Hypervisor` with
//! `new(cpus)`, `map_ram(&Arc<GuestRam>)`, `interrupt_controller() -> ApicInfo`, `injector()`
//! (what the IOAPIC delivers through, [`crate::x86::inject::Inject`]), `guest_phys_bits()` and
//! `start_vcpus(&Arc<Self>, &Arc<Cpus>, &LongModeState, eoi)`, also implementing `ForceExit`; the
//! x86 machine (`crate::x86::machine`) is its consumer. It goes through `x86::Hypervisor`, an enum of the
//! backends the host has: which one runs a guest is chosen when its machine is built (#4830).
//!
//! The arm64 machine goes through `arm::Hypervisor`, an enum of the host's backend and simee's own CPU
//! (`soft_arm`, `EMU_ARM_CPU`, #6233), which answers the same calls.
//!
//! The seam sits above the vCPU run loop, not at the raw vCPU calls: hypervisors differ in what
//! they handle in the kernel (Hypervisor.framework leaves WFI wakeups and PSCI to the VMM and
//! reports MMIO as a raw syndrome), so each backend owns its loop and shares the device
//! dispatch, exit counters and stop protocol in [`crate::vcpu`].
#[cfg(hv_hvf)]
mod hvf;
#[cfg(hv_hvf)]
use hvf as native;
#[cfg(hv_hvf)]
pub use hvf::{Error, HostRange, map_raw, unmap_raw};
#[cfg(hv_kvm)]
mod kvm;
#[cfg(hv_kvm)]
use kvm as native;
#[cfg(hv_kvm)]
pub use kvm::{Error, HostRange};
/// The arm64 board's CPU, chosen when its machine is built.
#[cfg(hv)]
pub mod arm;
#[cfg(hv)]
pub use arm::Hypervisor;
#[cfg(any(hv_kvm, hv_kvm_x86))]
mod kvm_notify;
#[cfg(any(hv_kvm, hv_kvm_x86))]
mod kvm_raw;
#[cfg(any(hv, test))]
mod psci;
#[cfg(any(hv, test))]
pub(crate) mod soft_arm;
// On x86-64 these are KVM's alone: `map_memory`, `map_pages` and `unmap_memory` ask the CPU that runs the guest.
#[cfg(hv_kvm_x86)]
pub use kvm_raw::set_halt_poll;
#[cfg(any(hv_kvm, hv_kvm_x86))]
pub use kvm_raw::{map_raw, unmap_raw};
#[cfg(hv_kvm_x86)]
mod kvm_x86;
#[cfg(any(hv_kvm_x86, test))]
pub(crate) mod soft_x86;
#[cfg(test)]
mod stub;
#[cfg(hv_whpx)]
mod whpx;
#[cfg(any(hv_x86, test))]
pub mod x86;
#[cfg(hv_x86)]
pub use x86::Hypervisor;
#[cfg(hv_kvm_x86)]
pub use x86::{map_memory, map_pages, unmap_memory};

use std::sync::Arc;

/// Maps host memory that isn't the guest's RAM (a GPU blob's) at `ipa` of the running guest. Callable from any thread.
/// The hypervisor keeps no owner, so the caller has `host`'s memory stay until [`unmap_memory`]; simee's own CPU keeps it.
#[cfg(hv)]
pub fn map_memory(host: Arc<dyn emu_hvf::HostMemory>, ipa: u64) -> anyhow::Result<()> {
    match soft_arm::running() {
        soft_arm::Running::Yes(machine) => machine.map(host, ipa),
        soft_arm::Running::Ended => anyhow::bail!("simee's own CPU has stopped"),
        soft_arm::Running::Never => in_hypervisor(host.range(), ipa),
    }
}

/// [`map_memory`] for pages without an owner: the renderer's own, which it may free while they are mapped.
#[cfg(hv)]
pub fn map_pages(host: HostRange, ipa: u64) -> anyhow::Result<()> {
    match soft_arm::running() {
        soft_arm::Running::Yes(_) => anyhow::bail!("simee's own CPU maps only memory it can keep, not the renderer's pages"),
        soft_arm::Running::Ended => anyhow::bail!("simee's own CPU has stopped"),
        soft_arm::Running::Never => in_hypervisor(host, ipa),
    }
}

#[cfg(hv)]
fn in_hypervisor(host: HostRange, ipa: u64) -> anyhow::Result<()> {
    let call = if cfg!(hv_kvm) { "KVM memory slot" } else { "hv_vm_map" };
    map_raw(host, ipa).map_err(|e| anyhow::anyhow!("{call}: {e}"))
}

/// Takes away what [`map_memory`] or [`map_pages`] mapped.
#[cfg(hv)]
pub fn unmap_memory(ipa: u64, len: usize) -> anyhow::Result<()> {
    match soft_arm::running() {
        soft_arm::Running::Yes(machine) => machine.unmap(ipa, len),
        // What was mapped into it went with it.
        soft_arm::Running::Ended => Ok(()),
        soft_arm::Running::Never => Ok(unmap_raw(ipa, len)?),
    }
}

/// A guest store the hypervisor may complete in the kernel: `value` (4 bytes) to `addr`, or any
/// store there with `None`, after which `on` runs on a host thread. A virtio-mmio QueueNotify is
/// the slot's `0x50` and the queue index; a virtio-pci queue has an address of its own. Backends
/// that can't (Hypervisor.framework) leave the store to the MMIO path, which reaches the same
/// transport.
pub struct QueueNotify {
    pub addr: u64,
    pub value: Option<u32>,
    pub on: Arc<dyn Fn() + Send + Sync>,
    /// What `on` rings, when that is all it does: rung in the kernel then, with no thread between.
    pub bell: Option<Arc<crate::virtio::Doorbell>>,
}

/// Addresses and sizes of the interrupt controller (GICv3) once created.
#[derive(Clone, Copy, Debug)]
pub struct GicInfo {
    pub dist_base: u64,
    pub dist_size: u64,
    pub redist_base: u64,
    /// `Some((base, size))` for a GICv2 (no redistributors; `redist_*` are unused).
    pub v2_cpu_iface: Option<(u64, u64)>,
    /// Size of the whole redistributor region the backend allows (all vCPUs).
    pub redist_region_size: u64,
    /// First valid SPI INTID and how many follow it.
    pub spi_base: u32,
    pub spi_count: u32,
}

/// What an x86 backend calls with the vector of a level-triggered interrupt the guest has EOI'd.
#[cfg(any(hv_x86, test))]
pub type Eoi = Arc<dyn Fn(u8) + Send + Sync>;

/// The x86 interrupt controller a backend provides: where the local APIC is and whether the
/// hypervisor emulates it (WHPX and KVM do; VMX on Intel Macs will need the VMM's own, #242).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApicInfo {
    pub lapic_base: u64,
    pub in_hypervisor: bool,
}
