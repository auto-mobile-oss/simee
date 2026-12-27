//! What the registers make of the CPU: its privilege, its paging, and the mode of the code it runs.

use emu_x86walk::{Cpu, Paging};

use crate::{CpuModel, CpuState, Segment, cr0, cr4, efer, rflags, seg};

/// The default operand and address size of code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodeSize {
    Bits16,
    Bits32,
    Bits64,
}

/// Everything besides the bytes that decides what a block's code is.
///
/// Two states with equal modes may run the same translation. What the mode leaves out, a block can't
/// have built in: the TLB check covers CR0.WP, SMEP and the page tables, a block doesn't start with
/// RFLAGS.TF or a hardware breakpoint on, and the interpreter runs what depends on anything else
/// (IOPL, CR4.PCE, segment limits). Bits 12:0 and 14 are used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CodeMode(pub u32);

impl CodeMode {
    /// Bits 1:0, the code size: 0, 1 and 2 for 16, 32 and 64.
    const SIZE: u32 = 3;
    /// Bits 3:2, the CPL.
    const CPL_SHIFT: u32 = 2;
    /// Kernel code may touch user pages: between `stac` and `clac`, or with CR4.SMAP off.
    pub const USER_PAGES: u32 = 1 << 4;
    /// Misaligned data raises #AC: CPL 3 with CR0.AM and RFLAGS.AC (SDM 2.5, CR0.AM).
    pub const ALIGN: u32 = 1 << 5;
    /// Every segment but FS and GS starts at 0 and has no limit that matters.
    pub const FLAT: u32 = 1 << 6;
    pub const TS: u32 = 1 << 7;
    pub const EM: u32 = 1 << 8;
    /// CR0.MP: `wait` obeys TS (SDM table 2-2).
    pub const MP: u32 = 1 << 9;
    /// CR4.OSFXSR: without it most SSE instructions are #UD.
    pub const SSE: u32 = 1 << 10;
    /// `rdtsc` is #GP: CR4.TSD outside CPL 0.
    pub const NO_TSC: u32 = 1 << 11;
    /// CR4.FSGSBASE: without it `rdfsbase` and its kin are #UD.
    pub const FSGSBASE: u32 = 1 << 12;
    /// No state has it: in the key of a block in which every access has its own TLB check (`emu_x86gen::ExitKind::Alone`).
    pub const ALONE: u32 = 1 << 14;

    /// The mode of the state that such a block runs in.
    pub const fn own(self) -> CodeMode {
        CodeMode(self.0 & !Self::ALONE)
    }

    pub const fn size(self) -> CodeSize {
        match self.0 & Self::SIZE {
            0 => CodeSize::Bits16,
            1 => CodeSize::Bits32,
            _ => CodeSize::Bits64,
        }
    }

    pub const fn cpl(self) -> u8 {
        (self.0 >> Self::CPL_SHIFT & 3) as u8
    }

    /// Whether every flag in `flags` is set.
    pub const fn has(self, flags: u32) -> bool {
        self.0 & flags == flags
    }
}

impl CpuState {
    /// The current privilege level: the DPL in SS's hidden part (SDM 27.4.1), in every mode.
    ///
    /// It holds if whoever loads SS keeps it: real mode's segments have DPL 0, virtual-8086 mode's 3,
    /// and the null SS that a 64-bit interrupt or `iret` loads (SDM 7.14.4) keeps the new CPL there.
    pub fn cpl(&self) -> u8 {
        self.seg[seg::SS].dpl()
    }

    /// EFER.LMA: 64-bit or compatibility mode.
    pub fn in_long_mode(&self) -> bool {
        self.msr.efer & efer::LMA != 0
    }

    /// 64-bit mode (SDM 12.8.5.3).
    pub fn is_64bit(&self) -> bool {
        self.in_long_mode() && self.seg[seg::CS].long()
    }

    /// Virtual-8086 mode, which long mode doesn't have.
    pub fn is_virtual_8086(&self) -> bool {
        self.cr0 & cr0::PE != 0 && self.rflags & rflags::VM != 0 && !self.in_long_mode()
    }

    /// The size of the code CS holds (SDM 12.8.5.3).
    pub fn code_size(&self) -> CodeSize {
        if self.is_64bit() {
            CodeSize::Bits64
        } else if self.seg[seg::CS].big() {
            CodeSize::Bits32
        } else {
            CodeSize::Bits16
        }
    }

    /// What a block at RIP is translated for.
    pub fn code_mode(&self) -> CodeMode {
        let cpl = self.cpl();
        let ac = self.rflags & rflags::AC != 0;
        let size = match self.code_size() {
            CodeSize::Bits16 => 0,
            CodeSize::Bits32 => 1,
            CodeSize::Bits64 => 2,
        };
        let flags = [
            (CodeMode::USER_PAGES, cpl < 3 && (ac || self.cr4 & cr4::SMAP == 0)),
            (CodeMode::ALIGN, cpl == 3 && ac && self.cr0 & cr0::AM != 0),
            (CodeMode::FLAT, self.is_flat()),
            (CodeMode::TS, self.cr0 & cr0::TS != 0),
            (CodeMode::EM, self.cr0 & cr0::EM != 0),
            (CodeMode::MP, self.cr0 & cr0::MP != 0),
            (CodeMode::SSE, self.cr4 & cr4::OSFXSR != 0),
            (CodeMode::NO_TSC, cpl > 0 && self.cr4 & cr4::TSD != 0),
            (CodeMode::FSGSBASE, self.cr4 & cr4::FSGSBASE != 0),
        ];
        let bits = flags.iter().filter(|(_, on)| *on).fold(0, |all, (bit, _)| all | bit);
        CodeMode(size | u32::from(cpl) << CodeMode::CPL_SHIFT | bits)
    }

    /// The registers' part in a page walk. Only for long mode with paging on.
    pub fn paging(&self, model: &CpuModel) -> Paging {
        let cpu = Cpu { physical_bits: model.physical_bits, huge_pages: model.huge_pages() };
        Paging::new(cpu, self.cr0, self.cr3, self.cr4, self.msr.efer, self.rflags)
    }

    /// 64-bit mode ignores CS, DS, ES and SS (SDM 3.2.4). Elsewhere each has to be a present segment from
    /// 0 to 4 GiB that allows what code does with it, and the stack 32-bit: anything less may fault or
    /// wrap, and real mode's never are.
    fn is_flat(&self) -> bool {
        if self.is_64bit() {
            return true;
        }
        let whole = |s: &Segment| s.present() && s.code_or_data() && s.base == 0 && s.limit == u32::MAX;
        // Data types: 1000B is code, 0100B grows down, 0010B is writable. Code: 0010B is readable.
        let data = |s: &Segment| whole(s) && s.kind() & 0b1110 == 0b0010;
        let cs = &self.seg[seg::CS];
        let ss = &self.seg[seg::SS];
        whole(cs) && cs.kind() & 0b1010 == 0b1010 && data(ss) && ss.big() && data(&self.seg[seg::DS]) && data(&self.seg[seg::ES])
    }
}
