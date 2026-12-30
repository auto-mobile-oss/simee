//! The CPU the guest reads with CPUID: x86-64-v2 and what the design's section 6 adds, in one table.
//!
//! What the table offers, some piece of the translator has to do. What it leaves out is as deliberate:
//! the test `nothing_else_is_offered` has every feature bit. Left out besides the design's list are
//! MTRRs and machine checks (memory types mean nothing here, no machine check is ever raised, and each
//! needs a family of MSRs), virtual-8086 extensions, and the instructions no guest was seen to need
//! or gain from. PCLMULQDQ comes with AES, because a kernel that is told of AES may use it unasked: see
//! [`CpuModel::with_sha_aes`].
//!
//! The vendor is Intel's because the local APIC that goes with this CPU is: TSC-deadline mode is
//! Intel's alone. The family is 6 and the model 255, the highest there is, so that no guest takes it
//! for a CPU with an erratum, a timer or performance counters of its own.
//!
//! The bits are those of SDM 2A, CPUID, "Information Returned by CPUID Instruction".

use crate::{cr4, efer};

/// The CPUID answers and the instructions that go with them.
#[derive(Clone, Debug)]
pub struct CpuModel {
    /// The answers that don't depend on the host or the vCPU; [`CpuModel::cpuid`] fills in the rest.
    pub leaves: &'static [Leaf],
    /// MAXPHYADDR.
    pub physical_bits: u8,
    /// The guest's TSC frequency when it counts at a constant rate in every state. `None` when it
    /// doesn't: the guest is then told neither a frequency nor that the TSC is invariant. It may still take the
    /// TSC for a constant clock from the family and model (SDM 3B, "Time-Stamp Counter"), so on such a host
    /// `rdtsc` has to answer from a clock that is.
    pub tsc_hz: Option<u64>,
    /// The SHA and AES instructions, and PCLMULQDQ with them, are offered: see [`CpuModel::with_sha_aes`].
    pub sha_aes: bool,
    /// The RDRAND instruction is offered: see [`CpuModel::with_rdrand`].
    pub rdrand: bool,
    /// The RDSEED instruction is offered: see [`CpuModel::with_rdseed`].
    pub rdseed: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Leaf {
    pub leaf: u32,
    /// `None` when the answer doesn't depend on ECX.
    pub subleaf: Option<u32>,
    /// EAX, EBX, ECX, EDX.
    pub out: [u32; 4],
}

/// The frequency of the core crystal clock in leaf 15H. The local APIC timer has to count at it, before
/// its divider, whenever the guest is told a TSC frequency (SDM 13.5.4).
pub const CRYSTAL_HZ: u32 = 1_000_000;
/// Leaf 15H's denominator, which gives the TSC's frequency in steps of 2 kHz. A guest that multiplies
/// the crystal's kHz by the numerator before it divides stays within 32 bits up to 8.5 GHz.
const TSC_DENOMINATOR: u32 = 500;

/// Leaf 1's EAX, and EDX after RESET: family 6, model 255, stepping 0.
pub const SIGNATURE: u32 = 0xf << 16 | 6 << 8 | 0xf << 4;

const MAX_BASIC: u32 = 0x16;
const MAX_EXTENDED: u32 = 0x8000_0008;

const EAX: usize = 0;
const EBX: usize = 1;
const ECX: usize = 2;
const EDX: usize = 3;

// Leaf 1, ECX.
const SSE3: u32 = 1 << 0;
const PCLMULQDQ: u32 = 1 << 1;
const SSSE3: u32 = 1 << 9;
const CMPXCHG16B: u32 = 1 << 13;
const PCID: u32 = 1 << 17;
const SSE4_1: u32 = 1 << 19;
const SSE4_2: u32 = 1 << 20;
const X2APIC: u32 = 1 << 21;
const POPCNT: u32 = 1 << 23;
const TSC_DEADLINE: u32 = 1 << 24;
const AES: u32 = 1 << 25;
const RDRAND: u32 = 1 << 30;
/// Always 0 in Intel's own CPUs; hypervisors set it by convention, as emu does on KVM. Leaf 40000000H
/// names none.
const HYPERVISOR: u32 = 1 << 31;

// Leaf 1, EDX.
const FPU: u32 = 1 << 0;
const DE: u32 = 1 << 2;
const PSE: u32 = 1 << 3;
const TSC: u32 = 1 << 4;
const MSR: u32 = 1 << 5;
const PAE: u32 = 1 << 6;
const CX8: u32 = 1 << 8;
const APIC: u32 = 1 << 9;
const SEP: u32 = 1 << 11;
const PGE: u32 = 1 << 13;
const CMOV: u32 = 1 << 15;
const PAT: u32 = 1 << 16;
const CLFSH: u32 = 1 << 19;
const MMX: u32 = 1 << 23;
const FXSR: u32 = 1 << 24;
const SSE: u32 = 1 << 25;
const SSE2: u32 = 1 << 26;
/// More than one APIC ID in the package.
const HTT: u32 = 1 << 28;

// Leaf 7, EBX.
const FSGSBASE: u32 = 1 << 0;
const SMEP: u32 = 1 << 7;
const ERMS: u32 = 1 << 9;
const INVPCID: u32 = 1 << 10;
const RDSEED: u32 = 1 << 18;
const SMAP: u32 = 1 << 20;
const SHA: u32 = 1 << 29;

// Leaf 7, EDX.
const FSRM: u32 = 1 << 4;
const IBRS_IBPB: u32 = 1 << 26;
const ARCH_CAPABILITIES: u32 = 1 << 29;

// Leaf 80000001H, ECX and then EDX.
const LAHF_SAHF: u32 = 1 << 0;
const SYSCALL: u32 = 1 << 11;
const NX: u32 = 1 << 20;
const GIB_PAGES: u32 = 1 << 26;
const RDTSCP: u32 = 1 << 27;
const LONG_MODE: u32 = 1 << 29;

// Leaf 80000007H, EDX.
const INVARIANT_TSC: u32 = 1 << 8;

const fn leaf(leaf: u32, out: [u32; 4]) -> Leaf {
    Leaf { leaf, subleaf: None, out }
}

const fn sub(leaf: u32, subleaf: u32, out: [u32; 4]) -> Leaf {
    Leaf { leaf, subleaf: Some(subleaf), out }
}

/// A leaf 4 entry: a cache with 64-byte lines. `kind` is 1 for data, 2 for code, 3 for both.
const fn cache(subleaf: u32, kind: u32, level: u32, ways: u32, sets: u32) -> Leaf {
    let self_initializing = 1 << 8;
    sub(4, subleaf, [kind | level << 5 | self_initializing, 63 | (ways - 1) << 22, sets - 1, 0])
}

/// 16 bytes of the brand string in a leaf's registers.
const fn brand(part: usize) -> [u32; 4] {
    const TEXT: &[u8] = b"simee virtual x86-64 CPU";
    let mut out = [0; 4];
    let mut i = 0;
    while i < 16 {
        let at = part * 16 + i;
        if at < TEXT.len() {
            out[i / 4] |= (TEXT[at] as u32) << (i % 4 * 8);
        }
        i += 1;
    }
    out
}

const ANDROID: &[Leaf] = &[
    // "GenuineIntel", in EBX, EDX, ECX.
    leaf(0, [MAX_BASIC, 0x756e_6547, 0x6c65_746e, 0x4965_6e69]),
    leaf(
        1,
        [
            SIGNATURE,
            // CLFLUSH works on 8 times 8 bytes.
            8 << 8,
            SSE3 | SSSE3 | CMPXCHG16B | PCID | SSE4_1 | SSE4_2 | X2APIC | POPCNT | TSC_DEADLINE | HYPERVISOR,
            FPU | DE | PSE | TSC | MSR | PAE | CX8 | APIC | SEP | PGE | CMOV | PAT | CLFSH | MMX | FXSR | SSE | SSE2,
        ],
    ),
    // One descriptor, FFH: leaf 4 has the caches. AL is 01H.
    leaf(2, [0xff01, 0, 0, 0]),
    // The caches of no CPU in particular, for guests that size their copies by them: 32 KiB for data
    // and for code, 1 MiB for a core, 16 MiB for the package.
    cache(0, 1, 1, 8, 64),
    cache(1, 2, 1, 8, 64),
    cache(2, 3, 2, 16, 1024),
    cache(3, 3, 3, 16, 16384),
    // ARAT: the local APIC's timer never stops.
    leaf(6, [1 << 2, 0, 0, 0]),
    sub(7, 0, [0, FSGSBASE | SMEP | ERMS | INVPCID | SMAP, 0, FSRM | IBRS_IBPB | ARCH_CAPABILITIES]),
    // 0AH, performance counters, and 0DH, XSAVE, answer 0: there are none.
    leaf(0x8000_0000, [MAX_EXTENDED, 0, 0, 0]),
    leaf(0x8000_0001, [0, 0, LAHF_SAHF, SYSCALL | NX | GIB_PAGES | RDTSCP | LONG_MODE]),
    leaf(0x8000_0002, brand(0)),
    leaf(0x8000_0003, brand(1)),
    leaf(0x8000_0004, brand(2)),
    // Leaf 4's second level again: 1,024 KiB, 16 ways, 64-byte lines.
    leaf(0x8000_0006, [0, 0, 1024 << 16 | 8 << 12 | 64, 0]),
];

/// CR4's bits with the leaf that offers each (SDM 2.5.1): the leaf, its register, the bit there.
const CR4_BITS: [(u64, u32, usize, u32); 11] = [
    (cr4::TSD, 1, EDX, TSC),
    (cr4::DE, 1, EDX, DE),
    (cr4::PSE, 1, EDX, PSE),
    (cr4::PAE, 1, EDX, PAE),
    (cr4::PGE, 1, EDX, PGE),
    (cr4::OSFXSR, 1, EDX, FXSR),
    (cr4::OSXMMEXCPT, 1, EDX, SSE),
    (cr4::FSGSBASE, 7, EBX, FSGSBASE),
    (cr4::PCIDE, 1, ECX, PCID),
    (cr4::SMEP, 7, EBX, SMEP),
    (cr4::SMAP, 7, EBX, SMAP),
];

impl CpuModel {
    /// The CPU for an Android x86_64 guest. `physical_bits` is held to 36 to 52, what x86-64 CPUs have.
    pub fn android(physical_bits: u8, tsc_hz: Option<u64>) -> CpuModel {
        CpuModel { leaves: ANDROID, physical_bits: physical_bits.clamp(36, 52), tsc_hz, sha_aes: false, rdrand: false, rdseed: false }
    }

