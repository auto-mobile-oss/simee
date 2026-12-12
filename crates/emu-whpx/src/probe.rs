//! What `doctor` and setup read about the platform (#3671), all without elevation: whether the
//! DLLs load, whether the hypervisor runs (the platform's answer, else CPUID's hypervisor bit), a
//! one-processor partition created and deleted, firmware virtualization, and whether Windows is
//! waiting for a restart. `sim_core::whpx::classify` turns it into one of four states.

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW};
use windows_sys::Win32::System::Threading::{IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED};
use windows_sys::core::w;

use crate::{Api, ApicMode, Partition, hypervisor_present};

/// What the probe read; `None` is "couldn't tell".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    /// The platform's DLLs loaded with every entry point this crate calls.
    pub platform_loads: bool,
    /// A hypervisor runs.
    pub hypervisor_present: Option<bool>,
    /// A partition was created, set up and deleted; `Err` is why not. `None`: not tried.
    pub partition: Option<Result<(), String>>,
    /// `IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED)`, which reads false under any running
    /// hypervisor.
    pub firmware_virtualization: Option<bool>,
    /// Component Based Servicing's `RebootPending` key exists.
    pub restart_pending: bool,
}

/// Reads the host. Creating the partition takes a few milliseconds and leaves nothing behind.
pub fn probe() -> Probe {
    let platform_loads = Api::get().is_ok();
    let hypervisor = if platform_loads { hypervisor_present().ok() } else { cpuid_hypervisor() };
    let partition =
        (platform_loads && hypervisor == Some(true)).then(|| Partition::new(1, ApicMode::None).map(drop).map_err(|e| e.to_string()));
    // SAFETY: a documented processor feature constant; the call reads no memory of ours.
    let firmware = unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) } != 0;
    Probe {
        platform_loads,
        hypervisor_present: hypervisor,
        partition,
        firmware_virtualization: Some(firmware),
        restart_pending: reboot_pending(),
    }
}

/// CPUID leaf 1, ECX bit 31: a hypervisor runs underneath (Hyper-V, or virtualization-based
/// security, without this feature). `None` off x86_64.
fn cpuid_hypervisor() -> Option<bool> {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: CPUID leaf 1 exists on every x86_64 processor; the instruction has no other effect.
        #[allow(unused_unsafe)]
        let leaf = unsafe { std::arch::x86_64::__cpuid(1) };
        Some(leaf.ecx & (1 << 31) != 0)
    }
    #[cfg(not(target_arch = "x86_64"))]
    None
}

/// Whether `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending`
/// exists: Windows set it when a feature (or an update) waits for a restart. Users may read it.
fn reboot_pending() -> bool {
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: a predefined root key, a NUL-terminated wide literal and a valid out-pointer.
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending"),
            0,
            KEY_READ,
            &mut key,
        )
    };
    if rc != ERROR_SUCCESS {
        return false;
    }
    // SAFETY: `key` was opened above and is closed once.
    unsafe { RegCloseKey(key) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On any Windows host the probe answers, and agrees with [`crate::available`]: a host that
    /// can run a guest created the partition.
    #[test]
    fn the_probe_agrees_with_available() {
        let _one = crate::tests::one_partition();
        let p = probe();
        println!("whpx probe: {p:?}");
        if crate::available().is_ok() {
            assert!(p.platform_loads && p.hypervisor_present == Some(true), "{p:?}");
            assert_eq!(p.partition, Some(Ok(())), "{p:?}");
        } else {
            assert_ne!(p.partition, Some(Ok(())), "{p:?}");
        }
    }
}
