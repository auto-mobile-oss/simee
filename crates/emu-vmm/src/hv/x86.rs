//! The hypervisor under the x86 machine, chosen when the machine is built and not when emu is: each
//! variant is a backend with the contract in the module's docs, and every method hands over to it.
//! What only one backend can do, the others leave undone as each method says.
use std::sync::Arc;
use std::thread::JoinHandle;

use emu_hvf::GuestRam;
#[cfg(any(hv_kvm_x86, test))]
use emu_hvf::{HostMemory, HostRange};

#[cfg(any(hv_kvm_x86, test))]
pub use super::soft_x86::Engine;
#[cfg(any(hv_kvm_x86, test))]
use super::soft_x86::Running;
use super::{ApicInfo, Eoi};
use crate::clock::GuestClock;
use crate::vcpu::{Cpus, ForceExit};
use crate::x86::boot::LongModeState;
use crate::x86::inject::Inject;
use crate::x86::pio::{ClockNanos, GuestNanos};
/// Why simee's own CPU can't run ([`soft_usable`]).
#[cfg(hv_kvm_x86)]
pub use emu_x86soft::Error as SoftError;

/// Names a guest's CPU on x86-64 Linux: `kvm`, as without it, `soft` for simee's own CPU, or `interpreter` for that one without
/// translated code. `emu` and the `x86_boot` example read it.
#[cfg(hv_kvm_x86)]
pub const CPU_VAR: &str = "EMU_X86_CPU";

/// The MiB of translated code that simee's own CPU keeps, `soft_x86::CODE_CACHE_MB` without it. More of it opens apps sooner, and
/// takes as much more memory. Nothing reads it on KVM.
#[cfg(hv_kvm_x86)]
pub const CODE_CACHE_VAR: &str = "EMU_X86_CODE_CACHE_MB";

/// The sizes measured, and room below them for a small host. Above 1 GiB nothing was gained.
#[cfg(any(hv_kvm_x86, test))]
const CODE_CACHE_MB: std::ops::RangeInclusive<u32> = 64..=1024;

