//! An x86_64 vCPU's state before it first runs: the CPUID it answers with, 64-bit mode at the
//! kernel's entry point, and the registers firmware would have set.
use kvm_bindings::{CpuId, KVM_CPUID_FLAG_SIGNIFCANT_INDEX, KVM_MAX_CPUID_ENTRIES, KVM_MP_STATE_RUNNABLE, Msrs};
use kvm_bindings::{kvm_cpuid_entry2, kvm_dtable, kvm_fpu, kvm_msr_entry, kvm_regs, kvm_segment};

use crate::cpuid::{CpuidLeaf, for_vcpu};
use crate::{Error, Kvm, Result, Vcpu, kvm_err};

/// A segment as VMX access rights and WHPX's `Attributes` lay it out: type 3:0, S 4, DPL 6:5, P 7,
/// AVL 12, L 13, D/B 14, G 15. The limit is in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub selector: u16,
    pub base: u64,
    pub limit: u32,
    pub attrs: u16,
}

/// The GDT or IDT register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    pub base: u64,
    pub limit: u16,
}

/// The boot CPU's state at a 64-bit entry point: long mode with paging on. Registers not named are
/// zero. The same fields as `x86::boot`'s `LongModeState` in `emu-vmm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LongMode {
    pub rip: u64,
    pub rsp: u64,
    pub rsi: u64,
    pub rflags: u64,
    pub cr0: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
    pub cs: Segment,
    /// Also `es`, `ss`, `fs` and `gs`.
    pub ds: Segment,
    pub gdt: Table,
}

/// TR and LDTR as the long-mode entry checks want them: a busy 64-bit TSS (type 11) and an LDT
/// (type 2), present.
const TR: Segment = Segment { selector: 0, base: 0, limit: 0xffff, attrs: 0x8b };
const LDTR: Segment = Segment { selector: 0, base: 0, limit: 0xffff, attrs: 0x82 };

const MSR_IA32_MISC_ENABLE: u32 = 0x1a0;
/// `rep movsb` and `rep stosb` run fast, as after a real CPU's reset.
const MISC_ENABLE_FAST_STRINGS: u64 = 1;
const MSR_MTRR_DEF_TYPE: u32 = 0x2ff;
/// MTRRs on, everything write-back. The guest marks device memory uncached in its page tables.
const MTRR_ENABLED_WRITE_BACK: u64 = 1 << 11 | 6;

/// The x87 control word and MXCSR after `finit` and a reset: every exception masked.
const FCW_RESET: u16 = 0x37f;
const MXCSR_RESET: u32 = 0x1f80;

fn segment(s: Segment) -> kvm_segment {
    let bit = |n: u32| (s.attrs >> n & 1) as u8;
    kvm_segment {
        base: s.base,
        limit: s.limit,
        selector: s.selector,
        type_: (s.attrs & 0xf) as u8,
        s: bit(4),
        dpl: (s.attrs >> 5 & 3) as u8,
        present: bit(7),
        avl: bit(12),
        l: bit(13),
        db: bit(14),
        g: bit(15),
        unusable: 1 - bit(7),
        padding: 0,
    }
}

/// What a profiler reads of a stopped vCPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registers {
    pub rip: u64,
    pub rbp: u64,
    /// The privilege level, 0 to 3.
    pub cpl: u8,
    pub cr0: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
}

impl Kvm {
    /// The CPUID leaves this host's KVM can give a guest. One list serves every vCPU:
    /// [`Vcpu::set_cpuid`] edits it for each.
    pub fn supported_cpuid(&self) -> Result<Vec<CpuidLeaf>> {
        let list = self.kvm.get_supported_cpuid(KVM_MAX_CPUID_ENTRIES).map_err(kvm_err("KVM_GET_SUPPORTED_CPUID"))?;
        Ok(list
            .as_slice()
            .iter()
            .map(|e| CpuidLeaf {
                leaf: e.function,
                subleaf: e.index,
                indexed: e.flags & KVM_CPUID_FLAG_SIGNIFCANT_INDEX != 0,
                eax: e.eax,
                ebx: e.ebx,
                ecx: e.ecx,
                edx: e.edx,
            })
            .collect())
    }

    /// Whether KVM's local APIC timer has the TSC deadline mode.
    pub fn tsc_deadline(&self) -> bool {
        self.kvm.check_extension(kvm_ioctls::Cap::TscDeadlineTimer)
    }
}

impl Vcpu {
    /// Gives vCPU `cpu` of `cpus` its CPUID, from the host's list ([`Kvm::supported_cpuid`]).
    /// Before any other state: KVM checks control registers and MSRs against it.
    pub fn set_cpuid(&self, host: &[CpuidLeaf], cpu: u32, cpus: u32, tsc_deadline: bool) -> Result<()> {
        let entries: Vec<kvm_cpuid_entry2> = for_vcpu(host, cpu, cpus, tsc_deadline)
            .into_iter()
            .map(|l| kvm_cpuid_entry2 {
                function: l.leaf,
                index: l.subleaf,
                flags: if l.indexed { KVM_CPUID_FLAG_SIGNIFCANT_INDEX } else { 0 },
                eax: l.eax,
                ebx: l.ebx,
                ecx: l.ecx,
                edx: l.edx,
                ..Default::default()
            })
            .collect();
        let list = CpuId::from_entries(&entries).map_err(|_| Error::Invalid("the CPUID list is too long for KVM"))?;
        self.fd.set_cpuid2(&list).map_err(kvm_err("KVM_SET_CPUID2"))
    }

