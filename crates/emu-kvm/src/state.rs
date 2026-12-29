//! A vCPU's whole register state, read and written at once, and how often KVM had to step in: what the
//! comparison of simee's CPU translator with a real CPU needs (`emu-x86diff`).
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::FileExt;

use kvm_bindings::{CpuId, KVM_CPUID_FLAG_SIGNIFCANT_INDEX, KVM_VCPUEVENT_VALID_SHADOW, Msrs};
use kvm_bindings::{kvm_cpuid_entry2, kvm_debugregs, kvm_dtable, kvm_fpu, kvm_msr_entry, kvm_regs, kvm_segment, kvm_vcpu_events};
use kvm_ioctls::VcpuExit;

use crate::cpuid::CpuidLeaf;
use crate::{Error, Result, Segment, Table, Vcpu, kvm_err};

/// Everything an instruction can read or change in a vCPU, but for the local APIC and the extended
/// (AVX and later) registers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registers {
    /// In encoding order: rax rcx rdx rbx rsp rbp rsi rdi r8 to r15.
    pub gpr: [u64; 16],
    pub rip: u64,
    pub rflags: u64,
    /// In encoding order: es cs ss ds fs gs.
    pub seg: [Segment; 6],
    pub ldt: Segment,
    pub tr: Segment,
    pub gdt: Table,
    pub idt: Table,
    pub cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub cr8: u64,
    pub efer: u64,
    /// DR0 to DR3, DR6 and DR7.
    pub dr: [u64; 6],
    /// The x87 and SSE registers as an FXSAVE64 image (SDM 2A, FXSAVE).
    pub fpu: [u8; 512],
    /// The values of [`MSRS`], in its order.
    pub msrs: [u64; MSRS.len()],
}

/// The MSRs in [`Registers`]: STAR, LSTAR, CSTAR, FMASK, KERNEL_GS_BASE, SYSENTER_CS, SYSENTER_ESP,
/// SYSENTER_EIP and PAT.
pub const MSRS: [u32; 9] = [0xc000_0081, 0xc000_0082, 0xc000_0083, 0xc000_0084, 0xc000_0102, 0x174, 0x175, 0x176, 0x277];

/// How often this vCPU left the guest, and how many instructions KVM emulated in software instead of
/// letting the CPU run them. Both since it was created.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Counters {
    pub exits: u64,
    pub emulated: u64,
}

/// `KVM_GET_STATS_FD`, `_IO(KVMIO, 0xce)`: a file of a vCPU's statistics (the KVM API's section 4.133).
const KVM_GET_STATS_FD: libc::c_ulong = 0xaece;
/// `struct kvm_stats_desc` without the name that follows it.
const STATS_DESC: usize = 16;

/// An open file of a vCPU's statistics, with the places of the two [`Counters`] in it.
pub struct CounterFile {
    file: File,
    exits: u64,
    emulated: u64,
}

impl CounterFile {
    pub fn read(&self) -> Result<Counters> {
        Ok(Counters { exits: word(&self.file, self.exits)?, emulated: word(&self.file, self.emulated)? })
    }
}

fn word(file: &File, at: u64) -> Result<u64> {
    let mut b = [0; 8];
    file.read_exact_at(&mut b, at).map_err(stats_err)?;
    Ok(u64::from_ne_bytes(b))
}

fn stats_err(err: std::io::Error) -> Error {
    Error::Kvm { call: "reading the vCPU's statistics", err }
}

/// The offset of the statistic `name` from the start of the data, in a table of descriptors.
fn find(descriptors: &[u8], name_size: usize, name: &str) -> Option<u64> {
    descriptors.chunks_exact(STATS_DESC + name_size).find_map(|d| {
        let (desc, text) = d.split_at(STATS_DESC);
        let text = text.split(|&b| b == 0).next()?;
        (text == name.as_bytes()).then(|| u64::from(u32::from_ne_bytes([desc[8], desc[9], desc[10], desc[11]])))
    })
}

