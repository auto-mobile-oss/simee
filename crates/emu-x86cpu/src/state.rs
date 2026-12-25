//! The registers, in a C layout that generated code addresses by offset ([`crate::offset`]).

use crate::{SIGNATURE, cr0, rflags};

/// One vCPU's registers. The generator addresses fields by offset, so the layout is C's.
#[repr(C, align(64))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuState {
    /// In encoding order: rax rcx rdx rbx rsp rbp rsi rdi r8 to r15.
    pub gpr: [u64; 16],
    pub rip: u64,
    /// All of RFLAGS.
    pub rflags: u64,
    /// An FXSAVE64 image.
    pub fpu: Fpu,
    /// es cs ss ds fs gs, the order of their encoding: [`seg`] has the numbers.
    pub seg: [Segment; 6],
    pub ldt: Segment,
    pub tr: Segment,
    pub gdt: Table,
    pub idt: Table,
    pub cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub cr4: u64,
    /// By number; 4 and 5 are never stored to, since they alias 6 and 7 or raise #UD (SDM 20.2.2).
    pub dr: [u64; 8],
    pub msr: Msrs,
    pub blocked: Blocked,
    pub activity: Activity,
}

/// The x87, MMX and SSE registers as FXSAVE64 stores them (SDM 2A, FXSAVE).
#[repr(C, align(16))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fpu(pub [u8; 512]);

/// A segment register with its hidden part.
///
/// `attrs` is the descriptor's bits 55:40 with the limit's four bits zero: type 3:0, S 4, DPL 6:5,
/// P 7, AVL 12, L 13, D/B 14, G 15. `limit` is in bytes, the G bit already applied.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segment {
    pub selector: u16,
    pub attrs: u16,
    pub limit: u32,
    pub base: u64,
}

/// GDTR or IDTR.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub base: u64,
    pub limit: u16,
}

/// The MSRs the CPU itself uses. The FS and GS bases are the segments'.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Msrs {
    pub efer: u64,
    pub star: u64,
    pub lstar: u64,
    pub cstar: u64,
    pub sfmask: u64,
    pub kernel_gs_base: u64,
    pub sysenter_cs: u64,
    pub sysenter_esp: u64,
    pub sysenter_eip: u64,
    pub pat: u64,
    pub tsc_aux: u64,
    /// Added to the host's counter.
    pub tsc_offset: u64,
    /// `IA32_SPEC_CTRL`. Stored for the guest to read back; it changes nothing ([`crate::msr`]).
    pub spec_ctrl: u64,
}

/// What holds interrupts back for one instruction, or until `iret`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Blocked {
    /// The instruction after an `sti` that set IF (SDM 7.8.1).
    pub after_sti: bool,
    /// The instruction after a load of SS (SDM 7.8.3).
    pub after_mov_ss: bool,
    /// An NMI's handler runs, until the next `iret`, even one that faults (SDM 7.7.2).
    pub nmi: bool,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Running,
    /// After `hlt`.
    Halted,
    /// After INIT, until a startup IPI.
    WaitForSipi,
    /// After a triple fault.
    Shutdown,
}

/// Indexes of [`CpuState::seg`], the numbers instructions encode (SDM 2A 3.1.1.3, Sreg).
pub mod seg {
    pub const ES: usize = 0;
    pub const CS: usize = 1;
    pub const SS: usize = 2;
    pub const DS: usize = 3;
    pub const FS: usize = 4;
    pub const GS: usize = 5;
}

impl Segment {
    /// The descriptor's type field.
    pub const fn kind(&self) -> u8 {
        (self.attrs & 0xf) as u8
    }

    /// S: a code or data segment, not a system one.
    pub const fn code_or_data(&self) -> bool {
        self.attrs & 1 << 4 != 0
    }

    pub const fn dpl(&self) -> u8 {
        (self.attrs >> 5 & 3) as u8
    }

    pub const fn present(&self) -> bool {
        self.attrs & 1 << 7 != 0
    }

    /// L: 64-bit code.
    pub const fn long(&self) -> bool {
        self.attrs & 1 << 13 != 0
    }

    /// D/B: 32-bit code, or a 32-bit stack.
    pub const fn big(&self) -> bool {
        self.attrs & 1 << 14 != 0
    }
}

/// Offsets in the FXSAVE image (SDM 2A, FXSAVE, "Non-64-Bit-Mode Layout" and the ones after it).
const FCW: usize = 0;
const FTW: usize = 4;
const MXCSR: usize = 24;
const MXCSR_MASK: usize = 28;

impl Fpu {
    /// The registers after RESET (SDM table 12-1): every register +0.0, FCW 0040H, tags 5555H and
    /// MXCSR 1F80H. FXSAVE keeps one bit a register for the tags: 1 when it isn't empty. The mask is
    /// every MXCSR bit, DAZ included.
    pub const fn reset() -> Fpu {
        let mut image = [0; 512];
        image[FCW] = 0x40;
        image[FTW] = 0xff;
        image[MXCSR] = 0x80;
        image[MXCSR + 1] = 0x1f;
        image[MXCSR_MASK] = 0xff;
        image[MXCSR_MASK + 1] = 0xff;
        Fpu(image)
    }

    pub const fn mxcsr(&self) -> u32 {
        u32::from_le_bytes([self.0[MXCSR], self.0[MXCSR + 1], self.0[MXCSR + 2], self.0[MXCSR + 3]])
    }
}

impl CpuState {
    /// The state after RESET (SDM table 12-1): real mode at FFFFFFF0H. The boot CPU runs from there;
    /// the others wait for a startup IPI (SDM 11.4). The machine then sets what firmware would have.
    pub fn reset(bsp: bool) -> CpuState {
        let data = Segment { selector: 0, attrs: 0x93, limit: 0xffff, base: 0 };
        let mut state = CpuState {
            gpr: [0; 16],
            rip: 0xfff0,
            rflags: rflags::ONE,
            fpu: Fpu::reset(),
            seg: [data; 6],
            // The table says "present, R/W" for both. These are the types a VM entry asks of them
            // (SDM 29.3.1.2): an LDT, and a busy TSS that isn't a 16-bit one, which would stop the
            // guest from entering long mode before it loads its own.
            ldt: Segment { attrs: 0x82, ..data },
            tr: Segment { attrs: 0x8b, ..data },
            gdt: Table { base: 0, limit: 0xffff },
            idt: Table { base: 0, limit: 0xffff },
            cr0: cr0::CD | cr0::NW | cr0::ET,
            cr2: 0,
            cr3: 0,
            cr4: 0,
            dr: [0, 0, 0, 0, 0, 0, 0xffff_0ff0, 0x400],
            msr: Msrs { pat: crate::msr::PAT_RESET, ..Msrs::default() },
            blocked: Blocked::default(),
            activity: if bsp { Activity::Running } else { Activity::WaitForSipi },
        };
        // EDX: the CPU's signature.
        state.gpr[2] = SIGNATURE as u64;
        state.seg[seg::CS] = Segment { selector: 0xf000, base: 0xffff_0000, ..data };
        state
    }
}
