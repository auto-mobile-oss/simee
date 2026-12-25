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
#[cfg(hv_kvm_x86)]
use super::soft_x86::Running;
use super::{ApicInfo, Eoi};
use crate::clock::GuestClock;
use crate::vcpu::{Cpus, ForceExit};
use crate::x86::boot::LongModeState;
use crate::x86::inject::Inject;
use crate::x86::pio::{ClockNanos, GuestNanos};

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

/// The CPU that [`CPU_VAR`] asks for.
#[cfg(hv_kvm_x86)]
pub fn cpu() -> anyhow::Result<Cpu> {
    chosen(std::env::var_os(CPU_VAR).as_deref()).map_err(anyhow::Error::msg)
}

/// What [`CPU_VAR`]'s value `var` asks for.
#[cfg(any(hv_kvm_x86, test))]
fn chosen(var: Option<&std::ffi::OsStr>) -> Result<Cpu, String> {
    // What isn't UTF-8 is no CPU's name either way.
    match var.map(|v| v.to_string_lossy()).as_deref().map(str::trim) {
        None | Some("" | "kvm") => Ok(Cpu::Kvm),
        Some("soft") => Ok(Cpu::Soft(Engine::Translate)),
        Some("interpreter") => Ok(Cpu::Soft(Engine::Interpret)),
        Some(other) => Err(format!("EMU_X86_CPU={other}: use kvm, soft or interpreter")),
    }
}

/// Whether `cpu` can be a machine's `cpus` CPUs.
#[cfg(any(hv_kvm_x86, test))]
fn check_count(cpu: Cpu, cpus: u32) -> anyhow::Result<()> {
    if matches!(cpu, Cpu::Soft(_)) && cpus == 0 {
        anyhow::bail!("simee's own x86-64 CPU runs one vCPU so far, and this guest has {cpus}: start it with -cores 1");
    }
    Ok(())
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
        let cpu = cpu()?;
        if let Cpu::Soft(engine) = cpu {
            eprintln!("emu: guest CPU in simee's own x86-64 CPU, not on KVM ({CPU_VAR}, {engine:?})");
        }
        Hypervisor::on(cpu, cpus)
    }

    /// The backend for `cpu`. It fails when that can't run here: neither stands in for the other.
    #[cfg(hv_kvm_x86)]
    pub fn on(cpu: Cpu, cpus: u32) -> anyhow::Result<Hypervisor> {
        check_count(cpu, cpus)?;
        // What an earlier guest left of simee's own CPU isn't this one's.
        super::soft_x86::forget();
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

    /// What the board's timers count: host time as `clock` moves it, or the counter behind the guest's TSC where that is ours.
    pub fn board_time(&self, clock: Arc<GuestClock>) -> Arc<dyn GuestNanos> {
        match self {
            #[cfg(any(hv_kvm_x86, test))]
            Hypervisor::Soft(hv) => hv.board_time(),
            _ => Arc::new(ClockNanos::new(clock)),
        }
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
    /// Lets `clock` drive the vCPUs' time. Elsewhere than on KVM it stays unbound, and its commands say so.
    pub fn use_clock(&self, clock: &Arc<GuestClock>) {
        match self {
            Hypervisor::Kvm(hv) => hv.use_clock(clock),
            Hypervisor::Soft(_) => {}
            #[cfg(test)]
            Hypervisor::Stub(_) => {}
        }
    }

    /// Lets `hub` sample the vCPUs. Elsewhere than on KVM it stays unbound, and refuses to start.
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

/// Maps host memory that isn't the guest's RAM (a GPU blob's) at `ipa` of the running guest. Callable from any thread.
/// simee's own CPU keeps `host` until [`unmap_memory`]; for KVM the caller unmaps it before that memory goes.
#[cfg(hv_kvm_x86)]
pub fn map_memory(host: Arc<dyn HostMemory>, ipa: u64) -> anyhow::Result<()> {
    match super::soft_x86::current() {
        Running::Yes(machine) => Ok(machine.map_host(host, ipa)?),
        Running::Ended => anyhow::bail!("simee's own CPU has stopped"),
        // The words `scripts/ci/x86-native-graphics.sh` looks for.
        Running::Never => super::kvm_raw::map_raw(host.range(), ipa).map_err(|e| anyhow::anyhow!("KVM memory slot: {e}")),
    }
}

/// Takes away what [`map_memory`] mapped. No vCPU reaches it once this returns.
#[cfg(hv_kvm_x86)]
pub fn unmap_memory(ipa: u64, len: usize) -> anyhow::Result<()> {
    match super::soft_x86::current() {
        Running::Yes(machine) => Ok(machine.unmap_host(ipa, len as u64)?),
        // It let go of all of it.
        Running::Ended => Ok(()),
        Running::Never => Ok(super::kvm_raw::unmap_raw(ipa, len)?),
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
        let chosen = |var: Option<&str>| chosen(var.map(std::ffi::OsStr::new));
        for var in [None, Some(""), Some("kvm")] {
            assert_eq!(chosen(var), Ok(Cpu::Kvm), "{var:?}");
        }
        assert_eq!(chosen(Some("soft")), Ok(Cpu::Soft(Engine::Translate)));
        assert_eq!(chosen(Some("interpreter")), Ok(Cpu::Soft(Engine::Interpret)));
        assert_eq!(chosen(Some("tcg")), Err("EMU_X86_CPU=tcg: use kvm, soft or interpreter".into()));
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf_8_is_an_error_and_not_kvm() {
        use std::os::unix::ffi::OsStrExt;
        let said = chosen(Some(std::ffi::OsStr::from_bytes(b"soft\xff"))).expect_err("no CPU's name");
        assert!(said.ends_with("use kvm, soft or interpreter"), "{said}");
    }

    #[test]
    fn more_than_one_cpu_of_ours_is_refused_with_what_to_do() {
        let soft = Cpu::Soft(Engine::Translate);
        assert!(check_count(soft, 1).is_ok() && check_count(Cpu::Kvm, 4).is_ok());
        let said = check_count(soft, 4).expect_err("one so far").to_string();
        assert!(said.contains("has 4") && said.contains("-cores 1"), "{said}");
    }
}
