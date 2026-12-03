//! The guest's EL1&0 stage-1 translation: a virtual address to the intermediate physical address
//! (IPA) guest RAM is mapped at, by walking the page tables TTBR0_EL1 or TTBR1_EL1 points to.
//!
//! What the walk honors (Arm ARM D8, "The AArch64 Virtual Memory System Architecture"):
//!
//! - The half: VA bit 55 picks TTBR1 (the kernel's, bits above it all ones) or TTBR0 (a process's,
//!   all zeros). With top-byte-ignore (TBI0/TBI1) bits 63:56 are a tag and not checked.
//! - T0SZ/T1SZ: each half is `64 - TxSZ` bits; the walk starts at the level that size needs.
//! - TG0/TG1: 4K, 16K or 64K granules (Android's 16K-page images use 16K), each level resolving
//!   `granule bits - 3` bits.
//! - EPD0/EPD1: a half whose walks are disabled faults.
//! - Table, block and page descriptors, with blocks only at the levels the granule allows.
//! - SCTLR_EL1.M clear (the MMU off, early boot): addresses are IPAs as they are.
//!
//! Not handled: 52-bit addresses (TCR.DS, LPA/LVA): [`Fault::Unsupported`]. The output address is
//! bits 47:granule of a descriptor. Permissions and access flags don't matter to a reader.

/// Reads guest physical memory: [`emu_hvf::GuestRam`], or a test's.
pub trait PhysMem {
    /// The 8 bytes at IPA `ipa`, little-endian; `None` outside RAM.
    fn read_u64(&self, ipa: u64) -> Option<u64>;
}

impl PhysMem for emu_hvf::GuestRam {
    fn read_u64(&self, ipa: u64) -> Option<u64> {
        emu_hvf::GuestRam::read_u64(self, ipa).ok()
    }
}

/// Why a translation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Outside both halves' ranges (its upper bits are neither all zeros nor all ones).
    Range,
    /// The half's walks are disabled (EPD0/EPD1).
    Disabled,
    /// An invalid descriptor, or a block where the granule allows none.
    Invalid {
        level: u8,
    },
    /// A table entry is outside guest RAM.
    Unreadable {
        level: u8,
        ipa: u64,
    },
    Unsupported(&'static str),
}

/// Output address bits 47:12; a granule's own mask narrows it.
const OA_MASK: u64 = 0x0000_ffff_ffff_f000;
/// TTBRx_EL1.BADDR, bits 47:1 (bit 0 is CnP).
const BADDR_MASK: u64 = 0x0000_ffff_ffff_fffe;

/// The EL1&0 regime's translation registers, read from a vCPU with its other registers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Translation {
    pub sctlr: u64,
    pub tcr: u64,
    pub ttbr0: u64,
    pub ttbr1: u64,
}

/// One half's walk parameters.
struct Half {
    ttbr: u64,
    /// The half's input address size: 64 - TxSZ.
    bits: u32,
    /// log2 of the granule: 12, 14 or 16.
    granule: u32,
    disabled: bool,
    tbi: bool,
    upper: bool,
}

impl Translation {
    fn mmu_on(&self) -> bool {
        self.sctlr & 1 != 0
    }

    fn half(&self, upper: bool) -> Result<Half, Fault> {
        let tcr = self.tcr;
        if tcr >> 59 & 1 != 0 {
            return Err(Fault::Unsupported("52-bit addresses (TCR_EL1.DS)"));
        }
        let (txsz, disabled, tg, tbi, ttbr) = if upper {
            (tcr >> 16 & 0x3f, tcr >> 23 & 1 != 0, tcr >> 30 & 3, tcr >> 38 & 1 != 0, self.ttbr1)
        } else {
            (tcr & 0x3f, tcr >> 7 & 1 != 0, tcr >> 14 & 3, tcr >> 37 & 1 != 0, self.ttbr0)
        };
        // TG1's encoding differs from TG0's.
        let granule = match (upper, tg) {
            (false, 0) | (true, 2) => 12,
            (false, 2) | (true, 1) => 14,
            (false, 1) | (true, 3) => 16,
            _ => return Err(Fault::Unsupported("a reserved translation granule")),
        };
        if !(16..=48).contains(&txsz) {
            return Err(Fault::Unsupported("a TxSZ outside 16..=48"));
        }
        let bits = 64 - txsz as u32;
        // A half no bigger than one granule leaves no level to walk.
        if bits <= granule {
            return Err(Fault::Unsupported("a half no bigger than its granule"));
        }
        Ok(Half { ttbr, bits, granule, disabled, tbi, upper })
    }

