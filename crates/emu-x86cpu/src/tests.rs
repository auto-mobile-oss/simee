#![allow(clippy::unwrap_used)]

use std::vec::Vec;

use emu_x86walk::Cpu;

use crate::*;

const EAX: usize = 0;
const EBX: usize = 1;
const ECX: usize = 2;
const EDX: usize = 3;

fn model() -> CpuModel {
    CpuModel::android(39, Some(2_793_437_000))
}

/// A 64-bit kernel, as the machine starts one: its GDT's flat segments, paging on.
fn kernel() -> CpuState {
    let mut s = CpuState::reset(true);
    let data = Segment { selector: 0x18, attrs: 0xc093, limit: u32::MAX, base: 0 };
    s.seg = [data; 6];
    s.seg[seg::CS] = Segment { selector: 0x10, attrs: 0xa09b, ..data };
    s.cr0 = cr0::PE | cr0::ET | cr0::NE | cr0::WP | cr0::AM | cr0::PG | cr0::MP;
    s.cr3 = 0x1000;
    s.cr4 = cr4::PAE | cr4::PGE | cr4::OSFXSR | cr4::OSXMMEXCPT;
    s.msr.efer = efer::SCE | efer::LME | efer::LMA | efer::NXE;
    s
}

/// The same in a process: CPL 3, 64-bit or not.
fn user(long: bool) -> CpuState {
    let mut s = kernel();
    let data = Segment { selector: 0x2b, attrs: 0xc0f3, limit: u32::MAX, base: 0 };
    s.seg = [data; 6];
    s.seg[seg::CS] = Segment { selector: 0x33, attrs: if long { 0xa0fb } else { 0xc0fb }, ..data };
    s
}

const GP: Result<(), Exception> = Err(Exception { vector: 13, code: Some(0), address: None });

/// Generated code has these numbers in it: the generator and the runtime agree on them through here.
#[test]
fn the_layout_is_fixed() {
    assert_eq!((offset::GPR, offset::RIP, offset::RFLAGS, offset::FPU), (0, 128, 136, 144));
    assert_eq!((offset::SEG, offset::SEGMENT_SIZE, offset::SEGMENT_BASE), (656, 16, 8));
    assert_eq!((offset::LDT, offset::TR, offset::GDT, offset::IDT), (752, 768, 784, 800));
    assert_eq!((offset::CR0, offset::CR2, offset::CR3, offset::CR4), (816, 824, 832, 840));
    assert_eq!((offset::DR, offset::MSR, offset::TSC_AUX, offset::TSC_OFFSET), (848, 912, 992, 1000));
    assert_eq!((offset::BLOCKED, offset::ACTIVITY), (1016, 1019));
    assert_eq!((size_of::<CpuState>(), align_of::<CpuState>()), (1024, 64));
    assert_eq!(offset::FPU % 16, 0, "fxsave64 needs it");
}

/// SDM table 12-1.
#[test]
fn reset_state() {
    let s = CpuState::reset(true);
    assert_eq!(s.seg[seg::CS].base + s.rip, 0xffff_fff0);
    assert_eq!((s.seg[seg::CS].selector, s.seg[seg::CS].limit), (0xf000, 0xffff));
    assert_eq!((s.rflags, s.cr0, s.cr2, s.cr3, s.cr4, s.msr.efer), (2, 0x6000_0010, 0, 0, 0, 0));
    assert_eq!((s.gpr[2], s.gpr.iter().filter(|r| **r != 0).count()), (0xf_06f0, 1));
    assert_eq!((s.dr[6], s.dr[7]), (0xffff_0ff0, 0x400));
    assert_eq!((s.fpu.0[0], s.fpu.mxcsr()), (0x40, 0x1f80));
    assert_eq!((s.gdt.limit, s.idt.limit, s.ldt.limit, s.tr.limit), (0xffff, 0xffff, 0xffff, 0xffff));
    assert_eq!((s.cpl(), s.code_size(), s.activity), (0, CodeSize::Bits16, Activity::Running));

    let other = CpuState::reset(false);
    assert_eq!(other.activity, Activity::WaitForSipi);
    assert_eq!(CpuState { activity: Activity::Running, ..other }, s);
}

