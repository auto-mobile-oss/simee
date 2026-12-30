//! The MSRs that go with the model: their numbers, and what the fixed ones read.
//!
//! The guest is told that its CPU has none of the speculation faults with a mitigation of its own
//! ([`ARCH_CAPABILITIES`]), and that setting `IA32_SPEC_CTRL.IBRS` once is all indirect branches need
//! (enhanced IBRS). Without the second it would compile its indirect branches to retpolines, which a
//! translator pays for on every one. Neither is a promise about the host: the design says that the
//! translator is no boundary against speculation.
//!
//! For whoever runs `rdmsr` and `wrmsr`: `IA32_SPEC_CTRL` is [`crate::Msrs::spec_ctrl`], whose one
//! writable bit here is [`SPEC_CTRL_IBRS`]; bit 1 (STIBP) is ignored, as on a CPU that has IBRS and not STIBP;
//! a write of 1 to `IA32_PRED_CMD` does nothing; every other bit of both raises #GP(0).

pub const IA32_SPEC_CTRL: u32 = 0x48;
pub const IA32_PRED_CMD: u32 = 0x49;
pub const IA32_ARCH_CAPABILITIES: u32 = 0x10a;
pub const IA32_SYSENTER_CS: u32 = 0x174;
pub const IA32_SYSENTER_ESP: u32 = 0x175;
pub const IA32_SYSENTER_EIP: u32 = 0x176;
pub const IA32_MISC_ENABLE: u32 = 0x1a0;
pub const IA32_PAT: u32 = 0x277;
pub const IA32_EFER: u32 = 0xc000_0080;
pub const IA32_STAR: u32 = 0xc000_0081;
pub const IA32_LSTAR: u32 = 0xc000_0082;
pub const IA32_CSTAR: u32 = 0xc000_0083;
pub const IA32_FMASK: u32 = 0xc000_0084;
pub const IA32_FS_BASE: u32 = 0xc000_0100;
pub const IA32_GS_BASE: u32 = 0xc000_0101;
pub const IA32_KERNEL_GS_BASE: u32 = 0xc000_0102;
pub const IA32_TSC_AUX: u32 = 0xc000_0103;

/// `IA32_SPEC_CTRL`'s indirect branch restricted speculation.
pub const SPEC_CTRL_IBRS: u64 = 1 << 0;

/// The page attribute table after RESET: WB, WT, UC- and UC, twice (SDM table 14-12).
pub const PAT_RESET: u64 = 0x0007_0406_0007_0406;

/// What `IA32_MISC_ENABLE` reads (SDM 4, table 2-2): fast string instructions on, and no branch trace
/// or precise event storage. A guest that reads bit 0 clear may stop using `rep movsb`.
pub const MISC_ENABLE: u64 = 1 << 0 | 1 << 11 | 1 << 12;

/// `IA32_ARCH_CAPABILITIES`' bits (SDM 4, table 2-2; Intel's "CPUID Enumeration and Architectural
/// MSRs").
pub mod arch {
    pub const RDCL_NO: u64 = 1 << 0;
    /// Enhanced IBRS.
    pub const IBRS_ALL: u64 = 1 << 1;
    pub const SSB_NO: u64 = 1 << 4;
    pub const MDS_NO: u64 = 1 << 5;
    pub const IF_PSCHANGE_MC_NO: u64 = 1 << 6;
    pub const TAA_NO: u64 = 1 << 8;
    pub const SBDR_SSDP_NO: u64 = 1 << 13;
    pub const FBSDP_NO: u64 = 1 << 14;
    pub const PSDP_NO: u64 = 1 << 15;
    pub const BHI_NO: u64 = 1 << 20;
    pub const PBRSB_NO: u64 = 1 << 24;
    pub const GDS_NO: u64 = 1 << 26;
    pub const RFDS_NO: u64 = 1 << 27;
}

/// What `IA32_ARCH_CAPABILITIES` reads: every "not affected" bit. The bits left out name an MSR this
/// CPU doesn't have, a fault it does (RSBA, RRSBA), or something only a hypervisor inside the guest
/// asks. ITS_NO (62) is left out too: Intel's text and the bit's name disagree on what 1 means, and
/// a CPU that isn't on Intel's list isn't affected without it.
pub const ARCH_CAPABILITIES: u64 = arch::RDCL_NO
    | arch::IBRS_ALL
    | arch::SSB_NO
    | arch::MDS_NO
    | arch::IF_PSCHANGE_MC_NO
    | arch::TAA_NO
    | arch::SBDR_SSDP_NO
    | arch::FBSDP_NO
    | arch::PSDP_NO
    | arch::BHI_NO
    | arch::PBRSB_NO
    | arch::GDS_NO
    | arch::RFDS_NO;