    /// What firmware leaves on every CPU, the ones the guest starts later included: the FPU and SSE
    /// in their reset state, memory write-back by default and fast string instructions.
    pub fn set_firmware_state(&self) -> Result<()> {
        let fpu = kvm_fpu { fcw: FCW_RESET, mxcsr: MXCSR_RESET, ..Default::default() };
        self.fd.set_fpu(&fpu).map_err(kvm_err("KVM_SET_FPU"))?;
        let msr = |index, data| kvm_msr_entry { index, data, ..Default::default() };
        let msrs = [msr(MSR_IA32_MISC_ENABLE, MISC_ENABLE_FAST_STRINGS), msr(MSR_MTRR_DEF_TYPE, MTRR_ENABLED_WRITE_BACK)];
        let list = Msrs::from_entries(&msrs).map_err(|_| Error::Invalid("too many MSRs"))?;
        // KVM stops at the first MSR it refuses and answers how many it took.
        match self.fd.set_msrs(&list).map_err(kvm_err("KVM_SET_MSRS"))? {
            n if n == msrs.len() => Ok(()),
            _ => Err(Error::Unsupported("the MSRs firmware sets (IA32_MISC_ENABLE, MTRR_DEF_TYPE)")),
        }
    }

    /// The vCPU's registers, or `None` while it doesn't run: halted, or not started by the guest yet.
    /// Meant for right after an [`crate::Exit::Interrupted`]; any other exit can leave an access
    /// half done, with RIP still at it.
    pub fn registers(&self) -> Result<Option<Registers>> {
        if self.fd.get_mp_state().map_err(kvm_err("KVM_GET_MP_STATE"))?.mp_state != KVM_MP_STATE_RUNNABLE {
            return Ok(None);
        }
        let r = self.fd.get_regs().map_err(kvm_err("KVM_GET_REGS"))?;
        let s = self.fd.get_sregs().map_err(kvm_err("KVM_GET_SREGS"))?;
        // SS's DPL is the CPL (SDM 25.4.1), also where the guest loaded a null SS.
        Ok(Some(Registers { rip: r.rip, rbp: r.rbp, cpl: s.ss.dpl & 3, cr0: s.cr0, cr3: s.cr3, cr4: s.cr4, efer: s.efer }))
    }

    /// Puts the vCPU at a 64-bit entry point. The local APIC base and the task priority stay as KVM
    /// reset them.
    pub fn set_long_mode(&self, m: &LongMode) -> Result<()> {
        let mut s = self.fd.get_sregs().map_err(kvm_err("KVM_GET_SREGS"))?;
        let ds = segment(m.ds);
        s.cs = segment(m.cs);
        (s.ds, s.es, s.ss, s.fs, s.gs) = (ds, ds, ds, ds, ds);
        (s.tr, s.ldt) = (segment(TR), segment(LDTR));
        s.gdt = kvm_dtable { base: m.gdt.base, limit: m.gdt.limit, ..Default::default() };
        // No IDT until the kernel loads its own: an exception before that is a triple fault.
        s.idt = kvm_dtable::default();
        (s.cr0, s.cr2, s.cr3, s.cr4, s.efer) = (m.cr0, 0, m.cr3, m.cr4, m.efer);
        self.fd.set_sregs(&s).map_err(kvm_err("KVM_SET_SREGS"))?;
        let r = kvm_regs { rip: m.rip, rsp: m.rsp, rsi: m.rsi, rflags: m.rflags, ..Default::default() };
        self.fd.set_regs(&r).map_err(kvm_err("KVM_SET_REGS"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_attributes_land_in_kvms_fields() {
        // The boot GDT's 64-bit code segment and flat data segment.
        let cs = segment(Segment { selector: 0x10, base: 0, limit: 0xffff_ffff, attrs: 0xa09b });
        assert_eq!((cs.type_, cs.s, cs.dpl, cs.present, cs.avl, cs.l, cs.db, cs.g, cs.unusable), (0xb, 1, 0, 1, 0, 1, 0, 1, 0));
        let ds = segment(Segment { selector: 0x18, base: 0, limit: 0xffff_ffff, attrs: 0xc093 });
        assert_eq!((ds.type_, ds.s, ds.present, ds.l, ds.db, ds.g, ds.unusable), (3, 1, 1, 0, 1, 1, 0));
        let tr = segment(TR);
        assert_eq!((tr.type_, tr.s, tr.present, tr.limit), (0xb, 0, 1, 0xffff));
        assert_eq!(segment(Segment { attrs: 0, ..TR }).unusable, 1, "not present");
    }
}