#[test]
fn code_mode_says_the_size_and_the_ring() {
    let of = |s: &CpuState| (s.code_mode().size(), s.code_mode().cpl());
    assert_eq!(of(&CpuState::reset(true)), (CodeSize::Bits16, 0));
    assert_eq!(of(&kernel()), (CodeSize::Bits64, 0));
    assert_eq!(of(&user(true)), (CodeSize::Bits64, 3));
    assert_eq!(of(&user(false)), (CodeSize::Bits32, 3));
    // The L bit means nothing before long mode is active.
    let mut s = kernel();
    s.msr.efer = efer::LME;
    assert_eq!(of(&s), (CodeSize::Bits16, 0));
}

#[test]
fn code_mode_has_a_bit_for_each_register_that_decides_code() {
    let differs = |from: &CpuState, change: &dyn Fn(&mut CpuState)| {
        let mut to = from.clone();
        change(&mut to);
        from.code_mode().0 ^ to.code_mode().0
    };
    let (k, u) = (kernel(), user(true));
    assert_eq!(differs(&k, &|s| s.cr0 |= cr0::TS), CodeMode::TS);
    assert_eq!(differs(&k, &|s| s.cr0 |= cr0::EM), CodeMode::EM);
    assert_eq!(differs(&k, &|s| s.cr0 &= !cr0::MP), CodeMode::MP);
    assert_eq!(differs(&k, &|s| s.cr4 &= !cr4::OSFXSR), CodeMode::SSE);
    assert_eq!(differs(&k, &|s| s.cr4 |= cr4::FSGSBASE), CodeMode::FSGSBASE);
    assert_eq!(differs(&k, &|s| s.cr4 |= cr4::TSD), 0, "the kernel may always read the TSC");
    assert_eq!(differs(&u, &|s| s.cr4 |= cr4::TSD), CodeMode::NO_TSC);
    assert_eq!(differs(&u, &|s| s.rflags |= rflags::AC), CodeMode::ALIGN);
    assert_eq!(differs(&u, &|s| s.rflags |= rflags::ARITHMETIC | rflags::IF | rflags::DF), 0);
    assert_eq!(differs(&u, &|s| s.cr3 = 0x5000), 0, "blocks outlive a process switch");
    assert!(u.code_mode().0 < 1 << 13);
}

/// The design's section 2: only between `stac` and `clac`, but always while SMAP is off.
#[test]
fn kernel_code_reaches_user_pages_with_ac_or_without_smap() {
    let mut s = kernel();
    assert!(s.code_mode().has(CodeMode::USER_PAGES));
    s.cr4 |= cr4::SMAP;
    assert!(!s.code_mode().has(CodeMode::USER_PAGES));
    s.rflags |= rflags::AC;
    assert!(s.code_mode().has(CodeMode::USER_PAGES) && !s.code_mode().has(CodeMode::ALIGN));
    assert!(!user(true).code_mode().has(CodeMode::USER_PAGES));
}

#[test]
fn flat_segments() {
    let flat = |s: &CpuState| s.code_mode().has(CodeMode::FLAT);
    assert!(!flat(&CpuState::reset(true)));
    assert!(flat(&user(false)));
    for which in [seg::CS, seg::SS, seg::DS, seg::ES] {
        let with = |change: &dyn Fn(&mut Segment)| {
            let mut s = user(false);
            change(&mut s.seg[which]);
            s
        };
        assert!(!flat(&with(&|s| s.base = 0x1000)), "{which}");
        assert!(!flat(&with(&|s| s.limit = 0xffff)), "{which}");
        assert!(!flat(&with(&|s| s.attrs &= !(1 << 7))), "{which} not present");
        assert!(!flat(&with(&|s| s.attrs &= !(1 << 1))), "{which} not writable, or not readable");
    }
    let mut s = user(false);
    s.seg[seg::DS].attrs |= 1 << 2;
    assert!(!flat(&s), "grows down");
    s = user(false);
    s.seg[seg::SS].attrs &= !(1 << 14);
    assert!(!flat(&s), "a 16-bit stack");
    s = user(false);
    s.seg[seg::GS].base = 0x7000;
    assert!(flat(&s), "GS always has its base");
    s = user(true);
    s.seg[seg::DS] = Segment::default();
    assert!(flat(&s), "64-bit code ignores DS");
}