    /// Offers the SHA, AES and PCLMULQDQ instructions too. PCLMULQDQ is AES-GCM's other half: Linux 4.14, API 29's
    /// kernel, uses it whenever there is AES and dies of #UD without it (#6112). For a host that has all three: Android hashes and decrypts so much
    /// when it boots that without them it runs twice the instructions (docs/research/x86-coverage.md), and
    /// emulating them would cost more than the guest's own code for a CPU without them. The decoder's model is then
    /// `Model::ANDROID_SHA_AES`.
    #[must_use]
    pub fn with_sha_aes(self) -> CpuModel {
        CpuModel { sha_aes: true, ..self }
    }

    /// Offers RDRAND too. For a host that has it, since the guest gets the host's numbers and never any other: without it
    /// or RDSEED a kernel gathers randomness from the timing of interrupts, and init waits for that. The decoder's model then has
    /// `Feature::RDRAND`.
    #[must_use]
    pub fn with_rdrand(self) -> CpuModel {
        CpuModel { rdrand: true, ..self }
    }

    /// Offers RDSEED too, for a host that has it. The decoder's model then has `Feature::RDSEED`.
    #[must_use]
    pub fn with_rdseed(self) -> CpuModel {
        CpuModel { rdseed: true, ..self }
    }

    /// EAX, EBX, ECX and EDX for vCPU `cpu` of `cpus`, whose APIC ID is its number: one package of
    /// single-threaded cores, as the MADT says. Up to 255 vCPUs.
    ///
    /// A leaf in range that isn't implemented reads 0, and one past either range reads as the last
    /// basic one does (SDM 2A, CPUID). 40000000H to 4FFFFFFFH, where a hypervisor would name itself,
    /// read 0.
    pub fn cpuid(&self, leaf: u32, subleaf: u32, cpu: u32, cpus: u32) -> [u32; 4] {
        let leaf = match leaf {
            0..=MAX_BASIC | 0x4000_0000..=0x4fff_ffff | 0x8000_0000..=MAX_EXTENDED => leaf,
            _ => MAX_BASIC,
        };
        let mut out = self.fixed(leaf, subleaf);
        // The bits of an APIC ID that number the package's cores, and how many IDs those make.
        let core_bits = cpus.max(1).next_power_of_two().trailing_zeros();
        let ids = 1u32 << core_bits;
        match leaf {
            1 => {
                out[EBX] |= ids.min(255) << 16 | (cpu & 0xff) << 24;
                if cpus > 1 {
                    out[EDX] |= HTT;
                }
            }
            // The IDs that share the cache, and the cores in the package, both less one. An entry of
            // type 0 ends the list.
            4 if out[EAX] & 0x1f != 0 => {
                let sharing = if out[EAX] >> 5 & 7 == 3 { ids } else { 1 };
                out[EAX] |= (sharing - 1).min(0xfff) << 14 | (ids - 1).min(63) << 26;
            }
            // The extended topology: one thread in a core, the package's cores, the end of the list.
            // Every answer has the subleaf and this CPU's x2APIC ID.
            0xb => {
                let (shift, count, kind) = match subleaf {
                    0 => (0, 1, 1),
                    1 => (core_bits, cpus.max(1), 2),
                    _ => (0, 0, 0),
                };
                out = [shift, count, subleaf & 0xff | kind << 8, cpu];
            }
            0x15 => {
                if let Some(hz) = self.tsc_hz {
                    let step = u64::from(CRYSTAL_HZ / TSC_DENOMINATOR);
                    out = [TSC_DENOMINATOR, rounded(hz, step), CRYSTAL_HZ, 0];
                }
            }
            // The base and the highest frequency, both the TSC's for want of better, and no bus.
            0x16 => {
                if let Some(hz) = self.tsc_hz {
                    let mhz = rounded(hz, 1_000_000).min(0xffff);
                    out = [mhz, mhz, 0, 0];
                }
            }
            0x8000_0007 if self.tsc_hz.is_some() => out[EDX] = INVARIANT_TSC,
            0x8000_0008 => out[EAX] = 48 << 8 | u32::from(self.physical_bits),
            _ => {}
        }
        out
    }

