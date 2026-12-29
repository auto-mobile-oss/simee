//! Exceptions and the other events a CPU delivers through its IDT.

/// An exception, before it is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exception {
    pub vector: u8,
    /// Pushed on the handler's stack, for the vectors that have one (SDM table 7-1).
    pub code: Option<u32>,
    /// For CR2.
    pub address: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Exception(Exception),
    /// `int n`, and the length of the instruction.
    Software(u8, u8),
    Interrupt(u8),
    Nmi,
}

/// The vectors a CPU of this model raises (SDM table 7-1). Not here: #MC, #CP and #VE, whose features
/// it doesn't have, and the two the manual reserves.
pub mod vector {
    pub const DE: u8 = 0;
    pub const DB: u8 = 1;
    pub const NMI: u8 = 2;
    pub const BP: u8 = 3;
    pub const OF: u8 = 4;
    pub const BR: u8 = 5;
    pub const UD: u8 = 6;
    pub const NM: u8 = 7;
    pub const DF: u8 = 8;
    pub const TS: u8 = 10;
    pub const NP: u8 = 11;
    pub const SS: u8 = 12;
    pub const GP: u8 = 13;
    pub const PF: u8 = 14;
    pub const MF: u8 = 16;
    pub const AC: u8 = 17;
    pub const XM: u8 = 19;
}

impl Exception {
    const fn plain(vector: u8) -> Exception {
        Exception { vector, code: None, address: None }
    }

    const fn coded(vector: u8, code: u32) -> Exception {
        Exception { vector, code: Some(code), address: None }
    }

    /// #DE: a division by zero, or a quotient that doesn't fit.
    pub const fn divide() -> Exception {
        Exception::plain(vector::DE)
    }

    /// #DB. The caller sets DR6.
    pub const fn debug() -> Exception {
        Exception::plain(vector::DB)
    }

    /// #UD.
    pub const fn undefined() -> Exception {
        Exception::plain(vector::UD)
    }

    /// #NM: CR0.TS or CR0.EM keeps the instruction from the FPU.
    pub const fn no_fpu() -> Exception {
        Exception::plain(vector::NM)
    }

    /// #DF, whose code is always 0.
    pub const fn double_fault() -> Exception {
        Exception::coded(vector::DF, 0)
    }

    /// #TS, with a selector.
    pub const fn invalid_tss(code: u32) -> Exception {
        Exception::coded(vector::TS, code)
    }

    /// #NP, with a selector.
    pub const fn not_present(code: u32) -> Exception {
        Exception::coded(vector::NP, code)
    }

    /// #SS, with a selector or 0.
    pub const fn stack(code: u32) -> Exception {
        Exception::coded(vector::SS, code)
    }

    /// #GP, with a selector or 0.
    pub const fn protection(code: u32) -> Exception {
        Exception::coded(vector::GP, code)
    }

    /// #PF at `address`, with the code [`emu_x86walk::fault_code`] builds.
    pub const fn page_fault(code: u32, address: u64) -> Exception {
        Exception { vector: vector::PF, code: Some(code), address: Some(address) }
    }

    /// #MF: a pending x87 exception.
    pub const fn x87() -> Exception {
        Exception::plain(vector::MF)
    }

    /// #AC, whose code is 0 (SDM 7.15, "Interrupt 17").
    pub const fn alignment() -> Exception {
        Exception::coded(vector::AC, 0)
    }

    /// #XM: an unmasked SSE exception, while CR4.OSXMMEXCPT is set; otherwise it is #UD.
    pub const fn simd() -> Exception {
        Exception::plain(vector::XM)
    }
}
