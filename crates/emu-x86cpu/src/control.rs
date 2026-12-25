//! The bits of CR0, CR4, EFER and RFLAGS, and what a write to each may change.
//!
//! The setters check a write and store it, or leave the state alone and return the exception. The
//! caller has checked CPL, and drops what [`emu_x86walk::tlb`] says from the TLB with the values before
//! and after.

use crate::{CpuModel, CpuState, Exception, seg};

/// CR0 (SDM 2.5).
pub mod cr0 {
    pub const PE: u64 = 1 << 0;
    pub const MP: u64 = 1 << 1;
    pub const EM: u64 = 1 << 2;
    pub const TS: u64 = 1 << 3;
    /// Always 1.
    pub const ET: u64 = 1 << 4;
    pub const NE: u64 = 1 << 5;
    pub const WP: u64 = emu_x86walk::CR0_WP;
    pub const AM: u64 = 1 << 18;
    pub const NW: u64 = 1 << 29;
    pub const CD: u64 = 1 << 30;
    pub const PG: u64 = emu_x86walk::CR0_PG;
    /// Every defined bit; writes to the others below bit 32 are ignored.
    pub const DEFINED: u64 = PE | MP | EM | TS | ET | NE | WP | AM | NW | CD | PG;
}

/// The CR4 bits this CPU may have (SDM 2.5). [`crate::CpuModel::cr4_allowed`] has the ones it does.
pub mod cr4 {
    pub const TSD: u64 = 1 << 2;
    pub const DE: u64 = 1 << 3;
    pub const PSE: u64 = emu_x86walk::CR4_PSE;
    pub const PAE: u64 = emu_x86walk::CR4_PAE;
    pub const PGE: u64 = emu_x86walk::CR4_PGE;
    pub const PCE: u64 = 1 << 8;
    pub const OSFXSR: u64 = 1 << 9;
    pub const OSXMMEXCPT: u64 = 1 << 10;
    pub const FSGSBASE: u64 = 1 << 16;
    pub const PCIDE: u64 = emu_x86walk::CR4_PCIDE;
    pub const SMEP: u64 = emu_x86walk::CR4_SMEP;
    pub const SMAP: u64 = emu_x86walk::CR4_SMAP;
}

/// `IA32_EFER` (SDM table 2-1).
pub mod efer {
    pub const SCE: u64 = 1 << 0;
    pub const LME: u64 = 1 << 8;
    pub const LMA: u64 = 1 << 10;
    pub const NXE: u64 = emu_x86walk::EFER_NXE;
}

/// RFLAGS (SDM 2.3, figure 2-5).
pub mod rflags {
    pub const CF: u64 = 1 << 0;
    /// Always 1.
    pub const ONE: u64 = 1 << 1;
    pub const PF: u64 = 1 << 2;
    pub const AF: u64 = 1 << 4;
    pub const ZF: u64 = 1 << 6;
    pub const SF: u64 = 1 << 7;
    pub const TF: u64 = 1 << 8;
    pub const IF: u64 = 1 << 9;
    pub const DF: u64 = 1 << 10;
    pub const OF: u64 = 1 << 11;
    pub const IOPL: u64 = 3 << 12;
    pub const NT: u64 = 1 << 14;
    pub const RF: u64 = 1 << 16;
    pub const VM: u64 = 1 << 17;
    pub const AC: u64 = emu_x86walk::RFLAGS_AC;
    pub const VIF: u64 = 1 << 19;
    pub const VIP: u64 = 1 << 20;
    pub const ID: u64 = 1 << 21;
    /// The six flags arithmetic writes.
    pub const ARITHMETIC: u64 = CF | PF | AF | ZF | SF | OF;
    /// Every defined bit. The others read 0, but for [`ONE`], and writes to them are ignored.
    pub const DEFINED: u64 = ARITHMETIC | TF | IF | DF | IOPL | NT | RF | VM | AC | VIF | VIP | ID;

    /// `value` with the bits that aren't flags as they always are.
    pub const fn fixed(value: u64) -> u64 {
        value & DEFINED | ONE
    }
}

const GP: Exception = Exception::protection(0);

