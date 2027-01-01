//! The code generator of simee's own arm64 CPU translator (#6235, docs/design/arm64-translator.md):
//! guest A64 in, host A64 out, run nowhere here. `emu-a64run` runs what it makes.
//!
//! The guest and the host run the same instructions, so most are copied with their register fields
//! changed ([`map`]), and the guest's NZCV is the host's. What is written anew: branches and
//! whatever is relative to the PC, loads and stores (through a software TLB in the vCPU's
//! [`area`]), and a few system registers. Everything else ends the block, and the interpreter runs
//! it. The guest controls every input, so nothing here may panic.
//!
//! Floating point and Advanced SIMD instructions are copied too: the guest's V0 to V31 are in the
//! host's, loaded by the first block that needs them ([`Gate::load`]).
#![no_std]

extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod area;
pub mod asm;
mod block;
mod gate;
pub mod map;
#[cfg(test)]
mod tests;

pub use block::{Block, LIMIT, MAX_WORDS, NEXT_CALL, NEXT_DIRECT, NEXT_INDIRECT, NEXT_RETURN, block};
pub use emu_a64dec::Feature;
pub use gate::{Gate, gate};

/// What a block is made for, besides its address and its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mode {
    /// 0: EL0. 1 and 2: EL1 on `SP_EL1`, with PSTATE.PAN clear and set.
    pub view: u32,
    /// Loads and stores are translated: stage 1 is on and `SCTLR_EL1.A` clear.
    pub memory: bool,
    /// The stack pointer's alignment is checked (`SCTLR_EL1.SA` or `SA0`, as the level says).
    pub check_sp: bool,
    /// The optional instructions the host's CPU runs.
    pub host: Features,
    /// At EL0 only (clear at EL1): `SCTLR_EL1.DZE` lets `DC ZVA` run, and `UCI` the data cache
    /// maintenance by address.
    pub el0_zva: bool,
    pub el0_cache: bool,
}

/// A set of extensions of the architecture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Features(u64);

impl Features {
    pub const NONE: Features = Features(0);

    #[must_use]
    pub const fn with(self, feature: Feature) -> Features {
        Features(self.0 | 1 << feature as u32)
    }

    pub const fn has(self, feature: Feature) -> bool {
        self.0 & 1 << feature as u32 != 0
    }
}

/// Why translated code came out. The guest's PC says where it goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Nothing is known about the block there.
    Next,
    /// The same, through a branch that may be patched to it: its word offset is in the area.
    Link,
    /// The instruction at the PC is the interpreter's.
    Interpret,
    /// The same, because the TLB hadn't the page of the address in the area.
    Miss { view: u32, write: bool },
    /// The budget doesn't cover the block at the PC.
    Budget,
    /// `SVC` at EL0 at the PC, whose immediate is in the area: the runtime takes the exception
    /// without the interpreter.
    Svc,
    /// `ERET` at EL1 at the PC.
    Eret,
}

impl Reason {
    pub const fn code(self) -> u16 {
        match self {
            Reason::Next => 0,
            Reason::Link => 1,
            Reason::Interpret => 2,
            Reason::Budget => 3,
            Reason::Svc => 4,
            Reason::Eret => 5,
            Reason::Miss { view, write } => 8 + (view as u16) * 2 + write as u16,
        }
    }

    pub const fn from_code(code: u64) -> Option<Reason> {
        Some(match code {
            0 => Reason::Next,
            1 => Reason::Link,
            2 => Reason::Interpret,
            3 => Reason::Budget,
            4 => Reason::Svc,
            5 => Reason::Eret,
            8..=13 => Reason::Miss { view: ((code - 8) / 2) as u32, write: code & 1 != 0 },
            _ => return None,
        })
    }
}