/// Every CR0 that SDM 2.5 and 7.15 (interrupt 13) refuse, and the ones that switch long mode.
#[test]
fn cr0_writes() {
    let mut s = kernel();
    assert_eq!(s.set_cr0(s.cr0 | 1 << 32), GP);
    assert_eq!(s.set_cr0(cr0::PG), GP, "PG without PE");
    assert_eq!(s.set_cr0(s.cr0 | cr0::NW), GP, "NW without CD");
    assert_eq!(s.set_cr0(s.cr0 & !cr0::PG), GP, "PG off in 64-bit mode");
    let before = s.clone();
    // Reserved bits below 32 are ignored, and ET stays 1.
    assert_eq!(s.set_cr0(s.cr0 & !cr0::ET | 1 << 10 | 1 << 28), Ok(()));
    assert_eq!(s, before);

    // Compatibility mode may leave long mode, unless PCIDs are on.
    s.seg[seg::CS].attrs = 0xc09b;
    s.cr4 |= cr4::PCIDE;
    assert_eq!(s.set_cr0(s.cr0 & !cr0::PG), GP);
    s.cr4 &= !cr4::PCIDE;
    assert_eq!(s.set_cr0(s.cr0 & !cr0::PG), Ok(()));
    assert_eq!(s.msr.efer & (efer::LME | efer::LMA), efer::LME);

    // And back (SDM 12.8.5).
    let on = s.cr0 | cr0::PG;
    s.cr4 &= !cr4::PAE;
    assert_eq!(s.set_cr0(on), GP, "long mode needs PAE");
    s.cr4 |= cr4::PAE;
    s.seg[seg::CS].attrs = 0xa09b;
    assert_eq!(s.set_cr0(on), GP, "from a 64-bit CS");
    s.seg[seg::CS].attrs = 0xc09b;
    s.tr.attrs = 0x83;
    assert_eq!(s.set_cr0(on), GP, "with a 16-bit TSS");
    s.tr.attrs = 0x8b;
    assert_eq!(s.set_cr0(on), Ok(()));
    assert!(s.in_long_mode() && !s.is_64bit());
}

/// A CPU started by an IPI can go to long mode with the TR it was reset with.
#[test]
fn a_reset_cpu_can_enter_long_mode() {
    let mut s = CpuState::reset(false);
    let m = model();
    assert_eq!(s.set_cr0(cr0::PE | cr0::ET), Ok(()));
    assert_eq!(s.set_cr4(&m, cr4::PAE), Ok(()));
    assert_eq!(s.set_cr3(&m, 0x9000), Ok(()));
    assert_eq!(s.set_efer(&m, efer::LME | efer::NXE), Ok(()));
    assert_eq!(s.set_cr0(cr0::PE | cr0::PG), Ok(()));
    assert!(s.in_long_mode());
}

#[test]
fn cr3_writes() {
    let (mut s, m) = (kernel(), model());
    assert_eq!(s.set_cr3(&m, 1 << 39), GP, "past the physical address width");
    assert_eq!(s.set_cr3(&m, 1 << 63 | 0x2000), GP, "bit 63 without PCIDs");
    assert_eq!(s.set_cr3(&m, 0x7f_ffff_ffff), Ok(()));
    s.cr3 = 0;
    assert_eq!(s.set_cr4(&m, s.cr4 | cr4::PCIDE), Ok(()));
    assert_eq!(s.set_cr3(&m, 1 << 63 | 0x2005), Ok(()));
    assert_eq!(s.cr3, 0x2005, "bit 63 isn't stored");
    assert_eq!(s.set_cr3(&m, 1 << 62), GP, "LAM isn't offered");
}

#[test]
fn cr4_writes() {
    let (mut s, m) = (kernel(), model());
    s.cr3 = 0x1000;
    let allowed = [2, 3, 4, 5, 7, 8, 9, 10, 16, 17, 20, 21];
    for bit in 0..64 {
        let mut t = s.clone();
        let want = if allowed.contains(&bit) { Ok(()) } else { GP };
        assert_eq!(t.set_cr4(&m, s.cr4 | 1 << bit), want, "bit {bit}");
        assert_eq!(m.cr4_allowed() >> bit & 1 != 0, want.is_ok());
    }
    assert_eq!(s.set_cr4(&m, s.cr4 & !cr4::PAE), GP, "PAE off in long mode");
    s.cr3 = 0x1001;
    assert_eq!(s.set_cr4(&m, s.cr4 | cr4::PCIDE), GP, "a PCID in CR3");
    s.cr3 = 0x1000;
    assert_eq!(s.set_cr4(&m, s.cr4 | cr4::PCIDE), Ok(()));
    s.cr3 = 0x1001;
    assert_eq!(s.set_cr4(&m, s.cr4 | cr4::SMEP), Ok(()), "PCIDE was on already");
    assert_eq!(CpuState::reset(true).set_cr4(&m, cr4::PCIDE), GP, "outside long mode");
}

