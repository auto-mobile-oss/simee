//! What `cpuid` tells the guest: the host's list as KVM reports it (`KVM_GET_SUPPORTED_CPUID`),
//! edited for one vCPU of a machine with one package of `cpus` single-threaded cores. Pure, so it
//! is tested without `/dev/kvm`.
//!
//! KVM answers with the *host's* topology, read on whichever CPU ran the ioctl, so every leaf that
//! carries an APIC ID or a count is rewritten here to agree with the MADT (APIC IDs `0..cpus`).
//! A guest that sees them disagree puts CPUs in packages that don't exist.

/// One `cpuid` answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuidLeaf {
    pub leaf: u32,
    pub subleaf: u32,
    /// The answer depends on `ecx` (`KVM_CPUID_FLAG_SIGNIFICANT_INDEX`).
    pub indexed: bool,
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

const LEAF1_ECX_X2APIC: u32 = 1 << 21;
const LEAF1_ECX_TSC_DEADLINE: u32 = 1 << 24;
const LEAF1_ECX_HYPERVISOR: u32 = 1 << 31;
const LEAF1_EDX_HTT: u32 = 1 << 28;
/// Leaves that describe a topology this machine doesn't have: V2 extended topology (Intel's 0x1f,
/// AMD's 0x80000026). A guest that finds neither reads 0xb, which says the same in fewer levels.
const DROPPED: [u32; 2] = [0x1f, 0x8000_0026];

/// The leaves vCPU `cpu` of `cpus` sees, from the `host`'s. `tsc_deadline`: KVM emulates the local
/// APIC timer's deadline mode, which it reports as a capability rather than in the list.
pub fn for_vcpu(host: &[CpuidLeaf], cpu: u32, cpus: u32, tsc_deadline: bool) -> Vec<CpuidLeaf> {
    let max_basic = host.iter().find(|l| l.leaf == 0).map_or(0, |l| l.eax);
    // Bits of an APIC ID that number the cores of the package.
    let core_bits = cpus.max(1).next_power_of_two().trailing_zeros();
    let ids = 1u32 << core_bits;
    let mut out: Vec<CpuidLeaf> = host.iter().filter(|l| l.leaf != 0xb && !DROPPED.contains(&l.leaf)).copied().collect();
    for l in &mut out {
        match l.leaf {
            1 => {
                // Initial APIC ID, and how many IDs the package reserves.
                l.ebx = (l.ebx & 0xffff) | (cpu << 24) | (ids.min(255) << 16);
                l.ecx |= LEAF1_ECX_HYPERVISOR | LEAF1_ECX_X2APIC;
                l.ecx = if tsc_deadline { l.ecx | LEAF1_ECX_TSC_DEADLINE } else { l.ecx & !LEAF1_ECX_TSC_DEADLINE };
                l.edx = if cpus > 1 { l.edx | LEAF1_EDX_HTT } else { l.edx & !LEAF1_EDX_HTT };
            }
            // Intel's caches. A null entry (type 0) ends the list and has no counts.
            4 if l.eax & 0x1f != 0 => l.eax = (l.eax & 0x3fff) | (sharers(l.eax, ids) << 14) | ((ids - 1).min(63) << 26),
            // AMD's core count and the APIC ID bits that number them.
            0x8000_0008 => l.ecx = (l.ecx & !0xf0ff) | (cpus - 1).min(255) | (core_bits << 12),
            // AMD's caches, in Intel's format without the core count.
            0x8000_001d if l.eax & 0x1f != 0 => l.eax = (l.eax & !(0xfff << 14)) | (sharers(l.eax, ids) << 14),
            // AMD's extended APIC ID, core ID with one thread per core, and one node.
            0x8000_001e => (l.eax, l.ebx, l.ecx) = (cpu, cpu & 0xff, 0),
            _ => {}
        }
    }
    // The extended topology: one thread per core, `cpus` cores, then the end of the list. Every
    // level carries this CPU's x2APIC ID.
    if max_basic >= 0xb {
        let level = |subleaf, eax, ebx, ecx| CpuidLeaf { leaf: 0xb, subleaf, indexed: true, eax, ebx, ecx, edx: cpu };
        out.extend([level(0, 0, 1, 1 << 8), level(1, core_bits, cpus, (2 << 8) | 1), level(2, 0, 0, 2)]);
    }
    out
}

