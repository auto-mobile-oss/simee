//! Which host register holds each guest register, and the scratch ones (docs/design/x86-translator.md
//! section 1). One map for every block, so linked blocks need no moves between them.

use emu_x86cpu::offset;

use crate::emit::Rm;

/// The translator's own. A memory operand's address goes in the first.
pub(crate) const SCRATCH: u8 = 10;
pub(crate) const SCRATCH2: u8 = 11;
/// Guest rsp. The host's is the stack of return addresses.
pub(crate) const STACK: u8 = 13;

/// Guest registers by number.
pub(crate) const RAX: u8 = 0;
pub(crate) const RCX: u8 = 1;
pub(crate) const RDX: u8 = 2;
pub(crate) const RSP: u8 = 4;
pub(crate) const RBP: u8 = 5;
pub(crate) const RSI: u8 = 6;
pub(crate) const RDI: u8 = 7;

/// Where a guest register lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Home {
    Host(u8),
    /// In the vCPU's area: the host register of the same number has another job.
    Area(Rm),
}

pub(crate) const fn home(guest: u8) -> Home {
    match guest {
        RSP => Home::Host(STACK),
        SCRATCH | SCRATCH2 | STACK => Home::Area(Rm::area(crate::area::STATE + offset::GPR + 8 * guest as usize)),
        _ => Home::Host(guest),
    }
}

/// The set with one register, as a bit.
pub(crate) const fn bit(guest: u8) -> u16 {
    1 << guest
}
