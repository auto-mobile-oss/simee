//! The hypervisor under the x86 machine, chosen when the machine is built and not when emu is: each
//! variant is a backend with the contract in the module's docs, and every method hands over to it.
//! What only one backend can do, the others leave undone as each method says.
use std::sync::Arc;
use std::thread::JoinHandle;

use emu_hvf::GuestRam;

use super::{ApicInfo, Eoi};
use crate::vcpu::{Cpus, ForceExit};
use crate::x86::boot::LongModeState;
use crate::x86::inject::Inject;

pub enum Hypervisor {
    #[cfg(hv_kvm_x86)]
    Kvm(Arc<super::kvm_x86::Hypervisor>),
    #[cfg(hv_whpx)]
    Whpx(Arc<super::whpx::Hypervisor>),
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
            #[cfg(test)]
            Hypervisor::Stub($hv) => $do,
        }
    };
}

impl Hypervisor {
    /// The host's hypervisor. One that isn't there, or can't be opened, fails here.
    #[cfg(hv_x86)]
    pub fn new(cpus: u32) -> anyhow::Result<Hypervisor> {
        #[cfg(hv_kvm_x86)]
        let hv = Hypervisor::Kvm(Arc::new(super::kvm_x86::Hypervisor::new(cpus)?));
        #[cfg(hv_whpx)]
        let hv = Hypervisor::Whpx(Arc::new(super::whpx::Hypervisor::new(cpus)?));
        Ok(hv)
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
            #[cfg(test)]
            Hypervisor::Stub(_) => {}
        }
    }

    /// Lets `hub` sample the vCPUs. Elsewhere than on KVM it stays unbound.
    pub fn use_profiler(&self, hub: &crate::profile::hub::Hub, cpus: u32, mem: &Arc<GuestRam>) {
        match self {
            Hypervisor::Kvm(hv) => hv.use_profiler(hub, cpus, mem),
            #[cfg(test)]
            Hypervisor::Stub(_) => {}
        }
    }

    /// Takes over the doorbells that needn't go through the bus.
    pub fn serve_notifies(&self, notifies: Vec<super::QueueNotify>) -> anyhow::Result<()> {
        match self {
            Hypervisor::Kvm(hv) => hv.serve_notifies(notifies),
            #[cfg(test)]
            Hypervisor::Stub(_) => Ok(()),
        }
    }

    /// Doorbell stores completed in the host's kernel so far.
    pub fn kernel_notifies(&self) -> u64 {
        match self {
            Hypervisor::Kvm(hv) => hv.kernel_notifies(),
            #[cfg(test)]
            Hypervisor::Stub(_) => 0,
        }
    }
}

impl ForceExit for Hypervisor {
    fn force_exit_all(&self) {
        backend!(self, hv => hv.force_exit_all());
    }
}