fn to_kvm(s: Segment) -> kvm_segment {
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

fn from_kvm(s: &kvm_segment) -> Segment {
    let bits = [(s.type_, 0), (s.s, 4), (s.dpl, 5), (s.present, 7), (s.avl, 12), (s.l, 13), (s.db, 14), (s.g, 15)];
    let attrs = bits.iter().fold(0, |all, &(value, at)| all | u16::from(value) << at);
    Segment { selector: s.selector, base: s.base, limit: s.limit, attrs }
}

fn table(t: &kvm_dtable) -> Table {
    Table { base: t.base, limit: t.limit }
}

fn dtable(t: Table) -> kvm_dtable {
    kvm_dtable { base: t.base, limit: t.limit, ..Default::default() }
}

/// Offsets in the FXSAVE64 image.
const FX_ST: usize = 32;
const FX_XMM: usize = 160;

fn fpu_image(f: &kvm_fpu) -> [u8; 512] {
    let mut image = [0; 512];
    let mut put = |at: usize, bytes: &[u8]| image[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, &f.fcw.to_le_bytes());
    put(2, &f.fsw.to_le_bytes());
    put(4, &[f.ftwx]);
    put(6, &f.last_opcode.to_le_bytes());
    put(8, &f.last_ip.to_le_bytes());
    put(16, &f.last_dp.to_le_bytes());
    put(24, &f.mxcsr.to_le_bytes());
    f.fpr.iter().enumerate().for_each(|(i, r)| put(FX_ST + 16 * i, r));
    f.xmm.iter().enumerate().for_each(|(i, r)| put(FX_XMM + 16 * i, r));
    image
}

fn fpu_from(image: &[u8; 512]) -> kvm_fpu {
    let word = |at: usize| u16::from_le_bytes([image[at], image[at + 1]]);
    let long =
        |at: usize| u64::from(word(at)) | u64::from(word(at + 2)) << 16 | u64::from(word(at + 4)) << 32 | u64::from(word(at + 6)) << 48;
    let mut f = kvm_fpu {
        fcw: word(0),
        fsw: word(2),
        ftwx: image[4],
        last_opcode: word(6),
        last_ip: long(8),
        last_dp: long(16),
        mxcsr: u32::from(word(24)) | u32::from(word(26)) << 16,
        ..Default::default()
    };
    f.fpr.iter_mut().enumerate().for_each(|(i, r)| r.copy_from_slice(&image[FX_ST + 16 * i..][..16]));
    f.xmm.iter_mut().enumerate().for_each(|(i, r)| r.copy_from_slice(&image[FX_XMM + 16 * i..][..16]));
    f
}

impl Vcpu {
    /// Gives the vCPU exactly these CPUID answers, unlike [`Vcpu::set_cpuid`], which makes the host's
    /// fit a machine. Before any other state: KVM checks control registers and MSRs against it.
    pub fn set_exact_cpuid(&self, leaves: &[CpuidLeaf]) -> Result<()> {
        let entries: Vec<kvm_cpuid_entry2> = leaves
            .iter()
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

    /// Every register, whatever the vCPU is doing: for one that runs a test, not a guest's own.
    pub fn all_registers(&self) -> Result<Registers> {
        let r = self.fd.get_regs().map_err(kvm_err("KVM_GET_REGS"))?;
        let s = self.fd.get_sregs().map_err(kvm_err("KVM_GET_SREGS"))?;
        let d = self.fd.get_debug_regs().map_err(kvm_err("KVM_GET_DEBUGREGS"))?;
        let f = self.fd.get_fpu().map_err(kvm_err("KVM_GET_FPU"))?;
        let wanted = MSRS.map(|index| kvm_msr_entry { index, ..Default::default() });
        let mut list = Msrs::from_entries(&wanted).map_err(|_| Error::Invalid("too many MSRs"))?;
        if self.fd.get_msrs(&mut list).map_err(kvm_err("KVM_GET_MSRS"))? != MSRS.len() {
            return Err(Error::Unsupported("reading the system call MSRs"));
        }
        let mut msrs = [0; MSRS.len()];
        msrs.iter_mut().zip(list.as_slice()).for_each(|(to, from)| *to = from.data);
        Ok(Registers {
            gpr: [r.rax, r.rcx, r.rdx, r.rbx, r.rsp, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15],
            rip: r.rip,
            rflags: r.rflags,
            seg: [&s.es, &s.cs, &s.ss, &s.ds, &s.fs, &s.gs].map(from_kvm),
            ldt: from_kvm(&s.ldt),
            tr: from_kvm(&s.tr),
            gdt: table(&s.gdt),
            idt: table(&s.idt),
            cr0: s.cr0,
            cr2: s.cr2,
            cr3: s.cr3,
            cr4: s.cr4,
            cr8: s.cr8,
            efer: s.efer,
            dr: [d.db[0], d.db[1], d.db[2], d.db[3], d.dr6, d.dr7],
            fpu: fpu_image(&f),
            msrs,
        })
    }

    /// Sets all of it, with no exception or interrupt pending and nothing blocked. The local APIC's base
    /// stays as it is.
    ///
    /// After an exit that KVM completes on the next run (a port or device access), call
    /// [`Vcpu::complete`] first: the completion would otherwise land in the new state.
    pub fn set_registers(&mut self, r: &Registers) -> Result<()> {
        let mut s = self.fd.get_sregs().map_err(kvm_err("KVM_GET_SREGS"))?;
        [s.es, s.cs, s.ss, s.ds, s.fs, s.gs] = r.seg.map(to_kvm);
        (s.ldt, s.tr) = (to_kvm(r.ldt), to_kvm(r.tr));
        (s.gdt, s.idt) = (dtable(r.gdt), dtable(r.idt));
        (s.cr0, s.cr2, s.cr3, s.cr4, s.cr8, s.efer) = (r.cr0, r.cr2, r.cr3, r.cr4, r.cr8, r.efer);
        s.interrupt_bitmap = [0; 4];
        // Without the flag KVM keeps the hold on interrupts of an `sti` or `mov ss` that ran last.
        let events = kvm_vcpu_events { flags: KVM_VCPUEVENT_VALID_SHADOW, ..Default::default() };
        self.fd.set_vcpu_events(&events).map_err(kvm_err("KVM_SET_VCPU_EVENTS"))?;
        // Without a local APIC in the kernel, KVM takes CR8 from here at each run (the KVM API's section 5).
        self.fd.get_kvm_run().cr8 = r.cr8;
        self.fd.set_sregs(&s).map_err(kvm_err("KVM_SET_SREGS"))?;
        let entries: Vec<kvm_msr_entry> =
            MSRS.iter().zip(r.msrs).map(|(&index, data)| kvm_msr_entry { index, data, ..Default::default() }).collect();
        let list = Msrs::from_entries(&entries).map_err(|_| Error::Invalid("too many MSRs"))?;
        // KVM stops at the first MSR it refuses and answers how many it took.
        if self.fd.set_msrs(&list).map_err(kvm_err("KVM_SET_MSRS"))? != entries.len() {
            return Err(Error::Invalid("KVM refused a system call MSR's value"));
        }
        self.fd.set_fpu(&fpu_from(&r.fpu)).map_err(kvm_err("KVM_SET_FPU"))?;
        let d = kvm_debugregs { db: [r.dr[0], r.dr[1], r.dr[2], r.dr[3]], dr6: r.dr[4], dr7: r.dr[5], ..Default::default() };
        self.fd.set_debug_regs(&d).map_err(kvm_err("KVM_SET_DEBUGREGS"))?;
        let [rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8, r9, r10, r11, r12, r13, r14, r15] = r.gpr;
        let (rip, rflags) = (r.rip, r.rflags);
        let regs = kvm_regs { rax, rbx, rcx, rdx, rsi, rdi, rsp, rbp, r8, r9, r10, r11, r12, r13, r14, r15, rip, rflags };
        self.fd.set_regs(&regs).map_err(kvm_err("KVM_SET_REGS"))
    }

    /// Finishes the access the last exit was about, without running the guest further: `KVM_RUN` with
    /// `immediate_exit` completes it and returns.
    pub fn complete(&mut self) -> Result<()> {
        self.fd.set_kvm_immediate_exit(1);
        let done = match self.fd.run() {
            Ok(VcpuExit::Intr) => Ok(()),
            Ok(_) => Err(Error::Invalid("KVM ran the guest when asked only to complete an access")),
            Err(e) if e.errno() == libc::EINTR || e.errno() == libc::EAGAIN => Ok(()),
            Err(e) => Err(kvm_err("KVM_RUN")(e)),
        };
        self.fd.set_kvm_immediate_exit(0);
        done
    }

    /// The vCPU's counters, or `None` on a kernel without them (before 5.14). Any other failure is an error.
    pub fn counters(&self) -> Result<Option<CounterFile>> {
        // SAFETY: `KVM_GET_STATS_FD` takes no argument and touches no memory of ours.
        let fd = unsafe { libc::ioctl(self.fd.as_raw_fd(), KVM_GET_STATS_FD) };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            // What an ioctl a vCPU doesn't know answers.
            let unknown = matches!(err.raw_os_error(), Some(libc::EINVAL | libc::ENOTTY));
            return if unknown { Ok(None) } else { Err(Error::Kvm { call: "KVM_GET_STATS_FD", err }) };
        }
        // SAFETY: the kernel just made this descriptor for us and nothing else owns it.
        let file = unsafe { File::from_raw_fd(fd) };
        // `struct kvm_stats_header`: flags, name_size, num_desc, id_offset, desc_offset, data_offset.
        let mut header = [0; 24];
        file.read_exact_at(&mut header, 0).map_err(stats_err)?;
        let field = |n: usize| u32::from_ne_bytes([header[4 * n], header[4 * n + 1], header[4 * n + 2], header[4 * n + 3]]);
        let (name_size, count, data) = (field(1) as usize, field(2) as usize, u64::from(field(5)));
        let mut descriptors = vec![0; count * (STATS_DESC + name_size)];
        file.read_exact_at(&mut descriptors, field(4).into()).map_err(stats_err)?;
        let at = |name| find(&descriptors, name_size, name).map(|offset| data + offset);
        Ok(at("exits").zip(at("insn_emulation")).map(|(exits, emulated)| CounterFile { file, exits, emulated }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_segment_survives_the_trip_through_kvms_fields() {
        for attrs in [0xa09b, 0xc0f3, 0x008b, 0x0082, 0x1093] {
            let s = Segment { selector: 0x2b, base: 0x1234_5678_9abc, limit: 0xf_ffff, attrs };
            assert_eq!(from_kvm(&to_kvm(s)), s, "{attrs:#x}");
        }
        assert_eq!(to_kvm(Segment { selector: 0, base: 0, limit: 0, attrs: 0 }).unusable, 1);
    }

    #[test]
    fn an_fxsave_image_survives_the_trip_through_kvms_fields() {
        let mut image: [u8; 512] = std::array::from_fn(|i| (i * 7 + i / 256) as u8);
        // What the format reserves, or KVM keeps no copy of: byte 5, the MXCSR mask, the last 96 bytes.
        // Bytes 10 to 15 of an x87 register are reserved too, but KVM carries them.
        image[5] = 0;
        image[28..32].fill(0);
        image[416..].fill(0);
        assert_eq!(fpu_image(&fpu_from(&image)), image);
    }

    #[test]
    fn a_statistic_is_found_by_its_whole_name() {
        let mut table = Vec::new();
        for (name, offset) in [("exits_x", 8u32), ("exits", 24), ("insn_emulation", 40)] {
            table.extend([0; 8]);
            table.extend(offset.to_ne_bytes());
            table.extend([0; 4]);
            let mut text = [0; 48];
            text[..name.len()].copy_from_slice(name.as_bytes());
            table.extend(text);
        }
        assert_eq!(find(&table, 48, "exits"), Some(24));
        assert_eq!(find(&table, 48, "insn_emulation"), Some(40));
        assert_eq!(find(&table, 48, "insn"), None);
    }
}
