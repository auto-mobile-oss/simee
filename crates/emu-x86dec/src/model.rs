//! Which instructions the guest's CPU has: the CPUID features it is offered.

use iced_x86::DecoderOptions;

use crate::{Feature, Form};

/// A set of instruction-set features. What isn't in it, the guest's CPU doesn't have: [`crate::decode`]
/// answers as such a CPU would.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    /// One bit per [`Feature`], by its number.
    features: [u64; 4],
}

impl Model {
    /// The CPU to offer an Android x86_64 guest: x86-64-v2, which is the ABI's SSE4.2 and POPCNT, and
    /// what the kernel gains from (docs/design/x86-translator.md, section 6). No AVX, BMI, or CET.
    /// docs/research/x86-coverage.md has the boots behind it. The guest's CPUID has to say the same.
    pub const ANDROID: Self = Self::none().with(X86_64_V2).with(KERNEL);

    /// [`Model::ANDROID`] with the SHA, AES and PCLMULQDQ instructions, for a host that has them. An Android guest runs
    /// half the instructions in its first boot when it is offered SHA and AES, and an old kernel that has AES takes
    /// PCLMULQDQ for granted.
    pub const ANDROID_SHA_AES: Self = Self::ANDROID.with(&[Feature::SHA, Feature::AES, Feature::PCLMULQDQ]);

    /// All that an Android guest may be offered: a host that has everything. RDRAND and RDSEED are each offered where the host
    /// has it.
    pub const ANDROID_ALL: Self = Self::ANDROID_SHA_AES.with(&[Feature::RDRAND, Feature::RDSEED]);

    /// Every feature: decodes whatever some CPU decodes. For measuring and tests; no CPU is this one.
    pub const EVERY: Self = Self { features: [u64::MAX; 4] };

    /// No instruction at all.
    pub const fn none() -> Self {
        Self { features: [0; 4] }
    }

    /// This model with `add` as well.
    #[must_use]
    pub const fn with(mut self, add: &[Feature]) -> Self {
        let mut i = 0;
        while i < add.len() {
            let bit = add[i] as usize;
            self.features[bit / 64] |= 1 << (bit % 64);
            i += 1;
        }
        self
    }

    /// Whether the guest is offered `feature`.
    pub const fn has(&self, feature: Feature) -> bool {
        let bit = feature as usize;
        self.features[bit / 64] & (1 << (bit % 64)) != 0
    }

    /// The first feature `form` needs that the model lacks.
    #[inline]
    pub fn missing(&self, form: Form) -> Option<Feature> {
        // Nothing is missing from a model that has every feature, and the table of what a form needs is a lookup to skip.
        if self.features == [u64::MAX; 4] {
            return None;
        }
        form.cpuid_features().iter().copied().find(|&f| !self.has(f))
    }

    /// The instructions whose bytes are an older instruction to a CPU without the feature: the F3
    /// prefix it doesn't know is ignored.
    pub(crate) const fn options(&self) -> u32 {
        let mut o = DecoderOptions::NONE;
        if !self.has(Feature::BMI1) {
            o |= DecoderOptions::NO_MPFX_0FBC;
        }
        if !self.has(Feature::LZCNT) {
            o |= DecoderOptions::NO_MPFX_0FBD;
        }
        if !self.has(Feature::WBNOINVD) {
            o |= DecoderOptions::NO_WBNOINVD;
        }
        o
    }
}

/// PCIDs invalidated one by one, FS and GS bases without an MSR, SMAP's `stac` and `clac`, and the TSC
/// with the CPU's number.
const KERNEL: &[Feature] = &[Feature::INVPCID, Feature::FSGSBASE, Feature::SMAP, Feature::RDTSCP];

/// x86-64-v2 as CPUID features, with the instructions every 64-bit CPU has (iced names the CPU that
/// introduced those).
const X86_64_V2: &[Feature] = {
    use Feature as F;
    &[
        F::INTEL8086,
        F::INTEL186,
        F::INTEL286,
        F::INTEL386,
        F::INTEL486,
        F::X64,
        F::CPUID,
        F::MSR,
        F::TSC,
        F::RDPMC,
        F::PAUSE,
        F::MULTIBYTENOP,
        F::SMM,
        F::FPU,
        F::FPU287,
        F::FPU387,
        F::MMX,
        F::CMOV,
        F::CX8,
        F::FXSR,
        F::SEP,
        F::SYSCALL,
        F::CLFSH,
        F::SSE,
        F::SSE2,
        F::SSE3,
        F::SSSE3,
        F::SSE4_1,
        F::SSE4_2,
        F::POPCNT,
        F::CMPXCHG16B,
    ]
};
