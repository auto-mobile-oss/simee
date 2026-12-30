//! Memory mapped into a running x86 guest made ready before the guest uses it.
//!
//! A new memory slot is empty: the first access to each of its 4 KiB pages stops the vCPU while the
//! kernel finds the host's page and maps it. That is a microsecond or two on a plain host and near 30
//! in a VM of its own, so a guest that fills a 64 MiB buffer can wait half a second for nothing (#5591).
//! [`Vm::make_ready`] does the whole slot in one call, on the thread that mapped it.
//!
//! The kernel's call for that (`KVM_PRE_FAULT_MEMORY`, Linux 6.11) goes through a vCPU and waits until it
//! is out of the guest, so the VM has a spare one for it, which never runs.
//!
//! The guest gains by it only where KVM uses accessed bits in the second-level page tables ([`accessed_bits`]).
//! Without them KVM gives a page filled ahead no access, to see when the guest first uses it (Linux 7.0's
//! `mark_spte_for_access_track`), and the guest stops at each page all the same. There, and before Linux 6.11,
//! only larger pages save stops ([`large_pages_help`]).
use std::os::fd::AsRawFd as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use emu_hvf::HostRange;
use kvm_bindings::{
    KVM_CAP_DISABLE_QUIRKS2, KVM_CAP_PRE_FAULT_MEMORY, KVM_X86_QUIRK_SLOT_ZAP_ALL, KVMIO, kvm_enable_cap, kvm_pre_fault_memory,
};
use vmm_sys_util::ioctl::ioctl_with_mut_ref;

use crate::{Result, Vcpu, Vm, kvm_err};

vmm_sys_util::ioctl_iowr_nr!(KVM_PRE_FAULT_MEMORY, KVMIO, 0xd5, kvm_pre_fault_memory);

/// The spare vCPU's number, and so its APIC ID: one that fits 8 bits and that no guest is told of.
pub const SPARE_VCPU: u64 = 254;

/// The sizes worth it. Less costs the guest little, and all of a very large mapping would take memory
/// from the host that the guest may never use.
const SIZES: std::ops::RangeInclusive<usize> = 1 << 20..=256 << 20;

/// Whether KVM uses accessed bits in the guest's second-level page tables. AMD's always does. Intel CPUs have
/// them since Haswell (2013), but a hypervisor may keep them from the KVM inside its VM, as on some of GitHub's
/// machines (#5591). Yes where the kernel doesn't say: it is only a matter of speed.
pub(crate) fn accessed_bits() -> bool {
    std::fs::read_to_string("/sys/module/kvm_intel/parameters/eptad").map_or(true, |on| on.trim() != "N")
}

/// Whether a guest is better off with 2 MiB pages behind its graphics buffers: this host has KVM, and
/// [`Vm::make_ready`] does nothing for the guest here. It then stops once for each 2 MiB, not for each 4 KiB (#5900).
pub fn large_pages_help() -> bool {
    crate::open().is_ok_and(|k| k.kvm.check_extension_raw(KVM_CAP_PRE_FAULT_MEMORY.into()) <= 0 || !accessed_bits())
}

/// A VM's spare vCPU.
pub(crate) struct Spare {
    vcpu: Mutex<Vcpu>,
    /// This host's KVM can't, though it has the call: it has no second-level page tables to fill.
    off: AtomicBool,
}

impl Vm {
    /// Whether this kernel can fill a slot ahead of the guest, and the guest gains by it on this host.
    pub fn can_make_ready(&self) -> bool {
        self.fd.check_extension_raw(KVM_CAP_PRE_FAULT_MEMORY.into()) > 0 && accessed_bits()
    }

    /// Gives [`Vm::make_ready`] the vCPU it works through: number [`SPARE_VCPU`], with the guest's CPUID,
    /// since the kernel shares page tables only among vCPUs alike. It must never run.
    pub fn set_spare_vcpu(&self, vcpu: Vcpu) {
        let _ = self.spare.set(Spare { vcpu: Mutex::new(vcpu), off: AtomicBool::new(false) });
    }

    /// Moves the spare vCPU's TSC with the others' ([`Vcpu::set_tsc_offset`]): KVM keeps kvm-clock steady
    /// for the guest only while the TSCs of all its vCPUs agree.
    pub fn set_spare_tsc_offset(&self, offset: u64) -> Result<()> {
        self.spare.get().map_or(Ok(()), |s| s.vcpu.lock().unwrap_or_else(PoisonError::into_inner).set_tsc_offset(offset))
    }

    /// Fills the slot [`Vm::map_raw`] made of `host` at `gpa`, if there is a spare vCPU and the size is
    /// worth it. The pages it doesn't get to come as the guest touches them, as they would have.
    pub fn make_ready(&self, host: HostRange, gpa: u64) {
        let Some(spare) = self.spare.get().filter(|s| !s.off.load(Ordering::Relaxed)) else { return };
        if !SIZES.contains(&host.len()) {
            return;
        }
        // The host's own pages first, writable: KVM would map one that isn't there yet for reading only.
        // SAFETY: the range is a live host mapping (`map_raw`'s contract); this brings in its pages and
        // changes nothing in them.
        if unsafe { libc::madvise(host.as_ptr().cast(), host.len(), libc::MADV_POPULATE_WRITE) } != 0 {
            return;
        }
        let vcpu = spare.vcpu.lock().unwrap_or_else(PoisonError::into_inner);
        let mut range = kvm_pre_fault_memory { gpa, size: host.len() as u64, ..Default::default() };
        while range.size != 0 {
            // SAFETY: a vCPU's file descriptor; the kernel reads and writes `range` and nothing else of ours.
            if unsafe { ioctl_with_mut_ref(&vcpu.fd.as_raw_fd(), KVM_PRE_FAULT_MEMORY(), &mut range) } == 0 {
                continue; // All of it, or a part: `range` is what is left.
            }
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR | libc::EAGAIN) => {}
                Some(libc::EOPNOTSUPP) => return spare.off.store(true, Ordering::Relaxed),
                // Such as a slot that went meanwhile.
                _ => return,
            }
        }
    }

    /// Has KVM drop only a slot's own mappings when it goes. By default it drops all the guest has, RAM's
    /// too, and the guest stops again at each page it goes on using. False before Linux 6.12.
    pub fn keep_mappings_of_other_slots(&self) -> Result<bool> {
        let quirk = KVM_X86_QUIRK_SLOT_ZAP_ALL;
        let known = self.fd.check_extension_raw(KVM_CAP_DISABLE_QUIRKS2.into());
        if known <= 0 || known as u32 & quirk == 0 {
            return Ok(false);
        }
        let cap = kvm_enable_cap { cap: KVM_CAP_DISABLE_QUIRKS2, args: [quirk.into(), 0, 0, 0], ..Default::default() };
        self.fd.enable_cap(&cap).map_err(kvm_err("KVM_ENABLE_CAP(KVM_X86_QUIRK_SLOT_ZAP_ALL)"))?;
        Ok(true)
    }
}
