//! The hypervisor under the x86 machine, chosen when the machine is built and not when emu is: each
//! variant is a backend with the contract in the module's docs, and every method hands over to it.
//! What only one backend can do, the others leave undone as each method says.
use std::sync::Arc;
use std::thread::JoinHandle;

use emu_hvf::GuestRam;
#[cfg(hv_kvm_x86)]
use emu_hvf::HostMemory;

#[cfg(any(hv_kvm_x86, test))]
pub use super::soft_x86::Engine;
use super::{ApicInfo, Eoi};
use crate::vcpu::{Cpus, ForceExit};
use crate::x86::boot::LongModeState;
use crate::x86::inject::Inject;

/// Picks the guest's CPU on x86-64 Linux until `-accel` does (docs/design/x86-translator.md section 10): `kvm`, as without it,
/// `soft` for simee's own CPU, or `interpreter` for that one without translated code. Read here alone.
#[cfg(hv_kvm_x86)]
const CPU_VAR: &str = "EMU_X86_CPU";

/// What runs the guest's instructions on x86-64 Linux.
#[cfg(any(hv_kvm_x86, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    /// The host's CPU, on KVM.
    Kvm,
    /// simee's own, which needs no KVM.
    Soft(Engine),
}

/// What [`CPU_VAR`]'s value `var` asks for.
#[cfg(any(hv_kvm_x86, test))]
fn chosen(var: Option<&str>) -> Result<Cpu, String> {
    match var.map(str::trim) {
        None | Some("" | "kvm") => Ok(Cpu::Kvm),
        Some("soft") => Ok(Cpu::Soft(Engine::Translate)),
        Some("interpreter") => Ok(Cpu::Soft(Engine::Interpret)),
        Some(other) => Err(format!("EMU_X86_CPU={other}: use kvm, soft or interpreter")),
    }
}

pub enum Hypervisor {
    #[cfg(hv_kvm_x86)]
    Kvm(Arc<super::kvm_x86::Hypervisor>),
    #[cfg(hv_whpx)]
    Whpx(Arc<super::whpx::Hypervisor>),
    /// simee's own CPU, which needs nothing of the host. In tests on every host.
    #[cfg(any(hv_kvm_x86, test))]
    Soft(Arc<super::soft_x86::Hypervisor>),
    /// A CPU of a few instructions, for tests of the machine on every host.
    #[cfg(test)]
    Stub(Arc<super::stub::Hypervisor>),
}

/// `$do` with the backend as `$hv`.
macro_rules! backend {
    ($self:expr, $hv:ident => $do:expr) => {
        match $self {
            #[cfg(hv_kvm_x86)]
            Hypervisor::Kvm($hv) => $do,
            #[cfg(hv_whpx)]
            Hypervisor::Whpx($hv) => $do,
            #[cfg(any(hv_kvm_x86, test))]
            Hypervisor::Soft($hv) => $do,
            #[cfg(test)]
            Hypervisor::Stub($hv) => $do,
        }
    };
}

impl Hypervisor {
    /// The host's hypervisor. One that isn't there, or can't be opened, fails here.
    #[cfg(hv_whpx)]
    pub fn new(cpus: u32) -> anyhow::Result<Hypervisor> {
        Ok(Hypervisor::Whpx(Arc::new(super::whpx::Hypervisor::new(cpus)?)))
    }

    /// KVM, or what [`CPU_VAR`] asks for.
    #[cfg(hv_kvm_x86)]
    pub fn new(cpus: u32) -> anyhow::Result<Hypervisor> {
        let cpu = chosen(std::env::var(CPU_VAR).ok().as_deref()).map_err(anyhow::Error::msg)?;
        if let Cpu::Soft(engine) = cpu {
            eprintln!("emu: guest CPU in simee's own x86-64 CPU, not on KVM ({CPU_VAR}, {engine:?})");
        }
        Hypervisor::on(cpu, cpus)
    }

    /// The backend for `cpu`. It fails when that can't run here: neither stands in for the other.
    #[cfg(hv_kvm_x86)]
    pub fn on(cpu: Cpu, cpus: u32) -> anyhow::Result<Hypervisor> {
        Ok(match cpu {
            Cpu::Kvm => Hypervisor::Kvm(Arc::new(super::kvm_x86::Hypervisor::new(cpus)?)),
            Cpu::Soft(engine) => Hypervisor::Soft(Arc::new(super::soft_x86::Hypervisor::new(cpus, engine))),
        })
    }

    /// Maps `ram` at its base.
    pub fn map_ram(&self, ram: &Arc<GuestRam>) -> anyhow::Result<()> {
        backend!(self, hv => Ok(hv.map_ram(ram)?))
    }

    /// How many bits a guest-physical address has here.
    pub fn guest_phys_bits(&self) -> u8 {
        backend!(self, hv => hv.guest_phys_bits())
    }

