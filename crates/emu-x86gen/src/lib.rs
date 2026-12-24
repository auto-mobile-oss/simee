//! The code generator of simee's own CPU translator (#4827, docs/design/x86-translator.md sections 1
//! to 3 and 8): a block of guest code in, x86-64 host bytes out, with what the cache needs to link the
//! block and the runtime to find the guest instruction behind a fault. It emits bytes and runs none, so
//! it builds and is tested on every host.
//!
//! Not built yet: these are the signatures the pieces of the design's section 9 fill in, so that they
//! can be written at once. [`generate`] translates nothing: it answers [`Interpret`], which is always a right
//! answer.

mod alu;
mod emit;
mod flags;
mod flow;
mod group;
mod link;
mod mem;
mod regs;
mod vector;

use emu_x86cpu::CodeMode;
use emu_x86dec::Model;

/// What a block is found by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// The linear address of its first instruction.
    pub pc: u64,
    /// The physical page's address.
    pub frame: u64,
    pub mode: CodeMode,
}

/// Host instructions the generator may use besides x86-64-v2.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostCpu {
    pub bmi2: bool,
}

/// A block's host code, before it has an address.
#[derive(Clone, Debug, Default)]
pub struct Unit {
    pub code: Vec<u8>,
    /// Bytes of guest code it came from, from [`Key::pc`] on.
    pub source_len: u16,
    pub exits: Vec<Exit>,
    /// In order of `host`: from here on, a fault belongs to this guest instruction.
    pub points: Vec<Point>,
}

/// A place the block goes on from, unlinked until the cache patches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    /// Offset of the 32-bit displacement to patch, a multiple of 4.
    pub at: u32,
    pub kind: ExitKind,
    /// The guest address it goes to; 0 for [`ExitKind::Return`] and [`ExitKind::Indirect`].
    pub target: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitKind {
    SamePage,
    OtherPage,
    Return,
    Indirect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub host: u32,
    /// From [`Key::pc`].
    pub guest: u16,
    pub flags: FlagsAt,
}

/// Where the guest's arithmetic flags are. Registers are guest registers by number, sizes in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagsAt {
    /// In the host's flags.
    Host,
    /// In the area, at [`area::SAVED_FLAGS`].
    Saved,
    /// Those of `cmp a, b`.
    Compare { a: u8, b: Term, size: u8 },
    /// Those of `test a, b`.
    Test { a: u8, b: Term, size: u8 },
    /// Those of the `add` of `term` that left `result`.
    Added { result: u8, term: i32, size: u8 },
    /// Those of the logic operation that left `result`.
    Logic { result: u8, size: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Term {
    Reg(u8),
    Imm(i32),
}

/// The first instruction can't be translated: interpret it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interpret;

/// Translates from `key.pc`, whose bytes up to the end of the page are `source`.
///
/// Not built yet: every block is for the interpreter.
pub fn generate(_: HostCpu, _: &Model, _: &Key, _: &[u8], _: &mut Unit) -> Result<(), Interpret> {
    Err(Interpret)
}

/// Offsets in a vCPU's area that generated code uses.
pub mod area {
    /// The [`emu_x86cpu::CpuState`]; [`emu_x86cpu::offset`] has its fields.
    pub const STATE: usize = 0;
    /// The word a poll reads.
    pub const REQUEST: usize = 0x800;
    pub const SAVED_FLAGS: usize = 0x808;
    /// The kept TLB entry for the stack: the kernel's and the user's.
    pub const STACK_ENTRY: [usize; 2] = [0x840, 0x860];
    /// 512 TLB entries of 32 bytes.
    pub const KERNEL_TLB: usize = 0x1000;
    /// The numbers of the pages that hold code.
    pub const KERNEL_PAGES: usize = 0x5000;
    /// The jump cache: 1,024 pairs of a guest and a host address.
    pub const KERNEL_JUMPS: usize = 0x6000;
    /// The current process's part, which has the same three tables. What comes before it is mapped again
    /// in front of every process's.
    pub const USER: usize = 0xa000;
    pub const USER_TLB: usize = USER;
    pub const USER_PAGES: usize = USER + 0x4000;
    pub const USER_JUMPS: usize = USER + 0x5000;
    pub const LEN: usize = USER + 0x9000;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_areas_parts_do_not_overlap() {
        const { assert!(area::STATE + size_of::<emu_x86cpu::CpuState>() <= area::REQUEST) };
        let (tlb, jumps) = (512 * 32, 1024 * 16);
        assert_eq!(area::KERNEL_TLB + tlb, area::KERNEL_PAGES);
        assert_eq!(area::KERNEL_JUMPS + jumps, area::USER);
        assert_eq!(area::USER_TLB + tlb, area::USER_PAGES);
        assert_eq!(area::USER_JUMPS + jumps, area::LEN);
        const { assert!(area::STACK_ENTRY[1] + 32 <= area::KERNEL_TLB) };
        assert_eq!(area::USER % 4096, 0, "views are mapped by the page");
    }
}
