//! The guest's CPUID and the decoder's model say the same: an instruction the guest is told it has isn't
//! #UD, and one it isn't told of is. Here because this is the first crate that sees both.

use emu_x86cpu::CpuModel;
use emu_x86dec::{Feature as F, Model};

const EAX: usize = 0;
const EBX: usize = 1;
const ECX: usize = 2;
const EDX: usize = 3;
const EXT: u32 = 0x8000_0001;

/// Features with a CPUID bit: the leaf, its register, the bit (SDM 2A, CPUID; APM 3, appendix E).
const BITS: &[(F, u32, usize, u32)] = &[
    (F::FPU, 1, EDX, 0),
    (F::TSC, 1, EDX, 4),
    (F::MSR, 1, EDX, 5),
    (F::CX8, 1, EDX, 8),
    (F::SEP, 1, EDX, 11),
    (F::CMOV, 1, EDX, 15),
    (F::CLFSH, 1, EDX, 19),
    (F::MMX, 1, EDX, 23),
    (F::FXSR, 1, EDX, 24),
    (F::SSE, 1, EDX, 25),
    (F::SSE2, 1, EDX, 26),
    (F::SSE3, 1, ECX, 0),
    (F::PCLMULQDQ, 1, ECX, 1),
    (F::MONITOR, 1, ECX, 3),
    (F::VMX, 1, ECX, 5),
    (F::SMX, 1, ECX, 6),
    (F::SSSE3, 1, ECX, 9),
    (F::FMA, 1, ECX, 12),
    (F::CMPXCHG16B, 1, ECX, 13),
    (F::SSE4_1, 1, ECX, 19),
    (F::SSE4_2, 1, ECX, 20),
    (F::MOVBE, 1, ECX, 22),
    (F::POPCNT, 1, ECX, 23),
    (F::AES, 1, ECX, 25),
    (F::XSAVE, 1, ECX, 26),
    (F::AVX, 1, ECX, 28),
    (F::F16C, 1, ECX, 29),
    (F::RDRAND, 1, ECX, 30),
    (F::FSGSBASE, 7, EBX, 0),
    (F::BMI1, 7, EBX, 3),
    (F::AVX2, 7, EBX, 5),
    (F::BMI2, 7, EBX, 8),
    (F::INVPCID, 7, EBX, 10),
    (F::RTM, 7, EBX, 11),
    (F::RDSEED, 7, EBX, 18),
    (F::ADX, 7, EBX, 19),
    (F::SMAP, 7, EBX, 20),
    (F::CLFLUSHOPT, 7, EBX, 23),
    (F::CLWB, 7, EBX, 24),
    (F::SHA, 7, EBX, 29),
    (F::CET_SS, 7, ECX, 7),
    (F::GFNI, 7, ECX, 8),
    (F::RDPID, 7, ECX, 22),
    (F::CLDEMOTE, 7, ECX, 25),
    (F::MOVDIRI, 7, ECX, 27),
    (F::MOVDIR64B, 7, ECX, 28),
    (F::SERIALIZE, 7, EDX, 14),
    (F::CET_IBT, 7, EDX, 20),
    (F::LZCNT, EXT, ECX, 5),
    (F::SSE4A, EXT, ECX, 6),
    (F::PREFETCHW, EXT, ECX, 8),
    (F::SYSCALL, EXT, EDX, 11),
    (F::RDTSCP, EXT, EDX, 27),
    (F::X64, EXT, EDX, 29),
];

/// What the decoder's model has that no CPUID bit announces: every CPU with 64-bit mode has it.
const WITHOUT_A_BIT: &[F] = &[
    F::INTEL8086,
    F::INTEL186,
    F::INTEL286,
    F::INTEL386,
    F::INTEL486,
    F::CPUID,
    F::RDPMC,
    F::PAUSE,
    F::MULTIBYTENOP,
    F::SMM,
    F::FPU287,
    F::FPU387,
];

/// What CPUID announces that adds no instruction, or none the decoder has a feature for, by leaf and register.
const WITHOUT_AN_INSTRUCTION: &[(u32, usize, u32)] = &[
    // The signature, then CLFLUSH's size and the APIC ID.
    (1, EAX, u32::MAX),
    (1, EBX, u32::MAX),
    // DE, PSE, PAE, APIC, PGE, PAT.
    (1, EDX, 1 << 2 | 1 << 3 | 1 << 6 | 1 << 9 | 1 << 13 | 1 << 16),
    // PCID, x2APIC, TSC deadline, a hypervisor.
    (1, ECX, 1 << 17 | 1 << 21 | 1 << 24 | 1 << 31),
    // SMEP, ERMS.
    (7, EBX, 1 << 7 | 1 << 9),
    // FSRM, IBRS and IBPB, IA32_ARCH_CAPABILITIES.
    (7, EDX, 1 << 4 | 1 << 26 | 1 << 29),
    // LAHF and SAHF, which the decoder takes as the 8086's.
    (EXT, ECX, 1 << 0),
    // NX, 1 GiB pages.
    (EXT, EDX, 1 << 20 | 1 << 26),
];

/// What the decoder decodes beside what CPUID says, on a host without SHA, AES and PCLMULQDQ, on one with them, on one with
/// RDRAND, on one with RDSEED, and on one with all.
fn models() -> [(Model, CpuModel); 5] {
    let plain = CpuModel::android(39, None);
    [
        (Model::ANDROID, plain.clone()),
        (Model::ANDROID_SHA_AES, plain.clone().with_sha_aes()),
        (Model::ANDROID.with(&[F::RDRAND]), plain.clone().with_rdrand()),
        (Model::ANDROID.with(&[F::RDSEED]), plain.clone().with_rdseed()),
        (Model::ANDROID_ALL, plain.with_sha_aes().with_rdrand().with_rdseed()),
    ]
}

#[test]
fn an_instruction_is_decoded_when_cpuid_offers_it_and_only_then() {
    for (model, cpu) in models() {
        for &(feature, leaf, reg, bit) in BITS {
            let told = cpu.cpuid(leaf, 0, 0, 1)[reg] >> bit & 1 != 0;
            assert_eq!(model.has(feature), told, "{feature:?}: CPUID says {told}");
        }
    }
}

#[test]
fn sha_aes_and_pclmulqdq_are_offered_together_or_not_at_all() {
    let offered = models().map(|(model, _)| [F::SHA, F::AES, F::PCLMULQDQ].map(|f| model.has(f)));
    assert!(offered.iter().all(|[sha, aes, clmul]| sha == aes && aes == clmul));
    assert!(offered.contains(&[true; 3]) && offered.contains(&[false; 3]));
}

#[test]
fn no_feature_is_in_one_list_alone() {
    let has_bit = |f| BITS.iter().any(|b| b.0 == f);
    for (model, cpu) in models() {
        for f in F::values().filter(|f| model.has(*f)) {
            assert!(has_bit(f) != WITHOUT_A_BIT.contains(&f), "{f:?} is decoded: name its CPUID bit, or say it has none");
        }
        for leaf in [1, 7, EXT] {
            for (reg, told) in cpu.cpuid(leaf, 0, 0, 1).into_iter().enumerate() {
                let named = BITS.iter().filter(|b| (b.1, b.2) == (leaf, reg)).fold(0, |all, b| all | 1 << b.3);
                let other = WITHOUT_AN_INSTRUCTION.iter().filter(|w| (w.0, w.1) == (leaf, reg)).fold(0, |all, w| all | w.2);
                assert_eq!(told & !(named | other), 0, "leaf {leaf:x}, register {reg}: a bit no list has");
            }
        }
    }
}