/// The guest-physical address bits `host` offers: leaf 0x80000008's guest count where KVM gives one
/// (its page tables reach fewer addresses than the CPU's), else the CPU's own. 36, which every
/// x86_64 CPU has, when the list doesn't say.
pub fn guest_phys_bits(host: &[CpuidLeaf]) -> u8 {
    let eax = host.iter().find(|l| l.leaf == 0x8000_0008).map_or(0, |l| l.eax);
    let (cpu, guest) = (eax as u8, (eax >> 16) as u8);
    match if guest == 0 { cpu } else { guest.min(cpu) } {
        0 => 36,
        bits => bits,
    }
}

/// How many APIC IDs, less one, share the cache whose `eax` this is: the package's for a level 3
/// cache, one core's for the others.
fn sharers(eax: u32, ids: u32) -> u32 {
    let level = (eax >> 5) & 7;
    if level >= 3 { (ids - 1).min(0xfff) } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_address_bits_are_the_guests_count_when_there_is_one() {
        let leaf = |eax| [CpuidLeaf { leaf: 0x8000_0008, eax, ..CpuidLeaf::default() }];
        assert_eq!(guest_phys_bits(&leaf(0x3027)), 39);
        assert_eq!(guest_phys_bits(&leaf(0x30_3034)), 48, "52 bits, 48 through 4-level nested tables");
        assert_eq!(guest_phys_bits(&leaf(0x3000)), 36);
        assert_eq!(guest_phys_bits(&[]), 36);
    }

    /// A host whose topology is nothing like the guest's: 32 threads, this CPU's APIC ID 0x1d.
    fn host() -> Vec<CpuidLeaf> {
        let l = |leaf, subleaf, indexed, eax, ebx, ecx, edx| CpuidLeaf { leaf, subleaf, indexed, eax, ebx, ecx, edx };
        vec![
            l(0, 0, false, 0x1f, 0x756e_6547, 0x6c65_746e, 0x4965_6e69),
            l(1, 0, false, 0x000c_06f2, 0x1d20_0800, 1 << 20, LEAF1_EDX_HTT | 1),
            l(4, 0, true, 0xfc00_4121, 0x02c0_003f, 0x3f, 0),
            l(4, 2, true, 0xfc00_4143, 0x03c0_003f, 0x7ff, 0),
            l(4, 3, true, 0xfc0f_c163, 0x04c0_003f, 0x1_bfff, 4),
            l(4, 4, true, 0, 0, 0, 0),
            l(7, 0, true, 2, 0xf1bf_27eb, 0x1b41_5f6e, 0xbc01_4410),
            l(0xb, 0, true, 1, 2, 0x100, 0x1d),
            l(0xb, 1, true, 7, 0x20, 0x201, 0x1d),
            l(0x1f, 0, true, 1, 2, 0x100, 0x1d),
            l(0x8000_0000, 0, false, 0x8000_0026, 0, 0, 0),
            l(0x8000_0008, 0, false, 0x3934, 0, 0x501f, 0),
            l(0x8000_001d, 0, true, 0x4121, 0, 0, 0),
            l(0x8000_001d, 3, true, 0x3c163, 0, 0, 0),
            l(0x8000_001e, 0, false, 0x1d, 0x10e, 0x100, 0),
            l(0x8000_0026, 0, true, 1, 2, 0x100, 0x1d),
        ]
    }

    fn at(v: &[CpuidLeaf], leaf: u32, subleaf: u32) -> CpuidLeaf {
        let mut found = v.iter().filter(|l| l.leaf == leaf && l.subleaf == subleaf);
        let l = *found.next().unwrap_or_else(|| panic!("no leaf {leaf:#x}.{subleaf}"));
        assert!(found.next().is_none(), "leaf {leaf:#x}.{subleaf} twice");
        l
    }

    #[test]
    fn every_leaf_with_an_apic_id_says_this_vcpus() {
        for cpus in [1, 2, 3, 4, 8, 200] {
            for cpu in 0..cpus {
                let v = for_vcpu(&host(), cpu, cpus, true);
                assert_eq!(at(&v, 1, 0).ebx >> 24, cpu);
                for level in 0..3 {
                    assert_eq!(at(&v, 0xb, level).edx, cpu, "level {level}");
                }
                assert_eq!((at(&v, 0x8000_001e, 0).eax, at(&v, 0x8000_001e, 0).ebx), (cpu, cpu & 0xff));
                assert!(v.iter().all(|l| !DROPPED.contains(&l.leaf)), "the host's other topology leaves are gone");
            }
        }
    }

    /// What Linux computes from leaf 0xb: the package is the APIC ID without the core bits, and
    /// every CPU must land in package 0 with a core ID of its own.
    #[test]
    fn the_guest_finds_one_package_of_single_threaded_cores() {
        for cpus in [1, 2, 3, 4, 6, 8, 200] {
            let mut cores = Vec::new();
            for cpu in 0..cpus {
                let v = for_vcpu(&host(), cpu, cpus, true);
                let (smt, core) = (at(&v, 0xb, 0), at(&v, 0xb, 1));
                assert_eq!((smt.eax, smt.ebx, smt.ecx), (0, 1, 0x100), "one thread");
                assert_eq!((core.ebx, core.ecx), (cpus, 0x201));
                assert_eq!(core.edx >> core.eax, 0, "package 0");
                assert_eq!(at(&v, 0xb, 2).ebx, 0, "the list ends");
                cores.push(core.edx & ((1 << core.eax) - 1));
                let amd = at(&v, 0x8000_0008, 0).ecx;
                assert_eq!((amd & 0xff, amd >> 12 & 0xf), (cpus - 1, core.eax));
            }
            assert_eq!(cores, (0..cpus).collect::<Vec<_>>());
        }
    }

    #[test]
    fn only_the_last_level_cache_is_shared() {
        let v = for_vcpu(&host(), 1, 4, true);
        let threads = |l: CpuidLeaf| (l.eax >> 14 & 0xfff) + 1;
        assert_eq!([threads(at(&v, 4, 0)), threads(at(&v, 4, 2)), threads(at(&v, 4, 3))], [1, 1, 4]);
        assert_eq!(at(&v, 4, 0).eax >> 26, 3, "4 cores in the package");
        assert_eq!(at(&v, 4, 3).eax & 0x3fff, 0xfc0f_c163 & 0x3fff, "the cache's type and level stay");
        assert_eq!(at(&v, 4, 4).eax, 0, "the null entry still ends the list");
        assert_eq!([threads(at(&v, 0x8000_001d, 0)), threads(at(&v, 0x8000_001d, 3))], [1, 4]);
    }

    #[test]
    fn the_hypervisor_bits_are_set_and_other_leaves_are_the_hosts() {
        let v = for_vcpu(&host(), 0, 1, true);
        let one = at(&v, 1, 0);
        assert_eq!(one.ecx, 1 << 20 | LEAF1_ECX_HYPERVISOR | LEAF1_ECX_X2APIC | LEAF1_ECX_TSC_DEADLINE);
        assert_eq!(one.edx, 1, "one CPU has no HTT");
        assert_eq!(one.ebx & 0xffff, 0x0800, "CLFLUSH size stays");
        assert_eq!(at(&for_vcpu(&host(), 0, 2, false), 1, 0).ecx & LEAF1_ECX_TSC_DEADLINE, 0);
        assert_eq!(at(&v, 7, 0), at(&host(), 7, 0));
        // A host without leaf 0xb isn't given one past its maximum.
        let mut old = host();
        old[0].eax = 0xa;
        assert!(for_vcpu(&old, 0, 2, true).iter().all(|l| l.leaf != 0xb));
    }
}
