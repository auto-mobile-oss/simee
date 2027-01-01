//! Where everything is: the physical memory of the machine the programs run on, its two address
//! spaces and the page table entries they are made of.
//!
//! Physical memory is [`RAM`] bytes from 0. The low 2 MiB of the virtual space map to themselves
//! (the kernel's, and the programs' data); the programs' code is at [`CODE`] (and [`ALIAS`], the
//! same frames writable) in the next 2 MiB, or at [`HIGH`] through `TTBR1`. Two address spaces map
//! [`CODE`] to different frames: the code of A and the code of B.

/// The machine's memory.
pub const RAM: usize = 0x10_0000;

/// The tables: one page each.
pub const A_L1: u64 = 0x1000;
pub const A_L2: u64 = 0x2000;
/// The level 3 table of the low 2 MiB, shared by both spaces.
pub const LOW_L3: u64 = 0x3000;
/// The level 3 tables of the code region, one for each space.
pub const CODE_L3_A: u64 = 0x4000;
pub const CODE_L3_B: u64 = 0x5000;
pub const B_L1: u64 = 0x6000;
pub const B_L2: u64 = 0x7000;
/// B's level 0 table, for the 40-bit form of the space.
pub const B_L0: u64 = 0x8000;
/// The tables `TTBR1` names for each space: a level 1 and a level 2 each.
pub const HIGH_A_L1: u64 = 0x9000;
pub const HIGH_A_L2: u64 = 0xa000;
pub const HIGH_B_L1: u64 = 0xb000;
pub const HIGH_B_L2: u64 = 0xc000;

/// The kernel: vector table, the common handlers, the services and the second vCPU's code.
pub const VBAR: u64 = 0x1_0000;
pub const HANDLERS: u64 = VBAR + 0x800;
pub const SERVICES: u64 = VBAR + 0x1000;
/// Bytes of one service.
pub const SERVICE_BYTES: u64 = 0x80;
pub const SERVICE_SLOTS: u64 = 32;
pub const MODIFIER: u64 = 0x1_2000;
pub const MODIFIER_END: u64 = 0x1_3000;
/// What the handlers record: 32 bytes for each exception, and a cursor in `TPIDR_EL1`.
pub const LOG: u64 = 0x1_4000;
pub const LOG_END: u64 = 0x1_8000;
pub const STACK: u64 = 0x1_a000;
pub const STACK1: u64 = 0x1_c000;

/// Frames for code, and where the programs and the code that rewrites them live.
pub const FRAMES: u64 = 0x2_0000;
pub const FRAMES_END: u64 = 0x4_0000;
/// Frames for data, at their own addresses, and spare ones a page is remapped to.
pub const DATA: u64 = 0x4_0000;
pub const DATA_END: u64 = 0x8_0000;
pub const SPARE: u64 = 0x8_0000;
pub const SPARE_END: u64 = 0xc_0000;

/// What the programs' loads and stores reach: X1 points at `BASE`, and the pages between `WINDOW`
/// and `WINDOW_END` have rights of their own.
pub const BASE: u64 = 0x6_0000;
pub const WINDOW: u64 = 0x5_8000;
pub const WINDOW_END: u64 = 0x7_0000;

/// Where the programs are: in A's and B's address, through `TTBR0`, at `CODE`, the same frames at
/// `ALIAS`, and through `TTBR1` at `HIGH`.
pub const CODE: u64 = 0x20_0000;
pub const ALIAS: u64 = 0x24_0000;
pub const HIGH: u64 = 0xffff_ff80_0020_0000;
/// Pages a program may have.
pub const CODE_PAGES: usize = 8;

/// The level 3 entry's index for an address of the code region.
pub fn code_index(va: u64) -> u64 {
    (va - CODE) >> 12
}

/// What a page is to EL0 and EL1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rights {
    /// EL1 reads, writes and runs it; EL0 does nothing.
    Kernel,
    /// EL0 reads and writes.
    ReadWrite,
    ReadOnly,
    /// EL0 reads and runs it.
    Code,
    /// EL0 reads, writes and runs it.
    CodeWrite,
    /// Not there.
    Nothing,
}

/// A level 3 entry for `frame` with `rights`. Every page but the kernel's is not global: its
/// translations are those of an ASID.
pub fn page(frame: u64, rights: Rights) -> u64 {
    // Valid page, attribute 0, inner shareable, accessed.
    let base = frame | 0x403 | (3 << 8);
    let not_global = 1 << 11;
    let (ap, execute_never_el0, extra) = match rights {
        Rights::Nothing => return 0,
        Rights::Kernel => (0b00, true, 0),
        Rights::ReadWrite => (0b01, true, not_global | (1 << 53)),
        Rights::ReadOnly => (0b11, true, not_global | (1 << 53)),
        Rights::Code => (0b11, false, not_global),
        Rights::CodeWrite => (0b01, false, not_global),
    };
    base | (ap << 6) | extra | if execute_never_el0 { 1 << 54 } else { 0 }
}

/// A table descriptor that leads to the table at `table`.
pub fn table(table: u64) -> u64 {
    table | 3
}

/// `TTBR0_EL1` for the table at `root` and an ASID.
pub fn ttbr(root: u64, asid: u64) -> u64 {
    root | (asid << 48)
}

/// `TCR_EL1`: 4 KiB pages; `t0sz` sizes the low space; with `high`, `TTBR1` is walked too (its size
/// 39 bits), and without it that half doesn't translate. `A1` is clear: the ASID is `TTBR0`'s.
pub fn tcr(t0sz: u64, high: bool) -> u64 {
    if high { t0sz | (25 << 16) | (2 << 30) } else { t0sz | (1 << 23) }
}

/// The registers every program starts with that don't depend on it: `MAIR_EL1` with attribute 0
/// Normal write-back memory.
pub const MAIR: u64 = 0xff;
