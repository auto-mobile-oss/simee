//! What runs the arm64 board's instructions, chosen when the machine is built: the host's
//! hypervisor (Hypervisor.framework or KVM), or simee's own CPU (`soft_arm`), which needs
//! neither.
use std::sync::Arc;
use std::thread::JoinHandle;

use anyhow::Result;
use emu_hvf::GuestRam;

use super::{GicInfo, QueueNotify, native, soft_arm};
use crate::clock::GuestClock;
use crate::irq::IrqLine;
use crate::profile::hub::Hub;
use crate::vcpu::{Cpus, ForceExit};

/// Names a guest's CPU: the host's (`kvm` or `hvf`, as without it) or simee's own (`interpreter`).
pub const CPU_VAR: &str = "EMU_ARM_CPU";

/// What runs the guest's instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    /// The host's, on its hypervisor.
    Native,
    /// simee's own.
    Interpreter,
}

const NATIVE: &str = if cfg!(hv_kvm) { "kvm" } else { "hvf" };

/// The CPU that `EMU_ARM_CPU` asks for: the host's where it says nothing.
pub fn cpu() -> Result<Cpu> {
    chosen(std::env::var_os(CPU_VAR).as_deref()).map_err(anyhow::Error::msg)
}

fn chosen(var: Option<&std::ffi::OsStr>) -> Result<Cpu, String> {
    match var.map(|v| v.to_string_lossy()).as_deref().map(str::trim) {
        None | Some("") => Ok(Cpu::Native),
        Some(said) if said == NATIVE => Ok(Cpu::Native),
        Some("interpreter") => Ok(Cpu::Interpreter),
        Some(other) => Err(format!("EMU_ARM_CPU={other}: use {NATIVE} or interpreter")),
    }
}

pub enum Hypervisor {
    Native(Arc<native::Hypervisor>),
    Soft(Arc<soft_arm::Hypervisor>),
}

impl Hypervisor {
    /// The backend for `cpu`, with `cpus` vCPUs. It fails when that can't run here: neither stands
    /// in for the other.
    pub fn on(cpu: Cpu, cpus: u32) -> Result<Hypervisor> {
        // What an earlier machine of this process mapped went with it.
        soft_arm::forget();
        Ok(match cpu {
            Cpu::Native => Hypervisor::Native(Arc::new(native::Hypervisor::new(cpus)?)),
            Cpu::Interpreter => {
                let hv = Arc::new(soft_arm::Hypervisor::with(soft_arm::native_options()?, cpus));
                hv.host_memory_goes_here();
                Hypervisor::Soft(hv)
            }
        })
    }

    pub fn use_api_level(&self, api: Option<u32>) {
        if let Hypervisor::Native(hv) = self {
            hv.use_api_level(api);
        }
    }

    pub fn granule_kib(&self) -> u32 {
        match self {
            Hypervisor::Native(hv) => hv.granule_kib(),
            Hypervisor::Soft(_) => 4,
        }
    }

    /// The guest's main RAM, as the CPU that runs it needs it.
    pub fn guest_ram(&self, base: u64, len: u64) -> Result<Arc<GuestRam>> {
        match self {
            Hypervisor::Native(_) => Ok(Arc::new(GuestRam::new(base, len)?)),
            Hypervisor::Soft(hv) => hv.guest_ram(base, len),
        }
    }

    pub fn map_ram(&self, ram: &Arc<GuestRam>) -> Result<()> {
        match self {
            Hypervisor::Native(hv) => hv.map_ram(ram)?,
            Hypervisor::Soft(hv) => hv.map_ram(ram),
        }
        Ok(())
    }

    /// See `hvf.rs`'s: only Hypervisor.framework has to hear of it.
    #[cfg(hv_hvf)]
    pub fn use_area(&self, area: &Arc<GuestRam>) {
        if let Hypervisor::Native(hv) = self {
            hv.use_area(area);
        }
    }

    pub fn create_gic(&self, dist_base: u64, redist_base: u64) -> Result<GicInfo> {
        Ok(match self {
            Hypervisor::Native(hv) => hv.create_gic(dist_base, redist_base)?,
            Hypervisor::Soft(hv) => hv.create_gic(dist_base, redist_base),
        })
    }

    pub fn spi(&self, intid: u32) -> Arc<dyn IrqLine> {
        match self {
            Hypervisor::Native(hv) => hv.spi(intid),
            Hypervisor::Soft(hv) => hv.spi(intid),
        }
    }

    pub fn serve_notifies(&self, notifies: Vec<QueueNotify>) -> Result<()> {
        match self {
            Hypervisor::Native(hv) => hv.serve_notifies(notifies),
            // A store to QueueNotify reaches the transport as any MMIO does.
            Hypervisor::Soft(_) => Ok(()),
        }
    }

    pub fn kernel_notifies(&self) -> u64 {
        match self {
            Hypervisor::Native(hv) => hv.kernel_notifies(),
            Hypervisor::Soft(_) => 0,
        }
    }

    /// simee's own CPU leaves `clock` unbound, as KVM does: its commands say nothing was applied.
    pub fn use_clock(&self, clock: &Arc<GuestClock>) -> Result<()> {
        match self {
            Hypervisor::Native(hv) => hv.use_clock(clock),
            Hypervisor::Soft(_) => Ok(()),
        }
    }

    /// simee's own CPU isn't sampled yet.
    pub fn use_profiler(&self, hub: &Hub, mem: &Arc<GuestRam>) {
        if let Hypervisor::Native(hv) = self {
            hv.use_profiler(hub, mem);
        }
    }

    pub fn start_vcpus(&self, cpus: &Arc<Cpus>, entry: u64, dtb: u64) -> Result<Vec<JoinHandle<()>>> {
        match self {
            Hypervisor::Native(hv) => hv.start_vcpus(cpus, entry, dtb),
            Hypervisor::Soft(hv) => hv.start_vcpus(cpus, entry, dtb),
        }
    }
}

impl ForceExit for Hypervisor {
    fn force_exit_all(&self) {
        match self {
            Hypervisor::Native(hv) => hv.force_exit_all(),
            Hypervisor::Soft(hv) => hv.force_exit_all(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hosts_cpu_runs_unless_ours_is_named() {
        let chosen = |var: Option<&str>| chosen(var.map(std::ffi::OsStr::new));
        assert_eq!(chosen(None), Ok(Cpu::Native));
        assert_eq!(chosen(Some("")), Ok(Cpu::Native));
        assert_eq!(chosen(Some(NATIVE)), Ok(Cpu::Native));
        assert_eq!(chosen(Some("interpreter")), Ok(Cpu::Interpreter));
        assert_eq!(chosen(Some("tcg")), Err(format!("EMU_ARM_CPU=tcg: use {NATIVE} or interpreter")));
    }
}
