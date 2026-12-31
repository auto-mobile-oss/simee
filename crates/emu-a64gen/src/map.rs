//! Where each guest register is while its code runs.
//!
//! The guest has X0 to X30 and SP, the host as many, and the translator needs some: three scratch
//! registers, and SP for the vCPU's area. X18 is left alone, since macOS clears it at will. That
//! leaves 27 host registers for 32 guest values, so five guest registers stay in the area. X18
//! is one of the 27: Android's kernel keeps its shadow call stack pointer there.

use emu_a64dec::Reg;

/// The translator's scratch registers.
pub const T0: u32 = 15;
pub const T1: u32 = 16;
pub const T2: u32 = 17;

/// The host register number of the stack pointer, and of the zero register.
pub const SP: u32 = 31;
pub const ZR: u32 = 31;

/// The guest's SP, in [`HOMES`] and the area.
pub const GUEST_SP: usize = 31;

const NONE: u8 = 0xff;

/// The host register of guest register 0 to 30, and of its SP.
pub const HOMES: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, NONE, NONE, NONE, NONE, NONE, 14, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 13,
];

/// The host register of `guest` (0 to 31, 31 for SP), if it has one.
pub const fn home(guest: usize) -> Option<u32> {
    if guest < HOMES.len() && HOMES[guest] != NONE { Some(HOMES[guest] as u32) } else { None }
}

/// A decoded register's place in [`HOMES`]; `None` for the zero register.
pub fn guest(r: Reg) -> Option<usize> {
    if r == Reg::ZR {
        None
    } else if r == Reg::SP {
        Some(GUEST_SP)
    } else {
        Some(r.index())
    }
}