/// The size [`set_code_cache_mb`] was given, 0 before.
#[cfg(hv_kvm_x86)]
static CODE_CACHE_SET: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Has this process's guests keep `mb` MiB of translated code, whatever [`CODE_CACHE_VAR`] says. For `emu`'s flag, before a guest.
#[cfg(hv_kvm_x86)]
pub fn set_code_cache_mb(mb: u32) -> anyhow::Result<()> {
    if !CODE_CACHE_MB.contains(&mb) {
        anyhow::bail!("{mb} MiB of translated code: use {} to {}", CODE_CACHE_MB.start(), CODE_CACHE_MB.end());
    }
    CODE_CACHE_SET.store(mb, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// The MiB of translated code that [`set_code_cache_mb`] or `EMU_X86_CODE_CACHE_MB` asks for, or the default.
#[cfg(hv_kvm_x86)]
pub fn code_cache_mb() -> anyhow::Result<u32> {
    let set = CODE_CACHE_SET.load(std::sync::atomic::Ordering::Relaxed);
    if set != 0 {
        return Ok(set);
    }
    code_cache_size(std::env::var_os(CODE_CACHE_VAR).as_deref()).map_err(anyhow::Error::msg)
}

/// What [`CODE_CACHE_VAR`]'s value `var` asks for.
#[cfg(any(hv_kvm_x86, test))]
fn code_cache_size(var: Option<&std::ffi::OsStr>) -> Result<u32, String> {
    match var.map(|v| v.to_string_lossy()).as_deref().map(str::trim) {
        None | Some("") => Ok(super::soft_x86::CODE_CACHE_MB),
        Some(said) => said.parse().ok().filter(|mb| CODE_CACHE_MB.contains(mb)).ok_or_else(|| {
            format!("EMU_X86_CODE_CACHE_MB={said}: use a whole number of MiB, {} to {}", CODE_CACHE_MB.start(), CODE_CACHE_MB.end())
        }),
    }
}

/// What runs the guest's instructions on x86-64 Linux.
#[cfg(any(hv_kvm_x86, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    /// The host's CPU, on KVM.
    Kvm,
    /// simee's own, which needs no KVM.
    Soft(Engine),
}

/// The CPU that `EMU_X86_CPU` asks for, for a caller that then builds the machine on it: KVM's where it says nothing.
#[cfg(hv_kvm_x86)]
pub fn cpu() -> anyhow::Result<Cpu> {
    Ok(named_cpu()?.unwrap_or(Cpu::Kvm))
}

/// The CPU that `EMU_X86_CPU` names, if it does.
#[cfg(hv_kvm_x86)]
pub fn named_cpu() -> anyhow::Result<Option<Cpu>> {
    chosen(std::env::var_os(CPU_VAR).as_deref()).map_err(anyhow::Error::msg)
}

/// Whether simee's own CPU can run guests on this host, with translated code. The error says what is missing.
#[cfg(hv_kvm_x86)]
pub fn soft_usable() -> Result<(), SoftError> {
    emu_x86soft::usable()
}

/// What [`CPU_VAR`]'s value `var` asks for.
#[cfg(any(hv_kvm_x86, test))]
fn chosen(var: Option<&std::ffi::OsStr>) -> Result<Option<Cpu>, String> {
    // What isn't UTF-8 is no CPU's name either way.
    match var.map(|v| v.to_string_lossy()).as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some("kvm") => Ok(Some(Cpu::Kvm)),
        Some("soft") => Ok(Some(Cpu::Soft(Engine::Translate))),
        Some("interpreter") => Ok(Some(Cpu::Soft(Engine::Interpret))),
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

    /// The host's hypervisor. One that isn't there, or can't be opened, fails here.
    #[cfg(hv_kvm_x86)]
    pub fn new(cpus: u32) -> anyhow::Result<Hypervisor> {
        Hypervisor::on(Cpu::Kvm, cpus)
    }

    /// The backend for `cpu`. It fails when that can't run here: neither stands in for the other.
    #[cfg(hv_kvm_x86)]
    pub fn on(cpu: Cpu, cpus: u32) -> anyhow::Result<Hypervisor> {
        // What an earlier guest left of simee's own CPU isn't this one's.
        super::soft_x86::forget();
        Ok(match cpu {
            Cpu::Kvm => Hypervisor::Kvm(Arc::new(super::kvm_x86::Hypervisor::new(cpus)?)),
            Cpu::Soft(engine) => {
                let hv = super::soft_x86::Hypervisor::new(cpus, engine).code_cache_mb(code_cache_mb()?);
                Hypervisor::Soft(Arc::new(hv))
            }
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
    /// Lets `clock` drive the vCPUs' time. Elsewhere than on KVM it stays unbound, its commands say so, and a guest only sleeps in it.
    pub fn use_clock(&self, clock: &Arc<GuestClock>) {
        match self {
            Hypervisor::Kvm(hv) => hv.use_clock(clock),
            Hypervisor::Soft(hv) => hv.use_clock(clock),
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
    map_on(super::soft_x86::current(), host, ipa, super::kvm_raw::map_raw)
}

/// Maps pages that nobody here can keep, the renderer's own, at `ipa` of the running guest. simee's own CPU refuses them: it
/// reads what it has mapped through the host's address, which an owner has to keep mapped ([`HostMemory`]).
#[cfg(hv_kvm_x86)]
pub fn map_pages(host: HostRange, ipa: u64) -> anyhow::Result<()> {
    map_pages_on(super::soft_x86::current(), host, ipa, super::kvm_raw::map_raw)
}

/// Takes away what [`map_memory`] or [`map_pages`] mapped. No vCPU reaches it once this returns.
#[cfg(hv_kvm_x86)]
pub fn unmap_memory(ipa: u64, len: usize) -> anyhow::Result<()> {
    unmap_on(super::soft_x86::current(), ipa, len, super::kvm_raw::unmap_raw)
}

/// [`map_memory`] on `soft`, or by `kvm` where simee's own CPU never ran.
#[cfg(any(hv_kvm_x86, test))]
pub(crate) fn map_on<E: std::fmt::Display>(
    soft: Running,
    host: Arc<dyn HostMemory>,
    ipa: u64,
    kvm: impl FnOnce(HostRange, u64) -> Result<(), E>,
) -> anyhow::Result<()> {
    match soft {
        Running::Yes(machine) => Ok(machine.map_host(host, ipa)?),
        Running::Ended => anyhow::bail!("simee's own CPU has stopped"),
        Running::Never => on_kvm(host.range(), ipa, kvm),
    }
}

/// [`map_pages`] on `soft`, or by `kvm` where simee's own CPU never ran.
#[cfg(any(hv_kvm_x86, test))]
pub(crate) fn map_pages_on<E: std::fmt::Display>(
    soft: Running,
    host: HostRange,
    ipa: u64,
    kvm: impl FnOnce(HostRange, u64) -> Result<(), E>,
) -> anyhow::Result<()> {
    match soft {
        Running::Yes(_) => anyhow::bail!("simee's own CPU maps only memory it can keep, not the renderer's pages"),
        Running::Ended => anyhow::bail!("simee's own CPU has stopped"),
        Running::Never => on_kvm(host, ipa, kvm),
    }
}

#[cfg(any(hv_kvm_x86, test))]
fn on_kvm<E: std::fmt::Display>(host: HostRange, ipa: u64, kvm: impl FnOnce(HostRange, u64) -> Result<(), E>) -> anyhow::Result<()> {
    // The words `scripts/ci/x86-native-graphics.sh` looks for.
    kvm(host, ipa).map_err(|e| anyhow::anyhow!("KVM memory slot: {e}"))
}

/// [`unmap_memory`] on `soft`, or by `kvm` where simee's own CPU never ran.
#[cfg(any(hv_kvm_x86, test))]
pub(crate) fn unmap_on<E: std::fmt::Display>(
    soft: Running,
    ipa: u64,
    len: usize,
    kvm: impl FnOnce(u64, usize) -> Result<(), E>,
) -> anyhow::Result<()> {
    match soft {
        Running::Yes(machine) => Ok(machine.unmap_host(ipa, len as u64)?),
        // It let go of all of it.
        Running::Ended => Ok(()),
        Running::Never => kvm(ipa, len).map_err(|e| anyhow::anyhow!("{e}")),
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
    fn no_cpu_is_named_unless_the_variable_names_one() {
        let chosen = |var: Option<&str>| chosen(var.map(std::ffi::OsStr::new));
        for var in [None, Some("")] {
            assert_eq!(chosen(var), Ok(None), "{var:?}");
        }
        assert_eq!(chosen(Some("kvm")), Ok(Some(Cpu::Kvm)));
        assert_eq!(chosen(Some("soft")), Ok(Some(Cpu::Soft(Engine::Translate))));
        assert_eq!(chosen(Some("interpreter")), Ok(Some(Cpu::Soft(Engine::Interpret))));
        assert_eq!(chosen(Some("tcg")), Err("EMU_X86_CPU=tcg: use kvm, soft or interpreter".into()));
    }

    #[test]
    fn the_code_cache_has_its_default_size_or_the_one_that_is_named() {
        let size = |var: Option<&str>| code_cache_size(var.map(std::ffi::OsStr::new));
        for var in [None, Some(""), Some(" ")] {
            assert_eq!(size(var), Ok(512), "{var:?}");
        }
        for (var, mb) in [("64", 64), (" 256 ", 256), ("1024", 1024)] {
            assert_eq!(size(Some(var)), Ok(mb), "{var}");
        }
        for var in ["0", "63", "1025", "4294967296", "-1", "256M", "many"] {
            assert_eq!(size(Some(var)), Err(format!("EMU_X86_CODE_CACHE_MB={var}: use a whole number of MiB, 64 to 1024")));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf_8_is_an_error_and_not_kvm() {
        use std::os::unix::ffi::OsStrExt;
        let said = chosen(Some(std::ffi::OsStr::from_bytes(b"soft\xff"))).expect_err("no CPU's name");
        assert!(said.ends_with("use kvm, soft or interpreter"), "{said}");
    }

    #[test]
    fn host_memory_goes_to_the_cpu_that_runs_the_guest_and_never_to_kvm_after_ours() {
        const AT: u64 = 0xd000_0000;
        const LEN: usize = 0x4000;
        type Raw<T> = fn(T, u64) -> Result<(), String>;
        let no_map: Raw<HostRange> = |_, _| panic!("KVM was asked");
        let no_unmap = |_: u64, _: usize| -> Result<(), String> { panic!("KVM was asked") };
        let blob = Arc::new(GuestRam::new(0, LEN as u64).expect("ram"));
        let owner = || Arc::new(emu_hvf::RamRange::new(blob.clone(), 0, LEN).expect("in RAM"));
        let ram = Arc::new(GuestRam::new(0, 1 << 20).expect("ram"));
        let hv = super::super::soft_x86::Hypervisor::new(1, Engine::Interpret);
        hv.map_ram(&ram).expect("a machine");

        map_on(hv.running(), owner(), AT, no_map).expect("mapped");
        assert_eq!(Arc::strong_count(&blob), 2, "the machine keeps the owner");
        assert!(map_on(hv.running(), owner(), AT, no_map).is_err(), "something is there");
        assert!(unmap_on(hv.running(), AT, LEN / 2, no_unmap).is_err(), "not the whole mapping");
        unmap_on(hv.running(), AT, LEN, no_unmap).expect("unmapped");
        assert_eq!(Arc::strong_count(&blob), 1);
        let host = blob.host_range(0, LEN).expect("in RAM");
        let said = map_pages_on(hv.running(), host, AT, no_map).expect_err("nobody keeps these").to_string();
        assert!(said.contains("the renderer's pages"), "{said}");
        unmap_on(hv.running(), AT, LEN, no_unmap).expect_err("nothing was mapped");
        map_pages_on(Running::Ended, host, AT, no_map).expect_err("no CPU");

        map_on(Running::Ended, owner(), AT, no_map).expect_err("no CPU");
        unmap_on(Running::Ended, AT, LEN, no_unmap).expect("it went with the machine");

        for owned in [true, false] {
            let mut asked = None;
            let kvm = |range: HostRange, at| {
                asked = Some((range, at));
                Ok::<_, String>(())
            };
            let mapped = if owned { map_on(Running::Never, owner(), AT, kvm) } else { map_pages_on(Running::Never, host, AT, kvm) };
            mapped.expect("KVM's");
            assert_eq!(asked, Some((host, AT)));
        }
        assert_eq!(Arc::strong_count(&blob), 1, "KVM keeps no owner");
        let said = map_on(Running::Never, owner(), AT, |_, _| Err("full")).expect_err("refused").to_string();
        assert_eq!(said, "KVM memory slot: full");
        let mut asked = None;
        unmap_on(Running::Never, AT, LEN, |at, len| {
            asked = Some((at, len));
            Ok::<_, String>(())
        })
        .expect("KVM's");
        assert_eq!(asked, Some((AT, LEN)));
    }
}