#[test]
fn efer_writes() {
    let (mut s, m) = (kernel(), model());
    for bit in 0..64 {
        let want = if [0, 8, 10, 11].contains(&bit) { Ok(()) } else { GP };
        assert_eq!(s.clone().set_efer(&m, s.msr.efer | 1 << bit), want, "bit {bit}");
    }
    assert_eq!(s.set_efer(&m, s.msr.efer & !efer::LME), GP, "LME with paging on");
    assert_eq!(s.set_efer(&m, efer::LME), Ok(()));
    assert_eq!(s.msr.efer, efer::LME | efer::LMA, "LMA is the CPU's");
}

#[test]
fn popf_loads_what_the_ring_allows() {
    use rflags::*;
    let common = ARITHMETIC | TF | DF | NT;
    let mask = |s: &CpuState, size| s.popf_mask(size).unwrap();
    assert_eq!(mask(&kernel(), 8), common | IF | IOPL | AC | ID);
    assert_eq!(mask(&kernel(), 2), common | IF | IOPL);
    assert_eq!(mask(&user(true), 8), common | AC | ID);
    let mut s = user(true);
    s.rflags |= IOPL;
    assert_eq!(mask(&s, 8), common | IF | AC | ID);

    // Virtual-8086 mode.
    s.msr.efer = 0;
    s.rflags = VM | ONE;
    assert_eq!(s.popf_mask(2), Err(Exception::protection(0)));
    s.rflags |= IOPL;
    assert_eq!(mask(&s, 2), common | IF);
    assert_eq!((fixed(u64::MAX), fixed(0)), (0x3f_7fd7, 2));
}

#[test]
fn paging_reads_the_registers_and_the_model() {
    let mut s = kernel();
    s.cr4 |= cr4::SMAP | cr4::SMEP;
    s.rflags |= rflags::AC;
    let p = s.paging(&model());
    assert_eq!(p.cpu, Cpu { physical_bits: 39, huge_pages: true });
    assert!(p.write_protect && p.no_execute && p.smep && p.smap && p.global_pages && p.alignment_check && !p.la57);
    s.cr0 &= !cr0::WP;
    assert!(!s.paging(&model()).write_protect);
}

/// SDM table 7-1: which vectors push an error code.
#[test]
fn exceptions_have_the_codes_the_manual_gives_them() {
    let coded = [
        Exception::double_fault(),
        Exception::invalid_tss(0x10),
        Exception::not_present(0x10),
        Exception::stack(0),
        Exception::protection(0),
        Exception::page_fault(2, 0x1000),
        Exception::alignment(),
    ];
    assert_eq!(coded.map(|e| e.vector), [8, 10, 11, 12, 13, 14, 17]);
    assert!(coded.iter().all(|e| e.code.is_some()));
    let plain = [Exception::divide(), Exception::debug(), Exception::undefined(), Exception::no_fpu(), Exception::x87(), Exception::simd()];
    assert_eq!(plain.map(|e| e.vector), [0, 1, 6, 7, 16, 19]);
    assert!(plain.iter().all(|e| e.code.is_none()));
    assert_eq!(Exception::page_fault(2, 0x1000).address, Some(0x1000));
}

/// The System V ABI's x86-64-v2, by CPUID bit, and the baseline under it.
#[test]
fn android_finds_x86_64_v2() {
    let m = model();
    let [_, _, ecx, edx] = m.cpuid(1, 0, 0, 4);
    for (name, bit) in [("sse3", 0), ("ssse3", 9), ("cx16", 13), ("sse4.1", 19), ("sse4.2", 20), ("popcnt", 23)] {
        assert!(ecx >> bit & 1 == 1, "{name}");
    }
    for (name, bit) in [("fpu", 0), ("cx8", 8), ("cmov", 15), ("mmx", 23), ("fxsr", 24), ("sse", 25), ("sse2", 26)] {
        assert!(edx >> bit & 1 == 1, "{name}");
    }
    let [_, _, ecx, edx] = m.cpuid(0x8000_0001, 0, 0, 4);
    assert!(ecx & 1 == 1, "lahf in 64-bit mode");
    for (name, bit) in [("syscall", 11), ("nx", 20), ("long mode", 29)] {
        assert!(edx >> bit & 1 == 1, "{name}");
    }
}

