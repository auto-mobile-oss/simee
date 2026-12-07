//! The CPUID and MSR policy: what the guest sees for the leaves and MSRs that exit to the VMM.
//! Pure functions, so `emu-vmm` can apply them itself or through [`Vcpu::apply_policy`](crate::Vcpu::apply_policy).
use crate::ApicMode;

/// The CPUID leaves [`cpuid_policy`] rewrites, and so the ones a default
/// [`Config`](crate::Config) makes exit. Leaf 1's defaults carry each vCPU's initial APIC ID in
/// `ebx`, so it exits rather than being set once in the partition's CPUID result list.
pub const CPUID_EXIT_LEAVES: &[u32] = &[1];

const LEAF1_EDX_APIC: u32 = 1 << 9;
const LEAF1_ECX_X2APIC: u32 = 1 << 21;
const LEAF1_ECX_HYPERVISOR: u32 = 1 << 31;

/// What `cpuid` answers (`eax`, `ebx`, `ecx`, `edx`) for `leaf`/`subleaf`, given the platform's
/// `default`: the platform's answer, except that leaf 1 says a hypervisor is present and offers
/// only the local APIC the partition emulates (no x2APIC unless [`ApicMode::X2Apic`], no APIC
/// at all with [`ApicMode::None`]), so the guest never switches to a mode nothing serves.
pub fn cpuid_policy(leaf: u32, subleaf: u32, default: [u32; 4], apic: ApicMode) -> [u32; 4] {
    let _ = subleaf;
    let mut r = default;
    if leaf == 1 {
        r[2] |= LEAF1_ECX_HYPERVISOR;
        if apic != ApicMode::X2Apic {
            r[2] &= !LEAF1_ECX_X2APIC;
        }
        if apic == ApicMode::None {
            r[3] &= !LEAF1_EDX_APIC;
        }
    }
    r
}

/// What `rdmsr` of an MSR the platform doesn't implement reads: 0, and a write is dropped (as
/// KVM's `ignore_msrs` and QEMU's WHPX accelerator do), so a kernel probing optional MSRs boots
/// rather than taking a `#GP`.
pub fn msr_read_policy(msr: u32) -> u64 {
    let _ = msr;
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_1_offers_only_the_emulated_apic() {
        let host = [0x000a_0655, 0x0100_0800, LEAF1_ECX_X2APIC | 1, LEAF1_EDX_APIC | 1];
        let x = cpuid_policy(1, 0, host, ApicMode::XApic);
        assert_eq!(x[2], LEAF1_ECX_HYPERVISOR | 1);
        assert_eq!(x[3], host[3]);
        assert_eq!((x[0], x[1]), (host[0], host[1]));
        assert_eq!(cpuid_policy(1, 0, host, ApicMode::X2Apic)[2], LEAF1_ECX_HYPERVISOR | LEAF1_ECX_X2APIC | 1);
        assert_eq!(cpuid_policy(1, 0, host, ApicMode::None)[3], 1);
        assert_eq!(cpuid_policy(7, 0, host, ApicMode::XApic), host);
    }

    #[test]
    fn unimplemented_msrs_read_zero() {
        assert_eq!(msr_read_policy(0x1a0), 0);
    }
}
