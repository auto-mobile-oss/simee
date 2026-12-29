//! An x86 guest's time: each vCPU's time stamp counter and the timer its local APIC counts it with,
//! and the paravirtual clock (kvm-clock) the VM's vCPUs share.
use kvm_bindings::{KVM_MP_STATE_RUNNABLE, KVM_VCPU_TSC_CTRL, KVM_VCPU_TSC_OFFSET, KVMIO, Msrs};
use kvm_bindings::{kvm_clock_data, kvm_device_attr, kvm_msr_entry};
use vmm_sys_util::ioctl::ioctl_with_ref;

use crate::{Error, Result, Vcpu, Vm, kvm_err};

vmm_sys_util::ioctl_iow_nr!(KVM_SET_DEVICE_ATTR, KVMIO, 0xe1, kvm_device_attr);
vmm_sys_util::ioctl_iow_nr!(KVM_HAS_DEVICE_ATTR, KVMIO, 0xe3, kvm_device_attr);

/// The guest TSC at which the local APIC's timer fires; 0: not armed.
const MSR_IA32_TSC_DEADLINE: u32 = 0x6e0;

/// The local APIC's interrupt request register.
const LAPIC_IRR: usize = 0x200;

/// This host's time stamp counter, which a guest's is offset from.
pub fn host_tsc() -> u64 {
    // SAFETY: RDTSC reads a counter every x86_64 CPU has, and touches no memory.
    unsafe { core::arch::x86_64::_rdtsc() }
}

fn offset_attr(value: &u64) -> kvm_device_attr {
    kvm_device_attr { flags: 0, group: KVM_VCPU_TSC_CTRL, attr: u64::from(KVM_VCPU_TSC_OFFSET), addr: std::ptr::from_ref(value) as u64 }
}

impl Vcpu {
    /// The guest TSC's frequency, in kHz.
    pub fn tsc_khz(&self) -> Result<u32> {
        self.fd.get_tsc_khz().map_err(kvm_err("KVM_GET_TSC_KHZ"))
    }

    /// Whether [`Vcpu::set_tsc_offset`] works here (Linux 5.16).
    pub fn has_tsc_offset(&self) -> bool {
        let attr = offset_attr(&0);
        // SAFETY: a vCPU's file descriptor, and the kernel only reads `attr` itself.
        unsafe { ioctl_with_ref(&self.fd, KVM_HAS_DEVICE_ATTR(), &attr) == 0 }
    }

    /// The guest reads the host's TSC plus `offset` (wrapping) from its next run on. An armed
    /// deadline keeps firing when it would have: arm it again ([`Vcpu::set_tsc_deadline`]).
    pub fn set_tsc_offset(&self, offset: u64) -> Result<()> {
        let attr = offset_attr(&offset);
        // SAFETY: a vCPU's file descriptor; the kernel reads `attr` and the 8 bytes at its `addr`,
        // which is `offset`, alive until the call returns.
        match unsafe { ioctl_with_ref(&self.fd, KVM_SET_DEVICE_ATTR(), &attr) } {
            0 => Ok(()),
            _ => Err(kvm_err("KVM_SET_DEVICE_ATTR (the TSC offset)")(kvm_ioctls::Error::last())),
        }
    }

    /// The guest TSC the local APIC's timer is armed for, `None` when it isn't.
    pub fn tsc_deadline(&self) -> Result<Option<u64>> {
        let entry = kvm_msr_entry { index: MSR_IA32_TSC_DEADLINE, ..Default::default() };
        let mut msrs = Msrs::from_entries(&[entry]).map_err(|_| Error::Invalid("too many MSRs"))?;
        match self.fd.get_msrs(&mut msrs).map_err(kvm_err("KVM_GET_MSRS"))? {
            1 => Ok(Some(msrs.as_slice()[0].data).filter(|&at| at != 0)),
            _ => Err(Error::Unsupported("reading IA32_TSC_DEADLINE")),
        }
    }

    /// Arms the local APIC's timer for guest TSC `at`, now if that has passed, or disarms it. Does
    /// nothing while the guest runs the timer in another mode.
    pub fn set_tsc_deadline(&self, at: Option<u64>) -> Result<()> {
        let entry = kvm_msr_entry { index: MSR_IA32_TSC_DEADLINE, data: at.unwrap_or(0), ..Default::default() };
        let msrs = Msrs::from_entries(&[entry]).map_err(|_| Error::Invalid("too many MSRs"))?;
        match self.fd.set_msrs(&msrs).map_err(kvm_err("KVM_SET_MSRS"))? {
            1 => Ok(()),
            _ => Err(Error::Unsupported("writing IA32_TSC_DEADLINE")),
        }
    }

    /// Whether the vCPU waits in the kernel with nothing to do: halted, or not started by the guest
    /// yet, and no interrupt pending. A timer that fired as the vCPU was stopped has woken nothing yet:
    /// it is no longer armed, but its interrupt is pending.
    pub fn is_idle(&self) -> Result<bool> {
        if self.fd.get_mp_state().map_err(kvm_err("KVM_GET_MP_STATE"))?.mp_state == KVM_MP_STATE_RUNNABLE {
            return Ok(false);
        }
        let apic = self.fd.get_lapic().map_err(kvm_err("KVM_GET_LAPIC"))?;
        // The interrupt request register: 256 bits in the low 4 bytes of each of 8 registers.
        let requested = &apic.regs[LAPIC_IRR..LAPIC_IRR + 0x80];
        Ok(requested.chunks(0x10).all(|r| r[..4].iter().all(|&b| b == 0)))
    }

    /// Tells the guest its host stopped it for a while, so its lockup detectors start over. Nothing to
    /// tell a guest that hasn't set up kvm-clock.
    pub fn notify_paused(&self) {
        let _ = self.fd.kvmclock_ctrl();
    }
}

impl Vm {
    /// What kvm-clock reads now, in nanoseconds.
    pub fn clock_ns(&self) -> Result<u64> {
        Ok(self.fd.get_clock().map_err(kvm_err("KVM_GET_CLOCK"))?.clock)
    }

    /// Whether the guest can read kvm-clock from its TSC alone: the host's TSC is good for it and all vCPUs' agree.
    #[cfg(test)]
    pub(crate) fn clock_is_steady(&self) -> bool {
        self.fd.get_clock().expect("KVM_GET_CLOCK").flags & kvm_bindings::KVM_CLOCK_TSC_STABLE != 0
    }

    /// Has kvm-clock go on from `ns`. Each vCPU sees it at its next run.
    pub fn set_clock_ns(&self, ns: u64) -> Result<()> {
        self.fd.set_clock(&kvm_clock_data { clock: ns, ..Default::default() }).map_err(kvm_err("KVM_SET_CLOCK"))
    }
}