impl CpuState {
    /// MOV to CR0, and LMSW and CLTS by the value they make. Sets EFER.LMA when paging goes on or off
    /// in IA-32e mode (SDM 5.1.1, note 2).
    ///
    /// #GP(0) for: a bit in 63:32 (SDM 2.5); PG without PE, or NW without CD (SDM 7.15, interrupt 13);
    /// PG going on with EFER.LME and without CR4.PAE (SDM 5.1.2), or with a 64-bit CS or a 16-bit TSS
    /// (SDM 12.8.5); PG going off in 64-bit mode or with CR4.PCIDE (SDM 5.1.2, note 1).
    pub fn set_cr0(&mut self, value: u64) -> Result<(), Exception> {
        if value >> 32 != 0 {
            return Err(GP);
        }
        let new = value & cr0::DEFINED | cr0::ET;
        if new & cr0::PG != 0 && new & cr0::PE == 0 || new & cr0::NW != 0 && new & cr0::CD == 0 {
            return Err(GP);
        }
        let was_paging = self.cr0 & cr0::PG != 0;
        let paging = new & cr0::PG != 0;
        let long = self.msr.efer & efer::LME != 0;
        if paging && !was_paging && long {
            let short_tss = matches!(self.tr.kind(), 1 | 3);
            if self.cr4 & cr4::PAE == 0 || self.seg[seg::CS].long() || short_tss {
                return Err(GP);
            }
        }
        if !paging && was_paging && (self.is_64bit() || self.cr4 & cr4::PCIDE != 0) {
            return Err(GP);
        }
        self.msr.efer = with(self.msr.efer, efer::LMA, paging && long);
        self.cr0 = new;
        Ok(())
    }

    /// MOV to CR3. Bit 63 of the source says what stays in the TLB, and isn't stored (SDM 5.10.4.1).
    ///
    /// #GP(0) for a bit the physical address width leaves out (SDM 2.5), which bit 63 is while
    /// CR4.PCIDE is clear. Bits 11:0 are never refused: without PCIDE all but PWT and PCD are ignored.
    /// The page-directory pointers of 32-bit PAE paging aren't loaded: `emu-x86walk` has only long mode.
    pub fn set_cr3(&mut self, model: &CpuModel, value: u64) -> Result<(), Exception> {
        let address = if self.cr4 & cr4::PCIDE != 0 { value & !(1 << 63) } else { value };
        if address >> model.physical_bits.min(63) != 0 {
            return Err(GP);
        }
        self.cr3 = address;
        Ok(())
    }

    /// MOV to CR4.
    ///
    /// #GP(0) for a bit the model doesn't offer (SDM 2.5 and 2.5.1); PAE going off in long mode (SDM
    /// 5.1.2); PCIDE going on outside it or with a PCID in CR3 (SDM 5.10.1).
    pub fn set_cr4(&mut self, model: &CpuModel, value: u64) -> Result<(), Exception> {
        let on = value & !self.cr4;
        let off = self.cr4 & !value;
        if value & !model.cr4_allowed() != 0
            || off & cr4::PAE != 0 && self.in_long_mode()
            || on & cr4::PCIDE != 0 && (!self.in_long_mode() || self.cr3 & 0xfff != 0)
        {
            return Err(GP);
        }
        self.cr4 = value;
        Ok(())
    }

    /// WRMSR to `IA32_EFER`. LMA is the CPU's: what the guest writes there is ignored (SDM 5.1.1, note
    /// 2; APM 3.1.7 has AMD's CPUs refuse a change).
    ///
    /// #GP(0) for a bit the model doesn't offer (SDM table 2-1), and for a change of LME while paging is
    /// on (SDM 5.1.2).
    pub fn set_efer(&mut self, model: &CpuModel, value: u64) -> Result<(), Exception> {
        let changed = value ^ self.msr.efer;
        if value & !model.efer_allowed() != 0 || changed & efer::LME != 0 && self.cr0 & cr0::PG != 0 {
            return Err(GP);
        }
        self.msr.efer = value & !efer::LMA | self.msr.efer & efer::LMA;
        Ok(())
    }

    /// The flags POPF loads from the stack with an operand of `size` bytes; it clears RF, and leaves the
    /// rest (SDM 2B, POPF, "Effect of POPF/POPFD on the EFLAGS Register"). In virtual-8086 mode it is
    /// #GP(0) below IOPL 3, since the model has no VME.
    ///
    /// IRET restores more: this isn't its mask.
    pub fn popf_mask(&self, size: u8) -> Result<u64, Exception> {
        let iopl = (self.rflags >> 12 & 3) as u8;
        if self.is_virtual_8086() && iopl < 3 {
            return Err(GP);
        }
        let mut mask = rflags::DEFINED & !(rflags::RF | rflags::VM | rflags::VIF | rflags::VIP);
        let cpl = self.cpl();
        if cpl > 0 {
            mask &= !rflags::IOPL;
        }
        if cpl > iopl {
            mask &= !rflags::IF;
        }
        Ok(if size == 2 { mask & 0xffff } else { mask })
    }
}

const fn with(value: u64, bit: u64, on: bool) -> u64 {
    if on { value | bit } else { value & !bit }
}