    pub fn interrupt_controller(&self) -> ApicInfo {
        backend!(self, hv => hv.interrupt_controller())
    }

    /// What the IOAPIC and MSIs deliver through: the backend's local APICs.
    pub fn injector(&self) -> Arc<dyn Inject> {
        backend!(self, hv => hv.injector())
    }

    /// Runs each vCPU on a thread of its own, the boot CPU from `state`, until the machine stops. `eoi` gets the
    /// vector of each level-triggered interrupt the guest ends.
    pub fn start_vcpus(&self, cpus: &Arc<Cpus>, state: &LongModeState, eoi: Eoi) -> anyhow::Result<Vec<JoinHandle<()>>> {
        backend!(self, hv => hv.start_vcpus(cpus, state, eoi))
    }
}

/// What an Android guest's machine asks for besides.
#[cfg(hv_kvm_x86)]
impl Hypervisor {
    /// Lets `clock` drive the vCPUs' time. Elsewhere than on KVM it stays unbound.
    pub fn use_clock(&self, clock: &Arc<crate::clock::GuestClock>) {
        match self {
            Hypervisor::Kvm(hv) => hv.use_clock(clock),
            Hypervisor::Soft(_) => {}
            #[cfg(test)]
            Hypervisor::Stub(_) => {}
        }
    }

    /// Lets `hub` sample the vCPUs. Elsewhere than on KVM it stays unbound.
    pub fn use_profiler(&self, hub: &crate::profile::hub::Hub, cpus: u32, mem: &Arc<GuestRam>) {
        match self {
            Hypervisor::Kvm(hv) => hv.use_profiler(hub, cpus, mem),
            Hypervisor::Soft(_) => {}
            #[cfg(test)]
            Hypervisor::Stub(_) => {}
        }
    }

    /// Takes over the doorbells that needn't go through the bus.
    pub fn serve_notifies(&self, notifies: Vec<super::QueueNotify>) -> anyhow::Result<()> {
        match self {
            Hypervisor::Kvm(hv) => hv.serve_notifies(notifies),
            Hypervisor::Soft(hv) => {
                hv.serve_notifies(notifies);
                Ok(())
            }
            #[cfg(test)]
            Hypervisor::Stub(_) => Ok(()),
        }
    }

    /// What the backend did for this guest, in a line for `-verbose`.
    pub fn summary(&self) -> Option<String> {
        match self {
            Hypervisor::Kvm(_) => super::kvm_raw::slots_line(),
            Hypervisor::Soft(hv) => hv.summary(),
            #[cfg(test)]
            Hypervisor::Stub(_) => None,
        }
    }

    /// Doorbell stores completed in the host's kernel so far.
    pub fn kernel_notifies(&self) -> u64 {
        match self {
            Hypervisor::Kvm(hv) => hv.kernel_notifies(),
            Hypervisor::Soft(_) => 0,
            #[cfg(test)]
            Hypervisor::Stub(_) => 0,
        }
    }
}

/// Maps host memory the VMM doesn't own (a GPU renderer's allocation) at `ipa` of the running guest. Callable from any
/// thread. simee's own CPU keeps `host` until [`unmap_raw`]; for KVM the caller unmaps it before that memory goes.
#[cfg(hv_kvm_x86)]
pub fn map_raw(host: Arc<dyn HostMemory>, ipa: u64) -> anyhow::Result<()> {
    match super::soft_x86::current() {
        Some(machine) => Ok(machine.map_host(host, ipa)?),
        None => Ok(super::kvm_raw::map_raw(host, ipa)?),
    }
}

/// Takes away what [`map_raw`] mapped. No vCPU reaches it once this returns.
#[cfg(hv_kvm_x86)]
pub fn unmap_raw(ipa: u64, len: usize) -> anyhow::Result<()> {
    match super::soft_x86::current() {
        Some(machine) => Ok(machine.unmap_host(ipa, len as u64)?),
        None => Ok(super::kvm_raw::unmap_raw(ipa, len)?),
    }
}

impl ForceExit for Hypervisor {
    fn force_exit_all(&self) {
        backend!(self, hv => hv.force_exit_all());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cpu_is_kvms_unless_another_is_asked_for_by_name() {
        for var in [None, Some(""), Some("kvm")] {
            assert_eq!(chosen(var), Ok(Cpu::Kvm), "{var:?}");
        }
        assert_eq!(chosen(Some("soft")), Ok(Cpu::Soft(Engine::Translate)));
        assert_eq!(chosen(Some("interpreter")), Ok(Cpu::Soft(Engine::Interpret)));
        assert_eq!(chosen(Some("tcg")), Err("EMU_X86_CPU=tcg: use kvm, soft or interpreter".into()));
    }
}