    /// The half `va` is in, or `Range` if its upper bits don't sign-extend into either.
    fn half_of(&self, va: u64) -> Result<Half, Fault> {
        let half = self.half(va >> 55 & 1 != 0)?;
        let top = if half.tbi { 56 } else { 64 };
        let width = top - half.bits;
        let upper_bits = (va >> half.bits) & ((1u64 << width) - 1);
        let expected = if half.upper { (1u64 << width) - 1 } else { 0 };
        if upper_bits != expected {
            return Err(Fault::Range);
        }
        Ok(half)
    }

    /// `va` with a pointer authentication code or tag cleared: its upper bits set to all ones (a
    /// kernel address) or all zeros (a process's), as `XPACI` does. A return address the guest
    /// signed (arm64 kernels and Android userspace sign them where the CPU can) points at code
    /// again. Leaves `va` as it is when the registers don't describe a valid half.
    pub fn strip(&self, va: u64) -> u64 {
        let upper = va >> 55 & 1 != 0;
        let Ok(half) = self.half(upper) else { return va };
        let low = (1u64 << half.bits) - 1;
        if upper { va | !low } else { va & low }
    }

    /// The IPA `va` translates to.
    pub fn translate(&self, mem: &impl PhysMem, va: u64) -> Result<u64, Fault> {
        if !self.mmu_on() {
            return Ok(va);
        }
        let half = self.half_of(va)?;
        if half.disabled {
            return Err(Fault::Disabled);
        }
        let g = half.granule;
        let stride = g - 3;
        let levels = (half.bits - g).div_ceil(stride);
        let start = 4 - levels;
        // The first table resolves whatever bits the levels below it leave.
        let first_bits = half.bits - g - (levels - 1) * stride;
        let first_size = 8u64 << first_bits;
        let mut table = half.ttbr & BADDR_MASK & !(first_size.max(64) - 1);
        let oa_mask = OA_MASK & !((1u64 << g) - 1);
        for level in start..=3 {
            let shift = g + (3 - level) * stride;
            let bits = if level == start { first_bits } else { stride };
            let index = (va >> shift) & ((1u64 << bits) - 1);
            let ipa = table + index * 8;
            let level = level as u8;
            let desc = mem.read_u64(ipa).ok_or(Fault::Unreadable { level, ipa })?;
            if desc & 1 == 0 {
                return Err(Fault::Invalid { level });
            }
            let is_table_or_page = desc & 2 != 0;
            let in_block = (1u64 << shift) - 1;
            if level == 3 {
                // Level 3's `0b01` is reserved.
                if !is_table_or_page {
                    return Err(Fault::Invalid { level });
                }
                return Ok(desc & oa_mask | va & in_block);
            }
            if is_table_or_page {
                table = desc & oa_mask;
                continue;
            }
            // A block: 4K granules allow them at levels 1 and 2, 16K and 64K at level 2.
            let allowed = match g {
                12 => level == 1 || level == 2,
                _ => level == 2,
            };
            if !allowed {
                return Err(Fault::Invalid { level });
            }
            return Ok(desc & oa_mask & !in_block | va & in_block);
        }
        unreachable!("level 3 always returns")
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! Page tables built in a test's guest RAM.
    use emu_hvf::GuestRam;

    use super::*;

    pub const RAM_BASE: u64 = 0x8000_0000;
    pub const RAM_LEN: u64 = 32 << 20;

    /// TCR_EL1 for 4K granules and 48-bit halves (T0SZ = T1SZ = 16), TBI0 on: Android's.
    pub const TCR_4K_48: u64 = 16 | 16 << 16 | 2 << 30 | 1 << 37;

    /// A guest RAM and a bump allocator of page-table pages in it.
    pub struct Tables {
        pub ram: GuestRam,
        next: u64,
        /// log2 of the granule.
        pub granule: u32,
        /// Input address size, both halves.
        pub bits: u32,
    }

    impl Tables {
        pub fn new(granule: u32, bits: u32) -> Tables {
            let ram = GuestRam::new(RAM_BASE, RAM_LEN).expect("ram");
            // Tables from the top 4 MiB down; data pages below.
            Tables { ram, next: RAM_BASE + RAM_LEN - (4 << 20), granule, bits }
        }

        pub fn page(&mut self) -> u64 {
            let p = self.next;
            self.next += 1 << self.granule;
            p
        }

        pub fn write_u64(&self, ipa: u64, v: u64) {
            self.ram.write(ipa, &v.to_le_bytes()).expect("write");
        }

        /// Maps the granule-sized page at `va` to `ipa` under the root table `root`, making the
        /// tables between.
        pub fn map_page(&mut self, root: u64, va: u64, ipa: u64) {
            self.map(root, va, ipa, 3);
        }

        /// Maps a block (or a page at level 3) at `level`.
        pub fn map(&mut self, root: u64, va: u64, ipa: u64, at: u32) {
            let g = self.granule;
            let stride = g - 3;
            let levels = (self.bits - g).div_ceil(stride);
            let start = 4 - levels;
            let first_bits = self.bits - g - (levels - 1) * stride;
            let mut table = root;
            for level in start..=at {
                let shift = g + (3 - level) * stride;
                let bits = if level == start { first_bits } else { stride };
                let entry = table + ((va >> shift) & ((1 << bits) - 1)) * 8;
                if level == at {
                    let kind = if level == 3 { 0b11 } else { 0b01 };
                    self.write_u64(entry, ipa | kind | 1 << 10);
                    return;
                }
                let desc = self.ram.read_u64(entry).expect("read");
                table = if desc & 1 != 0 {
                    desc & OA_MASK
                } else {
                    let next = self.page();
                    self.write_u64(entry, next | 0b11);
                    next
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    const KERNEL_VA: u64 = 0xffff_ffc0_0801_0000;
    const USER_VA: u64 = 0x0000_007f_f000_0000;

    fn regs(t: &mut Tables, tcr: u64) -> (Translation, u64, u64) {
        let (root0, root1) = (t.page(), t.page());
        (Translation { sctlr: 1, tcr, ttbr0: root0 | 0x1234 << 48, ttbr1: root1 }, root0, root1)
    }

    #[test]
    fn both_halves_translate_through_four_levels_of_4k_tables() {
        let mut t = Tables::new(12, 48);
        let (tr, root0, root1) = regs(&mut t, TCR_4K_48);
        t.map_page(root1, KERNEL_VA, RAM_BASE + 0x5000);
        t.map_page(root0, USER_VA, RAM_BASE + 0x9000);
        assert_eq!(tr.translate(&t.ram, KERNEL_VA + 0x123), Ok(RAM_BASE + 0x5123));
        assert_eq!(tr.translate(&t.ram, USER_VA + 0xff8), Ok(RAM_BASE + 0x9ff8));
        // The neighbors aren't mapped.
        assert_eq!(tr.translate(&t.ram, KERNEL_VA + 0x1000), Err(Fault::Invalid { level: 3 }));
        assert_eq!(tr.translate(&t.ram, USER_VA + 0x1000), Err(Fault::Invalid { level: 3 }));
        assert!(matches!(tr.translate(&t.ram, 0x10_0000_0000), Err(Fault::Invalid { .. })));
    }

    #[test]
    fn the_top_byte_is_a_tag_only_where_tbi_says() {
        let mut t = Tables::new(12, 48);
        let (tr, root0, root1) = regs(&mut t, TCR_4K_48);
        t.map_page(root0, USER_VA, RAM_BASE + 0x9000);
        t.map_page(root1, KERNEL_VA, RAM_BASE + 0x5000);
        // TBI0: a tagged user pointer (HWASan, MTE) translates.
        assert_eq!(tr.translate(&t.ram, USER_VA | 0xb4 << 56), Ok(RAM_BASE + 0x9000));
        // No TBI1: a kernel address with a cleared top byte is outside both halves.
        assert_eq!(tr.translate(&t.ram, KERNEL_VA & !(0xff << 56)), Err(Fault::Range));
        // Bits between the half's size and bit 55 must sign-extend.
        assert_eq!(tr.translate(&t.ram, USER_VA | 1 << 50), Err(Fault::Range));
    }

    #[test]
    fn smaller_halves_start_at_a_later_level() {
        // 39-bit halves (T0SZ = T1SZ = 25): three levels, starting at 1.
        let mut t = Tables::new(12, 39);
        let tcr = 25 | 25 << 16 | 2 << 30;
        let (tr, root0, root1) = regs(&mut t, tcr);
        let kernel = 0xffff_ffc0_1000_0000u64;
        t.map_page(root1, kernel, RAM_BASE + 0x7000);
        t.map_page(root0, 0x40_0000, RAM_BASE + 0x8000);
        assert_eq!(tr.translate(&t.ram, kernel + 8), Ok(RAM_BASE + 0x7008));
        assert_eq!(tr.translate(&t.ram, 0x40_0010), Ok(RAM_BASE + 0x8010));
        assert_eq!(tr.translate(&t.ram, 0xffff_ff00_0000_0000), Err(Fault::Range), "above a 39-bit half");
    }

    #[test]
    fn blocks_map_whole_regions_where_the_granule_allows_them() {
        let mut t = Tables::new(12, 48);
        let (tr, root0, root1) = regs(&mut t, TCR_4K_48);
        // A 2 MiB block at level 2 and a 1 GiB block at level 1.
        t.map(root1, KERNEL_VA & !0x1f_ffff, RAM_BASE + (4 << 20), 2);
        assert_eq!(tr.translate(&t.ram, KERNEL_VA + 0x42), Ok(RAM_BASE + (4 << 20) + 0x1_0042));
        t.map(root0, 0x4000_0000, 0x4000_0000, 1);
        assert_eq!(tr.translate(&t.ram, 0x4123_4567), Ok(0x4123_4567));
        // A block descriptor at level 0 is invalid with 4K granules.
        let mut t = Tables::new(12, 48);
        let (tr, root0, _) = regs(&mut t, TCR_4K_48);
        t.write_u64(root0, 0b01);
        assert_eq!(tr.translate(&t.ram, 0x1000), Err(Fault::Invalid { level: 0 }));
    }

    #[test]
    fn sixteen_k_and_sixty_four_k_granules_walk_their_own_levels() {
        // 16K, 48-bit: four levels, level 0 resolving one bit. TG0 = 0b10, TG1 = 0b01.
        let mut t = Tables::new(14, 48);
        let (tr, root0, root1) = regs(&mut t, 16 | 16 << 16 | 2 << 14 | 1 << 30);
        t.map_page(root1, KERNEL_VA, RAM_BASE + 0x4000);
        t.map_page(root0, USER_VA, RAM_BASE + 0xc000);
        assert_eq!(tr.translate(&t.ram, KERNEL_VA + 0x3ff0), Ok(RAM_BASE + 0x7ff0));
        assert_eq!(tr.translate(&t.ram, USER_VA + 4), Ok(RAM_BASE + 0xc004));
        // 64K, 48-bit: three levels from 1. TG0 = 0b01, TG1 = 0b11.
        let mut t = Tables::new(16, 48);
        let (tr, root0, root1) = regs(&mut t, 16 | 16 << 16 | 1 << 14 | 3 << 30);
        t.map_page(root1, KERNEL_VA, RAM_BASE + 0x20000);
        t.map_page(root0, USER_VA, RAM_BASE + 0x30000);
        assert_eq!(tr.translate(&t.ram, KERNEL_VA + 0xfff8), Ok(RAM_BASE + 0x2fff8));
        assert_eq!(tr.translate(&t.ram, USER_VA + 0x10), Ok(RAM_BASE + 0x30010));
    }

    #[test]
    fn faults_say_why_and_nothing_panics() {
        let mut t = Tables::new(12, 48);
        let (mut tr, root0, root1) = regs(&mut t, TCR_4K_48);
        t.map_page(root1, KERNEL_VA, RAM_BASE);
        // EPD1 disables the upper half's walks.
        tr.tcr |= 1 << 23;
        assert_eq!(tr.translate(&t.ram, KERNEL_VA), Err(Fault::Disabled));
        tr.tcr &= !(1 << 23);
        // A table pointer outside RAM.
        t.write_u64(root0, 0x10_0000_0000 | 0b11);
        assert!(matches!(tr.translate(&t.ram, 0x1000), Err(Fault::Unreadable { level: 1, .. })));
        // A TTBR outside RAM.
        let off = Translation { ttbr0: 0x1000, ..tr };
        assert!(matches!(off.translate(&t.ram, 0x1000), Err(Fault::Unreadable { level: 0, .. })));
        // DS and reserved granules.
        assert!(matches!(Translation { tcr: TCR_4K_48 | 1 << 59, ..tr }.translate(&t.ram, 0), Err(Fault::Unsupported(_))));
        assert!(matches!(Translation { tcr: TCR_4K_48 | 3 << 14, ..tr }.translate(&t.ram, 0), Err(Fault::Unsupported(_))));
        assert!(matches!(Translation { tcr: 8, ..tr }.translate(&t.ram, 0), Err(Fault::Unsupported(_))));
        // A 16-bit half with 64K granules: nothing left to walk.
        assert!(matches!(Translation { tcr: 48 | 1 << 14, ..tr }.translate(&t.ram, 0), Err(Fault::Unsupported(_))));
        // Pseudo-random registers, addresses and table contents: a result every time, no panic.
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for i in 0..2_000u64 {
            t.write_u64(root0 + (i % 512) * 8, next());
            t.write_u64(root1 + (i % 512) * 8, next() & 0x0000_ffff_ffff_ffff | 0b11);
            let r = Translation { sctlr: 1, tcr: next(), ttbr0: root0 | next() & 1, ttbr1: root1 };
            let _ = r.translate(&t.ram, next());
            let _ = Translation { tcr: TCR_4K_48 | next() & 0x3f, ..r }.translate(&t.ram, next());
        }
        // Every TCR value and address either translates or faults.
        for tcr in [0u64, u64::MAX, 0x3f, 0x3f << 16, TCR_4K_48 ^ (1 << 38)] {
            let r = Translation { tcr, ..tr };
            for va in [0, u64::MAX, KERNEL_VA, USER_VA] {
                let _ = r.translate(&t.ram, va);
                let _ = r.strip(va);
            }
        }
    }

    #[test]
    fn with_the_mmu_off_an_address_is_an_ipa() {
        let tr = Translation { sctlr: 0, ..Translation::default() };
        let t = Tables::new(12, 48);
        assert_eq!(tr.translate(&t.ram, RAM_BASE + 8), Ok(RAM_BASE + 8));
    }

    #[test]
    fn strip_clears_a_pointer_authentication_code() {
        let tr = Translation { sctlr: 1, tcr: TCR_4K_48, ..Translation::default() };
        // PAC bits sit above the half's 48 bits.
        assert_eq!(tr.strip(0x12aa_ffc0_0801_1234), 0xffff_ffc0_0801_1234);
        assert_eq!(tr.strip(0x0013_007f_f000_1000), 0x0000_007f_f000_1000);
        assert_eq!(tr.strip(KERNEL_VA), KERNEL_VA);
        assert_eq!(tr.strip(USER_VA), USER_VA);
    }
}