/// Whole registers, so that a bit added by mistake shows: each is a promise some piece has to keep.
#[test]
fn nothing_else_is_offered() {
    let m = model();
    let bits = |list: &[u32]| list.iter().fold(0u32, |all, bit| all | 1 << bit);
    let one = m.cpuid(1, 0, 0, 1);
    assert_eq!(one[ECX], bits(&[0, 9, 13, 17, 19, 20, 21, 23, 24, 31]));
    assert_eq!(one[EDX], bits(&[0, 2, 3, 4, 5, 6, 8, 9, 11, 13, 15, 16, 19, 23, 24, 25, 26]));
    assert_eq!(m.cpuid(7, 0, 0, 1), [0, bits(&[0, 7, 9, 10, 20]), 0, bits(&[4, 26, 29])]);
    assert_eq!(m.cpuid(0x8000_0001, 0, 0, 1), [0, 0, 1, bits(&[11, 20, 26, 27, 29])]);
    // On a host that has them, SHA, AES and PCLMULQDQ, RDRAND, and RDSEED, and nothing with them: leaf 1's ECX, leaf 7's EBX.
    for (more, ecx, ebx) in [
        (m.clone().with_sha_aes(), 1 << 1 | 1 << 25, 1 << 29),
        (m.clone().with_rdrand(), 1 << 30, 0),
        (m.clone().with_rdseed(), 0, 1 << 18),
        (m.clone().with_rdseed().with_sha_aes().with_rdrand(), 1 << 1 | 1 << 25 | 1 << 30, 1 << 18 | 1 << 29),
    ] {
        for (leaf, subleaf) in [(0, 0), (1, 0), (7, 0), (7, 1), (0x8000_0001, 0)] {
            let (mut plain, offered) = (m.cpuid(leaf, subleaf, 0, 1), more.cpuid(leaf, subleaf, 0, 1));
            plain[ECX] |= if leaf == 1 { ecx } else { 0 };
            plain[EBX] |= if (leaf, subleaf) == (7, 0) { ebx } else { 0 };
            assert_eq!(offered, plain, "{leaf:#x}.{subleaf}");
        }
        assert_eq!((more.cr4_allowed(), more.efer_allowed()), (m.cr4_allowed(), m.efer_allowed()));
    }
    // No MWAIT, performance counters or XSAVE, and no second page of features.
    for (leaf, subleaf) in [(5, 0), (7, 1), (0xa, 0), (0xd, 0), (0xd, 1), (0x14, 0), (0x8000_0005, 0)] {
        assert_eq!(m.cpuid(leaf, subleaf, 0, 1), [0; 4], "{leaf:#x}.{subleaf}");
    }
}

#[test]
fn leaves_past_the_end_read_as_the_last_basic_one() {
    let m = model();
    let last = m.cpuid(0x16, 0, 0, 4);
    assert_eq!(m.cpuid(0, 0, 0, 4)[EAX], 0x16);
    assert_eq!(m.cpuid(0x8000_0000, 0, 0, 4)[EAX], 0x8000_0008);
    for leaf in [0x17, 0x1f, 0x3fff_ffff, 0x5000_0000, 0x8000_0009, 0x8000_001e, 0xffff_ffff] {
        assert_eq!(m.cpuid(leaf, 0, 0, 4), last, "{leaf:#x}");
    }
    assert_eq!(m.cpuid(0x4000_0000, 0, 0, 4), [0; 4], "no hypervisor to name");
}

#[test]
fn names() {
    let m = model();
    let bytes = |words: &[u32]| words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    let [_, b, c, d] = m.cpuid(0, 0, 0, 1);
    assert_eq!(bytes(&[b, d, c]), b"GenuineIntel");
    let brand: Vec<u8> = (0x8000_0002..=0x8000_0004).flat_map(|leaf| bytes(&m.cpuid(leaf, 0, 0, 1))).collect();
    assert_eq!(brand.len(), 48);
    assert_eq!(brand.split(|b| *b == 0).next(), Some(&b"simee virtual x86-64 CPU"[..]));
    let eax = m.cpuid(1, 0, 0, 1)[EAX];
    assert_eq!((eax >> 8 & 0xf, eax >> 16 & 0xf, eax >> 4 & 0xf, eax & 0xf), (6, 0xf, 0xf, 0));
}