    /// The CR4 bits a guest may set; any other raises #GP. PCE has no CPUID bit (SDM 2.5.1).
    pub fn cr4_allowed(&self) -> u64 {
        let offered = CR4_BITS.iter().filter(|(_, leaf, reg, bit)| self.fixed(*leaf, 0)[*reg] & bit != 0);
        offered.fold(cr4::PCE, |all, (allowed, ..)| all | allowed)
    }

    /// The EFER bits a guest may write a 1 to; any other raises #GP. LMA is one: it is ignored.
    pub fn efer_allowed(&self) -> u64 {
        let features = self.fixed(0x8000_0001, 0)[EDX];
        let bits = [(efer::SCE, SYSCALL), (efer::LME | efer::LMA, LONG_MODE), (efer::NXE, NX)];
        bits.iter().filter(|(_, bit)| features & bit != 0).fold(0, |all, (allowed, _)| all | allowed)
    }

    /// Whether a page may be 1 GiB.
    pub fn huge_pages(&self) -> bool {
        self.fixed(0x8000_0001, 0)[EDX] & GIB_PAGES != 0
    }

    /// The table's answer; 0 for what isn't in it.
    fn fixed(&self, leaf: u32, subleaf: u32) -> [u32; 4] {
        let found = self.leaves.iter().find(|l| l.leaf == leaf && l.subleaf.is_none_or(|s| s == subleaf));
        let mut out = found.map_or([0; 4], |l| l.out);
        let offered = [
            (self.sha_aes, 1, ECX, AES | PCLMULQDQ),
            (self.sha_aes, 7, EBX, SHA),
            (self.rdrand, 1, ECX, RDRAND),
            (self.rdseed, 7, EBX, RDSEED),
        ];
        for (_, _, reg, bit) in offered.into_iter().filter(|&(has, of, ..)| has && of == leaf && (of != 7 || subleaf == 0)) {
            out[reg] |= bit;
        }
        out
    }
}

/// `value / by` to the nearest.
fn rounded(value: u64, by: u64) -> u32 {
    u32::try_from(value.saturating_add(by / 2) / by).unwrap_or(u32::MAX)
}