/// What a guest works out from leaves 1, 4 and 0BH: one package, a core for each vCPU.
#[test]
fn topology_for_up_to_16_vcpus() {
    let m = model();
    for cpus in 1..=16 {
        for cpu in 0..cpus {
            let one = m.cpuid(1, 0, cpu, cpus);
            assert_eq!(one[EBX] >> 24, cpu);
            assert_eq!(one[EBX] >> 8 & 0xff, 8, "64-byte lines");
            assert_eq!(one[EDX] >> 28 & 1 == 1, cpus > 1);
            let ids = one[EBX] >> 16 & 0xff;
            assert!(ids >= cpus && ids.is_power_of_two());

            let (thread, core) = (m.cpuid(0xb, 0, cpu, cpus), m.cpuid(0xb, 1, cpu, cpus));
            assert_eq!(thread, [0, 1, 0x100, cpu]);
            assert_eq!(core[1..], [cpus, 0x201, cpu]);
            assert_eq!((1 << core[EAX], cpu >> core[EAX]), (ids, 0), "package 0");
            assert_eq!(m.cpuid(0xb, 2, cpu, cpus), [0, 0, 2, cpu], "the end");

            for level in 0..4 {
                let eax = m.cpuid(4, level, cpu, cpus)[EAX];
                assert_eq!((eax >> 14 & 0xfff) + 1, if level == 3 { ids } else { 1 });
                assert_eq!((eax >> 26) + 1, ids);
            }
            assert_eq!(m.cpuid(4, 4, cpu, cpus), [0; 4], "the end");
        }
    }
}

#[test]
fn cache_sizes() {
    let m = model();
    let kib = |level| {
        let [_, b, c, _] = m.cpuid(4, level, 0, 4);
        ((b >> 22) + 1) * ((b >> 12 & 0x3ff) + 1) * ((b & 0xfff) + 1) * (c + 1) / 1024
    };
    assert_eq!([kib(0), kib(1), kib(2), kib(3)], [32, 32, 1024, 16 * 1024]);
    assert_eq!(m.cpuid(0x8000_0006, 0, 0, 4)[ECX] >> 16, kib(2));
}

/// SDM 22.7.3: crystal times numerator over denominator.
#[test]
fn the_tsc_frequency_is_within_a_kilohertz() {
    for hz in [1_000_000_000u64, 2_793_437_000, 2_445_404_999, 5_700_001_000, 8_500_000_000] {
        let m = CpuModel::android(39, Some(hz));
        let [down, up, crystal, _] = m.cpuid(0x15, 0, 0, 1);
        assert_eq!(crystal, CRYSTAL_HZ);
        assert!((u64::from(crystal) * u64::from(up) / u64::from(down)).abs_diff(hz) <= 1000, "{hz}");
        assert!((crystal / 1000).checked_mul(up).is_some(), "{hz}: 32 bits hold the product in kHz");
        assert_eq!(u64::from(m.cpuid(0x16, 0, 0, 1)[EAX]), (hz + 500_000) / 1_000_000);
        assert_eq!(m.cpuid(0x8000_0007, 0, 0, 1), [0, 0, 0, 1 << 8]);
    }
}

#[test]
fn an_unsteady_tsc_is_not_called_invariant() {
    let m = CpuModel::android(39, None);
    for leaf in [0x15, 0x16, 0x8000_0007] {
        assert_eq!(m.cpuid(leaf, 0, 0, 1), [0; 4], "{leaf:#x}");
    }
}

#[test]
fn address_widths() {
    assert_eq!(model().cpuid(0x8000_0008, 0, 0, 1), [0x3027, 0, 0, 0]);
    assert_eq!((CpuModel::android(20, None).physical_bits, CpuModel::android(64, None).physical_bits), (36, 52));
}

/// Meltdown, and what else a guest would work around at a cost on every system call or branch.
#[test]
fn the_guest_needs_no_mitigation() {
    assert_eq!(msr::ARCH_CAPABILITIES, 0x0d10_e173);
    assert_eq!(msr::ARCH_CAPABILITIES & (1 << 2 | 1 << 19), 0, "RSBA and RRSBA say affected");
    assert_eq!(msr::MISC_ENABLE & 1, 1, "fast strings");
}
